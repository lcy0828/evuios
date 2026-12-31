//! What apps print, so that developers do not need a shell on the car. Memory only.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;

use serde::Serialize;

const BYTES_PER_APP: usize = 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct LogLine {
    pub at_ms: u64,
    /// `ui`, `plugin` or `system`
    pub from: &'static str,
    pub level: String,
    pub text: String,
}

#[derive(Default)]
pub struct Logs {
    lines: Mutex<BTreeMap<String, (VecDeque<LogLine>, usize)>>,
    /// What need not be said again until the app is installed anew.
    said: Mutex<BTreeMap<String, BTreeSet<String>>>,
}

/// Many programs colour what they print, even where nobody looks at it in a terminal.
fn without_colours(s: &str) -> String {
    let mut parts = s.split("\x1b[");
    let first = parts.next().unwrap_or_default().to_owned();
    // The rest of a command goes up to its first letter.
    let end = |p: &str| p.find(|c: char| matches!(c, '@'..='~')).map_or(p.len(), |i| i + 1);
    parts.fold(first, |out, p| out + &p[end(p)..])
}

/// Long hex strings are almost always tokens of some kind.
fn hide_secrets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut run = String::new();
    for c in s.chars().chain(['\0']) {
        if c.is_ascii_hexdigit() {
            run.push(c);
            continue;
        }
        if run.len() >= 32 {
            out.push_str("[已隐藏]");
        } else {
            out.push_str(&run);
        }
        run.clear();
        if c != '\0' {
            out.push(c);
        }
    }
    out
}

impl Logs {
    pub fn add(&self, app_id: &str, from: &'static str, level: &str, text: &str) {
        let short: String = text.chars().take(4000).collect();
        let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let line = LogLine { at_ms, from, level: level.into(), text: hide_secrets(&without_colours(&short)) };
        let mut g = self.lines.lock().unwrap();
        let (lines, bytes) = g.entry(app_id.into()).or_default();
        *bytes += line.text.len() + 64;
        lines.push_back(line);
        while *bytes > BYTES_PER_APP {
            let Some(old) = lines.pop_front() else { break };
            *bytes -= old.text.len() + 64;
        }
    }

    pub fn after(&self, app_id: &str, at_ms: u64) -> Vec<LogLine> {
        self.lines.lock().unwrap().get(app_id).map(|(l, _)| l.iter().filter(|x| x.at_ms > at_ms).cloned().collect()).unwrap_or_default()
    }

    /// Something about the app's code that would be the same every time.
    pub fn once(&self, app_id: &str, level: &str, text: &str) {
        // It may contain a name of any length that the app made up.
        let text: String = text.chars().take(300).collect();
        let new = {
            let mut g = self.said.lock().unwrap();
            let said = g.entry(app_id.into()).or_default();
            said.len() < 200 && said.insert(text.clone())
        };
        if new {
            self.add(app_id, "system", level, &text);
        }
    }

    pub fn say_again(&self, app_id: &str) {
        self.said.lock().unwrap().remove(app_id);
    }

    pub fn clear(&self, app_id: &str) {
        self.lines.lock().unwrap().remove(app_id);
    }

    pub fn forget_app(&self, app_id: &str) {
        self.say_again(app_id);
        self.lines.lock().unwrap().remove(app_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_hidden_and_old_lines_dropped() {
        let l = Logs::default();
        l.add("a.x", "ui", "info", &format!("token={} ok face", "ab12".repeat(12)));
        assert_eq!(l.after("a.x", 0)[0].text, "token=[已隐藏] ok face");
        l.add("a.y", "native", "info", "\x1b[2m12:30\x1b[0m \x1b[1;32m INFO\x1b[0m [完成] 1\x1b[");
        assert_eq!(l.after("a.y", 0)[0].text, "12:30  INFO [完成] 1");
        for _ in 0..600 {
            l.add("a.x", "ui", "info", &"长".repeat(4000));
        }
        assert!(l.after("a.x", 0).len() < 100);
    }
}
