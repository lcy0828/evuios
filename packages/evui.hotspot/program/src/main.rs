//! Standalone EvuiOS Car Hotspot & Cellular Traffic Sharing daemon (`evui.hotspot`).
//!
//! Owns `ve-evui0` (`192.168.49.1/24`), DHCPv4, `EVUI_AP` firewall, and optional
//! strictly-isolated Tesla cellular (`eth0.2` / `table cellular`) sharing.
//! Publishes shared state at `/run/evuios/hotspot/state.json` so `evui.connect`
//! (EVUI / Wireless CarPlay / CarLife) reuses this hotspot without conflict.

mod ap;
mod config;
mod dhcp;
mod firewall;
mod radio;
mod sim_share;
mod status;
mod supplicant;

use std::path::PathBuf;
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

use crate::ap::ApSnapshot;
use crate::config::{SettingsStore, WifiUpdate};
use crate::status::{
    RequestFile, UiRequest, build_statuses, ensure_private_dir, shared_dir, shared_request_path,
    shared_state_path, write_json_0600,
};

const STOP_TIMEOUT: Duration = Duration::from_secs(8);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--check-hardware" => {
                match ap::describe_hardware().await {
                    Ok(info) => {
                        println!("{info}");
                        return Ok(());
                    }
                    Err(why) => {
                        eprintln!("Hotspot supported=false: {why}");
                        std::process::exit(1);
                    }
                }
            }
            other => {
                eprintln!("evui-hotspot: unknown option {other}");
                std::process::exit(64);
            }
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let mut terminate = signal(SignalKind::terminate())?;

    let data_dir = PathBuf::from(
        std::env::var("EVUIOS_DATA_DIR").unwrap_or_else(|_| "/opt/games/usr/evuios/data/evui.hotspot".into()),
    );
    let runtime_dir = PathBuf::from(
        std::env::var("EVUIOS_RUNTIME_DIR").unwrap_or_else(|_| "/run/evuios/native/evui.hotspot/run".into()),
    );
    let shared_dir_path = shared_dir();
    std::fs::create_dir_all(&data_dir)?;
    std::fs::create_dir_all(&runtime_dir)?;
    ensure_private_dir(&shared_dir_path);

    let mut store = SettingsStore::open(&data_dir);
    let shared_req_path = shared_request_path();
    let requests = RequestFile::new(data_dir.join("files/request.json"));
    let shared_requests = RequestFile::new(shared_req_path.clone());
    let ui_status_path = runtime_dir.join("status.json");
    let shared_state_path = shared_state_path();
    let journal_path = shared_dir_path.join("sim_share.journal");

    let (settings_tx, settings_rx) = watch::channel(store.get().clone());
    let (snap_tx, mut snap_rx) = watch::channel(ApSnapshot::default());
    let (stop_tx, stop_rx) = watch::channel(false);

    let ap_task = tokio::spawn(ap::run(settings_rx, snap_tx, journal_path, stop_rx));

    let mut last_notice: Option<String> = None;
    let mut last_ui = None;
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let snap = snap_rx.borrow_and_update().clone();
        let (ui, shared) = build_statuses(store.get(), &snap, last_notice.clone());
        if last_ui.as_ref() != Some(&ui) {
            if let Err(e) = write_json_0600(&ui_status_path, &ui) {
                tracing::warn!("write {}: {e}", ui_status_path.display());
            }
            if let Err(e) = write_json_0600(&shared_state_path, &shared) {
                tracing::warn!("write {}: {e}", shared_state_path.display());
            }
            last_ui = Some(ui);
        }

        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = terminate.recv() => break,
            r = snap_rx.changed() => { if r.is_err() { break; } }
            _ = poll.tick() => {
                if let Some(req) = requests.take().or_else(|| shared_requests.take()) {
                    last_notice = None;
                    match req {
                        UiRequest::SetEnabled {
                            enabled,
                            share_cellular,
                        } => {
                            let mut changed = store.set_enabled(enabled);
                            if let Some(sc) = share_cellular {
                                changed |= store.set_share_cellular(sc);
                            }
                            if changed {
                                settings_tx.send_replace(store.get().clone());
                            }
                        }
                        UiRequest::SetShareCellular { enabled } => {
                            if store.set_share_cellular(enabled) {
                                settings_tx.send_replace(store.get().clone());
                            }
                        }
                        UiRequest::UpdateWifi {
                            ssid,
                            passphrase,
                            security,
                            band,
                            channel,
                            dns_mode,
                            dns_primary,
                            dns_secondary,
                        } => {
                            let prev = store.get().clone();
                            match store.update_wifi(WifiUpdate {
                                ssid,
                                passphrase,
                                security,
                                band,
                                channel,
                                dns_mode,
                                dns_primary,
                                dns_secondary,
                            }) {
                                Ok(true) => {
                                    let cur = store.get();
                                    let radio_changed = cur.ssid != prev.ssid
                                        || cur.passphrase != prev.passphrase
                                        || cur.security != prev.security
                                        || cur.band != prev.band
                                        || cur.channel != prev.channel;
                                    settings_tx.send_replace(cur.clone());
                                    last_notice = Some(if radio_changed {
                                        "已保存热点配置，热点正在重新生效".to_owned()
                                    } else {
                                        "已更新 DNS 配置，设备下次续约（30 秒内）自动生效，不断开连接".to_owned()
                                    });
                                }
                                Ok(false) => {}
                                Err(why) => last_notice = Some(why.to_owned()),
                            }
                        }
                        UiRequest::RegeneratePassword => {
                            let _ = store.regenerate_password();
                            settings_tx.send_replace(store.get().clone());
                            last_notice = Some("已生成新密码，热点正在重新生效".to_owned());
                        }
                    }
                    last_ui = None;
                }
            }
        }
    }

    tracing::info!("shutting down evui-hotspot");
    stop_tx.send_replace(true);
    let _ = tokio::time::timeout(STOP_TIMEOUT, ap_task).await;
    let _ = std::fs::remove_file(&shared_state_path);
    let _ = std::fs::remove_file(&shared_req_path);
    Ok(())
}
