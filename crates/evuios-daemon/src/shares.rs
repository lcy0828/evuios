//! One app hands something to another. The sender says what it has, the owner chooses where it goes,
//! and the receiver gets exactly that one thing. Apps never learn what else is installed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::share::{self, LINK, MAX_DATA_BYTES};
use evpkg_spec::{Cap, Manifest, tidy};
use evuios_api::{ApiError, ErrorCode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::bus::To;
use crate::core::Core;
use crate::files::Given;
use crate::prompts::{self, Choice};
use crate::session::Session;
use crate::{media, qr_pocket, to_phone};

/// Long enough to park first when the receiver is covered while driving.
const KEEP: Duration = Duration::from_secs(600);
const MAX_TITLE_CHARS: usize = 40;

#[derive(Deserialize)]
pub struct Offer {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    data: Value,
    #[serde(default)]
    path: Option<String>,
}

pub enum Content {
    Data(Value),
    File(Given),
}

pub struct Parcel {
    /// Which `accepts` entry of the receiver, unless it asked for this itself.
    pub accept: Option<String>,
    pub kind: String,
    pub title: String,
    /// App and name; no app when it came from the phone or the car.
    pub from: (Option<String>, String),
    pub content: Content,
    pub made: Instant,
}

/// At most one waiting per receiver.
#[derive(Default)]
pub struct Shares(Mutex<BTreeMap<String, Parcel>>);

impl Shares {
    pub fn tidy(&self) {
        self.0.lock().unwrap().retain(|_, p| p.made.elapsed() < KEEP);
    }
}

/// Checks what an app hands over. The title falls back to something the owner can recognise.
pub async fn check(core: &Arc<Core>, m: &Manifest, o: Offer) -> Result<(String, String, Content), ApiError> {
    if !share::is_kind(&o.kind) {
        return Err(ApiError::invalid("type 应为 text/csv 这样的格式"));
    }
    let content = match o.path {
        Some(p) if o.data.is_null() && !o.kind.starts_with("evuios/") => {
            let (file, size) = core.with_store(&m.app_id, move |s| s.existing_file(&p)).await?;
            Content::File(Given { file, size, ours: None })
        }
        Some(_) => return Err(ApiError::invalid("data 和 path 只能给一个，evuios/ 开头的类型只能用 data")),
        None => {
            share::check_data(&o.kind, &o.data).map_err(ApiError::invalid)?;
            if o.data.to_string().len() > MAX_DATA_BYTES {
                return Err(ApiError::new(ErrorCode::QuotaExceeded, "内容超过 8 MB，请写成文件再用 path 交出"));
            }
            Content::Data(o.data)
        }
    };
    let file = if let Content::File(g) = &content { g.file.name() } else { "" };
    let title = [&o.title, file].into_iter().map(|t| tidy(t, MAX_TITLE_CHARS)).find(|t| !t.is_empty());
    let title = title.unwrap_or_else(|| share::kind_zh(&o.kind).to_owned());
    Ok((o.kind, title, content))
}

fn places(core: &Core, sender: &str, kind: &str) -> Vec<Choice> {
    let mut out = Vec::new();
    for a in core.apps.snapshot().apps.values() {
        let m = a.manifest();
        for x in m.accepts.iter().filter(|x| m.app_id != sender && x.takes(kind)) {
            let online = if m.declares(Cap::Network) { "，这个应用会联网" } else { "" };
            out.push(Choice {
                value: format!("app {} {}", m.app_id, x.id),
                label: m.name.clone(),
                style: "plain",
                note: Some(format!("{} · {}{online}", x.title.trim(), core.publisher_label(&m.app_id))),
                app_id: Some(m.app_id.clone()),
            });
        }
    }
    out.sort_by(|a, b| (&a.label, &a.value).cmp(&(&b.label, &b.value)));
    out
}

pub async fn send(core: &Arc<Core>, m: &Manifest, token: &str, in_car: bool, o: Offer) -> Result<Value, ApiError> {
    let (kind, title, content) = check(core, m, o).await?;
    let to_phone = matches!(content, Content::File(..)) || kind == LINK;
    if !in_car {
        if !to_phone {
            return Err(ApiError::new(ErrorCode::NotSupported, "请在车机上交给其他应用"));
        }
        return Ok(show_link(core, m, token, &title, &content));
    }
    core.sessions.in_use_or_wait(token).await;
    let mut list = places(core, &m.app_id, &kind);
    if to_phone {
        list.push(Choice { value: "phone".into(), label: "手机".into(), style: "plain", note: Some("扫二维码".into()), app_id: None });
    }
    let answer = prompts::pick_place(core, m, format!("“{}”要把“{title}”交给谁？", m.name), list, token).await?;
    if answer == "phone" {
        return Ok(show_link(core, m, token, &title, &content));
    }
    let Some((to, accept)) = answer.strip_prefix("app ").and_then(|a| a.split_once(' ')) else {
        return Err(ErrorCode::CancelledByOwner.into());
    };
    core.audit(&m.app_id, None, "shared", &format!("把“{title}”交给“{}”", core.app_name(to)));
    let parcel = Parcel { accept: Some(accept.into()), kind, title, from: (Some(m.app_id.clone()), m.name.clone()), content, made: Instant::now() };
    {
        core.shares.tidy();
        core.shares.0.lock().unwrap().insert(to.to_owned(), parcel);
    }
    core.bus.send(To::System, "share.open", json!({"page": core.sessions.shell_of(token), "app_id": to}));
    Ok(json!({"to": "app"}))
}

/// EvuiOS's own dialog around the page shows it, so apps need no code for this.
fn show_link(core: &Core, m: &Manifest, token: &str, title: &str, content: &Content) -> Value {
    let link = match content {
        Content::File(g) => to_phone::link(core, &m.app_id, title, to_phone::VALID_S, vec![to_phone::Content::File(g.file.clone())]),
        Content::Data(v) => {
            let url = v["url"].as_str().unwrap_or_default();
            json!({"path": url, "url": url, "qr_svg": qr_pocket::render_qr_svg(url, 3)})
        }
    };
    let file = matches!(content, Content::File(..));
    core.bus.send(To::System, "share.link", json!({"page": core.sessions.shell_of(token), "title": title, "file": file, "href": link["path"], "qr_svg": link["qr_svg"]}));
    json!({"to": "phone"})
}

pub async fn receive(core: &Core, token: &str, s: &Session) -> Value {
    // A forgotten page in the background must not take what was meant for the one on the screen.
    core.sessions.in_use_or_wait(token).await;
    if core.sessions.display_of(token).is_none() {
        return json!({"item": null});
    }
    let Some(p) = core.shares.0.lock().unwrap().remove(&s.app_id).filter(|p| p.made.elapsed() < KEEP) else {
        return json!({"item": null});
    };
    json!({"item": deliver(core, token, s, p)})
}

/// As the receiving page sees it.
pub fn deliver(core: &Core, token: &str, s: &Session, p: Parcel) -> Value {
    let mut item = json!({"type": p.kind, "title": p.title, "from": {"name": p.from.1}});
    if let Some(a) = p.accept {
        item["accept"] = json!(a);
    }
    if let Some(a) = p.from.0 {
        item["from"]["app_id"] = json!(a);
    }
    match p.content {
        Content::Data(v) => item["data"] = v,
        Content::File(g) => {
            let (name, size) = (g.file.name().to_owned(), g.size);
            let url = media::issue(core, token, s, None, media::Source::Shared(g, p.kind));
            item["file"] = json!({"name": name, "size": size, "url": url});
        }
    }
    item
}
