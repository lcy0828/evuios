//! Strictly-isolated Tesla cellular internet sharing (`eth0.2` / `table cellular`).
//!
//! Safety guarantees:
//! - Never modifies ConnMan routes, default routing table, or global `ip_forward`.
//! - Only activates when `eth0.2` (`192.168.20.2`) is UP+RUNNING, `table cellular` has
//!   `default via 192.168.20.1 dev eth0.2`, and per-interface kernel forwarding is already `1`.
//! - Outbound `FORWARD` rule explicitly excludes ALL private, CGNAT/Tailscale, loopback,
//!   link-local, multicast, and reserved ranges (including Tesla's `192.168.90.0/24` LAN).
//! - Records owned rules to a 0600 journal before installing, and withdraws them in reverse
//!   order on disable, cellular drop, shutdown, or crash recovery.

use std::io::Write;
use std::path::PathBuf;

use serde::Serialize;

use crate::firewall::{SOFTAP_IFACE, iptables, run_cmd};
use crate::status::ensure_private_dir;

const CELL_IFACE: &str = "eth0.2";
const CELL_IP: &str = "192.168.20.2";
const CELL_GATEWAY: &str = "192.168.20.1";
const DEFAULT_CELL_MTU: u16 = 1430;
const AP_SUBNET: &str = "192.168.49.0/24";
const AP_HOST_IP: &str = "192.168.49.1";
const AP_SAMPLE_CLIENT: &str = "192.168.49.10";
const RULE_PRIORITY: &str = "18220";
const ROUTE_PROBE_DST: &str = "223.5.5.5";

const BIT_ROUTE: u8 = 1 << 0;
const BIT_NAT: u8 = 1 << 1;
const BIT_REPLY: u8 = 1 << 2;
const BIT_OUTBOUND: u8 = 1 << 3;
const BIT_MSS: u8 = 1 << 4;
const ALL_BITS: u8 = BIT_ROUTE | BIT_NAT | BIT_REPLY | BIT_OUTBOUND | BIT_MSS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SimShareState {
    #[default]
    Off,
    WaitingAp,
    WaitingCellular,
    Active,
    Error,
}

impl SimShareState {
    pub fn is_active(self) -> bool {
        self == Self::Active
    }
}

pub struct SimShareController {
    journal_path: PathBuf,
    owned_mask: u8,
    initialized: bool,
    cell_mtu: u16,
    enabled_softap_forwarding: bool,
    mss_supported: Option<bool>,
}

impl SimShareController {
    pub fn new(journal_path: PathBuf) -> Self {
        Self {
            journal_path,
            owned_mask: 0,
            initialized: false,
            cell_mtu: DEFAULT_CELL_MTU,
            enabled_softap_forwarding: false,
            mss_supported: None,
        }
    }

    pub fn cellular_mtu(&self) -> u16 {
        self.cell_mtu
    }

    /// Synchronize kernel routing & NAT state with `(requested, ap_ready)`.
    pub async fn sync(&mut self, requested: bool, ap_ready: bool) -> SimShareState {
        if !self.initialized {
            self.recover_from_journal();
            if self.owned_mask != 0 && !self.withdraw().await {
                return SimShareState::Error;
            }
            self.initialized = true;
        }

        if !requested {
            return if self.withdraw().await { SimShareState::Off } else { SimShareState::Error };
        }
        if !ap_ready {
            return if self.withdraw().await { SimShareState::WaitingAp } else { SimShareState::Error };
        }

        match check_cellular_ready().await {
            CellularCheck::Ready { mtu } => {
                self.cell_mtu = mtu;
            }
            CellularCheck::Waiting => {
                let _ = self.withdraw().await;
                return SimShareState::WaitingCellular;
            }
            CellularCheck::Error(why) => {
                tracing::warn!("cellular share unavailable: {why}");
                let _ = self.withdraw().await;
                return SimShareState::Error;
            }
        }

        // Never modify Tesla's `eth0.2/forwarding` or global `ip_forward`, but safely enable
        // per-interface forwarding on our own newly created `ve-evui0` when needed.
        if !iface_forwarding_enabled(CELL_IFACE) {
            tracing::warn!("kernel per-interface IPv4 forwarding is disabled on {CELL_IFACE}");
            let _ = self.withdraw().await;
            return SimShareState::Error;
        }
        if !iface_forwarding_enabled(SOFTAP_IFACE) {
            if set_iface_forwarding(SOFTAP_IFACE, true) && iface_forwarding_enabled(SOFTAP_IFACE) {
                self.enabled_softap_forwarding = true;
            } else {
                tracing::warn!("kernel per-interface IPv4 forwarding is disabled on {SOFTAP_IFACE}");
                let _ = self.withdraw().await;
                return SimShareState::Error;
            }
        }

        if self.install().await {
            SimShareState::Active
        } else {
            let _ = self.withdraw().await;
            SimShareState::Error
        }
    }

