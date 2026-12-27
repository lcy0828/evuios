//! Connections: TCP, with TLS if wanted, and WebSocket messages on one that stays open. Single requests
//! are in `exchange`.

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ring::digest;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use tokio_rustls::rustls::crypto::{CryptoProvider, ring as suite};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

/// Longest message in either direction.
pub const MAX_MESSAGE: usize = 32 * 1024 * 1024;
const MAX_HEAD: usize = 16 * 1024;
const CONNECT_WITHIN: Duration = Duration::from_secs(10);

pub trait Both: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Both for T {}
pub type Line = Box<dyn Both>;

// ---------------------------------------------------------------- TLS

/// The first value in `b`: its kind, what is in it, all of it, and what follows.
type Value<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

fn value(b: &[u8]) -> Option<Value<'_>> {
    let (kind, short) = (*b.first()?, *b.get(1)? as usize);
    let more = short.saturating_sub(0x80);
    if more > 4 || short == 0x80 {
        return None;
    }
    let len = if more == 0 { short } else { b.get(2..2 + more)?.iter().fold(0, |n, x| n << 8 | *x as usize) };
    let end = (2 + more).checked_add(len)?;
    Some((kind, b.get(2 + more..end)?, &b[..end], &b[end..]))
}

/// The public key of a certificate: all of it, its kind, and the key alone. Read by hand, because
/// things at home show certificates that the library refuses to look at, such as ones of version 1
/// that `openssl x509 -req` makes.
fn public_key(cert: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    const LIST: u8 = 0x30;
    let list = |b| value(b).filter(|v| v.0 == LIST);
    let mut rest = list(list(cert)?.1)?.1;
    if *rest.first()? == 0xa0 {
        rest = value(rest)?.3;
    }
    // Serial number, algorithm, issuer, validity, subject.
    for kind in [2, LIST, LIST, LIST, LIST] {
        rest = value(rest).filter(|v| v.0 == kind)?.3;
    }
    let (_, inside, all, _) = list(rest)?;
    let (_, kind, _, key) = list(inside)?;
    let key = value(key).filter(|v| v.0 == 3)?.1;
    Some((all, kind, key.strip_prefix(&[0])?))
}

/// Whose word to take for who the other side is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof<'a> {
    /// A certificate that browsers accept as well.
    Public,
    /// This key and no other, because the owner vouched for it. `sha256//<base64>`, the way curl writes it.
    Key(&'a str),
    /// Its own. Things at home sign for themselves, and what is left then is no encryption at all.
    Own,
}

#[derive(Debug)]
enum Accept {
    Key(String),
    Anybody,
    Nobody,
}

/// For certificates that nobody else vouches for.
#[derive(Debug)]
struct HomeMade {
    accept: Accept,
    shown: OnceLock<String>,
    with: Arc<CryptoProvider>,
}

impl HomeMade {
    /// Whether the other side really has the key and did not just copy the certificate.
    fn signed(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct, first_only: bool) -> Result<HandshakeSignatureValid, rustls::Error> {
        let (_, kind, key) = public_key(c).ok_or(CertificateError::BadEncoding)?;
        let known = self.with.signature_verification_algorithms.mapping.iter().find(|(s, _)| *s == d.scheme).map_or(&[][..], |(_, a)| *a);
        let mut ways = known.iter().take(if first_only { 1 } else { usize::MAX }).filter(|a| a.public_key_alg_id().as_ref() == kind);
        if ways.any(|a| a.verify_signature(key, m, d.signature()).is_ok()) { Ok(HandshakeSignatureValid::assertion()) } else { Err(CertificateError::BadSignature.into()) }
    }
}

impl ServerCertVerifier for HomeMade {
    fn verify_server_cert(&self, cert: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        let (all, ..) = public_key(cert).ok_or(CertificateError::BadEncoding)?;
        let shown = self.shown.get_or_init(|| format!("sha256//{}", B64.encode(digest::digest(&digest::SHA256, all))));
        let fine = match &self.accept {
            Accept::Key(k) => k == shown,
            Accept::Anybody => true,
            Accept::Nobody => false,
        };
        if fine { Ok(ServerCertVerified::assertion()) } else { Err(CertificateError::ApplicationVerificationFailure.into()) }
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.signed(m, c, d, false)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        use SignatureScheme as S;
        // The older kinds are for TLS 1.2 only.
        let new = [S::ECDSA_NISTP256_SHA256, S::ECDSA_NISTP384_SHA384, S::ECDSA_NISTP521_SHA512, S::ED25519, S::RSA_PSS_SHA256, S::RSA_PSS_SHA384, S::RSA_PSS_SHA512];
        if new.contains(&d.scheme) { self.signed(m, c, d, true) } else { Err(CertificateError::BadSignature.into()) }
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.with.signature_verification_algorithms.supported_schemes()
    }
}

