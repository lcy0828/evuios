//! An app that is a store: what it sees, what it can ask for, and what stays with the owner.

mod common;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use common::{DEMO, Events, Open, PAGE, World, large, manifest, package, shop, shop_without, signature, web};
use evpkg_spec::{Cap, Grant};
use serde_json::{Value, json};

const STORE: &str = "community.shelf";
const STORE_SITE: &str = "community--shelf.localhost";

fn demo(version: &str) -> (Value, Vec<u8>) {
    let m = manifest(DEMO, version, "allowed", &["location"]);
    let packed = package(&m, &[PAGE]);
    (m, packed)
}

/// The store on the desk, with the owner's leave to install apps, and its events.
async fn a_store(w: &World) -> (Open, Events) {
    let mut m = manifest(STORE, "1.0.0", "allowed", &["install"]);
    m["name"] = json!("好店");
    w.install(&package(&m, &[PAGE]), 3).await;
    w.agree(STORE, "install", "always").await;
    let o = w.open(STORE).await;
    let events = w.events(STORE_SITE, &format!("/api/v2/events?s={}", o.token)).await;
    (o, events)
}

fn version(w: &World) -> String {
    w.core.apps.get(DEMO).map_or_else(String::new, |a| a.manifest().version.clone())
}

async fn waiting(w: &World) -> Vec<Value> {
    w.system("overview", json!({})).await["result"]["installs"].as_array().unwrap().clone()
}

