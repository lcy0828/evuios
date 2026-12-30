//! What the owner made of EvuiOS outlives the computer it runs on: one encrypted file on the phone,
//! brought back on this car or another one. And the opposite: leaving nothing behind for the next owner.
//!
//! The file holds what belongs to a person (rules, decisions, places, what apps and their programs
//! saved) and nothing that belongs to the car: not its VIN, passcode or log, and not what was changed on
//! it. Apps are not inside. They come again from where they came from, and only from the same publisher.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::{Cap, Grant, is_safe_rel_path, is_valid_app_id};
use evuios_apps::installed::KEEP_DATA_S;
use evuios_apps::{UNSIGNED, data_dir_name};
use evuios_store::app::{FILES, KV};
use evuios_store::{FileIn, Folder, PART, remove_tree};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bus::To;
use crate::core::Core;
use crate::devices::Linked;
use crate::places::Place;
use crate::session::random_hex;
use crate::state::{AppRules, Saved, Shortcut};
use crate::{native, notices, partners, qr_pocket, sealed, store, to_phone, usage};

/// Goes up only when an older EvuiOS would misunderstand the file. Unknown fields are ignored.
const FORMAT: u32 = 1;
const LIST: &str = "backup.json";
/// How long it may be, and also what is in it.
const MAX_FILE: u64 = 1024 * 1024 * 1024;
const MAX_LIST: u64 = 32 * 1024 * 1024;
/// So this much of what apps have saved goes in, also when nothing of it can be made any smaller.
const MAX_DATA: u64 = 900 * 1024 * 1024;
/// What a file takes besides what is in it.
const EACH_FILE: u64 = 1536;
const MAX_FILES_PER_APP: usize = 200_000;
/// As long as the link in the QR code works.
const KEEP_FILE: Duration = Duration::from_secs(20 * 60);
const WAIT_FOR_PHONE: Duration = Duration::from_secs(30 * 60);
/// An app keeps here what it can fetch or compute again. Programs know the last one as `~/.cache`.
const NOT_SAVED: &[&str] = &["files/cache/", "cache/", ".cache/"];

/// One app as the owner had it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Part {
    pub app_id: String,
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub source: Option<String>,
    /// As text, because a newer EvuiOS may know more of them.
    pub grants: BTreeMap<String, String>,
    /// What the owner has said about others that help it.
    pub partners: BTreeMap<String, partners::Word>,
    pub settings: BTreeMap<String, Value>,
    pub rules: AppRules,
    pub shortcuts: Vec<Shortcut>,
    pub background_off: bool,
    pub devices: BTreeMap<String, Linked>,
    /// Files of this size and more are not in the backup, because there was no room for them.
    pub files_below: Option<u64>,
    /// The same for everything that its program has put next to them by itself.
    pub own_left_out: bool,
}

impl Part {
    fn dir(&self) -> String {
        data_dir_name(&self.app_id, &self.publisher)
    }

    fn is_sound(&self) -> bool {
        is_valid_app_id(&self.app_id) && (self.publisher == UNSIGNED || (self.publisher.len() == 64 && self.publisher.bytes().all(|b| b.is_ascii_hexdigit())))
    }

    /// Without a signature anybody could take the name, so nothing is allowed because of it.
    fn grants(&self) -> BTreeMap<Cap, Grant> {
        if self.publisher == UNSIGNED {
            return BTreeMap::new();
        }
        let known = self.grants.iter().filter_map(|(c, g)| Some((Cap::parse(c)?, serde_json::from_value(json!(g)).ok()?)));
        known.filter(|(c, g)| c.accepts(*g)).collect()
    }