impl HomeMade {
    fn new(accept: Accept) -> Arc<Self> {
        Arc::new(Self { accept, shown: OnceLock::new(), with: provider() })
    }
}

fn provider() -> Arc<CryptoProvider> {
    // Marked as deprecated because it has no answer to quantum computers yet; the other one needs a C library.
    #[allow(deprecated)]
    Arc::new(suite::default_provider())
}

fn tls_config(only: Option<Arc<HomeMade>>) -> Arc<ClientConfig> {
    let c = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().expect("the provider has them");
    let mut c = match only {
        Some(v) => c.dangerous().with_custom_certificate_verifier(v),
        // Carried along, so that it does not matter which ones this car's system has and where.
        None => c.with_root_certificates(RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }),
    }
    .with_no_client_auth();
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(c)
}

/// One for all, so that the second connection to the same server is quicker than the first.
fn usual_config() -> Arc<ClientConfig> {
    static C: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    C.get_or_init(|| tls_config(None)).clone()
}

/// The first of `addrs` that answers. One that does not gets three seconds as long as there are others.
async fn reach(addrs: &[SocketAddr]) -> Option<TcpStream> {
    for (i, a) in addrs.iter().enumerate() {
        let wait = if i + 1 < addrs.len() { Duration::from_secs(3) } else { CONNECT_WITHIN };
        if let Ok(Ok(s)) = tokio::time::timeout(wait, TcpStream::connect(a)).await {
            return Some(s);
        }
    }
    None
}

/// `addrs` have been looked up and checked by the caller. `tls`: the name to ask for, and what proves
/// that it is the right one. The error can be shown to people.
pub async fn connect(addrs: &[SocketAddr], tls: Option<(&str, Proof<'_>)>, host: &str) -> Result<Line, String> {
    let config = tls.map(|(name, proof)| {
        let config = match proof {
            Proof::Public => usual_config(),
            Proof::Key(k) => tls_config(Some(HomeMade::new(Accept::Key(k.to_owned())))),
            Proof::Own => tls_config(Some(HomeMade::new(Accept::Anybody))),
        };
        (name, matches!(proof, Proof::Key(_)), config)
    });
    open(addrs, config, host).await
}

/// The public key a device shows, in curl's notation. Nothing is sent to it.
pub async fn shown_key(addr: SocketAddr, host: &str) -> Option<String> {
    let nobody = HomeMade::new(Accept::Nobody);
    let _ = open(&[addr], Some((host, true, tls_config(Some(nobody.clone())))), host).await;
    nobody.shown.get().cloned()
}

async fn open(addrs: &[SocketAddr], tls: Option<(&str, bool, Arc<ClientConfig>)>, host: &str) -> Result<Line, String> {
    let work = async {
        let tcp = reach(addrs).await.ok_or_else(|| format!("连不上 {host}"))?;
        let _ = tcp.set_nodelay(true);
        notice_silence(&tcp);
        let Some((name, vouched, config)) = tls else { return Ok(Box::new(tcp) as Line) };
        let name = ServerName::try_from(name.trim_start_matches('[').trim_end_matches(']').to_owned()).map_err(|_| format!("{host} 不是有效的名字"))?;
        match TlsConnector::from(config).connect(name, tcp).await {
            Ok(s) => Ok(Box::new(s) as Line),
            Err(e) => {
                tracing::debug!(%e, "TLS");
                let cert = matches!(e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()), Some(rustls::Error::InvalidCertificate(_)));
                Err(match (cert, vouched) {
                    (true, true) => format!("{host} 的安全证书和你确认过的不一样，请重新连接这台设备"),
                    (true, false) => format!("{host} 的安全证书无法验证，请检查车机时间"),
                    _ => format!("和 {host} 建立加密连接失败"),
                })
            }
        }
    };
    tokio::time::timeout(CONNECT_WITHIN, work).await.unwrap_or_else(|_| Err(format!("{host} 没有及时响应")))
}

