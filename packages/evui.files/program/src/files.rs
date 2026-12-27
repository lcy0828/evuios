//! What is in a folder, and what is known about one thing.

use std::collections::BTreeMap;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};

use crate::fail::{Fail, say};
use crate::mounts;
use crate::names::{self, follow, to_text};
use crate::{part, random, trash};

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub kind: &'static str,
    pub size: u64,
    pub at: i64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// What a link says. Everything else is about the thing it leads to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// It leads nowhere.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lost: bool,
}

pub fn kind(m: &Metadata) -> &'static str {
    let t = m.file_type();
    match () {
        () if t.is_dir() => "dir",
        () if t.is_file() => "file",
        () if t.is_symlink() => "link",
        () if t.is_fifo() => "pipe",
        () if t.is_socket() => "socket",
        () => "device",
    }
}

pub fn at_ms(m: &Metadata) -> i64 {
    m.mtime() * 1000 + m.mtime_nsec() / 1_000_000
}

pub fn entry(p: &Path) -> io::Result<Entry> {
    let own = fs::symlink_metadata(p)?;
    let (m, to, lost) = if own.is_symlink() {
        let to = fs::read_link(p).map(to_text).unwrap_or_default();
        match fs::metadata(follow(p.to_owned())) {
            Ok(m) => (m, Some(to), false),
            Err(_) => (own, Some(to), true),
        }
    } else {
        (own, None, false)
    };
    let name = p.file_name().map_or("/".into(), to_text);
    Ok(Entry { name, kind: kind(&m), size: m.len(), at: at_ms(&m), mode: m.mode() & 0o7777, uid: m.uid(), gid: m.gid(), to, lost })
}

/// `/etc/passwd` and `/etc/group` have the number in the same place.
fn who(file: &str, ids: impl Iterator<Item = u32>) -> BTreeMap<u32, String> {
    let text = fs::read_to_string(file).unwrap_or_default();
    let known: BTreeMap<u32, &str> = text.lines().filter_map(|l| { let w: Vec<&str> = l.split(':').collect(); Some((w.get(2)?.parse().ok()?, *w.first()?)) }).collect();
    ids.filter_map(|i| Some((i, (*known.get(&i)?).to_owned()))).collect()
}

/// What a folder is like. It is no longer the same once something has come or gone.
pub fn mark(p: &Path) -> Option<String> {
    fs::metadata(p).ok().map(|m| format!("{}-{}-{}-{}", m.dev(), m.ino(), m.mtime(), m.mtime_nsec()))
}

pub fn list(p: &Path) -> Result<Value, Fail> {
    // Before it is read, so that whatever comes meanwhile makes a difference.
    let mark = mark(p);
    let mut all = Vec::new();
    for e in fs::read_dir(p)? {
        // Something can go away while it is being listed.
        if let Ok(e) = e.and_then(|e| entry(&e.path())) {
            all.push(e);
        }
    }
    let table = mounts::all();
    let space = mounts::space(p);
    Ok(json!({
        "path": to_text(p), "mark": mark,
        "locked": mounts::cannot_write(p).map(|e| say(&e)),
        "total": space.as_ref().map(|s| s.total), "free": space.as_ref().map(|s| s.free),
        "mount": mounts::of(&table, p).map(|m| to_text(&m.at)),
        "trash": trash::root(&table, &p.join("x")).is_some(),
        "users": who("/etc/passwd", all.iter().map(|e| e.uid)), "groups": who("/etc/group", all.iter().map(|e| e.gid)),
        "entries": all,
    }))
}

pub fn info(p: &Path) -> Result<Value, Fail> {
    let e = entry(p)?;
    let real = fs::canonicalize(p).ok().filter(|r| r != p).map(to_text);
    Ok(json!({
        "path": to_text(p), "real": real,
        "locked": mounts::cannot_write(&follow(p.to_owned())).map(|e| say(&e)),
        "users": who("/etc/passwd", [e.uid].into_iter()), "groups": who("/etc/group", [e.gid].into_iter()),
        "entry": e,
    }))
}

pub fn rename(from: &Path, to: &Path) -> Result<(), Fail> {
    if !names::is_taken(to) {
        return Ok(fs::rename(from, to)?);
    }
    // On the drives of phones and computers `a` and `A` are the same file, and the system does nothing
    // when one is to become the other. By way of another name it does.
    let which = |p: &Path| fs::symlink_metadata(p).map(|m| (m.dev(), m.ino())).ok();
    let lower = |p: &Path| p.file_name().map(|n| to_text(n).to_lowercase());
    if which(from) != which(to) || lower(from) != lower(to) {
        return Err(Fail::new(409, "exists", format!("这里已经有“{}”了", to.file_name().map(to_text).unwrap_or_default())));
    }
    let aside = from.with_file_name(format!("{}{}", part::PREFIX, random()));
    fs::rename(from, &aside)?;
    fs::rename(&aside, to).inspect_err(|_| drop(fs::rename(&aside, from)))?;
    Ok(())
}

pub fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode & 0o7777))
}
