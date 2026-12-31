//! Readings and switches of the car's Linux system.
//!
//! Everything here talks directly to the car's own Linux/D-Bus interfaces and never depends on
//! third-party toolboxes (such as PlaidBox's `tesla.toolbox`).

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize)]
pub struct DiskUsageInfo {
    pub mounted: bool,
    pub total_gb: f64,
    pub used_gb: f64,
    pub free_gb: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RealSystemSnapshot {
    pub cpu_temp_c: Option<f64>,
    pub mem_used_gb: f64,
    pub mem_total_gb: f64,
    pub uptime_hours: u64,
    pub app_disk: DiskUsageInfo,
    pub usb_disk: DiskUsageInfo,
    pub tailscale_ip: Option<String>,
    pub wlan_ip: Option<String>,
    pub lte_online: bool,
    pub ssh_online: bool,
    pub oem_hotspot_enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OtaCacheStatus {
    pub supported: bool,
    pub installing: bool,
    pub files: usize,
    pub bytes: u64,
    pub firmware_bytes: u64,
    pub maps_bytes: u64,
    pub games_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenshotResult {
    pub saved_path: String,
    pub local_path: String,
    pub usb: bool,
    pub size_kb: u64,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvuiHotspotState {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub ssid: String,
    #[serde(default)]
    pub channel: u8,
    #[serde(default)]
    pub frequency_mhz: u32,
    #[serde(default)]
    pub degraded_to_24g: bool,
    #[serde(default)]
    pub station_is_dfs: bool,
    #[serde(default)]
    pub station_channel: u8,
    #[serde(default)]
    pub concurrent_channels: u32,
    #[serde(default)]
    pub share_cellular: bool,
    #[serde(default)]
    pub share_cellular_active: bool,
    #[serde(default)]
    pub client_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarRestartKind {
    UiReload,
    FullReboot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CarRestartCaps {
    pub evuios: bool,
    pub ui_reload: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_reload_reason: Option<String>,
    pub full_reboot: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_reboot_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EnhancementStatus {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn statvfs_usage(path: &Path) -> DiskUsageInfo {
    if !path.exists() {
        return DiskUsageInfo {
            mounted: false,
            total_gb: 0.0,
            used_gb: 0.0,
            free_gb: 0.0,
        };
    }
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return DiskUsageInfo {
            mounted: false,
            total_gb: 0.0,
            used_gb: 0.0,
            free_gb: 0.0,
        };
    };
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(cpath.as_ptr(), &mut st) != 0 {
            return DiskUsageInfo {
                mounted: false,
                total_gb: 0.0,
                used_gb: 0.0,
                free_gb: 0.0,
            };
        }
        let frsize = if st.f_frsize > 0 { st.f_frsize } else { st.f_bsize } as f64;
        let total = (st.f_blocks as f64) * frsize / 1_073_741_824.0;
        let free = (st.f_bavail as f64) * frsize / 1_073_741_824.0;
        let used = (total - free).max(0.0);
        DiskUsageInfo {
            mounted: total > 0.05,
            total_gb: (total * 10.0).round() / 10.0,
            used_gb: (used * 10.0).round() / 10.0,
            free_gb: (free * 10.0).round() / 10.0,
        }
    }
}

/// Read cumulative CPU `(total, idle)` jiffies from `<system>/proc/stat` (zero forks).
pub fn read_cpu_stat(system: &Path) -> Option<(u64, u64)> {
    let txt = fs::read_to_string(system.join("proc/stat")).ok()?;
    let line = txt.lines().find(|l| l.starts_with("cpu "))?;
    let mut vals = line.split_whitespace().skip(1).filter_map(|t| t.parse::<u64>().ok());
    let user = vals.next()?;
    let nice = vals.next()?;
    let sys = vals.next()?;
    let idle = vals.next()?;
    let iowait = vals.next().unwrap_or(0);
    let irq = vals.next().unwrap_or(0);
    let softirq = vals.next().unwrap_or(0);
    let steal = vals.next().unwrap_or(0);
    let total = user
        .saturating_add(nice)
        .saturating_add(sys)
        .saturating_add(idle)
        .saturating_add(iowait)
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    Some((total, idle.saturating_add(iowait)))
}

/// Read the live shared state written by the standalone `evui.hotspot` daemon.
pub fn read_evui_hotspot_state(run_root: &Path, installed: bool) -> EvuiHotspotState {
    if !installed {
        return EvuiHotspotState::default();
    }
    let primary = run_root.join("hotspot/state.json");
    let mut candidates = vec![primary.clone()];
    if run_root == Path::new("/run/evuios") {
        let fallback = PathBuf::from("/run/evuios/hotspot/state.json");
        if fallback != primary {
            candidates.push(fallback);
        }
    }
    for p in candidates {
        let Ok(raw) = fs::read_to_string(&p) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else { continue };
        let state = v["state"].as_str().unwrap_or("off").to_owned();
        let pid = v["pid"].as_u64().unwrap_or(0) as i32;
        // Verify process liveness if pid > 0 (`EPERM` still means the process exists under another UID).
        let pid_alive = pid <= 0 || {
            let rc = unsafe { libc::kill(pid, 0) };
            rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        };
        let running = pid_alive && !matches!(state.as_str(), "" | "stopped");
        let enabled = running
            && v["enabled"]
                .as_bool()
                .unwrap_or(matches!(state.as_str(), "ready" | "starting" | "waiting"));
        let client_count = v["client_count"]
            .as_u64()
            .map(|n| n as usize)
            .unwrap_or_else(|| v["leases"].as_array().map_or(0, Vec::len));
        return EvuiHotspotState {
            available: true,
            running,
            enabled,
            state: if running { state } else { "off".into() },
            message: v["message"].as_str().unwrap_or("").to_owned(),
            ssid: v["ssid"].as_str().unwrap_or("").to_owned(),
            channel: v["channel"].as_u64().unwrap_or(0) as u8,
            frequency_mhz: v["frequency_mhz"].as_u64().unwrap_or(0) as u32,
            degraded_to_24g: running && v["degraded_to_24g"] == true,
            station_is_dfs: running && v["station_is_dfs"] == true,
            station_channel: v["station_channel"].as_u64().unwrap_or(0) as u8,
            concurrent_channels: v["concurrent_channels"].as_u64().unwrap_or(0) as u32,
            share_cellular: v["share_cellular"].as_bool().unwrap_or(v["share_cellular_active"] == true),
            share_cellular_active: running && v["share_cellular_active"] == true,
            client_count: if running { client_count } else { 0 },
        };
    }
    EvuiHotspotState {
        available: true,
        running: false,
        state: "off".into(),
        message: "车机热点未开启".into(),
        ..Default::default()
    }
}

/// Atomically enqueue a UI command JSON for the standalone `evui.hotspot` daemon.
pub fn send_evui_hotspot_request(data_dir: &Path, payload: &serde_json::Value) -> Result<(), String> {
    let files_dir = data_dir.join("files");
    fs::create_dir_all(&files_dir).map_err(|e| format!("无法准备热点控制目录：{e}"))?;
    let tmp = files_dir.join(format!("request.tmp.{}", std::process::id()));
    let dst = files_dir.join("request.json");
    let body = serde_json::to_vec(payload).map_err(|e| format!("热点指令编码失败：{e}"))?;
    fs::write(&tmp, body).map_err(|e| format!("写入热点指令失败：{e}"))?;
    fs::rename(&tmp, &dst).map_err(|e| format!("提交热点指令失败：{e}"))?;
    Ok(())
}

/// Capture a lossless full-screen PNG of the car display (`DISPLAY=:0.0`), preferring a writable
/// USB drive under `EvuiOS_Screenshots/` and always keeping a local copy under `store_root/screenshots/`.
pub fn capture_screenshot(system: &Path, store_root: &Path) -> Result<ScreenshotResult, String> {
    let shot_dir = store_root.join("screenshots");
    fs::create_dir_all(&shot_dir).map_err(|e| format!("无法创建截图目录：{e}"))?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let filename = format!("evuios_{ts}.png");
    let local_dst = shot_dir.join(&filename);

    let mut captured = false;
    let imlib = system.join("usr/bin/imlib2_grab");
    if imlib.is_file() {
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0.0".into());
        let ok = Command::new(&imlib)
            .env("DISPLAY", display)
            .arg(&local_dst)
            .output()
            .is_ok_and(|o| o.status.success());
        if ok && fs::metadata(&local_dst).is_ok_and(|m| m.len() > 0) {
            captured = true;
        }
    }
    if !captured {
        let tesla_shot = system.join("usr/local/bin/screenshot");
        if tesla_shot.is_file() {
            let tag = format!("evuios-{ts}");
            let _ = Command::new(&tesla_shot).arg(&tag).output();
            let dir = system.join("home/tesla/.Tesla/data/screenshots");
            if let Ok(entries) = fs::read_dir(dir) {
                let found = entries
                    .flatten()
                    .map(|e| e.path())
                    .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains(&tag) && n.ends_with(".png")));
                if let Some(src) = found
                    && fs::copy(&src, &local_dst).is_ok()
                    && fs::metadata(&local_dst).is_ok_and(|m| m.len() > 0)
                {
                    captured = true;
                }
            }
        }
    }
    if !captured {
        return Err("截屏失败：当前环境未找到 imlib2_grab / screenshot 或 X11 尚未就绪".into());
    }

    let bytes = fs::metadata(&local_dst).map(|m| m.len()).unwrap_or(0);
    let size_kb = bytes.div_ceil(1024);

    // Try copying to the first writable USB mount under `system_root`.
    let mut usb_candidates: Vec<PathBuf> = vec![system.join("mnt/usb"), system.join("mnt/lightshow")];
    for parent in ["mnt/media", "media"] {
        if let Ok(entries) = fs::read_dir(system.join(parent)) {
            for e in entries.flatten() {
                if e.path().is_dir() {
                    usb_candidates.push(e.path());
                }
            }
        }
    }
    let mut usb_saved: Option<PathBuf> = None;
    for dir in usb_candidates {
        if !dir.is_dir() {
            continue;
        }
        let target_dir = dir.join("EvuiOS_Screenshots");
        if fs::create_dir_all(&target_dir).is_ok() {
            let dst = target_dir.join(&filename);
            if fs::copy(&local_dst, &dst).is_ok() {
                usb_saved = Some(dst);
                break;
            }
        }
    }

    let local_str = local_dst.display().to_string();
    if let Some(usb_path) = usb_saved {
        let usb_str = usb_path.display().to_string();
        Ok(ScreenshotResult {
            saved_path: usb_str.clone(),
            local_path: local_str,
            usb: true,
            size_kb,
            message: format!("截图已保存至 U 盘：{usb_str}（{size_kb} KB）"),
        })
    } else {
        Ok(ScreenshotResult {
            saved_path: local_str.clone(),
            local_path: local_str.clone(),
            usb: false,
            size_kb,
            message: format!("未检测到可写 U 盘，截图已保存在车机：{local_str}（{size_kb} KB）"),
        })
    }
}

fn read_cpu_temp_c() -> Option<f64> {
    let mut candidates = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/class/thermal") {
        for e in entries.flatten() {
            candidates.push(e.path().join("temp"));
        }
    }
    if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
        for e in entries.flatten() {
            candidates.push(e.path().join("temp1_input"));
        }
    }
    for p in candidates {
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(v) = raw.trim().parse::<f64>()
            && v > 1000.0
            && v < 125_000.0
        {
            return Some(((v / 100.0).round()) / 10.0);
        }
    }
    None
}

fn read_mem_gb() -> (f64, f64) {
    let Some((total, left)) = crate::procs::memory() else {
        return (0.0, 0.0);
    };
    let gb = |bytes: u64| (bytes as f64 / 1_073_741_824.0 * 10.0).round() / 10.0;
    (gb(total.saturating_sub(left)), gb(total))
}

fn sys_path(system: &Path, rel: &str) -> PathBuf {
    let rel = rel.trim_start_matches('/');
    if system == Path::new("/") {
        PathBuf::from(format!("/{rel}"))
    } else {
        system.join(rel)
    }
}

fn run_cmd_timeout(mut cmd: Command, timeout: Duration) -> Option<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = out_pipe.take() {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = err_pipe.take() {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break None,
        }
    }?;
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    Some(std::process::Output { status, stdout, stderr })
}

fn read_uptime_hours(system: &Path) -> u64 {
    fs::read_to_string(sys_path(system, "proc/uptime"))
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|sec| (sec / 3600.0) as u64)
        .unwrap_or(0)
}

