//! An app needs one thing it does not have: a place, a picture, a web address. The owner picks where it
//! comes from, another app, the phone or the car itself, does what there is to do there, and is back.
//! The app asking learns nothing until then, and gets exactly that one thing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evpkg_spec::share::{self, Accept, LINK, PLACE};
use evpkg_spec::Manifest;
use evuios_api::{ApiError, ErrorCode};
use evuios_store::{FileIn, Received};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::bus::To;
use crate::core::Core;
use crate::files::Given;
use crate::prompts::{self, Choice};
use crate::qr_pocket;
use crate::session::{Session, random_hex};
use crate::shares::{self, Content, Offer, Parcel};
use crate::usage;

/// Looking for the right campsite takes a while.
const KEEP: Duration = Duration::from_secs(1800);
const HOLD: Duration = Duration::from_secs(25);
const TEXT: &str = "text/plain";

#[derive(Deserialize)]
pub struct Want {
    types: Vec<String>,
    title: String,
}

enum Source {
    Car,
    App { app_id: String, give: String },
    /// The secret end of the address in the QR code.
    Phone(String),
}

struct Ask {
    from: (String, String),
    token: String,
    want: Accept,
    source: Source,
    result: Option<Parcel>,
    made: Instant,
}

#[derive(Default)]
pub struct Asks {
    open: Mutex<BTreeMap<String, Ask>>,
    changed: Notify,
}

impl Asks {
    fn put(&self, id: &str, a: Ask) {
        let mut g = self.open.lock().unwrap();
        // One question at a time. A new one means the page forgot about the old one.
        g.retain(|_, x| x.made.elapsed() < KEEP && x.token != a.token);
        g.insert(id.to_owned(), a);
        drop(g);
        self.changed.notify_waiters();
    }

    /// `false` when it was answered or given up already.
    fn settle(&self, id: &str, p: Parcel) -> bool {
        let mut g = self.open.lock().unwrap();
        let ok = g.get_mut(id).filter(|a| a.result.is_none() && a.made.elapsed() < KEEP).map(|a| a.result = Some(p)).is_some();
        drop(g);
        self.changed.notify_waiters();
        ok
    }

    /// What came from the phone and was never fetched goes with it.
    pub fn tidy(&self) {
        let old = {
            let mut g = self.open.lock().unwrap();
            let ids: Vec<String> = g.iter().filter(|(_, a)| a.made.elapsed() >= KEEP).map(|(id, _)| id.clone()).collect();
            ids.iter().filter_map(|id| g.remove(id)).collect::<Vec<_>>()
        };
        if !old.is_empty() {
            tokio::task::spawn_blocking(move || drop(old));
        }
    }

    fn drop_unanswered(&self, id: &str) {
        let mut g = self.open.lock().unwrap();
        if g.get(id).is_some_and(|a| a.result.is_none()) {
            g.remove(id);
        }
        drop(g);
        self.changed.notify_waiters();
    }
}

/// The owner went back, or closed whatever was open for it.
pub fn cancel(core: &Core, id: &str) {
    core.asks.drop_unanswered(id);
    core.bus.send(To::System, "share.back", json!({"ask": id}));
}

fn is_file(t: &str) -> bool {
    ["image/", "video/", "audio/", "text/", "application/"].iter().any(|g| t.starts_with(g))
}

fn sources(core: &Core, asking: &Manifest, want: &Accept) -> Vec<Choice> {
    let mut out = Vec::new();
    for a in core.apps.snapshot().apps.values() {
        let m = a.manifest();
        for x in m.gives.iter().filter(|x| m.app_id != asking.app_id && x.meets(want)) {
            out.push(Choice {
                value: format!("app {} {}", m.app_id, x.id),
                label: m.name.clone(),
                style: "plain",
                note: Some(format!("{} · {}", x.title.trim(), core.publisher_label(&m.app_id))),
                app_id: Some(m.app_id.clone()),
            });
        }
    }
    out.sort_by(|a, b| (&a.label, &a.value).cmp(&(&b.label, &b.value)));
    let mut own = |value: &str, label: &str, note: &str| {
        out.push(Choice { value: value.into(), label: label.into(), style: "plain", note: Some(note.into()), app_id: None });
    };
    if want.takes(PLACE) && core.vehicle.snapshot().location.is_some() {
        own("car", "车现在的位置", "只给这一次，应用以后仍读不到位置");
    }
    if want.takes(PLACE) {
        for p in core.places.all() {
            own(&format!("place {}", p.id), &p.name, "你保存的位置，只给这一次");
        }
    }
    if want.types.iter().any(|t| t == LINK || is_file(t)) {
        let only_text = want.types.iter().all(|t| t == LINK || t == TEXT);
        own("phone", "手机", if only_text { "扫二维码，在手机上输入或粘贴" } else { "扫二维码，从手机里选" });
    }
    out
}

