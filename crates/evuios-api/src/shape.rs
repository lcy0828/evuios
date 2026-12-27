//! What a value has to look like, read from the same text that becomes the TypeScript types and the
//! documentation. The car uses it to say what is wrong with a call, `evpkg check` to say it earlier.

use std::collections::HashMap;
use std::sync::LazyLock;

use evpkg_spec::{Cap, VehicleCategory};
use evpkg_spec::automation::Automation;
use evpkg_spec::slots::has_slots;
use serde_json::Value;

use crate::{BODY_ACTIONS, METHODS, method};

const CAMERAS: &[&str] = &["front", "back", "left_repeater", "right_repeater", "left_pillar", "right_pillar"];

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Any,
    Text,
    Number,
    Bool,
    Null,
    /// One of these words.
    Word(Vec<String>),
    List(Box<Shape>),
    /// Any names, all with this kind of value.
    Map(Box<Shape>),
    Fields(Vec<Field>),
    Either(Vec<Shape>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub optional: bool,
    pub shape: Shape,
}

/// A value, as far as it is known. Reading a program shows only some of it.
#[derive(Clone, Debug, PartialEq)]
pub enum Known {
    Unknown,
    Null,
    Bool,
    Number,
    Text(String),
    List(Vec<Known>),
    /// `open`: there may be more than these.
    Fields { given: Vec<(String, Known)>, open: bool },
}

impl From<&Value> for Known {
    fn from(v: &Value) -> Self {
        match v {
            Value::Null => Known::Null,
            Value::Bool(_) => Known::Bool,
            Value::Number(_) => Known::Number,
            Value::String(s) => Known::Text(s.clone()),
            Value::Array(a) => Known::List(a.iter().map(Known::from).collect()),
            Value::Object(o) => Known::Fields { given: o.iter().map(|(k, v)| (k.clone(), v.into())).collect(), open: false },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Cannot work.
    Missing,
    WrongType,
    /// Ignored, or something a newer EvuiOS knows.
    UnknownName,
    UnknownWord,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub kind: Kind,
    pub text: String,
}

impl Problem {
    pub fn is_fatal(&self) -> bool {
        matches!(self.kind, Kind::Missing | Kind::WrongType)
    }
}

// ---------------------------------------------------------------- reading the text

struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    fn eat(&mut self, what: &str) -> bool {
        self.rest = self.rest.trim_start();
        let r = self.rest.strip_prefix(what);
        self.rest = r.unwrap_or(self.rest);
        r.is_some()
    }

    fn word(&mut self) -> &'a str {
        self.rest = self.rest.trim_start();
        let end = self.rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')).unwrap_or(self.rest.len());
        let (w, rest) = self.rest.split_at(end);
        self.rest = rest;
        w
    }

    fn quoted(&mut self) -> Option<&'a str> {
        self.rest = self.rest.trim_start();
        let q = self.rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        let (w, rest) = self.rest[1..].split_once(q)?;
        self.rest = rest;
        Some(w)
    }

    fn shape(&mut self) -> Option<Shape> {
        self.eat("|");
        let mut all = vec![self.single()?];
        while self.eat("|") {
            all.push(self.single()?);
        }
        let mut words = Vec::new();
        let mut out = Vec::new();
        for s in all {
            match s {
                Shape::Any => return Some(Shape::Any),
                Shape::Word(w) => words.extend(w),
                s => out.push(s),
            }
        }
        if !words.is_empty() {
            out.insert(0, Shape::Word(words));
        }
        Some(if out.len() == 1 { out.remove(0) } else { Shape::Either(out) })
    }

    fn single(&mut self) -> Option<Shape> {
        let mut s = if self.eat("{") {
            self.fields()?
        } else if self.eat("(") {
            let s = self.shape()?;
            self.eat(")").then_some(s)?
        } else if let Some(w) = self.quoted() {
            Shape::Word(vec![w.to_owned()])
        } else {
            let w = self.word();
            let mut of = Vec::new();
            if self.eat("<") {
                loop {
                    of.push(self.shape()?);
                    if !self.eat(",") {
                        break;
                    }
                }
                self.eat(">").then_some(())?;
            }
            let words = |all: &mut dyn Iterator<Item = &str>| Shape::Word(all.map(str::to_owned).collect());
            match (w, of.pop()) {
                ("", _) => return None,
                ("string", _) => Shape::Text,
                ("number", _) => Shape::Number,
                ("boolean" | "true" | "false", _) => Shape::Bool,
                ("null" | "undefined", _) => Shape::Null,
                ("Cap", _) => words(&mut Cap::ALL.iter().map(|c| c.wire())),
                ("BodyAction", _) => words(&mut BODY_ACTIONS.iter().map(|a| a.name)),
                ("VehicleCategory", _) => words(&mut VehicleCategory::ALL.iter().map(|c| c.wire())),
                ("Camera", _) => words(&mut CAMERAS.iter().copied()),
                ("Record", Some(v)) => Shape::Map(Box::new(v)),
                ("Array", Some(v)) => Shape::List(Box::new(v)),
                // Json, and types whose content is looked at elsewhere.
                _ => Shape::Any,
            }
        };
        while self.eat("[]") {
            s = Shape::List(Box::new(s));
        }
        Some(s)
    }

    fn fields(&mut self) -> Option<Shape> {
        let mut all = Vec::new();
        while !self.eat("}") {
            let name = self.quoted().unwrap_or_else(|| self.word()).to_owned();
            let optional = self.eat("?");
            if name.is_empty() || !self.eat(":") {
                return None;
            }
            all.push(Field { name, optional, shape: self.shape()? });
            let _ = self.eat(";") || self.eat(",");
        }
        Some(Shape::Fields(all))
    }
}

