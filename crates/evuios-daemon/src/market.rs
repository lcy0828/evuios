//! What an app that is a store sees, and what it can ask for. EvuiOS itself fetches, checks and installs:
//! a store can neither write what the owner reads before something new is installed nor press the button.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use evpkg_spec::{Cap, Manifest};
use evuios_api::{ApiError, ErrorCode};
use evuios_apps::{Offer, Prepared, Source};
use evuios_store::Receiving;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::{Caller, page_session, params};
use crate::bus::To;
use crate::clock::rfc3339;
use crate::core::{Core, publisher_zh};
use crate::files::AsSeen;
use crate::prompts::{self, Wish};
use crate::store::{self, not_installed};
use crate::{notices, receive, usage};

type Reply = Result<Value, ApiError>;

/// Of one store. The owner looks at them one by one.
const MAX_WAITING: usize = 4;
const LOOKS_PER_MINUTE: usize = 10;
/// Who has signed a package, or handed it over.
const MAX_BESIDE: u64 = 64 * 1024;

// ---------------------------------------------------------------- what there is

/// Apps tell the sources apart by this. Some addresses have a key of the owner in them.
fn id_of(url: &str) -> String {
    hex::encode(&Sha256::digest(url)[..8])
}

fn source_view(core: &Core, s: &Source) -> Value {
    let host = s.url.split_once("://").filter(|(kind, _)| *kind != "file").and_then(|(_, rest)| rest.split(['/', '?']).next()?.rsplit('@').next());
    let read = (s.synced_at > 0).then(|| rfc3339(s.synced_at));
    json!({"id": id_of(&s.url), "name": s.name, "host": host, "official": s.official, "reviewed": store::is_catalog(core, s), "count": s.packages.len(), "synced_at": read, "error": s.error})
}

pub fn list(core: &Core, icon: impl Fn(&str, &str) -> Option<String>) -> Value {
    let apps = core.apps.snapshot().apps;
    let offer = |o: Offer| {
        let (m, here) = (&o.entry.manifest, apps.get(&o.entry.manifest.app_id));
        let appearance_tags = m
            .appearance
            .as_ref()
            .map(|ap| ap.tags(m.theme.is_some()))
            .unwrap_or_else(|| if m.theme.is_some() { vec!["theme"] } else { Vec::new() });
        json!({
            "app_id": m.app_id, "version": m.version, "name": m.name, "summary": m.summary, "category": m.category, "author": m.publisher_name(),
            "description": m.store.description, "changelog": m.store.changelog, "source": id_of(&o.source_url), "official": o.official,
            "publisher": publisher_zh(o.official, &o.publisher, m),
            "icon": icon(&m.app_id, &m.version), "size": o.entry.size_bytes, "unpacked": o.entry.unpacked_bytes,
            "permissions": m.caps().into_iter().map(|c| json!({"cap": c, "title": c.title_zh(), "level": c.level(), "reason": m.reason_for(c)})).collect::<Vec<_>>(),
            "high": m.declares(Cap::Root), "has_ui": m.ui.is_some(), "theme": m.theme.is_some(), "appearance": m.appearance.is_some(),
            "appearance_tags": appearance_tags, "background": m.works_behind(), "driving": m.driving(),
            "surfaces": &m.surfaces, "surface_badge": m.surface_badge(), "iconless_instant": m.is_iconless_instant(),
            "missing": m.platform.features.iter().filter(|f| core.unavailable(f).is_some()).collect::<Vec<_>>(),
            "installed": here.map(|a| &a.manifest().version), "update": here.is_some_and(|a| o.updates(a)), "other_publisher": here.is_some_and(|a| !o.continues(a)),
            "in_settings": core.preinstalled.is_in_settings(&m.app_id),
            "removable": store::why_it_stays(core, &m.app_id).is_none(),
        })
    };
    json!({
        "offers": core.sources.offers().into_iter().filter(|o| {
            let id = &o.entry.manifest.app_id;
            if core.is_app_hidden(id) {
                return false;
            }
            !core.preinstalled.is_in_settings(id) || apps.get(id).is_some_and(|a| o.official && o.updates(a))
        }).map(offer).collect::<Vec<_>>(),
        "sources": core.sources.list().iter().map(|s| source_view(core, s)).collect::<Vec<_>>(),
    })
}

