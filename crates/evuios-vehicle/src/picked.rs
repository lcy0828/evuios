//! The one camera picture that the car's computers send only on request, to port 9895. On cars with the third
//! driving computer that is the only way to see from the B pillars. The car's own camera page, its video calls
//! and we share it: each has a turn of its own, and the car shows the one with the highest number. We take the
//! lowest, so nothing of the car's own ever waits for us, and we give it back as soon as nobody looks.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::Mutex;

use crate::dbus::{Bus, Whom};

pub const PORT: u16 = 9895;
const SOCKET: &str = "var/run/dbus/system_bus_socket";
/// Which driving computer the car has. 4 is the third one; the next sends the pillars all the time.
const COMPUTER: &str = "var/etc/dashw";
const DEBUG: Whom = Whom { service: "com.tesla.Debug", path: "/Debug", interface: "com.tesla.Debug" };
const SCREEN: Whom = Whom { service: "com.tesla.CenterDisplayDbus", path: "/CenterDisplayDbus", interface: "com.tesla.CenterDisplayDbus" };
/// "ServicePreview", the turn of the car's own camera page.
const TURN: u32 = 0;
const NOTHING: u32 = 0;
const LATE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pillar {
    Left,
    Right,
    /// Only for local processing. Never send the original grid to a viewer.
    Pair,
}

impl Pillar {
    fn number(self) -> u32 {
        match self {
            Self::Left => 5,
            Self::Right => 7,
            Self::Pair => 10,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Left => "leftpillar",
            Self::Right => "rightpillar",
            Self::Pair => "octa",
        }
    }
}

/// What the car says about it, in one spelling. `None`: no camera at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    wanted: Option<String>,
    showing: Option<String>,
}

impl Said {
    pub fn is_wanted(&self, p: Pillar) -> bool {
        self.wanted.as_deref() == Some(p.name())
    }

    pub fn is_showing(&self, p: Pillar) -> bool {
        self.showing.as_deref() == Some(p.name())
    }

    /// Whatever arrives now is from somewhere else.
    pub fn is_showing_another(&self, p: Pillar) -> bool {
        self.showing.is_some() && !self.is_showing(p)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The car does not answer, or it sleeps.
    Away,
    /// The car needs it itself.
    Taken,
    /// It has heard us and did not do it.
    Ignored,
}

pub struct PickedCamera {
    root: PathBuf,
    /// Says across a crash that there is something to give back.
    note: PathBuf,
    mine: Mutex<Option<Pillar>>,
    is_over: AtomicBool,
}

impl PickedCamera {
    pub fn new(root: &Path, run_root: &Path) -> Self {
        let note = run_root.join("camera-asked-for");
        let mine = std::fs::read_to_string(&note).ok().and_then(|s| {
            [Pillar::Left, Pillar::Right, Pillar::Pair].into_iter().find(|p| s.trim() == p.name())
        });
        Self { root: root.to_owned(), note, mine: Mutex::new(mine), is_over: AtomicBool::new(false) }
    }

    /// Whether this car sends its pillars this way.
    pub fn is_needed(&self) -> bool {
        std::fs::read_to_string(self.root.join(COMPUTER)).is_ok_and(|s| s.trim() == "4")
    }

    /// Only the camera layout measured on this hardware and firmware is known.
    pub fn has_grid(&self) -> bool {
        self.is_needed() && std::fs::read_to_string(self.root.join("etc/customer-version")).is_ok_and(|v| v.trim() == "2026.26.200.11")
    }

    async fn bus(&self) -> Result<Bus> {
        Bus::connect(&self.root.join(SOCKET)).await
    }

    pub async fn look(&self) -> Result<Said> {
        in_time(async { read(&mut self.bus().await?).await }).await
    }

