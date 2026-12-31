//! Every outgoing connection EvuiOS makes, for itself or for an app.
//!
//! The name is resolved once and the connection goes to exactly that address, so a second DNS answer
//! cannot lead into the car's own network. Nothing in the car's system is needed for it: `wire` brings
//! its own encryption and its own list of whom to trust, so an old or a new system makes no difference.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use evpkg_spec::{APP_SITE_ZH, Cap, Manifest, Site, Zone, is_like_app, site_of, zone_of};
use evuios_api::{ApiError, ErrorCode};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;

use crate::exchange::Body;
pub use crate::exchange::{Heard, Reply};
use crate::files::Piece;
use crate::procs::since_boot;
use crate::wire::{self, Line, Proof};
use crate::{exchange, http};

pub const ONE_BODY: &str = "body、json、body_base64 和 body_parts 只能给一个";
/// These describe the connection, which is ours, not the app's.
const OWN_HEADERS: &[&str] = &["host", "content-length", "transfer-encoding", "connection", "expect", "accept-encoding", "te", "trailer", "upgrade"];

/// Which addresses may be reached once a name has been resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Something the owner added: anything except the car's own networks.
    Owner,
    /// On behalf of an app: public addresses only.
    App,
    /// Something the owner linked an app to: public or at home, but not the car itself.
    Device,
}

/// What to do when the answer is that something is elsewhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Redirect {
    /// Like a browser.
    #[default]
    Follow,
    /// The app wants to see it.
    Manual,
}

/// Browsers give up after 20.
pub const MAX_STOPS: usize = 10;
/// Most servers take far less, and say so.
const MAX_HEADER: usize = 64 * 1024;
const MAX_WAIT_S: u64 = 3600;
const TRY_AGAIN: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Default, Deserialize)]
pub struct AppRequest {
    /// For a linked device only the path; where it is stays between the owner and EvuiOS.
    #[serde(default, alias = "path")]
    pub url: String,
    #[serde(default, alias = "id")]
    pub device: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub redirect: Redirect,
    #[serde(default)]
    pub body: Option<String>,
    /// Becomes `body`. A rule has no other way to put quotes around what somebody else has written.
    #[serde(default)]
    pub json: Option<Value>,
    #[serde(default)]
    pub body_base64: Option<String>,
    /// Becomes `content`, see [`files::attach`](crate::files::attach).
    #[serde(default)]
    pub body_parts: Vec<Piece>,
    /// The same for our own use, and for more than fits into words.
    #[serde(skip)]
    pub content: Option<Body>,
    /// What the app calls this one when it wants to hear how much has gone out. Becomes `heard`.
    #[serde(default)]
    pub progress: Option<String>,
    #[serde(skip)]
    pub heard: Option<Heard>,
    /// As it is over there. Nothing is packed on the way.
    #[serde(skip)]
    pub raw: bool,
    /// How long it may take until there is a way there, see [`Patience`].
    #[serde(default)]
    pub wait_s: u64,
}

/// How long an app waits for a network. The time that the car sleeps counts as well: nobody wants the garage
/// to open the next morning.
pub struct Patience(Duration);

impl Patience {
    pub fn of(r: &AppRequest) -> Result<Self, ApiError> {
        if r.wait_s > MAX_WAIT_S {
            return Err(ApiError::invalid(format!("wait_s 最多 {MAX_WAIT_S}")));
        }
        // What is wrong with the request is said at once, not only when there is a network.
        method_of(r)?;
        clean_headers(&r.headers)?;
        Ok(Self(since_boot() + Duration::from_secs(r.wait_s)))
    }

    /// Is it worth another try? If so the time for it has come. Nothing has been sent as long as there was no way.
    pub async fn lasts(&self, e: &ApiError) -> bool {
        let lasts = matches!(e.code, ErrorCode::NetworkFailed | ErrorCode::DeviceAway) && since_boot() < self.0;
        if lasts {
            tokio::time::sleep(TRY_AGAIN).await;
        }
        lasts
    }
}

fn is_range(name: &str) -> bool {
    ["range", "if-range"].iter().any(|n| name.eq_ignore_ascii_case(n))
}

impl AppRequest {
    /// Nothing but where something is. It can be asked for once more, and for a part of it.
    pub fn is_plain(&self) -> bool {
        let get = self.method.as_ref().is_none_or(|m| m.eq_ignore_ascii_case("GET"));
        let nothing = self.body.is_none() && self.body_base64.is_none() && self.content.is_none();
        get && nothing && !self.headers.keys().any(|k| is_range(k))
    }
}

