//! Just enough HTTP/1.1. One request per connection; long answers are streamed.

use std::collections::BTreeMap;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use evuios_store::{FileIn, Received};
use serde_json::Value;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::OwnedSemaphorePermit;

pub const MAX_BODY: usize = 33 * 1024 * 1024;
const MAX_HEADERS: usize = 64 * 1024;

#[derive(Debug, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: BTreeMap<String, String>,
    /// All of this as it was written.
    pub head: String,
    pub body: Vec<u8>,
    /// How much of the content has not been read. Stays above 0 when it was not wanted.
    pub unread: usize,
    /// Its share of the memory for large content, until the request is dealt with.
    pub room: Option<OwnedSemaphorePermit>,
    /// Content that has gone to the disk instead. Whoever has use for it takes it.
    pub file: Mutex<Option<Received>>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.trim())
    }

    pub fn param(&self, key: &str) -> Option<String> {
        query_param(&self.query, key)
    }

    /// Every header as it was written: its name, and the whole line.
    pub fn lines(&self) -> impl Iterator<Item = (&str, &str)> {
        self.head.split("\r\n").skip(1).filter_map(|l| Some((l.split_once(':')?.0.trim(), l)))
    }

    pub fn is_get(&self) -> bool {
        matches!(self.method.as_str(), "GET" | "HEAD")
    }

    /// Of the content, read or not.
    pub fn size(&self) -> usize {
        self.body.len() + self.unread
    }

    /// Host without port, lowercase.
    pub fn host(&self) -> String {
        let h = self.header("host").unwrap_or_default();
        let bare = if h.starts_with('[') { h } else { h.rsplit_once(':').map_or(h, |(a, _)| a) };
        bare.to_ascii_lowercase()
    }

    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        serde_json::from_slice(&self.body).ok()
    }
}

pub fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| percent_decode(&v.replace('+', " ")))
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn escape_html(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

/// JSON inside `<script>`: nothing in it can end the script element.
pub fn script_json(v: &Value) -> String {
    v.to_string().replace('<', "\\u003c").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}

/// A whole request, from someone who is trusted.
pub async fn read(stream: &mut TcpStream) -> Result<Option<Request>, &'static str> {
    let Some(mut req) = read_head(stream).await? else { return Ok(None) };
    Ok(read_body(stream, &mut req).await.then_some(req))
}

/// `Err` carries the status to answer with; `Ok(None)` when the peer went away. The content stays
/// where it is, except for what came along.
pub async fn read_head(stream: &mut TcpStream) -> Result<Option<Request>, &'static str> {
    let Some((head, rest)) = read_text(stream).await? else { return Ok(None) };
    understand(head, rest).map(Some)
}

/// The same as it was written, up to the empty line, and what came after that.
pub async fn read_text(stream: &mut TcpStream) -> Result<Option<(String, Vec<u8>)>, &'static str> {
    read_on(stream, Vec::with_capacity(8192)).await
}

/// The same when some of it has come already.
pub async fn read_on(stream: &mut TcpStream, mut buf: Vec<u8>) -> Result<Option<(String, Vec<u8>)>, &'static str> {
    let mut chunk = [0u8; 16 * 1024];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADERS {
            return Err("431 Request Header Fields Too Large");
        }
        match stream.read(&mut chunk).await {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return Ok(None),
        }
    };
    let rest = buf.split_off(head_end + 4);
    buf.truncate(head_end);
    Ok(Some((String::from_utf8(buf).map_err(|_| "400 Bad Request")?, rest)))
}

pub fn understand(head: String, rest: Vec<u8>) -> Result<Request, &'static str> {
    let bad = "400 Bad Request";
    let mut lines = head.split("\r\n");
    let mut first = lines.next().ok_or(bad)?.split(' ');
    let (method, target) = (first.next().ok_or(bad)?.to_owned(), first.next().ok_or(bad)?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut req = Request { method, path: path.into(), query: query.into(), ..Default::default() };
    for (k, v) in lines.filter_map(|l| l.split_once(':')) {
        let k = k.trim().to_ascii_lowercase();
        // Two different values for one of these would let two parsers disagree about the request.
        if matches!(k.as_str(), "host" | "content-length") && req.headers.contains_key(&k) {
            return Err(bad);
        }
        req.headers.insert(k, v.trim().to_owned());
    }
    if req.headers.contains_key("transfer-encoding") {
        return Err("411 Length Required");
    }
    let len: usize = req.header("content-length").map_or(Ok(0), str::parse).map_err(|_| bad)?;
    req.head = head;
    req.body = rest;
    req.body.truncate(len);
    req.unread = len - req.body.len();
    Ok(req)
}

/// Some wait to be told that they may go on.
pub async fn come_in(stream: &mut TcpStream, req: &Request) {
    if req.unread > 0 && req.header("expect").is_some() {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
    }
}

