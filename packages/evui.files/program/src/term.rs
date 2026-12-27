//! Shells. They go on when nobody looks, any number of screens can look at one, and whoever comes back
//! finds what has been written meanwhile.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::fail::{Fail, say};
use crate::http::Request;
use crate::names::{self, to_text};
use crate::ws::{self, Message, Out};
use crate::{App, lock};

const MOST: usize = 12;
/// What somebody who comes back gets to see.
const KEPT: usize = 256 * 1024;
/// A page may be this far behind. Then the shell waits for it, or `cat` of something large would fill the
/// memory of the car with what nobody has seen.
const AHEAD: u64 = 384 * 1024;
/// But not for longer than this. A page that is away gets the rest when it is back.
const PATIENCE: Duration = Duration::from_secs(2);
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const NO_SIZE: (u16, u16) = (80, 24);

#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct View {
    id: u64,
    cwd: String,
    /// What runs in it, other than the shell itself.
    busy: Option<String>,
}

#[derive(Default)]
pub struct Terms {
    all: Mutex<BTreeMap<u64, Arc<Term>>>,
    last: AtomicU64,
}

struct Viewer {
    id: u64,
    to: Arc<Out>,
    sent: u64,
    seen: u64,
    /// Gets nothing more until it has caught up, and then all that is kept.
    away: bool,
}

#[derive(Default)]
struct State {
    kept: VecDeque<Arc<[u8]>>,
    len: usize,
    /// What the part that is no longer there has switched on.
    before: Modes,
    cut: bool,
    typed: VecDeque<u8>,
    size: (u16, u16),
    viewers: Vec<Viewer>,
    /// Who has used it last. Of several only this one answers what a program asks the terminal.
    lead: u64,
    gone: Option<i32>,
    /// To be typed as soon as the shell is ready.
    run: Option<Vec<u8>>,
}

pub struct Term {
    id: u64,
    pid: i32,
    pty: File,
    wake: io::PipeWriter,
    state: Mutex<State>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Asked {
    Size(u16, u16),
    /// This much has been drawn.
    Seen(u64),
    /// What the terminal itself says to a program that has asked, not something that was typed.
    Answer(String),
}

// ---------------------------------------------------------------- what is switched on

/// Follows what programs switch on and off, for the part of the output that is not kept.
#[derive(Clone, Default)]
struct Modes {
    on: BTreeMap<u16, bool>,
    at: At,
    number: u16,
    numbers: Vec<u16>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum At {
    #[default]
    Text,
    Escape,
    Bracket,
    Private,
    Other,
}

impl Modes {
    fn feed(&mut self, b: &[u8]) {
        for &c in b {
            self.at = match (self.at, c) {
                (_, 0x1B) => At::Escape,
                (At::Escape, b'[') => At::Bracket,
                // Everything back to the beginning.
                (At::Escape, b'c') => {
                    self.on.clear();
                    At::Text
                }
                (At::Bracket, b'?') => {
                    self.number = 0;
                    self.numbers.clear();
                    At::Private
                }
                (At::Private, b'0'..=b'9') => {
                    self.number = self.number.saturating_mul(10).saturating_add(u16::from(c - b'0'));
                    At::Private
                }
                (At::Private, b';') => {
                    self.numbers.push(std::mem::take(&mut self.number));
                    At::Private
                }
                (At::Private, b'h' | b'l') => {
                    self.numbers.push(self.number);
                    let on = c == b'h';
                    self.on.extend(self.numbers.drain(..).map(|n| (n, on)));
                    At::Text
                }
                (At::Bracket | At::Other, 0x20..=0x3F) => At::Other,
                _ => At::Text,
            };
        }
    }

    /// A program that has the whole screen, such as `top`.
    fn is_full(&self) -> bool {
        [47, 1047, 1049].iter().any(|n| self.on.get(n) == Some(&true))
    }

    fn again(&self) -> Vec<u8> {
        self.on.iter().flat_map(|(n, on)| format!("\x1b[?{n}{}", if *on { 'h' } else { 'l' }).into_bytes()).collect()
    }
}

impl State {
    fn keep(&mut self, b: &Arc<[u8]>) {
        self.len += b.len();
        self.kept.push_back(b.clone());
        while self.len > KEPT
            && let Some(old) = self.kept.pop_front()
        {
            self.len -= old.len();
            self.before.feed(&old);
            self.cut = true;
        }
    }

