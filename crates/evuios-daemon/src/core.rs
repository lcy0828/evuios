//! All services in one place. Each has its own state and its own lock; none is held while another is
//! waited for, so a slow install cannot keep a window in front of the reversing camera.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use evpkg_spec::{Cap, Grant, Level, Manifest, SignalSensitivity, VEHICLE_SIGNALS, VehicleCategory, signal_spec, signals_in_category};
use evuios_api::{ApiError, Context, ErrorCode, FeatureReason};
use evuios_apps::{Apps, Sources, UNSIGNED};
use evuios_policy::RateLimiter;
use evuios_store::{AppStore, StoreError};
use evuios_vehicle::VehicleService;
use serde_json::{Value, json};

use crate::bus::{Bus, To};
use crate::native::NativeApps;
use crate::partners::{self, Right, Words};
use crate::privacy::{PrivacyLockConfig, Vault};
use crate::prompts::Prompts;
use crate::session::{Sessions, random_hex};
use crate::shelves::Shelf;
use crate::state::{Audit, AuditEntry, Grants, Saved, Settings, grant_of, migrate_v1};
use crate::windows::WebWindowManager;
use crate::{cameras, car_system, dashcam, media, notices, plugins};

/// A page that draws sixty times a second can ask for eight things each time.
pub const CALLS_PER_MINUTE: usize = 30_000;

#[derive(Clone, Debug)]
pub struct Config {
    /// For the car's screen.
    pub bind: SocketAddr,
    /// For everybody else. Later on: where it really is, if it is open.
    pub remote: Option<SocketAddr>,
    pub store_root: PathBuf,
    pub run_root: PathBuf,
    /// Where the car's own system is. `/`, except in tests.
    pub system_root: PathBuf,
    /// `evpkg dev`: unsigned packages are fine and nothing of the car is touched.
    pub dev: bool,
    /// Program that begins with [`helper`](crate::helper).
    pub plugin_host: PathBuf,
}

/// Tokens of EvuiOS's own pages. New at every start.
pub struct Keys {
    pub owner: String,
    pub pocket: String,
    pub ext: String,
    /// Shared only with signed built-in `channel` companions via `0600` runtime file so verified
    /// owner Tailscale requests can pass per-peer identity across local proxy hops.
    pub tsnet: String,
}

#[derive(Default)]
pub struct Runtime {
    /// When the battery level was last read, and what it was.
    pub battery: (u64, Option<u8>),
    pub suspended: bool,
    /// Page that receives the steering wheel's media keys.
    pub media_keys: Option<String>,
    /// Something the phone sent, waiting for the owner to accept it on the car's screen.
    pub phone_offer: Option<Value>,
    /// Checked packages waiting for the owner's decision.
    pub pending_installs: BTreeMap<String, crate::store::Held>,
    /// What is being fetched from a source, by app.
    pub fetching: BTreeMap<String, Arc<crate::store::Fetching>>,
    /// Steering wheel keys for the separate browser window, with increasing numbers.
    pub window_keys: VecDeque<(u64, String)>,
    /// Apps that are putting things back before they go. Nothing of them is started any more.
    pub leaving: BTreeSet<String>,
}

/// Baseline values captured for one `vehicle.raw.diff` session: `signal_name -> value`.
pub type RawBaseline = BTreeMap<String, Option<String>>;
/// Per-app active `vehicle.raw.diff` snapshots: `app_id -> (snapshot_id -> baseline)`.
pub type RawDiffSnapshots = BTreeMap<String, BTreeMap<String, RawBaseline>>;

