//! Values and actions that apps offer each other. EvuiOS keeps the last value of each, forgets it when
//! its time is up, and carries requests to the app that can fulfil them.
//!
//! Nothing here ever feeds `vehicle.*`: whether the car stands still is only ever learned from the car.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::provide::{Act, BY_THE_APP, Confirm, Shape, Signal, split_name};
use evpkg_spec::{Grant, Manifest};
use evuios_api::{ApiError, ErrorCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use crate::api::Caller;
use crate::bus::To;
use crate::core::Core;
use crate::partners::{self, Right};
use crate::prompts::Deed;
use crate::session::random_hex;

const DEFAULT_TTL_S: u64 = 300;
const MAX_TTL_S: u64 = 366 * 86_400;
/// Unless whoever asks for it knows that it takes longer.
const ANSWER_WITHIN_S: u64 = 10;
const MAX_ANSWER_S: u64 = 3600;

struct Held {
    value: Value,
    at: Instant,
    until: Instant,
}

/// What it brings back, or why it did not work.
type Answer = Result<Value, String>;

#[derive(Default)]
pub struct Provided {
    values: Mutex<BTreeMap<String, Held>>,
    changed: watch::Sender<u64>,
    /// Requests on their way, with the app that has to answer.
    runs: Mutex<BTreeMap<String, (String, oneshot::Sender<Answer>)>>,
}

impl Provided {
    /// `Null` when nobody has said anything lately.
    pub fn value(&self, name: &str) -> Value {
        self.values.lock().unwrap().get(name).filter(|h| h.until > Instant::now()).map_or(Value::Null, |h| h.value.clone())
    }

    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn tell(&self, core: &Core, values: BTreeMap<String, Value>) {
        if !values.is_empty() {
            self.changed.send_modify(|n| *n += 1);
            core.bus.send(To::Readers("signals.list"), "signals.changed", json!({"values": values}));
        }
    }

    /// Drops values nobody renewed.
    pub fn sweep(&self, core: &Core) {
        let now = Instant::now();
        self.forget(core, |_, h| h.until <= now);
    }

    pub fn forget_app(&self, core: &Core, app_id: &str) {
        self.forget(core, |k, _| split_name(k).is_some_and(|(a, _)| a == app_id));
    }

    fn forget(&self, core: &Core, gone: impl Fn(&str, &Held) -> bool) {
        let mut out = BTreeMap::new();
        self.values.lock().unwrap().retain(|k, h| {
            let drop = gone(k, h);
            if drop {
                out.insert(k.clone(), Value::Null);
            }
            !drop
        });
        self.tell(core, out);
    }
}

fn signal(core: &Core, name: &str) -> Option<(String, Signal)> {
    let (app, id) = split_name(name)?;
    let m = core.apps.manifest(app)?;
    Some((m.name.clone(), m.provides.as_ref()?.signal(id)?.clone()))
}

fn action(core: &Core, name: &str) -> Option<(String, Act)> {
    let (app, id) = split_name(name)?;
    let m = core.apps.manifest(app)?;
    Some((m.name.clone(), m.provides.as_ref()?.action(id)?.clone()))
}

/// For the text of a rule: "“胎压盒子”的左前胎压" and how its values read.
pub fn signal_words(core: &Core, name: &str) -> Option<(String, Shape)> {
    signal(core, name).map(|(app, s)| (format!("“{app}”的{}", s.title), s.shape))
}

/// "让“车库”打开车库门" and whether the owner is asked again when `app_id` wants that.
pub fn action_words(core: &Core, app_id: &str, name: &str, value: &Value) -> Option<(String, bool)> {
    let (provider, _) = split_name(name)?;
    let (app, a) = action(core, name)?;
    let asks = match a.confirm {
        Confirm::No => false,
        Confirm::Once => core.grant_for(app_id, &Right::App(provider.into())) == Grant::EveryTime,
        Confirm::EveryTime => true,
    };
    Some((wants(&app, &a, value), asks && provider != app_id))
}

fn wants(app: &str, a: &Act, value: &Value) -> String {
    let with = match &a.input {
        None => String::new(),
        Some(Shape::Json) => BY_THE_APP.into(),
        Some(s) => format!("：{}", s.say(value)),
    };
    format!("让“{app}”{}{with}", a.title)
}

pub fn publish(core: &Core, m: &Manifest, p: Value) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    struct P {
        values: BTreeMap<String, Value>,
        #[serde(default)]
        ttl_s: Option<u64>,
    }
    let P { values, ttl_s } = serde_json::from_value(p).map_err(|e| ApiError::invalid(format!("参数有误：{e}")))?;
    let ttl = Duration::from_secs(ttl_s.unwrap_or(DEFAULT_TTL_S));
    if !(1..=MAX_TTL_S).contains(&ttl.as_secs()) {
        return Err(ApiError::invalid(format!("ttl_s 应为 1 到 {MAX_TTL_S}")));
    }
    for (id, v) in &values {
        let s = m.provides.as_ref().and_then(|p| p.signal(id)).ok_or_else(|| ApiError::invalid(format!("清单 provides.signals 里没有 {id}")))?;
        if !v.is_null() && !s.shape.accepts(v) {
            return Err(ApiError::invalid(format!("{id} 的值和清单里写的类型或范围不符")));
        }
        if !Shape::is_short(v) {
            return Err(ApiError::invalid(format!("{id} 超过 64 KB。更大的内容可以做成服务，由需要的应用来取，见清单里的 provides.service")));
        }
    }
    let now = Instant::now();
    let mut news = BTreeMap::new();
    {
        let mut g = core.provided.values.lock().unwrap();
        for (id, value) in values {
            let name = format!("{}/{id}", m.app_id);
            let before = g.get(&name).filter(|h| h.until > now).map_or(Value::Null, |h| h.value.clone());
            if before != value {
                news.insert(name.clone(), value.clone());
            }
            if value.is_null() {
                g.remove(&name);
            } else {
                g.insert(name, Held { value, at: now, until: now + ttl });
            }
        }
    }
    core.provided.tell(core, news);
    Ok(json!({}))
}

