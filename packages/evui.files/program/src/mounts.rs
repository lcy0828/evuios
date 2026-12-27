//! What is mounted where: the drives the owner has plugged in, what can only be read, and how much room
//! there is.

use std::ffi::{CString, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::App;
use crate::names::to_text;

const TABLE: &str = "/proc/self/mountinfo";
/// Where the car puts what is plugged in. Which one it is depends on the version of its software.
const PLUGGED_IN: [&str; 4] = ["/mnt/usb", "/mnt/media", "/media", "/run/media"];
const PATIENCE: Duration = Duration::from_millis(800);
/// Not a place for files: the system shows something else as if it were some.
const NO_FILES: [&str; 22] = [
    "autofs", "binfmt_misc", "bpf", "cgroup", "cgroup2", "configfs", "debugfs", "devpts", "devtmpfs", "efivarfs", "fuse.portal", "fusectl", "hugetlbfs", "mqueue", "nsfs", "proc", "pstore",
    "ramfs", "rpc_pipefs", "securityfs", "sysfs", "tracefs",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    pub at: PathBuf,
    pub kind: String,
    pub source: PathBuf,
    /// The part of the file system that is seen here, usually all of it.
    pub part: PathBuf,
    pub ro: bool,
}

impl Mount {
    /// Whether what is put there is still there when the car has been off.
    pub fn stays(&self) -> bool {
        self.kind != "tmpfs" && !NO_FILES.contains(&&*self.kind)
    }
}

fn plain(word: &[u8]) -> PathBuf {
    let mut all = Vec::new();
    let mut rest = word;
    while let [first, more @ ..] = rest {
        let octal = (*first == b'\\').then(|| more.get(..3)).flatten().and_then(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 8).ok());
        all.push(octal.unwrap_or(*first));
        rest = if octal.is_some() { &more[3..] } else { more };
    }
    PathBuf::from(OsString::from_vec(all))
}

fn parse(table: &[u8]) -> Vec<Mount> {
    let line = |l: &[u8]| {
        let words: Vec<&[u8]> = l.split(|b| *b == b' ').collect();
        let dash = words.iter().position(|w| *w == b"-")?;
        let ro = |w: &[u8]| w.split(|b| *b == b',').any(|o| o == b"ro");
        Some(Mount {
            at: plain(words.get(4)?),
            part: plain(words.get(3)?),
            kind: String::from_utf8_lossy(words.get(dash + 1)?).into_owned(),
            source: plain(words.get(dash + 2)?),
            ro: ro(words.get(5)?) || words.get(dash + 3).is_some_and(|w| ro(w)),
        })
    };
    table.split(|b| *b == b'\n').filter_map(line).collect()
}

pub fn all() -> Vec<Mount> {
    let all = fs::read(TABLE).map(|t| parse(&t)).unwrap_or_default();
    // A computer that has no such table still has a disk.
    if all.is_empty() { vec![Mount { at: "/".into(), kind: "disk".into(), source: "/".into(), part: "/".into(), ro: false }] } else { all }
}

/// The one that `p` is on. Of several at the same place it is the one on top.
pub fn of<'a>(all: &'a [Mount], p: &Path) -> Option<&'a Mount> {
    all.iter().filter(|m| p.starts_with(&m.at)).max_by_key(|m| m.at.components().count())
}

pub fn is_one(all: &[Mount], p: &Path) -> bool {
    all.iter().any(|m| m.at == p)
}

/// Something else is mounted further in, and what is there does not belong to `p`.
pub fn has_others(all: &[Mount], p: &Path) -> bool {
    all.iter().any(|m| m.at != p && m.at.starts_with(p))
}

pub struct Space {
    pub total: u64,
    pub free: u64,
    pub ro: bool,
}

pub fn space(p: &Path) -> Option<Space> {
    let c = CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: a valid string, and a structure that the call fills in.
    let v = unsafe {
        let mut v: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut v) == 0).then_some(v)
    }?;
    #[allow(clippy::unnecessary_cast)] // Their types differ from system to system.
    let (piece, blocks, free) = (v.f_frsize as u64, v.f_blocks as u64, v.f_bavail as u64);
    Some(Space { total: blocks * piece, free: free * piece, ro: v.f_flag & libc::ST_RDONLY != 0 })
}

