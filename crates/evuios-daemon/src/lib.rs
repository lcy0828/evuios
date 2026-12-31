//! The EvuiOS daemon: runs apps, talks to the car and shows the owner what is going on.
//!
//! `gateway` receives every connection, `api` every call of an app, `system` every decision of the
//! owner. Everything they share lives in [`core::Core`].

pub mod api;
pub mod apviz_models;
pub mod audio_focus;
pub mod automation;
pub mod backup;
pub mod bluetooth;
pub mod browser;
pub mod browser_nets;
pub mod bus;
pub mod cage;
pub mod cameras;
pub mod car_skin;
pub mod car_system;
pub mod car_table;
pub mod clips;
pub mod clock;
pub mod consent;
pub mod core;
pub mod cover;
pub mod dashcam;
pub mod devices;
pub mod doors;
pub mod engine;
mod enroll;
pub mod events;
pub mod exchange;
pub mod fetch;
pub mod files;
pub mod gateway;
pub mod guard;
pub mod home;
pub mod http;
pub mod keeper;
pub mod launcher;
pub mod live;
pub mod logs;
pub mod market;
pub mod mdns;
pub mod media;
pub mod modes;
pub mod module;
pub mod native;
pub mod native_host;
pub mod notices;
pub mod once;
pub mod ota;
pub mod partners;
pub mod places;
pub mod plugins;
pub mod power;
pub mod privacy;
pub mod procs;
pub mod program_door;
pub mod prompts;
pub mod provided;
pub mod qr_pocket;
pub mod receive;
pub mod relay;
pub mod root;
pub mod sealed;
pub mod service;
pub mod session;
pub mod asks;
pub mod shares;
pub mod shell;
pub mod shelves;
pub mod simulator;
pub mod state;
pub mod statusbar;
pub mod statusbar_x11;
pub mod store;
pub mod sys_resources;
pub mod system;
pub mod telemetry;
pub mod themes;
pub mod to_phone;
pub mod updates;
pub mod usage;
pub mod vehicle_feed;
pub mod wants;
pub mod windows;
pub mod wire;

use std::sync::Arc;
use std::time::{Duration, Instant};

use evpkg_spec::{Cap, Grant};
use serde_json::json;
use tokio::net::TcpListener;

use crate::bus::To;
use crate::core::Core;
pub use crate::core::Config;
use crate::gateway::Door;

/// Long enough to tell a working start from one that crashes right away.
const STEADY_AFTER: Duration = Duration::from_secs(30);
/// For everything to end in good order. Whoever wants to install something waits for 30 seconds.
const LAST_CHANCE: Duration = Duration::from_secs(25);
/// Where we run. The installer puts it there when it stops us only to start EvuiOS again right after that.
const SOON: &str = "again";
/// The same when EvuiOS is to be removed. `1` in it: what apps have saved goes too.
const LEAVING: &str = "leaving";
/// Our answer to that: what apps could not put back, one in a line.
const LEFT: &str = "left";

