//! Something large on its way in: onto the disk while it arrives, and never in memory as a whole.
//!
//! On the road the network comes and goes. What has arrived stays, and only the rest is asked for again,
//! for as long as it takes to get through a tunnel.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use evuios_api::{ApiError, ErrorCode};
use evuios_store::{FileIn, Received, Receiving};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use crate::exchange::{Headers, Reply};
use crate::fetch;
use crate::files::AsSeen;
use crate::http::{self, Request};

const PIECE: usize = 128 * 1024;
/// So many pieces may wait for the disk.
const WAITING: usize = 16;
/// Longest silence of somebody who sends something.
const SILENCE: Duration = Duration::from_secs(90);
/// Before each new attempt. It can be stopped at any time, so it does not give up early.
pub const TRY_AGAIN: [Duration; 11] = {
    const fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }
    [s(1), s(2), s(4), s(8), s(15), s(30), s(30), s(30), s(30), s(30), s(30)]
};

/// Hears how much has arrived, and how much there is altogether if that is known. `Err` is the end of it.
pub type Look<'a> = &'a mut (dyn FnMut(u64, Option<u64>) -> Result<(), ApiError> + Send);

/// Writes on a thread of its own: a disk takes its time, and nothing else should have to wait for it.
/// Whoever gives it up does not wait until that has ended.
pub struct Sink<W> {
    pieces: mpsc::Sender<Vec<u8>>,
    writing: JoinHandle<io::Result<W>>,
}

impl<W: Write + Send + 'static> Sink<W> {
    pub fn new(mut to: W) -> Self {
        let (pieces, mut next) = mpsc::channel::<Vec<u8>>(WAITING);
        let writing = tokio::task::spawn_blocking(move || {
            while let Some(p) = next.blocking_recv() {
                to.write_all(&p)?;
            }
            Ok(to)
        });
        Self { pieces, writing }
    }

    /// `false` when nothing more can be written. `end` says why.
    pub async fn put(&self, piece: Vec<u8>) -> bool {
        self.pieces.send(piece).await.is_ok()
    }

    pub async fn end(self) -> Result<W, ApiError> {
        drop(self.pieces);
        self.writing.await.map_err(io::Error::other).and_then(|r| r).map_err(not_kept)
    }
}

pub fn not_kept(e: io::Error) -> ApiError {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => ApiError::new(ErrorCode::QuotaExceeded, "车机存储空间不够，没有保存"),
        _ => ApiError::new(ErrorCode::Internal, format!("写入失败：{e}")),
    }
}

/// From somewhere in the car, but in pieces like all the rest: it can be given up, and `look` hears about it.
pub async fn copy<W: Write + Send + 'static>(from: &AsSeen, to: W, look: Look<'_>) -> Result<W, ApiError> {
    let unreadable = |e: io::Error| ApiError::invalid(format!("“{}”读不出来：{e}", from.file.name()));
    let mut pieces = from.open(0..from.size).await.map_err(unreadable)?;
    let (sink, mut have) = (Sink::new(to), 0);
    look(have, Some(from.size))?;
    while let Some(p) = pieces.next().await.map_err(unreadable)? {
        have += p.len() as u64;
        let p = p.to_vec();
        look(have, Some(from.size))?;
        if !sink.put(p).await {
            break;
        }
    }
    sink.end().await
}

// ---------------------------------------------------------------- from the network

/// What has come so far.
#[derive(Clone, Debug, Default)]
pub struct SoFar {
    pub have: u64,
    /// So much there is altogether.
    pub all: Option<u64>,
    /// How the server tells it from another version of the same.
    pub version: Option<String>,
}

/// Where something comes from, and where it goes.
pub trait Way: Send {
    type To: Write + Send + 'static;

    /// `more`: which part of it, and of which version. Empty when all of it is wanted.
    fn ask(&mut self, more: BTreeMap<String, String>) -> impl Future<Output = Result<Reply, ApiError>> + Send;

    /// Something to put it in, and what is in there already. `anew`: nothing may be.
    fn begin(&mut self, anew: bool) -> impl Future<Output = Result<(Self::To, SoFar), ApiError>> + Send;

    /// What the server says about it, before any of it goes there.
    fn heard(&mut self, _: &SoFar) {}
}

/// Why nothing more comes at the moment.
enum Break {
    /// It may go on from here in a while.
    Off(ApiError),
    /// Trying again would not change it.
    End(ApiError),
    /// Only the sink knows.
    NotWritten,
}

impl From<ApiError> for Break {
    fn from(e: ApiError) -> Self {
        if e.code == ErrorCode::NetworkFailed { Self::Off(e) } else { Self::End(e) }
    }
}

