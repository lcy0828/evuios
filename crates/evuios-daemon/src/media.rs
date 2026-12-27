//! Pictures, films and sound for a page: the cameras, recorded clips, what is in its files or was handed
//! over, and what a website or a device has. The page receives an address that only works while it is open
//! and the owner allows it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::{Cap, Grant, host_label};
use evuios_api::{ApiError, Context, ErrorCode};
use evuios_store::FileIn;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::broadcast::error::RecvError;

use crate::api::{self, Caller};
use crate::bus::To;
use crate::cameras::{self, CameraFeedSpec};
use crate::core::Core;
use crate::fetch::{self, AppRequest};
use crate::files::{AsSeen, Given};
use crate::http::{self, Request};
use crate::partners::Right;
use crate::session::{Session, random_hex};
use crate::{clips, dashcam};

/// Of all pages. An album may well show thousands of pictures.
const MAX_TICKETS: usize = 50_000;

#[derive(Clone)]
pub enum Source {
    Live(CameraFeedSpec),
    Grid(cameras::Layout),
    File(PathBuf),
    /// A file of the app itself, or one that the owner has handed over. The type is a claim.
    Shared(Given, String),
    /// A website, something nearby or a linked device. What a browser may load by itself is only what
    /// proves who it is; everything else goes through here, where it is looked at where it leads.
    Elsewhere(Box<AppRequest>),
}

/// Only what is looked at or listened to is named; everything else is just bytes.
pub fn harmless_type(claimed: &str) -> &str {
    let kind = claimed.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let lists = ["application/vnd.apple.mpegurl", "application/x-mpegurl", "application/dash+xml", "multipart/x-mixed-replace"];
    let fine = ["image/", "video/", "audio/", "font/"].iter().any(|k| kind.starts_with(k)) || lists.contains(&kind.as_str());
    if fine && !claimed.chars().any(char::is_control) { claimed } else { "application/octet-stream" }
}

/// A drawing can carry a program. Opened as a page of its own it stays a drawing.
pub const LOOK_ONLY: &str = "Content-Security-Policy: sandbox; default-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'\r\n";
/// What a player needs to know about the answer it gets.
const PASSED_ON: &[&str] = &["content-length", "content-range", "content-encoding", "accept-ranges", "cache-control", "expires", "etag", "last-modified"];

#[derive(Clone)]
struct Ticket {
    session: String,
    app_id: String,
    /// `None`: nothing to be allowed, an open page is enough.
    right: Option<Right>,
    source: Source,
    used: Instant,
}

#[derive(Default)]
pub struct Media {
    tickets: Mutex<BTreeMap<String, Ticket>>,
    /// Running camera streams per app, for the "in use" indicator.
    live: Mutex<BTreeMap<String, u32>>,
    watching: Mutex<BTreeMap<&'static str, u32>>,
}

pub fn issue(core: &Core, token: &str, s: &Session, right: Option<Right>, source: Source) -> String {
    let id = random_hex::<16>();
    // Browsers allow six connections per host. A host of its own for each picture keeps six cameras
    // from blocking everything else the page wants to do.
    let one_of = |n: usize, b: &[u8]| b.iter().fold(b.len(), |a, b| a * 31 % 9973 + usize::from(*b)) % n;
    let lane = match &source {
        Source::Grid(_) => "live-grid".into(),
        Source::Live(c) => format!("live-{}", c.udp_port % 100),
        Source::File(p) => format!("clip-{}", one_of(97, p.as_os_str().as_encoded_bytes())),
        Source::Shared(g, _) => format!("clip-{}", one_of(97, g.file.name().as_bytes())),
        Source::Elsewhere(r) => format!("from-{}", one_of(31, r.url.as_bytes())),
    };
    // A playlist names its parts relative to where it is itself.
    let path = match &source {
        Source::Elsewhere(r) if r.device.is_some() => r.url.clone(),
        Source::Elsewhere(r) => fetch::split_target(&r.url).map_or_else(|_| String::new(), |(_, path)| path),
        _ => String::new(),
    };
    {
        let mut g = core.media.tickets.lock().unwrap();
        if g.len() >= MAX_TICKETS
            && let Some(old) = g.iter().min_by_key(|(_, t)| t.used).map(|(k, _)| k.clone())
        {
            g.remove(&old);
        }
        g.insert(id.clone(), Ticket { session: token.into(), app_id: s.app_id.clone(), right, source, used: Instant::now() });
    }
    if s.own_origin {
        format!("http://{lane}.{}.localhost:{}/api/v2/media/{id}{path}", host_label(&s.app_id), core.port())
    } else {
        format!("/api/v2/media/{id}{path}")
    }
}

