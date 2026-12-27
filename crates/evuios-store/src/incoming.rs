//! What is on its way in: in a folder of its own, until somebody takes it from there. What nobody takes
//! is gone, and what a power cut leaves behind goes at the next start.
//!
//! Something large goes to the disk while it arrives. It is never in memory as a whole.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use crate::folder::remove_tree;

/// A folder for something unfinished. It goes when this does, with whatever is still in there.
#[derive(Debug)]
pub struct Draft(PathBuf);

impl Draft {
    pub fn new(beside: &Path) -> io::Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(beside)?;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = beside.join(format!("{now:x}-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
        DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = remove_tree(&self.0);
    }
}

const NAME: &str = "content";

/// One file, as far as it is here.
#[derive(Debug)]
pub struct Receiving {
    file: File,
    hash: Sha256,
    size: u64,
    folder: Draft,
}

impl Receiving {
    pub fn new(beside: &Path) -> io::Result<Self> {
        let folder = Draft::new(beside)?;
        let file = File::options().write(true).create_new(true).open(folder.path().join(NAME))?;
        Ok(Self { file, hash: Sha256::new(), size: 0, folder })
    }

    pub fn finish(self) -> Received {
        Received { sha256: self.hash.finalize().into(), size: self.size, name: NAME.into(), folder: self.folder }
    }
}

impl Write for Receiving {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.file.write(b)?;
        self.hash.update(&b[..n]);
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// All of it. The file goes when this does.
#[derive(Debug)]
pub struct Received {
    pub sha256: [u8; 32],
    pub size: u64,
    name: String,
    folder: Draft,
}

impl Received {
    /// Something small that is in memory already.
    pub fn of(bytes: &[u8], beside: &Path) -> io::Result<Self> {
        let mut r = Receiving::new(beside)?;
        r.write_all(bytes)?;
        Ok(r.finish())
    }

    pub fn path(&self) -> PathBuf {
        self.folder.path().join(&self.name)
    }

    /// It is alone in its folder, so it can be called what somebody else calls it. Only a name, not a way.
    pub fn named(self, name: &str) -> io::Result<Self> {
        fs::rename(self.path(), self.folder.path().join(name))?;
        Ok(Self { name: name.into(), ..self })
    }

    /// Somebody takes it. On the same drive that takes no time.
    pub fn move_to(self, to: &Path) -> io::Result<()> {
        match fs::rename(self.path(), to) {
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => fs::copy(self.path(), to).map(drop),
            r => r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durable::test_dir;

    #[test]
    fn what_nobody_takes_is_gone() {
        let dir = test_dir("incoming");
        let mut r = Receiving::new(&dir).unwrap();
        for piece in [b"ab".as_slice(), b"", b"c"] {
            r.write_all(piece).unwrap();
        }
        let r = r.finish();
        assert_eq!((r.size, r.sha256, fs::read(r.path()).unwrap()), (3, Sha256::digest(b"abc").into(), b"abc".to_vec()));
        r.move_to(&dir.join("mine")).unwrap();
        let (half, whole) = (Receiving::new(&dir).unwrap(), Received::of(b"x", &dir).unwrap().named("照片 1.jpg").unwrap());
        assert!(whole.path().ends_with("照片 1.jpg") && fs::read(whole.path()).unwrap() == b"x");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        drop((half, whole));
        assert_eq!(fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>(), ["mine"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