pub struct Core {
    pub cfg: Config,
    pub basic_mode: bool,
    pub keys: Keys,
    pub official_key: Option<String>,
    pub store_key: Option<String>,
    pub preinstalled: crate::store::Preinstalled,
    pub vehicle: Arc<VehicleService>,
    pub apps: Apps,
    pub sources: Sources,
    pub settings: Saved<Settings>,
    pub grants: Saved<Grants>,
    pub partners: Saved<Words>,
    pub wants: crate::wants::Wants,
    pub backup: crate::backup::Backup,
    pub devices: crate::devices::Devices,
    pub places: crate::places::Places,
    pub privacy_cfg: Saved<PrivacyLockConfig>,
    pub privacy: Mutex<Vault>,
    audit: Audit,
    pub sessions: Sessions,
    pub prompts: Prompts,
    pub notices: notices::Notices,
    pub shares: crate::shares::Shares,
    pub asks: crate::asks::Asks,
    pub files: crate::files::Files,
    pub provided: crate::provided::Provided,
    pub bus: Bus,
    pub doors: crate::doors::Doors,
    pub browser: crate::browser::Browser,
    pub awake: Arc<crate::power::Awake>,
    pub once: crate::once::Once,
    pub live: crate::live::Live,
    pub limits: Mutex<RateLimiter>,
    pub shelves: crate::shelves::Shelves,
    pub automations: crate::engine::Automations,
    pub clock: crate::clock::Clock,
    pub plugins: plugins::Plugins,
    pub media: media::Media,
    pub windows: Arc<WebWindowManager>,
    pub native: NativeApps,
    pub modules: crate::module::Modules,
    pub car_table: crate::car_table::Current,
    pub consent: crate::consent::Consent,
    pub root: crate::root::Commands,
    pub cameras: cameras::LiveCameraHub,
    pub dashcam: dashcam::Dashcam,
    pub links: crate::to_phone::Links,
    pub logs: crate::logs::Logs,
    pub launcher: crate::launcher::Health,
    pub modes: crate::modes::ModeKeeper,
    pub statusbar: crate::statusbar::StatusBar,
    pub car_skin: crate::car_skin::CarSkinManager,
    pub apviz: crate::apviz_models::ApvizManager,
    pub updates: crate::updates::Updates,
    pub usage: crate::usage::Usage,
    /// Persistent BlueZ session, DisplayYesNo passkey agent, and Tesla dual-stack coordinator.
    pub bluetooth: crate::bluetooth::BluetoothManager,
    /// Global cabin audio focus & `/var/run/audiod/audiod.sock` arbiter.
    pub audio_focus: Arc<crate::audio_focus::AudioFocusHub>,
    /// Interactive simulated Wi-Fi / Bluetooth / Audio state used only in dev/simulator mode.
    pub sim_resources: Mutex<crate::sys_resources::SimResources>,
    /// App -> snapshot_id -> (signal_name -> baseline value) for `vehicle.raw.diff`.
    pub raw_snapshots: Mutex<RawDiffSnapshots>,
    pub runtime: Mutex<Runtime>,
    /// Asks for an orderly end and a new start.
    pub restart: tokio::sync::Notify,
    /// Why nothing but the store and settings may run, if so.
    pub safe_mode: Mutex<Option<String>>,
}

