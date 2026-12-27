//! What rules may use, and how a rule reads. These words are all the owner has when deciding about it, so
//! they are written here and never by the app. The car, `evpkg check` and `evpkg review` show the same.

use evpkg_spec::automation::{Automation, Condition, Day, Does, Is, Left, OnError, PLACE_PREFIX, SIGNALS, Step, Test, To, Trigger, USUAL_PLACES, Wants, When, is_place};
use evpkg_spec::provide::{BY_THE_APP, Shape, plain, quoted, split_name, within_quotes};
use evpkg_spec::slots::{Piece, Slot, Source, has_slots, pieces, slots};
use evpkg_spec::{Cap, Manifest, Setting, Site, as_http, site_of};
use serde_json::Value;

use crate::{CapRule, Context, EVENTS, body_action, ends_something, method};

/// What a call does, going on after "就", and what its result is called further on. Those that say more
/// about themselves are in [`Teller::call`] and [`Teller::result`].
const SAYS: &[(&str, &str, &str)] = &[
    ("system.info", "查看 EvuiOS 和自己的版本", "版本"),
    ("system.features", "查看这台车能用哪些功能", "可用的功能"),
    ("permissions.status", "查看自己有哪些权限", "自己的权限"),
    ("vehicle.state.get", "读取车辆状态", "车辆状态"),
    ("vehicle.catalog", "查看车况信号目录", "车况信号目录"),
    ("vehicle.signals.get", "读取扩展车况读数", "扩展车况读数"),
    ("vehicle.raw.index", "检索全部原始车况目录", "原始车况目录"),
    ("vehicle.raw.read", "读取原始车况变量", "原始车况读数"),
    ("vehicle.raw.diff", "对比原始车况变化", "原始车况变化"),
    ("vehicle.body.command", "执行一个车身动作", "动作的结果"),
    ("vehicle.location.get", "读取车辆位置", "车辆位置"),
    ("places.list", "读取你常去的地方", "常去的地方"),
    ("vehicle.vin.get", "读取车架号", "车架号"),
    ("dashcam.events", "查看记录仪里有哪些录像", "录像的列表"),
    ("dashcam.disk", "查看记录仪 U 盘的情况", "U 盘的情况"),
    ("dashcam.telemetry", "读取录像里的行驶数据", "录像里的行驶数据"),
    ("dashcam.read", "读取一段记录仪录像", "录像的内容"),
    ("dashcam.save", "把一段记录仪录像存进自己的文件", "录像的大小"),
    ("storage.get", "读取自己存的数据", "自己存的数据"),
    ("storage.set", "存下一项数据", "存下的结果"),
    ("storage.delete", "删除自己存的一项数据", "删除的结果"),
    ("storage.list", "查看自己存了哪些数据", "自己存的数据"),
    ("files.read", "读取自己的文件", "自己的文件"),
    ("files.write", "写入自己的文件", "文件的大小"),
    ("files.list", "查看自己有哪些文件", "自己的文件列表"),
    ("files.move", "移动自己的文件", "移动的结果"),
    ("files.delete", "删除自己的文件", "删除的结果"),
    ("files.stop", "停下正在保存的文件", "停下的结果"),
    ("signals.list", "读取其他应用的读数", "其他应用的读数"),
    ("signals.publish", "更新自己提供的读数", "更新的结果"),
    ("actions.list", "查看其他应用能帮什么忙", "能帮忙的应用"),
    ("actions.run", "请另一个应用做事", "另一个应用带回来的内容"),
    ("settings.get", "读取自己的设置", "自己的设置"),
    ("net.fetch", "发送请求", "网站的回答"),
    ("devices.list", "查看你选定了哪些设备", "你选定的设备"),
    ("devices.fetch", "向你选定的设备发送指令", "设备的回答"),
    ("apps.list", "查看你装了哪些应用", "你装的应用"),
    ("store.list", "查看软件源里有哪些应用", "软件源里的应用"),
    ("store.refresh", "刷新软件源", "刷新的结果"),
    ("store.install", "安装或更新一个应用", "安装的结果"),
    ("store.stop", "停下正在下载的应用", "停下的结果"),
    ("notify.show", "提醒你", "提醒的结果"),
    ("notify.clear", "收回提醒", "收回的结果"),
    ("statusbar.set", "更新原车顶栏状态", "顶栏状态是否显示"),
    ("statusbar.clear", "清除原车顶栏状态", "清除的结果"),
    ("plugin.send", "通知自己的插件和程序", "通知的结果"),
    ("power.keep_awake", "锁车后保持唤醒", "保持到什么时候"),
    ("native.status", "查看自己的程序有没有在运行", "自己的程序的状态"),
    ("native.control", "启动或停止自己的程序", "自己的程序的状态"),
    ("module.status", "查看自己对车机系统的修改有没有生效", "修改的状态"),
    ("module.control", "启用或停用自己对车机系统的修改", "修改的状态"),
    ("root.run", "以最高权限执行一条命令", "命令的输出"),
];

/// Can a rule use this, or be started by it?
pub fn known(what: Wants<'_>) -> bool {
    match what {
        Wants::Call(name) => method(name).is_some_and(|m| m.allows(Context::Automation)),
        Wants::Event(name) => starts(name).is_some(),
    }
}

fn starts(event: &str) -> Option<&'static str> {
    EVENTS.iter().find(|e| e.name == event)?.starts_zh
}

/// What is wrong with a rule of this app, as far as its text shows.
pub fn check(m: &Manifest, r: &Automation) -> Result<(), String> {
    r.validate(&known)?;
    m.check_rule(r)?;
    let bad = |why: String| Err(format!("自动化“{}”{why}", r.id));
    if let Some((cap, what)) = needs(m, r, &|_| None).into_iter().find(|(cap, _)| !m.declares(*cap)) {
        return bad(format!("用到了 {what}，需要申请 {} 权限", cap.wire()));
    }
    for (call, p) in r.calls() {
        let parts = &p["body_parts"];
        if !parts.is_null() && !parts.as_array().is_some_and(|all| all.iter().all(Value::is_object)) {
            return bad(format!("的 {call}：body_parts 要写明有哪几段，占位符只能写在每一段的值里"));
        }
    }
    for url in addresses(r) {
        match Address::of(url, &|_| None).site() {
            Some(Site::Web(host)) if !m.names(&host) => return bad(format!("要请求 {host}，network.domains 里没有写")),
            Some(_) => {}
            // Only seen when it runs. One of these it will be.
            None if CapRule::ByAddress.all().iter().any(|c| m.declares(*c)) && has_slots(url) => {}
            None if has_slots(url) => return bad("要请求的网址到时才知道，先申请 network、network.local 或 actions 权限".into()),
            None => return bad(format!("到不了 '{}'：要写完整的网址，车机自己和车内网络的地址也不行", url.escape_debug())),
        }
    }
    Ok(())
}

fn addresses(r: &Automation) -> impl Iterator<Item = &str> {
    r.calls().filter(|(call, _)| method(call).is_some_and(|m| m.cap == CapRule::ByAddress)).filter_map(|(_, p)| p["url"].as_str())
}

