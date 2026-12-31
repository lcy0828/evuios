//! Zero-rootfs Tesla OTA upgrade guard, Odin cloud-reboot neutralizer, and safe spool cleaner.
//!
//! Combines:
//! 1. Three-layer pull blocking (runit `sv down` + UID-scoped `iptables` preserving vehicle LAN
//!    `192.168.90.0/22` + cancelling scheduled Wi-Fi wakeups).
//! 2. `/etc/hosts` bind-mount overlay neutralizing `va.tesla.cn` without touching squashfs rootfs.
//! 3. Odin `PROC_ICE_X_REBOOT.py` bind-mount + XPin exception neutralizing cloud forced reboots
//!    (`RebootCid`), cleanly restored with `odin-engine` restart when disabled.
//! 4. Independent map/game update switch (`gadget-updater`, default off so maps still update).
//! 5. Real Tesla INFOZ spool inspection & safe cleaning with multi-source flashing interlocks
//!    (`gostaged`, `in-syncterm`, `GUI_softwareUpdateGatewayInProgress`, `GUI_softwareUpdateState`)
//!    and `/usr/local/bin/update-progress reset` yellow-clock clearing.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;

use crate::bus::To;
use crate::car_system::OtaCacheStatus;
use crate::core::Core;
use crate::state::OtaGuardConfig;
use crate::{api, notices};

/// Real Tesla INFOZ firmware spool directories + legacy generic fallback paths.
const INFOZ_FW_DIRS: &[&str] = &[
    "var/spool/zen-updater",
    "var/spool/updater",
];

const LEGACY_FW_DIRS: &[&str] = &[
    "var/spool/ota/incoming",
    "var/spool/ota/downloads",
    "var/spool/ota/cache",
    "tmp/ota-cache",
];

/// Real Tesla INFOZ map/game spool directory + legacy fallback paths.
const INFOZ_MAPS_GAMES_DIR: &str = "var/spool/gadget-updater";
const LEGACY_MAP_DIRS: &[&str] = &["var/spool/ota/maps", "var/spool/maps"];
const LEGACY_GAME_DIRS: &[&str] = &["var/spool/ota/games", "var/spool/games"];

const OTA_ACTIVE_MARKERS: &[&str] = &[
    "var/spool/ota/installing",
    "var/spool/ota/updating",
    "var/spool/ota/.lock",
    "run/ota.lock",
    "run/updater.lock",
];

const VA_DOMAIN: &str = "va.tesla.cn";
const HOSTS_MARKER: &str = "# EvuiOS va-block\n";
const ODIN_REBOOT_TASK_REL: &str =
    "opt/odin/odin_bundle/odin_bundle/networks/Common/tasks/PROC_ICE_X_REBOOT.py";
const REBOOT_STUB_CONTENT: &str = "#!/usr/bin/env python3\n# EvuiOS OTA Reboot Guard: neutralize cloud forced RebootCid task.\nimport sys\nsys.exit(0)\n";

#[derive(Clone, Debug, Default, Serialize)]
pub struct OtaGuardStatus {
    pub block_firmware: bool,
    pub block_maps_games: bool,
    pub block_cloud_reboot: bool,
    pub auto_clean_on_boot: bool,
    pub fw_rules_active: bool,
    pub hosts_blocked: bool,
    pub reboot_guard_active: bool,
    pub ui_suppress_active: bool,
    pub sv_zen_updater: String,
    pub sv_updater_envoy: String,
    pub sv_gadget_updater: String,
    pub flashing_busy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flashing_reason: Option<String>,
    pub native_supported: bool,
    pub simulated: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct OtaCleanResult {
    pub removed_files: usize,
    pub freed_bytes: u64,
    pub scope: String,
    pub yellow_clock_cleared: bool,
    pub message: String,
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

fn is_real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn is_active_file(name: &str) -> bool {
    name.ends_with(".installing") || name.ends_with(".applying") || name.ends_with(".lock")
}

fn same_inode(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    ma.dev() == mb.dev() && ma.ino() == mb.ino()
}

fn run_cmd_timeout(mut cmd: Command, timeout: Duration) -> Option<std::process::Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return None,
        }
    }
}

fn find_bin(system: &Path, candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(|rel| system.join(rel))
        .find(|p| p.is_file())
}

/// Whether this host exposes real Tesla updater services (`zen-updater`/`updater-envoy`/`odin`)
/// so the zero-rootfs host OTA guard can operate independently of `GUI_otaBlocked`.
pub fn host_guard_supported(system: &Path) -> bool {
    sv_bin(system).is_some()
        && (system.join("etc/sv/zen-updater").exists()
            || system.join("service/zen-updater").exists()
            || system.join("etc/sv/updater-envoy").exists()
            || system.join("service/updater-envoy").exists()
            || system.join(ODIN_REBOOT_TASK_REL).exists())
}

fn sv_bin(system: &Path) -> Option<PathBuf> {
    find_bin(system, &["sbin/sv", "usr/bin/sv", "bin/sv"])
}

fn iptables_bin(system: &Path) -> Option<PathBuf> {
    find_bin(system, &["sbin/iptables", "usr/sbin/iptables", "usr/bin/iptables"])
}

fn id_bin(system: &Path) -> Option<PathBuf> {
    find_bin(system, &["usr/bin/id", "bin/id"])
}

fn user_exists(system: &Path, user: &str) -> bool {
    let Some(id) = id_bin(system) else {
        return false;
    };
    let mut cmd = Command::new(id);
    cmd.args(["-u", user]);
    run_cmd_timeout(cmd, Duration::from_secs(2))
        .is_some_and(|o| o.status.success())
}

