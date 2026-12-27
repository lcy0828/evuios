//! Files that survive a power cut, and what each app has stored.

pub mod app;
pub mod durable;
pub mod folder;
pub mod incoming;

pub use app::{AppStore, StoreError};
pub use durable::{Loaded, load_json, save_json, write_durable};
pub use folder::{FileIn, Folder, Listed, Note, PART, Writing, remove_tree};
pub use incoming::{Draft, Received, Receiving};

/// Everything in there that is not a folder, in order. For what is ours: names that are not text are not found again.
pub fn files_below(dir: &std::path::Path) -> std::io::Result<Vec<String>> {
    fn walk(dir: &std::path::Path, before: &str, out: &mut Vec<String>) -> std::io::Result<()> {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            let name = format!("{before}{}", e.file_name().to_string_lossy());
            if e.file_type()?.is_dir() { walk(&e.path(), &format!("{name}/"), out)? } else { out.push(name) }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    out.sort();
    Ok(out)
}

/// Bytes used by a folder, without following links.
#[must_use]
pub fn folder_size(dir: &std::path::Path) -> u64 {
    Folder::open(dir).map_or(0, |f| f.size())
}
