//! 有哨兵警报时，把时间、镜头和截图发到车主填的地址；U 盘满了、拔掉了、开着车却没有新录像，也说一声。
//! 开不开、发到哪里、带不带截图和地点，由车主在页面里决定，存在 `push` 里，这里只照着做。
mod evuios;
mod md5;

use std::collections::{BTreeMap, BTreeSet};

use evuios::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const MINUTE: i64 = 60_000;
/// 一次看最近这么多个事件，更早的不会是新的。
const RECENT: usize = 50;
/// 一段录像大约一分钟，这么多分钟没有新的，就是少了好几段。
const TOO_LONG: u32 = 5;
/// 企业微信不收更大的图片。
const MAX_PHOTO: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Service {
    #[default]
    Wecom,
    Ntfy,
    Webhook,
}

/// 车主在页面里选的。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Choices {
    on: bool,
    /// 什么时候打开的，在那以前发生的不发。
    since: i64,
    service: Service,
    url: String,
    /// 仅有车主主动填写后才把远程入口附在警报里。
    live_origin: String,
    photo: bool,
    place: bool,
    /// U 盘有问题也提醒。
    drive: bool,
}

/// `dashcam.events` 里的一个。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Happened {
    id: String,
    kind: String,
    time: String,
    reason: String,
    city: String,
    street: String,
    latitude: Option<f64>,
    longitude: Option<f64>,
    trigger_camera: Option<String>,
    encrypted: bool,
    thumbnail: Option<String>,
}

/// 已经发过的，和打开推送时就在盘上的。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Seen {
    /// 属于哪一次打开。
    since: i64,
    ids: BTreeSet<String>,
    /// 一次看不完所有事件，比这更早的都算看过。
    before: String,
}

impl Seen {
    /// 盘上这些里哪些还没发，新的在前。第一次看，或者换了一个盘，原来就有的只记下来。
    /// `told`：EvuiOS 说是刚刚发生的。
    fn new_ones(&mut self, since: i64, all: &[Happened], told: &BTreeSet<String>) -> Vec<Happened> {
        let name = |e: &Happened| e.id.rsplit('/').next().unwrap_or_default().to_owned();
        let alarms = || all.iter().filter(|e| e.kind == "sentry");
        let known: BTreeSet<String> = alarms().map(|e| e.id.clone()).filter(|id| !told.contains(id)).collect();
        let another_drive = !self.ids.is_empty() && !known.is_empty() && self.ids.is_disjoint(&known);
        if self.since != since || another_drive {
            *self = Self { since, ids: known, before: String::new() };
        } else {
            self.ids.retain(|id| known.contains(id));
        }
        if all.len() >= RECENT {
            self.before = all.last().map(name).unwrap_or_default().max(std::mem::take(&mut self.before));
        }
        alarms().filter(|e| told.contains(&e.id) || !self.ids.contains(&e.id) && name(e) > self.before).cloned().collect()
    }
}

/// U 盘的情况里，重启以后也要记得的。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// 上次看的时候插着。从来没插过是车主自己的选择，不用提醒。
    there: bool,
    /// 提醒过、还没有好转的，每件事只说一次。
    said: BTreeSet<String>,
}

#[derive(Default)]
struct Drive {
    kept: Kept,
    saved: Kept,
    latest: Option<String>,
    /// 多少分钟读不到盘了，和多少分钟一直在开却没有新的录像了。每分钟看一次，数看了几次：
    /// 车睡着的时候不算，时钟校准也不会弄错。
    gone: Option<u32>,
    quiet: u32,
}

#[derive(Default)]
struct Sentry {
    choices: Choices,
    seen: Seen,
    told: BTreeSet<String>,
    /// 还没有截图的，和第一次看到的时间：车可能正在写。
    unfinished: BTreeMap<String, i64>,
    /// 还没发出去的提醒。
    alerts: Vec<String>,
    drive: Drive,
    /// 正在查或者正在发。一次只做一件，`again` 是做完还要再看一次。
    busy: bool,
    again: bool,
    /// 连着几次没有发出去。
    failed: u32,
    /// 没有发出去，时间没到不再试。
    resting: bool,
}

impl Plugin for Sentry {
    fn start(&mut self, host: &mut Host<Self>) {
        read(host, "seen", |me, host, seen| {
            me.seen = seen;
            read(host, "drive", |me, host, kept: Kept| {
                (me.drive.kept, me.drive.saved) = (kept.clone(), kept);
                me.choose(host);
            });
        });
    }

    fn event(&mut self, host: &mut Host<Self>, event: Event) {
        match event {
            Event::Message(m) if m["type"] == "push" => self.choose(host),
            // 车主刚刚允许，或者收回了。
            Event::Other { name, .. } if name == "permission.changed" => self.choose(host),
            Event::Message(m) if m["type"] == "test" => self.test(host),
            Event::Timer(id) if id == "minute" => self.minute(host),
            Event::Timer(id) => {
                self.resting &= id != "retry";
                self.look(host);
            }
            Event::Other { name, data } if name == "dashcam.changed" && self.choices.on => {
                self.drive_is(host, &data);
                let id = data["event"]["id"].as_str().filter(|_| data["event"]["kind"] == "sentry");
                self.told.extend(id.filter(|id| !self.seen.ids.contains(*id)).map(str::to_owned));
                if id.is_some() || data["what"] == "connected" {
                    self.look(host);
                }
            }
            _ => {}
        }
    }
}