/// `None` for what is not one of the simple types used here, such as a function.
pub fn parse(ts: &str) -> Option<Shape> {
    let mut r = Reader { rest: ts };
    r.shape().filter(|_| r.rest.trim().is_empty())
}

/// What a method wants to be given.
pub fn params(name: &str) -> &'static Shape {
    static ALL: LazyLock<HashMap<&'static str, Shape>> = LazyLock::new(|| METHODS.iter().map(|m| (m.name, parse(m.params_ts).unwrap_or(Shape::Any))).collect());
    ALL.get(name).unwrap_or(&Shape::Any)
}

// ---------------------------------------------------------------- comparing

impl Shape {
    fn name_zh(&self) -> String {
        match self {
            Shape::Any => "任意内容".into(),
            Shape::Text => "文字".into(),
            Shape::Number => "数字".into(),
            Shape::Bool => "true 或 false".into(),
            Shape::Null => "null".into(),
            Shape::Word(w) if w.len() <= 8 => w.iter().map(|w| format!("'{w}'")).collect::<Vec<_>>().join("、"),
            Shape::Word(_) => "规定的词".into(),
            Shape::List(_) => "数组".into(),
            Shape::Map(_) | Shape::Fields(_) => "对象".into(),
            Shape::Either(a) => a.iter().map(Shape::name_zh).collect::<Vec<_>>().join("或"),
        }
    }

    /// `at`: how the value is called when talking about it.
    pub fn problems(&self, v: &Known, at: &str) -> Vec<Problem> {
        let mut out = Vec::new();
        self.compare(v, at, &mut out);
        out
    }

    fn compare(&self, v: &Known, at: &str, out: &mut Vec<Problem>) {
        let mut say = |kind, text| out.push(Problem { kind, text });
        match (self, v) {
            (Shape::Any, _) | (_, Known::Unknown) => {}
            (Shape::Text, Known::Text(_)) | (Shape::Number, Known::Number) | (Shape::Bool, Known::Bool) | (Shape::Null, Known::Null) => {}
            (Shape::Word(all), Known::Text(t)) => {
                if !all.contains(t) {
                    let near = nearest(t, all.iter().map(String::as_str));
                    let hint = if near.is_empty() && all.len() <= 8 { format!("，可以是 {}", self.name_zh()) } else { did_you_mean(&near) };
                    say(Kind::UnknownWord, format!("{at} 不认识 '{}'{hint}", t.chars().take(40).collect::<String>()));
                }
            }
            (Shape::List(of), Known::List(all)) => {
                for (i, v) in all.iter().enumerate() {
                    of.compare(v, &format!("{at}[{i}]"), out);
                }
            }
            (Shape::Map(of), Known::Fields { given, .. }) => {
                for (k, v) in given {
                    of.compare(v, &format!("{at}.{k}"), out);
                }
            }
            (Shape::Fields(want), Known::Fields { given, open }) => {
                let within = |k: &str| if at.is_empty() { k.to_owned() } else { format!("{at}.{k}") };
                let mut missing = Vec::new();
                for f in want {
                    match given.iter().find(|(k, _)| *k == f.name) {
                        None | Some((_, Known::Null)) if f.optional => {}
                        None if *open => {}
                        None => missing.push(f.name.as_str()),
                        Some((_, v)) => f.shape.compare(v, &within(&f.name), out),
                    }
                }
                for (k, _) in given.iter().filter(|(k, _)| want.iter().all(|f| f.name != *k)) {
                    // A misspelt name explains the missing one.
                    let near = nearest(k, want.iter().map(|f| f.name.as_str()));
                    let hint = did_you_mean(&near);
                    let before = missing.len();
                    missing.retain(|m| !near.contains(m));
                    let kind = if missing.len() < before { Kind::Missing } else { Kind::UnknownName };
                    out.push(Problem { kind, text: format!("没有 {}{hint}", within(k)) });
                }
                out.extend(missing.into_iter().map(|m| Problem { kind: Kind::Missing, text: format!("缺少 {}", within(m)) }));
            }
            (Shape::Either(ways), v) => {
                let tried: Vec<Vec<Problem>> = ways.iter().map(|w| w.problems(v, at)).collect();
                if tried.iter().any(Vec::is_empty) {
                    return;
                }
                // The one of the right type that is nearest to it knows best what is wrong inside.
                match tried.into_iter().filter(|p| p.iter().all(|p| p.kind != Kind::WrongType)).min_by_key(Vec::len) {
                    Some(p) => out.extend(p),
                    None => say(Kind::WrongType, format!("{at} 应为{}", self.name_zh())),
                }
            }
            _ => say(Kind::WrongType, format!("{} 应为{}", if at.is_empty() { "参数" } else { at }, self.name_zh())),
        }
    }
}

