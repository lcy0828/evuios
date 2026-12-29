//! Programs that run next to the page of their app.
//!
//! An ordinary one is a user of its own in a system of its own, see [`cage`](crate::cage): it has its
//! files and the programs that come with the car. Whatever else it needs goes through its
//! [`program_door`], with the same permissions as from the page. One whose manifest says `native.root`
//! has the daemon's rights, so nothing here pretends to contain it. It does not start before the owner
//! has agreed, see [`consent`].
//!
//! Contract: `service` runs in the foreground, cleans up on SIGTERM within ten seconds, and exits with
//! 0 (stopped), 3 (this car is not supported; do not try again) or anything else (try again later).
//! It may describe itself in `$EVUIOS_RUNTIME_DIR/status.json`. What it has started ends with it, see
//! [`native_host`]. `cleanup` runs once before the app is removed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::net::Ipv4Addr;
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::provide::quoted;
use evpkg_spec::{Cap, Grant, Manifest};
use evuios_api::{ApiError, ErrorCode};
use evuios_store::{Folder, files_below, remove_tree};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::bus::To;
use crate::cage::{self, Cage, Room};
use crate::core::Core;
use crate::native_host::{self, Order};
use crate::program_door::{self, ProgramDoor};
use crate::session::random_hex;
use crate::{consent, module, wants};

const STOP_TIME: Duration = Duration::from_secs(10);
const STEADY_AFTER: Duration = Duration::from_secs(60);
const GIVE_UP: (usize, Duration) = (6, Duration::from_secs(600));
const MAX_STATUS: u64 = 1024 * 1024;
/// More than the log keeps of a line.
const MAX_LINE: usize = 16 * 1024;
const NOT_SUPPORTED: i32 = 3;
/// For whoever has to put things back before the app goes.
const CLEANUP_TIME: Duration = Duration::from_secs(120);
const CLEANUP_STOP_TIME: Duration = Duration::from_secs(2);
/// Of what a program has said last.
const LAST_WORDS: usize = 200;
/// One for each app. No system gives these to people or to its own services.
const USERS: Range<u32> = 100_000..165_536;
const PROGRAMS: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

const ASK_FIRST: &str = "要先得到你的同意，才能以最高权限运行";
const REFUSED: &str = "你没有允许它以最高权限运行";
pub const KEPT_OFF: &str = "后台运行关着，要先在设置里打开";

/// Where a program can be talked to.
pub struct Place {
    /// `None`: it shares the network of the car.
    room: Option<Room>,
    /// Shows a program that it is EvuiOS who asks. In the network of the car anybody could.
    pub key: String,
}

impl Place {
    pub async fn connect(&self, port: u16) -> io::Result<TcpStream> {
        match &self.room {
            None => TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await,
            Some(r) => r.connect(port).await,
        }
    }
}

struct Entry {
    stop: watch::Sender<bool>,
    done: watch::Receiver<bool>,
    pid: Option<i32>,
    reason: Option<String>,
    /// While it runs.
    place: Option<Arc<Place>>,
}

#[derive(Default)]
pub struct NativeApps {
    entries: Mutex<BTreeMap<String, Entry>>,
    /// Companion `channel` PIDs (`app_id -> pid`) so maintenance/safe-mode/erase can stop them cleanly.
    channels: Mutex<BTreeMap<String, i32>>,
    /// Copies are made and users are given out one at a time.
    preparing: Mutex<()>,
}

/// The program itself, which cannot be run from where it is installed, and its files for one run.
pub fn folder(core: &Core, app_id: &str) -> PathBuf {
    core.cfg.run_root.join("native").join(app_id)
}

pub fn runtime_dir(core: &Core, app_id: &str) -> PathBuf {
    folder(core, app_id).join("run")
}

/// What the program says about itself. It may have put anything there, or be changing it right now.
fn status(core: &Core, app_id: &str) -> Option<Value> {
    let path = runtime_dir(core, app_id).join("status.json");
    let f = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    let mut text = Vec::new();
    let small = f.metadata().is_ok_and(|m| m.is_file() && m.len() <= MAX_STATUS);
    if !small || f.take(MAX_STATUS).read_to_end(&mut text).is_err() {
        return None;
    }
    serde_json::from_slice(&text).ok()
}