/// Not the same any more when that list is not.
pub fn mark(core: &Core) -> (u64, Vec<(String, String, String)>) {
    let apps = core.apps.snapshot().apps.into_iter();
    (core.sources.changes(), apps.map(|(id, a)| (id, a.current.manifest.version, a.publisher)).collect())
}

pub async fn refresh(core: &Arc<Core>, m: &Manifest) -> Reply {
    if !core.limits.lock().unwrap().allow(&m.app_id, "refresh", LOOKS_PER_MINUTE, 60, core.now()) {
        return Err(ErrorCode::RateLimited.into());
    }
    store::sync_all(core).await;
    Ok(json!({}))
}

pub async fn add_source(core: &Core, m: &Manifest, who: &Caller, p: Value) -> Reply {
    let url = p["url"].as_str().unwrap_or_default().trim();
    if !["https://", "http://"].iter().any(|p| url.starts_with(p)) || url.len() > store::MAX_URL || url.contains(char::is_whitespace) {
        return Err(ApiError::invalid("url 应为 https:// 开头的网址"));
    }
    if let Some(s) = core.sources.list().iter().find(|s| s.url == url) {
        return Ok(json!({"added": true, "source": source_view(core, s)}));
    }
    let wish = Wish {
        title: format!("“{}”想添加一个软件源", m.name),
        code: Some(url.into()),
        lines: vec!["添加后可以从那里安装应用，装过的应用也从那里收到更新。这一步不会安装任何东西。".into()],
        button: "添加",
        ..Wish::default()
    };
    if !prompts::agree(core, m, Some(Cap::Install), wish, page_session(core, who)?.0).await? {
        return Ok(json!({"added": false}));
    }
    let s = store::sync(core, url).await.map_err(|e| ApiError::new(ErrorCode::NetworkFailed, e))?;
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({"added": true, "source": source_view(core, &s)}))
}

// ---------------------------------------------------------------- installing

#[derive(Deserialize)]
struct What {
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    file: Option<String>,
}

fn from_source(core: &Core, app_id: &str, source: Option<&str>) -> Result<Offer, ApiError> {
    let all = core.sources.offers_of(app_id).into_iter().map(|o| o.source_url).filter(|u| source.is_none_or(|s| id_of(u) == s));
    let mut urls = all.collect::<BTreeSet<_>>().into_iter();
    match (urls.next(), urls.next()) {
        (Some(url), None) => store::find_offer(core, app_id, &url),
        // Any of them will do for an update by whoever has made the installed one.
        (Some(_), Some(_)) => {
            let update = core.apps.get(app_id).and_then(|a| core.sources.update_for(&a));
            Some(update.ok_or_else(|| ApiError::invalid("几个软件源都有这个应用，请用 source 写明是哪一个"))?)
        }
        _ => None,
    }
    .ok_or_else(|| ApiError::invalid("软件源里没有这个应用，它可能刚被撤下，请先刷新"))
}

/// What the store has fetched by itself. The package is copied first: nobody can put something else in
/// its place once it has been looked at.
async fn from_file(core: &Arc<Core>, m: &Manifest, path: &str) -> Result<Prepared, ApiError> {
    let at = path.to_owned();
    let (file, size) = core.with_store(&m.app_id, move |s| s.existing_file(&at)).await?;
    let (signature, transfer) = (beside(core, m, path, "sig").await?, beside(core, m, path, "transfer").await?);
    let to = Receiving::new(&core.apps.receiving()).map_err(receive::not_kept)?;
    let mut look = |have: u64, _: Option<u64>| usage::may_store(core, size.saturating_sub(have));
    let packed = receive::copy(&AsSeen::new(file, size), to, &mut look).await?.finish();
    store::check(core, packed, signature, transfer, None).await.map_err(not_installed)
}

