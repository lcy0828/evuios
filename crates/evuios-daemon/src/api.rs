//! The one way into the platform for pages, plugins, programs and automations:
//! look up the method, decide, ask the owner if needed, run, write down.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use evpkg_spec::automation::Automation;
use evpkg_spec::device::Speaks;
use evpkg_spec::{
    Cap, DrivingRule, Grant, Level, Manifest, RawSignalRisk, SignalSensitivity, Site, VEHICLE_SIGNALS, VehicleCategory, as_http, infer_prefix_group_zh, is_like_app, is_valid_raw_signal_name,
    raw_signal_prefix, raw_signal_risk, signal_spec, signals_in_category, site_of,
};
use evuios_api::rules::how_long;
use evuios_api::{ApiError, CallRequest, CapRule, Context, ErrorCode, Method, body_action, ends_something, shape};
use evuios_policy::{CallFacts, Verdict, decide};
use evuios_vehicle::Outcome;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::bus::To;
use crate::core::Core;
use crate::partners::{self, Right};
use crate::state::Shortcut;
use crate::wire::{Line, Proof};
use crate::{
    asks, automation, cameras, dashcam, devices, fetch, files, home, launcher, live, market, media, module, native, notices, plugins, prompts, provided, root, service, shares, store, wants,
};

pub const MAX_NOTICE_CHARS: usize = 500;
const NOTICES_PER_MINUTE: usize = 60;
const MAX_SHORTCUTS: usize = 200;
/// Each of them is read from the drive.
const MAX_DASHCAM_EVENTS: usize = 1000;
pub const OTA_KEY: &str = "GUI_otaBlocked";

#[derive(Clone, Debug)]
pub struct Caller {
    pub app_id: String,
    pub ctx: Context,
    /// The page's token; `None` for everything else.
    pub session: Option<String>,
}

impl Caller {
    fn page(&self) -> Result<&str, ApiError> {
        self.session.as_deref().ok_or_else(|| ErrorCode::NotSupported.into())
    }
}

type Reply = Result<Value, ApiError>;

pub fn params<T: DeserializeOwned>(v: Value) -> Result<T, ApiError> {
    let v = if v.is_null() { json!({}) } else { v };
    serde_json::from_value(v).map_err(|e| ApiError::invalid(format!("参数有误：{e}")))
}

fn from_outcome(o: Outcome) -> Reply {
    match o {
        Outcome::Confirmed => Ok(json!({"outcome": "confirmed"})),
        Outcome::Written => Ok(json!({"outcome": "written"})),
        Outcome::Offline => Err(ErrorCode::VehicleOffline.into()),
        Outcome::Timeout => Err(ErrorCode::Timeout.into()),
        Outcome::Rejected { reason } => Err(match reason.as_str() {
            "interlock_not_parked" => ErrorCode::NotParked.into(),
            "held_by:evuios" => ApiError::new(ErrorCode::VehicleRejected, "车主已经在设置里打开了"),
            "low_soc" => ApiError::new(ErrorCode::VehicleRejected, "电量太低，原车不让打开哨兵模式"),
            "updating" => ApiError::new(ErrorCode::VehicleRejected, "车机正在升级，升级完才能打开哨兵模式"),
            "dog_mode" | "party" => ApiError::new(ErrorCode::VehicleRejected, "车上开着爱犬或露营模式，关掉后才能打开哨兵模式"),
            "valet_mode" => ApiError::new(ErrorCode::VehicleRejected, "车上开着代客模式，关掉后才能打开哨兵模式"),
            r if r.starts_with("held_by:") => ApiError::new(ErrorCode::VehicleRejected, "另一个应用正在使用这项设置"),
            r => {
                tracing::info!(reason = r, "the car refused");
                ErrorCode::VehicleRejected.into()
            }
        }),
    }
}

/// `owner`: an app, or `evuios` for whoever sits in the car.
pub async fn hold_updates(core: &Core, owner: &str) -> Reply {
    from_outcome(core.vehicle.set(owner, OTA_KEY, "true").await)
}

fn facts(core: &Core, m: &Manifest, feature: Option<&str>, who: &Caller, cap: Option<Cap>, in_use: bool) -> CallFacts {
    CallFacts {
        context: who.ctx,
        cap,
        declared: cap.is_none_or(|c| m.declares(c)),
        grant: cap.map_or(Grant::Always, |c| core.grant(&m.app_id, c)),
        in_use,
        unavailable: feature.and_then(|f| core.unavailable(f)),
        parked: core.vehicle.is_parked(),
    }
}

/// The permission a call needs. A body action nobody knows has none; `call` refuses it.
pub fn cap_of(m: &Method, p: &Value) -> Option<Cap> {
    match m.cap {
        CapRule::None => None,
        CapRule::One(c) => Some(c),
        CapRule::ByBodyAction => body_action(p["action"].as_str().unwrap_or_default()).map(|a| a.cap),
        CapRule::ByVehicleCategory => {
            if let Some(cat) = p["category"].as_str() {
                return VehicleCategory::parse(cat).map(|c| c.cap());
            }
            if let Some(ids) = p["ids"].as_array() {
                let specs: Vec<_> = ids.iter().filter_map(Value::as_str).filter_map(signal_spec).collect();
                if let Some(sens) = specs.iter().find(|s| s.cap().level() == Level::Sensitive) {
                    return Some(sens.cap());
                }
                if let Some(first) = specs.first() {
                    return Some(first.cap());
                }
            }
            Some(Cap::VehicleState)
        }
        CapRule::ByAddress => Some(right_at(p["url"].as_str().unwrap_or_default()).cap()),
    }
}

/// What it takes to get to an address.
pub fn right_at(url: &str) -> Right {
    match site_of(&as_http(url)) {
        Some(Site::App(id)) => Right::App(id),
        Some(Site::Near(_)) => Cap::NetworkLocal.into(),
        // What is wrong with it is said where the way is looked for.
        None if is_like_app(url) => Cap::Actions.into(),
        _ => Cap::Network.into(),
    }
}

/// The same for a request, which may also be for a device.
pub fn right_for(r: &fetch::AppRequest) -> Right {
    if r.device.is_some() { Cap::Devices.into() } else { right_at(&r.url) }
}

/// Whether the owner is at this page, as far as `cap` is concerned. Music from a server at home goes on
/// while another app is in front, and so do the keys for it.
pub fn at_it(core: &Core, session: Option<&str>, cap: Cap) -> bool {
    session.is_some_and(|s| if hearing_counts(cap) { core.sessions.seen_or_heard(s) } else { core.sessions.in_use(s) })
}

async fn at_it_or_wait(core: &Core, session: Option<&str>, cap: Cap) -> bool {
    match session {
        Some(s) if hearing_counts(cap) => core.sessions.seen_or_heard_or_wait(s).await,
        Some(s) => core.sessions.in_use_or_wait(s).await,
        None => false,
    }
}

fn hearing_counts(cap: Cap) -> bool {
    matches!(cap, Cap::MediaKeys | Cap::NetworkLocal | Cap::Devices)
}

/// The permission check alone, for things that go on after they were allowed. `p`: what the method was
/// called with, as far as its permission depends on that.
pub fn may(core: &Core, m: &Manifest, name: &str, p: &Value, who: &Caller) -> bool {
    evuios_api::method(name).is_some_and(|x| cap_of(x, p).is_none_or(|cap| may_with(core, m, x, cap, who)))
}

