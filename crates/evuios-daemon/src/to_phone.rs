//! What the owner fetches with the phone: files that an app or EvuiOS has put together, behind a link that
//! nobody can guess. What comes off the dashcam's drive is there only as long as the app that has shared
//! it may still look at it itself.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use evpkg_spec::{Cap, Grant};
use evuios_api::Context;
use evuios_api::rules::how_long;
use evuios_store::FileIn;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::core::Core;
use crate::files::AsSeen;
use crate::gateway::PHONE_PAGE;
use crate::http::{self, Request, escape_html};
use crate::session::random_hex;
use crate::{media, qr_pocket};

/// Unless an app wants it to be longer.
pub const VALID_S: u64 = 20 * 60;
const MOST_LINKS_OF_ONE: usize = 200;
const MAX_TITLE_CHARS: usize = 120;

pub enum Content {
    File(FileIn),
    /// Off the dashcam's drive, by the path that apps know.
    Clip(String),
}

/// What a checksum is of.
#[derive(PartialEq)]
struct Version {
    size: u64,
    since: Option<SystemTime>,
    /// Nothing is left out.
    is_whole: bool,
}

struct Item {
    name: String,
    content: Content,
    sum: tokio::sync::Mutex<Option<(Version, String)>>,
}

struct Link {
    /// Who shares it, or `evuios`.
    app_id: String,
    title: String,
    until: u64,
    items: Vec<Item>,
}

#[derive(Default)]
pub struct Links(Mutex<BTreeMap<String, Arc<Link>>>);

pub fn link(core: &Core, app_id: &str, title: &str, valid_s: u64, what: Vec<Content>) -> Value {
    let (key, now) = (random_hex::<16>(), core.now());
    let items = what.into_iter().map(|content| {
        let name = match &content {
            Content::File(f) => f.name(),
            Content::Clip(path) => path.rsplit('/').next().unwrap_or_default(),
        };
        Item { name: name.to_owned(), content, sum: Default::default() }
    });
    let link = Link { app_id: app_id.into(), title: title.trim().chars().take(MAX_TITLE_CHARS).collect(), until: now + valid_s, items: items.collect() };
    {
        let mut g = core.links.0.lock().unwrap();
        g.retain(|_, l| l.until > now);
        // Whoever makes too many of them loses one of its own.
        let its: Vec<_> = g.iter().filter(|(_, l)| l.app_id == app_id).map(|(k, l)| (l.until, k.clone())).collect();
        if its.len() >= MOST_LINKS_OF_ONE
            && let Some((_, first)) = its.iter().min()
        {
            g.remove(first);
        }
        g.insert(key.clone(), Arc::new(link));
    }
    let path = format!("/share/{key}");
    let url = format!("{}{path}", qr_pocket::detect_pocket_base_url(core.port()));
    json!({"url": url, "path": path, "qr_svg": qr_pocket::render_qr_svg(&url, 3), "expires_in_s": valid_s})
}

impl Item {
    /// As it is now. `None`: it is gone, or the app may not look at it any more.
    async fn look(&self, core: &Core, app_id: &str) -> Option<AsSeen> {
        match &self.content {
            Content::File(f) => Some(AsSeen::new(f.clone(), http::open_in(f).await?.metadata().await.ok()?.len())),
            Content::Clip(path) => {
                let may = core.apps.get(app_id).is_some() && matches!(core.grant(app_id, Cap::Dashcam), Grant::WhileUsing | Grant::Always);
                // Only pages can share something, so it is what the page gets to see.
                if may { media::clip(core, app_id, Context::Ui, path).await.ok() } else { None }
            }
        }
    }

    /// Worked out when somebody asks for it: there may be gigabytes to go through.
    async fn sum(&self, core: &Core, app_id: &str) -> Option<String> {
        let mut known = self.sum.lock().await;
        let it = self.look(core, app_id).await?;
        let there = http::open_in(&it.file).await?.metadata().await.ok()?;
        let now = Version { size: there.len(), since: there.modified().ok(), is_whole: it.is_whole() };
        if let Some((of, sum)) = &*known
            && *of == now
        {
            return Some(sum.clone());
        }
        let mut hash = Sha256::new();
        let mut from = it.open(0..it.size).await.ok()?;
        while let Some(piece) = from.next().await.ok()? {
            hash.update(piece);
        }
        let sum = hex::encode(hash.finalize());
        *known = Some((now, sum.clone()));
        Some(sum)
    }

    fn kind(&self) -> &str {
        media::harmless_type(http::content_type(&self.name))
    }

    async fn send(&self, s: &mut TcpStream, req: &Request, core: &Core, app_id: &str) {
        let Some(it) = self.look(core, app_id).await else { return gone(s).await };
        let save = if req.param("dl").is_some() { as_attachment(&self.name) } else { String::new() };
        // What an app shares can be anything, and here it would be a page of ours.
        it.send(s, req, self.kind(), &format!("{}{save}", media::LOOK_ONLY)).await;
    }
}

