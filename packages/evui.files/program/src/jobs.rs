//! What takes a while: copying, moving, deleting, packing. It goes on when the page is closed, can be
//! stopped at any time, and never leaves half a file behind.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, lchown, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::fail::{Fail, is_the_end, say};
use crate::mounts::{self, Mount};
use crate::names::{self, to_text};
use crate::{App, archive, lock, part, trash};

const PIECE: usize = 1024 * 1024;
const OFTEN: Duration = Duration::from_millis(150);
const MOST_TROUBLES: usize = 20;
const REMEMBERED: usize = 20;
/// The system has to go on living, above all where the files are really in its memory.
const SPARE: u64 = 48 * 1024 * 1024;
/// Whoever has not waited for it wants to know when it is done.
const LONG: Duration = Duration::from_secs(5);
/// How much may be written before somebody makes sure that it is on the drive.
const LOOSE: u64 = 64 * 1024 * 1024;
const LOOSE_FILES: usize = 128;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Copy,
    Move,
    Delete,
    Trash,
    Restore,
    Zip,
    Unpack,
    /// Copies for the phone or another app, where EvuiOS finds them.
    Out,
}

/// When something of the same name is there already.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Clash {
    #[default]
    Both,
    Replace,
    Skip,
}

#[derive(Deserialize)]
pub struct Order {
    kind: Kind,
    paths: Vec<String>,
    to: Option<String>,
    #[serde(default)]
    clash: Clash,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Counting,
    Running,
    /// Everything has been said to the drive, but it has not written it all yet.
    Saving,
    Done,
    Failed,
    Stopped,
}

#[derive(Clone, Serialize)]
pub struct View {
    id: u64,
    kind: Kind,
    state: State,
    what: String,
    count: usize,
    to: Option<String>,
    bytes: u64,
    all_bytes: u64,
    items: u64,
    all_items: u64,
    now: String,
    troubles: Vec<Value>,
    trouble_count: usize,
    /// Why nothing more could be done.
    why: Option<String>,
    made: Vec<String>,
}

pub struct Job {
    view: Mutex<(View, Instant)>,
    stop: AtomicBool,
}

#[derive(Default)]
pub struct Jobs {
    all: Mutex<BTreeMap<u64, Arc<Job>>>,
    last: AtomicU64,
}

impl Jobs {
    pub fn view(&self) -> Vec<View> {
        lock(&self.all).values().map(|j| lock(&j.view).0.told()).collect()
    }

    pub fn stop(&self, id: u64) {
        if let Some(j) = lock(&self.all).get(&id) {
            j.stop.store(true, Ordering::Relaxed);
        }
    }

    pub fn stop_all(&self) {
        for j in lock(&self.all).values() {
            j.stop.store(true, Ordering::Relaxed);
        }
    }

    pub fn is_busy(&self) -> bool {
        lock(&self.all).values().any(|j| !lock(&j.view).0.is_over())
    }

    pub fn forget(&self, id: u64) {
        let mut all = lock(&self.all);
        if all.get(&id).is_some_and(|j| lock(&j.view).0.is_over()) {
            all.remove(&id);
        }
    }
}

impl View {
    fn is_over(&self) -> bool {
        matches!(self.state, State::Done | State::Failed | State::Stopped)
    }

    /// Thousands of names, several times a second, are of no use to anybody before the end.
    fn told(&self) -> Self {
        let made = if self.is_over() { self.made.clone() } else { Vec::new() };
        Self { made, what: self.what.clone(), to: self.to.clone(), now: self.now.clone(), troubles: self.troubles.clone(), why: self.why.clone(), ..*self }
    }
}

pub enum End {
    Stopped,
    Failed(String),
}

impl From<io::Error> for End {
    fn from(e: io::Error) -> Self {
        Self::Failed(say(&e))
    }
}

pub type Step<T = ()> = Result<T, End>;

const GUARDED_TREES: &[&str] = &[
    "/usr/tesla",
    "/boot",
    "/proc",
    "/sys",
    "/dev",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/lib64",
    "/usr/libexec",
    "/etc/systemd",
    "/etc/init",
    "/etc/init.d",
    "/etc/passwd",
    "/etc/shadow",
    "/etc/gshadow",
    "/etc/group",
    "/etc/sudoers",
    "/etc/sudoers.d",
];

const GUARDED_ROOTS: &[&str] = &[
    "/",
    "/usr",
    "/etc",
    "/var",
    "/run",
    "/home",
    "/mnt",
    "/opt",
    "/tmp",
    "/root",
    "/opt/games",
    "/opt/games/usr",
    "/opt/games/var",
    "/usr/local",
];

