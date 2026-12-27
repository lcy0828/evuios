//! Connections an app keeps open: to a website it named, to something nearby, or to a device the owner
//! linked. A WebSocket, or plain bytes both ways.
//!
//! A request is allowed once and then over. A connection stays, so what allowed it is looked at again
//! every second: it never outlives the permission, the page, or the car being awake.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use evpkg_spec::device::Speaks;
use evpkg_spec::{Cap, Grant, Manifest, as_http, is_like_app};
use evuios_api::{ApiError, Context, ErrorCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::api::{self, Caller, Way};
use crate::core::Core;
use crate::fetch::{self, AppRequest, is_token};
use crate::http::{self, Request};
use crate::partners::Right;
use crate::plugins::event;
use crate::wire::{self, Ends, Message};
use crate::{devices, service};

/// As many as a browser keeps open altogether.
const MAX_PER_APP: usize = 256;
/// What a plugin has said on one connection and is not sent yet, in KB.
const MAX_UNSENT_KB: usize = 64 * 1024;
/// A page that is gone for a moment, for example while its shell reconnects.
const HIDDEN_FOR: Duration = Duration::from_secs(5);
const ASK_AFTER: Duration = Duration::from_secs(20);
const LOST_AFTER: Duration = Duration::from_secs(35);

/// Why EvuiOS closed a connection. The range is free for applications; servers rarely use this end of it.
const LOST: u16 = 4900;
const HIDDEN: u16 = 4901;
const ASLEEP: u16 = 4902;
const ENDED: u16 = 4903;

#[derive(Default)]
pub struct Live {
    open: Mutex<BTreeMap<String, usize>>,
    named: Mutex<AllNamed>,
}

/// Those of plugins, by app and the name the plugin gave it, and how many there have been.
type AllNamed = (u64, BTreeMap<(String, String), Named>);

struct Named {
    no: u64,
    to: mpsc::UnboundedSender<Unsent>,
    room: Arc<Semaphore>,
}

/// Something for the other side, and the room it takes until it is sent.
type Unsent = (Message, Option<OwnedSemaphorePermit>);

/// Where that comes from.
enum FromApp {
    Page(mpsc::Receiver<Message>),
    Plugin(mpsc::UnboundedReceiver<Unsent>),
}

impl FromApp {
    /// `None`: nothing will come any more.
    async fn next(&mut self) -> Option<Unsent> {
        match self {
            Self::Page(p) => Some((p.recv().await?, None)),
            Self::Plugin(p) => p.recv().await,
        }
    }
}

struct Counted {
    core: Arc<Core>,
    app_id: String,
}

impl Counted {
    fn new(core: &Arc<Core>, app_id: &str) -> Result<Self, ApiError> {
        let mut g = core.live.open.lock().unwrap();
        let n = g.entry(app_id.into()).or_default();
        if *n >= MAX_PER_APP {
            return Err(ApiError::new(ErrorCode::RateLimited, format!("最多同时保持 {MAX_PER_APP} 个连接")));
        }
        *n += 1;
        Ok(Self { core: core.clone(), app_id: app_id.into() })
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let mut g = self.core.live.open.lock().unwrap();
        if let Some(n) = g.get_mut(&self.app_id) {
            *n -= 1;
        }
        g.retain(|_, n| *n > 0);
    }
}

#[derive(Deserialize)]
struct Ask {
    #[serde(flatten)]
    request: AppRequest,
    #[serde(default)]
    protocols: Vec<String>,
}

struct Far {
    ends: Ends,
    protocol: Option<String>,
    raw: bool,
    /// What it could not have been opened without.
    right: Right,
    /// The device it leads to and its address when it was opened.
    device: Option<(String, String)>,
    _counted: Counted,
}

/// `tcp://broker.local:1883`: plain bytes, for whatever does not speak WebSocket.
fn is_raw(url: &str) -> Result<bool, ApiError> {
    let Some(rest) = url.strip_prefix("tcp://").or_else(|| url.strip_prefix("tls://")) else { return Ok(false) };
    let port = rest.split(['/', '?', '#']).next().and_then(|a| a.rsplit_once(':')).and_then(|(_, p)| p.parse::<u16>().ok());
    port.map(|_| true).ok_or_else(|| ApiError::invalid("tcp:// 和 tls:// 后面要写端口，例如 tcp://192.168.1.20:1883"))
}

/// Opens a connection for an app. `method` is the ordinary request whose permission is needed.
async fn dial(core: &Arc<Core>, m: &Manifest, method: &str, who: &Caller, ask: Ask) -> Result<Far, ApiError> {
    api::permit(core, m, method, &json!({"url": ask.request.url}), who).await?;
    let counted = Counted::new(core, &who.app_id)?;
    let Ask { request: mut r, protocols } = ask;
    if protocols.len() > 32 || !protocols.iter().all(|p| is_token(p)) {
        return Err(ApiError::invalid("protocols 最多 8 项，只能用字母、数字和常见符号"));
    }
    let failed = |m: String| ApiError::new(ErrorCode::NetworkFailed, m);
    let device = r.device.clone();
    let speaks = match device.as_deref() {
        Some(id) => devices::speaks(m, id)?,
        None if is_raw(&r.url)? => Speaks::Tcp,
        None => Speaks::Http,
    };
    let (line, at, cap, linked) = if device.is_some() {
        let d = devices::find(core, m, &mut r, speaks).await?;
        (d.line, d.at, Cap::Devices, Some(d.linked.address))
    } else {
        r.url = as_http(&r.url);
        if speaks == Speaks::Tcp && is_like_app(&r.url) {
            return Err(ApiError::invalid("别的应用的服务用 ws:// 连接，不能用 tcp://"));
        }
        match api::call_up(core, m, who, &r.url, &fetch::Patience::of(&r)?).await? {
            Way::Net { line, at, cap } => (line, at, cap, None),
            Way::App { id, port } => {
                let (place, line) = service::connect(core, &id, port).await?;
                service::say_who(&mut r, &who.app_id, &place);
                let (authority, path) = fetch::split_target(&service::to_own_name(&id, &r.url)?)?;
                let headers = fetch::header_lines(&r.headers)?;
                let (ends, protocol) = wire::upgrade(Box::new(line), &authority, &path, &protocols, &headers).await.map_err(failed)?;
                return Ok(Far { ends, protocol, raw: false, right: Right::App(id), device: None, _counted: counted });
            }
        }
    };
    let device = device.zip(linked);
    if speaks == Speaks::Tcp {
        return Ok(Far { ends: wire::raw(line), protocol: None, raw: true, right: cap.into(), device, _counted: counted });
    }
    let (authority, path) = fetch::split_target(&r.url)?;
    let headers = fetch::header_lines(&r.headers)?;
    let upgraded = wire::upgrade(line, &authority, &path, &protocols, &headers).await;
    let (ends, protocol) = upgraded.map_err(failed).inspect_err(|_| devices::forget_address(core, at))?;
    Ok(Far { ends, protocol, raw: false, right: cap.into(), device, _counted: counted })
}

/// Whether what allowed this connection is still true.
fn must_end(core: &Core, who: &Caller, right: &Right, device: Option<&(String, String)>, hidden: &mut Option<Instant>) -> Option<Message> {
    let end = |code, why: &str| Some(Message::Close(code, why.into()));
    let method = evuios_api::method(if device.is_some() { "devices.fetch" } else { "net.fetch" })?;
    let page = who.session.as_deref();
    let session = page.map(|s| core.sessions.get(s));
    let Some(m) = core.apps.manifest(&who.app_id).filter(|_| !core.is_stopped() && !matches!(session, Some(None))) else { return end(ENDED, "应用已经停止") };
    if core.grant_for(&who.app_id, right) == Grant::Deny {
        return end(ENDED, "车主收回了权限");
    }
    if device.is_some_and(|(id, address)| devices::linked(core, &who.app_id, id).is_none_or(|l| l.address != *address)) {
        return end(ENDED, "车主更换或断开了这台设备");
    }
    if who.ctx == Context::Plugin && core.rests(&who.app_id) {
        return end(ASLEEP, "车要休眠了");
    }
    // Away from the car a page counts only while the owner's unlocked shell shows it.
    let shown = matches!(&session, Some(Some(s)) if s.in_car) || page.is_none_or(|s| core.sessions.in_use(s));
    if shown && api::may_with(core, &m, method, right.cap(), who) {
        *hidden = None;
    } else if hidden.get_or_insert_with(Instant::now).elapsed() > HIDDEN_FOR {
        return end(HIDDEN, "应用已经切到后台");
    }
    None
}

/// Passes messages both ways until one side ends it. Returns why.
async fn pump(core: &Core, who: &Caller, far: Far, mut from_app: FromApp, to_app: mpsc::Sender<Message>) -> Message {
    let Far { ends: (mut reader, mut writer), raw, right, device, .. } = far;
    let (orders, mut ordered) = mpsc::channel::<Message>(4);
    let busy = AtomicBool::new(false);
    let write = async {
        loop {
            let (m, _room) = tokio::select! {
                biased;
                Some(m) = ordered.recv() => (m, None),
                m = from_app.next() => m.unwrap_or((Message::Close(1000, String::new()), None)),
            };
            busy.store(true, Relaxed);
            let sent = writer.send(&m).await;
            busy.store(false, Relaxed);
            match m {
                Message::Close(..) => return m,
                _ if sent.is_err() => return Message::Close(LOST, "连接断了".into()),
                _ => {}
            }
        }
    };
    let read = async {
        let mut waiting: Option<Message> = None;
        let (mut heard, mut hidden) = (Instant::now(), None);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                m = reader.next(), if waiting.is_none() => {
                    heard = Instant::now();
                    match m {
                        Message::Ping(d) => drop(orders.try_send(Message::Pong(d))),
                        Message::Pong(_) => {}
                        Message::Close(1006, _) => return Message::Close(LOST, "连接断了".into()),
                        Message::Close(..) => return m,
                        m => waiting = Some(m),
                    }
                }
                // An app that is slow slows down the other side, instead of filling the car's memory.
                slot = to_app.reserve(), if waiting.is_some() => {
                    let (Ok(slot), Some(m)) = (slot, waiting.take()) else { return Message::Close(1000, String::new()) };
                    slot.send(m);
                    heard = Instant::now();
                }
                _ = tick.tick() => {
                    if to_app.is_closed() {
                        return Message::Close(1000, String::new());
                    }
                    if let Some(end) = must_end(core, who, &right, device.as_ref(), &mut hidden) {
                        return end;
                    }
                    if raw || waiting.is_some() || busy.load(Relaxed) {
                        continue;
                    }
                    // After driving out of the Wi-Fi nothing ever arrives, not even an error.
                    if heard.elapsed() > LOST_AFTER {
                        return Message::Close(LOST, "连接断了".into());
                    }
                    if heard.elapsed() > ASK_AFTER {
                        let _ = orders.try_send(Message::Ping(Vec::new()));
                    }
                }
            }
        }
    };
    tokio::pin!(write);
    let end = tokio::select! {
        m = &mut write => return m,
        m = read => m,
    };
    // The other side is told, but nobody waits long for it. Our own reasons are none of its business.
    let told = match &end { Message::Close(code @ (1000..=1015 | 3000..=4899), _) => Message::Close(*code, String::new()), _ => Message::Close(1000, String::new()) };
    let _ = orders.try_send(told);
    let _ = tokio::time::timeout(Duration::from_secs(1), write).await;
    end
}

