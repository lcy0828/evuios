//! What the owner decided, one file per subject under `state/`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use evpkg_spec::automation::Automation;
use evpkg_spec::{Cap, DrivingRule, Grant, Manifest};
use evuios_store::{Loaded, load_json, save_json};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::privacy::PrivacyLockConfig;

/// A value and its file. Changes are written before they take effect.
pub struct Saved<T> {
    path: PathBuf,
    value: RwLock<T>,
    pub damaged: bool,
}

impl<T: Clone + Default + Serialize + DeserializeOwned> Saved<T> {
    pub fn open(path: PathBuf) -> Self {
        let loaded = load_json(&path);
        let damaged = matches!(loaded, Loaded::Damaged);
        if damaged {
            tracing::error!(?path, "state file and its backup are unreadable");
        }
        Self { path, value: RwLock::new(loaded.value().unwrap_or_default()), damaged }
    }

    pub fn get(&self) -> T {
        self.value.read().unwrap().clone()
    }

    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.value.read().unwrap())
    }

    pub fn change<R>(&self, f: impl FnOnce(&mut T) -> R) -> io::Result<R> {
        let mut g = self.value.write().unwrap();
        let mut next = g.clone();
        let r = f(&mut next);
        save_json(&self.path, &next).inspect_err(|e| tracing::error!(%e, path = ?self.path, "state not saved"))?;
        *g = next;
        Ok(r)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shortcut {
    pub id: String,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub driving: DrivingRule,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppRules {
    /// Rule id -> fingerprint of what the owner agreed to. A changed rule is off again.
    #[serde(default)]
    pub enabled: BTreeMap<String, String>,
    /// Rules made with `automation.put`.
    #[serde(default)]
    pub own: Vec<Automation>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusBarStyle {
    /// Borderless monochrome icons & text blending directly into Tesla's OEM status bar.
    #[default]
    Native,
    /// Subtle translucent frosted surface.
    Glass,
    /// Rounded pill frame.
    Pill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusBarAnchor {
    /// Automatically chooses the open OEM gap and mirrors between LHD and RHD vehicles.
    #[default]
    Auto,
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerBarConfig {
    /// Classic 2–4px top-edge dynamic Power & Regen energy bar (touch-transparent via XShape).
    pub enabled: bool,
    pub height_px: u8,
    /// `"top_edge"` (`y = 0`) or `"below_bar"` (`y = 42`).
    pub position: String,
    /// Show subtle breathing green progress bar along the top edge while parked and charging.
    pub show_charge_pulse: bool,
}

impl Default for PowerBarConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            height_px: 3,
            position: "top_edge".into(),
            show_charge_pulse: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HudWidgetConfig {
    /// `"tires"`, `"power_battery"`, or `"climate_nav"`.
    pub id: String,
    pub enabled: bool,
    /// Safe symbiotic dock anchor: `"bottom_right"`, `"top_right"`, or `"bottom_left"`.
    /// Never allowed inside the speed/gear/telltale safety keep-out zone.
    pub anchor: String,
}

pub fn default_hud_widgets() -> Vec<HudWidgetConfig> {
    vec![
        HudWidgetConfig { id: "tires".into(), enabled: false, anchor: "bottom_left".into() },
        HudWidgetConfig { id: "power_battery".into(), enabled: false, anchor: "bottom_right".into() },
        HudWidgetConfig { id: "climate_nav".into(), enabled: false, anchor: "top_right".into() },
    ]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusBarConfig {
    pub enabled: bool,
    /// One-tap privacy hide without stopping background apps or services.
    pub hidden: bool,
    /// One-tap Service/Valet clean mode: hides all L1 overlays & temporarily suspends L3/L4 visual mounts
    /// while keeping all owner customization configs intact.
    pub stealth_clean_mode: bool,
    pub style: StatusBarStyle,
    pub position: StatusBarAnchor,
    /// Horizontal fine-tuning in pixels (`-360..=360`).
    pub offset_x: i16,
    /// Compact capsule spacing for higher HUD density.
    pub compact: bool,
    /// Probe OEM top-bar occupancy and shift clear of dynamic OEM icons.
    pub auto_avoid: bool,
    /// Auto-hide when fullscreen media/games or `screen.fill(true)` is active.
    pub hide_in_fullscreen: bool,
    /// Auto-hide all third-party items while the car screen privacy lock is active.
    pub hide_when_locked: bool,
    /// Optional tabular low-voltage battery HUD (e.g. `15.4V`). Off by default.
    pub show_hud_lv: bool,
    /// Optional tabular CPU temp / network rate HUD. Off by default.
    pub show_hud_sys: bool,
    /// Long-press (0.6s) action on the EvuiOS bar emblem: `open_home`, `open_sentry`, or `toggle_hidden`.
    pub long_press_action: String,
    /// Individual item or app IDs hidden from the top bar for privacy.
    pub hidden_items: BTreeSet<String>,
    /// Owner-defined capsule ordering (unlisted items append in canonical order).
    pub item_order: Vec<String>,
    /// Classic dynamic Power & Regen bar configuration.
    pub power_bar: PowerBarConfig,
    /// Symbiotic floating HUD micro-cards on the native car screen.
    pub widgets: Vec<HudWidgetConfig>,
}

impl Default for StatusBarConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hidden: false,
            stealth_clean_mode: false,
            style: StatusBarStyle::Native,
            position: StatusBarAnchor::Auto,
            offset_x: 0,
            compact: false,
            auto_avoid: true,
            hide_in_fullscreen: true,
            hide_when_locked: true,
            show_hud_lv: false,
            show_hud_sys: false,
            long_press_action: "open_home".into(),
            hidden_items: BTreeSet::new(),
            item_order: Vec::new(),
            power_bar: PowerBarConfig::default(),
            widgets: default_hud_widgets(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreensaverConfig {
    pub enabled: bool,
    /// `"minimal_clock"`, `"energy_gauge"`, or `"car_stage"`.
    pub style: String,
    /// Idle minutes in Park before auto-entering screensaver (`0` = manual / charging only).
    pub auto_idle_minutes: u8,
    /// Automatically enter screensaver when parked and actively charging (after 1 min idle).
    pub auto_when_charging: bool,
}

impl Default for ScreensaverConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            style: "car_stage".into(),
            auto_idle_minutes: 0,
            auto_when_charging: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiViewTweak {
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub offset_x: i16,
    #[serde(default)]
    pub offset_y: i16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    /// `"theme"` (default), `"custom"` (uploaded wallpaper), or `"package:<app_id>"`.
    pub wallpaper_source: String,
    /// Darkening / contrast overlay over custom wallpaper (`0..=90`).
    pub dim_percent: u8,
    /// Optional custom primary accent hex (`#RRGGBB`).
    pub accent_override: Option<String>,
    /// Card background opacity (`55..=100`).
    pub card_opacity_percent: u8,
    /// `"theme"`, `"sharp"`, `"tesla"`, or `"pill"`.
    pub radius_preset: String,
    /// EvuiOS UI global font scale percentage (`92` compact, `100` standard, `112` large, `125` extra large).
    pub ui_font_scale: u8,
    /// EvuiOS UI font family (`"system"` Tesla/Noto crisp default, `"rounded"`, `"serif"`, `"mono"`, or `"custom"`).
    pub ui_font_family: String,
    /// Cockpit UI layout style: `"cockpit"` (澎湃双栏座舱, default), `"zen"` (澎湃极简沉浸), or `"rail"` (澎湃左侧常驻栏).
    pub ui_layout: String,
    /// Right-column 3D cockpit desktop preset: `"live"` (方案 B 动态活卡片，默认), `"wraps"` (方案 A 一键换痛车), or `"dock"` (方案 C 纯粹大图标 + Dock).
    #[serde(default = "default_desktop_style")]
    pub desktop_style: String,
    /// Home app grid density (`4`, `5`, or `6` columns).
    pub grid_columns: u8,
    /// Ordered dashboard status cards shown on EvuiOS Home (`hotspot`, `car`, `tires`, `sentry`, `lv_system`, `climate`).
    pub dashboard_cards: Vec<String>,
    /// Standby / charging full-screen screensaver preferences.
    pub screensaver: ScreensaverConfig,
    /// Owner preference when applying skins that require `QtCar` UI reload:
    /// `"confirm_immediate"` (default: prompt owner & reload immediately ~3-5s black screen)
    /// or `"defer_until_sleep"` (apply silently in background during next locked sleep).
    pub reload_policy: String,
    /// True when mounted font/model changes are queued for silent reload upon locked sleep.
    pub pending_sleep_reload: bool,
    /// Mix-and-match active source (`None` = OEM default, `Some("custom")` = uploaded, `Some("<app_id>")` = store package).
    pub car_wrap_source: Option<String>,
    pub car_plate_source: Option<String>,
    /// `None` = OEM default, `Some("oem:<variant>")` = OEM variant swap, `Some("<app_id>")` = store 3D car model pack.
    pub car_model_source: Option<String>,
    pub font_source: Option<String>,
    pub lock_chime_source: Option<String>,
    /// Custom 3D stage base paint hex (`#RRGGBB`), finish (`gloss`|`metallic`|`matte`), body (`model_y`|`model_3`), & wheel style.
    pub preview_paint_hex: String,
    pub preview_paint_finish: String,
    pub preview_car_body: String,
    pub preview_wheel_style: String,
    /// Per-app custom display title in the car's app drawer (`app_id -> custom_title`).
    pub launcher_titles: BTreeMap<String, String>,
    /// Non-safety `QtCar` `DisplayView` layout tweaks (`view_name -> tweak`).
    pub ui_tweaks: BTreeMap<String, UiViewTweak>,
    /// Subscribed `apviz.json` v1 community 3D vehicle model repository URLs.
    #[serde(default = "crate::apviz_models::default_repo_list")]
    pub apviz_repos: Vec<String>,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            wallpaper_source: "theme".into(),
            dim_percent: 45,
            accent_override: None,
            card_opacity_percent: 100,
            radius_preset: "theme".into(),
            ui_font_scale: 100,
            ui_font_family: "system".into(),
            ui_layout: "cockpit".into(),
            desktop_style: default_desktop_style(),
            grid_columns: 5,
            dashboard_cards: vec!["hotspot".into(), "car".into(), "tires".into(), "sentry".into()],
            screensaver: ScreensaverConfig::default(),
            reload_policy: "confirm_immediate".into(),
            pending_sleep_reload: false,
            car_wrap_source: None,
            car_plate_source: None,
            car_model_source: None,
            font_source: None,
            lock_chime_source: None,
            preview_paint_hex: "#d8dde6".into(),
            preview_paint_finish: "metallic".into(),
            preview_car_body: "model_y".into(),
            preview_wheel_style: "uberturbine".into(),
            launcher_titles: BTreeMap::new(),
            ui_tweaks: BTreeMap::new(),
            apviz_repos: crate::apviz_models::default_repo_list(),
        }
    }
}

fn default_desktop_style() -> String {
    "live".into()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModePersistPolicy {
    /// Active for the current session only; never re-applied after sleep or UI reload.
    #[default]
    Session,
    /// Re-applied across sleep/wake and QtCar reloads for 24 hours, then automatically pruned.
    Hours24,
    /// Re-applied across sleep/wake and QtCar reloads until the owner disables it.
    Always,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedModeEntry {
    pub value: String,
    #[serde(default)]
    pub policy: ModePersistPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceRollback {
    pub id: String,
    pub saved_at: u64,
    pub label: String,
    pub theme: String,
    pub theme_follows_day_night: bool,
    pub appearance: AppearanceConfig,
    pub power_bar: PowerBarConfig,
    pub widgets: Vec<HudWidgetConfig>,
    pub statusbar_enabled: bool,
    pub statusbar_hidden: bool,
    pub statusbar_style: StatusBarStyle,
    pub statusbar_position: StatusBarAnchor,
    pub statusbar_offset_x: i16,
    pub statusbar_compact: bool,
    pub statusbar_auto_avoid: bool,
    pub statusbar_hide_in_fullscreen: bool,
    pub statusbar_hide_when_locked: bool,
    pub statusbar_show_hud_lv: bool,
    pub statusbar_show_hud_sys: bool,
    pub statusbar_long_press_action: String,
}

impl Default for AppearanceRollback {
    fn default() -> Self {
        let sb = StatusBarConfig::default();
        Self {
            id: String::new(),
            saved_at: 0,
            label: String::new(),
            theme: "theme.hyperos".into(),
            theme_follows_day_night: false,
            appearance: AppearanceConfig::default(),
            power_bar: sb.power_bar,
            widgets: sb.widgets,
            statusbar_enabled: sb.enabled,
            statusbar_hidden: sb.hidden,
            statusbar_style: sb.style,
            statusbar_position: sb.position,
            statusbar_offset_x: sb.offset_x,
            statusbar_compact: sb.compact,
            statusbar_auto_avoid: sb.auto_avoid,
            statusbar_hide_in_fullscreen: sb.hide_in_fullscreen,
            statusbar_hide_when_locked: sb.hide_when_locked,
            statusbar_show_hud_lv: sb.show_hud_lv,
            statusbar_show_hud_sys: sb.show_hud_sys,
            statusbar_long_press_action: sb.long_press_action,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppearancePreset {
    pub id: String,
    pub name: String,
    pub created_at: u64,
    pub snapshot: AppearanceRollback,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OtaGuardConfig {
    /// Block system firmware OTA pulls (sv down + UID iptables + va.tesla.cn hosts + UI suppress).
    pub block_firmware: bool,
    /// Independently block navigation map & game package updates (`gadget-updater`, default false).
    pub block_maps_games: bool,
    /// Intercept cloud Odin `PROC_ICE_X_REBOOT.py` forced reboot task while OTA block is active.
    pub block_cloud_reboot: bool,
    /// Auto-clean partial firmware downloads on boot/wake while parked and not flashing.
    pub auto_clean_on_boot: bool,
}

impl Default for OtaGuardConfig {
    fn default() -> Self {
        Self {
            block_firmware: false,
            block_maps_games: false,
            block_cloud_reboot: true,
            auto_clean_on_boot: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetryConfig {
    /// Opt-in automatic redacted error reporting to our official diagnostic endpoint (default false).
    pub auto_error_report: bool,
    /// Optional custom diagnostic endpoint override; empty uses official source origin.
    pub endpoint_override: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The app that the owner sees first, in the place of EvuiOS's own home page.
    pub home: Option<String>,
    pub theme: String,
    pub theme_follows_day_night: bool,
    pub statusbar: StatusBarConfig,
    pub appearance: AppearanceConfig,
    /// Last appearance snapshot before a theme/layout/skin change, enabling 1-tap rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_appearance: Option<AppearanceRollback>,
    /// Multi-step rolling history of committed appearance snapshots (newest first, max 8).
    #[serde(default)]
    pub appearance_history: Vec<AppearanceRollback>,
    /// Owner-saved favorite theme/layout/skin combos (max 12).
    #[serde(default)]
    pub appearance_presets: Vec<AppearancePreset>,
    pub developer_mode: bool,
    /// Unlock writing `Critical` raw vehicle signals (steering, brakes, gear, autopilot, auth)
    /// on the car screen while parked, with mandatory per-write red confirmation.
    pub allow_critical_raw_write: bool,
    /// Everything except the store and settings is stopped.
    pub maintenance: bool,
    /// Bundled apps that have been on this car. Each is installed once; removing one is respected.
    pub bundled: BTreeSet<String>,
    pub unfinished_starts: u32,
    /// Why nothing but the store and the settings may run until the owner says otherwise.
    pub held_back: Option<String>,
    /// Did not start, or kept crashing. Offered again only when the owner looks for it.
    pub failed_update: String,
    /// The online source was added once; removing it is respected.
    pub online_source_done: bool,
    pub store_source_done: bool,
    pub oem_extras: BTreeSet<String>,
    pub app_settings: BTreeMap<String, BTreeMap<String, Value>>,
    pub rules: BTreeMap<String, AppRules>,
    pub shortcuts: BTreeMap<String, Vec<Shortcut>>,
    pub background_off: BTreeSet<String>,
    /// App -> what was said about it when a source had withdrawn it. The owner hears of it once.
    pub withdrawn: BTreeMap<String, String>,
    /// App -> individually restricted sensitive vehicle signal IDs (overrides category grant).
    pub denied_vehicle_signals: BTreeMap<String, BTreeSet<String>>,
    /// Owner-configured engineering & scene mode persistence targets (`mode_id -> entry`).
    pub car_modes: BTreeMap<String, PersistedModeEntry>,
    /// Per-app override for whether an icon is placed in the car's own app drawer.
    pub launcher_icons: BTreeMap<String, bool>,
    /// Whether hidden bundled apps (e.g. `evui.automation`, `evui.trips`) are shown again.
    pub show_hidden_apps: bool,
    /// Zero-rootfs 4-layer OTA upgrade guard settings.
    pub ota_guard: OtaGuardConfig,
    /// Keep OEM port-22 SSH alive while shifting to D/R via `/var/etc/override-ssh`.
    pub ssh_driving_override: bool,
    /// Salted hash of the 4–6 digit True Stealth Mode unlock PIN (never exposed in UI overviews).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stealth_pin_salt_hex: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stealth_pin_hash_hex: String,
    /// Digit length of the configured Stealth Mode PIN (`4..=6`, or `0` if unset).
    #[serde(default)]
    pub stealth_pin_len: u8,
    /// Opt-in redacted error reporting preferences.
    pub telemetry: TelemetryConfig,
    /// Custom low-battery stop threshold (%) for continuous Keep Awake (default 20%).
    pub keep_awake_min_soc: u8,
    /// Whether China-region native Service Mode geofence bypass hook is enabled.
    pub service_geofence_bypass: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            home: None,
            theme: "theme.hyperos".into(),
            theme_follows_day_night: false,
            statusbar: StatusBarConfig::default(),
            appearance: AppearanceConfig::default(),
            previous_appearance: None,
            appearance_history: Vec::new(),
            appearance_presets: Vec::new(),
            developer_mode: false,
            allow_critical_raw_write: false,
            maintenance: false,
            bundled: BTreeSet::new(),
            unfinished_starts: 0,
            held_back: None,
            failed_update: String::new(),
            online_source_done: false,
            store_source_done: false,
            oem_extras: BTreeSet::new(),
            app_settings: BTreeMap::new(),
            rules: BTreeMap::new(),
            shortcuts: BTreeMap::new(),
            background_off: BTreeSet::new(),
            withdrawn: BTreeMap::new(),
            denied_vehicle_signals: BTreeMap::new(),
            car_modes: BTreeMap::new(),
            launcher_icons: BTreeMap::new(),
            show_hidden_apps: false,
            ota_guard: OtaGuardConfig::default(),
            ssh_driving_override: false,
            stealth_pin_salt_hex: String::new(),
            stealth_pin_hash_hex: String::new(),
            stealth_pin_len: 0,
            telemetry: TelemetryConfig::default(),
            keep_awake_min_soc: 20,
            service_geofence_bypass: false,
        }
    }
}

impl Settings {
    pub fn values_for(&self, m: &Manifest) -> BTreeMap<String, Value> {
        let saved = self.app_settings.get(&m.app_id);
        m.settings
            .iter()
            .map(|s| {
                let v = saved.and_then(|v| v.get(s.key())).filter(|v| s.accepts(v)).cloned();
                (s.key().to_owned(), v.unwrap_or_else(|| s.default_value()))
            })
            .collect()
    }

    pub fn forget_app(&mut self, app_id: &str) {
        self.app_settings.remove(app_id);
        self.rules.remove(app_id);
        self.shortcuts.remove(app_id);
        self.background_off.remove(app_id);
        self.withdrawn.remove(app_id);
        self.denied_vehicle_signals.remove(app_id);
        self.launcher_icons.remove(app_id);
        self.appearance.launcher_titles.remove(app_id);
        if self.appearance.wallpaper_source == format!("package:{app_id}") || self.appearance.wallpaper_source == app_id {
            self.appearance.wallpaper_source = "theme".into();
        }
        for slot in [
            &mut self.appearance.car_wrap_source,
            &mut self.appearance.car_plate_source,
            &mut self.appearance.car_model_source,
            &mut self.appearance.font_source,
            &mut self.appearance.lock_chime_source,
        ] {
            slot.take_if(|s| s == app_id || s == &format!("package:{app_id}"));
        }
        if self.theme == app_id {
            self.theme = "theme.hyperos".into();
        }
        self.statusbar.hidden_items.remove(app_id);
        self.statusbar.hidden_items.remove(&format!("app:{app_id}"));
        self.home.take_if(|h| h == app_id);
    }
}

pub type Grants = BTreeMap<String, BTreeMap<Cap, Grant>>;

/// A choice that is no longer on offer counts as "not decided" for harmless permissions and "no" otherwise;
/// that decision is made by the policy, not here.
pub fn grant_of(g: &Grants, app_id: &str, cap: Cap) -> Grant {
    g.get(app_id).and_then(|c| c.get(&cap)).copied().unwrap_or_else(|| cap.default_grant())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub at: u64,
    pub app_id: String,
    pub app_name: String,
    pub cap: Option<Cap>,
    /// `allowed`, `denied`, `fuzzy`, `confirmed`, `cancelled`, `system`
    pub decision: String,
    pub detail: String,
    /// Identical entries in a row are counted, not repeated.
    #[serde(default = "one")]
    pub times: u32,
}

fn one() -> u32 {
    1
}

const AUDIT_ENTRIES: usize = 300;

/// Recent use of permissions. Written at most every few seconds: losing the last entries in a power
/// cut is better than wearing out the car's storage.
pub struct Audit {
    path: PathBuf,
    state: Mutex<(VecDeque<AuditEntry>, bool)>,
}

impl Audit {
    pub fn open(path: PathBuf) -> Self {
        let old = load_json(&path).value().unwrap_or_default();
        Self { path, state: Mutex::new((old, false)) }
    }

    pub fn add(&self, e: AuditEntry) {
        let mut g = self.state.lock().unwrap();
        g.1 = true;
        if let Some(last) = g.0.iter_mut().take(8).find(|x| {
            (&x.app_id, x.cap, &x.decision, &x.detail) == (&e.app_id, e.cap, &e.decision, &e.detail) && e.at.saturating_sub(x.at) < 600
        }) {
            last.at = e.at;
            last.times += 1;
            return;
        }
        g.0.push_front(e);
        if g.0.len() > AUDIT_ENTRIES {
            // Whoever has most of them loses one, so that nobody can push out what others did.
            let mut each = BTreeMap::<&str, usize>::new();
            g.0.iter().for_each(|x| *each.entry(&x.app_id).or_default() += 1);
            let most = each.into_iter().max_by_key(|(_, n)| *n).map(|(id, _)| id.to_owned());
            if let Some(oldest) = g.0.iter().rposition(|x| Some(&x.app_id) == most.as_ref()) {
                g.0.remove(oldest);
            }
        }
    }

    pub fn list(&self) -> Vec<AuditEntry> {
        self.state.lock().unwrap().0.iter().cloned().collect()
    }

    pub fn clear(&self) {
        *self.state.lock().unwrap() = (VecDeque::new(), true);
    }

    pub fn flush(&self) {
        let list = {
            let mut g = self.state.lock().unwrap();
            if !std::mem::take(&mut g.1) {
                return;
            }
            g.0.clone()
        };
        let _ = save_json(&self.path, &list);
    }
}

/// `state/index.json` of version 1, split up once. Old packages cannot run any more; decisions,
/// the passcode and changes still applied to the car are kept.
pub fn migrate_v1(root: &Path, official_key: Option<&str>) {
    let state = root.join("state");
    let old = state.join("index.json");
    if state.join("settings.json").exists() || !old.exists() {
        return;
    }
    let Loaded::Ok(v) = load_json::<Value>(&old) else {
        tracing::error!("old state is unreadable; starting fresh");
        // An unreadable passcode must not turn into "no passcode".
        let _ = std::fs::write(state.join("privacy.json"), "damaged");
        let _ = std::fs::write(state.join("privacy.json.bak"), "damaged");
        return;
    };
    let mut s = Settings {
        theme_follows_day_night: v["theme_follow_car_day_night"] == true,
        oem_extras: serde_json::from_value(v["oem_enhancements"].clone()).unwrap_or_default(),
        ..Settings::default()
    };
    if let Some(t) = v["active_theme_id"].as_str().filter(|t| t.starts_with("theme.")) {
        s.theme = t.into();
    }
    let lock: PrivacyLockConfig = serde_json::from_value(v["privacy_lock"].clone()).unwrap_or_default();
    let mut ledger = BTreeMap::new();
    let mut undo = |key: &str, value: &str| {
        if evuios_vehicle::ledger::is_writable(key, value) {
            let applied = String::new();
            ledger.insert(key.to_owned(), evuios_vehicle::LedgerEntry { owner: "v1".into(), original: Some(value.into()), settled: true, applied, restoring: true });
        }
    };
    for e in v["vehicle_overrides"].as_array().into_iter().flatten() {
        if let (Some(k), Some(o)) = (e["resource_key"].as_str(), e["original_value"].as_str()) {
            undo(k, o);
        }
    }
    for (k, o) in v["pending_rollbacks"].as_object().into_iter().flatten() {
        undo(k, o.as_str().unwrap_or_default());
    }
    let saved = save_json(&state.join("privacy.json"), &lock)
        .and_then(|()| save_json(&state.join("vehicle-ledger.json"), &ledger))
        .and_then(|()| save_json(&state.join("settings.json"), &s));
    if let Err(e) = saved {
        tracing::error!(%e, "migration not finished; it is tried again at the next start");
        let _ = std::fs::remove_file(state.join("settings.json"));
        return;
    }
    if let Some(key) = official_key {
        for e in std::fs::read_dir(root.join("data")).into_iter().flatten().flatten() {
            if let Some(id) = e.file_name().to_string_lossy().strip_suffix("@official") {
                let _ = std::fs::rename(e.path(), root.join("data").join(evuios_apps::data_dir_name(id, key)));
            }
        }
    }
    for id in v["installed_manifests"].as_object().into_iter().flat_map(|o| o.keys()) {
        crate::launcher::remove_old(id);
    }
    let _ = std::fs::remove_dir_all(root.join("rollbacks"));
    let _ = std::fs::rename(&old, state.join("index.v1.json"));
    tracing::info!("state migrated from version 1");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn version_1_state_is_taken_over_once_and_an_unreadable_passcode_stays_locked() {
        let root = std::env::temp_dir().join(format!("evuios-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::create_dir_all(root.join("data/evui.sentry-viewer@official")).unwrap();
        let v1 = json!({"privacy_lock": {"passcode_salt_hex": "aa", "passcode_hash_hex": "bb", "policy": "in_car_and_remote"},
            "active_theme_id": "theme.v12-daylight", "installed_manifests": {"evui.theater": {"x": 1}},
            "vehicle_overrides": [{"resource_key": "GUI_otaBlocked", "original_value": "false", "applied_value": "true"}]});
        std::fs::write(root.join("state/index.json"), v1.to_string()).unwrap();
        migrate_v1(&root, Some("0123456789abcdef0123"));
        let s: Saved<Settings> = Saved::open(root.join("state/settings.json"));
        assert_eq!(s.get().theme, "theme.v12-daylight");
        let p: Saved<PrivacyLockConfig> = Saved::open(root.join("state/privacy.json"));
        assert!(p.get().has_passcode());
        assert_eq!(evuios_vehicle::Ledger::open(root.join("state/vehicle-ledger.json")).restores(), [("GUI_otaBlocked".into(), "false".into())]);
        assert!(root.join("data/evui.sentry-viewer@0123456789abcdef").exists() && root.join("state/index.v1.json").exists());

        for f in ["settings.json", "privacy.json", "privacy.json.bak"] {
            let _ = std::fs::remove_file(root.join("state").join(f));
        }
        std::fs::write(root.join("state/index.json"), "{half").unwrap();
        migrate_v1(&root, None);
        assert!(Saved::<PrivacyLockConfig>::open(root.join("state/privacy.json")).damaged);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repeated_use_is_counted_instead_of_flooding_the_log() {
        let a = Audit::open(std::env::temp_dir().join(format!("evuios-audit-{}.json", std::process::id())));
        let e = |at, d: &str| AuditEntry { at, app_id: "a.x".into(), app_name: "x".into(), cap: Some(Cap::Location), decision: d.into(), detail: "".into(), times: 1 };
        for t in 0..50 {
            a.add(e(t, "allowed"));
        }
        a.add(e(60, "denied"));
        a.add(e(2000, "allowed"));
        let l = a.list();
        assert_eq!(l.iter().map(|x| x.times).collect::<Vec<_>>(), [1, 1, 50]);
        for n in 0..1000 {
            a.add(AuditEntry { app_id: "a.y".into(), detail: n.to_string(), ..e(3000, "allowed") });
        }
        let l = a.list();
        assert_eq!((l.len(), l.iter().filter(|x| x.app_id == "a.x").count(), l[0].detail.as_str()), (AUDIT_ENTRIES, 3, "999"));
    }
}
