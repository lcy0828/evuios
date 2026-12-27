//! Apps that help each other: what the owner is asked about it, and what goes from one to the other.

mod common;

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use common::{DEMO, Open, PAGE, SITE, TALK, World, free_port, manifest, package};
use evpkg_spec::{Cap, Grant, host_label};
use evuios_api::{CallRequest, Context};
use evuios_daemon::api::{self, Caller};
use evuios_daemon::partners::Right;
use evuios_daemon::program_door;
use evuios_daemon::wire::{Ends, Message, accept_key, serve, upgrade};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const GARAGE: &str = "community.garage";
const OTHER: &str = "community.other";
const HEARD: &str = "community.whisper";

fn site(app_id: &str) -> String {
    format!("{}.localhost", host_label(app_id))
}

/// With a program, or with a page that does the work.
fn garage(program: bool) -> Vec<u8> {
    let mut m = manifest(GARAGE, "1.0.0", "allowed", if program { &["root"] } else { &[] });
    m["name"] = json!("车库");
    m["provides"] = json!({"actions": [
        {"id": "lift", "title": "打开车库门", "caution": "门下不要有人"},
        {"id": "lamp", "title": "调灯", "input": {"type": "number", "min": 0, "max": 100, "unit": "%"}, "confirm": false},
        {"id": "wipe", "title": "清空记录", "confirm": "every_time"},
        {"id": "look", "title": "看一眼", "input": {"type": "json"}},
    ]});
    if !program {
        return package(&m, &[PAGE]);
    }
    m["native"] = json!({"service": "native/run.sh", "root": true});
    let work = r#"
ask GET events ''
exec 4<&3
while IFS= read -r line <&4; do
  case $line in *actions.run*) run=${line#*\"run\":\"}; call actions.answer "{\"run\":\"${run%%\"*}\",\"ok\":true,\"value\":\"done\"}" >/dev/null ;; esac
done"#;
    package(&m, &[PAGE, ("native/run.sh", ["#!/bin/bash\n", TALK, work].concat().as_bytes())])
}

fn asks_for_help(app_id: &str) -> Vec<u8> {
    package(&manifest(app_id, "1.0.0", "allowed", &["actions"]), &[PAGE])
}

/// The garage does whatever it is asked to, and says what that was.
async fn at_work(w: &World) -> mpsc::UnboundedReceiver<Value> {
    let Open { token, events: shell, .. } = w.open(GARAGE).await;
    let mut events = w.events(&site(GARAGE), &format!("/api/v2/events?s={token}")).await;
    let (did, all) = mpsc::unbounded_channel();
    let port = w.port;
    tokio::spawn(async move {
        // Without the shell around it the page would be gone.
        let _shell = shell;
        loop {
            let (name, a) = events.any().await;
            if name != "actions.run" {
                continue;
            }
            let answer = json!({"method": "actions.answer", "params": {"run": a["run"], "ok": true, "value": {"did": a["action"], "with": a["value"]}}});
            let r = common::http(port, &site(GARAGE), "POST", "/api/v2/call", &[("X-EvuiOS-Session", &token), ("Content-Type", "application/json"), ("Sec-Fetch-Site", "same-origin")], answer.to_string().as_bytes()).await;
            assert_eq!(r.json()["ok"], true, "{}", r.text());
            if did.send(a).is_err() {
                return;
            }
        }
    });
    all
}

async fn set(w: &World, app_id: &str, other: &str, grant: &str) -> Value {
    w.system("app.set_partner", json!({"app_id": app_id, "other": other, "grant": grant})).await
}

