//! `evuios-daemon --role native-host …`: the parent of one native program and of all that it starts.
//!
//! Ending a program's process group misses whatever has called `setsid`, and if the daemon is killed,
//! nobody is left to end anything. So each program gets a parent of its own. On Linux it also adopts
//! whatever detaches itself further down. It begins to tidy up when its standard input closes, and
//! that happens however the daemon ends. (`PR_SET_PDEATHSIG` would not do: it looks at the thread that
//! started the program, and those come and go.)
//!
//! A program with the daemon's rights still gets away if it wants to. This is for the many that start
//! helpers and forget about them. One without has no way out of its [`cage`].

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, FromRawFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::cage::{self, Cage};
use crate::{keeper, procs};

pub const ROLE: &str = "native-host";
/// For what a program has left running after it has ended itself.
pub const LEFTOVER_TIME: Duration = Duration::from_secs(2);
/// Ending by force takes no time at all, unless the kernel is waiting for a device.
const KILL_TIME: Duration = Duration::from_secs(3);
const LAST_WORDS: Duration = Duration::from_secs(1);
/// As in a shell.
const NOT_STARTED: i32 = 127;
/// Between fork and exec. No more than a number gets from there to here, so the reason has already been told.
const NOT_CAGED: i32 = libc::ENOTRECOVERABLE;

/// The longest that `run` takes once it has been told to stop.
pub fn longest(stop_time: Duration) -> Duration {
    stop_time + LEFTOVER_TIME + KILL_TIME + LAST_WORDS
}

/// What the host has to know besides the program and its arguments. The files belong to whoever gives
/// the order, and have to stay open until the host runs.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Order {
    /// How many seconds the program gets to stop.
    pub stop_s: u64,
    /// A locked file. It stays locked until everything that the program has started is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<RawFd>,
    /// What the program reads. Without it there is nothing to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<RawFd>,
    /// Without it the program has the rights of the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cage: Option<Cage>,
}

impl Order {
    fn files(&self) -> Vec<RawFd> {
        [self.turn, self.input, self.cage.as_ref().map(|c| c.net)].into_iter().flatten().collect()
    }
}

