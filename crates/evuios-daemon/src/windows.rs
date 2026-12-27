//! Websites in a window of their own.
//!
//! Most large sites refuse to be shown inside another page. They open in a separate browser window
//! with a small extension that adds a way back, passes on the steering wheel's keys and covers what the
//! app that opened it does not want seen on the road. The browser's profile has to be under `/run`;
//! logins are copied to the store when a window closes and back before the next one opens, so they
//! survive a restart of the car.

use std::net::IpAddr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use evpkg_spec::DrivingRule;
use evuios_api::{ApiError, ErrorCode};
use evuios_vehicle::Gear;
use serde::Serialize;

use crate::{procs, usage};

#[derive(Clone, Debug, Serialize)]
pub struct OpenWindow {
    pub app_id: String,
    pub url: String,
    pub driving: DrivingRule,
}

/// Opening and tidying up can take seconds, closing must not. So the two never wait for the same lock.
pub struct WebWindowManager {
    ext_dir: PathBuf,
    kept: PathBuf,
    /// One opening or tidying up after the other. Always taken before `now`.
    turn: Mutex<()>,
    /// Never held while waiting for anything.
    now: Mutex<Now>,
    starter: Starter,
}

/// Starts browsers from a thread that lives as long as the daemon, because Linux ends them together with
/// the thread that started them. With the daemon gone, nobody could close a window in front of the
/// reversing camera.
struct Starter(mpsc::Sender<(Command, mpsc::Sender<std::io::Result<Child>>)>);

impl Starter {
    fn new() -> Self {
        let (tx, orders) = mpsc::channel::<(Command, mpsc::Sender<_>)>();
        std::thread::spawn(move || {
            while let Ok((mut c, back)) = orders.recv() {
                let _ = back.send(c.spawn());
            }
        });
        Self(tx)
    }

    fn start(&self, mut c: Command) -> std::io::Result<Child> {
        #[cfg(target_os = "linux")]
        let daemon = std::process::id() as i32;
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            c.pre_exec(move || {
                #[cfg(target_os = "linux")]
                {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    if libc::getppid() != daemon {
                        return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                    }
                }
                procs::usual_files();
                procs::give_way(procs::Rank::Window);
                Ok(())
            });
        }
        let gone = || std::io::Error::other("EvuiOS 正在退出");
        let (back, child) = mpsc::channel();
        self.0.send((c, back)).map_err(|_| gone())?;
        child.recv().map_err(|_| gone())?
    }
}

#[derive(Default)]
struct Now {
    window: Option<(OpenWindow, Child)>,
    /// The last window, while it finishes writing. It may still be on the screen.
    ending: Option<Ending>,
    /// As last told to `enforce`, and since when there has been no word of it.
    gear: Option<Gear>,
    blind_since: Option<Instant>,
}

impl Now {
    /// A window of our own would hide the car's picture when it backs up. Without knowing the gear
    /// nobody could take it away then.
    fn has_room(&self) -> Result<bool, ApiError> {
        match self.gear {
            Some(Gear::Reverse) => Err(ApiError::new(ErrorCode::NotParked, "正在倒车，请稍后再打开")),
            g => Ok(g.is_some()),
        }
    }
}

struct Ending {
    at_once: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// How long a window may stay without word of the gear: long enough for a hiccup, not for a drive.
const BLIND_TIME: Duration = Duration::from_secs(5);
/// How long a browser may take to write its data before it is ended by force.
const TIDY_TIME: Duration = Duration::from_secs(3);

fn signal(child: &Child, sig: i32) {
    let pgid = child.id() as i32;
    if pgid > 1 {
        // SAFETY: the process group was created for this window, and the child has not been waited for.
        unsafe { libc::kill(-pgid, sig) };
    }
}

impl WebWindowManager {
    pub fn new(run_root: &Path, store_root: &Path, daemon_bind_port: u16, ext_token: &str) -> Self {
        let ext_dir = run_root.join("chromium-ext");
        let _ = materialize_car_grade_extension(&ext_dir, daemon_bind_port, ext_token);
        Self { ext_dir, kept: store_root.join("browser"), turn: Mutex::default(), now: Mutex::default(), starter: Starter::new() }
    }

    /// Nothing may stay in front of the reversing camera. Returns without waiting.
    pub fn enforce(&self, gear: Option<Gear>) {
        let mut now = self.now.lock().unwrap();
        now.gear = gear;
        now.blind_since = now.blind_since.or_else(|| Some(Instant::now())).filter(|_| gear.is_none());
        let reversing = gear == Some(Gear::Reverse);
        if reversing && let Some(e) = &now.ending {
            // Not even while it tidies up.
            e.at_once.store(true, Ordering::Relaxed);
        }
        let Some(win) = self.look(&mut now) else { return };
        if reversing || now.blind_since.is_some_and(|t| t.elapsed() > BLIND_TIME) {
            tracing::warn!(app_id = %win.app_id, ?gear, "closing a website's window: it could cover the reversing camera");
            self.end(&mut now, reversing);
        }
    }

