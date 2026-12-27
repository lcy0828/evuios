//! Finds things in the owner's network by the names they announce (multicast DNS, RFC 6762 and 6763).
//! Only questions, and only while the owner is choosing or a `.local` name is needed. Every answer
//! comes from strangers: sizes are limited and nothing in it is trusted beyond "try there".

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::time::Instant;

const GROUP: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), 5353);
const A: u16 = 1;
const PTR: u16 = 12;
const SRV: u16 = 33;
/// More than any home has; stops a flood.
const MAX_HEARD: usize = 64;
const AGAIN: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// As the device calls itself.
    pub name: String,
    pub service: String,
    /// Ends in `.local`.
    pub host: String,
    pub port: u16,
    pub ip: Ipv4Addr,
}

#[derive(Default, Debug)]
struct Heard {
    /// Full instance name -> what to show, service type.
    instances: BTreeMap<String, (String, String)>,
    places: BTreeMap<String, (String, u16)>,
    addresses: BTreeMap<String, Ipv4Addr>,
}

/// Labels of the name at `at`, which moves behind it.
fn read_name(p: &[u8], at: &mut usize) -> Option<Vec<String>> {
    let mut labels = Vec::new();
    let (mut i, mut end, mut total) = (*at, None, 0);
    loop {
        let n = usize::from(*p.get(i)?);
        match n {
            0 => {
                *at = end.unwrap_or(i + 1);
                return Some(labels);
            }
            1..=63 => {
                labels.push(String::from_utf8_lossy(p.get(i + 1..i + 1 + n)?).into_owned());
                i += 1 + n;
                total += 1 + n;
            }
            // A pointer may only lead backwards, so this ends.
            192.. => {
                let to = (n & 0x3f) << 8 | usize::from(*p.get(i + 1)?);
                end = end.or(Some(i + 2));
                if to >= i {
                    return None;
                }
                i = to;
                total += 2;
            }
            _ => return None,
        }
        if total > 255 {
            return None;
        }
    }
}

fn key(labels: &[String]) -> String {
    labels.join(".").to_ascii_lowercase()
}

impl Heard {
    fn hear(&mut self, p: &[u8], wanted: &[String]) -> Option<()> {
        let word = |i: usize| Some(u16::from_be_bytes([*p.get(i)?, *p.get(i + 1)?]));
        // Only answers without an error.
        if word(2)? & 0x800f != 0x8000 {
            return None;
        }
        let mut at = 12;
        for _ in 0..word(4)? {
            read_name(p, &mut at)?;
            at += 4;
        }
        let records = u32::from(word(6)?) + u32::from(word(8)?) + u32::from(word(10)?);
        for _ in 0..records.min(256) {
            let owner = read_name(p, &mut at)?;
            let (kind, len) = (word(at)?, usize::from(word(at + 8)?));
            let data = at + 10;
            at = data + len;
            p.get(data..at)?;
            let owner = key(&owner);
            match kind {
                PTR if self.instances.len() < MAX_HEARD => {
                    let Some(service) = wanted.iter().find(|w| **w == owner) else { continue };
                    let full = read_name(p, &mut { data })?;
                    let shown: String = full.first()?.chars().filter(|c| !evpkg_spec::misleads(*c)).take(40).collect();
                    self.instances.insert(key(&full), (shown, service.trim_end_matches(".local").to_owned()));
                }
                SRV if self.places.len() < MAX_HEARD && len > 6 => {
                    let host = key(&read_name(p, &mut { data + 6 })?);
                    if is_local_host(&host) {
                        self.places.insert(owner, (host, word(data + 4)?));
                    }
                }
                A if self.addresses.len() < MAX_HEARD && len == 4 => {
                    self.addresses.insert(owner, Ipv4Addr::new(p[data], p[data + 1], p[data + 2], p[data + 3]));
                }
                _ => {}
            }
        }
        Some(())
    }

    /// What is still needed to turn names into addresses.
    fn missing(&self) -> Vec<(String, u16)> {
        let places = self.instances.keys().filter(|i| !self.places.contains_key(*i)).map(|i| (i.clone(), SRV));
        let hosts = self.places.values().filter(|(h, _)| !self.addresses.contains_key(h)).map(|(h, _)| (h.clone(), A));
        places.chain(hosts).collect()
    }

