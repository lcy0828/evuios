//! What a program has of EvuiOS while it runs: the public interface, as its page has it, and for one in
//! a [`cage`](crate::cage) the only way out into the network. All of it is behind one port.
//!
//! Where a connection may lead is decided as for `net.fetch`: to the websites that the manifest names,
//! and with `network.local` to things nearby. What goes over it is between the program and them.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use evpkg_spec::{Cap, is_like_app};
use evuios_api::{ApiError, CallRequest, Context, ErrorCode, reply};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

use crate::api::{self, Caller, Found};
use crate::core::Core;
use crate::http::{self, Request};
use crate::partners::Right;
use crate::service::{self, Sent};
use crate::session::random_hex;
use crate::wire::{self, Line};
use crate::{devices, events, fetch, qr_pocket};

/// More than a browser opens. Whoever comes after that has to wait.
const AT_ONCE: usize = 256;
const HEAD_TIME: Duration = Duration::from_secs(20);
/// Anything longer waits for its share of the memory.
const SMALL_BODY: usize = 64 * 1024;

/// Closes when dropped, with everything that goes through it.
pub struct ProgramDoor {
    port: u16,
    key: String,
    way_out: bool,
    answering: JoinHandle<()>,
}

impl Drop for ProgramDoor {
    fn drop(&mut self) {
        self.answering.abort();
    }
}

struct Inside {
    core: Arc<Core>,
    who: Caller,
    key: String,
    way_out: bool,
}

/// `way_out`: whoever comes here has no other network. Has to be called where tokio runs.
pub fn open(core: &Arc<Core>, app_id: &str, listener: std::net::TcpListener, way_out: bool) -> io::Result<ProgramDoor> {
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let listener = TcpListener::from_std(listener)?;
    let key = random_hex::<24>();
    let who = Caller { app_id: app_id.into(), ctx: Context::Program, session: None };
    let at = Arc::new(Inside { core: core.clone(), who, key: key.clone(), way_out });
    let answering = tokio::spawn(async move {
        let mut all = JoinSet::new();
        loop {
            while all.len() >= AT_ONCE {
                all.join_next().await;
            }
            tokio::select! {
                Some(_) = all.join_next() => {}
                new = listener.accept() => match new {
                    Ok((s, _)) => drop(all.spawn(serve(s, at.clone()))),
                    // Out of file handles, for example.
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                },
            }
        }
    });
    Ok(ProgramDoor { port, key, way_out, answering })
}

impl ProgramDoor {
    /// What the program finds in its environment. Most things that speak HTTP know these names.
    pub fn environment(&self) -> Vec<(&'static str, String)> {
        let here = format!("127.0.0.1:{}", self.port);
        let mut all = vec![("EVUIOS_API", format!("http://{here}/{}", self.key))];
        if self.way_out {
            all.extend(["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"].map(|k| (k, format!("http://{here}"))));
            // The `h`: names are looked up out here.
            all.extend(["ALL_PROXY", "all_proxy"].map(|k| (k, format!("socks5h://{here}"))));
            all.extend(["NO_PROXY", "no_proxy"].map(|k| (k, "localhost,127.0.0.1,::1".into())));
            all.push(("NODE_USE_ENV_PROXY", "1".into()));
        }
        all
    }
}

async fn serve(mut s: TcpStream, at: Arc<Inside>) {
    let _ = s.set_nodelay(true);
    let come = async {
        let mut first = [0u8];
        if s.peek(&mut first).await.is_ok_and(|n| n == 0) || at.way_out && first[0] == 5 {
            return Ok(None);
        }
        http::read_text(&mut s).await
    };
    let (head, rest) = match tokio::time::timeout(HEAD_TIME, come).await {
        Ok(Ok(Some(x))) => x,
        Ok(Ok(None)) => return socks(s, &at).await,
        Ok(Err(status)) => return http::send(&mut s, status, http::TEXT, "", b"").await,
        Err(_) => return,
    };
    let mut words = head.split("\r\n").next().unwrap_or_default().split(' ');
    let (method, target) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    // Whoever has a network of its own still finds other apps only here.
    let leads = at.way_out || is_like_app(target);
    match method {
        "CONNECT" if leads => tunnel(s, &at, target, rest).await,
        _ if leads && target.to_ascii_lowercase().starts_with("http://") => forward(s, &at, method, target, &head, rest).await,
        _ => match http::understand(head, rest) {
            Ok(mut req) => {
                interface(&mut s, &mut req, &at).await;
                if req.unread > 0 {
                    http::see_off(&mut s).await;
                }
            }
            Err(status) => http::send(&mut s, status, http::TEXT, "", b"").await,
        },
    }
}

// ---------------------------------------------------------------- the interface

