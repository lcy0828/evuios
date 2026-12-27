//! From the page of an app to the program of the same app, and back.
//!
//! An app's site gives out what is in its package. With `native.port` in the manifest, everything else
//! is asked of its program: pages, data, uploads, WebSockets. Nothing is kept on the way and nothing has
//! a limit, because both ends belong to one app. Two things are looked at. Who asks: no other website
//! may. And what the program says about the site as a whole, because there EvuiOS has the last word.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evpkg_spec::Manifest;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::core::Core;
use crate::exchange::{self, Content, Head, Left};
use crate::http::{self, Request};
use crate::native::Place;
use crate::shell;

/// One that has just been started needs a moment before it listens.
const LISTENS_WITHIN: Duration = Duration::from_secs(15);
/// By then a page has shown where its head is, if it has one.
const MAX_START: usize = 16 * 1024;
const PIECE: usize = 32 * 1024;

/// Shows the program that a request comes from EvuiOS: [`Place::key`].
pub const KEY: &str = "X-EvuiOS-Key";
/// About one connection and not about what goes over it.
pub const HOP: &[&str] = &["connection", "keep-alive", "proxy-", "te", "trailer", "transfer-encoding", "upgrade"];
/// Whoever opens a page gets a new one each time, as text that something can be put into.
const NOT_FOR_A_PAGE: &[&str] = &["accept-encoding", "if-", "range"];
/// Far away the browser adds the key to EvuiOS itself, and a proxy in front of it who the owner is and
/// where. None of that is for an app.
const ABOUT_THE_OWNER: &[&str] = &[
    "cookie", "origin", "via", "forwarded", "true-client-ip", "cdn-", "cf-", "gap-", "ngrok-", "remote-", "tailscale-", "x-amzn-", "x-auth-request-", "x-authentik-", "x-client-",
    "x-forwarded-", "x-goog-", "x-ms-", "x-original-", "x-pomerium-", "x-real-ip", "x-vouch-",
];
/// What a page may do on its site and who may show it.
const OURS: &[&str] = &["content-security-policy", "x-frame-options", "strict-transport-security"];
/// Far away the page is on the site of EvuiOS, and so is whoever these speak to: the browser, or a proxy.
const ABOUT_THE_SITE: &[&str] = &[
    "accept-ch", "access-control-", "alt-svc", "clear-site-data", "content-security-policy-", "cross-origin-", "nel", "origin-agent-cluster", "public-key-pins", "referrer-policy", "report-to",
    "reporting-endpoints", "service-worker-allowed", "set-cookie", "www-authenticate", "x-accel-", "x-lighttpd-", "x-reproxy-", "x-sendfile",
];
/// A page with a session in it is good for one time.
const ABOUT_ITS_AGE: &[&str] = &["accept-ranges", "age", "cache-control", "content-length", "etag", "expires", "last-modified"];

/// Names that end in `-` stand for all that begin like that.
pub fn is_one_of(name: &str, all: &[&str]) -> bool {
    all.iter().any(|a| name == *a || a.ends_with('-') && name.starts_with(a))
}

/// A request for a program.
pub struct To {
    m: Manifest,
    port: u16,
    /// Empty on the app's own site in the car, otherwise the path of its sandboxed frame.
    base: String,
}

/// `None` when it is not for one: the app has no such program, or what is asked for is in the package.
pub fn meant_for(core: &Core, req: &Request, app_id: &str, base: &str) -> Option<To> {
    let m = core.apps.manifest(app_id)?;
    let port = m.native.as_ref()?.port?;
    let rel = req.path.strip_prefix(base)?.strip_prefix('/')?;
    // On its own site these are EvuiOS's, in every app.
    if base.is_empty() && (rel.starts_with("api/v2/") || rel.starts_with("sdk/v1/")) {
        return None;
    }
    if req.is_get() && shell::packed(&core.apps.dir(app_id)?, m.ui.as_ref()?, rel, opens_a_page(req)).is_some() {
        return None;
    }
    Some(To { m, port, base: base.to_owned() })
}

/// Far away, over a connection that is not encrypted, a browser does not say so. But it asks for nothing
/// else with these words.
fn opens_a_page(req: &Request) -> bool {
    match req.header("sec-fetch-mode") {
        Some(mode) => mode == "navigate",
        None => req.header("accept").is_some_and(|a| a.contains("application/xhtml+xml")),
    }
}

