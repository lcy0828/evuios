//! What the car last reported, and how much of it can still be believed.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use evpkg_spec::{VehicleSignalSpec, signal_spec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The plugin reports every 250 ms. Together with the ticker this locks within 3 s of silence.
pub const STALE_AFTER: Duration = Duration::from_secs(2);

/// Graded driver-alert bitmask flags (`Snapshot::driver_alert_mask`).
pub const ALERT_PARK_ASSIST: u32 = 1 << 0;
pub const ALERT_IMAGE: u32 = 1 << 1;
pub const ALERT_TAKEOVER: u32 = 1 << 2;
pub const ALERT_TAKEOVER_NOW: u32 = 1 << 3;
pub const ALERT_HANDS_ON: u32 = 1 << 4;
pub const ALERT_FCW: u32 = 1 << 5;
pub const ALERT_DISTRACTION: u32 = 1 << 6;
pub const ALERT_DROWSINESS: u32 = 1 << 7;
/// High-severity alerts (FCW & immediate AP takeover) that must never be silently dismissed.
pub const ALERT_CRITICAL_MASK: u32 = ALERT_FCW | ALERT_TAKEOVER_NOW;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gear {
    Park,
    Reverse,
    Neutral,
    Drive,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GpsFix {
    pub utc_ms: u64,
    pub lat: f64,
    pub lon: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdop: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sats: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub course_deg: Option<f64>,
}

/// Cabin projection, digital cluster, and native audio/Bluetooth telemetry unified in EvuiOS
/// so privileged apps (such as `evui.connect`) never need to run a second `com.tesla.Debug` D-Bus poller.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CabinFeed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive_rail_on: Option<bool>,
    #[serde(default)]
    pub camera_showing: bool,
    #[serde(default)]
    pub camera_on_the_left: bool,
    #[serde(default)]
    pub gear_strip: bool,
    #[serde(default)]
    pub left_turn_signal: bool,
    #[serde(default)]
    pub right_turn_signal: bool,
    #[serde(default)]
    pub right_hand_drive: bool,
    #[serde(default)]
    pub speed_unit_mph: bool,
    #[serde(default)]
    pub autopilot_active: bool,
    /// `"off"` | `"tacc"` | `"autosteer"` | `"fsd"`
    #[serde(default)]
    pub autopilot_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cruise_set_kph: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_limit_kph: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rated_range_km: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub energy_wh: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_wh: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charging: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_c: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside_c: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_kw: Option<i16>,
    /// `"off"` | `"connecting"` | `"on"` | `"unknown"`
    #[serde(default)]
    pub bt_a2dp_state: String,
    #[serde(default)]
    pub bt_a2dp_name: String,
    /// `"phone"` | `"other"` | `"unknown"`
    #[serde(default)]
    pub media_source: String,
    #[serde(default)]
    pub phone_plays: bool,
    #[serde(default)]
    pub native_media_playing: bool,
}

/// `None` always means "not known", never a default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub connected: bool,
    pub received: Option<Instant>,
    /// Set by the ticker, so that everyone waiting for changes notices the silence too.
    pub stale: bool,
    pub gear: Option<Gear>,
    pub speed_kph: Option<u16>,
    pub soc_percent: Option<u8>,
    pub day_mode: Option<bool>,
    pub display_on: Option<bool>,
    pub display_off_s: u64,
    pub sentry: Option<bool>,
    pub vin: Option<String>,
    /// Latitude and longitude, degrees.
    pub location: Option<(f64, f64)>,
    /// Full WGS-84 external-antenna GNSS fix when reported by the QtCar bridge.
    pub gps: Option<GpsFix>,
    /// Whether a native Tesla UI popup / HVAC / Controls / Voice overlay is currently visible.
    pub ui_popup: Option<bool>,
    /// Whether an ADAS / FCW / ADDW / DDAW / Park Assist / AP takeover alert is active.
    pub driver_alert: Option<bool>,
    /// Bitmask of active driver alert sources (`ALERT_*` constants). `0` when clear or unknown.
    pub driver_alert_mask: u32,
    /// Unified cabin projection, cluster, and native audio/Bluetooth snapshot.
    pub cabin: CabinFeed,
    /// Extended vehicle telemetry readings keyed by canonical signal ID from `evpkg_spec::VEHICLE_SIGNALS`.
    pub extended: BTreeMap<String, Value>,
    /// Per-signal arrival timestamp so each signal can enforce its own freshness TTL.
    pub extended_at: BTreeMap<String, Instant>,
}