    /// Whose it is, and the browser's first process.
    pub fn process(&self) -> Option<(String, i32)> {
        self.now.lock().unwrap().window.as_ref().map(|(w, c)| (w.app_id.clone(), c.id() as i32))
    }

    pub fn active(&self) -> Option<OpenWindow> {
        self.look(&mut self.now.lock().unwrap())
    }

    fn look(&self, now: &mut Now) -> Option<OpenWindow> {
        if let Some((_, child)) = &mut now.window
            && let Ok(Some(_)) = child.try_wait()
        {
            self.end(now, true);
        }
        now.window.as_ref().map(|(w, _)| w.clone())
    }

    /// `false`: the caller has to go to `url` itself, because this device has no browser to open or
    /// because nobody can tell when the car backs up. The caller has checked the address. `known`: where
    /// a name leads that only means something in this network. Can take seconds.
    pub fn open(&self, app_id: &str, url: &str, driving: DrivingRule, [x, y, w, h]: [u32; 4], known: Option<(String, IpAddr)>) -> Result<bool, ApiError> {
        let turn = self.turn.lock().unwrap();
        self.close();
        self.finish_last(&turn);
        let Some(browser_bin) = detect_car_chromium_binary() else { return Ok(false) };
        if !self.now.lock().unwrap().has_room()? {
            return Ok(false);
        }
        // Not on `/opt/games/usr`: it does not follow symbolic links, which the browser needs.
        let profile_dir = self.profile(app_id);
        if !profile_dir.exists() {
            let _ = keep_profile(&self.kept.join(app_id), &profile_dir);
        }
        let _ = std::fs::create_dir_all(&profile_dir);

        let mut cmd = Command::new(browser_bin);
        if unsafe { libc::geteuid() == 0 } {
            cmd.arg("--no-sandbox");
        }
        cmd.arg(format!("--app={url}"))
            .arg(format!("--window-position={x},{y}"))
            .arg(format!("--window-size={w},{h}"))
            // No key ring on the car; without this, saved logins cannot be read after a restart.
            .arg("--password-store=basic")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-infobars")
            .arg("--disable-session-crashed-bubble")
            .arg("--autoplay-policy=no-user-gesture-required")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg(format!("--disable-extensions-except={}", self.ext_dir.display()))
            .arg(format!("--load-extension={}", self.ext_dir.display()))
            .env("DISPLAY", std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        if let Some((name, ip)) = known {
            let ip = if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() };
            cmd.arg(format!("--host-resolver-rules=MAP {name} {ip}"));
        }

        // Checked again and written down in one go: a gear change comes either before or after it.
        let mut now = self.now.lock().unwrap();
        if !now.has_room()? {
            return Ok(false);
        }
        let child = self.starter.start(cmd).map_err(|e| ApiError::new(ErrorCode::Internal, format!("无法打开浏览器窗口：{e}")))?;
        now.window = Some((OpenWindow { app_id: app_id.into(), url: url.into(), driving }, child));
        Ok(true)
    }

    fn profile(&self, app_id: &str) -> PathBuf {
        self.ext_dir.with_file_name("browser-profiles").join(app_id)
    }

    pub fn close(&self) -> bool {
        self.end(&mut self.now.lock().unwrap(), false)
    }

    /// Only if it is this app's.
    pub fn close_of(&self, app_id: &str) -> bool {
        let mut now = self.now.lock().unwrap();
        self.look(&mut now).is_some_and(|w| w.app_id == app_id) && self.end(&mut now, false)
    }

