//! What an app gets to see of the car's recordings, and when it hears of new ones. In a test program of
//! its own because the folder of the drive comes from the environment.

mod common;

use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use common::{PAGE, World, manifest, package, split};
use evpkg_spec::Cap;
use evuios_daemon::{dashcam, http};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const LAT: f64 = 31.230_416_7;
const LON: f64 = 121.473_701_2;
const APP: &str = "community.clips";
const HERE: &str = "community--clips.localhost";
const EVENT: &str = "SentryClips/2026-12-18_22-11-54";
const CLIP: &str = "SentryClips/2026-12-18_22-11-54/2026-12-18_22-10-13-front.mp4";
const DRIVE: &str = "SentryClips/2026-12-18_22-11-54/2026-12-18_22-11-13-back.mp4";

/// The message a car writes in front of every picture: version, gear, speed, then where it is.
fn message() -> Vec<u8> {
    let mut m = vec![0x08, 1, 0x10, 1, 0x25];
    m.extend(12.5f32.to_le_bytes());
    for (tag, v) in [(0x59, LAT), (0x61, LON)] {
        m.push(tag);
        m.extend(v.to_le_bytes());
    }
    [&[0x06, 5, m.len() as u8 + 4, 0x42, 0x42, 0x42, 0x69][..], &m, &[0x80]].concat()
}

/// Bigger than what is sent in one go, with a message across each edge.
fn clip() -> Vec<u8> {
    let mut c = [b"\0\0\0\x18ftypmp42\0\0\0\0".as_slice(), &vec![0x11; 400 * 1024]].concat();
    let m = message();
    for at in [100, 128 * 1024 - 20, 256 * 1024 - 3, 256 * 1024 + 40, c.len() - m.len()] {
        c[at..at + m.len()].copy_from_slice(&m);
    }
    c
}

/// A clip that can be read picture by picture: there is one, for a minute, and the message in front of it.
fn film() -> Vec<u8> {
    let sized = |more: usize, content: &[u8]| [&((content.len() + more) as u32).to_be_bytes(), content].concat();
    let boxed = |name: &[u8; 4], content: &[u8]| sized(4, &[name, content].concat());
    let numbers = |n: &[u32]| n.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>();
    let times = boxed(b"minf", &boxed(b"stbl", &boxed(b"stts", &numbers(&[0, 1, 1, 60_000]))));
    let track = boxed(b"mdia", &[boxed(b"mdhd", &numbers(&[0, 0, 0, 1000, 0, 0])), times].concat());
    let picture = [&[0x65, 0x9a], &[0x11; 2000][..]].concat();
    [boxed(b"ftyp", b"mp42\0\0\0\0"), boxed(b"mdat", &[sized(0, &message()), sized(0, &picture)].concat()), boxed(b"moov", &boxed(b"trak", &track))].concat()
}

/// What the car leaves behind when something has happened.
fn happen(drive: &Path, id: &str, clips: &[(&str, Vec<u8>)]) {
    let (folder, time) = (drive.join(id), id.rsplit_once('/').unwrap().1.replacen('_', "T", 1));
    std::fs::create_dir_all(&folder).unwrap();
    for (name, content) in clips {
        std::fs::write(folder.join(name), content).unwrap();
    }
    let time = format!("{}{}", &time[..11], time[11..].replace('-', ":"));
    let about = json!({"timestamp": time, "city": "上海市", "street": "南京西路", "est_lat": "31.2304", "est_lon": "121.4737", "reason": "sentry_aware_accel", "camera": "0"});
    std::fs::write(folder.join("event.json"), about.to_string()).unwrap();
    std::fs::write(folder.join("thumb.png"), b"png").unwrap();
}

fn has_place(b: &[u8]) -> bool {
    b.windows(8).any(|w| w == LAT.to_le_bytes() || w == LON.to_le_bytes())
}

/// As the owner has decided it, be it about an older version that still asked for this.
fn place(w: &World, app: &str, grant: &str) {
    let grant = serde_json::from_value(json!(grant)).unwrap();
    w.core.grants.change(|g| g.entry(app.into()).or_default().insert(Cap::Location, grant)).unwrap();
}