pub fn list(core: &Core) -> Value {
    let now = Instant::now();
    let g = core.provided.values.lock().unwrap();
    let mut apps = Vec::new();
    for a in core.apps.snapshot().apps.values() {
        let m = a.manifest();
        let Some(p) = m.provides.as_ref().filter(|p| !p.signals.is_empty()) else { continue };
        let signals: Vec<Value> = p
            .signals
            .iter()
            .map(|s| {
                let name = format!("{}/{}", m.app_id, s.id);
                let held = g.get(&name).filter(|h| h.until > now);
                let mut v = json!(s);
                v["name"] = json!(name);
                v["value"] = json!(held.map(|h| &h.value));
                v["age_ms"] = json!(held.map(|h| h.at.elapsed().as_millis() as u64));
                v
            })
            .collect();
        apps.push(json!({"app_id": m.app_id, "name": m.name, "signals": signals}));
    }
    json!({"apps": apps})
}

/// For the settings page of the app that offers it.
pub fn owner_view(core: &Core, m: &Manifest) -> Value {
    let p = m.provides.clone().unwrap_or_default();
    let signals = p.signals.iter().map(|s| json!({"title": s.title, "text": s.shape.say(&core.provided.value(&format!("{}/{}", m.app_id, s.id)))}));
    json!({
        "signals": signals.collect::<Vec<_>>(), "actions": p.actions.iter().map(|a| json!({"title": a.title, "confirm": a.confirm})).collect::<Vec<_>>(),
        "service": p.service.as_ref().map(|s| json!({"title": s.title, "confirm": s.confirm})), "used_by": partners::users(core, &m.app_id),
    })
}

/// Is there anybody who could do it?
fn is_there(core: &Core, app_id: &str) -> bool {
    core.plugins.view(app_id)["running"] == true || core.native.is_running(app_id) || core.sessions.is_open(app_id)
}

