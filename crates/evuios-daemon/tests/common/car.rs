//! A car that is only a folder: its system can be read, and only root on Linux can change what is seen of it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub fn mount(from: &str, to: &Path, kind: &str, flags: libc::c_ulong) -> std::io::Result<()> {
    let [from, to, kind] = [from.as_bytes(), to.as_os_str().as_bytes(), kind.as_bytes()].map(|s| CString::new(s).unwrap());
    // SAFETY: a plain C call on valid strings.
    match unsafe { libc::mount(from.as_ptr(), to.as_ptr(), kind.as_ptr(), flags, std::ptr::null()) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Its system is in `car`, and can only be read. The same files can still be got at in `real`.
pub struct Car(pub PathBuf);

impl Car {
    pub fn new(name: &str, files: &[&str]) -> Option<Self> {
        // SAFETY: a plain C call.
        if unsafe { libc::geteuid() } != 0 {
            eprintln!("skipped, because only root can do it");
            return None;
        }
        let dir = PathBuf::from(format!("/tmp/evuios-car-{name}-{}", std::process::id()));
        let c = Self(dir);
        c.leave();
        for d in ["real", "car"] {
            fs::create_dir_all(c.0.join(d)).unwrap();
        }
        c.write("real", files);
        Some(c)
    }

    pub fn write(&self, dir: &str, files: &[&str]) {
        for f in files {
            let p = self.0.join(dir).join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, format!("{dir}:{f}")).unwrap();
        }
    }

    /// As it is on the road.
    pub fn locked(self) -> Self {
        let car = self.0.join("car");
        mount(self.0.join("real").to_str().unwrap(), &car, "", libc::MS_BIND).unwrap();
        mount("", &car, "", libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY | libc::MS_NOSUID).unwrap();
        self
    }

    pub fn at(&self, path: &str) -> PathBuf {
        self.0.join("car").join(path)
    }

    pub fn read(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap_or_else(|e| format!("{path}: {e}"))
    }

    pub fn leave(&self) {
        let below = || fs::read_to_string("/proc/self/mountinfo").unwrap().lines().filter_map(|l| Some(PathBuf::from(l.split(' ').nth(4)?))).rfind(|p| p.starts_with(&self.0));
        while let Some(p) = below() {
            let p = CString::new(p.as_os_str().as_bytes()).unwrap();
            // SAFETY: a plain C call on a valid string.
            assert_eq!(unsafe { libc::umount2(p.as_ptr(), libc::MNT_DETACH) }, 0, "{p:?}");
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Drop for Car {
    fn drop(&mut self) {
        self.leave();
    }
}

pub fn names(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    all.sort();
    all
}

/// Everything below, and what it is.
pub fn everything(dir: &Path) -> BTreeMap<String, String> {
    fn walk(top: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let m = fs::symlink_metadata(&p).unwrap();
            let what = if m.is_symlink() { format!("-> {}", fs::read_link(&p).unwrap().display()) } else if m.is_dir() { "/".into() } else { fs::read_to_string(&p).unwrap() };
            out.insert(p.strip_prefix(top).unwrap().display().to_string(), format!("{:o} {}:{} {}:{} {what}", m.mode(), m.uid(), m.gid(), m.dev(), m.ino()));
            if m.is_dir() {
                walk(top, &p, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}