/// On its own site: only its own pages talk to its program. Others may open one, which tells them nothing.
fn may_ask(req: &Request) -> bool {
    match (req.header("sec-fetch-site"), req.header("origin")) {
        (Some("same-origin" | "none"), _) => true,
        (Some(_), _) => req.is_get() && opens_a_page(req),
        // Browsers leave the first out for WebSockets, and always say the second.
        (None, Some(o)) => o.strip_prefix("http://").is_some_and(|o| Some(o) == req.header("host")),
        (None, None) => req.header("upgrade").is_none(),
    }
}

/// Waits for a program that is just coming up. `Err`: why it cannot be asked, or nothing if it is not
/// running, for which it has a reason of its own.
pub async fn reach(core: &Core, app_id: &str, port: u16) -> Result<(Arc<Place>, TcpStream), String> {
    let until = Instant::now() + LISTENS_WITHIN;
    loop {
        match core.native.place(app_id) {
            Some(p) => {
                if let Ok(s) = p.connect(port).await {
                    return Ok((p, s));
                }
            }
            None if core.native.is_starting(app_id) => {}
            None => return Err(String::new()),
        }
        if Instant::now() >= until {
            return Err(format!("程序在运行，但没有在 127.0.0.1:{} 上等待连接。端口要和清单里的 native.port 一致", port));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Instead of the program's answer. `why` is empty when it does not run.
async fn no_answer(s: &mut TcpStream, req: &Request, core: &Core, to: &To, status: u16, why: &str) {
    if !why.is_empty() {
        core.logs.once(&to.m.app_id, "warn", why);
    }
    if opens_a_page(req) {
        return shell::no_program(s, core, &to.m, &to.base, req.header("host").unwrap_or_default(), why).await;
    }
    let view = core.native.view(core, &to.m.app_id);
    let why = if why.is_empty() { format!("应用自带的程序没有运行。{}", view["reason"].as_str().unwrap_or_default()) } else { why.to_owned() };
    http::send_json(s, status, if to.base.is_empty() { "" } else { http::ANY_ORIGIN }, &json!({"error": {"message": why}})).await;
}

/// Brings the request to the program and its answer back.
pub async fn pass(s: &mut TcpStream, req: &mut Request, core: &Arc<Core>, to: To) {
    if to.base.is_empty() && !may_ask(req) {
        return http::send_json(s, 403, "", &json!({"error": {"message": "应用的程序只回答它自己的页面"}})).await;
    }
    if core.is_stopped() {
        return http::send(s, "503 Service Unavailable", http::TEXT, "", "应用已暂停".as_bytes()).await;
    }
    let (place, mut program) = match reach(core, &to.m.app_id, to.port).await {
        Ok(p) => p,
        Err(why) => return no_answer(s, req, core, &to, 503, &why).await,
    };
    http::come_in(s, req).await;
    let ask = [asked(req, &to, &place.key).as_bytes(), &req.body].concat();
    let (opens, head_only, stays) = (opens_a_page(req), req.method == "HEAD", req.header("upgrade").is_some());
    let host = req.header("host").unwrap_or_default().to_owned();
    let mut begun = false;
    let done = {
        let (mut from_page, mut to_page) = s.split();
        let (from_program, mut to_program) = program.split();
        let unread = &mut req.unread;
        let up = async {
            let mut fine = to_program.write_all(&ask).await.is_ok();
            let mut buf = vec![0u8; PIECE];
            loop {
                let most = if *unread > 0 { PIECE.min(*unread) } else { PIECE };
                // Nothing else is asked on this connection, so what comes after that is the end of it.
                let Ok(n @ 1..) = from_page.read(&mut buf[..most]).await else { return };
                if stays || *unread > 0 {
                    // Some answer before they have everything. The page still has to get rid of it.
                    fine = fine && to_program.write_all(&buf[..n]).await.is_ok();
                }
                *unread = unread.saturating_sub(n);
            }
        };
        let down = async {
            let mut from = BufReader::with_capacity(PIECE, from_program);
            let head = exchange::read_head(&mut from).await?;
            let headers = head.headers();
            let _viewer = (head.status == 200 && !to.base.is_empty() && headers.get("x-evuios-viewing").is_some_and(|v| v == "screen")
                && core.preinstalled.upgrade_channel(&to.m.app_id) && core.apps.get(&to.m.app_id).is_some_and(|a| a.official))
                .then(|| crate::media::Viewer::start(core, "车机屏幕", &to.m.app_id));
            let left = if head.status == 101 { Left::UntilClosed } else { exchange::length_of(head_only, head.status, &headers)? };
            let mut content = Content { from, left };
            let says = |name: &str, what: &str| headers.get(name).is_some_and(|v| v.to_ascii_lowercase().starts_with(what));
            let is_page = opens
                && left != Left::Nothing
                && matches!(head.status, 200..=299 | 400..=599)
                && (says("content-type", "text/html") || !headers.contains_key("content-type"))
                && !headers.contains_key("content-encoding")
                && !says("content-disposition", "attachment");
            let mut next = None;
            if is_page {
                let mut start = Vec::new();
                let at = loop {
                    match shell::first_place(&start) {
                        Err(_) if start.len() < MAX_START => {}
                        Ok(at) | Err(at) => break at,
                    }
                    match content.read(PIECE).await? {
                        Some(b) => start.extend(b),
                        None => break shell::first_place(&start).unwrap_or_else(|at| at),
                    }
                };
                start.splice(at..at, shell::introduction(core, &to.m, &to.base).into_bytes());
                next = Some(start);
            }
            let sized = is_page || left == Left::Size;
            begun = true;
            to_page.write_all(&answered(core, &to, &host, &head, sized, is_page)).await?;
            loop {
                let Some(b) = (if next.is_some() { next.take() } else { content.read(PIECE).await? }) else { break };
                if sized {
                    to_page.write_all(&[format!("{:x}\r\n", b.len()).as_bytes(), &b, b"\r\n"].concat()).await?;
                } else {
                    to_page.write_all(&b).await?;
                }
            }
            if sized { to_page.write_all(b"0\r\n\r\n").await } else { Ok(()) }
        };
        tokio::select! {
            r = down => r,
            () = up => Ok(()),
            () = frame_gone(core, &to) => Ok(()),
        }
    };
    match done {
        Err(e) if !begun => {
            let why = match e.kind() {
                io::ErrorKind::UnexpectedEof => "程序没有回答就断开了连接".into(),
                io::ErrorKind::InvalidData => "程序的回答不是 HTTP".into(),
                _ => format!("和程序的连接中断了：{e}"),
            };
            no_answer(s, req, core, &to, 502, &why).await;
        }
        // What the page has said meanwhile would otherwise take the last words of the program with it.
        Ok(()) if stays => http::see_off(s).await,
        _ => {}
    }
}

/// Far away the frame around a page can be closed while something of it is still open.
async fn frame_gone(core: &Core, to: &To) {
    let Some(key) = to.base.strip_prefix("/app/") else { return std::future::pending().await };
    while core.sessions.app_of_frame(key).is_some() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The request as the program gets it.
fn asked(req: &Request, to: &To, key: &str) -> String {
    let far = !to.base.is_empty();
    let opens = opens_a_page(req);
    let target = req.head.split(' ').nth(1).unwrap_or_default();
    let mut all = format!("{} {} HTTP/1.1\r\n", req.method, target.strip_prefix(&*to.base).unwrap_or(target));
    for (name, line) in req.lines() {
        let name = name.to_ascii_lowercase();
        // Those for whoever stands in front of EvuiOS. A browser sends them by itself.
        let by_itself = || line.split_once(':').is_some_and(|(_, v)| ["basic", "digest", "negotiate", "ntlm"].contains(&v.split_whitespace().next().unwrap_or_default().to_ascii_lowercase().as_str()));
        let left_out = is_one_of(&name, HOP)
            || is_one_of(&name, &["expect", "x-evuios-"])
            || opens && is_one_of(&name, NOT_FOR_A_PAGE)
            || far && (is_one_of(&name, ABOUT_THE_OWNER) || name == "authorization" && by_itself());
        if !(left_out || line.contains(['\r', '\n'])) {
            all.push_str(line);
            all.push_str("\r\n");
        }
    }
    if far {
        all.push_str(&format!("X-Forwarded-Prefix: {}\r\n", to.base));
    }
    // This header, like the page key, is always generated here. App-to-app calls
    // have neither a car page nor a remote frame and cannot impersonate either.
    if to.m.native.as_ref().is_some_and(|n| n.root) {
        all.push_str(if far { "X-EvuiOS-View: remote\r\n" } else { "X-EvuiOS-View: car\r\n" });
    }
    all.push_str(&format!("{KEY}: {key}\r\n"));
    match req.header("upgrade") {
        Some(to) => all.push_str(&format!("Connection: Upgrade\r\nUpgrade: {to}\r\n\r\n")),
        None => all.push_str("Connection: close\r\n\r\n"),
    }
    all
}

/// The first lines of its answer as the page gets them.
fn answered(core: &Core, to: &To, host: &str, head: &Head, sized: bool, is_page: bool) -> Vec<u8> {
    let far = !to.base.is_empty();
    let mut all = format!("HTTP/1.1 {} {}\r\n", head.status, head.reason.replace('\r', "")).into_bytes();
    let mut has_type = false;
    for l in &head.lines {
        let name = String::from_utf8_lossy(l.split(|b| *b == b':').next().unwrap_or_default()).trim().to_ascii_lowercase();
        let left_out = is_one_of(&name, HOP) || is_one_of(&name, OURS) || sized && name == "content-length" || is_page && is_one_of(&name, ABOUT_ITS_AGE) || far && is_one_of(&name, ABOUT_THE_SITE);
        if left_out || !l.contains(&b':') || l.contains(&b'\r') {
            continue;
        }
        has_type |= name == "content-type";
        if far && name == "location" {
            let there = String::from_utf8_lossy(&l[l.iter().position(|b| *b == b':').unwrap_or(0) + 1..]).trim().to_owned();
            all.extend_from_slice(format!("Location: {}\r\n", moved(&there, &to.base, host)).as_bytes());
        } else if name == "set-cookie" {
            all.extend_from_slice(&kept_in_a_frame(l));
            all.extend_from_slice(b"\r\n");
        } else {
            all.extend_from_slice(l);
            all.extend_from_slice(b"\r\n");
        }
    }
    if head.status == 101 {
        let to = head.headers().get("upgrade").cloned().unwrap_or_default();
        all.extend_from_slice(format!("Connection: Upgrade\r\nUpgrade: {to}\r\n\r\n").as_bytes());
        return all;
    }
    let mut more = shell::app_headers(core, &to.m, !far, host);
    if far {
        more.push_str(http::ANY_ORIGIN);
        // Its address has the key to the frame in it.
        more.push_str("Referrer-Policy: same-origin\r\nX-Accel-Buffering: no\r\n");
    }
    if is_page {
        more.push_str("Cache-Control: no-store\r\n");
        if !has_type {
            more.push_str("Content-Type: text/html\r\n");
        }
    }
    if sized {
        more.push_str("Transfer-Encoding: chunked\r\n");
    }
    more.push_str("Connection: close\r\n\r\n");
    all.extend_from_slice(more.as_bytes());
    all
}

/// The page is in a frame on the desk of EvuiOS. To the browser that is another website, and there it
/// only keeps a cookie that says so. Its usual job, keeping other websites out, is done by [`may_ask`].
/// The SDK does the same for `document.cookie`.
fn kept_in_a_frame(line: &[u8]) -> Vec<u8> {
    let mut all = Vec::new();
    for (i, part) in line.split(|b| *b == b';').enumerate() {
        let name = String::from_utf8_lossy(part.split(|b| *b == b'=').next().unwrap_or_default()).trim().to_ascii_lowercase();
        // The site of an app has only one name, whatever the program is called elsewhere.
        if i > 0 && is_one_of(&name, &["domain", "partitioned", "samesite", "secure"]) {
            continue;
        }
        all.extend_from_slice(if i > 0 { b";" } else { b"" });
        all.extend_from_slice(part);
    }
    all.extend_from_slice(b"; SameSite=None; Secure; Partitioned");
    all
}

/// A program does not know that its root is somewhere below another one, unless it asks for
/// `X-Forwarded-Prefix`.
fn moved(there: &str, base: &str, host: &str) -> String {
    let here = ["http://", "https://"].iter().find_map(|s| there.strip_prefix(s)?.strip_prefix(host)).filter(|r| !host.is_empty() && (r.is_empty() || r.starts_with(['/', '?', '#'])));
    match here.unwrap_or(there) {
        "" => format!("{base}/"),
        p if p.starts_with(&format!("{base}/")) => p.to_owned(),
        p if p.starts_with('/') && !p.starts_with("//") || here.is_some() => format!("{base}{}{p}", if p.starts_with('/') { "" } else { "/" }),
        p => p.to_owned(),
    }
}