    /// All that is kept, beginning where a line does.
    fn again(&self) -> (Vec<u8>, Modes) {
        let all: Vec<u8> = self.kept.iter().flat_map(|b| b.iter().copied()).collect();
        let mut modes = self.before.clone();
        if !self.cut {
            modes.feed(&all);
            return (all, modes);
        }
        let from = all.iter().position(|c| matches!(c, b'\n' | 0x1B)).unwrap_or(0);
        modes.feed(&all[..from]);
        let mut said = modes.again();
        said.extend(&all[from..]);
        modes.feed(&all[from..]);
        (said, modes)
    }

    fn show_again(&mut self, id: u64) -> bool {
        let (all, modes) = self.again();
        let size = self.size;
        if let Some(v) = self.viewers.iter_mut().find(|v| v.id == id) {
            (v.away, v.sent, v.seen) = (false, all.len() as u64, 0);
            v.to.json(&json!({"again": all.len(), "size": size, "yours": id == self.lead}));
            for part in all.chunks(64 * 1024) {
                v.to.binary(part.into());
            }
            v.to.json(&json!({"live": true}));
        }
        modes.is_full()
    }

    fn tell(&self, v: &serde_json::Value) {
        self.viewers.iter().for_each(|s| s.to.json(v));
    }

    /// Several screens look at one shell, and it can have only one size: that of the one used last.
    fn tell_size(&self) {
        self.viewers.iter().for_each(|v| v.to.json(&json!({"size": self.size, "yours": v.id == self.lead})));
    }

    fn is_waiting(&self) -> bool {
        self.viewers.iter().any(|v| !v.away && v.sent - v.seen > AHEAD)
    }
}

// ---------------------------------------------------------------- opening one

/// The name of the other side.
#[cfg(target_os = "linux")]
fn name_of(fd: i32) -> io::Result<PathBuf> {
    let mut b = [0; 64];
    // SAFETY: a buffer as long as said, which holds a string when the call says so.
    unsafe { if libc::ptsname_r(fd, b.as_mut_ptr(), b.len()) == 0 { Ok(names::from_text(&CStr::from_ptr(b.as_ptr()).to_string_lossy()).into()) } else { Err(io::Error::last_os_error()) } }
}

/// Only for tests on a Mac, one at a time.
#[cfg(not(target_os = "linux"))]
fn name_of(fd: i32) -> io::Result<PathBuf> {
    // SAFETY: a string that is valid until the next call.
    unsafe { libc::ptsname(fd).as_ref().map(|p| names::from_text(&CStr::from_ptr(p).to_string_lossy()).into()).ok_or_else(io::Error::last_os_error) }
}

fn pty() -> io::Result<(File, File)> {
    let own = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open("/dev/ptmx")?;
    let fd = own.as_raw_fd();
    // SAFETY: an open terminal.
    if unsafe { libc::grantpt(fd) != 0 || libc::unlockpt(fd) != 0 } {
        return Err(io::Error::last_os_error());
    }
    let name = name_of(fd)?;
    let theirs = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(name)?;
    #[cfg(target_os = "linux")]
    // SAFETY: a structure that the first call fills in. It makes the backspace take a whole character.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(theirs.as_raw_fd(), &mut t) == 0 {
            t.c_iflag |= libc::IUTF8;
            libc::tcsetattr(theirs.as_raw_fd(), libc::TCSANOW, &t);
        }
    }
    Ok((own, theirs))
}

