//! Connection to the plugin inside the car's own interface: line-separated JSON over a Unix socket.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evuios_api::FeatureReason;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::ledger::{Ledger, LedgerEntry, is_writable, is_writable_key};
use crate::snapshot::{CabinFeed, Gear, GpsFix, Snapshot};

/// Afterwards the result is unknown. Nothing is ever repeated automatically.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
const RAW_INDEX_TIMEOUT: Duration = Duration::from_secs(12);
const RAW_READ_TIMEOUT: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(250);

/// One entry in the car's full raw DataValue directory (6,000+ signals across all car services).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawCatalogEntry {
    pub name: String,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub value_type: String,
}

/// Result of reading one arbitrary raw DataValue from the car.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawReading {
    pub name: String,
    pub ok: bool,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub redacted: bool,
    #[serde(default)]
    pub invalid: bool,
}

/// Result of writing one arbitrary raw DataValue, including readback and ledger status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RawWriteOutcome {
    pub outcome: Outcome,
    pub prev: Option<String>,
    pub now: Option<String>,
    pub ledger_tracked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Read back from the car: it is really so.
    Confirmed,
    /// Written, but nothing can be read back. "Sent", not "done".
    Written,
    Rejected { reason: String },
    Timeout,
    Offline,
}

/// What the plugin made of the car it is in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Version of the car table in use.
    pub table: u32,
    /// `builtin`, `update`, or `fallback`: an update was left out because the car's interface kept crashing with it.
    /// `bus`: there is no plugin, and [`crate::bus`] stands in for it.
    pub source: String,
    /// Where our window is on this car's screen: left, top, width, height.
    #[serde(default)]
    pub frame: Option<[u32; 4]>,
    /// Uses of a signal, `wheel` for the buttons on it, and settings of the car by their own names.
    pub missing: Vec<String>,
    pub actions: Vec<String>,
    /// Canonical extended signal IDs discovered on this vehicle (`evpkg_spec::VEHICLE_SIGNALS`).
    #[serde(default)]
    pub signals: Vec<String>,
    /// Whether this channel implements `raw_index`, `raw_read`, and `raw_write`.
    #[serde(default)]
    pub raw: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Inbound {
    Hello(Hello),
    Telemetry {
        gear: String,
        speed_kph: Option<u16>,
        battery_soc_percent: Option<u8>,
        day_mode: Option<bool>,
        display_on: Option<bool>,
        #[serde(default)]
        display_off_seconds: u64,
        #[serde(default)]
        sentry: Option<bool>,
        #[serde(default)]
        vin: String,
        #[serde(default)]
        lat_e6: i64,
        #[serde(default)]
        lon_e6: i64,
        #[serde(default)]
        gps: Option<GpsFix>,
        #[serde(default)]
        ui_popup: Option<bool>,
        #[serde(default)]
        driver_alert: Option<bool>,
        #[serde(default)]
        driver_alert_mask: Option<u32>,
        #[serde(default)]
        cabin: Option<CabinFeed>,
        #[serde(default)]
        extended: BTreeMap<String, serde_json::Value>,
    },
    Supplement {
        #[serde(default)]
        sentry: Option<bool>,
        #[serde(default)]
        cabin: Option<CabinFeed>,
        #[serde(default)]
        extended: BTreeMap<String, serde_json::Value>,
    },
    SteeringKey {
        key: String,
    },
    DvAck {
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        key: String,
        #[serde(default)]
        prev: String,
        #[serde(default)]
        prev_known: bool,
        #[serde(default)]
        now: String,
        #[serde(default)]
        now_known: bool,
        #[serde(default)]
        reason: String,
    },
    BodyAck {
        #[serde(default)]
        ok: bool,
        /// It was so already, and nothing has been done.
        #[serde(default)]
        done: bool,
        /// Plugins built before 2026-12 do not send it.
        #[serde(default)]
        id: String,
        #[serde(default)]
        reason: String,
    },
    RawIndex {
        #[serde(default)]
        id: String,
        #[serde(default)]
        entries: Vec<RawCatalogEntry>,
    },
    RawValues {
        #[serde(default)]
        id: String,
        #[serde(default)]
        values: Vec<RawReading>,
    },
    RawWriteAck {
        #[serde(default)]
        id: String,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        key: String,
        #[serde(default)]
        prev: String,
        #[serde(default)]
        prev_known: bool,
        #[serde(default)]
        now: String,
        #[serde(default)]
        now_known: bool,
        #[serde(default)]
        reason: String,
    },
}

struct RawWriteWait {
    link_id: u64,
    key: String,
    value: String,
    restore: bool,
    done: Option<oneshot::Sender<RawWriteOutcome>>,
}

struct Write {
    link_id: u64,
    value: String,
    restore: bool,
    /// Dropped after a timeout. The entry stays while its link lives, so a late answer is not taken for the next one's.
    done: Option<oneshot::Sender<Outcome>>,
}

