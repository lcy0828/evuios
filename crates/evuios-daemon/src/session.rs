//! Who is calling, and is anybody looking?
//!
//! Every load of an app page gets its own token. The system shell around the page confirms that it
//! really is showing that page and whether it is visible; the page cannot claim that itself.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::Notify;

/// Calls from a page that has just loaded wait this long for the shell to confirm it, and calls that
/// come back after a loss of signal wait this long for the shell to come back too.
pub const BIND_WAIT: Duration = Duration::from_secs(3);
/// Tokens of pages that vanished without a word.
const FORGET_AFTER: Duration = Duration::from_secs(12 * 3600);
/// The browser may have been closed, or have lost its signal for a while.
const BACK_WITHIN: Duration = Duration::from_secs(600);
/// A shell loads its frame about when it connects, and reconnects after a short loss of signal.
const FRAME_GRACE: Duration = Duration::from_secs(60);

pub fn random_hex<const N: usize>() -> String {
    let mut raw = [0u8; N];
    getrandom::getrandom(&mut raw).expect("OS random source unavailable");
    hex::encode(raw)
}

#[derive(Clone, Debug)]
pub struct Session {
    pub app_id: String,
    /// Opened on the car's own screen (not on a phone or computer elsewhere).
    pub in_car: bool,
    /// The page has its own origin; false in sandbox mode.
    pub own_origin: bool,
    pub shell: Option<String>,
    created: Instant,
    seen: Instant,
}

#[derive(Clone, Debug)]
struct Page {
    /// `None` for the desk itself.
    app_id: Option<String>,
    /// The desk that shows this app. Its event stream is the sign of life for everything on it.
    desk: Option<String>,
    /// Leads to the app's files from a sandboxed frame, whose requests carry no unlock cookie.
    frame: String,
    in_car: bool,
    visible: bool,
    /// Heard, though maybe not seen. Decides only who gets the steering wheel's media keys.
    playing: bool,
    streams: u32,
    seen: Instant,
}

#[derive(Default)]
struct Inner {
    sessions: BTreeMap<String, Session>,
    /// The desks, and a page for every app on one of them.
    pages: BTreeMap<String, Page>,
}

impl Inner {
    fn desk_of<'a>(&'a self, p: &'a Page) -> Option<&'a Page> {
        match &p.desk {
            Some(d) => self.pages.get(d),
            None => Some(p),
        }
    }

    fn is_alive(&self, p: &Page) -> bool {
        self.desk_of(p).is_some_and(|d| d.streams > 0)
    }

    fn is_shown(&self, p: &Page) -> bool {
        p.visible && self.desk_of(p).is_some_and(|d| d.visible && d.streams > 0)
    }

    fn page_of(&self, token: &str) -> Option<&Page> {
        self.pages.get(self.sessions.get(token)?.shell.as_ref()?)
    }
}

#[derive(Default)]
pub struct Sessions {
    inner: Mutex<Inner>,
    changed: Notify,
}

impl Sessions {
    pub fn open(&self, app_id: &str, in_car: bool, own_origin: bool) -> String {
        let (token, now) = (random_hex::<24>(), Instant::now());
        let mut g = self.inner.lock().unwrap();
        g.sessions.retain(|_, s| now.duration_since(s.seen) < FORGET_AFTER);
        g.pages.retain(|_, p| p.streams > 0 || p.desk.is_some() || now.duration_since(p.seen) < FORGET_AFTER);
        let desks: Vec<String> = g.pages.iter().filter(|(_, p)| p.desk.is_none()).map(|(k, _)| k.clone()).collect();
        g.pages.retain(|_, p| p.desk.as_ref().is_none_or(|d| desks.contains(d)));
        g.sessions.insert(token.clone(), Session { app_id: app_id.into(), in_car, own_origin, shell: None, created: now, seen: now });
        token
    }

    pub fn get(&self, token: &str) -> Option<Session> {
        let mut g = self.inner.lock().unwrap();
        let s = g.sessions.get_mut(token)?;
        s.seen = Instant::now();
        Some(s.clone())
    }

    /// A new desk, or with `on` an app on one. `None` when that desk does not exist.
    fn add_page(&self, on: Option<(&str, &str)>, in_car: bool) -> Option<String> {
        let id = random_hex::<16>();
        let mut g = self.inner.lock().unwrap();
        if let Some((desk, _)) = on {
            g.pages.get(desk).filter(|p| p.desk.is_none() && p.in_car == in_car)?;
        }
        let (desk, app_id) = (on.map(|o| o.0.to_owned()), on.map(|o| o.1.to_owned()));
        g.pages.insert(id.clone(), Page { app_id, desk, frame: random_hex::<16>(), in_car, visible: true, playing: false, streams: 0, seen: Instant::now() });
        Some(id)
    }

