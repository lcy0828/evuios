//! A daemon on a free port with a pretend car, and just enough HTTP to talk to it like a browser.
#![allow(dead_code)]

#[cfg(target_os = "linux")]
pub mod car;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use evpkg_spec::sign_payload_ed25519;
use evuios_daemon::core::Core;
use evuios_daemon::{Config, simulator};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const DEMO: &str = "community.demo";
pub const SITE: &str = "community--demo.localhost";

pub struct Answer {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|_| panic!("not JSON ({}): {}", self.status, self.text()))
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    /// Without the sizes in between, and complete.
    pub fn whole(&self) -> Vec<u8> {
        assert!(self.head.to_ascii_lowercase().contains("transfer-encoding: chunked"), "{}", self.head);
        let (mut rest, mut all) = (&self.body[..], Vec::new());
        loop {
            let i = rest.windows(2).position(|w| w == b"\r\n").expect("a size");
            let n = usize::from_str_radix(std::str::from_utf8(&rest[..i]).unwrap(), 16).unwrap();
            let (piece, end) = rest[i + 2..].split_at(n);
            all.extend_from_slice(piece);
            rest = end.strip_prefix(b"\r\n").expect("the end of a piece");
            if n == 0 {
                assert!(rest.is_empty());
                return all;
            }
        }
    }
    pub fn header(&self, name: &str) -> Vec<&str> {
        self.head.lines().filter_map(|l| l.split_once(": ")).filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v).collect()
    }
    /// The block EvuiOS puts at the start of a page.
    pub fn info(&self, name: &str) -> Value {
        let t = self.text();
        let from = t.split_once(&format!("window.{name}=")).unwrap_or_else(|| panic!("no {name}: {t}")).1;
        serde_json::from_str(from.split_once(";</script>").unwrap().0).unwrap()
    }
}

pub struct World {
    pub core: Arc<Core>,
    pub port: u16,
    /// The entrance for everybody but the car's screen.
    pub remote: u16,
    pub panel: u16,
    pub root: PathBuf,
    before_it_goes: Option<Box<dyn FnOnce() + Send + Sync>>,
}

/// An app's page inside its shell on the car's screen.
pub struct Open {
    pub shell: Value,
    pub token: String,
    pub events: Events,
}

pub struct Events {
    stream: TcpStream,
    buf: String,
    /// What the browser would repeat when it comes back.
    pub last: String,
}

impl Events {
    /// From any daemon, with what the browser there sends along.
    pub async fn over(port: u16, host: &str, path: &str, headers: &[(&str, &str)]) -> Self {
        let mut stream = send(port, host, "GET", path, headers, b"").await;
        let mut buf = String::new();
        while !buf.contains("\r\n\r\n") {
            let mut b = [0u8; 4096];
            let n = stream.read(&mut b).await.unwrap();
            assert!(n > 0, "no event stream");
            buf.push_str(&String::from_utf8_lossy(&b[..n]));
        }
        assert!(buf.contains("text/event-stream"), "{buf}");
        let rest = buf.split_once("\r\n\r\n").unwrap().1.to_owned();
        Self { stream, buf: rest, last: String::new() }
    }