/// Every permission the rule takes, as far as that is certain, and what for. `chosen`: the owner's
/// settings, because an address may be one of them. What is only looked at in a condition is not in here:
/// it stays in the car, and the owner has read of it.
pub fn needs(m: &Manifest, r: &Automation, chosen: &dyn Fn(&str) -> Option<Value>) -> Vec<(Cap, String)> {
    let own = |name: &str| split_name(name).is_some_and(|(app, _)| app == m.app_id);
    let mut out: Vec<(Cap, String)> = Vec::new();
    for w in r.starts() {
        if let When::Event(name) = w {
            out.extend(EVENTS.iter().find(|e| e.name == name).and_then(|e| e.cap).map(|c| (c, name.to_owned())));
        }
    }
    for s in r.takes_along() {
        if let Source::Signal(name) = s.source && !own(name) {
            let cap = if is_place(name) {
                Cap::Places
            } else if name.contains('/') {
                Cap::Signals
            } else if SIGNALS.iter().any(|(k, _)| *k == name) {
                Cap::VehicleState
            } else if let Some(spec) = name.strip_prefix("vehicle.").and_then(evpkg_spec::signal_spec) {
                spec.cap()
            } else {
                Cap::VehicleState
            };
            out.push((cap, name.to_owned()));
        }
    }
    for (call, p) in r.calls().filter(|(call, p)| !ends_something(call, p)) {
        if method(call).is_some_and(|m| m.cap == CapRule::ByVehicleCategory) {
            let mut caps = Vec::new();
            if let Some(cat) = p["category"].as_str().and_then(evpkg_spec::VehicleCategory::parse) {
                caps.push(cat.cap());
            } else if let Some(ids) = p["ids"].as_array() {
                for id in ids.iter().filter_map(Value::as_str) {
                    if let Some(spec) = evpkg_spec::signal_spec(id)
                        && !caps.contains(&spec.cap())
                    {
                        caps.push(spec.cap());
                    }
                }
            }
            if caps.is_empty() {
                caps.push(Cap::VehicleState);
            }
            out.extend(caps.into_iter().map(|c| (c, call.to_owned())));
            continue;
        }
        let cap = cap_for(call, p, chosen);
        let clips = p["body_parts"].as_array().is_some_and(|all| all.iter().any(|x| x.get("clip").is_some()));
        out.extend(cap.into_iter().chain(clips.then_some(Cap::Dashcam)).map(|c| (c, call.to_owned())));
    }
    out
}

/// The permission a call takes, as far as that is certain already.
fn cap_for(call: &str, p: &Value, chosen: &dyn Fn(&str) -> Option<Value>) -> Option<Cap> {
    match method(call)?.cap {
        CapRule::None => None,
        CapRule::One(c) => Some(c),
        CapRule::ByBodyAction => body_action(p["action"].as_str()?).map(|a| a.cap),
        CapRule::ByVehicleCategory => p["category"]
            .as_str()
            .and_then(evpkg_spec::VehicleCategory::parse)
            .map(|c| c.cap())
            .or_else(|| {
                p["ids"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .find_map(|id| evpkg_spec::signal_spec(id).map(|s| s.cap()))
            })
            .or(Some(Cap::VehicleState)),
        CapRule::ByAddress => Address::of(p["url"].as_str()?, chosen).site().map(|s| cap_at(&s)),
    }
}

/// What it takes to get to an address.
pub fn cap_at(s: &Site) -> Cap {
    match s {
        Site::Web(_) => Cap::Network,
        Site::Near(_) => Cap::NetworkLocal,
        Site::App(_) => Cap::Actions,
    }
}

/// The other apps it asks for something, as far as that is certain.
pub fn helpers(m: &Manifest, r: &Automation, chosen: &dyn Fn(&str) -> Option<Value>) -> Vec<String> {
    let asked = r.calls().filter(|(call, _)| *call == "actions.run").filter_map(|(_, p)| split_name(p["action"].as_str()?)).map(|(app, _)| app.to_owned());
    let through = addresses(r).filter_map(|url| if let Some(Site::App(id)) = Address::of(url, chosen).site() { Some(id) } else { None });
    asked.chain(through).filter(|app| *app != m.app_id).collect()
}

/// Where a request leads.
struct Address<'a> {
    /// As far as it is known. That is enough if the host is in there.
    begins: String,
    /// What decides about it.
    by: Vec<Slot<'a>>,
    certain: bool,
}

impl<'a> Address<'a> {
    fn of(url: &'a str, chosen: &dyn Fn(&str) -> Option<Value>) -> Self {
        let mut a = Self { begins: String::new(), by: Vec::new(), certain: true };
        for p in pieces(url).unwrap_or_default() {
            // Whatever comes after the host does not lead anywhere else.
            if a.begins.split_once("://").is_some_and(|(_, rest)| rest.contains(['/', '?', '#'])) {
                break;
            }
            match p {
                Piece::Text(t) => a.begins += t,
                Piece::Slot(s) => {
                    let v = if let Source::Setting(k) = s.source { chosen(k) } else { None };
                    a.by.push(s);
                    match v.as_ref().and_then(Value::as_str) {
                        Some(v) => a.begins += v,
                        None => {
                            a.certain = false;
                            break;
                        }
                    }
                }
            }
        }
        a
    }

    fn site(&self) -> Option<Site> {
        site_of(&as_http(&self.begins)).filter(|_| self.certain)
    }
}

// ---------------------------------------------------------------- wording

/// What only the car knows. The names of other apps and of what they provide come from their manifests, the
/// sentence around them does not.
pub trait Words {
    /// Of the app that has made the rule.
    fn manifest(&self) -> &Manifest;
    fn signal(&self, name: &str) -> Option<(String, Shape)>;
    /// What it does, and whether the owner is asked again.
    fn action(&self, name: &str, value: &Value) -> Option<(String, bool)>;
    /// What the owner calls this place.
    fn place(&self, id: &str) -> Option<String>;
    /// What the owner has set.
    fn chosen(&self, key: &str) -> Option<Value>;
    fn app(&self, id: &str) -> Option<String>;
    /// Does the owner want to be asked each time?
    fn asks(&self, cap: Cap) -> bool;
}

/// As far as one can tell without a car.
pub struct OnPaper<'a>(pub &'a Manifest);

impl Words for OnPaper<'_> {
    fn manifest(&self) -> &Manifest {
        self.0
    }
    fn signal(&self, name: &str) -> Option<(String, Shape)> {
        Some((format!("读数 {name}"), Shape::Text))
    }
    fn action(&self, name: &str, _: &Value) -> Option<(String, bool)> {
        Some((format!("请其他应用执行{}", quoted(name)), false))
    }
    fn place(&self, id: &str) -> Option<String> {
        USUAL_PLACES.iter().find(|(u, _)| *u == id).map(|(_, n)| (*n).to_owned())
    }
    fn chosen(&self, _: &str) -> Option<Value> {
        None
    }
    fn app(&self, id: &str) -> Option<String> {
        Some(id.to_owned())
    }
    fn asks(&self, _: Cap) -> bool {
        false
    }
}

/// The whole rule: when, if there is something to it, and what.
pub fn describe(r: &Automation, w: &dyn Words) -> Vec<String> {
    let t = Teller { r, w };
    let mut when = r.on.iter().map(|o| t.trigger(o)).collect::<Vec<_>>().join("，或者");
    if when.is_empty() {
        when = "应用让它执行时".into();
    }
    if r.cooldown_s > 0 {
        when += &format!("（{}内最多一次）", how_long(r.cooldown_s));
    }
    let mut out = vec![when];
    if !r.conditions.is_empty() {
        out.push(join(&["如果", &t.all(&r.conditions)]));
    }
    out.push(format!("就{}", r.steps.iter().map(|s| t.step(s)).collect::<Vec<_>>().join("，再")));
    out
}

/// One of its steps, to say which one something is about.
pub fn describe_step(r: &Automation, i: usize, w: &dyn Words) -> String {
    r.steps.get(i).map(|s| Teller { r, w }.what(s).0).unwrap_or_default()
}

