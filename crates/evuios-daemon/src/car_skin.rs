//! Declarative zero-code appearance & native car skinning engine (`L2` / `L3`), delayed locked-sleep
//! UI reload scheduler, and 90-second `QtCar` UI crash circuit breaker.
//!
//! Security & reliability invariants:
//! - Third-party appearance packages (`theme`, `wallpaper`, `car_wrap`, `car_model`, `font`, `sounds`)
//!   contain ZERO executable scripts and require ZERO `Cap::Root` grants.
//! - Every static asset (PNG, JPEG, WebP, OpenType `.ttf`/`.otf`/`.ttc`, RIFF PCM `.wav`, glTF/Godot `.glb`/`.mesh`)
//!   is binary-validated before saving or mounting.
//! - Native car fonts and car model assets are overlaid purely in memory via [`crate::cover`] (`mount --bind`),
//!   never writing a single byte to Tesla's `dm-verity` root filesystem.
//! - One-tap "Stealth / Service Clean Mode" (`stealth_clean_mode`) or `system.restore_car` unmounts all
//!   overlays immediately without losing the owner's saved configuration.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::ALLOWED_OEM_VARIANTS;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::bus::To;
use crate::core::Core;
use crate::session::random_hex;
use crate::{car_system, cover, launcher, module, notices, qr_pocket, usage};

const MAX_WALLPAPER_BYTES: usize = 8 * 1024 * 1024;
const MAX_WRAP_PNG_BYTES: usize = 8 * 1024 * 1024;
const MAX_FONT_BYTES: usize = 32 * 1024 * 1024;
const MIN_FONT_BYTES: usize = 4 * 1024;
const MAX_CHIME_BYTES: usize = 2 * 1024 * 1024;
const MAX_MESH_BYTES: usize = 15 * 1024 * 1024;
const WATCHDOG_WINDOW: Duration = Duration::from_secs(90);
const SLEEP_RELOAD_HOLD: Duration = Duration::from_secs(15);
const DIY_TOKEN_TTL: Duration = Duration::from_secs(15 * 60);

/// Known candidate font paths on Tesla Linux V11/V12 (`QtCar` UI & CJK fallback fonts).
/// Real 2026.x AMD/Intel firmware paths under `/usr/share/fonts/` come first, followed by legacy paths.
const TESLA_UI_FONT_CANDIDATES: &[&str] = &[
    "usr/share/fonts/universal-sans/UniversalSans-Text-330.ttf",
    "usr/share/fonts/universal-sans/UniversalSans-Text-530.ttf",
    "usr/share/fonts/universal-sans/UniversalSans-Text-630.ttf",
    "usr/share/fonts/gotham/Gotham-Book.otf",
    "usr/share/fonts/gotham/Gotham-Medium.otf",
    "usr/share/fonts/gotham/Gotham-Bold.otf",
    "usr/share/fonts/roboto/Roboto-Regular.ttf",
    "usr/share/fonts/roboto/Roboto-Medium.ttf",
    "usr/tesla/UI/assets/fonts/Gotham-Book.otf",
    "usr/tesla/UI/assets/fonts/Gotham-Medium.otf",
    "usr/tesla/UI/assets/fonts/GothamSSm-Book.otf",
    "usr/tesla/UI/assets/fonts/GothamSSm-Medium.otf",
    "usr/tesla/UI/assets/fonts/UniversalSans-Regular.otf",
    "usr/tesla/UI/assets/fonts/UniversalSans-Regular.ttf",
    "usr/tesla/UI/assets/fonts/UniversalSans-Medium.otf",
    "usr/tesla/UI/assets/fonts/UniversalSans-Medium.ttf",
    "usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

const TESLA_CJK_FONT_CANDIDATES: &[&str] = &[
    "usr/share/fonts/noto/NotoSansCJKsc-Regular.otf",
    "usr/share/fonts/noto/NotoSansCJKsc-Medium.otf",
    "usr/tesla/UI/assets/fonts/NotoSansCJKsc-Regular.otf",
    "usr/tesla/UI/assets/fonts/NotoSansCJKsc-Regular.ttf",
    "usr/tesla/UI/assets/fonts/DroidSansFallback.ttf",
    "usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
];

/// Returns true if a TeslaCam / media USB volume is currently mounted for zero-reboot wrap & chime sync.
pub fn usb_ready(system_root: &Path) -> bool {
    usb_root_if_mounted(system_root).is_some()
}

/// Counts how many real OEM UI + CJK font files exist under `system_root` for memory bind-mount overlays.
pub fn count_system_font_targets(system_root: &Path) -> usize {
    TESLA_UI_FONT_CANDIDATES
        .iter()
        .chain(TESLA_CJK_FONT_CANDIDATES.iter())
        .filter(|rel| system_root.join(rel).is_file())
        .count()
}

const MAX_HISTORY_ENTRIES: usize = 8;
const MAX_PRESET_ENTRIES: usize = 12;

/// Format `#RRGGBB` + finish (`gloss` | `metallic` | `matte`) into Tesla QtCar's exact
/// `GUI_paintColorOverride` string (`"<R>,<G>,<B>,<metallic>,<roughness>"`, verified from
/// `ColorizerUtil::PaintColor::toString()` in Tesla 2026.26.200.11 `libQtCarUIFramework.so`).
pub fn format_tesla_paint_override(hex: &str, finish: &str) -> Result<String, String> {
    let raw = hex.trim().strip_prefix('#').ok_or("颜色格式需为 #RRGGBB")?;
    if raw.len() != 6 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("颜色格式需为 #RRGGBB".into());
    }
    let r = u8::from_str_radix(&raw[0..2], 16).map_err(|_| "无效红色通道")?;
    let g = u8::from_str_radix(&raw[2..4], 16).map_err(|_| "无效绿色通道")?;
    let b = u8::from_str_radix(&raw[4..6], 16).map_err(|_| "无效蓝色通道")?;
    let (metallic, roughness) = match finish {
        "gloss" => ("0", "0.08"),
        "matte" => ("0.15", "0.58"),
        _ => ("0.85", "0.22"),
    };
    Ok(format!("{r},{g},{b},{metallic},{roughness}"))
}

/// Check which custom uploaded asset files exist locally on disk (even if not currently active).
pub fn custom_uploads_present(core: &Core) -> Value {
    let dir = custom_dir(core);
    json!({
        "wallpaper": dir.join("wallpaper.img").is_file(),
        "car_wrap": dir.join("custom_wrap.png").is_file(),
        "lock_chime": dir.join("custom_lock_chime.wav").is_file(),
        "font": dir.join("custom_font.otf").is_file(),
    })
}

fn capture_snapshot(s: &crate::state::Settings, now: u64, label: impl Into<String>) -> crate::state::AppearanceRollback {
    crate::state::AppearanceRollback {
        id: random_hex::<6>(),
        saved_at: now,
        label: label.into(),
        theme: s.theme.clone(),
        theme_follows_day_night: s.theme_follows_day_night,
        appearance: s.appearance.clone(),
        power_bar: s.statusbar.power_bar.clone(),
        widgets: s.statusbar.widgets.clone(),
        statusbar_enabled: s.statusbar.enabled,
        statusbar_hidden: s.statusbar.hidden,
        statusbar_style: s.statusbar.style,
        statusbar_position: s.statusbar.position,
        statusbar_offset_x: s.statusbar.offset_x,
        statusbar_compact: s.statusbar.compact,
        statusbar_auto_avoid: s.statusbar.auto_avoid,
        statusbar_hide_in_fullscreen: s.statusbar.hide_in_fullscreen,
        statusbar_hide_when_locked: s.statusbar.hide_when_locked,
        statusbar_show_hud_lv: s.statusbar.show_hud_lv,
        statusbar_show_hud_sys: s.statusbar.show_hud_sys,
        statusbar_long_press_action: s.statusbar.long_press_action.clone(),
    }
}

fn apply_snapshot_to_settings(s: &mut crate::state::Settings, snap: &crate::state::AppearanceRollback) {
    s.theme = snap.theme.clone();
    s.theme_follows_day_night = snap.theme_follows_day_night;
    s.appearance = snap.appearance.clone();
    s.statusbar.power_bar = snap.power_bar.clone();
    s.statusbar.widgets = snap.widgets.clone();
    s.statusbar.enabled = snap.statusbar_enabled;
    s.statusbar.hidden = snap.statusbar_hidden;
    s.statusbar.style = snap.statusbar_style;
    s.statusbar.position = snap.statusbar_position;
    s.statusbar.offset_x = snap.statusbar_offset_x;
    s.statusbar.compact = snap.statusbar_compact;
    s.statusbar.auto_avoid = snap.statusbar_auto_avoid;
    s.statusbar.hide_in_fullscreen = snap.statusbar_hide_in_fullscreen;
    s.statusbar.hide_when_locked = snap.statusbar_hide_when_locked;
    s.statusbar.show_hud_lv = snap.statusbar_show_hud_lv;
    s.statusbar.show_hud_sys = snap.statusbar_show_hud_sys;
    if !snap.statusbar_long_press_action.is_empty() {
        s.statusbar.long_press_action = snap.statusbar_long_press_action.clone();
    }
    s.statusbar.stealth_clean_mode = false;
}

fn push_history_locked(s: &mut crate::state::Settings, now: u64, label: impl Into<String>) {
    let snap = capture_snapshot(s, now, label);
    s.previous_appearance = Some(snap.clone());
    s.appearance_history.insert(0, snap);
    s.appearance_history.truncate(MAX_HISTORY_ENTRIES);
}

/// Snapshot the owner's current theme, layout, wallpaper, car skins, and HUD preset before modifying them,
/// pushing onto the multi-step history stack so the owner can always step back cleanly.
pub fn snapshot_for_undo(core: &Core, label: &str) {
    let now = core.now();
    let _ = core.settings.change(|s| {
        push_history_locked(s, now, label);
    });
}

/// One-tap restore to the most recent snapshot (alias for `restore_history(core, "")`).
pub fn undo_last(core: &Arc<Core>) -> Result<Value, String> {
    restore_history(core, "")
}

/// Sanitize a saved history/preset snapshot against currently installed packages & on-disk custom uploads
/// (lock-free w.r.t. `core.settings`) so restoring an old snapshot after uninstalling a pack or deleting a
/// custom asset never leaves a dangling `font_source` / `theme` that breaks `sync_all()`.
fn sanitize_snapshot_for_core(core: &Core, snap: &mut crate::state::AppearanceRollback) {
    let dir = custom_dir(core);
    let theme_ok = crate::themes::builtin_style_specs().iter().any(|b| b.id == snap.theme)
        || core.apps.manifest(&snap.theme).is_some_and(|m| m.theme.is_some());
    if !theme_ok {
        snap.theme = "theme.hyperos".into();
    }
    let wp = snap.appearance.wallpaper_source.as_str();
    let wp_ok = wp == "theme"
        || (wp == "custom" && dir.join("wallpaper.img").is_file())
        || wp
            .strip_prefix("package:")
            .is_some_and(|id| core.apps.manifest(id).is_some_and(|m| m.appearance.as_ref().and_then(|a| a.wallpaper.as_ref()).is_some()));
    if !wp_ok {
        snap.appearance.wallpaper_source = "theme".into();
    }
    let keep_opt = |src: &mut Option<String>, custom_file: &str, check_pkg: fn(&evpkg_spec::Manifest) -> bool| {
        let ok = match src.as_deref() {
            None => true,
            Some("custom") => dir.join(custom_file).is_file(),
            Some(raw) => {
                let id = raw.strip_prefix("package:").unwrap_or(raw);
                core.apps.manifest(id).is_some_and(|m| check_pkg(&m))
            }
        };
        if !ok {
            *src = None;
        }
    };
    keep_opt(&mut snap.appearance.car_wrap_source, "custom_wrap.png", |m| {
        m.appearance.as_ref().and_then(|a| a.car_wrap.as_ref()).and_then(|w| w.wrap_png.as_ref()).is_some()
    });
    keep_opt(&mut snap.appearance.car_plate_source, "custom_plate.png", |m| {
        m.appearance.as_ref().and_then(|a| a.car_wrap.as_ref()).and_then(|w| w.plate_png.as_ref()).is_some()
    });
    keep_opt(&mut snap.appearance.lock_chime_source, "custom_lock_chime.wav", |m| {
        m.appearance.as_ref().and_then(|a| a.sounds.as_ref()).and_then(|sn| sn.lock_chime.as_ref()).is_some()
    });
    keep_opt(&mut snap.appearance.font_source, "custom_font.otf", |m| {
        m.appearance.as_ref().and_then(|a| a.font.as_ref()).is_some_and(|f| f.ui_font.is_some() || f.cjk_font.is_some())
    });
}

/// Restore any snapshot from `appearance_history` by `id` (or newest when `id` is empty).
pub fn restore_history(core: &Arc<Core>, id: &str) -> Result<Value, String> {
    let target = core.settings.read(|s| {
        if id.is_empty() {
            s.appearance_history
                .first()
                .cloned()
                .or_else(|| s.previous_appearance.clone())
        } else {
            s.appearance_history
                .iter()
                .find(|h| h.id == id)
                .cloned()
                .or_else(|| s.previous_appearance.clone().filter(|p| p.id == id))
        }
    });
    let mut prev = target.ok_or("没有找到对应的历史外观快照")?;
    sanitize_snapshot_for_core(core, &mut prev);
    let now = core.now();
    let prev_label = if prev.label.is_empty() { "历史版本".to_owned() } else { prev.label.clone() };
    core.settings
        .change(|s| {
            push_history_locked(s, now, "恢复历史快照前");
            apply_snapshot_to_settings(s, &prev);
        })
        .map_err(|e| format!("恢复历史快照失败：{e}"))?;
    let st = sync_all(core)?;
    let c = core.clone();
    let _ = launcher::reconcile(&c);
    core.statusbar.notify();
    notify_theme_and_state(core);
    core.audit("evuios", None, "system", &format!("恢复历史外观快照（{prev_label}）"));
    Ok(json!({
        "restored_label": prev_label,
        "requires_reload": st.reload_needed,
        "usb_ready": usb_ready(&core.cfg.system_root),
    }))
}