/// A plain connection says nothing when the car drives away from the Wi-Fi. The system asks after
/// 20 quiet seconds whether the other side is still there.
#[cfg(target_os = "linux")]
fn notice_silence(tcp: &TcpStream) {
    use std::os::fd::AsRawFd;
    let set = |level: i32, name: i32, value: i32| {
        // SAFETY: the descriptor is open for as long as `tcp` is borrowed, and the value is an int as these options want.
        unsafe { libc::setsockopt(tcp.as_raw_fd(), level, name, (&raw const value).cast(), size_of::<i32>() as libc::socklen_t) };
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 20);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 5);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3);
    // The same for something sent that nobody confirms.
    set(libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, 35_000);
}

#[cfg(not(target_os = "linux"))]
fn notice_silence(_: &TcpStream) {}

// ---------------------------------------------------------------- WebSocket

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    /// 1005: closed without saying why.
    Close(u16, String),
}

/// What the server has to answer to `key`, to show that it knows what a WebSocket is.
pub fn accept_key(key: &str) -> String {
    B64.encode(digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()))
}

/// The start of `s` in at most `max` bytes. A close message has room for 123.
pub fn cut(s: &str, max: usize) -> &str {
    &s[..(0..=max.min(s.len())).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0)]
}

/// One message as one frame. Whoever opened the connection has to `mask`.
fn frame(m: &Message, mask: bool) -> Vec<u8> {
    let mut close = Vec::new();
    let (op, data): (u8, &[u8]) = match m {
        Message::Text(t) => (1, t.as_bytes()),
        Message::Binary(b) => (2, b),
        // These only describe what happened and are never sent.
        Message::Close(1005 | 1006 | 1015, _) => (8, &[]),
        Message::Close(code, why) => {
            close.extend(code.to_be_bytes());
            close.extend(cut(why, 123).as_bytes());
            (8, &close)
        }
        Message::Ping(b) => (9, b),
        Message::Pong(b) => (10, b),
    };
    let mut f = Vec::with_capacity(data.len() + 14);
    f.push(0x80 | op);
    let bit = if mask { 0x80 } else { 0 };
    match data.len() {
        n @ 0..=125 => f.push(bit | n as u8),
        n @ 126..=0xffff => {
            f.push(bit | 126);
            f.extend((n as u16).to_be_bytes());
        }
        n => {
            f.push(bit | 127);
            f.extend((n as u64).to_be_bytes());
        }
    }
    if mask {
        let mut k = [0u8; 4];
        getrandom::getrandom(&mut k).expect("OS random source unavailable");
        f.extend(k);
        f.extend(data.iter().zip(k.iter().cycle()).map(|(b, k)| b ^ k));
    } else {
        f.extend(data);
    }
    f
}

/// Takes frames apart. Bytes go in as they arrive, so nothing is lost if somebody stops waiting.
#[derive(Default)]
struct Frames {
    buf: Vec<u8>,
    /// A message that comes in several pieces: its kind and what is there so far.
    begun: Option<(u8, Vec<u8>)>,
    /// The other side is the one that opened the connection.
    masked: bool,
}

impl Frames {
    fn take(&mut self) -> Result<Option<Message>, (u16, &'static str)> {
        const BROKEN: (u16, &str) = (1002, "对方发来的内容不符合 WebSocket 格式");
        const TOO_BIG: (u16, &str) = (1009, "一条消息最多 32 MB");
        loop {
            let b = &self.buf;
            if b.len() < 2 {
                return Ok(None);
            }
            let (last, op, short) = (b[0] & 0x80 != 0, b[0] & 0x0f, (b[1] & 0x7f) as usize);
            if b[0] & 0x70 != 0 || (b[1] & 0x80 != 0) != self.masked || op & 8 != 0 && (!last || short > 125) {
                return Err(BROKEN);
            }
            let more = match short { 126 => 2, 127 => 8, _ => 0 };
            let head = 2 + more + if self.masked { 4 } else { 0 };
            if b.len() < head {
                return Ok(None);
            }
            let len = if more == 0 { short as u64 } else { b[2..2 + more].iter().fold(0, |n, x| n << 8 | u64::from(*x)) };
            let so_far = self.begun.as_ref().map_or(0, |(_, d)| d.len());
            let Some(len) = usize::try_from(len).ok().filter(|n| n.saturating_add(so_far) <= MAX_MESSAGE) else { return Err(TOO_BIG) };
            if b.len() < head + len {
                return Ok(None);
            }
            let mut data = b[head..head + len].to_vec();
            if self.masked {
                let k = [b[head - 4], b[head - 3], b[head - 2], b[head - 1]];
                data.iter_mut().zip(k.iter().cycle()).for_each(|(b, k)| *b ^= k);
            }
            self.buf.drain(..head + len);
            let (op, data) = match (op, self.begun.take()) {
                (0, Some((op, mut all))) => {
                    all.extend(data);
                    (op, all)
                }
                (1 | 2, None) => (op, data),
                (8, _) => {
                    let code = match data.len() { 0 => 1005, 1 => return Err(BROKEN), _ => u16::from_be_bytes([data[0], data[1]]) };
                    return Ok(Some(Message::Close(code, String::from_utf8_lossy(data.get(2..).unwrap_or_default()).into_owned())));
                }
                (9 | 10, begun) => {
                    self.begun = begun;
                    return Ok(Some(if op == 9 { Message::Ping(data) } else { Message::Pong(data) }));
                }
                _ => return Err(BROKEN),
            };
            if !last {
                self.begun = Some((op, data));
                continue;
            }
            return if op == 2 { Ok(Some(Message::Binary(data))) } else { String::from_utf8(data).map(|t| Some(Message::Text(t))).map_err(|_| (1007, "对方发来的文字编码有误")) };
        }
    }
}

