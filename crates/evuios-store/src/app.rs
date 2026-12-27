//! `data/<app_id>@<publisher>/`: `kv.json`, which is small because it is written anew each time, and
//! `files/`, as many and as large as there is room for in the car. A program of the app has the same folder
//! as its home, so whatever is in there may be something else by now, see [`folder`].
//!
//! [`folder`]: crate::folder

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use evpkg_spec::is_safe_rel_path;
use serde_json::Value;
use serde_json::value::{RawValue, to_raw_value};

use crate::durable::{Loaded, load_from};
use crate::folder::{FileIn, Folder, Listed, Writing, or_nothing};

pub const KV_QUOTA: u64 = 5 * 1024 * 1024;
pub const KV: &str = "kv.json";
pub const FILES: &str = "files";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    InvalidName,
    NotFound,
    /// A folder where a file should be, or the other way round.
    InTheWay,
    Full { quota: u64 },
    /// The car itself has none left.
    NoSpace,
    /// Both copies are unreadable. Overwriting would destroy what could still be rescued.
    Damaged,
    Io(String),
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        use io::ErrorKind as K;
        match e.kind() {
            K::NotFound => Self::NotFound,
            K::InvalidInput | K::InvalidFilename => Self::InvalidName,
            K::NotADirectory | K::IsADirectory | K::DirectoryNotEmpty => Self::InTheWay,
            K::StorageFull | K::QuotaExceeded => Self::NoSpace,
            _ => Self::Io(e.to_string()),
        }
    }
}

/// Opened per call; the caller serialises calls of one app.
pub struct AppStore {
    dir: PathBuf,
}

/// Each as it is written in the file. It is only looked into when somebody wants to have it.
type Kv = BTreeMap<String, Box<RawValue>>;

/// `"key":value,`
fn length(key: &str, value: &RawValue) -> u64 {
    (serde_json::to_string(key).map_or(0, |k| k.len()) + value.get().len() + 2) as u64
}

/// Of the whole file.
fn length_of(kv: &Kv) -> u64 {
    (kv.iter().map(|(k, v)| length(k, v)).sum::<u64>() + 1).max(2)
}

/// `None` when there is no such folder.
fn existing(dir: &Path) -> io::Result<Option<Folder>> {
    match Folder::open(dir).map_err(or_nothing) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        r => r.map(Some),
    }
}

