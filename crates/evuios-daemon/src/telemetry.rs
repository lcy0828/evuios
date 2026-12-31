//! Opt-in redacted error & diagnostic reporting with 60-second deduplication.
//!
//! Disabled by default. Never uploads VINs, precise coordinates, passwords, tokens, Auth Keys,
//! or PEM private keys.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::bus::To;
use crate::core::Core;
use crate::{fetch, updates};

const DEDUP_WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct ReportDedup {
    last: Mutex<Option<(String, Instant)>>,
}

impl ReportDedup {
    fn check_and_mark(&self, sig: &str) -> bool {
        let mut g = self.last.lock().unwrap();
        let now = Instant::now();
        if let Some((prev, at)) = g.as_ref()
            && prev == sig
            && now.duration_since(*at) < DEDUP_WINDOW
        {
            return false;
        }
        *g = Some((sig.to_owned(), now));
        true
    }
}

static DEDUP: std::sync::OnceLock<ReportDedup> = std::sync::OnceLock::new();

fn dedup() -> &'static ReportDedup {
    DEDUP.get_or_init(ReportDedup::default)
}

fn is_vin_candidate(tok: &str) -> bool {
    if tok.len() != 17 {
        return false;
    }
    let mut has_alpha = false;
    let mut has_digit = false;
    for b in tok.bytes() {
        match b {
            b'0'..=b'9' => has_digit = true,
            b'A'..=b'H' | b'J'..=b'N' | b'P' | b'R'..=b'Z' => has_alpha = true,
            _ => return false,
        }
    }
    has_alpha && has_digit
}

/// Scrub private keys, credentials, Tailscale auth keys, VINs, and long hex secrets from diagnostic logs.
pub fn redact_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_pem_key = false;
    for line in input.lines() {
        if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
            in_pem_key = true;
            out.push_str("[PRIVATE_KEY_REDACTED]\n");
            continue;
        }
        if in_pem_key {
            if line.contains("-----END ") && line.contains("PRIVATE KEY-----") {
                in_pem_key = false;
            }
            continue;
        }
        out.push_str(&redact_line(line));
        out.push('\n');
    }
    if !input.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

fn redact_line(line: &str) -> String {
    const SENSITIVE_KEYS: &[&str] = &[
        "password",
        "passcode",
        "temp_pwd",
        "auth_key",
        "authkey",
        "bridge_token",
        "token",
        "authorization",
        "secret",
        "cookie",
        "psk",
        "tskey-",
    ];
    let mut result = String::with_capacity(line.len());
    let mut words = line.split_inclusive(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '{' | '}' | '[' | ']'));
    while let Some(chunk) = words.next() {
        let lower = chunk.to_ascii_lowercase();
        if lower.contains("tskey-") {
            result.push_str("[TSKEY_REDACTED] ");
            continue;
        }
        if let Some(sep_idx) = chunk.find(['=', ':']) {
            let key_part = chunk[..sep_idx].trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            let key_lower = key_part.to_ascii_lowercase();
            let sep = chunk.as_bytes()[sep_idx] as char;
            let rest = &chunk[sep_idx + 1..];
            let val_trimmed = rest.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            let sensitive_key = SENSITIVE_KEYS.iter().any(|k| key_lower.ends_with(k) || key_lower == *k);
            let sensitive_val = is_vin_candidate(val_trimmed)
                || (val_trimmed.len() >= 32 && val_trimmed.bytes().all(|b| b.is_ascii_hexdigit()));
            if sensitive_key || sensitive_val {
                result.push_str(&chunk[..=sep_idx]);
                let trailing_ws: String = rest
                    .chars()
                    .rev()
                    .take_while(|c| c.is_whitespace() || matches!(c, ',' | ';' | '}' | ']'))
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                if sensitive_key && sep == ':' && rest.trim().is_empty() {
                    result.push_str(" [REDACTED] ");
                    let _ = words.next();
                } else if is_vin_candidate(val_trimmed) && !sensitive_key {
                    result.push_str("[VIN_REDACTED]");
                    result.push_str(&trailing_ws);
                } else {
                    result.push_str("[REDACTED]");
                    result.push_str(&trailing_ws);
                }
                continue;
            }
        }
        // Scrub standalone 17-char VINs and >=32-char hex tokens while preserving punctuation.
        let trimmed = chunk.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if is_vin_candidate(trimmed) {
            result.push_str(&chunk.replacen(trimmed, "[VIN_REDACTED]", 1));
        } else if trimmed.len() >= 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            result.push_str(&chunk.replacen(trimmed, "[HEX_REDACTED]", 1));
        } else {
            result.push_str(chunk);
        }
    }
    result
}

pub fn resolve_endpoint(core: &Core) -> Option<String> {
    if let Some(custom) = core
        .settings
        .read(|s| s.telemetry.endpoint_override.clone())
        .map(|u| u.trim().to_owned())
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
    {
        return Some(custom);
    }
    let official_url = core
        .sources
        .list()
        .into_iter()
        .find(|s| s.official && (s.url.starts_with("https://") || s.url.starts_with("http://")))
        .map(|s| s.url)
        .or_else(|| updates::ONLINE_SOURCE.map(str::to_owned))?;
    let root = fetch::site_root(&official_url);
    if root.starts_with("https://") || root.starts_with("http://") {
        Some(format!("{root}/api/v2/telemetry/error-report"))
    } else {
        None
    }
}