async fn to_the_page() {
    let w = World::new("dashcam").await;
    w.install(&package(&manifest(APP, "1.0.0", "allowed", &["dashcam", "location"]), &[PAGE]), 1).await;
    w.install(&package(&manifest("community.plain", "1.0.0", "allowed", &["dashcam"]), &[PAGE]), 1).await;

    for (app, site, named_it) in [(APP, HERE, true), ("community.plain", "community--plain.localhost", false)] {
        w.agree(app, "dashcam", "while_using").await;
        let o = w.open(app).await;
        let call = async |method: &str, p: Value| w.call(site, &o.token, method, p).await["result"].clone();
        let event = async || call("dashcam.events", json!({})).await["events"][0].clone();
        let point = async || call("dashcam.telemetry", json!({"path": DRIVE})).await["points"][0].clone();
        let url = call("dashcam.media_url", json!({"path": CLIP})).await["url"].as_str().unwrap().to_owned();
        let (host, path) = split(&url);
        let whole = async || w.get(&host, &path).await.body;

        // Seeing the clips says nothing about knowing where the car was.
        let e = event().await;
        assert_eq!((&e["city"], &e["street"], &e["latitude"], &e["longitude"]), (&json!(""), &json!(""), &Value::Null, &Value::Null), "{app}: {e}");
        assert_eq!((&e["id"], &e["kind"], &e["trigger_camera"], &e["trigger"]), (&json!(EVENT), &json!("sentry"), &json!("front"), &json!({"segment": 1, "at_s": 41})));
        assert_eq!(e["segments"], json!([{"start": "2026-12-18T22:10:13", "clips": {"front": CLIP}}, {"start": "2026-12-18T22:11:13", "clips": {"back": DRIVE}}]));
        let p = point().await;
        assert_eq!((&p["at_s"], &p["speed"], &p["gear"], &p["latitude"], &p["longitude"]), (&json!(0.0), &json!(45.0), &json!("drive"), &Value::Null, &Value::Null), "{p}");
        let hidden = whole().await;
        assert!(hidden.len() == clip().len() && !has_place(&hidden), "{app}");
        assert_eq!(hidden.iter().zip(clip()).filter(|(a, b)| **a != *b).count(), 5 * 16, "only the coordinates");
        for range in [(0, 99), (131_050, 131_100), (262_100, 262_200), (262_141, 262_141), (393_216, 409_615)] {
            let r = w.http(&host, "GET", &path, &[("Range", &format!("bytes={}-{}", range.0, range.1))], b"").await;
            assert!(r.status == 206 && r.body == hidden[range.0..=range.1], "{app}: {range:?}");
        }

        // The owner's answer counts at once, also for an address that was given out before.
        for (grant, told) in [("while_using", named_it), ("fuzzy", false), ("always", named_it), ("deny", false)] {
            place(&w, app, grant);
            let e = event().await;
            assert_eq!((e["city"] == "上海市" && e["street"] == "南京西路", e["latitude"] == 31.2304), (told, told), "{app}: {grant}: {e}");
            assert_eq!((point().await["latitude"] == LAT, point().await["longitude"] == LON), (told, told), "{app}: {grant}");
            let b = whole().await;
            assert!(has_place(&b) == told && (!told || b == clip()), "{app}: {grant}");
        }

        // Piece by piece it is the same file, and the edges of the pieces give nothing away either.
        let read = async |p: Value| w.call(site, &o.token, "dashcam.read", p).await;
        for grant in ["deny", "always"] {
            place(&w, app, grant);
            let (mut all, size) = (Vec::new(), clip().len());
            while all.len() < size {
                let r = read(json!({"path": CLIP, "offset": all.len(), "length": 100_003})).await["result"].clone();
                assert_eq!(r["size"], size);
                all.extend(B64.decode(r["base64"].as_str().unwrap()).unwrap());
            }
            assert!(all == whole().await, "{app}: {grant}");
        }
        assert_eq!(read(json!({"path": CLIP, "offset": 1u64 << 40})).await["result"]["base64"], "");
        for path in ["", "../../etc/passwd", "/etc/passwd", "SentryClips/none.mp4", EVENT, "SentryClips/2026-12-18_22-11-54/event.json"] {
            for method in ["dashcam.read", "dashcam.telemetry", "dashcam.media_url"] {
                let r = w.call(site, &o.token, method, json!({"path": path})).await;
                assert_eq!(r["error"]["code"], "invalid_params", "{method} {path:?}: {r}");
            }
        }
        let r = w.call(site, &o.token, "dashcam.telemetry", json!({"path": CLIP})).await;
        assert!(r["error"]["message"].as_str().unwrap().contains("录像读不出来"), "{r}");

        // Behind another app only what is always allowed goes on, and nothing without a page.
        let page = o.shell["page"].clone();
        let seen = async |on: bool| w.system("shell.visible", json!({"page": page, "visible": on})).await;
        seen(false).await;
        assert_eq!(w.get(&host, &path).await.status, 403, "{app}");
        for method in ["dashcam.read", "dashcam.telemetry", "dashcam.events", "dashcam.disk"] {
            assert_eq!(w.call(site, &o.token, method, json!({"path": CLIP})).await["error"]["code"], "permission_denied", "{method}");
        }
        w.agree(app, "dashcam", "always").await;
        assert_eq!((w.get(&host, &path).await.status, read(json!({"path": CLIP})).await["ok"].as_bool()), (200, Some(true)), "{app}");
        w.system("shell.close", json!({"page": page})).await;
        assert_eq!(w.get(&host, &path).await.status, 401, "{app}");
    }
}

