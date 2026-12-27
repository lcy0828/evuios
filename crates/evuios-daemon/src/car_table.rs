//! Keeps the description of the car's software current, for whoever reads the car: the plugin inside its
//! interface has a file that only root can write and picks its car from there. In it is the newest table
//! with the official signature, or that of a module. An app with a module may change anything in the car
//! once the owner has agreed, and this is one more thing that it changes: it comes and goes with the module.
//!
//! The car reads the file when its screen starts, and EvuiOS may only come after that. So the file stays
//! as it is when EvuiOS ends, or a car that only a module knows would never be known in time.

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use evpkg_spec::{Cap, CarModel, CarTable, Grant, Manifest};
use evuios_vehicle::bus;
use evuios_vehicle::table::builtin;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::core::Core;
use crate::{module, notices, system, updates};

/// Tables of modules have numbers from here on, see [`number`].
const OF_MODULES: u32 = 1 << 31;

/// What is in the file.
#[derive(Clone)]
struct InUse {
    table: CarTable,
    /// The app whose module has brought it.
    from: Option<String>,
}

pub struct Current {
    now: Mutex<InUse>,
    /// EvuiOS ends, and with it all modules.
    ending: AtomicBool,
}

impl Default for Current {
    fn default() -> Self {
        Self { now: Mutex::new(InUse { table: builtin().clone(), from: None }), ending: AtomicBool::default() }
    }
}

impl Current {
    fn table<T>(&self, f: impl FnOnce(&CarTable) -> T) -> T {
        f(&self.now.lock().unwrap().table)
    }

    /// From now on the end of a module does not count.
    pub fn stay(&self) {
        self.ending.store(true, Relaxed);
    }

    pub fn is_from(&self, app_id: &str) -> bool {
        self.now.lock().unwrap().from.as_deref() == Some(app_id)
    }
}

/// The plugin leaves out a table with which the car's screen has crashed twice, and goes by its number.
/// So each has its own, whatever it says about itself, and every other one gets a chance. They are above
/// all official ones, because the plugin takes the highest.
fn number(t: &CarTable) -> u32 {
    let digest = Sha256::digest(CarTable { version: 1, ..t.clone() }.lines());
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) | OF_MODULES
}

/// The table in the package of an app that has one in its module.
pub fn brought_by(core: &Core, m: &Manifest) -> Option<Result<CarTable, String>> {
    let file = core.apps.dir(&m.app_id)?.join(m.module.as_ref()?.car_table.as_ref()?);
    Some(CarTable::read(&file).map(|t| CarTable { version: number(&t), ..t }))
}

/// Of the modules that are on, the one that has come last. After EvuiOS has started it takes a while
/// until they are, and until then the one whose table is there already stays.
fn of_modules(core: &Core, there: &str, news: News) -> Option<InUse> {
    let ending = core.car_table.ending.load(Relaxed);
    let each = core.apps.ids().into_iter().filter_map(|id| {
        let table = brought_by(core, &core.apps.manifest(&id)?)?.ok()?;
        let (may, grant) = (core.may_run_behind(&id), core.grant(&id, Cap::Root));
        let (settled, gone) = (news == News::Settled(&id), news == News::Gone(&id));
        let is_awaited = || may && !settled && !gone && core.modules.is_undecided(&id);
        let turn = match module::turn(core, &id).filter(|_| !gone) {
            Some(turn) if may && matches!(grant, Grant::Always | Grant::EveryTime) => turn,
            _ if grant == Grant::Always && (ending || is_awaited()) && table.lines() == there => u64::MAX,
            _ => return None,
        };
        Some((turn, InUse { table, from: Some(id) }))
    });
    each.max_by_key(|(turn, _)| *turn).map(|(_, x)| x)
}

fn official(core: &Core) -> InUse {
    let newer = core.sources.car_table().filter(|t| t.version > builtin().version);
    InUse { table: newer.unwrap_or_else(|| builtin().clone()), from: None }
}

