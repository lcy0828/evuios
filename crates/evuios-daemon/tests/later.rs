//! What an app needs while nobody is there to be asked, and questions whose page is closed.

mod common;

use std::time::{Duration, Instant};

use common::{DEMO, PAGE, SITE, World, manifest, package};
use evpkg_spec::{Cap, Grant};
use evuios_api::{CallRequest, Context};
use evuios_daemon::api::{self, Caller};
use serde_json::{Value, json};

fn app(caps: &[&str]) -> Vec<u8> {
    package(&manifest(DEMO, "1.0.0", "allowed", caps), &[PAGE])
}

/// As a plugin of the app would call it, with its page closed.
async fn behind(w: &World, method: &str) -> &'static str {
    behind_with(w, method, json!({})).await
}

async fn behind_with(w: &World, method: &str, params: Value) -> &'static str {
    let who = Caller { app_id: DEMO.into(), ctx: Context::Plugin, session: None };
    let req = CallRequest { id: String::new(), seq: None, method: method.into(), params };
    api::call(&w.core, &who, req).await.map_or_else(|e| e.code.wire(), |_| "ok")
}

async fn wants(w: &World) -> Value {
    w.system("overview", json!({})).await["result"]["wants"].clone()
}

async fn answer(w: &World, q: &Value, value: &str) {
    assert_eq!(w.system("prompt.answer", json!({"id": q["id"], "value": value})).await["result"]["taken"], true, "{q}");
}