impl Snapshot {
    pub fn is_fresh(&self, now: Instant) -> bool {
        self.connected && !self.stale && self.received.is_some_and(|t| now.saturating_duration_since(t) <= STALE_AFTER)
    }

    /// The only definition of "parked": live signals that positively say P and 0 km/h.
    pub fn is_parked(&self, now: Instant) -> bool {
        self.is_fresh(now) && self.gear == Some(Gear::Park) && self.speed_kph == Some(0)
    }

    /// Sitting in a parked Tesla whose high-voltage drive rail is positively OFF (`VAPI_driveRailOn == false`),
    /// where `VAPI_shiftState` reports `<invalid>` until the driver taps the brake.
    pub fn is_powertrain_off_stationary(&self, now: Instant) -> bool {
        self.is_fresh(now)
            && self.cabin.drive_rail_on == Some(false)
            && !self.is_driving()
            && self.speed_kph.is_none_or(|s| s == 0)
    }

    /// Safe for non-mechanical stationary operations (screensaver preview, Sentry toggle, appearance sync, UI popups).
    pub fn is_stationary_safe(&self, now: Instant) -> bool {
        self.is_parked(now) || self.is_powertrain_off_stationary(now)
    }

    /// Out of P by the last word of it: a short silence does not park the car. A gear that nobody has
    /// ever told us is no reason to restrict anything, so that is "no".
    pub fn is_driving(&self) -> bool {
        self.gear.is_some_and(|g| g != Gear::Park)
    }

    /// The gear now; silence is "unknown".
    pub fn live_gear(&self, now: Instant) -> Option<Gear> {
        self.gear.filter(|_| self.is_fresh(now))
    }

    /// `VehicleState` of the public interface.
    pub fn to_api(&self, now: Instant) -> Value {
        let fresh = self.is_fresh(now);
        let age = self.received.map(|t| now.saturating_duration_since(t).as_millis() as u64);
        let reading = |v: Value| {
            if fresh && !v.is_null() {
                return json!({"value": v, "age_ms": age});
            }
            let reason = match () {
                _ if !self.connected => "vehicle_offline",
                _ if !fresh => "stale",
                _ => "signal_missing",
            };
            json!({"value": null, "age_ms": age, "reason": reason})
        };
        json!({
            "gear": reading(json!(self.gear)),
            "speed": reading(json!(self.speed_kph)),
            "soc": reading(json!(self.soc_percent)),
            "day_mode": reading(json!(self.day_mode)),
            "display_on": reading(json!(self.display_on)),
            "sentry": reading(json!(self.sentry)),
            "parked": self.is_parked(now),
            "stationary": self.is_stationary_safe(now),
            "drive_rail_on": self.cabin.drive_rail_on.filter(|_| fresh),
        })
    }

    /// Value of one registered signal with unit, per-signal freshness TTL, and verification metadata.
    pub fn extended_reading(&self, spec: &VehicleSignalSpec, now: Instant) -> Value {
        let (val, at) = match spec.id {
            "gear" => (json!(self.gear), self.received),
            "speed" => (json!(self.speed_kph), self.received),
            "soc" => (json!(self.soc_percent), self.received),
            "day_mode" => (json!(self.day_mode), self.received),
            "display_on" => (json!(self.display_on), self.received),
            "parked" => (
                if self.gear.is_some() && self.speed_kph.is_some() {
                    json!(self.is_parked(now))
                } else {
                    Value::Null
                },
                self.received,
            ),
            id => (
                self.extended.get(id).cloned().unwrap_or(Value::Null),
                self.extended_at.get(id).copied().or(self.received),
            ),
        };
        let age_ms = at.map(|t| now.saturating_duration_since(t).as_millis() as u64);
        let fresh = self.connected && !self.stale && age_ms.is_some_and(|a| a <= spec.stale_after_ms);
        if fresh && !val.is_null() {
            return json!({
                "value": val,
                "unit": spec.unit,
                "age_ms": age_ms,
                "stale_after_ms": spec.stale_after_ms,
                "verified_on_car": spec.verified_on_car,
            });
        }
        let reason = if !self.connected {
            "vehicle_offline"
        } else if !fresh {
            "stale"
        } else {
            "signal_missing"
        };
        json!({
            "value": null,
            "unit": spec.unit,
            "age_ms": age_ms,
            "stale_after_ms": spec.stale_after_ms,
            "verified_on_car": spec.verified_on_car,
            "reason": reason,
        })
    }

