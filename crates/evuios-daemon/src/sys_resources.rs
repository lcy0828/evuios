//! Real-car system resource management: Wi-Fi (ConnMan + `iw` + DFS diagnostics),
//! Bluetooth (BlueZ + Tesla proprietary `btd` safe dual-stack handling), Audio (PipeWire/Media),
//! network interfaces, backlight, USB peripherals, and process/load telemetry.
//!
//! All external binaries and `/sys`/`/proc` paths are resolved under `system_root` so every parser
//! and control path is deterministic, sandbox-safe, and unit-testable without root or car hardware.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::car_system::EvuiHotspotState;

// ---------------------------------------------------------------------------
// Data models
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiHotspotAdvice {
    /// One of `"ok"`, `"degraded_24g_dfs"`, `"blocked_dfs"`, `"wifi_off"`, `"unsupported_tcu"`, `"unavailable"`.
    pub code: String,
    pub title: String,
    pub detail: String,
    pub can_disconnect_for_5g: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub service_id: String,
    pub ssid: String,
    pub security: String,
    pub strength: u8,
    pub state: String,
    pub favorite: bool,
    pub connected: bool,
    pub frequency_mhz: u32,
    pub channel: u8,
    pub band: String,
    pub is_dfs: bool,
    pub hotspot_friendly: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiStatus {
    pub available: bool,
    pub simulated: bool,
    pub powered: bool,
    pub connected: bool,
    pub tcu_isolated: bool,
    pub concurrent_channels: u32,
    pub current_service_id: Option<String>,
    pub ssid: Option<String>,
    pub bssid: Option<String>,
    pub ipv4: Option<String>,
    pub frequency_mhz: u32,
    pub channel: u8,
    pub band: String,
    pub signal_dbm: Option<i32>,
    pub is_dfs: bool,
    pub hotspot_advice: WifiHotspotAdvice,
    pub networks: Vec<WifiNetwork>,
}

fn default_true() -> bool {
    true
}

/// Apple iAP2 & Wireless CarPlay Bluetooth service UUIDs used to identify CarPlay-capable iPhones.
pub(crate) const APPLE_IAP2_UUIDS: &[&str] = &[
    "00000000-deca-fade-deca-deafdecacaff",
    "00000000-deca-fade-deca-deafdecacafe",
    "2d8d2466-e14d-451c-88bc-7301abea291a",
];

pub(crate) fn is_phone_device(device_class: Option<u32>, icon: &str) -> bool {
    if icon.eq_ignore_ascii_case("phone") {
        return true;
    }
    // Bluetooth Class of Device: bits 12..=8 are Major Device Class; 0x02 == Phone.
    device_class.is_some_and(|cod| ((cod >> 8) & 0x1f) == 0x02)
}

pub(crate) fn is_carplay_uuid(uuid: &str) -> bool {
    APPLE_IAP2_UUIDS.iter().any(|u| u.eq_ignore_ascii_case(uuid))
}

pub(crate) fn device_mac_tail(address: &str) -> String {
    let trimmed = address.trim();
    if trimmed.len() >= 5 {
        trimmed[trimmed.len() - 5..].to_ascii_uppercase()
    } else {
        trimmed.to_ascii_uppercase()
    }
}

pub(crate) fn is_nameless_address_alias(name: &str, address: &str) -> bool {
    let n = name.trim();
    if n.is_empty() {
        return true;
    }
    let norm_n: String = n.chars().filter(|c| c.is_ascii_hexdigit()).map(|c| c.to_ascii_uppercase()).collect();
    let norm_a: String = address.chars().filter(|c| c.is_ascii_hexdigit()).map(|c| c.to_ascii_uppercase()).collect();
    !norm_a.is_empty() && norm_n == norm_a
}

pub(crate) fn sort_bluetooth_devices(devices: &mut [BluetoothDevice]) {
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.connecting.cmp(&a.connecting))
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| b.is_phone.cmp(&a.is_phone))
            .then_with(|| b.supports_carplay.cmp(&a.supports_carplay))
            .then_with(|| b.rssi.unwrap_or(i32::MIN).cmp(&a.rssi.unwrap_or(i32::MIN)))
            .then_with(|| a.name.cmp(&b.name))
    });
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothDevice {
    pub path: String,
    pub address: String,
    pub name: String,
    pub icon: String,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub rssi: Option<i32>,
    pub battery_percent: Option<u8>,
    #[serde(default)]
    pub device_class: Option<u32>,
    #[serde(default)]
    pub is_phone: bool,
    #[serde(default)]
    pub bonded: bool,
    #[serde(default)]
    pub blocked: bool,
    #[serde(default)]
    pub supports_carplay: bool,
    #[serde(default)]
    pub mac_tail: String,
    /// Tesla OEM paired device ID (`pId`) or 1-based inquiry device ID when proxied via `QtCarBluetooth`.
    #[serde(default)]
    pub oem_id: Option<i32>,
    /// Tesla OEM device type (`"phone"`, `"hid"`, `"av"`, or `""`).
    #[serde(default)]
    pub device_type: String,
    /// True while Tesla's native Bluetooth manager is actively connecting to this device.
    #[serde(default)]
    pub connecting: bool,
    /// True when this device is Tesla's priority paired device (`BLUETOOTH_priorityDeviceAddress`).
    #[serde(default)]
    pub priority: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothPairingPrompt {
    pub path: String,
    pub name: String,
    pub address: String,
    /// 6-digit passkey shown on both phone & car screen when `stage == "confirm_passkey"`.
    pub passkey: Option<String>,
    /// `"pairing"` | `"confirm_passkey"` | `"trusting"` | `"done"` | `"error"`
    pub stage: String,
    pub error: Option<String>,
    /// True when pairing is driven by Tesla's native `QtCarBluetooth`/`btd` stack (where `btd`
    /// handles SSP confirmation automatically and the owner confirms on their phone or cancels here).
    #[serde(default)]
    pub oem_managed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothStatus {
    pub available: bool,
    pub simulated: bool,
    /// `"tesla_oem"`, `"bluez"`, `"tesla_btd"`, or `"unavailable"`.
    pub stack: String,
    pub bt_type: String,
    pub controllable: bool,
    pub powered: bool,
    pub discoverable: bool,
    pub discovering: bool,
    /// Remaining seconds before active scan automatically stops (0 when not scanning).
    #[serde(default)]
    pub scan_remaining_s: u16,
    /// Whether scanning & pairing new devices is permitted right now (requires Park gear).
    #[serde(default = "default_true")]
    pub can_scan: bool,
    #[serde(default)]
    pub scan_blocked_reason: Option<String>,
    /// True when Tesla's `com.tesla.BluetoothStack` coexists on the same adapter.
    #[serde(default)]
    pub native_stack_coexist: bool,
    /// True when EvuiOS can switch between Tesla's stock `qca`/`qca-tcu` stack and native BlueZ in RAM.
    #[serde(default)]
    pub can_switch_bluez: bool,
    /// True when `/usr/bin/bt-type` is currently RAM bind-mounted to native BlueZ.
    #[serde(default)]
    pub bt_overridden: bool,
    /// True when one-click hardware controller recovery is available (e.g. wedged UART `hci0`).
    #[serde(default)]
    pub can_recover: bool,
    pub adapter_path: Option<String>,
    pub adapter_name: Option<String>,
    pub adapter_mac: Option<String>,
    pub hci_adapters: Vec<String>,
    pub car_a2dp_state: Option<String>,
    pub car_a2dp_device: Option<String>,
    #[serde(default)]
    pub car_hfp_state: Option<String>,
    #[serde(default)]
    pub oem_service_state: Option<String>,
    #[serde(default)]
    pub oem_manager_state: Option<String>,
    pub notice: String,
    #[serde(default)]
    pub pairing: Option<BluetoothPairingPrompt>,
    pub devices: Vec<BluetoothDevice>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStatus {
    pub pipewire_running: bool,
    pub controllable: bool,
    pub volume_percent: Option<u8>,
    pub muted: bool,
    pub car_media_source: Option<String>,
    pub car_playback_state: Option<String>,
    pub car_volume_raw: Option<String>,
    pub notice: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetInterfaceInfo {
    pub name: String,
    pub role: String,
    pub state: String,
    pub ipv4: Option<String>,
    pub mac: Option<String>,
    pub mtu: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklightInfo {
    pub available: bool,
    pub percent: Option<u8>,
    pub display_on: Option<bool>,
    pub day_mode: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDeviceInfo {
    pub bus_id: String,
    pub vendor_id: String,
    pub product_id: String,
    pub manufacturer: String,
    pub product: String,
    pub speed_mbps: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceProcInfo {
    pub name: String,
    pub pid: i32,
    pub rss_mb: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemResourcesSnapshot {
    pub simulated: bool,
    pub load_avg: [f64; 3],
    pub audio: AudioStatus,
    pub interfaces: Vec<NetInterfaceInfo>,
    pub backlight: BacklightInfo,
    pub usb_devices: Vec<UsbDeviceInfo>,
    pub processes: Vec<ServiceProcInfo>,
}

// ---------------------------------------------------------------------------
// Interactive simulator state (dev / macOS preview only)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct SimResources {
    pub wifi: WifiStatus,
    pub bluetooth: BluetoothStatus,
    pub bt_scan_deadline: Option<std::time::Instant>,
    pub audio: AudioStatus,
}

impl Default for SimResources {
    fn default() -> Self {
        let mut wifi = WifiStatus {
            available: true,
            simulated: true,
            powered: true,
            connected: true,
            tcu_isolated: false,
            concurrent_channels: 2,
            current_service_id: Some("wifi_sim_home_dfs_psk".into()),
            ssid: Some("Home-5G-DFS".into()),
            bssid: Some("dc:fe:18:22:33:44".into()),
            ipv4: Some("192.0.2.108".into()),
            frequency_mhz: 5260,
            channel: 52,
            band: "5 GHz".into(),
            signal_dbm: Some(-54),
            is_dfs: true,
            hotspot_advice: WifiHotspotAdvice::default(),
            networks: vec![
                WifiNetwork {
                    service_id: "wifi_sim_home_dfs_psk".into(),
                    ssid: "Home-5G-DFS".into(),
                    security: "psk".into(),
                    strength: 86,
                    state: "online".into(),
                    favorite: true,
                    connected: true,
                    frequency_mhz: 5260,
                    channel: 52,
                    band: "5 GHz".into(),
                    is_dfs: true,
                    hotspot_friendly: false,
                },
                WifiNetwork {
                    service_id: "wifi_sim_home_149_psk".into(),
                    ssid: "Home-5G-149".into(),
                    security: "psk".into(),
                    strength: 82,
                    state: "idle".into(),
                    favorite: true,
                    connected: false,
                    frequency_mhz: 5745,
                    channel: 149,
                    band: "5 GHz".into(),
                    is_dfs: false,
                    hotspot_friendly: true,
                },
                WifiNetwork {
                    service_id: "wifi_sim_garage_24_psk".into(),
                    ssid: "Garage-2.4G".into(),
                    security: "psk".into(),
                    strength: 71,
                    state: "idle".into(),
                    favorite: false,
                    connected: false,
                    frequency_mhz: 2437,
                    channel: 6,
                    band: "2.4 GHz".into(),
                    is_dfs: false,
                    hotspot_friendly: true,
                },
                WifiNetwork {
                    service_id: "wifi_sim_sc_open".into(),
                    ssid: "TeslaService-Guest".into(),
                    security: "none".into(),
                    strength: 58,
                    state: "idle".into(),
                    favorite: false,
                    connected: false,
                    frequency_mhz: 5180,
                    channel: 36,
                    band: "5 GHz".into(),
                    is_dfs: false,
                    hotspot_friendly: true,
                },
            ],
        };
        wifi.hotspot_advice = compute_hotspot_advice(&wifi, None);

        let bluetooth = BluetoothStatus {
            available: true,
            simulated: true,
            stack: "tesla_oem".into(),
            bt_type: "bluez-qca".into(),
            controllable: true,
            powered: true,
            discoverable: false,
            discovering: false,
            scan_remaining_s: 0,
            can_scan: true,
            scan_blocked_reason: None,
            native_stack_coexist: true,
            can_switch_bluez: true,
            bt_overridden: true,
            can_recover: true,
            adapter_path: Some("/org/bluez/hci0".into()),
            adapter_name: Some("Model Y（模拟原车同步蓝牙）".into()),
            adapter_mac: Some("58:55:CA:1A:EE:01".into()),
            hci_adapters: vec!["hci0".into()],
            car_a2dp_state: Some("Connected".into()),
            car_a2dp_device: Some("iPhone 16 Pro".into()),
            car_hfp_state: Some("Connected".into()),
            oem_service_state: Some("Initialized".into()),
            oem_manager_state: Some("On".into()),
            notice: "模拟预览模式：当前展示与原车中控 100% 同步的蓝牙管理界面。".into(),
            pairing: None,
            devices: vec![
                BluetoothDevice {
                    path: "tesla:AA:BB:CC:DD:EE:01".into(),
                    address: "AA:BB:CC:DD:EE:01".into(),
                    name: "iPhone 16 Pro".into(),
                    icon: "phone".into(),
                    paired: true,
                    trusted: true,
                    connected: true,
                    rssi: Some(-48),
                    battery_percent: Some(82),
                    device_class: Some(0x5a020c),
                    is_phone: true,
                    bonded: true,
                    blocked: false,
                    supports_carplay: true,
                    mac_tail: "EE:01".into(),
                    oem_id: Some(1),
                    device_type: "phone".into(),
                    connecting: false,
                    priority: true,
                },
                BluetoothDevice {
                    path: "tesla:AA:BB:CC:DD:EE:02".into(),
                    address: "AA:BB:CC:DD:EE:02".into(),
                    name: "Xbox Wireless Controller".into(),
                    icon: "input-gaming".into(),
                    paired: true,
                    trusted: true,
                    connected: false,
                    rssi: Some(-67),
                    battery_percent: Some(65),
                    device_class: Some(0x002508),
                    is_phone: false,
                    bonded: true,
                    blocked: false,
                    supports_carplay: false,
                    mac_tail: "EE:02".into(),
                    oem_id: Some(2),
                    device_type: "hid".into(),
                    connecting: false,
                    priority: false,
                },
            ],
        };

        let audio = AudioStatus {
            pipewire_running: true,
            controllable: true,
            volume_percent: Some(45),
            muted: false,
            car_media_source: Some("Bluetooth".into()),
            car_playback_state: Some("Paused".into()),
            car_volume_raw: Some("4.5".into()),
            notice: "车机音频通道已就绪（支持投屏与网页独立音量、导航混音，不拦截原车提示音）".into(),
        };

        Self { wifi, bluetooth, bt_scan_deadline: None, audio }
    }
}

impl SimResources {
    pub fn recompute_wifi_advice(&mut self, hotspot: Option<&EvuiHotspotState>) {
        self.wifi.hotspot_advice = compute_hotspot_advice(&self.wifi, hotspot);
    }

    pub fn wifi_set_power(&mut self, on: bool) -> String {
        self.wifi.powered = on;
        if !on {
            self.wifi.connected = false;
            self.wifi.current_service_id = None;
            self.wifi.ssid = None;
            self.wifi.bssid = None;
            self.wifi.ipv4 = None;
            self.wifi.frequency_mhz = 0;
            self.wifi.channel = 0;
            self.wifi.band.clear();
            self.wifi.signal_dbm = None;
            self.wifi.is_dfs = false;
            for n in &mut self.wifi.networks {
                n.connected = false;
                n.state = "idle".into();
            }
        }
        self.recompute_wifi_advice(None);
        if on { "已打开模拟车机 Wi-Fi".into() } else { "已关闭模拟车机 Wi-Fi".into() }
    }

    pub fn wifi_disconnect(&mut self) -> String {
        let prev = self.wifi.ssid.clone().unwrap_or_else(|| "当前网络".into());
        self.wifi.connected = false;
        self.wifi.current_service_id = None;
        self.wifi.ssid = None;
        self.wifi.bssid = None;
        self.wifi.ipv4 = None;
        self.wifi.frequency_mhz = 0;
        self.wifi.channel = 0;
        self.wifi.band.clear();
        self.wifi.signal_dbm = None;
        self.wifi.is_dfs = false;
        for n in &mut self.wifi.networks {
            n.connected = false;
            n.state = "idle".into();
        }
        self.recompute_wifi_advice(None);
        format!("已断开「{prev}」，车机 Wi-Fi 保持开启，5 GHz 热点可直接使用非 DFS 信道")
    }

    pub fn wifi_connect(&mut self, service_id: Option<&str>, ssid: Option<&str>, passphrase: Option<&str>) -> Result<String, String> {
        if !self.wifi.powered {
            self.wifi.powered = true;
        }
        let target_idx = self.wifi.networks.iter().position(|n| {
            service_id.is_some_and(|id| !id.is_empty() && n.service_id == id)
                || ssid.is_some_and(|s| !s.is_empty() && n.ssid == s)
        });
        let Some(idx) = target_idx else {
            return Err("未找到目标 Wi-Fi 网络".into());
        };
        let needs_pass = self.wifi.networks[idx].security != "none" && !self.wifi.networks[idx].favorite;
        if needs_pass {
            let p = passphrase.unwrap_or_default();
            if !(8..=63).contains(&p.len()) {
                return Err("请输入 8 到 63 位 Wi-Fi 密码".into());
            }
        }
        for (i, n) in self.wifi.networks.iter_mut().enumerate() {
            n.connected = i == idx;
            n.state = if i == idx { "online".into() } else { "idle".into() };
            if i == idx {
                n.favorite = true;
            }
        }
        let chosen = self.wifi.networks[idx].clone();
        self.wifi.connected = true;
        self.wifi.current_service_id = Some(chosen.service_id);
        self.wifi.ssid = Some(chosen.ssid.clone());
        self.wifi.ipv4 = Some("192.0.2.108".into());
        self.wifi.frequency_mhz = chosen.frequency_mhz;
        self.wifi.channel = chosen.channel;
        self.wifi.band = chosen.band;
        self.wifi.signal_dbm = Some(-52);
        self.wifi.is_dfs = chosen.is_dfs;
        self.recompute_wifi_advice(None);
        Ok(format!("已连接「{}」（{} · 信道 {}）", chosen.ssid, self.wifi.band, chosen.channel))
    }

    pub fn wifi_forget(&mut self, service_id: &str) -> Result<String, String> {
        let Some(n) = self.wifi.networks.iter_mut().find(|n| n.service_id == service_id) else {
            return Err("未找到对应的已保存网络".into());
        };
        let name = n.ssid.clone();
        let was_conn = n.connected;
        n.favorite = false;
        n.connected = false;
        n.state = "idle".into();
        if was_conn {
            self.wifi_disconnect();
        }
        Ok(format!("已忘记网络「{name}」"))
    }

    pub fn bt_status(&mut self) -> BluetoothStatus {
        if let Some(deadline) = self.bt_scan_deadline {
            let now = std::time::Instant::now();
            if now >= deadline {
                self.bt_scan_deadline = None;
                self.bluetooth.discovering = false;
                self.bluetooth.scan_remaining_s = 0;
            } else {
                self.bluetooth.discovering = self.bluetooth.powered;
                self.bluetooth.scan_remaining_s = deadline.saturating_duration_since(now).as_secs().min(90) as u16;
            }
        }
        self.bluetooth.clone()
    }

    pub fn bt_set_power(&mut self, on: bool) -> String {
        self.bluetooth.powered = on;
        if !on {
            self.bluetooth.discoverable = false;
            self.bluetooth.discovering = false;
            self.bluetooth.scan_remaining_s = 0;
            self.bt_scan_deadline = None;
            self.bluetooth.pairing = None;
            for d in &mut self.bluetooth.devices {
                d.connected = false;
            }
        }
        if on { "已打开蓝牙适配器".into() } else { "已关闭蓝牙适配器".into() }
    }

    pub fn bt_set_discoverable(&mut self, on: bool) -> String {
        self.bluetooth.discoverable = on && self.bluetooth.powered;
        if self.bluetooth.discoverable { "蓝牙已设为可被发现".into() } else { "已关闭蓝牙可发现".into() }
    }

    pub fn bt_scan(&mut self, on: bool) -> String {
        self.bluetooth.discovering = on && self.bluetooth.powered;
        self.bt_scan_deadline = self
            .bluetooth
            .discovering
            .then(|| std::time::Instant::now() + std::time::Duration::from_secs(90));
        self.bluetooth.scan_remaining_s = if self.bluetooth.discovering { 90 } else { 0 };
        if self.bluetooth.discovering {
            // Surface realistic nearby unpaired devices in simulator mode (one CarPlay iPhone + one non-phone BLE device).
            if !self.bluetooth.devices.iter().any(|d| d.address.ends_with("EE:09")) {
                self.bluetooth.devices.push(BluetoothDevice {
                    path: "tesla:AA:BB:CC:DD:EE:09".into(),
                    address: "AA:BB:CC:DD:EE:09".into(),
                    name: "iPhone 17 Air".into(),
                    icon: "phone".into(),
                    paired: false,
                    trusted: false,
                    connected: false,
                    rssi: Some(-44),
                    battery_percent: None,
                    device_class: Some(0x5a020c),
                    is_phone: true,
                    bonded: false,
                    blocked: false,
                    supports_carplay: true,
                    mac_tail: "EE:09".into(),
                    oem_id: Some(1),
                    device_type: "phone".into(),
                    connecting: false,
                    priority: false,
                });
            }
            if !self.bluetooth.devices.iter().any(|d| d.address.ends_with("44:55")) {
                self.bluetooth.devices.push(BluetoothDevice {
                    path: "tesla:04:A1:22:33:44:55".into(),
                    address: "04:A1:22:33:44:55".into(),
                    name: "BLE Sensor 44:55".into(),
                    icon: "bluetooth".into(),
                    paired: false,
                    trusted: false,
                    connected: false,
                    rssi: Some(-78),
                    battery_percent: None,
                    device_class: None,
                    is_phone: false,
                    bonded: false,
                    blocked: false,
                    supports_carplay: false,
                    mac_tail: "44:55".into(),
                    oem_id: Some(2),
                    device_type: "unknown".into(),
                    connecting: false,
                    priority: false,
                });
            }
            sort_bluetooth_devices(&mut self.bluetooth.devices);
            "正在扫描附近蓝牙设备（90 秒后自动停止）…".into()
        } else {
            "已停止蓝牙扫描".into()
        }
    }

    pub fn bt_device(&mut self, path: &str, action: &str) -> Result<String, String> {
        let Some(idx) = self.bluetooth.devices.iter().position(|d| d.path == path) else {
            return Err("未找到目标蓝牙设备".into());
        };
        let name = self.bluetooth.devices[idx].name.clone();
        let address = self.bluetooth.devices[idx].address.clone();
        match action {
            "pair" => {
                if self.bluetooth.devices[idx].paired {
                    self.bluetooth.devices[idx].trusted = true;
                    self.bluetooth.devices[idx].connected = true;
                    return Ok(format!("「{name}」已配对，正在连接"));
                }
                self.bluetooth.pairing = Some(BluetoothPairingPrompt {
                    path: path.to_owned(),
                    name: name.clone(),
                    address,
                    passkey: Some("482917".into()),
                    stage: "confirm_passkey".into(),
                    error: None,
                    oem_managed: self.bluetooth.stack == "tesla_oem",
                });
                Ok(format!("请在手机与车机核对配对码 482 917（{name}）"))
            }
            "connect" => {
                self.bluetooth.devices[idx].connected = true;
                self.bluetooth.devices[idx].paired = true;
                self.bluetooth.devices[idx].bonded = true;
                self.bluetooth.devices[idx].trusted = true;
                sort_bluetooth_devices(&mut self.bluetooth.devices);
                Ok(format!("已连接「{name}」"))
            }
            "disconnect" => {
                self.bluetooth.devices[idx].connected = false;
                sort_bluetooth_devices(&mut self.bluetooth.devices);
                Ok(format!("已断开「{name}」"))
            }
            "remove" => {
                self.bluetooth.devices.remove(idx);
                if self.bluetooth.pairing.as_ref().is_some_and(|p| p.path == path) {
                    self.bluetooth.pairing = None;
                }
                Ok(format!("已移除蓝牙设备「{name}」"))
            }
            _ => Err("不支持的蓝牙操作".into()),
        }
    }

    pub fn bt_confirm_passkey(&mut self, accept: bool) -> Result<String, String> {
        let Some(prompt) = self.bluetooth.pairing.clone() else {
            return Err("当前没有等待确认的蓝牙配对请求".into());
        };
        if prompt.stage != "confirm_passkey" {
            return Err("当前配对不在确认码阶段".into());
        }
        if accept {
            if let Some(dev) = self.bluetooth.devices.iter_mut().find(|d| d.path == prompt.path) {
                dev.paired = true;
                dev.bonded = true;
                dev.trusted = true;
                dev.connected = true;
            }
            sort_bluetooth_devices(&mut self.bluetooth.devices);
            self.bluetooth.pairing = Some(BluetoothPairingPrompt {
                stage: "done".into(),
                error: None,
                ..prompt.clone()
            });
            Ok(format!("已完成与「{}」的蓝牙配对并设为信任设备", prompt.name))
        } else {
            self.bluetooth.pairing = None;
            Ok(format!("已拒绝与「{}」的蓝牙配对", prompt.name))
        }
    }

    pub fn bt_abort_pair(&mut self) -> String {
        self.bluetooth.pairing = None;
        "已取消蓝牙配对".into()
    }

    pub fn bt_recover(&mut self) -> String {
        self.bluetooth.powered = true;
        self.bluetooth.oem_manager_state = Some("On".into());
        self.bluetooth.oem_service_state = Some("Initialized".into());
        "已完成模拟蓝牙复位并恢复开启".into()
    }

    pub fn audio_control(&mut self, action: &str, volume: Option<u8>) -> Result<String, String> {
        match action {
            "toggle_mute" => {
                self.audio.muted = !self.audio.muted;
                Ok(if self.audio.muted { "已静音媒体输出".into() } else { "已取消静音".into() })
            }
            "set_volume" => {
                let v = volume.unwrap_or(45).min(100);
                self.audio.volume_percent = Some(v);
                self.audio.muted = false;
                Ok(format!("媒体音量已设为 {v}%"))
            }
            _ => Err("不支持的音频控制指令".into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Low-level tool helpers (all rooted under `system`)
// ---------------------------------------------------------------------------

fn find_tool(system: &Path, candidates: &[&str]) -> Option<PathBuf> {
    for rel in candidates {
        let p = system.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

const TOOL_TIMEOUT: Duration = Duration::from_secs(10);
const SHORT_TOOL_TIMEOUT: Duration = Duration::from_secs(5);

fn run_command_timeout(mut cmd: Command, label: &str, timeout: Duration) -> Result<String, String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("执行 {label} 失败：{e}"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return Err(format!("执行 {label} 超时（{} 秒）", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(format!("等待 {label} 失败：{e}"));
            }
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    if !status.success() {
        let err = String::from_utf8_lossy(&stderr).trim().to_owned();
        let out_s = String::from_utf8_lossy(&stdout).trim().to_owned();
        let detail = if !err.is_empty() { err } else { out_s };
        return Err(if detail.is_empty() { "命令执行失败".into() } else { detail });
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

fn run_tool(system: &Path, candidates: &[&str], args: &[&str]) -> Result<String, String> {
    let Some(bin) = find_tool(system, candidates) else {
        return Err(format!("系统未找到命令（{}）", candidates.first().copied().unwrap_or("")));
    };
    let mut cmd = Command::new(&bin);
    cmd.args(args);
    run_command_timeout(cmd, &bin.display().to_string(), TOOL_TIMEOUT)
}

/// Run `gdbus` first; only fall back to `fallback_bins` when that binary actually exists,
/// preserving the real `gdbus` D-Bus error instead of overwriting it with "connmanctl not found".
fn run_gdbus_or_fallback(
    system: &Path,
    gdbus_args: &[&str],
    fallback_bins: &[&str],
    fallback_args: &[&str],
) -> Result<String, String> {
    if find_tool(system, GDBUS_BINS).is_some() {
        match run_tool(system, GDBUS_BINS, gdbus_args) {
            Ok(out) => return Ok(out),
            Err(gdbus_err) => {
                if find_tool(system, fallback_bins).is_some() {
                    return run_tool(system, fallback_bins, fallback_args).map_err(|_| gdbus_err);
                }
                return Err(gdbus_err);
            }
        }
    }
    run_tool(system, fallback_bins, fallback_args)
}

const GDBUS_BINS: &[&str] = &["usr/bin/gdbus", "bin/gdbus"];
const IW_BINS: &[&str] = &["usr/sbin/iw", "sbin/iw", "usr/bin/iw", "bin/iw"];
const IP_BINS: &[&str] = &["sbin/ip", "usr/sbin/ip", "bin/ip", "usr/bin/ip"];
const CONNMANCTL_BINS: &[&str] = &["usr/bin/connmanctl", "bin/connmanctl"];
const WPA_CLI_BINS: &[&str] = &["usr/sbin/wpa_cli", "sbin/wpa_cli", "usr/bin/wpa_cli"];
const WPCTL_BINS: &[&str] = &["usr/bin/wpctl", "bin/wpctl"];

pub fn is_real_car_env(system: &Path) -> bool {
    system.join("usr/tesla/UI").is_dir()
        || system.join("sys/class/net/wlan0").exists()
        || system.join("usr/bin/bt-type").exists()
        || system.join("var/run/btd/bt-front").exists()
}

// ---------------------------------------------------------------------------
// Wi-Fi frequency / DFS / ConnMan parsers & control
// ---------------------------------------------------------------------------

pub fn freq_to_channel(mhz: u32) -> u8 {
    match mhz {
        2412..=2472 => ((mhz - 2407) / 5) as u8,
        2484 => 14,
        5180..=5885 => ((mhz - 5000) / 5) as u8,
        _ => 0,
    }
}

pub fn is_dfs_frequency(mhz: u32) -> bool {
    (5260..=5720).contains(&mhz)
}

pub fn freq_band(mhz: u32) -> &'static str {
    if mhz >= 5000 {
        "5 GHz"
    } else if mhz >= 2400 {
        "2.4 GHz"
    } else {
        ""
    }
}

#[derive(Default)]
struct IwLinkInfo {
    connected: bool,
    ssid: Option<String>,
    bssid: Option<String>,
    freq_mhz: u32,
    signal_dbm: Option<i32>,
}

fn parse_iw_link(text: &str) -> IwLinkInfo {
    let mut info = IwLinkInfo::default();
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Connected to ") {
            info.connected = true;
            if let Some(mac) = rest.split_whitespace().next() {
                info.bssid = Some(mac.to_owned());
            }
        } else if let Some(rest) = t.strip_prefix("SSID:") {
            let s = rest.trim();
            if !s.is_empty() {
                info.ssid = Some(s.to_owned());
                info.connected = true;
            }
        } else if let Some(rest) = t.strip_prefix("freq:")
            && let Ok(f) = rest.trim().parse::<f64>()
        {
            info.freq_mhz = f as u32;
        } else if let Some(rest) = t.strip_prefix("signal:")
            && let Some(tok) = rest.split_whitespace().next()
            && let Ok(dbm) = tok.parse::<i32>()
        {
            info.signal_dbm = Some(dbm);
        }
    }
    info
}

fn parse_iw_phy_concurrency_and_dfs(phy: &str) -> (u32, Vec<u32>) {
    let mut dfs_freqs = Vec::new();
    for line in phy.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("* ")
            && let Some((freq_s, _)) = rest.split_once(" MHz [")
            && let Ok(f) = freq_s.trim().parse::<f64>()
        {
            let mhz = f as u32;
            if ["disabled", "no IR", "radar", "passive"].iter().any(|flag| line.contains(flag)) {
                dfs_freqs.push(mhz);
            }
        }
    }
    let Some((_, rest)) = phy.split_once("valid interface combinations:") else {
        return (0, dfs_freqs);
    };
    let text: Vec<&str> = rest.lines().skip(1).take_while(|l| l.starts_with("\t\t")).map(str::trim).collect();
    let number_after = |s: &str, key: &str| -> u32 {
        let digits = s.split_once(key).map_or("", |(_, r)| r).trim_start();
        digits.split(|c: char| !c.is_ascii_digit()).next().unwrap_or("").parse().unwrap_or(0)
    };
    let mut most = 0;
    for combination in text.join(" ").split("* #{").skip(1) {
        let limits: Vec<(&str, u32)> = combination
            .split("#{")
            .filter_map(|p| p.split_once('}'))
            .map(|(modes, r)| (modes, number_after(r, "<=")))
            .collect();
        let having = |mode: &str| {
            let mode = mode.to_owned();
            limits.iter().position(move |(modes, n)| *n > 0 && modes.split([',', ' ']).any(|m| m == mode))
        };
        if let (Some(sta), Some(ap)) = (having("managed"), having("AP"))
            && (sta != ap || limits[sta].1 >= 2)
            && number_after(combination, "total <=") >= 2
        {
            most = most.max(number_after(combination, "#channels <="));
        }
    }
    (most, dfs_freqs)
}

#[derive(Clone, Debug)]
struct ScannedRf {
    freq_mhz: u32,
    signal_dbm: i32,
    is_dfs: bool,
}

fn parse_iw_scan_dump(text: &str, dfs_freqs: &[u32]) -> HashMap<String, ScannedRf> {
    let mut best: HashMap<String, ScannedRf> = HashMap::new();
    let mut cur_freq = 0u32;
    let mut cur_sig = -100i32;
    let mut cur_ssid: Option<String> = None;

    let flush = |ssid: &mut Option<String>, freq: u32, sig: i32, best: &mut HashMap<String, ScannedRf>| {
        let Some(name) = ssid.take() else { return };
        if name.is_empty() || freq == 0 {
            return;
        }
        let is_dfs = freq >= 5000 && (is_dfs_frequency(freq) || dfs_freqs.contains(&freq));
        let candidate = ScannedRf { freq_mhz: freq, signal_dbm: sig, is_dfs };
        let replace = match best.get(&name) {
            None => true,
            Some(old) => {
                // Prefer stronger signal; break near-ties in favor of non-DFS 5 GHz.
                candidate.signal_dbm > old.signal_dbm + 6
                    || ((candidate.signal_dbm - old.signal_dbm).abs() <= 6 && !candidate.is_dfs && old.is_dfs)
            }
        };
        if replace {
            best.insert(name, candidate);
        }
    };

    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("BSS ") {
            flush(&mut cur_ssid, cur_freq, cur_sig, &mut best);
            cur_freq = 0;
            cur_sig = -100;
        } else if let Some(rest) = t.strip_prefix("freq:") {
            if let Ok(f) = rest.trim().parse::<f64>() {
                cur_freq = f as u32;
            }
        } else if let Some(rest) = t.strip_prefix("signal:") {
            if let Some(tok) = rest.split_whitespace().next()
                && let Ok(v) = tok.parse::<f64>()
            {
                cur_sig = v.round() as i32;
            }
        } else if let Some(rest) = t.strip_prefix("SSID:") {
            let s = rest.trim();
            if !s.is_empty() {
                cur_ssid = Some(s.to_owned());
            }
        }
    }
    flush(&mut cur_ssid, cur_freq, cur_sig, &mut best);
    best
}

fn extract_gvariant_str(block: &str, key: &str) -> Option<String> {
    let needle = format!("'{key}': <'");
    let (_, after) = block.split_once(&needle)?;
    let mut out = String::new();
    let mut chars = after.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        if c == '\'' {
            return Some(out);
        }
        out.push(c);
    }
    None
}

fn extract_gvariant_bool(block: &str, key: &str) -> Option<bool> {
    let needle = format!("'{key}': <");
    let (_, after) = block.split_once(&needle)?;
    if after.starts_with("true>") {
        Some(true)
    } else if after.starts_with("false>") {
        Some(false)
    } else {
        None
    }
}

fn extract_gvariant_u8(block: &str, key: &str) -> Option<u8> {
    let needle = format!("'{key}': <");
    let (_, after) = block.split_once(&needle)?;
    let end = after.find('>')?;
    let body = after[..end].trim();
    let tok = body.split_whitespace().last()?;
    if let Some(hex) = tok.strip_prefix("0x") {
        u8::from_str_radix(hex, 16).ok()
    } else {
        tok.parse::<u8>().ok()
    }
}

fn extract_gvariant_i32(block: &str, key: &str) -> Option<i32> {
    let needle = format!("'{key}': <");
    let (_, after) = block.split_once(&needle)?;
    let end = after.find('>')?;
    let body = after[..end].trim();
    let tok = body.split_whitespace().last()?;
    tok.parse::<i32>().ok()
}

fn extract_gvariant_u32(block: &str, key: &str) -> Option<u32> {
    let needle = format!("'{key}': <");
    let (_, after) = block.split_once(&needle)?;
    let end = after.find('>')?;
    let body = after[..end].trim();
    let tok = body.split_whitespace().last()?;
    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        tok.parse::<u32>().ok()
    }
}

fn extract_gvariant_str_list(block: &str, key: &str) -> Vec<String> {
    let needle = format!("'{key}': <[");
    let Some((_, after)) = block.split_once(&needle) else {
        return Vec::new();
    };
    let Some((inside, _)) = after.split_once("]>") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut rest = inside;
    while let Some((_, after_q)) = rest.split_once('\'') {
        if let Some((item, tail)) = after_q.split_once('\'') {
            out.push(item.to_owned());
            rest = tail;
        } else {
            break;
        }
    }
    out
}

/// Parse `gdbus call --system --dest net.connman --object-path / --method net.connman.Manager.GetServices`.
fn parse_connman_services_gdbus(text: &str) -> Vec<WifiNetwork> {
    let mut out = Vec::new();
    for chunk in text.split("'/net/connman/service/").skip(1) {
        let Some((id, rest)) = chunk.split_once('\'') else { continue };
        if !id.starts_with("wifi_") {
            continue;
        }
        let body = rest.split("('/net/connman/service/").next().unwrap_or(rest);
        let ssid = extract_gvariant_str(body, "Name").unwrap_or_default();
        if ssid.is_empty() {
            continue;
        }
        let state = extract_gvariant_str(body, "State").unwrap_or_else(|| "idle".into());
        let favorite = extract_gvariant_bool(body, "Favorite").unwrap_or(false);
        let strength = extract_gvariant_u8(body, "Strength").unwrap_or(0).min(100);
        let security = if body.contains("'Security': <['ieee8021x'") || body.contains("'ieee8021x'") {
            "ieee8021x"
        } else if body.contains("'Security': <['psk'") || body.contains("'psk'") || id.ends_with("_psk") {
            "psk"
        } else if body.contains("'Security': <['none'") || id.ends_with("_none") {
            "none"
        } else {
            "unknown"
        };
        let connected = matches!(state.as_str(), "online" | "ready");
        out.push(WifiNetwork {
            service_id: id.to_owned(),
            ssid,
            security: security.to_owned(),
            strength,
            state,
            favorite,
            connected,
            frequency_mhz: 0,
            channel: 0,
            band: String::new(),
            is_dfs: false,
            hotspot_friendly: true,
        });
    }
    out
}

/// Fallback parser for `connmanctl services`.
fn parse_connman_services_ctl(text: &str) -> Vec<WifiNetwork> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.len() < 5 {
            continue;
        }
        let Some(svc_pos) = trimmed.rfind(" wifi_") else { continue };
        let service_id = trimmed[svc_pos + 1..].trim();
        let left = trimmed[..svc_pos].trim();
        let mut flags = "";
        let ssid = if left.starts_with('*') || left.starts_with(' ') {
            let mut parts = left.splitn(2, char::is_whitespace);
            flags = parts.next().unwrap_or("");
            parts.next().unwrap_or("").trim()
        } else {
            left
        };
        if ssid.is_empty() {
            continue;
        }
        let connected = flags.contains('O') || flags.contains('R');
        let favorite = flags.contains('*') || connected;
        let state = if flags.contains('O') {
            "online"
        } else if flags.contains('R') {
            "ready"
        } else {
            "idle"
        };
        let security = if service_id.ends_with("_psk") {
            "psk"
        } else if service_id.ends_with("_none") {
            "none"
        } else if service_id.ends_with("_ieee8021x") {
            "ieee8021x"
        } else {
            "unknown"
        };
        out.push(WifiNetwork {
            service_id: service_id.to_owned(),
            ssid: ssid.to_owned(),
            security: security.to_owned(),
            strength: 0,
            state: state.to_owned(),
            favorite,
            connected,
            frequency_mhz: 0,
            channel: 0,
            band: String::new(),
            is_dfs: false,
            hotspot_friendly: true,
        });
    }
    out
}

pub fn compute_hotspot_advice(wifi: &WifiStatus, hotspot: Option<&EvuiHotspotState>) -> WifiHotspotAdvice {
    if wifi.tcu_isolated {
        return WifiHotspotAdvice {
            code: "unsupported_tcu".into(),
            title: "独立通信模块（TCU）机型".into(),
            detail: "本车 Wi-Fi 由独立 TCU 通信模块托管，主车机不支持虚拟并发热点。".into(),
            can_disconnect_for_5g: false,
        };
    }
    if !wifi.available {
        return WifiHotspotAdvice {
            code: "unavailable".into(),
            title: "未检测到车机无线网卡".into(),
            detail: "当前环境未检测到 wlan0 或 ConnMan Wi-Fi 接口。".into(),
            can_disconnect_for_5g: false,
        };
    }
    if !wifi.powered {
        return WifiHotspotAdvice {
            code: "wifi_off".into(),
            title: "车机 Wi-Fi 已关闭".into(),
            detail: "打开车机 Wi-Fi 开关后，独立 5 GHz 热点才可拉起（无需连外部网络，仅需打开开关）。".into(),
            can_disconnect_for_5g: false,
        };
    }
    if wifi.connected && wifi.is_dfs {
        let name = wifi.ssid.as_deref().unwrap_or("当前 Wi-Fi");
        if wifi.concurrent_channels == 1 {
            return WifiHotspotAdvice {
                code: "blocked_dfs".into(),
                title: format!("DFS 信道 {} 导致热点无法并发启动", wifi.channel),
                detail: format!(
                    "车机 Wi-Fi「{name}」位于 DFS 雷达信道 {}（{} MHz），且本车无线芯片仅支持单信道并发。点击一键断开该 Wi-Fi 或改连下方标注「适合 5G 热点」的网络即可恢复 5 GHz 热点。",
                    wifi.channel, wifi.frequency_mhz
                ),
                can_disconnect_for_5g: true,
            };
        }
        let hs_24g = hotspot.is_some_and(|h| h.state == "ready" && h.frequency_mhz > 0 && h.frequency_mhz < 5000);
        return WifiHotspotAdvice {
            code: "degraded_24g_dfs".into(),
            title: if hs_24g {
                format!("热点已因 DFS 信道 {} 自动降频至 2.4 GHz", wifi.channel)
            } else {
                format!("车机 Wi-Fi 正占用 DFS 信道 {}（可能使热点降频为 2.4 GHz）", wifi.channel)
            },
            detail: format!(
                "当前「{name}」处于雷达避让信道 {}（{} MHz），双频芯片已优先尝试非 DFS 5 GHz 并在硬件不支持双 5 GHz 时自动回落 2.4 GHz；如需满速 5 GHz 热点，可一键断开当前 Wi-Fi 或切换至 36–48 / 149–165 信道。",
                wifi.channel, wifi.frequency_mhz
            ),
            can_disconnect_for_5g: true,
        };
    }
    WifiHotspotAdvice {
        code: "ok".into(),
        title: if wifi.connected {
            format!(
                "Wi-Fi 与 5 GHz 热点可良好并发（{} · 信道 {}）",
                wifi.band, wifi.channel
            )
        } else {
            "已就绪：可直开 5 GHz 满速热点".into()
        },
        detail: if wifi.concurrent_channels >= 2 {
            format!("无线芯片支持 {} 信道并发（RSDB/多信道），车机连外部 Wi-Fi 与开热点可同时工作。", wifi.concurrent_channels)
        } else if wifi.concurrent_channels == 1 {
            "无线芯片支持单信道 STA+AP 并发；连接非 DFS 5 GHz Wi-Fi（36–48 / 149–165 信道）时可同信道共用 5 GHz 热点。".into()
        } else {
            "当前车机 Wi-Fi 状态正常。".into()
        },
        can_disconnect_for_5g: false,
    }
}

fn read_iface_ipv4_under(system: &Path, iface: &str) -> Option<String> {
    let out = run_tool(system, IP_BINS, &["-4", "-o", "addr", "show", "dev", iface]).ok()?;
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        while let Some(tok) = parts.next() {
            if tok == "inet" {
                let cidr = parts.next()?;
                return Some(cidr.split('/').next()?.to_owned());
            }
        }
    }
    None
}

pub fn query_wifi_status(system: &Path, hotspot: Option<&EvuiHotspotState>) -> WifiStatus {
    let tcu_isolated = system.join("sys/bus/platform/devices/TCU0001:00").exists();
    let has_wlan0 = system.join("sys/class/net/wlan0").exists();

    let phy_name = fs::read_link(system.join("sys/class/net/wlan0/phy80211"))
        .ok()
        .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned));

    let (concurrent_channels, dfs_freqs) = match phy_name.as_deref() {
        Some(phy) => run_tool(system, IW_BINS, &["phy", phy, "info"])
            .map(|out| parse_iw_phy_concurrency_and_dfs(&out))
            .unwrap_or((0, Vec::new())),
        None => (0, Vec::new()),
    };

    let powered = if let Ok(out) = run_tool(
        system,
        GDBUS_BINS,
        &[
            "call",
            "--system",
            "--dest",
            "net.connman",
            "--object-path",
            "/net/connman/technology/wifi",
            "--method",
            "net.connman.Technology.GetProperties",
        ],
    ) {
        extract_gvariant_bool(&out, "Powered").unwrap_or(has_wlan0)
    } else if let Ok(out) = run_tool(system, CONNMANCTL_BINS, &["technologies"]) {
        out.split("/net/connman/technology/wifi")
            .nth(1)
            .and_then(|s| s.split("/net/connman/technology/").next())
            .is_some_and(|s| s.contains("Powered = True"))
    } else {
        has_wlan0
    };

    let link = run_tool(system, IW_BINS, &["dev", "wlan0", "link"])
        .map(|out| parse_iw_link(&out))
        .unwrap_or_default();

    let scanned_rf = run_tool(system, IW_BINS, &["dev", "wlan0", "scan", "dump"])
        .map(|out| parse_iw_scan_dump(&out, &dfs_freqs))
        .unwrap_or_default();

    let mut networks = if let Ok(out) = run_tool(
        system,
        GDBUS_BINS,
        &[
            "call",
            "--system",
            "--dest",
            "net.connman",
            "--object-path",
            "/",
            "--method",
            "net.connman.Manager.GetServices",
        ],
    ) {
        parse_connman_services_gdbus(&out)
    } else if let Ok(out) = run_tool(system, CONNMANCTL_BINS, &["services"]) {
        parse_connman_services_ctl(&out)
    } else {
        Vec::new()
    };

    // Enrich ConnMan services with live RF channel & DFS flags from `iw scan dump` / `iw link`.
    for net in &mut networks {
        if net.connected && link.freq_mhz > 0 {
            net.frequency_mhz = link.freq_mhz;
            net.channel = freq_to_channel(link.freq_mhz);
            net.band = freq_band(link.freq_mhz).to_owned();
            net.is_dfs = link.freq_mhz >= 5000 && (is_dfs_frequency(link.freq_mhz) || dfs_freqs.contains(&link.freq_mhz));
            net.hotspot_friendly = !net.is_dfs;
        } else if let Some(rf) = scanned_rf.get(&net.ssid) {
            net.frequency_mhz = rf.freq_mhz;
            net.channel = freq_to_channel(rf.freq_mhz);
            net.band = freq_band(rf.freq_mhz).to_owned();
            net.is_dfs = rf.is_dfs;
            net.hotspot_friendly = !rf.is_dfs;
            if net.strength == 0 {
                net.strength = ((rf.signal_dbm + 100) * 2).clamp(0, 100) as u8;
            }
        }
    }

    // Sort: connected first, then favorite, then non-DFS 5 GHz, then signal strength desc.
    networks.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.favorite.cmp(&a.favorite))
            .then_with(|| b.strength.cmp(&a.strength))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });

    let current_service_id = networks.iter().find(|n| n.connected).map(|n| n.service_id.clone());
    let connected = link.connected || current_service_id.is_some();
    let ssid = link
        .ssid
        .or_else(|| networks.iter().find(|n| n.connected).map(|n| n.ssid.clone()));
    let freq = link.freq_mhz;
    let channel = freq_to_channel(freq);
    let is_dfs = freq >= 5000 && (is_dfs_frequency(freq) || dfs_freqs.contains(&freq));
    let ipv4 = if connected { read_iface_ipv4_under(system, "wlan0") } else { None };
    let available = has_wlan0 || !networks.is_empty() || find_tool(system, GDBUS_BINS).is_some() && system.join("usr/tesla/UI").is_dir();

    let mut status = WifiStatus {
        available,
        simulated: false,
        powered,
        connected,
        tcu_isolated,
        concurrent_channels,
        current_service_id,
        ssid,
        bssid: link.bssid,
        ipv4,
        frequency_mhz: freq,
        channel,
        band: freq_band(freq).to_owned(),
        signal_dbm: link.signal_dbm,
        is_dfs,
        hotspot_advice: WifiHotspotAdvice::default(),
        networks,
    };
    status.hotspot_advice = compute_hotspot_advice(&status, hotspot);
    status
}

fn valid_connman_service_id(id: &str) -> bool {
    id.starts_with("wifi_") && id.len() <= 160 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn wifi_set_power(system: &Path, on: bool) -> Result<String, String> {
    let val = if on { "true" } else { "false" };
    let arg = if on { "enable" } else { "disable" };
    run_gdbus_or_fallback(
        system,
        &[
            "call",
            "--system",
            "--dest",
            "net.connman",
            "--object-path",
            "/net/connman/technology/wifi",
            "--method",
            "net.connman.Technology.SetProperty",
            "Powered",
            &format!("<{val}>"),
        ],
        CONNMANCTL_BINS,
        &[arg, "wifi"],
    )?;
    Ok(if on { "已打开车机 Wi-Fi".into() } else { "已关闭车机 Wi-Fi".into() })
}

pub fn wifi_scan(system: &Path) -> Result<String, String> {
    run_gdbus_or_fallback(
        system,
        &[
            "call",
            "--system",
            "--dest",
            "net.connman",
            "--object-path",
            "/net/connman/technology/wifi",
            "--method",
            "net.connman.Technology.Scan",
        ],
        CONNMANCTL_BINS,
        &["scan", "wifi"],
    )?;
    Ok("已刷新周边 Wi-Fi 列表".into())
}

/// Escape a string value for GLib `GKeyFile` (`connman-service.config(5)` uses `g_key_file_get_string`,
/// which strips unescaped leading spaces after `=` and interprets `\` escapes like `\s`, `\n`, `\\`).
fn escape_gkeyfile_string(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let leading_spaces = bytes.iter().take_while(|&&b| b == b' ').count();
    let trailing_start = bytes
        .iter()
        .rposition(|&b| b != b' ')
        .map_or(0, |idx| idx + 1)
        .max(leading_spaces);
    let mut out = String::with_capacity(raw.len() + 8);
    for (i, ch) in raw.char_indices() {
        if ch == '\\' {
            out.push_str("\\\\");
        } else if ch == ' ' && (i < leading_spaces || i >= trailing_start) {
            out.push_str("\\s");
        } else {
            out.push(ch);
        }
    }
    out
}

fn extract_connman_hex_ssid(service_id: &str) -> Option<&str> {
    let rest = service_id.strip_prefix("wifi_")?;
    let (_mac, after_mac) = rest.split_once('_')?;
    let (hex_ssid, _tail) = after_mac.split_once("_managed_")?;
    (!hex_ssid.is_empty() && hex_ssid.len().is_multiple_of(2) && hex_ssid.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(hex_ssid)
}

fn connman_config_path(system: &Path, ssid: &str) -> PathBuf {
    let hex_ssid = hex::encode(ssid.as_bytes());
    system.join(format!("var/lib/connman/evuios_{hex_ssid}.config"))
}

fn write_connman_wifi_config(system: &Path, ssid: &str, passphrase: &str) -> Result<PathBuf, String> {
    if !(1..=32).contains(&ssid.len()) || ssid.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err("Wi-Fi 名称格式无效".into());
    }
    if !(8..=63).contains(&passphrase.len()) || !passphrase.bytes().all(|b| (0x20..0x7F).contains(&b)) {
        return Err("Wi-Fi 密码需为 8 到 63 位可见 ASCII 字符".into());
    }
    let path = connman_config_path(system, ssid);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("无法准备 ConnMan 配置目录：{e}"))?;
    }
    let hex_ssid = hex::encode(ssid.as_bytes());
    let escaped_pass = escape_gkeyfile_string(passphrase);
    // Per `connman-service.config(5)`, hex `SSID =` encodes UTF-8, spaces, and `#`/`;` unambiguously,
    // and `Passphrase` is read via GLib `g_key_file_get_string`.
    let body = format!(
        "[service_evuios_{hex_ssid}]\nType = wifi\nSSID = {hex_ssid}\nSecurity = psk\nPassphrase = {escaped_pass}\n"
    );
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    use std::io::Write;
    let mut f = opts.open(&tmp).map_err(|e| format!("写入 Wi-Fi 配置失败：{e}"))?;
    f.write_all(body.as_bytes()).map_err(|e| format!("写入 Wi-Fi 配置失败：{e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("保存 Wi-Fi 配置失败：{e}"))?;
    Ok(path)
}

pub fn wifi_connect(
    system: &Path,
    service_id: Option<&str>,
    ssid: Option<&str>,
    passphrase: Option<&str>,
) -> Result<String, String> {
    let mut written_cfg: Option<PathBuf> = None;
    if let Some(pass) = passphrase.filter(|p| !p.is_empty()) {
        let Some(name) = ssid.filter(|s| !s.is_empty()) else {
            return Err("提供密码连接时必须指定 Wi-Fi 名称".into());
        };
        let p = write_connman_wifi_config(system, name, pass)?;
        written_cfg = Some(p);
        // Brief pause so ConnMan inotify picks up the new .config file.
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    let resolved_id = match service_id.filter(|s| !s.is_empty()) {
        Some(id) => id.to_owned(),
        None => {
            let st = query_wifi_status(system, None);
            let Some(name) = ssid.filter(|s| !s.is_empty()) else {
                if let Some(p) = written_cfg {
                    let _ = fs::remove_file(p);
                }
                return Err("请指定要连接的 Wi-Fi".into());
            };
            match st.networks.into_iter().find(|n| n.ssid == name).map(|n| n.service_id) {
                Some(id) => id,
                None => {
                    if let Some(p) = written_cfg {
                        let _ = fs::remove_file(p);
                    }
                    return Err(format!("未扫描到 Wi-Fi「{name}」，请先刷新列表"));
                }
            }
        }
    };
    if !valid_connman_service_id(&resolved_id) {
        if let Some(p) = written_cfg {
            let _ = fs::remove_file(p);
        }
        return Err("无效的 Wi-Fi 服务标识".into());
    }
    let obj_path = format!("/net/connman/service/{resolved_id}");
    if let Err(err) = run_gdbus_or_fallback(
        system,
        &[
            "call",
            "--system",
            "--dest",
            "net.connman",
            "--object-path",
            &obj_path,
            "--method",
            "net.connman.Service.Connect",
        ],
        CONNMANCTL_BINS,
        &["connect", &resolved_id],
    ) {
        if let Some(p) = written_cfg {
            let _ = fs::remove_file(p);
        }
        return Err(err);
    }
    Ok(format!("已请求连接「{}」", ssid.unwrap_or(&resolved_id)))
}

pub fn wifi_disconnect(system: &Path, service_id: Option<&str>) -> Result<String, String> {
    let target = match service_id.filter(|s| !s.is_empty()) {
        Some(id) => Some(id.to_owned()),
        None => query_wifi_status(system, None).current_service_id,
    };
    let mut last_err: Option<String> = None;
    if let Some(id) = target {
        if !valid_connman_service_id(&id) {
            return Err("无效的 Wi-Fi 服务标识".into());
        }
        let obj_path = format!("/net/connman/service/{id}");
        match run_gdbus_or_fallback(
            system,
            &[
                "call",
                "--system",
                "--dest",
                "net.connman",
                "--object-path",
                &obj_path,
                "--method",
                "net.connman.Service.Disconnect",
            ],
            CONNMANCTL_BINS,
            &["disconnect", &id],
        ) {
            Ok(_) => return Ok("已断开当前车机 Wi-Fi（热点可自动使用 5 GHz 非 DFS 信道）".into()),
            Err(e) => last_err = Some(e),
        }
    }
    if find_tool(system, WPA_CLI_BINS).is_some() {
        run_tool(system, WPA_CLI_BINS, &["-i", "wlan0", "disconnect"])?;
        return Ok("已断开当前车机 Wi-Fi".into());
    }
    Err(last_err.unwrap_or_else(|| "当前没有可断开的 Wi-Fi 连接".into()))
}

pub fn wifi_forget(system: &Path, service_id: &str, ssid: Option<&str>) -> Result<String, String> {
    if !valid_connman_service_id(service_id) {
        return Err("无效的 Wi-Fi 服务标识".into());
    }
    let mut removed_cfg = false;
    if let Some(name) = ssid.filter(|s| !s.is_empty())
        && fs::remove_file(connman_config_path(system, name)).is_ok()
    {
        removed_cfg = true;
    }
    if let Some(hex_ssid) = extract_connman_hex_ssid(service_id) {
        let by_id = system.join(format!(
            "var/lib/connman/evuios_{}.config",
            hex_ssid.to_ascii_lowercase()
        ));
        if fs::remove_file(by_id).is_ok() {
            removed_cfg = true;
        }
    }
    let obj_path = format!("/net/connman/service/{service_id}");
    if let Err(err) = run_gdbus_or_fallback(
        system,
        &[
            "call",
            "--system",
            "--dest",
            "net.connman",
            "--object-path",
            &obj_path,
            "--method",
            "net.connman.Service.Remove",
        ],
        CONNMANCTL_BINS,
        &["config", service_id, "--remove"],
    ) && !removed_cfg
    {
        return Err(err);
    }
    Ok(format!("已忘记网络「{}」", ssid.unwrap_or(service_id)))
}

// ---------------------------------------------------------------------------
// Bluetooth dual-stack probing & safe BlueZ control
// ---------------------------------------------------------------------------

pub(crate) fn read_bt_type(system: &Path) -> String {
    let bin = system.join("usr/bin/bt-type");
    if bin.is_file()
        && let Ok(out) = run_command_timeout(Command::new(&bin), "bt-type", SHORT_TOOL_TIMEOUT)
    {
        let t = out.trim().to_owned();
        if !t.is_empty() {
            return t;
        }
    }
    if system.join("var/run/btd/bt-front").exists() {
        return "tesla_btd".into();
    }
    "unknown".into()
}

pub fn is_bt_type_bind_mounted(system: &Path) -> bool {
    fs::read_to_string(system.join("proc/mounts"))
        .map(|m| m.lines().any(|l| l.split_whitespace().nth(1) == Some("/usr/bin/bt-type")))
        .unwrap_or(false)
}

pub fn can_switch_native_bluez(system: &Path, bt_type: &str) -> bool {
    if !system.join("usr/bin/bt-power").exists() {
        return false;
    }
    if is_bt_type_bind_mounted(system) || bt_type.starts_with("bluez-") {
        return true;
    }
    (matches!(bt_type, "qca" | "qca-tcu")
        || system.join("sys/bus/platform/devices/BTQC6595:00").exists())
        && [
            "usr/libexec/bluetooth/bluetoothd",
            "usr/lib/bluetooth/bluetoothd",
            "usr/sbin/bluetoothd",
            "usr/bin/bluetoothd",
            "etc/sv/bluetoothd",
            "service/bluetoothd",
            "etc/service/bluetoothd",
            "var/service/bluetoothd",
        ]
        .iter()
        .any(|p| system.join(p).exists())
}

pub(crate) fn list_hci_adapters(system: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(system.join("sys/class/bluetooth")) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("hci") {
                out.push(name);
            }
        }
    }
    out.sort();
    out
}

#[derive(Default)]
struct BluezParsed {
    adapter_path: Option<String>,
    adapter_name: Option<String>,
    adapter_mac: Option<String>,
    powered: bool,
    discoverable: bool,
    discovering: bool,
    devices: Vec<BluetoothDevice>,
}

fn parse_bluez_managed_objects(text: &str) -> BluezParsed {
    let mut parsed = BluezParsed::default();
    let mut battery_by_path: HashMap<String, u8> = HashMap::new();

    // First pass: capture adapter and devices from `objectpath '/org/bluez/...'` entries.
    let mut chunks: Vec<(&str, &str)> = Vec::new();
    for part in text.split("objectpath '/org/bluez/").skip(1) {
        let Some((rel, rest)) = part.split_once('\'') else { continue };
        let body = rest.split("objectpath '/org/bluez/").next().unwrap_or(rest);
        chunks.push((rel, body));
    }

    for (rel, body) in &chunks {
        let full_path = format!("/org/bluez/{rel}");
        if let Some((_, bat)) = body.split_once("'org.bluez.Battery1':")
            && let Some(pct) = extract_gvariant_u8(bat, "Percentage")
        {
            battery_by_path.insert(full_path, pct.min(100));
        }
    }

    for (rel, body) in &chunks {
        let full_path = format!("/org/bluez/{rel}");
        if let Some((_, ad)) = body.split_once("'org.bluez.Adapter1':")
            && parsed.adapter_path.is_none()
        {
            parsed.adapter_path = Some(full_path.clone());
            parsed.adapter_mac = extract_gvariant_str(ad, "Address");
            parsed.adapter_name = extract_gvariant_str(ad, "Alias").or_else(|| extract_gvariant_str(ad, "Name"));
            parsed.powered = extract_gvariant_bool(ad, "Powered").unwrap_or(false);
            parsed.discoverable = extract_gvariant_bool(ad, "Discoverable").unwrap_or(false);
            parsed.discovering = extract_gvariant_bool(ad, "Discovering").unwrap_or(false);
        }
        if let Some((_, dev)) = body.split_once("'org.bluez.Device1':") {
            let Some(address) = extract_gvariant_str(dev, "Address") else { continue };
            let name = extract_gvariant_str(dev, "Alias")
                .or_else(|| extract_gvariant_str(dev, "Name"))
                .unwrap_or_else(|| address.clone());
            let icon = extract_gvariant_str(dev, "Icon").unwrap_or_else(|| "bluetooth".into());
            let paired = extract_gvariant_bool(dev, "Paired").unwrap_or(false);
            let bonded = extract_gvariant_bool(dev, "Bonded").unwrap_or(paired);
            let trusted = extract_gvariant_bool(dev, "Trusted").unwrap_or(false);
            let connected = extract_gvariant_bool(dev, "Connected").unwrap_or(false);
            let blocked = extract_gvariant_bool(dev, "Blocked").unwrap_or(false);
            let device_class = extract_gvariant_u32(dev, "Class");
            let uuids = extract_gvariant_str_list(dev, "UUIDs");
            let supports_carplay = uuids.iter().any(|u| is_carplay_uuid(u));
            let is_phone = is_phone_device(device_class, &icon) || supports_carplay;
            let rssi = extract_gvariant_i32(dev, "RSSI");
            let battery_percent = battery_by_path.get(&full_path).copied();
            let mac_tail = device_mac_tail(&address);
            if !paired && is_nameless_address_alias(&name, &address) && !is_phone {
                continue;
            }
            parsed.devices.push(BluetoothDevice {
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

    sort_bluetooth_devices(&mut parsed.devices);
    parsed
}

pub fn query_bluetooth_status(
    system: &Path,
    car_a2dp_state: Option<String>,
    car_a2dp_device: Option<String>,
) -> BluetoothStatus {
    let bt_type = read_bt_type(system);
    let can_switch_bluez = can_switch_native_bluez(system, &bt_type);
    let bt_overridden = is_bt_type_bind_mounted(system);
    let hci_adapters = list_hci_adapters(system);
    let btd_front = system.join("var/run/btd/bt-front").exists();

    if let Ok(out) = run_tool(
        system,
        GDBUS_BINS,
        &[
            "call",
            "--system",
            "--dest",
            "org.bluez",
            "--object-path",
            "/",
            "--method",
            "org.freedesktop.DBus.ObjectManager.GetManagedObjects",
        ],
    ) {
        let parsed = parse_bluez_managed_objects(&out);
        if parsed.adapter_path.is_some() {
            return BluetoothStatus {
                available: true,
                simulated: false,
                stack: "bluez".into(),
                bt_type,
                controllable: true,
                powered: parsed.powered,
                discoverable: parsed.discoverable,
                discovering: parsed.discovering,
                scan_remaining_s: 0,
                can_scan: true,
                scan_blocked_reason: None,
                native_stack_coexist: false,
                can_switch_bluez,
                bt_overridden,
                adapter_path: parsed.adapter_path,
                adapter_name: parsed.adapter_name,
                adapter_mac: parsed.adapter_mac,
                hci_adapters,
                car_a2dp_state,
                car_a2dp_device,
                notice: "当前车机支持独立蓝牙管理，可直接控制开关、扫描、配对与设备连接。".into(),
                pairing: None,
                devices: parsed.devices,
                ..Default::default()
            };
        }
    }

    if btd_front || matches!(bt_type.as_str(), "qca" | "qca-tcu" | "bcm" | "tesla_btd") || car_a2dp_state.is_some() {
        return BluetoothStatus {
            available: true,
            simulated: false,
            stack: "tesla_btd".into(),
            bt_type: bt_type.clone(),
            controllable: false,
            powered: true,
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
            notice: "当前车机使用原厂蓝牙通道，为保护蓝牙手机钥匙与免提通话，默认保持只读不接管；请使用原车蓝牙界面配对，或在「EVUI 投屏」按需开启兼容蓝牙。".into(),
            pairing: None,
            devices: Vec::new(),
            ..Default::default()
        };
    }

    BluetoothStatus {
        available: false,
        simulated: false,
        stack: "unavailable".into(),
        bt_type,
        controllable: false,
        can_scan: false,
        can_switch_bluez,
        bt_overridden,
        hci_adapters,
        car_a2dp_state,
        car_a2dp_device,
        notice: "未检测到蓝牙适配器或 D-Bus 蓝牙服务。".into(),
        ..Default::default()
    }
}

fn require_bluez_adapter(system: &Path) -> Result<String, String> {
    let st = query_bluetooth_status(system, None, None);
    if st.stack == "tesla_btd" {
        return Err("当前车机使用原厂蓝牙通道，为保护蓝牙钥匙与通话不支持直接修改，请通过原车设置管理".into());
    }
    st.adapter_path
        .ok_or_else(|| "未检测到可用的系统蓝牙适配器".to_owned())
}

pub(crate) fn valid_bluez_device_path(path: &str) -> bool {
    path.starts_with("/org/bluez/hci")
        && path.contains("/dev_")
        && path.len() <= 80
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_'))
}

pub fn bluetooth_set_power(system: &Path, on: bool) -> Result<String, String> {
    let adapter = require_bluez_adapter(system)?;
    let val = if on { "<true>" } else { "<false>" };
    run_tool(
        system,
        GDBUS_BINS,
        &[
            "call",
            "--system",
            "--dest",
            "org.bluez",
            "--object-path",
            &adapter,
            "--method",
            "org.freedesktop.DBus.Properties.Set",
            "org.bluez.Adapter1",
            "Powered",
            val,
        ],
    )?;
    Ok(if on { "已打开车机蓝牙".into() } else { "已关闭车机蓝牙".into() })
}

pub fn bluetooth_set_discoverable(system: &Path, on: bool) -> Result<String, String> {
    let adapter = require_bluez_adapter(system)?;
    let val = if on { "<true>" } else { "<false>" };
    run_tool(
        system,
        GDBUS_BINS,
        &[
            "call",
            "--system",
            "--dest",
            "org.bluez",
            "--object-path",
            &adapter,
            "--method",
            "org.freedesktop.DBus.Properties.Set",
            "org.bluez.Adapter1",
            "Discoverable",
            val,
        ],
    )?;
    Ok(if on { "蓝牙已设为可被发现".into() } else { "已关闭蓝牙可发现".into() })
}

pub fn bluetooth_scan(system: &Path, on: bool) -> Result<String, String> {
    let adapter = require_bluez_adapter(system)?;
    let method = if on {
        "org.bluez.Adapter1.StartDiscovery"
    } else {
        "org.bluez.Adapter1.StopDiscovery"
    };
    run_tool(
        system,
        GDBUS_BINS,
        &["call", "--system", "--dest", "org.bluez", "--object-path", &adapter, "--method", method],
    )?;
    Ok(if on { "已开始扫描附近蓝牙设备".into() } else { "已停止蓝牙扫描".into() })
}

pub fn bluetooth_device_action(system: &Path, device_path: &str, action: &str) -> Result<String, String> {
    let adapter = require_bluez_adapter(system)?;
    if !valid_bluez_device_path(device_path) {
        return Err("无效的蓝牙设备路径".into());
    }
    match action {
        "connect" => {
            run_tool(
                system,
                GDBUS_BINS,
                &[
                    "call",
                    "--system",
                    "--dest",
                    "org.bluez",
                    "--object-path",
                    device_path,
                    "--method",
                    "org.bluez.Device1.Connect",
                ],
            )?;
            Ok("已发起蓝牙连接".into())
        }
        "disconnect" => {
            run_tool(
                system,
                GDBUS_BINS,
                &[
                    "call",
                    "--system",
                    "--dest",
                    "org.bluez",
                    "--object-path",
                    device_path,
                    "--method",
                    "org.bluez.Device1.Disconnect",
                ],
            )?;
            Ok("已断开蓝牙设备".into())
        }
        "remove" => {
            run_tool(
                system,
                GDBUS_BINS,
                &[
                    "call",
                    "--system",
                    "--dest",
                    "org.bluez",
                    "--object-path",
                    &adapter,
                    "--method",
                    "org.bluez.Adapter1.RemoveDevice",
                    device_path,
                ],
            )?;
            Ok("已移除蓝牙配对设备".into())
        }
        _ => Err("不支持的蓝牙设备操作".into()),
    }
}

// ---------------------------------------------------------------------------
// Audio (PipeWire), Network Interfaces, Backlight, USB, Load & Process RSS
// ---------------------------------------------------------------------------

fn run_wpctl(system: &Path, args: &[&str]) -> Result<String, String> {
    let Some(bin) = find_tool(system, WPCTL_BINS) else {
        return Err("系统未安装 wpctl".into());
    };
    let mut cmd = Command::new(&bin);
    cmd.args(args);
    if system.join("var/run/pipewire/pipewire-0").exists() {
        cmd.env("PIPEWIRE_RUNTIME_DIR", system.join("var/run/pipewire"));
        cmd.env("PIPEWIRE_CONFIG_NAME", "client.conf");
    }
    run_command_timeout(cmd, "wpctl", SHORT_TOOL_TIMEOUT)
}

fn parse_wpctl_volume(text: &str) -> (Option<u8>, bool) {
    // Format: `Volume: 0.45` or `Volume: 0.45 [MUTED]`
    let muted = text.contains("[MUTED]");
    let pct = text
        .split("Volume:")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|s| s.parse::<f64>().ok())
        .map(|v| (v.clamp(0.0, 1.5) * 100.0).round().min(100.0) as u8);
    (pct, muted)
}

pub fn query_audio_status(
    system: &Path,
    car_media_source: Option<String>,
    car_playback_state: Option<String>,
    car_volume_raw: Option<String>,
) -> AudioStatus {
    let pipewire_running = system.join("var/run/pipewire/pipewire-0").exists();
    if let Ok(out) = run_wpctl(system, &["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        let (volume_percent, muted) = parse_wpctl_volume(&out);
        return AudioStatus {
            pipewire_running: true,
            controllable: true,
            volume_percent,
            muted,
            car_media_source,
            car_playback_state,
            car_volume_raw,
            notice: "车机音频通道运行中（仅调节媒体与第三方音频，不拦截原车提示音与告警音）。".into(),
        };
    }
    AudioStatus {
        pipewire_running,
        controllable: false,
        volume_percent: None,
        muted: false,
        car_media_source,
        car_playback_state,
        car_volume_raw,
        notice: if pipewire_running {
            "车机音频服务运行中（当前仅展示媒体状态）。".into()
        } else {
            "未检测到独立音频调节服务，仅展示车机媒体状态。".into()
        },
    }
}

pub fn audio_control(system: &Path, action: &str, volume_percent: Option<u8>) -> Result<String, String> {
    match action {
        "toggle_mute" => {
            run_wpctl(system, &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"])?;
            Ok("已切换媒体静音状态".into())
        }
        "set_volume" => {
            let v = volume_percent.unwrap_or(50).min(100);
            let frac = format!("{:.2}", f64::from(v) / 100.0);
            run_wpctl(system, &["set-volume", "@DEFAULT_AUDIO_SINK@", &frac])?;
            Ok(format!("已将媒体音量设为 {v}%"))
        }
        _ => Err("不支持的音频控制动作".into()),
    }
}

fn collect_interfaces(system: &Path) -> Vec<NetInterfaceInfo> {
    let tracked = [
        ("wlan0", "车机 Wi-Fi"),
        ("ve-evui0", "独立 5 GHz 热点"),
        ("eth0.2", "车机 4G 蜂窝网"),
        ("tailscale0", "Tailscale 组网"),
        ("eth0", "车内以太网"),
    ];
    let mut out = Vec::new();
    for (name, role) in tracked {
        let dir = system.join(format!("sys/class/net/{name}"));
        if !dir.exists() {
            continue;
        }
        let read_trim = |rel: &str| fs::read_to_string(dir.join(rel)).ok().map(|s| s.trim().to_owned());
        let state = read_trim("operstate").unwrap_or_else(|| "unknown".into());
        let mac = read_trim("address").filter(|s| !s.is_empty());
        let mtu = read_trim("mtu").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let rx_bytes = read_trim("statistics/rx_bytes").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let tx_bytes = read_trim("statistics/tx_bytes").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let ipv4 = read_iface_ipv4_under(system, name);
        out.push(NetInterfaceInfo {
            name: name.into(),
            role: role.into(),
            state,
            ipv4,
            mac,
            mtu,
            rx_bytes,
            tx_bytes,
        });
    }
    out
}

fn collect_backlight(system: &Path, display_on: Option<bool>, day_mode: Option<bool>) -> BacklightInfo {
    let dir = system.join("sys/class/backlight");
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            let cur = fs::read_to_string(p.join("brightness"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok());
            let max = fs::read_to_string(p.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok());
            if let (Some(c), Some(m)) = (cur, max)
                && m > 0
            {
                let pct = ((c * 100) / m).min(100) as u8;
                return BacklightInfo {
                    available: true,
                    percent: Some(pct),
                    display_on,
                    day_mode,
                };
            }
        }
    }
    BacklightInfo {
        available: display_on.is_some() || day_mode.is_some(),
        percent: None,
        display_on,
        day_mode,
    }
}

fn collect_usb_devices(system: &Path) -> Vec<UsbDeviceInfo> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(system.join("sys/bus/usb/devices")) else {
        return out;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let bus_id = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_owned();
        if bus_id.is_empty() || bus_id.contains(':') || bus_id.starts_with("usb") {
            continue;
        }
        let read_trim = |f: &str| fs::read_to_string(p.join(f)).ok().map(|s| s.trim().to_owned()).unwrap_or_default();
        let vendor_id = read_trim("idVendor");
        let product_id = read_trim("idProduct");
        if vendor_id.is_empty() || vendor_id.eq_ignore_ascii_case("1d6b") {
            continue;
        }
        let manufacturer = read_trim("manufacturer");
        let raw_product = read_trim("product");
        let product = if raw_product.is_empty() {
            format!("USB 设备 {vendor_id}:{product_id}")
        } else {
            raw_product
        };
        let speed_mbps = read_trim("speed");
        out.push(UsbDeviceInfo {
            bus_id,
            vendor_id,
            product_id,
            manufacturer,
            product,
            speed_mbps,
        });
    }
    out
}

fn read_load_avg(system: &Path) -> [f64; 3] {
    let raw = fs::read_to_string(system.join("proc/loadavg"))
        .or_else(|_| fs::read_to_string("/proc/loadavg"))
        .unwrap_or_default();
    let mut nums = raw.split_whitespace().take(3).filter_map(|s| s.parse::<f64>().ok());
    [
        nums.next().unwrap_or(0.0),
        nums.next().unwrap_or(0.0),
        nums.next().unwrap_or(0.0),
    ]
}

fn read_proc_tree_mb(pid: i32, all_procs: &[crate::procs::Process]) -> u64 {
    let bytes: u64 = std::iter::once(pid)
        .chain(crate::procs::below(pid, all_procs))
        .filter_map(crate::procs::memory_of)
        .sum();
    if bytes > 0 {
        return bytes.div_ceil(1024 * 1024);
    }
    let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:")
            && let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
        {
            return kb.div_ceil(1024);
        }
    }
    0
}

pub fn collect_system_resources(
    system: &Path,
    simulated: bool,
    sim_audio: Option<AudioStatus>,
    media_dvs: &BTreeMap<String, String>,
    display_on: Option<bool>,
    day_mode: Option<bool>,
    native_procs: Vec<(String, i32)>,
) -> SystemResourcesSnapshot {
    let audio = if let Some(sa) = sim_audio {
        sa
    } else {
        query_audio_status(
            system,
            media_dvs
                .get("GUI_mediaNowPlayingSource")
                .or_else(|| media_dvs.get("MEDIA_audioSource"))
                .cloned(),
            media_dvs.get("MEDIA_playbackState").cloned(),
            media_dvs.get("MEDIA_volume").cloned(),
        )
    };

    let mut interfaces = collect_interfaces(system);
    let mut usb_devices = collect_usb_devices(system);
    let mut backlight = collect_backlight(system, display_on, day_mode);
    let mut load_avg = read_load_avg(system);

    let all_procs = crate::procs::all();
    let self_pid = std::process::id() as i32;
    let mut processes = vec![ServiceProcInfo {
        name: "evuios-daemon".into(),
        pid: self_pid,
        rss_mb: crate::procs::memory_of(self_pid)
            .map(|b| b.div_ceil(1024 * 1024))
            .unwrap_or_else(|| read_proc_tree_mb(self_pid, &[])),
    }];
    for (app_id, pid) in native_procs {
        processes.push(ServiceProcInfo {
            name: app_id,
            pid,
            rss_mb: read_proc_tree_mb(pid, &all_procs),
        });
    }

    if simulated && interfaces.is_empty() {
        interfaces = vec![
            NetInterfaceInfo {
                name: "wlan0".into(),
                role: "车机 Wi-Fi".into(),
                state: "up".into(),
                ipv4: Some("192.0.2.108".into()),
                mac: Some("dc:fe:18:aa:bb:cc".into()),
                mtu: 1500,
                rx_bytes: 184_320_000,
                tx_bytes: 29_440_000,
            },
            NetInterfaceInfo {
                name: "ve-evui0".into(),
                role: "独立 5 GHz 热点".into(),
                state: "up".into(),
                ipv4: Some("192.168.49.1".into()),
                mac: Some("fe:fe:18:aa:bb:cc".into()),
                mtu: 1500,
                rx_bytes: 62_100_000,
                tx_bytes: 410_500_000,
            },
            NetInterfaceInfo {
                name: "eth0.2".into(),
                role: "车机 4G 蜂窝网".into(),
                state: "up".into(),
                ipv4: Some("192.168.20.2".into()),
                mac: None,
                mtu: 1430,
                rx_bytes: 512_000_000,
                tx_bytes: 68_200_000,
            },
        ];
        usb_devices = vec![
            UsbDeviceInfo {
                bus_id: "1-1".into(),
                vendor_id: "0781".into(),
                product_id: "5583".into(),
                manufacturer: "SanDisk".into(),
                product: "TeslaCam USB 3.2 Drive".into(),
                speed_mbps: "5000".into(),
            },
            UsbDeviceInfo {
                bus_id: "2-1".into(),
                vendor_id: "045e".into(),
                product_id: "02ea".into(),
                manufacturer: "Microsoft".into(),
                product: "Xbox One Controller".into(),
                speed_mbps: "12".into(),
            },
        ];
        if backlight.percent.is_none() {
            backlight = BacklightInfo {
                available: true,
                percent: Some(68),
                display_on: display_on.or(Some(true)),
                day_mode: day_mode.or(Some(false)),
            };
        }
        if load_avg == [0.0, 0.0, 0.0] {
            load_avg = [0.64, 0.58, 0.52];
        }
    }

    SystemResourcesSnapshot {
        simulated,
        load_avg,
        audio,
        interfaces,
        backlight,
        usb_devices,
        processes,
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_root(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "evuios-sysres-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_exec(path: &Path, script: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn parses_connman_gdbus_iw_scan_and_detects_dfs_conflict() {
        let connman_out = r#"([('/net/connman/service/wifi_aabb_486f6d65_managed_psk', {'Type': <'wifi'>, 'Name': <'Home-5G'>, 'State': <'online'>, 'Favorite': <true>, 'Strength': <byte 0x54>, 'Security': <['psk']>}), ('/net/connman/service/wifi_aabb_4775657374_managed_none', {'Type': <'wifi'>, 'Name': <'Guest-5G'>, 'State': <'idle'>, 'Favorite': <false>, 'Strength': <byte 0x46>, 'Security': <['none']>})],)"#;
        let nets = parse_connman_services_gdbus(connman_out);
        assert_eq!(nets.len(), 2);
        assert_eq!(nets[0].ssid, "Home-5G");
        assert!(nets[0].connected && nets[0].favorite && nets[0].strength == 84 && nets[0].security == "psk");
        assert_eq!(nets[1].ssid, "Guest-5G");
        assert_eq!(nets[1].security, "none");

        let phy = "\t\tFrequencies:\n\t\t\t* 5180 MHz [36] (20.0 dBm)\n\t\t\t* 5260 MHz [52] (20.0 dBm) (radar detection)\n\t\t\t* 5745 MHz [149] (30.0 dBm)\n\tvalid interface combinations:\n\t\t * #{ managed } <= 1, #{ AP } <= 1,\n\t\t   total <= 2, #channels <= 1\n\tHT Capability overrides:\n";
        let (ch, dfs) = parse_iw_phy_concurrency_and_dfs(phy);
        assert_eq!(ch, 1);
        assert_eq!(dfs, vec![5260]);

        let scan = "BSS aa:bb:cc:dd:ee:01(on wlan0)\n\tfreq: 5260\n\tsignal: -55.00 dBm\n\tSSID: Home-5G\nBSS aa:bb:cc:dd:ee:02(on wlan0)\n\tfreq: 5745\n\tsignal: -60.00 dBm\n\tSSID: Guest-5G\n";
        let rf = parse_iw_scan_dump(scan, &dfs);
        assert!(rf["Home-5G"].is_dfs);
        assert!(!rf["Guest-5G"].is_dfs);

        let st = WifiStatus {
            available: true,
            powered: true,
            connected: true,
            concurrent_channels: 1,
            ssid: Some("Home-5G".into()),
            frequency_mhz: 5260,
            channel: 52,
            band: "5 GHz".into(),
            is_dfs: true,
            ..Default::default()
        };
        let adv = compute_hotspot_advice(&st, None);
        assert_eq!(adv.code, "blocked_dfs");
        assert!(adv.can_disconnect_for_5g);
    }

    #[test]
    fn parses_bluez_objects_and_protects_tesla_btd() {
        let gdbus_out = r#"({objectpath '/org/bluez/hci0': {'org.bluez.Adapter1': {'Address': <'58:55:CA:1A:EE:01'>, 'Alias': <'Tesla-BT'>, 'Powered': <true>, 'Discoverable': <false>, 'Discovering': <false>}}, objectpath '/org/bluez/hci0/dev_11_22_33_44_55_66': {'org.bluez.Device1': {'Address': <'11:22:33:44:55:66'>, 'Alias': <'My iPhone'>, 'Icon': <'phone'>, 'Class': <uint32 5898764>, 'Paired': <true>, 'Bonded': <true>, 'Trusted': <true>, 'Connected': <true>, 'Blocked': <false>, 'UUIDs': <['00000000-deca-fade-deca-deafdecacaff', '0000111e-0000-1000-8000-00805f9b34fb']>, 'RSSI': <int16 -52>}, 'org.bluez.Battery1': {'Percentage': <byte 0x58>}}, objectpath '/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF': {'org.bluez.Device1': {'Address': <'AA:BB:CC:DD:EE:FF'>, 'Alias': <'AA-BB-CC-DD-EE-FF'>, 'Paired': <false>, 'Trusted': <false>, 'Connected': <false>, 'RSSI': <int16 -85>}}},)"#;
        let parsed = parse_bluez_managed_objects(gdbus_out);
        assert_eq!(parsed.adapter_path.as_deref(), Some("/org/bluez/hci0"));
        assert!(parsed.powered);
        // Unnamed BLE beacon (alias == MAC) is filtered out while the CarPlay iPhone is retained.
        assert_eq!(parsed.devices.len(), 1);
        assert_eq!(parsed.devices[0].name, "My iPhone");
        assert_eq!(parsed.devices[0].battery_percent, Some(88));
        assert_eq!(parsed.devices[0].rssi, Some(-52));
        assert_eq!(parsed.devices[0].device_class, Some(5_898_764));
        assert!(parsed.devices[0].is_phone);
        assert!(parsed.devices[0].bonded);
        assert!(!parsed.devices[0].blocked);
        assert!(parsed.devices[0].supports_carplay);
        assert_eq!(parsed.devices[0].mac_tail, "55:66");

        // On proprietary btd cars, Bluetooth is reported read-only and write commands are refused.
        let root = temp_root("btd");
        fs::create_dir_all(root.join("var/run/btd")).unwrap();
        fs::write(root.join("var/run/btd/bt-front"), "qca\n").unwrap();
        let st = query_bluetooth_status(&root, Some("Connected".into()), Some("Owner Phone".into()));
        assert_eq!(st.stack, "tesla_btd");
        assert!(!st.controllable);
        assert_eq!(st.car_a2dp_device.as_deref(), Some("Owner Phone"));
        assert!(bluetooth_set_power(&root, false).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sim_resources_supports_scan_pair_and_passkey_confirmation() {
        let mut sim = SimResources::default();
        assert!(!sim.bluetooth.discovering);
        let msg = sim.bt_scan(true);
        assert!(msg.contains("90"));
        assert!(sim.bluetooth.discovering);
        assert_eq!(sim.bluetooth.scan_remaining_s, 90);
        let target = sim
            .bluetooth
            .devices
            .iter()
            .find(|d| !d.paired && d.supports_carplay)
            .expect("simulated scan should reveal an unpaired CarPlay iPhone")
            .path
            .clone();

        let pair_msg = sim.bt_device(&target, "pair").unwrap();
        assert!(pair_msg.contains("482 917"));
        let prompt = sim.bluetooth.pairing.as_ref().expect("passkey prompt active");
        assert_eq!(prompt.stage, "confirm_passkey");
        assert_eq!(prompt.passkey.as_deref(), Some("482917"));

        // Reject first, then retry and accept.
        sim.bt_confirm_passkey(false).unwrap();
        assert!(sim.bluetooth.pairing.is_none());
        assert!(!sim.bluetooth.devices.iter().find(|d| d.path == target).unwrap().paired);

        sim.bt_device(&target, "pair").unwrap();
        let ok_msg = sim.bt_confirm_passkey(true).unwrap();
        assert!(ok_msg.contains("信任"));
        let dev = sim.bluetooth.devices.iter().find(|d| d.path == target).unwrap();
        assert!(dev.paired && dev.bonded && dev.trusted && dev.connected);
        assert_eq!(sim.bluetooth.pairing.as_ref().unwrap().stage, "done");
    }

    #[test]
    fn wifi_connect_writes_0600_connman_config_and_invokes_gdbus() {
        let root = temp_root("wifi-conn");
        let log = root.join("calls.log");
        write_exec(
            &root.join("usr/bin/gdbus"),
            &format!("#!/bin/sh\necho \"$@\" >> \"{}\"\nexit 0\n", log.display()),
        );
        wifi_connect(&root, Some("wifi_abc_managed_psk"), Some("MyHome5G"), Some("secret1234")).unwrap();
        let cfg_path = connman_config_path(&root, "MyHome5G");
        let cfg = fs::read_to_string(&cfg_path).unwrap();
        assert!(cfg.contains(&format!("SSID = {}", hex::encode("MyHome5G"))) && cfg.contains("Passphrase = secret1234"));
        let mode = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let calls = fs::read_to_string(&log).unwrap();
        assert!(calls.contains("net.connman.Service.Connect"));

        wifi_forget(&root, "wifi_abc_managed_psk", Some("MyHome5G")).unwrap();
        assert!(!cfg_path.exists());

        // When gdbus returns a real D-Bus error (and connmanctl is absent), preserve the real error
        // and clean up the freshly written .config file.
        write_exec(
            &root.join("usr/bin/gdbus"),
            "#!/bin/sh\necho 'Error: net.connman.Error.InvalidKey' >&2\nexit 1\n",
        );
        let err = wifi_connect(&root, Some("wifi_abc_managed_psk"), Some("BadPassNet"), Some("wrongpass1")).unwrap_err();
        assert!(err.contains("InvalidKey"), "must preserve real gdbus error, got: {err}");
        assert!(!connman_config_path(&root, "BadPassNet").exists());

        // GKeyFile escaping and ssid-less forget via hex-encoded ConnMan service_id.
        assert_eq!(escape_gkeyfile_string(" plain "), "\\splain\\s");
        assert_eq!(escape_gkeyfile_string("a\\b c"), "a\\\\b c");
        let hex_ssid = hex::encode("CafeNet");
        let svc_id = format!("wifi_aabbccddeeff_{hex_ssid}_managed_psk");
        write_exec(&root.join("usr/bin/gdbus"), "#!/bin/sh\nexit 0\n");
        wifi_connect(&root, Some(&svc_id), Some("CafeNet"), Some(" pass\\123 ")).unwrap();
        let cafe_cfg = connman_config_path(&root, "CafeNet");
        assert!(fs::read_to_string(&cafe_cfg).unwrap().contains("Passphrase = \\spass\\\\123\\s\n"));
        write_exec(
            &root.join("usr/bin/gdbus"),
            "#!/bin/sh\necho 'Error: net.connman.Error.NotSupported' >&2\nexit 1\n",
        );
        wifi_forget(&root, &svc_id, None).unwrap();
        assert!(!cafe_cfg.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn parses_wpctl_volume_and_collects_usb_and_interfaces() {
        assert_eq!(parse_wpctl_volume("Volume: 0.45\n"), (Some(45), false));
        assert_eq!(parse_wpctl_volume("Volume: 0.72 [MUTED]\n"), (Some(72), true));

        let root = temp_root("res");
        fs::create_dir_all(root.join("sys/class/net/eth0.2/statistics")).unwrap();
        fs::write(root.join("sys/class/net/eth0.2/operstate"), "up\n").unwrap();
        fs::write(root.join("sys/class/net/eth0.2/mtu"), "1430\n").unwrap();
        fs::write(root.join("sys/class/net/eth0.2/statistics/rx_bytes"), "1024\n").unwrap();
        fs::write(root.join("sys/class/net/eth0.2/statistics/tx_bytes"), "2048\n").unwrap();

        fs::create_dir_all(root.join("sys/bus/usb/devices/1-1")).unwrap();
        fs::write(root.join("sys/bus/usb/devices/1-1/idVendor"), "0781\n").unwrap();
        fs::write(root.join("sys/bus/usb/devices/1-1/idProduct"), "5583\n").unwrap();
        fs::write(root.join("sys/bus/usb/devices/1-1/manufacturer"), "SanDisk\n").unwrap();
        fs::write(root.join("sys/bus/usb/devices/1-1/product"), "Extreme SSD\n").unwrap();
        fs::write(root.join("sys/bus/usb/devices/1-1/speed"), "5000\n").unwrap();

        let snap = collect_system_resources(&root, false, None, &BTreeMap::new(), Some(true), Some(false), vec![]);
        assert_eq!(snap.interfaces.len(), 1);
        assert_eq!(snap.interfaces[0].mtu, 1430);
        assert_eq!(snap.usb_devices.len(), 1);
        assert_eq!(snap.usb_devices[0].product, "Extreme SSD");
        let _ = fs::remove_dir_all(root);
    }
}
