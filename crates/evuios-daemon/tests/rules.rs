//! Rules: what starts them, what they do with what they get, and what the owner reads about it.

mod common;

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{DEMO, Events, Open, PAGE, SITE, World, manifest, package};
use evuios_daemon::http;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Something in the network. It writes down what it is asked, and always says the same.
struct Server {
    port: u16,
    asked: mpsc::UnboundedReceiver<String>,
    says: Arc<Mutex<String>>,
    work: JoinHandle<()>,
}

impl Server {
    async fn new(says: &str) -> Self {
        Self::at(0, says).await
    }

    async fn at(port: u16, says: &str) -> Self {
        let l = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (heard, asked) = mpsc::unbounded_channel();
        let says = Arc::new(Mutex::new(says.to_owned()));
        let answer = says.clone();
        let work = tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                // Somebody who only looked whether there is anybody.
                let Ok(Some(r)) = http::read(&mut s).await else { continue };
                let what = r.head.lines().next().unwrap().trim_end_matches(" HTTP/1.1").to_owned();
                let _ = heard.send(format!("{what} {}", String::from_utf8_lossy(&r.body)).trim().to_owned());
                let body = answer.lock().unwrap().clone();
                http::send(&mut s, "200 OK", "application/json", "", body.as_bytes()).await;
            }
        });
        Self { port, asked, says, work }
    }

    async fn next(&mut self) -> String {
        tokio::time::timeout(Duration::from_secs(12), self.asked.recv()).await.expect("a request").unwrap()
    }

    fn is_left_alone(&mut self) -> bool {
        self.asked.try_recv().is_err()
    }

    fn say(&self, what: &str) {
        what.clone_into(&mut self.says.lock().unwrap());
    }

    /// Switched off. Nobody answers at this port any more.
    async fn go(self) -> u16 {
        self.work.abort();
        let _ = self.work.await;
        self.port
    }
}

/// The app, with everything that it asks for. What it calls `nas.local` is this computer.
async fn world(name: &str, caps: &[&str], more: Value) -> World {
    let w = World::dev(name).await;
    w.core.devices.remember("nas.local", Ipv4Addr::LOCALHOST);
    let mut m = manifest(DEMO, "1.0.0", "allowed", caps);
    m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let r = w.install(&package(&m, &[PAGE]), 1).await;
    assert_eq!(r["ok"], true, "{r}");
    for cap in caps {
        w.agree(DEMO, cap, "always").await;
    }
    w
}

async fn link(w: &World, id: &str, port: u16) {
    let r = w.system("app.link_device", json!({"app_id": DEMO, "id": id, "address": format!("127.0.0.1:{port}")})).await;
    assert_eq!(r["result"]["linked"], true, "{r}");
}

async fn switch(w: &World, id: &str, on: bool) -> Value {
    w.system("app.set_rule", json!({"app_id": DEMO, "id": id, "on": on})).await
}

async fn switch_on(w: &World, id: &str) {
    let r = switch(w, id, true).await;
    assert_eq!(r["ok"], true, "{r}");
}

/// What the owner reads before they switch it on.
async fn text(w: &World, id: &str) -> String {
    let d = w.system("app.detail", json!({"app_id": DEMO})).await["result"]["rules"].clone();
    d.as_array().unwrap().iter().find(|r| r["rule"]["id"] == id).unwrap()["text"].as_str().unwrap().to_owned()
}

/// How it ended the last times, once there have been so many. The newest first.
async fn ends(w: &World, id: &str, n: usize) -> Vec<(bool, String)> {
    let of = |w: &World| w.core.automations.history(DEMO).into_iter().filter(|r| r.id == id).filter_map(|r| Some((r.ok?, r.detail))).collect::<Vec<_>>();
    w.until(&format!("{id} to have ended {n} times"), |w| of(w).len() >= n).await;
    let all = of(w);
    assert_eq!(all.len(), n, "{all:?}");
    all
}

fn done() -> (bool, String) {
    (true, "已执行".into())
}

/// Until it is in the middle of something that is called like this.
async fn is_at(w: &World, id: &str, what: &str) {
    w.until(what, |w| w.core.automations.history(DEMO).iter().any(|r| r.id == id && r.ok.is_none() && r.detail.contains(what))).await;
}

