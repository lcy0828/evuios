//! Self-healing Tesla SoftAP (`ve-evui0`) lifecycle manager.
//!
//! Reacts immediately to settings changes (enabled toggle, SSID/passphrase edits, cellular
//! sharing toggle) and automatically rebuilds the AP after vehicle sleep/wake cycles.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep};
use zbus::Connection;

use crate::config::{HotspotSettings, WifiBand, WifiSecurity};
use crate::dhcp::{self, ClientLease, DhcpPool, SOFTAP_IPV4};
use crate::firewall::{SOFTAP_IFACE, install_input_firewall, remove_input_firewall, run_cmd};
use crate::radio::{self, RadioDiagnostics};
use crate::sim_share::{SimShareController, SimShareState};
use crate::supplicant;

const STATION_IFACE: &str = "wlan0";
const RADIO_TIMEOUT: Duration = Duration::from_secs(12);
const CHECK_INTERVAL: Duration = Duration::from_secs(3);
const RETRY_DELAYS: [u64; 5] = [3, 5, 10, 30, 60];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ApState {
    #[default]
    Off,
    Starting,
    Ready {
        ssid: String,
        passphrase: String,
        security: WifiSecurity,
        channel: u8,
        frequency_mhz: u32,
    },
    Waiting(String),
    Unsupported(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApSnapshot {
    pub ap: ApState,
    pub sim_share: SimShareState,
    pub clients: Vec<ClientLease>,
    pub radio: RadioDiagnostics,
    pub wpa3_supported: bool,
    pub active_dns: Vec<Ipv4Addr>,
}

#[derive(Debug, thiserror::Error)]
enum StartError {
    #[error("车机 Wi-Fi 没有打开")]
    WifiOff,
    #[error("{0}")]
    Unsupported(&'static str),
    #[error("没有可用于热点的空闲信道")]
    NoChannel(RadioDiagnostics),
    #[error("{0}")]
    Failed(String),
}

impl From<zbus::Error> for StartError {
    fn from(e: zbus::Error) -> Self {
        Self::Failed(format!("wpa_supplicant: {e}"))
    }
}

impl From<std::io::Error> for StartError {
    fn from(e: std::io::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

pub async fn run(
    mut settings_rx: watch::Receiver<HotspotSettings>,
    snapshot_tx: watch::Sender<ApSnapshot>,
    journal_path: PathBuf,
    mut stop: watch::Receiver<bool>,
) {
    let mut sim_share = SimShareController::new(journal_path);
    let share_flag = Arc::new(AtomicBool::new(false));
    let cell_mtu = Arc::new(AtomicU16::new(0));
    let dns_servers = Arc::new(Mutex::new(Vec::<Ipv4Addr>::new()));
    let pool = Arc::new(Mutex::new(DhcpPool::new()));
    let (clients_tx, mut clients_rx) = watch::channel(Vec::<ClientLease>::new());
    let mut failures = 0usize;

    loop {
        if *stop.borrow() {
            break;
        }
        let mut cfg = settings_rx.borrow_and_update().clone();
        let active_dns = cfg.resolve_dns_servers();
        *dns_servers.lock().unwrap() = active_dns.clone();
        if !cfg.enabled {
            let share_st = sim_share.sync(false, false).await;
            share_flag.store(false, Ordering::Release);
            cell_mtu.store(0, Ordering::Release);
            remove_everything().await;
            pool.lock().unwrap().clear();
            clients_tx.send_replace(Vec::new());
            let (idle_diag, wpa3_supported) = probe_idle_capabilities().await;
            snapshot_tx.send_replace(ApSnapshot {
                ap: ApState::Off,
                sim_share: share_st,
                clients: Vec::new(),
                radio: idle_diag,
                wpa3_supported,
                active_dns,
            });
            tokio::select! {
                r = settings_rx.changed() => { if r.is_err() { break; } }
                _ = stop.wait_for(|s| *s) => break,
            }
            continue;
        }

        if let Err(why) = cfg.validate() {
            let share_st = sim_share.sync(false, false).await;
            share_flag.store(false, Ordering::Release);
            cell_mtu.store(0, Ordering::Release);
            pool.lock().unwrap().clear();
            clients_tx.send_replace(Vec::new());
            let (idle_diag, wpa3_supported) = probe_idle_capabilities().await;
            snapshot_tx.send_replace(ApSnapshot {
                ap: ApState::Waiting(why.to_owned()),
                sim_share: share_st,
                clients: Vec::new(),
                radio: idle_diag,
                wpa3_supported,
                active_dns,
            });
            tokio::select! {
                r = settings_rx.changed() => { if r.is_err() { break; } }
                _ = stop.wait_for(|s| *s) => break,
            }
            continue;
        }

        let share_st = sim_share.sync(cfg.share_cellular, false).await;
        share_flag.store(false, Ordering::Release);
        cell_mtu.store(0, Ordering::Release);
        snapshot_tx.send_replace(ApSnapshot {
            ap: ApState::Starting,
            sim_share: share_st,
            clients: Vec::new(),
            radio: RadioDiagnostics::default(),
            wpa3_supported: false,
            active_dns: active_dns.clone(),
        });

        let mut wait = Duration::from_secs(RETRY_DELAYS[failures.min(RETRY_DELAYS.len() - 1)]);
        let started = tokio::select! {
            res = start_ap(&cfg) => Some(res),
            _ = stop.wait_for(|s| *s) => None,
        };
        let Some(start_result) = started else {
            break;
        };
        match start_result {
            Ok((live, sock, channel, freq_mhz, effective_security, wpa3_supported, diag)) => {
                let since = Instant::now();
                let mut cur_share_req = cfg.share_cellular;
                let mut cur_share = sim_share.sync(cur_share_req, true).await;
                share_flag.store(cur_share.is_active(), Ordering::Release);
                cell_mtu.store(if cur_share.is_active() { sim_share.cellular_mtu() } else { 0 }, Ordering::Release);
                let mut cur_dns = cfg.resolve_dns_servers();
                *dns_servers.lock().unwrap() = cur_dns.clone();
                snapshot_tx.send_replace(ApSnapshot {
                    ap: ApState::Ready {
                        ssid: cfg.ssid.clone(),
                        passphrase: cfg.passphrase.clone(),
                        security: effective_security,
                        channel,
                        frequency_mhz: freq_mhz,
                    },
                    sim_share: cur_share,
                    clients: clients_rx.borrow().clone(),
                    radio: diag,
                    wpa3_supported,
                    active_dns: cur_dns.clone(),
                });

                let dhcp_task = tokio::spawn(dhcp::serve(
                    sock,
                    pool.clone(),
                    share_flag.clone(),
                    cell_mtu.clone(),
                    dns_servers.clone(),
                    clients_tx.clone(),
                ));
                let mut share_tick = tokio::time::interval(Duration::from_secs(5));
                share_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut lost_fut = Box::pin(live.lost());

                let mut need_rebuild = false;
                loop {
                    tokio::select! {
                        reason = &mut lost_fut => {
                            tracing::warn!("car hotspot went away ({reason}); rebuilding");
                            need_rebuild = true;
                            break;
                        }
                        _ = stop.changed() => {
                            if *stop.borrow() {
                                break;
                            }
                        }
                        r = clients_rx.changed() => {
                            if r.is_ok() {
                                let clients = clients_rx.borrow_and_update().clone();
                                snapshot_tx.send_modify(|s| s.clients = clients);
                            }
                        }
                        r = settings_rx.changed() => {
                            if r.is_err() {
                                break;
                            }
                            let next = settings_rx.borrow_and_update().clone();
                            if !next.enabled
                                || next.ssid != cfg.ssid
                                || next.passphrase != cfg.passphrase
                                || next.security != cfg.security
                                || next.band != cfg.band
                                || next.channel != cfg.channel
                                || next.carplay_port != cfg.carplay_port
                            {
                                tracing::info!("hotspot radio settings changed; applying immediately");
                                break;
                            }
                            if next.dns_mode != cfg.dns_mode
                                || next.dns_primary != cfg.dns_primary
                                || next.dns_secondary != cfg.dns_secondary
                            {
                                cfg.dns_mode = next.dns_mode;
                                cfg.dns_primary = next.dns_primary.clone();
                                cfg.dns_secondary = next.dns_secondary.clone();
                                cur_dns = cfg.resolve_dns_servers();
                                *dns_servers.lock().unwrap() = cur_dns.clone();
                                snapshot_tx.send_modify(|s| s.active_dns = cur_dns.clone());
                            }
                            if next.share_cellular != cur_share_req {
                                cur_share_req = next.share_cellular;
                                cur_share = sim_share.sync(cur_share_req, true).await;
                                share_flag.store(cur_share.is_active(), Ordering::Release);
                                cell_mtu.store(
                                    if cur_share.is_active() { sim_share.cellular_mtu() } else { 0 },
                                    Ordering::Release,
                                );
                                snapshot_tx.send_modify(|s| s.sim_share = cur_share);
                            }
                        }
                        _ = share_tick.tick() => {
                            let next_st = sim_share.sync(cur_share_req, true).await;
                            share_flag.store(next_st.is_active(), Ordering::Release);
                            cell_mtu.store(
                                if next_st.is_active() { sim_share.cellular_mtu() } else { 0 },
                                Ordering::Release,
                            );
                            let next_dns = cfg.resolve_dns_servers();
                            if next_dns != cur_dns {
                                cur_dns = next_dns;
                                *dns_servers.lock().unwrap() = cur_dns.clone();
                                snapshot_tx.send_modify(|s| s.active_dns = cur_dns.clone());
                            }
                            if next_st != cur_share {
                                cur_share = next_st;
                                snapshot_tx.send_modify(|s| s.sim_share = cur_share);
                            }
                        }
                    }
                }

                dhcp_task.abort();
                let _ = sim_share.withdraw().await;
                share_flag.store(false, Ordering::Release);
                cell_mtu.store(0, Ordering::Release);
                remove_everything().await;
                pool.lock().unwrap().clear();
                clients_tx.send_replace(Vec::new());

                if *stop.borrow() {
                    break;
                }
                if !need_rebuild {
                    failures = 0;
                    continue;
                }
                failures = if since.elapsed() > Duration::from_secs(60) { 0 } else { failures + 1 };
                wait = if failures <= 1 {
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(RETRY_DELAYS[failures.min(RETRY_DELAYS.len() - 1)])
                };
            }
            Err(e) => {
                let mut err_diag = RadioDiagnostics::default();
                let text: String = match &e {
                    StartError::Unsupported(why) => {
                        tracing::error!("car hotspot unsupported: {why}");
                        let _ = sim_share.withdraw().await;
                        remove_everything().await;
                        pool.lock().unwrap().clear();
                        clients_tx.send_replace(Vec::new());
                        snapshot_tx.send_replace(ApSnapshot {
                            ap: ApState::Unsupported((*why).to_owned()),
                            sim_share: SimShareState::Off,
                            clients: Vec::new(),
                            radio: RadioDiagnostics::default(),
                            wpa3_supported: false,
                            active_dns: active_dns.clone(),
                        });
                        tokio::select! {
                            r = settings_rx.changed() => { if r.is_err() { break; } }
                            _ = stop.wait_for(|s| *s) => break,
                        }
                        continue;
                    }
                    StartError::WifiOff => "车机 Wi-Fi 没有打开，打开后热点会自动恢复".to_owned(),
                    StartError::NoChannel(d) => {
                        err_diag = d.clone();
                        if d.station_is_dfs {
                            let wifi_name = d.station_ssid.as_deref().unwrap_or("当前 Wi-Fi");
                            format!(
                                "车机 Wi-Fi「{wifi_name}」占用了 DFS 雷达信道 {}（{} MHz），且本车无线芯片不支持跨信道并发；在设置里断开或改连非 DFS Wi-Fi 后将自动恢复 5 GHz 热点",
                                d.station_channel, d.station_freq_mhz
                            )
                        } else {
                            "车机连接的 Wi-Fi 占用了不可共享的信道，换一个 Wi-Fi 或断开后会自动恢复".to_owned()
                        }
                    }
                    StartError::Failed(_) => "热点未能启动，正在重试".to_owned(),
                };
                match e {
                    StartError::WifiOff => wait = CHECK_INTERVAL,
                    _ => {
                        tracing::error!("car hotspot start failed: {e}");
                        failures += 1;
                    }
                }
                let share_st = sim_share.sync(cfg.share_cellular, false).await;
                let (idle_diag, wpa3_supported) = probe_idle_capabilities().await;
                let radio_diag = if err_diag.available_channels_5g.is_empty() && err_diag.available_channels_24g.is_empty() {
                    idle_diag
                } else {
                    err_diag
                };
                snapshot_tx.send_replace(ApSnapshot {
                    ap: ApState::Waiting(text),
                    sim_share: share_st,
                    clients: Vec::new(),
                    radio: radio_diag,
                    wpa3_supported,
                    active_dns: active_dns.clone(),
                });
            }
        }

        tokio::select! {
            () = sleep(wait) => {}
            r = settings_rx.changed() => { if r.is_err() { break; } }
            _ = stop.wait_for(|s| *s) => break,
        }
    }

    let _ = sim_share.withdraw().await;
    remove_everything().await;
}

pub async fn describe_hardware() -> Result<String, String> {
    if Path::new("/sys/bus/platform/devices/TCU0001:00").exists() {
        return Err("这台车的 Wi-Fi 由独立通信模块管理，暂不支持车机虚拟热点".to_owned());
    }
    let phy = wireless_phy().ok_or("未检测到无线网卡，或车机 Wi-Fi 已关闭")?;
    let (list, diag) = frequencies(&phy, WifiBand::Auto, 0).await.map_err(|e| e.to_string())?;
    Ok(format!(
        "Hotspot supported=true phy={phy} iface={SOFTAP_IFACE} concurrent_channels={} station_dfs={} channels_5g={:?} channels_24g={:?} frequencies_mhz={list:?} subnet={SOFTAP_IPV4}/24",
        diag.concurrent_channels, diag.station_is_dfs, diag.available_channels_5g, diag.available_channels_24g
    ))
}

async fn probe_idle_capabilities() -> (RadioDiagnostics, bool) {
    let diag = if let Some(phy) = wireless_phy() {
        let station = run_cmd("iw", &["dev", STATION_IFACE, "link"]).await.unwrap_or_default();
        let info = run_cmd("iw", &["phy", &phy, "info"]).await.unwrap_or_default();
        if !info.is_empty() {
            radio::diagnose(&station, &info)
        } else {
            RadioDiagnostics::default()
        }
    } else {
        RadioDiagnostics::default()
    };
    let wpa3 = if let Ok(bus) = supplicant::system_bus().await
        && let Ok(Some(owner)) = supplicant::owner(&bus).await
    {
        supplicant::supports_sae(&bus, &owner).await
    } else {
        false
    };
    (diag, wpa3)
}

struct LiveAp {
    supplicant: supplicant::AccessPoint,
    index: u32,
}

impl LiveAp {
    async fn lost(&self) -> &'static str {
        let mut doubts = 0;
        loop {
            sleep(CHECK_INTERVAL).await;
            if interface_index() != Some(self.index) {
                return "interface removed";
            }
            match self.supplicant.is_up().await {
                Ok(true) => doubts = 0,
                _ => doubts += 1,
            }
            if doubts == 3 {
                return "wpa_supplicant no longer hosting AP";
            }
        }
    }
}

async fn start_ap(
    cfg: &HotspotSettings,
) -> Result<(LiveAp, tokio::net::UdpSocket, u8, u32, WifiSecurity, bool, RadioDiagnostics), StartError> {
    if Path::new("/sys/bus/platform/devices/TCU0001:00").exists() {
        return Err(StartError::Unsupported("这台车的 Wi-Fi 由独立通信模块管理，暂不支持车机虚拟热点"));
    }
    let phy = wireless_phy().ok_or(StartError::WifiOff)?;
    let bus = supplicant::system_bus().await?;
    let owner = supplicant::owner(&bus).await?.ok_or(StartError::WifiOff)?;
    let wpa3_supported = supplicant::supports_sae(&bus, &owner).await;
    let effective_security = if cfg.security == WifiSecurity::Wpa3 && !wpa3_supported {
        tracing::warn!("wpa_supplicant on this car lacks SAE/WPA3; falling back to WPA2-PMF");
        WifiSecurity::Wpa2Pmf
    } else {
        cfg.security
    };
    remove_everything().await;

    let (candidates, diag) = frequencies(&phy, cfg.band, cfg.channel).await?;
    install_input_firewall(cfg.carplay_port)
        .await
        .map_err(StartError::Failed)?;
    let mut last = StartError::NoChannel(diag.clone());
    for freq in candidates {
        match start_on(cfg, effective_security, &bus, &owner, &phy, freq).await {
            Ok((live, sock, channel, actual_freq)) => {
                return Ok((live, sock, channel, actual_freq, effective_security, wpa3_supported, diag));
            }
            Err(e) => {
                tracing::warn!("no hotspot on {freq} MHz: {e}");
                remove_interface(Some(&bus)).await;
                last = e;
            }
        }
    }
    remove_everything().await;
    Err(last)
}

async fn frequencies(phy: &str, band: WifiBand, preferred_channel: u8) -> Result<(Vec<u32>, RadioDiagnostics), StartError> {
    let station = run_cmd("iw", &["dev", STATION_IFACE, "link"])
        .await
        .map_err(StartError::Failed)?;
    let info = run_cmd("iw", &["phy", phy, "info"])
        .await
        .map_err(StartError::Failed)?;
    let diag = radio::diagnose(&station, &info);
    let list = radio::plan_with_prefs(&station, &info, band, preferred_channel).map_err(|e| match e {
        radio::PlanError::NoConcurrency => StartError::Unsupported("这台车的 Wi-Fi 芯片不支持同时开启热点"),
        radio::PlanError::NoChannel => StartError::NoChannel(diag.clone()),
    })?;
    Ok((list, diag))
}

async fn start_on(
    cfg: &HotspotSettings,
    effective_security: WifiSecurity,
    bus: &Connection,
    owner: &str,
    phy: &str,
    frequency: u32,
) -> Result<(LiveAp, tokio::net::UdpSocket, u8, u32), StartError> {
    let kind = if is_bcm4359() { "managed" } else { "__ap" };
    run_cmd("iw", &["phy", phy, "interface", "add", SOFTAP_IFACE, "type", kind])
        .await
        .map_err(StartError::Failed)?;
    let index = interface_index().ok_or_else(|| StartError::Failed("interface disappeared".into()))?;
    let _ = std::fs::write(format!("/proc/sys/net/ipv6/conf/{SOFTAP_IFACE}/disable_ipv6"), "1");
    if let (Some(own), Some(station)) = (mac_address(SOFTAP_IFACE), mac_address(STATION_IFACE))
        && own == station
    {
        run_cmd("ip", &["link", "set", "dev", SOFTAP_IFACE, "address", &sibling_mac(station)])
            .await
            .map_err(StartError::Failed)?;
    }
    run_cmd("ip", &["link", "set", "dev", SOFTAP_IFACE, "up"])
        .await
        .map_err(StartError::Failed)?;
    run_cmd(
        "ip",
        &["addr", "replace", "192.168.49.1/24", "broadcast", "192.168.49.255", "dev", SOFTAP_IFACE],
    )
    .await
    .map_err(StartError::Failed)?;

    let ap = supplicant::AccessPoint::request(
        bus,
        owner.to_owned(),
        SOFTAP_IFACE,
        &cfg.ssid,
        &cfg.passphrase,
        frequency,
        effective_security,
    )
    .await?;
    let deadline = Instant::now() + RADIO_TIMEOUT;
    while !ap.is_up().await? {
        if Instant::now() >= deadline {
            return Err(StartError::Failed("the radio did not start in time".into()));
        }
        sleep(Duration::from_millis(200)).await;
    }
    let info = run_cmd("iw", &["dev", SOFTAP_IFACE, "info"])
        .await
        .map_err(StartError::Failed)?;
    if !info.lines().any(|l| l.trim() == "type AP") {
        return Err(StartError::Failed("interface did not switch to AP".into()));
    }
    let sock = dhcp::open_socket()?;
    let channel_line = info
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("channel "))
        .unwrap_or("channel unknown");
    let channel = parse_iw_channel(channel_line).unwrap_or_else(|| freq_mhz_to_channel(frequency));
    let actual_freq = parse_iw_freq_mhz(channel_line).unwrap_or(frequency);
    tracing::info!(ssid = %cfg.ssid, channel, actual_freq, "car hotspot is up on {channel_line}");
    Ok((LiveAp { supplicant: ap, index }, sock, channel, actual_freq))
}

fn parse_iw_channel(line: &str) -> Option<u8> {
    line.strip_prefix("channel ")?.split_whitespace().next()?.parse().ok()
}

fn parse_iw_freq_mhz(line: &str) -> Option<u32> {
    let (_, after) = line.split_once('(')?;
    after.split_whitespace().next()?.parse().ok()
}

fn freq_mhz_to_channel(mhz: u32) -> u8 {
    match mhz {
        2412..=2472 => ((mhz - 2407) / 5) as u8,
        2484 => 14,
        5180..=5885 => ((mhz - 5000) / 5) as u8,
        _ => 149,
    }
}

fn wireless_phy() -> Option<String> {
    let target = std::fs::read_link(format!("/sys/class/net/{STATION_IFACE}/phy80211")).ok()?;
    target.file_name().and_then(|n| n.to_str()).map(str::to_owned)
}

fn is_bcm4359() -> bool {
    std::fs::read_to_string("/var/lib/wifi-bt-module-name").is_ok_and(|s| s.trim() == "BCM4359")
}

fn interface_index() -> Option<u32> {
    std::fs::read_to_string(format!("/sys/class/net/{SOFTAP_IFACE}/ifindex"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn mac_address(iface: &str) -> Option<[u8; 6]> {
    let text = std::fs::read_to_string(format!("/sys/class/net/{iface}/address")).ok()?;
    let mut parts = text.trim().split(':').map(|p| u8::from_str_radix(p, 16).ok());
    let mut mac = [0; 6];
    for byte in &mut mac {
        *byte = parts.next()??;
    }
    Some(mac)
}

fn sibling_mac(mut mac: [u8; 6]) -> String {
    mac[0] = (mac[0] | 0x02) ^ 0x20;
    mac.map(|b| format!("{b:02x}")).join(":")
}

async fn remove_interface(bus: Option<&Connection>) {
    if let Some(bus) = bus {
        let _ = supplicant::forget_interface(bus, SOFTAP_IFACE).await;
    }
    if interface_index().is_none() {
        return;
    }
    if is_bcm4359() {
        let _ = run_cmd("ip", &["link", "set", "dev", SOFTAP_IFACE, "down"]).await;
        let _ = run_cmd("iw", &["dev", SOFTAP_IFACE, "set", "type", "__ap"]).await;
    }
    let _ = run_cmd("iw", &["dev", SOFTAP_IFACE, "del"]).await;
}

async fn remove_everything() {
    remove_interface(supplicant::system_bus().await.ok().as_ref()).await;
    if interface_index().is_none() {
        remove_input_firewall().await;
    }
}
