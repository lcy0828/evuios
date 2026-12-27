//! Things at the owner's home (or a server of their own), each linked to one app by the owner.
//!
//! The app knows a name such as "gate" and nothing else: not the address, not what else is there.
//! Before every request it is checked again that the address is not part of the car, and that this
//! is still the network the owner linked it in. `192.168.1.20` is somebody else's in a hotel.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::device::{Device, Speaks};
use evpkg_spec::net::{ends_in_number, is_car_network};
use evpkg_spec::{Cap, Manifest, sha256_hex};
use evuios_api::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bus::To;
use crate::core::Core;
use crate::fetch::{self, AppRequest, Patience, Reach, Reply};
use crate::prompts::{self, Choice};
use crate::wire::{self, Line, Proof};
use crate::{api, mdns, state::Saved};

const LOOK_FOR: Duration = Duration::from_millis(1800);
/// Answers normally arrive within a few milliseconds.
const NAME_WITHIN: Duration = Duration::from_millis(1500);
const REMEMBER_NAME: Duration = Duration::from_secs(120);
const ANSWER_WITHIN: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Linked {
    /// `http://shelly1-ab.local` or `https://ha.example.com:8123`, without a path.
    pub address: String,
    #[serde(default)]
    pub name: String,
    /// Stands for the network it was linked in. `None`: could not be told, or does not matter.
    #[serde(default)]
    pub network: Option<String>,
    /// The key of a certificate nobody else vouches for.
    #[serde(default)]
    pub key: Option<String>,
}

/// App -> device id -> where it is.
pub type Links = BTreeMap<String, BTreeMap<String, Linked>>;

pub struct Devices {
    pub links: Saved<Links>,
    names: Mutex<BTreeMap<String, (Ipv4Addr, Instant)>>,
}

impl Devices {
    pub fn open(path: std::path::PathBuf) -> Self {
        Self { links: Saved::open(path), names: Mutex::default() }
    }

    /// Where a name leads, so that it is not looked up again and again.
    pub fn remember(&self, host: &str, ip: Ipv4Addr) {
        self.names.lock().unwrap().insert(host.to_owned(), (ip, Instant::now()));
    }
}

// ---------------------------------------------------------------- where something is

/// Our own address on the way to `ip`. Nothing is sent.
pub fn source_for(ip: IpAddr) -> Option<IpAddr> {
    let s = UdpSocket::bind(if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).ok()?;
    s.connect((ip, 9)).ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

/// Addresses that mean something else in every network.
fn depends_on_network(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private(),
        IpAddr::V6(v) => v.to_ipv4_mapped().map_or(v.segments()[0] & 0xfe00 == 0xfc00, |v| v.is_private()),
    }
}

fn is_ours(ip: IpAddr) -> bool {
    UdpSocket::bind((ip, 0)).is_ok()
}

/// Host and port of a stored address, whatever is spoken there.
fn host_port(address: &str) -> Result<(String, u16), ApiError> {
    fetch::split_url(&address.replacen("tcp://", "http://", 1))
}

/// What the owner typed, as `scheme://host[:port]`.
fn tidy(typed: &str, d: &Device) -> Result<String, ApiError> {
    if d.speaks == Speaks::Tcp {
        return tidy_tcp(typed, d.port);
    }
    let t = typed.trim();
    let (scheme, rest) = match t.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => (if t.split('/').next().is_some_and(|a| a.ends_with(":443")) { "https" } else { "http" }.to_owned(), t),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    let address = format!("{scheme}://{authority}");
    let (host, _) = fetch::split_url(&address).map_err(|_| ApiError::invalid("地址格式不对，应该像 192.168.1.20 或 192.168.1.20:8123"))?;
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    let ok = match bare {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        // "127.1" and "0x7f000001" are addresses to some programs and names to others.
        None if ends_in_number(&host) => host.parse::<Ipv4Addr>().is_ok(),
        None => host.len() <= 253 && host.split('.').all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')),
    };
    if ok { Ok(address) } else { Err(ApiError::invalid("地址格式不对，应该像 192.168.1.20 或 192.168.1.20:8123")) }
}