impl Sentry {
    /// 刚刚启动，或者车主改了主意。
    fn choose(&mut self, host: &mut Host<Self>) {
        read(host, "push", |me, host, choices| {
            me.choices = choices;
            (me.failed, me.resting) = (0, false);
            host.send("timer.cancel", json!({"id": "retry"}));
            if !(me.choices.on && me.choices.drive) {
                me.alerts.clear();
                me.drive.kept.said.clear();
                me.keep(host);
                host.send("timer.cancel", json!({"id": "minute"}));
            }
            if !me.choices.on {
                return me.told.clear();
            }
            if me.choices.drive {
                host.send("timer.set", json!({"id": "minute", "every_s": 60}));
            }
            host.call("dashcam.disk", json!({}), |me, host, r| {
                if let Ok(r) = r {
                    me.drive_is(host, &r["disk"]);
                }
                me.look(host);
            });
        });
    }

    /// 有要发的就发。
    fn look(&mut self, host: &mut Host<Self>) {
        if !self.choices.on || self.resting {
            return;
        }
        if self.busy {
            self.again = true;
            return;
        }
        self.busy = true;
        if !self.alerts.is_empty() {
            let n = self.alerts.len();
            let m = Message { title: "记录仪提醒", text: self.alerts.join("\n"), ..Message::default() };
            return self.send(host, &m, move |me, _| drop(me.alerts.drain(..n.min(me.alerts.len()))));
        }
        host.call("dashcam.events", json!({"limit": RECENT}), |me, host, r| {
            // 没有插盘，或者车主还没有同意。
            let Some(all) = r.ok().and_then(|mut r| serde_json::from_value::<Vec<Happened>>(r["events"].take()).ok()) else { return me.done(host) };
            let before = me.seen.clone();
            let new = me.seen.new_ones(me.choices.since, &all, &me.told);
            if me.seen != before {
                save(host, "seen", &me.seen);
            }
            me.told.retain(|id| new.iter().any(|e| e.id == *id));
            me.unfinished.retain(|id, _| new.iter().any(|e| e.id == *id));
            // 原因和截图最后才写，也可能一直没有。EvuiOS 说到的已经等过了。
            let now = host.now_ms();
            let is_whole = |e: &Happened| e.thumbnail.is_some() && !e.reason.is_empty();
            let (ready, writing): (Vec<_>, Vec<_>) =
                new.into_iter().partition(|e| is_whole(e) || me.told.contains(&e.id) || now - *me.unfinished.entry(e.id.clone()).or_insert(now) >= MINUTE);
            if !writing.is_empty() {
                host.send("timer.set", json!({"id": "settle", "after_s": 60}));
            }
            let ids: Vec<String> = ready.iter().map(|e| e.id.clone()).collect();
            let Some(e) = ready.into_iter().next() else { return me.done(host) };
            let Some(photo) = e.thumbnail.clone().filter(|_| me.choices.photo) else { return me.report(host, &e, None, ids) };
            host.call("dashcam.read", json!({"path": photo, "length": MAX_PHOTO}), move |me, host, r| {
                let photo = r.ok().filter(|r| r["size"].as_u64().is_some_and(|n| n <= MAX_PHOTO)).and_then(|r| r["base64"].as_str().map(str::to_owned));
                // 加密过的不再是图片。
                me.report(host, &e, photo.filter(|p| p.starts_with("iVBORw0KGgo")), ids);
            });
        });
    }

    fn report(&mut self, host: &mut Host<Self>, e: &Happened, photo: Option<String>, ids: Vec<String>) {
        let m = alarm(e, photo, &self.choices, ids.len());
        self.send(host, &m, move |me, host| {
            me.told.retain(|id| !ids.contains(id));
            me.seen.ids.extend(ids);
            save(host, "seen", &me.seen);
        });
    }

    fn send(&mut self, host: &mut Host<Self>, m: &Message, then: impl FnOnce(&mut Self, &mut Host<Self>) + 'static) {
        deliver(host, &self.choices, m, |me, host, r| {
            let error = match r {
                Ok(note) => {
                    then(me, host);
                    (me.failed, me.again) = (0, true);
                    note
                }
                Err(e) => {
                    (me.failed, me.resting) = ((me.failed + 1).min(7), true);
                    host.send("timer.set", json!({"id": "retry", "after_s": (15 << me.failed).min(1800)}));
                    Some(e)
                }
            };
            if let Some(e) = &error {
                host.warn(e);
            }
            let at = host.now_ms();
            save(host, "last", &json!({"at": at, "error": error}));
            host.to_page(json!({"type": "sent"}));
            me.done(host);
        });
    }

    fn done(&mut self, host: &mut Host<Self>) {
        self.busy = false;
        if std::mem::take(&mut self.again) {
            self.look(host);
        }
    }

