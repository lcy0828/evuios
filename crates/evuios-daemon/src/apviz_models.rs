//! Universal AMD Ryzen (`INFOZ`) & Intel Atom (`MCU2`) left-screen 3D vehicle model swapper.
//!
//! Clean-room Rust implementation supporting BOTH:
//! 1. **Zero-download built-in OEM swaps**: instant swapping across scenes already present inside
//!    Tesla's `/usr/tesla/UI/assets/ap_visualization.zip` (e.g. Model Y Juniper `Bayberry`,
//!    Model 3 Highland `Model3_High`, `TRON`, `Santa_Sleigh`, 15 OEM 3D wheels via
//!    `wheel_model_path_override`, and Performance red brake calipers).
//! 2. **Community `apviz.json` v1 repositories**: subscribe to public GitHub/HTTPS model catalogs
//!    (e.g. `DooperJ/tesla-apviz-models`, `282931ok/tesla-apviz-models-all`), verify SHA-256 and
//!    `Ego/`+`.import/` path confinement for every differential asset, merge in tmpfs without
//!    re-compressing unchanged entries (< 0.4s for 155 MB), and bind-mount in memory via
//!    [`crate::cover`].
//!
//! Safety & reliability invariants:
//! - Never writes to `/usr/tesla/` (read-only `dm-verity` rootfs).
//! - Always unmounts any prior overlay before opening the stock `ap_visualization.zip`, so merges
//!   never compound stale state.
//! - Requires stationary/parked vehicle state before restarting `apviz` on a real car.
//! - Runs an 18-second `/var/log/apviz/current` `drawn frames:` FPS heartbeat watchdog after
//!   `sv restart apviz`; automatically unmounts and restores stock if rendering fails to recover.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::is_safe_rel_path;
use flate2::Crc;
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::bus::To;
use crate::core::Core;
use crate::{cover, fetch};

pub const BASE_ZIP_REL: &str = "usr/tesla/UI/assets/ap_visualization.zip";
const APVIZ_LOG_REL: &str = "var/log/apviz/current";
const GODOT_BIN_REL: &str = "usr/bin/godot";
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(18);
const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const MAX_SINGLE_FILE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_MODEL_BYTES: usize = 128 * 1024 * 1024;
const MAX_REPOS: usize = 8;

pub const DEFAULT_APVIZ_REPOS: &[&str] = &[
    "https://raw.githubusercontent.com/DooperJ/tesla-apviz-models/main/apviz.json",
    "https://raw.githubusercontent.com/282931ok/tesla-apviz-models-all/main/apviz.json",
];

