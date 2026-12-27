//! "At most N times per window", counted per app and purpose.

use std::collections::{BTreeMap, VecDeque};

#[derive(Default, Debug)]
struct Seen {
    /// How often in which second, the oldest first.
    seconds: VecDeque<(u64, usize)>,
    all: usize,
}

#[derive(Default, Debug)]
pub struct RateLimiter {
    seen: BTreeMap<(String, &'static str), Seen>,
}

impl RateLimiter {
    pub fn allow(&mut self, app_id: &str, what: &'static str, max: usize, window_s: u64, now_s: u64) -> bool {
        let s = self.seen.entry((app_id.to_owned(), what)).or_default();
        // A second that is still to come is from before somebody set the clock.
        while let Some((at, n)) = s.seconds.front().copied()
            && !(at..at.saturating_add(window_s)).contains(&now_s)
        {
            s.all -= n;
            s.seconds.pop_front();
        }
        if s.all >= max {
            return false;
        }
        s.all += 1;
        match s.seconds.back_mut() {
            Some((at, n)) if *at == now_s => *n += 1,
            _ => s.seconds.push_back((now_s, 1)),
        }
        true
    }

    pub fn forget(&mut self, app_id: &str) {
        self.seen.retain(|(id, _), _| id != app_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_slides_and_apps_do_not_share_it() {
        let mut r = RateLimiter::default();
        assert!(r.allow("a.x", "notify", 2, 60, 0) && r.allow("a.x", "notify", 2, 60, 30));
        assert!(!r.allow("a.x", "notify", 2, 60, 59));
        assert!(r.allow("a.x", "fetch", 2, 60, 59) && r.allow("b.y", "notify", 2, 60, 59));
        assert!(r.allow("a.x", "notify", 2, 60, 60));
        assert!(!r.allow("a.x", "notify", 2, 60, 61));
    }

    #[test]
    fn many_in_one_second_are_one_entry_and_a_clock_that_was_wrong_locks_nobody_out() {
        let mut r = RateLimiter::default();
        assert_eq!((0..40_000).filter(|_| r.allow("a.x", "call", 30_000, 60, 5000)).count(), 30_000);
        assert_eq!(r.seen.values().next().unwrap().seconds.len(), 1);
        assert!(!r.allow("a.x", "call", 30_000, 60, 5059) && r.allow("a.x", "call", 30_000, 60, 5060));
        assert_eq!((0..40_000).filter(|_| r.allow("a.x", "call", 30_000, 60, 100)).count(), 30_000);
    }
}
