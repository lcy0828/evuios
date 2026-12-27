//! ```text
//! apps/<app_id>/<version>-<digest>/     one directory per version, never changed after it exists
//! data/<app_id>@<publisher>/            survives updates; only the same publisher gets it back
//! state/apps.json                       says which version is current: the single switch
//! receiving/                            what arrives and what comes out of it, until it is one of the above
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use evpkg_spec::{Cap, KeyTransfer, Manifest, SignedEnvelope, verify_digest_ed25519};
use evuios_scanner::{Package, Report, Room, Trust, inspect};
use evuios_store::durable::{sync_dir, sync_drive};
use evuios_store::{Loaded, Received, load_json, remove_tree, save_json, write_durable};
use serde::{Deserialize, Serialize};

/// Publisher of packages without a signature. Developer mode only.
pub const UNSIGNED: &str = "unsigned";
pub const KEEP_DATA_S: u64 = 30 * 86_400;
/// Beside the files of each version. Not from the package.
pub const STAMP: &str = ".installed.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstalledVersion {
    pub dir: String,
    pub manifest: Manifest,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstalledApp {
    /// Public key in lowercase hex, or [`UNSIGNED`].
    pub publisher: String,
    #[serde(default)]
    pub official: bool,
    pub current: InstalledVersion,
    #[serde(default)]
    pub previous: Option<InstalledVersion>,
    #[serde(default)]
    pub installed_at: u64,
    /// Where updates come from; `None` for files the owner picked.
    #[serde(default)]
    pub source: Option<String>,
}

impl InstalledApp {
    pub fn manifest(&self) -> &Manifest {
        &self.current.manifest
    }

    pub fn unsigned(&self) -> bool {
        self.publisher == UNSIGNED
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppsState {
    #[serde(default)]
    pub apps: BTreeMap<String, InstalledApp>,
    /// Data directories of removed apps and when they may be deleted.
    #[serde(default)]
    pub kept_data: BTreeMap<String, u64>,
}

#[derive(Debug)]
pub enum InstallError {
    /// The package itself is not acceptable.
    Refused(Box<Report>),
    PublisherChanged,
    Unsigned,
    Io(io::Error),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(r) => f.write_str(r.first_reason()),
            Self::PublisherChanged => f.write_str("这个应用已由另一位发布者安装。要更换发布者，请先卸载现有版本"),
            Self::Unsigned => f.write_str("应用包没有签名，无法确认发布者。打开开发者模式后才能安装"),
            Self::Io(e) => write!(f, "写入失败，原来的版本没有变化：{e}"),
        }
    }
}

impl From<io::Error> for InstallError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Checked and ready, in a folder that nobody looks at yet. Without `commit` it is gone.
#[derive(Debug)]
pub struct Prepared {
    pub package: Package,
    pub publisher: String,
    pub official: bool,
    pub digest: String,
    pub source: Option<String>,
    /// Compared with the installed version.
    pub new_permissions: Vec<Cap>,
    pub new_domains: Vec<String>,
    pub replaces: Option<String>,
    old_publisher: Option<String>,
}

pub struct Request<'a> {
    pub packed: Received,
    pub signature: Option<&'a SignedEnvelope>,
    pub transfer: Option<&'a KeyTransfer>,
    pub source: Option<String>,
    pub developer_mode: bool,
    /// Whether what is inside still fits.
    pub room: Room<'a>,
}

pub fn data_dir_name(app_id: &str, publisher: &str) -> String {
    format!("{app_id}@{}", &publisher[..publisher.len().min(16)])
}

pub struct Apps {
    root: PathBuf,
    official_key: Option<String>,
    state: RwLock<AppsState>,
    /// One change at a time; readers are never blocked by it.
    changing: Mutex<()>,
}

impl Apps {
    pub fn open(root: &Path, official_key: Option<String>, now_s: u64) -> Self {
        let path = root.join("state/apps.json");
        let loaded = load_json::<AppsState>(&path);
        let damaged = matches!(loaded, Loaded::Damaged);
        let state = if damaged { recover(root) } else { loaded.value().unwrap_or_default() };
        let me = Self {
            root: root.to_owned(),
            official_key: official_key.map(|k| k.to_ascii_lowercase()),
            state: RwLock::new(state),
            changing: Mutex::default(),
        };
        if let Err(e) = remove_tree(&me.receiving()) {
            tracing::warn!(%e, "what was on its way in is still there");
        }
        if damaged {
            tracing::error!("apps.json was unreadable; rebuilt from the installed files");
            let _ = me.save(&me.snapshot());
        } else {
            me.clean_up(now_s);
        }
        me
    }