impl Core {
    pub fn new(cfg: Config) -> Arc<Self> {
        let root = &cfg.store_root;
        for sub in ["state", "apps", "data", "local-repos"] {
            let _ = std::fs::create_dir_all(root.join(sub));
        }
        // What the owner did and what apps saved is nobody else's business.
        for private in ["state", "data"] {
            let _ = std::fs::set_permissions(root.join(private), std::os::unix::fs::PermissionsExt::from_mode(0o700));
        }
        let _ = std::fs::create_dir_all(&cfg.run_root);
        let official_key = std::fs::read_to_string(root.join("local-repos/official.pub")).ok().map(|s| s.trim().to_ascii_lowercase());
        let official_key = official_key.filter(|s| s.len() == 64);
        // A store curator can list signed apps, never issue an OTA or a vehicle table.
        let store_key = std::fs::read_to_string(root.join("local-repos/store.pub"))
            .ok().map(|s| s.trim().to_ascii_lowercase())
            .filter(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()) && Some(k) != official_key.as_ref());
        migrate_v1(root, official_key.as_deref());
        let state = |n: &str| root.join("state").join(n);
        let now = now_s();
        let tsnet_path = cfg.run_root.join("tsnet.key");
        let tsnet = std::fs::read_to_string(&tsnet_path)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| s.len() >= 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or_else(|| {
                let k = random_hex::<24>();
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create(true).truncate(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
                if let Ok(mut f) = opts.open(&tsnet_path) {
                    use std::io::Write;
                    let _ = f.write_all(k.as_bytes());
                    let _ = std::fs::set_permissions(&tsnet_path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
                }
                k
            });
        let keys = Keys { owner: random_hex::<24>(), pocket: random_hex::<24>(), ext: random_hex::<24>(), tsnet };
        let settings: Saved<Settings> = Saved::open(state("settings.json"));
        if cfg.dev {
            let _ = settings.change(|s| s.developer_mode = true);
        }
        let core = Self {
            basic_mode: cfg.run_root.join("basic-mode").is_file(),
            preinstalled: crate::store::Preinstalled::read(root),
            vehicle: VehicleService::new(state("vehicle-ledger.json")),
            apps: Apps::open(root, official_key.clone(), now),
            sources: Sources::open(state("sources.json"), official_key.clone()),
            grants: Saved::open(state("grants.json")),
            partners: Saved::open(state("partners.json")),
            wants: crate::wants::Wants::open(state("wants.json")),
            backup: crate::backup::Backup::open(root, now),
            restart: tokio::sync::Notify::default(),
            devices: crate::devices::Devices::open(state("devices.json")),
            places: crate::places::Places::open(state("places.json")),
            privacy_cfg: Saved::open(state("privacy.json")),
            privacy: Mutex::default(),
            audit: Audit::open(state("audit.json")),
            sessions: Sessions::default(),
            prompts: Prompts::default(),
            notices: notices::Notices::default(),
            shares: crate::shares::Shares::default(),
            asks: crate::asks::Asks::default(),
            files: crate::files::Files::default(),
            provided: crate::provided::Provided::default(),
            bus: Bus::default(),
            doors: crate::doors::Doors::default(),
            browser: crate::browser::Browser::default(),
            awake: crate::power::Awake::new(&cfg),
            once: crate::once::Once::default(),
            live: crate::live::Live::default(),
            limits: Mutex::default(),
            shelves: crate::shelves::Shelves::default(),
            automations: crate::engine::Automations::open(state("automations.json")),
            clock: crate::clock::Clock::open(state("clock.json")),
            plugins: plugins::Plugins::default(),
            media: media::Media::default(),
            windows: Arc::new(WebWindowManager::new(&cfg.run_root, root, cfg.bind.port(), &keys.ext)),
            native: NativeApps::default(),
            modules: crate::module::Modules::default(),
            car_table: crate::car_table::Current::default(),
            consent: crate::consent::Consent::default(),
            root: crate::root::Commands::default(),
            cameras: cameras::LiveCameraHub::new(&cfg.system_root, &cfg.run_root),
            dashcam: dashcam::Dashcam::default(),
            links: crate::to_phone::Links::default(),
            logs: crate::logs::Logs::default(),
            launcher: crate::launcher::Health::default(),
            modes: crate::modes::ModeKeeper::default(),
            statusbar: crate::statusbar::StatusBar::default(),
            car_skin: crate::car_skin::CarSkinManager::default(),
            apviz: crate::apviz_models::ApvizManager::default(),
            updates: crate::updates::Updates::default(),
            usage: crate::usage::Usage::default(),
            bluetooth: crate::bluetooth::BluetoothManager::new(),
            audio_focus: crate::audio_focus::AudioFocusHub::new(cfg.system_root.clone()),
            sim_resources: Mutex::default(),
            raw_snapshots: Mutex::default(),
            runtime: Mutex::default(),
            safe_mode: Mutex::new(settings.read(|s| s.held_back.clone().or_else(|| safe_mode_reason(s.unfinished_starts.max(crashes()))))),
            settings,
            official_key,
            store_key,
            keys,
            cfg,
        };
        let core = Arc::new(core);
        if core.cfg.system_root == Path::new("/") {
            crate::bluetooth::cleanup_legacy_bt_power_mcu_bind(&core.cfg.run_root);
        }
        crate::privacy::write_summary(&core);
        core
    }

    pub fn now(&self) -> u64 {
        now_s()
    }

    /// The screen has been off for a while, and this app does not go on without it. Somebody who waits for its
    /// help gets it all the same.
    pub fn rests(&self, app_id: &str) -> bool {
        let goes_on = || self.apps.manifest(app_id).is_some_and(|m| m.plugin.as_ref().is_some_and(|p| p.while_off));
        self.runtime.lock().unwrap().suspended && !goes_on() && !self.provided.is_asked(app_id)
    }

    pub fn port(&self) -> u16 {
        self.cfg.bind.port()
    }

    pub fn publisher_label(&self, app_id: &str) -> String {
        self.apps.get(app_id).map(|a| publisher_zh(a.official, &a.publisher, a.manifest())).unwrap_or_default()
    }

    pub fn app_name(&self, app_id: &str) -> String {
        self.apps.manifest(app_id).map_or_else(|| if app_id == "evuios" { "EvuiOS" } else { app_id }.to_owned(), |m| m.name)
    }

    /// Official means signed with the official key, not named like it.
    pub fn is_official(&self, app_id: &str) -> bool {
        self.apps.get(app_id).is_some_and(|a| a.official)
    }

    /// Bundled apps marked `hidden` in `preinstalled.json` remain out of sight until explicitly
    /// revealed in Advanced settings (`show_hidden_apps`).
    pub fn is_app_hidden(&self, app_id: &str) -> bool {
        !self.settings.read(|s| s.show_hidden_apps) && self.preinstalled.is_hidden(app_id)
    }

    // ------------------------------------------------------------ permissions

    pub fn grant(&self, app_id: &str, cap: Cap) -> Grant {
        self.grants.read(|g| grant_of(g, app_id, cap))
    }

    /// The same for anything that the owner can allow.
    pub fn grant_for(&self, app_id: &str, right: &Right) -> Grant {
        match right {
            Right::Cap(c) => self.grant(app_id, *c),
            Right::App(_) if self.grant(app_id, Cap::Actions) == Grant::Deny => Grant::Deny,
            Right::App(other) => partners::word(self, app_id, other),
        }
    }

    /// Whether content that has a place in it may go to this part of an app as it is, for example a
    /// recorded clip. Nobody is asked about it: it comes along with something else.
    pub fn may_know_places(&self, app_id: &str, part: Context) -> bool {
        let allowed = match self.grant(app_id, Cap::Location) {
            Grant::Always => true,
            Grant::WhileUsing => part == Context::Ui,
            _ => false,
        };
        allowed && self.apps.manifest(app_id).is_some_and(|m| m.declares(Cap::Location))
    }

    pub fn grants_view(&self, m: &Manifest) -> Value {
        self.grants.read(|g| json!(m.caps().into_iter().map(|c| (c.wire(), grant_of(g, &m.app_id, c))).collect::<BTreeMap<_, _>>()))
    }

    pub fn set_grant(&self, app_id: &str, cap: Cap, grant: Grant) -> Result<(), ApiError> {
        if !cap.accepts(grant) {
            return Err(ApiError::invalid("这项权限没有这个选项"));
        }
        // It would be waiting there for whoever comes next under this name.
        if !self.apps.manifest(app_id).is_some_and(|m| m.declares(cap)) {
            return Err(ApiError::new(ErrorCode::NotDeclared, "应用已经卸载，或者不再申请这项权限"));
        }
        self.grants
            .change(|g| g.entry(app_id.to_owned()).or_default().insert(cap, grant))
            .map_err(|_| ApiError::from(ErrorCode::Internal))?;
        self.wants.decided(app_id, &cap.into());
        if grant == Grant::Deny {
            self.stop_using(app_id, cap);
        }
        if cap == Cap::Root {
            // What the owner has agreed to once goes on until it ends.
            if !matches!(grant, Grant::Always | Grant::EveryTime) {
                self.root.end(app_id);
            }
            self.consent.decided(app_id);
        }
        self.told_of(app_id, cap, now_zh(grant));
        Ok(())
    }

    pub fn set_right(&self, app_id: &str, right: &Right, grant: Grant) -> Result<(), ApiError> {
        let Right::App(other) = right else { return self.set_grant(app_id, right.cap(), grant) };
        partners::decide(self, app_id, other, grant)?;
        self.wants.decided(app_id, right);
        self.told_of(app_id, right.cap(), &format!("使用“{}”：{}", self.app_name(other), now_zh(grant)));
        Ok(())
    }

    pub fn is_signal_denied(&self, app_id: &str, signal_id: &str) -> bool {
        self.settings.read(|s| s.denied_vehicle_signals.get(app_id).is_some_and(|set| set.contains(signal_id)))
    }

    pub fn denied_signals_for(&self, app_id: &str) -> BTreeSet<String> {
        self.settings.read(|s| s.denied_vehicle_signals.get(app_id).cloned().unwrap_or_default())
    }

    /// Individually block or allow one sensitive vehicle signal for an app, on top of category grants.
    pub fn set_signal_denied(&self, app_id: &str, signal_id: &str, denied: bool) -> Result<(), ApiError> {
        let spec = signal_spec(signal_id).ok_or_else(|| ApiError::invalid("不认识的车况字段"))?;
        if spec.sensitivity != SignalSensitivity::Sensitive {
            return Err(ApiError::invalid("只有敏感车况字段支持单独关闭"));
        }
        if !self.apps.manifest(app_id).is_some_and(|m| m.declares(spec.cap())) {
            return Err(ApiError::new(ErrorCode::NotDeclared, "应用没有申请该车况分类的权限"));
        }
        self.settings
            .change(|s| {
                let set = s.denied_vehicle_signals.entry(app_id.to_owned()).or_default();
                if denied {
                    set.insert(signal_id.to_owned());
                } else {
                    set.remove(signal_id);
                }
                if set.is_empty() {
                    s.denied_vehicle_signals.remove(app_id);
                }
            })
            .map_err(|_| ApiError::from(ErrorCode::Internal))?;
        let msg = if denied {
            format!("单独关闭了敏感车况“{}”", spec.title_zh)
        } else {
            format!("恢复了敏感车况“{}”的读取", spec.title_zh)
        };
        self.told_of(app_id, spec.cap(), &msg);
        Ok(())
    }

    /// Hot-updatable L3 Chinese dictionary for raw vehicle variables (`store_root/signal-dict.json`
    /// overlaid on the built-in seed dictionary).
    pub fn raw_dict(&self) -> BTreeMap<String, evpkg_spec::RawSignalDictEntry> {
        evpkg_spec::RawSignalDict::load_with_builtin(&self.cfg.store_root.join("signal-dict.json"))
    }

    /// 12-category Chinese vehicle telemetry catalog. `include_live` adds live readings for Settings UI.
    pub fn vehicle_catalog(&self, include_live: bool) -> Value {
        let now = std::time::Instant::now();
        let snap = include_live.then(|| self.vehicle.snapshot());
        let categories: Vec<Value> = VehicleCategory::ALL
            .iter()
            .map(|&cat| {
                let specs: Vec<_> = signals_in_category(cat).collect();
                let available = specs.iter().filter(|s| self.vehicle.signal_available(s)).count();
                json!({
                    "id": cat.wire(),
                    "title_zh": cat.title_zh(),
                    "cap": cat.cap().wire(),
                    "sensitive": cat.cap().level() == Level::Sensitive,
                    "signal_count": specs.len(),
                    "available_count": available,
                })
            })
            .collect();
        let signals: Vec<Value> = VEHICLE_SIGNALS
            .iter()
            .map(|spec| {
                let mut item = json!({
                    "id": spec.id,
                    "category": spec.category.wire(),
                    "title_zh": spec.title_zh,
                    "unit": spec.unit,
                    "value_type": spec.value_type.wire(),
                    "choices": spec.value_type.choices(),
                    "stale_after_ms": spec.stale_after_ms,
                    "cap": spec.cap().wire(),
                    "sensitivity": spec.sensitivity,
                    "verified_on_car": spec.verified_on_car,
                    "available_on_car": self.vehicle.signal_available(spec),
                });
                if let Some(s) = &snap {
                    item["reading"] = s.extended_reading(spec, now);
                }
                item
            })
            .collect();
        json!({"categories": categories, "signals": signals})
    }

    /// The owner has changed what an app may do.
    fn told_of(&self, app_id: &str, cap: Cap, detail: &str) {
        self.audit(app_id, Some(cap), "system", detail);
        if let Some(m) = self.apps.manifest(app_id) {
            self.bus.send(To::App(app_id.into()), "permission.changed", self.grants_view(&m));
        }
        self.bus.send(To::System, "state.changed", json!({}));
    }

    /// Withdrawing a permission ends what is already running, not only the next request.
    fn stop_using(&self, app_id: &str, cap: Cap) {
        match cap {
            Cap::OtaBlock => self.vehicle.release(app_id),
            Cap::KeepAwake if self.is_kept_awake_by(app_id) => self.end_keep_awake(),
            Cap::Install => crate::store::stop_for(self, app_id),
            // Camera streams look at the grant themselves, see `media`.
            _ => {}
        }
    }

    pub fn audit(&self, app_id: &str, cap: Option<Cap>, decision: &str, detail: &str) {
        self.audit.add(AuditEntry {
            at: self.now(),
            app_id: app_id.into(),
            app_name: self.app_name(app_id),
            cap,
            decision: decision.into(),
            detail: detail.into(),
            times: 1,
        });
    }

    pub fn audit_log(&self) -> &Audit {
        &self.audit
    }

    // ------------------------------------------------------------ storage

    fn shelf(&self, app_id: &str) -> Result<Arc<Shelf>, ApiError> {
        Ok(self.shelves.at(self.apps.data_dir(app_id).ok_or(ErrorCode::SessionExpired)?))
    }

    /// Does something with what an app keeps, after everything the app has asked for before.
    pub async fn with_store<R: Send + 'static>(&self, app_id: &str, f: impl FnOnce(&AppStore) -> Result<R, StoreError> + Send + 'static) -> Result<R, ApiError> {
        self.shelf(app_id)?.with(f).await.ok_or_else(|| self.no_answer(app_id))?.map_err(not_stored)
    }

