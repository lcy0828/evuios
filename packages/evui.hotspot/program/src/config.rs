//! Persistent hotspot configuration stored in `$EVUIOS_DATA_DIR/hotspot.json` (0600).
//!
//! On first creation, automatically migrates existing `hotspot_ssid` / `hotspot_passphrase`
//! from a sibling `evui.connect@*/receiver.json` if found, so phones that already saved the
//! car's Wi-Fi reconnect seamlessly without re-scanning.

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_CARPLAY_PORT: u16 = 7000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiSecurity {
    /// WPA2-PSK (AES/CCMP) — best compatibility with iPhone / CarPlay / Android / laptops.
    #[default]
    Wpa2,
    /// WPA2-PSK + SHA256 + optional PMF (802.11w).
    Wpa2Pmf,
    /// WPA / WPA2 mixed for older IoT / legacy clients.
    WpaWpa2,
    /// WPA3-SAE (automatically falls back to WPA2-PMF if the car's wpa_supplicant lacks SAE).
    Wpa3,
    /// Open Wi-Fi without passphrase (testing / captive-free guest use).
    Open,
}

impl WifiSecurity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wpa2 => "WPA2-PSK (AES)",
            Self::Wpa2Pmf => "WPA2 增强 (PMF)",
            Self::WpaWpa2 => "WPA/WPA2 兼容",
            Self::Wpa3 => "WPA3-SAE",
            Self::Open => "开放无密码",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiBand {
    /// Prefer 5 GHz, fall back to 2.4 GHz automatically on DFS conflict.
    #[default]
    Auto,
    #[serde(rename = "5g")]
    Band5g,
    #[serde(rename = "2.4g")]
    Band24g,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DnsMode {
    /// Automatically inherit upstream carrier / system DNS from `/var/run/connman/resolv.conf`
    /// (works cleanly in China, North America, Europe, Japan, Australia, etc.).
    #[default]
    Auto,
    /// Global public DNS (`1.1.1.1`, `8.8.8.8`).
    Global,
    /// Mainland China fast DNS (`223.5.5.5`, `119.29.29.29`).
    Cn,
    /// Owner-configured IPv4 primary / secondary DNS.
    Custom,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotspotSettings {
    pub enabled: bool,
    pub ssid: String,
    pub passphrase: String,
    /// When true, route public internet traffic from hotspot clients through Tesla's cellular
    /// uplink (`eth0.2` / `table cellular`) while strictly blocking all private/vehicle subnets.
    pub share_cellular: bool,
    pub carplay_port: u16,
    pub security: WifiSecurity,
    pub band: WifiBand,
    /// `0` = automatic channel selection; otherwise explicit Wi-Fi channel (e.g. 149, 36, 6).
    pub channel: u8,
    pub dns_mode: DnsMode,
    pub dns_primary: String,
    pub dns_secondary: String,
}

impl Default for HotspotSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            ssid: String::new(),
            passphrase: String::new(),
            share_cellular: true,
            carplay_port: DEFAULT_CARPLAY_PORT,
            security: WifiSecurity::Wpa2,
            band: WifiBand::Auto,
            channel: 0,
            dns_mode: DnsMode::Auto,
            dns_primary: String::new(),
            dns_secondary: String::new(),
        }
    }
}

impl HotspotSettings {
    pub fn validate(&self) -> Result<(), &'static str> {
        validate_ssid(&self.ssid)?;
        if self.security != WifiSecurity::Open {
            validate_passphrase(&self.passphrase)?;
        }
        if self.dns_mode == DnsMode::Custom {
            validate_custom_dns(&self.dns_primary, &self.dns_secondary)?;
        }
        Ok(())
    }

    pub fn resolve_dns_servers(&self) -> Vec<Ipv4Addr> {
        match self.dns_mode {
            DnsMode::Auto => {
                let sys = read_system_dns_servers();
                if !sys.is_empty() {
                    sys
                } else {
                    vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)]
                }
            }
            DnsMode::Global => vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)],
            DnsMode::Cn => vec![Ipv4Addr::new(223, 5, 5, 5), Ipv4Addr::new(119, 29, 29, 29)],
            DnsMode::Custom => {
                let mut out = Vec::with_capacity(2);
                if let Some(ip) = parse_usable_dns_ip(&self.dns_primary) {
                    out.push(ip);
                }
                if let Some(ip) = parse_usable_dns_ip(&self.dns_secondary)
                    && !out.contains(&ip)
                {
                    out.push(ip);
                }
                if out.is_empty() {
                    vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)]
                } else {
                    out
                }
            }
        }
    }
}

