//! A file while it is being written. Under its own name it only appears once all of it is there, and
//! when that does not come about, nothing stays behind.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::ops::Deref;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::random;

pub const PREFIX: &str = ".evuios-part-";

pub struct Part(PathBuf);

pub fn create(dir: &Path) -> io::Result<(File, Part)> {
    let p = dir.join(format!("{PREFIX}{}", random()));
    let f = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&p)?;
    Ok((f, Part(p)))
}

impl Part {
    pub fn becomes(mut self, p: &Path) -> io::Result<()> {
        fs::rename(&self.0, p)?;
        self.0 = PathBuf::new();
        Ok(())
    }
}

impl Deref for Part {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Part {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

/// Afterwards it is on the drive and not only in the car's memory.
pub fn saved(f: &File) -> io::Result<()> {
    // What the system makes up is nowhere, and some drives cannot say.
    f.sync_all().or_else(|e| if e.raw_os_error() == Some(libc::EINVAL) { Ok(()) } else { Err(e) })
}

/// Whether everything in there has reached the drive, after the drive has been told to take it. Its answer to
/// that is not enough: the system of the car does not say when something was lost on the way.
pub fn all_arrived(p: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(p)?;
    if m.is_dir() {
        fs::read_dir(p)?.try_for_each(|e| all_arrived(&e?.path()))
    } else if m.is_file() {
        send(&File::open(p)?, (0, 0), true)
    } else {
        Ok(())
    }
}

/// Keeps the memory of the car from taking in a whole film at once. The page would say that all of it is
/// done, and for minutes nobody could pull out the drive.
pub struct Pace {
    all: i64,
    /// From where on nothing has been sent to the drive yet.
    from: i64,
    /// The piece that is on its way there.
    before: Option<(i64, i64)>,
    /// How much is sent at once. A quick drive gets more, so that it never waits for us.
    piece: i64,
}

const LEAST: i64 = 1024 * 1024;
const MOST: i64 = 64 * LEAST;

impl Pace {
    pub fn new() -> Self {
        Self { all: 0, from: 0, before: None, piece: 4 * LEAST }
    }

    /// Whether it is time to `push`.
    pub fn wrote(&mut self, n: usize) -> bool {
        self.all += n as i64;
        self.all - self.from >= self.piece
    }

    /// Comes back when the piece before this one is on the drive.
    pub fn push(&mut self, f: &File) -> io::Result<()> {
        let now = (self.from, self.all - self.from);
        self.from = self.all;
        let begun = Instant::now();
        send(f, now, false)?;
        if let Some(b) = self.before.replace(now) {
            send(f, b, true)?;
        }
        let took = begun.elapsed();
        if took < Duration::from_millis(60) {
            self.piece = MOST.min(self.piece * 2);
        } else if took > Duration::from_millis(400) {
            self.piece = LEAST.max(self.piece / 2);
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn send(f: &File, (at, n): (i64, i64), wait: bool) -> io::Result<()> {
    let how = libc::SYNC_FILE_RANGE_WRITE | if wait { libc::SYNC_FILE_RANGE_WAIT_BEFORE | libc::SYNC_FILE_RANGE_WAIT_AFTER } else { 0 };
    // SAFETY: a plain call on an open file.
    if unsafe { libc::sync_file_range(f.as_raw_fd(), at, n, how) } == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    // It is not needed, so a drive that cannot do it is none the worse.
    if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::ESPIPE)) { Ok(()) } else { Err(e) }
}

#[cfg(not(target_os = "linux"))]
fn send(_: &File, _: (i64, i64), _: bool) -> io::Result<()> {
    Ok(())
}
