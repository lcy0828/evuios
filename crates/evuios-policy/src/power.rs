//! When background work has to stop so the car's battery survives the night.

use serde::Serialize;

pub const LOW_BATTERY_PERCENT: u8 = 20;
pub const DISPLAY_OFF_DELAY_S: u64 = 30;
/// Sentinel `until` value representing continuous Keep Awake (ends on low battery, 1h unknown SOC, or manual stop).
pub const CONTINUOUS_UNTIL: u64 = u64::MAX;
/// The longest finite duration that can be asked for at a time.
pub const MAX_KEEP_AWAKE_S: u64 = 7 * 24 * 3600;
/// How far a clock may go back when it is only corrected.
const CLOCK_SLACK_S: u64 = 600;
/// How long a car is kept awake while nobody knows how full its battery is.
pub const BLIND_S: u64 = 3600;

#[derive(Clone, Copy, Debug)]
pub struct PowerInput {
    pub display_on: Option<bool>,
    pub display_off_s: u64,
    /// What was read last, however long ago.
    pub soc_percent: Option<u8>,
    /// For how long the car has been kept awake without a reading.
    pub soc_unknown_s: u64,
    /// Since when, and until when.
    pub keep_awake_s: Option<(u64, u64)>,
    pub now_s: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    TimeIsUp,
    LowBattery,
    BatteryUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerState {
    Running,
    /// Display off long enough: plugins and companion programs are paused.
    Suspended,
    /// The owner asked for this; it ends by itself.
    KeptAwake,
    EndKeepAwake(EndReason),
}

pub fn power_state(i: &PowerInput) -> PowerState {
    power_state_with_min_soc(i, LOW_BATTERY_PERCENT)
}

pub fn power_state_with_min_soc(i: &PowerInput, min_soc: u8) -> PowerState {
    let cutoff = min_soc.clamp(15, 50);
    if let Some((since, until)) = i.keep_awake_s {
        // While somebody looks at the screen the car takes care of its battery itself. A screen we
        // know nothing about may just as well be off.
        if i.display_on != Some(true) {
            if i.soc_percent.is_some_and(|p| p <= cutoff) {
                return PowerState::EndKeepAwake(EndReason::LowBattery);
            }
            if i.soc_unknown_s >= BLIND_S {
                return PowerState::EndKeepAwake(EndReason::BatteryUnknown);
            }
        }
        // Continuous mode (`CONTINUOUS_UNTIL`) never expires by wall-clock time; finite durations
        // expire at `until`. Either way, a major backward clock jump still stops it safely.
        let expired = until != CONTINUOUS_UNTIL && i.now_s >= until;
        if expired || i.now_s + CLOCK_SLACK_S < since {
            return PowerState::EndKeepAwake(EndReason::TimeIsUp);
        }
        if i.display_on == Some(false) {
            return PowerState::KeptAwake;
        }
    }
    if i.display_on == Some(false) && i.display_off_s >= DISPLAY_OFF_DELAY_S { PowerState::Suspended } else { PowerState::Running }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_awake_ends_by_time_or_battery() {
        let base = PowerInput {
            display_on: Some(false), display_off_s: 60, soc_percent: Some(55), soc_unknown_s: 0, keep_awake_s: Some((1400, 2000)), now_s: 1500,
        };
        let end = PowerState::EndKeepAwake;
        assert_eq!(power_state(&base), PowerState::KeptAwake);
        assert_eq!(power_state(&PowerInput { soc_percent: Some(20), ..base }), end(EndReason::LowBattery));
        assert_eq!(power_state(&PowerInput { now_s: 2000, ..base }), end(EndReason::TimeIsUp));
        assert_eq!(power_state(&PowerInput { now_s: 1395, ..base }), PowerState::KeptAwake, "the clock was corrected");
        assert_eq!(power_state(&PowerInput { now_s: 799, ..base }), end(EndReason::TimeIsUp), "the clock was set back");
        let locked = PowerInput { keep_awake_s: None, ..base };
        assert_eq!(power_state(&locked), PowerState::Suspended);
        assert_eq!(power_state(&PowerInput { display_off_s: 29, ..locked }), PowerState::Running);
        // On a computer there is no display signal at all; nothing is ever suspended there.
        assert_eq!(power_state(&PowerInput { display_on: None, ..locked }), PowerState::Running);
    }

    /// On a car whose signals cannot be read the promise about the battery has to hold all the same.
    #[test]
    fn a_car_that_says_nothing_is_not_kept_awake_all_night() {
        let quiet = PowerInput {
            display_on: None, display_off_s: 0, soc_percent: None, soc_unknown_s: 0, keep_awake_s: Some((1000, 20_000)), now_s: 1500,
        };
        let end = |i: PowerInput| match power_state(&i) {
            PowerState::EndKeepAwake(why) => Some(why),
            _ => None,
        };
        for display_on in [None, Some(false)] {
            let i = PowerInput { display_on, ..quiet };
            assert_eq!(end(PowerInput { soc_unknown_s: BLIND_S - 1, ..i }), None, "a short gap is nothing");
            assert_eq!(end(PowerInput { soc_unknown_s: BLIND_S, ..i }), Some(EndReason::BatteryUnknown));
            assert_eq!(end(PowerInput { soc_percent: Some(20), ..i }), Some(EndReason::LowBattery));
            assert_eq!(end(PowerInput { soc_percent: Some(21), ..i }), None);
        }
        let in_use = PowerInput { display_on: Some(true), soc_percent: Some(5), soc_unknown_s: BLIND_S * 2, ..quiet };
        assert_eq!(end(in_use), None);
    }
}
