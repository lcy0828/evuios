//! What the car records onto its USB drive, for apps. `SentryClips` and `SavedClips` have a folder for each
//! event, `RecentClips` goes on all the time.
//!
//! Since firmware 2026.20 the car may write to `EncryptedClips/` instead, with keys that belong to the
//! Tesla account. That is listed and marked, and nothing here tries to open it.
//!
//! The drive is only ever read, so that the car's own recorder has it for itself. Nobody is told when the
//! car writes something; somebody has to look, see [`run`].

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use evpkg_spec::{Cap, Grant, Manifest};
use evuios_api::{ApiError, Context, ErrorCode};
use evuios_store::Folder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Semaphore};

use crate::api::{self, Caller};
use crate::bus::To;
use crate::core::Core;
use crate::{automation, cameras, clips, usage};

const LOOK_EVERY: Duration = Duration::from_secs(15);
/// The car writes `event.json` and the picture a moment after the clips, if at all.
const SETTLE: Duration = Duration::from_secs(60);
/// Counting goes through every folder of the drive.
const COUNT_AGAIN: Duration = Duration::from_secs(60);
/// Anything shorter was cut off before there was a picture in it.
const SHORTEST_CLIP: u64 = 1024;
/// About a minute is what a clip has. The car may have stopped recording before it noted the event.
const LAST_SECOND: i64 = 58;

/// About a minute, as each of the cameras has recorded it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Segment {
    pub start: String,
    pub clips: BTreeMap<&'static str, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Trigger {
    pub segment: usize,
    pub at_s: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Event {
    pub id: String,
    pub kind: &'static str,
    pub time: String,
    pub reason: String,
    pub city: String,
    pub street: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub trigger_camera: Option<&'static str>,
    pub trigger: Option<Trigger>,
    pub encrypted: bool,
    pub thumbnail: Option<String>,
    pub segments: Vec<Segment>,
}

impl Event {
    fn without_place(self) -> Self {
        Self { city: String::new(), street: String::new(), latitude: None, longitude: None, ..self }
    }

    /// For everybody who may know about the drive, so without the place.
    fn in_short(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind, "time": self.time, "reason": self.reason,
            "trigger_camera": self.trigger_camera, "encrypted": self.encrypted, "thumbnail": self.thumbnail,
        })
    }
}

/// `event.json`
#[derive(Deserialize, Default)]
#[serde(default)]
struct Said {
    timestamp: String,
    city: String,
    street: String,
    reason: String,
    camera: String,
    est_lat: String,
    est_lon: String,
}

