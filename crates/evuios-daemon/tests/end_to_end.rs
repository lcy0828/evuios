//! The promises of the platform, checked through the real port with a pretend car.

mod common;

use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use evuios_daemon::bus::To;
use evuios_daemon::power;
use evuios_daemon::wire::{Ends, Message, accept_key, serve, upgrade};
use common::{DEMO, PAGE, SITE, World, manifest, package, shop, with_program};
use evpkg_spec::{Cap, Grant};
use serde_json::json;

fn demo(version: &str, caps: &[&str]) -> Vec<u8> {
    package(&manifest(DEMO, version, "park_only", caps), &[PAGE])
}

#[tokio::test(flavor = "multi_thread")]
async fn sites_are_separate_and_tokens_belong_to_one_of_them() {
    let w = World::new("sites").await;
    assert_eq!(w.install(&demo("1.0.0", &["vehicle.state"]), 1).await["ok"], true);
    w.install(&package(&manifest("community.other", "1.0.0", "allowed", &[]), &[PAGE]), 2).await;
    let o = w.open(DEMO).await;

    // The app's page: nothing of the owner in it, and only EvuiOS may frame it.
    let page = w.get(SITE, "/").await;
    assert!(!page.text().contains(&w.core.keys.owner));
    assert!(page.head.contains(&format!("frame-ancestors http://127.0.0.1:{0} http://localhost:{0}", w.port)), "{}", page.head);
    // The owner's side does not exist on an app's site, not even with the right key.
    let key = w.core.keys.owner.clone();
    for path in ["/api/v2/system/call", "/api/v2/ext/poll", "/api/v2/privacy/unlock", "/api/v2/privacy/first", "/api/v2/system/upload"] {
        assert_ne!(w.http(SITE, "POST", path, &[("X-EvuiOS-Owner", &key)], b"{}").await.status, 200, "{path}");
    }
    assert!(w.get(SITE, "/settings").await.status == 404 && w.get(SITE, "/evpkg.json").await.status == 404);

    assert_eq!(w.call(SITE, &o.token, "storage.set", json!({"key": "a", "value": 7})).await["ok"], true);
    assert_eq!(w.call(SITE, &o.token, "storage.get", json!({"key": "a"})).await["result"]["value"], 7);
    // The same token somewhere else is worth nothing, and neither is an invented one.
    for (site, token) in [("community--other.localhost", o.token.as_str()), ("127.0.0.1", &o.token), (SITE, "0123"), (SITE, "")] {
        assert_eq!(w.call(site, token, "storage.get", json!({"key": "a"})).await["error"]["code"], "session_expired", "{site}");
    }
    // Another app cannot be vouched for by this shell.
    let other = w.get("community--other.localhost", "/").await.info("__EVUIOS__");
    let bind = w.system("shell.bind", json!({"page": o.shell["page"], "session": other["session"]})).await;
    assert_eq!(bind["result"]["bound"], false);

    // Websites and tunnels do not get in.
    let evil = [("Origin", "https://evil.example"), ("Sec-Fetch-Site", "cross-site")];
    assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/system/call", &evil, b"{}").await.status, 403);
    assert_eq!(w.http("127.0.0.1", "GET", "/", &[("X-Forwarded-For", "1.2.3.4")], b"").await.status, 403);
    assert_eq!(w.http("evil.example", "GET", "/", &[], b"").await.status, 403);
    assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/system/call", &[], b"{}").await.status, 401);
    let pre = w.http("127.0.0.1", "OPTIONS", "/api/v2/system/call", &[("Origin", "null")], b"").await;
    assert!(!pre.head.contains("Owner"), "{}", pre.head);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_app_behind_another_is_only_heard() {
    let w = World::new("desk").await;
    for (app, key) in [("community.front", 1), ("community.radio", 2)] {
        w.install(&package(&manifest(app, "1.0.0", "allowed", &["vin", "media_keys", "body.trunk"]), &[PAGE]), key).await;
    }
    let mut radio = w.open("community.radio").await;
    let site = "community--radio.localhost";
    let page = radio.shell["page"].clone();
    let visible = |on: bool, playing: bool| json!({"page": page, "visible": on, "playing": playing});
    assert_eq!(w.call(site, &radio.token, "media.keys.claim", json!({"active": true})).await["ok"], true);

    // Silent and behind: nothing. Playing and behind: the wheel's keys, and still no questions on top of others.
    w.system("shell.visible", visible(false, false)).await;
    assert_eq!(w.call(site, &radio.token, "media.keys.claim", json!({"active": true})).await["error"]["code"], "permission_denied");
    w.system("shell.visible", visible(false, true)).await;
    assert_eq!(w.call(site, &radio.token, "media.keys.claim", json!({"active": true})).await["ok"], true);
    for (method, p) in [("vehicle.vin.get", json!({})), ("vehicle.body.command", json!({"action": "open_rear_trunk"}))] {
        assert_eq!(w.call(site, &radio.token, method, p).await["error"]["code"], "no_display", "{method}");
    }
    let mut heard = w.events(site, &format!("/api/v2/events?s={}", radio.token)).await;
    w.car(json!({"key": "next"})).await;
    assert_eq!(heard.next("media.key").await["key"], "next");

    // In front again it may ask.
    w.system("shell.visible", visible(true, true)).await;
    let ask = w.call(site, &radio.token, "vehicle.vin.get", json!({}));
    let answer = async {
        let q = radio.events.next("prompt").await;
        assert_eq!(q["page"], page);
        w.system("prompt.answer", json!({"id": q["id"], "value": "while_using"})).await;
    };
    assert_eq!(tokio::join!(ask, answer).0["ok"], true);

    // Closed by the owner: its key is worth nothing any more.
    w.system("shell.close", json!({"page": page})).await;
    assert_eq!(w.call(site, &radio.token, "storage.keys", json!({})).await["error"]["code"], "session_expired");

    // Apps go on a desk that is open, and only there.
    for desk in ["nonsense", page.as_str().unwrap()] {
        assert_eq!(w.system("shell.open", json!({"page": desk, "app_id": "community.front"})).await["ok"], false);
    }
    // Our own pages can be framed by the desk alone.
    for path in ["/ui/home", "/ui/settings"] {
        assert!(w.get("127.0.0.1", path).await.head.contains("frame-ancestors 'self'"), "{path}");
        assert_eq!(w.get(site, path).await.status, 404, "{path}");
    }
    assert!(w.get("127.0.0.1", "/").await.head.contains("frame-ancestors 'none'"));
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_and_dangerous_actions_are_decided_on_the_screen() {
    let w = World::new("ask").await;
    w.install(&demo("1.0.0", &["vehicle.state", "vin", "body.trunk", "body.windows"]), 1).await;
    let mut o = w.open(DEMO).await;

    assert_eq!(w.call(SITE, &o.token, "vehicle.state.get", json!({})).await["result"]["gear"]["value"], "park");
    assert_eq!(w.call(SITE, &o.token, "vehicle.location.get", json!({})).await["error"]["code"], "not_declared");

    let vin = async { w.call(SITE, &o.token, "vehicle.vin.get", json!({})).await };
    let choose = async {
        let p = o.events.next("prompt").await;
        assert_eq!(p["app_id"], DEMO);
        assert_eq!(w.system("prompt.answer", json!({"id": p["id"], "value": "run"})).await["result"]["taken"], false, "not one of the choices");
        w.system("prompt.answer", json!({"id": p["id"], "value": "fuzzy"})).await
    };
    let (v, _) = tokio::join!(vin, choose);
    assert_eq!(v["result"]["fuzzy"], true, "{v}");
    assert!(!v.to_string().contains("SIMULATED"));

    // Asked until the owner has settled it, and "only this once" does not.
    let act = async |action: &str| w.call(SITE, &o.token, "vehicle.body.command", json!({"action": action})).await;
    for (answer, expect) in [("every_time", "ok"), ("cancel", "cancelled_by_owner"), ("always", "ok")] {
        let open = act("open_rear_trunk");
        let choose = async {
            let p = o.events.next("prompt").await;
            assert!(p["title"].as_str().unwrap().contains("打开后备箱"), "{p}");
            w.system("prompt.answer", json!({"id": p["id"], "value": answer})).await
        };
        let (r, _) = tokio::join!(open, choose);
        if expect == "ok" { assert_eq!(r["ok"], true, "{r}") } else { assert_eq!(r["error"]["code"], expect, "{r}") }
    }
    assert_eq!(act("open_rear_trunk").await["ok"], true, "nobody answers a question here");
    assert_eq!(w.car_view().await["log"].as_array().unwrap().len(), 3);

    // What the car itself does not do on the road is refused there. Windows are not among it.
    w.car(json!({"gear": "drive", "speed_kph": 30})).await;
    w.until("driving", |w| !w.core.vehicle.is_parked()).await;
    assert_eq!(act("open_rear_trunk").await["error"]["code"], "not_parked");
    w.system("app.set_grant", json!({"app_id": DEMO, "cap": "body.windows", "grant": "always"})).await;
    assert_eq!(act("close_windows").await["ok"], true);

    // Out of sight, "while using" no longer covers it.
    w.system("app.set_grant", json!({"app_id": DEMO, "cap": "vin", "grant": "while_using"})).await;
    assert_eq!(w.call(SITE, &o.token, "vehicle.vin.get", json!({})).await["ok"], true);
    w.system("shell.visible", json!({"page": o.shell["page"], "visible": false})).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(w.call(SITE, &o.token, "vehicle.vin.get", json!({})).await["ok"], false);
    drop(o);

    // Also what nobody was asked about.
    let log = w.system("audit.list", json!({})).await["result"]["entries"].clone();
    for (what, how) in [("打开后备箱", "confirmed"), ("打开后备箱", "cancelled"), ("打开后备箱", "allowed"), ("关闭全部车窗", "allowed")] {
        assert!(log.as_array().unwrap().iter().any(|e| e["detail"] == what && e["decision"] == how), "{what} {how}: {log}");
    }
}

/// Nobody can say that it still stands, and nobody has said that it drove off.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_car_does_not_count_as_parked_and_goes_on_driving_if_it_did() {
    let w = World::new("silence").await;
    w.install(&demo("1.0.0", &[]), 1).await;
    let mut o = w.open(DEMO).await;
    let c = o.events.next("hello").await["car"].clone();
    assert_eq!((&c["parked"], &c["driving"]), (&json!(true), &json!(false)));
    let mut told = async |gear: serde_json::Value| loop {
        let c = o.events.next("car").await;
        if c["gear"] == gear {
            return (c["parked"] == true, c["driving"] == true);
        }
    };
    w.car(json!({"silent": true})).await;
    let t = Instant::now();
    assert_eq!(told(json!(null)).await, (false, false));
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    w.car(json!({"silent": false, "gear": "drive"})).await;
    assert_eq!(told(json!("drive")).await, (false, true));
    w.car(json!({"silent": true})).await;
    assert_eq!(told(json!(null)).await, (false, true));
}

/// Nobody tells the car that it may sleep when EvuiOS is gone without a word.
#[tokio::test(flavor = "multi_thread")]
async fn the_car_is_only_ever_asked_for_a_little_while() {
    let own = "#!/bin/sh\ncd \"$(dirname \"$0\")\"\necho \"$@\" >>asked\n[ ! -f broken ]\n";
    let w = World::with_tools("lease", &[("usr/local/bin/keep-ice-alive-permissive", own)]).await;
    let asked = |w: &World| std::fs::read_to_string(w.root.join("car/usr/local/bin/asked")).unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();
    let keep = async |w: &World, minutes: u64| w.system("power.keep_awake", json!({"minutes": minutes})).await;
    let later = |w: &World, s: u64| {
        let mut told = w.core.awake.told.lock().unwrap();
        (told.until, told.tried) = (told.until.saturating_sub(s), 0);
    };

    assert_eq!(keep(&w, 7 * 24 * 60).await["ok"], true);
    assert_eq!(asked(&w), ["20 evuios"]);
    power::step(&w.core);
    later(&w, 9 * 60);
    power::step(&w.core);
    later(&w, 2 * 60);
    power::step(&w.core);
    w.until("the second time", |w| asked(w).len() == 2).await;
    // Whoever comes after a crash does not know when that was.
    let w = w.next().await;
    w.until("the third time", |w| asked(w).len() == 3 && w.core.awake.told.lock().unwrap().until > 0).await;

    // One that fails is tried again, for as long as the car stays awake by itself. At most once a minute,
    // so one can look as often as one likes.
    let times = |w: &World, n: usize| {
        power::step(&w.core);
        asked(w).len() == n
    };
    std::fs::write(w.root.join("car/usr/local/bin/broken"), "").unwrap();
    later(&w, 15 * 60);
    w.until("the fourth time", |w| times(w, 4)).await;
    later(&w, 60);
    w.until("the fifth time", |w| times(w, 5)).await;
    assert!(w.core.awake.get().is_some());
    later(&w, 6 * 60);
    let over = |w: &World| {
        power::step(&w.core);
        w.core.awake.get().is_none()
    };
    w.until("the end", over).await;
    w.until("a word about it", |w| w.core.notices.list().iter().any(|n| n.text.contains("没能让车继续保持唤醒"))).await;
    let no = keep(&w, 60).await;
    assert!(no["ok"] == false && no.to_string().contains("车机没有接受") && w.core.awake.get().is_none(), "{no}");

    // The last one is only as long as it has to be, and is not said twice.
    std::fs::remove_file(w.root.join("car/usr/local/bin/broken")).unwrap();
    assert_eq!(keep(&w, 5).await["ok"], true);
    power::step(&w.core);
    w.system("power.end_keep_awake", json!({})).await;
    let asked = asked(&w);
    assert!(asked.iter().filter(|a| *a == "5 evuios").count() == 1 && asked.last().unwrap() == "5 evuios", "{asked:?}");
    for wrong in [json!(10_081), json!(-1), json!(1.5), json!("60")] {
        assert_eq!(w.system("power.keep_awake", json!({"minutes": wrong})).await["ok"], false);
    }
}

/// An app may ask for it as well, and the owner takes it back in the same place.
/// EvuiOS never falls back to PlaidBox's `tesla.toolbox`.
#[tokio::test(flavor = "multi_thread")]
async fn updates_of_the_car_wait_as_long_as_the_owner_wants() {
    let toolbox = "opt/games/usr/appstore/webapps/tesla.toolbox/backend/helper.sh";
    let w = World::with_tools("updates", &[(toolbox, "echo \"$@\" >>\"$(dirname \"$0\")/asked\"\n")]).await;
    w.install(&demo("1.0.0", &["ota_block"]), 1).await;
    w.agree(DEMO, "ota_block", "always").await;
    let o = w.open(DEMO).await;
    let app = async |on: bool| w.call(SITE, &o.token, "system.ota_block.set", json!({"blocked": on})).await;
    let owner = async |on: bool| w.system("ota.hold", json!({"on": on})).await;
    let held = async || w.system("overview", json!({})).await["result"]["updates_held"].clone();
    let is = |on: bool, by: Option<&str>| json!({"on": on, "possible": true, "reason": null, "by": by});
    let in_car = async |value: &str| {
        for _ in 0..500 {
            if w.car_view().await["settings"]["GUI_otaBlocked"] == value {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the car has not been told {value}");
    };
    assert_eq!(held().await, is(false, None));

    assert_eq!(owner(true).await["ok"], true);
    in_car("true").await;
    assert_eq!(held().await, is(true, None));
    assert_eq!(app(true).await["error"]["message"], "车主已经在设置里打开了");
    assert_eq!(app(false).await["ok"], true);
    assert_eq!(held().await, is(true, None), "it is not the app's");
    assert_eq!(owner(false).await["ok"], true);
    in_car("false").await;
    assert_eq!(held().await, is(false, None));

    assert_eq!(app(true).await["ok"], true);
    in_car("true").await;
    assert_eq!(held().await, is(true, Some("演示")));
    assert_eq!(owner(false).await["ok"], true);
    in_car("false").await;
    assert_eq!(held().await, is(false, None));

    // Even if PlaidBox's toolbox happens to exist on disk, EvuiOS never calls it when offline.
    let asked = w.root.join("car").join(toolbox).with_file_name("asked");
    w.car(json!({"connected": false})).await;
    w.until("the plugin to be gone", |w| w.core.unavailable("system.ota_block").is_some()).await;
    let h = held().await;
    assert_eq!(h["possible"], false);
    assert!(h["reason"].as_str().is_some_and(|s| !s.is_empty()), "{h}");
    let denied = owner(true).await;
    assert_eq!(denied["ok"], false, "{denied}");
    assert!(!asked.exists(), "must never invoke tesla.toolbox");
    assert!(w.system("system.snapshot", json!({})).await["result"]["extras"].as_array().unwrap().iter().all(|x| x["key"] != "ota_guard"));
    assert_eq!(w.system("system.restore_car", json!({})).await["ok"], true);
}

/// A car that is kept awake loses charge, and nobody is there to see it.
#[tokio::test(flavor = "multi_thread")]
async fn the_car_is_kept_awake_only_while_the_battery_is_watched() {
    let w = World::dev("awake").await;
    w.install(&demo("1.0.0", &["keep_awake"]), 1).await;
    let mut o = w.open(DEMO).await;
    let lasts = |w: &World| w.core.awake.get().map(|k| (k.until - k.since) / 60);
    let known = |w: &World| power::battery(&w.core).is_some();
    let file = w.root.join("state/keep-awake.json");
    let mut ask = async |minutes: u64| {
        let call = async { w.call(SITE, &o.token, "power.keep_awake", json!({"minutes": minutes})).await };
        let agree = async {
            let p = o.events.next("prompt").await;
            w.system("prompt.answer", json!({"id": p["id"], "value": "every_time"})).await;
            p.to_string()
        };
        let (r, p) = tokio::join!(call, agree);
        assert_eq!(r["ok"], true, "{r}");
        p
    };

    let p = ask(240).await;
    assert!(p.contains("4 小时") && p.contains("20%"), "{p}");
    assert_eq!(lasts(&w), Some(240));
    // After a crash the next one goes on looking after it.
    assert_eq!(power::load(&w.root), w.core.awake.get());

    // Nobody can say how full the battery is: an hour at most, and the owner is told why.
    w.car(json!({"connected": false})).await;
    w.until("silence", |w| !known(w)).await;
    let p = ask(240).await;
    assert!(p.contains("1 小时") && p.contains("读不到电量"), "{p}");
    assert_eq!(lasts(&w), Some(60));
    assert!(ask(30).await.contains("30 分钟"));
    let k = w.core.awake.get().unwrap();
    w.core.awake.set(Some(power::KeepAwake { since: k.since - 3601, until: k.until + 3600, ..k }));
    w.core.runtime.lock().unwrap().battery.0 -= 3601;
    power::step(&w.core);
    assert!(lasts(&w).is_none() && !file.exists());
    assert!(w.core.notices.list()[0].text.contains("读不到电量"));

    // Locked and low: it ends by itself, and there is no point in asking again.
    w.car(json!({"connected": true})).await;
    w.until("the car again", known).await;
    ask(60).await;
    w.car(json!({"battery_soc_percent": 19, "display_on": false})).await;
    w.until("a low battery", |w| power::battery(&w.core) == Some(19)).await;
    power::step(&w.core);
    assert!(lasts(&w).is_none() && w.core.notices.list()[0].text.contains("电量偏低"));
    let no = w.call(SITE, &o.token, "power.keep_awake", json!({"minutes": 60})).await;
    assert!(no["error"]["code"] == "vehicle_rejected" && no.to_string().contains("19%"), "{no}");

    // Whoever stops EvuiOS lets the car sleep; whoever starts it again right away does not.
    w.car(json!({"battery_soc_percent": 72, "display_on": true})).await;
    w.until("a full battery", |w| power::battery(&w.core) == Some(72)).await;
    ask(60).await;
    evuios_daemon::shut_down(&w.core, true).await;
    assert!(file.exists());
    evuios_daemon::shut_down(&w.core, false).await;
    assert!(!file.exists() && lasts(&w).is_none());
}

/// Installing a big package must not hold up the driving lock or anything else.
#[tokio::test(flavor = "multi_thread")]
async fn installing_does_not_hold_up_others() {
    let w = World::new("load").await;
    w.install(&demo("1.0.0", &[]), 1).await;
    let o = w.open(DEMO).await;
    let mut noise = vec![0u8; 12 * 1024 * 1024];
    let mut x = 1u32;
    for b in &mut noise {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *b = (x >> 24) as u8;
    }
    let big = package(&manifest("community.big", "1.0.0", "allowed", &[]), &[PAGE, ("http/a.bin", &noise), ("http/b.bin", &noise)]);
    let install = w.install(&big, 1);
    tokio::pin!(install);
    let mut worst = Duration::ZERO;
    let mut n = 0;
    loop {
        tokio::select! {
            // First, because this test signs the package itself; that is not what is measured.
            biased;
            r = &mut install => { assert_eq!(r["ok"], true, "{r}"); break; }
            () = async {
                let t = Instant::now();
                w.call(SITE, &o.token, "system.info", json!({})).await;
                worst = worst.max(t.elapsed());
                n += 1;
                tokio::time::sleep(Duration::from_millis(2)).await;
            } => {}
        }
    }
    println!("{n} calls while installing {} MB, slowest {worst:?}", big.len() / 1024 / 1024);
    // Unoptimised code beside other tests says little about the car; it only has to keep going.
    let limit = if cfg!(debug_assertions) { 1500 } else { 20 };
    assert!(n > 5 && worst < Duration::from_millis(limit), "{n} calls, slowest {worst:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_rolling_back_and_uninstalling() {
    let key = evpkg_spec::sign_payload_ed25519(&[9; 32], b"").publisher_pubkey_hex;
    let w = World::with("life", |root| std::fs::write(root.join("local-repos/official.pub"), &key).unwrap()).await;
    w.install(&demo("1.0.0", &[]), 1).await;
    let mut o = w.open(DEMO).await;
    let foreign = w.upload(&demo("1.1.0", &[]), Some(2)).await.text();
    assert!(foreign.contains("另一个发布者"), "{foreign}");
    assert_eq!(w.upload(&demo("1.1.0", &[]), None).await.status, 422, "unsigned only in developer mode");
    let review = w.upload(&demo("1.1.0", &["body.locks"]), Some(1)).await.json();
    assert!(review.to_string().contains("车门"), "{review}");
    w.system("store.install", json!({"id": review["result"]["id"]})).await;
    // The old page is told, and its token has ended.
    o.events.next("state.changed").await;
    assert_eq!(w.get(SITE, "/").await.info("__EVUIOS__")["version"], "1.1.0");
    assert_eq!(w.system("app.roll_back", json!({"app_id": DEMO})).await["ok"], true);
    assert_eq!(w.get(SITE, "/").await.info("__EVUIOS__")["version"], "1.0.0");
    assert_eq!(w.system("app.uninstall", json!({"app_id": DEMO})).await["ok"], true);
    assert_eq!(w.get(SITE, "/").await.status, 404);
    assert_eq!(w.call(SITE, &o.token, "system.info", json!({})).await["error"]["code"], "session_expired");

    // Reserved names need the official key. Apart from that an official app is like any other.
    let connect = package(&manifest("evui.connect", "1.0.0", "allowed", &[]), &[PAGE]);
    assert_eq!(w.upload(&connect, Some(1)).await.status, 422);
    assert_eq!(w.install(&connect, 9).await["ok"], true);
    assert_eq!(w.get("evui--connect.localhost", "/").await.status, 200);
    assert_eq!(w.system("app.uninstall", json!({"app_id": "evui.connect"})).await["ok"], true);
    assert_eq!(w.get("evui--connect.localhost", "/").await.status, 404);
}

/// A new version of EvuiOS brings updates, what is new, and what did not work the last time, but
/// not what the owner has removed. What is a part of EvuiOS they cannot remove.
#[tokio::test(flavor = "multi_thread")]
async fn what_comes_with_evuios_stays_away_once_it_was_removed_unless_it_is_a_part_of_it() {
    let release = |root: &std::path::Path, serial: u64, version: &str| {
        let made = ["evui.a-page", "evui.connect", "evui.gone", "evui.late", "evui.offered", "evui.other"].map(|id| {
            let m = manifest(id, version, "allowed", &["root"]);
            let packed = package(&m, &[PAGE]);
            (m, packed)
        });
        shop(root, serial, &made.iter().map(|(m, packed)| (m, packed.as_slice(), 5)).collect::<Vec<_>>());
        let repos = root.join("local-repos");
        for end in ["json", "json.sig.json"] {
            std::fs::rename(repos.join(format!("shop.{end}")), repos.join(format!("repo.{end}"))).unwrap();
        }
        std::fs::write(repos.join("official.pub"), evpkg_spec::sign_payload_ed25519(&[5; 32], b"").publisher_pubkey_hex).unwrap();
        let list = json!({"built_in": ["evui.connect"], "in_settings": ["evui.a-page"], "once": ["evui.gone", "evui.late", "evui.not-in-this-build", "evui.other"]});
        std::fs::write(repos.join("preinstalled.json"), list.to_string()).unwrap();
        repos
    };
    let w = World::with("bundled", |root| std::fs::write(release(root, 1, "1.0.0").join("evui.late-5.evpkg"), "damaged").unwrap()).await;
    let have = |w: &World, id: &str| w.core.apps.get(id).map(|a| a.manifest().version.clone());
    let had = |w: &World| w.core.settings.read(|s| s.bundled.iter().cloned().collect::<Vec<_>>());
    w.until("the last one to be installed", |w| had(w).contains(&"evui.other".to_owned())).await;
    assert_eq!(had(&w), ["evui.gone", "evui.other"], "one that did not work is not done");
    let all = ["evui.a-page", "evui.connect", "evui.gone", "evui.late", "evui.offered", "evui.other"];
    let versions = |w: &World| all.map(|id| have(w, id).unwrap_or_default());
    assert_eq!(versions(&w), ["1.0.0", "1.0.0", "1.0.0", "", "", "1.0.0"]);
    // The owner decides about root like everywhere else, and only has not been asked.
    let may = |w: &World| ["evui.connect", "evui.a-page", "evui.other"].map(|id| w.core.grant(id, Cap::Root));
    assert_eq!(may(&w), [Grant::Always, Grant::Ask, Grant::Ask]);
    w.core.set_grant("evui.connect", Cap::Root, Grant::Ask).unwrap();
    let remove = async |id: &str| w.system("app.uninstall", json!({"app_id": id})).await;
    assert_eq!(remove("evui.gone").await["ok"], true);
    for id in ["evui.connect", "evui.a-page"] {
        let why = remove(id).await["error"]["message"].clone();
        assert!(why.as_str().unwrap().contains("是 EvuiOS 的一部分，不能卸载"), "{why}");
    }
    for (id, may_go) in [("evui.connect", false), ("evui.a-page", false), ("evui.other", true)] {
        assert_eq!(w.system("app.detail", json!({"app_id": id})).await["result"]["removable"], may_go);
    }

    release(&w.root, 2, "1.1.0");
    let w = w.next().await;
    w.until("the update", |w| have(w, "evui.other").as_deref() == Some("1.1.0")).await;
    assert_eq!(versions(&w), ["1.1.0", "1.1.0", "", "1.1.0", "", "1.1.0"]);
    assert_eq!(may(&w)[0], Grant::Ask, "the owner wants to be asked");
    // As if it had been installed before anybody thought of this.
    w.core.grants.change(|g| g.remove("evui.connect")).unwrap();

    // It is still offered to whoever wants it back.
    let from = format!("file://{}", w.root.join("local-repos/repo.json").display());
    let found = w.system("store.prepare", json!({"app_id": "evui.gone", "source_url": from})).await["result"].clone();
    assert_eq!(w.system("store.install", json!({"id": found["id"]})).await["ok"], true, "{found}");
    assert!(w.core.apps.get("evui.gone").unwrap().official);

    // However a part of EvuiOS got lost, the next start brings it back.
    for id in ["evui.connect", "evui.a-page"] {
        w.core.apps.uninstall(id, true, w.core.now()).unwrap();
        assert_eq!(have(&w, id), None);
    }
    let w = w.next().await;
    w.until("the lost parts", |w| have(w, "evui.connect").is_some() && have(w, "evui.a-page").is_some()).await;
    w.until("nobody to be asked", |w| may(w)[0] == Grant::Always).await;
}

/// One tap updates an app. What it asks for besides is asked when it is used, not before.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_is_not_held_up_by_what_is_new_in_it() {
    let w = World::new("newer").await;
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["vehicle.state"]);
    let url = shop(&w.root, 1, &[(&m, &package(&m, &[PAGE]), 1)]);
    assert_eq!(w.system("store.add_source", json!({"url": url})).await["result"]["count"], 1);
    let get = async || w.system("store.prepare", json!({"app_id": DEMO, "source_url": url})).await["result"].clone();

    let first = get().await;
    assert!(first["installed"].is_null() && w.core.apps.get(DEMO).is_none(), "{first}");
    assert_eq!(w.system("store.install", json!({"id": first["id"]})).await["ok"], true);
    let mut o = w.open(DEMO).await;

    (m["version"], m["network"]) = (json!("2.0.0"), json!({"domains": ["api.example.com"]}));
    m["permissions"]["required"] = json!(["vehicle.state", "network", "vin"].map(|c| json!({"cap": c, "reason": "测试"})));
    shop(&w.root, 2, &[(&m, &package(&m, &[PAGE]), 1)]);
    w.system("store.sync", json!({})).await;
    let next = get().await;
    assert_eq!((&next["installed"], &next["replaces"], &next["new_domains"]), (&json!(true), &json!("1.0.0"), &json!(["api.example.com"])), "{next}");
    loop {
        let (name, v) = o.events.any().await;
        assert_ne!(name, "install.review", "nothing for the owner to agree to: {v}");
        if name == "state.changed" && v["app_id"] == DEMO {
            break;
        }
    }
    assert_eq!(w.core.apps.get(DEMO).unwrap().manifest().version, "2.0.0");
    let log = w.system("audit.list", json!({})).await.to_string();
    assert!(log.contains("更新到版本 2.0.0，新增权限：访问网络、车架号，新增网站：api.example.com"), "{log}");

    // Now it uses it, and now the owner is asked.
    let mut o = w.open(DEMO).await;
    let vin = async { w.call(SITE, &o.token, "vehicle.vin.get", json!({})).await };
    let choose = async {
        let p = o.events.next("prompt").await;
        assert_eq!(p["caution"], "车架号可能被发送到：api.example.com", "{p}");
        w.system("prompt.answer", json!({"id": p["id"], "value": "deny"})).await
    };
    assert_eq!(tokio::join!(vin, choose).0["ok"], false);

    // Without a signature nobody knows whose it is, so that is agreed to each time.
    w.system("mode.developer", json!({"on": true})).await;
    w.system("app.uninstall", json!({"app_id": DEMO, "delete_data": true})).await;
    for replaces in [json!(null), json!("2.0.0")] {
        let r = w.upload(&package(&m, &[PAGE]), None).await.json()["result"].clone();
        assert_eq!(r["replaces"], replaces, "{r}");
        assert_eq!(w.system("store.install", json!({"id": r["id"]})).await["ok"], true);
    }
    // Even a program that wants every right comes along. It just does not run before the owner agrees.
    w.system("app.uninstall", json!({"app_id": DEMO, "delete_data": true})).await;
    w.install(&package(&manifest(DEMO, "0.9.0", "allowed", &[]), &[PAGE]), 1).await;
    let with_root = with_program(DEMO, true, "sleep 1000");
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["root"]);
    m["native"] = json!({"service": "native/run.sh", "root": true});
    shop(&w.root, 3, &[(&m, &with_root, 1)]);
    w.system("store.sync", json!({})).await;
    let r = get().await;
    assert_eq!((&r["installed"], &r["high"]), (&json!(true), &json!(true)), "{r}");
    let d = w.system("app.detail", json!({"app_id": DEMO})).await["result"].clone();
    assert_eq!((&d["high"], &d["native"]["running"], &d["native"]["waiting"]), (&json!(true), &json!(false), &json!(true)), "{d}");
}

#[tokio::test(flavor = "multi_thread")]
async fn safe_mode_runs_nothing_but_store_and_settings() {
    let w = World::with("safe", |root| {
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::write(root.join("state/settings.json"), r#"{"unfinished_starts": 5}"#).unwrap();
    })
    .await;
    w.install(&demo("1.0.0", &[]), 1).await;
    assert_eq!(w.get("127.0.0.1", "/open/community.demo").await.status, 503);
    assert_eq!(w.get(SITE, "/").await.status, 503);
    assert!(w.system("overview", json!({})).await["result"]["safe_mode"].is_string());
    assert_eq!(w.system("mode.leave_safe", json!({})).await["ok"], true);
    assert_eq!(w.get(SITE, "/").await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_plugin_stops_alone_and_a_good_one_answers() {
    // Prints its input back as a message to its page, but only for `plugin.message`.
    let good = wat::parse_str(include_str!("echo.wat")).unwrap();
    let bad = wat::parse_str("(module (memory (export \"memory\") 1) (func (export \"evuios_alloc\") (param i32) (result i32) i32.const 0) \
        (func (export \"evuios_handle\") (param i32 i32) unreachable))").unwrap();
    let w = World::new("plugin").await;
    let mut m = manifest(DEMO, "1.0.0", "allowed", &[]);
    m["plugin"] = json!({"module": "plugin/main.wasm", "events": []});
    let r = w.install(&package(&m, &[PAGE, ("plugin/main.wasm", &good)]), 1).await;
    assert_eq!(r["ok"], true, "{r}");
    m["app_id"] = json!("community.crash");
    w.install(&package(&m, &[PAGE, ("plugin/main.wasm", &bad)]), 1).await;

    let o = w.open(DEMO).await;
    let mut ev = w.events(SITE, &format!("/api/v2/events?s={}", o.token)).await;
    assert_eq!(w.call(SITE, &o.token, "plugin.send", json!({"message": {"n": 5}})).await["ok"], true);
    let back = ev.next("plugin.message").await;
    assert!(back.to_string().contains("\"n\":5"), "{back}");
    w.until("the bad plugin to be given up", |w| {
        w.core.plugins.view("community.crash")["running"] == false && w.core.notices.list().iter().any(|n| n.app_id == "community.crash")
    })
    .await;
    assert_eq!(w.call(SITE, &o.token, "plugin.send", json!({"message": {"n": 6}})).await["ok"], true);
    assert!(ev.next("plugin.message").await.to_string().contains("\"n\":6"));
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_run_only_after_the_owner_agreed() {
    let w = World::new("rules").await;
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["notify", "vehicle.state"]);
    m["automations"] = json!([{"id": "park", "title": "停车", "on": {"signal": "vehicle.gear", "becomes": "park"},
        "if": [{"signal": "vehicle.soc", "lt": 30}], "do": [{"call": "notify.show", "params": {"text": "电量不多了"}}], "cooldown_s": 0}]);
    let r = w.install(&package(&m, &[PAGE]), 1).await;
    assert_eq!(r["ok"], true, "{r}");
    let drive_and_park = async |w: &World| {
        w.car(json!({"gear": "drive", "battery_soc_percent": 20})).await;
        w.until("driving", |w| !w.core.vehicle.is_parked()).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        w.car(json!({"gear": "park"})).await;
        w.until("parked", |w| w.core.vehicle.is_parked()).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
    };
    drive_and_park(&w).await;
    assert!(w.core.notices.list().is_empty(), "rules start switched off");
    assert_eq!(w.system("app.set_rule", json!({"app_id": DEMO, "id": "park", "on": true})).await["ok"], true);
    drive_and_park(&w).await;
    assert_eq!(w.core.notices.list().len(), 1, "{}", w.system("app.detail", json!({"app_id": DEMO})).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_cannot_work_is_explained_before_the_owner_is_asked() {
    let w = World::new("mistakes").await;
    w.install(&demo("1.0.0", &["notify", "vehicle.state", "body.trunk"]), 1).await;
    let o = w.open(DEMO).await;
    for (method, params, code, text) in [
        ("vehicle.getState", json!({}), "not_supported", "是不是 vehicle.state.get？"),
        ("storage.set", json!({"key": "a", "val": 1}), "invalid_params", "没有 val，是不是 value？"),
        ("storage.set", json!({"key": 7, "value": 1}), "invalid_params", "key 应为文字"),
        // Nobody answers a question here, so one that is asked would keep this waiting.
        ("vehicle.body.command", json!({"action": "open_trunk"}), "invalid_params", "open_rear_trunk"),
        ("vehicle.body.command", json!({}), "invalid_params", "缺少 action"),
    ] {
        let r = tokio::time::timeout(Duration::from_secs(5), w.call(SITE, &o.token, method, params.clone())).await.expect("answered at once");
        assert_eq!(r["error"]["code"], code, "{method} {params}: {r}");
        assert!(r["error"]["message"].as_str().unwrap().contains(text), "{method} {params}: {r}");
    }
    assert_eq!(w.call(SITE, &o.token, "storage.get", json!({"key": "a"})).await["result"]["value"], json!(null), "nothing was written");

    // A rule runs when nobody is looking, so it is refused while somebody still is.
    let rule = |params| json!({"rule": {"id": "a", "title": "停车", "on": {"signal": "vehicle.gear", "becomes": "park"}, "do": [{"call": "notify.show", "params": params}]}});
    let r = w.call(SITE, &o.token, "automation.put", rule(json!({"txt": "x"}))).await;
    assert!(r["error"]["message"].as_str().unwrap_or_default().contains("没有 txt，是不是 text？"), "{r}");
    assert_eq!(w.call(SITE, &o.token, "automation.put", rule(json!({"text": "x"}))).await["ok"], true);

    // Something extra may be known to a newer EvuiOS: it works, and the developer is told once.
    let said = async |w: &World| w.core.logs.after(DEMO, 0).iter().filter(|l| l.text.contains("没有 forever")).count();
    for _ in 0..3 {
        assert_eq!(w.call(SITE, &o.token, "storage.set", json!({"key": "a", "value": 1, "forever": true})).await["ok"], true);
    }
    assert_eq!(said(&w).await, 1);
    // A new version of the app is a new chance to get it wrong.
    drop(o);
    assert_eq!(w.install(&demo("1.0.1", &["notify", "vehicle.state", "body.trunk"]), 1).await["ok"], true);
    let o = w.open(DEMO).await;
    w.call(SITE, &o.token, "storage.set", json!({"key": "a", "value": 1, "forever": true})).await;
    assert_eq!(said(&w).await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn phones_only_make_suggestions() {
    let w = World::new("phone").await;
    let key = w.core.keys.pocket.clone();
    let h = [("X-EvuiOS-Phone", key.as_str())];
    assert_eq!(w.get("127.0.0.1", &format!("/phone/{key}")).await.status, 200);
    assert_eq!(w.get("127.0.0.1", "/phone/wrong").await.status, 404);
    let send = |kind: &str, v: &str| json!({"kind": kind, "value": v}).to_string();
    for car in ["http://127.0.0.1:4035/", "http://localhost/", "http://192.168.90.100/", "file:///etc/passwd"] {
        assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/phone/send", &h, send("url", car).as_bytes()).await.status, 422, "{car}");
    }
    assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/phone/send", &h, send("url", "http://192.168.1.1/").as_bytes()).await.status, 200, "the router at home");
    assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/phone/send", &[], send("url", "https://example.com/").as_bytes()).await.status, 404);
    assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/phone/send", &h, send("url", "https://example.com/").as_bytes()).await.status, 200);
    assert_eq!(w.system("overview", json!({})).await["result"]["phone_offer"]["value"], "https://example.com/");
    // The key of the phone page is not the owner's.
    assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/system/call", &[("X-EvuiOS-Owner", &key)], b"{}").await.status, 401);
    let r = w.http("127.0.0.1", "POST", "/api/v2/phone/package", &h, &demo("1.0.0", &[])).await;
    assert_eq!(r.status, 422, "{}", r.text());
    assert!(w.core.apps.ids().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_passcode_opens_a_locked_screen_only_from_our_own_page() {
    let w = World::new("lock").await;
    w.system("privacy.configure", json!({"new_passcode": "2468", "policy": "in_car_and_remote"})).await;
    let site = format!("127.0.0.1:{}", w.port);
    let unlock = async |origin: &str, pass: &str| {
        let body = json!({"passcode": pass}).to_string();
        w.http("127.0.0.1", "POST", "/api/v2/privacy/unlock", &[("Origin", origin), ("Content-Type", "application/json")], body.as_bytes()).await
    };
    let own = format!("http://{site}");
    assert_eq!(unlock(&format!("http://demo--one.localhost:{}", w.port), "2468").await.status, 404);
    assert_eq!(unlock("null", "2468").await.status, 404);
    let wrong = unlock(&own, "1111").await;
    assert!((400..500).contains(&wrong.status) && wrong.status != 404, "{}", wrong.text());
    assert_eq!(unlock(&own, "2468").await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn evuios_replaces_itself_only_with_what_the_official_index_vouches_for() {
    let archive = b"the next version".to_vec();
    let index = |sum: String| {
        json!({"schema": "evuios-repo/v2", "repo_id": "r", "repo_name": "官方", "generated_at": "", "serial": 1, "packages": [],
            "platform": {"version": "99.0.0", "download_url": "https://example.invalid/v99/next.tar.gz", "size_bytes": archive.len(), "sha256_hex": sum}})
        .to_string()
    };
    let w = World::with("update", |root| {
        let repos = root.join("local-repos");
        let signed = |name: &str, seed: u8, text: &str| {
            std::fs::write(repos.join(name), text).unwrap();
            let sig = evpkg_spec::sign_payload_ed25519(&[seed; 32], text.as_bytes());
            std::fs::write(repos.join(format!("{name}.sig.json")), serde_json::to_vec(&sig).unwrap()).unwrap();
            sig.publisher_pubkey_hex
        };
        let good = evpkg_spec::sha256_hex(&archive);
        let official = signed("good.json", 7, &index(good.clone()));
        signed("wrong.json", 7, &index("00".repeat(32)));
        signed("other.json", 8, &index(good));
        std::fs::write(repos.join("official.pub"), official).unwrap();
        std::fs::write(repos.join("next.tar.gz"), &archive).unwrap();
        std::fs::write(root.join("state/x"), "").ok();
    })
    .await;
    let add = |name: &str| format!("file://{}", w.root.join("local-repos").join(name).display());
    let view = || async { w.system("platform.view", json!({})).await["result"].clone() };

    w.system("store.add_source", json!({"url": add("other.json")})).await;
    assert!(view().await["update"].is_null(), "somebody else's signature");
    w.system("store.add_source", json!({"url": add("wrong.json")})).await;
    assert_eq!(view().await["update"]["version"], "99.0.0");
    let refused = |r: serde_json::Value, words: &str| assert!(r["error"]["message"].as_str().is_some_and(|m| m.contains(words)), "{r}");
    refused(w.system("platform.update", json!({})).await, "安装脚本");

    // Stands in for the real installer and notes what it is asked to do.
    std::fs::create_dir_all(w.root.join("scripts")).unwrap();
    let script = "cd \"$EVUIOS_STORE_ROOT\"; mkdir -p .incoming; echo \"$* $(cat .incoming/package 2>/dev/null)\" >>asked";
    std::fs::write(w.root.join("scripts/on_car.sh"), script).unwrap();
    refused(w.system("platform.update", json!({})).await, "校验值不一致");
    w.system("store.remove_source", json!({"url": add("wrong.json")})).await;
    w.system("store.add_source", json!({"url": add("good.json")})).await;
    w.car(json!({"gear": "drive", "speed_kph": 30})).await;
    w.until("the car to drive", |w| !w.core.vehicle.is_parked()).await;
    refused(w.system("platform.update", json!({})).await, "P 挡");
    w.car(json!({"gear": "park", "speed_kph": 0})).await;
    w.until("the car to park", |w| w.core.vehicle.is_parked()).await;
    let r = w.system("platform.update", json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    let asked = || std::fs::read_to_string(w.root.join("asked")).unwrap_or_default();
    w.until("the installer to take over", |_| asked().contains("activate")).await;
    assert_eq!(asked(), format!("preflight \nactivate 1 {} the next version\n", archive.len()));
    refused(w.system("platform.roll_back", json!({})).await, "没有保留");
}

#[test]
fn the_keeper_starts_evuios_again_and_stops_with_it() {
    let root = std::path::PathBuf::from(format!("/tmp/evt-keeper-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    // Somebody asked to leave nothing behind just before the power went.
    for f in ["data/evui.trips@ab/kv.json", "state/settings.json", "bin/version", "erase-everything"] {
        std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        std::fs::write(root.join(f), "{}").unwrap();
    }
    common::on_screen(&root);
    let port = common::free_port();
    let mut keeper = std::process::Command::new(env!("CARGO_BIN_EXE_evuios-daemon"))
        .args(["--role", "keeper", "--bind", &format!("127.0.0.1:{port}"), "--remote", "off", "--store-root"])
        .arg(&root)
        .arg("--run-root")
        .arg(root.join("run"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ask = |request: String| {
        use std::io::{Read, Write};
        let mut answer = String::new();
        if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.write_all(request.as_bytes()).and_then(|()| s.read_to_string(&mut answer));
        }
        answer
    };
    let settings = || ask(format!("GET /settings HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"));
    // It takes the port first of all. Nobody gets an answer before everything is in order.
    let up = |want: bool| {
        let end = Instant::now() + Duration::from_secs(15);
        while settings().is_empty() == want {
            assert!(Instant::now() < end, "waited in vain for up={want}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    up(true);
    assert!(!root.join("data/evui.trips@ab").exists() && root.join("bin/version").exists());
    let child = || common::children(keeper.id());
    let first = child();
    // The same, asked for on the screen: ends in order, starts at once, and remembers nothing.
    std::fs::create_dir_all(root.join("data/evui.trips@ab")).unwrap();
    std::fs::write(root.join("state/audit.json"), "[]").unwrap();
    let page = settings();
    let key = page.split_once("\"owner\":\"").expect("the owner's key").1.split_once('"').unwrap().0;
    let body = r#"{"method":"backup.erase","params":{}}"#;
    let r = ask(format!("POST /api/v2/system/call HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-EvuiOS-Owner: {key}\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
    assert!(r.contains("\"ok\":true"), "{r}");
    let end = Instant::now() + Duration::from_secs(15);
    while child() == first || child().is_empty() {
        assert!(Instant::now() < end, "not started again");
        std::thread::sleep(Duration::from_millis(50));
    }
    up(true);
    assert!(!root.join("data/evui.trips@ab").exists() && !root.join("erase-everything").exists());
    let child = child();
    common::kill(child[0], libc::SIGKILL);
    up(false);
    up(true);
    common::kill(keeper.id() as i32, libc::SIGTERM);
    assert_eq!(keeper.wait().unwrap().code(), Some(0));
    up(false);
    std::fs::remove_dir_all(root).unwrap();
}

/// Handing something over: the owner chooses, only the chosen app gets it, once, and nobody learns
/// what else is installed.
#[tokio::test(flavor = "multi_thread")]
async fn apps_hand_things_over_without_knowing_each_other() {
    let w = World::new("share").await;
    w.install(&demo("1.0.0", &[]), 1).await;
    let accepting = |id: &str, types: serde_json::Value, caps: &[&str]| {
        let mut m = manifest(id, "1.0.0", "allowed", caps);
        m["accepts"] = json!([{"id": "take", "title": "记一笔", "types": types}]);
        package(&m, &[PAGE])
    };
    assert_eq!(w.install(&accepting("community.ledger", json!(["text/csv", "evuios/*"]), &["network"]), 2).await["ok"], true);
    w.install(&accepting("community.album", json!(["image/*"]), &[]), 3).await;
    let ledger = "community--ledger.localhost";
    let mut o = w.open(DEMO).await;
    let send = async |o: &mut common::Open, what: serde_json::Value, answer: &str| {
        let asked = async { w.call(SITE, &o.token, "share.send", what).await };
        let choose = async {
            let p = o.events.next("prompt").await;
            assert_eq!(w.system("prompt.answer", json!({"id": p["id"], "value": answer})).await["result"]["taken"], true, "{p}");
            p
        };
        tokio::join!(asked, choose)
    };
    let file = json!({"path": "周报.csv", "base64": "PHNjcmlwdD4="});
    assert_eq!(w.call(SITE, &o.token, "files.write", file).await["ok"], true);
    let csv = json!({"type": "text/csv", "path": "周报.csv"});

    // Only what fits is offered, with a word about the internet. Saying no looks the same as nobody fitting.
    let (r, p) = send(&mut o, csv.clone(), "cancel").await;
    assert_eq!(r["error"]["code"], "cancelled_by_owner");
    let values: Vec<_> = p["choices"].as_array().unwrap().iter().map(|c| c["value"].as_str().unwrap()).collect();
    assert_eq!(values, ["app community.ledger take", "phone", "cancel"]);
    assert!(p["title"].as_str().unwrap().contains("周报.csv") && p["choices"][0]["note"].as_str().unwrap().contains("联网"), "{p}");
    let (nobody, p) = send(&mut o, json!({"type": "acme/recipe", "data": {"a": 1}}), "cancel").await;
    assert_eq!((&nobody["error"]["code"], p["choices"].as_array().unwrap().len()), (&json!("cancelled_by_owner"), 1));

    let (r, _) = send(&mut o, csv.clone(), "app community.ledger take").await;
    assert_eq!(r["result"], json!({"to": "app"}));
    let next = o.events.next("share.open").await;
    assert_eq!((&next["page"], &next["app_id"]), (&o.shell["page"], &json!("community.ledger")));
    // Neither the sender nor another app can take it.
    assert_eq!(w.call(SITE, &o.token, "share.receive", json!({})).await["result"]["item"], json!(null));
    let album = w.open("community.album").await;
    assert_eq!(w.call("community--album.localhost", &album.token, "share.receive", json!({})).await["result"]["item"], json!(null));

    // Not a page out of sight either: it stays for the one the owner sees.
    let hidden = w.open("community.ledger").await;
    w.system("shell.visible", json!({"page": hidden.shell["page"], "visible": false})).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(w.call(ledger, &hidden.token, "share.receive", json!({})).await["result"]["item"], json!(null));
    let l = w.open("community.ledger").await;
    let got = w.call(ledger, &l.token, "share.receive", json!({})).await["result"]["item"].clone();
    assert_eq!((&got["accept"], &got["type"], &got["from"]["app_id"]), (&json!("take"), &json!("text/csv"), &json!(DEMO)));
    assert_eq!((&got["file"]["name"], &got["file"]["size"]), (&json!("周报.csv"), &json!(8)));
    let (host, path) = got["file"]["url"].as_str().unwrap().strip_prefix("http://").unwrap().split_once('/').unwrap();
    let body = w.get(host.split(':').next().unwrap(), &format!("/{path}")).await;
    assert_eq!((body.status, body.text().as_str()), (200, "<script>"));
    assert!(body.head.contains("application/octet-stream") && body.head.contains("nosniff"), "{}", body.head);
    assert_eq!(w.call(ledger, &l.token, "share.receive", json!({})).await["result"]["item"], json!(null), "only once");
    w.system("shell.visible", json!({"page": l.shell["page"], "visible": false})).await;
    assert_eq!(w.get(host.split(':').next().unwrap(), &format!("/{path}")).await.status, 200, "the page is still there, behind another");
    w.system("shell.close", json!({"page": l.shell["page"]})).await;
    assert_ne!(w.get(host.split(':').next().unwrap(), &format!("/{path}")).await.status, 200, "gone with the page");

    let place = json!({"name": "营地", "latitude": 30.2, "longitude": 120.0});
    let (r, p) = send(&mut o, json!({"type": "evuios/place", "title": "去\n这里", "data": place}), "app community.ledger take").await;
    assert!(r["ok"] == true && p["title"].as_str().unwrap().contains("去这里"), "{p}");
    let l = w.open("community.ledger").await;
    assert_eq!(w.call(ledger, &l.token, "share.receive", json!({})).await["result"]["item"]["data"], place);

    let (r, _) = send(&mut o, csv, "phone").await;
    assert_eq!(r["result"]["to"], "phone");
    let link = o.events.next("share.link").await;
    assert_eq!(w.get("127.0.0.1", link["href"].as_str().unwrap()).await.status, 200);

    for bad in [
        json!({"type": "csv", "data": "a"}),
        json!({"type": "text/csv", "path": "../../state/settings.json"}),
        json!({"type": "text/csv", "path": "没有.csv"}),
        json!({"type": "text/csv", "path": "周报.csv", "data": "a"}),
        json!({"type": "evuios/link", "data": {"url": "javascript:alert(1)"}}),
        json!({"type": "text/plain", "data": "a".repeat(evpkg_spec::share::MAX_DATA_BYTES)}),
    ] {
        let r = tokio::time::timeout(Duration::from_secs(5), w.call(SITE, &o.token, "share.send", bad.clone())).await;
        assert_eq!(r.expect("refused without asking")["ok"], false, "{:.200}", bad.to_string());
    }
    let log = w.system("audit.list", json!({})).await.to_string();
    assert!(log.contains("把“周报.csv”交给“演示”") && log.contains("shared"), "{log}");
}

/// An app needs a place and a picture. Where they come from is the owner's choice.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_asks_for_one_thing_and_gets_only_that() {
    let w = World::new("want").await;
    w.install(&demo("1.0.0", &["network"]), 1).await;
    for (id, types, key) in [("community.map", json!(["evuios/place"]), 2), ("community.album", json!(["image/png"]), 3)] {
        let mut m = manifest(id, "1.0.0", "allowed", &[]);
        m["gives"] = json!([{"id": "pick", "title": "选一个", "types": types}]);
        assert_eq!(w.install(&package(&m, &[PAGE]), key).await["ok"], true);
    }
    let map = "community--map.localhost";
    let mut o = w.open(DEMO).await;
    let ask = async |o: &mut common::Open, types: serde_json::Value, answer: &str| {
        let asked = async { w.call(SITE, &o.token, "share.ask", json!({"types": types, "title": "收货地点"})).await };
        let choose = async {
            let p = o.events.next("prompt").await;
            assert_eq!(w.system("prompt.answer", json!({"id": p["id"], "value": answer})).await["result"]["taken"], true, "{p}");
            p
        };
        tokio::join!(asked, choose)
    };
    let values = |p: &serde_json::Value| p["choices"].as_array().unwrap().iter().map(|c| c["value"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let wait = async |o: &common::Open, id: &serde_json::Value| w.call(SITE, &o.token, "share.wait", json!({"ask": id})).await["result"].clone();

    // The owner is told who asks, where it may end up, and what fits.
    let (r, p) = ask(&mut o, json!(["evuios/place"]), "cancel").await;
    assert_eq!(r["error"]["code"], "cancelled_by_owner");
    assert_eq!(values(&p), ["app community.map pick", "car", "cancel"]);
    assert!(p["title"].as_str().unwrap().contains("收货地点") && p["caution"].as_str().unwrap().contains("example.com"), "{p}");

    // From another app, which sees the question and nothing else.
    let (r, _) = ask(&mut o, json!(["evuios/place"]), "app community.map pick").await;
    let id = r["result"]["ask"].clone();
    let open = o.events.next("share.open").await;
    assert_eq!((&open["app_id"], &open["ask"], &open["page"]), (&json!("community.map"), &id, &o.shell["page"]));
    let album = w.open("community.album").await;
    assert_eq!(w.call("community--album.localhost", &album.token, "share.request", json!({})).await["result"]["request"], json!(null));
    let place = json!({"name": "营地", "latitude": 30.2, "longitude": 120.0});
    let good = json!({"request": id, "type": "evuios/place", "title": "营地", "data": place});
    assert_eq!(w.call("community--album.localhost", &album.token, "share.answer", good.clone()).await["ok"], false, "not the one that was picked");
    let m = w.open("community.map").await;
    let q = w.call(map, &m.token, "share.request", json!({})).await["result"]["request"].clone();
    assert_eq!((&q["id"], &q["give"], &q["types"], &q["from"]["name"]), (&id, &json!("pick"), &json!(["evuios/place"]), &json!("演示")));
    for bad in [json!({"request": id, "type": "text/plain", "data": "x"}), json!({"request": id, "type": "evuios/place", "data": {"name": "x"}}), json!({"request": id, "type": 5})] {
        assert_eq!(w.call(map, &m.token, "share.answer", bad.clone()).await["ok"], false, "{bad}");
    }
    let (got, sent) = tokio::join!(wait(&o, &id), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        w.call(map, &m.token, "share.answer", good.clone()).await
    });
    assert_eq!(sent["ok"], true, "{sent}");
    assert_eq!((&got["item"]["data"], &got["item"]["from"]["app_id"]), (&place, &json!("community.map")));
    assert_eq!(o.events.next("share.back").await["ask"], id);
    assert_eq!(wait(&o, &id).await, json!({"done": true, "item": null}), "only once");
    assert_eq!(w.call(map, &m.token, "share.answer", good).await["ok"], false, "answered already");

    // The car's own place, for once, without the permission that would let the app follow the car.
    let (r, _) = ask(&mut o, json!(["evuios/place"]), "car").await;
    assert_eq!(wait(&o, &r["result"]["ask"]).await["item"]["data"]["latitude"], 31.230416);
    assert_eq!(w.call(SITE, &o.token, "vehicle.location.get", json!({})).await["error"]["code"], "not_declared");

    // Going back is an answer too, whoever does it.
    let (r, _) = ask(&mut o, json!(["evuios/place"]), "app community.map pick").await;
    let id = &r["result"]["ask"];
    let (got, _) = tokio::join!(wait(&o, id), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        w.system("share.cancel", json!({"ask": id})).await
    });
    assert_eq!(got, json!({"done": true, "item": null}));

    // From the phone: a picture through a link that works once, and only for a picture.
    let (r, p) = ask(&mut o, json!(["image/*"]), "phone").await;
    assert_eq!(values(&p), ["app community.album pick", "phone", "cancel"]);
    let link = o.events.next("share.phone").await["url"].as_str().unwrap().to_owned();
    let path = &link[link.find("/phone/ask/").unwrap()..];
    let page = w.get("127.0.0.1", path).await;
    assert!(page.status == 200 && page.text().contains("收货地点") && !page.text().contains(&w.core.keys.owner));
    let post = async |kind: &str, name: &str, body: &[u8]| w.http("127.0.0.1", "POST", path, &[("Content-Type", kind), ("X-EvuiOS-Name", name)], body).await.status;
    assert_eq!(post("text/html", "a.html", b"<script>").await, 422);
    assert_eq!(post("image/jpeg", "a.jpg", b"").await, 422);
    assert_eq!(w.http("127.0.0.1", "POST", path, &[], b"hello").await.status, 422);
    // The answer gets lost on the way to the phone; sending it again neither fails nor adds a second one.
    let once = [("Content-Type", "image/jpeg"), ("X-EvuiOS-Name", "..%2F..%2F%E7%8C%AB.jpg"), ("X-EvuiOS-Once", "0123456789abcdef.1")];
    for _ in 0..2 {
        assert_eq!(w.http("127.0.0.1", "POST", path, &once, b"JPEG").await.status, 200);
    }
    assert_eq!((post("image/jpeg", "b.jpg", b"JPEG").await, w.get("127.0.0.1", path).await.status), (404, 404), "used up");
    let item = wait(&o, &r["result"]["ask"]).await["item"].clone();
    assert_eq!((&item["type"], &item["file"]["name"], &item["from"]), (&json!("image/jpeg"), &json!("猫.jpg"), &json!({"name": "手机"})));
    let (host, file) = item["file"]["url"].as_str().unwrap().strip_prefix("http://").unwrap().split_once('/').unwrap();
    assert_eq!(w.get(host.split(':').next().unwrap(), &format!("/{file}")).await.text(), "JPEG");

    // Or a web address.
    let (r, _) = ask(&mut o, json!(["evuios/link"]), "phone").await;
    let link = o.events.next("share.phone").await["url"].as_str().unwrap().to_owned();
    let path = &link[link.find("/phone/ask/").unwrap()..];
    assert_eq!(w.http("127.0.0.1", "POST", path, &[], b"http://192.168.90.100/").await.status, 422);
    assert_eq!(w.http("127.0.0.1", "POST", path, &[], b"https://example.com/a").await.status, 200);
    assert_eq!(wait(&o, &r["result"]["ask"]).await["item"]["data"]["url"], "https://example.com/a");

    // From behind another app nothing can be asked for.
    w.system("shell.visible", json!({"page": o.shell["page"], "visible": false})).await;
    let r = w.call(SITE, &o.token, "share.ask", json!({"types": ["image/*"], "title": "图"})).await;
    assert_eq!(r["error"]["code"], "no_display");
}

/// A door opener and a tyre sensor nobody at EvuiOS has heard of, used by another app and by a rule.
#[tokio::test(flavor = "multi_thread")]
async fn apps_offer_values_and_actions_to_others() {
    let w = World::new("provide").await;
    let door = "community--door.localhost";
    let mut m = manifest("community.door", "1.0.0", "allowed", &[]);
    m["name"] = json!("车库");
    m["provides"] = json!({
        "signals": [{"id": "open", "title": "车库门", "type": "bool", "on": "开着", "off": "关着"}, {"id": "wind", "title": "风速", "type": "number", "unit": "米每秒", "min": 0, "max": 60}],
        "actions": [{"id": "lift", "title": "打开车库门", "park_only": true},
            {"id": "lamp", "title": "调灯", "input": {"type": "number", "unit": "%", "min": 0, "max": 100}, "confirm": false}]});
    assert_eq!(w.install(&package(&m, &[PAGE]), 1).await["ok"], true);
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["signals", "actions", "notify"]);
    m["automations"] = json!([{"id": "wind", "title": "大风", "on": {"signal": "community.door/wind", "rises_above": 10},
        "if": [{"signal": "community.door/open", "eq": true}],
        "do": [{"call": "actions.run", "params": {"action": "community.door/lamp", "value": 30}}, {"call": "notify.show", "params": {"text": "风大"}}]}]);
    let r = w.install(&package(&m, &[PAGE]), 2).await;
    assert_eq!(r["ok"], true, "{r}");
    w.install(&package(&manifest("community.nosy", "1.0.0", "allowed", &[]), &[PAGE]), 3).await;

    let d = w.open("community.door").await;
    let mut asked = w.events(door, &format!("/api/v2/events?s={}", d.token)).await;
    let publish = async |values: serde_json::Value| w.call(door, &d.token, "signals.publish", json!({"values": values})).await;
    assert_eq!(publish(json!({"open": true, "wind": 3})).await["ok"], true);
    for bad in [json!({"wind": "3"}), json!({"wind": 99}), json!({"nope": 1})] {
        assert_eq!(publish(bad.clone()).await["error"]["code"], "invalid_params", "{bad}");
    }

    // Nobody sees it without being allowed to.
    let nosy = w.open("community.nosy").await;
    assert_eq!(w.call("community--nosy.localhost", &nosy.token, "signals.list", json!({})).await["error"]["code"], "not_declared");
    let mut o = w.open(DEMO).await;
    let list = async { w.call(SITE, &o.token, "signals.list", json!({})).await };
    let allow = async {
        let p = o.events.next("prompt").await;
        w.system("prompt.answer", json!({"id": p["id"], "value": "while_using"})).await
    };
    let (r, _) = tokio::join!(list, allow);
    let app = &r["result"]["apps"][0];
    assert_eq!((&app["app_id"], &app["signals"][1]["name"], &app["signals"][1]["value"]), (&json!("community.door"), &json!("community.door/wind"), &json!(3)), "{r}");
    assert_eq!(app["signals"][0]["on"], "开着");
    let helping = async || w.call(SITE, &o.token, "actions.list", json!({})).await["result"]["apps"].clone();
    let there = helping().await;
    assert_eq!((&there[0]["app_id"], &there[0]["grant"], &there[0]["actions"][0]["confirm"]), (&json!("community.door"), &json!("ask"), &json!(true)), "{there}");
    assert_eq!((&there[0]["actions"][1]["name"], &there[0]["service"], &there[1]), (&json!("community.door/lamp"), &json!(null), &json!(null)), "{there}");
    let mut told = w.events(SITE, &format!("/api/v2/events?s={}", o.token)).await;
    publish(json!({"wind": 4})).await;
    assert_eq!(told.next("signals.changed").await["values"], json!({"community.door/wind": 4}));

    // The door: asked, carried over, answered. Refusals of the other app are passed on in words.
    let lift = json!({"action": "community.door/lift"});
    for (say, ok, code) in [("every_time", true, json!(null)), ("always", false, json!("app_failed"))] {
        let run = async { w.call(SITE, &o.token, "actions.run", lift.clone()).await };
        let rest = async {
            let p = o.events.next("prompt").await;
            assert_eq!(p["title"], "“演示”想要让“车库”打开车库门");
            w.system("prompt.answer", json!({"id": p["id"], "value": say})).await;
            let a = asked.next("actions.run").await;
            assert_eq!((&a["action"], &a["from"]), (&json!("lift"), &json!(DEMO)));
            let answer = json!({"run": a["run"], "ok": ok, "message": "门被挡住了"});
            assert_eq!(w.call(SITE, &o.token, "actions.answer", answer.clone()).await["ok"], false, "only the one who was asked");
            assert_eq!(w.call(door, &d.token, "actions.answer", answer).await["ok"], true);
        };
        let (r, ()) = tokio::join!(run, rest);
        assert_eq!(r["error"]["code"], code, "{r}");
        assert!(ok || r["error"]["message"].as_str().unwrap().contains("门被挡住了"));
    }
    let lamp = |more: serde_json::Value| {
        let mut p = json!({"action": "community.door/lamp"});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    };
    for (bad, code) in [(lamp(json!({"value": 101})), "invalid_params"), (lamp(json!({})), "invalid_params"), (lamp(json!({"value": 5, "timeout_s": 0})), "invalid_params"), (json!({"action": "community.gone/x"}), "not_supported")] {
        assert_eq!(w.call(SITE, &o.token, "actions.run", bad).await["error"]["code"], code);
    }
    // Whoever asks says how long it may take, and the other app hears it.
    assert_eq!(w.call(SITE, &o.token, "actions.run", lamp(json!({"value": 5, "timeout_s": 1}))).await["error"]["code"], "timeout");
    let a = asked.next("actions.run").await;
    assert_eq!((&a["value"], &a["answer_within_s"]), (&json!(5), &json!(1)));
    assert_eq!(w.call(door, &d.token, "actions.answer", json!({"run": a["run"], "ok": true})).await["ok"], false, "too late");
    w.car(json!({"gear": "drive", "speed_kph": 30})).await;
    w.until("driving", |w| !w.core.vehicle.is_parked()).await;
    assert_eq!(w.call(SITE, &o.token, "actions.run", lift.clone()).await["error"]["code"], "not_parked");

    // A rule uses the same, in the owner's words, once it is switched on.
    let detail = w.system("app.detail", json!({"app_id": DEMO})).await;
    assert_eq!(detail["result"]["rules"][0]["text"], "当“车库”的风速升到 10 米每秒以上时\n如果“车库”的车库门为开着\n就让“车库”调灯：30%，再提醒“风大”");
    assert_eq!(w.system("app.set_rule", json!({"app_id": DEMO, "id": "wind", "on": true})).await["ok"], true);
    publish(json!({"wind": 12})).await;
    let a = asked.next("actions.run").await;
    assert_eq!((&a["action"], &a["value"]), (&json!("lamp"), &json!(30)));
    w.call(door, &d.token, "actions.answer", json!({"run": a["run"], "ok": true})).await;
    w.until("the reminder", |w| w.core.notices.list().iter().any(|n| n.text == "风大")).await;

    // Old values are not values, and an app that is gone says nothing.
    w.call(door, &d.token, "signals.publish", json!({"values": {"open": true}, "ttl_s": 1})).await;
    assert_eq!(w.core.provided.value("community.door/open"), true);
    w.until("the value to run out", |w| w.core.provided.value("community.door/open").is_null()).await;
    assert_eq!(w.system("app.detail", json!({"app_id": "community.door"})).await["result"]["provides"]["signals"][0]["text"], "未知");
    w.system("app.uninstall", json!({"app_id": "community.door"})).await;
    assert!(w.core.provided.value("community.door/wind").is_null());
    assert_eq!(w.call(SITE, &o.token, "actions.run", lift).await["error"]["code"], "not_supported");
}

/// A car update renames signals. New names come on their own, but only from the official index.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_car_understands_is_updated_on_its_own() {
    let table = |version: u32| {
        let mut t = evuios_vehicle::table::builtin().clone();
        t.version = version;
        t.cars[0].firmware.push("2027.1".into());
        t.cars[0].acts.insert("open_frunk".into(), evpkg_spec::Act { write: ["GUI_renamed".into(), "Open".into()], done: None });
        t
    };
    let w = World::with("table", |root| {
        let repos = root.join("local-repos");
        for (name, key, serial, t) in [("other", 2u8, 1, table(9)), ("good", 1, 1, table(5)), ("later", 1, 1, table(6))] {
            let index = json!({"schema": "evuios-repo/v2", "repo_id": name, "repo_name": name, "generated_at": "", "serial": serial, "packages": [], "car_table": t});
            let bytes = index.to_string().into_bytes();
            let sig = evpkg_spec::sign_payload_ed25519(&[key; 32], &bytes);
            if key == 1 {
                std::fs::write(repos.join("official.pub"), &sig.publisher_pubkey_hex).unwrap();
            }
            std::fs::write(repos.join(format!("{name}.json")), bytes).unwrap();
            std::fs::write(repos.join(format!("{name}.json.sig.json")), serde_json::to_vec(&sig).unwrap()).unwrap();
        }
    })
    .await;
    let file = || std::fs::read_to_string(w.root.join("car-table")).unwrap();
    let add = |name: &str| json!({"url": format!("file://{}", w.root.join("local-repos").join(format!("{name}.json")).display())});
    assert_eq!(file(), evuios_vehicle::table::builtin().lines(), "also an older plugin learns what we know");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(w.root.join("car-table")).unwrap().permissions().mode() & 0o777, 0o644, "the car's interface may not be root");

    assert_eq!(w.system("store.add_source", add("other")).await["ok"], true);
    assert_eq!(file(), evuios_vehicle::table::builtin().lines(), "not from anybody else");
    w.system("store.add_source", add("later")).await;
    assert!(file().starts_with("evuios-car-table 1 6\n") && file().contains("firmware 2027.1\n") && file().contains("act open_frunk GUI_renamed Open\n"));
    w.system("store.add_source", add("good")).await;
    assert!(file().starts_with("evuios-car-table 1 6\n"), "the newest one counts");
    w.system("store.remove_source", add("later")).await;
    assert!(file().starts_with("evuios-car-table 1 5\n"));

    // A car without the signal: nobody is asked for something that cannot happen.
    w.install(&demo("1.0.0", &["vehicle.state", "body.trunk", "body.windows"]), 1).await;
    let o = w.open(DEMO).await;
    w.car(json!({"limited": true})).await;
    w.until("the plugin to say so", |w| w.core.vehicle.unavailable("vehicle.body.open_frunk").is_some()).await;
    let r = w.call(SITE, &o.token, "vehicle.body.command", json!({"action": "open_frunk"})).await;
    assert_eq!(r["error"]["code"], "not_supported", "{r}");
    let f = w.call(SITE, &o.token, "system.features", json!({})).await["result"].clone();
    assert_eq!((&f["vehicle.body"]["available"], &f["vehicle.body.close_windows"]["available"]), (&json!(true), &json!(true)));
    assert_eq!(f["vehicle.body.open_frunk"], json!({"available": false, "reason": "signal_missing"}));
    let missing = w.system("platform.view", json!({})).await["result"]["car_table"]["missing_actions"].clone();
    assert!(missing.as_array().unwrap().contains(&json!("打开前备箱")), "{missing}");
}

/// A switch at home: answers with the path it was asked for, and tries to send others elsewhere.
async fn lamp() -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut b = vec![0u8; 4096];
            let n = s.read(&mut b).await.unwrap_or(0);
            let line = String::from_utf8_lossy(&b[..n]).lines().next().unwrap_or_default().to_owned();
            let head = if line.contains("/away") { "302 Found\r\nLocation: http://127.0.0.1:1/" } else { "200 OK" };
            let _ = s.write_all(format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\n\r\n{line}", line.len()).as_bytes()).await;
        }
    });
    port
}

/// The app reaches the one device the owner chose and learns nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_at_home_is_reached_only_after_the_owner_chose_it() {
    let w = World::dev("devices").await;
    let port = lamp().await;
    w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["devices"]), &[PAGE]), 1).await;
    let mut o = w.open(DEMO).await;
    let fetch = async |path: &str| w.call(SITE, &o.token, "devices.fetch", json!({"id": "lamp", "path": path})).await;
    let body = |r: &serde_json::Value| String::from_utf8(B64.decode(r["result"]["body_base64"].as_str().unwrap_or_else(|| panic!("{r}"))).unwrap()).unwrap();
    assert_eq!(fetch("/").await["error"]["code"], "device_not_linked");

    let link = async { w.call(SITE, &o.token, "devices.link", json!({"id": "lamp"})).await };
    let choose = async {
        // Nothing answers there: the owner is told and can correct it.
        for (typed, expect) in [("127.0.0.1:9", ""), ("192.168.90.100", "连不上"), ("a b", "不能连接"), (&*format!("127.0.0.1:{port}/x"), "格式")] {
            let p = o.events.next("prompt").await;
            assert!(p["caution"].as_str().unwrap_or_default().contains(expect) && p["input"]["value"].is_string(), "{p}");
            assert!(p["title"].as_str().unwrap().contains("客厅灯"), "{p}");
            assert_eq!(w.system("prompt.answer", json!({"id": p["id"], "value": "typed"})).await["result"]["taken"], false, "no text");
            assert_eq!(w.system("prompt.answer", json!({"id": p["id"], "value": "typed", "text": typed})).await["result"]["taken"], true);
        }
    };
    let (r, ()) = tokio::join!(link, choose);
    assert_eq!(r["result"], json!({"linked": true}), "{r}");
    let list = w.call(SITE, &o.token, "devices.list", json!({})).await.to_string();
    assert!(list.contains(r#""id":"lamp","linked":true"#) && !list.contains(&port.to_string()), "{list}");

    assert_eq!(body(&fetch("/relay/0?turn=on").await), "GET /relay/0?turn=on HTTP/1.1");
    // Whatever the path looks like, it is a path.
    for path in ["//example.com/", "/@example.com:80/", "/x#y"] {
        assert!(body(&fetch(path).await).starts_with("GET /"), "{path}");
    }
    for path in ["", "@example.com/", ".example.com/", ":1/", "/a\nurl = file:///etc/passwd", "/a b"] {
        assert_eq!(fetch(path).await["error"]["code"], "invalid_params", "{path:?}");
    }
    assert_eq!(fetch("/away").await["result"]["status"], 302, "redirects are for the app to see, not followed");
    let gate = w.call(SITE, &o.token, "devices.fetch", json!({"id": "gate", "path": "/"})).await;
    assert_eq!(gate["error"]["code"], "device_not_linked");
    // The streaming way ends in the same place.
    let ask = B64.encode(json!({"device": "lamp", "url": "/stream", "method": "POST"}).to_string());
    let r = w.http(SITE, "POST", "/api/v2/fetch", &[("X-EvuiOS-Session", &o.token), ("Sec-Fetch-Site", "same-origin"), ("X-EvuiOS-Fetch", &ask)], b"on").await;
    assert!(r.status == 200 && r.text().contains("POST /stream"), "{}", r.text());

    // A permission for websites is not one for devices, however the request is written.
    w.install(&package(&manifest("community.other", "1.0.0", "allowed", &["network"]), &[PAGE]), 2).await;
    let other = w.open("community.other").await;
    let site = "community--other.localhost";
    for (method, p) in [("net.fetch", json!({"id": "lamp", "path": "/"})), ("devices.fetch", json!({"id": "lamp", "path": "/"})), ("net.fetch", json!({"url": format!("http://127.0.0.1:{port}/")}))] {
        assert_eq!(w.call(site, &other.token, method, p.clone()).await["ok"], false, "{method} {p}");
    }
    let r = w.http(site, "POST", "/api/v2/fetch", &[("X-EvuiOS-Session", &other.token), ("Sec-Fetch-Site", "same-origin"), ("X-EvuiOS-Fetch", &ask)], b"").await;
    assert_eq!(r.status, 403, "{}", r.text());

    // The owner sees where it goes, and can end it.
    let d = w.system("app.detail", json!({"app_id": DEMO})).await["result"]["devices"].clone();
    assert_eq!(d[0]["address"], format!("127.0.0.1:{port}"));
    let log = w.system("audit.list", json!({})).await.to_string();
    assert!(log.contains("访问“客厅灯”") && log.contains("连接到 127.0.0.1"), "{log}");
    w.system("app.set_grant", json!({"app_id": DEMO, "cap": "devices", "grant": "deny"})).await;
    assert_eq!(fetch("/").await["error"]["code"], "permission_denied");
    w.system("app.set_grant", json!({"app_id": DEMO, "cap": "devices", "grant": "always"})).await;
    assert_eq!(fetch("/").await["ok"], true);
    assert_eq!(w.system("app.unlink_device", json!({"app_id": DEMO, "id": "lamp"})).await["ok"], true);
    assert_eq!(fetch("/").await["error"]["code"], "device_not_linked");
    let r = w.system("app.link_device", json!({"app_id": DEMO, "id": "lamp", "address": format!("127.0.0.1:{port}")})).await;
    assert_eq!(r["result"]["linked"], true, "{r}");
    w.system("app.uninstall", json!({"app_id": DEMO, "delete_data": true})).await;
    assert!(w.core.devices.links.read(|l| l.is_empty()));
}

/// In the car, neither its own computers nor EvuiOS itself can be passed off as a lamp.
#[tokio::test(flavor = "multi_thread")]
async fn the_car_itself_is_not_a_device() {
    let w = World::new("notdevice").await;
    let port = lamp().await;
    w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["devices"]), &[PAGE]), 1).await;
    for bad in [
        format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}"), format!("[::ffff:127.0.0.1]:{port}"),
        "192.168.90.100".into(), "169.254.1.1".into(), "0.0.0.0".into(), "224.0.0.251".into(), "file:///etc/passwd".into(),
    ] {
        let r = w.system("app.link_device", json!({"app_id": DEMO, "id": "lamp", "address": bad})).await;
        assert_eq!(r["ok"], false, "{bad}: {r}");
    }
    assert!(w.core.devices.links.read(|l| l.is_empty()));
}

/// The car changes from the garage's Wi-Fi to the mobile network just as something is being done.
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_connection_loses_nothing_and_does_nothing_twice() {
    let w = World::new("signal").await;
    w.install(&demo("1.0.0", &["vehicle.state", "body.trunk"]), 1).await;
    let mut o = w.open(DEMO).await;
    let head = [("X-EvuiOS-Session", o.token.as_str()), ("Sec-Fetch-Site", "same-origin")];
    let trunk = |seq: u64| json!({"seq": seq, "method": "vehicle.body.command", "params": {"action": "open_rear_trunk"}}).to_string();
    let count = async || w.car_view().await["log"].as_array().unwrap().len();

    // Gone while the owner is still being asked, and back before the answer.
    let lost = w.begin(SITE, "/api/v2/call", &head, trunk(1).as_bytes()).await;
    let q = o.events.next("prompt").await;
    drop(lost);
    let again = async { w.http(SITE, "POST", "/api/v2/call", &head, trunk(1).as_bytes()).await.json() };
    let choose = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(w.core.prompts.open().len(), 1, "asked once");
        w.system("prompt.answer", json!({"id": q["id"], "value": "always"})).await
    };
    assert_eq!(tokio::join!(again, choose).0["ok"], true);
    // The answer was lost as well.
    assert_eq!(w.http(SITE, "POST", "/api/v2/call", &head, trunk(1).as_bytes()).await.json()["ok"], true);
    assert_eq!(count().await, 1);
    // A number stands for one request, and only within one page.
    let other = json!({"seq": 1, "method": "storage.list", "params": {}}).to_string();
    assert_eq!(w.http(SITE, "POST", "/api/v2/call", &head, other.as_bytes()).await.json()["error"]["code"], "invalid_params");
    let second = w.get(SITE, "/").await.info("__EVUIOS__")["session"].as_str().unwrap().to_owned();
    let own = [("X-EvuiOS-Session", second.as_str()), ("Sec-Fetch-Site", "same-origin")];
    assert_eq!(w.http(SITE, "POST", "/api/v2/call", &own, other.as_bytes()).await.json()["ok"], true);

    // EvuiOS' own pages the same way: the owner taps "delete" once.
    let owner = w.core.keys.owner.clone();
    let page = [("X-EvuiOS-Owner", owner.as_str()), ("X-EvuiOS-Once", "0123456789abcdef.7")];
    let open = json!({"method": "shell.open", "params": {"page": w.get("127.0.0.1", "/").await.info("__SYS__")["page"], "app_id": DEMO}}).to_string();
    let mut answers = Vec::new();
    for _ in 0..2 {
        answers.push(w.http("127.0.0.1", "POST", "/api/v2/system/call", &page, open.as_bytes()).await.text());
    }
    assert!(answers[0] == answers[1] && answers[0].contains("\"ok\":true"), "{answers:?}");

    // Events that came in between are there on return, once.
    let path = format!("/api/v2/events?s={}", o.token);
    let mut e = w.events(SITE, &path).await;
    w.core.bus.send(To::App(DEMO.into()), "plugin.message", json!({"message": 1}));
    assert_eq!(e.next("plugin.message").await["message"], 1);
    let last = e.last.clone();
    drop(e);
    for n in 2..=3 {
        w.core.bus.send(To::App(DEMO.into()), "plugin.message", json!({"message": n}));
    }
    w.core.bus.send(To::App("community.other".into()), "plugin.message", json!({"message": "secret"}));
    // Nobody waits for this one any more.
    w.core.bus.send(To::App(DEMO.into()), "actions.run", json!({"run": "gone", "action": "x", "value": null}));
    w.core.bus.send(To::App(DEMO.into()), "plugin.message", json!({"message": 4}));
    let mut e = w.events_after(SITE, &path, &last).await;
    let mut got = Vec::new();
    while got.last() != Some(&json!(4)) {
        let (name, data) = e.any().await;
        assert_ne!(name, "actions.run");
        if name == "plugin.message" {
            got.push(data["message"].clone());
        }
    }
    assert_eq!(got, [2, 3, 4]);
    // Away for too long: what can be looked up is sent again, and the app is told about the rest.
    let mut e = w.events_after(SITE, &path, "999999").await;
    e.next("settings.changed").await;
    e.next("events.missed").await;
    e.next("vehicle.state.changed").await;
}

/// As soon as a page knows that it is connected, it may set off something and wait to hear of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_hears_everything_from_the_moment_it_is_connected() {
    let w = World::new("gap").await;
    w.install(&demo("1.0.0", &[]), 1).await;
    let o = w.open(DEMO).await;
    let own = format!("/api/v2/events?s={}", o.token);
    let system = format!("/api/v2/system/events?page={}&k={}", w.get("127.0.0.1", "/").await.info("__SYS__")["page"].as_str().unwrap(), w.core.keys.owner);
    for n in 0..300 {
        let mut app = w.events(SITE, &own).await;
        w.core.bus.send(To::App(DEMO.into()), "plugin.message", json!({"message": n}));
        assert_eq!(app.next("plugin.message").await["message"], n);
        let mut page = w.events("127.0.0.1", &system).await;
        w.core.bus.send(To::System, "install.done", json!({"n": n}));
        assert_eq!(page.next("install.done").await["n"], n);
    }
}

/// Coming home: the owner names the place, a rule waits for it, and no app learns where it is.
#[tokio::test(flavor = "multi_thread")]
async fn rules_know_when_the_car_comes_home_and_apps_do_not_know_where_that_is() {
    let w = World::dev("places").await;
    let port = lamp().await;
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["places", "devices", "notify"]);
    let light = |path: &str| json!({"call": "devices.fetch", "params": {"id": "lamp", "path": path, "wait_s": 60}});
    m["automations"] = json!([
        {"id": "arrive", "title": "开灯", "on": {"signal": "place.home", "becomes": true}, "do": [light("/on"), {"call": "notify.show", "params": {"text": "灯开了"}}]},
        {"id": "leave", "title": "关灯", "on": {"signal": "place.home", "becomes": false}, "if": [{"signal": "place.home", "ne": true}], "do": [light("/off")]},
        {"id": "never", "title": "x", "on": {"signal": "place.home", "becomes": false}, "if": [{"signal": "place.work", "ne": true}], "do": [light("/off")]}]);
    // What a rule uses has to be asked for.
    let mut without = m.clone();
    without["permissions"]["required"] = json!([{"cap": "devices", "reason": "x"}, {"cap": "notify", "reason": "x"}]);
    assert!(w.upload(&package(&without, &[PAGE]), Some(1)).await.text().contains("places"));
    without = m.clone();
    without["devices"] = json!([{"id": "gate", "title": "门"}]);
    assert!(w.upload(&package(&without, &[PAGE]), Some(1)).await.text().contains("lamp"));
    w.install(&package(&m, &[PAGE]), 1).await;
    let mut o = w.open(DEMO).await;
    let r = w.system("app.link_device", json!({"app_id": DEMO, "id": "lamp", "address": format!("127.0.0.1:{port}")})).await;
    assert_eq!(r["result"]["linked"], true, "{r}");

    // Only the owner names places, and only where the car is.
    let here = async || {
        let r = w.system("place.list", json!({})).await["result"]["places"].clone();
        r.as_array().unwrap().iter().map(|p| (p["name"].as_str().unwrap().to_owned(), p["here"].clone())).collect::<Vec<_>>()
    };
    assert_eq!(here().await, [("家".into(), json!(null)), ("公司".into(), json!(null))]);
    let rule = w.system("app.detail", json!({"app_id": DEMO})).await["result"]["rules"][0]["text"].to_string();
    assert!(rule.contains("当到家（还没有设置在哪里）时") && rule.contains("“客厅灯”"), "{rule}");
    assert_eq!(w.system("place.save_here", json!({"id": "home"})).await["ok"], true);
    assert_eq!(w.system("place.save_here", json!({"name": "幼儿园"})).await["ok"], true);
    for bad in [json!({"name": "幼儿园"}), json!({"name": " "}), json!({"id": "nope", "name": "x"}), json!({"name": "一二三四五六七八九十一二三"})] {
        assert_eq!(w.system("place.save_here", bad.clone()).await["ok"], false, "{bad}");
    }
    assert_eq!(here().await[0], ("家".into(), json!(true)));

    // Being asked, like for everything private. The answer has no coordinates in it.
    let list = async { w.call(SITE, &o.token, "places.list", json!({})).await };
    let choose = async {
        let p = o.events.next("prompt").await;
        assert!(p["title"].as_str().unwrap().contains("常去的地方"), "{p}");
        w.system("prompt.answer", json!({"id": p["id"], "value": "while_using"})).await
    };
    let (r, _) = tokio::join!(list, choose);
    assert_eq!((&r["result"]["places"][0]["signal"], &r["result"]["places"][0]["here"]), (&json!("place.home"), &json!(true)), "{r}");
    assert!(!r.to_string().contains("31.") && !r.to_string().contains("latitude"), "{r}");

    // A rule that works while the page is closed needs "always" for the lamp, and says so.
    let on = async |id: &str| w.system("app.set_rule", json!({"app_id": DEMO, "id": id, "on": true})).await;
    assert!(on("arrive").await["error"]["message"].as_str().unwrap().contains("你的设备"));
    let enable = async { w.call(SITE, &o.token, "automation.set_enabled", json!({"id": "arrive", "enabled": true})).await };
    let choose = async {
        for value in ["run", "always"] {
            let p = o.events.next("prompt").await;
            assert_eq!(w.system("prompt.answer", json!({"id": p["id"], "value": value})).await["result"]["taken"], true, "{p}");
        }
    };
    assert_eq!(tokio::join!(enable, choose).0["ok"], true);
    for id in ["leave", "never"] {
        assert_eq!(on(id).await["ok"], true);
    }

    // This trip tests GPS hysteresis. A Linux runner can stay on its original
    // network throughout the simulated trip, which also counts as being home.
    let mut places = w.core.places.all();
    for place in &mut places {
        place.network = None;
    }
    w.core.places.bring_back(&w.core, &places).unwrap();

    // Away, to the edge, and home again.
    let runs = async || {
        let h = w.call(SITE, &o.token, "automation.history", json!({})).await["result"]["runs"].clone();
        h.as_array().unwrap().iter().map(|r| format!("{} {}", r["id"].as_str().unwrap(), r["ok"])).collect::<Vec<_>>()
    };
    let go = async |metres: i64| {
        w.car(json!({"lat_e6": 31_230_416 + metres * 9})).await;
        tokio::time::sleep(Duration::from_millis(1800)).await;
    };
    let mut events = w.events(SITE, &format!("/api/v2/events?s={}", o.token)).await;
    assert!(runs().await.is_empty(), "nothing has happened yet");
    go(5000).await;
    assert_eq!(runs().await, ["leave true"], "a place that was never set is neither here nor there");
    let told = events.next("places.changed").await;
    assert!(told["places"][0]["here"] == false && !told.to_string().contains("latitude"), "{told}");
    go(280).await;
    assert_eq!(runs().await.len(), 1, "close is not there");
    go(100).await;
    assert_eq!(runs().await, ["arrive true", "leave true"]);
    go(280).await;
    assert_eq!(runs().await.len(), 2, "still there");

    // No to the permission counts more than the rule.
    w.system("app.set_grant", json!({"app_id": DEMO, "cap": "places", "grant": "deny"})).await;
    go(5000).await;
    assert_eq!(runs().await.len(), 2);

    // It can be given to an app once, by the owner.
    let want = async { w.call(SITE, &o.token, "share.ask", json!({"types": ["evuios/place"], "title": "送到哪里"})).await };
    let choose = async {
        let p = o.events.next("prompt").await;
        let labels: Vec<&str> = p["choices"].as_array().unwrap().iter().map(|c| c["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["车现在的位置", "家", "幼儿园", "取消"]);
        w.system("prompt.answer", json!({"id": p["id"], "value": "place home"})).await
    };
    let ask = tokio::join!(want, choose).0["result"]["ask"].clone();
    let item = w.call(SITE, &o.token, "share.wait", json!({"ask": ask})).await["result"]["item"]["data"].clone();
    assert_eq!((&item["name"], &item["latitude"]), (&json!("家"), &json!(31.230416)));

    assert_eq!(w.system("place.remove", json!({"id": "home"})).await["ok"], true);
    assert_eq!(here().await[0], ("家".into(), json!(null)));
}

/// Rules, decisions and data of one car on another one, through the phone.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_moves_everything_of_the_owner_to_another_car() {
    let demo_app = package(&{
        let mut m = manifest(DEMO, "1.0.0", "park_only", &["vehicle.state", "vin", "notify", "places", "devices", "actions"]);
        m["settings"] = json!([{"control": "toggle", "key": "loud", "title": "大声", "default": false}]);
        m["ui"]["home"] = json!(true);
        m["automations"] = json!([{"id": "arrive", "title": "到家提醒", "on": {"signal": "place.home", "becomes": true}, "do": [{"call": "notify.show", "params": {"text": "到家了"}}]}]);
        m
    }, &[PAGE]);
    let old = World::new("moveold").await;
    old.install(&demo_app, 1).await;
    old.install(&package(&manifest("community.gone", "1.0.0", "allowed", &["vehicle.state"]), &[PAGE]), 3).await;
    old.install(&package(&manifest("community.greedy", "1.0.0", "allowed", &[]), &[PAGE]), 1).await;
    let mut helper = manifest("community.helper", "1.0.0", "allowed", &[]);
    helper["provides"] = json!({"actions": [{"id": "lift", "title": "打开车库门"}]});
    let helper = package(&helper, &[PAGE]);
    old.install(&helper, 3).await;
    let o = old.open(DEMO).await;
    let binary: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    old.call(SITE, &o.token, "storage.set", json!({"key": "trips", "value": [1, 2, 3]})).await;
    for (path, data) in [("日志/a.csv", b"1,2".to_vec()), ("big.bin", binary.clone()), ("cache/tile.png", vec![7; 1000])] {
        assert_eq!(old.call(SITE, &o.token, "files.write", json!({"path": path, "base64": B64.encode(data)})).await["ok"], true);
    }
    old.until("a location", |w| w.core.vehicle.snapshot().location.is_some()).await;
    assert_eq!(old.system("place.save_here", json!({"id": "home"})).await["ok"], true);
    for (m, p) in [("app.set_setting", json!({"app_id": DEMO, "key": "loud", "value": true})), ("app.set_grant", json!({"app_id": DEMO, "cap": "vin", "grant": "always"})),
        ("app.set_grant", json!({"app_id": DEMO, "cap": "places", "grant": "always"})), ("app.set_rule", json!({"app_id": DEMO, "id": "arrive", "on": true})), ("theme.follow", json!({"on": true})), ("home.set", json!({"app_id": DEMO})),
        ("app.set_partner", json!({"app_id": DEMO, "other": "community.helper", "grant": "always"}))] {
        assert_eq!(old.system(m, p).await["ok"], true, "{m}");
    }
    old.core.sources.remember("https://apps.example.invalid/repo.json", "朋友的源", &"ab".repeat(32)).unwrap();

    let made = old.system("backup.make", json!({})).await["result"].clone();
    let (code, href) = (made["code"].as_str().unwrap().to_owned(), made["href"].as_str().unwrap().to_owned());
    let list = old.get("192.168.1.9", &href).await;
    assert_eq!(list.status, 200);
    let file = old.get("192.168.1.9", &format!("{href}/f/0")).await;
    assert_eq!(file.body.len() as u64, made["size"].as_u64().unwrap(), "{}", file.head);
    let seen = String::from_utf8_lossy(&file.body);
    assert!(!seen.contains("trips") && !seen.contains(DEMO), "nothing readable from outside");
    let vin = old.core.vehicle.snapshot().vin.clone().unwrap_or_default();
    drop(old);

    // The new car knows where to get the apps. The same name from another publisher does not count.
    let greedy_m = manifest("community.greedy", "2.0.0", "allowed", &["location"]);
    let greedy = package(&greedy_m, &[PAGE]);
    let false_m = manifest("community.gone", "9.0.0", "allowed", &[]);
    let false_one = package(&false_m, &[PAGE]);
    let looked = evuios_scanner::inspect(demo_app.as_slice(), &std::env::temp_dir(), evuios_scanner::Trust::default(), &mut |_| Ok(())).unwrap();
    let demo_m: serde_json::Value = serde_json::to_value(&looked.manifest).unwrap();
    let new = World::new("movenew").await;
    let url = shop(&new.root, 1, &[(&demo_m, &demo_app, 1), (&greedy_m, &greedy, 1), (&false_m, &false_one, 8)]);
    let r = new.system("store.add_source", json!({"url": url})).await;
    assert_eq!(r["result"]["count"], 3, "{r}");

    let phone = async |path: &str, headers: &[(&str, &str)], body: &[u8]| new.http("192.168.1.9", "POST", path, headers, body).await;
    let link = async || {
        let r = new.system("backup.receive", json!({})).await["result"].clone();
        format!("/phone/restore/{}", r["url"].as_str().unwrap().rsplit_once('/').unwrap().1)
    };
    let first = link().await;
    assert_eq!(new.get("192.168.1.9", &first).await.status, 200);
    let to = link().await;
    assert_eq!(new.get("192.168.1.9", &first).await.status, 404, "only the last one shown works");
    // In pieces, one of them twice, one of them too early.
    let half = file.body.len() / 2;
    for (at, part, have) in [(0, &file.body[..half], half), (0, &file.body[..half], half), (half + 5, &file.body[half..], half), (half, &file.body[half..], file.body.len())] {
        assert_eq!(phone(&to, &[("X-EvuiOS-At", &at.to_string())], part).await.json()["have"], have);
    }
    let r = phone(&to, &[], b"AAAAA-AAAAA-AAAAA-AAAAA").await;
    assert!(r.status == 422 && r.text().contains("恢复码不对"), "{}", r.text());
    let r = phone(&to, &[], code.to_lowercase().as_bytes()).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(phone(&to, &[], code.as_bytes()).await.status, 404, "used up");

    // Nothing has changed yet. The owner reads what is in it, on the car's screen.
    assert!(new.core.places.all().is_empty() && new.core.apps.ids().is_empty());
    let o = new.system("backup.view", json!({})).await["result"]["opened"].clone();
    assert_eq!((&o["places"], &o["rules"], o["apps"].as_array().unwrap().len()), (&json!(["家"]), &json!(1), 4), "{o}");
    assert_eq!(o["always"], json!([{"app": "演示", "title": "常去的地方"}, {"app": "演示", "title": "车架号"}]));
    assert_eq!(o["sources"], json!([{"name": "朋友的源", "url": "https://apps.example.invalid/repo.json"}]));
    assert!(!o.to_string().contains("31.23"), "{o}");
    assert_eq!(new.system("backup.restore", json!({"id": "00"})).await["ok"], false);
    let r = new.system("backup.restore", json!({"id": o["id"]})).await;
    assert_eq!(r["ok"], true, "{r}");

    new.until("the app to come back", |w| w.core.apps.get(DEMO).is_some()).await;
    new.until("its settings", |w| w.core.settings.read(|s| s.rules.get(DEMO).is_some_and(|r| r.enabled.len() == 1))).await;
    let d = new.system("app.detail", json!({"app_id": DEMO})).await["result"].clone();
    assert_eq!((&d["values"]["loud"], &d["rules"][0]["enabled"]), (&json!(true), &json!(true)), "{d}");
    assert_eq!(new.core.grant(DEMO, evpkg_spec::Cap::Vin), evpkg_spec::Grant::Always);
    assert!(new.core.settings.read(|s| s.theme_follows_day_night) && new.core.places.get("home").is_some());
    assert_eq!(new.system("overview", json!({})).await["result"]["home"]["app_id"], DEMO);
    let o = new.open(DEMO).await;
    assert_eq!(new.call(SITE, &o.token, "storage.get", json!({"key": "trips"})).await["result"]["value"], json!([1, 2, 3]));
    let back = new.call(SITE, &o.token, "files.read", json!({"path": "big.bin"})).await;
    assert!(back["result"]["base64"] == B64.encode(&binary));
    assert_eq!(new.call(SITE, &o.token, "files.read", json!({"path": "日志/a.csv"})).await["result"]["base64"], B64.encode("1,2"));
    assert_eq!(new.call(SITE, &o.token, "files.read", json!({"path": "cache/tile.png"})).await["ok"], false);

    // A newer version that wants more comes back as well, and has to ask when it needs it.
    let waiting = async || new.system("backup.view", json!({})).await["result"]["waiting"].as_array().unwrap().iter().map(|w| w["app_id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    // It is there a moment before what belongs to it.
    while waiting().await.len() > 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(new.core.apps.get("community.greedy").unwrap().manifest().version, "2.0.0");
    assert_eq!(new.core.grant("community.greedy", evpkg_spec::Cap::Location), evpkg_spec::Grant::Ask);
    new.system("store.sync", json!({})).await;
    assert_eq!(waiting().await, ["community.gone", "community.helper"]);
    // Who may ask whom for help is part of it, once the other one is there as well.
    let may_ask = async || new.system("app.detail", json!({"app_id": DEMO})).await["result"]["partners"].clone();
    assert_eq!(may_ask().await, json!([]));
    new.install(&helper, 3).await;
    assert_eq!(may_ask().await, json!([{"app_id": "community.helper", "name": "演示", "grant": "always"}]));
    new.install(&package(&manifest("community.gone", "1.0.1", "allowed", &["vehicle.state"]), &[PAGE]), 8).await;
    assert_eq!(waiting().await.len(), 1, "the same name from somebody else gets nothing");
    let left = std::fs::read_dir(new.root.join("backup")).map_or(0, Iterator::count);
    assert_eq!(left, 0, "no copy stays on the car");
    assert!(vin.is_empty() || !std::fs::read_to_string(new.root.join("state/restored.json")).unwrap().contains(&vin));

    // Without the installer there is nobody who would start it again.
    let r = new.system("backup.erase", json!({})).await;
    assert!(r["error"]["message"].as_str().unwrap().contains("安装脚本"), "{r}");
}

/// On the same car: what is there now makes way for what was saved. A program keeps files of its own, and
/// those are of one piece only when it does not write at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_takes_the_place_of_what_is_there_now() {
    const SERVER: &str = "community.server";
    let w = World::new("sameagain").await;
    for id in [DEMO, "community.other"] {
        w.install(&package(&manifest(id, "1.0.0", "allowed", &[]), &[PAGE]), 1).await;
    }
    let script = r#"cd "$HOME"
if ! [ -e db/log ]; then
  mkdir -p db .cache; echo x >.cache/x; ln -s /etc/passwd link; printf '#!/bin/sh\necho hi\n' >tool; chmod +x tool; echo one >db/log
fi
trap 'echo closed >>db/log; exit 0' TERM
echo started >>starts
while :; do sleep 0.05; done"#;
    w.run_as_root(SERVER, script).await;
    let data = |file: &str| w.core.apps.data_dir(SERVER).unwrap().join(file);
    let starts = |n: usize| std::fs::read_to_string(data("starts")).is_ok_and(|s| s.lines().count() == n);
    w.until("the program", |_| starts(1)).await;
    let save = async |v: u32| {
        for id in [DEMO, "community.other"] {
            let o = w.open(id).await;
            let site = format!("{}.localhost", evpkg_spec::host_label(id));
            assert_eq!(w.call(&site, &o.token, "storage.set", json!({"key": "v", "value": v})).await["ok"], true);
        }
    };
    let saved = |id: &str| std::fs::read_to_string(w.core.apps.data_dir(id).unwrap().join("kv.json")).unwrap();
    save(1).await;
    let made = w.system("backup.make", json!({})).await["result"].clone();
    assert_eq!(made["left_out"], json!([]), "{made}");
    w.until("the program to go on", |_| starts(2)).await;

    save(2).await;
    for gone in ["db/log", "tool", ".cache/x", "link"] {
        std::fs::remove_file(data(gone)).unwrap();
    }
    std::fs::write(data("new"), "x").unwrap();
    let restore = async |made: &serde_json::Value| {
        let file = w.get("192.168.1.9", &format!("{}/f/0", made["href"].as_str().unwrap())).await.body;
        let r = w.system("backup.receive", json!({})).await["result"].clone();
        let to = format!("/phone/restore/{}", r["url"].as_str().unwrap().rsplit_once('/').unwrap().1);
        let phone = async |headers: &[(&str, &str)], body: &[u8]| w.http("192.168.1.9", "POST", &to, headers, body).await;
        assert_eq!(phone(&[("X-EvuiOS-At", "0")], &file).await.status, 200);
        assert_eq!(phone(&[], made["code"].as_str().unwrap().as_bytes()).await.status, 200);
        let id = w.system("backup.view", json!({})).await["result"]["opened"]["id"].clone();
        let r = w.system("backup.restore", json!({"id": id})).await;
        assert_eq!(r["ok"], true, "{r}");
    };
    restore(&made).await;

    assert_eq!([DEMO, "community.other"].map(saved), [r#"{"v":1}"#, r#"{"v":1}"#]);
    w.until("the program to be back", |_| starts(2)).await;
    assert_eq!(std::fs::read_to_string(data("db/log")).unwrap(), "one\nclosed\n", "it had finished before its files were copied");
    assert_eq!([".cache/x", "link", "new"].map(|f| data(f).exists()), [false; 3]);
    let tool = std::process::Command::new(data("tool")).output().unwrap();
    assert_eq!(tool.stdout, b"hi\n");

    // What there is too much of does not cost the rest, and the owner gets to know.
    let theirs = |file: &str| w.core.apps.data_dir(DEMO).unwrap().join("files").join(file);
    std::fs::create_dir_all(theirs("maps")).unwrap();
    let large = |at: &std::path::Path, gb: u64| std::fs::File::create(at).unwrap().set_len(gb << 30).unwrap();
    large(&data("films"), 5);
    large(&theirs("maps/world"), 2);
    std::fs::write(theirs("maps/town"), "town").unwrap();
    std::fs::write(theirs("maps/world2.part"), "half").unwrap();
    let made = w.system("backup.make", json!({})).await["result"].clone();
    let out = made["left_out"].as_array().unwrap();
    let of = |own: bool| out.iter().find(|l| l["own"] == own).unwrap_or_else(|| panic!("{made}"));
    assert!(out.len() == 2 && of(true)["bytes"].as_u64().unwrap() > 5 << 30 && made["size"].as_u64().unwrap() < 1 << 20, "{made}");
    assert_eq!((&of(false)["files"], of(false)["bytes"].as_u64().unwrap() >> 30), (&json!(1), 2), "{made}");
    assert!(starts(2), "nothing of it was copied, so it did not have to stop");

    // Coming back to the same car it is not lost either.
    for (at, now) in [(theirs("maps/town"), "changed"), (theirs("new"), "x"), (data("new"), "x")] {
        std::fs::write(at, now).unwrap();
    }
    large(&theirs("since"), 3);
    restore(&made).await;
    let long = |at: std::path::PathBuf| std::fs::metadata(at).map_or(0, |m| m.len() >> 30);
    assert_eq!([long(data("films")), long(theirs("maps/world")), long(theirs("since"))], [5, 2, 3]);
    assert_eq!(std::fs::read_to_string(theirs("maps/town")).unwrap(), "town");
    assert_eq!([theirs("new"), theirs("maps/world2.part")].map(|p| p.exists()), [false; 2]);
    assert!(data("new").exists() && data("db/log").exists(), "nothing of what its program keeps was in there");
    w.until("the program to be back", |_| starts(3)).await;
}

/// Something at home that keeps talking. Every connection and message arrives in `seen`.
async fn talker() -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let (seen, got) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    if s.read_buf(&mut head).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                let head = String::from_utf8(head).unwrap();
                let line = head.lines().next().unwrap().to_owned();
                let Some(key) = head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).filter(|_| !line.contains("/no")) else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
                    return;
                };
                let _ = seen.send(head.clone());
                let chosen = if head.contains("Protocol: other, mqtt") { "Sec-WebSocket-Protocol: mqtt\r\n" } else { "" };
                s.write_all(format!("HTTP/1.1 101 x\r\nSec-WebSocket-Accept: {}\r\n{chosen}\r\n", accept_key(key)).as_bytes()).await.unwrap();
                let (mut r, mut w) = serve(s);
                if line.contains("/plugin") {
                    w.send(&Message::Text("go!!".into())).await.unwrap();
                }
                loop {
                    let m = r.next().await;
                    let _ = seen.send(format!("{m:?}").chars().take(60).collect());
                    let back = match m {
                        Message::Close(..) => return,
                        Message::Text(t) if t == "end" || t == "3" => Message::Close(4001, "够了".into()),
                        m => m,
                    };
                    let _ = w.send(&back).await;
                }
            });
        }
    });
    (port, got)
}

/// The page's end of a connection, and what EvuiOS said about how it went.
async fn dial(w: &World, site: &str, token: &str, to: serde_json::Value, protocols: &[&str]) -> (Ends, Option<String>, serde_json::Value) {
    let line = Box::new(tokio::net::TcpStream::connect(("127.0.0.1", w.port)).await.unwrap());
    let path = format!("/api/v2/connect?s={token}&to={}", B64.encode(to.to_string()).replace('+', "%2B"));
    let wanted: Vec<String> = protocols.iter().map(|p| (*p).to_owned()).collect();
    let (mut ends, chosen) = upgrade(line, &format!("{site}:{}", w.port), &path, &wanted, "Sec-Fetch-Site: same-origin\r\n").await.unwrap();
    let Message::Text(first) = ends.0.next().await else { panic!("the first message says how it went") };
    (ends, chosen, serde_json::from_str(&first).unwrap())
}

/// What an app keeps open ends as soon as it would not be allowed any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_stays_open_only_as_long_as_it_is_allowed() {
    let w = World::dev("live").await;
    let (port, mut seen) = talker().await;
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["devices", "network"]);
    m["devices"][1] = json!({"id": "gate", "title": "消息服务器", "speaks": "tcp", "port": port});
    w.install(&package(&m, &[PAGE]), 1).await;
    let o = w.open(DEMO).await;
    let to = |id: &str, path: &str| json!({"device": id, "url": path, "headers": {"X-Key": "abc", "Upgrade": "h2c", "Sec-WebSocket-Key": "x", "Host": "evil"}});
    let link = async |id: &str, address: String| w.system("app.link_device", json!({"app_id": DEMO, "id": id, "address": address})).await;
    let grant = async |g: &str| w.system("app.set_grant", json!({"app_id": DEMO, "cap": "devices", "grant": g})).await;

    // Refused with a reason the app can use.
    grant("while_using").await;
    let refused = async |to: serde_json::Value| {
        let (mut ends, _, how) = dial(&w, SITE, &o.token, to, &[]).await;
        assert!(matches!(ends.0.next().await, Message::Close(4900 | 4903, why) if !why.is_empty()));
        how["error"]["code"].as_str().unwrap().to_owned()
    };
    assert_eq!(refused(to("lamp", "/")).await, "device_not_linked");
    assert_eq!(link("lamp", format!("127.0.0.1:{port}")).await["result"]["linked"], true);
    for (bad, code) in [
        (to("lamp", "/no"), "network_failed"), (to("lamp", "x"), "invalid_params"), (to("lamp", "/a b"), "invalid_params"),
        (json!({"url": format!("ws://127.0.0.1:{port}/")}), "network_blocked"), (json!({"url": "wss://example.org/"}), "network_blocked"),
        (json!({"url": "wss://a.com@example.com/"}), "network_blocked"), (json!({}), "network_blocked"), (json!([1]), "invalid_params"),
    ] {
        assert_eq!(refused(bad.clone()).await, code, "{bad}");
    }
    // Not a page, not this app's page, not a WebSocket.
    assert_eq!(w.get(SITE, "/api/v2/connect?s=nobody").await.status, 401);
    assert_eq!(w.get(SITE, &format!("/api/v2/connect?s={}", o.token)).await.status, 400);

    let ((mut r, mut s), chosen, how) = dial(&w, SITE, &o.token, to("lamp", "/live?x=1"), &["other", "mqtt"]).await;
    assert_eq!((chosen.as_deref(), &how), (Some("mqtt"), &json!({})));
    let head = seen.recv().await.unwrap();
    assert!(head.starts_with("GET /live?x=1 HTTP/1.1\r\n") && head.contains("X-Key: abc\r\n") && head.contains(&format!("Host: 127.0.0.1:{port}\r\n")), "{head}");
    assert!(!head.contains("evil") && !head.contains("h2c") && !head.contains(&o.token), "{head}");
    for m in [Message::Text("你好".into()), Message::Binary((0..300_000).map(|i| i as u8).collect()), Message::Text(String::new())] {
        s.send(&m).await.unwrap();
        assert_eq!(r.next().await, m);
        seen.recv().await.unwrap();
    }
    // Either side can end it, and the other learns why.
    s.send(&Message::Text("end".into())).await.unwrap();
    assert_eq!(r.next().await, Message::Close(4001, "够了".into()));
    assert_eq!(seen.recv().await.unwrap(), "Text(\"end\")");
    assert!(seen.recv().await.unwrap().starts_with("Close("));
    let ((mut r, mut s), _, _) = dial(&w, SITE, &o.token, to("lamp", "/"), &[]).await;
    seen.recv().await.unwrap();
    s.send(&Message::Close(3001, "bye".into())).await.unwrap();
    assert!(seen.recv().await.unwrap().starts_with("Close(3001, \"bye\""));
    assert_eq!(r.next().await, Message::Close(3001, "bye".into()));

    // Something that does not speak HTTP: only bytes, and the port the app knows.
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let raw = tcp.local_addr().unwrap().port();
    assert_eq!(link("gate", format!("tcp://127.0.0.1:{raw}/")).await["result"]["linked"], true);
    let (hello, _) = tcp.accept().await.unwrap();
    drop(hello);
    assert_eq!(w.call(SITE, &o.token, "devices.fetch", json!({"id": "gate", "path": "/"})).await["error"]["code"], "invalid_params");
    let ((mut r, mut s), _, how) = dial(&w, SITE, &o.token, json!({"device": "gate"}), &[]).await;
    assert_eq!(how, json!({}));
    let (mut far, _) = tcp.accept().await.unwrap();
    s.send(&Message::Binary(vec![0x10, 0, 255])).await.unwrap();
    let mut b = [0u8; 3];
    tokio::io::AsyncReadExt::read_exact(&mut far, &mut b).await.unwrap();
    assert_eq!(b, [0x10, 0, 255]);
    tokio::io::AsyncWriteExt::write_all(&mut far, &[0x20, 2]).await.unwrap();
    assert_eq!(r.next().await, Message::Binary(vec![0x20, 2]));
    drop(far);
    assert_eq!(r.next().await, Message::Close(1000, String::new()));

    // As many as a browser would keep open, and those that are over do not count.
    let mut many = Vec::new();
    for _ in 0..256 {
        let x = dial(&w, SITE, &o.token, to("lamp", "/"), &[]).await;
        assert_eq!(x.2, json!({}));
        many.push(x);
    }
    assert_eq!(refused(to("lamp", "/")).await, "rate_limited");
    drop(many);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Put into the background with "while using", another device chosen, the permission withdrawn.
    let ends_with = async |code: u16, act: &dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = ()>>>| {
        let ((mut r, _s), _, how) = dial(&w, SITE, &o.token, to("lamp", "/"), &[]).await;
        assert_eq!(how, json!({}));
        act().await;
        let m = tokio::time::timeout(Duration::from_secs(12), r.next()).await.expect("ends");
        assert!(matches!(m, Message::Close(c, _) if c == code), "{code}: {m:?}");
    };
    let page = o.shell["page"].clone();
    let core = &w.core;
    let visible = |on: bool| core.sessions.set_visible(page.as_str().unwrap(), on, false);
    ends_with(4901, &|| { visible(false); Box::pin(async {}) }).await;
    visible(true);
    let m = core.apps.manifest(DEMO).unwrap();
    ends_with(4903, &|| { evuios_daemon::devices::unlink(core, &m.app_id, "lamp").unwrap(); Box::pin(async {}) }).await;
    link("lamp", format!("127.0.0.1:{port}")).await;
    ends_with(4903, &|| { core.set_grant(DEMO, evpkg_spec::Cap::Devices, evpkg_spec::Grant::Deny).unwrap(); Box::pin(async {}) }).await;
    assert_eq!(refused(to("lamp", "/")).await, "permission_denied");
}

