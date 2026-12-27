//! Software sources. The whole index is signed; its key is remembered the first time and its serial
//! number may only grow, so nobody on the way can add, hide or bring back a version.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use evpkg_spec::{CarTable, Manifest, PlatformRelease, REPO_SCHEMA, RepoPackageEntry, SignedEnvelope, SpecError, Withdrawn, tidy, verify_payload_ed25519};
use evuios_store::{load_json, save_json};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::installed::InstalledApp;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub url: String,
    pub name: String,
    pub pubkey: String,
    pub serial: u64,
    pub generated_at: String,
    pub synced_at: u64,
    #[serde(default)]
    pub official: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub packages: Vec<RepoPackageEntry>,
    #[serde(default)]
    pub withdrawn: Vec<Withdrawn>,
    #[serde(default)]
    pub platform: Option<PlatformRelease>,
    #[serde(default)]
    pub car_table: Option<CarTable>,
    /// Entries this version of the platform cannot read, with the reason.
    #[serde(default)]
    pub unreadable: Vec<(String, String)>,
}

/// One source offering one version of one app. Several sources may offer the same app; which one to
/// trust is the owner's decision, so they are never merged.
#[derive(Clone, Debug, Serialize)]
pub struct Offer {
    pub source_url: String,
    pub source_name: String,
    pub publisher: String,
    pub official: bool,
    pub entry: RepoPackageEntry,
}

impl Offer {
    /// From whoever has made the installed one, or from those they have handed it over to.
    pub fn continues(&self, app: &InstalledApp) -> bool {
        let id = &app.manifest().app_id;
        let handed_over = || self.entry.key_transfer.as_ref().is_some_and(|t| t.old_pubkey_hex.eq_ignore_ascii_case(&app.publisher) && t.is_valid(id, &self.publisher));
        self.entry.manifest.app_id == *id && (self.publisher == app.publisher || handed_over())
    }

    pub fn updates(&self, app: &InstalledApp) -> bool {
        crate::newer(&app.manifest().version, &self.entry.manifest.version) && self.continues(app)
    }
}

pub struct Sources {
    path: PathBuf,
    official_key: Option<String>,
    state: RwLock<BTreeMap<String, Source>>,
    changes: AtomicU64,
}

impl Sources {
    pub fn open(path: PathBuf, official_key: Option<String>) -> Self {
        let state = load_json(&path).value().unwrap_or_default();
        Self { path, official_key, state: RwLock::new(state), changes: AtomicU64::new(0) }
    }

    pub fn list(&self) -> Vec<Source> {
        self.state.read().unwrap().values().cloned().collect()
    }

    pub fn urls(&self) -> Vec<String> {
        self.state.read().unwrap().keys().cloned().collect()
    }

    fn change(&self, f: impl FnOnce(&mut BTreeMap<String, Source>)) -> io::Result<()> {
        let mut g = self.state.write().unwrap();
        let mut next = g.clone();
        f(&mut next);
        save_json(&self.path, &next)?;
        *g = next;
        self.changes.fetch_add(1, Relaxed);
        Ok(())
    }

    /// Another number whenever anything here is not as it was.
    pub fn changes(&self) -> u64 {
        self.changes.load(Relaxed)
    }