    fn partners(&self) -> BTreeMap<String, partners::Word> {
        self.partners.iter().filter(|(_, w)| self.publisher != UNSIGNED && w.is_of(|p| p != UNSIGNED)).map(|(id, w)| (id.clone(), w.clone())).collect()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct SourceRef {
    url: String,
    name: String,
    pubkey: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct List {
    format: u32,
    made_at: u64,
    version: String,
    #[serde(default)]
    home: Option<String>,
    theme: String,
    theme_follows_day_night: bool,
    places: Vec<Place>,
    sources: Vec<SourceRef>,
    /// Read one by one: an app this version does not understand must not cost the others.
    apps: Vec<Value>,
    /// About as much as there is to put back.
    bytes: u64,
}

/// Came from a backup and is not installed yet.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Waiting {
    part: Part,
    until: u64,
}

struct Incoming {
    key: String,
    path: PathBuf,
    since: Instant,
    busy: bool,
}

struct Opened {
    id: String,
    dir: PathBuf,
    list: List,
    parts: Vec<Part>,
}

pub struct Backup {
    waiting: Saved<BTreeMap<String, Waiting>>,
    incoming: Mutex<Option<Incoming>>,
    opened: Mutex<Option<Opened>>,
    installing: tokio::sync::Mutex<()>,
}

impl Backup {
    pub fn open(root: &Path, now: u64) -> Self {
        let _ = remove_tree(&folder(root));
        let waiting: Saved<BTreeMap<String, Waiting>> = Saved::open(root.join("state/restored.json"));
        if waiting.read(|w| w.values().any(|x| x.until <= now)) {
            let _ = waiting.change(|w| w.retain(|_, x| x.until > now));
        }
        Self { waiting, incoming: Mutex::default(), opened: Mutex::default(), installing: tokio::sync::Mutex::default() }
    }
}

/// Everything here is gone after a restart.
fn folder(root: &Path) -> PathBuf {
    root.join("backup")
}

fn new_folder(root: &Path) -> io::Result<PathBuf> {
    let d = folder(root);
    fs::create_dir_all(&d)?;
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
    Ok(d)
}

// ---------------------------------------------------------------- making one

fn parts(core: &Core) -> Vec<Part> {
    let grants = core.grants.get();
    let words = core.partners.get();
    let links = core.devices.links.get();
    let s = core.settings.get();
    let mut out: Vec<Part> = core
        .apps
        .snapshot()
        .apps
        .iter()
        .map(|(id, a)| {
            let m = a.manifest();
            let own = grants.get(id).into_iter().flatten();
            Part {
                app_id: id.clone(),
                name: m.name.clone(),
                version: m.version.clone(),
                publisher: a.publisher.clone(),
                source: a.source.clone(),
                grants: own.filter_map(|(c, g)| Some((c.wire().to_owned(), json!(g).as_str()?.to_owned()))).collect(),
                partners: words.get(id).cloned().unwrap_or_default(),
                settings: s.app_settings.get(id).cloned().unwrap_or_default(),
                rules: s.rules.get(id).cloned().unwrap_or_default(),
                shortcuts: s.shortcuts.get(id).cloned().unwrap_or_default(),
                background_off: s.background_off.contains(id),
                devices: links.get(id).cloned().unwrap_or_default(),
                files_below: None,
                own_left_out: false,
            }
        })
        .collect();
    // Not back yet from the last move, but still the owner's.
    let here: Vec<String> = out.iter().map(Part::dir).collect();
    out.extend(core.backup.waiting.get().into_iter().filter(|(d, _)| !here.contains(d)).map(|(_, w)| w.part));
    out
}

/// One file that an app has saved, or everything that its program has put next to them by itself: that may
/// be of use only as a whole.
struct Load {
    /// Which of the parts.
    part: usize,
    own: bool,
    files: Vec<String>,
    bytes: u64,
}

fn data_of(core: &Core, p: &Part) -> PathBuf {
    core.cfg.store_root.join("data").join(p.dir())
}

/// What there is to save. Then what is too much of it.
fn loads(core: &Core, parts: &[Part]) -> (Vec<Load>, Vec<Load>) {
    let mut all = Vec::new();
    for (part, p) in parts.iter().enumerate() {
        let Ok(dir) = Folder::open(&data_of(core, p)) else { continue };
        let mut own = Load { part, own: true, files: Vec::new(), bytes: 0 };
        for l in dir.list() {
            // Nor what is only half here.
            if !is_safe_rel_path(&l.rel) || l.rel.ends_with(PART) || NOT_SAVED.iter().any(|c| l.rel.starts_with(c)) {
                continue;
            }
            let bytes = l.size + EACH_FILE;
            if l.rel == KV || is_kept_by_app(&l.rel) {
                all.push(Load { part, own: false, files: vec![l.rel], bytes });
            } else {
                own.bytes += bytes;
                own.files.push(l.rel);
            }
        }
        all.extend(Some(own).filter(|l| !l.files.is_empty()));
    }
    // The small ones first, so that a film does not cost everything else.
    all.sort_by(|a, b| (a.files[0] != KV, a.bytes).cmp(&(b.files[0] != KV, b.bytes)));
    let (mut left, mut files_left) = (MAX_DATA, vec![MAX_FILES_PER_APP; parts.len()]);
    all.into_iter().partition(|l| match (left.checked_sub(l.bytes), files_left[l.part].checked_sub(l.files.len())) {
        (Some(bytes), Some(files)) => {
            (left, files_left[l.part]) = (bytes, files);
            true
        }
        _ => false,
    })
}

fn is_kept_by_app(rel: &str) -> bool {
    rel.strip_prefix(FILES).is_some_and(|r| r.starts_with('/'))
}

/// Notes in the parts what is left out, and says it to the owner.
fn note_left_out(parts: &mut [Part], left_out: &[Load]) -> Vec<Value> {
    let mut sums: BTreeMap<(usize, bool), (u64, usize)> = BTreeMap::new();
    for l in left_out {
        let p = &mut parts[l.part];
        if l.own {
            p.own_left_out = true;
        } else {
            let size = l.bytes - EACH_FILE;
            p.files_below = Some(p.files_below.map_or(size, |n| n.min(size)));
        }
        let (bytes, files) = sums.entry((l.part, l.own)).or_default();
        *bytes += l.bytes;
        *files += l.files.len();
    }
    sums.into_iter().map(|((part, own), (bytes, files))| json!({"name": parts[part].name, "bytes": bytes, "files": files, "own": own})).collect()
}

fn put(tar: &mut tar::Builder<impl Write>, name: &str, mode: u32, size: u64, from: impl Read) -> io::Result<()> {
    let mut h = tar::Header::new_gnu();
    h.set_size(size);
    h.set_mode(mode & 0o700);
    h.set_entry_type(tar::EntryType::Regular);
    // Exactly the size it said, whatever happens to the file meanwhile.
    tar.append_data(&mut h, name, from.chain(io::repeat(0)).take(size))
}

/// Returns what there was no room for.
fn write(core: &Core, path: &Path, code: &str) -> io::Result<Vec<Value>> {
    let mut parts = parts(core);
    let (loads, left_out) = loads(core, &parts);
    let left_out = note_left_out(&mut parts, &left_out);
    let bytes = loads.iter().map(|l| l.bytes).sum();
    usage::room_for(core, bytes).map_err(io::Error::other)?;
    let s = core.settings.get();
    let own_source = |u: &str| !u.starts_with("file:");
    let list = List {
        format: FORMAT,
        made_at: core.now(),
        version: env!("CARGO_PKG_VERSION").into(),
        home: s.home,
        theme: s.theme,
        theme_follows_day_night: s.theme_follows_day_night,
        places: core.places.all(),
        sources: core.sources.list().into_iter().filter(|s| own_source(&s.url)).map(|s| SourceRef { url: s.url, name: s.name, pubkey: s.pubkey }).collect(),
        apps: parts.iter().map(|p| json!(p)).collect(),
        bytes,
    };
    let f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    let sealed = sealed::Writer::new(io::BufWriter::new(f), code)?;
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(sealed, flate2::Compression::fast()));
    let text = serde_json::to_vec(&list)?;
    put(&mut tar, LIST, 0o600, text.len() as u64, text.as_slice())?;
    for l in &loads {
        let p = &parts[l.part];
        let shelf = core.shelves.at(data_of(core, p));
        let _one = shelf.hold();
        let dir = Folder::open(&data_of(core, p))?;
        for rel in &l.files {
            let f = match dir.file(rel) {
                // Gone since a moment ago.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                f => f?,
            };
            let m = f.metadata()?;
            put(&mut tar, &format!("data/{}/{rel}", p.dir()), m.mode(), m.len(), f)?;
        }
    }
    let out = tar.into_inner()?.finish()?.finish()?.into_inner().map_err(io::IntoInnerError::into_error)?;
    out.sync_all()?;
    Ok(left_out)
}

fn file_name(core: &Core) -> String {
    let t = core.clock.at(core.now());
    let (y, m, d) = t.date;
    format!("EvuiOS-{y:04}{m:02}{d:02}-{:02}{:02}.evbackup", t.minute / 60, t.minute % 60)
}

pub async fn make(core: &Arc<Core>) -> Result<Value, String> {
    let code = sealed::new_code();
    let c = core.clone();
    // What a program is writing would be copied half done. They go on as soon as the file is there.
    let writing = tokio::task::spawn_blocking(move || {
        let parts = parts(&c);
        let own = loads(&c, &parts).0.into_iter().filter(|l| l.own).map(|l| parts[l.part].app_id.clone());
        own.filter(|id| c.native.is_running(id)).collect()
    });
    let held = native::hold(core, writing.await.unwrap_or_default()).await;
    let (c, k) = (core.clone(), code.clone());
    let (path, size, left_out) = tokio::task::spawn_blocking(move || {
        let dir = new_folder(&c.cfg.store_root).map_err(|e| format!("无法保存：{e}"))?.join(random_hex::<8>());
        let made = fs::create_dir(&dir).and_then(|()| {
            let path = dir.join(file_name(&c));
            let left_out = write(&c, &path, &k)?;
            let n = fs::metadata(&path)?.len();
            Ok((path, n, left_out))
        });
        made.map_err(|e| {
            let _ = fs::remove_dir_all(&dir);
            tracing::warn!(%e, "backup not made");
            format!("备份没有完成：{e}")
        })
    })
    .await
    .map_err(|_| "内部错误".to_owned())??;
    drop(held);
    let link = to_phone::link(core, "evuios", "备份", KEEP_FILE.as_secs(), vec![to_phone::Content::File(FileIn::at(&path))]);
    tokio::spawn(async move {
        tokio::time::sleep(KEEP_FILE).await;
        let _ = path.parent().map(fs::remove_dir_all);
    });
    core.audit("evuios", None, "system", "做了一份备份");
    Ok(json!({"code": code, "size": size, "left_out": left_out, "href": link["path"], "url": link["url"], "qr_svg": link["qr_svg"]}))
}

// ---------------------------------------------------------------- getting one from the phone

pub fn receive(core: &Core) -> Result<Value, String> {
    cancel(core);
    let key = random_hex::<16>();
    let path = new_folder(&core.cfg.store_root).map_err(|e| format!("无法接收：{e}"))?.join("incoming");
    let _ = fs::remove_file(&path);
    let url = format!("{}/phone/restore/{key}", qr_pocket::detect_pocket_base_url(core.port()));
    *core.backup.incoming.lock().unwrap() = Some(Incoming { key, path, since: Instant::now(), busy: false });
    Ok(json!({"url": url, "qr_svg": qr_pocket::render_qr_svg(&url, 3)}))
}

pub fn cancel(core: &Core) {
    if let Some(i) = core.backup.incoming.lock().unwrap().take() {
        let _ = fs::remove_file(i.path);
    }
    if let Some(o) = core.backup.opened.lock().unwrap().take() {
        let _ = fs::remove_dir_all(o.dir);
    }
}

fn with_incoming<R>(core: &Core, key: &str, f: impl FnOnce(&mut Incoming) -> Result<R, String>) -> Result<R, String> {
    let mut g = core.backup.incoming.lock().unwrap();
    let i = g.as_mut().filter(|i| qr_pocket::verify_pocket_token(&i.key, key) && i.since.elapsed() < WAIT_FOR_PHONE);
    f(i.ok_or("链接已失效，请在车机上重新扫码")?)
}

pub fn link_works(core: &Core, key: &str) -> bool {
    with_incoming(core, key, |_| Ok(())).is_ok()
}

/// A piece of the file. Answers how much is here, so the phone knows where to go on after a break.
pub fn piece(core: &Core, key: &str, at: u64, body: &[u8]) -> Result<u64, String> {
    usage::room_for(core, body.len() as u64)?;
    with_incoming(core, key, |i| {
        if i.busy {
            return Err("车机正在打开这份备份".into());
        }
        if at == 0 {
            let _ = fs::remove_file(&i.path);
        }
        let mut f = fs::OpenOptions::new().append(true).create(true).mode(0o600).open(&i.path).map_err(|e| format!("车机没能保存：{e}"))?;
        let have = f.metadata().map_or(0, |m| m.len());
        if at != have {
            return Ok(have);
        }
        if have + body.len() as u64 > MAX_FILE {
            return Err("文件太大，不是 EvuiOS 的备份".into());
        }
        f.write_all(body).map_err(|e| format!("车机没能保存：{e}"))?;
        i.since = Instant::now();
        Ok(have + body.len() as u64)
    })
}

/// With the code from the phone. The rest is decided on the car's screen.
pub async fn unlock(core: &Arc<Core>, key: &str, code: &str) -> Result<(), String> {
    let path = with_incoming(core, key, |i| {
        if std::mem::replace(&mut i.busy, true) {
            return Err("车机正在打开这份备份".into());
        }
        Ok(i.path.clone())
    })?;
    let (c, code) = (core.clone(), code.to_owned());
    let r = tokio::task::spawn_blocking(move || {
        let dir = folder(&c.cfg.store_root).join(random_hex::<8>());
        unpack(&path, &code, &dir, |n| usage::room_for(&c, n)).inspect_err(|_| {
            let _ = fs::remove_dir_all(&dir);
        })
    });
    let r = r.await.map_err(|_| "内部错误".to_owned()).and_then(|r| r);
    let opened = match r {
        Ok(o) => o,
        Err(e) => {
            // The code can be typed again without sending the file again.
            let _ = with_incoming(core, key, |i| {
                i.busy = false;
                Ok(())
            });
            return Err(e);
        }
    };
    // The owner may have changed their mind on the car's screen meanwhile.
    let wanted = with_incoming(core, key, |_| Ok(())).is_ok();
    if !wanted {
        let _ = fs::remove_dir_all(&opened.dir);
        return Err("车机上已经取消".into());
    }
    if let Some(i) = core.backup.incoming.lock().unwrap().take() {
        let _ = fs::remove_file(i.path);
    }
    let view = review(core, &opened);
    *core.backup.opened.lock().unwrap() = Some(opened);
    core.bus.send(To::System, "backup.opened", view);
    Ok(())
}

fn unpack(path: &Path, code: &str, dir: &Path, room_for: impl Fn(u64) -> Result<(), String>) -> Result<Opened, String> {
    let bad = |e: io::Error| match e.kind() {
        io::ErrorKind::InvalidInput => "这不是 EvuiOS 的备份文件".to_owned(),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => "打不开：恢复码不对，或者文件不完整".into(),
        _ => format!("打不开：{e}"),
    };
    let f = fs::File::open(path).map_err(|_| "还没有收到文件".to_owned())?;
    let mut plain = flate2::read::GzDecoder::new(sealed::Reader::new(io::BufReader::new(f), code).map_err(bad)?);
    let mut tar = tar::Archive::new(&mut plain);
    let mut all = tar.entries().map_err(bad)?;
    let wrong = || "备份的内容有误".to_owned();
    let first = all.next().ok_or_else(wrong)?.map_err(bad)?;
    if first.path_bytes().as_ref() != LIST.as_bytes() || first.size() > MAX_LIST {
        return Err(wrong());
    }
    let list: List = serde_json::from_reader(first).map_err(|_| wrong())?;
    if list.format > FORMAT {
        return Err(format!("这份备份来自更新的 EvuiOS {}，请先升级这台车上的 EvuiOS", list.version));
    }
    let parts: Vec<Part> = list.apps.iter().filter_map(|v| serde_json::from_value::<Part>(v.clone()).ok()).filter(Part::is_sound).collect();
    room_for(list.bytes)?;
    let mut left = MAX_FILE;
    let mut files_left: BTreeMap<String, usize> = parts.iter().map(|p| (p.dir(), MAX_FILES_PER_APP)).collect();
    fs::create_dir_all(dir.join("data")).map_err(bad)?;
    for e in all {
        let mut e = e.map_err(bad)?;
        let name = String::from_utf8(e.path_bytes().into_owned()).map_err(|_| wrong())?;
        let Some((app, rel)) = name.strip_prefix("data/").and_then(|n| n.split_once('/')) else { continue };
        if !is_safe_rel_path(rel) || !e.header().entry_type().is_file() {
            return Err(wrong());
        }
        // An app that could not be read above.
        let Some(files) = files_left.get_mut(app) else { continue };
        *files = files.checked_sub(1).ok_or_else(wrong)?;
        left = left.checked_sub(e.size()).ok_or_else(wrong)?;
        let to = dir.join("data").join(app).join(rel);
        fs::create_dir_all(to.parent().unwrap_or(dir)).map_err(bad)?;
        // A program may have fetched others, and wants to run them again.
        let mode = 0o600 | (e.header().mode().unwrap_or(0) & 0o100);
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&to).map_err(bad)?;
        io::copy(&mut e, &mut f).and_then(|_| f.sync_all()).map_err(bad)?;
    }
    // Up to the very end: only there is it certain that nothing was cut off.
    io::copy(&mut plain, &mut io::sink()).map_err(bad)?;
    io::copy(plain.get_mut(), &mut io::sink()).map_err(bad)?;
    Ok(Opened { id: random_hex::<8>(), dir: dir.to_owned(), list, parts })
}