fn normalize_abs(p: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in p.components() {
        match c {
            std::path::Component::Normal(n) => out.push(n),
            std::path::Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

fn canonicalize_deepest(p: &Path) -> Option<PathBuf> {
    let mut cur = p;
    let mut tail = Vec::new();
    loop {
        if let Ok(mut canon) = fs::canonicalize(cur) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return Some(canon);
        }
        tail.push(cur.file_name()?);
        cur = cur.parent()?;
    }
}

fn guard_candidates(p: &Path, follow_leaf: bool) -> Vec<PathBuf> {
    let norm = normalize_abs(p);
    let mut list = Vec::new();
    let mut push_with_alias = |cand: PathBuf| {
        #[cfg(target_os = "macos")]
        if let Ok(stripped) = cand.strip_prefix("/private") {
            let alias = Path::new("/").join(stripped);
            if !list.contains(&alias) {
                list.push(alias);
            }
        }
        if !list.contains(&cand) {
            list.push(cand);
        }
    };
    push_with_alias(norm.clone());

    let is_link = fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
        || fs::symlink_metadata(&norm).is_ok_and(|m| m.file_type().is_symlink());

    if let (Some(parent), Some(name)) = (norm.parent(), norm.file_name())
        && let Some(canon_parent) = canonicalize_deepest(parent)
    {
        push_with_alias(canon_parent.join(name));
    }

    if follow_leaf || !is_link {
        if let Ok(canon) = fs::canonicalize(p) {
            push_with_alias(canon);
        } else if follow_leaf {
            let mut cur = norm;
            for _ in 0..16 {
                let probe = if fs::symlink_metadata(&cur).is_ok() {
                    cur.clone()
                } else if let (Some(parent), Some(name)) = (cur.parent(), cur.file_name())
                    && let Some(cp) = canonicalize_deepest(parent)
                {
                    cp.join(name)
                } else {
                    cur.clone()
                };
                let Ok(target) = fs::read_link(&probe) else {
                    if let Some(deep) = canonicalize_deepest(&probe) {
                        push_with_alias(deep);
                    }
                    break;
                };
                cur = if target.is_absolute() {
                    normalize_abs(&target)
                } else {
                    normalize_abs(&probe.parent().unwrap_or(Path::new("/")).join(target))
                };
                push_with_alias(cur.clone());
                if let Ok(canon) = fs::canonicalize(&cur) {
                    push_with_alias(canon);
                    break;
                }
            }
        } else if let Some(deep) = canonicalize_deepest(&norm) {
            push_with_alias(deep);
        }
    }
    list
}

/// Blocks destructive delete/move/overwrite on critical car and OS paths at any depth.
/// Whoever really means it has the terminal.
fn guard_with(p: &Path, follow_leaf: bool) -> Result<(), Fail> {
    let no = |why: &str| Err(Fail::new(403, "guarded", format!("“{}”{why}", to_text(p.file_name().unwrap_or(p.as_os_str())))));
    let cands = guard_candidates(p, follow_leaf);
    for cand in &cands {
        if cand.components().count() <= 2 || GUARDED_ROOTS.iter().any(|k| cand == Path::new(k)) {
            return no("是系统的关键目录，修改、删掉或搬走车机会出问题。真要这样做，请在终端里操作");
        }
        if GUARDED_TREES.iter().any(|prefix| cand.starts_with(prefix)) {
            return no("属于车机或系统核心文件，不能在这里覆盖、删掉或搬走。真要这样做，请在终端里操作");
        }
    }
    let is_link = !follow_leaf
        && (fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
            || fs::symlink_metadata(normalize_abs(p)).is_ok_and(|m| m.file_type().is_symlink()));
    if !is_link && cands.iter().any(|cand| is_running(cand)) {
        return no(if p.is_dir() { "里有正在运行的程序，修改、删掉或搬走会出问题。真要这样做，请先停掉它，或者在终端里操作" } else { "正在运行，修改、删掉或搬走会出问题。真要这样做，请先停掉它，或者在终端里操作" });
    }
    Ok(())
}

/// Guards a directory entry / symlink itself (Delete, Trash, Move source, Rename source) without
/// rejecting user symlinks whose target points into a guarded tree.
#[cfg(test)]
pub(crate) fn guard_entry(p: &Path) -> Result<(), Fail> {
    guard_with(p, false)
}

/// Guards the resolved target path (following symlinks) for writes, creations, chmod, uploads, and
/// Move / Copy / Rename destinations.
pub(crate) fn guard_target(p: &Path) -> Result<(), Fail> {
    guard_with(p, true)
}

fn guard_in_with(app: &App, all: &[Mount], p: &Path, follow_leaf: bool) -> Result<(), Fail> {
    guard_with(p, follow_leaf)?;
    let cands = guard_candidates(p, follow_leaf);
    let no = |why: &str| Err(Fail::new(403, "guarded", format!("“{}”{why}", to_text(p.file_name().unwrap_or(p.as_os_str())))));
    if cands.iter().any(|c| mounts::is_one(all, c)) {
        return no("是一个磁盘，不能当成文件夹删掉或搬走");
    }
    if cands.iter().any(|c| mounts::has_others(all, c)) {
        return no("里面还挂着别的磁盘，不能整个删掉或搬走");
    }
    if cands.iter().any(|c| [&app.data, &app.package].iter().any(|own| own.starts_with(c))) {
        return no("是 EvuiOS 正在用的，删掉或搬走它就打不开了。真要这样做，请在终端里操作");
    }
    Ok(())
}

pub(crate) fn guard_entry_in(app: &App, all: &[Mount], p: &Path) -> Result<(), Fail> {
    guard_in_with(app, all, p, false)
}

pub(crate) fn guard_target_in(app: &App, all: &[Mount], p: &Path) -> Result<(), Fail> {
    guard_in_with(app, all, p, true)
}

/// Whether a program that runs right now is in there. What keeps the owner's way into the car open, for one,
/// lies among the other files.
fn is_running(p: &Path) -> bool {
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| fs::read_link(e.path().join("exe")).ok()).any(|x| x.starts_with(p))
}

pub fn begin(app: &Arc<App>, o: Order) -> Result<u64, Fail> {
    let paths = o.paths.iter().map(|p| names::path(p, &app.home).map(names::reach)).collect::<Result<Vec<_>, _>>()?;
    let to = o.to.as_ref().map(|p| names::path(p, &app.home).map(names::follow)).transpose()?;
    let Some(first) = paths.first() else { return Err(Fail::bad("没有选择文件")) };
    let all = mounts::all();
    if matches!(o.kind, Kind::Delete | Kind::Trash | Kind::Move) {
        paths.iter().filter(|p| !trash::is_kept(p)).try_for_each(|p| guard_entry_in(app, &all, p))?;
    }
    if o.kind == Kind::Restore && !paths.iter().all(|p| trash::is_kept(p)) {
        return Err(Fail::new(404, "not_found", "已经不在回收站里了"));
    }
    if let Some(to) = &to {
        if !to.is_dir() {
            return Err(Fail::new(404, "not_found", "要放到的文件夹已经不在了"));
        }
        match o.kind {
            Kind::Copy | Kind::Move => {
                guard_target(&to.join(".evuios-guard-probe"))?;
                for p in &paths {
                    let Some(name) = p.file_name() else { continue };
                    let own = to.join(name);
                    if o.clash == Clash::Skip && names::is_taken(&own) {
                        continue;
                    }
                    if o.clash == Clash::Replace {
                        guard_target_in(app, &all, &own)?;
                    } else {
                        let is_dir = fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
                        guard_target_in(app, &all, &names::free(to, name, is_dir))?;
                    }
                }
            }
            Kind::Zip => {
                guard_target_in(app, &all, &names::free(to, &zip_name(&paths), false))?;
            }
            Kind::Unpack => {
                guard_target(&to.join(".evuios-guard-probe"))?;
            }
            _ => {}
        }
        if let Some(e) = mounts::cannot_write(to) {
            return Err(e.into());
        }
        // Otherwise it would copy its own copy, again and again.
        if matches!(o.kind, Kind::Copy | Kind::Move)
            && let Some(p) = paths.iter().find(|p| fs::canonicalize(to).is_ok_and(|t| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) && fs::canonicalize(p).is_ok_and(|p| t.starts_with(p))))
        {
            return Err(Fail::bad(format!("不能把“{}”放进它自己里面", to_text(p.file_name().unwrap_or_default()))));
        }
    } else if matches!(o.kind, Kind::Copy | Kind::Move | Kind::Zip | Kind::Unpack) {
        return Err(Fail::bad("没有写放到哪里"));
    }
    let what = if trash::is_kept(first) { trash::inside(first).map_or_else(String::new, |(it, _)| to_text(it.file_name().unwrap_or_default())) } else { to_text(first.file_name().unwrap_or_default()) };
    let id = app.jobs.last.fetch_add(1, Ordering::Relaxed) + 1;
    let view = View {
        id, kind: o.kind, state: State::Counting, what, count: paths.len(), to: to.as_ref().map(to_text),
        bytes: 0, all_bytes: 0, items: 0, all_items: 0, now: String::new(), troubles: Vec::new(), trouble_count: 0, why: None, made: Vec::new(),
    };
    let job = Arc::new(Job { view: Mutex::new((view, Instant::now())), stop: AtomicBool::new(false) });
    {
        let mut known = lock(&app.jobs.all);
        while known.len() >= REMEMBERED
            && let Some(old) = known.iter().find(|(_, j)| lock(&j.view).0.is_over()).map(|(id, _)| *id)
        {
            known.remove(&old);
        }
        known.insert(id, job.clone());
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let begun = Instant::now();
        let own = to.as_ref().is_some_and(|to| mounts::is_plugged_in(&all, to));
        let mut w = Work { app: &app, job: &job, mounts: all, buf: vec![0; PIECE], since_look: 0, spare: if own { 0 } else { SPARE }, arrived: Vec::new(), loose: 0 };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.run(o.kind, &paths, to.as_deref(), o.clash)));
        let (state, why) = match r {
            Ok(Ok(())) => (State::Done, None),
            Ok(Err(End::Stopped)) => (State::Stopped, None),
            Ok(Err(End::Failed(why))) => (State::Failed, Some(why)),
            Err(_) => (State::Failed, Some("程序内部出错".into())),
        };
        w.show(true, |v| (v.state, v.why, v.now) = (state, why, String::new()));
        let v = lock(&job.view).0.clone();
        if begun.elapsed() > LONG && state != State::Stopped && !app.live.anybody() {
            app.notify(&v.in_words());
        }
    });
    Ok(id)
}