/// To be completed with the program and its arguments.
pub fn command(host: &Path, order: &Order) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(host);
    c.args(["--role", ROLE]).arg(serde_json::to_string(order).unwrap_or_default());
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    let files = order.files();
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        c.pre_exec(move || {
            procs::usual_files();
            for f in &files {
                if libc::fcntl(*f, libc::F_SETFD, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    c
}

/// What is still there from before, although its turn is over: its host must have been killed as well.
pub fn end_strays(run_dir: &Path, stop_time: Duration) {
    for (sig, time) in [(libc::SIGTERM, stop_time), (libc::SIGKILL, KILL_TIME)] {
        let until = Instant::now() + time;
        let mut told = Vec::new();
        while Instant::now() < until {
            let left = procs::with_env(RUN_DIR, run_dir);
            if left.is_empty() {
                return;
            }
            let all = procs::all();
            for p in &left {
                // From the top down. Nobody reads what they print any more, and a shell whose helper has
                // just been ended wants to say so, which would be the end of the shell too.
                let helper = all.iter().any(|x| x.pid == *p && left.contains(&x.parent));
                if sig == libc::SIGKILL || (!helper && !told.contains(p)) {
                    send(*p, sig);
                    told.push(*p);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Every program knows its own by this name, so it also tells whose program it is.
pub const RUN_DIR: &str = "EVUIOS_RUNTIME_DIR";

fn send(pid: i32, sig: i32) {
    // SAFETY: a plain C call. Never 0, 1 or -1, which would mean ourselves, everything, or both.
    if pid.abs() > 1 {
        unsafe { libc::kill(pid, sig) };
    }
}

enum Event {
    Stop,
    Child,
    Quiet,
}

struct Host {
    program: i32,
    /// How it ended.
    code: Option<i32>,
    stop: bool,
    /// How many of its two outputs have ended.
    quiet: u8,
    events: Receiver<Event>,
}

impl Host {
    /// Until something happens, but not longer than this.
    fn wait(&mut self, time: Duration) {
        match self.events.recv_timeout(time) {
            Ok(Event::Stop) => self.stop = true,
            Ok(Event::Quiet) => self.quiet += 1,
            Ok(Event::Child) | Err(_) => {}
        }
    }

    /// Whether anything is still running. The kernel knows better than any list: whoever loses its
    /// parent becomes our own child.
    fn anyone(&mut self) -> bool {
        loop {
            let mut status = 0;
            // SAFETY: a plain C call on a local value.
            match unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) } {
                0 => return true,
                -1 => break,
                p if p == self.program => {
                    let s = ExitStatus::from_raw(status);
                    self.code = Some(s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0)));
                }
                _ => {}
            }
        }
        // SAFETY: signal 0 only asks.
        !cfg!(target_os = "linux") && unsafe { libc::kill(-self.program, 0) } == 0
    }

    /// `true` once nothing is left.
    fn end(&mut self, sig: i32, time: Duration) -> bool {
        let until = Instant::now() + time;
        let mut told = Vec::new();
        while self.anyone() {
            if Instant::now() >= until {
                return false;
            }
            // Elsewhere only the program's own group is known.
            let all = if cfg!(target_os = "linux") { procs::below(std::process::id() as i32, &procs::all()) } else { vec![-self.program] };
            for p in all {
                // Being asked twice could cut short what the first time has set off.
                if sig == libc::SIGKILL || !told.contains(&p) {
                    send(p, sig);
                    told.push(p);
                }
            }
            self.wait(Duration::from_millis(20));
        }
        true
    }
}

/// Goes on reading when nobody listens any more: a program that is just tidying up must not die of
/// its own last words.
fn pass_on(mut from: impl Read, mut to: impl Write) {
    let mut buf = [0; 8192];
    let mut heard = true;
    loop {
        match from.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => heard = heard && to.write_all(&buf[..n]).and_then(|()| to.flush()).is_ok(),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

fn not_caged(mut to: impl Write, why: impl std::fmt::Display) -> i32 {
    let _ = to.write_all(format!("{}。{why}\n", cage::NO_CAGE).as_bytes());
    cage::NOT_CAGED
}

/// `args`: the [`Order`], the program and its arguments. Answers what the program answered.
pub fn run(args: &[String]) -> i32 {
    let order = args.first().and_then(|a| serde_json::from_str::<Order>(a).ok());
    let (Some(order), Some(program)) = (order, args.get(1)) else { return 64 };
    let signals = keeper::signals(&[libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGCHLD]);
    extern "C" fn nothing(_: libc::c_int) {}
    // SAFETY: plain C calls before any thread exists. Without a handler macOS drops SIGCHLD even while it is blocked.
    unsafe {
        // Ours alone: whatever the program starts must not keep its successor waiting.
        for f in order.files() {
            libc::fcntl(f, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        #[cfg(target_os = "linux")]
        {
            let yes: libc::c_ulong = 1;
            libc::prctl(libc::PR_SET_CHILD_SUBREAPER, yes);
        }
        libc::signal(libc::SIGCHLD, nothing as *const () as libc::sighandler_t);
        libc::sigprocmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
    }
    let mut c = Command::new(program);
    c.args(&args[2..]).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    // SAFETY: opened for us, and nobody else here knows of it.
    c.stdin(order.input.map_or_else(Stdio::null, |f| unsafe { File::from_raw_fd(f) }.into()));
    let outside = match order.cage.is_some().then(cage::Outside::leave).transpose() {
        Ok(o) => o,
        Err(e) => return not_caged(std::io::stderr(), format!("进程：{e}")),
    };
    // Where its own standard error leads, nobody will look if it does not become the program.
    let ours = match std::io::stderr().as_fd().try_clone_to_owned() {
        Ok(f) => File::from(f),
        Err(e) => return not_caged(std::io::stderr(), format!("输出：{e}")),
    };
    let cage = order.cage;
    // SAFETY: async-signal-safe calls between fork and exec. A cage needs more than that, but there is
    // no other thread that could have been in the middle of anything.
    unsafe {
        c.pre_exec(move || {
            libc::sigprocmask(libc::SIG_UNBLOCK, &signals, std::ptr::null_mut());
            // Not ourselves: with us gone, nobody could end it any more.
            procs::give_way(procs::Rank::Native);
            cage.as_ref().map_or(Ok(()), cage::enter).map_err(|e| {
                not_caged(&ours, e);
                std::io::Error::from_raw_os_error(NOT_CAGED)
            })
        });
    }
    let spawned = c.spawn();
    if let Some(Err(e)) = outside.map(cage::Outside::back) {
        // Without threads there is no way to look after it.
        let _ = spawned.map(|mut c| c.kill());
        return not_caged(std::io::stderr(), format!("回到原来的空间：{e}"));
    }
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) if e.raw_os_error() == Some(NOT_CAGED) => return cage::NOT_CAGED,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "无法启动 {program}：{e}");
            return NOT_STARTED;
        }
    };

    let (tx, events) = mpsc::channel();
    let tell = tx.clone();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        let _ = tell.send(Event::Stop);
    });
    let tell = tx.clone();
    std::thread::spawn(move || {
        loop {
            let mut sig = 0;
            // SAFETY: waits for one of the blocked signals.
            unsafe { libc::sigwait(&signals, &mut sig) };
            let _ = tell.send(if sig == libc::SIGCHLD { Event::Child } else { Event::Stop });
        }
    });
    let (out, err, tell) = (child.stdout.take(), child.stderr.take(), tx.clone());
    std::thread::spawn(move || {
        out.into_iter().for_each(|o| pass_on(o, std::io::stdout()));
        let _ = tell.send(Event::Quiet);
    });
    std::thread::spawn(move || {
        err.into_iter().for_each(|e| pass_on(e, std::io::stderr()));
        let _ = tx.send(Event::Quiet);
    });

    let mut h = Host { program: child.id() as i32, code: None, stop: false, quiet: 0, events };
    h.anyone();
    while h.code.is_none() && !h.stop {
        h.wait(Duration::from_secs(3600));
        h.anyone();
    }
    if h.code.is_none() {
        // The program's own group first and nobody else: it may want to end its helpers in some order.
        send(-h.program, libc::SIGTERM);
        let until = Instant::now() + Duration::from_secs(order.stop_s);
        while h.code.is_none() && Instant::now() < until {
            h.wait(until.saturating_duration_since(Instant::now()).min(Duration::from_millis(200)));
            h.anyone();
        }
    }
    // Whoever has used up all of its time gets no more.
    let gone = (h.code.is_some() && h.end(libc::SIGTERM, LEFTOVER_TIME)) || h.end(libc::SIGKILL, KILL_TIME);
    if !gone {
        let _ = writeln!(std::io::stderr(), "有程序无法结束，可能正在等待设备");
    }
    let until = Instant::now() + LAST_WORDS;
    while h.quiet < 2 && Instant::now() < until {
        h.wait(Duration::from_millis(50));
    }
    h.code.unwrap_or(128 + libc::SIGKILL)
}