/// The file behind such an address, for the app that was given it.
pub fn handed_over(core: &Core, app_id: &str, url: &str) -> Result<Given, ApiError> {
    let id = url.split_once("/api/v2/media/").and_then(|(_, r)| r.split(['/', '?', '#']).next()).unwrap_or_default();
    let known = core.media.tickets.lock().unwrap().get(id).filter(|t| t.app_id == app_id).map(|t| t.source.clone());
    match known {
        Some(Source::Shared(g, _)) => Ok(g),
        Some(Source::File(_)) => Err(ApiError::invalid("录像请用 dashcam.save 保存")),
        Some(_) => Err(ApiError::invalid("网上和设备上的内容，请用 net.fetch 或 devices.fetch，写上 save_as 保存")),
        None => Err(ApiError::invalid("url 应为收到的内容里的 file.url。它已经过期，或者不是交给这个应用的")),
    }
}

/// Forgets the addresses that nobody will ask for any more. What came from the phone goes with the last.
pub fn tidy(core: &Core) {
    let mut gone = Vec::new();
    {
        let mut g = core.media.tickets.lock().unwrap();
        let ids: Vec<String> = g.iter().filter(|(_, t)| !core.sessions.is_around(&t.session)).map(|(id, _)| id.clone()).collect();
        gone.extend(ids.iter().filter_map(|id| g.remove(id)));
    }
    if !gone.is_empty() {
        // There may be something large among them.
        tokio::task::spawn_blocking(move || drop(gone));
    }
}

/// The owner allows it, and this page is being looked at. With "always" it is enough that it is open.
pub fn may_use(core: &Core, token: &str, app_id: &str, cap: Cap) -> Result<(), ErrorCode> {
    let here = match core.grant(app_id, cap) {
        Grant::WhileUsing => api::at_it(core, Some(token), cap),
        Grant::Always => core.sessions.is_there(token),
        Grant::Ask => return Err(ErrorCode::PermissionRequired),
        _ => false,
    };
    if here && !core.is_stopped() { Ok(()) } else { Err(ErrorCode::PermissionDenied) }
}

fn still_allowed(core: &Core, t: &Ticket) -> Result<(), ErrorCode> {
    let session = core.sessions.get(&t.session).ok_or(ErrorCode::SessionExpired)?;
    if matches!(t.source, Source::Live(_) | Source::Grid(_)) && !session.in_car && !core.privacy_cfg.read(|c| c.remote_camera && c.remote_access_enabled) {
        return Err(ErrorCode::PermissionDenied);
    }
    match &t.right {
        Some(Right::Cap(cap)) => may_use(core, &t.session, &t.app_id, *cap),
        // Not every one of them has to be asked for.
        Some(right) if core.grant_for(&t.app_id, right) == Grant::Deny => Err(ErrorCode::PermissionDenied),
        _ if core.sessions.is_there(&t.session) && !core.is_stopped() => Ok(()),
        _ => Err(ErrorCode::PermissionDenied),
    }
}