/// Where an app wants something from, as far as its manifest allows it.
pub fn site_for(m: &Manifest, url: &str) -> Result<Site, ApiError> {
    let blocked = |text: String| Err(ApiError::new(ErrorCode::NetworkBlocked, text));
    match site_of(url) {
        None if is_like_app(url) => blocked(APP_SITE_ZH.into()),
        None => blocked("只能请求 http(s) 网址，车机自己和车内网络的地址不能访问".into()),
        Some(Site::App(h)) if !m.declares(Cap::Actions) => blocked(format!("{h} 是另一个应用，要申请 actions 权限")),
        Some(Site::Web(h)) if !m.names(&h) => blocked(format!("{h} 没有写在 network.domains 里")),
        Some(Site::Near(h)) if !m.declares(Cap::NetworkLocal) => blocked(format!("{h} 在局域网里，要申请 network.local 权限")),
        Some(site) => Ok(site),
    }
}

pub fn address_is_allowed(ip: IpAddr, reach: Reach) -> bool {
    match zone_of(ip) {
        Zone::Car => false,
        Zone::Here => reach == Reach::Owner,
        Zone::Near => reach != Reach::App,
        Zone::Internet => true,
    }
}

/// A word that may stand in the first line or a header of a request.
pub fn is_token(s: &str) -> bool {
    (1..=100).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// What an app may say about its request. What describes the connection itself is left out.
pub fn clean_headers(headers: &BTreeMap<String, String>) -> Result<Vec<(&str, &str)>, ApiError> {
    let mut out = Vec::new();
    for (k, v) in headers {
        let ok = !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') && !v.chars().any(char::is_control);
        if !ok {
            return Err(ApiError::invalid(format!("请求头 {} 无效", k.escape_debug())));
        }
        if v.len() > MAX_HEADER {
            return Err(ApiError::invalid(format!("请求头 {k} 有 {} KB，最多 64 KB", v.len() / 1024)));
        }
        let lower = k.to_ascii_lowercase();
        if !OWN_HEADERS.contains(&lower.as_str()) && !lower.starts_with("proxy-") && !lower.starts_with("sec-websocket-") {
            out.push((k.as_str(), v.trim()));
        }
    }
    Ok(out)
}

/// The same as lines of a request.
pub fn header_lines(headers: &BTreeMap<String, String>) -> Result<String, ApiError> {
    let given = clean_headers(headers)?;
    let named = given.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent"));
    let own = if named { "" } else { "User-Agent: EvuiOS\r\n" };
    Ok(given.iter().fold(own.to_owned(), |all, (k, v)| format!("{all}{k}: {v}\r\n")))
}

/// Where `host` is, in the order to try. The car often has no IPv6 route, a phone's hotspot sometimes
/// nothing else.
pub async fn resolve(host: &str, port: u16, reach: Reach) -> Result<Vec<SocketAddr>, ApiError> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let not_found = || ApiError::new(ErrorCode::NetworkFailed, format!("找不到 {host}，请检查网络"));
    let asked = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((bare, port))).await;
    let mut addrs: Vec<SocketAddr> = asked.ok().and_then(Result::ok).ok_or_else(not_found)?.collect();
    if let Some(a) = addrs.iter().find(|a| !address_is_allowed(a.ip(), reach)) {
        let why = if zone_of(a.ip()) == Zone::Near { "指向局域网里的地址，要有 network.local 权限才能访问" } else { "指向车机自己或车内的网络，不能访问" };
        return Err(ApiError::new(ErrorCode::NetworkBlocked, format!("{host} {why}")));
    }
    addrs.sort_by_key(SocketAddr::is_ipv6);
    if addrs.is_empty() { Err(not_found()) } else { Ok(addrs) }
}

/// Host and port of an http(s) address, refusing everything ambiguous.
pub fn split_url(url: &str) -> Result<(String, u16), ApiError> {
    let bad = || ApiError::invalid("网址格式无效");
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return Err(bad());
    }
    let (rest, default_port) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(r), _) => (r, 443),
        (_, Some(r)) => (r, 80),
        _ => return Err(ApiError::invalid("只支持 http 和 https 网址")),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(bad());
    }
    let after_v6 = authority.rfind(']').map_or(0, |i| i + 1);
    match authority[after_v6..].rfind(':') {
        Some(i) => Ok((authority[..after_v6 + i].to_owned(), authority[after_v6 + i + 1..].parse().map_err(|_| bad())?)),
        None => Ok((authority.to_owned(), default_port)),
    }
}

