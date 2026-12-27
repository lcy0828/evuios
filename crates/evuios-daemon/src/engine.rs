//! Runs the rules that are on: notices what starts them, looks at their conditions and does their steps, one
//! after the other. A rule is never run twice at the same time.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use evpkg_spec::Manifest;
use evpkg_spec::automation::{Automation, Condition, Day, Does, OnError, To, When, World, all_hold, is_place};
use evpkg_spec::slots::{self, Slot, Source};
use evuios_api::rules::how_long;
use evuios_api::{CallRequest, Context};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::api::{self, Caller};
use crate::bus::{Missed, To as For};
use crate::clock::rfc3339;
use crate::core::Core;
use crate::state::Saved;
use crate::{automation, http, procs};

const HISTORY: usize = 200;
/// A rule that switches something its own trigger watches must not go round in circles all the time.
const MIN_GAP: Duration = Duration::from_secs(1);
/// So many events may wait for a rule that is still busy.
const MAX_WAITING: usize = 100;
/// Of results, for the steps after them. One run at most.
const MAX_KEPT: usize = 32 * 1024 * 1024;
/// How often we look whether something is due that nobody tells us about, such as the car having slept.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// Later than this it was missed.
const ON_TIME_S: u64 = 60;
/// One that takes longer is written down, for the case that EvuiOS is started anew before it is done.
const LONG: Duration = Duration::from_secs(60);

/// One time that a rule ran, for the owner and for the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    #[serde(skip)]
    no: u64,
    pub id: String,
    pub title: String,
    pub at: String,
    /// `None`: still at it.
    pub ok: Option<bool>,
    pub detail: String,
}

/// A rule that is on.
pub struct On {
    app_id: String,
    rule: Automation,
    print: String,
}

impl On {
    pub fn new(app_id: &str, rule: Automation) -> Arc<Self> {
        Arc::new(Self { app_id: app_id.into(), print: automation::fingerprint(&rule), rule })
    }

    fn key(&self) -> Key {
        (self.app_id.clone(), self.print.clone())
    }

    fn who(&self) -> Caller {
        Caller { app_id: self.app_id.clone(), ctx: Context::Automation, session: None }
    }

    fn is_still_on(&self, core: &Core) -> bool {
        !core.is_stopped() && core.apps.manifest(&self.app_id).is_some_and(|m| automation::active(core, &m).any(|r| r == self.rule))
    }
}

/// App and fingerprint: a rule that was changed is another one.
type Key = (String, String);

/// What has started a rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// The moment for it. It is over when the rule is still busy.
    Moment,
    /// Some value has changed. While the rule is busy only the newest counts.
    Change,
    /// Something has happened, and next time it is something else.
    Event,
    /// The app wants it now.
    App,
}

#[derive(Default)]
struct Live {
    busy: bool,
    began: Option<Duration>,
    waiting: VecDeque<(Value, By)>,
    /// Why it did not run the last time.
    why_not: String,
}

pub struct Automations {
    live: Mutex<BTreeMap<Key, Live>>,
    /// The newest first, and how many there have ever been.
    history: Mutex<(BTreeMap<String, VecDeque<Run>>, u64)>,
    /// Long ones that are not done yet, by app.
    unfinished: Saved<Vec<(String, Run)>>,
    news: Notify,
    ahead: AtomicU64,
}

impl Automations {
    pub fn open(path: PathBuf) -> Self {
        Self { live: Mutex::default(), history: Mutex::default(), unfinished: Saved::open(path), news: Notify::new(), ahead: AtomicU64::new(0) }
    }

    /// Some rule was changed, or switched on or off.
    pub fn look_again(&self) {
        self.news.notify_one();
    }

    /// Tests only: so much time has passed, as if the car had slept.
    pub fn pretend(&self, seconds: u64) {
        self.ahead.fetch_add(seconds, Relaxed);
        self.look_again();
    }