fn shell(app: &App) -> Command {
    let own = app.package.join("native");
    let bash = ["/bin/bash", "/usr/bin/bash"].into_iter().find(|p| Path::new(p).exists());
    let name = bash.unwrap_or("/bin/sh");
    let mut c = Command::new(name);
    if bash.is_some() {
        c.arg("--rcfile").arg(own.join("bashrc"));
    }
    c.arg("-i").env_clear();
    c.envs([("TERM", "xterm-256color"), ("COLORTERM", "truecolor"), ("LANG", "C.UTF-8"), ("PATH", PATH), ("SHELL", name), ("USER", "root"), ("LOGNAME", "root")]);
    c.env("HOME", &app.home).env("HISTFILE", app.data.join("history")).env("EVUI_OWN", app.data.join("bashrc"));
    // The car may know no such terminal. At the end: and where it is usually looked for.
    c.env("TERMINFO_DIRS", format!("{}:", own.join("terminfo").display()));
    if let Some(d) = std::env::var_os("DISPLAY") {
        c.env("DISPLAY", d);
    }
    // The system does not always know where the car is.
    if let Some(s) = app.offset() {
        let (sign, s) = (if s < 0 { '+' } else { '-' }, s.unsigned_abs());
        c.env("TZ", format!("<{}{:02}>{sign}{}:{:02}", if sign == '-' { '+' } else { '-' }, s / 3600, s / 3600, s / 60 % 60));
    }
    c
}

impl Terms {
    pub fn view(&self) -> Vec<View> {
        lock(&self.all).values().map(|t| t.view()).collect()
    }

    pub fn open(app: &Arc<App>, cwd: Option<PathBuf>, run: Option<String>) -> Result<u64, Fail> {
        let me = &app.terms;
        if lock(&me.all).len() >= MOST {
            return Err(Fail::new(409, "too_many", format!("最多同时开 {MOST} 个终端，请先结束几个")));
        }
        let failed = |e: io::Error| Fail::new(500, "failed", format!("打不开终端：{}", say(&e)));
        let (own, theirs) = pty().map_err(failed)?;
        set_size(&own, NO_SIZE);
        let mut c = shell(app);
        c.current_dir(cwd.filter(|d| d.is_dir()).unwrap_or_else(|| app.home.clone()));
        c.stdin(theirs.try_clone().map_err(failed)?).stdout(theirs.try_clone().map_err(failed)?).stderr(Stdio::from(theirs));
        // SAFETY: only calls that are allowed between fork and exec. We hold back signals in all of our
        // threads, and a shell needs them.
        unsafe {
            c.pre_exec(|| {
                let mut none = std::mem::zeroed();
                libc::sigemptyset(&mut none);
                libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
            });
        }
        let mut child = c.spawn().map_err(failed)?;
        // Our copies of its side, or we would never hear that it has gone.
        drop(c);
        let (woken, wake) = io::pipe().map_err(failed)?;
        let id = me.last.fetch_add(1, Ordering::Relaxed) + 1;
        let run = run.map(|r| (r + "\r").into_bytes());
        let term = Arc::new(Term { id, pid: child.id() as i32, pty: own, wake, state: Mutex::new(State { size: NO_SIZE, run, ..State::default() }) });
        lock(&me.all).insert(id, term.clone());
        let (t, a) = (term.clone(), app.clone());
        std::thread::spawn(move || {
            t.go(woken);
            lock(&a.terms.all).remove(&t.id);
            a.live.tell_now(|| Some(json!({"terms": a.terms.view()})));
        });
        std::thread::spawn(move || {
            let code = child.wait().map_or(-1, |s| s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0)));
            lock(&term.state).gone = Some(code);
            term.wake();
        });
        app.live.tell_now(|| Some(json!({"terms": me.view()})));
        Ok(id)
    }

    fn get(&self, id: u64) -> Result<Arc<Term>, Fail> {
        lock(&self.all).get(&id).cloned().ok_or_else(|| Fail::new(404, "not_found", "这个终端已经结束了"))
    }

    pub fn close(&self, id: u64) -> Result<(), Fail> {
        let t = self.get(id)?;
        t.hang_up(libc::SIGHUP);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            // The number may belong to somebody else once it has been waited for.
            if lock(&t.state).gone.is_none() {
                t.hang_up(libc::SIGKILL);
            }
        });
        Ok(())
    }

    pub fn close_all(&self) {
        let all: Vec<_> = lock(&self.all).values().cloned().collect();
        all.iter().for_each(|t| t.hang_up(libc::SIGHUP));
    }

    /// Runs as long as the page looks at it.
    pub fn attach(&self, req: &mut Request) -> Result<(), Fail> {
        let term = self.get(req.need("id")?.parse().unwrap_or(0))?;
        let number = |n| req.asked(n).and_then(|v| v.parse().ok());
        let size = number("cols").zip(number("rows"));
        let (mut from, to) = ws::accept(req)?;
        let id = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let (full, size) = {
            let mut s = lock(&term.state);
            if let Some(size) = size {
                term.resize(&mut s, id, size);
            }
            s.lead = id;
            s.viewers.push(Viewer { id, to, sent: 0, seen: 0, away: false });
            (s.show_again(id), s.size)
        };
        if full {
            // What is kept may be only half of its picture. It draws all of it when the size changes.
            set_size(&term.pty, (size.0, size.1.max(3) - 1));
            std::thread::sleep(Duration::from_millis(60));
            set_size(&term.pty, lock(&term.state).size);
        }
        while let Some(m) = from.next() {
            let mut s = lock(&term.state);
            let asked = match m {
                Message::Binary(b) => {
                    s.lead = id;
                    term.typed(&mut s, &b);
                    continue;
                }
                Message::Text(t) => serde_json::from_str(&t),
            };
            match asked {
                Ok(Asked::Size(c, r)) => term.resize(&mut s, id, (c, r)),
                Ok(Asked::Answer(a)) if s.lead == id => term.typed(&mut s, a.as_bytes()),
                Ok(Asked::Seen(n)) => {
                    let waited = s.is_waiting();
                    let Some(v) = s.viewers.iter_mut().find(|v| v.id == id) else { break };
                    v.seen = n.min(v.sent);
                    if v.away && v.seen == v.sent {
                        s.show_again(id);
                    }
                    if waited && !s.is_waiting() {
                        term.wake();
                    }
                }
                _ => {}
            }
        }
        let mut s = lock(&term.state);
        s.viewers.retain(|v| v.id != id);
        // Whoever is still there gets its own size back.
        if s.lead == id
            && let Some(v) = s.viewers.last()
        {
            s.lead = v.id;
            s.tell_size();
        }
        drop(s);
        term.wake();
        Ok(())
    }
}

