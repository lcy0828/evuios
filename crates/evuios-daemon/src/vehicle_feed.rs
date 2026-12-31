//! Root-only live vehicle feed & OS service socket (`<run_root>/vehicle-feed.sock`) for privileged
//! native services such as `evui.connect`.
//!
//! Streams:
//! - Core vehicle telemetry (`gear`, `speed_kph`, `soc_percent`, `day_mode`, `ui_popup`, `driver_alert`, WGS-84 `gps`)
//! - Unified `cabin` projection & digital-cluster signals (cameras, blind-spot side, gear strip, turn signals,
//!   RHD, MPH/KPH, Autopilot, cruise/speed-limit, range, energy/capacity, power, temps, A2DP & native media state)
//! - OS overlay stacking state (`os_overlay`: true when EvuiOS quick-control panel or web window is open)
//! - OS Bluetooth stack topology (`bt_type`, `can_switch_bluez`, `bt_overridden`)
//! - Physical steering-wheel key events (`next`, `prev`, `play_pause`, `voice_long`, `call_accept`, `call_reject`)
//!
//! Accepts per-client commands (with automatic RAII cleanup on disconnect):
//! - `{"cmd":"wheel_state","voice_capture":bool,"phone_state":"none"|"ringing"|"active","prompt_playing":bool}`
//! - `{"cmd":"projection_active","active":bool}` (switches companion D-Bus sampling between 250ms active & 2s idle)
//! - `{"cmd":"switch_bluetooth_audio"}` (switches Tesla media player to phone Bluetooth source)
//! - `{"cmd":"pause_native_media"}` (non-toggling pause of conflicting Tesla native streaming media)
//! - `{"cmd":"set_bluez_stack","enable":bool}` (delegates RAM-only BlueZ stack switch to EvuiOS `BluetoothManager`)

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use evuios_vehicle::{Snapshot, VehicleService};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::core::Core;

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum ClientCmd {
    VoiceCapture {
        active: bool,
    },
    WheelState {
        #[serde(default)]
        voice_capture: bool,
        #[serde(default)]
        phone_state: String,
        #[serde(default)]
        prompt_playing: bool,
    },
    ProjectionActive {
        active: bool,
    },
    SwitchBluetoothAudio,
    PauseNativeMedia,
    SetBluezStack {
        enable: bool,
    },
}

#[derive(Clone, Default)]
struct ClientWheelState {
    voice_capture: bool,
    phone_state: &'static str,
    prompt_playing: bool,
    projection_active: bool,
}

fn normalize_phone(s: &str) -> &'static str {
    match s {
        "ringing" => "ringing",
        "active" => "active",
        _ => "none",
    }
}

struct WheelRegistry {
    next_id: AtomicU64,
    clients: Mutex<BTreeMap<u64, ClientWheelState>>,
}

impl WheelRegistry {
    fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            clients: Mutex::new(BTreeMap::new()),
        }
    }

    fn sync(&self, vehicle: &VehicleService) {
        let g = self.clients.lock().unwrap();
        let voice = g.values().any(|s| s.voice_capture);
        let prompt = g.values().any(|s| s.prompt_playing);
        let proj = g.values().any(|s| s.projection_active);
        let phone = if g.values().any(|s| s.phone_state == "ringing") {
            "ringing"
        } else if g.values().any(|s| s.phone_state == "active") {
            "active"
        } else {
            "none"
        };
        drop(g);
        vehicle.set_wheel_state(voice, phone, prompt);
        vehicle.set_cabin_fast(proj);
    }
}

struct ClientGuard {
    id: u64,
    vehicle: Arc<VehicleService>,
    registry: Arc<WheelRegistry>,
}

impl ClientGuard {
    fn new(vehicle: Arc<VehicleService>, registry: Arc<WheelRegistry>) -> Self {
        let id = registry.next_id.fetch_add(1, Ordering::Relaxed);
        Self { id, vehicle, registry }
    }

    fn update(&self, state: ClientWheelState) {
        self.registry.clients.lock().unwrap().insert(self.id, state);
        self.registry.sync(&self.vehicle);
    }
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        if self.registry.clients.lock().unwrap().remove(&self.id).is_some() {
            self.registry.sync(&self.vehicle);
        }
    }
}

