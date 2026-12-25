//! Automatic Tesla App Launcher (`•••` / Dock) Independent Icon Registrar.
//!
//! When an application (`AppKind::WebApp` or `AppKind::Native`) is installed through EvuiOS Store,
//! this module automatically generates a standalone Tesla `ChromiumApp` WebApp entry inside
//! `/run/appstore/merged-webapps/evui.<name>` and `/usr/tesla/UI/assets/web-apps/evui.<name>`
//! so the app appears as its own independent icon in the Tesla App Drawer (and can be pinned to
//! the bottom Dock bar) without having to open EvuiOS Store first.
//! Uninstalling the app automatically removes its Launcher entry.

use std::fs;
use std::io::Write;
use std::path::Path;

use evpkg_spec::{AppKind, DrivingPolicy, EvpkgManifest};
use flate2::Compression;
use flate2::write::ZlibEncoder;

const TESLA_WEBAPP_ROOTS: [&str; 2] = [
    "/run/appstore/merged-webapps",
    "/usr/tesla/UI/assets/web-apps",
];

fn app_accent_rgb(app_id: &str) -> (u8, u8, u8) {
    match app_id {
        "evui.connect" => (62, 106, 225),
        "evui.sentry-viewer" => (217, 119, 6),
        "evui.settings" => (71, 85, 105),
        "evui.toolbox" => (14, 165, 233),
        "evui.amap" => (37, 99, 235),
        "evui.theater" => (225, 29, 72),
        "evui.music-cockpit" => (5, 150, 105),
        _ => {
            let h = app_id.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
            let palette = [
                (79, 70, 229),
                (13, 148, 136),
                (147, 51, 234),
                (234, 88, 12),
            ];
            palette[(h as usize) % palette.len()]
        }
    }
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn png_chunk(tag: &[u8; 4], data: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Generate a crisp 160×160 rounded-squircle RGBA PNG icon without external image dependencies.
fn render_squircle_icon_png(rgb: (u8, u8, u8)) -> Vec<u8> {
    const W: u32 = 160;
    const H: u32 = 160;
    let mut raw = Vec::with_capacity((H * (1 + W * 4)) as usize);

    for y in 0..H {
        raw.push(0); // Filter 0
        for x in 0..W {
            let dx = ((x as f32 - 79.5).abs() - 46.0).max(0.0);
            let dy = ((y as f32 - 79.5).abs() - 46.0).max(0.0);
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > 28.0 {
                raw.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                // Clean inner white geometric emblem
                let cx = (x as f32 - 79.5).abs();
                let cy = (y as f32 - 79.5).abs();
                let ring = ((cx * cx + cy * cy).sqrt() - 26.0).abs() < 5.5
                    || (cx < 7.0 && cy < 7.0);
                if ring {
                    raw.extend_from_slice(&[246, 248, 252, 255]);
                } else {
                    let t = (y as f32) / (H as f32);
                    let r = ((rgb.0 as f32) * (1.08 - 0.25 * t)).clamp(0.0, 255.0) as u8;
                    let g = ((rgb.1 as f32) * (1.08 - 0.25 * t)).clamp(0.0, 255.0) as u8;
                    let b = ((rgb.2 as f32) * (1.08 - 0.25 * t)).clamp(0.0, 255.0) as u8;
                    let a = if dist < 26.5 {
                        255
                    } else {
                        ((28.0 - dist) / 1.5 * 255.0) as u8
                    };
                    raw.extend_from_slice(&[r, g, b, a]);
                }
            }
        }
    }

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    let _ = enc.write_all(&raw);
    let idat = enc.finish().unwrap_or_default();

    let mut png = Vec::with_capacity(idat.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&W.to_be_bytes());
    ihdr.extend_from_slice(&H.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(b"IHDR", &ihdr, &mut png);
    png_chunk(b"IDAT", &idat, &mut png);
    png_chunk(b"IEND", &[], &mut png);
    png
}

pub fn register_standalone_launcher_icon(manifest: &EvpkgManifest, bind_port: u16) {
    let roots: Vec<&Path> = TESLA_WEBAPP_ROOTS.iter().map(Path::new).collect();
    register_standalone_launcher_icon_in_roots(manifest, bind_port, &roots);
}

pub fn register_standalone_launcher_icon_in_roots(
    manifest: &EvpkgManifest,
    bind_port: u16,
    roots: &[&Path],
) {
    if matches!(manifest.kind, AppKind::SystemSwitch | AppKind::Theme) {
        return;
    }
    // Never overwrite stock `tesla.*` or `appstore.hub` directories
    if manifest.app_id.starts_with("tesla.") || manifest.app_id == "appstore.hub" {
        return;
    }

    let start_url = match manifest.entry_url.as_deref() {
        Some(u) if u.starts_with("https://") => u.to_owned(),
        _ => format!("http://127.0.0.1:{bind_port}/app/{}/index.html", manifest.app_id),
    };
    let allow_in_drive = manifest.driving_policy == DrivingPolicy::AllowInDrive;

    let webapp_json = serde_json::to_vec_pretty(&serde_json::json!({
        &manifest.app_id: {
            "title": manifest.name,
            "url": start_url,
            "platforms": ["ice", "infoz", "krk2e"],
            "useBrowserDeepLink": false,
            "allowedUrls": [
                "^http[s]*://127\\.0\\.0\\.1(:[0-9]+)?/.*",
                "^http[s]*://localhost(:[0-9]+)?/.*",
                "^https://.*"
            ],
            "showLoading": false,
            "iconImage": "./icon.png",
            "buttonImage": "",
            "showInLauncher": true,
            "appIconIsVisibleExpression": "{true}",
            "allowInDrive": allow_in_drive,
            "canMaximizeAppWindow": true,
            "showAppWindowTopBar": true,
            "appWindowDefaultOpensToMaximized": false,
            "appWindowDefaultOpensToWindowed": true,
            "isBackgroundMainlyDark": true,
            "appWindowBackgroundColorDefinition": "#111215 #111215 #111215",
            "verticalOffsetForTopAppWindowBar": 60,
            "allowedWithBaseConnectivity": true,
            "zoom": { "default": 0.0 }
        }
    }))
    .unwrap_or_default();

    let config_sh = format!(
        "#!/bin/bash\n\
         export CHROMIUM_CONFIG_INSTANCE_ID=\"{id}\"\n\
         export CHROMIUM_CONFIG_X11_WINDOW_NAME=\"WebApp.{id}\"\n\
         export CHROMIUM_CONFIG_SHOW_ADDRESS_BAR=\"false\"\n\
         export CHROMIUM_CONFIG_STARTING_URL=\"{url}\"\n\
         export CHROMIUM_CONFIG_EXTENSIONS=(\"scrollbar\" \"text-selection\")\n\
         export CHROMIUM_CONFIG_LOCAL_HTTP_DIRECTORY=\"/usr/tesla/UI/assets/web-apps/{id}/http\"\n\
         export CHROMIUM_CONFIG_REQUIRES_WEBSOCKET=\"true\"\n\
         export CHROMIUM_CONFIG_ALLOW_BASE_CONNECTIVITY=\"true\"\n\
         export CHROMIUM_CONFIG_ENABLE_NAVIGATION_GESTURES=\"false\"\n\
         export CHROMIUM_CONFIG_ENABLE_PINCH_TO_ZOOM=\"false\"\n",
        id = manifest.app_id,
        url = start_url
    );

    let ws_json = br#"{"allowed":["AppFinishedLoading","VehicleInfo","DayModeChanged","VehicleShiftStateChanged"]}"#;
    let redirect_html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"0;url={start_url}\"></head>\
         <body style=\"background:#111215;color:#fff;\"><script>location.replace(\"{start_url}\");</script></body></html>"
    );
    let icon_png = render_squircle_icon_png(app_accent_rgb(&manifest.app_id));

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let dir = root.join(&manifest.app_id);
        let http_dir = dir.join("http");
        if fs::create_dir_all(&http_dir).is_ok() {
            let _ = fs::write(dir.join("webapp.json"), &webapp_json);
            let _ = fs::write(dir.join("config"), config_sh.as_bytes());
            let _ = fs::write(dir.join("websocket.json"), ws_json);
            let _ = fs::write(dir.join("icon.png"), &icon_png);
            let _ = fs::write(dir.join("store_icon.png"), &icon_png);
            let _ = fs::write(http_dir.join("index.html"), redirect_html.as_bytes());
        }
    }
}

pub fn unregister_standalone_launcher_icon(app_id: &str) {
    let roots: Vec<&Path> = TESLA_WEBAPP_ROOTS.iter().map(Path::new).collect();
    unregister_standalone_launcher_icon_in_roots(app_id, &roots);
}

pub fn unregister_standalone_launcher_icon_in_roots(app_id: &str, roots: &[&Path]) {
    if app_id.starts_with("tesla.") || app_id == "appstore.hub" || app_id == "evuios.hub" {
        return;
    }
    for root in roots {
        let target = root.join(app_id);
        if target.is_dir() {
            let _ = fs::remove_dir_all(&target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use evpkg_spec::{EVPKG_SCHEMA_V1, StoreMetadata};

    #[test]
    fn registers_and_unregisters_webapp_descriptor_while_skipping_themes() {
        let tmp = std::env::temp_dir().join(format!("evuios-launcher-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let roots = [tmp.as_path()];

        let app_manifest = EvpkgManifest {
            schema: EVPKG_SCHEMA_V1.into(),
            app_id: "evui.toolbox".into(),
            name: "车机工具箱".into(),
            version: "1.0.0".into(),
            author: "EVUI Official".into(),
            summary: "车况监控与保持唤醒".into(),
            category: "tools".into(),
            kind: AppKind::WebApp,
            driving_policy: DrivingPolicy::AllowInDrive,
            provides_slot: None,
            capabilities: BTreeSet::new(),
            egress_domains: vec![],
            entry_url: Some("local://index.html".into()),
            required_entitlement: None,
            declarative_ui: vec![],
            store: StoreMetadata::default(),
            theme_tokens: None,
        };
        register_standalone_launcher_icon_in_roots(&app_manifest, 49600, &roots);
        assert!(tmp.join("evui.toolbox/webapp.json").is_file());
        assert!(tmp.join("evui.toolbox/icon.png").is_file());

        let mut theme_manifest = app_manifest.clone();
        theme_manifest.app_id = "community.theme-dune".into();
        theme_manifest.kind = AppKind::Theme;
        register_standalone_launcher_icon_in_roots(&theme_manifest, 49600, &roots);
        assert!(!tmp.join("community.theme-dune").exists());

        unregister_standalone_launcher_icon_in_roots("evui.toolbox", &roots);
        assert!(!tmp.join("evui.toolbox").exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