fn apply_draft_to_settings(
    core: &Core,
    s: &mut crate::state::Settings,
    draft: &Value,
) -> Result<(Vec<&'static str>, bool, bool, bool), String> {
    use crate::state::{StatusBarAnchor, StatusBarStyle};
    let mut changed: Vec<&'static str> = Vec::new();
    let mut wrap_changed = false;
    let mut chime_changed = false;
    let mut font_changed = false;

    if let Some(tid) = draft["theme"].as_str() {
        let tid = tid.trim();
        let valid_theme = crate::themes::builtin_style_specs().iter().any(|b| b.id == tid)
            || core.apps.manifest(tid).is_some_and(|m| m.theme.is_some());
        if !valid_theme {
            return Err(format!("所选配色主题“{tid}”未安装"));
        }
        if s.theme != tid {
            s.theme = tid.to_owned();
            changed.push("配色方案");
        }
    }
    if let Some(follow) = draft["theme_follows_day_night"].as_bool()
        && s.theme_follows_day_night != follow
    {
        s.theme_follows_day_night = follow;
        changed.push("昼夜跟随");
    }
    if let Some(ul) = draft["ui_layout"].as_str()
        && matches!(ul, "cockpit" | "zen" | "rail")
        && s.appearance.ui_layout != ul
    {
        s.appearance.ui_layout = ul.to_owned();
        changed.push("座舱布局");
    }
    if let Some(cols) = draft["grid_columns"].as_u64() {
        let c = cols.clamp(4, 6) as u8;
        if s.appearance.grid_columns != c {
            s.appearance.grid_columns = c;
            if !changed.contains(&"座舱布局") {
                changed.push("座舱布局");
            }
        }
    }
    if let Some(ws) = draft["wallpaper_source"].as_str() {
        let ws = ws.trim();
        let valid_ws = ws == "theme"
            || (ws == "custom" && custom_dir(core).join("wallpaper.img").is_file())
            || ws.strip_prefix("package:").is_some_and(|id| {
                evpkg_spec::is_valid_app_id(id)
                    && core.apps.manifest(id).is_some_and(|m| m.appearance.as_ref().and_then(|a| a.wallpaper.as_ref()).is_some())
            });
        if valid_ws && s.appearance.wallpaper_source != ws {
            s.appearance.wallpaper_source = ws.to_owned();
            changed.push("桌面壁纸");
        }
    }
    if let Some(dim) = draft["dim_percent"].as_u64() {
        let d = dim.min(90) as u8;
        if s.appearance.dim_percent != d {
            s.appearance.dim_percent = d;
            if !changed.contains(&"桌面壁纸") {
                changed.push("桌面壁纸");
            }
        }
    }
    if let Some(v) = draft.get("accent_override") {
        let next = if v.is_null() || v.as_str() == Some("") {
            None
        } else if let Some(hex) = v.as_str()
            && hex.len() == 7
            && hex.starts_with('#')
            && hex.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
        {
            Some(hex.to_ascii_lowercase())
        } else {
            s.appearance.accent_override.clone()
        };
        if s.appearance.accent_override != next {
            s.appearance.accent_override = next;
            if !changed.contains(&"配色方案") {
                changed.push("配色方案");
            }
        }
    }
    if let Some(op) = draft["card_opacity_percent"].as_u64() {
        let o = op.clamp(55, 100) as u8;
        if s.appearance.card_opacity_percent != o {
            s.appearance.card_opacity_percent = o;
            if !changed.contains(&"桌面壁纸") {
                changed.push("桌面壁纸");
            }
        }
    }
    if let Some(rp) = draft["radius_preset"].as_str()
        && matches!(rp, "theme" | "sharp" | "tesla" | "pill")
        && s.appearance.radius_preset != rp
    {
        s.appearance.radius_preset = rp.to_owned();
        if !changed.contains(&"座舱布局") {
            changed.push("座舱布局");
        }
    }
    if let Some(fs) = draft["ui_font_scale"].as_u64() {
        let clamped = match fs {
            0..=95 => 92u8,
            96..=106 => 100u8,
            107..=118 => 112u8,
            _ => 125u8,
        };
        if s.appearance.ui_font_scale != clamped {
            s.appearance.ui_font_scale = clamped;
            if !changed.contains(&"界面字体与字号") {
                changed.push("界面字体与字号");
            }
        }
    }
    if let Some(ff) = draft["ui_font_family"].as_str() {
        let valid_ff = matches!(ff, "system" | "rounded" | "serif" | "mono")
            || (ff == "custom" && custom_dir(core).join("custom_font.otf").is_file())
            || ff.strip_prefix("package:").is_some_and(|id| {
                evpkg_spec::is_valid_app_id(id)
                    && core
                        .apps
                        .manifest(id)
                        .is_some_and(|m| m.appearance.as_ref().and_then(|a| a.font.as_ref()).is_some())
            });
        if valid_ff && s.appearance.ui_font_family != ff {
            s.appearance.ui_font_family = ff.to_owned();
            if !changed.contains(&"界面字体与字号") {
                changed.push("界面字体与字号");
            }
        }
    }
    if let Some(ss) = draft.get("screensaver").and_then(Value::as_object) {
        let prev_ss = s.appearance.screensaver.clone();
        if let Some(en) = ss.get("enabled").and_then(Value::as_bool) {
            s.appearance.screensaver.enabled = en;
        }
        if let Some(st) = ss.get("style").and_then(Value::as_str)
            && matches!(st, "minimal_clock" | "energy_gauge" | "car_stage")
        {
            s.appearance.screensaver.style = st.to_owned();
        }
        if let Some(mins) = ss.get("auto_idle_minutes").and_then(Value::as_u64) {
            s.appearance.screensaver.auto_idle_minutes = mins.min(60) as u8;
        }
        if let Some(chg) = ss.get("auto_when_charging").and_then(Value::as_bool) {
            s.appearance.screensaver.auto_when_charging = chg;
        }
        if s.appearance.screensaver != prev_ss {
            changed.push("驻车屏保");
        }
    }
    if let Some(pol) = draft["reload_policy"].as_str()
        && matches!(pol, "confirm_immediate" | "defer_until_sleep")
        && s.appearance.reload_policy != pol
    {
        s.appearance.reload_policy = pol.to_owned();
        changed.push("字体重载策略");
    }

    let dir = custom_dir(core);
    let parse_opt_slot = |v: &Value, custom_file: &str, check_pkg: fn(&evpkg_spec::Manifest) -> bool| -> Option<Option<String>> {
        if v.is_null() || v.as_str() == Some("") {
            return Some(None);
        }
        let raw = v.as_str()?.trim();
        if raw == "custom" {
            return dir.join(custom_file).is_file().then(|| Some("custom".to_owned()));
        }
        let pkg = raw.strip_prefix("package:").unwrap_or(raw);
        if evpkg_spec::is_valid_app_id(pkg) && core.apps.manifest(pkg).is_some_and(|m| check_pkg(&m)) {
            return Some(Some(pkg.to_owned()));
        }
        None
    };

    if let Some(v) = draft.get("car_wrap_source")
        && let Some(next) = parse_opt_slot(v, "custom_wrap.png", |m| {
            m.appearance.as_ref().and_then(|a| a.car_wrap.as_ref()).and_then(|w| w.wrap_png.as_ref()).is_some()
        })
        && s.appearance.car_wrap_source != next
    {
        s.appearance.car_wrap_source = next;
        wrap_changed = true;
        changed.push("原车涂装车衣");
    }
    if let Some(v) = draft.get("lock_chime_source")
        && let Some(next) = parse_opt_slot(v, "custom_lock_chime.wav", |m| {
            m.appearance.as_ref().and_then(|a| a.sounds.as_ref()).and_then(|sn| sn.lock_chime.as_ref()).is_some()
        })
        && s.appearance.lock_chime_source != next
    {
        s.appearance.lock_chime_source = next;
        chime_changed = true;
        changed.push("原车锁车音效");
    }
    if let Some(v) = draft.get("font_source")
        && let Some(next) = parse_opt_slot(v, "custom_font.otf", |m| {
            m.appearance.as_ref().and_then(|a| a.font.as_ref()).is_some_and(|f| f.ui_font.is_some() || f.cjk_font.is_some())
        })
        && s.appearance.font_source != next
    {
        s.appearance.font_source = next;
        font_changed = true;
        changed.push("原车全局字体");
    }

    if let Some(sb) = draft.get("statusbar").and_then(Value::as_object) {
        let prev_sb = s.statusbar.clone();
        if let Some(v) = sb.get("enabled").and_then(Value::as_bool) {
            s.statusbar.enabled = v;
        }
        if let Some(v) = sb.get("hidden").and_then(Value::as_bool) {
            s.statusbar.hidden = v;
        }
        if let Some(st) = sb.get("style").and_then(Value::as_str) {
            s.statusbar.style = match st {
                "glass" => StatusBarStyle::Glass,
                "pill" => StatusBarStyle::Pill,
                _ => StatusBarStyle::Native,
            };
        }
        if let Some(pos) = sb.get("position").and_then(Value::as_str) {
            s.statusbar.position = match pos {
                "left" => StatusBarAnchor::Left,
                "center" => StatusBarAnchor::Center,
                "right" => StatusBarAnchor::Right,
                _ => StatusBarAnchor::Auto,
            };
        }
        if let Some(ox) = sb.get("offset_x").and_then(Value::as_i64) {
            s.statusbar.offset_x = ox.clamp(-360, 360) as i16;
        }
        if let Some(v) = sb.get("compact").and_then(Value::as_bool) {
            s.statusbar.compact = v;
        }
        if let Some(v) = sb.get("auto_avoid").and_then(Value::as_bool) {
            s.statusbar.auto_avoid = v;
        }
        if let Some(v) = sb.get("hide_in_fullscreen").and_then(Value::as_bool) {
            s.statusbar.hide_in_fullscreen = v;
        }
        if let Some(v) = sb.get("hide_when_locked").and_then(Value::as_bool) {
            s.statusbar.hide_when_locked = v;
        }
        if let Some(v) = sb.get("show_hud_lv").and_then(Value::as_bool) {
            s.statusbar.show_hud_lv = v;
        }
        if let Some(v) = sb.get("show_hud_sys").and_then(Value::as_bool) {
            s.statusbar.show_hud_sys = v;
        }
        if let Some(lp) = sb.get("long_press_action").and_then(Value::as_str)
            && matches!(lp, "open_home" | "open_sentry" | "toggle_hidden")
        {
            s.statusbar.long_press_action = lp.to_owned();
        }
        if let Some(pb) = sb.get("power_bar").and_then(Value::as_object) {
            if let Some(v) = pb.get("enabled").and_then(Value::as_bool) {
                s.statusbar.power_bar.enabled = v;
            }
            if let Some(px) = pb.get("height_px").and_then(Value::as_u64) {
                s.statusbar.power_bar.height_px = px.clamp(2, 6) as u8;
            }
            if let Some(pos) = pb.get("position").and_then(Value::as_str)
                && matches!(pos, "top_edge" | "below_bar")
            {
                s.statusbar.power_bar.position = pos.to_owned();
            }
            if let Some(v) = pb.get("show_charge_pulse").and_then(Value::as_bool) {
                s.statusbar.power_bar.show_charge_pulse = v;
            }
        }
        if let Some(arr) = sb.get("widgets").and_then(Value::as_array) {
            for item in arr {
                let Some(id) = item["id"].as_str() else { continue };
                if let Some(slot) = s.statusbar.widgets.iter_mut().find(|w| w.id == id) {
                    if let Some(en) = item["enabled"].as_bool() {
                        slot.enabled = en;
                    }
                    if let Some(anc) = item["anchor"].as_str()
                        && matches!(anc, "bottom_right" | "top_right" | "bottom_left")
                    {
                        slot.anchor = anc.to_owned();
                    }
                }
            }
        }
        if s.statusbar != prev_sb {
            changed.push("原车顶栏与微卡");
        }
    }

    Ok((changed, wrap_changed, chime_changed, font_changed))
}

/// Atomically commit a full staged draft from the Theme Store mixer, recording one clean history snapshot
/// and returning an honest per-item delivery receipt (`instant`, `usb_synced`, `usb_missing`, `requires_reload`).
pub fn commit_draft(core: &Arc<Core>, draft: &Value, label: Option<&str>) -> Result<Value, String> {
    let now = core.now();
    let mut probe = core.settings.get();
    let (changed, wrap_changed, chime_changed, font_changed) = apply_draft_to_settings(core, &mut probe, draft)?;
    if changed.is_empty() {
        return Ok(json!({
            "changed": [],
            "instant": [],
            "usb_synced": [],
            "usb_missing": false,
            "requires_reload": false,
            "reload_policy": probe.appearance.reload_policy,
        }));
    }
    let snap_label = label
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("修改{}前", changed.join("·")));
    // Validate and stage on a clone before touching settings, so an error never leaves a dirty history entry.
    let mut staged_err = None;
    let mut applied_now = false;
    core.settings
        .change(|s| {
            let mut trial = s.clone();
            if let Err(e) = apply_draft_to_settings(core, &mut trial, draft) {
                staged_err = Some(e);
                return;
            }
            push_history_locked(s, now, &snap_label);
            let hist = s.appearance_history.clone();
            let prev = s.previous_appearance.clone();
            *s = trial;
            s.appearance_history = hist;
            s.previous_appearance = prev;
            s.statusbar.stealth_clean_mode = false;
            applied_now = true;
        })
        .map_err(|e| format!("保存主题草稿失败：{e}"))?;
    if let Some(e) = staged_err {
        return Err(e);
    }
    let _ = applied_now;
    let st = sync_all(core)?;
    let usb_ok = usb_ready(&core.cfg.system_root);
    let mut instant = Vec::new();
    let mut usb_synced = Vec::new();
    let mut usb_missing = false;
    for &item in &changed {
        match item {
            "原车涂装车衣" => {
                let active = core.settings.read(|s| s.appearance.car_wrap_source.is_some());
                if !active {
                    instant.push("已移除自定义涂装车衣".to_owned());
                } else if usb_ok {
                    usb_synced.push("涂装车衣已写入 U 盘 /Wraps/EvuiOS_Custom.png（前往原车「玩具箱 → 涂装车间」选用）".to_owned());
                } else {
                    usb_missing = true;
                    usb_synced.push("涂装车衣已保存，暂未检测到记录仪 U 盘（插盘后将自动同步）".to_owned());
                }
            }
            "原车锁车音效" => {
                let active = core.settings.read(|s| s.appearance.lock_chime_source.is_some());
                if !active {
                    instant.push("已恢复原版锁车音效".to_owned());
                } else if usb_ok {
                    usb_synced.push("锁车音效已同步至 U 盘 LockChime.wav（已备份原音，锁车即刻生效）".to_owned());
                } else {
                    usb_missing = true;
                    usb_synced.push("锁车音效已保存，暂未检测到记录仪 U 盘（插盘后将自动同步）".to_owned());
                }
            }
            "原车全局字体" => {}
            other => instant.push(other.to_owned()),
        }
    }
    let requires_reload = font_changed && st.reload_needed;
    core.statusbar.notify();
    notify_theme_and_state(core);
    core.audit("evuios", None, "system", &format!("应用了主题商店配置（{}）", changed.join("、")));
    let _ = (wrap_changed, chime_changed);
    Ok(json!({
        "changed": changed,
        "instant": instant,
        "usb_synced": usb_synced,
        "usb_missing": usb_missing,
        "requires_reload": requires_reload,
        "reload_policy": core.settings.read(|s| s.appearance.reload_policy.clone()),
    }))
}

