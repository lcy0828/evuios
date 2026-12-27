//! Broken and hostile input everywhere it can come from. Nothing may crash, whatever the answer is.

mod common;

use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{DEMO, PAGE, SITE, World, manifest, package};
use evpkg_spec::{Cap, Manifest};
use evuios_api::rules::check;
use evuios_scanner::{Trust, inspect};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

static PANICS: AtomicUsize = AtomicUsize::new(0);

/// The server's own tasks swallow a panic; this does not.
fn watch_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        PANICS.fetch_add(1, Ordering::SeqCst);
        before(i);
    }));
}

/// Repeatable: a failure can be run again.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn spoil(&mut self, whole: &[u8]) -> Vec<u8> {
        let mut v = whole.to_vec();
        for _ in 0..=self.below(6) {
            if v.is_empty() {
                break;
            }
            let i = self.below(v.len());
            match self.below(6) {
                0 => v.truncate(i),
                1 => v[i] = 0,
                2 => v[i] = 0xff,
                3 => {
                    let end = (i + self.below(40)).min(v.len());
                    let piece = v[i..end].to_vec();
                    let at = self.below(v.len());
                    v.splice(at..at, piece);
                }
                4 => {
                    let end = (i + self.below(40)).min(v.len());
                    v.drain(i..end);
                }
                _ => v[i] ^= 1 << self.below(8),
            }
        }
        v
    }

    fn value(&mut self, depth: usize) -> Value {
        match self.below(if depth == 0 { 12 } else { 14 }) {
            0 => Value::Null,
            1 => json!(true),
            2 => json!(-1),
            3 => json!(u64::MAX),
            4 => json!(1e308),
            5 => json!(""),
            6 => json!("../../etc/passwd"),
            7 => json!("é".repeat(self.below(300))),
            8 => json!("%00%zz\u{0}\r\nX: y"),
            9 => json!("https://[::1]:99999/\\@evui.cn"),
            10 => json!(i64::MIN),
            11 => json!("a.b"),
            12 => (0..self.below(4)).map(|_| self.value(depth - 1)).collect(),
            _ => {
                let mut o = json!({});
                for k in ["id", "x", "on"] {
                    o[k] = self.value(depth - 1);
                }
                o
            }
        }
    }
}

#[test]
fn spoiled_packages_and_manifests_are_refused_in_words() {
    let mut m = manifest("community.demo", "1.0.0", "park_only", &["network", "vehicle.state"]);
    m["settings"] = json!([{"control": "text", "key": "n", "title": "n", "default": "1"}]);
    m["automations"] = json!([{
        "id": "a", "title": "t", "cooldown_s": 60,
        "on": [{"signal": "vehicle.gear", "becomes": "park", "for_s": 600}, {"daily": "07:30", "days": ["mon"], "catch_up_s": 60}, {"every_s": 1800}, {"event": "theme.changed"}, {"app_start": true}],
        "if": [{"any": [{"signal": "vehicle.soc", "lt": 30}, {"not": {"setting": "n", "eq": "1"}}]}, {"after": "22:00", "before": "06:00"}],
        "do": [
            {"call": "net.fetch", "params": {"url": "https://example.com/{{setting.n}}", "json": {"battery": "{{vehicle.soc}}"}}, "as": "w", "on_error": "continue"},
            {"wait_until": [{"value": "{{w.json.ok|否}}", "ne": true}], "timeout_s": 30},
            {"wait_s": 5, "if": [{"signal": "vehicle.gear", "eq": "park"}]},
            {"call": "storage.set", "params": {"key": "k", "value": "{{now.date}} {{trigger.kind}}"}},
        ],
    }]);
    m["provides"] = json!({"signals": [{"id": "s", "title": "t", "type": "number", "unit": "%", "min": 0}], "actions": [{"id": "a", "title": "t", "input": {"type": "bool"}, "confirm": "every_time"}, {"id": "b", "title": "t", "input": {"type": "json"}, "confirm": false}]});
    m["accepts"] = json!([{"id": "a", "title": "t", "types": ["text/csv", "image/*"]}]);
    let mut dice = Dice(0x5eed);
    let text = m.to_string();
    // It has to be right before it is spoiled, or everything stops at the first mistake.
    Manifest::parse(text.as_bytes()).unwrap().validate(false, &check).unwrap();
    for _ in 0..20_000 {
        let raw = dice.spoil(text.as_bytes());
        if let Ok(v) = serde_json::from_slice(&raw) {
            let _ = Manifest::warnings(&v);
        }
        if let Ok(m) = Manifest::parse(&raw) {
            let _ = m.validate(false, &check);
            let _ = (m.caps(), m.driving(), m.names("example.com"), m.reason_for(Cap::Network).len());
        }
    }
    // One field after another turned into nonsense, with the rest intact.
    let keys: Vec<String> = m.as_object().unwrap().keys().cloned().collect();
    for _ in 0..200 {
        for k in &keys {
            let mut bad = m.clone();
            bad[k] = dice.value(2);
            if let Ok(x) = Manifest::parse(bad.to_string().as_bytes()) {
                let _ = x.validate(false, &check);
            }
        }
    }
    let packed = package(&m, &[PAGE, ("http/a.js", b"fetch('https://example.org')")]);
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(&packed[..]).read_to_end(&mut tar).unwrap();
    let dir = std::env::temp_dir().join(format!("evuios-garbage-{}", std::process::id()));
    // Some of them claim to be endless.
    let look = |packed: &[u8]| drop(inspect(packed, &dir, Trust::default(), &mut |n| if n > 1 << 20 { Err("太大".into()) } else { Ok(()) }));
    for _ in 0..3_000 {
        look(&dice.spoil(&packed));
        // Behind the checksum of the compression.
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&dice.spoil(&tar)).unwrap();
        look(&z.finish().unwrap());
    }
    std::fs::remove_dir(&dir).expect("nothing is left of any of them");
}

