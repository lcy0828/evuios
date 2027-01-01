//! Who may see EvuiOS's own pages: the way a request came in, and the owner's passcode.
//!
//! There are two ways. One is the browser on the car's screen, which needs no passcode unless the
//! owner wants it there too. The other is the remote entrance, a port of its own for everything else:
//! devices in the owner's Tailscale network, and tunnels from the internet that end in the car. Nobody
//! gets past it without the passcode. The first one is chosen on the car's screen, or from a device in the
//! owner's Tailscale network; never through a tunnel, where whoever came first would own the car.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::core::Core;
use crate::session::random_hex;

const ROUNDS: u32 = 100_000;
const MAX_SESSIONS: usize = 16;
const COOKIE: &str = "evuios_priv_sess";

type Headers = BTreeMap<String, String>;

/// How a request came in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Way {
    /// The browser on the car's screen.
    Screen,
    /// From this address. For a tunnel that is the car itself: who is behind it cannot be told apart.
    Remote(IpAddr),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyLockPolicy {
    /// The car's screen is open.
    #[default]
    RemoteOnly,
    /// For a car wash, or when somebody else drives: the screen needs the passcode too.
    InCarAndRemote,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyLockConfig {
    pub passcode_salt_hex: String,
    pub passcode_hash_hex: String,
    pub policy: PrivacyLockPolicy,
    pub remote_access_enabled: bool,
    pub remote_camera: bool,
    pub session_ttl_minutes: u64,
}

impl Default for PrivacyLockConfig {
    fn default() -> Self {
        Self {
            passcode_salt_hex: String::new(),
            passcode_hash_hex: String::new(),
            policy: PrivacyLockPolicy::RemoteOnly,
            remote_access_enabled: true,
            remote_camera: false,
            session_ttl_minutes: 30,
        }
    }
}

impl PrivacyLockConfig {
    pub fn has_passcode(&self) -> bool {
        !self.passcode_salt_hex.is_empty() && !self.passcode_hash_hex.is_empty()
    }

    fn session_s(&self) -> u64 {
        self.session_ttl_minutes.clamp(5, 240) * 60
    }
}

// ---------------------------------------------------------------- where it comes from

/// From within the car, which does not say from whom: see [`crate::browser`]. The second one is where
/// the car's own browser is when it runs in a network of its own.
pub fn is_this_car(ip: IpAddr) -> bool {
    ip.is_loopback() || matches!(ip, IpAddr::V4(v) if v.octets()[..3] == [192, 168, 93])
}

/// Tailscale CGNAT (`100.64.0.0/10`) or Tailscale ULA (`fd7a:115c:a1e0::/48`).
pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => v.octets()[0] == 100 && (64..=127).contains(&v.octets()[1]),
        IpAddr::V6(v) => v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// Who gets to see the remote entrance at all: tunnels, which end in the car, and Tailscale. Not whoever
/// is in the same Wi-Fi.
pub fn may_knock(ip: IpAddr) -> bool {
    is_this_car(ip) || is_tailscale_ip(ip)
}

/// Something in between has passed it on.
pub fn is_forwarded(headers: &Headers) -> bool {
    let marks = [
        "x-forwarded-for", "x-forwarded-host", "x-forwarded-proto", "x-real-ip", "forwarded", "via", "true-client-ip", "cf-connecting-ip", "tailscale-funnel-request",
        "tailscale-user-login",
    ];
    marks.iter().any(|m| headers.contains_key(*m))
}

/// Whether the first passcode may be chosen from there: a device in the owner's Tailscale network that talks
/// to the car itself, on a page of ours. By an address or a name in that network, because the name of a site
/// on the internet may suddenly lead here.
pub fn may_choose(way: Way, headers: &Headers) -> bool {
    let Way::Remote(ip) = way else { return false };
    let host = headers.get("host").map(|h| h.trim().to_ascii_lowercase()).unwrap_or_default();
    let name = match host.strip_prefix('[') {
        Some(six) => six.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host.as_str(), |(n, _)| n),
    };
    let near = name.parse::<IpAddr>().is_ok_and(|v| may_knock(v) && !is_this_car(v))
        || name.ends_with(".ts.net")
        || (!name.is_empty() && !name.contains(['.', ':', '[']));
    !is_this_car(ip) && may_knock(ip) && !is_forwarded(headers) && near && name != "localhost"
}

