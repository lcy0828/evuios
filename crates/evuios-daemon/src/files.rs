//! What apps keep in their folders, however large it is.
//!
//! Nothing large is in memory as a whole. What comes from the network, from the owner's phone or off the
//! dashcam's drive is put next to its place and takes it in one step, so whoever looks there finds all of
//! it or what was there before. As long as that takes nobody else writes there, the app hears how far it
//! is, and it can end it.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::ops::Range;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use evpkg_spec::{Cap, Grant, Manifest, is_safe_rel_path};
use evuios_api::{ApiError, ErrorCode};
use evuios_store::{AppStore, FileIn, Note, PART, Received, Writing};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

use crate::api::{self, Caller, page_session, params};
use crate::bus::To;
use crate::core::{Core, not_stored};
use crate::exchange::{Part, Reply, SAY_EVERY};
use crate::fetch::{self, AppRequest};
use crate::partners::Right;
use crate::receive::{self, Download, SoFar, TRY_AGAIN, Way};
use crate::{dashcam, http, media, to_phone, usage};

const MB: u64 = 1024 * 1024;
const PIECE: u64 = 128 * 1024;
/// Written as base64 it still fits into one answer.
pub const MOST_AT_ONCE: u64 = 8 * MB;
/// Downloads that one app gets from the same server at a time, as with a browser. The others wait.
const FROM_ONE_SERVER: usize = 16;
const NOT_KNOWN: u64 = u64::MAX;

// ---------------------------------------------------------------- reading

/// A file, or what a certain app may know of it.
#[derive(Clone, Debug)]
pub struct AsSeen {
    pub file: FileIn,
    pub size: u64,
    /// See [`http::read_changed`].
    edge: usize,
    change: fn(&mut [u8]),
}

impl AsSeen {
    pub fn new(file: FileIn, size: u64) -> Self {
        Self::changed(file, size, 0, |_| {})
    }

    pub fn changed(file: FileIn, size: u64, edge: usize, change: fn(&mut [u8])) -> Self {
        Self { file, size, edge, change }
    }

    /// Nothing is left out of it.
    pub fn is_whole(&self) -> bool {
        self.edge == 0
    }

    /// The answer to somebody who has asked for it, or for a part of it.
    pub async fn send(&self, stream: &mut TcpStream, req: &http::Request, content_type: &str, extra: &str) {
        let file = http::open_in(&self.file).await;
        if self.is_whole() {
            return http::send_file(stream, req, file, content_type, extra).await;
        }
        http::send_changed(stream, req, file, content_type, extra, self.edge, self.change).await;
    }

    pub async fn open(&self, part: Range<u64>) -> io::Result<Pieces> {
        let file = http::open_in(&self.file).await.ok_or(io::ErrorKind::NotFound)?;
        Ok(Pieces { of: self.clone(), file, left: part, buf: Vec::new() })
    }

    pub async fn read(&self, part: Range<u64>) -> io::Result<Vec<u8>> {
        let mut all = Vec::new();
        let mut from = self.open(part).await?;
        while let Some(p) = from.next().await? {
            all.extend_from_slice(p);
        }
        Ok(all)
    }
}

/// It has to be as long as it was all the time.
pub struct Pieces {
    of: AsSeen,
    file: tokio::fs::File,
    left: Range<u64>,
    buf: Vec<u8>,
}

impl Pieces {
    /// `None` at the end.
    pub async fn next(&mut self) -> io::Result<Option<&[u8]>> {
        if self.left.is_empty() {
            return Ok(None);
        }
        let part = self.left.start..self.left.end.min(self.left.start + PIECE);
        self.left.start = part.end;
        let at = http::read_changed(&mut self.file, &mut self.buf, part, self.of.size, self.of.edge, self.of.change).await?;
        Ok(Some(&self.buf[at]))
    }
}

/// A file for a page.
#[derive(Clone, Debug)]
pub struct Given {
    pub file: FileIn,
    pub size: u64,
    /// It came from the phone. Then it is EvuiOS's own, and goes with the last one who has it.
    pub ours: Option<Arc<Received>>,
}

// ---------------------------------------------------------------- what is on its way

/// Something that is being saved.
struct Coming {
    have: AtomicU64,
    all: AtomicU64,
    stop: Notify,
}

impl Coming {
    fn view(&self, path: &str) -> Value {
        let all = Some(self.all.load(Relaxed)).filter(|n| *n != NOT_KNOWN);
        json!({"path": path, "have": self.have.load(Relaxed), "all": all})
    }
}

