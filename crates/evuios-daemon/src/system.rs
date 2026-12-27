//! What the owner can do in the store and the settings. Only EvuiOS's own pages hold the key for it.

use std::sync::Arc;
use std::time::Instant;

use evpkg_spec::{Cap, DrivingRule, Grant};
use evuios_api::{ApiError, ErrorCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::bus::To;
use crate::clock::rfc3339;
use crate::core::Core;
use crate::events::car_view;
use crate::partners::{self, Right};
use crate::privacy::{self, Way};
use crate::{api, asks, automation, backup, car_system, dashcam, devices, home, market, module, native, places, power, qr_pocket, shell, store, themes, updates, usage, wants};

/// Switches of the car itself that EvuiOS can set through the toolbox helper.
/// The state is saved only after the car has really been changed.
async fn set_extra(core: &Arc<Core>, key: &str, on: bool) -> Result<String, String> {
    let (system, k) = (core.cfg.system_root.clone(), key.to_owned());
    let (done, message) = blocking(move || car_system::apply_oem_enhancement_action(&system, &k, on)).await?;
    if !done {
        return Err(message);
    }
    if key != "clean_ota_cache" {
        core.settings.change(|s| if on { s.oem_extras.insert(key.into()) } else { s.oem_extras.remove(key) }).map_err(|e| format!("没有保存：{e}"))?;
    }
    Ok(message)
}

/// One switch for the owner. The plugin in the car's screen does it or, where that is not there, the
/// toolbox. Off: whoever has set it.
async fn hold_updates(core: &Arc<Core>, on: bool) -> Result<(), String> {
    if !on {
        core.vehicle.release_all();
    }
    if on && core.unavailable("system.ota_block").is_none() {
        api::hold_updates(core, "evuios").await.map_err(|e| e.message)?;
    } else if on || core.settings.read(|s| s.oem_extras.contains(HOLD_UPDATES)) {
        set_extra(core, HOLD_UPDATES, on).await?;
    }
    changed(core);
    Ok(())
}

fn updates_held(core: &Core) -> Value {
    let by = core.vehicle.changed_by(api::OTA_KEY);
    let on = by.is_some() || core.settings.read(|s| s.oem_extras.contains(HOLD_UPDATES));
    let possible = core.unavailable("system.ota_block").is_none() || car_system::has_toolbox(&core.cfg.system_root);
    json!({"on": on, "possible": possible, "by": by.filter(|a| a != "evuios").map(|a| core.app_name(&a))})
}

async fn restore_car(core: &Arc<Core>) -> Result<(), String> {
    core.end_keep_awake();
    core.vehicle.release_all();
    let mut failed = Vec::new();
    for key in core.settings.read(|s| s.oem_extras.clone()) {
        if let Err(e) = set_extra(core, &key, false).await {
            let title = EXTRAS.iter().find(|(k, ..)| *k == key).map_or(key.as_str(), |(_, t, _)| t);
            failed.push(format!("{title}：{e}"));
        }
    }
    changed(core);
    if failed.is_empty() { Ok(()) } else { Err(format!("有 {} 项没有恢复。{}", failed.len(), failed.join("；"))) }
}

const HOLD_UPDATES: &str = "ota_guard";
const EXTRAS: &[(&str, &str, &str)] = &[
    ("prevent_service_persist", "重启后退出工程模式", "避免车机重启后自动回到工程或服务模式。"),
    ("clean_ota_cache", "清理系统升级缓存", "删除已下载但没有安装的升级包，不影响以后升级。"),
    // Not only the toolbox can do this one, so it is not in the list of the others.
    (HOLD_UPDATES, "暂缓系统升级", ""),
];

fn get<T: DeserializeOwned>(p: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(p[key].clone()).map_err(|_| format!("参数 {key} 有误"))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|_| "内部错误".to_owned())
}

fn changed(core: &Core) {
    core.bus.send(To::System, "state.changed", json!({}));
}

/// In a window of its own if there is a browser for that; otherwise the caller goes to `url` itself.
pub async fn open_shortcut(core: &Arc<Core>, app_id: &str, id: &str) -> Result<Value, ApiError> {
    let s = core.settings.read(|x| x.shortcuts.get(app_id).and_then(|l| l.iter().find(|s| s.id == id)).cloned());
    let s = s.ok_or_else(|| ApiError::invalid("这个图标已经被删除"))?;
    if s.driving == DrivingRule::ParkOnly && core.vehicle.snapshot().is_driving() {
        return Err(ErrorCode::NotParked.into());
    }
    let opened = api::open_window(core, app_id, &s.url, s.driving).await?;
    Ok(json!({"opened": opened, "mode": if opened { "window" } else { "same_page" }, "url": s.url}))
}

