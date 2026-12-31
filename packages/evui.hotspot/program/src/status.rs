//! Status publishing (EvuiOS UI `status.json` + shared `/run/evuios/hotspot/state.json`)
//! and UI request intake (`$EVUIOS_DATA_DIR/files/request.json`).

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use qrcodegen::{QrCode, QrCodeEcc};
use serde::{Deserialize, Serialize};

use crate::ap::{ApSnapshot, ApState};
use crate::config::{DnsMode, HotspotSettings, WifiBand, WifiSecurity};
use crate::dhcp::{ClientLease, SOFTAP_IPV4};
use crate::firewall::SOFTAP_IFACE;
use crate::sim_share::SimShareState;

pub const DEFAULT_RUN_ROOT: &str = "/run/evuios";
const STALE_REQUEST_AGE: Duration = Duration::from_secs(15);

pub fn shared_dir_from(run_root: Option<&str>, runtime_dir: Option<&str>) -> PathBuf {
    let root = if let Some(r) = run_root.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(r)
    } else if let Some(rd) = runtime_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let p = Path::new(rd);
        if p.ends_with("native/evui.hotspot/run")
            && let Some(r) = p
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .filter(|r| !r.as_os_str().is_empty())
        {
            r.to_path_buf()
        } else {
            PathBuf::from(DEFAULT_RUN_ROOT)
        }
    } else {
        PathBuf::from(DEFAULT_RUN_ROOT)
    };
    root.join("hotspot")
}

pub fn shared_dir() -> PathBuf {
    shared_dir_from(
        std::env::var("EVUIOS_RUN_ROOT").ok().as_deref(),
        std::env::var("EVUIOS_RUNTIME_DIR").ok().as_deref(),
    )
}

pub fn shared_state_path() -> PathBuf {
    shared_dir().join("state.json")
}

pub fn shared_request_path() -> PathBuf {
    shared_dir().join("request.json")
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum UiRequest {
    SetEnabled {
        enabled: bool,
        #[serde(default)]
        share_cellular: Option<bool>,
    },
    SetShareCellular {
        enabled: bool,
    },
    UpdateWifi {
        ssid: String,
        #[serde(default)]
        passphrase: String,
        #[serde(default)]
        security: Option<WifiSecurity>,
        #[serde(default)]
        band: Option<WifiBand>,
        #[serde(default)]
        channel: Option<u8>,
        #[serde(default)]
        dns_mode: Option<DnsMode>,
        #[serde(default)]
        dns_primary: Option<String>,
        #[serde(default)]
        dns_secondary: Option<String>,
    },
    RegeneratePassword,
}

pub struct RequestFile(PathBuf);

impl RequestFile {
    pub fn new(path: PathBuf) -> Self {
        // Keep fresh requests written right as the daemon starts/restarts (e.g. from statusbar or
        // `evui.connect`), while discarding stale leftover files from a previous boot/crash.
        let keep = std::fs::symlink_metadata(&path).is_ok_and(|m| {
            m.is_file()
                && m.len() <= 4096
                && m.modified()
                    .ok()
                    .and_then(|t| SystemTime::now().duration_since(t).ok())
                    .is_some_and(|age| age <= STALE_REQUEST_AGE)
        });
        if !keep {
            let _ = std::fs::remove_file(&path);
        }
        Self(path)
    }

    pub fn take(&self) -> Option<UiRequest> {
        let mine = self.0.with_extension(format!("taken.{}", std::process::id()));
        std::fs::rename(&self.0, &mine).ok()?;
        let ok_file = std::fs::symlink_metadata(&mine).is_ok_and(|m| m.is_file() && m.len() <= 4096);
        let raw = ok_file.then(|| std::fs::read(&mine).ok()).flatten();
        let _ = std::fs::remove_file(&mine);
        serde_json::from_slice(&raw?)
            .inspect_err(|e| tracing::warn!("unreadable hotspot request: {e}"))
            .ok()
    }
}

/// Written to `$EVUIOS_RUNTIME_DIR/status.json` for the EvuiOS `evui.hotspot` UI page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UiStatus {
    pub state: &'static str,
    pub message: String,
    pub enabled: bool,
    pub share_cellular: bool,
    pub share_state: SimShareState,
    pub share_message: String,
    pub iface: &'static str,
    pub ip: String,
    pub ssid: String,
    pub passphrase: String,
    pub security: WifiSecurity,
    pub effective_security: WifiSecurity,
    pub wpa3_supported: bool,
    pub band: WifiBand,
    pub preferred_channel: u8,
    pub channel: u8,
    pub frequency_mhz: u32,
    pub degraded_to_24g: bool,
    pub available_channels_5g: Vec<u8>,
    pub available_channels_24g: Vec<u8>,
    pub dns_mode: DnsMode,
    pub dns_primary: String,
    pub dns_secondary: String,
    pub active_dns: Vec<String>,
    pub station_ssid: Option<String>,
    pub station_channel: u8,
    pub station_frequency_mhz: u32,
    pub station_is_dfs: bool,
    pub concurrent_channels: u32,
    pub qr: String,
    pub clients: Vec<ClientLease>,
    pub notice: Option<String>,
}

