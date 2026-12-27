//! Keeps each app's `plugin.wasm` running in a process of its own and passes messages both ways.
//!
//! What a plugin receives: `{"type":"start"}`, `{"type":"event","name","data"}` and
//! `{"type":"reply","id","ok","result"|"error"}`. What it sends is an ordinary call and goes through
//! the same checks as one from a page.

use std::collections::{BTreeMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};

use base64::Engine as _;
use evpkg_spec::Manifest;
use evuios_api::{ApiError, CallRequest, Context, ErrorCode, reply};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

use crate::api::{self, Caller};
use crate::bus::{Missed, To};
use crate::core::Core;
use crate::{notices, procs};

const MB: usize = 1024 * 1024;
/// So long without a sign of life. Whoever has a lot to do can write into the log meanwhile.
const HANG: Duration = Duration::from_secs(60);
const GIVE_UP: (usize, Duration) = (3, Duration::from_secs(600));
const VEHICLE_EVERY: Duration = Duration::from_millis(250);
/// Timers count the time the car sleeps, and nothing wakes us when it is over.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// Calls without an answer, and answers the plugin has not taken. Only one that goes round in circles gets there.
const MAX_OPEN: usize = 10_000;
/// What those calls bring along, altogether.
const MAX_ASKED: usize = 128 * MB;
/// What has the contents of something in memory, or a connection of its own. The rest waits for its turn.
const AT_ONCE: usize = 64;
/// Events for a plugin that is behind: how many, and how large altogether.
const MAX_EVENTS: (usize, usize) = (10_000, 64 * MB);
/// Its connections are not read any further as long as so much is waiting.
const BEHIND: (usize, usize) = (32, 32 * MB);
/// No process of ours writes longer lines, see [`evuios_plugin_host::MAX_MESSAGE`].
const MAX_LINE: usize = 3 * evuios_plugin_host::MAX_MESSAGE;

const MAX_TIMERS: usize = 1000;
const TIMER_S: std::ops::RangeInclusive<f64> = 0.05..=366.0 * 86_400.0;

struct Timer {
    /// By the clock that goes on while the car sleeps.
    next: Duration,
    every: Option<Duration>,
}

type Timers = BTreeMap<String, Timer>;

struct Entry {
    stop: watch::Sender<bool>,
    done: watch::Receiver<bool>,
    running: bool,
    pid: Option<i32>,
    sandbox: String,
    reason: Option<String>,
    timers: Timers,
    /// What its open connections bring goes in here, see [`event`].
    wires: Option<mpsc::Sender<String>>,
}

pub struct Plugins {
    all: Mutex<BTreeMap<String, Entry>>,
    strict: tokio::sync::OnceCell<bool>,
    patience: Mutex<Duration>,
}

impl Default for Plugins {
    fn default() -> Self {
        Self { all: Mutex::default(), strict: tokio::sync::OnceCell::new(), patience: Mutex::new(HANG) }
    }
}

impl Plugins {
    /// `None` until the first plugin has started.
    pub fn strict(&self) -> Option<bool> {
        self.strict.get().copied()
    }

    pub fn view(&self, app_id: &str) -> Value {
        match self.all.lock().unwrap().get(app_id) {
            Some(e) => json!({"running": e.running, "reason": e.reason, "sandbox": e.sandbox}),
            None => json!({"running": false, "reason": null, "sandbox": ""}),
        }
    }

    pub fn processes(&self) -> Vec<(String, i32)> {
        self.all.lock().unwrap().iter().filter_map(|(id, e)| Some((id.clone(), e.pid.filter(|_| e.running)?))).collect()
    }

    /// Why it does not run, if somebody else knows better.
    pub fn explain(&self, app_id: &str, why: &str) {
        self.with(app_id, |e| e.reason = Some(why.into()));
    }

    /// For tests: how long a plugin may be silent, for those that are started from now on.
    pub fn wait_no_longer_than(&self, t: Duration) {
        *self.patience.lock().unwrap() = t;
    }

    fn with<R>(&self, app_id: &str, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        self.all.lock().unwrap().get_mut(app_id).map(f)
    }

    pub fn wires(&self, app_id: &str) -> Option<mpsc::Sender<String>> {
        self.with(app_id, |e| e.wires.clone()).flatten()
    }
}