    fn test(&mut self, host: &mut Host<Self>) {
        host.to_page(json!({"type": "testing"}));
        read(host, "push", |_, host, to: Choices| {
            let m = Message { title: "哨兵推送测试", text: "收到这条消息，说明推送已经可以使用。".into(), ..Message::default() };
            deliver(host, &to, &m, |_, host, r| host.to_page(json!({"type": "tested", "error": r.err()})));
        });
    }

    /// `d`：`dashcam.disk` 或者 `dashcam.changed` 里的，没有插盘时没有大小。
    fn drive_is(&mut self, host: &mut Host<Self>, d: &Value) {
        let Some((total, free)) = d["total_bytes"].as_f64().zip(d["free_bytes"].as_f64()) else {
            if self.drive.kept.there {
                self.drive.gone.get_or_insert(0);
            }
            return;
        };
        (self.drive.gone, self.drive.kept.there) = (None, true);
        let latest = d["latest"].as_str().map(str::to_owned);
        if latest != self.drive.latest {
            (self.drive.latest, self.drive.quiet) = (latest, 0);
        }
        self.say(host, "missing", None);
        self.say(host, "space", short_of_space(total, free));
    }

    fn minute(&mut self, host: &mut Host<Self>) {
        if let Some(n) = &mut self.drive.gone {
            (*n, self.drive.quiet) = (*n + 1, 0);
            if *n > TOO_LONG {
                self.say(host, "missing", Some("超过 5 分钟读不到记录仪 U 盘，期间不会保存录像。".into()));
            }
            return;
        }
        if !self.drive.kept.there {
            return;
        }
        host.call("vehicle.state.get", json!({}), |me, host, r| {
            let car: VehicleState = r.ok().and_then(|r| serde_json::from_value(r).ok()).unwrap_or_default();
            let driving = matches!(car.gear.value.as_deref(), Some("drive" | "reverse"));
            me.drive.quiet = if driving { me.drive.quiet + 1 } else { 0 };
            me.say(host, "quiet", (me.drive.quiet > TOO_LONG).then(|| "车在行驶，但超过 5 分钟没有新的录像，请检查记录仪是否已停止。".into()));
        });
    }

    /// 坏了说一次，好了以后再坏才再说。
    fn say(&mut self, host: &mut Host<Self>, what: &str, trouble: Option<String>) {
        if !(self.choices.on && self.choices.drive) {
            return;
        }
        match trouble {
            None => drop(self.drive.kept.said.remove(what)),
            Some(text) => {
                if self.drive.kept.said.insert(what.into()) {
                    self.alerts.push(text);
                    self.look(host);
                }
            }
        }
        self.keep(host);
    }

    fn keep(&mut self, host: &mut Host<Self>) {
        if self.drive.kept != self.drive.saved {
            self.drive.saved = self.drive.kept.clone();
            save(host, "drive", &self.drive.saved);
        }
    }
}

fn read<T: DeserializeOwned + Default>(host: &mut Host<Sentry>, key: &str, then: impl FnOnce(&mut Sentry, &mut Host<Sentry>, T) + 'static) {
    host.call("storage.get", json!({"key": key}), |me, host, r| {
        then(me, host, r.ok().and_then(|mut r| serde_json::from_value(r["value"].take()).ok()).unwrap_or_default());
    });
}

fn save(host: &mut Host<Sentry>, key: &str, value: &impl Serialize) {
    host.send("storage.set", json!({"key": key, "value": value}));
}