    pub async fn withdraw(&mut self) -> bool {
        if self.enabled_softap_forwarding {
            let _ = set_iface_forwarding(SOFTAP_IFACE, false);
            self.enabled_softap_forwarding = false;
        }
        if self.owned_mask == 0 {
            let _ = std::fs::remove_file(&self.journal_path);
            return true;
        }
        // Reverse order: remove MSS clamp & outbound FORWARD first, policy route last.
        for bit in [BIT_MSS, BIT_OUTBOUND, BIT_REPLY, BIT_NAT, BIT_ROUTE] {
            if (self.owned_mask & bit) == 0 {
                continue;
            }
            let removed = delete_part(bit).await || !check_part_present(bit).await.unwrap_or(true);
            if removed {
                self.owned_mask &= !bit;
            }
        }
        if self.owned_mask == 0 {
            let _ = std::fs::remove_file(&self.journal_path);
            true
        } else {
            self.save_journal();
            false
        }
    }

    async fn install(&mut self) -> bool {
        for bit in [BIT_ROUTE, BIT_NAT, BIT_REPLY, BIT_OUTBOUND] {
            if bit == BIT_NAT && !verify_client_cellular_route().await {
                tracing::warn!("policy route lookup did not resolve via {CELL_GATEWAY} dev {CELL_IFACE}");
                return false;
            }
            match check_part_present(bit).await {
                Ok(true) => {
                    if (self.owned_mask & bit) == 0 {
                        self.owned_mask |= bit;
                        self.save_journal();
                    }
                    continue;
                }
                Ok(false) => {}
                Err(why) => {
                    tracing::warn!("sim_share rule check failed: {why}");
                    return false;
                }
            }
            let next_mask = self.owned_mask | bit;
            self.owned_mask = next_mask;
            self.save_journal();
            if !add_part(bit).await {
                return false;
            }
        }
        // Best-effort TCP MSS clamping for MTU < 1500 cellular uplinks (e.g. Tesla `eth0.2` MTU 1430).
        // If the kernel lacks `xt_TCPMSS`, cache the result so 5 s ticks do not spam logs/journal,
        // and rely on DHCP Option 26 (MTU) to prevent PMTUD blackholes.
        if self.mss_supported != Some(false) {
            match check_part_present(BIT_MSS).await {
                Ok(true) => {
                    self.mss_supported = Some(true);
                    if (self.owned_mask & BIT_MSS) == 0 {
                        self.owned_mask |= BIT_MSS;
                        self.save_journal();
                    }
                }
                Ok(false) => {
                    self.owned_mask |= BIT_MSS;
                    self.save_journal();
                    if add_part(BIT_MSS).await {
                        self.mss_supported = Some(true);
                    } else {
                        tracing::warn!("optional TCPMSS clamp rule unavailable; relying on DHCP Option 26 MTU");
                        self.mss_supported = Some(false);
                        self.owned_mask &= !BIT_MSS;
                        self.save_journal();
                    }
                }
                Err(_) => {}
            }
        }
        true
    }

