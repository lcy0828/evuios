//! As much HTTP as it takes to talk to EvuiOS, which is the only one that asks: one request on each
//! connection, and the answer ends it.

use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::fail::Fail;

const HEAD_TIME: Duration = Duration::from_secs(20);
const LONGEST_HEAD: usize = 64 * 1024;
/// What the page says in JSON: at the most a text that has been edited.
const LONGEST_JSON: u64 = 16 * 1024 * 1024;
const PIECE: usize = 256 * 1024;

pub struct Request {
    pub method: String,
    pub path: String,
    query: Vec<(String, String)>,
    head: Vec<(String, String)>,
    pub stream: TcpStream,
    /// What came together with the head.
    pub early: Vec<u8>,
    /// How much of the body is still to be read, `early` included.
    pub left: u64,
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut all = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(b.get(i + 1)), hex(b.get(i + 2))) {
            (b'%', Some(h), Some(l)) => {
                all.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                all.push(if c == b'+' { b' ' } else { c });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&all).into_owned()
}

impl Request {
    /// `None`: whoever it was has gone, or does not speak HTTP.
    pub fn read(mut stream: TcpStream) -> io::Result<Option<Self>> {
        stream.set_read_timeout(Some(HEAD_TIME))?;
        let mut all = Vec::new();
        let mut buf = [0; 8192];
        let end = loop {
            let from = all.len().saturating_sub(3);
            match crate::read(&mut stream, &mut buf)? {
                0 => return Ok(None),
                n => all.extend_from_slice(&buf[..n]),
            }
            if let Some(i) = all[from..].windows(4).position(|w| w == b"\r\n\r\n") {
                break from + i;
            }
            if all.len() > LONGEST_HEAD {
                return Ok(None);
            }
        };
        let early = all.split_off(end + 4);
        let Ok(text) = String::from_utf8(all) else { return Ok(None) };
        let mut lines = text.trim_end().split("\r\n");
        let mut first = lines.next().unwrap_or_default().split(' ');
        let (Some(method), Some(target), Some(_)) = (first.next(), first.next(), first.next()) else { return Ok(None) };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let head: Vec<_> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned())).collect();
        let left = head.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
        stream.set_nodelay(true)?;
        Ok(Some(Self {
            method: method.into(),
            path: decode(path),
            query: query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (decode(k), decode(v))).collect(),
            head,
            stream,
            early,
            left,
        }))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn asked(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn need(&self, name: &str) -> Result<&str, Fail> {
        self.asked(name).ok_or_else(|| Fail::bad(format!("缺少 {name}")))
    }

    pub fn json<T: DeserializeOwned>(&mut self) -> Result<T, Fail> {
        if self.left > LONGEST_JSON {
            return Err(Fail::new(413, "too_large", "内容太大了"));
        }
        let mut all = Vec::new();
        self.read_to_end(&mut all)?;
        serde_json::from_slice(&all).map_err(|e| Fail::bad(format!("看不懂的请求：{e}")))
    }

    pub fn send(&mut self, status: u16, kind: &str, more: &str, body: &[u8]) -> io::Result<()> {
        let head = format!("HTTP/1.1 {status} {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\n{more}Connection: close\r\n\r\n", reason(status), body.len());
        self.stream.write_all(&[head.as_bytes(), body].concat())
    }

    pub fn answer(&mut self, v: &impl Serialize) -> io::Result<()> {
        self.send(200, "application/json", "Cache-Control: no-store\r\n", &serde_json::to_vec(v)?)
    }

    pub fn refuse(&mut self, f: &Fail) -> io::Result<()> {
        let body = serde_json::json!({"error": {"code": f.code, "message": f.message}});
        self.send(f.status, "application/json", "Cache-Control: no-store\r\n", &serde_json::to_vec(&body)?)
    }

    /// One JSON on each line, as they come. They fail once nobody reads them any more.
    pub fn lines(&mut self) -> io::Result<Lines<'_>> {
        self.stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n")?;
        self.stream.set_write_timeout(Some(HEAD_TIME))?;
        Ok(Lines(&mut self.stream))
    }

    pub fn send_file(&mut self, mut f: File, m: &Metadata, kind: &str, more: &str) -> io::Result<()> {
        let all = m.len();
        // The system makes these up while they are read.
        if all == 0 {
            let mut body = Vec::new();
            f.take(LONGEST_JSON).read_to_end(&mut body)?;
            return self.send(200, kind, more, &body);
        }
        let tag = format!("\"{:x}-{:x}-{:x}\"", m.ino(), all, m.mtime_nsec() ^ m.mtime() << 30);
        if self.header("if-none-match") == Some(&tag) {
            return self.send(304, kind, &format!("ETag: {tag}\r\n"), b"");
        }
        let part = self.header("range").filter(|_| self.header("if-range").is_none_or(|t| t == tag)).and_then(|r| range(r, all));
        if part == Some(None) {
            return self.send(416, kind, &format!("Content-Range: bytes */{all}\r\n"), b"");
        }
        let (status, from, to) = part.flatten().map_or((200, 0, all), |(a, b)| (206, a, b));
        let said = if status == 206 { format!("Content-Range: bytes {from}-{}/{all}\r\n", to - 1) } else { String::new() };
        self.stream.write_all(
            format!(
                "HTTP/1.1 {status} {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: {tag}\r\nCache-Control: private, no-cache\r\nX-Content-Type-Options: nosniff\r\n{said}{more}Connection: close\r\n\r\n",
                reason(status),
                to - from
            )
            .as_bytes(),
        )?;
        f.seek(SeekFrom::Start(from))?;
        let mut left = to - from;
        let mut buf = vec![0; PIECE.min(left as usize)];
        while left > 0 {
            let most = buf.len().min(left as usize);
            match crate::read(&mut f, &mut buf[..most])? {
                // It has become shorter. The page notices, because less comes than was promised.
                0 => break,
                n => {
                    self.stream.write_all(&buf[..n])?;
                    left -= n as u64;
                }
            }
        }
        Ok(())
    }
}

