//! One HTTP request and its answer, on a connection of its own.
//!
//! What may be asked, and where, is decided in `fetch`. Here an answer is either complete or an error:
//! nobody takes half for the whole.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use evuios_api::{ApiError, ErrorCode};
use flate2::write::MultiGzDecoder;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};

use crate::files::AsSeen;
use crate::wire::Line;

const MAX_HEAD: usize = 256 * 1024;
/// After the request has been sent. Some have to think about it, and browsers wait as long.
const HEAD_WITHIN: Duration = Duration::from_secs(300);
/// Longest silence once the answer has begun, and while something is being sent.
const SILENCE: Duration = Duration::from_secs(90);
/// For an answer that is wanted as a whole, once it has begun.
const ALTOGETHER: Duration = Duration::from_secs(900);
const PIECE: usize = 64 * 1024;
/// How often somebody wants to know how far something is.
pub const SAY_EVERY: Duration = Duration::from_millis(500);

/// What goes along with a request, one after the other.
#[derive(Clone, Debug, Default)]
pub struct Body {
    pub parts: Vec<Part>,
    pub heard: Option<Heard>,
}

/// Is told now and then how much of a body has gone out, and how much there is. Once more when all of it has.
#[derive(Clone)]
pub struct Heard(pub Arc<dyn Fn(u64, u64) + Send + Sync>);

impl std::fmt::Debug for Heard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Heard")
    }
}

#[derive(Clone, Debug)]
pub enum Part {
    Bytes(Vec<u8>),
    File(AsSeen, Range<u64>),
}

impl From<Vec<Part>> for Body {
    fn from(parts: Vec<Part>) -> Self {
        Self { parts, heard: None }
    }
}

impl From<Vec<u8>> for Body {
    fn from(b: Vec<u8>) -> Self {
        vec![Part::Bytes(b)].into()
    }
}

impl Body {
    pub fn size(&self) -> u64 {
        let each = self.parts.iter().map(|p| match p {
            Part::Bytes(b) => b.len() as u64,
            Part::File(_, r) => r.end - r.start,
        });
        each.sum()
    }
}

/// Why not everything went out.
enum Stuck {
    /// It may have said why before it hung up.
    HungUp,
    Silent,
    /// Nothing the other side could do about it.
    NoFile(String),
}

/// Sends in the background, because some servers answer before they have everything.
struct Sending(JoinHandle<Result<(), Stuck>>);

impl Drop for Sending {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn within(what: impl Future<Output = io::Result<()>>) -> Result<(), Stuck> {
    timeout(SILENCE, what).await.map_err(|_| Stuck::Silent)?.map_err(|_| Stuck::HungUp)
}

struct Out {
    to: WriteHalf<Line>,
    head: u64,
    /// With the head.
    gone: u64,
    body: u64,
    heard: Option<Heard>,
    said: Instant,
}

impl Out {
    async fn all(&mut self, bytes: &[u8]) -> Result<(), Stuck> {
        for part in bytes.chunks(PIECE) {
            within(self.to.write_all(part)).await?;
            self.gone += part.len() as u64;
            if self.said.elapsed() >= SAY_EVERY {
                self.say();
            }
        }
        Ok(())
    }

    fn say(&mut self) {
        self.said = Instant::now();
        if let Some(Heard(tell)) = self.heard.as_ref().filter(|_| self.body > 0) {
            tell(self.gone.saturating_sub(self.head), self.body);
        }
    }
}

async fn send(to: WriteHalf<Line>, head: String, body: Body) -> Result<(), Stuck> {
    let mut out = Out { to, head: head.len() as u64, gone: 0, body: body.size(), heard: body.heard, said: Instant::now() };
    // Together with what follows: something small is one packet then.
    let mut next = head.into_bytes();
    for part in body.parts {
        match part {
            Part::Bytes(b) => next.extend(b),
            Part::File(f, part) => {
                out.all(&std::mem::take(&mut next)).await?;
                let missing = |e: io::Error| Stuck::NoFile(format!("要发送的“{}”读不出来：{e}", f.file.name()));
                let mut from = f.open(part).await.map_err(missing)?;
                while let Some(p) = from.next().await.map_err(missing)? {
                    out.all(p).await?;
                }
            }
        }
    }
    out.all(&next).await?;
    within(out.to.flush()).await?;
    out.say();
    Ok(())
}

/// How the end of the answer is recognised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    Bytes(u64),
    /// The size of the next piece is written in front of it.
    Size,
    Piece(u64),
    UntilClosed,
    Nothing,
}

