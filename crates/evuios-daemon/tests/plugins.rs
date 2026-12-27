//! Plugins that want a lot at once, that take their time, or that never come back.

mod common;

use std::time::{Duration, Instant};

use common::{DEMO, Events, Open, PAGE, World, manifest, package};
use evuios_daemon::power;
use serde_json::{Value, json};

/// The page of an app whose plugin does what it is told, see `puppet.wat`.
struct Puppet<'a> {
    w: &'a World,
    site: String,
    o: Open,
    heard: Events,
}

impl<'a> Puppet<'a> {
    async fn new(w: &'a World) -> Self {
        Self::that(w, &["notify"], &[]).await
    }

    async fn that(w: &'a World, may: &[&str], hears: &[&str]) -> Self {
        Self::of(w, DEMO, may, json!({"plugin": {"events": hears}})).await
    }

    /// `more`: what else its manifest says.
    async fn of(w: &'a World, app_id: &str, may: &[&str], more: Value) -> Self {
        let wasm = wat::parse_str(include_str!("puppet.wat")).unwrap();
        let mut m = manifest(app_id, "1.0.0", "allowed", may);
        m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        m["plugin"]["module"] = json!("plugin.wasm");
        let r = w.install(&package(&m, &[PAGE, ("plugin.wasm", &wasm)]), 1).await;
        assert_eq!(r["ok"], true, "{r}");
        let (o, site) = (w.open(app_id).await, format!("{}.localhost", evpkg_spec::host_label(app_id)));
        let heard = w.events(&site, &format!("/api/v2/events?s={}", o.token)).await;
        w.until("the plugin", |w| w.core.plugins.view(app_id)["running"] == true).await;
        Self { w, site, o, heard }
    }

    async fn tell(&self, message: Value) {
        let r = self.w.call(&self.site, &self.o.token, "plugin.send", json!({"message": message})).await;
        assert_eq!(r["ok"], true, "{r}");
    }

    async fn ask(&self, id: &str, method: &str, params: Value) {
        self.tell(json!({"id": id, "method": method, "params": params})).await;
    }

    async fn next(&mut self) -> Value {
        self.heard.next("plugin.message").await["message"].take()
    }

    /// Why it has ended.
    async fn end(&self) -> String {
        self.w.until("its end", |w| w.core.plugins.view(DEMO)["running"] == false).await;
        let lines = self.w.core.logs.after(DEMO, 0);
        lines.iter().rfind(|l| l.from == "plugin" && l.level == "error").map(|l| l.text.clone()).unwrap_or_else(|| panic!("{lines:?}"))
    }
}

