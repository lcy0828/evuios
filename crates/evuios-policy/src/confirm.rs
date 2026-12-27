//! Keeps an app from wearing the owner down with confirmation dialogs.

use std::collections::BTreeMap;

pub const CONFIRM_TIMEOUT_S: u64 = 30;
const CANCELS: usize = 3;
const WINDOW_S: u64 = 60;
const PAUSE_S: u64 = 600;

#[derive(Default, Debug)]
pub struct ConfirmGate {
    apps: BTreeMap<String, AppRecord>,
}

#[derive(Default, Debug)]
struct AppRecord {
    cancels: Vec<u64>,
    refused_at: Option<u64>,
    paused_until: u64,
    open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Ask,
    /// One dialog per app at a time.
    AlreadyAsking,
    PausedFor(u64),
}

impl ConfirmGate {
    pub fn admit(&mut self, app_id: &str, now_s: u64) -> Admission {
        let r = self.apps.entry(app_id.to_owned()).or_default();
        if r.paused_until > now_s {
            return Admission::PausedFor(r.paused_until - now_s);
        }
        if r.open {
            return Admission::AlreadyAsking;
        }
        r.open = true;
        Admission::Ask
    }

    /// The owner has said no to this app a moment ago, and may want to be left alone by it for good.
    pub fn refused_lately(&self, app_id: &str, now_s: u64) -> bool {
        self.apps.get(app_id).and_then(|r| r.refused_at).is_some_and(|t| now_s.saturating_sub(t) < PAUSE_S)
    }

    /// The page that asked is gone, and nobody has answered. That is neither a yes nor a no.
    pub fn abandon(&mut self, app_id: &str) {
        if let Some(r) = self.apps.get_mut(app_id) {
            r.open = false;
        }
    }

    /// A timeout counts as "no": nobody agreed.
    pub fn finish(&mut self, app_id: &str, confirmed: bool, now_s: u64) {
        let r = self.apps.entry(app_id.to_owned()).or_default();
        r.open = false;
        if confirmed {
            r.cancels.clear();
            return;
        }
        r.refused_at = Some(now_s);
        r.cancels.retain(|t| now_s.saturating_sub(*t) < WINDOW_S);
        r.cancels.push(now_s);
        if r.cancels.len() >= CANCELS {
            r.cancels.clear();
            r.paused_until = now_s + PAUSE_S;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_refusals_within_a_minute_pause_only_that_app() {
        let mut g = ConfirmGate::default();
        for t in [100, 110, 120] {
            assert_eq!(g.admit("a.x", t), Admission::Ask);
            assert_eq!(g.admit("a.x", t), Admission::AlreadyAsking);
            g.finish("a.x", false, t);
        }
        assert_eq!(g.admit("a.x", 121), Admission::PausedFor(599));
        assert_eq!(g.admit("b.y", 121), Admission::Ask);
        assert_eq!(g.admit("a.x", 720), Admission::Ask);
    }

    #[test]
    fn slow_or_accepted_requests_are_not_punished() {
        let mut g = ConfirmGate::default();
        for t in [0, 61, 122, 183] {
            assert_eq!(g.admit("a.x", t), Admission::Ask);
            g.finish("a.x", false, t);
        }
        for (t, yes) in [(184, true), (185, false), (186, false)] {
            assert_eq!(g.admit("a.x", t), Admission::Ask);
            g.finish("a.x", yes, t);
        }
        assert_eq!(g.admit("a.x", 187), Admission::Ask);
    }

    #[test]
    fn closing_the_page_is_not_a_refusal() {
        let mut g = ConfirmGate::default();
        for t in 100..110 {
            assert_eq!(g.admit("a.x", t), Admission::Ask, "{t}");
            g.abandon("a.x");
        }
        assert!(!g.refused_lately("a.x", 110));
        g.finish("a.x", false, 110);
        assert!(g.refused_lately("a.x", 111) && !g.refused_lately("b.y", 111) && !g.refused_lately("a.x", 710));
    }
}