/// `asked`: the key of a ticket, and what follows it.
pub async fn serve(stream: &mut TcpStream, req: &Request, core: &Arc<Core>, asked: &str) {
    let (id, path) = asked.split_at(asked.find('/').unwrap_or(asked.len()));
    let ticket = core.media.tickets.lock().unwrap().get_mut(id).map(|t| {
        t.used = Instant::now();
        t.clone()
    });
    let checked = ticket.ok_or(ErrorCode::SessionExpired).and_then(|t| still_allowed(core, &t).map(|()| t));
    let t = match checked {
        Ok(t) => t,
        Err(c) => return http::send_json(stream, c.http_status(), http::ANY_ORIGIN, &json!({"error": ApiError::from(c)})).await,
    };
    match &t.source {
        Source::File(p) => match as_seen(core, &t.app_id, Context::Ui, p).await {
            Ok(clip) => clip.send(stream, req, http::content_type(clip.file.name()), http::ANY_ORIGIN).await,
            Err(e) => http::send_json(stream, 404, http::ANY_ORIGIN, &json!({"error": e})).await,
        },
        Source::Shared(g, kind) => http::send_file(stream, req, http::open_in(&g.file).await, harmless_type(kind), &format!("{}{LOOK_ONLY}", http::ANY_ORIGIN)).await,
        Source::Elsewhere(r) => elsewhere(stream, req, core, &t, r, path).await,
        Source::Live(spec) => live(stream, core, &t, *spec).await,
        Source::Grid(layout) => grid(stream, core, &t, *layout).await,
    }
}

/// What a website or a device has for a picture or a player on the page.
async fn elsewhere(stream: &mut TcpStream, req: &Request, core: &Arc<Core>, t: &Ticket, from: &AppRequest, path: &str) {
    let mut r = from.clone();
    if !path.is_empty() {
        let more = if req.query.is_empty() { String::new() } else { format!("?{}", req.query) };
        r.url = format!("{}{path}{more}", if r.device.is_some() { "" } else { fetch::site_root(&from.url) });
    }
    r.method = Some(req.method.clone());
    for name in ["range", "if-range"] {
        if let Some(v) = req.header(name) {
            r.headers.retain(|k, _| !k.eq_ignore_ascii_case(name));
            r.headers.insert(name.into(), v.into());
        }
    }
    let who = Caller { app_id: t.app_id.clone(), ctx: Context::Ui, session: Some(t.session.clone()) };
    let Some(m) = core.apps.manifest(&t.app_id) else { return };
    let answer = match api::send(core, &m, &who, r).await {
        // A device that points to somebody else.
        Ok(a) if a.status / 100 == 3 && a.status != 304 => Err(ApiError::new(ErrorCode::NetworkFailed, "对方转到了别的地址")),
        a => a,
    };
    let answer = match answer {
        Ok(a) => a,
        Err(e) => return http::send_json(stream, e.code.http_status(), http::ANY_ORIGIN, &json!({"error": e})).await,
    };
    let kind = answer.headers.get("content-type").map_or("application/octet-stream", |t| harmless_type(t));
    let mut head = format!("{}{LOOK_ONLY}", http::ANY_ORIGIN);
    for k in PASSED_ON {
        if let Some(v) = answer.headers.get(*k).filter(|v| !v.chars().any(char::is_control)) {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    let empty = req.method == "HEAD" || matches!(answer.status, 204 | 304);
    let chunked = !empty && !answer.headers.contains_key("content-length");
    if chunked {
        head.push_str("Transfer-Encoding: chunked\r\n");
    }
    if http::start_answer(stream, answer.status, kind, &head).await.is_err() || empty {
        return;
    }
    // What has begun may go on, unless the owner forbids it or the page is gone.
    let fine = || t.right.as_ref().is_none_or(|r| core.grant_for(&t.app_id, r) != Grant::Deny) && core.sessions.is_there(&t.session) && !core.is_stopped();
    fetch::pass_on(answer, stream, chunked, fine).await;
}

pub fn no_clip() -> ApiError {
    ApiError::invalid("录像读不出来，U 盘可能刚被拔掉")
}

/// A file off the dashcam's drive. Newer cars write into each picture where it was taken, and an app gets
/// to know that only if it may know where the car is.
async fn as_seen(core: &Core, app_id: &str, part: Context, path: &Path) -> Result<AsSeen, ApiError> {
    let size = tokio::fs::metadata(path).await.map_err(|_| no_clip())?.len();
    let (file, film) = (FileIn::at(path), http::content_type(&path.to_string_lossy()) == "video/mp4");
    Ok(if film && !core.may_know_places(app_id, part) { AsSeen::changed(file, size, clips::EDGE, clips::hide_places) } else { AsSeen::new(file, size) })
}

/// The same by the path that apps know, for this part of one.
pub async fn clip(core: &Core, app_id: &str, part: Context, path: &str) -> Result<AsSeen, ApiError> {
    as_seen(core, app_id, part, &dashcam::clip_at(path)?).await
}

/// The apps that receive a camera picture right now, wherever they are open.
pub fn filming(core: &Core) -> Vec<Value> {
    let live: Vec<String> = core.media.live.lock().unwrap().iter().filter(|(_, n)| **n > 0).map(|(id, _)| id.clone()).collect();
    live.iter().map(|id| in_use(core, id, true)).collect()
}

fn in_use(core: &Core, app_id: &str, active: bool) -> Value {
    json!({"app_id": app_id, "name": core.app_name(app_id), "active": active})
}

/// The car's desktop must still show the indicator after a reload, or while the
/// same app is also open locally. Count actual streams, not page loads.
pub fn watching(core: &Core) -> Vec<&'static str> {
    core.media.watching.lock().unwrap().keys().copied().collect()
}

pub struct Viewer<'a>(&'a Core, &'static str, &'a str);

