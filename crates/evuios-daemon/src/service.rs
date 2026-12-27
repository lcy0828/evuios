//! The program of one app, as others use it: `http://<app>.evuios/`.
//!
//! What goes over it is between the two of them. EvuiOS looks at who asks and for which path, asks the
//! owner the first time, and tells the program which app it is, in a way that no app can imitate.
//! The program itself is spoken to by the name that its own site has in the car, because many of them
//! only answer to something that ends in `localhost`.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use evpkg_spec::provide::Confirm;
use evpkg_spec::{Manifest, app_site, host_label};
use evuios_api::{ApiError, ErrorCode};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Notify;

use crate::api::{self, Caller};
use crate::core::Core;
use crate::exchange::{self, Content, Head, Left, Reply};
use crate::fetch::{self, AppRequest};
use crate::http;
use crate::native::Place;
use crate::partners::{self, Right};
use crate::prompts::Deed;
use crate::relay::{self, HOP, KEY, is_one_of};

const PIECE: usize = 32 * 1024;
/// Tells the program who asks. Whatever an app writes there itself is left out. That it is EvuiOS who says
/// so, the program sees by the same key as with requests of its own page, which come without this.
const FROM: &str = "X-EvuiOS-From";

fn own_name(app_id: &str) -> String {
    format!("{}.localhost", host_label(app_id))
}

/// Whether this app may ask that one for `target`: the path and what follows it, as it goes over the
/// line. Returns the port where the program answers.
pub async fn find(core: &Arc<Core>, m: &Manifest, who: &Caller, app_id: &str, target: &str) -> Result<u16, ApiError> {
    let no = |why: &str| ApiError::new(ErrorCode::NotSupported, format!("“{}”{why}", core.app_name(app_id)));
    let helper = core.apps.manifest(app_id).ok_or_else(|| no("没有安装"))?;
    let (Some(s), Some(port)) = (helper.service(), helper.native.as_ref().and_then(|n| n.port)) else { return Err(no("没有给别的应用用的服务")) };
    if !s.offers(target) {
        let path = target.split(['?', '#']).next().unwrap_or_default();
        return Err(ApiError::new(ErrorCode::NetworkBlocked, format!("“{}”没有把 {} 开放给别的应用，能用的见 actions.list", helper.name, path.escape_debug())));
    }
    // Before the owner is asked about something that cannot be done.
    if !core.native.is_running(app_id) && !core.native.is_starting(app_id) {
        return Err(not_running(core, app_id));
    }
    let it = Deed { wants: format!("使用“{}”的{}", helper.name, s.title), caution: partners::passed_on(&helper).unwrap_or_default(), ..Deed::default() };
    partners::agreed(core, m, who, app_id, if s.confirm { Confirm::Once } else { Confirm::No }, &it).await?;
    Ok(port)
}

fn not_running(core: &Core, app_id: &str) -> ApiError {
    let why = core.native.view(core, app_id);
    let why = why["reason"].as_str().map(|r| format!("：{r}")).unwrap_or_default();
    ApiError::new(ErrorCode::AppFailed, format!("“{}”的程序没有在运行{why}", core.app_name(app_id)))
}

/// To where [`find`] has found the way.
pub async fn connect(core: &Core, app_id: &str, port: u16) -> Result<(Arc<Place>, TcpStream), ApiError> {
    match relay::reach(core, app_id, port).await {
        Ok(there) => Ok(there),
        Err(why) if why.is_empty() => Err(not_running(core, app_id)),
        Err(why) => {
            core.logs.once(app_id, "warn", &why);
            Err(ApiError::new(ErrorCode::AppFailed, format!("“{}”：{why}", core.app_name(app_id))))
        }
    }
}

/// What the request has to say, and for whom it is made.
pub fn say_who(r: &mut AppRequest, from: &str, to: &Place) {
    r.headers.retain(|k, _| !is_ours(k));
    r.headers.extend([(FROM.into(), from.into()), (KEY.into(), to.key.clone())]);
}

/// To some programs `_` is the same as `-`.
fn is_ours(name: &str) -> bool {
    name.trim().to_ascii_lowercase().replace('_', "-").starts_with("x-evuios-")
}