/// A plugin hears what a device says while nobody is looking.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_keeps_a_connection_and_its_messages_in_order() {
    let w = World::dev("liveplugin").await;
    let (port, mut seen) = talker().await;
    let wasm = wat::parse_str(include_str!("socket.wat")).unwrap();
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["devices"]);
    m["plugin"] = json!({"module": "plugin/main.wasm", "events": []});
    let r = w.install(&package(&m, &[PAGE, ("plugin/main.wasm", &wasm)]), 1).await;
    assert_eq!(r["ok"], true, "{r}");
    w.system("app.link_device", json!({"app_id": DEMO, "id": "lamp", "address": format!("127.0.0.1:{port}")})).await;
    let again = async || {
        evuios_daemon::plugins::stop(&w.core, DEMO).await;
        evuios_daemon::plugins::start(&w.core, DEMO);
    };
    // "While using" is not enough for something nobody is looking at.
    again().await;
    w.until("the plugin to run", |w| w.core.plugins.view(DEMO)["running"] == true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(seen.try_recv().is_err());

    w.system("app.set_grant", json!({"app_id": DEMO, "cap": "devices", "grant": "always"})).await;
    let o = w.open(DEMO).await;
    let mut ev = w.events(SITE, &format!("/api/v2/events?s={}", o.token)).await;
    again().await;
    let mut got = Vec::new();
    while got.len() < 5 {
        got.push(tokio::time::timeout(Duration::from_secs(10), seen.recv()).await.unwrap_or_else(|_| panic!("{got:?}")).unwrap());
    }
    assert!(got[0].starts_with("GET /plugin "), "{got:?}");
    assert_eq!(got[1..4], ["Text(\"1\")", "Text(\"2\")", "Text(\"3\")"]);
    assert_eq!(ev.next("plugin.message").await["message"], "over");
    // Stopping the plugin hangs up.
    again().await;
    while !seen.recv().await.unwrap().starts_with("GET") {}
    evuios_daemon::plugins::stop(&w.core, DEMO).await;
    while !tokio::time::timeout(Duration::from_secs(5), seen.recv()).await.unwrap().unwrap().starts_with("Close") {}
}