pub fn parse_usable_dns_ip(raw: &str) -> Option<Ipv4Addr> {
    let ip: Ipv4Addr = raw.trim().parse().ok()?;
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || ip.is_broadcast() || ip.is_link_local() {
        return None;
    }
    Some(ip)
}

pub fn read_system_dns_servers() -> Vec<Ipv4Addr> {
    let mut out = Vec::with_capacity(2);
    for path in ["/var/run/connman/resolv.conf", "/etc/resolv.conf"] {
        let Ok(raw) = std::fs::read_to_string(path) else { continue };
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("nameserver")
                && let Some(token) = rest.split_whitespace().next()
                && let Some(ip) = parse_usable_dns_ip(token)
                && !out.contains(&ip)
            {
                out.push(ip);
                if out.len() >= 2 {
                    return out;
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    out
}

pub fn validate_ssid(ssid: &str) -> Result<(), &'static str> {
    if !(1..=32).contains(&ssid.len()) || ssid.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err("热点名称长度需在 1 到 32 字节之间，不能包含控制字符");
    }
    Ok(())
}

pub fn validate_passphrase(passphrase: &str) -> Result<(), &'static str> {
    if !(8..=63).contains(&passphrase.len()) || !passphrase.bytes().all(|b| (0x20..0x7F).contains(&b)) {
        return Err("热点密码需为 8 到 63 位可打印 ASCII 字符");
    }
    Ok(())
}

pub fn validate_custom_dns(primary: &str, secondary: &str) -> Result<(), &'static str> {
    if parse_usable_dns_ip(primary).is_none() {
        return Err("自定义主 DNS 格式无效，请填写合法 IPv4 地址（如 1.1.1.1 或 223.5.5.5）");
    }
    if !secondary.trim().is_empty() && parse_usable_dns_ip(secondary).is_none() {
        return Err("自定义备用 DNS 格式无效，请填写合法 IPv4 地址或留空");
    }
    Ok(())
}

pub fn validate_credentials(ssid: &str, passphrase: &str) -> Result<(), &'static str> {
    validate_ssid(ssid)?;
    validate_passphrase(passphrase)
}

pub struct SettingsStore {
    path: PathBuf,
    settings: HotspotSettings,
}

pub struct WifiUpdate {
    pub ssid: String,
    pub passphrase: String,
    pub security: Option<WifiSecurity>,
    pub band: Option<WifiBand>,
    pub channel: Option<u8>,
    pub dns_mode: Option<DnsMode>,
    pub dns_primary: Option<String>,
    pub dns_secondary: Option<String>,
}