/// What the car's browser calls this computer. Apps live on `<app>.localhost`; browsers never ask the
/// network for such names.
fn is_own_name(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(six) => six.split(']').next(),
        None => host.split(':').next(),
    };
    let name = name.unwrap_or_default().to_ascii_lowercase();
    name == "localhost" || name.ends_with(".localhost") || name.parse().is_ok_and(is_this_car)
}

/// Whether a request is looked at at all. `from_anywhere`: a page of another site may have sent it,
/// because a key decides what it can do, or because it only opens a page.
pub fn admit(way: Way, headers: &Headers, from_anywhere: bool) -> Result<(), &'static str> {
    let get = |h: &str| headers.get(h).map(|v| v.trim()).filter(|v| !v.is_empty());
    let host = get("host").unwrap_or_default();
    if way == Way::Screen {
        // The browser talks to this computer itself and by its own name. Anything else would be a tunnel
        // that was taken for it, or a site on the internet whose name suddenly leads here.
        if is_forwarded(headers) {
            return Err("车机屏幕的入口不接受转发来的请求");
        }
        if !host.is_empty() && !is_own_name(host) {
            return Err("车机屏幕的入口不接受这个网址");
        }
    }
    let foreign = Err("不接受其他网站发来的请求");
    if from_anywhere {
        return Ok(());
    }
    if get("sec-fetch-site").is_some_and(|v| v.eq_ignore_ascii_case("cross-site")) {
        return foreign;
    }
    // Pages in a sandbox have none, and none of the owner's keys either.
    let Some(origin) = get("origin").filter(|o| *o != "null") else { return Ok(()) };
    let (default_port, sender) = if let Some(s) = origin.strip_prefix("https://") {
        (":443", s)
    } else if let Some(s) = origin.strip_prefix("http://") {
        (":80", s)
    } else {
        ("", "")
    };
    fn norm<'a>(h: &'a str, default_port: &str) -> &'a str {
        if !default_port.is_empty() {
            h.strip_suffix(default_port).unwrap_or(h)
        } else {
            h
        }
    }
    let sender_norm = norm(sender, default_port);
    let ours = match way {
        Way::Screen => is_own_name(sender),
        // A tunnel may have put its own name (with or without explicit default `:80`/`:443`) into `Host`.
        Way::Remote(_) => [Some(host), get("x-forwarded-host")]
            .into_iter()
            .flatten()
            .any(|h| !h.is_empty() && !sender_norm.is_empty() && norm(h, default_port).eq_ignore_ascii_case(sender_norm)),
    };
    if ours { Ok(()) } else { foreign }
}

// ---------------------------------------------------------------- the passcode

/// Slow on purpose: whoever gets hold of the file cannot try many.
pub fn hash_pin(salt: &[u8], passcode: &str) -> String {
    let mut state = Sha256::new().chain_update(b"evuios-privacy-vault-v1:").chain_update(salt).chain_update(b":").chain_update(passcode.as_bytes()).finalize();
    for round in 1..ROUNDS {
        state = Sha256::new().chain_update(state).chain_update(round.to_le_bytes()).chain_update(salt).finalize();
    }
    hex::encode(state)
}