/// The start of a big upload whose content never comes. What is answered before it?
async fn announce(w: &World, host: &str, path: &str, headers: &str) -> Option<u16> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", w.port)).await.unwrap();
    let head = format!("POST {path} HTTP/1.1\r\nHost: {host}:{}\r\nContent-Length: 30000000\r\n{headers}\r\n", w.port);
    s.write_all(head.as_bytes()).await.unwrap();
    let mut b = [0u8; 256];
    let n = tokio::time::timeout(Duration::from_millis(700), s.read(&mut b)).await.ok()?.ok()?;
    String::from_utf8_lossy(&b[..n]).split(' ').nth(1)?.parse().ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_without_a_key_can_make_the_car_hold_a_big_upload() {
    let w = World::new("bodies").await;
    w.install(&demo("1.0.0", &[]), 1).await;
    let o = w.open(DEMO).await;
    let (owner, pocket) = (w.core.keys.owner.clone(), w.core.keys.pocket.clone());

    for (host, path, headers, status) in [
        ("192.168.22.1", "/phone/0123456789", String::new(), 404),
        ("192.168.22.1", "/phone/ask/0123456789", String::new(), 404),
        ("192.168.22.1", "/phone/restore/0123456789", String::new(), 404),
        ("192.168.22.1", "/share/0123456789", String::new(), 404),
        ("192.168.22.1", "/api/v2/phone/package", "X-EvuiOS-Phone: 0123\r\n".into(), 404),
        ("127.0.0.1", "/api/v2/system/upload", String::new(), 401),
        ("127.0.0.1", "/api/v2/system/upload", "Via: tunnel\r\n".into(), 403),
        ("127.0.0.1", "/api/v2/privacy/unlock", String::new(), 413),
        ("127.0.0.1", "/api/v2/nothing", String::new(), 404),
        (SITE, "/api/v2/call", "X-EvuiOS-Session: 0123\r\n".into(), 401),
        (SITE, "/api/v2/fetch", String::new(), 401),
    ] {
        assert_eq!(announce(&w, host, path, &headers).await, Some(status), "{path} {headers}");
    }
    // Whoever has the key is listened to.
    for (host, path, headers) in [
        ("127.0.0.1", "/api/v2/system/upload", format!("X-EvuiOS-Owner: {owner}\r\n")),
        ("192.168.22.1", "/api/v2/phone/package", format!("X-EvuiOS-Phone: {pocket}\r\n")),
        (SITE, "/api/v2/call", format!("X-EvuiOS-Session: {}\r\n", o.token)),
    ] {
        assert_eq!(announce(&w, host, path, &headers).await, None, "{path}");
    }
    // Someone who sends everything first still gets to read the answer.
    let big = vec![b'x'; 3_000_000];
    assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/system/upload", &[], &big).await.status, 401);
    let text = "长".repeat(300_000);
    assert_eq!(w.call(SITE, &o.token, "storage.set", json!({"key": "big", "value": text})).await["ok"], true);
}

