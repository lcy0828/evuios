//! Unified Tesla-native top status bar hub, quick-control panel state, width-hysteresis anti-jitter,
//! event-driven Unix-socket publisher, and circuit-breaking supervisor for `--role statusbar`.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;

use crate::bus::To;
use crate::core::Core;
use crate::state::{StatusBarAnchor, StatusBarConfig, StatusBarStyle};
use crate::{api, car_system, media, modes, power};

/// Minimum time a dynamic HUD slot retains its peak width before shrinking, preventing jitter.
const WIDTH_HOLD: Duration = Duration::from_secs(3);
/// Circuit breaker: trip after this many unexpected exits within `CRASH_WINDOW`.
const MAX_CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// Maximum number of third-party items shown simultaneously on the top bar.
const MAX_APP_ITEMS: usize = 6;
/// Driving auto-close timeout for the quick-control panel (seconds).
pub const PANEL_AUTO_CLOSE_S: u64 = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppBarItem {
    pub app_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// `neutral`, `ok`, `warning`, or `danger`.
    #[serde(default = "default_tone")]
    pub tone: String,
    #[serde(default)]
    pub dot: bool,
    #[serde(default)]
    pub priority: i32,
}

fn default_tone() -> String {
    "neutral".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BarItemView {
    pub id: String,
    pub kind: String,
    pub icon: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub tone: String,
    pub dot: bool,
    pub tabular: bool,
    pub min_width_px: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelControl {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub on: bool,
    pub requires_park: bool,
    pub disabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    pub danger: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelApp {
    pub app_id: String,
    pub title: String,
    pub target: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PowerBarView {
    pub enabled: bool,
    pub visible: bool,
    pub height_px: u8,
    pub position: String,
    pub power_kw: f32,
    pub charging: bool,
    pub soc_percent: u8,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HudWidgetView {
    pub id: String,
    pub title: String,
    pub anchor: String,
    pub tone: String,
    pub lines: Vec<[String; 2]>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StatusBarHealth {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub restarts: u32,
    pub tripped: bool,
    pub has_display: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_exit: Option<String>,
}

struct WidthLock {
    width: u16,
    peak_at: Instant,
}

struct NetSample {
    at: Instant,
    rx_bytes: u64,
    kbps: u32,
}

struct CpuSample {
    at: Instant,
    total: u64,
    idle: u64,
    percent: u8,
}

#[derive(Default)]
struct Inner {
    items: BTreeMap<String, AppBarItem>,
    fullscreen: bool,
    panel_open: bool,
    width_locks: BTreeMap<String, WidthLock>,
    net_sample: Option<NetSample>,
    cpu_sample: Option<CpuSample>,
    cached_sys: Option<(Instant, car_system::RealSystemSnapshot)>,
    refreshing_sys: bool,
    health: StatusBarHealth,
    crash_times: VecDeque<Instant>,
    child_pid: Option<u32>,
    restart_req: bool,
    stealth_wrong_tries: u32,
    stealth_lockout_until: Option<Instant>,
}

const STEALTH_MAX_TRIES: u32 = 5;
const STEALTH_LOCKOUT: Duration = Duration::from_secs(30);

const SYS_CACHE_TTL: Duration = Duration::from_secs(8);

/// True when the car screen is considered on. When connected to the car bus and both `display_on`
/// and `gear` are `None` (`<invalid>` during sleep), treat the screen as OFF so we neither draw
/// over X11 nor wake system services during vehicle sleep.
fn effective_display_on(car: &evuios_vehicle::Snapshot) -> bool {
    car.display_on.unwrap_or(!car.connected || car.gear.is_some())
}

/// Shared status bar state living on [`Core`].
pub struct StatusBar {
    inner: Arc<Mutex<Inner>>,
    pub wake: Arc<Notify>,
    projection_events: tokio::sync::broadcast::Sender<&'static str>,
}

impl Default for StatusBar {
    fn default() -> Self {
        let (projection_events, _) = tokio::sync::broadcast::channel(16);
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            wake: Arc::new(Notify::new()),
            projection_events,
        }
    }
}

impl StatusBar {
    /// Publish or update one app's status-bar capsule. Returns whether it is currently shown.
    pub fn set_app_item(&self, item: AppBarItem, hidden_items: &std::collections::BTreeSet<String>) -> bool {
        let key = format!("app:{}", item.app_id);
        let visible = !hidden_items.contains(&item.app_id) && !hidden_items.contains(&key);
        {
            let mut g = self.inner.lock().unwrap();
            g.items.insert(item.app_id.clone(), item);
        }
        self.wake.notify_waiters();
        visible
    }

    pub fn clear_app_item(&self, app_id: &str) {
        let removed = self.inner.lock().unwrap().items.remove(app_id).is_some();
        if removed {
            self.wake.notify_waiters();
        }
    }

    pub fn set_fullscreen(&self, full: bool) {
        let changed = {
            let mut g = self.inner.lock().unwrap();
            let diff = g.fullscreen != full;
            g.fullscreen = full;
            diff
        };
        if changed {
            self.wake.notify_waiters();
        }
    }

    pub fn is_panel_open(&self) -> bool {
        self.inner.lock().unwrap().panel_open
    }

    pub fn set_panel_open(&self, open: bool) {
        let changed = {
            let mut g = self.inner.lock().unwrap();
            let diff = g.panel_open != open;
            g.panel_open = open;
            diff
        };
        if changed {
            self.wake.notify_waiters();
        }
    }

    pub fn subscribe_projection_events(&self) -> tokio::sync::broadcast::Receiver<&'static str> {
        self.projection_events.subscribe()
    }

    pub fn emit_projection_event(&self, event: &'static str) {
        let _ = self.projection_events.send(event);
    }

    pub fn request_restart(&self) {
        {
            let mut g = self.inner.lock().unwrap();
            g.crash_times.clear();
            g.health.tripped = false;
            g.health.reason = None;
            g.restart_req = true;
            if let Some(pid) = g.child_pid {
                // SAFETY: sending SIGTERM to our own supervised child process.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
        }
        self.wake.notify_waiters();
    }

    pub fn stop_child(&self) {
        let mut g = self.inner.lock().unwrap();
        g.panel_open = false;
        if let Some(pid) = g.child_pid.take() {
            // SAFETY: terminating our own supervised child process during daemon shutdown.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
    }

    pub fn notify(&self) {
        self.wake.notify_waiters();
    }

    pub fn health(&self) -> StatusBarHealth {
        self.inner.lock().unwrap().health.clone()
    }

    /// Non-blocking cached system snapshot so `statusbar::snapshot` never forks subprocesses on Tokio worker threads.
    fn cached_system_snapshot(&self, core: &Core, query_oem_hotspot: bool, now: Instant) -> Option<car_system::RealSystemSnapshot> {
        let (cached, should_spawn) = {
            let mut g = self.inner.lock().unwrap();
            let cached = g.cached_sys.as_ref().map(|(_, s)| s.clone());
            let stale = g
                .cached_sys
                .as_ref()
                .is_none_or(|(at, _)| now.saturating_duration_since(*at) >= SYS_CACHE_TTL);
            let spawn = stale && !g.refreshing_sys;
            if spawn {
                g.refreshing_sys = true;
            }
            (cached, spawn)
        };
        if should_spawn {
            let store_root = core.cfg.store_root.clone();
            let sys_root = core.cfg.system_root.clone();
            let inner = self.inner.clone();
            let wake = self.wake.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    struct ResetGuard(Arc<Mutex<Inner>>);
                    impl Drop for ResetGuard {
                        fn drop(&mut self) {
                            if let Ok(mut g) = self.0.lock() {
                                g.refreshing_sys = false;
                            }
                        }
                    }
                    let _guard = ResetGuard(inner.clone());
                    let snap = car_system::collect_system_snapshot_with_options(&store_root, &sys_root, query_oem_hotspot);
                    if let Ok(mut g) = inner.lock() {
                        g.cached_sys = Some((Instant::now(), snap));
                        g.refreshing_sys = false;
                    }
                    wake.notify_waiters();
                });
            } else {
                let snap = car_system::collect_system_snapshot_with_options(&store_root, &sys_root, query_oem_hotspot);
                let mut g = self.inner.lock().unwrap();
                g.cached_sys = Some((Instant::now(), snap.clone()));
                g.refreshing_sys = false;
                return Some(snap);
            }
        }
        cached
    }

    /// Stabilizes width for dynamic numeric slots so digits never jitter horizontally.
    fn stabilize_width(&self, slot: &str, raw_px: u16, now: Instant) -> u16 {
        let mut g = self.inner.lock().unwrap();
        let entry = g.width_locks.entry(slot.to_owned()).or_insert(WidthLock { width: raw_px, peak_at: now });
        if raw_px >= entry.width || now.saturating_duration_since(entry.peak_at) >= WIDTH_HOLD {
            entry.width = raw_px;
            entry.peak_at = now;
        }
        entry.width
    }

    /// Reads total non-loopback RX bytes only when system HUD is enabled and the display is on.
    fn sample_rx_kbps(&self, sys_root: &Path, now: Instant) -> Option<u32> {
        let raw = std::fs::read_to_string(sys_root.join("proc/net/dev")).ok()?;
        let mut total = 0u64;
        for line in raw.lines().skip(2) {
            let Some((iface, rest)) = line.split_once(':') else { continue };
            let iface = iface.trim();
            if iface == "lo" || iface.is_empty() {
                continue;
            }
            if let Some(rx) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                total = total.saturating_add(rx);
            }
        }
        let mut g = self.inner.lock().unwrap();
        let kbps = match &g.net_sample {
            Some(prev) => {
                let dt = now.saturating_duration_since(prev.at).as_secs_f64();
                if dt >= 0.4 {
                    let delta = total.saturating_sub(prev.rx_bytes) as f64;
                    ((delta / dt) / 1024.0).round() as u32
                } else {
                    prev.kbps
                }
            }
            None => 0,
        };
        if g
            .net_sample
            .as_ref()
            .is_none_or(|p| now.saturating_duration_since(p.at) >= Duration::from_millis(400))
        {
            g.net_sample = Some(NetSample { at: now, rx_bytes: total, kbps });
        }
        Some(kbps)
    }

    /// Reads CPU busy percentage from `/proc/stat` deltas only when system HUD is on and display is awake.
    fn sample_cpu_percent(&self, sys_root: &Path, now: Instant) -> Option<u8> {
        let (total, idle) = car_system::read_cpu_stat(sys_root)?;
        let mut g = self.inner.lock().unwrap();
        let percent = match &g.cpu_sample {
            Some(prev) => {
                let dt = now.saturating_duration_since(prev.at).as_secs_f64();
                let d_total = total.saturating_sub(prev.total);
                let d_idle = idle.saturating_sub(prev.idle);
                if dt >= 0.4 && d_total > 0 {
                    let busy = d_total.saturating_sub(d_idle) as f64;
                    ((busy / d_total as f64) * 100.0).round().clamp(0.0, 100.0) as u8
                } else {
                    prev.percent
                }
            }
            None => 0,
        };
        if g
            .cpu_sample
            .as_ref()
            .is_none_or(|p| now.saturating_duration_since(p.at) >= Duration::from_millis(400))
        {
            g.cpu_sample = Some(CpuSample { at: now, total, idle, percent });
        }
        Some(percent)
    }
}

/// Sanitize and validate an app-submitted status bar label/detail.
pub fn sanitize_text(s: &str, max_chars: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !matches!(*c, '“' | '”' | '【' | '】'))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub fn normalize_tone(tone: Option<&str>) -> String {
    match tone.unwrap_or("neutral") {
        "ok" => "ok".into(),
        "warning" => "warning".into(),
        "danger" => "danger".into(),
        _ => "neutral".into(),
    }
}

/// Estimate crisp pixel width of a bar item (used for hysteresis locking and layout).
pub fn estimate_item_width_px(label: &str, has_icon: bool, has_dot: bool, has_badge: bool) -> u16 {
    let mut px: u16 = 16;
    if has_icon {
        px += 20;
    }
    if has_dot {
        px += 10;
    }
    for c in label.chars() {
        px += if c.is_ascii() { 9 } else { 15 };
    }
    if has_badge {
        px += 20;
    }
    px.clamp(36, 220)
}

/// Compute effective bar anchor, automatically mirroring between LHD and RHD when `Auto`.
pub fn effective_anchor(pos: StatusBarAnchor, right_hand_drive: bool) -> &'static str {
    match pos {
        StatusBarAnchor::Auto => {
            if right_hand_drive { "left" } else { "right" }
        }
        StatusBarAnchor::Left => "left",
        StatusBarAnchor::Center => "center",
        StatusBarAnchor::Right => "right",
    }
}

/// Format live RX throughput cleanly with fixed-width units to minimize jitter.
pub fn format_rate_kbps(kbps: u32) -> String {
    if kbps >= 1024 {
        format!("{:.1}M/s", kbps as f64 / 1024.0)
    } else {
        format!("{kbps}K/s")
    }
}

/// Build the complete live state of the Tesla-native top status bar and quick-control panel.
pub fn snapshot(core: &Core) -> Value {
    let cfg = core.settings.read(|s| s.statusbar.clone());
    let now = Instant::now();
    let car = core.vehicle.snapshot();
    let gear = car.live_gear(now);
    let parked = car.is_stationary_safe(now);
    let driving = car.is_driving();
    let light = car.day_mode.unwrap_or(false);
    let display_on = effective_display_on(&car);
    let rhd = car.extended.get("right_hand_drive").and_then(Value::as_bool).unwrap_or(false);
    let blind_spot = car.extended.get("blind_spot_showing").and_then(Value::as_bool).unwrap_or(false);
    let backup_cam = car.extended.get("backup_camera_showing").and_then(Value::as_bool).unwrap_or(false);
    let fullscreen = core.statusbar.inner.lock().unwrap().fullscreen;
    let in_car_locked = !core.privacy.lock().unwrap().screen_is_open(&core.privacy_cfg.get(), core.now());

    let watching: Vec<String> = media::watching(core).into_iter().map(str::to_owned).collect();
    let mode_summary = core.modes.active_summary(core);
    let car_popup = car.ui_popup == Some(true);
    let car_alert = car.driver_alert == Some(true);

    // Safety-first visibility gate (order matters: safety & hardware sleep before preferences).
    let hidden_reason: Option<&'static str> = if !cfg.enabled {
        Some("disabled")
    } else if !display_on {
        Some("display_off")
    } else if gear == Some(evuios_vehicle::Gear::Reverse) {
        Some("reverse_gear")
    } else if blind_spot || backup_cam {
        Some("camera_overlay")
    } else if cfg.stealth_clean_mode && watching.is_empty() && !mode_summary.factory_active {
        Some("stealth_clean")
    } else if cfg.hide_when_locked && in_car_locked {
        Some("privacy_locked")
    } else if cfg.hide_in_fullscreen && fullscreen {
        Some("fullscreen")
    } else if cfg.hidden {
        Some("privacy_hidden")
    } else {
        None
    };
    let keep_awake = core.awake.get();
    let ledger_count = core.vehicle.ledger_entries().len();
    let hotspot_installed = core.apps.get("evui.hotspot").is_some();
    let evui_hotspot = car_system::read_evui_hotspot_state(&core.cfg.run_root, hotspot_installed);
    let oem_hotspot_supported = !hotspot_installed && car_system::oem_hotspot_supported(&core.cfg.system_root);
    let need_sys_snap = display_on && (cfg.show_hud_sys || !cfg.hidden_items.contains("system.tailscale") || oem_hotspot_supported);
    let sys_snap = if need_sys_snap {
        core.statusbar.cached_system_snapshot(core, oem_hotspot_supported, now)
    } else {
        None
    };
    let tailscale_ip = sys_snap.as_ref().and_then(|s| s.tailscale_ip.clone());
    let oem_hotspot_on = if oem_hotspot_supported {
        sys_snap.as_ref().is_some_and(|s| s.oem_hotspot_enabled)
    } else {
        false
    };

    let mut bar_items: Vec<BarItemView> = Vec::new();
    let mut all_items: Vec<Value> = Vec::new();

    // 1. Privacy watching indicator (NEVER hideable by hidden_items — owner privacy guarantee).
    if !watching.is_empty() {
        let detail = format!("远程正在查看：{}", watching.join("、"));
        let label = "远程查看".to_owned();
        let w = core.statusbar.stabilize_width("privacy.watching", estimate_item_width_px(&label, true, true, false), now);
        bar_items.push(BarItemView {
            id: "privacy.watching".into(),
            kind: "privacy".into(),
            icon: "eye".into(),
            label,
            detail: Some(detail),
            tone: "danger".into(),
            dot: true,
            tabular: false,
            min_width_px: w,
            badge: None,
            app_id: None,
        });
    }

    // 1b. Active engineering / factory / showroom mode indicator.
    // Factory Mode is NEVER hideable so the owner always has an X11 escape hatch above Factory UI.
    all_items.push(json!({
        "id": "system.modes",
        "title": "工程/场景模式指示",
        "hidden": cfg.hidden_items.contains("system.modes"),
    }));
    if let Some(label) = &mode_summary.primary_label
        && (mode_summary.factory_active || !cfg.hidden_items.contains("system.modes"))
    {
        let w = core.statusbar.stabilize_width("system.modes", estimate_item_width_px(label, true, true, false), now);
        bar_items.push(BarItemView {
            id: "system.modes".into(),
            kind: if mode_summary.factory_active { "privacy" } else { "system" }.into(),
            icon: "wrench".into(),
            label: label.clone(),
            detail: Some(format!("当前已开启：{}（点击快捷面板可一键退出）", mode_summary.active_titles.join("、"))),
            tone: mode_summary.primary_tone.into(),
            dot: true,
            tabular: false,
            min_width_px: w,
            badge: None,
            app_id: None,
        });
    }

    // 2. EvuiOS primary OEM-style quick entry emblem.
    let badge = (ledger_count > 0).then(|| ledger_count.to_string());
    let quick_tone = if core.safe_mode.lock().unwrap().is_some() {
        "warning"
    } else if keep_awake.is_some() {
        "ok"
    } else {
        "neutral"
    };
    bar_items.push(BarItemView {
        id: "evuios.quick".into(),
        kind: "quick".into(),
        icon: "evuios".into(),
        label: String::new(),
        detail: Some(if ledger_count > 0 {
            format!("快捷控制 · 已改 {ledger_count} 项原始变量")
        } else {
            "EvuiOS 快捷控制".into()
        }),
        tone: quick_tone.into(),
        dot: keep_awake.is_some(),
        tabular: false,
        min_width_px: estimate_item_width_px("", true, keep_awake.is_some(), badge.is_some()),
        badge,
        app_id: None,
    });

    // 3. Silent built-in indicators (only shown when active & not hidden).
    all_items.push(json!({
        "id": "system.keep_awake",
        "title": "锁车保持唤醒指示",
        "hidden": cfg.hidden_items.contains("system.keep_awake"),
    }));
    if let Some(k) = &keep_awake
        && !cfg.hidden_items.contains("system.keep_awake")
    {
        let continuous = crate::power::is_continuous(k);
        let label = if continuous { "持续唤醒".to_owned() } else { "唤醒".to_owned() };
        let detail = if continuous {
            format!("持续保活中（电量低于 {}% 自动停）", crate::power::min_soc(core))
        } else {
            format!("{} 保持唤醒中", core.app_name(&k.app_id))
        };
        let w = core.statusbar.stabilize_width("system.keep_awake", estimate_item_width_px(&label, true, true, false), now);
        bar_items.push(BarItemView {
            id: "system.keep_awake".into(),
            kind: "system".into(),
            icon: "awake".into(),
            label,
            detail: Some(detail),
            tone: "ok".into(),
            dot: true,
            tabular: false,
            min_width_px: w,
            badge: None,
            app_id: Some(k.app_id.clone()),
        });
    }

    let connect_running = core.native.is_running("evui.connect");
    let connect_proj = if connect_running {
        read_connect_projection_state(&core.cfg.run_root)
    } else {
        ConnectProjectionState::default()
    };

    all_items.push(json!({
        "id": "system.driving_hud",
        "title": "全屏投屏行驶胶囊（车速 / AP·FSD / 电量）",
        "hidden": cfg.hidden_items.contains("system.driving_hud"),
    }));
    if connect_proj.full_width
        && !cfg.hidden_items.contains("system.driving_hud")
        && let Some((hud_label, hud_detail, hud_tone)) = format_fullscreen_driving_hud(&car, gear)
    {
        let w = core.statusbar.stabilize_width(
            "system.driving_hud",
            estimate_item_width_px(&hud_label, false, false, false).saturating_add(16),
            now,
        );
        bar_items.push(BarItemView {
            id: "system.driving_hud".into(),
            kind: "driving".into(),
            icon: "driving".into(),
            label: hud_label,
            detail: Some(hud_detail),
            tone: hud_tone.into(),
            dot: false,
            tabular: true,
            min_width_px: w,
            badge: None,
            app_id: Some("evui.connect".into()),
        });
    }

    all_items.push(json!({
        "id": "system.carplay_nav",
        "title": "CarPlay 实时导航胶囊",
        "hidden": cfg.hidden_items.contains("system.carplay_nav"),
    }));
    if connect_running
        && !cfg.hidden_items.contains("system.carplay_nav")
        && let Some((nav_label, nav_detail)) = connect_proj.nav
    {
        let w = core.statusbar.stabilize_width("system.carplay_nav", estimate_item_width_px(&nav_label, true, true, false), now);
        bar_items.push(BarItemView {
            id: "system.carplay_nav".into(),
            kind: "system".into(),
            icon: "nav".into(),
            label: nav_label,
            detail: Some(nav_detail),
            tone: "ok".into(),
            dot: true,
            tabular: true,
            min_width_px: w,
            badge: None,
            app_id: Some("evui.connect".into()),
        });
    }

    all_items.push(json!({
        "id": "system.hotspot",
        "title": "车机热点开启图标",
        "hidden": cfg.hidden_items.contains("system.hotspot"),
    }));
    let hotspot_active = (evui_hotspot.available && evui_hotspot.state == "ready") || oem_hotspot_on;
    if hotspot_active && !cfg.hidden_items.contains("system.hotspot") {
        let badge = (evui_hotspot.available && evui_hotspot.client_count > 0)
            .then(|| evui_hotspot.client_count.to_string());
        let share_cell = evui_hotspot.available && evui_hotspot.share_cellular_active;
        let detail = if evui_hotspot.available {
            format!(
                "车机热点 {}{}",
                evui_hotspot.ssid,
                if share_cell { " · 共享车机流量" } else { " · 局域网直连" }
            )
        } else {
            "原车 Wi-Fi 热点已开启".into()
        };
        let w = core.statusbar.stabilize_width(
            "system.hotspot",
            estimate_item_width_px("", true, share_cell, badge.is_some()),
            now,
        );
        bar_items.push(BarItemView {
            id: "system.hotspot".into(),
            kind: "system".into(),
            icon: "wifi".into(),
            label: String::new(),
            detail: Some(detail),
            tone: if share_cell { "ok" } else { "neutral" }.into(),
            dot: share_cell,
            tabular: false,
            min_width_px: w,
            badge,
            app_id: evui_hotspot.available.then(|| "evui.hotspot".into()),
        });
    }

    all_items.push(json!({
        "id": "system.sentry",
        "title": "哨兵守卫开启图标",
        "hidden": cfg.hidden_items.contains("system.sentry"),
    }));
    if car.sentry == Some(true) && !cfg.hidden_items.contains("system.sentry") {
        let w = core.statusbar.stabilize_width("system.sentry", estimate_item_width_px("", true, false, false), now);
        bar_items.push(BarItemView {
            id: "system.sentry".into(),
            kind: "system".into(),
            icon: "sentry".into(),
            label: String::new(),
            detail: Some("哨兵模式已开启 · 点击打开 6 路哨兵记录仪".into()),
            tone: "neutral".into(),
            dot: false,
            tabular: false,
            min_width_px: w,
            badge: None,
            app_id: core.apps.get("evui.sentry-viewer").map(|_| "evui.sentry-viewer".into()),
        });
    }

    all_items.push(json!({
        "id": "system.tailscale",
        "title": "远程组网在线点",
        "hidden": cfg.hidden_items.contains("system.tailscale"),
    }));
    if let Some(ip) = &tailscale_ip
        && !cfg.hidden_items.contains("system.tailscale")
    {
        bar_items.push(BarItemView {
            id: "system.tailscale".into(),
            kind: "system".into(),
            icon: "link".into(),
            label: String::new(),
            detail: Some(format!("Tailscale {ip}")),
            tone: "ok".into(),
            dot: true,
            tabular: false,
            min_width_px: 38,
            badge: None,
            app_id: None,
        });
    }

    // 4. App-published capsules (`statusbar.set`), sorted by priority desc.
    let mut app_items: Vec<AppBarItem> = core.statusbar.inner.lock().unwrap().items.values().cloned().collect();
    app_items.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.app_id.cmp(&b.app_id)));
    for item in app_items.into_iter().take(MAX_APP_ITEMS) {
        if core.apps.get(&item.app_id).is_none() {
            continue;
        }
        let id = format!("app:{}", item.app_id);
        let hidden = cfg.hidden_items.contains(&item.app_id) || cfg.hidden_items.contains(&id);
        all_items.push(json!({
            "id": id,
            "title": format!("{}（{}）", core.app_name(&item.app_id), item.label),
            "hidden": hidden,
        }));
        if !hidden {
            let w = core.statusbar.stabilize_width(&id, estimate_item_width_px(&item.label, false, item.dot, false), now);
            bar_items.push(BarItemView {
                id,
                kind: "app".into(),
                icon: "app".into(),
                label: item.label,
                detail: item.detail,
                tone: item.tone,
                dot: item.dot,
                tabular: false,
                min_width_px: w,
                badge: None,
                app_id: Some(item.app_id),
            });
        }
    }

    // 5. Optional opt-in tabular HUDs (default OFF, zero sampling when display off).
    if cfg.show_hud_lv
        && let Some(v) = car.extended.get("lv_battery_v").and_then(Value::as_f64)
    {
        let label = format!("{v:.1}V");
        let tone = if v < 12.2 { "warning" } else { "neutral" };
        let w = core.statusbar.stabilize_width("hud.lv", estimate_item_width_px(&label, false, false, false), now);
        bar_items.push(BarItemView {
            id: "hud.lv".into(),
            kind: "hud".into(),
            icon: "battery".into(),
            label,
            detail: Some(format!("低压电瓶 {v:.1} V")),
            tone: tone.into(),
            dot: false,
            tabular: true,
            min_width_px: w,
            badge: None,
            app_id: None,
        });
    }

    if cfg.show_hud_sys && display_on {
        let mut parts = Vec::new();
        let mut tone = "neutral";
        if let Some(cpu) = core.statusbar.sample_cpu_percent(&core.cfg.system_root, now) {
            if cpu >= 80 {
                tone = "danger";
            } else if cpu >= 50 {
                tone = "warning";
            }
            parts.push(format!("CPU {cpu}%"));
        }
        if let Some(temp) = sys_snap.as_ref().and_then(|s| s.cpu_temp_c) {
            if temp >= 82.0 && tone != "danger" {
                tone = "warning";
            }
            parts.push(format!("{temp:.0}°C"));
        }
        if let Some(s) = &sys_snap
            && s.mem_total_gb > 0.1
        {
            let mem_pct = ((s.mem_used_gb / s.mem_total_gb) * 100.0).round().clamp(0.0, 100.0) as u8;
            parts.push(format!("RAM {mem_pct}%"));
        }
        if let Some(kbps) = core.statusbar.sample_rx_kbps(&core.cfg.system_root, now) {
            parts.push(format_rate_kbps(kbps));
        }
        if !parts.is_empty() {
            let label = parts.join(" · ");
            let w = core.statusbar.stabilize_width("hud.sys", estimate_item_width_px(&label, false, false, false), now);
            bar_items.push(BarItemView {
                id: "hud.sys".into(),
                kind: "hud".into(),
                icon: "cpu".into(),
                label,
                detail: Some("处理器负载、温度、内存与实时下行".into()),
                tone: tone.into(),
                dot: false,
                tabular: true,
                min_width_px: w,
                badge: None,
                app_id: None,
            });
        }
    }

    // Apply owner-customized capsule ordering while keeping mandatory privacy indicators pinned first.
    if !cfg.item_order.is_empty() && bar_items.len() > 1 {
        let rank_of = |id: &str| -> (u8, usize) {
            if id == "privacy.watching" {
                return (0, 0);
            }
            match cfg.item_order.iter().position(|x| x == id) {
                Some(idx) => (1, idx),
                None => (2, usize::MAX),
            }
        };
        let orig_pos: BTreeMap<String, usize> = bar_items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id.clone(), i))
            .collect();
        bar_items.sort_by_key(|it| (rank_of(&it.id), orig_pos.get(&it.id).copied().unwrap_or(0)));
    }

    // Symbiotic Power & Regen Bar and Floating HUD Widgets (auto-yield on OEM popups, alerts, reverse, or EvuiOS fullscreen/desk).
    let charging_state = car.extended.get("charging_state").and_then(Value::as_str).unwrap_or("");
    let is_charging = charging_state.eq_ignore_ascii_case("charging") || charging_state.eq_ignore_ascii_case("starting");
    let drive_kw = car.extended.get("drive_power_kw").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let charge_kw = car.extended.get("charge_power_kw").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let effective_kw = if is_charging && drive_kw.abs() < 0.2 { -charge_kw.abs() } else { drive_kw };
    let overlays_allowed = hidden_reason.is_none() && !cfg.stealth_clean_mode && !car_alert;
    let power_bar_popup_yield = cfg.power_bar.position != "top_edge" && car_popup;
    let power_bar = PowerBarView {
        enabled: cfg.power_bar.enabled,
        visible: cfg.power_bar.enabled && overlays_allowed && !power_bar_popup_yield,
        height_px: cfg.power_bar.height_px.clamp(2, 6),
        position: cfg.power_bar.position.clone(),
        power_kw: effective_kw,
        charging: is_charging && cfg.power_bar.show_charge_pulse,
        soc_percent: car.soc_percent.unwrap_or(0),
    };

    let desk_covering = core.sessions.has_visible_in_car_desk() || core.windows.active().is_some();
    let widgets_visible = overlays_allowed && !car_popup && !fullscreen && !desk_covering;
    let widgets = build_hud_widgets(core, &cfg, &car, is_charging, drive_kw, charge_kw);

    // 6. Quick-control panel controls & shortcuts.
    let mut controls = Vec::new();
    if !watching.is_empty() {
        controls.push(PanelControl {
            id: "disconnect_remote".into(),
            title: "断开远程查看".into(),
            subtitle: format!("当前正在查看：{}", watching.join("、")),
            on: true,
            requires_park: false,
            disabled: false,
            disabled_reason: None,
            danger: true,
        });
    }
    if mode_summary.any_active {
        controls.push(PanelControl {
            id: "exit_modes".into(),
            title: if mode_summary.factory_active { "立即退出工厂模式" } else { "退出全部工程与场景模式" }.into(),
            subtitle: format!("当前已开启：{}", mode_summary.active_titles.join("、")),
            on: true,
            requires_park: false,
            disabled: false,
            disabled_reason: None,
            danger: true,
        });
    }
    if evui_hotspot.available {
        let unsupported = evui_hotspot.state == "failed";
        let on = evui_hotspot.enabled && !unsupported;
        let sub = if evui_hotspot.state == "ready" {
            format!(
                "{} · 已连 {} 台{}",
                evui_hotspot.ssid,
                evui_hotspot.client_count,
                if evui_hotspot.share_cellular_active { " · 共享流量" } else { "" }
            )
        } else if !evui_hotspot.message.is_empty() {
            evui_hotspot.message.clone()
        } else {
            "点击一键开启 5 GHz 车机热点".into()
        };
        controls.push(PanelControl {
            id: "toggle_hotspot".into(),
            title: "车机热点".into(),
            subtitle: sub,
            on,
            requires_park: false,
            disabled: unsupported,
            disabled_reason: unsupported.then(|| {
                if evui_hotspot.message.is_empty() {
                    "当前车机不支持热点".into()
                } else {
                    evui_hotspot.message.clone()
                }
            }),
            danger: false,
        });
    } else if oem_hotspot_supported {
        controls.push(PanelControl {
            id: "toggle_hotspot".into(),
            title: "原厂热点".into(),
            subtitle: if oem_hotspot_on { "已开启" } else { "点击通过原车接口开启" }.into(),
            on: oem_hotspot_on,
            requires_park: false,
            disabled: false,
            disabled_reason: None,
            danger: false,
        });
    }
    let awake_possible = core.unavailable("power.keep_awake").is_none();
    if keep_awake.is_some() || awake_possible {
        controls.push(PanelControl {
            id: "toggle_keep_awake".into(),
            title: "锁车保持唤醒".into(),
            subtitle: if keep_awake.is_some() { "运行中（点击结束）" } else { "开启 1 小时（低电量自动停）" }.into(),
            on: keep_awake.is_some(),
            requires_park: false,
            disabled: false,
            disabled_reason: None,
            danger: false,
        });
    }
    let ota_held = core.settings.read(|s| s.ota_guard.block_firmware) || core.vehicle.changed_by(api::OTA_KEY).is_some();
    let block_driving = !parked && car.connected;
    controls.push(PanelControl {
        id: "toggle_ota_hold".into(),
        title: "OTA 升级拦截".into(),
        subtitle: if ota_held { "已阻断固件拉取与云端强启" } else { "阻断 OTA 拉取与云端强启" }.into(),
        on: ota_held,
        requires_park: true,
        disabled: block_driving,
        disabled_reason: block_driving.then(|| "需挂入 P 挡".into()),
        danger: false,
    });
    controls.push(PanelControl {
        id: "toggle_hidden".into(),
        title: "隐私隐身顶栏".into(),
        subtitle: "隐藏全部状态条，后台服务不受影响".into(),
        on: cfg.hidden,
        requires_park: false,
        disabled: false,
        disabled_reason: None,
        danger: false,
    });

    // App-registered topbar quick sub-switches (up to 10 total switches in the dropdown).
    const MAX_PANEL_CONTROLS: usize = 10;
    let installed_apps = core.apps.snapshot().apps;
    for app in installed_apps.values() {
        let m = app.manifest();
        if core.is_app_hidden(&m.app_id) || m.quick_switches.is_empty() {
            continue;
        }
        let values = core.settings.read(|s| s.values_for(m));
        for sw in m.quick_switches.iter().take(3) {
            if controls.len() >= MAX_PANEL_CONTROLS {
                break;
            }
            let on = values.get(&sw.setting_key).and_then(Value::as_bool).unwrap_or(false);
            let block_driving = sw.park_only && !parked && car.connected;
            controls.push(PanelControl {
                id: format!("app_switch:{}:{}", m.app_id, sw.id),
                title: sw.title.clone(),
                subtitle: if sw.subtitle.is_empty() {
                    format!("来自 {}", m.name)
                } else {
                    sw.subtitle.clone()
                },
                on,
                requires_park: sw.park_only,
                disabled: block_driving,
                disabled_reason: block_driving.then(|| "需挂入 P 挡".into()),
                danger: false,
            });
        }
    }

    let mut apps = vec![PanelApp { app_id: "evuios".into(), title: "EvuiOS 首页".into(), target: "/".into() }];
    for (id, title) in [
        ("evui.connect", "EVUI 投屏"),
        ("evui.sentry-viewer", "哨兵记录仪"),
        ("evui.hotspot", "车机热点"),
        ("evui.remote", "远程"),
    ] {
        if core.apps.get(id).is_some() && !core.is_app_hidden(id) {
            apps.push(PanelApp { app_id: id.into(), title: title.into(), target: format!("/open/{id}") });
        }
    }
    apps.push(PanelApp { app_id: "evuios.settings".into(), title: "设置".into(), target: "/settings".into() });

    let (stealth_has_own_pin, stealth_pin_len) = core.settings.read(|s| {
        let has = !s.stealth_pin_salt_hex.is_empty() && !s.stealth_pin_hash_hex.is_empty();
        let len = if has { s.stealth_pin_len.clamp(4, 6) } else { 0 };
        (has, len)
    });
    let stealth_has_pin = stealth_has_own_pin || core.privacy_cfg.get().has_passcode();
    let stealth_controls_armed = cfg.stealth_clean_mode
        && display_on
        && !driving
        && gear != Some(evuios_vehicle::Gear::Reverse)
        && parked
        && (car_popup || !car.connected || car.ui_popup.is_none());

    json!({
        "visible": hidden_reason.is_none(),
        "hidden_reason": hidden_reason,
        "light": light,
        "right_hand_drive": rhd,
        "style": cfg.style,
        "compact": cfg.compact,
        "stealth_clean_mode": cfg.stealth_clean_mode,
        "stealth_controls_armed": stealth_controls_armed,
        "stealth_has_pin": stealth_has_pin,
        "stealth_pin_len": stealth_pin_len,
        "anchor": effective_anchor(cfg.position, rhd),
        "offset_x": cfg.offset_x,
        "auto_avoid": cfg.auto_avoid,
        "long_press_action": cfg.long_press_action,
        "bar_items": bar_items,
        "power_bar": power_bar,
        "widgets_visible": widgets_visible,
        "widgets": widgets,
        "panel": {
            "parked": parked,
            "driving": driving,
            "auto_close_s": PANEL_AUTO_CLOSE_S,
            "ledger_count": ledger_count,
            "watching": watching,
            "controls": controls,
            "apps": apps,
        },
        "all_items": all_items,
        "config": cfg,
        "health": core.statusbar.health(),
    })
}

