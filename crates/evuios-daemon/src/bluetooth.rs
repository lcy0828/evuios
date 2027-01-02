//! Tesla native OEM Bluetooth proxy (`QtCarBluetooth` HTTP RPC + `BLUETOOTH_*` DataValues +
//! `com.tesla.BluetoothStack` D-Bus) with standalone BlueZ fallback for non-Tesla Linux.
//!
//! Architecture (方案 B — 100% OEM-consistent Bluetooth management):
//! 1. On Tesla cars running `QtCarBluetooth` (`127.0.0.1:4094`) and/or `com.tesla.BluetoothStack`
//!    (`btd`), EvuiOS proxies all control & state through Tesla's native Bluetooth stack — works
//!    identically on BOTH stock `qca`/`qca-tcu` AND RAM-switched `bluez-qca`/`bluez-bcm`:
//!    - Control RPC (`ServiceProtocolHTTP` on `127.0.0.1:4094`): `turnOnBluetooth`,
//!      `turnOffBluetooth`, `startInquiryScan`, `stopInquiryScan`, `abortPairDevice`,
//!      `connectDevice(pId)`, `connectByAddr(id)`, `disconnect`, `disconnectByAddr(id)`,
//!      `forgetDeviceByAddr(id)`, `forgetDevice(pId)`, `getPairedDeviceInfo`.
//!    - Live state: Tesla `BLUETOOTH_*` DataValues + read-only `com.tesla.BluetoothStack` D-Bus
//!      properties/device metadata (+ strictly read-only `org.bluez` enrichment for Wireless
//!      CarPlay UUID / battery / RSSI when `bluez-*` is active). Never mutates `org.bluez` while
//!      `QtCarBluetooth`/`btd` owns the radio, eliminating dual state-machine conflicts!
//! 2. On non-Tesla Linux systems without `QtCarBluetooth`/`btd`, retains a persistent `zbus`
//!    BlueZ session + `DisplayYesNo` `org.bluez.Agent1`.
//! 3. Retains reversible RAM-only `qca` ↔ `bluez-qca` stack switching (for Wireless CarPlay iAP2
//!    RFCOMM) and safe hardware reset recovery (`recover_wedged_bluez_controller`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

use crate::sys_resources::{
    self, BluetoothDevice, BluetoothPairingPrompt, BluetoothStatus, device_mac_tail,
    is_nameless_address_alias, sort_bluetooth_devices,
};

#[cfg(target_os = "linux")]
use crate::sys_resources::{
    is_carplay_uuid, is_phone_device, list_hci_adapters, read_bt_type, valid_bluez_device_path,
};

/// Tesla `QtCarBluetooth` `[Bluetooth]` ServiceMgr HTTP port (from `/usr/tesla/UI/bin/services.cfg`).
pub const QTCAR_BT_PORT: u16 = 4094;

/// Timeout for localhost `QtCarBluetooth` HTTP RPC calls.
const QTCAR_RPC_TIMEOUT: Duration = Duration::from_secs(6);

/// All Tesla `BLUETOOTH_*` DataValue keys batched in a single `com.tesla.Debug.get_data_value` read.
pub const OEM_BLUETOOTH_DV_KEYS: &[&str] = &[
    "BLUETOOTH_enabled",
    "BLUETOOTH_managerState",
    "BLUETOOTH_serviceState",
    "BLUETOOTH_serviceMode",
    "BLUETOOTH_address",
    "BLUETOOTH_pairedDeviceInfoString",
    "BLUETOOTH_pairedHidDeviceInfoString",
    "BLUETOOTH_connectedDeviceAddr",
    "BLUETOOTH_connectedDeviceId",
    "BLUETOOTH_connectingDeviceAddr",
    "BLUETOOTH_connectedHidDevices",
    "BLUETOOTH_priorityDeviceAddress",
    "BLUETOOTH_priorityDeviceId",
    "BLUETOOTH_inquiryEnded",
    "BLUETOOTH_pairingPin",
    "BLUETOOTH_pairingResults",
    "BLUETOOTH_A2DPState",
    "BLUETOOTH_A2DPSourceName",
    "BLUETOOTH_HFPState",
    "BLUETOOTH_RSSI",
];

/// Snapshot of Tesla's native `BLUETOOTH_*` DataValues.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OemBluetoothDvs {
    pub enabled: Option<bool>,
    pub manager_state: Option<String>,
    pub service_state: Option<String>,
    pub service_mode: Option<String>,
    pub address: Option<String>,
    pub paired_device_info_string: Option<String>,
    pub paired_hid_device_info_string: Option<String>,
    pub connected_device_addr: Option<String>,
    pub connected_device_id: Option<i32>,
    pub connecting_device_addr: Option<String>,
    pub connected_hid_devices: Option<String>,
    pub priority_device_addr: Option<String>,
    pub priority_device_id: Option<i32>,
    pub inquiry_ended: Option<bool>,
    pub pairing_pin: Option<String>,
    pub pairing_results: Option<String>,
    pub a2dp_state: Option<String>,
    pub a2dp_device: Option<String>,
    pub hfp_state: Option<String>,
    pub rssi: Option<i32>,
}

impl OemBluetoothDvs {
    pub fn from_map(map: &BTreeMap<String, String>) -> Self {
        let get_str = |k: &str| {
            map.get(k)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && *s != "<invalid>")
                .map(str::to_owned)
        };
        let get_bool = |k: &str| {
            get_str(k).and_then(|s| match s.to_ascii_lowercase().as_str() {
                "true" | "1" | "on" | "yes" => Some(true),
                "false" | "0" | "off" | "no" => Some(false),
                _ => None,
            })
        };
        let get_i32 = |k: &str| get_str(k).and_then(|s| s.parse::<i32>().ok());
        Self {
            enabled: get_bool("BLUETOOTH_enabled"),
            manager_state: get_str("BLUETOOTH_managerState"),
            service_state: get_str("BLUETOOTH_serviceState"),
            service_mode: get_str("BLUETOOTH_serviceMode"),
            address: get_str("BLUETOOTH_address").and_then(|s| normalize_bt_mac(&s)),
            paired_device_info_string: get_str("BLUETOOTH_pairedDeviceInfoString"),
            paired_hid_device_info_string: get_str("BLUETOOTH_pairedHidDeviceInfoString"),
            connected_device_addr: get_str("BLUETOOTH_connectedDeviceAddr").and_then(|s| normalize_bt_mac(&s)),
            connected_device_id: get_i32("BLUETOOTH_connectedDeviceId").filter(|&id| id > 0),
            connecting_device_addr: get_str("BLUETOOTH_connectingDeviceAddr").and_then(|s| normalize_bt_mac(&s)),
            connected_hid_devices: get_str("BLUETOOTH_connectedHidDevices"),
            priority_device_addr: get_str("BLUETOOTH_priorityDeviceAddress").and_then(|s| normalize_bt_mac(&s)),
            priority_device_id: get_i32("BLUETOOTH_priorityDeviceId").filter(|&id| id > 0),
            inquiry_ended: get_bool("BLUETOOTH_inquiryEnded"),
            pairing_pin: get_str("BLUETOOTH_pairingPin").and_then(|s| parse_pairing_pin(&s)),
            pairing_results: get_str("BLUETOOTH_pairingResults"),
            a2dp_state: get_str("BLUETOOTH_A2DPState"),
            a2dp_device: get_str("BLUETOOTH_A2DPSourceName"),
            hfp_state: get_str("BLUETOOTH_HFPState"),
            rssi: get_i32("BLUETOOTH_RSSI"),
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn has_any_signal(&self) -> bool {
        self.enabled.is_some()
            || self.manager_state.is_some()
            || self.service_state.is_some()
            || self.address.is_some()
            || self.paired_device_info_string.is_some()
            || self.a2dp_state.is_some()
    }
}

/// One paired device record decoded from Tesla's `BLUETOOTH_pairedDeviceInfoString`
/// (`PairManager::generateLogString`: `"%1|%2|%3,"` => `<pId>|<MAC>|<Name>,`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OemPairedEntry {
    pub p_id: i32,
    pub address: String,
    pub name: String,
}

/// Normalize `"tesla:AA:BB:CC:DD:EE:FF"`, `"/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"`,
/// `"aa-bb-cc-dd-ee-ff"`, or `"AA:BB:CC:DD:EE:FF"` into uppercase `"AA:BB:CC:DD:EE:FF"`.
pub fn normalize_bt_mac(input: &str) -> Option<String> {
    let raw = input.trim();
    let candidate = if let Some(rest) = raw.strip_prefix("tesla:") {
        rest.trim()
    } else if let Some((_, tail)) = raw.rsplit_once("/dev_") {
        tail
    } else {
        raw
    };
    let hex: String = candidate
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if hex.len() != 12 {
        return None;
    }
    if hex == "000000000000" {
        return None;
    }
    let bytes = hex.as_bytes();
    Some(format!(
        "{}{}:{}{}:{}{}:{}{}:{}{}:{}{}",
        bytes[0] as char,
        bytes[1] as char,
        bytes[2] as char,
        bytes[3] as char,
        bytes[4] as char,
        bytes[5] as char,
        bytes[6] as char,
        bytes[7] as char,
        bytes[8] as char,
        bytes[9] as char,
        bytes[10] as char,
        bytes[11] as char,
    ))
}

fn looks_like_oem_record_start(s: &str) -> bool {
    let Some((id_part, rest)) = s.split_once('|') else {
        return false;
    };
    if id_part.is_empty() || !id_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some((mac_part, _)) = rest.split_once('|') else {
        return false;
    };
    normalize_bt_mac(mac_part).is_some()
}

/// Parses Tesla's `BLUETOOTH_pairedDeviceInfoString` (`"<pId>|<MAC>|<Name>,"` repeated).
/// Safely handles device names that contain commas (e.g. `"John, Jr.'s iPhone"`).
pub fn parse_paired_device_info_string(raw: &str) -> Vec<OemPairedEntry> {
    let trimmed = raw.trim().trim_end_matches(',');
    if trimmed.is_empty() {
        return Vec::new();
    }
    // Find every record boundary: index 0 and every `,` immediately followed by `<digits>|<MAC>|`.
    let bytes = trimmed.as_bytes();
    let mut starts = vec![0usize];
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b',' && idx + 1 < bytes.len() && looks_like_oem_record_start(&trimmed[idx + 1..]) {
            starts.push(idx + 1);
        }
    }

    let mut out = Vec::new();
    let mut seen_macs = HashSet::new();
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map(|&n| n - 1).unwrap_or(trimmed.len());
        let rec = trimmed[start..end].trim();
        let Some((id_s, rest)) = rec.split_once('|') else {
            continue;
        };
        let Some((mac_s, name_s)) = rest.split_once('|') else {
            continue;
        };
        let Ok(p_id) = id_s.trim().parse::<i32>() else {
            continue;
        };
        let Some(address) = normalize_bt_mac(mac_s) else {
            continue;
        };
        if !seen_macs.insert(address.clone()) {
            continue;
        }
        let name_trimmed = name_s.trim();
        let name = if name_trimmed.is_empty() {
            address.clone()
        } else {
            name_trimmed.to_owned()
        };
        out.push(OemPairedEntry { p_id, address, name });
    }
    out
}

/// Extracts all valid MAC addresses from Tesla list DVs such as `BLUETOOTH_connectedHidDevices`.
pub fn parse_mac_list(raw: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for tok in raw.split(|c: char| matches!(c, ',' | ';' | '|' | ' ' | '\t' | '\n' | '[' | ']')) {
        if let Some(mac) = normalize_bt_mac(tok) {
            out.insert(mac);
        }
    }
    out
}

/// Parses Tesla's `BLUETOOTH_pairingPin` into a displayable 4–6 digit PIN if active.
pub fn parse_pairing_pin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "<invalid>" || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 4 && digits.chars().any(|c| c != '0') {
        Some(digits)
    } else {
        None
    }
}

/// Maps Tesla's `BTPairingResultNameMap` values to `(stage, friendly_chinese_message)`.
pub fn friendly_pairing_result(raw: &str) -> Option<(&'static str, &'static str)> {
    match raw.trim() {
        "" | "<invalid>" => None,
        "InProgress" => Some(("pairing", "正在配对…")),
        "Success" => Some(("done", "配对成功")),
        "Timeout" => Some(("error", "配对超时，请保持手机停留在「设置 → 蓝牙」页面后重试")),
        "WrongPasskey" => Some(("error", "配对码校验失败，请核对手机与车机显示的 6 位数字后重试")),
        "Rejected" | "RemoteRejected" => Some(("error", "配对被拒绝，请在手机弹出配对窗口时点击「配对」")),
        "MaxDevices" => Some(("error", "已配对设备数量已达原车上限，请先移除不常用的旧设备")),
        "NotFound" => Some(("error", "未找到目标蓝牙设备，请保持手机屏幕常亮并靠近中控重试")),
        "ConnLost" | "Interrupted" => Some(("error", "蓝牙连接中断或配对被取消，请重试")),
        "SecurityFail" | "NoOOBData" => Some(("error", "蓝牙安全认证失败，请在手机端忽略旧记录后重新配对")),
        "RemoteNotReady" => Some(("error", "手机当前未就绪，请打开手机蓝牙页面后重试")),
        "Failed1" | "Failed2" | "FailedOther" => Some(("error", "蓝牙配对未完成，请重试")),
        _ => None,
    }
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Formats an HTTP/1.1 request matching Tesla `libQtCarServiceMgr` `ServiceProtocolHTTP::encodedUrlRequest()`.
pub(crate) fn build_qtcar_http_request(addr: SocketAddr, method: &str, params: &[(&str, &str)]) -> Vec<u8> {
    if params.is_empty() {
        format!("GET /{method} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").into_bytes()
    } else {
        let body = params
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode_component(k), url_encode_component(v)))
            .collect::<Vec<_>>()
            .join("&");
        format!(
            "POST /{method} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }
}

/// Parses a Tesla `ServiceProtocolHTTP` response (`200 OK` or `555 <code>:<name>:<detail>`).
pub(crate) fn parse_qtcar_http_response(status_line: &str, body: &str) -> Result<String, String> {
    let mut parts = status_line.trim().splitn(3, ' ');
    let _http_ver = parts.next().unwrap_or_default();
    let code: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("无法解析原车蓝牙响应头：{status_line}"))?;
    let reason = parts.next().unwrap_or_default().trim();
    if (200..300).contains(&code) {
        return Ok(body.to_owned());
    }
    if code == 555 {
        let detail = reason.split(':').next_back().unwrap_or(reason).trim();
        let msg = if !detail.is_empty() {
            detail
        } else if !body.trim().is_empty() {
            body.trim()
        } else {
            "原车蓝牙服务拒绝了该请求"
        };
        return Err(format!("原车蓝牙返回错误：{msg}"));
    }
    Err(format!("原车蓝牙服务返回 HTTP {code} {reason}"))
}

/// Sends a localhost `ServiceProtocolHTTP` RPC to Tesla's `QtCarBluetooth` (`127.0.0.1:4094`).
pub(crate) async fn qtcar_bt_rpc_addr(
    addr: SocketAddr,
    method: &str,
    params: &[(&str, &str)],
) -> Result<String, String> {
    let req = build_qtcar_http_request(addr, method, params);
    let fut = async {
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .map_err(|e| format!("无法连接原车蓝牙服务（{addr}）：{e}"))?;
        stream
            .write_all(&req)
            .await
            .map_err(|e| format!("发送原车蓝牙指令 {method} 失败：{e}"))?;
        let _ = stream.flush().await;

        let mut buf = Vec::with_capacity(512);
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if buf.len() >= 64 * 1024 {
                return Err("原车蓝牙响应头过长".into());
            }
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("读取原车蓝牙响应失败：{e}"))?;
            if n == 0 {
                return Err("原车蓝牙服务提前关闭了连接".into());
            }
            buf.extend_from_slice(&tmp[..n]);
        };

        let header_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let status_line = header_text.lines().next().unwrap_or_default().to_owned();
        let content_len = header_text.lines().skip(1).find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        });

        let mut body = buf[header_end..].to_vec();
        const MAX_BODY: usize = 256 * 1024;
        if let Some(expected) = content_len {
            let capped = expected.min(MAX_BODY);
            while body.len() < capped {
                let n = stream
                    .read(&mut tmp)
                    .await
                    .map_err(|e| format!("读取原车蓝牙响应体失败：{e}"))?;
                if n == 0 {
                    break;
                }
                let take = (capped - body.len()).min(n);
                body.extend_from_slice(&tmp[..take]);
            }
        } else {
            // No Content-Length: read until peer closes connection (`Connection: close` was sent).
            while body.len() < MAX_BODY {
                let n = stream
                    .read(&mut tmp)
                    .await
                    .map_err(|e| format!("读取原车蓝牙响应体失败：{e}"))?;
                if n == 0 {
                    break;
                }
                let take = (MAX_BODY - body.len()).min(n);
                body.extend_from_slice(&tmp[..take]);
            }
        }
        let body_str = String::from_utf8_lossy(&body).into_owned();
        parse_qtcar_http_response(&status_line, &body_str)
    };
    tokio::time::timeout(QTCAR_RPC_TIMEOUT, fut)
        .await
        .map_err(|_| format!("调用原车蓝牙指令 {method} 超时"))?
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) async fn qtcar_bt_rpc(method: &str, params: &[(&str, &str)]) -> Result<String, String> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), QTCAR_BT_PORT);
    qtcar_bt_rpc_addr(addr, method, params).await
}

/// Cached Tesla OEM metadata per normalized uppercase MAC address so connect/disconnect/pair/forget
/// always know the exact `pId`, `btd_id`, and `device_type`.
#[derive(Clone, Debug, Default)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct OemDeviceMeta {
    p_id: Option<i32>,
    btd_id: Option<String>,
    device_type: String,
    name: String,
    paired: bool,
    connected: bool,
}

/// Maximum duration of a single Bluetooth discovery scan before auto-stopping.
pub const SCAN_TIMEOUT_SECS: u64 = 90;

/// Cache TTL for Bluetooth stack topology (`/usr/bin/bt-type` & bind-mount probe).
/// Kept at 5 minutes (and invalidated immediately on stack switch) to avoid spamming
/// Tesla's kernel `xpin` execution audit log with frequent `/usr/bin/bt-type` forks.
const TOPOLOGY_CACHE_TTL: Duration = Duration::from_secs(300);

/// Timeout for fast BlueZ / Tesla D-Bus control & query calls (never applied to `Device1.Pair`).
#[cfg(target_os = "linux")]
const FAST_DBUS_TIMEOUT: Duration = Duration::from_secs(8);

/// Timeout waiting for the owner to confirm/reject a 6-digit passkey on screen.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const PASSKEY_TIMEOUT_SECS: u64 = 35;