    /// Skips everything until this event arrives.
    pub async fn next(&mut self, name: &str) -> Value {
        let wait = async {
            loop {
                let (n, data) = self.any().await;
                if n == name {
                    return data;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(12), wait).await.unwrap_or_else(|_| panic!("no event {name}"))
    }

    pub async fn any(&mut self) -> (String, Value) {
        loop {
            while let Some(i) = self.buf.find("\n\n") {
                let line: String = self.buf.drain(..i + 2).collect();
                if let Some(id) = line.lines().find_map(|l| l.strip_prefix("id: ")) {
                    self.last = id.to_owned();
                }
                if let Some(d) = line.lines().find_map(|l| l.strip_prefix("data: ")) {
                    let v: Value = serde_json::from_str(d).unwrap();
                    return (v["name"].as_str().unwrap().to_owned(), v["data"].clone());
                }
            }
            let mut b = [0u8; 8192];
            let n = self.stream.read(&mut b).await.unwrap();
            assert!(n > 0, "event stream ended");
            self.buf.push_str(&String::from_utf8_lossy(&b[..n]));
        }
    }
}

/// What a browser says when the desk opens the page of an app in its frame.
pub const TO_A_PAGE: [(&str, &str); 3] = [("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Mode", "navigate"), ("Accept", "text/html,application/xhtml+xml,*/*;q=0.8")];

/// Not one that the system hands out by itself: another test could get it before it is used.
pub fn free_port() -> u16 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    loop {
        let n = std::process::id() as usize * 37 + NEXT.fetch_add(1, Relaxed);
        let port = 20_000 + (n % 10_000) as u16;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

/// Makes this test the browser on the car's screen.
pub fn on_screen(root: &Path) {
    std::fs::write(root.join(evuios_daemon::browser::FILE), std::env::current_exe().unwrap().to_str().unwrap()).unwrap();
}

/// The programs that this one has started.
pub fn children(pid: u32) -> Vec<i32> {
    if cfg!(target_os = "linux") {
        return evuios_daemon::procs::all().into_iter().filter(|p| p.parent == pid as i32).map(|p| p.pid).collect();
    }
    let out = std::process::Command::new("pgrep").args(["-P", &pid.to_string()]).output().unwrap();
    String::from_utf8(out.stdout).unwrap().lines().map(|l| l.trim().parse().unwrap()).collect()
}

pub fn kill(pid: i32, signal: i32) {
    // SAFETY: a plain C call; every caller names a program of its own.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0, "{pid} is not there");
}

async fn send(port: u16, host: &str, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut h = format!("{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    s.write_all(&[h.as_bytes(), b"\r\n", body].concat()).await.unwrap();
    s
}

/// What is said before any of the content has come: to go on, or why not.
pub async fn said(s: &mut TcpStream) -> String {
    let (mut all, mut b) = (Vec::new(), [0; 1024]);
    while all != b"HTTP/1.1 100 Continue\r\n\r\n" {
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut b)).await.expect("an answer").unwrap();
        if n == 0 {
            break;
        }
        all.extend_from_slice(&b[..n]);
    }
    String::from_utf8_lossy(&all).into_owned()
}

/// To any daemon, also one that runs in a process of its own.
pub async fn http(port: u16, host: &str, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Answer {
    let mut s = send(port, host, method, path, headers, body).await;
    let mut all = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(60), s.read_to_end(&mut all)).await;
    read.unwrap_or_else(|_| panic!("{method} {path} never ended")).unwrap();
    let i = all.windows(4).position(|w| w == b"\r\n\r\n").expect("an answer");
    let head = String::from_utf8_lossy(&all[..i]).into_owned();
    Answer { status: head.split(' ').nth(1).unwrap().parse().unwrap(), head, body: all[i + 4..].to_vec() }
}

/// `http://host:port/path` as the host and the path that a browser would ask for.
pub fn split(url: &str) -> (String, String) {
    let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    (host.split(':').next().unwrap().to_owned(), format!("/{path}"))
}

pub fn signature(packed: &[u8], key: u8) -> String {
    B64.encode(serde_json::to_vec(&sign_payload_ed25519(&[key; 32], packed)).unwrap())
}

pub fn package(manifest: &Value, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut all = vec![("evpkg.json".to_owned(), manifest.to_string().into_bytes())];
    all.extend(files.iter().map(|(n, b)| ((*n).to_owned(), b.to_vec())));
    evuios_scanner::pack(&all).unwrap()
}

pub fn manifest(app_id: &str, version: &str, driving: &str, caps: &[&str]) -> Value {
    let perms: Vec<Value> = caps.iter().map(|c| json!({"cap": c, "reason": "测试"})).collect();
    json!({"schema": "evuios-evpkg/v2", "app_id": app_id, "version": version, "name": "演示", "platform": {"api": 1},
        "ui": {"driving": driving}, "permissions": {"required": perms},
        "devices": if caps.contains(&"devices") { json!([{"id": "lamp", "title": "客厅灯"}, {"id": "gate", "title": "车库门"}]) } else { json!([]) },
        "network": {"domains": if caps.contains(&"network") { json!(["example.com"]) } else { json!([]) }}})
}

/// An app with a program that does what `script` says, and that wants every right if `root`.
pub fn with_program(app_id: &str, root: bool, script: &str) -> Vec<u8> {
    let mut m = manifest(app_id, "1.0.0", "allowed", if root { &["root"] } else { &[] });
    m["native"] = json!({"service": "native/run.sh", "root": root});
    package(&m, &[PAGE, ("native/run.sh", format!("#!/bin/bash\n{script}\n").as_bytes())])
}

/// What a program needs to talk to EvuiOS when it has nothing but bash.
pub const TALK: &str = r#"
ask() { # 方法 路径 内容
  local rest=${EVUIOS_API#http://} line
  local at=${rest%%/*}
  exec 3<>"/dev/tcp/${at%:*}/${at#*:}"
  printf '%s /%s/%s HTTP/1.1\r\nHost: %s\r\nContent-Length: %s\r\n\r\n%s' "$1" "${rest#*/}" "$2" "$at" "${#3}" "$3" >&3
  while IFS= read -r line <&3 && [ "$line" != $'\r' ]; do :; done
}
call() { ask POST call "{\"method\":\"$1\",\"params\":$2}"; cat <&3; exec 3>&-; }
keep() { cat >"$EVUIOS_DATA_DIR/$1.new"; mv "$EVUIOS_DATA_DIR/$1.new" "$EVUIOS_DATA_DIR/$1"; }
"#;

/// Not packed as small as possible, which would take a while.
pub fn large(m: &Value, bytes: usize) -> Vec<u8> {
    let noise: Vec<u8> = (0..bytes as u32).map(|i| (i.wrapping_mul(0x9e37_79b9) >> 24) as u8).collect();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none()));
    for (path, body) in [("evpkg.json", m.to_string().as_bytes()), PAGE, ("http/film.mp4", &noise)] {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        tar.append_data(&mut h, path, body).unwrap();
    }
    let mut z = tar.into_inner().unwrap();
    z.flush().unwrap();
    z.finish().unwrap()
}

/// A store in a folder that anybody could have made. `serial` grows with every change. Returns its address.
pub fn shop(root: &Path, serial: u64, apps: &[(&Value, &[u8], u8)]) -> String {
    shop_without(root, serial, apps, json!([]))
}

/// One that has also taken some of them back.
pub fn shop_without(root: &Path, serial: u64, apps: &[(&Value, &[u8], u8)], withdrawn: Value) -> String {
    let dir = root.join("local-repos");
    let entries: Vec<Value> = apps
        .iter()
        .map(|(m, packed, key)| {
            let name = format!("{}-{key}.evpkg", m["app_id"].as_str().unwrap());
            std::fs::write(dir.join(&name), packed).unwrap();
            json!({"manifest": m, "download_url": name, "size_bytes": packed.len(), "signature": sign_payload_ed25519(&[*key; 32], packed)})
        })
        .collect();
    let index = json!({"schema": "evuios-repo/v2", "repo_id": "r", "repo_name": "自带", "generated_at": "", "serial": serial, "packages": entries, "withdrawn": withdrawn}).to_string();
    std::fs::write(dir.join("shop.json.sig.json"), serde_json::to_vec(&sign_payload_ed25519(&[5; 32], index.as_bytes())).unwrap()).unwrap();
    std::fs::write(dir.join("shop.json"), index).unwrap();
    format!("file://{}", dir.join("shop.json").display())
}

/// The files next to the index, over the web. The package comes in halves: first one half and then
/// silence, then one half and the end, then whatever is asked for.
pub async fn web(w: &World) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let (dir, times) = (w.root.join("local-repos"), Arc::new(AtomicUsize::new(0)));
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let (dir, times) = (dir.clone(), times.clone());
            tokio::spawn(async move {
                let head = evuios_daemon::http::read_text(&mut s).await.unwrap().unwrap().0;
                let path = head.split([' ', '?']).nth(1).unwrap().trim_start_matches('/');
                let file = std::fs::read(dir.join(path)).unwrap();
                let turn = if head.contains(".evpkg") { times.fetch_add(1, Relaxed) } else { 9 };
                let from: usize = head.split_once("bytes=").and_then(|(_, r)| r.split('-').next()?.parse().ok()).unwrap_or(0);
                let (status, end) = if from > 0 { ("206 Partial Content", file.len()) } else { ("200 OK", if turn < 2 { file.len() / 2 } else { file.len() }) };
                let range = format!("Content-Range: bytes {from}-{}/{}\r\n", file.len() - 1, file.len());
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n{}\r\n", file.len() - from, if from > 0 { &range } else { "" });
                let _ = s.write_all(&[head.as_bytes(), &file[from..end]].concat()).await;
                if turn == 0 {
                    evuios_daemon::http::closed(&mut s).await;
                }
            });
        }
    });
    url
}