    /// `None` takes the value away.
    pub async fn change_value(&self, app_id: &str, key: String, value: Option<Value>) -> Result<(), ApiError> {
        self.shelf(app_id)?.change(key, value).await.ok_or_else(|| self.no_answer(app_id))?.map_err(not_stored)
    }

    fn no_answer(&self, app_id: &str) -> ErrorCode {
        let gone = self.apps.get(app_id).is_none() || self.runtime.lock().unwrap().leaving.contains(app_id);
        if gone { ErrorCode::SessionExpired } else { ErrorCode::Internal }
    }

    // ------------------------------------------------------------ how often

    /// Whatever an app asks for is counted together. Only one that goes round in circles gets there, and
    /// then the others still have to have their turn.
    pub fn one_more_call(&self, app_id: &str) -> Result<(), ApiError> {
        if self.limits.lock().unwrap().allow(app_id, "call", CALLS_PER_MINUTE, 60, self.now()) { Ok(()) } else { Err(ErrorCode::RateLimited.into()) }
    }

    // ------------------------------------------------------------ features

    pub fn unavailable(&self, feature: &str) -> Option<FeatureReason> {
        let car = Path::new("/usr/tesla").exists() || self.cfg.dev;
        match feature {
            "camera.live" => (!car).then_some(FeatureReason::FirmwareUnsupported),
            // A drive may come at any time; the feature itself is there.
            "dashcam" => (!car && dashcam::locate_teslacam_root().is_none()).then_some(FeatureReason::FirmwareUnsupported),
            "power.keep_awake" => (!car_system::keep_awake_supported(&self.cfg.system_root) && !self.cfg.dev).then_some(FeatureReason::FirmwareUnsupported),
            f => match self.vehicle.unavailable(f) {
                Some(FeatureReason::PluginNotConnected) if !self.cfg.dev && crate::car_table::unknown_car(self) => Some(FeatureReason::FirmwareUnsupported),
                r => r,
            },
        }
    }

