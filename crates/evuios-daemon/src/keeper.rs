//! Watches over the daemon: `evuios-daemon --role keeper …` runs it as a child.
//!
//! A crash is followed by a new start. If a freshly installed version keeps crashing, the version
//! before it comes back. The keeper itself does nothing that could fail: it sleeps until the child
//! ends or somebody asks EvuiOS to stop.

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// How the daemon learns that it was started after a crash.
pub const CRASHES: &str = "EVUIOS_CRASHES";
/// Crashes further apart than this have nothing to do with each other.
const MEMORY: Duration = Duration::from_secs(10 * 60);
const TOO_MANY: usize = 4;
/// Not a crash: the daemon wants to begin anew.
pub const AGAIN: i32 = 75;

const OURS: [i32; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGCHLD];

pub(crate) fn signals(all: &[i32]) -> libc::sigset_t {
    // SAFETY: plain C calls on a local value.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in all {
            libc::sigaddset(&mut set, *s);
        }
        set
    }
}

/// Resolves the active binary path, stripping Linux's `" (deleted)"` suffix after atomic `mv -f` upgrades.
pub fn current_binary() -> std::io::Result< std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    if let Some(s) = exe.to_str()
        && let Some(clean) = s.strip_suffix(" (deleted)")
    {
        let candidate = std::path::PathBuf::from(clean);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Ok(exe)
}

fn spawn(args: &[String], crashes: usize) -> std::io::Result<Child> {
    let mut c = Command::new(current_binary()?);
    c.args(args).env(CRASHES, crashes.to_string());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::sigprocmask(libc::SIG_UNBLOCK, &signals(&OURS), std::ptr::null_mut());
            // Without its keeper the daemon must not hold on to the port.
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    c.spawn()
}

/// The pause doubles with every crash: 1, 2, 4 … at most 60 seconds.
fn pause(crashes: usize) -> Duration {
    Duration::from_secs(1 << crashes.saturating_sub(1).min(6)).min(Duration::from_secs(60))
}

/// Whether somebody would start us again.
pub fn is_there() -> bool {
    std::env::var_os(CRASHES).is_some()
}

/// Set by the installer once the new version has answered, and removed once it has proven itself.
pub fn on_probation(store_root: &Path) -> bool {
    store_root.join(".previous/ready").exists()
}

fn stop_asked() -> bool {
    // SAFETY: as above.
    unsafe {
        let mut waiting = std::mem::zeroed();
        libc::sigpending(&mut waiting) == 0 && (libc::sigismember(&waiting, libc::SIGTERM) == 1 || libc::sigismember(&waiting, libc::SIGINT) == 1)
    }
}

/// Returns the exit code of the whole program.
pub fn run(args: &[String], store_root: &Path, run_root: &Path) -> i32 {
    let set = signals(&OURS);
    extern "C" fn nothing(_: libc::c_int) {}
    // SAFETY: before any thread exists. Without a handler macOS drops SIGCHLD even while it is blocked.
    unsafe {
        libc::signal(libc::SIGCHLD, nothing as *const () as libc::sighandler_t);
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
    let mut crashes: Vec<Instant> = Vec::new();
    loop {
        crashes.retain(|t| t.elapsed() < MEMORY);
        let mut child = match spawn(args, crashes.len()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("EvuiOS cannot be started: {e}");
                return 1;
            }
        };
        let ended = loop {
            let mut sig = 0;
            // SAFETY: waits for one of the blocked signals.
            unsafe { libc::sigwait(&set, &mut sig) };
            if sig == libc::SIGCHLD {
                match child.try_wait() {
                    Ok(Some(s)) => break s,
                    Ok(None) => continue,
                    Err(_) => return 1,
                }
            }
            // SAFETY: the child has not been waited for, so the number is still its own.
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            return child.wait().map_or(1, |s| s.code().unwrap_or(0));
        };
        if ended.success() {
            return 0;
        }
        if ended.code() == Some(AGAIN) {
            continue;
        }
        crashes.push(Instant::now());
        eprintln!("EvuiOS ended unexpectedly ({}), {} times in 10 minutes", ended.signal().map_or_else(|| ended.to_string(), |s| format!("signal {s}")), crashes.len());
        if crashes.len() >= TOO_MANY && on_probation(store_root) {
            eprintln!("going back to the version before");
            // It stops us before it does anything else. If it cannot go back, we go on.
            let _ = on_car(store_root, run_root, &["roll_back", "crashed"]);
        }
        let until = Instant::now() + pause(crashes.len());
        while Instant::now() < until {
            if stop_asked() {
                return 0;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

/// The part of the installer that runs on the car.
pub fn installer(store_root: &Path, run_root: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("bash");
    c.arg(store_root.join("scripts/on_car.sh")).args(args).env("EVUIOS_STORE_ROOT", store_root).env("EVUIOS_RUN_ROOT", run_root);
    c.stdin(std::process::Stdio::null());
    c
}

/// Outlives us, because it stops us.
pub fn on_car(store_root: &Path, run_root: &Path, args: &[&str]) -> std::io::Result<Child> {
    let mut c = installer(store_root, run_root, args);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            libc::sigprocmask(libc::SIG_UNBLOCK, &signals(&OURS), std::ptr::null_mut());
            Ok(())
        });
    }
    c.spawn()
}

/// A daemon that hangs is worse than one that crashed: nobody would start it again. Counts its own
/// ticks instead of looking at a clock, so a sleeping car does not look like a hang.
pub fn watch_for_hangs() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static BEAT: AtomicU64 = AtomicU64::new(0);
    tokio::spawn(async {
        loop {
            BEAT.fetch_add(1, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    std::thread::spawn(|| {
        let (mut last, mut silent) = (0, 0);
        loop {
            std::thread::sleep(Duration::from_secs(10));
            let now = BEAT.load(Ordering::Relaxed);
            silent = if now == last { silent + 1 } else { 0 };
            last = now;
            if silent >= 6 {
                eprintln!("EvuiOS has not moved for a minute; starting again");
                std::process::abort();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_grow_and_stay_bearable() {
        assert_eq!([1, 2, 3, 6, 7, 99].map(|n| pause(n).as_secs()), [1, 2, 4, 32, 60, 60]);
    }
}
