//! Multi-Layer Zero-Public-Exposure Network Fuse & Owner Privacy Passcode Vault.
//!
//! Protects sensitive vehicle privacy surfaces (6-camera real-time Sentry Live View,
//! historical Sentry/Dashcam clips, GPS/VIN permissions, and unified System Settings) against:
//! 1. Accidental public internet exposure (FRP / Cloudflare Tunnel / Tailscale Funnel / reverse proxies)
//! 2. Cross-site local port probing (`Origin` / `Sec-Fetch-Site: cross-site` / DNS rebinding `Host`)
//! 3. In-car Wi-Fi hotspot passenger snooping (`192.168.22.0/24` / `192.168.49.0/24` rejected)
//! 4. Unauthorized remote access (Fail-Closed when no passcode is set; PBKDF-SHA256 + brute-force lockout)
//! 5. Valet / car-wash / borrowed-car cabin snooping (optional `InCarAndRemote` full cabin lock).

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const PBKDF_ITERATIONS: u32 = 100_000;
const MAX_ACTIVE_SESSIONS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientZone {
    /// Physical touchscreen inside the Tesla cabin (`127.0.0.1`, `::1`, `192.168.93.0/24`)
    PhysicalInCar,
    /// Authenticated private Tailscale mesh (`100.64.0.0/10`) without any public tunnel headers
    RemoteTailscale,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyLockPolicy {
    /// Car cabin touchscreen is unlocked for daily convenience; any remote access requires passcode
    #[default]
    RemoteOnly,
    /// Valet / Car-Wash Mode: both the in-car touchscreen and remote access require passcode
    InCarAndRemote,
}

fn default_true() -> bool {
    true
}
fn default_ttl_min() -> u64 {
    30
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PrivacyLockConfig {
    #[serde(default)]
    pub passcode_salt_hex: String,
    #[serde(default)]
    pub passcode_hash_hex: String,
    #[serde(default)]
    pub policy: PrivacyLockPolicy,
    #[serde(default = "default_true")]
    pub remote_access_enabled: bool,
    #[serde(default = "default_ttl_min")]
    pub session_ttl_minutes: u64,
}

impl Default for PrivacyLockConfig {
    fn default() -> Self {
        Self {
            passcode_salt_hex: String::new(),
            passcode_hash_hex: String::new(),
            policy: PrivacyLockPolicy::RemoteOnly,
            remote_access_enabled: true,
            session_ttl_minutes: 30,
        }
    }
}

impl PrivacyLockConfig {
    pub fn has_passcode(&self) -> bool {
        !self.passcode_salt_hex.is_empty() && !self.passcode_hash_hex.is_empty()
    }
}

#[derive(Clone, Debug)]
struct PrivacySession {
    peer_ip: IpAddr,
    expires_epoch_s: u64,
}

#[derive(Clone, Debug, Default)]
pub struct PrivacyVaultRuntime {
    sessions: BTreeMap<String, PrivacySession>,
    failed_attempts: u32,
    locked_until_epoch_s: u64,
    pub blocked_public_requests: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrivacyGateDecision {
    Allowed,
    Locked {
        reason: &'static str,
        message_zh: String,
        cooldown_remaining_s: u64,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct PrivacyStatusView {
    pub has_passcode: bool,
    pub policy: PrivacyLockPolicy,
    pub remote_access_enabled: bool,
    pub session_ttl_minutes: u64,
    pub caller_zone: ClientZone,
    pub unlocked_for_caller: bool,
    pub setup_required_in_car: bool,
    pub cooldown_remaining_s: u64,
    pub active_session_count: usize,
    pub blocked_public_requests: u64,
}

/// Layer 1 Network & Anti-Public-Exposure Fuse.
///
/// Inspects the TCP peer IP, `Host` header (DNS rebinding guard), cross-site browser headers,
/// and reverse-proxy / tunnel headers (`X-Forwarded-For`, `CF-Connecting-IP`, `Tailscale Funnel`, etc.).
pub fn classify_request_zone(
    peer_ip: IpAddr,
    headers: &BTreeMap<String, String>,
    remote_access_enabled: bool,
) -> Result<ClientZone, &'static str> {
    // 1. Hard-block any reverse-proxy / public tunnel forwarding headers (FRP, Cloudflare, Ngrok, Funnel)
    const FORBIDDEN_PROXY_HEADERS: &[&str] = &[
        "x-forwarded-for",
        "forwarded",
        "cf-connecting-ip",
        "true-client-ip",
        "x-real-ip",
        "x-forwarded-host",
        "x-forwarded-proto",
        "tailscale-funnel-request",
        "tailscale-user-login",
        "via",
    ];
    for &h in FORBIDDEN_PROXY_HEADERS {
        if headers.contains_key(h) {
            return Err("检测到反向代理或公网穿透请求头，安全网关已自动熔断拦截");
        }
    }

    // 2. Classify TCP peer IP (blocks OEM Wi-Fi hotspot 192.168.22.*, SoftAP 192.168.49.*, LAN & public WAN)
    let zone = match peer_ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback() || (o[0] == 192 && o[1] == 168 && o[2] == 93) {
                ClientZone::PhysicalInCar
            } else if o[0] == 100 && (64..=127).contains(&o[1]) {
                if !remote_access_enabled {
                    return Err("车主已在《EvuiOS 设置》中关闭远程网络访问");
                }
                ClientZone::RemoteTailscale
            } else {
                return Err("非受信网段访问已被拒绝（仅允许车机内屏与授权尾网设备）");
            }
        }
        IpAddr::V6(v6) if v6.is_loopback() => ClientZone::PhysicalInCar,
        IpAddr::V6(_) => return Err("公网 IPv6 直连访问已被安全网关硬件级拦截"),
    };

    // 3. DNS-Rebinding & Public Tunnel Domain `Host` Guard
    if let Some(raw_host) = headers.get("host") {
        let host_only = split_host_without_port(raw_host.trim());
        if !is_trusted_host_literal(&host_only) {
            return Err("非法的 Host 域名头（防公网隧道与 DNS 重绑定保护已触发）");
        }
    }

    // 4. Browser Cross-Site probing guard (blocks malicious websites open in car Chromium from probing :49600)
    if let Some(sfs) = headers.get("sec-fetch-site")
        && sfs.trim().eq_ignore_ascii_case("cross-site")
    {
        return Err("跨站网页本地端口探测已被安全网关拦截");
    }
    if let Some(origin) = headers.get("origin") {
        let orig = origin.trim();
        if !orig.is_empty() && orig != "null" {
            let Some(rest) = orig
                .strip_prefix("http://")
                .or_else(|| orig.strip_prefix("https://"))
            else {
                return Err("非法的跨站 Origin 来源");
            };
            let orig_host = split_host_without_port(rest.split('/').next().unwrap_or(""));
            if !is_trusted_host_literal(&orig_host) {
                return Err("外部网页跨站请求已被安全网关拦截");
            }
        }
    }

    Ok(zone)
}

fn split_host_without_port(host_port: &str) -> String {
    if let Some(bracketed) = host_port.strip_prefix('[')
        && let Some((ipv6, _)) = bracketed.split_once(']')
    {
        return ipv6.to_ascii_lowercase();
    }
    host_port
        .split(':')
        .next()
        .unwrap_or(host_port)
        .trim()
        .to_ascii_lowercase()
}

fn is_trusted_host_literal(host: &str) -> bool {
    if matches!(host, "localhost" | "127.0.0.1" | "::1" | "tesla-car") {
        return true;
    }
    if let Ok(IpAddr::V4(v4)) = host.parse::<IpAddr>() {
        let o = v4.octets();
        return v4.is_loopback()
            || (o[0] == 192 && o[1] == 168 && o[2] == 93)
            || (o[0] == 100 && (64..=127).contains(&o[1]));
    }
    false
}

/// 100,000-round iterated SHA-256 PBKDF so owner passcodes are never stored in reversible or weak form.
pub fn derive_passcode_hash_hex(salt_bytes: &[u8], passcode: &str) -> String {
    let mut state = {
        let mut h = Sha256::new();
        h.update(b"evuios-privacy-vault-v1:");
        h.update(salt_bytes);
        h.update(b":");
        h.update(passcode.as_bytes());
        h.finalize()
    };
    for round in 1..PBKDF_ITERATIONS {
        let mut h = Sha256::new();
        h.update(state);
        h.update(round.to_le_bytes());
        h.update(salt_bytes);
        state = h.finalize();
    }
    hex::encode(state)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn verify_passcode(cfg: &PrivacyLockConfig, candidate: &str) -> bool {
    if !cfg.has_passcode() || candidate.is_empty() {
        return false;
    }
    let Ok(salt) = hex::decode(&cfg.passcode_salt_hex) else {
        return false;
    };
    let derived = derive_passcode_hash_hex(&salt, candidate);
    constant_time_eq(derived.as_bytes(), cfg.passcode_hash_hex.as_bytes())
}

pub fn extract_session_token(headers: &BTreeMap<String, String>) -> Option<String> {
    if let Some(tok) = headers.get("x-evuios-privacy-session") {
        let t = tok.trim();
        if t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(t.to_owned());
        }
    }
    if let Some(cookie_hdr) = headers.get("cookie") {
        for part in cookie_hdr.split(';') {
            if let Some((k, v)) = part.trim().split_once('=')
                && k.trim() == "evuios_priv_sess"
            {
                let t = v.trim();
                if t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Some(t.to_owned());
                }
            }
        }
    }
    None
}

impl PrivacyVaultRuntime {
    pub fn prune_expired(&mut self, now_s: u64) {
        self.sessions.retain(|_, s| s.expires_epoch_s > now_s);
    }

    pub fn revoke_all_sessions(&mut self) {
        self.sessions.clear();
    }

    pub fn cooldown_remaining(&self, now_s: u64) -> u64 {
        self.locked_until_epoch_s.saturating_sub(now_s)
    }

    pub fn has_valid_session(
        &mut self,
        peer_ip: IpAddr,
        headers: &BTreeMap<String, String>,
        ttl_minutes: u64,
        now_s: u64,
    ) -> bool {
        self.prune_expired(now_s);
        let Some(tok) = extract_session_token(headers) else {
            return false;
        };
        if let Some(sess) = self.sessions.get_mut(&tok)
            && sess.peer_ip == peer_ip
            && sess.expires_epoch_s > now_s
        {
            sess.expires_epoch_s = now_s + ttl_minutes.clamp(5, 240) * 60;
            return true;
        }
        false
    }

    /// Evaluates whether a privacy-sensitive operation (Sentry Live View, Sentry Clips, Settings) is unlocked.
    pub fn check_privacy_access(
        &mut self,
        cfg: &PrivacyLockConfig,
        zone: ClientZone,
        peer_ip: IpAddr,
        headers: &BTreeMap<String, String>,
        now_s: u64,
    ) -> PrivacyGateDecision {
        if !cfg.has_passcode() {
            return match zone {
                ClientZone::PhysicalInCar => PrivacyGateDecision::Allowed,
                ClientZone::RemoteTailscale => PrivacyGateDecision::Locked {
                    reason: "setup_required_in_car",
                    message_zh: "为防止隐私外泄，首次远程访问前请先在车机屏幕《EvuiOS 设置 → 隐私与安全锁》中设置隐私密码".into(),
                    cooldown_remaining_s: 0,
                },
            };
        }

        if zone == ClientZone::PhysicalInCar && cfg.policy == PrivacyLockPolicy::RemoteOnly {
            return PrivacyGateDecision::Allowed;
        }

        if self.has_valid_session(peer_ip, headers, cfg.session_ttl_minutes, now_s) {
            return PrivacyGateDecision::Allowed;
        }

        let cd = self.cooldown_remaining(now_s);
        PrivacyGateDecision::Locked {
            reason: if cd > 0 { "cooldown_locked" } else { "passcode_required" },
            message_zh: if cd > 0 {
                format!("密码连续输入错误过多，安全锁冷却中（请等待 {cd} 秒）")
            } else {
                "当前内容受车主隐私锁保护，请输入隐私密码解锁".into()
            },
            cooldown_remaining_s: cd,
        }
    }

    pub fn attempt_unlock(
        &mut self,
        cfg: &PrivacyLockConfig,
        peer_ip: IpAddr,
        candidate_passcode: &str,
        now_s: u64,
    ) -> Result<String, (u16, String)> {
        if !cfg.has_passcode() {
            return Err((423, "尚未在车机端设置隐私密码".into()));
        }
        let cd = self.cooldown_remaining(now_s);
        if cd > 0 {
            return Err((429, format!("密码错误次数过多，请等待 {cd} 秒后再试")));
        }

        if !verify_passcode(cfg, candidate_passcode) {
            self.failed_attempts = self.failed_attempts.saturating_add(1);
            if self.failed_attempts >= 10 {
                self.locked_until_epoch_s = now_s + 1800;
            } else if self.failed_attempts >= 5 {
                self.locked_until_epoch_s = now_s + 300;
            }
            let rem = 5u32.saturating_sub(self.failed_attempts % 5);
            let msg = if self.cooldown_remaining(now_s) > 0 {
                format!("密码错误，已触发防爆破安全锁定 {} 秒", self.cooldown_remaining(now_s))
            } else {
                format!("隐私密码错误（还可尝试 {rem} 次）")
            };
            return Err((401, msg));
        }

        self.failed_attempts = 0;
        self.locked_until_epoch_s = 0;
        self.prune_expired(now_s);
        if self.sessions.len() >= MAX_ACTIVE_SESSIONS
            && let Some(oldest_key) = self
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.expires_epoch_s)
                .map(|(k, _)| k.clone())
        {
            self.sessions.remove(&oldest_key);
        }

        let mut raw_tok = [0u8; 32];
        let _ = getrandom::getrandom(&mut raw_tok);
        let tok_hex = hex::encode(raw_tok);
        let ttl_s = cfg.session_ttl_minutes.clamp(5, 240) * 60;
        self.sessions.insert(
            tok_hex.clone(),
            PrivacySession {
                peer_ip,
                expires_epoch_s: now_s + ttl_s,
            },
        );
        Ok(tok_hex)
    }

    pub fn configure_passcode(
        &mut self,
        cfg: &mut PrivacyLockConfig,
        zone: ClientZone,
        current_passcode: &str,
        new_passcode: Option<&str>,
        new_policy: Option<PrivacyLockPolicy>,
        new_remote_enabled: Option<bool>,
        now_s: u64,
    ) -> Result<(), (u16, String)> {
        let cd = self.cooldown_remaining(now_s);
        if cd > 0 {
            return Err((429, format!("安全锁冷却中，请等待 {cd} 秒")));
        }

        if cfg.has_passcode() {
            if !verify_passcode(cfg, current_passcode) {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                if self.failed_attempts >= 5 {
                    self.locked_until_epoch_s = now_s + 300;
                }
                return Err((401, "当前隐私密码验证失败".into()));
            }
            self.failed_attempts = 0;
        } else if zone != ClientZone::PhysicalInCar {
            // CRITICAL: Never allow a remote device to initialize an unconfigured passcode!
            return Err((403, "首次设置隐私密码必须在车机中控屏幕上操作".into()));
        }

        if let Some(np) = new_passcode {
            let trimmed = np.trim();
            if trimmed.is_empty() {
                // Clear passcode (only allowed in-car after verifying current passcode)
                if zone != ClientZone::PhysicalInCar {
                    return Err((403, "关闭隐私密码必须在车机中控屏幕上操作".into()));
                }
                cfg.passcode_salt_hex.clear();
                cfg.passcode_hash_hex.clear();
                self.revoke_all_sessions();
            } else {
                if trimmed.chars().count() < 4 || trimmed.chars().count() > 32 {
                    return Err((400, "隐私密码长度需为 4 至 32 位".into()));
                }
                let mut salt = [0u8; 16];
                let _ = getrandom::getrandom(&mut salt);
                cfg.passcode_salt_hex = hex::encode(salt);
                cfg.passcode_hash_hex = derive_passcode_hash_hex(&salt, trimmed);
                // Changing passcode invalidates all previous remote sessions immediately
                self.revoke_all_sessions();
            }
        }

        if let Some(pol) = new_policy {
            cfg.policy = pol;
        }
        if let Some(rem_en) = new_remote_enabled {
            cfg.remote_access_enabled = rem_en;
            if !rem_en {
                self.revoke_all_sessions();
            }
        }
        Ok(())
    }

    pub fn snapshot_status(
        &mut self,
        cfg: &PrivacyLockConfig,
        zone: ClientZone,
        peer_ip: IpAddr,
        headers: &BTreeMap<String, String>,
        now_s: u64,
    ) -> PrivacyStatusView {
        let decision = self.check_privacy_access(cfg, zone, peer_ip, headers, now_s);
        PrivacyStatusView {
            has_passcode: cfg.has_passcode(),
            policy: cfg.policy,
            remote_access_enabled: cfg.remote_access_enabled,
            session_ttl_minutes: cfg.session_ttl_minutes,
            caller_zone: zone,
            unlocked_for_caller: decision == PrivacyGateDecision::Allowed,
            setup_required_in_car: !cfg.has_passcode() && zone == ClientZone::RemoteTailscale,
            cooldown_remaining_s: self.cooldown_remaining(now_s),
            active_session_count: self.sessions.len(),
            blocked_public_requests: self.blocked_public_requests,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn blocks_public_tunnels_wifi_hotspot_guests_and_cross_site_probes() {
        let local_ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
        let hotspot_guest = IpAddr::V4(Ipv4Addr::new(192, 168, 22, 18));
        let tailscale_ip = IpAddr::V4(Ipv4Addr::new(100, 89, 210, 5));

        let mut clean_hdrs = BTreeMap::new();
        clean_hdrs.insert("host".into(), "127.0.0.1:49600".into());
        assert_eq!(
            classify_request_zone(local_ip, &clean_hdrs, true),
            Ok(ClientZone::PhysicalInCar)
        );

        // Hotspot passenger rejected
        assert!(classify_request_zone(hotspot_guest, &clean_hdrs, true).is_err());

        // Tailscale Funnel / Cloudflare / FRP reverse proxy to 127.0.0.1 rejected!
        let mut proxy_hdrs = clean_hdrs.clone();
        proxy_hdrs.insert("x-forwarded-for".into(), "203.0.113.9".into());
        assert!(classify_request_zone(local_ip, &proxy_hdrs, true).is_err());

        // DNS rebinding / public domain Host header rejected!
        let mut rebind_hdrs = BTreeMap::new();
        rebind_hdrs.insert("host".into(), "car-leak.trycloudflare.com".into());
        assert!(classify_request_zone(local_ip, &rebind_hdrs, true).is_err());

        // Malicious public webpage opened in car Chromium probing 127.0.0.1 rejected!
        let mut xsite_hdrs = clean_hdrs.clone();
        xsite_hdrs.insert("origin".into(), "https://malicious-ad.example.com".into());
        assert!(classify_request_zone(local_ip, &xsite_hdrs, true).is_err());

        // Tailscale disabled toggle blocks Tailscale IP
        let mut ts_hdrs = BTreeMap::new();
        ts_hdrs.insert("host".into(), "100.64.0.10:49600".into());
        assert_eq!(
            classify_request_zone(tailscale_ip, &ts_hdrs, true),
            Ok(ClientZone::RemoteTailscale)
        );
        assert!(classify_request_zone(tailscale_ip, &ts_hdrs, false).is_err());
    }

    #[test]
    fn enforces_fail_closed_remote_setup_and_brute_force_lockout() {
        let mut cfg = PrivacyLockConfig::default();
        let mut vault = PrivacyVaultRuntime::default();
        let local_ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
        let remote_ip = IpAddr::V4(Ipv4Addr::new(100, 89, 210, 99));
        let empty_hdrs = BTreeMap::new();

        // 1. Unconfigured passcode: in-car allowed, remote FAIL-CLOSED!
        assert_eq!(
            vault.check_privacy_access(&cfg, ClientZone::PhysicalInCar, local_ip, &empty_hdrs, 1000),
            PrivacyGateDecision::Allowed
        );
        assert!(matches!(
            vault.check_privacy_access(&cfg, ClientZone::RemoteTailscale, remote_ip, &empty_hdrs, 1000),
            PrivacyGateDecision::Locked { reason: "setup_required_in_car", .. }
        ));

        // 2. Remote peer CANNOT set the initial passcode!
        assert!(
            vault
                .configure_passcode(
                    &mut cfg,
                    ClientZone::RemoteTailscale,
                    "",
                    Some("886699"),
                    None,
                    None,
                    1000
                )
                .is_err()
        );

        // 3. In-car screen sets passcode -> remote unlocks with session token, brute force locks after 5 wrong tries
        vault
            .configure_passcode(
                &mut cfg,
                ClientZone::PhysicalInCar,
                "",
                Some("886699"),
                Some(PrivacyLockPolicy::RemoteOnly),
                None,
                1000,
            )
            .unwrap();

        for _ in 0..5 {
            assert!(vault.attempt_unlock(&cfg, remote_ip, "000000", 1010).is_err());
        }
        // 6th attempt even with RIGHT passcode during 300s cooldown is rejected with 429!
        assert_eq!(
            vault.attempt_unlock(&cfg, remote_ip, "886699", 1020).unwrap_err().0,
            429
        );

        // After 300s cooldown expires, right passcode issues valid IP-bound session token
        let tok = vault.attempt_unlock(&cfg, remote_ip, "886699", 1320).unwrap();
        let mut authed_hdrs = BTreeMap::new();
        authed_hdrs.insert("cookie".into(), format!("evuios_priv_sess={tok}"));
        assert_eq!(
            vault.check_privacy_access(&cfg, ClientZone::RemoteTailscale, remote_ip, &authed_hdrs, 1325),
            PrivacyGateDecision::Allowed
        );
        // Stolen cookie used from a different IP is rejected!
        let other_ip = IpAddr::V4(Ipv4Addr::new(100, 89, 210, 77));
        assert!(matches!(
            vault.check_privacy_access(&cfg, ClientZone::RemoteTailscale, other_ip, &authed_hdrs, 1325),
            PrivacyGateDecision::Locked { .. }
        ));
    }
}
