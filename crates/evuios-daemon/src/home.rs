//! An app in the place of EvuiOS's own home page, and what an app may know and do about the others if the
//! owner lets it. For everything that is the owner's to decide it has to ask them.

use std::sync::Arc;

use evpkg_spec::{Cap, Grant, Manifest, host_label};
use evuios_api::{ApiError, ErrorCode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Caller, page_session, params};
use crate::bus::To;
use crate::core::Core;
use crate::prompts::{self, Wish};
use crate::{market, notices, shell, store};

type Reply = Result<Value, ApiError>;

pub fn can_be(m: &Manifest) -> bool {
    m.ui.as_ref().is_some_and(|u| u.home)
}

/// The app that EvuiOS opens with. `None`: its own page.
pub fn chosen(core: &Core) -> Option<Manifest> {
    let id = core.settings.read(|s| s.home.clone())?;
    core.apps.manifest(&id).filter(can_be)
}

/// For EvuiOS's own pages. While there is `trouble` the desk shows the page that can always be opened.
pub fn view(core: &Core) -> Option<Value> {
    chosen(core).map(|m| json!({"app_id": m.app_id, "name": m.name, "trouble": shell::why_not(core, &m.app_id).map(|(_, why, _)| why)}))
}

pub fn choose(core: &Core, app_id: Option<&str>) -> Result<(), String> {
    let m = match app_id {
        Some(id) => Some(core.apps.manifest(id).filter(can_be).ok_or("这个应用不能当首页")?),
        None => None,
    };
    core.settings.change(|s| s.home = app_id.map(Into::into)).map_err(|e| format!("保存失败：{e}"))?;
    core.audit(app_id.unwrap_or("evuios"), None, "system", if m.is_some() { "设为首页" } else { "换回自带首页" });
    // There would be nothing on it otherwise.
    if let Some(m) = m.filter(|m| m.declares(Cap::Apps) && core.grant(&m.app_id, Cap::Apps) != Grant::Always) {
        core.set_grant(&m.app_id, Cap::Apps, Grant::Always).map_err(|e| e.message)?;
    }
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(())
}

/// The app would like to be the home page.
pub async fn request(core: &Core, m: &Manifest, who: &Caller) -> Reply {
    if !can_be(m) {
        return Err(ApiError::new(ErrorCode::NotDeclared, "清单里没有写 ui.home: true，不能当首页"));
    }
    let is_it = || chosen(core).is_some_and(|h| h.app_id == m.app_id);
    if !is_it() {
        let mut lines = vec!["以后打开 EvuiOS 先看到它，从别的应用返回时也回到它。".to_owned()];
        if m.declares(Cap::Apps) {
            lines.push("它会知道你装了哪些应用，并且可以打开它们。".into());
        }
        lines.push("随时可以换回来：点屏幕最上面，再点“设置”，在“外观”里选。".into());
        let wish = Wish { title: format!("把“{}”设为首页？", m.name), lines, button: "设为首页", ..Wish::default() };
        if prompts::agree(core, m, None, wish, page_session(core, who)?.0).await? {
            choose(core, Some(&m.app_id)).map_err(|e| ApiError::new(ErrorCode::Internal, e))?;
        }
    }
    Ok(json!({"home": is_it()}))
}

/// Comes with EvuiOS, and can be removed like any other.
const STORE: &str = "evui.store";

/// Where the owner finds more apps: an app that is a store, or the one they could have for that.
pub fn shop(core: &Core) -> Option<Value> {
    let apps = core.apps.snapshot().apps;
    let is_one = |m: &&Manifest| m.ui.is_some() && m.declares(Cap::Install) && core.grant(&m.app_id, Cap::Install) != Grant::Deny;
    if let Some(m) = apps.get(STORE).into_iter().chain(apps.values()).map(|a| a.manifest()).find(is_one) {
        return Some(json!({"app_id": m.app_id, "name": m.name}));
    }
    let o = core.sources.offers_of(STORE).into_iter().find(|o| o.official)?;
    Some(json!({"app_id": STORE, "name": o.entry.manifest.name, "source_url": o.source_url}))
}

// ---------------------------------------------------------------- what is installed

/// Where a page gets the pictures of apps. Not from its own address: a browser has only six connections
/// at a time for each, and there may be hundreds.
pub fn icons(core: &Core, who: &Caller) -> impl Fn(&str, &str) -> Option<String> {
    let port = core.port();
    let page = page_session(core, who).ok().map(|(token, s)| {
        let from = if s.own_origin { format!("http://icon.{}.localhost:{port}", host_label(&s.app_id)) } else { String::new() };
        (from, token.to_owned())
    });
    move |app_id, version| page.as_ref().map(|(from, token)| format!("{from}/api/v2/icon/{app_id}?s={token}&v={version}"))
}