/// The host as the server wants to hear it, and everything after it as it goes over the line.
pub fn split_target(url: &str) -> Result<(String, String), ApiError> {
    let (host, port) = split_url(url)?;
    let usual = if url.starts_with("https://") { 443 } else { 80 };
    let authority = if port == usual { host } else { format!("{host}:{port}") };
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let path = rest.find(['/', '?', '#']).map_or("", |i| &rest[i..]).split('#').next().unwrap_or_default();
    let mut out = String::from(if path.starts_with('/') { "" } else { "/" });
    for b in path.bytes() {
        if b.is_ascii() { out.push(b as char) } else { out.push_str(&format!("%{b:02X}")) }
    }
    Ok((authority, out))
}

/// `https://a.com:8443` of `https://a.com:8443/x?y`.
pub fn site_root(url: &str) -> &str {
    let from = url.find("://").map_or(0, |i| i + 3);
    &url[..url[from..].find(['/', '?', '#']).map_or(url.len(), |i| from + i)]
}

/// Scheme, host and port are the same, so whoever answers there is too.
pub fn same_site(a: &str, b: &str) -> bool {
    let who = |u: &str| split_url(u).map(|(h, p)| (u.starts_with("https://"), h.to_ascii_lowercase(), p));
    matches!((who(a), who(b)), (Ok(a), Ok(b)) if a == b)
}

/// What a browser asks for next after an answer with this status and `Location`. `None`: this is the
/// answer, or whoever asked wants to see it.
pub fn moved(mut r: AppRequest, status: u16, location: Option<&String>) -> Option<AppRequest> {
    let to = location.filter(|_| r.redirect == Redirect::Follow && matches!(status, 301 | 302 | 303 | 307 | 308))?;
    let plain = |b: u8| b.is_ascii_graphic() && !b"\"<>\\`".contains(&b);
    let to: String = to.trim().bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let next = resolve_url(&r.url, &to);
    let method = r.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    if status == 303 && method != "GET" && method != "HEAD" || matches!(status, 301 | 302) && method == "POST" {
        (r.method, r.body, r.body_base64, r.content) = (None, None, None, None);
        r.headers.retain(|k, _| !k.to_ascii_lowercase().starts_with("content-"));
    }
    if !same_site(&r.url, &next) {
        // What opens the door here is no business of whoever is there.
        r.headers.retain(|k, _| !matches!(k.to_ascii_lowercase().as_str(), "authorization" | "cookie"));
    }
    r.url = next;
    Some(r)
}

/// Hands an answer on while it comes, until it is complete or nobody wants it any more. `chunked`: the
/// browser was told that every piece says how long it is, so it can tell the end from a break.
pub async fn pass_on(a: Reply, to: &mut TcpStream, chunked: bool, still_allowed: impl Fn() -> bool) {
    let mut a = a.without_end();
    let mut look = tokio::time::interval(Duration::from_secs(1));
    loop {
        let piece = {
            let mut next = std::pin::pin!(a.next());
            loop {
                tokio::select! {
                    b = &mut next => break b,
                    () = http::closed(to) => return,
                    _ = look.tick() => if !still_allowed() { return },
                }
            }
        };
        let sent = match piece {
            Ok(Some(b)) if chunked => to.write_all(&[format!("{:x}\r\n", b.len()).as_bytes(), &b, b"\r\n"].concat()).await,
            Ok(Some(b)) => to.write_all(&b).await,
            Ok(None) => return if chunked { drop(to.write_all(b"0\r\n\r\n").await) },
            // The browser notices that the end is missing.
            Err(_) => return,
        };
        if sent.is_err() {
            return;
        }
    }
}

/// Starts the request and returns once the answer's headers are there.
pub async fn start_with(r: AppRequest, reach: Reach) -> Result<Reply, ApiError> {
    let (host, port) = split_url(&r.url)?;
    let addrs = resolve(&host, port, reach).await?;
    start_at(r, &addrs, Proof::Public).await
}

/// Whatever the server knows, WebDAV's PROPFIND for example. CONNECT asks for no content but turns the
/// connection into a tunnel, for which there is `net.connect`.
fn method_of(r: &AppRequest) -> Result<String, ApiError> {
    let method = r.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    let fine = is_token(&method) && method != "CONNECT";
    if fine { Ok(method) } else { Err(ApiError::invalid(format!("不能用 {} 这种请求方式", method.escape_debug()))) }
}