fn set_size(pty: &File, (cols, rows): (u16, u16)) {
    let w = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: an open terminal and a valid structure.
    unsafe { libc::ioctl(pty.as_raw_fd(), libc::TIOCSWINSZ as _, &w) };
}

impl Term {
    fn wake(&self) {
        let _ = (&self.wake).write(&[1]);
    }

    fn resize(&self, s: &mut State, id: u64, (cols, rows): (u16, u16)) {
        let size = (cols.clamp(2, 1000), rows.clamp(1, 1000));
        if s.size != size {
            s.size = size;
            set_size(&self.pty, size);
        }
        s.lead = id;
        s.tell_size();
    }

    fn typed(&self, s: &mut State, b: &[u8]) {
        // Whoever stops something does not want it to read the rest of what was pasted before.
        if b == [3] && !s.typed.is_empty() {
            s.typed.clear();
            // SAFETY: an open terminal.
            unsafe { libc::tcflush(self.pty.as_raw_fd(), libc::TCOFLUSH) };
            self.signal(libc::SIGINT);
        }
        s.typed.extend(b);
        self.wake();
    }

    fn group(&self) -> Option<i32> {
        // SAFETY: an open terminal.
        Some(unsafe { libc::tcgetpgrp(self.pty.as_raw_fd()) }).filter(|g| *g > 1)
    }

    fn signal(&self, what: i32) {
        if let Some(g) = self.group() {
            // SAFETY: a plain call. It is never 0 or 1, which would be all of us.
            unsafe { libc::kill(-g, what) };
        }
    }

    fn hang_up(&self, what: i32) {
        self.signal(what);
        // SAFETY: the shell leads a group of its own.
        unsafe { libc::kill(-self.pid, what) };
    }

    fn view(&self) -> View {
        let read = |g: i32| std::fs::read_to_string(format!("/proc/{g}/comm")).map(|c| c.trim().to_owned()).ok();
        let busy = self.group().filter(|g| *g != self.pid).and_then(read);
        let cwd = std::fs::read_link(format!("/proc/{}/cwd", self.pid)).map(to_text).unwrap_or_default();
        View { id: self.id, cwd, busy }
    }