fn words(s: &str) -> Vec<String> {
    let mut all = vec![String::new()];
    for c in s.chars() {
        if !c.is_alphanumeric() || c.is_uppercase() {
            all.push(String::new());
        }
        if c.is_alphanumeric() {
            all.last_mut().expect("never empty").extend(c.to_lowercase());
        }
    }
    all.retain(|w| !w.is_empty());
    all
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut before = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let here = row[j + 1];
            row[j + 1] = (before + usize::from(x != *y)).min(here + 1).min(row[j] + 1);
            before = here;
        }
    }
    row[b.len()]
}

/// What somebody probably meant: the name that is spelt most alike, and the one made of the same words.
pub fn nearest<'a>(given: &str, all: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    if given.len() > 80 {
        return Vec::new();
    }
    let flat = |s: &str| words(s).concat();
    let (mine, mine_flat) = (words(given), flat(given));
    type Best<'a> = Option<(usize, &'a str)>;
    let (mut alike, mut part): (Best<'a>, Best<'a>) = (None, None);
    for o in all {
        let (theirs, f) = (words(o), flat(o));
        let d = distance(&mine_flat, &f);
        let inside = |a: &[String], b: &[String]| !a.is_empty() && a.iter().all(|w| b.contains(w));
        if d <= 1 + mine_flat.len().max(f.len()) / 5 && d < f.len().min(mine_flat.len()) && alike.is_none_or(|(b, _)| d < b) {
            alike = Some((d, o));
        }
        // "open_trunk" for "open_rear_trunk", "getState" for "state".
        if (inside(&mine, &theirs) || inside(&theirs, &mine)) && part.is_none_or(|(b, _)| d < b) {
            part = Some((d, o));
        }
    }
    let sure = alike.is_some_and(|(d, _)| d == 0);
    let mut out: Vec<&str> = alike.into_iter().chain(part.filter(|_| !sure)).map(|(_, o)| o).collect();
    out.dedup();
    out
}

/// "，是不是 a 或 b？", or nothing.
pub fn did_you_mean(near: &[&str]) -> String {
    if near.is_empty() { String::new() } else { format!("，是不是 {}？", near.join(" 或 ")) }
}

/// What is wrong with a call. `given`: nothing at all counts as `{}`.
pub fn call_problems(name: &str, given: &Known) -> Vec<Problem> {
    let none = Known::Fields { given: Vec::new(), open: false };
    params(name).problems(if *given == Known::Null { &none } else { given }, "")
}

/// An unknown method, with what was probably meant.
pub fn no_such_method(name: &str) -> String {
    let near = did_you_mean(&nearest(name, METHODS.iter().map(|m| m.name)));
    format!("没有接口 {}{near}", name.chars().take(80).collect::<String>())
}

/// A text with gaps can become anything.
fn with_gaps(v: &Value) -> Known {
    match v {
        Value::String(s) if has_slots(s) => Known::Unknown,
        Value::Array(a) => Known::List(a.iter().map(with_gaps).collect()),
        Value::Object(o) => Known::Fields { given: o.iter().map(|(k, v)| (k.clone(), with_gaps(v))).collect(), open: false },
        v => v.into(),
    }
}