/// By app and path.
type All = BTreeMap<(String, String), Arc<Coming>>;

#[derive(Default)]
pub struct Files {
    coming: Mutex<All>,
    changed: Notify,
    /// By app and server.
    turns: Mutex<BTreeMap<(String, String), Arc<Semaphore>>>,
}

/// Whether one of them would be in the other's way. What has come so far lies next to its place.
fn in_the_way(coming: &str, path: &str) -> bool {
    let (inside, beside) = (coming.strip_prefix(path), path.strip_prefix(coming));
    inside.is_some_and(|r| r.is_empty() || r.starts_with('/') || r == PART) || beside == Some(PART)
}

fn free(all: &All, app_id: &str, path: &str) -> Result<(), ApiError> {
    let key = |path: &str| (app_id.to_owned(), path.to_owned());
    // There may be thousands.
    let after = all.range(key(path)..).map(|(k, _)| k).take_while(|(app, p)| app == app_id && p.starts_with(path));
    let before = path.strip_suffix(PART).and_then(|p| all.get_key_value(&key(p))).map(|(k, _)| k);
    match after.chain(before).find(|(_, p)| in_the_way(p, path)) {
        Some((_, p)) => Err(ApiError::invalid(format!("正在保存“{p}”，还没有结束。不要了可以先用 files.stop 停下"))),
        None => Ok(()),
    }
}

impl Files {
    fn is_free(&self, app_id: &str, path: &str) -> Result<(), ApiError> {
        free(&self.coming.lock().unwrap(), app_id, path)
    }

    /// Ends what is being saved there, or everything of that app. Returns once nobody writes there any
    /// more, and whether anybody did.
    pub async fn stop(&self, app_id: &str, path: Option<&str>) -> bool {
        let mut any = false;
        loop {
            let changed = self.changed.notified();
            let mine: Vec<_> = {
                let g = self.coming.lock().unwrap();
                g.iter().filter(|((app, p), _)| app == app_id && path.is_none_or(|want| want == p)).map(|(_, c)| c.clone()).collect()
            };
            if mine.is_empty() {
                return any;
            }
            any = true;
            mine.iter().for_each(|c| c.stop.notify_one());
            changed.await;
        }
    }

    /// One of the turns that this app has with a server, first come, first served.
    async fn turn(&self, app_id: &str, r: &AppRequest) -> Option<OwnedSemaphorePermit> {
        let server = r.device.as_deref().unwrap_or_else(|| fetch::site_root(&r.url));
        let turns = {
            let mut g = self.turns.lock().unwrap();
            g.retain(|_, t| Arc::strong_count(t) > 1);
            g.entry((app_id.to_owned(), server.to_owned())).or_insert_with(|| Arc::new(Semaphore::new(FROM_ONE_SERVER))).clone()
        };
        turns.acquire_owned().await.ok()
    }

    pub fn view(&self, app_id: &str) -> Vec<Value> {
        self.coming.lock().unwrap().iter().filter(|((app, _), _)| app == app_id).map(|((_, p), c)| c.view(p)).collect()
    }
}

/// Nobody else writes there as long as this is around.
struct Place {
    core: Arc<Core>,
    app_id: String,
    path: String,
    it: Arc<Coming>,
    saved: AtomicBool,
}

impl Place {
    fn take(core: &Arc<Core>, app_id: &str, path: &str) -> Result<Arc<Self>, ApiError> {
        if !is_safe_rel_path(path) {
            return Err(ApiError::invalid("名称或路径无效"));
        }
        let it = Arc::new(Coming { have: AtomicU64::new(0), all: AtomicU64::new(NOT_KNOWN), stop: Notify::new() });
        {
            let mut g = core.files.coming.lock().unwrap();
            free(&g, app_id, path)?;
            g.insert((app_id.to_owned(), path.to_owned()), it.clone());
        }
        let place = Self { core: core.clone(), app_id: app_id.into(), path: path.into(), it, saved: AtomicBool::new(false) };
        place.is_wanted(None)?;
        Ok(Arc::new(place))
    }

    fn say(&self, state: &str) {
        let mut v = self.it.view(&self.path);
        v["state"] = json!(state);
        self.core.bus.send(To::App(self.app_id.clone()), "files.progress", v);
    }

