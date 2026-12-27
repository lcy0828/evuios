//! A request that is sent again is still the same request.
//!
//! When the connection breaks, a page cannot know whether the trunk has already been opened, and a
//! second "open" would close it again. So every page numbers its requests, sends a lost one again
//! with the same number, and gets the answer of the first.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evuios_api::{ApiError, ErrorCode, reply};
use serde_json::Value;
use tokio::sync::watch;

use crate::core::CALLS_PER_MINUTE;

pub type Answer = (u16, Arc<str>);

/// How long an answer waits to be asked for again. The pages give up much earlier.
const KEEP: Duration = Duration::from_secs(120);
/// How long an old number is still recognised as old, which costs next to nothing.
const REMEMBER: Duration = Duration::from_secs(12 * 3600);
/// All kept answers together. The oldest go first; that they were given is not forgotten.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// Requests of one page at a time, more than can come as long as one is kept.
const MAX_EACH: usize = 3 * CALLS_PER_MINUTE;

enum State {
    Running(watch::Receiver<()>),
    /// `None`: done, but the answer is gone.
    Done(Option<Answer>),
}

struct Seen {
    what: String,
    state: State,
}

struct Page {
    /// Numbers up to here have been dealt with and forgotten.
    forgotten: u64,
    used: Instant,
    requests: BTreeMap<u64, Seen>,
}

#[derive(Default)]
struct Inner {
    pages: BTreeMap<Arc<str>, Page>,
    /// What is done, the oldest first.
    done: VecDeque<(Instant, Arc<str>, u64)>,
    /// How many of those at its front have no answer any more, and how large the answers of the others are.
    emptied: usize,
    bytes: usize,
    swept: Option<Instant>,
}

fn refusal(e: impl Into<ApiError>) -> Answer {
    let e = e.into();
    (e.code.http_status(), reply("", Err(e)).to_string().into())
}

impl Inner {
    /// Takes away the answer, if there still is one.
    fn empty(&mut self, who: &str, n: u64) {
        if let Some(Seen { state: State::Done(answer), .. }) = self.pages.get_mut(who).and_then(|p| p.requests.get_mut(&n)) {
            self.bytes -= answer.take().map_or(0, |(_, body)| body.len());
        }
    }

    fn sweep(&mut self, now: Instant) {
        while self.done.front().is_some_and(|(at, ..)| now.duration_since(*at) > KEEP) {
            let Some((_, who, n)) = self.done.pop_front() else { break };
            self.empty(&who, n);
            self.emptied = self.emptied.saturating_sub(1);
            if let Some(p) = self.pages.get_mut(&who) {
                p.requests.remove(&n);
                p.forgotten = p.forgotten.max(n);
            }
        }
        if self.swept.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1)) {
            self.swept = Some(now);
            self.pages.retain(|_, p| !p.requests.is_empty() || now.duration_since(p.used) < REMEMBER);
        }
    }

    fn settle(&mut self, who: &Arc<str>, n: u64, answer: Option<Answer>) {
        let Some(p) = self.pages.get_mut(who) else { return };
        // Turned away before anything happened: the same number may try again.
        if answer.as_ref().is_some_and(|a| a.0 == ErrorCode::RateLimited.http_status()) {
            p.requests.remove(&n);
            return;
        }
        let Some(s) = p.requests.get_mut(&n) else { return };
        self.bytes += answer.as_ref().map_or(0, |(_, body)| body.len());
        s.state = State::Done(answer);
        self.done.push_back((Instant::now(), who.clone(), n));
        while self.bytes > MAX_BYTES
            && let Some((_, who, n)) = self.done.get(self.emptied).cloned()
        {
            self.empty(&who, n);
            self.emptied += 1;
        }
    }
}

#[derive(Default)]
pub struct Once(Mutex<Inner>);

/// Settles the number also when the work was broken off.
struct Settle<'a> {
    once: &'a Once,
    who: Arc<str>,
    n: u64,
    answer: Option<Answer>,
    _running: watch::Sender<()>,
}

impl Drop for Settle<'_> {
    fn drop(&mut self) {
        self.once.0.lock().unwrap().settle(&self.who, self.n, self.answer.take());
    }
}

impl Once {
    /// Has this page sent this number before?
    pub fn knows(&self, who: &str, n: u64) -> bool {
        self.0.lock().unwrap().pages.get(who).is_some_and(|p| n <= p.forgotten || p.requests.contains_key(&n))
    }

