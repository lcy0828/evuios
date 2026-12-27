//! Places the owner has given a name: home, work, school. Apps and rules learn whether the car is
//! there, never where that is.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use evpkg_spec::automation::{PLACE_PREFIX, USUAL_PLACES};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::bus::To;
use crate::core::Core;
use crate::devices;
use crate::session::random_hex;
use crate::state::Saved;

/// Every app may ask about these two by name. Others get an id when they are made.
const MAX: usize = 200;
const RADII: &[u32] = &[100, 200, 500];
/// Without any sign, the last answer counts this long: a tunnel, a garage without reception.
const HOLD: Duration = Duration::from_secs(600);
/// A phone's hotspot carries the same name everywhere. This far away, the position decides.
const NETWORK_REACH_M: f64 = 1000.0;
const LOOK_EVERY: Duration = Duration::from_secs(1);
const NETWORK_EVERY: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub id: String,
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub radius_m: u32,
    /// The Wi-Fi there, see [`devices::current_network`].
    #[serde(default)]
    pub network: Option<String>,
}

/// What can be told right now.
#[derive(Clone, Debug, Default)]
struct Signs {
    at: Option<(f64, f64)>,
    network: Option<String>,
}

#[derive(Default)]
struct Now {
    here: BTreeMap<String, bool>,
    /// When there last was any sign.
    known: Option<Instant>,
    network: Option<String>,
}

pub struct Places {
    saved: Saved<Vec<Place>>,
    now: Mutex<Now>,
    changed: watch::Sender<u64>,
}

fn metres(a: (f64, f64), b: (f64, f64)) -> f64 {
    let north = (a.0 - b.0).to_radians();
    // The short way round, also across the date line.
    let east = ((a.1 - b.1 + 540.0).rem_euclid(360.0) - 180.0).to_radians() * ((a.0 + b.0) / 2.0).to_radians().cos();
    6_371_000.0 * north.hypot(east)
}

/// `None`: nothing to go by.
fn is_there(p: &Place, before: Option<bool>, s: &Signs) -> Option<bool> {
    let same_network = s.network.is_some() && s.network == p.network;
    let Some(at) = s.at else { return same_network.then_some(true) };
    let d = metres(at, (p.latitude, p.longitude));
    let r = f64::from(p.radius_m);
    Some(match () {
        () if same_network && d < NETWORK_REACH_M.max(r) => true,
        () if d <= r => true,
        // Standing at the edge must not count as coming and going.
        () if d <= r * 1.5 + 30.0 => before.unwrap_or(false),
        () => false,
    })
}

impl Places {
    pub fn open(path: std::path::PathBuf) -> Self {
        Self { saved: Saved::open(path), now: Mutex::default(), changed: watch::Sender::default() }
    }

    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn get(&self, id: &str) -> Option<Place> {
        self.saved.read(|l| l.iter().find(|p| p.id == id).cloned())
    }

    pub fn all(&self) -> Vec<Place> {
        self.saved.get()
    }

    /// By the name rules use: `place.home`. `Null` when it is not known.
    pub fn value(&self, signal: &str) -> Value {
        let id = signal.strip_prefix(PLACE_PREFIX).unwrap_or_default();
        json!(self.now.lock().unwrap().here.get(id))
    }

    /// For apps with the permission.
    pub fn view(&self) -> Value {
        let here = self.now.lock().unwrap().here.clone();
        json!({"places": self.saved.read(|l| l.iter().map(|p| json!({"id": p.id, "name": p.name, "signal": format!("{PLACE_PREFIX}{}", p.id), "here": here.get(&p.id)})).collect::<Vec<_>>())})
    }

