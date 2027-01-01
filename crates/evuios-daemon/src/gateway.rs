//! Every connection arrives here. First where it comes from, then which site it asks for, and only
//! then what it wants. Large content is let in only for those who hold a key.
//!
//! One port is for the car's screen and for the links that a phone scans off it. Everybody else has
//! the other one, the remote entrance, and needs the owner's passcode there.
//!
//! `<app>.localhost` is an app's own site: its files, the public interface and nothing else.
//! `127.0.0.1` (and the owner's private network) is EvuiOS itself: store, settings and the frame
//! around apps. An app never holds the key to that side.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use evpkg_spec::{Cap, DrivingRule, app_id_from_host_label};
use evuios_api::{ApiError, CallRequest, Context, ErrorCode, reply};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::api::{self, Caller};
use crate::bus::To;
use crate::core::Core;
use crate::fetch::{self, AppRequest};
use crate::http::{self, Request};
use crate::privacy::{self, Way};
use crate::session::Session;
use crate::{asks, backup, browser, events, files, live, media, qr_pocket, receive, relay, shell, store, system, to_phone, usage};

const PREFLIGHT: &str = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
    Access-Control-Allow-Headers: Content-Type, X-EvuiOS-Session, X-EvuiOS-Fetch, Range\r\nAccess-Control-Max-Age: 600\r\nConnection: close\r\n\r\n";
/// For the frame of an app, which has no origin, and the program of the same app.
const PREFLIGHT_ANY: &str = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: *\r\n\
    Access-Control-Allow-Headers: *, Authorization\r\nAccess-Control-Max-Age: 600\r\nConnection: close\r\n\r\n";
const HEAD_TIME: Duration = Duration::from_secs(20);
const BODY_TIME: Duration = Duration::from_secs(60);
/// What anyone may send. More only with a key that EvuiOS has given out.
const SMALL_BODY: usize = 64 * 1024;

/// Which port somebody came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Door {
    Screen,
    Remote,
}

pub async fn serve(mut s: TcpStream, peer: SocketAddr, door: Door, core: Arc<Core>) {
    let ip = peer.ip().to_canonical();
    let on_screen = door == Door::Screen && browser::is_there(&core, &s).await;
    let Some(_seat) = core.doors.enter((!on_screen).then_some(ip)) else { return };
    let _ = s.set_nodelay(true);
    let mut req = match tokio::time::timeout(HEAD_TIME, http::read_head(&mut s)).await {
        Ok(Ok(Some(r))) => r,
        Ok(Err(status)) => {
            http::send(&mut s, status, http::TEXT, "", b"").await;
            return http::see_off(&mut s).await;
        }
        _ => return,
    };
    answer(&mut s, &mut req, &core, door, on_screen, ip).await;
    if req.unread > 0 {
        http::see_off(&mut s).await;
    }
}

/// Lets the content in, if whoever sends it may send that much. Otherwise the request goes on without
/// it and gets the answer that the missing key deserves. `false`: there is nothing left to do.
async fn take_content(s: &mut TcpStream, req: &mut Request, core: &Core) -> bool {
    if is_file(req) {
        return !has_key(req, core) || take_file(s, req, core).await;
    }
    let len = req.size();
    if len > http::MAX_BODY {
        let why = ApiError::invalid("一次最多发送 33 MB。更大的内容请先用 files.write 分几次存成文件，请求网站时在 body_parts 里写 file");
        http::send_json(s, 413, http::ANY_ORIGIN, &reply("", Err(why))).await;
        return false;
    }
    if len > SMALL_BODY && !has_key(req, core) {
        req.body = Vec::new();
        return true;
    }
    let read = async {
        if len > SMALL_BODY {
            req.room = core.doors.room(len).await;
        }
        http::read_body(s, req).await
    };
    let here = tokio::time::timeout(BODY_TIME, read).await.unwrap_or(false);
    if !here {
        req.unread = 0;
    }
    here
}

/// As large as whoever sends it wants, and as there is room for.
fn is_file(req: &Request) -> bool {
    let package = matches!(req.path.as_str(), "/api/v2/system/upload" | "/api/v2/phone/package");
    req.method == "POST" && (package || req.path.starts_with("/phone/ask/") && req.header("x-evuios-name").is_some())
}

/// The same as [`take_content`], onto the disk.
async fn take_file(s: &mut TcpStream, req: &mut Request, core: &Core) -> bool {
    // All of it has been here before, and only the answer was lost.
    if numbered(req).is_some_and(|(who, n)| core.once.knows(&who, n)) {
        return true;
    }
    let mut look = |have: u64, all: Option<u64>| usage::may_store(core, all.unwrap_or(have) - have);
    let got = match look(0, Some(req.size() as u64)) {
        Ok(()) => receive::content(s, req, &core.apps.receiving(), &mut look).await,
        Err(e) => Err(e),
    };
    match got {
        Ok(Some(f)) => {
            req.file = Mutex::new(Some(f));
            true
        }
        Ok(None) => {
            req.unread = 0;
            false
        }
        Err(e) => {
            http::send_json(s, 422, "", &json!({"error": {"message": e.message}})).await;
            false
        }
    }
}