/// The request up to the empty line, and what follows it. Also: whether only the head is asked for,
/// and whether the answer may be packed.
fn compose(r: &mut AppRequest) -> Result<(String, Body, bool, bool), ApiError> {
    let method = method_of(r)?;
    let head_only = method == "HEAD";
    let body = match (r.body.take(), r.body_base64.take(), r.content.take()) {
        (Some(b), None, None) => Some(b.into_bytes().into()),
        (None, Some(b), None) => Some(B64.decode(b.as_bytes()).map_err(|_| ApiError::invalid("body_base64 格式有误"))?.into()),
        (None, None, b) => b,
        _ => return Err(ApiError::invalid(ONE_BODY)),
    };
    let body = body.filter(|_| !head_only).map(|b| Body { heard: r.heard.clone(), ..b });
    let (authority, path) = split_target(&r.url)?;
    // A part of something is a part of the original, not of its packed form.
    let unpack = !r.raw && !r.headers.keys().any(|k| is_range(k));
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {authority}\r\n{}Connection: close\r\n", header_lines(&r.headers)?);
    head.push_str(if unpack { "Accept-Encoding: gzip\r\n" } else { "Accept-Encoding: identity\r\n" });
    if body.is_some() || matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
        head.push_str(&format!("Content-Length: {}\r\n", body.as_ref().map_or(0, Body::size)));
    }
    Ok((head + "\r\n", body.unwrap_or_default(), head_only, unpack))
}

/// The same for addresses that have been looked up and checked. `proof` counts where there is encryption.
pub async fn start_at(r: AppRequest, addrs: &[SocketAddr], proof: Proof<'_>) -> Result<Reply, ApiError> {
    let (host, _) = split_url(&r.url)?;
    let line = dial(&r.url, addrs, proof, &host).await?;
    start_on(r, line, &host).await
}

/// A line to where `url` is, encrypted if it says so. `called`: the name of the other side in what is said when
/// something goes wrong.
pub async fn dial(url: &str, addrs: &[SocketAddr], proof: Proof<'_>, called: &str) -> Result<Line, ApiError> {
    let (host, _) = split_url(url)?;
    let tls = url.starts_with("https://").then_some((host.as_str(), proof));
    wire::connect(addrs, tls, called).await.map_err(|m| ApiError::new(ErrorCode::NetworkFailed, m))
}

/// The request on a line that is only there for it.
pub async fn start_on(mut r: AppRequest, line: Line, called: &str) -> Result<Reply, ApiError> {
    let (head, body, head_only, unpack) = compose(&mut r)?;
    let mut reply = exchange::exchange(line, called, head_only, unpack, head, body).await?;
    reply.url = r.url;
    Ok(reply)
}

const CF_PREFERRED_HOSTS: &[&str] = &[
    "cf.090227.xyz",
    "cloudflare.182682.xyz",
    "freeyx.cloudflare88.eu.org",
];
const CF_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

static CF_WINNER_CACHE: OnceLock<Mutex<Option<(Instant, IpAddr)>>> = OnceLock::new();

pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && (b == 18 || b == 19)))
}

async fn resolve_cf_candidates() -> Vec<IpAddr> {
    if let Ok(explicit) = std::env::var("EVUIOS_CF_IP")
        && let Ok(IpAddr::V4(v4)) = explicit.trim().parse::<IpAddr>()
        && is_public_ipv4(v4)
    {
        return vec![IpAddr::V4(v4)];
    }
    let mut cands = Vec::new();
    if let Some((at, ip)) = *CF_WINNER_CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap()
        && at.elapsed() < CF_CACHE_TTL
    {
        cands.push(ip);
    }
    for host in CF_PREFERRED_HOSTS {
        if let Ok(Ok(addrs)) = tokio::time::timeout(Duration::from_secs(2), tokio::net::lookup_host((*host, 443))).await {
            let mut added = 0;
            for addr in addrs {
                if let IpAddr::V4(v4) = addr.ip()
                    && is_public_ipv4(v4)
                    && !cands.contains(&IpAddr::V4(v4))
                {
                    cands.push(IpAddr::V4(v4));
                    added += 1;
                    if added >= 3 {
                        break;
                    }
                }
            }
        }
    }
    cands.truncate(8);
    cands
}

/// Primary direct connection first; if an HTTPS :443 owner request hits a network failure,
/// race Cloudflare preferred public IPv4 nodes while keeping the original hostname for TLS SNI.
pub async fn send_owner_with_cf_fallback(r: AppRequest) -> Result<Reply, ApiError> {
    match start_with(r.clone(), Reach::Owner).await {
        Ok(reply) => Ok(reply),
        Err(first_err) => {
            if first_err.code != ErrorCode::NetworkFailed || std::env::var("EVUIOS_NO_CF_PREFER").as_deref() == Ok("1") {
                return Err(first_err);
            }
            let Ok((host, port)) = split_url(&r.url) else {
                return Err(first_err);
            };
            if !r.url.starts_with("https://") || port != 443 || host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok() {
                return Err(first_err);
            }
            let cands = resolve_cf_candidates().await;
            if cands.is_empty() {
                return Err(first_err);
            }
            // Race TCP+TLS+HTTP connects in parallel; first candidate to answer wins.
            let mut set = tokio::task::JoinSet::new();
            for ip in cands {
                let req_clone = r.clone();
                set.spawn(async move {
                    let addr = SocketAddr::new(ip, 443);
                    let res = tokio::time::timeout(
                        Duration::from_secs(4),
                        start_at(req_clone, &[addr], Proof::Public),
                    )
                    .await;
                    match res {
                        Ok(Ok(reply)) => Some((ip, reply)),
                        _ => None,
                    }
                });
            }
            while let Some(joined) = set.join_next().await {
                if let Ok(Some((winner_ip, reply))) = joined {
                    *CF_WINNER_CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some((Instant::now(), winner_ip));
                    set.abort_all();
                    return Ok(reply);
                }
            }
            Err(first_err)
        }
    }
}