/// A link is for whoever has it. What is behind it still depends on what the app may see.
async fn to_a_phone() {
    let w = World::new("phoneclip").await;
    w.install(&package(&manifest(APP, "1.0.0", "allowed", &["dashcam", "location"]), &[PAGE]), 1).await;
    w.agree(APP, "dashcam", "while_using").await;
    let o = w.open(APP).await;
    let share = async |what: Value| w.call(HERE, &o.token, "files.share", what).await;
    assert_eq!(w.call(HERE, &o.token, "files.write", json!({"path": "昨晚.txt", "base64": B64.encode("有人碰了车")})).await["ok"], true);
    let r = share(json!({"clips": [CLIP], "paths": ["昨晚.txt"], "title": "停车场 <b>"})).await;
    let link = r["result"]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_owned();
    assert!(r["result"]["url"].as_str().unwrap().ends_with(&link) && r["result"]["qr_svg"].as_str().unwrap().starts_with("<svg"), "{r}");
    let phone = async |path: &str| common::http(w.port, "192.168.22.1", "GET", &format!("{link}{path}"), &[], b"").await;
    let says = async |what: &[&str]| {
        let page = phone("").await;
        assert!(page.status == 200 && what.iter().all(|t| page.text().contains(t)), "{what:?}: {}", page.text());
    };
    let sum = |b: &[u8]| hex::encode(Sha256::digest(b));

    says(&["停车场 &lt;b&gt;", "来自“演示”", "昨晚.txt", "2026-12-18_22-10-13-front.mp4", "只去掉了里面的位置", "20 分钟"]).await;
    let hidden = phone("/f/1").await.body;
    assert!(hidden.len() == clip().len() && !has_place(&hidden));
    assert_eq!(phone("/f/1/sha256").await.text(), sum(&hidden), "of what the phone gets");
    place(&w, APP, "while_using");
    assert!(phone("/f/1").await.body == clip());
    assert_eq!(phone("/f/1/sha256").await.text(), sum(&clip()));
    says(&["没有任何改动"]).await;
    assert_eq!(phone("/sha256.txt").await.text(), format!("{}  昨晚.txt\r\n{}  2026-12-18_22-10-13-front.mp4\r\n", sum("有人碰了车".as_bytes()), sum(&clip())));
    let saved = phone("/f/0?dl=1").await;
    assert_eq!((saved.text().as_str(), saved.header("Content-Disposition")), ("有人碰了车", vec!["attachment; filename=\"__.txt\"; filename*=UTF-8''%E6%98%A8%E6%99%9A.txt"]));
    for path in ["/f/2", "/f/x", "/f/1/x", "/x", "/f/../f/1", "/f/-1"] {
        assert_eq!(phone(path).await.status, 404, "{path}");
    }

    // The screen is somewhere else by now, which changes nothing. That the app may not look at it any more does.
    w.system("shell.visible", json!({"page": o.shell["page"], "visible": false})).await;
    assert!(phone("/f/1").await.body == clip());
    w.agree(APP, "dashcam", "deny").await;
    assert_eq!((phone("/f/1").await.status, phone("/f/1/sha256").await.status, phone("/f/0").await.status), (404, 404, 200));
    says(&["读不到这段录像了"]).await;
    assert!(phone("/sha256.txt").await.text().ends_with("（读不到）  2026-12-18_22-10-13-front.mp4\r\n"));
    assert_eq!(share(json!({"clips": [CLIP]})).await["error"]["code"], "permission_denied");
    w.agree(APP, "dashcam", "always").await;
    for clips in [json!([]), json!([""]), json!(["../../etc/passwd"]), json!([CLIP, "SentryClips/none.mp4"])] {
        assert_eq!(share(json!({"clips": clips})).await["error"]["code"], "invalid_params", "{clips}");
    }
    assert_eq!(phone("/f/1").await.status, 200);
    assert_eq!(w.system("app.uninstall", json!({"app_id": APP})).await["ok"], true);
    assert_eq!(phone("/f/1").await.status, 404);
}