    pub fn features(&self) -> Value {
        let mut names: Vec<&str> = evuios_api::METHODS.iter().filter_map(|m| m.feature).collect();
        names.push("vehicle.state");
        let each: Vec<String> = evuios_api::BODY_ACTIONS.iter().map(|a| format!("vehicle.body.{}", a.name)).collect();
        names.extend(each.iter().map(String::as_str));
        names.sort_unstable();
        names.dedup();
        let view = |f: &str| match self.unavailable(f) {
            None => json!({"available": true}),
            Some(r) => json!({"available": false, "reason": r}),
        };
        names.into_iter().map(|f| (f.to_owned(), view(f))).collect::<serde_json::Map<_, _>>().into()
    }

    // ------------------------------------------------------------ power

    pub fn is_kept_awake_by(&self, app_id: &str) -> bool {
        self.awake.get().is_some_and(|k| k.app_id == app_id)
    }

    pub fn end_keep_awake(&self) {
        drop(self.let_it_sleep());
    }

    /// Answers once the car knows. That takes a program of the car, so only who is about to leave waits for it.
    pub fn let_it_sleep(&self) -> tokio::sync::oneshot::Receiver<()> {
        let (done, wait) = tokio::sync::oneshot::channel();
        if self.awake.set(None).is_some() {
            let awake = self.awake.clone();
            std::thread::spawn(move || {
                let _ = awake.tell().inspect_err(|why| tracing::warn!(%why, "the car was not told that it may sleep"));
                let _ = done.send(());
            });
        }
        self.bus.send(To::System, "state.changed", json!({}));
        wait
    }

