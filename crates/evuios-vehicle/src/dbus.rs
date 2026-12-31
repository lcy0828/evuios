//! Just enough D-Bus to ask a service of the car's own system: calls with text or numbers in them, answers that are a
//! yes or no and a text. A library for it would bring thirty others along.

use std::io::{Error, ErrorKind, Result};
use std::path::Path;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Far more than anything that is asked for here.
const MESSAGE_MAX: usize = 64 * 1024;
const CALL: u8 = 1;
const RETURN: u8 = 2;
const ERROR: u8 = 3;

pub(crate) struct Whom {
    pub service: &'static str,
    pub path: &'static str,
    pub interface: &'static str,
}

const THE_BUS: Whom = Whom { service: "org.freedesktop.DBus", path: "/org/freedesktop/DBus", interface: "org.freedesktop.DBus" };

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    pub yes: bool,
    pub text: String,
}

/// A connection. After any error it is of no more use: what still arrives belongs to nobody.
pub(crate) struct Bus {
    to: BufReader<UnixStream>,
    calls: u32,
}

impl Bus {
    pub async fn connect(socket: &Path) -> Result<Self> {
        let mut to = BufReader::new(UnixStream::connect(socket).await?);
        // SAFETY: always succeeds, no arguments.
        let me: String = unsafe { libc::geteuid() }.to_string().bytes().map(|b| format!("{b:02x}")).collect();
        to.write_all(format!("\0AUTH EXTERNAL {me}\r\n").as_bytes()).await?;
        let mut line = Vec::new();
        (&mut to).take(512).read_until(b'\n', &mut line).await?;
        if !line.starts_with(b"OK ") {
            return Err(ErrorKind::PermissionDenied.into());
        }
        to.write_all(b"BEGIN\r\n").await?;
        let mut bus = Self { to, calls: 0 };
        // Nobody else may be spoken to before that.
        match bus.ask(&THE_BUS, "Hello", &[&[]]).await?.pop().flatten() {
            Some(_) => Ok(bus),
            None => Err(ErrorKind::ConnectionRefused.into()),
        }
    }

    /// All of it at once, and then the answers in the same order. `None`: there is nobody, or they would not.
    pub async fn ask(&mut self, whom: &Whom, member: &str, each: &[&[&str]]) -> Result<Vec<Option<Answer>>> {
        let first = self.calls + 1;
        let mut out = Vec::new();
        for args in each {
            self.calls += 1;
            let mut body = Vec::new();
            args.iter().for_each(|a| put_text(&mut body, a));
            out.extend(call(self.calls, whom, member, &"s".repeat(args.len()), &body));
        }
        self.to.write_all(&out).await?;
        self.answers(first, each.len()).await
    }

    /// The same with numbers. Whether somebody has done it.
    pub async fn tell(&mut self, whom: &Whom, member: &str, numbers: &[u32]) -> Result<bool> {
        self.calls += 1;
        let body: Vec<u8> = numbers.iter().flat_map(|n| n.to_le_bytes()).collect();
        self.to.write_all(&call(self.calls, whom, member, &"u".repeat(numbers.len()), &body)).await?;
        Ok(self.answers(self.calls, 1).await?.iter().all(Option::is_some))
    }

    /// The same with texts that have names, the way the car's voice assistant has things done. Whom to tell how
    /// it went, the first argument, is nobody.
    pub async fn request(&mut self, whom: &Whom, member: &str, named: &[(&str, &str)]) -> Result<bool> {
        self.calls += 1;
        let mut body = Vec::new();
        put_text(&mut body, "{}");
        align(&mut body, 4);
        let length = body.len();
        body.extend([0; 4]);
        align(&mut body, 8);
        let from = body.len();
        for (name, value) in named {
            align(&mut body, 8);
            put_text(&mut body, name);
            body.extend([1, b's', 0]);
            put_text(&mut body, value);
        }
        let many = (body.len() - from) as u32;
        body[length..length + 4].copy_from_slice(&many.to_le_bytes());
        self.to.write_all(&call(self.calls, whom, member, "sa{sv}", &body)).await?;
        Ok(self.answers(self.calls, 1).await?.iter().all(Option::is_some))
    }

