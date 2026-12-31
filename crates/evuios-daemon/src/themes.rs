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
            summary: "日间默认 · 干净浅银底、纯净白卡与利落圆角",
            style_badge: "日间默认",
            preview_wallpaper: "linear-gradient(145deg, #eef1f6 0%, #f6f8fb 100%)",
            tokens: ThemeTokens {
                is_light: true,
                bg: "#edf0f5".into(),
                surface: "#f7f9fc".into(),
                card: "#ffffff".into(),
                card_active: "#e6ebf2".into(),
                border: "rgba(15, 23, 42, 0.08)".into(),
                text: "#111827".into(),
                muted: "#59667a".into(),
                primary: "#0066ff".into(),
                radius_card: "18px".into(),
                radius_btn: "12px".into(),
            },
            extra_css: r#"
.evui-card, .evui-list, .dash-card {
  box-shadow: 0 4px 16px rgba(15, 23, 42, 0.04), 0 1px 2px rgba(15, 23, 42, 0.03);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.hyperos-dark",
            name: "星夜炭",
            summary: "夜间配套 · 干净深炭底色、克制高光层级，清晰不发糊",
            style_badge: "夜间配套",
            preview_wallpaper: "linear-gradient(145deg, #0b0d12 0%, #151923 100%)",
            tokens: ThemeTokens {
                is_light: false,
                bg: "#0b0d12".into(),
                surface: "#12151d".into(),
                card: "#171b24".into(),
                card_active: "#222836".into(),
                border: "rgba(255, 255, 255, 0.085)".into(),
                text: "#f3f5f8".into(),
                muted: "#8f99ab".into(),
                primary: "#2f7cf6".into(),
                radius_card: "18px".into(),
                radius_btn: "12px".into(),
            },
            extra_css: r#"
.evui-card, .evui-list, .dash-card {
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.055), 0 8px 24px rgba(0, 0, 0, 0.32);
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
                card_active: "#eceff4".into(),
                border: "rgba(15, 23, 42, 0.08)".into(),
                text: "#111827".into(),
                muted: "#64748b".into(),
                primary: "#2563eb".into(),
                radius_card: "14px".into(),
                radius_btn: "10px".into(),
            },
            extra_css: r#"
.evui-card, .evui-list {
  box-shadow: 0 2px 10px rgba(15, 23, 42, 0.035);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.v12-obsidian",
            name: "曜石黑",
            summary: "贴近特斯拉原厂中控的深炭灰，极致锐利耐看",
            style_badge: "原厂深色",
            preview_wallpaper: "#0f1013",
            tokens: ThemeTokens {
                is_light: false,
                bg: "#0f1013".into(),
                surface: "#16181d".into(),
                card: "#1c1f26".into(),
                card_active: "#262a33".into(),
                border: "rgba(255, 255, 255, 0.08)".into(),
                text: "#f4f5f7".into(),
                muted: "#9097a5".into(),
                primary: "#3b76f6".into(),
                radius_card: "14px".into(),
                radius_btn: "10px".into(),
            },
            extra_css: r#"
.evui-card, .evui-list {
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.045);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.evui-projection",
            name: "深空蓝",
            summary: "深邃暗蓝底色，高对比科技座舱",
            style_badge: "深邃科技",
            preview_wallpaper: "linear-gradient(145deg, #0a0f1a 0%, #111b2e 100%)",
            tokens: ThemeTokens {
                is_light: false,
                bg: "#0a0f1a".into(),
                surface: "#101726".into(),
                card: "#151f32".into(),
                card_active: "#1e2c45".into(),
                border: "rgba(148, 163, 184, 0.14)".into(),
                text: "#f1f5f9".into(),
                muted: "#8ea2bf".into(),
                primary: "#3b82f6".into(),
                radius_card: "16px".into(),
                radius_btn: "11px".into(),
            },
            extra_css: r#"
.evui-card, .evui-list {
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.06), 0 8px 22px rgba(2, 6, 23, 0.30);
}
"#,
        },
        BuiltinStyleSpec {
            id: "theme.carplay",
            name: "极光玻璃",
            summary: "深色精炼质感与蓝紫光晕，饱满圆角",
            style_badge: "精致暗夜",
            preview_wallpaper: "linear-gradient(145deg, #111421 0%, #191d30 55%, #111421 100%)",
            tokens: ThemeTokens {
                is_light: false,
                bg: "#111421".into(),
                surface: "#181c2c".into(),
                card: "#1f2438".into(),
                card_active: "#2a3049".into(),
                border: "rgba(255, 255, 255, 0.10)".into(),
                text: "#f8fafc".into(),
                muted: "#9ca6be".into(),
                primary: "#0a84ff".into(),
                radius_card: "20px".into(),
                radius_btn: "12px".into(),
            },
            extra_css: r#"
.evui-card, .evui-list {
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.09), 0 10px 26px rgba(0, 0, 0, 0.28);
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
    let (font_scale, font_family) = core.settings.read(|s| {
        (s.appearance.ui_font_scale, s.appearance.ui_font_family.clone())
    });
    let has_custom_font = font_family == "custom"
        && core.cfg.store_root.join("state/appearance/custom_font.otf").is_file();
    let pkg_font_id = font_family
        .strip_prefix("package:")
        .filter(|id| {
            evpkg_spec::is_valid_app_id(id)
                && core
                    .apps
                    .manifest(id)
                    .is_some_and(|m| m.appearance.as_ref().and_then(|a| a.font.as_ref()).is_some())
        });
    render_css(&tokens, extra, font_scale, &font_family, has_custom_font, pkg_font_id)
}

