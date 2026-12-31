//! Dual-mode DHCPv4 server bound to `ve-evui0` (`192.168.49.1/24`).
//!
//! - `Local` mode: omits Option 3 (Router) and Option 6 (DNS) so phones keep using their own 5G.
//! - `Cellular` mode: serves Option 3 (`192.168.49.1`) and Option 6 (configured/upstream DNS)
//!   so connected phones/iPads/laptops share the car's external-antenna 4G SIM connection.
//! - Short renewal timer (`T1 = 30s`, `Lease = 180s`) lets clients hot-switch between `Local`
//!   and `Cellular` routing without dropping active CarPlay / EVUI sessions.

use std::collections::{BTreeSet, HashMap};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::{BufMut, Bytes, BytesMut};
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::watch;

#[cfg(target_os = "linux")]
use crate::firewall::SOFTAP_IFACE;

pub const SOFTAP_IPV4: Ipv4Addr = Ipv4Addr::new(192, 168, 49, 1);
const SOFTAP_NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
const FALLBACK_DNS: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)];

const DHCP_LEASE_SECONDS: u32 = 180;
const DHCP_LEASE_EXPIRE_MS: u64 = (DHCP_LEASE_SECONDS as u64) * 1000;
const DHCP_PRUNE_INTERVAL: Duration = Duration::from_secs(15);
const DHCP_RENEW_T1_SECONDS: u32 = 30;
const DHCP_REBIND_T2_SECONDS: u32 = 150;
const DHCP_MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];
const DHCP_DISCOVER: u8 = 1;
const DHCP_OFFER: u8 = 2;
const DHCP_REQUEST: u8 = 3;
const DHCP_DECLINE: u8 = 4;
const DHCP_ACK: u8 = 5;
const DHCP_NAK: u8 = 6;
const DHCP_RELEASE: u8 = 7;

const POOL_FIRST_OCTET: u8 = 10;
const POOL_LAST_OCTET: u8 = 99;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ClientLease {
    pub ip: Ipv4Addr,
    pub mac: String,
    pub hostname: String,
    pub last_seen_ms: u64,
}

#[derive(Debug)]
pub struct DhcpReply {
    pub leased_ip: Ipv4Addr,
    pub bytes: Bytes,
    pub allow_unicast: bool,
    pub is_ack: bool,
}

#[derive(Debug, Default)]
pub struct DhcpOutcome {
    pub reply: Option<DhcpReply>,
    pub leases_changed: bool,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

pub fn open_socket() -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    #[cfg(target_os = "linux")]
    sock.bind_device(Some(SOFTAP_IFACE.as_bytes()))?;
    sock.set_broadcast(true)?;
    sock.set_nonblocking(true)?;
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 67).into())?;
    UdpSocket::from_std(sock.into())
}