    fn save_journal(&self) {
        if let Some(parent) = self.journal_path.parent() {
            ensure_private_dir(parent);
        }
        let tmp = self
            .journal_path
            .with_extension(format!("journal.new.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        if let Ok(mut f) = opts.open(&tmp) {
            let line = format!("v1 {} {} {}\n", SOFTAP_IFACE, AP_SUBNET, self.owned_mask);
            if f.write_all(line.as_bytes()).is_ok() {
                let _ = std::fs::rename(&tmp, &self.journal_path);
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }

    fn recover_from_journal(&mut self) {
        let Ok(raw) = std::fs::read_to_string(&self.journal_path) else {
            return;
        };
        let parts: Vec<&str> = raw.split_whitespace().collect();
        if parts.len() == 4
            && parts[0] == "v1"
            && parts[1] == SOFTAP_IFACE
            && parts[2] == AP_SUBNET
            && let Ok(mask) = parts[3].parse::<u8>()
        {
            self.owned_mask = mask & ALL_BITS;
        }
    }
}

enum CellularCheck {
    Ready { mtu: u16 },
    Waiting,
    Error(String),
}

async fn check_cellular_ready() -> CellularCheck {
    let Ok(addr_out) = run_cmd("ip", &["-4", "addr", "show", "dev", CELL_IFACE]).await else {
        return CellularCheck::Waiting;
    };
    if !parse_cellular_addr_ready(&addr_out) {
        return CellularCheck::Waiting;
    }
    let mtu = parse_cellular_mtu(&addr_out).unwrap_or(DEFAULT_CELL_MTU);
    match run_cmd("ip", &["route", "show", "table", "cellular", "default"]).await {
        Ok(routes) if parse_cellular_default_route(&routes) => CellularCheck::Ready { mtu },
        Ok(_) => CellularCheck::Waiting,
        Err(e) => CellularCheck::Error(e),
    }
}

fn parse_cellular_addr_ready(ip_addr_out: &str) -> bool {
    let has_up = ip_addr_out.contains("UP") && !ip_addr_out.contains("NO-CARRIER");
    let has_ip = ip_addr_out.contains(&format!("inet {CELL_IP}/"));
    has_up && has_ip
}

fn parse_cellular_mtu(ip_addr_out: &str) -> Option<u16> {
    let mut tokens = ip_addr_out.split_whitespace();
    while let Some(tok) = tokens.next() {
        if tok == "mtu" {
            return tokens
                .next()
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|m| (576..=1500).contains(m));
        }
    }
    None
}

fn parse_cellular_default_route(routes: &str) -> bool {
    let prefix = format!("default via {CELL_GATEWAY} dev {CELL_IFACE}");
    routes.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with(&prefix) && !trimmed.contains("linkdown")
    })
}

fn is_our_cellular_rule(output: &str) -> bool {
    let lines: Vec<&str> = output.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.len() != 1 {
        return false;
    }
    let tokens: Vec<&str> = lines[0].split_whitespace().collect();
    let prio = format!("{RULE_PRIORITY}:");
    let expected_normal = [prio.as_str(), "from", AP_SUBNET, "iif", SOFTAP_IFACE, "lookup", "cellular"];
    let expected_detached = [
        prio.as_str(),
        "from",
        AP_SUBNET,
        "iif",
        SOFTAP_IFACE,
        "[detached]",
        "lookup",
        "cellular",
    ];
    tokens.as_slice() == expected_normal || tokens.as_slice() == expected_detached
}

fn iface_forwarding_enabled(iface: &str) -> bool {
    std::fs::read_to_string(format!("/proc/sys/net/ipv4/conf/{iface}/forwarding"))
        .is_ok_and(|s| s.trim() == "1")
}

fn set_iface_forwarding(iface: &str, enabled: bool) -> bool {
    std::fs::write(
        format!("/proc/sys/net/ipv4/conf/{iface}/forwarding"),
        if enabled { "1" } else { "0" },
    )
    .is_ok()
}

async fn verify_client_cellular_route() -> bool {
    let Ok(out) = run_cmd("ip", &["route", "get", ROUTE_PROBE_DST, "from", AP_SAMPLE_CLIENT, "iif", SOFTAP_IFACE]).await
    else {
        return false;
    };
    let needle = format!(" via {CELL_GATEWAY} dev {CELL_IFACE}");
    out.contains(&needle) && !out.contains("linkdown")
}

fn outbound_forward_args(op: &'static str, pos: Option<&'static str>) -> Vec<&'static str> {
    let mut args = vec![op, "FORWARD"];
    if let Some(p) = pos {
        args.push(p);
    }
    args.extend_from_slice(&[
        "-i", SOFTAP_IFACE,
        "-o", CELL_IFACE,
        "-s", AP_SUBNET,
        "-m", "conntrack", "--ctstate", "NEW,ESTABLISHED,RELATED",
        "-m", "iprange", "!", "--dst-range", "0.0.0.0-0.255.255.255",
        "-m", "iprange", "!", "--dst-range", "10.0.0.0-10.255.255.255",
        "-m", "iprange", "!", "--dst-range", "100.64.0.0-100.127.255.255",
        "-m", "iprange", "!", "--dst-range", "127.0.0.0-127.255.255.255",
        "-m", "iprange", "!", "--dst-range", "169.254.0.0-169.254.255.255",
        "-m", "iprange", "!", "--dst-range", "172.16.0.0-172.31.255.255",
        "-m", "iprange", "!", "--dst-range", "192.168.0.0-192.168.255.255",
        "-m", "iprange", "!", "--dst-range", "224.0.0.0-255.255.255.255",
        "-j", "ACCEPT",
    ]);
    args
}

