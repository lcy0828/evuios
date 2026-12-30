//! Colours of EvuiOS and of every app that uses its stylesheet.

use std::time::Instant;

use evpkg_spec::ThemeTokens;
use serde::Serialize;

use crate::core::Core;

#[derive(Clone, Debug, Serialize)]
pub struct ThemeCatalogItem {
    pub theme_id: String,
    pub name: String,
    pub author: String,
    pub summary: String,
    pub style_badge: String,
    pub preview_wallpaper: String,
    pub is_builtin: bool,
    pub active: bool,
    pub tokens: ThemeTokens,
}

pub struct BuiltinStyleSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
    pub style_badge: &'static str,
    pub preview_wallpaper: &'static str,
    pub tokens: ThemeTokens,
    pub extra_css: &'static str,
}

pub fn builtin_style_specs() -> Vec<BuiltinStyleSpec> {
    vec![
        BuiltinStyleSpec {
            id: "theme.v12-daylight",
            name: "极昼纯白",
            summary: "白色卡片、浅灰底，白天看得清",
            style_badge: "纯净浅色",
            preview_wallpaper: "#f3f5f8",
            tokens: ThemeTokens {
                is_light: true,
                bg: "#f3f5f8".into(),
                surface: "#ffffff".into(),
                card: "#ffffff".into(),
                card_active: "#eef1f6".into(),
                border: "rgba(15, 23, 42, 0.08)".into(),
                text: "#0f172a".into(),
                muted: "#64748b".into(),
                primary: "#2563eb".into(),
                radius_card: "14px".into(),
                radius_btn: "10px".into(),
            },
            extra_css: r#"
.evui-card, .evui-list {
  box-shadow: 0 2px 10px rgba(15, 23, 42, 0.04);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.v12-obsidian",
            name: "原厂曜石黑",
            summary: "接近原厂的深灰底，夜间不刺眼",
            style_badge: "原厂深色",
            preview_wallpaper: "#111215",
            tokens: ThemeTokens {
                is_light: false,
                bg: "#111215".into(),
                surface: "#17191e".into(),
                card: "#1e2128".into(),
                card_active: "#282c35".into(),
                border: "rgba(255, 255, 255, 0.08)".into(),
                text: "#f3f4f6".into(),
                muted: "#8e95a2".into(),
                primary: "#3e6ae1".into(),
                radius_card: "14px".into(),
                radius_btn: "10px".into(),
            },
            extra_css: "",
        },
        BuiltinStyleSpec {
            id: "theme.evui-projection",
            name: "EVUI 深空蓝",
            summary: "和 EVUI 互联一致的深蓝底",
            style_badge: "深邃科技",
            preview_wallpaper: "linear-gradient(145deg, #0b111e 0%, #101a2e 100%)",
            tokens: ThemeTokens {
                is_light: false,
                bg: "#0b101b".into(),
                surface: "#0f1726".into(),
                card: "rgba(22, 33, 52, 0.86)".into(),
                card_active: "#20314d".into(),
                border: "rgba(148, 163, 184, 0.14)".into(),
                text: "#f1f5f9".into(),
                muted: "#8ba0be".into(),
                primary: "#3b82f6".into(),
                radius_card: "16px".into(),
                radius_btn: "11px".into(),
            },
            extra_css: r#"
html, body {
  background-image: radial-gradient(ellipse 80% 45% at 50% -10%, rgba(59, 130, 246, 0.14), transparent 65%);
}
.evui-card, .evui-list {
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.06), 0 8px 22px rgba(2, 6, 23, 0.28);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.hyperos",
            name: "澎湃雾银胶囊",
            summary: "浅灰底，圆角胶囊按钮",
            style_badge: "柔雾胶囊",
            preview_wallpaper: "linear-gradient(145deg, #e8edf5 0%, #f1f4f9 100%)",
            tokens: ThemeTokens {
                is_light: true,
                bg: "#eaeef5".into(),
                surface: "rgba(255, 255, 255, 0.92)".into(),
                card: "rgba(255, 255, 255, 0.95)".into(),
                card_active: "#ffffff".into(),
                border: "rgba(15, 23, 42, 0.06)".into(),
                text: "#111827".into(),
                muted: "#64748b".into(),
                primary: "#0066ff".into(),
                radius_card: "22px".into(),
                radius_btn: "999px".into(),
            },
            extra_css: r#"
html, body {
  background-image: linear-gradient(160deg, #e7edf6 0%, #f2f5fa 55%, #e9eef6 100%);
}
.evui-card, .evui-list {
  box-shadow: 0 6px 20px rgba(15, 23, 42, 0.04);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.carplay",
            name: "CarPlay 深色毛玻璃",
            summary: "深色半透明卡片，大圆角",
            style_badge: "深色毛玻璃",
            preview_wallpaper: "linear-gradient(145deg, #15192b 0%, #1d2036 55%, #131726 100%)",
            tokens: ThemeTokens {
                is_light: false,
                bg: "#141826".into(),
                surface: "rgba(26, 30, 46, 0.90)".into(),
                card: "rgba(36, 41, 62, 0.88)".into(),
                card_active: "rgba(52, 58, 86, 0.94)".into(),
                border: "rgba(255, 255, 255, 0.12)".into(),
                text: "#f8fafc".into(),
                muted: "rgba(226, 232, 240, 0.68)".into(),
                primary: "#0a84ff".into(),
                radius_card: "20px".into(),
                radius_btn: "13px".into(),
            },
            extra_css: r#"
html, body {
  background-image:
    radial-gradient(circle at 18% 15%, rgba(10, 132, 255, 0.16), transparent 52%),
    radial-gradient(circle at 82% 85%, rgba(99, 102, 241, 0.14), transparent 52%),
    linear-gradient(150deg, #131726 0%, #1a1e30 100%);
}
.evui-card, .evui-list {
  box-shadow: inset 0 0.5px 0 rgba(255, 255, 255, 0.16), 0 10px 26px rgba(0, 0, 0, 0.24);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.banyan-sand",
            name: "温润暖砂白",
            summary: "暖白底，傍晚看着更柔和",
            style_badge: "护眼暖白",
            preview_wallpaper: "#f3efe8",
            tokens: ThemeTokens {
                is_light: true,
                bg: "#f2ede5".into(),
                surface: "#faf7f2".into(),
                card: "#fcfaf7".into(),
                card_active: "#eae3d8".into(),
                border: "rgba(120, 95, 70, 0.11)".into(),
                text: "#26201a".into(),
                muted: "#786c5f".into(),
                primary: "#9c5a35".into(),
                radius_card: "18px".into(),
                radius_btn: "12px".into(),
            },
            extra_css: r#"
.evui-card, .evui-list {
  box-shadow: 0 3px 12px rgba(92, 68, 46, 0.04);
}
"#,
        },
    ]
}

pub fn list(core: &Core) -> Vec<ThemeCatalogItem> {
    let active = core.settings.read(|s| s.theme.clone());
    let mut out: Vec<ThemeCatalogItem> = builtin_style_specs()
        .into_iter()
        .map(|s| ThemeCatalogItem {
            active: s.id == active,
            theme_id: s.id.to_owned(),
            name: s.name.to_owned(),
            author: "EvuiOS".into(),
            summary: s.summary.to_owned(),
            style_badge: s.style_badge.to_owned(),
            preview_wallpaper: s.preview_wallpaper.to_owned(),
            is_builtin: true,
            tokens: s.tokens,
        })
        .collect();
    for m in core.apps.snapshot().apps.into_values().map(|a| a.current.manifest) {
        if let Some(tokens) = m.theme.clone().filter(ThemeTokens::is_safe_css) {
            out.push(ThemeCatalogItem {
                active: m.app_id == active,
                theme_id: m.app_id,
                name: m.name,
                author: m.author,
                summary: m.summary,
                style_badge: "已安装的主题".into(),
                preview_wallpaper: tokens.bg.clone(),
                is_builtin: false,
                tokens,
            });
        }
    }
    out
}

/// Returns the theme ID currently in effect (honoring user-chosen light themes during daytime).
pub fn effective_id(core: &Core) -> String {
    let (theme, follow) = core.settings.read(|s| (s.theme.clone(), s.theme_follows_day_night));
    let car = core.vehicle.snapshot();
    let day = car.is_fresh(Instant::now()) && car.day_mode == Some(true);
    let (_, _, id) = pick_with_id(&theme, follow && day, |id| core.apps.manifest(id).and_then(|m| m.theme));
    id
}

/// The colours to use right now, and extra rules that only built-in themes may have.
pub fn effective(core: &Core) -> (ThemeTokens, &'static str) {
    let (theme, follow, app_cfg) = core.settings.read(|s| (s.theme.clone(), s.theme_follows_day_night, s.appearance.clone()));
    let car = core.vehicle.snapshot();
    let day = car.is_fresh(Instant::now()) && car.day_mode == Some(true);
    let (mut tokens, extra) = pick(&theme, follow && day, |id| core.apps.manifest(id).and_then(|m| m.theme));
    if let Some(hex) = &app_cfg.accent_override
        && hex.len() == 7
        && hex.starts_with('#')
        && hex.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
    {
        tokens.primary = hex.clone();
    }
    if app_cfg.card_opacity_percent < 100
        && let Some(c) = apply_card_opacity(&tokens.card, app_cfg.card_opacity_percent)
    {
        tokens.card = c;
    }
    match app_cfg.radius_preset.as_str() {
        "sharp" => {
            tokens.radius_card = "8px".into();
            tokens.radius_btn = "6px".into();
        }
        "tesla" => {
            tokens.radius_card = "14px".into();
            tokens.radius_btn = "10px".into();
        }
        "pill" => {
            tokens.radius_card = "22px".into();
            tokens.radius_btn = "999px".into();
        }
        _ => {}
    }
    (tokens, extra)
}

fn apply_card_opacity(color: &str, pct: u8) -> Option<String> {
    let alpha = (f32::from(pct.clamp(55, 100)) / 100.0 * 100.0).round() / 100.0;
    let s = color.trim();
    if let Some(hex) = s.strip_prefix('#')
        && hex.len() == 6
    {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some(format!("rgba({r}, {g}, {b}, {alpha:.2})"));
    }
    if let Some(inner) = s.strip_prefix("rgba(").and_then(|x| x.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() == 4 {
            let r: u8 = parts[0].parse().ok()?;
            let g: u8 = parts[1].parse().ok()?;
            let b: u8 = parts[2].parse().ok()?;
            return Some(format!("rgba({r}, {g}, {b}, {alpha:.2})"));
        }
    }
    None
}

fn pick(theme: &str, day: bool, installed: impl Fn(&str) -> Option<ThemeTokens>) -> (ThemeTokens, &'static str) {
    let (tokens, extra, _) = pick_with_id(theme, day, installed);
    (tokens, extra)
}

fn pick_with_id(theme: &str, day: bool, installed: impl Fn(&str) -> Option<ThemeTokens>) -> (ThemeTokens, &'static str, String) {
    let chosen_is_light = builtin_style_specs()
        .iter()
        .find(|s| s.id == theme)
        .map(|s| s.tokens.is_light)
        .or_else(|| installed(theme).filter(ThemeTokens::is_safe_css).map(|t| t.is_light))
        .unwrap_or(false);
    // Keep the owner's chosen light theme (e.g. HyperOS / Banyan Sand) during daytime instead of forcing V12 Daylight.
    let id = if day && !chosen_is_light { "theme.v12-daylight" } else { theme };
    if let Some(s) = builtin_style_specs().into_iter().find(|s| s.id == id) {
        return (s.tokens, s.extra_css, id.to_owned());
    }
    if let Some(t) = installed(id).filter(ThemeTokens::is_safe_css) {
        return (t, "", id.to_owned());
    }
    let first = builtin_style_specs().swap_remove(1);
    let fallback_id = first.id.to_owned();
    (first.tokens, first.extra_css, fallback_id)
}

pub fn css(core: &Core) -> String {
    let (tokens, extra) = effective(core);
    render_css(&tokens, extra)
}

fn render_css(t: &ThemeTokens, extra_css: &str) -> String {
    format!(
        ":root {{
  color-scheme: {scheme};
  --evui-bg: {}; --evui-surface: {}; --evui-card: {}; --evui-card-active: {}; --evui-border: {};
  --evui-text: {}; --evui-muted: {}; --evui-primary: {}; --evui-radius-card: {}; --evui-radius-btn: {};
  --evui-success: {}; --evui-warning: {}; --evui-danger: {};
}}
{extra_css}",
        t.bg, t.surface, t.card, t.card_active, t.border, t.text, t.muted, t.primary, t.radius_card, t.radius_btn,
        // Readable as text on either ground.
        if t.is_light { "#15803d" } else { "#22c55e" },
        if t.is_light { "#b45309" } else { "#f59e0b" },
        if t.is_light { "#dc2626" } else { "#ef4444" },
        scheme = if t.is_light { "light" } else { "dark" },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_mode_and_missing_themes_have_a_defined_look() {
        assert_eq!(pick("theme.hyperos", false, |_| None).0.radius_btn, "999px");
        assert!(pick("theme.v12-obsidian", true, |_| None).0.is_light);
        assert!(!pick("theme.uninstalled", false, |_| None).0.is_light);
        let mut own = pick("theme.v12-daylight", false, |_| None).0;
        own.bg = "red;} body{display:none".into();
        assert_eq!(pick("a.theme", false, |_| Some(own.clone())).0.bg, "#111215", "unsafe values are not used");
        assert!(render_css(&pick("theme.v12-daylight", false, |_| None).0, "").contains("--evui-bg: #f3f5f8;"));
    }
}
