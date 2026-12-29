//! 在后台记录每次行驶和每次停车。只存在车上，按月份保存。
mod evuios;
use evuios::*;
use serde::{Deserialize, Serialize};

const TICK: &str = "tick";
const MINUTE: i64 = 60_000;
/// 停车不到这么久又开走，算同一次行驶：等人、买东西、过收费站。
const SHORT_STOP: i64 = 5 * MINUTE;
/// 停车不到这么久，不单独记录掉电。
const MIN_PARK: i64 = 60 * MINUTE;
/// 短于这个距离的不记，例如在车位里挪车。
const MIN_KM: f64 = 0.3;
/// 这么久没有任何消息，说明车辆休眠过或 EvuiOS 重启过，中间的路程不能靠猜。
const MAX_GAP: i64 = 3 * MINUTE;

/// 一条记录。`end` 是最后一次确认的时间，不是推测的时间。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Entry {
    kind: Kind,
    start: i64,
    end: i64,
    soc_start: Option<f64>,
    soc_end: Option<f64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    km: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    top_speed: f64,
    /// 行驶中：最近一次停下的时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stopped: Option<i64>,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    #[default]
    Park,
    Trip,
}

#[derive(Default)]
struct Trips {
    /// 读到上次保存的内容之前不处理车辆状态，避免把它覆盖掉。
    ready: bool,
    open: Option<Entry>,
    speed: Option<f64>,
    seen: i64,
    /// 等待写入的记录，逐条写，保证先读后写不会互相覆盖。
    queue: Vec<Entry>,
    writing: bool,
    /// 最近一次提供给其他应用的读数，和提供的时间。
    told: Value,
    told_at: i64,
}

impl Plugin for Trips {
    fn start(&mut self, host: &mut Host<Self>) {
        host.send("timer.set", json!({"id": TICK, "every_s": 60}));
        host.call("storage.get", json!({"key": "open"}), |me, host, r| {
            me.open = r.ok().and_then(|v| serde_json::from_value(v["value"].clone()).ok());
            me.seen = me.open.as_ref().map_or_else(|| host.now_ms(), |e| e.end);
            me.ready = true;
        });
    }

    fn event(&mut self, host: &mut Host<Self>, event: Event) {
        match event {
            Event::Vehicle(car) if self.ready => {
                self.vehicle(host, &car);
                self.tell(host);
            }
            Event::Timer(id) if id == TICK && self.ready => {
                let now = host.now_ms();
                self.drive_on(now);
                let _ = self.end_trip(host, now, None);
                self.save_open(host);
                self.tell(host);
            }
            Event::Message(m) if m["ask"] == "open" => host.to_page(json!({"open": self.open})),
            _ => {}
        }
    }
}

impl Trips {
    /// 给自动化和其他应用用：开了多久、开了多远、停车掉了多少电。
    fn tell(&mut self, host: &mut Host<Self>) {
        let Some(e) = &self.open else { return };
        let now = host.now_ms();
        let trip = e.kind == Kind::Trip;
        let lost = e.soc_start.zip(e.soc_end).filter(|_| !trip).map(|(a, b)| (a - b).max(0.0).round());
        let values = json!({
            "trip_minutes": if trip { (e.end - e.start) / MINUTE } else { 0 },
            "trip_km": if trip { e.km.floor() } else { 0.0 },
            "parked_loss": if trip { Some(0.0) } else { lost },
        });
        if values != self.told || now - self.told_at >= MINUTE {
            host.publish(values.clone());
            (self.told, self.told_at) = (values, now);
        }
    }

    /// 从上次消息到现在按上次的车速行驶。车速变化时才有消息，所以这是准确的，不是估计。
    fn drive_on(&mut self, now: i64) {
        let passed = now - self.seen;
        self.seen = now;
        let Some(e) = self.open.as_mut().filter(|e| e.kind == Kind::Trip) else { return };
        if let Some(v) = self.speed.filter(|_| (0..=MAX_GAP).contains(&passed)) {
            e.km += v * passed as f64 / 3_600_000.0;
            e.end = now;
        }
    }