    pub fn open_desk(&self, in_car: bool) -> String {
        self.add_page(None, in_car).expect("needs nothing")
    }

    /// True if at least one in-car EvuiOS desktop shell is currently connected and visible on screen.
    pub fn has_visible_in_car_desk(&self) -> bool {
        let g = self.inner.lock().unwrap();
        g.pages
            .values()
            .any(|p| p.desk.is_none() && p.in_car && p.visible && p.streams > 0)
    }

    pub fn open_page(&self, desk: &str, app_id: &str, in_car: bool) -> Option<String> {
        self.add_page(Some((desk, app_id)), in_car)
    }

    /// The desk took the app away. Its tokens end with it.
    pub fn close_page(&self, page: &str) {
        let mut g = self.inner.lock().unwrap();
        if g.pages.get(page).is_some_and(|p| p.desk.is_some()) {
            g.pages.remove(page);
            g.sessions.retain(|_, s| s.shell.as_deref() != Some(page));
        }
        drop(g);
        self.changed.notify_waiters();
    }

    pub fn frame_key(&self, page: &str) -> String {
        self.inner.lock().unwrap().pages.get(page).map(|p| p.frame.clone()).unwrap_or_default()
    }

    /// The app this key belongs to, while the shell it was made for is open.
    pub fn app_of_frame(&self, key: &str) -> Option<String> {
        let g = self.inner.lock().unwrap();
        let p = g.pages.values().find(|p| p.frame == key && !p.in_car)?;
        p.app_id.clone().filter(|_| g.is_alive(p) || g.desk_of(p).is_some_and(|d| d.seen.elapsed() < FRAME_GRACE))
    }

    /// The shell vouches for the page inside it. A page of another app cannot be slipped in.
    pub fn bind(&self, page: &str, session: &str) -> bool {
        let mut g = self.inner.lock().unwrap();
        let Some(app) = g.pages.get(page).and_then(|p| p.app_id.clone()) else { return false };
        let ok = g.sessions.get_mut(session).filter(|s| s.app_id == app).map(|s| s.shell = Some(page.into())).is_some();
        drop(g);
        self.changed.notify_waiters();
        ok
    }

    pub fn set_visible(&self, page: &str, visible: bool, playing: bool) {
        if let Some(p) = self.inner.lock().unwrap().pages.get_mut(page) {
            (p.visible, p.playing, p.seen) = (visible, playing, Instant::now());
        }
        self.changed.notify_waiters();
    }

    pub fn page_exists(&self, page: &str) -> bool {
        self.inner.lock().unwrap().pages.contains_key(page)
    }