pub async fn run(core: &Arc<Core>, m: &Manifest, who: &Caller, p: Value) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    struct P {
        action: String,
        #[serde(default)]
        value: Value,
        #[serde(default)]
        timeout_s: Option<u64>,
    }
    let P { action: name, value, timeout_s } = serde_json::from_value(p).map_err(|e| ApiError::invalid(format!("参数有误：{e}")))?;
    let within = timeout_s.unwrap_or(ANSWER_WITHIN_S);
    if !(1..=MAX_ANSWER_S).contains(&within) {
        return Err(ApiError::invalid(format!("timeout_s 应为 1 到 {MAX_ANSWER_S}")));
    }
    let find = || action(core, &name).ok_or_else(|| ApiError::new(ErrorCode::NotSupported, "提供这个动作的应用没有安装，或者不再提供它"));
    let (app_name, a) = find()?;
    let (provider, id) = split_name(&name).unwrap_or_default();
    let fits = match &a.input {
        Some(s) => s.accepts(&value),
        None => value.is_null(),
    };
    if !fits {
        return Err(ApiError::invalid("value 和这个动作需要的内容不符"));
    }
    // Before the owner is asked about something that cannot be done.
    let ready = || match () {
        () if a.park_only && !core.vehicle.is_parked() => Err(ApiError::from(ErrorCode::NotParked)),
        () if !is_there(core, provider) => Err(ApiError::new(ErrorCode::AppFailed, format!("“{app_name}”没有在运行"))),
        () => Ok(()),
    };
    ready()?;
    let handed_over = a.input.as_ref().and_then(|_| partners::passed_on(&core.apps.manifest(provider)?));
    let careful = match a.confirm {
        _ if !a.caution.is_empty() => Some(format!("“{app_name}”提醒：{}", a.caution)),
        Confirm::EveryTime => Some(format!("动作由“{app_name}”执行，请先确认周围安全。")),
        _ => None,
    };
    let it = Deed { wants: wants(&app_name, &a, &value), button: a.title.clone(), caution: [careful, handed_over].into_iter().flatten().collect::<Vec<_>>().join("\n"), code: None };
    partners::agreed(core, m, who, provider, a.confirm, &it).await?;
    // The question may have been open for a while.
    ready()?;
    if find()?.1 != a {
        return Err(ApiError::new(ErrorCode::NotSupported, "提供这个动作的应用刚刚更新，请重试"));
    }
    let run = random_hex::<8>();
    let (tx, rx) = oneshot::channel();
    core.provided.runs.lock().unwrap().insert(run.clone(), (provider.to_owned(), tx));
    let _asked = Asked(&core.provided, &run);
    core.bus.send(To::App(provider.to_owned()), "actions.run", json!({"run": run, "action": id, "value": value, "from": m.app_id, "answer_within_s": within}));
    match tokio::time::timeout(Duration::from_secs(within), rx).await {
        Ok(Ok(Ok(brought))) => Ok(json!({"value": brought})),
        Ok(Ok(Err(why))) => Err(ApiError::new(ErrorCode::AppFailed, format!("“{app_name}”没能完成：{why}"))),
        _ => Err(ApiError::new(ErrorCode::Timeout, format!("“{app_name}”没有回应，不知道有没有执行"))),
    }
}

/// Somebody waits for an answer. Whoever gives up in the middle does not wait any more either.
struct Asked<'a>(&'a Provided, &'a str);

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        self.0.runs.lock().unwrap().remove(self.1);
    }
}

impl Provided {
    /// Does somebody wait for something that this app does?
    pub fn is_asked(&self, app_id: &str) -> bool {
        self.runs.lock().unwrap().values().any(|(app, _)| app == app_id)
    }
}

/// Is somebody still waiting for this?
pub fn waits(core: &Core, run: &str) -> bool {
    core.provided.runs.lock().unwrap().contains_key(run)
}

pub fn answer(core: &Core, app_id: &str, p: Value) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    struct P {
        run: String,
        ok: bool,
        #[serde(default)]
        message: String,
        #[serde(default)]
        value: Value,
    }
    let P { run, ok, message, value } = serde_json::from_value(p).map_err(|e| ApiError::invalid(format!("参数有误：{e}")))?;
    let mut g = core.provided.runs.lock().unwrap();
    if g.get(&run).is_none_or(|(app, _)| app != app_id) {
        return Err(ApiError::invalid("这次请求已经结束"));
    }
    if let Some((_, tx)) = g.remove(&run) {
        let why: String = message.chars().filter(|c| !evpkg_spec::misleads(*c)).take(80).collect();
        let _ = tx.send(if ok { Ok(value) } else { Err(if why.is_empty() { "没有说明原因".into() } else { why }) });
    }
    Ok(json!({}))
}
