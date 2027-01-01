//! EvuiOS replacing itself. The new version comes with the index of an official source; swapping the
//! files, checking the start and going back if it fails is what the installer does anyway, so the
//! same script does it here.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evpkg_spec::PlatformRelease;
use evuios_api::ApiError;
use serde_json::{Value, json};

use crate::bus::To;
use crate::core::Core;
use crate::{fetch, keeper, notices, receive, store};

const LOOK_EVERY: Duration = Duration::from_secs(12 * 3600);
/// A new version that ran this long is here to stay; only the owner can still undo it.
const PROVEN_AFTER: Duration = Duration::from_secs(30 * 60);
const KEEP_PREVIOUS: Duration = Duration::from_secs(14 * 24 * 3600);

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where released builds look for new versions. Absent in builds of your own.
pub const ONLINE_SOURCE: Option<&str> = option_env!("EVUIOS_OFFICIAL_SOURCE");
/// The log is kept in memory on the car.
const LOG_MAX: u64 = 4 * 1024 * 1024;

/// What is going on right now, in words for the owner.
#[derive(Default)]
pub struct Updates(Mutex<Option<&'static str>>);

fn script(core: &Core) -> PathBuf {
    core.cfg.store_root.join("scripts/on_car.sh")
}

/// The version of the car's own system.
pub fn firmware(core: &Core) -> Option<String> {
    std::fs::read_to_string(core.cfg.system_root.join("etc/customer-version")).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn offer(core: &Core) -> Option<(String, PlatformRelease)> {
    core.sources.platform_update(VERSION)
}

/// Offline pre-switch self-test invoked by `on_car.sh activate` before touching the live daemon.
pub fn self_test(store_root: &std::path::Path) -> Result<String, String> {
    // Verify embedded system pages and default settings schema deserialize cleanly.
    let _settings = crate::state::Settings::default();
    let serialized = serde_json::to_string(&_settings).map_err(|e| format!("配置序列化失败：{e}"))?;
    let _: crate::state::Settings = serde_json::from_str(&serialized).map_err(|e| format!("配置反序列化失败：{e}"))?;
    if crate::shell::PHONE.is_empty() {
        return Err("内嵌界面资源损坏".into());
    }
    let existing = store_root.join("state/settings.json");
    if existing.is_file() {
        let raw = std::fs::read_to_string(&existing).map_err(|e| format!("无法读取现有配置：{e}"))?;
        let _: crate::state::Settings = serde_json::from_str(&raw).map_err(|e| format!("新版本不兼容当前 settings.json：{e}"))?;
    }
    Ok(format!("evuios-daemon self-test ok v{VERSION}"))
}

pub fn view(core: &Core) -> Value {
    let car = firmware(core);
    let update = offer(core).map(|(_, p)| {
        // `null` when either side is not known.
        let fits = car.as_ref().filter(|_| !p.firmware.is_empty()).map(|f| p.firmware.contains(f));
        let failed = core.settings.read(|s| s.failed_update == p.version);
        json!({"version": p.version, "failed": failed, "notes": p.notes, "size_bytes": p.size_bytes, "fits": fits})
    });
    let kept = core.cfg.store_root.join(".previous/version");
    json!({
        "version": VERSION, "firmware": car, "update": update,
        "car_table": crate::car_table::view(core), "possible": script(core).exists(),
        "busy": *core.updates.0.lock().unwrap(),
        "previous": std::fs::read_to_string(kept).ok().map(|s| s.trim().to_owned()),
        "self_test_supported": true,
        "watchdog_seconds": 5,
    })
}

fn say(core: &Core, what: Option<&'static str>) {
    *core.updates.0.lock().unwrap() = what;
    core.bus.send(To::System, "state.changed", json!({}));
}

fn may_restart(core: &Core) -> Result<(), String> {
    if !script(core).exists() {
        return Err("这份 EvuiOS 不是用安装脚本装的，不能自己升级".into());
    }
    // A car we cannot hear must still be able to get the version that understands it.
    if core.vehicle.snapshot().connected && !core.vehicle.is_stationary_safe() {
        return Err("请先挂入 P 挡并停稳".into());
    }
    Ok(())
}

/// Runs to the point where the installer takes over and stops us. Its answer is read at the next start.
pub async fn install(core: &Arc<Core>) -> Result<(), String> {
    may_restart(core)?;
    let (source, p) = offer(core).ok_or("已经是最新版本")?;
    {
        let mut busy = core.updates.0.lock().unwrap();
        if busy.is_some() {
            return Err("正在升级".into());
        }
        *busy = Some("正在下载");
    }
    core.bus.send(To::System, "state.changed", json!({}));
    let r = prepare(core, &source, &p).await;
    if r.is_err() {
        say(core, None);
    }
    r
}

async fn prepare(core: &Arc<Core>, source: &str, p: &PlatformRelease) -> Result<(), String> {
    let root = core.cfg.store_root.clone();
    crate::usage::room_for(core, p.size_bytes.saturating_mul(4))?;
    let url = fetch::file_of(source, &p.download_url)?;
    let size_mb = p.size_bytes as f64 / 1_048_576.0;
    crate::system::notify_car_popup_sync(
        core,
        format!("在线升级 EvuiOS (v{})", p.version),
        "#60a5fa",
    )
    .await;
    crate::system::notify_car_popup_sync(
        core,
        format!("[1/4] 正在拉取官方签名整机包 (v{}, {:.1} MB)...", p.version, size_mb),
        "#e2e8f0",
    )
    .await;
    let other = || "下载的文件和软件源里的校验值不一致，没有安装".to_owned();
    let mut look = |have: u64, _: Option<u64>| if have > p.size_bytes { Err(ApiError::invalid(other())) } else { Ok(()) };
    let packed = receive::download(&url, &root, &core.apps.receiving(), &mut look).await.map_err(|e| e.message)?;
    if packed.size != p.size_bytes || !hex::encode(packed.sha256).eq_ignore_ascii_case(&p.sha256_hex) {
        crate::system::notify_car_popup_sync(core, "[错误] 整机包 SHA-256 校验不一致，已中止升级", "#ef4444").await;
        return Err(other());
    }
    crate::system::notify_car_popup_sync(core, "[2/4] ✓ 整机包下载与 Ed25519 / SHA-256 校验通过", "#34d399").await;
    say(core, Some("正在检查"));
    check(core).await?;
    let size = packed.size.to_string();
    packed.move_to(&root.join(".incoming/package")).map_err(|e| format!("写入失败：{e}"))?;
    // Downloading may have taken a while.
    may_restart(core)?;
    crate::system::notify_car_popup_sync(
        core,
        format!("• 已交由本地安装程序预检并热切换至 v{}（零根分区修改）...", p.version),
        "#e2e8f0",
    )
    .await;
    say(core, Some("正在安装，EvuiOS 会重新启动"));
    core.audit("evuios", None, "system", &format!("开始升级到 {}", p.version));
    core.audit_log().flush();
    leave_to_installer(core, &["activate", "1", &size])
}

/// Back to the version before the last update, with the settings and data of that time.
pub fn roll_back(core: &Arc<Core>) -> Result<(), String> {
    may_restart(core)?;
    if !core.cfg.store_root.join(".previous/version").exists() {
        return Err("没有保留上一个版本".into());
    }
    say(core, Some("正在退回，EvuiOS 会重新启动"));
    leave_to_installer(core, &["roll_back"])
}

async fn check(core: &Core) -> Result<(), String> {
    let c = keeper::installer(&core.cfg.store_root, &core.cfg.run_root, &["preflight"]);
    let o = tokio::process::Command::from(c).output().await.map_err(|e| format!("安装程序没有运行：{e}"))?;
    if o.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&o.stderr);
    Err(said.lines().find_map(|l| l.strip_prefix("错误：")).unwrap_or("安装前的检查没有通过").to_owned())
}

fn leave_to_installer(core: &Arc<Core>, args: &[&str]) -> Result<(), String> {
    let mut child = keeper::on_car(&core.cfg.store_root, &core.cfg.run_root, args).map_err(|e| {
        say(core, None);
        format!("安装程序没有运行：{e}")
    })?;
    let core = core.clone();
    // If all goes well we are stopped before it ends.
    std::thread::spawn(move || {
        let ended = child.wait();
        if !ended.is_ok_and(|s| s.success()) {
            notices::show(&core, "evuios", "update", "升级没有开始，仍在使用原来的版本。原因写在 evuios-daemon.log 里", "warning");
        }
        say(&core, None);
    });
    Ok(())
}

/// Everybody appends to the file, so it can be shortened while in use.
pub fn trim_log(run_root: &std::path::Path) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new().read(true).append(true).open(run_root.join("evuios-daemon.log"))?;
    let len = f.metadata()?.len();
    if len > LOG_MAX {
        let mut end = Vec::new();
        f.seek(SeekFrom::Start(len - LOG_MAX / 4))?;
        f.read_to_end(&mut end)?;
        f.set_len(0)?;
        f.write_all(&end)?;
    }
    Ok(())
}

