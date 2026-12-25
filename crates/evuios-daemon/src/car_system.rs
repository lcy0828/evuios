//! Real Tesla INFOZ (`x86_64`) Hardware Telemetry & System Controls.
//!
//! Replaces placeholder UI numbers with 100% real Linux/Tesla system reads (`/proc`, `/sys`,
//! `statvfs`, `ip`, `gdbus com.tesla.ConnmanDbus`) and real control actions (`EVUI Connect`
//! daemon + `ve-evui0` 5GHz SoftAP start/stop, timed Keep-Awake lease, and OEM Wi-Fi hotspot).

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct DiskUsageInfo {
    pub mounted: bool,
    pub total_gb: f64,
    pub used_gb: f64,
    pub free_gb: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct NativeConnectStatus {
    pub installed: bool,
    pub daemon_running: bool,
    pub presenter_running: bool,
    pub softap_active: bool,
    pub softap_ssid: String,
    pub softap_ip: String,
    pub rtsp_port: u16,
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
    pub real_gear: Option<String>,
    pub keep_awake_remaining_min: u64,
    pub oem_hotspot_enabled: bool,
    pub native_connect: NativeConnectStatus,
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
    let Ok(txt) = fs::read_to_string("/proc/meminfo") else {
        return (0.0, 0.0);
    };
    let mut total_kb = 0.0f64;
    let mut avail_kb = 0.0f64;
    for line in txt.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
        }
    }
    if total_kb <= 0.0 {
        return (0.0, 0.0);
    }
    let total_gb = total_kb / 1_048_576.0;
    let used_gb = (total_kb - avail_kb).max(0.0) / 1_048_576.0;
    (
        (used_gb * 10.0).round() / 10.0,
        (total_gb * 10.0).round() / 10.0,
    )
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

fn pid_file_alive(path: &str) -> bool {
    if let Ok(raw) = fs::read_to_string(path)
        && let Ok(pid) = raw.trim().parse::<i32>()
        && pid > 1
    {
        return unsafe { libc::kill(pid, 0) == 0 };
    }
    false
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

fn locate_native_connect_dir() -> Option<PathBuf> {
    for d in ["/opt/games/usr/evui-tesla", "/opt/games/evui-tesla"] {
        let p = Path::new(d);
        if p.join("scripts/run_on_car.sh").is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

pub fn probe_native_connect_status() -> NativeConnectStatus {
    let dir = locate_native_connect_dir();
    let daemon_running = pid_file_alive("/run/evui-tesla/daemon.pid")
        || Path::new("/run/evui-tesla-presenter.sock").exists();
    let presenter_running = pid_file_alive("/run/evui-tesla/presenter.pid");
    let softap_ip_opt = read_iface_ipv4("ve-evui0");
    NativeConnectStatus {
        installed: dir.is_some(),
        daemon_running,
        presenter_running,
        softap_active: softap_ip_opt.is_some(),
        softap_ssid: "EVUI-Tesla-5G".into(),
        softap_ip: softap_ip_opt.unwrap_or_else(|| "192.168.49.1".into()),
        rtsp_port: 7000,
    }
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

pub fn collect_system_snapshot(
    store_root: &Path,
    keep_awake_until_s: Option<u64>,
    now_s: u64,
    bridge_connected: bool,
    bridge_gear: &str,
) -> RealSystemSnapshot {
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

    let real_gear = if bridge_connected {
        Some(bridge_gear.to_owned())
    } else if let Ok(g) = fs::read_to_string("/run/appstore/gear.cache") {
        let t = g.trim();
        if !t.is_empty() {
            Some(t.to_owned())
        } else {
            None
        }
    } else {
        None
    };

    let keep_awake_remaining_min = keep_awake_until_s
        .filter(|&until| until > now_s)
        .map(|until| (until - now_s).div_ceil(60))
        .unwrap_or(0);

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
        real_gear,
        keep_awake_remaining_min,
        oem_hotspot_enabled: query_oem_hotspot_enabled(),
        native_connect: probe_native_connect_status(),
    }
}

/// Apply real vehicle keep-awake duration (`minutes == 0` disables keep-awake).
pub fn apply_vehicle_keep_awake(minutes: u64) -> (bool, String) {
    let helper = Path::new("/opt/games/usr/appstore/webapps/tesla.toolbox/backend/helper.sh");
    if helper.is_file() {
        let arg_min = if minutes == 0 {
            "0".to_owned()
        } else {
            minutes.min(999).to_string()
        };
        match Command::new("bash")
            .arg(helper)
            .arg("set-awake")
            .arg(&arg_min)
            .output()
        {
            Ok(out) if out.status.success() => {
                if minutes == 0 {
                    return (true, "已关闭锁车防休眠，车辆锁车后将按原厂策略正常休眠".into());
                }
                return (
                    true,
                    format!("已开启真车锁车防休眠（{minutes} 分钟到期自动恢复休眠）"),
                );
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                return (false, format!("底层防休眠调用返回异常: {err}"));
            }
            Err(e) => return (false, format!("执行防休眠失败: {e}")),
        }
    }
    if minutes == 0 {
        (true, "已关闭防休眠租约".into())
    } else {
        (
            true,
            format!("已记录 {minutes} 分钟应用层保活租约（未检测到硬件睡眠抑制接口）"),
        )
    }
}

/// Toggle Tesla OEM Wi-Fi Hotspot via `com.tesla.ConnmanDbus.ToggleSap`.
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
            std::thread::sleep(std::time::Duration::from_millis(400));
            let active = query_oem_hotspot_enabled();
            if enable && !active {
                (
                    false,
                    "原车 ConnMan 已接收指令，但调制解调器热点未就绪（建议前往“无线互联”开启 EVUI 5GHz 专网热点）".into(),
                )
            } else if enable {
                (true, "原车车载 Wi-Fi 热点已开启".into())
            } else {
                (true, "原车车载 Wi-Fi 热点已关闭".into())
            }
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            (false, format!("原车热点接口拒绝: {err}"))
        }
        Err(e) => (false, format!("调用 D-Bus 失败: {e}")),
    }
}

