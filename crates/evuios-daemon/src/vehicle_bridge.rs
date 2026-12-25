//! Bidirectional Unix Domain Socket Bridge (`/run/evuios/vehicle.sock`) between
//! Tesla `QtCar` (`libEvuiOsHubView.so`) and `evuios-daemon`.
//! Uses a lock-free `broadcast` outbound channel + `AtomicUsize` connection counter
//! so reconnecting sockets never block or starve inbound vehicle telemetry.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use evuios_sandbox::{VehicleGear, evaluate_lv_battery_protection};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::broadcast;

use crate::EvuiOsAppState;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SteeringKeyEvent {
    pub seq: u64,
    pub key: String,
    pub epoch_ms: u64,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum InboundVehicleMsg {
    Telemetry {
        gear: VehicleGear,
        speed_kph: u16,
        battery_soc_percent: u8,
        day_mode: bool,
        display_on: bool,
        display_off_seconds: u64,
        vin: String,
        lat_e6: i64,
        lon_e6: i64,
    },
    SteeringKey {
        key: String,
    },
    DvAck {
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        key: String,
        #[serde(default)]
        prev: String,
        #[serde(default)]
        reason: String,
    },
    BodyAck {
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        action: String,
        #[serde(default)]
        reason: String,
    },
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn push_steering_event(buf: &mut VecDeque<SteeringKeyEvent>, seq: &mut u64, key: String) {
    *seq += 1;
    buf.push_back(SteeringKeyEvent {
        seq: *seq,
        key,
        epoch_ms: now_ms(),
    });
    while buf.len() > 32 {
        buf.pop_front();
    }
}

pub fn spawn_vehicle_bridge_listener(
    sock_path: PathBuf,
    state: Arc<RwLock<EvuiOsAppState>>,
) -> broadcast::Sender<String> {
    let (tx, _) = broadcast::channel::<String>(64);
    let tx_accept = tx.clone();
    let active_conns = Arc::new(AtomicUsize::new(0));

    tokio::spawn(async move {
        let _ = std::fs::remove_file(&sock_path);
        if let Some(parent) = sock_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let listener = match UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(?sock_path, %e, "failed to bind vehicle.sock");
                return;
            }
        };
        tracing::info!(?sock_path, "QtCar <-> evuios-daemon vehicle signal bridge listening");

        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            active_conns.fetch_add(1, Ordering::SeqCst);
            state.write().unwrap().vehicle_bridge_connected = true;

            let st_conn = state.clone();
            let mut rx_conn = tx_accept.subscribe();
            let conns_ref = active_conns.clone();

            tokio::spawn(async move {
                let (rd, mut wr) = stream.into_split();
                let mut lines = BufReader::new(rd).lines();

                loop {
                    tokio::select! {
                        outbound = rx_conn.recv() => {
                            match outbound {
                                Ok(mut cmd_line) => {
                                    if !cmd_line.ends_with('\n') {
                                        cmd_line.push('\n');
                                    }
                                    if wr.write_all(cmd_line.as_bytes()).await.is_err() {
                                        break;
                                    }
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(broadcast::error::RecvError::Closed) => break,
                            }
                        }
                        inbound = lines.next_line() => {
                            match inbound {
                                Ok(Some(line)) => handle_inbound_line(&line, &st_conn),
                                _ => break,
                            }
                        }
                    }
                }
                let remaining = conns_ref.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
                if remaining == 0 {
                    st_conn.write().unwrap().vehicle_bridge_connected = false;
                }
            });
        }
    });

    tx
}

fn handle_inbound_line(line: &str, state: &Arc<RwLock<EvuiOsAppState>>) {
    let Ok(msg) = serde_json::from_str::<InboundVehicleMsg>(line.trim()) else {
        return;
    };
    let mut st = state.write().unwrap();
    match msg {
        InboundVehicleMsg::Telemetry {
            gear,
            speed_kph,
            battery_soc_percent,
            day_mode,
            display_on,
            display_off_seconds,
            vin,
            lat_e6,
            lon_e6,
        } => {
            st.vehicle.gear = gear;
            st.vehicle.speed_kph = speed_kph;
            st.vehicle.battery_soc_percent = battery_soc_percent;
            st.vehicle.day_mode = day_mode;
            st.vehicle.display_on = display_on;
            st.vehicle.display_off_seconds = display_off_seconds;
            if !vin.is_empty() {
                st.vehicle.real_vin = vin;
            }
            st.vehicle.real_gps_lat_e6 = lat_e6;
            st.vehicle.real_gps_lon_e6 = lon_e6;

            let now_s = now_ms() / 1000;
            let v_copy = st.vehicle.clone();
            let action = evaluate_lv_battery_protection(&mut st.runtime, &v_copy, now_s);
            st.apply_power_protection_action(action);

            // Kernel-level driving safety guard: close external `ParkOnlyStrict` window or any external window in Reverse
            if gear != VehicleGear::Park
                && let Some(win) = st.web_windows.active_window()
                && (gear == VehicleGear::Reverse
                    || win.driving_policy == evpkg_spec::DrivingPolicy::ParkOnlyStrict)
            {
                st.web_windows.close_active_window();
            }
        }
        InboundVehicleMsg::SteeringKey { key } => {
            let mut seq = st.steering_seq;
            push_steering_event(&mut st.steering_events, &mut seq, key);
            st.steering_seq = seq;
        }
        InboundVehicleMsg::DvAck { ok, key, prev, reason } => {
            tracing::debug!(ok, %key, %prev, %reason, "QtCar DataValue ack");
        }
        InboundVehicleMsg::BodyAck { ok, action, reason } => {
            tracing::info!(ok, %action, %reason, "QtCar parked body comfort ack");
        }
    }
}