/// The body.
impl Read for Request {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        if most == 0 {
            return Ok(0);
        }
        let n = if self.early.is_empty() {
            crate::read(&mut self.stream, &mut buf[..most])?
        } else {
            let n = most.min(self.early.len());
            buf[..n].copy_from_slice(&self.early[..n]);
            self.early.drain(..n);
            n
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

pub struct Lines<'a>(&'a mut TcpStream);

impl Lines<'_> {
    pub fn say(&mut self, v: &impl Serialize) -> io::Result<()> {
        let mut line = serde_json::to_vec(v)?;
        line.push(b'\n');
        self.0.write_all(&line)
    }
}

/// `Some(None)`: a part that is not there. `None`: not understood, so all of it.
fn range(asked: &str, all: u64) -> Option<Option<(u64, u64)>> {
    let (a, b) = asked.strip_prefix("bytes=")?.split_once('-')?;
    let (from, to) = match (a.trim(), b.trim()) {
        ("", last) => (all.saturating_sub(last.parse().ok()?), all),
        (a, "") => (a.parse().ok()?, all),
        (a, b) => (a.parse().ok()?, b.parse::<u64>().ok()?.saturating_add(1).min(all)),
    };
    Some((from < to).then_some((from, to)))
}

fn reason(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        206 => "Partial Content",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Content Too Large",
        416 => "Range Not Satisfiable",
        507 => "Insufficient Storage",
        _ => "Error",
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn a_request_in_pieces() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        let t = std::thread::spawn(move || {
            for part in ["POST /api/new?path=%2Fa%20b%2B&q=x+y HTTP/1.1\r\nContent-Le", "ngth: 8\r\nX-A:  1 \r\n\r", "\n{\"a\"", ":12}zz"] {
                c.write_all(part.as_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
            c
        });
        let mut r = Request::read(s).unwrap().unwrap();
        assert_eq!((&*r.method, &*r.path, r.asked("path"), r.asked("q"), r.header("x-a")), ("POST", "/api/new", Some("/a b+"), Some("x y"), Some("1")));
        let v: serde_json::Value = r.json().unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(v["a"], 12);
        t.join().unwrap();
    }

    #[test]
    fn parts_of_a_file() {
        let r = |s| range(s, 100);
        assert_eq!(r("bytes=0-"), Some(Some((0, 100))));
        assert_eq!(r("bytes=10-19"), Some(Some((10, 20))));
        assert_eq!(r("bytes=90-500"), Some(Some((90, 100))));
        assert_eq!(r("bytes=-5"), Some(Some((95, 100))));
        assert_eq!(r("bytes=100-"), Some(None));
        assert_eq!((r("bytes=a-b"), r("lines=1-2")), (None, None));
    }
}