    pub fn snapshot(&self) -> AppsState {
        self.state.read().unwrap().clone()
    }

    pub fn get(&self, app_id: &str) -> Option<InstalledApp> {
        self.state.read().unwrap().apps.get(app_id).cloned()
    }

    pub fn manifest(&self, app_id: &str) -> Option<Manifest> {
        self.state.read().unwrap().apps.get(app_id).map(|a| a.current.manifest.clone())
    }

    pub fn ids(&self) -> Vec<String> {
        self.state.read().unwrap().apps.keys().cloned().collect()
    }

    pub fn is_official_key(&self, key: &str) -> bool {
        self.official_key.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(key))
    }

    pub fn dir(&self, app_id: &str) -> Option<PathBuf> {
        self.get(app_id).map(|a| self.version_dir(app_id, &a.current.dir))
    }

    /// Whether the files of an installed app are there. The installer clears them away when it removes
    /// EvuiOS and leaves what is the owner's.
    pub fn is_here(&self, app_id: &str) -> bool {
        self.dir(app_id).is_some_and(|d| d.join("evpkg.json").is_file())
    }

    pub fn data_dir(&self, app_id: &str) -> Option<PathBuf> {
        self.get(app_id).map(|a| self.root.join("data").join(data_dir_name(app_id, &a.publisher)))
    }

    /// For whatever is on its way in. On the same drive as the place it goes to, and empty after a start.
    pub fn receiving(&self) -> PathBuf {
        self.root.join("receiving")
    }

    fn version_dir(&self, app_id: &str, dir: &str) -> PathBuf {
        self.root.join("apps").join(app_id).join(dir)
    }

    fn save(&self, s: &AppsState) -> io::Result<()> {
        save_json(&self.root.join("state/apps.json"), s)
    }

    /// Slow and lock-free: verify, unpack, compare with what is installed.
    pub fn prepare(&self, r: Request<'_>) -> Result<Prepared, InstallError> {
        let refuse = |rule: &str, m: String| InstallError::Refused(Box::new(Report::refused(rule, m)));
        if let Some(sig) = r.signature {
            verify_digest_ed25519(&r.packed.sha256, sig, None).map_err(|e| refuse("bad_signature", format!("签名校验失败：{e}")))?;
        } else if !r.developer_mode {
            return Err(InstallError::Unsigned);
        }
        let publisher = r.signature.map_or_else(|| UNSIGNED.to_owned(), |s| s.publisher_pubkey_hex.to_ascii_lowercase());
        let official = self.is_official_key(&publisher);
        let packed = fs::File::open(r.packed.path())?;
        let package = inspect(packed, &self.receiving(), Trust { official }, r.room).map_err(InstallError::Refused)?;
        if package.report.blocked() {
            return Err(InstallError::Refused(Box::new(package.report)));
        }
        let digest = hex::encode(r.packed.sha256);
        // It is all unpacked, so its room can be used again.
        drop(r.packed);
        // Now, while the version before is still running. It can take a while.
        sync_drive(&package.dir())?;
        let m = &package.manifest;
        let installed = self.get(&m.app_id);
        let mut old_publisher = None;
        if let Some(cur) = &installed
            && cur.publisher != publisher
        {
            let handed_over = r.transfer.is_some_and(|t| {
                t.old_pubkey_hex.eq_ignore_ascii_case(&cur.publisher) && publisher != UNSIGNED && t.is_valid(&m.app_id, &publisher)
            });
            if !handed_over {
                return Err(InstallError::PublisherChanged);
            }
            old_publisher = Some(cur.publisher.clone());
        }
        let before = installed.as_ref().map(|a| a.manifest());
        let new_permissions = m.caps().into_iter().filter(|c| !before.is_some_and(|b| b.declares(*c))).collect();
        let new_domains = m.network.domains.iter().filter(|d| !before.is_some_and(|b| b.network.domains.contains(d))).cloned().collect();
        Ok(Prepared {
            publisher,
            official,
            digest,
            source: r.source,
            new_permissions,
            new_domains,
            replaces: installed.map(|a| a.current.manifest.version),
            old_publisher,
            package,
        })
    }

    pub fn commit(&self, p: Prepared, now_s: u64) -> Result<InstalledApp, InstallError> {
        self.commit_with(p, now_s, &mut |_| Ok(()))
    }

    /// `step` runs before each step; an error there behaves like a crash at that point.
    fn commit_with(&self, p: Prepared, now_s: u64, step: &mut dyn FnMut(&str) -> io::Result<()>) -> Result<InstalledApp, InstallError> {
        let _one = self.changing.lock().unwrap();
        let new = p.package.dir();
        let m = p.package.manifest.clone();
        let app_id = m.app_id.clone();
        let mut next = self.snapshot();
        // Someone else may have installed the same app since `prepare`.
        let cur = next.apps.get(&app_id).cloned();
        if cur.as_ref().is_some_and(|c| c.publisher != p.publisher && Some(&c.publisher) != p.old_publisher.as_ref()) {
            return Err(InstallError::PublisherChanged);
        }
        // Nobody can go back to files that are not there.
        let before = cur.filter(|_| self.is_here(&app_id)).map(|c| c.current);
        let base = self.root.join("apps").join(&app_id);
        let name = (1..)
            .map(|n| if n == 1 { format!("{}-{}", m.version, &p.digest[..8]) } else { format!("{}-{}-{n}", m.version, &p.digest[..8]) })
            .find(|d| !base.join(d).exists())
            .expect("an unused name");

        step("write")?;
        let stamp = serde_json::to_vec(&(&p.publisher, p.official)).map_err(io::Error::other)?;
        // A package may bring something of that name. What it says does not count.
        remove_tree(&new.join(STAMP))?;
        write_durable(&new.join(STAMP), &stamp)?;
        // It says nothing that its own program may not know, and one that copies all its files comes across it.
        fs::set_permissions(new.join(STAMP), fs::Permissions::from_mode(0o644))?;
        step("rename")?;
        fs::create_dir_all(&base)?;
        fs::rename(&new, base.join(&name))?;
        sync_dir(&base);

        step("data")?;
        let data = self.root.join("data");
        let own = data.join(data_dir_name(&app_id, &p.publisher));
        if let Some(old) = &p.old_publisher {
            let from = data.join(data_dir_name(&app_id, old));
            if from.exists() && !own.exists() {
                fs::rename(from, &own)?;
            }
        }
        fs::create_dir_all(&own)?;
        next.kept_data.remove(&data_dir_name(&app_id, &p.publisher));

        step("switch")?;
        let app = InstalledApp {
            publisher: p.publisher,
            official: p.official,
            current: InstalledVersion { dir: name, manifest: m },
            previous: before,
            installed_at: now_s,
            source: p.source,
        };
        next.apps.insert(app_id.clone(), app.clone());
        self.save(&next)?;
        *self.state.write().unwrap() = next;

        // The new version is in place; leftovers are removed now or at the next start.
        if step("clean").is_ok() {
            self.remove_unused_versions(&app_id);
        }
        Ok(app)
    }

    /// Back to the version before the last update. Can be undone the same way.
    pub fn roll_back(&self, app_id: &str) -> io::Result<Option<InstalledApp>> {
        let _one = self.changing.lock().unwrap();
        let mut next = self.snapshot();
        let Some(app) = next.apps.get_mut(app_id) else { return Ok(None) };
        let Some(prev) = app.previous.take() else { return Ok(None) };
        app.previous = Some(std::mem::replace(&mut app.current, prev));
        let app = app.clone();
        self.save(&next)?;
        *self.state.write().unwrap() = next;
        Ok(Some(app))
    }

    /// The caller has already stopped the app and undone its changes to the car.
    pub fn uninstall(&self, app_id: &str, delete_data: bool, now_s: u64) -> io::Result<Option<InstalledApp>> {
        let _one = self.changing.lock().unwrap();
        let mut next = self.snapshot();
        let Some(app) = next.apps.remove(app_id) else { return Ok(None) };
        let data = data_dir_name(app_id, &app.publisher);
        // Its time is up at once then, and it is gone at the next start at the latest.
        next.kept_data.insert(data, if delete_data { 0 } else { now_s + KEEP_DATA_S });
        self.save(&next)?;
        *self.state.write().unwrap() = next;
        let _ = fs::remove_dir_all(self.root.join("apps").join(app_id));
        if delete_data {
            self.remove_old_data(now_s);
        }
        Ok(Some(app))
    }

    /// Data that came back from a backup. It waits like that of a removed app, and an app that is
    /// installed has it at once.
    pub fn keep_data(&self, dir: &str, until_s: u64) -> io::Result<()> {
        let _one = self.changing.lock().unwrap();
        let mut next = self.snapshot();
        if next.apps.iter().any(|(id, a)| data_dir_name(id, &a.publisher) == dir) {
            return Ok(());
        }
        next.kept_data.insert(dir.to_owned(), until_s);
        self.save(&next)?;
        *self.state.write().unwrap() = next;
        Ok(())
    }

    fn remove_unused_versions(&self, app_id: &str) {
        let Some(app) = self.get(app_id) else { return };
        let keep = [Some(&app.current.dir), app.previous.as_ref().map(|p| &p.dir)];
        for e in fs::read_dir(self.root.join("apps").join(app_id)).into_iter().flatten().flatten() {
            if !keep.contains(&Some(&e.file_name().to_string_lossy().into_owned())) {
                let _ = fs::remove_dir_all(e.path()).or_else(|_| fs::remove_file(e.path()));
            }
        }
    }

    /// Finish what a crash or power cut interrupted, and delete data whose time is up.
    fn clean_up(&self, now_s: u64) {
        let state = self.snapshot();
        for e in fs::read_dir(self.root.join("apps")).into_iter().flatten().flatten() {
            let id = e.file_name().to_string_lossy().into_owned();
            // The launcher entry of EvuiOS itself lives here too.
            if state.apps.contains_key(&id) {
                self.remove_unused_versions(&id);
            } else if evpkg_spec::is_valid_app_id(&id) && !id.starts_with("evuios.") {
                let _ = fs::remove_dir_all(e.path());
            }
        }
        self.remove_old_data(now_s);
    }

    /// What cannot be removed now stays on the list, for the next time.
    fn remove_old_data(&self, now_s: u64) {
        let mut next = self.snapshot();
        let before = next.kept_data.len();
        next.kept_data.retain(|dir, until| {
            *until > now_s || remove_tree(&self.root.join("data").join(dir)).inspect_err(|e| tracing::error!(%e, dir, "data not removed")).is_err()
        });
        if next.kept_data.len() != before && self.save(&next).is_ok() {
            *self.state.write().unwrap() = next;
        }
    }
}