/// What a page loads by itself comes from sites that can prove who they are, and programs only from
/// those that the developer names.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_loads_by_itself_only_from_where_it_says() {
    let w = World::new("policy").await;
    let policy = async |domains: serde_json::Value, caps: &[&str]| {
        let mut m = manifest(DEMO, "1.0.0", "allowed", caps);
        m["network"] = json!({"domains": domains});
        assert_eq!(w.install(&package(&m, &[PAGE]), 1).await["ok"], true);
        let head = w.get(SITE, "/").await.head;
        let all = head.lines().find_map(|l| l.strip_prefix("Content-Security-Policy: ")).unwrap().to_owned();
        let parts = all.split("; ").map(|d| d.split_once(' ').unwrap());
        parts.map(|(k, v)| (k.to_owned(), v.split(' ').map(str::to_owned).collect::<Vec<_>>())).collect::<std::collections::BTreeMap<_, _>>()
    };
    let has = |list: &[String], what: &str| list.iter().any(|x| x == what);
    let none = policy(json!([]), &[]).await;
    assert!(!none.values().flatten().any(|v| v.starts_with("https:") || v.starts_with("wss:")), "{none:?}");
    let some = policy(json!(["a.example.com", "*.b.example.com"]), &["network"]).await;
    for what in ["default-src", "script-src", "style-src", "form-action"] {
        for site in ["https://a.example.com:*", "https://*.b.example.com:*", "https://b.example.com:*"] {
            assert!(has(&some[what], site), "{what} {site}: {some:?}");
        }
        assert!(!has(&some[what], "https:"), "{some:?}");
    }
    assert!(has(&some["default-src"], "wss://a.example.com:*"));
    let any = policy(json!(["*", "cdn.example.com"]), &["network"]).await;
    assert!(has(&any["default-src"], "https:") && has(&any["default-src"], "wss:") && has(&any["form-action"], "https:"), "{any:?}");
    assert!(!has(&any["script-src"], "https:") && has(&any["script-src"], "https://cdn.example.com:*"), "{any:?}");
    // Without encryption anybody on the way could answer, and a name could lead into the car.
    assert!(!any.values().flatten().any(|v| v.starts_with("http:") && !v.contains(".localhost:") && !v.contains("127.0.0.1:") && !v.contains("//localhost:")), "{any:?}");
}

