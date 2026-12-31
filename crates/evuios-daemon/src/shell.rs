//! EvuiOS's own pages, and the pages of apps as they are handed to the browser.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use evpkg_spec::manifest::Ui;
use evpkg_spec::net::ANY_WEBSITE;
use evpkg_spec::{Cap, DrivingRule, Manifest, host_label, is_safe_rel_path};
use serde_json::{Value, json};
use tokio::fs::File;
use tokio::net::TcpStream;

use crate::core::Core;
use crate::http::{self, Request, escape_html, script_json};
use crate::{engine, store, themes};

const HOME: &str = include_str!("../../../ui/home.html");
const SETTINGS: &str = include_str!("../../../ui/settings.html");
const THEME: &str = include_str!("../../../ui/theme.html");
const DESK: &str = include_str!("../../../ui/desk.html");
const GO: &str = include_str!("../../../ui/go.html");
const LOCK: &str = include_str!("../../../ui/lock.html");
const NO_PROGRAM: &str = include_str!("../../../ui/no-program.html");
pub const PHONE: &str = include_str!("../../../ui/phone.html");
pub const PHONE_ASK: &str = include_str!("../../../ui/phone-ask.html");
pub const PHONE_RESTORE: &str = include_str!("../../../ui/phone-restore.html");
const SYSTEM_JS: &str = include_str!("../../../ui/system.js");
const SYSTEM_CSS: &str = include_str!("../../../ui/system.css");
const CAR3D_JS: &str = include_str!("../../../ui/car3d.js");
const CAR_MODEL_Y_GLB_GZ: &[u8] = include_bytes!("../../../ui/models/model_y.glb.gz");
const CAR_MODEL_3_GLB_GZ: &[u8] = include_bytes!("../../../ui/models/model_3.glb.gz");
const SDK_JS: &str = include_str!("../../../sdk/web/dist/evuios.js");
const SDK_MJS: &str = include_str!("../../../sdk/web/dist/evuios.mjs");
const SDK_CSS: &str = include_str!("../../../sdk/web/dist/evuios.css");

/// What a page of an app may do. The one thing missing: taking the whole window elsewhere, where it could
/// pretend to be EvuiOS.
const SANDBOX: &str = "allow-scripts allow-forms allow-modals allow-downloads allow-popups allow-popups-to-escape-sandbox allow-pointer-lock allow-orientation-lock allow-presentation";
/// In the car it has a site of its own. On a phone or computer far away there is none to be kept to, so
/// it must not get the one of EvuiOS either.
const OWN_SITE: &str = "allow-same-origin allow-storage-access-by-user-activation";

/// Where in a page something goes that is to run before everything else in it: to the start of its head.
/// `Err` when more of the page has to be seen to be sure, with the best place so far.
///
/// Whatever its text is written in, all of this is in plain letters.
pub fn first_place(html: &[u8]) -> Result<usize, usize> {
    let mut at = if html.starts_with(b"\xef\xbb\xbf") { 3 } else { 0 };
    loop {
        at += html[at..].iter().take_while(|b| b.is_ascii_whitespace()).count();
        let rest = &html[at..];
        if rest.len() < 9 && !rest.contains(&b'>') {
            return Err(at);
        }
        let starts = |what: &str| rest.get(..what.len()).is_some_and(|r| r.eq_ignore_ascii_case(what.as_bytes()));
        // `<head>` or `<head lang="…">`, but not `<header>`.
        let is = |tag: &str| starts(tag) && rest.get(tag.len()).is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'));
        let end = if starts("<!--") {
            rest.windows(3).position(|w| w == b"-->").map(|i| i + 3)
        } else if starts("<!doctype") || is("<html") || is("<head") {
            let mut quote = None;
            let closes = |b: &u8| {
                match quote {
                    None if matches!(b, b'"' | b'\'') => quote = Some(*b),
                    Some(q) if q == *b => quote = None,
                    _ => {}
                }
                quote.is_none() && *b == b'>'
            };
            rest.iter().position(closes).map(|i| i + 1)
        } else {
            return Ok(at);
        };
        let Some(end) = end else { return Err(at) };
        if is("<head") {
            return Ok(at + end);
        }
        at += end;
    }
}

