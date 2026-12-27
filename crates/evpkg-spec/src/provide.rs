//! What an app offers to others: values it knows, things it can do, and its program as a whole. A tyre
//! sensor, a garage door or something that turns speech into text all look the same from outside, and none
//! of them needs a new EvuiOS.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::{is_line, is_name, is_valid_app_id, misleads};
use crate::manifest::SelectOption;

/// Of each of the two. The owner picks from them in a list.
const MAX_EACH: usize = 500;
const MAX_OPTIONS: usize = 200;
/// Everybody who listens gets it each time it changes. What is longer belongs into a file.
const MAX_TEXT: usize = 4000;
/// The same for a value of any kind.
const MAX_VALUE: usize = 64 * 1024;
/// Of a text in the middle of a sentence.
const READ_OUT: usize = 80;
const MAX_PATHS: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Provides {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<Signal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Act>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<Service>,
}

/// Others call it `<app>/<id>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    pub id: String,
    pub title: String,
    #[serde(flatten)]
    pub shape: Shape,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Act {
    pub id: String,
    /// Reads on after "让…": "打开车库门".
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Shape>,
    #[serde(default)]
    pub confirm: Confirm,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub caution: String,
    #[serde(default)]
    pub park_only: bool,
}

/// Whether the owner is asked before something is done for another app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Confirm {
    /// `false`: nobody can be hurt or surprised by it.
    No,
    /// `true`: the first time that app wants anything of this one. The answer counts for all of it.
    #[default]
    Once,
    /// `"every_time"`: whatever they have said before.
    EveryTime,
}

impl Serialize for Confirm {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::No => s.serialize_bool(false),
            Self::Once => s.serialize_bool(true),
            Self::EveryTime => s.serialize_str("every_time"),
        }
    }
}

impl<'de> Deserialize<'de> for Confirm {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Value::deserialize(d)? {
            Value::Bool(false) => Ok(Self::No),
            Value::Bool(true) => Ok(Self::Once),
            Value::String(s) if s == "every_time" => Ok(Self::EveryTime),
            _ => Err(D::Error::custom("confirm 应为 true、false 或 \"every_time\"")),
        }
    }
}

/// The app's program, answering other apps as it answers its own page. It is `http://<app>.evuios/` to them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Service {
    /// Reads on after "使用“…”的": "语音转文字".
    pub title: String,
    /// What of it is meant for others. One that ends in `/` stands for everything below it. Empty: all of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Ask the owner the first time an app uses it.
    #[serde(default = "yes")]
    pub confirm: bool,
}

fn yes() -> bool {
    true
}

impl Service {
    /// `target`: as it stands in the first line of a request.
    pub fn offers(&self, target: &str) -> bool {
        let path = target.split(['?', '#']).next().unwrap_or_default();
        self.paths.is_empty() || is_plain_path(path) && self.paths.iter().any(|p| if p.ends_with('/') { path.starts_with(p.as_str()) } else { path == p })
    }
}