impl<'a> Viewer<'a> {
    pub fn start(core: &'a Core, what: &'static str, app: &'a str) -> Self {
        let mut active = core.media.watching.lock().unwrap();
        *active.entry(what).or_default() += 1;
        core.audit(app, None, "system", &format!("开始远程查看{what}"));
        core.bus.send(To::System, "remote.viewing", json!(active.keys().collect::<Vec<_>>()));
        Self(core, what, app)
    }
}

impl Drop for Viewer<'_> {
    fn drop(&mut self) {
        let mut active = self.0.media.watching.lock().unwrap();
        if let Some(count) = active.get_mut(self.1) {
            *count -= 1;
            if *count == 0 { active.remove(self.1); }
        }
        self.0.audit(self.2, None, "system", &format!("结束远程查看{}", self.1));
        self.0.bus.send(To::System, "remote.viewing", json!(active.keys().collect::<Vec<_>>()));
    }
}

struct InUse<'a>(&'a Core, String);

impl<'a> InUse<'a> {
    fn new(core: &'a Core, app_id: &str) -> Self {
        let n = {
            let mut g = core.media.live.lock().unwrap();
            let n = g.entry(app_id.into()).or_default();
            *n += 1;
            *n
        };
        if n == 1 {
            core.bus.send(To::System, "camera.in_use", in_use(core, app_id, true));
        }
        Self(core, app_id.into())
    }
}

impl Drop for InUse<'_> {
    fn drop(&mut self) {
        let left = {
            let mut g = self.0.media.live.lock().unwrap();
            let n = g.entry(self.1.clone()).or_default();
            *n = n.saturating_sub(1);
            *n
        };
        if left == 0 {
            self.0.bus.send(To::System, "camera.in_use", in_use(self.0, &self.1, false));
        }
    }
}

async fn live(stream: &mut TcpStream, core: &Arc<Core>, t: &Ticket, spec: CameraFeedSpec) {
    let (mut frames, cached) = match core.cameras.subscribe_camera(spec).await {
        Ok(s) => s,
        Err(e) => return http::send_json(stream, e.code.http_status(), http::ANY_ORIGIN, &json!({"error": e})).await,
    };
    if http::start_stream(stream, "application/octet-stream", http::ANY_ORIGIN).await.is_err() {
        return;
    }
    let _in_use = InUse::new(core, &t.app_id);
    let _watching = core.sessions.get(&t.session).filter(|s| !s.in_car).map(|_| Viewer::start(core, "摄像头", &t.app_id));
    let mut started = false;
    if let Some(key) = cached {
        started = true;
        let mut first = cameras::encode_stream_handshake(&key.codec_str).to_vec();
        first.extend_from_slice(&cameras::encode_wire_frame(&key));
        if stream.write_all(&first).await.is_err() {
            return;
        }
    }
    let mut check = tokio::time::interval(Duration::from_millis(500));
    let mut need_key = false;
    let mut last_frame = Instant::now();
    loop {
        let frame = tokio::select! {
            _ = check.tick() => {
                // A withdrawn permission ends the picture at once, and so does leaving the page unless it may go on.
                if still_allowed(core, t).is_err() || last_frame.elapsed() > Duration::from_secs(8) {
                    return;
                }
                continue;
            }
            f = frames.recv() => f,
        };
        match frame {
            Ok(f) => {
                last_frame = Instant::now();
                if (!started || need_key) && !f.is_keyframe {
                    continue;
                }
                if !started && stream.write_all(&cameras::encode_stream_handshake(&f.codec_str)).await.is_err() {
                    return;
                }
                (started, need_key) = (true, false);
                if stream.write_all(&cameras::encode_wire_frame(&f)).await.is_err() {
                    return;
                }
            }
            // Too slow: skip ahead to the next complete picture instead of showing a broken one.
            Err(RecvError::Lagged(_)) => need_key = true,
            Err(RecvError::Closed) => return,
        }
    }
}