fn mss_clamp_args(op: &'static str, pos: Option<&'static str>) -> Vec<&'static str> {
    let mut args = vec!["-t", "mangle", op, "FORWARD"];
    if let Some(p) = pos {
        args.push(p);
    }
    args.extend_from_slice(&[
        "-i", SOFTAP_IFACE,
        "-o", CELL_IFACE,
        "-s", AP_SUBNET,
        "-p", "tcp",
        "--tcp-flags", "SYN,RST", "SYN",
        "-j", "TCPMSS",
        "--clamp-mss-to-pmtu",
    ]);
    args
}

async fn check_part_present(bit: u8) -> Result<bool, String> {
    match bit {
        BIT_ROUTE => {
            let out = run_cmd("ip", &["rule", "show", "pref", RULE_PRIORITY]).await?;
            let trimmed = out.trim();
            if trimmed.is_empty() {
                return Ok(false);
            }
            if is_our_cellular_rule(trimmed) {
                Ok(true)
            } else {
                Err(format!("ip rule pref {RULE_PRIORITY} owned by another policy: {trimmed}"))
            }
        }
        BIT_NAT => {
            let self_range = format!("{AP_HOST_IP}-{AP_HOST_IP}");
            Ok(iptables(&[
                "-t", "nat", "-C", "POSTROUTING",
                "-s", AP_SUBNET,
                "-o", CELL_IFACE,
                "-m", "iprange", "!", "--src-range", &self_range,
                "-j", "MASQUERADE",
            ])
            .await
            .is_ok())
        }
        BIT_REPLY => Ok(iptables(&[
            "-C", "FORWARD",
            "-i", CELL_IFACE,
            "-o", SOFTAP_IFACE,
            "-d", AP_SUBNET,
            "-m", "conntrack", "--ctstate", "ESTABLISHED,RELATED",
            "-j", "ACCEPT",
        ])
        .await
        .is_ok()),
        BIT_OUTBOUND => {
            let args = outbound_forward_args("-C", None);
            Ok(iptables(&args).await.is_ok())
        }
        BIT_MSS => {
            let args = mss_clamp_args("-C", None);
            Ok(iptables(&args).await.is_ok())
        }
        _ => Ok(false),
    }
}

async fn add_part(bit: u8) -> bool {
    match bit {
        BIT_ROUTE => run_cmd(
            "ip",
            &["rule", "add", "pref", RULE_PRIORITY, "from", AP_SUBNET, "iif", SOFTAP_IFACE, "lookup", "cellular"],
        )
        .await
        .is_ok(),
        BIT_NAT => {
            let self_range = format!("{AP_HOST_IP}-{AP_HOST_IP}");
            iptables(&[
                "-t", "nat", "-I", "POSTROUTING", "1",
                "-s", AP_SUBNET,
                "-o", CELL_IFACE,
                "-m", "iprange", "!", "--src-range", &self_range,
                "-j", "MASQUERADE",
            ])
            .await
            .is_ok()
        }
        BIT_REPLY => iptables(&[
            "-I", "FORWARD", "1",
            "-i", CELL_IFACE,
            "-o", SOFTAP_IFACE,
            "-d", AP_SUBNET,
            "-m", "conntrack", "--ctstate", "ESTABLISHED,RELATED",
            "-j", "ACCEPT",
        ])
        .await
        .is_ok(),
        BIT_OUTBOUND => {
            let args = outbound_forward_args("-I", Some("1"));
            iptables(&args).await.is_ok()
        }
        BIT_MSS => {
            let args = mss_clamp_args("-I", Some("1"));
            iptables(&args).await.is_ok()
        }
        _ => false,
    }
}