pub fn shortcuts(core: &Core) -> Vec<Value> {
    let all = core.settings.read(|s| s.shortcuts.clone());
    all.iter().flat_map(|(app, list)| list.iter().map(move |s| json!({"app_id": app, "id": s.id, "title": s.title, "color": s.color}))).collect()
}

fn app_card(core: &Core, a: &evuios_apps::InstalledApp) -> Value {
    let m = a.manifest();
    let update = core.sources.update_for(a).map(|o| json!({"version": o.entry.manifest.version, "source_url": o.source_url}));
    json!({
        "app_id": m.app_id, "name": m.name, "version": m.version, "summary": m.summary, "category": m.category, "official": a.official,
        "unsigned": a.unsigned(), "high": m.declares(Cap::Root), "publisher": core.publisher_label(&m.app_id), "has_ui": m.ui.is_some(),
        "theme": m.theme.is_some(), "background": m.works_behind(), "driving": m.driving(), "update": update,
        "previous": a.previous.as_ref().map(|p| &p.manifest.version),
        "missing": m.platform.features.iter().filter(|f| core.unavailable(f).is_some()).collect::<Vec<_>>(),
        "home": home::can_be(m), "withdrawn": market::withdrawn(core, a), "removable": store::why_it_stays(core, &m.app_id).is_none(),
        "in_settings": core.preinstalled.is_in_settings(&m.app_id),
    })
}

fn overview(core: &Core, in_car: bool) -> Value {
    let (developer, maintenance) = core.settings.read(|s| (s.developer_mode, s.maintenance));
    let keep = core.awake.get();
    let (phone, suspended) = {
        let r = core.runtime.lock().unwrap();
        (r.phone_offer.clone(), r.suspended)
    };
    let mut damaged = Vec::new();
    for (bad, what) in [
        (core.settings.damaged, "设置"),
        (core.grants.damaged, "权限记录"),
        (core.privacy_cfg.damaged, "隐私密码"),
        (core.vehicle.ledger_damaged(), "车辆设置的恢复记录"),
    ] {
        if bad {
            damaged.push(what);
        }
    }
    json!({
        "version": env!("CARGO_PKG_VERSION"), "in_car": in_car, "developer_mode": developer, "maintenance": maintenance,
        "safe_mode": *core.safe_mode.lock().unwrap(), "suspended": suspended, "damaged": damaged,
        "features": core.features(), "car": car_view(core),
        "apps": core.apps.snapshot().apps.values().map(|a| app_card(core, a)).collect::<Vec<_>>(),
        "keep_awake": keep.map(|k| json!({"until": rfc3339(k.until), "app_id": k.app_id, "app_name": core.app_name(&k.app_id)})),
        "battery_known": power::battery(core).is_some(),
        "updates_held": updates_held(core),
        "phone_offer": phone, "notices": core.notices.list(), "wants": wants::view(core), "shortcuts": shortcuts(core),
        "window": core.windows.active(), "installs": store::waiting(core), "home": home::view(core), "shop": home::shop(core),
    })
}

fn sources(core: &Core) -> Value {
    let list = core.sources.list().into_iter().map(|s| {
        json!({"url": s.url, "name": s.name, "official": s.official, "key": &s.pubkey[..s.pubkey.len().min(16)], "count": s.packages.len(),
               "generated_at": s.generated_at, "synced_at": s.synced_at, "error": s.error, "unreadable": s.unreadable})
    });
    json!({"sources": list.collect::<Vec<_>>()})
}