pub fn locate_teslacam_root() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("EVUIOS_TESLACAM_DIR") {
        let p = PathBuf::from(custom);
        if p.is_dir() {
            return Some(p);
        }
    }
    let defaults = [
        "/mnt/usb/TeslaCam",
        "/mnt/media/TeslaCam",
        "/media/TeslaCam",
        "/run/media/TeslaCam",
    ];
    for d in defaults {
        let p = Path::new(d);
        if p.is_dir() {
            return Some(p.to_path_buf());
        }
    }
    for parent in ["/mnt/usb", "/media", "/run/media"] {
        if let Ok(entries) = fs::read_dir(parent) {
            for e in entries.flatten() {
                let candidate = e.path().join("TeslaCam");
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Never the same as an empty one. It may be back in a moment: the car switches it off when it sleeps.
fn no_drive() -> ApiError {
    ApiError::new(ErrorCode::VehicleOffline, "没有找到记录仪 U 盘")
}

/// The file behind a path that an app was given. A drive can carry links too, and this program may read
/// everything they could lead to.
pub fn clip_at(path: &str) -> Result<PathBuf, ApiError> {
    let root = locate_teslacam_root().ok_or_else(no_drive)?;
    let fits = (path.ends_with(".mp4") || path.ends_with(".png")) && Path::new(path).components().all(|c| matches!(c, Component::Normal(_)));
    let full = root.join(path);
    let inside = || Some(full.canonicalize().ok()?.starts_with(root.canonicalize().ok()?));
    if fits && full.is_file() && inside() == Some(true) { Ok(full) } else { Err(ApiError::invalid("录像不存在")) }
}

// ---------------------------------------------------------------- what is where

/// An event, or a day of `RecentClips`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    kind: &'static str,
    /// Its path. What comes last is the car's name for it, normally the local time.
    id: String,
    encrypted: bool,
}

/// Newest first. The same time can be there more than once.
fn order(id: &str) -> (Reverse<&str>, &str) {
    (Reverse(name_of(id)), id)
}

fn name_of(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// `2026-12-18_22-10-13` as `2026-12-18T22:10:13`
fn as_time(name: &str) -> Option<String> {
    let fits = |(i, c)| match i {
        4 | 7 | 13 | 16 => c == b'-',
        10 => c == b'_',
        _ => u8::is_ascii_digit(&c),
    };
    (name.len() == 19 && name.bytes().enumerate().all(fits)).then(|| format!("{}T{}", &name[..10], name[11..].replace('-', ":")))
}

/// What is in a folder, and whether it is one too. Links are neither. The car makes them as it needs
/// them, so one that is not there is an empty one.
fn list(dir: &Path) -> io::Result<Vec<(String, bool)>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut all = Vec::new();
    for e in entries {
        let e = e?;
        let kind = e.file_type().ok().filter(|t| t.is_dir() || t.is_file());
        all.extend(kind.and_then(|t| Some((e.file_name().into_string().ok()?, t.is_dir()))));
    }
    Ok(all)
}

fn folders(dir: &Path) -> io::Result<impl Iterator<Item = String> + use<>> {
    Ok(list(dir)?.into_iter().filter(|(_, is_folder)| *is_folder).map(|(name, _)| name))
}

/// All events, newest first. An error means that it could not be seen, and not that there are none.
fn events_on(root: &Path) -> io::Result<Vec<Place>> {
    let mut all = Vec::new();
    for (above, encrypted) in [("", false), ("EncryptedClips/", true)] {
        for (folder, kind) in [("SentryClips", "sentry"), ("SavedClips", "saved")] {
            let folder = format!("{above}{folder}");
            all.extend(folders(&root.join(&folder))?.map(|name| Place { kind, id: format!("{folder}/{name}"), encrypted }));
        }
    }
    let loose = folders(&root.join("EncryptedClips"))?.filter(|name| as_time(name).is_some());
    all.extend(loose.map(|name| Place { kind: "sentry", id: format!("EncryptedClips/{name}"), encrypted: true }));
    all.sort_by(|a, b| order(&a.id).cmp(&order(&b.id)));
    // With the drive all folders go, too.
    fs::metadata(root).map(|_| all)
}

/// Newer cars have a folder for each day of `RecentClips`, older ones have everything in one.
fn days_on(root: &Path) -> io::Result<Vec<Place>> {
    let mut all = Vec::new();
    for (folder, encrypted) in [("RecentClips", false), ("EncryptedClips/RecentClips", true)] {
        let day = |(name, is_folder): (String, bool)| if is_folder { Some(name) } else { Some(name.strip_suffix(".mp4")?.get(..10)?.to_owned()) };
        let days: BTreeSet<String> = list(&root.join(folder))?.into_iter().filter_map(day).collect();
        all.extend(days.into_iter().map(|day| Place { kind: "recent", id: format!("{folder}/{day}"), encrypted }));
    }
    Ok(all)
}

/// A readable MP4 starts with an `ftyp` box; encrypted or corrupt files do not.
fn looks_like_mp4(path: &Path) -> bool {
    let mut head = [0u8; 8];
    fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head[4..] == b"ftyp"
}

fn segments_of(root: &Path, p: &Place) -> Vec<Segment> {
    // `2026-12-18_22-10-13-front.mp4`
    let mut all: BTreeMap<String, Segment> = BTreeMap::new();
    let loose = p.id.strip_suffix(name_of(&p.id)).filter(|_| p.kind == "recent");
    for folder in [Some(p.id.as_str()), loose.map(|f| f.trim_end_matches('/'))].into_iter().flatten() {
        for e in fs::read_dir(root.join(folder)).into_iter().flatten().flatten() {
            let Ok(name) = e.file_name().into_string() else { continue };
            let Some((start, camera)) = name.strip_suffix(".mp4").and_then(|n| n.rsplit_once('-')) else { continue };
            let Some(camera) = cameras::lookup_camera_spec(camera) else { continue };
            let here = folder == p.id || start.starts_with(name_of(&p.id));
            if here && e.metadata().is_ok_and(|m| m.is_file() && m.len() >= SHORTEST_CLIP) {
                let s = all.entry(start.to_owned()).or_insert_with(|| Segment { start: as_time(start).unwrap_or_else(|| start.to_owned()), clips: BTreeMap::new() });
                s.clips.insert(camera.slot, format!("{folder}/{name}"));
            }
        }
    }
    all.into_values().collect()
}

/// How the car numbers them in `event.json`.
fn camera_of(number: &str) -> Option<&'static str> {
    Some(match number.trim() {
        "0" | "1" | "2" => "front",
        "3" | "5" => "left_repeater",
        "4" | "6" => "right_repeater",
        "7" | "8" => "back",
        _ => return None,
    })
}

/// From one local time to a later one, both like `2026-12-18T22:10:13`.
fn seconds_between(a: &str, b: &str) -> Option<i64> {
    let of_day = |t: &str| {
        let n: Vec<i64> = t.get(11..19)?.split(':').map_while(|n| n.parse().ok()).collect();
        if let [h, m, s] = n[..] { Some(h * 3600 + m * 60 + s) } else { None }
    };
    Some((of_day(b)? - of_day(a)?).rem_euclid(86_400))
}

/// The car makes a file first, and fills it after that.
fn is_written(file: &Path) -> bool {
    file.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn read_event(root: &Path, p: &Place) -> Event {
    let folder = root.join(&p.id);
    let said = Folder::open(&folder).and_then(|f| f.read("event.json", 64 * 1024)).ok();
    let said: Said = said.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let segments = segments_of(root, p);
    // The last one that had begun by then.
    let trigger = segments.iter().rposition(|s| s.start <= said.timestamp).and_then(|segment| {
        let at_s = seconds_between(&segments[segment].start, &said.timestamp)?.min(LAST_SECOND);
        Some(Trigger { segment, at_s })
    });
    let one = trigger.map_or(segments.last(), |t| segments.get(t.segment)).and_then(|s| s.clips.values().next());
    let name = name_of(&p.id);
    let degrees = |v: &str| v.parse::<f64>().ok().filter(|v| v.is_finite());
    Event {
        kind: p.kind,
        time: if said.timestamp.is_empty() { as_time(name).unwrap_or_else(|| name.to_owned()) } else { said.timestamp },
        reason: said.reason,
        city: said.city,
        street: said.street,
        latitude: degrees(&said.est_lat),
        longitude: degrees(&said.est_lon),
        trigger_camera: camera_of(&said.camera),
        trigger,
        encrypted: p.encrypted || one.is_some_and(|c| !looks_like_mp4(&root.join(c))),
        thumbnail: is_written(&folder.join("thumb.png")).then(|| format!("{}/thumb.png", p.id)),
        segments,
        id: p.id.clone(),
    }
}

/// Newest first, those after `before`. Where it happened is told only to those who may know.
pub fn events(limit: usize, before: Option<&str>, places: bool) -> Result<Vec<Event>, ApiError> {
    let root = locate_teslacam_root().ok_or_else(no_drive)?;
    let (days, events) = days_on(&root).and_then(|d| Ok((d, events_on(&root)?))).map_err(|_| no_drive())?;
    let mut all = [days, events].concat();
    all.sort_by(|a, b| order(&a.id).cmp(&order(&b.id)));
    let wanted = all.iter().filter(|p| before.is_none_or(|b| order(&p.id) > order(b))).take(limit);
    Ok(wanted.map(|p| read_event(&root, p)).map(|e| if places { e } else { e.without_place() }).collect())
}

/// Going through a clip keeps the drive busy, and the car is recording to it.
static READING: Semaphore = Semaphore::const_new(2);

/// What the car has written into the pictures of a clip.
pub async fn telemetry(path: &str, places: bool) -> Result<Value, ApiError> {
    let full = clip_at(path)?;
    let turn = READING.acquire().await.map_err(|_| ErrorCode::Internal)?;
    let read = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        clips::read_drive_data(&full)
    });
    let mut data = read.await.map_err(|_| ErrorCode::Internal)?.map_err(|_| ApiError::invalid("录像读不出来，可能已损坏或被加密"))?;
    if !places {
        data.points.iter_mut().for_each(|p| (p.lat, p.lon) = (None, None));
    }
    Ok(json!(data))
}