fn values(p: &Value) -> Vec<&str> {
    p["choices"].as_array().unwrap().iter().map(|c| c["value"].as_str().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn one_answer_counts_for_everything_that_an_app_does_for_another() {
    let w = World::new("pair").await;
    w.install(&garage(false), 1).await;
    for id in [DEMO, OTHER] {
        w.install(&asks_for_help(id), 2).await;
    }
    let mut did = at_work(&w).await;
    let run = async |token: &str, app: &str, id: &str, value: Value| {
        let r = w.call(&site(app), token, "actions.run", json!({"action": format!("{GARAGE}/{id}"), "value": value})).await;
        r["error"]["code"].as_str().map_or_else(|| Ok(r["result"]["value"].clone()), |c| Err(c.to_owned()))
    };
    // Nobody is asked about what surprises nobody, nor for a second time.
    let quietly = async |token: &str, app: &str, id: &str, value: Value| {
        let r = tokio::time::timeout(Duration::from_secs(5), run(token, app, id, value)).await.expect("nobody is asked");
        assert!(w.core.prompts.open().is_empty());
        r
    };

    let mut o = w.open(DEMO).await;
    let demo = o.token.clone();
    assert_eq!(quietly(&demo, DEMO, "lamp", json!(40)).await, Ok(json!({"did": "lamp", "with": 40})));
    assert_eq!(did.recv().await.unwrap()["from"], DEMO);
    let mut asked = async |id: &str, value: Value, say: &str| tokio::join!(run(&demo, DEMO, id, value), w.answer(&mut o, say));
    let (r, p) = asked("lift", Value::Null, "every_time").await;
    assert_eq!((&p["title"], &p["caution"], values(&p)), (&json!("“演示”想要让“车库”打开车库门"), &json!("“车库”提醒：门下不要有人"), vec!["cancel", "deny", "every_time", "always"]), "{p}");
    assert!(p["notes"][1].as_str().unwrap().contains("用“车库”提供的功能都不再问你"), "{p}");
    assert_eq!(r, Ok(json!({"did": "lift", "with": null})));
    let (r, p) = asked("look", json!({"q": [1, 2]}), "always").await;
    assert_eq!((&p["title"], values(&p)), (&json!("“演示”想要让“车库”看一眼（内容由应用决定）"), vec!["cancel", "always", "every_time"]), "{p}");
    assert_eq!(r, Ok(json!({"did": "look", "with": {"q": [1, 2]}})), "whatever they have agreed on goes there and back");
    // Unless whoever offers it wants it that way.
    let (r, p) = asked("wipe", Value::Null, "cancel").await;
    assert_eq!((values(&p), r), (vec!["cancel", "deny", "run"], Err("cancelled_by_owner".into())), "{p}");
    let (r, _) = asked("wipe", Value::Null, "run").await;
    assert!(r.is_ok(), "{r:?}");
    assert!(quietly(&demo, DEMO, "lift", Value::Null).await.is_ok());

    // It says nothing about anybody else. No is an answer as well, and counts for everything.
    let mut x = w.open(OTHER).await;
    let token = x.token.clone();
    let lift = w.call("community--other.localhost", &token, "actions.run", json!({"action": "community.garage/lift"}));
    let (r, _) = tokio::join!(lift, w.answer(&mut x, "deny"));
    assert_eq!(r["error"]["code"], "permission_denied", "{r}");
    for id in ["lift", "lamp", "wipe"] {
        let with = if id == "lamp" { json!(1) } else { Value::Null };
        assert_eq!(quietly(&token, OTHER, id, with).await, Err("permission_denied".into()), "{id}");
    }

    // Both sides show it, and it can be changed.
    let detail = async |id: &str| w.system("app.detail", json!({"app_id": id})).await["result"].clone();
    assert_eq!(detail(DEMO).await["partners"], json!([{"app_id": GARAGE, "name": "车库", "grant": "always"}]));
    let provides = detail(GARAGE).await["provides"].clone();
    assert_eq!(provides["used_by"], json!([{"app_id": DEMO, "name": "演示", "grant": "always"}, {"app_id": OTHER, "name": "演示", "grant": "deny"}]));
    assert_eq!((&provides["actions"][2]["confirm"], &provides["service"]), (&json!("every_time"), &json!(null)));
    for (app, other, grant) in [(DEMO, "community.gone", "always"), (GARAGE, DEMO, "always"), (DEMO, DEMO, "always"), (DEMO, GARAGE, "fuzzy"), (DEMO, GARAGE, "while_using")] {
        assert_eq!(set(&w, app, other, grant).await["ok"], false, "{app} {other} {grant}");
    }
    let mut told = w.events("community--other.localhost", &format!("/api/v2/events?s={token}")).await;
    assert_eq!(set(&w, OTHER, GARAGE, "always").await["ok"], true);
    told.next("permission.changed").await;
    assert!(quietly(&token, OTHER, "lift", Value::Null).await.is_ok());
    // One switch for everybody.
    w.agree(OTHER, "actions", "deny").await;
    assert_eq!(quietly(&token, OTHER, "lift", Value::Null).await, Err("permission_denied".into()));
    w.agree(OTHER, "actions", "always").await;
    assert!(quietly(&token, OTHER, "lift", Value::Null).await.is_ok());

    // Whoever comes later under the same name starts from the beginning, on either side.
    w.system("app.uninstall", json!({"app_id": OTHER})).await;
    assert_eq!(detail(GARAGE).await["provides"]["used_by"].as_array().unwrap().len(), 1);
    w.system("app.uninstall", json!({"app_id": GARAGE})).await;
    assert_eq!((detail(DEMO).await["partners"].clone(), w.core.partners.read(|p| p.is_empty())), (json!([]), true));
}

/// As a plugin of the app would call it, with its page closed.
async fn behind(w: &World, method: &str, params: Value) -> Result<Value, &'static str> {
    let who = Caller { app_id: DEMO.into(), ctx: Context::Plugin, session: None };
    let req = CallRequest { id: String::new(), seq: None, method: method.into(), params };
    api::call(&w.core, &who, req).await.map_err(|e| e.code.wire())
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_wanted_while_nobody_looked_is_asked_about_later() {
    let w = World::new("pairlater").await;
    w.install(&asks_for_help(DEMO), 2).await;
    let (lift, wants) = (json!({"action": "community.garage/lift"}), async || w.system("overview", json!({})).await["result"]["wants"].clone());
    let open_garage = async || {
        w.install(&garage(true), 1).await;
        w.agree(GARAGE, "root", "always").await;
        // What nobody has to be asked about works in the background as well, as soon as it listens.
        let lamp = json!({"action": "community.garage/lamp", "value": 1, "timeout_s": 1});
        let end = Instant::now() + Duration::from_secs(20);
        while behind(&w, "actions.run", lamp.clone()).await != Ok(json!({"value": "done"})) {
            assert!(Instant::now() < end, "{:?}", w.core.logs.after(GARAGE, 0));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let waiting = json!([{"app_id": DEMO, "app_name": "演示", "titles": ["车库"], "due": true}]);
    open_garage().await;
    // Nobody can be there each time, so there is no point in asking for it later.
    assert_eq!(behind(&w, "actions.run", json!({"action": "community.garage/wipe"})).await, Err("no_display"));
    assert_eq!(wants().await, json!([]));
    assert_eq!(behind(&w, "actions.run", lift.clone()).await, Err("permission_required"));
    assert_eq!(wants().await, waiting);
    assert_eq!(w.system("app.detail", json!({"app_id": DEMO})).await["result"]["partners"][0]["grant"], "ask");
    // Written down and then gone: there is nothing left to ask about.
    w.system("app.uninstall", json!({"app_id": GARAGE})).await;
    assert_eq!(wants().await, json!([]));

    open_garage().await;
    assert_eq!(behind(&w, "actions.run", lift.clone()).await, Err("permission_required"));
    let page = w.get("127.0.0.1", "/").await.info("__SYS__")["page"].clone();
    let mut desk = w.events("127.0.0.1", &format!("/api/v2/system/events?page={}&k={}", page.as_str().unwrap(), w.core.keys.owner)).await;
    w.system("want.ask", json!({"page": page, "app_id": null})).await;
    let q = desk.next("prompt").await;
    assert_eq!((&q["title"], values(&q)), (&json!("允许“演示”使用“车库”吗？"), vec!["always", "every_time", "deny", "cancel"]), "{q}");
    let lines = q["lines"].to_string();
    assert!(lines.contains("它在后台运行时用到了，当时没有问你。") && lines.contains("“车库”提供：打开车库门、调灯、清空记录、看一眼。"), "{q}");
    w.system("prompt.answer", json!({"id": q["id"], "value": "always"})).await;
    w.until("the answer", |w| w.core.grant_for(DEMO, &Right::App(GARAGE.into())) == Grant::Always).await;
    assert_eq!(wants().await, json!([]));
    assert_eq!(behind(&w, "actions.run", lift).await, Ok(json!({"value": "done"})));
}

// ---------------------------------------------------------------- a whole program

/// Something that turns speech into text. The test itself answers for the program, which only has to run.
fn whisper(port: u16) -> Vec<u8> {
    let mut m = manifest(HEARD, "1.0.0", "allowed", &["root", "network"]);
    m["name"] = json!("听写");
    m["native"] = json!({"service": "native/run.sh", "root": true, "port": port});
    m["provides"] = json!({"service": {"title": "语音转文字", "paths": ["/v1/", "/health"]}});
    package(&m, &[PAGE, ("native/run.sh", b"#!/bin/bash\nsleep 1000\n")])
}

/// Everything up to the empty line, and what has already come after it.
async fn read_head(s: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut all = Vec::new();
    loop {
        if let Some(i) = all.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = all.split_off(i + 4);
            return Some((String::from_utf8(all).unwrap(), rest));
        }
        if s.read_buf(&mut all).await.ok()? == 0 {
            return None;
        }
    }
}

/// Says what it was asked, word by word. The name of each request that has ended is told as well.
async fn stand_in(port: u16) -> mpsc::UnboundedReceiver<String> {
    let l = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let (over, all) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(answer(s, over.clone()));
        }
    });
    all
}

