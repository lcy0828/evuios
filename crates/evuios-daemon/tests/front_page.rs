//! An app in the place of the home page, and what it may know and do about the others.

mod common;

use common::{DEMO, PAGE, SITE, World, http, manifest, package, split};
use evpkg_spec::{Cap, Grant};
use serde_json::{Value, json};

const TILES: &str = "community.tiles";
const TILES_SITE: &str = "community--tiles.localhost";

fn tiles(version: &str, home: bool) -> Vec<u8> {
    let mut m = manifest(TILES, version, "allowed", &["apps"]);
    (m["name"], m["ui"]["home"]) = (json!("大图标"), json!(home));
    package(&m, &[PAGE])
}

fn demo() -> Vec<u8> {
    package(&manifest(DEMO, "1.0.0", "allowed", &["network"]), &[PAGE])
}

async fn home(w: &World) -> Value {
    w.system("overview", json!({})).await["result"]["home"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_is_the_home_page_if_the_owner_wants_it() {
    let w = World::new("front").await;
    w.install(&tiles("1.0.0", true), 1).await;
    w.install(&demo(), 2).await;
    let mut o = w.open(TILES).await;
    let token = o.token.clone();
    let ask = async || w.call(TILES_SITE, &token, "home.request", json!({})).await["result"].clone();
    assert!(home(&w).await.is_null());

    let (r, p) = tokio::join!(ask(), w.answer(&mut o, "cancel"));
    assert_eq!((r, &p["title"]), (json!({"home": false}), &json!("把“大图标”设为首页？")));
    assert!(p["lines"].to_string().contains("你装了哪些应用") && p["anywhere"] == true, "{p}");
    assert_eq!((home(&w).await, w.core.grant(TILES, Cap::Apps)), (Value::Null, Grant::Ask));

    let (r, _) = tokio::join!(ask(), w.answer(&mut o, "run"));
    assert_eq!(r, json!({"home": true}));
    let is_it = json!({"app_id": TILES, "name": "大图标", "trouble": null});
    assert_eq!((home(&w).await, w.core.grant(TILES, Cap::Apps)), (is_it.clone(), Grant::Always), "there would be nothing on it");
    assert_eq!(w.get("127.0.0.1", "/").await.info("__SYS__")["home"], is_it);
    assert_eq!(w.call(TILES_SITE, &token, "system.info", json!({})).await["result"]["home"], true);
    assert_eq!(ask().await, json!({"home": true}), "without another question");

    // It cannot be opened now, and the desk has to know that.
    w.system("mode.maintenance", json!({"on": true})).await;
    assert_eq!(home(&w).await["trouble"], "应用已暂停");
    w.system("mode.maintenance", json!({"on": false})).await;
    assert_eq!(home(&w).await["trouble"], json!(null));

    // Back again, and as the owner likes.
    assert_eq!(w.system("home.set", json!({"app_id": null})).await["ok"], true);
    assert!(home(&w).await.is_null());
    assert_eq!(w.system("home.set", json!({"app_id": DEMO})).await["error"]["message"], "这个应用不能当首页");
    let o = w.open(DEMO).await;
    assert_eq!(w.call(SITE, &o.token, "home.request", json!({})).await["error"]["code"], "not_declared");
    let can = |v: &Value| v["result"]["apps"].as_array().unwrap().iter().map(|a| a["home"] == true).collect::<Vec<_>>();
    assert_eq!(can(&w.system("overview", json!({})).await), [false, true]);

    // A version that is none, one that is one again, and none at all.
    assert_eq!(w.system("home.set", json!({"app_id": TILES})).await["ok"], true);
    w.install(&tiles("1.1.0", false), 1).await;
    assert!(home(&w).await.is_null());
    w.install(&tiles("1.2.0", true), 1).await;
    assert_eq!(home(&w).await, is_it);
    w.system("app.uninstall", json!({"app_id": TILES})).await;
    assert!(home(&w).await.is_null());
    w.install(&tiles("1.2.0", true), 1).await;
    assert!(home(&w).await.is_null(), "the owner has not chosen it since");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_shows_and_opens_the_others_if_the_owner_lets_it() {
    let w = World::new("others").await;
    w.install(&tiles("1.0.0", true), 1).await;
    w.install(&demo(), 2).await;
    let d = w.open(DEMO).await;
    let shortcut = json!({"id": "map", "title": "地图", "url": "https://example.com/", "color": "#336699"});
    assert_eq!(w.call(SITE, &d.token, "shortcut.put", shortcut).await["ok"], true);
    assert_eq!(w.call(SITE, &d.token, "apps.list", json!({})).await["error"]["code"], "not_declared");

    let mut o = w.open(TILES).await;
    let token = o.token.clone();
    let call = async |method: &str, p: Value| w.call(TILES_SITE, &token, method, p).await;
    let mut events = w.events(TILES_SITE, &format!("/api/v2/events?s={token}")).await;
    let (r, _) = tokio::join!(call("apps.list", json!({})), w.answer(&mut o, "while_using"));
    let r = &r["result"];
    let mine = json!({"app_id": DEMO, "name": "演示", "version": "1.0.0", "summary": "", "category": null, "icon": r["apps"][0]["icon"], "has_ui": true, "theme_only": false, "update": null, "playing": false, "removable": true});
    assert_eq!((&r["apps"][0], &r["apps"][1]["app_id"]), (&mine, &json!(TILES)), "{r}");
    assert_eq!(r["shortcuts"], json!([{"app_id": DEMO, "id": "map", "title": "地图", "color": "#336699"}]));

    // The picture comes from a host of its own, and only to whoever may know.
    let url = r["apps"][0]["icon"].as_str().unwrap();
    let (host, path) = split(url);
    assert_eq!(host, "icon.community--tiles.localhost");
    let icon = w.get(&host, &path).await;
    assert!(icon.status == 200 && icon.text().contains("<svg"), "{}", icon.head);
    assert_eq!(w.get(&host, &path.replace(&token, &d.token)).await.status, 403);
    assert_eq!(w.get(&host, "/api/v2/icon/community.demo").await.status, 403);
    assert_eq!(w.get("icon.community--demo.localhost", &path).await.status, 403, "with the key of another app's page");

    // The desk does it, as if the owner had tapped it.
    let page = o.shell["page"].clone();
    for (method, p, what) in [
        ("apps.open", json!({"app_id": DEMO}), json!({"page": page, "path": "/open/community.demo"})),
        ("apps.open", json!({"app_id": DEMO, "shortcut": "map"}), json!({"page": page, "shortcut": {"app_id": DEMO, "id": "map"}})),
        ("apps.settings", json!({"app_id": DEMO}), json!({"page": page, "path": "/settings#app/community.demo"})),
        ("apps.settings", json!({}), json!({"page": page, "path": "/settings"})),
    ] {
        assert_eq!(call(method, p).await["ok"], true, "{what}");
        assert_eq!(o.events.next("desk.open").await, what);
    }
    for (method, p) in [("apps.open", json!({"app_id": "community.none"})), ("apps.open", json!({"app_id": DEMO, "shortcut": "none"})), ("apps.settings", json!({"app_id": "community.none"}))] {
        assert_eq!(call(method, p).await["error"]["code"], "invalid_params");
    }

    // Removing one is up to the owner, and whoever goes on asking can lose the right to.
    let (r, p) = tokio::join!(call("apps.uninstall", json!({"app_id": DEMO})), w.answer(&mut o, "cancel"));
    assert_eq!((&r["result"], &p["title"]), (&json!({"uninstalled": false}), &json!("卸载“演示”？")));
    let values = |p: &Value| p["choices"].as_array().unwrap().iter().map(|c| c["value"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!(values(&p), ["cancel", "run"]);
    let (r, p) = tokio::join!(call("apps.uninstall", json!({"app_id": DEMO})), w.answer(&mut o, "run"));
    assert_eq!((&r["result"], values(&p)), (&json!({"uninstalled": true}), ["cancel", "deny", "run"].map(str::to_owned).to_vec()));
    assert!(w.core.apps.get(DEMO).is_none());
    events.next("apps.changed").await;
    assert_eq!(call("apps.list", json!({})).await["result"]["apps"].as_array().unwrap().len(), 1);
    w.install(&demo(), 2).await;
    events.next("apps.changed").await;
    let (r, _) = tokio::join!(call("apps.uninstall", json!({"app_id": DEMO})), w.answer(&mut o, "deny"));
    assert_eq!(r["error"]["code"], "permission_denied");
    assert_eq!(w.core.grant(TILES, Cap::Apps), Grant::Deny);
    assert_eq!(w.get(&host, &path).await.status, 403);
    assert_eq!(call("apps.list", json!({})).await["error"]["code"], "permission_denied");

    // Always, but nothing comes up on the screen while the owner looks at something else.
    w.agree(TILES, "apps", "always").await;
    w.system("shell.visible", json!({"page": page, "visible": false})).await;
    assert_eq!(call("apps.list", json!({})).await["ok"], true);
    assert_eq!(call("apps.open", json!({"app_id": DEMO})).await["error"]["code"], "no_display");
}

/// Neither the owner nor an app they let remove others gets rid of it, and nobody is asked for nothing.
/// What belongs in the settings is found there, not among the apps.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_of_evuios_cannot_be_removed() {
    const INSIDE: &str = "community.inside";
    let list = json!({"built_in": [DEMO], "in_settings": [INSIDE]}).to_string();
    let w = World::with("part", |root| std::fs::write(root.join("local-repos/preinstalled.json"), list).unwrap()).await;
    w.install(&tiles("1.0.0", true), 1).await;
    w.install(&demo(), 2).await;
    w.install(&package(&manifest(INSIDE, "1.0.0", "allowed", &[]), &[PAGE]), 2).await;
    w.agree(TILES, "apps", "always").await;
    let o = w.open(TILES).await;
    let call = async |method: &str, p: Value| w.call(TILES_SITE, &o.token, method, p).await;
    for id in [DEMO, INSIDE] {
        let r = call("apps.uninstall", json!({"app_id": id})).await;
        assert_eq!(r["error"]["code"], "not_supported", "{r}");
        assert_eq!(w.system("app.uninstall", json!({"app_id": id})).await["error"]["message"], r["error"]["message"]);
    }
    let shown = |v: &Value, what: &str| v["result"]["apps"].as_array().unwrap().iter().map(|a| (a["app_id"].as_str().unwrap().to_owned(), a[what] == true)).collect::<Vec<_>>();
    let these = |list: &[(&str, bool)]| list.iter().map(|(id, is)| ((*id).to_owned(), *is)).collect::<Vec<_>>();
    assert_eq!(shown(&call("apps.list", json!({})).await, "removable"), these(&[(DEMO, false), (TILES, true)]));
    let all = w.system("overview", json!({})).await;
    assert_eq!(shown(&all, "removable"), these(&[(DEMO, false), (INSIDE, false), (TILES, true)]));
    assert_eq!(shown(&all, "in_settings"), these(&[(DEMO, false), (INSIDE, true), (TILES, false)]));
    assert_eq!((&w.open(INSIDE).await.shell["in_settings"], &o.shell["in_settings"]), (&json!(true), &json!(false)));
}

/// On a phone or computer the owner can do the same in EvuiOS's own pages, so an app can ask them there.
#[tokio::test(flavor = "multi_thread")]
async fn the_owner_far_away_answers_what_is_theirs_to_decide() {
    let w = World::new("faraway").await;
    w.install(&tiles("1.0.0", true), 1).await;
    w.agree(TILES, "apps", "always").await;
    assert_eq!(w.system("privacy.configure", json!({"new_passcode": "2468"})).await["ok"], true);
    let (name, owner) = ("car.example.com", w.core.keys.owner.clone());
    let site = format!("https://{name}:{}", w.remote);
    let open = http(w.remote, name, "POST", "/api/v2/privacy/unlock", &[("X-Forwarded-For", "203.0.113.9"), ("Origin", &site)], br#"{"passcode":"2468"}"#).await;
    let cookie = open.head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap().to_owned();
    let mine = [("X-Forwarded-For", "203.0.113.9"), ("Cookie", cookie.as_str()), ("X-EvuiOS-Owner", owner.as_str())];
    let system = async |method: &str, p: Value| http(w.remote, name, "POST", "/api/v2/system/call", &mine, json!({"method": method, "params": p}).to_string().as_bytes()).await.json();

    let desk = http(w.remote, name, "GET", "/", &mine, b"").await.info("__SYS__")["page"].as_str().unwrap().to_owned();
    let mut events = common::Events::over(w.remote, name, &format!("/api/v2/system/events?page={desk}&k={owner}"), &mine).await;
    let shell = system("shell.open", json!({"page": desk, "app_id": TILES})).await["result"].clone();
    let app = http(w.remote, name, "GET", shell["src"].as_str().unwrap(), &mine[..1], b"").await.info("__EVUIOS__")["session"].as_str().unwrap().to_owned();
    system("shell.bind", json!({"page": shell["page"], "session": app})).await;
    let ask = async |method: &str, p: Value| {
        let body = json!({"id": "1", "method": method, "params": p}).to_string();
        http(w.remote, name, "POST", "/api/v2/call", &[mine[0], ("X-EvuiOS-Session", &app)], body.as_bytes()).await.json()
    };
    let icon = ask("apps.list", json!({})).await["result"]["apps"][0]["icon"].as_str().unwrap().to_owned();
    assert!(icon.starts_with("/api/v2/icon/"), "{icon}");
    assert_eq!(http(w.remote, name, "GET", &icon, &mine[..1], b"").await.status, 200);

    let answered = async {
        let p = events.next("prompt").await;
        assert_eq!((&p["page"], &p["anywhere"]), (&shell["page"], &json!(true)));
        system("prompt.answer", json!({"id": p["id"], "value": "run"})).await
    };
    let (r, a) = tokio::join!(ask("home.request", json!({})), answered);
    assert_eq!((&r["result"], &a["result"]["taken"]), (&json!({"home": true}), &json!(true)), "{r} {a}");
}