    /// Hears how much is here, and ends it when there is no room for the rest.
    fn look(self: &Arc<Self>) -> impl FnMut(u64, Option<u64>) -> Result<(), ApiError> + Send + use<> {
        let place = self.clone();
        move |have, all| {
            place.it.have.store(have, Relaxed);
            place.it.all.store(all.unwrap_or(NOT_KNOWN), Relaxed);
            usage::may_store(&place.core, all.map_or(0, |all| all.saturating_sub(have)))
        }
    }

    /// `go_on`: what was there when it was given up the last time, and is not to be lost this time either.
    async fn open(self: &Arc<Self>, go_on: bool, anew: bool) -> Result<Kept, ApiError> {
        // It comes along: also when nobody waits for it any more, something is still done there.
        let place = self.clone();
        let open = move |s: &AppStore| {
            let file = if go_on { s.go_on_with_file(&place.path, anew)? } else { s.start_file(&place.path)? };
            Ok(Kept(file, place))
        };
        self.core.with_store(&self.app_id, open).await
    }

    /// Whoever hears that it is over may begin again at once.
    async fn leave(self: Arc<Self>) {
        let (core, it, key) = (self.core.clone(), self.it.clone(), (self.app_id.clone(), self.path.clone()));
        drop(self);
        loop {
            let changed = core.files.changed.notified();
            if !core.files.coming.lock().unwrap().get(&key).is_some_and(|c| Arc::ptr_eq(c, &it)) {
                return;
            }
            changed.await;
        }
    }

    fn is_wanted(&self, right: Option<&Right>) -> Result<(), ApiError> {
        let core = &self.core;
        if core.apps.get(&self.app_id).is_none() || core.runtime.lock().unwrap().leaving.contains(&self.app_id) {
            return Err(ErrorCode::SessionExpired.into());
        }
        if core.is_stopped() || right.is_some_and(|r| core.grant_for(&self.app_id, r) == Grant::Deny) {
            return Err(ErrorCode::PermissionDenied.into());
        }
        Ok(())
    }

    /// Until it is done, the app does not want it any more, or the owner forbids it.
    async fn unless_stopped<T>(&self, right: Option<&Right>, work: impl Future<Output = Result<T, ApiError>>) -> Result<T, ApiError> {
        let mut work = pin!(work);
        let (mut look, mut said) = (tokio::time::interval(SAY_EVERY), 0);
        loop {
            tokio::select! {
                r = &mut work => return r,
                () = self.it.stop.notified() => return Err(ApiError::new(ErrorCode::CancelledByOwner, "已停下")),
                _ = look.tick() => self.is_wanted(right)?,
            }
            let have = self.it.have.load(Relaxed);
            if have != said {
                said = have;
                self.say("saving");
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let files = &self.core.files;
        files.coming.lock().unwrap().remove(&(self.app_id.clone(), self.path.clone()));
        files.changed.notify_waiters();
        self.say(if self.saved.load(Relaxed) { "saved" } else { "failed" });
    }
}

/// The file goes first. Until then it could be in somebody's way.
struct Kept(Writing, Arc<Place>);

impl Write for Kept {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Kept {
    /// It takes its place. Answers how large it is.
    async fn finish(self) -> Result<u64, ApiError> {
        let done = tokio::task::spawn_blocking(move || {
            let Self(file, place) = self;
            let size = file.size()?;
            file.finish(false)?;
            place.saved.store(true, Relaxed);
            io::Result::Ok(size)
        });
        done.await.map_err(|_| ApiError::from(ErrorCode::Internal))?.map_err(|e| not_stored(e.into()))
    }
}

// ---------------------------------------------------------------- from the network

/// Written down on what is to be gone on with the next time.
#[derive(Serialize, Deserialize)]
struct Origin {
    url: String,
    all: Option<u64>,
    version: Option<String>,
}

struct FromWeb<'a> {
    core: &'a Arc<Core>,
    m: &'a Manifest,
    who: &'a Caller,
    r: AppRequest,
    place: Arc<Place>,
    resume: bool,
    note: Option<Note>,
}

impl FromWeb<'_> {
    /// What comes after that is often only a key that is another one each time.
    fn url(&self) -> String {
        let device = self.r.device.as_ref().map(|d| format!("{d} ")).unwrap_or_default();
        format!("{device}{}", self.r.url.split(['?', '#']).next().unwrap_or_default())
    }

    /// `None`: nobody knows what it is.
    fn known(&self, have: u64) -> Option<SoFar> {
        let o: Origin = serde_json::from_str(&self.note.as_ref()?.read()?).ok()?;
        (o.url == self.url() && o.version.is_some()).then_some(SoFar { have, all: o.all, version: o.version })
    }
}

impl Way for FromWeb<'_> {
    type To = Kept;