fn build_hud_widgets(
    core: &Core,
    cfg: &StatusBarConfig,
    car: &evuios_vehicle::Snapshot,
    is_charging: bool,
    drive_kw: f32,
    charge_kw: f32,
) -> Vec<HudWidgetView> {
    let num = |k: &str| car.extended.get(k).and_then(Value::as_f64);
    let mut out = Vec::new();
    for w in &cfg.widgets {
        if !w.enabled {
            continue;
        }
        let anchor = match w.anchor.as_str() {
            "top_right" | "bottom_left" | "bottom_right" => w.anchor.clone(),
            _ => "bottom_right".into(),
        };
        match w.id.as_str() {
            "tires" => {
                let (fl, fr, rl, rr) = (num("tire_fl_bar"), num("tire_fr_bar"), num("tire_rl_bar"), num("tire_rr_bar"));
                let fmt_t = |v: Option<f64>| v.map_or_else(|| "--".into(), |x| format!("{x:.2}"));
                let warn = [fl, fr, rl, rr].into_iter().flatten().any(|p| !(2.45..=3.45).contains(&p));
                out.push(HudWidgetView {
                    id: "tires".into(),
                    title: "四轮胎压 (bar)".into(),
                    anchor,
                    tone: if warn { "warning" } else { "ok" }.into(),
                    lines: vec![
                        ["左前 / 右前".into(), format!("{}  ·  {}", fmt_t(fl), fmt_t(fr))],
                        ["左后 / 右后".into(), format!("{}  ·  {}", fmt_t(rl), fmt_t(rr))],
                    ],
                });
            }
            "power_battery" => {
                let kw_str = if is_charging && drive_kw.abs() < 0.2 {
                    format!("充电 +{charge_kw:.1} kW")
                } else if drive_kw >= 0.0 {
                    format!("+{drive_kw:.1} kW")
                } else {
                    format!("{drive_kw:.1} kW")
                };
                let btemp = num("battery_temp_c").map_or_else(|| "--°C".into(), |t| format!("{t:.1}°C"));
                let lv = num("lv_battery_v").map_or_else(|| "--V".into(), |v| format!("{v:.1}V"));
                let rng = num("rated_range_km")
                    .or_else(|| num("est_range_km"))
                    .map_or_else(|| "-- km".into(), |r| format!("{r:.0} km"));
                let tone = if drive_kw < -1.0 || is_charging {
                    "ok"
                } else if num("lv_battery_v").is_some_and(|v| v < 12.2) {
                    "warning"
                } else {
                    "neutral"
                };
                out.push(HudWidgetView {
                    id: "power_battery".into(),
                    title: "动力与电池".into(),
                    anchor,
                    tone: tone.into(),
                    lines: vec![
                        ["功率 / 电池温".into(), format!("{kw_str} · {btemp}")],
                        ["低压 / 续航".into(), format!("{lv} · {rng}")],
                    ],
                });
            }
            "climate_nav" => {
                let tin = num("inside_temp_c").map_or_else(|| "--°C".into(), |t| format!("{t:.1}°C"));
                let tout = num("outside_temp_c").map_or_else(|| "--°C".into(), |t| format!("{t:.1}°C"));
                let nav_line = if let Some((lbl, _)) = read_carplay_nav_capsule(&core.cfg.run_root) {
                    lbl
                } else if car.extended.get("nav_active").and_then(Value::as_bool) == Some(true) {
                    let eta = num("nav_eta_minutes").unwrap_or(0.0);
                    let dist = num("nav_distance_km").unwrap_or(0.0);
                    format!("{dist:.1} km · 约 {eta:.0} 分")
                } else {
                    let spd = car.speed_kph.unwrap_or(0);
                    let soc = car.soc_percent.map_or_else(|| "--%".into(), |s| format!("{s}%"));
                    format!("SOC {soc} · {spd} km/h")
                };
                out.push(HudWidgetView {
                    id: "climate_nav".into(),
                    title: "舱内与行程".into(),
                    anchor,
                    tone: "neutral".into(),
                    lines: vec![
                        ["车内 / 车外".into(), format!("{tin} · 外 {tout}")],
                        ["行程简报".into(), nav_line],
                    ],
                });
            }
            _ => {}
        }
    }
    out
}

