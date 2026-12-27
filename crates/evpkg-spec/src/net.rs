//! Where an address leads, as far as it says so itself. Shared by manifests, the content policy and
//! everything that opens or requests something for an app.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::is_valid_app_id;

/// In `network.domains`: any website.
pub const ANY_WEBSITE: &str = "*";
/// Follows the name of an app whose program is meant. No browser and no network knows such a name. It does
/// not end in `localhost`, because many programs go there without asking the way.
const APPS: &str = ".evuios";
/// For whoever has written it in another way.
pub const APP_SITE_ZH: &str = "别的应用的地址是 http://<应用标识>.evuios/（WebSocket 用 ws://），不用加密，也不写端口";

/// How far away an address is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// The network that joins the car's own computers, and addresses that name no single computer.
    /// Nothing EvuiOS does for anybody ever leads there.
    Car,
    /// This computer itself.
    Here,
    /// The Wi-Fi the car is in, its own hotspot, or the owner's private network.
    Near,
    Internet,
}

pub fn is_car_network(ip: IpAddr) -> bool {
    matches!(ip.to_canonical(), IpAddr::V4(v) if v.octets()[..3] == [192, 168, 90])
}

pub fn zone_of(ip: IpAddr) -> Zone {
    match ip.to_canonical() {
        _ if is_car_network(ip) => Zone::Car,
        ip if ip.is_unspecified() || ip.is_multicast() => Zone::Car,
        ip if ip.is_loopback() => Zone::Here,
        IpAddr::V4(v) if v.is_link_local() || v.is_broadcast() => Zone::Car,
        IpAddr::V4(v) if v.is_private() || (v.octets()[0] == 100 && (64..=127).contains(&v.octets()[1])) => Zone::Near,
        IpAddr::V6(v) if v.is_unicast_link_local() => Zone::Car,
        IpAddr::V6(v) if v.is_unique_local() => Zone::Near,
        _ => Zone::Internet,
    }
}

/// What an `http(s)` address names, in small letters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Site {
    /// By a name or address that means the same everywhere.
    Web(String),
    /// Something in whatever network the car is in: `192.168.1.20`, `nas`, `ha.local`.
    Near(String),
    /// The program of an app in this car: `community.whisper` of `http://community.whisper.evuios/`.
    App(String),
}

impl Site {
    pub fn host(&self) -> &str {
        match self {
            Self::Web(h) | Self::Near(h) | Self::App(h) => h,
        }
    }

    /// Something has to look up where it is.
    pub fn is_name(&self) -> bool {
        let h = self.host();
        !h.starts_with('[') && h.parse::<Ipv4Addr>().is_err()
    }
}

/// `None` for the car itself, and for whatever browsers and programs could understand differently, such
/// as `https://good.com@127.0.0.1/` or `http://127.1/`.
///
/// A name can still lead into the car once it is looked up. Whoever makes the connection checks that.
pub fn site_of(url: &str) -> Option<Site> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '<' | '>' | '\\' | '`')) {
        return None;
    }
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    // Behind it any language will do.
    let authority = rest.split(['/', '?', '#']).next().filter(|a| a.is_ascii())?.to_ascii_lowercase();
    let v6 = authority.strip_prefix('[');
    let (host, port) = match v6 {
        Some(v6) => v6.split_once(']')?,
        None => authority.split_at(authority.find(':').unwrap_or(authority.len())),
    };
    let port_ok = |p: &str| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok();
    if !port.is_empty() && !port.strip_prefix(':').is_some_and(port_ok) {
        return None;
    }
    let ip: Option<IpAddr> = match v6 {
        Some(_) => Some(host.parse::<Ipv6Addr>().ok()?.into()),
        None if ends_in_number(host) => Some(host.parse::<Ipv4Addr>().ok()?.into()),
        None => None,
    };
    if let Some(ip) = ip {
        let host = if ip.is_ipv6() { format!("[{host}]") } else { host.to_owned() };
        return match zone_of(ip) {
            Zone::Internet => Some(Site::Web(host)),
            Zone::Near => Some(Site::Near(host)),
            Zone::Car | Zone::Here => None,
        };
    }
    if let Some(app) = host.strip_suffix(APPS) {
        // Neither encryption nor a choice of ports is of any use on the way from one app to another.
        let plain = url.starts_with("http://") && matches!(port, "" | ":80") && is_valid_app_id(app);
        return plain.then(|| Site::App(app.into()));
    }
    let us = host == "localhost" || host.ends_with(".localhost");
    if us || host.len() > 253 || !host.split('.').all(is_label) {
        return None;
    }
    Some(if is_home_name(host) { Site::Near(host.into()) } else { Site::Web(host.into()) })
}