fn read_iface_ipv4(system: &Path, iface: &str) -> Option<String> {
    if !sys_path(system, &format!("sys/class/net/{iface}")).exists() {
        return None;
    }
    let mut cmd = Command::new("ip");
    cmd.args(["-4", "-br", "addr", "show", "dev", iface]);
    let out = run_cmd_timeout(cmd, Duration::from_millis(1200))?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    // Format: `tailscale0 UNKNOWN 100.64.0.10/32`
    for tok in txt.split_whitespace().skip(2) {
        let ip = tok.split('/').next().unwrap_or("");
        if ip.chars().filter(|&c| c == '.').count() == 3 {
            return Some(ip.to_owned());
        }
    }
    None
}

fn tcp_port_listening_hex(system: &Path, port: u16) -> bool {
    let needle = format!(":{port:04X} ");
    for rel in ["proc/net/tcp", "proc/net/tcp6"] {
        if let Ok(txt) = fs::read_to_string(sys_path(system, rel))
            && txt.lines().skip(1).any(|line| {
                let mut cols = line.split_whitespace();
                let _ = cols.next();
                let local = cols.next().unwrap_or("");
                let state = cols.nth(1).unwrap_or("");
                state == "0A" && local.ends_with(needle.trim_end())
            })
        {
            return true;
        }
    }
    false
}