/// Granular reset (`desktop` | `hud` | `car_skin` | `factory_all`) with automatic history snapshot so even reset is undoable!
pub fn reset_scope(core: &Arc<Core>, scope: &str) -> Result<Value, String> {
    let now = core.now();
    let (label, msg) = match scope {
        "desktop" => ("还原桌面外观前", "已将桌面配色、布局与壁纸恢复为出厂默认"),
        "hud" => ("还原顶栏与微卡前", "已将原车顶栏、能量条与悬浮微卡恢复为默认"),
        "car_skin" => ("还原原车换肤前", "已将车衣、锁车音效与全局字体恢复为原厂"),
        "factory_all" => ("恢复出厂初始状态前", "已全部恢复为 EvuiOS 出厂初始外观（已下载主题包保留）"),
        _ => return Err(format!("不支持的还原范围 '{scope}'")),
    };
    core.settings
        .change(|s| {
            push_history_locked(s, now, label);
            s.statusbar.stealth_clean_mode = false;
            if matches!(scope, "desktop" | "factory_all") {
                s.theme = "theme.hyperos".into();
                s.theme_follows_day_night = false;
                s.appearance.wallpaper_source = "theme".into();
                s.appearance.dim_percent = 45;
                s.appearance.accent_override = None;
                s.appearance.card_opacity_percent = 100;
                s.appearance.radius_preset = "theme".into();
                s.appearance.ui_font_scale = 100;
                s.appearance.ui_font_family = "system".into();
                s.appearance.ui_layout = "cockpit".into();
                s.appearance.grid_columns = 5;
                s.appearance.screensaver = crate::state::ScreensaverConfig::default();
            }
            if matches!(scope, "hud" | "factory_all") {
                s.statusbar = crate::state::StatusBarConfig::default();
            }
            if matches!(scope, "car_skin" | "factory_all") {
                s.appearance.car_wrap_source = None;
                s.appearance.car_plate_source = None;
                s.appearance.car_model_source = None;
                s.appearance.font_source = None;
                s.appearance.lock_chime_source = None;
                s.appearance.pending_sleep_reload = false;
                s.appearance.ui_tweaks.clear();
            }
        })
        .map_err(|e| format!("还原默认配置失败：{e}"))?;
    let st = sync_all(core)?;
    core.statusbar.notify();
    notify_theme_and_state(core);
    core.audit("evuios", None, "system", msg);
    Ok(json!({
        "scope": scope,
        "message": msg,
        "requires_reload": st.reload_needed,
    }))
}

/// Save either current live state or a staged draft into the owner's named presets list.
pub fn save_preset(core: &Arc<Core>, name: &str, draft: Option<&Value>) -> Result<Value, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 24 {
        return Err("方案名称需为 1 到 24 个字符".into());
    }
    let mut base = core.settings.get();
    if let Some(d) = draft {
        let _ = apply_draft_to_settings(core, &mut base, d)?;
    }
    let now = core.now();
    let snap = capture_snapshot(&base, now, trimmed);
    let mut saved_id = random_hex::<6>();
    core.settings
        .change(|s| {
            if let Some(existing) = s.appearance_presets.iter_mut().find(|p| p.name == trimmed) {
                existing.created_at = now;
                existing.snapshot = snap.clone();
                saved_id = existing.id.clone();
            } else {
                s.appearance_presets.insert(
                    0,
                    crate::state::AppearancePreset {
                        id: saved_id.clone(),
                        name: trimmed.to_owned(),
                        created_at: now,
                        snapshot: snap.clone(),
                    },
                );
                s.appearance_presets.truncate(MAX_PRESET_ENTRIES);
            }
        })
        .map_err(|e| format!("保存方案失败：{e}"))?;
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({"id": saved_id, "name": trimmed}))
}

pub fn apply_preset(core: &Arc<Core>, id: &str) -> Result<Value, String> {
    let mut preset = core
        .settings
        .read(|s| s.appearance_presets.iter().find(|p| p.id == id).cloned())
        .ok_or("找不到该收藏方案")?;
    sanitize_snapshot_for_core(core, &mut preset.snapshot);
    let now = core.now();
    core.settings
        .change(|s| {
            push_history_locked(s, now, format!("切换至「{}」前", preset.name));
            apply_snapshot_to_settings(s, &preset.snapshot);
        })
        .map_err(|e| format!("应用方案失败：{e}"))?;
    let st = sync_all(core)?;
    core.statusbar.notify();
    notify_theme_and_state(core);
    core.audit("evuios", None, "system", &format!("应用了自存外观方案「{}」", preset.name));
    Ok(json!({
        "name": preset.name,
        "requires_reload": st.reload_needed,
        "usb_ready": usb_ready(&core.cfg.system_root),
    }))
}

pub fn delete_preset(core: &Core, id: &str) -> Result<Value, String> {
    core.settings
        .change(|s| {
            s.appearance_presets.retain(|p| p.id != id);
        })
        .map_err(|e| format!("删除方案失败：{e}"))?;
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({"ok": true}))
}

/// Safe non-critical `QtCar` `UIMarkup` decorative views offered in the layout laboratory.
/// Safety-critical views (`speed`, `gear`, `telltale`, `alert`, `takeOver`, `camera`, `blindSpot`, `autopilot`)
/// are hardcoded-blocked in both Rust and C++ (`evuios_hub_view.cpp`).
pub const SAFE_TWEAKABLE_VIEWS: &[(&str, &str, &str)] = &[
    ("PassengerSeatTempBadge", "副驾空调温度角标", "驻车或单人驾驶时隐藏副驾顶栏/底栏多余温度提示"),
    ("MediaMiniAlbumArt", "迷你媒体封面装饰框", "精简媒体小卡封面边框，留出更清爽的地图视野"),
    ("MapAttributionWatermark", "地图角落图商水印条", "隐藏地图右下角静态图商版权小字"),
    ("ShowroomPromoBanner", "展厅与试用推广横幅", "隐藏车机控制页内的功能推广提示条"),
];

pub fn is_protected_view_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    const FORBIDDEN: &[&str] = &[
        "speed",
        "gear",
        "drivestate",
        "prnd",
        "telltale",
        "alert",
        "warning",
        "takeover",
        "camera",
        "blindspot",
        "reverse",
        "autopilot",
        "airbag",
        "brake",
        "fcw",
        "evuioshub",
    ];
    FORBIDDEN.iter().any(|bad| lower.contains(bad))
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SkinStatus {
    pub mounted: bool,
    pub covered_files: Vec<String>,
    pub hot_wrap_staged: bool,
    pub hot_chime_staged: bool,
    pub reload_needed: bool,
    pub watchdog_armed: bool,
    pub watchdog_tripped_reason: Option<String>,
    pub last_reload_at: Option<u64>,
    pub last_error: Option<String>,
}

struct DiyTokenEntry {
    token: String,
    expires_at: Instant,
}

struct PendingPhoneAsset {
    slot: String,
    bytes: Vec<u8>,
    created_at: u64,
    staged_at: Instant,
}

#[derive(Default)]
struct WatchdogInner {
    status: SkinStatus,
    current_font_sig: Option<String>,
    last_reloaded_font_sig: Option<String>,
    armed_until: Option<Instant>,
    armed_owner: String,
    intentional_reload_until: Option<Instant>,
    last_qtcar_pid: Option<u32>,
    unexpected_restarts: Vec<Instant>,
    diy_tokens: Vec<DiyTokenEntry>,
    pending_phone: Option<PendingPhoneAsset>,
}

#[derive(Default)]
pub struct CarSkinManager {
    op_lock: Mutex<()>,
    inner: Mutex<WatchdogInner>,
}

impl CarSkinManager {
    pub fn status(&self) -> SkinStatus {
        let mut g = self.inner.lock().unwrap();
        let armed = g.armed_until.is_some_and(|t| Instant::now() < t);
        if !armed {
            g.armed_until = None;
        }
        g.status.watchdog_armed = armed;
        g.status.clone()
    }

    pub fn arm_watchdog(&self, owner: &str) {
        let mut g = self.inner.lock().unwrap();
        g.armed_until = Some(Instant::now() + WATCHDOG_WINDOW);
        g.armed_owner = owner.to_owned();
        g.unexpected_restarts.clear();
        g.status.watchdog_armed = true;
    }

    pub fn note_intentional_reload(&self, now_epoch: u64) {
        let mut g = self.inner.lock().unwrap();
        g.intentional_reload_until = Some(Instant::now() + Duration::from_secs(18));
        g.last_qtcar_pid = None;
        g.last_reloaded_font_sig = g.current_font_sig.clone();
        g.status.reload_needed = false;
        g.status.last_reload_at = Some(now_epoch);
    }

    pub fn mint_diy_token(&self, _slot: &str) -> String {
        let now = Instant::now();
        let tok = random_hex::<24>();
        let mut g = self.inner.lock().unwrap();
        g.diy_tokens.retain(|e| now < e.expires_at);
        if g.diy_tokens.len() >= 16 {
            g.diy_tokens.remove(0);
        }
        g.diy_tokens.push(DiyTokenEntry {
            token: tok.clone(),
            expires_at: now + DIY_TOKEN_TTL,
        });
        tok
    }

    pub fn verify_diy_token(&self, provided: &str, slot: &str) -> bool {
        if provided.is_empty()
            || !matches!(slot, "wallpaper" | "car_wrap" | "car_plate" | "lock_chime" | "font")
        {
            return false;
        }
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap();
        g.diy_tokens.retain(|e| now < e.expires_at);
        g.diy_tokens
            .iter()
            .any(|e| qr_pocket::verify_pocket_token(&e.token, provided))
    }

    pub fn pending_phone_view(&self) -> Option<Value> {
        let mut g = self.inner.lock().unwrap();
        if g.pending_phone
            .as_ref()
            .is_some_and(|p| p.staged_at.elapsed() >= DIY_TOKEN_TTL)
        {
            g.pending_phone = None;
        }
        let p = g.pending_phone.as_ref()?;
        Some(json!({
            "slot": p.slot,
            "bytes": p.bytes.len(),
            "created_at": p.created_at,
        }))
    }
}

// ---------------------------------------------------------------- binary asset validators

pub fn validate_wallpaper_bytes(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.len() < 32 {
        return Err("图片内容过短或已损坏".into());
    }
    if bytes.len() > MAX_WALLPAPER_BYTES {
        return Err("壁纸图片不能超过 8 MB".into());
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let _ = validate_png_bytes(bytes, MAX_WALLPAPER_BYTES, 4096)?;
        Ok("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Ok("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Ok("image/webp")
    } else {
        Err("仅支持 PNG、JPEG 或 WebP 格式图片".into())
    }
}

pub fn validate_png_bytes(bytes: &[u8], max_bytes: usize, max_dim: u32) -> Result<(u32, u32), String> {
    if bytes.len() < 33 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("不是有效的 PNG 图片".into());
    }
    if bytes.len() > max_bytes {
        return Err(format!("PNG 图片超过 {} MB 上限", max_bytes >> 20));
    }
    let chunk_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if chunk_len != 13 || &bytes[12..16] != b"IHDR" {
        return Err("PNG 缺少合法的 IHDR 图像头".into());
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let depth = bytes[24];
    let color = bytes[25];
    if !(16..=max_dim).contains(&w) || !(16..=max_dim).contains(&h) {
        return Err(format!("PNG 尺寸 {w}×{h} 超出允许范围（16～{max_dim} px）"));
    }
    if !matches!(depth, 1 | 2 | 4 | 8 | 16) || !matches!(color, 0 | 2 | 3 | 4 | 6) {
        return Err("PNG 色彩通道格式不受支持".into());
    }
    Ok((w, h))
}

/// Strict OpenType / TrueType / TTC binary table validator so malformed font files can never crash `QtCar`.
pub fn validate_opentype_font(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() < MIN_FONT_BYTES {
        return Err("字体文件过小（不足 4 KB），不是完整的车机界面字体".into());
    }
    if bytes.len() > MAX_FONT_BYTES {
        return Err("字体文件超过 32 MB 上限".into());
    }
    let sfnt_offset = if bytes.starts_with(b"ttcf") {
        if bytes.len() < 16 {
            return Err("TTC 字体集合头不完整".into());
        }
        let count = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if count == 0 || count > 64 {
            return Err("TTC 字体集合数量异常".into());
        }
        let off = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        if off + 12 > bytes.len() {
            return Err("TTC 字体偏移越界".into());
        }
        off
    } else {
        0
    };
    let head = &bytes[sfnt_offset..];
    if head.len() < 12 {
        return Err("字体表头不完整".into());
    }
    let magic = &head[..4];
    let kind = if magic == [0x00, 0x01, 0x00, 0x00] || magic == b"true" {
        "TrueType"
    } else if magic == b"OTTO" {
        "OpenType CFF"
    } else {
        return Err("不支持的字体格式（仅支持标准 .ttf / .otf / .ttc 字体）".into());
    };
    let num_tables = u16::from_be_bytes([head[4], head[5]]) as usize;
    if !(4..=128).contains(&num_tables) || head.len() < 12 + num_tables * 16 {
        return Err("字体内部表目录损坏".into());
    }
    let mut tags = BTreeSet::new();
    for i in 0..num_tables {
        let rec = &head[12 + i * 16..12 + (i + 1) * 16];
        let tag = std::str::from_utf8(&rec[..4]).unwrap_or("");
        let offset = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        if offset.saturating_add(len) > bytes.len() {
            return Err(format!("字体表 '{tag}' 偏移超出文件末尾，文件可能已截断"));
        }
        tags.insert(tag.to_owned());
    }
    for req in ["head", "cmap", "maxp"] {
        if !tags.contains(req) {
            return Err(format!("字体缺少必需表 '{req}'"));
        }
    }
    if !(tags.contains("glyf") || tags.contains("CFF ") || tags.contains("CFF2")) {
        return Err("字体缺少字形轮廓数据（glyf / CFF）".into());
    }
    Ok(kind.into())
}

/// Inspect the font's OpenType `cmap` table (Format 4 or Format 12) to check whether it actually
/// contains Chinese glyphs (`中`, `文`, `车`, `电`). Prevents Latin-only custom fonts from being
/// bind-mounted over Tesla's CJK fallback fonts and turning Chinese UI labels into `□□□` tofu.
pub fn font_supports_cjk(bytes: &[u8]) -> bool {
    let sfnt_offset = if bytes.starts_with(b"ttcf") && bytes.len() >= 16 {
        u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize
    } else {
        0
    };
    let Some(head) = bytes.get(sfnt_offset..) else { return false };
    if head.len() < 12 {
        return false;
    }
    let num_tables = u16::from_be_bytes([head[4], head[5]]) as usize;
    if num_tables > 128 || head.len() < 12 + num_tables * 16 {
        return false;
    }
    let mut cmap_slice: Option<&[u8]> = None;
    for i in 0..num_tables {
        let rec = &head[12 + i * 16..12 + (i + 1) * 16];
        if &rec[..4] == b"cmap" {
            let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
            let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
            cmap_slice = bytes.get(off..off.saturating_add(len));
            break;
        }
    }
    let Some(cmap) = cmap_slice.filter(|c| c.len() >= 4) else { return false };
    let num_sub = (u16::from_be_bytes([cmap[2], cmap[3]]) as usize).min(64);
    if cmap.len() < 4 + num_sub * 8 {
        return false;
    }
    const PROBES: [u32; 4] = [0x4E2D, 0x6587, 0x8F66, 0x7535]; // 中 文 车 电
    for i in 0..num_sub {
        let rec = &cmap[4 + i * 8..4 + (i + 1) * 8];
        let pid = u16::from_be_bytes([rec[0], rec[1]]);
        let eid = u16::from_be_bytes([rec[2], rec[3]]);
        if !matches!((pid, eid), (0, _) | (3, 1 | 10)) {
            continue;
        }
        let sub_off = u32::from_be_bytes([rec[4], rec[5], rec[6], rec[7]]) as usize;
        let Some(sub) = cmap.get(sub_off..) else { continue };
        if sub.len() < 4 {
            continue;
        }
        let fmt = u16::from_be_bytes([sub[0], sub[1]]);
        if fmt == 12 && sub.len() >= 16 {
            let n_groups = (u32::from_be_bytes([sub[12], sub[13], sub[14], sub[15]]) as usize).min((sub.len() - 16) / 12);
            let has_cp = |cp: u32| -> bool {
                for g in 0..n_groups {
                    let b = &sub[16 + g * 12..16 + (g + 1) * 12];
                    let start = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                    let end = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
                    let gid = u32::from_be_bytes([b[8], b[9], b[10], b[11]]);
                    if cp < start {
                        return false;
                    }
                    if cp <= end {
                        return gid.wrapping_add(cp - start) != 0;
                    }
                }
                false
            };
            if PROBES.into_iter().all(has_cp) {
                return true;
            }
        } else if fmt == 4 && sub.len() >= 16 {
            let seg_x2 = u16::from_be_bytes([sub[6], sub[7]]) as usize;
            let seg_count = seg_x2 / 2;
            let need_len = 16usize.saturating_add(seg_count.saturating_mul(8));
            if seg_count == 0 || !seg_x2.is_multiple_of(2) || sub.len() < need_len {
                continue;
            }
            let end_off = 14;
            let start_off = 16 + seg_x2;
            let delta_off = start_off + seg_x2;
            let range_off = delta_off + seg_x2;
            let has_cp = |cp: u32| -> bool {
                let cp16 = cp as u16;
                for s in 0..seg_count {
                    let end_c = u16::from_be_bytes([sub[end_off + s * 2], sub[end_off + s * 2 + 1]]);
                    if cp16 > end_c {
                        continue;
                    }
                    let start_c = u16::from_be_bytes([sub[start_off + s * 2], sub[start_off + s * 2 + 1]]);
                    if cp16 < start_c {
                        return false;
                    }
                    let id_delta = u16::from_be_bytes([sub[delta_off + s * 2], sub[delta_off + s * 2 + 1]]);
                    let id_range = u16::from_be_bytes([sub[range_off + s * 2], sub[range_off + s * 2 + 1]]) as usize;
                    if id_range == 0 {
                        return cp16.wrapping_add(id_delta) != 0;
                    }
                    let idx_off = range_off + s * 2 + id_range + ((cp16 - start_c) as usize) * 2;
                    let Some(gbytes) = sub.get(idx_off..idx_off + 2) else { return false };
                    let raw_gid = u16::from_be_bytes([gbytes[0], gbytes[1]]);
                    return raw_gid != 0 && raw_gid.wrapping_add(id_delta) != 0;
                }
                false
            };
            if PROBES.into_iter().all(has_cp) {
                return true;
            }
        }
    }
    false
}

/// Validate Tesla Boombox-compatible RIFF WAVE lock chime (`<= 2 MB`, `<= 12s`).
pub fn validate_wav_chime(bytes: &[u8]) -> Result<u32, String> {
    if bytes.len() < 44 {
        return Err("WAV 音频文件过短".into());
    }
    if bytes.len() > MAX_CHIME_BYTES {
        return Err("锁车音效不能超过 2 MB（建议 2～5 秒短音效）".into());
    }
    if &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("锁车音效必须是标准 RIFF WAVE (.wav) 格式".into());
    }
    let mut pos = 12usize;
    let mut byte_rate: Option<u32> = None;
    let mut data_bytes: Option<u32> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let sz = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        pos += 8;
        if pos + sz > bytes.len() {
            break;
        }
        if id == b"fmt " && sz >= 16 {
            let fmt_tag = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
            let channels = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
            let sample_rate = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]);
            let br = u32::from_le_bytes([bytes[pos + 8], bytes[pos + 9], bytes[pos + 10], bytes[pos + 11]]);
            if !matches!(fmt_tag, 1 | 3) {
                return Err("锁车音需为无压缩 PCM 或 IEEE Float WAV 编码".into());
            }
            if !(1..=2).contains(&channels) || !(8000..=96000).contains(&sample_rate) || br == 0 {
                return Err("锁车音采样率或声道参数超出车机支持范围".into());
            }
            byte_rate = Some(br);
        } else if id == b"data" {
            data_bytes = Some(sz as u32);
        }
        pos += sz + (sz % 2);
    }
    let (Some(br), Some(db)) = (byte_rate, data_bytes) else {
        return Err("WAV 文件缺少完整的 fmt 或 data 音频块".into());
    };
    let duration_ms = ((u64::from(db) * 1000) / u64::from(br.max(1))) as u32;
    if duration_ms > 12_000 {
        return Err("锁车音时长超过 12 秒，请截取 12 秒以内的片段".into());
    }
    Ok(duration_ms.max(100))
}