/// Everything that runs beside the connections. Returns once the port is open and the car is heard.
pub async fn start(cfg: Config) -> std::io::Result<(Arc<Core>, TcpListener)> {
    procs::allow_many_files();
    let listener = TcpListener::bind(cfg.bind).await?;
    let remote = match cfg.remote {
        // The car's screen does without it.
        Some(a) => TcpListener::bind(a).await.inspect_err(|e| tracing::warn!(%e, addr = %a, "no remote entrance")).ok(),
        None => None,
    };
    backup::finish_erasing(&cfg.store_root, &cfg.run_root);
    let core = Core::new(Config { bind: listener.local_addr()?, remote: remote.as_ref().and_then(|l| l.local_addr().ok()), ..cfg });
    if let Some(l) = remote {
        tokio::spawn(receive(core.clone(), l, Door::Remote));
    }
    let _ = core.settings.change(|s| s.unfinished_starts += 1);
    car_table::refresh(&core);
    if !core.basic_mode {
        core.vehicle.listen(&core.cfg.run_root.join("vehicle.sock"))?;
    }
    vehicle_feed::listen(&core)?;
    audio_focus::listen_at(&core.cfg.run_root.join("audio-focus.sock"), core.audio_focus.clone())?;
    let c = core.clone();
    tokio::spawn(evuios_vehicle::bus::run(core.vehicle.clone(), core.cfg.system_root.clone(), core.basic_mode, move || car_table::this_car(&c)));

    tokio::spawn(browser_nets::run(core.clone()));
    tokio::spawn(power::run(core.clone()));
    tokio::spawn(usage::run(core.clone()));
    tokio::spawn(engine::run(core.clone()));
    tokio::spawn(places::run(core.clone()));
    tokio::spawn(module::run(core.clone()));
    tokio::spawn(consent::keep_in_step(core.clone()));
    tokio::spawn(guard::run(core.clone()));
    tokio::spawn(home::keep_told(core.clone()));
    tokio::spawn(watch_car(core.clone()));
    tokio::spawn(media_keys(core.clone()));
    tokio::spawn(dashcam::run(core.clone()));
    tokio::spawn(core.cameras.clone().clean_up_after_a_crash());
    tokio::spawn(launcher::run(core.clone()));
    tokio::spawn(modes::run(core.clone()));
    tokio::spawn(ota::run(core.clone()));
    tokio::spawn(statusbar::run(core.clone()));
    tokio::spawn(car_skin::run(core.clone()));
    tokio::spawn(updates::run_watcher(core.clone()));
    let c = core.clone();
    tokio::spawn(async move {
        tokio::time::sleep(STEADY_AFTER).await;
        let _ = c.settings.change(|s| s.unfinished_starts = 0);
    });
    let c = core.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            c.audit_log().flush();
            let _ = updates::trim_log(&c.cfg.run_root);
            media::tidy(&c);
            c.shares.tidy();
            c.asks.tidy();
        }
    });
    let c = core.clone();
    tokio::spawn(async move {
        if !c.is_stopped() {
            for id in c.apps.ids() {
                store::activate(&c, &id);
            }
            store::install_bundled(&c).await;
        }
        store::sync_all(&c).await;
    });
    Ok((core, listener))
}

/// Everybody who comes to the port for the car's screen.
pub async fn accept(core: Arc<Core>, listener: TcpListener) {
    receive(core, listener, Door::Screen).await;
}