fn gdbus_path(system: &Path) -> Option<PathBuf> {
    let p = system.join("usr/bin/gdbus");
    p.is_file().then_some(p)
}

/// Whether the car exposes `gdbus` to talk to `com.tesla.ConnmanDbus` directly (independent of any toolbox).
pub fn oem_hotspot_supported(system: &Path) -> bool {
    gdbus_path(system).is_some()
}

pub fn query_oem_hotspot_enabled(system: &Path) -> bool {
    let Some(gdbus) = gdbus_path(system) else {
        return false;
    };
    let mut cmd = Command::new(gdbus);
    cmd.args([
        "call",
        "--system",
        "--dest",
        "com.tesla.ConnmanDbus",
        "--object-path",
        "/ConnmanDbus",
        "--method",
        "org.freedesktop.DBus.Properties.Get",
        "com.tesla.ConnmanDbus",
        "SapEnabled",
    ]);
    let Some(out) = run_cmd_timeout(cmd, Duration::from_millis(1500)) else {
        return false;
    };
    out.status.success() && String::from_utf8_lossy(&out.stdout).contains("true")
}

pub fn collect_system_snapshot(store_root: &Path, system: &Path) -> RealSystemSnapshot {
    collect_system_snapshot_with_options(store_root, system, true)
}

