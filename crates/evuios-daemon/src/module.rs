//! What an app changes in the car itself, as modules do for a rooted phone.
//!
//! Its files come over those of the car, see [`cover`]. `prepare` runs before that and can make or change
//! them for this very car, `start` runs after it, for whoever has to look again, and `stop` once
//! everything is as it was. Each of them runs once and to its end: what has to go on running is the
//! [`native`] program of the app, which starts after all this.
//!
//! One thing is done at a time, in the order in which it was asked for. What lies on top of something
//! that has to go is taken off first, and put on again after that.
//!
//! A module may also know what the car's software is made of, see [`car_table`]. That comes and goes
//! with its files, so `start` can make the car's screen begin anew with it.
//!
//! When EvuiOS ends, nothing of it stays. But if it only starts again, or if an update has changed no
//! more than the pages of the app, everything is left as it is: `start` and `stop` may well make the
//! car's screen begin anew.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::{Cap, Grant, Manifest, Module};
use evuios_api::{ApiError, ErrorCode};
use evuios_apps::installed::STAMP;
use evuios_scanner::Package;
use evuios_store::{files_below, load_json, save_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch};

use crate::bus::To;
use crate::core::Core;
use crate::cover::{self, Change, Plan};
use crate::native_host::{self, Order};
use crate::{car_table, consent, native, notices, updates, wants};

/// For what it does before and after. The owner can end that at any time.
const TIME: Duration = Duration::from_secs(600);
/// For what puts things back: somebody is waiting for the app, or for EvuiOS, to be gone.
const UNDO_TIME: Duration = Duration::from_secs(60);
const STOP_TIME: Duration = Duration::from_secs(2);
/// After something has been put on or taken off, the car's screen may begin anew.
const RESTLESS: Duration = Duration::from_secs(20);
/// Files that are named to the owner before they agree.
const NAMED: usize = 20;
/// In the folder of the module, once everything is where it belongs.
const MARK: &str = "on.json";

const ASK_FIRST: &str = "要先得到你的同意，才能修改车机系统";
const REFUSED: &str = "你没有允许它修改车机系统";

#[derive(Clone, Debug)]
enum State {
    /// Something is being done about it, or will be soon.
    Busy,
    On(Arc<[Change]>),
    Off(Option<String>),
}

struct Entry {
    /// Whether it is meant to be on. Whoever is at it stops when that changes.
    wish: watch::Sender<bool>,
    state: watch::Sender<State>,
}

enum Job {
    On(String),
    Off(String, oneshot::Sender<()>),
}

pub struct Modules {
    entries: Mutex<BTreeMap<String, Entry>>,
    jobs: mpsc::UnboundedSender<Job>,
    /// For [`run`].
    to_do: Mutex<Option<mpsc::UnboundedReceiver<Job>>>,
    calm_from: Mutex<Option<Instant>>,
}

impl Default for Modules {
    fn default() -> Self {
        let (jobs, to_do) = mpsc::unbounded_channel();
        Self { entries: Mutex::default(), jobs, to_do: Mutex::new(Some(to_do)), calm_from: Mutex::default() }
    }
}

impl Modules {
    fn wish(&self, app_id: &str, on: bool) {
        let mut g = self.entries.lock().unwrap();
        let e = g.entry(app_id.into()).or_insert_with(|| Entry { wish: watch::Sender::new(on), state: watch::Sender::new(State::Off(None)) });
        e.wish.send_replace(on);
    }

    fn wishes(&self, app_id: &str) -> Option<watch::Receiver<bool>> {
        self.entries.lock().unwrap().get(app_id).map(|e| e.wish.subscribe())
    }

    fn say(&self, app_id: &str, state: State) {
        if let Some(e) = self.entries.lock().unwrap().get(app_id) {
            e.state.send_replace(state);
        }
    }

    fn is_wished(&self, app_id: &str) -> bool {
        self.entries.lock().unwrap().get(app_id).is_some_and(|e| *e.wish.borrow())
    }

    fn state(&self, app_id: &str) -> State {
        self.entries.lock().unwrap().get(app_id).map_or(State::Off(None), |e| e.state.borrow().clone())
    }

    pub fn is_on(&self, app_id: &str) -> bool {
        matches!(self.state(app_id), State::On(_))
    }

    /// Now, or as soon as its turn comes.
    pub fn is_on_or_soon(&self, app_id: &str) -> bool {
        !matches!(self.state(app_id), State::Off(_))
    }

    /// Whether it has not become clear since EvuiOS has started what becomes of it.
    pub fn is_undecided(&self, app_id: &str) -> bool {
        self.entries.lock().unwrap().get(app_id).is_none_or(|e| matches!(*e.state.borrow(), State::Busy))
    }

    /// `at_work`: how long whatever does it may take.
    fn disturb(&self, at_work: Duration) {
        *self.calm_from.lock().unwrap() = Some(Instant::now() + at_work + RESTLESS);
    }