/// What the owner sees before agreeing.
fn review(core: &Core, o: &Opened) -> Value {
    let here = core.apps.snapshot().apps;
    let apps: Vec<Value> = o
        .parts
        .iter()
        .map(|p| {
            let now = match here.get(&p.app_id) {
                Some(a) if a.publisher == p.publisher => "installed",
                Some(_) => "other_publisher",
                None if p.publisher == UNSIGNED => "unsigned",
                None => "missing",
            };
            json!({"app_id": p.app_id, "name": p.name, "state": now})
        })
        .collect();
    let always = o.parts.iter().flat_map(|p| {
        let g = p.grants().into_iter().filter(|(c, g)| *g == Grant::Always && c.default_grant() != Grant::Always);
        g.map(|(c, _)| json!({"app": p.name, "title": c.title_zh()})).collect::<Vec<_>>()
    });
    let known = core.sources.urls();
    json!({
        "id": o.id, "made_at": o.list.made_at, "version": o.list.version, "apps": apps, "always": always.collect::<Vec<_>>(),
        "rules": o.parts.iter().map(|p| p.rules.enabled.len()).sum::<usize>(), "devices": o.parts.iter().map(|p| p.devices.len()).sum::<usize>(),
        "places": o.list.places.iter().map(|p| &p.name).collect::<Vec<_>>(),
        "sources": o.list.sources.iter().filter(|s| !known.contains(&s.url)).map(|s| json!({"name": s.name, "url": s.url})).collect::<Vec<_>>(),
        "unreadable": o.list.apps.len() - o.parts.len(),
    })
}