pub struct Download<'a, W: Way> {
    way: W,
    look: Look<'a>,
    /// Only while it begins again there is none.
    sink: Option<Sink<W::To>>,
    so_far: SoFar,
}

impl<'a, W: Way> Download<'a, W> {
    pub async fn new(mut way: W, look: Look<'a>) -> Result<Self, ApiError> {
        let (to, so_far) = way.begin(false).await?;
        Ok(Self { way, look, sink: Some(Sink::new(to)), so_far })
    }

    /// Until all of it is here. `first`: the answer to the first [`ask`](Self::ask), if somebody had to
    /// see it. `try_again`: the pauses before each new attempt.
    pub async fn run(mut self, mut first: Option<Reply>, try_again: &[Duration]) -> Result<W::To, ApiError> {
        let (mut most, mut pauses) = (0, try_again.iter());
        loop {
            let why = match self.go_on(first.take()).await {
                Ok(()) | Err(Break::NotWritten) => return self.sink.take().expect("it has not begun again").end().await,
                Err(Break::End(why)) => return Err(why),
                Err(Break::Off(why)) => why,
            };
            // Farther than ever before. With a server that always begins at the beginning that takes more.
            if self.so_far.have > most {
                (most, pauses) = (self.so_far.have, try_again.iter());
            }
            // Not a single byte: the address may be wrong, and somebody is waiting to hear about it.
            if most == 0 {
                return Err(why);
            }
            let Some(pause) = pauses.next() else { return Err(ApiError::new(why.code, format!("下载中断，试了几次都没有接上：{}", why.message))) };
            sleep(*pause).await;
        }
    }

    async fn begin_again(&mut self) -> Result<(), Break> {
        // The old one goes first, all of it: the new one may be about to get the same name.
        if let Some(old) = self.sink.take() {
            drop(old.end().await);
        }
        let (to, so_far) = self.way.begin(true).await.map_err(Break::End)?;
        (self.sink, self.so_far) = (Some(Sink::new(to)), so_far);
        Ok(())
    }

    /// Asks for what is missing, or for all of it.
    pub async fn ask(&mut self) -> Result<Reply, ApiError> {
        let mut more = BTreeMap::new();
        if self.so_far.have > 0 {
            more.insert("Range".to_owned(), format!("bytes={}-", self.so_far.have));
            if let Some(v) = &self.so_far.version {
                more.insert("If-Range".to_owned(), v.clone());
            }
        }
        self.way.ask(more).await
    }

    /// Whether an answer with this status is of any use here.
    pub fn takes(&self, status: u16) -> bool {
        matches!(status, 200..=299) || status == 416 && self.so_far.have > 0
    }

    async fn go_on(&mut self, mut first: Option<Reply>) -> Result<(), Break> {
        let nonsense = || Break::End(ApiError::new(ErrorCode::NetworkFailed, "网站返回的内容前后接不上"));
        loop {
            let reply = match first.take() {
                Some(r) => r,
                None => {
                    // Nothing would show that it is something else by now.
                    if self.so_far.have > 0 && self.so_far.version.is_none() && self.so_far.all.is_none() {
                        self.begin_again().await?;
                    }
                    self.ask().await?
                }
            };
            let have = self.so_far.have;
            let all = match reply.status {
                206 => match part(&reply.headers) {
                    Some((from, all)) if from == have && (from == 0 || self.so_far.all.is_none() || all == self.so_far.all) => all,
                    // It does not go on from here. From the beginning it has to.
                    _ if have > 0 => {
                        self.begin_again().await?;
                        continue;
                    }
                    _ => return Err(nonsense()),
                },
                // Everything, because it is another version now, or because the server knows no parts.
                200..=299 => {
                    if have > 0 {
                        self.begin_again().await?;
                    }
                    length(&reply.headers)
                }
                // Nothing comes after what is here, unless it is longer than it should be.
                416 if have > 0 => match reply.headers.get("content-range").and_then(|r| r.trim().strip_prefix("bytes */")?.parse::<u64>().ok()) {
                    Some(all) if all != have => {
                        self.begin_again().await?;
                        continue;
                    }
                    _ => return Ok(()),
                },
                s @ (429 | 500..=599) if have > 0 => return Err(Break::Off(ApiError::new(ErrorCode::NetworkFailed, fetch::refused(s)))),
                s => return Err(Break::End(ApiError::new(ErrorCode::NetworkFailed, fetch::refused(s)))),
            };
            let before = self.so_far.have;
            (self.so_far.all, self.so_far.version) = (all, version(&reply.headers));
            self.way.heard(&self.so_far);
            pour(reply, all, self.sink.as_ref().expect("it has begun"), &mut self.so_far.have, self.look).await?;
            match all {
                // Some give only so much at a time.
                Some(all) if self.so_far.have < all && self.so_far.have > before => {}
                Some(all) if self.so_far.have != all => return Err(nonsense()),
                _ => return Ok(()),
            }
        }
    }
}

