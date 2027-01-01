//! Icons on the car's own app drawer: one per app with a page, and one per website an app added.
//! Also periodically reconciles writable launcher roots so dropped or corrupted entries heal automatically.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evpkg_spec::{DrivingRule, Manifest, is_valid_app_id};
use serde::Serialize;
use serde_json::{Value, json};

use crate::core::Core;
use crate::http::{escape_html, script_json};
use crate::state::Shortcut;

const TESLA_WEBAPP_ROOTS: [&str; 2] = [
    "/run/appstore/merged-webapps",
    "/usr/tesla/UI/assets/web-apps",
];

/// How often EvuiOS verifies that its app-drawer icons are still intact in writable launcher roots.
pub const RECONCILE_EVERY: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReconcileReport {
    pub checked_at: u64,
    pub writable_roots: usize,
    pub expected: usize,
    pub intact: usize,
    pub repaired: Vec<String>,
    pub skipped_foreign: Vec<String>,
}

#[derive(Default)]
struct HealthInner {
    last: Option<ReconcileReport>,
    total_repaired: u64,
    last_repaired_at: Option<u64>,
    last_repaired: Vec<String>,
}

/// Live health of EvuiOS's entries in the car's app drawer.
#[derive(Default)]
pub struct Health(Mutex<HealthInner>);

impl Health {
    pub fn record(&self, r: &ReconcileReport) {
        let mut g = self.0.lock().unwrap();
        if !r.repaired.is_empty() {
            g.total_repaired += r.repaired.len() as u64;
            g.last_repaired_at = Some(r.checked_at);
            g.last_repaired = r.repaired.clone();
        }
        g.last = Some(r.clone());
    }

    pub fn view(&self) -> Value {
        let g = self.0.lock().unwrap();
        json!({
            "last": g.last,
            "total_repaired": g.total_repaired,
            "last_repaired_at": g.last_repaired_at,
            "last_repaired": g.last_repaired,
        })
    }
}

fn accent(app_id: &str) -> (u8, u8, u8) {
    let h = app_id.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
    [(79, 70, 229), (13, 148, 136), (147, 51, 234), (234, 88, 12)][h as usize % 4]
}

fn encode(side: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, side, side);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().ok()?;
    w.write_image_data(rgba).ok()?;
    w.finish().ok()?;
    Some(out)
}

/// Tesla V12 (2026.26+) native app-drawer icons (`icon_apple_music.png`, `tesla.vohico`, `tesla.fsd`)
/// use a 180×180 RGBA canvas with the visible glyph centered at ~84–88 px (47–49%), leaving generous
/// transparent padding around it. A 160×160 or full-bleed PNG gets scaled up and looks oversized.
const SIDE: usize = 180;
const FILLED: usize = 84;
const CORNER: f32 = 19.0;

/// The picture of an app, which may be any PNG, made to look like the car's own icons.
fn for_the_drawer(own: &[u8]) -> Option<Vec<u8>> {
    let mut d = png::Decoder::new_with_limits(std::io::Cursor::new(own), png::Limits { bytes: 32 << 20 });
    d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = d.read_info().ok()?;
    if r.info().width.max(r.info().height) > 2048 {
        return None;
    }
    let mut raw = vec![0; r.output_buffer_size()?];
    let i = r.next_frame(&mut raw).ok()?;
    let (w, h) = (i.width as usize, i.height as usize);
    let of: fn(&[u8]) -> [f32; 4] = match i.color_type {
        png::ColorType::Rgba => |p| [p[0], p[1], p[2], p[3]].map(f32::from),
        png::ColorType::GrayscaleAlpha => |p| [p[0], p[0], p[0], p[1]].map(f32::from),
        _ => return None,
    };
    let n = i.color_type.samples();
    let at = |x: usize, y: usize| of(&raw[y * i.line_size + x * n..]);

    // Without the empty space it brings along, so that all come out the same size.
    let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if at(x, y)[3] > 24.0 {
                (left, top, right, bottom) = (left.min(x), top.min(y), right.max(x + 1), bottom.max(y + 1));
            }
        }
    }
    if right <= left {
        return None;
    }
    let step = (right - left).max(bottom - top) as f32 / FILLED as f32;
    let start = |a: usize, b: usize| (a + b) as f32 / 2.0 - step * FILLED as f32 / 2.0;
    let (x0, y0) = (start(left, right), start(top, bottom));
    // Which points of the picture one of ours covers, and how much of each.
    let covered = |from: f32, len: usize| {
        let to = from + step;
        (from.floor() as i64..to.ceil() as i64).filter_map(move |p| {
            let part = (to.min(p as f32 + 1.0) - from.max(p as f32)).max(0.0);
            usize::try_from(p).ok().filter(|p| *p < len).map(|p| (p, part))
        })
    };
    let mut out = vec![0u8; SIDE * SIDE * 4];
    let margin = (SIDE - FILLED) / 2;
    let half = FILLED as f32 / 2.0;
    for y in 0..FILLED {
        for x in 0..FILLED {
            let mut sum = [0f32; 4];
            for (py, dy) in covered(y0 + y as f32 * step, h) {
                for (px, dx) in covered(x0 + x as f32 * step, w) {
                    let [r, g, b, a] = at(px, py);
                    let k = a * dx * dy;
                    sum = [sum[0] + r * k, sum[1] + g * k, sum[2] + b * k, sum[3] + k];
                }
            }
            let out_of = |v: usize| ((v as f32 + 0.5 - half).abs() - (half - CORNER)).max(0.0);
            let round = (CORNER + 0.5 - out_of(x).hypot(out_of(y))).clamp(0.0, 1.0);
            let k = ((y + margin) * SIDE + x + margin) * 4;
            for c in 0..3 {
                out[k + c] = (sum[c] / sum[3].max(f32::MIN_POSITIVE)).round() as u8;
            }
            out[k + 3] = (sum[3] / (step * step) * round).round() as u8;
        }
    }
    encode(SIDE as u32, &out)
}