pub fn may_with(core: &Core, m: &Manifest, method: &Method, cap: Cap, who: &Caller) -> bool {
    matches!(decide(method, &facts(core, m, method.feature, who, Some(cap), at_it(core, who.session.as_deref(), cap))), Verdict::Run)
}

/// Everything `call` checks before it runs a method, for those that run in another way.
pub async fn permit(core: &Arc<Core>, m: &Manifest, name: &str, p: &Value, who: &Caller) -> Result<(), ApiError> {
    let method = evuios_api::method(name).ok_or(ErrorCode::NotSupported)?;
    let Some(cap) = cap_of(method, p) else { return Ok(()) };
    if core.is_stopped() {
        return Err(ApiError::new(ErrorCode::NotSupported, "应用已暂停，请在设置里恢复"));
    }
    let session = who.session.as_deref();
    let mut v = decide(method, &facts(core, m, method.feature, who, Some(cap), at_it_or_wait(core, session, cap).await));
    if let Verdict::AskPermission(c) = v {
        prompts::permission(core, m, c, session).await?;
        v = decide(method, &facts(core, m, method.feature, who, Some(cap), at_it(core, session, cap)));
    }
    match v {
        Verdict::Run => Ok(()),
        Verdict::Refuse(e) => Err(e),
        Verdict::AskLater(c) => Err(wants::note(core, m, c)),
        _ => Err(ErrorCode::PermissionRequired.into()),
    }
}

pub async fn call(core: &Arc<Core>, who: &Caller, req: CallRequest) -> Reply {
    let (started, method) = (Instant::now(), req.method.clone());
    let r = call_inner(core, who, req).await;
    if let Err(e) = &r {
        core.logs.add(&who.app_id, "system", "warn", &format!("{method} → {}：{}", e.code.wire(), e.message));
    }
    tracing::debug!(app = %who.app_id, %method, ok = r.is_ok(), ms = started.elapsed().as_millis() as u64, "call");
    r
}

async fn call_inner(core: &Arc<Core>, who: &Caller, req: CallRequest) -> Reply {
    let method = evuios_api::method(&req.method).ok_or_else(|| ApiError::new(ErrorCode::NotSupported, shape::no_such_method(&req.method)))?;
    let m = core.apps.manifest(&who.app_id).ok_or(ErrorCode::SessionExpired)?;
    if core.is_stopped() {
        return Err(ApiError::new(ErrorCode::NotSupported, "应用已暂停，请在设置里恢复"));
    }
    core.one_more_call(&who.app_id)?;
    // Before the owner is asked anything for a call that cannot work.
    let wrong = shape::call_problems(method.name, &(&req.params).into());
    if let Some(p) = wrong.iter().find(|p| p.is_fatal()) {
        return Err(ApiError::invalid(p.text.clone()));
    }
    for p in &wrong {
        // A newer EvuiOS may know it, so the call goes on. The developer sees why nothing came of it.
        core.logs.once(&who.app_id, "warn", &format!("{}：{}", method.name, p.text));
    }
    let cap = cap_of(method, &req.params);
    if cap.is_none() && matches!(method.cap, CapRule::ByBodyAction | CapRule::ByVehicleCategory) {
        return Err(ApiError::invalid(wrong.first().map_or_else(|| "参数无效".into(), |p| p.text.clone())));
    }
    let session = who.session.as_deref();
    let critical_raw_write = if method.name == "vehicle.raw.write" {
        let name = req.params["name"].as_str().unwrap_or_default();
        let value = req.params["value"].as_str().unwrap_or_default();
        if !is_valid_raw_signal_name(name) || value.len() > 256 || value.contains(['\0', '\n', '\r']) {
            return Err(ApiError::invalid("信号名或目标值无效"));
        }
        if !session.and_then(|s| core.sessions.get(s)).is_some_and(|s| s.in_car) {
            return Err(ApiError::new(ErrorCode::NotSupported, "修改原始车况变量只能在车机屏幕上操作"));
        }
        let critical = raw_signal_risk(name) == RawSignalRisk::Critical;
        if critical && !core.settings.read(|s| s.allow_critical_raw_write) {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                format!("“{name}”属于高危行车或安全相关变量，请先在「设置 → 高级」开启“允许高危原始写入”后再试"),
            ));
        }
        critical
    } else {
        false
    };
    // Known before the owner is asked for something this car cannot do.
    let body = matches!(method.cap, CapRule::ByBodyAction).then(|| format!("vehicle.body.{}", req.params["action"].as_str().unwrap_or_default()));
    let feature = body.as_deref().or(method.feature);
    if matches!(cap, Some(Cap::CameraLive | Cap::BodySentry)) && session.and_then(|t| core.sessions.get(t)).is_some_and(|s| !s.in_car) {
        if !core.privacy_cfg.read(|c| c.remote_camera && c.remote_access_enabled) {
            return Err(ApiError::new(ErrorCode::PermissionDenied, "请先在车机的「设置 → 隐私与远程」打开远程摄像头"));
        }
        if cap == Some(Cap::BodySentry) && core.grant(&who.app_id, Cap::BodySentry) != Grant::Always {
            return Err(ApiError::new(ErrorCode::PermissionDenied, "请先在车机上允许应用控制哨兵，或使用特斯拉 App"));
        }
    }
    let in_use = match cap {
        Some(c) => at_it_or_wait(core, session, c).await,
        None => false,
    };
    let mut verdict = decide(method, &facts(core, &m, feature, who, cap, in_use));
    if let Verdict::AskPermission(c) = verdict {
        prompts::permission(core, &m, c, session).await?;
        // Everything is looked at again: minutes may have passed.
        verdict = decide(method, &facts(core, &m, feature, who, cap, at_it(core, session, c)));
    }
    let fuzzy = verdict == Verdict::RunFuzzy;
    match verdict {
        Verdict::Refuse(e) => {
            if e.code == ErrorCode::PermissionDenied {
                core.audit(&who.app_id, cap, "denied", in_short(method));
            }
            return Err(e);
        }
        Verdict::AskPermission(_) => return Err(ErrorCode::PermissionRequired.into()),
        Verdict::AskLater(c) => return Err(wants::note(core, &m, c)),
        _ if ends_something(method.name, &req.params) => {}
        Verdict::Confirm(c) if critical_raw_write => {
            let it = deed(core, method.name, &req.params)?;
            prompts::confirm(core, &m, c.into(), &it, session).await?;
        }
        Verdict::Run if critical_raw_write => {
            let it = deed(core, method.name, &req.params)?;
            prompts::confirm(core, &m, Cap::VehicleRawWrite.into(), &it, session).await?;
        }
        Verdict::Confirm(c) => {
            let it = deed(core, method.name, &req.params)?;
            match prompts::act(core, &m, c, &it, session).await {
                // Nobody is there to ask. The owner settles it when they next look.
                Err(e) if e.code == ErrorCode::NoDisplay && session.is_none() && core.grant(&who.app_id, c) == Grant::Ask => return Err(wants::note(core, &m, c)),
                asked => asked?,
            }
        }
        Verdict::Run | Verdict::RunFuzzy => match cap.map(|c| (c, c.level())) {
            // Which address it was is written down where it is looked up.
            Some((Cap::NetworkLocal, _)) => {}
            Some((c, Level::Sensitive)) => core.audit(&who.app_id, Some(c), if fuzzy { "fuzzy" } else { "allowed" }, in_short(method)),
            Some((c, Level::Danger)) => core.audit(&who.app_id, Some(c), "allowed", &deed(core, method.name, &req.params)?.on_record()),
            _ => {}
        },
    }
    run(core, &m, who, method.name, req.params, fuzzy).await
}

