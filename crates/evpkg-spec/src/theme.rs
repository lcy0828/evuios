//! Colors, sizes and declarative zero-code vehicle appearance assets a theme/appearance package may ship.

use serde::{Deserialize, Serialize};

use crate::{is_line, is_safe_rel_path};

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

/// Declarative, zero-code appearance bundle (`evpkg.json` `appearance` block).
/// Contains only static verified assets (wallpapers, car UV wraps, license plates, declarative 3D model
/// variants/meshes, OpenType fonts, PCM lock chimes, and HUD layout presets) — never executable code
/// and never requiring `Cap::Root` from third-party authors.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppearanceSpec {
    /// Bundled desktop wallpaper image (`.png` / `.jpg` / `.jpeg` / `.webp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<String>,
    /// Recommended wallpaper dim overlay (`0..=90`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_percent: Option<u8>,
    /// 3D vehicle UV wrap, license plate texture, and OEM wheel/trim preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub car_wrap: Option<CarWrapSpec>,
    /// 3D vehicle avatar replacement (OEM built-in variant alias or bounded differential mesh).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub car_model: Option<CarModelSpec>,
    /// Global car UI / CJK font assets (`.ttf` / `.otf` / `.ttc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<CarFontSpec>,
    /// Custom vehicle lock chime & UI sound assets (`.wav`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sounds: Option<CarSoundSpec>,
    /// Recommended symbiotic HUD / Power & Regen bar layout preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hud_preset: Option<HudPresetSpec>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarWrapSpec {
    /// UV-unwrapped vehicle body wrap texture (`.png`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_png: Option<String>,
    /// Custom license plate texture (`.png`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plate_png: Option<String>,
    /// Optional 3D rendered preview thumbnail for the store & studio (`.png` / `.webp` / `.jpg`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_image: Option<String>,
    /// Base paint hex color (`#RRGGBB`) for 3D preview lighting/tint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color: Option<String>,
    /// Wheel preset identifier (`sport`, `uberturbine`, `arachnid`, `cyber`, `aero`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wheel_style: Option<String>,
    /// Optional short style badge (e.g. `赛道涂装`, `痛车拉花`, `哑光改色`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarModelSpec {
    /// `"oem_variant"` (maps to an OEM model already inside the car's firmware) or `"pck_patch"` / `"glb_stage"`.
    pub kind: String,
    /// Target OEM variant ID (e.g. `"performance_spoiler"`, `"model_s_plaid"`, `"cybertruck"`, `"roadster"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Static 3D mesh file inside the package (`.glb` or `.mesh`, max 15 MB, <= 30,000 triangles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_file: Option<String>,
    /// Declared triangle count (`1..=30_000`) enforced for MCU2/MCU3 frame-rate safety.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triangle_count: Option<u32>,
    /// Preview image for store & studio cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_image: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarFontSpec {
    /// Primary Latin / numeric UI font (`.ttf` / `.otf` / `.ttc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_font: Option<String>,
    /// Primary Chinese / CJK UI font (`.ttf` / `.otf` / `.ttc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cjk_font: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarSoundSpec {
    /// Custom vehicle lock chime (`.wav`, PCM <= 2 MB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_chime: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HudPresetSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_bar: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_bar_height_px: Option<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<String>,
}

pub const MAX_CAR_MODEL_TRIANGLES: u32 = 30_000;
pub const ALLOWED_OEM_VARIANTS: &[&str] = &[
    "default",
    "performance_spoiler",
    "model_3_highland_perf",
    "model_y_juniper_perf",
    "model_s_plaid",
    "model_x_plaid",
    "cybertruck",
    "roadster",
];

fn is_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
}

impl AppearanceSpec {
    pub fn is_empty(&self) -> bool {
        self.wallpaper.is_none()
            && self.car_wrap.is_none()
            && self.car_model.is_none()
            && self.font.is_none()
            && self.sounds.is_none()
            && self.hud_preset.is_none()
    }

