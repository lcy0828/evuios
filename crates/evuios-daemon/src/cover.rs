//! Puts files over those of the car without touching them.
//!
//! The car's own system can only be read, and the kernel checks every bit of it. But something can be
//! mounted over it, which is what modules for rooted phones do as well. A file that is there already is
//! covered by the new one, and nothing else is. A file that is not there needs a place first: its folder
//! is made anew in memory, and everything that has been in it is shown in it as before.
//!
//! Such a folder is put together where a single thread sees it, and then appears to everybody at once.
//! So nobody finds it half done. And should we be killed meanwhile, no way is left from our own files to
//! those of the car: whoever clears our folder after that would erase whatever it leads to.
//!
//! What is covered is not written down anywhere. The kernel knows, since all of it comes out of the
//! folder of the module.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use evuios_store::remove_tree;
use serde::{Deserialize, Serialize};

/// Folders inside each other.
const DEEPEST: usize = 64;

/// A place in the car where something else is found now.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    /// There has been nothing before.
    pub new: bool,
}

#[derive(Debug, PartialEq)]
enum Step {
    /// This file instead of that one.
    File { from: PathBuf, to: PathBuf },
    /// This folder anew, in which these come from us.
    Folder { from: PathBuf, to: PathBuf, ours: BTreeSet<OsString> },
}

/// What has to be done, all of it looked at before anything is changed.
#[derive(Debug, Default)]
pub struct Plan {
    steps: Vec<Step>,
    pub changes: Vec<Change>,
}

struct Look<'a> {
    root: &'a Path,
    /// Nothing may come over these.
    own: Vec<PathBuf>,
    plan: Plan,
}

impl Plan {
    /// `files` is laid out like `root`, the root folder of the car. `own`: folders of EvuiOS.
    pub fn new(files: &Path, root: &Path, own: &[&Path]) -> Result<Self, String> {
        let real = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}：{e}", p.display()));
        let root = real(root)?;
        let own = own.iter().map(|p| real(p)).collect::<Result<_, _>>()?;
        let mut look = Look { root: &root, own, plan: Self::default() };
        look.folder(files, &root, 0)?;
        look.plan.changes.sort();
        Ok(look.plan)
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// `work`: a new folder next to the files. Whoever gets an error calls [`take_off`].
    pub fn put_on(&self, work: &Path) -> Result<(), String> {
        for s in &self.steps {
            // What has been in it is shown there, and what somebody adds later would not be.
            if let Step::Folder { to, .. } = s
                && system::is_writable(to).map_err(|e| format!("{}：{e}", to.display()))?
            {
                return Err(format!("{} 是可以写的文件夹，不能盖住。请在 module.start 里把文件放进去，在 module.stop 里删掉", to.display()));
            }
        }
        for (i, s) in self.steps.iter().enumerate() {
            let (to, done) = match s {
                Step::File { from, to } => (to, system::file(from, to)),
                Step::Folder { from, to, ours } => (to, system::folder(from, to, ours, &work.join(i.to_string()))),
            };
            done.map_err(|e| format!("盖不住 {}：{e}", to.display()))?;
        }
        Ok(())
    }
}