pub fn validate_car_mesh(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.len() < 20 {
        return Err("3D 车模文件过短".into());
    }
    if bytes.len() > MAX_MESH_BYTES {
        return Err("3D 车模文件超过 15 MB 上限".into());
    }
    if bytes.starts_with(b"glTF") {
        let ver = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let total = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        if ver != 2 || total > bytes.len() {
            return Err("glTF 2.0 (.glb) 二进制头校验未通过".into());
        }
        Ok("model/gltf-binary")
    } else if bytes.starts_with(b"RSRC") || bytes.starts_with(b"RSCC") {
        Ok("application/x-godot-mesh")
    } else {
        Err("仅支持标准 glTF 2.0 (.glb) 或 Godot (.mesh) 静态车模网格".into())
    }
}

// ---------------------------------------------------------------- paths & asset storage

pub fn custom_dir(core: &Core) -> PathBuf {
    core.cfg.store_root.join("state/appearance")
}

pub fn custom_drawer_icon_path(core: &Core, app_id: &str) -> PathBuf {
    custom_dir(core).join("drawer_icons").join(format!("{app_id}.png"))
}

pub fn skin_work_dir(core: &Core) -> PathBuf {
    core.cfg.run_root.join("car-skin")
}

/// All filesystem mount points currently covered by `car_skin`.
pub fn covered_places(core: &Core) -> BTreeSet<PathBuf> {
    cover::places(&skin_work_dir(core)).unwrap_or_default()
}

/// Read a custom-uploaded binary asset on disk regardless of whether it is currently active (for Draft preview).
pub fn read_custom_font_from_store(store_root: &Path) -> Option<(String, Vec<u8>)> {
    let bytes = fs::read(store_root.join("state/appearance/custom_font.otf")).ok()?;
    let _ = validate_opentype_font(&bytes).ok()?;
    let mime = if bytes.starts_with(b"OTTO") { "font/otf" } else { "font/ttf" };
    Some((mime.into(), bytes))
}

/// Resolve the font file path inside an installed `evui.font-*` package (in-memory lookup only).
pub fn package_font_path(core: &Core, app_id: &str) -> Option<PathBuf> {
    if !evpkg_spec::is_valid_app_id(app_id) {
        return None;
    }
    let m = core.apps.manifest(app_id)?;
    let f = m.appearance.as_ref()?.font.as_ref()?;
    let rel = f.cjk_font.as_deref().or(f.ui_font.as_deref())?;
    if !evpkg_spec::is_safe_rel_path(rel) {
        return None;
    }
    Some(core.apps.dir(app_id)?.join(rel))
}

/// Read and validate an OpenType/TrueType font file from disk.
pub fn read_validated_font_file(path: &Path) -> Option<(String, Vec<u8>)> {
    let bytes = fs::read(path).ok()?;
    let _ = validate_opentype_font(&bytes).ok()?;
    let mime = if bytes.starts_with(b"OTTO") { "font/otf" } else { "font/ttf" };
    Some((mime.into(), bytes))
}

pub fn read_custom_asset(core: &Core, slot: &str) -> Option<(String, Vec<u8>)> {
    let dir = custom_dir(core);
    match slot {
        "wallpaper" => {
            let bytes = fs::read(dir.join("wallpaper.img")).ok()?;
            let mime = validate_wallpaper_bytes(&bytes).ok()?.to_owned();
            Some((mime, bytes))
        }
        "car_wrap" => {
            let bytes = fs::read(dir.join("custom_wrap.png")).ok()?;
            let _ = validate_png_bytes(&bytes, MAX_WRAP_PNG_BYTES, 4096).ok()?;
            Some(("image/png".into(), bytes))
        }
        "lock_chime" => {
            let bytes = fs::read(dir.join("custom_lock_chime.wav")).ok()?;
            let _ = validate_wav_chime(&bytes).ok()?;
            Some(("audio/wav".into(), bytes))
        }
        "font" => {
            let bytes = fs::read(dir.join("custom_font.otf")).ok()?;
            let _ = validate_opentype_font(&bytes).ok()?;
            let mime = if bytes.starts_with(b"OTTO") { "font/otf" } else { "font/ttf" };
            Some((mime.into(), bytes))
        }
        _ => None,
    }
}

/// Read the active binary asset + MIME type for `slot` (`wallpaper`, `car_wrap`, `car_plate`, `lock_chime`, `car_model`),
/// resolving either `"custom"` uploads or installed declarative appearance packages.
pub fn read_active_asset(core: &Core, slot: &str) -> Option<(String, Vec<u8>)> {
    let app_cfg = core.settings.read(|s| s.appearance.clone());
    let dir = custom_dir(core);
    match slot {
        "wallpaper" => {
            if app_cfg.wallpaper_source == "custom" {
                let bytes = fs::read(dir.join("wallpaper.img")).ok()?;
                let mime = validate_wallpaper_bytes(&bytes).ok()?.to_owned();
                return Some((mime, bytes));
            }
            let pkg_id = app_cfg
                .wallpaper_source
                .strip_prefix("package:")
                .unwrap_or(&app_cfg.wallpaper_source);
            if pkg_id != "theme" && !pkg_id.is_empty() {
                let m = core.apps.manifest(pkg_id)?;
                let rel = m.appearance.as_ref()?.wallpaper.as_ref()?;
                let bytes = fs::read(core.apps.dir(pkg_id)?.join(rel)).ok()?;
                let mime = validate_wallpaper_bytes(&bytes).ok()?.to_owned();
                return Some((mime, bytes));
            }
            // Fallback: if the active theme package itself bundled `appearance.wallpaper`.
            let active_theme = core.settings.read(|s| s.theme.clone());
            let m = core.apps.manifest(&active_theme)?;
            let rel = m.appearance.as_ref()?.wallpaper.as_ref()?;
            let bytes = fs::read(core.apps.dir(&active_theme)?.join(rel)).ok()?;
            let mime = validate_wallpaper_bytes(&bytes).ok()?.to_owned();
            Some((mime, bytes))
        }
        "car_wrap" => {
            let src = app_cfg.car_wrap_source.as_deref()?;
            if src == "custom" {
                let bytes = fs::read(dir.join("custom_wrap.png")).ok()?;
                let _ = validate_png_bytes(&bytes, MAX_WRAP_PNG_BYTES, 4096).ok()?;
                return Some(("image/png".into(), bytes));
            }
            let pkg_id = src.strip_prefix("package:").unwrap_or(src);
            let m = core.apps.manifest(pkg_id)?;
            let rel = m.appearance.as_ref()?.car_wrap.as_ref()?.wrap_png.as_ref()?;
            let bytes = fs::read(core.apps.dir(pkg_id)?.join(rel)).ok()?;
            let _ = validate_png_bytes(&bytes, MAX_WRAP_PNG_BYTES, 4096).ok()?;
            Some(("image/png".into(), bytes))
        }
        "car_plate" => {
            let src = app_cfg.car_plate_source.as_deref()?;
            if src == "custom" {
                let bytes = fs::read(dir.join("custom_plate.png")).ok()?;
                let _ = validate_png_bytes(&bytes, 2 * 1024 * 1024, 2048).ok()?;
                return Some(("image/png".into(), bytes));
            }
            let pkg_id = src.strip_prefix("package:").unwrap_or(src);
            let m = core.apps.manifest(pkg_id)?;
            let rel = m.appearance.as_ref()?.car_wrap.as_ref()?.plate_png.as_ref()?;
            let bytes = fs::read(core.apps.dir(pkg_id)?.join(rel)).ok()?;
            let _ = validate_png_bytes(&bytes, 2 * 1024 * 1024, 2048).ok()?;
            Some(("image/png".into(), bytes))
        }
        "lock_chime" => {
            let src = app_cfg.lock_chime_source.as_deref()?;
            if src == "custom" {
                let bytes = fs::read(dir.join("custom_lock_chime.wav")).ok()?;
                let _ = validate_wav_chime(&bytes).ok()?;
                return Some(("audio/wav".into(), bytes));
            }
            let pkg_id = src.strip_prefix("package:").unwrap_or(src);
            let m = core.apps.manifest(pkg_id)?;
            let rel = m.appearance.as_ref()?.sounds.as_ref()?.lock_chime.as_ref()?;
            let bytes = fs::read(core.apps.dir(pkg_id)?.join(rel)).ok()?;
            let _ = validate_wav_chime(&bytes).ok()?;
            Some(("audio/wav".into(), bytes))
        }
        "car_model" => {
            let src = app_cfg.car_model_source.as_deref()?;
            if src == "custom" {
                let bytes = fs::read(dir.join("custom_model.glb")).ok()?;
                let mime = validate_car_mesh(&bytes).ok()?.to_owned();
                return Some((mime, bytes));
            }
            if src.starts_with("oem:") {
                return None;
            }
            let pkg_id = src.strip_prefix("package:").unwrap_or(src);
            let m = core.apps.manifest(pkg_id)?;
            let rel = m.appearance.as_ref()?.car_model.as_ref()?.mesh_file.as_ref()?;
            let bytes = fs::read(core.apps.dir(pkg_id)?.join(rel)).ok()?;
            let mime = validate_car_mesh(&bytes).ok()?.to_owned();
            Some((mime, bytes))
        }
        _ => None,
    }
}

/// Serve a declared static preview/wrap/plate/chime asset from an installed appearance package.
pub fn read_package_asset(core: &Core, app_id: &str, rel: &str) -> Option<(&'static str, Vec<u8>)> {
    if !evpkg_spec::is_valid_app_id(app_id) || !evpkg_spec::is_safe_rel_path(rel) {
        return None;
    }
    let m = core.apps.manifest(app_id)?;
    let declared_in_app = m
        .appearance
        .as_ref()
        .is_some_and(|a| a.paths().iter().any(|(_, p)| *p == rel));
    let declared_in_store = m.store.screenshots.iter().any(|s| s == rel) || m.icon.as_deref() == Some(rel);
    if !declared_in_app && !declared_in_store {
        return None;
    }
    let bytes = fs::read(core.apps.dir(app_id)?.join(rel)).ok()?;
    let lower = rel.to_ascii_lowercase();
    let mime = if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".glb") {
        "model/gltf-binary"
    } else if lower.ends_with(".mesh") {
        "application/x-godot-mesh"
    } else {
        return None;
    };
    Some((mime, bytes))
}