/// What follows the head of an answer.
pub struct Content<R> {
    pub from: R,
    pub left: Left,
}

pub struct Reply {
    pub status: u16,
    pub headers: Headers,
    /// Who gave it in the end, after going where others pointed to.
    pub url: String,
    content: Content<BufReader<ReadHalf<Line>>>,
    packed: Option<Box<MultiGzDecoder<Vec<u8>>>>,
    /// Something of the packed answer has arrived.
    begun: bool,
    /// `None`: as long as somebody listens.
    until: Option<Instant>,
    host: String,
    _sending: Sending,
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {:?} {:?}", self.status, self.headers, self.content.left)
    }
}

/// By their names in small letters.
pub type Headers = BTreeMap<String, String>;

/// A line without its end. Nothing longer than `max`, and nothing that stops in the middle.
async fn line(from: &mut (impl AsyncBufRead + Unpin), max: usize) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    from.take(max as u64).read_until(b'\n', &mut raw).await?;
    if raw.pop() != Some(b'\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if raw.last() == Some(&b'\r') {
        raw.pop();
    }
    Ok(raw)
}

fn nonsense() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn number(s: &str, radix: u32) -> io::Result<u64> {
    let digits = !s.is_empty() && s.chars().all(|c| c.is_digit(radix));
    u64::from_str_radix(s, radix).ok().filter(|_| digits).ok_or_else(nonsense)
}

/// The first lines of an answer.
pub struct Head {
    pub status: u16,
    /// What it says about the status. For people.
    pub reason: String,
    /// All the others as they were written.
    pub lines: Vec<Vec<u8>>,
}

impl Head {
    pub fn headers(&self) -> Headers {
        let mut all = Headers::new();
        for l in &self.lines {
            if let Some((k, v)) = String::from_utf8_lossy(l).split_once(':') {
                all.entry(k.trim().to_ascii_lowercase()).and_modify(|o| *o = format!("{o}, {}", v.trim())).or_insert_with(|| v.trim().to_owned());
            }
        }
        all
    }
}