    /// Counts while the page's event stream is open; dropping the guard ends it.
    pub fn connect<'a>(&'a self, page: &str) -> Connected<'a> {
        self.count(page, 1);
        Connected { sessions: self, page: page.into() }
    }

    fn count(&self, page: &str, by: i32) {
        if let Some(p) = self.inner.lock().unwrap().pages.get_mut(page) {
            (p.streams, p.seen) = (p.streams.saturating_add_signed(by), Instant::now());
        }
        self.changed.notify_waiters();
    }

    pub fn in_use(&self, token: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.page_of(token).is_some_and(|p| g.is_shown(p))
    }

    /// Open somewhere, though maybe behind another app.
    pub fn is_there(&self, token: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.page_of(token).is_some_and(|p| g.is_alive(p))
    }

    /// Open, or gone for so short a time that it may come back.
    pub fn is_around(&self, token: &str) -> bool {
        let g = self.inner.lock().unwrap();
        match g.page_of(token).and_then(|p| g.desk_of(p)) {
            Some(desk) => desk.streams > 0 || desk.seen.elapsed() < BACK_WITHIN,
            None => g.sessions.get(token).is_some_and(|s| s.created.elapsed() < BACK_WITHIN),
        }
    }

    /// Seen, or at least heard: music goes on while another app is on the screen.
    pub fn seen_or_heard(&self, token: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.page_of(token).is_some_and(|p| g.is_shown(p) || p.playing && g.is_alive(p))
    }

    pub async fn in_use_or_wait(&self, token: &str) -> bool {
        self.wait_until(token, |s| s.in_use(token)).await
    }

    pub async fn seen_or_heard_or_wait(&self, token: &str) -> bool {
        self.wait_until(token, |s| s.seen_or_heard(token)).await
    }

    /// A page's first call may come before the desk has vouched for it.
    async fn wait_until(&self, token: &str, ok: impl Fn(&Self) -> bool) -> bool {
        loop {
            let changed = self.changed.notified();
            if ok(self) {
                return true;
            }
            let left = {
                let g = self.inner.lock().unwrap();
                let Some(s) = g.sessions.get(token) else { return false };
                let gone = g.page_of(token).and_then(|p| g.desk_of(p)).filter(|d| d.streams == 0).map(|d| d.seen.elapsed());
                BIND_WAIT.saturating_sub(s.created.elapsed().min(gone.unwrap_or(Duration::MAX)))
            };
            if left.is_zero() || tokio::time::timeout(left, changed).await.is_err() {
                return ok(self);
            }
        }
    }

    pub fn is_open(&self, app_id: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.pages.values().any(|p| p.app_id.as_deref() == Some(app_id) && g.is_alive(p))
    }

    /// The apps that are heard, wherever they are open.
    pub fn playing(&self) -> BTreeSet<String> {
        let g = self.inner.lock().unwrap();
        g.pages.values().filter(|p| p.playing && g.is_alive(p)).filter_map(|p| p.app_id.clone()).collect()
    }

    /// Is any EvuiOS page open on the car's screen that could ask the owner something?
    pub fn has_display(&self) -> bool {
        self.inner.lock().unwrap().pages.values().any(|p| p.in_car && p.desk.is_none() && p.visible && p.streams > 0)
    }

    /// The shell showing this session, if it is on the car's screen.
    pub fn display_of(&self, token: &str) -> Option<String> {
        let g = self.inner.lock().unwrap();
        let id = g.sessions.get(token)?.shell.clone()?;
        g.pages.get(&id).filter(|p| p.in_car && g.is_shown(p)).map(|_| id.clone())
    }

    /// Is this page, a desk or an app on one, in front of the owner on the car's screen?
    pub fn on_screen(&self, page: &str) -> bool {
        let g = self.inner.lock().unwrap();
        g.pages.get(page).is_some_and(|p| p.in_car && g.is_shown(p))
    }

    /// The page of this app that the owner is looking at in the car.
    pub fn screen_of(&self, app_id: &str) -> Option<String> {
        let g = self.inner.lock().unwrap();
        g.pages.iter().find(|(_, p)| p.app_id.as_deref() == Some(app_id) && p.in_car && g.is_shown(p)).map(|(id, _)| id.clone())
    }

    pub fn app_on(&self, page: &str) -> Option<String> {
        self.inner.lock().unwrap().pages.get(page)?.app_id.clone()
    }

    /// Returns once this page is closed, or the browser around it has been gone for a moment.
    pub async fn until_gone(&self, page: &str) {
        loop {
            let changed = self.changed.notified();
            let left = {
                let g = self.inner.lock().unwrap();
                let Some(desk) = g.pages.get(page).and_then(|p| g.desk_of(p)) else { return };
                (desk.streams == 0).then(|| BIND_WAIT.saturating_sub(desk.seen.elapsed()))
            };
            match left {
                Some(d) if d.is_zero() => return,
                Some(d) => drop(tokio::time::timeout(d, changed).await),
                None => changed.await,
            }
        }
    }

    /// The shell around this session, wherever it is open.
    pub fn shell_of(&self, token: &str) -> Option<String> {
        self.inner.lock().unwrap().sessions.get(token)?.shell.clone()
    }

    pub fn end_app(&self, app_id: &str) {
        self.inner.lock().unwrap().sessions.retain(|_, s| s.app_id != app_id);
    }
}

pub struct Connected<'a> {
    sessions: &'a Sessions,
    page: String,
}