fn sv_state_label(system: &Path, svc: &str) -> String {
    if !system.join(format!("etc/sv/{svc}")).exists() && !system.join(format!("service/{svc}")).exists() {
        return "absent".into();
    }
    let Some(sv) = sv_bin(system) else {
        return "unknown".into();
    };
    let mut cmd = Command::new(sv);
    cmd.args(["status", svc]);
    let Some(out) = run_cmd_timeout(cmd, Duration::from_secs(2)) else {
        return "unknown".into();
    };
    let s = String::from_utf8_lossy(&out.stdout);
    let trimmed = s.trim();
    if trimmed.starts_with("run:") {
        "run".into()
    } else if trimmed.starts_with("down:") {
        "down".into()
    } else {
        "unknown".into()
    }
}

fn sv_action(system: &Path, action: &str, services: &[&str]) {
    let Some(sv) = sv_bin(system) else { return };
    for svc in services {
        if !system.join(format!("etc/sv/{svc}")).exists() && !system.join(format!("service/{svc}")).exists() {
            continue;
        }
        let mut cmd = Command::new(&sv);
        cmd.args([action, svc]);
        let _ = run_cmd_timeout(cmd, Duration::from_secs(5));
    }
}

/// Collect INFOZ firmware staging files matching Tesla updater patterns without shell globbing.
fn collect_infoz_staged_files(system: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base_rel in ["opt/games/usr", "home/cid-updater"] {
        let base = system.join(base_rel);
        if let Ok(entries) = fs::read_dir(&base) {
            for e in entries.flatten() {
                let p = e.path();
                let Ok(meta) = fs::symlink_metadata(&p) else { continue };
                if meta.file_type().is_symlink() {
                    continue;
                }
                let Some(name) = e.file_name().to_str().map(str::to_owned) else { continue };
                if (name == "patch" && meta.file_type().is_file())
                    || name.starts_with("iris-cache.ssq.")
                    || name.contains(".download")
                    || name.ends_with(".reconstituted")
                {
                    out.push(p);
                }
            }
        }
        let staging = base.join("staging");
        if let Ok(entries) = fs::read_dir(&staging) {
            for e in entries.flatten() {
                let p = e.path();
                let Ok(meta) = fs::symlink_metadata(&p) else { continue };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if e.file_name().to_str().is_some_and(|n| n.contains(".download")) {
                    out.push(p);
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(system.join("var/spool")) {
        for e in entries.flatten() {
            let p = e.path();
            if fs::symlink_metadata(&p).is_ok_and(|m| !m.file_type().is_symlink())
                && e.file_name().to_str().is_some_and(|n| n.contains("-updater-backup-"))
            {
                out.push(p);
            }
        }
    }
    out
}

fn scan_dir(dir: &Path, files: &mut usize, bytes: &mut u64, active: &mut bool) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if entry.file_name().to_str().is_some_and(is_active_file) {
            *active = true;
        }
        if meta.file_type().is_dir() {
            scan_dir(&p, files, bytes, active);
        } else if meta.file_type().is_file() {
            *files += 1;
            *bytes = bytes.saturating_add(meta.len());
        }
    }
}

fn scan_path(p: &Path, files: &mut usize, bytes: &mut u64, active: &mut bool) {
    let Ok(meta) = fs::symlink_metadata(p) else { return };
    if meta.file_type().is_symlink() {
        return;
    }
    if p.file_name().and_then(|s| s.to_str()).is_some_and(is_active_file) {
        *active = true;
    }
    if meta.file_type().is_dir() {
        scan_dir(p, files, bytes, active);
    } else if meta.file_type().is_file() {
        *files += 1;
        *bytes = bytes.saturating_add(meta.len());
    }
}

fn clean_dir_contents(dir: &Path, removed_files: &mut usize, removed_bytes: &mut u64) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("无法读取缓存目录：{e}"))?;
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            clean_dir_contents(&p, removed_files, removed_bytes)?;
            let _ = fs::remove_dir(&p);
        } else if meta.file_type().is_file() {
            let len = meta.len();
            fs::remove_file(&p).map_err(|e| format!("删除缓存文件失败：{e}"))?;
            *removed_files += 1;
            *removed_bytes = removed_bytes.saturating_add(len);
        }
    }
    Ok(())
}

fn clean_entry_path(p: &Path, removed_files: &mut usize, removed_bytes: &mut u64) -> Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(p) else { return Ok(()) };
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.file_type().is_dir() {
        clean_dir_contents(p, removed_files, removed_bytes)?;
        let _ = fs::remove_dir(p);
    } else if meta.file_type().is_file() {
        let len = meta.len();
        fs::remove_file(p).map_err(|e| format!("删除暂存文件失败：{e}"))?;
        *removed_files += 1;
        *removed_bytes = removed_bytes.saturating_add(len);
    }
    Ok(())
}

fn http_local_contains(port: u16, path: &str, needle: &str) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(450)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(450)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(450)));
    let req = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).contains(needle)
}

/// Inspect real-car flashing interlocks (local HTTP daemons + filesystem markers + vehicle DVs).
pub fn check_flashing_busy(
    system: &Path,
    gateway_in_progress: Option<bool>,
    update_state: Option<&str>,
) -> Option<String> {
    if gateway_in_progress == Some(true) {
        return Some("GUI_softwareUpdateGatewayInProgress=true".into());
    }
    if let Some(st) = update_state.map(|s| s.trim().trim_matches('"'))
        && (st.starts_with("Installing")
            || st.starts_with("InstallStaged")
            || st.starts_with("InstallInProgress")
            || st.starts_with("InstallWaitingForReboot"))
    {
        return Some(format!("GUI_softwareUpdateState={st}"));
    }
    if OTA_ACTIVE_MARKERS.iter().any(|m| system.join(m).exists()) {
        return Some("发现系统升级活动锁文件".into());
    }
    // Only probe localhost Tesla updater HTTP endpoints when targeting the real car root.
    if system == Path::new("/") {
        if http_local_contains(20564, "/gostaged%20status", "gostaged status=in_progress") {
            return Some("gostaged=in_progress".into());
        }
        if http_local_contains(20564, "/in-syncterm", "in-syncterm status=true") {
            return Some("in-syncterm=true".into());
        }
        if http_local_contains(28496, "/gostaged%20status", "gostaged status=in_progress") {
            return Some("trove-gostaged=in_progress".into());
        }
    }
    let (mut files, mut bytes, mut active) = (0, 0, false);
    for rel in INFOZ_FW_DIRS.iter().chain(LEGACY_FW_DIRS.iter()) {
        let p = system.join(rel);
        if is_real_dir(&p) {
            scan_dir(&p, &mut files, &mut bytes, &mut active);
        }
    }
    if active {
        return Some("升级目录存在正在写入或安装的锁定文件".into());
    }
    None
}