/// 还能录多久看剩多少，大的 U 盘看占多少。
fn short_of_space(total: f64, free: f64) -> Option<String> {
    let (share, left) = (free / total.max(1.0), format!("{:.1} GB", free / 1e9));
    match () {
        () if free < 2e9 || share < 0.03 && free < 8e9 => Some(format!("U 盘只剩 {left}，新的录像可能存不进去。")),
        () if free < 8e9 || share < 0.1 => Some(format!("U 盘空间不多了，剩余 {left}。")),
        () => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Message {
    title: &'static str,
    text: String,
    /// PNG，写成 base64。
    photo: Option<String>,
    /// 自定义地址多收到一份原始内容。
    event: Value,
}

/// 盘上写的什么都可能有：太长的截短，换行之类的去掉。
fn short(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(80).collect()
}

/// `count`：这一条说的是几个新事件。
fn alarm(e: &Happened, photo: Option<String>, c: &Choices, count: usize) -> Message {
    let nowhere = Happened::default();
    let at = if c.place { e } else { &nowhere };
    let (city, street, reason) = (short(&at.city), short(&at.street), short(&e.reason));
    let mut lines = vec![format!("时间：{}", short(&e.time).replace('T', " "))];
    let place = format!("{city} {street}");
    if !place.trim().is_empty() {
        lines.push(format!("地点：{}", place.trim()));
    }
    lines.push(format!("原因：{}", match reason.as_str() {
        "sentry_aware_object_detection" => "有人或物体靠近",
        "sentry_aware_accel" => "车身震动",
        r if r.is_empty() || r.starts_with("sentry_") => "哨兵警报",
        r => r,
    }));
    lines.extend(e.trigger_camera.as_deref().map(|c| format!("镜头：{}", match c.split('_').next() {
        Some("back") => "后视",
        Some("left") => "左侧",
        Some("right") => "右侧",
        _ => "前视",
    })));
    if count > 1 {
        lines.push(format!("短时间内共 {count} 个新事件，以上是最近一个"));
    }
    if e.encrypted {
        lines.push("这段录像已被车辆加密，只能用特斯拉自带的记录仪查看".into());
    }
    if c.photo && photo.is_none() {
        lines.push("（没有可用的截图）".into());
    }
    let event = json!({
        "timestamp": e.time, "city": city, "street": street, "latitude": at.latitude, "longitude": at.longitude,
        "reason": reason, "camera": e.trigger_camera, "encrypted": e.encrypted, "count": count,
    });
    Message { title: "哨兵警报", text: lines.join("\n"), photo, event }
}

impl Message {
    // 盘上的文字不能进入请求头。链接只带机位，不含密码或凭据。
    fn live_link(&self, origin: &str) -> Option<String> {
        if self.event.is_null() && self.title != "哨兵推送测试" {
            return None;
        }
        let host = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://"))?;
        if host.is_empty() || host.len() > 260 || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)) {
            return None;
        }
        let camera = match self.event["camera"].as_str() {
            Some(c @ ("back" | "left_repeater" | "right_repeater" | "left_pillar" | "right_pillar")) => c,
            _ => "front",
        };
        Some(format!("{origin}/open/evui.sentry-viewer#live/{camera}"))
    }

    /// 企业微信的文字和图片是两条，其他的一条就够。
    fn requests(&self, to: &Choices) -> (Value, Option<Value>) {
        let post = |body: Value| json!({"url": to.url, "method": "POST", "headers": {"Content-Type": "application/json"}, "body": body.to_string()});
        let link = self.live_link(&to.live_origin);
        let ntfy = |mut headers: Value| {
            if let Some(url) = &link {
                headers["Click"] = json!(url);
            }
            headers
        };
        match (to.service, &self.photo) {
            (Service::Wecom, photo) => {
                let mut content = format!("【{}】\n{}", self.title, self.text);
                if let Some(url) = link {
                    content += &format!("\n查看实时画面 {url}");
                }
                let text = post(json!({"msgtype": "text", "text": {"content": content}}));
                let image = |p: &String| post(json!({"msgtype": "image", "image": {"base64": p, "md5": md5::hex(&from_base64(p).unwrap_or_default())}}));
                (text, photo.as_ref().map(image))
            }
            // 有图片时文字写在请求头里，ntfy 把 `\n` 这两个字符当成换行。
            (Service::Ntfy, Some(p)) => {
                let headers = json!({"Title": self.title, "Message": self.text.replace('\n', "\\n"), "Filename": "sentry.png"});
                (json!({"url": to.url, "method": "PUT", "headers": ntfy(headers), "body_base64": p}), None)
            }
            (Service::Ntfy, None) => (json!({"url": to.url, "method": "POST", "headers": ntfy(json!({"Title": self.title})), "body": self.text}), None),
            (Service::Webhook, photo) => {
                let mime = photo.as_ref().map(|_| "image/png");
                let mut body = json!({"title": self.title, "message": self.text, "event": self.event, "image_mime": mime, "image_base64": photo});
                if let Some(url) = link {
                    body["live_url"] = json!(url);
                }
                (post(body), None)
            }
        }
    }
}

/// `Ok` 里有话说的，是文字到了、截图没有到：不能重发，不然同样的文字会来一遍又一遍。
fn deliver(host: &mut Host<Sentry>, to: &Choices, m: &Message, then: impl FnOnce(&mut Sentry, &mut Host<Sentry>, Result<Option<String>, String>) + 'static) {
    let ((text, photo), service) = (m.requests(to), to.service);
    host.call("net.fetch", text, move |me, host, r| match (accepted(service, r), photo) {
        (Ok(()), Some(photo)) => host.call("net.fetch", photo, move |me, host, r| {
            then(me, host, Ok(accepted(service, r).err().map(|e| format!("文字已送达，截图没有发出：{e}"))));
        }),
        (r, _) => then(me, host, r.map(|()| None)),
    });
}

/// 企业微信不收的时候也回答 200，原因写在内容里。
fn accepted(service: Service, r: Result<Value, ApiError>) -> Result<(), String> {
    let r = r.map_err(|e| e.message)?;
    let status = r["status"].as_u64().unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!("推送服务返回 {status}"));
    }
    let said: Value = r["body_base64"].as_str().and_then(from_base64).and_then(|b| parse(&b).ok()).unwrap_or_default();
    if service == Service::Wecom && said["errcode"] != 0 {
        return Err(format!("企业微信拒绝了消息：{}", short(said["errmsg"].as_str().unwrap_or("没有说明原因"))));
    }
    Ok(())
}

export!(Sentry);

#[cfg(test)]
mod tests {
    use super::*;

    const START: i64 = 1_798_000_000_000;
    const URL: &str = "https://example.com/hook?key=secret";
    /// 能认出来是 PNG 就行。
    const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";

    /// 假的 EvuiOS：一个 U 盘、一份存储、一台车，和收推送的地方。
    struct Car {
        run: Runner<Sentry>,
        store: BTreeMap<String, Value>,
        /// 新的在前。`None` 是没有插。
        drive: Option<Vec<Value>>,
        free: f64,
        clip: u32,
        gear: &'static str,
        photo: Vec<u8>,
        /// 收推送的地方依次怎么回答，说完了就都是 200。
        answers: Vec<Result<(u64, &'static str), &'static str>>,
        got: Vec<Value>,
        said: Vec<Value>,
        timers: BTreeMap<String, Value>,
    }