async fn interface(s: &mut TcpStream, req: &mut Request, at: &Inside) {
    let core = &at.core;
    let what = req.path.strip_prefix('/').and_then(|p| p.split_once('/')).filter(|(k, _)| qr_pocket::verify_pocket_token(&at.key, k)).map(|(_, what)| what.to_owned());
    match (req.method.as_str(), what.as_deref()) {
        ("POST", Some("call")) => {
            if req.unread > http::MAX_BODY {
                let why = ApiError::invalid("一次最多发送 33 MB");
                http::send_json(s, 413, "", &reply("", Err(why))).await;
                return;
            }
            let read_ok = tokio::time::timeout(Duration::from_secs(30), async {
                if req.unread > SMALL_BODY {
                    req.room = core.doors.room(req.unread).await;
                }
                http::read_body(s, req).await
            })
            .await
            .unwrap_or(false);
            if !read_ok {
                req.unread = 0;
                return;
            }
            let (id, r) = match req.json::<CallRequest>() {
                Some(c) => (c.id.clone(), api::call(core, &at.who, c).await),
                None => (String::new(), Err(ApiError::invalid("请求格式有误，应为 {\"method\": \"…\", \"params\": {…}}"))),
            };
            http::send_json(s, r.as_ref().map_or_else(|e| e.code.http_status(), |_| 200), "", &reply(&id, r)).await;
        }
        ("GET", Some("events")) => events::app(s, req, core, at.who.clone()).await,
        (_, Some(_)) => http::send_json(s, 404, "", &reply("", Err(ApiError::new(ErrorCode::NotSupported, "只有 POST $EVUIOS_API/call 和 GET $EVUIOS_API/events")))).await,
        _ => http::send_json(s, 404, "", &reply("", Err(ApiError::new(ErrorCode::NotSupported, "地址要以环境变量 EVUIOS_API 的内容开头")))).await,
    }
}

// ---------------------------------------------------------------- the way out

fn address(host: &str, port: u16) -> String {
    if port == 443 { format!("https://{host}/") } else { format!("http://{host}:{port}/") }
}

/// Leads to `host`, if the app may go there.
async fn reach(at: &Inside, host: &str, port: u16) -> Result<(Line, Cap), ApiError> {
    let core = &at.core;
    let url = address(host, port);
    let work = async {
        let m = core.apps.manifest(&at.who.app_id).ok_or(ErrorCode::SessionExpired)?;
        api::permit(core, &m, "net.fetch", &json!({"url": url}), &at.who).await?;
        let Found::Net { at: found, cap, .. } = api::find(core, &m, &at.who, &url).await? else { return Err(ErrorCode::NotSupported.into()) };
        let line = wire::connect(&found, None, host).await.map_err(|why| {
            if cap == Cap::NetworkLocal {
                devices::forget_address(core, found[0]);
            }
            ApiError::new(ErrorCode::NetworkFailed, why)
        })?;
        Ok((line, cap))
    };
    // Most programs only say that something did not work.
    let r: Result<_, ApiError> = work.await;
    r.inspect_err(|e| core.logs.once(&at.who.app_id, "warn", &format!("连接 {host}:{port} → {}：{}", e.code.wire(), e.message)))
}

/// Both ways, until one side ends it or the owner does.
async fn pass(mut s: TcpStream, mut line: Line, at: &Inside, cap: Cap) {
    let core = &at.core;
    let withdrawn = async {
        let fetch = evuios_api::method("net.fetch");
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let may = |m| fetch.is_some_and(|f| api::may_with(core, &m, f, cap, &at.who));
            if core.is_stopped() || !core.apps.manifest(&at.who.app_id).is_some_and(may) {
                return;
            }
        }
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut s, &mut line) => {}
        () = withdrawn => {}
    }
}

/// A program that believes to be connected with another app: what it asks for shows whether it may.
async fn to_app(mut s: TcpStream, at: &Inside, app_id: &str, begun: Vec<u8>) {
    match tokio::time::timeout(HEAD_TIME, http::read_on(&mut s, begun)).await {
        Ok(Ok(Some((head, rest)))) => {
            let target = head.split("\r\n").next().unwrap_or_default().split(' ').nth(1).unwrap_or_default();
            service::pass(s, &at.core, &at.who, app_id, Sent { target, head: &head, rest }).await;
        }
        Ok(Err(status)) => http::send(&mut s, status, http::TEXT, "", b"").await,
        _ => {}
    }
}

const CONNECTED: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";

/// `CONNECT host:port`, which is how anything encrypted goes through an HTTP proxy, and with some
/// programs everything else too.
async fn tunnel(mut s: TcpStream, at: &Inside, target: &str, rest: Vec<u8>) {
    let Some((host, Ok(port))) = target.rsplit_once(':').map(|(h, p)| (h, p.parse())) else {
        return http::send(&mut s, "400 Bad Request", http::TEXT, "", "CONNECT 后面应为 主机:端口".as_bytes()).await;
    };
    if let Right::App(id) = api::right_at(&address(host, port)) {
        if s.write_all(CONNECTED).await.is_ok() {
            to_app(s, at, &id, rest).await;
        }
        return;
    }
    match reach(at, host, port).await {
        Err(e) => http::send(&mut s, http::status_line(e.code.http_status()), http::TEXT, "", e.message.as_bytes()).await,
        Ok((mut line, cap)) => {
            if s.write_all(CONNECTED).await.is_ok() && line.write_all(&rest).await.is_ok() {
                pass(s, line, at, cap).await;
            }
        }
    }
}