fn in_short(m: &Method) -> &'static str {
    m.doc_zh.split('。').next().unwrap_or_default()
}

/// What the owner reads before it happens, and later in the record.
fn deed(core: &Core, method: &str, p: &Value) -> Result<prompts::Deed, ApiError> {
    let say = |wants: &str, button: &str, caution: &str| Ok(prompts::Deed { wants: wants.into(), button: button.into(), caution: caution.into(), code: None });
    match method {
        "vehicle.body.command" => {
            let a = body_action(p["action"].as_str().unwrap_or_default()).ok_or_else(|| ApiError::invalid("不认识的动作"))?;
            say(a.wants_zh, a.button_zh, a.caution_zh)
        }
        "power.keep_awake" => {
            let (min, cut) = crate::power::allowed(core, &p["minutes"])?;
            let time = how_long(min * 60);
            let caution = match (cut, crate::power::battery(core)) {
                (true, _) => "现在读不到电量，所以最多保持 1 小时。期间会持续耗电，到时间自动恢复休眠。",
                (_, None) => "现在读不到电量。期间会持续耗电，到时间自动恢复休眠。",
                _ => "期间会持续耗电。到时间或电量降到 20% 时自动恢复休眠。",
            };
            say(&format!("锁车后保持车机唤醒 {time}"), "保持唤醒", caution)
        }
        "root.run" => {
            root::Command::read(p)?;
            Ok(prompts::Deed { code: Some(root::in_full(p)), ..say("以最高权限执行一条命令", "执行", root::CAUTION)? })
        }
        "system.ota_block.set" => say("暂缓系统升级", "暂缓升级", "期间会错过安全更新。你可以随时在设置里恢复，卸载这个应用也会自动恢复。"),
        "vehicle.raw.write" => {
            let name = p["name"].as_str().unwrap_or_default();
            let value = p["value"].as_str().unwrap_or_default();
            let risk = raw_signal_risk(name);
            let title = core.raw_dict().get(name).map(|e| format!("（{}）", e.title_zh)).unwrap_or_default();
            let code = Some(format!("{name} = {value}"));
            if risk == RawSignalRisk::Critical {
                Ok(prompts::Deed {
                    code,
                    ..say(
                        &format!("高危操作：修改底层变量 {name}{title}"),
                        "确认高危写入",
                        "该变量涉及转向、制动、动力、挡位、辅助驾驶或安全鉴权，误改可能引发严重风险！仅在 P 挡停稳后执行，写前会自动记录原值以便恢复原厂默认。",
                    )?
                })
            } else {
                Ok(prompts::Deed {
                    code,
                    ..say(
                        &format!("修改原始车况变量 {name}{title}"),
                        "写入变量",
                        "仅在 P 挡停稳后执行。写入前会自动记录原值，可在「设置 → 车辆与系统 → 恢复原厂默认」一键还原。",
                    )?
                })
            }
        }
        _ => Err(ErrorCode::Internal.into()),
    }
}

#[derive(Deserialize)]
struct Key {
    key: String,
}

#[derive(Deserialize)]
struct PathOnly {
    path: String,
}

/// Something of somebody else that becomes a file of the app.
#[derive(Deserialize)]
struct SaveAs {
    #[serde(alias = "path", alias = "url")]
    what: String,
    save_as: String,
}

