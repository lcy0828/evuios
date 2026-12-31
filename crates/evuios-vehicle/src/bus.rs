//! The car without anything of ours inside its own interface. Its system has a service, `com.tesla.Debug`,
//! that reads and writes every signal by name; the car's own scripts go through it too. It does not say when
//! one changes, so this looks again and again.
//!
//! For the rest of EvuiOS it is one more plugin, with the same words on the same kind of connection. As soon
//! as the real one is there, it steps back.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Error, ErrorKind, Read, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use evpkg_spec::car::{READS, bit};
use evpkg_spec::{Act, CarModel, SignalUnitScale, SignalValueType, VEHICLE_SIGNALS, VehicleSignalSpec, is_valid_raw_signal_name, raw_signal_prefix};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::dbus::{Answer, Bus, Whom};
use crate::{
    ALERT_DISTRACTION, ALERT_DROWSINESS, ALERT_FCW, ALERT_HANDS_ON, ALERT_IMAGE,
    ALERT_PARK_ASSIST, ALERT_TAKEOVER, ALERT_TAKEOVER_NOW, CabinFeed, RawCatalogEntry, RawReading,
    VehicleService, WRITABLE_SIGNALS,
};

const SOCKET: &str = "var/run/dbus/system_bus_socket";
const CAR: Whom = Whom { service: "com.tesla.Debug", path: "/Debug", interface: "com.tesla.Debug" };
/// As often as the plugin looks.
const TURN: Duration = Duration::from_millis(250);
/// Every so many turns: whatever is not gear or speed, all there is while the car sleeps, and what the car
/// did not have before, because its parts start one after the other.
const REST: u32 = 8;
const ASLEEP: u32 = 4;
const MISSING: u32 = 240;
const LATE: Duration = Duration::from_secs(1);
/// The state of sentry mode. Only to read: written, it would say so and nobody would keep watch.
const SENTRY: &str = "GUI_sentryModeState";
/// Native Tesla UI popups (HVAC, Controls drawer, Voice assistant, Mirrors/Seats, etc.).
const POPUP_BOOL_SIGNALS: &[&str] = &[
    "GUI_hvacPopupActive",
    "GUI_controlsDrawerVizVisible",
    "GUI_assistantViewOpen",
    "GUI_carAssistViewOpen",
    "GUI_voiceCommandViewOpen",
    "GUI_bugReportPopupShowing",
    "GUI_ponrPopupActive",
    "GUI_mirrorsPopupVisibility",
    "GUI_seatsPopupVisibility",
    "GUI_ambientColorizerPopupOpen",
];
const VOICE_REC_STATE: &str = "GUI_voiceRecState";
/// ADAS / safety alerts (FCW, ADDW distraction, DDAW drowsiness, Park Assist, AP takeover).
const ALERT_BOOL_SIGNALS: &[&str] = &[
    "GUI_parkAssistActive",
    "PARK_AP_parkAssistActive",
    "GUI_showingAlertImageContextMessage",
    "GUI_autopilotNotificationTakeover",
    "GUI_centerDisplayTakeOverNow",
];
const ALERT_EXTRA_SIGNALS: &[&str] = &[
    "DAS_longCollisionWarning",
    "APP_ADDWSystemStatus",
    "APP_DDAWSystemStatus",
    "GUI_driverDistractionWarningEnabled",
    "GUI_driverDrowsinessWarningEnabled",
    "DAS_autopilotHandsOnState",
];
/// Fast safety & digital-cluster signals sampled at 250 ms while a cabin projection/HUD client is active.
const CABIN_FAST_SIGNALS: &[&str] = &[
    "GUI_backupCameraShowing",
    "GUI_frontFasciaCameraShowing",
    "GUI_blindspotCameraShowing",
    "GUI_gearStripShowingRequest",
    "VAPI_driveRailOn",
    "GUI_leftTurnSignal",
    "GUI_rightTurnSignal",
    "VAPI_turnSignalLeft",
    "VAPI_turnSignalRight",
];
/// Secondary cabin cluster, EV energy, and native Bluetooth/media signals sampled every `REST` (2 s).
const CABIN_SLOW_SIGNALS: &[&str] = &[
    "GUI_blindSpotCamPositions",
    "VAPI_rightHandDrive",
    "GUI_distanceUnits",
    "VAPI_ratedRange",
    "VAPI_isCharging",
    "VAPI_fullPackEnergykWh",
    "VAPI_energyBufferkWh",
    "VAPI_currentEnergykWh",
    "HVAC_outsideTemp",
    "HVAC_insideTemp",
    "HVAC_insideTempValid",
    "DAS_autopilotState",
    "VAPI_autopilotState",
    "GUI_autopilotState",
    "VAPI_fsdActive",
    "GUI_cruiseSetSpeed",
    "VAPI_cruiseSetSpeed",
    "GUI_speedLimit",
    "DAS_speedLimit",
    "VAPI_hvBatteryPower",
    "VAPI_power",
    "BLUETOOTH_A2DPState",
    "BLUETOOTH_A2DPSourceName",
    "GUI_mediaNowPlayingSource",
    "PARROT_playerState",
    "MEDIA_playbackState",
];
const SCREEN_DBUS: Whom = Whom {
    service: "com.tesla.CenterDisplayDbus",
    path: "/CenterDisplayDbus",
    interface: "com.tesla.CenterDisplayDbus",
};
const MEDIA_DBUS: Whom = Whom {
    service: "com.tesla.Media",
    path: "/Media",
    interface: "com.tesla.Media",
};
const MPRIS_DBUS: Whom = Whom {
    service: "org.mpris.MediaPlayer2.tesla",
    path: "/org/mpris/MediaPlayer2",
    interface: "org.mpris.MediaPlayer2.Player",
};
const PHONE_MEDIA_SOURCE: &str = "8";
const NAMED_MEDIA_SOURCES: &[&str] = &[
    "TuneIn", "Stingray", "SiriusXM", "Tidal", "QQ Music", "QQ Music 2", "Ximalaya", "XimalayaWeb", "QQMusicWeb",
    "Spotify", "ApplePodcasts", "Audible", "AmazonMusic", "YouTubeMusic", "TuneInWeb", "SiriusXMWeb", "Caraoke",
    "NetEaseMusicWeb", "Yunting", "Kugou", "AppleMusic",
];
/// Why the car would not switch it on now, or nothing.
const SENTRY_REFUSED: &str = "GUI_sentryModeUnavailableReason";
/// Those of its words an owner can do something about.
const REASONS: &[&str] = &["low_soc", "updating", "dog_mode", "party", "valet_mode", "not_parked"];
/// Where the car's voice assistant has it switched.
const ASSISTANT: Whom = Whom { service: "com.tesla.CarAssistControls", path: "/CarAssistControls", interface: "com.tesla.CarAssistControls" };
/// What it says instead of where the car is. The car's own interface knows, so the plugin does.
const HIDDEN: &str = "<redacted>";
const RETRY: Duration = if cfg!(test) { Duration::from_millis(400) } else { Duration::from_secs(5) };

pub fn is_there(root: &Path) -> bool {
    root.join(SOCKET).exists()
}

/// Until the process ends. `which`: the car, and the number of the table it is from.
pub async fn run(service: Arc<VehicleService>, root: PathBuf, read_only: bool, which: impl Fn() -> (u32, CarModel)) {
    let mut told = String::new();
    loop {
        let since = Instant::now();
        if !service.has_bus_link()
            && let Err(e) = report(&service, &root, read_only, &which).await
        {
            // The same every few seconds would only fill the log.
            let e = e.to_string();
            if e != told {
                tracing::info!(e, "no signals from the car's system bus");
                told = e;
            }
        }
        // What has worked until now deserves another try at once.
        tokio::time::sleep(if since.elapsed() > RETRY { TURN } else { RETRY }).await;
    }
}

/// Ends without an error when somebody else reports.
async fn report(service: &Arc<VehicleService>, root: &Path, read_only: bool, which: &impl Fn() -> (u32, CarModel)) -> Result<()> {
    let bus = in_time(Bus::connect(&root.join(SOCKET))).await?;
    let (table, model) = which();
    let mut car = Car {
        read_only,
        bus,
        root: root.to_path_buf(),
        table,
        model,
        has: BTreeSet::new(),
        said: BTreeMap::new(),
        dark_since: None,
        was_supplement: false,
        vin: vin(&root.join("var/etc/vin")),
    };
    car.find(4).await?;
    let (ours, theirs) = UnixStream::pair()?;
    tokio::spawn(service.clone().serve(theirs, true));
    let (rd, mut wr) = ours.into_split();
    let mut orders = BufReader::new(rd).lines();
    let mut turns = tokio::time::interval(TURN);
    turns.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (mut turn, mut tell) = (0, vec![car.hello()]);
    loop {
        for v in tell.drain(..) {
            if wr.write_all(format!("{v}\n").as_bytes()).await.is_err() {
                return Ok(());
            }
        }
        tell = tokio::select! {
            order = orders.next_line() => {
                let Ok(Some(order)) = order else { return Ok(()) };
                let order: Value = serde_json::from_str(&order).unwrap_or_default();
                if order["cmd"] == "table" {
                    (car.table, car.model) = which();
                    car.has.clear();
                    car.said.clear();
                    car.dark_since = None;
                    car.find(4).await?;
                    vec![car.hello()]
                } else {
                    vec![car.obey(&order).await?]
                }
            }
            _ = turns.tick() => {
                turn += 1;
                if service.has_native_plugin() {
                    car.look_supplement(service, turn).await?
                } else {
                    car.look(turn, service.cabin_fast()).await?
                }
            }
        };
    }
}