/// Everything is answered, however much of it there is, and what is short does not wait for what is long.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_can_ask_for_a_lot_at_once() {
    const LENGTH: usize = 1_000_000;
    let w = World::new("pluginlot").await;
    let mut p = Puppet::new(&w).await;
    let files = w.core.apps.data_dir(DEMO).unwrap().join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("big"), vec![7u8; 2 * LENGTH]).unwrap();
    for i in 0..40 {
        p.ask(&format!("read{i}"), "files.read", json!({"path": "big", "length": LENGTH})).await;
    }
    p.ask("short", "system.info", json!({})).await;
    let (mut long, mut short_after) = (0, None);
    while long < 40 || short_after.is_none() {
        match p.next().await {
            Value::Number(n) => {
                assert!(n.as_u64().unwrap() as usize > LENGTH / 3 * 4, "{n}");
                long += 1;
            }
            v if v["id"] == "short" => short_after = Some(long),
            v => panic!("{v}"),
        }
    }
    assert!(short_after.unwrap() < 40, "{short_after:?}");

    // One after the other, in the order in which it was said.
    for i in 0..300 {
        p.ask(&i.to_string(), "storage.set", json!({"key": "n", "value": i})).await;
    }
    p.ask("n", "storage.get", json!({"key": "n"})).await;
    loop {
        let v = p.next().await;
        assert_eq!(v["ok"], true, "{v}");
        if v["id"] == "n" {
            break assert_eq!(v["result"]["value"], 299);
        }
    }
    assert_eq!(w.core.plugins.view(DEMO)["running"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn timers_come_as_often_as_wanted_and_on_time() {
    let w = World::new("plugintimer").await;
    let mut p = Puppet::new(&w).await;
    for (params, why) in [(json!({"id": "t", "every_s": 0.01}), "0.05"), (json!({"id": "t"}), "after_s"), (json!({"id": "", "after_s": 1}), "id")] {
        p.ask("bad", "timer.set", params.clone()).await;
        let r = p.next().await;
        assert!(r["error"]["message"].as_str().unwrap_or_default().contains(why), "{params}: {r}");
    }
    p.ask("set", "timer.set", json!({"id": "t", "after_s": 0.05, "every_s": 0.1})).await;
    p.ask("once", "timer.set", json!({"id": "once", "after_s": 1.5})).await;
    let from = Instant::now();
    let (mut beats, mut once) = (0, None);
    while beats < 25 || once.is_none() {
        let v = p.next().await;
        match (v["name"].as_str(), v["data"]["id"].as_str()) {
            (Some("timer"), Some("t")) => beats += 1,
            (Some("timer"), Some("once")) => assert!(once.replace(from.elapsed()).is_none()),
            _ => assert_eq!(v["ok"], true, "{v}"),
        }
    }
    let (all, once) = (from.elapsed(), once.unwrap());
    assert!((Duration::from_millis(2300)..Duration::from_secs(5)).contains(&all), "{all:?}");
    assert!((Duration::from_millis(1400)..Duration::from_millis(2500)).contains(&once), "{once:?}");
    p.ask("stop", "timer.cancel", json!({"id": "t"})).await;
    while p.next().await["id"] != "stop" {}
    assert!(tokio::time::timeout(Duration::from_millis(400), p.heard.next("plugin.message")).await.is_err(), "it is over");
}

#[tokio::test(flavor = "multi_thread")]
async fn who_works_long_may_do_so_and_who_never_comes_back_is_ended() {
    let w = World::new("pluginhang").await;
    w.core.plugins.wait_no_longer_than(Duration::from_secs(1));
    let mut p = Puppet::new(&w).await;
    // Two and a half seconds, with a word every now and then.
    p.tell(json!("work")).await;
    p.ask("after", "system.info", json!({})).await;
    let from = Instant::now();
    while p.next().await["id"] != "after" {}
    assert!(from.elapsed() > Duration::from_secs(2) && w.core.plugins.view(DEMO)["running"] == true);

    p.tell(json!("spin")).await;
    assert!(p.end().await.contains("没有响应"));
    // It is started again, and what was wrong before is over.
    w.until("another start", |w| w.core.plugins.view(DEMO)["running"] == true).await;
    p.ask("again", "system.info", json!({})).await;
    while p.next().await["id"] != "again" {}

    p.tell(json!("flood")).await;
    let why = p.end().await;
    assert!(why.contains("10000 个调用"), "{why}");
    let r = tokio::time::timeout(Duration::from_secs(5), w.call(&p.site, &p.o.token, "system.info", json!({}))).await.expect("the rest goes on");
    assert_eq!(r["ok"], true, "{r}");
}

/// What a page is told can be of use without one, too.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_is_told_what_it_has_asked_for() {
    let w = World::new("pluginhears").await;
    let mut p = Puppet::that(&w, &["places"], &["vehicle.availability.changed", "theme.changed", "places.changed"]).await;
    w.agree(DEMO, "places", "always").await;
    w.until("the car", |w| w.core.vehicle.snapshot().location.is_some()).await;

    let ok = async |method: &str, params: Value| assert_eq!(w.system(method, params).await["ok"], true, "{method}");
    ok("theme.follow", json!({"on": true})).await;
    assert_eq!(p.next().await["name"], "theme.changed");
    ok("place.save_here", json!({"id": "home"})).await;
    let e = p.next().await;
    assert_eq!((&e["name"], &e["data"]["places"][0]["here"]), (&json!("places.changed"), &json!(true)), "{e}");
    w.car(json!({"connected": false})).await;
    let e = p.next().await;
    assert_eq!((&e["name"], &e["data"]["vehicle.state"]["available"]), (&json!("vehicle.availability.changed"), &json!(false)), "{e}");
    w.agree(DEMO, "places", "deny").await;
    ok("place.remove", json!({"id": "home"})).await;
    ok("theme.follow", json!({"on": false})).await;
    assert_eq!(p.next().await["name"], "theme.changed", "and nothing about places any more");
}

/// With the screen off a plugin waits for the next drive, unless it says that it is needed then, or somebody
/// wants something of it. Rules are there for when nobody looks.
#[tokio::test(flavor = "multi_thread")]
async fn with_the_screen_off_those_go_on_that_are_needed_then() {
    const HELPER: &str = "community.helper";
    let w = World::dev("pluginoff").await;
    let mut on = Puppet::of(&w, DEMO, &["actions"], json!({"plugin": {"while_off": true}})).await;
    let rule = json!({"id": "r", "title": "每分钟", "on": {"every_s": 60}, "do": [{"call": "notify.show", "params": {"text": "还在"}}]});
    let more = json!({"plugin": {"events": ["actions.run"]}, "provides": {"actions": [{"id": "fix", "title": "修好它"}]}, "automations": [rule]});
    let mut helper = Puppet::of(&w, HELPER, &["notify"], more).await;
    let ok = async |method: &str, params: Value| assert_eq!(w.system(method, params).await["ok"], true, "{method}");
    ok("app.set_partner", json!({"app_id": DEMO, "other": HELPER, "grant": "always"})).await;
    ok("app.set_rule", json!({"app_id": HELPER, "id": "r", "on": true})).await;
    let screen = async |on: bool| {
        w.car(json!({"display_on": on, "display_off_seconds": if on { 0 } else { 60 }})).await;
        let is = |w: &World| {
            power::step(&w.core);
            w.core.runtime.lock().unwrap().suspended != on
        };
        w.until("the screen", is).await;
    };
    let waits = async |p: &mut Puppet, id: &str| {
        let comes = async { while p.next().await["id"] != id {} };
        assert!(tokio::time::timeout(Duration::from_millis(400), comes).await.is_err(), "{id}");
    };

    screen(false).await;
    helper.ask("late", "system.info", json!({})).await;
    on.ask("now", "system.info", json!({})).await;
    assert_eq!(on.next().await["id"], "now");
    waits(&mut helper, "late").await;
    w.core.automations.pretend(60);
    w.until("the rule", |w| w.core.notices.list().iter().any(|n| n.text == "还在")).await;

    on.ask("fix", "actions.run", json!({"action": "community.helper/fix"})).await;
    let run = loop {
        let v = helper.next().await;
        if v["name"] == "actions.run" {
            break v["data"]["run"].clone();
        }
        assert_eq!(v["id"], "late", "{v}");
    };
    helper.ask("done", "actions.answer", json!({"run": run, "ok": true, "value": "好了"})).await;
    let v = on.next().await;
    assert_eq!((&v["id"], &v["result"]["value"]), (&json!("fix"), &json!("好了")), "{v}");
    helper.ask("again", "system.info", json!({})).await;
    waits(&mut helper, "again").await;

    screen(true).await;
    while helper.next().await["id"] != "again" {}
    // The owner has the last word.
    screen(false).await;
    ok("app.set_background", json!({"app_id": DEMO, "on": false})).await;
    w.until("its end", |w| w.core.plugins.view(DEMO)["running"] == false).await;
}