    /// Whether the car's screen may begin anew because of what we have just done.
    pub fn is_restless(&self) -> bool {
        self.calm_from.lock().unwrap().is_some_and(|t| Instant::now() < t)
    }
}

/// What is on, for whoever comes after us.
#[derive(Debug, Serialize, Deserialize)]
struct Mark {
    /// Of the app, as it is installed.
    version: String,
    /// See [`print_of`].
    print: String,
    /// Grows with each of them: what came later lies on top.
    turn: u64,
    changes: Vec<Change>,
    /// What the kernel says about where they are.
    places: BTreeSet<PathBuf>,
    /// `start` has ended well.
    done: bool,
    /// Car firmware version when this module was mounted (OTA change suspends `guards_ui` / firmware-pinned modules).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    firmware: Option<String>,
    /// ELF Build-ID of `/usr/tesla/UI/bin/QtCar` when mounted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gui_build_id: Option<String>,
}

/// Its files, and what is made of them.
pub fn folder(core: &Core, app_id: &str) -> PathBuf {
    core.cfg.run_root.join("modules").join(app_id)
}

fn mark(core: &Core, app_id: &str) -> Option<Mark> {
    load_json(&folder(core, app_id).join(MARK)).value()
}

/// Greater for those that have come later. `None`: its files are not there.
pub fn turn(core: &Core, app_id: &str) -> Option<u64> {
    mark(core, app_id).map(|m| m.turn)
}

/// Everything that is there, or has been and was not cleared away.
fn all(core: &Core) -> Vec<String> {
    let there = fs::read_dir(core.cfg.run_root.join("modules")).into_iter().flatten().flatten();
    there.filter_map(|e| e.file_name().into_string().ok()).collect()
}

/// All of it, since `prepare` may change anything. What it comes over says who may do what with it.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for name in files_below(from)? {
        let target = to.join(&name);
        fs::create_dir_all(target.parent().unwrap_or(to))?;
        fs::copy(from.join(&name), &target)?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// All in the package that may make a difference here: not its pages, and nothing that only describes it.
fn print_of(dir: &Path, x: &Module) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut add = |size: u64, mut what: &mut dyn io::Read| {
        h.update(size.to_le_bytes());
        io::copy(&mut what, &mut h)
    };
    let x = serde_json::to_vec(x)?;
    add(x.len() as u64, &mut x.as_slice())?;
    for p in files_below(dir)?.iter().filter(|p| *p != "evpkg.json" && *p != STAMP && !p.starts_with("http/")) {
        let mut file = fs::File::open(dir.join(p))?;
        add(p.len() as u64, &mut p.as_bytes())?;
        add(file.metadata()?.len(), &mut file)?;
    }
    Ok(hex::encode(h.finalize()))
}

// ---------------------------------------------------------------- what others ask

/// For the app and the owner.
pub fn view(core: &Core, app_id: &str) -> Value {
    let state = core.modules.state(app_id);
    let (on, busy) = (matches!(state, State::On(_)), matches!(state, State::Busy));
    let refused = !on && !busy && core.grant(app_id, Cap::Root) == Grant::Deny;
    let waiting = !on && !busy && !refused && core.wants.has(app_id, &Cap::Root.into()) && core.may_run_behind(app_id);
    let reason = match &state {
        // Not all of it may have come off.
        State::Off(None) if core.is_kept_off(app_id) => Some(native::KEPT_OFF),
        _ if waiting => Some(ASK_FIRST),
        _ if refused => Some(REFUSED),
        State::Off(why) => why.as_deref(),
        _ => None,
    };
    let files: &[Change] = if let State::On(c) = &state { c } else { &[] };
    let brings_table = core.apps.manifest(app_id).is_some_and(|m| m.module.is_some_and(|x| x.car_table.is_some()));
    json!({"on": on, "busy": busy, "waiting": waiting, "reason": reason, "files": files, "car_table": brings_table.then(|| core.car_table.is_from(app_id))})
}

/// What the owner reads before they agree: which files it brings, and what it runs to put them there.
pub fn announced(core: &Core, m: &Manifest) -> Option<String> {
    let x = m.module.as_ref()?;
    let from = x.files.as_ref().and_then(|f| Some(core.apps.dir(&m.app_id)?.join(f)));
    let files = from.and_then(|f| files_below(&f).ok()).unwrap_or_default();
    let mut lines: Vec<String> = files.iter().take(NAMED).map(|f| format!("/{f}")).collect();
    if files.len() > NAMED {
        lines.push(format!("……一共 {} 个文件", files.len()));
    }
    lines.extend(x.car_table.as_ref().map(|p| format!("车辆对照表 {p}")));
    lines.extend(x.programs().map(|p| format!("运行 {p}")));
    Some(lines.join("\n"))
}

/// Whether an update makes no difference to what is on, so that all of it can stay.
pub fn stays(core: &Core, new: &Package) -> bool {
    let (Some(x), Some(on)) = (&new.manifest.module, mark(core, &new.manifest.app_id)) else { return false };
    on.done && print_of(&new.dir(), x).is_ok_and(|p| p == on.print)
}