/// What is at home takes a permission of its own. The car's own computers are never "at home".
#[tokio::test(flavor = "multi_thread")]
async fn what_is_near_is_asked_for_and_the_car_is_never_there() {
    let w = World::new("near").await;
    let with = |caps: &[&str]| {
        let mut m = manifest(DEMO, "1.0.0", "allowed", caps);
        m["network"] = json!({"domains": ["*"]});
        package(&m, &[PAGE])
    };
    w.install(&with(&["network", "network.local"]), 1).await;
    let mut o = w.open(DEMO).await;
    let own = format!("http://{SITE}:{}/", w.port);
    for car in ["http://127.0.0.1:4035/", "http://localhost/", "http://[::1]/", "http://[::ffff:127.0.0.1]/", "http://192.168.90.100/", "http://169.254.1.1/", "http://0.0.0.0/", "http://127.1/", "http://2130706433/", "http://0x7f000001/", "ftp://a.example.com/", &own] {
        for method in ["net.fetch", "net.media_url", "window.open_external"] {
            let r = tokio::time::timeout(Duration::from_secs(2), w.call(SITE, &o.token, method, json!({"url": car}))).await.expect("refused without asking");
            let code = r["error"]["code"].as_str().unwrap_or_default();
            assert!(["network_blocked", "invalid_params"].contains(&code), "{method} {car}: {r}");
        }
    }
    let nas = "http://192.168.1.20:5000/api";
    for (answer, expect) in [("cancel", "cancelled_by_owner"), ("deny", "permission_denied")] {
        let ask = async { w.call(SITE, &o.token, "net.fetch", json!({"url": nas})).await };
        let choose = async {
            let p = o.events.next("prompt").await;
            assert!(p["title"].as_str().unwrap().contains("访问局域网") && p["caution"] == "局域网里的内容可能被发送到：任何网站、局域网里的设备", "{p}");
            w.system("prompt.answer", json!({"id": p["id"], "value": answer})).await
        };
        let r = tokio::join!(ask, choose).0;
        assert_eq!(r["error"]["code"], expect, "{r}");
    }
    for method in ["net.fetch", "net.media_url"] {
        assert_eq!(w.call(SITE, &o.token, method, json!({"url": nas})).await["error"]["code"], "permission_denied", "{method}");
    }
    // An app that does not say so is told, not the owner.
    w.install(&with(&["network"]), 1).await;
    let o = w.open(DEMO).await;
    let r = tokio::time::timeout(Duration::from_secs(2), w.call(SITE, &o.token, "net.fetch", json!({"url": nas}))).await.expect("refused without asking");
    assert_eq!(r["error"]["code"], "not_declared", "{r}");
}

