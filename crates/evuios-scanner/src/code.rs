//! Reads the JavaScript of an app the way a colleague would: not to understand all of it, only to notice
//! where it asks EvuiOS for something that does not exist, or that the manifest does not mention.
//!
//! What cannot be seen from the text alone is left alone. These are hints for the developer; whether an
//! app can be installed never depends on them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use evpkg_spec::{APP_SITE_ZH, Cap, Manifest, Site, as_http, is_like_app, site_of};
use evuios_api::shape::{self, Known, Shape, did_you_mean, nearest};
use evuios_api::{CapRule, Context, EVENTS, body_action, method};
use serde::Deserialize;

use crate::{Finding, FindingLevel, Package};

/// Written by the build of the SDK.
const SURFACE: &str = include_str!("../../../sdk/web/dist/surface.json");
/// Beyond this it is a library or a bundle with everything in it.
const MAX_FILE: u64 = 4 * 1024 * 1024;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Entry {
    args: Option<Vec<Arg>>,
    calls: Vec<String>,
    events: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Arg {
    name: String,
    optional: bool,
    #[serde(default)]
    rest: bool,
    #[serde(rename = "type")]
    ts: String,
}

static ALL: LazyLock<BTreeMap<String, Entry>> = LazyLock::new(|| serde_json::from_str(SURFACE).expect("written by our own build"));

// ---------------------------------------------------------------- words of the language

#[derive(Clone, Debug, PartialEq)]
enum Token<'a> {
    Name(&'a str),
    Number,
    Text(String),
    /// `(`, `{`, `=>`, `?.` and so on.
    Sign(&'a str),
    /// The two ends of a text with something computed in it.
    Begin,
    End,
    Pattern,
}

struct Lexer<'a> {
    src: &'a str,
    at: usize,
    deep: u32,
    out: Vec<(usize, Token<'a>)>,
}

const SIGNS: &[&str] = &["...", "?.", "=>", "??", "||", "&&", "==", "!="];

impl<'a> Lexer<'a> {
    fn read(src: &'a str) -> Vec<(usize, Token<'a>)> {
        let mut l = Lexer { src, at: 0, deep: 0, out: Vec::new() };
        l.run(false);
        l.out
    }

    fn rest(&self) -> &'a str {
        &self.src[self.at..]
    }

    fn put(&mut self, from: usize, t: Token<'a>) {
        self.out.push((from, t));
    }

    /// After a value a slash divides, elsewhere it begins a pattern.
    fn after_value(&self) -> bool {
        match self.out.last().map(|(_, t)| t) {
            Some(Token::Name(n)) => !matches!(*n, "return" | "typeof" | "case" | "in" | "of" | "delete" | "void" | "throw" | "new" | "else" | "do" | "await" | "yield"),
            Some(Token::Number | Token::Text(_) | Token::End | Token::Pattern) => true,
            Some(Token::Sign(s)) => matches!(*s, ")" | "]" | "}"),
            _ => false,
        }
    }

    /// `inside`: within `${ }`, whose end is not ours to read.
    fn run(&mut self, inside: bool) {
        let mut depth = 0;
        while let Some(c) = self.rest().chars().next() {
            let from = self.at;
            let r = self.rest();
            if c.is_whitespace() {
                self.at += c.len_utf8();
            } else if r.starts_with("//") || r.starts_with("<!--") {
                self.at += r.find('\n').unwrap_or(r.len());
            } else if let Some(c) = r.strip_prefix("/*") {
                self.at += c.find("*/").map_or(r.len(), |i| i + 4);
            } else if c.is_alphabetic() || matches!(c, '_' | '$' | '#') {
                let end = r.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#'))).unwrap_or(r.len());
                self.at += end;
                self.put(from, Token::Name(&r[..end]));
            } else if c.is_ascii_digit() || (c == '.' && r[1..].starts_with(|c: char| c.is_ascii_digit())) {
                self.at += r.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_')).unwrap_or(r.len());
                self.put(from, Token::Number);
            } else if c == '\'' || c == '"' {
                self.quoted(c);
            } else if c == '`' {
                self.template();
            } else if c == '/' && !self.after_value() && self.pattern() {
            } else {
                let sign = SIGNS.iter().find(|s| r.starts_with(**s)).map_or(&r[..c.len_utf8()], |s| &r[..s.len()]);
                match sign {
                    "{" => depth += 1,
                    "}" if inside && depth == 0 => return,
                    "}" => depth -= 1,
                    _ => {}
                }
                self.at += sign.len();
                self.put(from, Token::Sign(sign));
            }
        }
    }

    fn escaped(&mut self, into: &mut String) {
        self.at += 1;
        let Some(c) = self.rest().chars().next() else { return };
        self.at += c.len_utf8();
        let coded = |l: &mut Self, n: usize| {
            let v = l.rest().get(..n).and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32);
            l.at += if v.is_some() { n } else { 0 };
            v
        };
        match c {
            'n' => into.push('\n'),
            't' => into.push('\t'),
            'r' => into.push('\r'),
            '\n' => {}
            'x' => into.extend(coded(self, 2)),
            'u' => into.push(coded(self, 4).unwrap_or('\u{fffd}')),
            c => into.push(c),
        }
    }

    fn quoted(&mut self, q: char) {
        let from = self.at;
        self.at += 1;
        let mut s = String::new();
        while let Some(c) = self.rest().chars().next() {
            match c {
                '\\' => self.escaped(&mut s),
                // Not a text after all; begin again on the next line.
                '\n' => return,
                c => {
                    self.at += c.len_utf8();
                    if c == q {
                        return self.put(from, Token::Text(s));
                    }
                    s.push(c);
                }
            }
        }
    }

    fn template(&mut self) {
        let from = self.at;
        self.at += 1;
        let (mut s, mut fixed) = (String::new(), true);
        while let Some(c) = self.rest().chars().next() {
            if c == '\\' {
                self.escaped(&mut s);
            } else if self.rest().starts_with("${") {
                if fixed {
                    self.put(from, Token::Begin);
                }
                fixed = false;
                self.at += 2;
                self.deep += 1;
                if self.deep > 60 {
                    // Nobody writes this by hand.
                    self.at = self.src.len();
                    break;
                }
                self.run(true);
                self.deep -= 1;
                self.at = (self.at + 1).min(self.src.len());
            } else {
                self.at += c.len_utf8();
                if c == '`' {
                    break;
                }
                s.push(c);
            }
        }
        self.put(from, if fixed { Token::Text(s) } else { Token::End });
    }

    fn pattern(&mut self) -> bool {
        let r = self.rest();
        let (mut class, mut skip) = (false, false);
        for (i, c) in r.char_indices().skip(1) {
            match c {
                '\n' => return false,
                _ if skip => skip = false,
                '\\' => skip = true,
                '[' => class = true,
                ']' => class = false,
                '/' if !class => {
                    let from = self.at;
                    let flags = r[i + 1..].find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(r.len() - i - 1);
                    self.at += i + 1 + flags;
                    self.put(from, Token::Pattern);
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}

/// Only the scripts of a page, everything else blanked so that places stay where they are.
fn scripts_of(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out: Vec<u8> = html.bytes().map(|b| if b == b'\n' { b } else { b' ' }).collect();
    let mut at = 0;
    while let Some(i) = lower[at..].find("<script") {
        let tag = at + i;
        let Some(open) = lower[tag..].find('>').map(|i| tag + i + 1) else { break };
        let end = lower[open..].find("</script").map_or(html.len(), |i| open + i);
        let head = &lower[tag..open];
        let kind = head.split_once("type=").map(|(_, t)| t.trim_start_matches(['"', '\'']).split(['"', '\'', '>', ' ']).next().unwrap_or_default());
        if !head.contains(" src=") && matches!(kind, None | Some("" | "module" | "text/javascript" | "application/javascript")) {
            out[open..end].copy_from_slice(&html.as_bytes()[open..end]);
        }
        at = end.max(open);
    }
    String::from_utf8(out).unwrap_or_default()
}

// ---------------------------------------------------------------- what is asked of EvuiOS

struct Reader<'a> {
    t: Vec<(usize, Token<'a>)>,
}

impl<'a> Reader<'a> {
    fn get(&self, i: usize) -> Option<&Token<'a>> {
        self.t.get(i).map(|(_, t)| t)
    }

    fn is(&self, i: usize, s: &str) -> bool {
        matches!(self.get(i), Some(Token::Sign(x)) if *x == s)
    }

    fn name(&self, i: usize) -> Option<&'a str> {
        match self.get(i) {
            Some(Token::Name(n)) => Some(n),
            _ => None,
        }
    }

    /// The first of `ends` that belongs to the brackets we are in, or a closing bracket that does not
    /// match any. That can be where we already are, so a loop must stop there unless it is a comma.
    fn skip_to(&self, mut i: usize, ends: &[&str]) -> usize {
        let mut depth = 0;
        while let Some(t) = self.get(i) {
            match t {
                Token::Sign(s) if depth == 0 && ends.contains(s) => return i,
                Token::Sign("(" | "[" | "{") | Token::Begin => depth += 1,
                Token::Sign(")" | "]" | "}") | Token::End => depth -= 1,
                _ => {}
            }
            if depth < 0 {
                return i;
            }
            i += 1;
        }
        i
    }

    /// A value and where it ends, which is at one of `ends`. Anything computed is not known.
    fn value(&self, i: usize, ends: &[&str], deep: u32) -> (Known, usize) {
        let end = self.skip_to(i, ends);
        let (v, after) = match self.get(i) {
            _ if end == i || deep > 12 => (Known::Unknown, end),
            Some(Token::Text(s)) => (Known::Text(s.clone()), i + 1),
            Some(Token::Number) => (Known::Number, i + 1),
            Some(Token::Sign("-")) if self.get(i + 1) == Some(&Token::Number) => (Known::Number, i + 2),
            Some(Token::Name("true" | "false")) => (Known::Bool, i + 1),
            Some(Token::Name("null" | "undefined")) => (Known::Null, i + 1),
            Some(Token::Sign("[")) => self.list(i + 1, deep + 1),
            Some(Token::Sign("{")) => self.object(i + 1, deep + 1),
            _ => (Known::Unknown, end),
        };
        (if after == end { v } else { Known::Unknown }, end)
    }

    fn list(&self, mut i: usize, deep: u32) -> (Known, usize) {
        let mut all = Vec::new();
        while self.get(i).is_some() && !self.is(i, "]") {
            if self.is(i, "...") {
                return (Known::Unknown, self.skip_to(i, &["]"]) + 1);
            }
            let (v, end) = self.value(i, &[",", "]"], deep);
            all.push(v);
            i = end;
            if !self.is(i, ",") {
                break;
            }
            i += 1;
        }
        self.closed(i, "]", Known::List(all))
    }

    fn object(&self, mut i: usize, deep: u32) -> (Known, usize) {
        let (mut given, mut open) = (Vec::new(), false);
        while self.get(i).is_some() && !self.is(i, "}") {
            let key = match self.get(i) {
                Some(Token::Name(n)) => Some((*n).to_owned()),
                Some(Token::Text(s)) => Some(s.clone()),
                _ => None,
            };
            let end = match key {
                Some(k) if self.is(i + 1, ":") => {
                    let (v, end) = self.value(i + 2, &[",", "}"], deep);
                    given.push((k, v));
                    end
                }
                // `{ text }`, or a function written as `text() { }`.
                Some(k) if self.is(i + 1, ",") || self.is(i + 1, "}") || self.is(i + 1, "(") => {
                    given.push((k, Known::Unknown));
                    self.skip_to(i + 1, &[",", "}"])
                }
                _ => {
                    open = true;
                    self.skip_to(i, &[",", "}"])
                }
            };
            i = end;
            if !self.is(i, ",") {
                break;
            }
            i += 1;
        }
        self.closed(i, "}", Known::Fields { given, open })
    }

    /// With the wrong bracket at its end, or none, it is not what it looked like.
    fn closed(&self, i: usize, with: &str, v: Known) -> (Known, usize) {
        if self.is(i, with) { (v, i + 1) } else { (Known::Unknown, i) }
    }

    /// `None` in place of the rest once something is spread.
    fn args(&self, mut i: usize) -> (Vec<Known>, bool) {
        let mut all = Vec::new();
        while self.get(i).is_some() && !self.is(i, ")") {
            if self.is(i, "...") {
                return (all, true);
            }
            let (v, end) = self.value(i, &[",", ")"], 0);
            all.push(v);
            i = end;
            if !self.is(i, ",") {
                break;
            }
            i += 1;
        }
        // Cut off or malformed: nothing is said about what seems to be missing.
        let whole = self.is(i, ")");
        (all, !whole)
    }
}

struct Look<'m> {
    m: &'m Manifest,
    /// Said only once for the whole app, where it is first needed.
    caps: BTreeSet<Cap>,
    used: BTreeSet<Cap>,
    /// Some call could be anything.
    guesswork: bool,
    out: Vec<(usize, String)>,
}

impl Look<'_> {
    fn say(&mut self, at: usize, text: String) {
        self.out.push((at, text));
    }

    fn needs(&mut self, at: usize, cap: Cap, what: &str) {
        self.used.insert(cap);
        if !self.m.declares(cap) && self.caps.insert(cap) {
            self.say(at, format!("{what} 需要权限 {}（{}），evpkg.json 的 permissions 里没有写", cap.wire(), cap.title_zh()));
        }
    }

    /// `given`: the value that decides which permission it takes, for methods where that varies.
    fn uses(&mut self, at: usize, name: &str, what: &str, given: Option<&str>) {
        let Some(m) = method(name) else { return };
        match m.cap {
            CapRule::None => {}
            CapRule::One(c) => self.needs(at, c, what),
            CapRule::ByBodyAction => match given.map(body_action) {
                Some(Some(a)) => self.needs(at, a.cap, &format!("{what}('{}')", a.name)),
                _ => self.guesswork = true,
            },
            CapRule::ByVehicleCategory => match given.and_then(evpkg_spec::VehicleCategory::parse) {
                Some(c) => self.needs(at, c.cap(), &format!("{what}('{}')", c.wire())),
                None => {
                    let mine: Vec<Cap> = m.cap.all().into_iter().filter(|c| self.m.declares(*c)).collect();
                    if mine.is_empty() {
                        self.needs(at, Cap::VehicleState, what);
                    } else {
                        self.used.extend(mine);
                    }
                    self.guesswork = true;
                }
            },
            CapRule::ByAddress => match given.map(|url| (url, site_of(&as_http(url)))) {
                Some((_, Some(Site::Web(_)))) => self.needs(at, Cap::Network, what),
                Some((url, Some(Site::Near(_)))) => self.needs(at, Cap::NetworkLocal, &format!("{what}('{url}')")),
                Some((url, Some(Site::App(_)))) => self.needs(at, Cap::Actions, &format!("{what}('{url}')")),
                Some((url, None)) if is_like_app(url) => self.say(at, format!("{what} 到不了 '{url}'：{APP_SITE_ZH}")),
                Some((url, None)) => self.say(at, format!("{what} 到不了 '{url}'：要写完整的网址，车机自己和车内网络的地址也不行")),
                None => {
                    let mine: Vec<Cap> = m.cap.all().into_iter().filter(|c| self.m.declares(*c)).collect();
                    match mine.is_empty() {
                        true => self.needs(at, Cap::Network, what),
                        false => self.used.extend(mine),
                    }
                }
            },
        }
        // Opening a page of the network at home takes no permission, only that it is in the manifest.
        if name == "window.open_external" {
            self.used.insert(Cap::NetworkLocal);
        }
        if name == "plugin.send" && self.m.plugin.is_none() && self.m.native.is_none() {
            self.say(at, format!("{what} 是发给自己的插件或原生程序的，但这个应用都没有"));
        }
        if name == "native.control" && self.m.native.is_none() {
            self.say(at, format!("{what} 需要随包的原生程序，但这个应用没有"));
        }
        if name.starts_with("module.") && self.m.module.is_none() {
            self.say(at, format!("{what} 需要清单里的 module，但这个应用没有"));
        }
    }

    fn hears(&mut self, at: usize, name: &str, what: &str) {
        if let Some(c) = EVENTS.iter().find(|e| e.name == name).and_then(|e| e.cap) {
            self.needs(at, c, what);
        }
    }

    fn device(&mut self, at: usize, id: Option<&Known>) {
        let Some(Known::Text(id)) = id else { return };
        if !self.m.devices.iter().any(|d| d.id == *id) {
            let near = did_you_mean(&nearest(id, self.m.devices.iter().map(|d| d.id.as_str())));
            self.say(at, format!("evpkg.json 的 devices 里没有 '{id}'{near}"));
        }
    }

    fn published(&mut self, at: usize, values: Option<&Known>) {
        let Some(Known::Fields { given, .. }) = values else { return };
        let mine: Vec<&str> = self.m.provides.iter().flat_map(|p| &p.signals).map(|s| s.id.as_str()).collect();
        for (k, _) in given.iter().filter(|(k, _)| !mine.contains(&k.as_str())) {
            self.say(at, format!("evpkg.json 的 provides.signals 里没有 '{k}'{}", did_you_mean(&nearest(k, mine.iter().copied()))));
        }
    }

    /// `evuios.call('…', { … })`
    fn direct(&mut self, at: usize, args: &[Known]) {
        let Some(Known::Text(name)) = args.first() else {
            self.guesswork = true;
            return;
        };
        let Some(m) = method(name) else { return self.say(at, shape::no_such_method(name)) };
        if !m.allows(Context::Ui) {
            return self.say(at, format!("{name} 只能在插件里用，页面请用 SDK 里对应的功能"));
        }
        let none = Known::Null;
        let params = args.get(1).unwrap_or(&none);
        for p in shape::call_problems(name, params) {
            self.say(at, format!("{name}：{}", p.text));
        }
        let field = |k: &str| match params {
            Known::Fields { given, .. } => given.iter().find(|(n, _)| n == k).map(|(_, v)| v),
            _ => None,
        };
        let key = match m.cap {
            CapRule::ByAddress => "url",
            CapRule::ByVehicleCategory => "category",
            _ => "action",
        };
        let given = match field(key) {
            Some(Known::Text(a)) => Some(a.as_str()),
            _ => None,
        };
        self.uses(at, name, name, given);
        match name.as_str() {
            "devices.fetch" | "devices.link" => self.device(at, field("id")),
            "signals.publish" => self.published(at, field("values")),
            "permissions.request" => self.asks(at, field("cap")),
            // What the rule does is seldom written down right there.
            "automation.put" => self.guesswork = true,
            _ => {}
        }
    }

    fn asks(&mut self, at: usize, cap: Option<&Known>) {
        match cap {
            Some(Known::Text(c)) => {
                if let Some(c) = Cap::parse(c) {
                    self.needs(at, c, &format!("申请 '{}'", c.wire()));
                }
            }
            _ => self.guesswork = true,
        }
    }

    /// `evuios.<path>(args)`
    fn function(&mut self, at: usize, path: &str, args: &[Known], more: bool) {
        let e = &ALL[path];
        let what = format!("evuios.{path}");
        let Some(want) = &e.args else { return self.say(at, format!("{what} 不是函数，直接读取即可")) };
        match path {
            "call" => return self.direct(at, args),
            "on" => {
                match args.first() {
                    Some(Known::Text(name)) if EVENTS.iter().any(|e| e.name == *name) => self.hears(at, name, &format!("事件 {name}")),
                    Some(Known::Text(name)) => self.say(at, format!("没有事件 {name}{}", did_you_mean(&nearest(name, EVENTS.iter().map(|e| e.name))))),
                    _ => {}
                }
                return;
            }
            _ => {}
        }
        for (i, a) in want.iter().enumerate().filter(|(_, a)| !a.rest) {
            match args.get(i) {
                Some(v) if !(a.optional && *v == Known::Null) => {
                    for p in shape::parse(&a.ts).unwrap_or(Shape::Any).problems(v, &a.name) {
                        self.say(at, format!("{what}：{}", p.text));
                    }
                }
                None if !a.optional && !more => self.say(at, format!("{what}：缺少第 {} 个参数 {}", i + 1, a.name)),
                _ => {}
            }
        }
        let given = match args.first() {
            Some(Known::Text(a)) => Some(a.as_str()),
            Some(Known::Fields { given, .. }) if path == "vehicle.signals" => given.iter().find(|(k, _)| k == "category").and_then(|(_, v)| match v {
                Known::Text(a) => Some(a.as_str()),
                _ => None,
            }),
            _ => None,
        };
        for c in &e.calls {
            self.uses(at, c, &what, given);
        }
        for n in &e.events {
            self.hears(at, n, &what);
        }
        match path {
            "devices.fetch" | "devices.connect" | "devices.link" => self.device(at, args.first()),
            "signals.publish" => self.published(at, args.first()),
            "permissions.request" => self.asks(at, args.first()),
            _ => {}
        }
    }

    fn file(&mut self, src: &str) {
        let r = Reader { t: Lexer::read(src) };
        // Other names for parts of it: `const { storage } = evuios`, `const car = evuios.vehicle`.
        let mut also: BTreeMap<&str, String> = BTreeMap::new();
        let mut asked: BTreeSet<String> = BTreeSet::new();
        let mut odd: Vec<(usize, String, String)> = Vec::new();
        let global = |i: usize| i < 2 || !(r.is(i - 1, ".") || r.is(i - 1, "?.")) || matches!(r.name(i - 2), Some("window" | "globalThis" | "self"));
        let is_group = |p: &str| p.is_empty() || ALL.keys().any(|k| k.strip_prefix(p).is_some_and(|k| k.starts_with('.')));
        let mut i = 0;
        while i < r.t.len() {
            let (at, start) = (r.t[i].0, i);
            i += 1;
            // The standard way of the web to hear the buttons on the wheel. It needs the permission too.
            if r.name(start) == Some("mediaSession") {
                self.used.insert(Cap::MediaKeys);
            }
            let Some(n) = r.name(start).filter(|_| global(start)) else { continue };
            let mut path = match n {
                "evuios" => String::new(),
                _ => match also.get(n) {
                    Some(p) => p.clone(),
                    None => continue,
                },
            };
            // A key of an object, or a variable of its own.
            if r.is(i, ":") && start > 0 && (r.is(start - 1, "{") || r.is(start - 1, ",")) {
                continue;
            }
            let declared = start > 0 && matches!(r.name(start - 1), Some("const" | "let" | "var" | "function" | "class"));
            if declared {
                if n == "evuios" && !matches!(r.name(i + 1), Some("window" | "globalThis")) {
                    // Something else by the same name.
                    return;
                }
                also.remove(n);
                continue;
            }
            let (mut maybe, mut known) = (false, true);
            loop {
                let soft = r.is(i, "?.");
                if !(soft || r.is(i, ".")) || ALL.contains_key(&path) {
                    break;
                }
                let Some(next) = r.name(i + 1) else { break };
                maybe |= soft;
                let longer = if path.is_empty() { next.to_owned() } else { format!("{path}.{next}") };
                i += 2;
                if !ALL.contains_key(&longer) && !is_group(&longer) {
                    let group = if path.is_empty() { String::new() } else { format!("{path}.") };
                    let near: Vec<&str> = ALL.keys().filter_map(|k| k.strip_prefix(group.as_str())).filter_map(|k| k.split('.').next()).collect::<BTreeSet<_>>().into_iter().collect();
                    let mut hint = did_you_mean(&nearest(next, near.iter().copied()));
                    if hint.is_empty() {
                        // It exists, but somewhere else.
                        hint = did_you_mean(&ALL.keys().filter(|k| k.rsplit('.').next() == Some(next)).map(String::as_str).take(2).collect::<Vec<_>>());
                    }
                    path = longer;
                    known = false;
                    let called = r.is(i, "(") || r.is(i, ".");
                    // Looked at but not used: that is how one finds out whether it is there.
                    if called && !maybe { odd.push((at, path.clone(), hint)) } else { let _ = asked.insert(path.clone()); }
                    break;
                }
                path = longer;
            }
            if !known {
                continue;
            }
            if r.is(i, "(") || (r.is(i, "?.") && r.is(i + 1, "(")) {
                if ALL.contains_key(&path) {
                    let (args, more) = r.args(if r.is(i, "(") { i + 1 } else { i + 2 });
                    self.function(at, &path, &args, more);
                } else {
                    self.say(at, format!("evuios{}{path} 不是函数", if path.is_empty() { "" } else { "." }));
                }
                continue;
            }
            // Handed on without being called: `button.onclick = evuios.exit`.
            if let Some(e) = ALL.get(&path) {
                let what = format!("evuios.{path}");
                for c in &e.calls {
                    self.uses(at, c, &what, None);
                }
                for n in &e.events {
                    self.hears(at, n, &what);
                }
            } else if r.is(i, "[") {
                self.guesswork = true;
            }
            // Is this the right side of `const … = evuios…;`?
            let ends = !(r.is(i, ".") || r.is(i, "?.") || r.is(i, "["));
            if ends && start >= 3 && r.is(start - 1, "=") {
                let decl = |k: usize| matches!(r.name(k), Some("const" | "let" | "var"));
                if let Some(v) = r.name(start - 2).filter(|_| decl(start - 3)) {
                    also.insert(v, path.clone());
                } else if r.is(start - 2, "}")
                    && let Some(open) = (0..start - 2).rev().take(80).find(|k| r.is(*k, "{")).filter(|k| *k > 0 && decl(*k - 1))
                {
                    let mut k = open + 1;
                    while k < start - 2 {
                        if let Some(from) = r.name(k) {
                            let to = if r.is(k + 1, ":") { r.name(k + 2) } else { Some(from) };
                            let full = if path.is_empty() { from.to_owned() } else { format!("{path}.{from}") };
                            if !ALL.contains_key(&full) && !is_group(&full) {
                                odd.push((r.t[k].0, full, String::new()));
                            } else if let Some(to) = to {
                                also.insert(to, full);
                            }
                        }
                        let end = r.skip_to(k, &[","]);
                        k = end.max(k) + 1;
                    }
                }
            }
        }
        for (at, path, hint) in odd {
            if !asked.contains(&path) {
                self.say(at, format!("没有 evuios.{path}{hint}"));
            }
        }
    }
}