async fn in_time<T>(f: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(LATE, f).await.unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
}

struct Car {
    read_only: bool,
    bus: Bus,
    root: PathBuf,
    table: u32,
    model: CarModel,
    /// The signals that are really there.
    has: BTreeSet<String>,
    /// What each of [`READS`] was the last time.
    said: BTreeMap<&'static str, Option<String>>,
    dark_since: Option<Instant>,
    was_supplement: bool,
    vin: String,
}

impl Car {
    async fn ask(&mut self, member: &str, each: &[&[&str]]) -> Result<Vec<Answer>> {
        let said = in_time(self.bus.ask(&CAR, member, each)).await?;
        said.into_iter().collect::<Option<_>>().ok_or_else(|| Error::new(ErrorKind::NotConnected, "com.tesla.Debug does not answer"))
    }

    /// Looks for what it does not know of yet and answers whether there was any. The car's own scripts try
    /// four times before they say that something does not exist.
    async fn find(&mut self, tries: u32) -> Result<bool> {
        let acts = self.model.acts.values().flat_map(|a| std::iter::once(&a.write).chain(&a.done)).map(|s| s[0].as_str());
        let all = self
            .model
            .reads
            .values()
            .flatten()
            .map(String::as_str)
            .chain(acts)
            .chain(WRITABLE_SIGNALS.iter().map(|(k, _)| *k))
            .chain([SENTRY, VOICE_REC_STATE])
            .chain(POPUP_BOOL_SIGNALS.iter().copied())
            .chain(ALERT_BOOL_SIGNALS.iter().copied())
            .chain(ALERT_EXTRA_SIGNALS.iter().copied())
            .chain(CABIN_FAST_SIGNALS.iter().copied())
            .chain(CABIN_SLOW_SIGNALS.iter().copied());
        let mut left: BTreeSet<String> = all.filter(|n| !self.has.contains(*n)).map(str::to_owned).collect();
        let before = self.has.len();
        for i in 0..tries {
            if left.is_empty() {
                break;
            }
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let names: Vec<[&str; 1]> = left.iter().map(|n| [n.as_str()]).collect();
            let said = self.ask("get_data_value", &names.iter().map(|n| &n[..]).collect::<Vec<_>>()).await?;
            let there: BTreeSet<String> = left.iter().zip(said).filter(|(_, a)| a.yes && a.text != HIDDEN).map(|(n, _)| n.clone()).collect();
            left.retain(|n| !there.contains(n));
            self.has.extend(there);
        }
        Ok(self.has.len() > before)
    }

    /// What this one is called here.
    fn name(&self, what: &str) -> Option<&str> {
        self.model.reads.get(what)?.iter().find(|n| self.has.contains(*n)).map(String::as_str)
    }

    fn can(&self, a: &Act) -> bool {
        self.has.contains(&a.write[0]) && a.done.as_ref().is_none_or(|d| self.has.contains(&d[0]))
    }

    fn hello(&self) -> Value {
        let missing = READS.iter().copied().filter(|w| self.name(w).is_none());
        let settings = WRITABLE_SIGNALS.iter().map(|(k, _)| *k).filter(|k| self.read_only || !self.has.contains(*k));
        // The buttons on the steering wheel can only be heard inside the car's interface.
        let missing: Vec<&str> = missing.chain(["wheel"]).chain(settings).collect();
        let sentry = self.has.contains(SENTRY).then_some(["sentry_on", "sentry_off"]);
        let actions = self.model.acts.iter().filter(|(_, a)| self.can(a)).map(|(name, _)| name.as_str());
        let actions: Vec<&str> = actions.chain(sentry.into_iter().flatten()).filter(|_| !self.read_only).collect();
        let mut signals: Vec<&str> = VEHICLE_SIGNALS
            .iter()
            .filter(|spec| spec.read_key.is_some_and(|rk| self.name(rk).is_some()))
            .map(|spec| spec.id)
            .collect();
        if self.name("gear").is_some() && self.name("speed").is_some() {
            signals.push("parked");
        }
        if self.name("door_state").is_some() {
            signals.push("rear_trunk_open");
        }
        signals.sort_unstable();
        signals.dedup();
        json!({"type": "hello", "table": self.table, "source": "bus", "frame": self.model.frame, "missing": missing, "actions": actions, "signals": signals, "raw": true})
    }

    /// `None` for what the car does not know itself.
    async fn read(&mut self, names: &[&str]) -> Result<Vec<Option<String>>> {
        let each: Vec<[&str; 1]> = names.iter().map(|n| [*n]).collect();
        let said = self.ask("get_data_value", &each.iter().map(|n| &n[..]).collect::<Vec<_>>()).await?;
        Ok(said.into_iter().map(|a| Some(a.text).filter(|t| a.yes && !matches!(t.as_str(), "" | "<invalid>" | "@invalid" | HIDDEN))).collect())
    }

    async fn write(&mut self, name: &str, value: &str) -> Result<bool> {
        // It takes them the way they stand in web addresses. The last two would be conditions.
        let plain = |b: u8| b.is_ascii_alphanumeric() || b"_-.~".contains(&b);
        let value: String = value.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect();
        Ok(self.ask("set_data_value", &[&[name, &value, "", ""]]).await?.iter().all(|a| a.yes))
    }

