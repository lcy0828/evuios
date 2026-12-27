//! Version 1 manifests become version 2. Code is only read: what has to change there needs a person.

use std::path::Path;

use evpkg_spec::MANIFEST_SCHEMA;
use serde_json::{Map, Value, json};

use crate::{Args, Res, pack, read, write};

/// v1 name, v2 name, and why an app would need it.
const CAPS: &[(&str, &str, &str)] = &[
    ("vehicle.telemetry_basic", "vehicle.state", "读取挡位、车速和电量"),
    ("net.internet", "network", "连接服务"),
    ("cap.privacy.vin", "vin", "识别车辆"),
    ("cap.privacy.location", "location", "使用车辆位置"),
    ("cap.privacy.camera_live", "camera.live", "显示实时画面"),
    ("cap.privacy.usb_readonly", "dashcam", "读取记录仪录像"),
    ("cap.body.windows_vent", "body.windows", "控制车窗"),
    ("cap.body.trunks_chargeport", "body.charge_port", "打开充电口"),
    ("cap.body.door_locks", "body.locks", "锁车和解锁"),
    ("cap.system.keep_awake", "keep_awake", "锁车后保持唤醒"),
    ("slot.keep_awake", "keep_awake", "锁车后保持唤醒"),
    ("slot.ota_guard", "ota_block", "暂缓系统升级"),
    ("slot.steering_media", "media_keys", "接收方向盘按键"),
    ("ui.top_capsule", "notify", "显示提醒"),
];

const IN_CODE: &[(&str, &str)] = &[
    ("evuios-bridge", "删掉旧 SDK 的引用，EvuiOS 会自动加载新的"),
    ("/api/v1/", "改用 evuios.call(…)，接口见 docs/API.md"),
    ("window.EvuiOS", "改用 window.evuios"),
    ("EvuiOS.", "改用 evuios."),
    ("setInterval", "如果是在轮询车辆状态，改用 evuios.vehicle.onChange(…)"),
    ("tesla-v12-oem.css", "改为 /sdk/v1/evuios.css"),
    ("localStorage", "重要数据改用 evuios.storage，浏览器数据可能随重启丢失"),
];

pub fn convert(old: &Value) -> (Value, Vec<String>) {
    let mut notes = Vec::new();
    let text = |k: &str| old[k].as_str().unwrap_or_default().to_owned();
    let mut new = Map::new();
    new.insert("schema".into(), json!(MANIFEST_SCHEMA));
    for k in ["app_id", "version", "name", "author", "summary", "category"] {
        if old[k].is_string() {
            new.insert(k.into(), old[k].clone());
        }
    }
    new.insert("platform".into(), json!({"api": 1}));
    if let Some(t) = old["theme_tokens"].as_object() {
        new.insert("theme".into(), json!(t));
    }
    let entry = old["entry_url"].as_str().unwrap_or_default();
    if let Some(page) = entry.strip_prefix("local://") {
        let mut ui = json!({"entry": page});
        match old["driving_policy"].as_str() {
            Some("park_only") => ui["driving"] = json!("park_only"),
            Some("park_only_video") => ui["driving"] = json!("video_park_only"),
            _ => {}
        }
        new.insert("ui".into(), ui);
    } else if entry.starts_with("http") {
        notes.push(format!("应用直接打开网站 {entry}。v2 的应用要有自己的页面；想要一个图标的话，在页面里用 shortcut.put 加"));
    }
    let mut required: Vec<Value> = Vec::new();
    for p in old["capabilities"].as_array().into_iter().flatten() {
        let name = p.as_str().unwrap_or_default();
        match CAPS.iter().find(|(o, ..)| name == *o) {
            Some((_, cap, why)) if !required.iter().any(|r| r["cap"] == *cap) => {
                required.push(json!({"cap": cap, "reason": why}));
            }
            Some(_) => {}
            None => notes.push(format!("权限 {name} 没有对应项，请查看 docs/API.md")),
        }
    }
    let domains: Vec<Value> = old["egress_domains"].as_array().cloned().unwrap_or_default();
    if !domains.is_empty() {
        if !required.iter().any(|r| r["cap"] == "network") {
            required.push(json!({"cap": "network", "reason": "连接服务"}));
        }
        new.insert("network".into(), json!({"domains": domains}));
    }
    if !required.is_empty() {
        notes.push("请逐条核对 permissions 里的用途说明，车主安装时会看到".into());
        new.insert("permissions".into(), json!({"required": required}));
    }
    let settings: Vec<Value> = old["declarative_ui"].as_array().into_iter().flatten().filter_map(|s| {
        let mut n = json!({"key": s["key"], "title": s["title"], "default": s["default_value"]});
        if s["subtitle"].is_string() {
            n["subtitle"] = s["subtitle"].clone();
        }
        match s["control"].as_str()? {
            "toggle" => n["control"] = json!("toggle"),
            "segment" => (n["control"], n["options"]) = (json!("select"), s["options"].clone()),
            _ => return None,
        }
        Some(n)
    }).collect();
    if !settings.is_empty() {
        new.insert("settings".into(), json!(settings));
    }
    if old["kind"] == "system_switch" {
        notes.push("后台脚本不再支持，请改写成插件（evpkg new --with plugin）".into());
    }
    new.insert("store".into(), json!({"description": text("description"), "changelog": text("changelog")}));
    (new.into(), notes)
}

fn scan(dir: &Path, notes: &mut Vec<String>) {
    for (name, body) in evuios_scanner::list_folder(dir).unwrap_or_default() {
        if ![".html", ".js", ".ts", ".css", ".mjs"].iter().any(|e| name.ends_with(e)) {
            continue;
        }
        let body = String::from_utf8_lossy(&body.read().unwrap_or_default()).into_owned();
        for (old, hint) in IN_CODE {
            if let Some(n) = body.lines().position(|l| l.contains(old)) {
                notes.push(format!("{name}:{} 用到 {old}：{hint}", n + 1));
            }
        }
    }
}

pub fn run(a: &Args) -> Res {
    let dir = a.dir();
    let file = dir.join("evpkg.json");
    let raw = read(&file)?;
    let old: Value = serde_json::from_slice(&raw).map_err(|e| format!("evpkg.json：{e}"))?;
    if old["schema"] == MANIFEST_SCHEMA {
        return Err("已经是 v2 格式".into());
    }
    let (new, mut notes) = convert(&old);
    write(&dir.join("evpkg.v1.json"), &raw)?;
    write(&file, serde_json::to_vec_pretty(&new).map_err(|e| e.to_string())?)?;
    scan(&dir, &mut notes);
    println!("已转换，原文件保存为 evpkg.v1.json（完成后请删除）");
    for n in notes {
        println!("  - {n}");
    }
    pack::check_dir(&dir, None).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_1_app_becomes_a_valid_version_2_app() {
        let old = json!({"schema": "evuios-evpkg/v1", "app_id": "community.xyz", "version": "1.0.0", "name": "X", "entry_url": "local://index.html",
            "driving_policy": "allow_in_drive", "capabilities": ["vehicle.telemetry_basic", "net.internet", "whatever"], "egress_domains": ["api.example.com"]});
        let (new, notes) = convert(&old);
        let m = evpkg_spec::Manifest::parse(new.to_string().as_bytes()).unwrap();
        m.validate(false, &evuios_api::rules::check).unwrap();
        assert_eq!(m.driving(), evpkg_spec::DrivingRule::Allowed);
        assert!(m.names("api.example.com"));
        assert!(notes.iter().any(|n| n.contains("whatever")));
    }
}
