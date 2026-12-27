//! Folders that somebody else can change at any time: what an app has stored belongs to its own program
//! as well. A link, a pipe or a folder without end in there must not lead EvuiOS, which may read and
//! change everything, to anywhere else. So every step is taken from the one before, none of them follows
//! a link, and whatever EvuiOS makes in such a folder belongs to whoever the folder belongs to.

use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, fchown};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use evpkg_spec::is_safe_rel_path;
use libc::c_int;

/// Deeper, or more, than anything that makes sense. What lies beyond is not looked at.
const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 500_000;
/// Follows the name of a file that is still being written. One that a power cut has left behind makes way
/// for the next with this name.
pub const PART: &str = ".part";

pub struct Folder {
    dir: File,
    /// User and group.
    owner: (u32, u32),
}

fn text(name: &[u8]) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::ErrorKind::InvalidInput.into())
}

fn with(name: &CStr, more: &str) -> io::Result<CString> {
    text(&[name.to_bytes(), more.as_bytes()].concat())
}

fn check(r: c_int) -> io::Result<c_int> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

fn open_at(at: c_int, name: &CStr, how: c_int) -> io::Result<File> {
    // SAFETY: a plain C call with a string that ends; what it opens belongs to nobody else yet.
    unsafe { check(libc::openat(at, name.as_ptr(), how | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600 as libc::c_uint)).map(|fd| File::from_raw_fd(fd)) }
}

fn is(st: &libc::stat, kind: libc::mode_t) -> bool {
    st.st_mode & libc::S_IFMT == kind
}

/// A link, a pipe or a socket where a file should be, or a file where a folder should be: to whoever
/// asks for the file, it is not there.
pub(crate) fn or_nothing(e: io::Error) -> io::Error {
    match e.raw_os_error() {
        Some(libc::ELOOP | libc::ENOTDIR | libc::ENXIO | libc::EOPNOTSUPP) => io::ErrorKind::NotFound.into(),
        _ => e,
    }
}

struct Entries(*mut libc::DIR);

impl Drop for Entries {
    fn drop(&mut self) {
        // SAFETY: opened by `each`, and used by nobody else.
        unsafe { libc::closedir(self.0) };
    }
}

impl Folder {
    /// The way there is EvuiOS's own. Only the folder itself must not be a link.
    pub fn open(path: &Path) -> io::Result<Self> {
        let dir = open_at(libc::AT_FDCWD, &text(path.as_os_str().as_bytes())?, libc::O_RDONLY | libc::O_DIRECTORY)?;
        let m = dir.metadata()?;
        Ok(Self { dir, owner: (m.uid(), m.gid()) })
    }

    fn fd(&self) -> c_int {
        self.dir.as_raw_fd()
    }

    fn step(&self, name: &CStr) -> io::Result<Self> {
        Ok(Self { dir: open_at(self.fd(), name, libc::O_RDONLY | libc::O_DIRECTORY)?, owner: self.owner })
    }