/// Reset one appearance customization slot (or `"all"`) back to OEM / theme defaults.
pub fn reset_slot(core: &Arc<Core>, slot: &str) -> Result<Value, String> {
    let dir = custom_dir(core);
    if let Some(app_id) = slot.strip_prefix("drawer_icon:") {
        let _ = fs::remove_file(dir.join("drawer_icons").join(format!("{app_id}.png")));
        let c = core.clone();
        let _ = launcher::reconcile(&c);
        core.bus.send(To::System, "state.changed", json!({}));
        return Ok(json!({"slot": slot, "requires_reload": false}));
    }
    if let Some(app_id) = slot.strip_prefix("launcher_title:") {
        let _ = core.settings.change(|s| {
            s.appearance.launcher_titles.remove(app_id);
        });
        let c = core.clone();
        let _ = launcher::reconcile(&c);
        core.bus.send(To::System, "state.changed", json!({}));
        return Ok(json!({"slot": slot, "requires_reload": false}));
    }
    let mut requires_reload = false;
    snapshot_for_undo(core, &format!("重置「{slot}」前"));
    match slot {
        "all" => {
            restore_all(core);
            let _ = fs::remove_dir_all(&dir);
            let _ = core.settings.change(|s| {
                s.appearance.wallpaper_source = "theme".into();
                s.appearance.accent_override = None;
                s.appearance.card_opacity_percent = 100;
                s.appearance.radius_preset = "theme".into();
                s.appearance.ui_font_scale = 100;
                s.appearance.ui_font_family = "system".into();
                s.appearance.ui_layout = "cockpit".into();
                s.appearance.launcher_titles.clear();
            });
            requires_reload = core.car_skin.status().reload_needed;
            let c = core.clone();
            let _ = launcher::reconcile(&c);
            notify_theme_and_state(core);
            return Ok(json!({"slot": "all", "requires_reload": requires_reload}));
        }
        "wallpaper" => {
            let _ = fs::remove_file(dir.join("wallpaper.img"));
            let _ = core.settings.change(|s| s.appearance.wallpaper_source = "theme".into());
            notify_theme_and_state(core);
            return Ok(json!({"slot": "wallpaper", "requires_reload": false}));
        }
        "car_wrap" => {
            let _ = fs::remove_file(dir.join("custom_wrap.png"));
            let _ = core.settings.change(|s| s.appearance.car_wrap_source = None);
        }
        "car_plate" => {
            let _ = fs::remove_file(dir.join("custom_plate.png"));
            let _ = core.settings.change(|s| s.appearance.car_plate_source = None);
        }
        "car_model" => {
            let _ = fs::remove_file(dir.join("custom_model.glb"));
            let _ = core.settings.change(|s| s.appearance.car_model_source = None);
        }
        "font" => {
            let _ = fs::remove_file(dir.join("custom_font.otf"));
            let _ = core.settings.change(|s| s.appearance.font_source = None);
        }
        "lock_chime" => {
            let _ = fs::remove_file(dir.join("custom_lock_chime.wav"));
            let _ = core.settings.change(|s| s.appearance.lock_chime_source = None);
        }
        "ui_tweaks" => {
            let _ = core.settings.change(|s| s.appearance.ui_tweaks.clear());
        }
        _ => return Err(format!("不支持重置槽位 '{slot}'")),
    }
    let st = sync_all(core)?;
    if slot == "font" {
        requires_reload = st.reload_needed;
    }
    core.audit("evuios", None, "system", &format!("将外观部件“{slot}”恢复为原厂默认"));
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({"slot": slot, "requires_reload": requires_reload}))
}

/// Validate raw bytes for `slot` without writing to disk.
pub fn prevalidate_slot_bytes(core: &Core, slot: &str, bytes: &[u8]) -> Result<(), String> {
    usage::may_store(core, bytes.len() as u64).map_err(|e| e.message)?;
    if let Some(app_id) = slot.strip_prefix("drawer_icon:") {
        if !evpkg_spec::is_valid_app_id(app_id) || core.apps.get(app_id).is_none() {
            return Err("目标应用不存在".into());
        }
        let _ = validate_png_bytes(bytes, 4 * 1024 * 1024, 2048)?;
        launcher::validate_drawer_png(bytes)?;
        return Ok(());
    }
    match slot {
        "wallpaper" => {
            let _ = validate_wallpaper_bytes(bytes)?;
        }
        "car_wrap" => {
            let _ = validate_png_bytes(bytes, MAX_WRAP_PNG_BYTES, 4096)?;
        }
        "car_plate" => {
            let _ = validate_png_bytes(bytes, 2 * 1024 * 1024, 2048)?;
        }
        "font" => {
            let _ = validate_opentype_font(bytes)?;
        }
        "lock_chime" => {
            let _ = validate_wav_chime(bytes)?;
        }
        "car_model" => {
            let _ = validate_car_mesh(bytes)?;
        }
        _ => return Err(format!("不支持的外观资产槽位 '{slot}'")),
    }
    Ok(())
}

/// Handle a phone DIY appearance upload:
/// - Option 1 direct path: when minted from the unlocked workshop (`diy_token` valid within 15 min) AND
///   the car screen is unlocked & not driving, apply immediately and notify the workshop dialog to close.
/// - Fallback safe path: when locked, driving, or sent from the generic Home QR without a workshop token,
///   stage the validated asset for one-tap owner confirmation on the car screen.
pub fn handle_phone_upload(
    core: &Arc<Core>,
    slot: &str,
    diy_token: Option<&str>,
    screen_unlocked: bool,
    bytes: Vec<u8>,
) -> Result<Value, String> {
    prevalidate_slot_bytes(core, slot, &bytes)?;
    let is_driving = core.vehicle.snapshot().is_driving();
    let token_ok = diy_token.is_some_and(|tok| core.car_skin.verify_diy_token(tok, slot));
    if screen_unlocked && !is_driving && token_ok {
        let res = save_uploaded_asset(core, slot, &bytes)?;
        core.bus.send(To::System, "appearance.diy_applied", res.clone());
        return Ok(json!({
            "applied": true,
            "staged": false,
            "requires_reload": res["requires_reload"],
            "result": res,
        }));
    }
    {
        let mut g = core.car_skin.inner.lock().unwrap();
        g.pending_phone = Some(PendingPhoneAsset {
            slot: slot.to_owned(),
            bytes,
            created_at: core.now(),
            staged_at: Instant::now(),
        });
    }
    let offer = core.car_skin.pending_phone_view().unwrap_or_default();
    core.bus.send(To::System, "appearance.phone_offer", offer);
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({
        "applied": false,
        "staged": true,
        "requires_reload": false,
        "message": "已发送到车机，请在车机屏幕上确认后生效",
    }))
}

pub fn accept_pending_phone(core: &Arc<Core>) -> Result<Value, String> {
    let pending = core
        .car_skin
        .inner
        .lock()
        .unwrap()
        .pending_phone
        .take()
        .ok_or("没有待确认的手机外观上传")?;
    save_uploaded_asset(core, &pending.slot, &pending.bytes)
}

pub fn dismiss_pending_phone(core: &Core) {
    core.car_skin.inner.lock().unwrap().pending_phone = None;
    core.bus.send(To::System, "state.changed", json!({}));
}

/// Save a binary appearance upload (`wallpaper`, `car_wrap`, `car_plate`, `font`, `lock_chime`, `car_model`, or `drawer_icon:<app_id>`).
pub fn save_uploaded_asset(core: &Arc<Core>, slot: &str, bytes: &[u8]) -> Result<Value, String> {
    usage::may_store(core, bytes.len() as u64).map_err(|e| e.message)?;
    let dir = custom_dir(core);
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建外观存储目录：{e}"))?;

    if let Some(app_id) = slot.strip_prefix("drawer_icon:") {
        if !evpkg_spec::is_valid_app_id(app_id) || core.apps.get(app_id).is_none() {
            return Err("目标应用不存在".into());
        }
        let (w, h) = validate_png_bytes(bytes, 4 * 1024 * 1024, 2048)?;
        launcher::validate_drawer_png(bytes)?;
        let icon_dir = dir.join("drawer_icons");
        fs::create_dir_all(&icon_dir).map_err(|e| format!("无法创建图标目录：{e}"))?;
        atomic_write(&icon_dir.join(format!("{app_id}.png")), bytes)?;
        let c = core.clone();
        let _ = launcher::reconcile(&c);
        core.audit("evuios", None, "system", &format!("自定义了应用“{}”的车机抽屉图标", core.app_name(app_id)));
        core.bus.send(To::System, "state.changed", json!({}));
        return Ok(json!({"slot": slot, "width": w, "height": h, "requires_reload": false}));
    }

    match slot {
        "wallpaper" => {
            let mime = validate_wallpaper_bytes(bytes)?;
            snapshot_for_undo(core, "更换自定义壁纸前");
            atomic_write(&dir.join("wallpaper.img"), bytes)?;
            core.settings
                .change(|s| s.appearance.wallpaper_source = "custom".into())
                .map_err(|e| format!("保存设置失败：{e}"))?;
            core.audit("evuios", None, "system", "上传并启用了自定义桌面壁纸");
            notify_theme_and_state(core);
            Ok(json!({"slot": "wallpaper", "mime": mime, "bytes": bytes.len(), "requires_reload": false}))
        }
        "car_wrap" => {
            let (w, h) = validate_png_bytes(bytes, MAX_WRAP_PNG_BYTES, 4096)?;
            snapshot_for_undo(core, "更换自定义车衣前");
            atomic_write(&dir.join("custom_wrap.png"), bytes)?;
            core.settings
                .change(|s| s.appearance.car_wrap_source = Some("custom".into()))
                .map_err(|e| format!("保存设置失败：{e}"))?;
            sync_all(core)?;
            core.audit("evuios", None, "system", "上传并启用了自定义 3D 车衣涂装");
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"slot": "car_wrap", "width": w, "height": h, "requires_reload": false}))
        }
        "car_plate" => {
            let (w, h) = validate_png_bytes(bytes, 2 * 1024 * 1024, 2048)?;
            atomic_write(&dir.join("custom_plate.png"), bytes)?;
            core.settings
                .change(|s| s.appearance.car_plate_source = Some("custom".into()))
                .map_err(|e| format!("保存设置失败：{e}"))?;
            sync_all(core)?;
            core.audit("evuios", None, "system", "上传并启用了自定义车牌贴图");
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"slot": "car_plate", "width": w, "height": h, "requires_reload": false}))
        }
        "font" => {
            let font_kind = validate_opentype_font(bytes)?;
            snapshot_for_undo(core, "更换原车字体前");
            atomic_write(&dir.join("custom_font.otf"), bytes)?;
            core.settings
                .change(|s| s.appearance.font_source = Some("custom".into()))
                .map_err(|e| format!("保存设置失败：{e}"))?;
            let st = sync_all(core)?;
            core.audit("evuios", None, "system", &format!("上传了自定义原车全局字体（{font_kind}）"));
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"slot": "font", "kind": font_kind, "bytes": bytes.len(), "requires_reload": st.reload_needed}))
        }
        "lock_chime" => {
            let duration_ms = validate_wav_chime(bytes)?;
            snapshot_for_undo(core, "更换锁车音效前");
            atomic_write(&dir.join("custom_lock_chime.wav"), bytes)?;
            core.settings
                .change(|s| s.appearance.lock_chime_source = Some("custom".into()))
                .map_err(|e| format!("保存设置失败：{e}"))?;
            sync_all(core)?;
            core.audit("evuios", None, "system", "上传并启用了自定义锁车音效");
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"slot": "lock_chime", "duration_ms": duration_ms, "requires_reload": false}))
        }
        "car_model" => {
            let mime = validate_car_mesh(bytes)?;
            atomic_write(&dir.join("custom_model.glb"), bytes)?;
            core.settings
                .change(|s| s.appearance.car_model_source = Some("custom".into()))
                .map_err(|e| format!("保存设置失败：{e}"))?;
            sync_all(core)?;
            core.audit("evuios", None, "system", "上传了自定义 3D 车辆显示模型");
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"slot": "car_model", "mime": mime, "bytes": bytes.len(), "requires_reload": false}))
        }
        _ => Err(format!("不支持的外观资产槽位 '{slot}'")),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| format!("写入文件失败：{e}"))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("保存文件失败：{e}")
    })
}

pub fn notify_theme_and_state(core: &Core) {
    let light = core.is_light();
    core.bus.send(To::Everyone, "theme.changed", json!({"light": light}));
    core.bus.send(To::System, "state.changed", json!({}));
}

// ---------------------------------------------------------------- mounting & hot staging

type FontPair = (Option<Vec<u8>>, Option<Vec<u8>>);

fn resolve_font_bytes(core: &Core, src: &str) -> Result<FontPair, String> {
    if src == "custom" {
        let b = fs::read(custom_dir(core).join("custom_font.otf"))
            .map_err(|_| "尚未上传自定义字体文件".to_owned())?;
        let _ = validate_opentype_font(&b)?;
        let cjk = font_supports_cjk(&b).then(|| b.clone());
        return Ok((Some(b), cjk));
    }
    let pkg_id = src.strip_prefix("package:").unwrap_or(src);
    let m = core.apps.manifest(pkg_id).ok_or("指定的字体外观包未安装")?;
    let f = m
        .appearance
        .as_ref()
        .and_then(|a| a.font.as_ref())
        .ok_or("该外观包不包含字体资产")?;
    let dir = core.apps.dir(pkg_id).ok_or("外观包目录不存在")?;
    let ui = match &f.ui_font {
        Some(rel) => {
            let b = fs::read(dir.join(rel)).map_err(|e| format!("读取字体失败：{e}"))?;
            let _ = validate_opentype_font(&b)?;
            Some(b)
        }
        None => None,
    };
    let cjk = match &f.cjk_font {
        Some(rel) => {
            let b = fs::read(dir.join(rel)).map_err(|e| format!("读取中文字体失败：{e}"))?;
            let _ = validate_opentype_font(&b)?;
            Some(b)
        }
        None => None,
    };
    Ok((ui, cjk))
}

