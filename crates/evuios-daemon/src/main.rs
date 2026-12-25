//! `evuios-daemon`: Standalone Tesla INFOZ / MCU2 Overlay OS Supervisor & App Center Host.
//!
//! Hardened Production Architecture:
//! - Loopback-restricted Tesla V12 OEM Hub UI (`127.0.0.1:49600`) with per-boot 128-bit `HUB_TOKEN`
//! - Hosted 3rd-party apps isolated inside Browser Opaque-Origin `<iframe sandbox="allow-scripts allow-forms">`
//! - Separate 128-bit `POCKET_TOKEN` for Mobile Phone QR Remote (`/pocket/<token>`), unable to self-grant permissions
//! - Redacted `LiveVehicleContext` serialization (VIN & GPS physically excluded from `/api/v1/state`)
//! - Bidirectional `QtCar` (`libEvuiOsHubView.so`) Unix Socket Vehicle Signal & Steering-Wheel Bridge
//! - Linux Kernel-Level Companion Process Supervisor (`cgroups v2` 256MB, `unshare` masking `/var/etc/saccess`, `SIGSTOP` freeze, 1.5s hook timeout)
//! - SSRF-hardened Cloud & Third-Party `repo.json` Subscription, SHA-256 + Ed25519 Verified Hot-Upgrade & `N-1` Rollback
//! - Offline Ed25519 `account-service` Pro Entitlement Certificate Verifier (`/api/v1/account/import-cert`).

pub mod car_system;
pub mod launcher_sync;
pub mod privacy_guard;
pub mod qr_pocket;
pub mod repo_manager;
pub mod sentry_cam;
pub mod sentry_live;
pub mod supervisor;
pub mod theme_engine;
pub mod vehicle_bridge;
pub mod web_container;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Read;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use evpkg_spec::{
    AppKind, AppPreviewSlide, AppReviewItem, Capability, DrivingPolicy, EVPKG_SCHEMA_V1,
    EvpkgManifest, ExclusiveSlot, RepoPackageEntry, SignedEnvelope, StoreMetadata,
    verify_payload_ed25519,
};
use evuios_sandbox::{
    BodyControlDecision, IsolationRuntimeState, LiveVehicleContext, PermissionGrantMode,
    PowerProtectionAction, PrivacyDataResponse, ResourceKind, RollbackOperation, SafeModeReason,
    SlotAcquireOutcome, check_safe_mode_triggers, evaluate_lv_battery_protection,
};
use evuios_scanner::{ScanVerdict, SecurityReport, scan_evpkg_archive_bytes};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tar::Archive;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::broadcast;

use crate::repo_manager::SubscribedRepoRecord;
use crate::supervisor::{ProcessSupervisor, SupervisedAppStatus};
use crate::vehicle_bridge::SteeringKeyEvent;
use crate::web_container::WebWindowManager;

const EMBEDDED_HUB_HTML_TEMPLATE: &str = include_str!("../../../ui/index.html");
const EMBEDDED_BRIDGE_JS: &str = include_str!("../../../evuios-sdk/bridge/evuios-bridge.js");

pub const DEFAULT_STORE_ROOT: &str = "/opt/games/usr/evuios";
pub const DEFAULT_RUN_ROOT: &str = "/run/evuios";
pub const DEFAULT_BIND_ADDR: &str = "0.0.0.0:49600";

