//! A pretend car for developers: behaves like the real plugin on the vehicle socket and has a small
//! page to change gear, speed and battery.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UdpSocket, UnixStream};

use crate::http;

const PAGE: &str = include_str!("../../../ui/simulator.html");

struct Car {
    connected: bool,
    silent: bool,
    refuse: bool,
    /// A car whose software has no signals for the trunks and locks.
    limited: bool,
    /// The cameras are off while the real car sleeps.
    camera: bool,
    telemetry: Value,
    settings: BTreeMap<String, String>,
    log: Vec<String>,
    keys: Vec<String>,
}

impl Car {
    fn new() -> Self {
        let extended = json!({
            "odometer_km": 18420.5,
            "right_hand_drive": false,
            "est_range_km": 365.0,
            "rated_range_km": 390.0,
            "full_range_km": 540.0,
            "usable_energy_wh": 54000,
            "lv_battery_v": 15.4,
            "lv_battery_soc": 94,
            "charging_state": "disconnected",
            "charge_power_kw": 0.0,
            "charge_limit_soc": 80,
            "charge_port_open": false,
            "charge_port_type": "gb_dc",
            "inside_temp_c": 23.5,
            "outside_temp_c": 14.0,
            "hvac_on": true,
            "driver_temp_set_c": 22.0,
            "locked": false,
            "door_state": 0,
            "front_trunk_open": false,
            "rear_trunk_open": false,
            "tire_fl_bar": 2.9,
            "tire_fr_bar": 2.9,
            "tire_rl_bar": 2.9,
            "tire_rr_bar": 2.8,
            "headlights_on": false,
            "wipers_active": false,
            "driver_seat_occupied": true,
            "passenger_seat_occupied": false,
            "driver_belt_fastened": true,
            "media_playing": false,
            "call_active": false,
            "nav_active": false,
            "nav_eta_minutes": 0,
            "nav_distance_km": 0.0,
            "autopilot_state": "off",
            "blind_spot_showing": false,
            "sentry_mode": false,
        });
        let telemetry = json!({"type": "telemetry", "gear": "park", "speed_kph": 0, "battery_soc_percent": 72, "day_mode": false, "display_on": true,
            "display_off_seconds": 0, "sentry": false, "vin": "LRWSIMULATED00001", "lat_e6": 31_230_416, "lon_e6": 121_473_701, "extended": extended});
        Self { connected: true, silent: false, refuse: false, limited: false, camera: true, telemetry, settings: BTreeMap::new(), log: Vec::new(), keys: Vec::new() }
    }

    fn view(&self) -> Value {
        json!({"connected": self.connected, "silent": self.silent, "refuse": self.refuse, "limited": self.limited, "camera": self.camera, "telemetry": self.telemetry, "settings": self.settings, "log": self.log})
    }

    fn change(&mut self, v: &Value) {
        for (k, x) in v.as_object().into_iter().flatten() {
            match k.as_str() {
                "connected" => self.connected = x == true,
                "silent" => self.silent = x == true,
                "refuse" => self.refuse = x == true,
                "limited" => self.limited = x == true,
                "camera" => self.camera = x == true,
                "key" => self.keys.extend(x.as_str().map(str::to_owned)),
                "extended" => {
                    if let (Some(dst), Some(src)) = (self.telemetry["extended"].as_object_mut(), x.as_object()) {
                        for (ek, ev) in src {
                            dst.insert(ek.clone(), ev.clone());
                        }
                    }
                }
                _ if self.telemetry.get(k).is_some() && k != "type" => self.telemetry[k] = x.clone(),
                _ if self.telemetry["extended"].get(k).is_some() => self.telemetry["extended"][k] = x.clone(),
                _ => {}
            }
        }
    }

    fn hello(&self) -> Value {
        let can: Vec<&str> = evuios_api::BODY_ACTIONS.iter().map(|a| a.name).filter(|a| !self.limited || a.ends_with("windows")).collect();
        let signals: Vec<&str> = evpkg_spec::VEHICLE_SIGNALS.iter().map(|s| s.id).collect();
        json!({"type": "hello", "table": 1, "source": "builtin", "missing": [], "actions": can, "signals": signals})
    }

    fn answer(&mut self, m: &Value) -> Value {
        if m["cmd"] == "table" {
            return self.hello();
        }
        let parked = self.telemetry["gear"] == "park" && self.telemetry["speed_kph"] == 0;
        let now = m["key"].as_str().unwrap_or_default().to_owned();
        let (what, r) = if m["cmd"] == "body_action" {
            let name = m["action"].as_str().unwrap_or_default();
            let moving = !parked && evuios_api::body_action(name).is_none_or(|a| a.cap.requires_park());
            let ok = !moving && !self.refuse;
            if ok && matches!(name, "sentry_on" | "sentry_off") {
                self.telemetry["sentry"] = json!(name == "sentry_on");
                if name == "sentry_on" {
                    self.camera = true;
                }
            }
            let reason = if moving { "interlock_not_parked" } else if self.refuse { "simulated" } else { "" };
            (name.to_owned(), json!({"type": "body_ack", "id": m["id"], "ok": ok, "reason": reason}))
        } else {
            let value = m["value"].as_str().unwrap_or_default().to_owned();
            let prev = self.settings.get(&now).cloned().unwrap_or_else(|| "false".into());
            if !self.refuse {
                self.settings.insert(now.clone(), value.clone());
            }
            let r = json!({"type": "dv_ack", "ok": !self.refuse, "key": now, "prev": prev, "prev_known": true, "now": value, "now_known": true, "reason": ""});
            (format!("{now} = {value}"), r)
        };
        self.log.insert(0, format!("{what}：{}", if r["ok"] == true { "已执行" } else { "已拒绝" }));
        self.log.truncate(20);
        r
    }
}