/// Only decides how much is read. What the key is good for is checked where it is used.
fn has_key(req: &Request, core: &Core) -> bool {
    let is = |header: &str, key: &str| req.header(header).is_some_and(|k| qr_pocket::verify_pocket_token(key, k));
    core.sessions.get(&token_of(req)).is_some()
        || is("x-evuios-owner", &core.keys.owner)
        || is("x-evuios-phone", &core.keys.pocket)
        || req.path.strip_prefix("/phone/ask/").is_some_and(|k| asks::phone_form(core, k).is_some())
        || req.path.strip_prefix("/phone/restore/").is_some_and(|k| backup::link_works(core, k))
}

async fn answer(s: &mut TcpStream, req: &mut Request, core: &Arc<Core>, door: Door, on_screen: bool, ip: IpAddr) {
    // Strip internal `x-evuios-ts-*` headers after verifying whether this request came through our own
    // signed built-in `evui.remote` Tailscale listener (giving each owner Tailscale peer its real IP
    // instead of lumping them into loopback `127.0.0.1` or blocking first-time Tailscale passcode setup).
    let ts_peer = if door == Door::Remote
        && ip.is_loopback()
        && req.headers.get("x-evuios-ts-key").is_some_and(|k| qr_pocket::verify_pocket_token(&core.keys.tsnet, k.trim()))
    {
        req.headers
            .get("x-evuios-ts-peer")
            .and_then(|p| p.trim().parse::<IpAddr>().ok())
            .map(|p| p.to_canonical())
            .filter(|p| privacy::may_knock(*p) && !privacy::is_this_car(*p))
    } else {
        None
    };
    req.headers.remove("x-evuios-ts-key");
    req.headers.remove("x-evuios-ts-peer");
    if ts_peer.is_some() {
        // `evui.remote`'s built-in `tailProxy` sets `X-Forwarded-Proto`; remove only that mark so any
        // external proxy headers (`X-Forwarded-For`, `Via`, `Tailscale-Funnel-Request`, etc.) remain
        // visible to `privacy::is_forwarded`.
        req.headers.remove("x-forwarded-proto");
    }
    let effective_ip = ts_peer.unwrap_or(ip);
    let own_site = app_site(&req.host());
    let way = if door == Door::Screen && own_site.is_none() && ["/phone/", "/share/", "/api/v2/phone/"].iter().any(|p| req.path.starts_with(p)) {
        // A phone in the car's Wi-Fi reaches only what its unguessable, short-lived link leads to.
        if privacy::is_forwarded(&req.headers) {
            return refuse(s, req, core, "不接受从公网转发来的请求").await;
        }
        None
    } else if on_screen {
        Some(Way::Screen)
    } else if (door == Door::Remote && privacy::may_knock(effective_ip)) || (core.cfg.dev && matches!(effective_ip, IpAddr::V4(v) if v.is_private())) {
        // The second: `evpkg dev --lan`, where another device on the developer's network stands for one far away.
        if core.privacy_cfg.damaged || !core.privacy_cfg.read(|c| c.remote_access_enabled) {
            return refuse(s, req, core, "车主关闭了远程打开").await;
        }
        Some(Way::Remote(effective_ip))
    } else {
        return wrong_door(s, req, core, door, effective_ip).await;
    };
    if let Some(way) = way {
        // The key check for the browser extension replaces the check of where the page came from.
        let by_key = own_site.is_some() || req.header("x-evuios-ext-token").is_some_and(|t| qr_pocket::verify_pocket_token(&core.keys.ext, t));
        // What an app's frame may do is decided by its token; it has no origin in sandbox mode.
        let by_token = matches!(req.path.as_str(), "/api/v2/call" | "/api/v2/events" | "/api/v2/fetch" | "/api/v2/connect")
            || ["/api/v2/media/", "/api/v2/icon/", "/sdk/", "/app/"].iter().any(|p| req.path.starts_with(p));
        if let Err(why) = privacy::admit(way, &req.headers, by_key || by_token || is_navigation(req)) {
            return refuse(s, req, core, why).await;
        }
    }
    let asks_first = req.method == "OPTIONS" && req.header("access-control-request-method").is_some();
    // What is for the program of an app goes there as it is, however much it is.
    let page = match (&own_site, way) {
        (Some((app_id, _)), Some(Way::Screen)) if !screen_is_open(core) => return locked(s, req, core, app_id).await,
        (Some((app_id, false)), Some(Way::Screen)) => Some((app_id.clone(), "")),
        (None, Some(_)) => framed(core, &req.path),
        _ => None,
    };
    if let Some(to) = page.and_then(|(app_id, base)| relay::meant_for(core, req, &app_id, base)) {
        if asks_first && own_site.is_none() {
            let _ = s.write_all(PREFLIGHT_ANY.as_bytes()).await;
            return;
        }
        return relay::pass(s, req, core, to).await;
    }
    if req.method == "OPTIONS" {
        let _ = s.write_all(PREFLIGHT.as_bytes()).await;
        return;
    }
    if !take_content(s, req, core).await {
        return;
    }
    let req = &*req;
    match (own_site, way) {
        (Some((app_id, lane)), Some(Way::Screen)) => app_origin(s, req, core, &app_id, lane).await,
        (Some(_), _) => refuse(s, req, core, "应用页面只能在车机上打开").await,
        (None, None) => link(s, req, core).await,
        (None, Some(way)) => system_origin(s, req, core, way).await,
    }
}