    /// Does `work`, or waits for the answer if `who` has sent number `n` before. Numbers start at 1;
    /// without one every request stands for itself.
    pub async fn run(&self, who: &str, n: Option<u64>, what: &str, work: impl Future<Output = (u16, Value)>) -> Answer {
        let Some(n) = n.filter(|n| *n > 0) else {
            let (status, v) = work.await;
            return (status, v.to_string().into());
        };
        let who: Arc<str> = who.into();
        let mut settle = loop {
            let mut running = {
                let (mut g, now) = (self.0.lock().unwrap(), Instant::now());
                g.sweep(now);
                let p = g.pages.entry(who.clone()).or_insert_with(|| Page { forgotten: 0, used: now, requests: BTreeMap::new() });
                p.used = now;
                match p.requests.get(&n) {
                    Some(s) if s.what != what => return refusal(ApiError::invalid("seq 已经用在另一个请求上，每个新请求都要加 1")),
                    Some(Seen { state: State::Done(answer), .. }) => return answer.clone().unwrap_or_else(|| refusal(ErrorCode::Disconnected)),
                    Some(Seen { state: State::Running(r), .. }) => r.clone(),
                    None if n <= p.forgotten => return refusal(ErrorCode::Disconnected),
                    None if p.requests.len() >= MAX_EACH => return refusal(ErrorCode::RateLimited),
                    None => {
                        let (tx, rx) = watch::channel(());
                        p.requests.insert(n, Seen { what: what.to_owned(), state: State::Running(rx) });
                        break Settle { once: self, who, n, answer: None, _running: tx };
                    }
                }
            };
            // Ends when the first one has settled.
            let _ = running.changed().await;
        };
        let (status, v) = work.await;
        let answer: Answer = (status, v.to_string().into());
        settle.answer = Some(answer.clone());
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    #[tokio::test]
    async fn the_same_number_is_done_once() {
        let (o, times) = (Arc::new(Once::default()), Arc::new(AtomicU32::new(0)));
        let send = |who: &'static str, n: Option<u64>, what: &'static str, status: u16| {
            let (o, times) = (o.clone(), times.clone());
            tokio::spawn(async move {
                let work = async {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    (status, json!({"time": times.fetch_add(1, Relaxed) + 1}))
                };
                o.run(who, n, what, work).await
            })
        };
        // At the same time, and afterwards.
        let (a, b) = (send("a", Some(1), "x", 200), send("a", Some(1), "x", 200));
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        assert_eq!((&a, &*a.1), (&b, r#"{"time":1}"#));
        assert_eq!(send("a", Some(1), "x", 200).await.unwrap(), a);
        assert_eq!(send("a", Some(1), "y", 200).await.unwrap().0, 400, "a number belongs to one request");
        // Other numbers, other pages and requests without a number are separate.
        for (who, n) in [("a", Some(2)), ("b", Some(1)), ("a", None), ("a", None), ("a", Some(0)), ("a", Some(0))] {
            send(who, n, "x", 200).await.unwrap();
        }
        assert_eq!(times.load(Relaxed), 7);
        // Nothing was done, so it may be tried again.
        send("a", Some(3), "x", 429).await.unwrap();
        assert_eq!(send("a", Some(3), "x", 200).await.unwrap().0, 200);
        assert!(o.knows("a", 3) && !o.knows("a", 4) && !o.knows("c", 1));
    }

    #[tokio::test]
    async fn what_was_forgotten_or_broken_off_is_never_done_again() {
        let o = Once::default();
        let big = "x".repeat(MAX_BYTES / 2);
        for n in 1..=3 {
            o.run("a", Some(n), "x", async { (200, json!(big)) }).await;
        }
        let again = |n| o.run("a", Some(n), "x", async { panic!("done twice") });
        let lost = again(1).await;
        assert!(lost.0 == 503 && lost.1.contains("disconnected"), "{}", lost.1);
        assert_eq!(again(3).await.0, 200, "the newest is still there");
        assert!(o.0.lock().unwrap().bytes <= MAX_BYTES);

        {
            let mut g = o.0.lock().unwrap();
            let later = Instant::now() + KEEP * 2;
            g.sweep(later);
            assert!(g.pages["a"].requests.is_empty() && g.pages["a"].forgotten == 3);
            assert_eq!((g.bytes, g.emptied, g.done.len()), (0, 0, 0));
        }
        assert!(again(2).await.1.contains("disconnected"));

        let _ = tokio::time::timeout(Duration::from_millis(10), o.run("a", Some(9), "x", std::future::pending())).await;
        assert!(again(9).await.1.contains("disconnected"));
    }
}