    /// Carries everything from the shell to the pages and back, until the shell is gone.
    fn go(&self, mut woken: io::PipeReader) {
        let mut buf = vec![0; 64 * 1024];
        let mut waiting: Option<Instant> = None;
        let mut said = false;
        let mut left: Option<Instant> = None;
        loop {
            let (events, wait) = {
                let mut s = lock(&self.state);
                if s.is_waiting() {
                    if waiting.get_or_insert_with(Instant::now).elapsed() > PATIENCE {
                        s.viewers.iter_mut().filter(|v| v.sent - v.seen > AHEAD).for_each(|v| v.away = true);
                        waiting = None;
                    }
                } else {
                    waiting = None;
                }
                let mut events = if waiting.is_some() { 0 } else { libc::POLLIN };
                if !s.typed.is_empty() {
                    events |= libc::POLLOUT;
                }
                let wait = match () {
                    () if s.gone.is_some() => 100,
                    () if waiting.is_some() => 200,
                    // Quiet for a moment after the first words, so it is ready.
                    () if said && s.run.is_some() => 150,
                    () => -1,
                };
                (events, wait)
            };
            let mut p = [libc::pollfd { fd: self.pty.as_raw_fd(), events, revents: 0 }, libc::pollfd { fd: woken.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
            // SAFETY: two valid entries, both open.
            let n = unsafe { libc::poll(p.as_mut_ptr(), 2, wait) };
            if p[1].revents != 0 {
                let _ = woken.read(&mut [0; 64]);
            }
            let mut s = lock(&self.state);
            if n == 0 && said && let Some(run) = s.run.take() {
                s.typed.extend(run);
            }
            if p[0].revents & libc::POLLOUT != 0 && !s.typed.is_empty() {
                let (first, _) = s.typed.as_slices();
                let first = first[..first.len().min(4096)].to_vec();
                if let Ok(n) = (&self.pty).write(&first) {
                    s.typed.drain(..n);
                }
            }
            // Nobody has its side open any more, or the shell has gone and what it left behind says nothing, or
            // does not stop.
            let mut over = s.gone.is_some() && (n == 0 || left.get_or_insert_with(Instant::now).elapsed() > PATIENCE);
            let there = p[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
            if there && waiting.is_some() {
                // It says that it has gone, again and again, but some of its words are still to come.
                drop(s);
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if there && !over {
                match (&self.pty).read(&mut buf) {
                    Ok(n) if n > 0 => {
                        said = true;
                        let b: Arc<[u8]> = buf[..n].into();
                        s.keep(&b);
                        for v in s.viewers.iter_mut().filter(|v| !v.away) {
                            v.sent += n as u64;
                            v.to.binary(b.clone());
                        }
                    }
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                    _ if s.gone.is_some() => over = true,
                    // It is about to be waited for.
                    _ => {
                        drop(s);
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                }
            }
            if over {
                s.tell(&json!({"exit": s.gone}));
                s.viewers.iter().for_each(|v| v.to.close());
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_is_switched_on() {
        let mut m = Modes::default();
        // In pieces, as it comes.
        for part in ["abc\x1b[?10", "49h\x1b[1;31mred\x1b[?1;2004h", "\x1b[?2004l\x1b[>4;1m"] {
            m.feed(part.as_bytes());
        }
        assert!(m.is_full());
        assert_eq!(String::from_utf8(m.again()).unwrap(), "\x1b[?1h\x1b[?1049h\x1b[?2004l");
        m.feed(b"\x1b[?1049l");
        assert!(!m.is_full());
        m.feed(b"\x1bc");
        assert!(m.again().is_empty());
    }

    #[test]
    fn keeps_the_end_of_it() {
        let mut s = State::default();
        s.keep(&b"\x1b[?1049h\x1b[?25l".as_slice().into());
        let line: Arc<[u8]> = "一行字，不长也不短\r\n".repeat(100).into_bytes().into();
        while !s.cut {
            s.keep(&line);
        }
        for _ in 0..5 {
            s.keep(&line);
        }
        let (all, modes) = s.again();
        assert!(all.len() <= KEPT + 64 && modes.is_full());
        let text = String::from_utf8(all).unwrap();
        assert!(text.starts_with("\x1b[?25l\x1b[?1049h\n一行字"), "{:?}", &text[..40]);
    }
}