    fn event(kind: &str, name: &str) -> Value {
        let folder = if kind == "sentry" { "SentryClips" } else { "SavedClips" };
        json!({"id": format!("{folder}/{name}"), "kind": kind, "time": "2026-12-18T22:11:54", "reason": "sentry_aware_accel", "city": "上海市", "street": "南京西路",
            "latitude": 31.23, "longitude": 121.47, "trigger_camera": "left_repeater", "trigger": null, "encrypted": false, "thumbnail": format!("{folder}/{name}/thumb.png"), "segments": []})
    }

    impl Car {
        fn new(service: &str, there: &[&str]) -> Self {
            let push = json!({"on": true, "since": START, "service": service, "url": URL, "photo": false, "place": false, "drive": false});
            let mut c = Self {
                run: Runner::default(), store: [("push".to_owned(), push)].into(), drive: Some(there.iter().rev().map(|n| event("sentry", n)).collect()),
                free: 64e9, clip: 0, gear: "park", photo: PICTURE.to_vec(), answers: Vec::new(), got: Vec::new(), said: Vec::new(), timers: BTreeMap::new(),
            };
            testing::NOW.set(START);
            c.restart();
            c
        }

        fn restart(&mut self) {
            testing::sent();
            self.run = Runner::default();
            self.timers.clear();
            self.run.start();
            self.settle();
        }

        /// 车主在页面里改了设置。
        fn choose(&mut self, change: Value) {
            let push = self.store.get_mut("push").unwrap();
            change.as_object().unwrap().iter().for_each(|(k, v)| push[k] = v.clone());
            self.run.event("plugin.message", json!({"from": "page", "message": {"type": "push"}}));
            self.settle();
        }

        fn disk(&self) -> Value {
            self.drive.as_ref().map_or(Value::Null, |_| json!({"total_bytes": 128e9, "free_bytes": self.free, "latest": self.clip.to_string()}))
        }