/// App and whether it is one of its extra hosts, which only deliver pictures.
fn app_site(host: &str) -> Option<(String, bool)> {
    let name = host.split(':').next()?.strip_suffix(".localhost")?;
    let (lane, label) = name.rsplit_once('.').map_or((false, name), |(_, l)| (true, l));
    Some((app_id_from_host_label(label)?, lane))
}

/// `/app/<key>/…`: whose frame it is, and what comes before the app's own path. The key was given out
/// behind the lock, and ends with the shell it belongs to.
fn framed<'a>(core: &Core, path: &'a str) -> Option<(String, &'a str)> {
    let key = path.strip_prefix("/app/")?.split_once('/')?.0;
    Some((core.sessions.app_of_frame(key)?, &path[.."/app/".len() + key.len()]))
}

/// Opening a page is always possible; reading it is not, because no permission to do so is sent.
fn is_navigation(req: &Request) -> bool {
    req.is_get() && req.header("sec-fetch-mode") == Some("navigate") && !req.path.starts_with("/api/")
}

/// Somebody will read the answer.
fn is_page(req: &Request) -> bool {
    req.is_get() && req.header("accept").is_some_and(|a| a.contains("text/html"))
}

async fn refuse(s: &mut TcpStream, req: &Request, core: &Core, why: &str) {
    if is_page(req) {
        return shell::message(s, core, "403 Forbidden", "打不开", why).await;
    }
    http::send_json(s, 403, "", &json!({"error": {"message": why}})).await;
}

fn screen_is_open(core: &Core) -> bool {
    !core.privacy_cfg.damaged && core.privacy_cfg.read(|c| core.privacy.lock().unwrap().screen_is_open(c, core.now()))
}

/// The owner wants the passcode on the screen too. It is asked for on EvuiOS's own site.
async fn locked(s: &mut TcpStream, req: &Request, core: &Core, app_id: &str) {
    if is_page(req) {
        let there = format!("Location: http://127.0.0.1:{}/open/{app_id}\r\n", core.port());
        return http::send(s, "302 Found", http::TEXT, &there, b"").await;
    }
    http::send_json(s, 423, "", &json!({"error": {"message": "已锁定，请先输入隐私密码"}})).await;
}

/// Somebody who is not the car's screen came to its port, or a stranger to the other one.
async fn wrong_door(s: &mut TcpStream, req: &Request, core: &Arc<Core>, door: Door, ip: IpAddr) {
    let from_here = privacy::is_this_car(ip);
    if from_here && req.is_get() && (shell::shared(s, core, &req.path).await || shell::system_file(s, &req.path).await) {
        return;
    }
    let mut why = match (door, core.cfg.remote) {
        (Door::Remote, _) => "远程入口只接受 Tailscale，和在车机里运行的内网穿透。".to_owned(),
        (Door::Screen, None) => "这个入口只给车机屏幕用。".into(),
        (Door::Screen, Some(a)) => format!("这个入口只给车机屏幕用。从手机或电脑打开，请用端口 {}，需要输入隐私密码。", a.port()),
    };
    // It may be the car's screen all the same, and then only the owner can say so.
    if from_here && is_page(req) && let Some(p) = browser::program(core, s).await {
        let p = p.display();
        tracing::info!(program = %p, "not taken for the car's browser");
        why.push_str(&format!(
            "\n这次连接来自车机里的 {p}。如果你正在车机屏幕上看到这段话，说明 EvuiOS 没有认出车机浏览器，请在车机 root shell 运行\nbash /opt/games/usr/evuios/evuios.sh browser --program {p}"
        ));
    }
    refuse(s, req, core, &why).await;
}

async fn not_found(s: &mut TcpStream) {
    http::send_json(s, 404, "", &json!({"error": {"message": "没有这个地址"}})).await;
}

fn token_of(req: &Request) -> String {
    req.header("x-evuios-session").map(str::to_owned).or_else(|| req.param("s")).unwrap_or_default()
}

// ---------------------------------------------------------------- an app's own site

async fn app_origin(s: &mut TcpStream, req: &Request, core: &Arc<Core>, app_id: &str, lane: bool) {
    if let Some(id) = req.path.strip_prefix("/api/v2/media/").filter(|_| req.is_get()) {
        return media::serve(s, req, core, id).await;
    }
    if let Some(id) = req.path.strip_prefix(ICONS).filter(|_| req.is_get()) {
        return icon(s, req, core, id, Some(app_id)).await;
    }
    if lane {
        return not_found(s).await;
    }
    if req.path.starts_with("/api/") {
        return public(s, req, core, Some(app_id)).await;
    }
    if !req.is_get() {
        return not_found(s).await;
    }
    if !shell::shared(s, core, &req.path).await {
        shell::app_file(s, req, core, app_id, req.path.trim_start_matches('/'), "").await;
    }
}

/// Pictures of apps, for one that may know what there is.
const ICONS: &str = "/api/v2/icon/";