#[derive(Deserialize)]
struct Prefix {
    #[serde(default)]
    prefix: String,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct CameraName {
    camera: String,
}

/// Whether something that takes a while may go on.
pub fn still_may(core: &Core, app_id: &str, right: &Right) -> bool {
    !core.is_stopped() && core.apps.get(app_id).is_some() && core.grant_for(app_id, right) != Grant::Deny
}

/// Where an address leads.
pub enum Found {
    Net { at: Vec<SocketAddr>, cap: Cap, proof: Proof<'static> },
    /// The program of this app, which answers on this port.
    App { id: String, port: u16 },
}

/// The same once somebody has picked up.
pub enum Way {
    Net { line: Line, at: SocketAddr, cap: Cap },
    App { id: String, port: u16 },
}

impl Way {
    /// What opened the way. It has to stay true for as long as a connection lasts.
    pub fn right(&self) -> Right {
        match self {
            Self::Net { cap, .. } => (*cap).into(),
            Self::App { id, .. } => Right::App(id.clone()),
        }
    }
}

fn may_reach(core: &Core, m: &Manifest, cap: Cap, who: &Caller) -> bool {
    evuios_api::method("net.fetch").is_some_and(|x| may_with(core, m, x, cap, who))
}

/// Where a website is, something nearby, or the program of another app, which the owner may be asked
/// about. The caller has checked the permission that belongs to the address as it is written.
pub async fn find(core: &Arc<Core>, m: &Manifest, who: &Caller, url: &str) -> Result<Found, ApiError> {
    let site = fetch::site_for(m, url)?;
    if let Site::App(id) = site {
        let port = service::find(core, m, who, &id, &fetch::split_target(url)?.1).await?;
        return Ok(Found::App { id, port });
    }
    // Who has a name on the internet can prove it, wherever they are.
    let mut proof = Proof::Own;
    if let Site::Web(host) = &site {
        proof = Proof::Public;
        let (_, port) = fetch::split_url(url)?;
        let found = fetch::resolve(host, port, fetch::Reach::App).await;
        // A public name for something at home, as people with a server of their own have it.
        let at_home = matches!(&found, Err(e) if e.code == ErrorCode::NetworkBlocked);
        if !at_home || !may_reach(core, m, Cap::NetworkLocal, who) {
            return found.map(|at| Found::Net { at, cap: Cap::Network, proof });
        }
    }
    let at = devices::locate(core, url, None).await?;
    core.audit(&m.app_id, Some(Cap::NetworkLocal), "allowed", &format!("访问局域网里的 {}", site.host()));
    Ok(Found::Net { at: vec![at], cap: Cap::NetworkLocal, proof })
}

/// [`find`], and a line to it, as soon as there is a network if the app can wait for that. The program of
/// another app is only called once it is known what to say to it.
pub async fn call_up(core: &Arc<Core>, m: &Manifest, who: &Caller, url: &str, patience: &fetch::Patience) -> Result<Way, ApiError> {
    loop {
        let way = match find(core, m, who, url).await {
            Ok(Found::App { id, port }) => Ok(Way::App { id, port }),
            Ok(Found::Net { at, cap, proof }) => {
                let line = fetch::dial(url, &at, proof, &fetch::split_url(url)?.0).await.inspect_err(|_| devices::forget_address(core, at[0]));
                line.map(|line| Way::Net { line, at: at[0], cap })
            }
            Err(e) => Err(e),
        };
        match way {
            Err(e) if patience.lasts(&e).await && still_may(core, &m.app_id, &right_at(url)) => {}
            way => return way,
        }
    }
}

/// A request of an app: to a website, something nearby, a device the owner linked, or another app. The
/// caller has checked the permission that belongs to it. When the answer is that something is elsewhere,
/// the way goes on there like in a browser, and every stop is judged like the first.
pub async fn send(core: &Arc<Core>, m: &Manifest, who: &Caller, mut r: fetch::AppRequest) -> Result<fetch::Reply, ApiError> {
    if let Some(id) = r.progress.take() {
        if id.len() > 100 {
            return Err(ApiError::invalid("progress 只是一个名字，最长 100 个字节"));
        }
        let (core, app) = (core.clone(), m.app_id.clone());
        let tell = move |sent, all| core.bus.send(To::App(app.clone()), "net.progress", json!({"id": id, "sent": sent, "all": all}));
        r.heard = Some(fetch::Heard(Arc::new(tell)));
    }
    if r.device.is_some() {
        return devices::start(core, m, r).await;
    }
    let (first, patience) = (r.url.clone(), fetch::Patience::of(&r)?);
    for _ in 0..fetch::MAX_STOPS {
        let sent_on = |e: ApiError| if r.url == first { e } else { ApiError::new(e.code, format!("网站转到了 {}：{}", fetch::site_root(&r.url), e.message)) };
        let way = call_up(core, m, who, &r.url, &patience).await.map_err(sent_on)?;
        let (asked, right) = (r.clone(), way.right());
        let reply = match way {
            Way::App { id, port } => service::ask(core, &m.app_id, &id, port, r).await?,
            Way::Net { line, .. } => fetch::start_on(r, line, &fetch::split_url(&asked.url)?.0).await?,
        };
        let Some(next) = fetch::moved(asked, reply.status, reply.headers.get("location")) else { return Ok(reply) };
        let to = right_at(&next.url);
        let refused = match &to {
            _ if to == right => None,
            // Whoever points there wants something done that he could not ask for himself.
            Right::App(_) => Some("它是车里的另一个应用，这样的跳转不会跟过去".to_owned()),
            Right::Cap(cap) => (!may_reach(core, m, *cap, who)).then(|| format!("要有 {} 权限才能访问", cap.wire())),
        };
        if let Some(why) = refused {
            return Err(ApiError::new(ErrorCode::NetworkBlocked, format!("对方转到了 {}，{why}", fetch::site_root(&next.url))));
        }
        r = next;
    }
    Err(ApiError::new(ErrorCode::NetworkFailed, "跳转次数过多"))
}

async fn run(core: &Arc<Core>, m: &Manifest, who: &Caller, method: &str, p: Value, fuzzy: bool) -> Reply {
    let app = who.app_id.as_str();
    match method {
        "system.info" => {
            let remote = who.session.as_deref().and_then(|s| core.sessions.get(s)).is_some_and(|s| !s.in_car);
            let home = home::chosen(core).is_some_and(|h| h.app_id == app);
            Ok(json!({
                "platform_version": env!("CARGO_PKG_VERSION"), "api": evpkg_spec::API_LEVEL, "app_id": app, "app_version": m.version, "remote": remote, "home": home,
                "timezone": core.clock.zone(), "utc_offset_s": core.clock.at(core.now()).ahead,
            }))
        }
        "system.features" => Ok(core.features()),
        "permissions.status" => Ok(core.grants_view(m)),
        "permissions.request" => {
            #[derive(Deserialize)]
            struct P {
                cap: String,
                #[serde(default)]
                background: bool,
            }
            let p = params::<P>(p)?;
            let cap = Cap::parse(&p.cap).ok_or(ErrorCode::NotSupported)?;
            if !m.declares(cap) {
                return Err(ErrorCode::NotDeclared.into());
            }
            let session = who.session.as_deref();
            if session.is_none() {
                // Nobody is looking at a plugin or a program. The owner settles it when they next look.
                let now = core.grant(app, cap);
                let undecided = now == Grant::Ask || now == Grant::WhileUsing && cap.choices().contains(&Grant::Always);
                return if undecided { Err(wants::note(core, m, cap)) } else { Ok(json!({"grant": now})) };
            }
            let asked = if p.background { prompts::permission_in_background(core, m, cap, session).await } else { prompts::permission(core, m, cap, session).await };
            let grant = match asked {
                Ok(g) => g,
                Err(e) if e.code == ErrorCode::CancelledByOwner => core.grant(app, cap),
                Err(e) => return Err(e),
            };
            Ok(json!({"grant": grant}))
        }

        "vehicle.state.get" => Ok(core.vehicle.snapshot().to_api(Instant::now())),
        "vehicle.catalog" => Ok(core.vehicle_catalog(false)),
        "vehicle.signals.get" => {
            #[derive(Deserialize)]
            struct P {
                #[serde(default)]
                category: Option<String>,
                #[serde(default)]
                ids: Option<Vec<String>>,
            }
            let P { category, ids } = params(p)?;
            let cat = match category {
                Some(c) => Some(VehicleCategory::parse(&c).ok_or_else(|| ApiError::invalid(format!("不认识的车况分类 {c}")))?),
                None => None,
            };
            let specs: Vec<&'static evpkg_spec::VehicleSignalSpec> = match (cat, ids) {
                (Some(c), Some(list)) => {
                    let mut out = Vec::with_capacity(list.len());
                    for id in &list {
                        let spec = signal_spec(id).ok_or_else(|| ApiError::invalid(format!("不认识的信号 {id}")))?;
                        if spec.category == c {
                            out.push(spec);
                        }
                    }
                    out
                }
                (Some(c), None) => signals_in_category(c).collect(),
                (None, Some(list)) => {
                    let mut out = Vec::with_capacity(list.len());
                    for id in &list {
                        out.push(signal_spec(id).ok_or_else(|| ApiError::invalid(format!("不认识的信号 {id}")))?);
                    }
                    out
                }
                (None, None) => VEHICLE_SIGNALS.iter().collect(),
            };
            let method_spec = evuios_api::method("vehicle.signals.get").expect("registered");
            let primary_cap = cap_of(method_spec, &json!({"category": cat.map(|c| c.wire())}));
            let snap = core.vehicle.snapshot();
            let now = Instant::now();
            let mut audited_caps = std::collections::BTreeSet::new();
            let mut readings = serde_json::Map::new();
            for spec in specs {
                let cap = spec.cap();
                let allowed = m.declares(cap) && may_with(core, m, method_spec, cap, who);
                let field_denied = spec.sensitivity == SignalSensitivity::Sensitive && core.is_signal_denied(app, spec.id);
                if !allowed || field_denied {
                    readings.insert(
                        spec.id.to_owned(),
                        json!({
                            "value": null,
                            "unit": spec.unit,
                            "age_ms": null,
                            "stale_after_ms": spec.stale_after_ms,
                            "verified_on_car": spec.verified_on_car,
                            "reason": "permission_denied",
                        }),
                    );
                } else {
                    if cap.level() == Level::Sensitive && Some(cap) != primary_cap && audited_caps.insert(cap) {
                        core.audit(app, Some(cap), "allowed", "按分类读取扩展车况读数");
                    }
                    readings.insert(spec.id.to_owned(), snap.extended_reading(spec, now));
                }
            }
            Ok(json!({"readings": readings}))
        }
        "vehicle.raw.index" => {
            #[derive(Deserialize)]
            struct P {
                #[serde(default)]
                query: Option<String>,
                #[serde(default)]
                service: Option<String>,
                #[serde(default)]
                prefix: Option<String>,
                #[serde(default)]
                value_contains: Option<String>,
                #[serde(default)]
                refresh: bool,
                #[serde(default)]
                offset: usize,
                #[serde(default)]
                limit: Option<usize>,
            }
            let P { query, service, prefix, value_contains, refresh, offset, limit } = params(p)?;
            let limit = limit.unwrap_or(50).clamp(1, 200);
            let all = core.vehicle.raw_index(refresh).await.map_err(|o| match o {
                Outcome::Offline => ApiError::from(ErrorCode::VehicleOffline),
                Outcome::Timeout => ApiError::from(ErrorCode::Timeout),
                _ => ApiError::from(ErrorCode::Internal),
            })?;
            let dict = core.raw_dict();
            let mut services: Vec<String> = all.iter().map(|e| e.service.clone()).filter(|s| !s.is_empty()).collect();
            services.sort();
            services.dedup();
            let mut prefixes: Vec<String> = all.iter().map(|e| e.prefix.clone()).filter(|s| !s.is_empty()).collect();
            prefixes.sort();
            prefixes.dedup();

            let q = query.as_deref().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
            let svc = service.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let pref = prefix.as_deref().map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
            let val_q = value_contains.as_deref().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());

            let mut matched: Vec<_> = all
                .into_iter()
                .filter(|e| svc.is_none_or(|s| e.service.eq_ignore_ascii_case(s)))
                .filter(|e| pref.as_deref().is_none_or(|p| e.prefix.eq_ignore_ascii_case(p)))
                .filter(|e| {
                    let Some(q) = &q else { return true };
                    let d = dict.get(&e.name);
                    let group = infer_prefix_group_zh(&e.prefix);
                    e.name.to_ascii_lowercase().contains(q)
                        || group.to_ascii_lowercase().contains(q)
                        || d.is_some_and(|x| {
                            x.title_zh.to_ascii_lowercase().contains(q)
                                || x.category.as_deref().is_some_and(|c| c.to_ascii_lowercase().contains(q))
                        })
                })
                .collect();

            if let Some(vq) = &val_q {
                let mut keep = std::collections::BTreeSet::new();
                let candidates: Vec<String> = matched.iter().take(600).map(|e| e.name.clone()).collect();
                for chunk in candidates.chunks(120) {
                    if let Ok(vals) = core.vehicle.raw_read(chunk).await {
                        for r in vals {
                            if let Some(v) = &r.value
                                && raw_signal_risk(&r.name) != RawSignalRisk::Secret
                                && v.to_ascii_lowercase().contains(vq)
                            {
                                keep.insert(r.name);
                            }
                        }
                    }
                }
                matched.retain(|e| keep.contains(&e.name));
            }

            let total = matched.len();
            let items: Vec<Value> = matched
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|e| {
                    let d = dict.get(&e.name);
                    let prefix = if e.prefix.is_empty() { raw_signal_prefix(&e.name).to_owned() } else { e.prefix };
                    json!({
                        "name": e.name,
                        "service": e.service,
                        "prefix": prefix,
                        "group_zh": infer_prefix_group_zh(&prefix),
                        "value_type": e.value_type,
                        "title_zh": d.map(|x| x.title_zh.as_str()),
                        "category": d.and_then(|x| x.category.as_deref()),
                        "unit": d.and_then(|x| x.unit.as_deref()),
                        "note_zh": d.and_then(|x| x.note_zh.as_deref()),
                        "risk": raw_signal_risk(&e.name),
                    })
                })
                .collect();
            Ok(json!({
                "total": total,
                "offset": offset,
                "limit": limit,
                "services": services,
                "prefixes": prefixes,
                "dict_entries": dict.len(),
                "items": items,
            }))
        }
        "vehicle.raw.read" => {
            #[derive(Deserialize)]
            struct P {
                names: Vec<String>,
                #[serde(default)]
                reveal_secrets: bool,
            }
            let P { names, reveal_secrets } = params(p)?;
            if names.len() > 120 {
                return Err(ApiError::invalid("单次最多读取 120 个原始变量"));
            }
            for n in &names {
                if !is_valid_raw_signal_name(n) {
                    return Err(ApiError::invalid(format!("无效的变量名：{n}")));
                }
            }
            let vals = core.vehicle.raw_read(&names).await.map_err(|o| match o {
                Outcome::Offline => ApiError::from(ErrorCode::VehicleOffline),
                Outcome::Timeout => ApiError::from(ErrorCode::Timeout),
                _ => ApiError::from(ErrorCode::Internal),
            })?;
            let dict = core.raw_dict();
            let mut readings = serde_json::Map::new();
            for r in vals {
                let risk = raw_signal_risk(&r.name);
                let masked = risk == RawSignalRisk::Secret && !reveal_secrets && r.value.is_some();
                let d = dict.get(&r.name);
                readings.insert(
                    r.name.clone(),
                    json!({
                        "name": r.name,
                        "ok": r.ok,
                        "value": if masked { None } else { r.value },
                        "redacted": r.redacted,
                        "invalid": r.invalid,
                        "masked": masked,
                        "masked_preview": masked.then_some("•••"),
                        "title_zh": d.map(|x| x.title_zh.as_str()),
                        "unit": d.and_then(|x| x.unit.as_deref()),
                        "risk": risk,
                    }),
                );
            }
            Ok(json!({"readings": readings}))
        }
        "vehicle.raw.diff" => {
            #[derive(Deserialize)]
            struct P {
                action: String,
                #[serde(default)]
                snapshot_id: Option<String>,
                #[serde(default)]
                names: Option<Vec<String>>,
                #[serde(default)]
                prefix: Option<String>,
                #[serde(default)]
                service: Option<String>,
            }
            let P { action, snapshot_id, names, prefix, service } = params(p)?;
            let map_err = |o: Outcome| match o {
                Outcome::Offline => ApiError::from(ErrorCode::VehicleOffline),
                Outcome::Timeout => ApiError::from(ErrorCode::Timeout),
                _ => ApiError::from(ErrorCode::Internal),
            };
            match action.as_str() {
                "start" => {
                    let target_names: Vec<String> = if let Some(list) = names {
                        for n in &list {
                            if !is_valid_raw_signal_name(n) {
                                return Err(ApiError::invalid(format!("无效的变量名：{n}")));
                            }
                        }
                        list.into_iter().take(1200).collect()
                    } else {
                        let all = core.vehicle.raw_index(false).await.map_err(map_err)?;
                        let svc = service.as_deref().map(str::trim).filter(|s| !s.is_empty());
                        let pref = prefix.as_deref().map(str::trim).filter(|s| !s.is_empty());
                        all.into_iter()
                            .filter(|e| svc.is_none_or(|s| e.service.eq_ignore_ascii_case(s)))
                            .filter(|e| pref.is_none_or(|p| e.prefix.eq_ignore_ascii_case(p)))
                            .take(1200)
                            .map(|e| e.name)
                            .collect()
                    };
                    let mut baseline = std::collections::BTreeMap::new();
                    for chunk in target_names.chunks(120) {
                        for r in core.vehicle.raw_read(chunk).await.map_err(map_err)? {
                            let val = if raw_signal_risk(&r.name) == RawSignalRisk::Secret {
                                r.value.map(|_| "•••".to_owned())
                            } else {
                                r.value
                            };
                            baseline.insert(r.name, val);
                        }
                    }
                    let id = crate::session::random_hex::<6>();
                    let count = baseline.len();
                    let mut guard = core.raw_snapshots.lock().unwrap();
                    let per_app = guard.entry(app.to_owned()).or_default();
                    while per_app.len() >= 4 {
                        if let Some(first) = per_app.keys().next().cloned() {
                            per_app.remove(&first);
                        }
                    }
                    per_app.insert(id.clone(), baseline);
                    Ok(json!({"snapshot_id": id, "count": count, "changed": []}))
                }
                "compare" => {
                    let sid = snapshot_id.ok_or_else(|| ApiError::invalid("缺少 snapshot_id"))?;
                    let baseline = core
                        .raw_snapshots
                        .lock()
                        .unwrap()
                        .get(app)
                        .and_then(|m| m.get(&sid))
                        .cloned()
                        .ok_or_else(|| ApiError::invalid("找不到该变化捕捉基线，请重新开始捕捉"))?;
                    let names: Vec<String> = baseline.keys().cloned().collect();
                    let dict = core.raw_dict();
                    let mut changed = Vec::new();
                    for chunk in names.chunks(120) {
                        for r in core.vehicle.raw_read(chunk).await.map_err(map_err)? {
                            let risk = raw_signal_risk(&r.name);
                            let after = if risk == RawSignalRisk::Secret { r.value.map(|_| "•••".to_owned()) } else { r.value };
                            let before = baseline.get(&r.name).cloned().flatten();
                            if before != after {
                                let d = dict.get(&r.name);
                                changed.push(json!({
                                    "name": r.name,
                                    "title_zh": d.map(|x| x.title_zh.as_str()),
                                    "unit": d.and_then(|x| x.unit.as_deref()),
                                    "risk": risk,
                                    "before": before,
                                    "after": after,
                                }));
                            }
                        }
                    }
                    Ok(json!({"snapshot_id": sid, "count": baseline.len(), "changed": changed}))
                }
                "clear" => {
                    let sid = snapshot_id.unwrap_or_default();
                    let mut guard = core.raw_snapshots.lock().unwrap();
                    if let Some(per_app) = guard.get_mut(app) {
                        if sid.is_empty() {
                            per_app.clear();
                        } else {
                            per_app.remove(&sid);
                        }
                    }
                    Ok(json!({"snapshot_id": sid, "count": 0, "changed": []}))
                }
                _ => Err(ApiError::invalid("action 应为 start、compare 或 clear")),
            }
        }
        "vehicle.raw.write" => {
            #[derive(Deserialize)]
            struct P {
                name: String,
                value: String,
            }
            let P { name, value } = params(p)?;
            let risk = raw_signal_risk(&name);
            let res = core.vehicle.raw_write(app, &name, &value).await;
            let outcome_json = from_outcome(res.outcome)?;
            core.audit(
                app,
                Some(Cap::VehicleRawWrite),
                "allowed",
                &format!("写入 {name}：{} → {}", res.prev.as_deref().unwrap_or("未知"), res.now.as_deref().unwrap_or(&value)),
            );
            Ok(json!({
                "outcome": outcome_json["outcome"],
                "prev": res.prev,
                "now": res.now,
                "ledger_tracked": res.ledger_tracked,
                "risk": risk,
            }))
        }
        "vehicle.body.command" => from_outcome(core.vehicle.body(p["action"].as_str().unwrap_or_default()).await),
        "vehicle.location.get" => {
            let s = core.vehicle.snapshot();
            let age = s.received.map_or(0, |t| t.elapsed().as_millis() as u64);
            let (lat, lon) = if fuzzy { (39.9087, 116.3975) } else { s.location.ok_or(ErrorCode::VehicleOffline)? };
            Ok(json!({"latitude": lat, "longitude": lon, "fuzzy": fuzzy, "age_ms": age}))
        }
        "vehicle.vin.get" => {
            let vin = if fuzzy { "LRW00000000000000".into() } else { core.vehicle.snapshot().vin.ok_or(ErrorCode::VehicleOffline)? };
            Ok(json!({"vin": vin, "fuzzy": fuzzy}))
        }