    /// `pinned`: only accept this key even the first time (for the source shipped with EvuiOS).
    pub fn accept(&self, url: &str, index: &[u8], sig: &[u8], pinned: Option<&str>, now_s: u64) -> Result<Source, String> {
        let known = self.state.read().unwrap().get(url).cloned();
        let sig: SignedEnvelope = serde_json::from_slice(sig).map_err(|_| "软件源没有有效签名".to_owned())?;
        // A previously added URL or a restored backup cannot override a build's pin.
        let key = pinned.or_else(|| known.as_ref().map(|k| k.pubkey.as_str()));
        verify_payload_ed25519(index, &sig, key).map_err(|e| match key {
            Some(k) if !k.eq_ignore_ascii_case(&sig.publisher_pubkey_hex) => {
                "软件源的签名密钥变了。如果是源的维护者主动更换，请删除后重新添加".to_owned()
            }
            _ => format!("软件源签名校验失败：{e}"),
        })?;
        let v: Value = serde_json::from_slice(index).map_err(|e| format!("软件源内容有误：{e}"))?;
        if v["schema"] != REPO_SCHEMA {
            return Err(format!("软件源格式不支持，需要 {REPO_SCHEMA}"));
        }
        let serial = v["serial"].as_u64().ok_or("软件源缺少 serial")?;
        if known.as_ref().is_some_and(|k| serial < k.serial) {
            return Err("收到的软件源比上次更旧，已忽略".into());
        }
        let (mut packages, mut unreadable) = (Vec::new(), Vec::new());
        for p in v["packages"].as_array().into_iter().flatten() {
            // One app made for a newer platform must not hide all the others.
            let name = tidy(p["manifest"]["name"].as_str().unwrap_or("?"), 60);
            let entry = Manifest::parse(p["manifest"].to_string().as_bytes())
                .and_then(|_| serde_json::from_value(p.clone()).map_err(|e| SpecError::Invalid(e.to_string())));
            match entry {
                Ok(e) => packages.push(e),
                Err(e) => unreadable.push((name, e.to_string())),
            }
        }
        let text = |k: &str| tidy(v[k].as_str().unwrap_or_default(), 60);
        let pubkey = sig.publisher_pubkey_hex.to_ascii_lowercase();
        let source = Source {
            url: url.into(),
            name: text("repo_name"),
            official: self.official_key.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(&pubkey)),
            pubkey,
            serial,
            generated_at: text("generated_at"),
            synced_at: now_s,
            error: None,
            packages,
            withdrawn: v["withdrawn"].as_array().into_iter().flatten().filter_map(|w| Withdrawn::deserialize(w).ok()).filter(|w| w.check().is_ok()).collect(),
            platform: serde_json::from_value(v["platform"].clone()).ok(),
            car_table: serde_json::from_value(v["car_table"].clone()).ok().filter(|t: &CarTable| t.check().is_ok()),
            unreadable,
        };
        self.change(|s| {
            s.insert(url.into(), source.clone());
        })
        .map_err(|e| format!("保存失败：{e}"))?;
        Ok(source)
    }

    /// A source from a backup: only the key it had then will do. One that is here already stays as it is.
    pub fn remember(&self, url: &str, name: &str, pubkey: &str) -> io::Result<()> {
        let source = Source {
            url: url.into(),
            name: name.into(),
            official: self.official_key.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(pubkey)),
            pubkey: pubkey.to_ascii_lowercase(),
            serial: 0,
            generated_at: String::new(),
            synced_at: 0,
            error: None,
            packages: Vec::new(),
            withdrawn: Vec::new(),
            platform: None,
            car_table: None,
            unreadable: Vec::new(),
        };
        self.change(|s| {
            s.entry(url.into()).or_insert(source);
        })
    }

    pub fn note_error(&self, url: &str, error: &str) {
        let _ = self.change(|s| {
            if let Some(x) = s.get_mut(url) {
                x.error = Some(error.into());
            }
        });
    }

    pub fn remove(&self, url: &str) -> io::Result<()> {
        self.change(|s| {
            s.remove(url);
        })
    }

    /// Newest EvuiOS offered by a source with the official signature, and where it was found.
    pub fn platform_update(&self, installed: &str) -> Option<(String, PlatformRelease)> {
        let g = self.state.read().unwrap();
        let all = g.values().filter(|s| s.official).filter_map(|s| s.platform.clone().map(|p| (s.url.clone(), p)));
        all.filter(|(_, p)| crate::newer(installed, &p.version)).reduce(|a, b| if crate::newer(&a.1.version, &b.1.version) { b } else { a })
    }

    /// Newest description of the car's software from a source with the official signature.
    pub fn car_table(&self) -> Option<CarTable> {
        let g = self.state.read().unwrap();
        g.values().filter(|s| s.official).filter_map(|s| s.car_table.clone()).max_by_key(|t| t.version)
    }

    pub fn offers(&self) -> Vec<Offer> {
        self.offered(|_| true)
    }

    pub fn offers_of(&self, app_id: &str) -> Vec<Offer> {
        self.offered(|e| e.manifest.app_id == app_id)
    }

    fn offered(&self, which: impl Fn(&RepoPackageEntry) -> bool) -> Vec<Offer> {
        let g = self.state.read().unwrap();
        g.values()
            .flat_map(|s| {
                s.packages.iter().filter(|e| which(e)).filter_map(|e| {
                    let publisher = e.signature.publisher_pubkey_hex.to_ascii_lowercase();
                    if s.withdrawn.iter().any(|w| w.means(&e.manifest.app_id, &e.manifest.version, &publisher)) {
                        return None;
                    }
                    Some(Offer {
                        source_url: s.url.clone(),
                        source_name: s.name.clone(),
                        official: self.official_key.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(&publisher)),
                        publisher,
                        entry: e.clone(),
                    })
                })
            })
            .collect()
    }

    pub fn withdrawn_for(&self, app: &InstalledApp) -> Option<(String, Withdrawn)> {
        let m = app.manifest();
        self.withdrawn(&m.app_id, &m.version, &app.publisher, app.source.as_deref())
    }

    /// Which source says that nobody should use this version any more, and why. Only the one it comes
    /// `from` has a say in that, and EvuiOS's own if it writes whose app it means. Otherwise any source
    /// could frighten the owner away from the apps of others.
    pub fn withdrawn(&self, app_id: &str, version: &str, publisher: &str, from: Option<&str>) -> Option<(String, Withdrawn)> {
        let g = self.state.read().unwrap();
        let mut all = g.values().flat_map(|s| s.withdrawn.iter().map(move |w| (s, w)));
        let counts = |s: &Source, w: &Withdrawn| from == Some(&*s.url) || s.official && w.publisher.is_some();
        all.find(|(s, w)| counts(s, w) && w.means(app_id, version, publisher)).map(|(s, w)| (s.name.clone(), w.clone()))
    }

    /// Newest version from the publisher the app was installed from (or its declared successor).
    pub fn update_for(&self, app: &InstalledApp) -> Option<Offer> {
        self.offers_of(&app.manifest().app_id)
            .into_iter()
            .filter(|o| o.updates(app))
            .reduce(|a, b| if crate::newer(&a.entry.manifest.version, &b.entry.manifest.version) { b } else { a })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evpkg_spec::sign_payload_ed25519;
    use serde_json::json;

    fn index(serial: u64, packages: Value) -> Vec<u8> {
        json!({"schema": REPO_SCHEMA, "repo_id": "r", "repo_name": "测试源", "generated_at": "2026-12-26T00:00:00Z",
            "serial": serial, "packages": packages})
        .to_string()
        .into_bytes()
    }

    fn entry(version: &str, api: u32) -> Value {
        json!({"manifest": {"schema": "evuios-evpkg/v2", "app_id": "community.demo", "version": version, "name": "演示",
            "platform": {"api": api}, "ui": {"driving": "allowed"}},
            "download_url": "x.evpkg", "size_bytes": 1,
            "signature": {"publisher_pubkey_hex": "AB", "sha256_hex": "", "signature_hex": ""}})
    }

    #[test]
    fn indexes_must_be_signed_by_the_remembered_key_and_never_get_older() {
        let path = std::env::temp_dir().join(format!("evuios-sources-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let s = Sources::open(path.clone(), None);
        let sign = |seed: u8, b: &[u8]| serde_json::to_vec(&sign_payload_ed25519(&[seed; 32], b)).unwrap();
        let url = "https://apps.example.com/repo.json";
        let a = index(5, json!([entry("1.0.0", 1), entry("9.0.0", 99)]));
        let got = s.accept(url, &a, &sign(1, &a), None, 1).unwrap();
        assert_eq!((got.packages.len(), got.unreadable.len()), (1, 1));
        assert!(got.unreadable[0].1.contains("需要更新 EvuiOS"));
        let old = index(4, json!([]));
        assert!(s.accept(url, &old, &sign(1, &old), None, 2).unwrap_err().contains("更旧"));
        let b = index(6, json!([entry("1.1.0", 1)]));
        assert!(s.accept(url, &b, &sign(2, &b), None, 2).unwrap_err().contains("密钥变了"));
        assert!(s.accept(url, &b, &sign(1, &a), None, 2).is_err());
        assert!(s.accept("https://two.example.com/r", &b, &sign(2, &b), Some(&got.pubkey), 2).is_err(), "pinned from the start");
        s.accept(url, &b, &sign(1, &b), None, 3).unwrap();
        assert_eq!(Sources::open(path.clone(), None).offers()[0].entry.manifest.version, "1.1.0");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn only_the_official_key_can_offer_a_new_evuios_or_describe_the_car() {
        let path = std::env::temp_dir().join(format!("evuios-platform-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut v: Value = serde_json::from_slice(&index(1, json!([]))).unwrap();
        v["platform"] = json!({"version": "2.0.0", "download_url": "e.tar.gz", "size_bytes": 1, "sha256_hex": "00"});
        v["car_table"] = json!({"version": 7, "cars": [{"firmware": ["1.2"], "gui": "a".repeat(40), "framework": "b".repeat(40), "qt": "c".repeat(40),
            "view_size": 2408, "frame": [0, 60, 1920, 1040], "reads": {"gear": ["VAPI_g"], "speed": ["VAPI_s"]}}]});
        let b = v.to_string().into_bytes();
        let sign = |seed: u8| sign_payload_ed25519(&[seed; 32], &b);
        let s = Sources::open(path.clone(), Some(sign(1).publisher_pubkey_hex));
        s.accept("https://a.example/r", &b, &serde_json::to_vec(&sign(2)).unwrap(), None, 1).unwrap();
        assert_eq!(s.platform_update("1.0.0"), None);
        // Even a source that was manually added before the split must match its new pin.
        assert!(s.accept("https://a.example/r", &b, &serde_json::to_vec(&sign(2)).unwrap(), Some(&key(3)), 2).is_err());
        assert_eq!(s.car_table(), None);
        s.accept("https://b.example/r", &b, &serde_json::to_vec(&sign(1)).unwrap(), None, 1).unwrap();
        assert_eq!(s.platform_update("1.0.0").unwrap().0, "https://b.example/r");
        assert_eq!(s.platform_update("2.0.0"), None);
        assert_eq!(s.car_table().unwrap().version, 7);
        v["car_table"]["cars"][0]["view_size"] = json!(1);
        v["serial"] = json!(2);
        let b = v.to_string().into_bytes();
        s.accept("https://b.example/r", &b, &serde_json::to_vec(&sign_payload_ed25519(&[1; 32], &b)).unwrap(), None, 2).unwrap();
        assert_eq!(s.car_table(), None, "a bad table is left out, the rest of the index still counts");
        std::fs::remove_file(path).unwrap();
    }

    /// Whoever has signed with key `n` as the publisher in an index.
    fn key(n: u8) -> String {
        sign_payload_ed25519(&[n; 32], b"").publisher_pubkey_hex.to_ascii_lowercase()
    }

    #[test]
    fn only_where_it_came_from_or_evuios_itself_can_withdraw_an_app() {
        let path = std::env::temp_dir().join(format!("evuios-withdrawn-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let s = Sources::open(path.clone(), Some(key(9)));
        let put = |url: &str, by: u8, serial: u64, withdrawn: Value| {
            let mut e = entry("1.0.0", 1);
            e["signature"]["publisher_pubkey_hex"] = json!(key(1));
            let mut v: Value = serde_json::from_slice(&index(serial, json!([e]))).unwrap();
            v["withdrawn"] = withdrawn;
            let b = v.to_string().into_bytes();
            s.accept(url, &b, &serde_json::to_vec(&sign_payload_ed25519(&[by; 32], &b)).unwrap(), None, 1).unwrap();
        };
        let (here, other, ours) = ("https://a.example/r", "https://b.example/r", "https://evuios.example/r");
        let app = InstalledApp {
            publisher: key(1),
            official: false,
            current: crate::installed::InstalledVersion { dir: String::new(), manifest: Manifest::parse(entry("1.0.0", 1)["manifest"].to_string().as_bytes()).unwrap() },
            previous: None,
            installed_at: 0,
            source: Some(here.into()),
        };
        let bad = |more: Value| {
            let mut w = json!({"app_id": "community.demo", "reason": "会泄露位置"});
            w.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            json!([w])
        };
        put(here, 1, 1, json!([]));
        // Somebody else says so about an app that they do not offer to this owner.
        put(other, 2, 1, bad(json!({"publisher": key(1)})));
        assert_eq!(s.withdrawn_for(&app), None);
        assert_eq!(s.offers().iter().map(|o| o.source_url.as_str()).collect::<Vec<_>>(), [here], "their own offer is gone all the same");
        // EvuiOS's own source has to write whose app of that name it means.
        put(ours, 9, 1, bad(json!({})));
        assert_eq!(s.withdrawn_for(&app), None);
        put(ours, 9, 2, bad(json!({"publisher": key(3)})));
        assert_eq!(s.withdrawn_for(&app), None);
        put(ours, 9, 3, bad(json!({"publisher": key(1).to_uppercase(), "versions": ["1.0.0"]})));
        assert_eq!(s.withdrawn_for(&app).unwrap().1.reason, "会泄露位置");
        put(ours, 9, 4, json!([]));
        put(here, 1, 2, bad(json!({"versions": ["0.9.0"]})));
        assert_eq!(s.withdrawn_for(&app), None, "another version");
        let before = s.changes();
        put(here, 1, 3, bad(json!({"versions": ["1.0.0"]})));
        assert!(s.withdrawn_for(&app).is_some_and(|(by, _)| by == "测试源") && s.changes() > before);
        std::fs::remove_file(path).unwrap();
    }
}