impl Drop for Connected<'_> {
    fn drop(&mut self) {
        self.sessions.count(&self.page, -1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_page_is_in_use_only_while_its_own_shell_shows_it() {
        let s = Sessions::default();
        let page = s.open("a.x", true, true);
        let desk = s.open_desk(true);
        let shell = s.open_page(&desk, "a.x", true).unwrap();
        let other = s.open_page(&desk, "b.y", true).unwrap();
        assert!(s.open_page("nope", "a.x", true).is_none() && s.open_page(&shell, "a.x", true).is_none() && s.open_page(&desk, "a.x", false).is_none());
        assert!(!s.bind(&other, &page) && !s.bind(&desk, &page) && !s.bind("nope", &page));
        assert!(!s.in_use(&page) && !s.has_display());
        assert!(s.bind(&shell, &page));
        assert!(!s.in_use(&page), "bound, but the shell is not connected");
        {
            let _c = s.connect(&desk);
            assert!(s.in_use(&page) && s.has_display());
            assert_eq!(s.display_of(&page), Some(shell.clone()));
            s.set_visible(&desk, false, false);
            assert!(!s.in_use(&page) && !s.has_display());
            s.set_visible(&desk, true, false);
            // Another app is in front. Only being heard keeps the media keys, and nothing else.
            s.set_visible(&shell, false, false);
            assert!(!s.in_use(&page) && !s.seen_or_heard(&page) && s.has_display() && s.is_open("a.x") && s.is_there(&page));
            s.set_visible(&shell, false, true);
            assert!(!s.in_use(&page) && s.seen_or_heard(&page) && s.display_of(&page).is_none());
            s.set_visible(&shell, true, false);
            assert!(s.in_use(&page));
        }
        assert!(!s.in_use(&page) && !s.is_there(&page), "closed");
        s.close_page(&desk);
        assert!(s.page_exists(&desk) && s.get(&page).is_some());
        s.close_page(&shell);
        assert!(s.get(&page).is_none() && !s.is_open("a.x"));
        let again = s.open("b.y", true, true);
        s.end_app("b.y");
        assert!(s.get(&again).is_none());
    }

    #[tokio::test]
    async fn the_first_call_of_a_page_waits_for_its_shell() {
        let s = std::sync::Arc::new(Sessions::default());
        let page = s.open("a.x", true, true);
        let desk = s.open_desk(true);
        let shell = s.open_page(&desk, "a.x", true).unwrap();
        let (s2, p2) = (s.clone(), page.clone());
        let waiting = tokio::spawn(async move { s2.in_use_or_wait(&p2).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _c = s.connect(&desk);
        s.bind(&shell, &page);
        assert!(waiting.await.unwrap());
    }

    #[tokio::test]
    async fn after_a_loss_of_signal_a_page_waits_for_its_shell_but_not_for_the_owner() {
        let s = std::sync::Arc::new(Sessions::default());
        let page = s.open("a.x", false, true);
        let desk = s.open_desk(false);
        let shell = s.open_page(&desk, "a.x", false).unwrap();
        s.bind(&shell, &page);
        let lost = s.connect(&desk);
        s.inner.lock().unwrap().sessions.get_mut(&page).unwrap().created = Instant::now().checked_sub(BIND_WAIT * 2).unwrap();
        drop(lost);
        let (s2, p2) = (s.clone(), page.clone());
        let waiting = tokio::spawn(async move { s2.in_use_or_wait(&p2).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!waiting.is_finished() && !s.in_use(&page), "nothing is allowed before the shell is back");
        let _back = s.connect(&desk);
        assert!(waiting.await.unwrap());
        s.set_visible(&shell, false, false);
        let t = Instant::now();
        assert!(!s.in_use_or_wait(&page).await && t.elapsed() < Duration::from_millis(500), "put away by the owner");
    }

    #[tokio::test]
    async fn a_page_is_gone_when_it_is_closed_and_not_when_the_signal_drops() {
        let s = std::sync::Arc::new(Sessions::default());
        let desk = s.open_desk(true);
        let shell = s.open_page(&desk, "a.x", true).unwrap();
        let open = s.connect(&desk);
        assert!(s.on_screen(&desk) && s.on_screen(&shell) && s.screen_of("a.x") == Some(shell.clone()) && s.app_on(&shell).as_deref() == Some("a.x"));
        assert!(s.screen_of("b.y").is_none() && s.app_on(&desk).is_none() && !s.on_screen("nope"));
        let gone = |page: &String| {
            let (s, page) = (s.clone(), page.clone());
            tokio::spawn(async move { s.until_gone(&page).await })
        };
        let (app, whole) = (gone(&shell), gone(&desk));
        drop(open);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _back = s.connect(&desk);
        s.set_visible(&shell, false, false);
        tokio::time::sleep(BIND_WAIT + Duration::from_millis(200)).await;
        assert!(!app.is_finished() && !whole.is_finished() && !s.on_screen(&shell));
        s.close_page(&shell);
        tokio::time::timeout(Duration::from_secs(1), app).await.unwrap().unwrap();
        assert!(!whole.is_finished());
        drop(_back);
        tokio::time::timeout(BIND_WAIT * 2, whole).await.unwrap().unwrap();
    }

    #[test]
    fn a_frame_key_leads_to_one_app_and_only_away_from_the_car() {
        let s = Sessions::default();
        let store = s.open_desk(false);
        let remote = s.open_page(&store, "a.x", false).unwrap();
        let car = s.open_page(&s.open_desk(true), "a.x", true).unwrap();
        let key = s.frame_key(&remote);
        assert_eq!(s.app_of_frame(&key).as_deref(), Some("a.x"));
        assert!(s.app_of_frame(&s.frame_key(&car)).is_none() && s.app_of_frame(&s.frame_key(&store)).is_none());
        assert!(s.app_of_frame("").is_none() && s.app_of_frame(&remote).is_none(), "the page's own id is not its key");
        if let Some(p) = s.inner.lock().unwrap().pages.get_mut(&store) {
            p.seen = Instant::now().checked_sub(FRAME_GRACE * 2).unwrap();
        }
        assert!(s.app_of_frame(&key).is_none(), "closed");
    }
}