    fn step_or_make(&self, name: &CStr) -> io::Result<Self> {
        // SAFETY: a plain C call.
        match check(unsafe { libc::mkdirat(self.fd(), name.as_ptr(), 0o700) }) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => self.step(name),
            Err(e) => Err(e),
            Ok(_) => {
                let new = self.step(name)?;
                self.hand_over(&new.dir)?;
                Ok(new)
            }
        }
    }

    /// A folder in this one. It is made if there is none.
    pub fn inner(&self, name: &str) -> io::Result<Self> {
        self.step_or_make(&text(name.as_bytes())?)
    }

    /// Only root can give something away, and nobody else has to.
    fn hand_over(&self, f: &File) -> io::Result<()> {
        let m = f.metadata()?;
        // SAFETY: a plain C call.
        if (m.uid(), m.gid()) != self.owner && unsafe { libc::geteuid() } == 0 {
            fchown(f, Some(self.owner.0), Some(self.owner.1))?;
        }
        Ok(())
    }

    /// The folder `rel` is in, and its name there.
    fn way_to(&self, rel: &str, make: bool) -> io::Result<(Self, CString)> {
        if !is_safe_rel_path(rel) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (dirs, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let mut at = Self { dir: self.dir.try_clone()?, owner: self.owner };
        for d in dirs.split('/').filter(|d| !d.is_empty()) {
            let d = text(d.as_bytes())?;
            at = if make { at.step_or_make(&d)? } else { at.step(&d).map_err(or_nothing)? };
        }
        Ok((at, text(name.as_bytes())?))
    }

    /// Only a real file. Opening it never waits for anybody.
    pub fn file(&self, rel: &str) -> io::Result<File> {
        let (at, name) = self.way_to(rel, false)?;
        let f = open_at(at.fd(), &name, libc::O_RDONLY | libc::O_NONBLOCK).map_err(or_nothing)?;
        if f.metadata()?.is_file() { Ok(f) } else { Err(io::ErrorKind::NotFound.into()) }
    }

    /// `FileTooLarge` when there is more than that.
    pub fn read(&self, rel: &str, most: u64) -> io::Result<Vec<u8>> {
        let mut all = Vec::new();
        self.file(rel)?.take(most + 1).read_to_end(&mut all)?;
        if all.len() as u64 > most { Err(io::ErrorKind::FileTooLarge.into()) } else { Ok(all) }
    }

    /// At most so many bytes from there on, and how long all of it is.
    pub fn read_part(&self, rel: &str, from: u64, most: u64) -> io::Result<(Vec<u8>, u64)> {
        let (mut f, mut part) = (self.file(rel)?, Vec::new());
        let size = f.metadata()?.len();
        f.seek(SeekFrom::Start(from.min(size)))?;
        f.take(most).read_to_end(&mut part)?;
        Ok((part, size))
    }

    /// For something new under this name. What was there before stays until all of it is here.
    pub fn start(&self, rel: &str) -> io::Result<Writing> {
        let (at, name) = self.way_to(rel, true)?;
        // Otherwise that would only turn out at the end.
        if at.look(&name).is_ok_and(|st| is(&st, libc::S_IFDIR)) {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        let new = with(&name, PART)?;
        at.unlink_if_there(&new)?;
        let file = open_at(at.fd(), &new, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        let w = Writing { at, name, new, file, then: Then::Remove };
        w.at.hand_over(&w.file)?;
        Ok(w)
    }

    /// The same, but it stays when it is given up, and the next time goes on from there. Unless `anew`.
    pub fn go_on(&self, rel: &str, anew: bool) -> io::Result<Writing> {
        let (at, name) = self.way_to(rel, true)?;
        let new = with(&name, PART)?;
        match open_at(at.fd(), &new, libc::O_WRONLY | libc::O_APPEND | libc::O_NONBLOCK) {
            Ok(file) if !anew && file.metadata()?.is_file() => Ok(Writing { at, name, new, file, then: Then::KeepIt }),
            _ => Ok(self.start(rel)?.kept()),
        }
    }

    /// All at once. What was there before can be kept next to it as `.bak`.
    pub fn write(&self, rel: &str, bytes: &[u8], keep_before: bool) -> io::Result<()> {
        let mut w = self.start(rel)?;
        w.write_all(bytes)?;
        w.finish(keep_before)
    }

    /// Returns how long it is now.
    pub fn append(&self, rel: &str, bytes: &[u8]) -> io::Result<u64> {
        let (at, name) = self.way_to(rel, true)?;
        let mut f = open_at(at.fd(), &name, libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_NONBLOCK)?;
        if !f.metadata()?.is_file() {
            return Err(io::Error::other("not a file"));
        }
        at.hand_over(&f)?;
        f.write_all(bytes)?;
        f.sync_data()?;
        Ok(f.metadata()?.len())
    }

    /// Takes a file of EvuiOS's own, however large it is: from then on it has a second name in here.
    /// From another drive it is copied.
    pub fn take_in(&self, rel: &str, from: &Path) -> io::Result<()> {
        let (at, name) = self.way_to(rel, true)?;
        let (new, old) = (with(&name, PART)?, text(from.as_os_str().as_bytes())?);
        at.unlink_if_there(&new)?;
        // SAFETY: a plain C call. A link would get the second name itself, not what it leads to.
        match check(unsafe { libc::linkat(libc::AT_FDCWD, old.as_ptr(), at.fd(), new.as_ptr(), 0) }) {
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                let mut w = self.start(rel)?;
                io::copy(&mut File::open(from)?, &mut w)?;
                return w.finish(false);
            }
            r => r?,
        };
        let file = open_at(at.fd(), &new, libc::O_RDONLY | libc::O_NONBLOCK).inspect_err(|_| drop(at.unlink(&new, 0)))?;
        let it = Writing { at, name, new, file, then: Then::Remove };
        it.at.hand_over(&it.file)?;
        it.finish(false)
    }

    /// Another name or another place for a file or a folder. A file that is there already is replaced.
    pub fn move_to(&self, from: &str, to: &str) -> io::Result<()> {
        let (here, old) = self.way_to(from, false)?;
        // Before a folder is made for something that does not exist.
        here.look(&old)?;
        let (there, new) = self.way_to(to, true)?;
        here.rename(&old, &there, &new)?;
        for d in [&here, &there] {
            let _ = d.dir.sync_all();
        }
        Ok(())
    }

    /// Something in here, in another folder on the same drive from now on. What is there already stays.
    pub fn hand(&self, rel: &str, other: &Self) -> io::Result<()> {
        let ((here, old), (there, new)) = (self.way_to(rel, false)?, other.way_to(rel, true)?);
        if there.look(&new).is_ok() { Ok(()) } else { here.rename(&old, &there, &new) }
    }

    /// What is directly in here, except for names that are no text.
    pub fn names(&self) -> io::Result<Vec<String>> {
        let mut out = Vec::new();
        self.each(|name, _| {
            out.extend(name.to_str().map(str::to_owned));
            true
        })?;
        Ok(out)
    }

    /// A file, or a folder with all that is in it.
    pub fn remove(&self, rel: &str) -> io::Result<()> {
        let (at, name) = self.way_to(rel, false)?;
        match at.step(&name) {
            Ok(folder) => {
                empty(&folder)?;
                at.unlink(&name, libc::AT_REMOVEDIR)
            }
            Err(_) => at.unlink(&name, 0),
        }
    }

    fn look(&self, name: &CStr) -> io::Result<libc::stat> {
        // SAFETY: a plain C call, and `st` is only looked at when it has been filled.
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            check(libc::fstatat(self.fd(), name.as_ptr(), &raw mut st, libc::AT_SYMLINK_NOFOLLOW)).map(|_| st)
        }
    }

    fn unlink(&self, name: &CStr, how: c_int) -> io::Result<()> {
        // SAFETY: a plain C call.
        check(unsafe { libc::unlinkat(self.fd(), name.as_ptr(), how) }).map(drop)
    }

    fn unlink_if_there(&self, name: &CStr) -> io::Result<()> {
        match self.unlink(name, 0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    }

    fn rename(&self, name: &CStr, to: &Self, new: &CStr) -> io::Result<()> {
        // SAFETY: a plain C call.
        check(unsafe { libc::renameat(self.fd(), name.as_ptr(), to.fd(), new.as_ptr()) }).map(drop)
    }

    /// What is directly in here, as long as `f` wants more.
    fn each(&self, mut f: impl FnMut(&CStr, &libc::stat) -> bool) -> io::Result<()> {
        // Opened once more: how far it has been read is shared by all copies.
        let own = open_at(self.fd(), c".", libc::O_RDONLY | libc::O_DIRECTORY)?.into_raw_fd();
        // SAFETY: the stream owns `own` from here on, or it is closed at once. A name is only used until
        // the next one is read.
        unsafe {
            let entries = libc::fdopendir(own);
            if entries.is_null() {
                let e = io::Error::last_os_error();
                libc::close(own);
                return Err(e);
            }
            let entries = Entries(entries);
            loop {
                let e = libc::readdir(entries.0);
                if e.is_null() {
                    return Ok(());
                }
                let name = CStr::from_ptr((&raw const (*e).d_name).cast());
                if matches!(name.to_bytes(), b"." | b"..") {
                    continue;
                }
                if let Ok(st) = self.look(name)
                    && !f(name, &st)
                {
                    return Ok(());
                }
            }
        }
    }

    /// Everything below: the folder it is in, its name there, the way to it from here, and what it is.
    fn walk(&self, f: &mut dyn FnMut(&Self, &CStr, &str, &libc::stat)) {
        self.walk_on("", 1, &mut { MAX_ENTRIES }, f);
    }

    fn walk_on(&self, way: &str, depth: usize, left: &mut usize, f: &mut dyn FnMut(&Self, &CStr, &str, &libc::stat)) {
        let mut inside = Vec::new();
        let _ = self.each(|name, st| {
            let rel = format!("{way}{}", name.to_string_lossy());
            f(self, name, &rel, st);
            if is(st, libc::S_IFDIR) && depth < MAX_DEPTH {
                inside.push((name.to_owned(), rel));
            }
            *left = left.saturating_sub(1);
            *left > 0
        });
        for (name, rel) in inside {
            if *left > 0
                && let Ok(d) = self.step(&name)
            {
                d.walk_on(&format!("{rel}/"), depth + 1, left, f);
            }
        }
    }

    /// All files below.
    pub fn list(&self) -> Vec<Listed> {
        let mut out = Vec::new();
        self.walk(&mut |_, _, rel, st| {
            if is(st, libc::S_IFREG) {
                let modified_ms = st.st_mtime.saturating_mul(1000).saturating_add(st.st_mtime_nsec / 1_000_000);
                out.push(Listed { rel: rel.to_owned(), size: st.st_size.unsigned_abs(), modified_ms: modified_ms.try_into().unwrap_or(0) });
            }
        });
        out
    }

    /// Bytes used by everything below.
    pub fn size(&self) -> u64 {
        let mut n = 0;
        self.walk(&mut |_, _, _, st| n += if is(st, libc::S_IFDIR) { 0 } else { st.st_size.unsigned_abs() });
        n
    }

    /// It and everything below belongs to that user from now on.
    pub fn give(&self, user: u32) -> io::Result<()> {
        fchown(&self.dir, Some(user), Some(user))?;
        let mut failed = None;
        self.walk(&mut |at, name, _, st| {
            // SAFETY: a plain C call.
            let give = || check(unsafe { libc::fchownat(at.fd(), name.as_ptr(), user, user, libc::AT_SYMLINK_NOFOLLOW) });
            if (st.st_uid, st.st_gid) != (user, user)
                && let Err(e) = give()
            {
                failed = Some(e);
            }
        });
        failed.map_or(Ok(()), Err)
    }

    /// Some of what is in here, and whether each is a folder.
    fn some(&self) -> io::Result<Vec<(CString, bool)>> {
        let mut out = Vec::new();
        self.each(|name, st| {
            out.push((name.to_owned(), is(st, libc::S_IFDIR)));
            out.len() < 10_000
        })?;
        Ok(out)
    }
}

/// One file, with the way to it from the folder that was asked.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Listed {
    pub rel: String,
    pub size: u64,
    /// When something was last written to it, since 1970.
    pub modified_ms: u64,
}