fn detail(core: &Core, app_id: &str) -> Result<Value, String> {
    let a = core.apps.get(app_id).ok_or("应用没有安装")?;
    let m = a.manifest();
    let permissions: Vec<Value> = m
        .caps()
        .into_iter()
        .map(|c| {
            let choices = [&[Grant::Ask], c.choices()].concat();
            json!({"cap": c, "title": c.title_zh(), "description": c.description_zh(), "level": c.level(), "reason": m.reason_for(c),
                   "grant": core.grant(app_id, c), "choices": choices})
        })
        .collect();
    let mut v = app_card(core, &a);
    let (values, background_on) = core.settings.read(|s| (s.values_for(m), !s.background_off.contains(app_id)));
    // The program's own report may contain passwords and stays with the app's page.
    let native = m.native.is_some().then(|| core.native.view(core, app_id));
    let native = native.map(|n| json!({"running": n["running"], "waiting": n["waiting"], "reason": n["reason"], "refused": native::is_refused(core, m)}));
    let more = json!({
        "description": m.store.description, "changelog": m.store.changelog, "installed_at": a.installed_at, "source": a.source, "publisher_key": a.publisher,
        "is_home": home::chosen(core).is_some_and(|h| h.app_id == app_id),
        "accepts": m.accepts.iter().map(|x| {
            let mut kinds: Vec<&str> = x.types.iter().map(|t| evpkg_spec::share::kind_zh(t)).collect();
            kinds.dedup();
            json!({"title": x.title, "kinds": kinds})
        }).collect::<Vec<_>>(),
        "provides": crate::provided::owner_view(core, m), "partners": partners::owner_view(core, m),
        "permissions": permissions, "domains": m.network.domains, "devices": devices::owner_view(core, m), "settings": m.settings, "values": values, "rules": automation::list(core, m),
        "runs": core.automations.history(app_id), "background_on": background_on, "while_off": m.works_while_off(), "data_bytes": usage::data_size(core, app_id), "saving": core.files.view(app_id),
        "program_bytes": usage::program_size(core, app_id), "memory_bytes": usage::memory_size(core, app_id),
        "plugin": m.plugin.is_some().then(|| core.plugins.view(app_id)),
        "native": native,
        "module": m.module.is_some().then(|| {
            let mut v = module::view(core, app_id);
            v["refused"] = json!(core.grant(app_id, Cap::Root) == Grant::Deny);
            v
        }),
        // Whether it puts things back when it is removed, and as whom.
        "cleanup": m.cleanup.as_ref().map(|_| if matches!(core.grant(app_id, Cap::Root), Grant::Always | Grant::EveryTime) { "root" } else { "own" }),
    });
    for (k, x) in more.as_object().into_iter().flatten() {
        v[k] = x.clone();
    }
    Ok(v)
}