fn peer_is_root_or_self(stream: &UnixStream) -> bool {
    let Ok(cred) = stream.peer_cred() else { return false };
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    cred.uid() == 0 || cred.uid() == unsafe { libc::geteuid() }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct OsFeedContext {
    os_overlay: bool,
    bt_type: String,
    can_switch_bluez: bool,
    bt_overridden: bool,
}

fn sample_os_context(core: Option<&Core>, topo: &crate::bluetooth::BtTopology) -> OsFeedContext {
    let os_overlay = core.is_some_and(|c| c.statusbar.is_panel_open() || c.windows.active().is_some());
    OsFeedContext {
        os_overlay,
        bt_type: topo.bt_type.clone(),
        can_switch_bluez: topo.can_switch_bluez,
        bt_overridden: topo.bt_overridden,
    }
}

fn telemetry_line(s: &Snapshot, ctx: &OsFeedContext) -> String {
    format!(
        "{}\n",
        json!({
            "type": "telemetry",
            "connected": s.connected && !s.stale,
            "gear": s.gear,
            "speed_kph": s.speed_kph,
            "soc_percent": s.soc_percent,
            "day_mode": s.day_mode,
            "ui_popup": s.ui_popup,
            "driver_alert": s.driver_alert,
            "driver_alert_mask": s.driver_alert_mask,
            "gps": s.gps,
            "cabin": s.cabin,
            "os_overlay": ctx.os_overlay,
            "bt_type": ctx.bt_type,
            "can_switch_bluez": ctx.can_switch_bluez,
            "bt_overridden": ctx.bt_overridden,
        })
    )
}

/// Bind `<run_root>/vehicle-feed.sock` (`0600`) and spawn the accept loop with full [`Core`] OS context.
pub fn listen(core: &Arc<Core>) -> std::io::Result<()> {
    listen_inner(&core.cfg.run_root.join("vehicle-feed.sock"), core.vehicle.clone(), Some(core.clone()))
}

pub fn listen_at(path: &Path, vehicle: Arc<VehicleService>) -> std::io::Result<()> {
    listen_inner(path, vehicle, None)
}

fn listen_inner(path: &Path, vehicle: Arc<VehicleService>, core: Option<Arc<Core>>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let registry = Arc::new(WheelRegistry::new());
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) if peer_is_root_or_self(&stream) => {
                    tokio::spawn(serve_client(stream, vehicle.clone(), core.clone(), registry.clone()));
                }
                Ok(_) => {
                    tracing::warn!("refused non-root client on vehicle-feed.sock");
                }
                Err(e) => {
                    tracing::warn!(%e, "vehicle-feed accept failed");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    });
    Ok(())
}

