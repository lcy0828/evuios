//! What apps changed on the car and what it was before, so every change can be undone.
//!
//! An entry is saved before the car hears about it and removed only after the car confirmed the
//! undo. A crash or power cut in between leaves work to finish, never a forgotten change.

use std::collections::BTreeMap;
use std::path::PathBuf;

use evuios_store::{Loaded, load_json, save_json};
use serde::{Deserialize, Serialize};

/// The complete list. `qtcar-bridge/evuios_hub_view.cpp` checks the same list again inside the car.
pub const WRITABLE_SIGNALS: &[(&str, &[&str])] = &[("GUI_otaBlocked", &["true", "false"])];

pub fn is_writable(key: &str, value: &str) -> bool {
    WRITABLE_SIGNALS.iter().any(|(k, values)| *k == key && values.contains(&value))
}

pub fn is_writable_key(key: &str) -> bool {
    WRITABLE_SIGNALS.iter().any(|(k, _)| *k == key)
}

/// Safe fallback original value for well-known writable settings when the car reported `<invalid>`
/// or uninitialized state prior to our first confirmed write (so `release_key` still restores `"false"`).
fn default_original_for(key: &str, applied: &str) -> Option<String> {
    match key {
        "GUI_otaBlocked" if applied == "true" => Some("false".into()),
        _ => None,
    }
}