/// Synchronize all active L3 declarative skins, hot-staged wraps/chimes, and L4 `DisplayView` UI tweaks.
pub fn sync_all(core: &Core) -> Result<SkinStatus, String> {
    let _serial = core.car_skin.op_lock.lock().unwrap();
    let (stealth, app_cfg) = core.settings.read(|s| (s.statusbar.stealth_clean_mode, s.appearance.clone()));
    let safe_active = core.safe_mode.lock().unwrap().is_some();

    // 1. Sync runtime QtCar DisplayView non-safety UI tweaks.
    if stealth || safe_active || app_cfg.ui_tweaks.values().all(|t| !t.hidden) {
        core.vehicle.reset_ui_tweaks();
    } else {
        let map: BTreeMap<String, bool> = app_cfg
            .ui_tweaks
            .iter()
            .filter(|(k, _)| !is_protected_view_name(k))
            .map(|(k, v)| (k.clone(), v.hidden))
            .collect();
        core.vehicle.set_ui_tweaks(map);
    }

    // 2. If Stealth Clean Mode or Safe Mode is active, unmount overlays & unstage hot files without erasing config.
    let work_root = skin_work_dir(core);
    let hot_root = core.cfg.run_root.join("appearance");
    if stealth || safe_active {
        let _ = cover::take_off(&work_root);
        let _ = fs::remove_dir_all(&hot_root);
        crate::apviz_models::take_off(core);
        restore_usb_chime(&core.cfg.system_root);
        remove_usb_wrap(&core.cfg.system_root);
        if stealth {
            let _ = crate::launcher::reconcile(core);
        }
        let mut g = core.car_skin.inner.lock().unwrap();
        g.current_font_sig = None;
        g.status.mounted = false;
        g.status.covered_files.clear();
        g.status.hot_wrap_staged = false;
        g.status.hot_chime_staged = false;
        g.status.reload_needed = g.current_font_sig != g.last_reloaded_font_sig;
        return Ok(g.status.clone());
    }

    if !stealth && !safe_active && crate::launcher::stealth_flag_path(core).exists() {
        let _ = crate::launcher::reconcile(core);
    }

    // 3. Hot-stage Car Wrap & Plate PNGs (0-second black-screen-free Colorizer delivery).
    let mut hot_wrap_staged = false;
    if let Some((_, wrap_bytes)) = read_active_asset(core, "car_wrap") {
        let wraps_dir = hot_root.join("wraps");
        let _ = fs::create_dir_all(&wraps_dir);
        if fs::write(wraps_dir.join("EvuiOS_Wrap.png"), &wrap_bytes).is_ok() {
            hot_wrap_staged = true;
        }
        stage_usb_wrap(&core.cfg.system_root, &wrap_bytes);
    } else {
        let _ = fs::remove_dir_all(hot_root.join("wraps"));
        remove_usb_wrap(&core.cfg.system_root);
    }
    if let Some((_, plate_bytes)) = read_active_asset(core, "car_plate") {
        let wraps_dir = hot_root.join("wraps");
        let _ = fs::create_dir_all(&wraps_dir);
        let _ = fs::write(wraps_dir.join("EvuiOS_Plate.png"), &plate_bytes);
    } else {
        let _ = fs::remove_file(hot_root.join("wraps/EvuiOS_Plate.png"));
    }

    // 4. Hot-stage Lock Chime WAV (0-second black-screen-free Boombox delivery with original backup).
    let mut hot_chime_staged = false;
    if let Some((_, chime_bytes)) = read_active_asset(core, "lock_chime") {
        let chime_dir = hot_root.join("chime");
        let _ = fs::create_dir_all(&chime_dir);
        if fs::write(chime_dir.join("LockChime.wav"), &chime_bytes).is_ok() {
            hot_chime_staged = true;
        }
        stage_usb_chime(&core.cfg.system_root, &chime_bytes);
    } else {
        let _ = fs::remove_dir_all(hot_root.join("chime"));
        restore_usb_chime(&core.cfg.system_root);
    }

    // 5. Stage memory `cover.rs` overlay for Global Fonts & OEM Car Model Variant swaps.
    let _ = cover::take_off(&work_root);
    let _ = cover::clear(&work_root);
    let files_dir = work_root.join("files");
    let mut staged_targets: Vec<String> = Vec::new();
    let mut staged_font_sig: Option<String> = None;

    if let Some(ref font_src) = app_cfg.font_source {
        let (ui_opt, cjk_opt) = resolve_font_bytes(core, font_src)?;
        let mut hasher = Sha256::new();
        if let Some(ref ui_bytes) = ui_opt {
            hasher.update(b"ui:");
            hasher.update((ui_bytes.len() as u64).to_le_bytes());
            hasher.update(ui_bytes);
            for rel in TESLA_UI_FONT_CANDIDATES {
                if core.cfg.system_root.join(rel).is_file() {
                    let dst = files_dir.join(rel);
                    if let Some(p) = dst.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    let _ = fs::write(&dst, ui_bytes);
                    staged_targets.push(format!("/{rel}"));
                }
            }
        }
        if let Some(ref cjk_bytes) = cjk_opt {
            hasher.update(b"cjk:");
            hasher.update((cjk_bytes.len() as u64).to_le_bytes());
            hasher.update(cjk_bytes);
            for rel in TESLA_CJK_FONT_CANDIDATES {
                if core.cfg.system_root.join(rel).is_file() {
                    let dst = files_dir.join(rel);
                    if let Some(p) = dst.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    let _ = fs::write(&dst, cjk_bytes);
                    staged_targets.push(format!("/{rel}"));
                }
            }
        }
        if ui_opt.is_some() || cjk_opt.is_some() {
            staged_font_sig = Some(hex::encode(hasher.finalize()));
        }
    }

    // Clean up any legacy placeholder model descriptor directory from older versions.
    let _ = fs::remove_dir_all(hot_root.join("model"));

    let mut mounted = false;
    let mut last_error = None;
    if !staged_targets.is_empty() && !core.cfg.dev && cfg!(target_os = "linux") {
        // Ensure zero path overlap with any active `module.rs` system module before bind-mounting.
        let desired_set: BTreeSet<PathBuf> = staged_targets
            .iter()
            .map(|p| core.cfg.system_root.join(p.trim_start_matches('/')))
            .collect();
        if let Some(conflict_app) = module::find_overlapping_module(core, "", &desired_set) {
            last_error = Some(format!("原车字体路径已被模块“{}”占用，请先停用该模块", core.app_name(&conflict_app)));
        } else {
            match cover::Plan::new(&files_dir, &core.cfg.system_root, &[&core.cfg.store_root, &core.cfg.run_root]) {
                Ok(plan) if !plan.is_empty() => match plan.put_on(&work_root.join("work")) {
                    Ok(()) => {
                        mounted = true;
                        staged_targets = plan.changes.into_iter().map(|c| c.path).collect();
                        core.car_skin.arm_watchdog("evuios:car-skin");
                    }
                    Err(e) => {
                        let _ = cover::take_off(&work_root);
                        last_error = Some(e);
                    }
                },
                Ok(_) => {}
                Err(e) => last_error = Some(e),
            }
        }
    }

    let mut g = core.car_skin.inner.lock().unwrap();
    g.current_font_sig = if last_error.is_none() { staged_font_sig } else { None };
    g.status.mounted = mounted;
    g.status.covered_files = if last_error.is_none() { staged_targets } else { Vec::new() };
    g.status.hot_wrap_staged = hot_wrap_staged;
    g.status.hot_chime_staged = hot_chime_staged;
    g.status.reload_needed = g.current_font_sig != g.last_reloaded_font_sig;
    g.status.last_error = last_error.clone();
    let out = g.status.clone();
    drop(g);
    if let Some(err) = last_error {
        return Err(err);
    }
    Ok(out)
}

fn usb_root_if_mounted(system_root: &Path) -> Option<PathBuf> {
    if system_root != Path::new("/") {
        let test_usb = system_root.join("mnt/usb");
        return test_usb.is_dir().then_some(test_usb);
    }
    if !cfg!(target_os = "linux") {
        return None;
    }
    for cand in ["mnt/usb", "mnt/media", "media", "run/media"] {
        let p = system_root.join(cand);
        if p.join("TeslaCam").is_dir() {
            return Some(p);
        }
        if let Ok(entries) = fs::read_dir(&p) {
            for e in entries.flatten() {
                if e.path().join("TeslaCam").is_dir() {
                    return Some(e.path());
                }
            }
        }
    }
    None
}

/// Find a mounted USB drive for reading user assets (prefers the TeslaCam drive, falls back to any
/// mounted USB volume under `/mnt/media`, `/media`, `/run/media`, or `/mnt/usb` with visible files).
fn usb_browse_root(system_root: &Path) -> Option<PathBuf> {
    if let Some(p) = usb_root_if_mounted(system_root) {
        return Some(p);
    }
    if system_root != Path::new("/") || !cfg!(target_os = "linux") {
        return None;
    }
    let has_visible_entries = |dir: &Path| {
        fs::read_dir(dir).ok().is_some_and(|it| {
            it.flatten().any(|e| {
                let name = e.file_name();
                let s = name.to_string_lossy();
                !s.starts_with('.')
            })
        })
    };
    for cand in ["mnt/media", "media", "run/media"] {
        let parent = system_root.join(cand);
        if let Ok(entries) = fs::read_dir(&parent) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() && has_visible_entries(&p) {
                    return Some(p);
                }
            }
        }
    }
    let mnt_usb = system_root.join("mnt/usb");
    if mnt_usb.is_dir() && has_visible_entries(&mnt_usb) {
        return Some(mnt_usb);
    }
    None
}

struct UsbSlotRules {
    exts: &'static [&'static str],
    min_bytes: u64,
    max_bytes: u64,
    preferred_dirs: &'static [&'static str],
    is_image: bool,
    ext_hint: &'static str,
    dir_hint: &'static str,
}

fn usb_slot_rules(slot: &str) -> Result<UsbSlotRules, String> {
    match slot {
        "wallpaper" => Ok(UsbSlotRules {
            exts: &["png", "jpg", "jpeg", "webp"],
            min_bytes: 16,
            max_bytes: MAX_WALLPAPER_BYTES as u64,
            preferred_dirs: &["wallpapers", "evuios", "pictures", "evuios_screenshots", "wraps", "downloads", ""],
            is_image: true,
            ext_hint: "PNG / JPEG / WebP（≤ 8 MB）",
            dir_hint: "Wallpapers / Pictures / EvuiOS",
        }),
        "car_wrap" => Ok(UsbSlotRules {
            exts: &["png"],
            min_bytes: 16,
            max_bytes: MAX_WRAP_PNG_BYTES as u64,
            preferred_dirs: &["wraps", "evuios", "pictures", ""],
            is_image: true,
            ext_hint: "透明底 PNG（≤ 8 MB）",
            dir_hint: "Wraps / EvuiOS",
        }),
        "lock_chime" => Ok(UsbSlotRules {
            exts: &["wav"],
            min_bytes: 44,
            max_bytes: MAX_CHIME_BYTES as u64,
            preferred_dirs: &["boombox", "evuios", "audio", "music", ""],
            is_image: false,
            ext_hint: "PCM WAV（≤ 2 MB，≤ 12 秒）",
            dir_hint: "Boombox / EvuiOS",
        }),
        "font" => Ok(UsbSlotRules {
            exts: &["ttf", "otf", "ttc"],
            min_bytes: MIN_FONT_BYTES as u64,
            max_bytes: MAX_FONT_BYTES as u64,
            preferred_dirs: &["fonts", "evuios", "downloads", ""],
            is_image: false,
            ext_hint: "TTF / OTF / TTC（≤ 32 MB）",
            dir_hint: "Fonts / EvuiOS",
        }),
        _ => Err(format!("不支持从 U 盘选择槽位 '{slot}'")),
    }
}

fn is_skipped_usb_dir(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "teslacam"
            | "recentclips"
            | "savedclips"
            | "sentryclips"
            | "system volume information"
            | "$recycle.bin"
            | "lost+found"
    )
}

fn resolve_usb_file(usb_root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim();
    if rel.is_empty() || rel.len() > 256 || rel.contains(['\0', '\\']) || rel.starts_with('/') {
        return Err("无效的 U 盘文件路径".into());
    }
    let rel_path = Path::new(rel);
    for comp in rel_path.components() {
        match comp {
            std::path::Component::Normal(_) => {}
            _ => return Err("不允许访问 U 盘外路径".into()),
        }
    }
    let candidate = usb_root.join(rel_path);
    let meta = fs::symlink_metadata(&candidate).map_err(|_| "U 盘上找不到该文件（请确认 U 盘未拔出）".to_owned())?;
    if !meta.file_type().is_file() {
        return Err("仅支持选择 U 盘上的普通文件".into());
    }
    let canon_root = fs::canonicalize(usb_root).map_err(|_| "无法访问车机 U 盘".to_owned())?;
    let canon_file = fs::canonicalize(&candidate).map_err(|_| "无法读取该 U 盘文件".to_owned())?;
    if !canon_file.starts_with(&canon_root) {
        return Err("不允许访问 U 盘外路径".into());
    }
    Ok(canon_file)
}