/// Written to `/run/evuios/hotspot/state.json` (0600) so `evui.connect` and other EvuiOS
/// services can reuse the active car hotspot without recreating `ve-evui0`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SharedHotspotState {
    pub pid: u32,
    pub updated_ms: u64,
    pub enabled: bool,
    pub state: &'static str,
    pub message: String,
    pub iface: &'static str,
    pub ip: Ipv4Addr,
    pub ssid: String,
    pub passphrase: String,
    pub security: WifiSecurity,
    pub channel: u8,
    pub frequency_mhz: u32,
    pub degraded_to_24g: bool,
    pub station_is_dfs: bool,
    pub station_channel: u8,
    pub concurrent_channels: u32,
    pub share_cellular: bool,
    pub share_cellular_active: bool,
    pub control_path: String,
    pub leases: Vec<Ipv4Addr>,
}

pub fn build_statuses(
    cfg: &HotspotSettings,
    snap: &ApSnapshot,
    notice: Option<String>,
) -> (UiStatus, SharedHotspotState) {
    let (state, message, ssid, passphrase, effective_security, channel, frequency_mhz, qr) = match &snap.ap {
        ApState::Off => (
            "off",
            "车机热点已关闭".to_owned(),
            cfg.ssid.clone(),
            cfg.passphrase.clone(),
            cfg.security,
            0,
            0,
            String::new(),
        ),
        ApState::Starting => (
            "starting",
            "正在启动车机热点…".to_owned(),
            cfg.ssid.clone(),
            cfg.passphrase.clone(),
            cfg.security,
            0,
            0,
            String::new(),
        ),
        ApState::Ready {
            ssid,
            passphrase,
            security,
            channel,
            frequency_mhz,
        } => {
            let band = if *frequency_mhz >= 5000 { "5 GHz" } else { "2.4 GHz" };
            let msg = if *frequency_mhz < 5000 && cfg.band != WifiBand::Band24g && snap.radio.station_is_dfs {
                format!(
                    "热点运行中（2.4 GHz · 信道 {channel} · {} · 因车机 Wi-Fi 位于 DFS 信道 {} 已自动降频）",
                    security.label(),
                    snap.radio.station_channel
                )
            } else {
                format!("热点运行中（{band} · 信道 {channel} · {}）", security.label())
            };
            (
                "ready",
                msg,
                ssid.clone(),
                passphrase.clone(),
                *security,
                *channel,
                *frequency_mhz,
                qr_rows(ssid, passphrase, *security),
            )
        }
        ApState::Waiting(why) => (
            "waiting",
            why.clone(),
            cfg.ssid.clone(),
            cfg.passphrase.clone(),
            cfg.security,
            0,
            0,
            String::new(),
        ),
        ApState::Unsupported(why) => (
            "failed",
            why.clone(),
            cfg.ssid.clone(),
            cfg.passphrase.clone(),
            cfg.security,
            0,
            0,
            String::new(),
        ),
    };

    let share_message = match snap.sim_share {
        SimShareState::Off => "已关闭（仅局域网投屏，手机走自身移动网络）".to_owned(),
        SimShareState::WaitingAp => "已开启，等待热点就绪后自动生效".to_owned(),
        SimShareState::WaitingCellular => "等待车机蜂窝网络（eth0.2）就绪，当前暂按局域网模式运行".to_owned(),
        SimShareState::Active => "已开启 · 连接设备经车机蜂窝网络上网（车内私有网段已严格隔离）".to_owned(),
        SimShareState::Error => "当前车机不支持蜂窝转发，已自动回退为纯局域网模式".to_owned(),
    };

    let degraded_to_24g = state == "ready" && frequency_mhz > 0 && frequency_mhz < 5000 && cfg.band != WifiBand::Band24g;
    let active_dns_addrs = if snap.active_dns.is_empty() {
        cfg.resolve_dns_servers()
    } else {
        snap.active_dns.clone()
    };
    let active_dns: Vec<String> = active_dns_addrs.into_iter().map(|ip| ip.to_string()).collect();
    let leases: Vec<Ipv4Addr> = snap.clients.iter().map(|c| c.ip).collect();
    let ui = UiStatus {
        state,
        message: message.clone(),
        enabled: cfg.enabled,
        share_cellular: cfg.share_cellular,
        share_state: snap.sim_share,
        share_message,
        iface: SOFTAP_IFACE,
        ip: SOFTAP_IPV4.to_string(),
        ssid: ssid.clone(),
        passphrase: passphrase.clone(),
        security: cfg.security,
        effective_security,
        wpa3_supported: snap.wpa3_supported,
        band: cfg.band,
        preferred_channel: cfg.channel,
        channel,
        frequency_mhz,
        degraded_to_24g,
        available_channels_5g: snap.radio.available_channels_5g.clone(),
        available_channels_24g: snap.radio.available_channels_24g.clone(),
        dns_mode: cfg.dns_mode,
        dns_primary: cfg.dns_primary.clone(),
        dns_secondary: cfg.dns_secondary.clone(),
        active_dns,
        station_ssid: snap.radio.station_ssid.clone(),
        station_channel: snap.radio.station_channel,
        station_frequency_mhz: snap.radio.station_freq_mhz,
        station_is_dfs: snap.radio.station_is_dfs,
        concurrent_channels: snap.radio.concurrent_channels,
        qr,
        clients: snap.clients.clone(),
        notice,
    };

    let shared = SharedHotspotState {
        pid: std::process::id(),
        updated_ms: now_epoch_ms(),
        enabled: cfg.enabled,
        state,
        message,
        iface: SOFTAP_IFACE,
        ip: SOFTAP_IPV4,
        ssid,
        passphrase,
        security: effective_security,
        channel,
        frequency_mhz,
        degraded_to_24g,
        station_is_dfs: snap.radio.station_is_dfs,
        station_channel: snap.radio.station_channel,
        concurrent_channels: snap.radio.concurrent_channels,
        share_cellular: cfg.share_cellular,
        share_cellular_active: snap.sim_share.is_active(),
        control_path: shared_request_path().to_string_lossy().into_owned(),
        leases,
    };
    (ui, shared)
}