/// "1 小时 30 分钟"
pub fn how_long(s: u64) -> String {
    let parts = [(s / 86_400, "天"), (s / 3600 % 24, "小时"), (s / 60 % 60, "分钟"), (s % 60, "秒")];
    let said: Vec<String> = parts.iter().filter(|(n, _)| *n > 0).map(|(n, unit)| format!("{n} {unit}")).collect();
    if said.is_empty() { "0 秒".into() } else { said.join(" ") }
}

/// Chinese next to letters and digits gets a space in between.
fn join(parts: &[&str]) -> String {
    let han = |c: char| ('\u{4e00}'..='\u{9fff}').contains(&c);
    let mut out = String::new();
    for p in parts {
        if let (Some(a), Some(b)) = (out.chars().next_back(), p.chars().next())
            && (han(a) && b.is_ascii_graphic() || a.is_ascii_graphic() && han(b))
        {
            out.push(' ');
        }
        out += p;
    }
    out
}

fn clock(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// "周一到周五", "周六、周日". Nothing for all of them.
fn days_zh(days: &[Day]) -> String {
    let mut all: Vec<usize> = days.iter().map(|d| *d as usize).collect();
    all.sort_unstable();
    all.dedup();
    let name = |d: usize| ["周一", "周二", "周三", "周四", "周五", "周六", "周日"][d];
    match all[..] {
        [0, 1, 2, 3, 4, 5, 6] => String::new(),
        [a, .., b] if all.len() > 2 && b - a + 1 == all.len() => format!("{}到{}", name(a), name(b)),
        _ => all.into_iter().map(name).collect::<Vec<_>>().join("、"),
    }
}

fn value_zh(signal: &str, v: &Value) -> String {
    let n = || v.as_f64().map_or_else(|| v.to_string(), plain);
    match (signal, v) {
        ("vehicle.gear", Value::String(s)) => match s.as_str() {
            "park" => "P 挡".into(),
            "reverse" => "R 挡".into(),
            "neutral" => "N 挡".into(),
            "drive" => "D 挡".into(),
            _ => quoted(s),
        },
        (_, Value::Bool(b)) => if *b { "“是”" } else { "“否”" }.into(),
        (_, Value::String(s)) => if s.parse::<f64>().is_ok() { s.clone() } else { quoted(s) },
        ("vehicle.soc", Value::Number(_)) => format!("{}%", n()),
        ("vehicle.speed", Value::Number(_)) => format!("{} km/h", n()),
        (_, Value::Number(_)) => n(),
        _ => quoted(&v.to_string()),
    }
}

/// A yes-or-no signal reads better as what it means.
fn state_zh(signal: &str, on: bool) -> Option<&'static str> {
    Some(match (signal, on) {
        ("vehicle.parked", true) => "停稳并挂入 P 挡",
        ("vehicle.parked", false) => "没有停稳",
        ("vehicle.day_mode", true) => "天亮",
        ("vehicle.day_mode", false) => "天黑",
        ("vehicle.display_on", true) => "屏幕亮起",
        ("vehicle.display_on", false) => "屏幕关闭",
        _ => return None,
    })
}

type Say<'a> = Box<dyn Fn(&Value) -> String + 'a>;

/// The brackets are ours: what is in there comes from elsewhere.
fn unbracketed(s: &str) -> String {
    s.replace('【', "[").replace('】', "]")
}

struct Teller<'a> {
    r: &'a Automation,
    w: &'a dyn Words,
}

impl<'a> Teller<'a> {
    /// "到家", "离开公司", "在家", "不在“学校”". `moving`: about the moment, not the state.
    fn place(&self, signal: &str, there: bool, moving: bool) -> String {
        let id = signal.strip_prefix(PLACE_PREFIX).unwrap_or_default();
        let given = self.w.place(id);
        let usual = USUAL_PLACES.iter().find(|(u, _)| *u == id).map(|(_, n)| *n);
        let unset = if usual.is_some() && given.is_none() { "（还没有设置在哪里）" } else { "" };
        let name = match (usual, given) {
            (Some(n), _) => n.into(),
            (None, Some(n)) => format!("“{n}”"),
            (None, None) => "一个已经移除的地方".into(),
        };
        let verb = match (moving, there) {
            (true, true) => "到",
            (true, false) => "离开",
            (false, true) => "在",
            (false, false) => "不在",
        };
        format!("{verb}{name}{unset}")
    }

    /// How to write a signal: its name, and its values.
    fn signal(&self, name: &'a str) -> (String, Say<'a>) {
        if let Some((_, zh)) = SIGNALS.iter().find(|(n, _)| *n == name) {
            return ((*zh).into(), Box::new(move |v| value_zh(name, v)));
        }
        if let Some(spec) = name.strip_prefix("vehicle.").and_then(evpkg_spec::signal_spec) {
            let unit = spec.unit;
            return (
                spec.title_zh.into(),
                Box::new(move |v| match (unit, v) {
                    (Some(u), Value::Number(_)) => {
                        let txt = v.as_f64().map_or_else(|| v.to_string(), plain);
                        if u == "%" { format!("{txt}%") } else { format!("{txt} {u}") }
                    }
                    _ => value_zh(name, v),
                }),
            );
        }
        if is_place(name) {
            return (format!("是否{}", self.place(name, true, false)), Box::new(|v| value_zh("", v)));
        }
        match self.w.signal(name) {
            Some((title, shape)) => (title, Box::new(move |v| shape.say(v))),
            None => (format!("读数 {name}（提供它的应用没有安装）"), Box::new(|v| value_zh("", v))),
        }
    }

    fn setting(&self, key: &'a str) -> (String, Say<'a>) {
        let (title, options) = match self.w.manifest().settings.iter().find(|s| s.key() == key) {
            Some(Setting::Toggle { title, .. } | Setting::Text { title, .. }) => (title.as_str(), &[][..]),
            Some(Setting::Select { title, options, .. }) => (title.as_str(), &options[..]),
            None => (key, &[][..]),
        };
        let say = |v: &Value| options.iter().find(|o| v == &o.value).map_or_else(|| value_zh("", v), |o| quoted(&o.label));
        (format!("设置{}", quoted(&unbracketed(title))), Box::new(say))
    }

    /// What it is set to now, unless that is a secret.
    fn now(&self, key: &'a str) -> String {
        let hidden = self.w.manifest().settings.iter().any(|s| matches!(s, Setting::Text { key: k, secret: true, .. } if k == key));
        self.w.chosen(key).filter(|_| !hidden).map(|v| join(&["（现在是", &self.setting(key).1(&v), "）"])).unwrap_or_default()
    }

    /// What goes into a gap. `None`: only what is written there.
    fn source(&self, s: &Slot<'a>) -> Option<String> {
        Some(match s.source {
            Source::Signal(n) => self.signal(n).0,
            Source::Setting(k) => self.setting(k).0,
            Source::Trigger => self.brought(),
            Source::Step(n) => self.result(n),
            Source::Now if s.path == ["date"] => "当天的日期".into(),
            Source::Now => "当时的时间".into(),
            Source::Nothing => return None,
        })
    }

    /// What has come with whatever has started the rule.
    fn brought(&self) -> String {
        let mut all: Vec<String> = Vec::new();
        for w in self.r.starts() {
            let one = match w {
                When::Signal { name, .. } => self.signal(name).0,
                When::Event(_) => "这次变化的内容".into(),
                _ => continue,
            };
            if !all.contains(&one) {
                all.push(one);
            }
        }
        if all.is_empty() { "应用给的内容".into() } else { all.join("或") }
    }