        "camera.live.open" | "camera.live.grid" => {
            let (token, s) = page_session(core, who)?;
            if !s.in_car && !core.privacy_cfg.read(|c| c.remote_camera && c.remote_access_enabled) {
                return Err(ApiError::new(ErrorCode::PermissionDenied, "请先在车机的「设置 → 隐私与远程」打开远程摄像头"));
            }
            let (source, format) = if method == "camera.live.grid" {
                #[derive(Deserialize)]
                struct Layout { layout: cameras::Layout }
                let layout = params::<Layout>(p)?.layout;
                (media::Source::Grid(layout), "evuios-grid-v1")
            } else {
                let spec = cameras::lookup_camera_spec(&params::<CameraName>(p)?.camera).ok_or_else(|| ApiError::invalid("没有这个摄像头"))?;
                (media::Source::Live(spec), "evuios-h264-v1")
            };
            let url = media::issue(core, token, &s, Some(Cap::CameraLive.into()), source);
            Ok(json!({"url": url, "format": format}))
        }
        "dashcam.events" => {
            #[derive(Deserialize)]
            struct P {
                #[serde(default)]
                limit: Option<usize>,
                #[serde(default)]
                before: Option<String>,
            }
            let P { limit, before } = params(p)?;
            let places = core.may_know_places(app, who.ctx);
            let events = tokio::task::spawn_blocking(move || dashcam::events(limit.unwrap_or(40).clamp(1, MAX_DASHCAM_EVENTS), before.as_deref(), places));
            Ok(json!({"events": events.await.map_err(|_| ApiError::from(ErrorCode::Internal))??}))
        }
        "dashcam.disk" => Ok(json!({"disk": dashcam::disk(core).await})),
        "dashcam.telemetry" => dashcam::telemetry(&params::<PathOnly>(p)?.path, core.may_know_places(app, who.ctx)).await,
        "dashcam.media_url" => {
            let full = dashcam::clip_at(&params::<PathOnly>(p)?.path)?;
            let (token, s) = page_session(core, who)?;
            Ok(json!({"url": media::issue(core, token, &s, Some(Cap::Dashcam.into()), media::Source::File(full))}))
        }
        "dashcam.read" => {
            #[derive(Deserialize)]
            struct P {
                path: String,
                #[serde(default)]
                offset: u64,
                #[serde(default)]
                length: Option<u64>,
            }
            let P { path, offset, length } = params(p)?;
            let clip = media::clip(core, app, who.ctx, &path).await?;
            let from = offset.min(clip.size);
            let to = clip.size.min(from + length.unwrap_or(files::MOST_AT_ONCE).min(files::MOST_AT_ONCE));
            let part = clip.read(from..to).await.map_err(|_| media::no_clip())?;
            Ok(json!({"base64": B64.encode(part), "size": clip.size}))
        }
        "dashcam.save" => {
            let p: SaveAs = params(p)?;
            files::keep_clip(core, m, who, &p.what, &p.save_as).await
        }