/// Scan mounted car USB storage for selectable appearance assets so Tesla's Chromium never needs
/// `<input type="file">` (which Tesla blocks via `AllowFileSelectionDialogs: false`).
pub fn list_usb_candidates(core: &Core, slot: &str) -> Result<Value, String> {
    let rules = usb_slot_rules(slot)?;
    let Some(usb_root) = usb_browse_root(&core.cfg.system_root) else {
        return Ok(json!({
            "usb_ready": false,
            "slot": slot,
            "ext_hint": rules.ext_hint,
            "dir_hint": rules.dir_hint,
            "items": [],
        }));
    };

    struct FoundItem {
        rel: String,
        name: String,
        dir: String,
        size: u64,
        mtime: u64,
        rank: usize,
    }

    let mut found: Vec<FoundItem> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    let mut scan_dir = |dir_abs: &Path, dir_rel: &str, depth: usize, stack: &mut Vec<(PathBuf, String, usize)>| {
        let Ok(entries) = fs::read_dir(dir_abs) else { return };
        let top_lower = dir_rel.split('/').next().unwrap_or("").to_ascii_lowercase();
        let rank = rules
            .preferred_dirs
            .iter()
            .position(|d| *d == top_lower)
            .unwrap_or(rules.preferred_dirs.len());

        for entry in entries.flatten() {
            if found.len() >= 240 {
                break;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else { continue };
            if name.starts_with('.') || name.starts_with("._") {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_dir() {
                if depth < 2 && !is_skipped_usb_dir(name) {
                    let next_rel = if dir_rel.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{dir_rel}/{name}")
                    };
                    stack.push((path, next_rel, depth + 1));
                }
                continue;
            }
            if !meta.file_type().is_file() {
                continue;
            }
            // Skip EvuiOS's own generated staging wrap file to avoid self-selection loops.
            if dir_rel.eq_ignore_ascii_case("wraps") && name.eq_ignore_ascii_case("EvuiOS_Custom.png") {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if !rules.exts.iter().any(|allowed| *allowed == ext) {
                continue;
            }
            let size = meta.len();
            if size < rules.min_bytes || size > rules.max_bytes {
                continue;
            }
            let rel = if dir_rel.is_empty() {
                name.to_owned()
            } else {
                format!("{dir_rel}/{name}")
            };
            if !seen.insert(rel.clone()) {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            found.push(FoundItem {
                rel,
                name: name.to_owned(),
                dir: dir_rel.to_owned(),
                size,
                mtime,
                rank,
            });
        }
    };

    let mut stack = vec![(usb_root, String::new(), 0usize)];
    let mut visited_dirs = 0usize;
    while let Some((dir_abs, dir_rel, depth)) = stack.pop() {
        if visited_dirs >= 64 {
            break;
        }
        visited_dirs += 1;
        scan_dir(&dir_abs, &dir_rel, depth, &mut stack);
    }

    found.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| b.mtime.cmp(&a.mtime))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    found.truncate(80);

    let items: Vec<Value> = found
        .into_iter()
        .map(|it| {
            json!({
                "rel": it.rel,
                "name": it.name,
                "dir": it.dir,
                "size": it.size,
                "is_image": rules.is_image,
            })
        })
        .collect();

    Ok(json!({
        "usb_ready": true,
        "slot": slot,
        "ext_hint": rules.ext_hint,
        "dir_hint": rules.dir_hint,
        "items": items,
    }))
}

/// Import a user-selected file from the mounted car USB drive into an appearance slot.
pub fn import_usb_asset(core: &Arc<Core>, slot: &str, rel: &str) -> Result<Value, String> {
    let rules = usb_slot_rules(slot)?;
    let usb_root = usb_browse_root(&core.cfg.system_root).ok_or("未检测到已挂载的车机 U 盘")?;
    let path = resolve_usb_file(&usb_root, rel)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !rules.exts.iter().any(|allowed| *allowed == ext) {
        return Err(format!("该文件格式不支持，请选择 {}", rules.ext_hint));
    }
    let len = fs::metadata(&path).map_err(|_| "无法读取该 U 盘文件".to_owned())?.len();
    if len < rules.min_bytes || len > rules.max_bytes {
        return Err(format!("文件大小不符合要求（要求 {}）", rules.ext_hint));
    }
    let bytes = fs::read(&path).map_err(|e| format!("读取 U 盘文件失败：{e}"))?;
    save_uploaded_asset(core, slot, &bytes)
}

/// Read an image thumbnail/preview from the mounted car USB drive (images only, strictly validated).
pub fn read_usb_preview(core: &Core, rel: &str) -> Option<(&'static str, Vec<u8>)> {
    let usb_root = usb_browse_root(&core.cfg.system_root)?;
    let path = resolve_usb_file(&usb_root, rel).ok()?;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp") {
        return None;
    }
    let len = fs::metadata(&path).ok()?.len();
    if len < 16 || len > MAX_WALLPAPER_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(&path).ok()?;
    let mime = validate_wallpaper_bytes(&bytes).ok()?;
    Some((mime, bytes))
}

fn stage_usb_wrap(system_root: &Path, png: &[u8]) {
    let Some(usb) = usb_root_if_mounted(system_root) else { return };
    let wraps = usb.join("Wraps");
    if fs::create_dir_all(&wraps).is_ok() {
        let _ = atomic_write(&wraps.join("EvuiOS_Custom.png"), png);
    }
}

/// Bulk-export every installed official/third-party wrap PNG (plus any custom upload) into
/// `<USB>/Wraps/EvuiOS_<slug>.png` so Tesla's native Toybox -> Paint Shop lists all wraps at once.
pub fn export_all_wraps_to_usb(core: &Core) -> Result<Value, String> {
    const TESLA_WRAP_LIMIT: usize = 1024 * 1024;
    let usb_opt = usb_root_if_mounted(&core.cfg.system_root);
    let hot_wraps = core.cfg.run_root.join("appearance/wraps");
    let _ = fs::create_dir_all(&hot_wraps);
    let usb_wraps = usb_opt.as_ref().map(|u| u.join("Wraps"));
    if let Some(ref uw) = usb_wraps {
        fs::create_dir_all(uw).map_err(|e| format!("无法在 U 盘创建 Wraps 目录：{e}"))?;
    }

    let mut exported: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let snap = core.apps.snapshot();
    for a in snap.apps.values() {
        let m = a.manifest();
        let Some(rel) = m
            .appearance
            .as_ref()
            .and_then(|ap| ap.car_wrap.as_ref())
            .and_then(|w| w.wrap_png.as_deref())
        else {
            continue;
        };
        let Some(dir) = core.apps.dir(&m.app_id) else { continue };
        let Ok(bytes) = fs::read(dir.join(rel)) else { continue };
        if bytes.len() > TESLA_WRAP_LIMIT || validate_png_bytes(&bytes, TESLA_WRAP_LIMIT, 1024).is_err() {
            skipped.push(m.name.clone());
            continue;
        }
        let raw_slug = m
            .app_id
            .rsplit('.')
            .next()
            .unwrap_or(&m.app_id)
            .strip_prefix("theme-")
            .or_else(|| m.app_id.rsplit('.').next().and_then(|s| s.strip_prefix("wrap-")))
            .unwrap_or_else(|| m.app_id.rsplit('.').next().unwrap_or(&m.app_id));
        let slug: String = raw_slug
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(18)
            .collect();
        let fname = format!("EvuiOS_{}.png", if slug.is_empty() { "wrap" } else { &slug });
        let _ = atomic_write(&hot_wraps.join(&fname), &bytes);
        if let Some(ref uw) = usb_wraps {
            atomic_write(&uw.join(&fname), &bytes)?;
        }
        exported.push(fname);
    }
    if let Ok(custom_bytes) = fs::read(custom_dir(core).join("custom_wrap.png"))
        && custom_bytes.len() <= TESLA_WRAP_LIMIT
        && validate_png_bytes(&custom_bytes, TESLA_WRAP_LIMIT, 1024).is_ok()
    {
        let fname = "EvuiOS_Custom.png".to_owned();
        let _ = atomic_write(&hot_wraps.join(&fname), &custom_bytes);
        if let Some(ref uw) = usb_wraps {
            atomic_write(&uw.join(&fname), &custom_bytes)?;
        }
        exported.push(fname);
    }

    let usb_ready = usb_wraps.is_some();
    let msg = if exported.is_empty() {
        "当前没有已安装的车衣包可导出".into()
    } else if usb_ready {
        format!(
            "已将全部 {} 套车衣写入 U 盘 /Wraps/ 目录，前往「玩具箱 → 喷漆车间」即可任选",
            exported.len()
        )
    } else {
        format!(
            "已就绪 {} 套车衣（未检测到车机 U 盘；插上 TeslaCam U 盘后点击即可一键写入 /Wraps/）",
            exported.len()
        )
    };
    core.audit("evuios", None, "system", &msg);
    Ok(json!({
        "exported": exported.len(),
        "files": exported,
        "skipped": skipped,
        "usb_ready": usb_ready,
        "message": msg,
    }))
}

fn remove_usb_wrap(system_root: &Path) {
    let Some(usb) = usb_root_if_mounted(system_root) else { return };
    let _ = fs::remove_file(usb.join("Wraps/EvuiOS_Custom.png"));
}

fn stage_usb_chime(system_root: &Path, wav: &[u8]) {
    let Some(usb) = usb_root_if_mounted(system_root) else { return };
    let dst = usb.join("LockChime.wav");
    let bak = usb.join(".evuios_orig_LockChime.wav");
    let marker = usb.join(".evuios_chime_active");
    // Never overwrite the owner's original chime if backup or marker write fails (e.g. ENOSPC on TeslaCam USB).
    if dst.is_file() && !marker.is_file() && !bak.is_file() {
        let Ok(orig_bytes) = fs::read(&dst) else { return };
        if atomic_write(&bak, &orig_bytes).is_err() {
            return;
        }
    }
    if fs::write(&marker, b"1").is_err() {
        return;
    }
    if atomic_write(&dst, wav).is_err() && !bak.is_file() {
        let _ = fs::remove_file(&marker);
    }
}

fn restore_usb_chime(system_root: &Path) {
    let Some(usb) = usb_root_if_mounted(system_root) else { return };
    let dst = usb.join("LockChime.wav");
    let bak = usb.join(".evuios_orig_LockChime.wav");
    let marker = usb.join(".evuios_chime_active");
    if marker.is_file() {
        let restored = if bak.is_file() {
            fs::rename(&bak, &dst).is_ok()
        } else {
            !dst.exists() || fs::remove_file(&dst).is_ok()
        };
        if restored {
            let _ = fs::remove_file(&marker);
        }
    }
}

/// Immediately unmount any active `car_skin` memory covers on shutdown.
pub fn take_off(core: &Core) {
    let _serial = core.car_skin.op_lock.lock().unwrap();
    let _ = cover::take_off(&skin_work_dir(core));
}

/// Full factory restoration (`system.restore_car` or Safe Mode).
pub fn restore_all(core: &Core) {
    let _ = crate::apviz_models::restore_stock(core);
    let _serial = core.car_skin.op_lock.lock().unwrap();
    let _ = cover::take_off(&skin_work_dir(core));
    let _ = cover::clear(&skin_work_dir(core));
    let _ = fs::remove_dir_all(core.cfg.run_root.join("appearance"));
    restore_usb_chime(&core.cfg.system_root);
    remove_usb_wrap(&core.cfg.system_root);
    core.vehicle.reset_ui_tweaks();
    let _ = core.settings.change(|s| {
        s.statusbar.stealth_clean_mode = false;
        s.appearance.pending_sleep_reload = false;
        s.appearance.car_wrap_source = None;
        s.appearance.car_plate_source = None;
        s.appearance.car_model_source = None;
        s.appearance.font_source = None;
        s.appearance.lock_chime_source = None;
        s.appearance.ui_tweaks.clear();
    });
    core.statusbar.notify();
    let mut g = core.car_skin.inner.lock().unwrap();
    g.pending_phone = None;
    g.current_font_sig = None;
    g.status.mounted = false;
    g.status.covered_files.clear();
    g.status.hot_wrap_staged = false;
    g.status.hot_chime_staged = false;
    g.status.reload_needed = g.last_reloaded_font_sig.is_some();
}

/// Execute or queue a `QtCar` UI reload after changing global fonts or 3D car models.
/// - `"immediate"` (default upon user confirmation): triggers soft UI reload now (~3-5s black screen).
/// - `"defer_sleep"`: queues reload to run silently during the next locked sleep (`display_on == false`).
pub fn apply_reload_choice(core: &Arc<Core>, mode: &str) -> Result<Value, String> {
    match mode {
        "defer_sleep" => {
            core.settings
                .change(|s| s.appearance.pending_sleep_reload = true)
                .map_err(|e| format!("保存设置失败：{e}"))?;
            core.audit("evuios", None, "system", "已将原车界面换肤设为下次锁车休眠时后台静默生效");
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({
                "reloaded": false,
                "deferred": true,
                "message": "已加入静默队列：下次锁车息屏满 15 秒后自动重载生效，期间不打断当前使用",
            }))
        }
        "immediate" => {
            if core.vehicle.snapshot().connected && !core.vehicle.is_stationary_safe() {
                return Err("行车中无法立即重载原车界面，请停稳挂 P 挡或选择“下次锁车休眠时生效”".into());
            }
            let _ = core.settings.change(|s| s.appearance.pending_sleep_reload = false);
            core.car_skin.note_intentional_reload(core.now());
            core.car_skin.arm_watchdog("evuios:ui-reload");
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (cfg!(not(target_os = "linux")) || core.cfg.dev || core.vehicle.is_connected());
            let old_pid = find_qtcar_pid(&core.cfg.system_root);
            let message = if use_sim {
                "已完成模拟原车界面重载，新字体/车模已生效".to_owned()
            } else {
                let m = car_system::execute_car_restart(&core.cfg.system_root, car_system::CarRestartKind::UiReload)?;
                spawn_post_reload_popup(core.clone(), old_pid, "✓ EvuiOS 原车界面重载完成，新外观已生效");
                m
            };
            core.audit("evuios", None, "system", "确认并立即重载原车界面使外观修改生效");
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({"reloaded": true, "deferred": false, "message": message}))
        }
        _ => Err("reload_mode 应为 immediate 或 defer_sleep".into()),
    }
}

/// Apply an entire appearance package (or individual selected parts) in one atomic step.
pub fn apply_package_parts(core: &Arc<Core>, app_id: &str, parts: &[String]) -> Result<Value, String> {
    if app_id == "default" || app_id.is_empty() {
        snapshot_for_undo(core, "恢复原厂外观前");
        restore_all(core);
        let requires_reload = core.car_skin.status().reload_needed;
        notify_theme_and_state(core);
        return Ok(json!({"requires_reload": requires_reload, "applied": ["reset"]}));
    }
    if let Some(variant) = app_id.strip_prefix("oem:") {
        if !ALLOWED_OEM_VARIANTS.contains(&variant) {
            return Err(format!("不支持的原厂车型外观标识 '{variant}'"));
        }
        return Err("原车 3D 车型文件封装在加密系统归档内，为保护车机稳定性不支持替换 3D 车模".into());
    }

    let m = core.apps.manifest(app_id).ok_or("该主题或外观包尚未安装")?;
    snapshot_for_undo(core, &format!("应用「{}」前", m.name));
    let want_all = parts.is_empty() || parts.iter().any(|p| p == "all");
    let wants = |k: &str| want_all || parts.iter().any(|p| p == k);
    let mut applied = Vec::new();

    core.settings
        .change(|s| {
            s.statusbar.stealth_clean_mode = false;
            if m.theme.is_some() && wants("theme") {
                s.theme = app_id.to_owned();
                applied.push("theme");
            }
            if let Some(app) = &m.appearance {
                if app.wallpaper.is_some() && wants("wallpaper") {
                    s.appearance.wallpaper_source = format!("package:{app_id}");
                    if let Some(d) = app.dim_percent {
                        s.appearance.dim_percent = d.clamp(10, 90);
                    }
                    applied.push("wallpaper");
                }
                if let Some(w) = &app.car_wrap {
                    if w.wrap_png.is_some() && wants("car_wrap") {
                        s.appearance.car_wrap_source = Some(app_id.to_owned());
                        applied.push("car_wrap");
                    }
                    if w.plate_png.is_some() && wants("car_plate") {
                        s.appearance.car_plate_source = Some(app_id.to_owned());
                        applied.push("car_plate");
                    }
                    if let Some(c) = &w.base_color
                        && wants("car_wrap")
                    {
                        s.appearance.preview_paint_hex = c.clone();
                    }
                    if let Some(wh) = &w.wheel_style
                        && wants("car_wrap")
                    {
                        s.appearance.preview_wheel_style = wh.clone();
                    }
                }
                if let Some(cm) = &app.car_model
                    && wants("car_model")
                {
                    let next_src = if cm.kind == "oem_variant" {
                        match cm.variant.as_deref() {
                            Some("default") | None => None,
                            Some(v) => Some(format!("oem:{v}")),
                        }
                    } else {
                        Some(app_id.to_owned())
                    };
                    s.appearance.car_model_source = next_src;
                    applied.push("car_model");
                }
                if app.font.is_some() && wants("font") {
                    s.appearance.font_source = Some(app_id.to_owned());
                    applied.push("font");
                }
                if app.sounds.as_ref().is_some_and(|sn| sn.lock_chime.is_some()) && wants("sound") {
                    s.appearance.lock_chime_source = Some(app_id.to_owned());
                    applied.push("sound");
                }
                if let Some(hud) = &app.hud_preset
                    && wants("hud")
                {
                    if let Some(pb) = hud.power_bar {
                        s.statusbar.power_bar.enabled = pb;
                    }
                    if let Some(px) = hud.power_bar_height_px {
                        s.statusbar.power_bar.height_px = px.clamp(2, 6);
                    }
                    if !hud.widgets.is_empty() {
                        for slot in &mut s.statusbar.widgets {
                            slot.enabled = hud.widgets.contains(&slot.id);
                        }
                    }
                    applied.push("hud");
                }
            }
        })
        .map_err(|e| format!("保存外观设置失败：{e}"))?;

    let st = sync_all(core)?;
    let requires_reload = applied.contains(&"font") && st.reload_needed;
    core.statusbar.notify();
    notify_theme_and_state(core);
    core.audit(
        "evuios",
        None,
        "system",
        &format!("应用了外观包“{}”（部件：{}）", m.name, applied.join("、")),
    );
    Ok(json!({
        "app_id": app_id,
        "applied": applied,
        "requires_reload": requires_reload,
        "reload_policy": core.settings.read(|s| s.appearance.reload_policy.clone()),
    }))
}

fn find_qtcar_pid(system_root: &Path) -> Option<u32> {
    let proc_dir = system_root.join("proc");
    for entry in fs::read_dir(proc_dir).ok()?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Ok(exe) = fs::read_link(entry.path().join("exe"))
            && exe.file_name().is_some_and(|n| n == "QtCar")
        {
            return Some(pid);
        }
    }
    None
}

/// Wait for `QtCar` to finish restarting after a soft UI reload, then show a native confirmation popup
/// (only while parked / not driving, retrying briefly while `CenterDisplayDbus` registers on D-Bus).
fn spawn_post_reload_popup(core: Arc<Core>, old_pid: Option<u32>, text: &'static str) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        let root = core.cfg.system_root.clone();
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let r = root.clone();
            let pid = tokio::task::spawn_blocking(move || find_qtcar_pid(&r)).await.ok().flatten();
            if pid.is_some() && pid != old_pid {
                tokio::time::sleep(Duration::from_secs(3)).await;
                for _ in 0..6 {
                    let snap = core.vehicle.snapshot();
                    if snap.is_driving() || (snap.connected && !snap.is_stationary_safe(Instant::now())) {
                        return;
                    }
                    if evuios_vehicle::bus::display_message(&root, text, "#34d399", true).await {
                        return;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                return;
            }
        }
    });
}