/// `GET http://host/path`: what an HTTP proxy is asked for when nothing is encrypted.
async fn forward(mut s: TcpStream, at: &Inside, method: &str, url: &str, head: &str, rest: Vec<u8>) {
    if let (Right::App(id), Ok((_, target))) = (api::right_at(url), fetch::split_target(url)) {
        return service::pass(s, &at.core, &at.who, &id, Sent { target: &target, head, rest }).await;
    }
    let go = async {
        let (host, port) = fetch::split_url(url)?;
        let (authority, path) = fetch::split_target(url)?;
        let (line, cap) = reach(at, &host, port).await?;
        Ok::<_, ApiError>((line, cap, authority, path))
    };
    let (mut line, cap, authority, path) = match go.await {
        Ok(x) => x,
        Err(e) => {
            http::send(&mut s, http::status_line(e.code.http_status()), http::TEXT, "", e.message.as_bytes()).await;
            // Hung up on while it still hands something over, it would not get to read that.
            return http::see_off(&mut s).await;
        }
    };
    let given: Vec<(&str, &str)> = head.split("\r\n").skip(1).filter_map(|l| Some((l.split_once(':')?.0.trim(), l))).collect();
    let is = |name: &str, one: &[&str]| one.iter().any(|o| name.eq_ignore_ascii_case(o));
    let mut all = format!("{method} {path} HTTP/1.1\r\nHost: {authority}\r\n");
    for (_, l) in given.iter().filter(|(k, _)| !is(k, &["host", "connection", "keep-alive", "proxy-connection", "proxy-authorization"])) {
        all.push_str(l);
        all.push_str("\r\n");
    }
    // The next request may be for somebody else, so this connection is only for one.
    all.push_str(if given.iter().any(|(k, _)| is(k, &["upgrade"])) { "Connection: Upgrade\r\n\r\n" } else { "Connection: close\r\n\r\n" });
    if line.write_all(&[all.as_bytes(), &rest].concat()).await.is_ok() {
        pass(s, line, at, cap).await;
    }
}

/// SOCKS5, for everything that is not HTTP. Only connections: there is no way out for single packets.
async fn socks(mut s: TcpStream, at: &Inside) {
    const DONE: u8 = 0;
    const FAILED: u8 = 1;
    const REFUSED: u8 = 2;
    const NOBODY: u8 = 4;
    const NOT_THIS: u8 = 7;
    let answer = |code: u8| [5, code, 0, 1, 0, 0, 0, 0, 0, 0];
    let asked = async {
        let mut two = [0u8; 2];
        s.read_exact(&mut two).await?;
        let mut ways = vec![0u8; two[1] as usize];
        s.read_exact(&mut ways).await?;
        // Nobody else can come here, so nobody has to say who they are.
        s.write_all(&[5, if ways.contains(&0) { 0 } else { 0xff }]).await?;
        let mut four = [0u8; 4];
        s.read_exact(&mut four).await?;
        let host = match four[3] {
            1 => std::net::Ipv4Addr::from(s.read_u32().await?).to_string(),
            4 => format!("[{}]", std::net::Ipv6Addr::from(s.read_u128().await?)),
            3 => {
                let mut name = vec![0u8; s.read_u8().await? as usize];
                s.read_exact(&mut name).await?;
                String::from_utf8(name).map_err(io::Error::other)?
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        Ok::<_, io::Error>((four[1], host, s.read_u16().await?))
    };
    let Ok(Ok((what, host, port))) = tokio::time::timeout(HEAD_TIME, asked).await else { return };
    let code = if what != 1 {
        NOT_THIS
    } else if let Right::App(id) = api::right_at(&address(&host, port)) {
        if s.write_all(&answer(DONE)).await.is_ok() {
            to_app(s, at, &id, Vec::new()).await;
        }
        return;
    } else {
        match reach(at, &host, port).await {
            Ok((line, cap)) => {
                if s.write_all(&answer(DONE)).await.is_ok() {
                    pass(s, line, at, cap).await;
                }
                return;
            }
            Err(e) => match e.code {
                ErrorCode::NetworkFailed => NOBODY,
                ErrorCode::PermissionRequired | ErrorCode::PermissionDenied | ErrorCode::NotDeclared | ErrorCode::NetworkBlocked => REFUSED,
                _ => FAILED,
            },
        }
    };
    let _ = s.write_all(&answer(code)).await;
}