struct Inner {
    ledger: Ledger,
    /// Native in-process QtCar bridge (`stands_in == false`).
    native_link: Option<(u64, mpsc::UnboundedSender<String>)>,
    native_hello: Option<Hello>,
    /// System D-Bus / `ldvs` companion bridge (`stands_in == true`).
    bus_link: Option<(u64, mpsc::UnboundedSender<String>)>,
    bus_hello: Option<Hello>,
    link_seq: u64,
    command_seq: u64,
    commands: BTreeMap<String, (u64, oneshot::Sender<Outcome>)>,
    writes: BTreeMap<String, VecDeque<Write>>,
    raw_index_cache: Option<Vec<RawCatalogEntry>>,
    raw_index_waiters: BTreeMap<String, (u64, oneshot::Sender<Vec<RawCatalogEntry>>)>,
    raw_read_waiters: BTreeMap<String, (u64, oneshot::Sender<Vec<RawReading>>)>,
    raw_write_waiters: BTreeMap<String, RawWriteWait>,
    voice_capture: bool,
    phone_state: String,
    prompt_playing: bool,
    ui_tweaks: BTreeMap<String, bool>,
    hook_service_geofence: bool,
    hook_ota_ui_suppress: bool,
}

pub struct VehicleService {
    inner: Mutex<Inner>,
    state: watch::Sender<Snapshot>,
    keys: broadcast::Sender<String>,
    cabin_fast: AtomicBool,
}

/// Only root and the car's own interface may say what the car is doing: with a false "parked" a trunk
/// could open on the road. The program is what the kernel says it is, from the read-only part of the system.
fn is_car(stream: &UnixStream) -> bool {
    let Ok(peer) = stream.peer_cred() else { return false };
    // SAFETY: always succeeds, no arguments.
    if peer.uid() == 0 || peer.uid() == unsafe { libc::geteuid() } {
        return true;
    }
    let exe = peer.pid().and_then(|p| std::fs::read_link(format!("/proc/{p}/exe")).ok()).unwrap_or_default();
    let ok = exe.starts_with("/usr") && exe.file_name().is_some_and(|n| n == "QtCar");
    if !ok {
        tracing::warn!(uid = peer.uid(), ?exe, "refused a program that wanted to report vehicle data");
    }
    ok
}