        fn settle(&mut self) {
            for _ in 0..200 {
                let calls = testing::sent();
                if calls.is_empty() {
                    return;
                }
                for c in calls {
                    let p = &c["params"];
                    let key = p["key"].as_str().or(p["id"].as_str()).unwrap_or_default().to_owned();
                    let r = match c["method"].as_str().unwrap() {
                        "storage.get" => Ok(json!({"value": self.store.get(&key)})),
                        "storage.set" => {
                            self.store.insert(key, p["value"].clone());
                            Ok(json!({}))
                        }
                        "timer.set" => {
                            self.timers.insert(key, p.clone());
                            Ok(json!({}))
                        }
                        "timer.cancel" => {
                            self.timers.remove(&key);
                            Ok(json!({}))
                        }
                        "dashcam.events" => match &self.drive {
                            Some(all) => Ok(json!({"events": all[..all.len().min(p["limit"].as_u64().unwrap() as usize)]})),
                            None => Err("没有找到记录仪 U 盘"),
                        },
                        "dashcam.disk" => Ok(json!({"disk": self.disk()})),
                        "dashcam.read" => Ok(json!({"base64": to_base64(&self.photo), "size": self.photo.len()})),
                        "vehicle.state.get" => Ok(json!({"gear": {"value": self.gear}, "speed": {"value": 0.0}, "parked": self.gear == "park"})),
                        "net.fetch" => {
                            self.got.push(p.clone());
                            let r = if self.answers.is_empty() { Ok((200, r#"{"errcode":0}"#)) } else { self.answers.remove(0) };
                            r.map(|(status, body)| json!({"status": status, "body_base64": to_base64(body.as_bytes())}))
                        }
                        "plugin.send" => {
                            self.said.push(p["message"].clone());
                            Ok(json!({}))
                        }
                        m => panic!("{m}"),
                    };
                    match r {
                        Ok(r) => self.run.reply(&c, r),
                        Err(why) => self.run.handle(json!({"type": "reply", "id": c["id"], "ok": false, "error": {"code": "network_failed", "message": why}})),
                    }
                }
            }
            panic!("没完没了");
        }

        /// EvuiOS 看到盘上有了变化。
        fn hears(&mut self, what: &str, about: Value) {
            let mut e = self.disk();
            if e.is_null() {
                e = json!({"total_bytes": null, "free_bytes": null, "latest": null});
            }
            (e["what"], e["event"]) = (json!(what), about);
            self.run.event("dashcam.changed", e);
        }

        fn happens(&mut self, name: &str) {
            let e = event("sentry", name);
            self.drive.as_mut().unwrap().insert(0, e.clone());
            self.hears("event", e);
            self.settle();
        }

        fn passes(&mut self, minutes: u32, with_clips: bool) {
            for _ in 0..minutes {
                testing::NOW.set(testing::NOW.get() + MINUTE);
                if with_clips {
                    self.clip += 1;
                    self.hears("clip", Value::Null);
                }
                if self.timers.contains_key("minute") {
                    self.run.event("timer", json!({"id": "minute"}));
                }
                self.settle();
            }
        }

        /// 时间到了。返回等了多久。
        fn rings(&mut self, id: &str) -> u64 {
            let t = self.timers.remove(id).unwrap_or_else(|| panic!("没有 {id}：{:?}", self.timers));
            let s = t["after_s"].as_u64().unwrap();
            testing::NOW.set(testing::NOW.get() + s as i64 * 1000);
            self.run.event("timer", json!({"id": id}));
            self.settle();
            s
        }

        /// 收到的文字，只取最后一行。
        fn got(&mut self) -> Vec<String> {
            std::mem::take(&mut self.got).iter().map(|r| serde_json::from_str::<Value>(r["body"].as_str().unwrap()).unwrap()["message"].as_str().unwrap().to_owned()).collect()
        }

        fn error(&self) -> Value {
            self.store["last"]["error"].clone()
        }
    }

    #[test]
    fn what_happens_is_sent_once_and_what_was_there_before_never() {
        let mut c = Car::new("webhook", &["18_01", "18_02"]);
        assert!(c.got().is_empty());
        c.happens("18_03");
        assert_eq!(c.got().len(), 1);
        c.restart();
        assert!(c.got().is_empty(), "重启不重复发");
        // 插件没在运行时发生的，启动时自己会看到。手动保存的不是警报。
        c.drive.as_mut().unwrap().insert(0, event("sentry", "18_04"));
        c.drive.as_mut().unwrap().insert(0, event("saved", "18_05"));
        c.restart();
        assert_eq!(c.got().len(), 1);

        // 换了一个有旧事件的盘。
        c.drive = Some(vec![event("sentry", "10_02"), event("sentry", "10_01")]);
        c.hears("connected", Value::Null);
        c.settle();
        assert!(c.got().is_empty());
        c.happens("18_06");
        assert_eq!(c.got().len(), 1);
        // 全部删掉以后的第一个，不是另一个盘。
        c.drive = Some(Vec::new());
        c.happens("18_07");
        assert_eq!(c.got().len(), 1);
        c.hears("event", event("saved", "18_08"));
        c.settle();
        assert!(c.got().is_empty());

        // 车主后来才允许看录像。
        let mut all = c.drive.take().unwrap();
        c.restart();
        all.insert(0, event("sentry", "18_09"));
        c.drive = Some(all);
        c.run.event("permission.changed", json!({"dashcam": "always"}));
        c.settle();
        assert_eq!(c.got().len(), 1);
    }

    /// 车休眠时 U 盘断电，醒来要过一会儿才挂上。
    #[test]
    fn a_drive_that_comes_back_brings_nothing_old_as_new() {
        let mut c = Car::new("webhook", &["18_01"]);
        c.happens("18_02");
        assert_eq!(c.got().len(), 1);
        let mut all = c.drive.take().unwrap();
        c.hears("removed", Value::Null);
        c.restart();
        all.insert(0, event("sentry", "18_03"));
        c.drive = Some(all);
        c.hears("connected", Value::Null);
        c.settle();
        let got = c.got();
        assert!(got.len() == 1 && !got[0].contains("个新事件"), "{got:?}");
    }

    #[test]
    fn events_older_than_what_fits_in_one_look_are_not_new() {
        let names: Vec<String> = (0..70).map(|n| format!("18_{n:02}")).collect();
        let mut c = Car::new("webhook", &names.iter().map(String::as_str).collect::<Vec<_>>());
        // 车主删掉最新的，更早的就露出来了。
        c.drive.as_mut().unwrap().drain(..15);
        c.restart();
        assert!(c.got().is_empty());
        c.happens("19_00");
        c.drive.as_mut().unwrap().drain(..5);
        c.restart();
        assert_eq!(c.got().len(), 1);
    }

    #[test]
    fn several_at_once_are_one_message_and_a_picture_may_come_late() {
        let mut c = Car::new("webhook", &["18_01"]);
        for n in ["18_02", "18_03", "18_04"] {
            let e = event("sentry", n);
            c.drive.as_mut().unwrap().insert(0, e.clone());
            c.hears("event", e);
        }
        c.settle();
        let got = c.got();
        assert!(got.len() == 1 && got[0].contains("共 3 个新事件"), "{got:?}");

        c.choose(json!({"photo": true}));
        for (name, missing, nothing, said) in [("18_05", "thumbnail", Value::Null, "（没有可用的截图）"), ("18_06", "reason", json!(""), "\n原因：哨兵警报")] {
            let mut e = event("sentry", name);
            e[missing] = nothing;
            c.drive.as_mut().unwrap().insert(0, e);
            c.restart();
            assert!(c.got().is_empty(), "车可能还在写");
            assert_eq!(c.rings("settle"), 60);
            let got = c.got();
            assert!(got.len() == 1 && got[0].contains(said), "{got:?}");
            assert!(!c.timers.contains_key("settle"));
        }
    }

    #[test]
    fn what_leaves_the_car_is_what_the_owner_has_chosen() {
        let body = |r: &Value| serde_json::from_str::<Value>(r["body"].as_str().unwrap()).unwrap();
        let mut c = Car::new("webhook", &["18_01"]);
        c.happens("18_02");
        let sent = c.got.pop().unwrap();
        assert_eq!((&sent["url"], &sent["method"]), (&json!(URL), &json!("POST")));
        assert_eq!(body(&sent), json!({"title": "哨兵警报", "message": "时间：2026-12-18 22:11:54\n原因：车身震动\n镜头：左侧", "image_mime": null, "image_base64": null,
            "event": {"timestamp": "2026-12-18T22:11:54", "city": "", "street": "", "latitude": null, "longitude": null, "reason": "sentry_aware_accel", "camera": "left_repeater", "encrypted": false, "count": 1}}));
        c.choose(json!({"photo": true, "place": true}));
        c.happens("18_03");
        let b = body(&c.got.pop().unwrap());
        assert!(b["message"].as_str().unwrap().contains("\n地点：上海市 南京西路\n") && b["event"]["latitude"] == 31.23 && b["image_base64"] == to_base64(PICTURE), "{b}");

        c.choose(json!({"service": "ntfy"}));
        c.happens("18_04");
        let sent = c.got.pop().unwrap();
        assert_eq!((&sent["method"], &sent["body_base64"], &sent["headers"]["Title"]), (&json!("PUT"), &json!(to_base64(PICTURE)), &json!("哨兵警报")));
        assert_eq!(sent["headers"]["Message"], "时间：2026-12-18 22:11:54\\n地点：上海市 南京西路\\n原因：车身震动\\n镜头：左侧");
        // 加密过的截图不是图片，太大的企业微信不收。
        for (name, photo) in [("18_05", vec![7; 100]), ("18_06", [PICTURE, &vec![0; MAX_PHOTO as usize]].concat())] {
            c.photo = photo;
            c.happens(name);
            let sent = c.got.pop().unwrap();
            assert!(sent["method"] == "POST" && sent["body"].as_str().unwrap().ends_with("（没有可用的截图）"), "{sent}");
        }

        c.photo = PICTURE.to_vec();
        c.choose(json!({"service": "wecom"}));
        c.happens("18_07");
        let sent: Vec<Value> = c.got.drain(..).map(|r| body(&r)).collect();
        assert!(sent.len() == 2 && sent[0]["text"]["content"].as_str().unwrap().starts_with("【哨兵警报】\n时间："), "{sent:?}");
        assert_eq!(sent[1], json!({"msgtype": "image", "image": {"base64": to_base64(PICTURE), "md5": md5::hex(PICTURE)}}));

        // 盘上的内容什么都可能有。
        let odd = Happened { reason: "a\r\nX: y".into(), city: "长".repeat(5000), time: "?".into(), ..Happened::default() };
        let m = alarm(&odd, None, &Choices { place: true, ..Choices::default() }, 1);
        assert_eq!(m.text, format!("时间：?\n地点：{}\n原因：aX: y", "长".repeat(80)));
    }

    #[test]
    fn a_link_in_an_alarm_is_opt_in_and_has_only_the_camera() {
        let mut c = Choices { service: Service::Ntfy, ..Choices::default() };
        let mut m = Message { event: json!({"camera":"right_pillar"}), ..Message::default() };
        assert!(m.requests(&c).0["headers"]["Click"].is_null());
        c.live_origin = "http://evuios".into();
        let url = "http://evuios/open/evui.sentry-viewer#live/right_pillar";
        for p in [None, Some("a".into())] {
            m.photo = p;
            assert_eq!(m.requests(&c).0["headers"]["Click"], url);
        }
        c.service = Service::Wecom;
        assert!(m.requests(&c).0["body"].as_str().unwrap().contains(url));
        c.service = Service::Webhook;
        let r: Value = serde_json::from_str(m.requests(&c).0["body"].as_str().unwrap()).unwrap();
        assert_eq!(r["live_url"], url);
        m.event["camera"] = json!("front\nother");
        assert!(m.live_link(&c.live_origin).unwrap().ends_with("/front"));
        for invalid in ["javascript:alert(1)", "http://car/?session=abc", "https://me:a@car", "https://car\r\nX: who"] {
            assert!(m.live_link(invalid).is_none());
        }
    }

    #[test]
    fn a_refusal_is_told_and_tried_again_later_and_later() {
        let mut c = Car::new("webhook", &["18_01"]);
        c.answers = vec![Ok((500, "")); 9];
        c.happens("18_02");
        assert_eq!((c.error(), c.got().len()), (json!("推送服务返回 500"), 1));
        // 新的事件不插队，等一等合成一条。
        c.happens("18_03");
        assert!(c.got().is_empty());
        let waits: Vec<u64> = (0..8).map(|_| c.rings("retry")).collect();
        assert_eq!(waits, [30, 60, 120, 240, 480, 960, 1800, 1800]);
        assert_eq!(c.got().len(), 8);
        c.rings("retry");
        let got = c.got();
        assert!(got.len() == 1 && got[0].contains("共 2 个新事件") && c.error().is_null(), "{got:?}");
        assert!(!c.timers.contains_key("retry"));

        c.answers = vec![Err("连不上 example.com")];
        c.happens("18_04");
        assert_eq!((c.error(), c.rings("retry"), c.got().len()), (json!("连不上 example.com"), 30, 2));

        // 企业微信不收的时候也说 200。
        c.choose(json!({"service": "wecom", "photo": true}));
        c.answers = vec![Ok((200, r#"{"errcode":93000,"errmsg":"invalid webhook url"}"#)), Ok((200, "?"))];
        c.happens("18_05");
        assert_eq!(c.error(), "企业微信拒绝了消息：invalid webhook url");
        c.rings("retry");
        assert_eq!(c.error(), "企业微信拒绝了消息：没有说明原因");
        c.answers = vec![Ok((200, r#"{"errcode":0}"#)), Ok((200, r#"{"errcode":1,"errmsg":"too big"}"#))];
        c.got.clear();
        c.rings("retry");
        assert_eq!(c.error(), "文字已送达，截图没有发出：企业微信拒绝了消息：too big");
        assert_eq!((c.got.len(), c.timers.contains_key("retry")), (2, false), "同样的文字不再来一遍");
        c.restart();
        assert_eq!(c.got.len(), 2);
        assert!(!c.store.iter().any(|(k, v)| k != "push" && v.to_string().contains("secret")) && !json!(c.said).to_string().contains("secret"));
    }

    #[test]
    fn trouble_with_the_drive_is_told_once_until_it_is_over() {
        let mut c = Car::new("webhook", &[]);
        c.drive = None;
        c.restart();
        c.choose(json!({"drive": true}));
        c.passes(30, false);
        assert!(c.got().is_empty(), "从来没插过");
        c.drive = Some(Vec::new());
        c.free = 9e9;
        c.hears("connected", Value::Null);
        c.settle();
        assert_eq!(c.got(), ["U 盘空间不多了，剩余 9.0 GB。"]);
        c.free = 1e9;
        c.passes(3, true);
        c.restart();
        assert!(c.got().is_empty(), "重启以后也记得说过");
        c.free = 64e9;
        c.passes(1, true);
        c.free = 1e9;
        c.passes(1, true);
        assert_eq!(c.got(), ["U 盘只剩 1.0 GB，新的录像可能存不进去。"]);

        // 停着的时候没有录像是正常的，开着的时候不是。
        c.passes(60, false);
        c.gear = "drive";
        c.passes(5, false);
        assert!(c.got().is_empty());
        c.passes(1, false);
        assert_eq!(c.got(), ["车在行驶，但超过 5 分钟没有新的录像，请检查记录仪是否已停止。"]);
        c.passes(20, false);
        c.passes(20, true);
        assert!(c.got().is_empty());

        // 车睡着以前 U 盘先断电，醒来过一会儿才挂上，错过的定时器只补一次。
        c.gear = "park";
        let there = c.drive.take();
        c.hears("removed", Value::Null);
        testing::NOW.set(testing::NOW.get() + 8 * 60 * MINUTE);
        c.passes(1, false);
        assert!(c.got().is_empty(), "睡着的时候不算");
        (c.drive, c.gear) = (there, "drive");
        c.hears("connected", Value::Null);
        c.passes(5, false);
        assert!(c.got().is_empty(), "刚插回来，还来不及有新的录像");

        c.drive = None;
        c.hears("removed", Value::Null);
        c.passes(5, false);
        assert!(c.got().is_empty(), "可能马上又插回来");
        c.passes(1, false);
        c.restart();
        c.passes(30, false);
        assert_eq!(c.got(), ["超过 5 分钟读不到记录仪 U 盘，期间不会保存录像。"]);
        // 页面也看这一份，没有人再更新它，就不能留着。
        assert_eq!(c.store["drive"]["said"], json!(["missing", "space"]));
        c.choose(json!({"drive": false}));
        assert_eq!(c.store["drive"]["said"], json!([]));
        assert_eq!([(128e9, 64e9), (1024e9, 90e9), (0.0, 0.0)].map(|(t, f)| short_of_space(t, f).is_some()), [false, true, true]);
    }

    #[test]
    fn nothing_leaves_while_it_is_off_nor_is_it_made_up_for() {
        let mut c = Car::new("webhook", &["18_01"]);
        c.choose(json!({"on": false, "drive": true}));
        c.happens("18_02");
        c.free = 1e9;
        c.passes(10, true);
        assert!(c.got().is_empty() && c.timers.is_empty(), "{:?}", c.timers);
        c.restart();
        c.happens("18_03");
        assert!(c.got().is_empty());
        testing::NOW.set(START + 60 * MINUTE);
        c.choose(json!({"on": true, "since": START + 60 * MINUTE, "drive": false}));
        assert!(c.got().is_empty());
        c.happens("18_04");
        assert_eq!(c.got().len(), 1);
    }

    #[test]
    fn a_test_says_how_it_went_and_needs_no_drive() {
        let mut c = Car::new("webhook", &[]);
        c.choose(json!({"on": false}));
        c.drive = None;
        c.answers = vec![Ok((404, ""))];
        for error in [json!("推送服务返回 404"), Value::Null] {
            c.said.clear();
            c.run.event("plugin.message", json!({"from": "page", "message": {"type": "test"}}));
            c.settle();
            assert_eq!(c.said, [json!({"type": "testing"}), json!({"type": "tested", "error": error})]);
        }
        assert_eq!(c.got(), ["收到这条消息，说明推送已经可以使用。"; 2]);
    }
}