// ---------------------------------------------------------------- how much is there

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
struct Amount {
    files: u64,
    bytes: u64,
}

#[derive(Debug, Default)]
struct Contents {
    sentry: Amount,
    saved: Amount,
    recent: Amount,
    encrypted: Amount,
    empty_files: u64,
    latest: Option<String>,
}

impl Contents {
    fn of(root: &Path) -> Self {
        let mut all = Self::default();
        [all.sentry, all.saved, all.recent, all.encrypted] = ["SentryClips", "SavedClips", "RecentClips", "EncryptedClips"].map(|folder| all.count(&root.join(folder), 3));
        all
    }

    fn count(&mut self, dir: &Path, depth: usize) -> Amount {
        let mut n = Amount::default();
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() && depth > 0 {
                let more = self.count(&e.path(), depth - 1);
                n = Amount { files: n.files + more.files, bytes: n.bytes + more.bytes };
            }
            if !meta.is_file() {
                continue;
            }
            n = Amount { files: n.files + 1, bytes: n.bytes + meta.len() };
            if let Some(name) = e.file_name().to_str().filter(|n| n.ends_with(".mp4")) {
                self.empty_files += u64::from(meta.len() < SHORTEST_CLIP);
                self.latest = self.latest.take().max(name.get(..19).and_then(as_time));
            }
        }
        n
    }
}