    async fn ask(&mut self, more: BTreeMap<String, String>) -> Result<Reply, ApiError> {
        let mut r = self.r.clone();
        if !more.is_empty() {
            r.headers.retain(|k, _| !k.to_ascii_lowercase().starts_with("if-"));
            r.headers.extend(more);
        }
        api::send(self.core, self.m, self.who, r).await
    }

    async fn begin(&mut self, anew: bool) -> Result<(Kept, SoFar), ApiError> {
        let mut to = self.place.open(self.resume, anew).await?;
        let have = to.0.size().map_err(receive::not_kept)?;
        self.note = to.0.note().ok().filter(|_| self.resume);
        if have == 0 {
            return Ok((to, SoFar::default()));
        }
        if let Some(so_far) = self.known(have) {
            return Ok((to, so_far));
        }
        drop(to);
        to = self.place.open(true, true).await?;
        self.note = to.0.note().ok();
        Ok((to, SoFar::default()))
    }

    fn heard(&mut self, s: &SoFar) {
        if let Some(n) = &self.note {
            let o = Origin { url: self.url(), all: s.all, version: s.version.clone() };
            // Without it, it begins again the next time.
            let _ = n.write(&json!(o).to_string());
        }
    }
}

fn head_of(r: &Reply) -> Value {
    json!({"status": r.status, "url": r.url, "headers": r.headers, "body_base64": ""})
}

/// The whole answer at once.
pub async fn whole(mut r: Reply) -> Result<Value, ApiError> {
    let mut all = Vec::new();
    while let Some(b) = r.next().await? {
        all.extend_from_slice(&b);
        if all.len() as u64 > MOST_AT_ONCE {
            return Err(ApiError::invalid("返回的内容超过 8 MB。可以写 save_as 直接存成文件；页面里用 SDK 的 net.fetch 可以边收边读，多大都行"));
        }
    }
    let mut v = head_of(&r);
    v["body_base64"] = json!(B64.encode(all));
    Ok(v)
}

/// `net.fetch` into a file. When the server has something else to say than what was asked for, that is
/// answered as always and the file stays as it is.
pub async fn download(core: &Arc<Core>, m: &Manifest, who: &Caller, mut r: AppRequest, path: &str, resume: bool) -> Result<Value, ApiError> {
    let (plain, right) = (r.is_plain(), api::right_for(&r));
    if resume && !plain {
        return Err(ApiError::invalid("resume 只能用在 GET 请求上，不能带正文，也不要自己写 Range"));
    }
    r.raw = true;
    let place = Place::take(core, &m.app_id, path)?;
    let mut look = place.look();
    let work = async {
        let _turn = core.files.turn(&m.app_id, &r).await;
        let (mut v, to) = if plain {
            let way = FromWeb { core, m, who, r, place: place.clone(), resume, note: None };
            let mut d = Download::new(way, &mut look).await?;
            let first = d.ask().await?;
            if !d.takes(first.status) {
                return whole(first).await;
            }
            let mut v = head_of(&first);
            // It is here, whichever parts of it have come now.
            v["status"] = json!(200);
            (v, d.run(Some(first), &TRY_AGAIN).await?)
        } else {
            let first = api::send(core, m, who, r).await?;
            if first.status / 100 != 2 {
                return whole(first).await;
            }
            (head_of(&first), receive::keep(first, place.open(false, false).await?, &mut look).await?)
        };
        v["size"] = json!(to.finish().await?);
        Ok(v)
    };
    let r = place.unless_stopped(Some(&right), work).await;
    drop(look);
    place.leave().await;
    r
}

// ---------------------------------------------------------------- from inside the car

/// Something that this app may see, into a file of its own.
async fn copy(core: &Arc<Core>, m: &Manifest, from: &AsSeen, cap: Option<Cap>, path: &str) -> Result<u64, ApiError> {
    let place = Place::take(core, &m.app_id, path)?;
    let mut look = place.look();
    let work = async { receive::copy(from, place.open(false, false).await?, &mut look).await?.finish().await };
    let r = place.unless_stopped(cap.map(Right::Cap).as_ref(), work).await;
    drop(look);
    place.leave().await;
    r
}