impl NativeApps {
    pub fn view(&self, core: &Core, app_id: &str) -> Value {
        let (running, reason) = {
            let g = self.entries.lock().unwrap();
            let e = g.get(app_id);
            (e.is_some_and(|e| e.pid.is_some()), e.and_then(|e| e.reason.clone()))
        };
        let refused = !running && core.apps.manifest(app_id).is_some_and(|m| is_refused(core, &m));
        let waiting = !running && !refused && core.wants.has(app_id, &Cap::Root.into()) && wanted(core, app_id);
        let reason = match () {
            () if !running && unavailable(core, app_id).is_some() => unavailable(core, app_id).map(String::from),
            () if !running && core.is_kept_off(app_id) => Some(KEPT_OFF.into()),
            () if waiting => Some(ASK_FIRST.into()),
            () if refused => Some(REFUSED.into()),
            () => reason,
        };
        json!({"running": running, "waiting": waiting, "reason": reason, "status": status(core, app_id)})
    }

    /// Whoever looks after each running program.
    pub fn processes(&self) -> Vec<(String, i32)> {
        self.entries.lock().unwrap().iter().filter_map(|(id, e)| Some((id.clone(), e.pid?))).collect()
    }

    pub fn is_running(&self, app_id: &str) -> bool {
        self.entries.lock().unwrap().get(app_id).is_some_and(|e| e.pid.is_some())
    }

    /// `None` when it does not run.
    pub fn place(&self, app_id: &str) -> Option<Arc<Place>> {
        self.entries.lock().unwrap().get(app_id)?.place.clone()
    }

    /// Its files are being made ready, and nothing has gone wrong so far.
    pub fn is_starting(&self, app_id: &str) -> bool {
        self.entries.lock().unwrap().get(app_id).is_some_and(|e| e.pid.is_none() && e.reason.is_none() && !*e.done.borrow())
    }

    /// Those that have files in memory where nobody else sees them.
    pub fn is_caged(&self, app_id: &str) -> bool {
        self.place(app_id).is_some_and(|p| p.room.is_some())
    }

    /// Why it does not run, if somebody else knows better.
    pub fn explain(&self, app_id: &str, why: &str) {
        self.note(app_id, None, Some(why.into()), None);
    }

    fn note(&self, app_id: &str, pid: Option<i32>, reason: Option<String>, place: Option<Arc<Place>>) {
        if let Some(e) = self.entries.lock().unwrap().get_mut(app_id) {
            (e.pid, e.reason, e.place) = (pid, reason, place);
        }
    }

    /// Terminates detached companion `channel` processes on maintenance mode, safe mode, or factory erase.
    pub fn stop_channels(&self) {
        let pids: Vec<i32> = std::mem::take(&mut *self.channels.lock().unwrap()).into_values().collect();
        for pid in pids {
            if pid > 1 {
                // SAFETY: sending SIGTERM to our own spawned companion process group.
                unsafe {
                    let _ = libc::kill(-pid, libc::SIGTERM);
                    let _ = libc::kill(pid, libc::SIGTERM);
                }
            }
        }
    }
}

// ---------------------------------------------------------------- whether it may run

pub fn wants_root(m: &Manifest) -> bool {
    m.native.as_ref().is_some_and(|n| n.root)
}

/// As long as the owner does not change their mind, there is no starting it.
pub fn is_refused(core: &Core, m: &Manifest) -> bool {
    wants_root(m) && core.grant(&m.app_id, Cap::Root) == Grant::Deny
}

fn unavailable(core: &Core, id: &str) -> Option<&'static str> {
    let root = &core.cfg.system_root;
    if core.cfg.dev || !root.join("usr/tesla/UI").is_dir() {
        return None;
    }
    match id {
        "evui.connect" if !root.join("dev/dri/renderD128").exists() => Some("未检测到投屏所需的图形设备"),
        "evui.hotspot" if !root.join("sys/class/net/wlan0").exists() => Some("未检测到车机无线网卡"),
        _ => None,
    }
}

pub fn wanted(core: &Core, app_id: &str) -> bool {
    unavailable(core, app_id).is_none() && core.may_run_behind(app_id) && core.apps.manifest(app_id).is_some_and(|m| m.native.is_some())
}

// ---------------------------------------------------------------- starting and stopping

