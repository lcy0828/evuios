//! Installing on the developer's own car and reading its logs, through the owner's side.

use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};

use crate::{Args, Res, pack, read};

struct Car {
    addr: String,
    cookie: String,
    owner: String,
}

struct Answer {
    status: u16,
    head: String,
    body: Vec<u8>,
}

/// From here on it takes a while, to send it and to look through it.
const LARGE: u64 = 1024 * 1024;

fn http(addr: &str, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Res<Answer> {
    exchange(addr, method, path, headers, body.len() as u64, &mut { body })
}

fn exchange(addr: &str, method: &str, path: &str, headers: &[(&str, &str)], size: u64, body: &mut dyn Read) -> Res<Answer> {
    let unreachable = |e: io::Error| format!("连不上 {addr}：{e}");
    let large = size > LARGE;
    let mut s = TcpStream::connect(addr).map_err(unreachable)?;
    s.set_read_timeout(Some(Duration::from_secs(if large { 900 } else { 120 }))).map_err(unreachable)?;
    let mut h = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {size}\r\n");
    for (k, v) in headers.iter().filter(|(_, v)| !v.is_empty()) {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    // Then a car that has no room for it says so before all of it has been sent.
    h.push_str(if large { "Expect: 100-continue\r\n\r\n" } else { "\r\n" });
    s.write_all(h.as_bytes()).map_err(unreachable)?;
    let end_of_head = |b: &[u8]| b.windows(4).position(|w| w == b"\r\n\r\n");
    let mut all = Vec::new();
    let mut some = [0; 1024];
    while large && end_of_head(&all).is_none() {
        let n = s.read(&mut some).map_err(unreachable)?;
        all.extend(&some[..n]);
        if n == 0 {
            break;
        }
    }
    if !large || all.starts_with(b"HTTP/1.1 100 ") {
        all.clear();
        pour(size, body, &mut s).map_err(unreachable)?;
    }
    s.read_to_end(&mut all).map_err(unreachable)?;
    let i = end_of_head(&all).ok_or("车机没有回应")?;
    let head = String::from_utf8_lossy(&all[..i]).into_owned();
    let status = head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    Ok(Answer { status, head, body: all[i + 4..].to_vec() })
}

fn pour(size: u64, from: &mut dyn Read, to: &mut TcpStream) -> io::Result<()> {
    let show = size > LARGE && io::stderr().is_terminal();
    let (mut piece, mut sent, mut said) = (vec![0; 128 * 1024], 0, 0);
    loop {
        let n = from.read(&mut piece)?;
        if n == 0 {
            return Ok(());
        }
        to.write_all(&piece[..n])?;
        sent += n as u64;
        let now = sent * 100 / size;
        if show && now != said {
            said = now;
            eprint!("\r已发送 {now}%{}", if sent == size { "，车机正在检查\n" } else { "" });
        }
    }
}

fn message(a: &Answer) -> String {
    let v: Value = serde_json::from_slice(&a.body).unwrap_or_default();
    v["error"]["message"].as_str().map_or_else(|| format!("车机返回 {}", a.status), str::to_owned)
}

impl Car {
    fn connect(a: &Args) -> Res<Self> {
        let host = a.need("host")?;
        // The remote entrance; the other port is for the car's own screen.
        let addr = if host.contains(':') { host.to_owned() } else { format!("{host}:49601") };
        let mut cookie = String::new();
        if let Some(p) = a.get("passcode") {
            let r = http(&addr, "POST", "/api/v2/privacy/unlock", &[("Content-Type", "application/json")], json!({"passcode": p}).to_string().as_bytes())?;
            if r.status != 200 {
                return Err(message(&r));
            }
            let set = r.head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap_or_default();
            cookie = set.split(';').next().unwrap_or_default().to_owned();
        }
        let page = http(&addr, "GET", "/", &[("Cookie", &cookie)], b"")?;
        let text = String::from_utf8_lossy(&page.body).into_owned();
        let info = text.split_once("window.__SYS__=").and_then(|(_, t)| t.split_once(";</script>")).and_then(|(j, _)| serde_json::from_str::<Value>(j).ok());
        let info = info.ok_or_else(|| message(&page))?;
        match info["owner"].as_str() {
            Some(o) => Ok(Self { addr, cookie, owner: o.to_owned() }),
            None if info["reason"] == "setup_in_car" => Err("请先在车机的 EvuiOS 设置里设置隐私密码".into()),
            None => Err("需要隐私密码，请加上 --passcode".into()),
        }
    }

    fn post(&self, path: &str, extra: &[(&str, &str)], size: u64, body: &mut dyn Read) -> Res<Value> {
        let mut h = vec![("Cookie", self.cookie.as_str()), ("X-EvuiOS-Owner", &self.owner)];
        h.extend(extra);
        let r = exchange(&self.addr, "POST", path, &h, size, body)?;
        if r.status != 200 {
            return Err(message(&r));
        }
        let v: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
        Ok(v["result"].clone())
    }

    fn call(&self, method: &str, params: Value) -> Res<Value> {
        let body = json!({"method": method, "params": params}).to_string();
        self.post("/api/v2/system/call", &[("Content-Type", "application/json")], body.len() as u64, &mut body.as_bytes())
    }
}

pub fn install(a: &Args) -> Res {
    let what = a.dir();
    let car = Car::connect(a)?;
    // Gone when we are.
    let made;
    let (file, sig) = if what.is_file() {
        let sig = pack::sidecar(&what);
        let sig = sig.exists().then(|| read(&sig)).transpose()?;
        (what, sig)
    } else {
        pack::build(&what)?;
        made = pack::check_dir(&what, None)?;
        (made.path(), None)
    };
    let sig = sig.map(|s| B64.encode(s)).unwrap_or_default();
    let packed = File::open(&file).and_then(|f| Ok((f.metadata()?.len(), f)));
    let (size, mut packed) = packed.map_err(|e| format!("读不到 {}：{e}", file.display()))?;
    let r = car.post("/api/v2/system/upload", &[("X-EvuiOS-Direct", "1"), ("X-EvuiOS-Signature", &sig)], size, &mut packed)?;
    match r["installed"].as_str() {
        Some(id) => println!("已安装 {id}，在 http://{}/open/{id} 打开", car.addr),
        None => println!("已发送，请在车机屏幕上确认安装"),
    }
    Ok(())
}

pub fn logs(a: &Args) -> Res {
    let id = a.plain.first().ok_or("请写明应用标识")?;
    let car = Car::connect(a)?;
    let mut after = 0;
    loop {
        let v = car.call("app.logs", json!({"app_id": id, "after": after}))?;
        for l in v["lines"].as_array().into_iter().flatten() {
            after = after.max(l["at_ms"].as_u64().unwrap_or(0));
            println!("{:>5} {:<6} {}", l["level"].as_str().unwrap_or(""), l["from"].as_str().unwrap_or(""), l["text"].as_str().unwrap_or(""));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