pub async fn keep_clip(core: &Arc<Core>, m: &Manifest, who: &Caller, clip: &str, path: &str) -> Result<Value, ApiError> {
    let from = media::clip(core, &m.app_id, who.ctx, clip).await?;
    Ok(json!({"size": copy(core, m, &from, Some(Cap::Dashcam), path).await?}))
}

/// What the owner has handed to the app, by the address the page was given.
pub async fn keep_shared(core: &Arc<Core>, m: &Manifest, url: &str, path: &str) -> Result<Value, ApiError> {
    let g = media::handed_over(core, &m.app_id, url)?;
    let Some(ours) = &g.ours else {
        return Ok(json!({"size": copy(core, m, &AsSeen::new(g.file, g.size), None, path).await?}));
    };
    let (place, from) = (Place::take(core, &m.app_id, path)?, ours.path());
    let take = move |s: &AppStore| {
        s.take_in(&place.path, &from)?;
        place.saved.store(true, Relaxed);
        Ok(())
    };
    core.with_store(&m.app_id, take).await?;
    Ok(json!({"size": g.size}))
}

// ---------------------------------------------------------------- what goes out

/// One of several that together are the content of a request.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Piece {
    text: Option<String>,
    base64: Option<String>,
    file: Option<String>,
    clip: Option<String>,
    #[serde(default)]
    offset: u64,
    length: Option<u64>,
}

/// Finds everything that the app wants to send.
pub async fn attach(core: &Arc<Core>, m: &Manifest, who: &Caller, r: &mut AppRequest) -> Result<(), ApiError> {
    if let Some(v) = r.json.take() {
        if !r.headers.keys().any(|k| k.eq_ignore_ascii_case("content-type")) {
            r.headers.insert("Content-Type".into(), "application/json".into());
        }
        if r.body.replace(v.to_string()).is_some() {
            return Err(ApiError::invalid(fetch::ONE_BODY));
        }
    }
    let mut all = Vec::new();
    for p in std::mem::take(&mut r.body_parts) {
        let from = match (p.text, p.base64, p.file, p.clip) {
            (Some(t), None, None, None) => {
                all.push(Part::Bytes(t.into_bytes()));
                continue;
            }
            (None, Some(b), None, None) => {
                all.push(Part::Bytes(B64.decode(b.as_bytes()).map_err(|_| ApiError::invalid("body_parts 里的 base64 格式有误"))?));
                continue;
            }
            (None, None, Some(f), None) => {
                let (file, size) = core.with_store(&m.app_id, move |s| s.existing_file(&f)).await?;
                AsSeen::new(file, size)
            }
            (None, None, None, Some(c)) => {
                api::permit(core, m, "dashcam.read", &Value::Null, who).await?;
                media::clip(core, &m.app_id, who.ctx, &c).await?
            }
            _ => return Err(ApiError::invalid("body_parts 的每一项写 text、base64、file、clip 里的一个")),
        };
        let start = p.offset.min(from.size);
        let end = p.length.map_or(from.size, |n| start.saturating_add(n).min(from.size));
        all.push(Part::File(from, start..end));
    }
    if !all.is_empty() && r.content.replace(all.into()).is_some() {
        return Err(ApiError::invalid(fetch::ONE_BODY));
    }
    if r.method.is_none() && (r.body.is_some() || r.body_base64.is_some() || r.content.is_some()) {
        r.method = Some("POST".into());
    }
    Ok(())
}

// ---------------------------------------------------------------- what an app does with its files

#[derive(Deserialize)]
struct At {
    path: String,
}