/// Allows the Tesla in-vehicle displays (`127.0.0.1` `ChromiumApp` and `192.168.93.0/24` internal
/// `netns:chromium` touchscreen Browser `veth` tunnel, plus private Tailscale `100.64.0.0/10` owner mesh)
/// while blocking untrusted Wi-Fi / SoftAP hotspot peers (`192.168.22.*`, `192.168.49.*`, LAN Wi-Fi).
fn is_in_vehicle_display_peer(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || (o[0] == 192 && o[1] == 168 && o[2] == 93)
                || (o[0] == 100 && (64..=127).contains(&o[1]))
        }
        std::net::IpAddr::V6(v6) => v6.is_loopback(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackageView {
    pub manifest: EvpkgManifest,
    pub is_official: bool,
    pub installed: bool,
    pub enabled: bool,
    pub has_rollback: bool,
    pub has_local_ui: bool,
    pub available_update_version: Option<String>,
    pub service_running: bool,
    pub service_frozen: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PushedPocketUrl {
    pub seq: u64,
    pub url: String,
}

/// Offline entitlement certificate; field order must match the account service's canonical JSON.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CarEntitlementCert {
    pub schema: String,
    pub user_id: String,
    pub vehicle_fingerprint: String,
    pub entitlement: String,
    pub pro_active: bool,
    pub member_until: i64,
    pub issued_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedCarEntitlement {
    pub cert: CarEntitlementCert,
    pub pubkey_hex: String,
    pub signature_hex: String,
}

fn default_true() -> bool {
    true
}
fn default_theme_id() -> String {
    "theme.v12-obsidian".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersistentStoreIndex {
    #[serde(default)]
    pub installed_manifests: BTreeMap<String, EvpkgManifest>,
    #[serde(default)]
    pub enabled_switches: BTreeSet<String>,
    #[serde(default)]
    pub subscribed_repo_urls: Vec<String>,
    #[serde(default)]
    pub permission_grants: BTreeMap<String, BTreeMap<Capability, PermissionGrantMode>>,
    #[serde(default = "default_true")]
    pub top_capsule_globally_enabled: bool,
    #[serde(default)]
    pub consecutive_unfinished_boots: u32,
    #[serde(default)]
    pub account_entitlement: Option<SignedCarEntitlement>,
    #[serde(default)]
    pub account_member_until: i64,
    #[serde(default = "default_theme_id")]
    pub active_theme_id: String,
    #[serde(default)]
    pub theme_follow_car_day_night: bool,
    #[serde(default)]
    pub user_reviews: BTreeMap<String, Vec<AppReviewItem>>,
    #[serde(default)]
    pub download_bumps: BTreeMap<String, u64>,
    #[serde(default)]
    pub privacy_lock: privacy_guard::PrivacyLockConfig,
    #[serde(default)]
    pub oem_enhancements: BTreeSet<String>,
}

impl Default for PersistentStoreIndex {
    fn default() -> Self {
        Self {
            installed_manifests: BTreeMap::new(),
            enabled_switches: BTreeSet::new(),
            subscribed_repo_urls: Vec::new(),
            permission_grants: BTreeMap::new(),
            top_capsule_globally_enabled: true,
            consecutive_unfinished_boots: 0,
            account_entitlement: None,
            account_member_until: 0,
            active_theme_id: default_theme_id(),
            theme_follow_car_day_night: false,
            user_reviews: BTreeMap::new(),
            download_bumps: BTreeMap::new(),
            privacy_lock: privacy_guard::PrivacyLockConfig::default(),
            oem_enhancements: BTreeSet::new(),
        }
    }
}

#[derive(Clone)]
pub struct RemotePackageSource {
    pub repo_url: String,
    pub publisher_pubkey_hex: String,
    pub is_official: bool,
    pub entry: RepoPackageEntry,
}

pub struct EvuiOsAppState {
    pub store_root: PathBuf,
    pub run_root: PathBuf,
    pub bind_port: u16,
    pub account_base_url: String,
    pub account_pubkey_hex: Option<String>,
    pub official_pubkey_hex: Option<String>,
    pub safe_mode: Option<SafeModeReason>,
    pub catalog: BTreeMap<String, (EvpkgManifest, bool, Option<Vec<u8>>)>,
    pub remote_packages: BTreeMap<String, RemotePackageSource>,
    pub repos: Vec<SubscribedRepoRecord>,
    pub index: PersistentStoreIndex,
    pub runtime: IsolationRuntimeState,
    pub supervisor: ProcessSupervisor,
    pub web_windows: WebWindowManager,
    pub vehicle: LiveVehicleContext,
    pub vehicle_bridge_connected: bool,
    pub vehicle_tx: Option<broadcast::Sender<String>>,
    pub steering_events: VecDeque<SteeringKeyEvent>,
    pub steering_seq: u64,
    pub privacy_dot_until_s: u64,
    pub hub_token: String,
    pub pocket_token: String,
    pub pending_account_device_code: Option<String>,
    pub pushed_url: Option<PushedPocketUrl>,
    pub privacy_vault: privacy_guard::PrivacyVaultRuntime,
    pub live_cameras: sentry_live::LiveCameraHub,
}

fn now_epoch_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Strict `<publisher>.<name>` validator blocking all path traversal, slashes, quotes, and HTML chars.
pub fn is_valid_app_id(app_id: &str) -> bool {
    let Some((pub_seg, name_seg)) = app_id.split_once('.') else {
        return false;
    };
    if name_seg.contains('.') {
        return false;
    }
    let check_seg = |s: &str| -> bool {
        let b = s.as_bytes();
        b.len() >= 2
            && b.len() <= 32
            && b[0].is_ascii_lowercase()
            && b[b.len() - 1].is_ascii_alphanumeric()
            && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
    };
    check_seg(pub_seg) && check_seg(name_seg)
}

fn is_safe_rel_subpath(sub: &str) -> bool {
    if sub.is_empty() || sub.contains('\0') || sub.contains('\\') || sub.contains("..") {
        return false;
    }
    let p = Path::new(sub);
    !p.is_absolute() && p.components().all(|c| matches!(c, Component::Normal(_)))
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Cryptographically verify an offline `SignedCarEntitlement` issued by the account service.
pub fn verify_offline_car_entitlement(
    signed: &SignedCarEntitlement,
    pinned_account_pubkey: Option<&str>,
) -> Result<(), String> {
    if signed.cert.schema != "evuios-entitlement/v1" || signed.cert.entitlement != "evui.pro" {
        return Err("离线证书 schema 或权益标识不匹配".into());
    }
    if let Some(pin) = pinned_account_pubkey
        && !pin.trim().is_empty()
        && !pin.trim().eq_ignore_ascii_case(signed.pubkey_hex.trim())
    {
        return Err("离线证书签发公钥与官方账号服务公钥不匹配".into());
    }
    let pk_bytes: [u8; 32] = hex::decode(signed.pubkey_hex.trim())
        .map_err(|_| "无效的证书公钥 Hex".to_owned())?
        .try_into()
        .map_err(|_| "Ed25519 公钥长度必须为 32 字节".to_owned())?;
    let sig_bytes: [u8; 64] = hex::decode(signed.signature_hex.trim())
        .map_err(|_| "无效的证书签名 Hex".to_owned())?
        .try_into()
        .map_err(|_| "Ed25519 签名长度必须为 64 字节".to_owned())?;

    let canonical_payload =
        serde_json::to_vec(&signed.cert).map_err(|e| format!("序列化证书载荷失败: {e}"))?;
    let digest = Sha256::digest(&canonical_payload);
    let vk = VerifyingKey::from_bytes(&pk_bytes).map_err(|_| "非法的 Ed25519 公钥点".to_owned())?;
    let sig = Signature::from_bytes(&sig_bytes);
    vk.verify(&digest, &sig)
        .map_err(|_| "离线会员证书 Ed25519 数字签名校验失败（防伪造阻断）".to_owned())
}

impl EvuiOsAppState {
    pub fn new(store_root: PathBuf, run_root: PathBuf, bind_port: u16, account_base_url: String) -> Self {
        for sub in ["apps", "data", "rollbacks", "state", "local-repos"] {
            let _ = std::fs::create_dir_all(store_root.join(sub));
        }
        for sub in ["inst", "quarantine"] {
            let _ = std::fs::create_dir_all(run_root.join(sub));
        }

        let index_path = store_root.join("state/index.json");
        let index: PersistentStoreIndex = std::fs::read(&index_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();

        let usb_roots = [
            Path::new("/mnt/usb"),
            Path::new("/mnt/media"),
            Path::new("/media"),
            Path::new("/run/media"),
        ];
        let safe_mode = check_safe_mode_triggers(index.consecutive_unfinished_boots, false, &usb_roots);

        let mut hub_tok_bytes = [0u8; 16];
        let mut pocket_tok_bytes = [0u8; 16];
        let _ = getrandom::getrandom(&mut hub_tok_bytes);
        let _ = getrandom::getrandom(&mut pocket_tok_bytes);

        let mut runtime = IsolationRuntimeState::new();
        runtime.permission_grants = index.permission_grants.clone();
        runtime.top_capsule_globally_enabled = index.top_capsule_globally_enabled;

        let mut catalog = seed_builtin_catalog();

        let local_repos_dir = store_root.join("local-repos");
        let official_pub = std::fs::read_to_string(local_repos_dir.join("official.pub"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| s.len() == 64);
        let account_pub = std::env::var("EVUIOS_ACCOUNT_PUBKEY_HEX")
            .ok()
            .filter(|s| s.trim().len() == 64);

        if let Ok(entries) = std::fs::read_dir(&local_repos_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("evpkg")
                    && let Ok(raw_bytes) = std::fs::read(&p)
                {
                    let sig_path = PathBuf::from(format!("{}.sig.json", p.display()));
                    let signed_official = if let (Some(pub_hex), Ok(sig_raw)) = (&official_pub, std::fs::read(&sig_path))
                        && let Ok(env) = serde_json::from_slice::<SignedEnvelope>(&sig_raw)
                    {
                        verify_payload_ed25519(&raw_bytes, &env, Some(pub_hex)).is_ok()
                    } else {
                        false
                    };
                    if let Ok((manifest, _)) = scan_evpkg_archive_bytes(&raw_bytes, signed_official) {
                        catalog.insert(manifest.app_id.clone(), (manifest, signed_official, Some(raw_bytes)));
                    }
                }
            }
        }

        let first_boot = index.installed_manifests.is_empty();
        let mut supervisor = ProcessSupervisor::new();

        let mut state = Self {
            store_root: store_root.clone(),
            run_root: run_root.clone(),
            bind_port,
            account_base_url,
            account_pubkey_hex: account_pub,
            official_pubkey_hex: official_pub,
            safe_mode,
            catalog,
            remote_packages: BTreeMap::new(),
            repos: Vec::new(),
            index,
            runtime,
            supervisor: ProcessSupervisor::new(),
            web_windows: WebWindowManager::new(&run_root, bind_port),
            vehicle: LiveVehicleContext::default(),
            vehicle_bridge_connected: false,
            vehicle_tx: None,
            steering_events: VecDeque::new(),
            steering_seq: 0,
            privacy_dot_until_s: 0,
            hub_token: hex::encode(hub_tok_bytes),
            pocket_token: hex::encode(pocket_tok_bytes),
            pending_account_device_code: None,
            pushed_url: None,
            privacy_vault: privacy_guard::PrivacyVaultRuntime::default(),
            live_cameras: sentry_live::LiveCameraHub::default(),
        };

        let local_repo_json = local_repos_dir.join("repo.json");
        if local_repo_json.is_file()
            && let Ok(raw) = std::fs::read(&local_repo_json)
            && let Ok(cat) = serde_json::from_slice::<evpkg_spec::RepoCatalog>(&raw)
        {
            state.ingest_repo_catalog(&format!("file://{}", local_repo_json.display()), cat);
        }

        if first_boot {
            for default_id in [
                "evui.connect",
                "evui.settings",
                "evui.sentry-viewer",
                "evui.amap",
                "evui.theater",
                "evui.music-cockpit",
                "evui.tailscale",
                "evui.ota-guard",
                "evui.keep-awake",
            ] {
                if let Some((m, is_off, raw_opt)) = state.catalog.get(default_id).cloned() {
                    if let Some(raw_bytes) = raw_opt {
                        let _ = state.quarantine_and_install_evpkg(&raw_bytes, None, is_off, true);
                    } else {
                        state.index.installed_manifests.insert(default_id.to_owned(), m);
                    }
                }
            }
            if safe_mode.is_none() {
                state.index.enabled_switches.insert("evui.ota-guard".into());
                state.index.enabled_switches.insert("evui.tailscale".into());
                state.index.oem_enhancements.insert("ota_guard".into());
                state.index.oem_enhancements.insert("prevent_service_persist".into());
            }
            state.persist_index();
        } else {
            // Migrate superseded `evui.toolbox` into unified `evui.settings`
            if state.index.installed_manifests.remove("evui.toolbox").is_some() {
                launcher_sync::unregister_standalone_launcher_icon("evui.toolbox");
                let _ = std::fs::remove_dir_all(store_root.join("apps/evui.toolbox"));
            }
            if !state.index.installed_manifests.contains_key("evui.settings")
                && let Some((m, _, _)) = state.catalog.get("evui.settings").cloned()
            {
                state.index.installed_manifests.insert("evui.settings".into(), m);
                state.persist_index();
            }
        }

        // Materialize & auto-upgrade all installed official packages backed by bundled `local-repos/*.evpkg`
        // so both `first_boot` pre-installed apps AND release upgrades (`1.0.0` -> `1.1.0`) unpack immediately!
        let local_sync_targets: Vec<RemotePackageSource> = state
            .remote_packages
            .values()
            .filter(|rem| {
                if !rem.is_official || !rem.repo_url.starts_with("file://") {
                    return false;
                }
                let app_id = &rem.entry.manifest.app_id;
                let Some(inst) = state.index.installed_manifests.get(app_id) else {
                    return false;
                };
                let unpacked_manifest = store_root.join("apps").join(app_id).join("evpkg.json");
                !unpacked_manifest.is_file()
                    || repo_manager::is_newer_version(&inst.version, &rem.entry.manifest.version)
            })
            .cloned()
            .collect();
        for rem in local_sync_targets {
            let fname = rem
                .entry
                .download_url
                .rsplit('/')
                .next()
                .unwrap_or(&rem.entry.download_url);
            let pkg_path = local_repos_dir.join(fname);
            if let Ok(bytes) = std::fs::read(&pkg_path) {
                let _ = state.quarantine_and_install_evpkg(
                    &bytes,
                    Some(&rem.entry.signature),
                    true,
                    true,
                );
            }
        }

        for (id, m) in &state.index.installed_manifests {
            state
                .catalog
                .entry(id.clone())
                .or_insert_with(|| (m.clone(), id.starts_with("evui."), None));
        }
        // Keep built-in virtual manifests (`evui.connect`, `evui.amap`) metadata clean across daemon upgrades,
        // and sync standalone icons into Tesla App Launcher (`•••`) for all installed apps!
        for builtin_id in ["evui.connect", "evui.amap"] {
            if state.index.installed_manifests.contains_key(builtin_id)
                && let Some((m, _, _)) = state.catalog.get(builtin_id).cloned()
            {
                state.index.installed_manifests.insert(builtin_id.into(), m);
            }
        }
        for m in state.index.installed_manifests.values() {
            launcher_sync::register_standalone_launcher_icon(m, bind_port);
        }

        // Re-acquire exclusive slots & start companion services on EVERY normal boot (first boot AND reboots!)
        if state.safe_mode.is_none() {
            let enabled_ids: Vec<String> = state.index.enabled_switches.iter().cloned().collect();
            for sw_id in enabled_ids {
                let slot_opt = state
                    .index
                    .installed_manifests
                    .get(&sw_id)
                    .or_else(|| state.catalog.get(&sw_id).map(|(m, _, _)| m))
                    .and_then(|m| m.provides_slot);
                if let Some(slot) = slot_opt {
                    let _ = state.runtime.try_acquire_slot(slot, &sw_id);
                }
                if sw_id == "evui.tailscale" {
                    let _ = state.runtime.apply_ledger_mutation(
                        "evui.tailscale",
                        ResourceKind::TopBarCapsule,
                        "capsule:evui.tailscale",
                        "",
                        "Tailscale 就绪",
                    );
                }
            }

            for (id, m) in state.index.installed_manifests.clone() {
                if m.kind != AppKind::SystemSwitch || state.index.enabled_switches.contains(&id) {
                    let _ = supervisor.start_for_app(&m, &store_root, &run_root);
                }
            }
        }
        state.supervisor = supervisor;
        state
    }

    pub fn ingest_repo_catalog(&mut self, repo_url: &str, cat: evpkg_spec::RepoCatalog) -> usize {
        let first_pub = cat
            .packages
            .first()
            .map(|p| p.signature.publisher_pubkey_hex.clone())
            .unwrap_or_default();
        let repo_is_off = !first_pub.is_empty()
            && self
                .official_pubkey_hex
                .as_deref()
                .is_some_and(|off| off.eq_ignore_ascii_case(&first_pub));
        let count = cat.packages.len();

        for entry in cat.packages {
            let app_id = entry.manifest.app_id.clone();
            if !is_valid_app_id(&app_id) {
                continue;
            }
            let entry_pub = entry.signature.publisher_pubkey_hex.clone();
            let entry_is_off = !entry_pub.is_empty()
                && self
                    .official_pubkey_hex
                    .as_deref()
                    .is_some_and(|off| off.eq_ignore_ascii_case(&entry_pub));

            let should_update_remote = self
                .remote_packages
                .get(&app_id)
                .is_none_or(|existing| {
                    !repo_manager::is_newer_version(
                        &entry.manifest.version,
                        &existing.entry.manifest.version,
                    )
                });

            if should_update_remote {
                self.remote_packages.insert(
                    app_id.clone(),
                    RemotePackageSource {
                        repo_url: repo_url.to_owned(),
                        publisher_pubkey_hex: entry_pub,
                        is_official: entry_is_off,
                        entry: entry.clone(),
                    },
                );
            }
            self.catalog
                .entry(app_id)
                .or_insert_with(|| (entry.manifest, entry_is_off, None));
        }

        self.repos.retain(|r| r.url != repo_url);
        self.repos.push(SubscribedRepoRecord {
            url: repo_url.to_owned(),
            repo_id: cat.repo_id,
            repo_name: cat.repo_name,
            publisher_pubkey_hex: first_pub,
            package_count: count,
            is_official: repo_is_off,
            last_synced_epoch_s: now_epoch_s(),
        });
        count
    }

    pub fn sync_runtime_to_index_and_persist(&mut self) {
        self.index.permission_grants = self.runtime.permission_grants.clone();
        self.index.top_capsule_globally_enabled = self.runtime.top_capsule_globally_enabled;
        self.persist_index();
    }

    pub fn persist_index(&self) {
        let path = self.store_root.join("state/index.json");
        if let Ok(raw) = serde_json::to_vec_pretty(&self.index) {
            let tmp = self.store_root.join("state/index.json.tmp");
            if std::fs::write(&tmp, raw).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    pub fn send_qtcar_command(&self, json_cmd: String) {
        if let Some(tx) = &self.vehicle_tx {
            let _ = tx.send(json_cmd);
        }
    }

    pub fn apply_rollback_ops_to_qtcar(&self, ops: &[RollbackOperation]) {
        for op in ops {
            if op.kind == ResourceKind::DataValueOverride {
                let cmd = serde_json::json!({
                    "cmd": "set_dv",
                    "key": op.resource_key,
                    "value": op.restore_value,
                })
                .to_string();
                self.send_qtcar_command(cmd);
            }
        }
    }

    pub fn apply_power_protection_action(&mut self, action: PowerProtectionAction) {
        match action {
            PowerProtectionAction::FreezeThirdPartyProcesses
            | PowerProtectionAction::LowBatteryEmergencyFreeze => {
                if action == PowerProtectionAction::LowBatteryEmergencyFreeze {
                    self.index.enabled_switches.remove("evui.keep-awake");
                }
                self.supervisor.set_all_frozen(true);
            }
            PowerProtectionAction::ResumeNormal | PowerProtectionAction::KeepAwakeLeaseActive => {
                self.supervisor.set_all_frozen(false);
            }
        }
    }

    pub fn current_top_capsule_text(&self) -> Option<String> {
        if !self.runtime.top_capsule_globally_enabled || self.runtime.service_stealth_mode {
            return None;
        }
        self.runtime
            .ledger
            .values()
            .find(|e| e.kind == ResourceKind::TopBarCapsule && !e.applied_value.is_empty())
            .map(|e| e.applied_value.clone())
    }

    pub fn read_app_config(&self, app_id: &str) -> serde_json::Value {
        if !is_valid_app_id(app_id) {
            return serde_json::json!({});
        }
        let p = self.store_root.join("data").join(app_id).join("config.json");
        std::fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| serde_json::json!({}))
    }

    pub fn merge_app_config(&self, app_id: &str, patch: serde_json::Value) -> Result<serde_json::Value, &'static str> {
        if !is_valid_app_id(app_id) {
            return Err("invalid_app_id");
        }
        let mut current = self.read_app_config(app_id);
        if let (Some(cur_map), Some(patch_map)) = (current.as_object_mut(), patch.as_object()) {
            for (k, v) in patch_map {
                cur_map.insert(k.clone(), v.clone());
            }
        }
        let dir = self.store_root.join("data").join(app_id);
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(raw) = serde_json::to_vec_pretty(&current) {
            let _ = std::fs::write(dir.join("config.json"), raw);
        }
        Ok(current)
    }

    pub fn quarantine_and_install_evpkg(
        &mut self,
        archive_bytes: &[u8],
        signature: Option<&SignedEnvelope>,
        is_official_key: bool,
        owner_confirmed_yellow: bool,
    ) -> Result<SecurityReport, (u16, SecurityReport)> {
        if let Some(env) = signature {
            let pin = if is_official_key {
                self.official_pubkey_hex.as_deref()
            } else {
                None
            };
            if let Err(e) = verify_payload_ed25519(archive_bytes, env, pin) {
                return Err((422, single_error_report("unknown", "G0_ED25519_INVALID", format!("Ed25519 数字签名校验失败: {e}"))));
            }
        }

        let (manifest, report) = match scan_evpkg_archive_bytes(archive_bytes, is_official_key) {
            Ok(pair) => pair,
            Err(err) => {
                return Err((422, single_error_report("invalid.evpkg", "G1_CORRUPT_ARCHIVE", err)));
            }
        };

        if !is_valid_app_id(&manifest.app_id) {
            return Err((422, single_error_report(&manifest.app_id, "G1_INVALID_APP_ID", "非法的 app_id 格式".into())));
        }

        if report.verdict == ScanVerdict::BlockedRed {
            return Err((422, report));
        }
        if report.verdict == ScanVerdict::ConfirmYellow && !owner_confirmed_yellow {
            return Err((202, report));
        }

        self.supervisor
            .stop_app(&manifest.app_id, &self.store_root, &self.run_root, false);

        let app_dir = self.store_root.join("apps").join(&manifest.app_id);
        let rollback_dir = self.store_root.join("rollbacks").join(&manifest.app_id);
        if app_dir.exists() {
            let _ = std::fs::remove_dir_all(&rollback_dir);
            let _ = std::fs::rename(&app_dir, &rollback_dir);
        }

        std::fs::create_dir_all(&app_dir).ok();
        std::fs::create_dir_all(self.store_root.join("data").join(&manifest.app_id)).ok();
        std::fs::create_dir_all(self.run_root.join("inst").join(&manifest.app_id)).ok();

        let mut archive = Archive::new(GzDecoder::new(archive_bytes));
        if let Ok(entries) = archive.entries() {
            for mut entry in entries.flatten() {
                if let Ok(p) = entry.path() {
                    let rel = p.to_string_lossy().trim_start_matches("./").to_owned();
                    if !is_safe_rel_subpath(&rel) {
                        continue;
                    }
                    let dest = app_dir.join(&rel);
                    if entry.header().entry_type().is_dir() {
                        let _ = std::fs::create_dir_all(&dest);
                    } else if entry.header().entry_type().is_file() {
                        if let Some(parent) = dest.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let mut content = Vec::new();
                        if entry.read_to_end(&mut content).is_ok() {
                            let _ = std::fs::write(&dest, content);
                        }
                    }
                }
            }
        }

        if self.safe_mode.is_none()
            && !self.runtime.service_stealth_mode
            && (manifest.kind != AppKind::SystemSwitch
                || self.index.enabled_switches.contains(&manifest.app_id))
        {
            let _ = self
                .supervisor
                .start_for_app(&manifest, &self.store_root, &self.run_root);
        }

        let is_new_install = !self.index.installed_manifests.contains_key(&manifest.app_id);
        if is_new_install {
            *self.index.download_bumps.entry(manifest.app_id.clone()).or_insert(0) += 1;
        }
        launcher_sync::register_standalone_launcher_icon(&manifest, self.bind_port);

        self.catalog.insert(
            manifest.app_id.clone(),
            (manifest.clone(), is_official_key, None),
        );
        self.index
            .installed_manifests
            .insert(manifest.app_id.clone(), manifest);
        self.persist_index();
        Ok(report)
    }

    pub fn rollback_app_to_previous(&mut self, app_id: &str) -> bool {
        if !is_valid_app_id(app_id) {
            return false;
        }
        let app_dir = self.store_root.join("apps").join(app_id);
        let rollback_dir = self.store_root.join("rollbacks").join(app_id);
        if !rollback_dir.exists() {
            return false;
        }
        self.supervisor
            .stop_app(app_id, &self.store_root, &self.run_root, false);
        let _ = std::fs::remove_dir_all(&app_dir);
        if std::fs::rename(&rollback_dir, &app_dir).is_ok() {
            if let Ok(raw) = std::fs::read(app_dir.join("evpkg.json"))
                && let Ok(m) = serde_json::from_slice::<EvpkgManifest>(&raw)
            {
                if self.safe_mode.is_none() && !self.runtime.service_stealth_mode {
                    let _ = self
                        .supervisor
                        .start_for_app(&m, &self.store_root, &self.run_root);
                }
                self.index.installed_manifests.insert(app_id.to_owned(), m.clone());
                self.catalog
                    .insert(app_id.to_owned(), (m, app_id.starts_with("evui."), None));
                self.persist_index();
            }
            return true;
        }
        false
    }
}

fn single_error_report(app_id: &str, rule_id: &str, msg: String) -> SecurityReport {
    SecurityReport {
        app_id: app_id.into(),
        verdict: ScanVerdict::BlockedRed,
        inspected_files: 0,
        total_uncompressed_bytes: 0,
        tier1_body_disclosures: vec![],
        tier2_privacy_disclosures: vec![],
        approved_egress_domains: vec![],
        findings: vec![evuios_scanner::ScanFinding {
            gate: 1,
            severity: evuios_scanner::FindingSeverity::RedBlock,
            file_path: "evpkg.json".into(),
            rule_id: rule_id.into(),
            message_zh: msg,
        }],
    }
}

fn seed_builtin_catalog() -> BTreeMap<String, (EvpkgManifest, bool, Option<Vec<u8>>)> {
    let mut map = BTreeMap::new();
    let items = vec![
        (
            EvpkgManifest {
                schema: EVPKG_SCHEMA_V1.into(),
                app_id: "evui.connect".into(),
                name: "EVUI 互联".into(),
                version: "0.3.0".into(),
                author: "EVUI Official".into(),
                summary: "无线 CarPlay、CarLife+ 与手机超清投屏".into(),
                category: "projection".into(),
                kind: AppKind::Native,
                driving_policy: DrivingPolicy::AllowInDrive,
                provides_slot: Some(ExclusiveSlot::SoftAp5G),
                capabilities: BTreeSet::from([Capability::UiTopCapsule, Capability::VehicleTelemetryBasic]),
                egress_domains: vec![],
                entry_url: None,
                required_entitlement: Some("evui.pro".into()),
                declarative_ui: vec![],
                store: StoreMetadata {
                    description: "专为特斯拉大屏打造的原生无线互联引擎。内置无线 Apple CarPlay、Android CarLife+ 与原生投屏通道，采用车机 AMD Radeon Vega 显卡硬件解码直出画面，并支持车载 5GHz 投屏专网热点（手机保持 5G 移动数据不断网）。".into(),
                    changelog: "• 独立桌面图标直达，支持固定在车机底部 Dock 栏\n• 动态识别休眠唤醒后无线网卡序号，一键开关 5GHz 投屏热点\n• 全面同步 EvuiOS 全局主题配色".into(),
                    size_display: "1.5 MB".into(),
                    rating_x10: 49,
                    rating_count: 3420,
                    downloads: 82500,
                    preview_slides: vec![
                        AppPreviewSlide {
                            title: "无线 CarPlay 与 CarLife+ 全屏互联".into(),
                            caption: "上车自动重连，车屏多指触控与方向盘滚轮切歌顺滑跟手".into(),
                            accent: "#3e6ae1".into(),
                            badge: "核心体验".into(),
                        },
                        AppPreviewSlide {
                            title: "5GHz 投屏专网热点不断网".into(),
                            caption: "手机连上车载投屏专网的同时继续走手机 5G 流量上网导航".into(),
                            accent: "#0284c7".into(),
                            badge: "高速专网".into(),
                        },
                        AppPreviewSlide {
                            title: "AMD Radeon 显卡 VA-API 硬解".into(),
                            caption: "60fps 低延迟硬件解码渲染，与车机系统物理双进程隔离".into(),
                            accent: "#059669".into(),
                            badge: "60fps 硬解".into(),
                        },
                    ],
                    featured_reviews: vec![
                        AppReviewItem {
                            author: "上海车主 Leo".into(),
                            car_model: "Model Y 焕新版".into(),
                            stars: 5,
                            date: "2026-12-24".into(),
                            comment: "不用外接任何盒子就能用无线互联，画面清晰度比浏览器转发高一个档次！".into(),
                        },
                        AppReviewItem {
                            author: "苏州车主 晓峰".into(),
                            car_model: "Model 3".into(),
                            stars: 5,
                            date: "2026-12-21".into(),
                            comment: "专网热点不会抢手机 5G 流量这一点太关键了，导航听歌一点不耽误。".into(),
                        },
                    ],
                },
                theme_tokens: None,
            },
            true,
        ),
        (
            EvpkgManifest {
                schema: EVPKG_SCHEMA_V1.into(),
                app_id: "evui.amap".into(),
                name: "高德地图".into(),
                version: "1.4.0".into(),
                author: "EVUI Official".into(),
                summary: "车载大屏导航、红绿灯读秒与实时路况".into(),
                category: "navigation".into(),
                kind: AppKind::WebApp,
                driving_policy: DrivingPolicy::AllowInDrive,
                provides_slot: None,
                capabilities: BTreeSet::from([Capability::NetInternet, Capability::PrivacyLocation]),
                egress_domains: vec!["*.amap.com".into()],
                entry_url: Some("https://m.amap.com/".into()),
                required_entitlement: None,
                declarative_ui: vec![],
                store: StoreMetadata {
                    description: "针对车机大屏触控优化的高德地图快捷应用。安装后自动在车机应用抽屉生成独立高德图标，支持行车全屏路线规划、实时拥堵路况与车道级引导。".into(),
                    changelog: "• 修复车载无边框窗口启动参数，点击秒开\n• 安装后自动注册独立桌面图标".into(),
                    size_display: "0.4 MB".into(),
                    rating_x10: 48,
                    rating_count: 1890,
                    downloads: 64300,
                    preview_slides: vec![
                        AppPreviewSlide {
                            title: "大屏实时路况与路线规划".into(),
                            caption: "熟悉的国内导航播报、区间测速提醒与拥堵躲避".into(),
                            accent: "#2563eb".into(),
                            badge: "出行导航".into(),
                        },
                        AppPreviewSlide {
                            title: "桌面独立图标一指直达".into(),
                            caption: "支持行驶中全程开启，大字号触控按钮方便盲操".into(),
                            accent: "#0ea5e9".into(),
                            badge: "行车可用".into(),
                        },
                    ],
                    featured_reviews: vec![
                        AppReviewItem {
                            author: "宁波车主 陈工".into(),
                            car_model: "Model Y".into(),
                            stars: 5,
                            date: "2026-12-22".into(),
                            comment: "高德的路况和摄像头提醒还是比原车地图准太多了。".into(),
                        },
                    ],
                },
                theme_tokens: None,
            },
            true,
        ),
    ];

    for (m, official) in items {
        map.insert(m.app_id.clone(), (m, official, None));
    }
    map
}

// ============================================================================
// Hardened HTTP/1.1 + Opaque-Origin CORS + Loopback Token Auth Server
// ============================================================================

struct HttpRequest {
    method: String,
    path: String,
    query: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex_str, 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn read_http_request(stream: &mut TcpStream) -> Option<HttpRequest> {
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 4096];
    let hdr_end = loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    };

    let hdr_str = std::str::from_utf8(&buf[..hdr_end]).ok()?;
    let mut lines = hdr_str.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_owned();
    let raw_target = first.next()?;
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.to_owned()),
        None => (raw_target.to_owned(), String::new()),
    };

    let mut headers = BTreeMap::new();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim().to_owned();
            if kl == "content-length" {
                content_len = vt.parse::<usize>().ok()?;
                if content_len > 32 * 1024 * 1024 {
                    return None;
                }
            }
            headers.insert(kl, vt);
        }
    }

    let body_start = hdr_end + 4;
    while buf.len() < body_start + content_len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = buf[body_start..body_start.saturating_add(content_len).min(buf.len())].to_vec();
    Some(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

async fn send_http_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nX-Frame-Options: SAMEORIGIN\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
}

async fn send_cors_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nAccess-Control-Allow-Origin: *\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
}

