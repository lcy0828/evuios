//! Root-only live vehicle feed socket (`<run_root>/vehicle-feed.sock`) for privileged native services
//! such as `evui.connect`.
//!
//! Streams unredacted WGS-84 GPS fixes (from `qtcar-bridge`), native Tesla popup visibility (`ui_popup`),
//! ADAS driver alerts (`driver_alert`), and physical steering-wheel key events (`next`, `prev`,
//! `play_pause`, `voice_long`, `call_accept`, `call_reject`) with zero-polling latency even when no
//! browser page is open.
//!
//! Accepts per-client `{"cmd":"wheel_state","voice_capture":bool,"phone_state":"none"|"ringing"|"active","prompt_playing":bool}`
//! (and legacy `{"cmd":"voice_capture","active":bool}`) commands, automatically cleaning up on disconnect.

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
}

#[derive(Clone, Default)]
struct ClientWheelState {
    voice_capture: bool,
    phone_state: &'static str,
    prompt_playing: bool,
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
        Self { next_id: AtomicU64::new(1), clients: Mutex::new(BTreeMap::new()) }
    }

    fn sync(&self, vehicle: &VehicleService) {
        let g = self.clients.lock().unwrap();
        let voice = g.values().any(|s| s.voice_capture);
        let prompt = g.values().any(|s| s.prompt_playing);
        let phone = if g.values().any(|s| s.phone_state == "ringing") {
            "ringing"
        } else if g.values().any(|s| s.phone_state == "active") {
            "active"
        } else {
            "none"
        };
        drop(g);
        vehicle.set_wheel_state(voice, phone, prompt);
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

fn telemetry_line(s: &Snapshot) -> String {
    format!(
        "{}\n",
        json!({
            "type": "telemetry",
            "connected": s.connected && !s.stale,
            "gear": s.gear,
            "speed_kph": s.speed_kph,
            "day_mode": s.day_mode,
            "ui_popup": s.ui_popup,
            "driver_alert": s.driver_alert,
            "gps": s.gps,
        })
    )
}

/// Bind `<run_root>/vehicle-feed.sock` (`0600`) and spawn the accept loop.
pub fn listen(core: &Arc<Core>) -> std::io::Result<()> {
    listen_at(&core.cfg.run_root.join("vehicle-feed.sock"), core.vehicle.clone())
}

pub fn listen_at(path: &Path, vehicle: Arc<VehicleService>) -> std::io::Result<()> {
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
                    tokio::spawn(serve_client(stream, vehicle.clone(), registry.clone()));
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

async fn serve_client(stream: UnixStream, vehicle: Arc<VehicleService>, registry: Arc<WheelRegistry>) {
    let mut watch = vehicle.watch();
    let mut keys = vehicle.media_keys();
    let guard = ClientGuard::new(vehicle, registry);
    let mut current = ClientWheelState { voice_capture: false, phone_state: "none", prompt_playing: false };
    let (rd, mut wr) = stream.into_split();
    let mut lines = BufReader::new(rd).lines();

    let mut last_sent = telemetry_line(&watch.borrow_and_update());
    if wr.write_all(last_sent.as_bytes()).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            changed = watch.changed() => {
                if changed.is_err() {
                    break;
                }
                let next = telemetry_line(&watch.borrow_and_update());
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
                            current = ClientWheelState {
                                voice_capture,
                                phone_state: normalize_phone(&phone_state),
                                prompt_playing,
                            };
                            guard.update(current.clone());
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
    use evuios_vehicle::{Gear, GpsFix};
    use serde_json::Value;

    #[tokio::test]
    async fn streams_gps_popup_alerts_steering_keys_and_wheel_state() {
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
            "gps": {
                "utc_ms": 1798397450000u64,
                "lat": 31.230416,
                "lon": 121.473701,
                "alt_m": 12.5,
                "hdop": 0.8,
                "sats": 8,
                "speed_mps": 15.0,
                "course_deg": 90.0
            }
        });
        p_wr.write_all(format!("{tel}\n").as_bytes()).await.unwrap();

        let mut saw_gps = false;
        for _ in 0..4 {
            let line = tokio::time::timeout(std::time::Duration::from_secs(2), f_lines.next_line()).await.unwrap().unwrap().unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["ui_popup"] == true && v["driver_alert"] == true && v["gps"]["sats"] == 8 {
                assert_eq!(v["gear"], "drive");
                saw_gps = true;
                break;
            }
        }
        assert!(saw_gps);
        let snap = vehicle.snapshot();
        assert_eq!(snap.gear, Some(Gear::Drive));
        assert_eq!(snap.ui_popup, Some(true));
        assert_eq!(snap.driver_alert, Some(true));
        assert_eq!(snap.gps, Some(GpsFix {
            utc_ms: 1798397450000,
            lat: 31.230416,
            lon: 121.473701,
            alt_m: Some(12.5),
            hdop: Some(0.8),
            sats: Some(8),
            speed_mps: Some(15.0),
            course_deg: Some(90.0),
        }));

        // Client sends full wheel_state -> plugin receives wheel_state
        f_wr.write_all(b"{\"cmd\":\"wheel_state\",\"voice_capture\":true,\"phone_state\":\"ringing\",\"prompt_playing\":true}\n")
            .await
            .unwrap();
        let cmd: Value = serde_json::from_str(
            &tokio::time::timeout(std::time::Duration::from_secs(2), p_lines.next_line()).await.unwrap().unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(cmd, json!({"cmd": "wheel_state", "voice_capture": true, "phone_state": "ringing", "prompt_playing": true}));

        // Plugin emits call_accept -> client receives steering_key immediately
        p_wr.write_all(b"{\"type\":\"steering_key\",\"key\":\"call_accept\"}\n").await.unwrap();
        let key_ev: Value = serde_json::from_str(
            &tokio::time::timeout(std::time::Duration::from_secs(2), f_lines.next_line()).await.unwrap().unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(key_ev, json!({"type": "steering_key", "key": "call_accept"}));

        // Dropping client automatically clears voice_capture, phone_state, and prompt_playing
        drop(f_wr);
        drop(f_lines);
        let cmd_off: Value = serde_json::from_str(
            &tokio::time::timeout(std::time::Duration::from_secs(2), p_lines.next_line()).await.unwrap().unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(cmd_off, json!({"cmd": "wheel_state", "voice_capture": false, "phone_state": "none", "prompt_playing": false}));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