    pub fn is_light(&self) -> bool {
        crate::themes::effective(self).0.is_light
    }

    pub fn theme_changed(&self) {
        self.bus.send(To::Everyone, "theme.changed", json!({"light": self.is_light()}));
    }

    pub fn is_stopped(&self) -> bool {
        self.safe_mode.lock().unwrap().is_some() || self.settings.read(|s| s.maintenance)
    }

    /// Whether the parts of an app that need no page may be started.
    pub fn may_run_behind(&self, app_id: &str) -> bool {
        !self.is_stopped() && !self.runtime.lock().unwrap().leaving.contains(app_id) && !self.is_kept_off(app_id)
    }

    /// They stay off until somebody switches them on in the settings.
    pub fn is_kept_off(&self, app_id: &str) -> bool {
        self.settings.read(|s| s.background_off.contains(app_id))
    }
}

/// Who has made an app. Anybody can call themselves anything, so what we say about them comes first.
pub fn publisher_zh(official: bool, publisher: &str, m: &Manifest) -> String {
    match publisher {
        _ if official => "EvuiOS 官方".into(),
        UNSIGNED => "开发版，没有签名".into(),
        key => format!("第三方 · {}（{}）", m.publisher_name(), &key[..key.len().min(8)]),
    }
}

fn now_zh(grant: Grant) -> &'static str {
    match grant {
        Grant::Ask => "恢复为用到时再问",
        Grant::WhileUsing => "改为使用时允许",
        Grant::Always => "改为始终允许",
        Grant::EveryTime => "改为每次都问你",
        Grant::Fuzzy => "改为给虚构的值",
        Grant::Deny => "改为不允许",
    }
}

