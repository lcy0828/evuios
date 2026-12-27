//! What apps keep in their folders, however large it is: from a NAS that breaks off, from the phone, and
//! back out again. Nobody finds half of something, and nothing stays that nobody wants any more.

mod common;

use std::collections::VecDeque;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use common::{DEMO, Events, Open, PAGE, SITE, World, manifest, package, said, split};
use evuios_daemon::http::{closed, read_text};
use evuios_daemon::media;
use evuios_daemon::usage::Amount;
use evuios_store::Folder;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const MB: usize = 1024 * 1024;
const FILM: &str = "films/a.mp4";

fn noise(bytes: usize, seed: u32) -> Vec<u8> {
    (0..bytes as u32).map(|i| ((i ^ seed).wrapping_mul(0x9e37_79b9) >> 24) as u8).collect()
}

enum After {
    HangsUp,
    IsSilent,
}

struct Film {
    content: Vec<u8>,
    version: &'static str,
    /// Of the next answers, only so much arrives.
    breaks: VecDeque<(usize, After)>,
}

/// A NAS at home. It has one film, whatever it is asked for, and takes whatever it is given.
struct Nas {
    port: u16,
    film: Arc<Mutex<Film>>,
    seen: UnboundedReceiver<(String, Vec<u8>)>,
}

impl Nas {
    async fn new() -> Self {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let film = Arc::new(Mutex::new(Film { content: noise(3 * MB, 1), version: "\"1\"", breaks: VecDeque::new() }));
        let (tell, seen) = unbounded_channel();
        let its = film.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let (film, tell) = (its.clone(), tell.clone());
                tokio::spawn(async move {
                    let (head, mut body) = read_text(&mut s).await.unwrap().unwrap();
                    let get = |name: &str| head.lines().find_map(|l| l.split_once(": ").filter(|(k, _)| k.eq_ignore_ascii_case(name))).map(|(_, v)| v.to_owned());
                    let long = get("content-length").map_or(0, |n| n.parse().unwrap());
                    let mut more = vec![0; long - body.len()];
                    s.read_exact(&mut more).await.unwrap();
                    body.append(&mut more);
                    let (range, version) = (get("range"), get("if-range"));
                    let _ = tell.send((head.clone(), body));
                    if !head.starts_with("GET") || head.contains("/none") {
                        let status = if head.starts_with("GET") { "404 Not Found" } else { "201 Created" };
                        let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 4\r\n\r\nnope").as_bytes()).await;
                        return;
                    }
                    let (answer, after) = {
                        let mut f = film.lock().unwrap();
                        let from = range.filter(|_| version.is_none_or(|v| v == f.version)).map_or(0, |r| r["bytes=".len()..].trim_end_matches('-').parse::<usize>().unwrap());
                        let (n, status) = (f.content.len(), if from > 0 { "206 Partial Content" } else { "200 OK" });
                        let range = if from > 0 { format!("Content-Range: bytes {from}-{}/{n}\r\n", n - 1) } else { String::new() };
                        let head = format!("HTTP/1.1 {status}\r\nETag: {}\r\nContent-Length: {}\r\n{range}\r\n", f.version, n - from);
                        let (most, after) = f.breaks.pop_front().unwrap_or((n, After::HangsUp));
                        ([head.as_bytes(), &f.content[from..n.min(from + most)]].concat(), after)
                    };
                    let _ = s.write_all(&answer).await;
                    if matches!(after, After::IsSilent) {
                        closed(&mut s).await;
                    }
                });
            }
        });
        Self { port, film, seen }
    }

    fn breaks(&self, after: usize, then: After) {
        self.film.lock().unwrap().breaks.push_back((after, then));
    }

    /// From where on it was asked for the film, since the last time somebody wanted to know.
    fn asked(&mut self) -> Vec<String> {
        let mut all = Vec::new();
        while let Ok((head, _)) = self.seen.try_recv() {
            let want = |name: &str| head.lines().find_map(|l| l.split_once(": ").filter(|(k, _)| k.eq_ignore_ascii_case(name))).map_or("", |(_, v)| v).to_owned();
            all.push(format!("{} {}", want("range"), want("if-range")).trim().to_owned());
        }
        all
    }
}

