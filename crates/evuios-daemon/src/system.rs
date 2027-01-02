//! What the owner can do in the store and the settings. Only EvuiOS's own pages hold the key for it.

use std::sync::Arc;
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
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
use crate::{api, apviz_models, asks, automation, backup, car_skin, car_system, dashcam, devices, home, launcher, market, modes, module, native, ota, places, power, qr_pocket, shell, store, themes, updates, usage, wants};

fn bt_notify(core: &Arc<Core>) -> crate::bluetooth::NotifyFn {
    let core = Arc::clone(core);
    Arc::new(move || changed(&core))
}

/// Native car-side maintenance actions. Never falls back to PlaidBox's `tesla.toolbox`.
async fn set_extra(core: &Arc<Core>, key: &str, on: bool) -> Result<String, String> {
    match key {
        "clean_ota_cache" => {
            let res = ota::clean_now(core, "firmware").await?;
            Ok(res.message)
        }
        "prevent_service_persist" => {
            let status = car_system::service_persist_status(&core.cfg.system_root);
            if !status.available {
                if !on {
                    let _ = core.settings.change(|s| s.oem_extras.remove(key));
                    return Ok("已清除旧记录".into());
                }
                return Err(status.reason.unwrap_or_else(|| "这台车不支持这项设置".into()));
            }
            core.settings.change(|s| if on { s.oem_extras.insert(key.into()) } else { s.oem_extras.remove(key) }).map_err(|e| format!("没有保存：{e}"))?;
            Ok(if on { "重启后不会再回到工程模式" } else { "已恢复原厂设置" }.into())
        }
        _ => Err("没有这个选项".into()),
    }
}

fn ota_block_reason(reason: evuios_api::FeatureReason) -> &'static str {
    match reason {
        evuios_api::FeatureReason::SignalMissing => "这台车没有提供暂缓系统升级的信号",
        evuios_api::FeatureReason::PluginNotConnected => "现在连不上车机系统，暂不可用",
        evuios_api::FeatureReason::FirmwareUnsupported => "还没有适配这个车机系统",
        evuios_api::FeatureReason::PlatformTooOld => "需要更新 EvuiOS",
        evuios_api::FeatureReason::DisabledByOwner => "已被你关闭",
    }
}

/// Unified OTA block toggle backed by EvuiOS's 4-layer zero-rootfs OTA guard + vehicle signal.
async fn hold_updates(core: &Arc<Core>, on: bool) -> Result<(), String> {
    if on {
        let host_ok = ota::host_guard_supported(&core.cfg.system_root);
        if !host_ok && let Some(reason) = core.unavailable("system.ota_block") {
            return Err(ota_block_reason(reason).into());
        }
    }
    core.settings
        .change(|s| {
            s.ota_guard.block_firmware = on;
            if !on {
                s.oem_extras.remove(HOLD_UPDATES);
            }
        })
        .map_err(|e| format!("保存失败：{e}"))?;
    let st = ota::apply_all(core).await?;
    let msg = if on {
        if st.reboot_guard_active || st.block_cloud_reboot {
            "已开启系统 OTA 阻断与云端强启防护"
        } else {
            "已开启系统 OTA 阻断"
        }
    } else {
        "已恢复原车系统 OTA 更新"
    };
    core.audit("evuios", None, "system", msg);
    notify_car_popup(core, format!("✓ EvuiOS · {msg}"), if on { "#34d399" } else { "#60a5fa" });
    Ok(())
}

fn updates_held(core: &Core) -> Value {
    let by = core.vehicle.changed_by(api::OTA_KEY);
    let guard_on = core.settings.read(|s| s.ota_guard.block_firmware);
    let on = guard_on || by.is_some();
    let unavailable = core.unavailable("system.ota_block");
    let host_ok = ota::host_guard_supported(&core.cfg.system_root);
    let possible = unavailable.is_none() || host_ok;
    let reason = (!possible).then(|| unavailable.map(ota_block_reason)).flatten();
    json!({"on": on, "possible": possible, "reason": reason, "by": by.filter(|a| a != "evuios").map(|a| core.app_name(&a))})
}

async fn restore_car(core: &Arc<Core>) -> Result<(), String> {
    core.end_keep_awake();
    ota::disable_all(core).await;
    let _ = modes::exit_all(core).await;
    core.vehicle.release_all();
    let c_skin = core.clone();
    let _ = blocking(move || car_skin::restore_all(&c_skin)).await;
    let _ = core.settings.change(|s| {
        s.oem_extras.clear();
        s.ssh_driving_override = false;
        s.service_geofence_bypass = false;
    });
    let sys_ssh = core.cfg.system_root.clone();
    let _ = blocking(move || car_system::set_ssh_driving_override(&sys_ssh, false)).await;
    core.audit("evuios", None, "system", "已恢复车辆原厂默认设置");
    core.statusbar.notify();
    core.theme_changed();
    changed(core);
    Ok(())
}

const HOLD_UPDATES: &str = "ota_guard";
const EXTRAS: &[(&str, &str, &str)] = &[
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
    let hidden = core.is_app_hidden(&m.app_id);
    let launcher_default = launcher::default_has_icon(core, &m.app_id);
    let launcher_icon = launcher::wants_icon(core, m);
    let custom_title = core.settings.read(|s| s.appearance.launcher_titles.get(&m.app_id).cloned());
    let has_custom_icon = car_skin::custom_drawer_icon_path(core, &m.app_id).is_file();
    let appearance_tags = m
        .appearance
        .as_ref()
        .map(|ap| ap.tags(m.theme.is_some()))
        .unwrap_or_else(|| if m.theme.is_some() { vec!["theme"] } else { Vec::new() });
    json!({
        "app_id": m.app_id, "name": m.name, "version": m.version, "summary": m.summary, "category": m.category, "official": a.official,
        "unsigned": a.unsigned(), "high": m.declares(Cap::Root), "publisher": core.publisher_label(&m.app_id), "has_ui": m.ui.is_some(),
        "theme": m.theme.is_some(), "appearance": m.appearance.is_some(), "appearance_tags": appearance_tags,
        "background": m.works_behind(), "driving": m.driving(), "update": update,
        "previous": a.previous.as_ref().map(|p| &p.manifest.version),
        "missing": m.platform.features.iter().filter(|f| core.unavailable(f).is_some()).collect::<Vec<_>>(),
        "home": home::can_be(m), "withdrawn": market::withdrawn(core, a), "removable": store::why_it_stays(core, &m.app_id).is_none(),
        "in_settings": core.preinstalled.is_in_settings(&m.app_id),
        "hidden": hidden,
        "launcher_icon": launcher_icon,
        "launcher_icon_default": launcher_default,
        "custom_title": custom_title,
        "has_custom_icon": has_custom_icon,
    })
}

fn resolve_theme_name(core: &Core, theme_id: &str) -> String {
    if theme_id.is_empty() || theme_id == "auto" {
        return if core.is_light() { "晨雾银".into() } else { "星夜炭".into() };
    }
    if let Some(b) = themes::builtin_style_specs().into_iter().find(|s| s.id == theme_id) {
        return b.name.into();
    }
    core.apps.manifest(theme_id).map(|m| m.name).unwrap_or_else(|| theme_id.to_owned())
}

fn resolve_asset_source_name(core: &Core, source: Option<&str>, default_label: &str, custom_label: &str) -> String {
    match source {
        None | Some("") => default_label.into(),
        Some("custom") => custom_label.into(),
        Some(raw) => {
            let pkg_id = raw.strip_prefix("package:").unwrap_or(raw);
            core.apps.manifest(pkg_id).map(|m| m.name).unwrap_or_else(|| pkg_id.to_owned())
        }
    }
}

fn appearance_overview(core: &Core) -> Value {
    let (theme_id, cfg, stealth, prev_label) = core.settings.read(|s| {
        (
            s.theme.clone(),
            s.appearance.clone(),
            s.statusbar.stealth_clean_mode,
            s.appearance_history
                .first()
                .map(|h| h.label.clone())
                .or_else(|| s.previous_appearance.as_ref().map(|p| p.label.clone())),
        )
    });
    let active_theme_name = resolve_theme_name(core, &theme_id);
    let active_wrap_name = resolve_asset_source_name(core, cfg.car_wrap_source.as_deref(), "原厂素漆", "自定义痛车");
    let active_chime_name = resolve_asset_source_name(core, cfg.lock_chime_source.as_deref(), "原厂锁车音", "自定义音效");
    let apviz_active = if stealth { None } else { apviz_models::active_summary(core) };
    let active_wrap_id = cfg.car_wrap_source.as_deref().unwrap_or("");
    const FEATURED_WRAP_ORDER: &[&str] = &[
        "evui.wrap-anime-cyber",
        "evui.wrap-cute-puppy",
        "evui.wrap-cute-capybara",
        "evui.wrap-anime-sakura",
        "evui.wrap-cute-kuromi",
        "evui.wrap-cute-pochacco",
        "evui.wrap-martini",
        "evui.wrap-carbon",
    ];
    let mut wrap_entries: Vec<(usize, Value)> = core
        .apps
        .snapshot()
        .apps
        .values()
        .filter_map(|a| {
            let m = a.manifest();
            let wrap_png = m.appearance.as_ref()?.car_wrap.as_ref()?.wrap_png.as_deref()?;
            let rank = if m.app_id == active_wrap_id {
                0
            } else if let Some(idx) = FEATURED_WRAP_ORDER.iter().position(|id| *id == m.app_id) {
                idx + 1
            } else {
                100
            };
            let short_name = m.name.split('·').next().unwrap_or(&m.name).trim();
            Some((
                rank,
                json!({
                    "app_id": m.app_id,
                    "name": short_name,
                    "full_name": m.name,
                    "thumb": format!("/appearance/pkg/{}/{wrap_png}", m.app_id),
                }),
            ))
        })
        .collect();
    wrap_entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1["app_id"].as_str().cmp(&b.1["app_id"].as_str())));
    let quick_wraps: Vec<Value> = wrap_entries.into_iter().take(5).map(|(_, v)| v).collect();

    json!({
        "is_light": core.is_light(),
        "active_theme_name": active_theme_name,
        "active_wrap_name": active_wrap_name,
        "active_chime_name": active_chime_name,
        "apviz_active": apviz_active,
        "quick_wraps": quick_wraps,
        "config": cfg,
        "stealth_clean_mode": stealth,
        "stealth": crate::statusbar::stealth_status_view(core),
        "can_undo": prev_label.is_some(),
        "undo_label": prev_label,
        "has_wallpaper": !stealth && car_skin::read_active_asset(core, "wallpaper").is_some(),
        "has_car_wrap": !stealth && car_skin::read_active_asset(core, "car_wrap").is_some(),
        "has_car_plate": !stealth && car_skin::read_active_asset(core, "car_plate").is_some(),
        "has_lock_chime": !stealth && car_skin::read_active_asset(core, "lock_chime").is_some(),
        "pending_phone": core.car_skin.pending_phone_view(),
        "skin_status": core.car_skin.status(),
    })
}