fn as_attachment(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let safe: String = name.chars().map(|c| if plain(c) { c } else { '_' }).collect();
    let full: String = name.bytes().map(|b| if plain(b.into()) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect();
    format!("Content-Disposition: attachment; filename=\"{safe}\"; filename*=UTF-8''{full}\r\n")
}

const HEAD: &str = r#"<!DOCTYPE html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex">
<style>:root{color-scheme:dark}body{margin:0 auto;padding:20px 16px 40px;background:#111214;color:#f4f4f6;font:16px/1.6 -apple-system,"PingFang SC",sans-serif;max-width:640px}
h1{font-size:21px;margin:0 0 4px}p{color:#9ca3af;font-size:14px;margin:0 0 16px}.c{background:#1c1e22;border:1px solid #2b2e34;border-radius:14px;padding:14px;margin-bottom:12px}
.c b{display:block;font-size:15px;word-break:break-all}.c small{color:#9ca3af;display:block;word-break:break-all;margin:2px 0 10px}video,img,audio{display:block;width:100%;border-radius:10px;margin-bottom:10px;background:#000}
a{display:block;text-align:center;padding:12px;border-radius:10px;background:#3e6ae1;color:#fff;font-weight:600;text-decoration:none}</style>"#;
/// One after the other: each of them goes through a whole file.
const SUMS: &str = "<script>(async()=>{for(const e of document.querySelectorAll('[data-sum]')){const r=await fetch(e.dataset.sum).catch(()=>0);e.textContent=r.ok?await r.text():'读不出来'}})()</script>";

fn size(bytes: u64) -> String {
    if bytes < 1_000_000 { format!("{} KB", bytes.div_ceil(1000)) } else { format!("{:.1} MB", bytes as f64 / 1e6) }
}

async fn page(core: &Core, key: &str, link: &Link) -> String {
    let left = link.until.saturating_sub(core.now()) / 60 * 60;
    let left = if left == 0 { "不到 1 分钟".into() } else { how_long(left) };
    let title = if link.title.is_empty() { String::new() } else { format!("{}<br>", escape_html(&link.title)) };
    let from = escape_html(&core.app_name(&link.app_id));
    let mut html = format!("{HEAD}<title>下载到手机</title></head><body><h1>下载到手机</h1><p>{title}来自“{from}”。链接还有 {left}有效，下载时手机要一直连着现在的网络。</p>");
    let mut films = 0;
    for (i, item) in link.items.iter().enumerate() {
        let (at, name) = (format!("/share/{key}/f/{i}"), escape_html(&item.name));
        let clip = matches!(item.content, Content::Clip(_));
        let Some(it) = item.look(core, &link.app_id).await else {
            let why = if clip { "读不到这段录像了。U 盘可能已被拔出，或者应用不能再看录像。" } else { "这个文件已经被删除。" };
            html.push_str(&format!("<div class=\"c\"><b>{name}</b><small>{why}</small></div>"));
            continue;
        };
        let look = match item.kind().split('/').next() {
            Some("video") => {
                films += 1;
                format!("<video controls playsinline preload=\"{}\" src=\"{at}\"></video>", if films == 1 { "metadata" } else { "none" })
            }
            Some("image") => format!("<img alt=\"\" loading=\"lazy\" src=\"{at}\">"),
            Some("audio") => format!("<audio controls preload=\"none\" src=\"{at}\"></audio>"),
            _ => String::new(),
        };
        let about = match (clip, it.is_whole()) {
            (true, true) => " · 记录仪的原始文件，没有任何改动",
            (true, false) => " · 记录仪的原始录像，只去掉了里面的位置",
            _ => "",
        };
        html.push_str(&format!("<div class=\"c\">{look}<b>{name}</b><small>{}{about}<br>SHA-256：<span data-sum=\"{at}/sha256\">计算中</span></small><a href=\"{at}?dl=1\">下载</a></div>", size(it.size)));
    }
    if link.items.len() > 1 || link.items.iter().any(|i| matches!(i.content, Content::Clip(_))) {
        html.push_str(&format!("<div class=\"c\"><b>校验值清单</b><small>保留这份清单，以后可以证明文件没有被改动过。</small><a href=\"/share/{key}/sha256.txt\">下载清单</a></div>"));
    }
    html + SUMS + "</body></html>"
}

/// Sent as it grows: a phone would not wait that long for the beginning.
async fn list(s: &mut TcpStream, core: &Core, link: &Link) {
    if http::start_stream(s, http::TEXT, &as_attachment("sha256.txt")).await.is_err() {
        return;
    }
    for item in &link.items {
        let sum = item.sum(core, &link.app_id).await.unwrap_or_else(|| "（读不到）".into());
        if s.write_all(format!("{sum}  {}\r\n", item.name).as_bytes()).await.is_err() {
            return;
        }
    }
}

async fn gone(s: &mut TcpStream) {
    http::send(s, "404 Not Found", http::TEXT, "", "文件读不到了，U 盘可能已被拔出".as_bytes()).await;
}

/// `/share/<key>…`
pub async fn serve(s: &mut TcpStream, req: &Request, core: &Core) {
    let rest = req.path.strip_prefix("/share/").unwrap_or_default();
    let (key, what) = rest.split_once('/').unwrap_or((rest, ""));
    let link = core.links.0.lock().unwrap().get(key).filter(|l| req.is_get() && l.until > core.now()).cloned();
    let Some(link) = link else {
        let page = format!("{HEAD}<title>链接已失效</title></head><body><h1>链接已失效</h1><p>请在车机上重新生成二维码。</p></body></html>");
        return http::send(s, "404 Not Found", http::HTML, PHONE_PAGE, page.as_bytes()).await;
    };
    let (no, more) = what.strip_prefix("f/").map_or((what, ""), |w| w.split_once('/').unwrap_or((w, "")));
    match (no, more, no.parse::<usize>().ok().and_then(|i| link.items.get(i))) {
        ("", ..) => http::send(s, "200 OK", http::HTML, PHONE_PAGE, page(core, key, &link).await.as_bytes()).await,
        ("sha256.txt", ..) => list(s, core, &link).await,
        (_, "", Some(item)) => item.send(s, req, core, &link.app_id).await,
        (_, "sha256", Some(item)) => match item.sum(core, &link.app_id).await {
            Some(sum) => http::send(s, "200 OK", http::TEXT, "", sum.as_bytes()).await,
            None => gone(s).await,
        },
        _ => gone(s).await,
    }
}