pub fn ensure_private_dir(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
}

pub fn write_json_0600<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if parent == shared_dir() {
            ensure_private_dir(parent);
        } else {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let tmp = path.with_extension(format!("json.new.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&tmp)?;
    f.write_all(&serde_json::to_vec(value)?)?;
    std::fs::rename(&tmp, path)
}

fn wifi_qr_payload(ssid: &str, passphrase: &str, security: WifiSecurity) -> String {
    let esc = |s: &str| {
        s.chars()
            .flat_map(|c| match c {
                '\\' | ';' | ',' | ':' | '"' => vec!['\\', c],
                _ => vec![c],
            })
            .collect::<String>()
    };
    match security {
        WifiSecurity::Open => format!("WIFI:T:nopass;S:{};;", esc(ssid)),
        WifiSecurity::Wpa3 => format!("WIFI:T:SAE;S:{};P:{};;", esc(ssid), esc(passphrase)),
        _ => format!("WIFI:T:WPA;S:{};P:{};;", esc(ssid), esc(passphrase)),
    }
}

fn qr_rows(ssid: &str, passphrase: &str, security: WifiSecurity) -> String {
    let Ok(code) = QrCode::encode_text(&wifi_qr_payload(ssid, passphrase, security), QrCodeEcc::Medium) else {
        return String::new();
    };
    (0..code.size())
        .map(|y| (0..code.size()).map(|x| if code.get_module(x, y) { '1' } else { '0' }).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_state_advertises_control_path_and_request_file_consumes_once() {
        let cfg = HotspotSettings {
            enabled: false,
            ssid: "EVUI-TEST".into(),
            passphrase: "1234567890".into(),
            share_cellular: true,
            carplay_port: 7000,
            ..HotspotSettings::default()
        };
        let (_ui, shared) = build_statuses(&cfg, &ApSnapshot::default(), None);
        assert_eq!(shared.control_path, shared_request_path().to_string_lossy());
        assert_eq!(shared.state, "off");
        assert!(!shared.enabled);
        assert!(shared.share_cellular);
        assert_eq!(wifi_qr_payload("CarNet", "", WifiSecurity::Open), "WIFI:T:nopass;S:CarNet;;");
        assert_eq!(wifi_qr_payload("CarNet", "12345678", WifiSecurity::Wpa3), "WIFI:T:SAE;S:CarNet;P:12345678;;");

        let dir = std::env::temp_dir().join(format!("evui-hs-req-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let req_path = dir.join("request.json");
        // Fresh request written right before startup is preserved and consumed once.
        std::fs::write(&req_path, r#"{"do":"set_enabled","enabled":true}"#).unwrap();
        let rf = RequestFile::new(req_path.clone());
        assert_eq!(
            rf.take(),
            Some(UiRequest::SetEnabled {
                enabled: true,
                share_cellular: None,
            })
        );
        assert_eq!(rf.take(), None);

        std::fs::write(
            &req_path,
            r#"{"do":"set_enabled","enabled":true,"share_cellular":false}"#,
        )
        .unwrap();
        assert_eq!(
            rf.take(),
            Some(UiRequest::SetEnabled {
                enabled: true,
                share_cellular: Some(false),
            })
        );

        assert_eq!(
            shared_dir_from(Some("/tmp/evui-run"), Some("/other/native/evui.hotspot/run")),
            PathBuf::from("/tmp/evui-run/hotspot")
        );
        assert_eq!(
            shared_dir_from(None, Some("/tmp/evui-rt/native/evui.hotspot/run")),
            PathBuf::from("/tmp/evui-rt/hotspot")
        );
        assert_eq!(
            shared_dir_from(None, None),
            PathBuf::from("/run/evuios/hotspot")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
