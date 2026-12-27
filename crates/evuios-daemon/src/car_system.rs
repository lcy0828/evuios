//! Readings and switches of the car's Linux system.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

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

fn read_uptime_hours() -> u64 {
    fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|sec| (sec / 3600.0) as u64)
        .unwrap_or(0)
}

fn read_iface_ipv4(iface: &str) -> Option<String> {
    if !Path::new("/sys/class/net").join(iface).exists() {
        return None;
    }
    let out = Command::new("ip")
        .args(["-4", "-br", "addr", "show", "dev", iface])
        .output()
        .ok()?;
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

fn tcp_port_listening_hex(port: u16) -> bool {
    let needle = format!(":{port:04X} ");
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(txt) = fs::read_to_string(path)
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

fn query_oem_hotspot_enabled() -> bool {
    if !Path::new("/usr/bin/gdbus").is_file() {
        return false;
    }
    let Ok(out) = Command::new("gdbus")
        .args([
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
        ])
        .output()
    else {
        return false;
    };
    out.status.success() && String::from_utf8_lossy(&out.stdout).contains("true")
}

pub fn collect_system_snapshot(store_root: &Path) -> RealSystemSnapshot {
    let (mem_used_gb, mem_total_gb) = read_mem_gb();
    let usb_mounted_dir = Path::new("/mnt/usb/TeslaCam").is_dir();
    let usb_disk = if usb_mounted_dir {
        statvfs_usage(Path::new("/mnt/usb"))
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
        uptime_hours: read_uptime_hours(),
        app_disk: statvfs_usage(store_root),
        usb_disk,
        tailscale_ip: read_iface_ipv4("tailscale0"),
        wlan_ip: read_iface_ipv4("wlan0"),
        lte_online: read_iface_ipv4("eth0.2").is_some(),
        ssh_online: tcp_port_listening_hex(22) || tcp_port_listening_hex(2222),
        oem_hotspot_enabled: query_oem_hotspot_enabled(),
    }
}

/// The car's own command that keeps it awake: for how many minutes, and who asks.
const KEEP_ALIVE: &str = "usr/local/bin/keep-ice-alive-permissive";
/// A script of another app. Not on every car.
const TOOLBOX: &str = "opt/games/usr/appstore/webapps/tesla.toolbox/backend/helper.sh";

pub fn keep_awake_supported(system: &Path) -> bool {
    system.join(KEEP_ALIVE).is_file() || has_toolbox(system)
}

pub fn has_toolbox(system: &Path) -> bool {
    system.join(TOOLBOX).is_file()
}

/// Keeps the car awake for so many minutes from now on. 0: no longer.
pub fn keep_awake(system: &Path, minutes: u64) -> Result<(), String> {
    let (own, toolbox) = (system.join(KEEP_ALIVE), system.join(TOOLBOX));
    let mut command = if own.is_file() {
        // It knows no way back. What it was asked for last runs out by itself.
        if minutes == 0 {
            return Ok(());
        }
        let mut c = Command::new(own);
        c.arg(minutes.to_string()).arg("evuios");
        c
    } else if toolbox.is_file() {
        let mut c = Command::new("bash");
        c.arg(toolbox).arg("set-awake").arg(minutes.to_string());
        c
    } else {
        return if minutes == 0 { Ok(()) } else { Err("这台车没有防休眠的功能".into()) };
    };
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
const HOTSPOT_TAKES: Duration = Duration::from_secs(25);

/// Toggle Tesla OEM Wi-Fi Hotspot via `com.tesla.ConnmanDbus.ToggleSap`. Comes back when it is done.
pub fn set_oem_hotspot(enable: bool) -> (bool, String) {
    if !Path::new("/usr/bin/gdbus").is_file() {
        return (false, "当前环境不存在 gdbus（非实车环境）".into());
    }
    let val = if enable { "true" } else { "false" };
    match Command::new("gdbus")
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
            while query_oem_hotspot_enabled() != enable {
                if Instant::now() >= until {
                    let what = if enable { "打开" } else { "关闭" };
                    return (false, format!("车机收到了，但等了 {} 秒热点还没有{what}。车刚醒时会慢一些，请过一会儿再试", HOTSPOT_TAKES.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            (true, if enable { "原厂热点已开启" } else { "原厂热点已关闭" }.into())
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            (false, format!("原车热点接口拒绝: {err}"))
        }
        Err(e) => (false, format!("调用 D-Bus 失败: {e}")),
    }
}

/// Options of the toolbox script. Not on every car, see [`has_toolbox`].
pub fn apply_oem_enhancement_action(system: &Path, key: &str, enable: bool) -> (bool, String) {
    let (args, done): (&[&str], _) = match (key, enable) {
        ("ota_guard", true) => (&["set-ota-block", "on"], "已暂缓系统升级"),
        ("ota_guard", false) => (&["set-ota-block", "off"], "已恢复接收系统升级"),
        ("prevent_service_persist", true) => (&["set-persist-modes", "off"], "重启后不会再回到工程模式"),
        ("prevent_service_persist", false) => (&["set-persist-modes", "on"], "已恢复原厂设置"),
        ("clean_ota_cache", _) => (&["clean-ota"], "已清理没有安装的升级包"),
        _ => return (false, "没有这个选项".into()),
    };
    if !has_toolbox(system) {
        return (false, "这台车没有需要的工具".into());
    }
    match Command::new("bash").arg(system.join(TOOLBOX)).args(args).output() {
        Ok(o) if o.status.success() => (true, done.into()),
        Ok(o) => (false, format!("车机没有执行：{}", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => (false, format!("无法运行车机工具：{e}")),
    }
}