    async fn look(&mut self, turn: u32, cabin_fast: bool) -> Result<Vec<Value>> {
        let mut tell = Vec::new();
        let resumed_primary = std::mem::replace(&mut self.was_supplement, false);
        if resumed_primary {
            // Discard stale pre-native cache so failover reads all fresh values immediately.
            self.said.clear();
        }
        if turn.is_multiple_of(MISSING) && self.find(1).await? {
            tell.push(self.hello());
        }
        let is_known = |what| self.said.get(what).is_some_and(Option::is_some);
        if !resumed_primary && turn > 1 && !is_known("gear") && !turn.is_multiple_of(ASLEEP) {
            return Ok(tell);
        }
        let all = resumed_primary || turn == 1 || turn.is_multiple_of(REST);
        let check_wake = self.dark_since.is_some();
        let mut wanted: Vec<(&'static str, String)> = READS
            .iter()
            .filter(|w| all || matches!(**w, "gear" | "speed") || (check_wake && **w == "display"))
            .filter_map(|w| Some((*w, self.name(w)?.to_owned())))
            .collect();
        if all && self.has.contains(SENTRY) {
            wanted.push(("sentry", SENTRY.into()));
        }
        for &sig in POPUP_BOOL_SIGNALS {
            if self.has.contains(sig) {
                wanted.push((sig, sig.into()));
            }
        }
        if self.has.contains(VOICE_REC_STATE) {
            wanted.push((VOICE_REC_STATE, VOICE_REC_STATE.into()));
        }
        for &sig in ALERT_BOOL_SIGNALS.iter().chain(ALERT_EXTRA_SIGNALS.iter()) {
            if self.has.contains(sig) {
                wanted.push((sig, sig.into()));
            }
        }
        if all || cabin_fast {
            for &sig in CABIN_FAST_SIGNALS {
                if self.has.contains(sig) && !wanted.iter().any(|(k, _)| *k == sig) {
                    wanted.push((sig, sig.into()));
                }
            }
        }
        if all {
            for &sig in CABIN_SLOW_SIGNALS {
                if self.has.contains(sig) && !wanted.iter().any(|(k, _)| *k == sig) {
                    wanted.push((sig, sig.into()));
                }
            }
            for spec in VEHICLE_SIGNALS {
                let Some(rk) = spec.read_key else { continue };
                if READS.contains(&rk) || wanted.iter().any(|(k, _)| *k == rk) {
                    continue;
                }
                if let Some(sig) = self.name(rk) {
                    wanted.push((rk, sig.to_owned()));
                }
            }
        }
        let now = self.read(&wanted.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>()).await?;
        self.said.extend(wanted.into_iter().map(|(what, _)| what).zip(now));

        let cabin = self.build_cabin_feed();
        let said = |what: &str| self.said.get(what).and_then(Option::as_deref);
        let raw_on = said("display").and_then(lit);
        // When the display already turned off (`dark_since.is_some()`) and the bus later falls asleep
        // (`CD_displayState` reports `<invalid>` -> `raw_on == None`), keep `display_on = Some(false)`
        // instead of reverting to `None` (which `power.rs` would misinterpret as waking up!).
        let on = match raw_on {
            Some(true) => {
                self.dark_since = None;
                Some(true)
            }
            Some(false) => {
                if self.dark_since.is_none() {
                    self.dark_since = Some(Instant::now());
                }
                Some(false)
            }
            None if self.dark_since.is_some() => Some(false),
            None => None,
        };
        let degrees = |what| (said(what).and_then(number).unwrap_or(0.0) * 1e6).round() as i64;
        let mut extended = serde_json::Map::new();
        for spec in VEHICLE_SIGNALS {
            if matches!(spec.id, "gear" | "speed" | "soc" | "day_mode" | "display_on" | "parked") {
                continue;
            }
            if let Some(rk) = spec.read_key
                && let Some(raw) = said(rk)
                && let Some(val) = parse_extended(spec, raw)
            {
                extended.insert(spec.id.to_owned(), val);
            }
        }
        if let Some(raw_doors) = said("door_state")
            && let Some(open) = says(raw_doors, "&32")
        {
            extended.insert("rear_trunk_open".to_owned(), json!(open));
        }
        let ui_popup = POPUP_BOOL_SIGNALS.iter().any(|sig| said(sig).and_then(yes) == Some(true))
            || said(VOICE_REC_STATE).is_some_and(|v| !matches!(v, "Inactive" | "0" | "None" | ""));
        let int_of = |sig: &str| said(sig).and_then(|v| v.trim().parse::<i32>().ok());
        let mut driver_alert_mask: u32 = 0;
        if said("GUI_parkAssistActive").and_then(yes) == Some(true)
            || said("PARK_AP_parkAssistActive").and_then(yes) == Some(true)
        {
            driver_alert_mask |= ALERT_PARK_ASSIST;
        }
        if said("GUI_showingAlertImageContextMessage").and_then(yes) == Some(true) {
            driver_alert_mask |= ALERT_IMAGE;
        }
        if said("GUI_autopilotNotificationTakeover").and_then(yes) == Some(true) {
            driver_alert_mask |= ALERT_TAKEOVER;
        }
        if said("GUI_centerDisplayTakeOverNow").and_then(yes) == Some(true) {
            driver_alert_mask |= ALERT_TAKEOVER_NOW;
        }
        if int_of("DAS_autopilotHandsOnState").is_some_and(|v| matches!(v, 3..=7 | 9..=10)) {
            driver_alert_mask |= ALERT_HANDS_ON;
        }
        if int_of("DAS_longCollisionWarning").is_some_and(|v| (1..=12).contains(&v)) {
            driver_alert_mask |= ALERT_FCW;
        }
        if int_of("APP_ADDWSystemStatus") == Some(2)
            && said("GUI_driverDistractionWarningEnabled").and_then(yes) != Some(false)
        {
            driver_alert_mask |= ALERT_DISTRACTION;
        }
        if int_of("APP_DDAWSystemStatus") == Some(1)
            && said("GUI_driverDrowsinessWarningEnabled").and_then(yes) != Some(false)
        {
            driver_alert_mask |= ALERT_DROWSINESS;
        }
        let driver_alert = driver_alert_mask != 0;
        tell.push(json!({
            "type": "telemetry",
            "gear": said("gear").map_or("unknown", gear),
            "speed_kph": said("speed").and_then(kph),
            "battery_soc_percent": said("soc").and_then(number).filter(|n| *n >= 0.0).map(|n| n.min(100.0).round() as u8),
            "day_mode": said("day_mode").and_then(yes),
            "display_on": on,
            "display_off_seconds": self.dark_since.map_or(0, |t| t.elapsed().as_secs()),
            "sentry": said("sentry").map(is_watching),
            "vin": self.vin,
            "lat_e6": degrees("latitude"),
            "lon_e6": degrees("longitude"),
            "ui_popup": ui_popup,
            "driver_alert": driver_alert,
            "driver_alert_mask": driver_alert_mask,
            "cabin": cabin,
            "extended": extended,
        }));
        Ok(tell)
    }

    /// Companion sampling while the native QtCar plugin owns 250 ms primary telemetry (`gear`/`speed`/`gps`):
    /// runs fast cabin camera / turn-signal checks at 250 ms ONLY when `service.cabin_fast()` is active,
    /// and slow extended signals every `REST` (2 s). Pauses completely while display is off.
    async fn look_supplement(&mut self, service: &VehicleService, turn: u32) -> Result<Vec<Value>> {
        self.was_supplement = true;
        let mut tell = Vec::new();
        let snap = service.snapshot();
        let fast = service.cabin_fast();
        let asleep = snap.display_on == Some(false) || (!fast && snap.display_on.is_none() && snap.gear.is_none());
        if asleep {
            return Ok(tell);
        }
        if turn.is_multiple_of(MISSING) && self.find(1).await? {
            tell.push(self.hello());
        }
        let all = turn == 1 || turn.is_multiple_of(REST);
        if !all && !fast {
            return Ok(tell);
        }
        let mut wanted: Vec<(&'static str, String)> = Vec::new();
        if fast || all {
            for &sig in CABIN_FAST_SIGNALS {
                if self.has.contains(sig) && !wanted.iter().any(|(k, _)| *k == sig) {
                    wanted.push((sig, sig.into()));
                }
            }
        }
        if all {
            if self.has.contains(SENTRY) {
                wanted.push(("sentry", SENTRY.into()));
            }
            for &sig in CABIN_SLOW_SIGNALS {
                if self.has.contains(sig) && !wanted.iter().any(|(k, _)| *k == sig) {
                    wanted.push((sig, sig.into()));
                }
            }
            for spec in VEHICLE_SIGNALS {
                if matches!(spec.id, "gear" | "speed" | "soc" | "day_mode" | "display_on" | "parked") {
                    continue;
                }
                let Some(rk) = spec.read_key else { continue };
                if wanted.iter().any(|(k, _)| *k == rk) {
                    continue;
                }
                if let Some(sig) = self.name(rk) {
                    wanted.push((rk, sig.to_owned()));
                }
            }
        }
        if wanted.is_empty() {
            return Ok(tell);
        }
        let now = self.read(&wanted.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>()).await?;
        self.said.extend(wanted.into_iter().map(|(what, _)| what).zip(now));
        let cabin = self.build_cabin_feed();
        let said = |what: &str| self.said.get(what).and_then(Option::as_deref);
        let mut extended = serde_json::Map::new();
        if all {
            for spec in VEHICLE_SIGNALS {
                if matches!(spec.id, "gear" | "speed" | "soc" | "day_mode" | "display_on" | "parked") {
                    continue;
                }
                if let Some(rk) = spec.read_key
                    && let Some(raw) = said(rk)
                    && let Some(val) = parse_extended(spec, raw)
                {
                    extended.insert(spec.id.to_owned(), val);
                }
            }
            if let Some(raw_doors) = said("door_state")
                && let Some(open) = says(raw_doors, "&32")
            {
                extended.insert("rear_trunk_open".to_owned(), json!(open));
            }
        }
        tell.push(json!({
            "type": "supplement",
            "sentry": all.then(|| said("sentry").map(is_watching)).flatten(),
            "cabin": cabin,
            "extended": extended,
        }));
        Ok(tell)
    }

    fn build_cabin_feed(&self) -> CabinFeed {
        let said = |what: &str| self.said.get(what).and_then(Option::as_deref);
        let f32_of = |what: &str| said(what).and_then(number).map(|n| n as f32);
        let bool_of = |what: &str| said(what).and_then(yes) == Some(true);

        let blind_spot = bool_of("GUI_blindspotCameraShowing")
            || self.name("blind_spot").and_then(said).and_then(yes) == Some(true);
        let blind_spot_left = said("GUI_blindSpotCamPositions").is_some_and(blind_spot_on_the_left);
        let backup = bool_of("GUI_backupCameraShowing");
        let front = bool_of("GUI_frontFasciaCameraShowing");

        let speed_unit_mph = said("GUI_distanceUnits").is_some_and(|u| {
            let t = u.trim();
            t.eq_ignore_ascii_case("Miles") || t.eq_ignore_ascii_case("MPH")
        });
        let right_hand_drive = bool_of("VAPI_rightHandDrive")
            || self.name("right_hand_drive").and_then(said).and_then(yes) == Some(true);
        let autopilot_mode = classify_autopilot_mode(
            said("DAS_autopilotState"),
            said("VAPI_autopilotState"),
            said("GUI_autopilotState"),
            bool_of("VAPI_fsdActive"),
        );
        let autopilot_active = autopilot_mode != "off";

        let cruise_set_kph = resolve_display_or_mph_kph(
            f32_of("GUI_cruiseSetSpeed"),
            f32_of("VAPI_cruiseSetSpeed"),
            speed_unit_mph,
            1.0,
            260.0,
        );
        let speed_limit_kph = resolve_display_or_mph_kph(
            f32_of("GUI_speedLimit"),
            f32_of("DAS_speedLimit"),
            speed_unit_mph,
            5.0,
            250.0,
        );

        let rated_range_km = f32_of("VAPI_ratedRange")
            .or_else(|| self.name("rated_range_km").and_then(f32_of))
            .filter(|&m| m >= 0.0)
            .map(|m| m * 1.609_344);
        let (energy_wh, capacity_wh) = match (f32_of("VAPI_fullPackEnergykWh"), f32_of("VAPI_energyBufferkWh")) {
            (Some(full), Some(buf)) if buf >= 0.0 && buf < full && full <= 300.0 => {
                let cap = Some((full - buf) * 1000.0);
                let cur = f32_of("VAPI_currentEnergykWh")
                    .filter(|&c| c >= 0.0 && c <= full)
                    .map(|c| (c - buf).max(0.0) * 1000.0);
                (cur, cap)
            }
            _ => (None, None),
        };
        let charging = said("VAPI_isCharging").and_then(yes);
        let outside_c = f32_of("HVAC_outsideTemp").or_else(|| self.name("outside_temp_c").and_then(f32_of));
        let inside_c = if said("HVAC_insideTempValid").and_then(yes) == Some(true) {
            f32_of("HVAC_insideTemp")
        } else {
            self.name("inside_temp_c").and_then(f32_of)
        };
        let power_kw = f32_of("VAPI_hvBatteryPower")
            .or_else(|| f32_of("VAPI_power"))
            .or_else(|| self.name("drive_power_kw").and_then(f32_of))
            .filter(|&v| (-200.0..=600.0).contains(&v))
            .map(|v| v.round() as i16);

        let bt_a2dp_state = match said("BLUETOOTH_A2DPState").map(|s| s.strip_prefix("BT").unwrap_or(s)) {
            Some("Disconnected") => "off",
            Some("AttemptingConnect") => "connecting",
            Some("Connected") => "on",
            _ => "unknown",
        }
        .to_owned();
        let bt_a2dp_name = if bt_a2dp_state == "on" {
            said("BLUETOOTH_A2DPSourceName").unwrap_or_default().to_owned()
        } else {
            String::new()
        };
        let media_source = parse_cabin_media_source(said("GUI_mediaNowPlayingSource").unwrap_or_default()).to_owned();
        let phone_plays = said("PARROT_playerState").is_some_and(|p| p == "Play" || p == "2");
        let native_media_playing = said("MEDIA_playbackState").is_some_and(is_native_playing);

        CabinFeed {
            drive_rail_on: said("VAPI_driveRailOn").and_then(yes),
            camera_showing: backup || front || (blind_spot && !blind_spot_left),
            camera_on_the_left: blind_spot && blind_spot_left,
            gear_strip: bool_of("GUI_gearStripShowingRequest"),
            left_turn_signal: bool_of("GUI_leftTurnSignal") || bool_of("VAPI_turnSignalLeft"),
            right_turn_signal: bool_of("GUI_rightTurnSignal") || bool_of("VAPI_turnSignalRight"),
            right_hand_drive,
            speed_unit_mph,
            autopilot_active,
            autopilot_mode: autopilot_mode.to_owned(),
            cruise_set_kph,
            speed_limit_kph,
            rated_range_km,
            energy_wh,
            capacity_wh,
            charging,
            outside_c,
            inside_c,
            power_kw,
            bt_a2dp_state,
            bt_a2dp_name,
            media_source,
            phone_plays,
            native_media_playing,
        }
    }

    async fn obey(&mut self, order: &Value) -> Result<Value> {
        let text = |k: &str| order[k].as_str().unwrap_or_default();
        if self.read_only && !matches!(text("cmd"), "raw_read" | "raw_index") {
            let kind = match text("cmd") {
                "body_action" => "body_ack",
                "raw_write" => "raw_write_ack",
                _ => "dv_ack",
            };
            return Ok(json!({"type": kind, "id": order["id"], "key": text("key"), "ok": false, "reason": "firmware_unsupported"}));
        }
        if order["cmd"] == "body_action" {
            let done = self.act(text("action")).await?;
            return Ok(json!({"type": "body_ack", "id": order["id"], "ok": done.is_ok(), "done": done == Ok(true), "reason": done.err().unwrap_or_default()}));
        }
        if order["cmd"] == "raw_index" {
            let entries = self.raw_index().await;
            return Ok(json!({"type": "raw_index", "id": order["id"], "entries": entries}));
        }
        if order["cmd"] == "raw_read" {
            let names: Vec<String> = order["names"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|n| is_valid_raw_signal_name(n))
                .take(200)
                .map(str::to_owned)
                .collect();
            let values = self.raw_read(&names).await?;
            return Ok(json!({"type": "raw_values", "id": order["id"], "values": values}));
        }
        if order["cmd"] == "raw_write" {
            let (key, value) = (text("key"), text("value"));
            let restore = order["restore"] == true;
            let bypass_park = order["bypass_park"] == true;
            if !is_valid_raw_signal_name(key) {
                return Ok(json!({"type": "raw_write_ack", "id": order["id"], "ok": false, "key": key, "reason": "invalid_signal"}));
            }
            if !restore && !bypass_park && !self.is_live_parked().await? {
                return Ok(json!({"type": "raw_write_ack", "id": order["id"], "ok": false, "key": key, "reason": "interlock_not_parked"}));
            }
            let before = self.read_raw_one(key).await?;
            let ok = self.write(key, value).await?;
            let now = self.read_raw_one(key).await?;
            return Ok(json!({
                "type": "raw_write_ack",
                "id": order["id"],
                "ok": ok,
                "key": key,
                "reason": if ok { "" } else { "refused" },
                "prev_known": before.is_some(),
                "prev": before.unwrap_or_default(),
                "now_known": now.is_some(),
                "now": now.unwrap_or_default(),
            }));
        }
        let (key, value) = (text("key"), text("value"));
        if !self.has.contains(key) {
            return Ok(json!({"type": "dv_ack", "ok": false, "key": key, "reason": "dv_not_found"}));
        }
        let before = self.read(&[key]).await?.pop().flatten();
        let ok = self.write(key, value).await?;
        let now = self.read(&[key]).await?.pop().flatten();
        Ok(json!({"type": "dv_ack", "ok": ok, "key": key, "reason": if ok { "" } else { "refused" }, "prev_known": before.is_some(), "prev": before.unwrap_or_default(),
            "now_known": now.is_some(), "now": now.unwrap_or_default()}))
    }

    async fn is_live_parked(&mut self) -> Result<bool> {
        let (Some(g_sig), Some(s_sig)) = (self.name("gear").map(str::to_owned), self.name("speed").map(str::to_owned)) else {
            return Ok(false);
        };
        let said = self.read(&[g_sig.as_str(), s_sig.as_str()]).await?;
        let g = said.first().and_then(Option::as_deref).map(gear);
        let s = said.get(1).and_then(Option::as_deref).and_then(kph);
        Ok(g == Some("park") && s == Some(0))
    }

    async fn read_raw_one(&mut self, name: &str) -> Result<Option<String>> {
        let said = self.ask("get_data_value", &[&[name]]).await?;
        Ok(said
            .into_iter()
            .next()
            .and_then(|a| a.yes.then_some(a.text))
            .filter(|t| !matches!(t.as_str(), "" | "<invalid>" | "@invalid" | HIDDEN)))
    }

    async fn raw_read(&mut self, names: &[String]) -> Result<Vec<RawReading>> {
        let mut out = Vec::with_capacity(names.len());
        for chunk in names.chunks(100) {
            let each: Vec<[&str; 1]> = chunk.iter().map(|n| [n.as_str()]).collect();
            let refs: Vec<&[&str]> = each.iter().map(|n| &n[..]).collect();
            let said = self.ask("get_data_value", &refs).await?;
            for (name, ans) in chunk.iter().zip(said) {
                let redacted = ans.yes && ans.text == HIDDEN;
                let invalid = ans.yes && matches!(ans.text.as_str(), "" | "<invalid>" | "@invalid");
                let value = (ans.yes && !redacted && !invalid).then_some(ans.text);
                out.push(RawReading { name: name.clone(), ok: ans.yes, value, redacted, invalid });
            }
        }
        Ok(out)
    }

    async fn raw_index(&self) -> Vec<RawCatalogEntry> {
        let root = self.root.clone();
        let fallback_names: BTreeSet<String> = self
            .has
            .iter()
            .cloned()
            .chain(self.model.reads.values().flatten().cloned())
            .collect();
        let mut by_name: BTreeMap<String, RawCatalogEntry> = tokio::task::spawn_blocking(move || enumerate_ldvs(&root))
            .await
            .unwrap_or_default();
        for name in fallback_names {
            if is_valid_raw_signal_name(&name) {
                by_name.entry(name.clone()).or_insert_with(|| RawCatalogEntry {
                    prefix: raw_signal_prefix(&name).to_owned(),
                    service: "VehicleService".into(),
                    value_type: "string".into(),
                    name,
                });
            }
        }
        by_name.into_values().collect()
    }

    /// Whether it was so already, or why not.
    async fn act(&mut self, action: &str) -> Result<std::result::Result<bool, &'static str>> {
        if matches!(action, "sentry_on" | "sentry_off") {
            return self.watch(action == "sentry_on").await;
        }
        let Some(Act { write: [signal, value], done }) = self.model.acts.get(action).filter(|a| self.can(a)).cloned() else {
            return Ok(Err("signal_unavailable"));
        };
        // All of it now: whatever was so when the owner said yes may have changed since.
        let ours = |what| self.name(what).map(str::to_owned);
        let wanted = [ours("gear"), ours("speed"), done.as_ref().map(|d| d[0].clone())];
        let mut said = self.read(&wanted.iter().flatten().map(String::as_str).collect::<Vec<_>>()).await?.into_iter();
        let [in_gear, speed, state] = wanted.map(|name| name.and_then(|_| said.next().flatten()));
        let is_parked = in_gear.as_deref().map(gear) == Some("park") && speed.as_deref().and_then(kph) == Some(0);
        if !is_parked && evuios_api::body_action(action).is_none_or(|a| a.cap.requires_park()) {
            return Ok(Err("interlock_not_parked"));
        }
        if let Some([_, want]) = &done {
            match state.and_then(|t| says(&t, want)) {
                Some(true) => return Ok(Ok(true)),
                Some(false) => {}
                // It could close what is open.
                None => return Ok(Err("state_unknown")),
            }
        }
        Ok(if self.write(&signal, &value).await? { Ok(false) } else { Err("refused") })
    }

    /// Not tried on a car yet (2026-12-27): the call and what it takes are read out of the car's own interface.
    async fn watch(&mut self, on: bool) -> Result<std::result::Result<bool, &'static str>> {
        let (Some(g), Some(s)) = (self.name("gear").map(str::to_owned), self.name("speed").map(str::to_owned)) else {
            return Ok(Err("interlock_not_parked"));
        };
        let now = self.read(&[&g, &s, SENTRY, "VAPI_driveRailOn"]).await?;
        let g_str = now[0].as_deref().map(gear);
        let speed_v = now[1].as_deref().and_then(number);
        let drive_rail_off = now[3].as_deref().and_then(yes) == Some(false);
        let parked = g_str == Some("park") && speed_v == Some(0.0);
        let standby_off = drive_rail_off
            && !matches!(g_str, Some("drive" | "reverse" | "neutral"))
            && speed_v.is_none_or(|v| v == 0.0);
        if !parked && !standby_off {
            return Ok(Err("interlock_not_parked"));
        }
        let Some(current) = now[2].as_deref() else { return Ok(Err("state_unknown")) };
        if is_watching(current) == on {
            return Ok(Ok(true));
        }
        let done = in_time(self.bus.request(&ASSISTANT, "uiSentryModeSetting", &[("setting", if on { "enable" } else { "disable" })])).await?;
        // The assistant would say it aloud, so ask what was in the way.
        let refused = if on { self.read(&[SENTRY_REFUSED]).await?.pop().flatten() } else { None };
        Ok(match REASONS.iter().find(|r| refused.as_deref() == Some(**r)) {
            Some(&"not_parked") => Err("interlock_not_parked"),
            Some(r) => Err(r),
            None if done => Ok(false),
            None => Err("refused"),
        })
    }
}

