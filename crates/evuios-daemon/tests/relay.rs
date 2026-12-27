//! The page of an app and the program of the same app: what goes from one to the other, and what does not.

mod common;

use std::time::{Duration, Instant};

use common::{Answer, DEMO, SITE, TO_A_PAGE, World, free_port, http, manifest, package};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// An app whose pages come from its program. This one only says what it was told and then does nothing: in
/// the network of the car the test itself can stand in for it.
fn app(port: u16) -> Vec<u8> {
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["root"]);
    m["native"] = json!({"service": "native/run.sh", "root": true, "port": port});
    let script = b"#!/bin/bash\ncd \"$EVUIOS_DATA_DIR\"\necho \"$PORT $EVUIOS_PAGE_KEY\" >told.new\nmv told.new told\nsleep 1000\n";
    package(&m, &[("http/app.css", b"body{}"), ("http/docs/a+b.html", b"<title>docs</title>"), ("native/run.sh", script)])
}

async fn agree(w: &World, grant: &str) {
    let r = w.system("app.set_grant", json!({"app_id": DEMO, "cap": "root", "grant": grant})).await;
    assert_eq!(r["ok"], true, "{r}");
}

/// The page of the program, in pieces that say nothing by themselves.
const HOME: [&[u8]; 4] = [b"<!-- home -->\n<!doctype html><ht", b"ml><he", b"ad><meta charset=gbk><title>\xc4\xe3</title></head>", b"<body>hi</body></html>"];

/// Answers at `port`, and says how it was asked.
async fn stand_in(port: u16) -> mpsc::UnboundedReceiver<String> {
    let l = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let (heard, all) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(answer(s, heard.clone()));
        }
    });
    all
}