impl VehicleService {
    pub fn new(ledger_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                ledger: Ledger::open(ledger_path),
                native_link: None,
                native_hello: None,
                bus_link: None,
                bus_hello: None,
                link_seq: 0,
                command_seq: 0,
                commands: BTreeMap::new(),
                writes: BTreeMap::new(),
                raw_index_cache: None,
                raw_index_waiters: BTreeMap::new(),
                raw_read_waiters: BTreeMap::new(),
                raw_write_waiters: BTreeMap::new(),
                voice_capture: false,
                phone_state: "none".into(),
                prompt_playing: false,
                ui_tweaks: BTreeMap::new(),
                hook_service_geofence: false,
                hook_ota_ui_suppress: false,
            }),
            state: watch::Sender::new(Snapshot::default()),
            keys: broadcast::Sender::new(32),
            cabin_fast: AtomicBool::new(false),
        })
    }

    /// Enables or disables 250 ms fast cabin camera / turn-signal / gear-strip sampling on the companion bus.
    pub fn set_cabin_fast(&self, active: bool) {
        self.cabin_fast.store(active, Ordering::Relaxed);
    }

    pub fn cabin_fast(&self) -> bool {
        self.cabin_fast.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state.borrow().clone()
    }

    pub fn is_connected(&self) -> bool {
        let g = self.inner.lock().unwrap();
        g.native_link.is_some() || g.bus_link.is_some()
    }

    pub fn has_native_plugin(&self) -> bool {
        self.inner.lock().unwrap().native_link.is_some()
    }

    pub fn has_bus_link(&self) -> bool {
        self.inner.lock().unwrap().bus_link.is_some()
    }

    pub fn is_parked(&self) -> bool {
        self.state.borrow().is_parked(Instant::now())
    }

    pub fn is_stationary_safe(&self) -> bool {
        self.state.borrow().is_stationary_safe(Instant::now())
    }

    /// Wakes on every change, including the car falling silent.
    pub fn watch(&self) -> watch::Receiver<Snapshot> {
        self.state.subscribe()
    }

    pub fn media_keys(&self) -> broadcast::Receiver<String> {
        self.keys.subscribe()
    }

    pub fn ledger_damaged(&self) -> bool {
        self.inner.lock().unwrap().ledger.damaged
    }

    /// Who currently holds a changed setting, for the owner to see.
    pub fn changed_by(&self, key: &str) -> Option<String> {
        let g = self.inner.lock().unwrap();
        g.ledger
            .entries()
            .get(key)
            .filter(|e| {
                !e.restoring
                    && if is_writable_key(key) {
                        e.applied != "false"
                    } else {
                        e.original.as_deref() != Some(e.applied.as_str())
                    }
            })
            .map(|e| e.owner.clone())
    }

    /// All vehicle settings/raw variables currently tracked in the restore ledger.
    pub fn ledger_entries(&self) -> Vec<(String, LedgerEntry)> {
        self.inner.lock().unwrap().ledger.entries().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// `None` when usable.
    pub fn unavailable(&self, feature: &str) -> Option<FeatureReason> {
        // Never both locks at once.
        let hello = self.hello();
        let s = self.state.borrow();
        let need = |there: bool| match (s.is_fresh(Instant::now()), there) {
            (false, _) => Some(FeatureReason::PluginNotConnected),
            (true, false) => Some(FeatureReason::SignalMissing),
            (true, true) => None,
        };
        // While the car sleeps most signals have no value, and are there all the same. An older plugin does
        // not say what it has, so for that one only a value counts.
        let has = |what: &str, known: bool| hello.as_ref().map_or(known, |h| !h.missing.iter().any(|m| m == what));
        let can = |f: &dyn Fn(&Hello) -> bool| hello.as_ref().is_none_or(f);
        if let Some(action) = feature.strip_prefix("vehicle.body.") {
            return need(has("gear", s.gear.is_some()) && can(&|h| h.actions.iter().any(|a| a == action)));
        }
        match feature {
            "vehicle.state" => need(has("gear", s.gear.is_some())),
            "vehicle.body" => need(has("gear", s.gear.is_some()) && can(&|h| !h.actions.is_empty())),
            "media.keys" => need(has("gear", s.gear.is_some()) && has("wheel", true)),
            "vehicle.location" => need(has("latitude", s.location.is_some()) && has("longitude", true)),
            "vehicle.vin" => need(s.vin.is_some()),
            "system.ota_block" => need(has("GUI_otaBlocked", true)),
            _ => None,
        }
    }

    pub fn hello(&self) -> Option<Hello> {
        self.inner.lock().unwrap().merged_hello()
    }

    /// Whether one registered signal is currently available on this car.
    pub fn signal_available(&self, spec: &evpkg_spec::VehicleSignalSpec) -> bool {
        let hello = self.hello();
        let s = self.state.borrow();
        if !s.connected {
            return false;
        }
        if let Some(h) = &hello
            && !h.signals.is_empty()
        {
            return h.signals.iter().any(|id| id == spec.id);
        }
        match spec.id {
            "gear" => s.gear.is_some(),
            "speed" => s.speed_kph.is_some(),
            "parked" => s.gear.is_some() && s.speed_kph.is_some(),
            "soc" => s.soc_percent.is_some(),
            "day_mode" => s.day_mode.is_some(),
            "display_on" => s.display_on.is_some(),
            id => s.extended.contains_key(id),
        }
    }

    /// The file with the car table changed; the plugin reads it itself.
    pub fn table_changed(&self) {
        let mut g = self.inner.lock().unwrap();
        // It has given up the one before, and goes by its own until it answers.
        if let Some(h) = g.native_hello.as_mut().filter(|h| h.source == "fallback") {
            h.source = "builtin".into();
        }
        let msg = format!("{}\n", json!({"cmd": "table"}));
        if let Some((_, link)) = &g.native_link {
            let _ = link.send(msg.clone());
        }
        if let Some((_, link)) = &g.bus_link {
            let _ = link.send(msg);
        }
    }

    /// Enable or disable steering-wheel voice long-press capture in the QtCar bridge plugin.
    pub fn set_voice_capture(&self, active: bool) {
        let (phone, prompt) = {
            let g = self.inner.lock().unwrap();
            (g.phone_state.clone(), g.prompt_playing)
        };
        self.set_wheel_state(active, &phone, prompt);
    }

    /// Synchronize steering-wheel voice capture, phone call state (`"none" | "ringing" | "active"`),
    /// and navigation prompt audio state (independent scroll-wheel volume target) with the QtCar bridge plugin.
    pub fn set_wheel_state(&self, voice_capture: bool, phone_state: &str, prompt_playing: bool) {
        let phone = match phone_state {
            "ringing" | "active" => phone_state,
            _ => "none",
        };
        let mut g = self.inner.lock().unwrap();
        if g.voice_capture == voice_capture && g.phone_state == phone && g.prompt_playing == prompt_playing {
            return;
        }
        g.voice_capture = voice_capture;
        g.phone_state = phone.to_owned();
        g.prompt_playing = prompt_playing;
        if let Some((_, link)) = &g.native_link {
            let _ = link.send(format!(
                "{}\n",
                json!({
                    "cmd": "wheel_state",
                    "voice_capture": voice_capture,
                    "phone_state": phone,
                    "prompt_playing": prompt_playing,
                })
            ));
        }
    }

    /// Synchronize non-safety `QtCar` `DisplayView` visibility tweaks with `libEvuiOsHubView.so`.
    pub fn set_ui_tweaks(&self, tweaks: BTreeMap<String, bool>) {
        let mut g = self.inner.lock().unwrap();
        if g.ui_tweaks == tweaks {
            return;
        }
        if let Some((_, link)) = &g.native_link {
            if tweaks.is_empty() {
                let _ = link.send(format!("{}\n", json!({"cmd": "ui_tweak_reset"})));
            } else {
                for (view, hidden) in &tweaks {
                    let _ = link.send(format!(
                        "{}\n",
                        json!({"cmd": "ui_tweak", "view": view, "hidden": *hidden})
                    ));
                }
                for old in g.ui_tweaks.keys() {
                    if !tweaks.contains_key(old) {
                        let _ = link.send(format!(
                            "{}\n",
                            json!({"cmd": "ui_tweak", "view": old, "hidden": false})
                        ));
                    }
                }
            }
        }
        g.ui_tweaks = tweaks;
    }

    /// Restore all runtime `QtCar` `DisplayView` tweaks back to their untouched OEM state.
    pub fn reset_ui_tweaks(&self) {
        let mut g = self.inner.lock().unwrap();
        let had = !g.ui_tweaks.is_empty();
        g.ui_tweaks.clear();
        if had
            && let Some((_, link)) = &g.native_link
        {
            let _ = link.send(format!("{}\n", json!({"cmd": "ui_tweak_reset"})));
        }
    }

    /// Synchronize reversible ELF GOT/PLT hooks (`service_geofence` bypass and `ota_ui_suppress`)
    /// with `libEvuiOsHubView.so` in real time, replayed automatically on plugin reconnect.
    pub fn set_hook_state(&self, service_geofence: Option<bool>, ota_ui_suppress: Option<bool>) {
        let mut g = self.inner.lock().unwrap();
        let next_geo = service_geofence.unwrap_or(g.hook_service_geofence);
        let next_ota = ota_ui_suppress.unwrap_or(g.hook_ota_ui_suppress);
        if g.hook_service_geofence == next_geo && g.hook_ota_ui_suppress == next_ota {
            return;
        }
        g.hook_service_geofence = next_geo;
        g.hook_ota_ui_suppress = next_ota;
        if let Some((_, link)) = &g.native_link {
            let _ = link.send(format!(
                "{}\n",
                json!({
                    "cmd": "hook_state",
                    "service_geofence": next_geo,
                    "ota_ui_suppress": next_ota,
                })
            ));
        }
    }

    /// Listen for the plugin until the process ends.
    pub fn listen(self: &Arc<Self>, path: &Path) -> std::io::Result<()> {
        let _ = std::fs::remove_file(path);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let listener = UnixListener::bind(path)?;
        // The car's interface may not run as root. Who is really calling is checked below.
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o666))?;
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                if let Ok((stream, _)) = listener.accept().await
                    && is_car(&stream)
                {
                    tokio::spawn(me.clone().serve(stream, false));
                }
            }
        });
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(TICK).await;
                let Some(me) = me.upgrade() else { return };
                me.state.send_if_modified(|s| {
                    let silent = s.connected && !s.stale && s.received.is_some() && !s.is_fresh(Instant::now());
                    if silent {
                        tracing::warn!("no signals from the car");
                        s.stale = true;
                    }
                    silent
                });
            }
        });
        Ok(())
    }

    /// `stands_in`: true for the D-Bus/`ldvs` companion channel (`bus.rs`), false for the in-process QtCar plugin.
    pub(crate) async fn serve(self: Arc<Self>, stream: UnixStream, stands_in: bool) {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let (id, first_channel) = {
            let mut g = self.inner.lock().unwrap();
            let was_connected = g.has_any_link();
            let prev_id = if stands_in {
                g.bus_link.as_ref().map(|(i, _)| *i)
            } else {
                g.native_link.as_ref().map(|(i, _)| *i)
            };
            if let Some(old) = prev_id {
                g.abandon_link(old);
            }
            g.link_seq += 1;
            let id = g.link_seq;
            if stands_in {
                g.bus_hello = None;
                g.bus_link = Some((id, tx));
            } else {
                g.native_hello = None;
                g.native_link = Some((id, tx));
            }
            // Replay only the entries owned by this channel so neither `set_dv` nor `raw_write`
            // is duplicated or dropped across `QtCar` / `bus` independent restarts.
            let should_replay = |key: &str, has_native: bool| {
                if stands_in {
                    !is_writable_key(key) || !has_native
                } else {
                    is_writable_key(key)
                }
            };
            let has_native = g.native_link.is_some();
            for (key, value) in g.ledger.restores() {
                if should_replay(&key, has_native) {
                    g.write(&key, &value, true, None);
                }
            }
            for (key, value) in g.ledger.active() {
                if should_replay(&key, has_native) {
                    g.write(&key, &value, false, None);
                }
            }
            if !stands_in
                && let Some((_, link)) = &g.native_link
            {
                if g.voice_capture || g.phone_state != "none" || g.prompt_playing {
                    let _ = link.send(format!(
                        "{}\n",
                        json!({
                            "cmd": "wheel_state",
                            "voice_capture": g.voice_capture,
                            "phone_state": g.phone_state,
                            "prompt_playing": g.prompt_playing,
                        })
                    ));
                }
                for (view, hidden) in &g.ui_tweaks {
                    let _ = link.send(format!(
                        "{}\n",
                        json!({"cmd": "ui_tweak", "view": view, "hidden": *hidden})
                    ));
                }
                if g.hook_service_geofence || g.hook_ota_ui_suppress {
                    let _ = link.send(format!(
                        "{}\n",
                        json!({
                            "cmd": "hook_state",
                            "service_geofence": g.hook_service_geofence,
                            "ota_ui_suppress": g.hook_ota_ui_suppress,
                        })
                    ));
                }
            }
            (id, !was_connected)
        };
        if first_channel {
            self.state.send_modify(|s| *s = Snapshot { connected: true, ..Default::default() });
        } else {
            self.state.send_modify(|s| s.connected = true);
        }
        tracing::info!(stands_in, "vehicle channel connected");
        let (rd, mut wr) = stream.into_split();
        let mut lines = BufReader::new(rd).lines();
        loop {
            tokio::select! {
                out = rx.recv() => {
                    // `None`: a newer connection took over.
                    let Some(line) = out else { break };
                    if wr.write_all(line.as_bytes()).await.is_err() { break }
                }
                line = lines.next_line() => match line {
                    Ok(Some(l)) => self.receive(&l, stands_in),
                    _ => break,
                }
            }
        }
        let mut g = self.inner.lock().unwrap();
        let mut changed = false;
        if stands_in && g.bus_link.as_ref().is_some_and(|(i, _)| *i == id) {
            g.bus_link = None;
            g.bus_hello = None;
            changed = true;
        } else if !stands_in && g.native_link.as_ref().is_some_and(|(i, _)| *i == id) {
            g.native_link = None;
            g.native_hello = None;
            changed = true;
        }
        if changed {
            g.abandon_link(id);
            let still_connected = g.has_any_link();
            if !still_connected {
                g.abandon();
            }
            drop(g);
            tracing::warn!(stands_in, still_connected, "vehicle channel disconnected");
            if !still_connected {
                self.state.send_modify(|s| *s = Snapshot::default());
            } else {
                self.state.send_modify(|_| {});
            }
        }
    }

    fn receive(&self, line: &str, stands_in: bool) {
        let Ok(msg) = serde_json::from_str::<Inbound>(line.trim()) else {
            tracing::debug!("unreadable message from the vehicle plugin");
            return;
        };
        match msg {
            Inbound::Hello(h) => {
                tracing::info!(table = h.table, source = h.source, missing = ?h.missing, "vehicle plugin");
                let mut g = self.inner.lock().unwrap();
                if stands_in {
                    g.bus_hello = Some(h);
                } else {
                    g.native_hello = Some(h);
                }
                drop(g);
                self.state.send_modify(|_| {});
            }
            Inbound::Supplement { sentry, cabin, extended } => {
                let now = Instant::now();
                self.state.send_modify(|s| {
                    if let Some(v) = sentry {
                        s.sentry = Some(v);
                    }
                    if let Some(c) = cabin {
                        s.cabin = c;
                    }
                    for (k, v) in extended {
                        if v.is_null() {
                            s.extended.remove(&k);
                            s.extended_at.remove(&k);
                        } else {
                            s.extended.insert(k.clone(), v);
                            s.extended_at.insert(k, now);
                        }
                    }
                });
            }
            Inbound::Telemetry { gear, speed_kph, battery_soc_percent, day_mode, display_on, display_off_seconds, sentry, vin, lat_e6, lon_e6, gps, ui_popup, driver_alert, driver_alert_mask, cabin, extended } => {
                let now = Instant::now();
                if stands_in && self.has_native_plugin() {
                    self.state.send_modify(|s| {
                        if let Some(v) = sentry {
                            s.sentry = Some(v);
                        }
                        if let Some(c) = cabin {
                            s.cabin = c;
                        }
                        for (k, v) in extended {
                            if v.is_null() {
                                s.extended.remove(&k);
                                s.extended_at.remove(&k);
                            } else {
                                s.extended.insert(k.clone(), v);
                                s.extended_at.insert(k, now);
                            }
                        }
                    });
                    return;
                }
                self.state.send_modify(|s| {
                    let prev_sentry = s.sentry;
                    let prev_cabin = if s.connected { std::mem::take(&mut s.cabin) } else { CabinFeed::default() };
                    let mut next_ext = if s.connected { std::mem::take(&mut s.extended) } else { BTreeMap::new() };
                    let mut next_at = if s.connected { std::mem::take(&mut s.extended_at) } else { BTreeMap::new() };
                    for (k, v) in extended {
                        if v.is_null() {
                            next_ext.remove(&k);
                            next_at.remove(&k);
                        } else {
                            next_ext.insert(k.clone(), v);
                            next_at.insert(k, now);
                        }
                    }
                    let location = gps
                        .map(|g| (g.lat, g.lon))
                        .or_else(|| (lat_e6 != 0 || lon_e6 != 0).then_some((lat_e6 as f64 / 1e6, lon_e6 as f64 / 1e6)));
                    let resolved_alert_mask = driver_alert_mask
                        .unwrap_or_else(|| if driver_alert == Some(true) { 1 } else { 0 });
                    let resolved_alert = driver_alert.or(if driver_alert_mask.is_some() {
                        Some(resolved_alert_mask != 0)
                    } else {
                        None
                    });
                    *s = Snapshot {
                        connected: true,
                        received: Some(now),
                        stale: false,
                        gear: match gear.as_str() {
                            "park" => Some(Gear::Park),
                            "reverse" => Some(Gear::Reverse),
                            "neutral" => Some(Gear::Neutral),
                            "drive" => Some(Gear::Drive),
                            _ => None,
                        },
                        speed_kph,
                        soc_percent: battery_soc_percent.filter(|p| *p <= 100),
                        day_mode,
                        display_on,
                        display_off_s: display_off_seconds,
                        sentry: sentry.or(prev_sentry),
                        vin: (!vin.is_empty()).then_some(vin),
                        location,
                        gps,
                        ui_popup,
                        driver_alert: resolved_alert,
                        driver_alert_mask: resolved_alert_mask,
                        cabin: cabin.unwrap_or(prev_cabin),
                        extended: next_ext,
                        extended_at: next_at,
                    }
                });
            }
            Inbound::SteeringKey { key } => {
                let _ = self.keys.send(key);
            }
            Inbound::DvAck { ok, key, prev, prev_known, now, now_known, reason } => {
                let mut g = self.inner.lock().unwrap();
                let Some(w) = g.writes.get_mut(&key).and_then(VecDeque::pop_front) else { return };
                let outcome = if ok {
                    g.ledger.accepted(&key, prev_known.then_some(prev), w.restore);
                    if now_known && now == w.value { Outcome::Confirmed } else { Outcome::Written }
                } else {
                    g.ledger.refused(&key, w.restore);
                    Outcome::Rejected { reason }
                };
                tracing::info!(%key, ?outcome, restore = w.restore, "vehicle setting");
                if let Some(tx) = w.done {
                    let _ = tx.send(outcome);
                }
            }
            Inbound::BodyAck { ok, done, id, reason } => {
                let mut g = self.inner.lock().unwrap();
                g.commands.retain(|_, (_, tx)| !tx.is_closed());
                // Without an id the answer is only clear while a single command is waiting.
                let id = if id.is_empty() && g.commands.len() == 1 { g.commands.keys().next().cloned().unwrap_or_default() } else { id };
                if let Some((_, tx)) = g.commands.remove(&id) {
                    let _ = tx.send(match (ok, done) {
                        (true, true) => Outcome::Confirmed,
                        (true, false) => Outcome::Written,
                        (false, _) => Outcome::Rejected { reason },
                    });
                }
            }
            Inbound::RawIndex { id, entries } => {
                let mut g = self.inner.lock().unwrap();
                g.raw_index_cache = Some(entries.clone());
                if let Some((_, tx)) = g.raw_index_waiters.remove(&id) {
                    let _ = tx.send(entries);
                }
            }
            Inbound::RawValues { id, values } => {
                let mut g = self.inner.lock().unwrap();
                if let Some((_, tx)) = g.raw_read_waiters.remove(&id) {
                    let _ = tx.send(values);
                }
            }
            Inbound::RawWriteAck { id, ok, key, prev, prev_known, now, now_known, reason } => {
                let mut g = self.inner.lock().unwrap();
                let Some(w) = g.raw_write_waiters.remove(&id) else { return };
                let k = if key.is_empty() { w.key.clone() } else { key };
                let prev_opt = prev_known.then_some(prev);
                let now_opt = now_known.then_some(now);
                let outcome = if ok {
                    g.ledger.accepted(&k, prev_opt.clone(), w.restore);
                    if now_opt.as_deref() == Some(w.value.as_str()) { Outcome::Confirmed } else { Outcome::Written }
                } else {
                    g.ledger.refused(&k, w.restore);
                    Outcome::Rejected { reason }
                };
                let ledger_tracked = g.ledger.entries().contains_key(&k);
                tracing::info!(key = %k, ?outcome, restore = w.restore, "raw vehicle signal");
                if let Some(tx) = w.done {
                    let _ = tx.send(RawWriteOutcome { outcome, prev: prev_opt, now: now_opt, ledger_tracked });
                }
            }
        }
    }

    /// Callers must have gone through the permission check and asked the owner. "Parked" is checked
    /// again here because the owner may have taken a while to answer.
    pub async fn body(&self, action: &str) -> Outcome {
        let Some(known) = evuios_api::body_action(action) else {
            return Outcome::Rejected { reason: "unknown_action".into() };
        };
        let rx = {
            let mut g = self.inner.lock().unwrap();
            let Some((link_id, link)) = g.link_for_body(action) else { return Outcome::Offline };
            let park_ok = if matches!(action, "sentry_on" | "sentry_off") {
                self.is_stationary_safe()
            } else {
                self.is_parked()
            };
            if known.cap.requires_park() && !park_ok {
                return Outcome::Rejected { reason: "interlock_not_parked".into() };
            }
            g.command_seq += 1;
            let (id, (tx, rx)) = (format!("c{}", g.command_seq), oneshot::channel());
            let _ = link.send(format!("{}\n", json!({"cmd": "body_action", "id": id, "action": action})));
            g.commands.insert(id, (link_id, tx));
            rx
        };
        wait(rx).await
    }

    /// Change a car setting on behalf of `owner`; undone by [`Self::release`].
    pub async fn set(&self, owner: &str, key: &str, value: &str) -> Outcome {
        if !is_writable(key, value) {
            return Outcome::Rejected { reason: "not_writable".into() };
        }
        let rx = {
            let mut g = self.inner.lock().unwrap();
            if !g.has_any_link() {
                return Outcome::Offline;
            }
            if let Err(holder) = g.ledger.begin(owner, key, value) {
                return Outcome::Rejected { reason: format!("held_by:{holder}") };
            }
            let (tx, rx) = oneshot::channel();
            g.write(key, value, false, Some(tx));
            rx
        };
        wait(rx).await
    }

    /// Enumerate all raw DataValues exposed by the car (cached until `refresh` or reconnect).
    pub async fn raw_index(&self, refresh: bool) -> Result<Vec<RawCatalogEntry>, Outcome> {
        let (id, rx) = {
            let mut g = self.inner.lock().unwrap();
            if !refresh
                && let Some(cached) = &g.raw_index_cache
            {
                return Ok(cached.clone());
            }
            let Some((link_id, link)) = g.link_for_raw() else {
                return Err(Outcome::Offline);
            };
            g.command_seq += 1;
            let (id, (tx, rx)) = (format!("ri{}", g.command_seq), oneshot::channel());
            let _ = link.send(format!("{}\n", json!({"cmd": "raw_index", "id": id})));
            g.raw_index_waiters.insert(id.clone(), (link_id, tx));
            (id, rx)
        };
        match tokio::time::timeout(RAW_INDEX_TIMEOUT, rx).await {
            Ok(Ok(entries)) => Ok(entries),
            _ => {
                self.inner.lock().unwrap().raw_index_waiters.remove(&id);
                Err(Outcome::Timeout)
            }
        }
    }

    /// Batch-read arbitrary raw DataValues on demand.
    pub async fn raw_read(&self, names: &[String]) -> Result<Vec<RawReading>, Outcome> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let (id, rx) = {
            let mut g = self.inner.lock().unwrap();
            let Some((link_id, link)) = g.link_for_raw() else {
                return Err(Outcome::Offline);
            };
            g.command_seq += 1;
            let (id, (tx, rx)) = (format!("rr{}", g.command_seq), oneshot::channel());
            let _ = link.send(format!("{}\n", json!({"cmd": "raw_read", "id": id, "names": names})));
            g.raw_read_waiters.insert(id.clone(), (link_id, tx));
            (id, rx)
        };
        match tokio::time::timeout(RAW_READ_TIMEOUT, rx).await {
            Ok(Ok(values)) => Ok(values),
            _ => {
                self.inner.lock().unwrap().raw_read_waiters.remove(&id);
                Err(Outcome::Timeout)
            }
        }
    }

    /// Write an arbitrary raw DataValue while parked, recording its prior value in the restore ledger.
    pub async fn raw_write(&self, owner: &str, key: &str, value: &str) -> RawWriteOutcome {
        self.raw_write_direct(owner, key, value, true).await
    }

    /// Write an arbitrary raw DataValue with optional park-interlock enforcement (used internally by
    /// owner-configured car modes and wake-maintain reconciliation), still recording its prior value
    /// in the crash-safe restore ledger.
    pub async fn raw_write_direct(&self, owner: &str, key: &str, value: &str, require_park: bool) -> RawWriteOutcome {
        let fail = |outcome| RawWriteOutcome { outcome, prev: None, now: None, ledger_tracked: false };
        if !evpkg_spec::is_valid_raw_signal_name(key) || value.len() > 256 || value.contains(['\0', '\n', '\r']) {
            return fail(Outcome::Rejected { reason: "invalid_signal_or_value".into() });
        }
        if require_park && !self.is_parked() {
            return fail(Outcome::Rejected { reason: "interlock_not_parked".into() });
        }
        let (wait_id, rx) = {
            let mut g = self.inner.lock().unwrap();
            if g.link_for_raw().is_none() {
                return fail(Outcome::Offline);
            }
            if let Err(holder) = g.ledger.begin(owner, key, value) {
                return fail(Outcome::Rejected { reason: format!("held_by:{holder}") });
            }
            let (tx, rx) = oneshot::channel();
            let id = g.write_raw(key, value, false, !require_park, Some(tx));
            (id, rx)
        };
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(o)) => o,
            _ => {
                let mut g = self.inner.lock().unwrap();
                if let Some(id) = wait_id {
                    g.raw_write_waiters.remove(&id);
                }
                // Drop unsettled ledger reservation so a timed-out write never fires later on reconnect.
                g.ledger.refused(key, false);
                fail(Outcome::Timeout)
            }
        }
    }

    /// Undo everything `owner` changed, now or as soon as the car is connected again.
    pub fn release(&self, owner: &str) {
        let mut g = self.inner.lock().unwrap();
        for (key, value) in g.ledger.release(owner) {
            g.write(&key, &value, true, None);
        }
    }

    /// Undo one specific signal key regardless of which owner holds it.
    pub fn release_key(&self, key: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some((k, value)) = g.ledger.release_key(key) {
            g.write(&k, &value, true, None);
        }
    }

    pub fn release_all(&self) {
        let mut g = self.inner.lock().unwrap();
        for (key, value) in g.ledger.release_all() {
            g.write(&key, &value, true, None);
        }
        if !g.ui_tweaks.is_empty() {
            g.ui_tweaks.clear();
            if let Some((_, link)) = &g.native_link {
                let _ = link.send(format!("{}\n", json!({"cmd": "ui_tweak_reset"})));
            }
        }
    }

    /// Feed signals without a car. For tests and the developer simulator.
    pub fn simulate(&self, s: Snapshot) {
        self.state.send_replace(s);
    }
}