fn carplay_maneuver_prefix(code: u64) -> &'static str {
    match code {
        1 | 20 | 47 => "左转",
        2 | 21 | 48 => "右转",
        4 | 18 | 19 | 26 => "掉头",
        6 | 7 => "环岛",
        13 | 22 | 49 | 52 => "左上",
        14 | 23 | 50 | 53 => "右上",
        10 | 12 | 24 | 25 | 27 => "到达",
        _ => "直行",
    }
}

#[derive(Default)]
struct ConnectProjectionState {
    full_width: bool,
    nav: Option<(String, String)>,
}

/// Read active `evui.connect` fullscreen layout & CarPlay Turn-by-Turn guidance from runtime `status.json`.
fn read_connect_projection_state(run_root: &std::path::Path) -> ConnectProjectionState {
    let Ok(raw) = std::fs::read_to_string(run_root.join("native/evui.connect/run/status.json"))
        .or_else(|_| std::fs::read_to_string(run_root.join("native/evui.connect/status.json")))
    else {
        return ConnectProjectionState::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return ConnectProjectionState::default();
    };
    if v["state"].as_str() != Some("projecting") {
        return ConnectProjectionState::default();
    }
    let full_width = v["active_layout"].as_str() == Some("full_width");
    let nav = parse_carplay_nav_capsule(&v);
    ConnectProjectionState { full_width, nav }
}