/// `apps.json` and its backup are gone, but every version directory says who published it.
fn recover(root: &Path) -> AppsState {
    let mut out = AppsState::default();
    for app in fs::read_dir(root.join("apps")).into_iter().flatten().flatten() {
        let app_id = app.file_name().to_string_lossy().into_owned();
        for v in fs::read_dir(app.path()).into_iter().flatten().flatten() {
            let dir = v.file_name().to_string_lossy().into_owned();
            let read = |n: &str| fs::read(v.path().join(n)).ok();
            let Some((publisher, official)) = read(STAMP).and_then(|b| serde_json::from_slice::<(String, bool)>(&b).ok()) else { continue };
            let Some(manifest) = read("evpkg.json").and_then(|b| Manifest::parse(&b).ok()) else { continue };
            if dir.starts_with('.') || manifest.app_id != app_id {
                continue;
            }
            let better = out.apps.get(&app_id).is_none_or(|a| crate::newer(&a.current.manifest.version, &manifest.version));
            if better {
                let current = InstalledVersion { dir, manifest };
                out.apps.insert(app_id.clone(), InstalledApp { publisher, official, current, previous: None, installed_at: 0, source: None });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use evpkg_spec::{sign_key_transfer, sign_payload_ed25519};
    use serde_json::json;

    fn pkg(app_id: &str, version: &str, caps: &[&str], marker: &str) -> Vec<u8> {
        let perms: Vec<_> = caps.iter().map(|c| json!({"cap": c, "reason": "x"})).collect();
        let m = json!({"schema": "evuios-evpkg/v2", "app_id": app_id, "version": version, "name": "演示", "platform": {"api": 1},
            "ui": {"driving": "park_only"}, "permissions": {"required": perms}});
        evuios_scanner::pack(&[
            ("evpkg.json".into(), m.to_string().into_bytes()),
            ("http/index.html".into(), marker.as_bytes().to_vec()),
        ])
        .unwrap()
    }

    struct Env {
        root: PathBuf,
        apps: Apps,
    }

    impl Env {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("evuios-apps-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            Self { apps: Apps::open(&root, None, 0), root }
        }
        fn reopen(&mut self, now: u64) {
            self.apps = Apps::open(&self.root, None, now);
        }
        fn prepare(&self, packed: &[u8], key: u8, transfer: Option<&KeyTransfer>) -> Result<Prepared, InstallError> {
            self.prepare_as(packed, Some(&sign_payload_ed25519(&[key; 32], packed)), transfer)
        }
        fn prepare_as(&self, packed: &[u8], signature: Option<&SignedEnvelope>, transfer: Option<&KeyTransfer>) -> Result<Prepared, InstallError> {
            let packed = Received::of(packed, &self.apps.receiving()).unwrap();
            self.apps.prepare(Request { packed, signature, transfer, source: None, developer_mode: false, room: &mut |_| Ok(()) })
        }
        /// What has not been taken from where it arrived.
        fn on_the_way(&self) -> usize {
            fs::read_dir(self.apps.receiving()).map_or(0, Iterator::count)
        }
        fn install(&self, packed: &[u8], key: u8) -> InstalledApp {
            self.apps.commit(self.prepare(packed, key, None).unwrap(), 1).unwrap()
        }
        fn page(&self, id: &str) -> String {
            fs::read_to_string(self.apps.dir(id).unwrap().join("http/index.html")).unwrap()
        }
    }

    const ID: &str = "community.demo";

    /// Whatever the moment of the power cut, the app afterwards is completely old or completely new.
    #[test]
    fn an_interrupted_update_leaves_a_working_version() {
        for stop_at in ["write", "rename", "data", "switch", "clean"] {
            let mut e = Env::new(&format!("cut-{stop_at}"));
            e.install(&pkg(ID, "1.0.0", &[], "old"), 1);
            fs::write(e.apps.data_dir(ID).unwrap().join("kv.json"), "{}").unwrap();
            let p = e.prepare(&pkg(ID, "1.1.0", &[], "new"), 1, None).unwrap();
            let r = e.apps.commit_with(p, 2, &mut |s| if s == stop_at { Err(io::Error::other("cut")) } else { Ok(()) });
            assert_eq!(e.on_the_way(), 0, "{stop_at}");
            let expect = if stop_at == "clean" { "new" } else { "old" };
            assert_eq!(r.is_ok(), stop_at == "clean");
            assert_eq!(e.page(ID), expect, "{stop_at}: while running");
            e.reopen(3);
            assert_eq!(e.page(ID), expect, "{stop_at}: after a restart");
            assert!(e.apps.data_dir(ID).unwrap().join("kv.json").exists());
            let dirs = fs::read_dir(e.root.join("apps").join(ID)).unwrap().count();
            assert_eq!(dirs, if stop_at == "clean" { 2 } else { 1 }, "{stop_at}: leftovers");
            assert_eq!(e.install(&pkg(ID, "1.1.0", &[], "new"), 1).current.manifest.version, "1.1.0");
            fs::remove_dir_all(&e.root).unwrap();
        }
    }

    #[test]
    fn only_the_same_publisher_or_a_signed_handover_may_replace_an_app() {
        let e = Env::new("publisher");
        e.install(&pkg(ID, "1.0.0", &[], "a"), 1);
        fs::write(e.apps.data_dir(ID).unwrap().join("kv.json"), "mine").unwrap();
        let v2 = pkg(ID, "2.0.0", &[], "b");
        assert!(matches!(e.prepare(&v2, 2, None), Err(InstallError::PublisherChanged)));
        let new_key = sign_payload_ed25519(&[2; 32], b"").publisher_pubkey_hex;
        let forged = sign_key_transfer(&[3; 32], ID, &new_key);
        assert!(matches!(e.prepare(&v2, 2, Some(&forged)), Err(InstallError::PublisherChanged)));
        let real = sign_key_transfer(&[1; 32], ID, &new_key);
        let app = e.apps.commit(e.prepare(&v2, 2, Some(&real)).unwrap(), 2).unwrap();
        assert_eq!(app.publisher, new_key);
        assert_eq!(fs::read_to_string(e.apps.data_dir(ID).unwrap().join("kv.json")).unwrap(), "mine");
        assert!(matches!(e.prepare(&v2, 1, None), Err(InstallError::PublisherChanged)), "the old key lost the app");
        assert!(matches!(e.prepare_as(&v2, None, None), Err(InstallError::Unsigned)));
        // Signed, but it is not what has arrived.
        let other = sign_payload_ed25519(&[2; 32], b"other");
        assert!(matches!(e.prepare_as(&v2, Some(&other), None), Err(InstallError::Refused(r)) if r.first_reason().contains("签名校验失败")));
        assert_eq!(e.on_the_way(), 0);
        fs::remove_dir_all(&e.root).unwrap();
    }

    #[test]
    fn updates_name_new_permissions_and_can_be_rolled_back() {
        let e = Env::new("rollback");
        e.install(&pkg(ID, "1.0.0", &["vehicle.state"], "one"), 1);
        let p = e.prepare(&pkg(ID, "1.1.0", &["vehicle.state", "vin"], "two"), 1, None).unwrap();
        assert_eq!((p.new_permissions.as_slice(), p.replaces.as_deref()), (&[Cap::Vin][..], Some("1.0.0")));
        e.apps.commit(p, 2).unwrap();
        assert_eq!(e.page(ID), "two");
        assert_eq!(e.apps.roll_back(ID).unwrap().unwrap().current.manifest.version, "1.0.0");
        assert_eq!(e.page(ID), "one");
        e.apps.roll_back(ID).unwrap();
        assert_eq!(e.page(ID), "two");
        e.install(&pkg(ID, "1.2.0", &[], "three"), 1);
        e.install(&pkg(ID, "1.2.0", &[], "three"), 1);
        assert_eq!(fs::read_dir(e.root.join("apps").join(ID)).unwrap().count(), 2, "only current and previous stay");
        fs::remove_dir_all(&e.root).unwrap();
    }

    #[test]
    fn an_app_whose_files_were_cleared_away_keeps_its_place_until_they_are_back() {
        let mut e = Env::new("cleared");
        e.install(&pkg(ID, "1.0.0", &[], "a"), 1);
        let kept = e.apps.data_dir(ID).unwrap().join("kept");
        fs::write(&kept, "x").unwrap();
        assert!(e.apps.is_here(ID) && !e.apps.is_here("community.nobody"));
        fs::remove_dir_all(e.root.join("apps")).unwrap();
        e.reopen(10);
        assert!(e.apps.get(ID).is_some() && !e.apps.is_here(ID));
        // What the owner has allowed is still noted for it, so nobody else may have its name.
        assert!(matches!(e.prepare(&pkg(ID, "2.0.0", &[], "b"), 2, None), Err(InstallError::PublisherChanged)));
        assert_eq!(e.install(&pkg(ID, "1.0.0", &[], "a"), 1).previous, None, "there is nothing to go back to");
        assert!(e.apps.is_here(ID) && kept.exists());
        assert_eq!(e.page(ID), "a");
        fs::remove_dir_all(&e.root).unwrap();
    }

    #[test]
    fn removed_apps_keep_their_data_for_thirty_days_and_a_lost_state_file_is_rebuilt() {
        let mut e = Env::new("keep");
        e.install(&pkg(ID, "1.0.0", &[], "a"), 1);
        let data = e.apps.data_dir(ID).unwrap();
        e.apps.uninstall(ID, false, 100).unwrap();
        e.reopen(100 + KEEP_DATA_S - 1);
        assert!(data.exists() && e.apps.get(ID).is_none());
        e.install(&pkg(ID, "1.0.0", &[], "a"), 1);
        e.apps.uninstall(ID, false, 100).unwrap();
        e.reopen(100 + KEEP_DATA_S);
        assert!(!data.exists());

        e.install(&pkg(ID, "1.0.0", &[], "a"), 1);
        fs::create_dir_all(e.root.join("apps/evuios.hub/http")).unwrap();
        for f in ["apps.json", "apps.json.bak"] {
            fs::write(e.root.join("state").join(f), "{broken").unwrap();
        }
        e.reopen(200);
        assert_eq!(e.page(ID), "a");
        e.reopen(201);
        assert_eq!(e.page(ID), "a");
        assert!(e.root.join("apps/evuios.hub/http").exists());
        fs::remove_dir_all(&e.root).unwrap();
    }
}