    async fn answers(&mut self, first: u32, many: usize) -> Result<Vec<Option<Answer>>> {
        let mut answers: Vec<Option<Option<Answer>>> = vec![None; many];
        while answers.iter().any(Option::is_none) {
            if let Some((n, answer)) = self.hear().await?
                && let Some(slot) = n.checked_sub(first).and_then(|i| answers.get_mut(i as usize))
            {
                *slot = Some(answer);
            }
        }
        Ok(answers.into_iter().flatten().collect())
    }

    /// The next message, if it answers a call: which one, and what it says.
    async fn hear(&mut self) -> Result<Option<(u32, Option<Answer>)>> {
        let mut head = [0; 16];
        self.to.read_exact(&mut head).await?;
        let number = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as usize;
        let (body, fields) = (number(4), number(12));
        if head[0] != b'l' || body > MESSAGE_MAX || fields > MESSAGE_MAX {
            return Err(Error::new(ErrorKind::InvalidData, "not a message for this program"));
        }
        let mut rest = vec![0; fields.next_multiple_of(8) + body];
        self.to.read_exact(&mut rest).await?;
        let (fields, body) = (&rest[..fields], &rest[fields.next_multiple_of(8)..]);
        let understood = Fields::read(fields).and_then(|f| match (head[1], f.answers) {
            (RETURN, Some(n)) => Some(Some((n, Some(answer(f.types, body)?)))),
            (ERROR, Some(n)) => Some(Some((n, None))),
            _ => Some(None),
        });
        understood.ok_or_else(|| Error::new(ErrorKind::InvalidData, "a message that makes no sense"))
    }
}

/// What stands in front of a message.
#[derive(Default)]
struct Fields<'a> {
    answers: Option<u32>,
    types: &'a str,
}

impl<'a> Fields<'a> {
    fn read(bytes: &'a [u8]) -> Option<Self> {
        let (mut from, mut out) = (In { of: bytes, at: 0 }, Self::default());
        while from.at < bytes.len() {
            from.align(8);
            let which = from.take(1)?[0];
            match from.types()? {
                "u" => {
                    let n = from.number()?;
                    out.answers = if which == 5 { Some(n) } else { out.answers };
                }
                "g" => {
                    let types = from.types()?;
                    out.types = if which == 8 { types } else { out.types };
                }
                "s" | "o" => {
                    from.text()?;
                }
                _ => return None,
            }
        }
        Some(out)
    }
}

fn answer(types: &str, body: &[u8]) -> Option<Answer> {
    let (mut from, mut out) = (In { of: body, at: 0 }, Answer::default());
    for t in types.chars() {
        match t {
            'b' => out.yes = from.number()? != 0,
            's' => from.text()?.clone_into(&mut out.text),
            'i' | 'u' => _ = from.number()?,
            _ => return None,
        }
    }
    Some(out)
}

struct In<'a> {
    of: &'a [u8],
    at: usize,
}

impl<'a> In<'a> {
    fn align(&mut self, to: usize) {
        self.at = self.at.next_multiple_of(to);
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let part = self.of.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(part)
    }

    fn number(&mut self) -> Option<u32> {
        self.align(4);
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn text(&mut self) -> Option<&'a str> {
        let n = self.number()? as usize;
        self.ends_with_zero(n)
    }

    /// Of what types the values are. Its length takes a single byte.
    fn types(&mut self) -> Option<&'a str> {
        let n = self.take(1)?[0].into();
        self.ends_with_zero(n)
    }

    fn ends_with_zero(&mut self, n: usize) -> Option<&'a str> {
        let text = std::str::from_utf8(self.take(n)?).ok()?;
        (self.take(1)? == [0]).then_some(text)
    }
}

fn align(out: &mut Vec<u8>, to: usize) {
    out.resize(out.len().next_multiple_of(to), 0);
}