/// The same address by the name that the program knows itself by.
pub fn to_own_name(app_id: &str, url: &str) -> Result<String, ApiError> {
    Ok(format!("http://{}{}", own_name(app_id), fetch::split_target(url)?.1))
}

/// And back, in what it answers.
fn to_others(app_id: &str, to: &str) -> String {
    let rest = to.strip_prefix("http://").and_then(|r| r.strip_prefix(&*own_name(app_id))).filter(|r| r.is_empty() || r.starts_with(['/', '?', '#']));
    rest.map_or_else(|| to.to_owned(), |rest| format!("{}{rest}", app_site(app_id)))
}

/// One request of the app `from`, and the answer to it.
pub async fn ask(core: &Core, from: &str, app_id: &str, port: u16, mut r: AppRequest) -> Result<Reply, ApiError> {
    let url = std::mem::take(&mut r.url);
    r.url = to_own_name(app_id, &url)?;
    let (place, line) = connect(core, app_id, port).await?;
    say_who(&mut r, from, &place);
    let mut reply = fetch::start_on(r, Box::new(line), &format!("“{}”", core.app_name(app_id))).await?;
    reply.url = url;
    if let Some(to) = reply.headers.get_mut("location") {
        *to = to_others(app_id, to);
    }
    Ok(reply)
}

// ---------------------------------------------------------------- as a program asks

/// A request that a program has sent off to where it thinks the other one is.
pub struct Sent<'a> {
    /// The path and what follows it.
    pub target: &'a str,
    /// Everything up to the empty line, and what has come of the rest.
    pub head: &'a str,
    pub rest: Vec<u8>,
}

impl Sent<'_> {
    /// All that it says besides the first line.
    fn lines(&self) -> impl Iterator<Item = (String, &str)> {
        // Two programs could differ in what they make of anything else.
        let clear = self.head.split("\r\n").skip(1).filter(|l| !l.contains(['\r', '\n', '\0']));
        clear.filter_map(|l| l.split_once(':').filter(|(name, _)| fetch::is_token(name)).map(|(name, _)| (name.to_ascii_lowercase(), l)))
    }

    fn words(&self) -> (&str, &str) {
        let mut words = self.head.split("\r\n").next().unwrap_or_default().split(' ');
        let method = words.next().unwrap_or_default();
        (method, words.nth(1).filter(|v| *v == "HTTP/1.0").unwrap_or("HTTP/1.1"))
    }

    fn headers(&self) -> exchange::Headers {
        Head { status: 200, reason: String::new(), lines: self.lines().map(|(_, l)| l.as_bytes().to_vec()).collect() }.headers()
    }

    /// Of all that a connection can turn into, this is one conversation that began with one path. In
    /// HTTP/2, for example, more requests could follow that nobody here would look at.
    fn is_socket(&self) -> bool {
        self.headers().get("upgrade").is_some_and(|to| to.trim().eq_ignore_ascii_case("websocket"))
    }

    /// As the other program gets it.
    fn for_program(&self, from: &str, app_id: &str, key: &str, left: Left) -> String {
        let (method, version) = self.words();
        let mut all = format!("{method} {} {version}\r\nHost: {}\r\n", self.target, own_name(app_id));
        for (name, line) in self.lines() {
            if !is_one_of(&name, HOP) && !is_one_of(&name, &["host", "content-length", "expect"]) && !is_ours(&name) {
                all.push_str(line);
                all.push_str("\r\n");
            }
        }
        all.push_str(&format!("{FROM}: {from}\r\n{KEY}: {key}\r\n{}", framing(left)));
        all.push_str(if self.is_socket() { "Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n" } else { "Connection: close\r\n\r\n" });
        all
    }
}

/// How whoever reads it knows where the content ends.
fn framing(left: Left) -> String {
    match left {
        Left::Size | Left::Piece(_) => "Transfer-Encoding: chunked\r\n".into(),
        Left::Bytes(n) => format!("Content-Length: {n}\r\n"),
        Left::UntilClosed | Left::Nothing => String::new(),
    }
}