fn block(name: &str, v: &Value, rest: &str) -> String {
    format!("<script>window.{name}={};</script>{rest}", script_json(v))
}

fn put_first(html: &[u8], block: &str) -> Vec<u8> {
    let (before, after) = html.split_at(first_place(html).unwrap_or_else(|at| at));
    [before, block.as_bytes(), after].concat()
}

/// Put into the page before anything else in it runs.
pub fn boot(html: &str, name: &str, v: &Value, rest: &str) -> Vec<u8> {
    put_first(html.as_bytes(), &block(name, v, rest))
}

/// `inside`: shown on our own desk, in a frame. Apps can never frame any of these: every page above
/// has to be one of ours.
fn system_headers(core: &Core, inside: bool) -> String {
    let p = core.port();
    format!(
        "Content-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; \
         frame-src 'self' http://*.localhost:{p}; connect-src 'self'; frame-ancestors {0}; base-uri 'none'; form-action 'self'\r\n\
         X-Frame-Options: {1}\r\nCross-Origin-Resource-Policy: same-origin\r\n",
        if inside { "'self'" } else { "'none'" },
        if inside { "SAMEORIGIN" } else { "DENY" },
    )
}

async fn send_system(s: &mut TcpStream, core: &Core, page: &str, mut info: Value, in_car: bool, inside: bool) {
    info["owner"] = json!(core.keys.owner);
    if !inside {
        info["page"] = json!(core.sessions.open_desk(in_car));
    }
    info["in_car"] = json!(in_car);
    info["version"] = json!(env!("CARGO_PKG_VERSION"));
    http::send(s, "200 OK", http::HTML, &system_headers(core, inside), &boot(page, "__SYS__", &info, "")).await;
}

/// What the browser opens. Home, settings and apps appear on it side by side or one behind the other.
pub async fn desk(s: &mut TcpStream, core: &Core, in_car: bool) {
    send_system(s, core, DESK, json!({"home": crate::home::view(core)}), in_car, false).await;
}

pub async fn home(s: &mut TcpStream, core: &Core, in_car: bool) {
    send_system(s, core, HOME, json!({}), in_car, true).await;
}

pub async fn settings(s: &mut TcpStream, core: &Core, in_car: bool) {
    send_system(s, core, SETTINGS, json!({}), in_car, true).await;
}

pub async fn theme(s: &mut TcpStream, core: &Core, in_car: bool) {
    send_system(s, core, THEME, json!({}), in_car, true).await;
}

/// `/go/<app>/<id>`: what a website's icon on the car's own launcher opens.
pub async fn go(s: &mut TcpStream, core: &Core, app_id: &str, id: &str, in_car: bool) {
    send_system(s, core, GO, json!({"shortcut": {"app_id": app_id, "id": id}}), in_car, false).await;
}

pub async fn lock(s: &mut TcpStream, core: &Core, reason: &str) {
    let page = boot(LOCK, "__SYS__", &json!({"reason": reason}), "");
    http::send(s, "200 OK", http::HTML, &system_headers(core, false), &page).await;
}

/// Each line of `text` is a paragraph.
pub async fn message(s: &mut TcpStream, core: &Core, status: &str, title: &str, text: &str) {
    let text: String = text.lines().map(|l| format!("<p>{}</p>", escape_html(l))).collect();
    let html = format!(
        "<!DOCTYPE html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\
         <title>{0}</title><link rel=\"stylesheet\" href=\"/sdk/v1/evuios.css\"><link rel=\"stylesheet\" href=\"/system.css\"></head>\
         <body class=\"message\"><h1>{0}</h1>{text}<p><a class=\"evui-btn evui-btn-primary\" href=\"/\">返回 EvuiOS</a></p></body></html>",
        escape_html(title)
    );
    http::send(s, status, http::HTML, &system_headers(core, false), html.as_bytes()).await;
}

