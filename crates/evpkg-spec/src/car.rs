//! What has to be known about a car's own software to work with it: which build it is, and what its
//! signals are called. This changes with every car update while the rest of EvuiOS does not, so it is
//! data that can be replaced on its own.
//!
//! The rules here are repeated in `qtcar-bridge/car_table.hpp`, which has the last word on the car.
//! What may be done, and only while parked, is decided by code and cannot be widened from here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Everything a signal can be used for. Speed is in miles per hour, as the car itself has it whatever it shows;
/// the display is 0 while it is off.
pub const READS: &[&str] = &["gear", "speed", "soc", "day_mode", "display", "blind_spot", "latitude", "longitude"];
/// Longest text the plugin reads.
pub const TEXT_MAX: usize = 64 * 1024;
const LINE_MAX: usize = 400;
/// In a package. More than enough for what fits into [`TEXT_MAX`].
const FILE_MAX: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CarTable {
    /// Only grows.
    pub version: u32,
    pub cars: Vec<CarModel>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CarModel {
    /// Names of the car software, for people. The plugin goes by the build numbers.
    pub firmware: Vec<String>,
    pub gui: String,
    pub framework: String,
    pub qt: String,
    pub view_size: u32,
    /// Left, top, width, height of our window.
    pub frame: [u32; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wheel: Option<Wheel>,
    /// What it means -> signal names, the first one that exists is used.
    pub reads: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub acts: BTreeMap<String, Act>,
}

/// How the car's own buttons do something.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Act {
    /// Signal and value.
    pub write: [String; 2],
    /// A signal, and what it says when there is nothing left to do: a value, or `&32` for a bit in a number.
    /// Most of the buttons close again what is open, so nothing is written then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<[String; 2]>,
}

/// Where the steering wheel's buttons (and optional volume target struct) are inside the object that manages them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wheel {
    pub next: u32,
    pub prev: u32,
    pub press: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_target: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_source: Option<u32>,
}

