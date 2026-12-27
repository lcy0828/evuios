//! Packages on their way to the car: as large as there is room for, over a network that comes and goes,
//! and nothing is left behind of those that nobody wants.

mod common;

use common::{Answer, DEMO, PAGE, World, large, manifest, package, said, shop, signature, web};
use evuios_daemon::usage::Amount;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

const MB: u64 = 1024 * 1024;

fn demo(version: &str) -> (Value, Vec<u8>) {
    let m = manifest(DEMO, version, "allowed", &[]);
    let packed = package(&m, &[PAGE]);
    (m, packed)
}

/// How many packages are somewhere between arriving and being installed.
fn on_the_way(w: &World) -> usize {
    std::fs::read_dir(w.root.join("receiving")).map_or(0, Iterator::count)
}

async fn nothing_is_left(w: &World) {
    w.until("everything to be cleared away", |w| on_the_way(w) == 0).await;
}

async fn from_phone(w: &World, packed: &[u8], once: &str) -> Answer {
    let (pocket, sig) = (w.core.keys.pocket.clone(), signature(packed, 1));
    w.http("192.168.22.1", "POST", "/api/v2/phone/package", &[("X-EvuiOS-Phone", &pocket), ("X-EvuiOS-Signature", &sig), ("X-EvuiOS-Once", once)], packed).await
}

async fn waiting(w: &World) -> Vec<Value> {
    w.system("overview", json!({})).await["result"]["installs"].as_array().unwrap().clone()
}

fn version(w: &World) -> String {
    w.core.apps.get(DEMO).map_or_else(String::new, |a| a.manifest().version.clone())
}

/// What a phone sends is a suggestion. That it is an update makes no difference.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_package_from_the_phone_waits_for_the_owner() {
    let w = World::new("phonepkg").await;
    w.install(&demo("1.0.0").1, 1).await;
    let mut o = w.open(DEMO).await;
    let m = manifest(DEMO, "2.0.0", "allowed", &[]);
    let packed = large(&m, 40 * MB as usize);
    let first = from_phone(&w, &packed, "0123456789abcdef.1").await;
    assert_eq!(first.status, 200, "{}", first.text());
    let asked = o.events.next("install.review").await;
    assert_eq!((&asked["app_id"], &asked["version"], &asked["replaces"]), (&json!(DEMO), &json!("2.0.0"), &json!("1.0.0")), "{asked}");
    assert!(asked["bytes"].as_u64().unwrap() > 40 * MB, "{asked}");
    assert_eq!((version(&w).as_str(), on_the_way(&w)), ("1.0.0", 1), "unpacked, and not installed");
    // Its answer got lost on the way back.
    assert_eq!(from_phone(&w, &packed, "0123456789abcdef.1").await.json(), first.json());
    assert_eq!((waiting(&w).await, on_the_way(&w)), (vec![asked.clone()], 1));

    assert_eq!(w.system("store.install", json!({"id": asked["id"]})).await["ok"], true);
    assert_eq!(version(&w), "2.0.0");
    assert!(waiting(&w).await.is_empty());
    let film = w.http(common::SITE, "GET", "/film.mp4", &[("Range", "bytes=41943036-")], b"").await;
    assert_eq!((film.status, film.body.len()), (206, 4));
    nothing_is_left(&w).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_newest_of_an_app_waits() {
    let w = World::new("waits").await;
    let ask = async |v: &str| w.upload(&demo(v).1, Some(1)).await.json()["result"]["id"].clone();
    let old = ask("1.0.0").await;
    let new = ask("1.1.0").await;
    assert_eq!(waiting(&w).await.iter().map(|v| &v["id"]).collect::<Vec<_>>(), [&new]);
    let r = w.system("store.install", json!({"id": old})).await;
    assert!(r["error"]["message"].as_str().unwrap().contains("已过期"), "{r}");
    assert_eq!(w.system("store.cancel", json!({"id": new})).await["ok"], true);
    assert!(waiting(&w).await.is_empty());
    nothing_is_left(&w).await;

    // Installed meanwhile from somewhere else, or removed: what was compared with it means nothing any more.
    ask("1.2.0").await;
    let (m, packed) = demo("1.0.0");
    let url = shop(&w.root, 1, &[(&m, &packed, 1)]);
    w.system("store.add_source", json!({"url": url})).await;
    let r = w.system("store.prepare", json!({"app_id": DEMO, "source_url": url})).await["result"].clone();
    assert_eq!(waiting(&w).await, std::slice::from_ref(&r));
    assert!(r["installed"].is_null(), "new here: {r}");
    assert_eq!(w.system("store.install", json!({"id": r["id"]})).await["ok"], true);
    ask("1.3.0").await;
    let (m, packed) = demo("1.1.0");
    shop(&w.root, 2, &[(&m, &packed, 1)]);
    w.system("store.sync", json!({})).await;
    let r = w.system("store.prepare", json!({"app_id": DEMO, "source_url": url})).await["result"].clone();
    assert_eq!((&r["installed"], version(&w).as_str()), (&json!(true), "1.1.0"), "{r}");
    assert!(waiting(&w).await.is_empty());
    ask("1.4.0").await;
    w.system("app.uninstall", json!({"app_id": DEMO})).await;
    assert!(waiting(&w).await.is_empty());
    nothing_is_left(&w).await;
}

