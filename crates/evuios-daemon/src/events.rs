//! Tells pages and programs what changed, as server-sent events. The connection doubles as the sign of
//! life by which EvuiOS knows that a page is still open.

use std::sync::Arc;
use std::time::{Duration, Instant};

use evpkg_spec::Cap;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::api::{self, Caller};
use crate::bus::{Event, Missed, To};
use crate::core::Core;
use crate::http::{self, Request, closed};
use crate::{devices, media, provided};

const PING: Duration = Duration::from_secs(10);
const VEHICLE_EVERY: Duration = Duration::from_millis(250);

/// A page that stopped reading must not keep this task forever.
async fn write(s: &mut TcpStream, lines: &str) -> bool {
    matches!(tokio::time::timeout(PING, s.write_all(lines.as_bytes())).await, Ok(Ok(())))
}

async fn say(s: &mut TcpStream, name: &str, data: &Value) -> bool {
    write(s, &format!("data: {}\n\n", json!({"name": name, "data": data}))).await
}

async fn pass_on(s: &mut TcpStream, e: &Event) -> bool {
    write(s, &format!("id: {}\ndata: {}\n\n", e.seq, json!({"name": e.name, "data": e.data}))).await
}

/// Tells the browser up to where it has heard everything. It repeats the number when it comes back.
async fn heard(s: &mut TcpStream, seq: u64) -> bool {
    write(s, &format!("id: {seq}\n\n")).await
}

/// The browser would wait three seconds before it comes back.
const COME_BACK_SOON: &str = "retry: 400\n\n";

fn last_heard(req: &Request) -> Option<u64> {
    req.header("last-event-id")?.parse().ok()
}

/// Some things are of use only at once: a key pressed a while ago, a job nobody waits for any more.
fn too_late(core: &Core, e: &Event) -> bool {
    match e.name {
        "media.key" => e.at.elapsed() > Duration::from_secs(2),
        "actions.run" => !provided::waits(core, e.data["run"].as_str().unwrap_or_default()),
        _ => false,
    }
}

/// Sends an app everything that can be looked up again. The car's state follows on its own.
async fn catch_up(s: &mut TcpStream, core: &Core, app_id: &str) -> bool {
    let Some(m) = core.apps.manifest(app_id) else { return false };
    let settings = json!(core.settings.read(|s| s.values_for(&m)));
    say(s, "permission.changed", &core.grants_view(&m)).await
        && say(s, "settings.changed", &settings).await
        && say(s, "devices.changed", &devices::view(core, &m)).await
        && say(s, "events.missed", &json!({})).await
}

/// What happens, for an app's page or its program.
pub async fn app(s: &mut TcpStream, req: &Request, core: &Arc<Core>, who: Caller) {
    let page = who.session.as_deref();
    let closed_page = || page.is_some_and(|t| core.sessions.get(t).is_none());
    let extra = if page.is_some() { http::ANY_ORIGIN } else { "" };
    if closed_page() {
        return http::send_json(s, 401, extra, &json!({"error": "session_expired"})).await;
    }
    // First of all: once a page knows that it is connected, it does not look for itself any more.
    let since = core.bus.listen_since(last_heard(req));
    if http::start_stream(s, "text/event-stream", extra).await.is_err() {
        return;
    }
    let app_id = who.app_id.clone();
    let (mut bus, mut seq) = (since.bus, since.now);
    let mut car = core.vehicle.watch();
    let mut car_due = true;
    let mut last = None;
    let mut features = core.features();
    let mut tick = tokio::time::interval(VEHICLE_EVERY);
    let mut ping = tokio::time::interval(PING);
    if let Some(t) = page {
        let _ = core.sessions.in_use_or_wait(t).await;
    }
    let mine = |e: &Event| match &e.to {
        To::Session(t) => Some(t.as_str()) == page,
        To::Readers(method) => core.apps.manifest(&app_id).is_some_and(|m| api::may(core, &m, method, &Value::Null, &who)),
        to => to.is_for(&app_id, who.ctx),
    };
    if !write(s, COME_BACK_SOON).await {
        return;
    }
    for e in since.events.iter().filter(|e| mine(e)) {
        if !too_late(core, e) && !pass_on(s, e).await {
            return;
        }
    }
    if since.missed && !catch_up(s, core, &app_id).await || !heard(s, seq).await {
        return;
    }
    loop {
        tokio::select! {
            () = closed(s) => return,
            e = bus.recv() => match e {
                Ok(e) => {
                    seq = e.seq;
                    if mine(&e) {
                        if !pass_on(s, &e).await {
                            return;
                        }
                        if e.name == "permission.changed" {
                            car_due = true;
                            last = None;
                        }
                    }
                }
                Err(Missed) => {
                    // The safest answer is the current state of everything.
                    if !catch_up(s, core, &app_id).await {
                        return;
                    }
                    car_due = true;
                    last = None;
                }
            },
            Ok(()) = car.changed() => car_due = true,
            _ = tick.tick() => {
                if closed_page() {
                    say(s, "session.expired", &json!({})).await;
                    return;
                }
                if !car_due {
                    continue;
                }
                car_due = false;
                let now = core.features();
                if now != features {
                    features = now;
                    if !say(s, "vehicle.availability.changed", &features).await {
                        return;
                    }
                }
                let snap = car.borrow_and_update().clone();
                if last.as_ref().is_some_and(|l| snap.same_values(l)) {
                    continue;
                }
                let Some(m) = core.apps.manifest(&app_id) else { return };
                if m.declares(Cap::VehicleState) && api::may(core, &m, "vehicle.state.get", &Value::Null, &who) {
                    if !say(s, "vehicle.state.changed", &snap.to_api(Instant::now())).await {
                        return;
                    }
                    last = Some(snap);
                }
            }
            _ = ping.tick() => {
                if !heard(s, seq).await {
                    return;
                }
            }
        }
    }
}

