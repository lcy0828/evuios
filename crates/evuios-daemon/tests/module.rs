//! What an app changes in the car itself: when it may, what others see of it, and that it is all gone
//! afterwards. Only Linux can do it, and there only root.
#![cfg(target_os = "linux")]

mod common;

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::car::{Car, everything, names};
use common::{DEMO, PAGE, SITE, World, manifest, package};
use evuios_daemon::{cover, module, store, system};
use evuios_vehicle::table::builtin;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const FIRST: &str = "community.first";
const SECOND: &str = "community.second";

/// A car, and EvuiOS in it. `None` where nobody can play one.
async fn road(name: &str) -> Option<(World, Arc<Car>)> {
    let car = Car::new(name, &["usr/share/a", "usr/share/b", "usr/bin/tool", "etc/customer-version", "games/save"])?;
    std::fs::write(car.0.join("real/etc/customer-version"), "2026.26.200.11\n").unwrap();
    let car = Arc::new(car.locked());
    Some((World::in_car(name, &car).await, car))
}

fn note(car: &Car) -> PathBuf {
    car.0.join("notes")
}

/// What its programs have seen, one line each. Forgets it.
fn notes(car: &Car) -> Vec<String> {
    let all = std::fs::read_to_string(note(car)).unwrap_or_default();
    let _ = std::fs::remove_file(note(car));
    all.lines().map(str::to_owned).collect()
}

/// An app with a module, which brings these files for the car, or for the app itself below `m/`. Each of
/// its programs writes down what the car has at `usr/share/a` then, and does what `scripts` says after that.
fn module_of(app_id: &str, version: &str, car: &Car, files: &[(&str, &str)], scripts: &[(&str, &str)], more: Value) -> Vec<u8> {
    let mut m = manifest(app_id, version, "allowed", &["root"]);
    m["module"] = json!({"files": "m/files"});
    let place = |p: &str| if p.starts_with("m/") { p.to_owned() } else { format!("m/files/{p}") };
    let mut all: Vec<(String, Vec<u8>)> = files.iter().map(|(p, t)| (place(p), t.as_bytes().to_vec())).collect();
    for (name, then) in scripts {
        m["module"][name] = json!(format!("m/{name}"));
        let text = format!("#!/bin/bash\necho \"{name} $(cat '{}')\" >>'{}'\n{then}\n", car.at("usr/share/a").display(), note(car).display());
        all.push((format!("m/{name}"), text.into_bytes()));
    }
    for (k, v) in more.as_object().into_iter().flatten() {
        match v.as_object().filter(|_| k == "module") {
            Some(x) => x.iter().for_each(|(k, v)| m["module"][k] = v.clone()),
            None => m[k] = v.clone(),
        }
    }
    let all: Vec<(&str, &[u8])> = all.iter().map(|(p, b)| (p.as_str(), b.as_slice())).chain([PAGE]).collect();
    package(&m, &all)
}

const ALL: [(&str, &str); 3] = [("prepare", ""), ("start", ""), ("stop", "")];

/// Ours for another version of the car, in which the front trunk goes by this name.
fn cars(firmware: &str, trunk: &str) -> String {
    let mut t = builtin().clone();
    t.cars[0].firmware = vec![firmware.into()];
    t.cars[0].acts.insert("open_frunk".into(), evpkg_spec::Act { write: [trunk.into(), "Open".into()], done: None });
    serde_json::to_string(&t).unwrap()
}

/// Brings nothing but that, or these files as well.
fn with_cars(app_id: &str, version: &str, car: &Car, cars: &str, files: &[(&str, &str)]) -> Vec<u8> {
    let more = if files.is_empty() { json!({"module": {"files": null, "car_table": "m/cars.json"}}) } else { json!({"module": {"car_table": "m/cars.json"}}) };
    module_of(app_id, version, car, &[&[("m/cars.json", cars)], files].concat(), &[], more)
}

