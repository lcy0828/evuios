//! What a clock in the car shows. The system itself may well count in UTC: the car finds out by itself which zone
//! it is in, and only tells its own programs and the browser. So it is EvuiOS's page on the screen that says it
//! here, see `tellTime` in `ui/desk.html`. As long as it never has, the zone of the system counts.

use std::path::PathBuf;

use evpkg_spec::automation::Day;
use serde::{Deserialize, Serialize};

use crate::state::Saved;

const DAY: i64 = 86_400;
/// Within one year. Nowhere there are more than a few.
const MAX_CHANGES: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    /// `Asia/Shanghai`
    pub name: String,
    /// From when on clocks there are how many seconds before UTC. The first counts for earlier times too.
    pub ahead: Vec<(i64, i64)>,
}

/// A time, the way somebody in the car would say it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Local {
    pub date: (i64, i64, i64),
    pub day: Day,
    /// Since midnight.
    pub minute: u32,
    pub second: u32,
    /// How many seconds that is before UTC.
    pub ahead: i64,
}

pub struct Clock(Saved<Zone>);

impl Clock {
    pub fn open(path: PathBuf) -> Self {
        Self(Saved::open(path))
    }

    /// `None`: nobody has said it yet.
    pub fn zone(&self) -> Option<String> {
        self.0.read(|z| Some(z.name.clone()).filter(|n| !n.is_empty()))
    }

    pub fn set(&self, z: Zone) -> Result<(), String> {
        let name = z.name.len() <= 64 && z.name.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_+-:".contains(&b));
        let ahead = (1..=MAX_CHANGES).contains(&z.ahead.len()) && z.ahead.is_sorted_by(|a, b| a.0 < b.0) && z.ahead.iter().all(|(_, s)| (-DAY..=DAY).contains(s));
        if !name || !ahead {
            return Err("时区有误".into());
        }
        if self.0.read(|now| *now == z) { Ok(()) } else { self.0.change(|now| *now = z).map_err(|e| format!("无法保存：{e}")) }
    }

    fn ahead(&self, t: i64) -> i64 {
        let said = self.0.read(|z| z.ahead.iter().rev().find(|(from, _)| *from <= t).or(z.ahead.first()).map(|(_, s)| *s));
        said.unwrap_or_else(|| of_system(t))
    }

    pub fn at(&self, t: u64) -> Local {
        let ahead = self.ahead(t as i64);
        let t = t as i64 + ahead;
        let (days, s) = (t.div_euclid(DAY), t.rem_euclid(DAY) as u32);
        Local { date: civil(days), day: weekday(days), minute: s / 60, second: s % 60, ahead }
    }

    /// The last time that it was so late on one of these days. No days at all: on any.
    pub fn last(&self, minute: u32, days: &[Day], now: u64) -> Option<u64> {
        let now = now as i64;
        let today = (now + self.ahead(now)).div_euclid(DAY);
        (today - 7..=today).rev().filter(|d| days.is_empty() || days.contains(&weekday(*d))).find_map(|d| {
            let local = d * DAY + i64::from(minute) * 60;
            // Twice, because in between clocks may have been set.
            let at = local - self.ahead(local - self.ahead(local));
            (at <= now).then(|| at.try_into().ok())?
        })
    }
}

fn of_system(t: i64) -> i64 {
    // SAFETY: both pointers are valid for the call, and all zeros are a valid `tm`.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm.tm_gmtoff
    }
}

/// It began on a Thursday.
fn weekday(days: i64) -> Day {
    Day::ALL[(days + 3).rem_euclid(7) as usize]
}

/// Year, month and day, so many days after 1970 began. Howard Hinnant's algorithm.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub fn rfc3339(s: u64) -> String {
    let ((y, m, d), t) = (civil((s / 86_400) as i64), s % 86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", t / 3600, t / 60 % 60, t % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// New York in 2026: clocks are set at 2 in the morning on March 8 and November 1.
    const SPRING: i64 = 1_772_953_200;
    const AUTUMN: i64 = 1_793_512_800;

    fn clock(name: &str, ahead: &[(i64, i64)]) -> Clock {
        let c = Clock::open(std::env::temp_dir().join(format!("evuios-clock-{}-{name}.json", std::process::id())));
        c.set(Zone { name: "America/New_York".into(), ahead: ahead.to_vec() }).unwrap();
        c
    }

    #[test]
    fn dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_709_210_096), "2024-02-29T12:34:56Z");
        assert_eq!(rfc3339(1_798_761_599), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn a_time_reads_like_on_a_clock_in_the_car() {
        let c = clock("reads", &[(0, -18_000), (SPRING, -14_400), (AUTUMN, -18_000)]);
        for (t, date, day, minute, ahead) in [
            (1_772_886_600, (2026, 3, 7), Day::Sat, 450, -18_000),
            (SPRING - 1, (2026, 3, 8), Day::Sun, 119, -18_000),
            (SPRING, (2026, 3, 8), Day::Sun, 180, -14_400),
            (AUTUMN - 1, (2026, 11, 1), Day::Sun, 119, -14_400),
            (AUTUMN, (2026, 11, 1), Day::Sun, 60, -18_000),
        ] {
            let l = c.at(t as u64);
            assert_eq!((l.date, l.day, l.minute, l.ahead), (date, day, minute, ahead), "{t}");
        }
        assert_eq!(c.zone().as_deref(), Some("America/New_York"));
    }

    #[test]
    fn half_past_seven_stays_half_past_seven_when_clocks_are_set() {
        let c = clock("daily", &[(0, -18_000), (SPRING, -14_400), (AUTUMN, -18_000)]);
        let last = |minute, days: &[Day], now: i64| c.last(minute, days, now as u64).unwrap() as i64;
        for at in [1_772_886_600, 1_772_969_400, 1_773_055_800, 1_793_446_200, 1_793_536_200] {
            assert_eq!(last(450, &[], at), at);
            assert_eq!(last(450, &[], at + 3600), at);
            assert!(last(450, &[], at - 1) < at - 22 * 3600);
        }
        // Whenever one asks: a rule must not run a second time because of that.
        let half_past_one = last(90, &[], AUTUMN + 7200);
        assert!([1_793_511_000, 1_793_511_000 + 3600].contains(&half_past_one));
        assert_eq!(last(90, &[], AUTUMN + 20 * 3600), half_past_one);
        // Saturday morning, asked on the Monday after it, and a week later just before it is time again.
        assert_eq!(last(450, &[Day::Sat], 1_773_055_800), 1_772_886_600);
        assert_eq!(last(450, &[Day::Sat], 1_772_886_600 + 7 * DAY - 3601), 1_772_886_600);
    }

    #[test]
    fn nonsense_changes_nothing() {
        let c = clock("nonsense", &[(0, 28_800)]);
        for (name, ahead) in [("a b", vec![(0, 0)]), ("X", vec![]), ("X", vec![(0, 90_000)]), ("X", vec![(5, 0), (5, 1)]), ("X", (0..21).map(|i| (i, 0)).collect())] {
            assert!(c.set(Zone { name: name.into(), ahead }).is_err());
        }
        assert_eq!(c.at(0).ahead, 28_800);
    }
}