/// Where the program of this app is, for other apps.
pub fn app_site(app_id: &str) -> String {
    format!("http://{app_id}{APPS}")
}

/// Whether this was meant to lead to an app, however it is written.
pub fn is_like_app(url: &str) -> bool {
    let host = url.split_once("://").map_or(url, |(_, r)| r).split([':', '/', '?', '#']).next().unwrap_or_default();
    host.to_ascii_lowercase().ends_with(APPS)
}

/// `wss://`, `ws://`, `tls://` and `tcp://` written as what they are for a request, so that all of them
/// are judged in the same way.
pub fn as_http(url: &str) -> String {
    match url.split_once("://") {
        Some(("wss" | "tls", rest)) => format!("https://{rest}"),
        Some(("ws" | "tcp", rest)) => format!("http://{rest}"),
        _ => url.to_owned(),
    }
}

/// Browsers take such a host for an address, however it is written: `127.1`, `0x7f000001`, `2130706433`.
pub fn ends_in_number(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or_default();
    let digits = !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit());
    digits || last.strip_prefix("0x").is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_label(l: &str) -> bool {
    (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Names that a router or the thing itself gives out, not the internet.
fn is_home_name(host: &str) -> bool {
    let Some((_, last)) = host.rsplit_once('.') else { return true };
    matches!(
        last.to_ascii_lowercase().as_str(),
        "local" | "localhost" | "localdomain" | "internal" | "lan" | "home" | "arpa" | "test" | "invalid" | "evuios"
    )
}

/// `api.example.com`: public DNS names only, no addresses, single labels or local-only suffixes.
pub fn is_public_dns_name(host: &str) -> bool {
    host.len() <= 253
        && !is_home_name(host)
        && host.split('.').all(|l| is_label(l) && !l.contains('_'))
        && host.rsplit('.').next().is_some_and(|l| l.bytes().any(|b| b.is_ascii_alphabetic()))
}

/// What `network.domains` may name besides `*`: a public name, optionally with a leading `*.`, or the
/// public address of a server that has no name.
pub fn is_valid_domain_rule(rule: &str) -> bool {
    is_public_dns_name(rule.strip_prefix("*.").unwrap_or(rule)) || rule.parse::<Ipv4Addr>().is_ok_and(|ip| zone_of(ip.into()) == Zone::Internet)
}

pub fn host_matches_rules(host: &str, domains: &[String]) -> bool {
    domains.iter().any(|pattern| {
        let p = pattern.trim().to_ascii_lowercase();
        match p.strip_prefix("*.") {
            Some(suffix) => host == suffix || host.ends_with(&format!(".{suffix}")),
            None => p == ANY_WEBSITE || host == p,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_the_car_itself_nearby_or_on_the_internet() {
        for (zone, all) in [
            (Zone::Car, &["192.168.90.100", "::ffff:192.168.90.100", "169.254.1.1", "0.0.0.0", "::", "224.0.0.251", "255.255.255.255", "fe80::1", "ff02::1"][..]),
            (Zone::Here, &["127.0.0.1", "127.9.9.9", "::1", "::ffff:127.0.0.1"]),
            (Zone::Near, &["192.168.1.2", "192.168.89.1", "192.168.91.1", "10.0.0.1", "172.16.0.1", "100.64.0.9", "fd00::1", "::ffff:10.0.0.1"]),
            (Zone::Internet, &["1.1.1.1", "100.128.0.1", "172.32.0.1", "2606:4700::1", "::ffff:1.1.1.1"]),
        ] {
            for ip in all {
                assert_eq!(zone_of(ip.parse().unwrap()), zone, "{ip}");
            }
        }
    }

    #[test]
    fn an_address_is_read_the_way_a_browser_reads_it_or_not_at_all() {
        let web = |h: &str| Some(Site::Web(h.into()));
        let near = |h: &str| Some(Site::Near(h.into()));
        for (url, want) in [
            ("https://Example.com", web("example.com")),
            ("http://a.example.com:8080/x?y#z", web("a.example.com")),
            ("https://my_site.example.com/it's", web("my_site.example.com")),
            ("https://a.com/搜索?q=天气#上海", web("a.com")),
            ("http://1.2.3.4:8080/", web("1.2.3.4")),
            ("https://[2606:4700::1]/", web("[2606:4700::1]")),
            ("http://192.168.1.20:8123/lovelace", near("192.168.1.20")),
            ("http://[fd00::1]:80/", near("[fd00::1]")),
            ("http://NAS", near("nas")),
            ("http://3dprinter:80", near("3dprinter")),
            ("http://homeassistant.local:8123", near("homeassistant.local")),
            ("http://router.home.arpa/", near("router.home.arpa")),
            ("http://Community.Whisper.evuios/v1/x?y", Some(Site::App("community.whisper".into()))),
            ("http://a-b.c2.evuios:80", Some(Site::App("a-b.c2".into()))),
        ] {
            assert_eq!(site_of(url), want, "{url}");
        }
        for bad in [
            // The car, in every way a browser would understand.
            "http://127.0.0.1:49600/", "http://127.1/", "http://0x7f.1/", "http://0x7f000001/", "http://2130706433/", "http://0177.0.0.1/", "http://0/", "http://0x/",
            "http://localhost/", "http://evui--store.localhost/", "http://[::1]/", "http://[::ffff:127.0.0.1]/", "http://192.168.90.100/", "http://[::ffff:192.168.90.100]/", "http://169.254.1.1/",
            // Not where a program is.
            "https://community.whisper.evuios/", "http://community.whisper.evuios:8080/", "http://whisper.evuios/", "http://a.b.c.evuios/", "http://x@community.whisper.evuios/", "http://.evuios/",
            // Not clearly one thing.
            "https://good.com@127.0.0.1/", "https://good.com\\@127.0.0.1/", "http://127.0.0.1./", "http://example.com./", "http://%31%32%37.0.0.1/", "http://１２７.0.0.1/", "http://a..b/",
            "http://a.com:+80/", "http://a.com:99999/", "http://a.com:/", "http://a.com:80:80/", "http://[::1/", "http://[fe80::1%25eth0]/", "http:///x", "https://", "ftp://a.com/", "javascript:alert(1)",
            "https://a.com/\"x", "https://a.com/<x>", "https://a.com/ x", "https://a.com/\nx", "https://a.com/\u{3000}x", "https://中文.com/", "http://-a.com/", "http://999.1.1.1/",
        ] {
            assert_eq!(site_of(bad), None, "{bad}");
        }
        assert!(near("nas").unwrap().is_name() && web("a.com").unwrap().is_name());
        assert!(!near("192.168.1.2").unwrap().is_name() && !near("[fd00::1]").unwrap().is_name());
    }

    #[test]
    fn the_program_of_an_app_has_an_address_of_its_own() {
        assert_eq!(site_of(&app_site("community.whisper")), Some(Site::App("community.whisper".into())));
        for like in ["https://a.b.evuios/", "wss://A.B.EVUIOS:1/", "whisper.evuios", "http://x.evuios?"] {
            assert!(is_like_app(like), "{like}");
        }
        assert!(!is_like_app("https://evuios.com/a.evuios") && !is_like_app("https://a.com/?u=http://a.b.evuios/"));
    }

    #[test]
    fn a_connection_is_judged_like_a_request() {
        for (url, want) in [("wss://a.com/x", "https://a.com/x"), ("ws://a.com", "http://a.com"), ("tcp://nas:1883", "http://nas:1883"), ("tls://a.com:8883", "https://a.com:8883"), ("https://a.com/ws://b", "https://a.com/ws://b"), ("a", "a")] {
            assert_eq!(as_http(url), want);
        }
    }

    #[test]
    fn a_manifest_names_public_websites_or_all_of_them() {
        for ok in ["a.com", "*.a.com", "1.2.3.4", "xn--fiqs8s.example"] {
            assert!(is_valid_domain_rule(ok), "{ok}");
        }
        for bad in ["*", "", "a", "*.com.", "*.*.com", "nas.local", "community.whisper.evuios", "*.evuios", "192.168.1.2", "127.0.0.1", "0x7f.1", "a_b.com", "a.com/x", "a.com:80", "https://a.com", "a;b.com", "a.com 'unsafe'"] {
            assert!(!is_valid_domain_rule(bad), "{bad}");
        }
        let rules = |r: &[&str]| r.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(host_matches_rules("x.a.com", &rules(&["b.com", "*.A.com"])) && host_matches_rules("a.com", &rules(&["*.a.com"])));
        assert!(!host_matches_rules("evila.com", &rules(&["*.a.com", "a.com"])) && !host_matches_rules("a.com", &rules(&[])));
        assert!(host_matches_rules("anything.example", &rules(&["a.com", "*"])));
    }
}