pub async fn call(core: &Arc<Core>, m: &Manifest, who: &Caller, method: &str, p: Value) -> Result<Value, ApiError> {
    let app = m.app_id.as_str();
    let is_free = |path: &str| core.files.is_free(app, path);
    match method {
        "files.read" => {
            #[derive(Deserialize)]
            struct P {
                path: String,
                #[serde(default)]
                offset: u64,
                length: Option<u64>,
            }
            let P { path, offset, length } = params(p)?;
            let most = length.unwrap_or(MOST_AT_ONCE).min(MOST_AT_ONCE);
            let (part, size) = core.with_store(app, move |s| s.read_file(&path, offset, most)).await?;
            // Nobody should take the beginning for all of it.
            if length.is_none() && size.saturating_sub(offset) > most {
                return Err(ApiError::invalid(format!("文件有 {}，一次最多读 8 MB，请用 offset 和 length 分段读", usage::size(size))));
            }
            Ok(json!({"base64": B64.encode(part), "size": size}))
        }
        "files.write" => {
            #[derive(Deserialize)]
            struct P {
                path: String,
                base64: String,
                #[serde(default)]
                append: bool,
            }
            let P { path, base64, append } = params(p)?;
            is_free(&path)?;
            let bytes = B64.decode(base64.as_bytes()).map_err(|_| ApiError::invalid("base64 格式有误"))?;
            usage::may_store(core, bytes.len() as u64)?;
            Ok(json!({"size": core.with_store(app, move |s| s.write_file(&path, &bytes, append)).await?}))
        }
        "files.list" => {
            let prefix = p["prefix"].as_str().unwrap_or_default().to_owned();
            let saving = core.files.view(app);
            let (files, used) = core.with_store(app, move |s| s.list_files(&prefix)).await?;
            let files: Vec<Value> = files.into_iter().map(|f| json!({"path": f.rel, "size": f.size, "modified_ms": f.modified_ms})).collect();
            Ok(json!({"files": files, "used_bytes": used, "free_bytes": usage::room(core), "saving": saving}))
        }
        "files.move" => {
            #[derive(Deserialize)]
            struct P {
                from: String,
                to: String,
            }
            let P { from, to } = params(p)?;
            is_free(&from)?;
            is_free(&to)?;
            core.with_store(app, move |s| s.move_file(&from, &to)).await?;
            Ok(json!({}))
        }
        "files.delete" => {
            let At { path } = params(p)?;
            is_free(&path)?;
            core.with_store(app, move |s| s.delete_file(&path)).await?;
            Ok(json!({}))
        }
        "files.stop" => Ok(json!({"stopped": core.files.stop(app, Some(&params::<At>(p)?.path)).await})),
        "files.url" => {
            let At { path } = params(p)?;
            let (token, s) = page_session(core, who)?;
            let kind = http::content_type(&path).to_owned();
            let (file, size) = core.with_store(app, move |s| s.existing_file(&path)).await?;
            Ok(json!({"url": media::issue(core, token, &s, None, media::Source::Shared(Given { file, size, ours: None }, kind))}))
        }
        "files.share" => {
            #[derive(Deserialize)]
            struct P {
                #[serde(default)]
                paths: Vec<String>,
                #[serde(default)]
                clips: Vec<String>,
                #[serde(default)]
                title: String,
                #[serde(default = "twenty_minutes")]
                valid_s: u64,
            }
            fn twenty_minutes() -> u64 {
                to_phone::VALID_S
            }
            let P { paths, clips, title, valid_s } = params(p)?;
            if paths.is_empty() && clips.is_empty() {
                return Err(ApiError::invalid("至少要有一个文件"));
            }
            if !(1..=7 * 86_400).contains(&valid_s) {
                return Err(ApiError::invalid("valid_s 应为 1 到 604800"));
            }
            if !clips.is_empty() {
                api::permit(core, m, "dashcam.read", &Value::Null, who).await?;
                clips.iter().try_for_each(|c| dashcam::clip_at(c).map(drop))?;
            }
            let files = core.with_store(app, move |s| paths.iter().map(|p| s.existing_file(p)).collect::<Result<Vec<_>, _>>()).await?;
            let all = files.into_iter().map(|(f, _)| to_phone::Content::File(f)).chain(clips.into_iter().map(to_phone::Content::Clip));
            Ok(to_phone::link(core, app, &title, valid_s, all.collect()))
        }
        _ => Err(ErrorCode::NotSupported.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_on_its_way_needs_its_place_and_the_folders_around_it() {
        let it = Arc::new(Coming { have: AtomicU64::new(0), all: AtomicU64::new(NOT_KNOWN), stop: Notify::new() });
        let on_its_way = |paths: &[&str]| paths.iter().map(|p| (("app".to_owned(), (*p).to_owned()), it.clone())).collect::<All>();
        // Something of the same app comes before it, and something of another one after.
        let mut all = on_its_way(&["a-", "a/b.mp4", "z"]);
        all.insert(("other".into(), "a/c".into()), it.clone());
        for (path, is) in [("a/b.mp4", true), ("a", true), ("a/b.mp4.part", true), ("a/b", false), ("a/b.mp4x", false), ("a/c", false), ("b.mp4", false), ("a/b.mp4.part.part", false)] {
            assert_eq!(free(&all, "app", path).is_err(), is, "{path}");
        }
        assert!(free(&on_its_way(&["a.part"]), "app", "a").is_err(), "that is where the first pieces of the other one would go");
    }
}