/// `Off`, or one of several ways to keep watch.
fn is_watching(t: &str) -> bool {
    t != "Off"
}

fn blind_spot_on_the_left(positions: &str) -> bool {
    if positions.contains(|c: char| !c.is_ascii_digit() && !matches!(c, ',' | ';' | ' ' | '[' | ']' | '(' | ')' | '"')) {
        return false;
    }
    let mut numbers = positions.split(|c: char| !c.is_ascii_digit()).filter(|n| !n.is_empty()).peekable();
    numbers.peek().is_some() && numbers.all(|n| n == "0" || n == "1")
}

fn classify_autopilot_single(raw: &str) -> &'static str {
    let t = raw.trim();
    if let Ok(code) = t.parse::<i32>() {
        return match code {
            5 | 6 => "fsd",
            3 | 4 => "autosteer",
            2 => "tacc",
            _ => "off",
        };
    }
    let lower = t.to_ascii_lowercase();
    if lower.contains("fsd") || lower.contains("navigate") || lower.contains("noa") || lower.contains("city") {
        "fsd"
    } else if lower.contains("steer") || lower.contains("active") || lower.contains("engaged") {
        "autosteer"
    } else if lower.contains("tacc") || lower.contains("cruise") {
        "tacc"
    } else {
        "off"
    }
}