/// New events are told to whoever may know of them, and looked for only while somebody listens.
async fn news(drive: &Path) {
    // As in the car, the drive is something that may be there or not.
    let w = World::dev("newclips").await;
    let wasm = wat::parse_str(include_str!("puppet.wat")).unwrap();
    let mut m = manifest(APP, "1.0.0", "allowed", &["dashcam"]);
    m["plugin"] = json!({"module": "plugin.wasm", "events": ["dashcam.changed"]});
    w.install(&package(&m, &[PAGE, ("plugin.wasm", &wasm)]), 1).await;
    w.install(&package(&manifest("community.plain", "1.0.0", "allowed", &[]), &[PAGE]), 1).await;
    let plain = w.open("community.plain").await;
    let mut unasked = w.events("community--plain.localhost", &format!("/api/v2/events?s={}", plain.token)).await;
    let new = |id: &str| happen(drive, id, &[(&format!("{}-front.mp4", id.rsplit_once('/').unwrap().1), film())]);
    let heard = async |o: &common::Open| w.events(HERE, &format!("/api/v2/events?s={}", o.token)).await;
    let look = async || dashcam::look(&w.core).await;

    w.agree(APP, "dashcam", "while_using").await;
    let o = w.open(APP).await;
    let mut page = heard(&o).await;
    w.until("the plugin", |w| w.core.plugins.view(APP)["running"] == true).await;
    look().await;
    let n = page.next("dashcam.changed").await;
    assert_eq!((&n["what"], &n["event"], &n["latest"]), (&json!("connected"), &Value::Null, &json!("2026-12-18T22:11:13")), "{n}");
    assert!(n["free_bytes"].as_u64() > Some(0) && n["total_bytes"].as_u64() > n["free_bytes"].as_u64(), "{n}");
    new("SavedClips/2026-12-19_08-00-00");
    look().await;
    let n = page.next("dashcam.changed").await;
    let short = json!({"id": "SavedClips/2026-12-19_08-00-00", "kind": "saved", "time": "2026-12-19T08:00:00", "reason": "sentry_aware_accel",
        "trigger_camera": "front", "encrypted": false, "thumbnail": "SavedClips/2026-12-19_08-00-00/thumb.png"});
    assert_eq!((&n["what"], &n["event"]), (&json!("event"), &short), "and not where");
    assert_eq!(page.next("dashcam.changed").await["what"], "clip");

    // A plugin works while nobody looks, and that is something else to agree to.
    w.agree(APP, "dashcam", "always").await;
    new("SentryClips/2026-12-19_09-00-00");
    look().await;
    let n = page.next("plugin.message").await["message"].take();
    assert_eq!((&n["name"], &n["data"]["event"]["id"]), (&json!("dashcam.changed"), &json!("SentryClips/2026-12-19_09-00-00")), "the first it hears: {n}");
    assert!(tokio::time::timeout(Duration::from_millis(300), unasked.next("dashcam.changed")).await.is_err());

    // Nobody listens. What happens then is for the app to find out when it is back.
    w.agree(APP, "dashcam", "while_using").await;
    w.system("shell.close", json!({"page": o.shell["page"]})).await;
    look().await;
    new("SentryClips/2026-12-19_10-00-00");
    let o = w.open(APP).await;
    let mut page = heard(&o).await;
    look().await;
    assert_eq!(page.next("dashcam.changed").await["what"], "connected");
    let call = async |method: &str, p: Value| w.call(HERE, &o.token, method, p).await;
    let ids = async |p: Value| {
        let r = call("dashcam.events", p).await;
        r["result"]["events"].as_array().unwrap_or_else(|| panic!("{r}")).iter().map(|e| e["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    let all = ids(json!({})).await;
    assert_eq!(all, ["SentryClips/2026-12-19_10-00-00", "SentryClips/2026-12-19_09-00-00", "SavedClips/2026-12-19_08-00-00", EVENT]);
    assert_eq!(ids(json!({"limit": 2})).await, all[..2]);
    assert_eq!(ids(json!({"limit": 2, "before": all[1]})).await, all[2..]);
    assert_eq!(ids(json!({"before": EVENT})).await, [""; 0]);

    // Pulled out.
    let away = drive.with_extension("away");
    std::fs::rename(drive, &away).unwrap();
    look().await;
    assert_eq!(page.next("dashcam.changed").await, json!({"what": "removed", "event": null, "latest": null, "total_bytes": null, "free_bytes": null}));
    assert_eq!(call("dashcam.disk", json!({})).await["result"], json!({"disk": null}));
    let e = call("dashcam.events", json!({})).await["error"].clone();
    assert_eq!((&e["code"], &e["message"]), (&json!("vehicle_offline"), &json!("没有找到记录仪 U 盘")), "and not that there are none: {e}");
    std::fs::rename(&away, drive).unwrap();
    look().await;
    assert_eq!(page.next("dashcam.changed").await["what"], "connected");
    let d = call("dashcam.disk", json!({})).await["result"]["disk"].clone();
    assert_eq!((&d["latest"], &d["empty_files"], &d["sentry"]["files"], &d["saved"]["files"], &d["recent"]), (&json!("2026-12-19T10:00:00"), &json!(0), &json!(10), &json!(3), &json!({"files": 0, "bytes": 0})), "{d}");
}

/// Nothing of the app runs. Its rule is what listens, and only for what it is about.
async fn rule(drive: &Path) {
    let w = World::dev("clipsrule").await;
    let mut m = manifest(APP, "1.0.0", "allowed", &["dashcam", "notify"]);
    let about = json!([{"value": "{{trigger.what}}", "eq": "event"}, {"value": "{{trigger.event.kind}}", "eq": "sentry"}]);
    let tell = json!({"call": "notify.show", "params": {"text": "{{trigger.event.time}} {{trigger.event.reason}}"}});
    m["automations"] = json!([{"id": "sentry", "title": "有人靠近", "on": {"event": "dashcam.changed"}, "if": about, "do": [tell]}]);
    w.install(&package(&m, &[PAGE]), 1).await;
    w.agree(APP, "dashcam", "always").await;
    let new = async |id: &str| {
        happen(drive, id, &[]);
        dashcam::look(&w.core).await;
    };
    // It is not on yet, and then begins with what is there already.
    new("SentryClips/2026-12-20_08-00-00").await;
    let r = w.system("app.set_rule", json!({"app_id": APP, "id": "sentry", "on": true})).await;
    assert_eq!(r["ok"], true, "{r}");
    dashcam::look(&w.core).await;
    new("SavedClips/2026-12-20_09-00-00").await;
    new("SentryClips/2026-12-20_10-00-00").await;
    w.until("a word about it", |w| !w.core.automations.history(APP).is_empty()).await;
    w.agree(APP, "dashcam", "deny").await;
    new("SentryClips/2026-12-20_11-00-00").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let said: Vec<_> = w.core.notices.list().into_iter().map(|n| n.text).collect();
    assert_eq!((said, w.core.automations.history(APP).len()), (vec!["2026-12-20T10:00:00 sentry_aware_accel".to_owned()], 1));
}

/// A copy of its own, or straight to the NAS at home: what may not be known is not in there either.
async fn keep_and_send() {
    let nas = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = nas.local_addr().unwrap().port();
    let (tell, mut got) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = nas.accept().await {
            let mut req = http::read_head(&mut s).await.unwrap().unwrap();
            if http::read_body(&mut s, &mut req).await {
                http::send(&mut s, "200 OK", http::TEXT, "", b"").await;
                let _ = tell.send(req.body);
            }
        }
    });
    let w = World::dev("sendclip").await;
    w.install(&package(&manifest(APP, "1.0.0", "allowed", &["dashcam", "location", "devices"]), &[PAGE]), 1).await;
    w.agree(APP, "dashcam", "while_using").await;
    w.agree(APP, "devices", "always").await;
    let r = w.system("app.link_device", json!({"app_id": APP, "id": "lamp", "address": format!("127.0.0.1:{port}")})).await;
    assert_eq!(r["result"]["linked"], true, "{r}");
    got.recv().await.unwrap();
    let o = w.open(APP).await;
    let call = async |method: &str, p: Value| w.call(HERE, &o.token, method, p).await;
    for (grant, told) in [("deny", false), ("always", true)] {
        place(&w, APP, grant);
        let r = call("dashcam.save", json!({"path": CLIP, "save_as": "clips/a.mp4"})).await;
        assert_eq!(r["result"], json!({"size": clip().len()}), "{r}");
        let kept = std::fs::read(w.core.apps.data_dir(APP).unwrap().join("files/clips/a.mp4")).unwrap();
        assert!(kept.len() == clip().len() && has_place(&kept) == told && (!told || kept == clip()), "{grant}");
        let parts = json!([{"text": "<"}, {"clip": CLIP}, {"clip": CLIP, "offset": 131_050, "length": 50}, {"text": ">"}]);
        let r = call("devices.fetch", json!({"id": "lamp", "path": "/", "method": "POST", "body_parts": parts})).await;
        assert_eq!(r["result"]["status"], 200, "{r}");
        assert!(got.recv().await.unwrap() == [b"<", &kept[..], &kept[131_050..131_100], b">"].concat(), "{grant}");
    }
    // Not without being allowed to see it.
    w.agree(APP, "dashcam", "deny").await;
    for (method, p) in [("dashcam.save", json!({"path": CLIP, "save_as": "b.mp4"})), ("devices.fetch", json!({"id": "lamp", "path": "/", "method": "POST", "body_parts": [{"clip": CLIP}]}))] {
        assert_eq!(call(method, p).await["error"]["code"], "permission_denied", "{method}");
    }
    w.agree(APP, "dashcam", "always").await;
    for path in ["", "../../etc/passwd", "SentryClips/none.mp4"] {
        assert_eq!(call("dashcam.save", json!({"path": path, "save_as": "b.mp4"})).await["ok"], false, "{path:?}");
    }
    assert_eq!(call("files.list", json!({})).await["result"]["files"].as_array().unwrap().len(), 1);
}

#[test]
fn recordings_are_there_for_who_may_see_them_and_tell_no_more_than_that() {
    let drive = std::env::temp_dir().join(format!("evt-teslacam-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&drive);
    happen(&drive, EVENT, &[("2026-12-18_22-10-13-front.mp4", clip()), ("2026-12-18_22-11-13-back.mp4", film())]);
    // SAFETY: the only test in this program, and nothing else has been started yet.
    unsafe { std::env::set_var("EVUIOS_TESLACAM_DIR", &drive) };
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
        to_the_page().await;
        keep_and_send().await;
        to_a_phone().await;
        news(&drive).await;
        rule(&drive).await;
    });
    let _ = std::fs::remove_dir_all(&drive);
}