    pub fn history(&self, app_id: &str) -> Vec<Run> {
        self.history.lock().unwrap().0.get(app_id).map(|h| h.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn forget_app(&self, app_id: &str) {
        self.history.lock().unwrap().0.remove(app_id);
        self.live.lock().unwrap().retain(|(a, _), _| a != app_id);
        self.keep(|all| all.retain(|(a, _)| a != app_id));
        self.look_again();
    }

    fn keep(&self, f: impl Fn(&mut Vec<(String, Run)>)) {
        let differs = |all: &Vec<(String, Run)>| {
            let mut after = all.clone();
            f(&mut after);
            after != *all
        };
        if self.unfinished.read(differs) {
            let _ = self.unfinished.change(f);
        }
    }

    fn write_down(&self, app_id: &str, mut run: Run) -> u64 {
        let mut g = self.history.lock().unwrap();
        g.1 += 1;
        run.no = g.1;
        let h = g.0.entry(app_id.into()).or_default();
        h.push_front(run);
        h.truncate(HISTORY);
        g.1
    }

    /// Goes on writing about one of them. Nothing if it is not there any more.
    fn write_on(&self, app_id: &str, no: u64, f: impl FnOnce(&mut Run)) -> Option<Run> {
        let mut g = self.history.lock().unwrap();
        let run = g.0.get_mut(app_id)?.iter_mut().find(|r| r.no == no)?;
        f(run);
        Some(run.clone())
    }

    /// The next one for a rule that is done with the last, or it is not busy any more.
    fn next(&self, key: &Key) -> Option<(Value, By)> {
        let mut g = self.live.lock().unwrap();
        let l = g.get_mut(key)?;
        let next = l.waiting.pop_front();
        l.busy = next.is_some();
        next
    }
}

/// Counts the time the car has slept, and nobody can set it back.
fn since(core: &Core) -> Duration {
    procs::since_boot() + Duration::from_secs(core.automations.ahead.load(Relaxed))
}

fn clock(core: &Core) -> u64 {
    core.now() + core.automations.ahead.load(Relaxed)
}

/// `None`: nobody knows right now.
fn value(core: &Core, signal: &str) -> Option<Value> {
    let v = if is_place(signal) {
        core.places.value(signal)
    } else if signal.contains('/') {
        core.provided.value(signal)
    } else {
        core.vehicle.snapshot().signal(signal, Instant::now())
    };
    Some(v).filter(|v| !v.is_null())
}

/// What `{{now}}` stands for.
fn moment(core: &Core, part: &[&str]) -> Value {
    let now = clock(core);
    let t = core.clock.at(now);
    let (y, m, d) = t.date;
    let date = format!("{y:04}-{m:02}-{d:02}");
    let time = format!("{:02}:{:02}", t.minute / 60, t.minute % 60);
    match part {
        ["unix"] => now.into(),
        ["date"] => date.into(),
        ["time"] => time.into(),
        _ => {
            let off = t.ahead / 60;
            format!("{date}T{time}:{:02}{}{:02}:{:02}", t.second, if off < 0 { '-' } else { '+' }, off.abs() / 60, off.abs() % 60).into()
        }
    }
}

// ---------------------------------------------------------------- noticing

/// A trigger: its rule, and which one of it.
type Place = (Key, usize);

#[derive(Default)]
struct Watch {
    rules: Vec<Arc<On>>,
    /// The last value of each signal that anybody knew. Not being able to read it for a while is no change.
    known: BTreeMap<String, Value>,
    /// Since when it is what somebody waits for, and what it was then.
    held: BTreeMap<Place, (Duration, Value)>,
    /// When those are next that come again and again.
    every: BTreeMap<Place, Duration>,
    /// Up to when we have looked at the clock.
    seen: u64,
    features: Value,
}

impl Watch {
    fn triggers(&self) -> impl Iterator<Item = (&Arc<On>, Place, When<'_>)> {
        self.rules.iter().flat_map(|on| on.rule.starts().enumerate().map(move |(i, w)| (on, (on.key(), i), w)))
    }

    /// Which rules there are now.
    fn plan(&mut self, core: &Core) {
        let ids = if core.is_stopped() { Vec::new() } else { core.apps.ids() };
        let of = |id: &String| core.apps.manifest(id).map(|m| automation::active(core, &m).map(|r| On::new(id, r)).collect::<Vec<_>>());
        self.rules = ids.iter().filter_map(of).flatten().collect();
        let now = since(core);
        let (mut known, mut held, mut every) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        for (_, place, w) in self.triggers() {
            match w {
                When::Signal { name, .. } => {
                    known.extend(self.known.get(name).cloned().or_else(|| value(core, name)).map(|v| (name.to_owned(), v)));
                    held.extend(self.held.get(&place).cloned().map(|h| (place, h)));
                }
                When::Every { s } => {
                    let next = self.every.get(&place).copied().unwrap_or_else(|| now.saturating_add(Duration::from_secs(s)));
                    every.insert(place, next);
                }
                _ => {}
            }
        }
        (self.known, self.held, self.every) = (known, held, every);
        let there: BTreeSet<Key> = self.rules.iter().map(|on| on.key()).collect();
        core.automations.live.lock().unwrap().retain(|k, l| l.busy || there.contains(k));
    }

    /// A signal may have changed.
    fn signals(&mut self, core: &Arc<Core>) {
        let names: BTreeSet<String> = self.triggers().filter_map(|(_, _, w)| if let When::Signal { name, .. } = w { Some(name.to_owned()) } else { None }).collect();
        let mut moved = BTreeMap::new();
        for name in names {
            let Some(after) = value(core, &name) else { continue };
            if let Some(before) = self.known.insert(name.clone(), after.clone()).filter(|b| *b != after) {
                moved.insert(name, (before, after));
            }
        }
        if moved.is_empty() {
            return;
        }
        let (now, mut held) = (since(core), std::mem::take(&mut self.held));
        for (on, place, w) in self.triggers() {
            let When::Signal { name, to, for_s } = w else { continue };
            let Some((before, after)) = moved.get(name) else { continue };
            if held.get(&place).is_some_and(|(_, then)| !to.lasts(then, after)) {
                held.remove(&place);
            }
            match to.happens(before, after) {
                true if for_s > 0 => drop(held.insert(place, (now, after.clone()))),
                true => start(core, on, after.clone(), if to == To::Other { By::Change } else { By::Moment }),
                false => {}
            }
        }
        self.held = held;
    }

    /// Some time has passed.
    fn time(&mut self, core: &Arc<Core>) {
        let (now, clock) = (since(core), clock(core));
        let (mut held, mut every) = (std::mem::take(&mut self.held), std::mem::take(&mut self.every));
        for (on, place, w) in self.triggers() {
            match w {
                When::Signal { name, to, for_s } if held.get(&place).is_some_and(|(at, _)| at.saturating_add(Duration::from_secs(for_s)) <= now) => {
                    // If nobody knows it now, somebody will later on.
                    let Some(v) = value(core, name) else { continue };
                    if let Some((_, then)) = held.remove(&place).filter(|(_, then)| to.lasts(then, &v)) {
                        start(core, on, then, By::Moment);
                    }
                }
                When::Every { s } => {
                    if let Some(next) = every.get_mut(&place).filter(|next| **next <= now) {
                        // Those that were missed are made up for by this one.
                        *next = next.saturating_add(Duration::from_secs(((now - *next).as_secs() / s + 1).saturating_mul(s)));
                        start(core, on, Value::Null, By::Moment);
                    }
                }
                When::Daily { minute, days, catch_up_s } => {
                    if core.clock.last(minute, days, clock).is_some_and(|at| at > self.seen && clock - at <= ON_TIME_S.max(catch_up_s)) {
                        start(core, on, Value::Null, By::Moment);
                    }
                }
                _ => {}
            }
        }
        (self.held, self.every) = (held, every);
        // Set right by a little, the clock does not strike twice.
        self.seen = if self.seen.saturating_sub(clock) < 3600 { self.seen.max(clock) } else { clock };
    }

    /// How long there is nothing to do, as far as it is known now.
    fn rest(&self, core: &Core) -> Duration {
        let now = since(core);
        let held = self.triggers().filter_map(|(_, place, w)| match w {
            When::Signal { for_s, .. } => Some(self.held.get(&place)?.0.saturating_add(Duration::from_secs(for_s))),
            _ => None,
        });
        // What should have been already waits for something to become known.
        let left = |at: Duration| Some(at.saturating_sub(now)).filter(|d| !d.is_zero()).unwrap_or(MIN_GAP);
        held.chain(self.every.values().copied()).map(left).min().unwrap_or(LOOK_EVERY)
    }

    fn event(&self, core: &Arc<Core>, name: &str, to: Option<&For>, data: &Value) {
        for (on, ..) in self.triggers().filter(|(.., w)| *w == When::Event(name)) {
            let Some(m) = core.apps.manifest(&on.app_id) else { continue };
            let mine = match to {
                Some(For::Readers(method)) => api::may(core, &m, method, &Value::Null, &on.who()),
                Some(to) => to.is_for(&on.app_id, Context::Automation),
                None => true,
            };
            if mine {
                start(core, on, data.clone(), By::Event);
            }
        }
    }

    /// Nobody sends this one. Whoever wants to know compares.
    fn features(&mut self, core: &Arc<Core>) {
        const NAME: &str = "vehicle.availability.changed";
        if !self.triggers().any(|(.., w)| w == When::Event(NAME)) {
            self.features = Value::Null;
            return;
        }
        let now = core.features();
        if !self.features.is_null() && self.features != now {
            self.event(core, NAME, None, &now);
        }
        self.features = now;
    }
}

pub async fn run(core: Arc<Core>) {
    left_over(&core);
    let mut car = core.vehicle.watch();
    let mut provided = core.provided.watch();
    let mut places = core.places.watch();
    let mut bus = core.bus.listen();
    let mut look = tokio::time::interval(LOOK_EVERY);
    let mut w = Watch { seen: clock(&core), ..Watch::default() };
    w.plan(&core);
    loop {
        w.time(&core);
        tokio::select! {
            r = car.changed() => {
                if r.is_err() {
                    return;
                }
                car.borrow_and_update();
                w.signals(&core);
                w.features(&core);
            }
            Ok(()) = provided.changed() => w.signals(&core),
            Ok(()) = places.changed() => w.signals(&core),
            e = bus.recv() => match e {
                Ok(e) => w.event(&core, e.name, Some(&e.to), &e.data),
                Err(Missed) => tracing::warn!("rules have missed some events"),
            },
            () = core.automations.news.notified() => w.plan(&core),
            _ = look.tick() => {
                core.provided.sweep(&core);
                w.plan(&core);
            }
            () = tokio::time::sleep(w.rest(&core)) => {}
        }
    }
}

pub fn app_started(core: &Arc<Core>, app_id: &str) {
    let Some(m) = core.apps.manifest(app_id).filter(|_| !core.is_stopped()) else { return };
    for r in automation::active(core, &m).filter(|r| r.starts().any(|w| w == When::AppStart)) {
        start(core, &On::new(app_id, r), Value::Null, By::Moment);
    }
}

// ---------------------------------------------------------------- running

fn start(core: &Arc<Core>, on: &Arc<On>, brought: Value, by: By) {
    let why = begin(core, on, brought, by).err().unwrap_or_default();
    // Whoever has written the rule can see in the log why nothing came of it. The speed changes all the time, so
    // the same reason is not repeated.
    let before = std::mem::replace(&mut core.automations.live.lock().unwrap().entry(on.key()).or_default().why_not, why.clone());
    if !why.is_empty() && why != before {
        core.logs.add(&on.app_id, "system", "debug", &format!("自动化“{}”没有执行：{why}", on.rule.id));
    }
}

/// `Err`: why it does not run. If it is busy it does so later, and looks at its conditions then.
pub fn begin(core: &Arc<Core>, on: &Arc<On>, brought: Value, by: By) -> Result<(), String> {
    let key = on.key();
    let (busy, ago) = {
        let g = core.automations.live.lock().unwrap();
        let l = g.get(&key);
        (l.is_some_and(|l| l.busy), l.and_then(|l| l.began).map(|t| since(core).saturating_sub(t)))
    };
    if by != By::App && ago.is_some_and(|t| t.as_secs() < on.rule.cooldown_s) {
        return Err(format!("{}内最多一次", how_long(on.rule.cooldown_s)));
    }
    if by == By::Moment && (busy || ago.is_some_and(|t| t < MIN_GAP)) {
        return Err("上一次还没有做完".into());
    }
    if !busy {
        fits(core, on, &brought)?;
    }
    let mut g = core.automations.live.lock().unwrap();
    let l = g.entry(key).or_default();
    if by == By::Change {
        l.waiting.retain(|(_, b)| *b != By::Change);
    }
    l.waiting.push_back((brought, by));
    if l.waiting.len() > MAX_WAITING {
        l.waiting.pop_front();
        core.logs.once(&on.app_id, "warn", &format!("自动化“{}”忙不过来：等着执行的超过 {MAX_WAITING} 次，最早的已经丢掉", on.rule.id));
    }
    if !std::mem::replace(&mut l.busy, true) {
        tokio::spawn(work(core.clone(), on.clone()));
    }
    Ok(())
}

/// Its conditions hold.
fn fits(core: &Core, on: &On, brought: &Value) -> Result<(), String> {
    let m = core.apps.manifest(&on.app_id).ok_or("应用没有安装")?;
    match all_hold(&on.rule.conditions, &Here { core, m: &m, brought, done: &BTreeMap::new() }) {
        Some(true) => Ok(()),
        Some(false) => Err("它的条件现在不满足".into()),
        None => Err("它有条件现在没法判断，例如读不到车辆状态".into()),
    }
}

/// Until nothing waits for this rule any more.
async fn work(core: Arc<Core>, on: Arc<On>) {
    let (a, key) = (&core.automations, on.key());
    let began = || a.live.lock().unwrap().get(&key).and_then(|l| l.began);
    let mut looked = true;
    loop {
        let (soon, some) = (began().map(|t| t + MIN_GAP), a.live.lock().unwrap().get(&key).is_some_and(|l| !l.waiting.is_empty()));
        if let Some(left) = soon.and_then(|t| t.checked_sub(since(&core))).filter(|_| some) {
            tokio::time::sleep(left).await;
        }
        let Some((brought, by)) = a.next(&key) else { return };
        // The first has been looked at before.
        let first = std::mem::take(&mut looked);
        let resting = by != By::App && began().is_some_and(|t| since(&core).saturating_sub(t).as_secs() < on.rule.cooldown_s);
        if !on.is_still_on(&core) || !first && (resting || fits(&core, &on, &brought).is_err()) {
            continue;
        }
        if let Some(l) = a.live.lock().unwrap().get_mut(&key) {
            l.began = Some(since(&core));
        }
        once(&core, &on, &brought).await;
    }
}

fn tell(core: &Core, app_id: &str, run: Option<Run>) {
    if let Some(run) = run {
        core.bus.send(For::App(app_id.into()), "automation.changed", json!(run));
    }
}

async fn once(core: &Arc<Core>, on: &Arc<On>, brought: &Value) {
    let (a, app_id, began) = (&core.automations, on.app_id.as_str(), since(core));
    let run = Run { no: 0, id: on.rule.id.clone(), title: on.rule.title.clone(), at: rfc3339(core.now()), ok: None, detail: "正在执行".into() };
    let no = a.write_down(app_id, run.clone());
    tell(core, app_id, Some(run));
    let mut long = false;
    let r = {
        let mut steps = pin!(steps(core, on, brought, no));
        let mut look = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                r = &mut steps => break r,
                _ = look.tick() => {
                    if !on.is_still_on(core) {
                        break Err("做到一半时停用了，后面的没有做".into());
                    }
                    // Step by step, so that it can be said afterwards what was going on.
                    if since(core) - began > LONG && let Some(run) = a.write_on(app_id, no, |_| {}) {
                        long = true;
                        a.keep(|all| match all.iter_mut().find(|(app, r)| app == app_id && r.id == run.id) {
                            Some((_, before)) => before.clone_from(&run),
                            None => all.push((app_id.into(), run.clone())),
                        });
                    }
                }
            }
        }
    };
    if long {
        a.keep(|all| all.retain(|(app, r)| app != app_id || r.id != on.rule.id));
    }
    if let Err(why) = &r {
        core.logs.add(app_id, "system", "warn", &format!("自动化“{}”没有做完：{why}", on.rule.id));
    }
    let ok = r.is_ok();
    tell(core, app_id, a.write_on(app_id, no, |run| (run.ok, run.detail) = (Some(ok), r.unwrap_or_else(|why| why))));
}