pub async fn ask(core: &Arc<Core>, m: &Manifest, token: &str, s: &Session, w: Want) -> Result<Value, ApiError> {
    let want = Accept { id: "want".into(), title: w.title, types: w.types };
    want.check("share.ask").map_err(ApiError::invalid)?;
    if !s.in_car {
        return Err(ApiError::new(ErrorCode::NotSupported, "请在车机上使用"));
    }
    let title = want.title.trim().to_owned();
    let answer = prompts::pick_source(core, m, &title, sources(core, m, &want), token).await?;
    let id = random_hex::<16>();
    let new = |source, result| Ask { from: (m.app_id.clone(), m.name.clone()), token: token.to_owned(), want: want.clone(), source, result, made: Instant::now() };
    let page = core.sessions.shell_of(token);
    let audit = |from: &str| core.audit(&m.app_id, None, "shared", &format!("要“{title}”，由“{from}”提供"));
    match answer.as_str() {
        a if a == "car" || a.starts_with("place ") => {
            let (name, lat, lon) = match a.strip_prefix("place ") {
                Some(place) => core.places.get(place).map(|p| (p.name, p.latitude, p.longitude)).ok_or(ErrorCode::CancelledByOwner)?,
                None => core.vehicle.snapshot().location.map(|(lat, lon)| ("车的位置".to_owned(), lat, lon)).ok_or(ErrorCode::VehicleOffline)?,
            };
            audit(&name);
            let content = Content::Data(json!({"name": name, "latitude": lat, "longitude": lon}));
            let p = Parcel { accept: None, kind: PLACE.into(), title: name, from: (None, "车".into()), content, made: Instant::now() };
            core.asks.put(&id, new(Source::Car, Some(p)));
        }
        "phone" => {
            let key = random_hex::<16>();
            let url = format!("{}/phone/ask/{key}", qr_pocket::detect_pocket_base_url(core.port()));
            audit("手机");
            core.asks.put(&id, new(Source::Phone(key), None));
            core.bus.send(To::System, "share.phone", json!({"page": page, "ask": id, "title": title, "url": url, "qr_svg": qr_pocket::render_qr_svg(&url, 3)}));
        }
        a => {
            let Some((app_id, give)) = a.strip_prefix("app ").and_then(|a| a.split_once(' ')) else {
                return Err(ErrorCode::CancelledByOwner.into());
            };
            audit(&core.app_name(app_id));
            core.asks.put(&id, new(Source::App { app_id: app_id.into(), give: give.into() }, None));
            core.bus.send(To::System, "share.open", json!({"page": page, "app_id": app_id, "ask": id, "for": m.name, "title": title}));
        }
    }
    Ok(json!({"ask": id}))
}