async fn answer(mut s: TcpStream, heard: mpsc::UnboundedSender<String>) {
    let mut all = Vec::new();
    let end = loop {
        let mut b = [0; 4096];
        let Ok(n @ 1..) = s.read(&mut b).await else { return };
        all.extend_from_slice(&b[..n]);
        if let Some(i) = all.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let mut body = all.split_off(end);
    let head = String::from_utf8(all).unwrap();
    let path = head.split([' ', '?']).nth(1).unwrap().to_owned();
    let size = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |n| n.parse::<usize>().unwrap());
    heard.send(head).unwrap();
    let mut say = async |what: &[u8]| s.write_all(what).await.unwrap();
    match path.as_str() {
        "/" => {
            say(b"HTTP/1.1 200 OK\r\nContent-Type: Text/HTML\r\nTransfer-Encoding: chunked\r\nSet-Cookie: a=1\r\nset-cookie: b=2; Path=/; Domain=nas.example; SameSite=Lax; secure; HttpOnly\r\nETag: \"1\"\r\nCache-Control: max-age=600\r\n").await;
            say(b"Content-Security-Policy: default-src 'none'\r\nX-Frame-Options: DENY\r\nKeep-Alive: timeout=5\r\n\r\n").await;
            for p in HOME {
                say(&[format!("{:x}\r\n", p.len()).as_bytes(), p, b"\r\n"].concat()).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            say(b"0\r\n\r\n").await;
        }
        "/data" => say(b"HTTP/1.1 201 Made it\r\nContent-Type: text/html\r\nX-Name: caf\xe9\r\nLocation: /next?a=1\r\nETag: \"1\"\r\nX-Accel-Redirect: /secret\r\nSet-Cookie: a=1\r\nContent-Length: 11\r\n\r\n<p>part</p>").await,
        "/upload" => {
            let mut b = vec![0; 1 << 16];
            let mut n = body.len();
            while n < size {
                n += s.read(&mut b).await.unwrap();
            }
            let last = if size > body.len() { b[0] } else { body.pop().unwrap_or(0) };
            s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{n:08} {}", last as char).as_bytes()).await.unwrap();
        }
        "/refuse" => say(b"HTTP/1.1 413 No\r\nContent-Length: 8\r\n\r\ntoo much").await,
        "/live" => {
            say(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: x\r\n\r\nWELCOME").await;
            let mut b = [0; 1024];
            while let Ok(n @ 1..) = s.read(&mut b).await {
                s.write_all(&b[..n].to_ascii_uppercase()).await.unwrap();
                if b[..n].ends_with(b"bye") {
                    return;
                }
            }
        }
        "/news" => {
            say(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n").await;
            for n in 0.. {
                if s.write_all(format!("data: {n}\n\n").as_bytes()).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
        "/nonsense" => say(b"SSH-2.0-OpenSSH_9\r\n\r\n").await,
        _ => {}
    }
}

/// A connection on which more follows than one answer.
async fn talk(port: u16, host: &str, path: &str, more: &str) -> (TcpStream, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\n{more}\r\n").as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0; 1];
        if s.read(&mut b).await.unwrap() == 0 {
            break;
        }
        head.push(b[0]);
    }
    (s, String::from_utf8(head).unwrap())
}

async fn hear(s: &mut TcpStream, n: usize) -> String {
    let mut b = vec![0; n];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut b)).await.expect("an answer").unwrap();
    String::from_utf8(b).unwrap()
}

async fn ends(s: &mut TcpStream) {
    let mut b = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut b)).await.expect("an end");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_in_the_package_is_answered_by_the_program() {
    let w = World::new("relay").await;
    let port = free_port();
    assert_eq!(w.install(&app(port), 1).await["ok"], true);
    let own = [("Sec-Fetch-Site", "same-origin"), ("Sec-Fetch-Mode", "cors")];
    let ask = async |method: &str, path: &str, more: &[(&str, &str)], body: &[u8]| w.http(SITE, method, path, &[&own, more].concat(), body).await;
    let page = async |path: &str| w.http(SITE, "GET", path, &TO_A_PAGE, b"").await;

    // It does not run yet. Whoever opens the page finds out why, and can do something about it.
    let r = page("/").await;
    assert_eq!((r.status, &r.info("__WHY__")["why"]), (503, &json!("")), "{}", r.text());
    let token = r.info("__EVUIOS__")["session"].as_str().unwrap().to_owned();
    assert_eq!(w.call(SITE, &token, "native.status", json!({})).await["result"]["waiting"], true);
    let r = ask("GET", "/data", &[], b"").await;
    assert!(r.status == 503 && r.json()["error"]["message"].as_str().unwrap().contains("没有运行"), "{}", r.text());

    // It is just coming up: nobody has to try again.
    agree(&w, "always").await;
    w.until("it to begin", |w| w.core.native.is_starting(DEMO) || w.core.native.is_running(DEMO)).await;
    let late = async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        stand_in(port).await
    };
    let (r, mut heard) = tokio::join!(page("/"), late);
    let told = w.core.apps.data_dir(DEMO).unwrap().join("told");
    w.until("it to say what it knows", |_| told.exists()).await;
    let told = std::fs::read_to_string(told).unwrap();
    let (at, key) = told.trim().split_once(' ').unwrap();
    assert!(at == port.to_string() && key.len() == 32, "{told}");
    let asked = heard.recv().await.unwrap();
    assert!(asked.starts_with("GET / HTTP/1.1\r\nHost: ") && asked.contains(&format!("\r\nX-EvuiOS-Key: {key}\r\nConnection: close\r\n\r\n")), "{asked}");

    // Its page is a page of the app like any other, whatever it is written in.
    let whole = r.whole();
    let [start, end] = [&b"<!-- home -->\n<!doctype html><html><head><script>window.__EVUIOS__={"[..], b"</script><meta charset=gbk><title>\xc4\xe3</title></head><body>hi</body></html>"];
    assert!(r.status == 200 && whole.starts_with(start) && whole.ends_with(end), "{}", r.text());
    let token = r.info("__EVUIOS__")["session"].as_str().unwrap().to_owned();
    assert_eq!(w.call(SITE, &token, "storage.list", json!({})).await["ok"], true);
    assert_eq!((r.header("set-cookie"), r.header("cache-control"), r.header("content-type")), (vec!["a=1; SameSite=None; Secure; Partitioned", "b=2; Path=/; HttpOnly; SameSite=None; Secure; Partitioned"], vec!["no-store"], vec!["Text/HTML"]));
    assert!(r.header("etag").is_empty() && r.header("x-frame-options").is_empty() && r.header("keep-alive").is_empty(), "{}", r.head);
    assert!(matches!(r.header("content-security-policy")[..], [p] if p.contains("frame-ancestors http://127.0.0.1")), "{}", r.head);

    // Everything else goes there and back as it is.
    let r = ask("PATCH", "/data?q=1%202&q=3", &[("Accept-Encoding", "gzip"), ("If-None-Match", "\"1\""), ("cookie", "a=1"), ("HX-Request", "true"), ("X-EvuiOS-Session", &token), ("X-EvuiOS-Key", "guess")], b"").await;
    assert_eq!((r.status, r.text().as_str()), (201, "<p>part</p>"));
    assert!(r.head.starts_with("HTTP/1.1 201 Made it\r\n") && r.head.contains("\r\nLocation: /next?a=1\r\nETag: \"1\"\r\n"), "{}", r.head);
    let asked = heard.recv().await.unwrap();
    assert!(asked.starts_with("PATCH /data?q=1%202&q=3 HTTP/1.1\r\n"), "{asked}");
    for kept in ["\r\nAccept-Encoding: gzip\r\nIf-None-Match: \"1\"\r\ncookie: a=1\r\nHX-Request: true\r\n", &format!("\r\nX-EvuiOS-Key: {key}\r\n")] {
        assert!(asked.contains(kept), "{asked}");
    }
    assert!(!asked.contains(&token) && !asked.contains("guess"), "{asked}");
    // Whoever opens a page gets it anew, and as text.
    let again = [&TO_A_PAGE[..], &[("Accept-Encoding", "gzip"), ("If-None-Match", "\"1\""), ("Range", "bytes=0-1")]].concat();
    assert_eq!(w.http(SITE, "GET", "/", &again, b"").await.status, 200);
    let asked = heard.recv().await.unwrap();
    assert!(!["Encoding", "If-None", "Range"].iter().any(|x| asked.contains(x)), "{asked}");

    // The package comes first, and what belongs to EvuiOS stays there.
    for (path, text) in [("/app.css", "body{}"), ("/docs/a+b.html", "docs"), ("/docs/a%2Bb.html", "docs"), ("/sdk/v1/evuios.css", "--evui-"), ("/api/v2/call", "not_supported")] {
        let r = w.http(SITE, "GET", path, &[&own[..], &[("X-EvuiOS-Session", &token)]].concat(), b"").await;
        assert!(r.text().contains(text), "{path}: {} {}", r.head, r.text());
    }
    assert!(heard.try_recv().is_err());
    assert_eq!(ask("POST", "/app.css", &[], b"").await.status, 502, "it has nothing to say to that");
    assert!(heard.recv().await.unwrap().starts_with("POST /app.css "));
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_between_a_page_and_its_program_has_a_limit() {
    let w = World::new("relaybig").await;
    let port = free_port();
    w.install(&app(port), 1).await;
    agree(&w, "always").await;
    let _heard = stand_in(port).await;
    let own = [("Sec-Fetch-Site", "same-origin")];

    // More than EvuiOS itself would take from anybody.
    let mut big = vec![b'.'; 40_000_000];
    let r = w.http(SITE, "POST", "/upload", &own, &big).await;
    assert_eq!((r.status, r.text().as_str()), (200, "40000000 ."));
    // Who has heard enough says so at once.
    big.truncate(20_000_000);
    let r = w.http(SITE, "PUT", "/refuse", &own, &big).await;
    assert_eq!((r.status, r.text().as_str()), (413, "too much"));

    // Something that never ends arrives while it is being said.
    let (mut s, head) = talk(w.port, SITE, "/news", "Sec-Fetch-Site: same-origin\r\n").await;
    assert!(head.contains("text/event-stream"), "{head}");
    assert_eq!(hear(&mut s, 27).await, "data: 0\n\ndata: 1\n\ndata: 2\n\n");
    drop(s);

    // A connection both ways, as long as both want it.
    let origin = format!("http://{SITE}:{}", w.port);
    let live = async |origin: &str| talk(w.port, SITE, "/live", &format!("Origin: {origin}\r\nConnection: keep-alive, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: x\r\n")).await;
    let (mut s, head) = live(&origin).await;
    assert!(head.starts_with("HTTP/1.1 101 ") && head.contains("Upgrade: websocket\r\n") && head.contains("Sec-WebSocket-Accept: x\r\n"), "{head}");
    assert_eq!(hear(&mut s, 7).await, "WELCOME");
    for word in ["one", "two"] {
        s.write_all(word.as_bytes()).await.unwrap();
        assert_eq!(hear(&mut s, 3).await, word.to_uppercase());
    }
    s.write_all(b"goodbye").await.unwrap();
    assert_eq!(hear(&mut s, 7).await, "GOODBYE");
    ends(&mut s).await;

    // It ends with the program.
    let (mut s, _) = live(&origin).await;
    assert_eq!(hear(&mut s, 7).await, "WELCOME");
    let (_, head) = live("https://elsewhere.example").await;
    assert!(head.starts_with("HTTP/1.1 403 "), "{head}");
    s.write_all(b"bye").await.unwrap();
    assert_eq!(hear(&mut s, 3).await, "BYE");
    ends(&mut s).await;

    // Nothing, or something that is not an answer.
    for (path, why) in [("/gone", "没有回答"), ("/nonsense", "不是 HTTP")] {
        let r = w.http(SITE, "GET", path, &own, b"").await;
        assert!(r.status == 502 && r.text().contains(why), "{path}: {} {}", r.head, r.text());
        let r = w.http(SITE, "GET", path, &TO_A_PAGE, b"").await;
        assert!(r.info("__WHY__")["why"].as_str().unwrap().contains(why), "{}", r.text());
    }
    assert!(w.core.logs.after(DEMO, 0).iter().any(|l| l.text.contains("不是 HTTP")));
}

/// Somebody else's page can open one of the app, and that is all.
#[tokio::test(flavor = "multi_thread")]
async fn only_its_own_pages_talk_to_a_program() {
    let w = World::new("relaywho").await;
    let port = free_port();
    w.install(&app(port), 1).await;
    agree(&w, "always").await;
    let mut heard = stand_in(port).await;
    let origin = format!("http://{SITE}:{}", w.port);
    let ask = async |method: &str, headers: &[(&str, &str)]| w.http(SITE, method, "/data", headers, b"").await.status;
    for (method, headers) in [
        ("GET", &[("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Mode", "cors")][..]),
        ("GET", &[("Sec-Fetch-Site", "same-site"), ("Sec-Fetch-Mode", "no-cors")]),
        ("POST", &[("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Mode", "navigate")]),
        ("OPTIONS", &[("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Mode", "cors"), ("Access-Control-Request-Method", "PUT")]),
        ("POST", &[("Origin", "http://community--other.localhost:49600")]),
        ("POST", &[("Origin", "null")]),
        ("GET", &[("Upgrade", "websocket")]),
    ] {
        assert_eq!(ask(method, headers).await, 403, "{method} {headers:?}");
    }
    assert!(heard.try_recv().is_err(), "it does not even hear of them");
    for (method, headers) in [
        ("GET", &[("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Mode", "navigate")][..]),
        ("POST", &[("Sec-Fetch-Site", "same-origin"), ("Sec-Fetch-Mode", "navigate")]),
        ("GET", &[("Sec-Fetch-Site", "none"), ("Sec-Fetch-Mode", "navigate")]),
        ("OPTIONS", &[("Sec-Fetch-Site", "same-origin"), ("Sec-Fetch-Mode", "cors")]),
        ("POST", &[("Origin", &*origin)]),
        ("GET", &[]),
    ] {
        assert_eq!(ask(method, headers).await, 201, "{method} {headers:?}");
        assert!(heard.recv().await.unwrap().starts_with(method));
    }
    // One of its extra hosts only delivers pictures.
    assert_eq!(w.http(&format!("live-1.{SITE}"), "GET", "/data", &[], b"").await.status, 404);
}

/// On a phone or computer elsewhere the page is on the site of EvuiOS, in a frame without an origin.
#[tokio::test(flavor = "multi_thread")]
async fn far_away_a_program_learns_nothing_about_the_owner() {
    const NAME: &str = "car.example.com";
    let w = World::new("relayfar").await;
    let port = free_port();
    w.install(&app(port), 1).await;
    agree(&w, "always").await;
    let mut heard = stand_in(port).await;
    let through = async |method: &str, path: &str, more: &[(&str, &str)], body: &[u8]| -> Answer {
        let proxy = [("X-Forwarded-For", "203.0.113.9"), ("CF-Connecting-IP", "203.0.113.9"), ("Tailscale-User-Login", "me@example.com")];
        http(w.remote, NAME, method, path, &[&proxy, more].concat(), body).await
    };
    w.system("privacy.configure", json!({"new_passcode": "2468"})).await;
    let open = through("POST", "/api/v2/privacy/unlock", &[("Origin", &format!("https://{NAME}:{}", w.remote))], br#"{"passcode":"2468"}"#).await;
    let cookie = open.header("set-cookie")[0].split(';').next().unwrap().to_owned();
    let mine = [("Cookie", cookie.as_str()), ("X-EvuiOS-Owner", w.core.keys.owner.as_str())];
    let desk = through("GET", "/", &mine, b"").await.info("__SYS__");
    let system = async |method: &str, params: Value| through("POST", "/api/v2/system/call", &mine, json!({"method": method, "params": params}).to_string().as_bytes()).await.json();
    let shell = system("shell.open", json!({"page": desk["page"], "app_id": DEMO})).await["result"].clone();
    let base = shell["src"].as_str().unwrap().trim_end_matches('/').to_owned();

    // Not encrypted all the way, so the browser does not say what it wants to do with the answer.
    let accept = ("Accept", "text/html,application/xhtml+xml");
    let r = through("GET", &format!("{base}/"), &[accept, mine[0]], b"").await;
    assert_eq!(r.info("__EVUIOS__")["base"], base.as_str());
    assert!(r.header("set-cookie").is_empty() && r.header("referrer-policy") == ["same-origin"], "{}", r.head);
    assert!(r.header("content-security-policy")[0].contains("; sandbox allow-scripts"), "{}", r.head);
    assert!(heard.recv().await.unwrap().starts_with("GET / HTTP/1.1\r\n"));

    let more = [mine[0], ("Origin", "null"), ("Authorization", "Basic b3duZXI6c2VjcmV0"), ("X-Mine", "1"), ("X-EvuiOS-View", "car"), ("X-Forwarded-Proto", "https"), ("Remote-User", "me")];
    let r = through("POST", &format!("{base}/data?a=1"), &more, b"").await;
    assert_eq!((r.status, r.text().as_str()), (201, "<p>part</p>"));
    assert_eq!((r.header("location"), r.header("access-control-allow-origin")), (vec![&*format!("{base}/next?a=1")], vec!["*"]));
    assert!(r.header("set-cookie").is_empty() && r.header("x-accel-redirect").is_empty(), "{}", r.head);
    let asked = heard.recv().await.unwrap();
    let rest = asked.strip_prefix("POST /data?a=1 HTTP/1.1\r\n").unwrap_or_else(|| panic!("{asked}"));
    let names: Vec<&str> = rest.lines().filter_map(|l| Some(l.split_once(": ")?.0)).collect();
    assert_eq!(names, ["Host", "Content-Length", "X-Mine", "X-Forwarded-Prefix", "X-EvuiOS-View", "X-EvuiOS-Key", "Connection"], "{asked}");
    assert!(asked.contains(&format!("\r\nX-Forwarded-Prefix: {base}\r\nX-EvuiOS-View: remote\r\n")));
    // What the page itself says about who it is gets there.
    through("GET", &format!("{base}/data"), &[("Authorization", "Bearer x")], b"").await;
    assert!(heard.recv().await.unwrap().contains("\r\nAuthorization: Bearer x\r\n"));
    // It has to be allowed to ask first.
    let r = through("OPTIONS", &format!("{base}/data"), &[("Origin", "null"), ("Access-Control-Request-Method", "DELETE")], b"").await;
    assert_eq!((r.status, r.header("access-control-allow-methods")), (204, vec!["*"]));
    let r = through("GET", &format!("{base}/app.css"), &[], b"").await;
    assert_eq!((r.status, r.text().as_str()), (200, "body{}"));
    assert!(heard.try_recv().is_err());

    // All of it ends with the frame.
    let (mut s, head) = talk(w.remote, NAME, &format!("{base}/live"), "Upgrade: websocket\r\n").await;
    assert!(head.starts_with("HTTP/1.1 101 "), "{head}");
    assert_eq!(hear(&mut s, 7).await, "WELCOME");
    assert_eq!(system("shell.close", json!({"page": shell["page"]})).await["ok"], true);
    let began = Instant::now();
    ends(&mut s).await;
    assert!(began.elapsed() < Duration::from_secs(3));
    assert_eq!(through("GET", &format!("{base}/data"), &[], b"").await.status, 404);
}

/// The cookie of the passcode is for EvuiOS alone, so the sites of apps have to know by themselves.
#[tokio::test(flavor = "multi_thread")]
async fn a_locked_screen_shows_no_app_either() {
    let w = World::new("lockedapp").await;
    let port = free_port();
    w.install(&app(port), 1).await;
    agree(&w, "always").await;
    let _heard = stand_in(port).await;
    let status = async |path: &str, headers: &[(&str, &str)]| w.http(SITE, "GET", path, headers, b"").await.status;
    let token = w.http(SITE, "GET", "/", &TO_A_PAGE, b"").await.info("__EVUIOS__")["session"].as_str().unwrap().to_owned();
    assert_eq!(w.call(SITE, &token, "storage.list", json!({})).await["ok"], true);

    w.system("privacy.configure", json!({"new_passcode": "2468", "policy": "in_car_and_remote"})).await;
    let r = w.http(SITE, "GET", "/", &TO_A_PAGE, b"").await;
    assert_eq!((r.status, r.header("location")), (302, vec![&*format!("http://127.0.0.1:{}/open/{DEMO}", w.port)]));
    for path in ["/data", "/app.css", "/api/v2/events", "/sdk/v1/evuios.js"] {
        assert_eq!(status(path, &[]).await, 423, "{path}");
    }
    let r = w.call(SITE, &token, "storage.list", json!({})).await;
    assert!(r["error"]["message"].as_str().unwrap().contains("已锁定"), "{r}");

    let own = format!("http://127.0.0.1:{}", w.port);
    assert_eq!(w.http("127.0.0.1", "POST", "/api/v2/privacy/unlock", &[("Origin", &own)], br#"{"passcode":"2468"}"#).await.status, 200);
    assert_eq!((status("/", &TO_A_PAGE).await, status("/data", &[]).await), (200, 201));
}

/// Only Linux can keep programs apart, and there only root.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn programs_kept_apart_can_all_listen_at_the_same_port() {
    if let Err(e) = evuios_daemon::cage::Room::new(None) {
        eprintln!("skipped, because nothing can be kept apart here: {e}");
        return;
    }
    let server = br#"
import http.server, os, sys, urllib.request

class Site(http.server.BaseHTTPRequestHandler):
    def answer(self, what):
        ours = self.headers["X-EvuiOS-Key"] == os.environ["EVUIOS_PAGE_KEY"]
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.end_headers()
        self.wfile.write(f"<title>{sys.argv[1]} {os.getuid() >= 100000} {ours} {what}</title>".encode())

    def do_GET(self):
        if self.path == "/ask":
            return self.answer(urllib.request.urlopen("http://community.two.evuios/told").read().decode())
        self.answer(f"{self.path} {self.headers['X-EvuiOS-From']}")

    def do_POST(self):
        self.answer(len(self.rfile.read(int(self.headers["Content-Length"]))))

http.server.ThreadingHTTPServer(("127.0.0.1", int(os.environ["PORT"])), Site).serve_forever()
"#;
    let w = World::new("relayapart").await;
    let apps = ["community.one", "community.two"];
    for id in apps {
        let mut m = manifest(id, "1.0.0", "allowed", &["actions"]);
        m["native"] = json!({"service": "native/run.sh", "port": 8080});
        m["provides"] = json!({"service": {"title": "问答"}});
        let run = format!("#!/bin/bash\nexec python3 \"$EVUIOS_APP_DIR/native/server.py\" {id}\n");
        let r = w.install(&package(&m, &[("native/run.sh", run.as_bytes()), ("native/server.py", server)]), 1).await;
        assert_eq!(r["ok"], true, "{r}");
    }
    let content = vec![b'x'; 5_000_000];
    for id in apps {
        // Python takes a moment to begin with.
        let o = w.open(id).await;
        assert_eq!(w.call(&site(id), &o.token, "native.status", json!({})).await["result"]["running"], true);
        let r = w.http(&site(id), "GET", "/a?b", &TO_A_PAGE, b"").await;
        assert!(r.text().ends_with(&format!("</script><title>{id} True True /a?b None</title>\r\n0\r\n\r\n")), "{}", r.text());
        let r = w.http(&site(id), "POST", "/", &[("Sec-Fetch-Site", "same-origin")], &content).await;
        assert_eq!(r.text(), format!("<title>{id} True True 5000000</title>"));
    }
    // The way out that it has for everything else leads one to the other as well, if the owner agrees.
    let ask = async || w.http(&site(apps[0]), "GET", "/ask", &[("Sec-Fetch-Site", "same-origin")], b"").await;
    assert_eq!(w.system("app.set_partner", json!({"app_id": apps[0], "other": apps[1], "grant": "always"})).await["ok"], true);
    assert_eq!(ask().await.text(), "<title>community.one True True <title>community.two True True /told community.one</title></title>");
    assert_eq!(w.system("app.set_partner", json!({"app_id": apps[0], "other": apps[1], "grant": "deny"})).await["ok"], true);
    assert_ne!(ask().await.status, 200);
}

#[cfg(target_os = "linux")]
fn site(app_id: &str) -> String {
    format!("{}.localhost", evpkg_spec::host_label(app_id))
}