/// Generate a crisp 180×180 rounded-squircle RGBA PNG icon matching Tesla's native 84×84 optical fill.
fn render_squircle_icon_png(rgb: (u8, u8, u8)) -> Vec<u8> {
    const W: u32 = SIDE as u32;
    let center = (SIDE as f32 - 1.0) / 2.0; // 89.5
    let half = FILLED as f32 / 2.0; // 42.0
    let inner = half - CORNER; // 23.0
    let mut raw = Vec::with_capacity(SIDE * SIDE * 4);

    for y in 0..SIDE {
        for x in 0..SIDE {
            let ox = ((x as f32 - center).abs() - inner).max(0.0);
            let oy = ((y as f32 - center).abs() - inner).max(0.0);
            let dist = ox.hypot(oy);
            let alpha_cov = (CORNER + 0.5 - dist).clamp(0.0, 1.0);
            if alpha_cov <= 0.0 {
                raw.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let cx = (x as f32 - center).abs();
                let cy = (y as f32 - center).abs();
                let ring = (cx.hypot(cy) - 16.0).abs() < 3.4 || (cx < 4.5 && cy < 4.5);
                if ring {
                    raw.extend_from_slice(&[246, 248, 252, (alpha_cov * 255.0).round() as u8]);
                } else {
                    let t = ((y as f32 - (center - half)) / FILLED as f32).clamp(0.0, 1.0);
                    let r = ((rgb.0 as f32) * (1.08 - 0.24 * t)).clamp(0.0, 255.0) as u8;
                    let g = ((rgb.1 as f32) * (1.08 - 0.24 * t)).clamp(0.0, 255.0) as u8;
                    let b = ((rgb.2 as f32) * (1.08 - 0.24 * t)).clamp(0.0, 255.0) as u8;
                    raw.extend_from_slice(&[r, g, b, (alpha_cov * 255.0).round() as u8]);
                }
            }
        }
    }

    encode(W, &raw).unwrap_or_default()
}

/// In every folder that we have made: what somebody else has put there is not ours to change.
const OURS: &str = "evuios";

/// In a name for the car's launcher, which seems to take only small letters and lines, with one dot in
/// between. No app has two lines in a row in its id, so that is how everything else begins.
fn spelled(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'a'..=b'z' => out.push(b.into()),
            b'-' if !out.ends_with('-') => out.push('-'),
            _ => out.extend(['-', '-', char::from(b'a' + (b >> 4)), char::from(b'a' + (b & 15))]),
        }
    }
    out
}

fn app_icon(app_id: &str) -> String {
    app_id.split('.').map(spelled).collect::<Vec<_>>().join(".")
}

/// `w` cannot follow two lines anywhere else, so no app has an icon of that name.
pub fn shortcut_icon(app_id: &str, id: &str) -> String {
    format!("{}--web-{}", app_icon(app_id), spelled(id))
}

struct Icon<'a> {
    id: &'a str,
    title: &'a str,
    url: &'a str,
    in_drive: bool,
    png: Vec<u8>,
}

/// Pure-ASCII fallback title for `webapp.json`.
///
/// Tesla's QtCar reads `webapp.json` as Latin-1/ASCII and loads localized UTF-8 titles from
/// `webappLocData_zh-CN.json` (matching native Chinese apps such as `tesla.vohico` and
/// `tesla.cncustomerboarding`). Putting Chinese or `\uXXXX` directly in `webapp.json` without
/// `webappLocData_zh-CN.json` causes garbled text in the car's app drawer.
fn ascii_fallback_title(icon_id: &str, title: &str) -> String {
    match icon_id {
        "evui.connect" => return "EVUI Connect".into(),
        "evui.sentry-viewer" => return "Sentry Viewer".into(),
        "evui.hotspot" => return "Car Hotspot".into(),
        "evui.files" => return "Evui Files".into(),
        "evui.remote" => return "Evui Remote".into(),
        "evui.store" => return "Evui Store".into(),
        "evui.automation" => return "Automation".into(),
        "evui.trips" => return "Trips".into(),
        _ => {}
    }
    let clean: String = title
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !clean.is_empty() {
        clean
    } else {
        let slug = icon_id.rsplit('.').next().unwrap_or("App").replace('-', " ");
        let mut chars = slug.chars();
        match chars.next() {
            Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
            None => "EvuiOS App".into(),
        }
    }
}