    /// The window is told to go; what it leaves behind is dealt with on another thread.
    fn end(&self, now: &mut Now, at_once: bool) -> bool {
        let Some((win, mut child)) = now.window.take() else { return false };
        signal(&child, if at_once { libc::SIGKILL } else { libc::SIGTERM });
        let hurry = Arc::new(AtomicBool::new(at_once));
        let before = now.ending.take().and_then(|e| e.thread);
        let (from, to, at_once) = (self.profile(&win.app_id), self.kept.join(&win.app_id), hurry.clone());
        let thread = std::thread::spawn(move || {
            let until = Instant::now() + TIDY_TIME;
            while matches!(child.try_wait(), Ok(None)) {
                if at_once.load(Ordering::Relaxed) || Instant::now() >= until {
                    signal(&child, libc::SIGKILL);
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if let Some(t) = before {
                let _ = t.join();
            }
            if let Err(e) = keep_profile(&from, &to) {
                tracing::warn!(%e, "the browser's logins could not be saved");
            }
        });
        now.ending = Some(Ending { at_once: hurry, thread: Some(thread) });
        true
    }

    /// Waits until the last window has written everything.
    pub fn finish(&self) {
        self.finish_last(&self.turn.lock().unwrap());
    }

    fn finish_last(&self, _turn: &MutexGuard<()>) {
        // What makes it hurry stays where `enforce` finds it.
        let thread = self.now.lock().unwrap().ending.as_mut().and_then(|e| e.thread.take());
        if let Some(t) = thread {
            let _ = t.join();
        }
    }

    /// Signs out of every website opened by this app. Can take seconds.
    pub fn forget_app(&self, app_id: &str) {
        let turn = self.turn.lock().unwrap();
        self.close_of(app_id);
        self.finish_last(&turn);
        let _ = std::fs::remove_dir_all(self.profile(app_id));
        let _ = std::fs::remove_dir_all(self.kept.join(app_id));
    }
}

/// What makes up a login and a website's own data; everything else in a profile is cache.
const KEPT: &[&str] = &["Local State", "Default/Preferences", "Default/Cookies", "Default/Network", "Default/Local Storage", "Default/IndexedDB"];
/// It is copied each time a window opens and closes, and one of the two is in memory.
const MAX_KEPT: u64 = 1024 * 1024 * 1024;

fn keep_profile(from: &Path, to: &Path) -> std::io::Result<()> {
    fn copy(from: &Path, to: &Path, left: &mut u64) -> std::io::Result<()> {
        let Ok(m) = from.symlink_metadata() else { return Ok(()) };
        if m.is_dir() {
            for e in std::fs::read_dir(from)? {
                let e = e?;
                copy(&e.path(), &to.join(e.file_name()), left)?;
            }
        } else if m.is_file() && from.file_name().is_some_and(|n| n != "LOCK") {
            *left = left.checked_sub(m.len()).ok_or_else(|| std::io::Error::other("网页数据过大，或者空间不够"))?;
            std::fs::create_dir_all(to.parent().unwrap_or(to))?;
            std::fs::copy(from, to)?;
        }
        Ok(())
    }
    if !from.is_dir() {
        return Ok(());
    }
    use std::os::unix::fs::PermissionsExt;
    let partial = to.with_extension("partial");
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::create_dir_all(&partial)?;
    std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o700))?;
    // What is kept free is for the car, on its drive as well as in memory.
    let room = usage::disk(&partial).map_or(MAX_KEPT, |d| d.free.saturating_sub(usage::space_kept(d.total)));
    let mut left = MAX_KEPT.min(room);
    let copied = KEPT.iter().try_for_each(|p| copy(&from.join(p), &partial.join(p), &mut left));
    if copied.is_err() {
        // The previous copy is better than half of a new one.
        let _ = std::fs::remove_dir_all(&partial);
        return copied;
    }
    let _ = std::fs::remove_dir_all(to);
    std::fs::rename(&partial, to)
}

fn detect_car_chromium_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EVUIOS_CHROMIUM") {
        return Some(PathBuf::from(p)).filter(|p| p.is_file());
    }
    let candidates = [
        "/usr/lib/tesla-chromium/tesla-chromium",
        "/usr/tesla/UI/bin/tesla-chromium",
        "/usr/bin/tesla-chromium",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ];
    for c in candidates {
        let p = Path::new(c);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

/// Generate the unpacked Chromium extension injected into all hosted external WebApps.
///
/// Only the background page holds the daemon token: content scripts share the page's origin rules,
/// so their direct requests to 127.0.0.1 are (correctly) rejected as cross-site.
pub fn materialize_car_grade_extension(ext_dir: &Path, daemon_port: u16, ext_token: &str) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(ext_dir)?;
    std::fs::set_permissions(ext_dir, std::fs::Permissions::from_mode(0o700))?;

    std::fs::write(ext_dir.join("manifest.json"), EXT_MANIFEST)?;
    std::fs::write(ext_dir.join("evuios-car-inject.css"), EXT_CSS)?;
    std::fs::write(ext_dir.join("evuios-car-inject.js"), EXT_CONTENT_JS)?;
    std::fs::write(
        ext_dir.join("evuios-background.js"),
        EXT_BACKGROUND_JS
            .replace("__DAEMON__", &format!("http://127.0.0.1:{daemon_port}"))
            .replace("__TOKEN__", ext_token),
    )
}