fn has_valid_hub_token(req: &HttpRequest, st: &EvuiOsAppState) -> bool {
    req.headers
        .get("x-evuios-hub-token")
        .is_some_and(|cand| qr_pocket::verify_pocket_token(&st.hub_token, cand.trim()))
}

fn has_valid_pocket_token(req: &HttpRequest, st: &EvuiOsAppState) -> bool {
    req.headers
        .get("x-evuios-pocket-token")
        .is_some_and(|cand| qr_pocket::verify_pocket_token(&st.pocket_token, cand.trim()))
}

fn has_hub_or_pocket_auth(req: &HttpRequest, st: &EvuiOsAppState) -> bool {
    has_valid_hub_token(req, st) || has_valid_pocket_token(req, st)
}

fn body_action_matches_capability(cap: Capability, action: &str) -> bool {
    match cap {
        Capability::BodyWindowsVent => {
            matches!(action, "" | "vent_windows" | "vent_3pct" | "close_windows")
        }
        Capability::BodyTrunksChargePort => {
            matches!(
                action,
                "" | "open_rear_trunk" | "open_frunk" | "unlock_charge_port" | "open_charge_port"
            )
        }
        Capability::BodyDoorLocks => matches!(action, "" | "lock_doors" | "unlock_doors"),
        _ => false,
    }
}

