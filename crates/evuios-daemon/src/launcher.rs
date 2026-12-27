//! Icons on the car's own app drawer: one per app with a page, and one per website an app added.

use std::fs;
use std::path::Path;

use evpkg_spec::{DrivingRule, Manifest, is_valid_app_id};
use serde_json::json;

use crate::http::{escape_html, script_json};
use crate::state::Shortcut;

const TESLA_WEBAPP_ROOTS: [&str; 2] = [
    "/run/appstore/merged-webapps",
    "/usr/tesla/UI/assets/web-apps",
];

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

/// The car shows an icon as large as it is and leaves the space around it to the picture: its own fill the
/// middle 82 of 160 points. One that goes to the edges is twice as large as all the others.
const SIDE: usize = 160;
const FILLED: usize = 82;
const CORNER: f32 = 18.0;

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

/// Generate a crisp 160×160 rounded-squircle RGBA PNG icon without external image dependencies.
fn render_squircle_icon_png(rgb: (u8, u8, u8)) -> Vec<u8> {
    const W: u32 = 160;
    const H: u32 = 160;
    let mut raw = Vec::with_capacity((H * W * 4) as usize);

    for y in 0..H {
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

/// The car takes the file for one byte per letter before it reads it, so anything but plain ASCII comes out
/// as nonsense. Written as an escape, the same letter goes through.
fn ascii_json(v: &serde_json::Value) -> String {
    let mut out = String::new();
    for c in serde_json::to_string_pretty(v).unwrap_or_default().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            c.encode_utf16(&mut [0; 2]).iter().for_each(|u| out.push_str(&format!("\\u{u:04x}")));
        }
    }
    out
}

/// The address ends up inside double quotes in a shell script.
fn shell_safe(url: &str) -> String {
    url.replace('\\', "%5C").replace('"', "%22").replace('$', "%24").replace('`', "%60").replace('!', "%21")
}

fn write(i: &Icon<'_>, roots: &[&Path]) {
    let url = shell_safe(i.url);
    let webapp = json!({ i.id: {
        "title": i.title, "url": url, "platforms": ["ice", "infoz", "krk2e"], "useBrowserDeepLink": false,
        // From an app the owner can get to any website. What the app itself may do there is decided elsewhere.
        "allowedUrls": ["^https?://.*"],
        "showLoading": false, "iconImage": "./icon.png", "buttonImage": "", "showInLauncher": true,
        "appIconIsVisibleExpression": "{true}", "allowInDrive": i.in_drive, "canMaximizeAppWindow": true,
        "showAppWindowTopBar": true, "appWindowDefaultOpensToMaximized": false, "appWindowDefaultOpensToWindowed": true,
        "isBackgroundMainlyDark": true, "appWindowBackgroundColorDefinition": "#111215 #111215 #111215",
        "verticalOffsetForTopAppWindowBar": 60, "allowedWithBaseConnectivity": true, "zoom": {"default": 0.0}
    }});
    let webapp = ascii_json(&webapp);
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
            let _ = fs::write(dir.join("webapp.json"), &webapp);
            let _ = fs::write(dir.join("config"), &config);
            let _ = fs::write(dir.join("websocket.json"), ws);
            let _ = fs::write(dir.join("icon.png"), drawer.as_ref().unwrap_or(&i.png));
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

/// `app_dir`: where the package is unpacked, for its own icon.
pub fn put_app(m: &Manifest, app_dir: &Path, port: u16) {
    put_app_in(m, app_dir, port, &car_roots());
}

fn put_app_in(m: &Manifest, app_dir: &Path, port: u16, roots: &[&Path]) {
    if m.ui.is_none() || !is_valid_app_id(&m.app_id) {
        return;
    }
    // The car's own launcher cannot show SVG; `evpkg pack` puts a PNG next to it.
    let own = m.icon.as_ref().and_then(|i| fs::read(app_dir.join(evpkg_spec::icon_png_path(i))).ok()).filter(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"));
    let png = own.unwrap_or_else(|| render_squircle_icon_png(accent(&m.app_id)));
    let url = format!("http://127.0.0.1:{port}/open/{}", m.app_id);
    write(&Icon { id: &app_icon(&m.app_id), title: &m.name, url: &url, in_drive: true, png }, roots);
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
        assert_eq!(v["evui.trips"]["title"], "行程");
        assert!(fs::read(tmp.join("evui.trips/webapp.json")).unwrap().is_ascii());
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
        assert_eq!((i.width, i.height, i.color_type), (160, 160, png::ColorType::Rgba));
        let all: Vec<_> = (0..160 * 160).filter(|p| raw[p * 4 + 3] > 24).map(|p| (p % 160, p / 160)).collect();
        let x = || all.iter().map(|p| p.0);
        let y = || all.iter().map(|p| p.1);
        [x().min().unwrap(), x().max().unwrap(), y().min().unwrap(), y().max().unwrap()]
    }

    #[test]
    fn every_icon_is_as_large_as_the_cars_own() {
        let full = [39, 120, 39, 120];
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
}