pub fn why_not(core: &Core, app_id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    if core.apps.manifest(app_id).is_none_or(|m| m.ui.is_none()) {
        return Some(("404 Not Found", "应用没有安装", "它可能已经被卸载。"));
    }
    if !core.apps.is_here(app_id) {
        let text = "EvuiOS 会从它原来的软件源重新装上，它的数据和你的设置都还在。如果当时是从文件安装的，请用那个文件再装一次。";
        return Some(("503 Service Unavailable", "应用的程序文件不见了", text));
    }
    core.is_stopped().then_some(("503 Service Unavailable", "应用已暂停", "EvuiOS 正处于安全模式或维护模式，可以在设置里恢复。"))
}

/// `/open/<app>`: the desk with this app on it.
pub async fn open_app(s: &mut TcpStream, core: &Arc<Core>, app_id: &str, in_car: bool) {
    match why_not(core, app_id) {
        Some((status, title, text)) => message(s, core, status, title, text).await,
        None => desk(s, core, in_car).await,
    }
}

/// The desk puts an app on itself. Driving lock, prompts and indicators live there, out of the app's reach.
pub fn put_on_desk(core: &Arc<Core>, desk: &str, app_id: &str, in_car: bool) -> Result<Value, String> {
    if let Some((_, title, text)) = why_not(core, app_id) {
        return Err(format!("{title}。{text}"));
    }
    let m = core.apps.manifest(app_id).ok_or("应用没有安装")?;
    let page = core.sessions.open_page(desk, app_id, in_car).ok_or("页面已过期，请重新打开")?;
    let src = if in_car { format!("http://{}.localhost:{}/", host_label(app_id), core.port()) } else { format!("/app/{}/", core.sessions.frame_key(&page)) };
    engine::app_started(core, app_id);
    Ok(json!({"page": page, "id": app_id, "name": m.name, "driving": m.driving(), "src": src, "own_site": in_car,
        "sandbox": if in_car { format!("{SANDBOX} {OWN_SITE}") } else { SANDBOX.into() },
        "official": core.is_official(app_id), "publisher": core.publisher_label(app_id), "in_settings": core.preinstalled.is_in_settings(app_id)}))
}

/// The websites an app's pages may load from by themselves: any of them, and those it names.
///
/// Only encrypted ones. There the answer has to prove whose it is, so no name can lead into the car.
/// Everything else goes through EvuiOS, which looks where it leads: `net.fetch` and `net.media_url`.
fn sites(m: &Manifest) -> (String, String) {
    if !m.declares(Cap::Network) {
        return Default::default();
    }
    let named = m.network.domains.iter().filter(|d| *d != ANY_WEBSITE).fold(String::new(), |all, d| {
        // To a browser `*.a.com` does not include `a.com`.
        let hosts = [Some(d.as_str()), d.strip_prefix("*.")];
        hosts.iter().flatten().fold(all, |all, h| format!("{all} https://{h}:* wss://{h}:*"))
    });
    (if m.any_website() { " https: wss:".into() } else { named.clone() }, named)
}