/// Names of those that are due. After a long pause each fires once, not once per missed round, and then goes
/// on in the same beat as before.
fn due(timers: &mut Timers, now: Duration) -> Vec<String> {
    let due: Vec<String> = timers.iter().filter(|(_, t)| t.next <= now).map(|(k, _)| k.clone()).collect();
    for k in &due {
        match timers.get_mut(k).and_then(|t| t.every.map(|d| (t, d))) {
            Some((t, every)) => {
                let late = (now - t.next).as_nanos() % every.as_nanos();
                t.next = now + every - Duration::from_nanos(late as u64);
            }
            None => drop(timers.remove(k)),
        }
    }
    due
}

pub fn timer(core: &Core, app_id: &str, method: &str, p: Value) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    struct P {
        id: String,
        #[serde(default)]
        after_s: Option<f64>,
        #[serde(default)]
        every_s: Option<f64>,
    }
    let P { id, after_s, every_s } = api::params(p)?;
    if id.is_empty() || id.len() > 64 {
        return Err(ApiError::invalid("id 应为 1 到 64 个字符"));
    }
    let r = core.plugins.with(app_id, |e| {
        if method == "timer.cancel" {
            e.timers.remove(&id);
            return Ok(json!({}));
        }
        let first = after_s.or(every_s).ok_or_else(|| ApiError::invalid("需要 after_s 或 every_s"))?;
        if [after_s, every_s].into_iter().flatten().any(|s| !TIMER_S.contains(&s)) {
            return Err(ApiError::invalid("定时器最短 0.05 秒，最长 366 天"));
        }
        if !e.timers.contains_key(&id) && e.timers.len() >= MAX_TIMERS {
            return Err(ApiError::new(ErrorCode::QuotaExceeded, format!("最多 {MAX_TIMERS} 个定时器")));
        }
        e.timers.insert(id, Timer { next: procs::since_boot() + Duration::from_secs_f64(first), every: every_s.map(Duration::from_secs_f64) });
        Ok(json!({}))
    });
    r.unwrap_or_else(|| Err(ErrorCode::NotSupported.into()))
}

pub fn start(core: &Arc<Core>, app_id: &str) {
    let Some(m) = core.apps.manifest(app_id).filter(|m| m.plugin.is_some() && core.may_run_behind(app_id)) else { return };
    let (stop, mut stopped) = watch::channel(false);
    let (done_tx, done) = watch::channel(false);
    {
        let mut g = core.plugins.all.lock().unwrap();
        if g.get(app_id).is_some_and(|e| !*e.done.borrow()) {
            return;
        }
        g.insert(app_id.into(), Entry { stop, done, running: false, pid: None, sandbox: String::new(), reason: None, timers: Timers::new(), wires: None });
    }
    let core = core.clone();
    tokio::spawn(async move {
        let reason = supervise(&core, &m, &mut stopped).await;
        core.plugins.with(&m.app_id, |e| (e.running, e.reason) = (false, Some(reason)));
        core.provided.forget_app(&core, &m.app_id);
        let _ = done_tx.send(true);
        core.bus.send(To::System, "state.changed", json!({}));
    });
}

pub async fn stop(core: &Core, app_id: &str) {
    let Some(mut done) = core.plugins.with(app_id, |e| {
        let _ = e.stop.send(true);
        e.done.clone()
    }) else {
        return;
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), done.wait_for(|d| *d)).await;
}

async fn supervise(core: &Arc<Core>, m: &Manifest, stop: &mut watch::Receiver<bool>) -> String {
    let mut failures: Vec<Instant> = Vec::new();
    loop {
        let why = tokio::select! {
            w = run_once(core, m) => w,
            () = async { let _ = stop.wait_for(|s| *s).await; } => return "已停止".into(),
        };
        core.plugins.with(&m.app_id, |e| e.running = false);
        core.logs.add(&m.app_id, "plugin", "error", &why);
        failures.retain(|t| t.elapsed() < GIVE_UP.1);
        failures.push(Instant::now());
        if failures.len() >= GIVE_UP.0 {
            notices::show(core, &m.app_id, "plugin-stopped", "后台功能连续出错，已停用。可以在设置里重新打开", "warning");
            return why;
        }
        let wait = Duration::from_secs(if failures.len() == 1 { 2 } else { 5 });
        if tokio::time::timeout(wait, stop.wait_for(|s| *s)).await.is_ok() {
            return "已停止".into();
        }
    }
}