/// What one answer brings.
async fn pour<W: Write + Send + 'static>(reply: Reply, all: Option<u64>, to: &Sink<W>, have: &mut u64, look: Look<'_>) -> Result<(), Break> {
    // Before the first byte: what there is no room for need not come at all.
    look(*have, all).map_err(Break::End)?;
    let mut reply = reply.however_long();
    while let Some(b) = reply.next().await? {
        *have += b.len() as u64;
        look(*have, all).map_err(Break::End)?;
        if !to.put(b).await {
            return Err(Break::NotWritten);
        }
    }
    Ok(())
}

/// One answer that cannot be asked for a second time.
pub async fn keep<W: Write + Send + 'static>(reply: Reply, to: W, look: Look<'_>) -> Result<W, ApiError> {
    let (sink, all) = (Sink::new(to), length(&reply.headers));
    match pour(reply, all, &sink, &mut 0, look).await {
        Ok(()) | Err(Break::NotWritten) => sink.end().await,
        Err(Break::Off(why) | Break::End(why)) => Err(why),
    }
}

fn length(h: &Headers) -> Option<u64> {
    h.get("content-length")?.parse().ok()
}

/// `bytes 100-199/200`: where it begins, and how much there is altogether.
fn part(h: &Headers) -> Option<(u64, Option<u64>)> {
    let (which, all) = h.get("content-range")?.trim().strip_prefix("bytes ")?.split_once('/')?;
    Some((which.split_once('-')?.0.trim().parse().ok()?, all.trim().parse().ok()))
}

/// A weak tag says no more than that it looks the same.
fn version(h: &Headers) -> Option<String> {
    h.get("etag").filter(|t| t.starts_with('"')).or_else(|| h.get("last-modified")).cloned()
}

// ---------------------------------------------------------------- from a software source

struct Source<'a> {
    url: &'a str,
    beside: &'a Path,
}

impl Way for Source<'_> {
    type To = Receiving;

    async fn ask(&mut self, more: BTreeMap<String, String>) -> Result<Reply, ApiError> {
        fetch::follow(self.url, more, true).await
    }

    async fn begin(&mut self, _: bool) -> Result<(Receiving, SoFar), ApiError> {
        Ok((Receiving::new(self.beside).map_err(not_kept)?, SoFar::default()))
    }
}

/// A file of a software source, into a folder of its own in `beside`.
pub async fn download(url: &str, store_root: &Path, beside: &Path, look: Look<'_>) -> Result<Received, ApiError> {
    let Some(path) = url.strip_prefix("file://") else { return from_web(url, beside, look, &TRY_AGAIN).await };
    let path = fetch::local_file(path, store_root).map_err(ApiError::invalid)?;
    let size = path.metadata().map_or(0, |m| m.len());
    let to = Receiving::new(beside).map_err(not_kept)?;
    copy(&AsSeen::new(FileIn::at(&path), size), to, look).await.map(Receiving::finish)
}

async fn from_web(url: &str, beside: &Path, look: Look<'_>, try_again: &[Duration]) -> Result<Received, ApiError> {
    Download::new(Source { url, beside }, look).await?.run(None, try_again).await.map(Receiving::finish)
}

// ---------------------------------------------------------------- from somebody who is connected