/// Background loop:
/// 1. Re-applies active L3 mounts & `DisplayView` tweaks at daemon startup.
/// 2. Executes queued `pending_sleep_reload` silently once the car screen stays off for 15s while parked.
/// 3. Monitors `QtCar` PID during the 90s post-apply watchdog window and trips (unmounts + reverts) on ≥2 crashes.
pub async fn run(core: Arc<Core>) {
    let c_init = core.clone();
    let _ = tokio::task::spawn_blocking(move || sync_all(&c_init)).await;
    {
        let mut g = core.car_skin.inner.lock().unwrap();
        g.last_reloaded_font_sig = g.current_font_sig.clone();
        g.status.reload_needed = false;
    }

    let mut dark_since: Option<Instant> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let now = Instant::now();

        // Expire unaccepted staged phone uploads after TTL so daemon RSS stays lean.
        let expired_phone = {
            let mut g = core.car_skin.inner.lock().unwrap();
            if g.pending_phone
                .as_ref()
                .is_some_and(|p| now.saturating_duration_since(p.staged_at) >= DIY_TOKEN_TTL)
            {
                g.pending_phone = None;
                true
            } else {
                false
            }
        };
        if expired_phone {
            core.bus.send(To::System, "state.changed", json!({}));
        }

        // A. Deferred locked-sleep silent UI reload.
        let pending_sleep = core.settings.read(|s| s.appearance.pending_sleep_reload);
        if pending_sleep {
            let snap = core.vehicle.snapshot();
            let screen_dark = snap.display_on == Some(false)
                || (snap.connected && snap.display_on.is_none() && snap.gear.is_none());
            let safe_parked = !snap.is_driving();
            if screen_dark && safe_parked {
                let since = *dark_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= SLEEP_RELOAD_HOLD {
                    dark_since = None;
                    let _ = core.settings.change(|s| s.appearance.pending_sleep_reload = false);
                    core.car_skin.note_intentional_reload(core.now());
                    if crate::sys_resources::is_real_car_env(&core.cfg.system_root) {
                        let sys = core.cfg.system_root.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            car_system::execute_car_restart(&sys, car_system::CarRestartKind::UiReload)
                        })
                        .await;
                    }
                    core.audit("evuios", None, "system", "已在锁车息屏期间后台静默完成原车界面重载");
                    core.bus.send(To::System, "state.changed", json!({}));
                }
            } else {
                dark_since = None;
            }
        } else {
            dark_since = None;
        }

        // B. 90-second QtCar crash circuit breaker.
        let armed = {
            let g = core.car_skin.inner.lock().unwrap();
            g.armed_until.is_some_and(|t| now < t)
                && g.intentional_reload_until.is_none_or(|t| now >= t)
        };
        if !armed {
            continue;
        }
        let sys_root = core.cfg.system_root.clone();
        let pid = tokio::task::spawn_blocking(move || find_qtcar_pid(&sys_root))
            .await
            .ok()
            .flatten();
        let mut trip_owner = None;
        {
            let mut g = core.car_skin.inner.lock().unwrap();
            if let Some(cur) = pid {
                if let Some(prev) = g.last_qtcar_pid
                    && prev != cur
                {
                    g.unexpected_restarts.retain(|t| now.saturating_duration_since(*t) <= WATCHDOG_WINDOW);
                    g.unexpected_restarts.push(now);
                    if g.unexpected_restarts.len() >= 2 {
                        trip_owner = Some(g.armed_owner.clone());
                        g.armed_until = None;
                        g.unexpected_restarts.clear();
                        g.status.watchdog_armed = false;
                        g.status.watchdog_tripped_reason =
                            Some("检测到原车界面 90 秒内连续异常重启，已自动卸载自定义字体/车模/界面模块以保护原车显示".into());
                    }
                }
                g.last_qtcar_pid = Some(cur);
            }
        }
        if let Some(owner) = trip_owner {
            tracing::error!(owner = %owner, "QtCar crash watchdog tripped; unmounting UI covers");
            let c_trip = core.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _serial = c_trip.car_skin.op_lock.lock().unwrap();
                let _ = cover::take_off(&skin_work_dir(&c_trip));
                let _ = fs::remove_dir_all(c_trip.cfg.run_root.join("appearance/model"));
                c_trip.vehicle.reset_ui_tweaks();
            })
            .await;
            {
                let mut g = core.car_skin.inner.lock().unwrap();
                g.status.mounted = false;
                g.status.covered_files.clear();
                g.status.reload_needed = false;
                g.current_font_sig = None;
                g.last_reloaded_font_sig = None;
            }
            let _ = core.settings.change(|s| {
                s.appearance.font_source = None;
                s.appearance.car_model_source = None;
                s.appearance.ui_tweaks.clear();
            });
            module::trip_ui_modules(&core, "检测到原车界面连续异常重启，已自动停用该界面模块").await;
            notices::show(
                &core,
                "evuios",
                "ui-crash-breaker",
                "检测到原车界面连续异常重启，已自动卸载自定义字体/车模与界面模块并恢复原厂显示。",
                "warning",
            );
            crate::system::notify_car_popup(
                &core,
                "EvuiOS 界面保护已触发：检测到原车界面连续重启，已自动卸载自定义字体与界面模块并恢复原厂显示",
                "#fbbf24",
            );
            core.audit("evuios", None, "system", "触发原车界面崩溃看门狗，自动卸载换肤与界面模块");
            core.bus.send(To::System, "state.changed", json!({}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_opentype_bytes() -> Vec<u8> {
        // Construct a valid 4-table sfnt TrueType buffer (`cmap`, `glyf`, `head`, `maxp`) >= 4 KB.
        let mut out = Vec::with_capacity(4200);
        out.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]); // sfnt TrueType 1.0
        out.extend_from_slice(&4u16.to_be_bytes()); // numTables = 4
        out.extend_from_slice(&64u16.to_be_bytes());
        out.extend_from_slice(&2u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        let base_off = 12 + 4 * 16;
        for (i, tag) in [b"cmap", b"glyf", b"head", b"maxp"].into_iter().enumerate() {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&((base_off + i * 64) as u32).to_be_bytes());
            out.extend_from_slice(&64u32.to_be_bytes());
        }
        out.resize(4200, 0);
        out
    }

    fn minimal_wav_bytes(seconds: u32) -> Vec<u8> {
        let rate = 16000u32;
        let data_len = rate * 2 * seconds;
        let total_riff = 36 + data_len;
        let mut out = Vec::with_capacity((total_riff + 8) as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&total_riff.to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.resize(out.len() + data_len as usize, 0);
        out
    }

    #[test]
    fn binary_validators_accept_well_formed_assets_and_reject_corrupt_or_unsafe_ones() {
        let font = minimal_opentype_bytes();
        assert_eq!(validate_opentype_font(&font).unwrap(), "TrueType");
        assert!(validate_opentype_font(b"#!/bin/sh\necho pwn").is_err());
        let mut truncated = font.clone();
        // Corrupt table length past EOF.
        truncated[24..28].copy_from_slice(&999_999u32.to_be_bytes());
        assert!(validate_opentype_font(&truncated).is_err());

        let wav_ok = minimal_wav_bytes(3);
        let dur = validate_wav_chime(&wav_ok).unwrap();
        assert!((2900..=3100).contains(&dur), "dur={dur}");
        let wav_long = minimal_wav_bytes(15);
        assert!(validate_wav_chime(&wav_long).is_err(), "chimes > 12s must be rejected");

        let mut glb = Vec::from(&b"glTF"[..]);
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&32u32.to_le_bytes());
        glb.resize(32, 0);
        assert_eq!(validate_car_mesh(&glb).unwrap(), "model/gltf-binary");
        assert!(validate_car_mesh(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").is_err());
    }

    #[test]
    fn safety_critical_qtcar_views_are_always_protected() {
        for critical in [
            "SpeedometerView",
            "PRNDDriveStateRail",
            "TellTaleCluster",
            "AutopilotTakeOverAlert",
            "BlindSpotOverlayView",
            "BackupCameraView",
            "EvuiOSHubView",
            "../bad",
            "",
        ] {
            assert!(is_protected_view_name(critical), "{critical} must be protected");
        }
        for safe in ["PassengerSeatTempBadge", "MediaMiniAlbumArt", "MapAttributionWatermark"] {
            assert!(!is_protected_view_name(safe), "{safe} should be tweakable");
        }
    }

    #[test]
    fn find_qtcar_pid_skips_non_numeric_proc_entries_and_finds_qtcar() {
        let root = std::env::temp_dir().join(format!("evuios-proc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for non_num in ["acpi", "bus", "cpuinfo", "self", "stat", "version"] {
            fs::create_dir_all(root.join("proc").join(non_num)).unwrap();
        }
        let pid_dir = root.join("proc/4242");
        fs::create_dir_all(&pid_dir).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/usr/tesla/UI/bin/QtCar", pid_dir.join("exe")).unwrap();
            assert_eq!(find_qtcar_pid(&root), Some(4242));
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn font_supports_cjk_distinguishes_latin_only_from_cjk_opentype_fonts() {
        let build_font_with_cmap = |cmap_payload: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(4300);
            out.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]); // TrueType 1.0
            out.extend_from_slice(&4u16.to_be_bytes()); // numTables = 4
            out.extend_from_slice(&64u16.to_be_bytes());
            out.extend_from_slice(&2u16.to_be_bytes());
            out.extend_from_slice(&0u16.to_be_bytes());
            let cmap_off = 12 + 4 * 16;
            let cmap_len = cmap_payload.len();
            let rest_base = (cmap_off + cmap_len + 15) & !15;
            for (i, tag) in [b"cmap", b"glyf", b"head", b"maxp"].into_iter().enumerate() {
                out.extend_from_slice(tag);
                out.extend_from_slice(&0u32.to_be_bytes());
                if i == 0 {
                    out.extend_from_slice(&(cmap_off as u32).to_be_bytes());
                    out.extend_from_slice(&(cmap_len as u32).to_be_bytes());
                } else {
                    out.extend_from_slice(&((rest_base + i * 64) as u32).to_be_bytes());
                    out.extend_from_slice(&64u32.to_be_bytes());
                }
            }
            out.extend_from_slice(cmap_payload);
            out.resize(4300.max(rest_base + 256), 0);
            out
        };

        // 1. Format 4 cmap covering only ASCII 0x0020..=0x007E (+ 0xFFFF sentinel).
        let mut latin_cmap = Vec::new();
        latin_cmap.extend_from_slice(&0u16.to_be_bytes()); // version
        latin_cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables = 1
        latin_cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID
        latin_cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID
        latin_cmap.extend_from_slice(&12u32.to_be_bytes()); // subtable offset = 12
        // Format 4 subtable (segCount = 2 => segCountX2 = 4)
        latin_cmap.extend_from_slice(&4u16.to_be_bytes()); // format = 4
        latin_cmap.extend_from_slice(&32u16.to_be_bytes()); // length
        latin_cmap.extend_from_slice(&0u16.to_be_bytes()); // language
        latin_cmap.extend_from_slice(&4u16.to_be_bytes()); // segCountX2 = 4
        latin_cmap.extend_from_slice(&4u16.to_be_bytes());
        latin_cmap.extend_from_slice(&1u16.to_be_bytes());
        latin_cmap.extend_from_slice(&0u16.to_be_bytes());
        // endCode[2]: 0x007E, 0xFFFF
        latin_cmap.extend_from_slice(&0x007Eu16.to_be_bytes());
        latin_cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
        latin_cmap.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
        // startCode[2]: 0x0020, 0xFFFF
        latin_cmap.extend_from_slice(&0x0020u16.to_be_bytes());
        latin_cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
        // idDelta[2]: 1, 1
        latin_cmap.extend_from_slice(&1u16.to_be_bytes());
        latin_cmap.extend_from_slice(&1u16.to_be_bytes());
        // idRangeOffset[2]: 0, 0
        latin_cmap.extend_from_slice(&0u16.to_be_bytes());
        latin_cmap.extend_from_slice(&0u16.to_be_bytes());

        let latin_font = build_font_with_cmap(&latin_cmap);
        assert_eq!(validate_opentype_font(&latin_font).unwrap(), "TrueType");
        assert!(!font_supports_cjk(&latin_font), "Latin-only font must not claim CJK support");

        // 2. Format 12 cmap covering Unified CJK 0x4E00..=0x9FFF.
        let mut cjk_cmap = Vec::new();
        cjk_cmap.extend_from_slice(&0u16.to_be_bytes());
        cjk_cmap.extend_from_slice(&1u16.to_be_bytes());
        cjk_cmap.extend_from_slice(&3u16.to_be_bytes());
        cjk_cmap.extend_from_slice(&10u16.to_be_bytes());
        cjk_cmap.extend_from_slice(&12u32.to_be_bytes()); // subtable offset = 12
        // Format 12 subtable (1 group: 0x4E00..=0x9FFF -> startGlyphID 10)
        cjk_cmap.extend_from_slice(&12u16.to_be_bytes()); // format = 12
        cjk_cmap.extend_from_slice(&0u16.to_be_bytes()); // reserved
        cjk_cmap.extend_from_slice(&28u32.to_be_bytes()); // length
        cjk_cmap.extend_from_slice(&0u32.to_be_bytes()); // language
        cjk_cmap.extend_from_slice(&1u32.to_be_bytes()); // numGroups = 1
        cjk_cmap.extend_from_slice(&0x4E00u32.to_be_bytes()); // startCharCode
        cjk_cmap.extend_from_slice(&0x9FFFu32.to_be_bytes()); // endCharCode
        cjk_cmap.extend_from_slice(&10u32.to_be_bytes()); // startGlyphID

        let cjk_font = build_font_with_cmap(&cjk_cmap);
        assert_eq!(validate_opentype_font(&cjk_font).unwrap(), "TrueType");
        assert!(font_supports_cjk(&cjk_font), "CJK Format 12 font must be recognized");
    }

    #[test]
    fn resolve_usb_file_rejects_traversal_and_symlinks_and_accepts_regular_files() {
        let root = std::env::temp_dir().join(format!("evuios-usb-pick-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let usb = root.join("mnt/usb");
        fs::create_dir_all(usb.join("Wallpapers")).unwrap();
        fs::create_dir_all(usb.join("TeslaCam")).unwrap();
        fs::write(root.join("outside.png"), b"outside").unwrap();
        fs::write(usb.join("Wallpapers/ok.png"), b"ok").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("outside.png"), usb.join("Wallpapers/link.png")).unwrap();

        assert!(resolve_usb_file(&usb, "Wallpapers/ok.png").is_ok());
        assert!(resolve_usb_file(&usb, "../outside.png").is_err());
        assert!(resolve_usb_file(&usb, "/etc/passwd").is_err());
        assert!(resolve_usb_file(&usb, "Wallpapers\\ok.png").is_err());
        assert!(resolve_usb_file(&usb, "").is_err());
        #[cfg(unix)]
        assert!(resolve_usb_file(&usb, "Wallpapers/link.png").is_err());
        assert!(is_skipped_usb_dir("TeslaCam"));
        assert!(is_skipped_usb_dir(".Trashes"));
        assert!(!is_skipped_usb_dir("Wallpapers"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tesla_paint_override_formats_exact_rgb_metallic_roughness() {
        assert_eq!(
            format_tesla_paint_override("#e11d48", "metallic").unwrap(),
            "225,29,72,0.85,0.22"
        );
        assert_eq!(
            format_tesla_paint_override("#ffffff", "gloss").unwrap(),
            "255,255,255,0,0.08"
        );
        assert_eq!(
            format_tesla_paint_override("#1f2937", "matte").unwrap(),
            "31,41,55,0.15,0.58"
        );
        assert!(format_tesla_paint_override("red", "gloss").is_err());
        assert!(format_tesla_paint_override("#12345", "gloss").is_err());
    }
}