        "storage.get" => {
            let k = params::<Key>(p)?.key;
            Ok(json!({"value": core.with_store(app, move |s| s.get(&k)).await?}))
        }
        "storage.set" => {
            #[derive(Deserialize)]
            struct P {
                key: String,
                #[serde(default)]
                value: Value,
            }
            let P { key, value } = params(p)?;
            core.change_value(app, key, Some(value)).await?;
            Ok(json!({}))
        }
        "storage.delete" => {
            core.change_value(app, params::<Key>(p)?.key, None).await?;
            Ok(json!({}))
        }
        "storage.list" => {
            let prefix = params::<Prefix>(p)?.prefix;
            let (keys, used) = core.with_store(app, move |s| s.list(&prefix)).await?;
            Ok(json!({"keys": keys, "used_bytes": used, "quota_bytes": evuios_store::app::KV_QUOTA}))
        }
        _ if method.starts_with("files.") => files::call(core, m, who, method, p).await,
        "share.send" => {
            let (token, s) = page_session(core, who)?;
            shares::send(core, m, token, s.in_car, params(p)?).await
        }
        "share.receive" => {
            let (token, s) = page_session(core, who)?;
            Ok(shares::receive(core, token, &s).await)
        }
        "share.ask" => {
            let (token, s) = page_session(core, who)?;
            asks::ask(core, m, token, &s, params(p)?).await
        }
        "share.wait" => {
            let (token, s) = page_session(core, who)?;
            let id = p["ask"].as_str().ok_or_else(|| ApiError::invalid("缺少 ask"))?;
            Ok(asks::wait(core, token, &s, id).await)
        }
        "share.save" => {
            let p: SaveAs = params(p)?;
            files::keep_shared(core, m, &p.what, &p.save_as).await
        }
        "share.request" => {
            let (token, s) = page_session(core, who)?;
            Ok(asks::request(core, token, &s).await)
        }
        "share.answer" => {
            let (token, _) = page_session(core, who)?;
            let id = p["request"].as_str().ok_or_else(|| ApiError::invalid("缺少 request"))?.to_owned();
            let offer = if p["type"].is_null() { None } else { Some(params(p)?) };
            asks::answer(core, m, token, &id, offer).await
        }
        "signals.list" => Ok(provided::list(core)),
        "signals.publish" => provided::publish(core, m, p),
        "actions.list" => Ok(partners::list(core, m)),
        "actions.run" => provided::run(core, m, who, p).await,
        "actions.answer" => provided::answer(core, app, p),
        "settings.get" => Ok(json!(core.settings.read(|s| s.values_for(m)))),

