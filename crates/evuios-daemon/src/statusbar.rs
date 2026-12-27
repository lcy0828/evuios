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
    width_locks: BTreeMap<String, WidthLock>,
    net_sample: Option<NetSample>,
    cpu_sample: Option<CpuSample>,
    health: StatusBarHealth,
    crash_times: VecDeque<Instant>,
    child_pid: Option<u32>,
    restart_req: bool,
}

/// Shared status bar state living on [`Core`].
pub struct StatusBar {
    inner: Mutex<Inner>,
    pub wake: Notify,
}

impl Default for StatusBar {
    fn default() -> Self {
        Self { inner: Mutex::new(Inner::default()), wake: Notify::new() }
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
        if let Some(pid) = self.inner.lock().unwrap().child_pid.take() {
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

    /// Stabilizes width for dynamic numeric slots so digits never jitter horizontally.
    fn stabilize_width(&self, slot: &str, raw_px: u16, now: Instant) -> u16 {
        let mut g = self.inner.lock().unwrap();
        let entry = g.width_locks.entry(slot.to_owned()).or_insert(WidthLock { width: raw_px, peak_at: now });
        if raw_px >= entry.width || now.duration_since(entry.peak_at) >= WIDTH_HOLD {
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
                let dt = now.duration_since(prev.at).as_secs_f64();
                if dt >= 0.4 {
                    let delta = total.saturating_sub(prev.rx_bytes) as f64;
                    ((delta / dt) / 1024.0).round() as u32
                } else {
                    prev.kbps
                }
            }
            None => 0,
        };
        if g.net_sample.as_ref().is_none_or(|p| now.duration_since(p.at) >= Duration::from_millis(400)) {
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
                let dt = now.duration_since(prev.at).as_secs_f64();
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
        if g.cpu_sample.as_ref().is_none_or(|p| now.duration_since(p.at) >= Duration::from_millis(400)) {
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
    let parked = car.is_parked(now);
    let driving = car.is_driving();
    let light = car.day_mode.unwrap_or_else(|| core.is_light());
    let display_on = car.display_on.unwrap_or(true);
    let rhd = car.extended.get("right_hand_drive").and_then(Value::as_bool).unwrap_or(false);
    let blind_spot = car.extended.get("blind_spot_showing").and_then(Value::as_bool).unwrap_or(false);
    let backup_cam = car.extended.get("backup_camera_showing").and_then(Value::as_bool).unwrap_or(false);
    let fullscreen = core.statusbar.inner.lock().unwrap().fullscreen;
    let in_car_locked = !core.privacy.lock().unwrap().screen_is_open(&core.privacy_cfg.get(), core.now());

    // Safety-first visibility gate (order matters: safety & hardware sleep before preferences).
    let hidden_reason: Option<&'static str> = if !cfg.enabled {
        Some("disabled")
    } else if !display_on {
        Some("display_off")
    } else if gear == Some(evuios_vehicle::Gear::Reverse) {
        Some("reverse_gear")
    } else if blind_spot || backup_cam {
        Some("camera_overlay")
    } else if cfg.hide_when_locked && in_car_locked {
        Some("privacy_locked")
    } else if cfg.hide_in_fullscreen && fullscreen {
        Some("fullscreen")
    } else if cfg.hidden {
        Some("privacy_hidden")
    } else {
        None
    };

    let watching: Vec<String> = media::watching(core).into_iter().map(str::to_owned).collect();
    let mode_summary = core.modes.active_summary(core);
    let keep_awake = core.awake.get();
    let ledger_count = core.vehicle.ledger_entries().len();
    let hotspot_installed = core.apps.get("evui.hotspot").is_some();
    let evui_hotspot = car_system::read_evui_hotspot_state(&core.cfg.run_root, hotspot_installed);
    let sys_snap = if display_on && (cfg.show_hud_sys || !cfg.hidden_items.contains("system.tailscale")) {
        Some(car_system::collect_system_snapshot(&core.cfg.store_root, &core.cfg.system_root))
    } else {
        None
    };
    let tailscale_ip = sys_snap.as_ref().and_then(|s| s.tailscale_ip.clone());
    let oem_hotspot_supported = !hotspot_installed && car_system::oem_hotspot_supported(&core.cfg.system_root);
    let oem_hotspot_on = if oem_hotspot_supported {
        sys_snap
            .as_ref()
            .map(|s| s.oem_hotspot_enabled)
            .unwrap_or_else(|| car_system::query_oem_hotspot_enabled(&core.cfg.system_root))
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
        let label = "唤醒".to_owned();
        let w = core.statusbar.stabilize_width("system.keep_awake", estimate_item_width_px(&label, true, true, false), now);
        bar_items.push(BarItemView {
            id: "system.keep_awake".into(),
            kind: "system".into(),
            icon: "awake".into(),
            label,
            detail: Some(format!("{} 保持唤醒中", core.app_name(&k.app_id))),
            tone: "ok".into(),
            dot: true,
            tabular: false,
            min_width_px: w,
            badge: None,
            app_id: Some(k.app_id.clone()),
        });
    }

    all_items.push(json!({
        "id": "system.hotspot",
        "title": "车机热点状态",
        "hidden": cfg.hidden_items.contains("system.hotspot"),
    }));
    if evui_hotspot.available
        && evui_hotspot.state == "ready"
        && !cfg.hidden_items.contains("system.hotspot")
    {
        let label = if evui_hotspot.client_count > 0 {
            format!("热点 {}", evui_hotspot.client_count)
        } else {
            "热点".into()
        };
        let w = core.statusbar.stabilize_width("system.hotspot", estimate_item_width_px(&label, true, true, false), now);
        bar_items.push(BarItemView {
            id: "system.hotspot".into(),
            kind: "system".into(),
            icon: "wifi".into(),
            label,
            detail: Some(format!(
                "车机热点 {}{}",
                evui_hotspot.ssid,
                if evui_hotspot.share_cellular_active { " · 共享车机流量" } else { " · 仅局域网" }
            )),
            tone: if evui_hotspot.share_cellular_active { "ok" } else { "neutral" }.into(),
            dot: evui_hotspot.share_cellular_active,
            tabular: false,
            min_width_px: w,
            badge: None,
            app_id: Some("evui.hotspot".into()),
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
        let on = matches!(evui_hotspot.state.as_str(), "ready" | "starting");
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
            disabled: false,
            disabled_reason: None,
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
    let ota_held = core.vehicle.changed_by(api::OTA_KEY).is_some();
    let ota_possible = core.unavailable("system.ota_block").is_none();
    if ota_held || ota_possible {
        let block_driving = !parked && car.connected;
        controls.push(PanelControl {
            id: "toggle_ota_hold".into(),
            title: "暂缓系统升级".into(),
            subtitle: if ota_held { "已暂缓（点击恢复升级）" } else { "短期阻止原车安装更新" }.into(),
            on: ota_held,
            requires_park: true,
            disabled: block_driving,
            disabled_reason: block_driving.then(|| "需挂入 P 挡".into()),
            danger: false,
        });
    }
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

    json!({
        "visible": hidden_reason.is_none(),
        "hidden_reason": hidden_reason,
        "light": light,
        "right_hand_drive": rhd,
        "style": cfg.style,
        "anchor": effective_anchor(cfg.position, rhd),
        "offset_x": cfg.offset_x,
        "auto_avoid": cfg.auto_avoid,
        "long_press_action": cfg.long_press_action,
        "bar_items": bar_items,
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
            c.clone()
        })
        .map_err(|e| format!("保存顶栏设置失败：{e}"))?;
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(updated)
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
                let next = !matches!(cur.state.as_str(), "ready" | "starting");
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
            if core.vehicle.snapshot().connected && !core.vehicle.is_parked() {
                return Err("请先挂入 P 挡并停稳".into());
            }
            let held = core.vehicle.changed_by(api::OTA_KEY).is_some();
            if held {
                core.vehicle.release_all();
                let _ = core.settings.change(|s| s.oem_extras.remove("ota_guard"));
                core.statusbar.notify();
                core.bus.send(To::System, "state.changed", json!({}));
                return Ok(json!({"message": "已恢复系统升级", "on": false}));
            }
            api::hold_updates(core, "evuios").await.map_err(|e| e.message)?;
            core.statusbar.notify();
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"message": "已暂缓系统升级", "on": true}))
        }
        "toggle_hidden" => {
            let next = !core.settings.read(|s| s.statusbar.hidden);
            configure(core, &json!({"hidden": next}))?;
            Ok(json!({"message": if next { "顶栏已隐私隐身" } else { "顶栏已恢复显示" }, "on": next}))
        }
        "open_app" => {
            let target = match arg.unwrap_or("evuios") {
                "evuios" => "/",
                "evuios.settings" => "/settings",
                id => {
                    if core.apps.get(id).is_none() {
                        return Err("应用没有安装".into());
                    }
                    // Notify open car desktop pages to jump directly to this app.
                    core.bus.send(To::System, "statusbar.open", json!({"url": format!("/open/{id}")}));
                    return Ok(json!({"url": format!("/open/{id}")}));
                }
            };
            core.bus.send(To::System, "statusbar.open", json!({"url": target}));
            Ok(json!({"url": target}))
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
        let enabled = core.settings.read(|s| s.statusbar.enabled);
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

        let Ok(exe) = std::env::current_exe() else {
            tokio::time::sleep(Duration::from_secs(10)).await;
            continue;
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
                if core.settings.read(|s| s.statusbar.enabled && s.statusbar.show_hud_sys)
                    && core.vehicle.snapshot().display_on.unwrap_or(true)
                {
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
    }
}