impl View {
    /// For an owner who does something else by now.
    fn in_words(&self) -> String {
        let what = if self.count > 1 { format!("{} 等 {} 项", self.what, self.count) } else { self.what.clone() };
        let how = match self.kind {
            Kind::Copy => "复制",
            Kind::Move => "移动",
            Kind::Delete | Kind::Trash => "删除",
            Kind::Restore => "恢复",
            Kind::Zip => "压缩",
            Kind::Unpack => "解压",
            Kind::Out => "准备",
        };
        match (&self.why, self.trouble_count) {
            (Some(why), _) => format!("{how} {what} 没有做完：{why}"),
            (None, 0) => format!("{how} {what} 已完成"),
            (None, n) => format!("{how} {what} 已完成，有 {n} 项没有成功"),
        }
    }
}

pub struct Work<'a> {
    app: &'a App,
    job: &'a Job,
    mounts: Vec<Mount>,
    buf: Vec<u8>,
    /// How much has been written since somebody looked whether there is still room.
    since_look: u64,
    /// How much of it is not for the owner: nothing on a drive of their own.
    spare: u64,
    arrived: Vec<Arrived>,
    /// How many bytes of it.
    loose: u64,
}

/// Something that is where it should be, but perhaps only in the memory of the car.
struct Arrived {
    to: PathBuf,
    /// Links and folders have none.
    file: Option<File>,
    /// What it was before, if it is not to stay there.
    old: Option<Old>,
}

