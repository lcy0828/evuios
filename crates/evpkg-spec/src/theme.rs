//! Colors and sizes a theme may change.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTokens {
    #[serde(default)]
    pub is_light: bool,
    pub bg: String,
    pub surface: String,
    pub card: String,
    pub card_active: String,
    pub border: String,
    pub text: String,
    pub muted: String,
    pub primary: String,
    #[serde(default = "default_radius_card")]
    pub radius_card: String,
    #[serde(default = "default_radius_btn")]
    pub radius_btn: String,
}

fn default_radius_card() -> String {
    "14px".into()
}
fn default_radius_btn() -> String {
    "10px".into()
}

impl Default for ThemeTokens {
    fn default() -> Self {
        Self {
            is_light: false,
            bg: "#111215".into(),
            surface: "#17191e".into(),
            card: "#1e2128".into(),
            card_active: "#282c35".into(),
            border: "rgba(255, 255, 255, 0.08)".into(),
            text: "#f3f4f6".into(),
            muted: "#8e95a2".into(),
            primary: "#3e6ae1".into(),
            radius_card: default_radius_card(),
            radius_btn: default_radius_btn(),
        }
    }
}

impl ThemeTokens {
    /// Token values are substituted into the global stylesheet, so anything that could close the
    /// declaration (`;`, `}`) or load a resource (`url(...)`) is refused.
    pub fn is_safe_css(&self) -> bool {
        [
            &self.bg, &self.surface, &self.card, &self.card_active, &self.border, &self.text,
            &self.muted, &self.primary, &self.radius_card, &self.radius_btn,
        ]
        .into_iter()
        .all(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'#' | b'(' | b')' | b',' | b'.' | b'%' | b' ' | b'-')
                })
                && !v.to_ascii_lowercase().contains("url")
        })
    }
}