impl Look<'_> {
    fn name(&self, p: &Path) -> String {
        format!("/{}", p.strip_prefix(self.root).unwrap_or(p).display())
    }

    /// `to` is not a link, and neither is anything above it.
    fn folder(&mut self, from: &Path, to: &Path, deep: usize) -> Result<(), String> {
        let failed = |e: io::Error| format!("{}：{e}", from.display());
        if deep > DEEPEST {
            return Err(format!("{}：文件夹太深", from.display()));
        }
        if self.own.iter().any(|o| to.starts_with(o)) {
            return Err(format!("{} 是 EvuiOS 自己的文件夹，不能改", self.name(to)));
        }
        let (mut files, mut folders, mut ours) = (Vec::new(), Vec::new(), BTreeSet::new());
        for e in fs::read_dir(from).map_err(failed)? {
            let e = e.map_err(failed)?;
            let (kind, name) = (e.file_type().map_err(failed)?, e.file_name());
            let there = to.join(&name);
            let was = match fs::symlink_metadata(&there) {
                Ok(m) => Some(m),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("{}：{e}", self.name(&there))),
            };
            let changed = match &was {
                Some(m) if kind.is_file() && m.is_file() => {
                    files.push(name);
                    true
                }
                // Where the way leads through a link, it is followed, as whoever looks for the file does.
                Some(_) if kind.is_dir() && fs::metadata(&there).is_ok_and(|m| m.is_dir()) => {
                    let real = fs::canonicalize(&there).map_err(|e| format!("{}：{e}", self.name(&there)))?;
                    if !real.starts_with(self.root) {
                        return Err(format!("{} 指向车机以外", self.name(&there)));
                    }
                    folders.push((e.path(), real));
                    false
                }
                _ if self.own.iter().any(|o| o.starts_with(&there)) => return Err(format!("{} 里有 EvuiOS 自己的文件，不能换掉", self.name(&there))),
                _ => ours.insert(name),
            };
            if changed {
                self.plan.changes.push(Change { path: self.name(&there), new: was.is_none() });
            }
        }
        if let Some(first) = ours.first() {
            if to == self.root {
                return Err(format!("车机的根目录里没有 {}，也不能增加", first.to_string_lossy()));
            }
            ours.extend(files);
            self.plan.steps.push(Step::Folder { from: from.into(), to: to.into(), ours });
        } else {
            files.sort();
            self.plan.steps.extend(files.iter().map(|n| Step::File { from: from.join(n), to: to.join(n) }));
        }
        // Later than the folder they are in, because that one is not the same any more.
        folders.sort();
        folders.iter().try_for_each(|(from, to)| self.folder(from, to, deep + 1))
    }
}

// ---------------------------------------------------------------- what is covered

#[derive(Debug, PartialEq)]
struct Mount {
    id: u32,
    parent: u32,
    device: String,
    /// What is shown, as a path on that device.
    source: PathBuf,
    /// Where it is shown.
    point: PathBuf,
}

/// Spaces and the like are written as `\040`.
fn plain(word: &[u8]) -> PathBuf {
    let (mut out, mut i) = (Vec::with_capacity(word.len()), 0);
    while let Some(b) = word.get(i) {
        let digits = word.get(i + 1..i + 4).filter(|d| *b == b'\\' && d.iter().all(|d| (b'0'..=b'7').contains(d)));
        out.push(digits.map_or(*b, |d| d.iter().fold(0, |n: u8, d| n.wrapping_mul(8).wrapping_add(d - b'0'))));
        i += if digits.is_some() { 4 } else { 1 };
    }
    OsString::from_vec(out).into()
}

/// `36 35 98:0 /source /point rw,noatime …`, one line each.
fn parse(list: &[u8]) -> Vec<Mount> {
    let number = |w: Option<&[u8]>| std::str::from_utf8(w?).ok()?.parse().ok();
    let line = |l: &[u8]| {
        let mut w = l.split(|b| *b == b' ');
        let (id, parent) = (number(w.next())?, number(w.next())?);
        let device = String::from_utf8_lossy(w.next()?).into_owned();
        Some(Mount { id, parent, device, source: plain(w.next()?), point: plain(w.next()?) })
    };
    list.split(|b| *b == b'\n').filter_map(line).collect()
}