async fn icon(s: &mut TcpStream, req: &Request, core: &Core, app_id: &str, site: Option<&str>) {
    let token = token_of(req);
    let may = |x: &Session| [Cap::Apps, Cap::Install].iter().any(|c| media::may_use(core, &token, &x.app_id, *c).is_ok());
    if page_of(core, &token, site).is_none_or(|x| !may(&x)) {
        return http::send(s, "403 Forbidden", http::TEXT, "", b"").await;
    }
    shell::icon(s, req, core, app_id).await;
}

fn page_of(core: &Core, token: &str, site: Option<&str>) -> Option<Session> {
    core.sessions.get(token).filter(|x| site.is_none_or(|a| a == x.app_id) && x.own_origin == site.is_some())
}

/// The public interface. `site`: the app whose site was asked; its token must be from there.
async fn public(s: &mut TcpStream, req: &Request, core: &Arc<Core>, site: Option<&str>) {
    let token = token_of(req);
    let session = match page_of(core, &token, site) {
        // A remote page counts only while its frame is open, which ends when the owner's unlock does.
        Some(x) if x.in_car || core.sessions.in_use_or_wait(&token).await => x,
        _ => return http::send_json(s, 401, http::ANY_ORIGIN, &reply("", Err(ErrorCode::SessionExpired.into()))).await,
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/v2/call") => {
            let Some(call) = req.json::<CallRequest>() else {
                return http::send_json(s, 400, http::ANY_ORIGIN, &reply("", Err(ApiError::invalid("请求格式有误")))).await;
            };
            let (id, seq, method) = (call.id.clone(), call.seq, call.method.clone());
            let who = Caller { app_id: session.app_id, ctx: Context::Ui, session: Some(token.clone()) };
            let work = async {
                let r = api::call(core, &who, call).await;
                (r.as_ref().map_or_else(|e| e.code.http_status(), |_| 200), reply(&id, r))
            };
            let answer = core.once.run(&token, seq, &method, work).await;
            http::send_answer(s, http::ANY_ORIGIN, &answer).await;
        }
        ("GET", "/api/v2/events") => events::app(s, req, core, Caller { app_id: session.app_id, ctx: Context::Ui, session: Some(token) }).await,
        ("GET", "/api/v2/connect") => live::page(s, req, core, Caller { app_id: session.app_id, ctx: Context::Ui, session: Some(token) }).await,
        ("POST", "/api/v2/fetch") => stream_fetch(s, req, core, &session.app_id, &token).await,
        _ => http::send_json(s, 404, http::ANY_ORIGIN, &reply("", Err(ErrorCode::NotSupported.into()))).await,
    }
}

/// Like `net.fetch`, but the answer is passed on while it arrives.
async fn stream_fetch(s: &mut TcpStream, req: &Request, core: &Arc<Core>, app_id: &str, token: &str) {
    let started = async {
        let head = req.header("x-evuios-fetch").and_then(|h| B64.decode(h).ok()).and_then(|b| serde_json::from_slice::<AppRequest>(&b).ok());
        let mut r = head.ok_or_else(|| ApiError::invalid("缺少请求信息"))?;
        let who = Caller { app_id: app_id.into(), ctx: Context::Ui, session: Some(token.into()) };
        let m = core.apps.manifest(app_id).ok_or(ErrorCode::SessionExpired)?;
        let method = if r.device.is_some() { "devices.fetch" } else { "net.fetch" };
        let p = json!({"url": r.url});
        if !api::may(core, &m, method, &p, &who) || core.is_stopped() {
            // The ordinary way explains what is missing and asks the owner if that can help.
            api::permit(core, &m, method, &p, &who).await?;
        }
        core.one_more_call(app_id)?;
        (r.body, r.body_base64) = (None, None);
        r.content = (!req.body.is_empty()).then(|| req.body.clone().into());
        files::attach(core, &m, &who, &mut r).await?;
        let right = api::right_for(&r);
        Ok::<_, ApiError>((api::send(core, &m, &who, r).await?, right))
    };
    let (answer, right) = match started.await {
        Ok(a) => a,
        Err(e) => return http::send_json(s, e.code.http_status(), http::ANY_ORIGIN, &reply("", Err(e))).await,
    };
    let head = B64.encode(json!({"status": answer.status, "url": answer.url, "headers": answer.headers}).to_string());
    let extra = format!("{}X-EvuiOS-Fetch-Answer: {head}\r\nTransfer-Encoding: chunked\r\n", http::ANY_ORIGIN);
    if http::start_stream(s, "application/octet-stream", &extra).await.is_ok() {
        let fine = || api::still_may(core, app_id, &right);
        fetch::pass_on(answer, s, true, fine).await;
    }
}

// ---------------------------------------------------------------- EvuiOS itself