async fn wait(rx: oneshot::Receiver<Outcome>) -> Outcome {
    match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
        Ok(Ok(o)) => o,
        _ => Outcome::Timeout,
    }
}

impl Inner {
    fn has_any_link(&self) -> bool {
        self.native_link.is_some() || self.bus_link.is_some()
    }

    fn merged_hello(&self) -> Option<Hello> {
        match (&self.native_hello, &self.bus_hello) {
            (Some(n), Some(b)) => {
                let missing = n
                    .missing
                    .iter()
                    .filter(|m| b.missing.contains(*m))
                    .cloned()
                    .collect();
                let mut actions = n.actions.clone();
                actions.extend(b.actions.iter().cloned());
                actions.sort_unstable();
                actions.dedup();
                let mut signals = n.signals.clone();
                signals.extend(b.signals.iter().cloned());
                signals.sort_unstable();
                signals.dedup();
                Some(Hello {
                    table: n.table,
                    source: n.source.clone(),
                    frame: n.frame.or(b.frame),
                    missing,
                    actions,
                    signals,
                    raw: n.raw || b.raw,
                })
            }
            (Some(n), None) => Some(n.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        }
    }

    /// Prefer the system D-Bus/`ldvs` channel for raw index/read/write; only use `native_link` when it
    /// explicitly advertises `raw: true` (e.g. simulator) or in raw-only unit test mocks without `hello`.
    fn link_for_raw(&self) -> Option<(u64, mpsc::UnboundedSender<String>)> {
        if let Some((id, tx)) = &self.bus_link {
            return Some((*id, tx.clone()));
        }
        if let Some((id, tx)) = &self.native_link
            && self.native_hello.as_ref().is_none_or(|h| h.raw)
        {
            return Some((*id, tx.clone()));
        }
        None
    }

    fn link_for_dv(&self, key: &str) -> Option<(u64, mpsc::UnboundedSender<String>)> {
        if let Some((id, tx)) = &self.native_link
            && self.native_hello.as_ref().is_some_and(|h| !h.missing.iter().any(|m| m == key))
        {
            return Some((*id, tx.clone()));
        }
        if let Some((id, tx)) = &self.bus_link
            && self.bus_hello.as_ref().is_none_or(|h| !h.missing.iter().any(|m| m == key))
        {
            return Some((*id, tx.clone()));
        }
        self.native_link
            .as_ref()
            .or(self.bus_link.as_ref())
            .map(|(id, tx)| (*id, tx.clone()))
    }

    fn link_for_body(&self, action: &str) -> Option<(u64, mpsc::UnboundedSender<String>)> {
        if let Some((id, tx)) = &self.native_link
            && self.native_hello.as_ref().is_none_or(|h| h.actions.iter().any(|a| a == action))
        {
            return Some((*id, tx.clone()));
        }
        self.bus_link
            .as_ref()
            .or(self.native_link.as_ref())
            .map(|(id, tx)| (*id, tx.clone()))
    }

    fn write(&mut self, key: &str, value: &str, restore: bool, done: Option<oneshot::Sender<Outcome>>) {
        if !is_writable_key(key) && done.is_none() {
            // Replaying authorized active or restore entries from the ledger bypasses park checks.
            let _ = self.write_raw(key, value, restore, true, None);
            return;
        }
        let norm_val = if is_writable_key(key) && !is_writable(key, value) {
            match value.trim() {
                "0" | "False" | "Off" | "Inactive" => "false",
                "1" | "True" | "On" | "Active" => "true",
                other => other,
            }
        } else {
            value
        };
        let Some((link_id, link)) = self.link_for_dv(key) else { return };
        if link.send(format!("{}\n", json!({"cmd": "set_dv", "key": key, "value": norm_val}))).is_ok() {
            self.writes.entry(key.into()).or_default().push_back(Write { link_id, value: norm_val.into(), restore, done });
        }
    }

    fn write_raw(&mut self, key: &str, value: &str, restore: bool, bypass_park: bool, done: Option<oneshot::Sender<RawWriteOutcome>>) -> Option<String> {
        let (link_id, link) = self.link_for_raw()?;
        self.command_seq += 1;
        let id = format!("rw{}", self.command_seq);
        if link
            .send(format!(
                "{}\n",
                json!({"cmd": "raw_write", "id": id, "key": key, "value": value, "restore": restore, "bypass_park": bypass_park})
            ))
            .is_ok()
        {
            self.raw_write_waiters.insert(id.clone(), RawWriteWait { link_id, key: key.into(), value: value.into(), restore, done });
            Some(id)
        } else {
            None
        }
    }

    /// Prunes only in-flight waiters and `set_dv` writes sent to `dead_link` when one channel drops.
    fn abandon_link(&mut self, dead_link: u64) {
        self.commands.retain(|_, (lid, _)| *lid != dead_link);
        for q in self.writes.values_mut() {
            q.retain(|w| w.link_id != dead_link);
        }
        self.writes.retain(|_, q| !q.is_empty());
        self.raw_index_waiters.retain(|_, (lid, _)| *lid != dead_link);
        self.raw_read_waiters.retain(|_, (lid, _)| *lid != dead_link);
        let timed_out_keys: Vec<(String, bool)> = self
            .raw_write_waiters
            .values()
            .filter(|w| w.link_id == dead_link)
            .map(|w| (w.key.clone(), w.restore))
            .collect();
        self.raw_write_waiters.retain(|_, w| w.link_id != dead_link);
        for (k, restore) in timed_out_keys {
            self.ledger.refused(&k, restore);
        }
    }

    /// Dropping the senders makes every waiting caller report "timeout": the result is unknown.
    fn abandon(&mut self) {
        self.commands.clear();
        self.writes.clear();
        self.raw_index_cache = None;
        self.raw_index_waiters.clear();
        self.raw_read_waiters.clear();
        self.raw_write_waiters.clear();
    }
}