/// Nothing is known anywhere but on Linux, and nothing is covered there either.
fn mounts() -> io::Result<Vec<Mount>> {
    match fs::read("/proc/self/mountinfo") {
        Ok(t) => Ok(parse(&t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Those that show something out of `dir`, in the order they are in.
fn out_of<'a>(dir: &Path, all: &'a [Mount]) -> Vec<&'a Mount> {
    let dir = &fs::canonicalize(dir).unwrap_or_else(|_| dir.into());
    let around = all.iter().filter(|m| dir.starts_with(&m.point));
    // The innermost one, and of those at the same place the one on top.
    let Some(on) = around.max_by_key(|m| m.point.components().count()) else { return Vec::new() };
    let source = on.source.join(dir.strip_prefix(&on.point).unwrap_or(dir));
    all.iter().filter(|m| m.device == on.device && m.source.starts_with(&source)).collect()
}

/// Every place where something out of this folder is shown now, each of them once: what lies on top may
/// show the same thing again.
pub fn places(dir: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let all = mounts()?;
    Ok(out_of(dir, &all).into_iter().map(|m| m.point.clone()).collect())
}

/// Whether what is done at the one makes a difference at the other.
pub fn touch(a: &BTreeSet<PathBuf>, b: &BTreeSet<PathBuf>) -> bool {
    a.iter().any(|x| b.iter().any(|y| x.starts_with(y) || y.starts_with(x)))
}

/// Everything out of this folder disappears again, the last first.
pub fn take_off(dir: &Path) -> io::Result<()> {
    loop {
        let all = mounts()?;
        let Some(last) = out_of(dir, &all).pop() else { return Ok(()) };
        // Taking off what is on top would only take off something else.
        if all.iter().any(|m| m.parent == last.id && m.point == last.point) {
            return Err(io::Error::other(format!("{} 又被别的程序盖住了，重启车机后恢复原样", last.point.display())));
        }
        system::uncover(&last.point).map_err(|e| io::Error::other(format!("取不下 {}：{e}", last.point.display())))?;
    }
}

/// Removes the folder of a module, unless something of it is still shown, or something else in it:
/// that would be erased as well.
pub fn clear(dir: &Path) -> io::Result<()> {
    let real = &fs::canonicalize(dir).unwrap_or_else(|_| dir.into());
    let all = mounts()?;
    if let Some(m) = out_of(real, &all).into_iter().chain(all.iter().filter(|m| m.point.starts_with(real))).next() {
        return Err(io::Error::other(format!("{} 还没有取下，没有删除", m.point.display())));
    }
    remove_tree(real)
}

#[cfg(not(target_os = "linux"))]
mod system {
    use super::*;

    fn no<T>() -> io::Result<T> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "只有车机上可以"))
    }

    pub fn is_writable(_: &Path) -> io::Result<bool> {
        no()
    }

    pub fn file(_: &Path, _: &Path) -> io::Result<()> {
        no()
    }

    pub fn folder(_: &Path, _: &Path, _: &BTreeSet<OsString>, _: &Path) -> io::Result<()> {
        no()
    }

    pub fn uncover(_: &Path) -> io::Result<()> {
        no()
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, lchown, symlink};

    use libc::{MS_BIND, MS_PRIVATE, MS_REC, MS_REMOUNT, c_int, c_uint, c_ulong};

    use super::*;
    use crate::cage::{check, mount, text};

    /// What may be done there: write, run programs, and so on. The numbers are those that `mount` takes.
    fn rules(at: &Path) -> io::Result<c_ulong> {
        let at = text(at)?;
        // SAFETY: a plain C call on valid memory.
        unsafe {
            let mut s: libc::statvfs = std::mem::zeroed();
            check(libc::statvfs(at.as_ptr(), &mut s))?;
            Ok(s.f_flag as c_ulong & (libc::ST_RDONLY | libc::ST_NOSUID | libc::ST_NODEV | libc::ST_NOEXEC) as c_ulong)
        }
    }

    pub fn is_writable(dir: &Path) -> io::Result<bool> {
        Ok(rules(dir)? & libc::MS_RDONLY == 0)
    }

    /// Belongs to the same user, who may do the same with it.
    fn alike(new: &Path, old: &Path) -> io::Result<()> {
        let m = fs::symlink_metadata(old)?;
        lchown(new, Some(m.uid()), Some(m.gid()))?;
        fs::set_permissions(new, fs::Permissions::from_mode(m.mode() & 0o7777))
    }

    pub fn file(from: &Path, to: &Path) -> io::Result<()> {
        let as_before = rules(to)?;
        alike(from, to)?;
        mount(Some(from), to, None, MS_BIND, None)?;
        mount(None, to, None, MS_REMOUNT | MS_BIND | as_before, None)
    }

    pub fn folder(from: &Path, to: &Path, ours: &BTreeSet<OsString>, made: &Path) -> io::Result<()> {
        let tree = std::thread::scope(|s| {
            let alone = std::thread::Builder::new().spawn_scoped(s, || put_together(from, to, ours, made))?;
            alone.join().unwrap_or_else(|_| Err(io::Error::other("内部错误")))
        })?;
        let to = text(to)?;
        // SAFETY: a plain C call on valid strings; the tree stays open meanwhile.
        let r = unsafe { libc::syscall(libc::SYS_move_mount, tree.as_raw_fd(), c"".as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::MOVE_MOUNT_F_EMPTY_PATH) };
        check(r as c_int).map(drop)
    }

    /// In a thread of its own: nobody else sees any of these mounts, and they are gone with the thread.
    /// What it answers is not anywhere yet.
    fn put_together(from: &Path, to: &Path, ours: &BTreeSet<OsString>, made: &Path) -> io::Result<OwnedFd> {
        // SAFETY: a plain C call. For the kernel it is about this thread only.
        check(unsafe { libc::unshare(libc::CLONE_NEWNS) })?;
        mount(None, Path::new("/"), None, MS_REC | MS_PRIVATE, None)?;
        let as_before = rules(to)?;
        fs::create_dir_all(made)?;
        for name in ours {
            let (new, old) = (from.join(name), to.join(name));
            let is_file = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
            if is_file(&new) && is_file(&old) {
                alike(&new, &old)?;
            }
            again(&new, &made.join(name), 0)?;
        }
        let mut before = Vec::new();
        for e in fs::read_dir(to)? {
            let e = e?;
            let (kind, name) = (e.file_type()?, e.file_name());
            if ours.contains(&name) {
                continue;
            }
            let (there, place) = (e.path(), made.join(name));
            if kind.is_symlink() {
                symlink(fs::read_link(there)?, place)?;
                continue;
            }
            // An empty one, for the real one to be shown at.
            if kind.is_dir() { fs::create_dir(&place)? } else { drop(File::create(&place)?) }
            before.push((there, place));
        }
        alike(made, to)?;
        // From here on it counts as a place of its own, and nothing can be linked into it any more.
        mount(Some(made), made, None, MS_BIND, None)?;
        for (there, place) in before {
            // Together with whatever is mounted in there.
            mount(Some(&there), &place, None, MS_BIND | MS_REC, None).map_err(|e| io::Error::other(format!("{}：{e}", there.display())))?;
        }
        mount(None, made, None, MS_REMOUNT | MS_BIND | as_before, None)?;
        let made = text(made)?;
        let all_of_it = libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_RECURSIVE as c_uint;
        // SAFETY: a plain C call on a valid string; nobody else has what it opens.
        unsafe {
            let fd = check(libc::syscall(libc::SYS_open_tree, libc::AT_FDCWD, made.as_ptr(), all_of_it) as c_int)?;
            Ok(OwnedFd::from_raw_fd(fd))
        }
    }

    /// The same files in a second place, which takes no memory.
    fn again(from: &Path, at: &Path, deep: usize) -> io::Result<()> {
        let m = fs::symlink_metadata(from)?;
        if deep > DEEPEST {
            return Err(io::Error::other("文件夹太深"));
        }
        if m.is_symlink() {
            symlink(fs::read_link(from)?, at)
        } else if m.is_dir() {
            fs::create_dir(at)?;
            for e in fs::read_dir(from)? {
                let e = e?;
                again(&e.path(), &at.join(e.file_name()), deep + 1)?;
            }
            alike(at, from)
        } else if m.is_file() {
            fs::hard_link(from, at)
        } else {
            Err(io::Error::other(format!("{} 是特殊文件，只能放文件、文件夹和链接", from.display())))
        }
    }

    pub fn uncover(point: &Path) -> io::Result<()> {
        let point = text(point)?;
        // SAFETY: a plain C call on a valid string. Whoever has a file open in there keeps it.
        check(unsafe { libc::umount2(point.as_ptr(), libc::MNT_DETACH | libc::UMOUNT_NOFOLLOW) }).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("evuios-cover-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(fs::canonicalize(dir).unwrap())
        }

        fn with(&self, files: &[&str]) -> &Self {
            for f in files {
                fs::create_dir_all(self.0.join(f).parent().unwrap()).unwrap();
                fs::write(self.0.join(f), f).unwrap();
            }
            self
        }

        fn link(&self, at: &str, to: &str) {
            std::os::unix::fs::symlink(to, self.0.join(at)).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// `(place, how)`: "=" for a single file, "+" and what is new for a folder.
    fn steps(p: &Plan, car: &Folder) -> Vec<(String, String)> {
        let name = |p: &Path| p.strip_prefix(&car.0).unwrap().display().to_string();
        let step = |s: &Step| match s {
            Step::File { from, to } => {
                assert!(from.is_file());
                (name(to), "=".to_owned())
            }
            Step::Folder { to, ours, .. } => (name(to), ours.iter().map(|n| format!("+{}", n.to_string_lossy())).collect()),
        };
        p.steps.iter().map(step).collect()
    }

    fn changes(p: &Plan) -> Vec<(&str, bool)> {
        p.changes.iter().map(|c| (c.path.as_str(), c.new)).collect()
    }

    #[test]
    fn no_more_is_covered_than_has_to_be() {
        let (car, new) = (Folder::new("least"), Folder::new("least-new"));
        car.with(&["usr/share/a", "usr/share/b", "usr/share/sub/c", "usr/lib/x", "etc/conf"]);
        car.link("lib", "usr/lib");
        car.link("etc/hosts", "conf");
        let plan = |own: &[&Path]| Plan::new(&new.0, &car.0, own);
        assert!(plan(&[]).unwrap().is_empty());

        // What is there is covered by itself, also where the way leads through a link.
        new.with(&["usr/share/a", "usr/share/sub/c", "lib/x"]);
        let p = plan(&[]).unwrap();
        assert_eq!(steps(&p, &car), [("usr/lib/x".to_owned(), "=".to_owned()), ("usr/share/a".to_owned(), "=".to_owned()), ("usr/share/sub/c".to_owned(), "=".to_owned())]);
        assert_eq!(changes(&p), [("/usr/lib/x", false), ("/usr/share/a", false), ("/usr/share/sub/c", false)]);

        // Whatever is new, or was a link, needs its folder anew, but only that one. The rest of what goes
        // into it comes along, and what is further inside comes after it.
        new.with(&["usr/share/n", "usr/share/deep/er/n", "etc/hosts"]);
        let p = plan(&[]).unwrap();
        let all: Vec<_> = steps(&p, &car);
        let all: Vec<(&str, &str)> = all.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(all, [("etc", "+hosts"), ("usr/lib/x", "="), ("usr/share", "+a+deep+n"), ("usr/share/sub/c", "=")]);
        assert_eq!(changes(&p), [("/etc/hosts", false), ("/usr/lib/x", false), ("/usr/share/a", false), ("/usr/share/deep", true), ("/usr/share/n", true), ("/usr/share/sub/c", false)]);
    }

    #[test]
    fn what_cannot_be_done_is_said_before_anything_is_changed() {
        let (car, new) = (Folder::new("cannot"), Folder::new("cannot-new"));
        car.with(&["usr/a", "games/usr/evuios/state/x"]);
        let own = car.0.join("games/usr/evuios");
        let said = |files: &[&str]| {
            let _ = fs::remove_dir_all(&new.0);
            fs::create_dir_all(&new.0).unwrap();
            new.with(files);
            Plan::new(&new.0, &car.0, &[&own]).map(|_| ()).unwrap_err()
        };
        assert!(said(&["opt/x"]).contains("根目录里没有 opt"));
        assert!(said(&["games/usr/evuios/state/x"]).contains("EvuiOS 自己的"));
        assert!(said(&["games/usr"]).contains("/games/usr 里有 EvuiOS 自己的"));
        // Next to it is nobody else's business.
        new.with(&[]);
        fs::remove_file(new.0.join("games/usr")).unwrap();
        new.with(&["games/usr/other"]);
        assert_eq!(changes(&Plan::new(&new.0, &car.0, &[&own]).unwrap()), [("/games/usr/other", true)]);
        car.link("out", "/");
        assert!(said(&["out/tmp/x"]).contains("指向车机以外"));
    }

    #[test]
    fn the_list_of_the_kernel_is_read_as_it_is_meant() {
        let list = b"22 1 0:20 / / ro - squashfs /dev/dm-0 ro\n30 22 0:25 / /run rw shared:5 - tmpfs tmpfs rw\n\
            41 22 0:25 /evuios/modules/a.b/files/usr/a\\040b /usr/a\\040b ro - tmpfs tmpfs rw\n\
            42 22 0:25 /evuios/modules/a.bc/files/usr/c /usr/c ro - tmpfs tmpfs rw\n\
            43 22 0:25 /evuios/modules/a.b/work/0//deleted /usr/d\\134x ro - tmpfs tmpfs rw\n\
            44 43 0:20 /usr/d/old /usr/d\\134x/old ro - squashfs /dev/dm-0 ro\nnonsense\n";
        let all = parse(list);
        assert_eq!(all.len(), 6);
        let of = |app: &str| out_of(&Path::new("/run/evuios/modules").join(app), &all).iter().map(|m| m.point.display().to_string()).collect::<Vec<_>>();
        assert_eq!(of("a.b"), ["/usr/a b", "/usr/d\\x"]);
        assert_eq!(of("a.bc"), ["/usr/c"]);
        assert!(of("a").is_empty());
        let p = |s: &[&str]| s.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        assert!(touch(&p(&["/usr/a"]), &p(&["/x", "/usr/a/b"])) && touch(&p(&["/usr/a/b"]), &p(&["/usr"])));
        assert!(!touch(&p(&["/usr/a"]), &p(&["/usr/ab"])) && !touch(&p(&[]), &p(&["/"])));
    }
}