pub fn ota_is_installing(system: &Path) -> bool {
    check_flashing_busy(system, None, None).is_some()
}

/// Inspect residual OTA cache status across both real Tesla INFOZ spool paths and legacy paths.
pub fn ota_cache_status(system: &Path) -> OtaCacheStatus {
    ota_cache_status_with_live(system, None, None)
}

pub fn ota_cache_status_with_live(
    system: &Path,
    gateway_in_progress: Option<bool>,
    update_state: Option<&str>,
) -> OtaCacheStatus {
    let fw_dirs: Vec<PathBuf> = INFOZ_FW_DIRS
        .iter()
        .chain(LEGACY_FW_DIRS.iter())
        .map(|rel| system.join(rel))
        .filter(|p| is_real_dir(p))
        .collect();
    let staged_files = collect_infoz_staged_files(system);
    let infoz_mg = system.join(INFOZ_MAPS_GAMES_DIR);
    let map_dirs: Vec<PathBuf> = LEGACY_MAP_DIRS
        .iter()
        .map(|rel| system.join(rel))
        .filter(|p| is_real_dir(p))
        .collect();
    let game_dirs: Vec<PathBuf> = LEGACY_GAME_DIRS
        .iter()
        .map(|rel| system.join(rel))
        .filter(|p| is_real_dir(p))
        .collect();

    let base_exists = is_real_dir(&system.join("var/spool/ota"))
        || is_real_dir(&infoz_mg)
        || !fw_dirs.is_empty()
        || !staged_files.is_empty()
        || !map_dirs.is_empty()
        || !game_dirs.is_empty();
    if !base_exists {
        return OtaCacheStatus {
            supported: false,
            installing: false,
            files: 0,
            bytes: 0,
            firmware_bytes: 0,
            maps_bytes: 0,
            games_bytes: 0,
            reason: Some("这台车没有发现可清理的系统升级缓存目录".into()),
        };
    }

    let mut files = 0usize;
    let mut firmware_bytes = 0u64;
    let mut maps_bytes = 0u64;
    let mut games_bytes = 0u64;
    let mut active = false;

    for d in &fw_dirs {
        scan_dir(d, &mut files, &mut firmware_bytes, &mut active);
    }
    for p in &staged_files {
        scan_path(p, &mut files, &mut firmware_bytes, &mut active);
    }
    let mut extra_files = 0usize;
    if is_real_dir(&infoz_mg) {
        scan_dir(&infoz_mg, &mut extra_files, &mut maps_bytes, &mut active);
    }
    for d in &map_dirs {
        scan_dir(d, &mut extra_files, &mut maps_bytes, &mut active);
    }
    for d in &game_dirs {
        scan_dir(d, &mut extra_files, &mut games_bytes, &mut active);
    }
    let flashing = check_flashing_busy(system, gateway_in_progress, update_state);
    let installing = active || flashing.is_some();
    let bytes = firmware_bytes
        .saturating_add(maps_bytes)
        .saturating_add(games_bytes);
    let reason = if installing {
        Some(match flashing {
            Some(why) => format!("车机正在准备或安装系统升级（{why}），当前禁止清理"),
            None => "车机正在准备或安装系统升级，当前不能清理缓存".into(),
        })
    } else {
        None
    };

    OtaCacheStatus {
        supported: true,
        installing,
        files,
        bytes,
        firmware_bytes,
        maps_bytes,
        games_bytes,
        reason,
    }
}

// ---------------------------------------------------------------------------
// Layer 2: UID-scoped iptables rules (preserving lo and 192.168.90.0/22)
// ---------------------------------------------------------------------------

fn clear_ota_fw_rules(system: &Path) {
    let Some(ipt) = iptables_bin(system) else { return };
    for u in ["updater", "gadget-updater"] {
        if user_exists(system, u) {
            for _ in 0..6 {
                let mut cmd = Command::new(&ipt);
                cmd.args([
                    "-w", "2", "-D", "OUTPUT", "-m", "owner", "--uid-owner", u,
                    "!", "-o", "lo", "!", "-d", "192.168.90.0/22", "-j", "REJECT",
                ]);
                if !run_cmd_timeout(cmd, Duration::from_secs(2)).is_some_and(|o| o.status.success()) {
                    break;
                }
            }
        }
    }
    if user_exists(system, "envoy") {
        for _ in 0..6 {
            let mut cmd = Command::new(&ipt);
            cmd.args(["-w", "2", "-D", "OUTPUT", "-m", "owner", "--uid-owner", "envoy", "-j", "REJECT"]);
            if !run_cmd_timeout(cmd, Duration::from_secs(2)).is_some_and(|o| o.status.success()) {
                break;
            }
        }
    }
}