fn font_stack_for(family: &str, has_custom: bool, pkg_font_id: Option<&str>) -> (String, &'static str) {
    const OEM_BASE: &str = r#""UniversalSans", "Universal Sans", "Gotham", "Noto Sans CJK SC", "Noto Sans SC", -apple-system, BlinkMacSystemFont, "PingFang SC", "Helvetica Neue", sans-serif"#;
    if let Some(pkg_id) = pkg_font_id {
        return (
            format!(
                "@font-face {{ font-family: \"EvuiPkgUI\"; src: url(\"pkg-font/{pkg_id}\"); font-display: swap; }}\n"
            ),
            r#""EvuiPkgUI", "UniversalSans", "Noto Sans CJK SC", "Noto Sans SC", sans-serif"#,
        );
    }
    match family {
        "custom" if has_custom => (
            "@font-face { font-family: \"EvuiCustomUI\"; src: url(\"custom-font\"); font-display: swap; }\n".into(),
            r#""EvuiCustomUI", "UniversalSans", "Noto Sans CJK SC", "Noto Sans SC", sans-serif"#,
        ),
        "rounded" => (
            String::new(),
            r#""SF Pro Rounded", "Hiragino Maru Gothic ProN", "MiSans", "HarmonyOS Sans SC", "Noto Sans CJK SC", "Noto Sans SC", sans-serif"#,
        ),
        "serif" => (
            String::new(),
            r#""Noto Serif CJK SC", "Songti SC", "STSong", Georgia, serif"#,
        ),
        "mono" => (
            String::new(),
            r#""JetBrains Mono", "SF Mono", "DejaVu Sans Mono", "Noto Sans CJK SC", "Noto Sans SC", monospace"#,
        ),
        _ => (String::new(), OEM_BASE),
    }
}

fn render_css(
    t: &ThemeTokens,
    extra_css: &str,
    font_scale: u8,
    font_family: &str,
    has_custom_font: bool,
    pkg_font_id: Option<&str>,
) -> String {
    let scale = f32::from(font_scale.clamp(85, 130)) / 100.0;
    let (font_face, font_stack) = font_stack_for(font_family, has_custom_font, pkg_font_id);
    format!(
        "{font_face}:root {{
  color-scheme: {scheme};
  --evui-bg: {}; --evui-surface: {}; --evui-card: {}; --evui-card-active: {}; --evui-border: {};
  --evui-text: {}; --evui-muted: {}; --evui-primary: {}; --evui-radius-card: {}; --evui-radius-btn: {};
  --evui-font: {font_stack}; --evui-font-scale: {scale:.2};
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
        assert_eq!(pick_with_id("theme.hyperos", None, |_| None).0.radius_btn, "12px");
        assert!(pick_with_id("theme.hyperos", Some(true), |_| None).0.is_light);
        assert_eq!(pick_with_id("theme.hyperos", Some(false), |_| None).2, "theme.hyperos-dark");
        assert_eq!(pick_with_id("theme.hyperos-dark", Some(true), |_| None).2, "theme.hyperos");
        assert!(pick_with_id("theme.v12-obsidian", Some(true), |_| None).0.is_light);
        assert!(!pick_with_id("theme.uninstalled", None, |_| None).0.is_light);
        let mut own = pick_with_id("theme.v12-daylight", None, |_| None).0;
        own.bg = "red;} body{display:none".into();
        assert_eq!(pick_with_id("a.theme", None, |_| Some(own.clone())).0.bg, "#0f1013", "unsafe values are not used");
        let css = render_css(&pick_with_id("theme.v12-daylight", None, |_| None).0, "", 112, "custom", true, None);
        assert!(css.contains("--evui-bg: #f3f5f8;"));
        assert!(css.contains("--evui-font-scale: 1.12;"));
        assert!(css.contains("@font-face { font-family: \"EvuiCustomUI\";"));
        let pkg_css = render_css(&pick_with_id("theme.v12-daylight", None, |_| None).0, "", 100, "package:evui.font-wenkai", false, Some("evui.font-wenkai"));
        assert!(pkg_css.contains("url(\"pkg-font/evui.font-wenkai\")"));
    }
}