// ---------------------------------------------------------------- for pages

/// `GET /api/v2/connect?s=<token>&to=<base64 of what to connect to>`, asked for as a WebSocket.
///
/// A browser does not say why a WebSocket could not be opened. So it always can be; the first message
/// tells how it went, and the SDK keeps it to itself.
pub async fn page(s: &mut TcpStream, req: &Request, core: &Arc<Core>, who: Caller) {
    let key = req.header("sec-websocket-key").filter(|_| req.header("upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket")));
    let Some(key) = key.map(wire::accept_key) else {
        return http::send_json(s, 400, "", &json!({"error": {"code": "invalid_params", "message": "这个地址只用于 WebSocket"}})).await;
    };
    let protocols: Vec<String> = req.header("sec-websocket-protocol").map(|p| p.split(',').map(|p| p.trim().to_owned()).collect()).unwrap_or_default();
    let first = protocols.first().filter(|p| is_token(p)).cloned();
    let far = async {
        let ask = req.param("to").and_then(|t| B64.decode(t).ok()).and_then(|b| serde_json::from_slice::<Ask>(&b).ok());
        let mut ask = ask.ok_or_else(|| ApiError::invalid("缺少连接信息"))?;
        ask.protocols = protocols;
        let m = core.apps.manifest(&who.app_id).ok_or(ErrorCode::SessionExpired)?;
        core.one_more_call(&who.app_id)?;
        let method = if ask.request.device.is_some() { "devices.fetch" } else { "net.fetch" };
        dial(core, &m, method, &who, ask).await
    };
    let far = far.await;
    // Asked for some and told nothing, a browser gives up. Before there is an answer, nothing is chosen.
    let chosen = far.as_ref().ok().and_then(|f| f.protocol.clone()).or(first).map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n")).unwrap_or_default();
    let head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {key}\r\n{chosen}\r\n");
    if s.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let (mut reader, mut writer) = wire::serve(s);
    let far = match far {
        Ok(f) => f,
        Err(e) => {
            core.logs.add(&who.app_id, "system", "warn", &format!("建立连接 → {}：{}", e.code.wire(), e.message));
            let code = if matches!(e.code, ErrorCode::NetworkFailed | ErrorCode::DeviceAway) { LOST } else { ENDED };
            let _ = writer.send(&Message::Text(json!({"error": e}).to_string())).await;
            let _ = writer.send(&Message::Close(code, e.message)).await;
            let _ = tokio::time::timeout(Duration::from_secs(1), reader.next()).await;
            return;
        }
    };
    if writer.send(&Message::Text("{}".into())).await.is_err() {
        return;
    }
    // Few, because each can be long.
    let (to_far, from_page) = mpsc::channel(2);
    let (to_page, mut from_far) = mpsc::channel(2);
    let read = async {
        loop {
            let m = reader.next().await;
            let end = matches!(m, Message::Close(..));
            if !matches!(m, Message::Ping(_) | Message::Pong(_)) && to_far.send(m).await.is_err() || end {
                break;
            }
        }
        // What is still on its way to the page is delivered or fails on its own.
        std::future::pending::<()>().await;
    };
    let write = async {
        while let Some(m) = from_far.recv().await {
            if writer.send(&m).await.is_err() || matches!(m, Message::Close(..)) {
                break;
            }
        }
        // Closing at once, with something unread, would take the last message away again.
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let pass = async {
        let end = pump(core, &who, far, FromApp::Page(from_page), to_page.clone()).await;
        let _ = tokio::time::timeout(Duration::from_secs(5), async { to_page.send(end).await.ok(); std::future::pending::<()>().await }).await;
    };
    tokio::select! {
        () = read => {}
        () = write => {}
        () = pass => {}
    }
}

