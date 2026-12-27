//! `{{vehicle.soc}}` in the parameters of a rule: a gap that is filled when the rule runs.
//!
//! What goes in is never read again. Whoever answers a request of a rule can put anything into the
//! answer, but no gap of their own.

use serde_json::Value;

use crate::automation::is_signal;
use crate::provide::plain;

/// Whoever reads JSON gives up somewhere above that.
const MAX_DEPTH: usize = 100;
/// Not a name for a step, because they already mean something.
const TAKEN: &[&str] = &["vehicle", "place", "setting", "trigger", "now"];

/// Where a value comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source<'a> {
    /// The car's, a place, or what an app provides. Named like in a condition.
    Signal(&'a str),
    /// One of the app's own settings.
    Setting(&'a str),
    /// What came with whatever has started the rule.
    Trigger,
    /// The result of a step before this one, by the name it got there.
    Step(&'a str),
    Now,
    /// Only what is written after the bar. The way to write two braces.
    Nothing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot<'a> {
    pub source: Source<'a>,
    /// The way from there to the one thing that is meant: names, and numbers in a list.
    pub path: Vec<&'a str>,
    /// What to take instead when there is nothing.
    pub or: Option<&'a str>,
    /// As it is written.
    name: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    Text(&'a str),
    Slot(Slot<'a>),
}

fn braces(name: &str) -> String {
    format!("{{{{{}}}}}", name.escape_debug())
}

/// What a step may be called.
pub fn is_step_name(s: &str) -> bool {
    let plain = s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && s.starts_with(|c: char| c.is_ascii_alphabetic());
    plain && s.len() <= 32 && !TAKEN.contains(&s)
}

impl<'a> Slot<'a> {
    fn read(text: &'a str) -> Result<Self, String> {
        let (name, or) = text.split_once('|').map_or((text, None), |(n, o)| (n, Some(o)));
        let name = name.trim();
        // The name of an app has dots of its own.
        let app = name.find('/').map_or(0, |i| i + 1);
        let (head, rest) = name.split_at(name[app..].find(['.', '[']).map_or(name.len(), |i| app + i));
        let mut path: Vec<&str> = rest.split(['.', '[', ']']).filter(|p| !p.is_empty()).collect();
        let source = match head {
            "" => Source::Nothing,
            "vehicle" | "place" => {
                path.clear();
                Source::Signal(name)
            }
            "setting" => {
                path.clear();
                Source::Setting(rest.strip_prefix('.').unwrap_or_default())
            }
            "trigger" => Source::Trigger,
            "now" => Source::Now,
            _ if app > 0 => Source::Signal(head),
            _ => Source::Step(head),
        };
        let fine = match source {
            Source::Signal(s) => is_signal(s),
            Source::Setting(k) => !k.is_empty(),
            Source::Step(s) => is_step_name(s),
            Source::Now => matches!(path[..], [] | ["date" | "time" | "unix"]),
            Source::Trigger => true,
            Source::Nothing => or.is_some(),
        };
        if fine { Ok(Self { source, path, or, name }) } else { Err(format!("不认识 {}", braces(text))) }
    }
}

/// A text, with its gaps apart.
pub fn pieces(s: &str) -> Result<Vec<Piece<'_>>, String> {
    let (mut out, mut rest) = (Vec::new(), s);
    while let Some((before, after)) = rest.split_once("{{") {
        let (slot, after) = after.split_once("}}").ok_or("{{ 后面没有 }}。要原样写出两个花括号，写成 {{|{{}}")?;
        out.extend((!before.is_empty()).then_some(Piece::Text(before)));
        out.push(Piece::Slot(Slot::read(slot)?));
        rest = after;
    }
    out.extend((!rest.is_empty()).then_some(Piece::Text(rest)));
    Ok(out)
}

pub fn has_slots(s: &str) -> bool {
    s.contains("{{")
}

/// Every gap there is in a value.
pub fn slots(v: &Value) -> Result<Vec<Slot<'_>>, String> {
    fn within<'a>(v: &'a Value, out: &mut Vec<Slot<'a>>) -> Result<(), String> {
        match v {
            Value::String(s) => out.extend(pieces(s)?.into_iter().filter_map(|p| if let Piece::Slot(s) = p { Some(s) } else { None })),
            Value::Array(a) => a.iter().try_for_each(|v| within(v, out))?,
            Value::Object(o) => {
                for (k, v) in o {
                    if has_slots(k) {
                        return Err(format!("{} 是名字，只能在值里用占位符", k.escape_debug()));
                    }
                    within(v, out)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut out = Vec::new();
    within(v, &mut out).map(|()| out)
}

/// The one thing inside a value that a path leads to.
pub fn inside<'v>(v: &'v Value, path: &[&str]) -> Option<&'v Value> {
    path.iter().try_fold(v, |v, p| match v {
        Value::Object(o) => o.get(*p),
        Value::Array(a) => a.get(p.parse::<usize>().ok()?),
        _ => None,
    })
}

/// In the middle of a text.
fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.as_f64().filter(|_| n.is_f64()).map_or_else(|| n.to_string(), plain),
        v => v.to_string(),
    }
}

/// About how large it is when written, and how many levels it has.
fn measure(v: &Value) -> (usize, usize) {
    let all = |parts: &mut dyn Iterator<Item = (usize, &Value)>| parts.fold((2, 0), |(size, deep), (k, v)| {
        let (s, d) = measure(v);
        (size + k + s + 4, deep.max(d))
    });
    match v {
        Value::String(s) => (s.len(), 0),
        Value::Array(a) => { let (s, d) = all(&mut a.iter().map(|v| (0, v))); (s, d + 1) }
        Value::Object(o) => { let (s, d) = all(&mut o.iter().map(|(k, v)| (k.len(), v))); (s, d + 1) }
        _ => (8, 0),
    }
}

/// About how much room a value takes.
pub fn size(v: &Value) -> usize {
    measure(v).0
}

/// How to find what belongs into a gap. `Null` when there is nothing, an error when there is a reason.
pub type Look<'f> = &'f mut dyn FnMut(&Slot<'_>) -> Result<Value, String>;

struct Filler<'f> {
    room: usize,
    look: Look<'f>,
}

impl Filler<'_> {
    fn take(&mut self, size: usize) -> Result<(), String> {
        self.room = self.room.checked_sub(size).ok_or("填好以后太大了")?;
        Ok(())
    }

    fn found(&mut self, s: &Slot<'_>) -> Result<Value, String> {
        let v = match ((self.look)(s), s.or) {
            (Ok(v), _) if !v.is_null() => v,
            // `{{x|0}}` is a number, `{{x|上海}}` cannot be anything but a text.
            (_, Some(or)) => serde_json::from_str(or).unwrap_or_else(|_| or.into()),
            (Ok(_), None) => return Err(format!("取不到 {}", braces(s.name))),
            (Err(why), None) => return Err(why),
        };
        self.take(measure(&v).0)?;
        Ok(v)
    }

    fn fill(&mut self, v: &Value, depth: usize) -> Result<Value, String> {
        Ok(match v {
            Value::String(s) if has_slots(s) => match &pieces(s)?[..] {
                // By itself it stays what it is: a number, a list.
                [Piece::Slot(s)] => {
                    let v = self.found(s)?;
                    if depth + measure(&v).1 > MAX_DEPTH {
                        return Err("填好以后层数太多了".into());
                    }
                    v
                }
                all => {
                    let mut out = String::new();
                    for p in all {
                        match p {
                            Piece::Text(t) => out.push_str(t),
                            Piece::Slot(s) => out.push_str(&as_text(&self.found(s)?)),
                        }
                    }
                    out.into()
                }
            },
            Value::Array(a) => a.iter().map(|v| self.fill(v, depth + 1)).collect::<Result<Value, _>>()?,
            Value::Object(o) => o.iter().map(|(k, v)| Ok((k.clone(), self.fill(v, depth + 1)?))).collect::<Result<Value, String>>()?,
            v => v.clone(),
        })
    }
}