/// Why nothing came of it, for the app and its developer.
pub fn not_stored(e: StoreError) -> ApiError {
    match e {
        StoreError::InvalidName => ApiError::invalid("名称或路径无效"),
        StoreError::NotFound => ApiError::invalid("文件不存在"),
        StoreError::InTheWay => ApiError::invalid("这个位置上已经有同名的文件夹，或者路径中间的某一段是文件"),
        StoreError::Full { quota } => ApiError::new(ErrorCode::QuotaExceeded, format!("超出 {} MB 的空间", quota / 1024 / 1024)),
        StoreError::NoSpace => ApiError::new(ErrorCode::QuotaExceeded, "车机的存储空间已经用完，没有保存"),
        StoreError::Damaged => ApiError::new(ErrorCode::Internal, "保存的数据已损坏，无法读取"),
        StoreError::Io(e) => {
            tracing::warn!("app storage: {e}");
            ApiError::new(ErrorCode::Internal, "读写失败")
        }
    }
}

pub fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Counted by the keeper, which remembers across starts.
fn crashes() -> u32 {
    std::env::var(crate::keeper::CRASHES).ok().and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// An `EVUIOS_SAFE_MODE` file on a USB drive, or two starts in a row that did not last 30 seconds,
/// or two crashes within ten minutes.
fn safe_mode_reason(unfinished_starts: u32) -> Option<String> {
    let usb = ["/mnt/usb", "/mnt/media", "/media", "/run/media"];
    if usb.iter().any(|r| Path::new(r).join("EVUIOS_SAFE_MODE").exists()) {
        return Some("检测到 U 盘里的 EVUIOS_SAFE_MODE 文件".into());
    }
    (unfinished_starts >= 2).then(|| "连续两次意外退出".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_passes_for_evuios() {
        let m = |author: &str| serde_json::from_value::<Manifest>(json!({"schema": evpkg_spec::MANIFEST_SCHEMA, "app_id": "community.demo", "version": "1.0.0", "name": "演示", "summary": "x", "author": author, "platform": {"api": 1}})).unwrap();
        assert_eq!(publisher_zh(true, "0123456789abcdef", &m("谁")), "EvuiOS 官方");
        assert_eq!(publisher_zh(false, "0123456789abcdef", &m("EvuiOS 官方")), "第三方 · EvuiOS 官方（01234567）");
        assert_eq!(publisher_zh(false, "0123456789abcdef", &m("")), "第三方 · community（01234567）");
        assert_eq!(publisher_zh(false, UNSIGNED, &m("EvuiOS 官方")), "开发版，没有签名");
    }
}