    /// Value of an automation signal; `Null` when it is not known.
    pub fn signal(&self, name: &str, now: Instant) -> Value {
        if !self.connected || self.stale {
            return Value::Null;
        }
        match name {
            "vehicle.gear" if self.is_fresh(now) => json!(self.gear),
            "vehicle.speed" if self.is_fresh(now) => json!(self.speed_kph),
            "vehicle.soc" if self.is_fresh(now) => json!(self.soc_percent),
            "vehicle.day_mode" if self.is_fresh(now) => json!(self.day_mode),
            "vehicle.display_on" if self.is_fresh(now) => json!(self.display_on),
            "vehicle.parked" if self.is_fresh(now) && self.gear.is_some() && self.speed_kph.is_some() => json!(self.is_parked(now)),
            other => other
                .strip_prefix("vehicle.")
                .and_then(signal_spec)
                .map_or(Value::Null, |spec| self.extended_reading(spec, now)["value"].clone()),
        }
    }

    /// Same car state, ignoring when it arrived. Used to send only real changes.
    pub fn same_values(&self, o: &Self) -> bool {
        let strip = |s: &Self| Snapshot { received: None, display_off_s: 0, extended_at: BTreeMap::new(), ..s.clone() };
        strip(self) == strip(o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_missing_signals_and_motion_all_mean_not_parked() {
        let now = Instant::now();
        let ok = Snapshot { connected: true, received: Some(now), gear: Some(Gear::Park), speed_kph: Some(0), ..Default::default() };
        assert!(ok.is_parked(now));
        assert!(!Snapshot::default().is_parked(now));
        for bad in [
            Snapshot { connected: false, ..ok.clone() },
            Snapshot { stale: true, ..ok.clone() },
            Snapshot { gear: None, ..ok.clone() },
            Snapshot { gear: Some(Gear::Drive), ..ok.clone() },
            Snapshot { speed_kph: None, ..ok.clone() },
            Snapshot { speed_kph: Some(1), ..ok.clone() },
        ] {
            assert!(!bad.is_parked(now), "{bad:?}");
        }
        let later = now + STALE_AFTER + Duration::from_millis(1);
        assert!(!ok.is_parked(later));
        assert!(!Snapshot::default().is_driving() && !ok.is_driving());
        assert!(Snapshot { gear: Some(Gear::Drive), stale: true, ..ok.clone() }.is_driving());
        assert_eq!(ok.signal("vehicle.gear", later), Value::Null);
        let api = ok.to_api(now);
        assert_eq!(api["gear"], json!({"value": "park", "age_ms": 0}));
        assert_eq!(api["soc"], json!({"value": null, "age_ms": 0, "reason": "signal_missing"}));
        assert_eq!(ok.to_api(later)["gear"]["reason"], "stale");

        // Powertrain off (`VAPI_driveRailOn == false`) with unknown gear and no motion is stationary-safe,
        // while keeping strict `is_parked()` false for mechanical actuators.
        let standby = Snapshot {
            connected: true,
            received: Some(now),
            gear: None,
            speed_kph: None,
            cabin: CabinFeed { drive_rail_on: Some(false), ..Default::default() },
            ..Default::default()
        };
        assert!(!standby.is_parked(now));
        assert!(standby.is_stationary_safe(now));
        assert_eq!(standby.to_api(now)["stationary"], json!(true));
        assert_eq!(standby.to_api(now)["drive_rail_on"], json!(false));
        let moving = Snapshot { speed_kph: Some(1), ..standby.clone() };
        assert!(!moving.is_stationary_safe(now));
        let in_drive = Snapshot { gear: Some(Gear::Drive), ..standby };
        assert!(!in_drive.is_stationary_safe(now));
    }
}