/// Once it is clear whether what the app puts into the car is there.
pub async fn settled(core: &Core, app_id: &str) {
    let state = core.modules.entries.lock().unwrap().get(app_id).map(|e| e.state.subscribe());
    if let Some(mut s) = state {
        let _ = s.wait_for(|s| !matches!(s, State::Busy)).await;
    }
}

// ---------------------------------------------------------------- putting on and taking off

/// Makes the car as the app and the owner want it now.
pub fn start(core: &Arc<Core>, app_id: &str) {
    let Some(m) = core.apps.manifest(app_id).filter(|m| m.module.is_some()) else { return };
    let (may, grant) = (core.may_run_behind(app_id), core.grant(app_id, Cap::Root));
    // What the owner has agreed to only once goes on until it ends, and that is not when we start again.
    if grant == Grant::EveryTime && mark(core, app_id).is_some_and(|m| m.done) {
        core.consent.still(app_id);
    }
    if may && consent::may_be_root(core, app_id) {
        core.modules.wish(app_id, true);
        core.modules.say(app_id, State::Busy);
        let _ = core.modules.jobs.send(Job::On(app_id.into()));
        return;
    }
    if may && grant != Grant::Deny {
        wants::note(core, &m, Cap::Root);
    }
    leave(core, app_id);
}

/// Takes it off as soon as its turn comes, and says when that has been. `None`: there is nothing to do.
pub fn leave(core: &Core, app_id: &str) -> Option<oneshot::Receiver<()>> {
    if core.modules.wishes(app_id).is_none() && !folder(core, app_id).exists() {
        return None;
    }
    core.modules.wish(app_id, false);
    let (done, gone) = oneshot::channel();
    core.modules.jobs.send(Job::Off(app_id.into(), done)).ok()?;
    Some(gone)
}

/// Returns when the car is as it was before.
pub async fn stop(core: &Core, app_id: &str) {
    if let Some(gone) = leave(core, app_id) {
        let _ = gone.await;
    }
}

/// `module.control`. Returns when it is clear what has become of it.
pub async fn control(core: &Arc<Core>, m: &Manifest, action: &str, session: Option<&str>) -> Result<(), ApiError> {
    let id = m.app_id.as_str();
    match action {
        "stop" => stop(core, id).await,
        "start" if core.modules.is_on(id) => {}
        "start" | "restart" if core.is_kept_off(id) => return Err(ApiError::new(ErrorCode::PermissionDenied, native::KEPT_OFF)),
        "start" | "restart" if !consent::may_be_root(core, id) => {
            let was_on = core.modules.is_on(id);
            consent::or_ask(core, m, session).await?;
            if action == "restart" && was_on {
                again(core, id).await;
            }
        }
        "start" => start(core, id),
        "restart" => again(core, id).await,
        _ => return Err(ApiError::invalid("action 应为 start、stop 或 restart")),
    }
    settled(core, id).await;
    Ok(())
}

async fn again(core: &Arc<Core>, app_id: &str) {
    let once = core.consent.is_once(app_id);
    stop(core, app_id).await;
    if once {
        core.consent.still(app_id);
    }
    start(core, app_id);
}

/// Once the app is gone.
pub fn forget_app(core: &Core, app_id: &str) {
    core.modules.entries.lock().unwrap().remove(app_id);
}

/// Without waiting for anybody. For when there is no more time.
pub fn take_off_all(core: &Core) {
    let mut there: Vec<(u64, String)> = all(core).into_iter().map(|id| (mark(core, &id).map_or(u64::MAX, |m| m.turn), id)).collect();
    there.sort();
    for (_, id) in there.iter().rev() {
        if let Err(e) = cover::take_off(&folder(core, id)) {
            tracing::error!(app = id, %e, "still over the car's files");
        }
    }
}

/// Extract GNU ELF Build-ID hex from `QtCar` by parsing only its 64-byte ELF header and `PT_NOTE` segments
/// (< 8 KB read instead of loading a 150+ MB binary into RAM).
pub fn read_qtcar_build_id(system_root: &Path) -> Option<String> {
    for rel in ["usr/tesla/UI/bin/QtCar", "usr/bin/QtCar"] {
        let p = system_root.join(rel);
        if let Some(hex_id) = read_elf_gnu_build_id(&p) {
            return Some(hex_id);
        }
    }
    None
}