/// What the others are allowed, what they have saved and how much of it is not told.
pub fn list(core: &Core, icon: impl Fn(&str, &str) -> Option<String>) -> Value {
    let playing = core.sessions.playing();
    let app = |a: &evuios_apps::InstalledApp| {
        let m = a.manifest();
        let tags = m
            .appearance
            .as_ref()
            .map_or_else(|| if m.theme.is_some() { vec!["theme"] } else { vec![] }, |ap| ap.tags(m.theme.is_some()));
        let mut v = json!({"app_id": m.app_id, "name": m.name, "version": m.version, "summary": m.summary, "category": m.category, "icon": icon(&m.app_id, &m.version),
            "has_ui": m.ui.is_some(), "theme_only": m.is_theme_only(),
            "update": core.sources.update_for(a).map(|o| o.entry.manifest.version),
            "playing": playing.contains(&m.app_id), "removable": store::why_it_stays(core, &m.app_id).is_none()});
        if !tags.is_empty() {
            v["appearance_tags"] = json!(tags);
        }
        v
    };
    let apps: Vec<Value> = core
        .apps
        .snapshot()
        .apps
        .values()
        .filter(|a| !core.preinstalled.is_in_settings(&a.manifest().app_id) && !core.is_app_hidden(&a.manifest().app_id))
        .map(app)
        .collect();
    json!({"apps": apps, "shortcuts": crate::system::shortcuts(core)})
}

#[derive(Deserialize)]
struct Which {
    app_id: String,
    #[serde(default)]
    shortcut: Option<String>,
}

/// The desk around this page does it, as if the owner had tapped it on the home page. Nothing comes up
/// by itself while they are looking at something else.
fn on_desk(core: &Core, who: &Caller, mut what: Value) -> Reply {
    let (token, _) = page_session(core, who)?;
    let page = core.sessions.shell_of(token).filter(|_| core.sessions.in_use(token));
    what["page"] = json!(page.ok_or_else(|| ApiError::new(ErrorCode::NoDisplay, "你的页面现在没有显示在屏幕上"))?);
    core.bus.send(To::System, "desk.open", what);
    Ok(json!({}))
}

fn there(core: &Core, app_id: &str) -> Result<Manifest, ApiError> {
    core.apps.manifest(app_id).ok_or_else(|| ApiError::invalid("没有安装这个应用"))
}

pub fn open(core: &Core, who: &Caller, p: Value) -> Reply {
    let Which { app_id, shortcut } = params(p)?;
    let m = there(core, &app_id)?;
    let Some(id) = shortcut else {
        return on_desk(core, who, json!({"path": if m.ui.is_some() { format!("/open/{app_id}") } else { settings_of(&app_id) }}));
    };
    if !core.settings.read(|s| s.shortcuts.get(&app_id).is_some_and(|l| l.iter().any(|s| s.id == id))) {
        return Err(ApiError::invalid("这个图标已经被删除"));
    }
    on_desk(core, who, json!({"shortcut": {"app_id": app_id, "id": id}}))
}

fn settings_of(app_id: &str) -> String {
    format!("/settings#app/{app_id}")
}

pub fn settings(core: &Core, who: &Caller, p: Value) -> Reply {
    let path = match p["app_id"].as_str() {
        Some(id) => settings_of(&there(core, id)?.app_id),
        None => "/settings".into(),
    };
    on_desk(core, who, json!({"path": path}))
}

pub async fn uninstall(core: &Arc<Core>, m: &Manifest, who: &Caller, p: Value) -> Reply {
    let id = params::<Which>(p)?.app_id;
    let name = there(core, &id)?.name;
    if let Some(why) = store::why_it_stays(core, &id) {
        return Err(ApiError::new(ErrorCode::NotSupported, why));
    }
    let lines = vec!["它的数据保留 30 天，这期间装回来还在。想连数据一起删掉，请到设置里卸载。".into()];
    let wish = Wish { title: format!("卸载“{name}”？"), lines, button: "卸载", is_loss: true, ..Wish::default() };
    let agreed = prompts::agree(core, m, Some(Cap::Apps), wish, page_session(core, who)?.0).await?;
    if agreed {
        let left = store::uninstall(core, &id, false).await.map_err(|e| ApiError::new(ErrorCode::NotSupported, e))?;
        if let Some(why) = left {
            notices::show(core, "evuios", &format!("left-{id}"), &format!("“{name}”已经卸载。{why}"), "warning");
        }
    }
    Ok(json!({"uninstalled": agreed}))
}

// ---------------------------------------------------------------- whoever has been told

/// Sent when an app begins or ends to be heard, see `keep_told`.
const HEARD: &str = "playing.changed";

pub fn heard(core: &Core, change: impl FnOnce()) {
    let before = core.sessions.playing();
    change();
    if core.sessions.playing() != before {
        core.bus.send(To::System, HEARD, json!({}));
    }
}

/// Tells the apps that may know whenever something they have been told is not the same any more, and the
/// owner when they have something that nobody should use.
pub async fn keep_told(core: Arc<Core>) {
    let mut bus = core.bus.listen();
    let look = || (list(&core, |_, _| None), market::mark(&core));
    let mut before = look();
    market::warn(&core);
    loop {
        if bus.recv().await.is_ok_and(|e| e.to != To::System || !["state.changed", HEARD].contains(&e.name)) {
            continue;
        }
        market::warn(&core);
        let now = look();
        if now.0 != before.0 {
            core.bus.send(To::Readers("apps.list"), "apps.changed", json!({}));
        }
        if now.1 != before.1 {
            core.bus.send(To::Readers("store.list"), "store.changed", json!({}));
        }
        before = now;
    }
}