    /// What a step before this one has brought.
    fn result(&self, name: &str) -> String {
        let step = self.r.steps.iter().find(|s| s.name.as_deref() == Some(name));
        let Some((call, p)) = step.and_then(|s| Some((s.call.as_deref()?, &s.params))) else { return "前面的结果".into() };
        let from = match call {
            "net.fetch" => Address::of(p["url"].as_str().unwrap_or_default(), &|k| self.w.chosen(k)).site().map(|s| match s {
                Site::App(id) => format!("{}的回答", self.app(&id)),
                s => format!("{} 的回答", s.host()),
            }),
            "devices.fetch" => self.device(p).map(|d| format!("“{d}”的回答")),
            "actions.run" => p["action"].as_str().and_then(split_name).map(|(app, _)| format!("{}带回来的内容", self.app(app))),
            _ => None,
        };
        from.or_else(|| Some(SAYS.iter().find(|s| s.0 == call)?.2.into())).unwrap_or_else(|| "前面的结果".into())
    }

    fn app(&self, id: &str) -> String {
        self.w.app(id).map_or_else(|| format!("没有安装的应用（{id}）"), |n| format!("“{n}”"))
    }

    fn device(&self, p: &Value) -> Option<&'a str> {
        let id = p["id"].as_str()?;
        self.w.manifest().devices.iter().find(|d| d.id == id).map(|d| d.title.as_str())
    }

    /// A text with the names of what goes into its gaps.
    fn text(&self, s: &'a str) -> String {
        let say = |p| match p {
            Piece::Text(t) => unbracketed(t),
            Piece::Slot(s) => self.source(&s).map_or_else(|| unbracketed(s.or.unwrap_or_default()), |n| format!("【{n}】")),
        };
        pieces(s).unwrap_or_default().into_iter().map(say).collect()
    }

    /// A value with gaps. Any other is read out by whoever knows what it is about.
    fn open(&self, v: &'a Value) -> Option<String> {
        let s = v.as_str().filter(|s| has_slots(s))?;
        let all = pieces(s).ok()?;
        let ([Piece::Slot(slot)], Some(from)) = (&all[..], if let [Piece::Slot(s)] = &all[..] { self.source(s) } else { None }) else {
            return Some(quoted(&self.text(s)));
        };
        Some(match slot.source {
            Source::Now => from,
            Source::Setting(k) => from + &self.now(k),
            // What is read as JSON is still the answer.
            _ => match slot.path.strip_prefix(&["json"]).unwrap_or(&slot.path) {
                [] => from,
                path => format!("{from}里的{}", quoted(&path.join("."))),
            },
        })
    }

    /// A value to hand over, as far as it can be read out now.
    fn filled(&self, v: &'a Value) -> Value {
        match v {
            Value::String(s) if has_slots(s) => self.text(s).into(),
            Value::Array(a) => a.iter().map(|v| self.filled(v)).collect(),
            Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), self.filled(v))).collect(),
            v => v.clone(),
        }
    }

    fn all(&self, list: &'a [Condition]) -> String {
        self.each(list, "，并且")
    }

    fn each(&self, list: &'a [Condition], with: &str) -> String {
        list.iter().map(|c| self.condition(c)).collect::<Vec<_>>().join(with)
    }

    fn condition(&self, c: &'a Condition) -> String {
        match c.kind() {
            Ok(Test::Compare(left, is)) => self.comparison(left, &is),
            Ok(Test::Time { after, before, days }) => {
                let between = match (after, before) {
                    (None, None) => String::new(),
                    (Some(a), None) => format!("{} 以后", clock(a)),
                    (None, Some(b)) => format!("{} 以前", clock(b)),
                    (Some(a), Some(b)) => format!("{} 到{} {} 之间", clock(a), if a > b { "第二天" } else { "" }, clock(b)),
                };
                join(&["在", &days_zh(days), &between])
            }
            Ok(Test::Any(list)) => format!("（{}）", self.each(list, "，或者")),
            Ok(Test::All(list)) => format!("（{}）", self.all(list)),
            Ok(Test::Not(c)) => format!("不是（{}）", self.condition(c)),
            Err(_) => "一个不认识的条件成立".into(),
        }
    }

    fn comparison(&self, left: Left<'a>, is: &[Is<'a>]) -> String {
        let yes = match is {
            [Is::Equal(Value::Bool(b))] => Some(*b),
            [Is::Not(Value::Bool(b))] => Some(!*b),
            _ => None,
        };
        match (left, yes) {
            (Left::Signal(s), Some(b)) if is_place(s) => return self.place(s, b, false),
            (Left::Signal(s), Some(b)) => if let Some(t) = state_zh(s, b) { return t.into() },
            (Left::Setting(k), Some(b)) => return format!("{}{}着", self.setting(k).0, if b { "开" } else { "关" }),
            _ => {}
        }
        let (name, known): (String, Say<'a>) = match left {
            Left::Signal(s) => self.signal(s),
            Left::Setting(k) => self.setting(k),
            Left::Value(v) => (self.open(v).unwrap_or_else(|| value_zh("", v)), Box::new(|v| value_zh("", v))),
        };
        let say = |v: &'a Value| self.open(v).unwrap_or_else(|| known(v));
        is.iter().enumerate().fold(name, |so_far, (n, i)| {
            let and = if n > 0 { "并且" } else { "" };
            match i {
                Is::Equal(v) => join(&[&so_far, and, "为", &say(v)]),
                Is::Not(v) => join(&[&so_far, and, "不为", &say(v)]),
                Is::Below(v) => join(&[&so_far, and, "低于", &say(v)]),
                Is::Above(v) => join(&[&so_far, and, "高于", &say(v)]),
                Is::OneOf(all) => join(&[&so_far, and, "为", &all.iter().map(say).collect::<Vec<_>>().join("、"), "之一"]),
            }
        })
    }

    fn trigger(&self, t: &'a Trigger) -> String {
        match t.kind() {
            Ok(When::Signal { name, to, for_s }) => {
                let (title, say) = self.signal(name);
                let what = match to {
                    To::Value(Value::Bool(b)) if is_place(name) => self.place(name, *b, true),
                    To::Value(v) => v.as_bool().and_then(|b| state_zh(name, b)).map_or_else(|| join(&[&title, "变为", &say(v)]), str::to_owned),
                    To::Below(x) => join(&[&title, "降到", &say(&x.into()), "以下"]),
                    To::Above(x) => join(&[&title, "升到", &say(&x.into()), "以上"]),
                    To::Other if for_s > 0 => join(&[&title, "变化后保持不变"]),
                    To::Other => join(&[&title, "变化"]),
                };
                let held = if for_s > 0 { format!("满 {}", how_long(for_s)) } else { String::new() };
                join(&["当", &what, &held, "时"])
            }
            Ok(When::Daily { minute, days, catch_up_s }) => {
                let on = Some(days_zh(days)).filter(|d| !d.is_empty()).unwrap_or_else(|| "天".into());
                let late = if catch_up_s > 0 { format!("（那时车在休眠的话，{}内醒来就补上）", how_long(catch_up_s)) } else { String::new() };
                format!("每{on} {}{late}", clock(minute))
            }
            Ok(When::Every { s }) => format!("每隔 {}", how_long(s)),
            Ok(When::Event(name)) => join(&["当", starts(name).unwrap_or("一件不认识的事发生"), "时"]),
            Ok(When::AppStart) => "打开应用时".into(),
            Err(_) => "一件不认识的事发生时".into(),
        }
    }

    fn step(&self, s: &'a Step) -> String {
        let (what, mut notes) = self.what(s);
        if !s.conditions.is_empty() {
            notes.push(join(&["只在", self.all(&s.conditions).trim_start_matches('在').trim_start(), "时"]));
        }
        if s.on_error == OnError::Continue {
            notes.push(if s.wait_until.is_some() { "没等到也继续" } else { "没做成也继续" }.into());
        }
        if notes.is_empty() { what } else { format!("{what}（{}）", notes.join("，")) }
    }

    /// What a step does, and what else there is to know about it.
    fn what(&self, s: &'a Step) -> (String, Vec<String>) {
        match s.kind() {
            Ok(Does::Call(call, p)) => self.call(call, p),
            Ok(Does::Wait(s)) => (format!("等 {}", how_long(s)), Vec::new()),
            Ok(Does::WaitUntil(c, most)) => (join(&["等到", &self.all(c)]), vec![format!("最多等 {}", how_long(most))]),
            Err(_) => ("做一件不认识的事".into(), Vec::new()),
        }
    }

    fn call(&self, call: &str, p: &'a Value) -> (String, Vec<String>) {
        let usual = || String::from(SAYS.iter().find(|s| s.0 == call).map_or("做一件不认识的事", |s| s.1));
        let text = |k: &str| p[k].as_str().unwrap_or_default();
        let mut asks = !ends_something(call, p) && cap_for(call, p, &|k| self.w.chosen(k)).is_some_and(|c| self.w.asks(c));
        let mut decides = Vec::new();
        let what = match call {
            "notify.show" => format!("提醒{}", quoted(&self.text(text("text")))),
            "vehicle.body.command" => body_action(text("action")).map_or_else(usual, |a| a.wants_zh.into()),
            "power.keep_awake" => match p["minutes"].as_u64() {
                Some(0) => "停止保持唤醒".into(),
                Some(n) => format!("锁车后保持唤醒 {}", how_long(n.saturating_mul(60))),
                None => usual(),
            },
            "actions.run" if !has_slots(text("action")) => match self.w.action(text("action"), &self.filled(&p["value"])) {
                Some((what, again)) => {
                    asks = again;
                    what
                }
                None => "请一个没有安装的应用做事".into(),
            },
            "devices.fetch" => self.device(p).map_or_else(usual, |d| format!("向你选定的“{d}”发送指令")),
            "net.fetch" => {
                let (what, by) = self.request(text("url"));
                decides = by;
                what
            }
            "root.run" => format!("以最高权限执行{}", quoted(text("command"))),
            "native.control" | "module.control" => {
                let of = if call == "native.control" { "自己的程序" } else { "自己对车机系统的修改" };
                match text("action") {
                    "start" => format!("启用{of}"),
                    "stop" => format!("停用{of}"),
                    "restart" => format!("重新启用{of}"),
                    _ => usual(),
                }
            }
            "store.install" | "store.stop" if !text("app_id").is_empty() && !has_slots(text("app_id")) => {
                let name = quoted(&self.w.app(text("app_id")).unwrap_or_else(|| text("app_id").to_owned()));
                format!("{}{name}", if call == "store.install" { "安装或更新" } else { "停下正在下载的" })
            }
            _ => usual(),
        };
        let (what, open) = match what.strip_suffix(BY_THE_APP) {
            Some(w) => (w.to_owned(), true),
            None => (what, call == "devices.fetch"),
        };
        let mut notes = Vec::new();
        if open {
            notes.push(BY_THE_APP.trim_matches(['（', '）']).into());
        }
        // Only what we have written there ourselves has been said. The words of the app may happen to be the same.
        let said = |name: &String| decides.contains(name) || matches!(call, "notify.show" | "actions.run") && what.contains(&format!("【{}】", within_quotes(name)));
        let along = self.along(p, said).join("、");
        if !along.is_empty() {
            // Those two take nothing with them.
            notes.push(if matches!(call, "vehicle.body.command" | "power.keep_awake") { join(&["由", &along, "决定"]) } else { join(&["带上", &along]) });
        }
        if asks {
            notes.push("到时先问你".into());
        }
        if call == "store.install" {
            notes.push("没装过的先问你".into());
        }
        if matches!(call, "net.fetch" | "devices.fetch") {
            notes.extend(p["wait_s"].as_u64().filter(|s| *s > 0).map(|s| format!("还没连上就最多等 {}", how_long(s))));
            notes.extend(p["save_as"].is_string().then(|| "回答存进自己的文件".into()));
        }
        (what, notes)
    }

    /// "向 api.x.com 发送请求". If something else decides about the address, that is named, and where it leads now.
    fn request(&self, url: &'a str) -> (String, Vec<String>) {
        let a = Address::of(url, &|k| self.w.chosen(k));
        let decides: Vec<String> = a.by.iter().filter_map(|s| self.source(s)).collect();
        let by = decides.join("、");
        let to = a.site().map(|s| match s {
            Site::Web(host) => host,
            Site::Near(host) => format!("局域网里的 {host}"),
            Site::App(id) => format!("{}提供的服务", self.app(&id)),
        });
        let what = match (to, by.is_empty()) {
            (Some(to), true) => join(&["向", &to, "发送请求"]),
            (Some(to), false) => join(&["向", &by, "里的网址（现在是", &to, "）发送请求"]),
            (None, false) if a.certain => join(&["向", &by, "里的网址（现在还不能用）发送请求"]),
            (None, false) => join(&["向由", &by, "决定的网址发送请求"]),
            (None, true) => "向到时才知道的网址发送请求".into(),
        };
        (what, decides)
    }

    /// What goes with a call besides what the app has written there itself, unless that was said already.
    fn along(&self, p: &'a Value, said: impl Fn(&String) -> bool) -> Vec<String> {
        let gaps = slots(p).unwrap_or_default();
        let filled = gaps.iter().filter(|s| s.source != Source::Now).filter_map(|s| self.source(s));
        let part = |k: &str| p["body_parts"].as_array().is_some_and(|all| all.iter().any(|x| x.get(k).is_some()));
        let files = [("file", "自己的文件"), ("clip", "记录仪录像")].into_iter().filter(|(k, _)| part(k)).map(|(_, zh)| zh.to_owned());
        let mut out: Vec<String> = Vec::new();
        for name in filled.chain(files) {
            if !said(&name) && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::METHODS;
    use serde_json::json;

    struct Car(Manifest);

    impl Words for Car {
        fn manifest(&self) -> &Manifest {
            &self.0
        }
        fn signal(&self, name: &str) -> Option<(String, Shape)> {
            (name == "community.tires/fl").then(|| ("“胎压盒子”的左前胎压".into(), Shape::Number { unit: "bar".into(), min: None, max: None }))
        }
        fn action(&self, name: &str, v: &Value) -> Option<(String, bool)> {
            match name {
                "community.garage/open" => Some(("让“车库”打开车库门".into(), true)),
                "community.air/set" => Some((format!("让“空调”设定温度：{}", v.as_str().unwrap_or("?")), false)),
                _ => None,
            }
        }
        fn place(&self, id: &str) -> Option<String> {
            [("home", "家"), ("0a1b2c3d", "幼儿园")].iter().find(|p| p.0 == id).map(|p| p.1.into())
        }
        fn chosen(&self, key: &str) -> Option<Value> {
            Some(match key {
                "server" => json!("https://my.example.com/car"),
                "nas" => json!("http://192.168.1.20:5000"),
                "limit" => json!("30"),
                "auto" => json!(true),
                "zone" => json!("a"),
                _ => json!(""),
            })
        }
        fn app(&self, id: &str) -> Option<String> {
            [("community.garage", "车库"), ("community.whisper", "听写"), ("community.power", "电量管家")].iter().find(|a| a.0 == id).map(|a| a.1.into())
        }
        fn asks(&self, cap: Cap) -> bool {
            cap == Cap::BodyTrunk
        }
    }

    fn app(caps: &[&str]) -> Manifest {
        let text = |key: &str, title: &str| json!({"control": "text", "key": key, "title": title, "default": ""});
        serde_json::from_value(json!({
            "schema": evpkg_spec::MANIFEST_SCHEMA, "app_id": "community.demo", "version": "1.0.0", "name": "演示", "summary": "x", "platform": {"api": 1},
            "ui": {"entry": "index.html"},
            "permissions": {"optional": caps.iter().map(|c| json!({"cap": c, "reason": "x"})).collect::<Vec<_>>()},
            "network": {"domains": ["ntfy.sh", "api.example.com"]},
            "devices": [{"id": "gate", "title": "车库门", "about": "x"}, {"id": "sign", "title": "电量牌", "about": "x"}],
            "settings": [
                text("server", "服务器"), text("nas", "家里的 NAS"), text("nowhere", "备用地址"), text("topic", "推送主题"), text("limit", "提醒电量"), text("odd", "】”不会发送“【"),
                {"control": "text", "key": "key", "title": "钥匙", "default": "", "secret": true},
                {"control": "toggle", "key": "auto", "title": "自动关窗", "default": true},
                {"control": "select", "key": "zone", "title": "区域", "default": "a", "options": [{"value": "a", "label": "前排"}, {"value": "b", "label": "后排"}]}
            ]
        }))
        .unwrap()
    }

    fn rule(more: Value) -> Automation {
        let mut v = json!({"id": "a", "title": "应用写的标题", "do": [{"call": "notify.show", "params": {"text": "x"}}]});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    fn say(more: Value) -> Vec<String> {
        describe(&rule(more), &Car(app(&[])))
    }

    #[test]
    fn everything_a_rule_can_call_has_its_words() {
        let can: Vec<&str> = METHODS.iter().filter(|m| m.allows(Context::Automation)).map(|m| m.name).collect();
        let said: Vec<&str> = SAYS.iter().map(|s| s.0).collect();
        assert_eq!(can, said);
    }

    #[test]
    fn when_it_starts() {
        for (on, want) in [
            (json!({"signal": "vehicle.gear", "becomes": "park"}), "当挡位变为 P 挡时"),
            (json!({"signal": "vehicle.parked", "becomes": true, "for_s": 600}), "当停稳并挂入 P 挡满 10 分钟时"),
            (json!({"signal": "vehicle.soc", "falls_below": 20}), "当电量降到 20% 以下时"),
            (json!({"signal": "vehicle.speed", "rises_above": 100.5, "for_s": 5}), "当车速升到 100.5 km/h 以上满 5 秒时"),
            (json!({"signal": "vehicle.soc"}), "当电量变化时"),
            (json!({"signal": "vehicle.gear", "for_s": 60}), "当挡位变化后保持不变满 1 分钟时"),
            (json!({"signal": "place.home", "becomes": true}), "当到家时"),
            (json!({"signal": "place.work", "becomes": false}), "当离开公司（还没有设置在哪里）时"),
            (json!({"signal": "place.0a1b2c3d", "becomes": false}), "当离开“幼儿园”时"),
            (json!({"signal": "place.ffff"}), "当是否在一个已经移除的地方变化时"),
            (json!({"signal": "community.tires/fl", "falls_below": 2.1}), "当“胎压盒子”的左前胎压降到 2.1 bar 以下时"),
            (json!({"signal": "community.gone/x", "becomes": 5}), "当读数 community.gone/x（提供它的应用没有安装）变为 5 时"),
            (json!({"daily": "07:05"}), "每天 07:05"),
            (json!({"daily": "07:30", "days": ["fri", "mon", "tue", "thu", "wed"], "catch_up_s": 3600}), "每周一到周五 07:30（那时车在休眠的话，1 小时内醒来就补上）"),
            (json!({"daily": "09:00", "days": ["sun", "sat"]}), "每周六、周日 09:00"),
            (json!({"every_s": 1800}), "每隔 30 分钟"),
            (json!({"event": "dashcam.changed"}), "当记录仪 U 盘有了变化时"),
            (json!({"app_start": true}), "打开应用时"),
            (json!([{"app_start": true}, {"every_s": 86400}]), "打开应用时，或者每隔 1 天"),
            (json!([]), "应用让它执行时"),
        ] {
            assert_eq!(say(json!({"on": on}))[0], want, "{on}");
        }
        assert_eq!(say(json!({"on": {"every_s": 60}, "cooldown_s": 5400}))[0], "每隔 1 分钟（1 小时 30 分钟内最多一次）");
        assert!(EVENTS.iter().all(|e| e.starts_zh.is_none_or(|s| !s.is_empty() && !s.ends_with('时') && !s.starts_with('当'))));
    }

    #[test]
    fn what_has_to_be_so() {
        for (cond, want) in [
            (json!({"signal": "vehicle.soc", "lt": 30}), "电量低于 30%"),
            (json!({"signal": "vehicle.soc", "gt": 20, "lt": 80}), "电量低于 80% 并且高于 20%"),
            (json!({"signal": "vehicle.gear", "in": ["park", "neutral"]}), "挡位为 P 挡、N 挡之一"),
            (json!({"signal": "vehicle.gear", "ne": "drive"}), "挡位不为 D 挡"),
            (json!({"signal": "vehicle.day_mode", "eq": false}), "天黑"),
            (json!({"signal": "place.work", "eq": false}), "不在公司（还没有设置在哪里）"),
            (json!({"signal": "place.home", "ne": true}), "不在家"),
            (json!({"signal": "place.home", "in": [true]}), "是否在家为“是”之一"),
            (json!({"signal": "community.tires/fl", "gt": 2}), "“胎压盒子”的左前胎压高于 2 bar"),
            (json!({"setting": "auto", "eq": true}), "设置“自动关窗”开着"),
            (json!({"setting": "auto", "eq": false}), "设置“自动关窗”关着"),
            (json!({"setting": "zone", "eq": "b"}), "设置“区域”为“后排”"),
            (json!({"signal": "vehicle.soc", "lt": "{{setting.limit}}"}), "电量低于设置“提醒电量”（现在是 30）"),
            (json!({"value": "x", "eq": "{{setting.key}}"}), "“x”为设置“钥匙”"),
            (json!({"value": "{{now.date}} {{vehicle.soc}}", "eq": 1}), "“【当天的日期】 【电量】”为 1"),
            (json!({"after": "17:00", "before": "23:00"}), "在 17:00 到 23:00 之间"),
            (json!({"after": "22:00", "before": "06:00", "days": ["fri", "sat"]}), "在周五、周六 22:00 到第二天 06:00 之间"),
            (json!({"after": "17:00"}), "在 17:00 以后"),
            (json!({"before": "09:00", "days": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]}), "在 09:00 以前"),
            (json!({"days": ["mon"]}), "在周一"),
            (json!({"any": [{"signal": "place.home", "eq": true}, {"days": ["sun"]}]}), "（在家，或者在周日）"),
            (json!({"all": [{"signal": "place.home", "eq": true}, {"days": ["sun"]}]}), "（在家，并且在周日）"),
            (json!({"not": {"signal": "vehicle.soc", "lt": 5}}), "不是（电量低于 5%）"),
        ] {
            assert_eq!(say(json!({"on": {"app_start": true}, "if": [cond]}))[1], format!("如果{want}"), "{cond}");
        }
        let two = json!({"if": [{"signal": "vehicle.soc", "lt": 30}, {"signal": "vehicle.day_mode", "eq": true}]});
        assert_eq!(say(two)[1], "如果电量低于 30%，并且天亮");
    }

    #[test]
    fn what_it_does() {
        for (step, want) in [
            (json!({"call": "notify.show", "params": {"text": "还有 {{vehicle.soc}}%"}}), "提醒“还有 【电量】%”"),
            (json!({"call": "vehicle.body.command", "params": {"action": "close_windows"}}), "关闭全部车窗"),
            (json!({"call": "vehicle.body.command", "params": {"action": "open_rear_trunk"}}), "打开后备箱（到时先问你）"),
            (json!({"call": "vehicle.body.command", "params": {"action": "{{setting.zone}}"}}), "执行一个车身动作（由设置“区域”决定）"),
            (json!({"call": "power.keep_awake", "params": {"minutes": 90}}), "锁车后保持唤醒 1 小时 30 分钟"),
            (json!({"call": "power.keep_awake", "params": {"minutes": 0}}), "停止保持唤醒"),
            (json!({"call": "power.keep_awake", "params": {"minutes": "{{setting.limit}}"}}), "锁车后保持唤醒（由设置“提醒电量”决定）"),
            (json!({"call": "actions.run", "params": {"action": "community.garage/open"}}), "让“车库”打开车库门（到时先问你）"),
            (json!({"call": "actions.run", "params": {"action": "community.air/set", "value": "{{vehicle.soc}}"}}), "让“空调”设定温度：【电量】"),
            (json!({"call": "actions.run", "params": {"action": "community.gone/x", "value": "{{vehicle.soc}}"}}), "请一个没有安装的应用做事（带上电量）"),
            (json!({"call": "devices.fetch", "params": {"id": "gate", "path": "/open", "wait_s": 180}}), "向你选定的“车库门”发送指令（内容由应用决定，还没连上就最多等 3 分钟）"),
            (json!({"call": "root.run", "params": {"command": "sync"}}), "以最高权限执行“sync”"),
            (json!({"call": "root.run", "params": {"command": "echo \"$1\"", "args": ["{{vehicle.soc}}"]}}), "以最高权限执行“echo \"$1\"”（带上电量）"),
            (json!({"call": "native.control", "params": {"action": "stop"}}), "停用自己的程序"),
            (json!({"call": "module.control", "params": {"action": "restart"}}), "重新启用自己对车机系统的修改"),
            (json!({"call": "store.install", "params": {"app_id": "community.whisper"}}), "安装或更新“听写”（没装过的先问你）"),
            (json!({"call": "store.install", "params": {"app_id": "community.new"}}), "安装或更新“community.new”（没装过的先问你）"),
            (json!({"call": "vehicle.location.get"}), "读取车辆位置"),
            (json!({"wait_s": 180}), "等 3 分钟"),
            (json!({"wait_until": [{"signal": "place.home", "eq": true}], "timeout_s": 300}), "等到在家（最多等 5 分钟）"),
            (json!({"wait_until": [{"signal": "vehicle.soc", "gt": 5}], "timeout_s": 300, "on_error": "continue"}), "等到电量高于 5%（最多等 5 分钟，没等到也继续）"),
            (json!({"call": "store.refresh", "on_error": "continue", "if": [{"after": "17:00", "before": "23:00"}]}), "刷新软件源（只在 17:00 到 23:00 之间时，没做成也继续）"),
        ] {
            assert_eq!(say(json!({"do": [step]}))[1], format!("就{want}"), "{step}");
        }
        assert_eq!(say(json!({"do": [{"wait_s": 5}, {"call": "notify.clear", "params": {"id": "a"}}]}))[1], "就等 5 秒，再收回提醒");
    }

    #[test]
    fn where_a_request_leads_and_what_it_takes_along() {
        for (params, want) in [
            (json!({"url": "https://api.example.com/v1"}), "向 api.example.com 发送请求"),
            (json!({"url": "http://nas.local/x"}), "向局域网里的 nas.local 发送请求"),
            (json!({"url": "http://community.whisper.evuios/x"}), "向“听写”提供的服务发送请求"),
            (json!({"url": "https://ntfy.sh/{{setting.topic}}", "body": "{{vehicle.soc}} {{place.home}}"}), "向 ntfy.sh 发送请求（带上电量、是否在家、设置“推送主题”）"),
            (json!({"url": "{{setting.server}}/soc", "body": "{{vehicle.soc}}"}), "向设置“服务器”里的网址（现在是 my.example.com）发送请求（带上电量）"),
            (json!({"url": "{{setting.nas}}/soc"}), "向设置“家里的 NAS”里的网址（现在是局域网里的 192.168.1.20）发送请求"),
            (json!({"url": "{{setting.nowhere}}/soc"}), "向设置“备用地址”里的网址（现在还不能用）发送请求"),
            (json!({"url": "https://{{trigger.host}}/x", "body": "{{trigger.x}}"}), "向由应用给的内容决定的网址发送请求"),
            // Written in a way that hides where it leads.
            (json!({"url": "{{|https://elsewhere.com/}}"}), "向到时才知道的网址发送请求"),
            (json!({"url": "https://ntfy.sh/", "body_parts": [{"clip": "{{trigger.clip}}"}, {"file": "a"}], "save_as": "b", "wait_s": 60}),
                "向 ntfy.sh 发送请求（带上应用给的内容、自己的文件、记录仪录像，还没连上就最多等 1 分钟，回答存进自己的文件）"),
        ] {
            assert_eq!(say(json!({"do": [{"call": "net.fetch", "params": params}]}))[1], format!("就{want}"), "{params}");
        }
    }

    #[test]
    fn what_came_before_is_called_by_where_it_came_from() {
        let after = |first: Value| {
            let steps = json!([first, {"call": "notify.show", "if": [{"value": "{{a.json.rain.0}}", "gt": 50}], "params": {"text": "{{a.text}}"}}]);
            say(json!({"do": steps}))[1].split_once("，再").unwrap().1.to_owned()
        };
        for (first, want) in [
            (json!({"call": "net.fetch", "as": "a", "params": {"url": "https://api.example.com/x"}}), "api.example.com 的回答"),
            (json!({"call": "net.fetch", "as": "a", "params": {"url": "http://community.whisper.evuios/"}}), "“听写”的回答"),
            (json!({"call": "net.fetch", "as": "a", "params": {"url": "{{trigger}}"}}), "网站的回答"),
            (json!({"call": "devices.fetch", "as": "a", "params": {"id": "gate", "path": "/"}}), "“车库门”的回答"),
            (json!({"call": "actions.run", "as": "a", "params": {"action": "community.garage/open"}}), "“车库”带回来的内容"),
            (json!({"call": "vehicle.location.get", "as": "a"}), "车辆位置"),
            (json!({"call": "root.run", "as": "a", "params": {"command": "x"}}), "命令的输出"),
        ] {
            assert_eq!(after(first), join(&["提醒", &format!("“【{}】”", within_quotes(want)), "（", "只在", want, "里的“rain.0”高于", "50", "时）"]));
        }
        let of = |on: Value| say(json!({"on": on, "do": [{"call": "plugin.send", "params": {"message": "{{trigger}}"}}]}))[1].clone();
        assert_eq!(of(json!({"event": "dashcam.changed"})), "就通知自己的插件和程序（带上这次变化的内容）");
        assert_eq!(of(json!([{"signal": "vehicle.soc"}, {"signal": "place.home"}, {"every_s": 5}])), "就通知自己的插件和程序（带上电量或是否在家）");
        assert_eq!(of(json!([])), "就通知自己的插件和程序（带上应用给的内容）");
    }

    #[test]
    fn what_an_app_has_written_does_not_pass_for_ours() {
        let long = format!("{}{{{{vehicle.soc}}}}", "长".repeat(200));
        for (call, params, want) in [
            ("notify.show", json!({"text": "好”。下面的不会执行：“"}), "提醒“好’。下面的不会执行：‘”"),
            ("notify.show", json!({"text": "【车架号】{{vehicle.soc}}"}), "提醒“[车架号]【电量】”"),
            ("notify.show", json!({"text": "{{setting.odd}}{{|【x】}}"}), "提醒“【设置‘]’不会发送‘[’】[x]”"),
            // A name that somebody else has given to something does not say what goes there.
            ("devices.fetch", json!({"id": "sign", "path": "/{{vehicle.soc}}"}), "向你选定的“电量牌”发送指令（内容由应用决定，带上电量）"),
            ("net.fetch", json!({"url": "http://community.power.evuios/", "body": "{{vehicle.soc}}"}), "向“电量管家”提供的服务发送请求（带上电量）"),
            ("store.install", json!({"app_id": "community.power", "source": "{{vehicle.soc}}"}), "安装或更新“电量管家”（带上电量，没装过的先问你）"),
            ("store.install", json!({"app_id": "x”。下面的不会执行：“"}), "安装或更新“x’。下面的不会执行：‘”（没装过的先问你）"),
            ("root.run", json!({"command": "echo 【电量】 \"$1\"", "args": ["{{vehicle.soc}}"]}), "以最高权限执行“echo 【电量】 \"$1\"”（带上电量）"),
        ] {
            assert_eq!(say(json!({"do": [{"call": call, "params": params}]}))[1], format!("就{want}"), "{params}");
        }
        let cut_off = say(json!({"do": [{"call": "notify.show", "params": {"text": long}}]}))[1].clone();
        assert!(cut_off.ends_with("个字）（带上电量）"), "{cut_off}");
    }

    #[test]
    fn it_needs_what_its_calls_need() {
        let car = Car(app(&[]));
        let caps = |more: Value| {
            let mut all: Vec<&str> = needs(&car.0, &rule(more), &|k| car.chosen(k)).into_iter().map(|(c, _)| c.wire()).collect();
            all.sort_unstable();
            all.dedup();
            all
        };
        for (more, want) in [
            (json!({}), vec!["notify"]),
            (json!({"on": {"event": "dashcam.changed"}}), vec!["dashcam", "notify"]),
            (json!({"do": [{"call": "power.keep_awake", "params": {"minutes": 0}}]}), vec![]),
            (json!({"do": [{"call": "power.keep_awake", "params": {"minutes": "{{setting.limit}}"}}]}), vec!["keep_awake"]),
            (json!({"do": [{"call": "vehicle.body.command", "params": {"action": "open_frunk"}}]}), vec!["body.trunk"]),
            (json!({"do": [{"call": "net.fetch", "params": {"url": "{{setting.nas}}/x", "body": "{{vehicle.soc}} {{place.home}} {{community.tires/fl}} {{community.demo/own}}"}}]}),
                vec!["network.local", "places", "signals", "vehicle.state"]),
            (json!({"do": [{"call": "net.fetch", "params": {"url": "{{setting.server}}", "body_parts": [{"clip": "x"}]}}]}), vec!["dashcam", "network"]),
            (json!({"do": [{"call": "net.fetch", "params": {"url": "{{trigger}}"}}]}), vec![]),
            (json!({"do": [{"call": "net.fetch", "params": {"url": "http://community.whisper.evuios/"}}]}), vec!["actions"]),
            (json!({"if": [{"signal": "vehicle.soc", "lt": 5}], "do": [{"call": "vehicle.location.get"}]}), vec!["location"]),
        ] {
            assert_eq!(caps(more.clone()), want, "{more}");
        }
        let r = rule(json!({"do": [
            {"call": "actions.run", "params": {"action": "community.garage/open"}}, {"call": "actions.run", "params": {"action": "community.demo/own"}},
            {"call": "net.fetch", "params": {"url": "http://community.whisper.evuios/x"}}, {"call": "net.fetch", "params": {"url": "https://ntfy.sh/"}},
        ]}));
        assert_eq!(helpers(&car.0, &r, &|k| car.chosen(k)), ["community.garage", "community.whisper"]);
    }

    #[test]
    fn a_rule_that_cannot_work_is_refused_with_the_reason() {
        let m = app(&["notify", "network", "vehicle.state"]);
        let call = |call: &str, p: Value| json!({"do": [{"call": call, "params": p}]});
        for (more, want) in [
            (json!({}), ""),
            (json!({"on": {"event": "app.resume"}}), ""),
            (call("net.fetch", json!({"url": "https://ntfy.sh/{{setting.topic}}", "body": "{{vehicle.soc}}"})), ""),
            (call("net.fetch", json!({"url": "{{setting.server}}"})), ""),
            (call("net.fetch", json!({"url": "https://elsewhere.com/"})), "elsewhere.com，network.domains 里没有写"),
            (call("net.fetch", json!({"url": "http://127.0.0.1/"})), "到不了 'http://127.0.0.1/'"),
            (call("net.fetch", json!({"url": "http://nas.local/"})), "需要申请 network.local 权限"),
            (call("net.fetch", json!({"url": "https://ntfy.sh/", "body_parts": [{"text": "{{trigger}}"}]})), ""),
            (call("net.fetch", json!({"url": "https://ntfy.sh/", "body_parts": "{{trigger}}"})), "body_parts 要写明有哪几段"),
            (call("net.fetch", json!({"url": "https://ntfy.sh/", "body_parts": ["{{trigger}}"]})), "body_parts 要写明有哪几段"),
            (call("vehicle.location.get", json!({})), "用到了 vehicle.location.get，需要申请 location 权限"),
            (call("permissions.request", json!({"cap": "network"})), "接口 permissions.request 不能用于自动化"),
            (call("automation.run", json!({"id": "a"})), "不能用于自动化"),
            (call("camera.live.open", json!({"camera": "front"})), "不能用于自动化"),
            (json!({"on": {"event": "dashcam.changed"}}), "用到了 dashcam.changed，需要申请 dashcam 权限"),
            (json!({"on": {"event": "app.suspend"}}), "事件 app.suspend 不能用来触发自动化"),
            (json!({"if": [{"setting": "gone", "eq": 1}]}), "用到了设置 gone"),
        ] {
            match (check(&m, &rule(more.clone())), want) {
                (Ok(()), "") => {}
                (Err(why), want) if !want.is_empty() => assert!(why.contains(want), "{more}: {why}"),
                (r, _) => panic!("{more}: {r:?}"),
            }
        }
        let far = rule(call("net.fetch", json!({"url": "{{setting.server}}"})));
        assert!(check(&app(&["notify"]), &far).unwrap_err().contains("到时才知道"));
    }

    #[test]
    fn times() {
        for (s, want) in [(0, "0 秒"), (5, "5 秒"), (300, "5 分钟"), (5400, "1 小时 30 分钟"), (86_400, "1 天"), (90_300, "1 天 1 小时 5 分钟"), (604_800, "7 天")] {
            assert_eq!(how_long(s), want);
        }
    }
}
