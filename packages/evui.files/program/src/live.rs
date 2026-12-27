//! What every open page is told without asking: how far something is, which drives there are, and that a
//! folder it shows has changed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::http::Request;
use crate::names::{real, to_text};
use crate::ws::{self, Message, Out};
use crate::{App, fail::Fail, files, lock, mounts, trash};

/// What happens in a folder within this time is told as one.
const TOGETHER: Duration = Duration::from_millis(300);
/// How often the terminals are looked at, while somebody sees them.
const GLANCE: Duration = Duration::from_millis(700);
/// After so many of them without a word a page hears that we are still there. A car that falls asleep does not
/// say goodbye.
const QUIET: u32 = 6;
const MOST_FOLDERS: usize = 8;

struct Page {
    id: u64,
    to: Arc<Out>,
    /// What the page calls it, and where it really is.
    folders: Vec<(String, PathBuf)>,
}

#[derive(Default)]
struct Pages {
    all: Vec<Page>,
    last: u64,
}

pub struct Live {
    pages: Mutex<Pages>,
    came: Condvar,
    watch: watch::Watch,
}

#[derive(Deserialize)]
struct Asked {
    /// Folders to be told about, and what each was like when the page has read it.
    watch: Vec<(String, Option<String>)>,
}

impl Live {
    pub fn new() -> Self {
        Self { pages: Mutex::default(), came: Condvar::new(), watch: watch::Watch::new() }
    }

    pub fn anybody(&self) -> bool {
        !lock(&self.pages).all.is_empty()
    }