/// How long a completed (`"done"`) or failed (`"error"`) pairing banner stays visible.
const PAIRING_BANNER_TTL: Duration = Duration::from_secs(8);

#[cfg(target_os = "linux")]
const AGENT_PATH: &str = "/cn/evui/bt_agent";

/// Known phone / CarPlay / car-audio / gamepad Bluetooth service UUIDs allowed during `AuthorizeService`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const ALLOWED_SERVICE_UUIDS: &[&str] = &[
    // Apple iAP2 / Wireless CarPlay
    "00000000-deca-fade-deca-deafdecacaff",
    "00000000-deca-fade-deca-deafdecacafe",
    "2d8d2466-e14d-451c-88bc-7301abea291a",
    // Hands-Free / Headset / A2DP / AVRCP / Phonebook / MAP / PAN
    "00001108-0000-1000-8000-00805f9b34fb",
    "00001112-0000-1000-8000-00805f9b34fb",
    "0000111e-0000-1000-8000-00805f9b34fb",
    "0000111f-0000-1000-8000-00805f9b34fb",
    "0000110a-0000-1000-8000-00805f9b34fb",
    "0000110b-0000-1000-8000-00805f9b34fb",
    "0000110c-0000-1000-8000-00805f9b34fb",
    "0000110d-0000-1000-8000-00805f9b34fb",
    "0000110e-0000-1000-8000-00805f9b34fb",
    "0000110f-0000-1000-8000-00805f9b34fb",
    "0000112f-0000-1000-8000-00805f9b34fb",
    "00001132-0000-1000-8000-00805f9b34fb",
    "00001116-0000-1000-8000-00805f9b34fb",
    // HID / HOGP (wireless gamepads / keyboards paired intentionally by the owner)
    "00001124-0000-1000-8000-00805f9b34fb",
    "00001812-0000-1000-8000-00805f9b34fb",
];

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn is_allowed_service_uuid(uuid: &str) -> bool {
    ALLOWED_SERVICE_UUIDS.iter().any(|u| u.eq_ignore_ascii_case(uuid))
}

pub type NotifyFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum AgentOutcome {
    RejectedByOwner,
    TimedOut,
}

#[derive(Default)]
struct BtState {
    scan_deadline: Option<Instant>,
    scan_started_at: Option<Instant>,
    scan_used_bluez: bool,
    scan_used_oem: bool,
    scan_adapter_path: Option<String>,
    scan_timer: Option<tokio::task::AbortHandle>,
    pairing: Option<BluetoothPairingPrompt>,
    pairing_updated_at: Option<Instant>,
    pending_confirm: Option<oneshot::Sender<bool>>,
    pair_task: Option<tokio::task::AbortHandle>,
    active_pair_path: Option<String>,
    /// Tracks which device currently owns an active BlueZ `Agent1` prompt so a late `Cancel()`
    /// for a previously aborted device cannot overwrite a newly started pairing banner.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    agent_prompt_path: Option<String>,
    /// Tracks terminal owner-reject / passkey-timeout outcomes so the subsequent `Device1.Pair`
    /// error reply from `bluetoothd` does not clobber or resurrect the UI banner.
    agent_outcome: Option<(String, AgentOutcome)>,
    notify: Option<NotifyFn>,
    /// Last known BlueZ devices (`path -> (name, address, paired)`) so Agent1 can format prompts fast.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    device_cache: HashMap<String, (String, String, bool)>,
    /// Last known Tesla OEM devices indexed by uppercase MAC (`"AA:BB:CC:DD:EE:FF"`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    oem_cache: HashMap<String, OemDeviceMeta>,
    /// Latest OEM pairing DV values observed in `bluetooth.status`, used to snapshot pre-pair
    /// baselines so stale `BLUETOOTH_pairingPin` / `BLUETOOTH_pairingResults` from an earlier
    /// session can never hijack or prematurely terminate a newly started pairing.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    last_oem_pin: Option<String>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    last_oem_result: Option<String>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pair_baseline_pin: Option<String>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pair_baseline_result: Option<String>,
    /// The `org.bluez` D-Bus unique name we last registered `/cn/evui/bt_agent` against.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    agent_bluez_owner: Option<String>,
}

impl BtState {
    fn emit_changed(&self) {
        if let Some(f) = &self.notify {
            f();
        }
    }

    fn scan_remaining_s(&mut self) -> u16 {
        let Some(deadline) = self.scan_deadline else {
            return 0;
        };
        let now = Instant::now();
        if now >= deadline {
            self.scan_deadline = None;
            0
        } else {
            deadline.saturating_duration_since(now).as_secs().min(u16::MAX as u64) as u16
        }
    }

    fn current_pairing(&mut self) -> Option<BluetoothPairingPrompt> {
        if let Some(p) = &self.pairing {
            let expired_terminal = matches!(p.stage.as_str(), "done" | "error")
                && self.pairing_updated_at.is_some_and(|t| t.elapsed() >= PAIRING_BANNER_TTL);
            let stuck_trusting = p.stage == "trusting"
                && self.pairing_updated_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(25));
            let stuck_active = matches!(p.stage.as_str(), "pairing" | "confirm_passkey")
                && self.pairing_updated_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(60));
            if expired_terminal || stuck_trusting || stuck_active {
                self.pairing = None;
                self.pairing_updated_at = None;
                if stuck_active {
                    self.active_pair_path = None;
                }
            }
        }
        self.pairing.clone()
    }

    fn set_pairing(&mut self, prompt: Option<BluetoothPairingPrompt>) {
        self.pairing = prompt;
        self.pairing_updated_at = self.pairing.as_ref().map(|_| Instant::now());
    }

    fn resolve_confirm(&mut self, accept: bool) -> Result<String, String> {
        let Some(tx) = self.pending_confirm.take() else {
            return Err("当前没有等待确认的蓝牙配对请求".into());
        };
        self.agent_prompt_path = None;
        let (path, name) = self
            .pairing
            .as_ref()
            .map(|p| (p.path.clone(), p.name.clone()))
            .unwrap_or_else(|| (String::new(), "蓝牙设备".into()));
        let _ = tx.send(accept);
        if accept {
            self.agent_outcome = None;
            if let Some(p) = &mut self.pairing {
                p.stage = "trusting".into();
                p.error = None;
            }
            self.pairing_updated_at = Some(Instant::now());
            self.emit_changed();
            Ok(format!("已确认配对码，正在完成与「{name}」的连接…"))
        } else {
            if !path.is_empty() {
                self.agent_outcome = Some((path, AgentOutcome::RejectedByOwner));
            }
            self.set_pairing(None);
            self.emit_changed();
            Ok(format!("已拒绝与「{name}」的蓝牙配对"))
        }
    }

    /// Reconcile a `Device1.Pair()` error against any explicit owner reject / timeout already recorded.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn handle_pair_error(&mut self, device_path: String, name: String, address: String, friendly_err: String) {
        self.pair_task = None;
        if self.active_pair_path.as_deref() == Some(device_path.as_str()) {
            self.active_pair_path = None;
        }
        if let Some((ref p, outcome)) = self.agent_outcome
            && p == &device_path
        {
            self.agent_outcome = None;
            match outcome {
                AgentOutcome::RejectedByOwner => {
                    // Owner intentionally rejected: keep banner cleared.
                    self.set_pairing(None);
                    self.emit_changed();
                    return;
                }
                AgentOutcome::TimedOut => {
                    // Keep the friendly 35 s timeout banner set by `ask_owner`.
                    self.emit_changed();
                    return;
                }
            }
        }
        self.set_pairing(Some(BluetoothPairingPrompt {
            path: device_path,
            name,
            address,
            passkey: None,
            stage: "error".into(),
            error: Some(friendly_err),
            oem_managed: false,
        }));
        self.emit_changed();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BtTopology {
    pub bt_type: String,
    pub can_switch_bluez: bool,
    pub bt_overridden: bool,
}

pub struct BluetoothManager {
    state: Arc<Mutex<BtState>>,
    topology_cache: Arc<Mutex<Option<(Instant, BtTopology)>>>,
    switch_lock: tokio::sync::Mutex<()>,
    #[cfg(target_os = "linux")]
    conn: tokio::sync::Mutex<Option<zbus::Connection>>,
}

