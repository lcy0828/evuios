//! Looks after the car's own screen while an app may do anything: it has a module in the car, or a program
//! that runs as root. A screen that keeps beginning anew, or does not come back, shows neither the speed
//! nor a way to switch anything off. So all of it is taken back then, and stays that way until the owner
//! says otherwise.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::core::Core;
use crate::{car_table, native, procs, system};

/// The program that is the car's screen.
const SCREEN: &str = "QtCar";
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// While it is gone. One that cannot run is only there for a moment, again and again.
const LOOK_CLOSELY: Duration = Duration::from_millis(100);
const TOO_OFTEN: (usize, Duration) = (3, Duration::from_secs(600));
/// It takes the car a few seconds to show it again.
const TOO_LONG: Duration = Duration::from_secs(60);

/// What has been seen of it so far.
#[derive(Default)]
struct Screen {
    before: Vec<i32>,
    /// Since when, and whether a module has just been put on or taken off. The car also ends it by itself,
    /// before it goes to sleep for example.
    gone: Option<(Instant, bool)>,
    anew: Vec<Instant>,
}

impl Screen {
    /// `Some`: there is something wrong with it. Nothing is, as long as somebody is at it on purpose.
    fn see(&mut self, now: Vec<i32>, is_restless: bool, at: Instant) -> Option<String> {
        if now.is_empty() {
            // If it never was there, it may have another name here.
            let was_there = !self.before.is_empty();
            let (since, ours) = *self.gone.get_or_insert((at, is_restless));
            let is_lost = was_there && ours && at - since >= TOO_LONG;
            return is_lost.then(|| format!("车机界面关掉后 {} 秒没有回来", TOO_LONG.as_secs()));
        }
        self.gone = None;
        let is_new = !self.before.is_empty() && !now.iter().any(|p| self.before.contains(p));
        self.before = now;
        if !is_new || is_restless {
            return None;
        }
        self.anew.retain(|t| at - *t < TOO_OFTEN.1);
        self.anew.push(at);
        (self.anew.len() >= TOO_OFTEN.0).then(|| format!("车机界面在 {} 分钟里重启了 {} 次", TOO_OFTEN.1.as_secs() / 60, TOO_OFTEN.0))
    }

    fn next_look(&self, at: Instant) -> Duration {
        if self.gone.is_some_and(|(since, _)| !self.before.is_empty() && at - since < TOO_LONG) { LOOK_CLOSELY } else { LOOK_EVERY }
    }
}

/// The names of those who may do anything, and are at it now.
fn suspects(core: &Core) -> Vec<String> {
    let running = core.native.processes();
    let as_root = |id: &str| running.iter().any(|(r, _)| r == id) && core.apps.manifest(id).is_some_and(|m| native::wants_root(&m));
    core.apps.ids().iter().filter(|id| core.modules.is_on_or_soon(id) || as_root(id)).map(|id| core.app_name(id)).collect()
}

pub async fn run(core: Arc<Core>) {
    let mut screen = Screen::default();
    loop {
        tokio::time::sleep(screen.next_look(Instant::now())).await;
        let suspects = suspects(&core);
        if suspects.is_empty() {
            screen = Screen::default();
            continue;
        }
        let now = tokio::task::spawn_blocking(|| procs::named(SCREEN)).await.unwrap_or_default();
        let is_there = !now.is_empty();
        if let Some(why) = screen.see(now, core.modules.is_restless(), Instant::now()) {
            // Mistakes in a car table hit the screen itself. Everybody else goes only if that was not it.
            if is_there && car_table::give_up(&core) {
                screen = Screen::default();
                continue;
            }
            let why = format!("{why}，当时“{}”在用最高权限", suspects.join("”“"));
            tracing::error!(why, "holding everything back");
            screen = Screen::default();
            system::hold_back(&core, &why).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(after how many seconds, who is there, whether somebody is at it on purpose)`
    fn verdict(seen: &[(u64, &[i32], bool)]) -> Option<String> {
        let (mut s, from) = (Screen::default(), Instant::now());
        seen.iter().find_map(|(t, now, restless)| s.see(now.to_vec(), *restless, from + Duration::from_secs(*t)))
    }

    #[test]
    fn a_screen_that_keeps_beginning_anew_is_noticed() {
        assert_eq!(verdict(&[(0, &[1], false), (2, &[2], false), (4, &[], false), (6, &[3], false)]), None);
        let three = verdict(&[(0, &[1], false), (2, &[2], false), (4, &[], false), (6, &[3], false), (8, &[4], false)]);
        assert_eq!(three.as_deref(), Some("车机界面在 10 分钟里重启了 3 次"));
        // Over a whole day it may well happen now and then.
        assert_eq!(verdict(&[(0, &[1], false), (2, &[2], false), (400, &[3], false), (700, &[4], false), (1200, &[5], false)]), None);
        // What a module does on purpose does not count, and neither does a second one next to the first.
        assert_eq!(verdict(&[(0, &[1], false), (2, &[2], true), (4, &[3], true), (6, &[4], true), (8, &[4, 5], false), (9, &[5], false), (10, &[6], false)]), None);
    }

    #[test]
    fn a_screen_that_does_not_come_back_is_noticed_if_a_module_was_at_it() {
        let gone = |ours| verdict(&[(0, &[1], false), (5, &[], ours), (30, &[], false), (66, &[], false)]);
        assert_eq!(gone(true).as_deref(), Some("车机界面关掉后 60 秒没有回来"));
        assert_eq!(gone(false), None, "the car goes to sleep");
        assert_eq!(verdict(&[(0, &[], true), (100, &[], true)]), None, "nobody knows what it is called here");
    }

    #[test]
    fn it_is_looked_for_more_closely_while_it_is_gone() {
        let (mut s, from) = (Screen::default(), Instant::now());
        let after = |t| from + Duration::from_secs(t);
        assert_eq!(s.next_look(from), LOOK_EVERY);
        s.see(Vec::new(), false, from);
        assert_eq!(s.next_look(from), LOOK_EVERY, "it has never been there");
        s.see(vec![1], false, after(2));
        s.see(Vec::new(), false, after(4));
        assert_eq!((s.next_look(after(4)), s.next_look(after(64))), (LOOK_CLOSELY, LOOK_EVERY));
    }
}