/// Asks for a file of a software source. Release hosts such as GitHub redirect; every hop is checked again.
/// Automatically tries self-hosted primary first and falls back to Cloudflare preferred-IP race on network errors.
/// `raw`: see [`AppRequest`].
pub async fn follow(url: &str, headers: BTreeMap<String, String>, raw: bool) -> Result<Reply, ApiError> {
    let mut r = AppRequest { url: url.to_owned(), headers, raw, ..AppRequest::default() };
    for _ in 0..5 {
        let reply = send_owner_with_cf_fallback(r.clone()).await?;
        if !matches!(reply.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(reply);
        }
        let next = resolve_url(&r.url, reply.headers.get("location").map_or("", String::as_str));
        if r.url.starts_with("https://") && !next.starts_with("https://") {
            return Err(ApiError::new(ErrorCode::NetworkBlocked, "网站跳转到了不加密的地址"));
        }
        r.url = next;
    }
    Err(ApiError::new(ErrorCode::NetworkBlocked, "跳转次数过多"))
}

/// Why there is no file in an answer with this status.
pub fn refused(status: u16) -> String {
    if status == 404 { "文件不存在（404）".into() } else { format!("网站返回 {status}") }
}

/// Something small of a software source, such as its index. For all else there is `receive`.
pub async fn download(url: &str, store_root: &Path, max: usize) -> Result<Vec<u8>, String> {
    if let Some(local) = url.strip_prefix("file://") {
        let p = local_file(local, store_root)?;
        if std::fs::metadata(&p).map_or(0, |m| m.len()) > max as u64 {
            return Err("文件太大".into());
        }
        return std::fs::read(&p).map_err(|e| format!("读取 {} 失败：{e}", p.display()));
    }
    let mut reply = follow(url, BTreeMap::new(), false).await.map_err(|e| e.message)?;
    if reply.status != 200 {
        return Err(refused(reply.status));
    }
    reply.read_all(max).await.map_err(|e| e.message)
}

/// `to` as written on the page `base`, the way a browser reads it.
pub fn resolve_url(base: &str, to: &str) -> String {
    let is_scheme = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b));
    let Some((scheme, _)) = base.split_once("://").filter(|_| !to.split_once("://").is_some_and(|(s, _)| is_scheme(s))) else { return to.to_owned() };
    if to.starts_with("//") {
        return format!("{scheme}:{to}");
    }
    let root = site_root(base);
    let here = base[root.len()..].split(['?', '#']).next().unwrap_or_default();
    let (path, more) = to.split_at(to.find(['?', '#']).unwrap_or(to.len()));
    let whole = match path {
        "" => here.to_owned(),
        p if p.starts_with('/') => p.to_owned(),
        p => format!("{}/{p}", &here[..here.rfind('/').unwrap_or(0)]),
    };
    let mut parts = Vec::new();
    for p in whole.split('/').skip(1) {
        match p {
            "." => {}
            ".." => drop(parts.pop()),
            p => parts.push(p),
        }
    }
    if whole.ends_with("/.") || whole.ends_with("/..") {
        parts.push("");
    }
    format!("{root}/{}{more}", parts.join("/"))
}

/// Where a file named in the index of `source` is. An index copied to a USB drive names web addresses;
/// the copy of the file beside it is taken first. Who made it is checked by its signature either way.
pub fn file_of(source: &str, url: &str) -> Result<String, String> {
    let full = resolve_url(source, url);
    let local = source.starts_with("file://");
    if full.starts_with("file://") && !local {
        return Err("网上的软件源不能指向车机里的文件".into());
    }
    if local && !full.starts_with("file://") {
        let beside = resolve_url(source, full.rsplit('/').next().unwrap_or_default());
        if Path::new(&beside["file://".len()..]).is_file() {
            return Ok(beside);
        }
    }
    Ok(full)
}