        "places.list" => Ok(core.places.view()),
        "devices.list" => Ok(devices::view(core, m)),
        "devices.link" => Ok(json!({"linked": devices::link(core, m, &params::<Id>(p)?.id, who.session.as_deref()).await?})),
        "net.fetch" | "devices.fetch" => {
            let (save_as, resume) = (p["save_as"].as_str().map(str::to_owned), p["resume"] == true);
            let mut r = params::<fetch::AppRequest>(p)?;
            // Which of the two was allowed decides, not what the request looks like.
            r.device = if method == "devices.fetch" { Some(r.device.unwrap_or_default()) } else { None };
            files::attach(core, m, who, &mut r).await?;
            match save_as {
                Some(path) => files::download(core, m, who, r, &path, resume).await,
                None if resume => Err(ApiError::invalid("resume 要和 save_as 一起用")),
                None => files::whole(send(core, m, who, r).await?).await,
            }
        }
        "net.media_url" | "devices.media_url" => {
            let fetch::AppRequest { url, device, headers, .. } = params(p)?;
            // Said here, not by a picture that stays empty.
            fetch::clean_headers(&headers)?;
            let device = (method == "devices.media_url").then(|| device.unwrap_or_default());
            match &device {
                Some(id) if devices::speaks(m, id)? == Speaks::Http && url.starts_with('/') => {}
                Some(_) => return Err(ApiError::invalid("path 要以 / 开头，设备的 speaks 不能是 tcp")),
                None => {
                    if let Site::App(id) = fetch::site_for(m, &url)? {
                        // A picture cannot wait for the owner.
                        service::find(core, m, who, &id, &fetch::split_target(&url)?.1).await?;
                    }
                }
            }
            if let Some(id) = &device {
                fetch::split_url(&format!("http://device{url}")).map_err(|_| ApiError::invalid("path 里不能有空格和换行，请先编码"))?;
                devices::linked(core, app, id).ok_or(ErrorCode::DeviceNotLinked)?;
            }
            let (token, s) = page_session(core, who)?;
            let from = fetch::AppRequest { url, device, headers, ..Default::default() };
            let right = right_for(&from);
            Ok(json!({"url": media::issue(core, token, &s, Some(right), media::Source::Elsewhere(Box::new(from)))}))
        }
        "net.connect" | "devices.connect" => live::connect(core, m, who, method, p).await,
        "socket.send" | "socket.close" => live::say(core, app, method, p),
        "window.open_external" => {
            #[derive(Deserialize)]
            struct P {
                url: String,
            }
            let url = params::<P>(p)?.url;
            check_open(m, &url)?;
            let (_, s) = page_session(core, who)?;
            if !s.in_car {
                return Ok(json!({"opened": false, "mode": "same_page"}));
            }
            let opened = open_window(core, app, &url, m.driving()).await?;
            Ok(json!({"opened": opened, "mode": if opened { "window" } else { "same_page" }}))
        }
        "window.close" => Ok(json!({"closed": core.windows.close_of(app)})),
        "shortcut.put" => {
            let mut s: Shortcut = params(p)?;
            check_shortcut(m, &mut s)?;
            let r = core.settings.change(|x| {
                let list = x.shortcuts.entry(app.to_owned()).or_default();
                match list.iter().position(|o| o.id == s.id) {
                    Some(i) => list[i] = s.clone(),
                    None if list.len() < MAX_SHORTCUTS => list.push(s.clone()),
                    None => return false,
                }
                true
            });
            if !r.map_err(|_| ApiError::from(ErrorCode::Internal))? {
                return Err(ApiError::new(ErrorCode::QuotaExceeded, format!("最多 {MAX_SHORTCUTS} 个图标")));
            }
            launcher::put_shortcut(app, &s, core.port());
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({}))
        }
        "shortcut.remove" => {
            let id = params::<Id>(p)?.id;
            core.settings
                .change(|x| x.shortcuts.entry(app.to_owned()).or_default().retain(|s| s.id != id))
                .map_err(|_| ApiError::from(ErrorCode::Internal))?;
            launcher::remove_shortcut(app, &id);
            core.bus.send(To::System, "state.changed", json!({}));
            Ok(json!({}))
        }
        "shortcut.open" => {
            let (_, s) = page_session(core, who)?;
            if !s.in_car {
                return Err(ApiError::new(ErrorCode::NotSupported, "只能在车机上打开"));
            }
            crate::system::open_shortcut(core, app, &params::<Id>(p)?.id).await
        }
        "shortcut.list" => Ok(json!({"shortcuts": core.settings.read(|x| x.shortcuts.get(app).cloned().unwrap_or_default())})),

        "home.request" => home::request(core, m, who).await,
        "apps.list" => Ok(home::list(core, home::icons(core, who))),
        "apps.open" => home::open(core, who, p),
        "apps.settings" => home::settings(core, who, p),
        "apps.uninstall" => home::uninstall(core, m, who, p).await,
        "store.list" => Ok(market::list(core, home::icons(core, who))),
        "store.refresh" => market::refresh(core, m).await,
        "store.add_source" => market::add_source(core, m, who, p).await,
        "store.install" => market::install(core, m, who, p).await,
        "store.stop" => Ok(json!({"stopped": store::stop_fetching(core, p["app_id"].as_str().unwrap_or_default(), Some(app))})),

        "notify.show" => {
            #[derive(Deserialize)]
            struct P {
                #[serde(default)]
                id: Option<String>,
                text: String,
                #[serde(default)]
                level: Option<String>,
            }
            let P { id, text, level } = params(p)?;
            let text = text.trim();
            if text.is_empty() || text.chars().count() > MAX_NOTICE_CHARS {
                return Err(ApiError::invalid(format!("提醒应为 1 到 {MAX_NOTICE_CHARS} 个字")));
            }
            let level = level.unwrap_or_else(|| "info".into());
            if !matches!(level.as_str(), "info" | "warning") || id.as_ref().is_some_and(|i| i.len() > 64) {
                return Err(ApiError::invalid("level 应为 info 或 warning，id 最多 64 个字符"));
            }
            // The owner reads them one after the other.
            if !core.limits.lock().unwrap().allow(app, "notify", NOTICES_PER_MINUTE, 60, core.now()) {
                return Err(ErrorCode::RateLimited.into());
            }
            let id = id.unwrap_or_else(crate::session::random_hex::<4>);
            let shown = notices::show(core, app, &id, text, &level);
            Ok(json!({"id": id, "shown": shown}))
        }
        "notify.clear" => {
            core.notices.clear(core, app, &params::<Id>(p)?.id);
            Ok(json!({}))
        }

        "timer.set" | "timer.cancel" => plugins::timer(core, app, method, p),
        "plugin.send" => {
            let from = match who.ctx {
                Context::Plugin => "plugin",
                Context::Program => "program",
                Context::Automation => "rule",
                _ if m.plugin.is_none() && m.native.is_none() => return Err(ApiError::new(ErrorCode::NotSupported, "应用没有插件，也没有原生程序")),
                _ => "page",
            };
            let message = p.get("message").unwrap_or(&Value::Null);
            core.bus.send(To::AppBut(app.into(), who.ctx), "plugin.message", json!({"from": from, "message": message}));
            Ok(json!({}))
        }

        "media.keys.claim" => {
            let token = who.page()?.to_owned();
            let active = p["active"].as_bool().ok_or_else(|| ApiError::invalid("缺少 active"))?;
            let mut r = core.runtime.lock().unwrap();
            if active {
                r.media_keys = Some(token);
            } else if r.media_keys.as_ref() == Some(&token) {
                r.media_keys = None;
            }
            Ok(json!({"active": active}))
        }
        "power.keep_awake" => {
            crate::power::keep_awake(core, app, &p["minutes"]).await
        }
        "system.ota_block.set" => {
            if p["blocked"].as_bool().ok_or_else(|| ApiError::invalid("缺少 blocked"))? {
                hold_updates(core, app).await
            } else {
                core.vehicle.release(app);
                Ok(json!({"outcome": "written"}))
            }
        }

        "automation.list" => Ok(json!({"rules": automation::list(core, m)})),
        "automation.put" => {
            #[derive(Deserialize)]
            struct P {
                rule: Automation,
            }
            automation::put(core, m, params::<P>(p)?.rule)?;
            Ok(json!({}))
        }
        "automation.remove" => {
            automation::remove(core, m, &params::<Id>(p)?.id)?;
            Ok(json!({}))
        }
        "automation.set_enabled" => {
            #[derive(Deserialize)]
            struct P {
                id: String,
                enabled: bool,
            }
            let P { id, enabled } = params(p)?;
            automation::set_enabled(core, m, &id, enabled, who.session.as_deref()).await?;
            Ok(json!({"enabled": enabled}))
        }
        "automation.run" => {
            #[derive(Deserialize)]
            struct P {
                id: String,
                #[serde(default)]
                value: Value,
            }
            let P { id, value } = params(p)?;
            automation::run(core, m, &id, value)
        }
        "automation.history" => Ok(json!({"runs": core.automations.history(app)})),
        "native.status" | "native.control" => {
            if m.native.is_none() {
                return Err(ApiError::new(ErrorCode::NotSupported, "应用没有原生程序"));
            }
            if method == "native.control" {
                native::control(core, m, p["action"].as_str().unwrap_or_default(), who.session.as_deref()).await?;
            }
            Ok(core.native.view(core, app))
        }
        "module.status" | "module.control" => {
            if m.module.is_none() {
                return Err(ApiError::new(ErrorCode::NotSupported, "应用没有修改车机系统的内容"));
            }
            if method == "module.control" {
                module::control(core, m, p["action"].as_str().unwrap_or_default(), who.session.as_deref()).await?;
            }
            Ok(module::view(core, app))
        }
        "root.run" => root::run(core, m, root::Command::read(&p)?).await,
        other => {
            tracing::error!(other, "listed but not implemented");
            Err(ErrorCode::Internal.into())
        }
    }
}

