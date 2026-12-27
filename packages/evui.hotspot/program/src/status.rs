//! Status publishing (EvuiOS UI `status.json` + shared `/run/evuios/hotspot/state.json`)
//! and UI request intake (`$EVUIOS_DATA_DIR/files/request.json`).

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use qrcodegen::{QrCode, QrCodeEcc};
use serde::{Deserialize, Serialize};

use crate::ap::{ApSnapshot, ApState};
use crate::config::HotspotSettings;
use crate::dhcp::{ClientLease, SOFTAP_IPV4};
use crate::firewall::SOFTAP_IFACE;
use crate::sim_share::SimShareState;

pub const SHARED_STATE_PATH: &str = "/run/evuios/hotspot/state.json";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum UiRequest {
    SetEnabled { enabled: bool },
    SetShareCellular { enabled: bool },
    UpdateWifi { ssid: String, passphrase: String },
    RegeneratePassword,
}

pub struct RequestFile(PathBuf);

impl RequestFile {
    pub fn new(path: PathBuf) -> Self {
        let _ = std::fs::remove_file(&path);
        Self(path)
    }

    pub fn take(&self) -> Option<UiRequest> {
        let mine = self.0.with_extension("taken");
        std::fs::rename(&self.0, &mine).ok()?;
        let small = std::fs::metadata(&mine).is_ok_and(|m| m.len() <= 4096);
        let raw = small.then(|| std::fs::read(&mine).ok()).flatten();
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
    pub channel: u8,
    pub frequency_mhz: u32,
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
    pub state: &'static str,
    pub message: String,
    pub iface: &'static str,
    pub ip: Ipv4Addr,
    pub ssid: String,
    pub passphrase: String,
    pub channel: u8,
    pub frequency_mhz: u32,
    pub share_cellular_active: bool,
    pub leases: Vec<Ipv4Addr>,
}

pub fn build_statuses(
    cfg: &HotspotSettings,
    snap: &ApSnapshot,
    notice: Option<String>,
) -> (UiStatus, SharedHotspotState) {
    let (state, message, ssid, passphrase, channel, frequency_mhz, qr) = match &snap.ap {
        ApState::Off => (
            "off",
            "车机热点已关闭".to_owned(),
            cfg.ssid.clone(),
            cfg.passphrase.clone(),
            0,
            0,
            String::new(),
        ),
        ApState::Starting => (
            "starting",
            "正在启动 5 GHz 车机热点…".to_owned(),
            cfg.ssid.clone(),
            cfg.passphrase.clone(),
            0,
            0,
            String::new(),
        ),
        ApState::Ready {
            ssid,
            passphrase,
            channel,
            frequency_mhz,
        } => {
            let band = if *frequency_mhz >= 5000 { "5 GHz" } else { "2.4 GHz" };
            (
                "ready",
                format!("热点运行中（{band} · 信道 {channel}）"),
                ssid.clone(),
                passphrase.clone(),
                *channel,
                *frequency_mhz,
                qr_rows(ssid, passphrase),
            )
        }
        ApState::Waiting(why) => (
            "waiting",
            why.clone(),
            cfg.ssid.clone(),
            cfg.passphrase.clone(),
            0,
            0,
            String::new(),
        ),
        ApState::Unsupported(why) => (
            "failed",
            why.clone(),
            cfg.ssid.clone(),
            cfg.passphrase.clone(),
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
        channel,
        frequency_mhz,
        qr,
        clients: snap.clients.clone(),
        notice,
    };

    let shared = SharedHotspotState {
        pid: std::process::id(),
        updated_ms: now_epoch_ms(),
        state,
        message,
        iface: SOFTAP_IFACE,
        ip: SOFTAP_IPV4,
        ssid,
        passphrase,
        channel,
        frequency_mhz,
        share_cellular_active: snap.sim_share.is_active(),
        leases,
    };
    (ui, shared)
}

pub fn write_json_0600<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.new");
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&tmp)?;
    f.write_all(&serde_json::to_vec(value)?)?;
    std::fs::rename(&tmp, path)
}

fn wifi_qr_payload(ssid: &str, passphrase: &str) -> String {
    let esc = |s: &str| {
        s.chars()
            .flat_map(|c| match c {
                '\\' | ';' | ',' | ':' | '"' => vec!['\\', c],
                _ => vec![c],
            })
            .collect::<String>()
    };
    format!("WIFI:T:WPA;S:{};P:{};;", esc(ssid), esc(passphrase))
}

fn qr_rows(ssid: &str, passphrase: &str) -> String {
    let Ok(code) = QrCode::encode_text(&wifi_qr_payload(ssid, passphrase), QrCodeEcc::Medium) else {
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