fn read_tail_redacted(path: &Path, max_lines: usize, max_bytes: usize) -> String {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    let joined = lines[start..].join("\n");
    let redacted = redact_text(&joined);
    if redacted.len() > max_bytes {
        redacted.chars().rev().take(max_bytes).collect::<String>().chars().rev().collect()
    } else {
        redacted
    }
}

pub fn view(core: &Core) -> Value {
    let cfg = core.settings.read(|s| s.telemetry.clone());
    json!({
        "auto_error_report": cfg.auto_error_report,
        "endpoint_override": cfg.endpoint_override,
        "resolved_endpoint": resolve_endpoint(core),
    })
}

pub fn build_payload(core: &Core, source: &str, app_id: Option<&str>, error_msg: &str) -> Value {
    let snap = crate::car_system::collect_system_snapshot(&core.cfg.store_root, &core.cfg.system_root);
    let apps: Vec<String> = core
        .apps
        .snapshot()
        .apps
        .values()
        .map(|a| format!("{}@{}", a.manifest().app_id, a.manifest().version))
        .collect();
    let daemon_log = read_tail_redacted(&core.cfg.run_root.join("evuios-daemon.log"), 30, 3072);
    let app_log = app_id
        .map(|id| {
            let lines = core.logs.after(id, 0);
            let start = lines.len().saturating_sub(20);
            redact_text(
                &lines[start..]
                    .iter()
                    .map(|l| format!("[{}] {}", l.from, l.text))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        })
        .unwrap_or_default();

    json!({
        "schema": "evuios-diag/v1",
        "evuios_version": updates::VERSION,
        "firmware": updates::firmware(core),
        "source": source,
        "app_id": app_id,
        "error": redact_text(error_msg),
        "disk_free_gb": snap.app_disk.free_gb,
        "mem_used_gb": snap.mem_used_gb,
        "mem_total_gb": snap.mem_total_gb,
        "cpu_temp_c": snap.cpu_temp_c,
        "installed_apps": apps,
        "daemon_log": daemon_log,
        "app_log": app_log,
    })
}

/// Send a redacted diagnostic snapshot. Respects opt-in setting and 60s dedup unless `force == true`.
pub async fn send_report(
    core: &Arc<Core>,
    source: &str,
    app_id: Option<&str>,
    error_msg: &str,
    force: bool,
) -> Result<Value, String> {
    if !force && !core.settings.read(|s| s.telemetry.auto_error_report) {
        return Ok(json!({"skipped": true, "reason": "disabled", "message": "遇错自动上报未开启"}));
    }
    let sig_input = format!("{source}|{}|{}", app_id.unwrap_or(""), &error_msg[..error_msg.len().min(120)]);
    let sig = hex::encode(Sha256::digest(sig_input.as_bytes()));
    if !force && !dedup().check_and_mark(&sig) {
        return Ok(json!({"skipped": true, "reason": "deduplicated", "message": "60 秒内相同错误已上报"}));
    }
    let payload = build_payload(core, source, app_id, error_msg);
    let Some(endpoint) = resolve_endpoint(core) else {
        return Err("尚未配置官方软件源或自定义诊断上报地址".into());
    };
    if core.cfg.dev {
        core.audit("evuios", None, "system", &format!("模拟环境已生成脱敏诊断报告（目标 {endpoint}）"));
        return Ok(json!({"sent": true, "simulated": true, "endpoint": endpoint, "message": "模拟环境：已生成脱敏诊断快照（未外发）", "preview": payload}));
    }
    let mut headers = BTreeMap::new();
    headers.insert("Content-Type".into(), "application/json".into());
    let req = fetch::AppRequest {
        url: endpoint.clone(),
        method: Some("POST".into()),
        headers,
        body: Some(payload.to_string()),
        ..fetch::AppRequest::default()
    };
    let reply = fetch::send_owner_with_cf_fallback(req).await.map_err(|e| e.message)?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("诊断上报服务端返回 HTTP {}", reply.status));
    }
    core.audit("evuios", None, "system", "已上传脱敏诊断日志");
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({"sent": true, "endpoint": endpoint, "message": "脱敏诊断快照已上报"}))
}

/// Fire-and-forget background error report when opt-in is enabled.
pub fn report_error_bg(core: &Arc<Core>, source: &'static str, app_id: Option<String>, error_msg: String) {
    if !core.settings.read(|s| s.telemetry.auto_error_report) {
        return;
    }
    let c = core.clone();
    tokio::spawn(async move {
        let _ = send_report(&c, source, app_id.as_deref(), &error_msg, false).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_vins_passwords_tokens_and_private_keys() {
        let raw = "VIN LRW3E7FA9NC123456 failed\npassword=SuperSecret123! token: abcdef123456\n-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhki\n-----END PRIVATE KEY-----\nauth=tskey-auth-k1234567890 hex=0123456789abcdef0123456789abcdef";
        let clean = redact_text(raw);
        assert!(!clean.contains("LRW3E7FA9NC123456"));
        assert!(clean.contains("[VIN_REDACTED]"));
        assert!(!clean.contains("SuperSecret123!"));
        assert!(!clean.contains("MIIEvQIBADANBgkqhki"));
        assert!(clean.contains("[PRIVATE_KEY_REDACTED]"));
        assert!(!clean.contains("tskey-auth-k1234567890"));
        assert!(!clean.contains("0123456789abcdef0123456789abcdef"));
    }
}
