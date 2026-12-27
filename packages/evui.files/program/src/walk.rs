//! Goes through folders: to find something, or to see what takes up the room. Both say what they have as
//! they go, and stop when nobody listens any more.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::files;
use crate::names::to_text;
use crate::trash;

const MOST: usize = 1000;
const OFTEN: Duration = Duration::from_millis(250);
/// The system makes these up, and there is no end to them.
const MADE_UP: [&str; 3] = ["/proc", "/sys", "/dev"];

type Say<'a> = &'a mut dyn FnMut(Value) -> io::Result<()>;

fn is_made_up(p: &Path, start: &Path) -> bool {
    MADE_UP.iter().any(|m| p == Path::new(m) && !start.starts_with(m))
}

/// All words have to be in the name, in any order.
pub fn search(start: &Path, words: &str, say: Say) -> io::Result<()> {
    let words: Vec<String> = words.to_lowercase().split_whitespace().map(str::to_owned).collect();
    let (mut todo, mut found, mut last) = (vec![start.to_owned()], 0, Instant::now());
    // Those near the beginning first.
    let mut next = Vec::new();
    while !todo.is_empty() {
        for dir in todo.drain(..) {
            if last.elapsed() > OFTEN {
                last = Instant::now();
                say(json!({"now": to_text(&dir)}))?;
            }
            for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let (p, name) = (e.path(), to_text(e.file_name()));
                let lower = name.to_lowercase();
                if words.iter().all(|w| lower.contains(w))
                    && let Ok(entry) = files::entry(&p)
                {
                    say(json!({"found": entry, "in": to_text(&dir)}))?;
                    found += 1;
                    if found == MOST {
                        return say(json!({"done": true, "more": true}));
                    }
                }
                if e.file_type().is_ok_and(|t| t.is_dir()) && !is_made_up(&p, start) && name != trash::NAME {
                    next.push(p);
                }
            }
        }
        std::mem::swap(&mut todo, &mut next);
    }
    say(json!({"done": true, "more": false}))
}

/// How much is in each folder. Not in other drives that are mounted further in.
pub fn sizes(start: &Path, say: Say) -> io::Result<()> {
    let mut last = Instant::now();
    let all: Vec<PathBuf> = fs::read_dir(start)?.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    for top in all.iter().filter(|p| !is_made_up(p, start)) {
        let name = to_text(top.file_name().unwrap_or_default());
        let Ok(dev) = fs::symlink_metadata(top).map(|m| m.dev()) else { continue };
        let (mut size, mut files, mut todo) = (0u64, 0u64, vec![top.clone()]);
        while let Some(dir) = todo.pop() {
            for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let Ok(m) = e.metadata() else { continue };
                if m.is_dir() {
                    if m.dev() == dev && !is_made_up(&e.path(), start) {
                        todo.push(e.path());
                    }
                } else {
                    files += 1;
                    size += m.len();
                }
            }
            if last.elapsed() > OFTEN {
                last = Instant::now();
                say(json!({"name": name, "size": size, "files": files}))?;
            }
        }
        say(json!({"name": name, "size": size, "files": files, "sure": true}))?;
    }
    say(json!({"done": true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_and_measures() {
        let d = std::env::temp_dir().join(format!("evui-walk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a/深/b")).unwrap();
        for (p, n) in [("a/Sentry 1.mp4", 10), ("a/深/sentry.MP4", 200), ("a/深/b/x", 3000), ("top", 5)] {
            fs::write(d.join(p), vec![0; n]).unwrap();
        }
        std::os::unix::fs::symlink(&d, d.join("a/loop")).unwrap();
        let mut said = Vec::new();
        search(&d, " mp4 SENTRY", &mut |v| { said.push(v); Ok(()) }).unwrap();
        let names: Vec<_> = said.iter().filter_map(|v| v["found"]["name"].as_str()).collect();
        assert_eq!((names, said.last().unwrap()["done"] == true), (vec!["Sentry 1.mp4", "sentry.MP4"], true));
        let mut said = Vec::new();
        sizes(&d, &mut |v| { said.push(v); Ok(()) }).unwrap();
        let a = said.iter().find(|v| v["name"] == "a" && v["sure"] == true).unwrap();
        // The link itself counts as a file.
        assert_eq!(a["files"], 4);
        assert!(a["size"].as_u64().unwrap() >= 3210);
        // Nobody listens any more.
        assert!(search(&d, "mp4", &mut |_| Err(io::ErrorKind::BrokenPipe.into())).is_err());
        fs::remove_dir_all(&d).unwrap();
    }
}
