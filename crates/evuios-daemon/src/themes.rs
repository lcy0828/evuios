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
            id: "theme.hyperos",
            name: "晨雾银",
            summary: "日间默认 · 柔雾银浅底、通透白卡与圆润胶囊",
            style_badge: "日间默认",
            preview_wallpaper: "linear-gradient(145deg, #e8edf5 0%, #f1f4f9 100%)",
            tokens: ThemeTokens {
                is_light: true,
                bg: "#eaeef5".into(),
                surface: "rgba(255, 255, 255, 0.90)".into(),
                card: "rgba(255, 255, 255, 0.94)".into(),
                card_active: "#dfe6f1".into(),
                border: "rgba(15, 23, 42, 0.08)".into(),
                text: "#0f172a".into(),
                muted: "#5b6b82".into(),
                primary: "#0066ff".into(),
                radius_card: "22px".into(),
                radius_btn: "999px".into(),
            },
            extra_css: r#"
html, body {
  background-image:
    radial-gradient(ellipse 75% 45% at 14% 0%, rgba(0, 102, 255, 0.08), transparent 60%),
    radial-gradient(ellipse 65% 45% at 88% 100%, rgba(56, 189, 248, 0.09), transparent 58%),
    linear-gradient(160deg, #e8eef7 0%, #f3f6fb 54%, #e9eff7 100%);
}
.evui-card, .evui-list, .dash-card {
  box-shadow: 0 8px 24px rgba(15, 23, 42, 0.045), 0 1px 2px rgba(15, 23, 42, 0.03);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.hyperos-dark",
            name: "星夜蓝",
            summary: "夜间配套 · 深空星夜毛玻璃与柔光胶囊，不刺眼",
            style_badge: "夜间配套",
            preview_wallpaper: "linear-gradient(145deg, #0c111b 0%, #152034 100%)",
            tokens: ThemeTokens {
                is_light: false,
                bg: "#0c111b".into(),
                surface: "rgba(18, 25, 38, 0.90)".into(),
                card: "rgba(25, 34, 50, 0.88)".into(),
                card_active: "#243147".into(),
                border: "rgba(255, 255, 255, 0.09)".into(),
                text: "#f1f5fb".into(),
                muted: "#93a4be".into(),
                primary: "#3b8bff".into(),
                radius_card: "22px".into(),
                radius_btn: "999px".into(),
            },
            extra_css: r#"
html, body {
  background-image:
    radial-gradient(ellipse 75% 45% at 14% 0%, rgba(59, 139, 255, 0.16), transparent 58%),
    radial-gradient(ellipse 65% 45% at 88% 100%, rgba(14, 165, 233, 0.11), transparent 56%),
    linear-gradient(160deg, #0b1019 0%, #111827 56%, #0b1019 100%);
}
.evui-card, .evui-list, .dash-card {
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05), 0 10px 28px rgba(0, 0, 0, 0.30);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.v12-daylight",
            name: "极昼白",
            summary: "利落白卡与浅灰底，强光下清晰易读",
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
            name: "曜石黑",
            summary: "贴近原厂中控的深灰底，沉稳护眼",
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
            name: "深空蓝",
            summary: "深海蓝暗底，科技感强",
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
            id: "theme.carplay",
            name: "极光玻璃",
            summary: "深色通透毛玻璃与流光渐变，大圆角",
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
            name: "暖砂白",
            summary: "柔和暖白底色，傍晚与长途驾驶更护眼",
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

/// Returns the theme ID currently in effect (supporting paired day/night switching).
pub fn effective_id(core: &Core) -> String {
    let (theme, follow) = core.settings.read(|s| (s.theme.clone(), s.theme_follows_day_night));
    let car = core.vehicle.snapshot();
    let car_day_mode = if follow && car.is_fresh(Instant::now()) { car.day_mode } else { None };
    let (_, _, id) = pick_with_id(&theme, car_day_mode, |id| core.apps.manifest(id).and_then(|m| m.theme));
    id
}

/// The colours to use right now, and extra rules that only built-in themes may have.
pub fn effective(core: &Core) -> (ThemeTokens, &'static str) {
    let (theme, follow, app_cfg) = core.settings.read(|s| (s.theme.clone(), s.theme_follows_day_night, s.appearance.clone()));
    let car = core.vehicle.snapshot();
    let car_day_mode = if follow && car.is_fresh(Instant::now()) { car.day_mode } else { None };
    let (mut tokens, extra, _) = pick_with_id(&theme, car_day_mode, |id| core.apps.manifest(id).and_then(|m| m.theme));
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

fn pick_with_id(
    theme: &str,
    car_day_mode: Option<bool>,
    installed: impl Fn(&str) -> Option<ThemeTokens>,
) -> (ThemeTokens, &'static str, String) {
    let chosen_is_light = builtin_style_specs()
        .iter()
        .find(|s| s.id == theme)
        .map(|s| s.tokens.is_light)
        .or_else(|| installed(theme).filter(ThemeTokens::is_safe_css).map(|t| t.is_light))
        .unwrap_or(false);
    let id = match car_day_mode {
        Some(true) if !chosen_is_light => {
            if theme == "theme.hyperos-dark" {
                "theme.hyperos"
            } else {
                "theme.v12-daylight"
            }
        }
        Some(false) if chosen_is_light => {
            if theme == "theme.hyperos" {
                "theme.hyperos-dark"
            } else {
                "theme.v12-obsidian"
            }
        }
        _ => theme,
    };
    if let Some(s) = builtin_style_specs().into_iter().find(|s| s.id == id) {
        return (s.tokens, s.extra_css, id.to_owned());
    }
    if let Some(t) = installed(id).filter(ThemeTokens::is_safe_css) {
        return (t, "", id.to_owned());
    }
    let fallback = builtin_style_specs()
        .into_iter()
        .find(|s| s.id == "theme.v12-obsidian")
        .unwrap_or_else(|| builtin_style_specs().remove(0));
    let fallback_id = fallback.id.to_owned();
    (fallback.tokens, fallback.extra_css, fallback_id)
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
        assert_eq!(pick_with_id("theme.hyperos", None, |_| None).0.radius_btn, "999px");
        assert!(pick_with_id("theme.hyperos", Some(true), |_| None).0.is_light);
        assert_eq!(pick_with_id("theme.hyperos", Some(false), |_| None).2, "theme.hyperos-dark");
        assert_eq!(pick_with_id("theme.hyperos-dark", Some(true), |_| None).2, "theme.hyperos");
        assert!(pick_with_id("theme.v12-obsidian", Some(true), |_| None).0.is_light);
        assert!(!pick_with_id("theme.uninstalled", None, |_| None).0.is_light);
        let mut own = pick_with_id("theme.v12-daylight", None, |_| None).0;
        own.bg = "red;} body{display:none".into();
        assert_eq!(pick_with_id("a.theme", None, |_| Some(own.clone())).0.bg, "#111215", "unsafe values are not used");
        assert!(render_css(&pick_with_id("theme.v12-daylight", None, |_| None).0, "").contains("--evui-bg: #f3f5f8;"));
    }
}