/// `VAPI_shiftState`: never the name of a function of some library.
fn is_signal(s: &str) -> bool {
    let known = ["VAPI_", "GUI_", "CD_", "LOC_"].iter().any(|p| s.len() > p.len() && s.starts_with(p));
    known && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_word(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `&32`: which bit has to be set in the number that a signal says.
pub fn bit(s: &str) -> Option<u32> {
    let n = s.strip_prefix('&').filter(|n| n.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()?;
    (n > 0 && n <= i32::MAX as u32).then_some(n)
}

impl CarTable {
    /// From a file in a package. One that breaks any rule is not used at all.
    pub fn read(file: &Path) -> Result<Self, String> {
        let mut text = String::new();
        std::fs::File::open(file).and_then(|f| f.take(FILE_MAX + 1).read_to_string(&mut text)).map_err(|e| e.to_string())?;
        if text.len() as u64 > FILE_MAX {
            return Err("内容太长".into());
        }
        let t: Self = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        t.check().map(|()| t)
    }

    /// Every version of the car's system in it, for people.
    pub fn firmware(&self) -> impl Iterator<Item = &str> {
        self.cars.iter().flat_map(|c| &c.firmware).map(String::as_str)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.version == 0 || self.cars.is_empty() || self.cars.len() > 64 {
            return Err("version 应大于 0，cars 应有 1 到 64 项".into());
        }
        let mut seen = BTreeSet::new();
        for c in &self.cars {
            let name = c.firmware.first().map_or("?", String::as_str);
            c.check().map_err(|e| format!("{name}：{e}"))?;
            if !seen.insert((&c.gui, &c.framework, &c.qt)) {
                return Err(format!("{name}：和另一项的构建编号相同"));
            }
        }
        if self.lines().len() > TEXT_MAX { Err("内容太长".into()) } else { Ok(()) }
    }

    pub fn knows(&self, firmware: &str) -> bool {
        self.firmware().any(|f| f == firmware)
    }

    /// The form the plugin reads. The last line shows that nothing was cut off.
    pub fn lines(&self) -> String {
        let mut o = format!("evuios-car-table 1 {}\n", self.version);
        for c in &self.cars {
            let [x, y, w, h] = c.frame;
            let _ = writeln!(o, "car {} {} {} {} {x} {y} {w} {h}", c.gui, c.framework, c.qt, c.view_size);
            for f in &c.firmware {
                let _ = writeln!(o, "firmware {f}");
            }
            if let Some(b) = &c.wheel {
                if let Some(voice) = b.voice {
                    let _ = writeln!(o, "wheel {} {} {} {voice}", b.next, b.prev, b.press);
                } else {
                    let _ = writeln!(o, "wheel {} {} {}", b.next, b.prev, b.press);
                }
                if let (Some(target), Some(source)) = (b.volume_target, b.volume_source) {
                    let _ = writeln!(o, "wheel_volume {target} {source}");
                }
            }
            for (what, names) in &c.reads {
                let _ = writeln!(o, "read {what} {}", names.join(" "));
            }
            for (action, a) in &c.acts {
                let words: Vec<&str> = a.write.iter().chain(a.done.iter().flatten()).map(String::as_str).collect();
                let _ = writeln!(o, "act {action} {}", words.join(" "));
            }
        }
        o + "end\n"
    }
}

impl CarModel {
    fn check(&self) -> Result<(), String> {
        let hex = |s: &String| s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if ![&self.gui, &self.framework, &self.qt].into_iter().all(hex) {
            return Err("构建编号应为 40 位小写十六进制".into());
        }
        if self.firmware.is_empty() || self.firmware.iter().any(|f| f.is_empty() || f.len() > 40 || f.contains(char::is_whitespace)) {
            return Err("firmware 至少写一个车机系统版本".into());
        }
        if !(256..=65536).contains(&self.view_size) || !self.view_size.is_multiple_of(8) {
            return Err("view_size 应为 256 到 65536，且是 8 的倍数".into());
        }
        let [x, y, w, h] = self.frame;
        if w < 320 || h < 320 || x.max(y).max(w).max(h) > 8192 {
            return Err("frame 超出范围".into());
        }
        if let Some(b) = &self.wheel {
            if [b.next, b.prev, b.press]
                .into_iter()
                .chain(b.voice)
                .chain(b.volume_target)
                .chain(b.volume_source)
                .any(|o| !(8..=16384).contains(&o) || !o.is_multiple_of(8))
            {
                return Err("wheel 的位置应为 8 到 16384，且是 8 的倍数".into());
            }
            match (b.volume_target, b.volume_source) {
                (None, None) => {}
                (Some(t), Some(s)) if s == t.saturating_add(40) => {}
                _ => return Err("wheel.volume_target 与 wheel.volume_source 必须成对出现且相差 40 字节".into()),
            }
        }
        for (what, names) in &self.reads {
            if !is_word(what) || names.is_empty() || names.len() > 4 || !names.iter().all(|n| is_signal(n)) {
                return Err(format!("reads.{what} 应为 1 到 4 个信号名"));
            }
        }
        // Without these two nothing may ever be done, and nobody would know why.
        if let Some(missing) = ["gear", "speed"].iter().find(|k| !self.reads.contains_key(**k)) {
            return Err(format!("缺少 reads.{missing}"));
        }
        for (action, Act { write: [signal, value], done }) in &self.acts {
            if !is_word(action) || !is_signal(signal) || !is_word(value) {
                return Err(format!("acts.{action}.write 应为信号名和要写入的值"));
            }
            if done.as_ref().is_some_and(|[s, v]| !is_signal(s) || !(is_word(v) || bit(v).is_some())) {
                return Err(format!("acts.{action}.done 应为信号名和已经做到时的值"));
            }
            let looked_at = self.acts.values().filter_map(|a| Some(&a.done.as_ref()?[0]));
            if self.reads.values().flatten().chain(looked_at).any(|r| r == signal) {
                return Err(format!("acts.{action} 写入的信号同时用来判断车辆状态"));
            }
        }
        if self.reads.len() + self.acts.len() > 64 { Err("条目太多".into()) } else { Ok(()) }
    }
}

const _: () = assert!(LINE_MAX > 10 + 32 + 4 * 65, "the longest line fits the plugin's buffer");

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn table(change: impl FnOnce(&mut Value)) -> Result<(), String> {
        let mut v = json!({"version": 2, "cars": [{"firmware": ["1.2"], "gui": "a".repeat(40), "framework": "b".repeat(40), "qt": "c".repeat(40),
            "view_size": 2408, "frame": [0, 60, 1920, 1040], "reads": {"gear": ["VAPI_g"], "speed": ["VAPI_s"]}, "acts": {"open_frunk": {"write": ["GUI_f", "Pressed"], "done": ["VAPI_doors", "&16"]}}}]});
        change(&mut v);
        serde_json::from_value::<CarTable>(v).map_err(|e| e.to_string())?.check()
    }

    #[test]
    fn only_plain_names_and_sane_numbers_pass() {
        table(|_| {}).unwrap();
        table(|v| v["cars"][0]["reads"]["something_later"] = json!(["VAPI_x"])).expect("newer plugins may know more");
        let bad: &[(&str, Value)] = &[
            ("/version", json!(0)),
            ("/cars", json!([])),
            ("/cars/0/gui", json!("A".repeat(40))),
            ("/cars/0/firmware", json!([])),
            ("/cars/0/view_size", json!(16)),
            ("/cars/0/view_size", json!(2409)),
            ("/cars/0/frame", json!([0, 0, 9000, 1000])),
            ("/cars/0/reads", json!({"gear": ["VAPI_g"]})),
            ("/cars/0/reads/gear", json!(["system"])),
            ("/cars/0/reads/gear", json!(["VAPI_g\nact x VAPI_y Open"])),
            ("/cars/0/reads/gear", json!([])),
            ("/cars/0/acts/open_frunk/write", json!(["system", "Pressed"])),
            ("/cars/0/acts/open_frunk/write", json!(["GUI_f", "a b"])),
            ("/cars/0/acts/open_frunk/write", json!(["VAPI_g", "P"])),
            ("/cars/0/acts/open_frunk/write", json!(["VAPI_doors", "0"])),
            ("/cars/0/acts/open_frunk/done", json!(["VAPI_doors", "&0"])),
            ("/cars/0/acts/open_frunk/done", json!(["VAPI_doors", "&+5"])),
            ("/cars/0/acts/open_frunk/done", json!(["VAPI_doors", "&9999999999"])),
        ];
        for (at, x) in bad {
            assert!(table(|v| *v.pointer_mut(at).unwrap() = x.clone()).is_err(), "{at} = {x}");
        }
        assert!(table(|v| { let c = v["cars"][0].clone(); v["cars"].as_array_mut().unwrap().push(c) }).unwrap_err().contains("相同"));
    }
}