/// One HTTP response leaves connections for the desktop, events and controls on
/// remote HTTP/1.1. Each record is [slot][16-byte EVH2 header][wire frame].
/// Slot 6 is the cropped pair. A one-byte 0x80 | slot marks a disconnected
/// source, 0xff marks the old single-side fallback on unverified HW3 firmware.
async fn grid(stream: &mut TcpStream, core: &Arc<Core>, t: &Ticket, layout: cameras::Layout) {
    let feeds = core.cameras.grid(layout);
    if http::start_stream(stream, "application/octet-stream", http::ANY_ORIGIN).await.is_err() {
        return;
    }
    let _in_use = InUse::new(core, &t.app_id);
    let _watching = core.sessions.get(&t.session).filter(|s| !s.in_car).map(|_| Viewer::start(core, "摄像头", &t.app_id));
    if feeds.last().is_some_and(|(i, _)| *i == 4) && stream.write_all(&[0xff]).await.is_err() {
        return;
    }
    let (out, mut incoming) = tokio::sync::mpsc::channel(12);
    for (index, spec) in feeds {
        let send = out.clone();
        let hub = core.cameras.clone();
        // Finish any in-flight selector transaction even when the client
        // leaves. Dropping its subscription afterwards also schedules release.
        tokio::spawn(async move {
            while !send.is_closed() {
                if let Ok((mut frames, _)) = hub.subscribe_camera(spec).await {
                    // Begin at the next IDR. A cached key followed by a fresh delta
                    // can refer to missing frames on a reused stream.
                    let mut started = false;
                    loop {
                        let result = tokio::select! {
                            _ = send.closed() => return,
                            f = frames.recv() => f,
                        };
                        match result {
                            Ok(frame) if frame.is_keyframe || started => {
                                started = true;
                                if send.send((index, Some(frame))).await.is_err() { return; }
                            }
                            Ok(_) => {}
                            Err(RecvError::Lagged(_)) => started = false,
                            Err(RecvError::Closed) => break,
                        }
                    }
                }
                if send.send((index, None)).await.is_err() { return; }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }
    drop(out);
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut last = Instant::now();
    loop {
        let frame = tokio::select! {
            _ = stream.readable() => {
                match stream.try_read(&mut [0]) {
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    _ => return,
                }
            }
            _ = tick.tick() => {
                if still_allowed(core, t).is_err() || last.elapsed() > Duration::from_secs(8) { return; }
                continue;
            }
            f = incoming.recv() => f,
        };
        let Some((index, frame)) = frame else { return };
        if still_allowed(core, t).is_err() { return; }
        let bytes = if let Some(frame) = frame {
            last = Instant::now();
            let mut bytes = Vec::with_capacity(26 + frame.annexb.len());
            bytes.push(index);
            bytes.extend_from_slice(&cameras::encode_stream_handshake(&frame.codec_str));
            bytes.extend_from_slice(&cameras::encode_wire_frame(&frame));
            bytes
        } else {
            vec![0x80 | index]
        };
        if !matches!(tokio::time::timeout(Duration::from_secs(2), stream.write_all(&bytes)).await, Ok(Ok(()))) {
            return;
        }
    }
}