async fn serve_client(
    stream: UnixStream,
    vehicle: Arc<VehicleService>,
    core: Option<Arc<Core>>,
    registry: Arc<WheelRegistry>,
) {
    let mut watch = vehicle.watch();
    let mut keys = vehicle.media_keys();
    let mut proj_events = core.as_ref().map(|c| c.statusbar.subscribe_projection_events());
    let (bt_done_tx, mut bt_done_rx) =
        tokio::sync::mpsc::unbounded_channel::<(bool, Result<String, String>, crate::bluetooth::BtTopology)>();
    let guard = ClientGuard::new(vehicle.clone(), registry);
    let mut current = ClientWheelState {
        voice_capture: false,
        phone_state: "none",
        prompt_playing: false,
        projection_active: false,
    };
    let (rd, mut wr) = stream.into_split();
    let mut lines = BufReader::new(rd).lines();

    let mut topo = match &core {
        Some(c) => match c.bluetooth.cached_topology() {
            Some(t) => t,
            None => c.bluetooth.refresh_topology(&c.cfg.system_root).await,
        },
        None => crate::bluetooth::BtTopology::default(),
    };
    let mut topo_tick = tokio::time::interval(std::time::Duration::from_secs(15));
    topo_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    topo_tick.tick().await;

    let mut ctx = sample_os_context(core.as_deref(), &topo);
    let mut last_sent = telemetry_line(&watch.borrow_and_update(), &ctx);
    if wr.write_all(last_sent.as_bytes()).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            changed = watch.changed() => {
                if changed.is_err() {
                    break;
                }
                if let Some(c) = &core
                    && let Some(cached) = c.bluetooth.cached_topology()
                {
                    topo = cached;
                }
                ctx = sample_os_context(core.as_deref(), &topo);
                let next = telemetry_line(&watch.borrow_and_update(), &ctx);
                if next != last_sent {
                    if wr.write_all(next.as_bytes()).await.is_err() {
                        break;
                    }
                    last_sent = next;
                }
            }
            _ = topo_tick.tick(), if core.is_some() => {
                if let Some(c) = &core {
                    topo = c.bluetooth.refresh_topology(&c.cfg.system_root).await;
                    let next_ctx = sample_os_context(Some(c), &topo);
                    if next_ctx != ctx {
                        ctx = next_ctx;
                        let next = telemetry_line(&watch.borrow(), &ctx);
                        if next != last_sent {
                            if wr.write_all(next.as_bytes()).await.is_err() {
                                break;
                            }
                            last_sent = next;
                        }
                    }
                }
            }
            () = async {
                match &core {
                    Some(c) => c.statusbar.wake.notified().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let next_ctx = sample_os_context(core.as_deref(), &topo);
                if next_ctx != ctx {
                    ctx = next_ctx;
                    let next = telemetry_line(&watch.borrow(), &ctx);
                    if next != last_sent {
                        if wr.write_all(next.as_bytes()).await.is_err() {
                            break;
                        }
                        last_sent = next;
                    }
                }
            }
            ev = async {
                match &mut proj_events {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Ok(kind) = ev {
                    let msg = format!("{}\n", json!({ "type": kind }));
                    if wr.write_all(msg.as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
            () = tokio::time::sleep(std::time::Duration::from_millis(450)), if current.projection_active => {
                if let Some(c) = &core
                    && let Some(cached) = c.bluetooth.cached_topology()
                {
                    topo = cached;
                }
                ctx = sample_os_context(core.as_deref(), &topo);
                let snap = watch.borrow().clone();
                let next = telemetry_line(&snap, &ctx);
                let driving = snap.connected
                    && !snap.stale
                    && matches!(snap.gear, Some(evuios_vehicle::Gear::Drive | evuios_vehicle::Gear::Neutral));
                if next != last_sent || driving {
                    if wr.write_all(next.as_bytes()).await.is_err() {
                        break;
                    }
                    last_sent = next;
                }
            }
            Some((enable, res, fresh_topo)) = bt_done_rx.recv() => {
                topo = fresh_topo;
                ctx = sample_os_context(core.as_deref(), &topo);
                let reply = match res {
                    Ok(msg) => json!({
                        "type": "bt_stack_result",
                        "ok": true,
                        "enable": enable,
                        "message": msg,
                        "bt_type": ctx.bt_type,
                        "can_switch_bluez": ctx.can_switch_bluez,
                        "bt_overridden": ctx.bt_overridden,
                    }),
                    Err(err) => json!({
                        "type": "bt_stack_result",
                        "ok": false,
                        "enable": enable,
                        "error": err,
                        "bt_type": ctx.bt_type,
                        "can_switch_bluez": ctx.can_switch_bluez,
                        "bt_overridden": ctx.bt_overridden,
                    }),
                };
                if wr.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                    break;
                }
                let next = telemetry_line(&watch.borrow(), &ctx);
                if next != last_sent {
                    if wr.write_all(next.as_bytes()).await.is_err() {
                        break;
                    }
                    last_sent = next;
                }
            }
            key = keys.recv() => match key {
                Ok(k) => {
                    let msg = format!("{}\n", json!({"type": "steering_key", "key": k}));
                    if wr.write_all(msg.as_bytes()).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            cmd = lines.next_line() => match cmd {
                Ok(Some(line)) => {
                    match serde_json::from_str::<ClientCmd>(line.trim()) {
                        Ok(ClientCmd::VoiceCapture { active }) => {
                            current.voice_capture = active;
                            guard.update(current.clone());
                        }
                        Ok(ClientCmd::WheelState { voice_capture, phone_state, prompt_playing }) => {
                            current.voice_capture = voice_capture;
                            current.phone_state = normalize_phone(&phone_state);
                            current.prompt_playing = prompt_playing;
                            guard.update(current.clone());
                        }
                        Ok(ClientCmd::ProjectionActive { active }) => {
                            current.projection_active = active;
                            guard.update(current.clone());
                        }
                        Ok(ClientCmd::SwitchBluetoothAudio) => {
                            if let Some(c) = &core {
                                let sys = c.cfg.system_root.clone();
                                tokio::spawn(async move {
                                    let _ = evuios_vehicle::bus::switch_bluetooth_audio(&sys).await;
                                });
                            }
                        }
                        Ok(ClientCmd::PauseNativeMedia) => {
                            if let Some(c) = &core {
                                let sys = c.cfg.system_root.clone();
                                tokio::spawn(async move {
                                    let _ = evuios_vehicle::bus::pause_native_media(&sys).await;
                                });
                            }
                        }
                        Ok(ClientCmd::SetBluezStack { enable }) => {
                            // Never block the 250ms reversing/camera telemetry loop on a 6-15s hardware BT power cycle.
                            let tx = bt_done_tx.clone();
                            let core_opt = core.clone();
                            tokio::spawn(async move {
                                let (res, fresh_topo) = match core_opt {
                                    Some(c) => {
                                        let r = c
                                            .bluetooth
                                            .switch_native_bluez(&c.cfg.system_root, &c.cfg.run_root, enable)
                                            .await;
                                        let t = c
                                            .bluetooth
                                            .cached_topology()
                                            .unwrap_or_default();
                                        (r, t)
                                    }
                                    None => (
                                        Err("EvuiOS core unavailable".into()),
                                        crate::bluetooth::BtTopology::default(),
                                    ),
                                };
                                let _ = tx.send((enable, res, fresh_topo));
                            });
                        }
                        Err(_) => {}
                    }
                }
                _ => break,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[tokio::test]
    async fn streams_gps_cabin_popup_alerts_steering_keys_and_projection_fast_tier() {
        let dir = std::env::temp_dir().join(format!("evuios-vfeed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vehicle_sock = dir.join("vehicle.sock");
        let feed_sock = dir.join("vehicle-feed.sock");

        let vehicle = VehicleService::new(dir.join("ledger.json"));
        vehicle.listen(&vehicle_sock).unwrap();
        listen_at(&feed_sock, vehicle.clone()).unwrap();

        let plugin = UnixStream::connect(&vehicle_sock).await.unwrap();
        let (p_rd, mut p_wr) = plugin.into_split();
        let mut p_lines = BufReader::new(p_rd).lines();

        let feed = UnixStream::connect(&feed_sock).await.unwrap();
        let (f_rd, mut f_wr) = feed.into_split();
        let mut f_lines = BufReader::new(f_rd).lines();

        let init: Value = serde_json::from_str(&f_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(init["type"], "telemetry");

        let tel = json!({
            "type": "telemetry",
            "gear": "drive",
            "speed_kph": 54,
            "battery_soc_percent": 70,
            "day_mode": false,
            "display_on": true,
            "ui_popup": true,
            "driver_alert": true,
            "driver_alert_mask": 0x21u32,
            "cabin": {
                "camera_on_the_left": true,
                "left_turn_signal": true,
                "autopilot_active": true,
                "cruise_set_kph": 80,
                "bt_a2dp_state": "on",
                "bt_a2dp_name": "iPhone 17",
                "media_source": "phone"
            },
            "gps": {
                "utc_ms": 1_773_584_736_500u64,
                "lat": 31.230416,
                "lon": 121.473701,
                "alt_m": 12.5,
                "hdop": 0.8,
                "sats": 9,
                "speed_mps": 15.0,
                "course_deg": 90.0
            }
        });
        p_wr.write_all(format!("{tel}\n").as_bytes()).await.unwrap();

        let got: Value = serde_json::from_str(&f_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(got["connected"], true);
        assert_eq!(got["gear"], "drive");
        assert_eq!(got["soc_percent"], 70);
        assert_eq!(got["ui_popup"], true);
        assert_eq!(got["driver_alert"], true);
        assert_eq!(got["driver_alert_mask"], 0x21);
        assert_eq!(got["cabin"]["camera_on_the_left"], true);
        assert_eq!(got["cabin"]["left_turn_signal"], true);
        assert_eq!(got["cabin"]["cruise_set_kph"], 80);
        assert_eq!(got["cabin"]["bt_a2dp_name"], "iPhone 17");
        assert_eq!(got["gps"]["sats"], 9);

        // `projection_active` toggles `vehicle.cabin_fast()` and auto-resets on disconnect!
        assert!(!vehicle.cabin_fast());
        f_wr.write_all(b"{\"cmd\":\"projection_active\",\"active\":true}\n").await.unwrap();
        for _ in 0..40 {
            if vehicle.cabin_fast() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(vehicle.cabin_fast());

        // Steering key forwarding + wheel_state sync
        p_wr.write_all(b"{\"type\":\"steering_key\",\"key\":\"voice_long\"}\n").await.unwrap();
        let k: Value = serde_json::from_str(&f_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(k["key"], "voice_long");

        f_wr.write_all(b"{\"cmd\":\"wheel_state\",\"voice_capture\":true,\"phone_state\":\"ringing\",\"prompt_playing\":true}\n")
            .await
            .unwrap();
        let echoed: Value = serde_json::from_str(&p_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(echoed["cmd"], "wheel_state");
        assert_eq!(echoed["phone_state"], "ringing");

        // Dropping client resets `cabin_fast` & `wheel_state` automatically via RAII!
        drop((f_lines, f_wr));
        let reset: Value = serde_json::from_str(&p_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(reset["voice_capture"], false);
        assert!(!vehicle.cabin_fast());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