// ---------------------------------------------------------------- for plugins

#[derive(Deserialize)]
struct Name {
    socket: String,
}

/// `net.connect` and `devices.connect`. The plugin chooses the name, so it knows it before the first message comes.
pub async fn connect(core: &Arc<Core>, m: &Manifest, who: &Caller, method: &str, p: Value) -> Result<Value, ApiError> {
    let bad = |e: serde_json::Error| ApiError::invalid(format!("参数有误：{e}"));
    let Name { socket } = Name::deserialize(&p).map_err(bad)?;
    if socket.is_empty() || socket.len() > 64 {
        return Err(ApiError::invalid("socket 应为 1 到 64 个字符"));
    }
    let mut ask: Ask = serde_json::from_value(p).map_err(bad)?;
    let device = method == "devices.connect";
    // Which of the two was allowed decides, not what the request looks like.
    ask.request.device = device.then(|| ask.request.device.unwrap_or_default());
    let events = core.plugins.wires(&who.app_id).ok_or(ErrorCode::NotSupported)?;
    let far = dial(core, m, if device { "devices.fetch" } else { "net.fetch" }, who, ask).await?;
    let protocol = far.protocol.clone();
    let (to, from_app) = mpsc::unbounded_channel();
    let id = (who.app_id.clone(), socket.clone());
    let no = {
        let mut g = core.live.named.lock().unwrap();
        g.0 += 1;
        let no = g.0;
        // One of the same name ends here: nobody can send to it any more.
        g.1.insert(id.clone(), Named { no, to, room: Arc::new(Semaphore::new(MAX_UNSENT_KB)) });
        no
    };
    let (core, who) = (core.clone(), who.clone());
    tokio::spawn(async move {
        let is_current = || core.live.named.lock().unwrap().1.get(&id).is_some_and(|n| n.no == no);
        let (to_app, mut from_far) = mpsc::channel(1);
        let tell = async {
            // Moved in, so that the other end notices when the plugin is gone.
            let from_far = &mut from_far;
            loop {
                let m = tokio::select! { m = from_far.recv() => m, () = events.closed() => None };
                let v = match m {
                    Some(Message::Text(t)) => json!({"socket": socket, "text": t}),
                    Some(Message::Binary(b)) => json!({"socket": socket, "base64": B64.encode(b)}),
                    _ => return from_far.close(),
                };
                if is_current() {
                    let _ = events.send(event("socket.message", &v)).await;
                }
            }
        };
        let (end, ()) = tokio::join!(pump(&core, &who, far, FromApp::Plugin(from_app), to_app), tell);
        // Nothing is said about one the plugin has closed or replaced itself.
        if is_current() {
            core.live.named.lock().unwrap().1.remove(&id);
            let (code, reason) = match end { Message::Close(c, r) => (c, r), _ => (1000, String::new()) };
            let _ = events.send(event("socket.closed", &json!({"socket": socket, "code": code, "reason": reason}))).await;
        }
    });
    Ok(json!({"protocol": protocol}))
}