pub fn collect_system_snapshot_with_options(store_root: &Path, system: &Path, query_oem_hotspot: bool) -> RealSystemSnapshot {
    let (mem_used_gb, mem_total_gb) = read_mem_gb();
    let usb_root = sys_path(system, "mnt/usb");
    let usb_mounted_dir = usb_root.join("TeslaCam").is_dir();
    let usb_disk = if usb_mounted_dir {
        statvfs_usage(&usb_root)
    } else {
        DiskUsageInfo {
            mounted: false,
            total_gb: 0.0,
            used_gb: 0.0,
            free_gb: 0.0,
        }
    };

    RealSystemSnapshot {
        cpu_temp_c: read_cpu_temp_c(),
        mem_used_gb,
        mem_total_gb,
        uptime_hours: read_uptime_hours(system),
        app_disk: statvfs_usage(store_root),
        usb_disk,
        tailscale_ip: read_iface_ipv4(system, "tailscale0"),
        wlan_ip: read_iface_ipv4(system, "wlan0"),
        lte_online: read_iface_ipv4(system, "eth0.2").is_some(),
        ssh_online: tcp_port_listening_hex(system, 22) || tcp_port_listening_hex(system, 2222),
        oem_hotspot_enabled: query_oem_hotspot && query_oem_hotspot_enabled(system),
    }
}

/// The car's own command that keeps it awake: for how many minutes, and who asks.
const KEEP_ALIVE: &str = "usr/local/bin/keep-ice-alive-permissive";

pub fn keep_awake_supported(system: &Path) -> bool {
    system.join(KEEP_ALIVE).is_file()
}

/// Keeps the car awake for so many minutes from now on. 0: no longer.
pub fn keep_awake(system: &Path, minutes: u64) -> Result<(), String> {
    let own = system.join(KEEP_ALIVE);
    if !own.is_file() {
        return if minutes == 0 { Ok(()) } else { Err("这台车没有自带的防休眠程序".into()) };
    }
    // It knows no way back. What it was asked for last runs out by itself.
    if minutes == 0 {
        return Ok(());
    }
    let mut command = Command::new(own);
    command.arg(minutes.to_string()).arg("evuios");
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).spawn().map_err(|e| format!("防休眠没有开启：{e}"))?;
    for _ in 0..100 {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(format!("车机没有接受防休眠的请求（{s}）")),
            _ => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    // One that only comes back when the time is over is as good.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The modem takes about 13 seconds, longer when the car has just woken up.
const HOTSPOT_TAKES: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(25) };
const HOTSPOT_POLL: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_millis(500) };

/// Toggle Tesla OEM Wi-Fi Hotspot directly via `com.tesla.ConnmanDbus.ToggleSap`.
pub fn set_oem_hotspot(system: &Path, enable: bool) -> (bool, String) {
    let Some(gdbus) = gdbus_path(system) else {
        return (false, "当前环境不存在 gdbus（非实车环境或缺少系统接口）".into());
    };
    let val = if enable { "true" } else { "false" };
    match Command::new(gdbus)
        .args([
            "call",
            "--system",
            "--dest",
            "com.tesla.ConnmanDbus",
            "--object-path",
            "/ConnmanDbus",
            "--method",
            "com.tesla.ConnmanDbus.ToggleSap",
            val,
        ])
        .output()
    {
        Ok(out) if out.status.success() => {
            let until = Instant::now() + HOTSPOT_TAKES;
            while query_oem_hotspot_enabled(system) != enable {
                if Instant::now() >= until {
                    let what = if enable { "打开" } else { "关闭" };
                    return (
                        false,
                        format!("车机收到了，但等了 {} 秒热点还没有{what}。车刚醒时会慢一些，请过一会儿再试", HOTSPOT_TAKES.as_secs()),
                    );
                }
                std::thread::sleep(HOTSPOT_POLL);
            }
            (true, if enable { "原厂热点已开启" } else { "原厂热点已关闭" }.into())
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            (false, format!("原车热点接口拒绝：{err}"))
        }
        Err(e) => (false, format!("调用 D-Bus 失败：{e}")),
    }
}

/// OTA spool & flashing checks now live in `crate::ota`.
/// Whether the car appears to be actively staging or installing an OTA update.
pub fn ota_is_installing(system: &Path) -> bool {
    crate::ota::ota_is_installing(system)
}