/// A camera at home. Everything it is asked for arrives in `seen`.
async fn gallery() -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let (tell, seen) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut b = vec![0u8; 4096];
            let n = s.read(&mut b).await.unwrap_or(0);
            let asked = String::from_utf8_lossy(&b[..n]).into_owned();
            let path = asked.split(' ').nth(1).unwrap_or_default().split('?').next().unwrap_or_default().to_owned();
            let ok = |kind: &str, body: &str| format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            let answer = match path.as_str() {
                "/cam/a.jpg" if asked.to_ascii_lowercase().contains("range: bytes=2-4") => "HTTP/1.1 206 Partial Content\r\nContent-Type: image/jpeg\r\nContent-Range: bytes 2-4/10\r\nContent-Length: 3\r\n\r\ncde".into(),
                "/cam/a.jpg" => ok("image/jpeg", "abcdefghij"),
                "/cam/list.m3u8" => ok("application/vnd.apple.mpegurl", "#EXTM3U\npart1.ts\n"),
                "/cam/part1.ts" => ok("video/mp2t", "film"),
                "/cam/page.html" => ok("text/html", "<script>parent.location = '/'</script>"),
                "/cam/drawing.svg" => ok("image/svg+xml; charset=utf-8", "<svg onload='x()'/>"),
                "/moved" => "HTTP/1.1 307 x\r\nLocation: cam/a.jpg\r\nContent-Length: 0\r\n\r\n".into(),
                "/away" => "HTTP/1.1 302 x\r\nLocation: http://192.168.90.100/\r\nContent-Length: 0\r\n\r\n".into(),
                _ => "HTTP/1.1 404 x\r\nContent-Length: 0\r\n\r\n".into(),
            };
            let _ = s.write_all(answer.as_bytes()).await;
            let _ = tell.send(asked);
        }
    });
    (port, seen)
}

/// Pictures and films from a device go straight into the page. Whatever else comes from there is not run.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_shows_what_a_device_has_and_runs_none_of_it() {
    let w = World::dev("gallery").await;
    let (port, mut seen) = gallery().await;
    w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["devices"]), &[PAGE]), 1).await;
    let o = w.open(DEMO).await;
    let url = async |path: &str| w.call(SITE, &o.token, "devices.media_url", json!({"id": "lamp", "path": path, "headers": {"Authorization": "Basic eA=="}})).await;
    assert_eq!(url("/cam/a.jpg").await["error"]["code"], "device_not_linked");
    w.system("app.link_device", json!({"app_id": DEMO, "id": "lamp", "address": format!("127.0.0.1:{port}")})).await;
    while seen.try_recv().is_ok() {}
    let place = async |path: &str| common::split(url(path).await["result"]["url"].as_str().unwrap());

    let (host, a) = place("/cam/a.jpg?size=1").await;
    assert!(host.ends_with(&format!(".{SITE}")) && a.ends_with("/cam/a.jpg?size=1"), "{host} {a}");
    let r = w.get(&host, &a).await;
    assert!(r.status == 200 && r.body == b"abcdefghij" && r.head.contains("image/jpeg"), "{}", r.head);
    let asked = seen.recv().await.unwrap().to_ascii_lowercase();
    assert!(asked.starts_with("get /cam/a.jpg?size=1 ") && asked.contains("authorization: basic ea==") && !asked.contains("cookie"), "{asked}");
    let r = w.http(&host, "GET", &a, &[("Range", "bytes=2-4")], b"").await;
    assert!(r.status == 206 && r.body == b"cde" && r.head.to_ascii_lowercase().contains("content-range: bytes 2-4/10"), "{}", r.head);
    let r = w.http(&host, "HEAD", &a, &[], b"").await;
    assert!(r.status == 200 && r.body.is_empty() && r.head.to_ascii_lowercase().contains("content-length: 10"), "{}", r.head);

    // A playlist names its parts relative to itself.
    let (host, list) = place("/cam/list.m3u8").await;
    assert!(w.get(&host, &list).await.head.contains("mpegurl"));
    let part = format!("{}/part1.ts", list.rsplit_once('/').unwrap().0);
    assert_eq!(w.get(&host, &part).await.text(), "film");
    let (host, moved) = place("/moved").await;
    assert_eq!(w.get(&host, &moved).await.text(), "abcdefghij");

    for (path, kind) in [("/cam/page.html", "application/octet-stream"), ("/cam/drawing.svg", "image/svg+xml")] {
        let (host, p) = place(path).await;
        let r = w.get(&host, &p).await;
        assert!(r.status == 200 && r.head.contains(kind) && r.head.contains("Content-Security-Policy: sandbox; default-src 'none'") && r.head.contains("nosniff"), "{path}: {}", r.head);
    }
    let (away_host, away) = place("/away").await;
    let r = w.get(&away_host, &away).await;
    assert!(r.status >= 400 && r.text().contains("network_failed"), "{}", r.text());
    for bad in ["", "cam/a.jpg", "http://example.com/", "/a b", "/a\nb"] {
        assert_eq!(url(bad).await["error"]["code"], "invalid_params", "{bad:?}");
    }

    // The way is open as long as the owner allows it and the page is there.
    w.system("app.set_grant", json!({"app_id": DEMO, "cap": "devices", "grant": "deny"})).await;
    assert_eq!(w.get(&host, &list).await.status, 403);
    w.system("app.set_grant", json!({"app_id": DEMO, "cap": "devices", "grant": "while_using"})).await;
    assert_eq!(w.get(&host, &list).await.status, 200);
    w.system("shell.close", json!({"page": o.shell["page"]})).await;
    assert_eq!(w.get(&host, &list).await.status, 401);
}

/// Whoever gets a picture from a camera is named on every screen, also on one that is opened later.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_films_is_named_on_every_screen() {
    let w = World::dev("filming").await;
    w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["camera.live"]), &[PAGE]), 1).await;
    let grant = async |g: &str| w.system("app.set_grant", json!({"app_id": DEMO, "cap": "camera.live", "grant": g})).await;
    let visible = async |page: &serde_json::Value, on: bool| w.system("shell.visible", json!({"page": page, "visible": on})).await;
    grant("while_using").await;
    let mut o = w.open(DEMO).await;
    let url = async |token: &str| common::split(w.call(SITE, token, "camera.live.open", json!({"camera": "front"})).await["result"]["url"].as_str().unwrap());
    let used = json!({"app_id": DEMO, "name": "演示", "active": true});

    let (host, path) = url(&o.token).await;
    let picture = w.watch(&host, &path).await;
    assert_eq!(o.events.next("camera.in_use").await, used);
    let mut later = w.open(DEMO).await;
    assert_eq!(later.events.next("hello").await["filming"], json!([used]));
    // "While using" ends when it goes behind another.
    visible(&o.shell["page"], false).await;
    assert_eq!(o.events.next("camera.in_use").await["active"], false);
    drop(picture);

    grant("always").await;
    let (host, path) = url(&o.token).await;
    let picture = w.watch(&host, &path).await;
    assert_eq!(o.events.next("camera.in_use").await["active"], true, "also from behind");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    w.system("shell.close", json!({"page": o.shell["page"]})).await;
    assert_eq!(later.events.next("camera.in_use").await["active"], false);
    drop(picture);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_grid_needs_camera_permission_and_stops_when_it_is_revoked() {
    let w = World::dev("camera-grid").await;
    w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["camera.live"]), &[PAGE]), 1).await;
    let grant = async |g: &str| w.system("app.set_grant", json!({"app_id": DEMO, "cap": "camera.live", "grant": g})).await;
    grant("always").await;
    let mut o = w.open(DEMO).await;
    let grid = async |layout: &str| w.call(SITE, &o.token, "camera.live.grid", json!({"layout": layout})).await;
    assert_eq!(grid("octa").await["error"]["code"], "invalid_params");
    let url = grid("six").await;
    assert_eq!(url["result"]["format"], "evuios-grid-v1");
    let (host, path) = common::split(url["result"]["url"].as_str().unwrap());
    let picture = w.watch(&host, &path).await;
    assert_eq!(o.events.next("camera.in_use").await["active"], true);
    grant("deny").await;
    assert_eq!(o.events.next("camera.in_use").await["active"], false);
    drop(picture);
    assert_eq!(w.get(&host, &path).await.status, 403);
    assert_eq!(grid("pillars").await["error"]["code"], "permission_denied");
}

/// P0: OEM hotspot, native OTA cache cleaning, restart guardrails, and launcher reconcile work
/// independently without any PlaidBox toolbox.
#[tokio::test(flavor = "multi_thread")]
async fn p0_independence_hotspot_ota_cache_restart_and_launcher_reconcile() {
    let gdbus_script = r#"
state="$(dirname "$0")/sap_state"
case "$*" in
  *ToggleSap*true*) echo true > "$state"; echo '()' ;;
  *ToggleSap*false*) echo false > "$state"; echo '()' ;;
  *SapEnabled*) if [ "$(cat "$state" 2>/dev/null)" = true ]; then echo '(<true>,)'; else echo '(<false>,)'; fi ;;
esac
"#;
    let pkill_script = "echo \"pkill $*\" >> \"$(dirname \"$0\")/restart.log\"\n";
    let reboot_script = "echo \"reboot\" >> \"$(dirname \"$0\")/restart.log\"\n";
    let w = World::with_tools(
        "p0-indep",
        &[
            ("usr/bin/gdbus", gdbus_script),
            ("usr/bin/pkill", pkill_script),
            ("sbin/reboot", reboot_script),
        ],
    )
    .await;

    // Seed residual OTA cache under system_root without any tesla.toolbox.
    let ota_dir = w.root.join("car/var/spool/ota/downloads");
    std::fs::create_dir_all(&ota_dir).unwrap();
    let pkg = ota_dir.join("stale.tar");
    std::fs::write(&pkg, vec![1u8; 512 * 1024]).unwrap();

    // 1. OEM hotspot is independently available and toggles cleanly via gdbus.
    let snap = w.system("system.snapshot", json!({})).await["result"].clone();
    assert_eq!(snap["oem_hotspot_available"], true);
    assert_eq!(snap["system"]["oem_hotspot_enabled"], false);
    assert_eq!(snap["ota_cache"]["supported"], true);
    assert_eq!(snap["ota_cache"]["files"], 1);
    assert_eq!(snap["restart"]["ui_reload"], true);
    assert_eq!(snap["restart"]["full_reboot"], true);
    let r = w.system("system.hotspot", json!({"on": true})).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(w.system("system.snapshot", json!({})).await["result"]["system"]["oem_hotspot_enabled"], true);

    // 2. OTA cache clean requires P gear and refuses while driving, succeeds in P.
    w.car(json!({"gear": "drive", "speed_kph": 25})).await;
    w.until("driving", |w| !w.core.vehicle.is_parked()).await;
    let driving_clean = w.system("system.extra", json!({"key": "clean_ota_cache", "on": true})).await;
    assert_eq!(driving_clean["ok"], false, "{driving_clean}");
    assert!(pkg.exists());

    // 3. Restart controls refuse without confirmed=true and refuse while driving.
    let unconfirmed = w.system("system.restart", json!({"target": "ui", "confirmed": false})).await;
    assert_eq!(unconfirmed["ok"], false, "{unconfirmed}");
    let driving_ui = w.system("system.restart", json!({"target": "ui", "confirmed": true})).await;
    assert_eq!(driving_ui["ok"], false, "{driving_ui}");

    // Return to P gear: OTA cache clean and UI reload / reboot succeed.
    w.car(json!({"gear": "park", "speed_kph": 0})).await;
    w.until("parked", |w| w.core.vehicle.is_parked()).await;
    let cleaned = w.system("system.extra", json!({"key": "clean_ota_cache", "on": true})).await;
    assert_eq!(cleaned["ok"], true, "{cleaned}");
    assert!(!pkg.exists());

    let ui_ok = w.system("system.restart", json!({"target": "ui", "confirmed": true})).await;
    assert_eq!(ui_ok["ok"], true, "{ui_ok}");
    let reboot_ok = w.system("system.restart", json!({"target": "reboot", "confirmed": true})).await;
    assert_eq!(reboot_ok["ok"], true, "{reboot_ok}");
    assert!(std::fs::read_to_string(w.root.join("car/usr/bin/restart.log")).unwrap().contains("pkill -TERM QtCar"));
    assert!(std::fs::read_to_string(w.root.join("car/sbin/restart.log")).unwrap().contains("reboot"));

    // 4. Service-mode-persist honestly reports unavailable without PlaidBox.
    let sp = w.system("system.extra", json!({"key": "prevent_service_persist", "on": true})).await;
    assert_eq!(sp["ok"], false, "{sp}");

    // 5. Launcher reconcile endpoint returns structured report.
    let rec = w.system("launcher.reconcile", json!({})).await;
    assert_eq!(rec["ok"], true, "{rec}");
    assert!(rec["result"]["report"]["checked_at"].as_u64().is_some());
}

/// P1: 12-category Chinese vehicle telemetry registry, category-level permissions, and per-field
/// sensitive signal overrides work end-to-end with simulated car data.
#[tokio::test(flavor = "multi_thread")]
async fn p1_twelve_category_vehicle_registry_and_sensitive_field_permissions() {
    let w = World::dev("p1-vehicle").await;
    w.install(&demo("1.0.0", &["vehicle.state", "vehicle.battery", "vehicle.climate", "vehicle.body_state", "vehicle.cabin"]), 1).await;
    let o = w.open(DEMO).await;

    // 1. vehicle.catalog requires no extra grant and lists all 12 Chinese categories.
    let cat = w.call(SITE, &o.token, "vehicle.catalog", json!({})).await;
    assert_eq!(cat["ok"], true, "{cat}");
    assert_eq!(cat["result"]["categories"].as_array().unwrap().len(), 12);
    assert!(cat["result"]["signals"].as_array().unwrap().iter().any(|s| s["id"] == "lv_battery_v" && s["unit"] == "V"));
    assert!(cat["result"]["signals"].as_array().unwrap().iter().any(|s| s["id"] == "inside_temp_c" && s["title_zh"] == "车内温度"));

    // 2. Normal categories (battery / charging / climate / driving) work immediately with simulated data.
    let bat = w.call(SITE, &o.token, "vehicle.signals.get", json!({"category": "battery"})).await;
    assert_eq!(bat["ok"], true, "{bat}");
    assert_eq!(bat["result"]["readings"]["est_range_km"]["value"], 365.0);
    assert_eq!(bat["result"]["readings"]["lv_battery_v"]["value"], 15.4);
    let chg = w.call(SITE, &o.token, "vehicle.signals.get", json!({"category": "charging"})).await;
    assert_eq!(chg["ok"], true, "{chg}");
    assert_eq!(chg["result"]["readings"]["charge_port_type"]["value"], "gb_dc");
    let clim = w.call(SITE, &o.token, "vehicle.signals.get", json!({"category": "climate"})).await;
    assert_eq!(clim["ok"], true, "{clim}");
    assert_eq!(clim["result"]["readings"]["inside_temp_c"]["value"], 23.5);
    assert_eq!(clim["result"]["readings"]["outside_temp_c"]["value"], 14.0);

    // Updating simulator values updates extended readings live.
    w.car(json!({"inside_temp_c": 26.5, "charging_state": "charging", "right_hand_drive": true})).await;
    w.until("sim extended update", |w| {
        w.core.vehicle.snapshot().extended.get("inside_temp_c") == Some(&json!(26.5))
    })
    .await;
    let drv = w.call(SITE, &o.token, "vehicle.signals.get", json!({"ids": ["inside_temp_c", "charging_state", "right_hand_drive"]})).await;
    assert_eq!(drv["ok"], true, "{drv}");
    assert_eq!(drv["result"]["readings"]["inside_temp_c"]["value"], 26.5);
    assert_eq!(drv["result"]["readings"]["charging_state"]["value"], "charging");
    assert_eq!(drv["result"]["readings"]["right_hand_drive"]["value"], true);

    // 3. Sensitive categories (body / seats) are withheld until granted, and individual sensitive
    // fields can be denied even while the category is granted.
    let all_before = w.call(SITE, &o.token, "vehicle.signals.get", json!({})).await;
    assert_eq!(all_before["ok"], true, "{all_before}");
    assert_eq!(all_before["result"]["readings"]["locked"]["reason"], "permission_denied");
    assert_eq!(all_before["result"]["readings"]["driver_seat_occupied"]["reason"], "permission_denied");

    w.agree(DEMO, "vehicle.body_state", "always").await;
    w.agree(DEMO, "vehicle.cabin", "always").await;
    let body_ok = w.call(SITE, &o.token, "vehicle.signals.get", json!({"category": "body"})).await;
    assert_eq!(body_ok["ok"], true, "{body_ok}");
    assert_eq!(body_ok["result"]["readings"]["locked"]["value"], false);
    assert_eq!(body_ok["result"]["readings"]["front_trunk_open"]["value"], false);

    // Owner denies only `locked`, keeping `front_trunk_open` readable.
    let deny_one = w.system("app.set_signal_denied", json!({"app_id": DEMO, "signal": "locked", "denied": true})).await;
    assert_eq!(deny_one["ok"], true, "{deny_one}");
    let body_filtered = w.call(SITE, &o.token, "vehicle.signals.get", json!({"category": "body"})).await;
    assert_eq!(body_filtered["ok"], true, "{body_filtered}");
    assert_eq!(body_filtered["result"]["readings"]["locked"]["value"], serde_json::Value::Null);
    assert_eq!(body_filtered["result"]["readings"]["locked"]["reason"], "permission_denied");
    assert_eq!(body_filtered["result"]["readings"]["front_trunk_open"]["value"], false);

    // App detail exposes sensitive_signals with accurate denied flag.
    let det = w.system("app.detail", json!({"app_id": DEMO})).await;
    assert_eq!(det["ok"], true, "{det}");
    let locked_entry = det["result"]["sensitive_signals"].as_array().unwrap().iter().find(|x| x["id"] == "locked").unwrap();
    assert_eq!(locked_entry["denied"], true);
}