pub async fn read_head(from: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Head> {
    let mut room = MAX_HEAD;
    loop {
        let first = line(from, room).await?;
        room = room.saturating_sub(first.len() + 1);
        let first = String::from_utf8_lossy(&first);
        // Internet radio says ICY.
        let said = first.strip_prefix("HTTP/1.").and_then(|r| Some(r.split_once(' ')?.1)).or(first.strip_prefix("ICY ")).ok_or_else(nonsense)?;
        let (status, reason) = said.split_once(' ').unwrap_or((said, ""));
        let mut head = Head { status: number(status, 10)?.try_into().map_err(|_| nonsense())?, reason: reason.into(), lines: Vec::new() };
        loop {
            let l = line(from, room).await?;
            room = room.saturating_sub(l.len() + 1);
            if l.is_empty() {
                break;
            }
            head.lines.push(l);
        }
        match head.status {
            // "100 Continue" and similar come before the real answer.
            100 | 102..=199 => {}
            101 | 200..=999 => return Ok(head),
            _ => return Err(nonsense()),
        }
    }
}

pub fn length_of(head_only: bool, status: u16, headers: &Headers) -> io::Result<Left> {
    if head_only || matches!(status, 204 | 304) {
        return Ok(Left::Nothing);
    }
    if let Some(how) = headers.get("transfer-encoding").filter(|h| !h.eq_ignore_ascii_case("identity")) {
        // Nothing else was offered.
        return if how.eq_ignore_ascii_case("chunked") { Ok(Left::Size) } else { Err(nonsense()) };
    }
    let Some(all) = headers.get("content-length") else { return Ok(Left::UntilClosed) };
    // Said twice it has to be the same.
    let mut said = all.split(',').map(|n| number(n.trim(), 10));
    let first = said.next().ok_or_else(nonsense)??;
    if said.any(|n| n.ok() != Some(first)) { Err(nonsense()) } else { Ok(Left::Bytes(first)) }
}

/// `head`: the request up to and including the empty line. `unpack`: a packed answer was asked for.
pub async fn exchange(on: Line, host: &str, head_only: bool, unpack: bool, head: String, body: Body) -> Result<Reply, ApiError> {
    let (from, to) = tokio::io::split(on);
    let mut from = BufReader::with_capacity(32 * 1024, from);
    let mut sending = Sending(tokio::spawn(send(to, head, body)));
    let got = {
        let mut reading = std::pin::pin!(read_head(&mut from));
        tokio::select! {
            biased;
            r = &mut reading => r,
            sent = &mut sending.0 => match sent.unwrap_or(Err(Stuck::HungUp)) {
                Err(Stuck::NoFile(why)) => return Err(ApiError::invalid(why)),
                Err(Stuck::Silent) => Err(io::ErrorKind::TimedOut.into()),
                r => timeout(if r.is_ok() { HEAD_WITHIN } else { Duration::from_secs(5) }, reading).await.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())),
            },
        }
    };
    // Nothing else than an answer was asked for.
    let head = got.and_then(|h| if h.status == 101 { Err(nonsense()) } else { Ok(h) }).map_err(|e| broken(&e, host))?;
    let (status, mut headers) = (head.status, head.headers());
    let left = length_of(head_only, status, &headers).map_err(|e| broken(&e, host))?;
    let mut packed = None;
    if unpack && !head_only && headers.get("content-encoding").is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "gzip" | "x-gzip")) {
        packed = Some(Box::new(MultiGzDecoder::new(Vec::new())));
        headers.retain(|k, _| k != "content-encoding" && k != "content-length");
    }
    // These describe a connection the app does not see.
    headers.retain(|k, _| !matches!(k.as_str(), "transfer-encoding" | "connection" | "keep-alive"));
    let until = Some(Instant::now() + ALTOGETHER);
    Ok(Reply { status, headers, url: String::new(), content: Content { from, left }, packed, begun: false, until, host: host.to_owned(), _sending: sending })
}

fn broken(e: &io::Error, host: &str) -> ApiError {
    let m = match e.kind() {
        io::ErrorKind::TimedOut => format!("{host} 没有及时响应"),
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => format!("{host} 的回答无法识别"),
        _ => format!("{host} 中断了连接"),
    };
    ApiError::new(ErrorCode::NetworkFailed, m)
}

impl<R: AsyncBufRead + Unpin> Content<R> {
    /// The next bytes, at most so many. `None` when complete. Not to be given up halfway and then asked again.
    pub async fn read(&mut self, most: usize) -> io::Result<Option<Vec<u8>>> {
        loop {
            let want = match self.left {
                Left::Nothing => return Ok(None),
                Left::Size => {
                    let l = line(&mut self.from, 4096).await?;
                    let size = number(String::from_utf8_lossy(&l).split(';').next().unwrap_or_default().trim(), 16)?;
                    self.left = Left::Piece(size);
                    if size == 0 {
                        let mut room = MAX_HEAD;
                        loop {
                            let l = line(&mut self.from, room).await?;
                            if l.is_empty() {
                                break;
                            }
                            room = room.saturating_sub(l.len() + 1);
                        }
                        self.left = Left::Nothing;
                    }
                    continue;
                }
                Left::Piece(0) => {
                    if !line(&mut self.from, 2).await?.is_empty() {
                        return Err(nonsense());
                    }
                    self.left = Left::Size;
                    continue;
                }
                Left::Bytes(0) => {
                    self.left = Left::Nothing;
                    continue;
                }
                Left::Bytes(n) | Left::Piece(n) => n.min(most as u64) as usize,
                Left::UntilClosed => most,
            };
            let mut buf = vec![0u8; want];
            let n = self.from.read(&mut buf).await?;
            match &mut self.left {
                Left::Bytes(left) | Left::Piece(left) if n > 0 => *left -= n as u64,
                Left::UntilClosed if n == 0 => {
                    self.left = Left::Nothing;
                    continue;
                }
                Left::UntilClosed => {}
                _ => return Err(io::ErrorKind::UnexpectedEof.into()),
            }
            buf.truncate(n);
            return Ok(Some(buf));
        }
    }
}

