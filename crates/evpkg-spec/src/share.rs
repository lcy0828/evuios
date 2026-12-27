//! What one app can hand to another. Apps name a kind of content, never each other.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::site_of;

/// Kinds with a fixed form, checked by EvuiOS so that every receiver can rely on it.
pub const LINK: &str = "evuios/link";
pub const PLACE: &str = "evuios/place";

pub const MAX_ACCEPTS: usize = 64;
const MAX_TYPES: usize = 64;
/// It is in memory until somebody fetches it. A file may be of any size.
pub const MAX_DATA_BYTES: usize = 8 * 1024 * 1024;

/// One thing an app does with content of others (`accepts`), or has for them (`gives`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accept {
    pub id: String,
    /// What will happen, as the owner reads it: "记一笔报销", "在地图上选一个地点".
    pub title: String,
    /// `text/csv`, `image/*`, `evuios/link` or the app's own `vendor/kind`.
    pub types: Vec<String>,
}

impl Accept {
    pub fn takes(&self, kind: &str) -> bool {
        self.types.iter().any(|t| match t.strip_suffix("/*") {
            Some(group) => kind.split_once('/').is_some_and(|(g, _)| g == group),
            None => t == kind,
        })
    }

    /// Could something be of a type both name?
    pub fn meets(&self, other: &Self) -> bool {
        other.types.iter().any(|t| match t.strip_suffix("/*") {
            Some(group) => self.types.iter().any(|u| u.split_once('/').is_some_and(|(g, _)| g == group)),
            None => self.takes(t),
        })
    }

    pub fn check(&self, field: &str) -> Result<(), String> {
        let id_ok = (1..=32).contains(&self.id.len()) && self.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !id_ok {
            return Err(format!("{field} 的 id '{}' 只能用小写字母、数字和 -，最多 32 个字符", self.id));
        }
        if !crate::is_name(&self.title, 16) {
            return Err(format!("{field} 里 {} 的 title 应为 1 到 16 个字，英文字母算半个，不能有“”和【】", self.id));
        }
        if self.types.is_empty() || self.types.len() > MAX_TYPES {
            return Err(format!("{field} 里 {} 的 types 应有 1 到 {MAX_TYPES} 种", self.id));
        }
        match self.types.iter().find(|t| !is_kind(t.strip_suffix("/*").map_or((*t).clone(), |g| format!("{g}/x")).as_str())) {
            Some(bad) => Err(format!("{field} 里的类型 '{bad}' 应为 text/csv、image/* 这样的格式")),
            None => Ok(()),
        }
    }
}

pub fn is_kind(kind: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+-._".contains(&b));
    kind.len() <= 64 && kind.split_once('/').is_some_and(|(a, b)| part(a) && part(b))
}

/// `Err` says what is wrong with it.
pub fn check_data(kind: &str, v: &Value) -> Result<(), String> {
    let text = |k: &str| v[k].as_str().is_some_and(|s| !s.trim().is_empty());
    let within = |k: &str, max: f64| v[k].as_f64().is_some_and(|n| n.abs() <= max);
    match kind {
        LINK if v["url"].as_str().and_then(site_of).is_none() => Err("evuios/link 要有 http:// 或 https:// 开头的网址 url".into()),
        PLACE if !(text("name") && within("latitude", 90.0) && within("longitude", 180.0)) => {
            Err("evuios/place 要有 name、latitude 和 longitude".into())
        }
        LINK | PLACE => Ok(()),
        k if k.starts_with("evuios/") => Err(format!("没有 {k} 这种内容")),
        k if k.starts_with("text/") && !v.is_string() => Err(format!("{k} 的 data 应为文字")),
        _ if v.is_null() => Err("没有内容".into()),
        _ => Ok(()),
    }
}

/// How the owner reads it.
pub fn kind_zh(kind: &str) -> &'static str {
    match kind.split_once('/').unwrap_or(("", "")) {
        ("evuios", "link") => "网址",
        ("evuios", "place") => "地点",
        ("text", "csv") => "表格",
        ("text", _) => "文字",
        ("image", _) => "图片",
        ("video", _) => "视频",
        ("audio", _) => "声音",
        _ => "内容",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn accept(types: &[&str]) -> Accept {
        Accept { id: "a".into(), title: "收下".into(), types: types.iter().map(|t| (*t).into()).collect() }
    }

    #[test]
    fn kinds_match_exactly_or_by_group() {
        let a = accept(&["text/csv", "image/*"]);
        a.check("accepts").unwrap();
        assert!(a.takes("text/csv") && a.takes("image/png") && !a.takes("text/plain") && !a.takes("imagex/png") && !a.takes("image"));
        for bad in ["*/*", "*", "image/", "text", "Text/csv", "a/b/c", "a/*/*", ""] {
            assert!(accept(&[bad]).check("accepts").is_err(), "{bad}");
        }
    }

    #[test]
    fn a_question_finds_whoever_could_answer_it() {
        for (gives, wants, ok) in [
            ("image/*", "image/png", true),
            ("image/png", "image/*", true),
            ("image/*", "image/*", true),
            ("image/png", "image/jpeg", false),
            ("evuios/place", "evuios/link", false),
            ("evuios/place", "evuios/place", true),
        ] {
            assert_eq!(accept(&[gives]).meets(&accept(&["acme/x", wants])), ok, "{gives} {wants}");
        }
    }

    #[test]
    fn known_kinds_have_a_form_receivers_can_rely_on() {
        assert!(check_data(LINK, &json!({"url": "https://example.com/a"})).is_ok());
        assert!(check_data(PLACE, &json!({"name": "家", "latitude": 31.2, "longitude": 121.5})).is_ok());
        assert!(check_data("text/plain", &json!("你好")).is_ok() && check_data("acme/recipe", &json!({"a": 1})).is_ok());
        for (kind, bad) in [
            (LINK, json!({"url": "javascript:alert(1)"})),
            (LINK, json!({"url": "http://127.0.0.1/"})),
            (LINK, json!("https://example.com")),
            (PLACE, json!({"name": "家", "latitude": 91, "longitude": 0})),
            (PLACE, json!({"name": " ", "latitude": 1, "longitude": 0})),
            ("evuios/dream", json!({})),
            ("text/plain", json!(7)),
            ("acme/recipe", json!(null)),
        ] {
            assert!(check_data(kind, &bad).is_err(), "{kind} {bad}");
        }
    }
}