pub fn app_headers(core: &Core, m: &Manifest, own_origin: bool, host: &str) -> String {
    let p = core.port();
    let label = host_label(&m.app_id);
    let me = if own_origin { format!("'self' http://*.{label}.localhost:{p}") } else { "'self'".to_owned() };
    // Programs come only from where the developer says, not from wherever the owner browses to.
    let (sites, named) = sites(m);
    // Not every browser counts a WebSocket to the page's own address as 'self'.
    let live = if own_origin { format!(" ws://{label}.localhost:{p}") } else {
        // Only where the page itself came from: anywhere else would be a way out for what it knows.
        let host: String = host.chars().take_while(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(*c)).collect();
        if host.is_empty() { host } else { format!(" ws://{host} wss://{host}") }
    };
    let sandbox = if own_origin { String::new() } else { format!("; sandbox {SANDBOX}") };
    format!(
        "Content-Security-Policy: default-src {me} data: blob:{live}{sites}; script-src {me} 'unsafe-inline' 'unsafe-eval' blob:{named}; \
         style-src {me} data: blob: 'unsafe-inline'{sites}; worker-src {me} data: blob:; base-uri 'self'; form-action {me}{sites}; \
         frame-ancestors {shells}{sandbox}\r\n",
        shells = if own_origin { format!("http://127.0.0.1:{p} http://localhost:{p}") } else { "'self'".into() },
    )
}

/// What a page of an app starts with: which app it is, a key for this one page, and the SDK. `base` is
/// where the app's root is: empty on its own site in the car, otherwise the path of its sandboxed frame.
pub fn introduction(core: &Core, m: &Manifest, base: &str) -> String {
    let own_origin = base.is_empty();
    let in_car = own_origin;
    let info = json!({"session": core.sessions.open(&m.app_id, in_car, own_origin), "app_id": m.app_id, "version": m.version, "driving": m.driving(),
        "media_keys": m.declares(Cap::MediaKeys), "video_lock": in_car && m.driving() == DrivingRule::VideoParkOnly, "own_origin": own_origin, "in_car": in_car, "light": core.is_light(),
        "home": format!("http://127.0.0.1:{}", core.port()), "base": base});
    block("__EVUIOS__", &info, "<script src=\"/sdk/v1/evuios.js\"></script>")
}

/// The file of the package that answers `rel`. `opens`: somebody is opening a page, and in an app of one
/// page (`spa`) that is always the same one.
pub fn packed(dir: &Path, ui: &Ui, rel: &str, opens: bool) -> Option<PathBuf> {
    let rel = http::percent_decode(rel);
    let rel = if rel.is_empty() || rel.ends_with('/') && ui.spa { ui.entry.clone() } else { rel };
    let root = dir.join("http");
    let find = |r: &str| -> Option<PathBuf> { is_safe_rel_path(r).then(|| root.join(r)).filter(|p| p.is_file()) };
    let named = rel.rsplit('/').next().unwrap_or_default().contains('.');
    find(&rel).or_else(|| (ui.spa && opens && !named).then(|| find(&ui.entry)).flatten())
}

/// `rel` is what the page asked for, below its own root.
pub async fn app_file(s: &mut TcpStream, req: &Request, core: &Core, app_id: &str, rel: &str, base: &str) {
    let own_origin = base.is_empty();
    let not_found = "文件不存在".as_bytes();
    let (Some(m), Some(dir)) = (core.apps.manifest(app_id), core.apps.dir(app_id)) else {
        return http::send(s, "404 Not Found", http::TEXT, "", not_found).await;
    };
    let Some(file) = m.ui.as_ref().and_then(|ui| packed(&dir, ui, rel, true)) else {
        return http::send(s, "404 Not Found", http::TEXT, "", not_found).await;
    };
    let kind = http::content_type(&file.to_string_lossy());
    let headers = app_headers(core, &m, own_origin, req.header("host").unwrap_or_default());
    if kind != http::HTML {
        // Fonts and modules are fetched with CORS, and a sandboxed page has no origin to match.
        let extra = format!("{headers}{}", if own_origin { "" } else { http::ANY_ORIGIN });
        return http::send_file(s, req, File::open(&file).await.ok(), kind, &extra).await;
    }
    if core.is_stopped() {
        return http::send(s, "503 Service Unavailable", http::TEXT, "", "应用已暂停".as_bytes()).await;
    }
    let Ok(html) = tokio::fs::read(&file).await else { return http::send(s, "404 Not Found", http::TEXT, "", not_found).await };
    http::send(s, "200 OK", http::HTML, &headers, &put_first(&html, &introduction(core, &m, base))).await;
}

