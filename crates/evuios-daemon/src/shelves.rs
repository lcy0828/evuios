//! What apps keep, their values and their files: who gets to it when. Everything that one app wants there
//! happens in the order in which it was asked for, and takes one thread however much is waiting. Apps do
//! not wait for each other.
//!
//! The values are one file that is written anew and flushed to the drive each time. So changes that are
//! waiting next to each other are written down together.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use evuios_store::{AppStore, StoreError};
use serde_json::Value;
use tokio::sync::oneshot;

type Answer = oneshot::Sender<Result<(), StoreError>>;

enum Job {
    /// `None` takes a value away.
    Change((String, Option<Value>), Answer),
    Other(Box<dyn FnOnce(&AppStore) + Send>),
}

#[derive(Default)]
struct Line {
    waiting: VecDeque<Job>,
    moving: bool,
    closed: bool,
}

/// What goes on at the same time.
enum Next {
    Changes(Vec<(String, Option<Value>)>, Vec<Answer>),
    Other(Box<dyn FnOnce(&AppStore) + Send>),
}

/// The folder of one app.
pub struct Shelf {
    store: AppStore,
    one: Mutex<()>,
    line: Mutex<Line>,
}

impl Shelf {
    /// For whoever does not stand in the line, such as a backup. Nothing else happens there meanwhile.
    pub fn hold(&self) -> MutexGuard<'_, ()> {
        self.one.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put(self: &Arc<Self>, job: Job, last: bool) {
        let mut l = self.line.lock().unwrap();
        if l.closed {
            // Whoever wants an answer notices that there is nobody left to give one.
            return;
        }
        l.closed = last;
        l.waiting.push_back(job);
        if !std::mem::replace(&mut l.moving, true) {
            let me = self.clone();
            tokio::task::spawn_blocking(move || me.work());
        }
    }

    fn next(&self) -> Option<Next> {
        let mut l = self.line.lock().unwrap();
        let (mut changes, mut answers) = (Vec::new(), Vec::new());
        while let Some(job) = l.waiting.pop_front() {
            match job {
                Job::Change(c, a) => {
                    changes.push(c);
                    answers.push(a);
                }
                Job::Other(f) if changes.is_empty() => return Some(Next::Other(f)),
                after => {
                    l.waiting.push_front(after);
                    break;
                }
            }
        }
        l.moving = !changes.is_empty();
        l.moving.then_some(Next::Changes(changes, answers))
    }

    fn work(&self) {
        loop {
            // Before it looks what there is to do, so that more of it can come together.
            let _one = self.hold();
            let Some(next) = self.next() else { return };
            // What goes wrong is up to whoever asked for it. The others still have their turn.
            let _ = catch_unwind(AssertUnwindSafe(|| match next {
                Next::Changes(c, answers) => self.store.change(c).into_iter().zip(answers).for_each(|(r, a)| drop(a.send(r))),
                Next::Other(f) => f(&self.store),
            }));
        }
    }

    /// `None`: it is closed, or it went wrong in a way that must not happen.
    pub async fn with<R: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&AppStore) -> R + Send + 'static) -> Option<R> {
        self.ask(f, false).await
    }

    async fn ask<R: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&AppStore) -> R + Send + 'static, last: bool) -> Option<R> {
        let (tx, rx) = oneshot::channel();
        self.put(Job::Other(Box::new(move |s| drop(tx.send(f(s))))), last);
        rx.await.ok()
    }

    pub async fn change(self: &Arc<Self>, key: String, value: Option<Value>) -> Option<Result<(), StoreError>> {
        let (tx, rx) = oneshot::channel();
        self.put(Job::Change((key, value), tx), false);
        rx.await.ok()
    }

    /// Before the folder is taken away. What was asked for until now is still done, and nothing after it:
    /// it would only make the folder again.
    pub async fn close(self: &Arc<Self>) {
        self.ask(|_| (), true).await;
    }
}

/// By the name of the folder.
#[derive(Default)]
pub struct Shelves(Mutex<BTreeMap<OsString, Arc<Shelf>>>);

impl Shelves {
    pub fn at(&self, dir: PathBuf) -> Arc<Shelf> {
        let name = dir.file_name().unwrap_or_default().to_owned();
        let new = || Arc::new(Shelf { store: AppStore::new(dir), one: Mutex::default(), line: Mutex::default() });
        self.0.lock().unwrap().entry(name).or_insert_with(new).clone()
    }

    /// Whoever comes next has a new one, for the same app may be installed again.
    pub fn forget(&self, dir: &Path) {
        self.0.lock().unwrap().remove(dir.file_name().unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // whoever waits for it has a thread of its own
    async fn one_after_the_other_and_what_belongs_together_at_once() {
        let dir = std::env::temp_dir().join(format!("evuios-shelf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let all = Shelves::default();
        let s = all.at(dir.join("community.a@1"));
        assert!(Arc::ptr_eq(&s, &all.at(dir.join("community.a@1"))) && !Arc::ptr_eq(&s, &all.at(dir.join("community.b@1"))));
        let set = |k: &str, v: Value| tokio::spawn({
            let (s, k) = (s.clone(), k.to_owned());
            async move { s.change(k, Some(v)).await.unwrap() }
        });
        set("n", json!("before")).await.unwrap().unwrap();

        // While a backup is made they all have to wait. Then they come in their order, also to what asks in between.
        let held = s.hold();
        let first: Vec<_> = (0..200).map(|i| set("n", json!(i))).collect();
        tokio::task::yield_now().await;
        let seen = tokio::spawn({
            let s = s.clone();
            async move { s.with(|s| s.get("n")).await }
        });
        tokio::task::yield_now().await;
        let then: Vec<_> = (0..200).map(|i| set("n", json!(1000 + i))).collect();
        let refused = set("", json!(1));
        // The runtime comes back here before all of them have had their turn.
        while s.line.lock().unwrap().waiting.len() < 402 {
            tokio::task::yield_now().await;
        }
        drop(held);
        for t in first.into_iter().chain(then) {
            assert_eq!(t.await.unwrap(), Ok(()));
        }
        assert_eq!((seen.await.unwrap().unwrap(), refused.await.unwrap()), (Ok(json!(199)), Err(StoreError::InvalidName)));
        assert_eq!(s.with(|s| s.get("n")).await.unwrap(), Ok(json!(1199)));
        // The version before the last one: two hundred of them were written at once.
        assert_eq!(std::fs::read_to_string(dir.join("community.a@1/kv.json.bak")).unwrap(), r#"{"n":199}"#);

        assert_eq!(s.with(|_| -> u8 { panic!("must not happen") }).await, None);
        assert_eq!(s.with(|s| s.get("n")).await.unwrap(), Ok(json!(1199)), "the next one still has its turn");

        // What was wanted before it is closed is done until then, and what comes later is not done at all.
        let held = s.hold();
        let before = set("n", json!("last"));
        tokio::task::yield_now().await;
        let closing = tokio::spawn({
            let s = s.clone();
            async move { s.close().await }
        });
        tokio::task::yield_now().await;
        assert_eq!((s.change("n".into(), None).await, s.with(|_| ()).await), (None, None));
        assert!(!closing.is_finished());
        drop(held);
        closing.await.unwrap();
        assert!(before.is_finished());
        s.close().await;
        all.forget(&dir.join("community.a@1"));
        let new = all.at(dir.join("community.a@1"));
        assert!(!Arc::ptr_eq(&s, &new) && new.with(|s| s.get("n")).await.unwrap() == Ok(json!("last")));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