pub fn view(core: &Core) -> Value {
    let waiting = core.backup.waiting.read(|w| w.values().map(|w| json!({"app_id": w.part.app_id, "name": w.part.name, "unsigned": w.part.publisher == UNSIGNED})).collect::<Vec<_>>());
    json!({"waiting": waiting, "opened": core.backup.opened.lock().unwrap().as_ref().map(|o| review(core, o))})
}

// ---------------------------------------------------------------- putting it back

pub async fn restore(core: &Arc<Core>, id: &str) -> Result<Value, String> {
    let o = {
        let mut g = core.backup.opened.lock().unwrap();
        if g.as_ref().is_none_or(|o| o.id != id) {
            return Err("这份备份已经失效，请重新扫码".into());
        }
        g.take().expect("just looked")
    };
    let r = put_back(core, &o).await;
    // With what these apps had here before.
    let _ = tokio::task::spawn_blocking(move || remove_tree(&o.dir)).await;
    core.theme_changed();
    core.bus.send(To::System, "state.changed", json!({}));
    let c = core.clone();
    tokio::spawn(async move { store::sync_all(&c).await });
    r?;
    core.audit("evuios", None, "system", "从备份恢复");
    Ok(view(core))
}

async fn put_back(core: &Arc<Core>, o: &Opened) -> Result<(), String> {
    let failed = |e: io::Error| format!("恢复没有完成，可以再试一次：{e}");
    for s in o.list.sources.iter().filter(|s| s.url.starts_with("http") && s.url.len() <= store::MAX_URL && s.pubkey.len() == 64) {
        core.sources.remember(&s.url, &s.name, &s.pubkey).map_err(failed)?;
    }
    core.places.bring_back(core, &o.list.places).map_err(failed)?;
    core.settings
        .change(|s| {
            s.theme_follows_day_night = o.list.theme_follows_day_night;
            // From when that app is back.
            s.home.clone_from(&o.list.home);
            if !o.list.theme.is_empty() {
                s.theme.clone_from(&o.list.theme);
            }
        })
        .map_err(failed)?;
    let until = core.now() + KEEP_DATA_S;
    for p in &o.parts {
        let dir = p.dir();
        core.backup.waiting.change(|w| w.insert(dir.clone(), Waiting { part: p.clone(), until })).map_err(failed)?;
        let here = core.apps.get(&p.app_id).is_some_and(|a| a.publisher == p.publisher);
        if here {
            core.bus.send(To::App(p.app_id.clone()), "app.suspend", json!({"reason": "正在恢复"}));
            store::halt(core, &p.app_id).await;
            core.files.stop(&p.app_id, None).await;
        }
        let (c, from, old, part) = (core.clone(), o.dir.join("data").join(&dir), o.dir.join("before").join(&dir), p.clone());
        let data = tokio::task::spawn_blocking(move || {
            let to = c.cfg.store_root.join("data").join(&dir);
            let shelf = c.shelves.at(to.clone());
            let _one = shelf.hold();
            fs::create_dir_all(&from)?;
            if to.exists() {
                fs::create_dir_all(old.parent().unwrap_or(&old))?;
                fs::rename(&to, &old)?;
            }
            fs::rename(&from, &to).inspect_err(|_| {
                let _ = fs::rename(&old, &to);
            })?;
            stay(&old, &to, &part)?;
            c.apps.keep_data(&dir, until)
        });
        let data = data.await.map_err(io::Error::other).and_then(|r| r).map_err(failed);
        if here {
            settle(core, &p.app_id);
            store::activate(core, &p.app_id);
            core.bus.send(To::App(p.app_id.clone()), "app.reload", json!({}));
        }
        data?;
    }
    Ok(())
}