fn put_text(out: &mut Vec<u8>, s: &str) {
    align(out, 4);
    out.extend((s.len() as u32).to_le_bytes());
    out.extend(s.as_bytes());
    out.push(0);
}

fn call(number: u32, whom: &Whom, member: &str, types: &str, body: &[u8]) -> Vec<u8> {
    let mut fields = Vec::new();
    for (which, kind, s) in [(1, b'o', whom.path), (2, b's', whom.interface), (3, b's', member), (6, b's', whom.service)] {
        align(&mut fields, 8);
        fields.extend([which, 1, kind, 0]);
        put_text(&mut fields, s);
    }
    if !types.is_empty() {
        align(&mut fields, 8);
        fields.extend([8, 1, b'g', 0, types.len() as u8]);
        fields.extend(types.as_bytes());
        fields.push(0);
    }
    message(CALL, number, &fields, body)
}

fn message(kind: u8, number: u32, fields: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = vec![b'l', kind, 0, 1];
    for n in [body.len() as u32, number, fields.len() as u32] {
        out.extend(n.to_le_bytes());
    }
    out.extend(fields);
    align(&mut out, 8);
    out.extend(body);
    out
}

#[cfg(any(test, feature = "fake"))]
pub mod fake {
    //! A bus with the car's service on it, for one connection at a time.

    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use tokio::net::UnixListener;
    use tokio::task::JoinHandle;

    use super::*;

    #[derive(Default)]
    pub struct Signals {
        pub now: BTreeMap<String, String>,
        pub written: Vec<(String, String)>,
        /// Nobody has this name on the bus.
        pub is_away: bool,
        /// It takes everything and says nothing.
        pub hangs: bool,
        pub calls: usize,
        /// Who wants which of the cameras that are sent on request.
        pub turns: BTreeMap<u32, u32>,
        /// It takes a while until the camera follows.
        pub switches_late: bool,
        /// Recorded native CenterDisplayDbus.displayMessage calls `(msg, color, mode)`.
        pub popups: Vec<(String, String, Option<String>)>,
        /// Simulate legacy firmware whose `displayMessage` only accepts 2 string arguments.
        pub popup_arity_two_only: bool,
    }

    impl Signals {
        /// The highest number wins, as in the car.
        pub fn turn(&mut self, reason: u32, camera: u32) {
            self.turns.insert(reason, camera);
            let name = match self.turns.values().rev().find(|c| **c != 0) {
                Some(1) => "Selfie",
                Some(5) => "LeftPillar",
                Some(7) => "RightPillar",
                Some(10) => "Octa",
                _ => "None",
            };
            self.now.insert("GUI_selectableCameraRequest".into(), name.into());
            if !self.switches_late {
                self.now.insert("GUI_selectableCameraActive".into(), name.into());
            }
        }
    }

    fn member(fields: &[u8]) -> &str {
        let mut from = In { of: fields, at: 0 };
        loop {
            from.align(8);
            let which = from.take(1).expect("no member")[0];
            match from.types().unwrap() {
                "g" => from.types(),
                _ if which == 3 => return from.text().unwrap(),
                _ => from.text(),
            }
            .unwrap();
        }
    }

    fn reply(to: u32, answer: Option<(&str, bool, &str)>) -> Vec<u8> {
        let mut fields = vec![5, 1, b'u', 0];
        fields.extend(to.to_le_bytes());
        let Some((types, yes, text)) = answer else { return message(ERROR, 7, &fields, &[]) };
        fields.extend([8, 1, b'g', 0, types.len() as u8]);
        fields.extend(types.as_bytes());
        fields.push(0);
        let mut body = Vec::new();
        for t in types.chars() {
            if t == 'b' { body.extend(u32::from(yes).to_le_bytes()) } else { put_text(&mut body, text) }
        }
        message(RETURN, 7, &fields, &body)
    }