pub async fn serve(
    sock: UdpSocket,
    pool: Arc<Mutex<DhcpPool>>,
    share_cellular: Arc<AtomicBool>,
    cellular_mtu: Arc<AtomicU16>,
    dns_servers: Arc<Mutex<Vec<Ipv4Addr>>>,
    clients_tx: watch::Sender<Vec<ClientLease>>,
) -> std::io::Result<()> {
    let everyone = SocketAddrV4::new(Ipv4Addr::BROADCAST, 68);
    let mut buf = [0u8; 1500];
    let mut prune_tick = tokio::time::interval(DHCP_PRUNE_INTERVAL);
    prune_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            recv = sock.recv_from(&mut buf) => {
                let (n, peer) = recv?;
                let cellular = share_cellular.load(Ordering::Acquire);
                let mtu = cellular_mtu.load(Ordering::Acquire);
                let dns_list = dns_servers.lock().unwrap().clone();
                let (outcome, snapshot) = {
                    let mut guard = pool.lock().unwrap();
                    let pruned = guard.prune_expired();
                    let outcome = guard.handle_packet(&buf[..n], cellular, mtu, &dns_list);
                    let snap = (outcome.leases_changed || pruned).then(|| guard.snapshot());
                    (outcome, snap)
                };
                if let Some(reply) = outcome.reply {
                    let dest = if reply.allow_unicast && peer.port() == 68 {
                        peer
                    } else {
                        std::net::SocketAddr::V4(everyone)
                    };
                    let _ = sock.send_to(&reply.bytes, dest).await;
                    if reply.is_ack {
                        tracing::info!(leased_ip = %reply.leased_ip, cellular, mtu, "hotspot DHCP ACK issued");
                    }
                }
                if let Some(list) = snapshot {
                    clients_tx.send_replace(list);
                }
            }
            _ = prune_tick.tick() => {
                let maybe_snap = {
                    let mut guard = pool.lock().unwrap();
                    guard.prune_expired().then(|| guard.snapshot())
                };
                if let Some(list) = maybe_snap {
                    clients_tx.send_replace(list);
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct LeaseSlot {
    ip: Ipv4Addr,
    hostname: String,
    used_seq: u64,
    last_seen_ms: u64,
}

#[derive(Debug, Default)]
pub struct DhcpPool {
    leases_by_mac: HashMap<[u8; 6], LeaseSlot>,
    requests: u64,
}

impl DhcpPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.leases_by_mac.clear();
    }

    pub fn prune_expired(&mut self) -> bool {
        self.prune_expired_at(now_epoch_ms())
    }

    pub fn prune_expired_at(&mut self, now_ms: u64) -> bool {
        let before = self.leases_by_mac.len();
        self.leases_by_mac
            .retain(|_, slot| now_ms.saturating_sub(slot.last_seen_ms) <= DHCP_LEASE_EXPIRE_MS);
        self.leases_by_mac.len() != before
    }

    pub fn snapshot(&self) -> Vec<ClientLease> {
        let now = now_epoch_ms();
        let mut list: Vec<ClientLease> = self
            .leases_by_mac
            .iter()
            .filter(|(_, slot)| now.saturating_sub(slot.last_seen_ms) <= DHCP_LEASE_EXPIRE_MS)
            .map(|(mac, slot)| ClientLease {
                ip: slot.ip,
                mac: format_mac(*mac),
                hostname: slot.hostname.clone(),
                last_seen_ms: slot.last_seen_ms,
            })
            .collect();
        list.sort_by_key(|c| c.ip);
        list
    }

    pub fn allocate_for_mac(&mut self, mac: [u8; 6], wanted: Option<Ipv4Addr>, hostname: Option<String>) -> Ipv4Addr {
        self.requests += 1;
        let now = now_epoch_ms();
        if let Some(slot) = self.leases_by_mac.get_mut(&mac) {
            slot.used_seq = self.requests;
            slot.last_seen_ms = now;
            if let Some(h) = hostname.filter(|s| !s.is_empty()) {
                slot.hostname = h;
            }
            return slot.ip;
        }
        let taken: BTreeSet<Ipv4Addr> = self.leases_by_mac.values().map(|s| s.ip).collect();
        let mut candidates = wanted
            .into_iter()
            .chain((POOL_FIRST_OCTET..=POOL_LAST_OCTET).map(|o| Ipv4Addr::new(192, 168, 49, o)))
            .filter(|ip| {
                let [a, b, c, d] = ip.octets();
                [a, b, c] == [192, 168, 49]
                    && (POOL_FIRST_OCTET..=POOL_LAST_OCTET).contains(&d)
                    && !taken.contains(ip)
            });
        let ip = candidates.next().unwrap_or_else(|| {
            let (&oldest, slot) = self
                .leases_by_mac
                .iter()
                .min_by_key(|(_, s)| s.used_seq)
                .expect("pool is full");
            let ip = slot.ip;
            self.leases_by_mac.remove(&oldest);
            ip
        });
        self.leases_by_mac.insert(
            mac,
            LeaseSlot {
                ip,
                hostname: hostname.unwrap_or_default(),
                used_seq: self.requests,
                last_seen_ms: now,
            },
        );
        ip
    }

    /// Process one BOOTP/DHCPv4 request (`:67`).
    pub fn handle_packet(&mut self, pkt: &[u8], share_cellular: bool, cellular_mtu: u16, dns_servers: &[Ipv4Addr]) -> DhcpOutcome {
        if pkt.len() < 240 || pkt[0] != 1 || pkt[1] != 1 || pkt[2] != 6 {
            return DhcpOutcome::default();
        }
        if pkt[236..240] != DHCP_MAGIC_COOKIE {
            return DhcpOutcome::default();
        }
        let xid = &pkt[4..8];
        let flags = &pkt[10..12];
        let mut chaddr = [0u8; 6];
        chaddr.copy_from_slice(&pkt[28..34]);

        let mut msg_type: Option<u8> = None;
        let mut requested: Option<Ipv4Addr> = None;
        let mut server_id: Option<Ipv4Addr> = None;
        let mut hostname: Option<String> = None;
        let mut opts = &pkt[240..];
        while !opts.is_empty() {
            let code = opts[0];
            if code == 255 {
                break;
            }
            if code == 0 {
                opts = &opts[1..];
                continue;
            }
            if opts.len() < 2 {
                return DhcpOutcome::default();
            }
            let len = usize::from(opts[1]);
            if opts.len() < 2 + len {
                return DhcpOutcome::default();
            }
            match code {
                53 if len == 1 => msg_type = Some(opts[2]),
                50 if len == 4 => requested = Some(Ipv4Addr::new(opts[2], opts[3], opts[4], opts[5])),
                54 if len == 4 => server_id = Some(Ipv4Addr::new(opts[2], opts[3], opts[4], opts[5])),
                12 if len > 0 && len <= 64 => {
                    let clean: String = String::from_utf8_lossy(&opts[2..2 + len])
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(40)
                        .collect();
                    if !clean.is_empty() {
                        hostname = Some(clean);
                    }
                }
                _ => {}
            }
            opts = &opts[2 + len..];
        }

        let Some(msg_type) = msg_type else {
            return DhcpOutcome::default();
        };
        if server_id.is_some_and(|s| s != SOFTAP_IPV4) {
            return DhcpOutcome::default();
        }
        if matches!(msg_type, DHCP_RELEASE | DHCP_DECLINE) {
            let removed = self.leases_by_mac.remove(&chaddr).is_some();
            return DhcpOutcome {
                reply: None,
                leases_changed: removed,
            };
        }

        let ciaddr = Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]);
        let wanted = requested.or((!ciaddr.is_unspecified()).then_some(ciaddr));
        let leased_ip = match msg_type {
            DHCP_DISCOVER | DHCP_REQUEST => self.allocate_for_mac(chaddr, wanted, hostname),
            _ => return DhcpOutcome::default(),
        };
        let reply_type = match msg_type {
            DHCP_DISCOVER => DHCP_OFFER,
            _ if wanted.is_some_and(|w| w != leased_ip) => DHCP_NAK,
            _ => DHCP_ACK,
        };

        let mut resp = BytesMut::with_capacity(320);
        resp.put_u8(2); // BOOTREPLY
        resp.put_u8(1); // Ethernet
        resp.put_u8(6); // HLEN
        resp.put_u8(0); // HOPS
        resp.put_slice(xid);
        resp.put_u16(0); // SECS
        resp.put_slice(flags);
        // RFC 2131: echo client's ciaddr on DHCPACK (e.g. unicast RENEW); 0 on OFFER/NAK.
        let reply_ciaddr = if reply_type == DHCP_ACK { ciaddr } else { Ipv4Addr::UNSPECIFIED };
        resp.put_slice(&reply_ciaddr.octets());
        let yiaddr = if reply_type == DHCP_NAK { Ipv4Addr::UNSPECIFIED } else { leased_ip };
        resp.put_slice(&yiaddr.octets());
        resp.put_slice(&SOFTAP_IPV4.octets());
        resp.put_u32(0); // GIADDR
        resp.put_slice(&chaddr);
        resp.put_bytes(0, 10);
        resp.put_bytes(0, 64 + 128);
        resp.put_slice(&DHCP_MAGIC_COOKIE);

        // Option 53: DHCP Message Type
        resp.put_slice(&[53, 1, reply_type]);
        // Option 54: DHCP Server Identifier
        resp.put_slice(&[54, 4]);
        resp.put_slice(&SOFTAP_IPV4.octets());
        if reply_type != DHCP_NAK {
            // Option 51: Lease Time (180s)
            resp.put_slice(&[51, 4]);
            resp.put_u32(DHCP_LEASE_SECONDS);
            // Option 58: Renewal T1 (30s -> fast hot-switch between Local and Cellular without disconnect)
            resp.put_slice(&[58, 4]);
            resp.put_u32(DHCP_RENEW_T1_SECONDS);
            // Option 59: Rebinding T2 (150s)
            resp.put_slice(&[59, 4]);
            resp.put_u32(DHCP_REBIND_T2_SECONDS);
            // Option 1: Subnet Mask
            resp.put_slice(&[1, 4]);
            resp.put_slice(&SOFTAP_NETMASK.octets());

            if share_cellular {
                // Option 3: Default Gateway (car hotspot)
                resp.put_slice(&[3, 4]);
                resp.put_slice(&SOFTAP_IPV4.octets());
                // Option 6: DNS Servers (auto upstream / global / CN / custom)
                let active_dns: &[Ipv4Addr] = if dns_servers.is_empty() { &FALLBACK_DNS } else { &dns_servers[..dns_servers.len().min(2)] };
                resp.put_slice(&[6, (active_dns.len() * 4) as u8]);
                for ip in active_dns {
                    resp.put_slice(&ip.octets());
                }
                // Option 26: Interface MTU (matches Tesla cellular uplink e.g. 1430 to prevent PMTUD blackholes)
                if (576..1500).contains(&cellular_mtu) {
                    resp.put_slice(&[26, 2]);
                    resp.put_u16(cellular_mtu);
                }
            }
        }
        resp.put_u8(255);

        let is_ack = reply_type == DHCP_ACK;
        let allow_unicast = !ciaddr.is_unspecified() && (flags[0] & 0x80) == 0 && is_ack;
        DhcpOutcome {
            reply: Some(DhcpReply {
                leased_ip,
                bytes: resp.freeze(),
                allow_unicast,
                is_ack,
            }),
            leases_changed: is_ack,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_req(mac: u8, msg: u8, extra: &[u8]) -> Vec<u8> {
        let mut req = vec![0u8; 240];
        req[..3].copy_from_slice(&[1, 1, 6]);
        req[4..8].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        req[28..34].copy_from_slice(&[0x02, 0x00, 0x00, 0x00, 0x00, mac]);
        req[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);
        req.extend_from_slice(&[53, 1, msg]);
        req.extend_from_slice(extra);
        req.push(255);
        req
    }

    fn option_codes(pkt: &[u8]) -> Vec<u8> {
        let mut opts = &pkt[240..];
        let mut out = Vec::new();
        while !opts.is_empty() && opts[0] != 255 {
            out.push(opts[0]);
            let len = usize::from(opts[1]);
            opts = &opts[2 + len..];
        }
        out
    }

    #[test]
    fn local_mode_omits_router_and_dns_while_cellular_mode_includes_them_with_30s_t1_and_mtu() {
        let mut pool = DhcpPool::new();
        let req = make_req(1, DHCP_DISCOVER, &[12, 6, b'i', b'P', b'h', b'o', b'n', b'e']);
        let dns = vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)];

        let local = pool.handle_packet(&req, false, 1430, &dns);
        let offer_local = local.reply.unwrap();
        assert_eq!(offer_local.leased_ip, Ipv4Addr::new(192, 168, 49, 10));
        let codes_local = option_codes(&offer_local.bytes);
        assert!(codes_local.contains(&58), "T1 renewal must be set");
        assert!(!codes_local.contains(&3));
        assert!(!codes_local.contains(&6));
        assert!(!codes_local.contains(&26));

        let cell = pool.handle_packet(&req, true, 1430, &dns);
        let offer_cell = cell.reply.unwrap();
        assert_eq!(offer_cell.leased_ip, offer_local.leased_ip);
        let codes_cell = option_codes(&offer_cell.bytes);
        assert!(codes_cell.contains(&3), "Cellular mode must include Option 3 Router");
        assert!(codes_cell.contains(&6), "Cellular mode must include Option 6 DNS");
        assert!(codes_cell.contains(&26), "Cellular mode with MTU < 1500 must include Option 26 MTU");
        assert!(offer_cell.bytes.windows(8).any(|w| w == [1, 1, 1, 1, 8, 8, 8, 8]));

        let snap = pool.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].hostname, "iPhone");
    }

    #[test]
    fn unicast_renew_echoes_ciaddr_and_release_or_expiry_removes_client() {
        let mut pool = DhcpPool::new();
        let dns = vec![Ipv4Addr::new(1, 1, 1, 1)];
        let mut renew = make_req(2, DHCP_REQUEST, &[]);
        renew[12..16].copy_from_slice(&[192, 168, 49, 10]);
        let ack = pool.handle_packet(&renew, true, 1430, &dns);
        assert!(ack.leases_changed);
        let reply = ack.reply.unwrap();
        assert!(reply.is_ack && reply.allow_unicast);
        assert_eq!(&reply.bytes[12..16], &[192, 168, 49, 10], "RFC 2131 requires echoing ciaddr on ACK");

        // Expiry removes inactive lease.
        let future = now_epoch_ms() + DHCP_LEASE_EXPIRE_MS + 1000;
        assert!(pool.prune_expired_at(future));
        assert!(pool.snapshot().is_empty());

        // Re-lease then DHCP_RELEASE immediately marks leases_changed.
        let _ = pool.handle_packet(&renew, false, 0, &dns);
        assert_eq!(pool.snapshot().len(), 1);
        let rel = make_req(2, DHCP_RELEASE, &[]);
        let out = pool.handle_packet(&rel, false, 0, &dns);
        assert!(out.reply.is_none());
        assert!(out.leases_changed);
        assert!(pool.snapshot().is_empty());
    }
}
