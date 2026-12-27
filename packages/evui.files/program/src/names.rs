//! File names are bytes and JSON is text. A byte that is not part of any UTF-8 goes to a corner of the
//! private use area and comes back from there, so whatever is on a drive can be opened and renamed.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use crate::fail::Fail;

const CORNER: u32 = 0x10_FF00;
/// The systems of the car and of most drives agree on this.
const LONGEST: usize = 255;

pub fn to_text(name: impl AsRef<OsStr>) -> String {
    let mut all = String::new();
    for part in name.as_ref().as_bytes().utf8_chunks() {
        all.push_str(part.valid());
        all.extend(part.invalid().iter().filter_map(|b| char::from_u32(CORNER + u32::from(*b))));
    }
    all
}

pub fn from_text(text: &str) -> OsString {
    let mut all = Vec::with_capacity(text.len());
    for c in text.chars() {
        match u32::from(c).checked_sub(CORNER) {
            Some(b @ 0x80..=0xFF) => all.push(b as u8),
            _ => all.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    OsString::from_vec(all)
}

/// An absolute path as somebody may have typed it: `~`, `.` and `..` are understood.
pub fn path(text: &str, home: &Path) -> Result<PathBuf, Fail> {
    let text = text.trim_start();
    let raw = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => home.join(from_text(rest.trim_start_matches('/'))),
        _ => PathBuf::from(from_text(text)),
    };
    if !raw.is_absolute() || raw.as_os_str().as_bytes().contains(&0) {
        return Err(Fail::bad("路径要从 / 开始写"));
    }
    let mut all = PathBuf::from("/");
    for c in raw.components() {
        match c {
            Component::Normal(n) => all.push(n),
            Component::ParentDir => drop(all.pop()),
            _ => {}
        }
    }
    Ok(all)
}

/// What a link leads to, where the system does not follow it itself: most disks of the car are mounted that
/// way. Everything else stays as it is.
pub fn follow(p: PathBuf) -> PathBuf {
    if fs::metadata(&p).is_ok() { p } else { fs::canonicalize(&p).unwrap_or(p) }
}

/// The same for all but the last part, for whatever is done to the thing itself.
pub fn reach(p: PathBuf) -> PathBuf {
    match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) => follow(dir.to_owned()).join(name),
        _ => p,
    }
}

/// Where it really is, for whatever is done to the thing a link leads to.
pub fn real(text: &str, home: &Path) -> Result<PathBuf, Fail> {
    path(text, home).map(reach).map(follow)
}

/// Something the owner wants a file to be called.
pub fn new_name(text: &str) -> Result<OsString, Fail> {
    let name = from_text(text.trim());
    match name.as_bytes() {
        b"" => Err(Fail::bad("请写一个名字")),
        b"." | b".." => Err(Fail::bad("不能叫这个名字")),
        b if b.contains(&b'/') || b.contains(&0) => Err(Fail::bad("名字里不能有 /")),
        b if b.len() > LONGEST => Err(Fail::bad("名字太长，最多 85 个汉字")),
        _ => Ok(name),
    }
}

/// `照片.tar.gz` is `照片` and `.tar.gz`.
fn split(name: &OsStr) -> (&[u8], &[u8]) {
    let b = name.as_bytes();
    let dot = |b: &[u8]| b.iter().rposition(|c| *c == b'.').filter(|i| *i > 0);
    let Some(at) = dot(b) else { return (b, b"") };
    let at = dot(&b[..at]).filter(|i| b[*i..].eq_ignore_ascii_case(b".tar.gz")).unwrap_or(at);
    b.split_at(at)
}

/// Whether anything is called that, also a link that leads nowhere.
pub fn is_taken(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// The name itself, or the first of `名字 (2)`, `名字 (3)`… that nothing has.
pub fn free(dir: &Path, name: &OsStr, is_dir: bool) -> PathBuf {
    let own = dir.join(name);
    if !is_taken(&own) {
        return own;
    }
    let (stem, end) = if is_dir { (name.as_bytes(), &b""[..]) } else { split(name) };
    for n in 2.. {
        let count = format!(" ({n})").into_bytes();
        let mut stem = stem.to_vec();
        while stem.len() + count.len() + end.len() > LONGEST {
            stem.pop();
        }
        // Not in the middle of a character.
        while std::str::from_utf8(&stem).is_err_and(|e| e.error_len().is_none()) {
            stem.pop();
        }
        let p = dir.join(OsString::from_vec([&stem, &count[..], end].concat()));
        if !is_taken(&p) {
            return p;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_name_comes_back() {
        for b in [&b"plain.txt"[..], "照片 1.jpg".as_bytes(), b"\xC4\xE3\xBA\xC3.txt", b"a\xFFb\x80", b"\xE4\xBD"] {
            let text = to_text(OsStr::from_bytes(b));
            assert_eq!(from_text(&text).as_bytes(), b, "{text:?}");
        }
        assert_eq!(to_text("照片"), "照片");
    }

    #[test]
    fn typed_paths() {
        let p = |t: &str| path(t, Path::new("/home/me")).map(|p| p.display().to_string()).unwrap_or_default();
        assert_eq!([p("/a//b/./c/"), p("/a/../../b"), p("~/x"), p("~"), p("/"), p(" /tmp")], ["/a/b/c", "/b", "/home/me/x", "/home/me", "/", "/tmp"]);
        assert_eq!([p("a/b"), p(""), p("~you/x"), p("/a\0b")], [""; 4]);
        assert!(["", " ", ".", "..", "a/b", &"长".repeat(86)].iter().all(|n| new_name(n).is_err()));
        assert_eq!(new_name(" 新的 文件.txt ").unwrap(), "新的 文件.txt");
    }

    #[test]
    fn a_free_name_keeps_its_ending() {
        let dir = std::env::temp_dir().join(format!("evui-names-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let named = |n: &str, d| free(&dir, OsStr::new(n), d).file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(named("a.txt", false), "a.txt");
        for n in ["a.txt", "a (2).txt", "b.tar.gz", ".profile", "v1.2"] {
            fs::write(dir.join(n), "").unwrap();
        }
        std::os::unix::fs::symlink("nowhere", dir.join("link")).unwrap();
        let long = format!("{}.txt", "长".repeat(83));
        fs::write(dir.join(&long), "").unwrap();
        assert_eq!([named("a.txt", false), named("b.tar.gz", false), named(".profile", false), named("v1.2", true), named("link", false)], ["a (3).txt", "b (2).tar.gz", ".profile (2)", "v1.2 (2)", "link (2)"]);
        let other = named(&long, false);
        assert!(other.len() <= 255 && other.ends_with(" (2).txt") && other != long, "{other}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