/// A file on its way into a folder. It takes its place in one step at the end. One that is given up
/// leaves nothing behind, unless it is to be gone on with.
pub struct Writing {
    at: Folder,
    name: CString,
    new: CString,
    file: File,
    then: Then,
}

/// What happens to it when nobody writes any more.
#[derive(PartialEq, Eq)]
enum Then {
    Remove,
    KeepIt,
    Done,
}

/// Something to remember about a file, written down on the file itself: it goes where the file goes. Not
/// every drive can do that.
pub struct Note(File);

impl Note {
    const NAME: &CStr = c"user.evuios.note";

    pub fn write(&self, text: &str) -> io::Result<()> {
        let (fd, name, from) = (self.0.as_raw_fd(), Self::NAME.as_ptr(), text.as_ptr().cast());
        // SAFETY: a plain C call that reads `text.len()` bytes.
        #[cfg(target_os = "macos")]
        let r = unsafe { libc::fsetxattr(fd, name, from, text.len(), 0, 0) };
        // SAFETY: the same.
        #[cfg(not(target_os = "macos"))]
        let r = unsafe { libc::fsetxattr(fd, name, from, text.len(), 0) };
        check(r).map(drop)
    }

    /// `None` when there is none.
    pub fn read(&self) -> Option<String> {
        let mut text = vec![0u8; 4096];
        let (fd, name, to) = (self.0.as_raw_fd(), Self::NAME.as_ptr(), text.as_mut_ptr().cast());
        // SAFETY: a plain C call that writes at most `text.len()` bytes.
        #[cfg(target_os = "macos")]
        let n = unsafe { libc::fgetxattr(fd, name, to, text.len(), 0, 0) };
        // SAFETY: the same.
        #[cfg(not(target_os = "macos"))]
        let n = unsafe { libc::fgetxattr(fd, name, to, text.len()) };
        text.truncate(n.try_into().ok()?);
        String::from_utf8(text).ok()
    }
}