    fn look(&self, core: &Core, now: Instant) {
        let car = core.vehicle.snapshot();
        let mut g = self.now.lock().unwrap();
        let signs = Signs { at: car.location.filter(|_| car.is_fresh(now)), network: g.network.clone() };
        let places = self.saved.get();
        if signs.at.is_some() || places.iter().any(|p| signs.network.is_some() && p.network == signs.network) {
            g.known = Some(now);
        }
        // A parked car stays where it is, however long the silence.
        let hold = car.is_parked(now) || g.known.is_some_and(|t| now.duration_since(t) < HOLD);
        let after: BTreeMap<String, bool> = places
            .iter()
            .filter_map(|p| {
                let before = g.here.get(&p.id).copied();
                Some((p.id.clone(), is_there(p, before, &signs).or(before.filter(|_| hold))?))
            })
            .collect();
        if after != g.here {
            g.here = after;
            drop(g);
            self.tell(core);
        }
    }

    /// From a backup. Rules know a place by its id, so that stays; one of the same name makes way.
    pub fn bring_back(&self, core: &Core, from: &[Place]) -> std::io::Result<()> {
        let ok = |p: &&Place| !p.name.is_empty() && p.id.len() <= 32 && p.latitude.abs() <= 90.0 && p.longitude.abs() <= 180.0 && RADII.contains(&p.radius_m);
        self.saved.change(|l| {
            for p in from.iter().filter(ok) {
                l.retain(|x| x.id != p.id && x.name != p.name);
                l.push(p.clone());
            }
            l.truncate(MAX);
        })?;
        self.look(core, Instant::now());
        Ok(())
    }

    fn tell(&self, core: &Core) {
        self.changed.send_modify(|n| *n += 1);
        core.bus.send(To::Readers("places.list"), "places.changed", self.view());
        core.bus.send(To::System, "places.changed", json!({}));
    }
}

/// Where the car is, when it has said so lately.
fn located(core: &Core) -> Option<(f64, f64)> {
    let car = core.vehicle.snapshot();
    car.location.filter(|_| car.is_fresh(Instant::now()))
}

/// For the settings page. The usual ones are listed also when they are not set.
pub fn owner_view(core: &Core) -> Value {
    let all = core.places.all();
    let here = core.places.now.lock().unwrap().here.clone();
    let usual = USUAL_PLACES.iter().map(|(id, name)| ((*id).to_owned(), (*name).to_owned()));
    let own = all.iter().filter(|p| !USUAL_PLACES.iter().any(|(id, _)| *id == p.id)).map(|p| (p.id.clone(), p.name.clone()));
    let rows: Vec<Value> = usual
        .chain(own)
        .map(|(id, name)| {
            let p = all.iter().find(|p| p.id == id);
            json!({"id": id, "name": name, "set": p.is_some(), "here": here.get(&id), "radius_m": p.map(|p| p.radius_m), "wifi": p.is_some_and(|p| p.network.is_some()),
                "usual": USUAL_PLACES.iter().any(|(u, _)| *u == id)})
        })
        .collect();
    json!({"places": rows, "radii": RADII, "located": located(core).is_some()})
}

/// Keeps where the car is now. Without an id it is a new one.
pub async fn save_here(core: &Core, id: Option<&str>, name: &str) -> Result<(), String> {
    let (latitude, longitude) = located(core).ok_or("现在读不到车的位置，请稍后再试")?;
    let network = devices::current_network().await;
    let usual = id.and_then(|i| USUAL_PLACES.iter().find(|(u, _)| *u == i));
    let name = usual.map_or_else(|| name.trim().to_owned(), |(_, n)| (*n).to_owned());
    let known = id.and_then(|i| core.places.get(i));
    if usual.is_none() && known.is_none() && id.is_some() {
        return Err("这个地方已经移除了".into());
    }
    let name = known.as_ref().map_or(name, |p| p.name.clone());
    if !evpkg_spec::is_line(&name, 12) {
        return Err("名称应为 1 到 12 个字，英文字母算半个".into());
    }
    let p = Place {
        id: id.map_or_else(random_hex::<4>, str::to_owned),
        name,
        latitude,
        longitude,
        radius_m: known.map_or(RADII[1], |p| p.radius_m),
        network,
    };
    let done = core.places.saved.change(|l| {
        if l.iter().any(|x| x.id != p.id && x.name == p.name) {
            return Err("已经有一个同名的地方");
        }
        match l.iter().position(|x| x.id == p.id) {
            Some(i) => l[i] = p,
            None if l.len() < MAX => l.push(p),
            None => return Err("最多保存 200 个地方"),
        }
        Ok(())
    });
    done.map_err(|e| format!("没有保存：{e}"))??;
    core.places.look(core, Instant::now());
    Ok(())
}

