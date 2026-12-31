//! Strict INPUT firewall chain (`EVUI_AP`) for the car hotspot (`ve-evui0`).
//!
//! Only permits DHCP (:67), CarPlay mDNS (:5353), CarPlay AirPlay RTSP/event/media/timing/audio
//! (:7000..:7019), established replies to car-initiated EVUI/CarLife connections, and ICMP.
//! Every other port on the car (including SSH :22 and all internal Tesla services) is DROPPED.

use std::time::Duration;

use tokio::process::Command;
use tokio::time::timeout;

pub const SOFTAP_IFACE: &str = "ve-evui0";
pub const CARPLAY_PORT_SPAN: u16 = 19;
const FIREWALL_CHAIN: &str = "EVUI_AP";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn run_cmd(program: &str, args: &[&str]) -> Result<String, String> {
    let what = || format!("{program} {}", args.join(" "));
    let path = format!("/usr/sbin:/sbin:/usr/bin:/bin:{}", std::env::var("PATH").unwrap_or_default());
    let run = Command::new(program)
        .args(args)
        .env("PATH", path)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = timeout(COMMAND_TIMEOUT, run)
        .await
        .map_err(|_| format!("{} timed out", what()))?
        .map_err(|e| format!("{}: {e}", what()))?;
    if !out.status.success() {
        return Err(format!("{}: {}", what(), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub async fn iptables(args: &[&str]) -> Result<String, String> {
    run_cmd("iptables", &[&["-w", "3"], args].concat()).await
}

pub async fn install_input_firewall(carplay_port: u16) -> Result<(), String> {
    // Clear any stale chain left behind by a prior crash or busy teardown so `-N` cannot fail.
    remove_input_firewall().await;
    let port_end = carplay_port.saturating_add(CARPLAY_PORT_SPAN);
    let port_range = format!("{carplay_port}:{port_end}");
    let rules: [&[&str]; 10] = [
        &["-N", FIREWALL_CHAIN],
        &["-A", FIREWALL_CHAIN, "-p", "udp", "--dport", "67", "-j", "ACCEPT"],
        &["-A", FIREWALL_CHAIN, "-p", "udp", "--dport", "5353", "-j", "ACCEPT"],
        &["-A", FIREWALL_CHAIN, "-p", "udp", "--dport", "7999", "-j", "ACCEPT"],
        &["-A", FIREWALL_CHAIN, "-p", "tcp", "--dport", &port_range, "-j", "ACCEPT"],
        &["-A", FIREWALL_CHAIN, "-p", "udp", "--dport", &port_range, "-j", "ACCEPT"],
        &["-A", FIREWALL_CHAIN, "-p", "tcp", "!", "--syn", "-j", "ACCEPT"],
        &["-A", FIREWALL_CHAIN, "-p", "icmp", "-j", "ACCEPT"],
        &["-A", FIREWALL_CHAIN, "-j", "DROP"],
        &["-I", "INPUT", "1", "-i", SOFTAP_IFACE, "-j", FIREWALL_CHAIN],
    ];
    for rule in rules {
        iptables(rule).await?;
    }
    Ok(())
}

pub async fn remove_input_firewall() {
    for target in [FIREWALL_CHAIN, "ACCEPT"] {
        while iptables(&["-D", "INPUT", "-i", SOFTAP_IFACE, "-j", target]).await.is_ok() {}
    }
    let _ = iptables(&["-F", FIREWALL_CHAIN]).await;
    let _ = iptables(&["-X", FIREWALL_CHAIN]).await;
}