/// What comes along with a request. `None`: whoever sent it is gone.
pub async fn content(s: &mut TcpStream, req: &mut Request, beside: &Path, look: Look<'_>) -> Result<Option<Received>, ApiError> {
    let (sink, all, mut have) = (Sink::new(Receiving::new(beside).map_err(not_kept)?), req.size() as u64, 0);
    http::come_in(s, req).await;
    let mut piece = std::mem::take(&mut req.body);
    loop {
        have += piece.len() as u64;
        look(have, Some(all))?;
        if !sink.put(piece).await || req.unread == 0 {
            return sink.end().await.map(|r| Some(r.finish()));
        }
        piece = vec![0; PIECE.min(req.unread)];
        match timeout(SILENCE, s.read(&mut piece)).await {
            Ok(Ok(n)) if n > 0 => {
                piece.truncate(n);
                req.unread -= n;
            }
            _ => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    fn folder() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        std::env::temp_dir().join(format!("evuios-receive-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)))
    }

    /// Gives one of these answers after the other, each on a connection of its own, and hangs up. Then
    /// nobody is there any more.
    async fn server(answers: Vec<Vec<u8>>) -> (String, JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/a.evpkg", l.local_addr().unwrap());
        let heard = tokio::spawn(async move {
            let mut heard = Vec::new();
            for a in answers {
                let (mut s, _) = l.accept().await.unwrap();
                heard.push(http::read_text(&mut s).await.unwrap().unwrap().0);
                let _ = s.write_all(&a).await;
                let _ = s.shutdown().await;
                // Until the other side has read all of it and hangs up as well.
                http::closed(&mut s).await;
            }
            heard
        });
        (url, heard)
    }

    fn answer(status: &str, more: &str, length: usize, body: &[u8]) -> Vec<u8> {
        [format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n{more}\r\n").as_bytes(), body].concat()
    }

    const SOON: [Duration; 3] = [Duration::from_millis(1); 3];

    /// What has arrived, or why it has not. Nothing else is left behind.
    async fn get(url: &str, look: Look<'_>) -> Result<Vec<u8>, String> {
        let dir = folder();
        let r = from_web(url, &dir, look, &SOON).await.map_err(|e| e.message).map(|r| {
            assert_eq!(r.size, fs::metadata(r.path()).unwrap().len());
            fs::read(r.path()).unwrap()
        });
        // Whoever writes may still be at it when nobody wants it any more.
        for _ in 0..200 {
            if fs::read_dir(&dir).unwrap().count() == 0 {
                fs::remove_dir(&dir).unwrap();
                return r;
            }
            sleep(Duration::from_millis(5)).await;
        }
        panic!("something was left behind");
    }

    #[tokio::test]
    async fn after_a_break_only_the_rest_is_asked_for() {
        let all: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let tag = "ETag: \"v1\"\r\nLast-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\n";
        let range = |from: usize, to: usize| format!("{tag}Content-Range: bytes {from}-{}/{}\r\n", to - 1, all.len());
        let (url, heard) = server(vec![
            // Knows parts, but does not say so. Breaks off.
            answer("200 OK", tag, all.len(), &all[..100_000]),
            answer("503 Busy", "", 0, b""),
            answer("206 Partial", &range(100_000, all.len()), 200_000, &all[100_000..150_000]),
            // Not everything that was asked for, but as much as it says.
            answer("206 Partial", &range(150_000, 200_000), 50_000, &all[150_000..200_000]),
            answer("206 Partial", &range(200_000, all.len()), 100_000, &all[200_000..]),
        ])
        .await;
        let mut seen = Vec::new();
        let mut look = |n, of| {
            seen.push((n, of));
            Ok(())
        };
        assert!(get(&url, &mut look).await.unwrap() == all);
        assert!(seen.is_sorted() && seen.last() == Some(&(300_000, Some(300_000))));
        let heard = heard.await.unwrap();
        let said = |i: usize, name: &str| heard[i].lines().find_map(|l| l.strip_prefix(name)).map(str::to_owned);
        assert_eq!((0..5).map(|i| said(i, "Range: bytes=").unwrap_or_default()).collect::<Vec<_>>(), ["", "100000-", "100000-", "150000-", "200000-"]);
        assert!(said(0, "If-Range: ").is_none() && (1..5).all(|i| said(i, "If-Range: ").as_deref() == Some("\"v1\"")));
        assert!(heard.iter().all(|h| !h.contains("gzip")));
    }

    #[tokio::test]
    async fn a_server_that_knows_no_parts_or_has_something_new_begins_again() {
        let (url, _) = server(vec![answer("200 OK", "", 9, b"old o"), answer("200 OK", "", 9, b"new"), answer("200 OK", "", 7, b"new new")]).await;
        assert_eq!(get(&url, &mut |_, _| Ok(())).await.unwrap(), b"new new");
        // Without a length the end is where it hangs up. Whether that is all is for the signature to tell.
        let (url, _) = server(vec![b"HTTP/1.1 200 OK\r\n\r\nall".to_vec()]).await;
        assert_eq!(get(&url, &mut |_, _| Ok(())).await.unwrap(), b"all");
        let broken = |tag: &str| format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n{tag}\r\n3\r\nall\r\n").into_bytes();
        let (url, _) = server(vec![broken("ETag: \"v1\"\r\n"), answer("416 No", "Content-Range: bytes */3\r\n", 0, b"")]).await;
        assert_eq!(get(&url, &mut |_, _| Ok(())).await.unwrap(), b"all");
        // What comes next does not go on from here, or here is more than there should be.
        let wrong = || answer("206 Partial", "Content-Range: bytes 4-9/10\r\n", 6, b"456789");
        let longer = || answer("206 Partial", "Content-Range: bytes 5-10/11\r\n", 6, b"56789x");
        let less = || answer("416 No", "Content-Range: bytes */3\r\n", 0, b"");
        for odd in [wrong(), longer(), less()] {
            let (url, _) = server(vec![answer("200 OK", "", 10, b"01234"), odd, answer("200 OK", "", 3, b"new")]).await;
            assert_eq!(get(&url, &mut |_, _| Ok(())).await.unwrap(), b"new");
        }
        // Neither how long it is nor which version: it could be something else by now.
        let (url, heard) = server(vec![broken(""), answer("200 OK", "", 3, b"new")]).await;
        assert_eq!(get(&url, &mut |_, _| Ok(())).await.unwrap(), b"new");
        assert!(heard.await.unwrap().iter().all(|h| !h.contains("Range")));
    }

    #[tokio::test]
    async fn it_ends_when_there_is_no_use_in_going_on() {
        let half = || answer("200 OK", "", 10, b"01234");
        for (answers, why) in [
            (vec![answer("404 No", "", 0, b"")], "文件不存在"),
            (vec![answer("500 No", "", 0, b"")], "网站返回 500"),
            // Nobody there, from the beginning.
            (vec![], "连不上"),
            (vec![answer("200 OK", "", 10, b"")], "中断了连接"),
            (vec![half(), answer("403 No", "", 0, b"")], "网站返回 403"),
            // Not what was asked for.
            (vec![answer("206 Partial", "Content-Range: bytes 5-9/10\r\n", 5, b"56789")], "接不上"),
            // Never farther than before.
            (vec![half(), half(), half(), half()], "试了几次都没有接上"),
            (vec![half()], "试了几次都没有接上"),
        ] {
            let (url, _) = server(answers).await;
            let e = get(&url, &mut |_, _| Ok(())).await.unwrap_err();
            assert!(e.contains(why), "{e}，应为 {why}");
        }
        let (url, _) = server(vec![half()]).await;
        assert_eq!(get(&url, &mut |_, _| Err(ApiError::invalid("够了"))).await.unwrap_err(), "够了");
    }

    #[tokio::test]
    async fn from_a_drive_it_is_copied() {
        let (root, big) = (folder(), vec![7u8; 1_000_000]);
        let (from, beside) = (root.join("local-repos"), root.join("receiving"));
        fs::create_dir_all(from.join("folder")).unwrap();
        fs::write(from.join("big"), &big).unwrap();
        let url = |name: &str| format!("file://{}", from.join(name).display());
        let r = download(&url("big"), &root, &beside, &mut |_, _| Ok(())).await.unwrap();
        assert!(fs::read(r.path()).unwrap() == big && from.join("big").exists());
        for no in ["none", "folder", "../secret"] {
            fs::write(root.join("secret"), "x").unwrap();
            assert!(download(&url(no), &root, &beside, &mut |_, _| Ok(())).await.is_err(), "{no}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn what_comes_with_a_request_is_kept_or_gone() {
        let big: Vec<u8> = (0..700_000u32).map(|i| (i % 253) as u8).collect();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = l.local_addr().unwrap();
        // `sends`: how much of it really comes.
        let receive = async |sends: usize, look: Look<'_>| {
            let whole = [format!("POST /x HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n", big.len()).as_bytes(), &big[..sends]].concat();
            let sending = tokio::spawn(async move {
                let mut c = TcpStream::connect(there).await.unwrap();
                let _ = c.write_all(&whole).await;
                let _ = c.shutdown().await;
                c
            });
            let (mut s, _) = l.accept().await.unwrap();
            let mut req = http::read_head(&mut s).await.unwrap().unwrap();
            let dir = folder();
            let r = content(&mut s, &mut req, &dir, look).await.map(|r| r.map(|r| fs::read(r.path()).unwrap()));
            sending.await.unwrap();
            r
        };
        assert!(receive(big.len(), &mut |_, _| Ok(())).await.unwrap().unwrap() == big);
        assert!(receive(big.len() / 2, &mut |_, _| Ok(())).await.unwrap().is_none(), "half of it is nothing");
        let mut look = |n: u64, all: Option<u64>| if n > all.unwrap() / 2 { Err(ApiError::invalid("没有地方了")) } else { Ok(()) };
        assert_eq!(receive(big.len(), &mut look).await.unwrap_err().message, "没有地方了");
    }
}