/// The same value with nothing left open. `most`: how large it may become.
pub fn fill(v: &Value, most: usize, look: Look<'_>) -> Result<Value, String> {
    let mut f = Filler { room: most, look };
    f.take(measure(v).0)?;
    f.fill(v, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(s: &str) -> Result<Slot<'_>, String> {
        let mut all = pieces(s)?;
        match (all.pop(), all.len()) {
            (Some(Piece::Slot(s)), 0) => Ok(s),
            other => panic!("{other:?}"),
        }
    }

    fn filled(v: Value) -> Result<Value, String> {
        fill(&v, 1000, &mut |s| Ok(match s.source {
            Source::Signal("vehicle.soc") => json!(45),
            Source::Signal("community.tires/fl") => json!(2.0),
            Source::Setting(k) => json!(format!("<{k}>")),
            Source::Step("answer") => inside(&json!({"json": {"list": [{"t": 18.5}, "{{setting.key}}"]}, "text": "x"}), &s.path).cloned().unwrap_or_default(),
            Source::Trigger => return Err("没有触发".into()),
            _ => Value::Null,
        }))
    }

    #[test]
    fn a_gap_says_where_its_value_comes_from() {
        for (s, source, path) in [
            ("{{vehicle.soc}}", Source::Signal("vehicle.soc"), vec![]),
            ("{{ place.home }}", Source::Signal("place.home"), vec![]),
            ("{{community.tires/fl}}", Source::Signal("community.tires/fl"), vec![]),
            ("{{community.air/all.rooms[1].co2}}", Source::Signal("community.air/all"), vec!["rooms", "1", "co2"]),
            ("{{setting.a.b}}", Source::Setting("a.b"), vec![]),
            ("{{trigger}}", Source::Trigger, vec![]),
            ("{{trigger.event.kind}}", Source::Trigger, vec!["event", "kind"]),
            ("{{now.date}}", Source::Now, vec!["date"]),
            ("{{weather.json.daily[0].temp}}", Source::Step("weather"), vec!["json", "daily", "0", "temp"]),
        ] {
            let got = one(s).unwrap();
            assert_eq!((got.source, got.path, got.or), (source, path, None), "{s}");
        }
        assert_eq!(one("{{setting.city|上 海}}").unwrap().or, Some("上 海"));
        for bad in ["{{}}", "{{ }}", "{{vehicle.nope}}", "{{vehicle}}", "{{place.}}", "{{setting}}", "{{now.year}}", "{{states('x')}}", "{{a b}}", "{{1a}}", "{{nope/x}}", "{{x", "{{x}"] {
            assert!(pieces(bad).is_err(), "{bad}");
        }
        assert!(slots(&json!({"{{trigger}}": 1})).unwrap_err().contains("名字"));
        assert!(is_step_name("doorState") && !is_step_name("now") && !is_step_name("a-b") && !is_step_name(""));
    }

    #[test]
    fn a_gap_by_itself_keeps_its_kind_and_within_a_text_becomes_text() {
        assert_eq!(
            filled(json!({"soc": "{{vehicle.soc}}", "all": ["{{answer.json.list[0]}}"], "text": "{{vehicle.soc}}% · {{answer.json.list[0].t}} 度，{{community.tires/fl}} bar", "n": 1})).unwrap(),
            json!({"soc": 45, "all": [{"t": 18.5}], "text": "45% · 18.5 度，2 bar", "n": 1})
        );
        assert_eq!(filled(json!("{{answer.json.list}}！")).unwrap(), json!("[{\"t\":18.5},\"{{setting.key}}\"]！"));
    }

    #[test]
    fn what_is_put_in_is_not_read_again() {
        assert_eq!(filled(json!("{{answer.json.list[1]}}")).unwrap(), json!("{{setting.key}}"));
        assert_eq!(filled(json!("a {{answer.json.list[1]}}")).unwrap(), json!("a {{setting.key}}"));
        assert_eq!(filled(json!("{{|{{}}x}} {{|{{}}")).unwrap(), json!("{{x}} {{"));
    }

    #[test]
    fn nothing_there_is_told_unless_something_else_will_do() {
        assert_eq!(filled(json!("{{answer.json.rain}}")).unwrap_err(), "取不到 {{answer.json.rain}}");
        assert_eq!(filled(json!("{{trigger}}")).unwrap_err(), "没有触发");
        for (s, want) in [("{{trigger|0}}", json!(0)), ("{{answer.json.rain|没有}}", json!("没有")), ("{{answer.x|}}", json!("")), ("{{answer.x|true}}!", json!("true!")), ("{{answer.x|null}}", Value::Null)] {
            assert_eq!(filled(json!(s)).unwrap(), want, "{s}");
        }
    }

    #[test]
    fn it_never_becomes_too_large_or_too_deep() {
        let big = json!("x".repeat(400));
        let mut look = |_: &Slot<'_>| Ok(big.clone());
        assert!(fill(&json!("{{a}}{{a}}"), 1000, &mut look).is_ok());
        assert!(fill(&json!("{{a}}{{a}}{{a}}"), 1000, &mut look).unwrap_err().contains("太大"));
        let nested = |n: usize| (0..n).fold(json!(1), |v, _| json!([v]));
        let within = |n: usize| (0..n).fold(json!("{{a}}"), |v, _| json!([v]));
        assert_eq!(fill(&within(50), 10_000, &mut |_| Ok(nested(50))).unwrap(), nested(100));
        assert!(fill(&within(50), 10_000, &mut |_| Ok(nested(51))).unwrap_err().contains("层数"));
    }
}