/// L2 + L3: Full-access raw vehicle directory (6 services, hot-updatable Chinese dict),
/// on-demand batch reads with secret masking/reveal, diff capture, P-gear writes, critical
/// unlock + mandatory per-write confirmation even with Always grant, ledger restore, and
/// Settings built-in owner raw-signal inspection/editing (`raw.*`).
#[tokio::test(flavor = "multi_thread")]
async fn raw_vehicle_full_access_diff_secret_mask_critical_guard_and_ledger_restore() {
    let w = World::dev("raw-vehicle-full").await;
    w.install(&demo("1.0.0", &["vehicle.state", "vehicle.raw.read", "vehicle.raw.write"]), 1).await;
    let mut o = w.open(DEMO).await;

    // 1. Raw read requires owner approval on screen (Sensitive, default Ask).
    let ask_read = w.call(SITE, &o.token, "vehicle.raw.index", json!({"limit": 1}));
    let deny_read = async {
        let p = o.events.next("prompt").await;
        assert_eq!(p["app_id"], DEMO);
        w.system("prompt.answer", json!({"id": p["id"], "value": "deny"})).await
    };
    let (before_grant, _) = tokio::join!(ask_read, deny_read);
    assert_eq!(before_grant["error"]["code"], "permission_denied", "{before_grant}");
    w.agree(DEMO, "vehicle.raw.read", "always").await;
    w.agree(DEMO, "vehicle.raw.write", "always").await;

    // 2. Full directory index spans all 6 services, supports service/prefix/Chinese/value filters & pagination.
    let idx = w.call(SITE, &o.token, "vehicle.raw.index", json!({"limit": 20, "offset": 0})).await;
    assert_eq!(idx["ok"], true, "{idx}");
    assert!(idx["result"]["total"].as_u64().unwrap() >= 200, "{idx}");
    assert_eq!(idx["result"]["items"].as_array().unwrap().len(), 20);
    let services: Vec<&str> = idx["result"]["services"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    for expected in ["VehicleService", "CenterDisplay", "CarServer", "Media", "Navigation", "Connectivity"] {
        assert!(services.contains(&expected), "missing service {expected} in {services:?}");
    }
    let bms = w.call(SITE, &o.token, "vehicle.raw.index", json!({"prefix": "BMS", "limit": 100})).await;
    assert!(bms["result"]["total"].as_u64().unwrap() >= 70, "{bms}");
    let cn_search = w.call(SITE, &o.token, "vehicle.raw.index", json!({"query": "哨兵"})).await;
    assert!(cn_search["result"]["items"].as_array().unwrap().iter().any(|x| x["name"] == "VAPI_sentryMode"), "{cn_search}");
    let val_search = w.call(SITE, &o.token, "vehicle.raw.index", json!({"prefix": "GUI", "value_contains": "Shanghai"})).await;
    assert!(val_search["result"]["items"].as_array().unwrap().iter().any(|x| x["name"] == "GUI_timeZoneId"), "{val_search}");

    // External signal-dict.json hot-updates Chinese translations without restarting daemon.
    std::fs::write(
        w.core.cfg.store_root.join("signal-dict.json"),
        serde_json::to_vec(&json!({
            "version": 1,
            "entries": [
                { "name": "GUI_widgetState_01", "title_zh": "测试自定义卡片槽位", "category": "custom", "note_zh": "热更新词典测试" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let custom_dict = w.call(SITE, &o.token, "vehicle.raw.index", json!({"query": "自定义卡片槽位"})).await;
    assert!(
        custom_dict["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "GUI_widgetState_01" && x["title_zh"] == "测试自定义卡片槽位"),
        "{custom_dict}"
    );

    // 3. Batch read masks Secret fields by default, reveals when reveal_secrets=true, and flags redacted/invalid.
    let read_masked = w
        .call(
            SITE,
            &o.token,
            "vehicle.raw.read",
            json!({"names": ["VAPI_sentryMode", "CONN_wifiPassword", "LOC_homeAddress", "BMS_cellTempMax"]}),
        )
        .await;
    assert_eq!(read_masked["ok"], true, "{read_masked}");
    let rr = &read_masked["result"]["readings"];
    assert_eq!(rr["VAPI_sentryMode"]["value"], "false");
    assert_eq!(rr["CONN_wifiPassword"]["risk"], "secret");
    assert_eq!(rr["CONN_wifiPassword"]["masked"], true);
    assert_eq!(rr["CONN_wifiPassword"]["value"], serde_json::Value::Null);
    assert_eq!(rr["CONN_wifiPassword"]["masked_preview"], "•••");
    assert_eq!(rr["LOC_homeAddress"]["redacted"], true);
    assert_eq!(rr["LOC_homeAddress"]["value"], serde_json::Value::Null);
    assert_eq!(rr["BMS_cellTempMax"]["invalid"], true);
    assert_eq!(rr["BMS_cellTempMax"]["value"], serde_json::Value::Null);

    let read_revealed = w
        .call(SITE, &o.token, "vehicle.raw.read", json!({"names": ["CONN_wifiPassword"], "reveal_secrets": true}))
        .await;
    assert_eq!(read_revealed["ok"], true, "{read_revealed}");
    assert_eq!(read_revealed["result"]["readings"]["CONN_wifiPassword"]["masked"], false);
    assert_eq!(read_revealed["result"]["readings"]["CONN_wifiPassword"]["value"], "SimSecretPass2026!");

    // 4. Diff capture detects changes made after baseline start and clears cleanly.
    let diff_start = w.call(SITE, &o.token, "vehicle.raw.diff", json!({"action": "start", "prefix": "GUI"})).await;
    assert_eq!(diff_start["ok"], true, "{diff_start}");
    let sid = diff_start["result"]["snapshot_id"].as_str().unwrap().to_owned();
    assert!(diff_start["result"]["count"].as_u64().unwrap() >= 10);

    // Normal raw write succeeds in P gear and records original value in ledger.
    let write_normal = w.call(SITE, &o.token, "vehicle.raw.write", json!({"name": "GUI_ambientLightBrightness", "value": "90"})).await;
    assert_eq!(write_normal["ok"], true, "{write_normal}");
    assert_eq!(write_normal["result"]["prev"], "65");
    assert_eq!(write_normal["result"]["now"], "90");
    assert_eq!(write_normal["result"]["ledger_tracked"], true);
    assert_eq!(write_normal["result"]["risk"], "normal");

    let diff_cmp = w.call(SITE, &o.token, "vehicle.raw.diff", json!({"action": "compare", "snapshot_id": sid})).await;
    assert_eq!(diff_cmp["ok"], true, "{diff_cmp}");
    let changes = diff_cmp["result"]["changed"].as_array().unwrap();
    assert!(
        changes.iter().any(|c| c["name"] == "GUI_ambientLightBrightness" && c["before"] == "65" && c["after"] == "90"),
        "{diff_cmp}"
    );
    let diff_clr = w.call(SITE, &o.token, "vehicle.raw.diff", json!({"action": "clear", "snapshot_id": sid})).await;
    assert_eq!(diff_clr["ok"], true, "{diff_clr}");
    let diff_gone = w.call(SITE, &o.token, "vehicle.raw.diff", json!({"action": "compare", "snapshot_id": sid})).await;
    assert_eq!(diff_gone["error"]["code"], "invalid_params");

    // 5. Raw writes are blocked while driving (requires P gear).
    w.car(json!({"gear": "drive", "speed_kph": 30})).await;
    w.until("driving", |w| !w.core.vehicle.is_parked()).await;
    let write_driving = w.call(SITE, &o.token, "vehicle.raw.write", json!({"name": "VAPI_sentryMode", "value": "true"})).await;
    assert_eq!(write_driving["error"]["code"], "not_parked", "{write_driving}");
    w.car(json!({"gear": "park", "speed_kph": 0})).await;
    w.until("parked", |w| w.core.vehicle.is_parked()).await;

    // 6. Critical raw signal is NEVER hard-banned, but requires Settings -> Advanced unlock AND
    // ALWAYS shows a mandatory red confirmation prompt even when vehicle.raw.write is Always.
    let crit_locked = w.call(SITE, &o.token, "vehicle.raw.write", json!({"name": "ESP_brakeHoldMode", "value": "Off"})).await;
    assert_eq!(crit_locked["error"]["code"], "permission_denied", "{crit_locked}");
    assert!(crit_locked["error"]["message"].as_str().unwrap().contains("设置 → 高级"), "{crit_locked}");

    let unlock = w.system("mode.critical_raw_write", json!({"on": true})).await;
    assert_eq!(unlock["ok"], true, "{unlock}");
    assert_eq!(w.system("overview", json!({})).await["result"]["allow_critical_raw_write"], true);

    // Cancel critical prompt -> refused, car value untouched.
    let try_cancel = w.call(SITE, &o.token, "vehicle.raw.write", json!({"name": "ESP_brakeHoldMode", "value": "Off"}));
    let cancel_prompt = async {
        let p = o.events.next("prompt").await;
        assert!(p["code"].as_str().unwrap_or_default().contains("ESP_brakeHoldMode = Off"), "{p}");
        w.system("prompt.answer", json!({"id": p["id"], "value": "cancel"})).await
    };
    let (cancelled, _) = tokio::join!(try_cancel, cancel_prompt);
    assert_eq!(cancelled["error"]["code"], "cancelled_by_owner", "{cancelled}");

    // Confirm critical prompt -> succeeds and enters ledger.
    let try_confirm = w.call(SITE, &o.token, "vehicle.raw.write", json!({"name": "ESP_brakeHoldMode", "value": "Off"}));
    let confirm_prompt = async {
        let p = o.events.next("prompt").await;
        assert!(p["code"].as_str().unwrap_or_default().contains("ESP_brakeHoldMode = Off"), "{p}");
        w.system("prompt.answer", json!({"id": p["id"], "value": "run"})).await
    };
    let (confirmed, _) = tokio::join!(try_confirm, confirm_prompt);
    assert_eq!(confirmed["ok"], true, "{confirmed}");
    assert_eq!(confirmed["result"]["risk"], "critical");
    assert_eq!(confirmed["result"]["prev"], "Hold");
    assert_eq!(confirmed["result"]["now"], "Off");
    assert_eq!(confirmed["result"]["ledger_tracked"], true);

    // Settings snapshot exposes both modified raw variables in the restore ledger.
    let snap = w.system("system.snapshot", json!({})).await;
    let ledger = snap["result"]["ledger"].as_array().unwrap();
    assert!(ledger.iter().any(|e| e["key"] == "GUI_ambientLightBrightness" && e["original"] == "65" && e["applied"] == "90"), "{snap}");
    assert!(ledger.iter().any(|e| e["key"] == "ESP_brakeHoldMode" && e["original"] == "Hold" && e["applied"] == "Off"), "{snap}");

    // 7. One-click factory restore returns BOTH modified raw variables to their original values.
    let restored = w.system("system.restore_car", json!({})).await;
    assert_eq!(restored["ok"], true, "{restored}");
    w.until("raw ledger restored", |w| w.core.vehicle.ledger_entries().is_empty()).await;
    let after_restore = w
        .call(SITE, &o.token, "vehicle.raw.read", json!({"names": ["GUI_ambientLightBrightness", "ESP_brakeHoldMode"]}))
        .await;
    assert_eq!(after_restore["result"]["readings"]["GUI_ambientLightBrightness"]["value"], "65", "{after_restore}");
    assert_eq!(after_restore["result"]["readings"]["ESP_brakeHoldMode"]["value"], "Hold", "{after_restore}");

    // 8. Owner Settings raw.* endpoints work directly without installing any separate app.
    let sys_idx = w.system("raw.index", json!({"prefix": "HVAC", "limit": 20})).await;
    assert_eq!(sys_idx["ok"], true, "{sys_idx}");
    assert!(sys_idx["result"]["items"].as_array().unwrap().iter().any(|x| x["name"] == "HVAC_fanSpeed"), "{sys_idx}");
    let sys_rd = w.system("raw.read", json!({"names": ["HVAC_fanSpeed", "CONN_wifiPassword"]})).await;
    assert_eq!(sys_rd["ok"], true, "{sys_rd}");
    assert_eq!(sys_rd["result"]["readings"]["HVAC_fanSpeed"]["value"], "3");
    assert_eq!(sys_rd["result"]["readings"]["CONN_wifiPassword"]["masked"], true);

    let sys_diff0 = w.system("raw.diff", json!({"action": "start", "prefix": "HVAC"})).await;
    assert_eq!(sys_diff0["ok"], true, "{sys_diff0}");
    let sys_sid = sys_diff0["result"]["snapshot_id"].as_str().unwrap().to_owned();
    let sys_write = w.system("raw.write", json!({"name": "HVAC_fanSpeed", "value": "6"})).await;
    assert_eq!(sys_write["ok"], true, "{sys_write}");
    assert_eq!(sys_write["result"]["prev"], "3");
    assert_eq!(sys_write["result"]["now"], "6");
    assert_eq!(sys_write["result"]["ledger_tracked"], true);

    let sys_diff1 = w.system("raw.diff", json!({"action": "compare", "snapshot_id": sys_sid})).await;
    assert!(
        sys_diff1["result"]["changed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "HVAC_fanSpeed" && c["before"] == "3" && c["after"] == "6"),
        "{sys_diff1}"
    );
    // Settings critical write still requires confirmed=true (and allow_critical_raw_write=true).
    let sys_crit_unconfirmed = w.system("raw.write", json!({"name": "ESP_brakeHoldMode", "value": "Off"})).await;
    assert_eq!(sys_crit_unconfirmed["ok"], false, "{sys_crit_unconfirmed}");
    let sys_crit_ok = w.system("raw.write", json!({"name": "ESP_brakeHoldMode", "value": "Off", "confirmed": true})).await;
    assert_eq!(sys_crit_ok["ok"], true, "{sys_crit_ok}");

    // Restoring factory defaults undoes Settings raw writes too.
    assert_eq!(w.system("system.restore_car", json!({})).await["ok"], true);
    w.until("settings raw ledger restored", |w| w.core.vehicle.ledger_entries().is_empty()).await;
    let sys_after = w.system("raw.read", json!({"names": ["HVAC_fanSpeed", "ESP_brakeHoldMode"]})).await;
    assert_eq!(sys_after["result"]["readings"]["HVAC_fanSpeed"]["value"], "3", "{sys_after}");
    assert_eq!(sys_after["result"]["readings"]["ESP_brakeHoldMode"]["value"], "Hold", "{sys_after}");
}

/// Tesla-native top status bar: LHD/RHD auto-mirror, day/night sync, safety & privacy auto-hide
/// gates, opt-in tabular HUD, app capsules + per-item hiding, quick-panel P-gear interlock, and
/// event-driven Unix socket broadcast.
#[tokio::test(flavor = "multi_thread")]
async fn statusbar_native_state_avoidance_privacy_quick_panel_and_app_capsules() {
    let w = World::dev("statusbar-native").await;
    w.install(&demo("1.0.0", &["vehicle.state"]), 1).await;
    let o = w.open(DEMO).await;

    // 1. Defaults: borderless native Tesla style, LHD right-of-center anchor, HUDs off.
    let v0 = w.system("statusbar.view", json!({})).await["result"].clone();
    assert_eq!(v0["visible"], true, "{v0}");
    assert_eq!(v0["style"], "native");
    assert_eq!(v0["anchor"], "right");
    assert_eq!(v0["light"], false);
    assert_eq!(v0["config"]["show_hud_lv"], false);
    assert_eq!(v0["config"]["show_hud_sys"], false);

    // 2. Day/night & LHD<->RHD auto-mirroring react live to vehicle signals.
    w.car(json!({"day_mode": true, "right_hand_drive": true})).await;
    w.until("day + rhd", |w| {
        let s = w.core.vehicle.snapshot();
        s.day_mode == Some(true) && s.extended.get("right_hand_drive") == Some(&json!(true))
    })
    .await;
    let v_rhd = w.system("statusbar.view", json!({})).await["result"].clone();
    assert_eq!(v_rhd["light"], true);
    assert_eq!(v_rhd["right_hand_drive"], true);
    assert_eq!(v_rhd["anchor"], "left");

    // 3. Safety & privacy auto-hide gates: reverse gear, blindspot camera, display off, fullscreen, privacy hide.
    w.car(json!({"gear": "reverse"})).await;
    w.until("reverse", |w| w.core.vehicle.snapshot().gear == Some(evuios_vehicle::Gear::Reverse)).await;
    assert_eq!(w.system("statusbar.view", json!({})).await["result"]["hidden_reason"], "reverse_gear");

    w.car(json!({"gear": "park", "blind_spot_showing": true})).await;
    w.until("blindspot", |w| w.core.vehicle.snapshot().extended.get("blind_spot_showing") == Some(&json!(true))).await;
    assert_eq!(w.system("statusbar.view", json!({})).await["result"]["hidden_reason"], "camera_overlay");

    w.car(json!({"blind_spot_showing": false, "display_on": false})).await;
    w.until("display off", |w| w.core.vehicle.snapshot().display_on == Some(false)).await;
    assert_eq!(w.system("statusbar.view", json!({})).await["result"]["hidden_reason"], "display_off");

    w.car(json!({"display_on": true})).await;
    w.until("display on", |w| w.core.vehicle.snapshot().display_on == Some(true)).await;
    assert_eq!(w.system("statusbar.fullscreen", json!({"full": true})).await["ok"], true);
    assert_eq!(w.system("statusbar.view", json!({})).await["result"]["hidden_reason"], "fullscreen");
    assert_eq!(w.system("statusbar.fullscreen", json!({"full": false})).await["ok"], true);
    assert_eq!(w.system("statusbar.view", json!({})).await["result"]["visible"], true);

    // One-tap privacy hide and restore.
    assert_eq!(w.system("statusbar.action", json!({"action": "toggle_hidden"})).await["ok"], true);
    assert_eq!(w.system("statusbar.view", json!({})).await["result"]["hidden_reason"], "privacy_hidden");
    assert_eq!(w.system("statusbar.action", json!({"action": "toggle_hidden"})).await["ok"], true);
    assert_eq!(w.system("statusbar.view", json!({})).await["result"]["visible"], true);

    // 4. Opt-in low-voltage battery HUD shows tabular reading and warns below 12.2V.
    assert_eq!(w.system("statusbar.configure", json!({"show_hud_lv": true})).await["ok"], true);
    let v_lv = w.system("statusbar.view", json!({})).await["result"].clone();
    let lv_item = v_lv["bar_items"].as_array().unwrap().iter().find(|i| i["id"] == "hud.lv").unwrap();
    assert_eq!(lv_item["label"], "15.4V");
    assert_eq!(lv_item["tone"], "neutral");
    assert_eq!(lv_item["tabular"], true);
    w.car(json!({"lv_battery_v": 11.8})).await;
    w.until("lv low", |w| w.core.vehicle.snapshot().extended.get("lv_battery_v") == Some(&json!(11.8))).await;
    let v_lv_low = w.system("statusbar.view", json!({})).await["result"].clone();
    let lv_low = v_lv_low["bar_items"].as_array().unwrap().iter().find(|i| i["id"] == "hud.lv").unwrap();
    assert_eq!(lv_low["label"], "11.8V");
    assert_eq!(lv_low["tone"], "warning");

    // 5. Third-party app capsule (`statusbar.set` / `statusbar.clear`), per-item hide & uninstall cleanup.
    let pub_ok = w.call(SITE, &o.token, "statusbar.set", json!({"label": "充电 11kW", "tone": "ok", "dot": true})).await;
    assert_eq!(pub_ok["ok"], true, "{pub_ok}");
    assert_eq!(pub_ok["result"]["visible"], true);
    let v_app = w.system("statusbar.view", json!({})).await["result"].clone();
    assert!(v_app["bar_items"].as_array().unwrap().iter().any(|i| i["id"] == format!("app:{DEMO}") && i["label"] == "充电 11kW"), "{v_app}");

    assert_eq!(w.system("statusbar.configure", json!({"hide_item": format!("app:{DEMO}")})).await["ok"], true);
    let v_hid = w.system("statusbar.view", json!({})).await["result"].clone();
    assert!(!v_hid["bar_items"].as_array().unwrap().iter().any(|i| i["id"] == format!("app:{DEMO}")));
    assert_eq!(w.system("statusbar.configure", json!({"show_item": format!("app:{DEMO}")})).await["ok"], true);

    assert_eq!(w.call(SITE, &o.token, "statusbar.clear", json!({})).await["ok"], true);
    let v_clr = w.system("statusbar.view", json!({})).await["result"].clone();
    assert!(!v_clr["bar_items"].as_array().unwrap().iter().any(|i| i["id"] == format!("app:{DEMO}")));

    // 6. Quick panel enforces P-gear interlock while driving and succeeds in Park.
    w.car(json!({"gear": "drive", "speed_kph": 40})).await;
    w.until("driving", |w| !w.core.vehicle.is_parked()).await;
    let drv_ota = w.system("statusbar.action", json!({"action": "toggle_ota_hold"})).await;
    assert_eq!(drv_ota["ok"], false, "{drv_ota}");
    w.car(json!({"gear": "park", "speed_kph": 0})).await;
    w.until("parked", |w| w.core.vehicle.is_parked()).await;
    let park_ota = w.system("statusbar.action", json!({"action": "toggle_ota_hold"})).await;
    assert_eq!(park_ota["ok"], true, "{park_ota}");
    assert_eq!(w.system("statusbar.action", json!({"action": "toggle_ota_hold"})).await["ok"], true);

    // 7. Renderer Unix socket delivers live NDJSON snapshots immediately on connect.
    let sock = w.core.cfg.run_root.join("statusbar.sock");
    let stream = tokio::net::UnixStream::connect(&sock).await.expect("statusbar.sock connectable");
    let mut reader = tokio::io::BufReader::new(stream);
    let mut line = String::new();
    tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line).await.unwrap();
    let pushed: serde_json::Value = serde_json::from_str(&line).expect("valid snapshot JSON");
    assert_eq!(pushed["visible"], true);
    assert_eq!(pushed["style"], "native");
}

/// Engineering & scene modes, wake-maintain policies, Factory Mode LimitOverride guard,
/// statusbar mode escape hatch, screenshot, per-app launcher icon overrides, and hidden bundled apps.
#[tokio::test(flavor = "multi_thread")]
async fn engineering_modes_wake_maintain_screenshot_and_icon_controls() {
    let imlib_script = "printf '\\211PNG\\r\\n\\032\\nSHOTDATA' > \"$1\"\n";
    let w = World::with_tools("modes-e2e", &[("usr/bin/imlib2_grab", imlib_script)]).await;
    w.install(&demo("1.0.0", &["vehicle.state"]), 1).await;

    // 1. Seed simulated car in Park with initial engineering mode signals.
    w.car(json!({"gear": "park", "speed_kph": 0, "soc": 80, "display_on": true})).await;
    w.until("parked", |w| w.core.vehicle.is_parked()).await;

    let mv = w.system("modes.view", json!({})).await;
    assert_eq!(mv["ok"], true, "{mv}");
    assert_eq!(mv["result"]["items"].as_array().unwrap().len(), 10);

    // 2. Service Mode std + 24h wake-maintain policy persists and surfaces in statusbar.
    let sm = w.system("modes.set", json!({"id": "service_mode", "value": "std", "policy": "hours24"})).await;
    assert_eq!(sm["ok"], true, "{sm}");
    assert_eq!(sm["result"]["summary"]["any_active"], true);
    assert_eq!(sm["result"]["summary"]["primary_label"], "服务模式");
    let sb1 = w.system("statusbar.view", json!({})).await["result"].clone();
    assert!(sb1["bar_items"].as_array().unwrap().iter().any(|i| i["id"] == "system.modes" && i["label"] == "服务模式"), "{sb1}");
    assert!(sb1["panel"]["controls"].as_array().unwrap().iter().any(|c| c["id"] == "exit_modes"), "{sb1}");

    // 3. Showroom Mode rejects persistence across wake.
    let bad_showroom = w.system("modes.set", json!({"id": "showroom_mode", "value": true, "policy": "always"})).await;
    assert_eq!(bad_showroom["ok"], false, "{bad_showroom}");
    let ok_showroom = w.system("modes.set", json!({"id": "showroom_mode", "value": true, "policy": "session"})).await;
    assert_eq!(ok_showroom["ok"], true, "{ok_showroom}");

    // 4. Factory Mode enforces red confirmation and succeeds with LimitOverride check, then exits via statusbar.
    let fm_no_confirm = w.system("modes.set", json!({"id": "factory_mode", "value": true})).await;
    assert_eq!(fm_no_confirm["ok"], false, "{fm_no_confirm}");
    let fm_ok = w.system("modes.set", json!({"id": "factory_mode", "value": true, "confirmed": true})).await;
    assert_eq!(fm_ok["ok"], true, "{fm_ok}");
    let sb_fm = w.system("statusbar.view", json!({})).await["result"].clone();
    assert!(sb_fm["bar_items"].as_array().unwrap().iter().any(|i| i["id"] == "system.modes" && i["label"] == "工厂模式" && i["tone"] == "danger"), "{sb_fm}");

    // Exiting all modes via statusbar quick panel clears Factory Mode + persisted modes cleanly.
    let exited = w.system("statusbar.action", json!({"action": "exit_modes"})).await;
    assert_eq!(exited["ok"], true, "{exited}");
    let sb_after = w.system("statusbar.view", json!({})).await["result"].clone();
    assert!(!sb_after["bar_items"].as_array().unwrap().iter().any(|i| i["id"] == "system.modes"));

    // 5. Passenger Play sets all 6 signals and works with wake-maintain.
    let pp = w.system("modes.set", json!({"id": "passenger_play", "value": true, "policy": "always"})).await;
    assert_eq!(pp["ok"], true, "{pp}");
    let pp_off = w.system("modes.set", json!({"id": "passenger_play", "value": false})).await;
    assert_eq!(pp_off["ok"], true, "{pp_off}");

    // 6. Full-screen screenshot saves PNG cleanly (and copies to USB when mounted).
    std::fs::create_dir_all(w.root.join("car/mnt/usb")).unwrap();
    let shot = w.system("system.screenshot", json!({})).await;
    assert_eq!(shot["ok"], true, "{shot}");
    assert_eq!(shot["result"]["usb"], true);

    // 7. Per-app Tesla app-drawer icon toggle updates settings and overview cleanly.
    let icon_off = w.system("launcher.set_icon", json!({"app_id": DEMO, "show": false})).await;
    assert_eq!(icon_off["ok"], true, "{icon_off}");
    let ov = w.system("overview", json!({})).await["result"].clone();
    let demo_card = ov["apps"].as_array().unwrap().iter().find(|a| a["app_id"] == DEMO).unwrap();
    assert_eq!(demo_card["launcher_icon"], false);
    let icon_on = w.system("launcher.set_icon", json!({"app_id": DEMO, "show": true})).await;
    assert_eq!(icon_on["ok"], true, "{icon_on}");
}

#[tokio::test(flavor = "multi_thread")]
async fn appearance_workshop_uploads_oem_car_models_reload_policies_and_stealth_clean_mode() {
    use base64::Engine as _;
    let w = World::dev("appearance-e2e").await;
    w.install(&demo("1.0.0", &["vehicle.state"]), 1).await;
    w.car(json!({"gear": "park", "speed_kph": 0, "soc": 82, "display_on": true})).await;
    w.until("parked", |w| w.core.vehicle.is_parked()).await;

    // 1. Default workshop view defaults to confirm_immediate reload policy and lists OEM 3D car variants.
    let v0 = w.system("appearance.view", json!({})).await;
    assert_eq!(v0["ok"], true, "{v0}");
    assert_eq!(v0["result"]["config"]["reload_policy"], "confirm_immediate");
    assert!(
        v0["result"]["oem_variants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == "cybertruck" && x["source"] == "oem:cybertruck")
    );

    // 2. Configure grid, dashboard cards, screensaver, and non-safety UI tweaks (verifying safety views are blocked!).
    let cfg_res = w
        .system(
            "appearance.configure",
            json!({
                "grid_columns": 6,
                "accent_override": "#e11d48",
                "card_opacity_percent": 82,
                "radius_preset": "pill",
                "dashboard_cards": ["tires", "car", "hotspot", "climate"],
                "screensaver": { "enabled": true, "style": "energy_gauge", "auto_idle_minutes": 5, "auto_when_charging": true },
                "launcher_titles": { DEMO: "我的极客工具" },
                "ui_tweaks": {
                    "MapAttributionWatermark": true,
                    "SpeedometerView": true,
                    "AutopilotTakeOverAlert": true
                }
            }),
        )
        .await;
    assert_eq!(cfg_res["ok"], true, "{cfg_res}");
    let tweaks = &cfg_res["result"]["config"]["ui_tweaks"];
    assert_eq!(tweaks["MapAttributionWatermark"]["hidden"], true);
    assert!(tweaks.get("SpeedometerView").is_none(), "safety view must never be tweakable");
    assert!(tweaks.get("AutopilotTakeOverAlert").is_none(), "alert view must never be tweakable");

    // 3. Upload custom PNG wallpaper and WAV lock chime; invalid bytes are rejected.
    let bad_up = w
        .system(
            "appearance.upload",
            json!({"slot": "lock_chime", "base64": base64::engine::general_purpose::STANDARD.encode(b"not-a-wav")}),
        )
        .await;
    assert_eq!(bad_up["ok"], false, "{bad_up}");

    // Valid minimal 32x32 PNG header + payload.
    let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..]);
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
    let wp_up = w
        .system(
            "appearance.upload",
            json!({"slot": "wallpaper", "base64": base64::engine::general_purpose::STANDARD.encode(&png)}),
        )
        .await;
    assert_eq!(wp_up["ok"], true, "{wp_up}");
    assert_eq!(wp_up["result"]["requires_reload"], false);

    let ov1 = w.system("overview", json!({})).await["result"].clone();
    assert_eq!(ov1["appearance"]["has_wallpaper"], true);

    // 4. Placeholder OEM 3D car model swap is rejected honestly, while uploading a global font works and sets reload_needed!
    let model_res = w
        .system("appearance.apply_package", json!({"app_id": "oem:model_3_highland_perf", "parts": ["car_model"]}))
        .await;
    assert_eq!(model_res["ok"], false, "{model_res}");

    // Switching theme records an undo snapshot and `appearance.undo` restores the previous theme cleanly.
    let t_set = w.system("theme.set", json!({"theme_id": "theme.hyperos-dark"})).await;
    assert_eq!(t_set["ok"], true, "{t_set}");
    let v_after_theme = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_after_theme["active_theme"], "theme.hyperos-dark");
    assert_eq!(v_after_theme["can_undo"], true);
    let undo_res = w.system("appearance.undo", json!({})).await;
    assert_eq!(undo_res["ok"], true, "{undo_res}");
    let v_undone = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_undone["active_theme"], "theme.hyperos");

    let mut min_ttf = Vec::with_capacity(4200);
    min_ttf.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    min_ttf.extend_from_slice(&4u16.to_be_bytes());
    min_ttf.extend_from_slice(&64u16.to_be_bytes());
    min_ttf.extend_from_slice(&2u16.to_be_bytes());
    min_ttf.extend_from_slice(&0u16.to_be_bytes());
    let base_off = 12 + 4 * 16;
    for (i, tag) in [b"cmap", b"glyf", b"head", b"maxp"].into_iter().enumerate() {
        min_ttf.extend_from_slice(tag);
        min_ttf.extend_from_slice(&0u32.to_be_bytes());
        min_ttf.extend_from_slice(&((base_off + i * 64) as u32).to_be_bytes());
        min_ttf.extend_from_slice(&64u32.to_be_bytes());
    }
    min_ttf.resize(4200, 0);
    let font_up = w
        .system(
            "appearance.upload",
            json!({"slot": "font", "base64": base64::engine::general_purpose::STANDARD.encode(&min_ttf)}),
        )
        .await;
    assert_eq!(font_up["ok"], true, "{font_up}");
    assert_eq!(font_up["result"]["requires_reload"], true, "{font_up}");
    let v_font = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_font["skin_status"]["reload_needed"], true, "{v_font}");

    let defer = w.system("appearance.reload_ui", json!({"mode": "defer_sleep"})).await;
    assert_eq!(defer["ok"], true, "{defer}");
    assert_eq!(defer["result"]["deferred"], true);
    let v_def = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_def["config"]["pending_sleep_reload"], true);

    let imm = w.system("appearance.reload_ui", json!({"mode": "immediate"})).await;
    assert_eq!(imm["ok"], true, "{imm}");
    assert_eq!(imm["result"]["reloaded"], true);
    let v_imm = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_imm["config"]["pending_sleep_reload"], false);
    assert_eq!(v_imm["skin_status"]["reload_needed"], false, "{v_imm}");

    // Re-uploading a different custom font ("custom" -> "custom") detects SHA-256 content change and sets reload_needed = true!
    let mut min_ttf_b = min_ttf.clone();
    min_ttf_b[4100] = 0x5A;
    let font_up_b = w
        .system(
            "appearance.upload",
            json!({"slot": "font", "base64": base64::engine::general_purpose::STANDARD.encode(&min_ttf_b)}),
        )
        .await;
    assert_eq!(font_up_b["ok"], true, "{font_up_b}");
    assert_eq!(font_up_b["result"]["requires_reload"], true, "{font_up_b}");
    assert_eq!(
        w.system("appearance.view", json!({})).await["result"]["skin_status"]["reload_needed"],
        true
    );
    assert_eq!(w.system("appearance.reload_ui", json!({"mode": "immediate"})).await["ok"], true);

    // 5. Stealth Clean Mode hides statusbar, power bar, widgets, and wallpaper without losing saved config.
    let st_on = w.system("appearance.configure", json!({"stealth_clean_mode": true})).await;
    assert_eq!(st_on["ok"], true, "{st_on}");
    assert_eq!(st_on["result"]["statusbar"]["visible"], false);
    assert_eq!(st_on["result"]["statusbar"]["hidden_reason"], "stealth_clean");
    let ov_stealth = w.system("overview", json!({})).await["result"].clone();
    assert_eq!(ov_stealth["appearance"]["has_wallpaper"], false);

    let st_off = w.system("appearance.configure", json!({"stealth_clean_mode": false})).await;
    assert_eq!(st_off["ok"], true, "{st_off}");
    assert_eq!(st_off["result"]["config"]["font_source"], "custom");
    let ov_back = w.system("overview", json!({})).await["result"].clone();
    assert_eq!(ov_back["appearance"]["has_wallpaper"], true);

    // 6. C5 Mobile DIY upload policy: generic QR / locked screen stages pending_phone; 15-min workshop diy_token applies immediately across DIY slots when unlocked & parked.
    let staged = evuios_daemon::car_skin::handle_phone_upload(&w.core, "car_wrap", None, true, png.clone()).unwrap();
    assert_eq!(staged["applied"], false, "{staged}");
    assert_eq!(staged["staged"], true, "{staged}");
    let v_pending = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_pending["pending_phone"]["slot"], "car_wrap", "{v_pending}");
    assert_eq!(v_pending["active_assets"]["car_wrap"], false);

    let accepted = w.system("appearance.accept_phone", json!({})).await;
    assert_eq!(accepted["ok"], true, "{accepted}");
    let v_accepted = w.system("appearance.view", json!({})).await["result"].clone();
    assert!(v_accepted["pending_phone"].is_null(), "{v_accepted}");
    assert_eq!(v_accepted["active_assets"]["car_wrap"], true);

    assert_eq!(w.system("appearance.reset_slot", json!({"slot": "car_wrap"})).await["ok"], true);
    let diy = w.system("appearance.diy_link", json!({"slot": "car_wrap"})).await["result"].clone();
    let diy_url = diy["url"].as_str().unwrap();
    let diy_tok = diy_url.split("diy_token=").nth(1).unwrap().split('&').next().unwrap();
    let direct = evuios_daemon::car_skin::handle_phone_upload(&w.core, "car_wrap", Some(diy_tok), true, png.clone()).unwrap();
    assert_eq!(direct["applied"], true, "{direct}");
    assert_eq!(direct["staged"], false, "{direct}");
    // Switching slot pill on phone.html (e.g. car_wrap -> car_plate) within the same 15-min workshop session also auto-applies cleanly!
    let direct_plate = evuios_daemon::car_skin::handle_phone_upload(&w.core, "car_plate", Some(diy_tok), true, png.clone()).unwrap();
    assert_eq!(direct_plate["applied"], true, "{direct_plate}");
    let v_direct = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_direct["active_assets"]["car_wrap"], true);
    assert_eq!(v_direct["active_assets"]["car_plate"], true);

    // 7. C3 Tesla app-drawer icon reconcile idempotence (second reconcile repairs 0 items with custom launcher_titles).
    let drawer_root = w.root.join("car/run/appstore/merged-webapps");
    std::fs::create_dir_all(&drawer_root).unwrap();
    let rec1 = evuios_daemon::launcher::reconcile_in(&w.core, &[drawer_root.as_path()]);
    assert_eq!(rec1.writable_roots, 1, "{rec1:?}");
    assert_eq!(rec1.expected, 1, "{rec1:?}");
    assert_eq!(rec1.repaired.len(), 1, "{rec1:?}");
    assert_eq!(rec1.intact, 1, "{rec1:?}");
    let webapp_raw = std::fs::read_to_string(drawer_root.join(DEMO).join("webapp.json")).unwrap();
    assert!(webapp_raw.is_ascii() && !webapp_raw.contains("\\u"), "webapp.json must stay pure ASCII: {webapp_raw}");
    let webapp_json: serde_json::Value = serde_json::from_str(&webapp_raw).unwrap();
    assert_eq!(webapp_json[DEMO]["title"], "Demo");
    let loc_zh: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(drawer_root.join(DEMO).join("webappLocData_zh-CN.json")).unwrap()).unwrap();
    assert_eq!(loc_zh[DEMO]["title"], "我的极客工具");

    let rec2 = evuios_daemon::launcher::reconcile_in(&w.core, &[drawer_root.as_path()]);
    assert!(rec2.repaired.is_empty(), "second reconcile must not loop: {rec2:?}");
    assert_eq!(rec2.intact, rec2.expected, "{rec2:?}");
}

