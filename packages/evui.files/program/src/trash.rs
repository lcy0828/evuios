//! What has been deleted stays on its own drive for a month. A new name is all it takes, so it is over at
//! once however large something is.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::files;
use crate::mounts::{self, Mount};
use crate::names::{from_text, to_text};
use crate::{now_ms, random};

pub const NAME: &str = ".evuios-trash";
const NOTE: &str = "info.json";
/// Beside the note, so that something of the same name does not matter.
const INSIDE: &str = "it";
const DAYS: i64 = 30;

#[derive(Serialize, Deserialize)]
struct Note {
    from: String,
    at: i64,
}

/// Where things from `p` go. `None`: nothing can be kept there, and in the memory of the car it would only
/// take up room.
pub fn root(all: &[Mount], p: &Path) -> Option<PathBuf> {
    let m = mounts::of(all, p).filter(|m| m.stays())?;
    let dir = m.at.join(NAME);
    (!p.starts_with(&dir) && mounts::cannot_write(if dir.is_dir() { &dir } else { &m.at }).is_none()).then_some(dir)
}

/// Returns the folder to give back when it is wanted again.
pub fn put(all: &[Mount], p: &Path) -> io::Result<PathBuf> {
    let (Some(root), Some(name)) = (root(all, p), p.file_name()) else { return Err(io::Error::other("这里没有回收站")) };
    let dir = root.join(format!("{}-{}", now_ms(), random()));
    // Whoever could not read it before cannot do so now.
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir.join(INSIDE))?;
    let note = Note { from: to_text(p), at: now_ms() };
    let done = fs::write(dir.join(NOTE), serde_json::to_vec(&note)?).and_then(|()| fs::rename(p, dir.join(INSIDE).join(name)));
    if done.is_err() {
        let _ = fs::remove_dir_all(&dir);
    }
    done.map(|()| dir)
}

/// Whether this is one of the folders that `put` makes, and not just anything.
pub fn is_kept(p: &Path) -> bool {
    p.parent().and_then(Path::file_name) == Some(OsStr::new(NAME)) && p.join(INSIDE).is_dir()
}

/// What is in one of them, and where it was.
pub fn inside(p: &Path) -> Option<(PathBuf, PathBuf)> {
    let note: Note = serde_json::from_slice(&fs::read(p.join(NOTE)).ok()?).ok()?;
    let it = fs::read_dir(p.join(INSIDE)).ok()?.flatten().next()?.path();
    Some((it, PathBuf::from(from_text(&note.from))))
}

fn roots(all: &[Mount]) -> Vec<PathBuf> {
    let mut seen = Vec::new();
    let mut new = |p: &PathBuf| fs::metadata(p).is_ok_and(|m| m.is_dir() && !seen.contains(&(m.dev(), m.ino())) && { seen.push((m.dev(), m.ino())); true });
    all.iter().filter(|m| m.stays()).map(|m| m.at.join(NAME)).filter(|p| new(p)).collect()
}

fn kept(root: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(root).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| is_kept(p))
}

pub fn list() -> Value {
    let all = mounts::all();
    let mut list: Vec<(i64, Value)> = Vec::new();
    for root in roots(&all) {
        for p in kept(&root) {
            let (Some((it, from)), Ok(note)) = (inside(&p), fs::read(p.join(NOTE))) else { continue };
            let (Ok(e), Ok(Note { at, .. })) = (files::entry(&it), serde_json::from_slice(&note)) else { continue };
            list.push((at, json!({"path": to_text(&p), "it": to_text(&it), "from": to_text(from.parent().unwrap_or(&from)), "at": at, "entry": e})));
        }
    }
    list.sort_by_key(|(at, _)| -at);
    json!({"days": DAYS, "kept": list.into_iter().map(|(_, v)| v).collect::<Vec<_>>()})
}

/// Once a day is enough, and only when somebody is here anyway.
pub fn tidy_sometimes() {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = now_ms();
    if (now - LAST.swap(now, Ordering::Relaxed)).abs() > 24 * 3600 * 1000 {
        std::thread::spawn(tidy);
    }
}

/// Deletes what has been there for long enough.
fn tidy() {
    let old = now_ms() - DAYS * 24 * 3600 * 1000;
    for root in roots(&mounts::all()) {
        for p in kept(&root) {
            // The car's clock can be wrong when it starts. Something from the future is not old.
            if fs::read(p.join(NOTE)).ok().and_then(|b| serde_json::from_slice::<Note>(&b).ok()).is_some_and(|n| n.at < old) {
                let _ = fs::remove_dir_all(&p);
            }
        }
        // Only when it is empty.
        let _ = fs::remove_dir(&root);
    }
}