fn tidy_tcp(typed: &str, usual: Option<u16>) -> Result<String, ApiError> {
    let t = typed.trim();
    let t = t.strip_prefix("tcp://").unwrap_or(t).trim_end_matches('/');
    if t.contains("://") {
        return Err(ApiError::invalid("地址格式不对，应该像 192.168.1.20:1883"));
    }
    let address = tidy(&format!("http://{t}"), &Device::default())?;
    let has_port = t.rsplit_once(':').is_some_and(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) && !t.ends_with(']');
    match (has_port, usual) {
        (true, _) => Ok(address.replacen("http://", "tcp://", 1)),
        (false, Some(p)) => Ok(format!("{}:{p}", address.replacen("http://", "tcp://", 1))),
        (false, None) => Err(ApiError::invalid("还要写端口，例如 192.168.1.20:1883")),
    }
}

fn shown(address: &str) -> &str {
    address.strip_prefix("http://").or(address.strip_prefix("tcp://")).unwrap_or(address)
}

/// Finds something in the network the car is in, or at the owner's own public address. Never the car.
/// `called`: its name for somebody who does not know the address.
pub async fn locate(core: &Core, address: &str, called: Option<&str>) -> Result<SocketAddr, ApiError> {
    let (host, port) = host_port(address)?;
    let called = called.unwrap_or(&host);
    let away = |m: String| ApiError::new(ErrorCode::DeviceAway, m);
    let addrs: Vec<IpAddr> = if mdns::is_local_host(&host) {
        let known = core.devices.names.lock().unwrap().get(&host).filter(|(_, t)| t.elapsed() < REMEMBER_NAME).map(|(ip, _)| *ip);
        let ip = match known {
            Some(ip) => ip,
            None => {
                let ip = mdns::resolve(&host, NAME_WITHIN).await;
                let ip = ip.ok_or_else(|| away(format!("附近找不到 {called}，它可能没有开机，或者现在不在家")))?;
                core.devices.remember(&host, ip);
                ip
            }
        };
        vec![ip.into()]
    } else {
        let bare = host.trim_start_matches('[').trim_end_matches(']').to_owned();
        let found = tokio::net::lookup_host((bare, port)).await.map_err(|_| ApiError::new(ErrorCode::NetworkFailed, format!("找不到 {called}")))?;
        found.map(|a| a.ip()).collect()
    };
    for ip in &addrs {
        // Trying things out on a computer means talking to that computer.
        if core.cfg.dev && (ip.is_loopback() || is_ours(*ip)) {
            continue;
        }
        if !fetch::address_is_allowed(*ip, Reach::Device) || is_ours(*ip) {
            return Err(ApiError::new(ErrorCode::NetworkBlocked, format!("{called} 是车机自己或车内的网络，不能连接")));
        }
        if depends_on_network(*ip) && source_for(*ip).is_none_or(is_car_network) {
            return Err(away("车机现在没有连接 Wi-Fi，到不了这台设备".into()));
        }
    }
    let ip = addrs.iter().find(|a| a.is_ipv4()).or(addrs.first()).ok_or_else(|| ApiError::new(ErrorCode::NetworkFailed, format!("找不到 {called}")))?;
    Ok(SocketAddr::new(*ip, port))
}

// ---------------------------------------------------------------- which network this is

/// The router on the way to `ip`, from `/proc/net/route`.
fn router_for(routes: &str, ip: Ipv4Addr) -> Option<Ipv4Addr> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok().map(u32::swap_bytes);
    let rows: Vec<(&str, u32, u32, u32)> = routes
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            Some((*f.first()?, hex(f.get(1)?)?, hex(f.get(2)?)?, hex(f.get(7)?)?))
        })
        .collect();
    let (via, _, gateway, _) = *rows.iter().filter(|(_, to, _, mask)| u32::from(ip) & mask == *to).max_by_key(|r| r.3)?;
    let gateway = if gateway != 0 { gateway } else { rows.iter().find(|r| r.0 == via && r.2 != 0)?.2 };
    Some(gateway.into())
}

/// The hardware address of `ip`, from `/proc/net/arp`.
fn hardware_of(arp: &str, ip: Ipv4Addr) -> Option<&str> {
    let ip = ip.to_string();
    arp.lines().skip(1).map(|l| l.split_whitespace().collect::<Vec<_>>()).find_map(|f| {
        (f.first() == Some(&ip.as_str())).then(|| f.get(3).copied()).flatten().filter(|m| m.len() == 17 && *m != "00:00:00:00:00:00")
    })
}