/// Standard UTF-8 `webappLocData_<locale>.json` matching Tesla's native CN web-apps.
fn loc_json(icon_id: &str, title: &str) -> String {
    serde_json::to_string_pretty(&json!({ icon_id: { "title": title } })).unwrap_or_default()
}

/// Check that a PNG file on disk matches our current 180×180 drawer canvas size.
fn png_matches_drawer_size(path: &Path) -> bool {
    let Ok(hdr) = fs::read(path) else { return false };
    if hdr.len() < 24 || !hdr.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let w = u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
    let h = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
    w == SIDE as u32 && h == SIDE as u32
}

/// The address ends up inside double quotes in a shell script.
fn shell_safe(url: &str) -> String {
    url.replace('\\', "%5C").replace('"', "%22").replace('$', "%24").replace('`', "%60").replace('!', "%21")
}

fn write(i: &Icon<'_>, roots: &[&Path]) {
    let url = shell_safe(i.url);
    let ascii_title = ascii_fallback_title(i.id, i.title);
    let webapp = json!({ i.id: {
        "title": ascii_title, "url": url, "platforms": ["ice", "infoz", "krk2e"], "useBrowserDeepLink": false,
        // From an app the owner can get to any website. What the app itself may do there is decided elsewhere.
        "allowedUrls": ["^https?://.*"],
        "showLoading": false, "iconImage": "./icon.png", "buttonImage": "", "showInLauncher": true,
        "appIconIsVisibleExpression": "{true}", "allowInDrive": i.in_drive, "canMaximizeAppWindow": true,
        "showAppWindowTopBar": true, "appWindowDefaultOpensToMaximized": false, "appWindowDefaultOpensToWindowed": true,
        "isBackgroundMainlyDark": true, "appWindowBackgroundColorDefinition": "#111215 #111215 #111215",
        "verticalOffsetForTopAppWindowBar": 60, "allowedWithBaseConnectivity": true, "zoom": {"default": 0.0}
    }});
    let webapp = serde_json::to_string_pretty(&webapp).unwrap_or_default();
    let zh_loc = loc_json(i.id, i.title);
    let en_loc = loc_json(i.id, &ascii_title);
    let drawer = for_the_drawer(&i.png);
    let config = format!(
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
        id = i.id,
    );
    let ws = br#"{"allowed":["AppFinishedLoading","VehicleInfo","DayModeChanged","VehicleShiftStateChanged"]}"#;
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"0;url={}\"></head>\
         <body style=\"background:#111215\"><script>location.replace({});</script></body></html>",
        escape_html(&url),
        script_json(&json!(url))
    );
    for root in roots.iter().filter(|r| r.is_dir()) {
        let dir = root.join(i.id);
        if dir.exists() && !dir.join(OURS).exists() {
            tracing::warn!(icon = i.id, "somebody else has an icon of that name");
            continue;
        }
        if fs::create_dir_all(dir.join("http")).is_ok() && fs::write(dir.join(OURS), "").is_ok() {
            let drawer_png = drawer
                .clone()
                .unwrap_or_else(|| render_squircle_icon_png((59, 130, 246)));
            let _ = fs::write(dir.join("webapp.json"), &webapp);
            for loc in ["webappLocData_zh-CN.json", "webappLocData_zh-HK.json", "webappLocData_zh-TW.json", "webappLocData_zh-US.json"] {
                let _ = fs::write(dir.join(loc), &zh_loc);
            }
            let _ = fs::write(dir.join("webappLocData_en.json"), &en_loc);
            let _ = fs::write(dir.join("config"), &config);
            let _ = fs::write(dir.join("websocket.json"), ws);
            let _ = fs::write(dir.join("icon.png"), &drawer_png);
            let _ = fs::write(dir.join("store_icon.png"), &i.png);
            let _ = fs::write(dir.join("http/index.html"), &html);
        }
    }
}

/// The installer looks after the same ones.
fn car_roots() -> Vec<&'static Path> {
    static ELSEWHERE: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| std::env::var("EVUIOS_ICON_ROOTS").ok());
    match &*ELSEWHERE {
        Some(all) => all.split_whitespace().map(Path::new).collect(),
        None => TESLA_WEBAPP_ROOTS.iter().map(Path::new).collect(),
    }
}

