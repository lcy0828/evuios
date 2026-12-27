//! What the car last reported, and how much of it can still be believed.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The plugin reports every 250 ms. Together with the ticker this locks within 3 s of silence.
pub const STALE_AFTER: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gear {
    Park,
    Reverse,
    Neutral,
    Drive,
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
}

impl Snapshot {
    pub fn is_fresh(&self, now: Instant) -> bool {
        self.connected && !self.stale && self.received.is_some_and(|t| now.saturating_duration_since(t) <= STALE_AFTER)
    }

    /// The only definition of "parked": live signals that positively say P and 0 km/h.
    pub fn is_parked(&self, now: Instant) -> bool {
        self.is_fresh(now) && self.gear == Some(Gear::Park) && self.speed_kph == Some(0)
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
        })
    }

    /// Value of an automation signal; `Null` when it is not known.
    pub fn signal(&self, name: &str, now: Instant) -> Value {
        if !self.is_fresh(now) {
            return Value::Null;
        }
        match name {
            "vehicle.gear" => json!(self.gear),
            "vehicle.speed" => json!(self.speed_kph),
            "vehicle.soc" => json!(self.soc_percent),
            "vehicle.day_mode" => json!(self.day_mode),
            "vehicle.display_on" => json!(self.display_on),
            "vehicle.parked" if self.gear.is_some() && self.speed_kph.is_some() => json!(self.is_parked(now)),
            _ => Value::Null,
        }
    }

    /// Same car state, ignoring when it arrived. Used to send only real changes.
    pub fn same_values(&self, o: &Self) -> bool {
        let strip = |s: &Self| Snapshot { received: None, display_off_s: 0, ..s.clone() };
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
    }
}