/// Stands for the network through which `ip` is reached: the router's hardware address, hashed.
async fn network_of(ip: IpAddr) -> Option<String> {
    let IpAddr::V4(v4) = ip else { return None };
    if !depends_on_network(ip) {
        return None;
    }
    let router = router_for(&std::fs::read_to_string("/proc/net/route").ok()?, v4)?;
    for _ in 0..5 {
        if let Some(m) = std::fs::read_to_string("/proc/net/arp").ok().and_then(|a| hardware_of(&a, router).map(str::to_ascii_lowercase)) {
            return Some(sha256_hex(m.as_bytes())[..16].to_owned());
        }
        // Not spoken to lately: makes the system look it up.
        let _ = UdpSocket::bind("0.0.0.0:0").and_then(|s| s.send_to(&[0], (router, 9)));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// The Wi-Fi the car is in, the same way. `None` on the mobile network.
pub async fn current_network() -> Option<String> {
    let out = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));
    let router = router_for(&std::fs::read_to_string("/proc/net/route").ok()?, Ipv4Addr::new(1, 1, 1, 1))?;
    let ours = source_for(out)?;
    if is_car_network(router.into()) || is_car_network(ours) || !router.is_private() {
        return None;
    }
    network_of(router.into()).await
}

fn is_router(ip: IpAddr) -> bool {
    let IpAddr::V4(v4) = ip else { return false };
    let known = std::fs::read_to_string("/proc/net/route").ok().and_then(|r| router_for(&r, v4));
    v4.is_private() && known.map_or(matches!(v4.octets()[3], 1 | 254), |r| r == v4)
}

// ---------------------------------------------------------------- choosing one

struct Checked {
    linked: Linked,
    /// What the owner should know before agreeing. Empty for an ordinary device.
    doubts: Vec<String>,
}

/// Tries the address the owner chose. Only what answers can be linked: a typing mistake shows at once.
async fn check(core: &Core, d: &Device, typed: &str, name: &str) -> Result<Checked, ApiError> {
    let address = tidy(typed, d)?;
    let addr = locate(core, &address, None).await?;
    let url = format!("{address}/");
    let get = |key: Option<String>| {
        let r = AppRequest { url: url.clone(), ..AppRequest::default() };
        async move { tokio::time::timeout(ANSWER_WITHIN, fetch::start_at(r, &[addr], proof(key.as_deref()))).await }
    };
    let (mut key, mut doubts) = (None, Vec::new());
    let first = match d.speaks {
        Speaks::Http => get(None).await.map(|r| r.map(drop)),
        Speaks::Tcp => Ok(wire::connect(&[addr], None, shown(&address)).await.map(drop).map_err(|m| ApiError::new(ErrorCode::NetworkFailed, m))),
    };
    match first {
        Ok(Ok(())) => {}
        Err(_) => return Err(ApiError::new(ErrorCode::NetworkFailed, format!("{} 没有回应", shown(&address)))),
        Ok(Err(e)) => {
            // Things at home usually sign for themselves. On the internet that is a bad sign.
            let own = address.starts_with("https://") && (depends_on_network(addr.ip()) || addr.ip().is_loopback());
            let shows = if own { wire::shown_key(addr, &fetch::split_url(&url)?.0).await } else { None };
            let Some(k) = shows.filter(|_| e.code == ErrorCode::NetworkFailed) else { return Err(e) };
            if !matches!(get(Some(k.clone())).await, Ok(Ok(_))) {
                return Err(e);
            }
            doubts.push(format!("它的安全证书是自己签发的，编号 {}。以后只认这一张，换了就不再连接。", &k["sha256//".len()..][..8]));
            key = Some(k);
        }
    }
    if is_router(addr.ip()) {
        doubts.push("这个地址是路由器。连接后，这个应用可以操作你家的路由器。".into());
    }
    if !address.starts_with("https://") && !depends_on_network(addr.ip()) && !addr.ip().is_loopback() {
        let instead = if d.speaks == Speaks::Http { "建议改用 https:// 开头的地址。" } else { "" };
        doubts.push(format!("这个地址不在家里的网络，而且没有加密，途中的人能看到并修改内容。{instead}"));
    }
    let network = network_of(addr.ip()).await;
    Ok(Checked { linked: Linked { address, name: name.to_owned(), network, key }, doubts })
}

fn device<'a>(m: &'a Manifest, id: &str) -> Result<&'a Device, ApiError> {
    m.devices.iter().find(|d| d.id == id).ok_or_else(|| ApiError::invalid(format!("清单 devices 里没有 {}", id.escape_debug())))
}

pub fn linked(core: &Core, app_id: &str, id: &str) -> Option<Linked> {
    core.devices.links.read(|l| l.get(app_id)?.get(id).cloned())
}