struct Old {
    at: PathBuf,
    /// Open for as long as it matters whether it is still the same. Drives from a computer give their files
    /// new numbers otherwise.
    file: Option<File>,
    was: Metadata,
}

impl Work<'_> {
    fn show(&self, now: bool, change: impl FnOnce(&mut View)) {
        let mut g = lock(&self.job.view);
        change(&mut g.0);
        if now || g.1.elapsed() > OFTEN {
            g.1 = Instant::now();
            let v = g.0.told();
            // Whoever opens a page holds back everything that is told while they look at the jobs. Told while
            // this is held, each would wait for the other for ever. Nobody but us changes it, so the last word
            // is still about the end.
            drop(g);
            self.app.live.tell(&json!({"job": v}));
        }
    }

    pub fn go_on(&self) -> Step {
        if self.job.stop.load(Ordering::Relaxed) { Err(End::Stopped) } else { Ok(()) }
    }

    pub fn looks_at(&self, p: &Path) {
        self.show(false, |v| v.now = to_text(p.file_name().unwrap_or_default()));
    }

    pub fn bytes(&self, n: u64) {
        self.show(false, |v| v.bytes += n);
    }

    pub fn item(&self) {
        self.show(false, |v| v.items += 1);
    }

    pub fn expects(&self, bytes: u64, items: u64) {
        self.show(true, |v| (v.state, v.all_bytes, v.all_items) = (State::Running, bytes, items));
    }

    /// Goes on with the rest, unless the rest would not work either.
    pub fn trouble(&self, p: &Path, e: &io::Error) -> Step {
        self.note(p, &say(e));
        if is_the_end(e) { Err(End::Failed(say(e))) } else { Ok(()) }
    }

    pub fn note(&self, p: &Path, why: &str) {
        self.show(false, |v| {
            v.trouble_count += 1;
            if v.troubles.len() < MOST_TROUBLES {
                v.troubles.push(json!({"name": to_text(p.file_name().unwrap_or_default()), "path": to_text(p), "why": why}));
            }
        });
    }

    fn made(&self, p: &Path) {
        self.show(false, |v| v.made.push(to_text(p)));
    }

    /// After writing `n` more bytes in this folder, one way or another. What `part::Pace` does for one file.
    pub fn pace(&mut self, dir: &Path, n: u64) {
        self.loose += n;
        if self.loose > LOOSE {
            self.loose = 0;
            // Whether it has worked is asked at the end.
            let _ = mounts::flush(dir);
        }
    }

    /// Before writing `n` more bytes in this folder.
    pub fn room(&mut self, dir: &Path, n: u64) -> Step {
        self.since_look += n;
        if self.since_look > SPARE / 4 {
            self.since_look = 0;
            if mounts::space(dir).is_some_and(|s| s.free < self.spare) {
                return Err(End::Failed("空间快满了，要给车机留一些，先停下来。请删掉一些东西再继续".into()));
            }
        }
        Ok(())
    }

    fn run(&mut self, kind: Kind, paths: &[PathBuf], to: Option<&Path>, clash: Clash) -> Step {
        match (kind, to) {
            (Kind::Copy, Some(to)) => self.bring(kind, paths, to, clash),
            (Kind::Move, Some(to)) => self.bring(kind, paths, to, clash).map_err(|e| match e {
                End::Failed(why) => End::Failed(format!("{why}。没搬过去的都还在原处")),
                End::Stopped => End::Stopped,
            }),
            (Kind::Zip, Some(to)) => {
                let (bytes, items) = self.count(paths)?;
                self.expects(bytes, items);
                let name = zip_name(paths);
                let made = archive::pack(self, paths, to, &name)?;
                self.settle(&made)?;
                self.made(&made);
                Ok(())
            }
            (Kind::Unpack, Some(to)) => {
                for p in paths {
                    let made = archive::unpack(self, p, to)?;
                    self.settle(&made)?;
                    self.made(&made);
                }
                Ok(())
            }
            (Kind::Out, _) => self.out(paths),
            (Kind::Trash, _) => {
                self.expects(0, paths.len() as u64);
                for p in paths {
                    self.go_on()?;
                    match trash::put(&self.mounts, p) {
                        Ok(kept) => {
                            self.made(&kept);
                            self.item();
                        }
                        Err(e) => self.trouble(p, &e)?,
                    }
                }
                self.soon(paths);
                Ok(())
            }
            (Kind::Restore, _) => {
                self.expects(0, paths.len() as u64);
                for p in paths {
                    self.go_on()?;
                    match self.restore(p) {
                        Ok(back) => {
                            self.made(&back);
                            self.item();
                        }
                        Err(e) => self.trouble(p, &e)?,
                    }
                }
                self.soon(paths);
                Ok(())
            }
            (Kind::Delete, _) => {
                let (_, items) = self.count(paths)?;
                self.expects(0, items);
                for p in paths {
                    self.delete(p)?;
                }
                self.soon(paths);
                Ok(())
            }
            _ => Err(End::Failed("没有写放到哪里".into())),
        }
    }

    /// When it is said to be done, the drive can be pulled out. If something new has not come about, all of it
    /// goes away.
    fn settle(&self, made: &Path) -> Step {
        self.show(true, |v| v.state = State::Saving);
        let is_dir = made.is_dir();
        mounts::flush(made.parent().unwrap_or(made)).and_then(|()| part::all_arrived(made)).map_err(|e| {
            let _ = if is_dir { fs::remove_dir_all(made) } else { fs::remove_file(made) };
            End::from(e)
        })
    }

    fn soon(&self, paths: &[PathBuf]) {
        paths.iter().take(1).for_each(|p| mounts::flush_soon(p));
    }

    /// From here on it is somewhere, but not yet sure to stay there.
    fn arrived(&mut self, to: &Path, file: Option<File>, old: Option<Old>) -> Step {
        self.arrived.push(Arrived { to: to.to_owned(), file, old });
        if self.arrived.len() < LOOSE_FILES && self.loose < LOOSE { Ok(()) } else { self.land(false) }
    }

    /// Makes sure that everything which has arrived is on the drive, and only then takes away what it was
    /// before. Whoever pulls out the drive in between still has the old one.
    fn land(&mut self, last: bool) -> Step {
        self.loose = 0;
        let all = std::mem::take(&mut self.arrived);
        let Some(first) = all.first() else { return Ok(()) };
        if last {
            self.show(true, |v| v.state = State::Saving);
        }
        let told = |r: io::Result<()>| r.err().map(|e| e.raw_os_error().unwrap_or(libc::EIO));
        let folder = |p: &Path| p.parent().unwrap_or(p).to_owned();
        // All at once is quicker than one after the other. The system of the car does not say when it has not
        // worked, though, so everything is asked about by itself as well.
        let drive = told(mounts::flush(&folder(&first.to)));
        let mut folders = BTreeMap::new();
        let mut end = Ok(());
        for a in all {
            let place = *folders.entry(folder(&a.to)).or_insert_with_key(|d| told(File::open(d).and_then(|f| part::saved(&f))));
            let lost = a.file.as_ref().and_then(|f| told(part::saved(f))).or(place).or(drive);
            let r = match (lost, a.old) {
                (None, None) => Ok(()),
                (None, Some(old)) => self.leave(&old),
                (Some(n), _) => {
                    let _ = fs::remove_file(&a.to);
                    let gone = to_text(&a.to);
                    self.show(false, |v| v.made.retain(|m| *m != gone));
                    // One of them says it for all.
                    if end.is_ok() { self.trouble(&a.to, &io::Error::from_raw_os_error(n)) } else { Ok(()) }
                }
            };
            if end.is_ok() {
                end = r;
            }
        }
        end
    }

    /// Takes away what is somewhere else now, if it is still what has been copied. The dashcam goes on writing
    /// while its files are being moved.
    fn leave(&self, old: &Old) -> Step {
        let (Some(dir), Some(name)) = (old.at.parent(), old.at.file_name().and_then(|n| CString::new(n.as_bytes()).ok())) else { return Ok(()) };
        // By way of the open folder and not of its name, so that nobody can put another one in its place.
        let dir = match File::open(dir) {
            Ok(d) => d,
            Err(e) => return self.trouble(&old.at, &e),
        };
        let is_dir = old.was.is_dir();
        if !is_dir {
            // SAFETY: an open folder, a valid string, and a structure that the call fills in.
            let now = unsafe {
                let mut s: libc::stat = std::mem::zeroed();
                (libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut s, libc::AT_SYMLINK_NOFOLLOW) == 0).then_some(s)
            };
            // Somebody else has done it already.
            let Some(now) = now else { return Ok(()) };
            let m = old.file.as_ref().and_then(|f| f.metadata().ok());
            let m = m.as_ref().unwrap_or(&old.was);
            #[allow(clippy::unnecessary_cast)] // Their types differ from system to system.
            let same = (now.st_dev as u64, now.st_ino as u64) == (m.dev(), m.ino());
            if !same || (m.len(), m.mtime(), m.mtime_nsec()) != (old.was.len(), old.was.mtime(), old.was.mtime_nsec()) || old.file.as_ref().is_some_and(is_written) {
                self.note(&old.at, "还有程序在写它，所以原来的也留着");
                return Ok(());
            }
        }
        // SAFETY: an open folder and a valid string.
        if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), if is_dir { libc::AT_REMOVEDIR } else { 0 }) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if !is_dir || !matches!(e.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) {
            return self.trouble(&old.at, &e);
        }
        // Mostly it has been said already why something is still in it.
        if lock(&self.job.view).0.trouble_count == 0 {
            self.note(&old.at, "搬的时候里面又多了东西，留在了原来的地方");
        }
        Ok(())
    }

    fn count(&self, paths: &[PathBuf]) -> Step<(u64, u64)> {
        let (mut bytes, mut items, mut todo) = (0, 0, paths.to_vec());
        while let Some(p) = todo.pop() {
            self.go_on()?;
            let Ok(m) = fs::symlink_metadata(&p) else { continue };
            items += 1;
            if m.is_dir() {
                todo.extend(fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
            } else if m.is_file() {
                bytes += m.len();
            }
        }
        Ok((bytes, items))
    }

    // ------------------------------------------------------------ copying and moving

    fn bring(&mut self, kind: Kind, paths: &[PathBuf], to: &Path, clash: Clash) -> Step {
        let done = self.bring_all(kind == Kind::Move, paths, to, clash);
        // Also when it has been stopped: what is there already is to be whole, and not in both places.
        let landed = self.land(true);
        mounts::flush_soon(&to.join("x"));
        done.and(landed)
    }

    fn bring_all(&mut self, moving: bool, paths: &[PathBuf], to: &Path, clash: Clash) -> Step {
        // On the same drive a new name is all it takes.
        let near = |p: &PathBuf| moving && mounts::of(&self.mounts, p) == mounts::of(&self.mounts, to);
        let far: Vec<PathBuf> = paths.iter().filter(|p| !near(p)).cloned().collect();
        let (bytes, items) = self.count(&far)?;
        let spare = self.spare.min(bytes);
        if let Some(s) = mounts::space(to).filter(|s| s.free < bytes.saturating_add(spare)) {
            let left = if s.free < bytes { format!("只剩 {}", size(s.free)) } else { format!("还剩 {}，但要给车机留出 {}", size(s.free), size(spare)) };
            return Err(End::Failed(format!("空间不够：要 {}，{left}", size(bytes))));
        }
        self.expects(bytes, items + (paths.len() - far.len()) as u64);
        // The same folder can go by two names.
        let which = |p: &Path| fs::metadata(p).map(|m| (m.dev(), m.ino())).ok();
        let there = which(to);
        for p in paths {
            self.go_on()?;
            let Some(name) = p.file_name() else { continue };
            let is_dir = fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
            let own = to.join(name);
            let at_home = p.parent().is_some_and(|d| d == to || there.is_some() && which(d) == there);
            if moving && at_home {
                self.item();
                continue;
            }
            let target = match clash {
                Clash::Skip if names::is_taken(&own) => continue,
                // Onto itself nothing would be left of it.
                Clash::Replace if !at_home => {
                    guard_target_in(self.app, &self.mounts, &own).map_err(|f| End::Failed(f.message))?;
                    own
                }
                _ => {
                    let free = names::free(to, name, is_dir);
                    guard_target_in(self.app, &self.mounts, &free).map_err(|f| End::Failed(f.message))?;
                    free
                }
            };
            let fine = lock(&self.job.view).0.trouble_count;
            if moving { self.shift(p, &target)? } else { self.copy(p, &target, false)? }
            if lock(&self.job.view).0.trouble_count == fine || names::is_taken(&target) {
                self.made(&target);
            }
        }
        Ok(())
    }

    /// Whatever it is, to a place that is free or whose content may be replaced.
    fn copy(&mut self, from: &Path, to: &Path, moving: bool) -> Step {
        self.go_on()?;
        self.looks_at(from);
        let m = match fs::symlink_metadata(from) {
            Ok(m) => m,
            Err(e) => return self.trouble(from, &e),
        };
        let done = if m.is_dir() {
            return self.copy_folder(from, to, m, moving);
        } else if m.is_file() {
            self.copy_file(from, to)?.map(|(old, was, new)| (Some(new), Old { at: from.into(), file: Some(old), was }))
        } else if m.is_symlink() {
            // What is there goes away only when the new one is, and not every drive can have links.
            let aside = to.with_file_name(format!("{}{}", part::PREFIX, crate::random()));
            fs::read_link(from).and_then(|l| symlink(l, &aside)).and_then(|()| {
                let _ = lchown(&aside, Some(m.uid()), Some(m.gid()));
                fs::rename(&aside, to).inspect_err(|_| drop(fs::remove_file(&aside)))?;
                Ok((None, Old { at: from.into(), file: None, was: m }))
            })
        } else {
            Err(io::Error::other("不是普通文件，没有复制"))
        };
        match done {
            Ok((new, old)) => {
                self.item();
                self.arrived(to, new, moving.then_some(old))
            }
            Err(e) => self.trouble(from, &e),
        }
    }

    fn copy_folder(&mut self, from: &Path, to: &Path, m: Metadata, moving: bool) -> Step {
        let new = match fs::create_dir(to) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => match fs::symlink_metadata(to) {
                Ok(t) if t.is_dir() => false,
                _ => {
                    self.note(from, "那里有一个同名的文件，不是文件夹");
                    return Ok(());
                }
            },
            Err(e) => return self.trouble(from, &e),
        };
        self.item();
        match fs::read_dir(from) {
            Ok(all) => {
                for e in all.flatten() {
                    self.copy(&e.path(), &to.join(e.file_name()), moving)?;
                }
            }
            Err(e) => self.trouble(from, &e)?,
        }
        if new {
            look_like(to, &m);
        }
        if moving { self.arrived(to, None, Some(Old { at: from.into(), file: None, was: m })) } else { Ok(()) }
    }

    /// Both files are still open afterwards, and between them is what the first was when it began. The outer
    /// error ends the whole job.
    fn copy_file(&mut self, from: &Path, to: &Path) -> Step<io::Result<(File, Metadata, File)>> {
        if fs::symlink_metadata(to).is_ok_and(|t| t.is_dir()) {
            return Ok(Err(io::Error::other("那里有一个同名的文件夹")));
        }
        let dir = to.parent().unwrap_or(to);
        // Something else may be there by now.
        let open = || {
            let f = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(from)?;
            Ok((f.metadata()?, f, part::create(dir)?))
        };
        let (m, mut f, (mut t, new)) = match open() {
            Ok(x) => x,
            Err(e) => return Ok(Err(e)),
        };
        let mut written = 0;
        let mut pace = part::Pace::new();
        loop {
            self.go_on()?;
            let n = match crate::read(&mut f, &mut self.buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => return Ok(Err(e)),
            };
            self.room(dir, n as u64)?;
            if let Err(e) = t.write_all(&self.buf[..n]) {
                return Ok(Err(e));
            }
            written += n as u64;
            self.loose += n as u64;
            self.bytes(n as u64);
            if pace.wrote(n) {
                // A slow drive takes its time, and the page should know how far it is until then.
                self.show(true, |_| {});
                if let Err(e) = pace.push(&t) {
                    return Ok(Err(e));
                }
            }
        }
        look_like(&new, &m);
        // The one that is there goes away with this step.
        let done = if names::is_taken(to) { part::saved(&t) } else { Ok(()) }.and_then(|()| new.becomes(to));
        if done.is_err() {
            self.show(false, |v| v.bytes -= written);
        }
        Ok(done.map(|()| (f, m, t)))
    }

    fn shift(&mut self, from: &Path, to: &Path) -> Step {
        self.go_on()?;
        self.looks_at(from);
        let was = match fs::symlink_metadata(from) {
            Ok(m) => m,
            Err(e) => return self.trouble(from, &e),
        };
        match fs::symlink_metadata(to).map(|m| m.is_dir()) {
            // Two folders become one.
            Ok(true) if was.is_dir() => {
                for e in fs::read_dir(from).into_iter().flatten().flatten() {
                    self.shift(&e.path(), &to.join(e.file_name()))?;
                }
                self.item();
                return self.arrived(to, None, Some(Old { at: from.into(), file: None, was }));
            }
            Ok(there) if there != was.is_dir() => {
                self.note(from, if there { "那里有一个同名的文件夹" } else { "那里有一个同名的文件，不是文件夹" });
                return Ok(());
            }
            _ => {}
        }
        match fs::rename(from, to) {
            Ok(()) => {
                self.item();
                Ok(())
            }
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => self.copy(from, to, true),
            Err(e) => self.trouble(from, &e),
        }
    }

    fn restore(&self, kept: &Path) -> io::Result<PathBuf> {
        let (it, from) = trash::inside(kept).ok_or_else(|| io::Error::other("回收站里的记录坏了"))?;
        let (dir, name) = (from.parent().unwrap_or(&from), from.file_name().unwrap_or(OsStr::new("恢复的文件")));
        fs::create_dir_all(dir)?;
        let back = names::free(dir, name, it.is_dir());
        guard_target(&back).map_err(|f| io::Error::new(io::ErrorKind::PermissionDenied, f.message))?;
        // Seen from here it can be on another drive only when that has been mounted elsewhere since.
        fs::rename(&it, &back)?;
        fs::remove_dir_all(kept)?;
        Ok(back)
    }

    /// Copies where `evuios.files` finds them, because it opens nothing outside its own folder.
    fn out(&mut self, paths: &[PathBuf]) -> Step {
        let (bytes, items) = self.count(paths)?;
        self.expects(bytes, items);
        let root = self.app.data.join("files/cache/out");
        let _ = fs::remove_dir_all(&root);
        for (i, p) in paths.iter().enumerate() {
            let dir = root.join(i.to_string());
            fs::create_dir_all(&dir)?;
            // What a link leads to, not the link.
            let real = fs::canonicalize(p)?;
            if real.is_dir() {
                let made = archive::pack(self, std::slice::from_ref(p), &dir, &zip_name(std::slice::from_ref(p)))?;
                self.made(&made);
                continue;
            }
            let to = dir.join(p.file_name().unwrap_or_default());
            let m = fs::metadata(&real)?;
            if fs::hard_link(&real, &to).is_ok() {
                self.bytes(m.len());
                self.item();
            } else {
                match self.copy_file(&real, &to)? {
                    Ok(_) => self.item(),
                    Err(e) => return Err(End::Failed(format!("{}：{}", to_text(p.file_name().unwrap_or_default()), say(&e)))),
                }
            }
            self.made(&to);
        }
        Ok(())
    }

    // ------------------------------------------------------------ deleting

    /// By way of the open folder and not of its name, so that nobody can put something else in its place
    /// meanwhile.
    fn delete(&mut self, p: &Path) -> Step {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name().and_then(|n| CString::new(n.as_bytes()).ok())) else { return Ok(()) };
        match File::open(dir) {
            Ok(d) => self.delete_in(&d.into(), &name, p, None),
            Err(e) => self.trouble(p, &e),
        }
    }

    fn delete_in(&mut self, dir: &OwnedFd, name: &CStr, p: &Path, dev: Option<u64>) -> Step {
        self.go_on()?;
        self.looks_at(p);
        // SAFETY: an open folder and a valid string.
        let gone = |how| if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), how) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
        let e = match gone(0) {
            Ok(()) => {
                self.item();
                return Ok(());
            }
            Err(e) => e,
        };
        // Linux says the first of a folder, others the second.
        if !matches!(e.raw_os_error(), Some(libc::EISDIR | libc::EPERM)) {
            return self.trouble(p, &e);
        }
        // SAFETY: as above, and what comes back is ours.
        let own = unsafe {
            let fd = libc::openat(dir.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
            if fd < 0 { return self.trouble(p, &e) } else { File::from_raw_fd(fd) }
        };
        let here = match own.metadata() {
            Ok(m) => m.dev(),
            Err(e) => return self.trouble(p, &e),
        };
        if dev.is_some_and(|d| d != here) {
            self.note(p, "里面挂着别的磁盘，没有删");
            return Ok(());
        }
        let own: OwnedFd = own.into();
        match names_in(&own) {
            Ok(all) => {
                for n in all {
                    self.delete_in(&own, &n, &p.join(OsStr::from_bytes(n.to_bytes())), Some(here))?;
                }
            }
            Err(e) => return self.trouble(p, &e),
        }
        match gone(libc::AT_REMOVEDIR) {
            Ok(()) => {
                self.item();
                Ok(())
            }
            // Why has been said already.
            Err(e) if e.raw_os_error() == Some(libc::ENOTEMPTY) => Ok(()),
            Err(e) => self.trouble(p, &e),
        }
    }
}