fn clean_original(value: Option<String>) -> Option<String> {
    value.filter(|v| !matches!(v.as_str(), "" | "<invalid>" | "@invalid" | "<redacted>"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub owner: String,
    /// Unknown until the car reports it.
    #[serde(default)]
    pub original: Option<String>,
    /// True once the first accepted write has settled whether an original value was readable.
    #[serde(default)]
    pub settled: bool,
    pub applied: String,
    /// The owner is gone; the original value has to go back as soon as the car listens.
    #[serde(default)]
    pub restoring: bool,
}

pub struct Ledger {
    path: PathBuf,
    entries: BTreeMap<String, LedgerEntry>,
    /// The file and its backup were unreadable at startup: something may still be changed on the car.
    pub damaged: bool,
}

impl Ledger {
    pub fn open(path: PathBuf) -> Self {
        let loaded = load_json(&path);
        let damaged = matches!(loaded, Loaded::Damaged);
        let mut entries: BTreeMap<String, LedgerEntry> = loaded.value().unwrap_or_default();
        for e in entries.values_mut() {
            e.original = clean_original(e.original.take());
            if e.original.is_some() {
                e.settled = true;
            }
        }
        entries.retain(|_, e| !(e.restoring && e.original.is_none()));
        Self { path, entries, damaged }
    }

    fn save(&self) -> bool {
        save_json(&self.path, &self.entries).inspect_err(|e| tracing::error!(%e, "vehicle ledger not saved")).is_ok()
    }

    pub fn entries(&self) -> &BTreeMap<String, LedgerEntry> {
        &self.entries
    }

    /// Reserve `key` for `owner`. Fails when another app holds it or the entry cannot be saved.
    pub fn begin(&mut self, owner: &str, key: &str, value: &str) -> Result<(), String> {
        let before = self.entries.get(key).cloned();
        if let Some(e) = &before
            && e.owner != owner
            && !e.restoring
        {
            return Err(e.owner.clone());
        }
        let original = before.as_ref().and_then(|e| e.original.clone());
        let settled = before.as_ref().is_some_and(|e| e.settled || e.original.is_some());
        self.entries.insert(key.into(), LedgerEntry { owner: owner.into(), original, settled, applied: value.into(), restoring: false });
        if self.save() {
            return Ok(());
        }
        match before {
            Some(e) => self.entries.insert(key.into(), e),
            None => self.entries.remove(key),
        };
        Err("storage".into())
    }

    /// The car accepted a write. `previous` is what it held before.
    pub fn accepted(&mut self, key: &str, previous: Option<String>, was_restore: bool) {
        let Some(e) = self.entries.get_mut(key) else { return };
        if was_restore {
            if e.restoring {
                self.entries.remove(key);
            }
        } else if !e.settled && e.original.is_none() {
            // Only the first report counts; later ones describe our own write.
            e.original = clean_original(previous).or_else(|| default_original_for(key, &e.applied));
            e.settled = true;
        } else {
            return;
        }
        self.save();
    }

    /// The car refused. If nothing ever reached it there is nothing to undo.
    pub fn refused(&mut self, key: &str, was_restore: bool) {
        if !was_restore && self.entries.get(key).is_some_and(|e| !e.settled && e.original.is_none()) {
            self.entries.remove(key);
            self.save();
        }
    }

    /// Mark one specific signal key for undoing regardless of who holds it.
    pub fn release_key(&mut self, key: &str) -> Option<(String, String)> {
        let orig = {
            let e = self.entries.get_mut(key)?;
            e.restoring = true;
            clean_original(e.original.clone())
        };
        if orig.is_none() {
            self.entries.remove(key);
        }
        self.save();
        orig.map(|v| (key.to_owned(), v))
    }

    /// Mark everything `owner` changed for undoing; returns only this owner's restores to send.
    pub fn release(&mut self, owner: &str) -> Vec<(String, String)> {
        for e in self.entries.values_mut().filter(|e| e.owner == owner) {
            e.restoring = true;
        }
        // Without an original value the car never reported a successful write.
        self.entries.retain(|_, e| !(e.restoring && e.original.is_none()));
        self.save();
        self.entries
            .iter()
            .filter(|(_, e)| e.owner == owner && e.restoring)
            .filter_map(|(k, e)| Some((k.clone(), e.original.clone()?)))
            .collect()
    }

    /// Mark every tracked change across all owners for undoing once and return each restore once.
    pub fn release_all(&mut self) -> Vec<(String, String)> {
        for e in self.entries.values_mut() {
            e.restoring = true;
        }
        self.entries.retain(|_, e| !(e.restoring && e.original.is_none()));
        self.save();
        self.restores()
    }

    pub fn restores(&self) -> Vec<(String, String)> {
        self.entries
            .iter()
            .filter(|(_, e)| e.restoring)
            .filter_map(|(k, e)| Some((k.clone(), clean_original(e.original.clone())?)))
            .collect()
    }

    pub fn active(&self) -> Vec<(String, String)> {
        self.entries.iter().filter(|(_, e)| !e.restoring).map(|(k, e)| (k.clone(), e.applied.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_original_value_is_kept_until_the_car_confirms_the_undo() {
        let dir = std::env::temp_dir().join(format!("evuios-ledger-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("vehicle-ledger.json");
        let mut l = Ledger::open(path.clone());
        l.begin("a.x", "K", "true").unwrap();
        assert_eq!(l.begin("b.y", "K", "true"), Err("a.x".into()));
        l.accepted("K", Some("false".into()), false);
        l.begin("a.x", "K", "true").unwrap();
        l.accepted("K", Some("true".into()), false);
        assert_eq!(l.release("a.x"), [("K".to_owned(), "false".to_owned())]);

        // Restart before the car answered: the undo is still pending, and another app may take over.
        let mut l = Ledger::open(path.clone());
        assert_eq!(l.restores().len(), 1);
        l.begin("b.y", "K", "true").unwrap();
        assert_eq!(l.entries()["K"].original.as_deref(), Some("false"));
        l.release("b.y");
        l.refused("K", true);
        assert_eq!(l.restores().len(), 1, "a refused undo is tried again");
        l.accepted("K", None, true);
        assert!(Ledger::open(path.clone()).entries().is_empty());

        let mut l = Ledger::open(path.clone());
        l.begin("a.x", "K", "true").unwrap();
        l.refused("K", false);
        assert!(l.entries().is_empty(), "nothing to undo when the first write was refused");
        for p in [path.clone(), path.with_file_name("vehicle-ledger.json.bak")] {
            std::fs::write(p, "{").unwrap();
        }
        assert!(Ledger::open(path).damaged);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_original_is_ignored_and_release_key_leaves_other_owners_intact() {
        let dir = std::env::temp_dir().join(format!("evuios-ledger-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("vehicle-ledger.json");
        let mut l = Ledger::open(path);
        l.begin("evuios:mode", "GUI_factoryMode", "true").unwrap();
        // First readback was `<invalid>` -> settled with `original = None`.
        l.accepted("GUI_factoryMode", Some("<invalid>".into()), false);
        assert_eq!(l.entries()["GUI_factoryMode"].original, None);
        assert!(l.entries()["GUI_factoryMode"].settled);
        // Second write must NOT record our own first write `"true"` as `original`!
        l.begin("evuios:mode", "GUI_factoryMode", "false").unwrap();
        l.accepted("GUI_factoryMode", Some("true".into()), false);
        assert_eq!(l.entries()["GUI_factoryMode"].original, None);

        // `release_key` only releases `GUI_otaBlocked` without clobbering `evuios:mode`.
        l.begin("evuios", "GUI_otaBlocked", "true").unwrap();
        l.accepted("GUI_otaBlocked", Some("false".into()), false);
        assert_eq!(l.release_key("GUI_otaBlocked"), Some(("GUI_otaBlocked".into(), "false".into())));
        assert!(!l.entries()["GUI_factoryMode"].restoring);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_plugin_in_the_car_has_the_same_list() {
        let cpp = include_str!("../../../qtcar-bridge/evuios_hub_view.cpp");
        let table = cpp.split("kWritableSignals[] = {").nth(1).and_then(|s| s.split("};").next()).expect("kWritableSignals");
        let cpp_keys: Vec<&str> = table.split('"').skip(1).step_by(2).collect();
        assert_eq!(cpp_keys, WRITABLE_SIGNALS.iter().map(|(k, _)| *k).collect::<Vec<_>>());
        assert!(!is_writable("VAPI_doorLockCommand", "Unlock") && !is_writable("GUI_otaBlocked", "maybe"));
    }
}