fn put(core: &Core, m: &Manifest, d: &Device, to: Option<Linked>) -> Result<(), ApiError> {
    let detail = match &to {
        Some(l) => format!("“{}”连接到 {}", d.title, shown(&l.address)),
        None => format!("断开了“{}”", d.title),
    };
    core.devices
        .links
        .change(|l| {
            let mine = l.entry(m.app_id.clone()).or_default();
            match to {
                Some(x) => drop(mine.insert(d.id.clone(), x)),
                None => drop(mine.remove(&d.id)),
            }
            l.retain(|_, x| !x.is_empty());
        })
        .map_err(|_| ApiError::from(ErrorCode::Internal))?;
    core.audit(&m.app_id, Some(Cap::Devices), "system", &detail);
    core.bus.send(To::App(m.app_id.clone()), "devices.changed", view(core, m));
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(())
}

/// For the app: which of its devices exist. Not where.
pub fn view(core: &Core, m: &Manifest) -> Value {
    json!({"devices": m.devices.iter().map(|d| json!({"id": d.id, "title": d.title, "linked": linked(core, &m.app_id, &d.id).is_some()})).collect::<Vec<_>>()})
}

/// For the owner.
pub fn owner_view(core: &Core, m: &Manifest) -> Vec<Value> {
    m.devices.iter().map(|d| {
        let l = linked(core, &m.app_id, &d.id);
        json!({"id": d.id, "title": d.title, "address": l.as_ref().map(|l| shown(&l.address)), "name": l.as_ref().map(|l| &l.name)})
    }).collect()
}

/// What is nearby and could be meant. A name announced by EvuiOS's own machine is left out.
async fn nearby(core: &Core, d: &Device) -> Vec<(String, String)> {
    let services = if d.find.is_empty() { vec!["_http._tcp".to_owned()] } else { d.find.clone() };
    let mut out = Vec::new();
    for f in mdns::find(&services, LOOK_FOR).await {
        if !fetch::address_is_allowed(f.ip.into(), Reach::Device) || is_ours(f.ip.into()) {
            continue;
        }
        core.devices.remember(&f.host, f.ip);
        let (scheme, usual) = if d.speaks == Speaks::Tcp { ("tcp", 0) } else if f.service == "_https._tcp" || f.port == 443 { ("https", 443) } else { ("http", 80) };
        let port = if f.port == usual { String::new() } else { format!(":{}", f.port) };
        out.push((if f.name.is_empty() { f.host.clone() } else { f.name }, format!("{scheme}://{}{port}", f.host)));
        if out.len() == 12 {
            break;
        }
    }
    out
}

/// The app asks for its device; the owner chooses which one that is.
pub async fn link(core: &Arc<Core>, m: &Manifest, id: &str, session: Option<&str>) -> Result<bool, ApiError> {
    let d = device(m, id)?;
    let old = linked(core, &m.app_id, id);
    let found = nearby(core, d).await;
    let choices: Vec<Choice> = found
        .iter()
        .map(|(name, address)| Choice { value: address.clone(), label: name.clone(), style: "plain", note: Some(shown(address).to_owned()), app_id: None })
        .collect();
    let (mut typed, mut wrong) = (old.as_ref().map(|l| shown(&l.address).to_owned()).unwrap_or_default(), None);
    loop {
        let answer = match prompts::pick_device(core, m, &d.title, choices.clone(), &typed, wrong.take(), session).await {
            Ok(a) => a,
            Err(e) if e.code == ErrorCode::CancelledByOwner => return Ok(old.is_some()),
            Err(e) => return Err(e),
        };
        let name = found.iter().find(|(_, a)| *a == answer).map_or("", |(n, _)| n.as_str());
        match check(core, d, &answer, name).await {
            Ok(c) => {
                if !c.doubts.is_empty() && !prompts::link_anyway(core, m, &d.title, shown(&c.linked.address), &c.doubts, session).await? {
                    return Ok(old.is_some());
                }
                put(core, m, d, Some(c.linked))?;
                return Ok(true);
            }
            Err(e) => {
                typed = shown(&answer).to_owned();
                wrong = Some(e.message);
            }
        }
    }
}

