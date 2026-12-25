//! Global Car-Grade Theme Engine for EvuiOS Store & all `evuios-sdk` Applications.
//!
//! Serves dynamic `:root` CSS design tokens via `GET /sdk/tesla-v12-oem.css` so switching
//! either one of the 5 built-in themes or any installed `.evpkg` (`kind: "theme"`) theme
//! immediately restyles both the App Store and every installed standalone application.

use std::collections::BTreeMap;

use evpkg_spec::{AppKind, EvpkgManifest, ThemeTokens};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct ThemeCatalogItem {
    pub theme_id: String,
    pub name: String,
    pub author: String,
    pub summary: String,
    pub is_builtin: bool,
    pub installed: bool,
    pub active: bool,
    pub tokens: ThemeTokens,
}

pub fn builtin_themes() -> Vec<(String, String, String, ThemeTokens)> {
    vec![
        (
            "theme.v12-obsidian".into(),
            "V12 原厂曜石黑".into(),
            "特斯拉 V12 经典深空石墨与电光蓝".into(),
            ThemeTokens {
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
        ),
        (
            "theme.v12-daylight".into(),
            "V12 极昼浅白".into(),
            "高对比度防眩光原厂日间浅灰白".into(),
            ThemeTokens {
                is_light: true,
                bg: "#f2f4f8".into(),
                surface: "#ffffff".into(),
                card: "#ffffff".into(),
                card_active: "#e8ebf2".into(),
                border: "rgba(15, 23, 42, 0.09)".into(),
                text: "#0f172a".into(),
                muted: "#64748b".into(),
                primary: "#2563eb".into(),
                radius_card: "14px".into(),
                radius_btn: "10px".into(),
            },
        ),
        (
            "theme.cyber-titanium".into(),
            "Cyber 赛博钛金属".into(),
            "不锈钢冷峻拉丝灰与硬朗几何折角".into(),
            ThemeTokens {
                is_light: false,
                bg: "#121417".into(),
                surface: "#181b1f".into(),
                card: "#20242a".into(),
                card_active: "#2b3139".into(),
                border: "rgba(203, 213, 225, 0.14)".into(),
                text: "#f1f5f9".into(),
                muted: "#94a3b8".into(),
                primary: "#0284c7".into(),
                radius_card: "6px".into(),
                radius_btn: "5px".into(),
            },
        ),
        (
            "theme.plaid-crimson".into(),
            "Plaid 竞速绯红".into(),
            "碳纤维暗夜底色配 Plaid 赛道红强调".into(),
            ThemeTokens {
                is_light: false,
                bg: "#110d10".into(),
                surface: "#191317".into(),
                card: "#221a20".into(),
                card_active: "#2e232b".into(),
                border: "rgba(244, 63, 94, 0.14)".into(),
                text: "#faf5f7".into(),
                muted: "#a3939b".into(),
                primary: "#e11d48".into(),
                radius_card: "14px".into(),
                radius_btn: "10px".into(),
            },
        ),
        (
            "theme.aurora-ocean".into(),
            "极光深海蓝".into(),
            "静谧午夜深蓝氛围与冰川青高光".into(),
            ThemeTokens {
                is_light: false,
                bg: "#0b111e".into(),
                surface: "#101829".into(),
                card: "#162136".into(),
                card_active: "#1f2e4a".into(),
                border: "rgba(56, 189, 248, 0.13)".into(),
                text: "#f0f6fc".into(),
                muted: "#8ba1bd".into(),
                primary: "#0ea5e9".into(),
                radius_card: "16px".into(),
                radius_btn: "10px".into(),
            },
        ),
    ]
}

pub fn list_all_themes(
    active_theme_id: &str,
    installed_manifests: &BTreeMap<String, EvpkgManifest>,
    catalog: &BTreeMap<String, (EvpkgManifest, bool, Option<Vec<u8>>)>,
) -> Vec<ThemeCatalogItem> {
    let mut out = Vec::new();
    for (id, name, summary, tokens) in builtin_themes() {
        out.push(ThemeCatalogItem {
            active: id == active_theme_id,
            theme_id: id,
            name,
            author: "EVUI Official".into(),
            summary,
            is_builtin: true,
            installed: true,
            tokens,
        });
    }

    for (app_id, (cat_m, _, _)) in catalog {
        let m = installed_manifests.get(app_id).unwrap_or(cat_m);
        if m.kind == AppKind::Theme
            && let Some(tokens) = &m.theme_tokens
        {
            let is_inst = installed_manifests.contains_key(app_id);
            out.push(ThemeCatalogItem {
                theme_id: app_id.clone(),
                name: m.name.clone(),
                author: m.author.clone(),
                summary: m.summary.clone(),
                is_builtin: false,
                installed: is_inst,
                active: is_inst && app_id == active_theme_id,
                tokens: tokens.clone(),
            });
        }
    }
    out
}

pub fn resolve_effective_tokens(
    active_theme_id: &str,
    follow_car_day_night: bool,
    car_day_mode: bool,
    installed_manifests: &BTreeMap<String, EvpkgManifest>,
) -> ThemeTokens {
    let target_id = if follow_car_day_night && car_day_mode {
        "theme.v12-daylight"
    } else {
        active_theme_id
    };

    for (id, _, _, tokens) in builtin_themes() {
        if id == target_id {
            return tokens;
        }
    }
    if let Some(m) = installed_manifests.get(target_id)
        && m.kind == AppKind::Theme
        && let Some(t) = &m.theme_tokens
    {
        return t.clone();
    }
    builtin_themes().into_iter().next().unwrap().3
}

pub fn render_global_theme_css(tokens: &ThemeTokens) -> String {
    format!(
        r#"/* EvuiOS Dynamic Global Theme Stylesheet */
:root {{
  --evui-bg: {bg};
  --evui-surface: {surface};
  --evui-card: {card};
  --evui-card-active: {card_active};
  --evui-border: {border};
  --evui-text: {text};
  --evui-muted: {muted};
  --evui-primary: {primary};
  --evui-success: #22c55e;
  --evui-warning: #f59e0b;
  --evui-danger: #ef4444;
  --evui-radius-card: {radius_card};
  --evui-radius-btn: {radius_btn};
}}
* {{ box-sizing: border-box; }}
html, body {{
  margin: 0; padding: 0;
  background: var(--evui-bg);
  color: var(--evui-text);
  font-family: -apple-system, BlinkMacSystemFont, "PingFang SC", "Noto Sans CJK SC", sans-serif;
  font-size: 15px;
  -webkit-font-smoothing: antialiased;
  transition: background-color 160ms ease, color 160ms ease;
  user-select: none;
  -webkit-tap-highlight-color: transparent;
}}
.evui-oem-card {{
  background: var(--evui-card);
  border: 1px solid var(--evui-border);
  border-radius: var(--evui-radius-card);
  padding: 18px 20px;
}}
.evui-oem-btn {{
  min-height: 40px;
  padding: 0 18px;
  border-radius: var(--evui-radius-btn);
  font-size: 14px;
  font-weight: 600;
  border: 1px solid var(--evui-border);
  background: var(--evui-card-active);
  color: var(--evui-text);
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  transition: opacity 120ms ease, transform 80ms ease, background-color 120ms ease;
}}
.evui-oem-btn:hover {{ opacity: 0.92; }}
.evui-oem-btn:active {{ transform: scale(0.97); }}
.evui-oem-btn-primary {{
  background: var(--evui-primary);
  border-color: var(--evui-primary);
  color: #ffffff;
}}
.evui-oem-btn-danger {{
  background: rgba(239, 68, 68, 0.14);
  border-color: rgba(239, 68, 68, 0.35);
  color: #f87171;
}}
"#,
        bg = tokens.bg,
        surface = tokens.surface,
        card = tokens.card,
        card_active = tokens.card_active,
        border = tokens.border,
        text = tokens.text,
        muted = tokens.muted,
        primary = tokens.primary,
        radius_card = tokens.radius_card,
        radius_btn = tokens.radius_btn,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_builtin_and_day_night_follow_tokens() {
        let inst = BTreeMap::new();
        let cyber = resolve_effective_tokens("theme.cyber-titanium", false, true, &inst);
        assert_eq!(cyber.radius_card, "6px");

        let auto_day = resolve_effective_tokens("theme.cyber-titanium", true, true, &inst);
        assert!(auto_day.is_light);
        assert_eq!(auto_day.bg, "#f2f4f8");

        let css = render_global_theme_css(&cyber);
        assert!(css.contains("--evui-radius-card: 6px;"));
        assert!(css.contains("--evui-primary: #0284c7;"));
    }
}