impl Default for BluetoothManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BluetoothManager {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(BtState::default())),
            topology_cache: Arc::new(Mutex::new(None)),
            switch_lock: tokio::sync::Mutex::new(()),
            #[cfg(target_os = "linux")]
            conn: tokio::sync::Mutex::new(None),
        }
    }

    /// Fast non-blocking lookup of cached Bluetooth stack topology (TTL 5 min).
    pub fn cached_topology(&self) -> Option<BtTopology> {
        self.topology_cache
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(at, _)| at.elapsed() < TOPOLOGY_CACHE_TTL)
            .map(|(_, t)| t.clone())
    }

    /// Refreshes Bluetooth stack topology off the async runtime (`spawn_blocking`) and updates the cache.
    pub async fn refresh_topology(&self, system_root: &Path) -> BtTopology {
        let root = system_root.to_path_buf();
        let cache = self.topology_cache.clone();
        tokio::task::spawn_blocking(move || {
            let bt_type = sys_resources::read_bt_type(&root);
            let can_switch_bluez = sys_resources::can_switch_native_bluez(&root, &bt_type);
            let bt_overridden = sys_resources::is_bt_type_bind_mounted(&root);
            let topo = BtTopology {
                bt_type,
                can_switch_bluez,
                bt_overridden,
            };
            *cache.lock().unwrap() = Some((Instant::now(), topo.clone()));
            topo
        })
        .await
        .unwrap_or_default()
    }

    /// Returns cached Bluetooth topology when fresh, otherwise refreshes off the async runtime.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    async fn get_topology(&self, system_root: &Path) -> BtTopology {
        if let Some(t) = self.cached_topology() {
            return t;
        }
        self.refresh_topology(system_root).await
    }

    /// Register the system state-changed broadcast hook so phone-initiated pairing requests
    /// (e.g. after toggling discoverable without scanning) immediately push to open UIs.
    pub fn ensure_notify(&self, notify: NotifyFn) {
        let mut g = self.state.lock().unwrap();
        if g.notify.is_none() {
            g.notify = Some(notify);
        }
    }

    /// Switch between Tesla's stock `qca`/`qca-tcu` Bluetooth stack (`enable == false`) and
    /// Tesla's built-in BlueZ stack (`enable == true`) via reversible RAM-only bind mounts.
    ///
    /// Serialized by `switch_lock` so concurrent Web RPC and `vehicle-feed.sock` requests never race
    /// `mount --bind` or `/usr/bin/bt-power cycle`.
    pub async fn switch_native_bluez(
        &self,
        system_root: &Path,
        run_root: &Path,
        enable: bool,
    ) -> Result<String, String> {
        let _serial = self.switch_lock.lock().await;
        let _ = self.stop_scan_inner(system_root).await;
        let _ = self.cancel_pending_pairing();
        #[cfg(not(target_os = "linux"))]
        let _ = (run_root, enable);
        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
            let run_dir = run_root.to_path_buf();
            let res = tokio::task::spawn_blocking(move || {
                if enable {
                    enable_native_bluez_ram_bind(&run_dir)
                } else {
                    restore_stock_bt_ram_unbind(&run_dir)
                }
            })
            .await
            .map_err(|e| e.to_string())??;
            let _ = self.refresh_topology(system_root).await;
            // Drop cached D-Bus session / agent registration so next query binds fresh `bluetoothd` owner.
            *self.conn.lock().await = None;
            {
                let mut g = self.state.lock().unwrap();
                g.agent_bluez_owner = None;
                g.emit_changed();
            }
            return Ok(res);
        }
        let _ = self.refresh_topology(system_root).await;
        Err("当前环境不支持切换车机底层蓝牙协议栈".into())
    }

    /// Query live Bluetooth adapter, stack topology, paired/nearby devices, and active pairing prompt.
    pub async fn status(
        &self,
        system_root: &Path,
        oem_dvs: OemBluetoothDvs,
        driving_blocked: Option<String>,
    ) -> BluetoothStatus {
        let can_scan = driving_blocked.is_none();
        // Safety guard: if the car shifts out of Park while our managed scan is running, stop it.
        if !can_scan && self.state.lock().unwrap().scan_deadline.is_some() {
            let _ = self.stop_scan_inner(system_root).await;
        }

        #[cfg(target_os = "linux")]
        if system_root == Path::new("/")
            && let Ok(mut st) = self.query_linux_status(system_root, oem_dvs.clone()).await
        {
            let mut g = self.state.lock().unwrap();
            // If Tesla's native stack reports `BLUETOOTH_inquiryEnded == true` after our scan has
            // been running for >= 3 s, Tesla naturally finished (or the user stopped it in OEM UI):
            // clear our local timer instead of overriding OEM truth with a stale countdown.
            if st.stack == "tesla_oem"
                && oem_dvs.inquiry_ended == Some(true)
                && g.scan_started_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(3))
            {
                if let Some(h) = g.scan_timer.take() {
                    h.abort();
                }
                g.scan_deadline = None;
                g.scan_started_at = None;
                g.scan_used_oem = false;
            }
            st.scan_remaining_s = g.scan_remaining_s();
            if st.scan_remaining_s > 0 {
                st.discovering = true;
            }
            st.can_scan = st.controllable && can_scan;
            st.scan_blocked_reason = if st.controllable { driving_blocked } else { None };
            if st.pairing.is_none() {
                st.pairing = g.current_pairing();
            }
            return st;
        }

        // Sandbox / macOS / non-root fallback: run read-only `sys_resources` probe.
        let sys = system_root.to_path_buf();
        let a2dp_state = oem_dvs.a2dp_state;
        let a2dp_dev = oem_dvs.a2dp_device;
        let mut st = tokio::task::spawn_blocking(move || {
            sys_resources::query_bluetooth_status(&sys, a2dp_state, a2dp_dev)
        })
        .await
        .unwrap_or_default();
        let mut g = self.state.lock().unwrap();
        st.scan_remaining_s = g.scan_remaining_s();
        st.can_scan = st.controllable && can_scan;
        st.scan_blocked_reason = if st.controllable { driving_blocked } else { None };
        st.pairing = g.current_pairing();
        st
    }

    pub async fn set_power(&self, system_root: &Path, run_root: &Path, on: bool) -> Result<String, String> {
        let prev_pair = if !on {
            let _ = self.stop_scan_inner(system_root).await;
            self.cancel_pending_pairing()
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let _ = run_root;
        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
            if on {
                cleanup_legacy_bt_power_mcu_bind(run_root);
            }

            // Primary Tesla Native OEM path (`QtCarBluetooth` HTTP :4094): works identically on
            // both stock `qca`/`qca-tcu` and RAM-switched `bluez-qca`/`bluez-bcm`!
            if is_qtcar_bluetooth_running(system_root) {
                if !on {
                    let _ = qtcar_bt_rpc("abortPairDevice", &[]).await;
                    qtcar_bt_rpc("turnOffBluetooth", &[]).await?;
                    return Ok("已关闭车机蓝牙（与原车同步）".into());
                }
                let rpc_res = qtcar_bt_rpc("turnOnBluetooth", &[]).await;
                let topo = self.get_topology(system_root).await;
                if topo.bt_type.starts_with("bluez-") {
                    // Poll up to 4 s (8 × 500 ms) for `QtCarBluetooth` to finish powering on `hci0`
                    // so a normal OFF→ON toggle (~1.5–3 s) never needlessly triggers a full GPIO reset.
                    let mut powered_now = false;
                    for _ in 0..8 {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        powered_now = match self.get_conn().await {
                            Ok(conn) => match self.resolve_bluez_adapter(&conn, system_root).await {
                                Ok((ad, _, _)) => get_dbus_bool_prop(&conn, &ad, "org.bluez.Adapter1", "Powered")
                                    .await
                                    .unwrap_or(false),
                                Err(_) => false,
                            },
                            Err(_) => false,
                        };
                        if powered_now {
                            break;
                        }
                    }
                    if !powered_now {
                        let _serial = self.switch_lock.lock().await;
                        let run_dir = run_root.to_path_buf();
                        let msg = tokio::task::spawn_blocking(move || recover_wedged_bluez_controller(&run_dir))
                            .await
                            .map_err(|e| e.to_string())??;
                        *self.conn.lock().await = None;
                        {
                            let mut g = self.state.lock().unwrap();
                            g.agent_bluez_owner = None;
                            g.emit_changed();
                        }
                        return Ok(msg);
                    }
                }
                rpc_res?;
                return Ok("已打开车机蓝牙（与原车同步）".into());
            }

            // Standalone non-Tesla BlueZ fallback.
            let mut fast_err: Option<String> = None;
            match self.get_conn().await {
                Ok(conn) => {
                    if let Some(prev_path) = prev_pair
                        && valid_bluez_device_path(&prev_path)
                    {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(3),
                            conn.call_method(
                                Some("org.bluez"),
                                prev_path.as_str(),
                                Some("org.bluez.Device1"),
                                "CancelPairing",
                                &(),
                            ),
                        )
                        .await;
                    }
                    match self.resolve_bluez_adapter(&conn, system_root).await {
                        Ok((adapter_path, _, _)) => {
                            match set_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Powered", on).await {
                                Ok(()) => {
                                    if on {
                                        tokio::time::sleep(Duration::from_millis(1200)).await;
                                        let powered_now = get_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Powered")
                                            .await
                                            .unwrap_or(false);
                                        if powered_now {
                                            let _ = set_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Pairable", true).await;
                                            return Ok("已打开车机蓝牙".into());
                                        }
                                    } else {
                                        return Ok("已关闭车机蓝牙".into());
                                    }
                                }
                                Err(e) if on => fast_err = Some(e),
                                Err(e) => return Err(e),
                            }
                        }
                        Err(e) if on => fast_err = Some(e),
                        Err(e) => return Err(e),
                    }
                }
                Err(e) if on => fast_err = Some(e),
                Err(e) => return Err(e),
            }

            if on {
                let topo = self.get_topology(system_root).await;
                if topo.bt_type.starts_with("bluez-") {
                    let _serial = self.switch_lock.lock().await;
                    let run_dir = run_root.to_path_buf();
                    let msg = tokio::task::spawn_blocking(move || recover_wedged_bluez_controller(&run_dir))
                        .await
                        .map_err(|e| e.to_string())??;
                    *self.conn.lock().await = None;
                    {
                        let mut g = self.state.lock().unwrap();
                        g.agent_bluez_owner = None;
                        g.emit_changed();
                    }
                    return Ok(msg);
                }
                return Err(fast_err.unwrap_or_else(|| "车机蓝牙控制器未响应上电指令，请尝试重启车机".into()));
            }
            return Err(fast_err.unwrap_or_else(|| "切换蓝牙电源失败".into()));
        }
        let _ = prev_pair;
        let sys = system_root.to_path_buf();
        tokio::task::spawn_blocking(move || sys_resources::bluetooth_set_power(&sys, on))
            .await
            .map_err(|e| e.to_string())?
    }

    pub async fn set_discoverable(&self, system_root: &Path, on: bool) -> Result<String, String> {
        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
            let conn = self.get_conn().await?;
            // Primary Tesla Native OEM path: update `btd` (`com.tesla.BluetoothStack`), never poke `org.bluez`.
            if get_dbus_name_owner(&conn, "com.tesla.BluetoothStack").await.is_some()
                || is_qtcar_bluetooth_running(system_root)
            {
                let _ = tesla_set_incoming_phone_mode(&conn, on).await;
                fast_dbus(conn.call_method(
                    Some("com.tesla.BluetoothStack"),
                    "/BluetoothStack",
                    Some("org.freedesktop.DBus.Properties"),
                    "Set",
                    &("com.tesla.BluetoothStack", "adapterDiscoverable", zbus::Variant::from(on)),
                ))
                .await
                .map_err(|e| format!("设置原车蓝牙可发现状态失败：{e}"))?;
                return Ok(if on {
                    "蓝牙已设为可被发现（与原车同步）".into()
                } else {
                    "已关闭蓝牙可发现".into()
                });
            }

            let (adapter_path, _, bluez_owner) = self.resolve_bluez_adapter(&conn, system_root).await?;
            if on {
                self.ensure_agent_registered(&conn, &bluez_owner).await;
                let _ = set_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Pairable", true).await;
            }
            set_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Discoverable", on).await?;
            return Ok(if on { "蓝牙已设为可被发现".into() } else { "已关闭蓝牙可发现".into() });
        }
        let sys = system_root.to_path_buf();
        tokio::task::spawn_blocking(move || sys_resources::bluetooth_set_discoverable(&sys, on))
            .await
            .map_err(|e| e.to_string())?
    }

    pub async fn set_scan(&self, system_root: &Path, on: bool, notify: NotifyFn) -> Result<String, String> {
        {
            let mut g = self.state.lock().unwrap();
            g.notify = Some(notify.clone());
        }
        if !on {
            return self.stop_scan_inner(system_root).await;
        }

        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
            // Primary Tesla Native OEM path: proxy inquiry scan through `QtCarBluetooth` (:4094).
            if is_qtcar_bluetooth_running(system_root) {
                self.clear_scan_timer();
                if let Ok(conn) = self.get_conn().await {
                    let _ = tesla_set_incoming_phone_mode(&conn, true).await;
                }
                qtcar_bt_rpc("startInquiryScan", &[]).await?;
                let state_arc = self.state.clone();
                let handle = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(SCAN_TIMEOUT_SECS)).await;
                    let _ = qtcar_bt_rpc("stopInquiryScan", &[]).await;
                    let mut g = state_arc.lock().unwrap();
                    g.scan_deadline = None;
                    g.scan_started_at = None;
                    g.scan_used_oem = false;
                    g.scan_timer = None;
                    g.emit_changed();
                });
                {
                    let mut g = self.state.lock().unwrap();
                    let now = Instant::now();
                    g.scan_started_at = Some(now);
                    g.scan_deadline = Some(now + Duration::from_secs(SCAN_TIMEOUT_SECS));
                    g.scan_used_oem = true;
                    g.scan_used_bluez = false;
                    g.scan_timer = Some(handle.abort_handle());
                }
                return Ok(format!("已开始扫描附近设备（与原车同步，{SCAN_TIMEOUT_SECS} 秒后自动停止）"));
            }

            // Standalone non-Tesla BlueZ fallback.
            let conn = self.get_conn().await?;
            let (adapter_path, _, bluez_owner) = self.resolve_bluez_adapter(&conn, system_root).await?;
            let powered = get_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Powered")
                .await
                .unwrap_or(true);
            if !powered {
                return Err("车机蓝牙当前未开启，请先打开蓝牙开关".into());
            }
            self.clear_scan_timer();
            self.ensure_agent_registered(&conn, &bluez_owner).await;

            match fast_dbus(conn.call_method(
                Some("org.bluez"),
                adapter_path.as_str(),
                Some("org.bluez.Adapter1"),
                "StartDiscovery",
                &(),
            ))
            .await
            {
                Ok(_) => {}
                Err(e) if e.contains("InProgress") => {}
                Err(e) => return Err(format!("启动蓝牙扫描失败：{e}")),
            }

            let state_arc = self.state.clone();
            let conn_clone = conn.clone();
            let adapter_clone = adapter_path.clone();
            let handle = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(SCAN_TIMEOUT_SECS)).await;
                let _ = fast_dbus(conn_clone.call_method(
                    Some("org.bluez"),
                    adapter_clone.as_str(),
                    Some("org.bluez.Adapter1"),
                    "StopDiscovery",
                    &(),
                ))
                .await;
                let mut g = state_arc.lock().unwrap();
                g.scan_deadline = None;
                g.scan_started_at = None;
                g.scan_used_bluez = false;
                g.scan_timer = None;
                g.emit_changed();
            });

            {
                let mut g = self.state.lock().unwrap();
                let now = Instant::now();
                g.scan_started_at = Some(now);
                g.scan_deadline = Some(now + Duration::from_secs(SCAN_TIMEOUT_SECS));
                g.scan_used_bluez = true;
                g.scan_used_oem = false;
                g.scan_adapter_path = Some(adapter_path);
                g.scan_timer = Some(handle.abort_handle());
            }
            return Ok(format!("已开始扫描附近设备（{SCAN_TIMEOUT_SECS} 秒后自动停止）"));
        }

        let sys = system_root.to_path_buf();
        tokio::task::spawn_blocking(move || sys_resources::bluetooth_scan(&sys, true))
            .await
            .map_err(|e| e.to_string())?
    }

    pub async fn device_action(
        &self,
        system_root: &Path,
        device_path: &str,
        action: &str,
        notify: NotifyFn,
    ) -> Result<String, String> {
        {
            let mut g = self.state.lock().unwrap();
            g.notify = Some(notify);
        }

        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
            let conn = self.get_conn().await?;
            // Primary Tesla Native OEM path: proxy device control through `QtCarBluetooth` + `btd`.
            if is_qtcar_bluetooth_running(system_root)
                || get_dbus_name_owner(&conn, "com.tesla.BluetoothStack").await.is_some()
            {
                return self.tesla_oem_device_action(&conn, device_path, action).await;
            }

            // Standalone non-Tesla BlueZ fallback.
            if !valid_bluez_device_path(device_path) {
                return Err("无效的蓝牙设备路径".into());
            }
            let (adapter_path, _, bluez_owner) = self.resolve_bluez_adapter(&conn, system_root).await?;

            return match action {
                "pair" => {
                    self.start_async_pair(conn, device_path.to_owned(), false, bluez_owner).await
                }
                "connect" => {
                    tokio::time::timeout(
                        Duration::from_secs(15),
                        conn.call_method(
                            Some("org.bluez"),
                            device_path,
                            Some("org.bluez.Device1"),
                            "Connect",
                            &(),
                        ),
                    )
                    .await
                    .map_err(|_| "蓝牙连接超时（15 秒），请确认手机在车内且蓝牙已开启".to_owned())?
                    .map_err(|e| format!("蓝牙连接失败：{e}"))?;
                    Ok("已发起蓝牙连接".into())
                }
                "disconnect" => {
                    fast_dbus(conn.call_method(
                        Some("org.bluez"),
                        device_path,
                        Some("org.bluez.Device1"),
                        "Disconnect",
                        &(),
                    ))
                    .await
                    .map_err(|e| format!("蓝牙断开失败：{e}"))?;
                    Ok("已断开蓝牙设备".into())
                }
                "remove" => {
                    let obj = zbus::ObjectPath::try_from(device_path)
                        .map_err(|_| "无效的蓝牙设备路径".to_owned())?;
                    fast_dbus(conn.call_method(
                        Some("org.bluez"),
                        adapter_path.as_str(),
                        Some("org.bluez.Adapter1"),
                        "RemoveDevice",
                        &(obj,),
                    ))
                    .await
                    .map_err(|e| format!("移除蓝牙设备失败：{e}"))?;
                    let mut g = self.state.lock().unwrap();
                    g.device_cache.remove(device_path);
                    if g.pairing.as_ref().is_some_and(|p| p.path == device_path) {
                        g.set_pairing(None);
                    }
                    Ok("已移除蓝牙配对设备".into())
                }
                _ => Err("不支持的蓝牙设备操作".into()),
            };
        }

        let sys = system_root.to_path_buf();
        let dev = device_path.to_owned();
        let act = action.to_owned();
        tokio::task::spawn_blocking(move || sys_resources::bluetooth_device_action(&sys, &dev, &act))
            .await
            .map_err(|e| e.to_string())?
    }

    pub async fn confirm_passkey(&self, accept: bool) -> Result<String, String> {
        self.state.lock().unwrap().resolve_confirm(accept)
    }

    /// Cancels any active Bluetooth pairing attempt on Tesla `QtCarBluetooth` or standalone BlueZ.
    pub async fn abort_pairing(&self, system_root: &Path) -> Result<String, String> {
        let prev_path = self.cancel_pending_pairing();
        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
            if is_qtcar_bluetooth_running(system_root) {
                let _ = qtcar_bt_rpc("abortPairDevice", &[]).await;
                self.state.lock().unwrap().emit_changed();
                return Ok("已取消蓝牙配对".into());
            }
            if let Some(p) = prev_path
                && valid_bluez_device_path(&p)
                && let Ok(conn) = self.get_conn().await
            {
                let _ = tokio::time::timeout(
                    Duration::from_secs(3),
                    conn.call_method(
                        Some("org.bluez"),
                        p.as_str(),
                        Some("org.bluez.Device1"),
                        "CancelPairing",
                        &(),
                    ),
                )
                .await;
            }
            self.state.lock().unwrap().emit_changed();
            return Ok("已取消蓝牙配对".into());
        }
        let _ = (system_root, prev_path);
        self.state.lock().unwrap().emit_changed();
        Ok("已取消蓝牙配对".into())
    }

    /// One-click recovery when the Bluetooth chip or stack wedges after sleep/wake.
    pub async fn recover_bluetooth(&self, system_root: &Path, run_root: &Path) -> Result<String, String> {
        let _ = self.stop_scan_inner(system_root).await;
        let _ = self.cancel_pending_pairing();
        #[cfg(not(target_os = "linux"))]
        let _ = (system_root, run_root);
        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
            let _serial = self.switch_lock.lock().await;
            let topo = self.get_topology(system_root).await;
            if topo.bt_type.starts_with("bluez-") {
                let run_dir = run_root.to_path_buf();
                let msg = tokio::task::spawn_blocking(move || recover_wedged_bluez_controller(&run_dir))
                    .await
                    .map_err(|e| e.to_string())??;
                *self.conn.lock().await = None;
                {
                    let mut g = self.state.lock().unwrap();
                    g.agent_bluez_owner = None;
                    g.emit_changed();
                }
                return Ok(msg);
            }
            if is_qtcar_bluetooth_running(system_root) {
                let _ = qtcar_bt_rpc("turnOffBluetooth", &[]).await;
                tokio::time::sleep(Duration::from_millis(1500)).await;
                qtcar_bt_rpc("turnOnBluetooth", &[]).await?;
                self.state.lock().unwrap().emit_changed();
                return Ok("已重置原车蓝牙服务并重新开启".into());
            }
            return Err("当前环境不支持硬件蓝牙复位".into());
        }
        Err("当前环境不支持硬件蓝牙复位".into())
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn clear_scan_timer(&self) {
        let mut g = self.state.lock().unwrap();
        if let Some(h) = g.scan_timer.take() {
            h.abort();
        }
        g.scan_deadline = None;
        g.scan_started_at = None;
    }

    fn cancel_pending_pairing(&self) -> Option<String> {
        let mut g = self.state.lock().unwrap();
        if let Some(tx) = g.pending_confirm.take() {
            let _ = tx.send(false);
        }
        if let Some(h) = g.pair_task.take() {
            h.abort();
        }
        g.agent_prompt_path = None;
        g.agent_outcome = None;
        g.pair_baseline_pin = None;
        g.pair_baseline_result = None;
        g.set_pairing(None);
        g.active_pair_path.take()
    }

    async fn stop_scan_inner(&self, system_root: &Path) -> Result<String, String> {
        let (used_bluez, used_oem, adapter_opt) = {
            let mut g = self.state.lock().unwrap();
            if let Some(h) = g.scan_timer.take() {
                h.abort();
            }
            g.scan_deadline = None;
            g.scan_started_at = None;
            let b = std::mem::take(&mut g.scan_used_bluez);
            let o = std::mem::take(&mut g.scan_used_oem);
            let a = g.scan_adapter_path.take();
            (b, o, a)
        };

        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
            if used_oem || is_qtcar_bluetooth_running(system_root) {
                let _ = qtcar_bt_rpc("stopInquiryScan", &[]).await;
                return Ok("已停止蓝牙扫描".into());
            }
            if let Ok(conn) = self.get_conn().await {
                let adapter = match adapter_opt {
                    Some(a) => Some(a),
                    None => self.resolve_bluez_adapter(&conn, system_root).await.ok().map(|x| x.0),
                };
                if used_bluez
                    && let Some(ad) = adapter
                {
                    let _ = fast_dbus(conn.call_method(
                        Some("org.bluez"),
                        ad.as_str(),
                        Some("org.bluez.Adapter1"),
                        "StopDiscovery",
                        &(),
                    ))
                    .await;
                }
            }
            return Ok("已停止蓝牙扫描".into());
        }

        let _ = (used_bluez, used_oem, adapter_opt);
        let sys = system_root.to_path_buf();
        tokio::task::spawn_blocking(move || sys_resources::bluetooth_scan(&sys, false))
            .await
            .map_err(|e| e.to_string())?
    }
}

// ---------------------------------------------------------------------------
// Linux persistent zbus implementation + DisplayYesNo Agent1
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
struct EvuiBtAgent {
    state: Arc<Mutex<BtState>>,
    conn: Arc<Mutex<Option<zbus::Connection>>>,
}

#[cfg(target_os = "linux")]
impl EvuiBtAgent {
    fn lookup_device(&self, path: &str) -> (String, String, bool) {
        if let Some(entry) = self.state.lock().unwrap().device_cache.get(path).cloned() {
            return entry;
        }
        // Derive MAC address from `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF` if not cached yet.
        let addr = path
            .rsplit_once("/dev_")
            .map(|(_, tail)| tail.replace('_', ":"))
            .unwrap_or_else(|| path.to_owned());
        (addr.clone(), addr, false)
    }

    async fn is_device_paired_live(&self, path: &str) -> bool {
        if self.lookup_device(path).2 {
            return true;
        }
        let conn_opt = self.conn.lock().unwrap().clone();
        let Some(conn) = conn_opt else {
            return false;
        };
        let Ok(Ok(reply)) = tokio::time::timeout(
            Duration::from_secs(3),
            conn.call_method(
                Some("org.bluez"),
                path,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.bluez.Device1", "Paired"),
            ),
        )
        .await
        else {
            return false;
        };
        reply
            .body()
            .deserialize::<zbus::OwnedVariant>()
            .ok()
            .and_then(|v| bool::try_from(&v).ok())
            .unwrap_or(false)
    }