fn classify_autopilot_mode(
    das: Option<&str>,
    vapi: Option<&str>,
    gui: Option<&str>,
    fsd_flag: bool,
) -> &'static str {
    let rank = |m: &str| match m {
        "fsd" => 3,
        "autosteer" => 2,
        "tacc" => 1,
        _ => 0,
    };
    let mut best = if fsd_flag { "fsd" } else { "off" };
    for cand in [das, vapi, gui].into_iter().flatten() {
        let mode = classify_autopilot_single(cand);
        if rank(mode) > rank(best) {
            best = mode;
        }
    }
    best
}

fn resolve_display_or_mph_kph(gui: Option<f32>, vapi_mph: Option<f32>, speed_unit_mph: bool, min_val: f32, max_kph: f32) -> Option<u16> {
    if let Some(v) = gui.filter(|&v| v.is_finite() && v >= min_val && v <= max_kph) {
        let kph = if speed_unit_mph { v * 1.609_344 } else { v };
        if kph <= max_kph {
            return Some(kph.round() as u16);
        }
    }
    vapi_mph
        .filter(|&v| v.is_finite() && v >= min_val && v * 1.609_344 <= max_kph)
        .map(|v| (v * 1.609_344).round() as u16)
}

fn parse_cabin_media_source(source: &str) -> &'static str {
    let s = source.trim();
    if s == PHONE_MEDIA_SOURCE {
        "phone"
    } else if (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit())) || NAMED_MEDIA_SOURCES.contains(&s) {
        "other"
    } else {
        "unknown"
    }
}

fn is_native_playing(raw: &str) -> bool {
    let t = raw.trim();
    t.eq_ignore_ascii_case("Playing") || t.eq_ignore_ascii_case("Play") || t == "2"
}

/// Switches Tesla's media player input to phone Bluetooth (`"8"`) via `com.tesla.CenterDisplayDbus`.
pub async fn switch_bluetooth_audio(root: &Path) -> bool {
    let Ok(mut bus) = in_time(Bus::connect(&root.join(SOCKET))).await else {
        return false;
    };
    in_time(bus.ask(&SCREEN_DBUS, "handleBrowseMediaSourceChanged", &[&[PHONE_MEDIA_SOURCE]]))
        .await
        .ok()
        .and_then(|mut v| v.pop())
        .flatten()
        .is_some()
}

/// Cached argument arity for `com.tesla.CenterDisplayDbus.displayMessage` (`0` = probe, `2` = `(msg, color)`, `3` = `(msg, color, "popup")`).
static POPUP_ARITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

enum DisplaySend {
    Ok,
    /// Explicit D-Bus ERROR reply (e.g. wrong argument count on older firmware); connection stays healthy.
    Rejected,
    /// Timeout or transport/protocol error; connection is poisoned and must not be reused.
    TransportErr,
}

async fn send_display_message(bus: &mut Bus, msg: &str, col: &str, three: bool) -> DisplaySend {
    let res = if three {
        in_time(bus.ask(&SCREEN_DBUS, "displayMessage", &[&[msg, col, "popup"]])).await
    } else {
        in_time(bus.ask(&SCREEN_DBUS, "displayMessage", &[&[msg, col]])).await
    };
    match res {
        Ok(mut v) => {
            if v.pop().flatten().is_some() {
                DisplaySend::Ok
            } else {
                DisplaySend::Rejected
            }
        }
        Err(_) => DisplaySend::TransportErr,
    }
}

/// Displays a native Tesla `QtCar` modal popup line via `com.tesla.CenterDisplayDbus.displayMessage`.
/// Repeated calls while the popup is open append new lines in place, matching Tesla's native installer/diagnostic modal.
/// Automatically probes 3-arg `(message, color, "popup")` and falls back to 2-arg `(message, color)` ONLY on an
/// explicit D-Bus method rejection (never reusing a timed-out/poisoned connection or corrupting the arity cache).
pub async fn display_message(root: &Path, message: &str, color: &str, popup: bool) -> bool {
    use std::sync::atomic::Ordering;

    let clean: String = message
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .map(|c| match c {
            '<' => '‹',
            '>' => '›',
            other => other,
        })
        .take(600)
        .collect();
    let msg = clean.trim();
    if msg.is_empty() {
        return false;
    }
    let raw_col = color.trim();
    let col = if raw_col.len() == 7 && raw_col.starts_with('#') && raw_col.bytes().skip(1).all(|b| b.is_ascii_hexdigit()) {
        raw_col
    } else {
        "#e2e8f0"
    };
    let Ok(mut bus) = in_time(Bus::connect(&root.join(SOCKET))).await else {
        return false;
    };
    if !popup {
        return matches!(send_display_message(&mut bus, msg, col, false).await, DisplaySend::Ok);
    }
    let cached = POPUP_ARITY.load(Ordering::Relaxed);
    let first_three = cached != 2;
    match send_display_message(&mut bus, msg, col, first_three).await {
        DisplaySend::Ok => {
            POPUP_ARITY.store(if first_three { 3 } else { 2 }, Ordering::Relaxed);
            true
        }
        DisplaySend::Rejected => match send_display_message(&mut bus, msg, col, !first_three).await {
            DisplaySend::Ok => {
                POPUP_ARITY.store(if !first_three { 3 } else { 2 }, Ordering::Relaxed);
                true
            }
            DisplaySend::Rejected | DisplaySend::TransportErr => false,
        },
        DisplaySend::TransportErr => false,
    }
}