impl Writing {
    fn kept(mut self) -> Self {
        self.then = Then::KeepIt;
        self
    }

    /// How much is there already.
    pub fn size(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    pub fn note(&self) -> io::Result<Note> {
        Ok(Note(self.file.try_clone()?))
    }

    /// Survives a power cut: either everything is there or what was there before. That can also be kept
    /// next to it as `.bak`.
    pub fn finish(mut self, keep_before: bool) -> io::Result<()> {
        let at = &self.at;
        self.file.sync_all()?;
        if keep_before {
            let before = with(&self.name, ".bak")?;
            // A second name, not a new one: the file itself never disappears.
            at.unlink_if_there(&before)?;
            // SAFETY: a plain C call. A link gets a second name itself, not what it leads to.
            match check(unsafe { libc::linkat(at.fd(), self.name.as_ptr(), at.fd(), before.as_ptr(), 0) }) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        at.rename(&self.new, at, &self.name)?;
        // Nothing happens, and that is no error, when both names already led to the same file.
        let _ = at.unlink(&self.new, 0);
        let _ = at.dir.sync_all();
        self.then = Then::Done;
        Ok(())
    }
}

impl Write for Writing {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.file.write(b)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        let nothing = || self.file.metadata().is_ok_and(|m| m.len() == 0);
        if self.then == Then::Remove || self.then == Then::KeepIt && nothing() {
            let _ = self.at.unlink(&self.new, 0);
        }
    }
}

/// Removes a folder with all that is in it.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    match Folder::open(path) {
        Ok(top) => empty(&top)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        // A link or a file, or it says itself what is wrong.
        Err(_) => return fs::remove_file(path),
    }
    fs::remove_dir(path)
}