async fn answer(mut s: TcpStream, over: mpsc::UnboundedSender<String>) {
    let Some((head, mut body)) = read_head(&mut s).await else { return };
    let path = head.split([' ', '?']).nth(1).unwrap().to_owned();
    match path.as_str() {
        "/v1/moved" => s.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://community--whisper.localhost/v1/echo?moved\r\nContent-Length: 0\r\n\r\n").await.unwrap(),
        "/v1/astray" => s.write_all(b"HTTP/1.1 302 Found\r\nLocation: /admin\r\nContent-Length: 0\r\n\r\n").await.unwrap(),
        "/v1/away" => s.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://nas.local/\r\nContent-Length: 0\r\n\r\n").await.unwrap(),
        "/v1/full" => s.write_all(b"HTTP/1.1 413 No\r\nContent-Length: 8\r\n\r\ntoo much").await.unwrap(),
        "/v1/slow" => {
            s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nX-Pace: slow\r\n\r\n").await.unwrap();
            while s.write_all(b"5\r\nword \r\n").await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        "/v1/live" => {
            let key = head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap();
            let from = head.lines().find_map(|l| l.strip_prefix("X-EvuiOS-From: ")).unwrap().to_owned();
            s.write_all(format!("HTTP/1.1 101 x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(key)).as_bytes()).await.unwrap();
            let (mut r, mut w) = serve(s);
            while let Message::Text(t) = r.next().await {
                let _ = w.send(&Message::Text(format!("{from}: {t}"))).await;
            }
        }
        _ => {
            let sized = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map(|n| n.parse::<usize>().unwrap());
            let whole = |b: &[u8]| sized.map_or(!head.contains("chunked") || b.ends_with(b"0\r\n\r\n"), |n| b.len() >= n);
            while !whole(&body) {
                if s.read_buf(&mut body).await.unwrap_or(0) == 0 {
                    return drop(over.send(format!("{path} lost")));
                }
            }
            let all = [head.as_bytes(), &body].concat();
            s.write_all(format!("HTTP/1.1 200 OK\r\nSet-Cookie: a=1\r\nContent-Length: {}\r\n\r\n", all.len()).as_bytes()).await.unwrap();
            let _ = if head.starts_with("HEAD") { Ok(()) } else { s.write_all(&all).await };
        }
    }
    let _ = over.send(path);
}

/// The page's end of a connection, and what EvuiOS said about how it went.
async fn dial(w: &World, token: &str, to: Value) -> (Ends, Value) {
    let line = Box::new(TcpStream::connect(("127.0.0.1", w.port)).await.unwrap());
    let path = format!("/api/v2/connect?s={token}&to={}", B64.encode(to.to_string()).replace('+', "%2B"));
    let (mut ends, _) = upgrade(line, &format!("{SITE}:{}", w.port), &path, &[], "Sec-Fetch-Site: same-origin\r\n").await.unwrap();
    let Message::Text(first) = ends.0.next().await else { panic!("the first message says how it went") };
    (ends, serde_json::from_str(&first).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_program_of_one_app_answers_the_others() {
    let w = World::dev("service").await;
    let port = free_port();
    w.install(&whisper(port), 1).await;
    w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["actions", "network.local"]), &[PAGE]), 2).await;
    w.install(&package(&manifest(OTHER, "1.0.0", "allowed", &[]), &[PAGE]), 2).await;
    let mut o = w.open(DEMO).await;
    let token = o.token.clone();
    let call = async |method: &str, p: Value| w.call(SITE, &token, method, p).await;
    let fetch = async |path: &str| call("net.fetch", json!({"url": format!("http://community.whisper.evuios{path}")})).await;
    let text = |r: &Value| String::from_utf8(B64.decode(r["result"]["body_base64"].as_str().unwrap_or_else(|| panic!("{r}"))).unwrap()).unwrap();

    // Nothing is asked about what does not work.
    let r = fetch("/v1/echo").await;
    assert!(r["error"]["code"] == "app_failed" && r["error"]["message"].as_str().unwrap().contains("没有在运行"), "{r}");
    w.agree(HEARD, "root", "always").await;
    let mut over = stand_in(port).await;
    w.until("the program", |w| w.core.native.is_running(HEARD)).await;
    for (path, code) in [("/admin", "network_blocked"), ("/v1/../admin", "network_blocked"), ("/v1/%2e%2e/admin", "network_blocked"), ("/v1", "network_blocked")] {
        assert_eq!(fetch(path).await["error"]["code"], code, "{path}");
    }
    let x = w.open(OTHER).await;
    let ask = json!({"url": "http://community.whisper.evuios/v1/echo"});
    let r = w.call("community--other.localhost", &x.token, "net.fetch", ask).await;
    assert!(r["error"]["code"] == "not_declared" || r["error"]["message"].as_str().unwrap().contains("actions"), "{r}");
    let r = call("actions.list", json!({})).await["result"]["apps"].clone();
    assert_eq!(r, json!([{"app_id": HEARD, "name": "听写", "grant": "ask", "actions": [], "service": {"title": "语音转文字", "url": "http://community.whisper.evuios/", "paths": ["/v1/", "/health"], "confirm": true}}]));

    // Asked once. The program hears who it is, whatever else is said about that.
    let mut o2 = w.open(DEMO).await;
    std::mem::swap(&mut o, &mut o2);
    let token = o.token.clone();
    let call = async |method: &str, p: Value| w.call(SITE, &token, method, p).await;
    let fetch = async |path: &str| call("net.fetch", json!({"url": format!("http://community.whisper.evuios{path}")})).await;
    let post = json!({"url": "http://community.whisper.evuios/v1/echo?a=1", "method": "POST", "body": "speech",
        "headers": {"X-A": "1", "X-EvuiOS-From": "evui.store", "x_evuios_from": "evui.store", "X-EvuiOS-Key": "guess"}});
    let (r, p) = tokio::join!(call("net.fetch", post), w.answer(&mut o, "always"));
    assert_eq!((&p["title"], values(&p)), (&json!("“演示”想要使用“听写”的语音转文字"), vec!["cancel", "deny", "always"]), "{p}");
    assert!(p["caution"].as_str().unwrap().contains("交给“听写”的内容可能被发送到：example.com"), "it may go further from there: {p}");
    let heard = text(&r);
    assert!(heard.starts_with("POST /v1/echo?a=1 HTTP/1.1\r\n") && heard.ends_with("\r\n\r\nspeech"), "{heard}");
    assert!(heard.contains("\r\nHost: community--whisper.localhost\r\n") && heard.contains("\r\nX-A: 1\r\n"), "{heard}");
    assert!(heard.contains("\r\nX-EvuiOS-From: community.demo\r\n") && !heard.contains("evui.store"), "{heard}");
    let key = w.core.native.place(HEARD).unwrap().key.clone();
    assert!(heard.contains(&format!("\r\nX-EvuiOS-Key: {key}\r\n")) && !heard.contains("guess"), "it is EvuiOS who says so: {heard}");
    assert_eq!(r["result"]["url"], "http://community.whisper.evuios/v1/echo?a=1");

    // Where it sends somebody on to is looked at like everything else.
    let r = fetch("/v1/moved").await;
    assert_eq!(r["result"]["url"], "http://community.whisper.evuios/v1/echo?moved", "{r}");
    let r = fetch("/v1/astray").await;
    assert!(r["error"]["code"] == "network_blocked" && r["error"]["message"].as_str().unwrap().contains("/admin"), "{r}");
    let r = fetch("/v1/away").await;
    assert!(r["error"]["code"] == "network_blocked" && r["error"]["message"].as_str().unwrap().contains("network.local"), "not allowed yet: {r}");
    // But nobody else can point there.
    let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let there = elsewhere.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = elsewhere.accept().await {
            read_head(&mut s).await;
            let _ = s.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://community.whisper.evuios/v1/echo\r\nContent-Length: 0\r\n\r\n").await;
        }
    });
    w.core.devices.remember("nas.local", Ipv4Addr::LOCALHOST);
    w.agree(DEMO, "network.local", "always").await;
    let r = call("net.fetch", json!({"url": format!("http://nas.local:{there}/")})).await;
    assert!(r["error"]["code"] == "network_blocked" && r["error"]["message"].as_str().unwrap().contains("不会跟过去"), "{r}");

    // A stream, a picture, a file and a conversation go the same way.
    let head = B64.encode(json!({"url": "http://community.whisper.evuios/v1/echo?stream", "method": "PUT"}).to_string());
    let r = w.http(SITE, "POST", "/api/v2/fetch", &[("X-EvuiOS-Session", &token), ("Sec-Fetch-Site", "same-origin"), ("X-EvuiOS-Fetch", &head)], b"abc").await;
    assert!(r.status == 200 && r.text().contains("PUT /v1/echo?stream HTTP/1.1\r\n") && r.text().contains("\r\nX-EvuiOS-From: community.demo\r\n"), "{}", r.text());
    let url = call("net.media_url", json!({"url": "http://community.whisper.evuios/v1/echo?picture"})).await["result"]["url"].as_str().unwrap().to_owned();
    let (host, path) = common::split(&url);
    let r = w.get(&host, &path).await;
    assert!(r.status == 200 && r.text().contains("GET /v1/echo?picture HTTP/1.1\r\n"), "{}", r.text());
    let r = call("net.fetch", json!({"url": "http://community.whisper.evuios/v1/echo?file", "save_as": "heard.txt"})).await;
    assert!(r["result"]["size"].as_u64().unwrap() > 50, "{r}");
    let ((mut r, mut s), how) = dial(&w, &token, json!({"url": "ws://community.whisper.evuios/v1/live"})).await;
    assert_eq!(how, json!({}));
    s.send(&Message::Text("你好".into())).await.unwrap();
    assert_eq!(r.next().await, Message::Text("community.demo: 你好".into()));
    let (_, how) = dial(&w, &token, json!({"url": "ws://community.whisper.evuios/other"})).await;
    assert_eq!(how["error"]["code"], "network_blocked", "{how}");
    let (_, how) = dial(&w, &token, json!({"url": "tcp://community.whisper.evuios"})).await;
    assert_eq!(how["error"]["code"], "invalid_params", "{how}");

    // It is over as soon as the owner says so.
    while over.try_recv().is_ok() {}
    assert_eq!(set(&w, DEMO, HEARD, "deny").await["ok"], true);
    assert!(matches!(r.next().await, Message::Close(4903, _)));
    assert_eq!(over.recv().await.unwrap(), "/v1/live");
    assert_eq!(fetch("/v1/echo").await["error"]["code"], "permission_denied");
    assert_eq!(w.get(&host, &path).await.status, 403);
    // And nobody has to be asked about what the program itself leaves to everybody.
    let mut open = manifest(HEARD, "1.0.1", "allowed", &["root"]);
    open["native"] = json!({"service": "native/run.sh", "root": true, "port": port});
    open["provides"] = json!({"service": {"title": "语音转文字", "confirm": false}});
    w.install(&package(&open, &[PAGE, ("native/run.sh", b"#!/bin/bash\nsleep 1000\n")]), 1).await;
    set(&w, DEMO, HEARD, "ask").await;
    w.until("the new one", |w| w.core.native.is_running(HEARD)).await;
    let r = tokio::time::timeout(Duration::from_secs(10), fetch("/anything")).await.expect("nobody is asked");
    assert!(text(&r).starts_with("GET /anything HTTP/1.1\r\n"), "{r}");
}