fn place(src: &str, at: usize) -> String {
    let before = &src[..at];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    format!("{line}:{column}")
}

/// What the pages of an app ask for that cannot work. `file` of each finding is `path:line:column`.
pub fn look(p: &Package) -> Vec<Finding> {
    let mut l = Look { m: &p.manifest, caps: BTreeSet::new(), used: BTreeSet::new(), guesswork: false, out: Vec::new() };
    let mut all = Vec::new();
    let hint = |file: String, message: String| Finding { level: FindingLevel::Hint, rule: "code".into(), file, message };
    for path in p.files.iter().map(|f| f.path.as_str()).filter(|p| p.starts_with("http/")) {
        let html = path.ends_with(".html") || path.ends_with(".htm");
        if !html && !path.ends_with(".js") && !path.ends_with(".mjs") {
            continue;
        }
        let Some(body) = p.read(path, MAX_FILE) else { continue };
        let text = String::from_utf8_lossy(&body);
        let src = if html { scripts_of(&text) } else { text.into_owned() };
        l.file(&src);
        l.out.sort();
        l.out.dedup();
        all.extend(l.out.drain(..).map(|(at, m)| hint(format!("{path}:{}", place(&src, at)), m)));
    }
    let m = &p.manifest;
    // With other parts, or a call nobody can read, it may well be used.
    if m.ui.is_some() && m.plugin.is_none() && m.native.is_none() && m.automations.is_empty() && !l.guesswork {
        // No page has to say so for these two to need it.
        let is_elsewhere = |c: &Cap| *c == Cap::Network || *c == Cap::Root && (m.module.is_some() || m.cleanup.is_some());
        for c in m.caps().into_iter().filter(|c| !l.used.contains(c) && !is_elsewhere(c)) {
            all.push(hint("evpkg.json".into(), format!("声明了权限 {}（{}），但代码里没有找到用它的地方。用不到就去掉，车主更愿意安装", c.wire(), c.title_zh())));
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn told(m: &Value, files: &[(&str, &str)]) -> Vec<String> {
        let mut manifest = json!({"schema": "evuios-evpkg/v2", "app_id": "community.demo", "version": "1.0.0", "name": "演示", "platform": {"api": 1}, "ui": {"driving": "park_only"}});
        manifest.as_object_mut().unwrap().extend(m.as_object().unwrap().clone());
        let own = [("evpkg.json".to_owned(), manifest.to_string().into_bytes())];
        let all: Vec<_> = own.into_iter().chain(files.iter().map(|(p, b)| ((*p).to_owned(), b.as_bytes().to_vec()))).collect();
        let packed = crate::pack(&all).unwrap();
        let p = crate::inspect(packed.as_slice(), &std::env::temp_dir().join("evuios-scanner"), Default::default(), &mut |_| Ok(())).unwrap();
        look(&p).into_iter().map(|f| format!("{} {}", f.file, f.message)).collect()
    }

    fn js(code: &str) -> Vec<String> {
        let caps: Vec<Value> = Cap::ALL.iter().map(|c| json!({"cap": c, "reason": "x"})).collect();
        let m = json!({"permissions": {"required": caps}, "devices": [{"id": "lamp", "title": "灯"}], "plugin": {"module": "p.wasm"},
            "provides": {"signals": [{"id": "front_left", "title": "左前", "type": "text"}]}});
        told(&m, &[("http/a.js", code)]).into_iter().map(|s| s.trim_start_matches("http/a.js:").to_owned()).collect()
    }

    #[test]
    fn the_list_of_functions_is_complete_and_readable() {
        for (path, e) in ALL.iter() {
            for c in &e.calls {
                assert!(method(c).is_some(), "{path} uses {c}");
            }
            for n in &e.events {
                assert!(EVENTS.iter().any(|e| e.name == *n), "{path} hears {n}");
            }
        }
        let e = &ALL["vehicle.command"];
        assert_eq!(e.calls, ["vehicle.body.command"]);
        assert!(matches!(shape::parse(&e.args.as_ref().unwrap()[0].ts), Some(Shape::Word(w)) if w.len() > 5));
        assert!(ALL["net.fetch"].calls == ["net.fetch"] && ALL["devices.connect"].calls == ["devices.fetch"] && ALL["camera.attach"].calls == ["camera.live.open"]);
        // Every method of a page can be reached somehow; the rest goes through `evuios.call`.
        assert!(ALL.len() > 50);
    }

    #[test]
    fn mistakes_are_found_where_they_are() {
        for (code, want) in [
            ("evuios.vehicle.getState()", "1:1 没有 evuios.vehicle.getState，是不是 state？"),
            ("\n  await evuios.vehcle.state();", "2:9 没有 evuios.vehcle，是不是 vehicle？"),
            ("evuios.vehicle.command('open_trunk')", "1:1 evuios.vehicle.command：action 不认识 'open_trunk'，是不是 open_frunk 或 open_rear_trunk？"),
            ("window.evuios.storage.set('a')", "1:8 evuios.storage.set：缺少第 2 个参数 value"),
            ("evuios.fetch('https://a.com')", "1:1 没有 evuios.fetch，是不是 devices.fetch 或 net.fetch？"),
            ("evuios.notify(`x`, 'error')", "1:1 evuios.notify：level 不认识 'error'，可以是 'info'、'warning'"),
            ("evuios.share.ask({ types: 'evuios/place', title: `a${b}` })", "1:1 evuios.share.ask：what.types 应为数组"),
            ("evuios.app.id()", "1:1 evuios.app.id 不是函数，直接读取即可"),
            ("evuios.vehicle()", "1:1 evuios.vehicle 不是函数"),
            ("evuios.on('vehicle.changed', f)", "1:1 没有事件 vehicle.changed，是不是 vehicle.state.changed？"),
            ("evuios.call('storage.sett', {})", "1:1 没有接口 storage.sett，是不是 storage.set？"),
            ("evuios.call('storage.set', { key: 'a', ['b']: 1, val: 2 })", "1:1 storage.set：没有 val，是不是 value？"),
            ("evuios.call('timer.set', { id: 'a', after_s: 60 })", "1:1 timer.set 只能在插件里用，页面请用 SDK 里对应的功能"),
            ("evuios.devices.fetch('lampe', '/')", "1:1 evpkg.json 的 devices 里没有 'lampe'，是不是 lamp？"),
            ("evuios.signals.publish({ frontLeft: 1 })", "1:1 evpkg.json 的 provides.signals 里没有 'frontLeft'，是不是 front_left？"),
            ("const { storage: s, foo } = evuios;\ns.gett('a')", "1:21 没有 evuios.foo|2:1 没有 evuios.storage.gett，是不是 get？"),
            ("const car = evuios.vehicle\ncar.locaton()", "2:1 没有 evuios.vehicle.locaton，是不是 location？"),
            ("x = `${evuios.exitt()} ${1}`; evuios.exitt()", "1:8 没有 evuios.exitt，是不是 exit？|1:31 没有 evuios.exitt，是不是 exit？"),
        ] {
            assert_eq!(js(code).join("|"), want, "{code}");
        }
    }

    #[test]
    fn what_is_right_or_cannot_be_known_is_not_mentioned() {
        for code in [
            "evuios.vehicle.state().then((s) => s.soc.value)",
            "// evuios.nope()\n/* evuios.nope() */ 'evuios.nope()'; \"it's evuios.nope()\"; /evuios.nope()'/.test(x)",
            "a = b / 2; c = '/'; evuios.exit() / 3",
            "if (evuios.weather) evuios.weather.today()",
            "evuios.weather?.today()",
            "my.evuios.nope(); x = { evuios: 1, y: evuios }",
            "function f(evuios) {} const evuios = { nope() {} }; evuios.nope()",
            "evuios.storage.set(...pair)",
            "evuios.call(name, args); evuios.call('storage.set', { ...rest }); evuios.call('storage.set', all)",
            "evuios.vehicle.command(on ? 'x' : 'y'); evuios.vehicle.command('open_' + what)",
            "evuios.notify('a', undefined, 'b')",
            "evuios.permissions.request('vin', true)",
            "evuios.net.fetch(url, { method: 'POST', body: JSON.stringify({ a: [1, { b: 2 }] }) })",
            "for (const t of evuios.app.id.split('.')) evuios.screen.full && t",
            "evuios.share.request().then((r) => r?.answer({ type: 'a' }))",
            "evuios[name](); evuios.plugin.send({ a: 1 })",
            "const evuios = window.evuios; evuios.exit()",
            "x = '\\u4f60\\x41\\\n'; y = `a\\`${`b${1}`}`; evuios.exit()",
        ] {
            assert_eq!(js(code), [""; 0], "{code}");
        }
    }

    #[test]
    fn the_manifest_and_the_code_say_the_same() {
        let has = |caps: &[&str]| json!({"permissions": {"required": caps.iter().map(|c| json!({"cap": c, "reason": "x"})).collect::<Vec<_>>()}});
        let code = "evuios.vehicle.onChange(f); evuios.vehicle.state();\nevuios.vehicle.command('open_rear_trunk')";
        let t = told(&has(&[]), &[("http/a.js", code)]);
        assert!(t.len() == 2 && t[0].starts_with("http/a.js:1:1 evuios.vehicle.onChange 需要权限 vehicle.state") && t[1].starts_with("http/a.js:2:1 "), "{t:?}");
        assert!(told(&has(&["vehicle.state"]), &[("http/a.js", "button.onclick = evuios.vehicle.state")]).is_empty());
        let unused = told(&has(&["location", "network"]), &[("http/a.js", "1")]);
        assert!(unused.len() == 1 && unused[0].contains("声明了权限 location"), "{unused:?}");
        // What changes the car needs every right, and its page need not say a word about it.
        let mut m = has(&["root"]);
        let files = [("http/a.js", "evuios.exit()"), ("m/start", "#!/bin/sh"), ("m/files/usr/a", "")];
        assert!(told(&m, &files)[0].contains("声明了权限 root"));
        m["module"] = json!({"files": "m/files", "start": "m/start"});
        assert_eq!(told(&m, &files), [""; 0]);
        let control = [("http/a.js", "evuios.module.control('restart')"), files[1], files[2]];
        assert_eq!(told(&m, &control), [""; 0]);
        m.as_object_mut().unwrap().remove("module");
        assert!(told(&m, &control)[0].contains("需要清单里的 module"));
        for unclear in ["evuios.call(what)", "evuios.call('automation.put', { rule })"] {
            assert!(told(&has(&["location"]), &[("http/a.js", unclear)]).is_empty(), "{unclear}");
        }
        assert!(told(&has(&["media_keys"]), &[("http/a.js", "navigator.mediaSession.setActionHandler('nexttrack', f)")]).is_empty());
        assert!(told(&has(&[]), &[("http/a.js", "evuios.plugin.send(1)")])[0].contains("但这个应用都没有"));
        let program = json!({"native": {"service": "service/run"}});
        assert!(told(&program, &[("http/a.js", "evuios.plugin.send(1)")]).is_empty());
    }

    #[test]
    fn where_a_request_goes_decides_what_it_needs() {
        let told = |caps: &[&str], code: &str| {
            let caps: Vec<Value> = caps.iter().map(|c| json!({"cap": c, "reason": "x"})).collect();
            told(&json!({"permissions": {"required": caps}}), &[("http/a.js", code)]).join("|")
        };
        let near = "evuios.net.fetch('http://192.168.1.20:5000/api')";
        assert!(told(&["network"], near).contains("需要权限 network.local（"));
        assert_eq!(told(&["network.local"], near), "");
        assert_eq!(told(&["network.local"], "evuios.call('net.fetch', { url: 'http://nas.local/' })"), "");
        assert!(told(&["network.local"], "evuios.net.connect('wss://a.example.com/')").contains("需要权限 network（"));
        for lost in ["evuios.net.fetch('/api')", "evuios.net.fetch('http://127.0.0.1:8080/')", "evuios.net.fetch('http://192.168.90.100/')"] {
            assert!(told(&["network", "network.local"], lost).contains("要写完整的网址"), "{lost}");
        }
        // The program of another app.
        let app = "evuios.net.fetch('http://community.whisper.evuios/v1/x')";
        assert!(told(&["network"], app).contains("需要权限 actions（"));
        assert_eq!(told(&["actions"], app), "");
        for lost in ["evuios.net.fetch('https://community.whisper.evuios/')", "evuios.net.connect('ws://community.whisper.evuios:8080/')"] {
            assert!(told(&["actions"], lost).contains("也不写端口"), "{lost}");
        }
        // Not to be seen from here: whatever was declared is taken to be for this.
        for caps in [&["network"][..], &["network.local"], &["network", "network.local"]] {
            assert_eq!(told(caps, "evuios.net.fetch(url)"), "", "{caps:?}");
        }
        assert!(told(&[], "evuios.net.fetch(url)").contains("需要权限 network（"));
        assert_eq!(told(&["network", "network.local"], "evuios.openExternal(url)"), "");
        assert!(told(&["network.local"], "1").contains("声明了权限 network.local"));
    }

    #[test]
    fn scripts_inside_a_page_are_read_and_the_rest_is_not() {
        let html = "<p>evuios.nope() isn't</p>\n<script>\n  evuios.nope()\n</script><script type='application/json'>evuios.nope()</script>\n<SCRIPT type=\"module\">evuios.exitt()</SCRIPT><script src=\"a.js\"></script>";
        assert_eq!(told(&json!({}), &[("http/index.html", html)]), ["http/index.html:3:3 没有 evuios.nope", "http/index.html:5:23 没有 evuios.exitt，是不是 exit？"]);
    }

    /// A loop that never ends also eats all memory of the computer, so it is stopped from outside.
    fn within<T: Send + 'static>(seconds: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, wait) = std::sync::mpsc::channel();
        let work = std::thread::spawn(move || {
            let r = f();
            let _ = done.send(());
            r
        });
        if wait.recv_timeout(std::time::Duration::from_secs(seconds)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            eprintln!("not finished after {seconds} s, giving up before the memory runs out");
            std::process::abort();
        }
        work.join().unwrap()
    }

    #[test]
    fn brackets_that_do_not_match_come_to_an_end() {
        within(5, || {
            for open in ["", "[", "{", "{ a: ", "[1, ", "{ a: 1, ", "[{ b: [", "`${"] {
                for close in ["", ")", "]", "}", ",", ",)", ",]", ",}", "}`", ")]}", "]})"] {
                    for call in ["evuios.call(", "evuios.storage.set(", "evuios.signals.publish("] {
                        js(&format!("{call}{open}{close}"));
                        js(&format!("{call}'a', {open}{close}; evuios.exit()"));
                    }
                }
            }
            assert_eq!(js("evuios.storage.set('a'"), [""; 0]);
            assert_eq!(js("evuios.storage.set('a']; evuios.exitt()"), ["1:26 没有 evuios.exitt，是不是 exit？"]);
        });
    }

    #[test]
    fn no_text_makes_it_stumble() {
        within(30, stumble);
    }

    fn stumble() {
        let good = "const a = `x${evuios.storage.get({ a: [1, 'b', /[/]\\//g] })}`; evuios.call('a', { \"b\": -1, c() {}, ...d }); // 你好\n<script>evuios.on('x')";
        let chars: Vec<char> = good.chars().collect();
        for from in 0..chars.len() {
            for to in from..chars.len().min(from + 40) {
                let part: String = chars[from..to].iter().collect();
                js(&part);
                scripts_of(&part);
            }
            js(&chars[from..].iter().collect::<String>());
            js(&chars[..from].iter().collect::<String>());
        }
        let deep = "evuios.call(".repeat(2000) + &"[{a:".repeat(2000);
        js(&deep);
        js(&"`${".repeat(3000));
    }
}