async fn choose(w: &World, cap: &str, grant: &str) {
    assert_eq!(w.system("app.set_grant", json!({"app_id": DEMO, "cap": cap, "grant": grant})).await["ok"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn it_is_written_down_and_asked_on_the_home_page() {
    let w = World::new("later").await;
    w.install(&app(&["location", "places"]), 1).await;
    for _ in 0..3 {
        assert_eq!(behind(&w, "vehicle.location.get").await, "permission_required");
    }
    assert_eq!(behind(&w, "places.list").await, "permission_required");
    let entry = |due: bool| json!([{"app_id": DEMO, "app_name": "演示", "titles": ["车辆位置", "常去的地方"], "due": due}]);
    assert_eq!(wants(&w).await, entry(true));
    assert!(w.core.prompts.open().is_empty(), "nobody is there");

    let page = w.get("127.0.0.1", "/").await.info("__SYS__")["page"].clone();
    let mut desk = w.events("127.0.0.1", &format!("/api/v2/system/events?page={}&k={}", page.as_str().unwrap(), w.core.keys.owner)).await;
    let look = async |app: Value| assert_eq!(w.system("want.ask", json!({"page": page, "app_id": app})).await["ok"], true);
    let quiet = async || {
        look(Value::Null).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        w.core.prompts.open().is_empty()
    };

    // "Later" counts for everything this app wants, until tomorrow.
    look(Value::Null).await;
    let q = desk.next("prompt").await;
    assert_eq!((&q["title"], &q["page"], &q["choices"][0]["value"]), (&json!("允许“演示”关闭页面后也能使用车辆位置吗？"), &page, &json!("always")), "{q}");
    answer(&w, &q, "cancel").await;
    desk.next("prompt.closed").await;
    assert!(quiet().await);
    assert_eq!(wants(&w).await, entry(false));

    // Unless the owner brings it up. "While using" is an answer too.
    look(json!(DEMO)).await;
    let q = desk.next("prompt").await;
    assert!(q["title"].as_str().unwrap().contains("车辆位置"), "{q}");
    answer(&w, &q, "while_using").await;
    let q = desk.next("prompt").await;
    assert!(q["title"].as_str().unwrap().contains("常去的地方"), "{q}");
    answer(&w, &q, "always").await;
    w.until("the second answer", |w| w.core.grant(DEMO, Cap::Places) == Grant::Always).await;
    assert_eq!(wants(&w).await, json!([]));
    assert_eq!((behind(&w, "places.list").await, behind(&w, "vehicle.location.get").await), ("ok", "permission_denied"));
    assert!(wants(&w).await == json!([]) && quiet().await, "not asked twice");

    // What the owner changes in the settings counts in the same way.
    choose(&w, "location", "ask").await;
    assert_eq!(behind(&w, "vehicle.location.get").await, "permission_required");
    assert_eq!(wants(&w).await[0]["titles"], json!(["车辆位置"]));
    choose(&w, "location", "always").await;
    assert_eq!((wants(&w).await, behind(&w, "vehicle.location.get").await), (json!([]), "ok"));
    choose(&w, "location", "while_using").await;
    assert_eq!((behind(&w, "vehicle.location.get").await, wants(&w).await), ("permission_denied", json!([])));

    let saved = || std::fs::read_to_string(w.root.join("state/wants.json")).unwrap();
    assert!(saved().contains(DEMO));
    w.system("app.uninstall", json!({"app_id": DEMO, "delete_data": true})).await;
    assert!(!saved().contains(DEMO));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_is_asked_when_the_app_is_opened_and_its_plugin_hears_the_answer() {
    let wasm = wat::parse_str(include_str!("later.wat")).unwrap();
    let w = World::new("lateropen").await;
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["location", "vin"]);
    m["plugin"] = json!({"module": "plugin.wasm", "events": ["permission.changed"]});
    let r = w.install(&package(&m, &[PAGE, ("plugin.wasm", &wasm)]), 1).await;
    assert_eq!(r["ok"], true, "{r}");
    w.until("the plugin to go without it", |w| w.core.wants.has(DEMO, &Cap::Location.into())).await;

    let mut o = w.open(DEMO).await;
    let mut heard = w.events(SITE, &format!("/api/v2/events?s={}", o.token)).await;
    let q = o.events.next("prompt").await;
    assert_eq!(q["page"], o.shell["page"]);
    answer(&w, &q, "always").await;
    assert_eq!(heard.next("plugin.message").await["message"], "found");

    // With the app in front of the owner there is nothing to wait for.
    assert_eq!(behind(&w, "vehicle.vin.get").await, "permission_required");
    let q = o.events.next("prompt").await;
    assert!(q["title"].as_str().unwrap().contains("车架号"), "{q}");
    answer(&w, &q, "deny").await;
    w.until("the answer", |w| w.core.grant(DEMO, Cap::Vin) == Grant::Deny).await;
    assert_eq!((behind(&w, "vehicle.vin.get").await, wants(&w).await), ("permission_denied", json!([])));
}

/// The same for something that moves: settled once, and from then on it works without the owner.
#[tokio::test(flavor = "multi_thread")]
async fn an_action_nobody_could_be_asked_about_is_settled_on_the_home_page() {
    let w = World::new("laterdeed").await;
    w.install(&app(&["body.windows"]), 1).await;
    let shut = async || behind_with(&w, "vehicle.body.command", json!({"action": "close_windows"})).await;
    let done = async || w.car_view().await["log"].as_array().unwrap().len();
    assert_eq!((shut().await, done().await), ("permission_required", 0));
    assert_eq!(wants(&w).await[0]["titles"], json!(["开关车窗"]));

    let page = w.get("127.0.0.1", "/").await.info("__SYS__")["page"].clone();
    let mut desk = w.events("127.0.0.1", &format!("/api/v2/system/events?page={}&k={}", page.as_str().unwrap(), w.core.keys.owner)).await;
    w.system("want.ask", json!({"page": page, "app_id": null})).await;
    let q = desk.next("prompt").await;
    assert_eq!((&q["title"], &q["choices"][0]["value"]), (&json!("允许“演示”开关车窗吗？"), &json!("always")), "{q}");
    answer(&w, &q, "every_time").await;
    w.until("the answer", |w| w.core.grant(DEMO, Cap::BodyWindows) == Grant::EveryTime).await;

    // Asked each time, as long as somebody can see it.
    let agree = async {
        let q = desk.next("prompt").await;
        assert!(q["title"] == "“演示”想要关闭全部车窗" && q["page"].is_null(), "{q}");
        answer(&w, &q, "every_time").await;
    };
    assert_eq!(tokio::join!(shut(), agree).0, "ok");
    drop(desk);
    w.until("the screen to be off", |w| !w.core.sessions.has_display()).await;
    assert_eq!((shut().await, done().await, wants(&w).await), ("no_display", 1, json!([])), "the owner wants to see it, so nothing is left to decide");
    choose(&w, "body.windows", "always").await;
    assert_eq!((shut().await, done().await), ("ok", 2));
}

/// Leaving the app is not an answer. Opened again, it can ask at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_goes_away_with_its_page() {
    let w = World::new("gone").await;
    w.install(&app(&["vin"]), 1).await;
    for round in 0..4 {
        let mut o = w.open(DEMO).await;
        let ask = async { w.call(SITE, &o.token, "vehicle.vin.get", json!({})).await };
        let leave = async {
            let t = Instant::now();
            let q = o.events.next("prompt").await;
            assert!(t.elapsed() < Duration::from_secs(2), "round {round}: {:?}", t.elapsed());
            w.system("shell.close", json!({"page": o.shell["page"]})).await;
            assert_eq!(o.events.next("prompt.closed").await["id"], q["id"]);
        };
        let (r, ()) = tokio::join!(ask, leave);
        assert_eq!(r["error"]["code"], "no_display", "{r}");
    }
}