/// One end of an open connection. `raw`: no messages, only bytes as they come.
pub struct Reader<R> {
    from: R,
    frames: Frames,
    raw: bool,
}

pub struct Writer<W> {
    to: W,
    mask: bool,
    raw: bool,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    /// A lost connection reads as `Close(1006)`. Nothing is lost if this is dropped while it waits.
    pub async fn next(&mut self) -> Message {
        loop {
            if !self.raw {
                match self.frames.take() {
                    Ok(Some(m)) => return m,
                    Ok(None) => {}
                    Err((code, why)) => return Message::Close(code, why.into()),
                }
            } else if !self.frames.buf.is_empty() {
                return Message::Binary(std::mem::take(&mut self.frames.buf));
            }
            self.frames.buf.reserve(16 * 1024);
            match self.from.read_buf(&mut self.frames.buf).await {
                Ok(n) if n > 0 => {}
                Ok(_) if self.raw => return Message::Close(1000, String::new()),
                _ => return Message::Close(1006, String::new()),
            }
        }
    }
}

impl<W: AsyncWrite + Unpin> Writer<W> {
    pub async fn send(&mut self, m: &Message) -> io::Result<()> {
        match m {
            _ if !self.raw => self.to.write_all(&frame(m, self.mask)).await?,
            Message::Text(t) => self.to.write_all(t.as_bytes()).await?,
            Message::Binary(b) => self.to.write_all(b).await?,
            Message::Close(..) => return self.to.shutdown().await,
            Message::Ping(_) | Message::Pong(_) => {}
        }
        self.to.flush().await
    }
}

pub type Ends = (Reader<ReadHalf<Line>>, Writer<WriteHalf<Line>>);

pub fn raw(line: Line) -> Ends {
    let (from, to) = tokio::io::split(line);
    (Reader { from, frames: Frames::default(), raw: true }, Writer { to, mask: false, raw: true })
}

/// Our side of a connection that a browser has opened. The answer to its request has been sent.
pub fn serve<S: AsyncRead + AsyncWrite>(s: S) -> (Reader<ReadHalf<S>>, Writer<WriteHalf<S>>) {
    let (from, to) = tokio::io::split(s);
    (Reader { from, frames: Frames { masked: true, ..Frames::default() }, raw: false }, Writer { to, mask: false, raw: false })
}