fn format_fullscreen_driving_hud(
    car: &evuios_vehicle::Snapshot,
    gear: Option<evuios_vehicle::Gear>,
) -> Option<(String, String, &'static str)> {
    let gear_ch = match gear {
        Some(evuios_vehicle::Gear::Park) => "P",
        Some(evuios_vehicle::Gear::Reverse) => "R",
        Some(evuios_vehicle::Gear::Neutral) => "N",
        Some(evuios_vehicle::Gear::Drive) => "D",
        None => "-",
    };
    let c = &car.cabin;
    let mph = c.speed_unit_mph;
    let speed_val = car.speed_kph.map(|kph| {
        if mph {
            (f32::from(kph) / 1.609_344).round() as u16
        } else {
            kph
        }
    });
    let speed_str = match speed_val {
        Some(v) => format!("{v} {}", if mph { "mph" } else { "km/h" }),
        None if gear == Some(evuios_vehicle::Gear::Park) => format!("0 {}", if mph { "mph" } else { "km/h" }),
        None => "--".to_owned(),
    };

    let ap_mode = if !c.autopilot_mode.is_empty() && c.autopilot_mode != "off" {
        c.autopilot_mode.as_str()
    } else if c.autopilot_active {
        "autosteer"
    } else {
        car.extended
            .get("autopilot_state")
            .and_then(Value::as_str)
            .unwrap_or("off")
    };
    let (cruise_kph, limit_kph, left_turn, right_turn) =
        (c.cruise_set_kph, c.speed_limit_kph, c.left_turn_signal, c.right_turn_signal);
    let to_unit = |kph: u16| -> u16 {
        if mph {
            (f32::from(kph) / 1.609_344).round() as u16
        } else {
            kph
        }
    };

    let mut parts = vec![gear_ch.to_owned(), speed_str];
    let assist_part = match ap_mode {
        "fsd" => Some(match cruise_kph {
            Some(c) => format!("FSD {}", to_unit(c)),
            None => "FSD".to_owned(),
        }),
        "autosteer" => Some(match cruise_kph {
            Some(c) => format!("AP {}", to_unit(c)),
            None => "AP".to_owned(),
        }),
        "tacc" => Some(match cruise_kph {
            Some(c) => format!("ACC {}", to_unit(c)),
            None => "ACC".to_owned(),
        }),
        _ => None,
    };
    if let Some(a) = &assist_part {
        parts.push(a.clone());
    }
    let overspeed = match (speed_val, limit_kph.map(to_unit)) {
        (Some(s), Some(lim)) => {
            parts.push(format!("限{lim}"));
            s > lim.saturating_add(3)
        }
        (None, Some(lim)) => {
            parts.push(format!("限{lim}"));
            false
        }
        _ => false,
    };
    if let Some(soc) = car.soc_percent {
        parts.push(format!("{soc}%"));
    }

    let mut label = String::new();
    if left_turn {
        label.push_str("◀ ");
    }
    label.push_str(&parts.join(" · "));
    if right_turn {
        label.push_str(" ▶");
    }
    label.push_str(" · 设置");

    let tone = if overspeed || car.soc_percent.is_some_and(|s| s < 15) {
        "warning"
    } else if ap_mode == "fsd" {
        "fsd"
    } else if matches!(ap_mode, "autosteer" | "tacc") {
        "ap"
    } else {
        "neutral"
    };
    let detail = "纯净全屏行驶胶囊（点击直接打开投屏快捷设置）".to_owned();
    Some((label, detail, tone))
}

