//! Tells pages, plugins and programs that something changed. Nobody waits for a slow listener: what it has
//! not heard yet is kept for it as long as there is room, and after that it is told that it missed
//! something. Events have numbers, so that a page whose connection broke gets what came in the meantime.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evuios_api::Context;
use serde_json::Value;
use tokio::sync::watch;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum To {
    /// Every part of one app that is there: its pages, its plugin, its program.
    App(String),
    /// All of them but the kind it comes from.
    AppBut(String, Context),
    /// One page of an app.
    Session(String),
    /// Apps that may call this method, for example to see what other apps provide.
    Readers(&'static str),
    /// EvuiOS's own pages: store, settings and the shell around apps.
    System,
    Everyone,
}

impl To {
    /// Whether this part of an app is meant. For [`To::Session`] and [`To::Readers`] it takes more to tell.
    pub fn is_for(&self, app_id: &str, part: Context) -> bool {
        match self {
            To::App(a) => a == app_id,
            To::AppBut(a, but) => a == app_id && *but != part,
            To::Everyone => true,
            To::Session(_) | To::Readers(_) | To::System => false,
        }
    }
}

const MB: usize = 1024 * 1024;
/// Longer than a page needs to come back, including the last number it heard being a little old.
const KEEP: Duration = Duration::from_secs(25);
/// How many, and how large altogether, for those who may come back.
const FOR_LATER: (usize, usize) = (4096, 8 * MB);
/// For those who are here and have not heard them yet. A single one can be as large as a request.
const FOR_NOW: (usize, usize) = (16_384, 128 * MB);

#[derive(Debug)]
pub struct Event {
    pub seq: u64,
    pub at: Instant,
    pub to: To,
    pub name: &'static str,
    pub data: Value,
}

#[derive(Default)]
struct Kept {
    seq: u64,
    /// The newest event that is not kept any more.
    gone: u64,
    bytes: usize,
    events: VecDeque<(usize, Arc<Event>)>,
    /// Up to where each listener has heard everything.
    heard: BTreeMap<u64, u64>,
    listeners: u64,
}

impl Kept {
    fn tidy(&mut self) {
        let by_all = self.heard.values().min().copied().unwrap_or(self.seq);
        while let Some((size, e)) = self.events.front() {
            let ((many, large), old) = if e.seq <= by_all { (FOR_LATER, e.at.elapsed() > KEEP) } else { (FOR_NOW, false) };
            if !old && self.events.len() <= many && self.bytes <= large {
                break;
            }
            (self.gone, self.bytes) = (e.seq, self.bytes - size);
            self.events.pop_front();
        }
    }
}

pub struct Bus {
    kept: Arc<Mutex<Kept>>,
    news: watch::Sender<()>,
}

/// Something came that this listener will not hear any more.
#[derive(Debug, PartialEq, Eq)]
pub struct Missed;

/// Hears everything from one moment on.
pub struct Listener {
    kept: Arc<Mutex<Kept>>,
    news: watch::Receiver<()>,
    no: u64,
}

/// Everything from one moment on, and what came between `last` and that moment.
pub struct Since {
    pub now: u64,
    pub events: Vec<Arc<Event>>,
    /// Some of it is not known any more.
    pub missed: bool,
    pub bus: Listener,
}

impl Default for Bus {
    fn default() -> Self {
        Self { kept: Arc::default(), news: watch::Sender::new(()) }
    }
}

impl Bus {
    pub fn send(&self, to: To, name: &'static str, data: Value) {
        let size = data.to_string().len();
        {
            let mut k = self.kept.lock().unwrap();
            k.seq += 1;
            let e = Event { seq: k.seq, at: Instant::now(), to, name, data };
            k.bytes += size;
            k.events.push_back((size, Arc::new(e)));
            k.tidy();
        }
        self.news.send_replace(());
    }

    pub fn listen(&self) -> Listener {
        self.listen_since(None).bus
    }

    /// `last` is the number of the last event this page has heard, if it was connected before.
    pub fn listen_since(&self, last: Option<u64>) -> Since {
        let news = self.news.subscribe();
        let mut k = self.kept.lock().unwrap();
        k.tidy();
        let last = last.unwrap_or(k.seq);
        // A number from the future is from before EvuiOS was restarted.
        let missed = last < k.gone || last > k.seq;
        let events = k.events.iter().filter(|(_, e)| e.seq > last).map(|(_, e)| e.clone()).collect();
        let (no, now) = (k.listeners, k.seq);
        k.listeners += 1;
        k.heard.insert(no, now);
        Since { now, events, missed, bus: Listener { kept: self.kept.clone(), news, no } }
    }
}

impl Listener {
    /// Nothing is lost when somebody stops waiting for it.
    pub async fn recv(&mut self) -> Result<Arc<Event>, Missed> {
        loop {
            if let Some(r) = self.next() {
                return r;
            }
            if self.news.changed().await.is_err() {
                // Nobody is left who could say anything.
                std::future::pending::<()>().await;
            }
        }
    }

    fn next(&mut self) -> Option<Result<Arc<Event>, Missed>> {
        let mut k = self.kept.lock().unwrap();
        let heard = k.heard[&self.no];
        if heard < k.gone {
            let gone = k.gone;
            k.heard.insert(self.no, gone);
            return Some(Err(Missed));
        }
        // They have consecutive numbers, and the first is the one after those that are gone.
        let e = k.events.get((heard - k.gone) as usize)?.1.clone();
        k.heard.insert(self.no, e.seq);
        k.tidy();
        Some(Ok(e))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let mut k = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        k.heard.remove(&self.no);
        k.tidy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn say(b: &Bus, v: Value) {
        b.send(To::Everyone, "x", v);
    }

    #[test]
    fn what_came_while_a_page_was_away_is_kept_for_a_while() {
        let b = Bus::default();
        for i in 0..3 {
            say(&b, json!(i));
        }
        let new = b.listen_since(None);
        assert!(new.now == 3 && new.events.is_empty() && !new.missed);
        let mut back = b.listen_since(Some(1));
        assert_eq!(back.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 3]);
        assert!(!back.missed && !b.listen_since(Some(0)).missed);
        say(&b, json!(3));
        assert_eq!(back.bus.next().unwrap().unwrap().seq, 4, "nothing twice, nothing left out");
        assert!(back.bus.next().is_none() && b.listen_since(Some(9)).missed);
        drop((new, back));

        for _ in 0..FOR_LATER.0 {
            say(&b, json!(0));
        }
        let late = b.listen_since(Some(1));
        assert!(late.missed && late.events.len() == FOR_LATER.0);
        assert!(!b.listen_since(Some(4)).missed);
        drop(late);
        say(&b, json!("y".repeat(FOR_LATER.1)));
        assert!(b.listen_since(Some(4 + FOR_LATER.0 as u64)).missed && b.kept.lock().unwrap().events.is_empty());
    }

    #[test]
    fn who_is_slow_still_hears_everything_until_there_is_no_room_for_it() {
        let b = Bus::default();
        let (mut slow, mut quick) = (b.listen(), b.listen());
        // Far more than is kept for those who may come back.
        let large = json!("y".repeat(FOR_NOW.1 / 5));
        for _ in 0..4 {
            say(&b, large.clone());
            assert!(quick.next().unwrap().is_ok());
        }
        for seq in 1..=4 {
            assert_eq!(slow.next().unwrap().unwrap().seq, seq);
        }
        assert!(slow.next().is_none());
        assert_eq!(b.kept.lock().unwrap().bytes, 0, "nobody needs them any more");

        for i in 0..FOR_NOW.0 + 10 {
            say(&b, json!(i));
            assert!(quick.next().unwrap().is_ok());
        }
        assert_eq!(slow.next().unwrap().err(), Some(Missed));
        assert_eq!(slow.next().unwrap().unwrap().data, json!(10), "after that it goes on where it can");
        // Somebody who has gone does not keep anything.
        drop(slow);
        assert_eq!(b.kept.lock().unwrap().events.len(), FOR_LATER.0);
    }

    #[tokio::test]
    async fn a_listener_is_woken() {
        let b = Arc::new(Bus::default());
        let mut l = b.listen();
        let other = b.clone();
        let t = tokio::spawn(async move {
            for i in 0..1000 {
                say(&other, json!(i));
                if i % 7 == 0 {
                    tokio::task::yield_now().await;
                }
            }
        });
        for i in 0..1000 {
            let e = tokio::time::timeout(Duration::from_secs(5), l.recv()).await.expect("woken").unwrap();
            assert_eq!(e.data, json!(i));
        }
        t.await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(20), l.recv()).await.is_err());
    }
}