/// Asks the server at the other end to talk WebSocket. `headers`: complete lines, checked by the caller.
/// Also returns the protocol it chose.
pub async fn upgrade(mut line: Line, host: &str, path: &str, protocols: &[String], headers: &str) -> Result<(Ends, Option<String>), String> {
    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce).expect("OS random source unavailable");
    let key = B64.encode(nonce);
    let wanted = if protocols.is_empty() { String::new() } else { format!("Sec-WebSocket-Protocol: {}\r\n", protocols.join(", ")) };
    let ask = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{wanted}{headers}\r\n");
    let gone = || "对方中断了连接".to_owned();
    let work = async {
        line.write_all(ask.as_bytes()).await.map_err(|_| gone())?;
        line.flush().await.map_err(|_| gone())?;
        let mut buf = Vec::new();
        let end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            if buf.len() > MAX_HEAD || line.read_buf(&mut buf).await.map_err(|_| gone())? == 0 {
                return Err(gone());
            }
        };
        let rest = buf.split_off(end + 4);
        let head = String::from_utf8_lossy(&buf).into_owned();
        let status = head.split(' ').nth(1).unwrap_or_default().to_owned();
        let get = |name: &str| head.lines().skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_owned());
        if status != "101" || get("sec-websocket-accept") != Some(accept_key(&key)) {
            return Err(if status == "101" { "对方的回答不符合 WebSocket 格式".into() } else { format!("对方没有接受连接（{}）", cut(&status, 3)) });
        }
        // Nothing was offered, so nothing may be in use.
        let chosen = get("sec-websocket-protocol");
        if get("sec-websocket-extensions").is_some() || chosen.as_ref().is_some_and(|c| !protocols.contains(c)) {
            return Err("对方的回答不符合 WebSocket 格式".into());
        }
        Ok((rest, chosen))
    };
    let (rest, chosen) = tokio::time::timeout(CONNECT_WITHIN, work).await.map_err(|_| format!("{host} 没有及时响应"))??;
    let (from, to) = tokio::io::split(line);
    Ok(((Reader { from, frames: Frames { buf: rest, ..Frames::default() }, raw: false }, Writer { to, mask: true, raw: false }), chosen))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(masked: bool, bytes: &[u8], step: usize) -> Vec<Result<Message, u16>> {
        let mut f = Frames { masked, ..Frames::default() };
        let mut out = Vec::new();
        for part in bytes.chunks(step) {
            f.buf.extend(part);
            loop {
                match f.take() {
                    Ok(Some(m)) => out.push(Ok(m)),
                    Ok(None) => break,
                    Err((code, _)) => {
                        out.push(Err(code));
                        return out;
                    }
                }
            }
        }
        out
    }

    #[test]
    fn messages_survive_any_cutting_and_masking() {
        let all = [
            Message::Text("你好".into()), Message::Binary(vec![7; 125]), Message::Binary(vec![1; 126]), Message::Ping(b"x".to_vec()),
            Message::Binary((0..70_000).map(|i| i as u8).collect()), Message::Text(String::new()), Message::Close(4000, "再见".into()), Message::Close(1005, String::new()),
        ];
        for mask in [true, false] {
            let bytes: Vec<u8> = all.iter().flat_map(|m| frame(m, mask)).collect();
            for step in [1, 3, 1000, bytes.len()] {
                assert_eq!(read(mask, &bytes, step), all.iter().cloned().map(Ok).collect::<Vec<_>>(), "{mask} {step}");
            }
            assert_eq!(read(!mask, &bytes, 9), [Err(1002)], "the wrong side masks");
        }
    }

    #[test]
    fn pieces_belong_together_and_nonsense_ends_the_connection() {
        // "ab" in two pieces with a ping in between.
        assert_eq!(read(false, b"\x01\x01a\x89\x00\x80\x01b", 1), [Ok(Message::Ping(vec![])), Ok(Message::Text("ab".into()))]);
        for (bad, code) in [
            (&b"\x80\x01b"[..], 1002),
            (b"\x01\x01a\x81\x01b", 1002),
            (b"\xc1\x00", 1002),
            (b"\x83\x00", 1002),
            (b"\x09\x00", 1002),
            (b"\x89\x7e\x00\x80", 1002),
            (b"\x88\x01x", 1002),
            (b"\x81\x01\xff", 1007),
            (b"\x82\x7f\x00\x00\x00\x00\x7f\x00\x00\x00", 1009),
            (b"\x82\x7f\xff\xff\xff\xff\xff\xff\xff\xff", 1009),
        ] {
            assert_eq!(read(false, bad, 1), [Err(code)], "{bad:?}");
        }
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert_eq!((cut("你好", 5), cut("ab", 9), cut("你", 2)), ("你", "ab", ""));
    }

    /// `kind`, how long, and what.
    fn der(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
        let all = parts.concat();
        let n = u16::try_from(all.len()).unwrap().to_be_bytes();
        [&[kind, 0x82, n[0], n[1]][..], &all].concat()
    }

    /// A certificate of version 1, as old instructions for home servers make them. Its own signature is
    /// nonsense, because nobody looks at it. Returns also the private key that belongs to it.
    fn old_certificate() -> (Vec<u8>, Vec<u8>) {
        use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
        let rng = ring::rand::SystemRandom::new();
        let secret = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, secret.as_ref(), &rng).unwrap();
        let ec = provider().signature_verification_algorithms.all[0].public_key_alg_id();
        let key = der(0x30, &[&der(0x30, &[ec.as_ref()]), &der(3, &[&[0], pair.public_key().as_ref()])]);
        let empty = der(0x30, &[]);
        let inside = der(0x30, &[&der(2, &[&[1]]), &empty, &empty, &empty, &empty, &key]);
        (der(0x30, &[&inside, &empty, &der(3, &[&[0]])]), secret.as_ref().to_vec())
    }

    #[tokio::test]
    async fn a_device_is_known_by_its_key_alone() {
        use tokio_rustls::rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer, sign::{CertifiedKey, SingleCertAndKey}, version};
        let serve = |cert: &[u8], secret: &[u8], v| {
            let key = suite::sign::any_supported_type(&PrivatePkcs8KeyDer::from(secret.to_vec()).into()).unwrap();
            let one = SingleCertAndKey::from(CertifiedKey::new(vec![CertificateDer::from(cert.to_vec())], key));
            let c = ServerConfig::builder_with_provider(provider()).with_protocol_versions(&[v]).unwrap().with_no_client_auth().with_cert_resolver(Arc::new(one));
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.set_nonblocking(true).unwrap();
            let (l, addr) = (tokio::net::TcpListener::from_std(l.try_clone().unwrap()).unwrap(), l.local_addr().unwrap());
            tokio::spawn(async move {
                let accept = tokio_rustls::TlsAcceptor::from(Arc::new(c));
                while let Ok((s, _)) = l.accept().await {
                    if let Ok(mut s) = accept.accept(s).await {
                        let _ = s.write_all(b"ok").await;
                        let _ = s.shutdown().await;
                    }
                }
            });
            addr
        };
        let ((cert, secret), (_, other)) = (old_certificate(), old_certificate());
        for v in [&version::TLS12, &version::TLS13] {
            let addr = serve(&cert, &secret, v);
            let key = shown_key(addr, "lamp.local").await.unwrap();
            let mut line = connect(&[addr], Some(("lamp.local", Proof::Key(&key))), "lamp").await.unwrap();
            let mut said = Vec::new();
            line.read_to_end(&mut said).await.unwrap();
            assert_eq!(said, b"ok");
            assert!(connect(&[addr], Some(("lamp.local", Proof::Public)), "lamp").await.err().unwrap().contains("无法验证"));
            assert!(connect(&[addr], Some(("lamp.local", Proof::Own)), "lamp").await.is_ok());
            let wrong = format!("sha256//{}", B64.encode([7u8; 32]));
            assert!(connect(&[addr], Some(("lamp.local", Proof::Key(&wrong))), "lamp").await.err().unwrap().contains("不一样"));
            // Somebody shows the lamp's certificate without having its key.
            let copy = serve(&cert, &other, v);
            assert_eq!(shown_key(copy, "lamp.local").await.as_ref(), Some(&key));
            assert!(connect(&[copy], Some(("lamp.local", Proof::Key(&key))), "lamp").await.is_err() && connect(&[copy], Some(("lamp.local", Proof::Own)), "lamp").await.is_err());
        }
        for n in 0..cert.len() {
            assert!(public_key(&cert[..n]).is_none(), "{n}");
            let mut bad = cert.clone();
            bad[n] ^= 0xff;
            let _ = public_key(&bad);
        }
    }

    /// Needs the internet: `cargo test -p evuios-daemon public_server -- --ignored`
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn a_public_server_answers_over_tls() {
        let addr = tokio::net::lookup_host(("ws.postman-echo.com", 443)).await.unwrap().find(|a| a.is_ipv4()).unwrap();
        let host = "ws.postman-echo.com";
        let line = connect(&[addr], Some((host, Proof::Public)), host).await.unwrap();
        let ((mut r, mut w), _) = upgrade(line, host, "/raw", &[], "").await.unwrap();
        w.send(&Message::Text("你好".into())).await.unwrap();
        assert_eq!(r.next().await, Message::Text("你好".into()));
        let nobody = format!("sha256//{}", B64.encode([0u8; 32]));
        assert!(connect(&[addr], Some((host, Proof::Key(&nobody))), host).await.err().unwrap().contains("不一样"));
        for bad in ["expired.badssl.com", "wrong.host.badssl.com", "self-signed.badssl.com"] {
            let addr = tokio::net::lookup_host((bad, 443)).await.unwrap().find(|a| a.is_ipv4()).unwrap();
            assert!(connect(&[addr], Some((bad, Proof::Public)), bad).await.err().unwrap().contains("无法验证"), "{bad}");
        }
    }
}