/// What was too much for the backup is not lost because of it: it stays as it is.
fn stay(old: &Path, new: &Path, p: &Part) -> io::Result<()> {
    let old = match Folder::open(old) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let new = Folder::open(new)?;
    if let Some(n) = p.files_below {
        for l in old.list().iter().filter(|l| l.size >= n && is_kept_by_app(&l.rel)) {
            old.hand(&l.rel, &new)?;
        }
    }
    if p.own_left_out {
        for name in old.names()?.iter().filter(|n| *n != FILES && !n.starts_with(KV)) {
            old.hand(name, &new)?;
        }
    }
    Ok(())
}

/// Called when an app was installed: what the owner had decided about it before applies again.
pub fn settle(core: &Core, app_id: &str) {
    let Some(a) = core.apps.get(app_id) else { return };
    let dir = data_dir_name(app_id, &a.publisher);
    let Some(p) = core.backup.waiting.read(|w| w.get(&dir).map(|w| w.part.clone())).filter(|p| p.publisher == a.publisher) else { return };
    let m = a.manifest();
    let saved = core
        .grants
        .change(|g| g.entry(app_id.into()).or_default().extend(p.grants().into_iter().filter(|(c, _)| m.declares(*c))))
        .and_then(|()| match p.partners() {
            words if words.is_empty() => Ok(()),
            words => core.partners.change(|w| w.entry(app_id.into()).or_default().extend(words)),
        })
        .and_then(|()| match p.publisher == UNSIGNED {
            true => Ok(()),
            false => core.devices.links.change(|l| l.entry(app_id.into()).or_default().extend(p.devices.clone())),
        })
        .and_then(|()| {
            core.settings.change(|s| {
                s.app_settings.insert(app_id.into(), p.settings.clone());
                s.rules.insert(app_id.into(), p.rules.clone());
                s.shortcuts.insert(app_id.into(), p.shortcuts.clone());
                if p.background_off { s.background_off.insert(app_id.into()) } else { s.background_off.remove(app_id) }
            })
        });
    if saved.is_ok() {
        let _ = core.backup.waiting.change(|w| w.remove(&dir));
        core.audit(app_id, None, "system", "从备份恢复了设置、授权和数据");
    }
}