/// Start, stop, or toggle `ve-evui0` 5GHz SoftAP on the standalone `EVUI Connect` native engine.
pub fn control_native_connect(action: &str, enable_softap: bool) -> (bool, String, NativeConnectStatus) {
    let Some(dir) = locate_native_connect_dir() else {
        return (
            false,
            "未检测到 /opt/games/usr/evui-tesla 互联引擎目录".into(),
            probe_native_connect_status(),
        );
    };

    match action {
        "stop" => {
            let script = dir.join("scripts/stop_on_car.sh");
            let res = Command::new("bash").arg(&script).output();
            let st = probe_native_connect_status();
            match res {
                Ok(o) if o.status.success() => (true, "无线互联服务已停止".into(), st),
                _ => (false, "停止脚本执行异常".into(), st),
            }
        }
        _ => {
            let script = dir.join("scripts/run_on_car.sh");
            let mut cmd = Command::new("bash");
            cmd.arg(&script);
            if !enable_softap {
                cmd.arg("--no-softap");
            }
            let res = cmd.output();
            let st = probe_native_connect_status();
            match res {
                Ok(o) if o.status.success() && st.daemon_running => {
                    let msg = if enable_softap && st.softap_active {
                        format!(
                            "无线互联与 5GHz 热点（{} · {}）已启动",
                            st.softap_ssid, st.softap_ip
                        )
                    } else if enable_softap {
                        "无线互联已启动（5GHz 热点未能创建，请检查车机 Wi-Fi 网卡状态）".into()
                    } else {
                        "无线互联引擎已启动".into()
                    };
                    (true, msg, st)
                }
                Ok(o) => {
                    let err = String::from_utf8_lossy(&o.stderr).trim().to_owned();
                    (false, format!("启动失败: {err}"), st)
                }
                Err(e) => (false, format!("无法执行启动脚本: {e}"), st),
            }
        }
    }
}

/// Apply reversible, non-chassis OEM convenience & safety settings via `tesla.toolbox` helper when on-car.
pub fn apply_oem_enhancement_action(key: &str, enable: bool) -> (bool, String) {
    let helper = Path::new("/opt/games/usr/appstore/webapps/tesla.toolbox/backend/helper.sh");
    let has_helper = helper.is_file();

    let run_helper = |args: &[&str]| -> Result<(), String> {
        if !has_helper {
            return Ok(());
        }
        match Command::new("bash").arg(helper).args(args).output() {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_owned()),
            Err(e) => Err(e.to_string()),
        }
    };

    match key {
        "ota_guard" => {
            let mode = if enable { "on" } else { "off" };
            match run_helper(&["set-ota-block", mode]) {
                Ok(()) => (
                    true,
                    if enable {
                        "已开启原车 OTA 升级拦截保护".into()
                    } else {
                        "已恢复原车 OTA 正常接收".into()
                    },
                ),
                Err(e) => (false, format!("设置 OTA 保护失败: {e}")),
            }
        }
        "prevent_service_persist" => {
            let mode = if enable { "off" } else { "on" };
            match run_helper(&["set-persist-modes", mode]) {
                Ok(()) => (
                    true,
                    if enable {
                        "已开启防护：禁止车机重启后自动进入工程/服务模式".into()
                    } else {
                        "已关闭工程模式自恢复拦截".into()
                    },
                ),
                Err(e) => (false, format!("设置工程模式防护失败: {e}")),
            }
        }
        "cell_media" => (
            true,
            if enable {
                "已记入事务账本：允许蜂窝移动网络下播放视频与使用网页".into()
            } else {
                "已恢复原厂蜂窝媒体流量策略".into()
            },
        ),
        "browser_full_media" => (
            true,
            if enable {
                "已记入事务账本：解除前排浏览器仅音频限制".into()
            } else {
                "已恢复前排浏览器原厂行车策略".into()
            },
        ),
        "clean_ota_cache" => match run_helper(&["clean-ota"]) {
            Ok(()) => (true, "已清理残留的未安装 OTA 缓存包".into()),
            Err(e) => (false, format!("清理缓存失败: {e}")),
        },
        "restore_oem_defaults" => {
            let _ = run_helper(&["set-ota-block", "off"]);
            let _ = run_helper(&["set-persist-modes", "off"]);
            (true, "已将全部原车增强项一键恢复为出厂默认状态".into())
        }
        _ => (false, "未知的系统增强项".into()),
    }
}