/// The same from the settings page, also on a phone where typing is easier. Doubts come back as text
/// and have to be sent again unchanged, so nobody agrees to something they have not seen.
pub async fn link_by_owner(core: &Arc<Core>, app_id: &str, id: &str, typed: &str, agreed: &[String]) -> Result<Value, ApiError> {
    let m = core.apps.manifest(app_id).ok_or_else(|| ApiError::invalid("应用没有安装"))?;
    let d = device(&m, id)?;
    let c = check(core, d, typed, "").await?;
    if c.doubts != agreed {
        return Ok(json!({"linked": false, "doubts": c.doubts}));
    }
    put(core, &m, d, Some(c.linked))?;
    Ok(json!({"linked": true, "doubts": []}))
}

pub fn unlink(core: &Core, app_id: &str, id: &str) -> Result<(), ApiError> {
    let m = core.apps.manifest(app_id).ok_or_else(|| ApiError::invalid("应用没有安装"))?;
    put(core, &m, device(&m, id)?, None)
}

pub async fn found_by_owner(core: &Core, app_id: &str, id: &str) -> Result<Value, ApiError> {
    let m = core.apps.manifest(app_id).ok_or_else(|| ApiError::invalid("应用没有安装"))?;
    let found = nearby(core, device(&m, id)?).await;
    Ok(json!({"found": found.iter().map(|(name, address)| json!({"name": name, "address": address, "shown": shown(address)})).collect::<Vec<_>>()}))
}

// ---------------------------------------------------------------- using it

/// A device of the owner's that has been called up.
pub struct Reached {
    pub linked: Linked,
    pub at: SocketAddr,
    pub line: Line,
    /// What the owner calls it. Where it is stays between them and EvuiOS, also when something goes wrong.
    pub title: String,
}

/// A line to it, if the car is in the network where the owner linked it.
async fn reach(core: &Core, l: &Linked, title: &str) -> Result<(SocketAddr, Line), ApiError> {
    let at = locate(core, &l.address, Some(title)).await?;
    if depends_on_network(at.ip()) && l.network.is_some() && network_of(at.ip()).await != l.network {
        return Err(ErrorCode::DeviceAway.into());
    }
    let url = l.address.replacen("tcp://", "http://", 1);
    let line = fetch::dial(&url, &[at], proof(l.key.as_deref()), title).await.inspect_err(|_| forget_address(core, at))?;
    Ok((at, line))
}

/// Calls up the linked device a request is for, and waits for its network if the app asked for that.
/// The permission has been checked. The address of the request becomes a complete one.
pub async fn find(core: &Core, m: &Manifest, r: &mut AppRequest, speaks: Speaks) -> Result<Reached, ApiError> {
    let id = r.device.take().ok_or_else(|| ApiError::invalid("缺少设备 id"))?;
    let d = device(m, &id)?;
    if d.speaks != speaks {
        return Err(ApiError::invalid(format!("{id} 的 speaks 是 tcp，只能用 devices.connect")));
    }
    if speaks == Speaks::Http && !r.url.starts_with('/') {
        return Err(ApiError::invalid("path 要以 / 开头"));
    }
    let patience = Patience::of(r)?;
    let (linked, (at, line)) = loop {
        // Looked up each time: the owner may have changed their mind meanwhile.
        let l = linked(core, &m.app_id, &id).ok_or(ErrorCode::DeviceNotLinked)?;
        if !api::still_may(core, &m.app_id, &Cap::Devices.into()) {
            return Err(ErrorCode::PermissionDenied.into());
        }
        match reach(core, &l, &d.title).await {
            Err(e) if patience.lasts(&e).await => {}
            there => break (l, there?),
        }
    };
    r.url = format!("{}{}", linked.address, r.url);
    core.audit(&m.app_id, Some(Cap::Devices), "allowed", &format!("访问“{}”", d.title));
    Ok(Reached { linked, at, line, title: d.title.clone() })
}

/// It did not answer. It may have got a new address.
pub fn forget_address(core: &Core, addr: SocketAddr) {
    core.devices.names.lock().unwrap().retain(|_, (ip, _)| IpAddr::V4(*ip) != addr.ip());
}

pub fn speaks(m: &Manifest, id: &str) -> Result<Speaks, ApiError> {
    device(m, id).map(|d| d.speaks)
}

/// A device that signs for itself is known by the key the owner agreed to.
pub fn proof(key: Option<&str>) -> Proof<'_> {
    key.map_or(Proof::Public, Proof::Key)
}