fn read_carplay_nav_capsule(run_root: &std::path::Path) -> Option<(String, String)> {
    read_connect_projection_state(run_root).nav
}

fn parse_carplay_nav_capsule(v: &Value) -> Option<(String, String)> {
    if v["state"].as_str() != Some("projecting") {
        return None;
    }
    let g = v.get("guidance")?;
    if g["active"].as_bool() != Some(true) {
        return None;
    }
    let maneuver = g["maneuver_type"].as_u64().map(carplay_maneuver_prefix).unwrap_or("直行");
    let dist = g["next_maneuver_display"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            g["next_maneuver_m"].as_u64().map(|m| {
                if m >= 1000 {
                    format!("{:.1}km", m as f64 / 1000.0)
                } else {
                    format!("{m}m")
                }
            })
        })
        .unwrap_or_default();
    let road = g["after_road"]
        .as_str()
        .or_else(|| g["instruction"].as_str())
        .or_else(|| g["current_road"].as_str())
        .unwrap_or("")
        .trim();
    let short_road: String = road.chars().take(10).collect();
    let label = match (dist.is_empty(), short_road.is_empty()) {
        (false, false) => format!("{maneuver} {dist} {short_road}"),
        (false, true) => format!("{maneuver} {dist}"),
        (true, false) => format!("{maneuver} {short_road}"),
        (true, true) => format!("{maneuver} 导航中"),
    };
    let mut detail_parts = Vec::new();
    if let Some(app) = g["source_app"].as_str().filter(|s| !s.is_empty()) {
        detail_parts.push(app.to_owned());
    }
    if let Some(inst) = g["instruction"].as_str().filter(|s| !s.is_empty()) {
        detail_parts.push(inst.to_owned());
    }
    if let Some(dst) = g["destination"].as_str().filter(|s| !s.is_empty()) {
        detail_parts.push(format!("目的地：{dst}"));
    }
    if let Some(rem_s) = g["remaining_s"].as_u64() {
        detail_parts.push(format!("约 {} 分钟", (rem_s / 60).max(1)));
    }
    let detail = if detail_parts.is_empty() {
        "CarPlay 实时导航（点击返回投屏）".to_owned()
    } else {
        detail_parts.join(" · ")
    };
    Some((label, detail))
}