/// What was still going on when EvuiOS ended. Nobody knows how far it got, so it is not done again.
fn left_over(core: &Core) {
    let a = &core.automations;
    for (app_id, run) in a.unfinished.get() {
        if core.apps.manifest(&app_id).is_some() {
            let detail = format!("做到一半时 EvuiOS 重新启动了，后面的没有做，也不会再做。当时在做：{}", run.detail);
            a.write_down(&app_id, Run { ok: Some(false), detail, ..run });
        }
    }
    a.keep(Vec::clear);
}

/// What a rule can look at while it runs.
struct Here<'a> {
    core: &'a Core,
    m: &'a Manifest,
    /// Came with what has started it.
    brought: &'a Value,
    /// Came from the steps before.
    done: &'a BTreeMap<String, Value>,
}

impl Here<'_> {
    /// `hands_on`: it does not stay with us.
    fn look(&self, s: &Slot<'_>, hands_on: bool) -> Result<Value, String> {
        let within = |v: &Value| slots::inside(v, &s.path).cloned().unwrap_or_default();
        Ok(match s.source {
            Source::Signal(n) if hands_on && !automation::may_hand_on(self.core, self.m, n) => return Err(format!("现在不允许它把 {n} 交出去")),
            Source::Signal(n) => self.signal(n).unwrap_or_default(),
            Source::Setting(k) => self.setting(k).unwrap_or_default(),
            Source::Trigger => within(self.brought),
            Source::Step(n) => self.done.get(n).map(within).unwrap_or_default(),
            Source::Now => moment(self.core, &s.path),
            Source::Nothing => Value::Null,
        })
    }
}