/// Safely pauses Tesla's native media player ONLY when positively playing on a non-Bluetooth source (`"other"`).
/// Never calls a toggle method that could accidentally resume paused audio.
pub async fn pause_native_media(root: &Path) -> bool {
    let Ok(mut bus) = in_time(Bus::connect(&root.join(SOCKET))).await else {
        return false;
    };
    let Ok(vals) = in_time(bus.ask(&CAR, "get_data_value", &[&["GUI_mediaNowPlayingSource"], &["MEDIA_playbackState"]])).await else {
        return false;
    };
    let src = vals.first().and_then(Option::as_ref).filter(|a| a.yes).map(|a| a.text.as_str()).unwrap_or_default();
    let state = vals.get(1).and_then(Option::as_ref).filter(|a| a.yes).map(|a| a.text.as_str()).unwrap_or_default();
    if parse_cabin_media_source(src) != "other" || !is_native_playing(state) {
        return false;
    }
    for endpoint in [&MEDIA_DBUS, &MPRIS_DBUS] {
        if in_time(bus.ask(endpoint, "Pause", &[&[]]))
            .await
            .ok()
            .and_then(|mut v| v.pop())
            .flatten()
            .is_some()
        {
            tracing::info!(service = endpoint.service, "paused Tesla native media for cabin audio focus");
            return true;
        }
    }
    false
}

// The same as in `qtcar-bridge/evuios_hub_view.cpp`. What nobody can make sense of is not known.

fn gear(t: &str) -> &'static str {
    match t {
        "P" => "park",
        "R" => "reverse",
        "N" => "neutral",
        "D" => "drive",
        _ => [("Park", "park"), ("Reverse", "reverse"), ("Neutral", "neutral"), ("Drive", "drive")].iter().find(|(w, _)| t.contains(w)).map_or("unknown", |(_, g)| g),
    }
}

fn number(t: &str) -> Option<f64> {
    t.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// From miles per hour.
fn kph(t: &str) -> Option<u16> {
    number(t).filter(|n| *n >= 0.0).map(|n| (n * 1.609_344).round() as u16)
}

fn yes(t: &str) -> Option<bool> {
    match t {
        "true" | "True" | "1" | "On" | "Active" => Some(true),
        "false" | "False" | "0" | "Off" | "Inactive" => Some(false),
        _ => None,
    }
}

fn lit(t: &str) -> Option<bool> {
    number(t).map(|n| n != 0.0).or_else(|| yes(t))
}

fn parse_extended(spec: &VehicleSignalSpec, raw: &str) -> Option<Value> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    match spec.value_type {
        SignalValueType::Bool => yes(t).or_else(|| lit(t)).map(Value::Bool),
        SignalValueType::Number => {
            let n = number(t)?;
            let scaled = match spec.scale {
                SignalUnitScale::Identity => (n * 100.0).round() / 100.0,
                SignalUnitScale::MilesToKm => (n * 1.609_344 * 10.0).round() / 10.0,
                SignalUnitScale::PsiToBar => (n * 0.068_947_6 * 100.0).round() / 100.0,
                SignalUnitScale::PercentClamp => n.clamp(0.0, 100.0).round(),
            };
            Some(json!(scaled))
        }
        SignalValueType::String => Some(Value::String(t.to_owned())),
        SignalValueType::Enum(choices) => {
            let lower = t.to_ascii_lowercase();
            let mapped = match spec.id {
                "charging_state" => match lower.as_str() {
                    s if s.contains("disconnect") || s == "unplugged" => "disconnected",
                    s if s.contains("complete") || s.contains("done") => "complete",
                    s if s.contains("start") => "starting",
                    s if s.contains("charg") => "charging",
                    s if s.contains("stop") || s.contains("paused") => "stopped",
                    s if s.contains("fault") || s.contains("error") => "fault",
                    s if s.contains("connect") => "connected",
                    _ => return None,
                },
                "charge_port_type" => match lower.as_str() {
                    s if s.contains("gb_dc") || s.contains("gbdc") || s.contains("gb-dc") => "gb_dc",
                    s if s.contains("gb_ac") || s.contains("gbac") || s.contains("gb-ac") || s == "gb" => "gb_ac",
                    s if s.contains("nacs") || s.contains("tesla") => "nacs",
                    s if s.contains("ccs") => "ccs2",
                    s if s.contains("type2") || s.contains("iec") => "type2",
                    s if s.contains("chademo") => "chademo",
                    _ => "unknown",
                },
                "autopilot_state" => match lower.as_str() {
                    s if s.contains("fsd") => "fsd",
                    s if s.contains("steer") || s.contains("active") => "autosteer",
                    s if s.contains("tacc") || s.contains("cruise") => "tacc",
                    s if s.contains("off") || s.contains("disabled") || s.contains("unavailable") || s == "0" => "off",
                    _ => return None,
                },
                _ => {
                    if let Some(&exact) = choices.iter().find(|&&c| c == lower) {
                        exact
                    } else {
                        return None;
                    }
                }
            };
            Some(Value::String(mapped.to_owned()))
        }
    }
}

/// Whether it is what `done` in the car table asks for.
fn says(t: &str, want: &str) -> Option<bool> {
    match (bit(want), yes(want)) {
        (Some(b), _) => t.parse::<u32>().ok().map(|n| n & b != 0),
        (None, Some(w)) => yes(t).map(|t| t == w),
        (None, None) => Some(t == want),
    }
}

/// What the car has written down about itself.
fn vin(file: &Path) -> String {
    let mut text = Vec::new();
    let _ = std::fs::File::open(file).and_then(|f| f.take(31).read_to_end(&mut text));
    if text.len() < 11 { String::new() } else { text.into_iter().filter(u8::is_ascii_graphic).map(char::from).collect() }
}

const LDVS_SERVICES: &[&str] = &["VehicleService", "CenterDisplay", "CarServer", "Media", "Navigation", "Connectivity"];

