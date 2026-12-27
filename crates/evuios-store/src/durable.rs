//! Write to a temporary file, flush it to disk, then rename. The previous version stays as `.bak`.

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Serialize, de::DeserializeOwned};

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

pub fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Everything written so far to the drive that `at` is on will still be there after a power cut. For many
/// files at once: one after the other would take minutes.
pub fn sync_drive(at: &Path) -> io::Result<()> {
    let at = File::open(at)?;
    #[cfg(target_os = "linux")]
    // SAFETY: a plain C call on an open file.
    if unsafe { libc::syncfs(std::os::fd::AsRawFd::as_raw_fd(&at)) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(not(target_os = "linux"))]
    // SAFETY: a plain C call.
    unsafe {
        libc::sync();
    }
    at.sync_all()
}

pub fn write_durable(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let tmp = sibling(path, ".tmp");
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    // A copy through a second name, not a rename: `path` itself never disappears.
    if path.exists() {
        let bak = sibling(path, ".bak");
        let _ = fs::remove_file(&bak);
        fs::hard_link(path, &bak).or_else(|_| fs::copy(path, &bak).map(|_| ()))?;
    }
    fs::rename(&tmp, path)?;
    sync_dir(dir);
    Ok(())
}

pub fn save_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    write_durable(path, &serde_json::to_vec_pretty(value).map_err(io::Error::other)?)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Loaded<T> {
    Ok(T),
    /// The file was damaged; this is the version before it.
    FromBackup(T),
    Missing,
    /// Neither the file nor its backup is readable. The caller decides what is safe.
    Damaged,
}

impl<T> Loaded<T> {
    pub fn value(self) -> Option<T> {
        match self {
            Self::Ok(v) | Self::FromBackup(v) => Some(v),
            _ => None,
        }
    }
}

/// From the file or, when that is damaged, from the version before it. `read` is told what to add to
/// the name.
pub(crate) fn load_from<T: DeserializeOwned>(read: impl Fn(&str) -> io::Result<Vec<u8>>) -> Loaded<T> {
    let get = |more: &str| read(more).map(|b| serde_json::from_slice::<T>(&b).ok());
    let nothing = |r: &io::Result<Option<T>>| matches!(r, Err(e) if e.kind() == io::ErrorKind::NotFound);
    let main = get("");
    if let Ok(Some(v)) = main {
        return Loaded::Ok(v);
    }
    match get(".bak") {
        Ok(Some(v)) => Loaded::FromBackup(v),
        before if nothing(&main) && nothing(&before) => Loaded::Missing,
        // It may be there and just not be readable right now. Starting afresh would write over it.
        _ => Loaded::Damaged,
    }
}

pub fn load_json<T: DeserializeOwned>(path: &Path) -> Loaded<T> {
    load_from(|more| fs::read(sibling(path, more)))
}

#[cfg(test)]
pub(crate) fn test_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("evuios-store-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_file_falls_back_to_the_previous_version() {
        let dir = test_dir("durable");
        let p = dir.join("s/x.json");
        assert_eq!(load_json::<u32>(&p), Loaded::Missing);
        save_json(&p, &1).unwrap();
        save_json(&p, &2).unwrap();
        assert_eq!(load_json::<u32>(&p), Loaded::Ok(2));
        fs::write(&p, "{half").unwrap();
        assert_eq!(load_json::<u32>(&p), Loaded::FromBackup(1));
        fs::write(sibling(&p, ".bak"), "").unwrap();
        assert_eq!(load_json::<u32>(&p), Loaded::Damaged);
        fs::remove_file(&p).unwrap();
        assert_eq!(load_json::<u32>(&p), Loaded::Damaged, "a lost file is not the same as a first start");
        // Power cut before the rename: the old content is still there.
        save_json(&p, &3).unwrap();
        fs::write(sibling(&p, ".tmp"), "garbage").unwrap();
        assert_eq!(load_json::<u32>(&p), Loaded::Ok(3));
        fs::remove_dir_all(dir).unwrap();
    }
}
