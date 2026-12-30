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
    /// Simulated raw DataValues across all 6 Tesla services (`name -> (service, type, value)`).
    raw: BTreeMap<String, (String, String, String)>,
    log: Vec<String>,
    keys: Vec<String>,
}

fn seed_raw_signals() -> BTreeMap<String, (String, String, String)> {
    let mut raw = BTreeMap::new();
    let mut put = |service: &str, name: &str, ty: &str, val: &str| {
        raw.insert(name.to_owned(), (service.to_owned(), ty.to_owned(), val.to_owned()));
    };
    let entries: &[(&str, &str, &str, &str)] = &[
        // VehicleService
        ("VehicleService", "VAPI_shiftState", "enum", "P"),
        ("VehicleService", "VAPI_vehicleSpeed", "double", "0.0"),
        ("VehicleService", "VAPI_usableBatteryLevel", "double", "72.0"),
        ("VehicleService", "VAPI_batteryLevel", "double", "74.0"),
        ("VehicleService", "VAPI_odometer", "double", "11446.0"),
        ("VehicleService", "VAPI_estBatteryRange", "double", "226.8"),
        ("VehicleService", "VAPI_batteryRange", "double", "242.3"),
        ("VehicleService", "VAPI_idealBatteryRange", "double", "335.5"),
        ("VehicleService", "VAPI_usableBatteryEnergy", "double", "54000"),
        ("VehicleService", "VAPI_outputPower", "double", "0.0"),
        ("VehicleService", "VAPI_batteryTemp", "double", "24.5"),
        ("VehicleService", "VAPI_lowVoltageBatteryVoltage", "double", "15.4"),
        ("VehicleService", "VAPI_lowVoltageBatterySoc", "double", "94"),
        ("VehicleService", "VAPI_chargingState", "enum", "Disconnected"),
        ("VehicleService", "VAPI_chargerPower", "double", "0.0"),
        ("VehicleService", "VAPI_chargerVoltage", "double", "0.0"),
        ("VehicleService", "VAPI_chargerCurrent", "double", "0.0"),
        ("VehicleService", "VAPI_chargeLimitSoc", "int", "80"),
        ("VehicleService", "VAPI_chargePortDoor", "bool", "false"),
        ("VehicleService", "VAPI_chargePortType", "enum", "GB_DC"),
        ("VehicleService", "VAPI_insideTemp", "double", "23.5"),
        ("VehicleService", "VAPI_outsideTemp", "double", "14.0"),
        ("VehicleService", "VAPI_isClimateOn", "bool", "true"),
        ("VehicleService", "VAPI_driverTempSetting", "double", "22.0"),
        ("VehicleService", "VAPI_passengerTempSetting", "double", "22.5"),
        ("VehicleService", "VAPI_isLocked", "bool", "false"),
        ("VehicleService", "VAPI_doorState", "int", "0"),
        ("VehicleService", "VAPI_frontTrunkLatch", "bool", "false"),
        ("VehicleService", "VAPI_tpmsPressureFl", "double", "2.90"),
        ("VehicleService", "VAPI_tpmsPressureFr", "double", "2.90"),
        ("VehicleService", "VAPI_tpmsPressureRl", "double", "2.90"),
        ("VehicleService", "VAPI_tpmsPressureRr", "double", "2.80"),
        ("VehicleService", "VAPI_sentryMode", "bool", "false"),
        ("VehicleService", "VAPI_autopilotState", "enum", "Off"),
        ("VehicleService", "VAPI_authToken", "string", "tok_sim_9f8e7d6c5b4a"),
        ("VehicleService", "BMS_packVoltage", "double", "396.8"),
        ("VehicleService", "BMS_packCurrent", "double", "-1.2"),
        ("VehicleService", "BMS_cellTempMin", "double", "21.0"),
        ("VehicleService", "BMS_cellTempMax", "double", "<invalid>"),
        ("VehicleService", "BMS_nominalFullPackEnergy", "double", "78.5"),
        ("VehicleService", "BMS_isolationResistance", "double", "4200"),
        ("VehicleService", "DI_motorPower", "double", "0.0"),
        ("VehicleService", "DI_motorTemp", "double", "32.5"),
        ("VehicleService", "DI_inverterTemp", "double", "28.0"),
        ("VehicleService", "DI_regenPower", "double", "0.0"),
        ("VehicleService", "DI_accelPedalPosition", "double", "0.0"),
        ("VehicleService", "DI_torqueActual", "double", "0.0"),
        ("VehicleService", "HVAC_fanSpeed", "int", "3"),
        ("VehicleService", "HVAC_seatHeaterLeft", "int", "0"),
        ("VehicleService", "HVAC_seatHeaterRight", "int", "0"),
        ("VehicleService", "HVAC_steeringWheelHeater", "int", "0"),
        ("VehicleService", "HVAC_cabinOverheatProtection", "enum", "NoAC"),
        ("VehicleService", "HVAC_pm25Inside", "int", "12"),
        ("VehicleService", "VCLEFT_windowPosFront", "int", "0"),
        ("VehicleService", "VCRIGHT_windowPosFront", "int", "0"),
        ("VehicleService", "VCFRONT_mirrorFolded", "bool", "false"),
        ("VehicleService", "VCFRONT_headlightsOn", "bool", "false"),
        ("VehicleService", "VCFRONT_highBeamOn", "bool", "false"),
        ("VehicleService", "VCFRONT_wiperSpeed", "int", "0"),
        ("VehicleService", "TPMS_tempFl", "double", "26.0"),
        ("VehicleService", "TPMS_tempFr", "double", "26.5"),
        ("VehicleService", "OCS_driverOccupied", "bool", "true"),
        ("VehicleService", "OCS_passengerOccupied", "bool", "false"),
        ("VehicleService", "OCS_driverBeltBuckled", "bool", "true"),
        ("VehicleService", "CHG_minutesToFull", "int", "0"),
        ("VehicleService", "DAS_handsOnWarning", "int", "0"),
        ("VehicleService", "DAS_fcwActive", "bool", "false"),
        ("VehicleService", "DAS_steeringAngleLimit", "double", "30.0"),
        ("VehicleService", "ESP_brakeHoldMode", "enum", "Hold"),
        // CenterDisplay
        ("CenterDisplay", "GUI_dayMode", "bool", "false"),
        ("CenterDisplay", "CD_displayState", "int", "3"),
        ("CenterDisplay", "GUI_isRightHandDrive", "bool", "false"),
        ("CenterDisplay", "GUI_blindspotCameraShowing", "bool", "false"),
        ("CenterDisplay", "GUI_backupCameraShowing", "bool", "false"),
        ("CenterDisplay", "GUI_otaBlocked", "bool", "false"),
        ("CenterDisplay", "GUI_softwareUpdateVersion", "string", "2026.26.200.12"),
        ("CenterDisplay", "GUI_softwareUpdateStatus", "enum", "Available"),
        ("CenterDisplay", "GUI_softwareUpdateState", "enum", "Downloading"),
        ("CenterDisplay", "GUI_softwareUpdatePackageDownloadProgress", "int", "42"),
        ("CenterDisplay", "GUI_softwareUpdateScheduled", "bool", "false"),
        ("CenterDisplay", "GUI_softwareUpdateGatewayInProgress", "bool", "false"),
        ("CenterDisplay", "GUI_serviceMode", "bool", "false"),
        ("CenterDisplay", "GUI_serviceModePlus", "bool", "false"),
        ("CenterDisplay", "GUI_developerMode", "bool", "false"),
        ("CenterDisplay", "GUI_debugToolsMenu", "bool", "false"),
        ("CenterDisplay", "GUI_dasDebugOn", "bool", "false"),
        ("CenterDisplay", "GUI_chromiumDebugLogsEnabled", "bool", "false"),
        ("CenterDisplay", "GUI_showroomMode", "bool", "false"),
        ("CenterDisplay", "GUI_screenCleaningMode", "bool", "false"),
        ("CenterDisplay", "GUI_arcadePassengerPlayAllowed", "bool", "false"),
        ("CenterDisplay", "FEATURE_disablePassengerPlay", "bool", "true"),
        ("CenterDisplay", "FEATURE_ignorePassengerPlaySeatSensor", "bool", "false"),
        ("CenterDisplay", "GUI_theaterIsLimitedToAudioOnly", "bool", "true"),
        ("CenterDisplay", "GUI_rearTheaterIsLimitedToAudioOnly", "bool", "true"),
        ("CenterDisplay", "GUI_browserIsLimitedToAudioOnly", "bool", "true"),
        ("CenterDisplay", "GUI_007Mode", "bool", "false"),
        ("CenterDisplay", "GUI_factoryMode", "bool", "false"),
        ("CenterDisplay", "GUI_factoryModeLimitOverride", "bool", "false"),
        ("CenterDisplay", "GUI_timeZoneId", "string", "Asia/Shanghai"),
        ("CenterDisplay", "GUI_ambientLightBrightness", "int", "65"),
        ("CenterDisplay", "GUI_windowRequest", "int", "0"),
        ("CenterDisplay", "GUI_lockRequest", "enum", "None"),
        ("CenterDisplay", "GUI_rearTrunkRequest", "enum", "None"),
        ("CenterDisplay", "GUI_frontTrunkRequest", "enum", "None"),
        ("CenterDisplay", "GUI_chargePortDoorRequest", "bool", "false"),
        // CarServer
        ("CarServer", "GTW_countryCode", "string", "CN"),
        ("CarServer", "GTW_carType", "string", "ModelY"),
        ("CarServer", "GTW_mcuType", "string", "MCU3_AMD"),
        ("CarServer", "GTW_autopilotHw", "string", "HW4"),
        // Media
        ("Media", "MEDIA_playbackState", "enum", "Paused"),
        ("Media", "MEDIA_volume", "double", "4.5"),
        ("Media", "MEDIA_callActive", "bool", "false"),
        ("Media", "MEDIA_audioSource", "string", "Bluetooth"),
        ("Media", "GUI_mediaNowPlayingSource", "string", "Bluetooth"),
        ("Media", "BLUETOOTH_A2DPState", "enum", "Connected"),
        ("Media", "BLUETOOTH_A2DPSourceName", "string", "iPhone 16 Pro"),
        // Navigation
        ("Navigation", "LOC_estimatedLat", "double", "31.230416"),
        ("Navigation", "LOC_estimatedLon", "double", "121.473701"),
        ("Navigation", "LOC_homeAddress", "string", "<redacted>"),
        ("Navigation", "NAV_active", "bool", "false"),
        ("Navigation", "NAV_etaMinutes", "int", "0"),
        ("Navigation", "NAV_distanceRemainingKm", "double", "0.0"),
        ("Navigation", "NAV_vehicleSpeedMph", "double", "0.0"),
        // Connectivity
        ("Connectivity", "CONN_lteSignalDbm", "int", "-86"),
        ("Connectivity", "CONN_wifiSsid", "string", "HomeWiFi-5G"),
        ("Connectivity", "CONN_wifiPassword", "string", "SimSecretPass2026!"),
        ("Connectivity", "CONN_hotspotClients", "int", "0"),
    ];
    for &(svc, name, ty, val) in entries {
        put(svc, name, ty, val);
    }
    // Realistic numbered module signals so pagination, search, prefix filtering, and diff capture mirror a real car.
    for i in 1..=48 {
        put("VehicleService", &format!("BMS_cellVoltage_{i:02}"), "double", &format!("{:.3}", 3.720 + (i % 7) as f64 * 0.002));
    }
    for i in 1..=20 {
        put("VehicleService", &format!("BMS_brickTemp_{i:02}"), "double", &format!("{:.1}", 21.5 + (i % 5) as f64 * 0.4));
    }
    for i in 1..=16 {
        put("VehicleService", &format!("VCFRONT_efuseCurrent_{i:02}"), "double", &format!("{:.2}", 0.25 * (i % 6) as f64));
    }
    for i in 1..=12 {
        put("VehicleService", &format!("DI_inverterPhase_{i:02}"), "double", "0.00");
    }
    for i in 1..=12 {
        put("CarServer", &format!("GTW_canBusLoad_{i:02}"), "double", &format!("{:.1}", 14.0 + i as f64 * 1.5));
    }
    for i in 1..=12 {
        put("CenterDisplay", &format!("GUI_widgetState_{i:02}"), "int", "0");
    }
    raw
}