fn names_in(dir: &OwnedFd) -> io::Result<Vec<CString>> {
    let mut all = Vec::new();
    // SAFETY: the copy of the descriptor belongs to the stream from here on, and an entry is used before the
    // next one is read.
    unsafe {
        let fd = libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0);
        let d = if fd < 0 { std::ptr::null_mut() } else { libc::fdopendir(fd) };
        if d.is_null() {
            return Err(io::Error::last_os_error());
        }
        while let Some(e) = libc::readdir(d).as_ref() {
            let n = CStr::from_ptr(e.d_name.as_ptr());
            if n != c"." && n != c".." {
                all.push(n.to_owned());
            }
        }
        libc::closedir(d);
    }
    Ok(all)
}

/// Whether some program has it open to write in it. The dashcam has a whole minute in one file.
#[cfg(target_os = "linux")]
fn is_written(f: &File) -> bool {
    // SAFETY: plain calls on an open file. The system only agrees to the first when nobody writes, and we hold
    // back the signal that it would send if somebody began to do so before the second.
    unsafe {
        if libc::fcntl(f.as_raw_fd(), libc::F_SETLEASE, libc::F_RDLCK) < 0 {
            return io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN);
        }
        libc::fcntl(f.as_raw_fd(), libc::F_SETLEASE, libc::F_UNLCK);
    }
    false
}