/// One request to a linked device. It may point to another place of its own, for example from `/` to
/// `/login`, but not to anybody else: the owner chose this one.
pub async fn start(core: &Core, m: &Manifest, mut r: AppRequest) -> Result<Reply, ApiError> {
    let Reached { linked: l, at, mut line, title } = find(core, m, &mut r, Speaks::Http).await?;
    for _ in 0..fetch::MAX_STOPS {
        let asked = r.clone();
        let mut reply = fetch::start_on(r, line, &title).await?;
        match fetch::moved(asked, reply.status, reply.headers.get("location")).filter(|n| fetch::same_site(&n.url, &l.address)) {
            Some(next) => {
                line = fetch::dial(&next.url, &[at], proof(l.key.as_deref()), &title).await?;
                r = next;
            }
            None => {
                // Where it is stays between the owner and EvuiOS.
                reply.url = reply.url[fetch::site_root(&reply.url).len()..].to_owned();
                return Ok(reply);
            }
        }
    }
    Err(ApiError::new(ErrorCode::NetworkFailed, "跳转次数过多"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_addresses_become_one_form_or_are_refused() {
        for (typed, want) in [
            (" 192.168.1.20 ", "http://192.168.1.20"),
            ("HA.local:8123/lovelace?x", "http://ha.local:8123"),
            ("https://Ha.example.com/", "https://ha.example.com"),
            ("192.168.1.9:443", "https://192.168.1.9:443"),
            ("nas", "http://nas"),
            ("3dprinter", "http://3dprinter"),
            ("http://[fd00::1]:80/x", "http://[fd00::1]:80"),
        ] {
            assert_eq!(tidy(typed, &Device::default()).unwrap(), want);
        }
        for bad in ["", "http://", "ftp://a", "a b", "good.com@127.0.0.1", "127.1", "0x7f000001", "2130706433", "192.168.1.300", "a..b", "a:b:c", "a:99999", "[::1", "x\"y"] {
            assert!(tidy(bad, &Device::default()).is_err(), "{bad}");
        }
        let broker = |port| Device { speaks: Speaks::Tcp, port, ..Device::default() };
        for (typed, want) in [("192.168.1.5", "tcp://192.168.1.5:1883"), ("tcp://Broker.local:99/", "tcp://broker.local:99"), ("[fd00::1]", "tcp://[fd00::1]:1883"), ("[fd00::1]:7", "tcp://[fd00::1]:7")] {
            assert_eq!(tidy(typed, &broker(Some(1883))).unwrap(), want);
        }
        for bad in ["http://a:1", "a:99999", "a@b:1", "127.1:5", "", "a:"] {
            assert!(tidy(bad, &broker(Some(1))).is_err(), "{bad}");
        }
        assert!(tidy("192.168.1.5", &broker(None)).is_err() && tidy("192.168.1.5:7", &broker(None)).is_ok());
    }

    #[test]
    fn a_network_is_known_by_its_router() {
        let routes = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
            eth0\t005AA8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n\
            wlan0\t00000000\t0101A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
            wlan0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(router_for(routes, Ipv4Addr::new(192, 168, 1, 20)), Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(router_for(routes, Ipv4Addr::new(10, 0, 0, 5)), Some(Ipv4Addr::new(192, 168, 1, 1)));
        // The car's own network has no router we could name.
        assert_eq!(router_for(routes, Ipv4Addr::new(192, 168, 90, 100)), None);
        assert_eq!(router_for("nonsense\nx y", Ipv4Addr::LOCALHOST), None);
        let arp = "IP address       HW type     Flags       HW address            Mask     Device\n\
            192.168.1.1      0x1         0x2         a4:b1:c1:00:00:01     *        wlan0\n\
            192.168.1.7      0x1         0x0         00:00:00:00:00:00     *        wlan0\n";
        assert_eq!(hardware_of(arp, Ipv4Addr::new(192, 168, 1, 1)), Some("a4:b1:c1:00:00:01"));
        assert_eq!(hardware_of(arp, Ipv4Addr::new(192, 168, 1, 7)), None);
    }

    #[test]
    fn only_addresses_at_home_depend_on_the_network() {
        for (ip, yes) in [("192.168.1.2", true), ("10.1.2.3", true), ("fd12::1", true), ("::ffff:10.0.0.1", true), ("1.1.1.1", false), ("100.64.1.1", false), ("2606:4700::1", false)] {
            assert_eq!(depends_on_network(ip.parse().unwrap()), yes, "{ip}");
        }
        assert!(is_ours("127.0.0.1".parse().unwrap()) && !is_ours("192.0.2.1".parse().unwrap()));
    }
}