    /// Returns once the car has understood. The picture follows a moment later.
    pub async fn take(&self, p: Pillar) -> std::result::Result<(), Refusal> {
        let mut mine = self.mine.lock().await;
        if self.is_over.load(Ordering::Relaxed) {
            return Err(Refusal::Away);
        }
        let now = self.look().await.map_err(|_| Refusal::Away)?;
        if p == Pillar::Pair && now.is_wanted(p) && *mine != Some(p) {
            return Err(Refusal::Taken);
        }
        if now.is_wanted(p) {
            // Either still ours, or the car's own page shows the same: then it is not ours to give back.
            return Ok(());
        }
        if now.wanted.is_some() && !mine.is_some_and(|m| now.is_wanted(m)) {
            return Err(Refusal::Taken);
        }
        // First the note: better one too many than a camera that stays on.
        std::fs::write(&self.note, p.name()).map_err(|_| Refusal::Away)?;
        *mine = Some(p);
        self.ask_for(p.number()).await.map_err(|_| Refusal::Away)?;
        for _ in 0..10 {
            if self.look().await.map_err(|_| Refusal::Away)?.is_wanted(p) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(Refusal::Ignored)
    }

    /// Whether this is settled. If not, the car uses the camera for something else at the moment, or it does
    /// not answer: try again later, because our turn is still waiting behind that. `p`: only if it is this
    /// one, somebody may have asked for the other in the meantime.
    pub async fn give_back(&self, p: Option<Pillar>) -> bool {
        let mut mine = self.mine.lock().await;
        let Some(m) = *mine else { return true };
        if p.is_some_and(|p| p != m) {
            return true;
        }
        let Ok(now) = self.look().await else { return false };
        if now.is_wanted(m) {
            if self.ask_for(NOTHING).await.is_err() {
                return false;
            }
        } else if now.wanted.is_some() {
            // Asking for nothing now could just as well switch off the car's own page, which has the same turn.
            return false;
        }
        *mine = None;
        let _ = std::fs::remove_file(&self.note);
        true
    }

    /// Before the program ends. Who still waits for the other side must not get it after that: nobody would be
    /// left to give it back.
    pub async fn end(&self) {
        self.is_over.store(true, Ordering::Relaxed);
        self.give_back(None).await;
    }

    async fn ask_for(&self, camera: u32) -> Result<()> {
        let done = in_time(async { self.bus().await?.tell(&SCREEN, "requestSelectableCamera", &[TURN, camera]).await }).await?;
        if done { Ok(()) } else { Err(ErrorKind::NotConnected.into()) }
    }
}

async fn in_time<T>(f: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(LATE, f).await.unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
}

async fn read(bus: &mut Bus) -> Result<Said> {
    let mut said = bus.ask(&DEBUG, "get_data_value", &[&["GUI_selectableCameraRequest"], &["GUI_selectableCameraActive"]]).await?.into_iter();
    let mut next = || said.next().flatten().filter(|a| a.yes).map(|a| a.text.replace(' ', "").to_lowercase());
    // Without the first there is no telling whether the car uses it.
    let wanted = next().filter(|t| !matches!(t.as_str(), "" | "<invalid>" | "@invalid")).ok_or_else(|| Error::from(ErrorKind::NotFound))?;
    let is_one = |t: &String| !matches!(t.as_str(), "" | "none" | "<invalid>" | "@invalid");
    Ok(Said { wanted: Some(wanted).filter(is_one), showing: next().filter(is_one) })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as Shared};

    use super::*;
    use crate::dbus::fake::{Signals, start};

    struct World {
        root: PathBuf,
        car: Arc<Shared<Signals>>,
        camera: PickedCamera,
    }