fn appearance_workshop_view(core: &Core) -> Value {
    let (theme, follow, cfg, stealth, prev_label, history, presets) = core.settings.read(|s| {
        (
            s.theme.clone(),
            s.theme_follows_day_night,
            s.appearance.clone(),
            s.statusbar.stealth_clean_mode,
            s.appearance_history
                .first()
                .map(|h| h.label.clone())
                .or_else(|| s.previous_appearance.as_ref().map(|p| p.label.clone())),
            if s.appearance_history.is_empty() {
                s.previous_appearance.iter().cloned().collect()
            } else {
                s.appearance_history.clone()
            },
            s.appearance_presets.clone(),
        )
    });
    let car = core.vehicle.snapshot();
    let day = car.is_fresh(Instant::now()) && car.day_mode == Some(true);
    let snap = core.apps.snapshot();
    let packages: Vec<Value> = snap
        .apps
        .values()
        .filter(|a| {
            let m = a.manifest();
            m.theme.is_some() || m.appearance.is_some()
        })
        .map(|a| {
            let m = a.manifest();
            let tags = m
                .appearance
                .as_ref()
                .map(|ap| ap.tags(m.theme.is_some()))
                .unwrap_or_else(|| if m.theme.is_some() { vec!["theme"] } else { Vec::new() });
            json!({
                "app_id": m.app_id,
                "name": m.name,
                "author": m.author,
                "version": m.version,
                "summary": m.summary,
                "official": a.official,
                "removable": store::why_it_stays(core, &m.app_id).is_none(),
                "has_theme": m.theme.is_some(),
                "tokens": m.theme,
                "tags": tags,
                "appearance": m.appearance,
                "screenshots": m.store.screenshots,
            })
        })
        .collect();
    let oem_variants = json!([
        {"id": "default", "source": Value::Null, "title": "原厂默认本车模型", "subtitle": "自动跟随本车出厂车系与配置", "silhouette": "sedan"},
        {"id": "performance_spoiler", "source": "oem:performance_spoiler", "title": "Performance 运动尾翼套件", "subtitle": "原厂碳纤维尾翼 · 红色刹车卡钳", "silhouette": "sedan_perf"},
        {"id": "model_3_highland_perf", "source": "oem:model_3_highland_perf", "title": "Model 3 焕新 Performance", "subtitle": "竞速前唇 · 20 寸曲速轮毂 · 尾翼", "silhouette": "sedan_perf"},
        {"id": "model_y_juniper_perf", "source": "oem:model_y_juniper_perf", "title": "Model Y 焕新贯穿灯版", "subtitle": "前后漫反射贯穿灯带 · SUV 宽体姿态", "silhouette": "suv"},
        {"id": "model_s_plaid", "source": "oem:model_s_plaid", "title": "Model S Plaid 旗舰宽体", "subtitle": "低趴宽体轿跑 · 21 寸蛛网轮毂", "silhouette": "plaid"},
        {"id": "model_x_plaid", "source": "oem:model_x_plaid", "title": "Model X Plaid 鹰翼门", "subtitle": "旗舰六座 SUV · 鹰翼后门轮廓", "silhouette": "suv_x"},
        {"id": "cybertruck", "source": "oem:cybertruck", "title": "Cybertruck 赛博不锈钢皮卡", "subtitle": "几何折面外骨骼 · 全地形装甲轮胎", "silhouette": "cybertruck"},
        {"id": "roadster", "source": "oem:roadster", "title": "Roadster 概念超跑", "subtitle": "双门气动流线车身 · 赛道尾流扩散器", "silhouette": "roadster"}
    ]);
    let safe_views: Vec<Value> = car_skin::SAFE_TWEAKABLE_VIEWS
        .iter()
        .map(|(view, title, desc)| {
            let hidden = cfg.ui_tweaks.get(*view).is_some_and(|t| t.hidden);
            json!({"view": view, "title": title, "description": desc, "hidden": hidden})
        })
        .collect();
    let modules: Vec<Value> = snap
        .apps
        .values()
        .filter(|a| a.manifest().module.is_some())
        .map(|a| {
            let m = a.manifest();
            let md = m.module.as_ref().unwrap();
            let mut v = module::view(core, &m.app_id);
            v["refused"] = json!(core.grant(&m.app_id, Cap::Root) == Grant::Deny);
            json!({
                "app_id": m.app_id,
                "name": m.name,
                "version": m.version,
                "summary": m.summary,
                "expect_sha256_count": md.expect_sha256.len(),
                "exclusive": md.exclusive,
                "guards_ui": md.guards_ui,
                "status": v,
            })
        })
        .collect();
    let drawer_apps: Vec<Value> = snap
        .apps
        .values()
        .filter(|a| a.manifest().ui.is_some() && !core.is_app_hidden(&a.manifest().app_id))
        .map(|a| {
            let m = a.manifest();
            json!({
                "app_id": m.app_id,
                "name": m.name,
                "custom_title": cfg.launcher_titles.get(&m.app_id),
                "has_custom_icon": car_skin::custom_drawer_icon_path(core, &m.app_id).is_file(),
                "launcher_icon": launcher::wants_icon(core, m),
            })
        })
        .collect();
    let mut best_offers: std::collections::BTreeMap<String, evuios_apps::Offer> = std::collections::BTreeMap::new();
    for o in core.sources.offers().into_iter().filter(|o| {
        let m = &o.entry.manifest;
        (m.theme.is_some() || m.appearance.is_some()) && !core.is_app_hidden(&m.app_id)
    }) {
        let id = o.entry.manifest.app_id.clone();
        let here = snap.apps.get(&id);
        let replace = match best_offers.get(&id) {
            None => true,
            Some(prev) => {
                let prev_upd = here.is_some_and(|a| prev.updates(a));
                let cur_upd = here.is_some_and(|a| o.updates(a));
                if cur_upd != prev_upd {
                    cur_upd
                } else {
                    evuios_apps::newer(&prev.entry.manifest.version, &o.entry.manifest.version)
                }
            }
        };
        if replace {
            best_offers.insert(id, o);
        }
    }
    let store_offers: Vec<Value> = best_offers
        .into_values()
        .map(|o| {
            let m = &o.entry.manifest;
            let here = snap.apps.get(&m.app_id);
            let tags = m
                .appearance
                .as_ref()
                .map(|ap| ap.tags(m.theme.is_some()))
                .unwrap_or_else(|| if m.theme.is_some() { vec!["theme"] } else { Vec::new() });
            json!({
                "app_id": m.app_id,
                "name": m.name,
                "author": m.publisher_name(),
                "version": m.version,
                "summary": m.summary,
                "description": m.store.description,
                "official": o.official,
                "source_url": o.source_url,
                "size": o.entry.size_bytes,
                "has_theme": m.theme.is_some(),
                "tokens": m.theme,
                "tags": tags,
                "appearance": m.appearance,
                "installed": here.map(|a| a.manifest().version.clone()),
                "update": here.is_some_and(|a| o.updates(a)),
                "removable": here.is_some_and(|_| store::why_it_stays(core, &m.app_id).is_none()),
            })
        })
        .collect();
    json!({
        "themes": themes::list(core),
        "active_theme": theme,
        "effective_theme": themes::effective_id(core),
        "follow": follow,
        "day_active": follow && day,
        "config": cfg,
        "stealth_clean_mode": stealth,
        "stealth": crate::statusbar::stealth_status_view(core),
        "can_undo": prev_label.is_some(),
        "undo_label": prev_label,
        "history": history,
        "presets": presets,
        "custom_uploads": car_skin::custom_uploads_present(core),
        "store_offers": store_offers,
        "usb_ready": car_skin::usb_ready(&core.cfg.system_root),
        "font_targets_count": car_skin::count_system_font_targets(&core.cfg.system_root),
        "statusbar": crate::statusbar::snapshot(core),
        "skin_status": core.car_skin.status(),
        "pending_phone": core.car_skin.pending_phone_view(),
        "active_assets": {
            "wallpaper": !stealth && car_skin::read_active_asset(core, "wallpaper").is_some(),
            "car_wrap": !stealth && car_skin::read_active_asset(core, "car_wrap").is_some(),
            "car_plate": !stealth && car_skin::read_active_asset(core, "car_plate").is_some(),
            "lock_chime": !stealth && car_skin::read_active_asset(core, "lock_chime").is_some(),
            "car_model": !stealth && car_skin::read_active_asset(core, "car_model").is_some(),
        },
        "packages": packages,
        "oem_variants": oem_variants,
        "safe_views": safe_views,
        "modules": modules,
        "drawer_apps": drawer_apps,
        "apviz": apviz_models::view(core),
        "stealth": crate::statusbar::stealth_status_view(core),
    })
}

fn overview(core: &Core, in_car: bool) -> Value {
    let (developer, maintenance, allow_critical_raw_write, show_hidden_apps) =
        core.settings.read(|s| (s.developer_mode, s.maintenance, s.allow_critical_raw_write, s.show_hidden_apps));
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
    let hotspot_installed = core.apps.get("evui.hotspot").is_some();
    let hotspot = car_system::read_evui_hotspot_state(&core.cfg.run_root, hotspot_installed);
    let priv_cfg = core.privacy_cfg.get();
    let privacy_summary = json!({
        "has_passcode": priv_cfg.has_passcode(),
        "remote_access_enabled": priv_cfg.remote_access_enabled,
        "remote_camera": priv_cfg.remote_camera,
        "policy": priv_cfg.policy,
    });
    let places_used = core
        .apps
        .snapshot()
        .apps
        .values()
        .any(|a| !core.is_app_hidden(&a.manifest().app_id) && a.manifest().declares(Cap::Places));
    let (sb_enabled, sb_hidden) = core.settings.read(|s| (s.statusbar.enabled, s.statusbar.hidden));
    json!({
        "version": env!("CARGO_PKG_VERSION"), "in_car": in_car, "developer_mode": developer, "maintenance": maintenance,
        "allow_critical_raw_write": allow_critical_raw_write, "show_hidden_apps": show_hidden_apps,
        "hidden_bundled": core.preinstalled.hidden_ids(), "places_used": places_used,
        "safe_mode": *core.safe_mode.lock().unwrap(), "suspended": suspended, "damaged": damaged,
        "features": core.features(), "car": car_view(core),
        "modes_summary": core.modes.active_summary(core),
        "hotspot": hotspot,
        "statusbar": {"enabled": sb_enabled, "hidden": sb_hidden},
        "privacy": privacy_summary,
        "apps": core.apps.snapshot().apps.values().map(|a| app_card(core, a)).collect::<Vec<_>>(),
        "keep_awake": keep.map(|k| json!({
            "until": (!power::is_continuous(&k)).then(|| rfc3339(k.until)),
            "continuous": power::is_continuous(&k),
            "app_id": k.app_id,
            "app_name": core.app_name(&k.app_id),
        })),
        "keep_awake_min_soc": power::min_soc(core),
        "battery_known": power::battery(core).is_some(),
        "updates_held": updates_held(core),
        "telemetry": crate::telemetry::view(core),
        "phone_offer": phone, "notices": core.notices.list(), "wants": wants::view(core), "shortcuts": shortcuts(core),
        "window": core.windows.active(), "installs": store::waiting(core), "home": home::view(core), "shop": home::shop(core),
        "appearance": appearance_overview(core),
    })
}