/// Instead of a page that the app's program should have given: why it did not.
pub async fn no_program(s: &mut TcpStream, core: &Core, m: &Manifest, base: &str, host: &str, why: &str) {
    let info = json!({"why": why});
    let first = format!("{}{}", block("__WHY__", &info, ""), introduction(core, m, base));
    http::send(s, "503 Service Unavailable", http::HTML, &app_headers(core, m, base.is_empty(), host), &put_first(NO_PROGRAM.as_bytes(), &first)).await;
}

/// Files every page may load, whatever its origin.
pub async fn shared(s: &mut TcpStream, core: &Core, path: &str) -> bool {
    if path == "/sdk/v1/custom-font" {
        let store_root = core.cfg.store_root.clone();
        if let Ok(Some((mime, bytes))) = tokio::task::spawn_blocking(move || crate::car_skin::read_custom_font_from_store(&store_root)).await {
            let hdrs = format!("{}Cache-Control: private, no-cache\r\n", http::ANY_ORIGIN);
            http::send(s, "200 OK", &mime, &hdrs, &bytes).await;
            return true;
        }
        http::send(s, "404 Not Found", http::TEXT, http::ANY_ORIGIN, b"").await;
        return true;
    }
    if let Some(pkg_id) = path.strip_prefix("/sdk/v1/pkg-font/") {
        if let Some(font_path) = crate::car_skin::package_font_path(core, pkg_id)
            && let Ok(Some((mime, bytes))) =
                tokio::task::spawn_blocking(move || crate::car_skin::read_validated_font_file(&font_path)).await
        {
            let hdrs = format!("{}Cache-Control: private, max-age=3600\r\n", http::ANY_ORIGIN);
            http::send(s, "200 OK", &mime, &hdrs, &bytes).await;
            return true;
        }
        http::send(s, "404 Not Found", http::TEXT, http::ANY_ORIGIN, b"").await;
        return true;
    }
    let css;
    let (kind, body): (&str, &str) = match path {
        "/sdk/v1/evuios.js" => ("text/javascript; charset=utf-8", SDK_JS),
        "/sdk/v1/evuios.mjs" => ("text/javascript; charset=utf-8", SDK_MJS),
        "/sdk/v1/evuios.css" => {
            css = format!("{SDK_CSS}\n{}", themes::css(core));
            ("text/css; charset=utf-8", css.as_str())
        }
        _ => return false,
    };
    http::send(s, "200 OK", kind, http::ANY_ORIGIN, body.as_bytes()).await;
    true
}

pub async fn system_file(s: &mut TcpStream, path: &str) -> bool {
    match path {
        "/models/model_y.glb" => {
            http::send(s, "200 OK", "model/gltf-binary", "Content-Encoding: gzip\r\n", CAR_MODEL_Y_GLB_GZ).await;
            return true;
        }
        "/models/model_3.glb" => {
            http::send(s, "200 OK", "model/gltf-binary", "Content-Encoding: gzip\r\n", CAR_MODEL_3_GLB_GZ).await;
            return true;
        }
        _ => {}
    }
    let (kind, body) = match path {
        "/system.js" => ("text/javascript; charset=utf-8", SYSTEM_JS),
        "/system.css" => ("text/css; charset=utf-8", SYSTEM_CSS),
        "/car3d.js" => ("text/javascript; charset=utf-8", CAR3D_JS),
        _ => return false,
    };
    http::send(s, "200 OK", kind, "", body.as_bytes()).await;
    true
}