    /// Every package-relative asset path referenced by this appearance bundle.
    pub fn paths(&self) -> Vec<(&'static str, &str)> {
        let mut out = Vec::new();
        if let Some(p) = &self.wallpaper {
            out.push(("appearance.wallpaper", p.as_str()));
        }
        if let Some(w) = &self.car_wrap {
            if let Some(p) = &w.wrap_png {
                out.push(("appearance.car_wrap.wrap_png", p.as_str()));
            }
            if let Some(p) = &w.plate_png {
                out.push(("appearance.car_wrap.plate_png", p.as_str()));
            }
            if let Some(p) = &w.preview_image {
                out.push(("appearance.car_wrap.preview_image", p.as_str()));
            }
        }
        if let Some(m) = &self.car_model {
            if let Some(p) = &m.mesh_file {
                out.push(("appearance.car_model.mesh_file", p.as_str()));
            }
            if let Some(p) = &m.preview_image {
                out.push(("appearance.car_model.preview_image", p.as_str()));
            }
        }
        if let Some(f) = &self.font {
            if let Some(p) = &f.ui_font {
                out.push(("appearance.font.ui_font", p.as_str()));
            }
            if let Some(p) = &f.cjk_font {
                out.push(("appearance.font.cjk_font", p.as_str()));
            }
        }
        if let Some(s) = &self.sounds
            && let Some(p) = &s.lock_chime
        {
            out.push(("appearance.sounds.lock_chime", p.as_str()));
        }
        out
    }