/// Installs again what the backup names, and what is installed without its files being there, from the
/// same publisher. What the owner had allowed comes back with it, or never went; what a newer version
/// asks for besides is asked when it is used.
pub async fn bring_back(core: &Arc<Core>) {
    let Ok(_one) = core.backup.installing.try_lock() else { return };
    if core.is_stopped() {
        return;
    }
    let waiting = core.backup.waiting.get().into_values().map(|w| w.part).filter(|p| core.apps.get(&p.app_id).is_none());
    let mut gone: Vec<_> = waiting.map(|p| (p.app_id, p.publisher, p.name)).collect();
    let installed = core.apps.snapshot().apps.into_iter().filter(|(id, _)| !core.apps.is_here(id));
    gone.extend(installed.map(|(id, a)| (id, a.publisher, a.current.manifest.name)));
    let mut back = Vec::new();
    for (app_id, publisher, name) in gone.into_iter().filter(|(_, p, _)| p != UNSIGNED) {
        let offers = core.sources.offers().into_iter().filter(|o| o.entry.manifest.app_id == app_id && o.publisher == publisher);
        let Some(o) = offers.reduce(|a, b| if evuios_apps::newer(&a.entry.manifest.version, &b.entry.manifest.version) { b } else { a }) else { continue };
        let r = match store::fetch_offer(core, &o, None).await {
            Ok(got) if got.publisher != publisher => continue,
            Ok(got) => store::commit(core, got, None).await,
            Err(e) => Err(e.message),
        };
        match r {
            Ok(_) => back.push(name),
            Err(e) => tracing::warn!(app = app_id, e, "not installed again yet"),
        }
    }
    if !back.is_empty() {
        notices::show(core, "evuios", "backup", &format!("已装回：{}", back.join("、")), "info");
    }
}