const EXT_MANIFEST: &str = include_str!("../assets/chromium-ext/manifest.json");
const EXT_CSS: &str = include_str!("../assets/chromium-ext/evuios-car-inject.css");
const EXT_CONTENT_JS: &str = include_str!("../assets/chromium-ext/evuios-car-inject.js");
const EXT_BACKGROUND_JS: &str = include_str!("../assets/chromium-ext/evuios-background.js");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_stays_unless_the_car_backs_up_or_nobody_can_tell() {
        let run_root = std::env::temp_dir().join(format!("evuios-win-test-{}", std::process::id()));
        let store = run_root.join("store");
        let mgr = WebWindowManager::new(&run_root, &store, 1, "tok");
        let open = |driving| {
            let child = Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
            mgr.now.lock().unwrap().window = Some((OpenWindow { app_id: "a.x".into(), url: "https://example.com/".into(), driving }, child));
        };

        open(DrivingRule::ParkOnly);
        for gear in [Some(Gear::Park), Some(Gear::Drive), None, Some(Gear::Neutral), None] {
            mgr.enforce(gear);
            assert!(mgr.active().is_some(), "{gear:?}");
        }
        mgr.now.lock().unwrap().blind_since = Instant::now().checked_sub(BLIND_TIME * 2);
        mgr.enforce(None);
        assert!(mgr.active().is_none(), "nobody has heard of the gear for a while");

        open(DrivingRule::Allowed);
        mgr.enforce(Some(Gear::Drive));
        assert!(mgr.active().is_some());
        mgr.enforce(Some(Gear::Reverse));
        assert!(mgr.active().is_none());

        // Logins are kept, caches and lock files are not; uninstalling removes them.
        let profile = mgr.profile("a.x").join("Default");
        std::fs::create_dir_all(profile.join("Local Storage")).unwrap();
        std::fs::create_dir_all(profile.join("Cache")).unwrap();
        for p in ["Cookies", "Local Storage/1.log", "Local Storage/LOCK", "Cache/big"] {
            std::fs::write(profile.join(p), p).unwrap();
        }
        open(DrivingRule::Allowed);
        assert!(mgr.close());
        mgr.finish();
        let kept = store.join("browser/a.x/Default");
        assert!(kept.join("Cookies").is_file() && kept.join("Local Storage/1.log").is_file());
        assert!(!kept.join("Local Storage/LOCK").exists() && !kept.join("Cache").exists());
        std::fs::remove_dir_all(mgr.profile("a.x")).unwrap();
        keep_profile(&store.join("browser/a.x"), &mgr.profile("a.x")).unwrap();
        assert_eq!(std::fs::read_to_string(profile.join("Cookies")).unwrap(), "Cookies");
        mgr.forget_app("a.x");
        assert!(!kept.exists() && !profile.exists());

        assert!(std::fs::read_to_string(run_root.join("chromium-ext/evuios-background.js")).unwrap().contains("'tok'"));
        assert!(!EXT_CONTENT_JS.contains("__TOKEN__"));
        let _ = std::fs::remove_dir_all(&run_root);
    }

    /// A browser that does not react to a polite request to end.
    fn stubborn(mark: &Path) -> Child {
        let sh = format!("trap '' TERM; : > {}; while :; do sleep 0.05; done", mark.display());
        let child = Command::new("sh").args(["-c", &sh]).process_group(0).spawn().unwrap();
        while !mark.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        child
    }

    #[test]
    fn nothing_keeps_a_window_in_front_of_the_reversing_camera() {
        let root = std::env::temp_dir().join(format!("evuios-win-reverse-{}", std::process::id()));
        let mgr = Arc::new(WebWindowManager::new(&root, &root.join("store"), 1, "tok"));
        let child = stubborn(&root.join("up"));
        let pid = child.id() as i32;
        mgr.now.lock().unwrap().window = Some((OpenWindow { app_id: "a.x".into(), url: "https://example.com/".into(), driving: DrivingRule::Allowed }, child));
        let m = mgr.clone();
        let opening = std::thread::spawn(move || m.open("b.x", "https://example.com/", DrivingRule::Allowed, [0, 0, 1, 1], None));
        std::thread::sleep(Duration::from_millis(150));
        let shifted = Instant::now();
        mgr.enforce(Some(Gear::Reverse));
        // SAFETY: only asks whether it exists.
        while unsafe { libc::kill(pid, 0) } == 0 && shifted.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let took = shifted.elapsed();
        let _ = opening.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(took < Duration::from_millis(500), "still there after {took:?}");
        for (gear, room) in [(None, Some(false)), (Some(Gear::Park), Some(true)), (Some(Gear::Drive), Some(true)), (Some(Gear::Reverse), None)] {
            assert_eq!(Now { gear, ..Now::default() }.has_room().ok(), room, "{gear:?}");
        }
    }
}