fn spawn(core: &Core) -> std::io::Result<Child> {
    let mut c = Command::new(&core.cfg.plugin_host);
    c.args(["--role", "plugin-host"]).env_clear().current_dir("/");
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    // SAFETY: made for this moment between fork and exec.
    unsafe {
        c.pre_exec(|| {
            procs::usual_files();
            procs::give_way(procs::Rank::Plugin);
            Ok(())
        });
    }
    c.spawn()
}

/// Whether plugins can run with every limit. A kernel that treats it differently would
/// end every plugin right at its start, so this is tried once with one of our own.
async fn strict_works(core: &Core) -> bool {
    *core.plugins.strict.get_or_init(|| async {
        let ok = tokio::time::timeout(Duration::from_secs(10), try_strict(core)).await.unwrap_or(false);
        if !ok {
            tracing::warn!("plugins run without the system call filter and address space limit: this kernel does not support them");
        }
        ok
    }).await
}

async fn try_strict(core: &Core) -> bool {
    let Ok(mut child) = spawn(core) else { return false };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else { return false };
    let init = json!({"init": {"wasm": base64::engine::general_purpose::STANDARD.encode(evuios_plugin_host::SELF_TEST), "memory_mb": 16}});
    if stdin.write_all(format!("{init}\n{}\n", json!({"deliver": {"type": "start"}})).as_bytes()).await.is_err() {
        return false;
    }
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(l)) = lines.next_line().await {
        if serde_json::from_str::<Value>(&l).is_ok_and(|v| v["done"] == true) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------- what waits for a plugin

/// Something that happened, as the process of the plugin reads it.
pub fn event(name: &str, data: &Value) -> String {
    format!("{{\"deliver\":{{\"type\":\"event\",\"name\":{},\"data\":{data}}}}}\n", json!(name))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Reply,
    /// The state of the car. Only the newest counts.
    Reading,
    /// Nobody asks which are due as long as one of them waits.
    Timer,
    /// Anything else that must not get lost.
    Must,
    /// Anything that has happened.
    Event,
}

struct Item {
    kind: Kind,
    line: String,
    /// For the contents of something, which are gone from memory when the plugin has them.
    _slot: Option<OwnedSemaphorePermit>,
}

#[derive(Default)]
struct Inbox {
    waiting: VecDeque<Item>,
    bytes: usize,
    /// How many plain events there are, and how large altogether.
    events: (usize, usize),
    left_out: usize,
}

impl Inbox {
    fn put(&mut self, kind: Kind, line: String, slot: Option<OwnedSemaphorePermit>) {
        self.bytes += line.len();
        if kind == Kind::Reading
            && let Some(old) = self.waiting.iter_mut().find(|i| i.kind == kind)
        {
            self.bytes -= std::mem::replace(&mut old.line, line).len();
            return;
        }
        if kind == Kind::Event {
            self.events = (self.events.0 + 1, self.events.1 + line.len());
        }
        self.waiting.push_back(Item { kind, line, _slot: slot });
        while (self.events.0 > MAX_EVENTS.0 || self.events.1 > MAX_EVENTS.1)
            && let Some(oldest) = self.waiting.iter().position(|i| i.kind == Kind::Event)
        {
            let gone = self.waiting.remove(oldest);
            self.count_out(gone.as_ref());
            self.left_out += 1;
        }
    }

    fn count_out(&mut self, i: Option<&Item>) {
        let Some(i) = i else { return };
        self.bytes -= i.line.len();
        if i.kind == Kind::Event {
            self.events = (self.events.0 - 1, self.events.1 - i.line.len());
        }
    }

    fn take(&mut self) -> Option<Item> {
        let next = self.waiting.pop_front();
        self.count_out(next.as_ref());
        next
    }

    fn has(&self, kind: Kind) -> bool {
        self.waiting.iter().any(|i| i.kind == kind)
    }

    fn is_behind(&self) -> bool {
        self.waiting.len() >= BEHIND.0 || self.bytes >= BEHIND.1
    }
}

// ---------------------------------------------------------------- what it asks for

struct Answer {
    line: String,
    /// How long the call was.
    asked: usize,
    slot: Option<OwnedSemaphorePermit>,
}

/// How much of [`AT_ONCE`] a call takes until the plugin has its answer.
fn weight(call: &CallRequest) -> u32 {
    match call.method.as_str() {
        // One after the other is as quick, and they are all large.
        "files.read" | "dashcam.read" => AT_ONCE as u32 / 8,
        "net.fetch" | "devices.fetch" if !call.params["save_as"].is_string() => 1,
        _ => 0,
    }
}

/// Those that wait for their turn give up when the plugin is gone. What has begun comes to its end.
struct Slots(Arc<Semaphore>);

impl Drop for Slots {
    fn drop(&mut self) {
        self.0.close();
    }
}

async fn answer(core: &Arc<Core>, who: &Caller, call: Value, asked: usize, slots: Arc<Semaphore>) -> Answer {
    let id = call["id"].as_str().unwrap_or_default().to_owned();
    let mut slot = None;
    let r = match serde_json::from_value::<CallRequest>(call) {
        Err(e) => Err(ApiError::invalid(format!("调用格式有误：{e}"))),
        Ok(req) => {
            let n = weight(&req);
            if n > 0 {
                slot = slots.acquire_many_owned(n).await.ok();
            }
            // Without one nobody is there any more.
            if n > 0 && slot.is_none() { Err(ErrorCode::Disconnected.into()) } else { api::call(core, who, req).await }
        }
    };
    let mut r = reply(&id, r);
    r["type"] = json!("reply");
    Answer { line: format!("{{\"deliver\":{r}}}\n"), asked, slot }
}

/// Reads on until a line is there as a whole. Nothing is lost when somebody stops waiting for it.
async fn next_line(from: &mut (impl AsyncBufRead + Unpin), line: &mut Vec<u8>) -> bool {
    let room = (MAX_LINE - line.len()) as u64;
    from.take(room).read_until(b'\n', line).await.is_ok() && line.last() == Some(&b'\n')
}

const GONE: &str = "插件进程意外退出";
const SILENT: &str = "插件没有响应，已停止";

/// Returns what went wrong.
async fn run_once(core: &Arc<Core>, m: &Manifest) -> String {
    let app_id = m.app_id.as_str();
    let Some(p) = &m.plugin else { return "应用没有插件".into() };
    let wasm = match core.apps.dir(app_id).map(|d| std::fs::read(d.join(&p.module))) {
        Some(Ok(w)) => w,
        _ => return "读不到插件文件".into(),
    };
    // Listens first: the check below takes a moment, and its page may already be talking.
    let mut bus = core.bus.listen();
    let strict = strict_works(core).await;
    let mut child = match spawn(core) {
        Ok(c) => c,
        Err(e) => return format!("插件进程无法启动：{e}"),
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else { return "插件进程无法启动".into() };
    let wasm = base64::engine::general_purpose::STANDARD.encode(wasm);
    let init = format!("{}\n", json!({"init": {"wasm": wasm, "memory_mb": p.memory_mb, "strict": strict}}));
    drop(wasm);
    if stdin.write_all(init.as_bytes()).await.is_err() {
        return "插件进程启动后立即退出".into();
    }
    drop(init);

    let (mut out, mut line) = (BufReader::with_capacity(64 * 1024, stdout), Vec::new());
    let mut car = core.vehicle.watch();
    let (replies, mut answered) = mpsc::unbounded_channel::<Answer>();
    let (wires, mut brought) = mpsc::channel::<String>(4);
    core.plugins.with(app_id, |e| (e.wires, e.pid) = (Some(wires), child.id().map(|p| p as i32)));
    let who = Caller { app_id: app_id.into(), ctx: Context::Plugin, session: None };
    // Messages from its own page need no announcement.
    let hears = |name: &str| name == "plugin.message" || p.events.iter().any(|e| e == name);
    let patience = *core.plugins.patience.lock().unwrap();
    let slots = Slots(Arc::new(Semaphore::new(AT_ONCE)));

    let mut inbox = Inbox::default();
    inbox.put(Kind::Must, "{\"deliver\":{\"type\":\"start\"}}\n".into(), None);
    let mut ready = false;
    // Since when we wait for a sign of life.
    let mut busy = Some(Instant::now());
    let (mut open, mut asked) = (0, 0);
    let (wants_car, wants_features) = (hears("vehicle.state.changed"), hears("vehicle.availability.changed"));
    let mut features = if wants_features { core.features() } else { Value::Null };
    let (mut car_changed, mut car_sent) = (wants_car, Instant::now());
    let mut told_left_out = false;
    loop {
        let asleep = core.rests(app_id);
        let mut wake = Instant::now() + if asleep { Duration::from_secs(1) } else { LOOK_EVERY };
        if ready && busy.is_none() && !asleep {
            if car_changed {
                if car_sent.elapsed() >= VEHICLE_EVERY {
                    car_sent = Instant::now();
                    if wants_features {
                        let now = core.features();
                        if now != features {
                            inbox.put(Kind::Event, event("vehicle.availability.changed", &now), None);
                            features = now;
                        }
                    }
                    if !wants_car {
                        car_changed = false;
                    } else if api::may(core, m, "vehicle.state.get", &Value::Null, &who) {
                        car_changed = false;
                        inbox.put(Kind::Reading, event("vehicle.state.changed", &core.vehicle.snapshot().to_api(Instant::now())), None);
                    }
                }
                wake = wake.min(car_sent + VEHICLE_EVERY);
            }
            if !inbox.has(Kind::Timer) {
                let now = procs::since_boot();
                let (due, next) = core.plugins.with(app_id, |e| (due(&mut e.timers, now), e.timers.values().map(|t| t.next).min())).unwrap_or_default();
                for id in due {
                    inbox.put(Kind::Timer, event("timer", &json!({"id": id})), None);
                }
                if let Some(next) = next {
                    wake = wake.min(Instant::now() + next.saturating_sub(now));
                }
            }
            if let Some(next) = inbox.take() {
                open -= usize::from(next.kind == Kind::Reply);
                busy = Some(Instant::now());
                match tokio::time::timeout(patience, stdin.write_all(next.line.as_bytes())).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return GONE.into(),
                    Err(_) => return SILENT.into(),
                }
            }
        }
        if let Some(since) = busy {
            wake = since + patience;
        }
        tokio::select! {
            whole = next_line(&mut out, &mut line) => {
                if !whole {
                    return GONE.into();
                }
                let (length, v) = (line.len(), serde_json::from_slice::<Value>(&line));
                // Not `clear`: one that was long would keep its room for good.
                line = Vec::new();
                let Ok(mut v) = v else { continue };
                if let Some(f) = v["fault"].as_str() {
                    return f.to_owned();
                }
                busy = busy.map(|_| Instant::now());
                if v["ready"] == true {
                    ready = true;
                    busy = None;
                    let sandbox = v["sandbox"].as_str().unwrap_or_default().to_owned();
                    core.plugins.with(app_id, |e| (e.running, e.reason, e.sandbox) = (true, None, sandbox));
                    core.bus.send(To::System, "state.changed", json!({}));
                } else if v["done"] == true {
                    busy = None;
                } else if v["log"].is_object() {
                    let level = match v["log"]["level"].as_u64() { Some(0) => "debug", Some(2) => "warn", Some(3..) => "error", _ => "info" };
                    core.logs.add(app_id, "plugin", level, v["log"]["text"].as_str().unwrap_or_default());
                } else if v["call"].is_object() {
                    let call = v["call"].take();
                    open += 1;
                    if open > MAX_OPEN {
                        return format!("超过 {MAX_OPEN} 个调用还没有得到答复，已停止。可能是在循环里一直调用");
                    }
                    if asked + length > MAX_ASKED {
                        let mut r = reply(call["id"].as_str().unwrap_or_default(), Err(ApiError::new(ErrorCode::RateLimited, "前面的调用还没有做完，它们带的内容已经超过 128 MB。请等有了答复再继续")));
                        r["type"] = json!("reply");
                        inbox.put(Kind::Reply, format!("{{\"deliver\":{r}}}\n"), None);
                        continue;
                    }
                    asked += length;
                    let (core, who, replies, slots) = (core.clone(), who.clone(), replies.clone(), slots.0.clone());
                    let mut work = Box::pin(async move { answer(&core, &who, call, length, slots).await });
                    // Begun here one after the other, so that what need not wait happens in this order.
                    match std::future::poll_fn(|cx| Poll::Ready(work.as_mut().poll(cx))).await {
                        Poll::Ready(a) => {
                            asked -= a.asked;
                            inbox.put(Kind::Reply, a.line, a.slot);
                        }
                        Poll::Pending => drop(tokio::spawn(async move { drop(replies.send(work.await)) })),
                    }
                }
            }
            e = bus.recv() => match e {
                Ok(e) => {
                    let mine = match &e.to {
                        To::Readers(method) => hears(e.name) && api::may(core, m, method, &Value::Null, &who),
                        to => to.is_for(app_id, who.ctx),
                    };
                    if mine && hears(e.name) {
                        inbox.put(Kind::Event, event(e.name, &e.data), None);
                    }
                }
                Err(Missed) => inbox.left_out += 1,
            },
            Some(a) = answered.recv() => {
                asked -= a.asked;
                inbox.put(Kind::Reply, a.line, a.slot);
            }
            // A plugin that is behind is not given more; the sender then has to wait too.
            Some(e) = brought.recv(), if !inbox.is_behind() => inbox.put(Kind::Must, e, None),
            Ok(()) = car.changed(), if (wants_car || wants_features) && !car_changed => {
                car.borrow_and_update();
                car_changed = true;
            }
            () = tokio::time::sleep_until(wake.into()) => {
                if busy.is_some_and(|since| since.elapsed() >= patience) {
                    return SILENT.into();
                }
            }
        }
        if inbox.left_out > 0 && !std::mem::replace(&mut told_left_out, true) {
            core.logs.add(app_id, "system", "warn", "插件处理得太慢，有些事件没有送到。调用的答复和定时器不受影响");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_plugin_gets_the_newest_reading_and_every_reply() {
        let mut q = Inbox::default();
        let put = |q: &mut Inbox, kind, data: Value| q.put(kind, event("x", &data), None);
        for i in 0..10 {
            put(&mut q, Kind::Reading, json!(i));
        }
        assert_eq!((q.waiting.len(), q.waiting[0].line.as_str()), (1, "{\"deliver\":{\"type\":\"event\",\"name\":\"x\",\"data\":9}}\n"));
        for kind in [Kind::Reply, Kind::Must, Kind::Timer] {
            put(&mut q, kind, json!("kept"));
        }
        for i in 0..MAX_EVENTS.0 + 100 {
            put(&mut q, Kind::Event, json!(i));
        }
        assert_eq!((q.waiting.len(), q.left_out, q.waiting[4].line.contains("\"data\":100}")), (4 + MAX_EVENTS.0, 100, true));
        // One that is large takes the place of many.
        put(&mut q, Kind::Event, json!("y".repeat(MAX_EVENTS.1 - 1000)));
        assert!(q.waiting.len() < 30 && q.events.1 <= MAX_EVENTS.1 && q.is_behind());
        let kinds: Vec<Kind> = std::iter::from_fn(|| q.take()).map(|i| i.kind).collect();
        assert_eq!(kinds[..4], [Kind::Reading, Kind::Reply, Kind::Must, Kind::Timer]);
        assert_eq!((q.bytes, q.events), (0, (0, 0)));
    }

    #[test]
    fn timers_keep_their_beat_and_a_night_is_one_round() {
        let s = Duration::from_secs_f64;
        let mut t = Timers::new();
        t.insert("once".into(), Timer { next: s(3.0), every: None });
        t.insert("beat".into(), Timer { next: s(2.0), every: Some(s(1.5)) });
        assert_eq!(due(&mut t, s(1.9)), Vec::<String>::new());
        assert_eq!((due(&mut t, s(2.0)), t["beat"].next), (vec!["beat".to_owned()], s(3.5)));
        assert_eq!((due(&mut t, s(3.6)), t["beat"].next, t.len()), (vec!["beat".to_owned(), "once".into()], s(5.0), 1));
        assert_eq!((due(&mut t, s(30_000.1)), t["beat"].next), (vec!["beat".to_owned()], s(30_000.5)));
    }

    #[tokio::test]
    async fn lines_are_read_as_a_whole_and_not_without_end() {
        let (mut to, from) = tokio::io::duplex(64);
        let mut from = BufReader::new(from);
        let mut line = Vec::new();
        to.write_all(b"one\ntw").await.unwrap();
        assert!(next_line(&mut from, &mut line).await);
        assert_eq!(std::mem::take(&mut line), b"one\n");
        assert!(tokio::time::timeout(Duration::from_millis(20), next_line(&mut from, &mut line)).await.is_err());
        to.write_all(b"o\nthe end").await.unwrap();
        assert!(next_line(&mut from, &mut line).await);
        assert_eq!(std::mem::take(&mut line), b"two\n");
        drop(to);
        assert!(!next_line(&mut from, &mut line).await);

        let (mut to, from) = tokio::io::duplex(1 << 20);
        let endless = tokio::spawn(async move {
            let piece = vec![b'x'; 1 << 20];
            while to.write_all(&piece).await.is_ok() {}
        });
        line.clear();
        assert!(!next_line(&mut BufReader::with_capacity(1 << 20, from), &mut line).await);
        assert_eq!(line.len(), MAX_LINE);
        endless.await.unwrap();
    }
}