/// Apply validated updates to [`StatusBarConfig`] and persist them in `settings.json`.
pub fn configure(core: &Arc<Core>, patch: &Value) -> Result<StatusBarConfig, String> {
    let updated = core
        .settings
        .change(|s| {
            let c = &mut s.statusbar;
            if let Some(v) = patch["enabled"].as_bool() {
                c.enabled = v;
            }
            if let Some(v) = patch["hidden"].as_bool() {
                c.hidden = v;
            }
            if let Some(v) = patch["stealth_clean_mode"].as_bool() {
                c.stealth_clean_mode = v;
            }
            if let Some(v) = patch["compact"].as_bool() {
                c.compact = v;
            }
            if let Some(v) = patch["style"].as_str() {
                c.style = match v {
                    "glass" => StatusBarStyle::Glass,
                    "pill" => StatusBarStyle::Pill,
                    _ => StatusBarStyle::Native,
                };
            }
            if let Some(v) = patch["position"].as_str() {
                c.position = match v {
                    "left" => StatusBarAnchor::Left,
                    "center" => StatusBarAnchor::Center,
                    "right" => StatusBarAnchor::Right,
                    _ => StatusBarAnchor::Auto,
                };
            }
            if let Some(v) = patch["offset_x"].as_i64() {
                c.offset_x = v.clamp(-360, 360) as i16;
            }
            if let Some(v) = patch["auto_avoid"].as_bool() {
                c.auto_avoid = v;
            }
            if let Some(v) = patch["hide_in_fullscreen"].as_bool() {
                c.hide_in_fullscreen = v;
            }
            if let Some(v) = patch["hide_when_locked"].as_bool() {
                c.hide_when_locked = v;
            }
            if let Some(v) = patch["show_hud_lv"].as_bool() {
                c.show_hud_lv = v;
            }
            if let Some(v) = patch["show_hud_sys"].as_bool() {
                c.show_hud_sys = v;
            }
            if let Some(v) = patch["long_press_action"].as_str()
                && matches!(v, "open_home" | "open_sentry" | "toggle_hidden")
            {
                c.long_press_action = v.into();
            }
            if let Some(item_id) = patch["hide_item"].as_str() {
                c.hidden_items.insert(item_id.to_owned());
            }
            if let Some(item_id) = patch["show_item"].as_str() {
                c.hidden_items.remove(item_id);
            }
            if let Some(order) = patch["item_order"].as_array() {
                c.item_order = order
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                    .take(24)
                    .map(str::to_owned)
                    .collect();
            }
            if let Some(pb) = patch.get("power_bar").and_then(Value::as_object) {
                if let Some(en) = pb.get("enabled").and_then(Value::as_bool) {
                    c.power_bar.enabled = en;
                }
                if let Some(h) = pb.get("height_px").and_then(Value::as_u64) {
                    c.power_bar.height_px = h.clamp(2, 6) as u8;
                }
                if let Some(pos) = pb.get("position").and_then(Value::as_str) {
                    match pos {
                        "top_edge" => c.power_bar.position = "top_edge".into(),
                        "below_bar" | "below_topbar" => c.power_bar.position = "below_bar".into(),
                        _ => {}
                    }
                }
                if let Some(cp) = pb.get("show_charge_pulse").and_then(Value::as_bool) {
                    c.power_bar.show_charge_pulse = cp;
                }
            }
            if let Some(ws) = patch.get("widgets").and_then(Value::as_array) {
                let mut next_widgets = crate::state::default_hud_widgets();
                for entry in ws {
                    let Some(id) = entry["id"].as_str() else { continue };
                    if let Some(slot) = next_widgets.iter_mut().find(|w| w.id == id) {
                        if let Some(en) = entry["enabled"].as_bool() {
                            slot.enabled = en;
                        }
                        if let Some(anc) = entry["anchor"].as_str()
                            && matches!(anc, "bottom_right" | "top_right" | "bottom_left")
                        {
                            slot.anchor = anc.into();
                        }
                    }
                }
                c.widgets = next_widgets;
            }
            c.clone()
        })
        .map_err(|e| format!("保存顶栏设置失败：{e}"))?;
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(updated)
}

/// Inspect True Zero-Trace Stealth Mode status (never exposes PIN hash or salt).
pub fn stealth_status_view(core: &Core) -> Value {
    let (active, has_own_pin, pin_len) = core.settings.read(|s| {
        let has = !s.stealth_pin_salt_hex.is_empty() && !s.stealth_pin_hash_hex.is_empty();
        (s.statusbar.stealth_clean_mode, has, if has { s.stealth_pin_len.clamp(4, 6) } else { 0 })
    });
    let has_privacy_pin = core.privacy_cfg.get().has_passcode();
    let car = core.vehicle.snapshot();
    let parked = !car.connected || car.is_stationary_safe(Instant::now());
    let lockout_s = core
        .statusbar
        .inner
        .lock()
        .unwrap()
        .stealth_lockout_until
        .and_then(|u| u.checked_duration_since(Instant::now()))
        .map_or(0, |d| d.as_secs().max(1));
    json!({
        "active": active,
        "has_pin": has_own_pin || has_privacy_pin,
        "has_own_pin": has_own_pin,
        "uses_privacy_pin": !has_own_pin && has_privacy_pin,
        "pin_len": pin_len,
        "flag_present": crate::launcher::stealth_flag_path(core).is_file(),
        "reload_supported": car_system::car_restart_capabilities(&core.cfg.system_root).ui_reload,
        "parked": parked,
        "controls_open": car.ui_popup == Some(true),
        "lockout_s": lockout_s,
    })
}

fn validate_stealth_pin_format(pin: &str) -> Result<String, String> {
    let trimmed = pin.trim();
    if !(4..=6).contains(&trimmed.len()) || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err("无痕隐身密码需为 4 至 6 位纯数字".into());
    }
    Ok(trimmed.to_owned())
}

/// Set or update the salted 4–6 digit PIN used to exit True Zero-Trace Stealth Mode.
pub fn set_stealth_pin(core: &Core, pin: &str) -> Result<Value, String> {
    let clean = validate_stealth_pin_format(pin)?;
    let salt_hex = crate::session::random_hex::<16>();
    let salt = hex::decode(&salt_hex).map_err(|_| "生成随机盐失败".to_owned())?;
    let hash_hex = crate::privacy::hash_pin(&salt, &clean);
    let len = clean.len() as u8;
    core.settings
        .change(|s| {
            s.stealth_pin_salt_hex = salt_hex;
            s.stealth_pin_hash_hex = hash_hex;
            s.stealth_pin_len = len;
        })
        .map_err(|e| format!("保存隐身密码失败：{e}"))?;
    {
        let mut g = core.statusbar.inner.lock().unwrap();
        g.stealth_wrong_tries = 0;
        g.stealth_lockout_until = None;
    }
    core.audit("evuios", None, "system", "已设置无痕隐身解锁密码");
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(stealth_status_view(core))
}

/// Enter True Zero-Trace Stealth Mode: strips all EvuiOS drawer icons (`evuios.hub` + apps),
/// writes persistent `stealth.flag` across MCU reboots, suspends all overlays & skins, and
/// optionally performs a parked QtCar soft-reload so the drawer vanishes immediately.
pub async fn enter_stealth(core: &Arc<Core>, inline_pin: Option<&str>, reload_ui: bool) -> Result<Value, String> {
    if let Some(pin) = inline_pin.map(str::trim).filter(|s| !s.is_empty()) {
        set_stealth_pin(core, pin)?;
    }
    let has_pin = core.settings.read(|s| !s.stealth_pin_salt_hex.is_empty() && !s.stealth_pin_hash_hex.is_empty())
        || core.privacy_cfg.get().has_passcode();
    if !has_pin {
        return Err("请先设置 4–6 位数字解锁密码，再开启无痕隐身模式".into());
    }
    configure(core, &json!({"stealth_clean_mode": true}))?;
    let c_skin = core.clone();
    let _ = tokio::task::spawn_blocking(move || crate::car_skin::sync_all(&c_skin)).await;
    core.theme_changed();
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    core.audit("evuios", None, "system", "已开启真·无痕隐身模式（已清空抽屉图标、悬浮层与换肤）");

    let mut reloaded = false;
    let mut reload_note: Option<String> = None;
    if reload_ui {
        let c_rel = core.clone();
        match tokio::task::spawn_blocking(move || crate::car_skin::apply_reload_choice(&c_rel, "immediate")).await {
            Ok(Ok(_)) => reloaded = true,
            Ok(Err(e)) => reload_note = Some(e),
            Err(_) => reload_note = Some("界面刷新任务中断".into()),
        }
    }
    Ok(json!({
        "stealth": stealth_status_view(core),
        "reloaded": reloaded,
        "reload_note": reload_note,
        "message": if reloaded {
            "已开启无痕隐身模式并正在刷新原车界面（约 4 秒后完全归零）"
        } else {
            "已开启无痕隐身模式：悬浮层、换肤与抽屉图标已撤除（打开原车设置，连点顶部空白栏 5 下可输密码唤醒）"
        },
    }))
}

/// Verify the stealth unlock PIN (with 5-try / 30s rate limiting) and restore EvuiOS completely.
pub async fn verify_and_unlock_stealth(
    core: &Arc<Core>,
    pin: &str,
    reload_ui: bool,
    open_home: bool,
) -> Result<Value, String> {
    {
        let mut g = core.statusbar.inner.lock().unwrap();
        if let Some(until) = g.stealth_lockout_until {
            if let Some(rem) = until.checked_duration_since(Instant::now()) {
                return Err(format!("密码错误过多，请 {} 秒后再试", rem.as_secs().max(1)));
            }
            g.stealth_lockout_until = None;
            g.stealth_wrong_tries = 0;
        }
    }

    let (salt_hex, hash_hex) = core.settings.read(|s| (s.stealth_pin_salt_hex.clone(), s.stealth_pin_hash_hex.clone()));
    let has_own = !salt_hex.is_empty() && !hash_hex.is_empty();
    let priv_cfg = core.privacy_cfg.get();
    let trimmed = pin.trim();
    let ok = if has_own {
        let s = salt_hex;
        let h = hash_hex;
        let p = trimmed.to_owned();
        tokio::task::spawn_blocking(move || crate::privacy::verify_salted_pin(&s, &h, &p))
            .await
            .unwrap_or(false)
    } else if priv_cfg.has_passcode() {
        let p = trimmed.to_owned();
        tokio::task::spawn_blocking(move || crate::privacy::verify_privacy_passcode(&priv_cfg, &p))
            .await
            .unwrap_or(false)
    } else {
        true
    };

    if !ok {
        let (left, locked) = {
            let mut g = core.statusbar.inner.lock().unwrap();
            g.stealth_wrong_tries = g.stealth_wrong_tries.saturating_add(1);
            if g.stealth_wrong_tries >= STEALTH_MAX_TRIES {
                g.stealth_wrong_tries = 0;
                g.stealth_lockout_until = Some(Instant::now() + STEALTH_LOCKOUT);
                (0, true)
            } else {
                (STEALTH_MAX_TRIES - g.stealth_wrong_tries, false)
            }
        };
        return Err(if locked {
            format!("密码错误过多，请 {} 秒后再试", STEALTH_LOCKOUT.as_secs())
        } else {
            format!("密码错误，还可再试 {left} 次")
        });
    }

    {
        let mut g = core.statusbar.inner.lock().unwrap();
        g.stealth_wrong_tries = 0;
        g.stealth_lockout_until = None;
    }

    configure(core, &json!({"stealth_clean_mode": false}))?;
    let c_skin = core.clone();
    let _ = tokio::task::spawn_blocking(move || crate::car_skin::sync_all(&c_skin)).await;
    let c_launch = core.clone();
    let _ = tokio::task::spawn_blocking(move || crate::launcher::reconcile(&c_launch)).await;
    core.theme_changed();
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    core.audit("evuios", None, "system", "密码验证通过，已退出无痕隐身模式并恢复桌面与抽屉图标");

    if open_home {
        core.bus.send(To::System, "statusbar.open", json!({"url": "/"}));
        let _ = crate::api::open_window(
            core,
            "evuios",
            &format!("http://127.0.0.1:{}/", core.port()),
            evpkg_spec::DrivingRule::Allowed,
        )
        .await;
    }

    let mut reloaded = false;
    if reload_ui {
        let c_rel = core.clone();
        if let Ok(Ok(_)) = tokio::task::spawn_blocking(move || crate::car_skin::apply_reload_choice(&c_rel, "immediate")).await {
            reloaded = true;
        }
    }

    Ok(json!({
        "unlocked": true,
        "reloaded": reloaded,
        "stealth": stealth_status_view(core),
        "message": "验证通过，已退出无痕隐身并恢复 EvuiOS 悬浮顶栏、抽屉图标与个人外观",
    }))
}