fn read_elf_gnu_build_id(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let mut ehdr = [0u8; 64];
    f.read_exact(&mut ehdr).ok()?;
    // ELF64 little-endian magic: 0x7f 'E' 'L' 'F', class=2 (64-bit), data=1 (LE)
    if &ehdr[0..4] != b"\x7fELF" || ehdr[4] != 2 || ehdr[5] != 1 {
        return None;
    }
    let e_phoff = u64::from_le_bytes(ehdr[32..40].try_into().ok()?);
    let e_phentsize = u16::from_le_bytes(ehdr[54..56].try_into().ok()?) as usize;
    let e_phnum = u16::from_le_bytes(ehdr[56..58].try_into().ok()?) as usize;
    if !(56..=128).contains(&e_phentsize) || e_phnum == 0 || e_phnum > 128 {
        return None;
    }
    f.seek(SeekFrom::Start(e_phoff)).ok()?;
    let mut ph_table = vec![0u8; e_phentsize * e_phnum];
    f.read_exact(&mut ph_table).ok()?;
    for i in 0..e_phnum {
        let ph = &ph_table[i * e_phentsize..(i + 1) * e_phentsize];
        let p_type = u32::from_le_bytes(ph[0..4].try_into().ok()?);
        if p_type != 4 {
            continue; // PT_NOTE == 4
        }
        let p_offset = u64::from_le_bytes(ph[8..16].try_into().ok()?);
        let p_filesz = u64::from_le_bytes(ph[32..40].try_into().ok()?) as usize;
        if !(16..=64 * 1024).contains(&p_filesz) {
            continue;
        }
        f.seek(SeekFrom::Start(p_offset)).ok()?;
        let mut note = vec![0u8; p_filesz];
        if f.read_exact(&mut note).is_err() {
            continue;
        }
        let mut at = 0usize;
        while at + 12 <= note.len() {
            let namesz = u32::from_le_bytes([note[at], note[at + 1], note[at + 2], note[at + 3]]) as usize;
            let descsz = u32::from_le_bytes([note[at + 4], note[at + 5], note[at + 6], note[at + 7]]) as usize;
            let ntype = u32::from_le_bytes([note[at + 8], note[at + 9], note[at + 10], note[at + 11]]);
            at += 12;
            let name_pad = (namesz + 3) & !3;
            let desc_pad = (descsz + 3) & !3;
            if at.saturating_add(name_pad).saturating_add(descsz) > note.len() {
                break;
            }
            if ntype == 3 && namesz == 4 && &note[at..at + 4] == b"GNU\0" && (16..=64).contains(&descsz) {
                let desc_start = at + name_pad;
                return Some(hex::encode(&note[desc_start..desc_start + descsz]));
            }
            at = at.saturating_add(name_pad).saturating_add(desc_pad);
        }
    }
    None
}

/// Check whether `desired` target paths overlap any active system module (other than `caller_app`).
pub fn find_overlapping_module(core: &Core, caller_app: &str, desired: &BTreeSet<PathBuf>) -> Option<String> {
    for id in all(core) {
        if id == caller_app {
            continue;
        }
        let active = places(core, &id).unwrap_or_default();
        if !active.is_empty() && cover::touch(desired, &active) {
            return Some(id);
        }
    }
    None
}

/// Called by the 90-second `QtCar` UI crash watchdog when repeated UI restarts occur.
pub async fn trip_ui_modules(core: &Arc<Core>, reason: &str) {
    let ids: Vec<String> = core
        .apps
        .snapshot()
        .apps
        .keys()
        .filter(|id| {
            core.apps
                .manifest(id)
                .and_then(|m| m.module)
                .is_some_and(|x| x.guards_ui)
                && core.modules.is_on_or_soon(id)
        })
        .cloned()
        .collect();
    for id in ids {
        let _ = core.settings.change(|s| {
            s.background_off.insert(id.clone());
        });
        stop(core, &id).await;
        core.modules.say(&id, State::Off(Some(reason.to_owned())));
        core.logs.add(&id, "system", "error", reason);
    }
}

/// Does what is asked for, one after the other.
pub async fn run(core: Arc<Core>) {
    let Some(mut jobs) = core.modules.to_do.lock().unwrap().take() else { return };
    let sys_for_init = core.cfg.system_root.clone();
    let (now_fw, now_gui) = (
        updates::firmware(&core),
        tokio::task::spawn_blocking(move || read_qtcar_build_id(&sys_for_init)).await.ok().flatten(),
    );
    // Left behind by the one before us: half done, not wanted any more, or invalidated by a car OTA update.
    for id in all(&core) {
        let mf = core.apps.manifest(&id);
        let wanted = core.may_run_behind(&id) && mf.as_ref().is_some_and(|m| m.module.is_some());
        let saved = mark(&core, &id);
        let ota_changed = saved.as_ref().is_some_and(|mk| {
            let guards_ota = mf
                .as_ref()
                .and_then(|m| m.module.as_ref())
                .is_some_and(|x| x.guards_ui || !x.firmware.is_empty());
            guards_ota
                && ((mk.firmware.is_some() && now_fw.is_some() && mk.firmware != now_fw)
                    || (mk.gui_build_id.is_some() && now_gui.is_some() && mk.gui_build_id != now_gui))
        });
        if ota_changed {
            let _ = core.settings.change(|s| {
                s.background_off.insert(id.clone());
            });
            put_away(&core, &id).await;
            let msg = "检测到车机固件或界面构建已升级，已自动暂停该系统模块，核验兼容后再重新开启";
            core.modules.say(&id, State::Off(Some(msg.into())));
            notices::show(&core, &id, "module-ota", msg, "warning");
        } else if !wanted || saved.is_none() {
            put_away(&core, &id).await;
        }
    }
    while let Some(job) = jobs.recv().await {
        match job {
            Job::On(id) => bring_up(&core, &id).await,
            Job::Off(id, done) => {
                put_away(&core, &id).await;
                let _ = done.send(());
            }
        }
        core.bus.send(To::System, "state.changed", json!({}));
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|_| "内部错误".into())
}