    async fn ask_owner(&self, device_path: String, passkey: Option<String>) -> zbus::fdo::Result<()> {
        let (name, address, _) = self.lookup_device(&device_path);
        let (tx, rx) = oneshot::channel::<bool>();
        {
            let mut g = self.state.lock().unwrap();
            if let Some(old) = g.pending_confirm.take() {
                let _ = old.send(false);
            }
            g.agent_outcome = None;
            g.agent_prompt_path = Some(device_path.clone());
            g.pending_confirm = Some(tx);
            g.set_pairing(Some(BluetoothPairingPrompt {
                path: device_path.clone(),
                name: name.clone(),
                address: address.clone(),
                passkey,
                stage: "confirm_passkey".into(),
                error: None,
                oem_managed: false,
            }));
            g.emit_changed();
        }

        match tokio::time::timeout(Duration::from_secs(PASSKEY_TIMEOUT_SECS), rx).await {
            Ok(Ok(true)) => {
                // For phone-initiated (incoming) pairing there is no `start_async_pair` task waiting
                // on `Device1.Pair()`. Spawn a short finisher to mark `Trusted = true` and transition
                // the UI banner from `"trusting"` to `"done"` once `Device1.Paired` becomes true.
                let is_car_initiated = self
                    .state
                    .lock()
                    .unwrap()
                    .active_pair_path
                    .as_deref()
                    == Some(device_path.as_str());
                if !is_car_initiated
                    && let Some(conn) = self.conn.lock().unwrap().clone()
                {
                    let state_arc = self.state.clone();
                    let dev_path = device_path.clone();
                    let dev_name = name.clone();
                    let dev_addr = address.clone();
                    tokio::spawn(async move {
                        let mut paired_ok = false;
                        for _ in 0..30 {
                            tokio::time::sleep(Duration::from_millis(400)).await;
                            let reply = tokio::time::timeout(
                                Duration::from_secs(2),
                                conn.call_method(
                                    Some("org.bluez"),
                                    dev_path.as_str(),
                                    Some("org.freedesktop.DBus.Properties"),
                                    "Get",
                                    &("org.bluez.Device1", "Paired"),
                                ),
                            )
                            .await;
                            if let Ok(Ok(msg)) = reply
                                && msg
                                    .body()
                                    .deserialize::<zbus::OwnedVariant>()
                                    .ok()
                                    .and_then(|v| bool::try_from(&v).ok())
                                    .unwrap_or(false)
                            {
                                paired_ok = true;
                                break;
                            }
                            let still_ours = state_arc
                                .lock()
                                .unwrap()
                                .pairing
                                .as_ref()
                                .is_some_and(|p| p.path == dev_path && p.stage == "trusting");
                            if !still_ours {
                                return;
                            }
                        }
                        if paired_ok {
                            let _ = set_dbus_bool_prop(&conn, &dev_path, "org.bluez.Device1", "Trusted", true).await;
                            let mut g = state_arc.lock().unwrap();
                            g.device_cache
                                .insert(dev_path.clone(), (dev_name.clone(), dev_addr.clone(), true));
                            if g.pairing.as_ref().is_some_and(|p| p.path == dev_path) {
                                g.set_pairing(Some(BluetoothPairingPrompt {
                                    path: dev_path,
                                    name: dev_name,
                                    address: dev_addr,
                                    passkey: None,
                                    stage: "done".into(),
                                    error: None,
                                    oem_managed: false,
                                }));
                                g.emit_changed();
                            }
                        } else {
                            let mut g = state_arc.lock().unwrap();
                            if g.pairing.as_ref().is_some_and(|p| p.path == dev_path && p.stage == "trusting") {
                                g.set_pairing(Some(BluetoothPairingPrompt {
                                    path: dev_path,
                                    name: dev_name,
                                    address: dev_addr,
                                    passkey: None,
                                    stage: "error".into(),
                                    error: Some("手机端未完成蓝牙配对，请重新尝试".into()),
                                    oem_managed: false,
                                }));
                                g.emit_changed();
                            }
                        }
                    });
                }
                Ok(())
            }
            Ok(Ok(false)) => Err(zbus::fdo::Error::Failed("Pairing rejected by owner".into())),
            Ok(Err(_)) => Err(zbus::fdo::Error::Failed("Pairing cancelled".into())),
            Err(_) => {
                let mut g = self.state.lock().unwrap();
                g.pending_confirm = None;
                if g.agent_prompt_path.as_deref() == Some(device_path.as_str()) {
                    g.agent_prompt_path = None;
                }
                g.agent_outcome = Some((device_path.clone(), AgentOutcome::TimedOut));
                g.set_pairing(Some(BluetoothPairingPrompt {
                    path: device_path,
                    name,
                    address,
                    passkey: None,
                    stage: "error".into(),
                    error: Some("确认超时（35 秒），请重新点击配对".into()),
                    oem_managed: false,
                }));
                g.emit_changed();
                Err(zbus::fdo::Error::Failed("Confirmation timed out".into()))
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[zbus::interface(name = "org.bluez.Agent1")]
impl EvuiBtAgent {
    async fn release(&self) {
        let mut g = self.state.lock().unwrap();
        g.agent_bluez_owner = None;
        if let Some(tx) = g.pending_confirm.take() {
            let _ = tx.send(false);
        }
    }

    async fn request_pin_code(&self, _device: zbus::OwnedObjectPath) -> zbus::fdo::Result<String> {
        Err(zbus::fdo::Error::Failed("Legacy PIN pairing is not supported".into()))
    }

    async fn display_pin_code(
        &self,
        _device: zbus::OwnedObjectPath,
        _pincode: String,
    ) -> zbus::fdo::Result<()> {
        Ok(())
    }

    async fn request_passkey(&self, _device: zbus::OwnedObjectPath) -> zbus::fdo::Result<u32> {
        Err(zbus::fdo::Error::Failed("Passkey entry is not supported".into()))
    }

    async fn display_passkey(
        &self,
        device: zbus::OwnedObjectPath,
        passkey: u32,
        _entered: u16,
    ) -> zbus::fdo::Result<()> {
        let path = device.to_string();
        let (name, address, _) = self.lookup_device(&path);
        let mut g = self.state.lock().unwrap();
        g.agent_prompt_path = Some(path.clone());
        g.set_pairing(Some(BluetoothPairingPrompt {
            path,
            name,
            address,
            passkey: Some(format!("{passkey:06}")),
            stage: "pairing".into(),
            error: None,
            oem_managed: false,
        }));
        g.emit_changed();
        Ok(())
    }

    async fn request_confirmation(
        &self,
        device: zbus::OwnedObjectPath,
        passkey: u32,
    ) -> zbus::fdo::Result<()> {
        self.ask_owner(device.to_string(), Some(format!("{passkey:06}")))
            .await
    }

    async fn request_authorization(&self, device: zbus::OwnedObjectPath) -> zbus::fdo::Result<()> {
        // Require explicit owner tap even for JustWorks pairing so nearby strangers cannot auto-pair.
        self.ask_owner(device.to_string(), None).await
    }

    async fn authorize_service(
        &self,
        device: zbus::OwnedObjectPath,
        uuid: String,
    ) -> zbus::fdo::Result<()> {
        let path = device.to_string();
        let in_confirmed_pairing = self
            .state
            .lock()
            .unwrap()
            .pairing
            .as_ref()
            .is_some_and(|p| p.path == path && matches!(p.stage.as_str(), "trusting" | "done"));
        let paired = in_confirmed_pairing || self.is_device_paired_live(&path).await;
        if paired && is_allowed_service_uuid(&uuid) {
            return Ok(());
        }
        Err(zbus::fdo::Error::Failed(format!("Service {uuid} not authorized")))
    }

    async fn cancel(&self) {
        let mut g = self.state.lock().unwrap();
        let had_pending = if let Some(tx) = g.pending_confirm.take() {
            let _ = tx.send(false);
            true
        } else {
            false
        };
        let prompt_path = g.agent_prompt_path.take();
        let matches_active = prompt_path
            .as_deref()
            .is_some_and(|ap| g.pairing.as_ref().is_some_and(|p| p.path == ap));
        if (had_pending || matches_active)
            && let Some(prev) = g.pairing.clone()
        {
            g.set_pairing(Some(BluetoothPairingPrompt {
                stage: "error".into(),
                error: Some("手机端已取消本次配对".into()),
                passkey: None,
                ..prev
            }));
            g.emit_changed();
        }
    }
}

#[cfg(target_os = "linux")]
impl BluetoothManager {
    async fn get_conn(&self) -> Result<zbus::Connection, String> {
        let mut guard = self.conn.lock().await;
        if let Some(c) = guard.as_ref() {
            if !c.is_closed() {
                return Ok(c.clone());
            }
            *guard = None;
            self.state.lock().unwrap().agent_bluez_owner = None;
        }
        let agent_conn = Arc::new(Mutex::new(None));
        let agent = EvuiBtAgent {
            state: self.state.clone(),
            conn: agent_conn.clone(),
        };
        // Do NOT set a short connection-wide `method_timeout` here: `Device1.Pair()` needs up to
        // 45 s while waiting for the owner to verify the 6-digit passkey on phone & car screen.
        // Fast D-Bus calls wrap themselves in `fast_dbus(...)` (8 s).
        let conn = tokio::time::timeout(
            FAST_DBUS_TIMEOUT,
            zbus::connection::Builder::system()
                .serve_at(AGENT_PATH, agent)
                .build(),
        )
        .await
        .map_err(|_| "连接系统 D-Bus 超时".to_owned())?
        .map_err(|e| format!("连接系统 D-Bus 失败：{e}"))?;
        *agent_conn.lock().unwrap() = Some(conn.clone());
        *guard = Some(conn.clone());
        Ok(conn)
    }

    async fn ensure_agent_registered(&self, conn: &zbus::Connection, bluez_owner: &str) {
        {
            let g = self.state.lock().unwrap();
            if g.agent_bluez_owner.as_deref() == Some(bluez_owner) {
                return;
            }
        }
        let Ok(obj) = zbus::ObjectPath::try_from(AGENT_PATH) else {
            return;
        };
        let reg = fast_dbus(conn.call_method(
            Some("org.bluez"),
            "/org/bluez",
            Some("org.bluez.AgentManager1"),
            "RegisterAgent",
            &(obj.clone(), "DisplayYesNo"),
        ))
        .await;
        match reg {
            Ok(_) => {}
            Err(e) if e.contains("AlreadyExists") => {}
            Err(e) => {
                tracing::warn!("BlueZ RegisterAgent failed: {e}");
                return;
            }
        }
        let _ = fast_dbus(conn.call_method(
            Some("org.bluez"),
            "/org/bluez",
            Some("org.bluez.AgentManager1"),
            "RequestDefaultAgent",
            &(obj,),
        ))
        .await;
        self.state.lock().unwrap().agent_bluez_owner = Some(bluez_owner.to_owned());
        tracing::info!(bluez_owner, "registered EvuiOS DisplayYesNo BlueZ Agent1");
    }

    async fn resolve_bluez_adapter(
        &self,
        conn: &zbus::Connection,
        system_root: &Path,
    ) -> Result<(String, Option<String>, String), String> {
        let owner = get_dbus_name_owner(conn, "org.bluez").await.ok_or_else(|| {
            if system_root.join("var/run/btd/bt-front").exists() {
                "当前车机运行特斯拉私有蓝牙栈（btd），为保护蓝牙钥匙与通话不支持直接修改，请通过原车设置管理".to_owned()
            } else {
                "未检测到可用的 BlueZ 蓝牙服务".to_owned()
            }
        })?;
        let objs = fetch_bluez_managed_objects(conn).await?;
        let preferred = front_adapter_path(system_root);
        let mut adapters: Vec<(String, Option<String>)> = objs
            .into_iter()
            .filter_map(|(path, ifaces)| {
                let ad = ifaces.get("org.bluez.Adapter1")?;
                let mac = ad
                    .get("Address")
                    .and_then(|v| <&str>::try_from(v).ok())
                    .map(str::to_owned);
                Some((path.to_string(), mac))
            })
            .collect();
        adapters.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some(pref) = preferred
            && let Some(hit) = adapters.iter().find(|(p, _)| p == &pref)
        {
            return Ok((hit.0.clone(), hit.1.clone(), owner));
        }
        if let Some((path, mac)) = adapters.into_iter().next() {
            return Ok((path, mac, owner));
        }
        Err("未检测到可用的 BlueZ 蓝牙适配器".into())
    }

    async fn query_linux_status(
        &self,
        system_root: &Path,
        oem_dvs: OemBluetoothDvs,
    ) -> Result<BluetoothStatus, String> {
        let topo = self.get_topology(system_root).await;
        let bt_type = topo.bt_type;
        let can_switch_bluez = topo.can_switch_bluez;
        let bt_overridden = topo.bt_overridden;
        let hci_adapters = list_hci_adapters(system_root);
        let btd_front = system_root.join("var/run/btd/bt-front").exists();
        let qtcar_running = is_qtcar_bluetooth_running(system_root);

        let conn = self.get_conn().await?;
        let btd_online = get_dbus_name_owner(&conn, "com.tesla.BluetoothStack").await.is_some();

        // Primary Tesla Native OEM Proxy path: works identically on BOTH stock `qca`/`qca-tcu`
        // AND RAM-switched `bluez-qca`/`bluez-bcm` without ever mutating `org.bluez`!
        if qtcar_running || btd_online {
            return Ok(self
                .query_tesla_oem_status(
                    &conn,
                    system_root,
                    &bt_type,
                    can_switch_bluez,
                    bt_overridden,
                    hci_adapters,
                    oem_dvs,
                    qtcar_running,
                    btd_online,
                )
                .await);
        }

        // Standalone non-Tesla Linux BlueZ path.
        let car_a2dp_state = oem_dvs.a2dp_state;
        let car_a2dp_device = oem_dvs.a2dp_device;
        let bluez_owner = get_dbus_name_owner(&conn, "org.bluez").await;
        if let Some(owner) = bluez_owner
            && let Ok(objs) = fetch_bluez_managed_objects(&conn).await
        {
            let mut adapter_path: Option<String> = None;
            let mut adapter_name: Option<String> = None;
            let mut adapter_mac: Option<String> = None;
            let mut powered = false;
            let mut discoverable = false;
            let mut discovering = false;
            let mut battery_by_path: HashMap<String, u8> = HashMap::new();

            for (path, ifaces) in &objs {
                if let Some(bat) = ifaces.get("org.bluez.Battery1")
                    && let Some(pct) = bat.get("Percentage").and_then(|v| u8::try_from(v).ok())
                {
                    battery_by_path.insert(path.to_string(), pct.min(100));
                }
            }

            let preferred_adapter = front_adapter_path(system_root);
            let mut sorted_paths: Vec<_> = objs.keys().cloned().collect();
            sorted_paths.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            for path in &sorted_paths {
                let full_path = path.to_string();
                let Some(ad) = objs.get(path).and_then(|m| m.get("org.bluez.Adapter1")) else {
                    continue;
                };
                if preferred_adapter.as_deref() == Some(full_path.as_str()) || adapter_path.is_none() {
                    adapter_path = Some(full_path.clone());
                    adapter_mac = prop_str(ad, "Address");
                    adapter_name = prop_str(ad, "Alias").or_else(|| prop_str(ad, "Name"));
                    powered = prop_bool(ad, "Powered").unwrap_or(false);
                    discoverable = prop_bool(ad, "Discoverable").unwrap_or(false);
                    discovering = prop_bool(ad, "Discovering").unwrap_or(false);
                    if preferred_adapter.as_deref() == Some(full_path.as_str()) {
                        break;
                    }
                }
            }

            let adapter_prefix = adapter_path.as_ref().map(|p| format!("{p}/"));
            let mut devices = Vec::new();
            let mut cache = HashMap::new();
            for path in &sorted_paths {
                let full_path = path.to_string();
                if let Some(pref) = &adapter_prefix
                    && !full_path.starts_with(pref.as_str())
                {
                    continue;
                }
                let Some(ifaces) = objs.get(path) else { continue };
                if let Some(dev) = ifaces.get("org.bluez.Device1") {
                    let Some(address) = prop_str(dev, "Address") else {
                        continue;
                    };
                    let name = prop_str(dev, "Alias")
                        .or_else(|| prop_str(dev, "Name"))
                        .unwrap_or_else(|| address.clone());
                    let icon = prop_str(dev, "Icon").unwrap_or_else(|| "bluetooth".into());
                    let paired = prop_bool(dev, "Paired").unwrap_or(false);
                    let bonded = prop_bool(dev, "Bonded").unwrap_or(paired);
                    let trusted = prop_bool(dev, "Trusted").unwrap_or(false);
                    let connected = prop_bool(dev, "Connected").unwrap_or(false);
                    let blocked = prop_bool(dev, "Blocked").unwrap_or(false);
                    let device_class = prop_u32(dev, "Class");
                    let uuids = prop_str_list(dev, "UUIDs");
                    let supports_carplay = uuids.iter().any(|u| is_carplay_uuid(u));
                    let is_phone = is_phone_device(device_class, &icon) || supports_carplay;
                    let rssi = prop_i16(dev, "RSSI").map(i32::from);
                    let battery_percent = battery_by_path.get(&full_path).copied();
                    let mac_tail = device_mac_tail(&address);

                    cache.insert(full_path.clone(), (name.clone(), address.clone(), paired));
                    if !paired && is_nameless_address_alias(&name, &address) && !is_phone {
                        continue;
                    }
                    devices.push(BluetoothDevice {
                        path: full_path,
                        address,
                        name,
                        icon,
                        paired,
                        trusted,
                        connected,
                        rssi,
                        battery_percent,
                        device_class,
                        is_phone,
                        bonded,
                        blocked,
                        supports_carplay,
                        mac_tail,
                        ..Default::default()
                    });
                }
            }

            if adapter_path.is_some() {
                let _ = owner;
                sort_bluetooth_devices(&mut devices);
                self.state.lock().unwrap().device_cache = cache;
                return Ok(BluetoothStatus {
                    available: true,
                    simulated: false,
                    stack: "bluez".into(),
                    can_recover: bt_type.starts_with("bluez-"),
                    bt_type,
                    controllable: true,
                    powered,
                    discoverable,
                    discovering,
                    scan_remaining_s: 0,
                    can_scan: true,
                    scan_blocked_reason: None,
                    native_stack_coexist: false,
                    can_switch_bluez,
                    bt_overridden,
                    adapter_path,
                    adapter_name,
                    adapter_mac,
                    hci_adapters,
                    car_a2dp_state,
                    car_a2dp_device,
                    notice: "当前支持独立蓝牙管理：可直接开关、扫描、核对 6 位配对码并连接无线 CarPlay 手机。".into(),
                    pairing: None,
                    devices,
                    ..Default::default()
                });
            }
        }

        if btd_front || matches!(bt_type.as_str(), "qca" | "qca-tcu" | "bcm" | "tesla_btd") || car_a2dp_state.is_some() {
            return Ok(BluetoothStatus {
                available: true,
                simulated: false,
                stack: "tesla_btd".into(),
                can_recover: bt_type.starts_with("bluez-"),
                bt_type: bt_type.clone(),
                controllable: false,
                powered: false,
                discoverable: false,
                discovering: false,
                scan_remaining_s: 0,
                can_scan: false,
                scan_blocked_reason: None,
                native_stack_coexist: false,
                can_switch_bluez,
                bt_overridden,
                adapter_path: None,
                adapter_name: Some("原车蓝牙系统".into()),
                adapter_mac: None,
                hci_adapters,
                car_a2dp_state,
                car_a2dp_device,
                notice: "原车蓝牙服务暂未就绪，请稍候刷新或点击恢复蓝牙。".into(),
                pairing: None,
                devices: Vec::new(),
                ..Default::default()
            });
        }

        Ok(BluetoothStatus {
            available: false,
            simulated: false,
            stack: "unavailable".into(),
            can_switch_bluez,
            bt_overridden,
            bt_type,
            controllable: false,
            can_scan: false,
            hci_adapters,
            car_a2dp_state,
            car_a2dp_device,
            notice: "未检测到蓝牙适配器或 D-Bus 蓝牙服务。".into(),
            ..Default::default()
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn query_tesla_oem_status(
        &self,
        conn: &zbus::Connection,
        system_root: &Path,
        bt_type: &str,
        can_switch_bluez: bool,
        bt_overridden: bool,
        hci_adapters: Vec<String>,
        oem_dvs: OemBluetoothDvs,
        qtcar_running: bool,
        btd_online: bool,
    ) -> BluetoothStatus {
        let btd_snap = if btd_online {
            query_btd_snapshot(conn).await
        } else {
            BtdSnapshot::default()
        };

        // Strictly read-only BlueZ enrichment (CarPlay UUID / battery / RSSI / wedged-power probe)
        // ONLY when `org.bluez` is present — never mutates `org.bluez` or registers any Agent1!
        let bluez_enrich = read_only_bluez_enrichment(conn, system_root).await;

        let (devices, oem_meta) = merge_oem_devices(&oem_dvs, &btd_snap, &bluez_enrich.devices);

        let powered_from_oem = match (
            oem_dvs.manager_state.as_deref(),
            oem_dvs.enabled,
            oem_dvs.service_state.as_deref(),
        ) {
            (Some("Off"), _, _) => false,
            (_, Some(false), _) => false,
            (_, _, Some("Shutdown" | "ShuttingDown")) => false,
            (Some("On"), _, _) => true,
            (_, Some(true), _) => true,
            (_, _, Some("Initialized" | "Initializing")) => true,
            _ => btd_online && btd_snap.adapter_address.is_some(),
        };
        let powered = if bt_type.starts_with("bluez-") && bluez_enrich.adapter_powered == Some(false) {
            false
        } else {
            powered_from_oem
        };

        let discovering = oem_dvs.inquiry_ended == Some(false);
        let discoverable = btd_snap.adapter_discoverable;
        let adapter_mac = oem_dvs
            .address
            .clone()
            .or_else(|| btd_snap.adapter_address.clone())
            .or_else(|| bluez_enrich.adapter_mac.clone());
        let adapter_name = btd_snap
            .adapter_name
            .clone()
            .or_else(|| bluez_enrich.adapter_name.clone())
            .or_else(|| Some("原车蓝牙系统".into()));

        let (local_pairing, baseline_pin, baseline_result) = {
            let mut g = self.state.lock().unwrap();
            g.oem_cache = oem_meta;
            g.last_oem_pin = oem_dvs.pairing_pin.clone();
            g.last_oem_result = oem_dvs.pairing_results.clone();
            let loc = g.current_pairing();
            if loc.is_none() {
                g.pair_baseline_pin = None;
                g.pair_baseline_result = None;
            }
            (loc, g.pair_baseline_pin.clone(), g.pair_baseline_result.clone())
        };
        let pairing = synthesize_oem_pairing_prompt(
            &oem_dvs,
            local_pairing,
            baseline_pin.as_deref(),
            baseline_result.as_deref(),
        );

        let notice = if !powered && bt_type.starts_with("bluez-") && bluez_enrich.adapter_powered == Some(false) {
            "检测到蓝牙控制器未上电（可能休眠后卡滞），打开上方开关或点击「恢复蓝牙」即可自动复位恢复。".into()
        } else if bt_type.starts_with("bluez-") {
            "已与原车中控蓝牙完全同步，同时兼容无线 CarPlay / Android Auto 握手。".into()
        } else {
            "已与原车中控蓝牙完全同步：开关、扫描、配对、连接与忘记设备均直接代理至原车蓝牙服务。".into()
        };

        BluetoothStatus {
            available: true,
            simulated: false,
            stack: "tesla_oem".into(),
            bt_type: bt_type.to_owned(),
            controllable: qtcar_running || btd_online,
            powered,
            discoverable,
            discovering,
            scan_remaining_s: 0,
            can_scan: true,
            scan_blocked_reason: None,
            native_stack_coexist: true,
            can_switch_bluez,
            bt_overridden,
            can_recover: true,
            adapter_path: bluez_enrich.adapter_path,
            adapter_name,
            adapter_mac,
            hci_adapters,
            car_a2dp_state: oem_dvs.a2dp_state,
            car_a2dp_device: oem_dvs.a2dp_device,
            car_hfp_state: oem_dvs.hfp_state,
            oem_service_state: oem_dvs.service_state,
            oem_manager_state: oem_dvs.manager_state,
            notice,
            pairing,
            devices,
        }
    }

    async fn tesla_oem_device_action(
        &self,
        conn: &zbus::Connection,
        device_path: &str,
        action: &str,
    ) -> Result<String, String> {
        let Some(mac) = normalize_bt_mac(device_path) else {
            return Err("无效的蓝牙设备地址".into());
        };
        let mut meta = self.state.lock().unwrap().oem_cache.get(&mac).cloned();
        if meta.is_none() || meta.as_ref().is_some_and(|m| m.btd_id.is_none()) {
            let btd_snap = query_btd_snapshot(conn).await;
            if let Some(bd) = btd_snap.devices.into_iter().find(|d| d.address == mac) {
                let entry = meta.get_or_insert_with(OemDeviceMeta::default);
                entry.btd_id = Some(bd.btd_id);
                if entry.device_type.is_empty() {
                    entry.device_type = bd.device_type;
                }
                if entry.name.is_empty() {
                    entry.name = bd.name;
                }
                entry.paired = entry.paired || bd.paired;
                entry.connected = entry.connected || bd.connected;
            }
        }
        let meta = meta.unwrap_or_else(|| OemDeviceMeta {
            name: mac.clone(),
            ..Default::default()
        });
        let name = if meta.name.is_empty() { mac.clone() } else { meta.name.clone() };
        let dev_type = meta.device_type.as_str();

        match action {
            "connect" => {
                if dev_type == "av" {
                    qtcar_bt_rpc("connectByAddr", &[("id", &mac)]).await?;
                } else if dev_type == "hid" {
                    if let Some(btd_id) = meta.btd_id.as_deref() {
                        btd_call_str(conn, "connectHIDProfile", btd_id)
                            .await
                            .map_err(|e| format!("连接手柄/外设失败：{e}"))?;
                    } else if let Some(pid) = meta.p_id {
                        let pid_s = pid.to_string();
                        qtcar_bt_rpc("connectDevice", &[("pId", &pid_s)]).await?;
                    } else {
                        return Err("未找到该外设的原车蓝牙标识，请刷新后重试".into());
                    }
                } else if let Some(pid) = meta.p_id {
                    let pid_s = pid.to_string();
                    qtcar_bt_rpc("connectDevice", &[("pId", &pid_s)]).await?;
                } else if let Some(btd_id) = meta.btd_id.as_deref() {
                    let _ = qtcar_bt_rpc("getPairedDeviceInfo", &[]).await;
                    btd_call_str(conn, "connectDevice", btd_id)
                        .await
                        .map_err(|e| format!("连接蓝牙设备失败：{e}"))?;
                } else {
                    return Err("未找到该设备的原车配对编号，请稍候刷新蓝牙列表后重试".into());
                }
                Ok(format!("正在连接「{name}」（与原车蓝牙同步）"))
            }
            "disconnect" => {
                if matches!(dev_type, "av" | "hid") {
                    qtcar_bt_rpc("disconnectByAddr", &[("id", &mac)]).await?;
                } else {
                    // Phone disconnect uses `QtCarBluetooth` `disconnect` (`smDisconnectDevice`) so
                    // `AutoConnectManager` pauses cleanly instead of immediately fighting to reconnect!
                    qtcar_bt_rpc("disconnect", &[]).await?;
                }
                Ok(format!("已断开「{name}」"))
            }
            "remove" => {
                let by_addr = qtcar_bt_rpc("forgetDeviceByAddr", &[("id", &mac)]).await;
                if let Err(err) = by_addr {
                    if let Some(pid) = meta.p_id {
                        let pid_s = pid.to_string();
                        qtcar_bt_rpc("forgetDevice", &[("pId", &pid_s)])
                            .await
                            .map_err(|e2| format!("忘记设备失败：{e2}（{err}）"))?;
                    } else if let Some(btd_id) = meta.btd_id.as_deref() {
                        btd_call_str(conn, "removeDevice", btd_id)
                            .await
                            .map_err(|e2| format!("移除设备失败：{e2}"))?;
                        let _ = qtcar_bt_rpc("getPairedDeviceInfo", &[]).await;
                    } else {
                        return Err(err);
                    }
                }
                let mut g = self.state.lock().unwrap();
                g.oem_cache.remove(&mac);
                if g.pairing.as_ref().is_some_and(|p| p.address == mac) {
                    g.set_pairing(None);
                }
                Ok(format!("已忘记设备「{name}」（与原车同步）"))
            }
            "pair" => {
                if meta.paired {
                    return Box::pin(self.tesla_oem_device_action(conn, device_path, "connect")).await;
                }
                let Some(btd_id) = meta.btd_id.clone() else {
                    return Err("未在原车扫描列表中找到该设备，请重新点击「扫描附近设备」后重试".into());
                };
                // Match Tesla QtCar UI: stop inquiry scan cleanly before initiating pairing.
                let _ = self.stop_scan_inner(Path::new("/")).await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                let _ = tesla_set_incoming_phone_mode(conn, true).await;
                let _ = self.cancel_pending_pairing();

                let path_key = format!("tesla:{mac}");
                {
                    let mut g = self.state.lock().unwrap();
                    g.active_pair_path = Some(path_key.clone());
                    g.pair_baseline_pin = g.last_oem_pin.clone();
                    g.pair_baseline_result = g.last_oem_result.clone();
                    g.set_pairing(Some(BluetoothPairingPrompt {
                        path: path_key.clone(),
                        name: name.clone(),
                        address: mac.clone(),
                        passkey: None,
                        stage: "pairing".into(),
                        error: None,
                        oem_managed: true,
                    }));
                    g.emit_changed();
                }

                let state_arc = self.state.clone();
                let conn_clone = conn.clone();
                let method = match dev_type {
                    "hid" => "pairHIDDevice",
                    "av" => "pairHeadset",
                    _ => "pairDevice",
                };
                let dev_name = name.clone();
                let dev_mac = mac.clone();
                let dev_type_owned = dev_type.to_owned();
                let handle = tokio::spawn(async move {
                    let pair_res = tokio::time::timeout(
                        Duration::from_secs(45),
                        conn_clone.call_method(
                            Some("com.tesla.BluetoothStack"),
                            "/BluetoothStack",
                            Some("com.tesla.BluetoothStack"),
                            method,
                            &(btd_id.as_str(),),
                        ),
                    )
                    .await;

                    match pair_res {
                        Ok(Ok(_)) => {
                            // `btd` initiates pairing asynchronously and returns immediately; wait up
                            // to ~40 s while the owner verifies the 6-digit PIN and taps Pair on phone.
                            let mut paired_ok = false;
                            for _ in 0..100 {
                                let still_active = state_arc
                                    .lock()
                                    .unwrap()
                                    .active_pair_path
                                    .as_deref()
                                    == Some(path_key.as_str());
                                if !still_active {
                                    return;
                                }
                                if btd_get_bool(&conn_clone, "devicePaired", &btd_id).await == Some(true) {
                                    paired_ok = true;
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(400)).await;
                            }
                            // Sync QtCarBluetooth's `BTDevices.db` and `BLUETOOTH_pairedDeviceInfoString`.
                            let _ = qtcar_bt_rpc("getPairedDeviceInfo", &[]).await;
                            if paired_ok {
                                if dev_type_owned == "hid" {
                                    let _ = btd_call_str(&conn_clone, "connectHIDProfile", &btd_id).await;
                                } else if dev_type_owned == "av" {
                                    let _ = qtcar_bt_rpc("connectByAddr", &[("id", &dev_mac)]).await;
                                } else {
                                    let _ = btd_call_str(&conn_clone, "connectDevice", &btd_id).await;
                                }
                                let mut g = state_arc.lock().unwrap();
                                if g.active_pair_path.as_deref() == Some(path_key.as_str()) {
                                    g.set_pairing(Some(BluetoothPairingPrompt {
                                        path: path_key,
                                        name: dev_name,
                                        address: dev_mac,
                                        passkey: None,
                                        stage: "done".into(),
                                        error: None,
                                        oem_managed: true,
                                    }));
                                    g.pair_task = None;
                                    g.active_pair_path = None;
                                    g.pair_baseline_pin = None;
                                    g.pair_baseline_result = None;
                                    g.emit_changed();
                                }
                            } else {
                                let _ = qtcar_bt_rpc("abortPairDevice", &[]).await;
                                let mut g = state_arc.lock().unwrap();
                                if g.active_pair_path.as_deref() == Some(path_key.as_str()) {
                                    g.set_pairing(Some(BluetoothPairingPrompt {
                                        path: path_key,
                                        name: dev_name,
                                        address: dev_mac,
                                        passkey: None,
                                        stage: "error".into(),
                                        error: Some("配对未完成或等待超时（40 秒），请在手机弹出提示时点击「配对」后重试".into()),
                                        oem_managed: true,
                                    }));
                                    g.pair_task = None;
                                    g.active_pair_path = None;
                                    g.pair_baseline_pin = None;
                                    g.pair_baseline_result = None;
                                    g.emit_changed();
                                }
                            }
                        }
                        Ok(Err(e)) => {
                            let msg = e.to_string();
                            let friendly = if msg.contains("Rejected") {
                                "配对被拒绝，请在手机弹出配对框时点击「配对」".to_owned()
                            } else if msg.contains("Canceled") || msg.contains("Abort") {
                                "配对已取消".to_owned()
                            } else if msg.contains("Timeout") {
                                "配对超时，请保持手机蓝牙界面处于打开状态后重试".to_owned()
                            } else {
                                format!("发起原车蓝牙配对失败：{msg}")
                            };
                            let mut g = state_arc.lock().unwrap();
                            if g.active_pair_path.as_deref() == Some(path_key.as_str()) {
                                g.pair_task = None;
                                g.active_pair_path = None;
                                g.pair_baseline_pin = None;
                                g.pair_baseline_result = None;
                                g.set_pairing(Some(BluetoothPairingPrompt {
                                    path: path_key,
                                    name: dev_name,
                                    address: dev_mac,
                                    passkey: None,
                                    stage: "error".into(),
                                    error: Some(friendly),
                                    oem_managed: true,
                                }));
                                g.emit_changed();
                            }
                        }
                        Err(_) => {
                            let _ = qtcar_bt_rpc("abortPairDevice", &[]).await;
                            let mut g = state_arc.lock().unwrap();
                            if g.active_pair_path.as_deref() == Some(path_key.as_str()) {
                                g.pair_task = None;
                                g.active_pair_path = None;
                                g.pair_baseline_pin = None;
                                g.pair_baseline_result = None;
                                g.set_pairing(Some(BluetoothPairingPrompt {
                                    path: path_key,
                                    name: dev_name,
                                    address: dev_mac,
                                    passkey: None,
                                    stage: "error".into(),
                                    error: Some("配对等待超时（45 秒），请保持手机停留在蓝牙界面重试".into()),
                                    oem_managed: true,
                                }));
                                g.emit_changed();
                            }
                        }
                    }
                });
                self.state.lock().unwrap().pair_task = Some(handle.abort_handle());
                Ok(format!("正在向「{name}」发起原车蓝牙配对，请留意手机和屏幕上的 6 位配对码…"))
            }
            _ => Err("不支持的蓝牙设备操作".into()),
        }
    }

    async fn start_async_pair(
        &self,
        conn: zbus::Connection,
        device_path: String,
        coexist: bool,
        bluez_owner: String,
    ) -> Result<String, String> {
        let (name, address, already_paired) = {
            let g = self.state.lock().unwrap();
            g.device_cache.get(&device_path).cloned().unwrap_or_else(|| {
                let addr = device_path
                    .rsplit_once("/dev_")
                    .map(|(_, t)| t.replace('_', ":"))
                    .unwrap_or_else(|| device_path.clone());
                (addr.clone(), addr, false)
            })
        };

        let still_paired = if already_paired {
            let live = tokio::time::timeout(
                Duration::from_secs(2),
                conn.call_method(
                    Some("org.bluez"),
                    device_path.as_str(),
                    Some("org.freedesktop.DBus.Properties"),
                    "Get",
                    &("org.bluez.Device1", "Paired"),
                ),
            )
            .await;
            match live {
                Ok(Ok(reply)) => reply
                    .body()
                    .deserialize::<zbus::OwnedVariant>()
                    .ok()
                    .and_then(|v| bool::try_from(&v).ok())
                    .unwrap_or(false),
                _ => false,
            }
        } else {
            false
        };

        if still_paired {
            let _ = set_dbus_bool_prop(&conn, &device_path, "org.bluez.Device1", "Trusted", true).await;
            tokio::time::timeout(
                Duration::from_secs(15),
                conn.call_method(
                    Some("org.bluez"),
                    device_path.as_str(),
                    Some("org.bluez.Device1"),
                    "Connect",
                    &(),
                ),
            )
            .await
            .map_err(|_| "蓝牙连接超时（15 秒），请确认手机在车内且蓝牙已开启".to_owned())?
            .map_err(|e| format!("连接已配对设备失败：{e}"))?;
            return Ok(format!("「{name}」已配对，正在连接"));
        } else if already_paired {
            self.state
                .lock()
                .unwrap()
                .device_cache
                .insert(device_path.clone(), (name.clone(), address.clone(), false));
        }

        if coexist {
            let _ = tesla_set_incoming_phone_mode(&conn, true).await;
        } else {
            self.ensure_agent_registered(&conn, &bluez_owner).await;
        }

        if let Some(prev_path) = self.cancel_pending_pairing() {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                conn.call_method(
                    Some("org.bluez"),
                    prev_path.as_str(),
                    Some("org.bluez.Device1"),
                    "CancelPairing",
                    &(),
                ),
            )
            .await;
        }
        {
            let mut g = self.state.lock().unwrap();
            g.active_pair_path = Some(device_path.clone());
            g.set_pairing(Some(BluetoothPairingPrompt {
                path: device_path.clone(),
                name: name.clone(),
                address: address.clone(),
                passkey: None,
                stage: "pairing".into(),
                error: None,
                oem_managed: false,
            }));
            g.emit_changed();
        }

        let state_arc = self.state.clone();
        let dev_for_task = device_path.clone();
        let name_for_task = name.clone();
        let addr_for_task = address.clone();

        let handle = tokio::spawn(async move {
            let pair_res = tokio::time::timeout(
                Duration::from_secs(45),
                conn.call_method(
                    Some("org.bluez"),
                    dev_for_task.as_str(),
                    Some("org.bluez.Device1"),
                    "Pair",
                    &(),
                ),
            )
            .await;

            match pair_res {
                Ok(Ok(_)) => {
                    {
                        let mut g = state_arc.lock().unwrap();
                        g.set_pairing(Some(BluetoothPairingPrompt {
                            path: dev_for_task.clone(),
                            name: name_for_task.clone(),
                            address: addr_for_task.clone(),
                            passkey: None,
                            stage: "trusting".into(),
                            error: None,
                            oem_managed: false,
                        }));
                        g.emit_changed();
                    }
                    let _ = set_dbus_bool_prop(&conn, &dev_for_task, "org.bluez.Device1", "Trusted", true).await;
                    let _ = tokio::time::timeout(
                        Duration::from_secs(15),
                        conn.call_method(
                            Some("org.bluez"),
                            dev_for_task.as_str(),
                            Some("org.bluez.Device1"),
                            "Connect",
                            &(),
                        ),
                    )
                    .await;
                    let mut g = state_arc.lock().unwrap();
                    g.set_pairing(Some(BluetoothPairingPrompt {
                        path: dev_for_task,
                        name: name_for_task,
                        address: addr_for_task,
                        passkey: None,
                        stage: "done".into(),
                        error: None,
                        oem_managed: false,
                    }));
                    g.pair_task = None;
                    g.active_pair_path = None;
                    g.agent_outcome = None;
                    g.emit_changed();
                }
                Ok(Err(e)) => {
                    let msg = e.to_string();
                    let friendly = if msg.contains("AlreadyExists") {
                        let _ = set_dbus_bool_prop(&conn, &dev_for_task, "org.bluez.Device1", "Trusted", true).await;
                        let mut g = state_arc.lock().unwrap();
                        g.set_pairing(Some(BluetoothPairingPrompt {
                            path: dev_for_task,
                            name: name_for_task,
                            address: addr_for_task,
                            passkey: None,
                            stage: "done".into(),
                            error: None,
                            oem_managed: false,
                        }));
                        g.pair_task = None;
                        g.active_pair_path = None;
                        g.agent_outcome = None;
                        g.emit_changed();
                        return;
                    } else if msg.contains("Rejected") || msg.contains("AuthenticationRejected") {
                        "配对被拒绝，请确认手机与车机都点击了同意配对".to_owned()
                    } else if msg.contains("AuthenticationCanceled") || msg.contains("Canceled") {
                        "配对已取消".to_owned()
                    } else if msg.contains("AuthenticationTimeout") {
                        "配对超时，请保持手机蓝牙页面处于打开状态后重试".to_owned()
                    } else {
                        format!("配对失败：{msg}")
                    };
                    state_arc
                        .lock()
                        .unwrap()
                        .handle_pair_error(dev_for_task, name_for_task, addr_for_task, friendly);
                }
                Err(_) => {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(3),
                        conn.call_method(
                            Some("org.bluez"),
                            dev_for_task.as_str(),
                            Some("org.bluez.Device1"),
                            "CancelPairing",
                            &(),
                        ),
                    )
                    .await;
                    state_arc.lock().unwrap().handle_pair_error(
                        dev_for_task,
                        name_for_task,
                        addr_for_task,
                        "配对等待超时（45 秒），请在手机蓝牙设置中重新尝试".to_owned(),
                    );
                }
            }
        });

        self.state.lock().unwrap().pair_task = Some(handle.abort_handle());
        Ok(format!("正在向「{name}」发起蓝牙配对，请留意手机与车机屏幕上的 6 位配对码…"))
    }
}

#[cfg(target_os = "linux")]
async fn fast_dbus<T, E: std::fmt::Display>(
    fut: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, String> {
    tokio::time::timeout(FAST_DBUS_TIMEOUT, fut)
        .await
        .map_err(|_| "D-Bus 调用超时".to_owned())?
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
type BluezObjects =
    HashMap<zbus::OwnedObjectPath, HashMap<String, HashMap<String, zbus::OwnedVariant>>>;

#[cfg(target_os = "linux")]
async fn fetch_bluez_managed_objects(conn: &zbus::Connection) -> Result<BluezObjects, String> {
    let reply = fast_dbus(conn.call_method(
        Some("org.bluez"),
        "/",
        Some("org.freedesktop.DBus.ObjectManager"),
        "GetManagedObjects",
        &(),
    ))
    .await
    .map_err(|e| format!("读取 BlueZ 对象失败：{e}"))?;
    reply
        .body()
        .deserialize()
        .map_err(|e| format!("解析 BlueZ 对象失败：{e}"))
}

#[cfg(target_os = "linux")]
async fn get_dbus_name_owner(conn: &zbus::Connection, name: &str) -> Option<String> {
    let reply = fast_dbus(conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "GetNameOwner",
        &(name,),
    ))
    .await
    .ok()?;
    reply.body().deserialize::<String>().ok().filter(|s| !s.is_empty())
}

#[cfg(any(target_os = "linux", test))]
fn front_adapter_path(system_root: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(system_root.join("var/run/btd/bt-front")).ok()?;
    let idx: u32 = raw.trim().strip_prefix("hci")?.parse().ok()?;
    Some(format!("/org/bluez/hci{idx}"))
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, Default)]
struct BtdDeviceInfo {
    btd_id: String,
    address: String,
    name: String,
    paired: bool,
    connected: bool,
    trusted: bool,
    device_type: String,
}

#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Debug, Default)]
struct BtdSnapshot {
    adapter_name: Option<String>,
    adapter_address: Option<String>,
    adapter_discoverable: bool,
    connected_device_id: Option<String>,
    devices: Vec<BtdDeviceInfo>,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, Default)]
struct BluezEnrichDevice {
    icon: Option<String>,
    rssi: Option<i32>,
    battery_percent: Option<u8>,
    device_class: Option<u32>,
    supports_carplay: bool,
    is_phone: bool,
    trusted: bool,
    bonded: bool,
    blocked: bool,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Default)]
struct BluezEnrichSnapshot {
    adapter_path: Option<String>,
    adapter_name: Option<String>,
    adapter_mac: Option<String>,
    adapter_powered: Option<bool>,
    devices: HashMap<String, BluezEnrichDevice>,
}

#[cfg(any(target_os = "linux", test))]
fn icon_for_oem_type(device_type: &str, fallback_icon: Option<&str>) -> String {
    match device_type {
        "phone" => "phone".into(),
        "hid" => "input-gaming".into(),
        "av" => "audio-headphones".into(),
        _ => fallback_icon.unwrap_or("bluetooth").to_owned(),
    }
}

/// Merges Tesla `BLUETOOTH_*` DataValues + `com.tesla.BluetoothStack` (`btd`) device list +
/// optional read-only BlueZ metadata into one unified, deduplicated OEM device list.
#[cfg(any(target_os = "linux", test))]
fn merge_oem_devices(
    oem_dvs: &OemBluetoothDvs,
    btd: &BtdSnapshot,
    bluez: &HashMap<String, BluezEnrichDevice>,
) -> (Vec<BluetoothDevice>, HashMap<String, OemDeviceMeta>) {
    let mut by_mac: HashMap<String, BluetoothDevice> = HashMap::new();
    let mut meta: HashMap<String, OemDeviceMeta> = HashMap::new();

    let connected_hid_macs = oem_dvs
        .connected_hid_devices
        .as_deref()
        .map(parse_mac_list)
        .unwrap_or_default();

    // 1. Seed from Tesla's `BLUETOOTH_pairedDeviceInfoString` (authoritative phone/audio paired list + `pId`).
    if let Some(raw) = oem_dvs.paired_device_info_string.as_deref() {
        for entry in parse_paired_device_info_string(raw) {
            let mac = entry.address;
            let connected = oem_dvs.connected_device_addr.as_deref() == Some(mac.as_str())
                || oem_dvs.connected_device_id == Some(entry.p_id);
            let connecting = !connected
                && oem_dvs.connecting_device_addr.as_deref() == Some(mac.as_str());
            let priority = oem_dvs.priority_device_addr.as_deref() == Some(mac.as_str())
                || oem_dvs.priority_device_id == Some(entry.p_id);
            let bz = bluez.get(&mac);
            let supports_carplay = bz.is_some_and(|b| b.supports_carplay);
            let dev = BluetoothDevice {
                path: format!("tesla:{mac}"),
                address: mac.clone(),
                name: entry.name.clone(),
                icon: bz.and_then(|b| b.icon.clone()).unwrap_or_else(|| "phone".into()),
                paired: true,
                trusted: bz.map(|b| b.trusted).unwrap_or(true),
                connected,
                rssi: bz.and_then(|b| b.rssi).or(if connected { oem_dvs.rssi } else { None }),
                battery_percent: bz.and_then(|b| b.battery_percent),
                device_class: bz.and_then(|b| b.device_class),
                is_phone: true,
                bonded: true,
                blocked: bz.is_some_and(|b| b.blocked),
                supports_carplay,
                mac_tail: device_mac_tail(&mac),
                oem_id: Some(entry.p_id),
                device_type: "phone".into(),
                connecting,
                priority,
            };
            meta.insert(
                mac.clone(),
                OemDeviceMeta {
                    p_id: Some(entry.p_id),
                    btd_id: None,
                    device_type: "phone".into(),
                    name: entry.name,
                    paired: true,
                    connected,
                },
            );
            by_mac.insert(mac, dev);
        }
    }

    // 2. Seed paired HID devices from `BLUETOOTH_pairedHidDeviceInfoString`.
    if let Some(raw) = oem_dvs.paired_hid_device_info_string.as_deref() {
        for entry in parse_paired_device_info_string(raw) {
            let mac = entry.address;
            let connected = connected_hid_macs.contains(&mac);
            let bz = bluez.get(&mac);
            meta.entry(mac.clone())
                .and_modify(|m| {
                    m.p_id.get_or_insert(entry.p_id);
                    m.device_type = "hid".into();
                    m.paired = true;
                    m.connected = m.connected || connected;
                })
                .or_insert_with(|| OemDeviceMeta {
                    p_id: Some(entry.p_id),
                    btd_id: None,
                    device_type: "hid".into(),
                    name: entry.name.clone(),
                    paired: true,
                    connected,
                });
            by_mac
                .entry(mac.clone())
                .and_modify(|d| {
                    d.device_type = "hid".into();
                    d.is_phone = false;
                    d.icon = "input-gaming".into();
                    d.paired = true;
                    d.connected = d.connected || connected;
                    d.oem_id.get_or_insert(entry.p_id);
                })
                .or_insert_with(|| BluetoothDevice {
                    path: format!("tesla:{mac}"),
                    address: mac.clone(),
                    name: entry.name,
                    icon: "input-gaming".into(),
                    paired: true,
                    trusted: true,
                    connected,
                    rssi: bz.and_then(|b| b.rssi),
                    battery_percent: bz.and_then(|b| b.battery_percent),
                    device_class: bz.and_then(|b| b.device_class),
                    is_phone: false,
                    bonded: true,
                    blocked: bz.is_some_and(|b| b.blocked),
                    supports_carplay: false,
                    mac_tail: device_mac_tail(&mac),
                    oem_id: Some(entry.p_id),
                    device_type: "hid".into(),
                    connecting: false,
                    priority: false,
                });
        }
    }

    // 3. Merge live `com.tesla.BluetoothStack` (`btd`) devices (fills exact `btd_id`, `device_type`,
    //    and discovers unpaired nearby devices during inquiry scan on BOTH stock `qca` and `bluez-qca`!).
    for bd in &btd.devices {
        let Some(mac) = normalize_bt_mac(&bd.address) else {
            continue;
        };
        let bz = bluez.get(&mac);
        let dev_type = if !bd.device_type.is_empty() && bd.device_type != "unknown" {
            bd.device_type.clone()
        } else if bz.is_some_and(|b| b.is_phone || b.supports_carplay) {
            "phone".into()
        } else {
            String::new()
        };
        let is_phone = dev_type == "phone"
            || (dev_type.is_empty() && bz.is_some_and(|b| b.is_phone || b.supports_carplay));
        let connected = bd.connected
            || btd.connected_device_id.as_deref() == Some(bd.btd_id.as_str())
            || oem_dvs.connected_device_addr.as_deref() == Some(mac.as_str())
            || connected_hid_macs.contains(&mac);
        let connecting = !connected
            && oem_dvs.connecting_device_addr.as_deref() == Some(mac.as_str());
        let priority = oem_dvs.priority_device_addr.as_deref() == Some(mac.as_str());

        let clean_name = if !bd.name.trim().is_empty() && bd.name.trim() != "unknown" {
            bd.name.trim().to_owned()
        } else {
            mac.clone()
        };

        meta.entry(mac.clone())
            .and_modify(|m| {
                m.btd_id = Some(bd.btd_id.clone());
                if !dev_type.is_empty() {
                    m.device_type = dev_type.clone();
                }
                if (m.name.is_empty() || m.name == mac) && !clean_name.is_empty() {
                    m.name = clean_name.clone();
                }
                m.paired = m.paired || bd.paired;
                m.connected = m.connected || connected;
            })
            .or_insert_with(|| OemDeviceMeta {
                p_id: None,
                btd_id: Some(bd.btd_id.clone()),
                device_type: dev_type.clone(),
                name: clean_name.clone(),
                paired: bd.paired,
                connected,
            });

        // Filter out Tesla vehicles (matches `PairManager::updateDevice`) and nameless BLE beacons
        // when unpaired, while always keeping paired devices and phones.
        if !bd.paired
            && !by_mac.contains_key(&mac)
            && (clean_name.starts_with("Tesla Model ")
                || (is_nameless_address_alias(&clean_name, &mac) && !is_phone))
        {
            continue;
        }

        by_mac
            .entry(mac.clone())
            .and_modify(|d| {
                d.paired = d.paired || bd.paired;
                d.bonded = d.bonded || bd.paired || bz.is_some_and(|b| b.bonded);
                d.trusted = d.trusted || bd.trusted || bz.is_some_and(|b| b.trusted);
                d.connected = d.connected || connected;
                d.connecting = d.connecting || connecting;
                d.priority = d.priority || priority;
                if !dev_type.is_empty() {
                    d.device_type = dev_type.clone();
                    d.is_phone = is_phone || d.supports_carplay;
                    d.icon = icon_for_oem_type(&dev_type, bz.and_then(|b| b.icon.as_deref()));
                }
                if is_nameless_address_alias(&d.name, &mac) && !is_nameless_address_alias(&clean_name, &mac) {
                    d.name = clean_name.clone();
                }
            })
            .or_insert_with(|| BluetoothDevice {
                path: format!("tesla:{mac}"),
                address: mac.clone(),
                name: clean_name,
                icon: icon_for_oem_type(&dev_type, bz.and_then(|b| b.icon.as_deref())),
                paired: bd.paired,
                trusted: bd.trusted || bz.is_some_and(|b| b.trusted),
                connected,
                rssi: bz.and_then(|b| b.rssi),
                battery_percent: bz.and_then(|b| b.battery_percent),
                device_class: bz.and_then(|b| b.device_class),
                is_phone,
                bonded: bd.paired || bz.is_some_and(|b| b.bonded),
                blocked: bz.is_some_and(|b| b.blocked),
                supports_carplay: bz.is_some_and(|b| b.supports_carplay),
                mac_tail: device_mac_tail(&mac),
                oem_id: None,
                device_type: dev_type,
                connecting,
                priority,
            });
    }

    let mut devices: Vec<BluetoothDevice> = by_mac.into_values().collect();
    sort_bluetooth_devices(&mut devices);
    (devices, meta)
}

/// Synthesizes the live pairing banner from Tesla's `BLUETOOTH_serviceMode`, `BLUETOOTH_pairingPin`,
/// and `BLUETOOTH_pairingResults`, merged with any in-flight local pairing task state.
///
/// `baseline_pin` and `baseline_result` hold the stale DV values observed BEFORE our local pairing
/// attempt began, ensuring leftovers from a previous session never prematurely terminate or inject
/// an outdated PIN into a newly started pairing while `BLUETOOTH_serviceMode` is still `"Connecting"`.
#[cfg(any(target_os = "linux", test))]
fn synthesize_oem_pairing_prompt(
    oem_dvs: &OemBluetoothDvs,
    local: Option<BluetoothPairingPrompt>,
    baseline_pin: Option<&str>,
    baseline_result: Option<&str>,
) -> Option<BluetoothPairingPrompt> {
    let mode_pairing = oem_dvs.service_mode.as_deref() == Some("Pairing");
    let result_info = oem_dvs
        .pairing_results
        .as_deref()
        .and_then(friendly_pairing_result);
    let oem_pairing_active = mode_pairing || matches!(result_info, Some(("pairing", _)));
    let local_pairing_active = local
        .as_ref()
        .is_some_and(|p| p.oem_managed && matches!(p.stage.as_str(), "pairing" | "confirm_passkey"));

    let result_changed = oem_dvs.pairing_results.as_deref() != baseline_result;
    let pin_changed = oem_dvs.pairing_pin.as_deref() != baseline_pin;

    // A fresh terminal result from OEM (changed since pairing started) supersedes any active banner.
    if !mode_pairing
        && result_changed
        && let Some((stage, msg)) = result_info
        && matches!(stage, "done" | "error")
        && let Some(mut loc) = local
    {
        if loc.oem_managed && matches!(loc.stage.as_str(), "pairing" | "confirm_passkey") {
            loc.stage = stage.to_owned();
            loc.passkey = None;
            loc.error = (stage == "error").then(|| msg.to_owned());
        }
        return Some(loc);
    }

    // Surface `BLUETOOTH_pairingPin` when OEM is actively in Pairing mode OR a brand-new PIN
    // arrived during our active local pairing (different from any stale pre-pair PIN).
    if (oem_pairing_active || (local_pairing_active && pin_changed))
        && let Some(pin) = oem_dvs.pairing_pin.clone()
    {
        let base = local.unwrap_or_else(|| BluetoothPairingPrompt {
            path: "tesla:pairing".into(),
            name: "正在配对的设备".into(),
            address: String::new(),
            passkey: None,
            stage: "confirm_passkey".into(),
            error: None,
            oem_managed: true,
        });
        return Some(BluetoothPairingPrompt {
            passkey: Some(pin),
            stage: "confirm_passkey".into(),
            error: None,
            oem_managed: true,
            ..base
        });
    }

    if oem_pairing_active {
        let base = local.unwrap_or_else(|| BluetoothPairingPrompt {
            path: "tesla:pairing".into(),
            name: "正在配对的设备".into(),
            address: String::new(),
            passkey: None,
            stage: "pairing".into(),
            error: None,
            oem_managed: true,
        });
        return Some(BluetoothPairingPrompt {
            stage: "pairing".into(),
            oem_managed: true,
            ..base
        });
    }

    local
}

#[cfg(target_os = "linux")]
async fn btd_call_str(conn: &zbus::Connection, method: &str, arg: &str) -> Result<(), String> {
    fast_dbus(conn.call_method(
        Some("com.tesla.BluetoothStack"),
        "/BluetoothStack",
        Some("com.tesla.BluetoothStack"),
        method,
        &(arg,),
    ))
    .await
    .map(|_| ())
}

#[cfg(target_os = "linux")]
async fn btd_get_str(conn: &zbus::Connection, method: &str, id: &str) -> Option<String> {
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        conn.call_method(
            Some("com.tesla.BluetoothStack"),
            "/BluetoothStack",
            Some("com.tesla.BluetoothStack"),
            method,
            &(id,),
        ),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize::<String>().ok()
}

#[cfg(target_os = "linux")]
async fn btd_get_bool(conn: &zbus::Connection, method: &str, id: &str) -> Option<bool> {
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        conn.call_method(
            Some("com.tesla.BluetoothStack"),
            "/BluetoothStack",
            Some("com.tesla.BluetoothStack"),
            method,
            &(id,),
        ),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize::<bool>().ok()
}

#[cfg(target_os = "linux")]
async fn query_btd_snapshot(conn: &zbus::Connection) -> BtdSnapshot {
    let Ok(reply) = fast_dbus(conn.call_method(
        Some("com.tesla.BluetoothStack"),
        "/BluetoothStack",
        Some("org.freedesktop.DBus.Properties"),
        "GetAll",
        &("com.tesla.BluetoothStack",),
    ))
    .await
    else {
        return BtdSnapshot::default();
    };
    let Ok(props) = reply.body().deserialize::<HashMap<String, zbus::OwnedVariant>>() else {
        return BtdSnapshot::default();
    };

    let mut snap = BtdSnapshot {
        adapter_name: prop_str(&props, "adapterName").filter(|s| !s.is_empty()),
        adapter_address: prop_str(&props, "adapterAddress").and_then(|s| normalize_bt_mac(&s)),
        adapter_discoverable: prop_bool(&props, "adapterDiscoverable").unwrap_or(false),
        connected_device_id: prop_str(&props, "connectedDeviceId").filter(|s| !s.is_empty()),
        devices: Vec::new(),
    };

    let ids = prop_str_list(&props, "deviceIds");
    let deadline = Instant::now() + Duration::from_millis(2500);
    for btd_id in ids.into_iter().take(32) {
        if Instant::now() >= deadline {
            break;
        }
        if btd_id.trim().is_empty() {
            continue;
        }
        // Pipeline all 6 per-device D-Bus queries in one concurrent RTT instead of 6 serial calls.
        let (raw_addr, name_opt, paired_opt, connected_opt, trusted_opt, type_opt) = tokio::join!(
            btd_get_str(conn, "deviceAddress", &btd_id),
            btd_get_str(conn, "deviceName", &btd_id),
            btd_get_bool(conn, "devicePaired", &btd_id),
            btd_get_bool(conn, "deviceConnected", &btd_id),
            btd_get_bool(conn, "deviceTrusted", &btd_id),
            btd_get_str(conn, "deviceType", &btd_id),
        );
        let Some(raw_addr) = raw_addr else {
            continue;
        };
        let Some(address) = normalize_bt_mac(&raw_addr) else {
            continue;
        };
        snap.devices.push(BtdDeviceInfo {
            btd_id,
            address: address.clone(),
            name: name_opt.unwrap_or(address),
            paired: paired_opt.unwrap_or(false),
            connected: connected_opt.unwrap_or(false),
            trusted: trusted_opt.unwrap_or(false),
            device_type: type_opt.unwrap_or_default(),
        });
    }
    snap
}

/// Strictly read-only BlueZ probe used when `bluez-*` is active underneath `QtCarBluetooth`:
/// enriches OEM devices with Wireless CarPlay UUID, battery percentage, RSSI, and adapter power state.
#[cfg(target_os = "linux")]
async fn read_only_bluez_enrichment(conn: &zbus::Connection, system_root: &Path) -> BluezEnrichSnapshot {
    if get_dbus_name_owner(conn, "org.bluez").await.is_none() {
        return BluezEnrichSnapshot::default();
    }
    let Ok(objs) = fetch_bluez_managed_objects(conn).await else {
        return BluezEnrichSnapshot::default();
    };

    let mut snap = BluezEnrichSnapshot::default();
    let mut battery_by_path: HashMap<String, u8> = HashMap::new();
    for (path, ifaces) in &objs {
        if let Some(bat) = ifaces.get("org.bluez.Battery1")
            && let Some(pct) = bat.get("Percentage").and_then(|v| u8::try_from(v).ok())
        {
            battery_by_path.insert(path.to_string(), pct.min(100));
        }
    }

    let preferred_adapter = front_adapter_path(system_root);
    let mut sorted_paths: Vec<_> = objs.keys().cloned().collect();
    sorted_paths.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    for path in &sorted_paths {
        let full_path = path.to_string();
        let Some(ad) = objs.get(path).and_then(|m| m.get("org.bluez.Adapter1")) else {
            continue;
        };
        if preferred_adapter.as_deref() == Some(full_path.as_str()) || snap.adapter_path.is_none() {
            snap.adapter_path = Some(full_path.clone());
            snap.adapter_mac = prop_str(ad, "Address").and_then(|s| normalize_bt_mac(&s));
            snap.adapter_name = prop_str(ad, "Alias").or_else(|| prop_str(ad, "Name"));
            snap.adapter_powered = prop_bool(ad, "Powered");
            if preferred_adapter.as_deref() == Some(full_path.as_str()) {
                break;
            }
        }
    }

    let adapter_prefix = snap.adapter_path.as_ref().map(|p| format!("{p}/"));
    for path in &sorted_paths {
        let full_path = path.to_string();
        if let Some(pref) = &adapter_prefix
            && !full_path.starts_with(pref.as_str())
        {
            continue;
        }
        let Some(dev) = objs.get(path).and_then(|m| m.get("org.bluez.Device1")) else {
            continue;
        };
        let Some(mac) = prop_str(dev, "Address").and_then(|s| normalize_bt_mac(&s)) else {
            continue;
        };
        let icon = prop_str(dev, "Icon");
        let device_class = prop_u32(dev, "Class");
        let uuids = prop_str_list(dev, "UUIDs");
        let supports_carplay = uuids.iter().any(|u| is_carplay_uuid(u));
        let is_phone = is_phone_device(device_class, icon.as_deref().unwrap_or("bluetooth"))
            || supports_carplay;
        let paired = prop_bool(dev, "Paired").unwrap_or(false);
        snap.devices.insert(
            mac,
            BluezEnrichDevice {
                icon,
                rssi: prop_i16(dev, "RSSI").map(i32::from),
                battery_percent: battery_by_path.get(&full_path).copied(),
                device_class,
                supports_carplay,
                is_phone,
                trusted: prop_bool(dev, "Trusted").unwrap_or(false),
                bonded: prop_bool(dev, "Bonded").unwrap_or(paired),
                blocked: prop_bool(dev, "Blocked").unwrap_or(false),
            },
        );
    }
    snap
}

#[cfg(any(target_os = "linux", test))]
fn is_qtcar_bluetooth_running(system_root: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(system_root.join("proc")) else {
        return false;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str() else { continue };
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let comm = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
        let comm = comm.trim();
        if comm == "QtCarBluetooth"
            || comm == "qtcar-bluetooth"
            || comm.starts_with("qtcar-bluetoot")
        {
            return true;
        }
        if let Ok(cmd) = std::fs::read(e.path().join("cmdline"))
            && (cmd.windows(b"QtCarBluetooth".len()).any(|w| w == b"QtCarBluetooth")
                || cmd.windows(b"qtcar-bluetooth".len()).any(|w| w == b"qtcar-bluetooth"))
        {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
async fn tesla_set_incoming_phone_mode(conn: &zbus::Connection, allow: bool) -> Result<(), String> {
    fast_dbus(conn.call_method(
        Some("com.tesla.BluetoothStack"),
        "/BluetoothStack",
        Some("com.tesla.BluetoothStack"),
        "setIncomingConnectionMode",
        &("phone", allow),
    ))
    .await
    .map(|_| ())
}

#[cfg(target_os = "linux")]
async fn get_dbus_bool_prop(
    conn: &zbus::Connection,
    path: &str,
    iface: &str,
    prop: &str,
) -> Option<bool> {
    let reply = fast_dbus(conn.call_method(
        Some("org.bluez"),
        path,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(iface, prop),
    ))
    .await
    .ok()?;
    reply
        .body()
        .deserialize::<zbus::OwnedVariant>()
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
}

#[cfg(target_os = "linux")]
async fn set_dbus_bool_prop(
    conn: &zbus::Connection,
    path: &str,
    iface: &str,
    prop: &str,
    val: bool,
) -> Result<(), String> {
    fast_dbus(conn.call_method(
        Some("org.bluez"),
        path,
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &(iface, prop, zbus::Variant::from(val)),
    ))
    .await
    .map(|_| ())
    .map_err(|e| format!("设置蓝牙属性 {prop} 失败：{e}"))
}

#[cfg(target_os = "linux")]
fn prop_str(props: &HashMap<String, zbus::OwnedVariant>, key: &str) -> Option<String> {
    props.get(key).and_then(|v| <&str>::try_from(v).ok()).map(str::to_owned)
}

#[cfg(target_os = "linux")]
fn prop_bool(props: &HashMap<String, zbus::OwnedVariant>, key: &str) -> Option<bool> {
    props.get(key).and_then(|v| bool::try_from(v).ok())
}

#[cfg(target_os = "linux")]
fn prop_u32(props: &HashMap<String, zbus::OwnedVariant>, key: &str) -> Option<u32> {
    props.get(key).and_then(|v| u32::try_from(v).ok())
}

#[cfg(target_os = "linux")]
fn prop_i16(props: &HashMap<String, zbus::OwnedVariant>, key: &str) -> Option<i16> {
    props.get(key).and_then(|v| i16::try_from(v).ok())
}

#[cfg(target_os = "linux")]
fn prop_str_list(props: &HashMap<String, zbus::OwnedVariant>, key: &str) -> Vec<String> {
    props
        .get(key)
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| Vec::<String>::try_from(v).ok())
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn is_mountpoint(target: &str) -> bool {
    std::fs::read_to_string("/proc/mounts")
        .map(|m| m.lines().any(|l| l.split_whitespace().nth(1) == Some(target)))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn run_quiet_cmd(bin: &str, args: &[&str]) -> bool {
    std::process::Command::new(bin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "linux")]
fn run_sv_cmd(args: &[&str]) -> bool {
    let bin = ["/sbin/sv", "/usr/bin/sv", "/bin/sv"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("sv");
    run_quiet_cmd(bin, args)
}

#[cfg(target_os = "linux")]
fn list_uart_hci_adapters() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/sys/class/bluetooth") else {
        return out;
    };
    for e in rd.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.starts_with("hci") {
            continue;
        }
        let target = std::fs::read_link(e.path())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        if target.contains("/virtual/") || target.contains("/usb") {
            continue;
        }
        out.push(name);
    }
    out.sort();
    out
}

/// Safely brings down and detaches UART `hci*` adapters WHILE `BMP-BT-REG-ON=1` (powered ON)
/// before cutting chip power, avoiding Linux 5.4 `hci_uart` D-state deadlocks.
#[cfg(target_os = "linux")]
fn safe_detach_uart_hci_while_powered() -> Result<(), String> {
    const AF_BLUETOOTH: libc::c_int = 31;
    const BTPROTO_HCI: libc::c_int = 1;
    const HCIDEVDOWN: libc::Ioctl = 0x4004_48CAu32 as libc::Ioctl;

    let _ = run_sv_cmd(&["stop", "qtcar-bluetooth"]);
    let _ = run_sv_cmd(&["force-stop", "btd", "obexd", "dbus-session-btd", "btd-helper", "bluetoothd"]);

    let uart_hcis = list_uart_hci_adapters();
    if uart_hcis.is_empty() {
        let _ = run_sv_cmd(&["force-stop", "btattach"]);
        return Ok(());
    }

    let gpio = ["/usr/bin/gpio", "/bin/gpio", "/sbin/gpio"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("gpio");
    let _ = run_quiet_cmd(gpio, &["BMP-BT-REG-ON", "1"]);

    let hs = unsafe { libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI) };
    if hs >= 0 {
        for name in &uart_hcis {
            if let Some(idx) = name.strip_prefix("hci").and_then(|s| s.parse::<libc::c_int>().ok()) {
                let _ = unsafe { libc::ioctl(hs, HCIDEVDOWN, idx) };
            }
        }
        unsafe { libc::close(hs) };
    }
    std::thread::sleep(Duration::from_millis(250));
    let _ = run_sv_cmd(&["force-stop", "btattach"]);

    for _ in 0..24 {
        if list_uart_hci_adapters().is_empty() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err("内核蓝牙驱动 hci0 未能安全卸载，请重启车机屏幕后重试".to_owned())
}

#[cfg(any(target_os = "linux", test))]
fn parse_mountinfo_has_deleted_mount(mountinfo: &str, target: &str) -> bool {
    mountinfo.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let root = fields.nth(3);
        let mount_point = fields.next();
        mount_point == Some(target) && root.is_some_and(|r| r.contains("(deleted)"))
    })
}

#[cfg(target_os = "linux")]
fn is_deleted_bind_mount(target: &str) -> bool {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|s| parse_mountinfo_has_deleted_mount(&s, target))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn run_quiet_cmd_timeout(bin: &str, args: &[&str], timeout: Duration) -> bool {
    let Ok(mut child) = std::process::Command::new(bin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return status.success();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

#[cfg(target_os = "linux")]
fn power_on_bluez_controller_cli() {
    let bin = ["/usr/bin/bluetoothctl", "/bin/bluetoothctl"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("bluetoothctl");
    let _ = run_quiet_cmd_timeout(bin, &["power", "on"], Duration::from_secs(5));
}

/// Unmounts any legacy `/usr/bin/bt-power-mcu` bind-mount and deletes its stale tmpfs staging files.
///
/// Tesla enforces an AppArmor profile on `/usr/bin/bt-power` that denies `open`/`exec` whenever
/// `/usr/bin/bt-power-mcu` is bind-mounted from tmpfs (especially once the staging inode is rotated),
/// breaking `bt-power cycle` after sleep/wake and stranding `hci0` in `Powered: no / off-enabling`.
/// Never bind-mount `/usr/bin/bt-power-mcu`; clean up any leftover mount from older versions instead.
pub fn cleanup_legacy_bt_power_mcu_bind(run_root: &Path) {
    #[cfg(not(target_os = "linux"))]
    let _ = run_root;
    #[cfg(target_os = "linux")]
    {
        for _ in 0..5 {
            if !is_mountpoint("/usr/bin/bt-power-mcu") {
                break;
            }
            let _ = run_quiet_cmd("/bin/umount", &["-l", "/usr/bin/bt-power-mcu"])
                || run_quiet_cmd("umount", &["-l", "/usr/bin/bt-power-mcu"]);
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_file(run_root.join("bt-power-mcu-bluez"));
        let _ = std::fs::remove_file("/run/evui-tesla/bt-power-mcu-bluez");
    }
}

/// Safely hardware-resets a wedged QCA/BCM UART BlueZ controller (`Powered: no / off-enabling`)
/// without tripping `hci_uart` D-state deadlocks or Tesla's `/usr/bin/bt-power` AppArmor profile.
#[cfg(target_os = "linux")]
fn recover_wedged_bluez_controller(run_root: &Path) -> Result<String, String> {
    safe_detach_uart_hci_while_powered()?;
    cleanup_legacy_bt_power_mcu_bind(run_root);

    let gpio = ["/usr/bin/gpio", "/bin/gpio", "/sbin/gpio"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("gpio");
    let _ = run_quiet_cmd(gpio, &["BMP-BT-REG-ON", "0"]);
    std::thread::sleep(Duration::from_secs(2));
    let _ = run_quiet_cmd(gpio, &["BMP-BT-REG-ON", "1"]);
    std::thread::sleep(Duration::from_secs(1));

    let _ = run_sv_cmd(&["start", "btattach"]);
    let mut found_hci: Option<String> = None;
    for _ in 0..60 {
        if let Some(first) = list_uart_hci_adapters().into_iter().next() {
            found_hci = Some(first);
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let Some(hci_name) = found_hci else {
        return Err("蓝牙芯片复位后未检测到 hci0 控制器，请尝试长按方向盘双滚轮重启车机".to_owned());
    };
    let _ = std::fs::create_dir_all("/var/run/btd");
    let _ = std::fs::write("/var/run/btd/bt-front", format!("{hci_name}\n"));
    let _ = run_quiet_cmd("/bin/chown", &["bt:bt", "/var/run/btd/bt-front"]);

    let _ = run_sv_cmd(&["start", "bluetoothd"]);
    std::thread::sleep(Duration::from_secs(2));
    power_on_bluez_controller_cli();
    std::thread::sleep(Duration::from_secs(1));
    let _ = run_sv_cmd(&["up", "dbus-session-btd", "btd-helper", "obexd", "btd"]);
    std::thread::sleep(Duration::from_secs(1));
    let _ = run_sv_cmd(&["start", "qtcar-bluetooth"]);
    Ok(format!("已重置蓝牙芯片并恢复开启车机蓝牙（{hci_name}）"))
}

#[cfg(target_os = "linux")]
fn enable_native_bluez_ram_bind(run_root: &Path) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;

    safe_detach_uart_hci_while_powered()?;
    cleanup_legacy_bt_power_mcu_bind(run_root);
    let _ = std::fs::create_dir_all(run_root);
    let stage_type = run_root.join("bt-type-bluez");
    let script = concat!(
        "#!/bin/sh\n",
        "if [ -f /usr/bin/is-tcu-available ] && is-tcu-available; then\n",
        "    MODEM_TYPE=$(modem-type)\n",
        "    case \"$MODEM_TYPE\" in\n",
        "        tcu) echo bluez-tcu ;;\n",
        "        *)   echo qca-\"$MODEM_TYPE\" ;;\n",
        "    esac\n",
        "else\n",
        "    if [ -d /sys/bus/platform/devices/BTQC6595:00 ]; then\n",
        "        echo bluez-qca\n",
        "    else\n",
        "        echo bluez-bcm\n",
        "    fi\n",
        "fi\n"
    );
    if is_deleted_bind_mount("/usr/bin/bt-type") {
        let _ = run_quiet_cmd("/bin/umount", &["-l", "/usr/bin/bt-type"])
            || run_quiet_cmd("umount", &["-l", "/usr/bin/bt-type"]);
    }
    if !is_mountpoint("/usr/bin/bt-type") {
        std::fs::write(&stage_type, script).map_err(|e| format!("write {}: {e}", stage_type.display()))?;
        std::fs::set_permissions(&stage_type, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod {}: {e}", stage_type.display()))?;
        let stage_str = stage_type.to_str().ok_or_else(|| "invalid run_root path".to_owned())?;
        if !run_quiet_cmd("/bin/mount", &["--bind", stage_str, "/usr/bin/bt-type"])
            && !run_quiet_cmd("mount", &["--bind", stage_str, "/usr/bin/bt-type"])
        {
            let _ = restore_stock_bt_ram_unbind(run_root);
            return Err("内存挂载 /usr/bin/bt-type 失败（已恢复原厂蓝牙）".to_owned());
        }
    }
    let _ = std::fs::remove_file("/var/run/btd/bt-front");

    let _ = run_quiet_cmd("/usr/bin/bt-power", &["cycle"]);

    let mut found_hci: Option<String> = None;
    for step in 0..60 {
        let list = list_uart_hci_adapters();
        if let Some(first) = list.into_iter().next() {
            found_hci = Some(first.clone());
            let front_ok = std::fs::read_to_string("/var/run/btd/bt-front").is_ok_and(|s| !s.trim().is_empty());
            if front_ok {
                break;
            }
            if step >= 12 {
                let _ = std::fs::create_dir_all("/var/run/btd");
                let _ = std::fs::write("/var/run/btd/bt-front", format!("{first}\n"));
                let _ = run_quiet_cmd("/bin/chown", &["bt:bt", "/var/run/btd/bt-front"]);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    let Some(hci_name) = found_hci else {
        let _ = restore_stock_bt_ram_unbind(run_root);
        return Err("原车蓝牙芯片未能在 15 秒内切换至 BlueZ HCI（已自动回滚原厂蓝牙）".to_owned());
    };

    std::thread::sleep(Duration::from_millis(2200));
    let _ = run_sv_cmd(&["start", "bluetoothd"]);
    std::thread::sleep(Duration::from_secs(2));
    power_on_bluez_controller_cli();
    let _ = run_sv_cmd(&["up", "dbus-session-btd", "btd-helper", "obexd", "btd"]);
    let _ = run_sv_cmd(&["start", "qtcar-bluetooth"]);
    Ok(format!("已切换至特斯拉内置兼容蓝牙（{} / {hci_name}）", read_bt_type(Path::new("/"))))
}

#[cfg(target_os = "linux")]
fn restore_stock_bt_ram_unbind(run_root: &Path) -> Result<String, String> {
    let detach_res = safe_detach_uart_hci_while_powered();
    for target in ["/usr/bin/bt-power-mcu", "/usr/bin/bt-type"] {
        for _ in 0..5 {
            if !is_mountpoint(target) {
                break;
            }
            let _ = run_quiet_cmd("/bin/umount", &["-l", target]) || run_quiet_cmd("umount", &["-l", target]);
            std::thread::sleep(Duration::from_millis(120));
        }
    }
    let _ = std::fs::remove_file("/var/run/btd/bt-front");
    let _ = std::fs::remove_file(run_root.join("bt-type-bluez"));
    let _ = std::fs::remove_file(run_root.join("bt-power-mcu-bluez"));
    let _ = std::fs::remove_file("/run/evui-tesla/bt-type-bluez");
    let _ = std::fs::remove_file("/run/evui-tesla/bt-power-mcu-bluez");
    if detach_res.is_ok() {
        let _ = run_quiet_cmd("/usr/bin/bt-power", &["cycle"]);
        let _ = run_sv_cmd(&["up", "dbus-session-btd", "btd-helper", "obexd", "btd"]);
        let _ = run_sv_cmd(&["start", "qtcar-bluetooth"]);
    }
    detach_res?;
    Ok(format!("已恢复特斯拉原厂蓝牙（{}）", read_bt_type(Path::new("/"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_adapter_and_qtcar_coexistence_probes_work() {
        let root = std::env::temp_dir().join(format!("evui-bt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("var/run/btd")).unwrap();
        std::fs::create_dir_all(root.join("proc/4321")).unwrap();
        assert_eq!(front_adapter_path(&root), None);
        assert!(!is_qtcar_bluetooth_running(&root));

        std::fs::write(root.join("var/run/btd/bt-front"), "hci1\n").unwrap();
        assert_eq!(front_adapter_path(&root).as_deref(), Some("/org/bluez/hci1"));
        std::fs::write(root.join("var/run/btd/bt-front"), "qca\n").unwrap();
        assert_eq!(front_adapter_path(&root), None);

        std::fs::write(root.join("proc/4321/comm"), "qtcar-bluetooth\n").unwrap();
        assert!(is_qtcar_bluetooth_running(&root));
        std::fs::write(root.join("proc/4321/comm"), "QtCarBluetooth\n").unwrap();
        assert!(is_qtcar_bluetooth_running(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn oem_dv_parsers_handle_paired_lists_commas_pins_and_results() {
        assert_eq!(
            normalize_bt_mac("tesla:aa:bb:cc:dd:ee:ff").as_deref(),
            Some("AA:BB:CC:DD:EE:FF")
        );
        assert_eq!(
            normalize_bt_mac("/org/bluez/hci0/dev_11_22_33_44_55_66").as_deref(),
            Some("11:22:33:44:55:66")
        );
        assert_eq!(normalize_bt_mac("00:00:00:00:00:00"), None);

        let raw = "1|AA:BB:CC:DD:EE:01|iPhone 13,2|11:22:33:44:55:66|John, Jr.'s Pixel,3|AB:CD:EF:01:23:45|Work Phone,";
        let entries = parse_paired_device_info_string(raw);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0], OemPairedEntry { p_id: 1, address: "AA:BB:CC:DD:EE:01".into(), name: "iPhone 13".into() });
        assert_eq!(entries[1], OemPairedEntry { p_id: 2, address: "11:22:33:44:55:66".into(), name: "John, Jr.'s Pixel".into() });
        assert_eq!(entries[2], OemPairedEntry { p_id: 3, address: "AB:CD:EF:01:23:45".into(), name: "Work Phone".into() });

        let hids = parse_mac_list("AA:BB:CC:DD:EE:02, 11:22:33:44:55:77");
        assert!(hids.contains("AA:BB:CC:DD:EE:02"));
        assert!(hids.contains("11:22:33:44:55:77"));

        assert_eq!(parse_pairing_pin("482917").as_deref(), Some("482917"));
        assert_eq!(parse_pairing_pin("000000"), None);
        assert_eq!(parse_pairing_pin("<invalid>"), None);

        assert_eq!(friendly_pairing_result("InProgress").map(|x| x.0), Some("pairing"));
        assert_eq!(friendly_pairing_result("Success").map(|x| x.0), Some("done"));
        assert_eq!(friendly_pairing_result("WrongPasskey").map(|x| x.0), Some("error"));
        assert_eq!(friendly_pairing_result("RemoteRejected").map(|x| x.0), Some("error"));
    }

    #[test]
    fn merge_oem_devices_combines_dvs_btd_and_readonly_bluez_cleanly() {
        let mut map = BTreeMap::new();
        map.insert("BLUETOOTH_enabled".into(), "true".into());
        map.insert("BLUETOOTH_managerState".into(), "On".into());
        map.insert("BLUETOOTH_serviceState".into(), "Initialized".into());
        map.insert(
            "BLUETOOTH_pairedDeviceInfoString".into(),
            "1|AA:BB:CC:DD:EE:01|iPhone 13,2|AA:BB:CC:DD:EE:02|Mate 70,".into(),
        );
        map.insert("BLUETOOTH_connectedDeviceAddr".into(), "AA:BB:CC:DD:EE:01".into());
        map.insert("BLUETOOTH_connectingDeviceAddr".into(), "AA:BB:CC:DD:EE:02".into());
        map.insert("BLUETOOTH_priorityDeviceAddress".into(), "AA:BB:CC:DD:EE:01".into());
        map.insert("BLUETOOTH_serviceMode".into(), "Pairing".into());
        map.insert("BLUETOOTH_pairingPin".into(), "619420".into());
        let dvs = OemBluetoothDvs::from_map(&map);

        let btd = BtdSnapshot {
            adapter_name: Some("Model Y".into()),
            adapter_address: Some("58:55:CA:00:00:01".into()),
            adapter_discoverable: true,
            connected_device_id: Some("dev-1".into()),
            devices: vec![
                BtdDeviceInfo {
                    btd_id: "dev-1".into(),
                    address: "AA:BB:CC:DD:EE:01".into(),
                    name: "iPhone 13".into(),
                    paired: true,
                    connected: true,
                    trusted: true,
                    device_type: "phone".into(),
                },
                BtdDeviceInfo {
                    btd_id: "dev-nearby".into(),
                    address: "AA:BB:CC:DD:EE:09".into(),
                    name: "iPhone 17".into(),
                    paired: false,
                    connected: false,
                    trusted: false,
                    device_type: "phone".into(),
                },
                BtdDeviceInfo {
                    btd_id: "dev-tesla".into(),
                    address: "AA:BB:CC:DD:EE:99".into(),
                    name: "Tesla Model 3".into(),
                    paired: false,
                    connected: false,
                    trusted: false,
                    device_type: "unknown".into(),
                },
            ],
        };

        let mut bz = HashMap::new();
        bz.insert(
            "AA:BB:CC:DD:EE:01".into(),
            BluezEnrichDevice {
                supports_carplay: true,
                is_phone: true,
                battery_percent: Some(88),
                rssi: Some(-42),
                ..Default::default()
            },
        );

        let (devs, meta) = merge_oem_devices(&dvs, &btd, &bz);
        // Nearby Tesla Model 3 filtered out just like PairManager::updateDevice.
        assert_eq!(devs.len(), 3);
        assert_eq!(devs[0].address, "AA:BB:CC:DD:EE:01");
        assert!(devs[0].connected && devs[0].priority && devs[0].supports_carplay);
        assert_eq!(devs[0].oem_id, Some(1));
        assert_eq!(devs[0].battery_percent, Some(88));
        assert_eq!(devs[1].address, "AA:BB:CC:DD:EE:02");
        assert!(devs[1].connecting && devs[1].paired);
        assert_eq!(devs[1].oem_id, Some(2));
        assert_eq!(devs[2].address, "AA:BB:CC:DD:EE:09");
        assert!(!devs[2].paired && devs[2].is_phone);
        assert_eq!(meta.get("AA:BB:CC:DD:EE:09").and_then(|m| m.btd_id.as_deref()), Some("dev-nearby"));

        let prompt = synthesize_oem_pairing_prompt(&dvs, None, None, None).unwrap();
        assert_eq!(prompt.stage, "confirm_passkey");
        assert_eq!(prompt.passkey.as_deref(), Some("619420"));
        assert!(prompt.oem_managed);

        // Stale PIN left behind after pairing finished (`serviceMode = Connecting`, `pairingResults = Success`)
        // must NOT resurrect a phantom confirmation banner!
        let mut stale_map = map.clone();
        stale_map.insert("BLUETOOTH_serviceMode".into(), "Connecting".into());
        stale_map.insert("BLUETOOTH_pairingResults".into(), "Success".into());
        let stale_dvs = OemBluetoothDvs::from_map(&stale_map);
        assert!(synthesize_oem_pairing_prompt(&stale_dvs, None, None, None).is_none());

        // When a brand-new local OEM pairing starts while old `BLUETOOTH_pairingResults = "Success"`
        // and old `BLUETOOTH_pairingPin = "619420"` are still cached (baseline matches), we MUST keep
        // `stage: "pairing"` with no stale PIN and NOT prematurely jump to `"done"`.
        let starting_local = BluetoothPairingPrompt {
            path: "tesla:AA:BB:CC:DD:EE:09".into(),
            name: "iPhone 17".into(),
            address: "AA:BB:CC:DD:EE:09".into(),
            passkey: None,
            stage: "pairing".into(),
            error: None,
            oem_managed: true,
        };
        let keep_waiting = synthesize_oem_pairing_prompt(
            &stale_dvs,
            Some(starting_local.clone()),
            Some("619420"),
            Some("Success"),
        )
        .unwrap();
        assert_eq!(keep_waiting.stage, "pairing");
        assert!(keep_waiting.passkey.is_none());

        // As soon as `btd` emits a fresh 6-digit PIN (different from baseline `"619420"`), surface it
        // immediately even if `BLUETOOTH_serviceMode` is still `"Connecting"`.
        let mut fresh_pin_map = stale_map.clone();
        fresh_pin_map.insert("BLUETOOTH_pairingPin".into(), "739204".into());
        let fresh_pin_dvs = OemBluetoothDvs::from_map(&fresh_pin_map);
        let got_pin = synthesize_oem_pairing_prompt(
            &fresh_pin_dvs,
            Some(starting_local),
            Some("619420"),
            Some("Success"),
        )
        .unwrap();
        assert_eq!(got_pin.stage, "confirm_passkey");
        assert_eq!(got_pin.passkey.as_deref(), Some("739204"));

        // Fresh OEM `"RemoteRejected"` (changed from baseline `"Success"`) transitions cleanly to `"error"`.
        let mut rej_map = fresh_pin_map;
        rej_map.insert("BLUETOOTH_pairingResults".into(), "RemoteRejected".into());
        let rej_dvs = OemBluetoothDvs::from_map(&rej_map);
        let terminal = synthesize_oem_pairing_prompt(
            &rej_dvs,
            Some(got_pin),
            Some("619420"),
            Some("Success"),
        )
        .unwrap();
        assert_eq!(terminal.stage, "error");
        assert!(terminal.passkey.is_none());
        assert!(terminal.error.as_deref().is_some_and(|e| e.contains("配对")));
    }

    #[tokio::test]
    async fn qtcar_http_rpc_matches_tesla_service_protocol_http_wire_format() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let cap_srv = captured.clone();

        let srv = tokio::spawn(async move {
            for idx in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                cap_srv.lock().unwrap().push(req);
                match idx {
                    2 => {
                        let resp = "HTTP/1.1 555 400:InvalidArg:Device not found\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
                        sock.write_all(resp.as_bytes()).await.unwrap();
                    }
                    3 => {
                        // Response without Content-Length sent in two TCP writes before EOF.
                        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\n").await.unwrap();
                        sock.flush().await.unwrap();
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        sock.write_all(b"eof-payload-ok").await.unwrap();
                        let _ = sock.shutdown().await;
                    }
                    _ => {
                        let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
                        sock.write_all(resp.as_bytes()).await.unwrap();
                    }
                }
            }
        });

        let r1 = qtcar_bt_rpc_addr(addr, "turnOnBluetooth", &[]).await.unwrap();
        assert_eq!(r1, "{}");

        let r2 = qtcar_bt_rpc_addr(addr, "forgetDeviceByAddr", &[("id", "AA:BB:CC:DD:EE:FF")])
            .await
            .unwrap();
        assert_eq!(r2, "{}");

        let r3 = qtcar_bt_rpc_addr(addr, "connectDevice", &[("pId", "99")]).await;
        assert!(r3.unwrap_err().contains("Device not found"));

        let r4 = qtcar_bt_rpc_addr(addr, "ServiceStatus", &[]).await.unwrap();
        assert_eq!(r4, "eof-payload-ok");

        srv.await.unwrap();
        let reqs = captured.lock().unwrap();
        assert!(reqs[0].starts_with("GET /turnOnBluetooth HTTP/1.1\r\n"));
        assert!(reqs[1].starts_with("POST /forgetDeviceByAddr HTTP/1.1\r\n"));
        assert!(reqs[1].contains("Content-Type: application/x-www-form-urlencoded\r\n"));
        assert!(reqs[1].ends_with("\r\n\r\nid=AA%3ABB%3ACC%3ADD%3AEE%3AFF"));
        assert!(reqs[2].ends_with("\r\n\r\npId=99"));
        assert!(reqs[3].starts_with("GET /ServiceStatus HTTP/1.1\r\n"));
    }

    #[test]
    fn deleted_bind_mount_detector_parses_proc_mountinfo() {
        let sample = "\
64 24 0:21 /evui-tesla/bt-type-bluez /usr/bin/bt-type rw,nosuid,nodev,relatime - tmpfs tmpfs rw,mode=755
65 24 0:21 /evui-tesla/bt-power-mcu-bluez\\040(deleted) /usr/bin/bt-power-mcu rw,nosuid,nodev,relatime - tmpfs tmpfs rw,mode=755
";
        assert!(!parse_mountinfo_has_deleted_mount(sample, "/usr/bin/bt-type"));
        assert!(parse_mountinfo_has_deleted_mount(sample, "/usr/bin/bt-power-mcu"));
        assert!(!parse_mountinfo_has_deleted_mount(sample, "/usr/bin/bt-reset"));
    }

    #[test]
    fn allowed_service_uuids_cover_carplay_audio_and_hid() {
        assert!(is_allowed_service_uuid("00000000-DECA-FADE-DECA-DEAFDECACAFF"));
        assert!(is_allowed_service_uuid("2d8d2466-e14d-451c-88bc-7301abea291a"));
        assert!(is_allowed_service_uuid("0000111e-0000-1000-8000-00805f9b34fb"));
        assert!(is_allowed_service_uuid("00001124-0000-1000-8000-00805f9b34fb"));
        // Unrelated OBEX FTP / raw SPP profiles remain rejected.
        assert!(!is_allowed_service_uuid("00001106-0000-1000-8000-00805f9b34fb"));
        assert!(!is_allowed_service_uuid("00001101-0000-1000-8000-00805f9b34fb"));
    }

    #[tokio::test]
    async fn passkey_confirmation_state_machine_accepts_rejects_and_preserves_timeout() {
        let mgr = BluetoothManager::new();
        assert!(mgr.confirm_passkey(true).await.is_err());

        // Simulate a pending confirmation waiting on a oneshot receiver.
        let path = "/org/bluez/hci0/dev_11_22_33_44_55_66";
        let (tx, rx) = oneshot::channel::<bool>();
        {
            let mut g = mgr.state.lock().unwrap();
            g.pending_confirm = Some(tx);
            g.set_pairing(Some(BluetoothPairingPrompt {
                path: path.into(),
                name: "iPhone 17".into(),
                address: "11:22:33:44:55:66".into(),
                passkey: Some("123456".into()),
                stage: "confirm_passkey".into(),
                error: None,
                oem_managed: false,
            }));
        }
        let msg = mgr.confirm_passkey(true).await.unwrap();
        assert!(msg.contains("iPhone 17"));
        assert!(rx.await.unwrap());
        assert_eq!(mgr.state.lock().unwrap().pairing.as_ref().unwrap().stage, "trusting");

        // Owner reject clears banner and suppresses subsequent `Pair()` AuthenticationRejected error.
        let (tx2, rx2) = oneshot::channel::<bool>();
        {
            let mut g = mgr.state.lock().unwrap();
            g.pending_confirm = Some(tx2);
            g.set_pairing(Some(BluetoothPairingPrompt {
                path: path.into(),
                name: "Unknown Phone".into(),
                address: "11:22:33:44:55:66".into(),
                passkey: Some("654321".into()),
                stage: "confirm_passkey".into(),
                error: None,
                oem_managed: false,
            }));
        }
        let msg2 = mgr.confirm_passkey(false).await.unwrap();
        assert!(msg2.contains("拒绝"));
        assert!(!rx2.await.unwrap());
        mgr.state
            .lock()
            .unwrap()
            .handle_pair_error(path.into(), "Unknown Phone".into(), "11:22:33:44:55:66".into(), "配对被拒绝".into());
        assert!(mgr.state.lock().unwrap().pairing.is_none());

        // Agent 35 s timeout banner is preserved when `Pair()` subsequently returns an error.
        {
            let mut g = mgr.state.lock().unwrap();
            g.agent_outcome = Some((path.into(), AgentOutcome::TimedOut));
            g.set_pairing(Some(BluetoothPairingPrompt {
                path: path.into(),
                name: "iPhone 17".into(),
                address: "11:22:33:44:55:66".into(),
                passkey: None,
                stage: "error".into(),
                error: Some("确认超时（35 秒），请重新点击配对".into()),
                oem_managed: false,
            }));
            g.handle_pair_error(path.into(), "iPhone 17".into(), "11:22:33:44:55:66".into(), "配对失败".into());
            assert_eq!(
                g.pairing.as_ref().and_then(|p| p.error.as_deref()),
                Some("确认超时（35 秒），请重新点击配对")
            );
        }
    }
}