impl Car {
    fn new() -> Self {
        let extended = json!({
            "odometer_km": 18420.5,
            "right_hand_drive": false,
            "drive_power_kw": 0.0,
            "est_range_km": 365.0,
            "rated_range_km": 390.0,
            "full_range_km": 540.0,
            "usable_energy_wh": 54000,
            "battery_temp_c": 24.5,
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
        Self {
            connected: true,
            silent: false,
            refuse: false,
            limited: false,
            camera: true,
            telemetry,
            settings: BTreeMap::new(),
            raw: seed_raw_signals(),
            log: Vec::new(),
            keys: Vec::new(),
        }
    }

    fn sync_raw_from_telemetry(&mut self) {
        let mut set_raw = |k: &str, v: String| {
            if let Some(entry) = self.raw.get_mut(k) {
                entry.2 = v;
            }
        };
        if let Some(g) = self.telemetry["gear"].as_str() {
            let code = match g { "park" => "P", "reverse" => "R", "neutral" => "N", "drive" => "D", _ => "Invalid" };
            set_raw("VAPI_shiftState", code.into());
        }
        if let Some(s) = self.telemetry["speed_kph"].as_f64() {
            set_raw("VAPI_vehicleSpeed", format!("{:.1}", s / 1.609_344));
        }
        if let Some(soc) = self.telemetry["battery_soc_percent"].as_u64() {
            set_raw("VAPI_usableBatteryLevel", soc.to_string());
        }
        if let Some(day) = self.telemetry["day_mode"].as_bool() {
            set_raw("GUI_dayMode", day.to_string());
        }
        if let Some(on) = self.telemetry["display_on"].as_bool() {
            set_raw("CD_displayState", if on { "3" } else { "0" }.into());
        }
        for (ext_k, raw_k) in [
            ("inside_temp_c", "VAPI_insideTemp"),
            ("outside_temp_c", "VAPI_outsideTemp"),
            ("lv_battery_v", "VAPI_lowVoltageBatteryVoltage"),
            ("charging_state", "VAPI_chargingState"),
            ("charge_port_type", "VAPI_chargePortType"),
            ("right_hand_drive", "GUI_isRightHandDrive"),
            ("locked", "VAPI_isLocked"),
            ("hvac_on", "VAPI_isClimateOn"),
            ("sentry_mode", "VAPI_sentryMode"),
            ("drive_power_kw", "VAPI_outputPower"),
            ("battery_temp_c", "VAPI_batteryTemp"),
        ] {
            let v = &self.telemetry["extended"][ext_k];
            if !v.is_null() {
                let s = v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string());
                set_raw(raw_k, s);
            }
        }
    }

    fn view(&self) -> Value {
        json!({"connected": self.connected, "silent": self.silent, "refuse": self.refuse, "limited": self.limited, "camera": self.camera, "telemetry": self.telemetry, "settings": self.settings, "raw_count": self.raw.len(), "log": self.log})
    }

    fn change(&mut self, v: &Value) {
        let prev_speed = self.telemetry["speed_kph"].as_f64().unwrap_or(0.0);
        let explicit_power = v.get("drive_power_kw").is_some()
            || v.get("extended").and_then(|e| e.get("drive_power_kw")).is_some();
        for (k, x) in v.as_object().into_iter().flatten() {
            match k.as_str() {
                "connected" => self.connected = x == true,
                "silent" => self.silent = x == true,
                "refuse" => self.refuse = x == true,
                "limited" => self.limited = x == true,
                "camera" => self.camera = x == true,
                "key" => self.keys.extend(x.as_str().map(str::to_owned)),
                "raw" => {
                    if let Some(obj) = x.as_object() {
                        for (rk, rv) in obj {
                            let val = rv.as_str().map(str::to_owned).unwrap_or_else(|| rv.to_string());
                            self.raw
                                .entry(rk.clone())
                                .and_modify(|e| e.2 = val.clone())
                                .or_insert_with(|| ("VehicleService".into(), "string".into(), val));
                        }
                    }
                }
                "extended" => {
                    if let (Some(dst), Some(src)) = (self.telemetry["extended"].as_object_mut(), x.as_object()) {
                        for (ek, ev) in src {
                            dst.insert(ek.clone(), ev.clone());
                        }
                    }
                }
                _ if self.telemetry.get(k).is_some() && k != "type" => self.telemetry[k] = x.clone(),
                _ if self.telemetry["extended"].get(k).is_some() => self.telemetry["extended"][k] = x.clone(),
                _ if self.raw.contains_key(k) => {
                    let val = x.as_str().map(str::to_owned).unwrap_or_else(|| x.to_string());
                    if let Some(e) = self.raw.get_mut(k) {
                        e.2 = val;
                    }
                }
                _ => {}
            }
        }
        if !explicit_power {
            let gear = self.telemetry["gear"].as_str().unwrap_or("park");
            let spd = self.telemetry["speed_kph"].as_f64().unwrap_or(0.0);
            if matches!(gear, "park" | "neutral") || (spd <= 0.01 && prev_speed <= 0.01) {
                self.telemetry["extended"]["drive_power_kw"] = json!(0.0);
            } else if spd < prev_speed - 1.0 {
                // Regenerative braking proportional to deceleration (-65..=-8 kW).
                let regen = -((prev_speed - spd) * 2.4).clamp(8.0, 65.0);
                self.telemetry["extended"]["drive_power_kw"] = json!((regen * 10.0).round() / 10.0);
            } else {
                // Acceleration + aerodynamic cruise power.
                let accel = ((spd - prev_speed).max(0.0)) * 3.2;
                let cruise = 4.0 + spd * 0.22;
                let kw = (accel + cruise).clamp(0.0, 220.0);
                self.telemetry["extended"]["drive_power_kw"] = json!((kw * 10.0).round() / 10.0);
            }
        }
        self.sync_raw_from_telemetry();
    }

    fn hello(&self) -> Value {
        let can: Vec<&str> = evuios_api::BODY_ACTIONS.iter().map(|a| a.name).filter(|a| !self.limited || a.ends_with("windows")).collect();
        let signals: Vec<&str> = evpkg_spec::VEHICLE_SIGNALS.iter().map(|s| s.id).collect();
        json!({"type": "hello", "table": 1, "source": "builtin", "missing": [], "actions": can, "signals": signals, "raw": true})
    }

    fn answer(&mut self, m: &Value) -> Value {
        if m["cmd"] == "table" {
            return self.hello();
        }
        if m["cmd"] == "raw_index" {
            let entries: Vec<Value> = self
                .raw
                .iter()
                .map(|(name, (svc, ty, _))| {
                    json!({
                        "name": name,
                        "service": svc,
                        "prefix": evpkg_spec::raw_signal_prefix(name),
                        "value_type": ty,
                    })
                })
                .collect();
            return json!({"type": "raw_index", "id": m["id"], "entries": entries});
        }
        if m["cmd"] == "raw_read" {
            let values: Vec<Value> = m["names"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|name| match self.raw.get(name) {
                    Some((_, _, val)) => {
                        let redacted = val == "<redacted>";
                        let invalid = matches!(val.as_str(), "" | "<invalid>" | "@invalid");
                        let value = (!redacted && !invalid).then_some(val.as_str());
                        json!({"name": name, "ok": true, "value": value, "redacted": redacted, "invalid": invalid})
                    }
                    None => json!({"name": name, "ok": false, "value": null, "redacted": false, "invalid": false}),
                })
                .collect();
            return json!({"type": "raw_values", "id": m["id"], "values": values});
        }
        let parked = self.telemetry["gear"] == "park" && self.telemetry["speed_kph"] == 0;
        let now = m["key"].as_str().unwrap_or_default().to_owned();
        if m["cmd"] == "raw_write" {
            let value = m["value"].as_str().unwrap_or_default().to_owned();
            let restore = m["restore"] == true;
            let bypass_park = m["bypass_park"] == true;
            if !restore && !bypass_park && !parked {
                return json!({"type": "raw_write_ack", "id": m["id"], "ok": false, "key": now, "reason": "interlock_not_parked"});
            }
            let prev = self.raw.get(&now).map(|e| e.2.clone());
            let ok = !self.refuse && prev.is_some();
            if ok && let Some(e) = self.raw.get_mut(&now) {
                e.2 = value.clone();
            }
            let current = self.raw.get(&now).map(|e| e.2.clone());
            self.log.insert(0, format!("raw {now} = {value}：{}", if ok { "已执行" } else { "已拒绝" }));
            self.log.truncate(20);
            return json!({
                "type": "raw_write_ack",
                "id": m["id"],
                "ok": ok,
                "key": now,
                "prev_known": prev.is_some(),
                "prev": prev.unwrap_or_default(),
                "now_known": current.is_some(),
                "now": current.unwrap_or_default(),
                "reason": if ok { "" } else if self.refuse { "simulated" } else { "dv_not_found" },
            });
        }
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