fn message(v: &Value) -> &str {
    v["error"]["message"].as_str().unwrap_or_else(|| panic!("no error: {v}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_offers_and_the_owner_decides() {
    let w = World::new("market").await;
    let (one, two) = (demo("1.0.0"), demo("2.0.0"));
    let url = shop(&w.root, 1, &[(&one.0, &one.1, 1)]);
    w.system("store.add_source", json!({"url": url})).await;
    let (mut o, mut events) = a_store(&w).await;
    let token = o.token.clone();
    let call = async |method: &str, p: Value| w.call(STORE_SITE, &token, method, p).await;

    let list = call("store.list", json!({})).await["result"].clone();
    let offer = &list["offers"][0];
    assert_eq!((&offer["app_id"], &offer["version"], &offer["installed"], &offer["update"], &offer["high"]), (&json!(DEMO), &json!("1.0.0"), &Value::Null, &json!(false), &json!(false)), "{list}");
    assert_eq!(offer["permissions"], json!([{"cap": "location", "title": "车辆位置", "level": "sensitive", "reason": "测试"}]));
    let source = &list["sources"][0];
    assert_eq!((&source["name"], &source["host"], &source["count"], &offer["source"]), (&json!("自带"), &Value::Null, &json!(1), &source["id"]));
    // Some addresses have a key of the owner in them.
    assert!(!list.to_string().contains("local-repos"), "{list}");

    // The first time the owner reads what it is.
    let ask = async |p: Value| call("store.install", p).await;
    let (r, p) = tokio::join!(ask(json!({"app_id": DEMO})), w.answer(&mut o, "cancel"));
    assert_eq!(r["result"], json!({"installed": false, "app_id": DEMO, "version": "1.0.0"}));
    assert_eq!((&p["title"], &p["install"]["by"], &p["install"]["permissions"][0]["cap"]), (&json!("安装“演示” 1.0.0？"), &json!("好店"), &json!("location")), "{p}");
    assert_eq!((version(&w).as_str(), waiting(&w).await.len()), ("", 0));
    let (r, _) = tokio::join!(ask(json!({"app_id": DEMO, "source": source["id"]})), w.answer(&mut o, "run"));
    assert_eq!((&r["result"]["installed"], version(&w).as_str()), (&json!(true), "1.0.0"), "{r}");
    assert!(w.core.audit_log().list().iter().any(|e| e.app_id == DEMO && e.detail.ends_with("，由“好店”请求")));
    events.next("store.changed").await;
    assert_eq!(call("store.list", json!({})).await["result"]["offers"][0]["installed"], "1.0.0");

    // An update by the same people goes ahead, going back does not, and other people are no update.
    shop(&w.root, 2, &[(&two.0, &two.1, 1)]);
    assert_eq!(call("store.refresh", json!({})).await["ok"], true);
    events.next("store.changed").await;
    assert_eq!(call("store.list", json!({})).await["result"]["offers"][0]["update"], true);
    assert_eq!(ask(json!({"app_id": DEMO})).await["result"]["installed"], true);
    assert_eq!(version(&w), "2.0.0");
    shop(&w.root, 3, &[(&one.0, &one.1, 1)]);
    call("store.refresh", json!({})).await;
    let (_, p) = tokio::join!(ask(json!({"app_id": DEMO})), w.answer(&mut o, "cancel"));
    assert_eq!(p["title"], "把“演示”从 2.0.0 换成 1.0.0？");
    shop(&w.root, 4, &[(&two.0, &two.1, 8)]);
    call("store.refresh", json!({})).await;
    assert_eq!(call("store.list", json!({})).await["result"]["offers"][0]["other_publisher"], true);
    let r = ask(json!({"app_id": DEMO})).await;
    assert!(r["error"]["code"] == "install_failed" && message(&r).contains("另一个发布者"), "{r}");
    for (p, why) in [(json!({"app_id": "community.none"}), "没有这个应用"), (json!({}), "写 app_id"), (json!({"app_id": DEMO, "file": "a"}), "写 app_id"), (json!({"app_id": DEMO, "source": "0"}), "没有这个应用")] {
        assert!(message(&ask(p).await).contains(why));
    }

    // Whoever goes on asking can lose the right to.
    w.system("app.uninstall", json!({"app_id": DEMO})).await;
    let (_, p) = tokio::join!(ask(json!({"app_id": DEMO})), w.answer(&mut o, "cancel"));
    assert!(p["choices"].to_string().contains("不再让它安装应用"), "{p}");
    let (r, _) = tokio::join!(ask(json!({"app_id": DEMO})), w.answer(&mut o, "deny"));
    assert_eq!((&r["error"]["code"], w.core.grant(STORE, Cap::Install)), (&json!("permission_denied"), Grant::Deny));
    assert_eq!(call("store.list", json!({})).await["error"]["code"], "permission_denied");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_app_waits_when_nobody_is_there_to_be_asked() {
    let w = World::new("nobody").await;
    let ids: Vec<String> = (1..=5).map(|i| format!("community.app{i}")).collect();
    let apps: Vec<(Value, Vec<u8>)> = ids.iter().map(|id| manifest(id, "1.0.0", "allowed", &[])).map(|m| (m.clone(), package(&m, &[PAGE]))).collect();
    let url = shop(&w.root, 1, &apps.iter().map(|(m, p)| (m, p.as_slice(), 1)).collect::<Vec<_>>());
    w.system("store.add_source", json!({"url": url})).await;
    let (o, _events) = a_store(&w).await;
    let ask = async |id: &str| w.call(STORE_SITE, &o.token, "store.install", json!({"app_id": id})).await;
    // Behind another app, or closed: the store goes on, and the owner finds it later.
    w.system("shell.visible", json!({"page": o.shell["page"], "visible": false})).await;
    for id in &ids[..4] {
        assert_eq!(ask(id).await["result"], json!({"installed": false, "app_id": id, "version": "1.0.0", "waiting": true}));
    }
    assert_eq!(ask(&ids[4]).await["error"]["code"], "rate_limited");
    let there = waiting(&w).await;
    assert!(there.len() == 4 && there.iter().all(|v| v["by"] == "好店"), "{there:?}");
    // The same one again takes the place of the first.
    assert_eq!(w.system("store.cancel", json!({"id": there[0]["id"]})).await["ok"], true);
    assert_eq!(ask(&ids[4]).await["result"]["waiting"], true);
    let id = waiting(&w).await.iter().find(|v| v["app_id"] == ids[4]).unwrap()["id"].clone();
    assert_eq!(w.system("store.install", json!({"id": id})).await["ok"], true);
    assert!(w.core.apps.get(&ids[4]).is_some());

    // What it has asked for goes with it.
    w.system("app.uninstall", json!({"app_id": STORE})).await;
    assert_eq!(waiting(&w).await, [] as [Value; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_brings_its_own_packages() {
    let w = World::new("ownshelf").await;
    let (mut o, _events) = a_store(&w).await;
    let token = o.token.clone();
    let call = async |method: &str, p: Value| w.call(STORE_SITE, &token, method, p).await;
    let put = async |path: &str, bytes: &[u8]| assert_eq!(call("files.write", json!({"path": path, "base64": B64.encode(bytes)})).await["ok"], true);
    let ask = async || call("store.install", json!({"file": "cache/a.evpkg"})).await;
    let (_, packed) = demo("1.0.0");
    let sign = |packed: &[u8]| B64.decode(signature(packed, 1)).unwrap();

    assert!(ask().await["error"]["code"] != Value::Null, "not there");
    put("cache/a.evpkg", &packed).await;
    let r = ask().await;
    assert!(r["error"]["code"] == "install_failed" && message(&r).contains("没有签名"), "{r}");
    put("cache/a.evpkg.sig.json", b"{}").await;
    assert!(message(&ask().await).contains("格式有误"));
    put("cache/a.evpkg.sig.json", &sign(b"something else")).await;
    assert_eq!(ask().await["error"]["code"], "install_failed");
    put("cache/a.evpkg.sig.json", &sign(&packed)).await;
    let (r, p) = tokio::join!(ask(), w.answer(&mut o, "run"));
    assert!(r["result"]["installed"] == true && p["install"]["publisher"].as_str().unwrap().starts_with("第三方 · community（"), "{r} {p}");
    let next = demo("1.1.0").1;
    put("cache/a.evpkg", &next).await;
    put("cache/a.evpkg.sig.json", &sign(&next)).await;
    assert_eq!(ask().await["result"], json!({"installed": true, "app_id": DEMO, "version": "1.1.0"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_follows_what_it_has_asked_for() {
    let w = World::new("following").await;
    let m = manifest(DEMO, "1.0.0", "allowed", &[]);
    let packed = large(&m, 3 * 1024 * 1024);
    shop(&w.root, 1, &[(&m, &packed, 1)]);
    let url = format!("{}/shop.json?key=secret", web(&w).await);
    let (mut o, mut events) = a_store(&w).await;
    let token = o.token.clone();
    let call = async |method: &str, p: Value| w.call(STORE_SITE, &token, method, p).await;

    // Where apps come from is up to the owner.
    let add = async || call("store.add_source", json!({"url": url})).await;
    let (r, p) = tokio::join!(add(), w.answer(&mut o, "cancel"));
    assert_eq!((&r["result"], &p["code"]), (&json!({"added": false}), &json!(url)));
    let (r, _) = tokio::join!(add(), w.answer(&mut o, "run"));
    let source = r["result"]["source"].clone();
    assert!(source["count"] == 1 && source["host"].as_str().unwrap().starts_with("127.0.0.1:"), "{r}");
    assert_eq!(add().await["result"], json!({"added": true, "source": source}), "without another question");
    assert!(!call("store.list", json!({})).await.to_string().contains("secret"));
    assert_eq!(call("store.add_source", json!({"url": "file:///etc/passwd"})).await["error"]["code"], "invalid_params");

    // It stops half way, and so does the wait for it.
    let (r, ()) = tokio::join!(call("store.install", json!({"app_id": DEMO})), async {
        let half = json!({"app_id": DEMO, "have": packed.len() / 2, "all": packed.len(), "state": "downloading"});
        while events.next("store.progress").await != half {}
        assert_eq!(call("store.stop", json!({"app_id": "community.none"})).await["result"]["stopped"], false);
        assert_eq!(call("store.stop", json!({"app_id": DEMO})).await["result"]["stopped"], true);
        while events.next("store.progress").await["state"] != "over" {}
    });
    assert_eq!(r["error"]["code"], "cancelled_by_owner");
    let (r, _) = tokio::join!(call("store.install", json!({"app_id": DEMO})), w.answer(&mut o, "run"));
    assert_eq!(r["result"]["installed"], true, "{r}");

    // What the owner has asked for is none of its business.
    let next = manifest(DEMO, "1.1.0", "allowed", &[]);
    shop(&w.root, 2, &[(&next, &large(&next, 1024 * 1024), 1)]);
    call("store.refresh", json!({})).await;
    let mine = w.system("store.prepare", json!({"app_id": DEMO, "source_url": url}));
    let (r, stopped) = tokio::join!(mine, async {
        o.events.next("install.progress").await;
        call("store.stop", json!({"app_id": DEMO})).await["result"]["stopped"].clone()
    });
    assert_eq!((&r["result"]["installed"], stopped), (&json!(true), json!(false)), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_hears_that_an_app_was_withdrawn_and_decides() {
    let w = World::new("withdrawn").await;
    let one = demo("1.0.0");
    let apps: &[(&Value, &[u8], u8)] = &[(&one.0, &one.1, 1)];
    let url = shop(&w.root, 1, apps);
    w.system("store.add_source", json!({"url": url})).await;
    let r = w.system("store.prepare", json!({"app_id": DEMO, "source_url": url})).await["result"]["id"].clone();
    assert_eq!(w.system("store.install", json!({"id": r})).await["ok"], true);
    let (o, _events) = a_store(&w).await;
    let look = async || {
        w.system("store.sync", json!({})).await;
        let v = w.system("overview", json!({})).await["result"].clone();
        (v["apps"][0]["withdrawn"].clone(), v["notices"].as_array().unwrap().iter().map(|n| n["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>())
    };
    let offered = async || w.call(STORE_SITE, &o.token, "store.list", json!({})).await["result"]["offers"].as_array().unwrap().len();
    assert_eq!((look().await, offered().await), ((Value::Null, vec![]), 1));

    shop_without(&w.root, 2, apps, json!([{"app_id": DEMO, "versions": ["1.0.0"], "reason": "会把位置发给广告商"}, {"app_id": "not an app"}]));
    let (withdrawn, said) = look().await;
    assert_eq!(withdrawn, json!({"by": "自带", "reason": "会把位置发给广告商"}));
    assert!(said.len() == 1 && said[0].contains("撤下了“演示” 1.0.0") && said[0].contains("会把位置发给广告商"), "{said:?}");
    assert_eq!(offered().await, 0);
    assert_eq!(version(&w), "1.0.0", "it stays, and so does what it may do");
    w.open(DEMO).await;

    // Once is enough.
    w.system("notice.clear", json!({"app_id": "evuios", "id": format!("withdrawn-{DEMO}")})).await;
    shop_without(&w.root, 3, apps, json!([{"app_id": DEMO, "reason": "会把位置发给广告商"}]));
    let (withdrawn, said) = look().await;
    assert!(withdrawn["by"] == "自带" && said.is_empty(), "{said:?}");
    let w = w.next().await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(w.system("overview", json!({})).await["result"]["notices"], json!([]));

    // It was a mistake.
    shop(&w.root, 4, apps);
    w.system("store.sync", json!({})).await;
    w.until("it to be forgotten", |w| w.core.settings.read(|s| s.withdrawn.is_empty())).await;
    assert!(w.system("overview", json!({})).await["result"]["apps"][0]["withdrawn"].is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_can_deliver_a_settings_update_without_signing_as_the_system() {
    let id = "evui.a-page";
    let w = World::with("store-split", |root| {
        let repos = root.join("local-repos");
        std::fs::write(repos.join("official.pub"), evpkg_spec::sign_payload_ed25519(&[7; 32], b"").publisher_pubkey_hex).unwrap();
        std::fs::write(repos.join("preinstalled.json"), json!({"in_settings": [id]}).to_string()).unwrap();
    })
    .await;
    let make = |v| manifest(id, v, "allowed", &[]);
    assert_eq!(w.install(&package(&make("1.0.0"), &[PAGE]), 7).await["ok"], true);
    let (o, _events) = a_store(&w).await;
    // The catalogue uses key 5, the official app uses key 7.
    let offer = async |serial, v, signer| {
        let m = make(v);
        let url = shop(&w.root, serial, &[(&m, &package(&m, &[PAGE]), signer)]);
        assert_eq!(w.system("store.add_source", json!({"url": url})).await["ok"], true);
        w.call(STORE_SITE, &o.token, "store.list", json!({})).await["result"].clone()
    };
    assert_eq!(offer(1, "1.0.0", 7).await["offers"], json!([]));
    assert_eq!(offer(2, "1.1.0", 5).await["offers"], json!([]));
    let list = offer(3, "1.1.0", 7).await;
    assert_eq!(list["sources"][0]["official"], false);
    assert_eq!(list["sources"][0]["reviewed"], false);
    let app = &list["offers"][0];
    assert_eq!(app["official"], true);
    assert_eq!(app["in_settings"], true);
    assert_eq!(app["update"], true);
    let r = w.call(STORE_SITE, &o.token, "store.install", json!({"app_id": id})).await;
    assert_eq!(r["result"]["installed"], true, "{r}");
    assert_eq!(w.core.apps.get(id).unwrap().manifest().version, "1.1.0");
}