/// A program can leave folders inside each other by the hundred thousand, and going down there step by
/// step would need as many open at once. So whatever is deep inside comes up to the top first.
fn empty(top: &Folder) -> io::Result<()> {
    let unused = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let (mut moved, mut left) = (0u64, 50_000_000u64);
    // Not for ever, should somebody still be putting things there.
    let mut count = |n: usize| {
        left = left.checked_sub(n as u64).ok_or_else(|| io::Error::other("还有程序在往里面写"))?;
        io::Result::Ok(())
    };
    loop {
        let here = top.some()?;
        if here.is_empty() {
            break;
        }
        count(here.len())?;
        for (name, is_folder) in here {
            if !is_folder {
                top.unlink(&name, 0)?;
                continue;
            }
            let inner = top.step(&name)?;
            loop {
                let there = inner.some()?;
                if there.is_empty() {
                    break;
                }
                count(there.len())?;
                for (n, is_folder) in there {
                    if !is_folder {
                        inner.unlink(&n, 0)?;
                    } else if inner.unlink(&n, libc::AT_REMOVEDIR).is_err() {
                        moved += 1;
                        inner.rename(&n, top, &text(format!(".gone-{unused:x}-{moved}").as_bytes())?)?;
                    }
                }
            }
            top.unlink(&name, libc::AT_REMOVEDIR)?;
        }
    }
    Ok(())
}