pub const PAGE: (&str, &[u8]) = ("http/index.html", b"<!doctype html><html><head><title>demo</title></head><body>hi</body></html>");

impl World {
    pub async fn new(name: &str) -> Self {
        Self::with(name, |_| {}).await
    }

    pub async fn with(name: &str, before: impl FnOnce(&PathBuf)) -> Self {
        Self::start(name, false, "/", before).await
    }

    /// In this car, and not in the computer that the test runs on.
    #[cfg(target_os = "linux")]
    pub async fn in_car(name: &str, car: &Arc<car::Car>) -> Self {
        let mut w = Self::start(name, false, car.at("").to_str().unwrap(), |_| {}).await;
        let car = car.clone();
        // What lies over its files comes out of our folder.
        w.before_it_goes = Some(Box::new(move || car.leave()));
        w
    }

    /// In a car that has these programs, which are written as in its own system.
    pub async fn with_tools(name: &str, tools: &[(&str, &str)]) -> Self {
        let car = format!("/tmp/evt-{name}-{}/car", std::process::id());
        Self::start(name, false, &car, |root| {
            for (at, text) in tools {
                let at = root.join("car").join(at);
                std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                // Linux execve needs an interpreter even when a shell accepts the same snippet.
                let script = if text.starts_with("#!") { text.to_string() } else { format!("#!/bin/sh\n{text}") };
                std::fs::write(&at, script).unwrap();
                std::fs::set_permissions(&at, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            }
        })
        .await
    }

    /// As on a developer's computer, where this computer may play the part of a device.
    pub async fn dev(name: &str) -> Self {
        Self::start(name, true, "/", |_| {}).await
    }

    async fn start(name: &str, dev: bool, system_root: &str, before: impl FnOnce(&PathBuf)) -> Self {
        // Socket paths are limited to about 100 characters.
        let root = PathBuf::from(format!("/tmp/evt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("local-repos")).unwrap();
        on_screen(&root);
        before(&root);
        Self::run(Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            remote: None,
            store_root: root.clone(),
            run_root: root.join("run"),
            system_root: system_root.into(),
            dev,
            plugin_host: env!("CARGO_BIN_EXE_evuios-daemon").into(),
        })
        .await
    }

    async fn run(cfg: Config) -> Self {
        let (panel, root) = (free_port(), cfg.store_root.clone());
        let any = "127.0.0.1:0".parse().unwrap();
        let (core, listener) = evuios_daemon::start(Config { bind: any, remote: Some(any), ..cfg }).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(evuios_daemon::accept(core.clone(), listener));
        simulator::start(root.join("run/vehicle.sock"), ([127, 0, 0, 1], panel).into());
        let w = Self { port, remote: core.cfg.remote.unwrap().port(), core, panel, root, before_it_goes: None };
        w.until("the car to connect", |w| w.core.vehicle.is_parked()).await;
        w
    }

    /// Another daemon takes over in the same place. This one is not told, as if it had crashed after a
    /// while.
    pub async fn next(mut self) -> Self {
        self.core.settings.change(|s| s.unfinished_starts = 0).unwrap();
        self.root = PathBuf::new();
        let mut w = Self::run(self.core.cfg.clone()).await;
        w.before_it_goes = self.before_it_goes.take();
        w
    }

    pub async fn until(&self, what: &str, ok: impl Fn(&Self) -> bool) {
        for _ in 0..1500 {
            if ok(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("waited in vain for {what}");
    }

    pub async fn http(&self, host: &str, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Answer {
        http(self.port, host, method, path, headers, body).await
    }

    pub async fn get(&self, host: &str, path: &str) -> Answer {
        self.http(host, "GET", path, &[], b"").await
    }

    /// As the owner, from a store or settings page.
    pub async fn system(&self, method: &str, params: Value) -> Value {
        let body = json!({"method": method, "params": params}).to_string();
        let owner = self.core.keys.owner.clone();
        self.http("127.0.0.1", "POST", "/api/v2/system/call", &[("X-EvuiOS-Owner", &owner)], body.as_bytes()).await.json()
    }

    /// As the app.
    pub async fn call(&self, site: &str, token: &str, method: &str, params: Value) -> Value {
        let body = json!({"id": "1", "method": method, "params": params}).to_string();
        self.http(site, "POST", "/api/v2/call", &[("X-EvuiOS-Session", token), ("Sec-Fetch-Site", "same-origin")], body.as_bytes()).await.json()
    }

    pub async fn events(&self, host: &str, path: &str) -> Events {
        self.events_after(host, path, "").await
    }

    /// Sends a request. Whoever drops the connection has hung up before the answer.
    pub async fn begin(&self, host: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> TcpStream {
        send(self.port, host, "POST", path, headers, body).await
    }

    /// Asks for something that keeps coming until the connection is dropped.
    pub async fn watch(&self, host: &str, path: &str) -> TcpStream {
        send(self.port, host, "GET", path, &[], b"").await
    }

    /// The connection was lost after `last`.
    pub async fn events_after(&self, host: &str, path: &str, last: &str) -> Events {
        Events::over(self.port, host, path, &[("Last-Event-ID", last)]).await
    }

    pub async fn upload(&self, packed: &[u8], key: Option<u8>) -> Answer {
        let owner = self.core.keys.owner.clone();
        let sig = key.map(|k| signature(packed, k));
        let mut h = vec![("X-EvuiOS-Owner", owner.as_str())];
        if let Some(s) = &sig {
            h.push(("X-EvuiOS-Signature", s));
        }
        self.http("127.0.0.1", "POST", "/api/v2/system/upload", &h, packed).await
    }

    pub async fn install(&self, packed: &[u8], key: u8) -> Value {
        let r = self.upload(packed, Some(key)).await.json();
        assert_eq!(r["ok"], true, "{r}");
        self.system("store.install", json!({"id": r["result"]["id"]})).await
    }

    /// Installs an app whose program has every right, and agrees to that.
    pub async fn run_as_root(&self, app_id: &str, script: &str) {
        let done = self.install(&with_program(app_id, true, script), 9).await;
        assert_eq!(done["ok"], true, "{done}");
        self.agree(app_id, "root", "always").await;
    }

    /// Opens the app the way the browser does: shell, its events, the page, and the introduction.
    pub async fn open(&self, app_id: &str) -> Open {
        let desk = self.get("127.0.0.1", &format!("/open/{app_id}")).await.info("__SYS__");
        let events = self.events("127.0.0.1", &format!("/api/v2/system/events?page={}&k={}", desk["page"].as_str().unwrap(), self.core.keys.owner)).await;
        let shell = self.system("shell.open", json!({"page": desk["page"], "app_id": app_id})).await["result"].clone();
        let page = shell["page"].as_str().unwrap_or_else(|| panic!("{app_id} not on the desk"));
        let site = format!("{}.localhost", evpkg_spec::host_label(app_id));
        let boot = self.http(&site, "GET", "/", &TO_A_PAGE, b"").await.info("__EVUIOS__");
        let token = boot["session"].as_str().unwrap().to_owned();
        assert_eq!(self.system("shell.bind", json!({"page": page, "session": token})).await["result"]["bound"], true);
        Open { shell, token, events }
    }

    /// Answers the next question on the desk, and returns what it was.
    pub async fn answer(&self, o: &mut Open, value: &str) -> Value {
        let p = o.events.next("prompt").await;
        let r = self.system("prompt.answer", json!({"id": p["id"], "value": value})).await;
        assert_eq!(r["result"]["taken"], true, "{r}");
        p
    }

    pub async fn agree(&self, app_id: &str, cap: &str, grant: &str) {
        let r = self.system("app.set_grant", json!({"app_id": app_id, "cap": cap, "grant": grant})).await;
        assert_eq!(r["ok"], true, "{r}");
    }

    pub async fn car(&self, v: Value) {
        let mut s = send(self.panel, "127.0.0.1", "POST", "/set", &[], v.to_string().as_bytes()).await;
        let mut b = Vec::new();
        s.read_to_end(&mut b).await.unwrap();
    }

    pub async fn car_view(&self) -> Value {
        let mut s = send(self.panel, "127.0.0.1", "GET", "/state", &[], b"").await;
        let mut b = Vec::new();
        s.read_to_end(&mut b).await.unwrap();
        let i = b.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        serde_json::from_slice(&b[i + 4..]).unwrap()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(f) = self.before_it_goes.take() {
            f();
        }
        // Empty if somebody else has taken over.
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