async fn account_http_call(method: &str, full_url: &str, json_body: Option<&str>) -> Result<Vec<u8>, String> {
    if let Some(rest) = full_url.strip_prefix("http://") {
        let (host_port, path_part) = match rest.split_once('/') {
            Some((hp, p)) => (hp, format!("/{p}")),
            None => (rest, "/".to_owned()),
        };
        let connect_addr = if host_port.contains(':') {
            host_port.to_owned()
        } else {
            format!("{host_port}:80")
        };
        let host_hdr = host_port.split(':').next().unwrap_or(host_port);
        let mut stream = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            TcpStream::connect(&connect_addr),
        )
        .await
        .map_err(|_| "connect timeout".to_owned())?
        .map_err(|e| e.to_string())?;

        let body_bytes = json_body.unwrap_or("").as_bytes();
        let ct = if json_body.is_some() {
            format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body_bytes.len())
        } else {
            String::new()
        };
        let req = format!(
            "{method} {path_part} HTTP/1.0\r\nHost: {host_hdr}\r\nUser-Agent: EvuiOS-CarDaemon/0.2\r\n{ct}Connection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
        if !body_bytes.is_empty() {
            stream.write_all(body_bytes).await.map_err(|e| e.to_string())?;
        }
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.map_err(|e| e.to_string())?;
        let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Err("bad response".into());
        };
        let status_line = String::from_utf8_lossy(&raw[..pos]);
        if !status_line.lines().next().unwrap_or("").contains(" 200 ") {
            return Err(format!("non-200: {}", status_line.lines().next().unwrap_or("")));
        }
        return Ok(raw[pos + 4..].to_vec());
    }

    if full_url.starts_with("https://") {
        let u = full_url.to_owned();
        let m = method.to_owned();
        let b = json_body.map(str::to_owned);
        return tokio::task::spawn_blocking(move || {
            let mut cmd = std::process::Command::new("curl");
            cmd.args(["-fsSL", "--proto", "=https", "--connect-timeout", "3", "--max-time", "6", "-X", &m]);
            if let Some(body_str) = b {
                cmd.args(["-H", "Content-Type: application/json", "--data-raw", &body_str]);
            }
            cmd.arg(&u);
            let out = cmd.output().map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err("https request failed".into());
            }
            Ok(out.stdout)
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    Err("unsupported account url".into())
}

fn is_native_evui_connect_running() -> bool {
    if Path::new("/run/evui-tesla-presenter.sock").exists() {
        return true;
    }
    if let Ok(raw) = std::fs::read_to_string("/run/evui-tesla/daemon.pid")
        && let Ok(pid) = raw.trim().parse::<i32>()
        && pid > 1
    {
        return unsafe { libc::kill(pid, 0) == 0 };
    }
    false
}

/// The hotspot passphrase is owner-specific, so it is read from `state/softap-passphrase` and never hardcoded.
fn render_evui_connect_cockpit_html(store_root: &Path) -> String {
    let passphrase = std::fs::read_to_string(store_root.join("state/softap-passphrase"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未配置".to_owned());
    r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,user-scalable=no" />
<title>EVUI 互联</title>
<link rel="stylesheet" href="/sdk/tesla-v12-oem.css" />
<style>
  body { margin:0; padding:26px 32px; display:flex; flex-direction:column; gap:18px; min-height:100vh; }
  .hdr { display:flex; justify-content:space-between; align-items:center; }
  .hero { background:var(--evui-card); border:1px solid var(--evui-border); border-radius:var(--evui-radius-card); padding:22px 24px; display:flex; justify-content:space-between; align-items:center; gap:16px; }
  .row { background:var(--evui-card); border:1px solid var(--evui-border); border-radius:var(--evui-radius-card); padding:18px 22px; display:flex; justify-content:space-between; align-items:center; gap:16px; }
  .chip { display:inline-flex; align-items:center; gap:6px; padding:4px 10px; border-radius:999px; background:var(--evui-surface); border:1px solid var(--evui-border); font-size:12px; color:var(--evui-muted); font-weight:600; }
  .dot { width:8px; height:8px; border-radius:50%; display:inline-block; background:#64748b; }
  .dot.ok { background:var(--evui-success); }
  .sw { width:52px; height:28px; border-radius:999px; padding:3px; background:var(--evui-card-active); display:flex; align-items:center; cursor:pointer; }
  .sw.on { background:var(--evui-primary); justify-content:flex-end; }
  .sw i { width:22px; height:22px; border-radius:50%; background:#fff; display:block; }
  .grid3 { display:grid; grid-template-columns:repeat(3, 1fr); gap:14px; }
  @media (max-width: 820px) { .grid3 { grid-template-columns:1fr; } }
  .tile { background:var(--evui-card); border:1px solid var(--evui-border); border-radius:var(--evui-radius-card); padding:16px 18px; display:flex; flex-direction:column; gap:6px; }
  .toast { position:fixed; top:20px; left:50%; transform:translateX(-50%); padding:9px 18px; border-radius:999px; background:var(--evui-card-active); border:1px solid var(--evui-border); font-size:13px; font-weight:600; display:none; z-index:20; }
</style>
</head>
<body>
  <div id="toast" class="toast"></div>
  <div class="hdr">
    <div>
      <h1 style="margin:0;font-size:22px;">EVUI 互联</h1>
      <div style="font-size:13px;color:var(--evui-muted);margin-top:3px;">无线 CarPlay、CarLife+ 与手机投屏控制台</div>
    </div>
    <div style="display:flex;gap:8px;">
      <button class="evui-oem-btn" onclick="document.getElementById('cp-prefs').style.display='flex'">投屏设置</button>
      <a href="/" class="evui-oem-btn" style="text-decoration:none;">应用商店</a>
    </div>
  </div>

  <!-- 软件级投屏偏好设置弹窗 -->
  <div id="cp-prefs" style="display:none;position:fixed;inset:0;background:rgba(0,0,0,0.68);z-index:40;align-items:center;justify-content:center;padding:20px;">
    <div class="evui-oem-card" style="width:100%;max-width:430px;display:flex;flex-direction:column;gap:14px;">
      <strong style="font-size:18px;">EVUI 互联 · 投屏偏好</strong>
      <div style="display:flex;justify-content:space-between;align-items:center;">
        <span style="font-size:14px;">目标渲染帧率</span>
        <select id="pf-fps" style="height:36px;padding:0 10px;border-radius:8px;background:var(--evui-surface);color:var(--evui-text);border:1px solid var(--evui-border);" onchange="saveCpPref()">
          <option value="60">60 FPS 高帧率</option>
          <option value="30">30 FPS 省流低功耗</option>
        </select>
      </div>
      <div style="display:flex;justify-content:space-between;align-items:center;">
        <span style="font-size:14px;">默认画面布局</span>
        <select id="pf-layout" style="height:36px;padding:0 10px;border-radius:8px;background:var(--evui-surface);color:var(--evui-text);border:1px solid var(--evui-border);" onchange="saveCpPref()">
          <option value="split">保留左侧车况卡片</option>
          <option value="full">沉浸全屏显示</option>
        </select>
      </div>
      <div style="display:flex;justify-content:space-between;align-items:center;">
        <span style="font-size:14px;">打转向灯自动让出盲区影像</span>
        <select id="pf-turn" style="height:36px;padding:0 10px;border-radius:8px;background:var(--evui-surface);color:var(--evui-text);border:1px solid var(--evui-border);" onchange="saveCpPref()">
          <option value="on">自动让出</option>
          <option value="off">保持投屏</option>
        </select>
      </div>
      <div style="display:flex;justify-content:flex-end;">
        <button class="evui-oem-btn evui-oem-btn-primary" onclick="document.getElementById('cp-prefs').style.display='none'">完成</button>
      </div>
    </div>
  </div>

  <div class="hero">
    <div>
      <div style="display:flex;align-items:center;gap:10px;">
        <strong style="font-size:18px;">原生投屏服务</strong>
        <span class="chip" id="st-chip"><span class="dot"></span>检测中</span>
      </div>
      <div style="font-size:13px;color:var(--evui-muted);margin-top:5px;">手机连接后画面将通过车机显卡直接输出至车载屏幕</div>
    </div>
    <button id="btn-run" class="evui-oem-btn evui-oem-btn-primary" onclick="toggleRun()">启动服务</button>
  </div>

  <div class="row">
    <div>
      <div style="font-size:16px;font-weight:600;">5GHz 投屏专网热点</div>
      <div style="font-size:13px;color:var(--evui-muted);margin-top:3px;">开启高速投屏热点（手机保持自身 5G 流量上网不断网）</div>
    </div>
    <div id="sw-ap" class="sw" onclick="toggleAp()"><i></i></div>
  </div>

  <div id="ap-box" class="evui-oem-card" style="display:none;gap:28px;flex-wrap:wrap;background:var(--evui-surface);">
    <div><div style="font-size:12px;color:var(--evui-muted);">热点名称 (SSID)</div><div id="ap-ssid" style="font-size:16px;font-weight:700;margin-top:4px;font-family:monospace;">EVUI-Tesla-5G</div></div>
    <div><div style="font-size:12px;color:var(--evui-muted);">热点密码</div><div style="font-size:16px;font-weight:700;margin-top:4px;font-family:monospace;">__EVUIOS_SOFTAP_PASSPHRASE__</div></div>
    <div><div style="font-size:12px;color:var(--evui-muted);">投屏网关</div><div id="ap-ip" style="font-size:16px;font-weight:700;margin-top:4px;font-family:monospace;">192.168.49.1</div></div>
  </div>

  <div class="grid3">
    <div class="tile"><div style="font-size:12px;color:var(--evui-muted);font-weight:600;">Apple CarPlay</div><div id="s-cp" style="font-size:18px;font-weight:700;">未启动</div><div style="font-size:12px;color:var(--evui-muted);">连接热点后在 iPhone 选择连接</div></div>
    <div class="tile"><div style="font-size:12px;color:var(--evui-muted);font-weight:600;">CarLife+ / 安卓投屏</div><div id="s-cl" style="font-size:18px;font-weight:700;">未启动</div><div style="font-size:12px;color:var(--evui-muted);">支持无线直连与多指触控回传</div></div>
    <div class="tile"><div style="font-size:12px;color:var(--evui-muted);font-weight:600;">显卡硬件解码</div><div id="s-gpu" style="font-size:18px;font-weight:700;">待机</div><div style="font-size:12px;color:var(--evui-muted);">AMD Radeon VA-API 渲染</div></div>
  </div>

<script>window.__EVUIOS_APP_ID__="evui.connect";</script>
<script src="/sdk/evuios-bridge.js"></script>
<script>
  let NC = {}, toastT = null;
  function showMsg(m) {
    const el = document.getElementById('toast');
    el.textContent = m; el.style.display = 'block';
    clearTimeout(toastT); toastT = setTimeout(() => el.style.display = 'none', 3000);
  }
  async function refresh() {
    const r = await fetch('/api/v1/system/snapshot', { headers: { 'X-EvuiOS-App': 'evui.connect' } });
    if (!r.ok) return;
    const d = await r.json();
    NC = d.native_connect || {};
    const on = !!NC.daemon_running;
    document.getElementById('st-chip').innerHTML = on ? '<span class="dot ok"></span>运行中' : '<span class="dot"></span>未启动';
    const btn = document.getElementById('btn-run');
    btn.textContent = on ? '停止服务' : '启动服务';
    btn.className = on ? 'evui-oem-btn evui-oem-btn-danger' : 'evui-oem-btn evui-oem-btn-primary';
    document.getElementById('sw-ap').classList.toggle('on', !!NC.softap_active);
    document.getElementById('ap-box').style.display = NC.softap_active ? 'flex' : 'none';
    if (NC.softap_ssid) document.getElementById('ap-ssid').textContent = NC.softap_ssid;
    if (NC.softap_ip) document.getElementById('ap-ip').textContent = NC.softap_ip;
    document.getElementById('s-cp').textContent = on ? `就绪 (:${NC.rtsp_port || 7000})` : '未启动';
    document.getElementById('s-cl').textContent = on ? '就绪' : '未启动';
    document.getElementById('s-gpu').textContent = NC.presenter_running ? 'VA-API 已就绪' : (on ? '待机' : '未启动');
  }
  async function toggleRun() {
    const on = !!NC.daemon_running;
    showMsg(on ? '正在停止服务…' : '正在启动服务…');
    const r = await fetch('/api/v1/native-connect/control', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-EvuiOS-App': 'evui.connect' },
      body: JSON.stringify({ action: on ? 'stop' : 'start', enable_softap: !!NC.softap_active })
    });
    const d = await r.json().catch(() => ({}));
    showMsg(d.message || '操作完成');
    refresh();
  }
  async function toggleAp() {
    const next = !NC.softap_active;
    showMsg(next ? '正在开启 5GHz 热点…' : '正在关闭 5GHz 热点…');
    const r = await fetch('/api/v1/native-connect/control', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-EvuiOS-App': 'evui.connect' },
      body: JSON.stringify({ action: 'start', enable_softap: next })
    });
    const d = await r.json().catch(() => ({}));
    showMsg(d.message || '热点状态已更新');
    refresh();
  }
  function saveCpPref() {
    localStorage.setItem('evui.connect.prefs', JSON.stringify({
      fps: document.getElementById('pf-fps').value,
      layout: document.getElementById('pf-layout').value,
      turn: document.getElementById('pf-turn').value
    }));
    showMsg('投屏偏好已保存');
  }
  try {
    const p = JSON.parse(localStorage.getItem('evui.connect.prefs') || '{}');
    if (p.fps) document.getElementById('pf-fps').value = p.fps;
    if (p.layout) document.getElementById('pf-layout').value = p.layout;
    if (p.turn) document.getElementById('pf-turn').value = p.turn;
  } catch (_) {}
  refresh();
  setInterval(refresh, 3000);
</script>
</body>
</html>"#
    .replace("__EVUIOS_SOFTAP_PASSPHRASE__", &escape_html(&passphrase))
}

/// Ensures an opaque-origin hosted app (`X-EvuiOS-App`) cannot impersonate a different `app_id`.
fn check_app_caller_match(req: &HttpRequest, target_app_id: &str) -> bool {
    if !is_valid_app_id(target_app_id) {
        return false;
    }
    match req.headers.get("x-evuios-app") {
        Some(hdr_app) if hdr_app != "evuios.hub" => hdr_app == target_app_id,
        _ => true,
    }
}

async fn proxy_to_private_unix_socket(
    sock_path: &Path,
    method: &str,
    subpath: &str,
    body: &[u8],
) -> Result<Vec<u8>, std::io::Error> {
    let mut us = UnixStream::connect(sock_path).await?;
    let req = format!(
        "{method} /{subpath} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    us.write_all(req.as_bytes()).await?;
    us.write_all(body).await?;
    let mut out = Vec::new();
    us.read_to_end(&mut out).await?;
    Ok(out)
}

async fn stream_mp4_range_plan(
    stream: &mut TcpStream,
    plan_res: Result<sentry_cam::MediaRangePlan, &'static str>,
    is_head: bool,
) {
    match plan_res {
        Ok(sentry_cam::MediaRangePlan::Unsatisfiable { total_len }) => {
            let head = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nAccept-Ranges: bytes\r\nContent-Range: bytes */{total_len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes()).await;
        }
        Ok(plan) => {
            let (path, start, end, total, is_partial) = match plan {
                sentry_cam::MediaRangePlan::Full { path, total_len } => {
                    (path, 0, total_len - 1, total_len, false)
                }
                sentry_cam::MediaRangePlan::Partial {
                    path,
                    start,
                    end,
                    total_len,
                } => (path, start, end, total_len, true),
                sentry_cam::MediaRangePlan::Unsatisfiable { .. } => unreachable!(),
            };
            let content_len = end - start + 1;
            let head = if is_partial {
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {content_len}\r\nConnection: close\r\n\r\n"
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Length: {content_len}\r\nConnection: close\r\n\r\n"
                )
            };
            if stream.write_all(head.as_bytes()).await.is_err() || is_head {
                return;
            }
            use std::io::{Seek, SeekFrom};
            let Ok(mut file) = std::fs::File::open(&path) else {
                return;
            };
            if file.seek(SeekFrom::Start(start)).is_err() {
                return;
            }
            let mut remaining = content_len;
            let mut buf = vec![0u8; 128 * 1024];
            while remaining > 0 {
                let to_read = (remaining as usize).min(buf.len());
                let Ok(n) = file.read(&mut buf[..to_read]) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                if stream.write_all(&buf[..n]).await.is_err() {
                    break;
                }
                remaining -= n as u64;
            }
        }
        Err(msg) => {
            send_http_response(stream, "404 Not Found", "text/plain; charset=utf-8", msg.as_bytes()).await;
        }
    }
}

fn check_privacy_lock_state(
    state: &RwLock<EvuiOsAppState>,
    zone: privacy_guard::ClientZone,
    peer_ip: std::net::IpAddr,
    headers: &BTreeMap<String, String>,
) -> Result<(), Vec<u8>> {
    let mut st = state.write().unwrap();
    check_privacy_or_lock_json(&mut st, zone, peer_ip, headers)
}

fn check_privacy_or_lock_json(
    st: &mut EvuiOsAppState,
    zone: privacy_guard::ClientZone,
    peer_ip: std::net::IpAddr,
    headers: &BTreeMap<String, String>,
) -> Result<(), Vec<u8>> {
    match st.privacy_vault.check_privacy_access(
        &st.index.privacy_lock,
        zone,
        peer_ip,
        headers,
        now_epoch_s(),
    ) {
        privacy_guard::PrivacyGateDecision::Allowed => Ok(()),
        privacy_guard::PrivacyGateDecision::Locked {
            reason,
            message_zh,
            cooldown_remaining_s,
        } => Err(
            serde_json::to_vec(&serde_json::json!({
                "error": "privacy_locked",
                "reason": reason,
                "message": message_zh,
                "cooldown_remaining_s": cooldown_remaining_s,
            }))
            .unwrap_or_default(),
        ),
    }
}

async fn handle_client(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<RwLock<EvuiOsAppState>>,
) {
    let Some(req) = read_http_request(&mut stream).await else {
        return;
    };

    // Only safe app-bridge headers (`Content-Type, X-EvuiOS-App, Range`) are allowed in CORS preflight;
    // privileged `X-EvuiOS-Hub-Token` and `X-EvuiOS-Pocket-Token` are NEVER preflight-approved for cross-origin/opaque iframes.
    if req.method == "OPTIONS" {
        let head = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, X-EvuiOS-App, Range\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(head.as_bytes()).await;
        return;
    }

    // Layer 1 Global Anti-Public-Exposure & Network Boundary Fuse
    let is_pocket_qr_route = req.path.starts_with("/pocket/") || req.path == "/api/v1/pocket/push-url";
    let caller_zone = if is_pocket_qr_route {
        // Still block any public reverse-proxy / tunnel headers even on QR pocket routes!
        if req.headers.contains_key("x-forwarded-for")
            || req.headers.contains_key("forwarded")
            || req.headers.contains_key("cf-connecting-ip")
            || req.headers.contains_key("tailscale-funnel-request")
        {
            state.write().unwrap().privacy_vault.blocked_public_requests += 1;
            send_http_response(
                &mut stream,
                "403 Forbidden",
                "application/json",
                br#"{"error":"public_proxy_blocked"}"#,
            )
            .await;
            return;
        }
        privacy_guard::ClientZone::PhysicalInCar
    } else {
        let remote_en = state.read().unwrap().index.privacy_lock.remote_access_enabled;
        match privacy_guard::classify_request_zone(peer_addr.ip(), &req.headers, remote_en) {
            Ok(z) => z,
            Err(reason_zh) => {
                state.write().unwrap().privacy_vault.blocked_public_requests += 1;
                let body = serde_json::to_vec(&serde_json::json!({
                    "error": "network_exposure_blocked",
                    "message": reason_zh,
                }))
                .unwrap_or_default();
                send_http_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", &body).await;
                return;
            }
        }
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            if !is_in_vehicle_display_peer(peer_addr.ip()) {
                send_http_response(
                    &mut stream,
                    "403 Forbidden",
                    "text/plain; charset=utf-8",
                    b"EvuiOS Car Hub UI is restricted to the in-vehicle display (127.0.0.1 / 192.168.93.141). Please scan the Phone Pocket QR code on the car screen.",
                )
                .await;
                return;
            }
            let rendered = {
                let st = state.read().unwrap();
                EMBEDDED_HUB_HTML_TEMPLATE.replace("__EVUIOS_HUB_TOKEN__", &st.hub_token)
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                rendered.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(rendered.as_bytes()).await;
        }
        ("GET", "/sdk/tesla-v12-oem.css") => {
            let css = {
                let st = state.read().unwrap();
                let tokens = theme_engine::resolve_effective_tokens(
                    &st.index.active_theme_id,
                    st.index.theme_follow_car_day_night,
                    st.vehicle.day_mode,
                    &st.index.installed_manifests,
                );
                theme_engine::render_global_theme_css(&tokens)
            };
            send_cors_response(&mut stream, "200 OK", "text/css; charset=utf-8", css.as_bytes()).await;
        }
        ("GET", "/sdk/evuios-bridge.js") => {
            send_cors_response(&mut stream, "200 OK", "application/javascript; charset=utf-8", EMBEDDED_BRIDGE_JS.as_bytes()).await;
        }
        ("GET", "/healthz") => {
            send_http_response(&mut stream, "200 OK", "application/json", br#"{"status":"ok","os":"EvuiOS"}"#).await;
        }
        ("GET", p) if p.starts_with("/pocket/") => {
            let candidate = p.trim_start_matches("/pocket/").trim_matches('/');
            let html_opt = {
                let st = state.read().unwrap();
                if qr_pocket::verify_pocket_token(&st.pocket_token, candidate) {
                    let ids: Vec<String> = st.index.installed_manifests.keys().cloned().collect();
                    Some(qr_pocket::render_mobile_pocket_html(&st.pocket_token, &ids))
                } else {
                    None
                }
            };
            match html_opt {
                Some(html) => send_http_response(&mut stream, "200 OK", "text/html; charset=utf-8", html.as_bytes()).await,
                None => send_http_response(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", b"Invalid or expired EvuiOS pocket session token").await,
            }
        }
        ("POST", "/api/v1/pocket/push-url") => {
            #[derive(Deserialize)]
            struct Req {
                #[serde(default)]
                token: String,
                url: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let clean_url = parsed.url.trim();
            let safe_url = (clean_url.starts_with("https://") || clean_url.starts_with("http://"))
                && !clean_url.contains('"')
                && !clean_url.contains('<')
                && !clean_url.contains('>');
            let ok = {
                let mut st = state.write().unwrap();
                let authed = has_hub_or_pocket_auth(&req, &st)
                    || qr_pocket::verify_pocket_token(&st.pocket_token, &parsed.token);
                if authed && safe_url {
                    let next_seq = st.pushed_url.as_ref().map(|x| x.seq + 1).unwrap_or(1);
                    st.pushed_url = Some(PushedPocketUrl {
                        seq: next_seq,
                        url: clean_url.to_owned(),
                    });
                    true
                } else {
                    false
                }
            };
            if ok {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"pushed":true}"#).await;
            } else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"forbidden_or_invalid_url"}"#).await;
            }
        }
        ("GET", "/api/v1/state") => {
            let json_opt = {
                let st = state.read().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    None
                } else {
                    let sup: Vec<SupervisedAppStatus> = st.supervisor.snapshot_statuses();
                    let sup_map: BTreeMap<String, &SupervisedAppStatus> =
                        sup.iter().map(|s| (s.app_id.clone(), s)).collect();

                    let packages: Vec<PackageView> = st
                        .catalog
                        .values()
                        .map(|(cat_m, is_off, _)| {
                            let installed_m = st.index.installed_manifests.get(&cat_m.app_id);
                            let effective_m = installed_m.unwrap_or(cat_m).clone();
                            let installed = installed_m.is_some() || effective_m.kind == AppKind::SystemSwitch;
                            let update_ver = if let Some(inst) = installed_m {
                                st.remote_packages
                                    .get(&cat_m.app_id)
                                    .filter(|rem| repo_manager::is_newer_version(&inst.version, &rem.entry.manifest.version))
                                    .map(|rem| rem.entry.manifest.version.clone())
                                    .or_else(|| {
                                        repo_manager::is_newer_version(&inst.version, &cat_m.version)
                                            .then(|| cat_m.version.clone())
                                    })
                            } else {
                                None
                            };
                            let has_local_ui = st
                                .store_root
                                .join("apps")
                                .join(&effective_m.app_id)
                                .join("http/index.html")
                                .is_file();
                            let proc_st = sup_map.get(&effective_m.app_id);
                            PackageView {
                                manifest: effective_m.clone(),
                                is_official: *is_off,
                                installed,
                                enabled: st.index.enabled_switches.contains(&effective_m.app_id),
                                has_rollback: st.store_root.join("rollbacks").join(&effective_m.app_id).exists(),
                                has_local_ui,
                                available_update_version: update_ver,
                                service_running: proc_st.is_some_and(|p| !p.circuit_broken),
                                service_frozen: proc_st.is_some_and(|p| p.frozen),
                            }
                        })
                        .collect();

                    let now_s = now_epoch_s();
                    let sys_snap = car_system::collect_system_snapshot(
                        &st.store_root,
                        st.runtime.active_keep_awake_until_epoch_s,
                        now_s,
                        st.vehicle_bridge_connected,
                        &format!("{:?}", st.vehicle.gear).to_lowercase(),
                    );
                    let themes = theme_engine::list_all_themes(
                        &st.index.active_theme_id,
                        &st.index.installed_manifests,
                        &st.catalog,
                    );
                    Some(
                        serde_json::to_vec(&serde_json::json!({
                            "packages": packages,
                            "themes": themes,
                            "active_theme_id": &st.index.active_theme_id,
                            "theme_follow_car_day_night": st.index.theme_follow_car_day_night,
                            "user_reviews": &st.index.user_reviews,
                            "download_bumps": &st.index.download_bumps,
                            "runtime": &st.runtime,
                            "vehicle": &st.vehicle,
                            "vehicle_bridge_connected": st.vehicle_bridge_connected,
                            "system": sys_snap,
                            "safe_mode": st.safe_mode,
                            "top_capsule_text": st.current_top_capsule_text(),
                            "privacy_dot_active": st.privacy_dot_until_s > now_s,
                            "repos": &st.repos,
                            "pushed_url": &st.pushed_url,
                            "supervised_processes": sup,
                        }))
                        .unwrap_or_default(),
                    )
                }
            };
            match json_opt {
                Some(json) => send_http_response(&mut stream, "200 OK", "application/json", &json).await,
                None => send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await,
            }
        }
        ("GET", "/api/v1/telemetry") => {
            let json = {
                let st = state.read().unwrap();
                serde_json::to_vec(&serde_json::json!({
                    "gear": st.vehicle.gear,
                    "speed_kph": st.vehicle.speed_kph,
                    "battery_soc_percent": st.vehicle.battery_soc_percent,
                    "day_mode": st.vehicle.day_mode,
                    "display_on": st.vehicle.display_on,
                }))
                .unwrap_or_default()
            };
            send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("GET", "/api/v1/telemetry-cors") => {
            let since = query_param(&req.query, "since")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let json = {
                let mut st = state.write().unwrap();
                let active_policy = st
                    .web_windows
                    .active_window()
                    .map(|w| w.driving_policy)
                    .unwrap_or(DrivingPolicy::AllowInDrive);
                let events: Vec<SteeringKeyEvent> = st
                    .steering_events
                    .iter()
                    .filter(|e| e.seq > since)
                    .cloned()
                    .collect();
                serde_json::to_vec(&serde_json::json!({
                    "gear": st.vehicle.gear,
                    "speed_kph": st.vehicle.speed_kph,
                    "battery_soc_percent": st.vehicle.battery_soc_percent,
                    "day_mode": st.vehicle.day_mode,
                    "active_driving_policy": active_policy,
                    "steering_events": events,
                }))
                .unwrap_or_default()
            };
            send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("GET", "/api/v1/app-config") => {
            let app_id = query_param(&req.query, "app_id").unwrap_or_default();
            if !is_valid_app_id(&app_id) {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"invalid_app_id"}"#).await;
                return;
            }
            let allowed_val = {
                let st = state.read().unwrap();
                let authed_admin = has_hub_or_pocket_auth(&req, &st);
                let authed_self = req.headers.get("x-evuios-app").is_some_and(|h| h == &app_id);
                if authed_admin || authed_self {
                    Some(st.read_app_config(&app_id))
                } else {
                    None
                }
            };
            match allowed_val {
                Some(val) => {
                    let json = serde_json::to_vec(&serde_json::json!({ "app_id": app_id, "values": val })).unwrap_or_default();
                    send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
                }
                None => send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"forbidden"}"#).await,
            }
        }
        ("POST", "/api/v1/app-config") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                values: serde_json::Value,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !is_valid_app_id(&parsed.app_id) {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"invalid_app_id"}"#).await;
                return;
            }
            let res = {
                let st = state.write().unwrap();
                let authed_admin = has_hub_or_pocket_auth(&req, &st);
                let authed_self = req.headers.get("x-evuios-app").is_some_and(|h| h == &parsed.app_id);
                if authed_admin || authed_self {
                    st.merge_app_config(&parsed.app_id, parsed.values)
                } else {
                    Err("forbidden")
                }
            };
            match res {
                Ok(merged) => {
                    let json = serde_json::to_vec(&serde_json::json!({ "ok": true, "values": merged })).unwrap_or_default();
                    send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
                }
                Err(code) => {
                    let json = serde_json::to_vec(&serde_json::json!({ "error": code })).unwrap_or_default();
                    send_cors_response(&mut stream, "403 Forbidden", "application/json", &json).await;
                }
            }
        }
        ("POST", "/api/v1/repos/add") => {
            let store_root_opt = {
                let st = state.read().unwrap();
                if !has_hub_or_pocket_auth(&req, &st) {
                    None
                } else {
                    Some(st.store_root.clone())
                }
            };
            let Some(sr) = store_root_opt else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"auth_required"}"#).await;
                return;
            };
            #[derive(Deserialize)]
            struct Req {
                url: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let url = parsed.url.trim().to_owned();
            match repo_manager::fetch_repo_catalog(&url, Some(&sr)).await {
                Ok(cat) => {
                    let count = {
                        let mut st = state.write().unwrap();
                        if !st.index.subscribed_repo_urls.contains(&url) {
                            st.index.subscribed_repo_urls.push(url.clone());
                            st.persist_index();
                        }
                        st.ingest_repo_catalog(&url, cat)
                    };
                    let json = serde_json::to_vec(&serde_json::json!({"ok": true, "synced_packages": count})).unwrap();
                    send_http_response(&mut stream, "200 OK", "application/json", &json).await;
                }
                Err(e) => {
                    let json = serde_json::to_vec(&serde_json::json!({"error": e})).unwrap();
                    send_http_response(&mut stream, "422 Unprocessable Entity", "application/json", &json).await;
                }
            }
        }
        ("POST", "/api/v1/repos/sync") => {
            let auth_info = {
                let st = state.read().unwrap();
                if !has_hub_or_pocket_auth(&req, &st) {
                    None
                } else {
                    let urls: Vec<String> = st.repos.iter().map(|r| r.url.clone()).collect();
                    Some((urls, st.store_root.clone()))
                }
            };
            let Some((urls, sr)) = auth_info else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"auth_required"}"#).await;
                return;
            };
            let mut total = 0usize;
            for u in urls {
                if let Ok(cat) = repo_manager::fetch_repo_catalog(&u, Some(&sr)).await {
                    total += state.write().unwrap().ingest_repo_catalog(&u, cat);
                }
            }
            let json = serde_json::to_vec(&serde_json::json!({"ok": true, "synced_packages": total})).unwrap();
            send_http_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("POST", "/api/v1/toggle-switch") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                #[serde(default)]
                force: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !is_valid_app_id(&parsed.app_id) {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"invalid_app_id"}"#).await;
                return;
            }
            let (status, payload) = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    ("403 Forbidden", br#"{"error":"hub_token_required"}"#.to_vec())
                } else {
                    let manifest_opt = st
                        .index
                        .installed_manifests
                        .get(&parsed.app_id)
                        .cloned()
                        .or_else(|| st.catalog.get(&parsed.app_id).map(|(m, _, _)| m.clone()));
                    let slot_opt = manifest_opt.as_ref().and_then(|m| m.provides_slot);
                    let currently_on = st.index.enabled_switches.contains(&parsed.app_id);

                    if currently_on {
                        st.index.enabled_switches.remove(&parsed.app_id);
                        let store_root = st.store_root.clone();
                        let run_root = st.run_root.clone();
                        st.supervisor.stop_app(&parsed.app_id, &store_root, &run_root, true);
                        let rolled_back = st.runtime.rollback_all_for_app(&parsed.app_id);
                        st.apply_rollback_ops_to_qtcar(&rolled_back);
                        st.persist_index();
                        (
                            "200 OK",
                            serde_json::to_vec(&serde_json::json!({"enabled": false, "rolled_back": rolled_back})).unwrap(),
                        )
                    } else if let Some(slot) = slot_opt {
                        match st.runtime.try_acquire_slot(slot, &parsed.app_id) {
                            SlotAcquireOutcome::Granted => {
                                st.index.enabled_switches.insert(parsed.app_id.clone());
                                if slot == ExclusiveSlot::KeepAwake {
                                    let cfg = st.read_app_config(&parsed.app_id);
                                    let mins = cfg
                                        .get("duration_minutes")
                                        .and_then(|v| {
                                            v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                                        })
                                        .unwrap_or(120)
                                        .clamp(5, 480);
                                    st.runtime.active_keep_awake_until_epoch_s = Some(now_epoch_s() + mins * 60);
                                }
                                if let Some(m) = &manifest_opt {
                                    let sr = st.store_root.clone();
                                    let rr = st.run_root.clone();
                                    let _ = st.supervisor.start_for_app(m, &sr, &rr);
                                }
                                st.persist_index();
                                ("200 OK", br#"{"enabled":true}"#.to_vec())
                            }
                            conflict @ SlotAcquireOutcome::Conflict { .. } if !parsed.force => (
                                "409 Conflict",
                                serde_json::to_vec(&serde_json::json!({ "conflict": conflict })).unwrap(),
                            ),
                            SlotAcquireOutcome::Conflict { .. } => {
                                let (displaced, rolled_back) = st.runtime.force_switch_slot(slot, &parsed.app_id);
                                if let Some(old) = &displaced {
                                    st.index.enabled_switches.remove(old);
                                    let sr = st.store_root.clone();
                                    let rr = st.run_root.clone();
                                    st.supervisor.stop_app(old, &sr, &rr, true);
                                }
                                st.apply_rollback_ops_to_qtcar(&rolled_back);
                                st.index.enabled_switches.insert(parsed.app_id.clone());
                                if let Some(m) = &manifest_opt {
                                    let sr = st.store_root.clone();
                                    let rr = st.run_root.clone();
                                    let _ = st.supervisor.start_for_app(m, &sr, &rr);
                                }
                                st.persist_index();
                                (
                                    "200 OK",
                                    serde_json::to_vec(&serde_json::json!({
                                        "enabled": true,
                                        "displaced": displaced,
                                        "rolled_back": rolled_back
                                    }))
                                    .unwrap(),
                                )
                            }
                        }
                    } else {
                        st.index.enabled_switches.insert(parsed.app_id);
                        if let Some(m) = &manifest_opt {
                            let sr = st.store_root.clone();
                            let rr = st.run_root.clone();
                            let _ = st.supervisor.start_for_app(m, &sr, &rr);
                        }
                        st.persist_index();
                        ("200 OK", br#"{"enabled":true}"#.to_vec())
                    }
                }
            };
            send_http_response(&mut stream, status, "application/json", &payload).await;
        }
        ("POST", "/api/v1/install") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                #[serde(default)]
                owner_confirmed: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !is_valid_app_id(&parsed.app_id) {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"invalid_app_id"}"#).await;
                return;
            }

            let auth_check = {
                let st = state.read().unwrap();
                if !has_hub_or_pocket_auth(&req, &st) {
                    None
                } else {
                    Some((st.remote_packages.get(&parsed.app_id).cloned(), st.store_root.clone()))
                }
            };
            let Some((remote_candidate, sr)) = auth_check else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"auth_required"}"#).await;
                return;
            };

            if let Some(rem) = remote_candidate {
                match repo_manager::download_and_verify_repo_package(
                    &rem.repo_url,
                    &rem.publisher_pubkey_hex,
                    &rem.entry,
                    Some(&sr),
                )
                .await
                {
                    Ok(archive_bytes) => {
                        let (status, payload) = {
                            let mut st = state.write().unwrap();
                            match st.quarantine_and_install_evpkg(
                                &archive_bytes,
                                Some(&rem.entry.signature),
                                rem.is_official,
                                parsed.owner_confirmed,
                            ) {
                                Ok(rep) => ("200 OK", serde_json::to_vec(&serde_json::json!({"installed": true, "report": rep})).unwrap()),
                                Err((422, rep)) => ("422 Unprocessable Entity", serde_json::to_vec(&serde_json::json!({"report": rep})).unwrap()),
                                Err((_, rep)) => ("202 Accepted", serde_json::to_vec(&serde_json::json!({"report": rep})).unwrap()),
                            }
                        };
                        send_http_response(&mut stream, status, "application/json", &payload).await;
                        return;
                    }
                    Err(err_msg) => {
                        let rep = single_error_report(&parsed.app_id, "G0_REPO_VERIFY_FAILED", err_msg);
                        let payload = serde_json::to_vec(&serde_json::json!({"report": rep})).unwrap();
                        send_http_response(&mut stream, "422 Unprocessable Entity", "application/json", &payload).await;
                        return;
                    }
                }
            }

            let (status, payload) = {
                let mut st = state.write().unwrap();
                if let Some((m, is_off, raw_pkg)) = st.catalog.get(&parsed.app_id).cloned() {
                    if let Some(archive_bytes) = raw_pkg {
                        match st.quarantine_and_install_evpkg(&archive_bytes, None, is_off, parsed.owner_confirmed) {
                            Ok(rep) => ("200 OK", serde_json::to_vec(&serde_json::json!({"installed": true, "report": rep})).unwrap()),
                            Err((422, rep)) => ("422 Unprocessable Entity", serde_json::to_vec(&serde_json::json!({"report": rep})).unwrap()),
                            Err((_, rep)) => ("202 Accepted", serde_json::to_vec(&serde_json::json!({"report": rep})).unwrap()),
                        }
                    } else if !is_off && !parsed.owner_confirmed {
                        let rep = SecurityReport {
                            app_id: m.app_id.clone(),
                            verdict: ScanVerdict::ConfirmYellow,
                            inspected_files: 1,
                            total_uncompressed_bytes: 512,
                            tier1_body_disclosures: vec![],
                            tier2_privacy_disclosures: vec![],
                            approved_egress_domains: m.egress_domains.clone(),
                            findings: vec![],
                        };
                        ("202 Accepted", serde_json::to_vec(&serde_json::json!({"report": rep})).unwrap())
                    } else {
                        launcher_sync::register_standalone_launcher_icon(&m, st.bind_port);
                        *st.index.download_bumps.entry(m.app_id.clone()).or_insert(0) += 1;
                        st.index.installed_manifests.insert(m.app_id.clone(), m);
                        st.persist_index();
                        ("200 OK", br#"{"installed":true}"#.to_vec())
                    }
                } else {
                    ("404 Not Found", br#"{"error":"unknown_app"}"#.to_vec())
                }
            };
            send_http_response(&mut stream, status, "application/json", &payload).await;
        }
        ("POST", "/api/v1/install-evpkg") => {
            #[derive(Deserialize)]
            struct Req {
                archive_hex: String,
                #[serde(default)]
                signature: Option<SignedEnvelope>,
                #[serde(default)]
                is_official_key: bool,
                #[serde(default)]
                owner_confirmed: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let Ok(archive_bytes) = hex::decode(parsed.archive_hex.trim()) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_hex"}"#).await;
                return;
            };
            let (status, payload) = {
                let mut st = state.write().unwrap();
                if !has_hub_or_pocket_auth(&req, &st) {
                    ("403 Forbidden", br#"{"error":"auth_required"}"#.to_vec())
                } else {
                    // Never allow unverified unsigned uploads to claim `is_official_key = true`!
                    let verified_official = parsed.is_official_key && parsed.signature.is_some() && st.official_pubkey_hex.is_some();
                    match st.quarantine_and_install_evpkg(
                        &archive_bytes,
                        parsed.signature.as_ref(),
                        verified_official,
                        parsed.owner_confirmed,
                    ) {
                        Ok(rep) => ("200 OK", serde_json::to_vec(&serde_json::json!({"installed": true, "report": rep})).unwrap()),
                        Err((422, rep)) => ("422 Unprocessable Entity", serde_json::to_vec(&serde_json::json!({"installed": false, "report": rep})).unwrap()),
                        Err((_, rep)) => ("202 Accepted", serde_json::to_vec(&serde_json::json!({"installed": false, "report": rep})).unwrap()),
                    }
                }
            };
            send_http_response(&mut stream, status, "application/json", &payload).await;
        }
        ("POST", "/api/v1/uninstall") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !is_valid_app_id(&parsed.app_id) {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"invalid_app_id"}"#).await;
                return;
            }
            let authed = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    false
                } else {
                    let sr = st.store_root.clone();
                    let rr = st.run_root.clone();
                    st.supervisor.stop_app(&parsed.app_id, &sr, &rr, true);
                    st.index.installed_manifests.remove(&parsed.app_id);
                    st.index.enabled_switches.remove(&parsed.app_id);
                    st.runtime.permission_grants.remove(&parsed.app_id);
                    if st.index.active_theme_id == parsed.app_id {
                        st.index.active_theme_id = default_theme_id();
                    }
                    launcher_sync::unregister_standalone_launcher_icon(&parsed.app_id);
                    let ops = st.runtime.rollback_all_for_app(&parsed.app_id);
                    st.apply_rollback_ops_to_qtcar(&ops);
                    let _ = std::fs::remove_dir_all(sr.join("apps").join(&parsed.app_id));
                    st.sync_runtime_to_index_and_persist();
                    true
                }
            };
            if authed {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"uninstalled":true}"#).await;
            } else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await;
            }
        }
        ("POST", "/api/v1/rollback") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !is_valid_app_id(&parsed.app_id) {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"invalid_app_id"}"#).await;
                return;
            }
            let res = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    None
                } else {
                    Some(st.rollback_app_to_previous(&parsed.app_id))
                }
            };
            match res {
                Some(ok) => {
                    let body = serde_json::to_vec(&serde_json::json!({ "rolled_back": ok })).unwrap();
                    send_http_response(&mut stream, "200 OK", "application/json", &body).await;
                }
                None => send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await,
            }
        }
        ("POST", "/api/v1/stealth") => {
            #[derive(Deserialize)]
            struct Req {
                enabled: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let authed = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    false
                } else {
                    st.runtime.service_stealth_mode = parsed.enabled;
                    let sr = st.store_root.clone();
                    let rr = st.run_root.clone();
                    if parsed.enabled {
                        st.supervisor.stop_all(&sr, &rr);
                        st.web_windows.close_active_window();
                    } else if st.safe_mode.is_none() {
                        let manifests = st.index.installed_manifests.clone();
                        let enabled_sw = st.index.enabled_switches.clone();
                        for (id, m) in manifests {
                            if m.kind != AppKind::SystemSwitch || enabled_sw.contains(&id) {
                                let _ = st.supervisor.start_for_app(&m, &sr, &rr);
                            }
                        }
                    }
                    true
                }
            };
            if authed {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
            } else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await;
            }
        }
        ("POST", "/api/v1/capsule-pref") => {
            #[derive(Deserialize)]
            struct Req {
                enabled: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let authed = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    false
                } else {
                    st.runtime.top_capsule_globally_enabled = parsed.enabled;
                    st.sync_runtime_to_index_and_persist();
                    true
                }
            };
            if authed {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
            } else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await;
            }
        }
        ("POST", "/api/v1/launch-external") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                #[serde(default)]
                url: Option<String>,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !check_app_caller_match(&req, &parsed.app_id) {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"app_id_mismatch"}"#).await;
                return;
            }
            let res = {
                let mut st = state.write().unwrap();
                let sr = st.store_root.clone();
                let m_opt = st
                    .index
                    .installed_manifests
                    .get(&parsed.app_id)
                    .cloned()
                    .or_else(|| st.catalog.get(&parsed.app_id).map(|(m, _, _)| m.clone()));
                match m_opt {
                    Some(m) => st.web_windows.launch_external_webapp(&m, parsed.url.as_deref(), &sr),
                    None => Err("unknown_app".into()),
                }
            };
            match res {
                Ok(win) => {
                    let json = serde_json::to_vec(&serde_json::json!({"ok": true, "window": win})).unwrap();
                    send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
                }
                Err(e) => {
                    let json = serde_json::to_vec(&serde_json::json!({"error": e})).unwrap();
                    send_cors_response(&mut stream, "422 Unprocessable Entity", "application/json", &json).await;
                }
            }
        }
        ("POST", "/api/v1/close-external") => {
            let closed = state.write().unwrap().web_windows.close_active_window();
            let json = serde_json::to_vec(&serde_json::json!({"closed": closed})).unwrap();
            send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("POST", "/api/v1/bridge/privacy") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                capability: Capability,
                #[serde(default)]
                foreground: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_request"}"#).await;
                return;
            };
            if !check_app_caller_match(&req, &parsed.app_id) {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"app_id_mismatch"}"#).await;
                return;
            }
            let resp_res: Result<PrivacyDataResponse, String> = {
                let mut st = state.write().unwrap();
                let declared = st
                    .index
                    .installed_manifests
                    .get(&parsed.app_id)
                    .is_some_and(|m| m.capabilities.contains(&parsed.capability));
                if !declared {
                    Err(format!("应用 '{}' 未在 evpkg.json 声明权限 {:?}", parsed.app_id, parsed.capability))
                } else {
                    let r = st.runtime.read_tier2_privacy_data(
                        &parsed.app_id,
                        parsed.capability,
                        parsed.foreground,
                        &st.vehicle,
                    );
                    if matches!(r, PrivacyDataResponse::RealValue { show_privacy_dot: true, .. }) {
                        st.privacy_dot_until_s = now_epoch_s() + 12;
                    }
                    Ok(r)
                }
            };
            match resp_res {
                Ok(resp) => {
                    let json = serde_json::to_vec(&resp).unwrap_or_default();
                    send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
                }
                Err(msg) => {
                    let json = serde_json::to_vec(&serde_json::json!({"error": msg})).unwrap();
                    send_cors_response(&mut stream, "403 Forbidden", "application/json", &json).await;
                }
            }
        }
        ("POST", "/api/v1/bridge/body-action") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                capability: Capability,
                #[serde(default)]
                action: String,
                #[serde(default)]
                foreground: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_request"}"#).await;
                return;
            };
            if !check_app_caller_match(&req, &parsed.app_id) {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"app_id_mismatch"}"#).await;
                return;
            }
            if !body_action_matches_capability(parsed.capability, &parsed.action) {
                send_cors_response(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    br#"{"error":"action_capability_mismatch"}"#,
                )
                .await;
                return;
            }
            let dec_opt: Option<BodyControlDecision> = {
                let st = state.read().unwrap();
                let declared = st
                    .index
                    .installed_manifests
                    .get(&parsed.app_id)
                    .is_some_and(|m| m.capabilities.contains(&parsed.capability));
                if !declared {
                    None
                } else {
                    let d = st.runtime.check_tier1_body_action(
                        &parsed.app_id,
                        parsed.capability,
                        parsed.foreground,
                        &st.vehicle,
                    );
                    if d == BodyControlDecision::Allowed && !parsed.action.is_empty() {
                        let cmd = serde_json::json!({
                            "cmd": "body_action",
                            "action": parsed.action,
                        })
                        .to_string();
                        st.send_qtcar_command(cmd);
                    }
                    Some(d)
                }
            };
            let Some(dec) = dec_opt else {
                send_cors_response(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    br#"{"error":"undeclared_capability"}"#,
                )
                .await;
                return;
            };
            let status = match dec {
                BodyControlDecision::Allowed => "200 OK",
                _ => "403 Forbidden",
            };
            let json = serde_json::to_vec(&dec).unwrap_or_default();
            send_cors_response(&mut stream, status, "application/json", &json).await;
        }
        ("POST", "/api/v1/bridge/ledger") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                key: String,
                desired_value: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !check_app_caller_match(&req, &parsed.app_id) {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"app_id_mismatch"}"#).await;
                return;
            }
            let res = {
                let mut st = state.write().unwrap();
                let has_cap = st
                    .index
                    .installed_manifests
                    .get(&parsed.app_id)
                    .is_some_and(|m| m.capabilities.contains(&Capability::VehicleDvLedgerOverride));
                if !has_cap {
                    Err(format!("应用 '{}' 未声明 vehicle.dv_ledger_override 权限", parsed.app_id))
                } else {
                    let r = st.runtime.apply_ledger_mutation(
                        &parsed.app_id,
                        ResourceKind::DataValueOverride,
                        &parsed.key,
                        "",
                        &parsed.desired_value,
                    );
                    if r.is_ok() {
                        let cmd = serde_json::json!({
                            "cmd": "set_dv",
                            "key": parsed.key,
                            "value": parsed.desired_value,
                        })
                        .to_string();
                        st.send_qtcar_command(cmd);
                    }
                    r
                }
            };
            match res {
                Ok(()) => send_cors_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await,
                Err(msg) => {
                    let json = serde_json::to_vec(&serde_json::json!({"error": msg})).unwrap();
                    send_cors_response(&mut stream, "403 Forbidden", "application/json", &json).await;
                }
            }
        }
        ("POST", "/api/v1/bridge/keep-awake") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                minutes: u64,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !check_app_caller_match(&req, &parsed.app_id) {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"app_id_mismatch"}"#).await;
                return;
            }
            let (status, json) = {
                let mut st = state.write().unwrap();
                if st.vehicle.battery_soc_percent <= evuios_sandbox::LOW_BATTERY_CUTOFF_SOC_PERCENT {
                    ("403 Forbidden", serde_json::to_vec(&serde_json::json!({"error": "当前电量 ≤20%，底层已拒绝防休眠租约以保护 16V 小电瓶"})).unwrap())
                } else {
                    match st.runtime.try_acquire_slot(ExclusiveSlot::KeepAwake, &parsed.app_id) {
                        SlotAcquireOutcome::Granted => {
                            let until = now_epoch_s() + parsed.minutes.clamp(5, 480) * 60;
                            st.runtime.active_keep_awake_until_epoch_s = Some(until);
                            ("200 OK", serde_json::to_vec(&serde_json::json!({"ok": true, "until_epoch_s": until})).unwrap())
                        }
                        conflict => ("409 Conflict", serde_json::to_vec(&serde_json::json!({"conflict": conflict})).unwrap()),
                    }
                }
            };
            send_cors_response(&mut stream, status, "application/json", &json).await;
        }
        ("POST", "/api/v1/bridge/capsule") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                text: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !check_app_caller_match(&req, &parsed.app_id) {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"app_id_mismatch"}"#).await;
                return;
            }
            let allowed = {
                let mut st = state.write().unwrap();
                let has_cap = st
                    .index
                    .installed_manifests
                    .get(&parsed.app_id)
                    .is_some_and(|m| m.capabilities.contains(&Capability::UiTopCapsule));
                if has_cap {
                    let clipped: String = parsed.text.chars().take(16).collect();
                    let _ = st.runtime.apply_ledger_mutation(
                        &parsed.app_id,
                        ResourceKind::TopBarCapsule,
                        &format!("capsule:{}", parsed.app_id),
                        "",
                        &clipped,
                    );
                }
                has_cap
            };
            if allowed {
                send_cors_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
            } else {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"undeclared_capability"}"#).await;
            }
        }
        ("POST", "/api/v1/bridge/fetch") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                url: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !check_app_caller_match(&req, &parsed.app_id) {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"app_id_mismatch"}"#).await;
                return;
            }
            let check = {
                let st = state.read().unwrap();
                st.index
                    .installed_manifests
                    .get(&parsed.app_id)
                    .ok_or_else(|| "应用未安装".to_owned())
                    .and_then(|m| supervisor::verify_runtime_egress_url(m, &parsed.url))
            };
            match check {
                Err(reason) => {
                    let json = serde_json::to_vec(&serde_json::json!({"error": reason})).unwrap();
                    send_cors_response(&mut stream, "403 Forbidden", "application/json", &json).await;
                }
                Ok(_) => match repo_manager::fetch_url_bytes(&parsed.url, None).await {
                    Ok(bytes) => {
                        let text = String::from_utf8_lossy(&bytes);
                        let json = serde_json::to_vec(&serde_json::json!({"ok": true, "body": text})).unwrap();
                        send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
                    }
                    Err(e) => {
                        let json = serde_json::to_vec(&serde_json::json!({"error": e})).unwrap();
                        send_cors_response(&mut stream, "502 Bad Gateway", "application/json", &json).await;
                    }
                },
            }
        }
        ("GET", "/api/v1/sentry/events") => {
            if let Err(lock_json) =
                check_privacy_lock_state(&state, caller_zone, peer_addr.ip(), &req.headers)
            {
                send_http_response(&mut stream, "423 Locked", "application/json; charset=utf-8", &lock_json).await;
                return;
            }
            let caller = req
                .headers
                .get("x-evuios-app")
                .cloned()
                .or_else(|| query_param(&req.query, "app_id"))
                .unwrap_or_else(|| "evui.sentry-viewer".into());
            let (declared, perm_mode) = {
                let st = state.read().unwrap();
                let decl = st
                    .index
                    .installed_manifests
                    .get(&caller)
                    .or_else(|| st.catalog.get(&caller).map(|(m, _, _)| m))
                    .is_some_and(|m| m.capabilities.contains(&Capability::PrivacyUsbReadonly));
                let pm = st
                    .runtime
                    .permission_grants
                    .get(&caller)
                    .and_then(|m| m.get(&Capability::PrivacyUsbReadonly))
                    .copied()
                    .unwrap_or(if caller == "evui.sentry-viewer" {
                        PermissionGrantMode::AllowForegroundOnly
                    } else {
                        PermissionGrantMode::AskUser
                    });
                (decl, pm)
            };
            if !declared {
                send_cors_response(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    br#"{"outcome":"undeclared_capability"}"#,
                )
                .await;
                return;
            }
            if matches!(perm_mode, PermissionGrantMode::AskUser) {
                let json = serde_json::to_vec(&serde_json::json!({
                    "outcome": "prompt_owner_required",
                    "app_id": caller,
                    "capability": "cap.privacy.usb_readonly"
                }))
                .unwrap();
                send_cors_response(&mut stream, "403 Forbidden", "application/json", &json).await;
                return;
            }
            if matches!(perm_mode, PermissionGrantMode::DenyHard | PermissionGrantMode::DenyWithDummyFallback) {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"outcome":"denied"}"#).await;
                return;
            }
            let (root_str, events) = match sentry_cam::locate_teslacam_root() {
                Some(root) => (
                    Some(root.to_string_lossy().into_owned()),
                    sentry_cam::list_teslacam_events(&root, 40),
                ),
                None => (None, Vec::new()),
            };
            let json = serde_json::to_vec(&serde_json::json!({
                "teslacam_root": root_str,
                "events": events,
            }))
            .unwrap();
            send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("GET", "/api/v1/sentry/thumb") => {
            if let Err(lock_json) =
                check_privacy_lock_state(&state, caller_zone, peer_addr.ip(), &req.headers)
            {
                send_http_response(&mut stream, "423 Locked", "application/json; charset=utf-8", &lock_json).await;
                return;
            }
            let caller = req
                .headers
                .get("x-evuios-app")
                .cloned()
                .or_else(|| query_param(&req.query, "app_id"))
                .unwrap_or_else(|| "evui.sentry-viewer".into());
            let allowed = {
                let st = state.read().unwrap();
                let decl = st
                    .index
                    .installed_manifests
                    .get(&caller)
                    .or_else(|| st.catalog.get(&caller).map(|(m, _, _)| m))
                    .is_some_and(|m| m.capabilities.contains(&Capability::PrivacyUsbReadonly));
                let pm = st
                    .runtime
                    .permission_grants
                    .get(&caller)
                    .and_then(|m| m.get(&Capability::PrivacyUsbReadonly))
                    .copied()
                    .unwrap_or(if caller == "evui.sentry-viewer" {
                        PermissionGrantMode::AllowForegroundOnly
                    } else {
                        PermissionGrantMode::AskUser
                    });
                decl && matches!(pm, PermissionGrantMode::AllowForegroundOnly | PermissionGrantMode::AllowAlways)
            };
            if !allowed {
                send_cors_response(&mut stream, "403 Forbidden", "text/plain", b"usb_readonly permission required").await;
                return;
            }
            let Some(thumb) = query_param(&req.query, "thumb") else {
                send_cors_response(&mut stream, "400 Bad Request", "text/plain", b"missing thumb").await;
                return;
            };
            let Some(root) = sentry_cam::locate_teslacam_root() else {
                send_cors_response(&mut stream, "404 Not Found", "text/plain", b"TeslaCam USB not mounted").await;
                return;
            };
            match sentry_cam::read_teslacam_thumb_png(&root, &thumb) {
                Ok(png_bytes) => {
                    send_cors_response(&mut stream, "200 OK", "image/png", &png_bytes).await;
                }
                Err(msg) => {
                    send_cors_response(&mut stream, "404 Not Found", "text/plain", msg.as_bytes()).await;
                }
            }
        }
        ("GET" | "HEAD", "/api/v1/sentry/video") => {
            if let Err(lock_json) =
                check_privacy_lock_state(&state, caller_zone, peer_addr.ip(), &req.headers)
            {
                send_http_response(&mut stream, "423 Locked", "application/json; charset=utf-8", &lock_json).await;
                return;
            }
            let is_head = req.method == "HEAD";
            let caller = req
                .headers
                .get("x-evuios-app")
                .cloned()
                .or_else(|| query_param(&req.query, "app_id"))
                .unwrap_or_else(|| "evui.sentry-viewer".into());
            let allowed = {
                let st = state.read().unwrap();
                let decl = st
                    .index
                    .installed_manifests
                    .get(&caller)
                    .or_else(|| st.catalog.get(&caller).map(|(m, _, _)| m))
                    .is_some_and(|m| m.capabilities.contains(&Capability::PrivacyUsbReadonly));
                let pm = st
                    .runtime
                    .permission_grants
                    .get(&caller)
                    .and_then(|m| m.get(&Capability::PrivacyUsbReadonly))
                    .copied()
                    .unwrap_or(if caller == "evui.sentry-viewer" {
                        PermissionGrantMode::AllowForegroundOnly
                    } else {
                        PermissionGrantMode::AskUser
                    });
                decl && matches!(pm, PermissionGrantMode::AllowForegroundOnly | PermissionGrantMode::AllowAlways)
            };
            if !allowed {
                send_http_response(&mut stream, "403 Forbidden", "text/plain", b"usb_readonly permission required").await;
                return;
            }
            let Some(clip) = query_param(&req.query, "clip") else {
                send_http_response(&mut stream, "400 Bad Request", "text/plain", b"missing clip").await;
                return;
            };
            let Some(root) = sentry_cam::locate_teslacam_root() else {
                send_http_response(&mut stream, "404 Not Found", "text/plain", b"TeslaCam USB not mounted").await;
                return;
            };
            let range_hdr = req.headers.get("range").map(String::as_str);
            stream_mp4_range_plan(
                &mut stream,
                sentry_cam::plan_teslacam_mp4_range(&root, &clip, range_hdr),
                is_head,
            )
            .await;
        }
        ("GET", "/api/v1/sentry/live-stream") => {
            let prep = {
                let mut st = state.write().unwrap();
                if let Err(lock_json) =
                    check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Err(("423 Locked", "application/json; charset=utf-8", lock_json))
                } else {
                    let slot = query_param(&req.query, "cam").unwrap_or_else(|| "front".into());
                    match sentry_live::lookup_camera_spec(&slot) {
                        Some(sp) => {
                            st.privacy_dot_until_s = now_epoch_s() + 15;
                            Ok((st.live_cameras.clone(), sp))
                        }
                        None => Err((
                            "400 Bad Request",
                            "text/plain",
                            b"unknown camera slot".to_vec(),
                        )),
                    }
                }
            };
            let (hub, spec) = match prep {
                Ok(v) => v,
                Err((status, ct, body)) => {
                    send_http_response(&mut stream, status, ct, &body).await;
                    return;
                }
            };

            let (mut rx, cached_idr) = hub.subscribe_camera(spec);
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n";
            if stream.write_all(head.as_bytes()).await.is_err() {
                return;
            }

            let mut handshake_sent = false;
            if let Some(idr) = cached_idr {
                let hs = sentry_live::encode_stream_handshake(&idr.codec_str);
                let pkt = sentry_live::encode_wire_frame(&idr);
                if stream.write_all(&hs).await.is_err() || stream.write_all(&pkt).await.is_err() {
                    return;
                }
                handshake_sent = true;
            }

            loop {
                match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await {
                    Ok(Ok(frame)) => {
                        if !handshake_sent {
                            if !frame.is_keyframe {
                                continue;
                            }
                            let hs = sentry_live::encode_stream_handshake(&frame.codec_str);
                            if stream.write_all(&hs).await.is_err() {
                                break;
                            }
                            handshake_sent = true;
                        }
                        let pkt = sentry_live::encode_wire_frame(&frame);
                        if stream.write_all(&pkt).await.is_err() {
                            break;
                        }
                        state.write().unwrap().privacy_dot_until_s = now_epoch_s() + 10;
                    }
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                        // Drop old frames under network congestion and resync on next keyframe!
                        handshake_sent = true;
                    }
                    Ok(Err(broadcast::error::RecvError::Closed)) => break,
                    Err(_) => {
                        // Keep waiting quietly while viewer stays open unless socket disconnected
                        if !handshake_sent {
                            break;
                        }
                    }
                }
            }
        }
        ("GET" | "HEAD", "/api/v1/sentry/live-recent") => {
            if let Err(lock_json) =
                check_privacy_lock_state(&state, caller_zone, peer_addr.ip(), &req.headers)
            {
                send_http_response(&mut stream, "423 Locked", "application/json; charset=utf-8", &lock_json).await;
                return;
            }
            let slot = query_param(&req.query, "cam").unwrap_or_else(|| "front".into());
            let Some(root) = sentry_cam::locate_teslacam_root() else {
                send_http_response(&mut stream, "404 Not Found", "text/plain", b"TeslaCam USB not mounted").await;
                return;
            };
            let Some(rel_clip) = sentry_live::find_latest_recent_clip_rel_path(&root, &slot) else {
                send_http_response(&mut stream, "404 Not Found", "text/plain", b"No recent clip for camera").await;
                return;
            };
            let range_hdr = req.headers.get("range").map(String::as_str);
            stream_mp4_range_plan(
                &mut stream,
                sentry_cam::plan_teslacam_mp4_range(&root, &rel_clip, range_hdr),
                req.method == "HEAD",
            )
            .await;
        }
        ("GET", "/api/v1/sentry/captures") => {
            if let Err(lock_json) =
                check_privacy_lock_state(&state, caller_zone, peer_addr.ip(), &req.headers)
            {
                send_http_response(&mut stream, "423 Locked", "application/json; charset=utf-8", &lock_json).await;
                return;
            }
            let sr = state.read().unwrap().store_root.clone();
            let list = sentry_live::list_saved_captures(&sr);
            let json = serde_json::to_vec(&serde_json::json!({ "captures": list })).unwrap_or_default();
            send_http_response(&mut stream, "200 OK", "application/json; charset=utf-8", &json).await;
        }
        ("POST", "/api/v1/sentry/captures") => {
            #[derive(Deserialize)]
            struct Req {
                camera_slot: String,
                image_base64: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if let Err(lock_json) =
                check_privacy_lock_state(&state, caller_zone, peer_addr.ip(), &req.headers)
            {
                send_http_response(&mut stream, "423 Locked", "application/json; charset=utf-8", &lock_json).await;
                return;
            }
            let sr = state.read().unwrap().store_root.clone();
            let Ok(img_bytes) = sentry_live::decode_base64(&parsed.image_base64) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_base64"}"#).await;
                return;
            };
            match sentry_live::save_png_capture(&sr, &parsed.camera_slot, &img_bytes) {
                Ok(item) => {
                    let json = serde_json::to_vec(&serde_json::json!({"ok": true, "capture": item})).unwrap();
                    send_http_response(&mut stream, "200 OK", "application/json; charset=utf-8", &json).await;
                }
                Err(msg) => {
                    let json = serde_json::to_vec(&serde_json::json!({"error": msg})).unwrap();
                    send_http_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", &json).await;
                }
            }
        }
        ("GET", "/api/v1/sentry/captures/file") => {
            if let Err(lock_json) =
                check_privacy_lock_state(&state, caller_zone, peer_addr.ip(), &req.headers)
            {
                send_http_response(&mut stream, "423 Locked", "application/json; charset=utf-8", &lock_json).await;
                return;
            }
            let sr = state.read().unwrap().store_root.clone();
            let Some(name) = query_param(&req.query, "name") else {
                send_http_response(&mut stream, "400 Bad Request", "text/plain", b"missing name").await;
                return;
            };
            if !sentry_live::is_safe_capture_filename(&name) {
                send_http_response(&mut stream, "400 Bad Request", "text/plain", b"invalid name").await;
                return;
            }
            let p = sentry_live::captures_dir(&sr).join(&name);
            match std::fs::read(&p) {
                Ok(bytes) => {
                    let ct = if name.ends_with(".jpg") { "image/jpeg" } else { "image/png" };
                    send_http_response(&mut stream, "200 OK", ct, &bytes).await;
                }
                Err(_) => send_http_response(&mut stream, "404 Not Found", "text/plain", b"not found").await,
            }
        }
        ("POST", "/api/v1/sentry/captures/delete") => {
            #[derive(Deserialize)]
            struct Req {
                file_name: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if let Err(lock_json) =
                check_privacy_lock_state(&state, caller_zone, peer_addr.ip(), &req.headers)
            {
                send_http_response(&mut stream, "423 Locked", "application/json; charset=utf-8", &lock_json).await;
                return;
            }
            let sr = state.read().unwrap().store_root.clone();
            if sentry_live::is_safe_capture_filename(&parsed.file_name) {
                let _ = std::fs::remove_file(sentry_live::captures_dir(&sr).join(&parsed.file_name));
            }
            send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
        }
        ("GET", "/api/v1/privacy/status") => {
            let view = {
                let mut st = state.write().unwrap();
                let cfg = st.index.privacy_lock.clone();
                st.privacy_vault
                    .snapshot_status(&cfg, caller_zone, peer_addr.ip(), &req.headers, now_epoch_s())
            };
            let json = serde_json::to_vec(&view).unwrap_or_default();
            send_http_response(&mut stream, "200 OK", "application/json; charset=utf-8", &json).await;
        }
        ("POST", "/api/v1/privacy/unlock") => {
            #[derive(Deserialize)]
            struct Req {
                passcode: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let res = {
                let mut st = state.write().unwrap();
                let cfg = st.index.privacy_lock.clone();
                st.privacy_vault
                    .attempt_unlock(&cfg, peer_addr.ip(), parsed.passcode.trim(), now_epoch_s())
            };
            match res {
                Ok(tok) => {
                    let body = serde_json::to_vec(&serde_json::json!({
                        "ok": true,
                        "session_token": &tok,
                    }))
                    .unwrap_or_default();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nSet-Cookie: evuios_priv_sess={tok}; Path=/; HttpOnly; SameSite=Strict\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                }
                Err((code, msg)) => {
                    let status = match code {
                        401 => "401 Unauthorized",
                        429 => "429 Too Many Requests",
                        _ => "423 Locked",
                    };
                    let body = serde_json::to_vec(&serde_json::json!({"ok": false, "message": msg})).unwrap();
                    send_http_response(&mut stream, status, "application/json; charset=utf-8", &body).await;
                }
            }
        }
        ("POST", "/api/v1/privacy/lock") => {
            state.write().unwrap().privacy_vault.revoke_all_sessions();
            let body = br#"{"ok":true}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: evuios_priv_sess=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body).await;
        }
        ("POST", "/api/v1/privacy/configure") => {
            #[derive(Deserialize)]
            struct Req {
                #[serde(default)]
                current_passcode: String,
                #[serde(default)]
                new_passcode: Option<String>,
                #[serde(default)]
                policy: Option<privacy_guard::PrivacyLockPolicy>,
                #[serde(default)]
                remote_access_enabled: Option<bool>,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let res = {
                let mut st = state.write().unwrap();
                let mut cfg = st.index.privacy_lock.clone();
                let r = st.privacy_vault.configure_passcode(
                    &mut cfg,
                    caller_zone,
                    &parsed.current_passcode,
                    parsed.new_passcode.as_deref(),
                    parsed.policy,
                    parsed.remote_access_enabled,
                    now_epoch_s(),
                );
                if r.is_ok() {
                    st.index.privacy_lock = cfg;
                    st.persist_index();
                }
                r
            };
            match res {
                Ok(()) => send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await,
                Err((code, msg)) => {
                    let status = match code {
                        400 => "400 Bad Request",
                        401 => "401 Unauthorized",
                        429 => "429 Too Many Requests",
                        _ => "403 Forbidden",
                    };
                    let body = serde_json::to_vec(&serde_json::json!({"ok": false, "message": msg})).unwrap();
                    send_http_response(&mut stream, status, "application/json; charset=utf-8", &body).await;
                }
            }
        }
        ("GET", "/api/v1/settings/overview") => {
            let caller = req.headers.get("x-evuios-app").map(String::as_str).unwrap_or("");
            let res = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) && !matches!(caller, "evui.settings" | "evui.toolbox") {
                    Err(("403 Forbidden", br#"{"error":"forbidden"}"#.to_vec()))
                } else if let Err(lock_json) =
                    check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Err(("423 Locked", lock_json))
                } else {
                    let now_s = now_epoch_s();
                    let cfg = st.index.privacy_lock.clone();
                    let priv_view = st.privacy_vault.snapshot_status(
                        &cfg,
                        caller_zone,
                        peer_addr.ip(),
                        &req.headers,
                        now_s,
                    );
                    let sys = car_system::collect_system_snapshot(
                        &st.store_root,
                        st.runtime.active_keep_awake_until_epoch_s,
                        now_s,
                        st.vehicle_bridge_connected,
                        &format!("{:?}", st.vehicle.gear).to_lowercase(),
                    );
                    let themes = theme_engine::list_all_themes(
                        &st.index.active_theme_id,
                        &st.index.installed_manifests,
                        &st.catalog,
                    );
                    let mut perm_apps = Vec::new();
                    for (aid, m) in &st.index.installed_manifests {
                        let sensitive: Vec<Capability> = m
                            .capabilities
                            .iter()
                            .copied()
                            .filter(|c| c.is_tier1_body_control() || c.is_tier2_privacy())
                            .collect();
                        if sensitive.is_empty() {
                            continue;
                        }
                        let items: Vec<serde_json::Value> = sensitive
                            .into_iter()
                            .map(|cap| {
                                let mode = st
                                    .runtime
                                    .permission_grants
                                    .get(aid)
                                    .and_then(|g| g.get(&cap))
                                    .copied()
                                    .unwrap_or(if aid == "evui.sentry-viewer" && cap == Capability::PrivacyUsbReadonly {
                                        PermissionGrantMode::AllowForegroundOnly
                                    } else {
                                        PermissionGrantMode::AskUser
                                    });
                                let mode_str = match mode {
                                    PermissionGrantMode::AllowAlways => "allow_always",
                                    PermissionGrantMode::AllowForegroundOnly => "allow_foreground_only",
                                    _ => "deny_anonymize",
                                };
                                serde_json::json!({
                                    "capability": cap,
                                    "mode": mode_str,
                                })
                            })
                            .collect();
                        perm_apps.push(serde_json::json!({
                            "app_id": aid,
                            "name": &m.name,
                            "items": items,
                        }));
                    }
                    let json = serde_json::to_vec(&serde_json::json!({
                        "privacy": priv_view,
                        "system": sys,
                        "themes": themes,
                        "active_theme_id": &st.index.active_theme_id,
                        "theme_follow_car_day_night": st.index.theme_follow_car_day_night,
                        "top_capsule_enabled": st.index.top_capsule_globally_enabled,
                        "permissions": perm_apps,
                        "oem_enhancements": &st.index.oem_enhancements,
                        "tailscale_enabled": st.index.enabled_switches.contains("evui.tailscale"),
                        "stealth_mode": st.runtime.service_stealth_mode,
                        "safe_mode": st.safe_mode,
                    }))
                    .unwrap_or_default();
                    Ok(json)
                }
            };
            match res {
                Ok(json) => send_http_response(&mut stream, "200 OK", "application/json; charset=utf-8", &json).await,
                Err((status, body)) => send_http_response(&mut stream, status, "application/json; charset=utf-8", &body).await,
            }
        }
        ("POST", "/api/v1/settings/theme") => {
            #[derive(Deserialize)]
            struct Req {
                #[serde(default)]
                theme_id: Option<String>,
                #[serde(default)]
                follow_car_day_night: Option<bool>,
                #[serde(default)]
                top_capsule_enabled: Option<bool>,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let caller = req.headers.get("x-evuios-app").map(String::as_str).unwrap_or("");
            let err_opt = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) && caller != "evui.settings" {
                    Some(("403 Forbidden", br#"{"error":"forbidden"}"#.to_vec()))
                } else if let Err(lock_json) =
                    check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Some(("423 Locked", lock_json))
                } else {
                    if let Some(tid) = parsed.theme_id {
                        let valid_b = theme_engine::builtin_themes().iter().any(|(id, _, _, _)| id == &tid);
                        let valid_i = st.index.installed_manifests.get(&tid).is_some_and(|m| m.kind == AppKind::Theme);
                        if valid_b || valid_i {
                            st.index.active_theme_id = tid;
                        }
                    }
                    if let Some(f) = parsed.follow_car_day_night {
                        st.index.theme_follow_car_day_night = f;
                    }
                    if let Some(cap) = parsed.top_capsule_enabled {
                        st.index.top_capsule_globally_enabled = cap;
                    }
                    st.persist_index();
                    None
                }
            };
            match err_opt {
                None => send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await,
                Some((s, b)) => send_http_response(&mut stream, s, "application/json; charset=utf-8", &b).await,
            }
        }
        ("POST", "/api/v1/settings/permission") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                capability: Capability,
                mode: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let caller = req.headers.get("x-evuios-app").map(String::as_str).unwrap_or("");
            let err_opt = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) && caller != "evui.settings" {
                    Some(("403 Forbidden", br#"{"error":"forbidden"}"#.to_vec()))
                } else if let Err(lock_json) =
                    check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Some(("423 Locked", lock_json))
                } else {
                    let gm = if parsed.mode == "allow_always" {
                        PermissionGrantMode::AllowAlways
                    } else {
                        PermissionGrantMode::DenyWithDummyFallback
                    };
                    st.runtime.set_permission_grant(&parsed.app_id, parsed.capability, gm);
                    st.sync_runtime_to_index_and_persist();
                    None
                }
            };
            match err_opt {
                None => send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await,
                Some((s, b)) => send_http_response(&mut stream, s, "application/json; charset=utf-8", &b).await,
            }
        }
        ("POST", "/api/v1/settings/enhancement") => {
            #[derive(Deserialize)]
            struct Req {
                key: String,
                #[serde(default)]
                enabled: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let caller = req.headers.get("x-evuios-app").map(String::as_str).unwrap_or("");
            let early_resp = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) && caller != "evui.settings" {
                    Some(("403 Forbidden", br#"{"error":"forbidden"}"#.to_vec()))
                } else if let Err(lock_json) =
                    check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Some(("423 Locked", lock_json))
                } else if parsed.key == "service_stealth" {
                    st.runtime.service_stealth_mode = parsed.enabled;
                    let json = serde_json::to_vec(&serde_json::json!({
                        "ok": true,
                        "message": if parsed.enabled { "已开启售后保养隐身模式" } else { "已退出售后隐身模式" }
                    }))
                    .unwrap();
                    Some(("200 OK", json))
                } else {
                    None
                }
            };
            if let Some((status, body)) = early_resp {
                send_http_response(&mut stream, status, "application/json; charset=utf-8", &body).await;
                return;
            }
            let k = parsed.key.clone();
            let en = parsed.enabled;
            let (ok, msg) = tokio::task::spawn_blocking(move || car_system::apply_oem_enhancement_action(&k, en))
                .await
                .unwrap_or((false, "执行异常".into()));
            if ok {
                let mut st = state.write().unwrap();
                if parsed.key == "restore_oem_defaults" {
                    st.index.oem_enhancements.clear();
                    st.runtime.service_stealth_mode = false;
                } else if parsed.key != "clean_ota_cache" {
                    if parsed.enabled {
                        st.index.oem_enhancements.insert(parsed.key);
                    } else {
                        st.index.oem_enhancements.remove(&parsed.key);
                    }
                }
                st.persist_index();
            }
            let json = serde_json::to_vec(&serde_json::json!({"ok": ok, "message": msg})).unwrap();
            send_http_response(&mut stream, "200 OK", "application/json; charset=utf-8", &json).await;
        }
        ("POST", "/api/v1/settings/switch") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                enabled: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let caller = req.headers.get("x-evuios-app").map(String::as_str).unwrap_or("");
            let err_opt = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) && caller != "evui.settings" {
                    Some(("403 Forbidden", br#"{"error":"forbidden"}"#.to_vec()))
                } else if let Err(lock_json) =
                    check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Some(("423 Locked", lock_json))
                } else {
                    if parsed.enabled {
                        st.index.enabled_switches.insert(parsed.app_id);
                    } else {
                        st.index.enabled_switches.remove(&parsed.app_id);
                    }
                    st.persist_index();
                    None
                }
            };
            match err_opt {
                None => send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await,
                Some((s, b)) => send_http_response(&mut stream, s, "application/json; charset=utf-8", &b).await,
            }
        }
        ("GET", "/api/v1/system/snapshot") => {
            let snap_opt = {
                let mut st = state.write().unwrap();
                let caller = req.headers.get("x-evuios-app").map(String::as_str).unwrap_or("");
                let authed = has_valid_hub_token(&req, &st)
                    || matches!(caller, "evui.settings" | "evui.toolbox" | "evui.connect");
                if !authed {
                    Err(("403 Forbidden", br#"{"error":"forbidden"}"#.to_vec()))
                } else if caller != "evui.connect"
                    && let Err(lock_json) =
                        check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Err(("423 Locked", lock_json))
                } else {
                    Ok(car_system::collect_system_snapshot(
                        &st.store_root,
                        st.runtime.active_keep_awake_until_epoch_s,
                        now_epoch_s(),
                        st.vehicle_bridge_connected,
                        &format!("{:?}", st.vehicle.gear).to_lowercase(),
                    ))
                }
            };
            match snap_opt {
                Ok(snap) => {
                    let json = serde_json::to_vec(&snap).unwrap_or_default();
                    send_http_response(&mut stream, "200 OK", "application/json", &json).await;
                }
                Err((status, body)) => send_http_response(&mut stream, status, "application/json; charset=utf-8", &body).await,
            }
        }
        ("POST", "/api/v1/themes/activate") => {
            #[derive(Deserialize)]
            struct Req {
                #[serde(default)]
                theme_id: Option<String>,
                #[serde(default)]
                follow_car_day_night: Option<bool>,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let ok = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    false
                } else {
                    if let Some(tid) = parsed.theme_id {
                        let valid_builtin = theme_engine::builtin_themes().iter().any(|(id, _, _, _)| id == &tid);
                        let valid_installed = st
                            .index
                            .installed_manifests
                            .get(&tid)
                            .is_some_and(|m| m.kind == AppKind::Theme);
                        if valid_builtin || valid_installed {
                            st.index.active_theme_id = tid;
                        }
                    }
                    if let Some(follow) = parsed.follow_car_day_night {
                        st.index.theme_follow_car_day_night = follow;
                    }
                    st.persist_index();
                    true
                }
            };
            if ok {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
            } else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await;
            }
        }
        ("POST", "/api/v1/store/review") => {
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                #[serde(default)]
                author: String,
                #[serde(default)]
                car_model: String,
                stars: u8,
                comment: String,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !is_valid_app_id(&parsed.app_id) || parsed.comment.trim().is_empty() {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"invalid_review"}"#).await;
                return;
            }
            let ok = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    false
                } else {
                    let item = AppReviewItem {
                        author: if parsed.author.trim().is_empty() {
                            "特斯拉车主".into()
                        } else {
                            parsed.author.trim().chars().take(24).collect()
                        },
                        car_model: if parsed.car_model.trim().is_empty() {
                            "Tesla 车机端".into()
                        } else {
                            parsed.car_model.trim().chars().take(24).collect()
                        },
                        stars: parsed.stars.clamp(1, 5),
                        date: "刚刚".into(),
                        comment: parsed.comment.trim().chars().take(240).collect(),
                    };
                    st.index
                        .user_reviews
                        .entry(parsed.app_id)
                        .or_default()
                        .insert(0, item);
                    st.persist_index();
                    true
                }
            };
            if ok {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
            } else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await;
            }
        }
        ("POST", "/api/v1/system/keep-awake") => {
            #[derive(Deserialize)]
            struct Req {
                minutes: u64,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let gate_err = {
                let mut st = state.write().unwrap();
                let caller = req.headers.get("x-evuios-app").map(String::as_str).unwrap_or("");
                let authed = has_valid_hub_token(&req, &st) || matches!(caller, "evui.settings" | "evui.toolbox");
                if !authed {
                    Some(("403 Forbidden", br#"{"error":"forbidden"}"#.to_vec()))
                } else if let Err(lock_json) =
                    check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Some(("423 Locked", lock_json))
                } else {
                    None
                }
            };
            if let Some((status, body)) = gate_err {
                send_http_response(&mut stream, status, "application/json; charset=utf-8", &body).await;
                return;
            }
            let mins = parsed.minutes.min(999);
            let (ok, msg) = tokio::task::spawn_blocking(move || car_system::apply_vehicle_keep_awake(mins))
                .await
                .unwrap_or((false, "任务执行异常".into()));
            if ok {
                let mut st = state.write().unwrap();
                if mins == 0 {
                    st.runtime.active_keep_awake_until_epoch_s = None;
                    st.index.enabled_switches.remove("evui.keep-awake");
                } else {
                    st.runtime.active_keep_awake_until_epoch_s = Some(now_epoch_s() + mins * 60);
                    st.index.enabled_switches.insert("evui.keep-awake".into());
                }
                st.persist_index();
            }
            let json = serde_json::to_vec(&serde_json::json!({"ok": ok, "message": msg, "minutes": mins})).unwrap();
            send_http_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("POST", "/api/v1/system/oem-hotspot") => {
            #[derive(Deserialize)]
            struct Req {
                enabled: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let gate_err = {
                let mut st = state.write().unwrap();
                let caller = req.headers.get("x-evuios-app").map(String::as_str).unwrap_or("");
                let authed = has_valid_hub_token(&req, &st) || matches!(caller, "evui.settings" | "evui.toolbox");
                if !authed {
                    Some(("403 Forbidden", br#"{"error":"forbidden"}"#.to_vec()))
                } else if let Err(lock_json) =
                    check_privacy_or_lock_json(&mut st, caller_zone, peer_addr.ip(), &req.headers)
                {
                    Some(("423 Locked", lock_json))
                } else {
                    None
                }
            };
            if let Some((status, body)) = gate_err {
                send_http_response(&mut stream, status, "application/json; charset=utf-8", &body).await;
                return;
            }
            let en = parsed.enabled;
            let (ok, msg) = tokio::task::spawn_blocking(move || car_system::set_oem_hotspot(en))
                .await
                .unwrap_or((false, "任务执行异常".into()));
            let json = serde_json::to_vec(&serde_json::json!({"ok": ok, "message": msg})).unwrap();
            send_http_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("POST", "/api/v1/native-connect/control") => {
            #[derive(Deserialize)]
            struct Req {
                action: String,
                #[serde(default)]
                enable_softap: bool,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_cors_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let authed = {
                let st = state.read().unwrap();
                has_valid_hub_token(&req, &st)
                    || (is_in_vehicle_display_peer(peer_addr.ip())
                        && req.headers.get("x-evuios-app").map(String::as_str) == Some("evui.connect"))
            };
            if !authed {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"forbidden"}"#).await;
                return;
            }
            let act = parsed.action;
            let ap = parsed.enable_softap;
            let (ok, msg, nat_st) =
                tokio::task::spawn_blocking(move || car_system::control_native_connect(&act, ap))
                    .await
                    .unwrap_or_else(|_| (false, "执行异常".into(), car_system::probe_native_connect_status()));
            let json = serde_json::to_vec(&serde_json::json!({
                "ok": ok,
                "message": msg,
                "status": nat_st,
            }))
            .unwrap();
            send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("POST", "/api/v1/native-connect/wake") => {
            let authed = {
                let st = state.read().unwrap();
                has_valid_hub_token(&req, &st)
                    || (is_in_vehicle_display_peer(peer_addr.ip())
                        && req.headers.get("x-evuios-app").map(String::as_str) == Some("evui.connect"))
            };
            if !authed {
                send_cors_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"forbidden"}"#).await;
                return;
            }
            if is_native_evui_connect_running() {
                let json = serde_json::to_vec(&serde_json::json!({
                    "ok": true,
                    "already_running": true,
                    "message": "EVUI 原生无线互联守护已在后台运行，从车机底部 Dock 点击 EVUI 图标即可直达全屏"
                }))
                .unwrap();
                send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
                return;
            }
            let launcher = std::env::var("EVUIOS_NATIVE_CONNECT_LAUNCHER")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    let primary = PathBuf::from("/opt/games/usr/evui-tesla/scripts/run_on_car.sh");
                    if primary.is_file() {
                        primary
                    } else {
                        PathBuf::from("/opt/games/evui-tesla/scripts/run_on_car.sh")
                    }
                });
            if !launcher.is_file() {
                let json = serde_json::to_vec(&serde_json::json!({
                    "ok": false,
                    "installed": false,
                    "message": "当前尚未部署独立互联引擎 (/opt/games/usr/evui-tesla)，部署 evui-tesla-linux-amd64.tar.gz 后即可一键唤醒"
                }))
                .unwrap();
                send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
                return;
            }
            let res = tokio::task::spawn_blocking(move || {
                std::process::Command::new("bash")
                    .arg(&launcher)
                    .arg("--no-softap")
                    .output()
            })
            .await;
            match res {
                Ok(Ok(out)) if out.status.success() => {
                    let json = serde_json::to_vec(&serde_json::json!({
                        "ok": true,
                        "launched": true,
                        "message": "已成功唤醒 EVUI 原生 VA-API 投屏守护与 5GHz 并发热点引擎"
                    }))
                    .unwrap();
                    send_cors_response(&mut stream, "200 OK", "application/json", &json).await;
                }
                _ => {
                    let json = serde_json::to_vec(&serde_json::json!({
                        "ok": false,
                        "launched": false,
                        "message": "启动脚本执行返回非零状态，请检查 /run/evui-tesla 日志"
                    }))
                    .unwrap();
                    send_cors_response(&mut stream, "500 Internal Server Error", "application/json", &json).await;
                }
            }
        }
        ("POST", "/api/v1/permissions/grant") => {
            // CRITICAL SECURITY INVARIANT: ONLY the physical in-car Hub UI (`X-EvuiOS-Hub-Token`)
            // may grant or modify sensitive permissions. Hosted iframe apps and remote Wi-Fi peers are hard-blocked.
            #[derive(Deserialize)]
            struct Req {
                app_id: String,
                capability: Capability,
                mode: PermissionGrantMode,
            }
            let Ok(parsed) = serde_json::from_slice::<Req>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            if !is_valid_app_id(&parsed.app_id) {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"invalid_app_id"}"#).await;
                return;
            }
            let authed = {
                let mut st = state.write().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    false
                } else {
                    st.runtime.set_permission_grant(&parsed.app_id, parsed.capability, parsed.mode);
                    st.sync_runtime_to_index_and_persist();
                    true
                }
            };
            if authed {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
            } else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await;
            }
        }
        ("POST", "/api/v1/pocket-session") => {
            let json_opt = {
                let st = state.read().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    None
                } else {
                    let base = qr_pocket::detect_pocket_base_url(st.bind_port);
                    let url = format!("{base}/pocket/{}", st.pocket_token);
                    let svg = qr_pocket::render_qr_svg(&url, 2);
                    Some(
                        serde_json::to_vec(&serde_json::json!({
                            "pocket_url": url,
                            "qr_svg": svg,
                        }))
                        .unwrap(),
                    )
                }
            };
            match json_opt {
                Some(json) => send_http_response(&mut stream, "200 OK", "application/json", &json).await,
                None => send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await,
            }
        }
        ("POST", "/api/v1/account/qr-session") => {
            let auth_ctx = {
                let st = state.read().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    None
                } else {
                    let vin_hash = hex::encode(&Sha256::digest(st.vehicle.real_vin.as_bytes())[..8]);
                    Some((
                        st.account_base_url.clone(),
                        format!("evuios-infoz-{vin_hash}"),
                        st.index.account_member_until,
                        st.pocket_token[..6].to_ascii_uppercase(),
                    ))
                }
            };
            let Some((acct_base, fp, member_until, fallback_code)) = auth_ctx else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await;
                return;
            };

            let start_url = format!("{}/api/v1/car-store/qr/start", acct_base.trim_end_matches('/'));
            let req_body = serde_json::json!({ "vehicle_fingerprint": fp }).to_string();
            let mut user_code = fallback_code;
            let mut bind_url = format!(
                "{}/car-bind?code={}&fp={}",
                acct_base.trim_end_matches('/'),
                user_code,
                fp
            );
            let mut online_polling = false;

            if let Ok(resp_bytes) = account_http_call("POST", &start_url, Some(&req_body)).await {
                #[derive(Deserialize)]
                struct QrStartResp {
                    device_code: String,
                    user_code: String,
                    verify_url: String,
                }
                if let Ok(started) = serde_json::from_slice::<QrStartResp>(&resp_bytes) {
                    user_code = started.user_code;
                    bind_url = started.verify_url;
                    online_polling = true;
                    state.write().unwrap().pending_account_device_code = Some(started.device_code);
                }
            }

            let pro_active = member_until > (now_epoch_s() as i64);
            let svg = qr_pocket::render_qr_svg(&bind_url, 2);
            let json = serde_json::to_vec(&serde_json::json!({
                "account_base_url": acct_base,
                "bind_url": bind_url,
                "user_code": user_code,
                "qr_svg": svg,
                "online_polling_active": online_polling,
                "offline_cert_valid": pro_active,
                "entitlement_label": if pro_active {
                    "EVUI Pro 车载会员已激活（离线证书有效）"
                } else if online_polling {
                    "已连接账号云服务 · 请使用手机扫码授权绑定"
                } else {
                    "地库离线开源模式（联网后扫码可绑定 EVUI Pro）"
                }
            }))
            .unwrap();
            send_http_response(&mut stream, "200 OK", "application/json", &json).await;
        }
        ("POST", "/api/v1/account/qr-poll") => {
            let poll_ctx = {
                let st = state.read().unwrap();
                if !has_valid_hub_token(&req, &st) {
                    None
                } else {
                    Some((
                        st.account_base_url.clone(),
                        st.pending_account_device_code.clone(),
                        st.account_pubkey_hex.clone(),
                    ))
                }
            };
            let Some((acct_base, dev_code_opt, pin_opt)) = poll_ctx else {
                send_http_response(&mut stream, "403 Forbidden", "application/json", br#"{"error":"hub_token_required"}"#).await;
                return;
            };
            let Some(dev_code) = dev_code_opt else {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"status":"no_session"}"#).await;
                return;
            };

            let poll_url = format!(
                "{}/api/v1/car-store/qr/poll?device_code={}",
                acct_base.trim_end_matches('/'),
                dev_code
            );
            let Ok(resp_bytes) = account_http_call("GET", &poll_url, None).await else {
                send_http_response(&mut stream, "200 OK", "application/json", br#"{"status":"pending"}"#).await;
                return;
            };

            #[derive(Deserialize)]
            struct PollResp {
                status: String,
                #[serde(default)]
                entitlement: Option<SignedCarEntitlement>,
            }
            if let Ok(polled) = serde_json::from_slice::<PollResp>(&resp_bytes)
                && polled.status == "approved"
                && let Some(signed) = polled.entitlement
            {
                match verify_offline_car_entitlement(&signed, pin_opt.as_deref()) {
                    Ok(()) => {
                        let until = signed.cert.member_until;
                        let pro = signed.cert.pro_active;
                        {
                            let mut st = state.write().unwrap();
                            st.pending_account_device_code = None;
                            st.index.account_member_until = until;
                            st.index.account_entitlement = Some(signed);
                            st.persist_index();
                        }
                        let json = serde_json::to_vec(&serde_json::json!({
                            "status": "approved",
                            "pro_active": pro,
                            "member_until": until,
                            "entitlement_label": if pro {
                                "EVUI Pro 车载会员已激活（Ed25519 离线证书已自动验签落盘）"
                            } else {
                                "账号已绑定（当前为基础免费会员）"
                            }
                        }))
                        .unwrap();
                        send_http_response(&mut stream, "200 OK", "application/json", &json).await;
                        return;
                    }
                    Err(e) => {
                        let json = serde_json::to_vec(&serde_json::json!({"status": "verify_failed", "error": e})).unwrap();
                        send_http_response(&mut stream, "422 Unprocessable Entity", "application/json", &json).await;
                        return;
                    }
                }
            }
            send_http_response(&mut stream, "200 OK", "application/json", br#"{"status":"pending"}"#).await;
        }
        ("POST", "/api/v1/account/import-cert") => {
            let Ok(signed) = serde_json::from_slice::<SignedCarEntitlement>(&req.body) else {
                send_http_response(&mut stream, "400 Bad Request", "application/json", br#"{"error":"bad_json"}"#).await;
                return;
            };
            let res = {
                let mut st = state.write().unwrap();
                if !has_hub_or_pocket_auth(&req, &st) {
                    Err((403, "auth_required".to_owned()))
                } else {
                    let pin = st.account_pubkey_hex.clone();
                    match verify_offline_car_entitlement(&signed, pin.as_deref()) {
                        Ok(()) => {
                            st.index.account_member_until = signed.cert.member_until;
                            st.index.account_entitlement = Some(signed.clone());
                            st.persist_index();
                            Ok(signed.cert.member_until)
                        }
                        Err(e) => Err((422, e)),
                    }
                }
            };
            match res {
                Ok(until) => {
                    let json = serde_json::to_vec(&serde_json::json!({"ok": true, "member_until": until})).unwrap();
                    send_http_response(&mut stream, "200 OK", "application/json", &json).await;
                }
                Err((403, msg)) => {
                    let json = serde_json::to_vec(&serde_json::json!({"error": msg})).unwrap();
                    send_http_response(&mut stream, "403 Forbidden", "application/json", &json).await;
                }
                Err((_, msg)) => {
                    let json = serde_json::to_vec(&serde_json::json!({"error": msg})).unwrap();
                    send_http_response(&mut stream, "422 Unprocessable Entity", "application/json", &json).await;
                }
            }
        }
        (_, path) if path.starts_with("/app/") => {
            let rest = &path["/app/".len()..];
            let Some((app_id, sub)) = rest.split_once('/') else {
                send_cors_response(&mut stream, "404 Not Found", "text/plain", b"not found").await;
                return;
            };
            if !is_valid_app_id(app_id) {
                send_cors_response(&mut stream, "400 Bad Request", "text/plain", b"invalid app_id").await;
                return;
            }
            if let Some(api_sub) = sub.strip_prefix("api/") {
                let sock_path = state.read().unwrap().run_root.join("inst").join(app_id).join("service.sock");
                match proxy_to_private_unix_socket(&sock_path, &req.method, api_sub, &req.body).await {
                    Ok(raw_http) => {
                        let _ = stream.write_all(&raw_http).await;
                    }
                    Err(_) => {
                        send_cors_response(&mut stream, "502 Bad Gateway", "application/json", br#"{"error":"companion_unix_socket_offline"}"#).await;
                    }
                }
                return;
            }

            let clean_sub = sub.trim_start_matches('/');
            if !is_safe_rel_subpath(clean_sub) {
                send_cors_response(&mut stream, "400 Bad Request", "text/plain", b"invalid path").await;
                return;
            }

            let (local_file, entry_url, app_title) = {
                let st = state.read().unwrap();
                let disk_path = st.store_root.join("apps").join(app_id).join("http").join(clean_sub);
                let meta = st
                    .index
                    .installed_manifests
                    .get(app_id)
                    .or_else(|| st.catalog.get(app_id).map(|(m, _, _)| m))
                    .map(|m| (m.entry_url.clone(), m.name.clone()));
                (
                    std::fs::read(&disk_path).ok(),
                    meta.as_ref().and_then(|x| x.0.clone()),
                    meta.map(|x| x.1).unwrap_or_else(|| app_id.to_owned()),
                )
            };

            if app_id == "evui.connect" && local_file.is_none() {
                let store_root = state.read().unwrap().store_root.clone();
                let html = render_evui_connect_cockpit_html(&store_root);
                send_cors_response(&mut stream, "200 OK", "text/html; charset=utf-8", html.as_bytes()).await;
                return;
            }

            if let Some(bytes) = local_file {
                let ct = if clean_sub.ends_with(".js") {
                    "application/javascript; charset=utf-8"
                } else if clean_sub.ends_with(".css") {
                    "text/css; charset=utf-8"
                } else if clean_sub.ends_with(".json") {
                    "application/json"
                } else if clean_sub.ends_with(".svg") {
                    "image/svg+xml"
                } else {
                    "text/html; charset=utf-8"
                };
                send_cors_response(&mut stream, "200 OK", ct, &bytes).await;
            } else {
                let safe_title = escape_html(&app_title);
                let safe_id = escape_html(app_id);
                let btn_html = entry_url
                    .filter(|u| u.starts_with("https://") && !u.contains('"') && !u.contains('\'') && !u.contains('<'))
                    .map(|u| {
                        let su = escape_html(&u);
                        format!(
                            r#"<button class="evui-oem-btn evui-oem-btn-primary" onclick="EvuiOS.launchExternalFullscreen('{su}')">启动无边框车载全屏窗口</button>"#
                        )
                    })
                    .unwrap_or_default();
                let wrapper = format!(
                    r#"<!DOCTYPE html><html><head><meta charset="utf-8"><link rel="stylesheet" href="/sdk/tesla-v12-oem.css"></head>
                    <body style="display:flex;flex-direction:column;align-items:center;justify-content:center;height:100vh;gap:14px;">
                    <div style="font-size:24px;font-weight:700;">{safe_title}</div>
                    <div style="font-size:15px;color:var(--evui-muted);">隔离沙箱实例 /run/evuios/inst/{safe_id} 已就绪</div>
                    {btn_html}
                    <script>window.__EVUIOS_APP_ID__="{safe_id}";</script><script src="/sdk/evuios-bridge.js"></script>
                    </body></html>"#
                );
                send_cors_response(&mut stream, "200 OK", "text/html; charset=utf-8", wrapper.as_bytes()).await;
            }
        }
        _ => {
            send_http_response(&mut stream, "404 Not Found", "application/json", br#"{"error":"not_found"}"#).await;
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bind_addr = DEFAULT_BIND_ADDR.to_owned();
    let mut store_root = PathBuf::from(DEFAULT_STORE_ROOT);
    let mut run_root = PathBuf::from(DEFAULT_RUN_ROOT);
    let mut account_url = "https://evui.cn".to_owned();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--bind" => {
                if let Some(v) = args.next() {
                    bind_addr = v;
                }
            }
            "--store-root" => {
                if let Some(v) = args.next() {
                    store_root = PathBuf::from(v);
                }
            }
            "--run-root" => {
                if let Some(v) = args.next() {
                    run_root = PathBuf::from(v);
                }
            }
            "--account-url" => {
                if let Some(v) = args.next() {
                    account_url = v;
                }
            }
            _ => {}
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let parsed_addr: SocketAddr = bind_addr.parse()?;
    let app_state = Arc::new(RwLock::new(EvuiOsAppState::new(
        store_root.clone(),
        run_root.clone(),
        parsed_addr.port(),
        account_url,
    )));

    let vehicle_tx = vehicle_bridge::spawn_vehicle_bridge_listener(
        run_root.join("vehicle.sock"),
        app_state.clone(),
    );
    {
        let mut st = app_state.write().unwrap();
        st.vehicle_tx = Some(vehicle_tx);
        st.index.consecutive_unfinished_boots += 1;
        st.persist_index();
    }

    let state_repos = app_state.clone();
    tokio::spawn(async move {
        let (urls, sr) = {
            let st = state_repos.read().unwrap();
            (st.index.subscribed_repo_urls.clone(), st.store_root.clone())
        };
        for u in urls {
            if let Ok(cat) = repo_manager::fetch_repo_catalog(&u, Some(&sr)).await {
                let upgrades: Vec<RemotePackageSource> = {
                    let mut st = state_repos.write().unwrap();
                    st.ingest_repo_catalog(&u, cat);
                    if u.starts_with("file://") {
                        st.remote_packages
                            .values()
                            .filter(|rem| {
                                rem.is_official
                                    && st.index.installed_manifests.get(&rem.entry.manifest.app_id).is_some_and(
                                        |inst| repo_manager::is_newer_version(&inst.version, &rem.entry.manifest.version),
                                    )
                            })
                            .cloned()
                            .collect()
                    } else {
                        Vec::new()
                    }
                };
                for rem in upgrades {
                    if let Ok(bytes) = repo_manager::download_and_verify_repo_package(
                        &rem.repo_url,
                        &rem.publisher_pubkey_hex,
                        &rem.entry,
                        Some(&sr),
                    )
                    .await
                    {
                        let mut st = state_repos.write().unwrap();
                        let _ = st.quarantine_and_install_evpkg(&bytes, Some(&rem.entry.signature), true, true);
                        tracing::info!(
                            app_id = %rem.entry.manifest.app_id,
                            version = %rem.entry.manifest.version,
                            "auto-upgraded installed official bundled package"
                        );
                    }
                }
            }
        }
    });

    let state_watchdog = app_state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        let mut st = state_watchdog.write().unwrap();
        st.index.consecutive_unfinished_boots = 0;
        st.persist_index();
        tracing::info!("EvuiOS 30s stability checkpoint passed; bootloop counter cleared");
    });

    let state_power = app_state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            interval.tick().await;
            let now_s = now_epoch_s();
            let mut expired_keep_awake = false;
            {
                let mut st = state_power.write().unwrap();
                if let Some(until) = st.runtime.active_keep_awake_until_epoch_s
                    && now_s >= until
                {
                    st.runtime.active_keep_awake_until_epoch_s = None;
                    st.index.enabled_switches.remove("evui.keep-awake");
                    st.persist_index();
                    expired_keep_awake = true;
                }
                let vehicle = st.vehicle.clone();
                let action = evaluate_lv_battery_protection(&mut st.runtime, &vehicle, now_s);
                st.apply_power_protection_action(action);

                if st.safe_mode.is_none() && !st.runtime.service_stealth_mode && !st.supervisor.is_globally_frozen() {
                    let manifests = st.index.installed_manifests.clone();
                    let sr = st.store_root.clone();
                    let rr = st.run_root.clone();
                    st.supervisor.reap_and_heal(&manifests, &sr, &rr);
                }
            }
            if expired_keep_awake {
                let _ = tokio::task::spawn_blocking(|| car_system::apply_vehicle_keep_awake(0)).await;
            }
        }
    });

    let listener = TcpListener::bind(parsed_addr).await?;
    tracing::info!(addr = %parsed_addr, "evuios-daemon listening (hardened zero-QtCar-restart OS host ready)");

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("evuios-daemon received SIGINT; shutting down cleanly");
                let mut st = app_state.write().unwrap();
                st.index.consecutive_unfinished_boots = 0;
                st.persist_index();
                let sr = st.store_root.clone();
                let rr = st.run_root.clone();
                st.supervisor.stop_all(&sr, &rr);
                st.web_windows.close_active_window();
                break;
            }
            _ = sigterm.recv() => {
                tracing::info!("evuios-daemon received SIGTERM; shutting down cleanly");
                let mut st = app_state.write().unwrap();
                st.index.consecutive_unfinished_boots = 0;
                st.persist_index();
                let sr = st.store_root.clone();
                let rr = st.run_root.clone();
                st.supervisor.stop_all(&sr, &rr);
                st.web_windows.close_active_window();
                break;
            }
            accepted = listener.accept() => {
                if let Ok((sock, peer)) = accepted {
                    let st = app_state.clone();
                    tokio::spawn(async move {
                        handle_client(sock, peer, st).await;
                    });
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn validates_app_id_and_blocks_path_traversal() {
        assert!(is_valid_app_id("evui.theater"));
        assert!(is_valid_app_id("community.camp-comfort"));
        assert!(!is_valid_app_id("../state"));
        assert!(!is_valid_app_id("evui/../../etc"));
        assert!(!is_valid_app_id("a.b.c"));
        assert!(is_safe_rel_subpath("index.html"));
        assert!(is_safe_rel_subpath("assets/app.js"));
        assert!(!is_safe_rel_subpath("....//etc/passwd"));
        assert!(!is_safe_rel_subpath("../evpkg.json"));
        assert!(!is_safe_rel_subpath("/etc/passwd"));
    }

    #[test]
    fn offline_car_entitlement_ed25519_verification_matches_go_account_service() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk_hex = hex::encode(sk.verifying_key().to_bytes());
        let cert = CarEntitlementCert {
            schema: "evuios-entitlement/v1".into(),
            user_id: "usr_tesla_01".into(),
            vehicle_fingerprint: "infoz-300-12".into(),
            entitlement: "evui.pro".into(),
            pro_active: true,
            member_until: 1_900_000_000,
            issued_at: 1_800_000_000,
        };
        let raw = serde_json::to_vec(&cert).unwrap();
        let digest = Sha256::digest(&raw);
        let sig = sk.sign(&digest);
        let mut signed = SignedCarEntitlement {
            cert,
            pubkey_hex: pk_hex.clone(),
            signature_hex: hex::encode(sig.to_bytes()),
        };
        assert!(verify_offline_car_entitlement(&signed, Some(&pk_hex)).is_ok());

        // Tampering `member_until` by 1 second must fail verification!
        signed.cert.member_until += 1;
        assert!(verify_offline_car_entitlement(&signed, Some(&pk_hex)).is_err());
    }
}