/// `<package>.sig.json` or `<package>.transfer.json`, if it is there.
async fn beside<T: DeserializeOwned>(core: &Core, m: &Manifest, path: &str, kind: &str) -> Result<Option<T>, ApiError> {
    let at = format!("{path}.{kind}.json");
    let found = core.with_store(&m.app_id, {
        let at = at.clone();
        move |s| match s.read_file(&at, 0, MAX_BESIDE) {
            Err(evuios_store::StoreError::NotFound) => Ok(None),
            r => r.map(|(bytes, _)| Some(bytes)),
        }
    });
    let read = |b: Vec<u8>| serde_json::from_slice(&b).map_err(|_| not_installed(format!("“{at}”格式有误")));
    found.await?.map(read).transpose()
}

pub async fn install(core: &Arc<Core>, m: &Manifest, who: &Caller, p: Value) -> Reply {
    let by = Some(m.app_id.as_str());
    let p = match params(p)? {
        What { app_id: Some(id), source, file: None } => store::fetch_offer(core, &from_source(core, &id, source.as_deref())?, by).await?,
        What { app_id: None, source: None, file: Some(path) } => from_file(core, m, &path).await?,
        _ => return Err(ApiError::invalid("写 app_id，或者写 file。source 和 app_id 一起用")),
    };
    let (app_id, version) = (p.package.manifest.app_id.clone(), p.package.manifest.version.clone());
    let answer = |installed: bool| json!({"installed": installed, "app_id": app_id, "version": version});
    // An older version may have a hole that the newer one has closed.
    if !store::needs_review(&p) && store::is_newer(&p) {
        store::commit(core, p, by).await.map_err(not_installed)?;
        return Ok(answer(true));
    }
    if store::waiting_for(core, &m.app_id) >= MAX_WAITING {
        return Err(ApiError::new(ErrorCode::RateLimited, format!("已经有 {MAX_WAITING} 个应用在等车主确认，请先等车主决定")));
    }
    let v = store::hold(core, p, by, true);
    let id = v["id"].as_str().unwrap_or_default().to_owned();
    let wish = Wish { title: v["title"].as_str().unwrap_or_default().to_owned(), button: "安装", install: Some(v), ..Wish::default() };
    // The page may have been closed while it was coming.
    let asked = match &who.session {
        Some(token) => prompts::agree(core, m, Some(Cap::Install), wish, token).await,
        None => Err(ErrorCode::NoDisplay.into()),
    };
    match asked {
        Ok(true) => {
            store::commit_held(core, &id).await.map_err(not_installed)?;
            Ok(answer(true))
        }
        Err(e) if e.code == ErrorCode::NoDisplay => {
            store::ask_later(core, &id);
            let mut v = answer(false);
            v["waiting"] = json!(true);
            Ok(v)
        }
        no => {
            store::let_go(core, |i, _| i == id);
            no.map(|_| answer(false))
        }
    }
}

// ---------------------------------------------------------------- what nobody should use any more

/// Which of the installed apps have been withdrawn, by whom, and why.
pub fn withdrawn(core: &Core, a: &evuios_apps::InstalledApp) -> Option<Value> {
    core.sources.withdrawn_for(a).map(|(by, w)| json!({"by": by, "reason": w.reason}))
}

/// Tells the owner once. The app stays as it is: what to do about it is up to them.
pub fn warn(core: &Core) {
    let notice = |id: &str| format!("withdrawn-{id}");
    let apps = core.apps.snapshot().apps;
    let now: BTreeMap<String, String> = apps
        .iter()
        .filter_map(|(id, a)| {
            let (by, w) = core.sources.withdrawn_for(a)?;
            let text = format!("软件源“{by}”撤下了“{}” {}：{}\n应用还在，要不要继续用由你决定，可以在设置里卸载它。", a.manifest().name, a.manifest().version, w.reason);
            Some((id.clone(), text))
        })
        .collect();
    let before = core.settings.read(|s| s.withdrawn.clone());
    if now == before || core.settings.change(|s| s.withdrawn.clone_from(&now)).is_err() {
        return;
    }
    before.keys().filter(|id| !now.contains_key(*id)).for_each(|id| core.notices.clear(core, "evuios", &notice(id)));
    for (id, text) in now.iter().filter(|(id, text)| before.get(*id) != Some(*text)) {
        notices::show(core, "evuios", &notice(id), text, "warning");
        core.audit(id, None, "system", "被软件源撤下，已提醒");
    }
}