/// Inspect residual OTA cache status across both INFOZ real spool directories and legacy paths.
pub fn ota_cache_status(system: &Path) -> OtaCacheStatus {
    crate::ota::ota_cache_status(system)
}

/// Clean residual uninstalled OTA cache files natively. Caller must enforce P-gear interlock first.
pub fn clean_ota_cache(system: &Path) -> (bool, String) {
    let run = std::env::temp_dir().join(format!("evuios-ota-clean-{}", std::process::id()));
    let cfg = crate::state::OtaGuardConfig::default();
    match crate::ota::clean_host_spool(system, &run, "firmware", &cfg, None) {
        Ok((0, 0, _)) => (true, "当前没有未安装的升级缓存文件".into()),
        Ok((removed_files, removed_bytes, _)) => {
            let mb = (removed_bytes as f64) / 1_048_576.0;
            (true, format!("已清理 {removed_files} 个升级缓存文件（释放 {mb:.1} MB）"))
        }
        Err(e) => (false, e),
    }
}

/// Independent check for whether native service-mode-persist control exists on this car.
/// EvuiOS does not fall back to PlaidBox's `tesla.toolbox`; until a native verified interface is
/// confirmed for this firmware, it reports the unavailability reason clearly.
pub fn service_persist_status(_system: &Path) -> EnhancementStatus {
    EnhancementStatus {
        available: false,
        reason: Some("当前车机未发现独立的工程模式跨重启开关，已解除对第三方工具箱的依赖，待实车适配".into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RescueKind {
    CleanCache,
    RestartUpdater,
    ReloadNetwork,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RescueResult {
    pub action: String,
    pub freed_kb: u64,
    pub removed_files: usize,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SshOverrideStatus {
    pub supported: bool,
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Inspect OEM port-22 driving SSH override (`/var/etc/override-ssh`, honored by `/sbin/ssh-config`).
pub fn ssh_driving_override_status(system: &Path) -> SshOverrideStatus {
    let var_etc = system.join("var/etc");
    let flag = var_etc.join("override-ssh");
    let supported = var_etc.is_dir() || system.join("sbin/ssh-config").is_file();
    SshOverrideStatus {
        supported,
        active: flag.is_file(),
        reason: (!supported).then(|| "当前环境不存在 /var/etc 目录（非实车环境）".into()),
    }
}

/// Toggle OEM port-22 driving SSH override (`/var/etc/override-ssh`).
pub fn set_ssh_driving_override(system: &Path, enable: bool) -> Result<String, String> {
    let var_etc = system.join("var/etc");
    let flag = var_etc.join("override-ssh");
    if !enable {
        if flag.exists() {
            fs::remove_file(&flag).map_err(|e| format!("移除 /var/etc/override-ssh 失败：{e}"))?;
        }
        return Ok("已恢复原厂行车 SSH 策略（挂 D/R 挡限制新连入原厂 22 端口）".into());
    }
    if !var_etc.is_dir() {
        fs::create_dir_all(&var_etc).map_err(|e| format!("创建 /var/etc 目录失败：{e}"))?;
    }
    fs::write(&flag, "# EvuiOS driving SSH override\n")
        .map_err(|e| format!("写入 /var/etc/override-ssh 失败：{e}"))?;
    Ok("已开启原厂 22 端口行车不断连（/var/etc/override-ssh 已置位）".into())
}

fn clean_tree_files(dir: &Path, removed_files: &mut usize, freed_bytes: &mut u64) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let Ok(meta) = fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            clean_tree_files(&p, removed_files, freed_bytes);
            let _ = fs::remove_dir(&p);
        } else if meta.file_type().is_file() {
            let len = meta.len();
            if fs::remove_file(&p).is_ok() {
                *removed_files += 1;
                *freed_bytes = freed_bytes.saturating_add(len);
            }
        }
    }
}

/// Run a quick rescue maintenance action (cache cleanup / restart updater / reload ConnMan network stack).
pub fn execute_rescue(
    system: &Path,
    run_root: &Path,
    kind: RescueKind,
    ota_block_active: bool,
) -> Result<RescueResult, String> {
    match kind {
        RescueKind::CleanCache => {
            let mut removed_files = 0usize;
            let mut freed_bytes = 0u64;
            let mesa = system.join("home/tesla/.cache/mesa_shader_cache");
            if mesa.is_dir() {
                clean_tree_files(&mesa, &mut removed_files, &mut freed_bytes);
            }
            let cef_root = system.join("home/tesla-cef");
            if let Ok(entries) = fs::read_dir(&cef_root) {
                for e in entries.flatten() {
                    let profile = e.path();
                    if !fs::symlink_metadata(&profile).is_ok_and(|m| m.file_type().is_dir()) {
                        continue;
                    }
                    for sub in ["Cache", "Code Cache"] {
                        let d = profile.join(sub);
                        if d.is_dir() {
                            clean_tree_files(&d, &mut removed_files, &mut freed_bytes);
                        }
                    }
                }
            }
            let tmp = system.join("tmp");
            if let Ok(entries) = fs::read_dir(&tmp) {
                for e in entries.flatten() {
                    if e.file_name().to_str().is_some_and(|n| n.starts_with("evuios-tmp.")) {
                        let p = e.path();
                        if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file()) {
                            let len = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                            if fs::remove_file(&p).is_ok() {
                                removed_files += 1;
                                freed_bytes = freed_bytes.saturating_add(len);
                            }
                        }
                    }
                }
            }
            let _ = crate::updates::trim_log(run_root);
            let freed_kb = freed_bytes.div_ceil(1024);
            let mb = (freed_bytes as f64) / 1_048_576.0;
            let message = if removed_files == 0 {
                "缓存目录已很干净，同步整理了运行日志".into()
            } else {
                format!("已清理 {removed_files} 个着色器与浏览器缓存文件（释放 {mb:.1} MB）")
            };
            Ok(RescueResult {
                action: "clean_cache".into(),
                freed_kb,
                removed_files,
                message,
            })
        }
        RescueKind::RestartUpdater => {
            if crate::ota::ota_is_installing(system) {
                return Err("车机正在刷写系统升级，禁止重启 OTA 更新器".into());
            }
            if ota_block_active {
                return Err("当前已开启 OTA 升级拦截，请先关闭拦截再重启原车更新器".into());
            }
            let emit = system.join("usr/local/bin/emit-restart-updater");
            if emit.is_file() {
                let cmd = Command::new(emit);
                if run_cmd_timeout(cmd, Duration::from_secs(6)).is_some_and(|o| o.status.success()) {
                    return Ok(RescueResult {
                        action: "restart_updater".into(),
                        freed_kb: 0,
                        removed_files: 0,
                        message: "已通过原厂指令重启 OTA 软件更新服务".into(),
                    });
                }
            }
            let sv = [system.join("sbin/sv"), system.join("usr/bin/sv")]
                .into_iter()
                .find(|p| p.is_file())
                .ok_or_else(|| "当前环境未找到 OTA 更新器服务控制工具".to_owned())?;
            let mut cmd = Command::new(sv);
            cmd.args(["restart", "updater"]);
            let out = run_cmd_timeout(cmd, Duration::from_secs(6))
                .ok_or_else(|| "重启 OTA 更新器超时".to_owned())?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                return Err(format!("重启 OTA 更新器失败：{err}"));
            }
            Ok(RescueResult {
                action: "restart_updater".into(),
                freed_kb: 0,
                removed_files: 0,
                message: "已重启 OTA 软件更新服务".into(),
            })
        }
        RescueKind::ReloadNetwork => {
            let sv = [system.join("sbin/sv"), system.join("usr/bin/sv")]
                .into_iter()
                .find(|p| p.is_file())
                .ok_or_else(|| "当前环境未找到网络栈服务控制工具（connman）".to_owned())?;
            let mut cmd = Command::new(sv);
            cmd.args(["restart", "connman"]);
            let out = run_cmd_timeout(cmd, Duration::from_secs(8))
                .ok_or_else(|| "重载网络栈超时".to_owned())?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                return Err(format!("重载网络栈失败：{err}"));
            }
            Ok(RescueResult {
                action: "reload_network".into(),
                freed_kb: 0,
                removed_files: 0,
                message: "已发送网络服务栈（ConnMan）重载指令，Wi-Fi 与热点将在数秒内恢复".into(),
            })
        }
    }
}