/// Enumerate all raw DataValues exposed by the car's `ldvs` tool across services (names and inferred types only).
fn enumerate_ldvs(root: &Path) -> BTreeMap<String, RawCatalogEntry> {
    let ldvs = root.join("usr/local/bin/ldvs");
    if !ldvs.is_file() {
        return BTreeMap::new();
    }
    let mut out = BTreeMap::new();
    for &service in LDVS_SERVICES {
        let Ok(res) = std::process::Command::new(&ldvs).arg(service).output() else {
            continue;
        };
        if !res.status.success() {
            continue;
        }
        let txt = String::from_utf8_lossy(&res.stdout);
        for line in txt.lines() {
            let trimmed = line.trim().trim_start_matches("true").trim();
            if trimmed.is_empty() {
                continue;
            }
            // Typical `ldvs` formats: `NAME,TYPE,VALUE` or `NAME = VALUE` or bare `NAME`.
            let name = trimmed.split([',', '=', ' ', '\t', ':']).next().unwrap_or_default().trim();
            if !is_valid_raw_signal_name(name) {
                continue;
            }
            let value_type = trimmed
                .split(',')
                .nth(1)
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty() && t.len() <= 24)
                .unwrap_or_else(|| "string".into());
            out.entry(name.to_owned()).or_insert_with(|| RawCatalogEntry {
                prefix: raw_signal_prefix(name).to_owned(),
                service: service.to_owned(),
                value_type,
                name: name.to_owned(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use evuios_api::FeatureReason::SignalMissing;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::dbus::fake::{self, Signals};
    use crate::{Gear, Outcome};

    struct Bench {
        service: Arc<VehicleService>,
        signals: Arc<Mutex<Signals>>,
        bus: JoinHandle<()>,
        dir: PathBuf,
    }

    impl Bench {
        fn new(now: &[(&str, &str)]) -> Self {
            Self::with_mode(now, false)
        }

        fn with_mode(now: &[(&str, &str)], read_only: bool) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = PathBuf::from(format!("/tmp/evb-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("var/etc")).unwrap();
            std::fs::write(dir.join("var/etc/vin"), "LRW00000000000001\n").unwrap();
            let service = VehicleService::new(dir.join("ledger.json"));
            service.listen(&dir.join("v.sock")).unwrap();
            let signals = Arc::new(Mutex::new(Signals::default()));
            let b = Self { bus: fake::start(&dir.join(SOCKET), signals.clone()), service, signals, dir };
            b.car(&[("VAPI_shiftState", "P"), ("VAPI_vehicleSpeed", "0")]);
            b.car(now);
            let model = crate::table::builtin().cars[0].clone();
            tokio::spawn(run(b.service.clone(), b.dir.clone(), read_only, move || (3, model.clone())));
            b
        }

        fn car(&self, now: &[(&str, &str)]) {
            self.signals.lock().unwrap().now.extend(now.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        }

        async fn until(&self, what: &str, f: impl Fn(&VehicleService) -> bool) {
            let t = Instant::now();
            while !f(&self.service) {
                assert!(t.elapsed() < Duration::from_secs(6), "timed out: {what}");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }

        fn written(&self) -> Vec<(String, String)> {
            std::mem::take(&mut self.signals.lock().unwrap().written)
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn basic_mode_keeps_reads_and_refuses_all_vehicle_writes() {
        let b = Bench::with_mode(&[(SENTRY, "Off"), ("GUI_otaBlocked", "false"), ("HVAC_fanSpeed", "3")], true);
        b.until("parked", |v| v.is_parked() && v.snapshot().sentry == Some(false)).await;
        let v = &b.service;
        assert_eq!(v.unavailable("vehicle.body.sentry_on"), Some(SignalMissing));
        assert_eq!(v.unavailable("system.ota_block"), Some(SignalMissing));
        let values = v.raw_read(&["HVAC_fanSpeed".into()]).await.unwrap();
        assert_eq!(values[0].value.as_deref(), Some("3"));
        let denied = Outcome::Rejected { reason: "firmware_unsupported".into() };
        assert_eq!(v.body("sentry_on").await, denied);
        assert_eq!(v.set("a.x", "GUI_otaBlocked", "true").await, denied);
        assert_eq!(v.raw_write("a.x", "HVAC_fanSpeed", "7").await.outcome, denied);
        assert_eq!(b.written(), []);
    }

    #[tokio::test]
    async fn the_car_is_known_from_its_own_system() {
        let b = Bench::new(&[("VAPI_usableBatteryLevel", "69.1"), ("GUI_dayMode", "false"), ("CD_displayState", "3"), ("LOC_estimatedLat", "31.230416"), ("LOC_estimatedLon", "121.473701")]);
        b.until("parked", |v| v.is_parked()).await;
        let s = b.service.snapshot();
        assert_eq!((s.soc_percent, s.day_mode, s.display_on, s.vin.as_deref()), (Some(69), Some(false), Some(true), Some("LRW00000000000001")));
        assert_eq!(s.location, Some((31.230416, 121.473701)));
        assert_eq!(b.service.hello().map(|h| (h.table, h.source)), Some((3, "bus".into())));

        b.car(&[("VAPI_shiftState", "D"), ("VAPI_vehicleSpeed", "62.1"), ("CD_displayState", "0")]);
        b.until("speed", |v| v.snapshot().speed_kph == Some(100)).await;
        assert_eq!(b.service.snapshot().gear, Some(Gear::Drive), "both are of the same moment");
        b.until("dark", |v| v.snapshot().display_on == Some(false) && v.snapshot().display_off_s > 0).await;

        // A car that sleeps has the signals and no value for them.
        b.car(&[("VAPI_shiftState", "<invalid>"), ("VAPI_vehicleSpeed", "<invalid>")]);
        b.until("asleep", |v| v.snapshot().gear.is_none() && v.snapshot().speed_kph.is_none()).await;
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(2600) {
            assert!(b.service.snapshot().is_fresh(Instant::now()) && !b.service.is_parked());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(b.service.unavailable("vehicle.state"), None);
        b.car(&[("VAPI_shiftState", "P"), ("VAPI_vehicleSpeed", "0.2")]);
        b.until("awake", |v| v.is_parked()).await;
    }

    #[tokio::test]
    async fn whatever_breaks_it_comes_back() {
        let b = Bench::new(&[]);
        b.until("parked", |v| v.is_parked()).await;
        let mut b = b;
        b.bus.abort();
        b.until("nothing to ask", |v| !v.is_connected() && !v.is_parked()).await;
        b.bus = fake::start(&b.dir.join(SOCKET), b.signals.clone());
        b.until("the bus to be back", |v| v.is_parked()).await;
        b.signals.lock().unwrap().is_away = true;
        b.until("the service to be gone", |v| !v.is_connected()).await;
        b.signals.lock().unwrap().is_away = false;
        b.until("the service to be back", |v| v.is_parked()).await;
        b.signals.lock().unwrap().hangs = true;
        b.until("silence", |v| !v.is_connected() && !v.is_parked()).await;
        b.signals.lock().unwrap().hangs = false;
        b.until("an answer again", |v| v.is_parked()).await;
    }

    #[tokio::test]
    async fn what_is_open_is_not_pressed_again() {
        let b = Bench::new(&[("GUI_rearTrunkRequest", "None"), ("VAPI_doorState", "3"), ("GUI_lockRequest", "None"), ("GUI_windowRequest", "0")]);
        b.until("parked", |v| v.is_parked()).await;
        let refused = |why: &str| Outcome::Rejected { reason: why.into() };
        assert_eq!(b.service.body("open_rear_trunk").await, Outcome::Written);
        assert_eq!(b.written(), [("GUI_rearTrunkRequest".to_owned(), "Pressed".to_owned())]);
        b.car(&[("VAPI_doorState", "35")]);
        assert_eq!(b.service.body("open_rear_trunk").await, Outcome::Confirmed);
        b.car(&[("VAPI_doorState", "<invalid>")]);
        assert_eq!(b.service.body("open_rear_trunk").await, refused("state_unknown"));
        assert_eq!(b.written(), []);
        assert_eq!(b.service.body("unlock_doors").await, Outcome::Written);
        assert_eq!(b.written(), [("GUI_lockRequest".to_owned(), "Unlock".to_owned())]);

        // The one that writes looks for itself: what the rest was told is up to a quarter of a second old.
        b.car(&[("VAPI_doorState", "0"), ("VAPI_vehicleSpeed", "4")]);
        assert_eq!(b.service.body("open_rear_trunk").await, refused("interlock_not_parked"));
        b.car(&[("VAPI_shiftState", "<invalid>"), ("VAPI_vehicleSpeed", "0")]);
        assert_eq!(b.service.body("unlock_doors").await, refused("interlock_not_parked"));
        assert_eq!(b.written(), []);
        assert_eq!(b.service.body("close_windows").await, Outcome::Written, "windows may move at any time");
        assert_eq!(b.written(), [("GUI_windowRequest".to_owned(), "12032".to_owned())]);
    }

    #[tokio::test]
    async fn sentry_waits_for_a_confirmed_stop_and_reports_the_result() {
        let b = Bench::new(&[
            ("VAPI_shiftState", "<invalid>"),
            ("VAPI_vehicleSpeed", "<invalid>"),
            ("VAPI_driveRailOn", "<invalid>"),
            (SENTRY, "Off"),
            (SENTRY_REFUSED, ""),
        ]);
        b.until("the state", |v| v.snapshot().sentry == Some(false)).await;
        assert_eq!((b.service.is_parked(), b.service.unavailable("vehicle.body.sentry_on")), (false, None));
        let blocked = Outcome::Rejected { reason: "interlock_not_parked".into() };
        assert_eq!(b.service.body("sentry_on").await, blocked);
        // Sitting in a parked Tesla without stepping on the brake (`VAPI_driveRailOn = false`) permits Sentry.
        b.car(&[("VAPI_driveRailOn", "false")]);
        b.until("standby stationary", |v| v.is_stationary_safe()).await;
        assert_eq!(b.service.body("sentry_on").await, Outcome::Written);
        assert_eq!(b.written(), [("sentry".to_owned(), "Armed".to_owned())]);
        b.car(&[("VAPI_driveRailOn", "true"), (SENTRY, "Off")]);
        b.until("off again", |v| !v.is_stationary_safe() && v.snapshot().sentry == Some(false)).await;
        b.car(&[("VAPI_shiftState", "P"), ("VAPI_vehicleSpeed", "0.2")]);
        b.until("P", |v| v.is_parked()).await;
        assert_eq!(b.service.body("sentry_on").await, blocked);
        assert_eq!(b.written(), []);
        b.car(&[("VAPI_vehicleSpeed", "0")]);
        assert_eq!(b.service.body("sentry_on").await, Outcome::Written);
        assert_eq!(b.written(), [("sentry".to_owned(), "Armed".to_owned())]);
        b.until("the watch", |v| v.snapshot().sentry == Some(true)).await;
        assert_eq!((b.service.body("sentry_on").await, b.written()), (Outcome::Confirmed, vec![]));
        assert_eq!((b.service.body("sentry_off").await, b.written()), (Outcome::Written, vec![("sentry".to_owned(), "Off".to_owned())]));
        for (says, reason) in [("low_soc", "low_soc"), ("theater_mode", "refused")] {
            b.car(&[(SENTRY_REFUSED, says)]);
            assert_eq!(b.service.body("sentry_on").await, Outcome::Rejected { reason: reason.into() });
        }
        assert_eq!(b.written(), []);
    }

    #[tokio::test]
    async fn what_this_car_does_not_have_is_said_and_looked_for_again() {
        let b = Bench::new(&[("GUI_frontTrunkRequest", "None"), ("LOC_estimatedLat", HIDDEN), ("LOC_estimatedLon", HIDDEN)]);
        b.until("hello", |v| v.is_parked() && v.hello().is_some()).await;
        let v = &b.service;
        for f in ["media.keys", "vehicle.location", "system.ota_block", "vehicle.body", "vehicle.body.sentry_on", "vehicle.body.open_frunk", "vehicle.body.close_windows"] {
            assert_eq!(v.unavailable(f), Some(SignalMissing), "{f}");
        }
        assert_eq!(v.set("a.x", "GUI_otaBlocked", "true").await, Outcome::Rejected { reason: "dv_not_found".into() });
        assert_eq!((v.changed_by("GUI_otaBlocked"), b.written()), (None, vec![]));
        assert_eq!(v.body("open_frunk").await, Outcome::Rejected { reason: "signal_unavailable".into() }, "nobody could say whether it is open");

        b.car(&[("VAPI_frontTrunkLatch", "false"), ("GUI_otaBlocked", "false")]);
        v.table_changed();
        b.until("the frunk", |v| v.unavailable("vehicle.body.open_frunk").is_none()).await;
        assert_eq!((v.unavailable("vehicle.body"), v.unavailable("system.ota_block")), (None, None));
        assert_eq!(v.set("a.x", "GUI_otaBlocked", "true").await, Outcome::Confirmed);
        v.release("a.x");
        b.until("undone", |_| b.signals.lock().unwrap().now["GUI_otaBlocked"] == "false").await;
    }

    #[tokio::test]
    async fn it_steps_back_for_the_plugin() {
        let b = Bench::new(&[]);
        b.until("parked", |v| v.is_parked()).await;
        let mut plugin = UnixStream::connect(b.dir.join("v.sock")).await.unwrap();
        let line = json!({"type": "telemetry", "gear": "drive", "speed_kph": 30, "battery_soc_percent": 50, "day_mode": true, "display_on": true});
        for _ in 0..12 {
            plugin.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(b.service.snapshot().speed_kph, Some(30));
        let calls = b.signals.lock().unwrap().calls;
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(b.signals.lock().unwrap().calls, calls, "nobody asks twice");
        drop(plugin);
        b.until("parked again", |v| v.is_parked()).await;
    }

    #[tokio::test]
    async fn native_plugin_and_system_bus_cooperate_for_raw_signals_and_sentry() {
        let b = Bench::new(&[(SENTRY, "Off"), (SENTRY_REFUSED, ""), ("HVAC_fanSpeed", "3"), ("VAPI_lowVoltageBatteryVoltage", "15.5")]);
        b.until("parked", |v| v.is_parked()).await;
        let mut plugin = UnixStream::connect(b.dir.join("v.sock")).await.unwrap();
        let hello = json!({"type": "hello", "table": 3, "source": "builtin", "frame": [0, 0, 1200, 800], "missing": [], "actions": ["open_rear_trunk"]});
        let telem = json!({"type": "telemetry", "gear": "park", "speed_kph": 0, "battery_soc_percent": 80, "day_mode": true, "display_on": true});
        plugin.write_all(format!("{hello}\n{telem}\n").as_bytes()).await.unwrap();
        b.until("native hello", |v| v.hello().is_some_and(|h| h.source == "builtin")).await;

        // Steering wheel comes from native, while sentry + raw read/write + 12-category extended signals still work via bus!
        assert_eq!(b.service.unavailable("media.keys"), None);
        assert_eq!(b.service.unavailable("vehicle.body.sentry_on"), None);
        let vals = b.service.raw_read(&["HVAC_fanSpeed".into()]).await.unwrap();
        assert_eq!(vals[0].value.as_deref(), Some("3"));
        let w = b.service.raw_write("evuios:mode", "HVAC_fanSpeed", "6").await;
        assert_eq!(w.outcome, Outcome::Confirmed);
        assert_eq!(b.service.body("sentry_on").await, Outcome::Written);
    }

    #[tokio::test]
    async fn extended_registry_signals_flow_from_bus_with_units_and_freshness() {
        let b = Bench::new(&[
            ("VAPI_chargingState", "Charging"),
            ("VAPI_chargerPower", "11.2"),
            ("VAPI_chargePortType", "GB_DC"),
            ("GUI_isRightHandDrive", "false"),
            ("VAPI_insideTemp", "23.5"),
            ("VAPI_outsideTemp", "12.0"),
            ("VAPI_estBatteryRange", "200.0"),
            ("VAPI_lowVoltageBatteryVoltage", "15.4"),
            ("VAPI_doorState", "32"),
        ]);
        b.until("extended signals", |v| v.snapshot().extended.contains_key("charging_state")).await;
        let now = Instant::now();
        let snap = b.service.snapshot();
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("charging_state").unwrap(), now)["value"], "charging");
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("charge_power_kw").unwrap(), now)["value"], 11.2);
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("charge_port_type").unwrap(), now)["value"], "gb_dc");
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("right_hand_drive").unwrap(), now)["value"], false);
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("inside_temp_c").unwrap(), now)["value"], 23.5);
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("outside_temp_c").unwrap(), now)["value"], 12.0);
        // 200 miles -> 321.9 km
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("est_range_km").unwrap(), now)["value"], 321.9);
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("lv_battery_v").unwrap(), now)["value"], 15.4);
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("rear_trunk_open").unwrap(), now)["value"], true);
        assert!(b.service.signal_available(evpkg_spec::signal_spec("lv_battery_v").unwrap()));
        assert!(!b.service.signal_available(evpkg_spec::signal_spec("tire_fl_bar").unwrap()));
        // Per-signal TTL: after 20s, 15s TTL inside_temp_c becomes stale while 60s TTL right_hand_drive stays fresh.
        let later = now + Duration::from_secs(20);
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("inside_temp_c").unwrap(), later)["reason"], "stale");
        assert_eq!(snap.extended_reading(evpkg_spec::signal_spec("right_hand_drive").unwrap(), later)["value"], false);
    }

    #[tokio::test]
    async fn full_raw_index_batch_read_and_ledger_restored_write_work_for_any_prefix() {
        use std::os::unix::fs::PermissionsExt;
        let b = Bench::new(&[
            ("BMS_packVoltage", "398.4"),
            ("HVAC_fanSpeed", "3"),
            ("LOC_homeAddress", "<redacted>"),
            ("BMS_cellTempMax", "<invalid>"),
        ]);
        // Install a fake `ldvs` enumerating arbitrary prefixes across multiple services.
        let ldvs = b.dir.join("usr/local/bin/ldvs");
        std::fs::create_dir_all(ldvs.parent().unwrap()).unwrap();
        std::fs::write(
            &ldvs,
            "#!/bin/sh\ncase \"$1\" in\n\
             VehicleService) echo 'BMS_packVoltage,double,398.4'; echo 'HVAC_fanSpeed,int,3'; echo 'BMS_cellTempMax,double,<invalid>' ;;\n\
             Navigation) echo 'LOC_homeAddress,string,<redacted>' ;;\n\
             esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&ldvs, std::fs::Permissions::from_mode(0o755)).unwrap();

        b.until("parked", |v| v.is_parked()).await;
        let idx = b.service.raw_index(true).await.unwrap();
        assert!(idx.iter().any(|e| e.name == "BMS_packVoltage" && e.service == "VehicleService" && e.prefix == "BMS"));
        assert!(idx.iter().any(|e| e.name == "LOC_homeAddress" && e.service == "Navigation"));

        let vals = b
            .service
            .raw_read(&["BMS_packVoltage".into(), "HVAC_fanSpeed".into(), "LOC_homeAddress".into(), "BMS_cellTempMax".into()])
            .await
            .unwrap();
        assert_eq!(vals[0].value.as_deref(), Some("398.4"));
        assert_eq!(vals[1].value.as_deref(), Some("3"));
        assert!(vals[2].redacted && vals[2].value.is_none());
        assert!(vals[3].invalid && vals[3].value.is_none());

        // Write an arbitrary non-VAPI raw variable, verify readback + ledger tracking + automatic undo.
        let w = b.service.raw_write("evuios", "HVAC_fanSpeed", "7").await;
        assert_eq!(w.outcome, Outcome::Confirmed);
        assert_eq!(w.prev.as_deref(), Some("3"));
        assert_eq!(w.now.as_deref(), Some("7"));
        assert!(w.ledger_tracked);
        assert_eq!(b.signals.lock().unwrap().now["HVAC_fanSpeed"], "7");

        b.service.release_all();
        b.until("raw write restored", |_| b.signals.lock().unwrap().now["HVAC_fanSpeed"] == "3").await;
    }

    #[tokio::test]
    async fn display_message_sends_popup_and_falls_back_to_two_arg_firmware() {
        let dir = std::env::temp_dir().join(format!("evui-popup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join(SOCKET);
        std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
        let signals = Arc::new(Mutex::new(crate::dbus::fake::Signals::default()));
        let server = crate::dbus::fake::start(&sock, signals.clone());
        POPUP_ARITY.store(0, std::sync::atomic::Ordering::Relaxed);

        assert!(display_message(&dir, "<b>EvuiOS</b> 安装完成", "bad-color", true).await);
        {
            let g = signals.lock().unwrap();
            assert_eq!(g.popups.len(), 1);
            assert_eq!(g.popups[0], ("‹b›EvuiOS‹/b› 安装完成".into(), "#e2e8f0".into(), Some("popup".into())));
        }

        // Transient timeout must NOT flip cached arity or poison/duplicate.
        signals.lock().unwrap().hangs = true;
        assert!(!display_message(&dir, "超时不改缓存", "#34d399", true).await);
        assert_eq!(POPUP_ARITY.load(std::sync::atomic::Ordering::Relaxed), 3);
        signals.lock().unwrap().hangs = false;

        // Switch simulated car to legacy 2-arg firmware and verify automatic fallback on explicit D-Bus ERROR.
        signals.lock().unwrap().popup_arity_two_only = true;
        assert!(display_message(&dir, "旧固件兜底", "#fbbf24", true).await);
        {
            let g = signals.lock().unwrap();
            assert_eq!(g.popups.len(), 2);
            assert_eq!(g.popups[1], ("旧固件兜底".into(), "#fbbf24".into(), None));
        }
        assert_eq!(POPUP_ARITY.load(std::sync::atomic::Ordering::Relaxed), 2);
        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