/// One file in such a folder. It is looked for again each time it is opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIn {
    folder: PathBuf,
    rel: String,
}

impl FileIn {
    pub fn new(folder: impl Into<PathBuf>, rel: impl Into<String>) -> Self {
        Self { folder: folder.into(), rel: rel.into() }
    }

    /// For a file in a folder that is EvuiOS's own, or on a drive.
    pub fn at(path: &Path) -> Self {
        Self::new(path.parent().unwrap_or(Path::new("/")), path.file_name().unwrap_or_default().to_string_lossy())
    }

    pub fn name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or_default()
    }

    pub fn open(&self) -> io::Result<File> {
        Folder::open(&self.folder).map_err(or_nothing)?.file(&self.rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durable::test_dir;
    use std::os::unix::fs::symlink;

    fn pipe(path: &Path) {
        let p = text(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a plain C call.
        check(unsafe { libc::mkfifo(p.as_ptr(), 0o600) }).unwrap();
    }

    #[test]
    fn nothing_in_a_folder_leads_out_of_it() {
        let dir = test_dir("folder");
        let (own, secret) = (dir.join("own"), dir.join("secret"));
        for d in [&own, &secret] {
            fs::create_dir_all(d.join("sub")).unwrap();
        }
        fs::write(secret.join("key"), "secret").unwrap();
        fs::write(secret.join("sub/key"), "secret").unwrap();
        symlink(secret.join("key"), own.join("link")).unwrap();
        symlink(&secret, own.join("away")).unwrap();
        pipe(&own.join("pipe"));
        fs::write(own.join("sub/mine"), "mine").unwrap();

        let f = Folder::open(&own).unwrap();
        assert_eq!(f.read("sub/mine", 4).unwrap(), b"mine");
        assert_eq!(f.read("sub/mine", 3).unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        for not_there in ["link", "away/key", "away/sub/key", "pipe", "pipe/x", "sub", "sub/mine/x", "nothing"] {
            assert_eq!(f.read(not_there, 100).unwrap_err().kind(), io::ErrorKind::NotFound, "{not_there}");
            assert_eq!(FileIn::new(&own, not_there).open().unwrap_err().kind(), io::ErrorKind::NotFound, "{not_there}");
        }
        for wrong in ["../secret/key", "/etc/passwd", "sub/../../secret/key", ""] {
            assert_eq!(f.read(wrong, 100).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{wrong}");
        }
        assert_eq!(FileIn::new(own.join("away"), "key").open().unwrap_err().kind(), io::ErrorKind::NotFound);
        let list = f.list();
        assert_eq!(list.iter().map(|l| (l.rel.as_str(), l.size)).collect::<Vec<_>>(), [("sub/mine", 4)]);
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64;
        assert!((now - 60_000..now + 60_000).contains(&list[0].modified_ms), "{}", list[0].modified_ms);

        // What is written takes the place of a link. It does not go through it.
        f.write("link", b"mine", true).unwrap();
        assert_eq!((f.read("link", 9).unwrap(), fs::read(secret.join("key")).unwrap()), (b"mine".to_vec(), b"secret".to_vec()));
        for refused in ["away/new", "away/key"] {
            assert!(f.write(refused, b"x", false).is_err() && f.append(refused, b"x").is_err(), "{refused}");
        }
        assert!(f.append("pipe", b"x").is_err() && f.append("sub", b"x").is_err());
        symlink(secret.join("key"), own.join("again")).unwrap();
        assert!(f.append("again", b"x").is_err());
        assert_eq!(f.remove("away/key").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(f.move_to("away/key", "mine").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(f.move_to("sub/mine", "away/mine").is_err() && f.take_in("away/mine", &own.join("sub/mine")).is_err());
        assert_eq!((fs::read_dir(&secret).unwrap().count(), fs::read(secret.join("key")).unwrap()), (2, b"secret".to_vec()));

        // Nor does taking everything away.
        symlink(&secret, own.join("sub/away")).unwrap();
        f.remove("sub").unwrap();
        f.remove("away").unwrap();
        assert!(!own.join("sub").exists() && secret.join("sub/key").exists());
        symlink(&secret, own.join("away")).unwrap();
        remove_tree(&own.join("away")).unwrap();
        remove_tree(&own).unwrap();
        assert!(!own.exists() && secret.join("sub/key").exists());
        remove_tree(&own).unwrap();
        remove_tree(&dir).unwrap();
    }

    #[test]
    fn what_was_there_before_is_kept_when_asked_for() {
        let dir = test_dir("before");
        fs::create_dir_all(&dir).unwrap();
        let f = Folder::open(&dir).unwrap();
        for (n, keep) in [("1", true), ("2", true), ("3", false)] {
            f.write("a/b/c", n.as_bytes(), keep).unwrap();
        }
        assert_eq!((f.read("a/b/c", 9).unwrap(), f.read("a/b/c.bak", 9).unwrap()), (b"3".to_vec(), b"1".to_vec()));
        assert_eq!((f.append("log", b"ab").unwrap(), f.append("log", b"c").unwrap()), (2, 3));
        assert_eq!(f.size(), 5);
        f.remove("a/b/c").unwrap();
        assert_eq!(f.read("a/b/c", 9).unwrap_err().kind(), io::ErrorKind::NotFound);
        remove_tree(&dir).unwrap();
    }

    #[test]
    fn what_is_given_up_leaves_nothing_behind() {
        let dir = test_dir("given-up");
        fs::create_dir_all(dir.join("own")).unwrap();
        let f = Folder::open(&dir.join("own")).unwrap();
        let names = || {
            let mut n: Vec<String> = f.list().into_iter().map(|l| l.rel).collect();
            n.sort();
            n
        };
        f.write("a/b", b"before", false).unwrap();
        let mut w = f.start("a/b").unwrap();
        w.write_all(b"half").unwrap();
        assert_eq!((names(), f.read("a/b", 9).unwrap()), (vec!["a/b".to_owned(), "a/b.part".into()], b"before".to_vec()));
        drop(w);
        assert_eq!((names(), f.read("a/b", 9).unwrap()), (vec!["a/b".to_owned()], b"before".to_vec()));
        // One that nobody could clear away makes way.
        fs::write(dir.join("own/a/b.part"), "old and long").unwrap();
        f.write("a/b", b"now", false).unwrap();
        assert_eq!((names(), f.read("a/b", 9).unwrap()), (vec!["a/b".to_owned()], b"now".to_vec()));

        // Unless it is to be gone on with.
        for (anew, before, more) in [(false, 0, "none"), (true, 0, "one"), (false, 3, " two"), (false, 7, "")] {
            let mut w = f.go_on("a/b", anew).unwrap();
            let note = w.note().unwrap();
            assert_eq!((w.size().unwrap(), note.read().is_some()), (before, before > 0));
            note.write(&format!("so far {before}")).unwrap();
            assert_eq!(note.read().unwrap(), format!("so far {before}"));
            w.write_all(more.as_bytes()).unwrap();
        }
        assert_eq!((names().len(), f.read("a/b", 9).unwrap()), (2, b"now".to_vec()));
        f.go_on("a/b", false).unwrap().finish(false).unwrap();
        assert_eq!((names(), f.read("a/b", 9).unwrap()), (vec!["a/b".to_owned()], b"one two".to_vec()));
        drop(f.go_on("a/b", false).unwrap());
        assert_eq!(names(), ["a/b"], "nothing has come");
        // Something else is there by now.
        fs::write(dir.join("key"), "secret").unwrap();
        symlink(dir.join("key"), dir.join("own/a/b.part")).unwrap();
        let mut w = f.go_on("a/b", false).unwrap();
        assert_eq!(w.size().unwrap(), 0);
        w.write_all(b"now").unwrap();
        w.finish(false).unwrap();
        assert_eq!((f.read("a/b", 9).unwrap(), fs::read(dir.join("key")).unwrap()), (b"now".to_vec(), b"secret".to_vec()));

        // From outside: under both names it is the same file, until one of them goes.
        let outside = dir.join("outside");
        fs::write(&outside, "given").unwrap();
        for _ in 0..2 {
            f.take_in("a/b", &outside).unwrap();
            assert_eq!((names(), f.read("a/b", 9).unwrap()), (vec!["a/b".to_owned()], b"given".to_vec()));
        }
        fs::remove_file(&outside).unwrap();
        assert_eq!(f.read("a/b", 9).unwrap(), b"given");
        assert!(f.take_in("a/b", &outside).is_err() && f.read("a/b", 9).unwrap() == b"given");
        remove_tree(&dir).unwrap();
    }

    #[test]
    fn files_and_folders_can_be_read_in_parts_moved_and_removed() {
        let dir = test_dir("moved");
        fs::create_dir_all(&dir).unwrap();
        let f = Folder::open(&dir).unwrap();
        for (rel, what) in [("a/one", "0123456789"), ("a/two", "2"), ("b", "b")] {
            f.write(rel, what.as_bytes(), false).unwrap();
        }
        for (from, most, part) in [(0, 4, "0123"), (4, 100, "456789"), (10, 5, ""), (u64::MAX, 5, "")] {
            assert_eq!(f.read_part("a/one", from, most).unwrap(), (part.as_bytes().to_vec(), 10));
        }
        f.move_to("a/one", "new/place/one").unwrap();
        f.move_to("a/two", "b").unwrap();
        assert_eq!((f.read("new/place/one", 99).unwrap().len(), f.read("b", 9).unwrap()), (10, b"2".to_vec()));
        f.move_to("b", "b").unwrap();
        f.move_to("new", "a/new").unwrap();
        assert_eq!(f.read("a/new/place/one", 99).unwrap().len(), 10);
        // Something is in the way, it would be inside itself, or there is nothing.
        for (from, to) in [("b", "a"), ("a", "b"), ("a", "a/new/x"), ("none", "made/for/nothing"), ("b", "b/x"), ("../x", "y"), ("b", "../y")] {
            assert!(f.move_to(from, to).is_err(), "{from} {to}");
        }
        assert!(!dir.join("made").exists() && f.read("b", 9).unwrap() == b"2");
        f.remove("a/new").unwrap();
        f.remove("b").unwrap();
        assert!(f.list().is_empty() && dir.join("a").exists());
        assert_eq!(f.remove("b").unwrap_err().kind(), io::ErrorKind::NotFound);
        remove_tree(&dir).unwrap();
    }

    #[test]
    fn folders_without_end_can_be_counted_and_removed() {
        let dir = test_dir("deep");
        fs::create_dir_all(&dir).unwrap();
        let mut at = Folder::open(&dir).unwrap();
        // More than a program may usually have open at once.
        for i in 0..1200 {
            let put = |at: &Folder| open_at(at.fd(), c"file", libc::O_WRONLY | libc::O_CREAT).unwrap().write_all(b"x").unwrap();
            put(&at);
            // Next to the way down there is something as well.
            if i % 100 == 0 {
                put(&at.step_or_make(c"beside").unwrap());
            }
            at = at.step_or_make(c"down").unwrap();
        }
        let top = Folder::open(&dir).unwrap();
        assert_eq!((top.list().len(), top.size()), (MAX_DEPTH + 1, MAX_DEPTH as u64 + 1), "as far down as makes sense");
        remove_tree(&dir).unwrap();
        assert!(!dir.exists());
    }
}