#[tokio::test(flavor = "multi_thread")]
async fn nonsense_over_the_wire_always_gets_an_answer() {
    watch_panics();
    let w = World::new("garbage").await;
    let caps: Vec<&str> = Cap::ALL.iter().map(|c| c.wire()).collect();
    let r = w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &caps), &[PAGE]), 1).await;
    assert_eq!(r["ok"], true, "{r}");
    for c in Cap::ALL {
        for grant in ["while_using", "always"] {
            w.system("app.set_grant", json!({"app_id": DEMO, "cap": c.wire(), "grant": grant})).await;
        }
    }
    let o = w.open(DEMO).await;
    let mut dice = Dice(0xbad);
    let mut answers = std::collections::BTreeMap::<String, u32>::new();

    // Every method there is, with parameters nobody would send.
    for m in evuios_api::METHODS {
        for _ in 0..25 {
            let p = if dice.below(3) == 0 { dice.value(2) } else {
                let mut p = json!({});
                for k in ["key", "value", "path", "url", "id", "title", "body", "text", "minutes", "action", "message", "prefix", "base64", "active", "rule", "name", "at", "in_s", "cap", "caps", "type", "data", "values", "ttl_s", "run", "ok"] {
                    if dice.below(2) == 0 {
                        p[k] = dice.value(1);
                    }
                }
                p
            };
            // Some answers wait for the owner, who is not here. A dropped connection panics in `http`.
            if let Ok(r) = tokio::time::timeout(Duration::from_millis(150), w.call(SITE, &o.token, m.name, p)).await {
                *answers.entry(r["error"]["code"].as_str().unwrap_or("ok").to_owned()).or_default() += 1;
            }
        }
    }
    // Most of it has to get past the permissions, or this test tests nothing.
    let stopped: u32 = ["not_declared", "permission_denied", "owner_declined"].iter().filter_map(|k| answers.get(*k)).sum();
    assert!(stopped * 3 < answers.values().sum::<u32>(), "{answers:?}");

    let good = format!("POST /api/v2/call?s={} HTTP/1.1\r\nHost: {SITE}:{}\r\nContent-Length: 40\r\nCookie: a=b\r\nRange: bytes=0-1\r\n\r\n{{\"id\":\"1\",\"method\":\"x\",\"params\":{{\"a\":1}}}}", o.token, w.port);
    for i in 0..600 {
        let raw = dice.spoil(good.replace("/api/v2/call", ["/api/v2/call", "/", "/api/v2/events", "/icon/%2e%2e", "/phone/x", "/api/v2/media/"][i % 6]).as_bytes());
        let mut s = TcpStream::connect(("127.0.0.1", w.port)).await.unwrap();
        let _ = s.write_all(&raw).await;
        let _ = s.shutdown().await;
        let _ = tokio::time::timeout(Duration::from_millis(50), s.read_to_end(&mut Vec::new())).await;
    }
    assert_eq!(w.get("127.0.0.1", "/healthz").await.status, 200);
    assert_eq!(PANICS.load(Ordering::SeqCst), 0, "something crashed; see above");
}