async fn system_origin(s: &mut TcpStream, req: &Request, core: &Arc<Core>, way: Way) {
    let in_car = way == Way::Screen;
    let path = req.path.as_str();
    if req.is_get() && (shell::shared(s, core, path).await || shell::system_file(s, path).await) {
        return;
    }
    if path == "/healthz" {
        return http::send_json(s, 200, "", &json!({"ok": true})).await;
    }
    if let Some(what) = path.strip_prefix("/api/v2/ext/") {
        return extension(s, req, core, what).await;
    }
    // Calls of apps in sandbox mode; their token was given out behind the lock.
    if let Some(id) = path.strip_prefix("/api/v2/media/").filter(|_| req.is_get()) {
        return media::serve(s, req, core, id).await;
    }
    if let Some(id) = path.strip_prefix(ICONS).filter(|_| req.is_get()) {
        return icon(s, req, core, id, None).await;
    }
    if matches!(path, "/api/v2/call" | "/api/v2/events" | "/api/v2/fetch" | "/api/v2/connect") {
        return public(s, req, core, None).await;
    }
    if path.starts_with("/app/") && req.is_get() {
        return match framed(core, path) {
            Some((id, base)) => shell::app_file(s, req, core, &id, &path[base.len() + 1..], base).await,
            None => http::send(s, "404 Not Found", http::TEXT, "", "页面已过期，请返回 EvuiOS 重新打开应用".as_bytes()).await,
        };
    }

    if matches!(path, "/api/v2/privacy/unlock" | "/api/v2/privacy/first") && req.method == "POST" {
        return unlock(s, req, core, way, path.ends_with("/first")).await;
    }
    let cfg = core.privacy_cfg.get();
    // A passcode that cannot be read any more must not turn into "no passcode".
    let open = {
        let c = core.clone();
        let headers = req.headers.clone();
        move || {
            let cfg = c.privacy_cfg.get();
            !c.privacy_cfg.damaged && c.privacy.lock().unwrap().is_unlocked(&cfg, way, &headers, c.now())
        }
    };
    if !open() {
        let reason = match () {
            () if core.privacy_cfg.damaged => "damaged",
            () if !cfg.has_passcode() && privacy::may_choose(way, &req.headers) => "setup",
            () if !cfg.has_passcode() => "setup_in_car",
            () => "passcode",
        };
        if req.is_get() && !path.starts_with("/api/") {
            return shell::lock(s, core, reason).await;
        }
        return http::send_json(s, 423, "", &json!({"error": {"message": "已锁定，请先输入隐私密码", "reason": reason}})).await;
    }
    if path != "/api/v2/system/events" {
        core.privacy.lock().unwrap().extend(&cfg, way, &req.headers, core.now());
    }

    if path.starts_with("/api/v2/system/") {
        let key = req.header("x-evuios-owner").map(str::to_owned).or_else(|| req.param("k").filter(|_| req.is_get())).unwrap_or_default();
        if !qr_pocket::verify_pocket_token(&core.keys.owner, &key) {
            return http::send_json(s, 401, "", &json!({"error": {"message": "页面已过期，请重新打开"}})).await;
        }
        return owner(s, req, core, way, open).await;
    }
    if path.starts_with("/share/") {
        // On the car's own port, a phone needs no more than the link for this.
        return to_phone::serve(s, req, core).await;
    }
    if req.is_get()
        && let Some(slot) = path.strip_prefix("/appearance/asset/")
    {
        let c = core.clone();
        let slot_owned = slot.to_owned();
        let cache = if req.param("v").is_some() {
            "Cache-Control: private, max-age=120\r\n"
        } else {
            "Cache-Control: private, no-cache\r\n"
        };
        if let Ok(Some((mime, bytes))) = tokio::task::spawn_blocking(move || crate::car_skin::read_active_asset(&c, &slot_owned)).await {
            return http::send(s, "200 OK", &mime, cache, &bytes).await;
        }
        return not_found(s).await;
    }
    if req.is_get()
        && let Some(slot) = path.strip_prefix("/appearance/custom/")
    {
        let c = core.clone();
        let slot_owned = slot.to_owned();
        if let Ok(Some((mime, bytes))) = tokio::task::spawn_blocking(move || crate::car_skin::read_custom_asset(&c, &slot_owned)).await {
            return http::send(s, "200 OK", &mime, "Cache-Control: private, no-cache\r\n", &bytes).await;
        }
        return not_found(s).await;
    }
    if req.is_get() && path == "/system/sentry-thumb" {
        let Some(rel) = req.param("path") else {
            return not_found(s).await;
        };
        if !rel.ends_with("/thumb.png") {
            return not_found(s).await;
        }
        let read_thumb = tokio::task::spawn_blocking(move || -> Option<Vec<u8>> {
            let file = crate::dashcam::clip_at(&rel).ok()?;
            let meta = std::fs::metadata(&file).ok()?;
            if !meta.is_file() || meta.len() == 0 || meta.len() > 2 * 1024 * 1024 {
                return None;
            }
            let bytes = std::fs::read(&file).ok()?;
            bytes.starts_with(b"\x89PNG\r\n\x1a\n").then_some(bytes)
        });
        if let Ok(Some(bytes)) = read_thumb.await {
            return http::send(
                s,
                "200 OK",
                "image/png",
                "Cache-Control: private, max-age=60\r\nX-Content-Type-Options: nosniff\r\n",
                &bytes,
            )
            .await;
        }
        return not_found(s).await;
    }
    if req.is_get() && path == "/appearance/usb-preview" {
        let Some(rel) = req.param("rel") else {
            return not_found(s).await;
        };
        let c = core.clone();
        if let Ok(Some((mime, bytes))) = tokio::task::spawn_blocking(move || crate::car_skin::read_usb_preview(&c, &rel)).await {
            return http::send(
                s,
                "200 OK",
                mime,
                "Cache-Control: private, max-age=60\r\nX-Content-Type-Options: nosniff\r\n",
                &bytes,
            )
            .await;
        }
        return not_found(s).await;
    }
    if req.is_get()
        && let Some(rest) = path.strip_prefix("/appearance/pkg/")
        && let Some((app_id, rel)) = rest.split_once('/')
    {
        let c = core.clone();
        let app_owned = app_id.to_owned();
        let rel_owned = rel.to_owned();
        if let Ok(Some((mime, bytes))) = tokio::task::spawn_blocking(move || crate::car_skin::read_package_asset(&c, &app_owned, &rel_owned)).await {
            return http::send(s, "200 OK", mime, "Cache-Control: max-age=60\r\n", &bytes).await;
        }
        return not_found(s).await;
    }
    if !req.is_get() {
        return not_found(s).await;
    }
    let mut parts = path.trim_start_matches('/').splitn(3, '/');
    match (parts.next().unwrap_or(""), parts.next(), parts.next()) {
        ("" | "index.html" | "settings" | "theme", None | Some(""), _) => shell::desk(s, core, in_car).await,
        ("ui", Some("home"), None) => shell::home(s, core, in_car).await,
        ("ui", Some("settings"), None) => shell::settings(s, core, in_car).await,
        ("ui", Some("theme"), None) => shell::theme(s, core, in_car).await,
        ("open", Some(id), None | Some("")) => shell::open_app(s, core, id, in_car).await,
        ("go", Some(app), Some(id)) => shell::go(s, core, app, id, in_car).await,
        ("icon", Some(id), None) => shell::icon(s, req, core, id).await,
        _ => shell::message(s, core, "404 Not Found", "没有这个页面", "地址可能写错了。").await,
    }
}