/// Local sources live next to EvuiOS or on a drive the owner plugged in.
pub fn local_file(path: &str, store_root: &Path) -> Result<PathBuf, String> {
    let real = std::fs::canonicalize(path).ok().filter(|p| p.is_file()).ok_or_else(|| format!("找不到 {path}"))?;
    let mut roots: Vec<PathBuf> = ["/mnt/usb", "/mnt/media", "/media", "/run/media"].iter().map(PathBuf::from).collect();
    roots.push(store_root.join("local-repos"));
    let inside = roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()).any(|r| real.starts_with(r));
    if inside { Ok(real) } else { Err("只能使用 local-repos 或 U 盘里的软件源".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn internal_addresses_are_never_reachable_for_apps() {
        for ip in ["192.168.90.100", "169.254.1.1", "127.0.0.1", "10.0.0.1", "192.168.1.2", "100.64.0.9", "::1", "fd00::1", "::ffff:192.168.90.100"] {
            assert!(!address_is_allowed(ip.parse().unwrap(), Reach::App), "{ip}");
        }
        assert!(address_is_allowed("1.1.1.1".parse().unwrap(), Reach::App));
        for ip in ["127.0.0.1", "::1", "192.168.90.100", "::ffff:127.0.0.1", "0.0.0.0", "224.0.0.251"] {
            assert!(!address_is_allowed(ip.parse().unwrap(), Reach::Device), "{ip}");
        }
        assert!(["192.168.1.2", "fd00::1", "100.64.0.9", "1.1.1.1"].iter().all(|ip| address_is_allowed(ip.parse().unwrap(), Reach::Device)));
        // The owner may use a source at home, but nothing reaches the car's own network.
        assert!(address_is_allowed("192.168.1.2".parse().unwrap(), Reach::Owner));
        for ip in ["192.168.90.100", "169.254.1.1", "0.0.0.0", "fe80::1", "::ffff:192.168.90.100"] {
            assert!(!address_is_allowed(ip.parse().unwrap(), Reach::Owner), "{ip}");
        }
    }

    #[test]
    fn ambiguous_addresses_and_smuggled_headers_are_refused() {
        assert_eq!(split_url("https://example.com:8443?x=1").unwrap(), ("example.com".into(), 8443));
        for bad in ["https://good.com@192.168.90.100/", "https:///etc", "ftp://x/", "https://a.com/\nurl = file:///etc/passwd", "https://a.com\\@b.com/"] {
            assert!(split_url(bad).is_err(), "{bad}");
        }
        let with = |k: &str, v: &str| AppRequest { url: "https://a.com/".into(), headers: [(k.to_owned(), v.to_owned())].into(), ..Default::default() };
        for (k, v) in [("X-A", "1\r\nHost: b"), ("X A", "1"), ("X-A:", "1"), ("", "1")] {
            assert!(compose(&mut with(k, v)).is_err(), "{k} {v}");
        }
        let head = |r: AppRequest| compose(&mut AppRequest { url: "https://a.com:8443/x?q=你#y".into(), ..r }).unwrap().0;
        assert_eq!(head(with("X-A", "say \"hi\" ")), "GET /x?q=%E4%BD%A0 HTTP/1.1\r\nHost: a.com:8443\r\nUser-Agent: EvuiOS\r\nX-A: say \"hi\"\r\nConnection: close\r\nAccept-Encoding: gzip\r\n\r\n");
        for own in ["Host", "content-length", "Connection", "Accept-Encoding", "Proxy-Authorization", "Transfer-Encoding"] {
            assert!(!head(with(own, "evil")).contains("evil"), "{own}");
        }
        assert!(head(with("range", "bytes=0-9")).contains("Accept-Encoding: identity\r\n"));
        assert!(head(AppRequest { raw: true, ..Default::default() }).contains("Accept-Encoding: identity\r\n"));
        assert!(with("X-A", "1").is_plain() && !with("Range", "bytes=0-9").is_plain() && !with("if-range", "x").is_plain());
        for no in [AppRequest { method: Some("post".into()), ..Default::default() }, AppRequest { body: Some(String::new()), ..Default::default() }, AppRequest { content: Some(Body::default()), ..Default::default() }] {
            assert!(!no.is_plain());
        }
        assert_eq!(head(with("user-agent", "me")).matches("ser-").count(), 1);
        for (url, path) in [("https://a.com", "/"), ("https://a.com?q=1", "/?q=1"), ("https://a.com/ws#x", "/ws"), ("https://a.com:1/a?b#c", "/a?b"), ("http://[::1]:80/a", "/a")] {
            assert_eq!(split_target(url).unwrap().1, path);
        }
        let both = AppRequest { body: Some("a".into()), body_base64: Some("YQ==".into()), ..Default::default() };
        assert!(compose(&mut AppRequest { url: "https://a.com/".into(), ..both }).is_err());
        let by = |m: &str| compose(&mut AppRequest { url: "https://a.com/dav/".into(), method: Some(m.into()), ..Default::default() });
        for (m, first) in [("propfind", "PROPFIND /dav/ HTTP/1.1"), ("MKCOL", "MKCOL /dav/ HTTP/1.1"), ("options", "OPTIONS /dav/ HTTP/1.1"), ("VERSION-CONTROL", "VERSION-CONTROL /dav/ HTTP/1.1")] {
            assert_eq!(by(m).unwrap().0.lines().next(), Some(first));
        }
        for bad in ["", "GET /x HTTP/1.1\r\nHost: b\r\n\r\nGET", "A B", "connect", "获取"] {
            assert!(by(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_app_gets_what_its_manifest_names_or_all_of_it() {
        let app = |domains: &[&str], caps: &[&str]| {
            let caps: Vec<_> = caps.iter().map(|c| serde_json::json!({"cap": c, "reason": "x"})).collect();
            let m = serde_json::json!({"schema": "evuios-evpkg/v2", "app_id": "a.b", "version": "1.0.0", "name": "x", "platform": {"api": 1}, "network": {"domains": domains}, "permissions": {"required": caps}});
            Manifest::parse(m.to_string().as_bytes()).unwrap()
        };
        let one = app(&["a.com"], &["network"]);
        assert_eq!(site_for(&one, "https://a.com/x").unwrap(), Site::Web("a.com".into()));
        let why = |m: &Manifest, url: &str| site_for(m, url).unwrap_err().message;
        assert!(why(&one, "https://b.com/").contains("b.com 没有写在"));
        assert!(why(&one, "http://192.168.1.2/").contains("network.local"));
        let all = app(&["*"], &["network", "network.local"]);
        assert!(site_for(&all, "https://b.com/").is_ok() && site_for(&all, "http://nas:5000/dav").is_ok());
        for own in ["http://127.0.0.1:49600/", "http://localhost/", "http://192.168.90.100/", "http://127.1/"] {
            assert!(why(&all, own).contains("车机自己"), "{own}");
        }
    }

    #[test]
    fn what_has_moved_is_asked_for_again_as_a_browser_would() {
        let post = |to: &str| AppRequest {
            url: "https://a.com/form".into(),
            method: Some("post".into()),
            headers: [("Authorization", "secret"), ("cookie", "id=1"), ("Content-Type", "text/plain"), ("X-Mine", "1")].map(|(k, v)| (k.to_owned(), v.to_owned())).into(),
            content: Some(to.as_bytes().to_vec().into()),
            ..Default::default()
        };
        let next = |status, to: &str| moved(post("x"), status, Some(&to.to_owned()));
        for (status, method, content) in [(301, None, false), (302, None, false), (303, None, false), (307, Some("post"), true), (308, Some("post"), true)] {
            let r = next(status, "/done").unwrap();
            assert_eq!((r.url.as_str(), r.method.as_deref(), r.content.is_some(), r.headers.contains_key("Content-Type")), ("https://a.com/done", method, content, content), "{status}");
            assert!(r.headers.contains_key("Authorization") && r.headers.contains_key("cookie"));
        }
        // The same words, but somebody else hears them.
        for other in ["https://b.com/", "http://a.com/", "https://a.com:8443/", "//b.com"] {
            let r = next(307, other).unwrap();
            assert_eq!(r.headers.keys().map(String::as_str).collect::<Vec<_>>(), ["Content-Type", "X-Mine"], "{other}");
        }
        assert_eq!(next(302, " /到这里?a=<b> ").unwrap().url, "https://a.com/%E5%88%B0%E8%BF%99%E9%87%8C?a=%3Cb%3E");
        assert!(next(200, "/x").is_none() && next(304, "/x").is_none() && next(300, "/x").is_none() && moved(post("x"), 302, None).is_none());
        assert!(moved(AppRequest { redirect: Redirect::Manual, ..post("x") }, 302, Some(&"/x".to_owned())).is_none());
        let put = AppRequest { method: Some("PUT".into()), ..post("x") };
        assert_eq!(moved(put.clone(), 302, Some(&"/x".to_owned())).unwrap().method.as_deref(), Some("PUT"));
        assert!(moved(put, 303, Some(&"/x".to_owned())).unwrap().method.is_none());
        assert!(same_site("https://A.com", "https://a.com:443/x") && !same_site("nonsense", "nonsense"));
    }

    #[test]
    fn relative_addresses() {
        let b = "https://a.com/x/repo.json";
        assert_eq!(resolve_url(b, "./p/a.evpkg"), "https://a.com/x/p/a.evpkg");
        assert_eq!(resolve_url(b, "/p"), "https://a.com/p");
        assert_eq!(resolve_url(b, "https://b.com/"), "https://b.com/");
        assert_eq!(resolve_url("https://a.com", "p"), "https://a.com/p");
        for (to, want) in [
            ("/login?next=https://b.com/", "https://a.com/login?next=https://b.com/"),
            ("//b.com/y", "https://b.com/y"),
            ("?page=2", "https://a.com/x/repo.json?page=2"),
            ("", "https://a.com/x/repo.json"),
            ("../y", "https://a.com/y"),
            ("../../../y/./z/..", "https://a.com/y/"),
            (".", "https://a.com/x/"),
            ("b:80/y", "https://a.com/x/b:80/y"),
        ] {
            assert_eq!(resolve_url(b, to), want, "{to}");
        }
        assert_eq!(resolve_url("https://a.com?q=/1/2", "p"), "https://a.com/p");
        assert_eq!(resolve_url("file:///mnt/usb/repo.json", "a.evpkg"), "file:///mnt/usb/a.evpkg");
        assert_eq!(resolve_url("file:///u/repo.json", "a.evpkg"), "file:///u/a.evpkg");
    }

    #[tokio::test]
    async fn an_address_that_does_not_answer_is_not_the_end() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let here = l.local_addr().unwrap();
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await.unwrap();
            s.read_to_end(&mut Vec::new()).await.unwrap();
        });
        let r = AppRequest { url: "http://two.example/".into(), ..Default::default() };
        assert!(start_at(r.clone(), &[closed], Proof::Public).await.unwrap_err().message.contains("连不上 two.example"));
        assert_eq!(start_at(r, &[closed, here], Proof::Public).await.unwrap().read_all(9).await.unwrap(), b"ok");
    }

    #[tokio::test]
    async fn requests_arrive_as_written_and_broken_answers_are_errors() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut got = Vec::new();
            for answer in ["HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\nX-A: 1\r\n\r\n3\r\nabc\r\n0\r\n\r\n", "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhalf"] {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let mut n = 0;
                while !String::from_utf8_lossy(&buf[..n]).contains("\"q\":1}") {
                    n += s.read(&mut buf[n..]).await.unwrap();
                }
                got.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                s.write_all(answer.as_bytes()).await.unwrap();
            }
            got
        });
        let r = AppRequest {
            url: format!("http://127.0.0.1:{port}/v1"),
            method: Some("post".into()),
            headers: [("Authorization".to_owned(), "Bearer \"k\"".to_owned())].into(),
            body: Some("{\"q\":1}".into()),
            ..Default::default()
        };
        assert_eq!(start_with(r.clone(), Reach::App).await.unwrap_err().code, ErrorCode::NetworkBlocked);
        let mut ok = start_with(r.clone(), Reach::Owner).await.unwrap();
        assert_eq!((ok.status, ok.headers["x-a"].as_str()), (201, "1"));
        assert_eq!(ok.read_all(100).await.unwrap(), b"abc");
        let mut cut = start_with(r, Reach::Owner).await.unwrap();
        assert!(cut.read_all(1000).await.is_err(), "half an answer must not look complete");
        let got = server.await.unwrap();
        assert!(got[0].starts_with("POST /v1 HTTP/1.1\r\n") && got[0].contains("Authorization: Bearer \"k\"\r\n"));
        assert!(!got[0].to_ascii_lowercase().contains("content-type"));
    }

    /// Needs the internet: `cargo test -p evuios-daemon public_sites -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn public_sites_of_different_kinds_answer() {
        for (url, want) in [
            ("https://example.com/", 200), ("http://example.com/", 200), ("https://github.com/cli/cli/releases/latest", 302), ("https://registry.npmjs.org/react", 200),
            ("https://www.cloudflare.com/", 200), ("https://www.baidu.com/", 200), ("https://ntfy.sh/", 200), ("https://api.github.com/zen", 200),
        ] {
            let t = std::time::Instant::now();
            let headers = [("User-Agent".to_owned(), "test/1.0".to_owned())].into();
            let mut r = start_with(AppRequest { url: url.into(), headers, ..Default::default() }, Reach::App).await.unwrap_or_else(|e| panic!("{url} {e:?}"));
            let n = r.read_all(40_000_000).await.unwrap_or_else(|e| panic!("{url} {e:?} {r:?}")).len();
            println!("{url} {} {n} {:?}", r.status, t.elapsed());
            assert_eq!(r.status, want, "{url}");
        }
    }
}
