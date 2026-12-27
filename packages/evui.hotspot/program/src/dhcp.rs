//! Dual-mode DHCPv4 server bound to `ve-evui0` (`192.168.49.1/24`).
//!
//! - `Local` mode: omits Option 3 (Router) and Option 6 (DNS) so phones keep using their own 5G.
//! - `Cellular` mode: serves Option 3 (`192.168.49.1`) and Option 6 (`223.5.5.5`, `119.29.29.29`)
//!   so connected phones/iPads/laptops share the car's external-antenna 4G SIM connection.
//! - Short renewal timer (`T1 = 30s`, `Lease = 180s`) lets clients hot-switch between `Local`
//!   and `Cellular` routing without dropping active CarPlay / EVUI sessions.

use std::collections::{BTreeSet, HashMap};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::{BufMut, Bytes, BytesMut};
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::watch;

#[cfg(target_os = "linux")]
use crate::firewall::SOFTAP_IFACE;

pub const SOFTAP_IPV4: Ipv4Addr = Ipv4Addr::new(192, 168, 49, 1);
const SOFTAP_NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
const DNS_PRIMARY: Ipv4Addr = Ipv4Addr::new(223, 5, 5, 5);
const DNS_SECONDARY: Ipv4Addr = Ipv4Addr::new(119, 29, 29, 29);

const DHCP_LEASE_SECONDS: u32 = 180;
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
    clients_tx: watch::Sender<Vec<ClientLease>>,
) -> std::io::Result<()> {
    let everyone = SocketAddrV4::new(Ipv4Addr::BROADCAST, 68);
    let mut buf = [0u8; 1500];
    loop {
        let (n, peer) = sock.recv_from(&mut buf).await?;
        let cellular = share_cellular.load(Ordering::Acquire);
        let (reply, snapshot) = {
            let mut guard = pool.lock().unwrap();
            let reply = guard.handle_packet(&buf[..n], cellular);
            let snap = if reply.is_some() { Some(guard.snapshot()) } else { None };
            (reply, snap)
        };
        if let Some((leased_ip, bytes, unicast)) = reply {
            let dest = if unicast && peer.port() == 68 {
                peer
            } else {
                std::net::SocketAddr::V4(everyone)
            };
            let _ = sock.send_to(&bytes, dest).await;
            if bytes.len() > 243 && bytes[242] == DHCP_ACK {
                tracing::info!(%leased_ip, cellular, "hotspot DHCP ACK issued");
                if let Some(list) = snapshot {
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

    pub fn snapshot(&self) -> Vec<ClientLease> {
        let mut list: Vec<ClientLease> = self
            .leases_by_mac
            .iter()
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

    /// Process one BOOTP/DHCPv4 request (`:67`) and return `(leased_ip, reply_bytes, allow_unicast)`.
    pub fn handle_packet(&mut self, pkt: &[u8], share_cellular: bool) -> Option<(Ipv4Addr, Bytes, bool)> {
        if pkt.len() < 240 || pkt[0] != 1 || pkt[1] != 1 || pkt[2] != 6 {
            return None;
        }
        if pkt[236..240] != DHCP_MAGIC_COOKIE {
            return None;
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
                return None;
            }
            let len = usize::from(opts[1]);
            if opts.len() < 2 + len {
                return None;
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

        let msg_type = msg_type?;
        if server_id.is_some_and(|s| s != SOFTAP_IPV4) {
            return None;
        }
        if matches!(msg_type, DHCP_RELEASE | DHCP_DECLINE) {
            self.leases_by_mac.remove(&chaddr);
            return None;
        }

        let ciaddr = Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]);
        let wanted = requested.or((!ciaddr.is_unspecified()).then_some(ciaddr));
        let leased_ip = match msg_type {
            DHCP_DISCOVER | DHCP_REQUEST => self.allocate_for_mac(chaddr, wanted, hostname),
            _ => return None,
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
        resp.put_u32(0); // CIADDR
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
                // Option 6: DNS Servers (China-fast AliDNS + DNSPod)
                resp.put_slice(&[6, 8]);
                resp.put_slice(&DNS_PRIMARY.octets());
                resp.put_slice(&DNS_SECONDARY.octets());
            }
        }
        resp.put_u8(255);

        let allow_unicast = !ciaddr.is_unspecified() && (flags[0] & 0x80) == 0 && reply_type == DHCP_ACK;
        Some((leased_ip, resp.freeze(), allow_unicast))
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
    fn local_mode_omits_router_and_dns_while_cellular_mode_includes_them_with_30s_t1() {
        let mut pool = DhcpPool::new();
        let req = make_req(1, DHCP_DISCOVER, &[12, 6, b'i', b'P', b'h', b'o', b'n', b'e']);

        let (ip_local, offer_local, _) = pool.handle_packet(&req, false).unwrap();
        assert_eq!(ip_local, Ipv4Addr::new(192, 168, 49, 10));
        let codes_local = option_codes(&offer_local);
        assert!(codes_local.contains(&58), "T1 renewal must be set");
        assert!(!codes_local.contains(&3));
        assert!(!codes_local.contains(&6));

        let (ip_cell, offer_cell, _) = pool.handle_packet(&req, true).unwrap();
        assert_eq!(ip_cell, ip_local);
        let codes_cell = option_codes(&offer_cell);
        assert!(codes_cell.contains(&3), "Cellular mode must include Option 3 Router");
        assert!(codes_cell.contains(&6), "Cellular mode must include Option 6 DNS");

        let snap = pool.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].hostname, "iPhone");
    }
}