/// `socket.send` and `socket.close`. Never waits, so that messages keep their order.
pub fn say(core: &Core, app_id: &str, method: &str, p: Value) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    struct P {
        socket: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        base64: Option<String>,
    }
    let P { socket, text, base64 } = serde_json::from_value(p).map_err(|e| ApiError::invalid(format!("参数有误：{e}")))?;
    let id = (app_id.to_owned(), socket);
    let mut g = core.live.named.lock().unwrap();
    if method == "socket.close" {
        g.1.remove(&id);
        return Ok(json!({}));
    }
    let m = match (text, base64) {
        (Some(t), None) => Message::Text(t),
        (None, Some(b)) => Message::Binary(B64.decode(b).map_err(|_| ApiError::invalid("base64 格式有误"))?),
        _ => return Err(ApiError::invalid("text 和 base64 要给其中一个")),
    };
    let gone = || ApiError::new(ErrorCode::NetworkFailed, "这个连接已经断开");
    let it = g.1.get(&id).ok_or_else(gone)?;
    let length = match &m { Message::Text(t) => t.len(), Message::Binary(b) => b.len(), _ => 0 };
    // A short one takes some room too.
    let kb = (length / 1024 + 1).min(MAX_UNSENT_KB) as u32;
    let room = it.room.clone().try_acquire_many_owned(kb).map_err(|_| ApiError::new(ErrorCode::RateLimited, "前面的还没有发出去，已经积了 64 MB，请等一等"))?;
    it.to.send((m, Some(room))).map(|()| json!({})).map_err(|_| gone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_protocols() {
        assert!(is_token("mqtt") && is_token("graphql-ws") && !is_token("") && !is_token("a b") && !is_token("a\r\nb") && !is_token("a,b"));
    }
}