/// `first`: there is no passcode yet, and this is the one the owner wants.
async fn unlock(s: &mut TcpStream, req: &Request, core: &Arc<Core>, way: Way, first: bool) {
    if req.unread > 0 {
        return http::send_json(s, 413, "", &json!({"error": {"message": "内容过长"}})).await;
    }
    // An app must not be able to guess, neither from its own site nor from its sandbox.
    let page = req.header("origin").unwrap_or_default();
    if page == "null" || way == Way::Screen && !page.is_empty() && page.split_once("://").is_none_or(|(_, h)| Some(h) != req.header("host")) {
        return not_found(s).await;
    }
    // Browsers always say which page sends this.
    if first && (page.is_empty() || core.privacy_cfg.damaged || !privacy::may_choose(way, &req.headers)) {
        return refuse(s, req, core, "第一次设置隐私密码，请在车机屏幕上，或者用同一个 Tailscale 网络里的设备操作").await;
    }
    let encrypted = page.starts_with("https://");
    let pass = req.json::<Value>().and_then(|v| v["passcode"].as_str().map(str::to_owned)).unwrap_or_default();
    let c = core.clone();
    match tokio::task::spawn_blocking(move || if first { privacy::choose(&c, way, &pass) } else { privacy::unlock(&c, way, &pass) }).await {
        Ok(Ok(key)) => http::send_json(s, 200, &privacy::cookie_header(&key, encrypted), &json!({"ok": true})).await,
        Ok(Err((status, m))) => http::send_json(s, status, "", &json!({"error": {"message": m}})).await,
        Err(_) => http::send_json(s, 500, "", &json!({"error": {"message": "内部错误"}})).await,
    }
}

async fn owner(s: &mut TcpStream, req: &Request, core: &Arc<Core>, way: Way, open: impl Fn() -> bool) {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v2/system/events") => events::system(s, req, core, &req.param("page").unwrap_or_default(), open).await,
        ("POST", "/api/v2/system/call") => {
            let v = req.json::<Value>().unwrap_or_default();
            let method = v["method"].as_str().unwrap_or_default();
            // One-time login links must not be stored in the shared retry cache.
            if method == "remote.pair" {
                let (status, answer) = match crate::enroll::setup(core, req, way, v["params"].clone()).await {
                    Ok(r) => (200, json!({"ok": true, "result": r})),
                    Err(m) => (422, json!({"ok": false, "error": {"message": m}})),
                };
                return http::send_json(s, status, "Cache-Control: no-store\r\n", &answer).await;
            }
            let work = async {
                match system::call(core, method, v["params"].clone(), way).await {
                    Ok(r) => (200, json!({"ok": true, "result": r})),
                    Err(m) => (422, json!({"ok": false, "error": {"message": m}})),
                }
            };
            once(s, req, core, method, work).await;
        }
        ("POST", "/api/v2/system/upload") => {
            let direct = req.header("x-evuios-direct").is_some() && (way == Way::Screen || core.cfg.dev);
            once(s, req, core, "upload", upload(req, core, direct)).await;
        }
        ("POST", "/api/v2/system/appearance/upload") => {
            let slot = req.param("slot").unwrap_or_default();
            let body = req.body.clone();
            let c = core.clone();
            let (status, ans) = match tokio::task::spawn_blocking(move || crate::car_skin::save_uploaded_asset(&c, &slot, &body)).await {
                Ok(Ok(r)) => (200, json!({"ok": true, "result": r})),
                Ok(Err(m)) => (422, json!({"ok": false, "error": {"message": m}})),
                Err(_) => (500, json!({"ok": false, "error": {"message": "内部错误"}})),
            };
            http::send_json(s, status, "", &ans).await;
        }
        _ => not_found(s).await,
    }
}

