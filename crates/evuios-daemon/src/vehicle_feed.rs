//! Root-only live vehicle feed socket (`<run_root>/vehicle-feed.sock`) for privileged native services
//! such as `evui.connect`.
//!
//! Streams unredacted WGS-84 GPS fixes (from `qtcar-bridge`), native Tesla popup visibility (`ui_popup`),
//! and physical steering-wheel key events (`next`, `prev`, `play_pause`, `voice_long`) with zero-polling
//! latency even when no browser page is open. Accepts ref-counted `{"cmd":"voice_capture","active":bool}`
//! commands so steering-wheel long-press voice capture is only active while a projection session runs.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use evuios_vehicle::{Snapshot, VehicleService};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::core::Core;

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum ClientCmd {
    VoiceCapture { active: bool },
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
            "gps": s.gps,
        })
    )
}

struct VoiceCaptureGuard {
    vehicle: Arc<VehicleService>,
    capturers: Arc<AtomicUsize>,
    active: bool,
}

impl VoiceCaptureGuard {
    fn new(vehicle: Arc<VehicleService>, capturers: Arc<AtomicUsize>) -> Self {
        Self { vehicle, capturers, active: false }
    }

    fn set(&mut self, want: bool) {
        if self.active == want {
            return;
        }
        self.active = want;
        if want {
            if self.capturers.fetch_add(1, Ordering::AcqRel) == 0 {
                self.vehicle.set_voice_capture(true);
            }
        } else if self.capturers.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.vehicle.set_voice_capture(false);
        }
    }
}

impl Drop for VoiceCaptureGuard {
    fn drop(&mut self) {
        self.set(false);
    }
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
    let capturers = Arc::new(AtomicUsize::new(0));
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) if peer_is_root_or_self(&stream) => {
                    tokio::spawn(serve_client(stream, vehicle.clone(), capturers.clone()));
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

async fn serve_client(stream: UnixStream, vehicle: Arc<VehicleService>, capturers: Arc<AtomicUsize>) {
    let mut watch = vehicle.watch();
    let mut keys = vehicle.media_keys();
    let mut guard = VoiceCaptureGuard::new(vehicle, capturers);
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
                    if let Ok(ClientCmd::VoiceCapture { active }) = serde_json::from_str(line.trim()) {
                        guard.set(active);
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
    async fn streams_gps_popup_steering_keys_and_refcounts_voice_capture() {
        let dir = std::env::temp_dir().join(format!("evuios-vfeed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vehicle_sock = dir.join("vehicle.sock");
        let feed_sock = dir.join("vehicle-feed.sock");

        let vehicle = VehicleService::new(dir.join("ledger.json"));
        vehicle.listen(&vehicle_sock).unwrap();
        listen_at(&feed_sock, vehicle.clone()).unwrap();

        // Connect a fake QtCar plugin to vehicle.sock.
        let plugin = UnixStream::connect(&vehicle_sock).await.unwrap();
        let (p_rd, mut p_wr) = plugin.into_split();
        let mut p_lines = BufReader::new(p_rd).lines();

        // Connect a root consumer to vehicle-feed.sock.
        let feed = UnixStream::connect(&feed_sock).await.unwrap();
        let (f_rd, mut f_wr) = feed.into_split();
        let mut f_lines = BufReader::new(f_rd).lines();

        // Initial telemetry line.
        let init: Value = serde_json::from_str(&f_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(init["type"], "telemetry");

        // Plugin sends GPS + ui_popup telemetry.
        let tel = json!({
            "type": "telemetry",
            "gear": "drive",
            "speed_kph": 54,
            "battery_soc_percent": 70,
            "day_mode": false,
            "display_on": true,
            "ui_popup": true,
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

        // Expect updated telemetry with gps & ui_popup.
        let mut saw_gps = false;
        for _ in 0..4 {
            let line = tokio::time::timeout(std::time::Duration::from_secs(2), f_lines.next_line()).await.unwrap().unwrap().unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["ui_popup"] == true && v["gps"]["sats"] == 8 {
                assert_eq!(v["gear"], "drive");
                saw_gps = true;
                break;
            }
        }
        assert!(saw_gps);
        let snap = vehicle.snapshot();
        assert_eq!(snap.gear, Some(Gear::Drive));
        assert_eq!(snap.ui_popup, Some(true));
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

        // Client enables voice_capture -> plugin receives command.
        f_wr.write_all(b"{\"cmd\":\"voice_capture\",\"active\":true}\n").await.unwrap();
        let cmd: Value = serde_json::from_str(
            &tokio::time::timeout(std::time::Duration::from_secs(2), p_lines.next_line()).await.unwrap().unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(cmd, json!({"cmd": "voice_capture", "active": true}));

        // Plugin emits voice_long -> client receives steering_key immediately.
        p_wr.write_all(b"{\"type\":\"steering_key\",\"key\":\"voice_long\"}\n").await.unwrap();
        let key_ev: Value = serde_json::from_str(
            &tokio::time::timeout(std::time::Duration::from_secs(2), f_lines.next_line()).await.unwrap().unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(key_ev, json!({"type": "steering_key", "key": "voice_long"}));

        // Dropping client automatically releases voice_capture in plugin.
        drop(f_wr);
        drop(f_lines);
        let cmd_off: Value = serde_json::from_str(
            &tokio::time::timeout(std::time::Duration::from_secs(2), p_lines.next_line()).await.unwrap().unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(cmd_off, json!({"cmd": "voice_capture", "active": false}));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