/// What the shell and the store need to know about the car.
pub fn car_view(core: &Core) -> Value {
    let s = core.vehicle.snapshot();
    let now = Instant::now();
    let fresh = s.is_fresh(now);
    let mut ext = serde_json::Map::new();
    if fresh {
        for k in [
            "drive_power_kw",
            "battery_temp_c",
            "lv_battery_v",
            "est_range_km",
            "rated_range_km",
            "charging_state",
            "charge_power_kw",
            "inside_temp_c",
            "outside_temp_c",
            "tire_fl_bar",
            "tire_fr_bar",
            "tire_rl_bar",
            "tire_rr_bar",
        ] {
            if let Some(v) = s.extended.get(k) {
                ext.insert(k.to_owned(), v.clone());
            }
        }
    }
    json!({
        "connected": s.connected,
        "gear": s.live_gear(now),
        "parked": s.is_parked(now),
        "stationary": s.is_stationary_safe(now),
        "drive_rail_on": s.cabin.drive_rail_on.filter(|_| fresh),
        "driving": s.is_driving(),
        "soc": s.soc_percent.filter(|_| fresh),
        "speed": s.speed_kph.filter(|_| fresh),
        "sentry": s.sentry.filter(|_| fresh),
        "driver_alert": s.driver_alert == Some(true) && fresh,
        "extended": ext,
    })
}

/// `/api/v2/system/events` for EvuiOS's own pages. `unlocked` is asked again and again, so that a
/// page left open does not outlive the owner's lock.
pub async fn system(s: &mut TcpStream, req: &Request, core: &Arc<Core>, page: &str, unlocked: impl Fn() -> bool) {
    if !core.sessions.page_exists(page) {
        return http::send_json(s, 401, "", &json!({"error": "page_expired"})).await;
    }
    let (_open, since) = (core.sessions.connect(page), core.bus.listen_since(last_heard(req)));
    if http::start_stream(s, "text/event-stream", "").await.is_err() {
        return;
    }
    let (mut bus, mut seq) = (since.bus, since.now);
    let mut car = core.vehicle.watch();
    let mine = |e: &Event| matches!(e.to, To::System | To::Everyone);
    if !write(s, COME_BACK_SOON).await {
        return;
    }
    // Questions and notices follow as a whole.
    for e in since.events.iter().filter(|e| mine(e) && !e.name.starts_with("prompt") && !e.name.starts_with("notice")) {
        if !pass_on(s, e).await {
            return;
        }
    }
    if since.missed && !say(s, "state.changed", &json!({})).await {
        return;
    }
    let start = json!({"prompts": core.prompts.open(), "notices": core.notices.list(), "car": car_view(core), "light": core.is_light(), "filming": media::filming(core), "watching": media::watching(core)});
    if !say(s, "hello", &start).await || !heard(s, seq).await {
        return;
    }
    let mut last = car_view(core);
    let mut tick = tokio::time::interval(VEHICLE_EVERY);
    let mut ping = tokio::time::interval(PING);
    let mut car_due = false;
    loop {
        tokio::select! {
            () = closed(s) => return,
            e = bus.recv() => match e {
                Ok(e) => {
                    seq = e.seq;
                    if mine(&e) && !pass_on(s, &e).await {
                        return;
                    }
                }
                // Reconnecting gives the page what it missed.
                Err(Missed) => return,
            },
            Ok(()) = car.changed() => {
                car.borrow_and_update();
                car_due = true;
            }
            _ = tick.tick() => {
                if std::mem::take(&mut car_due) {
                    let now = car_view(core);
                    if now != last {
                        if !say(s, "car", &now).await {
                            return;
                        }
                        last = now;
                    }
                }
            }
            _ = ping.tick() => {
                if !unlocked() {
                    say(s, "locked", &json!({})).await;
                    return;
                }
                if !heard(s, seq).await {
                    return;
                }
            }
        }
    }
}