pub async fn call(core: &Arc<Core>, method: &str, p: Value, way: Way) -> Result<Value, String> {
    let in_car = way == Way::Screen;
    let ok = || Ok(json!({}));
    let app = || get::<String>(&p, "app_id");
    let only_in_car = |what: &str| if in_car { Ok(()) } else { Err(format!("{what}只能在车机屏幕上操作")) };
    let saved = |e: std::io::Error| format!("保存失败：{e}");
    match method {
        "platform.view" => Ok(updates::view(core)),
        "platform.update" => {
            only_in_car("升级")?;
            updates::install(core).await?;
            ok()
        }
        "platform.roll_back" => {
            only_in_car("退回")?;
            updates::roll_back(core)?;
            ok()
        }
        "overview" => Ok(overview(core, in_car)),
        "backup.view" => Ok(backup::view(core)),
        "backup.make" => {
            only_in_car("备份")?;
            backup::make(core).await
        }
        "backup.receive" => {
            only_in_car("恢复")?;
            backup::receive(core)
        }
        "backup.cancel" => {
            backup::cancel(core);
            ok()
        }
        "backup.restore" => {
            only_in_car("恢复")?;
            backup::restore(core, &get::<String>(&p, "id")?).await
        }
        // Before the car is sold. First the car itself, then everything of the owner.
        "backup.erase" => {
            only_in_car("清空")?;
            if core.vehicle.snapshot().connected && !core.vehicle.is_parked() {
                return Err("请先挂入 P 挡并停稳".into());
            }
            backup::can_erase()?;
            restore_car(core).await?;
            // What an app has changed by itself nobody else can undo.
            let left = if p["anyway"] == true { Vec::new() } else { store::clean_up_all(core, true, true).await };
            if left.is_empty() {
                backup::erase(core)?;
            }
            Ok(json!({"left": left.iter().map(|(name, why)| json!({"name": name, "why": why})).collect::<Vec<_>>()}))
        }
        "store.sources" => Ok(sources(core)),
        "store.add_source" => {
            let url: String = get(&p, "url")?;
            let s = store::sync(core, url.trim()).await?;
            changed(core);
            Ok(json!({"name": s.name, "count": s.packages.len(), "key": &s.pubkey[..s.pubkey.len().min(16)]}))
        }
        "store.remove_source" => {
            core.sources.remove(&get::<String>(&p, "url")?).map_err(saved)?;
            crate::car_table::refresh(core);
            changed(core);
            ok()
        }
        "store.sync" => {
            store::sync_all(core).await;
            Ok(sources(core))
        }
        "store.prepare" => {
            let o = store::find_offer(core, &app()?, &get::<String>(&p, "source_url")?).ok_or("软件源里已经没有这个应用，请刷新")?;
            let p = store::fetch_offer(core, &o, None).await.map_err(|e| e.message)?;
            if store::needs_review(&p) {
                return Ok(store::hold(core, p, None, false));
            }
            // Whether or not anybody is still looking at the page that has asked for it.
            let mut v = store::review(core, "", &p, None);
            store::commit(core, p, None).await?;
            v["installed"] = json!(true);
            Ok(v)
        }
        "store.stop" => {
            store::stop_fetching(core, &app()?, None);
            ok()
        }
        "store.install" => Ok(json!({"app_id": store::commit_held(core, &get::<String>(&p, "id")?).await?})),
        "store.cancel" => {
            let id: String = get(&p, "id")?;
            store::let_go(core, |i, _| i == id);
            ok()
        }

        "app.detail" => {
            let (c, id) = (core.clone(), app()?);
            blocking(move || detail(&c, &id)).await?
        }
        // It goes on without the page, and perhaps over the owner's phone.
        "app.saving" => Ok(json!({"saving": core.files.view(&app()?)})),
        "app.stop_saving" => Ok(json!({"stopped": core.files.stop(&app()?, p["path"].as_str()).await})),
        "usage.view" => {
            let c = core.clone();
            blocking(move || usage::view(&c)).await
        }
        "app.uninstall" => {
            let left = store::uninstall(core, &app()?, p["delete_data"] == true).await?;
            Ok(json!({"left": left}))
        }
        "app.roll_back" => {
            store::roll_back(core, &app()?).await?;
            ok()
        }
        "app.set_grant" => {
            let (id, cap, grant) = (app()?, get::<Cap>(&p, "cap")?, get::<Grant>(&p, "grant")?);
            if matches!(cap, Cap::Root | Cap::BodySentry) && grant != Grant::Deny {
                only_in_car("允许最高权限或控制哨兵")?;
            }
            core.set_grant(&id, cap, grant).map_err(|e| e.message)?;
            if grant == Grant::WhileUsing {
                core.wants.only_while_using(core, &id, cap);
            }
            ok()
        }
        "app.set_partner" => {
            core.set_right(&app()?, &Right::App(get::<String>(&p, "other")?), get::<Grant>(&p, "grant")?).map_err(|e| e.message)?;
            ok()
        }
        "app.find_devices" => devices::found_by_owner(core, &app()?, &get::<String>(&p, "id")?).await.map_err(|e| e.message),
        "app.link_device" => {
            let agreed: Vec<String> = serde_json::from_value(p["agreed"].clone()).unwrap_or_default();
            devices::link_by_owner(core, &app()?, &get::<String>(&p, "id")?, &get::<String>(&p, "address")?, &agreed).await.map_err(|e| e.message)
        }
        "app.unlink_device" => {
            devices::unlink(core, &app()?, &get::<String>(&p, "id")?).map_err(|e| e.message)?;
            ok()
        }
        "app.set_setting" => {
            let (id, key, value) = (app()?, get::<String>(&p, "key")?, p["value"].clone());
            let m = core.apps.manifest(&id).ok_or("应用没有安装")?;
            if !m.settings.iter().any(|s| s.key() == key && s.accepts(&value)) {
                return Err("这个设置项不接受这样的值".into());
            }
            core.settings.change(|s| s.app_settings.entry(id.clone()).or_default().insert(key, value)).map_err(saved)?;
            let all = core.settings.read(|s| s.values_for(&m));
            core.bus.send(To::App(id), "settings.changed", json!(all));
            ok()
        }
        "place.list" => Ok(places::owner_view(core)),
        "place.save_here" => {
            places::save_here(core, p["id"].as_str(), p["name"].as_str().unwrap_or_default()).await?;
            ok()
        }
        "place.set_radius" => {
            places::set_radius(core, &get::<String>(&p, "id")?, get(&p, "radius_m")?)?;
            ok()
        }
        "place.remove" => {
            places::remove(core, &get::<String>(&p, "id")?)?;
            ok()
        }
        "app.set_rule" => {
            let m = core.apps.manifest(&app()?).ok_or("应用没有安装")?;
            automation::switch_by_owner(core, &m, &get::<String>(&p, "id")?, get(&p, "on")?).await.map_err(|e| e.message)?;
            ok()
        }
        "app.set_background" => {
            let (id, on) = (app()?, get::<bool>(&p, "on")?);
            core.settings.change(|s| if on { s.background_off.remove(&id) } else { s.background_off.insert(id.clone()) }).map_err(saved)?;
            start_anew(core, &id).await;
            ok()
        }
        "app.logs" => Ok(json!({"lines": core.logs.after(&app()?, p["after"].as_u64().unwrap_or(0))})),

        "prompt.answer" => {
            let id: String = get(&p, "id")?;
            if !core.prompts.is_for_anywhere(&id) {
                only_in_car("权限和危险动作")?;
            }
            let taken = core.prompts.answer(&id, &get::<String>(&p, "value")?, p["text"].as_str());
            Ok(json!({"taken": taken}))
        }
        // What apps needed in the background, asked on the page that the owner is looking at.
        "want.ask" => {
            only_in_car("权限")?;
            let (c, page, app_id) = (core.clone(), get::<String>(&p, "page")?, p["app_id"].as_str().map(str::to_owned));
            tokio::spawn(async move { wants::ask(&c, &page, app_id.as_deref(), app_id.is_some()).await });
            ok()
        }
        "shell.bind" => {
            let page = get::<String>(&p, "page")?;
            let bound = core.sessions.bind(&page, &get::<String>(&p, "session")?);
            if bound && in_car {
                wants::opened(core, &page);
            }
            Ok(json!({"bound": bound}))
        }
        "shell.open" => shell::put_on_desk(core, &get::<String>(&p, "page")?, &app()?, in_car),
        "shell.close" => {
            let page = get::<String>(&p, "page")?;
            home::heard(core, || core.sessions.close_page(&page));
            ok()
        }
        "shell.visible" => {
            let (page, visible) = (get::<String>(&p, "page")?, get(&p, "visible")?);
            home::heard(core, || core.sessions.set_visible(&page, visible, p["playing"] == true));
            ok()
        }
        "home.set" => {
            home::choose(core, p["app_id"].as_str())?;
            ok()
        }
        "clock.set" => {
            only_in_car("时区")?;
            core.clock.set(serde_json::from_value(p).map_err(|_| "时区有误")?)?;
            ok()
        }
        "share.cancel" => {
            asks::cancel(core, &get::<String>(&p, "ask")?);
            ok()
        }
        "notice.clear" => {
            core.notices.clear(core, &app()?, &get::<String>(&p, "id")?);
            ok()
        }
        "audit.list" => {
            let title = |c: Option<Cap>| c.map(|c| c.title_zh());
            let list: Vec<Value> = core
                .audit_log()
                .list()
                .into_iter()
                .map(|e| json!({"at": e.at, "app_name": e.app_name, "cap": title(e.cap), "decision": e.decision, "detail": e.detail, "times": e.times}))
                .collect();
            Ok(json!({"entries": list}))
        }
        "audit.clear" => {
            only_in_car("清空记录")?;
            core.audit_log().clear();
            ok()
        }

        "theme.list" => {
            let (theme, follow) = core.settings.read(|s| (s.theme.clone(), s.theme_follows_day_night));
            Ok(json!({"themes": themes::list(core), "active": theme, "follow": follow}))
        }
        "theme.set" => {
            let id: String = get(&p, "theme_id")?;
            if !themes::list(core).iter().any(|t| t.theme_id == id) {
                return Err("主题没有安装".into());
            }
            core.settings.change(|s| s.theme = id).map_err(saved)?;
            core.theme_changed();
            ok()
        }
        "theme.follow" => {
            let on = get(&p, "on")?;
            core.settings.change(|s| s.theme_follows_day_night = on).map_err(saved)?;
            core.theme_changed();
            ok()
        }

        "mode.developer" => {
            only_in_car("开发者模式")?;
            let on = get(&p, "on")?;
            core.settings.change(|s| s.developer_mode = on).map_err(saved)?;
            core.audit("evuios", None, "system", if on { "打开了开发者模式" } else { "关闭了开发者模式" });
            changed(core);
            ok()
        }
        "mode.maintenance" => {
            let on = get(&p, "on")?;
            core.settings.change(|s| s.maintenance = on).map_err(saved)?;
            restart_background(core).await;
            ok()
        }
        "mode.leave_safe" => {
            *core.safe_mode.lock().unwrap() = None;
            let _ = core.settings.change(|s| (s.unfinished_starts, s.held_back) = (0, None));
            restart_background(core).await;
            ok()
        }

        "power.end_keep_awake" => {
            core.end_keep_awake();
            ok()
        }
        "power.keep_awake" => power::keep_awake(core, "evuios", &p["minutes"]).await.map_err(|e| e.message),
        "ota.hold" => {
            hold_updates(core, get(&p, "on")?).await?;
            ok()
        }
        "system.snapshot" => {
            let root = core.cfg.store_root.clone();
            let (s, usb) = blocking(move || (car_system::collect_system_snapshot(&root), dashcam::locate_teslacam_root().is_some())).await?;
            let on = core.settings.read(|s| s.oem_extras.clone());
            let extras: Vec<Value> = EXTRAS.iter().filter(|(k, ..)| *k != HOLD_UPDATES).map(|(k, t, d)| json!({"key": k, "title": t, "description": d, "on": on.contains(*k), "once": *k == "clean_ota_cache"})).collect();
            Ok(json!({"system": s, "dashcam_drive": usb, "extras": extras, "extras_available": car_system::has_toolbox(&core.cfg.system_root), "plugins_strict": core.plugins.strict()}))
        }
        "system.extra" => {
            let (key, on): (String, bool) = (get(&p, "key")?, get(&p, "on")?);
            if !EXTRAS.iter().any(|(k, ..)| *k == key) {
                return Err("没有这个选项".into());
            }
            Ok(json!({"message": set_extra(core, &key, on).await?}))
        }
        // Everything EvuiOS or an app has changed on the car, before a service visit or uninstalling.
        "system.restore_car" => {
            restore_car(core).await?;
            ok()
        }
        "system.hotspot" => {
            let on = get(&p, "on")?;
            match blocking(move || car_system::set_oem_hotspot(on)).await? {
                (true, message) => Ok(json!({"message": message})),
                (false, message) => Err(message),
            }
        }

        "phone.link" => {
            let url = format!("{}/phone/{}", qr_pocket::detect_pocket_base_url(core.port()), core.keys.pocket);
            Ok(json!({"url": url, "qr_svg": qr_pocket::render_qr_svg(&url, 3)}))
        }
        "phone.dismiss" => {
            core.runtime.lock().unwrap().phone_offer = None;
            changed(core);
            ok()
        }
        "window.open" => {
            only_in_car("打开网页窗口")?;
            let url: String = get(&p, "url")?;
            let opened = api::open_window(core, "evuios", &url, DrivingRule::Allowed).await.map_err(|e| e.message)?;
            Ok(json!({"opened": opened}))
        }
        "shortcut.open" => {
            only_in_car("打开网页窗口")?;
            open_shortcut(core, &get::<String>(&p, "app_id")?, &get::<String>(&p, "id")?).await.map_err(|e| e.message)
        }
        "window.close" => Ok(json!({"closed": core.windows.close()})),

        "privacy.view" => Ok(privacy::view(core)),
        "privacy.configure" => {
            let change = privacy::Change { passcode: get(&p, "new_passcode")?, policy: get(&p, "policy")?, remote: get(&p, "remote_access")?, remote_camera: get(&p, "remote_camera")? };
            let current = p["current_passcode"].as_str().unwrap_or_default().to_owned();
            let c = core.clone();
            blocking(move || privacy::configure(&c, way, &current, change)).await??;
            changed(core);
            ok()
        }
        "privacy.lock" => {
            core.privacy.lock().unwrap().lock_all();
            ok()
        }
        _ => {
            tracing::debug!(method, at = ?Instant::now(), "unknown system call");
            Err(format!("没有接口 {method}"))
        }
    }
}

/// Nothing but the store and the settings may run any more, until the owner says otherwise.
pub async fn hold_back(core: &Arc<Core>, why: &str) {
    *core.safe_mode.lock().unwrap() = Some(why.into());
    let _ = core.settings.change(|s| s.held_back = Some(why.into()));
    core.audit("evuios", None, "system", &format!("{why}，暂停了全部应用"));
    restart_background(core).await;
}

/// The parts of an app that need no page, as far as they may run now.
pub async fn start_anew(core: &Arc<Core>, app_id: &str) {
    store::halt(core, app_id).await;
    store::start_behind(core, app_id);
    changed(core);
}

/// After leaving or entering a mode in which apps may not run.
pub async fn restart_background(core: &Arc<Core>) {
    let mut each = tokio::task::JoinSet::new();
    for id in core.apps.ids() {
        let core = core.clone();
        each.spawn(async move {
            store::halt(&core, &id).await;
            store::activate(&core, &id);
        });
    }
    while each.join_next().await.is_some() {}
    changed(core);
}