async fn bring_up(core: &Arc<Core>, app_id: &str) {
    let Some(mut wish) = core.modules.wishes(app_id) else { return };
    let Some(m) = core.apps.manifest(app_id) else { return };
    // Not wanted any more: that has its own turn.
    let Some(x) = m.module.as_ref().filter(|_| *wish.borrow()) else { return };
    let end = put_on(core, &m, x, &mut wish).await;
    car_table::settled(core, app_id);
    let state = match end {
        Ok(Some(changes)) => {
            core.notices.clear(core, app_id, "module");
            State::On(changes.into())
        }
        Ok(None) => State::Off(None),
        Err(why) => {
            core.logs.add(app_id, "system", "warn", &why);
            // Whoever tries it on their own computer knows.
            if !core.cfg.dev {
                notices::show(core, app_id, "module", &format!("它对车机系统的修改没有生效：{why}"), "warning");
            }
            State::Off(Some(why))
        }
    };
    core.modules.say(app_id, state);
}

/// `None`: there has been no reason to go on.
async fn put_on(core: &Arc<Core>, m: &Manifest, x: &Module, wish: &mut watch::Receiver<bool>) -> Result<Option<Vec<Change>>, String> {
    let app_id = m.app_id.as_str();
    if core.cfg.dev {
        return Err("这里不是车机，没有改动系统".into());
    }
    let (c, id, module) = (core.clone(), app_id.to_owned(), x.clone());
    if let Some(on) = blocking(move || still_on(&c, &id, &module)).await? {
        return Ok(Some(on));
    }
    bring_down(core, app_id).await?;
    if !consent::may_be_root(core, app_id) {
        wants::note(core, m, Cap::Root);
        return Ok(None);
    }
    let version = updates::firmware(core);
    if !x.firmware.is_empty() && !version.as_ref().is_some_and(|v| x.fits(v)) {
        let here = version.map_or("读不到这台车的版本".into(), |v| format!("这台车是 {v}"));
        return Err(format!("它只适用于车机系统 {}，{here}", x.firmware.join("、")));
    }
    if let Some(t) = car_table::brought_by(core, m) {
        let t = t.map_err(|e| format!("它带的车辆对照表不能用：{e}"))?;
        match version {
            Some(v) if t.knows(&v) => {}
            Some(v) => return Err(format!("它带的车辆对照表里没有这台车的系统 {v}")),
            None => return Err("读不到这台车的系统版本，它带的车辆对照表不能用".into()),
        }
    }
    let tried = try_on(core, m, x, wish).await;
    let why = match tried {
        Ok(changes) => {
            say_what(core, app_id, x, &changes);
            return Ok(Some(changes));
        }
        Err(why) => why,
    };
    let wanted = *wish.borrow();
    match bring_down(core, app_id).await {
        Err(more) => Err(format!("{why}。{more}")),
        Ok(()) if wanted => Err(why),
        Ok(()) => Ok(None),
    }
}

/// What the one before us has put there, if that is the same as we would.
fn still_on(core: &Core, app_id: &str, x: &Module) -> Option<Vec<Change>> {
    let mut on = mark(core, app_id).filter(|m| m.done)?;
    if (x.guards_ui || !x.firmware.is_empty()) && {
        let cur_fw = updates::firmware(core);
        let cur_gui = on.gui_build_id.as_ref().and_then(|_| read_qtcar_build_id(&core.cfg.system_root));
        (on.firmware.is_some() && cur_fw.is_some() && on.firmware != cur_fw)
            || (on.gui_build_id.is_some() && cur_gui.is_some() && on.gui_build_id != cur_gui)
    } {
        return None;
    }
    // Somebody may have taken it off by hand, or some of it.
    if places(core, app_id).ok()? != on.places {
        return None;
    }
    let app = core.apps.get(app_id)?;
    if on.version != app.current.dir {
        if print_of(&core.apps.dir(app_id)?, x).ok()? != on.print {
            return None;
        }
        on.version = app.current.dir;
        save_json(&folder(core, app_id).join(MARK), &on).ok()?;
    }
    Some(on.changes)
}

fn places(core: &Core, app_id: &str) -> io::Result<BTreeSet<PathBuf>> {
    cover::places(&folder(core, app_id))
}