/// What has just become of a module.
#[derive(Clone, Copy, PartialEq)]
enum News<'a> {
    None,
    Settled(&'a str),
    Gone(&'a str),
}

/// After every look at the software sources, and once at the start.
pub fn refresh(core: &Core) {
    renew(core, News::None);
}

/// The files of a module are there, or it is clear that they will not be. Nobody has heard of it yet, so
/// that they find this done.
pub fn settled(core: &Core, app_id: &str) {
    renew(core, News::Settled(app_id));
}

/// The files of a module are gone, and what else it has done to the car is about to be undone.
pub fn gone(core: &Core, app_id: &str) {
    renew(core, News::Gone(app_id));
}

fn renew(core: &Core, news: News) {
    let mut now = core.car_table.now.lock().unwrap();
    let file = core.cfg.store_root.join("car-table");
    let before = std::fs::read_to_string(&file).unwrap_or_default();
    let next = of_modules(core, &before, news).unwrap_or_else(|| official(core));
    let text = next.table.lines();
    if before == text {
        *now = next;
        return;
    }
    let done = evuios_store::write_durable(&file, text.as_bytes()).and_then(|()| std::fs::set_permissions(&file, PermissionsExt::from_mode(0o644)));
    if let Err(e) = done {
        tracing::warn!(%e, "car table not saved");
        return;
    }
    let was_of_module = before.split_whitespace().nth(2).and_then(|n| n.parse().ok()).is_some_and(|n: u32| n >= OF_MODULES);
    if next.from.is_none() && !was_of_module && next.table.version != builtin().version {
        core.audit("evuios", None, "system", &format!("车辆对照表更新到第 {} 版", next.table.version));
    }
    let newly = updates::firmware(core).filter(|f| next.table.knows(f) && !builtin().knows(f) && !before.lines().any(|l| l.strip_prefix("firmware ") == Some(f)));
    *now = next;
    drop(now);
    core.vehicle.table_changed();
    if let Some(f) = newly {
        // The plugin looks at the file once, and the system bus is asked anew at once.
        let later = if by_plugin(core) { "。车窗、备箱等功能在车机下次重新启动后可用" } else { "" };
        let text = format!("已适配车机系统 {f}{later}");
        notices::show(core, "evuios", "car-table", &text, "info");
    }
}

/// `None` when the car's version cannot be read.
fn fits(core: &Core) -> Option<bool> {
    updates::firmware(core).map(|f| core.car_table.table(|t| t.knows(&f)))
}

/// Nobody will ever tell what this car does: the plugin does not know it, and its own system does not say.
pub fn unknown_car(core: &Core) -> bool {
    fits(core) == Some(false) && !bus::is_there(&core.cfg.system_root)
}

/// Whether what is known about the car comes from the plugin inside its interface.
fn by_plugin(core: &Core) -> bool {
    core.vehicle.hello().map_or(!bus::is_there(&core.cfg.system_root), |h| h.source != "bus")
}

/// What is known about this car. A version nobody has looked at yet is taken for the last one in the table:
/// signals keep their names from one to the next, and each is looked for before it is used.
pub fn this_car(core: &Core) -> (u32, CarModel) {
    let version = updates::firmware(core);
    core.car_table.table(|t| {
        let known = version.and_then(|f| t.cars.iter().find(|c| c.firmware.contains(&f)));
        (t.version, known.or(t.cars.last()).expect("a table has at least one").clone())
    })
}

/// Once per kind of trouble, after the plugin has said which table it uses.
pub fn heard(core: &Arc<Core>, told: &mut bool) {
    let given_up = core.vehicle.hello().is_some_and(|h| h.source == "fallback");
    if given_up && !*told && !give_up(core) {
        core.audit("evuios", None, "system", "更新的车辆对照表让车机界面反复重启，已停用");
        notices::show(core, "evuios", "car-table", "更新的车辆对照表让车机界面反复重启，已改用自带的那份", "warning");
    }
    *told = given_up;
}

/// The car's screen does not last with what is in the file. If a module has brought it, that app stays
/// off until the owner wants to try again. Answers whether there was one.
pub fn give_up(core: &Arc<Core>) -> bool {
    let Some(id) = core.car_table.now.lock().unwrap().from.clone() else { return false };
    // Two look after the screen, and one of them is enough.
    if core.settings.change(|s| s.background_off.insert(id.clone())).unwrap_or(true) {
        let why = "它带的车辆对照表让车机界面反复重启，已停用";
        core.logs.add(&id, "system", "error", why);
        core.audit(&id, Some(Cap::Root), "system", why);
        notices::show(core, &id, "module", &format!("{why}。更新以后想再试，在设置里打开它的“允许在后台运行”"), "warning");
        let core = core.clone();
        tokio::spawn(async move { system::start_anew(&core, &id).await });
    }
    true
}

/// Where windows go on this car's screen. From the plugin, or from the car's version when it is not there.
pub fn frame(core: &Core) -> [u32; 4] {
    let said = core.vehicle.hello().and_then(|h| h.frame).filter(|[_, _, w, h]| *w >= 320 && *h >= 320);
    said.unwrap_or_else(|| this_car(core).1.frame)
}

pub fn view(core: &Core) -> Value {
    let InUse { table, from } = core.car_table.now.lock().unwrap().clone();
    let hello = core.vehicle.hello();
    let missing: Vec<&str> = hello.iter().flat_map(|h| evuios_api::BODY_ACTIONS.iter().filter(|a| !h.actions.iter().any(|x| x == a.name))).map(|a| a.wants_zh).collect();
    let source = hello.as_ref().map(|h| match h.source.as_str() {
        "bus" if h.table > builtin().version => "update",
        "bus" => "builtin",
        s => s,
    });
    json!({"version": hello.as_ref().map_or(table.version, |h| h.table), "from": from.map(|id| core.app_name(&id)), "source": source,
        "basic": core.basic_mode, "fits": fits(core), "missing_actions": missing, "plugin": by_plugin(core)})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_other_table_has_another_number() {
        let own = builtin().clone();
        let renamed = |version: u32| {
            let mut t = CarTable { version, ..own.clone() };
            t.cars[0].acts.insert("open_frunk".into(), evpkg_spec::Act { write: ["GUI_renamed".into(), "Open".into()], done: None });
            t
        };
        assert_eq!(number(&renamed(1)), number(&renamed(2)), "what it says about itself does not make it another one");
        assert_ne!(number(&renamed(1)), number(&own));
        assert!([number(&own), number(&renamed(1))].iter().all(|n| *n > builtin().version && *n >= OF_MODULES));
    }
}