/// What would go wrong each time a rule fires.
pub fn rule_problems(r: &Automation) -> Vec<Problem> {
    let known = r.calls().filter(|(call, _)| method(call).is_some());
    known.flat_map(|(call, p)| call_problems(call, &with_gaps(p)).into_iter().map(move |p| Problem { text: format!("自动化“{}”的 {call}：{}", r.id, p.text), ..p })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(name: &str, v: Value) -> Vec<String> {
        call_problems(name, &Known::from(&v)).into_iter().map(|p| format!("{}{}", if p.is_fatal() { "✗" } else { "" }, p.text)).collect()
    }

    #[test]
    fn every_method_can_be_read() {
        for m in METHODS {
            assert!(matches!(parse(m.params_ts), Some(Shape::Fields(_))), "{}: {}", m.name, m.params_ts);
        }
        assert_eq!(parse("'a' | 'b' | null | string[]"), Some(Shape::Either(vec![Shape::Word(vec!["a".into(), "b".into()]), Shape::Null, Shape::List(Box::new(Shape::Text))])));
        assert_eq!(parse("(s: VehicleState) => void"), None);
        assert_eq!(parse("{ a: string"), None);
        assert_eq!(parse("Json | undefined"), Some(Shape::Any));
    }

    #[test]
    fn mistakes_are_named_with_what_was_meant() {
        for (name, v, want) in [
            ("storage.set", json!({"key": "a", "value": null}), vec![]),
            ("storage.set", json!({"key": "a", "val": 1}), vec!["✗没有 val，是不是 value？"]),
            ("storage.set", json!({"key": 1, "value": 1}), vec!["✗key 应为文字"]),
            ("storage.set", json!(null), vec!["✗缺少 key", "✗缺少 value"]),
            ("storage.get", json!("a"), vec!["✗参数 应为对象"]),
            ("vehicle.body.command", json!({"action": "open_trunk"}), vec!["action 不认识 'open_trunk'，是不是 open_frunk 或 open_rear_trunk？"]),
            ("notify.show", json!({"text": "a", "level": "error"}), vec!["level 不认识 'error'，可以是 'info'、'warning'"]),
            ("notify.show", json!({"text": "a", "level": null, "id": null}), vec![]),
            ("notify.show", json!({"text": "a", "colour": "red"}), vec!["没有 colour"]),
            ("share.ask", json!({"types": ["a", 2], "title": "x"}), vec!["✗types[1] 应为文字"]),
            ("net.fetch", json!({"url": "x", "headers": {"A": 1}}), vec!["✗headers.A 应为文字"]),
            ("net.fetch", json!({"url": "x", "body_parts": [{"text": "a"}, {"file": "b", "offset": 1}, {"clip": "c"}], "save_as": "d"}), vec![]),
            ("net.fetch", json!({"url": "x", "body_parts": [{"files": "a", "offset": 1}]}), vec!["✗没有 body_parts[0].files，是不是 file？"]),
            ("signals.publish", json!({"values": {"a": 1}, "ttl": 5}), vec!["没有 ttl，是不是 ttl_s？"]),
            ("timer.set", json!({"id": "a", "every_s": "60"}), vec!["✗every_s 应为数字"]),
        ] {
            assert_eq!(said(name, v.clone()), want, "{name} {v}");
        }
        assert_eq!(no_such_method("vehicle.getState"), "没有接口 vehicle.getState，是不是 vehicle.state.get？");
        assert_eq!(no_such_method("storage.sett"), "没有接口 storage.sett，是不是 storage.set？");
        assert_eq!(no_such_method("weather.today"), "没有接口 weather.today");
        assert_eq!(nearest("vehicle.locaton.get", METHODS.iter().map(|m| m.name)), ["vehicle.location.get"]);
        for far in ["", "x", "id", "frobnicate"] {
            assert_eq!(nearest(far, ["key", "value", "text"].into_iter()), [""; 0], "{far}");
        }
    }

    #[test]
    fn a_rule_is_looked_at_before_it_fires() {
        let r = |call: &str, p: Value| serde_json::from_value(json!({"id": "a", "title": "t", "on": {"daily": "07:30"}, "do": [{"call": call, "params": p}]})).unwrap();
        assert!(rule_problems(&r("notify.show", json!({"text": "x"}))).is_empty());
        let p = rule_problems(&r("notify.show", json!({"txt": "x"})));
        assert!(p.len() == 1 && p[0].is_fatal() && p[0].text.contains("是不是 text"), "{p:?}");
        // What goes into the gap is only known then. The rest is looked at all the same.
        assert!(rule_problems(&r("power.keep_awake", json!({"minutes": "{{setting.minutes}}"}))).is_empty());
        let p = rule_problems(&r("net.fetch", json!({"url": "{{setting.url}}", "body": 1})));
        assert!(p.len() == 1 && p[0].text.contains("body 应为文字"), "{p:?}");
    }

    #[test]
    fn what_is_not_known_is_not_judged() {
        let open = Known::Fields { given: vec![("key".into(), Known::Unknown)], open: true };
        assert!(call_problems("storage.set", &open).is_empty());
        assert!(call_problems("storage.set", &Known::Unknown).is_empty());
    }
}
