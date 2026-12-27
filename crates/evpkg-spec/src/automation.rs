//! "When this happens, and these are true, do that." No loops and no arithmetic, so an owner can read it.
//! Whoever needs more than this writes a plugin.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::provide::split_name;
use crate::slots::{self, Slot, Source, has_slots, is_step_name};

/// Steps, and conditions. The owner reads all of them before switching a rule on.
const MAX_PARTS: usize = 100;

/// The car's own. Other apps' are called `<app>/<id>`.
pub const SIGNALS: &[(&str, &str)] = &[
    ("vehicle.gear", "挡位"),
    ("vehicle.speed", "车速"),
    ("vehicle.soc", "电量"),
    ("vehicle.day_mode", "白天模式"),
    ("vehicle.display_on", "屏幕亮起"),
    ("vehicle.parked", "已停稳"),
];

/// `place.home`: is the car where the owner said "home" is? True, false, or not known.
pub const PLACE_PREFIX: &str = "place.";

/// Everybody has these, and they have no name of the owner's own.
pub const USUAL_PLACES: &[(&str, &str)] = &[("home", "家"), ("work", "公司")];

pub fn is_place(signal: &str) -> bool {
    signal.strip_prefix(PLACE_PREFIX).is_some_and(|id| (1..=16).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

pub fn is_signal(name: &str) -> bool {
    SIGNALS.iter().any(|(n, _)| *n == name)
        || name.strip_prefix("vehicle.").and_then(crate::vehicle::signal_spec).is_some()
        || is_place(name)
        || split_name(name).is_some()
}

/// Something a rule would like to use, for whoever knows the interface.
#[derive(Clone, Copy, Debug)]
pub enum Wants<'a> {
    Call(&'a str),
    /// Be started by it.
    Event(&'a str),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Automation {
    pub id: String,
    pub title: String,
    /// Each of these starts it. None at all: only the app does, with `automation.run`.
    #[serde(default, deserialize_with = "one_or_more", serialize_with = "as_written", skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<Trigger>,
    #[serde(default, rename = "if", skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    #[serde(rename = "do")]
    pub steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cooldown_s: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Most rules have one trigger, and read better without a list.
fn one_or_more<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Trigger>, D::Error> {
    match Value::deserialize(d)? {
        all @ Value::Array(_) => serde_json::from_value(all),
        one => serde_json::from_value(one).map(|t| vec![t]),
    }
    .map_err(D::Error::custom)
}

fn as_written<S: Serializer>(all: &[Trigger], s: S) -> Result<S::Ok, S::Error> {
    if let [one] = all { one.serialize(s) } else { all.serialize(s) }
}

/// One of `signal`, `daily`, `every_s`, `event` and `app_start`, with what belongs to it. [`Trigger::kind`]
/// tells which.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Trigger {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub becomes: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub falls_below: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rises_above: Option<f64>,
    /// Only once it has been like that for so long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub for_s: Option<u64>,
    /// `"07:30"`, local time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily: Option<String>,
    /// Empty: all of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<Day>,
    /// If the car slept at that time: still do it when it wakes up no later than this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catch_up_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub every_s: Option<u64>,
    /// The name of one of the platform's events.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub app_start: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum When<'a> {
    Signal { name: &'a str, to: To<'a>, for_s: u64 },
    /// `minute` of the day.
    Daily { minute: u32, days: &'a [Day], catch_up_s: u64 },
    Every { s: u64 },
    Event(&'a str),
    AppStart,
}

/// What a signal has to become.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum To<'a> {
    /// Anything else than it was.
    Other,
    Value(&'a Value),
    /// A number that crosses this value downwards, or upwards.
    Below(f64),
    Above(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Day {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Day {
    pub const ALL: [Day; 7] = [Day::Mon, Day::Tue, Day::Wed, Day::Thu, Day::Fri, Day::Sat, Day::Sun];

    /// `days` later, or earlier.
    pub fn plus(self, days: i64) -> Self {
        Self::ALL[(self as i64 + days).rem_euclid(7) as usize]
    }
}

/// All of the given comparisons, or one of the others. [`Condition::kind`] tells which.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Condition {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// Key of one of the app's own settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting: Option<String>,
    /// Anything that can be put into a gap, see [`crate::slots`]: `"{{answer.json.open}}"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eq: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ne: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lt: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gt: Option<Value>,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    pub one_of: Option<Vec<Value>>,
    /// `"22:00"`, local time. Later than `before` means over midnight.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Over midnight, these are the days on which it begins.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<Day>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub any: Option<Vec<Condition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all: Option<Vec<Condition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not: Option<Box<Condition>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Test<'a> {
    Compare(Left<'a>, Vec<Is<'a>>),
    /// Minutes of the day.
    Time { after: Option<u32>, before: Option<u32>, days: &'a [Day] },
    Any(&'a [Condition]),
    All(&'a [Condition]),
    Not(&'a Condition),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Left<'a> {
    Signal(&'a str),
    Setting(&'a str),
    Value(&'a Value),
}

/// What it is compared with may have gaps as well.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Is<'a> {
    Equal(&'a Value),
    Not(&'a Value),
    Below(&'a Value),
    Above(&'a Value),
    OneOf(&'a [Value]),
}

/// One of `call`, `wait_s` and `wait_until`, with what belongs to it. [`Step::kind`] tells which.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Step {
    /// If this is not so, the step is left out and the next one comes.
    #[serde(rename = "if", skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub params: Value,
    /// What the steps after it call its result.
    #[serde(rename = "as", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_until: Option<Vec<Condition>>,
    /// How long to wait for that. When it is over the step has failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    #[serde(skip_serializing_if = "OnError::is_stop")]
    pub on_error: OnError,
}

/// What happens to the rest of the rule when a step has failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnError {
    #[default]
    Stop,
    Continue,
}

impl OnError {
    fn is_stop(&self) -> bool {
        *self == Self::Stop
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Does<'a> {
    Call(&'a str, &'a Value),
    Wait(u64),
    WaitUntil(&'a [Condition], u64),
}

/// Minutes since midnight.
pub fn parse_daily(s: &str) -> Option<u32> {
    let (h, m) = s.split_once(':')?;
    let digits = s.len() == 5 && h.len() == 2 && s.bytes().all(|b| b.is_ascii_digit() || b == b':');
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (digits && h < 24 && m < 60).then_some(h * 60 + m)
}

fn time(s: &str) -> Result<u32, String> {
    parse_daily(s).ok_or_else(|| format!("'{}' 应为 \"07:30\" 这样的时间", s.escape_debug()))
}

/// Many a website writes its numbers as text.
fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n: &f64| n.is_finite())
}

/// `18` is `18.0`, and `"18"` as well: `gt: 17` holds for it. Two texts have to be the same, letter by letter.
fn same(a: &Value, b: &Value) -> bool {
    a == b || (a.is_number() || b.is_number()) && matches!((number(a), number(b)), (Some(a), Some(b)) if a == b)
}

/// Are all of them so? Not known if it depends on one that is not known.
fn every(all: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut known = true;
    for x in all {
        match x {
            Some(true) => {}
            Some(false) => return Some(false),
            None => known = false,
        }
    }
    known.then_some(true)
}

fn some(all: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    every(all.map(|x| x.map(|b| !b))).map(|b| !b)
}

/// All that conditions ask about. `None` is always "not known".
pub trait World {
    fn signal(&self, name: &str) -> Option<Value>;
    fn setting(&self, key: &str) -> Option<Value>;
    /// The same value with its gaps filled.
    fn filled(&self, v: &Value) -> Option<Value>;
    /// Local time: minutes since midnight, and which day it is.
    fn clock(&self) -> (u32, Day);
}

impl Condition {
    pub fn kind(&self) -> Result<Test<'_>, String> {
        let time_given = self.after.is_some() || self.before.is_some() || !self.days.is_empty();
        let given = [self.signal.is_some(), self.setting.is_some(), self.value.is_some(), time_given, self.any.is_some(), self.all.is_some(), self.not.is_some()];
        if given.iter().filter(|g| **g).count() != 1 {
            return Err("一个条件写一样：signal、setting、value、时间（after、before、days）、any、all 或 not".into());
        }
        let is: Vec<Is<'_>> = [
            self.eq.as_ref().map(Is::Equal),
            self.ne.as_ref().map(Is::Not),
            self.lt.as_ref().map(Is::Below),
            self.gt.as_ref().map(Is::Above),
            self.one_of.as_deref().map(Is::OneOf),
        ]
        .into_iter()
        .flatten()
        .collect();
        let left = match self {
            Condition { signal: Some(s), .. } if !is_signal(s) => return Err(format!("不认识的信号 {}", s.escape_debug())),
            Condition { signal: Some(s), .. } => Some(Left::Signal(s)),
            Condition { setting: Some(k), .. } => Some(Left::Setting(k)),
            Condition { value: Some(v), .. } => Some(Left::Value(v)),
            _ => None,
        };
        match left {
            Some(left) => {
                if is.is_empty() {
                    return Err("要写明和什么比较：eq、ne、lt、gt 或 in".into());
                }
                let fits = |v: &Value| v.is_number() || v.as_str().is_some_and(has_slots);
                if is.iter().any(|i| matches!(i, Is::Below(v) | Is::Above(v) if !fits(v))) {
                    return Err("lt 和 gt 应为数字或占位符".into());
                }
                Ok(Test::Compare(left, is))
            }
            None if !is.is_empty() => Err("eq、ne、lt、gt、in 要和 signal、setting 或 value 一起写".into()),
            None => match (&self.any, &self.all, &self.not) {
                (Some(list), ..) | (_, Some(list), _) if list.is_empty() => Err("any 和 all 里至少要有一个条件".into()),
                (Some(list), ..) => Ok(Test::Any(list)),
                (_, Some(list), _) => Ok(Test::All(list)),
                (.., Some(c)) => Ok(Test::Not(c)),
                _ => {
                    let (after, before) = (self.after.as_deref().map(time).transpose()?, self.before.as_deref().map(time).transpose()?);
                    if after.is_some() && after == before {
                        return Err("after 和 before 不能一样".into());
                    }
                    Ok(Test::Time { after, before, days: &self.days })
                }
            },
        }
    }

    /// `None`: cannot be known right now. That is not the same as "no", so the opposite is not true either.
    pub fn holds(&self, w: &dyn World) -> Option<bool> {
        match self.kind().ok()? {
            Test::Compare(left, is) => {
                let v = match left {
                    Left::Signal(s) => w.signal(s),
                    Left::Setting(k) => w.setting(k),
                    Left::Value(v) => w.filled(v),
                }
                .filter(|v| !v.is_null())?;
                every(is.iter().map(|i| i.fits(&v, w)))
            }
            Test::Time { after, before, days } => {
                let (now, today) = w.clock();
                let (a, b) = (after.unwrap_or(0), before.unwrap_or(24 * 60));
                // In the early morning it is still the night of the day before.
                let (within, began) = if a <= b { (a <= now && now < b, today) } else { (now >= a || now < b, if now < b { today.plus(-1) } else { today }) };
                Some(within && (days.is_empty() || days.contains(&began)))
            }
            Test::Any(list) => some(list.iter().map(|c| c.holds(w))),
            Test::All(list) => all_hold(list, w),
            Test::Not(c) => c.holds(w).map(|b| !b),
        }
    }

    fn within<'a>(list: &'a [Condition], out: &mut Vec<&'a Condition>) {
        for c in list {
            out.push(c);
            for l in [&c.any, &c.all].into_iter().flatten() {
                Self::within(l, out);
            }
            Self::within(c.not.as_deref().map(std::slice::from_ref).unwrap_or_default(), out);
        }
    }

    /// Everything in it that can have gaps.
    fn values(&self) -> impl Iterator<Item = &Value> {
        [&self.value, &self.eq, &self.ne, &self.lt, &self.gt].into_iter().flatten().chain(self.one_of.iter().flatten())
    }
}

pub fn all_hold(list: &[Condition], w: &dyn World) -> Option<bool> {
    every(list.iter().map(|c| c.holds(w)))
}

impl Is<'_> {
    fn fits(&self, v: &Value, w: &dyn World) -> Option<bool> {
        let with = |x: &Value| w.filled(x).filter(|x| !x.is_null());
        Some(match self {
            Is::Equal(x) => same(&with(x)?, v),
            Is::Not(x) => !same(&with(x)?, v),
            Is::Below(x) => number(v)? < number(&with(x)?)?,
            Is::Above(x) => number(v)? > number(&with(x)?)?,
            Is::OneOf(all) => some(all.iter().map(|x| with(x).map(|x| same(&x, v))))?,
        })
    }
}

impl Trigger {
    pub fn kind(&self) -> Result<When<'_>, String> {
        let of_signal = self.becomes.is_some() || self.falls_below.is_some() || self.rises_above.is_some() || self.for_s.is_some();
        let of_daily = !self.days.is_empty() || self.catch_up_s.is_some();
        if of_signal && self.signal.is_none() {
            return Err("becomes、falls_below、rises_above、for_s 要和 signal 一起写".into());
        }
        if of_daily && self.daily.is_none() {
            return Err("days 和 catch_up_s 要和 daily 一起写".into());
        }
        match (&self.signal, &self.daily, self.every_s, &self.event, self.app_start) {
            (Some(name), None, None, None, false) => {
                if !is_signal(name) {
                    return Err(format!("不认识的信号 {}", name.escape_debug()));
                }
                let to = match (&self.becomes, self.falls_below, self.rises_above) {
                    (None, None, None) => To::Other,
                    (Some(v), None, None) => To::Value(v),
                    (None, Some(x), None) => To::Below(x),
                    (None, None, Some(x)) => To::Above(x),
                    _ => return Err("becomes、falls_below、rises_above 只写一项".into()),
                };
                Ok(When::Signal { name, to, for_s: self.for_s.unwrap_or(0) })
            }
            (None, Some(at), None, None, false) => Ok(When::Daily { minute: time(at)?, days: &self.days, catch_up_s: self.catch_up_s.unwrap_or(0) }),
            (None, None, Some(0), None, false) => Err("every_s 至少为 1".into()),
            (None, None, Some(s), None, false) => Ok(When::Every { s }),
            (None, None, None, Some(name), false) => Ok(When::Event(name)),
            (None, None, None, None, true) => Ok(When::AppStart),
            _ => Err("on 里的每一项写一样：signal、daily、every_s、event 或 app_start".into()),
        }
    }
}

impl To<'_> {
    /// Is this what it waits for, when a signal goes from one value to another? Both are known.
    pub fn happens(&self, before: &Value, after: &Value) -> bool {
        before != after
            && match self {
                To::Other => true,
                To::Value(x) => same(x, after),
                To::Below(x) => matches!((before.as_f64(), after.as_f64()), (Some(b), Some(a)) if b >= *x && a < *x),
                To::Above(x) => matches!((before.as_f64(), after.as_f64()), (Some(b), Some(a)) if b <= *x && a > *x),
            }
    }

    /// Is it still so? `then`: the value with which it began.
    pub fn lasts(&self, then: &Value, now: &Value) -> bool {
        match self {
            To::Other => then == now,
            To::Value(x) => same(x, now),
            To::Below(x) => now.as_f64().is_some_and(|n| n < *x),
            To::Above(x) => now.as_f64().is_some_and(|n| n > *x),
        }
    }
}

impl Step {
    pub fn kind(&self) -> Result<Does<'_>, String> {
        if self.call.is_none() && (!self.params.is_null() || self.name.is_some()) {
            return Err("params 和 as 要和 call 一起写".into());
        }
        if self.wait_until.is_some() != self.timeout_s.is_some() {
            return Err("wait_until 和 timeout_s 要一起写：等什么，最多等多少秒".into());
        }
        match (&self.call, self.wait_s, &self.wait_until) {
            (Some(call), None, None) => Ok(Does::Call(call, &self.params)),
            (None, Some(s), None) => Ok(Does::Wait(s)),
            (None, None, Some(c)) if c.is_empty() => Err("wait_until 里至少要有一个条件".into()),
            (None, None, Some(c)) => Ok(Does::WaitUntil(c, self.timeout_s.unwrap_or(0))),
            _ => Err("每一步写一样：call、wait_s 或 wait_until".into()),
        }
    }
}

impl Automation {
    /// Its triggers, without what is wrong with them.
    pub fn starts(&self) -> impl Iterator<Item = When<'_>> {
        self.on.iter().filter_map(|t| t.kind().ok())
    }

    /// What it calls, and with what.
    pub fn calls(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.steps.iter().filter_map(|s| Some((s.call.as_deref()?, &s.params)))
    }

    /// All of them, wherever they are.
    pub fn conditions(&self) -> Vec<&Condition> {
        let mut out = Vec::new();
        Condition::within(&self.conditions, &mut out);
        for s in &self.steps {
            Condition::within(&s.conditions, &mut out);
            Condition::within(s.wait_until.as_deref().unwrap_or_default(), &mut out);
        }
        out
    }

    /// What is written into its calls from elsewhere, and so may leave the car.
    pub fn takes_along(&self) -> Vec<Slot<'_>> {
        self.calls().filter_map(|(_, p)| slots::slots(p).ok()).flatten().collect()
    }

    /// Every gap there is, in its calls and in its conditions.
    pub fn gaps(&self) -> Vec<Slot<'_>> {
        let mut out = self.takes_along();
        out.extend(self.conditions().into_iter().flat_map(Condition::values).filter_map(|v| slots::slots(v).ok()).flatten());
        out
    }

    /// Every signal it looks at.
    pub fn signals(&self) -> Vec<&str> {
        let started = self.starts().filter_map(|w| if let When::Signal { name, .. } = w { Some(name) } else { None });
        started.chain(self.asks().into_iter().filter_map(|s| if let Source::Signal(n) = s { Some(n) } else { None })).collect()
    }

    /// Every setting it looks at.
    pub fn settings(&self) -> Vec<&str> {
        self.asks().into_iter().filter_map(|s| if let Source::Setting(k) = s { Some(k) } else { None }).collect()
    }

    /// Where its conditions and its calls take their values from.
    fn asks(&self) -> Vec<Source<'_>> {
        let mut out: Vec<Source<'_>> = self.gaps().iter().map(|s| s.source).collect();
        for c in self.conditions() {
            out.extend(c.signal.as_deref().map(Source::Signal));
            out.extend(c.setting.as_deref().map(Source::Setting));
        }
        out
    }

    /// `known`: is there such a call or event, and may rules use it?
    pub fn validate(&self, known: &dyn Fn(Wants<'_>) -> bool) -> Result<(), String> {
        self.check(known).map_err(|why| format!("自动化“{}”：{why}", self.id))
    }

    fn check(&self, known: &dyn Fn(Wants<'_>) -> bool) -> Result<(), String> {
        if self.id.is_empty() || self.id.len() > 48 || !self.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err("id 只能用字母、数字、- 和 _，最多 48 个".into());
        }
        if !crate::is_line(&self.title, 60) {
            return Err("title 应为 1 到 60 个字，英文字母算半个".into());
        }
        if !(1..=MAX_PARTS).contains(&self.steps.len()) || self.on.len() > MAX_PARTS || self.conditions().len() > MAX_PARTS {
            return Err(format!("do 里要有 1 到 {MAX_PARTS} 步，触发和条件各最多 {MAX_PARTS} 个"));
        }
        for t in &self.on {
            if let When::Event(name) = t.kind()?
                && !known(Wants::Event(name))
            {
                return Err(format!("事件 {} 不能用来触发自动化", name.escape_debug()));
            }
        }
        check_all(&self.conditions, &[])?;
        // The results there are so far.
        let mut have: Vec<&str> = Vec::new();
        for (i, s) in self.steps.iter().enumerate() {
            s.check(&have, known).map_err(|why| format!("第 {} 步：{why}", i + 1))?;
            if let Some(n) = &s.name {
                if have.contains(&n.as_str()) {
                    return Err(format!("第 {} 步：as 的名字 {n} 已经用过了", i + 1));
                }
                have.push(n);
            }
        }
        Ok(())
    }
}

impl Step {
    fn check(&self, have: &[&str], known: &dyn Fn(Wants<'_>) -> bool) -> Result<(), String> {
        check_all(&self.conditions, have)?;
        match self.kind()? {
            Does::Call(call, _) if !known(Wants::Call(call)) => return Err(format!("接口 {} 不能用于自动化", call.escape_debug())),
            Does::Call(call, params) => {
                // What it is about has to be there to read. In a gap for all of it that would be up to whoever fills it.
                if !params.is_null() && !params.is_object() {
                    return Err(format!("{call} 的 params 应为 {{ … }}，占位符只能写在里面的值里"));
                }
                // Whatever a website answers would be a command.
                if call == "root.run" && params["command"].as_str().is_some_and(has_slots) {
                    return Err("root.run 的 command 里不能有占位符，别人写的内容会被当成命令执行。请放进 args，在 command 里用 \"$1\" 引用".into());
                }
                check_slots(params, have)?;
            }
            Does::Wait(_) => {}
            Does::WaitUntil(list, _) => check_all(list, have)?,
        }
        match &self.name {
            Some(n) if !is_step_name(n) => Err(format!("as 的名字 {} 只能用字母、数字和 _，以字母开头，不能是 vehicle、place、setting、trigger、now", n.escape_debug())),
            _ => Ok(()),
        }
    }
}

fn check_all(list: &[Condition], have: &[&str]) -> Result<(), String> {
    let mut all = Vec::new();
    Condition::within(list, &mut all);
    for c in all {
        c.kind()?;
        c.values().try_for_each(|v| check_slots(v, have))?;
    }
    Ok(())
}

fn check_slots(v: &Value, have: &[&str]) -> Result<(), String> {
    match slots::slots(v)?.iter().find_map(|s| if let Source::Step(n) = s.source { Some(n).filter(|n| !have.contains(n)) } else { None }) {
        Some(n) => Err(format!("前面没有一步的 as 是 {n}")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use serde_json::json;

    fn rule(v: Value) -> Automation {
        serde_json::from_value(v).unwrap()
    }

    fn with(more: Value) -> Value {
        let mut v = json!({"id": "a", "title": "t", "do": [{"call": "x"}]});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    }

    fn check(v: Value) -> Result<(), String> {
        let r: Automation = serde_json::from_value(v).map_err(|e| e.to_string())?;
        r.validate(&|w| !matches!(w, Wants::Call("no.call") | Wants::Event("no.event")))
    }

    /// `vehicle.soc` is 45, the setting `zone` is "a", nothing else is known, and it is this time.
    struct Now(Cell<(u32, Day)>);

    impl Now {
        fn at(time: &str, day: Day) -> Self {
            Self(Cell::new((parse_daily(time).unwrap(), day)))
        }
    }

    impl World for Now {
        fn signal(&self, name: &str) -> Option<Value> {
            (name == "vehicle.soc").then(|| json!(45))
        }
        fn setting(&self, key: &str) -> Option<Value> {
            (key == "zone").then(|| json!("a"))
        }
        fn filled(&self, v: &Value) -> Option<Value> {
            slots::fill(v, 1000, &mut |s| Ok(match s.source {
                Source::Signal(n) => self.signal(n).unwrap_or_default(),
                Source::Trigger => json!({"kind": "sentry", "count": "12"}).pointer(&format!("/{}", s.path.join("/"))).cloned().unwrap_or_default(),
                _ => Value::Null,
            }))
            .ok()
        }
        fn clock(&self) -> (u32, Day) {
            self.0.get()
        }
    }

    #[test]
    fn example_from_the_design_document_is_valid() {
        let v = json!({"id": "low-battery", "title": "停车后低电量提醒",
            "on": {"signal": "vehicle.gear", "becomes": "park"},
            "if": [{"signal": "vehicle.soc", "lt": 30}],
            "do": [{"call": "notify.show", "params": {"text": "电量偏低"}}], "cooldown_s": 600});
        check(v.clone()).unwrap();
        // The app gets back what it has written.
        assert_eq!(serde_json::to_value(rule(v.clone())).unwrap(), v);
        let many = with(json!({"on": [{"daily": "07:30", "days": ["mon", "sun"]}, {"every_s": 5}, {"app_start": true}]}));
        assert_eq!(serde_json::to_value(rule(many.clone())).unwrap(), many);
        assert_eq!(serde_json::to_value(rule(with(json!({})))).unwrap(), with(json!({})), "only the app starts it");
    }

    #[test]
    fn each_trigger_is_read_as_what_it_is() {
        let (yes, mon) = (json!(true), [Day::Mon]);
        for (v, want) in [
            (json!({"signal": "vehicle.parked", "becomes": true, "for_s": 600}), When::Signal { name: "vehicle.parked", to: To::Value(&yes), for_s: 600 }),
            (json!({"signal": "community.tires/fl", "falls_below": 2.1}), When::Signal { name: "community.tires/fl", to: To::Below(2.1), for_s: 0 }),
            (json!({"signal": "place.home", "rises_above": 2}), When::Signal { name: "place.home", to: To::Above(2.0), for_s: 0 }),
            (json!({"signal": "vehicle.soc"}), When::Signal { name: "vehicle.soc", to: To::Other, for_s: 0 }),
            (json!({"daily": "07:30"}), When::Daily { minute: 450, days: &[], catch_up_s: 0 }),
            (json!({"daily": "00:00", "days": ["mon"], "catch_up_s": 7200}), When::Daily { minute: 0, days: &mon, catch_up_s: 7200 }),
            (json!({"every_s": 1800}), When::Every { s: 1800 }),
            (json!({"event": "dashcam.changed"}), When::Event("dashcam.changed")),
            (json!({"app_start": true}), When::AppStart),
        ] {
            let r = rule(with(json!({"on": v})));
            assert_eq!(r.starts().collect::<Vec<_>>(), [want], "{v}");
            r.validate(&|_| true).unwrap();
        }
    }

    #[test]
    fn a_signal_starts_a_rule_when_it_gets_there_and_not_while_it_is_there() {
        let (park, drive) = (json!("park"), json!("drive"));
        let to = To::Value(&park);
        assert!(to.happens(&drive, &park) && !to.happens(&park, &park) && !to.happens(&park, &drive));
        assert!(to.lasts(&park, &park) && !to.lasts(&park, &drive));
        let below = To::Below(20.0);
        assert!(below.happens(&json!(20), &json!(19)) && !below.happens(&json!(19), &json!(18)) && !below.happens(&json!(19), &json!(21)));
        assert!(below.lasts(&json!(19), &json!(3.5)) && !below.lasts(&json!(19), &json!(20)) && !below.lasts(&json!(19), &json!("x")));
        let above = To::Above(20.0);
        assert!(above.happens(&json!(20), &json!(20.5)) && !above.happens(&json!(21), &json!(22)) && above.lasts(&json!(21), &json!(22)));
        assert!(To::Other.happens(&drive, &park) && To::Other.lasts(&park, &park) && !To::Other.lasts(&park, &drive));
        assert!(To::Value(&json!(1)).happens(&json!(0), &json!(1.0)));
    }

    #[test]
    fn what_is_not_known_is_neither_true_nor_false() {
        let w = Now::at("12:00", Day::Mon);
        let (yes, no, unknown) = (json!({"signal": "vehicle.soc", "gt": 40}), json!({"setting": "zone", "eq": "b"}), json!({"signal": "vehicle.speed", "lt": 5}));
        let not = |c: &Value| json!({"not": c});
        for (c, want) in [
            (yes.clone(), Some(true)),
            (no.clone(), Some(false)),
            (unknown.clone(), None),
            (not(&yes), Some(false)),
            (not(&no), Some(true)),
            (not(&unknown), None),
            (json!({"any": [no, unknown]}), None),
            (json!({"any": [unknown, yes]}), Some(true)),
            (json!({"any": [no, no]}), Some(false)),
            (json!({"all": [yes, unknown]}), None),
            (json!({"all": [unknown, no]}), Some(false)),
            (json!({"all": [yes, {"any": [no, yes]}]}), Some(true)),
            // Several comparisons in one.
            (json!({"signal": "vehicle.soc", "gt": 40, "lt": 45}), Some(false)),
            (json!({"signal": "vehicle.soc", "eq": 45.0, "ne": 44, "in": [1, 45]}), Some(true)),
            // The other side is looked up as well.
            (json!({"setting": "zone", "in": ["b", "c"]}), Some(false)),
            (json!({"value": 40, "lt": "{{vehicle.soc}}"}), Some(true)),
            (json!({"value": 40, "lt": "{{vehicle.speed}}"}), None),
            (json!({"value": "{{vehicle.soc}}", "in": ["{{vehicle.speed}}", 45]}), Some(true)),
            (json!({"value": "{{vehicle.soc}}", "in": ["{{vehicle.speed}}", 44]}), None),
            // Numbers from websites are often texts.
            (json!({"value": "{{trigger.count}}", "gt": 11.5}), Some(true)),
            (json!({"value": "{{trigger.count}}", "eq": 12}), Some(true)),
            (json!({"value": "{{trigger.count}}", "ne": 12}), Some(false)),
            (json!({"value": "{{trigger.count}}", "eq": "12.0"}), Some(false)),
            (json!({"value": "{{trigger.kind}}", "eq": 12}), Some(false)),
            (json!({"value": "{{trigger.kind}}", "eq": "sentry"}), Some(true)),
            (json!({"value": "{{trigger.kind}}", "gt": 1}), None),
            (json!({"value": "{{trigger.nope}}", "ne": "x"}), None),
        ] {
            let r = rule(with(json!({"if": [c]})));
            r.validate(&|_| true).unwrap_or_else(|e| panic!("{c}: {e}"));
            assert_eq!(all_hold(&r.conditions, &w), want, "{c}");
        }
        assert_eq!(all_hold(&[], &w), Some(true));
    }

    #[test]
    fn a_night_belongs_to_the_day_on_which_it_begins() {
        for (c, at, day, want) in [
            (json!({"after": "22:00", "before": "06:00"}), "22:00", Day::Mon, true),
            (json!({"after": "22:00", "before": "06:00"}), "05:59", Day::Mon, true),
            (json!({"after": "22:00", "before": "06:00"}), "06:00", Day::Mon, false),
            (json!({"after": "22:00", "before": "06:00", "days": ["fri", "sat"]}), "23:00", Day::Fri, true),
            (json!({"after": "22:00", "before": "06:00", "days": ["fri", "sat"]}), "01:00", Day::Sun, true),
            (json!({"after": "22:00", "before": "06:00", "days": ["fri", "sat"]}), "01:00", Day::Fri, false),
            (json!({"after": "22:00", "before": "06:00", "days": ["sun"]}), "01:00", Day::Mon, true),
            (json!({"after": "08:00", "before": "18:00"}), "18:00", Day::Mon, false),
            (json!({"after": "08:00"}), "23:59", Day::Mon, true),
            (json!({"before": "08:00"}), "00:00", Day::Mon, true),
            (json!({"days": ["sat", "sun"]}), "12:00", Day::Sun, true),
            (json!({"days": ["sat", "sun"]}), "12:00", Day::Mon, false),
        ] {
            let r = rule(with(json!({"if": [c]})));
            r.validate(&|_| true).unwrap();
            assert_eq!(all_hold(&r.conditions, &Now::at(at, day)), Some(want), "{c} at {at} on {day:?}");
        }
    }

    #[test]
    fn steps_can_use_what_came_before_them() {
        let v = with(json!({
            "on": {"event": "dashcam.changed"}, "if": [{"value": "{{trigger.what}}", "eq": "event"}],
            "do": [
                {"call": "net.fetch", "params": {"url": "https://a.example/{{now.date}}", "body": "{{trigger.event}}"}, "as": "answer", "on_error": "continue"},
                {"wait_s": 180},
                {"if": [{"value": "{{answer.status}}", "eq": 200}], "wait_until": [{"signal": "place.home", "eq": true}], "timeout_s": 600},
                {"call": "root.run", "params": {"command": "echo \"$1\"", "args": ["{{answer.text|}}"]}}
            ]
        }));
        check(v.clone()).unwrap();
        let r = rule(v.clone());
        assert_eq!(serde_json::to_value(&r).unwrap(), v);
        assert_eq!(r.calls().map(|c| c.0).collect::<Vec<_>>(), ["net.fetch", "root.run"]);
        assert_eq!(r.takes_along().iter().map(|s| s.source).collect::<Vec<_>>(), [Source::Trigger, Source::Now, Source::Step("answer")]);
        assert_eq!((r.signals(), r.conditions().len()), (vec!["place.home"], 3));
        assert!(matches!(r.steps[2].kind(), Ok(Does::WaitUntil(c, 600)) if c.len() == 1));
    }

    #[test]
    fn mistakes_are_named() {
        let step = |s: Value| json!({"do": [{"call": "x", "as": "first"}, s]});
        for (more, what) in [
            (json!({"id": "a b"}), "id"),
            (json!({"title": " "}), "title"),
            (json!({"do": []}), "1 到 100 步"),
            (json!({"If": []}), "If"),
            // A newer EvuiOS would understand it. Doing it without that part would be something else.
            (json!({"on": {"signal": "vehicle.soc", "becomes_not": 1}}), "becomes_not"),
            (json!({"on": {}}), "写一样"),
            (json!({"on": {"signal": "vehicle.soc", "daily": "07:30"}}), "写一样"),
            (json!({"on": {"signal": "vehicle.nope"}}), "vehicle.nope"),
            (json!({"on": {"signal": "vehicle.soc", "falls_below": 1, "rises_above": 2}}), "只写一项"),
            (json!({"on": {"daily": "7:30"}}), "07:30"),
            (json!({"on": {"daily": "24:00"}}), "07:30"),
            (json!({"on": {"daily": "+7:30"}}), "07:30"),
            (json!({"on": {"daily": "07:30", "for_s": 5}}), "和 signal 一起写"),
            (json!({"on": {"every_s": 60, "days": ["mon"]}}), "和 daily 一起写"),
            (json!({"on": {"every_s": 0}}), "every_s"),
            (json!({"on": {"daily": "07:30", "days": ["monday"]}}), "monday"),
            (json!({"on": [{"app_start": true}, {"event": "no.event"}]}), "no.event"),
            (json!({"if": [{"lt": 3}]}), "写一样"),
            (json!({"if": [{"signal": "vehicle.soc"}]}), "和什么比较"),
            (json!({"if": [{"signal": "vehicle.soc", "after": "07:30", "eq": 1}]}), "写一样"),
            (json!({"if": [{"signal": "vehicle.soc", "lt": "20"}]}), "lt 和 gt"),
            (json!({"if": [{"after": "07:30", "eq": 1}]}), "一起写"),
            (json!({"if": [{"after": "07:30", "before": "07:30"}]}), "不能一样"),
            (json!({"if": [{"any": []}]}), "至少要有一个"),
            (json!({"if": [{"not": {"all": [{"signal": "x", "eq": 1}]}}]}), "不认识的信号 x"),
            (json!({"if": [{"value": "{{first.a}}", "eq": 1}]}), "前面没有一步的 as 是 first"),
            (step(json!({"call": "no.call"})), "第 2 步：接口 no.call"),
            (step(json!({"call": "x", "wait_s": 1})), "写一样"),
            (step(json!({"wait_s": 1, "as": "b"})), "和 call 一起写"),
            (step(json!({"wait_until": [{"signal": "vehicle.soc", "gt": 1}]})), "最多等多少秒"),
            (step(json!({"wait_until": [], "timeout_s": 5})), "至少要有一个条件"),
            (step(json!({"call": "x", "as": "first"})), "用过了"),
            (step(json!({"call": "x", "as": "now"})), "不能是"),
            (step(json!({"call": "x", "params": {"a": ["{{second}}"]}, "as": "second"})), "前面没有一步的 as 是 second"),
            (step(json!({"call": "x", "params": {"a": "{{vehicle.nope}}"}})), "不认识 {{vehicle.nope}}"),
            (step(json!({"call": "x", "params": {"{{first}}": 1}})), "名字"),
            (step(json!({"call": "x", "on_error": "retry"})), "retry"),
            (step(json!({"call": "root.run", "params": {"command": "echo {{first.text}}"}})), "请放进 args"),
            (step(json!({"call": "root.run", "params": "{{first.json}}"})), "root.run 的 params 应为 { … }"),
            (step(json!({"call": "x", "params": ["{{first}}"]})), "x 的 params 应为 { … }"),
        ] {
            let e = check(with(more.clone())).unwrap_err();
            assert!(e.contains(what), "{more}: {e}");
        }
    }
}