fn sources(core: &Core) -> Value {
    let list = core.sources.list().into_iter().map(|s| {
        json!({"url": s.url, "name": s.name, "official": s.official, "reviewed": store::is_catalog(core, &s), "key": &s.pubkey[..s.pubkey.len().min(16)], "count": s.packages.len(),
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
    let denied_signals = core.denied_signals_for(app_id);
    let sensitive_signals: Vec<Value> = evpkg_spec::sensitive_signals()
        .filter(|s| m.declares(s.cap()))
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title_zh,
                "category": s.category.title_zh(),
                "cap": s.cap().wire(),
                "denied": denied_signals.contains(s.id),
            })
        })
        .collect();
    let more = json!({
        "description": m.store.description, "changelog": m.store.changelog, "installed_at": a.installed_at, "source": a.source, "publisher_key": a.publisher,
        "is_home": home::chosen(core).is_some_and(|h| h.app_id == app_id),
        "accepts": m.accepts.iter().map(|x| {
            let mut kinds: Vec<&str> = x.types.iter().map(|t| evpkg_spec::share::kind_zh(t)).collect();
            kinds.dedup();
            json!({"title": x.title, "kinds": kinds})
        }).collect::<Vec<_>>(),
        "provides": crate::provided::owner_view(core, m), "partners": partners::owner_view(core, m),
        "permissions": permissions, "sensitive_signals": sensitive_signals, "domains": m.network.domains, "devices": devices::owner_view(core, m), "settings": m.settings, "values": values, "rules": automation::list(core, m),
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
    match method {
        "telemetry.view"
        | "telemetry.configure"
        | "telemetry.report"
        | "platform.view"
        | "platform.update"
        | "platform.roll_back"
        | "overview"
        | "backup.view"
        | "backup.make"
        | "backup.receive"
        | "backup.cancel"
        | "backup.restore"
        | "backup.erase"
        | "store.sources"
        | "store.add_source"
        | "store.remove_source"
        | "store.sync"
        | "store.prepare"
        | "store.stop"
        | "store.install"
        | "store.cancel"
        | "app.detail"
        | "app.saving"
        | "app.stop_saving"
        | "usage.view"
        | "app.uninstall"
        | "app.roll_back"
        | "app.set_grant"
        | "app.set_signal_denied"
        | "vehicle.catalog"
        | "raw.index"
        | "raw.read"
        | "raw.diff"
        | "raw.write"
        | "app.set_partner"
        | "app.find_devices"
        | "app.link_device"
        | "app.unlink_device"
        | "app.set_setting"
        | "place.list"
        | "place.save_here"
        | "place.set_radius"
        | "place.remove"
        | "app.set_rule"
        | "app.set_background"
        | "app.logs"
        | "app.logs.clear"
        | "app.restart"
        | "app.force_stop"
        | "app.data.clear"
        | "system.kill_all_apps"
        | "prompt.answer"
        | "want.ask"
        | "shell.bind"
        | "shell.open"
        | "shell.close"
        | "shell.visible"
        | "home.set"
        | "clock.set"
        | "share.cancel"
        | "notice.clear"
        | "audit.list"
        | "audit.clear" => Box::pin(call_core_and_apps(core, method, p, way)).await,

        "theme.list"
        | "theme.set"
        | "theme.follow"
        | "appearance.view"
        | "appearance.configure"
        | "appearance.apply_package"
        | "appearance.undo"
        | "appearance.commit_draft"
        | "appearance.restore_history"
        | "appearance.reset_scope"
        | "appearance.save_preset"
        | "appearance.apply_preset"
        | "appearance.delete_preset"
        | "appearance.reload_ui"
        | "appearance.reset_slot"
        | "appearance.set_car_paint"
        | "appearance.export_all_wraps"
        | "appearance.upload"
        | "appearance.usb_list"
        | "appearance.usb_import"
        | "appearance.diy_link"
        | "appearance.accept_phone"
        | "appearance.dismiss_phone"
        | "apviz.view"
        | "apviz.sync_repos"
        | "apviz.add_repo"
        | "apviz.remove_repo"
        | "apviz.apply_builtin"
        | "apviz.apply_remote"
        | "apviz.restore_stock"
        | "mode.developer"
        | "mode.critical_raw_write"
        | "mode.maintenance"
        | "mode.show_hidden_apps"
        | "modes.view"
        | "modes.set"
        | "modes.exit_all"
        | "launcher.set_icon"
        | "system.screenshot"
        | "mode.leave_safe"
        | "power.end_keep_awake"
        | "power.keep_awake"
        | "stealth.status"
        | "stealth.set_pin"
        | "stealth.enter"
        | "stealth.unlock"
        | "sentry.latest" => Box::pin(call_appearance_and_modes(core, method, p, way)).await,

        "ota.hold"
        | "ota.configure"
        | "ota.clean"
        | "system.snapshot"
        | "launcher.reconcile"
        | "system.extra"
        | "system.restore_car"
        | "hotspot.toggle"
        | "system.hotspot" => Box::pin(call_ota_and_snapshot(core, method, p, way)).await,

        "wifi.status"
        | "wifi.power"
        | "wifi.scan"
        | "wifi.connect"
        | "wifi.disconnect"
        | "wifi.forget"
        | "bluetooth.status"
        | "bluetooth.power"
        | "bluetooth.discoverable"
        | "bluetooth.scan"
        | "bluetooth.device"
        | "bluetooth.confirm_passkey"
        | "bluetooth.abort_pair"
        | "bluetooth.recover"
        | "bluetooth.switch_stack"
        | "resources.status"
        | "audio.control" => Box::pin(call_network_and_bt(core, method, p, way)).await,

        "system.rescue"
        | "system.ssh_override"
        | "system.geofence"
        | "system.car_popup"
        | "system.restart"
        | "phone.link"
        | "phone.dismiss"
        | "window.open"
        | "shortcut.open"
        | "window.close"
        | "privacy.view"
        | "privacy.configure"
        | "privacy.lock"
        | "statusbar.view"
        | "statusbar.configure"
        | "statusbar.action"
        | "statusbar.restart"
        | "statusbar.fullscreen" => Box::pin(call_ops_and_shell(core, method, p, way)).await,

        _ => {
            tracing::debug!(method, at = ?Instant::now(), "unknown system call");
            Err(format!("没有接口 {method}"))
        }
    }
}

async fn call_core_and_apps(core: &Arc<Core>, method: &str, p: Value, way: Way) -> Result<Value, String> {
    let in_car = way == Way::Screen;
    let ok = || Ok(json!({}));
    let app = || get::<String>(&p, "app_id");
    let only_in_car = |what: &str| if in_car { Ok(()) } else { Err(format!("{what}只能在车机屏幕上操作")) };
    let saved = |e: std::io::Error| format!("保存失败：{e}");
    match method {
        "telemetry.view" => Ok(crate::telemetry::view(core)),
        "telemetry.configure" => {
            core.settings
                .change(|s| {
                    if let Some(v) = p.get("auto_error_report").and_then(Value::as_bool) {
                        s.telemetry.auto_error_report = v;
                    }
                    if let Some(raw) = p.get("endpoint_override") {
                        s.telemetry.endpoint_override = raw
                            .as_str()
                            .map(str::trim)
                            .filter(|u| !u.is_empty())
                            .map(str::to_owned);
                    }
                })
                .map_err(|e| format!("保存诊断上报设置失败：{e}"))?;
            changed(core);
            Ok(crate::telemetry::view(core))
        }
        "telemetry.report" => {
            let source = p.get("source").and_then(Value::as_str).unwrap_or("manual");
            let app_id = p.get("app_id").and_then(Value::as_str);
            let message = p.get("message").and_then(Value::as_str).unwrap_or("车主手动一键上报诊断快照");
            crate::telemetry::send_report(core, source, app_id, message, true).await
        }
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
        "store.install" => {
            only_in_car("确认安装应用")?;
            Ok(json!({"app_id": store::commit_held(core, &get::<String>(&p, "id")?).await?}))
        }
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
            only_in_car("卸载应用")?;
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
        "app.set_signal_denied" => {
            let (id, signal_id, denied) = (app()?, get::<String>(&p, "signal")?, get::<bool>(&p, "denied")?);
            core.set_signal_denied(&id, &signal_id, denied).map_err(|e| e.message)?;
            ok()
        }
        "vehicle.catalog" => Ok(core.vehicle_catalog(true)),
        "raw.index" => api::raw_index(core, p).await.map_err(|e| e.message),
        "raw.read" => api::raw_read(core, p).await.map_err(|e| e.message),
        "raw.diff" => api::raw_diff(core, "evuios", p).await.map_err(|e| e.message),
        "raw.write" => {
            only_in_car("修改原始车况变量")?;
            let (name, value): (String, String) = (get(&p, "name")?, get(&p, "value")?);
            if !evpkg_spec::is_valid_raw_signal_name(&name) || value.len() > 256 || value.contains(['\0', '\n', '\r']) {
                return Err("信号名或目标值无效".into());
            }
            if !core.vehicle.is_parked() {
                return Err("请先挂入 P 挡并停稳".into());
            }
            if evpkg_spec::raw_signal_risk(&name) == evpkg_spec::RawSignalRisk::Critical {
                if !core.settings.read(|s| s.allow_critical_raw_write) {
                    return Err(format!("“{name}”属于高危行车或安全相关变量，请先在「设置 → 高级」开启“允许高危原始变量写入”后再试"));
                }
                if p["confirmed"] != true {
                    return Err("写入高危原始变量前必须经过二次确认".into());
                }
            }
            let out = api::raw_write(core, "evuios", &name, &value, None).await.map_err(|e| e.message)?;
            changed(core);
            Ok(out)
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
        "app.logs.clear" => {
            let id = app()?;
            core.logs.clear(&id);
            Ok(json!({"cleared": true}))
        }
        "app.restart" => {
            let id = app()?;
            let a = core.apps.get(&id).ok_or_else(|| "应用未安装".to_owned())?;
            let name = a.manifest().name.clone();
            store::halt_programs(core, &id).await;
            let _ = core.settings.change(|s| {
                s.background_off.remove(&id);
            });
            start_anew(core, &id).await;
            core.audit(&id, None, "apps", &format!("重启了“{name}”后台服务"));
            changed(core);
            Ok(json!({"message": format!("已重启“{name}”后台服务")}))
        }
        "app.force_stop" => {
            let id = app()?;
            let msg = force_stop_app(core, &id).await?;
            Ok(json!({"message": msg, "app_id": id}))
        }
        "system.kill_all_apps" => {
            let keep_remote = p["keep_remote"].as_bool().unwrap_or(true);
            kill_all_apps(core, keep_remote).await
        }
        "app.data.clear" => {
            let id = app()?;
            let a = core.apps.get(&id).ok_or_else(|| "应用未安装".to_owned())?;
            let name = a.manifest().name.clone();
            store::halt_programs(core, &id).await;
            let data_dir = core.cfg.store_root.join("data").join(&id);
            let freed_bytes = blocking(move || -> u64 {
                fn dir_bytes(p: &std::path::Path) -> u64 {
                    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
                    rd.flatten()
                        .map(|e| {
                            let path = e.path();
                            let Ok(m) = std::fs::symlink_metadata(&path) else { return 0 };
                            if m.file_type().is_symlink() {
                                0
                            } else if m.file_type().is_dir() {
                                dir_bytes(&path)
                            } else {
                                m.len()
                            }
                        })
                        .sum()
                }
                let bytes = dir_bytes(&data_dir);
                if data_dir.exists() {
                    let _ = std::fs::remove_dir_all(&data_dir);
                    let _ = std::fs::create_dir_all(&data_dir);
                }
                bytes
            })
            .await?;
            let _ = core.settings.change(|s| {
                s.app_settings.remove(&id);
            });
            core.logs.clear(&id);
            start_anew(core, &id).await;
            let mb = (freed_bytes as f64) / 1_048_576.0;
            let msg = format!("已清空“{name}”的应用数据（释放 {mb:.1} MB，安装包与权限已保留）");
            core.audit(&id, None, "apps", &msg);
            changed(core);
            Ok(json!({"freed_bytes": freed_bytes, "message": msg}))
        }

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
        "shell.open" => {
            let id = app()?;
            let wake_native = core.apps.get(&id).is_some_and(|a| a.manifest().native.is_some())
                && core.settings.read(|s| s.background_off.contains(&id));
            if wake_native {
                let _ = core.settings.change(|s| {
                    s.background_off.remove(&id);
                });
                start_anew(core, &id).await;
                changed(core);
            }
            shell::put_on_desk(core, &get::<String>(&p, "page")?, &id, in_car)
        }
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
            let list: Vec<Value> = core
                .audit_log()
                .list()
                .into_iter()
                .map(|e| {
                    let cap_level = e.cap.map(|c| match c.level() {
                        evpkg_spec::Level::Normal => "normal",
                        evpkg_spec::Level::Sensitive => "sensitive",
                        evpkg_spec::Level::Danger => "danger",
                    });
                    let is_privacy_or_danger_cap = e.cap.is_some_and(|c| {
                        c.level() == evpkg_spec::Level::Danger
                            || matches!(
                                c,
                                Cap::CameraLive
                                    | Cap::Dashcam
                                    | Cap::Location
                                    | Cap::Vin
                                    | Cap::VehicleRawRead
                            )
                    });
                    let is_critical_sys = e.detail.contains("远程查看")
                        || e.detail.contains("工厂模式")
                        || e.detail.contains("恢复车辆原厂");
                    let is_alert = matches!(e.decision.as_str(), "denied" | "cancelled" | "waiting" | "fuzzy")
                        || is_critical_sys
                        || (e.decision != "system" && is_privacy_or_danger_cap);
                    let kind = if is_alert {
                        "alert"
                    } else if e.decision == "system" {
                        "system"
                    } else {
                        "access"
                    };
                    json!({
                        "at": e.at,
                        "app_id": e.app_id,
                        "app_name": e.app_name,
                        "cap": e.cap.map(|c| c.title_zh()),
                        "cap_level": cap_level,
                        "decision": e.decision,
                        "kind": kind,
                        "detail": e.detail,
                        "times": e.times,
                    })
                })
                .collect();
            Ok(json!({"entries": list}))
        }
        "audit.clear" => {
            only_in_car("清空记录")?;
            core.audit_log().clear();
            ok()
        }
        _ => Err(format!("没有接口 {method}")),
    }
}

async fn call_appearance_and_modes(core: &Arc<Core>, method: &str, p: Value, way: Way) -> Result<Value, String> {
    let in_car = way == Way::Screen;
    let ok = || Ok(json!({}));
    let app = || get::<String>(&p, "app_id");
    let only_in_car = |what: &str| if in_car { Ok(()) } else { Err(format!("{what}只能在车机屏幕上操作")) };
    let saved = |e: std::io::Error| format!("保存失败：{e}");
    match method {
        "theme.list" => {
            let (theme, follow) = core.settings.read(|s| (s.theme.clone(), s.theme_follows_day_night));
            let car = core.vehicle.snapshot();
            let day = car.is_fresh(std::time::Instant::now()) && car.day_mode == Some(true);
            Ok(json!({"themes": themes::list(core), "active": theme, "effective": themes::effective_id(core), "follow": follow, "day_active": follow && day}))
        }
        "theme.set" => {
            let id: String = get(&p, "theme_id")?;
            if !themes::list(core).iter().any(|t| t.theme_id == id) {
                return Err("主题没有安装".into());
            }
            let cur = core.settings.read(|s| s.theme.clone());
            if cur != id {
                car_skin::snapshot_for_undo(core, "切换配色前");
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
        "appearance.view" => {
            let c = core.clone();
            blocking(move || appearance_workshop_view(&c)).await
        }
        "appearance.configure" => {
            let mut titles_changed = false;
            let mut theme_dirty = false;
            let mut skin_dirty = false;
            let mut bar_dirty = false;
            let style_keys = [
                "wallpaper_source",
                "accent_override",
                "radius_preset",
                "ui_font_scale",
                "ui_font_family",
                "ui_layout",
                "desktop_style",
                "grid_columns",
                "screensaver",
            ];
            if style_keys.iter().any(|k| p.get(*k).is_some()) {
                car_skin::snapshot_for_undo(core, "调整布局与样式前");
            }
            core.settings
                .change(|s| {
                    if let Some(stealth) = p["stealth_clean_mode"].as_bool() {
                        s.statusbar.stealth_clean_mode = stealth;
                        skin_dirty = true;
                        bar_dirty = true;
                        theme_dirty = true;
                    }
                    if let Some(ws) = p["wallpaper_source"].as_str() {
                        let ws = ws.trim();
                        let valid_ws = matches!(ws, "theme" | "custom")
                            || ws
                                .strip_prefix("package:")
                                .is_some_and(|id| evpkg_spec::is_valid_app_id(id) && core.apps.get(id).is_some());
                        if valid_ws {
                            s.appearance.wallpaper_source = ws.to_owned();
                            theme_dirty = true;
                        }
                    }
                    if let Some(dim) = p["dim_percent"].as_u64() {
                        s.appearance.dim_percent = (dim.min(90)) as u8;
                        theme_dirty = true;
                    }
                    if let Some(v) = p.get("accent_override") {
                        if v.is_null() || v.as_str() == Some("") {
                            s.appearance.accent_override = None;
                            theme_dirty = true;
                        } else if let Some(hex) = v.as_str()
                            && hex.len() == 7
                            && hex.starts_with('#')
                            && hex.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
                        {
                            s.appearance.accent_override = Some(hex.to_ascii_lowercase());
                            theme_dirty = true;
                        }
                    }
                    if let Some(op) = p["card_opacity_percent"].as_u64() {
                        s.appearance.card_opacity_percent = op.clamp(55, 100) as u8;
                        theme_dirty = true;
                    }
                    if let Some(rp) = p["radius_preset"].as_str()
                        && matches!(rp, "theme" | "sharp" | "tesla" | "pill")
                    {
                        s.appearance.radius_preset = rp.to_owned();
                        theme_dirty = true;
                    }
                    if let Some(fs) = p["ui_font_scale"].as_u64() {
                        s.appearance.ui_font_scale = match fs {
                            0..=95 => 92,
                            96..=106 => 100,
                            107..=118 => 112,
                            _ => 125,
                        };
                        theme_dirty = true;
                    }
                    if let Some(ff) = p["ui_font_family"].as_str() {
                        let valid_ff = matches!(ff, "system" | "rounded" | "serif" | "mono" | "custom")
                            || ff.strip_prefix("package:").is_some_and(|id| {
                                evpkg_spec::is_valid_app_id(id)
                                    && core
                                        .apps
                                        .manifest(id)
                                        .is_some_and(|m| m.appearance.as_ref().and_then(|a| a.font.as_ref()).is_some())
                            });
                        if valid_ff {
                            s.appearance.ui_font_family = ff.to_owned();
                            theme_dirty = true;
                        }
                    }
                    if let Some(ul) = p["ui_layout"].as_str()
                        && matches!(ul, "cockpit" | "zen" | "rail")
                    {
                        s.appearance.ui_layout = ul.to_owned();
                        theme_dirty = true;
                    }
                    if let Some(ds) = p["desktop_style"].as_str()
                        && matches!(ds, "live" | "wraps" | "dock")
                    {
                        s.appearance.desktop_style = ds.to_owned();
                        theme_dirty = true;
                    }
                    if let Some(cols) = p["grid_columns"].as_u64() {
                        s.appearance.grid_columns = cols.clamp(4, 6) as u8;
                        theme_dirty = true;
                    }
                    if let Some(arr) = p["dashboard_cards"].as_array() {
                        const VALID_CARDS: &[&str] = &["hotspot", "remote", "car", "tires", "sentry", "lv_system", "climate"];
                        let mut next = Vec::new();
                        for x in arr.iter().filter_map(Value::as_str) {
                            if VALID_CARDS.contains(&x) && !next.iter().any(|e| e == x) {
                                next.push(x.to_owned());
                            }
                        }
                        if (2..=6).contains(&next.len()) {
                            s.appearance.dashboard_cards = next;
                            theme_dirty = true;
                        }
                    }
                    if let Some(ss) = p.get("screensaver").and_then(Value::as_object) {
                        if let Some(en) = ss.get("enabled").and_then(Value::as_bool) {
                            s.appearance.screensaver.enabled = en;
                        }
                        if let Some(st) = ss.get("style").and_then(Value::as_str)
                            && matches!(st, "minimal_clock" | "energy_gauge" | "car_stage")
                        {
                            s.appearance.screensaver.style = st.to_owned();
                        }
                        if let Some(mins) = ss.get("auto_idle_minutes").and_then(Value::as_u64) {
                            s.appearance.screensaver.auto_idle_minutes = mins.min(60) as u8;
                        }
                        if let Some(chg) = ss.get("auto_when_charging").and_then(Value::as_bool) {
                            s.appearance.screensaver.auto_when_charging = chg;
                        }
                        theme_dirty = true;
                    }
                    if let Some(pol) = p["reload_policy"].as_str()
                        && matches!(pol, "confirm_immediate" | "defer_until_sleep")
                    {
                        s.appearance.reload_policy = pol.to_owned();
                    }
                    if let Some(paint) = p["preview_paint_hex"].as_str()
                        && paint.len() == 7
                        && paint.starts_with('#')
                        && paint.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
                    {
                        s.appearance.preview_paint_hex = paint.to_ascii_lowercase();
                    }
                    if let Some(fin) = p["preview_paint_finish"].as_str()
                        && matches!(fin, "gloss" | "metallic" | "matte")
                    {
                        s.appearance.preview_paint_finish = fin.to_owned();
                    }
                    if let Some(body) = p["preview_car_body"].as_str()
                        && matches!(body, "model_y" | "model_3")
                    {
                        s.appearance.preview_car_body = body.to_owned();
                    }
                    if let Some(wh) = p["preview_wheel_style"].as_str()
                        && matches!(wh, "uberturbine" | "arachnid" | "cyber" | "sport" | "aero")
                    {
                        s.appearance.preview_wheel_style = wh.to_owned();
                    }
                    if let Some(obj) = p.get("launcher_titles").and_then(Value::as_object) {
                        for (app_id, val) in obj {
                            if !evpkg_spec::is_valid_app_id(app_id) {
                                continue;
                            }
                            let trimmed = val.as_str().unwrap_or_default().trim();
                            if trimmed.is_empty() {
                                s.appearance.launcher_titles.remove(app_id);
                            } else if trimmed.chars().count() <= 20 {
                                s.appearance.launcher_titles.insert(app_id.clone(), trimmed.to_owned());
                            }
                            titles_changed = true;
                        }
                    }
                    if let Some(obj) = p.get("ui_tweaks").and_then(Value::as_object) {
                        for (view, val) in obj {
                            if car_skin::is_protected_view_name(view) {
                                continue;
                            }
                            let hidden = val.as_bool().or_else(|| val["hidden"].as_bool()).unwrap_or(false);
                            if hidden {
                                s.appearance.ui_tweaks.entry(view.clone()).or_default().hidden = true;
                            } else {
                                s.appearance.ui_tweaks.remove(view);
                            }
                            skin_dirty = true;
                        }
                    }
                })
                .map_err(saved)?;
            if skin_dirty {
                let c = core.clone();
                blocking(move || car_skin::sync_all(&c)).await??;
            }
            if titles_changed {
                let c = core.clone();
                let _ = blocking(move || launcher::reconcile(&c)).await;
            }
            if bar_dirty {
                core.statusbar.notify();
            }
            if theme_dirty {
                core.theme_changed();
            }
            changed(core);
            let c = core.clone();
            blocking(move || appearance_workshop_view(&c)).await
        }
        "appearance.apply_package" => {
            let id: String = get(&p, "app_id")?;
            let parts: Vec<String> = serde_json::from_value(p["parts"].clone()).unwrap_or_default();
            let c = core.clone();
            blocking(move || car_skin::apply_package_parts(&c, &id, &parts)).await?
        }
        "appearance.undo" => {
            let c = core.clone();
            blocking(move || car_skin::undo_last(&c)).await?
        }
        "appearance.commit_draft" => {
            let draft = p["draft"].clone();
            let label = p["label"].as_str().map(str::to_owned);
            let c = core.clone();
            blocking(move || car_skin::commit_draft(&c, &draft, label.as_deref())).await?
        }
        "appearance.restore_history" => {
            let id = p["id"].as_str().unwrap_or_default().to_owned();
            let c = core.clone();
            blocking(move || car_skin::restore_history(&c, &id)).await?
        }
        "appearance.reset_scope" => {
            let scope: String = get(&p, "scope")?;
            let c = core.clone();
            blocking(move || car_skin::reset_scope(&c, &scope)).await?
        }
        "appearance.save_preset" => {
            let name: String = get(&p, "name")?;
            let draft = (!p["draft"].is_null()).then(|| p["draft"].clone());
            let c = core.clone();
            blocking(move || car_skin::save_preset(&c, &name, draft.as_ref())).await?
        }
        "appearance.apply_preset" => {
            let id: String = get(&p, "id")?;
            let c = core.clone();
            blocking(move || car_skin::apply_preset(&c, &id)).await?
        }
        "appearance.delete_preset" => {
            let id: String = get(&p, "id")?;
            car_skin::delete_preset(core, &id)
        }
        "appearance.reload_ui" => {
            let mode = p["mode"].as_str().unwrap_or("immediate").to_owned();
            if mode == "immediate" && crate::sys_resources::is_real_car_env(&core.cfg.system_root) {
                only_in_car("立即重载原车界面")?;
            }
            let c = core.clone();
            blocking(move || car_skin::apply_reload_choice(&c, &mode)).await?
        }
        "appearance.reset_slot" => {
            let slot: String = get(&p, "slot")?;
            let c = core.clone();
            blocking(move || car_skin::reset_slot(&c, &slot)).await?
        }
        "appearance.set_car_paint" => {
            let reset = p["reset"].as_bool().unwrap_or(false);
            let sync_oem = p["sync_oem"].as_bool().unwrap_or(true);
            let mut hex_out = core
                .settings
                .read(|s| s.appearance.preview_paint_hex.clone());
            let mut fin_out = core
                .settings
                .read(|s| s.appearance.preview_paint_finish.clone());
            if reset {
                hex_out = "#d8dde6".into();
                fin_out = "metallic".into();
            } else {
                if let Some(hex) = p["hex"].as_str() {
                    let h = hex.trim().to_ascii_lowercase();
                    if h.len() != 7
                        || !h.starts_with('#')
                        || !h.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
                    {
                        return Err("车漆颜色格式需为 #RRGGBB".into());
                    }
                    hex_out = h;
                }
                if let Some(fin) = p["finish"].as_str()
                    && matches!(fin, "gloss" | "metallic" | "matte")
                {
                    fin_out = fin.to_owned();
                }
            }
            let body_opt = p["body"]
                .as_str()
                .filter(|b| matches!(*b, "model_y" | "model_3"))
                .map(str::to_owned);
            let wheel_opt = p["wheel"]
                .as_str()
                .filter(|w| matches!(*w, "uberturbine" | "arachnid" | "cyber" | "sport" | "aero"))
                .map(str::to_owned);
            core.settings
                .change(|s| {
                    s.appearance.preview_paint_hex = hex_out.clone();
                    s.appearance.preview_paint_finish = fin_out.clone();
                    if let Some(b) = body_opt {
                        s.appearance.preview_car_body = b;
                    }
                    if let Some(w) = wheel_opt {
                        s.appearance.preview_wheel_style = w;
                    }
                })
                .map_err(saved)?;
            let mut synced_oem = false;
            let mut oem_note = String::new();
            if sync_oem && core.vehicle.is_connected() && core.vehicle.is_stationary_safe() {
                if reset {
                    let res = core
                        .vehicle
                        .raw_write_direct("evuios:paint", "GUI_paintColorOverride", "", false)
                        .await;
                    if matches!(
                        res.outcome,
                        evuios_vehicle::Outcome::Written | evuios_vehicle::Outcome::Confirmed
                    ) {
                        synced_oem = true;
                        oem_note = "已恢复原车左屏 3D 原厂车漆".into();
                    }
                } else {
                    let formatted = car_skin::format_tesla_paint_override(&hex_out, &fin_out)?;
                    let res = core
                        .vehicle
                        .raw_write_direct(
                            "evuios:paint",
                            "GUI_paintColorOverride",
                            &formatted,
                            false,
                        )
                        .await;
                    if matches!(
                        res.outcome,
                        evuios_vehicle::Outcome::Written | evuios_vehicle::Outcome::Confirmed
                    ) {
                        synced_oem = true;
                        oem_note = "已实时同步到原车左屏 3D 车模".into();
                    }
                }
            }
            changed(core);
            let message = if !oem_note.is_empty() {
                oem_note
            } else if reset {
                "已恢复默认车漆预览".into()
            } else if core.vehicle.is_connected() {
                "已更新 3D 车漆预览（驻车时自动同步至原车左屏）".into()
            } else {
                "已更新 3D 车漆预览".into()
            };
            Ok(json!({
                "hex": hex_out,
                "finish": fin_out,
                "synced_oem": synced_oem,
                "message": message,
            }))
        }
        "appearance.export_all_wraps" => {
            let c = core.clone();
            blocking(move || car_skin::export_all_wraps_to_usb(&c)).await?
        }
        "apviz.view" => {
            let c = core.clone();
            blocking(move || apviz_models::view(&c)).await
        }
        "apviz.sync_repos" => apviz_models::sync_repos(core).await,
        "apviz.add_repo" => {
            let url: String = get(&p, "url")?;
            let normalized = apviz_models::add_repo(core, &url)?;
            let view = apviz_models::sync_repos(core).await?;
            Ok(json!({"url": normalized, "apviz": view}))
        }
        "apviz.remove_repo" => {
            let url: String = get(&p, "url")?;
            apviz_models::remove_repo(core, &url)?;
            let c = core.clone();
            blocking(move || apviz_models::view(&c)).await
        }
        "apviz.apply_builtin" => {
            let req: apviz_models::BuiltinSwapRequest =
                serde_json::from_value(p).map_err(|e| format!("参数错误：{e}"))?;
            let c = core.clone();
            blocking(move || apviz_models::apply_builtin(&c, req)).await?
        }
        "apviz.apply_remote" => {
            let req: apviz_models::RemoteSwapRequest =
                serde_json::from_value(p).map_err(|e| format!("参数错误：{e}"))?;
            apviz_models::apply_remote(core, req).await
        }
        "apviz.restore_stock" => {
            let c = core.clone();
            blocking(move || apviz_models::restore_stock(&c)).await?
        }
        "appearance.upload" => {
            let slot: String = get(&p, "slot")?;
            let b64: String = get(&p, "base64")?;
            let raw = b64.split_once(',').map_or(b64.as_str(), |(_, r)| r).trim();
            let bytes = B64.decode(raw).map_err(|_| "上传文件 Base64 编码有误".to_owned())?;
            let c = core.clone();
            blocking(move || car_skin::save_uploaded_asset(&c, &slot, &bytes)).await?
        }
        "appearance.usb_list" => {
            let slot: String = get(&p, "slot")?;
            let c = core.clone();
            blocking(move || car_skin::list_usb_candidates(&c, &slot)).await?
        }
        "appearance.usb_import" => {
            let slot: String = get(&p, "slot")?;
            let rel: String = get(&p, "rel")?;
            let c = core.clone();
            blocking(move || car_skin::import_usb_asset(&c, &slot, &rel)).await?
        }
        "appearance.diy_link" => {
            let slot = p["slot"].as_str().unwrap_or("wallpaper");
            let slot = match slot {
                "wallpaper" | "car_wrap" | "car_plate" | "lock_chime" | "font" => slot,
                _ => "wallpaper",
            };
            let diy_token = core.car_skin.mint_diy_token(slot);
            let url = format!(
                "{}/phone/{}?diy={}&diy_token={}",
                qr_pocket::detect_pocket_base_url(core.port()),
                core.keys.pocket,
                slot,
                diy_token
            );
            Ok(json!({"slot": slot, "url": url, "qr_svg": qr_pocket::render_qr_svg(&url, 3)}))
        }
        "appearance.accept_phone" => {
            if crate::sys_resources::is_real_car_env(&core.cfg.system_root) {
                only_in_car("确认手机发来的外观文件")?;
            }
            let c = core.clone();
            blocking(move || car_skin::accept_pending_phone(&c)).await?
        }
        "appearance.dismiss_phone" => {
            car_skin::dismiss_pending_phone(core);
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
        "mode.critical_raw_write" => {
            only_in_car("高危原始变量写入")?;
            let on = get(&p, "on")?;
            core.settings.change(|s| s.allow_critical_raw_write = on).map_err(saved)?;
            core.audit(
                "evuios",
                None,
                "system",
                if on { "打开了高危原始变量写入开关" } else { "关闭了高危原始变量写入开关" },
            );
            changed(core);
            ok()
        }
        "mode.maintenance" => {
            only_in_car("维护模式")?;
            let on = get(&p, "on")?;
            core.settings.change(|s| s.maintenance = on).map_err(saved)?;
            if on {
                let _ = modes::exit_all(core).await;
                core.native.stop_channels();
            }
            restart_background(core).await;
            ok()
        }
        "mode.show_hidden_apps" => {
            let on = get(&p, "on")?;
            core.settings.change(|s| s.show_hidden_apps = on).map_err(saved)?;
            if on {
                store::install_bundled(core).await;
            }
            core.audit("evuios", None, "system", if on { "重新显示已隐藏的自带应用" } else { "隐藏默认不常用的自带应用" });
            restart_background(core).await;
            ok()
        }
        "modes.view" => Ok(modes::view(core).await),
        "modes.set" => {
            let id: String = get(&p, "id")?;
            let confirmed = p["confirmed"] == true;
            modes::set_mode(core, &id, &p["value"], &p["policy"], confirmed, in_car).await
        }
        "modes.exit_all" => modes::exit_all(core).await,
        "launcher.set_icon" => {
            let id = app()?;
            let show: bool = get(&p, "show")?;
            let m = core.apps.manifest(&id).ok_or("应用没有安装")?;
            if m.ui.is_none() {
                return Err("这个应用没有页面，不能放进原车应用栏".into());
            }
            core.settings.change(|s| s.launcher_icons.insert(id.clone(), show)).map_err(saved)?;
            if !core.cfg.dev {
                if show && let Some(dir) = core.apps.dir(&id) {
                    let c2 = core.clone();
                    let m2 = m.clone();
                    let _ = blocking(move || launcher::put_app_for_core(&c2, &m2, &dir)).await;
                } else {
                    let id2 = id.clone();
                    let _ = blocking(move || launcher::remove_app(&id2)).await;
                }
            }
            core.audit("evuios", None, "system", &format!("{}了「{}」的原车应用栏图标", if show { "开启" } else { "隐藏" }, m.name));
            changed(core);
            Ok(json!({"app_id": id, "launcher_icon": show}))
        }
        "system.screenshot" => {
            let sys = core.cfg.system_root.clone();
            let store = core.cfg.store_root.clone();
            let res = blocking(move || car_system::capture_screenshot(&sys, &store)).await??;
            core.audit("evuios", None, "system", &res.message);
            Ok(json!(res))
        }
        "mode.leave_safe" => {
            only_in_car("恢复运行")?;
            *core.safe_mode.lock().unwrap() = None;
            let _ = core.settings.change(|s| (s.unfinished_starts, s.held_back) = (0, None));
            let c_skin = core.clone();
            let _ = blocking(move || car_skin::sync_all(&c_skin)).await;
            restart_background(core).await;
            ok()
        }

        "power.end_keep_awake" => {
            core.end_keep_awake();
            ok()
        }
        "power.keep_awake" => {
            if let Some(min_soc) = p.get("min_soc").and_then(Value::as_u64) {
                let clamped = (min_soc as u8).clamp(15, 50);
                core.settings.change(|s| s.keep_awake_min_soc = clamped).map_err(|e| format!("保存失败：{e}"))?;
                changed(core);
                if p.get("minutes").is_none() && p.get("continuous").is_none() {
                    return Ok(json!({"min_soc": clamped}));
                }
            }
            let req = if p.get("continuous").and_then(Value::as_bool) == Some(true) {
                json!("continuous")
            } else {
                p["minutes"].clone()
            };
            power::keep_awake(core, "evuios", &req).await.map_err(|e| e.message)
        }
        "stealth.status" => Ok(crate::statusbar::stealth_status_view(core)),
        "stealth.set_pin" => {
            let pin: String = get(&p, "pin")?;
            crate::statusbar::set_stealth_pin(core, &pin)
        }
        "stealth.enter" => {
            let pin = p.get("pin").and_then(Value::as_str);
            let reload_ui = p.get("reload_ui").and_then(Value::as_bool).unwrap_or(false);
            if reload_ui && crate::sys_resources::is_real_car_env(&core.cfg.system_root) {
                only_in_car("立即刷新原车界面")?;
            }
            crate::statusbar::enter_stealth(core, pin, reload_ui).await
        }
        "stealth.unlock" => {
            let pin = p.get("pin").and_then(Value::as_str).unwrap_or("");
            let reload_ui = p.get("reload_ui").and_then(Value::as_bool).unwrap_or(false);
            let open_home = p.get("open_home").and_then(Value::as_bool).unwrap_or(false);
            crate::statusbar::verify_and_unlock_stealth(core, pin, reload_ui, open_home).await
        }
        "sentry.latest" => {
            let disk = dashcam::disk(core).await;
            let events = blocking(|| dashcam::events(8, None, false).unwrap_or_default()).await?;
            let sentry_count = disk
                .as_ref()
                .and_then(|d| d["sentry"].as_u64())
                .unwrap_or_else(|| events.iter().filter(|e| e.kind == "sentry").count() as u64);
            let picked = events
                .iter()
                .find(|e| e.kind == "sentry")
                .or_else(|| events.iter().find(|e| e.kind == "saved"))
                .or_else(|| events.first());
            let latest = picked.map(|e| {
                json!({
                    "id": e.id,
                    "kind": e.kind,
                    "time": e.time,
                    "reason": e.reason,
                    "trigger_camera": e.trigger_camera,
                    "encrypted": e.encrypted,
                    "segments_count": e.segments.len(),
                    "thumb_url": e.thumbnail.as_deref().map(|t| format!("/system/sentry-thumb?path={t}")),
                })
            });
            Ok(json!({
                "usb_present": disk.is_some() || !events.is_empty(),
                "free_bytes": disk.as_ref().and_then(|d| d["free_bytes"].as_u64()),
                "total_bytes": disk.as_ref().and_then(|d| d["total_bytes"].as_u64()),
                "sentry_count": sentry_count,
                "latest": latest,
            }))
        }
        _ => Err(format!("没有接口 {method}")),
    }
}

async fn call_ota_and_snapshot(core: &Arc<Core>, method: &str, p: Value, _way: Way) -> Result<Value, String> {
    let ok = || Ok(json!({}));
    match method {
        "ota.hold" => {
            hold_updates(core, get(&p, "on")?).await?;
            ok()
        }
        "ota.configure" => {
            core.settings
                .change(|s| {
                    if let Some(v) = p.get("block_firmware").and_then(Value::as_bool) {
                        s.ota_guard.block_firmware = v;
                    }
                    if let Some(v) = p.get("block_maps_games").and_then(Value::as_bool) {
                        s.ota_guard.block_maps_games = v;
                    }
                    if let Some(v) = p.get("block_cloud_reboot").and_then(Value::as_bool) {
                        s.ota_guard.block_cloud_reboot = v;
                    }
                    if let Some(v) = p.get("auto_clean_on_boot").and_then(Value::as_bool) {
                        s.ota_guard.auto_clean_on_boot = v;
                    }
                })
                .map_err(|e| format!("保存 OTA 配置失败：{e}"))?;
            let status = ota::apply_all(core).await?;
            let summary = if status.block_firmware {
                format!(
                    "已更新 OTA 防护：系统固件阻断开启{}{}",
                    if status.block_cloud_reboot { " · 云端强启拦截开启" } else { "" },
                    if status.block_maps_games { " · 地图/游戏同步暂停" } else { "" }
                )
            } else if status.block_maps_games {
                "已暂停导航地图与游戏包更新（系统固件保持默认）".into()
            } else {
                "已恢复原车默认 OTA 拉取策略".into()
            };
            core.audit("evuios", None, "system", &summary);
            notify_car_popup(core, format!("✓ EvuiOS · {summary}"), "#34d399");
            Ok(json!({"ota_guard": status, "message": summary}))
        }
        "ota.clean" => {
            let scope = p.get("scope").and_then(Value::as_str).unwrap_or("firmware");
            let res = ota::clean_now(core, scope).await?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        "system.snapshot" => {
            let root = core.cfg.store_root.clone();
            let sys_root = core.cfg.system_root.clone();
            let run_root = core.cfg.run_root.clone();
            let hotspot_installed = core.apps.get("evui.hotspot").is_some();
            let ota_cfg = core.settings.read(|s| s.ota_guard.clone());
            let simulated = core.cfg.dev;
            let (gw_live, st_live) = ota::read_live_flashing(core).await;
            let st_live_c = st_live.clone();
            let (s, usb, ota_cache, ota_guard, hotspot_ok, evui_hotspot, restart, ssh_override) = blocking(move || {
                let flashing = ota::check_flashing_busy(&sys_root, gw_live, st_live_c.as_deref());
                (
                    car_system::collect_system_snapshot(&root, &sys_root),
                    dashcam::locate_teslacam_root().is_some(),
                    ota::ota_cache_status_with_live(&sys_root, gw_live, st_live_c.as_deref()),
                    ota::status(&sys_root, &run_root, &ota_cfg, simulated, flashing),
                    car_system::oem_hotspot_supported(&sys_root),
                    car_system::read_evui_hotspot_state(&run_root, hotspot_installed),
                    car_system::car_restart_capabilities(&sys_root),
                    car_system::ssh_driving_override_status(&sys_root),
                )
            })
            .await?;
            let ota_live = if core.vehicle.is_connected() {
                let keys: Vec<String> = [
                    "GUI_softwareUpdateVersion",
                    "GUI_softwareUpdateStatus",
                    "GUI_softwareUpdateState",
                    "GUI_softwareUpdatePackageDownloadProgress",
                    "GUI_softwareUpdateScheduled",
                    "GUI_softwareUpdateGatewayInProgress",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect();
                let mut map = std::collections::BTreeMap::new();
                if let Ok(list) = core.vehicle.raw_read(&keys).await {
                    for r in list {
                        if let Some(v) = r.value {
                            map.insert(r.name, v);
                        }
                    }
                }
                let progress = map
                    .get("GUI_softwareUpdatePackageDownloadProgress")
                    .and_then(|s| s.trim().trim_end_matches('%').parse::<f64>().ok())
                    .map(|n| n.clamp(0.0, 100.0).round() as u8);
                json!({
                    "available": !map.is_empty(),
                    "target_version": map.get("GUI_softwareUpdateVersion").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()),
                    "status": map.get("GUI_softwareUpdateStatus").cloned(),
                    "state": map.get("GUI_softwareUpdateState").cloned(),
                    "download_progress": progress,
                    "scheduled": map.get("GUI_softwareUpdateScheduled").is_some_and(|v| matches!(v.trim(), "true" | "True" | "1")),
                    "flashing": map.get("GUI_softwareUpdateGatewayInProgress").is_some_and(|v| matches!(v.trim(), "true" | "True" | "1")),
                })
            } else {
                json!({"available": false})
            };
            let on = core.settings.read(|s| s.oem_extras.clone());
            let extras: Vec<Value> = EXTRAS
                .iter()
                .filter(|(k, ..)| *k != HOLD_UPDATES)
                .map(|(k, t, d)| {
                    let (available, reason) = match *k {
                        "clean_ota_cache" => (ota_cache.supported && !ota_cache.installing, ota_cache.reason.clone()),
                        _ => (false, Some("暂不支持".into())),
                    };
                    json!({
                        "key": k,
                        "title": t,
                        "description": d,
                        "on": on.contains(*k),
                        "once": *k == "clean_ota_cache",
                        "available": available,
                        "reason": reason,
                    })
                })
                .collect();
            let extras_available = extras.iter().any(|x| x["available"] == true);
            let ledger: Vec<Value> = core
                .vehicle
                .ledger_entries()
                .into_iter()
                .map(|(key, entry)| {
                    json!({
                        "key": key,
                        "owner": entry.owner,
                        "owner_name": core.app_name(&entry.owner),
                        "original": entry.original,
                        "applied": entry.applied,
                        "restoring": entry.restoring,
                    })
                })
                .collect();
            Ok(json!({
                "system": s,
                "dashcam_drive": usb,
                "ota_cache": ota_cache,
                "ota_guard": ota_guard,
                "ota_live": ota_live,
                "evui_hotspot": evui_hotspot,
                "oem_hotspot_available": hotspot_ok,
                "extras": extras,
                "extras_available": extras_available,
                "restart": restart,
                "ssh_override": {
                    "supported": ssh_override.supported || simulated,
                    "active": if simulated { core.settings.read(|st| st.ssh_driving_override) } else { ssh_override.active },
                    "persisted": core.settings.read(|st| st.ssh_driving_override),
                    "reason": ssh_override.reason,
                },
                "service_geofence": {
                    "enabled": core.settings.read(|st| st.service_geofence_bypass),
                    "flag_active": ota::geofence_flag_active(&core.cfg.run_root),
                    "native_plugin": core.vehicle.has_native_plugin() || simulated,
                },
                "launcher": core.launcher.view(),
                "modes_summary": core.modes.active_summary(core),
                "ledger": ledger,
                "plugins_strict": core.plugins.strict(),
            }))
        }
        "launcher.reconcile" => {
            let c = core.clone();
            let report = blocking(move || crate::launcher::reconcile(&c)).await?;
            if !report.repaired.is_empty() {
                core.audit("evuios", None, "system", &format!("手动补回车机桌面图标：{}", report.repaired.join("、")));
            }
            Ok(json!({"report": report, "launcher": core.launcher.view()}))
        }
        "system.extra" => {
            let (key, on): (String, bool) = (get(&p, "key")?, get(&p, "on")?);
            if !EXTRAS.iter().any(|(k, ..)| *k == key && *k != HOLD_UPDATES) {
                return Err("没有这个选项".into());
            }
            Ok(json!({"message": set_extra(core, &key, on).await?}))
        }
        // Everything EvuiOS or an app has changed on the car, before a service visit or uninstalling.
        "system.restore_car" => {
            restore_car(core).await?;
            ok()
        }
        "hotspot.toggle" => {
            let enabled: bool = get(&p, "enabled")?;
            let data_dir = core.apps.data_dir("evui.hotspot");
            let hs_installed = data_dir.is_some();
            let use_sim = use_sim_resources(core);
            if !hs_installed && !use_sim {
                return Err("尚未安装独立车机热点应用（evui.hotspot）".into());
            }
            let cur = car_system::read_evui_hotspot_state(&core.cfg.run_root, hs_installed || use_sim);
            if cur.state == "failed" && enabled {
                return Err(if cur.message.is_empty() { "当前车机不支持独立热点".into() } else { cur.message });
            }
            let share_opt = p["share_cellular"].as_bool();
            let share_cellular = share_opt.unwrap_or(cur.share_cellular || cur.share_cellular_active);

            if !use_sim
                && let Some(dir) = data_dir
            {
                if enabled && !cur.running && !core.native.is_running("evui.hotspot") {
                    if core.is_kept_off("evui.hotspot") {
                        return Err("车机热点后台运行已关闭，请先在应用设置中打开".into());
                    }
                    native::start(core, "evui.hotspot");
                }
                let mut req = json!({"do": "set_enabled", "enabled": enabled});
                if let Some(sc) = share_opt {
                    req["share_cellular"] = json!(sc);
                }
                blocking(move || car_system::send_evui_hotspot_request(&dir, &req)).await??;
                for _ in 0..8 {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    let now_hs = car_system::read_evui_hotspot_state(&core.cfg.run_root, true);
                    let is_on = now_hs.enabled || matches!(now_hs.state.as_str(), "ready" | "starting");
                    if is_on == enabled {
                        break;
                    }
                }
            } else if use_sim {
                let hs_dir = core.cfg.run_root.join("hotspot");
                let _ = std::fs::create_dir_all(&hs_dir);
                let sim_state = json!({
                    "state": if enabled { "ready" } else { "stopped" },
                    "enabled": enabled,
                    "share_cellular": share_cellular,
                    "share_cellular_active": enabled && share_cellular,
                    "ssid": if cur.ssid.is_empty() { "EVUI-Car-5G" } else { &cur.ssid },
                    "channel": 149,
                    "frequency_mhz": 5745,
                    "client_count": 0,
                    "message": if enabled { "5 GHz 热点运行中（模拟）" } else { "热点已关闭" },
                });
                let _ = std::fs::write(hs_dir.join("state.json"), serde_json::to_vec(&sim_state).unwrap_or_default());
            }
            core.audit(
                "evuios",
                None,
                "system",
                if enabled { "通过快捷开关开启了车机热点" } else { "通过快捷开关关闭了车机热点" },
            );
            core.statusbar.notify();
            changed(core);
            let next = car_system::read_evui_hotspot_state(&core.cfg.run_root, hs_installed || use_sim);
            Ok(json!(next))
        }
        "system.hotspot" => {
            let on = get(&p, "on")?;
            let sys_root = core.cfg.system_root.clone();
            match blocking(move || car_system::set_oem_hotspot(&sys_root, on)).await? {
                (true, message) => {
                    core.audit("evuios", None, "system", &message);
                    core.statusbar.notify();
                    changed(core);
                    Ok(json!({"message": message}))
                }
                (false, message) => Err(message),
            }
        }
        _ => Err(format!("没有接口 {method}")),
    }
}

async fn call_network_and_bt(core: &Arc<Core>, method: &str, p: Value, way: Way) -> Result<Value, String> {
    let in_car = way == Way::Screen;
    let only_in_car = |what: &str| if in_car { Ok(()) } else { Err(format!("{what}只能在车机屏幕上操作")) };
    match method {
        "wifi.status" => {
            let run_root = core.cfg.run_root.clone();
            let sys_root = core.cfg.system_root.clone();
            let hs_installed = core.apps.get("evui.hotspot").is_some();
            let hs = blocking(move || car_system::read_evui_hotspot_state(&run_root, hs_installed)).await?;
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            if use_sim {
                let mut sim = core.sim_resources.lock().unwrap();
                sim.recompute_wifi_advice(hs.available.then_some(&hs));
                return Ok(json!(sim.wifi));
            }
            let st = blocking(move || crate::sys_resources::query_wifi_status(&sys_root, hs.available.then_some(&hs))).await?;
            Ok(json!(st))
        }
        "wifi.power" => {
            let on: bool = get(&p, "on")?;
            if !on {
                only_in_car("关闭车机 Wi-Fi")?;
            }
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().wifi_set_power(on)
            } else {
                let sys_root = core.cfg.system_root.clone();
                blocking(move || crate::sys_resources::wifi_set_power(&sys_root, on)).await??
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "wifi.scan" => {
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                "已刷新模拟周边 Wi-Fi 列表".to_owned()
            } else {
                let sys_root = core.cfg.system_root.clone();
                blocking(move || crate::sys_resources::wifi_scan(&sys_root)).await??
            };
            Ok(json!({"message": message}))
        }
        "wifi.connect" => {
            let service_id = p["service_id"].as_str().map(str::to_owned);
            let ssid = p["ssid"].as_str().map(str::to_owned);
            let passphrase = p["passphrase"].as_str().map(str::to_owned);
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources
                    .lock()
                    .unwrap()
                    .wifi_connect(service_id.as_deref(), ssid.as_deref(), passphrase.as_deref())?
            } else {
                let sys_root = core.cfg.system_root.clone();
                blocking(move || {
                    crate::sys_resources::wifi_connect(
                        &sys_root,
                        service_id.as_deref(),
                        ssid.as_deref(),
                        passphrase.as_deref(),
                    )
                })
                .await??
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "wifi.disconnect" => {
            only_in_car("断开车机 Wi-Fi")?;
            let service_id = p["service_id"].as_str().map(str::to_owned);
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().wifi_disconnect()
            } else {
                let sys_root = core.cfg.system_root.clone();
                blocking(move || crate::sys_resources::wifi_disconnect(&sys_root, service_id.as_deref())).await??
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "wifi.forget" => {
            only_in_car("忘记已保存的车机 Wi-Fi")?;
            let service_id: String = get(&p, "service_id")?;
            let ssid = p["ssid"].as_str().map(str::to_owned);
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().wifi_forget(&service_id)?
            } else {
                let sys_root = core.cfg.system_root.clone();
                blocking(move || crate::sys_resources::wifi_forget(&sys_root, &service_id, ssid.as_deref())).await??
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "bluetooth.status" => {
            core.bluetooth.ensure_notify(bt_notify(core));
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            if use_sim {
                let mut st = core.sim_resources.lock().unwrap().bt_status();
                st.can_scan = st.controllable;
                st.scan_blocked_reason = None;
                return Ok(json!(st));
            }
            let oem_dvs = if core.vehicle.is_connected() {
                let keys: Vec<String> = crate::bluetooth::OEM_BLUETOOTH_DV_KEYS
                    .iter()
                    .map(|k| (*k).to_owned())
                    .collect();
                let mut map = std::collections::BTreeMap::new();
                if let Ok(list) = core.vehicle.raw_read(&keys).await {
                    for r in list {
                        if let Some(v) = r.value.filter(|s| !s.is_empty() && s != "<invalid>") {
                            map.insert(r.name, v);
                        }
                    }
                }
                crate::bluetooth::OemBluetoothDvs::from_map(&map)
            } else {
                crate::bluetooth::OemBluetoothDvs::default()
            };
            let st = core
                .bluetooth
                .status(&core.cfg.system_root, oem_dvs, None)
                .await;
            Ok(json!(st))
        }
        "bluetooth.power" => {
            only_in_car("开关车机蓝牙")?;
            core.bluetooth.ensure_notify(bt_notify(core));
            let on: bool = get(&p, "on")?;
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().bt_set_power(on)
            } else {
                core.bluetooth.set_power(&core.cfg.system_root, &core.cfg.run_root, on).await?
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "bluetooth.discoverable" => {
            only_in_car("切换车机蓝牙可发现状态")?;
            core.bluetooth.ensure_notify(bt_notify(core));
            let on: bool = get(&p, "on")?;
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().bt_set_discoverable(on)
            } else {
                core.bluetooth.set_discoverable(&core.cfg.system_root, on).await?
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "bluetooth.scan" => {
            only_in_car("扫描附近蓝牙设备")?;
            let on: bool = get(&p, "on")?;
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().bt_scan(on)
            } else {
                core.bluetooth.set_scan(&core.cfg.system_root, on, bt_notify(core)).await?
            };
            changed(core);
            Ok(json!({"message": message}))
        }
        "bluetooth.device" => {
            only_in_car("操作车机蓝牙设备")?;
            let path: String = get(&p, "path")?;
            let action: String = get(&p, "action")?;
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().bt_device(&path, &action)?
            } else {
                core.bluetooth
                    .device_action(&core.cfg.system_root, &path, &action, bt_notify(core))
                    .await?
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "bluetooth.confirm_passkey" => {
            only_in_car("确认蓝牙配对码")?;
            let accept: bool = get(&p, "accept")?;
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().bt_confirm_passkey(accept)?
            } else {
                core.bluetooth.confirm_passkey(accept).await?
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "bluetooth.abort_pair" => {
            only_in_car("取消蓝牙配对")?;
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().bt_abort_pair()
            } else {
                core.bluetooth.abort_pairing(&core.cfg.system_root).await?
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "bluetooth.recover" => {
            only_in_car("复位恢复车机蓝牙")?;
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().bt_recover()
            } else {
                core.bluetooth
                    .recover_bluetooth(&core.cfg.system_root, &core.cfg.run_root)
                    .await?
            };
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "bluetooth.switch_stack" => {
            only_in_car("切换车机蓝牙协议栈")?;
            let enable: bool = get(&p, "enable")?;
            let message = core
                .bluetooth
                .switch_native_bluez(&core.cfg.system_root, &core.cfg.run_root, enable)
                .await?;
            core.audit("evuios", None, "system", &message);
            changed(core);
            Ok(json!({"message": message}))
        }
        "resources.status" => {
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let mut media_dvs = std::collections::BTreeMap::new();
            if core.vehicle.is_connected() {
                let keys = vec![
                    "GUI_mediaNowPlayingSource".into(),
                    "MEDIA_audioSource".into(),
                    "MEDIA_playbackState".into(),
                    "MEDIA_volume".into(),
                ];
                if let Ok(list) = core.vehicle.raw_read(&keys).await {
                    for r in list {
                        if let Some(v) = r.value.filter(|s| !s.is_empty() && s != "<invalid>") {
                            media_dvs.insert(r.name, v);
                        }
                    }
                }
            }
            let snap = core.vehicle.snapshot();
            let native_procs = core.native.processes();
            let sim_audio = use_sim.then(|| core.sim_resources.lock().unwrap().audio.clone());
            let sys_root = core.cfg.system_root.clone();
            let res = blocking(move || {
                crate::sys_resources::collect_system_resources(
                    &sys_root,
                    use_sim,
                    sim_audio,
                    &media_dvs,
                    snap.display_on,
                    snap.day_mode,
                    native_procs,
                )
            })
            .await?;
            Ok(json!(res))
        }
        "audio.control" => {
            let action: String = get(&p, "action")?;
            let volume = p["volume"].as_u64().map(|v| v.min(100) as u8);
            let use_sim = !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
                && (core.cfg.dev || core.vehicle.is_connected());
            let message = if use_sim {
                core.sim_resources.lock().unwrap().audio_control(&action, volume)?
            } else {
                let sys_root = core.cfg.system_root.clone();
                blocking(move || crate::sys_resources::audio_control(&sys_root, &action, volume)).await??
            };
            core.audit("evuios", None, "system", &message);
            Ok(json!({"message": message}))
        }
        _ => Err(format!("没有接口 {method}")),
    }
}

async fn call_ops_and_shell(core: &Arc<Core>, method: &str, p: Value, way: Way) -> Result<Value, String> {
    let in_car = way == Way::Screen;
    let ok = || Ok(json!({}));
    let only_in_car = |what: &str| if in_car { Ok(()) } else { Err(format!("{what}只能在车机屏幕上操作")) };
    match method {
        "system.rescue" => {
            let action: String = get(&p, "action")?;
            let kind = match action.as_str() {
                "clean_cache" => car_system::RescueKind::CleanCache,
                "restart_updater" => car_system::RescueKind::RestartUpdater,
                "reload_network" => car_system::RescueKind::ReloadNetwork,
                _ => return Err("不支持的维护动作".into()),
            };
            if matches!(kind, car_system::RescueKind::ReloadNetwork | car_system::RescueKind::RestartUpdater)
                && core.vehicle.snapshot().connected
                && !core.vehicle.is_stationary_safe()
            {
                return Err("请先挂入 P 挡并停稳后再执行此维护操作".into());
            }
            let sys = core.cfg.system_root.clone();
            let run = core.cfg.run_root.clone();
            let ota_block_active = core.settings.read(|s| s.ota_guard.block_firmware);
            let simulated = core.cfg.dev;
            let res = if simulated {
                let message = match kind {
                    car_system::RescueKind::CleanCache => "模拟环境：已完成着色器、浏览器缓存与日志清理".into(),
                    car_system::RescueKind::RestartUpdater => {
                        if ota_block_active {
                            return Err("当前已开启 OTA 升级拦截，请先关闭拦截再重启原车更新器".into());
                        }
                        "模拟环境：已重启 OTA 软件更新服务".into()
                    }
                    car_system::RescueKind::ReloadNetwork => "模拟环境：已发送 ConnMan 网络栈重载指令".into(),
                };
                car_system::RescueResult { action, freed_kb: 0, removed_files: 0, message }
            } else {
                blocking(move || car_system::execute_rescue(&sys, &run, kind, ota_block_active)).await??
            };
            core.audit("evuios", None, "system", &res.message);
            notify_car_popup(core, format!("✓ EvuiOS · {}", res.message), "#34d399");
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        "system.ssh_override" => {
            let enabled: bool = get(&p, "enabled")?;
            let sys = core.cfg.system_root.clone();
            let simulated = core.cfg.dev;
            let message = if simulated {
                if enabled {
                    "模拟环境：已开启原厂 22 端口行车不断连（/var/etc/override-ssh）".into()
                } else {
                    "模拟环境：已恢复原厂行车 SSH 策略".into()
                }
            } else {
                blocking(move || car_system::set_ssh_driving_override(&sys, enabled)).await??
            };
            core.settings
                .change(|s| s.ssh_driving_override = enabled)
                .map_err(|e| format!("保存失败：{e}"))?;
            core.audit("evuios", None, "system", &message);
            notify_car_popup(core, format!("✓ EvuiOS · {message}"), "#34d399");
            changed(core);
            Ok(json!({"enabled": enabled, "message": message}))
        }
        "system.geofence" => {
            let enabled: bool = get(&p, "enabled")?;
            core.settings
                .change(|s| s.service_geofence_bypass = enabled)
                .map_err(|e| format!("保存失败：{e}"))?;
            ota::sync_geofence_flag(&core.cfg.run_root, enabled);
            core.vehicle.set_hook_state(Some(enabled), None);
            let message = if enabled {
                if core.vehicle.has_native_plugin() || core.cfg.dev {
                    "已解除原厂服务模式地理围栏（内存中生效，重启原车或关闭即恢复）"
                } else {
                    "已写入地理围栏解除标志，待原车 QtCar 桥接组件加载后自动生效"
                }
            } else {
                "已恢复原厂服务模式地理围栏限制"
            };
            core.audit("evuios", None, "system", message);
            notify_car_popup(core, format!("✓ EvuiOS · {message}"), "#34d399");
            changed(core);
            Ok(json!({
                "enabled": enabled,
                "native_plugin": core.vehicle.has_native_plugin() || core.cfg.dev,
                "message": message,
            }))
        }
        "system.car_popup" => {
            only_in_car("向车机屏幕发送原生弹窗")?;
            let snap = core.vehicle.snapshot();
            if snap.is_driving() || (snap.connected && !snap.is_stationary_safe(Instant::now())) {
                return Err("请先挂入 P 挡并停稳后再发送原车弹窗".into());
            }
            let msg: String = get(&p, "message")?;
            let color = p["color"].as_str().unwrap_or("#e2e8f0").trim().to_owned();
            if !(color.len() == 7 && color.starts_with('#') && color.bytes().skip(1).all(|b| b.is_ascii_hexdigit())) {
                return Err("弹窗颜色格式应为 #RRGGBB".into());
            }
            let popup = p["popup"].as_bool().unwrap_or(true);
            if msg.trim().is_empty() {
                return Err("弹窗内容不能为空".into());
            }
            core.audit("evuios", None, "system", "向原车中控屏发送了原生提示弹窗");
            if use_sim_resources(core) {
                tracing::info!(message = %msg, color = %color, popup, "simulated Tesla native popup");
                Ok(json!({"sent": true, "simulated": true}))
            } else {
                let sent = evuios_vehicle::bus::display_message(&core.cfg.system_root, &msg, &color, popup).await;
                Ok(json!({"sent": sent, "simulated": false}))
            }
        }
        "system.restart" => {
            only_in_car("重启车机")?;
            if p["confirmed"] != true {
                return Err("请先确认后再执行重启操作".into());
            }
            let target: String = get(&p, "target")?;
            if target != "evuios" && core.vehicle.snapshot().connected && !core.vehicle.is_stationary_safe() {
                return Err("请先挂入 P 挡并停稳".into());
            }
            match target.as_str() {
                "evuios" => {
                    core.audit("evuios", None, "system", "手动重启 EvuiOS 服务");
                    core.audit_log().flush();
                    core.restart.notify_one();
                    Ok(json!({"message": "EvuiOS 正在重新启动"}))
                }
                "ui" | "reboot" => {
                    let kind = if target == "ui" { car_system::CarRestartKind::UiReload } else { car_system::CarRestartKind::FullReboot };
                    let note = if target == "ui" { "执行原车界面软重载" } else { "执行车机整机重启" };
                    core.audit("evuios", None, "system", note);
                    core.audit_log().flush();
                    let sys_root = core.cfg.system_root.clone();
                    let message = blocking(move || car_system::execute_car_restart(&sys_root, kind)).await??;
                    Ok(json!({"message": message}))
                }
                _ => Err("不支持的重启目标，可选 evuios、ui 或 reboot".into()),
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
            core.statusbar.notify();
            ok()
        }
        "statusbar.view" => Ok(crate::statusbar::snapshot(core)),
        "statusbar.configure" => {
            crate::statusbar::configure(core, &p)?;
            Ok(crate::statusbar::snapshot(core))
        }
        "statusbar.action" => {
            let action: String = get(&p, "action")?;
            crate::statusbar::execute_action(core, &action, p["arg"].as_str()).await
        }
        "statusbar.restart" => {
            core.statusbar.request_restart();
            ok()
        }
        "statusbar.fullscreen" => {
            core.statusbar.set_fullscreen(get::<bool>(&p, "full")?);
            ok()
        }
        _ => {
            tracing::debug!(method, at = ?Instant::now(), "unknown system call");
            Err(format!("没有接口 {method}"))
        }
    }
}

fn use_sim_resources(core: &Core) -> bool {
    !crate::sys_resources::is_real_car_env(&core.cfg.system_root)
        && (cfg!(not(target_os = "linux")) || core.cfg.dev || core.vehicle.is_connected())
}

/// Non-blocking native Tesla `QtCar` modal popup notification via `com.tesla.CenterDisplayDbus.displayMessage`.
/// Silently no-ops outside a real car environment or whenever the vehicle is driving / not confirmed parked.
/// Force-stop a single app's background processes/plugins and close its UI pane without stopping `evuios-daemon`.
pub async fn force_stop_app(core: &Arc<Core>, id: &str) -> Result<String, String> {
    let a = core.apps.get(id).ok_or_else(|| "应用未安装".to_owned())?;
    let name = a.manifest().name.clone();
    let has_native = a.manifest().native.is_some();
    if has_native {
        let _ = core.settings.change(|s| {
            s.background_off.insert(id.to_owned());
        });
    }
    store::halt_programs(core, id).await;
    core.bus.send(To::System, "desk.close_app", json!({"app_id": id}));
    core.audit(id, None, "apps", &format!("强制停止了“{name}”后台服务"));
    changed(core);
    Ok(format!("已强制停止“{name}”（再次打开应用或点重启服务即可恢复）"))
}

/// Force-stop all installed app background services (optionally keeping `evui.remote` so Tailscale/SSH stays reachable).
/// Never stops `evuios-daemon` itself so the EvuiOS desktop remains reachable at all times.
pub async fn kill_all_apps(core: &Arc<Core>, keep_remote: bool) -> Result<Value, String> {
    let mut stopped: Vec<String> = Vec::new();
    for id in core.apps.ids() {
        if keep_remote && id == "evui.remote" {
            continue;
        }
        let Some(a) = core.apps.get(&id) else { continue };
        let has_bg = a.manifest().native.is_some() || a.manifest().plugin.is_some();
        if has_bg {
            if a.manifest().native.is_some() {
                let _ = core.settings.change(|s| {
                    s.background_off.insert(id.clone());
                });
            }
            store::halt_programs(core, &id).await;
            stopped.push(id.clone());
        }
        core.bus.send(To::System, "desk.close_app", json!({"app_id": id}));
    }
    let msg = if keep_remote {
        format!("已强制结束 {} 个应用后台（保留 EvuiOS 与远程服务）", stopped.len())
    } else {
        format!("已强制结束全部 {} 个应用后台（EvuiOS 保持运行）", stopped.len())
    };
    core.audit("evuios", None, "system", &msg);
    notify_car_popup(core, format!("✓ {msg}"), "#34d399");
    changed(core);
    Ok(json!({"stopped": stopped, "count": stopped.len(), "keep_remote": keep_remote, "message": msg}))
}

fn can_show_car_popup(core: &Core) -> bool {
    if !crate::sys_resources::is_real_car_env(&core.cfg.system_root) {
        return false;
    }
    let snap = core.vehicle.snapshot();
    if snap.is_driving() {
        return false;
    }
    let now = Instant::now();
    !snap.connected || snap.is_parked(now) || snap.is_stationary_safe(now)
}

async fn dbus_send_popup_fallback(root: &std::path::Path, msg: &str, color: &str) -> bool {
    let bin = root.join("usr/bin/dbus-send");
    let program = if bin.is_file() {
        bin
    } else if root == std::path::Path::new("/") {
        std::path::PathBuf::from("dbus-send")
    } else {
        return false;
    };
    let clean: String = msg
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .map(|c| match c {
            '<' => '‹',
            '>' => '›',
            other => other,
        })
        .take(600)
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return false;
    }
    let arg_msg = format!("string:{trimmed}");
    let arg_col = format!("string:{color}");
    for extra in [Some("string:popup"), None] {
        let mut cmd = tokio::process::Command::new(&program);
        cmd.args([
            "--system",
            "--dest=com.tesla.CenterDisplayDbus",
            "--type=method_call",
            "--print-reply",
            "--reply-timeout=1200",
            "/CenterDisplayDbus",
            "com.tesla.CenterDisplayDbus.displayMessage",
            &arg_msg,
            &arg_col,
        ]);
        if let Some(mode) = extra {
            cmd.arg(mode);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        if let Ok(Ok(out)) = tokio::time::timeout(std::time::Duration::from_millis(1500), cmd.output()).await
            && out.status.success()
        {
            return true;
        }
    }
    false
}

async fn send_car_popup_inner(root: &std::path::Path, msg: &str, color: &str) -> bool {
    let direct = tokio::time::timeout(
        std::time::Duration::from_millis(1600),
        evuios_vehicle::bus::display_message(root, msg, color, true),
    )
    .await
    .unwrap_or(false);
    if direct {
        return true;
    }
    let fallback = dbus_send_popup_fallback(root, msg, color).await;
    if !fallback {
        tracing::warn!(message = %msg, "CenterDisplayDbus.displayMessage failed (direct + dbus-send fallback)");
    }
    fallback
}

/// Awaited native Tesla `QtCar` modal popup notification via `com.tesla.CenterDisplayDbus.displayMessage`.
/// Use this before process transitions (e.g. OTA `activate` / `roll_back`) so the modal line is guaranteed
/// to land on `QtCar` before the daemon stops.
pub async fn notify_car_popup_sync(core: &Arc<Core>, message: impl Into<String>, color: &'static str) -> bool {
    let msg = message.into();
    if msg.trim().is_empty() {
        return false;
    }
    if !can_show_car_popup(core) {
        tracing::debug!(message = %msg, color, "suppressing native Tesla popup outside parked real car");
        return false;
    }
    let root = core.cfg.system_root.clone();
    send_car_popup_inner(&root, &msg, color).await
}

pub fn notify_car_popup(core: &Arc<Core>, message: impl Into<String>, color: &'static str) {
    let msg = message.into();
    if msg.trim().is_empty() || !can_show_car_popup(core) {
        return;
    }
    let root = core.cfg.system_root.clone();
    tokio::spawn(async move {
        let _ = send_car_popup_inner(&root, &msg, color).await;
    });
}

/// Nothing but the store and the settings may run any more, until the owner says otherwise.
pub async fn hold_back(core: &Arc<Core>, why: &str) {
    *core.safe_mode.lock().unwrap() = Some(why.into());
    let _ = core.settings.change(|s| s.held_back = Some(why.into()));
    let _ = modes::exit_all(core).await;
    let c_skin = core.clone();
    let _ = tokio::task::spawn_blocking(move || car_skin::sync_all(&c_skin)).await;
    core.native.stop_channels();
    core.audit("evuios", None, "system", &format!("{why}，暂停了全部应用"));
    notify_car_popup(core, format!("EvuiOS 已进入安全模式（{why}），已暂停全部应用与换肤保护车机"), "#fbbf24");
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