#[tokio::test]
async fn appearance_theme_store_draft_commit_history_presets_and_scoped_reset() {
    let w = World::new("theme_store").await;

    // 1. Atomic commit #1: switch theme, layout, radius, accent, and statusbar power_bar together.
    let c1 = w
        .system(
            "appearance.commit_draft",
            json!({
                "label": "星夜极简初版",
                "draft": {
                    "theme": "theme.hyperos-dark",
                    "ui_layout": "zen",
                    "grid_columns": 4,
                    "radius_preset": "pill",
                    "accent_override": "#10b981",
                    "statusbar": {
                        "style": "glass",
                        "power_bar": {"enabled": true, "height_px": 5}
                    }
                }
            }),
        )
        .await;
    assert_eq!(c1["ok"], true, "{c1}");
    assert!(c1["result"]["changed"].as_array().unwrap().len() >= 3, "{c1}");
    assert_eq!(c1["result"]["requires_reload"], false, "{c1}");

    let v1 = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v1["active_theme"], "theme.hyperos-dark");
    assert_eq!(v1["config"]["ui_layout"], "zen");
    assert_eq!(v1["config"]["accent_override"], "#10b981");
    assert_eq!(v1["statusbar"]["config"]["style"], "glass");
    assert_eq!(v1["statusbar"]["config"]["power_bar"]["enabled"], true);
    let hist_initial_id = v1["history"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(v1["history"][0]["theme"], "theme.hyperos");

    // 2. Atomic commit #2: try another theme + rail layout; verify multi-step history preserves both!
    let c2 = w
        .system(
            "appearance.commit_draft",
            json!({
                "draft": {
                    "theme": "theme.v12-obsidian",
                    "ui_layout": "rail"
                }
            }),
        )
        .await;
    assert_eq!(c2["ok"], true, "{c2}");
    let v2 = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v2["active_theme"], "theme.v12-obsidian");
    assert!(v2["history"].as_array().unwrap().len() >= 2, "{v2}");

    // 3. Save a custom preset directly from a staged draft, apply it, then delete it.
    let saved = w
        .system(
            "appearance.save_preset",
            json!({
                "name": "跑山暗夜",
                "draft": {
                    "theme": "theme.hyperos-dark",
                    "ui_layout": "cockpit",
                    "accent_override": "#e11d48"
                }
            }),
        )
        .await;
    assert_eq!(saved["ok"], true, "{saved}");
    let preset_id = saved["result"]["id"].as_str().unwrap().to_owned();
    let applied = w.system("appearance.apply_preset", json!({"id": preset_id})).await;
    assert_eq!(applied["ok"], true, "{applied}");
    let v_preset = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_preset["active_theme"], "theme.hyperos-dark");
    assert_eq!(v_preset["config"]["accent_override"], "#e11d48");
    assert_eq!(v_preset["presets"].as_array().unwrap().len(), 1);

    // 4. Granular reset ("desktop" keeps statusbar.power_bar intact; "factory_all" resets everything & pushes history).
    let rd = w.system("appearance.reset_scope", json!({"scope": "desktop"})).await;
    assert_eq!(rd["ok"], true, "{rd}");
    let v_rd = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_rd["active_theme"], "theme.hyperos");
    assert_eq!(v_rd["config"]["ui_layout"], "cockpit");
    assert_eq!(v_rd["statusbar"]["config"]["power_bar"]["enabled"], true, "desktop reset must keep HUD");

    let rf = w.system("appearance.reset_scope", json!({"scope": "factory_all"})).await;
    assert_eq!(rf["ok"], true, "{rf}");
    let v_rf = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_rf["statusbar"]["config"]["power_bar"]["enabled"], false);
    assert_eq!(v_rf["statusbar"]["config"]["style"], "native");

    // 5. Multi-step history restore: jump directly back to the very first snapshot or the preset state!
    let rh = w.system("appearance.restore_history", json!({"id": hist_initial_id})).await;
    assert_eq!(rh["ok"], true, "{rh}");
    let v_rh = w.system("appearance.view", json!({})).await["result"].clone();
    assert_eq!(v_rh["active_theme"], "theme.hyperos");

    // 6. Delete preset cleanly.
    let del = w.system("appearance.delete_preset", json!({"id": preset_id})).await;
    assert_eq!(del["ok"], true, "{del}");
    let v_end = w.system("appearance.view", json!({})).await["result"].clone();
    assert!(v_end["presets"].as_array().unwrap().is_empty());

    // 7. Regression: restoring a preset/history referencing a deleted custom font sanitizes cleanly without breaking sync_all.
    let mut font_bytes = Vec::with_capacity(4200);
    font_bytes.extend_from_slice(&[0x00, 0x01, 0x00, 0x00, 0, 4, 0, 64, 0, 2, 0, 0]);
    let base_off = 12 + 4 * 16;
    for (i, tag) in [b"cmap", b"glyf", b"head", b"maxp"].into_iter().enumerate() {
        font_bytes.extend_from_slice(tag);
        font_bytes.extend_from_slice(&0u32.to_be_bytes());
        font_bytes.extend_from_slice(&((base_off + i * 64) as u32).to_be_bytes());
        font_bytes.extend_from_slice(&64u32.to_be_bytes());
    }
    font_bytes.resize(4200, 0);
    let b64_font = base64::engine::general_purpose::STANDARD.encode(&font_bytes);
    assert_eq!(w.system("appearance.upload", json!({"slot": "font", "base64": b64_font})).await["ok"], true);
    let f_preset = w.system("appearance.save_preset", json!({"name": "带自定义字体"})).await;
    assert_eq!(f_preset["ok"], true, "{f_preset}");
    let f_preset_id = f_preset["result"]["id"].as_str().unwrap().to_owned();
    assert_eq!(w.system("appearance.reset_slot", json!({"slot": "font"})).await["ok"], true);
    let f_apply = w.system("appearance.apply_preset", json!({"id": f_preset_id})).await;
    assert_eq!(f_apply["ok"], true, "deleted custom font must be sanitized on preset apply: {f_apply}");
    let v_san = w.system("appearance.view", json!({})).await["result"].clone();
    assert!(v_san["config"]["font_source"].is_null(), "dangling font_source must be cleared: {v_san}");

    // 8. Regression: system.car_popup validates #RRGGBB color and succeeds when parked in car.
    let bad_col = w.system("system.car_popup", json!({"message": "hi", "color": "red"})).await;
    assert_eq!(bad_col["ok"], false, "{bad_col}");
    let ok_pop = w.system("system.car_popup", json!({"message": "测试原生弹窗", "color": "#34d399"})).await;
    assert_eq!(ok_pop["ok"], true, "{ok_pop}");
}