/// What the plugin finds when the car's screen starts, and whether it is still the same file.
fn table(w: &World) -> (String, u64) {
    let file = w.root.join("car-table");
    (std::fs::read_to_string(&file).unwrap(), std::fs::metadata(&file).unwrap().ino())
}

fn view(w: &World, app_id: &str) -> Value {
    module::view(&w.core, app_id)
}

async fn settle(w: &World, app_id: &str) -> Value {
    w.until("it to be decided", |w| view(w, app_id)["busy"] == false).await;
    view(w, app_id)
}

/// Installs it, and the owner lets it do what it wants for good.
async fn put_on(w: &World, app_id: &str, packed: &[u8]) -> Value {
    let done = w.install(packed, 9).await;
    assert_eq!(done["ok"], true, "{done}");
    w.agree(app_id, "root", "always").await;
    w.until("it to begin", |w| view(w, app_id)["busy"] == true || view(w, app_id)["on"] == true || !view(w, app_id)["reason"].is_null() && view(w, app_id)["waiting"] == false).await;
    settle(w, app_id).await
}

async fn logged(w: &World, app_id: &str) -> String {
    w.system("app.logs", json!({"app_id": app_id})).await.to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_is_asked_before_the_car_is_changed() {
    let Some((w, car)) = road("asked").await else { return };
    let before = everything(&car.at(""));
    let prepare = "echo \"$EVUIOS_FIRMWARE\" >\"$EVUIOS_MODULE_FILES/usr/share/made\"";
    let packed = module_of(DEMO, "1.0.0", &car, &[("usr/share/a", "mine"), ("usr/share/new", "new")], &[("prepare", prepare), ("start", ""), ("stop", "echo so long")], json!({}));
    assert_eq!(w.install(&packed, 1).await["ok"], true);
    let v = view(&w, DEMO);
    assert_eq!((&v["on"], &v["waiting"], &v["files"]), (&json!(false), &json!(true), &json!([])), "{v}");
    let d = w.system("app.detail", json!({"app_id": DEMO})).await["result"].clone();
    assert_eq!((&d["module"]["waiting"], &d["module"]["refused"], &d["high"]), (&json!(true), &json!(false), &json!(true)));
    assert_eq!(w.system("overview", json!({})).await["result"]["wants"][0]["titles"], json!(["最高权限"]));
    assert!(notes(&car).is_empty() && everything(&car.at("")) == before);

    // The owner reads what it is about.
    let mut o = w.open(DEMO).await;
    let token = o.token.clone();
    let p = w.answer(&mut o, "every_time").await;
    assert_eq!(p["title"], "“演示”想要修改车机系统");
    assert_eq!(p["code"], "/usr/share/a\n/usr/share/new\n运行 m/prepare\n运行 m/start\n运行 m/stop");
    assert!(p["caution"].as_str().unwrap().contains("恢复原样"), "{p}");
    w.until("it to be on", |w| w.core.modules.is_on(DEMO)).await;
    assert_eq!((car.read("usr/share/a"), car.read("usr/share/new"), car.read("usr/share/made"), car.read("usr/share/b")), ("mine".into(), "new".into(), "2026.26.200.11\n".into(), "real:usr/share/b".into()));
    // `prepare` sees the car as it was, and `start` as it is now.
    assert_eq!(notes(&car), ["prepare real:usr/share/a", "start mine"]);
    let call = async |method: &str, p: Value| w.call(SITE, &token, method, p).await;
    let control = async |action: &str| call("module.control", json!({"action": action})).await;
    let files = json!([{"path": "/usr/share/a", "new": false}, {"path": "/usr/share/made", "new": true}, {"path": "/usr/share/new", "new": true}]);
    assert_eq!(call("module.status", json!({})).await["result"], json!({"on": true, "busy": false, "waiting": false, "reason": null, "files": files, "car_table": null}));
    let log = w.system("audit.list", json!({})).await.to_string();
    assert!(log.contains("修改了车机系统：/usr/share/a、/usr/share/made、/usr/share/new"), "{log}");

    // "Only this once" is over when it is off. Whoever asks for that hears of it when it is.
    let r = control("stop").await;
    assert_eq!((&r["result"]["on"], &r["result"]["files"]), (&json!(false), &json!([])), "{r}");
    assert_eq!(everything(&car.at("")), before);
    assert_eq!(notes(&car), ["stop real:usr/share/a"]);
    assert!(logged(&w, DEMO).await.contains("so long"));
    for (value, ok) in [("cancel", false), ("always", true)] {
        let (r, _) = tokio::join!(control("start"), w.answer(&mut o, value));
        assert_eq!((&r["ok"], w.core.modules.is_on(DEMO)), (&json!(ok), ok), "{r}");
    }
    notes(&car);

    // From the beginning, nobody is asked again, and it is back when that is answered.
    let r = control("restart").await;
    assert_eq!(r["result"]["on"], true, "{r}");
    assert_eq!(notes(&car), ["stop real:usr/share/a", "prepare real:usr/share/a", "start mine"]);
    assert_eq!(control("start").await["result"]["on"], true);
    assert!(notes(&car).is_empty(), "it was on already");

    // What the owner decides in the settings is done at once, both ways.
    w.agree(DEMO, "root", "deny").await;
    w.until("it to be off", |w| !w.core.modules.is_on_or_soon(DEMO)).await;
    assert_eq!(everything(&car.at("")), before);
    assert!(view(&w, DEMO)["reason"].as_str().unwrap().contains("没有允许"));
    assert_eq!(control("start").await["error"]["code"], "permission_denied");
    w.agree(DEMO, "root", "always").await;
    w.until("it to be on again", |w| w.core.modules.is_on(DEMO)).await;
    for (on, a, r) in [(false, "real:usr/share/a", json!("permission_denied")), (true, "mine", Value::Null)] {
        w.system("app.set_background", json!({"app_id": DEMO, "on": on})).await;
        settle(&w, DEMO).await;
        assert_eq!((control("start").await["error"]["code"].clone(), car.read("usr/share/a")), (r, a.into()));
    }

    // And nothing is left of it when the app goes.
    assert_eq!(w.system("app.uninstall", json!({"app_id": DEMO})).await["ok"], true);
    assert_eq!(everything(&car.at("")), before);
    assert!(names(&w.root.join("run/modules")).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn it_stays_as_long_as_nothing_about_it_changes() {
    let Some((w, car)) = road("stays").await else { return };
    let before = everything(&car.at(""));
    let v = |version: &str, text: &str, page: &str| {
        let more = json!({"store": {"changelog": page}});
        module_of(DEMO, version, &car, &[("usr/share/a", text), ("usr/share/new", "new")], &ALL, more)
    };
    let on = put_on(&w, DEMO, &v("1.0.0", "one", "")).await;
    assert_eq!(on["on"], true, "{on}");
    assert_eq!(notes(&car), ["prepare real:usr/share/a", "start one"]);
    let is_on = |w: &World| w.core.modules.is_on(DEMO);

    // `start` may well restart the car's screen, so an update of the rest is none of its business.
    assert_eq!(w.install(&v("1.1.0", "one", "neu"), 9).await["ok"], true);
    settle(&w, DEMO).await;
    assert!(is_on(&w) && notes(&car).is_empty() && car.read("usr/share/a") == "one");

    // Neither is that EvuiOS starts again, on purpose or not.
    evuios_daemon::shut_down(&w.core, true).await;
    assert_eq!(car.read("usr/share/a"), "one");
    let w = w.next().await;
    w.until("it to be found", is_on).await;
    let w = w.next().await;
    w.until("it to be found after a crash", is_on).await;
    assert!(notes(&car).is_empty() && car.read("usr/share/new") == "new");

    // But an update of it is.
    assert_eq!(w.install(&v("1.2.0", "two", ""), 9).await["ok"], true);
    settle(&w, DEMO).await;
    assert_eq!(notes(&car), ["stop real:usr/share/a", "prepare real:usr/share/a", "start two"]);

    // Somebody has been at it by hand, and it was not on any more as it should be.
    cover::take_off(&module::folder(&w.core, DEMO)).unwrap();
    let w = w.next().await;
    w.until("it to be put on again", |w| is_on(w) && car.read("usr/share/a") == "two").await;

    // Without EvuiOS the car is as it was.
    evuios_daemon::shut_down(&w.core, false).await;
    assert_eq!(everything(&car.at("")), before);
    assert!(notes(&car).ends_with(&["stop real:usr/share/a".into()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn once_goes_on_until_it_ends_whoever_starts_again() {
    let Some((w, car)) = road("once").await else { return };
    assert_eq!(w.install(&module_of(DEMO, "1.0.0", &car, &[("usr/share/a", "mine")], &ALL, json!({})), 9).await["ok"], true);
    let mut o = w.open(DEMO).await;
    w.answer(&mut o, "every_time").await;
    w.until("it to be on", |w| w.core.modules.is_on(DEMO)).await;
    let w = w.next().await;
    w.until("it to be found", |w| w.core.modules.is_on(DEMO)).await;
    // It does not end by being put on anew.
    let o = w.open(DEMO).await;
    let r = w.call(SITE, &o.token, "module.control", json!({"action": "restart"})).await;
    assert_eq!(r["result"]["on"], true, "{r}");
    module::stop(&w.core, DEMO).await;
    let w = w.next().await;
    w.until("the owner to be asked again", |w| view(w, DEMO)["waiting"] == true).await;
    assert_eq!(car.read("usr/share/a"), "real:usr/share/a");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_work_out_leaves_nothing_behind() {
    let Some((w, car)) = road("fails").await else { return };
    let before = everything(&car.at(""));
    let mine: &[(&str, &str)] = &[("usr/share/a", "mine"), ("usr/share/new", "new")];
    let fw = |list: &[&str]| json!({"module": {"firmware": list}});
    let cases = [
        // `start` has seen the change, so `stop` sees that it is gone.
        (mine, vec![("start", "echo no such thing >&2; exit 3"), ("stop", "")], json!({}), "m/start 没有做完，异常退出（3），最后说的是“no such thing”", vec!["start mine", "stop real:usr/share/a"]),
        (mine, vec![("prepare", "exit 1"), ("start", ""), ("stop", "")], json!({}), "m/prepare 没有做完，异常退出（1）", vec!["prepare real:usr/share/a"]),
        (mine, ALL.to_vec(), fw(&["2026.2", "2025.44"]), "只适用于车机系统 2026.2、2025.44，这台车是 2026.26.200.11", vec![]),
        (&[("own/x", "x")][..], ALL.to_vec(), json!({}), "车机的根目录里没有 own，也不能增加", vec!["prepare real:usr/share/a"]),
    ];
    for (i, (files, scripts, more, why, seen)) in cases.into_iter().enumerate() {
        let id = format!("community.case-{i}");
        let v = put_on(&w, &id, &module_of(&id, "1.0.0", &car, files, &scripts, more)).await;
        assert!(v["on"] == false && v["reason"].as_str().is_some_and(|r| r.contains(why)), "{id}: {v}");
        assert_eq!(notes(&car), seen, "{id}");
        assert_eq!(everything(&car.at("")), before, "{id}");
        assert!(!module::folder(&w.core, &id).exists(), "{id}");
        let told = w.core.notices.list();
        assert!(told.iter().any(|n| serde_json::to_string(n).unwrap().contains(why)), "{id}: {told:?}");
        assert!(logged(&w, &id).await.contains(why), "{id}");
    }

    // The version of the car fits, and what went wrong before is not a matter any more.
    let v = put_on(&w, "community.case-2", &module_of("community.case-2", "1.0.1", &car, mine, &ALL, fw(&["2026.26"]))).await;
    assert_eq!(v["on"], true, "{v}");
    assert!(!w.core.notices.list().iter().any(|n| serde_json::to_string(n).unwrap().contains("case-2")));
    module::stop(&w.core, "community.case-2").await;
    notes(&car);

    // Whoever switches it off does not have to wait for a program that does not end.
    assert_eq!(w.install(&module_of(DEMO, "1.0.0", &car, mine, &[("start", "sleep 100"), ("stop", "")], json!({})), 9).await["ok"], true);
    w.agree(DEMO, "root", "always").await;
    w.until("it to be at it", |_| car.read("usr/share/a") == "mine" && note(&car).exists()).await;
    assert_eq!(view(&w, DEMO)["busy"], true);
    let from = Instant::now();
    w.system("app.set_background", json!({"app_id": DEMO, "on": false})).await;
    assert!(from.elapsed() < Duration::from_secs(10), "{:?}", from.elapsed());
    assert_eq!(everything(&car.at("")), before);
    assert_eq!((notes(&car), view(&w, DEMO)["reason"].clone()), (vec!["start mine".into(), "stop real:usr/share/a".into()], json!("后台运行关着，要先在设置里打开")));
}

#[tokio::test(flavor = "multi_thread")]
async fn several_at_the_same_place_come_off_in_order() {
    let Some((w, car)) = road("several").await else { return };
    let before = everything(&car.at(""));
    let a = || car.read("usr/share/a");
    assert_eq!(put_on(&w, FIRST, &module_of(FIRST, "1.0.0", &car, &[("usr/share/a", "first"), ("usr/share/one", "1")], &[], json!({}))).await["on"], true);
    assert_eq!(put_on(&w, SECOND, &module_of(SECOND, "1.0.0", &car, &[("usr/share/a", "second"), ("usr/share/two", "2")], &[], json!({}))).await["on"], true);
    assert_eq!((a(), car.read("usr/share/one"), car.read("usr/share/two")), ("second".into(), "1".into(), "2".into()));
    assert!(logged(&w, SECOND).await.contains("改的地方有重叠"));

    // The one below goes, and the one on top is still there after that.
    w.system("app.set_background", json!({"app_id": FIRST, "on": false})).await;
    settle(&w, SECOND).await;
    assert_eq!((a(), names(&car.at("usr/share"))), ("second".into(), vec!["a".into(), "b".into(), "two".into()]));
    w.system("app.set_background", json!({"app_id": FIRST, "on": true})).await;
    settle(&w, FIRST).await;
    assert_eq!(a(), "first", "whoever comes later is on top");

    // Nobody can use the screen any more: everything goes, and only the owner can change that.
    system::hold_back(&w.core, "车机界面在 10 分钟里重启了 3 次").await;
    assert_eq!(everything(&car.at("")), before);
    let w = w.next().await;
    assert_eq!(w.system("overview", json!({})).await["result"]["safe_mode"], "车机界面在 10 分钟里重启了 3 次");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(everything(&car.at("")), before);
    w.system("mode.leave_safe", json!({})).await;
    w.until("both to be on again", |w| w.core.modules.is_on(FIRST) && w.core.modules.is_on(SECOND)).await;
    assert_eq!(names(&car.at("usr/share")), ["a", "b", "one", "two"]);

    // There is no time for each of them in turn.
    module::take_off_all(&w.core);
    assert_eq!(everything(&car.at("")), before);
}

/// Here it is just a program of that name.
#[tokio::test(flavor = "multi_thread")]
async fn when_the_cars_screen_keeps_beginning_anew_everything_ends() {
    let Some((w, car)) = road("screen").await else { return };
    let program = car.0.join("QtCar");
    std::fs::copy("/bin/sleep", &program).unwrap();
    let show = || std::process::Command::new(&program).arg("100").spawn().unwrap();
    let mut screen = show();
    w.run_as_root(DEMO, "while :; do sleep 0.05; done").await;
    w.until("its program to run", |w| w.core.native.is_running(DEMO)).await;
    let from = Instant::now();
    while w.core.safe_mode.lock().unwrap().is_none() {
        assert!(from.elapsed() < Duration::from_secs(40), "nobody cares");
        assert!(w.core.native.is_running(DEMO));
        // Longer than it takes until somebody looks again.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        screen.kill().unwrap();
        screen.wait().unwrap();
        screen = show();
    }
    let why = w.system("overview", json!({})).await["result"]["safe_mode"].clone();
    assert_eq!(why, "车机界面在 10 分钟里重启了 3 次，当时“演示”在用最高权限");
    w.until("its program to end", |w| !w.core.native.is_running(DEMO)).await;
    screen.kill().unwrap();
    screen.wait().unwrap();
    w.system("mode.leave_safe", json!({})).await;
    w.until("its program to run again", |w| w.core.native.is_running(DEMO)).await;
}

/// Whoever has a car that nobody else knows yet can say what it is made of.
#[tokio::test(flavor = "multi_thread")]
async fn it_may_bring_the_car_table_and_takes_it_away_again() {
    let Some((w, car)) = road("table").await else { return };
    let update = |version: &str| std::fs::write(car.0.join("real/etc/customer-version"), version).unwrap();
    let known = async |w: &World| w.system("platform.view", json!({})).await["result"]["car_table"].clone();
    let is_on = |w: &World| w.core.modules.is_on(DEMO);
    let ours = builtin().lines();
    update("2027.1");
    assert_eq!((&table(&w).0, known(&w).await["fits"].clone()), (&ours, json!(false)));

    let a = [("usr/share/a", "mine")];
    assert_eq!(w.install(&with_cars(DEMO, "1.0.0", &car, &cars("2027.1", "GUI_renamed"), &a), 9).await["ok"], true);
    assert_eq!((&table(&w).0, view(&w, DEMO)["car_table"].clone()), (&ours, json!(false)), "not before the owner has agreed");
    let mut o = w.open(DEMO).await;
    let p = w.answer(&mut o, "always").await;
    assert_eq!(p["code"], "/usr/share/a\n车辆对照表 m/cars.json");
    w.until("it to be on", is_on).await;
    let theirs = table(&w);
    assert!(theirs.0.contains("firmware 2027.1\n") && theirs.0.contains("act open_frunk GUI_renamed Open\n"), "{}", theirs.0);
    assert_eq!(view(&w, DEMO)["car_table"], true);
    let v = known(&w).await;
    assert_eq!((&v["fits"], &v["from"]), (&json!(true), &json!("演示")), "{v}");
    assert!(w.core.notices.list().iter().any(|n| n.text.contains("已适配车机系统 2027.1")));
    assert!(w.system("audit.list", json!({})).await.to_string().contains("修改了车机系统：车辆对照表、/usr/share/a"));

    for (on, now) in [(false, &ours), (true, &theirs.0)] {
        w.system("app.set_background", json!({"app_id": DEMO, "on": on})).await;
        settle(&w, DEMO).await;
        assert_eq!(&table(&w).0, now);
    }

    // The car reads it before EvuiOS is there again, so it stays, and is not even written once more.
    let before = table(&w);
    evuios_daemon::shut_down(&w.core, false).await;
    assert_eq!((table(&w), car.read("usr/share/a")), (before.clone(), "real:usr/share/a".into()));
    let w = w.next().await;
    w.until("it to be on after a while", is_on).await;
    assert_eq!(table(&w), before);

    // The car has got a new system, for which it is not made. Then an update is.
    update("2027.2");
    evuios_daemon::shut_down(&w.core, false).await;
    let w = w.next().await;
    w.until("it to be left out", |w| view(w, DEMO)["reason"] == "它带的车辆对照表里没有这台车的系统 2027.2").await;
    assert_eq!((table(&w).0, car.read("usr/share/a")), (ours.clone(), "real:usr/share/a".into()));
    assert_eq!(w.install(&with_cars(DEMO, "1.1.0", &car, &cars("2027.2", "VAPI_other"), &a), 9).await["ok"], true);
    w.until("the update to be on", is_on).await;
    assert!(table(&w).0.contains("firmware 2027.2\n"));
    w.system("app.uninstall", json!({"app_id": DEMO})).await;
    assert_eq!(table(&w).0, ours);

    // What the owner has agreed to only once is over when EvuiOS ends.
    assert_eq!(w.install(&with_cars(DEMO, "1.1.0", &car, &cars("2027.2", "VAPI_other"), &[]), 9).await["ok"], true);
    let mut o = w.open(DEMO).await;
    w.answer(&mut o, "every_time").await;
    w.until("it to be on once", is_on).await;
    let before = table(&w);
    assert_ne!(before.0, ours);
    let w = w.next().await;
    w.until("it to be found", is_on).await;
    assert_eq!(table(&w), before, "it has only started again");
    evuios_daemon::shut_down(&w.core, false).await;
    assert_eq!(table(&w).0, ours);
}

/// What looks at the car again can do so at once: `start` may well make the car's screen begin anew.
#[tokio::test(flavor = "multi_thread")]
async fn the_car_table_comes_before_start_and_goes_before_stop() {
    let Some((w, car)) = road("order").await else { return };
    let look = format!("grep -o GUI_renamed '{}' >>'{}' || true", w.root.join("car-table").display(), note(&car).display());
    let packed = |version: &str, start: &str| {
        let files = [("usr/share/a", "mine"), ("m/cars.json", &cars("2026.26.200.11", "GUI_renamed"))];
        module_of(DEMO, version, &car, &files, &[("start", start), ("stop", &look)], json!({"module": {"car_table": "m/cars.json"}}))
    };
    assert_eq!(put_on(&w, DEMO, &packed("1.0.0", &look)).await["on"], true);
    assert_eq!(notes(&car), ["start mine", "GUI_renamed"]);
    w.system("app.set_background", json!({"app_id": DEMO, "on": false})).await;
    settle(&w, DEMO).await;
    assert_eq!(notes(&car), ["stop real:usr/share/a"]);

    // It does not work out in the end.
    w.system("app.set_background", json!({"app_id": DEMO, "on": true})).await;
    settle(&w, DEMO).await;
    assert_eq!(w.install(&packed("1.1.0", &format!("{look}; exit 3")), 9).await["ok"], true);
    w.until("it to fail", |w| view(w, DEMO)["reason"].as_str().is_some_and(|r| r.starts_with("m/start 没有做完"))).await;
    assert_eq!(notes(&car), ["start mine", "GUI_renamed", "stop real:usr/share/a", "start mine", "GUI_renamed", "stop real:usr/share/a"]);
    assert_eq!(table(&w).0, builtin().lines());
}

/// A mistake in it hits the car's own screen. That must not happen again and again, and nobody else is
/// to suffer from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_car_table_that_the_screen_does_not_stand_goes_with_its_module() {
    let Some((w, car)) = road("crash").await else { return };
    for (id, trunk) in [(FIRST, "VAPI_first"), (SECOND, "VAPI_second")] {
        let v = put_on(&w, id, &with_cars(id, "1.0.0", &car, &cars("2026.26.200.11", trunk), &[])).await;
        assert_eq!(v["on"], true, "{v}");
        assert!(table(&w).0.contains(trunk), "whoever comes later is on top");
    }
    assert_eq!(put_on(&w, DEMO, &module_of(DEMO, "1.0.0", &car, &[("usr/share/a", "mine")], &[], json!({}))).await["on"], true);
    assert_eq!((view(&w, FIRST)["car_table"].clone(), view(&w, SECOND)["car_table"].clone(), view(&w, DEMO)["car_table"].clone()), (json!(false), json!(true), json!(null)));

    // The plugin has seen the screen crash twice, and has left the table out.
    let mut plugin = tokio::net::UnixStream::connect(w.root.join("run/vehicle.sock")).await.unwrap();
    plugin.write_all(b"{\"type\":\"hello\",\"table\":1,\"source\":\"fallback\",\"missing\":[],\"actions\":[]}\n").await.unwrap();
    let mut said = String::new();
    BufReader::new(&mut plugin).read_line(&mut said).await.unwrap();
    assert_eq!(said, "{\"cmd\":\"table\"}\n", "to look at the next one");
    assert!(table(&w).0.contains("VAPI_first"), "the one before it is back");
    let has_given_up = |w: &World, id: &str| !w.core.modules.is_on_or_soon(id) && w.core.settings.read(|s| s.background_off.contains(id));
    w.until("the app to be off", |w| has_given_up(w, SECOND)).await;
    let told = w.core.notices.list();
    assert!(told.iter().any(|n| n.app_id == SECOND && n.text.contains("反复重启，已停用")), "{told:?}");
    assert!(w.system("audit.list", json!({})).await.to_string().contains("它带的车辆对照表让车机界面反复重启"));

    // Here the screen only begins anew, and nobody says why.
    let program = car.0.join("QtCar");
    std::fs::copy("/bin/sleep", &program).unwrap();
    let show = || std::process::Command::new(&program).arg("100").spawn().unwrap();
    let mut screen = show();
    let from = Instant::now();
    while !has_given_up(&w, FIRST) {
        assert!(from.elapsed() < Duration::from_secs(60), "nobody cares");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        screen.kill().unwrap();
        screen.wait().unwrap();
        screen = show();
    }
    screen.kill().unwrap();
    screen.wait().unwrap();
    assert_eq!(table(&w).0, builtin().lines());
    assert!(w.core.modules.is_on(DEMO) && w.core.safe_mode.lock().unwrap().is_none());

    // The owner may try it again.
    w.system("app.set_background", json!({"app_id": SECOND, "on": true})).await;
    settle(&w, SECOND).await;
    assert!(table(&w).0.contains("VAPI_second"));
}

/// The program needs what the module puts there, and one word of the owner covers both.
#[tokio::test(flavor = "multi_thread")]
async fn the_program_of_the_app_comes_after_it() {
    let Some((w, car)) = road("program").await else { return };
    let notes_to = note(&car).display().to_string();
    let start = format!("sleep 0.5; echo later >>'{notes_to}'");
    let run = format!("#!/bin/bash\necho \"run $(cat '{}')\" >>'{notes_to}'\nwhile :; do sleep 0.05; done\n", car.at("usr/share/a").display());
    let more = json!({"native": {"service": "m/run", "root": true}});
    let packed = module_of(DEMO, "1.0.0", &car, &[("usr/share/a", "mine"), ("m/run", &run)], &[("start", &start)], more);
    assert_eq!(w.install(&packed, 9).await["ok"], true);
    let mut o = w.open(DEMO).await;
    let p = w.answer(&mut o, "every_time").await;
    assert_eq!(p["title"], "“演示”想要修改车机系统，并使用最高权限");
    w.until("both to be there", |w| w.core.modules.is_on(DEMO) && w.core.native.is_running(DEMO) && std::fs::read_to_string(note(&car)).is_ok_and(|n| n.contains("run"))).await;
    assert_eq!(notes(&car), ["start mine", "later", "run mine"]);
    // Its program can be stopped and started without another word, as long as the module is there.
    for action in ["stop", "start"] {
        let r = w.call(SITE, &o.token, "native.control", json!({"action": action})).await;
        assert_eq!(r["ok"], true, "{r}");
    }
    w.until("it to run again", |w| w.core.native.is_running(DEMO)).await;
    store::halt(&w.core, DEMO).await;
    assert!(!w.core.consent.is_once(DEMO));
}