#[derive(Default)]
pub struct Dashcam {
    counted: Mutex<Option<(Instant, PathBuf, Contents)>>,
    seen: Mutex<Option<Seen>>,
}

/// `None` without a drive.
pub async fn disk(core: &Core) -> Option<Value> {
    let root = locate_teslacam_root()?;
    let mut counted = core.dashcam.counted.lock().await;
    if !counted.as_ref().is_some_and(|(at, of, _)| *of == root && at.elapsed() < COUNT_AGAIN) {
        let r = root.clone();
        let all = tokio::task::spawn_blocking(move || Contents::of(&r)).await.unwrap_or_default();
        *counted = Some((Instant::now(), root.clone(), all));
    }
    let ((_, _, all), space) = (counted.as_ref()?, usage::disk(&root)?);
    Some(json!({
        "total_bytes": space.total, "free_bytes": space.free, "latest": all.latest, "empty_files": all.empty_files,
        "sentry": all.sentry, "saved": all.saved, "recent": all.recent, "encrypted": all.encrypted,
    }))
}

// ---------------------------------------------------------------- what is new

/// How the drive was when somebody looked.
#[derive(Debug, Default)]
struct Seen {
    /// Where it is, and how large. Another one is another drive.
    drive: Option<(PathBuf, u64)>,
    events: BTreeSet<String>,
    /// Those that the car was still writing, and since when.
    unfinished: BTreeMap<String, Instant>,
    latest: Option<String>,
}

/// When the newest clip begins, as far as names tell.
fn latest_on(root: &Path, events: &[Place]) -> Option<String> {
    let recent = ["RecentClips", "EncryptedClips/RecentClips"].map(|f| root.join(f)).into_iter().flat_map(|all| {
        let day = folders(&all).ok().and_then(Iterator::max).map(|day| all.join(day));
        [Some(all), day].into_iter().flatten()
    });
    // There may be nothing in the newest event yet.
    let names = recent.chain(events.iter().take(2).map(|e| root.join(&e.id))).flat_map(|dir| list(&dir).unwrap_or_default());
    names.filter(|(name, is_folder)| !is_folder && name.ends_with(".mp4")).filter_map(|(name, _)| as_time(name.get(..19)?)).max()
}