    fn wait_for_somebody(&self) {
        let mut g = lock(&self.pages);
        while g.all.is_empty() {
            g = self.came.wait(g).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub fn tell(&self, what: &impl Serialize) {
        let g = lock(&self.pages);
        if g.all.is_empty() {
            return;
        }
        let Ok(b) = serde_json::to_vec(what) else { return };
        let b: Arc<[u8]> = b.into();
        g.all.iter().for_each(|p| p.to.text(&b));
    }

    /// Tells how something is right now. It is looked at when nobody else can speak, so nothing older ever comes
    /// after something newer. `None`: there is nothing to say.
    pub fn tell_now(&self, what: impl FnOnce() -> Option<Value>) {
        let g = lock(&self.pages);
        if !g.all.is_empty()
            && let Some(v) = what()
        {
            g.all.iter().for_each(|p| p.to.json(&v));
        }
    }

    fn changed(&self, dir: &Path) {
        for p in &lock(&self.pages).all {
            p.folders.iter().filter(|(_, at)| at == dir).for_each(|(name, _)| p.to.json(&json!({"changed": name})));
        }
    }

    /// `was` is what the page has seen each of them like.
    fn see(&self, id: u64, folders: &[(String, PathBuf)], was: &[Option<String>]) {
        let mut before = Vec::new();
        if let Some(p) = lock(&self.pages).all.iter_mut().find(|p| p.id == id) {
            before = std::mem::replace(&mut p.folders, folders.to_vec());
        }
        // Not under the same lock: a broken drive can take for ever, and the other pages have nothing to do
        // with it.
        let others = self.watch.set(|| lock(&self.pages).all.iter().flat_map(|p| p.folders.iter().map(|(_, at)| at.clone())).collect());
        others.iter().for_each(|at| self.changed(at));
        // What came after the page had read it and before we looked. Only the first time, for there are folders
        // that are never the same.
        for (f, was) in folders.iter().zip(was) {
            if !before.contains(f) && files::mark(&f.1) != *was {
                self.changed(&f.1);
            }
        }
    }
}

/// Runs as long as the page is open.
pub fn page(app: &Arc<App>, req: &mut Request) -> Result<(), Fail> {
    let (mut from, to) = ws::accept(req)?;
    trash::tidy_sometimes();
    // Before, for the same reason as in `see`. What is plugged in meanwhile is told a moment later.
    let places = mounts::places(app);
    let id = {
        let mut g = lock(&app.live.pages);
        // Under the same lock as everything that is told, so nothing falls in between.
        to.json(&json!({
            "hello": {"data": to_text(&app.data), "home": to_text(&app.home), "version": env!("CARGO_PKG_VERSION")},
            "places": places,
            "jobs": app.jobs.view(),
            "terms": app.terms.view(),
        }));
        g.last += 1;
        let id = g.last;
        g.all.push(Page { id, to, folders: Vec::new() });
        app.live.came.notify_all();
        id
    };
    while let Some(m) = from.next() {
        let Message::Text(t) = m else { continue };
        let Ok(Asked { watch }) = serde_json::from_str(&t) else { continue };
        let (folders, was): (Vec<_>, Vec<_>) = watch.into_iter().take(MOST_FOLDERS).filter_map(|(name, was)| real(&name, &app.home).ok().map(|at| ((name, at), was))).unzip();
        app.live.see(id, &folders, &was);
    }
    lock(&app.live.pages).all.retain(|p| p.id != id);
    app.live.see(id, &[], &[]);
    Ok(())
}

/// Nothing here wakes up the car's processor while no page is open, except a drive that comes or goes.
pub fn begin(app: &Arc<App>) {
    let a = app.clone();
    std::thread::spawn(move || {
        let mut last = Vec::new();
        mounts::each_change(|| {
            // The car mounts a drive in several steps.
            std::thread::sleep(Duration::from_millis(400));
            if a.live.anybody() {
                let now = mounts::places(&a);
                if now != last {
                    a.live.tell(&json!({"places": now}));
                    last = now;
                }
            }
        });
    });
    let a = app.clone();
    std::thread::spawn(move || {
        let mut last = Vec::new();
        let mut quiet = 0;
        loop {
            a.live.wait_for_somebody();
            a.live.tell_now(|| {
                let now = a.terms.view();
                let new = if now != last { Some(json!({"terms": now})) } else { (quiet >= QUIET).then(|| json!({})) };
                quiet = if new.is_some() { 0 } else { quiet + 1 };
                last = now;
                new
            });
            std::thread::sleep(GLANCE);
        }
    });
    let a = app.clone();
    std::thread::spawn(move || a.live.watch.each(TOGETHER, |dir| a.live.changed(dir)));
}

#[cfg(target_os = "linux")]
mod watch {
    use std::collections::{BTreeSet, HashMap};
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::Duration;

    use crate::lock;

    const WHAT: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ONLYDIR;

    /// One for all pages, because a system has only so many of them.
    pub struct Watch(i32, Mutex<HashMap<PathBuf, i32>>);

    impl Watch {
        pub fn new() -> Self {
            // SAFETY: a plain call. Without it pages are just not told.
            Self(unsafe { libc::inotify_init1(libc::IN_CLOEXEC) }, Mutex::default())
        }

        /// `folders` is asked when it is our turn, so the last one to come knows best. Returns those that are not
        /// the same folder any more. What the system has to say about the old one will find nobody.
        pub fn set(&self, folders: impl FnOnce() -> BTreeSet<PathBuf>) -> Vec<PathBuf> {
            let mut have = lock(&self.1);
            let want = folders();
            let mut gone: Vec<i32> = have.extract_if(|p, _| !want.contains(p)).map(|(_, wd)| wd).collect();
            let mut others = Vec::new();
            for p in want {
                // Again even for a known one, because it may have been deleted and created again.
                let Ok(c) = CString::new(p.as_os_str().as_bytes()) else { continue };
                // SAFETY: a valid string.
                let wd = unsafe { libc::inotify_add_watch(self.0, c.as_ptr(), WHAT) };
                if wd >= 0
                    && let Some(old) = have.insert(p.clone(), wd)
                    && old != wd
                {
                    gone.push(old);
                    others.push(p);
                }
            }
            // Two names of one folder share a number, which has to stay until the last of them goes.
            for wd in gone.into_iter().filter(|wd| !have.values().any(|w| w == wd)) {
                // SAFETY: a number that the system gave.
                unsafe { libc::inotify_rm_watch(self.0, wd) };
            }
            others
        }

        pub fn each(&self, together: Duration, mut then: impl FnMut(&Path)) {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut hit = BTreeSet::new();
                // SAFETY: the buffer is as long as said. Entries are read byte by byte, so they need not be aligned.
                let n = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
                let Ok(n) = usize::try_from(n) else {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted { continue }
                    return;
                };
                let mut at = 0;
                while at + 16 <= n {
                    let word = |i: usize| buf[at + i..at + i + 4].try_into().map(u32::from_ne_bytes).unwrap_or_default();
                    hit.insert(word(0) as i32);
                    at += 16 + word(12) as usize;
                }
                let folders: Vec<PathBuf> = lock(&self.1).iter().filter(|(_, wd)| hit.contains(wd)).map(|(p, _)| p.clone()).collect();
                folders.iter().for_each(|p| then(p));
                // Whatever comes meanwhile waits in the queue and is one more change afterwards.
                std::thread::sleep(together);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod watch {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub struct Watch;

    impl Watch {
        pub fn new() -> Self {
            Self
        }
        pub fn set(&self, _: impl FnOnce() -> BTreeSet<PathBuf>) -> Vec<PathBuf> {
            Vec::new()
        }
        pub fn each(&self, _: Duration, _: impl FnMut(&Path)) {}
    }
}