/// Its answer as the program that has asked gets it.
fn for_asker(head: &Head, app_id: &str, left: Left) -> Vec<u8> {
    let mut all = format!("HTTP/1.1 {} {}\r\n", head.status, head.reason.replace('\r', "")).into_bytes();
    for l in head.lines.iter().filter(|l| !l.contains(&b'\r')) {
        let Some(at) = l.iter().position(|b| *b == b':') else { continue };
        let name = String::from_utf8_lossy(&l[..at]).trim().to_ascii_lowercase();
        // The length of something that is not here, as for HEAD, is worth knowing.
        if is_one_of(&name, HOP) || name == "content-length" && left != Left::Nothing {
            continue;
        }
        match &*name {
            "location" => all.extend(format!("Location: {}", to_others(app_id, String::from_utf8_lossy(&l[at + 1..]).trim())).into_bytes()),
            _ => all.extend_from_slice(l),
        }
        all.extend_from_slice(b"\r\n");
    }
    let end = if head.status == 101 { "Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n".into() } else { format!("{}Connection: close\r\n\r\n", framing(left)) };
    all.extend(end.into_bytes());
    all
}

/// Everything that is left of it, in the way that its head has announced.
async fn copy<R: tokio::io::AsyncBufRead + Unpin>(from: &mut Content<R>, to: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
    let sized = from.left == Left::Size;
    while let Some(b) = from.read(PIECE).await? {
        if sized {
            to.write_all(&[format!("{:x}\r\n", b.len()).as_bytes(), &b, b"\r\n"].concat()).await?;
        } else {
            to.write_all(&b).await?;
        }
    }
    if sized { to.write_all(b"0\r\n\r\n").await } else { Ok(()) }
}

/// Brings one request of a program to the program of another app, and the answer back. Exactly one: what
/// comes after it on the same connection has not been looked at.
pub async fn pass(mut s: TcpStream, core: &Arc<Core>, who: &Caller, app_id: &str, it: Sent<'_>) {
    let way = async {
        let m = core.apps.manifest(&who.app_id).ok_or(ErrorCode::SessionExpired)?;
        let headers = it.headers();
        let bad = |_| ApiError::invalid("请求里没有写清楚正文有多长");
        let left = Some(exchange::length_of(false, 200, &headers).map_err(bad)?).filter(|l| *l != Left::UntilClosed).unwrap_or(Left::Nothing);
        let (method, _) = it.words();
        if !fetch::is_token(method) || !it.target.starts_with('/') || it.target.contains(char::is_control) {
            return Err(ApiError::invalid("请求的第一行无法识别"));
        }
        api::permit(core, &m, "net.fetch", &json!({"url": format!("{}/", app_site(app_id))}), who).await?;
        let port = find(core, &m, who, app_id, it.target).await?;
        Ok::<_, ApiError>((connect(core, app_id, port).await?, left, headers.contains_key("expect")))
    };
    let ((place, mut program), left, waits) = match way.await {
        Ok(w) => w,
        Err(e) => {
            // Most programs only say that something did not work.
            core.logs.once(&who.app_id, "warn", &format!("使用“{}” → {}：{}", core.app_name(app_id), e.code.wire(), e.message));
            http::send(&mut s, http::status_line(e.code.http_status()), http::TEXT, "", e.message.as_bytes()).await;
            // It may still be busy with what it wanted to hand over.
            return http::see_off(&mut s).await;
        }
    };
    if waits && s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.is_err() {
        return;
    }
    let ask = it.for_program(&who.app_id, app_id, &place.key, left);
    let (head_only, may_switch) = (it.words().0 == "HEAD", it.is_socket());
    let (begun, heard) = (AtomicBool::new(false), AtomicBool::new(false));
    let failed = {
        let (from_asker, mut to_asker) = s.split();
        let (from_program, mut to_program) = program.split();
        // From then on they speak something else.
        let agreed = Notify::new();
        let mut body = Content { from: BufReader::with_capacity(PIECE, it.rest.as_slice().chain(from_asker)), left };
        let up = async {
            let sent = async {
                to_program.write_all(ask.as_bytes()).await?;
                copy(&mut body, &mut to_program).await?;
                heard.store(true, Relaxed);
                // When nobody waits for the answer any more, the program may stop working on it.
                let goes_on = tokio::select! {
                    () = agreed.notified() => true,
                    more = body.from.fill_buf() => if more?.is_empty() { false } else { agreed.notified().await; true },
                };
                if goes_on {
                    tokio::io::copy_buf(&mut body.from, &mut to_program).await?;
                }
                to_program.shutdown().await
            };
            // Some answer before they have everything, and hang up. What they have said still counts.
            let _: io::Result<()> = sent.await;
            std::future::pending::<()>().await;
        };
        let down = async {
            let mut from = BufReader::with_capacity(PIECE, from_program);
            let head = exchange::read_head(&mut from).await?;
            let left = match head.status {
                101 if may_switch => Left::UntilClosed,
                101 => return Err(io::Error::other("没有请它换成别的协议")),
                _ => exchange::length_of(head_only, head.status, &head.headers())?,
            };
            begun.store(true, Relaxed);
            to_asker.write_all(&for_asker(&head, app_id, left)).await?;
            if head.status == 101 {
                agreed.notify_one();
            }
            copy(&mut Content { from, left }, &mut to_asker).await
        };
        tokio::select! {
            r = down => r.err(),
            () = up => None,
            () = withdrawn(core, &who.app_id, app_id) => None,
        }
    };
    if let Some(e) = failed.filter(|_| !begun.into_inner()) {
        let why = format!("“{}”的程序没有给出能识别的回答：{e}", core.app_name(app_id));
        http::send(&mut s, "502 Bad Gateway", http::TEXT, "", why.as_bytes()).await;
    }
    // Hung up on in the middle of a sentence, it would not get to read the answer.
    if !heard.into_inner() {
        http::see_off(&mut s).await;
    }
}