async fn delete_part(bit: u8) -> bool {
    match bit {
        BIT_ROUTE => run_cmd(
            "ip",
            &["rule", "del", "pref", RULE_PRIORITY, "from", AP_SUBNET, "iif", SOFTAP_IFACE, "lookup", "cellular"],
        )
        .await
        .is_ok(),
        BIT_NAT => {
            let self_range = format!("{AP_HOST_IP}-{AP_HOST_IP}");
            iptables(&[
                "-t", "nat", "-D", "POSTROUTING",
                "-s", AP_SUBNET,
                "-o", CELL_IFACE,
                "-m", "iprange", "!", "--src-range", &self_range,
                "-j", "MASQUERADE",
            ])
            .await
            .is_ok()
        }
        BIT_REPLY => iptables(&[
            "-D", "FORWARD",
            "-i", CELL_IFACE,
            "-o", SOFTAP_IFACE,
            "-d", AP_SUBNET,
            "-m", "conntrack", "--ctstate", "ESTABLISHED,RELATED",
            "-j", "ACCEPT",
        ])
        .await
        .is_ok(),
        BIT_OUTBOUND => {
            let args = outbound_forward_args("-D", None);
            iptables(&args).await.is_ok()
        }
        BIT_MSS => {
            let args = mss_clamp_args("-D", None);
            iptables(&args).await.is_ok()
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_tesla_eth0_2_and_cellular_table_and_mtu() {
        let addr_out = "309: eth0.2@eth0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1430\n    inet 192.168.20.2/24 brd 192.168.20.255 scope global eth0.2\n";
        assert!(parse_cellular_addr_ready(addr_out));
        assert_eq!(parse_cellular_mtu(addr_out), Some(1430));
        assert!(!parse_cellular_addr_ready("309: eth0.2@eth0: <NO-CARRIER,UP>\n    inet 192.168.20.2/24\n"));
        assert!(parse_cellular_default_route("default via 192.168.20.1 dev eth0.2 \n"));
        assert!(!parse_cellular_default_route("default via 192.168.20.1 dev eth0.2 linkdown\n"));
    }

    #[test]
    fn recognizes_our_policy_rule_including_detached_after_sleep() {
        assert!(is_our_cellular_rule("18220:\tfrom 192.168.49.0/24 iif ve-evui0 lookup cellular "));
        assert!(is_our_cellular_rule("18220:\tfrom 192.168.49.0/24 iif ve-evui0 [detached] lookup cellular"));
        assert!(!is_our_cellular_rule("18220:\tfrom 192.168.90.0/24 iif wlan0 lookup cellular"));
        assert!(!is_our_cellular_rule("18220:\tfrom 192.168.49.0/24 iif ve-evui0 lookup main"));
    }

    #[test]
    fn outbound_forward_inserts_at_top_and_excludes_all_private_and_vehicle_subnets() {
        let args = outbound_forward_args("-I", Some("1"));
        assert_eq!(&args[..3], &["-I", "FORWARD", "1"]);
        for blocked in [
            "10.0.0.0-10.255.255.255",
            "100.64.0.0-100.127.255.255",
            "127.0.0.0-127.255.255.255",
            "169.254.0.0-169.254.255.255",
            "172.16.0.0-172.31.255.255",
            "192.168.0.0-192.168.255.255",
            "224.0.0.0-255.255.255.255",
        ] {
            assert!(args.contains(&blocked), "missing private subnet exclusion {blocked}");
        }
        let mss = mss_clamp_args("-I", Some("1"));
        assert_eq!(&mss[..5], &["-t", "mangle", "-I", "FORWARD", "1"]);
        assert!(mss.contains(&"--clamp-mss-to-pmtu"));
    }

    #[test]
    fn journal_save_and_recover_roundtrips_owned_mask() {
        let path = std::env::temp_dir().join(format!("evui-simshare-{}.journal", std::process::id()));
        let mut c1 = SimShareController::new(path.clone());
        c1.owned_mask = BIT_ROUTE | BIT_NAT | BIT_REPLY | BIT_MSS;
        c1.save_journal();

        let mut c2 = SimShareController::new(path.clone());
        c2.recover_from_journal();
        assert_eq!(c2.owned_mask, BIT_ROUTE | BIT_NAT | BIT_REPLY | BIT_MSS);
        let _ = std::fs::remove_file(&path);
    }
}