fn apply_ota_fw_rules(system: &Path, block_fw: bool, block_maps_games: bool) {
    clear_ota_fw_rules(system);
    let Some(ipt) = iptables_bin(system) else { return };
    if block_fw {
        if user_exists(system, "updater") {
            let mut cmd = Command::new(&ipt);
            cmd.args([
                "-w", "2", "-I", "OUTPUT", "1", "-m", "owner", "--uid-owner", "updater",
                "!", "-o", "lo", "!", "-d", "192.168.90.0/22", "-j", "REJECT",
            ]);
            let _ = run_cmd_timeout(cmd, Duration::from_secs(2));
        }
        if user_exists(system, "envoy") {
            let mut cmd = Command::new(&ipt);
            cmd.args(["-w", "2", "-I", "OUTPUT", "1", "-m", "owner", "--uid-owner", "envoy", "-j", "REJECT"]);
            let _ = run_cmd_timeout(cmd, Duration::from_secs(2));
        }
    }
    if block_maps_games && user_exists(system, "gadget-updater") {
        let mut cmd = Command::new(&ipt);
        cmd.args([
            "-w", "2", "-I", "OUTPUT", "1", "-m", "owner", "--uid-owner", "gadget-updater",
            "!", "-o", "lo", "!", "-d", "192.168.90.0/22", "-j", "REJECT",
        ]);
        let _ = run_cmd_timeout(cmd, Duration::from_secs(2));
    }
}

