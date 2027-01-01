//! Persistent BlueZ D-Bus session, `DisplayYesNo` pairing agent, and Tesla dual-stack coexistence.
//!
//! Why this replaces one-shot `gdbus` calls:
//! 1. BlueZ `Adapter1.StartDiscovery` is scoped to the calling D-Bus connection — a subprocess like
//!    `gdbus` exits immediately and `bluetoothd` cancels discovery milliseconds later. Keeping one
//!    persistent `zbus::Connection` inside `Core` keeps discovery alive cleanly for up to 90 s.
//! 2. Real iPhone pairing requires an `org.bluez.Agent1` (`DisplayYesNo`) when standalone BlueZ owns
//!    the adapter so the owner can verify the 6-digit numeric comparison passkey on the car screen,
//!    followed by `Device1.Trusted = true` + `Device1.Connect()`.
//! 3. On Tesla firmware where `com.tesla.BluetoothStack` coexists on the same BlueZ adapter MAC, we
//!    cooperate via `setIncomingConnectionMode("phone", true)` / `startDiscovery` / `stopDiscovery`
//!    and avoid stealing the default BlueZ agent from Tesla's native UI.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use crate::sys_resources::{
    self, BluetoothPairingPrompt, BluetoothStatus,
};

#[cfg(target_os = "linux")]
use crate::sys_resources::{
    BluetoothDevice, device_mac_tail, is_carplay_uuid, is_nameless_address_alias, is_phone_device,
    list_hci_adapters, read_bt_type, sort_bluetooth_devices, valid_bluez_device_path,
};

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
    scan_used_bluez: bool,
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
            if expired_terminal || stuck_trusting {
                self.pairing = None;
                self.pairing_updated_at = None;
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
        car_a2dp_state: Option<String>,
        car_a2dp_device: Option<String>,
        driving_blocked: Option<String>,
    ) -> BluetoothStatus {
        let can_scan = driving_blocked.is_none();
        // Safety guard: if the car shifts out of Park while our managed scan is running, stop it.
        if !can_scan && self.state.lock().unwrap().scan_deadline.is_some() {
            let _ = self.stop_scan_inner(system_root).await;
        }

        #[cfg(target_os = "linux")]
        if system_root == Path::new("/")
            && let Ok(mut st) = self
                .query_linux_status(system_root, car_a2dp_state.clone(), car_a2dp_device.clone())
                .await
        {
            let mut g = self.state.lock().unwrap();
            st.scan_remaining_s = g.scan_remaining_s();
            if st.scan_remaining_s > 0 {
                st.discovering = true;
            }
            st.can_scan = st.controllable && can_scan;
            st.scan_blocked_reason = if st.controllable { driving_blocked } else { None };
            st.pairing = g.current_pairing();
            return st;
        }

        // Sandbox / macOS / non-root fallback: run read-only `sys_resources` probe.
        let sys = system_root.to_path_buf();
        let mut st = tokio::task::spawn_blocking(move || {
            sys_resources::query_bluetooth_status(&sys, car_a2dp_state, car_a2dp_device)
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
            let mut fast_err: Option<String> = None;

            match self.get_conn().await {
                Ok(conn) => {
                    if let Some(prev_path) = prev_pair {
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
                        Ok((adapter_path, adapter_mac, _)) => {
                            if tesla_stack_coexists(&conn, system_root, adapter_mac.as_deref()).await {
                                if !on {
                                    return Err("当前车机蓝牙电源由原车系统统一管理，请在原车中控蓝牙开关中操作，避免与原车蓝牙冲突".into());
                                }
                                let currently_on = get_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Powered")
                                    .await
                                    .unwrap_or(false);
                                if currently_on {
                                    return Ok("车机蓝牙已处于开启状态".into());
                                }
                                // Safe recovery path: try soft power-on first, then verify it did not wedge in `off-enabling`.
                                match set_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Powered", true).await {
                                    Ok(()) => {
                                        tokio::time::sleep(Duration::from_millis(1200)).await;
                                        let powered_now = get_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Powered")
                                            .await
                                            .unwrap_or(false);
                                        if powered_now {
                                            let _ = tesla_set_incoming_phone_mode(&conn, true).await;
                                            return Ok("已恢复开启车机蓝牙".into());
                                        }
                                    }
                                    Err(e) => fast_err = Some(e),
                                }
                            } else {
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
                        }
                        Err(e) if on => fast_err = Some(e),
                        Err(e) => return Err(e),
                    }
                }
                Err(e) if on => fast_err = Some(e),
                Err(e) => return Err(e),
            }

            if on {
                let bt_type = read_bt_type(Path::new("/"));
                if bt_type.starts_with("bluez-") {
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
            let (adapter_path, adapter_mac, bluez_owner) = self.resolve_bluez_adapter(&conn, system_root).await?;
            let coexist = tesla_stack_coexists(&conn, system_root, adapter_mac.as_deref()).await;
            if on {
                if coexist {
                    let _ = tesla_set_incoming_phone_mode(&conn, true).await;
                } else {
                    self.ensure_agent_registered(&conn, &bluez_owner).await;
                }
                // Ensure `Pairable` is also on so phone-initiated pairing is never rejected immediately.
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
            let conn = self.get_conn().await?;
            let (adapter_path, adapter_mac, bluez_owner) = self.resolve_bluez_adapter(&conn, system_root).await?;
            let powered = get_dbus_bool_prop(&conn, &adapter_path, "org.bluez.Adapter1", "Powered")
                .await
                .unwrap_or(true);
            if !powered {
                return Err("车机蓝牙当前未开启，请先点击「恢复开启蓝牙」或在原车蓝牙界面打开".into());
            }
            let coexist = tesla_stack_coexists(&conn, system_root, adapter_mac.as_deref()).await;

            // Cancel any previous timer before starting a fresh 90 s scan window.
            self.clear_scan_timer();

            if coexist {
                // Enable incoming phone discovery/pairing cleanly via Tesla's `btd`, but NEVER
                // call `com.tesla.BluetoothStack.startDiscovery()`/`stopDiscovery()`: that shares
                // `btd`'s single D-Bus sender and collides with `qtcar-bluetooth`'s own scan state
                // machine. Calling `Adapter1.StartDiscovery()` on EvuiOS's own persistent D-Bus
                // connection uses BlueZ's per-client reference-counted discovery cleanly.
                let _ = tesla_set_incoming_phone_mode(&conn, true).await;
            } else {
                self.ensure_agent_registered(&conn, &bluez_owner).await;
            }

            // Do NOT call `SetDiscoveryFilter` here: Tesla's `/etc/bluetooth/main.conf` sets
            // `ControllerMode = bredr` and `btd` leaves `current_discovery_filter == NULL`.
            // Keeping the adapter filter untouched avoids any filter clash with Tesla's `btd`.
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
                // In BlueZ, `InProgress` is per D-Bus sender — our own connection already holds
                // an active discovery session, so keep `used_bluez = true` and refresh the timer.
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
                g.scan_used_bluez = false;
                g.scan_timer = None;
                g.emit_changed();
            });

            {
                let mut g = self.state.lock().unwrap();
                g.scan_deadline = Some(Instant::now() + Duration::from_secs(SCAN_TIMEOUT_SECS));
                g.scan_used_bluez = true;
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
            if !valid_bluez_device_path(device_path) {
                return Err("无效的蓝牙设备路径".into());
            }
            let conn = self.get_conn().await?;
            let (adapter_path, adapter_mac, bluez_owner) = self.resolve_bluez_adapter(&conn, system_root).await?;
            let coexist = tesla_stack_coexists(&conn, system_root, adapter_mac.as_deref()).await;

            return match action {
                "pair" => {
                    self.start_async_pair(conn, device_path.to_owned(), coexist, bluez_owner).await
                }
                "connect" => {
                    if coexist {
                        let _ = tesla_set_incoming_phone_mode(&conn, true).await;
                    }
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

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn clear_scan_timer(&self) {
        let mut g = self.state.lock().unwrap();
        if let Some(h) = g.scan_timer.take() {
            h.abort();
        }
        g.scan_deadline = None;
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
        g.set_pairing(None);
        g.active_pair_path.take()
    }

    async fn stop_scan_inner(&self, system_root: &Path) -> Result<String, String> {
        let (used_bluez, adapter_opt) = {
            let mut g = self.state.lock().unwrap();
            if let Some(h) = g.scan_timer.take() {
                h.abort();
            }
            g.scan_deadline = None;
            let b = std::mem::take(&mut g.scan_used_bluez);
            let a = g.scan_adapter_path.take();
            (b, a)
        };

        #[cfg(target_os = "linux")]
        if system_root == Path::new("/") {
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

        let _ = (used_bluez, adapter_opt);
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
        car_a2dp_state: Option<String>,
        car_a2dp_device: Option<String>,
    ) -> Result<BluetoothStatus, String> {
        let bt_type = read_bt_type(system_root);
        let hci_adapters = list_hci_adapters(system_root);
        let btd_front = system_root.join("var/run/btd/bt-front").exists();

        let conn = self.get_conn().await?;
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
            // Choose the exact front-cabin adapter from `/var/run/btd/bt-front` when available,
            // falling back to the lowest-numbered `Adapter1` (`/org/bluez/hci0`, ...).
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
                    });
                }
            }

            if adapter_path.is_some() {
                let _ = owner;
                sort_bluetooth_devices(&mut devices);
                // Read-only status queries MUST NEVER register or steal BlueZ's Default Agent.
                let coexist = tesla_stack_coexists(&conn, system_root, adapter_mac.as_deref()).await;
                self.state.lock().unwrap().device_cache = cache;
                let notice = if coexist {
                    "当前与原车蓝牙协同运行：电源开关由原车中控统一管理，这里可直接查看、连接和扫描附近设备。".into()
                } else {
                    "当前支持独立蓝牙管理：可直接开关、扫描、核对 6 位配对码并连接无线 CarPlay 手机。".into()
                };
                let can_switch_bluez = sys_resources::can_switch_native_bluez(system_root, &bt_type);
                let bt_overridden = sys_resources::is_bt_type_bind_mounted(system_root);
                return Ok(BluetoothStatus {
                    available: true,
                    simulated: false,
                    stack: "bluez".into(),
                    bt_type,
                    controllable: true,
                    powered,
                    discoverable,
                    discovering,
                    scan_remaining_s: 0,
                    can_scan: true,
                    scan_blocked_reason: None,
                    native_stack_coexist: coexist,
                    can_switch_bluez,
                    bt_overridden,
                    adapter_path,
                    adapter_name,
                    adapter_mac,
                    hci_adapters,
                    car_a2dp_state,
                    car_a2dp_device,
                    notice,
                    pairing: None,
                    devices,
                });
            }
        }

        if btd_front || matches!(bt_type.as_str(), "qca" | "qca-tcu" | "bcm" | "tesla_btd") || car_a2dp_state.is_some() {
            return Ok(BluetoothStatus {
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
                can_switch_bluez: sys_resources::can_switch_native_bluez(system_root, &bt_type),
                bt_overridden: sys_resources::is_bt_type_bind_mounted(system_root),
                adapter_path: None,
                adapter_name: Some("原车蓝牙系统".into()),
                adapter_mac: None,
                hci_adapters,
                car_a2dp_state,
                car_a2dp_device,
                notice: "当前车机使用原厂蓝牙通道，为保护蓝牙手机钥匙与免提通话，默认保持只读不接管；请使用原车蓝牙界面配对，或在「EVUI 投屏」按需开启兼容蓝牙。".into(),
                pairing: None,
                devices: Vec::new(),
            });
        }

        Ok(BluetoothStatus {
            available: false,
            simulated: false,
            stack: "unavailable".into(),
            can_switch_bluez: sys_resources::can_switch_native_bluez(system_root, &bt_type),
            bt_overridden: sys_resources::is_bt_type_bind_mounted(system_root),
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
        if comm == "qtcar-bluetooth" || comm.starts_with("qtcar-bluetoot") {
            return true;
        }
        if let Ok(cmd) = std::fs::read(e.path().join("cmdline"))
            && cmd.windows(b"qtcar-bluetooth".len()).any(|w| w == b"qtcar-bluetooth")
        {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
async fn tesla_stack_coexists(
    conn: &zbus::Connection,
    system_root: &Path,
    bluez_mac: Option<&str>,
) -> bool {
    // 1. If Tesla's native D-Bus Bluetooth service owns a bus name, treat it as coexisting
    //    unconditionally — never steal the default BlueZ Agent or power-cycle `Adapter1.Powered`
    //    even if a firmware revision renames `/BluetoothStack` or `adapterAddress`.
    if get_dbus_name_owner(conn, "com.tesla.BluetoothStack").await.is_some() {
        return true;
    }
    // 2. If `qtcar-bluetooth` is live on this car, Tesla's native UI owns the radio & pairing UI.
    let _ = bluez_mac;
    is_qtcar_bluetooth_running(system_root)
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
        let _ = std::fs::remove_dir_all(&root);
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
            }));
            g.handle_pair_error(path.into(), "iPhone 17".into(), "11:22:33:44:55:66".into(), "配对失败".into());
            assert_eq!(
                g.pairing.as_ref().and_then(|p| p.error.as_deref()),
                Some("确认超时（35 秒），请重新点击配对")
            );
        }
    }
}