pub fn page_session<'a>(core: &Core, who: &'a Caller) -> Result<(&'a str, crate::session::Session), ApiError> {
    let token = who.page()?;
    Ok((token, core.sessions.get(token).ok_or(ErrorCode::SessionExpired)?))
}

fn to_open(url: &str) -> Result<Site, ApiError> {
    site_of(url).ok_or_else(|| ApiError::new(ErrorCode::NetworkBlocked, "只能打开 http:// 或 https:// 开头的网址，车机自己和车内网络的地址不能打开"))
}

fn check_open(m: &Manifest, url: &str) -> Result<(), ApiError> {
    let site = to_open(url)?;
    let why = match &site {
        _ if m.may_open(&site) => return Ok(()),
        Site::Web(h) => format!("{h} 没有写在 network.domains 里"),
        Site::Near(h) => format!("{h} 在局域网里。要打开它，在 network.domains 里写 *，或者申请 network.local 权限"),
        Site::App(h) => format!("{h} 的程序只回答应用，不能当网页打开"),
    };
    Err(ApiError::new(ErrorCode::NetworkBlocked, why))
}

/// Shows a page in a browser window of its own. `false`: there is none, the caller has to go there
/// itself. Whether it may be opened has been checked, except for a name that leads into the car.
pub async fn open_window(core: &Arc<Core>, app_id: &str, url: &str, driving: DrivingRule) -> Result<bool, ApiError> {
    let known = match to_open(url)? {
        Site::Web(_) => None,
        Site::App(_) => return Err(ErrorCode::NetworkBlocked.into()),
        site @ Site::Near(_) => {
            let at = devices::locate(core, url, None).await?;
            // The browser would ask the internet for `nas.local`.
            site.is_name().then(|| (site.host().to_owned(), at.ip()))
        }
    };
    let (c, app, url) = (core.clone(), app_id.to_owned(), url.to_owned());
    let opened = tokio::task::spawn_blocking(move || c.windows.open(&app, &url, driving, crate::car_table::frame(&c), known));
    opened.await.map_err(|_| ApiError::from(ErrorCode::Internal))?
}

fn check_shortcut(m: &Manifest, s: &mut Shortcut) -> Result<(), ApiError> {
    check_open(m, &s.url)?;
    s.title = s.title.trim().to_owned();
    let id_ok = (1..=32).contains(&s.id.len()) && s.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !id_ok {
        return Err(ApiError::invalid("id 只能用小写字母、数字和 -，最多 32 个字符"));
    }
    if !evpkg_spec::is_line(&s.title, 12) {
        return Err(ApiError::invalid("名称应为 1 到 12 个字，英文字母算半个"));
    }
    let color_ok = s.color.len() == 7 && s.color.starts_with('#') && s.color[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if s.color.is_empty() {
        s.color = "#3e6ae1".into();
    } else if !color_ok {
        return Err(ApiError::invalid("color 应为 #3e6ae1 这样的格式"));
    }
    Ok(())
}