/// Means the same to everybody who reads it. Programs differ in what they make of `/a/../b`, `//b` or
/// `/a%2f..`, and could end up somewhere else than where we have looked.
fn is_plain_path(path: &str) -> bool {
    let small = path.to_ascii_lowercase();
    let Some(rest) = small.strip_prefix('/') else { return false };
    let odd = small.contains('\\') || ["%2f", "%5c", "%00"].iter().any(|c| small.contains(c));
    let dots = |s: &str| matches!(s.split(';').next().unwrap_or_default().replace("%2e", ".").as_str(), "." | "..");
    !odd && !rest.contains("//") && !rest.starts_with('/') && !rest.split('/').any(dots)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Shape {
    Bool {
        /// How the owner reads the two states.
        #[serde(default = "on_zh")]
        on: String,
        #[serde(default = "off_zh")]
        off: String,
    },
    Number {
        #[serde(default)]
        unit: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
    },
    Choice { options: Vec<SelectOption> },
    Text,
    /// Whatever the two apps have agreed on. The owner is told that it is up to them.
    Json,
}

fn on_zh() -> String {
    "是".into()
}

fn off_zh() -> String {
    "否".into()
}

fn is_text(s: &str) -> bool {
    s.chars().count() <= MAX_TEXT && !s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

/// Nothing in what an app has written may hide or rearrange what stands around it: the owner decides by it.
pub fn laid_open(text: &str) -> String {
    let shown = |c: char| if misleads(c) && c != '\n' { c.escape_unicode().collect::<String>() } else { c.to_string() };
    text.chars().map(shown).collect()
}

/// Said about content that is meant for a program and tells the owner nothing.
pub const BY_THE_APP: &str = "（内容由应用决定）";

/// What goes between quotation marks has none of the same kind itself: one could not tell where it ends.
pub fn within_quotes(s: &str) -> String {
    s.replace('“', "‘").replace('”', "’")
}

/// As a part of a sentence. Of a long text that is the beginning, and that there is more.
pub fn quoted(s: &str) -> String {
    let line = within_quotes(&laid_open(&s.split_whitespace().collect::<Vec<_>>().join(" ")));
    let all = line.chars().count();
    if all <= READ_OUT { format!("“{line}”") } else { format!("“{}……”（共 {all} 个字）", line.chars().take(READ_OUT).collect::<String>()) }
}

impl Shape {
    pub fn accepts(&self, v: &Value) -> bool {
        match self {
            Shape::Bool { .. } => v.is_boolean(),
            Shape::Number { min, max, .. } => v.as_f64().is_some_and(|n| min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)),
            Shape::Choice { options } => v.as_str().is_some_and(|s| options.iter().any(|o| o.value == s)),
            Shape::Text => v.as_str().is_some_and(is_text),
            Shape::Json => true,
        }
    }

    /// Whether everybody who listens can be told of it.
    pub fn is_short(v: &Value) -> bool {
        v.to_string().len() <= MAX_VALUE
    }

    /// The value as the owner reads it.
    pub fn say(&self, v: &Value) -> String {
        match (self, v) {
            (_, Value::Null) => "未知".into(),
            (Shape::Bool { on, off }, Value::Bool(b)) => if *b { on } else { off }.clone(),
            (Shape::Number { unit, .. }, Value::Number(n)) => {
                let n = n.as_f64().map_or_else(|| n.to_string(), plain);
                if matches!(unit.as_str(), "" | "%" | "℃" | "°") { format!("{n}{unit}") } else { format!("{n} {unit}") }
            }
            (Shape::Choice { options }, Value::String(s)) => options.iter().find(|o| o.value == *s).map_or(s, |o| &o.label).clone(),
            (Shape::Json, v) => quoted(&v.to_string()),
            (_, Value::String(s)) => quoted(s),
            _ => v.to_string(),
        }
    }

    fn check(&self) -> Result<(), &'static str> {
        match self {
            Shape::Bool { on, off } if !is_name(on, 8) || !is_name(off, 8) => Err("on 和 off 应为 1 到 8 个字，不能有“”和【】"),
            Shape::Number { unit, .. } if !unit.is_empty() && !is_name(unit, 8) => Err("unit 最多 8 个字，不能有“”和【】"),
            Shape::Number { min: Some(a), max: Some(b), .. } if a >= b => Err("min 应小于 max"),
            Shape::Choice { options } => {
                let fine = |o: &SelectOption| is_name(&o.value, 32) && is_name(&o.label, 16);
                let twice = options.iter().enumerate().any(|(i, o)| options[..i].iter().any(|p| p.value == o.value));
                match () {
                    () if !(2..=MAX_OPTIONS).contains(&options.len()) || twice => Err("options 应有 2 到 200 个不重复的选项"),
                    () if !options.iter().all(fine) => Err("options 的 label 应为 1 到 16 个字，value 最多 64 个字母，都不能有“”和【】"),
                    () => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }
}

pub(crate) fn is_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `30.0` as `30`: thresholds are kept as fractions.
pub fn plain(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 { format!("{n:.0}") } else { n.to_string() }
}

/// `community.tires/front_left` → the app and its own name for it.
pub fn split_name(name: &str) -> Option<(&str, &str)> {
    name.split_once('/').filter(|(app, id)| is_valid_app_id(app) && is_id(id))
}

impl Provides {
    pub fn signal(&self, id: &str) -> Option<&Signal> {
        self.signals.iter().find(|s| s.id == id)
    }

    pub fn action(&self, id: &str) -> Option<&Act> {
        self.actions.iter().find(|a| a.id == id)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.signals.len() > MAX_EACH || self.actions.len() > MAX_EACH {
            return Err(format!("provides 最多 {MAX_EACH} 个读数、{MAX_EACH} 个动作"));
        }
        let signals = self.signals.iter().map(|s| (&s.id, &s.title, Some(&s.shape)));
        let actions = self.actions.iter().map(|a| (&a.id, &a.title, a.input.as_ref()));
        for (kind, all) in [("signals", signals.collect::<Vec<_>>()), ("actions", actions.collect())] {
            for (i, (id, title, shape)) in all.iter().enumerate() {
                let at = |m: &str| Err(format!("provides.{kind} 里的 '{id}'：{m}"));
                if !is_id(id) {
                    return at("id 只能用小写字母、数字和 _，最多 32 个字符");
                }
                if all[..i].iter().any(|o| o.0 == *id) {
                    return at("id 重复");
                }
                if !is_name(title, 16) {
                    return at("title 应为 1 到 16 个字，英文字母算半个，不能有“”和【】");
                }
                if let Some(Err(m)) = shape.map(Shape::check) {
                    return at(m);
                }
            }
        }
        if let Some(a) = self.actions.iter().find(|a| !a.caution.is_empty() && !is_line(&a.caution, 120)) {
            return Err(format!("provides.actions 里的 '{}'：caution 最多 120 个字", a.id));
        }
        let Some(s) = &self.service else { return Ok(()) };
        if !is_name(&s.title, 16) {
            return Err("provides.service 的 title 应为 1 到 16 个字，英文字母算半个，不能有“”和【】".into());
        }
        let fine = |p: &String| is_plain_path(p) && p.len() <= 512 && p.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'?' | b'#'));
        match s.paths.iter().find(|p| !fine(p)) {
            _ if s.paths.len() > MAX_PATHS => Err(format!("provides.service 的 paths 最多 {MAX_PATHS} 项")),
            Some(p) => Err(format!("provides.service 的 paths 里的 '{}' 应为 /v1/ 或 /api/chat 这样的路径，以 / 结尾表示下面的全部", p.escape_debug())),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn provides(v: Value) -> Provides {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn values_are_checked_and_read_like_words() {
        let p = provides(json!({
            "signals": [
                {"id": "fl", "title": "左前胎压", "type": "number", "unit": "bar", "min": 0, "max": 9},
                {"id": "door", "title": "车库门", "type": "bool", "on": "开着", "off": "关着"},
                {"id": "mode", "title": "模式", "type": "choice", "options": [{"value": "a", "label": "安静"}, {"value": "b", "label": "强劲"}]}
            ],
            "actions": [{"id": "open", "title": "打开车库门"}]
        }));
        p.check().unwrap();
        assert_eq!(p.action("open").unwrap().confirm, Confirm::Once, "asking is the default");
        let s = |id: &str| &p.signal(id).unwrap().shape;
        assert!(s("fl").accepts(&json!(2.4)) && !s("fl").accepts(&json!(10)) && !s("fl").accepts(&json!("2.4")) && !s("fl").accepts(&json!(null)));
        assert!(s("mode").accepts(&json!("a")) && !s("mode").accepts(&json!("c")));
        assert_eq!((s("fl").say(&json!(2.4)), s("door").say(&json!(false)), s("mode").say(&json!("b"))), ("2.4 bar".into(), "关着".into(), "强劲".into()));
        assert_eq!(s("fl").say(&json!(null)), "未知");
        let long = format!("第一行\n{}", "长".repeat(200));
        assert!(Shape::Text.accepts(&json!(long)) && !Shape::Text.accepts(&json!("a\u{0}")) && !Shape::Text.accepts(&json!("长".repeat(4001))));
        assert_eq!((Shape::Text.say(&json!("a\nb")), Shape::Text.say(&json!(long))), ("“a b”".into(), format!("“第一行 {}……”（共 204 个字）", "长".repeat(76))));
        assert_eq!((Shape::Json.accepts(&json!({"a": [1]})), Shape::Json.say(&json!({"a": [1]}))), (true, "“{\"a\":[1]}”".into()));
        assert!(Shape::is_short(&json!("长".repeat(20_000))) && !Shape::is_short(&json!("长".repeat(30_000))));
        assert_eq!(serde_json::from_value::<Provides>(serde_json::to_value(&p).unwrap()).unwrap(), p);
    }

    #[test]
    fn the_owner_is_asked_once_unless_the_app_wants_it_otherwise() {
        for (says, means) in [(json!(false), Confirm::No), (json!(true), Confirm::Once), (json!("every_time"), Confirm::EveryTime)] {
            assert_eq!(serde_json::from_value::<Confirm>(says.clone()).unwrap(), means);
            assert_eq!(serde_json::to_value(means).unwrap(), says);
        }
        for bad in [json!("always"), json!(1), json!(null)] {
            assert!(serde_json::from_value::<Confirm>(bad).unwrap_err().to_string().contains("every_time"));
        }
    }

    #[test]
    fn a_program_may_keep_some_of_it_to_itself() {
        let s = |paths: &[&str]| Service { title: "语音转文字".into(), paths: paths.iter().map(|p| (*p).to_owned()).collect(), confirm: true };
        assert!(s(&[]).offers("/admin/../x?y") && s(&[]).offers("*"));
        let some = s(&["/v1/", "/api/chat"]);
        for yes in ["/v1/", "/v1/models?a=/../", "/v1/a%20b;c/d", "/v1/..a", "/api/chat", "/api/chat?x"] {
            assert!(some.offers(yes), "{yes}");
        }
        for no in ["/", "/v1", "/api/chat/", "/api/chats", "/v1/../api/delete", "/v1/..", "/v1/%2E%2e/x", "/v1/.%2e;a/x", "/v1/..;/x", "/v1//x", "//v1/x", "/v1/a%2F..%2fx", "/v1/a\\..\\x", "/v1/%00", "v1/", "http://a/v1/"] {
            assert!(!some.offers(no), "{no}");
        }
    }

    #[test]
    fn mistakes_are_named() {
        for (v, what) in [
            (json!({"signals": [{"id": "A", "title": "t", "type": "text"}]}), "id"),
            (json!({"signals": [{"id": "a", "title": "t", "type": "text"}, {"id": "a", "title": "t", "type": "text"}]}), "重复"),
            (json!({"signals": [{"id": "a", "title": "", "type": "text"}]}), "title"),
            (json!({"signals": [{"id": "a", "title": "t", "type": "choice", "options": []}]}), "options"),
            (json!({"signals": [{"id": "a", "title": "t", "type": "number", "min": 3, "max": 3}]}), "min"),
            (json!({"actions": [{"id": "a", "title": "t", "caution": "长".repeat(121)}]}), "caution"),
            (json!({"service": {"title": " "}}), "title"),
            (json!({"service": {"title": "t", "paths": ["v1"]}}), "'v1'"),
            (json!({"service": {"title": "t", "paths": ["/a?b"]}}), "paths"),
        ] {
            assert!(provides(v).check().unwrap_err().contains(what), "{what}");
        }
        assert_eq!(split_name("community.tires/fl"), Some(("community.tires", "fl")));
        for bad in ["vehicle.gear", "x/fl", "community.tires/", "community.tires/a/b", "/a", "community.tires/A"] {
            assert_eq!(split_name(bad), None, "{bad}");
        }
    }
}