fn is_ota_fw_rule_active(system: &Path) -> bool {
    let Some(ipt) = iptables_bin(system) else { return false };
    if user_exists(system, "updater") {
        let mut cmd = Command::new(&ipt);
        cmd.args([
            "-w", "2", "-C", "OUTPUT", "-m", "owner", "--uid-owner", "updater",
            "!", "-o", "lo", "!", "-d", "192.168.90.0/22", "-j", "REJECT",
        ]);
        if run_cmd_timeout(cmd, Duration::from_secs(2)).is_some_and(|o| o.status.success()) {
            return true;
        }
    }
    if user_exists(system, "envoy") {
        let mut cmd = Command::new(&ipt);
        cmd.args(["-w", "2", "-C", "OUTPUT", "-m", "owner", "--uid-owner", "envoy", "-j", "REJECT"]);
        if run_cmd_timeout(cmd, Duration::from_secs(2)).is_some_and(|o| o.status.success()) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Layer 3: Zero-rootfs `/etc/hosts` bind-mount overlay for `va.tesla.cn`
// ---------------------------------------------------------------------------

/// Build deterministic `/etc/hosts` content with `va.tesla.cn` neutralized while preserving all other lines.
pub fn build_va_block_hosts(original: &str) -> String {
    let mut out = String::with_capacity(original.len() + 128);
    out.push_str(HOSTS_MARKER);
    for line in original.lines() {
        let trimmed = line.trim();
        if trimmed == HOSTS_MARKER.trim() {
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let mut parts = line.splitn(2, '#');
        let body = parts.next().unwrap_or("");
        let comment = parts.next();
        let tokens: Vec<&str> = body.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        let ip = tokens[0];
        let kept: Vec<&str> = tokens[1..]
            .iter()
            .copied()
            .filter(|h| !h.eq_ignore_ascii_case(VA_DOMAIN) && !h.eq_ignore_ascii_case(&format!("{VA_DOMAIN}.")))
            .collect();
        if tokens.len() > 1 && kept.is_empty() {
            continue;
        }
        out.push_str(ip);
        for h in kept {
            out.push(' ');
            out.push_str(h);
        }
        if let Some(c) = comment {
            out.push_str(" #");
            out.push_str(c);
        }
        out.push('\n');
    }
    out.push_str(&format!("0.0.0.0 {VA_DOMAIN} {VA_DOMAIN}.\n:: {VA_DOMAIN} {VA_DOMAIN}.\n"));
    out
}

fn hosts_overlay_path(run_root: &Path) -> PathBuf {
    run_root.join("ota/va-block.hosts")
}

fn hosts_block_active(system: &Path, run_root: &Path) -> bool {
    let target = system.join("etc/hosts");
    let overlay = hosts_overlay_path(run_root);
    if !is_real_file(&overlay) {
        return false;
    }
    if same_inode(&target, &overlay) {
        return true;
    }
    // In non-root/simulated mode, fallback check if marker exists on overlay.
    false
}

fn sync_hosts_block(system: &Path, run_root: &Path, enable: bool) {
    let target = system.join("etc/hosts");
    let overlay = hosts_overlay_path(run_root);
    if !target.exists() {
        return;
    }
    if !enable {
        if same_inode(&target, &overlay) {
            #[cfg(target_os = "linux")]
            {
                let _ = umount_detach(&target);
            }
        }
        let _ = fs::remove_file(&overlay);
        return;
    }
    if same_inode(&target, &overlay) {
        return;
    }
    let Ok(orig) = fs::read_to_string(&target) else { return };
    if let Some(dir) = overlay.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let next = build_va_block_hosts(&orig);
    if fs::write(&overlay, next).is_err() {
        return;
    }
    let _ = fs::set_permissions(&overlay, fs::Permissions::from_mode(0o444));
    #[cfg(target_os = "linux")]
    {
        if system == Path::new("/") {
            let _ = bind_mount(&overlay, &target);
        }
    }
}

// ---------------------------------------------------------------------------
// Layer 4: Cloud Odin `PROC_ICE_X_REBOOT.py` guard (XPin + bind mount)
// ---------------------------------------------------------------------------

fn reboot_stub_path(run_root: &Path) -> PathBuf {
    run_root.join("ota/PROC_ICE_X_REBOOT.py")
}

fn reboot_orig_path(run_root: &Path) -> PathBuf {
    run_root.join("ota/PROC_ICE_X_REBOOT.py.orig")
}

fn reboot_guard_active(system: &Path, run_root: &Path) -> bool {
    let target = system.join(ODIN_REBOOT_TASK_REL);
    let stub = reboot_stub_path(run_root);
    is_real_file(&stub) && same_inode(&target, &stub)
}

#[cfg(target_os = "linux")]
fn add_xpin_exception(run_root: &Path, target_path: &Path) -> bool {
    let control = Path::new("/sys/kernel/security/xpin/control");
    if !control.exists() {
        return true; // Kernel without XPin.
    }
    let list_path = run_root.join("ota/rebootguard.xpin");
    if let Some(dir) = list_path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let content = format!("## XPin Exceptions List\ninherit {}\n", target_path.display());
    if fs::write(&list_path, content).is_err() {
        return false;
    }
    let _ = fs::set_permissions(&list_path, fs::Permissions::from_mode(0o600));
    use std::os::unix::io::AsRawFd;
    let Ok(ctrl_file) = fs::File::open(control) else { return false };
    let Ok(list_file) = fs::File::open(&list_path) else { return false };
    let mut list_fd: libc::c_uint = list_file.as_raw_fd() as libc::c_uint;
    // `_IOW('X', 0x01, unsigned int)` on x86_64/arm64 Linux = 0x4004_5801.
    const XPIN_IOC_ADD_EXCEPTIONS: libc::c_ulong = 0x4004_5801;
    // SAFETY: valid open fds and pointer to `c_uint` matching Tesla XPin kernel ioctl ABI.
    let rc = unsafe { libc::ioctl(ctrl_file.as_raw_fd(), XPIN_IOC_ADD_EXCEPTIONS as _, &mut list_fd as *mut libc::c_uint) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    err == libc::EINPROGRESS || err == libc::EALREADY
}

#[cfg(target_os = "linux")]
fn bind_mount(src: &Path, dst: &Path) -> bool {
    use std::ffi::CString;
    let (Ok(s), Ok(d)) = (
        CString::new(src.as_os_str().as_encoded_bytes()),
        CString::new(dst.as_os_str().as_encoded_bytes()),
    ) else {
        return false;
    };
    // SAFETY: null-terminated paths for MS_BIND mount.
    unsafe { libc::mount(s.as_ptr(), d.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) == 0 }
}

#[cfg(target_os = "linux")]
fn umount_detach(dst: &Path) -> bool {
    use std::ffi::CString;
    let Ok(d) = CString::new(dst.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: null-terminated path for lazy unmount.
    unsafe { libc::umount2(d.as_ptr(), libc::MNT_DETACH) == 0 }
}

#[cfg(target_os = "linux")]
fn restart_odin_engine(system: &Path) {
    let Some(sv) = sv_bin(system) else { return };
    let odin = system.join("etc/sv/odin-engine");
    if !odin.exists() {
        return;
    }
    let mut cmd = Command::new(sv);
    cmd.args(["-w", "10", "restart", "/etc/sv/odin-engine"]);
    let _ = run_cmd_timeout(cmd, Duration::from_secs(12));
}

fn sync_reboot_guard(system: &Path, run_root: &Path, enable: bool) {
    let target = system.join(ODIN_REBOOT_TASK_REL);
    let stub = reboot_stub_path(run_root);
    let orig = reboot_orig_path(run_root);
    if !target.exists() {
        return;
    }
    if !enable {
        if same_inode(&target, &stub) {
            #[cfg(target_os = "linux")]
            {
                if umount_detach(&target) {
                    restart_odin_engine(system);
                }
            }
        }
        let _ = fs::remove_file(&stub);
        return;
    }
    if same_inode(&target, &stub) {
        return;
    }
    if let Some(dir) = stub.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if !orig.exists() {
        let _ = fs::copy(&target, &orig);
    }
    if fs::write(&stub, REBOOT_STUB_CONTENT).is_err() {
        return;
    }
    let _ = fs::set_permissions(&stub, fs::Permissions::from_mode(0o755));
    #[cfg(target_os = "linux")]
    {
        if system == Path::new("/") {
            if !add_xpin_exception(run_root, &stub) {
                tracing::warn!("ota rebootguard: failed to add XPin exception");
                return;
            }
            if bind_mount(&stub, &target) {
                restart_odin_engine(system);
            }
        }
    }
}

fn write_world_readable_flag(flag: &Path, enable: bool) {
    if let Some(dir) = flag.parent() {
        let _ = fs::create_dir_all(dir);
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    }
    if fs::write(flag, if enable { "1\n" } else { "0\n" }).is_ok() {
        let _ = fs::set_permissions(flag, fs::Permissions::from_mode(0o644));
    }
}

/// Publish `<run_root>/ota/ui-suppress` for `libEvuiOsHubView.so` deep QtCar yellow-clock suppression.
fn sync_ui_suppress_flag(run_root: &Path, enable: bool) {
    write_world_readable_flag(&run_root.join("ota/ui-suppress"), enable);
}

fn ui_suppress_flag_active(run_root: &Path) -> bool {
    fs::read_to_string(run_root.join("ota/ui-suppress"))
        .is_ok_and(|s| s.trim() == "1")
}

/// Publish `<run_root>/ota/service-geofence` for `libEvuiOsHubView.so` China Service Mode geofence bypass.
pub fn sync_geofence_flag(run_root: &Path, enable: bool) {
    write_world_readable_flag(&run_root.join("ota/service-geofence"), enable);
}

pub fn geofence_flag_active(run_root: &Path) -> bool {
    fs::read_to_string(run_root.join("ota/service-geofence"))
        .is_ok_and(|s| s.trim() == "1")
}

/// Inspect full runtime status of the 4-layer OTA guard.
pub fn status(
    system: &Path,
    run_root: &Path,
    cfg: &OtaGuardConfig,
    simulated: bool,
    flashing_reason: Option<String>,
) -> OtaGuardStatus {
    let sv_zen = sv_state_label(system, "zen-updater");
    let sv_envoy = sv_state_label(system, "updater-envoy");
    let sv_gadget = sv_state_label(system, "gadget-updater");
    let native_supported = sv_bin(system).is_some()
        || iptables_bin(system).is_some()
        || system.join(ODIN_REBOOT_TASK_REL).exists()
        || system.join("etc/hosts").exists();

    let (fw_rules_active, hosts_blocked, reboot_active) = if simulated {
        (cfg.block_firmware || cfg.block_maps_games, cfg.block_firmware, cfg.block_firmware && cfg.block_cloud_reboot)
    } else {
        (
            is_ota_fw_rule_active(system),
            hosts_block_active(system, run_root),
            reboot_guard_active(system, run_root),
        )
    };

    OtaGuardStatus {
        block_firmware: cfg.block_firmware,
        block_maps_games: cfg.block_maps_games,
        block_cloud_reboot: cfg.block_cloud_reboot,
        auto_clean_on_boot: cfg.auto_clean_on_boot,
        fw_rules_active,
        hosts_blocked,
        reboot_guard_active: reboot_active,
        ui_suppress_active: ui_suppress_flag_active(run_root),
        sv_zen_updater: if simulated && cfg.block_firmware { "down".into() } else { sv_zen },
        sv_updater_envoy: if simulated && cfg.block_firmware { "down".into() } else { sv_envoy },
        sv_gadget_updater: if simulated && cfg.block_maps_games { "down".into() } else { sv_gadget },
        flashing_busy: flashing_reason.is_some(),
        flashing_reason,
        native_supported,
        simulated,
    }
}

/// Apply all configured OTA guard layers on the host OS (blocking, intended for `spawn_blocking`).
pub fn apply_host_runtime(
    system: &Path,
    run_root: &Path,
    cfg: &OtaGuardConfig,
    flashing_busy: bool,
) {
    let dir = run_root.join("ota");
    let _ = fs::create_dir_all(&dir);
    let downed_fw = dir.join("downed_fw");
    let downed_maps = dir.join("downed_maps");

    apply_ota_fw_rules(system, cfg.block_firmware, cfg.block_maps_games);
    sync_hosts_block(system, run_root, cfg.block_firmware);
    sync_reboot_guard(system, run_root, cfg.block_firmware && cfg.block_cloud_reboot);
    sync_ui_suppress_flag(run_root, cfg.block_firmware);

    if !flashing_busy {
        if cfg.block_firmware {
            sv_action(system, "down", &["updater-envoy", "zen-updater", "updater"]);
            let _ = fs::write(&downed_fw, "1\n");
        } else if downed_fw.exists() {
            let _ = fs::remove_file(&downed_fw);
            sv_action(system, "up", &["updater-envoy", "zen-updater", "updater"]);
        }

        if cfg.block_maps_games {
            sv_action(system, "down", &["gadget-updater"]);
            let _ = fs::write(&downed_maps, "1\n");
        } else if downed_maps.exists() {
            let _ = fs::remove_file(&downed_maps);
            sv_action(system, "up", &["gadget-updater"]);
        }
    }
}

/// Clean uninstalled OTA spool packages natively, run `update-progress reset`, and restore updater daemons.
pub fn clean_host_spool(
    system: &Path,
    run_root: &Path,
    scope: &str,
    cfg: &OtaGuardConfig,
    flashing_reason: Option<String>,
) -> Result<(usize, u64, bool), String> {
    let status = ota_cache_status_with_live(system, None, None);
    if !status.supported {
        return Err(status.reason.unwrap_or_else(|| "这台车不支持清理系统升级缓存".into()));
    }
    if let Some(why) = flashing_reason {
        return Err(format!("车机正在刷写或安装系统升级（{why}），当前禁止清理"));
    }
    if status.installing {
        return Err(status.reason.unwrap_or_else(|| "车机正在安装系统升级，当前禁止清理缓存".into()));
    }

    let clean_all = scope == "all";
    // Stop updater daemons briefly so files aren't rewritten mid-delete.
    sv_action(system, "force-stop", &["zen-updater", "updater", "updater-envoy"]);
    if clean_all {
        sv_action(system, "force-stop", &["gadget-updater"]);
    }

    let mut removed_files = 0usize;
    let mut removed_bytes = 0u64;

    for rel in INFOZ_FW_DIRS.iter().chain(LEGACY_FW_DIRS.iter()) {
        let p = system.join(rel);
        if is_real_dir(&p) {
            clean_dir_contents(&p, &mut removed_files, &mut removed_bytes)?;
        }
    }
    for p in collect_infoz_staged_files(system) {
        clean_entry_path(&p, &mut removed_files, &mut removed_bytes)?;
    }

    if clean_all {
        let mg = system.join(INFOZ_MAPS_GAMES_DIR);
        if is_real_dir(&mg) {
            clean_dir_contents(&mg, &mut removed_files, &mut removed_bytes)?;
        }
        for rel in LEGACY_MAP_DIRS.iter().chain(LEGACY_GAME_DIRS.iter()) {
            let p = system.join(rel);
            if is_real_dir(&p) {
                clean_dir_contents(&p, &mut removed_files, &mut removed_bytes)?;
            }
        }
    }

    let mut yellow_cleared = false;
    let up_prog = system.join("usr/local/bin/update-progress");
    if up_prog.is_file() {
        let mut cmd = Command::new(up_prog);
        cmd.arg("reset");
        if run_cmd_timeout(cmd, Duration::from_secs(5)).is_some_and(|o| o.status.success()) {
            yellow_cleared = true;
        }
    }

    // Restore runit updater services strictly per owner's OTA guard config.
    let dir = run_root.join("ota");
    let _ = fs::create_dir_all(&dir);
    if cfg.block_firmware {
        sv_action(system, "down", &["updater-envoy", "zen-updater", "updater"]);
        let _ = fs::write(dir.join("downed_fw"), "1\n");
    } else {
        let _ = fs::remove_file(dir.join("downed_fw"));
        sv_action(system, "up", &["updater-envoy", "zen-updater", "updater"]);
    }
    if cfg.block_maps_games {
        sv_action(system, "down", &["gadget-updater"]);
        let _ = fs::write(dir.join("downed_maps"), "1\n");
    } else if clean_all {
        let _ = fs::remove_file(dir.join("downed_maps"));
        sv_action(system, "up", &["gadget-updater"]);
    }

    Ok((removed_files, removed_bytes, yellow_cleared))
}

/// Read live OTA flashing signals from the vehicle bus.
pub async fn read_live_flashing(core: &Core) -> (Option<bool>, Option<String>) {
    if !core.vehicle.is_connected() {
        return (None, None);
    }
    let keys = vec![
        "GUI_softwareUpdateGatewayInProgress".to_owned(),
        "GUI_softwareUpdateState".to_owned(),
    ];
    let Ok(list) = core.vehicle.raw_read(&keys).await else {
        return (None, None);
    };
    let mut gw = None;
    let mut st = None;
    for item in list {
        if let Some(val) = item.value {
            match item.name.as_str() {
                "GUI_softwareUpdateGatewayInProgress" => {
                    gw = Some(matches!(val.trim(), "true" | "True" | "1"));
                }
                "GUI_softwareUpdateState" => {
                    let clean = val.trim().trim_matches('"').to_owned();
                    if !clean.is_empty() {
                        st = Some(clean);
                    }
                }
                _ => {}
            }
        }
    }
    (gw, st)
}

/// Reset touchscreen yellow update bell & progress DataValues as fallback when `update-progress` is absent.
async fn reset_update_dvs(core: &Core) -> bool {
    if !core.vehicle.is_connected() {
        return false;
    }
    let pairs = [
        ("GUI_softwareUpdateStatus", "None"),
        ("GUI_softwareUpdateScheduled", "false"),
        ("GUI_softwareUpdateWifiWait", "false"),
        ("GUI_softwareUpdateProgress", "0"),
        ("GUI_softwareUpdatePackageDownloadProgress", "0"),
        ("GUI_softwareUpdateState", "InstallInit"),
        ("GUI_softwareUpdateVersion", " "),
    ];
    let mut any = false;
    for (k, v) in pairs {
        let res = core.vehicle.raw_write_direct("evuios.ota", k, v, false).await;
        if matches!(
            res.outcome,
            evuios_vehicle::Outcome::Confirmed | evuios_vehicle::Outcome::Written
        ) {
            any = true;
        }
    }
    any
}

/// Synchronize all OTA guard layers (host OS + vehicle D-Bus signals) with current saved config.
pub async fn apply_all(core: &Arc<Core>) -> Result<OtaGuardStatus, String> {
    let cfg = core.settings.read(|s| s.ota_guard.clone());
    let (gw, st) = read_live_flashing(core).await;
    let sys = core.cfg.system_root.clone();
    let run = core.cfg.run_root.clone();
    let cfg_clone = cfg.clone();
    let simulated = core.cfg.dev;

    let flashing = tokio::task::spawn_blocking(move || {
        let busy = check_flashing_busy(&sys, gw, st.as_deref());
        if !simulated {
            apply_host_runtime(&sys, &run, &cfg_clone, busy.is_some());
        } else {
            sync_ui_suppress_flag(&run, cfg_clone.block_firmware);
        }
        busy
    })
    .await
    .map_err(|_| "内部错误".to_owned())?;

    if cfg.block_firmware && flashing.is_none() {
        core.vehicle.set_hook_state(None, Some(true));
        if core.unavailable("system.ota_block").is_none() {
            let _ = api::hold_updates(core, "evuios").await;
        }
        if core.vehicle.is_connected() {
            let _ = core
                .vehicle
                .raw_write_direct("evuios.ota", "GUI_softwareUpdateScheduled", "false", false)
                .await;
            let _ = core
                .vehicle
                .raw_write_direct("evuios.ota", "GUI_softwareUpdateWifiWait", "false", false)
                .await;
        }
    } else {
        core.vehicle.set_hook_state(None, Some(false));
        if !cfg.block_firmware {
            core.vehicle.release_key(api::OTA_KEY);
        }
    }

    let sys2 = core.cfg.system_root.clone();
    let run2 = core.cfg.run_root.clone();
    let cfg2 = cfg.clone();
    let fl2 = flashing.clone();
    let out = tokio::task::spawn_blocking(move || status(&sys2, &run2, &cfg2, simulated, fl2))
        .await
        .map_err(|_| "内部错误".to_owned())?;

    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(out)
}

/// Clean uninstalled OTA packages with full P-gear & flashing interlocks + yellow-clock reset.
pub async fn clean_now(core: &Arc<Core>, scope: &str) -> Result<OtaCleanResult, String> {
    if core.vehicle.snapshot().connected && !core.vehicle.is_parked() {
        return Err("请先挂入 P 挡并停稳".into());
    }
    let scope = if scope == "all" { "all" } else { "firmware" };
    let (gw, st) = read_live_flashing(core).await;
    let cfg = core.settings.read(|s| s.ota_guard.clone());
    let sys = core.cfg.system_root.clone();
    let run = core.cfg.run_root.clone();
    let scope_owned = scope.to_owned();

    let (removed_files, freed_bytes, mut yellow_cleared) = tokio::task::spawn_blocking(move || {
        let busy = check_flashing_busy(&sys, gw, st.as_deref());
        clean_host_spool(&sys, &run, &scope_owned, &cfg, busy)
    })
    .await
    .map_err(|_| "内部错误".to_owned())??;

    if !yellow_cleared {
        yellow_cleared = reset_update_dvs(core).await;
    }

    let mb = (freed_bytes as f64) / 1_048_576.0;
    let message = if removed_files == 0 && freed_bytes == 0 {
        if yellow_cleared {
            "暂存目录已为空，已同步重置原车升级黄钟提示".into()
        } else {
            "当前没有未安装的升级暂存文件".into()
        }
    } else if yellow_cleared {
        format!("已安全清理 {removed_files} 个暂存文件（释放 {mb:.1} MB）并清除顶栏更新提示")
    } else {
        format!("已安全清理 {removed_files} 个暂存文件（释放 {mb:.1} MB）")
    };

    core.audit("evuios", None, "system", &message);
    crate::system::notify_car_popup(core, format!("✓ EvuiOS · {message}"), "#34d399");
    core.bus.send(To::System, "state.changed", json!({}));

    Ok(OtaCleanResult {
        removed_files,
        freed_bytes,
        scope: scope.into(),
        yellow_clock_cleared: yellow_cleared,
        message,
    })
}

/// Disable all OTA blocks cleanly (used by `system.restore_car`).
pub async fn disable_all(core: &Arc<Core>) {
    let _ = core.settings.change(|s| {
        s.ota_guard.block_firmware = false;
        s.ota_guard.block_maps_games = false;
        s.ota_guard.auto_clean_on_boot = false;
        s.service_geofence_bypass = false;
    });
    sync_geofence_flag(&core.cfg.run_root, false);
    core.vehicle.set_hook_state(Some(false), Some(false));
    let _ = apply_all(core).await;
}

/// Startup & wake reconciler: restores persisted OTA blocking rules and optionally runs boot auto-clean.
pub async fn run(core: Arc<Core>) {
    // Allow vehicle D-Bus snapshot to settle briefly before checking flashing/gear state.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (cfg, ssh_override, geo_bypass) = core.settings.read(|s| {
        (s.ota_guard.clone(), s.ssh_driving_override, s.service_geofence_bypass)
    });
    if geo_bypass {
        sync_geofence_flag(&core.cfg.run_root, true);
        core.vehicle.set_hook_state(Some(true), None);
    }
    if ssh_override && !core.cfg.dev {
        let sys = core.cfg.system_root.clone();
        let _ = tokio::task::spawn_blocking(move || crate::car_system::set_ssh_driving_override(&sys, true)).await;
    }
    if cfg.block_firmware || cfg.block_maps_games {
        let _ = apply_all(&core).await;
    }

    if cfg.block_firmware && cfg.auto_clean_on_boot {
        let marker = core.cfg.run_root.join("ota/auto_cleaned_boot");
        if !marker.exists() && (!core.vehicle.snapshot().connected || core.vehicle.is_parked()) {
            let sys = core.cfg.system_root.clone();
            let cache = tokio::task::spawn_blocking(move || ota_cache_status(&sys)).await.ok();
            let _ = fs::create_dir_all(core.cfg.run_root.join("ota"));
            let _ = fs::write(&marker, "1\n");
            if let Some(c) = cache
                && c.supported
                && !c.installing
                && c.firmware_bytes > 64 * 1024
                && let Ok(res) = clean_now(&core, "firmware").await
            {
                notices::show(&core, "evuios", "ota-auto-clean", &res.message, "info");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "evuios-ota-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hosts_overlay_neutralizes_va_domain_and_keeps_other_entries() {
        let orig = "# stock hosts\n127.0.0.1 localhost\n10.0.0.1 va.tesla.cn keep-me\n1.2.3.4 va.tesla.cn\n192.168.90.1 gateway # car\n";
        let built = build_va_block_hosts(orig);
        assert!(built.starts_with(HOSTS_MARKER));
        assert!(built.contains("127.0.0.1 localhost\n"));
        assert!(built.contains("10.0.0.1 keep-me\n"));
        assert!(!built.contains("1.2.3.4"));
        assert!(built.contains("192.168.90.1 gateway # car\n"));
        assert!(built.contains("0.0.0.0 va.tesla.cn va.tesla.cn.\n"));
        assert!(built.contains(":: va.tesla.cn va.tesla.cn.\n"));
    }

    #[test]
    fn infoz_spool_scan_and_clean_respects_scope_and_flashing_guard() {
        let sys = temp_dir("infoz");
        let run = temp_dir("infoz-run");
        fs::create_dir_all(sys.join("var/spool/zen-updater")).unwrap();
        fs::create_dir_all(sys.join("var/spool/gadget-updater")).unwrap();
        fs::create_dir_all(sys.join("opt/games/usr/staging")).unwrap();
        fs::write(sys.join("var/spool/zen-updater/fw.part"), vec![0u8; 4096]).unwrap();
        fs::write(sys.join("opt/games/usr/staging/pkg.download.1"), vec![0u8; 2048]).unwrap();
        fs::write(sys.join("var/spool/gadget-updater/map.pkg"), vec![0u8; 8192]).unwrap();
        // Ensure EvuiOS install dir is untouched!
        fs::create_dir_all(sys.join("opt/games/usr/evuios")).unwrap();
        fs::write(sys.join("opt/games/usr/evuios/keep"), b"safe").unwrap();

        let st = ota_cache_status(&sys);
        assert!(st.supported);
        assert!(!st.installing);
        assert_eq!(st.firmware_bytes, 6144);
        assert_eq!(st.maps_bytes, 8192);
        assert_eq!(st.bytes, 14336);

        // Flashing interlock must block cleaning.
        let blocked = check_flashing_busy(&sys, Some(true), None);
        assert!(blocked.is_some());
        let cfg = OtaGuardConfig::default();
        assert!(clean_host_spool(&sys, &run, "firmware", &cfg, blocked).is_err());

        // Firmware-only clean keeps maps/games and keeps /opt/games/usr/evuios intact.
        let (removed, freed, _) = clean_host_spool(&sys, &run, "firmware", &cfg, None).unwrap();
        assert_eq!(removed, 2);
        assert_eq!(freed, 6144);
        assert!(sys.join("var/spool/gadget-updater/map.pkg").exists());
        assert!(sys.join("opt/games/usr/evuios/keep").exists());

        // Scope "all" cleans gadget-updater too.
        let (removed2, freed2, _) = clean_host_spool(&sys, &run, "all", &cfg, None).unwrap();
        assert_eq!(removed2, 1);
        assert_eq!(freed2, 8192);
        assert!(!sys.join("var/spool/gadget-updater/map.pkg").exists());

        let _ = fs::remove_dir_all(&sys);
        let _ = fs::remove_dir_all(&run);
    }

    #[test]
    fn flashing_state_string_triggers_interlock() {
        let sys = temp_dir("flash-state");
        assert!(check_flashing_busy(&sys, Some(false), Some("InstallInProgress")).is_some());
        assert!(check_flashing_busy(&sys, Some(false), Some("InstallingFirmware")).is_some());
        assert!(check_flashing_busy(&sys, Some(false), Some("Idle")).is_none());
        let _ = fs::remove_dir_all(&sys);
    }
}