/// Execute an action triggered from the Tesla top bar quick-control panel (or simulator preview).
pub async fn execute_action(core: &Arc<Core>, action: &str, arg: Option<&str>) -> Result<Value, String> {
    match action {
        "disconnect_remote" => {
            core.privacy.lock().unwrap().lock_all();
            let _ = core.privacy_cfg.change(|c| c.remote_camera = false);
            core.audit("evuios", None, "system", "从顶栏一键断开了远程查看");
            core.statusbar.notify();
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"message": "已锁定远程会话并关闭远程摄像头"}))
        }
        "exit_modes" => modes::exit_all(core).await,
        "toggle_hotspot" => {
            if let Some(data_dir) = core.apps.data_dir("evui.hotspot") {
                let run_root = core.cfg.run_root.clone();
                let cur = tokio::task::spawn_blocking(move || car_system::read_evui_hotspot_state(&run_root, true))
                    .await
                    .map_err(|_| "内部错误".to_owned())?;
                if cur.state == "failed" {
                    return Err(if cur.message.is_empty() {
                        "当前车机不支持热点".to_owned()
                    } else {
                        cur.message
                    });
                }
                let next = !cur.enabled;
                if next && !cur.running && !core.native.is_running("evui.hotspot") {
                    if core.is_kept_off("evui.hotspot") {
                        return Err("车机热点后台运行已关闭，请先在设置中打开".to_owned());
                    }
                    crate::native::start(core, "evui.hotspot");
                }
                tokio::task::spawn_blocking(move || {
                    car_system::send_evui_hotspot_request(&data_dir, &json!({"do": "set_enabled", "enabled": next}))
                })
                .await
                .map_err(|_| "内部错误".to_owned())??;
                let msg = if next { "已请求开启车机热点" } else { "已请求关闭车机热点" };
                core.audit("evuios", None, "system", msg);
                core.statusbar.notify();
                core.bus.send(To::System, "state.changed", json!({}));
                return Ok(json!({"message": msg, "on": next}));
            }
            let sys_root = core.cfg.system_root.clone();
            let cur = tokio::task::spawn_blocking(move || car_system::query_oem_hotspot_enabled(&sys_root))
                .await
                .map_err(|_| "内部错误".to_owned())?;
            let next = !cur;
            let sys_root = core.cfg.system_root.clone();
            let (ok, msg) = tokio::task::spawn_blocking(move || car_system::set_oem_hotspot(&sys_root, next))
                .await
                .map_err(|_| "内部错误".to_owned())?;
            if !ok {
                return Err(msg);
            }
            core.audit("evuios", None, "system", &msg);
            core.statusbar.notify();
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"message": msg, "on": next}))
        }
        "toggle_keep_awake" => {
            if core.awake.get().is_some() {
                core.end_keep_awake();
                core.statusbar.notify();
                return Ok(json!({"message": "已结束锁车保持唤醒", "on": false}));
            }
            power::keep_awake(core, "evuios", &json!(60)).await.map_err(|e| e.message)?;
            core.statusbar.notify();
            Ok(json!({"message": "已开启锁车保持唤醒（1 小时）", "on": true}))
        }
        "toggle_ota_hold" => {
            if core.vehicle.snapshot().connected && !core.vehicle.is_stationary_safe() {
                return Err("请先挂入 P 挡并停稳".into());
            }
            let held = core.settings.read(|s| s.ota_guard.block_firmware) || core.vehicle.changed_by(api::OTA_KEY).is_some();
            let next = !held;
            let _ = core.settings.change(|s| {
                s.ota_guard.block_firmware = next;
                if !next {
                    s.oem_extras.remove("ota_guard");
                }
            });
            let _ = crate::ota::apply_all(core).await?;
            Ok(json!({
                "message": if next { "已开启 OTA 升级拦截与云端强启防护" } else { "已恢复原车系统升级" },
                "on": next,
            }))
        }
        "toggle_stealth_clean" => {
            let next = !core.settings.read(|s| s.statusbar.stealth_clean_mode);
            configure(core, &json!({"stealth_clean_mode": next}))?;
            let c_skin = core.clone();
            let _ = tokio::task::spawn_blocking(move || crate::car_skin::sync_all(&c_skin)).await;
            core.theme_changed();
            core.audit(
                "evuios",
                None,
                "system",
                if next { "开启了无痕隐身模式" } else { "退出了无痕隐身模式" },
            );
            Ok(json!({
                "message": if next { "已进入无痕隐身模式（悬浮层、抽屉图标与换肤已撤除，个人配置完整保留）" } else { "已恢复自定义悬浮组件、抽屉图标与原车换肤" },
                "on": next,
            }))
        }
        "stealth_unlock" => {
            let pin = arg.unwrap_or("");
            verify_and_unlock_stealth(core, pin, false, true).await
        }
        "toggle_connect_quick_settings" => {
            if let Some(data_dir) = core.apps.data_dir("evui.connect") {
                tokio::task::spawn_blocking(move || {
                    let files_dir = data_dir.join("files");
                    std::fs::create_dir_all(&files_dir).map_err(|e| e.to_string())?;
                    let tmp = files_dir.join("request.json.tmp");
                    let dst = files_dir.join("request.json");
                    std::fs::write(&tmp, br#"{"do":"toggle_quick_settings"}"#).map_err(|e| e.to_string())?;
                    std::fs::rename(&tmp, &dst).map_err(|e| e.to_string())
                })
                .await
                .map_err(|_| "内部错误".to_owned())??;
                return Ok(json!({"message": "已切换投屏快捷设置"}));
            }
            Err("未安装 EVUI 投屏".into())
        }
        "panel_open" => {
            let open = arg == Some("true");
            core.statusbar.set_panel_open(open);
            Ok(json!({"panel_open": open}))
        }
        "rescue_kill_connect" => {
            if core.apps.get("evui.connect").is_some() {
                let msg = crate::system::force_stop_app(core, "evui.connect").await?;
                crate::system::notify_car_popup(core, "✓ 已强杀 EVUI 投屏，屏幕已恢复", "#34d399");
                Ok(json!({"message": msg}))
            } else {
                Err("未安装 EVUI 投屏".into())
            }
        }
        "rescue_kill_all" => crate::system::kill_all_apps(core, true).await,
        "rescue_restart_bar" => {
            core.statusbar.request_restart();
            Ok(json!({"message": "已重新拉起原车顶栏"}))
        }
        "toggle_hidden" => {
            let next = !core.settings.read(|s| s.statusbar.hidden);
            configure(core, &json!({"hidden": next}))?;
            Ok(json!({"message": if next { "顶栏已隐私隐身" } else { "顶栏已恢复显示" }, "on": next}))
        }
        "open_app" => {
            let raw_id = arg.unwrap_or("evuios");
            let target = match raw_id {
                "evuios" => "/".to_owned(),
                "evuios.settings" => "/settings".to_owned(),
                id => {
                    if core.apps.get(id).is_none() {
                        return Err("应用没有安装".into());
                    }
                    format!("/open/{id}")
                }
            };
            if raw_id == "evui.connect" {
                core.statusbar.emit_projection_event("restore_projection");
            } else {
                // Auto-minimize any full-screen native projection overlay so the opened app/home is visible immediately.
                core.statusbar.emit_projection_event("minimize_projection");
            }
            core.bus.send(To::System, "statusbar.open", json!({"url": target}));
            let mut spawned_win = false;
            if !core.sessions.has_visible_in_car_desk() {
                let win_mgr = core.windows.clone();
                let url = format!("http://127.0.0.1:{}{target}", core.port());
                let frame = core
                    .vehicle
                    .hello()
                    .and_then(|h| h.frame)
                    .unwrap_or([0, 60, 1920, 1080]);
                spawned_win = tokio::task::spawn_blocking(move || {
                    win_mgr.open("evuios", &url, evpkg_spec::DrivingRule::Allowed, frame, None)
                })
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(false);
            }
            Ok(json!({"url": target, "window_opened": spawned_win}))
        }
        other if other.starts_with("app_switch:") => {
            let mut parts = other.splitn(3, ':');
            let _ = parts.next();
            let app_id = parts.next().ok_or_else(|| "无效的应用开关".to_owned())?;
            let sw_id = parts.next().ok_or_else(|| "无效的应用开关".to_owned())?;
            let app = core.apps.get(app_id).ok_or_else(|| "应用没有安装".to_owned())?;
            let m = app.manifest().clone();
            let sw = m
                .quick_switches
                .iter()
                .find(|s| s.id == sw_id)
                .ok_or_else(|| "未找到该快捷开关".to_owned())?;
            if sw.park_only && core.vehicle.snapshot().connected && !core.vehicle.is_stationary_safe() {
                return Err("请先挂入 P 挡并停稳".into());
            }
            let cur = core
                .settings
                .read(|s| s.values_for(&m).get(&sw.setting_key).and_then(Value::as_bool).unwrap_or(false));
            let next = !cur;
            core.settings
                .change(|s| {
                    s.app_settings
                        .entry(app_id.to_owned())
                        .or_default()
                        .insert(sw.setting_key.clone(), Value::Bool(next));
                })
                .map_err(|e| format!("保存开关失败：{e}"))?;
            core.bus.send(
                To::App(app_id.to_owned()),
                "settings.changed",
                json!({"key": sw.setting_key, "value": next}),
            );
            core.statusbar.notify();
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({
                "message": format!("已{}{}", if next { "开启" } else { "关闭" }, sw.title),
                "on": next,
            }))
        }
        _ => Err(format!("不支持的顶栏动作：{action}")),
    }
}