async fn try_on(core: &Arc<Core>, m: &Manifest, x: &Module, wish: &mut watch::Receiver<bool>) -> Result<Vec<Change>, String> {
    let dir = folder(core, &m.app_id);
    let app = core.apps.get(&m.app_id).ok_or("应用不存在")?;
    let (package, module, files) = (core.apps.dir(&m.app_id).ok_or("应用不存在")?, x.clone(), dir.join("files"));
    let to = files.clone();
    let ready = blocking(move || {
        match &module.files {
            Some(f) => copy(&package.join(f), &to)?,
            None => fs::create_dir_all(&to)?,
        }
        print_of(&package, &module)
    });
    let print = ready.await?.map_err(|e| format!("文件没有准备好：{e}"))?;
    if let Some(p) = &x.prepare {
        run_one(core, m, p, Some(&mut *wish)).await?;
    }
    let (c, id, work, module_check) = (core.clone(), m.app_id.clone(), dir.join("work"), x.clone());
    let done = blocking(move || {
        let plan = Plan::new(&files, &c.cfg.system_root, &[&c.cfg.store_root, &c.cfg.run_root])?;
        // 1. Precheck expected original OEM file SHA-256 digests (`expect_sha256`) via streaming I/O.
        if !module_check.expect_sha256.is_empty() {
            let canon_sys = fs::canonicalize(&c.cfg.system_root)
                .map_err(|e| format!("无法解析系统根目录：{e}"))?;
            for (target, want_hex) in &module_check.expect_sha256 {
                let rel = target.strip_prefix('/').unwrap_or(target);
                let orig_path = c.cfg.system_root.join(rel);
                let canon_orig = fs::canonicalize(&orig_path)
                    .map_err(|e| format!("无法读取原车文件 /{rel} 进行摘要核验：{e}"))?;
                if !canon_orig.starts_with(&canon_sys) {
                    return Err(format!("原车文件 /{rel} 指向系统根目录之外，拒绝启用"));
                }
                let mut file = fs::File::open(&canon_orig)
                    .map_err(|e| format!("无法打开原车文件 /{rel} 进行摘要核验：{e}"))?;
                let mut hasher = Sha256::new();
                std::io::copy(&mut file, &mut hasher)
                    .map_err(|e| format!("读取原车文件 /{rel} 失败：{e}"))?;
                let got = hex::encode(hasher.finalize());
                if !got.eq_ignore_ascii_case(want_hex) {
                    return Err(format!(
                        "原车文件 /{rel} 的摘要与模块预期不匹配（固件小版本可能已变化或已被其他补丁覆盖），已拒绝启用"
                    ));
                }
            }
        }
        // 2. Enforce strict target-path mutex for `exclusive` modules or `/usr/tesla/UI/` visual assets.
        let touches_ui = plan.changes.iter().any(|ch| ch.path.starts_with("/usr/tesla/UI/"));
        let desired_set: BTreeSet<PathBuf> = plan
            .changes
            .iter()
            .map(|ch| c.cfg.system_root.join(ch.path.trim_start_matches('/')))
            .collect();
        if !desired_set.is_empty() {
            let skin_places = crate::car_skin::covered_places(&c);
            if (module_check.exclusive || touches_ui) && cover::touch(&desired_set, &skin_places) {
                return Err("目标界面资源正被“原车无损换肤”占用，请先在外观设置中恢复对应原厂字体/换肤".into());
            }
            for other_id in all(&c) {
                if other_id == id {
                    continue;
                }
                let other_places = places(&c, &other_id).unwrap_or_default();
                let other_exclusive = c
                    .apps
                    .manifest(&other_id)
                    .and_then(|om| om.module)
                    .is_some_and(|ox| ox.exclusive || ox.guards_ui);
                if !other_places.is_empty()
                    && (module_check.exclusive || touches_ui || other_exclusive)
                    && cover::touch(&desired_set, &other_places)
                {
                    return Err(format!(
                        "目标文件已被“{}”占用，为防止多版本界面资源混用，不能同时启用",
                        c.app_name(&other_id)
                    ));
                }
            }
        }
        plan.put_on(&work)?;
        Ok::<_, String>((plan.changes, places(&c, &id).map_err(|e| e.to_string())?))
    });
    let (changes, places) = done.await??;
    let turn = all(core).iter().filter_map(|id| Some(mark(core, id)?.turn)).max().unwrap_or(0) + 1;
    let mut on = Mark {
        version: app.current.dir,
        print,
        turn,
        changes,
        places,
        done: x.start.is_none(),
        firmware: updates::firmware(core),
        gui_build_id: read_qtcar_build_id(&core.cfg.system_root),
    };
    let write = |on: &Mark| save_json(&dir.join(MARK), on).map_err(|e| format!("没有记下来：{e}"));
    write(&on)?;
    if x.guards_ui || on.changes.iter().any(|c| c.path.starts_with("/usr/tesla/UI/")) {
        core.car_skin.arm_watchdog(&m.app_id);
    }
    car_table::settled(core, &m.app_id);
    if let Some(p) = &x.start {
        run_one(core, m, p, Some(wish)).await?;
        on.done = true;
        write(&on)?;
    }
    Ok(on.changes)
}