/// Afterwards whatever has been written there is on the drive, together with everything else on it.
pub fn flush(dir: &Path) -> io::Result<()> {
    let f = fs::File::open(dir)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: a plain call on an open file.
        if unsafe { libc::syncfs(f.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    drop(f);
    Ok(())
}

/// The same after something that is over at once, for a drive that can be pulled out. Nobody waits for it.
pub fn flush_soon(p: &Path) {
    let dir = p.parent().unwrap_or(p).to_owned();
    let _ = std::thread::Builder::new().spawn(move || is_plugged_in(&all(), &dir).then(|| flush(&dir)));
}

pub fn is_plugged_in(all: &[Mount], p: &Path) -> bool {
    of(all, p).is_some_and(|m| drives(all).iter().any(|d| d.source == m.source && d.kind == m.kind))
}

/// Why nothing can be put there.
pub fn cannot_write(p: &Path) -> Option<io::Error> {
    let c = CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: a valid string.
    (unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0).then(io::Error::last_os_error)
}

#[derive(Clone, PartialEq, Serialize)]
pub struct Place {
    kind: &'static str,
    name: String,
    path: String,
    total: u64,
    free: u64,
    ro: bool,
}

/// A drive that does not answer has no size, instead of nobody hearing about the others.
fn space_in_time(p: &Path) -> Option<Space> {
    let (tell, told) = std::sync::mpsc::channel();
    let p = p.to_owned();
    std::thread::spawn(move || tell.send(space(&p)));
    told.recv_timeout(PATIENCE).ok().flatten()
}

fn place(kind: &'static str, name: impl Into<String>, at: &Path) -> Place {
    let s = space_in_time(at).unwrap_or(Space { total: 0, free: 0, ro: false });
    Place { kind, name: name.into(), path: to_text(at), total: s.total, free: s.free, ro: s.ro }
}

/// The name that was given to a drive when it was formatted.
fn label(source: &Path) -> Option<String> {
    let there = fs::canonicalize(source).ok()?;
    let named = fs::read_dir("/dev/disk/by-label").ok()?.flatten().find(|e| fs::canonicalize(e.path()).is_ok_and(|p| p == there))?;
    // Spaces and such are written as \x20.
    let mut parts = to_text(named.file_name()).split("\\x").map(str::to_owned).collect::<Vec<_>>().into_iter();
    let mut all = parts.next()?;
    for p in parts {
        match p.get(..2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(c) => all.extend([char::from(c).to_string().as_str(), &p[2..]]),
            None => all.extend(["\\x", &p]),
        }
    }
    Some(all)
}

pub fn drives(all: &[Mount]) -> Vec<&Mount> {
    let usb = |m: &Mount| {
        let known = m.source.file_name().and_then(|n| fs::canonicalize(Path::new("/sys/class/block").join(n)).ok());
        let usual = PLUGGED_IN.iter().any(|p| m.at.starts_with(p));
        usual || m.at.starts_with("/mnt") && known.is_some_and(|p| to_text(p).contains("/usb"))
    };
    let mut found: Vec<&Mount> = Vec::new();
    for m in all.iter().filter(|m| m.stays() && usb(m)) {
        // The car may show the same drive in two places, and one place may lie on top of another.
        if of(all, &m.at) == Some(m) && !found.iter().any(|f| f.at == m.at || f.source == m.source && f.part == m.part && m.source.is_absolute()) {
            found.push(m);
        }
    }
    found
}

/// Where the owner might want to begin.
pub fn places(app: &App) -> Vec<Place> {
    let all = all();
    let drives = drives(&all);
    let mut list: Vec<Place> = Vec::new();
    for m in &drives {
        let name = label(&m.source).or_else(|| (drives.len() > 1).then(|| to_text(m.at.file_name().unwrap_or_default())));
        list.push(place("usb", name.map_or("U 盘".into(), |n| format!("U 盘 · {n}")), &m.at));
    }
    // The system lies on a disk that can only be read, and the room for everything else further in.
    let room = ["/opt/games", "/opt/games/usr"].map(Path::new);
    let room = room.into_iter().find(|p| cannot_write(p).is_none()).unwrap_or(room[0]);
    let mut folder = |kind, name: &str, at: &Path| {
        if at.is_dir() && !list.iter().any(|p| p.path == to_text(at)) {
            list.push(place(kind, name, at));
        }
    };
    folder("disk", "车机存储", room);
    folder("apps", "应用的数据", app.data.parent().unwrap_or(&app.data));
    if app.home != Path::new("/") {
        folder("home", "主目录", &app.home);
    }
    folder("temp", "临时文件", Path::new("/tmp"));
    folder("log", "日志", Path::new("/var/log"));
    folder("system", "整个系统", Path::new("/"));
    list
}

/// Whenever something has been plugged in or taken out. The file stays open, so nothing is missed while
/// `then` is busy.
#[cfg(target_os = "linux")]
pub fn each_change(mut then: impl FnMut()) {
    use std::os::fd::AsRawFd;
    let Ok(f) = fs::File::open(TABLE) else { return };
    let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
    loop {
        // SAFETY: one valid entry, and the file is open.
        if unsafe { libc::poll(&mut p, 1, -1) } > 0 {
            then();
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn each_change(_: impl FnMut()) {}

#[cfg(test)]
mod tests {
    use super::*;

    const CAR: &[u8] = br"22 1 254:0 / / ro,relatime - squashfs /dev/mapper/rootfs ro
23 22 0:5 / /proc rw,nosuid shared:2 - proc proc rw
30 22 254:9 / /opt/games/usr rw,nosuid,nodev,noexec,relatime,nosymfollow - ext4 /dev/mapper/games rw,quota
41 22 8:1 / /mnt/usb rw,relatime shared:20 - exfat /dev/sda1 rw
42 22 8:1 / /mnt/media rw,relatime shared:21 - exfat /dev/sda1 rw
43 22 8:2 / /media/MY\040MUSIC ro shared:22 - vfat /dev/sda2 rw
44 22 0:44 / /tmp rw - tmpfs tmpfs rw,size=1g
45 30 0:45 / /opt/games/usr/run rw - tmpfs tmpfs rw
46 41 0:46 / /mnt/usb rw - autofs systemd-1 rw";

    #[test]
    fn finds_the_right_one() {
        let all = parse(CAR);
        let on = |p: &str| of(&all, Path::new(p)).map(|m| (m.at.display().to_string(), m.ro)).unwrap();
        assert_eq!(on("/usr/bin"), ("/".into(), true));
        assert_eq!(on("/opt/games/usr/x"), ("/opt/games/usr".into(), false));
        assert_eq!(on("/media/MY MUSIC/a"), ("/media/MY MUSIC".into(), true));
        assert_eq!([on("/opt/games"), on("/opt/games/usrx")], [("/".into(), true), ("/".into(), true)]);
        assert!(has_others(&all, Path::new("/opt/games")) && !has_others(&all, Path::new("/tmp")));
        assert!(is_one(&all, Path::new("/tmp")) && !is_one(&all, Path::new("/opt")));
        assert!(of(&all, Path::new("/opt/games/usr/x")).unwrap().stays() && !of(&all, Path::new("/tmp/x")).unwrap().stays());
    }

    #[test]
    fn each_drive_is_there_once() {
        // On top of /mnt/usb lies something without files, so the other place counts.
        let names = |t: &[u8]| drives(&parse(t)).iter().map(|m| m.at.display().to_string()).collect::<Vec<_>>();
        assert_eq!(names(CAR), ["/mnt/media", "/media/MY MUSIC"]);
        let without = CAR.split(|b| *b == b'\n').take(8).collect::<Vec<_>>().join(&b'\n');
        assert_eq!(names(&without), ["/mnt/usb", "/media/MY MUSIC"]);
    }
}