    fn world(name: &str) -> World {
        let root = PathBuf::from(format!("/tmp/evt-picked-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let car = Arc::new(Shared::new(Signals::default()));
        for s in ["Request", "Active"] {
            car.lock().unwrap().now.insert(format!("GUI_selectableCamera{s}"), "None".into());
        }
        start(&root.join(SOCKET), car.clone());
        World { camera: PickedCamera::new(&root, &root), root, car }
    }

    impl World {
        fn wanted(&self) -> String {
            self.car.lock().unwrap().now["GUI_selectableCameraRequest"].clone()
        }

        fn other(&self, reason: u32, camera: u32) {
            self.car.lock().unwrap().turn(reason, camera);
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[tokio::test]
    async fn one_pillar_after_the_other_and_nothing_stays_on() {
        let w = world("both");
        assert_eq!(w.camera.take(Pillar::Left).await, Ok(()));
        assert_eq!(w.wanted(), "LeftPillar");
        assert!(w.camera.look().await.unwrap().is_showing(Pillar::Left));
        assert_eq!(w.camera.take(Pillar::Right).await, Ok(()));
        // Who looked at the left one gives nothing back that is not theirs any more.
        assert!(w.camera.give_back(Some(Pillar::Left)).await);
        assert_eq!(w.wanted(), "RightPillar");
        assert!(w.camera.give_back(Some(Pillar::Right)).await);
        assert_eq!(w.wanted(), "None");
        assert!(!w.root.join("camera-asked-for").exists());
    }

    #[tokio::test]
    async fn what_the_car_needs_itself_is_left_alone() {
        let w = world("taken");
        w.other(3, 1);
        assert_eq!(w.camera.take(Pillar::Left).await, Err(Refusal::Taken));
        w.other(3, 0);
        assert_eq!(w.camera.take(Pillar::Left).await, Ok(()));
        // A video call begins while somebody looks, and ends after they have stopped.
        w.other(3, 1);
        assert_eq!(w.wanted(), "Selfie");
        assert!(!w.camera.give_back(Some(Pillar::Left)).await);
        assert_eq!(w.wanted(), "Selfie");
        w.other(3, 0);
        assert_eq!(w.wanted(), "LeftPillar");
        assert!(w.camera.give_back(Some(Pillar::Left)).await);
        assert_eq!(w.wanted(), "None");
    }

    #[tokio::test]
    async fn the_cars_own_page_keeps_what_it_shows() {
        let w = world("page");
        w.other(0, 5);
        assert_eq!(w.camera.take(Pillar::Left).await, Ok(()));
        assert!(w.camera.give_back(Some(Pillar::Left)).await);
        assert_eq!(w.wanted(), "LeftPillar");
        assert_eq!(w.camera.take(Pillar::Right).await, Err(Refusal::Taken));
    }

    #[tokio::test]
    async fn after_a_crash_it_is_still_given_back() {
        let w = world("crash");
        assert_eq!(w.camera.take(Pillar::Right).await, Ok(()));
        let next = PickedCamera::new(&w.root, &w.root);
        assert!(next.give_back(None).await);
        assert_eq!(w.wanted(), "None");
    }

    #[tokio::test]
    async fn the_grid_belongs_to_its_requester_even_after_a_restart() {
        let w = world("grid");
        w.other(0, 10);
        assert_eq!(w.camera.take(Pillar::Pair).await, Err(Refusal::Taken));
        assert!(w.camera.give_back(None).await);
        assert_eq!(w.wanted(), "Octa");
        w.other(0, 0);
        w.camera.take(Pillar::Pair).await.unwrap();
        assert!(w.camera.look().await.unwrap().is_showing(Pillar::Pair));
        let next = PickedCamera::new(&w.root, &w.root);
        w.other(3, 1);
        assert!(!next.give_back(None).await);
        assert_eq!(w.wanted(), "Selfie");
        w.other(3, 0);
        assert!(next.give_back(None).await);
        assert_eq!(w.wanted(), "None");
        std::fs::write(w.root.join("camera-asked-for"), "unknown").unwrap();
        w.other(0, 7);
        assert!(PickedCamera::new(&w.root, &w.root).give_back(None).await);
        assert_eq!(w.wanted(), "RightPillar");
    }

    #[tokio::test]
    async fn nobody_gets_it_after_the_end() {
        let w = world("end");
        assert_eq!(w.camera.take(Pillar::Left).await, Ok(()));
        w.camera.end().await;
        assert_eq!(w.wanted(), "None");
        assert_eq!(w.camera.take(Pillar::Right).await, Err(Refusal::Away));
        assert_eq!(w.wanted(), "None");
    }

    #[tokio::test]
    async fn a_car_that_does_not_answer_is_not_asked() {
        let w = world("away");
        w.car.lock().unwrap().now.insert("GUI_selectableCameraRequest".into(), "<invalid>".into());
        assert_eq!(w.camera.take(Pillar::Left).await, Err(Refusal::Away));
        w.car.lock().unwrap().is_away = true;
        assert_eq!(w.camera.take(Pillar::Left).await, Err(Refusal::Away));
        assert!(w.camera.give_back(None).await, "there was nothing to give back");
    }

    #[test]
    fn only_the_third_computer_needs_it() {
        let root = PathBuf::from(format!("/tmp/evt-picked-which-{}", std::process::id()));
        std::fs::create_dir_all(root.join("var/etc")).unwrap();
        let camera = PickedCamera::new(&root, &root);
        assert!(!camera.is_needed());
        for (is, needed) in [("3\n", false), ("4\n", true), ("5\n", false)] {
            std::fs::write(root.join(COMPUTER), is).unwrap();
            assert_eq!(camera.is_needed(), needed, "{is}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