impl SettingsStore {
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("hotspot.json");
        let mut settings = match std::fs::read(&path) {
            Ok(raw) => serde_json::from_slice(&raw).unwrap_or_default(),
            Err(_) => {
                let mut s = HotspotSettings::default();
                if let Some((ssid, pass)) = migrate_from_connect_store(data_dir) {
                    tracing::info!(%ssid, "migrated existing hotspot credentials from evui.connect");
                    s.ssid = ssid;
                    s.passphrase = pass;
                }
                s
            }
        };
        let mut changed = !path.exists();
        if settings.ssid.is_empty() || validate_credentials(&settings.ssid, "12345678").is_err() {
            settings.ssid = format!("EVUI-{}", random_chars(4, b"ABCDEFGHJKLMNPQRSTUVWXYZ"));
            changed = true;
        }
        if validate_credentials(&settings.ssid, &settings.passphrase).is_err() {
            settings.passphrase = random_chars(10, b"0123456789");
            changed = true;
        }
        if settings.carplay_port == 0 {
            settings.carplay_port = DEFAULT_CARPLAY_PORT;
            changed = true;
        }
        let store = Self { path, settings };
        if changed {
            store.save();
        }
        store
    }

    pub fn get(&self) -> &HotspotSettings {
        &self.settings
    }

    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if self.settings.enabled == enabled {
            return false;
        }
        self.settings.enabled = enabled;
        self.save();
        true
    }

    pub fn set_share_cellular(&mut self, share: bool) -> bool {
        if self.settings.share_cellular == share {
            return false;
        }
        self.settings.share_cellular = share;
        self.save();
        true
    }

    pub fn update_wifi(&mut self, patch: WifiUpdate) -> Result<bool, &'static str> {
        let mut next = self.settings.clone();
        next.ssid = patch.ssid.trim().to_owned();
        let next_sec = patch.security.unwrap_or(next.security);
        next.security = next_sec;
        let trimmed_pass = patch.passphrase.trim();
        if next_sec != WifiSecurity::Open
            || (!trimmed_pass.is_empty() && validate_passphrase(trimmed_pass).is_ok())
        {
            next.passphrase = trimmed_pass.to_owned();
        }
        if let Some(b) = patch.band {
            next.band = b;
        }
        if let Some(ch) = patch.channel {
            next.channel = ch;
        }
        if let Some(dm) = patch.dns_mode {
            next.dns_mode = dm;
        }
        if let Some(p) = patch.dns_primary {
            next.dns_primary = p.trim().to_owned();
        }
        if let Some(s) = patch.dns_secondary {
            next.dns_secondary = s.trim().to_owned();
        }
        next.validate()?;
        if self.settings == next {
            return Ok(false);
        }
        self.settings = next;
        self.save();
        Ok(true)
    }

    pub fn regenerate_password(&mut self) -> String {
        self.settings.passphrase = random_chars(10, b"0123456789");
        self.save();
        self.settings.passphrase.clone()
    }

    fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = self.path.with_extension(format!("json.new.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        match opts.open(&tmp) {
            Ok(mut f) => {
                if let Ok(raw) = serde_json::to_vec_pretty(&self.settings)
                    && f.write_all(&raw).is_ok()
                {
                    let _ = std::fs::rename(&tmp, &self.path);
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
            Err(e) => tracing::warn!("failed to save {}: {e}", self.path.display()),
        }
    }
}

#[derive(Deserialize)]
struct ConnectReceiver {
    #[serde(default)]
    hotspot_ssid: String,
    #[serde(default)]
    hotspot_passphrase: String,
}

fn migrate_from_connect_store(data_dir: &Path) -> Option<(String, String)> {
    let parent = data_dir.parent()?;
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name != "evui.connect" && !name.starts_with("evui.connect@") {
            continue;
        }
        let raw = match std::fs::read(entry.path().join("receiver.json")) {
            Ok(r) => r,
            Err(_) => continue,
        };
        if let Ok(rec) = serde_json::from_slice::<ConnectReceiver>(&raw)
            && validate_credentials(&rec.hotspot_ssid, &rec.hotspot_passphrase).is_ok()
        {
            return Some((rec.hotspot_ssid, rec.hotspot_passphrase));
        }
    }
    None
}

fn random_chars(len: usize, alphabet: &[u8]) -> String {
    let mut bytes = vec![0u8; len];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    bytes
        .into_iter()
        .map(|b| alphabet[usize::from(b) % alphabet.len()] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_existing_connect_credentials_and_persists_changes() {
        let base = std::env::temp_dir().join(format!("evui-hotspot-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let connect_dir = base.join("evui.connect@abc");
        let hs_dir = base.join("evui.hotspot@abc");
        std::fs::create_dir_all(&connect_dir).unwrap();
        std::fs::create_dir_all(&hs_dir).unwrap();
        std::fs::write(
            connect_dir.join("receiver.json"),
            r#"{"hotspot_ssid":"EVUI-TEST","hotspot_passphrase":"1234567890"}"#,
        )
        .unwrap();

        let mut store = SettingsStore::open(&hs_dir);
        assert_eq!(store.get().ssid, "EVUI-TEST");
        assert_eq!(store.get().passphrase, "1234567890");
        assert!(store.get().enabled);
        assert!(store.get().share_cellular);

        assert!(store.update_wifi(WifiUpdate {
            ssid: "MyTesla".into(),
            passphrase: "88888888".into(),
            security: Some(WifiSecurity::Wpa2Pmf),
            band: Some(WifiBand::Band5g),
            channel: Some(149),
            dns_mode: Some(DnsMode::Global),
            dns_primary: None,
            dns_secondary: None,
        }).unwrap());
        assert!(store.set_share_cellular(false));

        let reloaded = SettingsStore::open(&hs_dir);
        assert_eq!(reloaded.get().ssid, "MyTesla");
        assert_eq!(reloaded.get().passphrase, "88888888");
        assert_eq!(reloaded.get().security, WifiSecurity::Wpa2Pmf);
        assert_eq!(reloaded.get().band, WifiBand::Band5g);
        assert_eq!(reloaded.get().channel, 149);
        assert_eq!(reloaded.get().dns_mode, DnsMode::Global);
        assert_eq!(reloaded.get().resolve_dns_servers(), vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)]);
        assert!(!reloaded.get().share_cellular);

        let _ = std::fs::remove_dir_all(&base);
    }
}