pub fn start(core: &Arc<Core>, app_id: &str) {
    let Some(m) = core.apps.manifest(app_id).filter(|_| wanted(core, app_id)) else { return };
    if wants_root(&m) && !consent::may_be_root(core, app_id) {
        if core.grant(app_id, Cap::Root) != Grant::Deny {
            wants::note(core, &m, Cap::Root);
        }
        return;
    }
    let (stop, mut stopped) = watch::channel(false);
    let (done_tx, done) = watch::channel(false);
    {
        let mut g = core.native.entries.lock().unwrap();
        if g.get(app_id).is_some_and(|e| !*e.done.borrow()) {
            return;
        }
        g.insert(app_id.into(), Entry { stop, done, pid: None, reason: None, place: None });
    }
    let core = core.clone();
    tokio::spawn(async move {
        // What the app puts into the car may be what its program needs.
        let ready = tokio::select! {
            () = module::settled(&core, &m.app_id) => true,
            _ = stopped.wait_for(|s| *s) => false,
        };
        let reason = if ready { supervise(&core, &m, &mut stopped).await } else { "已停止".into() };
        tracing::info!(app = m.app_id, reason, "native program ended");
        if !core.modules.is_on_or_soon(&m.app_id) {
            core.consent.over(&m.app_id);
        }
        core.native.note(&m.app_id, None, Some(reason), None);
        core.provided.forget_app(&core, &m.app_id);
        let _ = done_tx.send(true);
        core.bus.send(To::System, "state.changed", json!({}));
    });
}

/// Returns when the program is gone.
pub async fn stop(core: &Core, app_id: &str) {
    let mut done = {
        let g = core.native.entries.lock().unwrap();
        let Some(e) = g.get(app_id) else { return };
        let _ = e.stop.send(true);
        e.done.clone()
    };
    let _ = tokio::time::timeout(native_host::longest(STOP_TIME) + Duration::from_secs(2), done.wait_for(|d| *d)).await;
}

/// `native.control`. The page can be asked on; a plugin or the program itself has none.
pub async fn control(core: &Arc<Core>, m: &Manifest, action: &str, session: Option<&str>) -> Result<(), ApiError> {
    let id = m.app_id.clone();
    if matches!(action, "start" | "restart")
        && let Some(why) = unavailable(core, &id)
    {
        return Err(ApiError::new(ErrorCode::NotSupported, why));
    }
    match action {
        "stop" => stop(core, &id).await,
        "start" | "restart" if core.is_kept_off(&id) => return Err(ApiError::new(ErrorCode::PermissionDenied, KEPT_OFF)),
        "start" | "restart" if wants_root(m) && !consent::may_be_root(core, &id) => return consent::or_ask(core, m, session).await,
        "start" => start(core, &id),
        "restart" => {
            // On its own: if it is the program that asks, whoever answers it is gone before it is back.
            let core = core.clone();
            let again = tokio::spawn(async move {
                let once = core.consent.is_once(&id);
                stop(&core, &id).await;
                if once {
                    core.consent.still(&id);
                }
                start(&core, &id);
            });
            let _ = again.await;
        }
        _ => return Err(ApiError::invalid("action 应为 start、stop 或 restart")),
    }
    Ok(())
}

/// Programs that stand still for a moment. They go on when this is dropped, whatever has happened
/// meanwhile, and what the owner has agreed to still holds.
pub struct Held(Arc<Core>, Vec<(String, bool)>);

impl Drop for Held {
    fn drop(&mut self) {
        let (core, which) = (self.0.clone(), std::mem::take(&mut self.1));
        tokio::spawn(async move {
            for (id, once) in which {
                // It may still be on its way out, and only then there is something to start.
                stop(&core, &id).await;
                if once {
                    core.consent.still(&id);
                }
                start(&core, &id);
            }
        });
    }
}

/// For whoever needs the files of these apps not to change.
pub async fn hold(core: &Arc<Core>, which: Vec<String>) -> Held {
    let held = Held(core.clone(), which.into_iter().map(|id| (id.clone(), core.consent.is_once(&id))).collect());
    let mut all = JoinSet::new();
    for (id, _) in held.1.clone() {
        let core = core.clone();
        all.spawn(async move { stop(&core, &id).await });
    }
    while all.join_next().await.is_some() {}
    held
}

/// Once the app is gone.
pub fn forget_app(core: &Core, app_id: &str) {
    core.native.entries.lock().unwrap().remove(app_id);
    core.consent.over(app_id);
    let _ = remove_tree(&folder(core, app_id));
}

// ---------------------------------------------------------------- its files