impl Reply {
    async fn unpacked(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            // Unpacked, a few bytes can become a thousand times as many.
            let next = self.content.read(if self.packed.is_some() { 4 * 1024 } else { 32 * 1024 });
            let got = match self.until {
                Some(until) => timeout_at(until.min(Instant::now() + SILENCE), next).await??,
                None => next.await?,
            };
            let Some(z) = &mut self.packed else { return Ok(got) };
            let Some(b) = got else {
                let mut z = self.packed.take().expect("it is there");
                if self.begun {
                    z.try_finish()?;
                }
                let rest = std::mem::take(z.get_mut());
                return Ok((!rest.is_empty()).then_some(rest));
            };
            self.begun = true;
            z.write_all(&b)?;
            // What was sent so far is of use now: some answers go on for minutes.
            z.flush()?;
            let out = std::mem::take(z.get_mut());
            if !out.is_empty() {
                return Ok(Some(out));
            }
        }
    }

    /// For what is passed on while it comes: radio has no end, and a film may be paused. Whether the other
    /// side is still there shows on the connection itself.
    pub fn without_end(mut self) -> Self {
        self.until = None;
        self
    }

    /// For something large that is wanted as a whole. It may take its time, only not fall silent.
    pub fn however_long(mut self) -> Self {
        self.until = Some(Instant::now() + Duration::from_secs(30 * 86_400));
        self
    }

    /// `None` when complete. Not to be given up halfway and then asked again.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, ApiError> {
        self.unpacked().await.map_err(|e| broken(&e, &self.host))
    }

    pub async fn read_all(&mut self, max: usize) -> Result<Vec<u8>, ApiError> {
        let mut all = Vec::new();
        while let Some(chunk) = self.next().await? {
            all.extend_from_slice(&chunk);
            if all.len() > max {
                return Err(ApiError::new(ErrorCode::NetworkFailed, format!("返回内容超过 {} MB", max / 1024 / 1024)));
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    /// What a server says, in pieces of `step` bytes, before it hangs up.
    async fn hear(says: &[u8], step: usize, head_only: bool) -> Result<(u16, BTreeMap<String, String>, Vec<u8>), String> {
        let (ours, mut theirs) = tokio::io::duplex(1024);
        let says = says.to_vec();
        tokio::spawn(async move {
            let mut asked = [0u8; 4];
            theirs.read_exact(&mut asked).await.unwrap();
            for p in says.chunks(step) {
                if theirs.write_all(p).await.is_err() {
                    return;
                }
                tokio::task::yield_now().await;
            }
        });
        let mut r = exchange(Box::new(ours), "它", head_only, true, "ask\n".into(), Body::default()).await.map_err(|e| e.message)?;
        let body = r.read_all(100_000).await.map_err(|e| e.message)?;
        Ok((r.status, r.headers, body))
    }

    fn gz(b: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    #[tokio::test]
    async fn every_way_to_end_an_answer() {
        for step in [1, 7, 5000] {
            for (says, want) in [
                (&b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcdef"[..], &b"abc"[..]),
                (b"HTTP/1.1 200 OK\r\nContent-Length: 3, 3\r\n\r\nabc", b"abc"),
                (b"HTTP/1.1 200\r\nTransfer-Encoding: chunked\r\nContent-Length: 1\r\n\r\n3;x=y\r\nabc\r\n0A\r\n0123456789\r\n0\r\nT: 1\r\n\r\n", b"abc0123456789"),
                (b"HTTP/1.0 200 OK\n\nto the end", b"to the end"),
                (b"ICY 200 OK\r\nicy-name: x\r\n\r\nsound", b"sound"),
                (b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\nHTTP/1.1 204 No\r\nContent-Length: 9\r\n\r\n", b""),
                (b"HTTP/1.1 304 Not Modified\r\nContent-Length: 9\r\n\r\n", b""),
                (b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nContent-Encoding: gzip\r\n\r\n", b""),
            ] {
                assert_eq!(hear(says, step, false).await.unwrap().2, want, "{}", String::from_utf8_lossy(says));
            }
        }
        let (_, h, b) = hear(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nSet-Cookie: a\r\nset-cookie: b\r\nConnection: close\r\n\r\n", 9, true).await.unwrap();
        assert_eq!((h["content-length"].as_str(), h["set-cookie"].as_str(), h.len(), b.len()), ("9", "a, b", 2, 0));
    }

    #[tokio::test]
    async fn half_an_answer_and_nonsense_are_errors() {
        for (says, why) in [
            (&b""[..], "中断"),
            (b"HTTP/1.1 200 OK\r\nContent-Le", "中断"),
            (b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc", "中断"),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n", "中断"),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nab", "中断"),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabcd\r\n0\r\n\r\n", "中断"),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n+3\r\nabc\r\n0\r\n\r\n", "无法识别"),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10000000000000000\r\n", "无法识别"),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n", "无法识别"),
            (b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\nabcd", "无法识别"),
            (b"HTTP/1.1 200 OK\r\nContent-Length: -3\r\n\r\nabcd", "无法识别"),
            (b"HTTP/1.1 101 Switching\r\n\r\n", "无法识别"),
            (b"SSH-2.0-OpenSSH\r\n", "无法识别"),
        ] {
            let e = hear(says, 5, false).await.unwrap_err();
            assert!(e.contains(why), "{e} {}", String::from_utf8_lossy(says));
        }
        let endless = [b"HTTP/1.1 200 OK\r\nA: ".to_vec(), vec![b'x'; MAX_HEAD]].concat();
        assert!(hear(&endless, 4096, false).await.is_err());
    }

    #[tokio::test]
    async fn packed_answers_are_unpacked_and_checked() {
        let text: Vec<u8> = (0..60_000u32).map(|i| b"0123456789 abc"[(i * i % 14) as usize]).collect();
        let answer = |body: &[u8]| [format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes(), body.to_vec()].concat();
        let z = gz(&text);
        for step in [1, 13, 5000] {
            let (_, h, b) = hear(&answer(&z), step, false).await.unwrap();
            assert!(b == text && h.is_empty(), "{step}");
        }
        assert_eq!(hear(&answer(&[gz(b"a"), gz(b"b")].concat()), 3, false).await.unwrap().2, b"ab");
        assert!(hear(&answer(&z[..z.len() - 9]), 100, false).await.is_err());
        assert!(hear(&answer(&z[..5]), 100, false).await.is_err());
        let mut wrong = z.clone();
        let at = wrong.len() - 6;
        wrong[at] ^= 1;
        assert!(hear(&answer(&wrong), 100, false).await.is_err());
        // A few kilobytes that would become a hundred megabytes end at the limit.
        assert!(hear(&answer(&gz(&vec![0; 100_000_000])), 1000, false).await.unwrap_err().contains("超过"));
    }

    #[tokio::test]
    async fn packed_text_arrives_while_the_server_is_still_talking() {
        let (ours, mut theirs) = tokio::io::duplex(1024);
        let mut r = tokio::spawn(exchange(Box::new(ours), "它", false, true, "ask\n".into(), Body::default()));
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(b"data: 1\n\n").unwrap();
        e.flush().unwrap();
        theirs.write_all(b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n").await.unwrap();
        theirs.write_all(e.get_ref()).await.unwrap();
        let mut r = (&mut r).await.unwrap().unwrap();
        assert_eq!(r.next().await.unwrap().unwrap(), b"data: 1\n\n");
    }

    #[tokio::test]
    async fn an_early_refusal_is_heard_and_a_long_request_goes_on() {
        // Hangs up without having read most of it.
        let (ours, mut theirs) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            theirs.write_all(b"HTTP/1.1 413 Too Large\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        });
        assert_eq!(exchange(Box::new(ours), "它", false, true, "ask\n".into(), vec![0; 1_000_000].into()).await.unwrap().status, 413);
        // Repeats what it gets while it gets it.
        let (ours, theirs) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let (mut from, mut to) = tokio::io::split(theirs);
            to.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\n").await.unwrap();
            tokio::io::copy(&mut from, &mut to).await.unwrap();
        });
        let mut r = exchange(Box::new(ours), "它", false, true, String::new(), vec![7; 1_000_000].into()).await.unwrap();
        assert_eq!(r.read_all(1_000_000).await.unwrap(), vec![7; 1_000_000]);
    }

    #[tokio::test]
    async fn files_go_out_in_the_middle_of_other_things() {
        let dir = std::env::temp_dir().join(format!("evuios-exchange-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("big"), &big).unwrap();
        let file = |size: u64| AsSeen::new(evuios_store::FileIn::new(&dir, "big"), size);
        let body = |f: AsSeen, part| Body::from(vec![Part::Bytes(b"<".to_vec()), Part::File(f, part), Part::Bytes(b"|".to_vec()), Part::File(file(400_000), 0..3), Part::Bytes(b">".to_vec())]);
        let ask = async |body: Body| {
            let (ours, theirs) = tokio::io::duplex(1024);
            tokio::spawn(async move {
                let (from, mut to) = tokio::io::split(theirs);
                to.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                let _ = tokio::io::copy(&mut from.take(300_006), &mut to).await;
            });
            let mut r = exchange(Box::new(ours), "它", false, true, String::new(), body).await?;
            r.read_all(1_000_000).await
        };
        let one = body(file(400_000), 50_000..350_000);
        assert_eq!(one.size(), 300_006);
        assert!(ask(one).await.unwrap() == [b"<", &big[50_000..350_000], b"|", &big[..3], b">"].concat());

        // It is not there any more, or shorter than it was. Nobody waits for the other side then.
        let (ours, _theirs) = tokio::io::duplex(1024);
        let gone = AsSeen::new(evuios_store::FileIn::new(&dir, "none"), 9);
        assert!(exchange(Box::new(ours), "它", false, true, "ask\n".into(), body(gone, 0..9)).await.unwrap_err().message.contains("“none”读不出来"));
        let (ours, mut theirs) = tokio::io::duplex(1024);
        tokio::spawn(async move { tokio::io::copy(&mut theirs, &mut tokio::io::sink()).await });
        assert!(exchange(Box::new(ours), "它", false, true, "ask\n".into(), body(file(400_009), 399_000..400_009)).await.unwrap_err().message.contains("“big”读不出来"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The other side takes some every tenth of a second.
    #[tokio::test(start_paused = true)]
    async fn how_much_has_gone_out_is_told_twice_a_second() {
        let told = async |body: Body| {
            let (ours, mut theirs) = tokio::io::duplex(1024);
            let mut left = 4 + body.size() as usize;
            tokio::spawn(async move {
                while left > 0 {
                    let mut some = vec![0; left.min(PIECE)];
                    theirs.read_exact(&mut some).await.unwrap();
                    left -= some.len();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                theirs.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
            });
            let told = Arc::new(std::sync::Mutex::new(Vec::new()));
            let hears = told.clone();
            let heard = Some(Heard(Arc::new(move |gone, all| hears.lock().unwrap().push((gone as usize, all as usize)))));
            assert_eq!(exchange(Box::new(ours), "它", false, true, "PUT\n".into(), Body { heard, ..body }).await.unwrap().status, 200);
            std::mem::take(&mut *told.lock().unwrap())
        };
        let all = 20 * PIECE;
        let said = told(vec![7; all].into()).await;
        assert!((4..=5).contains(&said.len()) && said.is_sorted() && said[0].0 >= 4 * PIECE, "{said:?}");
        assert_eq!(said.last(), Some(&(all, all)), "once more at the end, and the head does not count");
        assert_eq!(told(Body::default()).await, [], "nothing goes along with it");
    }

    #[tokio::test(start_paused = true)]
    async fn silence_ends_it() {
        let (ours, _theirs) = tokio::io::duplex(1024);
        let t = Instant::now();
        assert!(exchange(Box::new(ours), "它", false, true, "ask\n".into(), Body::default()).await.unwrap_err().message.contains("及时"));
        assert_eq!(t.elapsed().as_secs(), 300);
        let (ours, mut theirs) = tokio::io::duplex(1024);
        theirs.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        let mut r = exchange(Box::new(ours), "它", false, true, "ask\n".into(), Body::default()).await.unwrap();
        let t = Instant::now();
        assert!(r.next().await.is_err() && t.elapsed().as_secs() == 90);
    }
}