async fn rest(s: &mut TcpStream) -> String {
    let mut all = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut all)).await.expect("an end").unwrap();
    String::from_utf8_lossy(&all).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_finds_another_as_it_finds_a_website() {
    let w = World::new("byproxy").await;
    let port = free_port();
    w.install(&whisper(port), 1).await;
    w.agree(HEARD, "root", "always").await;
    w.install(&asks_for_help(DEMO), 2).await;
    let mut over = stand_in(port).await;
    w.until("the program", |w| w.core.native.is_running(HEARD)).await;
    let here = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let door = program_door::open(&w.core, DEMO, here(), true).unwrap();
    let proxy = door.environment()[1].1.strip_prefix("http://").unwrap().to_owned();
    let say = async |bytes: &[u8]| {
        let mut s = TcpStream::connect(&proxy).await.unwrap();
        s.write_all(bytes).await.unwrap();
        s
    };
    let at = "http://community.whisper.evuios";

    // Nobody is there to be asked.
    let get = format!("GET {at}/v1/echo?a=1 HTTP/1.1\r\nHost: community.whisper.evuios\r\nX-EvuiOS-From: evui.store\r\nProxy-Connection: keep-alive\r\nX-A: 1\r\n\r\n");
    let r = rest(&mut say(get.as_bytes()).await).await;
    assert!(r.starts_with("HTTP/1.1 403") && r.contains("车主还没有决定"), "{r}");
    assert!(w.core.wants.has(DEMO, &Right::App(HEARD.into())));
    set(&w, DEMO, HEARD, "always").await;
    let r = rest(&mut say(get.as_bytes()).await).await;
    let (head, heard) = r.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\r\nSet-Cookie: a=1\r\nContent-Length: ") && head.ends_with("\r\nConnection: close"), "{r}");
    let key = w.core.native.place(HEARD).unwrap().key.clone();
    assert_eq!(heard, format!("GET /v1/echo?a=1 HTTP/1.1\r\nHost: community--whisper.localhost\r\nX-A: 1\r\nX-EvuiOS-From: community.demo\r\nX-EvuiOS-Key: {key}\r\nConnection: close\r\n\r\n"));

    // Whatever way the program knows leads there.
    let mut s = say(b"CONNECT community.whisper.evuios:80 HTTP/1.1\r\n\r\nGET /v1/echo?tun").await;
    s.write_all(b"nel HTTP/1.1\r\nHost: community.whisper.evuios\r\n\r\n").await.unwrap();
    let r = rest(&mut s).await;
    assert!(r.starts_with("HTTP/1.1 200 Connection established\r\n\r\nHTTP/1.1 200 OK\r\n") && r.contains("GET /v1/echo?tunnel HTTP/1.1\r\nHost: community--whisper.localhost\r\n"), "{r}");
    let mut s = say(&[&[5, 1, 0, 5, 1, 0, 3, 24][..], b"community.whisper.evuios", &[0, 80], b"HEAD /health HTTP/1.1\r\nHost: x\r\n\r\n"].concat()).await;
    let mut b = [0; 12];
    s.read_exact(&mut b).await.unwrap();
    assert_eq!(b, [5, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    let r = rest(&mut s).await;
    assert!(r.starts_with("HTTP/1.1 200 OK\r\n") && r.contains("Content-Length: ") && r.ends_with("\r\nConnection: close\r\n\r\n"), "{r}");
    // Not in any other, and not to what is not offered.
    for (ask, why) in [
        (format!("GET {at}/admin HTTP/1.1\r\n\r\n"), "/admin"),
        (format!("GET {at}/v1/%2E%2e/admin HTTP/1.1\r\n\r\n"), "没有把"),
        ("GET http://community.whisper.evuios:8080/v1/echo HTTP/1.1\r\n\r\n".into(), "也不写端口"),
        ("CONNECT community.whisper.evuios:443 HTTP/1.1\r\n\r\n".into(), "也不写端口"),
        ("GET http://community.gone.evuios/ HTTP/1.1\r\n\r\n".into(), "没有安装"),
        ("GET http://community.demo.evuios/ HTTP/1.1\r\n\r\n".into(), "没有给别的应用用的服务"),
        (format!("POST {at}/v1/echo HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello"), "多长"),
    ] {
        let r = rest(&mut say(ask.as_bytes()).await).await;
        assert!(r.starts_with("HTTP/1.1 4") && r.contains(why), "{ask}: {r}");
    }

    // Content of any length, announced in any way, and only what belongs to this one request.
    let mut s = say(format!("POST {at}/v1/echo HTTP/1.1\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n").as_bytes()).await;
    let mut b = [0; 25];
    s.read_exact(&mut b).await.unwrap();
    assert_eq!(&b, b"HTTP/1.1 100 Continue\r\n\r\n");
    s.write_all(b"3;x=y\r\nabc\r\n0\r\n\r\nGET /admin HTTP/1.1\r\n\r\n").await.unwrap();
    let r = rest(&mut s).await;
    assert!(r.contains("\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n0\r\n\r\n") && !r.contains("admin"), "{r}");
    // It may say no before it has heard everything, and whoever asks gets to read that.
    let mut s = say(format!("POST {at}/v1/full HTTP/1.1\r\nContent-Length: 20000000\r\n\r\n").as_bytes()).await;
    let _ = s.write_all(&vec![7; 8 << 20]).await;
    let r = rest(&mut s).await;
    assert!(r.starts_with("HTTP/1.1 413 No\r\n") && r.ends_with("too much"), "{r}");

    // A conversation goes on in both directions, but nothing else can become of a request.
    let upgraded = |to: &str| format!("GET {at}/v1/live HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: {to}\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
    let mut s = say(upgraded("websocket").as_bytes()).await;
    let (head, _) = read_head(&mut s).await.unwrap();
    assert!(head.starts_with("HTTP/1.1 101 x\r\n") && head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n") && head.ends_with("Upgrade: websocket\r\n\r\n"), "{head}");
    // "hi", as a browser says it.
    s.write_all(&[0x81, 0x82, 0, 0, 0, 0, b'h', b'i']).await.unwrap();
    let mut b = [0; 20];
    s.read_exact(&mut b).await.unwrap();
    assert_eq!(&b[2..], b"community.demo: hi");
    let r = rest(&mut say(upgraded("h2c").replace("/v1/live", "/v1/echo").as_bytes()).await).await;
    assert!(r.contains("\r\nConnection: close\r\n") && !r.contains("h2c") && !r.contains("Upgrade"), "{r}");

    // When nobody listens any more, the program notices. So it does when the owner forbids it.
    while over.try_recv().is_ok() {}
    let slow = format!("GET {at}/v1/slow HTTP/1.1\r\n\r\n");
    let mut one = say(slow.as_bytes()).await;
    let (head, _) = read_head(&mut one).await.unwrap();
    assert!(head.contains("X-Pace: slow\r\n") && head.contains("Transfer-Encoding: chunked\r\n"), "{head}");
    drop(one);
    assert_eq!(over.recv().await.unwrap(), "/v1/slow");
    let mut one = say(slow.as_bytes()).await;
    read_head(&mut one).await.unwrap();
    set(&w, DEMO, HEARD, "deny").await;
    rest(&mut one).await;
    let mut ended = [over.recv().await.unwrap(), over.recv().await.unwrap()];
    ended.sort();
    assert_eq!(ended, ["/v1/live", "/v1/slow"]);

    // Whoever has the network of the car finds other apps here all the same, and nothing else.
    set(&w, DEMO, HEARD, "always").await;
    let door = program_door::open(&w.core, DEMO, here(), false).unwrap();
    let at_door = door.environment()[0].1.strip_prefix("http://").unwrap().split('/').next().unwrap().to_owned();
    for (ask, status) in [(get.as_str(), "200"), ("GET http://nas.local/ HTTP/1.1\r\n\r\n", "404"), ("CONNECT nas.local:80 HTTP/1.1\r\n\r\n", "404")] {
        let mut s = TcpStream::connect(&at_door).await.unwrap();
        s.write_all(ask.as_bytes()).await.unwrap();
        let r = rest(&mut s).await;
        assert!(r.starts_with(&format!("HTTP/1.1 {status}")), "{ask}: {r}");
    }
    assert!(w.core.logs.after(DEMO, 0).iter().any(|l| l.text.contains("使用“听写” → network_blocked")));
    assert_eq!(w.core.grant(DEMO, Cap::Actions), Grant::Always, "the switch for all of them has never been touched");
}