    async fn speak(s: UnixStream, signals: &Mutex<Signals>) -> Result<()> {
        let mut s = BufReader::new(s);
        let mut line = String::new();
        s.read_line(&mut line).await?;
        let me = line.strip_prefix("\0AUTH EXTERNAL ").and_then(|l| l.strip_suffix("\r\n")).expect("not how it starts");
        assert!(me.len() >= 2 && me.len().is_multiple_of(2) && me.bytes().all(|b| b.is_ascii_hexdigit()), "{me}");
        s.write_all(b"OK 0123456789abcdef0123456789abcdef\r\n").await?;
        line.clear();
        s.read_line(&mut line).await?;
        assert_eq!(line, "BEGIN\r\n");
        let mut waiting = Vec::new();
        loop {
            let mut head = [0; 16];
            s.read_exact(&mut head).await?;
            let number = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
            let (body, serial, fields) = (number(4) as usize, number(8), number(12) as usize);
            assert_eq!((&head[..4], serial > 0), (&[b'l', CALL, 0, 1][..], true));
            let mut rest = vec![0; fields.next_multiple_of(8) + body];
            s.read_exact(&mut rest).await?;
            let mut args = In { of: &rest[fields.next_multiple_of(8)..], at: 0 };
            let answer = {
                let mut g = signals.lock().unwrap();
                match member(&rest[..fields]) {
                    "Hello" => reply(serial, Some(("s", false, ":1.42"))),
                    _ if g.is_away => reply(serial, None),
                    "get_data_value" => {
                        g.calls += 1;
                        let value = g.now.get(args.text().unwrap());
                        reply(serial, Some(("bs", value.is_some(), value.map_or("", String::as_str))))
                    }
                    "set_data_value" => {
                        let [name, value, a, b] = std::array::from_fn(|_| args.text().unwrap().to_owned());
                        assert!(a.is_empty() && b.is_empty());
                        let known = g.now.contains_key(&name);
                        if known {
                            g.now.insert(name.clone(), value.clone());
                            g.written.push((name, value));
                        }
                        reply(serial, Some(("b", known, "")))
                    }
                    "requestSelectableCamera" => {
                        let [reason, camera] = std::array::from_fn(|_| args.number().unwrap());
                        g.turn(reason, camera);
                        reply(serial, Some(("", false, "")))
                    }
                    "uiSentryModeSetting" => {
                        assert_eq!(args.text(), Some("{}"));
                        let (_, ()) = (args.number(), args.align(8));
                        let wanted = (args.text(), args.types(), args.text());
                        let state = match wanted {
                            (Some("setting"), Some("s"), Some("enable")) => "Armed",
                            (Some("setting"), Some("s"), Some("disable")) => "Off",
                            other => panic!("{other:?}"),
                        };
                        let can = g.now.get("GUI_sentryModeUnavailableReason").is_none_or(String::is_empty);
                        if can {
                            g.now.insert("GUI_sentryModeState".into(), state.into());
                            g.written.push(("sentry".into(), state.into()));
                        }
                        reply(serial, can.then_some(("", false, "")))
                    }
                    "displayMessage" => {
                        let msg = args.text().unwrap().to_owned();
                        let color = args.text().unwrap().to_owned();
                        let mode = args.text().map(str::to_owned);
                        if mode.is_some() && g.popup_arity_two_only {
                            reply(serial, None)
                        } else {
                            g.popups.push((msg, color, mode));
                            reply(serial, Some(("", false, "")))
                        }
                    }
                    other => panic!("{other}"),
                }
            };
            if signals.lock().unwrap().hangs {
                continue;
            }
            waiting.push(answer);
            if s.buffer().is_empty() {
                // The last one first, and something in between that nobody has asked for.
                waiting.push(message(4, 9, &[3, 1, b's', 0, 2, 0, 0, 0, b'h', b'i', 0], &[]));
                let all: Vec<u8> = waiting.drain(..).rev().flatten().collect();
                s.write_all(&all).await?;
            }
        }
    }

    pub fn start(socket: &Path, signals: Arc<Mutex<Signals>>) -> JoinHandle<()> {
        let _ = std::fs::remove_file(socket);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let l = UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let _ = speak(s, &signals).await;
            }
        })
    }
}