fn say_what(core: &Core, app_id: &str, x: &Module, changes: &[Change]) {
    let each: Vec<&str> = x.car_table.iter().map(|_| "车辆对照表").chain(changes.iter().map(|c| c.path.as_str())).collect();
    let more = if each.len() > 3 { format!(" 等 {} 处", each.len()) } else { String::new() };
    let what = if each.is_empty() { "运行了它的启用程序".to_owned() } else { format!("{}{more}", each[..each.len().min(3)].join("、")) };
    core.logs.add(app_id, "system", "info", &format!("对车机系统的修改已经生效：{what}"));
    core.audit(app_id, Some(Cap::Root), "system", &format!("修改了车机系统：{what}"));
    let at = |id: &str| places(core, id).unwrap_or_default();
    let mine = at(app_id);
    for id in all(core).iter().filter(|id| *id != app_id) {
        if cover::touch(&mine, &at(id)) {
            core.logs.add(app_id, "system", "warn", &format!("和“{}”改的地方有重叠，都改了同一个文件时，后启用的生效", core.app_name(id)));
        }
    }
}

/// One of its programs, until it has ended well. With `wish` only as long as the module is wanted.
async fn run_one(core: &Arc<Core>, m: &Manifest, name: &str, wish: Option<&mut watch::Receiver<bool>>) -> Result<(), String> {
    let time = if wish.is_some() { TIME } else { UNDO_TIME };
    // Whatever happens to the screen while it is still at it after a minute counts like at any other time.
    core.modules.disturb(time.min(Duration::from_secs(60)));
    let (c, id, program) = (core.clone(), m.app_id.clone(), name.to_owned());
    let spawned = blocking(move || {
        let _rt = tokio::runtime::Handle::current().enter();
        let f = native::folders(&c, &id)?;
        let mut p = native_host::command(&c.cfg.plugin_host, &Order { stop_s: STOP_TIME.as_secs(), ..Order::default() });
        p.args(native::command_line(&f.program.join(&program))?).current_dir(&f.program);
        native::environment(&c, &mut p, &f);
        native::see_the_screen(&mut p);
        p.env("EVUIOS_MODULE_FILES", folder(&c, &id).join("files")).env("EVUIOS_FIRMWARE", updates::firmware(&c).unwrap_or_default());
        p.spawn()
    });
    let child = spawned.await?.map_err(|e: io::Error| format!("{name} 无法启动：{e}"))?;
    let enough = async {
        let unwanted = async {
            match wish {
                Some(w) => drop(w.wait_for(|w| !*w).await),
                None => std::future::pending().await,
            }
        };
        let _ = tokio::time::timeout(time, unwanted).await;
    };
    let end = native::see_through(core, &m.app_id, "module", child, STOP_TIME, enough).await;
    core.modules.disturb(Duration::ZERO);
    end.outcome(time).map_err(|why| format!("{name} 没有做完，{why}"))
}

/// Those that have come later and lie on top of it, or on top of each other. The topmost comes first.
fn above(core: &Core, app_id: &str) -> Vec<String> {
    let at = |id: &str| places(core, id).unwrap_or_default();
    let Some(mine) = mark(core, app_id) else { return Vec::new() };
    let turns = all(core).into_iter().filter_map(|id| Some((mark(core, &id)?.turn, id)));
    let mut later: Vec<(u64, String)> = turns.filter(|(t, _)| *t > mine.turn).collect();
    later.sort();
    let (mut below, mut out) = (at(app_id), Vec::new());
    for (_, id) in later {
        let here = at(&id);
        if cover::touch(&below, &here) {
            below.extend(here);
            out.insert(0, id);
        }
    }
    out
}

/// It has been switched off, or nobody wants it any more.
async fn put_away(core: &Arc<Core>, app_id: &str) {
    let left = bring_down(core, app_id).await.err();
    car_table::settled(core, app_id);
    if let Some(why) = &left {
        core.logs.add(app_id, "system", "warn", why);
        core.audit(app_id, Some(Cap::Root), "system", &format!("对车机系统的修改没有完全取下：{why}"));
    }
    // Wanted again meanwhile: that has its own turn, and nobody should take it for settled until then.
    if core.modules.is_wished(app_id) {
        return;
    }
    core.modules.say(app_id, State::Off(left));
    // One word of the owner covers its program as well, which may still be at it.
    if !core.native.is_running(app_id) {
        core.consent.over(app_id);
    }
}