pub struct Folders {
    /// Where the package was installed.
    pub package: PathBuf,
    /// Where its programs find what is in it.
    pub program: PathBuf,
    pub data: PathBuf,
}

/// Of the files that cannot be run, so many bytes may be in memory. More than the code of most apps.
const SMALL_FILES: u64 = 64 * 1024 * 1024;

/// `/opt/games/usr` does not allow running programs. `/run` does, but whatever is there takes up memory,
/// and a package may be as large as the drive. So only what can be run is copied. An ordinary program
/// sees the rest where it is, see [`cage`](crate::cage).
///
/// One with the daemon's rights has no view of its own. With `small` it finds everything here: small
/// files come along, as long as there is room for them, and in place of the others there are links.
fn stage(from: &Path, to: &Path, small: Option<u64>) -> io::Result<()> {
    fs::create_dir_all(to)?;
    let mut rest = Vec::new();
    for name in files_below(from)? {
        let (file, target) = (from.join(&name), to.join(&name));
        let m = fs::metadata(&file)?;
        if m.mode() & 0o100 != 0 {
            fs::create_dir_all(target.parent().unwrap_or(to))?;
            fs::copy(file, target)?;
        } else {
            rest.push((m.len(), file, target));
        }
    }
    let Some(mut room) = small else { return Ok(()) };
    rest.sort();
    for (size, file, target) in rest {
        fs::create_dir_all(target.parent().unwrap_or(to))?;
        if size <= room {
            room -= size;
            fs::copy(file, target)?;
        } else {
            symlink(file, target)?;
        }
    }
    Ok(())
}

/// Makes sure that both are there. Takes a moment the first time.
pub fn folders(core: &Core, app_id: &str) -> io::Result<Folders> {
    let _one = core.native.preparing.lock().unwrap_or_else(|e| e.into_inner());
    let gone = || io::Error::new(io::ErrorKind::NotFound, "应用不存在");
    let app = core.apps.get(app_id).ok_or_else(gone)?;
    let package = core.apps.dir(app_id).ok_or_else(gone)?;
    let data = core.apps.data_dir(app_id).ok_or_else(gone)?;
    let base = folder(core, app_id);
    let program = base.join(package.file_name().ok_or_else(gone)?);
    // A complete copy exists only after the final rename, and old versions are not kept in memory.
    if !program.exists() {
        let keep = [runtime_dir(core, app_id), base.join(STAGE)];
        for e in fs::read_dir(&base).into_iter().flatten().flatten().filter(|e| !keep.contains(&e.path())) {
            let _ = fs::remove_dir_all(e.path());
        }
        let partial = base.join(".partial");
        let seen_from_here = core.cfg.dev || app.manifest().declares(Cap::Root);
        stage(&package, &partial, seen_from_here.then_some(SMALL_FILES))?;
        fs::rename(&partial, &program)?;
    }
    fs::create_dir_all(&data)?;
    Ok(Folders { package, program, data })
}

/// Where a cage is put together. Seen from here it stays empty.
const STAGE: &str = ".stage";

fn empty_dir(dir: &Path) -> io::Result<()> {
    remove_tree(dir)?;
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// Who the app is to the system. Its data folder says so, so there is no list that could get lost or
/// be wrong after a backup has come back.
fn user_of(core: &Core, data: &Path) -> io::Result<u32> {
    let _one = core.native.preparing.lock().unwrap_or_else(|e| e.into_inner());
    let owner = |p: &Path| fs::symlink_metadata(p).map(|m| m.uid());
    let now = owner(data)?;
    if USERS.contains(&now) {
        return Ok(now);
    }
    let all = fs::read_dir(data.parent().unwrap_or(data))?;
    let taken: BTreeSet<u32> = all.flatten().filter_map(|e| owner(&e.path()).ok()).collect();
    let new = USERS.clone().find(|u| !taken.contains(u)).ok_or_else(|| io::Error::other("没有空余的用户号"))?;
    std::os::unix::fs::lchown(data, Some(new), Some(new))?;
    Ok(new)
}

// ---------------------------------------------------------------- running it

/// What every program of an app is told, whoever it runs as.
pub fn environment(core: &Core, c: &mut Command, f: &Folders) {
    // A developer has other things installed, and elsewhere.
    let programs = std::env::var("PATH").ok().filter(|_| core.cfg.dev).unwrap_or_else(|| PROGRAMS.into());
    c.env_clear()
        .env("PATH", programs)
        .env("LANG", "C.UTF-8")
        .env("HOME", &f.data)
        .env("EVUIOS_APP_DIR", &f.program)
        .env("EVUIOS_DATA_DIR", &f.data)
        .env("EVUIOS_RUN_ROOT", &core.cfg.run_root);
}

/// Only for those who are root: whoever draws on the screen can also read it and press its buttons.
pub fn see_the_screen(c: &mut Command) {
    c.env("DISPLAY", std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()));
}