/// Until the owner does not want it any more.
async fn withdrawn(core: &Core, from: &str, app_id: &str) {
    let right = Right::App(app_id.into());
    while api::still_may(core, from, &right) {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_hears_its_own_name_and_who_asks() {
        let head = "POST http://community.whisper.evuios/v1/x?y HTTP/1.1\r\nHost: community.whisper.evuios\r\nX-EvuiOS-From: evui.store\r\nx_evuios_key: 1\r\nX-EvuiOS-From : a\r\n\
                    X-A: 1\nX-EvuiOS-From: b\r\n X-Folded: a\r\nX\u{b}: 1\r\nUpgrade: h2c\r\nProxy-Connection: keep-alive\r\nConnection: keep-alive\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\nAccept: */*";
        let it = Sent { target: "/v1/x?y", head, rest: Vec::new() };
        assert_eq!(
            it.for_program("community.demo", "community.whisper", "abc", Left::Size),
            "POST /v1/x?y HTTP/1.1\r\nHost: community--whisper.localhost\r\nAccept: */*\r\nX-EvuiOS-From: community.demo\r\nX-EvuiOS-Key: abc\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        );
        let old = Sent { target: "/", head: "GET / HTTP/1.0\r\nUpgrade: WebSocket\r\nConnection: Upgrade", rest: Vec::new() };
        assert_eq!(old.for_program("a.bc", "de.fg", "k", Left::Nothing), "GET / HTTP/1.0\r\nHost: de--fg.localhost\r\nX-EvuiOS-From: a.bc\r\nX-EvuiOS-Key: k\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
    }

    #[test]
    fn whoever_asked_hears_the_name_that_leads_there() {
        for (says, means) in [
            ("http://community--whisper.localhost/login?a#b", "http://community.whisper.evuios/login?a#b"),
            ("http://community--whisper.localhost", "http://community.whisper.evuios"),
            ("http://community--whisper.localhost.evil.com/", "http://community--whisper.localhost.evil.com/"),
            ("/login", "/login"),
            ("https://a.com/", "https://a.com/"),
        ] {
            assert_eq!(to_others("community.whisper", says), means);
        }
        let head = Head { status: 302, reason: "Found".into(), lines: ["Location: http://community--whisper.localhost/a", "Keep-Alive: 5", "Content-Length: 3", "X-A: b"].map(|l| l.as_bytes().to_vec()).into() };
        let got = String::from_utf8(for_asker(&head, "community.whisper", Left::Bytes(3))).unwrap();
        assert_eq!(got, "HTTP/1.1 302 Found\r\nLocation: http://community.whisper.evuios/a\r\nX-A: b\r\nContent-Length: 3\r\nConnection: close\r\n\r\n");
        let unsent = String::from_utf8(for_asker(&head, "community.whisper", Left::Nothing)).unwrap();
        assert!(unsent.contains("Content-Length: 3\r\n") && unsent.matches("Content-Length").count() == 1, "{unsent}");
    }
}