impl World for Here<'_> {
    fn signal(&self, name: &str) -> Option<Value> {
        value(self.core, name).filter(|_| automation::may_look(self.core, self.m, name))
    }
    fn setting(&self, key: &str) -> Option<Value> {
        self.core.settings.read(|s| s.values_for(self.m)).remove(key)
    }
    fn filled(&self, v: &Value) -> Option<Value> {
        slots::fill(v, MAX_KEPT, &mut |s| self.look(s, false)).ok()
    }
    fn clock(&self) -> (u32, Day) {
        let t = self.core.clock.at(clock(self.core));
        (t.minute, t.day)
    }
}

/// `Ok`: what to say about it. `Err`: which step has failed, and why.
async fn steps(core: &Arc<Core>, on: &On, brought: &Value, no: u64) -> Result<String, String> {
    let (r, mut done, mut room) = (&on.rule, BTreeMap::new(), MAX_KEPT);
    let (mut did, mut failed) = (0, Vec::new());
    for (i, s) in r.steps.iter().enumerate() {
        let m = core.apps.manifest(&on.app_id).ok_or("应用已经卸载")?;
        let here = Here { core, m: &m, brought, done: &done };
        if all_hold(&s.conditions, &here) != Some(true) {
            continue;
        }
        did += 1;
        let what = automation::describe_step(core, &m, r, i);
        core.automations.write_on(&on.app_id, no, |run| run.detail.clone_from(&what));
        let (brings, why) = match s.kind()? {
            Does::Call(call, p) => match slots::fill(p, http::MAX_BODY, &mut |s| here.look(s, true)) {
                Err(why) => (None, Some(why)),
                Ok(params) => call_out(core, on, call, params).await,
            },
            Does::Wait(s) => {
                wait(core, s).await;
                (None, None)
            }
            Does::WaitUntil(list, most) => (None, wait_until(&here, list, most).await.err()),
        };
        let mut why = why;
        if let Some((name, v)) = s.name.as_ref().zip(brings) {
            let v = understood(v, |part| r.gaps().iter().any(|g| g.source == Source::Step(name) && g.path.first().is_none_or(|p| *p == part)));
            match room.checked_sub(slots::size(&v)) {
                Some(left) => {
                    room = left;
                    done.insert(name.clone(), v);
                }
                None => why = Some("得到的内容太大，没法留给后面的步骤用".into()),
            }
        }
        if let Some(why) = why {
            let which = if r.steps.len() > 1 { format!("第 {} 步没做成。", i + 1) } else { String::new() };
            let said = format!("{which}{what}：{why}");
            if s.on_error == OnError::Stop {
                return Err(said);
            }
            failed.push(said);
        }
    }
    Ok(match (did, &failed[..]) {
        (0, _) => "每一步的条件都不满足，什么也没做".into(),
        (_, []) => "已执行".into(),
        (_, failed) => format!("做完了，但是{}", failed.join("；")),
    })
}