pub fn set_radius(core: &Core, id: &str, radius_m: u32) -> Result<(), String> {
    if !RADII.contains(&radius_m) {
        return Err("没有这个范围".into());
    }
    core.places.saved.change(|l| l.iter_mut().filter(|p| p.id == id).for_each(|p| p.radius_m = radius_m)).map_err(|e| format!("没有保存：{e}"))?;
    core.places.look(core, Instant::now());
    Ok(())
}

pub fn remove(core: &Core, id: &str) -> Result<(), String> {
    core.places.saved.change(|l| l.retain(|p| p.id != id)).map_err(|e| format!("没有保存：{e}"))?;
    core.places.look(core, Instant::now());
    Ok(())
}

pub async fn run(core: std::sync::Arc<Core>) {
    let mut network_due = Instant::now();
    let mut tick = tokio::time::interval(LOOK_EVERY);
    let mut had = false;
    loop {
        tick.tick().await;
        // The settings page offers to save this place only while the car knows where it is.
        if had != located(&core).is_some() {
            had = !had;
            core.bus.send(To::System, "places.changed", json!({}));
        }
        if core.places.saved.read(Vec::is_empty) && core.places.now.lock().unwrap().here.is_empty() {
            continue;
        }
        let now = Instant::now();
        if now >= network_due {
            network_due = now + NETWORK_EVERY;
            let n = devices::current_network().await;
            core.places.now.lock().unwrap().network = n;
        }
        core.places.look(&core, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: (f64, f64) = (31.230_416, 121.473_701);

    fn home() -> Place {
        Place { id: "home".into(), name: "家".into(), latitude: HOME.0, longitude: HOME.1, radius_m: 200, network: Some("a".into()) }
    }

    /// So many metres north of home.
    fn signs(m: Option<f64>, network: Option<&str>) -> Signs {
        Signs { at: m.map(|m| (HOME.0 + m / 111_195.0, HOME.1)), network: network.map(str::to_owned) }
    }

    #[test]
    fn distances() {
        assert!((metres(HOME, (HOME.0 + 0.001, HOME.1)) - 111.2).abs() < 0.5);
        assert!((metres(HOME, (HOME.0, HOME.1 + 0.001)) - 95.1).abs() < 0.5);
        assert!(metres((0.0, 179.9995), (0.0, -179.9995)) < 120.0);
    }

    #[test]
    fn position_and_wifi_are_weighed_together() {
        let p = home();
        for (at, network, before, want) in [
            (Some(150.0), None, Some(false), Some(true)),
            (Some(250.0), None, Some(true), Some(true)),
            (Some(250.0), None, Some(false), Some(false)),
            (Some(250.0), None, None, Some(false)),
            (Some(400.0), None, Some(true), Some(false)),
            // In the garage the position is a little off, or there is none.
            (Some(400.0), Some("a"), Some(false), Some(true)),
            (None, Some("a"), Some(false), Some(true)),
            // A hotspot that travels along.
            (Some(5000.0), Some("a"), Some(true), Some(false)),
            (None, Some("b"), Some(true), None),
            (None, None, Some(true), None),
        ] {
            assert_eq!(is_there(&p, before, &signs(at, network)), want, "{at:?} {network:?} {before:?}");
        }
        assert_eq!(is_there(&Place { network: None, ..p }, None, &signs(None, None)), None, "no network is not the same network");
    }
}