/// A script names who is to run it. Where that is somewhere else than its author thought, bash has to do.
pub(crate) fn command_line(program: &Path) -> io::Result<Vec<PathBuf>> {
    let mut start = Vec::new();
    File::open(program)?.take(256).read_to_end(&mut start)?;
    let named = start.strip_prefix(b"#!").map(|l| String::from_utf8_lossy(l.split(|b| *b == b'\n').next().unwrap_or_default()).trim().to_owned());
    let missing = named.is_some_and(|n| !Path::new(n.split_whitespace().next().unwrap_or_default()).exists());
    Ok(if missing { vec!["bash".into(), program.into()] } else { vec![program.into()] })
}

/// Only one of them at a time, also when the daemon itself has just been started again and the one
/// from before is still tidying up. `None` when told to stop meanwhile.
async fn turn(core: &Core, app_id: &str, stop: &mut watch::Receiver<bool>) -> Result<Option<File>, String> {
    // No app is called that, and it is not part of what `folders` clears.
    let dir = core.cfg.run_root.join("native/.turns");
    let file = fs::create_dir_all(&dir).and_then(|()| File::options().create(true).append(true).open(dir.join(app_id)));
    let file = file.map_err(|e| e.to_string())?;
    let until = Instant::now() + native_host::longest(STOP_TIME);
    // SAFETY: a plain C call; the file stays open meanwhile.
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        if Instant::now() >= until {
            return Err("上一次启动的程序还没有结束".into());
        }
        if tokio::time::timeout(Duration::from_millis(100), stop.wait_for(|s| *s)).await.is_ok() {
            return Ok(None);
        }
    }
    Ok(Some(file))
}