/// What came of it, and what is wrong with that.
async fn call_out(core: &Arc<Core>, on: &On, call: &str, params: Value) -> (Option<Value>, Option<String>) {
    let req = CallRequest { id: String::new(), seq: None, method: call.into(), params };
    match api::call(core, &on.who(), req).await {
        Err(e) => (Some(json!({"error": e})), Some(e.message)),
        Ok(v) => {
            let why = match call {
                "net.fetch" | "devices.fetch" => v["status"].as_u64().filter(|s| *s >= 400).map(|s| format!("对方回答了错误 {s}")),
                "root.run" => v["code"].as_i64().filter(|c| *c != 0).map(|c| format!("命令的退出码是 {c}")),
                _ => None,
            };
            (Some(v), why)
        }
    }
}

/// An answer from elsewhere also as text, and as what that text means. What no step looks at is left out.
fn understood(mut v: Value, looks_at: impl Fn(&str) -> bool) -> Value {
    if v["status"].is_null() || !v["body_base64"].is_string() {
        return v;
    }
    let body = STANDARD.decode(v["body_base64"].as_str().unwrap_or_default()).unwrap_or_default();
    if !looks_at("body_base64") {
        v["body_base64"] = Value::Null;
    }
    if looks_at("text") {
        v["text"] = String::from_utf8_lossy(&body).into();
    }
    if looks_at("json") {
        v["json"] = serde_json::from_slice(&body).unwrap_or_default();
    }
    v
}

async fn wait(core: &Core, s: u64) {
    let end = since(core).saturating_add(Duration::from_secs(s));
    while let Some(left) = end.checked_sub(since(core)).filter(|d| !d.is_zero()) {
        // Sleeping does not count the time that the car sleeps.
        tokio::time::sleep(left.min(Duration::from_secs(1))).await;
    }
}

async fn wait_until(here: &Here<'_>, list: &[Condition], most: u64) -> Result<(), String> {
    let end = since(here.core).saturating_add(Duration::from_secs(most));
    while all_hold(list, here) != Some(true) {
        if since(here.core) >= end {
            return Err(format!("等了 {}，还是没有", how_long(most)));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}