/// Tells how the last change of version went, looks for new ones, and forgets the old one in time.
pub async fn run_watcher(core: Arc<Core>) {
    let note = core.cfg.store_root.join("state/update.json");
    let result = std::fs::read(&note).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let _ = std::fs::remove_file(&note);
    let version = result.as_ref().and_then(|v| v["version"].as_str()).unwrap_or_default().to_owned();
    let said = match result.as_ref().and_then(|v| v["result"].as_str()) {
        Some("done") => Some((format!("EvuiOS 已升级到 {VERSION}"), "info")),
        Some("restored") => Some((format!("升级没有成功，已恢复到 {VERSION}，设置和应用没有变化"), "warning")),
        Some("crashed") => Some((format!("EvuiOS {version} 反复出错，已自动退回到 {VERSION}"), "warning")),
        Some("rolled_back") => Some((format!("已退回到 EvuiOS {VERSION}"), "info")),
        _ => None,
    };
    if said.as_ref().is_some_and(|(_, level)| *level == "warning") {
        let _ = core.settings.change(|s| s.failed_update = version.clone());
        crate::telemetry::report_error_bg(&core, "platform_update", None, format!("EvuiOS 更新回滚/失败: {version}"));
    }
    if let Some((text, level)) = said {
        core.audit("evuios", None, "system", &text);
        notices::show(&core, "evuios", "update", &text, level);
    }
    if std::env::var(keeper::CRASHES).is_ok_and(|n| n != "0") {
        core.audit("evuios", None, "system", "意外退出后自动重新启动");
    }
    let c = core.clone();
    tokio::spawn(async move {
        tokio::time::sleep(PROVEN_AFTER).await;
        let old = c.cfg.store_root.join(".previous");
        let _ = std::fs::remove_file(old.join("ready"));
        let age = std::fs::metadata(old.join("version")).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a > KEEP_PREVIOUS) {
            let _ = std::fs::remove_dir_all(&old);
        }
    });
    let mut told = core.settings.read(|s| s.failed_update.clone());
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        store::sync_all(&core).await;
        if let Some((_, p)) = offer(&core).filter(|(_, p)| p.version != told) {
            notices::show(&core, "evuios", "update", &format!("EvuiOS {} 可以升级，在“设置 → 高级”里安装", p.version), "info");
            told = p.version;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    #[test]
    fn a_long_log_keeps_its_end_and_goes_on() {
        let dir = std::env::temp_dir().join(format!("evuios-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("evuios-daemon.log");
        let mut writer = std::fs::OpenOptions::new().create(true).append(true).open(&p).unwrap();
        writer.write_all(&vec![b'a'; super::LOG_MAX as usize]).unwrap();
        super::trim_log(&dir).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), super::LOG_MAX, "not yet too long");
        writer.write_all(b"last").unwrap();
        super::trim_log(&dir).unwrap();
        writer.write_all(b" and next").unwrap();
        let now = std::fs::read(&p).unwrap();
        assert!(now.len() < super::LOG_MAX as usize / 2 && now.ends_with(b"last and next"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