// ---------------------------------------------------------------- leaving nothing behind

const MARK: &str = "erase-everything";
/// What came with the release, as the installer has it. Everything else is the owner's.
const RELEASE: &[&str] = &["bin", "scripts", "local-repos", "apps"];
const RELEASE_APPS: &[&str] = &["evuios.hub", "EvuiOSHub"];

pub fn can_erase() -> Result<(), String> {
    if crate::keeper::is_there() { Ok(()) } else { Err("这份 EvuiOS 不是用安装脚本装的，请在车机终端卸载".into()) }
}

/// The rest happens at the next start, before anything is read. A power cut only delays it.
pub fn erase(core: &Core) -> Result<(), String> {
    fs::write(core.cfg.store_root.join(MARK), "").map_err(|e| format!("没有开始清空：{e}"))?;
    core.native.stop_channels();
    for id in core.apps.ids() {
        crate::launcher::remove_app(&id);
    }
    core.restart.notify_one();
    Ok(())
}

pub fn finish_erasing(root: &Path, run_root: &Path) {
    let mark = root.join(MARK);
    if !mark.exists() {
        return;
    }
    let gone = |p: PathBuf| {
        if let Err(e) = remove_tree(&p) {
            tracing::error!(%e, path = ?p, "not erased");
        }
    };
    let clear = |dir: &Path, keep: &[&str]| {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            if !keep.iter().any(|k| e.file_name() == *k) {
                gone(e.path());
            }
        }
    };
    // What could not be undone on the car can still be undone later.
    clear(&root.join("state"), &["vehicle-ledger.json", "vehicle-ledger.json.bak"]);
    clear(&root.join("apps"), RELEASE_APPS);
    // Which program is the car's browser says nothing about the owner, and without it the screen may stay locked.
    clear(root, &[RELEASE, &["state", MARK, crate::browser::FILE]].concat());
    for d in ["browser-profiles", "native", "hotspot", "appearance", "tsnet.key", "privacy-summary.json"] {
        gone(run_root.join(d));
    }
    for e in fs::read_dir(run_root).into_iter().flatten().flatten() {
        if e.file_name().to_str().is_some_and(|n| n.starts_with("channel-")) {
            gone(e.path());
        }
    }
    let _ = fs::OpenOptions::new().write(true).truncate(true).open(run_root.join("evuios-daemon.log"));
    gone(mark);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erasing_leaves_the_program_and_what_is_still_to_undo() {
        let root = std::env::temp_dir().join(format!("evuios-erase-{}", std::process::id()));
        let all = ["bin/version", "scripts/on_car.sh", "local-repos/repo.json", "apps/evuios.hub/a", "state/vehicle-ledger.json", "state/settings.json", "state/index.v1.json",
            "apps/evui.trips/1/a", "data/evui.trips@ab/kv.json", "browser/x/Cookies", ".previous/state/settings.json", "run/browser-profiles/x", "run/evuios-daemon.log", "browsers"];
        for f in all {
            fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            fs::write(root.join(f), "x").unwrap();
        }
        let run = root.with_extension("run");
        fs::rename(root.join("run"), &run).unwrap();
        finish_erasing(&root, &run);
        assert!(root.join("data").exists(), "only when asked");
        fs::write(root.join(MARK), "").unwrap();
        finish_erasing(&root, &run);
        let left: Vec<bool> = all.iter().map(|f| f.strip_prefix("run/").map_or(root.join(f), |f| run.join(f)).exists()).collect();
        assert_eq!(left, [true, true, true, true, true, false, false, false, false, false, false, false, true, true]);
        assert_eq!(fs::metadata(run.join("evuios-daemon.log")).unwrap().len(), 0);
        assert!(!root.join(MARK).exists() && !root.join("data").exists());
        for d in [root, run] {
            fs::remove_dir_all(d).unwrap();
        }
    }
}
