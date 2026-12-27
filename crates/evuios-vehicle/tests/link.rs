//! The service against a stand-in for the plugin, over a real socket.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use evuios_api::FeatureReason;
use evuios_vehicle::{Gear, Outcome, VehicleService};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

struct Car {
    rd: Lines<BufReader<OwnedReadHalf>>,
    wr: OwnedWriteHalf,
}

impl Car {
    async fn connect(dir: &std::path::Path) -> Self {
        let (rd, wr) = UnixStream::connect(dir.join("v.sock")).await.unwrap().into_split();
        Self { rd: BufReader::new(rd).lines(), wr }
    }
    async fn send(&mut self, v: Value) {
        self.wr.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(2), self.rd.next_line()).await.expect("no command");
        serde_json::from_str(&line.unwrap().unwrap()).unwrap()
    }
    async fn telemetry(&mut self, gear: &str, speed: Option<u16>) {
        self.send(json!({"type": "telemetry", "gear": gear, "speed_kph": speed, "battery_soc_percent": 70,
            "day_mode": null, "display_on": true, "display_off_seconds": 0, "vin": "", "lat_e6": 0, "lon_e6": 0}))
            .await;
    }
}

fn setup() -> (Arc<VehicleService>, PathBuf) {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = PathBuf::from(format!("/tmp/evv-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    let v = VehicleService::new(dir.join("ledger.json"));
    v.listen(&dir.join("v.sock")).unwrap();
    (v, dir)
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(4), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn silence_and_disconnects_lock_within_three_seconds() {
    let (v, dir) = setup();
    assert_eq!(v.unavailable("vehicle.body"), Some(FeatureReason::PluginNotConnected));
    let mut car = Car::connect(&dir).await;
    car.telemetry("park", Some(0)).await;
    until("parked", || v.is_parked()).await;
    assert_eq!(v.unavailable("vehicle.body"), None);
    assert_eq!(v.unavailable("vehicle.vin"), Some(FeatureReason::SignalMissing));

    // Waiting for changes must notice the silence without any message arriving.
    let mut w = v.watch();
    w.borrow_and_update();
    let t = Instant::now();
    tokio::time::timeout(Duration::from_secs(3), w.changed()).await.expect("no change after silence").unwrap();
    assert!(t.elapsed() < Duration::from_secs(3) && !v.is_parked());

    car.telemetry("park", Some(0)).await;
    until("parked again", || v.is_parked()).await;
    car.telemetry("park", None).await;
    until("speed unreadable", || !v.is_parked()).await;
    car.telemetry("park", Some(0)).await;
    until("parked again", || v.is_parked()).await;
    drop(car);
    until("disconnected", || !v.is_parked() && !v.snapshot().connected).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn every_command_ends_with_what_the_car_said() {
    let (v, dir) = setup();
    assert_eq!(v.body("open_frunk").await, Outcome::Offline);
    let mut car = Car::connect(&dir).await;
    car.telemetry("drive", Some(30)).await;
    until("driving", || v.snapshot().gear == Some(Gear::Drive)).await;
    assert_eq!(v.body("open_frunk").await, Outcome::Rejected { reason: "interlock_not_parked".into() });
    car.telemetry("park", Some(0)).await;
    until("parked", || v.is_parked()).await;

    // Answers arrive in the wrong order, one for a command nobody sent.
    let (a, b, ()) = tokio::join!(v.body("open_frunk"), v.body("close_windows"), async {
        let (x, y) = (car.next().await, car.next().await);
        assert_eq!((x["action"].as_str(), y["action"].as_str()), (Some("open_frunk"), Some("close_windows")));
        car.send(json!({"type": "body_ack", "ok": true, "id": "c999"})).await;
        car.send(json!({"type": "body_ack", "ok": false, "id": y["id"], "reason": "signal_unavailable"})).await;
        car.send(json!({"type": "body_ack", "ok": true, "id": x["id"], "action": "open_frunk"})).await;
    });
    assert_eq!((a, b), (Outcome::Written, Outcome::Rejected { reason: "signal_unavailable".into() }));

    // Older plugin without ids.
    let (a, ()) = tokio::join!(v.body("lock_doors"), async {
        car.next().await;
        car.send(json!({"type": "body_ack", "ok": true, "action": "lock_doors"})).await;
    });
    assert_eq!(a, Outcome::Written);

    let t = Instant::now();
    let (a, _) = tokio::join!(v.body("lock_doors"), async {
        car.next().await;
        drop(car);
    });
    assert_eq!(a, Outcome::Timeout, "the connection broke, so nobody knows");
    assert!(t.elapsed() < Duration::from_secs(1));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn changed_settings_are_undone_even_across_restarts() {
    let (v, dir) = setup();
    let mut car = Car::connect(&dir).await;
    until("connected", || v.snapshot().connected).await;
    assert_eq!(v.set("a.x", "VAPI_doorLockCommand", "Unlock").await, Outcome::Rejected { reason: "not_writable".into() });
    let ack = |prev: &str, now: &str| json!({"type": "dv_ack", "ok": true, "key": "GUI_otaBlocked", "prev": prev, "prev_known": true, "now": now, "now_known": true});
    let (o, ()) = tokio::join!(v.set("a.x", "GUI_otaBlocked", "true"), async {
        assert_eq!(car.next().await, json!({"cmd": "set_dv", "key": "GUI_otaBlocked", "value": "true"}), "refused writes never leave");
        car.send(ack("false", "true")).await;
    });
    assert_eq!(o, Outcome::Confirmed);
    assert_eq!(v.changed_by("GUI_otaBlocked").as_deref(), Some("a.x"));
    assert_eq!(v.set("b.y", "GUI_otaBlocked", "true").await, Outcome::Rejected { reason: "held_by:a.x".into() });

    // The app goes away while the car is asleep, then the platform restarts.
    drop(car);
    until("disconnected", || !v.snapshot().connected).await;
    v.release("a.x");
    drop(v);
    let v = VehicleService::new(dir.join("ledger.json"));
    v.listen(&dir.join("v.sock")).unwrap();
    let mut car = Car::connect(&dir).await;
    assert_eq!(car.next().await, json!({"cmd": "set_dv", "key": "GUI_otaBlocked", "value": "false"}));
    assert!(std::fs::read_to_string(dir.join("ledger.json")).unwrap().contains("GUI_otaBlocked"), "kept until confirmed");
    car.send(ack("true", "false")).await;
    until("undone", || std::fs::read_to_string(dir.join("ledger.json")).unwrap() == "{}").await;
    std::fs::remove_dir_all(dir).unwrap();
}

/// A late answer to a timed-out write must not count for the next one.
#[tokio::test]
async fn a_late_answer_is_not_mistaken_for_the_next() {
    let (v, dir) = setup();
    let mut car = Car::connect(&dir).await;
    until("connected", || v.snapshot().connected).await;
    let (o, _) = tokio::join!(v.set("a.x", "GUI_otaBlocked", "true"), car.next());
    assert_eq!(o, Outcome::Timeout);
    let (o, ()) = tokio::join!(v.set("a.x", "GUI_otaBlocked", "false"), async {
        car.next().await;
        car.send(json!({"type": "dv_ack", "ok": true, "key": "GUI_otaBlocked", "prev": "false", "prev_known": true})).await;
        car.send(json!({"type": "dv_ack", "ok": false, "key": "GUI_otaBlocked", "reason": "dv_not_found"})).await;
    });
    assert_eq!(o, Outcome::Rejected { reason: "dv_not_found".into() });
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn the_plugin_says_what_this_car_can_do() {
    let (v, dir) = setup();
    let mut car = Car::connect(&dir).await;
    car.telemetry("park", Some(0)).await;
    until("parked", || v.is_parked()).await;
    assert_eq!(v.unavailable("vehicle.body.open_frunk"), None, "older plugins do not say");
    let hello = |actions: Value| json!({"type": "hello", "table": 3, "source": "update", "missing": ["soc"], "actions": actions});
    car.send(hello(json!(["close_windows"]))).await;
    until("hello", || v.hello().is_some()).await;
    assert_eq!(v.unavailable("vehicle.body.open_frunk"), Some(FeatureReason::SignalMissing));
    assert_eq!((v.unavailable("vehicle.body.close_windows"), v.unavailable("vehicle.body")), (None, None));
    v.table_changed();
    assert_eq!(car.next().await, json!({"cmd": "table"}));
    assert_eq!(v.hello().unwrap().source, "update");
    // It has given up a table, and that says nothing about the one that takes its place.
    let source = || v.hello().unwrap().source;
    car.send(json!({"type": "hello", "table": 1, "source": "fallback", "missing": [], "actions": []})).await;
    until("a table to be given up", || source() == "fallback").await;
    v.table_changed();
    assert_eq!((car.next().await, source()), (json!({"cmd": "table"}), "builtin".into()));
    car.send(hello(json!([]))).await;
    until("nothing works", || v.unavailable("vehicle.body") == Some(FeatureReason::SignalMissing)).await;
    drop(car);
    until("disconnected", || v.hello().is_none()).await;
    assert_eq!(v.unavailable("vehicle.body.close_windows"), Some(FeatureReason::PluginNotConnected));
    std::fs::remove_dir_all(dir).unwrap();
}