/// The installer clears the programs away when EvuiOS is removed, and leaves the rest for another day.
#[tokio::test(flavor = "multi_thread")]
async fn apps_whose_files_are_gone_come_back_from_where_they_were() {
    let w = World::new("cleared").await;
    let m = manifest(DEMO, "1.0.0", "allowed", &["location"]);
    let url = shop(&w.root, 1, &[(&m, &package(&m, &[PAGE]), 1)]);
    w.system("store.add_source", json!({"url": url})).await;
    let r = w.system("store.prepare", json!({"app_id": DEMO, "source_url": url})).await["result"]["id"].clone();
    assert_eq!(w.system("store.install", json!({"id": r})).await["ok"], true);
    w.agree(DEMO, "location", "always").await;
    // One that nobody has but the owner.
    let alone = "community.alone";
    let from_a_file = package(&manifest(alone, "1.0.0", "allowed", &[]), &[PAGE]);
    assert_eq!(w.install(&from_a_file, 2).await["ok"], true);

    std::fs::remove_dir_all(w.root.join("apps")).unwrap();
    let w = w.next().await;
    w.until("it to come back", |w| w.core.apps.is_here(DEMO)).await;
    w.open(DEMO).await;
    assert_eq!(w.core.grant(DEMO, evpkg_spec::Cap::Location), evpkg_spec::Grant::Always);
    let r = w.get("127.0.0.1", &format!("/open/{alone}")).await;
    assert!(r.status == 503 && r.text().contains("再装一次"), "{}", r.text());
    assert_eq!(w.install(&from_a_file, 2).await["ok"], true);
    assert_eq!(w.get("127.0.0.1", &format!("/open/{alone}")).await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_on_its_way_can_be_watched_and_stopped() {
    let w = World::new("fetching").await;
    let m = manifest(DEMO, "1.0.0", "allowed", &[]);
    let packed = large(&m, 3 * MB as usize);
    shop(&w.root, 1, &[(&m, &packed, 1)]);
    let url = format!("{}/shop.json", web(&w).await);
    assert_eq!(w.system("store.add_source", json!({"url": url})).await["result"]["count"], 1);
    let page = w.get("127.0.0.1", "/").await.info("__SYS__")["page"].as_str().unwrap().to_owned();
    let mut events = w.events("127.0.0.1", &format!("/api/v2/system/events?page={page}&k={}", w.core.keys.owner)).await;
    let prepare = async || w.system("store.prepare", json!({"app_id": DEMO, "source_url": url})).await;

    let (r, ()) = tokio::join!(prepare(), async {
        let half = json!({"app_id": DEMO, "name": "演示", "have": packed.len() / 2, "all": packed.len()});
        while events.next("install.progress").await != half {}
        assert!(prepare().await["error"]["message"].as_str().unwrap().contains("已经在下载"));
        assert_eq!(on_the_way(&w), 1);
        w.system("store.stop", json!({"app_id": DEMO})).await;
        while events.next("install.progress").await["over"] != true {}
    });
    assert_eq!(r["error"]["message"], "已取消下载");
    nothing_is_left(&w).await;

    // The connection breaks. The rest is all that is missing.
    let r = prepare().await["result"].clone();
    assert_eq!(w.system("store.install", json!({"id": r["id"]})).await["ok"], true, "{r}");
    assert_eq!(version(&w), "1.0.0");
    nothing_is_left(&w).await;
}

/// Only says how much it is going to send.
async fn announce(w: &World, bytes: u64) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", w.port)).await.unwrap();
    let head = format!("POST /api/v2/system/upload HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {bytes}\r\nX-EvuiOS-Owner: {}\r\nExpect: 100-continue\r\n\r\n", w.port, w.core.keys.owner);
    s.write_all(head.as_bytes()).await.unwrap();
    said(&mut s).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_car_without_room_says_so_first() {
    let w = World::new("noroom").await;
    // Six more megabytes, and the rest belongs to the car.
    w.core.usage.pretend(None, Some(Amount { total: 172 * 1024 * MB, free: 1030 * MB }));
    let r = announce(&w, 7 * MB).await;
    assert!(r.starts_with("HTTP/1.1 422") && r.contains("空间不够"), "{r}");
    assert!(announce(&w, 5 * MB).await.starts_with("HTTP/1.1 100"));

    // Small on the way, and large where it goes to.
    let packed = package(&manifest(DEMO, "1.0.0", "allowed", &[]), &[PAGE, ("http/zeros", &vec![0; 8 * MB as usize])]);
    assert!(packed.len() < MB as usize);
    let r = w.upload(&packed, Some(1)).await;
    assert!(r.status == 422 && r.text().contains("空间不够"), "{}", r.text());

    let m = manifest(DEMO, "1.0.0", "allowed", &[]);
    let url = shop(&w.root, 1, &[(&m, &large(&m, 7 * MB as usize), 1)]);
    w.system("store.add_source", json!({"url": url})).await;
    let r = w.system("store.prepare", json!({"app_id": DEMO, "source_url": url})).await;
    assert!(r["error"]["message"].as_str().unwrap().contains("空间不够"), "{r}");
    nothing_is_left(&w).await;
}