pub(crate) async fn receive(core: Arc<Core>, listener: TcpListener, door: Door) {
    loop {
        match listener.accept().await {
            Ok((s, peer)) => {
                tokio::spawn(gateway::serve(s, peer, door, core.clone()));
            }
            // Out of file handles, for example: try again, but not in a tight loop.
            Err(e) => {
                tracing::warn!(%e, "connection not accepted");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// What the daemon starts its own program for: to be the parent of whatever an app brings along.
/// Whoever has the daemon inside asks this before anything else. `None`: it is not about that.
pub fn helper(args: &[String]) -> Option<i32> {
    match args {
        [first, role, rest @ ..] if first == "--role" => match role.as_str() {
            "plugin-host" => Some(evuios_plugin_host::run_stdio()),
            native_host::ROLE => Some(native_host::run(rest)),
            "statusbar" => Some(statusbar_x11::run(rest)),
            _ => None,
        },
        _ => None,
    }
}

/// `again`: whoever starts us right after this goes on looking after the car.
pub async fn shut_down(core: &Arc<Core>, again: bool) {
    core.car_table.stay();
    // All at once: this takes as long as the slowest, not as long as all of them together.
    let mut ending = tokio::task::JoinSet::new();
    for id in core.apps.ids() {
        let core = core.clone();
        ending.spawn(async move {
            // What apps have changed in the car is still wanted by the one after us.
            if again { store::halt_programs(&core, &id).await } else { store::halt(&core, &id).await }
        });
    }
    if !again {
        // Nobody is left to look at the battery.
        let asleep = core.let_it_sleep();
        ending.spawn(async move { drop(tokio::time::timeout(Duration::from_secs(5), asleep).await) });
    }
    let c = core.clone();
    ending.spawn(async move { c.cameras.give_back().await });
    let c = core.clone();
    ending.spawn_blocking(move || {
        c.statusbar.stop_child();
        c.windows.close();
        c.windows.finish();
    });
    let _ = tokio::time::timeout(LAST_CHANCE, async { while ending.join_next().await.is_some() {} }).await;
    if !again {
        // Also if one of them has not come to its end.
        let c = core.clone();
        let _ = tokio::task::spawn_blocking(move || {
            c.audio_focus.recover_blocking();
            car_skin::take_off(&c);
            apviz_models::take_off(&c);
            module::take_off_all(&c);
        })
        .await;
    }
    let _ = core.settings.change(|s| s.unfinished_starts = 0);
    core.audit_log().flush();
}

/// Answers whether to start again right away.
pub async fn run(cfg: Config) -> std::io::Result<bool> {
    keeper::watch_for_hangs();
    procs::give_way(procs::Rank::Daemon);
    let [soon, leaving, left] = [SOON, LEAVING, LEFT].map(|n| cfg.run_root.join(n));
    for old in [&soon, &leaving, &left] {
        let _ = std::fs::remove_file(old);
    }
    let (core, listener) = start(cfg).await?;
    tracing::info!(addr = %core.cfg.bind, "EvuiOS is ready");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut by_keeper = false;
    let again = tokio::select! {
        () = accept(core.clone(), listener) => false,
        () = core.restart.notified() => {
            by_keeper = true;
            true
        }
        _ = tokio::signal::ctrl_c() => false,
        _ = term.recv() => soon.exists(),
    };
    tracing::info!("stopping");
    if let Ok(delete_data) = std::fs::read_to_string(leaving) {
        let c_skin = core.clone();
        let _ = tokio::task::spawn_blocking(move || car_skin::restore_all(&c_skin)).await;
        let all = store::clean_up_all(&core, delete_data.trim() == "1", false).await;
        let _ = std::fs::write(left, all.iter().map(|(name, why)| format!("“{name}”：{why}\n")).collect::<String>());
    }
    shut_down(&core, again).await;
    Ok(by_keeper)
}

/// Looks after windows outside of our own pages every second, even if nothing changed: they have to go
/// when nobody can tell any more whether the car backs up.
async fn watch_car(core: Arc<Core>) {
    let mut car = core.vehicle.watch();
    let mut day = None;
    let mut told = false;
    loop {
        let _ = tokio::time::timeout(Duration::from_secs(1), car.changed()).await;
        let s = car.borrow_and_update().clone();
        car_table::heard(&core, &mut told);
        core.windows.enforce(s.live_gear(Instant::now()));
        if s.day_mode.is_some() && s.day_mode != day {
            day = s.day_mode;
            if core.settings.read(|x| x.theme_follows_day_night) {
                core.theme_changed();
            }
        }
    }
}

/// To the page that asked for them, also while it is only heard; otherwise to the separate browser window.
async fn media_keys(core: Arc<Core>) {
    let mut keys = core.vehicle.media_keys();
    let mut n = 0u64;
    loop {
        let Ok(key) = keys.recv().await else { continue };
        let page = core.runtime.lock().unwrap().media_keys.clone();
        if let Some(p) = page.filter(|p| core.sessions.seen_or_heard(p) && core.sessions.get(p).is_some_and(|s| core.grant(&s.app_id, Cap::MediaKeys) != Grant::Deny)) {
            core.bus.send(To::Session(p), "media.key", json!({"key": key}));
            continue;
        }
        n += 1;
        let mut r = core.runtime.lock().unwrap();
        r.window_keys.push_back((n, key));
        if r.window_keys.len() > 16 {
            r.window_keys.pop_front();
        }
    }
}