impl AppStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn folder(&self) -> Result<Folder, StoreError> {
        fs::create_dir_all(&self.dir)?;
        Ok(Folder::open(&self.dir)?)
    }

    fn kv(&self) -> Result<Kv, StoreError> {
        let Some(dir) = existing(&self.dir)? else { return Ok(Kv::new()) };
        // With more in it than EvuiOS ever writes it is not the same file any more.
        let read = |more: &str| match dir.read(&format!("{KV}{more}"), 2 * KV_QUOTA) {
            Err(e) if e.kind() == io::ErrorKind::FileTooLarge => Ok(Vec::new()),
            r => r,
        };
        match load_from(read) {
            Loaded::Ok(v) | Loaded::FromBackup(v) => Ok(v),
            Loaded::Missing => Ok(Kv::new()),
            Loaded::Damaged => Err(StoreError::Damaged),
        }
    }

    pub fn get(&self, key: &str) -> Result<Value, StoreError> {
        self.kv()?.remove(key).map_or(Ok(Value::Null), |v| serde_json::from_str(v.get()).map_err(|_| StoreError::Damaged))
    }

    pub fn set(&self, key: &str, value: Value) -> Result<(), StoreError> {
        self.change(vec![(key.to_owned(), Some(value))]).remove(0)
    }

    pub fn delete(&self, key: &str) -> Result<(), StoreError> {
        self.change(vec![(key.to_owned(), None)]).remove(0)
    }

    /// Several changes one after the other, which cost no more than one: the file is written once. `None`
    /// takes a value away. Each has its own answer, and one that is refused does not keep the others out.
    pub fn change(&self, changes: Vec<(String, Option<Value>)>) -> Vec<Result<(), StoreError>> {
        let mut kv = match self.kv() {
            Ok(kv) => kv,
            Err(e) => return changes.iter().map(|_| Err(e.clone())).collect(),
        };
        let (mut size, mut changed) = (length_of(&kv), false);
        let mut one = |key: String, value: Option<Value>| {
            let before = kv.get(&key).map_or(0, |v| length(&key, v));
            let Some(value) = value else {
                changed |= kv.remove(&key).is_some();
                size -= before;
                return Ok(());
            };
            if key.is_empty() || key.len() > 256 || key.chars().any(char::is_control) {
                return Err(StoreError::InvalidName);
            }
            // Without line breaks, or something small that is nested deeply would take a hundred times its size.
            let value = to_raw_value(&value).map_err(io::Error::other)?;
            let after = size - before + length(&key, &value);
            if after > KV_QUOTA && after > size {
                return Err(StoreError::Full { quota: KV_QUOTA });
            }
            (size, changed) = (after, true);
            kv.insert(key, value);
            Ok(())
        };
        let mut answers: Vec<_> = changes.into_iter().map(|(k, v)| one(k, v)).collect();
        if changed && let Err(e) = self.save(&kv) {
            answers.iter_mut().filter(|a| a.is_ok()).for_each(|a| *a = Err(e.clone()));
        }
        answers
    }

    fn save(&self, kv: &Kv) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(kv).map_err(io::Error::other)?;
        Ok(self.folder()?.write(KV, &bytes, true)?)
    }

    pub fn list(&self, prefix: &str) -> Result<(Vec<String>, u64), StoreError> {
        let kv = self.kv()?;
        let used = length_of(&kv);
        Ok((kv.into_keys().filter(|k| k.starts_with(prefix)).collect(), used))
    }

    fn file(&self, rel: &str) -> Result<FileIn, StoreError> {
        is_safe_rel_path(rel).then(|| FileIn::new(self.dir.join(FILES), rel)).ok_or(StoreError::InvalidName)
    }

    /// Where the files are, to look for `rel` there.
    fn files(&self, rel: &str) -> Result<Folder, StoreError> {
        self.file(rel)?;
        existing(&self.dir.join(FILES))?.ok_or(StoreError::NotFound)
    }

    /// The same for something new, so it is made if there is none.
    fn files_for(&self, rel: &str) -> Result<Folder, StoreError> {
        self.file(rel)?;
        Ok(self.folder()?.inner(FILES)?)
    }

    /// For handing out a file of the app piece by piece, and its size now.
    pub fn existing_file(&self, rel: &str) -> Result<(FileIn, u64), StoreError> {
        let f = self.file(rel)?;
        let size = f.open()?.metadata()?.len();
        Ok((f, size))
    }

    /// At most so many bytes from there on, and how long all of it is.
    pub fn read_file(&self, rel: &str, from: u64, most: u64) -> Result<(Vec<u8>, u64), StoreError> {
        Ok(self.files(rel)?.read_part(rel, from, most)?)
    }

    /// Returns how long it is now.
    pub fn write_file(&self, rel: &str, bytes: &[u8], append: bool) -> Result<u64, StoreError> {
        let all = self.files_for(rel)?;
        if append {
            return Ok(all.append(rel, bytes)?);
        }
        // They may be large; one copy is enough.
        all.write(rel, bytes, false)?;
        Ok(bytes.len() as u64)
    }

    /// For something that comes piece by piece and counts only when all of it is here.
    pub fn start_file(&self, rel: &str) -> Result<Writing, StoreError> {
        Ok(self.files_for(rel)?.start(rel)?)
    }

    /// See [`Folder::go_on`].
    pub fn go_on_with_file(&self, rel: &str, anew: bool) -> Result<Writing, StoreError> {
        Ok(self.files_for(rel)?.go_on(rel, anew)?)
    }

    /// See [`Folder::take_in`].
    pub fn take_in(&self, rel: &str, from: &Path) -> Result<(), StoreError> {
        Ok(self.files_for(rel)?.take_in(rel, from)?)
    }

    /// A file or a whole folder.
    pub fn move_file(&self, from: &str, to: &str) -> Result<(), StoreError> {
        self.file(to)?;
        Ok(self.files(from)?.move_to(from, to)?)
    }

    /// A file or a whole folder. It is no error when there is none.
    pub fn delete_file(&self, rel: &str) -> Result<(), StoreError> {
        match self.files(rel).and_then(|f| Ok(f.remove(rel)?)) {
            Err(StoreError::NotFound) => Ok(()),
            r => r,
        }
    }

    /// Those whose way begins like that, and the size of all of them.
    pub fn list_files(&self, prefix: &str) -> Result<(Vec<Listed>, u64), StoreError> {
        let mut all = existing(&self.dir.join(FILES))?.map(|f| f.list()).unwrap_or_default();
        all.sort();
        let used = all.iter().map(|l| l.size).sum();
        all.retain(|l| l.rel.starts_with(prefix));
        Ok((all, used))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durable::test_dir;
    use serde_json::json;

    #[test]
    fn values_and_files_survive() {
        let dir = test_dir("app");
        let s = AppStore::new(dir.clone());
        assert_eq!(s.get("a").unwrap(), Value::Null);
        s.set("a", json!({"n": 1})).unwrap();
        s.set("b/1", json!(2)).unwrap();
        let again = AppStore::new(dir.clone());
        assert_eq!(again.get("a").unwrap(), json!({"n": 1}));
        assert_eq!(again.list("b/").unwrap().0, ["b/1"]);
        again.delete("a").unwrap();
        assert_eq!(s.get("a").unwrap(), Value::Null);
        assert_eq!(s.set("big", json!("x".repeat(KV_QUOTA as usize))), Err(StoreError::Full { quota: KV_QUOTA }));
        assert_eq!(s.get("b/1").unwrap(), json!(2), "a refused write changes nothing");
        // Several at once: each is judged by itself, and together they are one more version of the file.
        let half = json!("x".repeat(KV_QUOTA as usize / 2));
        let many = vec![("p", Some(half.clone())), ("", Some(json!(1))), ("q", Some(half.clone())), ("b/1", None), ("none", None), ("p", Some(json!("ä\"")))];
        let answers = s.change(many.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
        assert_eq!(answers, [Ok(()), Err(StoreError::InvalidName), Err(StoreError::Full { quota: KV_QUOTA }), Ok(()), Ok(()), Ok(())]);
        let (keys, used) = s.list("").unwrap();
        assert_eq!((keys.as_slice(), used), (&["p".to_owned()][..], fs::metadata(dir.join(KV)).unwrap().len()));
        assert_eq!(s.get("p").unwrap(), json!("ä\""));
        assert_eq!(fs::read_to_string(dir.join("kv.json.bak")).unwrap(), r#"{"b/1":2}"#);

        assert_eq!(s.write_file("log/a.csv", b"1\n", true).unwrap(), 2);
        assert_eq!(s.write_file("log/a.csv", b"2\n", true).unwrap(), 4);
        assert_eq!(s.read_file("log/a.csv", 0, 100).unwrap(), (b"1\n2\n".to_vec(), 4));
        assert_eq!(s.read_file("log/a.csv", 2, 1).unwrap(), (b"2".to_vec(), 4));
        // As much as anybody wants to keep.
        let large = vec![0u8; 60 * 1024 * 1024];
        s.write_file("x.bin", &large, false).unwrap();
        let (list, used) = s.list_files("log").unwrap();
        assert_eq!((list.iter().map(|l| (l.rel.as_str(), l.size)).collect::<Vec<_>>(), used), (vec![("log/a.csv", 4)], 4 + large.len() as u64));
        for bad in ["../kv.json", "/etc/passwd", "", "a/../b"] {
            assert_eq!(s.read_file(bad, 0, 9), Err(StoreError::InvalidName));
            assert_eq!((s.move_file(bad, "y"), s.move_file("x.bin", bad), s.delete_file(bad)), (Err(StoreError::InvalidName), Err(StoreError::InvalidName), Err(StoreError::InvalidName)));
            assert!(matches!((s.start_file(bad), s.go_on_with_file(bad, false)), (Err(StoreError::InvalidName), Err(StoreError::InvalidName))));
        }
        s.move_file("x.bin", "big/x.bin").unwrap();
        assert_eq!(s.read_file("x.bin", 0, 9), Err(StoreError::NotFound));
        // What is a folder cannot become a file, nor the other way round.
        for wrong in ["big", "big/x.bin/y"] {
            assert_eq!((s.write_file(wrong, b"x", false), s.write_file(wrong, b"x", true)), (Err(StoreError::InTheWay), Err(StoreError::InTheWay)), "{wrong}");
            assert_eq!(s.start_file(wrong).err(), Some(StoreError::InTheWay), "{wrong}");
        }
        s.delete_file("big").unwrap();
        s.delete_file("big").unwrap();
        assert_eq!(s.list_files("").unwrap().1, 4);

        for f in ["kv.json", "kv.json.bak"] {
            fs::write(dir.join(f), "{").unwrap();
        }
        assert_eq!(s.set("a", json!(1)), Err(StoreError::Damaged));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_a_program_does_to_its_own_folder_stays_there() {
        use std::os::unix::fs::symlink;
        let dir = test_dir("own");
        let (own, other) = (dir.join("own"), dir.join("other"));
        AppStore::new(other.clone()).set("a", json!("secret")).unwrap();
        AppStore::new(other.clone()).write_file("a", b"secret", false).unwrap();
        fs::create_dir_all(&own).unwrap();
        let s = AppStore::new(own.clone());
        symlink(other.join("kv.json"), own.join("kv.json")).unwrap();
        symlink(other.join("files"), own.join("files")).unwrap();
        assert_eq!((s.get("a").unwrap(), s.list_files("").unwrap()), (Value::Null, (vec![], 0)));
        assert_eq!((s.read_file("a", 0, 9).map(|_| ()), s.existing_file("a").map(|_| ()), s.delete_file("a")), (Err(StoreError::NotFound), Err(StoreError::NotFound), Ok(())));
        assert!(s.write_file("a", b"mine", false).is_err() && s.write_file("a", b"mine", true).is_err());
        // Its values are its own again, and those of the other app are untouched.
        s.set("a", json!("mine")).unwrap();
        assert_eq!((s.get("a").unwrap(), AppStore::new(other.clone()).get("a").unwrap()), (json!("mine"), json!("secret")));
        assert_eq!(AppStore::new(other.clone()).read_file("a", 0, 9).unwrap().0, b"secret");

        // Files that are too long to be read at once do not take the memory of the car.
        fs::remove_file(own.join("files")).unwrap();
        s.write_file("long", b"x", false).unwrap();
        fs::File::options().write(true).open(own.join("files/long")).unwrap().set_len(1 << 40).unwrap();
        assert_eq!(s.read_file("long", 0, 2).unwrap(), (b"x\0".to_vec(), 1 << 40));
        assert_eq!(s.existing_file("long").unwrap().1, 1 << 40);
        fs::remove_file(own.join("files/long")).unwrap();
        for f in ["kv.json", "kv.json.bak"] {
            fs::File::create(own.join(f)).unwrap().set_len(1 << 40).unwrap();
        }
        assert_eq!(s.get("a"), Err(StoreError::Damaged));

        // Neither does something that is nested deeply take more room than it is allowed to.
        let deep = (0..100).fold(json!(vec![0; 10_000]), |v, _| json!([v]));
        for f in ["kv.json", "kv.json.bak"] {
            fs::remove_file(own.join(f)).unwrap();
        }
        s.set("deep", deep.clone()).unwrap();
        assert!(fs::metadata(own.join("kv.json")).unwrap().len() < 30_000 && s.get("deep").unwrap() == deep);
        fs::remove_dir_all(dir).unwrap();
    }
}