/// Held open a while, so the page hears at once and still notices when this program was restarted.
pub async fn wait(core: &Core, token: &str, s: &Session, id: &str) -> Value {
    let end = tokio::time::Instant::now() + HOLD;
    loop {
        let changed = core.asks.changed.notified();
        let ready = core.asks.open.lock().unwrap().get(id).is_some_and(|a| a.result.is_some());
        // The desk is just bringing this page back. A file can only be read by a page in use.
        while ready && !core.sessions.in_use(token) {
            if tokio::time::Instant::now() >= end {
                return json!({"done": false, "item": null});
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        {
            let mut g = core.asks.open.lock().unwrap();
            match g.get(id).filter(|a| a.token == token && a.made.elapsed() < KEEP) {
                None => return json!({"done": true, "item": null}),
                Some(a) if ready && a.result.is_some() => {
                    let p = g.remove(id).and_then(|a| a.result);
                    drop(g);
                    return json!({"done": true, "item": p.map(|p| shares::deliver(core, token, s, p))});
                }
                Some(_) => {}
            }
        }
        if tokio::time::timeout_at(end, changed).await.is_err() {
            return json!({"done": false, "item": null});
        }
    }
}

/// For the page of the app the owner picked.
pub async fn request(core: &Core, token: &str, s: &Session) -> Value {
    core.sessions.in_use_or_wait(token).await;
    if core.sessions.display_of(token).is_none() {
        return json!({"request": null});
    }
    let g = core.asks.open.lock().unwrap();
    let found = g.iter().filter(|(_, a)| a.result.is_none() && a.made.elapsed() < KEEP).find_map(|(id, a)| match &a.source {
        Source::App { app_id, give } if *app_id == s.app_id => {
            Some(json!({"id": id, "give": give, "types": a.want.types, "title": a.want.title.trim(), "from": {"app_id": a.from.0, "name": a.from.1}}))
        }
        _ => None,
    });
    json!({"request": found})
}

/// Without an offer: the owner decided against it.
pub async fn answer(core: &Arc<Core>, m: &Manifest, token: &str, id: &str, offer: Option<Offer>) -> Result<Value, ApiError> {
    let gone = || ApiError::new(ErrorCode::CancelledByOwner, "对方已经不再需要了");
    let want = {
        let g = core.asks.open.lock().unwrap();
        let ask = g.get(id).filter(|x| x.result.is_none() && matches!(&x.source, Source::App { app_id, .. } if *app_id == m.app_id));
        ask.map(|x| x.want.clone()).ok_or_else(gone)?
    };
    let Some(o) = offer else {
        cancel(core, id);
        return Ok(json!({}));
    };
    // The owner has to be looking at it: nothing is handed over from behind another app.
    if !core.sessions.in_use(token) {
        return Err(ErrorCode::NoDisplay.into());
    }
    if !want.takes(&o.kind) {
        return Err(ApiError::invalid(format!("对方要的是 {}", want.types.join("、"))));
    }
    let (kind, title, content) = shares::check(core, m, o).await?;
    let p = Parcel { accept: None, kind, title, from: (Some(m.app_id.clone()), m.name.clone()), content, made: Instant::now() };
    if !core.asks.settle(id, p) {
        return Err(gone());
    }
    core.bus.send(To::System, "share.back", json!({"ask": id}));
    Ok(json!({}))
}

// ---------------------------------------------------------------- from the phone

fn by_key(core: &Core, key: &str) -> Option<(String, Accept, String)> {
    let g = core.asks.open.lock().unwrap();
    g.iter().find_map(|(id, a)| match &a.source {
        Source::Phone(k) if k == key && a.result.is_none() && a.made.elapsed() < KEEP => Some((id.clone(), a.want.clone(), a.from.1.clone())),
        _ => None,
    })
}

/// What the page on the phone has to offer. `None` for a link that is used up.
pub fn phone_form(core: &Core, key: &str) -> Option<Value> {
    let (_, want, name) = by_key(core, key)?;
    let files: Vec<&String> = want.types.iter().filter(|t| is_file(t) && *t != TEXT).collect();
    Some(json!({"app": name, "title": want.title.trim(), "link": want.takes(LINK), "text": want.takes(TEXT), "files": files, "max": usage::room(core)}))
}

/// Text or an address, typed on the phone.
pub fn phone_text(core: &Core, key: &str, text: &str) -> Result<(), String> {
    let (id, want, _) = by_key(core, key).ok_or("链接已失效，请在车机上重新扫码")?;
    let text = text.trim();
    let link = json!({"url": text});
    let (kind, data) = match share::check_data(LINK, &link) {
        Ok(()) if want.takes(LINK) => (LINK, link),
        _ if want.takes(TEXT) && !text.is_empty() => (TEXT, json!(text)),
        _ if want.takes(LINK) => return Err("请填写完整的网址，例如 https://www.bilibili.com".into()),
        _ => return Err("请先填写内容".into()),
    };
    if text.len() > share::MAX_DATA_BYTES {
        return Err("内容太长".into());
    }
    from_phone(core, &id, kind.into(), share::kind_zh(kind).into(), Content::Data(data))
}

pub async fn phone_file(core: &Core, key: &str, name: &str, claimed: &str, file: Received) -> Result<(), String> {
    let (id, want, _) = by_key(core, key).ok_or("链接已失效，请在车机上重新扫码")?;
    if file.size == 0 {
        return Err("这个文件是空的，请换一个".into());
    }
    // Phones do not know the type of a .gpx or .kml. The app has to look inside in any case.
    let kind = if is_file(claimed) && share::is_kind(claimed) && want.takes(claimed) {
        claimed
    } else {
        let unsure = matches!(claimed, "" | "application/octet-stream");
        want.types.iter().find(|t| unsure && is_file(t) && !t.ends_with('*')).ok_or("这种文件用不了，请换一个")?
    };
    let name = clean_name(name);
    let title = name.chars().take(40).collect();
    let file = file.named(&name).map_err(|e| format!("车机没能保存：{e}"))?;
    let given = Given { file: FileIn::at(&file.path()), size: file.size, ours: Some(Arc::new(file)) };
    from_phone(core, &id, kind.to_owned(), title, Content::File(given))
}

fn from_phone(core: &Core, id: &str, kind: String, title: String, content: Content) -> Result<(), String> {
    let p = Parcel { accept: None, kind, title, from: (None, "手机".into()), content, made: Instant::now() };
    if !core.asks.settle(id, p) {
        return Err("链接已失效，请在车机上重新扫码".into());
    }
    core.bus.send(To::System, "share.back", json!({"ask": id}));
    Ok(())
}

fn clean_name(name: &str) -> String {
    let n: String = name.chars().filter(|c| !evpkg_spec::misleads(*c) && !"/\\:*?\"<>|".contains(*c)).collect();
    let n = n.trim().trim_start_matches('.');
    let mut n: String = n.chars().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect();
    if n.is_empty() {
        n = "文件".into();
    }
    n
}

/// The app is open already, and may send what it was given wherever it is allowed to.
pub fn where_it_may_go(m: &Manifest) -> Option<String> {
    m.reaches_zh().map(|to| format!("你给它的内容可能被发送到：{to}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_a_phone_stay_inside_their_folder() {
        for (name, ok) in [("../../etc/passwd", "etcpasswd"), (".hidden", "hidden"), ("a\n.jpg", "a.jpg"), ("", "文件"), ("..", "文件"), ("照片 1.jpg", "照片 1.jpg")] {
            assert_eq!(clean_name(name), ok, "{name:?}");
        }
        assert!(clean_name(&format!("{}.gpx", "长".repeat(300))).ends_with(".gpx"));
        assert!(clean_name(&"长".repeat(300)).len() <= 180, "names are limited to 255 bytes");
    }
}