// ---------------------------------------------------------------- public types & manager

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuiltinSceneInfo {
    pub id: String,
    pub path: String,
    pub title: String,
    pub subtitle: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuiltinWheelInfo {
    pub id: String,
    pub path: String,
    pub title: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApvizProbe {
    pub available: bool,
    pub simulated: bool,
    pub godot_present: bool,
    pub platform_label: String,
    pub base_zip_path: String,
    pub base_size_bytes: u64,
    pub base_sha256: Option<String>,
    pub entry_count: usize,
    pub builtin_scenes: Vec<BuiltinSceneInfo>,
    pub builtin_wheels: Vec<BuiltinWheelInfo>,
    pub has_perf_calipers: bool,
    pub live_fps: Option<f64>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ActiveApvizSwap {
    /// `"builtin"` or `"remote"`.
    pub kind: String,
    pub title: String,
    pub target_slot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wheel_path: Option<String>,
    pub red_calipers: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_url: Option<String>,
    pub applied_at: u64,
    pub mounted: bool,
    pub simulated: bool,
    pub watchdog_fps: Option<f64>,
    pub override_count: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApvizModelFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApvizModelRequires {
    #[serde(default)]
    pub cars: Vec<String>,
    #[serde(default)]
    pub base_sha256: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApvizRemoteModel {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub requires: ApvizModelRequires,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub pictures: Vec<String>,
    #[serde(default)]
    pub files: Vec<ApvizModelFile>,
    #[serde(default)]
    pub needs: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApvizCatalogFile {
    pub format: u32,
    #[serde(default)]
    pub models: Vec<ApvizRemoteModel>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncedRepo {
    pub url: String,
    pub label: String,
    pub synced_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub models: Vec<ApvizRemoteModel>,
}

#[derive(Default)]
struct ManagerInner {
    cached_probe: Option<(Instant, ApvizProbe)>,
    active: Option<ActiveApvizSwap>,
    repos: Vec<SyncedRepo>,
    last_error: Option<String>,
    busy: bool,
}

#[derive(Default)]
pub struct ApvizManager {
    inner: Mutex<ManagerInner>,
    /// Serializes mount, merge, restart, and unmount operations.
    pub op_lock: Mutex<()>,
}

impl ApvizManager {
    pub fn is_active(&self) -> bool {
        self.inner.lock().unwrap().active.is_some()
    }

    pub fn active_swap(&self) -> Option<ActiveApvizSwap> {
        self.inner.lock().unwrap().active.clone()
    }

    pub fn invalidate_probe(&self) {
        self.inner.lock().unwrap().cached_probe = None;
    }
}

// ---------------------------------------------------------------- paths & helpers

pub fn work_dir(core: &Core) -> PathBuf {
    core.cfg.run_root.join("apviz")
}

fn cache_root(core: &Core) -> PathBuf {
    core.cfg.store_root.join("apviz-cache")
}

fn catalog_cache_path(core: &Core) -> PathBuf {
    core.cfg.store_root.join("state/apviz-catalog.json")
}

fn stock_zip_path(core: &Core) -> PathBuf {
    core.cfg.system_root.join(BASE_ZIP_REL)
}

fn sim_base_zip_path(core: &Core) -> PathBuf {
    // Keep OUTSIDE `work_dir(core)` so `cover::clear(&work_dir)` never erases the mock stock zip.
    core.cfg.run_root.join("apviz-sim-base.zip")
}

fn is_real_apviz_host(core: &Core) -> bool {
    !core.cfg.dev && cfg!(target_os = "linux") && stock_zip_path(core).is_file()
}

pub fn default_repo_list() -> Vec<String> {
    DEFAULT_APVIZ_REPOS.iter().map(|s| (*s).to_owned()).collect()
}

/// Normalize a user-provided community repository URL into a direct `apviz.json` URL.
/// Supports `https://github.com/<owner>/<repo>`, `/tree/<branch>`, `/blob/<branch>/apviz.json`,
/// and direct HTTPS `apviz.json` URLs.
pub fn normalize_repo_url(raw: &str, allow_file: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return Err("订阅源地址格式无效".into());
    }
    if trimmed.starts_with("file://") {
        if allow_file {
            return Ok(trimmed.to_owned());
        }
        return Err("仅支持 HTTPS 模型仓库地址".into());
    }
    if !trimmed.starts_with("https://") {
        return Err("模型仓库地址必须以 https:// 开头".into());
    }
    if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = rest.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() == 2 {
            let repo = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
            return Ok(format!("https://raw.githubusercontent.com/{}/{}/main/apviz.json", parts[0], repo));
        }
        if parts.len() >= 4 && (parts[2] == "tree" || parts[2] == "blob") {
            let branch = parts[3];
            let tail = if parts.len() > 4 { parts[4..].join("/") } else { "apviz.json".into() };
            let tail = if tail.ends_with(".json") { tail } else { format!("{tail}/apviz.json") };
            return Ok(format!("https://raw.githubusercontent.com/{}/{}/{}/{}", parts[0], parts[1], branch, tail));
        }
    }
    if trimmed.ends_with('/') {
        Ok(format!("{trimmed}apviz.json"))
    } else if !trimmed.ends_with(".json") {
        Ok(format!("{trimmed}/apviz.json"))
    } else {
        Ok(trimmed.to_owned())
    }
}

fn repo_display_label(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("https://raw.githubusercontent.com/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() >= 2 {
            return format!("{}/{}", parts[0], parts[1]);
        }
    }
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("file://"))
        .unwrap_or(url)
        .split('/')
        .take(3)
        .collect::<Vec<_>>()
        .join("/")
}

/// Strictly confine community differential zip entries to `Ego/` and `.import/` so third-party
/// models can never replace Godot world shaders, UI overlays, or core scripts.
pub fn is_safe_apviz_entry_path(rel: &str) -> bool {
    if rel.is_empty() || rel.len() > 240 || !is_safe_rel_path(rel) {
        return false;
    }
    rel.starts_with("Ego/") || rel.starts_with(".import/")
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut f = BufReader::with_capacity(256 * 1024, File::open(path)?);
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

// ---------------------------------------------------------------- pure-Rust fast passthrough ZIP engine

#[derive(Clone, Debug)]
pub struct ZipEntry {
    pub name: String,
    pub version_made_by: u16,
    pub version_needed: u16,
    pub flags: u16,
    pub method: u16,
    pub mod_time: u16,
    pub mod_date: u16,
    pub crc32: u32,
    pub comp_size: u32,
    pub uncomp_size: u32,
    pub ext_attr: u32,
    pub local_offset: u32,
}

#[derive(Clone, Debug, Default)]
pub struct MergeStats {
    pub kept_entries: usize,
    pub replaced_entries: usize,
    pub added_entries: usize,
    pub output_bytes: u64,
}

fn u16_le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn u32_le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Read only the Central Directory of a ZIP archive (< 5 ms even on 155 MB `ap_visualization.zip`).
pub fn read_central_directory(path: &Path) -> Result<Vec<ZipEntry>, String> {
    let mut f = File::open(path).map_err(|e| format!("无法打开资源包 {}：{e}", path.display()))?;
    let file_len = f.metadata().map_err(|e| format!("读取文件大小失败：{e}"))?.len();
    if file_len < 22 {
        return Err("ZIP 资源包过短，格式无效".into());
    }
    let tail_len = file_len.min(65_557) as usize;
    f.seek(SeekFrom::End(-(tail_len as i64))).map_err(|e| format!("定位 ZIP 目录失败：{e}"))?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail).map_err(|e| format!("读取 ZIP 尾部失败：{e}"))?;

    // Scan backwards for EOCD signature PK\x05\x06 whose comment length reaches EOF.
    let mut eocd_off = None;
    let mut i = tail_len.saturating_sub(22);
    loop {
        if tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let comment_len = u16_le(&tail[i + 20..i + 22]) as usize;
            if i + 22 + comment_len == tail_len {
                eocd_off = Some(i);
                break;
            }
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    let eocd = eocd_off.ok_or("未找到有效 ZIP 中央目录结尾（EOCD）")?;
    let total_entries = u16_le(&tail[eocd + 10..eocd + 12]) as usize;
    let cd_size = u32_le(&tail[eocd + 12..eocd + 16]) as usize;
    let cd_offset = u32_le(&tail[eocd + 16..eocd + 20]) as u64;
    if cd_offset == u32::MAX as u64 || cd_size == u32::MAX as usize || total_entries == u16::MAX as usize {
        return Err("不支持超出 4 GB 的 ZIP64 资源包".into());
    }
    if cd_offset.saturating_add(cd_size as u64) > file_len {
        return Err("ZIP 中央目录偏移越界".into());
    }
    f.seek(SeekFrom::Start(cd_offset)).map_err(|e| format!("定位 ZIP 中央目录失败：{e}"))?;
    let mut cd = vec![0u8; cd_size];
    f.read_exact(&mut cd).map_err(|e| format!("读取 ZIP 中央目录失败：{e}"))?;

    let mut entries = Vec::with_capacity(total_entries);
    let mut pos = 0usize;
    for _ in 0..total_entries {
        if pos + 46 > cd.len() || cd[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err("ZIP 中央目录条目损坏".into());
        }
        let name_len = u16_le(&cd[pos + 28..pos + 30]) as usize;
        let extra_len = u16_le(&cd[pos + 30..pos + 32]) as usize;
        let comment_len = u16_le(&cd[pos + 32..pos + 34]) as usize;
        if pos + 46 + name_len + extra_len + comment_len > cd.len() {
            return Err("ZIP 中央目录条目长度越界".into());
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..pos + 46 + name_len]).into_owned();
        entries.push(ZipEntry {
            name,
            version_made_by: u16_le(&cd[pos + 4..pos + 6]),
            version_needed: u16_le(&cd[pos + 6..pos + 8]),
            flags: u16_le(&cd[pos + 8..pos + 10]),
            method: u16_le(&cd[pos + 10..pos + 12]),
            mod_time: u16_le(&cd[pos + 12..pos + 14]),
            mod_date: u16_le(&cd[pos + 14..pos + 16]),
            crc32: u32_le(&cd[pos + 16..pos + 20]),
            comp_size: u32_le(&cd[pos + 20..pos + 24]),
            uncomp_size: u32_le(&cd[pos + 24..pos + 28]),
            ext_attr: u32_le(&cd[pos + 38..pos + 42]),
            local_offset: u32_le(&cd[pos + 42..pos + 46]),
        });
        pos += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// Extract & CRC-verify a single entry from a ZIP archive (supports STORE=0 and DEFLATE=8).
pub fn read_entry_bytes(path: &Path, entry: &ZipEntry) -> Result<Vec<u8>, String> {
    if entry.uncomp_size as usize > MAX_SINGLE_FILE_BYTES {
        return Err(format!("ZIP 条目 {} 超过 32 MB 限制", entry.name));
    }
    let mut f = File::open(path).map_err(|e| format!("打开 ZIP 失败：{e}"))?;
    f.seek(SeekFrom::Start(u64::from(entry.local_offset)))
        .map_err(|e| format!("定位 ZIP 条目失败：{e}"))?;
    let mut lfh = [0u8; 30];
    f.read_exact(&mut lfh).map_err(|e| format!("读取本地文件头失败：{e}"))?;
    if lfh[0..4] != [0x50, 0x4b, 0x03, 0x04] {
        return Err(format!("ZIP 条目 {} 本地文件头签名无效", entry.name));
    }
    let l_name_len = u16_le(&lfh[26..28]) as i64;
    let l_extra_len = u16_le(&lfh[28..30]) as i64;
    f.seek(SeekFrom::Current(l_name_len + l_extra_len))
        .map_err(|e| format!("跳过本地头扩展失败：{e}"))?;

    let mut comp = vec![0u8; entry.comp_size as usize];
    f.read_exact(&mut comp).map_err(|e| format!("读取条目数据失败：{e}"))?;

    let raw = match entry.method {
        0 => comp,
        8 => {
            let mut dec = DeflateDecoder::new(&comp[..]);
            let mut out = Vec::with_capacity(entry.uncomp_size as usize);
            dec.read_to_end(&mut out).map_err(|e| format!("解压 {} 失败：{e}", entry.name))?;
            out
        }
        other => return Err(format!("不支持的 ZIP 压缩算法 {other}")),
    };
    let mut crc = Crc::new();
    crc.update(&raw);
    if crc.sum() != entry.crc32 {
        return Err(format!("ZIP 条目 {} CRC32 校验不匹配", entry.name));
    }
    Ok(raw)
}

fn write_local_header(w: &mut impl Write, e: &ZipEntry) -> io::Result<()> {
    let name_bytes = e.name.as_bytes();
    let mut h = [0u8; 30];
    h[0..4].copy_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
    h[4..6].copy_from_slice(&e.version_needed.to_le_bytes());
    // Clear bit 3 (data descriptor) because exact crc/sizes are written directly here.
    h[6..8].copy_from_slice(&(e.flags & !0x0008).to_le_bytes());
    h[8..10].copy_from_slice(&e.method.to_le_bytes());
    h[10..12].copy_from_slice(&e.mod_time.to_le_bytes());
    h[12..14].copy_from_slice(&e.mod_date.to_le_bytes());
    h[14..18].copy_from_slice(&e.crc32.to_le_bytes());
    h[18..22].copy_from_slice(&e.comp_size.to_le_bytes());
    h[22..26].copy_from_slice(&e.uncomp_size.to_le_bytes());
    h[26..28].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    h[28..30].copy_from_slice(&0u16.to_le_bytes());
    w.write_all(&h)?;
    w.write_all(name_bytes)
}

fn write_central_header(w: &mut impl Write, e: &ZipEntry) -> io::Result<()> {
    let name_bytes = e.name.as_bytes();
    let mut h = [0u8; 46];
    h[0..4].copy_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
    h[4..6].copy_from_slice(&e.version_made_by.to_le_bytes());
    h[6..8].copy_from_slice(&e.version_needed.to_le_bytes());
    h[8..10].copy_from_slice(&(e.flags & !0x0008).to_le_bytes());
    h[10..12].copy_from_slice(&e.method.to_le_bytes());
    h[12..14].copy_from_slice(&e.mod_time.to_le_bytes());
    h[14..16].copy_from_slice(&e.mod_date.to_le_bytes());
    h[16..20].copy_from_slice(&e.crc32.to_le_bytes());
    h[20..24].copy_from_slice(&e.comp_size.to_le_bytes());
    h[24..28].copy_from_slice(&e.uncomp_size.to_le_bytes());
    h[28..30].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    h[38..42].copy_from_slice(&e.ext_attr.to_le_bytes());
    h[42..46].copy_from_slice(&e.local_offset.to_le_bytes());
    w.write_all(&h)?;
    w.write_all(name_bytes)
}

fn write_eocd(w: &mut impl Write, count: usize, cd_size: u32, cd_offset: u32) -> io::Result<()> {
    let mut h = [0u8; 22];
    h[0..4].copy_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
    let cnt = u16::try_from(count).map_err(|_| io::Error::other("ZIP 条目数量超过 65535 上限"))?;
    h[8..10].copy_from_slice(&cnt.to_le_bytes());
    h[10..12].copy_from_slice(&cnt.to_le_bytes());
    h[12..16].copy_from_slice(&cd_size.to_le_bytes());
    h[16..20].copy_from_slice(&cd_offset.to_le_bytes());
    w.write_all(&h)
}

/// Stream-merge `overrides` onto `base_path`, copying all untouched compressed entries raw byte-for-byte
/// (no decompression or re-compression of unchanged entries) and writing overridden/new entries STORED.
pub fn merge_zip(
    base_path: &Path,
    out_path: &Path,
    overrides: &BTreeMap<String, Vec<u8>>,
) -> Result<MergeStats, String> {
    let base_entries = read_central_directory(base_path)?;
    if let Some(p) = out_path.parent() {
        fs::create_dir_all(p).map_err(|e| format!("创建临时目录失败：{e}"))?;
    }
    let tmp_path = out_path.with_extension(format!("tmp.{}", std::process::id()));
    let mut reader = BufReader::with_capacity(256 * 1024, File::open(base_path).map_err(|e| format!("打开原厂资源包失败：{e}"))?);
    let out_file = File::create(&tmp_path).map_err(|e| format!("创建合成资源包失败：{e}"))?;
    let mut writer = BufWriter::with_capacity(256 * 1024, out_file);

    let mut out_entries: Vec<ZipEntry> = Vec::with_capacity(base_entries.len() + overrides.len());
    let mut offset: u64 = 0;
    let mut replaced_names = BTreeSet::new();
    let mut stats = MergeStats::default();

    for entry in &base_entries {
        if overrides.contains_key(&entry.name) {
            replaced_names.insert(entry.name.clone());
            stats.replaced_entries += 1;
            continue;
        }
        // Locate exact payload start in base zip via its local file header.
        reader
            .seek(SeekFrom::Start(u64::from(entry.local_offset)))
            .map_err(|e| format!("定位原厂条目失败：{e}"))?;
        let mut lfh = [0u8; 30];
        reader.read_exact(&mut lfh).map_err(|e| format!("读取本地头失败：{e}"))?;
        if lfh[0..4] != [0x50, 0x4b, 0x03, 0x04] {
            return Err(format!("原厂资源包条目 {} 本地头损坏", entry.name));
        }
        let skip = u64::from(u16_le(&lfh[26..28])) + u64::from(u16_le(&lfh[28..30]));
        reader.seek(SeekFrom::Current(skip as i64)).map_err(|e| format!("跳过本地头失败：{e}"))?;

        let mut new_e = entry.clone();
        new_e.local_offset = u32::try_from(offset).map_err(|_| "合成资源包超过 4 GB 上限".to_owned())?;
        write_local_header(&mut writer, &new_e).map_err(|e| format!("写入本地头失败：{e}"))?;
        offset += 30 + new_e.name.len() as u64;

        let copied = io::copy(&mut (&mut reader).take(u64::from(entry.comp_size)), &mut writer)
            .map_err(|e| format!("复制原厂条目 {} 失败：{e}", entry.name))?;
        if copied != u64::from(entry.comp_size) {
            return Err(format!("原厂条目 {} 复制不完整", entry.name));
        }
        offset += copied;
        out_entries.push(new_e);
        stats.kept_entries += 1;
    }

    for (name, data) in overrides {
        let len_u32 = u32::try_from(data.len()).map_err(|_| format!("条目 {name} 过大"))?;
        let mut crc = Crc::new();
        crc.update(data);
        let new_e = ZipEntry {
            name: name.clone(),
            version_made_by: 20,
            version_needed: 20,
            flags: 0,
            method: 0, // STORED for instant zero-CPU Godot loading
            mod_time: 0,
            mod_date: 0x5421,
            crc32: crc.sum(),
            comp_size: len_u32,
            uncomp_size: len_u32,
            ext_attr: 0o100644 << 16,
            local_offset: u32::try_from(offset).map_err(|_| "合成资源包超过 4 GB 上限".to_owned())?,
        };
        write_local_header(&mut writer, &new_e).map_err(|e| format!("写入新条目头失败：{e}"))?;
        writer.write_all(data).map_err(|e| format!("写入新条目数据失败：{e}"))?;
        offset += 30 + new_e.name.len() as u64 + u64::from(len_u32);
        if !replaced_names.contains(name) {
            stats.added_entries += 1;
        }
        out_entries.push(new_e);
    }

    let cd_offset = u32::try_from(offset).map_err(|_| "中央目录偏移超过 4 GB".to_owned())?;
    let mut cd_bytes = 0u64;
    for e in &out_entries {
        write_central_header(&mut writer, e).map_err(|e| format!("写入中央目录失败：{e}"))?;
        cd_bytes += 46 + e.name.len() as u64;
    }
    let cd_size = u32::try_from(cd_bytes).map_err(|_| "中央目录过大".to_owned())?;
    write_eocd(&mut writer, out_entries.len(), cd_size, cd_offset)
        .map_err(|e| format!("写入 ZIP 结束标记失败：{e}"))?;
    writer.flush().map_err(|e| format!("刷新合成资源包失败：{e}"))?;
    let inner = writer.into_inner().map_err(|e| format!("关闭合成资源包失败：{e}"))?;
    let _ = inner.sync_all();
    drop(inner);

    stats.output_bytes = offset + cd_bytes + 22;
    fs::rename(&tmp_path, out_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("保存合成资源包失败：{e}")
    })?;
    Ok(stats)
}

/// Build a fresh STORED ZIP file from an in-memory file map (used for simulator mock & unit tests).
pub fn write_minimal_zip(out_path: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<(), String> {
    if let Some(p) = out_path.parent() {
        fs::create_dir_all(p).map_err(|e| format!("创建目录失败：{e}"))?;
    }
    let mut writer = BufWriter::new(File::create(out_path).map_err(|e| format!("创建 ZIP 失败：{e}"))?);
    let mut entries = Vec::with_capacity(files.len());
    let mut offset = 0u64;
    for (name, data) in files {
        let len_u32 = u32::try_from(data.len()).map_err(|_| "条目过大".to_owned())?;
        let mut crc = Crc::new();
        crc.update(data);
        let e = ZipEntry {
            name: name.clone(),
            version_made_by: 20,
            version_needed: 20,
            flags: 0,
            method: 0,
            mod_time: 0,
            mod_date: 0x5421,
            crc32: crc.sum(),
            comp_size: len_u32,
            uncomp_size: len_u32,
            ext_attr: 0o100644 << 16,
            local_offset: offset as u32,
        };
        write_local_header(&mut writer, &e).map_err(|e| e.to_string())?;
        writer.write_all(data).map_err(|e| e.to_string())?;
        offset += 30 + e.name.len() as u64 + u64::from(len_u32);
        entries.push(e);
    }
    let cd_offset = offset as u32;
    let mut cd_size = 0u32;
    for e in &entries {
        write_central_header(&mut writer, e).map_err(|e| e.to_string())?;
        cd_size += (46 + e.name.len()) as u32;
    }
    write_eocd(&mut writer, entries.len(), cd_size, cd_offset).map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- Godot .tscn patcher

/// Patch a Godot `.tscn` Ego scene to force a specific 3D wheel scene via `wheel_model_path_override`.
pub fn patch_tscn_wheel(content: &str, wheel_path: &str) -> String {
    let clean = wheel_path.trim_start_matches("res://");
    let override_line = format!("wheel_model_path_override = \"res://{clean}\"");
    let mut out: Vec<String> = Vec::new();
    let mut replaced = false;
    for line in content.lines() {
        if !replaced && line.trim_start().starts_with("wheel_model_path_override") {
            out.push(override_line.clone());
            replaced = true;
            continue;
        }
        if !replaced && line.trim_start().starts_with("wheel_type =") {
            out.push(override_line.clone());
            replaced = true;
        }
        out.push(line.to_owned());
    }
    if !replaced {
        // Insert immediately after the root [node ...] section header if wheel_type wasn't listed.
        let mut inserted = Vec::with_capacity(out.len() + 1);
        for line in out {
            let is_root = !replaced && line.starts_with("[node ") && !line.contains("parent=");
            inserted.push(line);
            if is_root {
                inserted.push(override_line.clone());
                replaced = true;
            }
        }
        out = inserted;
    }
    let mut joined = out.join("\n");
    if content.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

/// Patch standard brake caliper `.tscn` references inside an Ego `.tscn` to Performance red calipers
/// when `Ego/Brakes/Brakes_Perf_F.tscn` / `Brakes_Perf_R.tscn` exist in the car's base pack.
pub fn patch_tscn_red_calipers(content: &str, has_perf_f: bool, has_perf_r: bool) -> String {
    let mut res = content.to_owned();
    if has_perf_f {
        for cand in [
            "res://Ego/Brakes/Brakes_F.tscn",
            "res://Ego/Brakes/Brakes_Base_F.tscn",
            "res://Ego/Brakes/Brakes_Standard_F.tscn",
            "res://Ego/Brakes/Brakes_3_F.tscn",
            "res://Ego/Brakes/Brakes_Y_F.tscn",
        ] {
            res = res.replace(cand, "res://Ego/Brakes/Brakes_Perf_F.tscn");
        }
    }
    if has_perf_r {
        for cand in [
            "res://Ego/Brakes/Brakes_R.tscn",
            "res://Ego/Brakes/Brakes_Base_R.tscn",
            "res://Ego/Brakes/Brakes_Standard_R.tscn",
            "res://Ego/Brakes/Brakes_3_R.tscn",
            "res://Ego/Brakes/Brakes_Y_R.tscn",
        ] {
            res = res.replace(cand, "res://Ego/Brakes/Brakes_Perf_R.tscn");
        }
    }
    res
}

// ---------------------------------------------------------------- built-in metadata & probing

fn describe_builtin_scene(path: &str) -> Option<BuiltinSceneInfo> {
    let (id, title, subtitle) = match path {
        "Ego/Bayberry/Bayberry.tscn" => ("bayberry", "Model Y 焕新版（Bayberry）", "原厂 2025+ 漫反射贯穿尾灯 SUV 模型"),
        "Ego/3_High/Model3_High.tscn" => ("model3_high", "Model 3 焕新版（Highland）", "原厂 2024+ 锐利大灯运动轿跑模型"),
        "Ego/Y_High/ModelY_High.tscn" => ("modely_high", "Model Y 经典高精版", "原厂高模 Model Y 车身"),
        "Ego/Y/Model_Y_High.tscn" => ("model_y", "Model Y 标准版", "原厂标准 Model Y 模型"),
        "Ego/3/Model_3.tscn" => ("model_3", "Model 3 经典版", "原厂经典 Model 3 模型"),
        "Ego/TRON/Tron.tscn" => ("tron", "创战纪光轮战车（TRON）", "特斯拉原厂彩蛋 · 发光赛博战车"),
        "Ego/Santa_Sleigh/Santa_Sleigh.tscn" => ("santa", "圣诞老人雪橇（Model 3）", "特斯拉原厂节日彩蛋模型"),
        "Ego/Santa_Sleigh_Y/Santa_Sleigh_Y.tscn" => ("santa_y", "圣诞老人雪橇（Model Y）", "特斯拉原厂节日彩蛋 SUV 模型"),
        _ => return None,
    };
    Some(BuiltinSceneInfo {
        id: id.into(),
        path: path.into(),
        title: title.into(),
        subtitle: subtitle.into(),
    })
}

fn describe_builtin_wheel(path: &str) -> Option<BuiltinWheelInfo> {
    if !path.starts_with("Ego/Wheels/Wheel_") || !path.ends_with(".tscn") {
        return None;
    }
    let stem = path.strip_prefix("Ego/Wheels/Wheel_")?.strip_suffix(".tscn")?;
    let title = match stem {
        "Uberturbine" => "21 寸涡轮熏黑（Uberturbine）",
        "ZeroG" => "20 寸赛道 Zero-G 锻造",
        "Induction" => "20 寸感应涡轮（Induction）",
        "Apollo" => "19 寸阿波罗（Apollo）",
        "Gemini" => "19 寸双子星（Gemini）",
        "Gemini_Dark" => "19 寸双子星熏黑",
        "Stiletto_Dark" => "20 寸运动熏黑（Stiletto Dark）",
        "Stiletto_Silver" => "20 寸运动银色（Stiletto）",
        "Stiletto_Refresh" => "19 寸焕新运动轮毂",
        "Stiletto_Armor_Black" => "焕新暗影战甲轮毂",
        "Pinwheel_Refresh" => "18 寸焕新光子低风阻",
        "Pinwheel" => "18 寸经典低风阻（Aero）",
        "Warp" => "20 寸 Performance 曲速锻造",
        "Nova" => "19 寸新星轮毂（Nova）",
        "Photon" => "18 寸光子轮毂（Photon）",
        _ => stem,
    };
    Some(BuiltinWheelInfo {
        id: stem.to_ascii_lowercase(),
        path: path.into(),
        title: title.into(),
    })
}

fn ensure_sim_base_zip(core: &Core) -> Result<PathBuf, String> {
    let p = sim_base_zip_path(core);
    if p.is_file() {
        return Ok(p);
    }
    let mut files = BTreeMap::new();
    let sample_tscn = |name: &str| {
        format!(
            "[gd_scene load_steps=3 format=2]\n\
             [ext_resource path=\"res://Ego/Brakes/Brakes_F.tscn\" type=\"PackedScene\" id=1]\n\
             [ext_resource path=\"res://Ego/Brakes/Brakes_R.tscn\" type=\"PackedScene\" id=2]\n\
             [node name=\"{name}\" type=\"Spatial\"]\n\
             wheel_type = 0\n"
        )
        .into_bytes()
    };
    for (path, name) in [
        ("Ego/Bayberry/Bayberry.tscn", "Bayberry"),
        ("Ego/3_High/Model3_High.tscn", "Model3_High"),
        ("Ego/Y_High/ModelY_High.tscn", "ModelY_High"),
        ("Ego/Y/Model_Y_High.tscn", "Model_Y_High"),
        ("Ego/3/Model_3.tscn", "Model_3"),
        ("Ego/TRON/Tron.tscn", "Tron"),
        ("Ego/Santa_Sleigh_Y/Santa_Sleigh_Y.tscn", "Santa_Sleigh_Y"),
    ] {
        files.insert(path.into(), sample_tscn(name));
    }
    for w in [
        "Wheel_Uberturbine",
        "Wheel_ZeroG",
        "Wheel_Induction",
        "Wheel_Apollo",
        "Wheel_Gemini",
        "Wheel_Stiletto_Dark",
        "Wheel_Stiletto_Silver",
        "Wheel_Stiletto_Refresh",
        "Wheel_Stiletto_Armor_Black",
        "Wheel_Pinwheel_Refresh",
    ] {
        files.insert(format!("Ego/Wheels/{w}.tscn"), b"[gd_scene format=2]\n[node name=\"Wheel\" type=\"Spatial\"]\n".to_vec());
    }
    files.insert("Ego/Brakes/Brakes_F.tscn".into(), b"[gd_scene format=2]\n".to_vec());
    files.insert("Ego/Brakes/Brakes_R.tscn".into(), b"[gd_scene format=2]\n".to_vec());
    files.insert("Ego/Brakes/Brakes_Perf_F.tscn".into(), b"[gd_scene format=2]\n".to_vec());
    files.insert("Ego/Brakes/Brakes_Perf_R.tscn".into(), b"[gd_scene format=2]\n".to_vec());
    write_minimal_zip(&p, &files)?;
    Ok(p)
}

fn parse_latest_fps(log_text: &str) -> Option<f64> {
    for line in log_text.lines().rev() {
        if let Some(idx) = line.find("avg frame rate:") {
            let num_str = line[idx + "avg frame rate:".len()..]
                .trim()
                .split_whitespace()
                .next()?;
            if let Ok(v) = num_str.parse::<f64>()
                && v.is_finite()
                && v > 0.0
            {
                return Some((v * 10.0).round() / 10.0);
            }
        }
    }
    None
}

fn read_live_apviz_fps(system_root: &Path) -> Option<f64> {
    let p = system_root.join(APVIZ_LOG_REL);
    let mut f = File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(16 * 1024);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    parse_latest_fps(&text)
}

fn detect_platform_label(system_root: &Path, simulated: bool) -> String {
    if simulated {
        return "AMD Ryzen / Intel MCU2 通用（模拟预览）".into();
    }
    if let Ok(cpu) = fs::read_to_string(system_root.join("proc/cpuinfo")) {
        if cpu.contains("Ryzen") || cpu.contains("AMD") {
            return "AMD Ryzen（INFOZ · Godot 3.2.2）".into();
        }
        if cpu.contains("Atom") || cpu.contains("Intel") {
            return "Intel Atom（MCU2 · Godot 3.2.2）".into();
        }
    }
    "Tesla Linux（Godot 3.2.2）".into()
}

/// Probe `/usr/tesla/UI/assets/ap_visualization.zip` (or dev simulator base zip) and cache results.
pub fn probe(core: &Core) -> ApvizProbe {
    {
        let g = core.apviz.inner.lock().unwrap();
        if let Some((at, ref p)) = g.cached_probe
            && at.elapsed() < Duration::from_secs(60)
        {
            let mut out = p.clone();
            if !out.simulated {
                out.live_fps = read_live_apviz_fps(&core.cfg.system_root);
            }
            return out;
        }
    }

    let real_zip = stock_zip_path(core);
    let real_host = is_real_apviz_host(core);
    let (zip_path, simulated) = if real_zip.is_file() {
        (real_zip, !real_host)
    } else if core.cfg.dev || cfg!(not(target_os = "linux")) {
        match ensure_sim_base_zip(core) {
            Ok(p) => (p, true),
            Err(e) => {
                return ApvizProbe {
                    available: false,
                    simulated: true,
                    platform_label: detect_platform_label(&core.cfg.system_root, true),
                    note: Some(e),
                    ..Default::default()
                };
            }
        }
    } else {
        return ApvizProbe {
            available: false,
            simulated: false,
            platform_label: detect_platform_label(&core.cfg.system_root, false),
            base_zip_path: format!("/{BASE_ZIP_REL}"),
            note: Some("未在本车检测到 Godot 3D 渲染资源包（ap_visualization.zip）".into()),
            ..Default::default()
        };
    };

    let entries = match read_central_directory(&zip_path) {
        Ok(e) => e,
        Err(e) => {
            return ApvizProbe {
                available: false,
                simulated,
                platform_label: detect_platform_label(&core.cfg.system_root, simulated),
                base_zip_path: format!("/{BASE_ZIP_REL}"),
                note: Some(e),
                ..Default::default()
            };
        }
    };

    let names: BTreeSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    let mut builtin_scenes = Vec::new();
    for canonical in [
        "Ego/Bayberry/Bayberry.tscn",
        "Ego/3_High/Model3_High.tscn",
        "Ego/Y_High/ModelY_High.tscn",
        "Ego/Y/Model_Y_High.tscn",
        "Ego/3/Model_3.tscn",
        "Ego/TRON/Tron.tscn",
        "Ego/Santa_Sleigh_Y/Santa_Sleigh_Y.tscn",
        "Ego/Santa_Sleigh/Santa_Sleigh.tscn",
    ] {
        if names.contains(canonical)
            && let Some(info) = describe_builtin_scene(canonical)
        {
            builtin_scenes.push(info);
        }
    }
    let mut builtin_wheels: Vec<BuiltinWheelInfo> = entries
        .iter()
        .filter_map(|e| describe_builtin_wheel(&e.name))
        .collect();
    builtin_wheels.sort_by(|a, b| a.id.cmp(&b.id));

    let has_perf_calipers = names.contains("Ego/Brakes/Brakes_Perf_F.tscn")
        && names.contains("Ego/Brakes/Brakes_Perf_R.tscn");
    let size = fs::metadata(&zip_path).map_or(0, |m| m.len());
    // If EvuiOS currently has an active overlay mounted, do not overwrite stock hash with merged zip hash.
    let active_mounted = core.apviz.inner.lock().unwrap().active.as_ref().is_some_and(|a| a.mounted);
    let base_sha256 = if active_mounted {
        core.apviz
            .inner
            .lock()
            .unwrap()
            .cached_probe
            .as_ref()
            .and_then(|(_, p)| p.base_sha256.clone())
    } else {
        sha256_file(&zip_path).ok()
    };

    let result = ApvizProbe {
        available: true,
        simulated,
        godot_present: simulated || core.cfg.system_root.join(GODOT_BIN_REL).is_file(),
        platform_label: detect_platform_label(&core.cfg.system_root, simulated),
        base_zip_path: format!("/{BASE_ZIP_REL}"),
        base_size_bytes: size,
        base_sha256,
        entry_count: entries.len(),
        builtin_scenes,
        builtin_wheels,
        has_perf_calipers,
        live_fps: if simulated { Some(60.0) } else { read_live_apviz_fps(&core.cfg.system_root) },
        note: if simulated {
            Some("当前为本机模拟预览环境；安装到实车后将自动通过内存挂载与 18 秒帧率看门狗实时切换左屏 3D 车模".into())
        } else {
            None
        },
    };
    core.apviz.inner.lock().unwrap().cached_probe = Some((Instant::now(), result.clone()));
    result
}

// ---------------------------------------------------------------- catalog persistence & sync

fn load_cached_repos(core: &Core) -> Vec<SyncedRepo> {
    let p = catalog_cache_path(core);
    fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<SyncedRepo>>(&b).ok())
        .unwrap_or_default()
}

fn save_cached_repos(core: &Core, repos: &[SyncedRepo]) {
    let p = catalog_cache_path(core);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(repos) {
        let tmp = p.with_extension("tmp");
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, &p);
        }
    }
}

fn configured_repos(core: &Core) -> Vec<String> {
    let list = core.settings.read(|s| s.appearance.apviz_repos.clone());
    if list.is_empty() { default_repo_list() } else { list }
}

pub fn add_repo(core: &Core, raw_url: &str) -> Result<String, String> {
    let norm = normalize_repo_url(raw_url, core.cfg.dev)?;
    core.settings
        .change(|s| {
            if s.appearance.apviz_repos.is_empty() {
                s.appearance.apviz_repos = default_repo_list();
            }
            if !s.appearance.apviz_repos.iter().any(|u| u == &norm) {
                if s.appearance.apviz_repos.len() < MAX_REPOS {
                    s.appearance.apviz_repos.push(norm.clone());
                }
            }
        })
        .map_err(|e| format!("保存仓库订阅失败：{e}"))?;
    Ok(norm)
}

pub fn remove_repo(core: &Core, url: &str) -> Result<(), String> {
    core.settings
        .change(|s| {
            if s.appearance.apviz_repos.is_empty() {
                s.appearance.apviz_repos = default_repo_list();
            }
            s.appearance.apviz_repos.retain(|u| u != url);
        })
        .map_err(|e| format!("移除仓库订阅失败：{e}"))?;
    let mut g = core.apviz.inner.lock().unwrap();
    g.repos.retain(|r| r.url != url);
    let snapshot = g.repos.clone();
    drop(g);
    save_cached_repos(core, &snapshot);
    Ok(())
}

/// Fetch and parse `apviz.json` v1 from all configured community repositories.
pub async fn sync_repos(core: &Arc<Core>) -> Result<Value, String> {
    let urls = configured_repos(core);
    let mut synced = Vec::with_capacity(urls.len());
    for url in urls {
        let label = repo_display_label(&url);
        let fetched = fetch::download(&url, &core.cfg.store_root, MAX_CATALOG_BYTES).await;
        match fetched {
            Ok(bytes) => match serde_json::from_slice::<ApvizCatalogFile>(&bytes) {
                Ok(cat) if cat.format == 1 => {
                    let models: Vec<ApvizRemoteModel> = cat
                        .models
                        .into_iter()
                        .filter(|m| {
                            !m.id.is_empty()
                                && !m.files.is_empty()
                                && m.files.iter().all(|f| is_safe_apviz_entry_path(&f.path))
                        })
                        .collect();
                    synced.push(SyncedRepo {
                        url,
                        label,
                        synced_at: core.now(),
                        error: None,
                        models,
                    });
                }
                Ok(cat) => synced.push(SyncedRepo {
                    url,
                    label,
                    synced_at: core.now(),
                    error: Some(format!("不支持的仓库索引格式 version={}", cat.format)),
                    models: Vec::new(),
                }),
                Err(e) => synced.push(SyncedRepo {
                    url,
                    label,
                    synced_at: core.now(),
                    error: Some(format!("解析 apviz.json 失败：{e}")),
                    models: Vec::new(),
                }),
            },
            Err(e) => synced.push(SyncedRepo {
                url,
                label,
                synced_at: core.now(),
                error: Some(e),
                models: Vec::new(),
            }),
        }
    }
    save_cached_repos(core, &synced);
    core.apviz.inner.lock().unwrap().repos = synced;
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(view(core))
}

/// Build the full JSON status & catalog payload for `apviz.view`.
/// Fast O(1) in-memory snapshot of the currently mounted 3D model swap for Home overview.
pub fn active_summary(core: &Core) -> Option<ActiveApvizSwap> {
    core.apviz.inner.lock().unwrap().active.clone()
}

pub fn view(core: &Core) -> Value {
    let probe_info = probe(core);
    let configured = configured_repos(core);
    let mut g = core.apviz.inner.lock().unwrap();
    if g.repos.is_empty() {
        let loaded = load_cached_repos(core);
        if !loaded.is_empty() {
            g.repos = loaded;
        }
    }
    let active = g.active.clone();
    let last_error = g.last_error.clone();
    let busy = g.busy;
    let repos_snap = g.repos.clone();
    drop(g);

    let base_sha = probe_info.base_sha256.as_deref();
    let base_entries: BTreeSet<String> = {
        let p = if stock_zip_path(core).is_file() {
            Some(stock_zip_path(core))
        } else if sim_base_zip_path(core).is_file() {
            Some(sim_base_zip_path(core))
        } else {
            None
        };
        p.and_then(|zp| read_central_directory(&zp).ok())
            .map(|v| v.into_iter().map(|e| e.name).collect())
            .unwrap_or_default()
    };

    let repos_view: Vec<Value> = configured
        .iter()
        .map(|url| {
            let found = repos_snap.iter().find(|r| &r.url == url);
            let models: Vec<Value> = found
                .map(|r| {
                    r.models
                        .iter()
                        .map(|m| {
                            let exact_sha = base_sha.is_some_and(|sha| {
                                m.requires.base_sha256.iter().any(|s| s.eq_ignore_ascii_case(sha))
                            });
                            let missing_needs: Vec<&str> = m
                                .needs
                                .iter()
                                .filter(|n| !base_entries.is_empty() && !base_entries.contains(n.as_str()))
                                .map(String::as_str)
                                .collect();
                            let total_bytes: u64 = m.files.iter().map(|f| f.size).sum();
                            let preview_url = m.pictures.first().map(|pic| {
                                let rel = if m.root.is_empty() {
                                    pic.clone()
                                } else {
                                    format!("{}/{}", m.root.trim_matches('/'), pic.trim_start_matches('/'))
                                };
                                fetch::resolve_url(url, &rel)
                            });
                            json!({
                                "id": m.id,
                                "name": m.name,
                                "version": m.version,
                                "author": m.author,
                                "description": m.description,
                                "cars": m.requires.cars,
                                "file_count": m.files.len(),
                                "total_bytes": total_bytes,
                                "preview_url": preview_url,
                                "exact_firmware_match": exact_sha,
                                "missing_needs_count": missing_needs.len(),
                                "compat": if !missing_needs.is_empty() {
                                    "missing_needs"
                                } else if exact_sha {
                                    "verified"
                                } else {
                                    "untested"
                                },
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "url": url,
                "label": repo_display_label(url),
                "synced_at": found.map_or(0, |r| r.synced_at),
                "error": found.and_then(|r| r.error.clone()),
                "models": models,
            })
        })
        .collect();

    json!({
        "probe": probe_info,
        "active": active,
        "busy": busy,
        "last_error": last_error,
        "repos": repos_view,
        "target_slots": [
            {"id": "auto", "label": "自动匹配本车（推荐）"},
            {"id": "model_y_all", "label": "Model Y 全系（含焕新 Bayberry）"},
            {"id": "model_3_all", "label": "Model 3 全系（含焕新 Highland）"},
            {"id": "as_is", "label": "仅按模型原路径覆盖"}
        ]
    })
}

// ---------------------------------------------------------------- Linux mount + sv restart + watchdog

fn resolve_target_ego_paths(core: &Core, target_slot: &str, available: &BTreeSet<String>) -> Vec<String> {
    let pick = |candidates: &[&str]| -> Vec<String> {
        candidates
            .iter()
            .filter(|c| available.contains(**c))
            .map(|c| (*c).to_owned())
            .collect()
    };
    match target_slot {
        "model_3_all" | "model_3" | "model_3_highland" => {
            pick(&["Ego/3_High/Model3_High.tscn", "Ego/3/Model_3.tscn"])
        }
        "model_y_all" | "model_y" | "model_y_juniper" => {
            pick(&["Ego/Bayberry/Bayberry.tscn", "Ego/Y_High/ModelY_High.tscn", "Ego/Y/Model_Y_High.tscn"])
        }
        "auto" => {
            let body = core.settings.read(|s| s.appearance.preview_car_body.clone());
            if body == "model_3" {
                let m3 = pick(&["Ego/3_High/Model3_High.tscn", "Ego/3/Model_3.tscn"]);
                if !m3.is_empty() {
                    return m3;
                }
            }
            let my = pick(&["Ego/Bayberry/Bayberry.tscn", "Ego/Y_High/ModelY_High.tscn", "Ego/Y/Model_Y_High.tscn"]);
            if !my.is_empty() {
                my
            } else {
                pick(&["Ego/3_High/Model3_High.tscn", "Ego/3/Model_3.tscn"])
            }
        }
        _ => Vec::new(),
    }
}

#[cfg(target_os = "linux")]
fn restart_apviz_service() -> Result<(), String> {
    use std::process::Command;
    let out = Command::new("/usr/bin/sv")
        .args(["restart", "apviz"])
        .output()
        .or_else(|_| Command::new("sv").args(["restart", "apviz"]).output())
        .map_err(|e| format!("无法执行 sv restart apviz：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("重启左屏 3D 引擎 apviz 失败：{}", stderr.trim()));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn restart_apviz_service() -> Result<(), String> {
    Ok(())
}

/// Evaluate newly appended `/var/log/apviz/current` bytes for FPS heartbeat or fatal errors.
pub fn inspect_watchdog_delta(delta: &str) -> Result<Option<f64>, String> {
    for fatal in [
        "Segmentation fault",
        "Failed loading resource: res://Ego/",
        "Cannot load resource",
        "Parse Error: res://Ego/",
    ] {
        if delta.contains(fatal) {
            return Err(format!("左屏 3D 引擎加载模型出错（{fatal}）"));
        }
    }
    if delta.contains("drawn frames:") {
        return Ok(Some(parse_latest_fps(delta).unwrap_or(60.0)));
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
fn wait_for_apviz_heartbeat(system_root: &Path, start_offset: u64, timeout: Duration) -> Result<f64, String> {
    let log_path = system_root.join(APVIZ_LOG_REL);
    let mut cursor = start_offset;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        if let Ok(mut f) = File::open(&log_path) {
            let len = f.metadata().map_or(0, |m| m.len());
            if len < cursor {
                cursor = 0; // log rotated
            }
            if len > cursor && f.seek(SeekFrom::Start(cursor)).is_ok() {
                let mut buf = Vec::new();
                if f.read_to_end(&mut buf).is_ok() {
                    cursor += buf.len() as u64;
                    let delta = String::from_utf8_lossy(&buf);
                    if let Some(fps) = inspect_watchdog_delta(&delta)? {
                        return Ok(fps);
                    }
                }
            }
        }
    }
    Err("左屏 3D 引擎未在 18 秒内恢复帧率心跳，已自动回滚至原厂模型".into())
}

#[cfg(not(target_os = "linux"))]
fn wait_for_apviz_heartbeat(_system_root: &Path, _start_offset: u64, _timeout: Duration) -> Result<f64, String> {
    Ok(60.0)
}

fn require_stationary_for_real_car(core: &Core) -> Result<(), String> {
    if is_real_apviz_host(core)
        && core.vehicle.snapshot().connected
        && !core.vehicle.is_stationary_safe()
    {
        return Err("更换左屏 3D 实车模型需先挂入 P 挡并停稳车辆".into());
    }
    Ok(())
}

/// Core mount + restart + watchdog pipeline shared by built-in and remote swaps.
fn mount_merged_and_verify(
    core: &Core,
    base_zip: &Path,
    overrides: &BTreeMap<String, Vec<u8>>,
) -> Result<(bool, bool, f64), String> {
    let real_host = is_real_apviz_host(core);
    let wdir = work_dir(core);
    // CRITICAL INVARIANT: always unmount any previous EvuiOS overlay BEFORE reading stock zip.
    let _ = cover::take_off(&wdir);
    let _ = cover::clear(&wdir);

    let files_dir = wdir.join("files");
    let merged_dst = files_dir.join(BASE_ZIP_REL);
    let stats = merge_zip(base_zip, &merged_dst, overrides)?;
    tracing::info!(
        kept = stats.kept_entries,
        replaced = stats.replaced_entries,
        added = stats.added_entries,
        mb = stats.output_bytes / (1024 * 1024),
        "apviz merged zip ready"
    );

    if !real_host {
        return Ok((false, true, 60.0));
    }

    let plan = cover::Plan::new(&files_dir, &core.cfg.system_root, &[&core.cfg.store_root, &core.cfg.run_root])?;
    if plan.is_empty() {
        return Err("合成后的资源包计划为空，未执行挂载".into());
    }
    let log_offset = fs::metadata(core.cfg.system_root.join(APVIZ_LOG_REL))
        .map_or(0, |m| m.len());

    if let Err(e) = plan.put_on(&wdir.join("work")) {
        let _ = cover::take_off(&wdir);
        let _ = cover::clear(&wdir);
        return Err(format!("内存挂载左屏 3D 资源包失败：{e}"));
    }

    if let Err(e) = restart_apviz_service() {
        let _ = cover::take_off(&wdir);
        let _ = cover::clear(&wdir);
        let _ = restart_apviz_service();
        return Err(e);
    }

    match wait_for_apviz_heartbeat(&core.cfg.system_root, log_offset, WATCHDOG_TIMEOUT) {
        Ok(fps) => Ok((true, false, fps)),
        Err(why) => {
            tracing::warn!(%why, "apviz watchdog failed; rolling back to stock model");
            let _ = cover::take_off(&wdir);
            let _ = cover::clear(&wdir);
            let _ = restart_apviz_service();
            Err(why)
        }
    }
}

// ---------------------------------------------------------------- apply built-in OEM swap

#[derive(Clone, Debug, Deserialize)]
pub struct BuiltinSwapRequest {
    /// Target Ego slot (`"auto"`, `"model_y_all"`, `"model_3_all"`).
    #[serde(default = "default_auto")]
    pub target_slot: String,
    /// Optional built-in scene path inside `ap_visualization.zip` (e.g. `"Ego/TRON/Tron.tscn"`).
    /// When `None` or empty, keeps the car's own Ego scene and applies wheel/caliper overrides only.
    #[serde(default)]
    pub scene_path: Option<String>,
    /// Optional built-in wheel path (e.g. `"Ego/Wheels/Wheel_Uberturbine.tscn"`).
    #[serde(default)]
    pub wheel_path: Option<String>,
    #[serde(default)]
    pub red_calipers: bool,
}

fn default_auto() -> String {
    "auto".into()
}

pub fn apply_builtin(core: &Core, req: BuiltinSwapRequest) -> Result<Value, String> {
    require_stationary_for_real_car(core)?;
    let _serial = core.apviz.op_lock.lock().unwrap();
    core.apviz.inner.lock().unwrap().busy = true;
    let res = apply_builtin_locked(core, req);
    let mut g = core.apviz.inner.lock().unwrap();
    g.busy = false;
    match &res {
        Ok(_) => g.last_error = None,
        Err(e) => g.last_error = Some(e.clone()),
    }
    drop(g);
    core.bus.send(To::System, "state.changed", json!({}));
    res
}

fn apply_builtin_locked(core: &Core, req: BuiltinSwapRequest) -> Result<Value, String> {
    let scene_opt = req.scene_path.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let wheel_opt = req.wheel_path.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if scene_opt.is_none() && wheel_opt.is_none() && !req.red_calipers {
        return Err("请至少选择一种原厂车型、3D 轮毂或红色性能卡钳".into());
    }
    if let Some(s) = scene_opt
        && (!is_safe_apviz_entry_path(s) || !s.ends_with(".tscn"))
    {
        return Err("无效的原厂车型场景路径".into());
    }
    if let Some(w) = wheel_opt
        && (!w.starts_with("Ego/Wheels/") || !is_safe_apviz_entry_path(w) || !w.ends_with(".tscn"))
    {
        return Err("无效的原厂 3D 轮毂路径".into());
    }

    // Unmount first so we always read stock ap_visualization.zip.
    let _ = cover::take_off(&work_dir(core));
    let base_zip = if stock_zip_path(core).is_file() {
        stock_zip_path(core)
    } else if core.cfg.dev || cfg!(not(target_os = "linux")) {
        ensure_sim_base_zip(core)?
    } else {
        return Err("本车未检测到 /usr/tesla/UI/assets/ap_visualization.zip".into());
    };

    let entries = read_central_directory(&base_zip)?;
    let by_name: BTreeMap<String, ZipEntry> = entries.into_iter().map(|e| (e.name.clone(), e)).collect();
    let names_set: BTreeSet<String> = by_name.keys().cloned().collect();
    let targets = resolve_target_ego_paths(core, &req.target_slot, &names_set);
    if targets.is_empty() {
        return Err("未在原厂资源包中找到可替换的本车 Ego 场景".into());
    }

    let has_perf_f = names_set.contains("Ego/Brakes/Brakes_Perf_F.tscn");
    let has_perf_r = names_set.contains("Ego/Brakes/Brakes_Perf_R.tscn");
    if let Some(w) = wheel_opt
        && !names_set.contains(w)
    {
        return Err(format!("原厂资源包中不存在轮毂场景 {w}"));
    }

    let donor_text = match scene_opt {
        Some(sp) => {
            let entry = by_name.get(sp).ok_or_else(|| format!("原厂资源包中不存在车型场景 {sp}"))?;
            let bytes = read_entry_bytes(&base_zip, entry)?;
            Some(String::from_utf8(bytes).map_err(|_| "车型场景文件不是有效的 UTF-8 文本".to_owned())?)
        }
        None => None,
    };

    let mut overrides: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for target_path in &targets {
        let mut text = if let Some(ref donor) = donor_text {
            donor.clone()
        } else {
            let entry = by_name.get(target_path).ok_or("目标车型场景不存在")?;
            let bytes = read_entry_bytes(&base_zip, entry)?;
            String::from_utf8(bytes).map_err(|_| "本车场景文件编码异常".to_owned())?
        };
        if let Some(w) = wheel_opt {
            text = patch_tscn_wheel(&text, w);
        }
        if req.red_calipers {
            text = patch_tscn_red_calipers(&text, has_perf_f, has_perf_r);
        }
        overrides.insert(target_path.clone(), text.into_bytes());
    }

    let (mounted, simulated, fps) = mount_merged_and_verify(core, &base_zip, &overrides)?;

    let mut title_parts = Vec::new();
    if let Some(sp) = scene_opt {
        title_parts.push(
            describe_builtin_scene(sp)
                .map_or_else(|| sp.to_owned(), |d| d.title),
        );
    }
    if let Some(wp) = wheel_opt {
        title_parts.push(
            describe_builtin_wheel(wp)
                .map_or_else(|| wp.to_owned(), |d| d.title),
        );
    }
    if req.red_calipers {
        title_parts.push("红色性能卡钳".into());
    }
    let title = title_parts.join(" · ");

    let swap = ActiveApvizSwap {
        kind: "builtin".into(),
        title: title.clone(),
        target_slot: req.target_slot,
        scene_path: scene_opt.map(str::to_owned),
        wheel_path: wheel_opt.map(str::to_owned),
        red_calipers: req.red_calipers,
        model_id: None,
        repo_url: None,
        applied_at: core.now(),
        mounted,
        simulated,
        watchdog_fps: Some(fps),
        override_count: overrides.len(),
    };
    core.apviz.inner.lock().unwrap().active = Some(swap.clone());
    core.audit("evuios", None, "system", &format!("已应用左屏原厂 3D 车模替换：{title}"));
    let msg = if simulated {
        format!("模拟预览已合成「{title}」（覆盖 {} 个场景文件）", overrides.len())
    } else {
        format!("左屏 3D 车模已切换为「{title}」（渲染心跳 {fps:.0} FPS 正常）")
    };
    Ok(json!({ "active": swap, "message": msg }))
}

// ---------------------------------------------------------------- apply remote apviz.json model

#[derive(Clone, Debug, Deserialize)]
pub struct RemoteSwapRequest {
    pub repo_url: String,
    pub model_id: String,
    #[serde(default = "default_auto")]
    pub target_slot: String,
    #[serde(default)]
    pub wheel_path: Option<String>,
    #[serde(default)]
    pub red_calipers: bool,
    #[serde(default)]
    pub confirm_untested: bool,
}

pub async fn apply_remote(core: &Arc<Core>, req: RemoteSwapRequest) -> Result<Value, String> {
    require_stationary_for_real_car(core)?;
    let (model, repo_url) = {
        let g = core.apviz.inner.lock().unwrap();
        let repo = g
            .repos
            .iter()
            .find(|r| r.url == req.repo_url)
            .ok_or("找不到对应的社区模型库，请先点击刷新模型库")?;
        let model = repo
            .models
            .iter()
            .find(|m| m.id == req.model_id)
            .cloned()
            .ok_or("该仓库中找不到指定模型")?;
        (model, repo.url.clone())
    };

    let probe_info = probe(core);
    let exact_match = probe_info.base_sha256.as_deref().is_some_and(|sha| {
        model.requires.base_sha256.iter().any(|s| s.eq_ignore_ascii_case(sha))
    });
    if !exact_match && !req.confirm_untested {
        return Err("该模型尚未在本车固件哈希上验证，请开启「跨固件兼容试装」确认后再试（含 18 秒自动回滚保护）".into());
    }

    let total_declared: u64 = model.files.iter().map(|f| f.size).sum();
    if total_declared > MAX_TOTAL_MODEL_BYTES as u64 {
        return Err("该模型包总大小超过 128 MB 安全上限".into());
    }

    // Download & SHA-256 verify every differential file into persistent cache.
    let safe_id: String = model
        .id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let model_cache = cache_root(core).join(&safe_id);
    let mut downloaded: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for f in &model.files {
        if !is_safe_apviz_entry_path(&f.path) {
            return Err(format!("安全拦截：模型包含越界路径 {}", f.path));
        }
        if f.size as usize > MAX_SINGLE_FILE_BYTES {
            return Err(format!("模型文件 {} 超过 32 MB 限制", f.path));
        }
        let cached_file = model_cache.join(&f.path);
        let bytes = if let Ok(existing) = fs::read(&cached_file)
            && existing.len() as u64 == f.size
            && sha256_bytes(&existing).eq_ignore_ascii_case(&f.sha256)
        {
            existing
        } else {
            let rel_url = if model.root.is_empty() {
                f.path.clone()
            } else {
                format!("{}/{}", model.root.trim_matches('/'), f.path.trim_start_matches('/'))
            };
            let full_url = fetch::resolve_url(&repo_url, &rel_url);
            let data = fetch::download(&full_url, &core.cfg.store_root, MAX_SINGLE_FILE_BYTES).await?;
            if data.len() as u64 != f.size {
                return Err(format!("文件 {} 大小校验失败（期望 {} 字节，实际 {} 字节）", f.path, f.size, data.len()));
            }
            let got_sha = sha256_bytes(&data);
            if !got_sha.eq_ignore_ascii_case(&f.sha256) {
                return Err(format!("文件 {} SHA-256 校验未通过，已中止安装", f.path));
            }
            if let Some(p) = cached_file.parent() {
                let _ = fs::create_dir_all(p);
            }
            let _ = fs::write(&cached_file, &data);
            data
        };
        downloaded.insert(f.path.clone(), bytes);
    }

    // Merge, mount, restart apviz, and run 18s watchdog on a blocking thread.
    let c = core.clone();
    tokio::task::spawn_blocking(move || {
        let _serial = c.apviz.op_lock.lock().unwrap();
        c.apviz.inner.lock().unwrap().busy = true;
        let res = apply_remote_blocking(&c, &model, &repo_url, &req, downloaded);
        let mut g = c.apviz.inner.lock().unwrap();
        g.busy = false;
        match &res {
            Ok(_) => g.last_error = None,
            Err(e) => g.last_error = Some(e.clone()),
        }
        drop(g);
        c.bus.send(To::System, "state.changed", json!({}));
        res
    })
    .await
    .map_err(|_| "内部错误".to_owned())?
}

fn apply_remote_blocking(
    core: &Core,
    model: &ApvizRemoteModel,
    repo_url: &str,
    req: &RemoteSwapRequest,
    mut overrides: BTreeMap<String, Vec<u8>>,
) -> Result<Value, String> {
    let _ = cover::take_off(&work_dir(core));
    let base_zip = if stock_zip_path(core).is_file() {
        stock_zip_path(core)
    } else if core.cfg.dev || cfg!(not(target_os = "linux")) {
        ensure_sim_base_zip(core)?
    } else {
        return Err("本车未检测到 /usr/tesla/UI/assets/ap_visualization.zip".into());
    };

    let entries = read_central_directory(&base_zip)?;
    let names_set: BTreeSet<String> = entries.into_iter().map(|e| e.name).collect();

    // Verify all declared `needs` exist in base zip or in overrides.
    for need in &model.needs {
        if !names_set.contains(need) && !overrides.contains_key(need) {
            return Err(format!("原厂资源包缺少该模型依赖的资源 {need}，已中止合并"));
        }
    }

    // Smart target aliasing: if an MCU2 model replaces Ego/3/Model_3.tscn or Ego/Y/Model_Y_High.tscn,
    // also mirror its main Ego .tscn onto the car's active target (e.g. Bayberry / Model3_High)
    // unless user explicitly selected `as_is`.
    if req.target_slot != "as_is" {
        let primary_tscn = overrides
            .iter()
            .find(|(k, _)| {
                k.starts_with("Ego/")
                    && k.ends_with(".tscn")
                    && !k.starts_with("Ego/Wheels/")
                    && !k.starts_with("Ego/Brakes/")
            })
            .map(|(k, v)| (k.clone(), v.clone()));
        if let Some((_, main_bytes)) = primary_tscn {
            for target_path in resolve_target_ego_paths(core, &req.target_slot, &names_set) {
                overrides.entry(target_path).or_insert_with(|| main_bytes.clone());
            }
        }
    }

    // Optional wheel or red caliper overlay on top of the model's Ego .tscn files.
    let wheel_opt = req.wheel_path.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let has_perf_f = names_set.contains("Ego/Brakes/Brakes_Perf_F.tscn");
    let has_perf_r = names_set.contains("Ego/Brakes/Brakes_Perf_R.tscn");
    if wheel_opt.is_some() || req.red_calipers {
        let tscn_keys: Vec<String> = overrides
            .keys()
            .filter(|k| {
                k.starts_with("Ego/")
                    && k.ends_with(".tscn")
                    && !k.starts_with("Ego/Wheels/")
                    && !k.starts_with("Ego/Brakes/")
            })
            .cloned()
            .collect();
        for k in tscn_keys {
            if let Some(raw) = overrides.get(&k)
                && let Ok(mut txt) = String::from_utf8(raw.clone())
            {
                if let Some(w) = wheel_opt {
                    txt = patch_tscn_wheel(&txt, w);
                }
                if req.red_calipers {
                    txt = patch_tscn_red_calipers(&txt, has_perf_f, has_perf_r);
                }
                overrides.insert(k, txt.into_bytes());
            }
        }
    }

    let (mounted, simulated, fps) = mount_merged_and_verify(core, &base_zip, &overrides)?;
    let swap = ActiveApvizSwap {
        kind: "remote".into(),
        title: model.name.clone(),
        target_slot: req.target_slot.clone(),
        scene_path: None,
        wheel_path: wheel_opt.map(str::to_owned),
        red_calipers: req.red_calipers,
        model_id: Some(model.id.clone()),
        repo_url: Some(repo_url.to_owned()),
        applied_at: core.now(),
        mounted,
        simulated,
        watchdog_fps: Some(fps),
        override_count: overrides.len(),
    };
    core.apviz.inner.lock().unwrap().active = Some(swap.clone());
    core.audit("evuios", None, "system", &format!("已应用社区 3D 车模「{}」", model.name));
    let msg = if simulated {
        format!("模拟预览已合成社区模型「{}」（合并 {} 个文件）", model.name, overrides.len())
    } else {
        format!("左屏 3D 车模已切换为「{}」（渲染心跳 {fps:.0} FPS 正常）", model.name)
    };
    Ok(json!({ "active": swap, "message": msg }))
}

// ---------------------------------------------------------------- unmount & factory restore

/// Silent unmount used during daemon shutdown or Safe/Stealth mode suspension.
pub fn take_off(core: &Core) {
    let _serial = core.apviz.op_lock.lock().unwrap();
    let wdir = work_dir(core);
    let was_mounted = core.apviz.inner.lock().unwrap().active.as_ref().is_some_and(|a| a.mounted);
    let _ = cover::take_off(&wdir);
    let _ = cover::clear(&wdir);
    if was_mounted && is_real_apviz_host(core) {
        let _ = restart_apviz_service();
    }
    if let Some(ref mut a) = core.apviz.inner.lock().unwrap().active {
        a.mounted = false;
    }
}

/// Full one-tap restore back to stock `/usr/tesla/UI/assets/ap_visualization.zip`.
pub fn restore_stock(core: &Core) -> Result<Value, String> {
    let _serial = core.apviz.op_lock.lock().unwrap();
    let wdir = work_dir(core);
    let was_mounted = core.apviz.inner.lock().unwrap().active.as_ref().is_some_and(|a| a.mounted);
    let _ = cover::take_off(&wdir);
    let _ = cover::clear(&wdir);
    if was_mounted && is_real_apviz_host(core) {
        let _ = restart_apviz_service();
    }
    {
        let mut g = core.apviz.inner.lock().unwrap();
        g.active = None;
        g.last_error = None;
    }
    core.apviz.invalidate_probe();
    core.audit("evuios", None, "system", "已恢复左屏原厂默认 3D 车辆模型");
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({
        "restored": true,
        "message": "已卸载内存车模挂载并恢复原厂默认 3D 车辆模型"
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("evuios-apviz-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Build a mixed ZIP containing BOTH DEFLATED (method=8) and STORED (method=0) entries to prove
    /// passthrough merging preserves compressed entries without corruption.
    fn write_mixed_zip(path: &Path) {
        let mut w = BufWriter::new(File::create(path).unwrap());
        let mut entries = Vec::new();
        let mut off = 0u64;

        let plain = b"[gd_scene format=2]\n[node name=\"Bayberry\" type=\"Spatial\"]\nwheel_type = 0\n".to_vec();
        let deflated_src = b"Godot binary shader blob repeated repeated repeated 1234567890 ".repeat(40);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&deflated_src).unwrap();
        let deflated_comp = enc.finish().unwrap();

        let items: Vec<(&str, u16, &[u8], &[u8])> = vec![
            ("Ego/Bayberry/Bayberry.tscn", 0, &plain, &plain),
            ("Shaders/Road.shader", 8, &deflated_src, &deflated_comp),
            ("Ego/Wheels/Wheel_Uberturbine.tscn", 0, b"[gd_scene format=2]\n", b"[gd_scene format=2]\n"),
        ];
        for (name, method, uncomp, comp) in items {
            let mut crc = Crc::new();
            crc.update(uncomp);
            let e = ZipEntry {
                name: name.into(),
                version_made_by: 20,
                version_needed: 20,
                flags: 0,
                method,
                mod_time: 0,
                mod_date: 0x5421,
                crc32: crc.sum(),
                comp_size: comp.len() as u32,
                uncomp_size: uncomp.len() as u32,
                ext_attr: 0o100644 << 16,
                local_offset: off as u32,
            };
            write_local_header(&mut w, &e).unwrap();
            w.write_all(comp).unwrap();
            off += 30 + e.name.len() as u64 + comp.len() as u64;
            entries.push(e);
        }
        let cd_off = off as u32;
        let mut cd_sz = 0u32;
        for e in &entries {
            write_central_header(&mut w, e).unwrap();
            cd_sz += (46 + e.name.len()) as u32;
        }
        write_eocd(&mut w, entries.len(), cd_sz, cd_off).unwrap();
        w.flush().unwrap();
    }

    #[test]
    fn zip_merge_preserves_deflated_and_replaces_overrides() {
        let dir = tmp_dir("zip");
        let base = dir.join("base.zip");
        let merged = dir.join("merged.zip");
        write_mixed_zip(&base);

        let mut ov = BTreeMap::new();
        ov.insert(
            "Ego/Bayberry/Bayberry.tscn".into(),
            b"[gd_scene format=2]\n[node name=\"Tron\" type=\"Spatial\"]\n".to_vec(),
        );
        ov.insert(".import/custom.stex".into(), b"STEX_DATA".to_vec());

        let stats = merge_zip(&base, &merged, &ov).unwrap();
        assert_eq!(stats.kept_entries, 2);
        assert_eq!(stats.replaced_entries, 1);
        assert_eq!(stats.added_entries, 1);

        let out_entries = read_central_directory(&merged).unwrap();
        assert_eq!(out_entries.len(), 4);
        let by_name: BTreeMap<_, _> = out_entries.into_iter().map(|e| (e.name.clone(), e)).collect();

        // Untouched DEFLATED shader entry stays deflated and CRC-valid!
        let shader_e = &by_name["Shaders/Road.shader"];
        assert_eq!(shader_e.method, 8);
        let shader_bytes = read_entry_bytes(&merged, shader_e).unwrap();
        assert_eq!(shader_bytes, b"Godot binary shader blob repeated repeated repeated 1234567890 ".repeat(40));

        // Replaced Ego scene has new bytes.
        let ego_bytes = read_entry_bytes(&merged, &by_name["Ego/Bayberry/Bayberry.tscn"]).unwrap();
        assert_eq!(ego_bytes, b"[gd_scene format=2]\n[node name=\"Tron\" type=\"Spatial\"]\n");

        // Added .import entry is readable and CRC-valid.
        let imp_bytes = read_entry_bytes(&merged, &by_name[".import/custom.stex"]).unwrap();
        assert_eq!(imp_bytes, b"STEX_DATA");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tscn_wheel_and_red_caliper_patcher_is_clean() {
        let src = "[gd_scene format=2]\n[ext_resource path=\"res://Ego/Brakes/Brakes_F.tscn\" type=\"PackedScene\" id=1]\n[ext_resource path=\"res://Ego/Brakes/Brakes_R.tscn\" type=\"PackedScene\" id=2]\n[node name=\"Bayberry\" type=\"Spatial\"]\nwheel_type = 2\n";
        let with_wheel = patch_tscn_wheel(src, "Ego/Wheels/Wheel_ZeroG.tscn");
        assert!(with_wheel.contains("wheel_model_path_override = \"res://Ego/Wheels/Wheel_ZeroG.tscn\"\nwheel_type = 2"));
        // Idempotent replacement when patching again:
        let replaced = patch_tscn_wheel(&with_wheel, "Ego/Wheels/Wheel_Uberturbine.tscn");
        assert_eq!(replaced.matches("wheel_model_path_override").count(), 1);
        assert!(replaced.contains("Wheel_Uberturbine.tscn"));

        let red = patch_tscn_red_calipers(&replaced, true, true);
        assert!(red.contains("res://Ego/Brakes/Brakes_Perf_F.tscn"));
        assert!(red.contains("res://Ego/Brakes/Brakes_Perf_R.tscn"));
        assert!(!red.contains("Brakes_F.tscn"));
    }

    #[test]
    fn repo_url_normalization_and_path_confinement() {
        assert_eq!(
            normalize_repo_url("https://github.com/DooperJ/tesla-apviz-models", false).unwrap(),
            "https://raw.githubusercontent.com/DooperJ/tesla-apviz-models/main/apviz.json"
        );
        assert_eq!(
            normalize_repo_url("https://github.com/282931ok/tesla-apviz-models-all/tree/main", false).unwrap(),
            "https://raw.githubusercontent.com/282931ok/tesla-apviz-models-all/main/apviz.json"
        );
        assert!(normalize_repo_url("http://insecure.example/apviz.json", false).is_err());
        assert!(normalize_repo_url("file:///tmp/a.json", false).is_err());
        assert!(normalize_repo_url("file:///tmp/a.json", true).is_ok());

        assert!(is_safe_apviz_entry_path("Ego/3/Model_3.tscn"));
        assert!(is_safe_apviz_entry_path(".import/f1.stex"));
        assert!(!is_safe_apviz_entry_path("Shaders/main.gd"));
        assert!(!is_safe_apviz_entry_path("Ego/../../etc/passwd"));
        assert!(!is_safe_apviz_entry_path("/Ego/3/Model_3.tscn"));
    }

    #[test]
    fn watchdog_parses_fps_and_catches_fatal_errors() {
        let ok_log = "2026-12-31_18:45:00 drawn frames: 600. avg frame rate: 60.002419\n";
        assert_eq!(inspect_watchdog_delta(ok_log).unwrap(), Some(60.0));
        let quiet_log = "2026-12-31_18:45:00 Godot Engine v3.2.2\n";
        assert_eq!(inspect_watchdog_delta(quiet_log).unwrap(), None);
        let bad_log = "ERROR: Failed loading resource: res://Ego/Bayberry/Bayberry.tscn\n";
        assert!(inspect_watchdog_delta(bad_log).is_err());
    }
}
