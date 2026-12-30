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
const TESLA_UI_FONT_CANDIDATES: &[&str] = &[
    "usr/tesla/UI/assets/fonts/Gotham-Book.otf",
    "usr/tesla/UI/assets/fonts/Gotham-Medium.otf",
    "usr/tesla/UI/assets/fonts/GothamSSm-Book.otf",
    "usr/tesla/UI/assets/fonts/GothamSSm-Medium.otf",
    "usr/tesla/UI/assets/fonts/GothamSSm-Medium.ttf",
    "usr/tesla/UI/assets/fonts/UniversalSans-Regular.otf",
    "usr/tesla/UI/assets/fonts/UniversalSans-Regular.ttf",
    "usr/tesla/UI/assets/fonts/UniversalSans-Medium.otf",
    "usr/tesla/UI/assets/fonts/UniversalSans-Medium.ttf",
    "usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

const TESLA_CJK_FONT_CANDIDATES: &[&str] = &[
    "usr/tesla/UI/assets/fonts/NotoSansCJKsc-Regular.otf",
    "usr/tesla/UI/assets/fonts/NotoSansCJKsc-Regular.ttf",
    "usr/tesla/UI/assets/fonts/DroidSansFallback.ttf",
    "usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
];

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
    match slot {
        "all" => {
            restore_all(core);
            let _ = fs::remove_dir_all(&dir);
            let _ = core.settings.change(|s| {
                s.appearance.wallpaper_source = "theme".into();
                s.appearance.accent_override = None;
                s.appearance.card_opacity_percent = 100;
                s.appearance.radius_preset = "theme".into();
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
        restore_usb_chime(&core.cfg.system_root);
        remove_usb_wrap(&core.cfg.system_root);
        let mut g = core.car_skin.inner.lock().unwrap();
        g.current_font_sig = None;
        g.status.mounted = false;
        g.status.covered_files.clear();
        g.status.hot_wrap_staged = false;
        g.status.hot_chime_staged = false;
        g.status.reload_needed = g.current_font_sig != g.last_reloaded_font_sig;
        return Ok(g.status.clone());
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

    if let Some(ref model_src) = app_cfg.car_model_source {
        // Stage declarative car model descriptor in `<run_root>/appearance/model/active.json` for preview & synthesis.
        let model_dir = hot_root.join("model");
        let _ = fs::create_dir_all(&model_dir);
        let _ = fs::write(
            model_dir.join("active.json"),
            serde_json::to_vec(&json!({"source": model_src, "updated_at": core.now()})).unwrap_or_default(),
        );
    } else {
        let _ = fs::remove_dir_all(hot_root.join("model"));
    }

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
    g.current_font_sig = staged_font_sig;
    g.status.mounted = mounted;
    g.status.covered_files = staged_targets;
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

fn stage_usb_wrap(system_root: &Path, png: &[u8]) {
    let Some(usb) = usb_root_if_mounted(system_root) else { return };
    let wraps = usb.join("Wraps");
    if fs::create_dir_all(&wraps).is_ok() {
        let _ = atomic_write(&wraps.join("EvuiOS_Custom.png"), png);
    }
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
            if core.vehicle.snapshot().connected && !core.vehicle.is_parked() {
                return Err("行车中无法立即重载原车界面，请停稳挂 P 挡或选择“下次锁车休眠时生效”".into());
            }
            let _ = core.settings.change(|s| s.appearance.pending_sleep_reload = false);
            core.car_skin.note_intentional_reload(core.now());
            core.car_skin.arm_watchdog("evuios:ui-reload");
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (cfg!(not(target_os = "linux")) || core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                "已完成模拟原车界面重载，新字体/车模已生效".to_owned()
            } else {
                car_system::execute_car_restart(&core.cfg.system_root, car_system::CarRestartKind::UiReload)?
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
        restore_all(core);
        let requires_reload = core.car_skin.status().reload_needed;
        notify_theme_and_state(core);
        return Ok(json!({"requires_reload": requires_reload, "applied": ["reset"]}));
    }
    if let Some(variant) = app_id.strip_prefix("oem:") {
        if !ALLOWED_OEM_VARIANTS.contains(&variant) {
            return Err(format!("不支持的原厂车型外观标识 '{variant}'"));
        }
        let target_val = if variant == "default" { None } else { Some(format!("oem:{variant}")) };
        core.settings
            .change(|s| s.appearance.car_model_source = target_val)
            .map_err(|e| e.to_string())?;
        sync_all(core)?;
        core.bus.send(To::System, "state.changed", json!({}));
        return Ok(json!({"requires_reload": false, "applied": ["car_model"]}));
    }

    let m = core.apps.manifest(app_id).ok_or("该主题或外观包尚未安装")?;
    let want_all = parts.is_empty() || parts.iter().any(|p| p == "all");
    let wants = |k: &str| want_all || parts.iter().any(|p| p == k);
    let mut applied = Vec::new();

    core.settings
        .change(|s| {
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
}