/// One of the programs in the package, and how it is run.
struct Job {
    program: String,
    root: bool,
    /// Where it answers the page of the app.
    port: Option<u16>,
    stop_time: Duration,
    /// Beside what every program is told.
    told: Vec<(&'static str, String)>,
}

struct Running {
    child: Child,
    place: Arc<Place>,
    /// Closes when the program has ended, and everything that goes through it.
    _door: ProgramDoor,
}

fn spawn(core: &Arc<Core>, app_id: &str, job: &Job, turn: &File) -> io::Result<Running> {
    let run = runtime_dir(core, app_id);
    native_host::end_strays(&run, STOP_TIME);
    let f = folders(core, app_id)?;
    empty_dir(&run)?;
    let mut order = Order { stop_s: job.stop_time.as_secs(), turn: Some(turn.as_raw_fd()), ..Order::default() };
    // Whoever develops something runs it as themselves.
    let (room, door) = if job.root || core.cfg.dev {
        (None, std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?)
    } else {
        let (room, door) = Room::new(job.port).map_err(|e| io::Error::new(io::ErrorKind::Unsupported, format!("{}。单独的网络：{e}", cage::NO_CAGE)))?;
        let (user, stage) = (user_of(core, &f.data)?, folder(core, app_id).join(STAGE));
        empty_dir(&stage)?;
        // What is in its folder is its own, also what came out of a backup or from the time when it was root.
        for own in [&f.data, &run] {
            Folder::open(own)?.give(user)?;
        }
        order.cage = Some(Cage { user, stage, package: f.package.clone(), program: f.program.clone(), own: vec![f.data.clone(), run.clone()], net: room.fd() });
        (Some(room), door)
    };
    let place = Place { room, key: random_hex::<16>() };
    let door = program_door::open(core, app_id, door, order.cage.is_some())?;
    let mut c = native_host::command(&core.cfg.plugin_host, &order);
    c.args(command_line(&f.program.join(&job.program))?).current_dir(&f.program);
    environment(core, &mut c, &f);
    if order.cage.is_none() {
        see_the_screen(&mut c);
    }
    // A separate, leased service for a signed built-in. Never give the companion the page
    // key or the daemon API credential. Only the supervised page can renew its lease.
    if job.port.is_some() && job.root && core.preinstalled.upgrade_channel(app_id) && core.apps.get(app_id).is_some_and(|a| a.official) {
        let dir = core.cfg.run_root.join(format!("channel-{app_id}"));
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let ts_key_file = dir.join("tsnet.key");
        let mut ts_opts = fs::OpenOptions::new();
        ts_opts.write(true).create(true).truncate(true);
        ts_opts.mode(0o600);
        if let Ok(mut f) = ts_opts.open(&ts_key_file) {
            let _ = io::Write::write_all(&mut f, core.keys.tsnet.as_bytes());
            let _ = fs::set_permissions(&ts_key_file, fs::Permissions::from_mode(0o600));
        }
        let mut channel = Command::new(f.program.join(&job.program));
        environment(core, &mut channel, &f);
        see_the_screen(&mut channel);
        channel.arg("channel").env("EVUIOS_REMOTE_RUN", &dir).current_dir(&dir).stdin(std::process::Stdio::null()).process_group(0);
        // SAFETY: async-signal-safe rlimit restore between fork and exec.
        unsafe {
            channel.pre_exec(|| {
                crate::procs::usual_files();
                Ok(())
            });
        }
        let mut companion = channel.spawn()?;
        let spawned_pid = companion.id().map(|p| p as i32);
        if let Some(pid) = spawned_pid {
            core.native.channels.lock().unwrap().insert(app_id.to_owned(), pid);
        }
        let core_ch = core.clone();
        let id_ch = app_id.to_owned();
        tokio::spawn(async move {
            let _ = companion.wait().await;
            if let Some(pid) = spawned_pid {
                let mut g = core_ch.native.channels.lock().unwrap();
                if g.get(&id_ch).copied() == Some(pid) {
                    g.remove(&id_ch);
                }
            }
        });
        c.env("EVUIOS_REMOTE_RUN", &dir);
    }
    c.env(native_host::RUN_DIR, &run).envs(door.environment()).envs(job.told.iter().map(|(k, v)| (k, v)));
    if let Some(port) = job.port {
        c.env("PORT", port.to_string()).env("EVUIOS_PAGE_KEY", &place.key);
    }
    Ok(Running { child: c.spawn()?, place: Arc::new(place), _door: door })
}

/// Once nothing is left of the one before. `None` when told to stop meanwhile.
async fn launch(core: &Arc<Core>, app_id: &str, job: Job, stop: &mut watch::Receiver<bool>) -> io::Result<Option<Running>> {
    let Some(turn) = turn(core, app_id, stop).await.map_err(io::Error::other)? else { return Ok(None) };
    let (core, id) = (core.clone(), app_id.to_owned());
    // Copying a few megabytes must not hold up anything else.
    let spawned = tokio::task::spawn_blocking(move || {
        let _rt = tokio::runtime::Handle::current().enter();
        spawn(&core, &id, &job, &turn)
    });
    spawned.await.unwrap_or_else(|_| Err(io::Error::other("内部错误"))).map(Some)
}

/// Line by line and whatever the bytes are: when nobody reads any more, the program stands still.
async fn lines(from: impl AsyncRead + Unpin, mut each: impl FnMut(&str)) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    loop {
        let new = match from.fill_buf().await {
            Ok(b) if !b.is_empty() => b,
            _ => break,
        };
        let end = new.iter().position(|b| *b == b'\n');
        let part = &new[..end.unwrap_or(new.len())];
        line.extend_from_slice(&part[..part.len().min(MAX_LINE - line.len())]);
        let used = end.map_or(new.len(), |i| i + 1);
        from.consume(used);
        if end.is_some() {
            each(&String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(&line)));
            line.clear();
        }
    }
    if !line.is_empty() {
        each(&String::from_utf8_lossy(&line));
    }
}

/// Into the log. Answers how the last line begins.
fn collect(core: &Arc<Core>, app_id: &str, source: &'static str, level: &'static str, from: Option<impl AsyncRead + Unpin + Send + 'static>) -> Option<JoinHandle<String>> {
    let from = from?;
    let (core, id) = (core.clone(), app_id.to_owned());
    Some(tokio::spawn(async move {
        let mut last = String::new();
        let each = |l: &str| {
            core.logs.add(&id, source, level, l);
            if !l.trim().is_empty() {
                last.clear();
                last.extend(l.trim().chars().take(LAST_WORDS));
            }
        };
        lines(from, each).await;
        last
    }))
}