/// What a clock in the car shows in so many seconds, and on which day.
fn clock(in_s: i64) -> (String, &'static str) {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 + in_s;
    // SAFETY: both pointers are valid for the call, and all zeros are a valid `tm`.
    let t = unsafe {
        let mut tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    (format!("{:02}:{:02}", t.tm_hour, t.tm_min), ["sun", "mon", "tue", "wed", "thu", "fri", "sat"][t.tm_wday as usize])
}

async fn notices(w: &World) -> Vec<String> {
    w.core.notices.list().iter().map(|n| n.text.clone()).collect()
}

/// Coming home: the garage opens once it can be reached, and is shut again if somebody has forgotten it.
#[tokio::test(flavor = "multi_thread")]
async fn the_garage_opens_on_coming_home_and_does_not_stay_open() {
    let at = |path: &str| json!({"id": "gate", "path": path});
    let w = world("garage", &["places", "devices"], json!({"automations": [{
        "id": "home", "title": "到家开车库", "on": {"signal": "place.home", "becomes": true},
        "do": [
            {"call": "devices.fetch", "params": {"id": "gate", "path": "/open", "wait_s": 180}},
            {"wait_s": 180},
            {"call": "devices.fetch", "params": at("/state"), "as": "gate"},
            {"if": [{"value": "{{gate.json.open}}", "eq": true}], "call": "devices.fetch", "params": at("/close")},
        ],
    }]}))
    .await;
    let gate = Server::new("").await;
    link(&w, "gate", gate.port).await;
    assert_eq!(w.system("place.save_here", json!({"id": "home"})).await["ok"], true);
    assert_eq!(
        text(&w, "home").await,
        "当到家时\n就向你选定的“车库门”发送指令（内容由应用决定，还没连上就最多等 3 分钟），再等 3 分钟，再向你选定的“车库门”发送指令（内容由应用决定），\
         再向你选定的“车库门”发送指令（内容由应用决定，只在“车库门”的回答里的“open”为“是”时）"
    );
    switch_on(&w, "home").await;
    let drive = async |metres: i64, home: bool| {
        w.car(json!({"lat_e6": 31_230_416 + metres * 9})).await;
        w.until("the place", |w| w.core.places.value("place.home") == json!(home)).await;
    };
    drive(5000, false).await;

    // The Wi-Fi of the house is not there yet.
    let port = gate.go().await;
    drive(0, true).await;
    is_at(&w, "home", "车库门").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let mut gate = Server::at(port, r#"{"open": true}"#).await;
    assert_eq!(gate.next().await, "GET /open");
    is_at(&w, "home", "等 3 分钟").await;
    w.core.automations.pretend(179);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(gate.is_left_alone());
    w.core.automations.pretend(1);
    assert_eq!((gate.next().await, gate.next().await), ("GET /state".into(), "GET /close".into()));
    assert_eq!(ends(&w, "home", 1).await, [done()]);

    // Somebody has shut it already.
    gate.say(r#"{"open": false}"#);
    drive(5000, false).await;
    drive(0, true).await;
    assert_eq!(gate.next().await, "GET /open");
    is_at(&w, "home", "等 3 分钟").await;
    w.core.automations.pretend(180);
    assert_eq!(gate.next().await, "GET /state");
    assert_eq!(ends(&w, "home", 2).await, [done(), done()]);
    assert!(gate.is_left_alone());

    // It never comes. Where it is stays between the owner and EvuiOS, also then.
    gate.go().await;
    w.system("app.set_rule", json!({"app_id": DEMO, "id": "home", "on": true})).await;
    let r = evuios_daemon::api::call(
        &w.core,
        &evuios_daemon::api::Caller { app_id: DEMO.into(), ctx: evuios_api::Context::Plugin, session: None },
        evuios_api::CallRequest { id: String::new(), seq: None, method: "devices.fetch".into(), params: at("/state") },
    )
    .await;
    let why = r.unwrap_err().message;
    assert!(why.contains("车库门") && !why.contains("127.0.0.1"), "{why}");
}

/// Every half an hour, to a server whose address is a setting of the app.
#[tokio::test(flavor = "multi_thread")]
async fn the_battery_is_told_to_a_server_of_the_owners_own() {
    let w = world("battery", &["network.local", "vehicle.state"], json!({
        "settings": [{"control": "text", "key": "server", "title": "服务器", "default": ""}],
        "automations": [{
            "id": "soc", "title": "记录电量", "on": {"every_s": 1800},
            "do": [{"call": "net.fetch", "params": {"url": "http://{{setting.server}}/battery?at={{now.unix}}", "json": {"soc": "{{vehicle.soc}}"}}}],
        }],
    }))
    .await;
    let mut nas = Server::new("{}").await;
    w.system("app.set_setting", json!({"app_id": DEMO, "key": "server", "value": format!("nas.local:{}", nas.port)})).await;
    assert_eq!(text(&w, "soc").await, "每隔 30 分钟\n就向设置“服务器”里的网址（现在是局域网里的 nas.local）发送请求（带上电量）");
    switch_on(&w, "soc").await;
    w.core.automations.pretend(1799);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(nas.is_left_alone());
    w.core.automations.pretend(1);
    let asked = nas.next().await;
    assert!(asked.starts_with("POST /battery?at=1") && asked.ends_with(r#"{"soc":72}"#), "{asked}");
    ends(&w, "soc", 1).await;

    // The car has slept for five of them. One is enough to make up for that.
    w.core.automations.pretend(5 * 1800);
    nas.next().await;
    ends(&w, "soc", 2).await;
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(nas.is_left_alone());

    // The owner wants the battery to stay in the car after all.
    w.agree(DEMO, "vehicle.state", "deny").await;
    w.core.automations.pretend(1800);
    let (ok, why) = ends(&w, "soc", 3).await.remove(0);
    assert!(!ok && why.contains("现在不允许它把"), "{why}");
    assert!(nas.is_left_alone());
}

#[tokio::test(flavor = "multi_thread")]
async fn on_some_mornings_it_says_whether_it_rains() {
    let mut weather = Server::new(r#"{"today": {"rain": true, "high": 18}}"#).await;
    let ((time, day), (later, _)) = (clock(120), clock(2400));
    let others: Vec<&str> = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"].into_iter().filter(|d| *d != day).collect();
    let rule = |id: &str, on: Value, does: Value| json!({"id": id, "title": id, "on": on, "do": does});
    let say = |text: &str| json!([{"call": "notify.show", "params": {"text": text}}]);
    let w = world("weather", &["network.local", "notify"], json!({"automations": [
        rule("rain", json!({"daily": time, "days": [day], "catch_up_s": 900}), json!([
            {"call": "net.fetch", "params": {"url": format!("http://nas.local:{}/today", weather.port)}, "as": "w"},
            {"if": [{"value": "{{w.json.today.rain}}", "eq": true}], "call": "notify.show", "params": {"text": "今天有雨，{{w.json.today.high}} 度"}},
        ])),
        rule("others", json!({"daily": time, "days": others, "catch_up_s": 900}), say("另外六天")),
        rule("late", json!({"daily": later, "catch_up_s": 3600}), say("晚了一点")),
        rule("strict", json!({"daily": later}), say("准时")),
    ]}))
    .await;
    for id in ["rain", "others", "late", "strict"] {
        switch_on(&w, id).await;
    }
    assert_eq!(text(&w, "late").await, format!("每天 {later}（那时车在休眠的话，1 小时内醒来就补上）\n就提醒“晚了一点”"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(weather.is_left_alone(), "not yet");
    w.core.automations.pretend(120);
    assert_eq!(weather.next().await, "GET /today");
    ends(&w, "rain", 1).await;
    assert_eq!(notices(&w).await, ["今天有雨，18 度"]);

    // Asleep when it was time for these, and awake again half an hour later.
    w.core.automations.pretend(3900);
    ends(&w, "late", 1).await;
    assert_eq!(notices(&w).await.len(), 2);

    // The next day is one of the others.
    w.core.automations.pretend(86_400 - 3900);
    ends(&w, "others", 1).await;
    ends(&w, "rain", 1).await;
    assert!(ends(&w, "strict", 0).await.is_empty());
    assert!(weather.is_left_alone());
}

/// The system of the car may well count in UTC. What it is where the car is, the browser on its screen knows.
#[tokio::test(flavor = "multi_thread")]
async fn half_past_seven_is_when_it_is_half_past_seven_in_the_car() {
    let w = world("zone", &["notify"], json!({"automations": [{
        "id": "morning", "title": "早上", "on": {"daily": "07:30"},
        "do": [{"call": "notify.show", "params": {"text": "{{now.time}}"}}],
    }]}))
    .await;
    let info = async |w: &World| {
        let o = w.open(DEMO).await;
        let r = w.call(SITE, &o.token, "system.info", json!({})).await["result"].clone();
        (r["timezone"].clone(), r["utc_offset_s"].clone())
    };
    assert_eq!(info(&w).await.0, Value::Null, "nobody has said it yet");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ahead = (7 * 3600 + 29 * 60 - now).rem_euclid(86_400);
    let zone = |ahead: i64| json!({"name": "Asia/Shanghai", "ahead": [[0, ahead]]});
    assert_eq!(w.system("clock.set", zone(ahead)).await["ok"], true);
    assert_eq!(info(&w).await, (json!("Asia/Shanghai"), json!(ahead)));
    switch_on(&w, "morning").await;
    w.core.automations.pretend(90);
    ends(&w, "morning", 1).await;
    assert_eq!(notices(&w).await, ["07:30"]);

    // An hour further west it is half past six again, and later on half past seven.
    assert_eq!(w.system("clock.set", zone(ahead - 3600)).await["ok"], true);
    w.core.automations.pretend(3500);
    tokio::time::sleep(Duration::from_millis(300)).await;
    ends(&w, "morning", 1).await;
    w.core.automations.pretend(100);
    ends(&w, "morning", 2).await;

    assert_eq!(w.system("clock.set", json!({"name": "Asia/Shanghai", "ahead": []})).await["ok"], false);
    let w = w.next().await;
    assert_eq!(info(&w).await, (json!("Asia/Shanghai"), json!(ahead - 3600)), "until somebody says otherwise");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_ten_minutes_at_night_the_windows_are_shut() {
    let (from, until) = (clock(600 - 1800).0, clock(600 + 1800).0);
    let rule = |id: &str, after: &str, before: &str| json!({
        "id": id, "title": id, "on": {"signal": "vehicle.parked", "becomes": true, "for_s": 600}, "if": [{"after": after, "before": before}],
        "do": [{"call": "vehicle.body.command", "params": {"action": "close_windows"}}],
    });
    let w = world("windows", &["body.windows"], json!({"automations": [rule("night", &from, &until), rule("day", &until, &from)]})).await;
    let tomorrow = if from > until { "第二天" } else { "" };
    assert_eq!(text(&w, "night").await, format!("当停稳并挂入 P 挡满 10 分钟时\n如果在 {from} 到{tomorrow} {until} 之间\n就关闭全部车窗"));
    switch_on(&w, "night").await;
    switch_on(&w, "day").await;
    let drive = async |gear: &str, parked: bool| {
        w.car(json!({"gear": gear})).await;
        w.until(gear, |w| w.core.vehicle.is_parked() == parked).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
    };
    let shut = async || w.car_view().await["log"].to_string().matches("close_windows").count();
    // It stood there already when the rule was switched on, and that was not for this long.
    w.core.automations.pretend(600);
    drive("drive", false).await;
    drive("park", true).await;
    w.core.automations.pretend(400);
    drive("drive", false).await;
    w.core.automations.pretend(400);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(shut().await, 0, "it has not stood for ten minutes in one go");
    drive("park", true).await;
    w.core.automations.pretend(600);
    ends(&w, "night", 1).await;
    ends(&w, "day", 0).await;
    assert_eq!(shut().await, 1);
}

/// Another app writes down what was said, and what it brings back stands in the reminder.
#[tokio::test(flavor = "multi_thread")]
async fn what_another_app_brings_back_can_be_used() {
    const OTHER: &str = "community.whisper";
    let w = world("whisper", &["actions", "notify"], json!({"automations": [{
        "id": "note", "title": "口述", "do": [
            {"call": "actions.run", "params": {"action": format!("{OTHER}/write"), "value": {"file": "{{trigger.file}}"}, "timeout_s": 600}, "as": "said"},
            {"call": "notify.show", "params": {"text": "记下了：{{said.value.text}}（{{trigger.file}}）"}},
        ],
    }]}))
    .await;
    assert_eq!(
        text(&w, "note").await,
        "应用让它执行时\n就请一个没有安装的应用做事（带上应用给的内容），再提醒“记下了：【没有安装的应用（community.whisper）带回来的内容】（【应用给的内容】）”"
    );
    let mut m = manifest(OTHER, "1.0.0", "allowed", &[]);
    m["name"] = json!("听写");
    m["provides"] = json!({"actions": [{"id": "write", "title": "把录音写成文字", "input": {"type": "json"}}]});
    assert_eq!(w.install(&package(&m, &[PAGE]), 2).await["ok"], true);
    let site = "community--whisper.localhost";
    let there = w.open(OTHER).await;
    let mut asked = w.events(site, &format!("/api/v2/events?s={}", there.token)).await;
    w.system("app.set_partner", json!({"app_id": DEMO, "other": OTHER, "grant": "always"})).await;
    assert!(text(&w, "note").await.contains("\n就让“听写”把录音写成文字（内容由应用决定，带上应用给的内容），再提醒"), "{}", text(&w, "note").await);
    switch_on(&w, "note").await;

    let o = w.open(DEMO).await;
    let r = w.call(SITE, &o.token, "automation.run", json!({"id": "note", "value": {"file": "录音/1.m4a"}})).await;
    assert_eq!(r["result"], json!({"started": true, "reason": null}), "{r}");
    let a = asked.next("actions.run").await;
    assert_eq!((&a["action"], &a["value"], &a["answer_within_s"]), (&json!("write"), &json!({"file": "录音/1.m4a"}), &json!(600)));
    w.call(site, &there.token, "actions.answer", json!({"run": a["run"], "ok": true, "value": {"text": "买牛奶"}})).await;
    assert_eq!(ends(&w, "note", 1).await, [done()]);
    assert_eq!(notices(&w).await, ["记下了：买牛奶（录音/1.m4a）"]);

    // It could not do it, and says why.
    w.call(SITE, &o.token, "automation.run", json!({"id": "note", "value": {"file": "2"}})).await;
    let a = asked.next("actions.run").await;
    w.call(site, &there.token, "actions.answer", json!({"run": a["run"], "ok": false, "message": "听不清"})).await;
    let (ok, why) = ends(&w, "note", 2).await.remove(0);
    assert!(!ok && why.contains("第 1 步") && why.contains("听不清"), "{why}");
    assert_eq!(notices(&w).await.len(), 1, "the rest is left out");
}

struct Page {
    o: Open,
    heard: Events,
}

async fn page(w: &World) -> Page {
    let o = w.open(DEMO).await;
    let heard = w.events(SITE, &format!("/api/v2/events?s={}", o.token)).await;
    Page { o, heard }
}

impl Page {
    async fn run(&self, w: &World, id: &str, value: Value) -> Value {
        w.call(SITE, &self.o.token, "automation.run", json!({"id": id, "value": value})).await
    }

    /// How a run went, as the page hears it.
    async fn hear(&mut self, id: &str) -> (Value, String) {
        loop {
            let r = self.heard.next("automation.changed").await;
            if r["id"] == id {
                return (r["ok"].clone(), r["detail"].as_str().unwrap().to_owned());
            }
        }
    }
}

/// "Try it out" in an app: at once, and the page hears what comes of it.
#[tokio::test(flavor = "multi_thread")]
async fn one_can_be_tried_out_and_is_never_busy_twice() {
    let say = |text: &str| json!({"call": "notify.show", "params": {"text": text}});
    let w = world("tried", &["notify", "vehicle.state"], json!({"automations": [
        {"id": "low", "title": "电量低", "on": {"signal": "vehicle.soc", "falls_below": 20}, "if": [{"signal": "vehicle.soc", "lt": 20}], "do": [say("只剩 {{vehicle.soc}}%")], "cooldown_s": 3600},
        {"id": "long", "title": "慢慢来", "do": [{"wait_s": 60}, say("第 {{trigger}} 个")]},
        {"id": "fails", "title": "不行", "do": [{"call": "storage.set", "params": {"key": "{{trigger}}", "value": 1}, "on_error": "continue", "as": "it"}, say("因为{{it.error.message}}")]},
    ]}))
    .await;
    let mut p = page(&w).await;
    let r = p.run(&w, "low", json!(null)).await;
    assert!(r["error"]["code"] == "permission_required" && r["error"]["message"].as_str().unwrap().contains("还没有启用"), "{r}");
    for id in ["low", "long", "fails"] {
        switch_on(&w, id).await;
    }
    let r = p.run(&w, "low", json!(null)).await["result"].clone();
    assert!(r["started"] == false && r["reason"].as_str().unwrap().contains("条件"), "{r}");
    w.car(json!({"battery_soc_percent": 12})).await;
    assert_eq!((p.hear("low").await, p.hear("low").await), ((json!(null), "正在执行".into()), (json!(true), "已执行".into())));
    // The app may do it again at once. The car may not.
    assert_eq!(p.run(&w, "low", json!(null)).await["result"]["started"], true);
    ends(&w, "low", 2).await;
    assert_eq!(notices(&w).await, ["只剩 12%", "只剩 12%"]);

    // One after the other, with what each of them has brought.
    for n in 1..=3 {
        assert_eq!(p.run(&w, "long", json!(n)).await["result"]["started"], true);
    }
    for n in 1..=3 {
        is_at(&w, "long", "等 1 分钟").await;
        assert_eq!(notices(&w).await.len(), 1 + n);
        w.core.automations.pretend(60);
        ends(&w, "long", n).await;
    }
    let all = notices(&w).await;
    assert!(["第 1 个", "第 2 个", "第 3 个"].iter().all(|t| all.iter().any(|n| n == t)), "{all:?}");

    // One that goes on after a mistake can say what it was.
    p.run(&w, "fails", json!("")).await;
    let (ok, why) = ends(&w, "fails", 1).await.remove(0);
    assert!(ok && why.starts_with("做完了，但是第 1 步没做成"), "{why}");
    assert!(notices(&w).await.iter().any(|n| n.starts_with("因为") && n.chars().count() > 4), "{:?}", notices(&w).await);
}

/// What a website answers is content. It is never an order, and it leads nowhere that the app may not go.
#[tokio::test(flavor = "multi_thread")]
async fn what_comes_from_elsewhere_stays_content() {
    const SAID: &str = "{{setting.key}} \"$(touch pwned)\"";
    let says = json!({"say": SAID, "to": "https://example.org/x", "long": "长".repeat(1 << 20)}).to_string();
    let mut nas = Server::new(&says).await;
    let url = format!("http://nas.local:{}/", nas.port);
    let rule = |id: &str, then: Value| json!({"id": id, "title": id, "do": [{"call": "net.fetch", "params": {"url": url}, "as": "a"}, then]});
    let w = world("content", &["network.local", "notify", "root"], json!({
        "settings": [{"control": "text", "key": "key", "title": "钥匙", "default": "geheim", "secret": true}],
        "automations": [
            rule("echo", json!({"call": "notify.show", "params": {"text": "{{a.json.say}}"}})),
            rule("pass", json!({"call": "net.fetch", "params": {"url": url, "json": {"say": "“{{a.json.say}}”"}}})),
            rule("go", json!({"call": "net.fetch", "params": {"url": "{{a.json.to}}"}})),
            rule("much", json!({"call": "storage.set", "params": {"key": "k", "value": "{{a.text}}".repeat(20)}})),
            rule("order", json!({"call": "root.run", "params": {"command": "printf '%s' \"$1\" >\"$EVUIOS_DATA_DIR/out\"", "args": ["{{a.json.say}}"]}})),
        ],
    }))
    .await;
    let mut p = page(&w).await;
    for id in ["echo", "pass", "go", "much"] {
        switch_on(&w, id).await;
    }
    // A gap is filled once. What is in there is not looked at for more of them.
    p.run(&w, "echo", json!(null)).await;
    nas.next().await;
    assert_eq!(ends(&w, "echo", 1).await, [done()]);
    assert_eq!(notices(&w).await, [SAID]);
    p.run(&w, "pass", json!(null)).await;
    nas.next().await;
    assert_eq!(nas.next().await, format!("POST / {}", json!({"say": format!("“{SAID}”")})));

    p.run(&w, "go", json!(null)).await;
    let (ok, why) = ends(&w, "go", 1).await.remove(0);
    assert!(!ok && why == "第 2 步没做成。向由 nas.local 的回答决定的网址发送请求：应用没有在 evpkg.json 里声明 network 权限", "{why}");
    p.run(&w, "much", json!(null)).await;
    let (ok, why) = ends(&w, "much", 1).await.remove(0);
    assert!(!ok && why.contains("太"), "{why}");

    // The whole command is read before it is ever run, and what comes later is no part of it.
    let (r, q) = tokio::join!(switch(&w, "order", true), w.answer(&mut p.o, "run"));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(q["code"], "printf '%s' \"$1\" >\"$EVUIOS_DATA_DIR/out\"\n$1 = {{a.json.say}}");
    assert!(q["caution"].as_str().unwrap().contains("撤销不了"), "{q}");
    let lines = q["lines"].to_string();
    assert!(lines.contains("以最高权限执行“printf") && lines.contains("带上 nas.local 的回答"), "{lines}");
    p.run(&w, "order", json!(null)).await;
    assert_eq!(ends(&w, "order", 1).await, [done()]);
    let folder = w.core.apps.data_dir(DEMO).unwrap();
    assert_eq!(std::fs::read_to_string(folder.join("out")).unwrap(), SAID);
    assert!(!folder.join("pwned").exists());

    // What cannot be right is said to whoever writes the rule.
    for (does, why) in [
        (json!({"call": "root.run", "params": {"command": "echo {{trigger}}"}}), "请放进 args"),
        (json!({"call": "net.fetch", "params": {"url": "http://nas.local/?{{vehicle.soc}}"}}), "vehicle.state"),
        (json!({"call": "net.fetch", "params": {"url": "http://nas.local/", "json": {"a": ["{{place.home}}"]}}}), "places"),
        (json!({"call": "net.fetch", "params": {"url": "https://example.org/"}}), "network"),
        (json!({"call": "net.fetch", "params": {"url": "http://192.168.90.100/"}}), "车内网络"),
        (json!({"call": "permissions.request", "params": {"cap": "root"}}), "不能用于自动化"),
        (json!({"call": "notify.show", "params": {"text": "{{nope.x}}"}}), "前面没有一步的 as 是 nope"),
        (json!({"call": "notify.show", "params": {"txt": "x"}}), "是不是 text"),
    ] {
        let r = w.call(SITE, &p.o.token, "automation.put", json!({"rule": {"id": "own", "title": "x", "do": [does]}})).await;
        assert!(r["error"]["message"].as_str().is_some_and(|m| m.contains(why)), "{why}: {r}");
    }
}

/// What still waits ends at once when the owner does not want it any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_that_waits_ends_when_it_is_switched_off() {
    let say = |text: &str| json!({"call": "notify.show", "params": {"text": text}});
    let w = world("waits", &["notify"], json!({"automations": [
        {"id": "wait", "title": "等", "do": [{"wait_s": 600}, say("等到了")]},
        {"id": "until", "title": "等开走", "do": [{"wait_until": [{"signal": "vehicle.gear", "eq": "drive"}], "timeout_s": 600}, say("开走了")]},
    ]}))
    .await;
    let p = page(&w).await;
    let begin = async |id: &str, at: &str| {
        assert_eq!(p.run(&w, id, json!(null)).await["result"]["started"], true);
        is_at(&w, id, at).await;
    };
    let stopped = |(ok, why): &(bool, String)| !ok && why.contains("做到一半时停用了");
    switch_on(&w, "wait").await;
    switch_on(&w, "until").await;
    begin("wait", "等 10 分钟").await;
    switch(&w, "wait", false).await;
    assert!(stopped(&ends(&w, "wait", 1).await[0]));

    // One that the app has changed is another one, and the owner has not seen it yet.
    let own = |s: u64| json!({"rule": {"id": "own", "title": "自己的", "do": [{"wait_s": s}, say("自己的")]}});
    w.call(SITE, &p.o.token, "automation.put", own(600)).await;
    switch_on(&w, "own").await;
    begin("own", "等 10 分钟").await;
    assert_eq!(w.call(SITE, &p.o.token, "automation.put", own(601)).await["ok"], true);
    assert!(stopped(&ends(&w, "own", 1).await[0]));
    assert_eq!(p.run(&w, "own", json!(null)).await["error"]["code"], "permission_required");

    begin("until", "等到挡位为 D 挡").await;
    w.car(json!({"gear": "drive"})).await;
    assert_eq!(ends(&w, "until", 1).await, [done()]);
    w.car(json!({"gear": "park"})).await;
    w.until("parked", |w| w.core.vehicle.is_parked()).await;
    begin("until", "等到挡位为 D 挡").await;
    w.core.automations.pretend(600);
    let (ok, why) = ends(&w, "until", 2).await.remove(0);
    assert!(!ok && why.contains("等了 10 分钟，还是没有"), "{why}");

    // Nothing of any app goes on, or of one that is gone.
    begin("until", "等到挡位为 D 挡").await;
    w.system("mode.maintenance", json!({"on": true})).await;
    assert!(stopped(&ends(&w, "until", 3).await[0]));
    w.system("mode.maintenance", json!({"on": false})).await;
    begin("until", "等到挡位为 D 挡").await;
    w.system("app.uninstall", json!({"app_id": DEMO})).await;
    w.car(json!({"gear": "drive"})).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(notices(&w).await, Vec::<String>::new(), "what an app has said goes with it, and nothing new came");
    assert!(w.core.automations.history(DEMO).is_empty());
}

/// The owner is asked about everything that is missing, and one "no" is enough.
#[tokio::test(flavor = "multi_thread")]
async fn it_is_only_switched_on_with_everything_that_it_needs() {
    let w = World::dev("needs").await;
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["places", "network.local", "actions"]);
    m["automations"] = json!([{"id": "a", "title": "都要", "on": {"signal": "place.home", "becomes": true}, "do": [
        {"call": "net.fetch", "params": {"url": "http://nas.local/?home={{place.home}}"}},
        {"call": "actions.run", "params": {"action": "community.garage/lift"}},
    ]}]);
    w.install(&package(&m, &[PAGE]), 1).await;
    let mut o = w.open(DEMO).await;
    let token = o.token.clone();
    let enable = async || w.call(SITE, &token, "automation.set_enabled", json!({"id": "a", "enabled": true})).await;
    let is_on = async || w.system("app.detail", json!({"app_id": DEMO})).await["result"]["rules"][0]["enabled"] == true;

    // From the settings the owner is told where to change it.
    let r = switch(&w, "a", true).await;
    assert!(r["error"]["message"].as_str().unwrap().contains("请先在上面把“"), "{r}");
    let (r, q) = tokio::join!(enable(), w.answer(&mut o, "cancel"));
    assert_eq!(r["error"]["code"], "cancelled_by_owner", "{r}");
    assert_eq!(
        (&q["lines"], &q["notes"]),
        (
            &json!(["当到家（还没有设置在哪里）时", "就向局域网里的 nas.local 发送请求（带上是否在家（还没有设置在哪里）），再请一个没有安装的应用做事"]),
            &json!(["启用以后，应用也可以随时让它执行一次。"])
        )
    );
    let (r, _) = tokio::join!(enable(), async {
        w.answer(&mut o, "run").await;
        let first = w.answer(&mut o, "always").await;
        let second = w.answer(&mut o, "deny").await;
        assert_ne!(first["title"], second["title"]);
    });
    assert_eq!((r["error"]["code"].as_str(), is_on().await), (Some("permission_denied"), false), "{r}");
    for cap in ["places", "network.local"] {
        w.agree(DEMO, cap, "always").await;
    }
    let (r, _) = tokio::join!(enable(), w.answer(&mut o, "run"));
    assert_eq!((&r["ok"], is_on().await), (&json!(true), true), "{r}");

    // An app that the owner does not want it to use is a reason as well.
    switch(&w, "a", false).await;
    let mut garage = manifest("community.garage", "1.0.0", "allowed", &[]);
    garage["name"] = json!("车库");
    garage["provides"] = json!({"actions": [{"id": "lift", "title": "打开车库门"}]});
    w.install(&package(&garage, &[PAGE]), 2).await;
    w.system("app.set_partner", json!({"app_id": DEMO, "other": "community.garage", "grant": "deny"})).await;
    let r = enable().await;
    assert!(r["error"]["message"].as_str().unwrap().contains("你不允许它使用“车库”"), "{r}");
}

/// Nobody knows how far it got, so it is not done again. The owner reads that.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_going_on_when_evuios_ended_is_not_done_again() {
    let rule = json!({"id": "long", "title": "慢", "do": [{"wait_s": 600}, {"call": "notify.show", "params": {"text": "完了"}}]});
    let w = world("ended", &["notify"], json!({"automations": [rule]})).await;
    switch_on(&w, "long").await;
    let p = page(&w).await;
    p.run(&w, "long", json!(null)).await;
    is_at(&w, "long", "等 10 分钟").await;
    let file = w.root.join("state/automations.json");
    let kept = || std::fs::read_to_string(&file).unwrap_or_default();
    assert!(!kept().contains("long"), "most are done in a moment and are not written down");
    w.core.automations.pretend(61);
    w.until("it to be written down", |_| kept().contains("等 10 分钟")).await;
    drop(p);
    let w = w.next().await;
    w.until("the new one to look", |w| !w.core.automations.history(DEMO).is_empty()).await;
    let all = ends(&w, "long", 1).await;
    assert!(!all[0].0 && all[0].1.contains("EvuiOS 重新启动了") && all[0].1.contains("等 10 分钟"), "{all:?}");
    w.core.automations.pretend(600);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(notices(&w).await.is_empty());
}

/// After the car has woken up its network takes a while. Who can wait gets through, once, and nobody waits
/// for something that is not allowed any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_can_wait_until_there_is_a_network() {
    let w = world("patient", &["network.local"], json!({})).await;
    let p = page(&w).await;
    let port = Server::new("{}").await.go().await;
    let get = async |s: u64| w.call(SITE, &p.o.token, "net.fetch", json!({"url": format!("http://nas.local:{port}/x"), "wait_s": s})).await;
    assert_eq!(get(0).await["error"]["code"], "network_failed");
    let r = get(3601).await;
    assert!(r["error"]["message"].as_str().unwrap().contains("3600"), "{r}");

    let later = async {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        w.core.devices.remember("nas.local", Ipv4Addr::LOCALHOST);
        Server::at(port, "{}").await
    };
    let (r, mut nas) = tokio::join!(get(60), later);
    assert_eq!(r["result"]["status"], 200, "{r}");
    assert_eq!(nas.next().await, "GET /x");
    assert!(nas.is_left_alone());
    nas.go().await;

    let from = Instant::now();
    let (r, ()) = tokio::join!(get(60), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        w.agree(DEMO, "network.local", "deny").await;
    });
    assert!(r["ok"] == false && from.elapsed() < Duration::from_secs(30), "{r}");
}