/// `false` when the peer went away, or has been told that this is more than anybody here has use for.
pub async fn read_body(stream: &mut TcpStream, req: &mut Request) -> bool {
    if req.size() > MAX_BODY {
        send(stream, "413 Content Too Large", TEXT, "", b"").await;
        return false;
    }
    come_in(stream, req).await;
    let mut chunk = [0u8; 16 * 1024];
    while req.unread > 0 {
        let want = chunk.len().min(req.unread);
        match stream.read(&mut chunk[..want]).await {
            Ok(n) if n > 0 => {
                req.body.extend_from_slice(&chunk[..n]);
                req.unread -= n;
            }
            _ => return false,
        }
    }
    true
}

/// After an answer that did not wait for the content: closing right away would throw the answer away
/// on the other side. What still arrives is not kept.
pub async fn see_off(stream: &mut TcpStream) {
    let _ = stream.shutdown().await;
    let mut chunk = [0u8; 16 * 1024];
    let rest = async { while matches!(stream.read(&mut chunk).await, Ok(n) if n > 0) {} };
    let _ = tokio::time::timeout(Duration::from_secs(15), rest).await;
}

/// `extra` holds complete header lines, each ending in CRLF.
pub async fn send(stream: &mut TcpStream, status: &str, content_type: &str, extra: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: same-origin\r\nConnection: close\r\n{extra}\r\n",
        body.len()
    );
    // Most are short. In one piece, whoever waits is woken only once.
    if body.len() <= 64 * 1024 {
        let _ = stream.write_all(&[head.as_bytes(), body].concat()).await;
    } else if stream.write_all(head.as_bytes()).await.is_ok() {
        let _ = stream.write_all(body).await;
    }
}

pub const JSON: &str = "application/json; charset=utf-8";
pub const HTML: &str = "text/html; charset=utf-8";
pub const TEXT: &str = "text/plain; charset=utf-8";
/// App pages in sandbox mode have no origin. What they may do is decided by their token alone.
pub const ANY_ORIGIN: &str = "Access-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: *\r\n";

pub async fn send_json(stream: &mut TcpStream, status: u16, extra: &str, v: &Value) {
    send(stream, status_line(status), JSON, extra, v.to_string().as_bytes()).await;
}

pub async fn send_answer(stream: &mut TcpStream, extra: &str, (status, body): &crate::once::Answer) {
    send(stream, status_line(*status), JSON, extra, body.as_bytes()).await;
}

pub fn status_line(code: u16) -> &'static str {
    match code {
        200 => "200 OK",
        202 => "202 Accepted",
        400 => "400 Bad Request",
        401 => "401 Unauthorized",
        403 => "403 Forbidden",
        404 => "404 Not Found",
        409 => "409 Conflict",
        413 => "413 Content Too Large",
        422 => "422 Unprocessable Content",
        423 => "423 Locked",
        429 => "429 Too Many Requests",
        502 => "502 Bad Gateway",
        503 => "503 Service Unavailable",
        504 => "504 Gateway Timeout",
        507 => "507 Insufficient Storage",
        _ => "500 Internal Server Error",
    }
}

/// Waits until the browser closes its side, after a request that nothing more comes after.
pub async fn closed(s: &mut TcpStream) {
    let mut b = [0u8; 64];
    while matches!(s.read(&mut b).await, Ok(n) if n > 0) {}
}

/// The head of an answer that comes from somewhere else.
pub async fn start_answer(stream: &mut TcpStream, status: u16, content_type: &str, extra: &str) -> io::Result<()> {
    let head = format!("HTTP/1.1 {status} \r\nContent-Type: {content_type}\r\nX-Content-Type-Options: nosniff\r\nX-Accel-Buffering: no\r\nConnection: close\r\n{extra}\r\n");
    stream.write_all(head.as_bytes()).await
}

/// `X-Accel-Buffering`: a proxy in between must not wait until there is more of it.
pub async fn start_stream(stream: &mut TcpStream, content_type: &str, extra: &str) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Accel-Buffering: no\r\nConnection: close\r\n{extra}\r\n"
    );
    stream.write_all(head.as_bytes()).await
}

pub fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => HTML,
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("ogg") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("wasm") => "application/wasm",
        Some("txt" | "md") => TEXT,
        _ => "application/octet-stream",
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Range {
    All,
    Part(u64, u64),
    Unsatisfiable,
}

/// One `bytes=` range; anything else is answered with the whole file, as the standard allows.
fn parse_range(h: Option<&str>, total: u64) -> Range {
    let Some((a, b)) = h.and_then(|h| h.strip_prefix("bytes=")).filter(|r| !r.contains(',')).and_then(|r| r.split_once('-')) else {
        return Range::All;
    };
    let (start, end) = match (a.trim().parse::<u64>(), b.trim().parse::<u64>()) {
        (Ok(s), Ok(e)) if s <= e => (s, e.min(total.saturating_sub(1))),
        (Ok(s), Err(_)) if b.trim().is_empty() => (s, total.saturating_sub(1)),
        (Err(_), Ok(n)) if a.trim().is_empty() && n > 0 => (total.saturating_sub(n), total.saturating_sub(1)),
        _ => return Range::All,
    };
    if start >= total { Range::Unsatisfiable } else { Range::Part(start, end) }
}