    fn vehicle(&mut self, host: &mut Host<Self>, car: &VehicleState) {
        let now = host.now_ms();
        self.drive_on(now);
        self.speed = car.speed.value;
        // 读不到挡位时什么都不改变，等下一次明确的消息。
        let Some(gear) = car.gear.value.as_deref() else { return };
        let soc = car.soc.value;
        let parked = car.parked;
        let moving = gear != "park";

        let ended_trip = self.end_trip(host, now, soc);
        match &mut self.open {
            Some(e) if e.kind == Kind::Trip => {
                e.soc_end = soc.or(e.soc_end);
                e.soc_start = e.soc_start.or(soc);
                e.top_speed = e.top_speed.max(self.speed.unwrap_or(0.0));
                if moving {
                    if e.stopped.take().is_some() {
                        self.save_open(host);
                    }
                } else if parked && e.stopped.is_none() {
                    e.stopped = Some(now);
                    self.save_open(host);
                }
            }
            Some(e) if !moving => {
                e.end = now;
                e.soc_end = soc.or(e.soc_end);
                e.soc_start = e.soc_start.or(soc);
                if ended_trip {
                    self.save_open(host);
                }
            }
            _ => {
                if let Some(mut park) = self.open.take() {
                    park.end = now;
                    park.soc_end = soc.or(park.soc_end);
                    self.close(host, park);
                }
                let kind = if moving { Kind::Trip } else { Kind::Park };
                self.open = Some(Entry { kind, start: now, end: now, soc_start: soc, soc_end: soc, ..Entry::default() });
                self.save_open(host);
            }
        }
    }

    /// 超过短暂停留的时间还没开走，行驶到停下那一刻为止，之后算停车。
    fn end_trip(&mut self, host: &mut Host<Self>, now: i64, soc: Option<f64>) -> bool {
        let over = self.open.as_ref().and_then(|e| e.stopped.filter(|s| e.kind == Kind::Trip && now - s >= SHORT_STOP));
        let Some(at) = over else { return false };
        let trip = self.open.take().unwrap_or_default();
        let parked_soc = trip.soc_end;
        self.close(host, Entry { end: at, stopped: None, ..trip });
        self.open = Some(Entry { kind: Kind::Park, start: at, end: now, soc_start: parked_soc, soc_end: soc.or(parked_soc), ..Entry::default() });
        true
    }

    fn save_open(&mut self, host: &mut Host<Self>) {
        if let Some(e) = &self.open {
            host.send("storage.set", json!({"key": "open", "value": e}));
        }
    }

    fn close(&mut self, host: &mut Host<Self>, e: Entry) {
        let keep = match e.kind {
            Kind::Trip => e.km >= MIN_KM,
            Kind::Park => e.end - e.start >= MIN_PARK,
        };
        if keep {
            self.queue.push(e);
            self.write(host);
        }
    }

    fn write(&mut self, host: &mut Host<Self>) {
        if self.writing || self.queue.is_empty() {
            return;
        }
        self.writing = true;
        let e = self.queue.remove(0);
        let key = month_key(e.start);
        host.call("storage.get", json!({"key": key}), move |me, host, r| {
            // 读取失败时不能当作空的，否则会盖掉整个月。
            let old = match r {
                Ok(v) => v["value"].as_array().cloned().unwrap_or_default(),
                Err(err) => {
                    host.warn(&format!("记录没有写入：{}", err.message));
                    me.writing = false;
                    return;
                }
            };
            let all: Vec<Value> = old.into_iter().chain([json!(e)]).collect();
            host.call("storage.set", json!({"key": key, "value": all}), |me, host, r| {
                if let Err(err) = r {
                    host.warn(&format!("记录没有写入：{}", err.message));
                }
                me.writing = false;
                host.to_page(json!({"changed": true}));
                me.write(host);
            });
        });
    }
}

