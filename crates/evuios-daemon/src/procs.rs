//! What is running, as far as `/proc` tells. Nothing is known anywhere but on Linux.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
}

pub fn numbers() -> impl Iterator<Item = i32> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok())
}

/// `12 (a name) with ) in it) S 1 …`
fn parse(stat: &str) -> Option<Process> {
    let (pid, rest) = stat.split_once(" (")?;
    let parent = rest.rsplit_once(") ")?.1.split(' ').nth(1)?;
    Some(Process { pid: pid.parse().ok()?, parent: parent.parse().ok()? })
}

fn look(pid: i32) -> Option<Process> {
    parse(&String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/stat")).ok()?))
}

pub fn all() -> Vec<Process> {
    numbers().filter_map(look).collect()
}

pub fn parent(pid: i32) -> Option<i32> {
    Some(look(pid)?.parent)
}

/// Everything that has this name. The kernel knows no more than 15 letters of it.
pub fn named(name: &str) -> Vec<i32> {
    let is = |n: &i32| std::fs::read(format!("/proc/{n}/comm")).is_ok_and(|c| c.strip_suffix(b"\n") == Some(name.as_bytes()));
    numbers().filter(is).collect()
}

/// Everything that was started below `root`, however far down.
pub fn below(root: i32, all: &[Process]) -> Vec<i32> {
    let mut found = vec![root];
    let mut i = 0;
    while let Some(parent) = found.get(i).copied() {
        for p in all.iter().filter(|p| p.parent == parent) {
            // Numbers are used again, so a list made while things change may go round in circles.
            if !found.contains(&p.pid) {
                found.push(p.pid);
            }
        }
        i += 1;
    }
    found.remove(0);
    found
}

/// Whatever was started with exactly this in its environment, directly or further up.
pub fn with_env(name: &str, value: &Path) -> Vec<i32> {
    let wanted = [name.as_bytes(), b"=", value.as_os_str().as_encoded_bytes()].concat();
    let has = |n: &i32| std::fs::read(format!("/proc/{n}/environ")).is_ok_and(|e| e.split(|b| *b == 0).any(|v| v == wanted));
    numbers().filter(has).collect()
}

/// How long this computer is running, and unlike with `Instant` that goes on while it sleeps.
pub fn since_boot() -> std::time::Duration {
    #[cfg(target_os = "linux")]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    #[cfg(not(target_os = "linux"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the pointer is valid for the call.
    unsafe { libc::clock_gettime(CLOCK, &raw mut t) };
    std::time::Duration::new(t.tv_sec.unsigned_abs(), t.tv_nsec.unsigned_abs() as u32)
}

/// How many files this process could have open before [`allow_many_files`].
static FILES: std::sync::OnceLock<libc::rlimit> = std::sync::OnceLock::new();

/// Every connection of every app is one, and the kernel stops at 1024 unless it is asked.
pub fn allow_many_files() {
    // SAFETY: plain system calls on a valid pointer.
    unsafe {
        let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut l) != 0 || FILES.set(l).is_err() {
            return;
        }
        for many in [65_536, l.rlim_max.min(65_536), 10_240] {
            // Only root gets more than it was given.
            let more = libc::rlimit { rlim_cur: many.max(l.rlim_cur), rlim_max: many.max(l.rlim_max) };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &raw const more) == 0 {
                return;
            }
        }
    }
}

/// What we start finds things as they usually are: some programs look through all numbers a file could
/// have. Safe between fork and exec.
pub fn usual_files() {
    if let Some(l) = FILES.get() {
        // SAFETY: a plain system call on a valid pointer.
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, l) };
    }
}

/// Who goes first when memory runs out. Linux ends the one with the highest score, and nothing that
/// belongs to the car has one: its screen must never be what is ended.
#[derive(Clone, Copy)]
pub enum Rank {
    /// The rest of EvuiOS can be started again.
    Daemon,
    /// The owner is looking at it.
    Window,
    /// Cannot grow beyond its limit.
    Plugin,
    Native,
}

/// For this process and all that it starts. Safe between fork and exec.
pub fn give_way(rank: Rank) {
    let score: &[u8] = match rank {
        Rank::Daemon => b"300",
        Rank::Window => b"800",
        Rank::Plugin => b"900",
        Rank::Native => b"1000",
    };
    // SAFETY: plain system calls on valid memory; nothing is allocated.
    unsafe {
        let f = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if f >= 0 {
            libc::write(f, score.as_ptr().cast(), score.len());
            libc::close(f);
        }
    }
}

/// `Name:   12 kB`, in bytes.
fn amount(text: &str, name: &str) -> Option<u64> {
    let kb: u64 = text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kb * 1024)
}

/// `(all, what could still be used)` of this computer.
pub fn memory() -> Option<(u64, u64)> {
    let t = std::fs::read_to_string("/proc/meminfo").ok()?;
    Some((amount(&t, "MemTotal")?, amount(&t, "MemAvailable")?))
}

/// What this process alone is responsible for: memory that several of them share is divided among them.
pub fn memory_of(pid: i32) -> Option<u64> {
    if let Ok(t) = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        && let Some(used) = amount(&t, "Pss")
    {
        return Some(used + amount(&t, "SwapPss").unwrap_or(0));
    }
    // Not every kernel adds it up. This counts what is shared every time.
    let t = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    Some(amount(&t, "VmRSS").unwrap_or(0) + amount(&t, "VmSwap").unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_read_in_bytes() {
        let t = "Rss:    100 kB\nPss:     40 kB\nPss_Dirty: 7 kB\nSwapPss:   2 kB\n";
        assert_eq!((amount(t, "Pss"), amount(t, "SwapPss"), amount(t, "Swap")), (Some(40 * 1024), Some(2 * 1024), None));
        if cfg!(target_os = "linux") {
            let block = std::hint::black_box(vec![1u8; 64 << 20]);
            let (all, left) = memory().unwrap();
            assert!(left > 0 && left < all);
            assert!((64 << 20..1 << 30).contains(&memory_of(std::process::id() as i32).unwrap()), "{}", block.len());
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn somebody_is_found_by_name() {
        let dir = std::env::temp_dir().join(format!("evuios-named-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("EvScreen");
        std::fs::copy("/bin/sleep", &program).unwrap();
        assert!(named("EvScreen").is_empty());
        let mut child = std::process::Command::new(&program).arg("30").spawn().unwrap();
        assert_eq!(named("EvScreen"), [child.id() as i32]);
        assert!(named("EvScree").is_empty());
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_cannot_pretend_to_be_somebody_elses_child() {
        assert_eq!(parse("42 (sh) S 7 42 42 0"), Some(Process { pid: 42, parent: 7 }));
        assert_eq!(parse("42 (x) S 1 (y) R 7 42"), Some(Process { pid: 42, parent: 7 }));
        assert_eq!(parse("42 (x"), None);
        let p = |pid, parent| Process { pid, parent };
        assert_eq!(below(5, &[p(1, 0), p(9, 6), p(5, 1), p(6, 5), p(7, 5), p(8, 1)]), [6, 7, 9]);
        assert_eq!(below(5, &[p(5, 6), p(6, 5)]), [6]);
    }
}