/// Of EvuiOS, its settings, and its standalone theme studio.
const ICONS: [(&str, &str); 3] = [
    ("evuios", include_str!("../../../ui/icon.svg")),
    ("settings", include_str!("../../../ui/settings.svg")),
    ("theme", include_str!("../../../ui/theme.svg")),
];

/// `/icon/<app>`: the app's own picture, the one from its source, or its first letter.
pub async fn icon(s: &mut TcpStream, req: &Request, core: &Core, app_id: &str) {
    let here = core.apps.manifest(app_id).zip(core.apps.dir(app_id)).or_else(|| store::held(core, app_id));
    if let Some((m, dir)) = &here
        && let Some(i) = m.icon.as_ref().filter(|i| is_safe_rel_path(i))
    {
        // An SVG opened on its own would otherwise run scripts with EvuiOS's rights.
        let extra = "Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; sandbox\r\n";
        return http::send_file(s, req, File::open(dir.join(i)).await.ok(), http::content_type(i), extra).await;
    }
    if let Some((_, svg)) = ICONS.iter().find(|(id, _)| *id == app_id) {
        return http::send(s, "200 OK", "image/svg+xml", "", svg.as_bytes()).await;
    }
    let offer = core.sources.offers_of(app_id).into_iter().next().map(|o| o.entry);
    if let Some(png) = offer.as_ref().and_then(|e| e.icon()) {
        return http::send(s, "200 OK", "image/png", "", &png).await;
    }
    let name = here.map(|(m, _)| m.name).or_else(|| offer.map(|e| e.manifest.name)).unwrap_or_else(|| app_id.to_owned());
    let hue = app_id.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(u32::from(b))) % 360;
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 120 120\"><rect width=\"120\" height=\"120\" fill=\"hsl({hue},45%,42%)\"/>\
         <text x=\"60\" y=\"79\" font-size=\"54\" font-family=\"sans-serif\" font-weight=\"600\" text-anchor=\"middle\" fill=\"#fff\">{}</text></svg>",
        escape_html(&name.chars().next().unwrap_or('?').to_string())
    );
    http::send(s, "200 OK", "image/svg+xml", "", svg.as_bytes()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_comes_before_every_script_of_the_page() {
        let v = json!({"a": "</script>"});
        for (html, start) in [
            ("<!doctype html><html><HEAD lang=zh><script>x</script></head>", "<!doctype html><html><HEAD lang=zh><script>window.X="),
            ("\u{feff}<!-- <head> -->\n<!doctype html>\n<html data-a='>' lang=\"zh\">\n<!-- a --><head\n><title>x</title>", "\u{feff}<!-- <head> -->\n<!doctype html>\n<html data-a='>' lang=\"zh\">\n<!-- a --><head\n><script>window.X="),
            ("<!DOCTYPE html><header>h</header>", "<!DOCTYPE html><script>window.X="),
            ("<html><body><pre>&lt;head> <head></pre>", "<html><script>window.X="),
            ("<!doctype html><html", "<!doctype html><script>window.X="),
            ("<p>x", "<script>window.X="),
            ("hi", "<script>window.X="),
            ("", "<script>window.X="),
        ] {
            let out = String::from_utf8(boot(html, "X", &v, "<i>")).unwrap();
            assert!(out.starts_with(start), "{out}");
            assert_eq!(out.matches("</script><i>").count(), 1, "{out}");
            assert_eq!(out.replace("<script>window.X={\"a\":\"\\u003c/script>\"};</script><i>", ""), html);
        }
        // Piece by piece the place is never found too early.
        for whole in ["<!-- > --><!doctype html><html><head a=\">\"><meta>", "  <!doctype html><body>", "<html>\n<header>"] {
            let place = first_place(whole.as_bytes()).unwrap();
            for n in 0..whole.len() {
                let part = first_place(&whole.as_bytes()[..n]);
                assert!(part.is_ok_and(|at| at == place) || part.is_err_and(|at| at <= place), "{n} {part:?} {whole}");
            }
        }
    }
}