/// Native car restart commands available under `system_root`.
pub fn car_restart_capabilities(system: &Path) -> CarRestartCaps {
    let has_ui_sv = system.join("usr/bin/sv").is_file() && system.join("etc/sv/qtcar").is_dir();
    let has_pkill = system.join("usr/bin/pkill").is_file() || system.join("bin/pkill").is_file();
    let ui_reload = has_ui_sv || has_pkill;
    let full_reboot = system.join("sbin/reboot").is_file() || system.join("usr/sbin/reboot").is_file();
    CarRestartCaps {
        evuios: true,
        ui_reload,
        ui_reload_reason: (!ui_reload).then(|| "未找到原车界面重载命令（非实车环境或缺少系统工具）".into()),
        full_reboot,
        full_reboot_reason: (!full_reboot).then(|| "未找到整机重启命令（非实车环境或缺少系统工具）".into()),
    }
}

/// Run a native UI soft reload or full MCU reboot. Caller must enforce in-car screen, P-gear,
/// and explicit confirmation before calling.
pub fn execute_car_restart(system: &Path, kind: CarRestartKind) -> Result<String, String> {
    match kind {
        CarRestartKind::UiReload => {
            let sv = system.join("usr/bin/sv");
            if sv.is_file() && system.join("etc/sv/qtcar").is_dir() {
                let out = Command::new(sv).args(["restart", "qtcar"]).output().map_err(|e| format!("无法重载原车界面：{e}"))?;
                if out.status.success() {
                    return Ok("已请求重载原车界面，屏幕会短暂黑屏后恢复".into());
                }
                let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                return Err(format!("原车界面重载失败：{err}"));
            }
            let pkill = [system.join("usr/bin/pkill"), system.join("bin/pkill")].into_iter().find(|p| p.is_file());
            let Some(pkill) = pkill else {
                return Err("这台车没有找到可用的原车界面重载命令".into());
            };
            let out = Command::new(pkill).args(["-TERM", "QtCar"]).output().map_err(|e| format!("无法重载原车界面：{e}"))?;
            if out.status.success() {
                Ok("已请求重载原车界面，屏幕会短暂黑屏后恢复".into())
            } else {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                Err(format!("原车界面重载失败：{err}"))
            }
        }
        CarRestartKind::FullReboot => {
            if let Some(sync) = [system.join("bin/sync"), system.join("usr/bin/sync")].into_iter().find(|p| p.is_file()) {
                let _ = Command::new(sync).status();
            }
            let reboot = [system.join("sbin/reboot"), system.join("usr/sbin/reboot")].into_iter().find(|p| p.is_file());
            let Some(reboot) = reboot else {
                return Err("这台车没有找到整机重启命令".into());
            };
            let out = Command::new(reboot).output().map_err(|e| format!("无法执行整机重启：{e}"))?;
            if out.status.success() {
                Ok("已发送整机重启指令，重启完成后需要重新启动 EvuiOS".into())
            } else {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                Err(format!("整机重启失败：{err}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("evuios-carsys-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn put_script(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn oem_hotspot_works_without_any_toolbox() {
        let root = temp_root("hotspot");
        assert!(!oem_hotspot_supported(&root));
        let state = root.join("sap_state");
        put_script(
            &root,
            "usr/bin/gdbus",
            &format!(
                "case \"$*\" in\n\
                 *ToggleSap*true*) echo true > '{}'; echo '()' ;;\n\
                 *ToggleSap*false*) echo false > '{}'; echo '()' ;;\n\
                 *SapEnabled*) if [ \"$(cat '{}' 2>/dev/null)\" = true ]; then echo '(<true>,)'; else echo '(<false>,)'; fi ;;\n\
                 esac",
                state.display(),
                state.display(),
                state.display()
            ),
        );
        assert!(oem_hotspot_supported(&root));
        assert!(!query_oem_hotspot_enabled(&root));
        let (ok, msg) = set_oem_hotspot(&root, true);
        assert!(ok && msg.contains("已开启"), "{msg}");
        assert!(query_oem_hotspot_enabled(&root));
        let (ok, msg) = set_oem_hotspot(&root, false);
        assert!(ok && msg.contains("已关闭"), "{msg}");
        assert!(!query_oem_hotspot_enabled(&root));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn keep_awake_never_falls_back_to_plaidbox_toolbox() {
        let root = temp_root("awake");
        put_script(&root, "opt/games/usr/appstore/webapps/tesla.toolbox/backend/helper.sh", "exit 0");
        assert!(!keep_awake_supported(&root), "PlaidBox toolbox must not count as EvuiOS support");
        assert!(keep_awake(&root, 30).is_err());
        put_script(&root, "usr/local/bin/keep-ice-alive-permissive", "exit 0");
        assert!(keep_awake_supported(&root));
        assert!(keep_awake(&root, 30).is_ok());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ota_cache_clean_respects_installing_guard_and_symlinks() {
        let root = temp_root("ota");
        assert!(!ota_cache_status(&root).supported);
        let dl = root.join("var/spool/ota/downloads");
        fs::create_dir_all(&dl).unwrap();
        let pkg = dl.join("2026.30.tar");
        fs::write(&pkg, vec![7u8; 2 * 1024 * 1024]).unwrap();
        let outside = root.join("keep.txt");
        fs::write(&outside, "important").unwrap();
        std::os::unix::fs::symlink(&outside, dl.join("link.tar")).unwrap();

        // Active install marker blocks cleaning.
        let lock = root.join("var/spool/ota/installing");
        fs::write(&lock, "1").unwrap();
        let st = ota_cache_status(&root);
        assert!(st.supported && st.installing && st.files == 1);
        let (ok, msg) = clean_ota_cache(&root);
        assert!(!ok && msg.contains("升级"), "{msg}");
        assert!(pkg.exists());

        // Removing marker allows safe cleanup without touching symlink target.
        fs::remove_file(&lock).unwrap();
        let (ok, msg) = clean_ota_cache(&root);
        assert!(ok && msg.contains("2.0 MB"), "{msg}");
        assert!(!pkg.exists() && outside.exists());
        let st = ota_cache_status(&root);
        assert_eq!((st.files, st.bytes), (0, 0));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn native_restart_commands_use_system_root_tools() {
        let root = temp_root("restart");
        let caps = car_restart_capabilities(&root);
        assert!(caps.evuios && !caps.ui_reload && !caps.full_reboot);
        assert!(execute_car_restart(&root, CarRestartKind::UiReload).is_err());
        assert!(execute_car_restart(&root, CarRestartKind::FullReboot).is_err());

        let log = root.join("calls.log");
        fs::create_dir_all(root.join("etc/sv/qtcar")).unwrap();
        put_script(&root, "usr/bin/sv", &format!("echo \"sv $*\" >> '{}'", log.display()));
        put_script(&root, "sbin/reboot", &format!("echo \"reboot\" >> '{}'", log.display()));
        let caps = car_restart_capabilities(&root);
        assert!(caps.ui_reload && caps.full_reboot);
        assert!(execute_car_restart(&root, CarRestartKind::UiReload).is_ok());
        assert!(execute_car_restart(&root, CarRestartKind::FullReboot).is_ok());
        assert_eq!(fs::read_to_string(&log).unwrap(), "sv restart qtcar\nreboot\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn screenshot_captures_locally_and_copies_to_usb_when_present() {
        let sys = temp_root("shot-sys");
        let store = temp_root("shot-store");
        assert!(capture_screenshot(&sys, &store).is_err());

        put_script(&sys, "usr/bin/imlib2_grab", "printf '\\211PNG\\r\\n\\032\\nFAKEPNG' > \"$1\"");
        let r1 = capture_screenshot(&sys, &store).expect("local fallback screenshot");
        assert!(!r1.usb && Path::new(&r1.local_path).is_file() && r1.size_kb >= 1);

        // Attach writable USB mount under system_root/mnt/usb
        fs::create_dir_all(sys.join("mnt/usb")).unwrap();
        let r2 = capture_screenshot(&sys, &store).expect("usb screenshot");
        assert!(r2.usb && r2.saved_path.contains("EvuiOS_Screenshots") && Path::new(&r2.saved_path).is_file());

        let _ = fs::remove_dir_all(sys);
        let _ = fs::remove_dir_all(store);
    }

    #[test]
    fn ota_cache_reports_split_firmware_maps_and_games_bytes() {
        let root = temp_root("ota-split");
        fs::create_dir_all(root.join("var/spool/ota/downloads")).unwrap();
        fs::create_dir_all(root.join("var/spool/ota/maps")).unwrap();
        fs::create_dir_all(root.join("var/spool/ota/games")).unwrap();
        fs::write(root.join("var/spool/ota/downloads/fw.tar"), vec![1u8; 4096]).unwrap();
        fs::write(root.join("var/spool/ota/maps/cn.pak"), vec![2u8; 8192]).unwrap();
        fs::write(root.join("var/spool/ota/games/cuphead.pak"), vec![3u8; 2048]).unwrap();

        let st = ota_cache_status(&root);
        assert!(st.supported);
        assert_eq!(st.firmware_bytes, 4096);
        assert_eq!(st.maps_bytes, 8192);
        assert_eq!(st.games_bytes, 2048);
        assert_eq!(st.bytes, 4096 + 8192 + 2048);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn evui_hotspot_state_and_request_ipc_work() {
        let run = temp_root("hs-run");
        let data = temp_root("hs-data");
        assert!(!read_evui_hotspot_state(&run, false).available);

        fs::create_dir_all(run.join("hotspot")).unwrap();
        fs::write(
            run.join("hotspot/state.json"),
            serde_json::json!({
                "pid": std::process::id(),
                "state": "ready",
                "message": "热点运行中（5 GHz）",
                "ssid": "EvuiOS-5G",
                "channel": 36,
                "frequency_mhz": 5180,
                "share_cellular_active": true,
                "leases": ["10.77.0.2", "10.77.0.3"]
            })
            .to_string(),
        )
        .unwrap();
        let st = read_evui_hotspot_state(&run, true);
        assert!(st.available && st.running && st.enabled && st.state == "ready" && st.share_cellular_active && st.client_count == 2);

        // Waiting state with explicit enabled=true stays toggleable-off from status bar.
        fs::write(
            run.join("hotspot/state.json"),
            serde_json::json!({
                "pid": std::process::id(),
                "enabled": true,
                "state": "waiting",
                "message": "车机 Wi-Fi 没有打开",
            })
            .to_string(),
        )
        .unwrap();
        let waiting = read_evui_hotspot_state(&run, true);
        assert!(waiting.running && waiting.enabled && waiting.state == "waiting");

        send_evui_hotspot_request(&data, &serde_json::json!({"do": "set_enabled", "enabled": false})).unwrap();
        let req = fs::read_to_string(data.join("files/request.json")).unwrap();
        assert!(req.contains("set_enabled"));

        let _ = fs::remove_dir_all(run);
        let _ = fs::remove_dir_all(data);
    }
}