/// Answers the first part and says what is to follow: the file, from where to where, and its size.
/// `None` when there is nothing more to send.
async fn begin_file(stream: &mut TcpStream, req: &Request, file: Option<File>, content_type: &str, extra: &str) -> Option<(File, u64, u64, u64)> {
    let opened = match file {
        Some(f) => f.metadata().await.ok().filter(|m| m.is_file()).map(|m| (f, m.len())),
        None => None,
    };
    let Some((file, total)) = opened else {
        send(stream, "404 Not Found", TEXT, extra, "文件不存在".as_bytes()).await;
        return None;
    };
    let (status, start, len, range) = match parse_range(req.header("range"), total) {
        Range::All => ("200 OK", 0, total, String::new()),
        Range::Part(s, e) => ("206 Partial Content", s, e - s + 1, format!("Content-Range: bytes {s}-{e}/{total}\r\n")),
        Range::Unsatisfiable => {
            let extra = format!("Content-Range: bytes */{total}\r\n{extra}");
            send(stream, "416 Range Not Satisfiable", TEXT, &extra, b"").await;
            return None;
        }
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\n{range}{extra}\r\n"
    );
    (stream.write_all(head.as_bytes()).await.is_ok() && req.method != "HEAD").then_some((file, start, start + len, total))
}

/// A file that an app may change meanwhile. Not on this thread: a drive takes its time.
pub async fn open_in(f: &FileIn) -> Option<File> {
    let f = f.clone();
    tokio::task::spawn_blocking(move || f.open()).await.ok()?.ok().map(File::from_std)
}

/// Without a file the answer is that there is none.
pub async fn send_file(stream: &mut TcpStream, req: &Request, file: Option<File>, content_type: &str, extra: &str) {
    let Some((mut file, start, end, _)) = begin_file(stream, req, file, content_type, extra).await else { return };
    if file.seek(io::SeekFrom::Start(start)).await.is_err() {
        return;
    }
    let mut left = end - start;
    let mut buf = vec![0u8; 128 * 1024];
    while left > 0 {
        let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        match file.read(&mut buf[..want]).await {
            Ok(n) if n > 0 && stream.write_all(&buf[..n]).await.is_ok() => left -= n as u64,
            _ => return,
        }
    }
}

/// Reads `part` of a file of `total` bytes, though not as it is on the disk: `change` gets it together
/// with `edge` more bytes on both sides. Returns where the part itself is in `buf`.
pub async fn read_changed(file: &mut File, buf: &mut Vec<u8>, part: std::ops::Range<u64>, total: u64, edge: usize, change: fn(&mut [u8])) -> io::Result<std::ops::Range<usize>> {
    let from = part.start.saturating_sub(edge as u64);
    buf.resize(((part.end + edge as u64).min(total) - from) as usize, 0);
    file.seek(io::SeekFrom::Start(from)).await?;
    file.read_exact(buf).await?;
    change(buf);
    Ok((part.start - from) as usize..(part.end - from) as usize)
}

/// Like [`send_file`], with every piece changed as in [`read_changed`].
pub async fn send_changed(stream: &mut TcpStream, req: &Request, file: Option<File>, content_type: &str, extra: &str, edge: usize, change: fn(&mut [u8])) {
    let Some((mut file, mut at, end, total)) = begin_file(stream, req, file, content_type, extra).await else { return };
    let mut buf = Vec::new();
    while at < end {
        let next = (at + 128 * 1024).min(end);
        let Ok(part) = read_changed(&mut file, &mut buf, at..next, total, edge, change).await else { return };
        if stream.write_all(&buf[part]).await.is_err() {
            return;
        }
        at = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_parsers() {
        assert_eq!(query_param("a=1&b=%E4%BD%A0+x&c", "b").as_deref(), Some("你 x"));
        assert_eq!((percent_decode("100%"), percent_decode("c++%20x.js")), ("100%".into(), "c++ x.js".into()));
        assert_eq!(script_json(&serde_json::json!("</script>")), "\"\\u003c/script>\"");
        for (h, want) in [
            (None, Range::All),
            (Some("bytes=0-1"), Range::Part(0, 1)),
            (Some("bytes=5-"), Range::Part(5, 9)),
            (Some("bytes=-3"), Range::Part(7, 9)),
            (Some("bytes=8-99"), Range::Part(8, 9)),
            (Some("bytes=10-"), Range::Unsatisfiable),
            (Some("bytes=1-2,4-5"), Range::All),
        ] {
            assert_eq!(parse_range(h, 10), want, "{h:?}");
        }
        assert_eq!(parse_range(Some("bytes=0-"), 0), Range::Unsatisfiable);
    }
}