    /// Short list of visual capabilities contained in this package (`theme`, `wallpaper`, `car_wrap`, `car_plate`, `car_model`, `font`, `sound`, `hud`).
    pub fn tags(&self, has_theme: bool) -> Vec<&'static str> {
        let mut out = Vec::new();
        if has_theme {
            out.push("theme");
        }
        if self.wallpaper.is_some() {
            out.push("wallpaper");
        }
        if let Some(w) = &self.car_wrap {
            if w.wrap_png.is_some() || w.base_color.is_some() || w.wheel_style.is_some() {
                out.push("car_wrap");
            }
            if w.plate_png.is_some() {
                out.push("car_plate");
            }
        }
        if self.car_model.is_some() {
            out.push("car_model");
        }
        if self.font.is_some() {
            out.push("font");
        }
        if self.sounds.as_ref().is_some_and(|s| s.lock_chime.is_some()) {
            out.push("sound");
        }
        if self.hud_preset.is_some() {
            out.push("hud");
        }
        out
    }

    pub fn check(&self) -> Result<(), String> {
        let is_raster_img = |p: &str| {
            let l = p.to_ascii_lowercase();
            l.ends_with(".png") || l.ends_with(".jpg") || l.ends_with(".jpeg") || l.ends_with(".webp")
        };
        if self.is_empty() {
            return Err("appearance 至少要包含壁纸、车衣、车模、字体、音效或 HUD 预设中的一项".into());
        }
        if let Some(d) = self.dim_percent
            && d > 90
        {
            return Err("appearance.dim_percent 应为 0 到 90".into());
        }
        for (field, p) in self.paths() {
            if !is_safe_rel_path(p) {
                return Err(format!("{field} 的路径 '{p}' 无效"));
            }
        }
        if let Some(wp) = &self.wallpaper
            && !is_raster_img(wp)
        {
            return Err("桌面壁纸 appearance.wallpaper 仅支持 .png、.jpg、.jpeg 或 .webp 图片".into());
        }
        if let Some(w) = &self.car_wrap {
            if w.wrap_png.is_none() && w.plate_png.is_none() && w.wheel_style.is_none() && w.base_color.is_none() {
                return Err("appearance.car_wrap 至少要提供车衣贴图、车牌贴图、轮毂或底色中的一项".into());
            }
            if let Some(p) = &w.wrap_png
                && !p.to_ascii_lowercase().ends_with(".png")
            {
                return Err("车衣贴图 wrap_png 必须是 .png 文件".into());
            }
            if let Some(p) = &w.plate_png
                && !p.to_ascii_lowercase().ends_with(".png")
            {
                return Err("车牌贴图 plate_png 必须是 .png 文件".into());
            }
            if let Some(p) = &w.preview_image
                && !is_raster_img(p)
            {
                return Err("预览图 preview_image 仅支持 .png、.jpg、.jpeg 或 .webp 图片".into());
            }
            if let Some(c) = &w.base_color
                && !is_hex_color(c)
            {
                return Err("appearance.car_wrap.base_color 应为 #RRGGBB 格式".into());
            }
            if let Some(b) = &w.badge
                && !is_line(b, 12)
            {
                return Err("appearance.car_wrap.badge 最多 12 个字".into());
            }
        }
        if let Some(m) = &self.car_model {
            if let Some(p) = &m.preview_image
                && !is_raster_img(p)
            {
                return Err("车模预览图 preview_image 仅支持 .png、.jpg、.jpeg 或 .webp 图片".into());
            }
            match m.kind.as_str() {
                "oem_variant" => {
                    let Some(v) = m.variant.as_deref() else {
                        return Err("oem_variant 车模必须指定 variant".into());
                    };
                    if !ALLOWED_OEM_VARIANTS.contains(&v) {
                        return Err(format!("不支持的原厂车模标识 '{v}'"));
                    }
                }
                "pck_patch" | "glb_stage" => {
                    let Some(p) = m.mesh_file.as_deref() else {
                        return Err("3D 车模包必须提供 mesh_file".into());
                    };
                    let lower = p.to_ascii_lowercase();
                    if !(lower.ends_with(".glb") || lower.ends_with(".mesh")) {
                        return Err("3D 车模文件 mesh_file 仅支持 .glb 或 .mesh 静态网格格式".into());
                    }
                    let tris = m.triangle_count.unwrap_or(0);
                    if tris == 0 || tris > MAX_CAR_MODEL_TRIANGLES {
                        return Err(format!("3D 车模 triangle_count 需声明且不超过 {MAX_CAR_MODEL_TRIANGLES} 面，保证车机流畅渲染"));
                    }
                }
                other => return Err(format!("不支持的 car_model.kind '{other}'")),
            }
        }
        if let Some(f) = &self.font {
            if f.ui_font.is_none() && f.cjk_font.is_none() {
                return Err("appearance.font 至少要指定 ui_font 或 cjk_font".into());
            }
            for p in [&f.ui_font, &f.cjk_font].into_iter().flatten() {
                let lower = p.to_ascii_lowercase();
                if !(lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc")) {
                    return Err(format!("字体文件 '{p}' 必须是 .ttf、.otf 或 .ttc 格式"));
                }
            }
        }
        if let Some(s) = &self.sounds {
            if s.lock_chime.is_none() {
                return Err("appearance.sounds 至少要指定 lock_chime".into());
            }
            if let Some(p) = &s.lock_chime
                && !p.to_ascii_lowercase().ends_with(".wav")
            {
                return Err("锁车音 lock_chime 必须是 .wav 音频文件".into());
            }
        }
        if let Some(h) = &self.hud_preset {
            if let Some(px) = h.power_bar_height_px
                && !(2..=6).contains(&px)
            {
                return Err("hud_preset.power_bar_height_px 应为 2 到 6".into());
            }
            for w in &h.widgets {
                if !matches!(w.as_str(), "tires" | "power_battery" | "climate_nav") {
                    return Err(format!("不支持的悬浮微卡标识 '{w}'"));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_spec_enforces_triangle_budget_oem_variants_and_safe_paths() {
        let mut spec = AppearanceSpec {
            wallpaper: Some("assets/wp.webp".into()),
            dim_percent: Some(45),
            car_wrap: Some(CarWrapSpec {
                wrap_png: Some("assets/wrap.png".into()),
                plate_png: Some("assets/plate.png".into()),
                base_color: Some("#1e293b".into()),
                wheel_style: Some("uberturbine".into()),
                badge: Some("赛道涂装".into()),
                ..Default::default()
            }),
            car_model: Some(CarModelSpec {
                kind: "oem_variant".into(),
                variant: Some("model_3_highland_perf".into()),
                ..Default::default()
            }),
            font: Some(CarFontSpec {
                ui_font: Some("fonts/ui.otf".into()),
                cjk_font: None,
            }),
            sounds: Some(CarSoundSpec {
                lock_chime: Some("audio/lock.wav".into()),
            }),
            hud_preset: Some(HudPresetSpec {
                power_bar: Some(true),
                power_bar_height_px: Some(3),
                widgets: vec!["tires".into(), "power_battery".into()],
            }),
        };
        assert!(spec.check().is_ok());
        assert_eq!(
            spec.tags(true),
            vec!["theme", "wallpaper", "car_wrap", "car_plate", "car_model", "font", "sound", "hud"]
        );

        // SVG wallpaper is rejected because runtime wallpaper validation requires raster formats.
        spec.wallpaper = Some("assets/wp.svg".into());
        assert!(spec.check().is_err());
        spec.wallpaper = Some("assets/wp.webp".into());

        // Over-budget 3D mesh (> 30,000 triangles) is rejected.
        spec.car_model = Some(CarModelSpec {
            kind: "glb_stage".into(),
            mesh_file: Some("models/highpoly.glb".into()),
            triangle_count: Some(45_000),
            ..Default::default()
        });
        assert!(spec.check().is_err());

        // Bounded 3D mesh (<= 30,000 triangles) passes.
        spec.car_model.as_mut().unwrap().triangle_count = Some(18_500);
        assert!(spec.check().is_ok());

        // Path traversal is rejected.
        spec.wallpaper = Some("../etc/passwd".into());
        assert!(spec.check().is_err());
    }
}