/// Default Tesla app-drawer icon visibility when the owner has not set an explicit override.
/// Keeps the car's bottom drawer clean: only core driving apps (`evui.connect`, `evui.sentry-viewer`)
/// and user-installed third-party apps appear on the car launcher by default; utility/config apps
/// (`evui.store`, `evui.files`, `evui.hotspot`, `evui.remote`) live inside EvuiOS/Settings/StatusBar
/// unless pinned to the car drawer by the owner.
pub fn default_has_icon(core: &Core, app_id: &str) -> bool {
    if core.is_app_hidden(app_id) || core.preinstalled.is_in_settings(app_id) {
        return false;
    }
    !matches!(app_id, "evui.store" | "evui.files")
}

/// Whether `m` should currently have an icon in Tesla's own app drawer.
pub fn wants_icon(core: &Core, m: &Manifest) -> bool {
    if m.ui.is_none() || !is_valid_app_id(&m.app_id) || core.is_app_hidden(&m.app_id) {
        return false;
    }
    if let Some(explicit) = core.settings.read(|s| s.launcher_icons.get(&m.app_id).copied()) {
        return explicit;
    }
    if m.is_iconless_instant() {
        return false;
    }
    default_has_icon(core, &m.app_id)
}

/// Validate that a custom PNG can be decoded and normalized cleanly for Tesla's app drawer
/// (rejecting corrupt IDAT streams or 100% transparent images before saving).
pub fn validate_drawer_png(bytes: &[u8]) -> Result<(), String> {
    if for_the_drawer(bytes).is_some() {
        Ok(())
    } else {
        Err("图标 PNG 无法解码或画面完全透明，请换一张不透明或带图案的 PNG 图标".into())
    }
}

/// `app_dir`: where the package is unpacked, for its own icon.
pub fn put_app(m: &Manifest, app_dir: &Path, port: u16) {
    put_app_in_custom(m, app_dir, port, &car_roots(), None, None);
}

/// Write an app's Tesla drawer icon honoring any owner-configured custom title & custom drawer PNG.
pub fn put_app_for_core(core: &Core, m: &Manifest, app_dir: &Path) {
    if core.settings.read(|s| s.statusbar.stealth_clean_mode) {
        return;
    }
    let custom_title = core
        .settings
        .read(|s| s.appearance.launcher_titles.get(&m.app_id).cloned())
        .filter(|t| !t.trim().is_empty());
    let custom_icon = crate::car_skin::custom_drawer_icon_path(core, &m.app_id);
    let has_custom = custom_icon.is_file();
    put_app_in_custom(
        m,
        app_dir,
        core.port(),
        &car_roots(),
        custom_title.as_deref(),
        has_custom.then_some(custom_icon.as_path()),
    );
}

#[cfg(test)]
fn put_app_in(m: &Manifest, app_dir: &Path, port: u16, roots: &[&Path]) {
    put_app_in_custom(m, app_dir, port, roots, None, None);
}