/// Six cameras showing the same moving square, as the packets the real ones send.
async fn cameras(car: Arc<Mutex<Car>>) {
    let Ok(out) = UdpSocket::bind("127.0.0.1:0").await else { return };
    let clip: Vec<Vec<&[u8]>> = pictures(include_bytes!("camera.h264"));
    let mut tick = tokio::time::interval(Duration::from_millis(1000 / FPS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (mut seq, mut time) = (0u16, 0u32);
    for picture in clip.iter().cycle() {
        tick.tick().await;
        time = time.wrapping_add(90_000 / FPS as u32);
        if !car.lock().unwrap().camera {
            continue;
        }
        for (i, nal) in picture.iter().enumerate() {
            let parts: Vec<Vec<u8>> = if nal.len() <= 1200 {
                vec![nal.to_vec()]
            } else {
                let n = nal[1..].chunks(1200).count();
                nal[1..]
                    .chunks(1200)
                    .enumerate()
                    .map(|(k, c)| [&[nal[0] & 0xE0 | 28, nal[0] & 0x1F | u8::from(k == 0) << 7 | u8::from(k + 1 == n) << 6], c].concat())
                    .collect()
            };
            for (k, p) in parts.iter().enumerate() {
                seq = seq.wrapping_add(1);
                let last = i + 1 == picture.len() && k + 1 == parts.len();
                let head = [&[0x80, 96 | u8::from(last) << 7][..], &seq.to_be_bytes(), &time.to_be_bytes(), &[0; 4]].concat();
                let packet = [&head[..], p].concat();
                for c in crate::cameras::SIX_CAMERA_SPECS {
                    // Nobody listening is the usual case.
                    let _ = out.send_to(&packet, ("127.0.0.1", c.udp_port)).await;
                }
            }
        }
    }
}

const FPS: u64 = 12;

/// Splits a raw H.264 file into pictures, each with the parameter sets in front of it.
fn pictures(file: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut starts: Vec<usize> = file.windows(3).enumerate().filter(|(_, w)| *w == [0, 0, 1]).map(|(i, _)| i + 3).collect();
    starts.push(file.len() + 3);
    let (mut out, mut now) = (Vec::new(), Vec::new());
    for w in starts.windows(2) {
        let nal = &file[w[0]..w[1] - 3];
        let nal = &nal[..nal.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1)];
        let Some(kind) = nal.first().map(|b| b & 0x1F) else { continue };
        now.push(nal);
        if matches!(kind, 1 | 5) {
            out.push(std::mem::take(&mut now));
        }
    }
    out
}

pub fn start(socket: PathBuf, panel: SocketAddr) {
    let car = Arc::new(Mutex::new(Car::new()));
    tokio::spawn(cameras(car.clone()));
    let c = car.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if c.lock().unwrap().connected
                && let Ok(s) = UnixStream::connect(&socket).await
            {
                drive(s, &c).await;
            }
        }
    });
    tokio::spawn(async move {
        let Ok(l) = TcpListener::bind(panel).await else {
            tracing::warn!(%panel, "simulator page not available: port in use");
            return;
        };
        while let Ok((mut s, _)) = l.accept().await {
            let car = car.clone();
            tokio::spawn(async move {
                let Ok(Some(req)) = http::read(&mut s).await else { return };
                // Another website must not be able to move this car either.
                let own = req.header("origin").is_none_or(|o| o == format!("http://{panel}") || o == format!("http://localhost:{}", panel.port()));
                match (req.method.as_str(), req.path.as_str()) {
                    ("POST", "/set") if own => {
                        let v = {
                            let mut c = car.lock().unwrap();
                            c.change(&req.json::<Value>().unwrap_or_default());
                            c.view()
                        };
                        http::send_json(&mut s, 200, "", &v).await;
                    }
                    ("GET", "/state") => {
                        let v = car.lock().unwrap().view();
                        http::send_json(&mut s, 200, "", &v).await;
                    }
                    _ => http::send(&mut s, "200 OK", http::HTML, "", PAGE.as_bytes()).await,
                }
            });
        }
    });
}

async fn drive(s: UnixStream, car: &Mutex<Car>) {
    let (rd, mut wr) = s.into_split();
    let mut lines = BufReader::new(rd).lines();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut limited = None;
    loop {
        let mut out = String::new();
        tokio::select! {
            l = lines.next_line() => {
                let Ok(Some(l)) = l else { return };
                if let Ok(m) = serde_json::from_str::<Value>(&l) {
                    out = format!("{}\n", car.lock().unwrap().answer(&m));
                }
            }
            _ = tick.tick() => {
                let mut c = car.lock().unwrap();
                if !c.connected {
                    return;
                }
                if limited != Some(c.limited) {
                    limited = Some(c.limited);
                    out = format!("{}\n", c.hello());
                }
                if !c.silent {
                    out.push_str(&format!("{}\n", c.telemetry));
                }
                for k in c.keys.drain(..) {
                    out.push_str(&format!("{}\n", json!({"type": "steering_key", "key": k})));
                }
            }
        }
        if wr.write_all(out.as_bytes()).await.is_err() {
            return;
        }
    }
}