    fn found(&self) -> Vec<Found> {
        let mut out: Vec<Found> = Vec::new();
        for (full, (name, service)) in &self.instances {
            let Some((host, port)) = self.places.get(full) else { continue };
            let Some(ip) = self.addresses.get(host) else { continue };
            // One box often announces itself twice.
            if !out.iter().any(|f| (&f.host, f.port) == (host, *port)) {
                out.push(Found { name: name.clone(), service: service.clone(), host: host.clone(), port: *port, ip: *ip });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

/// `shelly1-a4cf12.local`: safe to put into an address.
pub fn is_local_host(h: &str) -> bool {
    h.strip_suffix(".local").is_some_and(|n| {
        h.len() <= 253 && n.split('.').all(|l| (1..=63).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    })
}

fn question(asked: &[(String, u16)]) -> Vec<u8> {
    let mut p = vec![0; 12];
    let mut n = 0u16;
    for (name, kind) in asked {
        let mut q = Vec::new();
        for l in name.split('.').filter(|l| (1..=63).contains(&l.len())) {
            q.push(l.len() as u8);
            q.extend_from_slice(l.as_bytes());
        }
        q.push(0);
        q.extend_from_slice(&kind.to_be_bytes());
        // The top bit asks for the answer to be sent to us alone.
        q.extend_from_slice(&0x8001u16.to_be_bytes());
        if p.len() + q.len() > 1400 {
            break;
        }
        p.extend_from_slice(&q);
        n += 1;
    }
    p[4..6].copy_from_slice(&n.to_be_bytes());
    p
}

async fn talk(first: &[(String, u16)], wanted: &[String], wait: Duration, enough: impl Fn(&Heard) -> bool) -> Heard {
    let mut heard = Heard::default();
    // Nobody is asked inside the car's own network.
    let Some(IpAddr::V4(here)) = crate::devices::source_for(GROUP.ip()).filter(|ip| !evpkg_spec::net::is_car_network(*ip)) else { return heard };
    let Ok(s) = UdpSocket::bind((here, 0)).await else { return heard };
    let (end, mut again) = (Instant::now() + wait, Instant::now());
    let mut buf = vec![0u8; 9000];
    while Instant::now() < end && !enough(&heard) {
        if Instant::now() >= again {
            let mut q = first.to_vec();
            q.extend(heard.missing());
            let _ = s.send_to(&question(&q), GROUP).await;
            again = Instant::now() + AGAIN;
        }
        let Ok(Ok((n, _))) = tokio::time::timeout_at(end.min(again), s.recv_from(&mut buf)).await else { continue };
        let before = heard.missing();
        let _ = heard.hear(&buf[..n], wanted);
        if heard.missing().iter().any(|m| !before.contains(m)) {
            again = Instant::now();
        }
    }
    heard
}

/// Everything that announces one of these services within `wait`.
pub async fn find(services: &[String], wait: Duration) -> Vec<Found> {
    let wanted: Vec<String> = services.iter().map(|s| format!("{s}.local")).collect();
    let asked: Vec<_> = wanted.iter().map(|w| (w.clone(), PTR)).collect();
    talk(&asked, &wanted, wait, |_| false).await.found()
}

/// The address behind a `.local` name.
pub async fn resolve(host: &str, wait: Duration) -> Option<Ipv4Addr> {
    let host = host.to_ascii_lowercase();
    talk(&[(host.clone(), A)], &[], wait, |h| h.addresses.contains_key(&host)).await.addresses.remove(&host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(labels: &[&str]) -> Vec<u8> {
        labels.iter().flat_map(|l| [&[l.len() as u8][..], l.as_bytes()].concat()).chain([0]).collect()
    }

    fn record(owner: &[u8], kind: u16, data: &[u8]) -> Vec<u8> {
        [owner, &kind.to_be_bytes(), &[0x80, 1, 0, 0, 0, 120], &(data.len() as u16).to_be_bytes(), data].concat()
    }

    fn answer(records: &[Vec<u8>]) -> Vec<u8> {
        let mut p = vec![0, 0, 0x84, 0, 0, 0, 0, records.len() as u8, 0, 0, 0, 0];
        records.iter().for_each(|r| p.extend_from_slice(r));
        p
    }

    fn lamp() -> Vec<u8> {
        let service = name(&["_shelly", "_tcp", "local"]);
        // "客厅. 灯" + pointer to the service name at 12.
        let instance = [&[11u8][..], "客厅. 灯".as_bytes(), &[0xc0, 12]].concat();
        let host = name(&["Shelly1-AB", "local"]);
        answer(&[
            record(&service, PTR, &instance),
            record(&instance, SRV, &[&[0, 0, 0, 0, 0, 80][..], &host].concat()),
            record(&host, A, &[192, 168, 1, 20]),
        ])
    }

    #[test]
    fn a_device_is_put_together_from_its_records() {
        let wanted = vec!["_shelly._tcp.local".to_owned()];
        let mut h = Heard::default();
        h.hear(&lamp(), &wanted).unwrap();
        assert!(h.missing().is_empty());
        let f = h.found();
        assert_eq!((f.len(), f[0].name.as_str(), f[0].host.as_str(), f[0].port), (1, "客厅. 灯", "shelly1-ab.local", 80));
        // Nobody asked for this kind.
        let mut h = Heard::default();
        h.hear(&lamp(), &["_http._tcp.local".to_owned()]).unwrap();
        assert!(h.found().is_empty());
        // Only the name is known: ask on.
        let mut h = Heard::default();
        h.hear(&answer(&[record(&name(&["_http", "_tcp", "local"]), PTR, &name(&["NAS", "_http", "_tcp", "local"]))]), &["_http._tcp.local".into()]);
        assert_eq!(h.missing(), [("nas._http._tcp.local".to_owned(), SRV)]);
    }

    #[test]
    fn hostile_answers_neither_crash_nor_loop() {
        let wanted = vec!["_shelly._tcp.local".to_owned()];
        let good = lamp();
        for n in 0..good.len() {
            let _ = Heard::default().hear(&good[..n], &wanted);
        }
        let mut x = 0x9e37_79b9_u32;
        for _ in 0..60_000 {
            let mut p = good.clone();
            for _ in 0..4 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let i = x as usize % p.len();
                p[i] = (x >> 24) as u8;
            }
            let mut h = Heard::default();
            let _ = h.hear(&p, &wanted);
            assert!(h.found().iter().all(|f| is_local_host(&f.host) && !f.name.chars().any(char::is_control)));
        }
        // A name that points at itself.
        assert_eq!(read_name(&[0xc0, 0], &mut 0), None);
        for bad in ["evil.com", ".local", "a b.local", "a/b.local", "a..local"] {
            assert!(!is_local_host(bad), "{bad}");
        }
    }

    #[test]
    fn questions_are_well_formed() {
        let q = question(&[("_http._tcp.local".into(), PTR), ("x.local".into(), A)]);
        let mut at = 12;
        assert_eq!(read_name(&q, &mut at).unwrap().join("."), "_http._tcp.local");
        assert_eq!((q[5], &q[at..at + 4]), (2, &[0, 12, 0x80, 1][..]));
    }
}