/// Reads hardly more than names. What is there when a drive is seen for the first time is not new.
fn compare(root: Option<PathBuf>, before: Seen, at: Instant) -> (Seen, Vec<Value>) {
    let space = root.as_deref().and_then(usage::disk);
    let news = |what: &str, event: Value, latest: &Option<String>| json!({"what": what, "event": event, "latest": latest, "total_bytes": space.map(|s| s.total), "free_bytes": space.map(|s| s.free)});
    let Some(root) = root else {
        let gone = before.drive.map(|_| news("removed", Value::Null, &None));
        return (Seen::default(), gone.into_iter().collect());
    };
    // It is just being pulled out. Taken for an empty one, all of it would be new the next time.
    let Ok(places) = events_on(&root) else { return (before, Vec::new()) };
    let mut now = Seen {
        latest: latest_on(&root, &places),
        events: places.iter().map(|p| p.id.clone()).collect(),
        unfinished: BTreeMap::new(),
        drive: Some((root.clone(), space.map_or(0, |s| s.total))),
    };
    // Two drives of the same kind may take turns.
    let nothing_in_common = !before.events.is_empty() && !now.events.is_empty() && before.events.is_disjoint(&now.events);
    if before.drive != now.drive || nothing_in_common {
        let connected = news("connected", Value::Null, &now.latest);
        return (now, vec![connected]);
    }
    let mut new = Vec::new();
    for p in places.iter().rev().filter(|p| !before.events.contains(&p.id)) {
        let since = before.unfinished.get(&p.id).copied().unwrap_or(at);
        let has = |file: &str| is_written(&root.join(&p.id).join(file));
        if has("event.json") && has("thumb.png") || at.duration_since(since) >= SETTLE {
            new.push(news("event", read_event(&root, p).in_short(), &now.latest));
        } else {
            now.events.remove(&p.id);
            now.unfinished.insert(p.id.clone(), since);
        }
    }
    if now.latest > before.latest {
        new.push(news("clip", Value::Null, &now.latest));
    }
    (now, new)
}

/// Nobody else is told, so for nobody else it is worth a look.
fn anyone_listens(core: &Core) -> bool {
    let may = |m: &Manifest, ctx| api::may(core, m, "dashcam.disk", &Value::Null, &Caller { app_id: m.app_id.clone(), ctx, session: None });
    let listens = |m: &Manifest| {
        let id = &m.app_id;
        let page = core.sessions.is_open(id) && matches!(core.grant(id, Cap::Dashcam), Grant::WhileUsing | Grant::Always);
        let hears = m.plugin.as_ref().is_some_and(|p| p.events.iter().any(|e| e == "dashcam.changed"));
        page
            || hears && core.plugins.view(id)["running"] == true && may(m, Context::Plugin)
            || core.native.is_running(id) && may(m, Context::Program)
            || automation::waits_for(core, m, "dashcam.changed") && may(m, Context::Automation)
    };
    !core.is_stopped() && core.apps.snapshot().apps.values().map(|a| a.manifest()).any(|m| m.declares(Cap::Dashcam) && listens(m))
}

/// Looks once, and tells apps what is new.
pub async fn look(core: &Arc<Core>) {
    let mut seen = core.dashcam.seen.lock().await;
    let before = seen.take();
    if !anyone_listens(core) {
        return;
    }
    let work = tokio::task::spawn_blocking(move || compare(locate_teslacam_root(), before.unwrap_or_default(), Instant::now()));
    let Ok((now, news)) = work.await else { return };
    *seen = Some(now);
    for n in news {
        // Also when it is about a drive that is gone, so not those who may call `dashcam.events`.
        core.bus.send(To::Readers("dashcam.disk"), "dashcam.changed", n);
    }
}