/// Who numbered this request and how: `X-EvuiOS-Once: <random name of the page>.<number>`.
fn numbered(req: &Request) -> Option<(String, u64)> {
    let (page, n) = req.header("x-evuios-once")?.split_once('.')?;
    let fits = (16..=64).contains(&page.len()) && page.bytes().all(|b| b.is_ascii_alphanumeric());
    Some((format!("{} {page}", req.path), n.parse().ok()?)).filter(|_| fits)
}

/// Answers a request of our own pages. One that comes again after a broken connection gets the same answer.
async fn once(s: &mut TcpStream, req: &Request, core: &Core, what: &str, work: impl Future<Output = (u16, Value)>) {
    let (who, n) = numbered(req).map_or_else(Default::default, |(w, n)| (w, Some(n)));
    http::send_answer(s, "", &core.once.run(&who, n, what, work).await).await;
}

/// The package is the body; its signature travels in a header.
async fn upload(req: &Request, core: &Arc<Core>, direct: bool) -> (u16, Value) {
    let sig = match req.header("x-evuios-signature").map(|h| B64.decode(h).ok().and_then(|b| serde_json::from_slice(&b).ok())) {
        Some(None) => return (422, json!({"error": {"message": "签名文件格式有误"}})),
        Some(x) => x,
        None => None,
    };
    let done = async {
        let packed = req.file.lock().unwrap().take().ok_or("没有收到文件")?;
        let p = store::check(core, packed, sig, None, None).await?;
        // `evpkg install`: whoever holds the owner's key in developer mode has already decided.
        if direct && core.settings.read(|s| s.developer_mode) {
            return store::commit(core, p, None).await.map(|id| json!({"installed": id}));
        }
        // Also an update: whoever sends it is not necessarily the one who is in the car.
        let v = store::hold(core, p, None, false);
        core.bus.send(To::System, "install.review", v.clone());
        Ok::<_, String>(v)
    };
    match done.await {
        Ok(v) => (200, json!({"ok": true, "result": v})),
        Err(m) => (422, json!({"error": {"message": m}})),
    }
}

// ---------------------------------------------------------------- phone and extension

pub const PHONE_PAGE: &str = "X-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; frame-ancestors 'none'\r\n";

/// One thing an app asked for. The owner scanned this code for exactly that, and it works once.
async fn phone_ask(s: &mut TcpStream, req: &Request, core: &Arc<Core>, key: &str) {
    let sent_before = || numbered(req).is_some_and(|(who, n)| core.once.knows(&who, n));
    let Some(form) = asks::phone_form(core, key).or_else(|| (!req.is_get() && sent_before()).then(Value::default)) else {
        return http::send(s, "404 Not Found", http::TEXT, "", "链接已失效，请在车机上重新扫码".as_bytes()).await;
    };
    if req.is_get() {
        return http::send(s, "200 OK", http::HTML, PHONE_PAGE, &shell::boot(shell::PHONE_ASK, "__ASK__", &form, "")).await;
    }
    let work = async {
        let file = req.file.lock().unwrap().take();
        let r = match (req.header("x-evuios-name"), file) {
            (Some(name), Some(f)) => asks::phone_file(core, key, &http::percent_decode(name), req.header("content-type").unwrap_or_default(), f).await,
            (Some(_), None) => Err("没有收到文件".into()),
            (None, _) => asks::phone_text(core, key, &String::from_utf8_lossy(&req.body)),
        };
        match r {
            Ok(()) => (200, json!({})),
            Err(m) => (422, json!({"error": {"message": m}})),
        }
    };
    once(s, req, core, "ask", work).await;
}

/// The file in pieces, then the code that opens it.
async fn phone_restore(s: &mut TcpStream, req: &Request, core: &Arc<Core>, key: &str) {
    if !backup::link_works(core, key) {
        return http::send(s, "404 Not Found", http::TEXT, "", "链接已失效，请在车机上重新扫码".as_bytes()).await;
    }
    if req.is_get() {
        return http::send(s, "200 OK", http::HTML, PHONE_PAGE, shell::PHONE_RESTORE.as_bytes()).await;
    }
    let r = match req.header("x-evuios-at").map(str::parse::<u64>) {
        Some(Ok(at)) => backup::piece(core, key, at, &req.body).map(|have| json!({"have": have})),
        Some(Err(_)) => Err("请求无效".into()),
        None => backup::unlock(core, key, &String::from_utf8_lossy(&req.body)).await.map(|()| json!({})),
    };
    match r {
        Ok(v) => http::send_json(s, 200, "", &v).await,
        Err(m) => http::send_json(s, 422, "", &json!({"error": {"message": m}})).await,
    }
}