/// Takes it off, and before that whatever lies on top of it. That gets its turn again afterwards.
async fn bring_down(core: &Arc<Core>, app_id: &str) -> Result<(), String> {
    let on_top = above(core, app_id);
    for id in on_top.iter().filter(|id| core.modules.is_wished(id)) {
        core.modules.say(id, State::Busy);
    }
    for id in &on_top {
        if let Err(why) = take_down(core, id).await {
            core.logs.add(id, "system", "warn", &why);
        }
    }
    let end = take_down(core, app_id).await;
    for id in on_top.into_iter().rev().filter(|id| core.modules.is_wished(id)) {
        let _ = core.modules.jobs.send(Job::On(id));
    }
    end
}

/// Until the car is as it was. `Err` says what is not.
async fn take_down(core: &Arc<Core>, app_id: &str) -> Result<(), String> {
    let dir = folder(core, app_id);
    if !dir.exists() {
        return Ok(());
    }
    let was_on = mark(core, app_id).is_some();
    let mut pre_err = None;
    if let Some(m) = core.apps.manifest(app_id).filter(|_| was_on)
        && let Some(pre) = m.module.as_ref().and_then(|x| x.pre_stop.as_ref())
    {
        // Let renderers release open asset handles before unmounting `cover` bind mounts.
        pre_err = run_one(core, &m, pre, None).await.err();
    }
    core.modules.disturb(Duration::ZERO);
    let d = dir.clone();
    blocking(move || cover::take_off(&d)).await?.map_err(|e| e.to_string())?;
    car_table::gone(core, app_id);
    let mut end = match pre_err {
        Some(e) => Err(e),
        None => Ok(()),
    };
    if let Some(m) = core.apps.manifest(app_id).filter(|_| was_on)
        && let Some(p) = m.module.as_ref().and_then(|x| x.stop.as_ref())
        && let Err(e) = run_one(core, &m, p, None).await
    {
        end = Err(e);
    }
    blocking(move || cover::clear(&dir)).await?.map_err(|e| format!("它的文件没有清除：{e}"))?;
    if was_on {
        core.logs.add(app_id, "system", "info", "对车机系统的修改已经取下");
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_of_the_pages_alone_makes_no_difference() {
        let x = Module { files: Some("m/files".into()), ..Module::default() };
        let dir = std::env::temp_dir().join(format!("evuios-print-{}", std::process::id()));
        let print = |x: &Module, change: Option<(&str, &str)>| {
            for (path, content) in [("evpkg.json", "1"), ("http/a.js", "1"), ("m/files/usr/a", "1"), ("m/start", "1")].into_iter().chain(change) {
                fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
                fs::write(dir.join(path), content).unwrap();
            }
            let print = print_of(&dir, x).unwrap();
            fs::remove_dir_all(&dir).unwrap();
            print
        };
        let before = print(&x, None);
        for same in ["evpkg.json", "http/a.js", "http/new.html", STAMP] {
            assert_eq!(print(&x, Some((same, "2"))), before, "{same}");
        }
        for other in ["m/files/usr/a", "m/files/usr/b", "m/start", "bin/helper"] {
            assert_ne!(print(&x, Some((other, "2"))), before, "{other}");
        }
        assert_ne!(print(&Module { firmware: vec!["2026.26".into()], ..x }, None), before);
    }

    #[test]
    fn read_qtcar_build_id_extracts_gnu_build_id_without_full_file_load() {
        let root = std::env::temp_dir().join(format!("evuios-elf-bid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let qtcar = root.join("usr/tesla/UI/bin/QtCar");
        fs::create_dir_all(qtcar.parent().unwrap()).unwrap();

        // Build a minimal 64-bit LE ELF with 1 PT_NOTE program header at offset 64 and note payload at offset 120.
        let mut elf = vec![0u8; 180];
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2; // ELFCLASS64
        elf[5] = 1; // ELFDATA2LSB
        elf[6] = 1; // EV_CURRENT
        elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff = 64
        elf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize = 56
        elf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum = 1

        // Program Header 0: PT_NOTE (4), offset = 120, filesz = 36
        elf[64..68].copy_from_slice(&4u32.to_le_bytes());
        elf[72..80].copy_from_slice(&120u64.to_le_bytes());
        elf[96..104].copy_from_slice(&36u64.to_le_bytes());

        // Note at offset 120: namesz=4 ("GNU\0"), descsz=20, type=NT_GNU_BUILD_ID (3)
        elf[120..124].copy_from_slice(&4u32.to_le_bytes());
        elf[124..128].copy_from_slice(&20u32.to_le_bytes());
        elf[128..132].copy_from_slice(&3u32.to_le_bytes());
        elf[132..136].copy_from_slice(b"GNU\0");
        let digest: [u8; 20] = [
            0xde, 0xad, 0xbe, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80,
        ];
        elf[136..156].copy_from_slice(&digest);

        fs::write(&qtcar, &elf).unwrap();
        assert_eq!(
            read_qtcar_build_id(&root).as_deref(),
            Some("deadbeef0123456789abcdef1020304050607080")
        );
        let _ = fs::remove_dir_all(&root);
    }
}