/// Detect whether an X11 Unix socket exists for `$DISPLAY` (default `:0`).
pub fn x11_socket_path() -> Option<PathBuf> {
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
    let num = display.rsplit_once(':')?.1.split('.').next()?;
    let idx: u32 = num.parse().ok()?;
    let path = PathBuf::from(format!("/tmp/.X11-unix/X{idx}"));
    path.exists().then_some(path)
}

/// Event-driven Unix socket server + child-process supervisor for `evuios-daemon --role statusbar`.
pub async fn run(core: Arc<Core>) {
    let sock_path = core.cfg.run_root.join("statusbar.sock");
    let _ = std::fs::remove_file(&sock_path);
    let listener = match UnixListener::bind(&sock_path) {
        Ok(l) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
            }
            l
        }
        Err(e) => {
            tracing::warn!(%e, "statusbar socket bind failed");
            return;
        }
    };

    // Spawn Unix socket broadcaster for any connected statusbar renderer.
    let c_sock = core.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            };
            let c = c_sock.clone();
            tokio::spawn(async move { serve_renderer(c, stream).await });
        }
    });

    // Spawn child process supervisor on real Linux X11 environments (never in dev/unit tests).
    if core.cfg.dev {
        let mut g = core.statusbar.inner.lock().unwrap();
        g.health.has_display = false;
        g.health.reason = Some("开发模拟模式：可在「设置 → 外观」或模拟车辆页中实时预览顶栏".into());
        return;
    }

    let mut backoff_s = 1u64;
    loop {
        // Keep the lightweight X11 touch-listener child alive in Stealth Mode even if the visible top bar was turned off,
        // so the owner's secret settings-header 5-tap knock always works.
        let enabled = core.settings.read(|s| s.statusbar.enabled || s.statusbar.stealth_clean_mode);
        let display_sock = x11_socket_path();
        {
            let mut g = core.statusbar.inner.lock().unwrap();
            g.health.has_display = display_sock.is_some();
            if !enabled {
                g.health.running = false;
                g.health.pid = None;
                g.health.reason = Some("已在设置中关闭".into());
            } else if display_sock.is_none() {
                g.health.running = false;
                g.health.pid = None;
                g.health.reason = Some("当前环境未检测到 X11 显示屏".into());
            } else if g.health.tripped {
                g.health.running = false;
                g.health.pid = None;
            }
        }
        if !enabled || display_sock.is_none() || core.statusbar.inner.lock().unwrap().health.tripped {
            tokio::select! {
                () = core.statusbar.wake.notified() => {}
                () = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
            continue;
        }

        let exe = if core.cfg.plugin_host.is_file() {
            core.cfg.plugin_host.clone()
        } else {
            let Ok(e) = crate::keeper::current_binary() else {
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            };
            e
        };
        let started = Instant::now();
        let mut cmd = tokio::process::Command::new(exe);
        cmd.arg("--role")
            .arg("statusbar")
            .arg(&sock_path)
            .env("DISPLAY", std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // SAFETY: async-signal-safe rlimit restore between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                crate::procs::usual_files();
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(mut child) => {
                let pid = child.id();
                {
                    let mut g = core.statusbar.inner.lock().unwrap();
                    g.child_pid = pid;
                    g.restart_req = false;
                    g.health.running = true;
                    g.health.pid = pid;
                    g.health.reason = None;
                }
                let status = child.wait().await;
                let ran = started.elapsed();
                let exit_desc = match status {
                    Ok(s) => format!("{s}"),
                    Err(e) => e.to_string(),
                };
                let tripped_now = {
                    let mut g = core.statusbar.inner.lock().unwrap();
                    g.panel_open = false;
                    g.child_pid = None;
                    g.health.running = false;
                    g.health.pid = None;
                    g.health.last_exit = Some(exit_desc.clone());
                    let manual = std::mem::take(&mut g.restart_req);
                    if manual {
                        backoff_s = 1;
                        false
                    } else if ran >= Duration::from_secs(30) {
                        g.crash_times.clear();
                        backoff_s = 1;
                        g.health.restarts += 1;
                        false
                    } else {
                        let now = Instant::now();
                        g.crash_times.push_back(now);
                        while g.crash_times.front().is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW) {
                            g.crash_times.pop_front();
                        }
                        g.health.restarts += 1;
                        if g.crash_times.len() >= MAX_CRASHES {
                            g.health.tripped = true;
                            g.health.reason = Some("顶栏渲染进程短时间内多次异常退出，已熔断保护，可在设置中手动重启".into());
                            true
                        } else {
                            backoff_s = (backoff_s * 2).min(30);
                            false
                        }
                    }
                };
                if tripped_now {
                    core.audit("evuios", None, "system", &format!("原车顶栏进程连续异常退出（{exit_desc}），已触发熔断停止重试"));
                } else {
                    tokio::select! {
                        () = core.statusbar.wake.notified() => {}
                        () = tokio::time::sleep(Duration::from_secs(backoff_s)) => {}
                    }
                }
            }
            Err(e) => {
                {
                    let mut g = core.statusbar.inner.lock().unwrap();
                    g.health.running = false;
                    g.health.reason = Some(format!("无法启动顶栏进程：{e}"));
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

async fn serve_renderer(core: Arc<Core>, stream: UnixStream) {
    let (rd, mut wr) = stream.into_split();
    let mut lines = BufReader::new(rd).lines();
    let mut car = core.vehicle.watch();
    let mut bus = core.bus.listen_since(None).bus;
    // Send initial snapshot immediately.
    let mut last_sent = format!("{}\n", snapshot(&core));
    if wr.write_all(last_sent.as_bytes()).await.is_err() {
        return;
    }

    // Optional 2s ticker ONLY pushes changes if system HUD is enabled & screen is on.
    let mut hud_tick = tokio::time::interval(Duration::from_secs(2));
    hud_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let mut should_push = false;
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(text)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&text)
                        && let Some(act) = v["action"].as_str()
                    {
                        let arg = v["arg"].as_str();
                        let res = execute_action(&core, act, arg).await;
                        let reply = match res {
                            Ok(r) => json!({"type": "ack", "ok": true, "action": act, "result": r}),
                            Err(e) => json!({"type": "ack", "ok": false, "action": act, "error": e}),
                        };
                        let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
                        should_push = true;
                    }
                }
                _ => return,
            },
            () = core.statusbar.wake.notified() => should_push = true,
            Ok(()) = car.changed() => {
                car.borrow_and_update();
                should_push = true;
            }
            Ok(ev) = bus.recv() => {
                if matches!(ev.name, "state.changed" | "remote.viewing" | "camera.in_use" | "theme.changed") {
                    should_push = true;
                }
            }
            _ = hud_tick.tick() => {
                let want_tick = core.settings.read(|s| {
                    s.statusbar.enabled
                        && (s.statusbar.show_hud_sys
                            || ((!s.statusbar.hidden_items.contains("system.carplay_nav")
                                || !s.statusbar.hidden_items.contains("system.driving_hud"))
                                && core.native.is_running("evui.connect")
                                && crate::native::runtime_dir(&core, "evui.connect").join("status.json").is_file()))
                });
                if want_tick && effective_display_on(&core.vehicle.snapshot()) {
                    should_push = true;
                }
            }
        }
        if should_push {
            let next = format!("{}\n", snapshot(&core));
            if next != last_sent {
                if wr.write_all(next.as_bytes()).await.is_err() {
                    return;
                }
                last_sent = next;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_mirrors_between_lhd_and_rhd_and_width_hysteresis_stops_jitter() {
        assert_eq!(effective_anchor(StatusBarAnchor::Auto, false), "right");
        assert_eq!(effective_anchor(StatusBarAnchor::Auto, true), "left");
        assert_eq!(effective_anchor(StatusBarAnchor::Center, true), "center");

        let sb = StatusBar::default();
        let t0 = Instant::now();
        assert_eq!(sb.stabilize_width("hud.sys", 64, t0), 64);
        assert_eq!(sb.stabilize_width("hud.sys", 96, t0 + Duration::from_millis(200)), 96);
        // Immediate shrink is suppressed to prevent horizontal jitter.
        assert_eq!(sb.stabilize_width("hud.sys", 64, t0 + Duration::from_secs(1)), 96);
        // After WIDTH_HOLD, it gently contracts.
        assert_eq!(sb.stabilize_width("hud.sys", 64, t0 + Duration::from_secs(4)), 64);

        assert_eq!(format_rate_kbps(128), "128K/s");
        assert_eq!(format_rate_kbps(1536), "1.5M/s");
        assert_eq!(sanitize_text("  充电“11kW”\n", 16), "充电11kW");

        let tmp = std::env::temp_dir().join(format!("evuios-sb-nav-{}", std::process::id()));
        let dir = tmp.join("native/evui.connect/run");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("status.json"),
            r#"{"state":"projecting","guidance":{"active":true,"source_app":"高德地图","maneuver_type":2,"next_maneuver_display":"200 米","after_road":"世纪大道","destination":"陆家嘴","remaining_s":420}}"#,
        )
        .unwrap();
        let (label, detail) = read_carplay_nav_capsule(&tmp).expect("active CarPlay guidance pill");
        assert_eq!(label, "右转 200 米 世纪大道");
        assert!(detail.contains("高德地图") && detail.contains("陆家嘴"));

        // Verify fullscreen driving HUD capsule differentiates FSD vs AP and includes speed/SOC.
        std::fs::write(
            dir.join("status.json"),
            r#"{"state":"projecting","active_layout":"full_width"}"#,
        )
        .unwrap();
        let proj = read_connect_projection_state(&tmp);
        assert!(proj.full_width);
        let mut car = evuios_vehicle::Snapshot::default();
        car.speed_kph = Some(82);
        car.soc_percent = Some(68);
        car.cabin = evuios_vehicle::CabinFeed {
            autopilot_active: true,
            autopilot_mode: "fsd".into(),
            cruise_set_kph: Some(90),
            speed_limit_kph: Some(90),
            left_turn_signal: true,
            ..Default::default()
        };
        let (hud_lbl, _, hud_tone) =
            format_fullscreen_driving_hud(&car, Some(evuios_vehicle::Gear::Drive)).unwrap();
        assert_eq!(hud_tone, "fsd");
        assert!(hud_lbl.contains("◀ D · 82 km/h · FSD 90 · 限90 · 68% · 设置"), "got: {hud_lbl}");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