/// `log-2026-12`，按世界时划分月份，页面会按本地时间重新归类。
fn month_key(ms: i64) -> String {
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mp = (5 * (doe - (365 * yoe + yoe / 4 - yoe / 100)) + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("log-{:04}-{m:02}", yoe + era * 400 + i64::from(m <= 2))
}

export!(Trips);

#[cfg(test)]
mod tests {
    use super::*;

    /// 一台假的车和一份假的存储。
    #[derive(Default)]
    struct Car {
        run: Runner<Trips>,
        store: std::collections::BTreeMap<String, Value>,
    }

    impl Car {
        fn start(at: i64) -> Self {
            let mut c = Self::default();
            testing::NOW.set(at);
            testing::sent();
            c.run.start();
            c.settle();
            c
        }
        fn settle(&mut self) {
            loop {
                let calls = testing::sent();
                if calls.is_empty() {
                    return;
                }
                for c in calls {
                    let key = c["params"]["key"].as_str().unwrap_or_default().to_owned();
                    let r = match c["method"].as_str().unwrap() {
                        "storage.get" => json!({"value": self.store.get(&key)}),
                        "storage.set" => {
                            self.store.insert(key, c["params"]["value"].clone());
                            json!({})
                        }
                        _ => json!({}),
                    };
                    self.run.reply(&c, r);
                }
            }
        }
        fn after(&mut self, minutes: i64, gear: &str, speed: f64, soc: f64) {
            for _ in 0..minutes {
                testing::NOW.set(testing::NOW.get() + MINUTE);
                self.run.event("timer", json!({"id": TICK}));
            }
            self.run.vehicle(gear, speed, soc);
            self.settle();
        }
        fn log(&self) -> Vec<Entry> {
            self.store.iter().filter(|(k, _)| k.starts_with("log-")).flat_map(|(_, v)| serde_json::from_value::<Vec<Entry>>(v.clone()).unwrap()).collect()
        }
    }

    const START: i64 = 1_798_000_000_000;

    #[test]
    fn a_drive_with_a_short_stop_is_one_trip_and_the_night_is_one_park() {
        let mut c = Car::start(START);
        c.after(0, "park", 0.0, 80.0);
        c.after(90, "drive", 0.0, 80.0);
        c.after(1, "drive", 60.0, 80.0);
        c.after(30, "drive", 0.0, 74.0); // 30 公里
        c.after(0, "park", 0.0, 74.0);
        c.after(3, "drive", 60.0, 74.0); // 只停了 3 分钟
        c.after(10, "park", 0.0, 72.0); // 又 10 公里
        c.after(600, "park", 0.0, 69.0);
        c.after(1, "drive", 20.0, 69.0);
        let log = c.log();
        assert_eq!(log.len(), 3, "{log:?}");
        assert_eq!((log[0].kind, log[0].soc_start), (Kind::Park, Some(80.0)));
        assert_eq!(log[1].kind, Kind::Trip);
        assert!((log[1].km - 40.0).abs() < 0.01, "{}", log[1].km);
        assert_eq!((log[1].soc_start, log[1].soc_end, log[1].top_speed), (Some(80.0), Some(72.0), 60.0));
        assert_eq!((log[2].kind, log[2].soc_start, log[2].soc_end), (Kind::Park, Some(72.0), Some(69.0)));
        assert_eq!(log[2].start, log[1].end);
    }

    #[test]
    fn distance_is_not_made_up_while_nobody_was_watching() {
        let mut c = Car::start(START);
        c.after(0, "drive", 100.0, 50.0);
        c.after(6, "drive", 100.0, 49.0); // 10 公里
        // 插件被重启，一小时后才恢复。
        let store = std::mem::take(&mut c.store);
        let mut c = Car { run: Runner::default(), store };
        testing::NOW.set(START + 66 * MINUTE);
        testing::sent();
        c.run.start();
        c.settle();
        c.after(0, "drive", 100.0, 40.0);
        c.after(3, "park", 0.0, 39.0);
        c.after(10, "park", 0.0, 39.0);
        let log = c.log();
        assert_eq!(log.len(), 1);
        assert!((log[0].km - 15.0).abs() < 0.01, "{}", log[0].km);
    }

    #[test]
    fn others_can_read_how_long_we_drive_and_what_parking_costs() {
        let mut c = Car::start(START);
        c.after(0, "drive", 60.0, 80.0);
        c.after(125, "drive", 60.0, 60.0);
        assert_eq!(c.run.plugin.told, json!({"trip_minutes": 125, "trip_km": 125.0, "parked_loss": 0.0}));
        c.after(0, "park", 0.0, 60.0);
        c.after(10, "park", 0.0, 60.0);
        c.after(600, "park", 0.0, 54.0);
        assert_eq!(c.run.plugin.told, json!({"trip_minutes": 0, "trip_km": 0.0, "parked_loss": 6.0}));
    }

    #[test]
    fn unknown_values_change_nothing_and_moving_within_a_spot_is_not_a_trip() {
        let mut c = Car::start(START);
        c.after(0, "park", 0.0, 60.0);
        c.run.event("vehicle.state.changed", json!({"gear": {"value": null}, "speed": {"value": null}}));
        assert_eq!(c.run.plugin.open.as_ref().unwrap().kind, Kind::Park);
        c.after(1, "reverse", 3.0, 60.0);
        c.after(1, "park", 0.0, 60.0);
        c.after(10, "park", 0.0, 60.0);
        assert!(c.log().is_empty());
        assert_eq!(month_key(START), "log-2026-12");
        assert_eq!(month_key(951_782_400_000), "log-2000-02");
    }

    #[test]
    fn saves_park_immediately_when_vehicle_event_ends_trip_before_next_tick() {
        let mut c = Car::start(START);
        c.after(0, "drive", 60.0, 80.0);
        c.after(10, "park", 0.0, 78.0); // 10 km, stopped at START + 10m
        // 5 minutes + 10 seconds pass without timer tick firing yet; vehicle reports parked SOC update.
        testing::NOW.set(START + 15 * MINUTE + 10_000);
        c.run.vehicle("park", 0.0, 78.0);
        c.settle();
        let saved_open: Entry = serde_json::from_value(c.store["open"].clone()).unwrap();
        assert_eq!(saved_open.kind, Kind::Park);
        assert_eq!(c.log().len(), 1);

        // Restart plugin immediately; finished trip must not be double-counted.
        let store = std::mem::take(&mut c.store);
        let mut c2 = Car { run: Runner::default(), store };
        c2.run.start();
        c2.settle();
        c2.after(1, "park", 0.0, 78.0);
        assert_eq!(c2.log().len(), 1);
    }
}