pub async fn run(core: Arc<Core>) {
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        look(&core).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drive that goes away after the test.
    struct Drive(PathBuf);

    impl Drive {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("evuios-drive-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn put(&self, path: &str, content: &[u8]) {
            let at = self.0.join(path);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, content).unwrap();
        }

        fn clip(&self, path: &str) {
            self.put(path, &[b"\0\0\0\x10ftypmp42".as_slice(), &[0; 2048]].concat());
        }

        fn event(&self, id: &str) {
            self.clip(&format!("{id}/{}-front.mp4", name_of(id)));
            self.put(&format!("{id}/event.json"), b"{}");
            self.put(&format!("{id}/thumb.png"), b"png");
        }

        fn read(&self, id: &str) -> Event {
            let all = [events_on(&self.0).unwrap(), days_on(&self.0).unwrap()].concat();
            read_event(&self.0, all.iter().find(|p| p.id == id).unwrap_or_else(|| panic!("no {id} in {all:?}")))
        }
    }

    impl Drop for Drive {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn what_set_off_an_event_is_found_in_its_clips() {
        let d = Drive::new("trigger");
        let id = "SentryClips/2026-12-18_22-11-54";
        for (start, camera) in [("22-10-13", "front"), ("22-11-13", "front"), ("22-11-13", "back"), ("22-11-13", "roof")] {
            d.clip(&format!("{id}/2026-12-18_{start}-{camera}.mp4"));
        }
        d.put(&format!("{id}/2026-12-18_22-12-13-front.mp4"), b"cut off");
        let about = |v: Value| d.put(&format!("{id}/event.json"), v.to_string().as_bytes());
        about(json!({"timestamp": "2026-12-18T22:10:52", "city": "上海", "reason": "sentry_aware_object_detection", "camera": "6", "est_lat": "31.2", "est_lon": "nan"}));
        let e = d.read(id);
        assert_eq!((e.kind, e.time.as_str(), e.trigger_camera, e.latitude, e.longitude), ("sentry", "2026-12-18T22:10:52", Some("right_repeater"), Some(31.2), None));
        assert_eq!(e.trigger, Some(Trigger { segment: 0, at_s: 39 }));
        assert_eq!(e.segments.iter().map(|s| (s.start.as_str(), s.clips.len())).collect::<Vec<_>>(), [("2026-12-18T22:10:13", 1), ("2026-12-18T22:11:13", 2)]);
        assert!(!e.encrypted && e.thumbnail.is_none());
        for (time, trigger) in [
            // The car went on for a while after its last clip.
            ("2026-12-18T22:30:00", Some(Trigger { segment: 1, at_s: 58 })),
            ("2026-12-19T00:00:03", Some(Trigger { segment: 1, at_s: 58 })),
            ("2026-12-18T22:00:00", None),
            ("", None),
            ("nonsense", None),
            ("2026-12-18Tzz:99:99", None),
            ("2026-12-18T99999999", None),
        ] {
            about(json!({"timestamp": time}));
            assert_eq!(d.read(id).trigger, trigger, "{time}");
        }
        // Nothing is made up when the car has not said it.
        d.put(&format!("{id}/event.json"), b"{");
        let e = d.read(id);
        assert_eq!((e.time.as_str(), e.reason.as_str(), e.city.as_str(), e.trigger_camera), ("2026-12-18T22:11:54", "", "", None));
        d.clip(&format!("{id}/2026-12-18_23-59-50-front.mp4"));
        about(json!({"timestamp": "2026-12-19T00:00:03"}));
        assert_eq!(d.read(id).trigger, Some(Trigger { segment: 2, at_s: 13 }), "over midnight");
        // A link could lead to anything there is in the car.
        for (from, to) in [("event.json", "elsewhere.json"), ("2026-12-18_23-00-00-front.mp4", "2026-12-18_22-11-13-front.mp4")] {
            let _ = fs::rename(d.0.join(id).join(from), d.0.join(id).join(to));
            std::os::unix::fs::symlink(to, d.0.join(id).join(from)).unwrap();
        }
        let e = d.read(id);
        assert_eq!((e.time.as_str(), e.segments.len()), ("2026-12-18T22:11:54", 3));
    }

    #[test]
    fn recent_clips_are_there_by_day_whether_the_car_sorts_them_or_not() {
        let d = Drive::new("recent");
        for path in ["2026-12-17_23-59-00-front.mp4", "2026-12-18_08-00-00-front.mp4", "2026-12-18/2026-12-18_09-00-00-front.mp4", "2026-12-19/2026-12-19_10-00-00-back.mp4"] {
            d.clip(&format!("RecentClips/{path}"));
        }
        d.put("EncryptedClips/RecentClips/2026-12-19/2026-12-19_11-00-00-front.mp4", &[7; 4096]);
        d.event("EncryptedClips/2026-12-19_12-00-00");
        let days: Vec<_> = days_on(&d.0).unwrap().into_iter().map(|p| (p.id, p.encrypted)).collect();
        let day = |id: &str, encrypted| (id.to_owned(), encrypted);
        assert_eq!(days, [day("RecentClips/2026-12-17", false), day("RecentClips/2026-12-18", false), day("RecentClips/2026-12-19", false), day("EncryptedClips/RecentClips/2026-12-19", true)]);
        let e = d.read("RecentClips/2026-12-18");
        assert_eq!((e.kind, e.time.as_str(), e.trigger), ("recent", "2026-12-18", None));
        assert_eq!(e.segments.iter().map(|s| s.clips["front"].as_str()).collect::<Vec<_>>(), ["RecentClips/2026-12-18_08-00-00-front.mp4", "RecentClips/2026-12-18/2026-12-18_09-00-00-front.mp4"]);
        let events = events_on(&d.0).unwrap();
        assert_eq!(events.iter().map(|p| (p.kind, p.id.as_str())).collect::<Vec<_>>(), [("sentry", "EncryptedClips/2026-12-19_12-00-00")]);
        let all = Contents::of(&d.0);
        assert_eq!((all.recent.files, all.encrypted.files, all.latest.as_deref()), (4, 4, Some("2026-12-19T12:00:00")));
        assert_eq!(latest_on(&d.0, &events), all.latest);
    }

    #[test]
    fn counting_tells_what_is_there_and_what_was_cut_off() {
        let d = Drive::new("count");
        d.event("SentryClips/2026-12-18_22-11-54");
        d.put("SavedClips/2026-12-18_23-00-00/2026-12-18_23-00-00-front.mp4", b"");
        let all = Contents::of(&d.0);
        assert_eq!((all.sentry, all.saved), (Amount { files: 3, bytes: 2065 }, Amount { files: 1, bytes: 0 }));
        assert_eq!((all.empty_files, all.latest.as_deref()), (1, Some("2026-12-18T23:00:00")));
    }

    #[test]
    fn only_what_comes_after_the_first_look_is_new() {
        let d = Drive::new("news");
        let said = |news: &[Value]| news.iter().map(|n| format!("{} {}", n["what"].as_str().unwrap(), n["event"]["id"].as_str().unwrap_or_default())).collect::<Vec<_>>();
        let start = Instant::now();
        let root = || Some(d.0.clone());
        let look = |seen: Seen, s: u64| {
            let (seen, news) = compare(root(), seen, start + Duration::from_secs(s));
            (seen, said(&news))
        };
        assert!(compare(None, Seen::default(), start).1.is_empty(), "there never was one");
        d.event("SentryClips/2026-12-18_10-00-00");
        let (seen, news) = look(Seen::default(), 0);
        assert_eq!(news, ["connected "]);
        assert_eq!(look(seen, 15).1, [""; 0]);

        // The picture comes last, and sometimes not at all.
        let (seen, _) = look(Seen::default(), 0);
        let (new, slow) = ("SavedClips/2026-12-18_11-00-00", "SentryClips/2026-12-18_12-00-00");
        d.event(new);
        for file in ["event.json", "thumb.png"] {
            d.put(&format!("{slow}/{file}"), b"");
        }
        let (seen, news) = look(seen, 15);
        assert_eq!(news, [format!("event {new}"), "clip ".into()]);
        let (seen, news) = look(seen, 74);
        assert_eq!(news, [""; 0]);
        let (seen, news) = look(seen, 75);
        assert_eq!(news, [format!("event {slow}")]);
        // The owner deletes something.
        fs::remove_dir_all(d.0.join(new)).unwrap();
        let (seen, news) = look(seen, 90);
        assert_eq!(news, [""; 0]);

        // It cannot be read for a moment, and then it can.
        let (folder, aside) = (d.0.join("SentryClips"), d.0.join("aside"));
        fs::rename(&folder, &aside).unwrap();
        d.put("SentryClips", b"no folder");
        assert!(events_on(&d.0).is_err() && events_on(&d.0.join("gone")).is_err());
        let (seen, news) = look(seen, 95);
        assert_eq!(news, [""; 0]);
        fs::remove_file(&folder).unwrap();
        fs::rename(&aside, &folder).unwrap();
        let (seen, news) = look(seen, 100);
        assert_eq!(news, [""; 0]);

        // Another drive of the same size, and then none.
        fs::remove_dir_all(d.0.join("SentryClips")).unwrap();
        d.event("SentryClips/2026-12-01_10-00-00");
        let (seen, news) = look(seen, 105);
        assert_eq!(news, ["connected "]);
        let (seen, news) = compare(None, seen, start);
        assert_eq!(said(&news), ["removed "]);
        assert_eq!((&news[0]["latest"], &news[0]["free_bytes"]), (&Value::Null, &Value::Null));
        assert!(compare(None, seen, start).1.is_empty());
    }
}