/// A phone only makes suggestions. Whatever it sends waits for the owner on the car's screen.
async fn link(s: &mut TcpStream, req: &Request, core: &Arc<Core>) {
    if req.path.starts_with("/share/") {
        return to_phone::serve(s, req, core).await;
    }
    if let Some(key) = req.path.strip_prefix("/phone/ask/") {
        return phone_ask(s, req, core, key).await;
    }
    if let Some(key) = req.path.strip_prefix("/phone/restore/") {
        return phone_restore(s, req, core, key).await;
    }
    let key = req.path.strip_prefix("/phone/").map(|k| k.trim_end_matches('/').to_owned()).or_else(|| req.header("x-evuios-phone").map(str::to_owned));
    if !qr_pocket::verify_pocket_token(&core.keys.pocket, &key.unwrap_or_default()) {
        return http::send(s, "404 Not Found", http::TEXT, "", "链接已失效，请在车机上重新扫码".as_bytes()).await;
    }
    if req.is_get() {
        return http::send(s, "200 OK", http::HTML, PHONE_PAGE, shell::PHONE.replace("__PHONE_KEY__", &core.keys.pocket).as_bytes()).await;
    }
    if req.path == "/api/v2/phone/package" {
        return once(s, req, core, "package", upload(req, core, false)).await;
    }
    if req.path == "/api/v2/phone/appearance" {
        let slot = req.param("slot").unwrap_or_default();
        if !matches!(slot.as_str(), "wallpaper" | "car_wrap" | "car_plate" | "lock_chime" | "font") {
            return http::send_json(s, 422, "", &json!({"error": {"message": "不支持从手机上传该类型资产"}})).await;
        }
        let diy_token = req.header("x-evuios-diy").map(str::to_owned);
        let unlocked = screen_is_open(core);
        let body = req.body.clone();
        let c = core.clone();
        let work = async move {
            match tokio::task::spawn_blocking(move || {
                crate::car_skin::handle_phone_upload(&c, &slot, diy_token.as_deref(), unlocked, body)
            })
            .await
            {
                Ok(Ok(r)) => (200, json!({"ok": true, "result": r})),
                Ok(Err(m)) => (422, json!({"error": {"message": m}})),
                Err(_) => (500, json!({"error": {"message": "内部错误"}})),
            }
        };
        return once(s, req, core, "phone_appearance", work).await;
    }
    if req.path != "/api/v2/phone/send" {
        return not_found(s).await;
    }
    once(s, req, core, "send", async { from_phone(req, core) }).await;
}

fn from_phone(req: &Request, core: &Core) -> (u16, Value) {
    let v = req.json::<Value>().unwrap_or_default();
    let text = v["value"].as_str().unwrap_or_default().trim().to_owned();
    let bad = match v["kind"].as_str() {
        Some("url") if evpkg_spec::site_of(&text).is_none() => "请发送 http:// 或 https:// 开头的网址。车机自己的地址不能打开",
        Some("source") if !text.starts_with("https://") || text.len() > store::MAX_URL => "软件源地址应以 https:// 开头",
        Some(kind @ ("url" | "source")) => {
            let offer = json!({"kind": kind, "value": text});
            core.runtime.lock().unwrap().phone_offer = Some(offer.clone());
            core.bus.send(To::System, "phone.offer", offer);
            return (200, json!({"message": "已发送，请在车机屏幕上确认"}));
        }
        _ => "内容有误",
    };
    (422, json!({"error": {"message": bad}}))
}

async fn extension(s: &mut TcpStream, req: &Request, core: &Core, what: &str) {
    if !req.header("x-evuios-ext-token").is_some_and(|t| qr_pocket::verify_pocket_token(&core.keys.ext, t)) {
        return not_found(s).await;
    }
    match (req.method.as_str(), what) {
        ("GET", "poll") => {
            let since = req.param("since").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            // What the app that opened it wants, if anything.
            let rule = core.windows.active().map(|w| w.driving).filter(|_| core.vehicle.snapshot().is_driving());
            let keys: Vec<Value> =
                core.runtime.lock().unwrap().window_keys.iter().filter(|(n, _)| *n > since).map(|(n, k)| json!({"seq": n, "key": k})).collect();
            let v = json!({"locked": rule == Some(DrivingRule::ParkOnly), "hide_video": rule == Some(DrivingRule::VideoParkOnly), "day_mode": core.is_light(), "steering_events": keys});
            http::send_json(s, 200, "", &v).await;
        }
        ("POST", "close") => {
            let closed = core.windows.close();
            http::send_json(s, 200, "", &json!({"closed": closed})).await;
        }
        _ => not_found(s).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_lead_to_one_app_only() {
        assert_eq!(app_site("evui--trips.localhost:49600"), Some(("evui.trips".into(), false)));
        assert_eq!(app_site("live-3.evui--trips.localhost"), Some(("evui.trips".into(), true)));
        for no in ["localhost:49600", "127.0.0.1:49600", "evui.trips.localhost", "nodash.localhost", "evui--trips.localhost.evil.com", ".localhost"] {
            assert_eq!(app_site(no), None, "{no}");
        }
    }
}