pub fn verify_salted_pin(salt_hex: &str, hash_hex: &str, passcode: &str) -> bool {
    if salt_hex.is_empty() || hash_hex.is_empty() {
        return false;
    }
    let Ok(salt) = hex::decode(salt_hex) else { return false };
    let given = hash_pin(&salt, passcode);
    given.len() == hash_hex.len() && given.bytes().zip(hash_hex.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

pub fn verify_privacy_passcode(cfg: &PrivacyLockConfig, passcode: &str) -> bool {
    cfg.has_passcode() && verify_salted_pin(&cfg.passcode_salt_hex, &cfg.passcode_hash_hex, passcode)
}

fn hash(salt: &[u8], passcode: &str) -> String {
    hash_pin(salt, passcode)
}

fn is_right(cfg: &PrivacyLockConfig, passcode: &str) -> bool {
    verify_privacy_passcode(cfg, passcode)
}

fn cookie(headers: &Headers) -> Option<&str> {
    headers.get("cookie")?.split(';').filter_map(|p| p.trim().split_once('=')).find(|(k, _)| *k == COOKIE).map(|(_, v)| v)
}

struct Session {
    way: Way,
    until: u64,
}

#[derive(Default)]
struct Tries {
    wrong: u32,
    wait_until: u64,
}

/// Who has given the passcode, and who is guessing. Forgotten when EvuiOS stops.
#[derive(Default)]
pub struct Vault {
    sessions: BTreeMap<String, Session>,
    /// Each way for itself: whoever guesses through a tunnel does not lock out the car's screen.
    tries: BTreeMap<Way, Tries>,
}

fn minutes(s: u64) -> String {
    if s > 60 { format!("{} 分钟", s.div_ceil(60)) } else { format!("{s} 秒") }
}

impl Vault {
    pub fn is_unlocked(&self, cfg: &PrivacyLockConfig, way: Way, headers: &Headers, now: u64) -> bool {
        if way == Way::Screen && (!cfg.has_passcode() || cfg.policy == PrivacyLockPolicy::RemoteOnly) {
            return true;
        }
        cfg.has_passcode() && cookie(headers).and_then(|c| self.sessions.get(c)).is_some_and(|s| s.way == way && s.until > now)
    }

    /// Whether the car's screen is unlocked, for the sites of apps. The browser does not tell them so: the
    /// cookie is for EvuiOS's own site, and an app must not see it.
    pub fn screen_is_open(&self, cfg: &PrivacyLockConfig, now: u64) -> bool {
        let unlocked = || self.sessions.values().any(|s| s.way == Way::Screen && s.until > now);
        !cfg.has_passcode() || cfg.policy == PrivacyLockPolicy::RemoteOnly || unlocked()
    }

    /// Somebody is using the page. Not called for what a page does by itself, so that one which was left
    /// open locks itself.
    pub fn extend(&mut self, cfg: &PrivacyLockConfig, way: Way, headers: &Headers, now: u64) {
        if let Some(s) = cookie(headers).and_then(|c| self.sessions.get_mut(c)).filter(|s| s.way == way && s.until > now) {
            s.until = now + cfg.session_s();
        }
    }

    pub fn lock_all(&mut self) {
        self.sessions.clear();
    }

    /// Counted before it is checked, so that many at the same time do not get around the limit.
    fn begin(&mut self, way: Way, now: u64) -> Result<(), String> {
        let t = self.tries.entry(way).or_default();
        if t.wait_until > now {
            return Err(format!("输错次数过多，请 {}后再试", minutes(t.wait_until - now)));
        }
        t.wrong += 1;
        t.wait_until = now
            + match t.wrong {
                0..5 => 0,
                5..10 => 300,
                _ => 1800,
            };
        Ok(())
    }

    /// What to tell whoever was wrong, and whether that was once too often.
    fn wrong(&self, way: Way, now: u64) -> (String, bool) {
        let Some(t) = self.tries.get(&way) else { return ("密码错误".into(), false) };
        match t.wait_until.saturating_sub(now) {
            0 => (format!("密码错误，还可以试 {} 次", 5u32.saturating_sub(t.wrong)), false),
            s => (format!("密码错误，请 {}后再试", minutes(s)), true),
        }
    }

    fn open(&mut self, cfg: &PrivacyLockConfig, way: Way, now: u64) -> String {
        self.sessions.retain(|_, s| s.until > now);
        if self.sessions.len() >= MAX_SESSIONS
            && let Some(oldest) = self.sessions.iter().min_by_key(|(_, s)| s.until).map(|(k, _)| k.clone())
        {
            self.sessions.remove(&oldest);
        }
        let key = random_hex::<32>();
        self.sessions.insert(key.clone(), Session { way, until: now + cfg.session_s() });
        key
    }
}

/// Status and message for whoever was wrong. Nobody has to wait while it is being worked out.
fn check(vault: &Mutex<Vault>, cfg: &PrivacyLockConfig, way: Way, passcode: &str, now: u64) -> Result<(), (u16, String, bool)> {
    vault.lock().unwrap().begin(way, now).map_err(|m| (429, m, false))?;
    let right = is_right(cfg, passcode);
    let mut v = vault.lock().unwrap();
    if right {
        v.tries.remove(&way);
        return Ok(());
    }
    let (message, too_often) = v.wrong(way, now);
    Err((401, message, too_often))
}

fn checked(core: &Core, cfg: &PrivacyLockConfig, way: Way, passcode: &str) -> Result<(), (u16, String)> {
    check(&core.privacy, cfg, way, passcode, core.now()).map_err(|(status, message, too_often)| {
        if too_often {
            core.audit("evuios", None, "system", &format!("隐私密码连续输错，暂时不能再试（{}）", name(way)));
        }
        (status, message)
    })
}

/// Fresh confirmation for a single-use SSH-approved setup. No extra session is opened.
pub(crate) fn confirm_setup(core: &Core, way: Way, passcode: &str) -> Result<PrivacyLockConfig, String> {
    let cfg = core.privacy_cfg.get();
    if core.privacy_cfg.damaged || !cfg.has_passcode() || !cfg.remote_access_enabled {
        return Err("请先检查车机上的隐私设置".into());
    }
    checked(core, &cfg, way, passcode).map_err(|(_, message)| message)?;
    Ok(cfg)
}

/// For the owner to read.
fn name(way: Way) -> String {
    match way {
        Way::Screen => "车机屏幕".into(),
        Way::Remote(ip) if ip.is_loopback() => "经过车机里的转发程序".into(),
        Way::Remote(ip) => format!("来自 {ip}"),
    }
}

/// The cookie's value for the right passcode. Takes a while.
pub fn unlock(core: &Core, way: Way, passcode: &str) -> Result<String, (u16, String)> {
    let cfg = core.privacy_cfg.get();
    if !cfg.has_passcode() {
        return Err((423, "还没有在车机上设置隐私密码".into()));
    }
    checked(core, &cfg, way, passcode)?;
    if way != Way::Screen {
        core.audit("evuios", None, "system", &format!("输入密码后从远程打开（{}）", name(way)));
    }
    Ok(core.privacy.lock().unwrap().open(&cfg, way, core.now()))
}

/// The first passcode, from far away: see [`may_choose`]. Answers with the cookie's value. Takes a while.
pub fn choose(core: &Core, way: Way, passcode: &str) -> Result<String, (u16, String)> {
    let new = made(passcode.trim()).map_err(|m| (422, m))?;
    let mut was_first = false;
    let saved = core.privacy_cfg.change(|c| {
        // Somebody may have been faster, on the screen for example.
        was_first = !c.has_passcode();
        if was_first {
            (c.passcode_salt_hex, c.passcode_hash_hex) = new;
        }
    });
    if !was_first {
        return Err((409, "已经设过隐私密码了，请重新打开这一页，输入那个密码".into()));
    }
    saved.map_err(|e| (500, format!("保存失败：{e}")))?;
    write_summary(core);
    core.audit("evuios", None, "system", &format!("第一次设置隐私密码（{}）", name(way)));
    let text = format!("隐私密码已从远程设好（{}）。不是你设的话，请用电脑连上车机重设，见安装说明", name(way));
    crate::notices::show(core, "evuios", "passcode", &text, "warning");
    Ok(core.privacy.lock().unwrap().open(&core.privacy_cfg.get(), way, core.now()))
}

/// What goes into the browser. Only for encrypted connections if it came over one.
pub fn cookie_header(key: &str, encrypted: bool) -> String {
    format!("Set-Cookie: {COOKIE}={key}; Path=/; HttpOnly; SameSite=Strict{}\r\n", if encrypted { "; Secure" } else { "" })
}

pub fn view(core: &Core) -> Value {
    let c = core.privacy_cfg.get();
    json!({"has_passcode": c.has_passcode(), "policy": c.policy, "remote_access_enabled": c.remote_access_enabled, "remote_camera": c.remote_camera, "remote_port": core.cfg.remote.map(|a| a.port())})
}

#[derive(Default)]
pub struct Change {
    /// Empty for none any more.
    pub passcode: Option<String>,
    pub policy: Option<PrivacyLockPolicy>,
    pub remote: Option<bool>,
    pub remote_camera: Option<bool>,
}

/// What is kept of a passcode.
fn made(passcode: &str) -> Result<(String, String), String> {
    if !(4..=32).contains(&passcode.chars().count()) {
        return Err("隐私密码应为 4 到 32 位".into());
    }
    let salt = random_hex::<16>();
    let hashed = hash(&hex::decode(&salt).unwrap_or_default(), passcode);
    Ok((salt, hashed))
}

/// Takes a while.
pub fn configure(core: &Core, way: Way, current: &str, change: Change) -> Result<(), String> {
    let cfg = core.privacy_cfg.get();
    if change.remote_camera.is_some() && way != Way::Screen {
        return Err("远程摄像头只能在车机屏幕上设置".into());
    }
    if cfg.has_passcode() {
        checked(core, &cfg, way, current).map_err(|(_, m)| m)?;
    } else if way != Way::Screen {
        return Err("第一次设置隐私密码要在车机屏幕上操作".into());
    }
    let new = match change.passcode.as_deref().map(str::trim) {
        None => None,
        Some("") if way != Way::Screen => return Err("取消隐私密码要在车机屏幕上操作".into()),
        Some("") => Some(Default::default()),
        Some(p) => Some(made(p)?),
    };
    let all_out = new.is_some() || change.remote == Some(false);
    core.privacy_cfg
        .change(|c| {
            if let Some((salt, hashed)) = new {
                (c.passcode_salt_hex, c.passcode_hash_hex) = (salt, hashed);
            }
            c.policy = change.policy.unwrap_or(c.policy);
            c.remote_access_enabled = change.remote.unwrap_or(c.remote_access_enabled);
            c.remote_camera = c.has_passcode() && change.remote_camera.unwrap_or(c.remote_camera);
        })
        .map_err(|e| format!("保存失败：{e}"))?;
    if all_out {
        core.privacy.lock().unwrap().lock_all();
    }
    write_summary(core);
    Ok(())
}

/// Publishes non-sensitive boolean flags to `<run_root>/privacy-summary.json` so companion apps
/// (`evui.remote`) can guide the owner when passcode or remote access is not configured yet.
pub fn write_summary(core: &Core) {
    use std::os::unix::fs::PermissionsExt;
    let c = core.privacy_cfg.get();
    let payload = json!({
        "has_passcode": c.has_passcode(),
        "remote_access_enabled": c.remote_access_enabled,
        "remote_camera": c.remote_camera,
    });
    let dst = core.cfg.run_root.join("privacy-summary.json");
    let tmp = core.cfg.run_root.join(".privacy-summary.json.tmp");
    if let Ok(bytes) = serde_json::to_vec(&payload)
        && std::fs::write(&tmp, bytes).is_ok()
    {
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644));
        let _ = std::fs::rename(&tmp, &dst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn headers(all: &[(&str, &str)]) -> Headers {
        all.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn the_screen_is_called_by_its_own_name_and_nothing_is_passed_on_to_it() {
        let ok = |h: &[(&str, &str)], any| admit(Way::Screen, &headers(h), any).is_ok();
        for host in ["127.0.0.1:49600", "localhost", "[::1]:49600", "evui--trips.localhost:49600"] {
            assert!(ok(&[("host", host)], false), "{host}");
        }
        // A name of somebody else that leads here, whatever it wants.
        for host in ["car.example.com", "127.0.0.1.example.com", "localhost.example.com", "100.64.0.10:49600"] {
            assert!(!ok(&[("host", host)], true), "{host}");
        }
        for mark in ["x-forwarded-for", "forwarded", "via", "cf-connecting-ip", "tailscale-user-login"] {
            assert!(!ok(&[("host", "127.0.0.1:49600"), (mark, "203.0.113.9")], true), "{mark}");
        }
        // A site in the car's browser that tries its luck.
        assert!(!ok(&[("host", "127.0.0.1:49600"), ("origin", "https://ads.example.com")], false));
        assert!(!ok(&[("host", "127.0.0.1:49600"), ("sec-fetch-site", "cross-site")], false));
        assert!(ok(&[("host", "127.0.0.1:49600"), ("origin", "https://ads.example.com")], true), "its key decides");
    }

    #[test]
    fn a_tunnel_may_have_any_name_but_only_its_own_pages_may_ask() {
        let ok = |h: &[(&str, &str)], any| admit(Way::Remote(ip("127.0.0.1")), &headers(h), any).is_ok();
        let car = ("host", "car.example.com");
        assert!(ok(&[car, ("x-forwarded-for", "203.0.113.9"), ("origin", "https://car.example.com")], false));
        assert!(ok(&[("host", "127.0.0.1:49601"), ("x-forwarded-host", "car.example.com"), ("origin", "https://car.example.com")], false));
        assert!(ok(&[car, ("origin", "null")], false) && ok(&[car], false));
        for bad in ["https://evil.example.com", "https://car.example.com.evil.com", "http://127.0.0.1:49600", "ftp://car.example.com", "https://"] {
            assert!(!ok(&[car, ("origin", bad)], false), "{bad}");
        }
        assert!(!ok(&[car, ("sec-fetch-site", "cross-site")], false));
        assert!(!ok(&[("origin", "https://")], false), "no name at all");
    }

    #[test]
    fn the_wifi_does_not_even_see_the_remote_entrance() {
        for yes in ["127.0.0.1", "::1", "100.64.0.1", "100.127.255.1"] {
            assert!(may_knock(ip(yes)), "{yes}");
        }
        for no in ["192.168.22.18", "10.0.0.1", "100.63.0.1", "100.128.0.1", "203.0.113.9", "2001:db8::1"] {
            assert!(!may_knock(ip(no)), "{no}");
        }
    }

    #[test]
    fn the_first_passcode_is_chosen_only_from_the_owners_own_network() {
        let phone = Way::Remote(ip("100.64.0.99"));
        for host in ["100.64.0.10:49601", "demo-car:49601", "demo-car.tail1234.ts.net:49601"] {
            assert!(may_choose(phone, &headers(&[("host", host)])), "{host}");
        }
        // The name of somebody else that leads here, or none.
        for host in ["evil.example.com:49601", "100.64.0.10.example.com", "203.0.113.9:49601", "127.0.0.1:49601", "localhost:49601", "[::1]:49601", ""] {
            assert!(!may_choose(phone, &headers(&[("host", host)])), "{host}");
        }
        let car = ("host", "100.64.0.10:49601");
        for way in [Way::Screen, Way::Remote(ip("127.0.0.1")), Way::Remote(ip("192.168.1.5")), Way::Remote(ip("203.0.113.9"))] {
            assert!(!may_choose(way, &headers(&[car])), "{way:?}");
        }
        for mark in ["x-forwarded-for", "tailscale-funnel-request", "via"] {
            assert!(!may_choose(phone, &headers(&[car, (mark, "1")])), "{mark}");
        }
        // Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`) and TLS default `:443` port normalization.
        let phone_v6 = Way::Remote(ip("fd7a:115c:a1e0::1234"));
        assert!(may_knock(ip("fd7a:115c:a1e0::1234")) && !may_knock(ip("2001:db8::1")));
        assert!(may_choose(phone_v6, &headers(&[("host", "[fd7a:115c:a1e0::abcd]:49601")])));
        assert!(may_choose(phone_v6, &headers(&[("host", "[fd7a:115c:a1e0::abcd]")])));
        assert!(admit(
            phone_v6,
            &headers(&[
                ("host", "car.tail1234.ts.net:443"),
                ("origin", "https://car.tail1234.ts.net"),
            ]),
            false,
        )
        .is_ok());
        assert!(admit(
            phone_v6,
            &headers(&[
                ("host", "car.tail1234.ts.net:8443"),
                ("origin", "https://car.tail1234.ts.net"),
            ]),
            false,
        )
        .is_err());
    }

    #[test]
    fn a_passcode_from_an_earlier_version_still_fits() {
        let cfg = PrivacyLockConfig { passcode_salt_hex: "aa".into(), passcode_hash_hex: "f8c372a705d483bdd8b8eb67fcd9506541f466271ffd6c08a740f681726c7a16".into(), ..Default::default() };
        assert!(is_right(&cfg, "886699") && !is_right(&cfg, "886698") && !is_right(&cfg, ""));
        assert!(!is_right(&PrivacyLockConfig::default(), ""), "none set is not an empty one");
    }

    #[test]
    fn a_session_is_good_for_the_way_it_was_opened_and_not_forever() {
        let cfg = PrivacyLockConfig { passcode_salt_hex: "aa".into(), passcode_hash_hex: hash(&[0xaa], "886699"), ..Default::default() };
        let mut v = Vault::default();
        let (phone, other) = (Way::Remote(ip("100.64.0.99")), Way::Remote(ip("100.64.0.77")));
        let h = headers(&[("cookie", &format!("a=b; {COOKIE}={}", v.open(&cfg, phone, 1000)))]);
        assert!(v.is_unlocked(&cfg, phone, &h, 1001));
        assert!(!v.is_unlocked(&cfg, other, &h, 1001), "a stolen cookie");
        assert!(!v.is_unlocked(&cfg, phone, &headers(&[]), 1001));
        v.extend(&cfg, phone, &h, 2000);
        assert!(v.is_unlocked(&cfg, phone, &h, 3700) && !v.is_unlocked(&cfg, phone, &h, 3800));

        // The screen needs it only if the owner wants that. Without a passcode nobody else gets in.
        assert!(v.is_unlocked(&cfg, Way::Screen, &headers(&[]), 1));
        assert!(v.screen_is_open(&cfg, 2001));
        let both = PrivacyLockConfig { policy: PrivacyLockPolicy::InCarAndRemote, ..cfg };
        assert!(!v.is_unlocked(&both, Way::Screen, &headers(&[]), 1));
        assert!(!v.screen_is_open(&both, 2001), "unlocked, but not on the screen");
        v.open(&both, Way::Screen, 2001);
        assert!(v.screen_is_open(&both, 2001) && !v.screen_is_open(&both, 2001 + 3600));
        let none = PrivacyLockConfig::default();
        assert!(v.is_unlocked(&none, Way::Screen, &headers(&[]), 1) && !v.is_unlocked(&none, phone, &h, 2001) && v.screen_is_open(&none, 9000));
    }

    #[test]
    fn guessing_ends_soon_and_only_for_who_guesses() {
        let cfg = PrivacyLockConfig { passcode_salt_hex: "aa".into(), passcode_hash_hex: hash(&[0xaa], "886699"), ..Default::default() };
        let v = Mutex::new(Vault::default());
        let (tunnel, phone) = (Way::Remote(ip("127.0.0.1")), Way::Remote(ip("100.64.0.99")));
        let give = |way, pass: &str, now| check(&v, &cfg, way, pass, now).map_err(|(s, _, often)| (s, often));
        for n in 1..=5 {
            assert_eq!(give(tunnel, "000000", 1000), Err((401, n == 5)), "{n}");
        }
        assert_eq!(give(tunnel, "886699", 1299), Err((429, false)), "even the right one has to wait");
        assert_eq!(give(phone, "886699", 1299), Ok(()));
        assert_eq!(give(Way::Screen, "886699", 1299), Ok(()));
        for _ in 6..=9 {
            v.lock().unwrap().tries.get_mut(&tunnel).unwrap().wait_until = 0;
            assert_eq!(give(tunnel, "", 2000), Err((401, true)));
        }
        assert_eq!(give(tunnel, "1", 2300), Err((401, true)));
        assert_eq!(give(tunnel, "886699", 2300 + 1799), Err((429, false)));
        assert_eq!(give(tunnel, "886699", 2300 + 1800), Ok(()));
        assert_eq!(give(tunnel, "000000", 9000), Err((401, false)), "forgotten after the right one");
    }

    #[test]
    fn many_guesses_at_once_count_like_one_after_the_other() {
        let cfg = PrivacyLockConfig { passcode_salt_hex: "aa".into(), passcode_hash_hex: hash(&[0xaa], "1234"), ..Default::default() };
        let v = Mutex::new(Vault::default());
        let way = Way::Remote(ip("127.0.0.1"));
        let tried = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for n in 0..40 {
                let (v, cfg, tried) = (&v, &cfg, &tried);
                s.spawn(move || {
                    if check(v, cfg, way, &format!("0{n:03}"), 1000).is_err_and(|e| e.0 == 401) {
                        tried.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(tried.into_inner(), 5);
    }
}