fn resolve_source_icon_png(m: &Manifest, app_dir: &Path, custom_png_path: Option<&Path>) -> Vec<u8> {
    let custom_png = custom_png_path
        .and_then(|p| fs::read(p).ok())
        .filter(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"));
    let own = custom_png.or_else(|| {
        m.icon
            .as_ref()
            .and_then(|i| fs::read(app_dir.join(evpkg_spec::icon_png_path(i))).ok())
            .filter(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"))
    });
    own.unwrap_or_else(|| render_squircle_icon_png(accent(&m.app_id)))
}

fn put_app_in_custom(
    m: &Manifest,
    app_dir: &Path,
    port: u16,
    roots: &[&Path],
    custom_title: Option<&str>,
    custom_png_path: Option<&Path>,
) {
    if m.ui.is_none() || !is_valid_app_id(&m.app_id) {
        return;
    }
    let png = resolve_source_icon_png(m, app_dir, custom_png_path);
    let title = custom_title.filter(|t| !t.trim().is_empty()).unwrap_or(&m.name);
    let url = format!("http://127.0.0.1:{port}/open/{}", m.app_id);
    write(&Icon { id: &app_icon(&m.app_id), title, url: &url, in_drive: true, png }, roots);
}

pub fn put_shortcut(app_id: &str, s: &Shortcut, port: u16) {
    put_shortcut_in(app_id, s, port, &car_roots());
}

fn put_shortcut_in(app_id: &str, s: &Shortcut, port: u16, roots: &[&Path]) {
    let hex = |i: usize| s.color.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(90);
    let png = render_squircle_icon_png((hex(1), hex(3), hex(5)));
    // Where the site is shown right here and not in a window of ours, only the car can keep to it.
    let in_drive = s.driving != DrivingRule::ParkOnly;
    write(&Icon { id: &shortcut_icon(app_id, &s.id), title: &s.title, url: &format!("http://127.0.0.1:{port}/go/{app_id}/{}", s.id), in_drive, png }, roots);
}

pub fn remove_shortcut(app_id: &str, id: &str) {
    let icon = shortcut_icon(app_id, id);
    remove_in(&car_roots(), |name| name == icon);
}

/// An app's icon and all icons it added.
pub fn remove_app(app_id: &str) {
    let (icon, added) = (app_icon(app_id), shortcut_icon(app_id, ""));
    remove_in(&car_roots(), |name| name == icon || name.starts_with(&added));
}

fn remove_in(roots: &[&Path], which: impl Fn(&str) -> bool) {
    for e in roots.iter().flat_map(|r| fs::read_dir(r).into_iter().flatten().flatten()) {
        if e.path().join(OURS).exists() && e.file_name().to_str().is_some_and(&which) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// Version 1 did not mark its icons. They were named like the apps.
pub fn remove_old(app_id: &str) {
    if is_valid_app_id(app_id) && !app_id.starts_with("tesla.") && !matches!(app_id, "appstore.hub" | "evuios.hub") {
        car_roots().iter().for_each(|r| drop(fs::remove_dir_all(r.join(app_id))));
    }
}

fn is_writable_dir(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let Ok(cpath) = CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: valid NUL-terminated path passed to POSIX `access(2)`.
    unsafe { libc::access(cpath.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

fn non_empty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn icon_files_intact(dir: &Path, require_ours: bool) -> bool {
    if !dir.is_dir() {
        return false;
    }
    if require_ours && !dir.join(OURS).is_file() {
        return false;
    }
    non_empty_file(&dir.join("webapp.json"))
        && non_empty_file(&dir.join("config"))
        && non_empty_file(&dir.join("icon.png"))
        && non_empty_file(&dir.join("http/index.html"))
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Flag file persisted under `store_root` so boot scripts (`run_evuios_on_car.sh`) never
/// re-stage `evuios.hub` into Tesla's app drawer across double-scroll-wheel MCU reboots while
/// True Zero-Trace Stealth Mode is active.
pub fn stealth_flag_path(core: &Core) -> std::path::PathBuf {
    core.cfg.store_root.join("stealth.flag")
}

pub fn sync_stealth_flag(core: &Core, stealth: bool) {
    let p = stealth_flag_path(core);
    if stealth {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&p, b"1\n");
    } else {
        let _ = fs::remove_file(&p);
    }
}

/// Strip `evuios.hub` and every EvuiOS-managed (`OURS`-marked) icon directory from `roots`.
pub fn strip_all_in(roots: &[&Path]) {
    for root in roots {
        let _ = fs::remove_dir_all(root.join("evuios.hub"));
    }
    remove_in(roots, |_| true);
}

/// Verify and repair all expected EvuiOS icons across `roots`. Zero writes when everything is intact.
pub fn reconcile_in(core: &Core, roots: &[&Path]) -> ReconcileReport {
    let writable: Vec<&Path> = roots.iter().copied().filter(|r| is_writable_dir(r)).collect();
    let mut report = ReconcileReport {
        checked_at: core.now(),
        writable_roots: writable.len(),
        ..Default::default()
    };

    let stealth = core.settings.read(|s| s.statusbar.stealth_clean_mode);
    sync_stealth_flag(core, stealth);
    if stealth {
        if !writable.is_empty() {
            strip_all_in(&writable);
        }
        core.launcher.record(&report);
        return report;
    }

    // 1. Main EvuiOS launcher entry (`evuios.hub`), when bundled under `store_root/apps/evuios.hub`.
    let port = core.port();
    let mut expected_ours = std::collections::BTreeSet::new();
    let hub_src = core.cfg.store_root.join("apps/evuios.hub");
    if hub_src.is_dir() {
        report.expected += 1;
        if !writable.is_empty() {
            let mut repaired_here = false;
            let mut all_ok = true;
            for root in &writable {
                let dst = root.join("evuios.hub");
                let port_needle = format!("127.0.0.1:{port}");
                let port_ok = port == 49600
                    || fs::read_to_string(dst.join("webapp.json")).is_ok_and(|s| s.contains(&port_needle));
                let hub_icon_ok = fs::read(hub_src.join("icon.png"))
                    .ok()
                    .is_none_or(|src_b| fs::read(dst.join("icon.png")).ok().as_ref() == Some(&src_b));
                if !icon_files_intact(&dst, false) || !port_ok || !hub_icon_ok {
                    if copy_tree(&hub_src, &dst).is_ok() {
                        if port != 49600 {
                            for rel in ["config", "webapp.json", "http/index.html"] {
                                let p = dst.join(rel);
                                if let Ok(txt) = fs::read_to_string(&p) {
                                    let _ = fs::write(&p, txt.replace("127.0.0.1:49600", &port_needle));
                                }
                            }
                        }
                        if icon_files_intact(&dst, false) {
                            repaired_here = true;
                        } else {
                            all_ok = false;
                        }
                    } else {
                        all_ok = false;
                    }
                }
            }
            if repaired_here {
                report.repaired.push("evuios.hub".into());
            }
            if all_ok {
                report.intact += 1;
            }
        }
    }

    // 2. Installed UI apps (respecting per-app launcher icon preferences & hidden apps).
    let installed = core.apps.snapshot();
    for app in installed.apps.values() {
        let m = app.manifest();
        if m.ui.is_none() || !is_valid_app_id(&m.app_id) {
            continue;
        }
        let icon_id = app_icon(&m.app_id);
        if !wants_icon(core, m) {
            if !writable.is_empty() {
                remove_in(&writable, |name| name == icon_id);
            }
            continue;
        }
        let Some(app_dir) = core.apps.dir(&m.app_id) else { continue };
        expected_ours.insert(icon_id.clone());
        report.expected += 1;
        if writable.is_empty() {
            continue;
        }
        let custom_title = core
            .settings
            .read(|s| s.appearance.launcher_titles.get(&m.app_id).cloned())
            .filter(|t| !t.trim().is_empty());
        let expected_title = custom_title.as_deref().unwrap_or(&m.name);
        let custom_icon = crate::car_skin::custom_drawer_icon_path(core, &m.app_id);
        let has_custom_icon = custom_icon.is_file();
        let expected_src_png = resolve_source_icon_png(m, &app_dir, has_custom_icon.then_some(custom_icon.as_path()));
        let mut need_repair = Vec::new();
        let mut foreign = false;
        for root in &writable {
            let dir = root.join(&icon_id);
            if dir.exists() && !dir.join(OURS).exists() {
                foreign = true;
                continue;
            }
            let title_ok = fs::read_to_string(dir.join("webappLocData_zh-CN.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| v.get(&icon_id)?.get("title")?.as_str().map(|t| t == expected_title))
                .unwrap_or(false)
                && fs::read_to_string(dir.join("webapp.json"))
                    .ok()
                    .is_some_and(|s| s.is_ascii() && !s.contains("\\u"));
            let icon_ok = png_matches_drawer_size(&dir.join("icon.png"))
                && fs::read(dir.join("store_icon.png"))
                    .map(|b| b == expected_src_png)
                    .unwrap_or(false);
            if !icon_files_intact(&dir, true) || !title_ok || !icon_ok {
                need_repair.push(*root);
            }
        }
        if foreign {
            report.skipped_foreign.push(icon_id.clone());
        }
        if !need_repair.is_empty() {
            put_app_in_custom(
                m,
                &app_dir,
                port,
                &need_repair,
                custom_title.as_deref(),
                has_custom_icon.then_some(custom_icon.as_path()),
            );
            if need_repair.iter().all(|r| icon_files_intact(&r.join(&icon_id), true)) {
                report.repaired.push(icon_id.clone());
            }
        }
        if !foreign && writable.iter().all(|r| icon_files_intact(&r.join(&icon_id), true)) {
            report.intact += 1;
        }
    }

    // 3. Web shortcuts registered by apps.
    let shortcuts = core.settings.read(|s| s.shortcuts.clone());
    for (app_id, list) in &shortcuts {
        for s in list {
            let icon_id = shortcut_icon(app_id, &s.id);
            expected_ours.insert(icon_id.clone());
            report.expected += 1;
            if writable.is_empty() {
                continue;
            }
            let mut need_repair = Vec::new();
            let mut foreign = false;
            for root in &writable {
                let dir = root.join(&icon_id);
                if dir.exists() && !dir.join(OURS).exists() {
                    foreign = true;
                    continue;
                }
                let loc_ok = fs::read_to_string(dir.join("webappLocData_zh-CN.json"))
                    .ok()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                    .and_then(|v| v.get(&icon_id)?.get("title")?.as_str().map(|t| t == s.title))
                    .unwrap_or(false);
                if !icon_files_intact(&dir, true) || !loc_ok || !png_matches_drawer_size(&dir.join("icon.png")) {
                    need_repair.push(*root);
                }
            }
            if foreign {
                report.skipped_foreign.push(icon_id.clone());
            }
            if !need_repair.is_empty() {
                put_shortcut_in(app_id, s, port, &need_repair);
                if need_repair.iter().all(|r| icon_files_intact(&r.join(&icon_id), true)) {
                    report.repaired.push(icon_id.clone());
                }
            }
            if !foreign && writable.iter().all(|r| icon_files_intact(&r.join(&icon_id), true)) {
                report.intact += 1;
            }
        }
    }

    // 4. Prune orphaned `OURS`-marked icon directories whose apps/shortcuts are no longer installed.
    if !writable.is_empty() {
        remove_in(&writable, |name| name != "evuios.hub" && !expected_ours.contains(name));
    }

    core.launcher.record(&report);
    report
}

pub fn reconcile(core: &Core) -> ReconcileReport {
    reconcile_in(core, &car_roots())
}

/// Periodic watchdog task that detects and restores dropped OEM app-drawer icons every 5 seconds.
pub async fn run(core: Arc<Core>) {
    if core.cfg.dev {
        return;
    }
    let mut tick = tokio::time::interval(RECONCILE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Give initial startup/activation a brief window before the first pass.
    tick.tick().await;
    loop {
        tick.tick().await;
        if core.is_stopped() {
            continue;
        }
        let c = core.clone();
        let Ok(report) = tokio::task::spawn_blocking(move || reconcile(&c)).await else {
            continue;
        };
        if !report.repaired.is_empty() {
            let list = report.repaired.join("、");
            tracing::info!(repaired = ?report.repaired, "repaired missing OEM launcher icons");
            core.audit("evuios", None, "system", &format!("自动补回丢失的车机桌面图标：{list}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_open_the_shell_and_addresses_cannot_run_commands() {
        let tmp = std::env::temp_dir().join(format!("evuios-launcher-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let roots = [tmp.as_path()];
        let m = json!({"schema": "evuios-evpkg/v2", "app_id": "evui.trips", "version": "1.0.0", "name": "行程", "author": "E",
            "platform": {"api": 1}, "ui": {"entry": "index.html", "driving": "park_only"}});
        let m = Manifest::parse(m.to_string().as_bytes()).unwrap();
        put_app_in(&m, &tmp, 49600, &roots);
        let v: serde_json::Value = serde_json::from_slice(&fs::read(tmp.join("evui.trips/webapp.json")).unwrap()).unwrap();
        assert_eq!(v["evui.trips"]["title"], "Trips");
        let raw_webapp = fs::read_to_string(tmp.join("evui.trips/webapp.json")).unwrap();
        assert!(raw_webapp.is_ascii() && !raw_webapp.contains("\\u"));
        let loc_zh: serde_json::Value = serde_json::from_slice(&fs::read(tmp.join("evui.trips/webappLocData_zh-CN.json")).unwrap()).unwrap();
        assert_eq!(loc_zh["evui.trips"]["title"], "行程");
        assert_eq!(v["evui.trips"]["url"], "http://127.0.0.1:49600/open/evui.trips");

        let s = Shortcut { id: "x".into(), title: "站点".into(), url: "https://a.com/".into(), color: "#112233".into(), driving: DrivingRule::ParkOnly };
        put_shortcut_in("community.sites", &s, 49600, &roots);
        let dir = tmp.join("community.sites--web-x");
        let config = fs::read_to_string(dir.join("config")).unwrap();
        assert!(config.contains("http://127.0.0.1:49600/go/community.sites/x\""), "{config}");
        assert_eq!(shell_safe("https://a.com/$(reboot)`id`\""), "https://a.com/%24(reboot)%60id%60%22");
        let v: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("webapp.json")).unwrap()).unwrap();
        assert_eq!(v["community.sites--web-x"]["allowInDrive"], false);

        // Not made by us, whatever it is called.
        fs::create_dir_all(tmp.join("community.sites--web-y")).unwrap();
        put_shortcut_in("community.sites", &Shortcut { id: "y".into(), ..s }, 49600, &roots);
        assert!(!tmp.join("community.sites--web-y/config").exists());
        remove_in(&roots, |name| name.starts_with("community.sites"));
        assert!(!dir.exists() && tmp.join("community.sites--web-y").exists() && tmp.join("evui.trips").exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    /// First and last column that can be seen, and the same for the rows.
    fn seen(png: &[u8]) -> [usize; 4] {
        let mut r = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let mut raw = vec![0; r.output_buffer_size().unwrap()];
        let i = r.next_frame(&mut raw).unwrap();
        assert_eq!((i.width, i.height, i.color_type), (SIDE as u32, SIDE as u32, png::ColorType::Rgba));
        let all: Vec<_> = (0..SIDE * SIDE).filter(|p| raw[p * 4 + 3] > 24).map(|p| (p % SIDE, p / SIDE)).collect();
        let x = || all.iter().map(|p| p.0);
        let y = || all.iter().map(|p| p.1);
        [x().min().unwrap(), x().max().unwrap(), y().min().unwrap(), y().max().unwrap()]
    }

    #[test]
    fn every_icon_is_as_large_as_the_cars_own() {
        let full = [48, 131, 48, 131];
        assert_eq!(seen(&render_squircle_icon_png((1, 2, 3))), full);
        assert_eq!(seen(&for_the_drawer(&render_squircle_icon_png((1, 2, 3))).unwrap()), full);
        // To the edges, without any see-through part, much smaller than the car's.
        let mut small = Vec::new();
        let mut e = png::Encoder::new(&mut small, 16, 16);
        e.set_color(png::ColorType::Rgb);
        e.write_header().unwrap().write_image_data(&[200; 16 * 16 * 3]).unwrap();
        assert_eq!(seen(&for_the_drawer(&small).unwrap()), full);
        let hub = include_bytes!("../../../apps/evuios.hub/icon.png");
        assert_eq!(seen(hub), full);
        assert!(for_the_drawer(b"\x89PNG\r\n\x1a\nno").is_none());
        assert!(for_the_drawer(&encode(8, &[0; 8 * 8 * 4]).unwrap()).is_none(), "nothing to see");
    }

    #[test]
    fn the_car_understands_the_name_of_every_icon_and_no_two_are_the_same() {
        let apps = ["evui.trips", "community.a", "community.a2", "community.a-2", "community.a-web-x", "c4.a", "cde.a", "c.de-a", "community.adc", "community.a-dc"];
        let sites = ["x", "", "2", "-2", "--", "-", "a.b", "a_b", "A", "a", "新闻", "web-x"];
        let mut all: Vec<_> = apps.iter().map(|a| app_icon(a)).collect();
        all.extend(apps.iter().flat_map(|a| sites.iter().map(|s| shortcut_icon(a, s))));
        for name in &all {
            let (first, second) = name.split_once('.').unwrap();
            let fits = |s: &str| s.starts_with(|c: char| c.is_ascii_lowercase()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
            assert!(fits(first) && fits(second), "{name}");
        }
        let n = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), n);
        assert_eq!((app_icon("evui.trips"), app_icon("community.a2")), ("evui.trips".into(), "community.a--dc".into()));
    }

    #[test]
    fn reconcile_heals_missing_or_corrupted_icons_and_skips_foreign_entries() {
        let base = std::env::temp_dir().join(format!("evuios-reconcile-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let store = base.join("store");
        let run = base.join("run");
        let root_a = base.join("root-a");
        let root_b = base.join("root-b");
        fs::create_dir_all(&root_a).unwrap();
        fs::create_dir_all(&root_b).unwrap();

        // Create bundled evuios.hub template under store/apps/evuios.hub
        let hub_src = store.join("apps/evuios.hub");
        fs::create_dir_all(hub_src.join("http")).unwrap();
        fs::write(hub_src.join("webapp.json"), r#"{"evuios.hub":{"title":"EvuiOS"}}"#).unwrap();
        fs::write(hub_src.join("config"), "#!/bin/bash\n").unwrap();
        fs::write(hub_src.join("icon.png"), render_squircle_icon_png((62, 106, 225))).unwrap();
        fs::write(hub_src.join("http/index.html"), "<html></html>").unwrap();

        let cfg = crate::core::Config {
            bind: "127.0.0.1:49600".parse().unwrap(),
            remote: None,
            store_root: store.clone(),
            run_root: run,
            system_root: base.join("sys"),
            dev: true,
            plugin_host: base.join("host"),
        };
        let core = crate::core::Core::new(cfg);

        // Register a shortcut owned by community.sites and a foreign collision for another shortcut.
        let s_ok = Shortcut { id: "news".into(), title: "新闻".into(), url: "https://example.com".into(), color: "#112233".into(), driving: DrivingRule::Allowed };
        let s_foreign = Shortcut { id: "other".into(), title: "冲突".into(), url: "https://example.com".into(), color: "#223344".into(), driving: DrivingRule::Allowed };
        core.settings.change(|s| {
            s.shortcuts.insert("community.sites".into(), vec![s_ok.clone(), s_foreign.clone()]);
        }).unwrap();
        let foreign_id = shortcut_icon("community.sites", "other");
        fs::create_dir_all(root_a.join(&foreign_id)).unwrap();
        fs::write(root_a.join(&foreign_id).join("keep.txt"), "foreign").unwrap();

        let roots = [root_a.as_path(), root_b.as_path()];
        let r1 = reconcile_in(&core, &roots);
        assert_eq!(r1.writable_roots, 2);
        assert_eq!(r1.expected, 3);
        assert_eq!(r1.intact, 2);
        assert!(r1.repaired.contains(&"evuios.hub".to_string()));
        assert!(r1.repaired.contains(&shortcut_icon("community.sites", "news")));
        assert_eq!(r1.skipped_foreign, vec![foreign_id.clone()]);
        assert!(!root_a.join(&foreign_id).join(OURS).exists());

        // Second pass does nothing when intact.
        let r2 = reconcile_in(&core, &roots);
        assert!(r2.repaired.is_empty());
        assert_eq!(r2.intact, 2);

        // Simulate UI restart or cleanup wiping evuios.hub and truncating a shortcut config.
        fs::remove_dir_all(root_a.join("evuios.hub")).unwrap();
        fs::write(root_b.join(shortcut_icon("community.sites", "news")).join("config"), "").unwrap();

        let r3 = reconcile_in(&core, &roots);
        assert!(r3.repaired.contains(&"evuios.hub".to_string()));
        assert!(r3.repaired.contains(&shortcut_icon("community.sites", "news")));
        assert!(icon_files_intact(&root_a.join("evuios.hub"), false));
        assert!(icon_files_intact(&root_b.join(shortcut_icon("community.sites", "news")), true));
        assert_eq!(core.launcher.view()["total_repaired"], 5);

        let _ = fs::remove_dir_all(&base);
    }
}