/// The app, open on the screen, and what its page hears.
struct Demo {
    w: World,
    o: Open,
    events: Events,
}

impl Demo {
    async fn new(name: &str, nas: &mut Nas) -> Self {
        Self::install(World::dev(name).await, nas).await
    }

    async fn install(w: World, nas: &mut Nas) -> Self {
        w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["devices"]), &[PAGE]), 1).await;
        w.agree(DEMO, "devices", "always").await;
        let r = w.system("app.link_device", json!({"app_id": DEMO, "id": "lamp", "address": format!("127.0.0.1:{}", nas.port)})).await;
        assert_eq!(r["result"]["linked"], true, "{r}");
        // It was tried out.
        nas.asked();
        Self::open(w).await
    }

    async fn open(w: World) -> Self {
        let o = w.open(DEMO).await;
        let events = w.events(SITE, &format!("/api/v2/events?s={}", o.token)).await;
        Self { w, o, events }
    }

    async fn call(&self, method: &str, params: Value) -> Value {
        self.w.call(SITE, &self.o.token, method, params).await
    }

    /// Does not wait for the answer.
    async fn begin(&self, seq: usize, method: &str, params: Value) -> TcpStream {
        let body = json!({"seq": seq, "method": method, "params": params}).to_string();
        self.w.begin(SITE, "/api/v2/call", &[("X-EvuiOS-Session", &self.o.token), ("Sec-Fetch-Site", "same-origin")], body.as_bytes()).await
    }

    async fn ok(&self, method: &str, params: Value) -> Value {
        let mut r = self.call(method, params).await;
        assert_eq!(r["ok"], true, "{method}: {r}");
        r["result"].take()
    }

    fn at(&self, path: &str) -> PathBuf {
        self.w.root.join("data").read_dir().unwrap().next().unwrap().unwrap().path().join("files").join(path)
    }

    async fn files(&self) -> Vec<String> {
        self.ok("files.list", json!({})).await["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_owned()).collect()
    }

    fn save(path: &str, resume: bool) -> Value {
        json!({"id": "lamp", "path": path, "save_as": FILM, "resume": resume})
    }

    /// Gives up on the film once so much of it is here.
    async fn give_up(&mut self, path: &str, resume: bool, have: usize) {
        let Self { w, o, events } = self;
        let call = async |method: &str, params: Value| w.call(SITE, &o.token, method, params).await;
        let (r, ()) = tokio::join!(call("devices.fetch", Self::save(path, resume)), async {
            while events.next("files.progress").await["have"] != have {}
            assert_eq!(call("files.stop", json!({"path": FILM})).await["result"], json!({"stopped": true}));
        });
        assert_eq!(r["error"]["code"], "cancelled_by_owner", "{r}");
        assert_eq!(call("files.stop", json!({"path": FILM})).await["result"], json!({"stopped": false}));
        assert_eq!(self.end().await["state"], "failed");
    }

    /// Skips what is said on the way there.
    async fn end(&mut self) -> Value {
        loop {
            let e = self.events.next("files.progress").await;
            if e["state"] != "saving" {
                return e;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_film_is_whole_or_not_there_at_all() {
    let mut nas = Nas::new().await;
    let mut d = Demo::new("film", &mut nas).await;
    let film = nas.film.lock().unwrap().content.clone();
    d.ok("files.write", json!({"path": FILM, "base64": B64.encode("old")})).await;
    d.ok("files.write", json!({"path": "other", "base64": ""})).await;
    nas.breaks(MB, After::HangsUp);

    let Demo { w, o, events } = &mut d;
    let call = async |method: &str, params: Value| w.call(SITE, &o.token, method, params).await;
    let (r, ()) = tokio::join!(call("devices.fetch", Demo::save("/film?key=1", false)), async {
        let far = json!({"path": FILM, "have": MB, "all": 3 * MB});
        while events.next("files.progress").await["have"] != MB {}
        // As long as the rest is missing, what was there before counts, and nobody comes in between.
        assert_eq!(call("files.read", json!({"path": FILM})).await["result"], json!({"base64": B64.encode("old"), "size": 3}));
        assert_eq!(call("files.list", json!({})).await["result"]["saving"], json!([far]));
        // The owner sees it too.
        assert_eq!(w.system("app.detail", json!({"app_id": DEMO})).await["result"]["saving"], json!([far]));
        assert_eq!(w.system("usage.view", json!({})).await["result"]["apps"][0]["saving"], 1);
        for (method, p) in [
            ("files.write", json!({"path": FILM, "base64": ""})), ("files.write", json!({"path": format!("{FILM}.part"), "base64": ""})),
            ("files.delete", json!({"path": "films"})), ("files.move", json!({"from": "films", "to": "x"})), ("files.move", json!({"from": "other", "to": FILM})),
            ("devices.fetch", Demo::save("/film", false)),
        ] {
            let r = call(method, p.clone()).await;
            assert!(r["error"]["message"].as_str().is_some_and(|m| m.contains("正在保存“films/a.mp4”")), "{method} {p}: {r}");
        }
        assert_eq!(call("files.write", json!({"path": "films/b", "base64": ""})).await["ok"], true);
    });
    let r = &r["result"];
    assert_eq!((&r["status"], &r["size"], &r["body_base64"], &r["headers"]["etag"]), (&json!(200), &json!(3 * MB), &json!(""), &json!("\"1\"")), "{r}");
    assert_eq!(d.end().await, json!({"path": FILM, "have": 3 * MB, "all": 3 * MB, "state": "saved"}));
    assert!(std::fs::read(d.at(FILM)).unwrap() == film);
    assert_eq!((d.files().await, d.ok("files.list", json!({})).await["saving"].clone()), (vec![FILM.to_owned(), "films/b".into(), "other".into()], json!([])));
    assert_eq!(nas.asked(), ["", "bytes=1048576- \"1\""]);

    // What the NAS says instead of it is for the app to read, and the film stays.
    let r = d.ok("devices.fetch", Demo::save("/none", false)).await;
    assert_eq!((&r["status"], &r["body_base64"], &r["size"]), (&json!(404), &json!(B64.encode("nope")), &Value::Null), "{r}");
    assert_eq!(d.end().await["state"], "failed");
    assert!(std::fs::read(d.at(FILM)).unwrap() == film);
    // Something that must not be done twice is not tried twice.
    let r = d.ok("devices.fetch", json!({"id": "lamp", "path": "/make", "method": "POST", "body": "x", "save_as": "made"})).await;
    assert_eq!((&r["status"], &r["size"], std::fs::read(d.at("made")).unwrap()), (&json!(201), &json!(4), b"nope".to_vec()), "{r}");
    for more in [json!({"method": "POST"}), json!({"body": "x"}), json!({"headers": {"range": "bytes=5-"}}), json!({"save_as": null})] {
        let mut p = Demo::save("/film", true);
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        assert_eq!(d.call("devices.fetch", p).await["error"]["code"], "invalid_params", "{more}");
    }
}

/// Not every drive keeps notes about its files. One that is only in memory does since Linux 6.6.
fn remembers(dir: &Path) -> bool {
    Folder::open(dir).unwrap().start("note").unwrap().note().unwrap().write("x").is_ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_given_up_goes_on_another_day() {
    let mut nas = Nas::new().await;
    let mut d = Demo::new("goon", &mut nas).await;
    nas.breaks(MB, After::IsSilent);
    d.give_up("/film?key=1", true, MB).await;
    let part = format!("{FILM}.part");
    assert_eq!((d.files().await, std::fs::metadata(d.at(&part)).unwrap().len()), (vec![part.clone()], MB as u64));
    // Otherwise it begins again, and is just as whole in the end.
    let able = remembers(&d.w.root);
    let goes_on = |from: &str| if able { from.to_owned() } else { String::new() };

    // EvuiOS has been started again meanwhile, and the key at the end of the address is another one.
    let mut d = Demo::open(d.w.next().await).await;
    nas.asked();
    let whole = async |d: &mut Demo, nas: &mut Nas, path: &str| {
        assert_eq!(d.ok("devices.fetch", Demo::save(path, true)).await["size"], 3 * MB);
        assert_eq!(d.end().await["state"], "saved");
        assert!(std::fs::read(d.at(FILM)).unwrap() == nas.film.lock().unwrap().content);
        assert_eq!(d.files().await, [FILM]);
        nas.asked()
    };
    assert_eq!(whole(&mut d, &mut nas, "/film?key=2").await, [goes_on("bytes=1048576- \"1\"")]);

    // It has been cut anew. What is here is of no use then.
    nas.breaks(2 * MB, After::IsSilent);
    d.give_up("/film", true, 2 * MB).await;
    (nas.film.lock().unwrap().content, nas.film.lock().unwrap().version) = (noise(3 * MB, 2), "\"2\"");
    nas.asked();
    assert_eq!(whole(&mut d, &mut nas, "/film").await, [goes_on("bytes=2097152- \"1\"")]);
    // Neither is it for something else.
    nas.breaks(MB, After::IsSilent);
    d.give_up("/film", true, MB).await;
    nas.asked();
    assert_eq!(whole(&mut d, &mut nas, "/other").await, [""]);
    // Somebody has written over it in between.
    nas.breaks(MB, After::IsSilent);
    d.give_up("/film", true, MB).await;
    d.ok("files.write", json!({"path": part, "base64": B64.encode("mine")})).await;
    nas.asked();
    assert_eq!(whole(&mut d, &mut nas, "/film").await, [""]);

    // Whoever does not say that he wants to go on has nothing left lying around.
    nas.breaks(MB, After::IsSilent);
    d.give_up("/film", false, MB).await;
    assert_eq!(d.files().await, [FILM]);
}

/// As with a browser. A server at home cannot serve hundreds at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn one_server_is_asked_for_sixteen_at_a_time() {
    let mut nas = Nas::new().await;
    let d = Demo::new("turns", &mut nas).await;
    let r = d.w.system("app.link_device", json!({"app_id": DEMO, "id": "gate", "address": format!("127.0.0.1:{}", nas.port)})).await;
    assert_eq!(r["result"]["linked"], true, "{r}");
    nas.asked();
    (0..18).for_each(|_| nas.breaks(MB, After::IsSilent));
    let begin = async |from: &str, to: usize| d.begin(to, "devices.fetch", json!({"id": from, "path": "/film", "save_as": to.to_string()})).await;
    let mut open = Vec::new();
    let (mut asked, mut saving) = (0, 0);
    for (from, more, reaches) in [("lamp", 16, 16), ("lamp", 4, 0), ("gate", 1, 1)] {
        for _ in 0..more {
            open.push(begin(from, open.len()).await);
        }
        (asked, saving) = (asked + reaches, saving + more);
        for _ in 0..500 {
            if d.ok("files.list", json!({})).await["saving"].as_array().unwrap().len() == saving {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(nas.asked().len(), reaches, "{from}, {saving} are wanted, {asked} had been asked for");
    }
    // One that waits need not wait any longer, and one that ends makes room for the next.
    assert_eq!(d.ok("files.stop", json!({"path": "19"})).await["stopped"], true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(nas.asked().len(), 0);
    assert_eq!(d.ok("files.stop", json!({"path": "3"})).await["stopped"], true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(nas.asked().len(), 1);
    // The rest gets all of the film.
    for i in (0..16).filter(|i| *i != 3) {
        assert_eq!(d.ok("files.stop", json!({"path": i.to_string()})).await["stopped"], true);
    }
    d.w.until("the last two", |_| d.at("17").exists() || d.at("18").exists()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn saving_ends_when_the_owner_says_so_and_not_with_the_page() {
    let mut nas = Nas::new().await;
    let mut d = Demo::new("ends", &mut nas).await;
    // The browser is gone. What has begun is done all the same.
    nas.breaks(MB, After::HangsUp);
    let gone = d.begin(1, "devices.fetch", Demo::save("/film", false)).await;
    while d.events.next("files.progress").await["have"] != MB {}
    drop(gone);
    d.w.system("shell.close", json!({"page": d.o.shell["page"]})).await;
    d.w.until("the rest of the film", |w| w.root.join("data").read_dir().unwrap().next().unwrap().unwrap().path().join("files").join(FILM).exists()).await;
    assert_eq!(nas.asked().len(), 2);

    let mut d = Demo::open(d.w).await;
    // There is room for six more megabytes, and the NAS says how much it will be.
    nas.film.lock().unwrap().content = noise(7 * MB, 3);
    d.w.core.usage.pretend(None, Some(Amount { total: 172 << 30, free: 1030 * MB as u64 }));
    // Whoever hears that it is over can try again at once.
    for _ in 0..20 {
        let r = d.call("devices.fetch", Demo::save("/film", true)).await;
        assert_eq!(r["error"]["code"], "quota_exceeded", "{r}");
    }
    d.w.core.usage.pretend(None, None);
    assert_eq!(d.files().await, [FILM]);

    for (method, params, code) in [
        ("app.stop_saving", json!({"app_id": DEMO, "path": FILM}), "cancelled_by_owner"),
        ("app.set_grant", json!({"app_id": DEMO, "cap": "devices", "grant": "deny"}), "permission_denied"),
        ("app.uninstall", json!({"app_id": DEMO, "delete_data": true}), "session_expired"),
    ] {
        d.w.agree(DEMO, "devices", "always").await;
        nas.breaks(2 * MB, After::IsSilent);
        let Demo { w, o, events } = &mut d;
        let (r, ()) = tokio::join!(w.call(SITE, &o.token, "devices.fetch", Demo::save("/film", false)), async {
            let far = |e: Value| e["have"] == 2 * MB && e["state"] == "saving";
            while !far(events.next("files.progress").await) {}
            let r = w.system(method, params).await;
            assert_eq!(r["ok"], true, "{r}");
        });
        let ended = r["error"]["code"].as_str().unwrap();
        assert!(ended == code || method == "app.uninstall" && ended == "cancelled_by_owner", "{r}");
    }
    assert_eq!(std::fs::read_dir(d.w.root.join("data")).unwrap().count(), 0);
}

/// Whatever it still wanted at that moment.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_left_of_an_app_that_was_erased() {
    let mut nas = Nas::new().await;
    let mut d = Demo::new("erased", &mut nas).await;
    for round in 0..6 {
        let mut asked = Vec::new();
        for i in 0..60 {
            let (method, params) = match i % 6 {
                0 => ("devices.fetch", json!({"id": "lamp", "path": "/film", "save_as": i.to_string()})),
                1 => ("files.write", json!({"path": i.to_string(), "base64": ""})),
                2 => ("files.list", json!({})),
                _ => ("storage.set", json!({"key": "n", "value": i})),
            };
            asked.push(d.begin(i, method, params).await);
        }
        let r = d.w.system("app.uninstall", json!({"app_id": DEMO, "delete_data": true})).await;
        assert_eq!(r["ok"], true, "{r}");
        for s in &mut asked {
            s.read_to_end(&mut Vec::new()).await.unwrap();
        }
        assert_eq!(std::fs::read_dir(d.w.root.join("data")).unwrap().count(), 0, "{round}");
        // It has its place again when it comes back.
        d = Demo::install(d.w, &mut nas).await;
        assert_eq!(d.files().await, [""; 0]);
        d.ok("storage.set", json!({"key": "n", "value": 1})).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_goes_out_is_put_together_from_files() {
    let mut nas = Nas::new().await;
    let mut d = Demo::new("goesout", &mut nas).await;
    d.ok("files.write", json!({"path": "big", "base64": ""})).await;
    let big = noise(40 * MB, 4);
    std::fs::write(d.at("big"), &big).unwrap();
    let parts = json!([{"text": "<甲"}, {"file": "big"}, {"base64": B64.encode([0xff, 0])}, {"file": "big", "offset": 5, "length": 3}, {"file": "big", "offset": 1u64 << 40}, {"text": ">"}]);
    let whole = ["<甲".as_bytes(), &big, &[0xff, 0], &big[5..8], b">"].concat();
    let send = async |more: Value| {
        let mut p = json!({"id": "lamp", "path": "/up", "method": "PUT"});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        d.call("devices.fetch", p).await
    };
    let r = send(json!({"body_parts": parts, "headers": {"X-Name": "a"}})).await;
    assert_eq!(r["result"]["status"], 201, "{r}");
    let (head, body) = nas.seen.recv().await.unwrap();
    assert!(head.starts_with("PUT /up HTTP/1.1") && head.contains("X-Name: a") && body == whole, "{head}");
    // The same from a page that reads the answer while it arrives.
    let ask = B64.encode(json!({"device": "lamp", "url": "/up", "method": "POST", "body_parts": parts}).to_string());
    let r = d.w.http(SITE, "POST", "/api/v2/fetch", &[("X-EvuiOS-Session", &d.o.token), ("Sec-Fetch-Site", "same-origin"), ("X-EvuiOS-Fetch", &ask)], b"").await;
    assert_eq!((r.status, r.whole()), (200, b"nope".to_vec()));
    assert!(nas.seen.recv().await.unwrap().1 == whole);

    for (more, said) in [
        (json!({"body_parts": [{"file": "none"}]}), "文件不存在"), (json!({"body_parts": [{"file": "../kv.json"}]}), "路径无效"),
        (json!({"body_parts": [{"file": "big", "text": "x"}]}), "body_parts"), (json!({"body_parts": [{"path": "big"}]}), "body_parts"),
        (json!({"body_parts": [{"clip": "a.mp4"}]}), "声明 dashcam 权限"), (json!({"body_parts": [{"text": "x"}], "body": "y"}), "只能给一个"),
    ] {
        let r = send(more.clone()).await;
        assert!(r["error"]["message"].as_str().is_some_and(|m| m.contains(said)), "{more}: {r}");
    }
    assert!(nas.seen.try_recv().is_err(), "nothing of that was sent");

    let mut p = json!({"id": "lamp", "path": "/up", "method": "PUT", "body_parts": [{"file": "big"}, {"text": "."}], "progress": "mine"});
    d.ok("devices.fetch", p.clone()).await;
    let gone = loop {
        let e = d.events.next("net.progress").await;
        if e["sent"] == e["all"] {
            break e;
        }
    };
    assert_eq!(gone, json!({"id": "mine", "sent": big.len() + 1, "all": big.len() + 1}));
    p["progress"] = json!("x".repeat(101));
    assert!(d.call("devices.fetch", p).await["error"]["message"].as_str().unwrap().contains("progress"));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_too_much_at_once_can_be_had_in_pieces() {
    let mut nas = Nas::new().await;
    let d = Demo::new("pieces", &mut nas).await;
    d.ok("files.write", json!({"path": "maps/big", "base64": ""})).await;
    let big = noise(9 * MB, 5);
    std::fs::write(d.at("maps/big"), &big).unwrap();
    let r = d.call("files.read", json!({"path": "maps/big"})).await;
    assert!(r["error"]["message"].as_str().unwrap().contains("offset 和 length"), "{r}");
    let mut got = Vec::new();
    while got.len() < big.len() {
        let r = d.ok("files.read", json!({"path": "maps/big", "offset": got.len(), "length": 4 * MB})).await;
        assert_eq!(r["size"], big.len());
        got.extend(B64.decode(r["base64"].as_str().unwrap()).unwrap());
    }
    assert!(got == big);
    let r = d.ok("files.read", json!({"path": "maps/big", "offset": 2 * MB})).await;
    assert_eq!(r["base64"].as_str().map(|b| B64.decode(b).unwrap().len()), Some(7 * MB), "the rest fits");
    let url = d.ok("files.url", json!({"path": "maps/big"})).await["url"].as_str().unwrap().to_owned();
    let (host, path) = split(&url);
    assert!(d.w.get(&host, &path).await.body == big);
    let r = d.w.http(&host, "GET", &path, &[("Range", "bytes=9437180-")], b"").await;
    assert_eq!((r.status, &r.body[..], r.header("Access-Control-Allow-Origin")), (206, &big[9 * MB - 4..], vec!["*"]));

    // For a phone, for as long as the app wants it to be.
    for (valid_s, expires) in [(json!(null), Some(1200)), (json!(86_400), Some(86_400)), (json!(0), None), (json!(604_801), None)] {
        let mut p = json!({"paths": ["maps/big"]});
        if !valid_s.is_null() {
            p["valid_s"] = valid_s;
        }
        let r = d.call("files.share", p).await;
        assert_eq!((r["ok"].as_bool(), r["result"]["expires_in_s"].as_u64()), (Some(expires.is_some()), expires), "{r}");
    }

    // Much more than that in one go is refused, in words that the page can read.
    let mut s = TcpStream::connect(("127.0.0.1", d.w.port)).await.unwrap();
    let head = format!("POST /api/v2/call HTTP/1.1\r\nHost: {SITE}:{}\r\nContent-Length: {}\r\nX-EvuiOS-Session: {}\r\n\r\n", d.w.port, 40 * MB, d.o.token);
    s.write_all(head.as_bytes()).await.unwrap();
    let r = said(&mut s).await;
    assert!(r.starts_with("HTTP/1.1 413") && r.contains("Access-Control-Allow-Origin: *") && r.contains("files.write"), "{r}");

    d.ok("files.move", json!({"from": "maps", "to": "old/maps"})).await;
    assert_eq!(d.files().await, ["old/maps/big"]);
    d.ok("files.delete", json!({"path": "old"})).await;
    d.ok("files.delete", json!({"path": "old"})).await;
    assert!(d.files().await.is_empty());
}

/// A film from the phone is on the disk already. Keeping it costs nothing, and not keeping it either.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_phone_sends_is_kept_only_when_the_app_says_so() {
    let mut nas = Nas::new().await;
    let mut d = Demo::new("fromphone", &mut nas).await;
    let film = noise(35 * MB, 6);
    let waiting = |w: &World| std::fs::read_dir(w.root.join("receiving")).map_or(0, Iterator::count);
    for keep in [true, false] {
        let Demo { w, o, .. } = &mut d;
        let (ask, link) = tokio::join!(w.call(SITE, &o.token, "share.ask", json!({"types": ["video/*"], "title": "旅行"})), async {
            let p = o.events.next("prompt").await;
            assert_eq!(w.system("prompt.answer", json!({"id": p["id"], "value": "phone"})).await["result"]["taken"], true);
            o.events.next("share.phone").await["url"].as_str().unwrap().to_owned()
        });
        let path = &link[link.find("/phone/ask/").unwrap()..];
        assert_eq!(w.http("127.0.0.1", "POST", path, &[("Content-Type", "video/mp4"), ("X-EvuiOS-Name", "trip.mp4")], &film).await.status, 200);
        let item = d.ok("share.wait", json!({"ask": ask["result"]["ask"]})).await["item"].clone();
        assert_eq!((&item["file"]["name"], &item["file"]["size"]), (&json!("trip.mp4"), &json!(35 * MB)), "{item}");
        let url = item["file"]["url"].as_str().unwrap();
        assert_eq!(waiting(&d.w), 1);
        if keep {
            assert_eq!(d.ok("share.save", json!({"url": url, "save_as": FILM})).await["size"], 35 * MB);
            assert!(std::fs::read(d.at(FILM)).unwrap() == film);
            assert_eq!(std::fs::metadata(d.at(FILM)).unwrap().nlink(), 2, "not a second copy");
        }
        let (host, path) = split(url);
        assert_eq!(d.w.http(&host, "GET", &path, &[("Range", "bytes=0-3")], b"").await.body, film[..4]);
        // It was for this page.
        d.w.core.sessions.end_app(DEMO);
        media::tidy(&d.w.core);
        d.w.until("the film to be gone", |w| waiting(w) == 0).await;
        d = Demo::open(d.w).await;
    }
    assert!(std::fs::read(d.at(FILM)).unwrap() == film);
    assert_eq!((std::fs::metadata(d.at(FILM)).unwrap().nlink(), d.files().await), (1, vec![FILM.to_owned()]));
    for url in ["", "http://example.com/a", "/api/v2/media/0123"] {
        assert_eq!(d.call("share.save", json!({"url": url, "save_as": "x"})).await["error"]["code"], "invalid_params", "{url}");
    }
}