pub(crate) struct End {
    /// `None`: it has been told to stop. `Some(None)`: nobody knows how it ended.
    code: Option<Option<i32>>,
    /// The last that it has said, complaints before anything else.
    last: String,
}

impl End {
    /// For what is meant to end by itself, and well, within this time.
    pub(crate) fn outcome(self, time: Duration) -> Result<(), String> {
        let why = match self.code {
            Some(Some(0)) => return Ok(()),
            Some(c) => how(c),
            None => format!("{} 秒内没有结束", time.as_secs()),
        };
        Err(if self.last.is_empty() { why } else { format!("{why}，最后说的是{}", quoted(&self.last)) })
    }
}

/// Until it ends by itself or `enough` does. `source` is what its output is called in the log.
pub(crate) async fn see_through(core: &Arc<Core>, app_id: &str, source: &'static str, mut child: Child, stop_time: Duration, enough: impl Future<Output = ()>) -> End {
    // As long as this is open, the program may run. Closes by itself if we are killed.
    let lifeline = child.stdin.take();
    let said = [collect(core, app_id, source, "warn", child.stderr.take()), collect(core, app_id, source, "info", child.stdout.take())];
    let code = tokio::select! {
        s = child.wait() => Some(s.ok().and_then(|s| s.code())),
        () = enough => None,
    };
    drop(lifeline);
    if code.is_none() && tokio::time::timeout(native_host::longest(stop_time) + Duration::from_secs(1), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    // Its last words come before ours.
    let mut last = String::new();
    for s in said.into_iter().flatten() {
        if let Ok(Ok(l)) = tokio::time::timeout(Duration::from_secs(1), s).await
            && last.is_empty()
        {
            last = l;
        }
    }
    End { code, last }
}

fn how(code: Option<i32>) -> String {
    match code {
        Some(c @ 129..=192) => format!("被信号 {} 结束", c - 128),
        Some(c) => format!("异常退出（{c}）"),
        None => "异常退出".into(),
    }
}

/// Lets an app that is about to go put back what it has changed elsewhere. It has been halted and is
/// still installed. Answers what the owner should know about it, if anything.
pub async fn clean_up(core: &Arc<Core>, app_id: &str, delete_data: bool) -> Option<String> {
    let m = core.apps.manifest(app_id)?;
    let program = m.cleanup.clone()?;
    let root = m.declares(Cap::Root);
    match core.grant(app_id, Cap::Root) {
        // Never allowed, so there is nothing to put back.
        Grant::Ask if root => return None,
        Grant::Deny if root => return Some("你没有允许它使用最高权限，所以它的收尾程序没有运行。如果以前允许过，它在车机里改过的东西可能还在".into()),
        _ => {}
    }
    let told = vec![("EVUIOS_DELETE_DATA", u8::from(delete_data).to_string())];
    let job = Job { program, root, port: None, stop_time: CLEANUP_STOP_TIME, told };
    let (_never, mut stop) = watch::channel(false);
    let why = match launch(core, app_id, job, &mut stop).await {
        Ok(None) => return None,
        Err(e) => format!("无法启动，{e}"),
        Ok(Some(Running { child, place: _place, _door })) => {
            let end = see_through(core, app_id, "native", child, CLEANUP_STOP_TIME, tokio::time::sleep(CLEANUP_TIME)).await;
            end.outcome(CLEANUP_TIME).err()?
        }
    };
    let rest = if root { "。它在车机里改过的东西可能还在" } else { "" };
    Some(format!("它的收尾程序没有做完，{why}{rest}"))
}

/// Runs it until told to stop or until it makes no sense to go on. Returns why it ended.
async fn supervise(core: &Arc<Core>, m: &Manifest, stop: &mut watch::Receiver<bool>) -> String {
    let app_id = m.app_id.as_str();
    let Some(n) = &m.native else { return "已停止".into() };
    let mut failures: Vec<Instant> = Vec::new();
    let mut wait_s = 1u64;
    loop {
        let started = Instant::now();
        let job = Job { program: n.service.clone(), root: n.root, port: n.port, stop_time: STOP_TIME, told: Vec::new() };
        let why = match launch(core, app_id, job, stop).await {
            Ok(None) => return "已停止".into(),
            // Trying again does not change what this car can do.
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return e.to_string(),
            Err(e) => format!("无法启动：{e}"),
            Ok(Some(Running { child, place, _door })) => {
                core.native.note(app_id, child.id().map(|p| p as i32), None, Some(place));
                core.bus.send(To::System, "state.changed", json!({}));
                let told = async { drop(stop.wait_for(|s| *s).await) };
                let End { code, last } = see_through(core, app_id, "native", child, STOP_TIME, told).await;
                match code {
                    None | Some(Some(0)) => return "已停止".into(),
                    Some(Some(cage::NOT_CAGED)) if last.starts_with(cage::NO_CAGE) => return last,
                    Some(Some(NOT_SUPPORTED)) => {
                        let said = status(core, app_id).unwrap_or_default();
                        return said["message"].as_str().filter(|m| !m.trim().is_empty()).map_or_else(|| "这台车不支持".into(), |m| format!("这台车不支持，程序说的是{}", quoted(m)));
                    }
                    Some(c) => how(c),
                }
            }
        };
        core.logs.add(app_id, "system", "warn", &why);
        if started.elapsed() >= STEADY_AFTER {
            wait_s = 1;
        }
        failures.retain(|t| t.elapsed() < GIVE_UP.1);
        failures.push(started);
        if failures.len() >= GIVE_UP.0 {
            return format!("{why}，多次重试失败，已停止");
        }
        wait_s = (wait_s * 2).min(60);
        core.native.note(app_id, None, Some(format!("{why}，{wait_s} 秒后重试")), None);
        if tokio::time::timeout(Duration::from_secs(wait_s), stop.wait_for(|s| *s)).await.is_ok() {
            return "已停止".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_output_is_read_to_its_end() {
        let raw = [b"one\r\n\xff\xfe two\n\n".as_slice(), &vec![b'x'; 100_000], b"\nlast"].concat();
        let mut got = Vec::new();
        lines(&raw[..], |l| got.push(l.to_owned())).await;
        assert_eq!((got.len(), got[0].as_str(), got[2].as_str(), got[4].as_str()), (5, "one", "", "last"));
        assert!(got[1].ends_with(" two"));
        assert_eq!(got[3].len(), MAX_LINE);
    }

    #[test]
    fn what_is_large_and_cannot_be_run_takes_up_no_memory() {
        let base = std::env::temp_dir().join(format!("evuios-stage-{}", std::process::id()));
        let from = base.join("from");
        for (name, len, mode) in [("bin/tool", 100, 0o755), ("bin/map", 90, 0o644), ("lib/deep/a", 6, 0o644), ("b", 5, 0o644), ("c", 4, 0o644)] {
            fs::create_dir_all(from.join(name).parent().unwrap()).unwrap();
            fs::write(from.join(name), vec![b'x'; len]).unwrap();
            fs::set_permissions(from.join(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        let staged = |small: Option<u64>| {
            let to = base.join(format!("to-{small:?}"));
            stage(&from, &to, small).unwrap();
            let all = files_below(&to).unwrap();
            let links: Vec<_> = all.iter().filter(|n| to.join(n).is_symlink()).cloned().collect();
            // Whatever is there reads like what was installed, and what could be run still can.
            for name in &all {
                assert_eq!(fs::read(to.join(name)).unwrap(), fs::read(from.join(name)).unwrap(), "{name}");
            }
            assert!(fs::metadata(to.join("bin/tool")).unwrap().mode() & 0o777 == 0o755);
            (all.join(" "), links.join(" "))
        };
        let all = "b bin/map bin/tool c lib/deep/a";
        assert_eq!(staged(None), ("bin/tool".into(), String::new()));
        assert_eq!(staged(Some(9)), (all.into(), "bin/map lib/deep/a".into()));
        assert_eq!(staged(Some(1000)), (all.into(), String::new()));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_script_is_run_by_whom_it_names_if_that_is_here() {
        let p = std::env::temp_dir().join(format!("evuios-script-{}", std::process::id()));
        let words = |text: &[u8]| {
            fs::write(&p, text).unwrap();
            command_line(&p).unwrap().len()
        };
        assert_eq!(words(b"#!/bin/sh\necho"), 1);
        assert_eq!(words(b"#! /usr/bin/env python3 \nprint()"), 1);
        assert_eq!(words(b"#!/opt/nowhere/bash -e\necho"), 2);
        assert_eq!(words(b"#!"), 2);
        assert_eq!(words(b"\x7fELF\x02"), 1);
        fs::remove_file(p).unwrap();
    }
}