#[cfg(not(target_os = "linux"))]
fn is_written(_: &File) -> bool {
    false
}

/// Whose it is, what may be done with it and how old it is. Not every drive knows all of that.
fn look_like(p: &Path, m: &Metadata) {
    let _ = lchown(p, Some(m.uid()), Some(m.gid()));
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(m.mode() & 0o7777));
    let times = fs::FileTimes::new().set_modified(m.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH));
    if let Ok(f) = File::open(p) {
        let _ = f.set_times(times);
    }
}

fn zip_name(paths: &[PathBuf]) -> std::ffi::OsString {
    let first = paths.first().and_then(|p| if paths.len() == 1 { p.file_name() } else { p.parent()?.file_name() });
    let mut all = first.unwrap_or(OsStr::new("文件")).to_owned();
    all.push(".zip");
    all
}

pub fn size(n: u64) -> String {
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < 4 {
        v /= 1024.0;
        unit += 1;
    }
    let digits = usize::from(unit > 0 && v < 100.0);
    format!("{v:.digits$} {}", ["B", "KB", "MB", "GB", "TB"][unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guards_critical_car_and_os_trees() {
        for bad in [
            "/",
            "/usr",
            "/etc",
            "/var",
            "/run",
            "/home",
            "/mnt",
            "/usr/tesla",
            "/usr/tesla/UI/QtCar",
            "/usr/tesla/deep/sub/config.json",
            "/boot/grub/grub.cfg",
            "/proc/1/cmdline",
            "/sys/class/net/eth0",
            "/dev/null",
            "/bin/sh",
            "/sbin/init",
            "/lib/x86_64-linux-gnu/libc.so.6",
            "/lib64/ld-linux-x86-64.so.2",
            "/usr/bin/env",
            "/usr/sbin/sshd",
            "/usr/lib/systemd/systemd",
            "/usr/libexec/openssh/sftp-server",
            "/etc/systemd/system/multi-user.target",
            "/etc/init/rc.conf",
            "/etc/passwd",
            "/etc/shadow",
            "/etc/sudoers",
        ] {
            let err = guard_target(Path::new(bad)).unwrap_err();
            assert_eq!((err.status, err.code), (403, "guarded"), "{bad}");
            let entry_err = guard_entry(Path::new(bad)).unwrap_err();
            assert_eq!((entry_err.status, entry_err.code), (403, "guarded"), "{bad}");
        }

        let tmp = std::env::temp_dir().join(format!("evui-guard-ok-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let ok_file = tmp.join("notes.txt");
        fs::write(&ok_file, "ok").unwrap();
        assert!(guard_entry(&ok_file).is_ok());
        assert!(guard_target(&ok_file).is_ok());
        assert!(guard_entry(Path::new("/home/tesla/Downloads/demo.txt")).is_ok());
        assert!(guard_target(Path::new("/home/tesla/Downloads/demo.txt")).is_ok());
        assert!(guard_entry(Path::new("/mnt/usb/TeslaCam/clip.mp4")).is_ok());
        assert!(guard_target(Path::new("/mnt/usb/TeslaCam/clip.mp4")).is_ok());

        let link_passwd = tmp.join("link_passwd");
        symlink("/etc/passwd", &link_passwd).unwrap();
        assert!(guard_entry(&link_passwd).is_ok());
        let err = guard_target(&link_passwd).unwrap_err();
        assert_eq!((err.status, err.code), (403, "guarded"));

        let link_tesla = tmp.join("link_tesla");
        symlink("/usr/tesla", &link_tesla).unwrap();
        assert!(guard_entry(&link_tesla).is_ok());
        let err = guard_target(&link_tesla).unwrap_err();
        assert_eq!((err.status, err.code), (403, "guarded"));

        assert_eq!(guard_entry(Path::new("/usr/tesla/foo")).unwrap_err().code, "guarded");
        assert_eq!(guard_target(Path::new("/usr/tesla/foo")).unwrap_err().code, "guarded");

        let _ = fs::remove_dir_all(&tmp);
    }
}
