//! Curated Tesla engineering & scene modes + pure-Rust event-driven wake-maintain reconciler.
//!
//! Zero rootfs patching, zero bash polling: reads and writes in-memory DataValues directly over
//! `evuios-vehicle` (`com.tesla.Debug`), tracks prior values in the crash-safe restore ledger,
//! detects S3 suspend/resume via `CLOCK_BOOTTIME - CLOCK_MONOTONIC`, watches `QtCar` process
//! restarts via `/proc`, and reacts instantaneously to live gear changes for passenger play and
//! showroom auto-off.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evuios_vehicle::{Gear, Outcome};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::bus::To;
use crate::core::Core;
use crate::notices;
use crate::state::{ModePersistPolicy, PersistedModeEntry};

/// Ledger owner label for all mode-driven writes so they remain cleanly distinguishable and
/// atomically restorable via `modes.exit_all` or `system.restore_car`.
pub const MODE_OWNER: &str = "evuios:mode";

/// Minimum jump (milliseconds) between `CLOCK_BOOTTIME` and `CLOCK_MONOTONIC` indicating an S3
/// suspend/resume cycle.
const S3_JUMP_THRESHOLD_MS: i64 = 3_000;
/// Stepped reconcile delays after S3 wake, `QtCar` reload, or vehicle reconnect so we wait out
/// `CenterDisplay`'s own boot/wake defaults without fighting manual owner exits every minute.
const WAKE_STEP_DELAYS_S: &[u64] = &[2, 6, 15];
/// Low-battery auto-off threshold (%) for Showroom Mode (prevents draining the battery).
const SHOWROOM_MIN_SOC: u8 = 20;
/// 24-hour wake-maintain lease duration (seconds).
const HOURS_24_S: u64 = 24 * 3600;
/// Light re-check interval while `passenger_play` is active and the vehicle is not in Park.
const PASSENGER_DRIVING_RECHECK: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug)]
pub struct ModeSpec {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    /// `"engineering"`, `"scene"`, or `"danger"`.
    pub group: &'static str,
    /// `"bool"` or `"service_level"`.
    pub kind: &'static str,
    /// Whether this mode can opt into wake-maintain (`Hours24` / `Always`).
    pub persistable: bool,
    /// Whether enabling requires Park (`P`) gear (disabling is always allowed).
    pub park_only_enable: bool,
    /// Whether enabling requires being on the car screen (disabling is allowed remotely too).
    pub in_car_only_enable: bool,
    /// Whether enabling requires explicit red confirmation (`confirmed: true`).
    pub requires_confirm: bool,
    /// Primary DataValue signal read to detect current on-car state.
    pub primary_signal: &'static str,
}

pub const MODE_SPECS: &[ModeSpec] = &[
    ModeSpec {
        id: "service_mode",
        title: "服务模式",
        subtitle: "标准服务模式或 Service Mode Plus（含 Odin service-ui 工程界面）",
        group: "engineering",
        kind: "service_level",
        persistable: true,
        park_only_enable: false,
        in_car_only_enable: false,
        requires_confirm: false,
        primary_signal: "GUI_serviceMode",
    },
    ModeSpec {
        id: "passenger_play",
        title: "副驾行车娱乐",
        subtitle: "放行行车期间游戏、剧院与浏览器视频限制，不同地域法规请由车主自行判断",
        group: "engineering",
        kind: "bool",
        persistable: true,
        park_only_enable: false,
        in_car_only_enable: false,
        requires_confirm: false,
        primary_signal: "GUI_arcadePassengerPlayAllowed",
    },
    ModeSpec {
        id: "developer_mode",
        title: "原车开发者模式",
        subtitle: "启用原车界面开发者选项（GUI_developerMode）",
        group: "engineering",
        kind: "bool",
        persistable: true,
        park_only_enable: false,
        in_car_only_enable: false,
        requires_confirm: false,
        primary_signal: "GUI_developerMode",
    },
    ModeSpec {
        id: "debug_tools",
        title: "诊断与调试菜单",
        subtitle: "显示原车隐藏诊断工具菜单（GUI_debugToolsMenu）",
        group: "engineering",
        kind: "bool",
        persistable: true,
        park_only_enable: false,
        in_car_only_enable: false,
        requires_confirm: false,
        primary_signal: "GUI_debugToolsMenu",
    },
    ModeSpec {
        id: "das_debug",
        title: "辅助驾驶调试图层",
        subtitle: "叠加显示 DAS 感知调试信息，不改变辅助驾驶能力",
        group: "engineering",
        kind: "bool",
        persistable: true,
        park_only_enable: false,
        in_car_only_enable: false,
        requires_confirm: false,
        primary_signal: "GUI_dasDebugOn",
    },
    ModeSpec {
        id: "chromium_logs",
        title: "浏览器调试日志",
        subtitle: "开启原车 Chromium 调试日志输出（日志可能包含网页信息）",
        group: "engineering",
        kind: "bool",
        persistable: true,
        park_only_enable: false,
        in_car_only_enable: false,
        requires_confirm: false,
        primary_signal: "GUI_chromiumDebugLogsEnabled",
    },
    ModeSpec {
        id: "mode_007",
        title: "007 潜艇彩蛋",
        subtitle: "将车辆模型切换为 007 潜艇造型（视固件支持）",
        group: "engineering",
        kind: "bool",
        persistable: true,
        park_only_enable: false,
        in_car_only_enable: false,
        requires_confirm: false,
        primary_signal: "GUI_007Mode",
    },
    ModeSpec {
        id: "showroom_mode",
        title: "展厅常亮模式",
        subtitle: "驻车时保持中控屏幕常亮；挂离 P 挡或电量 ≤ 20% 自动关闭，不做休眠保持",
        group: "scene",
        kind: "bool",
        persistable: false,
        park_only_enable: false,
        in_car_only_enable: false,
        requires_confirm: false,
        primary_signal: "GUI_showroomMode",
    },
    ModeSpec {
        id: "screen_cleaning",
        title: "屏幕清洁黑屏",
        subtitle: "临时黑屏防误触以便擦拭；长按屏幕中央「退出清洁模式」约 3 秒或在手机端退出",
        group: "scene",
        kind: "bool",
        persistable: false,
        park_only_enable: true,
        in_car_only_enable: true,
        requires_confirm: false,
        primary_signal: "GUI_screenCleaningMode",
    },
    ModeSpec {
        id: "factory_mode",
        title: "临时工厂模式",
        subtitle: "仅改内存变量不碰 EEPROM；开启前先校验防限速覆盖生效，QtCar 将黑屏重载约 5 秒，可从顶栏或手机随时退出",
        group: "danger",
        kind: "bool",
        persistable: false,
        park_only_enable: true,
        in_car_only_enable: true,
        requires_confirm: true,
        primary_signal: "GUI_factoryMode",
    },
];

pub fn find_spec(id: &str) -> Option<&'static ModeSpec> {
    MODE_SPECS.iter().find(|s| s.id == id)
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ActiveModeSummary {
    pub any_active: bool,
    pub factory_active: bool,
    pub primary_label: Option<String>,
    pub primary_tone: &'static str,
    pub active_ids: Vec<String>,
    pub active_titles: Vec<String>,
    pub persisted_count: usize,
}

#[derive(Default)]
struct Inner {
    /// Active modes turned on during this session (`mode_id -> active value`).
    runtime_active: BTreeMap<String, String>,
    last_s3_delta_ms: Option<i64>,
    last_qtcar_sig: Option<String>,
    last_reconcile_at: Option<u64>,
    last_wake_reason: Option<String>,
    s3_wake_count: u64,
    reconcile_count: u64,
}

pub struct ModeKeeper {
    inner: Mutex<Inner>,
    pub wake: Notify,
}

impl Default for ModeKeeper {
    fn default() -> Self {
        Self { inner: Mutex::new(Inner::default()), wake: Notify::new() }
    }
}

impl ModeKeeper {
    /// Summarize currently active modes for the top status bar and Home dashboard.
    pub fn active_summary(&self, core: &Core) -> ActiveModeSummary {
        let now = core.now();
        let persisted = active_persisted_entries(core, now);
        let rt = self.inner.lock().unwrap().runtime_active.clone();

        let mut active_ids = Vec::new();
        let mut active_titles = Vec::new();
        for spec in MODE_SPECS {
            let is_on = rt.get(spec.id).is_some_and(|v| is_active_value(spec, v))
                || persisted.get(spec.id).is_some_and(|e| is_active_value(spec, &e.value));
            if is_on {
                active_ids.push(spec.id.to_owned());
                active_titles.push(spec.title.to_owned());
            }
        }
        let factory_active = active_ids.iter().any(|id| id == "factory_mode");
        let (primary_label, primary_tone) = if factory_active {
            (Some("工厂模式".into()), "danger")
        } else if active_ids.iter().any(|id| id == "service_mode") {
            let plus = rt.get("service_mode").map(String::as_str) == Some("plus")
                || persisted.get("service_mode").map(|e| e.value.as_str()) == Some("plus");
            (Some(if plus { "服务+".into() } else { "服务模式".into() }), "warning")
        } else if active_ids.iter().any(|id| id == "showroom_mode") {
            (Some("展厅常亮".into()), "warning")
        } else if active_ids.iter().any(|id| id == "screen_cleaning") {
            (Some("屏幕清洁".into()), "warning")
        } else if !active_ids.is_empty() {
            (
                Some(if active_ids.len() == 1 {
                    short_bar_label(&active_ids[0]).to_owned()
                } else {
                    format!("工程({})", active_ids.len())
                }),
                "warning",
            )
        } else {
            (None, "neutral")
        };

        ActiveModeSummary {
            any_active: !active_ids.is_empty(),
            factory_active,
            primary_label,
            primary_tone,
            active_ids,
            active_titles,
            persisted_count: persisted.len(),
        }
    }

    pub fn is_runtime_active(&self, id: &str) -> bool {
        self.inner.lock().unwrap().runtime_active.contains_key(id)
    }

    pub fn record_s3_wake(&self, reason: &str) {
        let mut g = self.inner.lock().unwrap();
        g.s3_wake_count += 1;
        g.last_wake_reason = Some(reason.into());
    }
}

fn short_bar_label(id: &str) -> &'static str {
    match id {
        "passenger_play" => "副驾娱乐",
        "developer_mode" => "开发者",
        "debug_tools" => "调试菜单",
        "das_debug" => "DAS调试",
        "chromium_logs" => "网页日志",
        "mode_007" => "007彩蛋",
        _ => "工程模式",
    }
}

fn is_active_value(spec: &ModeSpec, val: &str) -> bool {
    match spec.kind {
        "service_level" => matches!(val, "std" | "plus"),
        _ => val == "true",
    }
}

/// Difference in milliseconds between `CLOCK_BOOTTIME` (advances during S3 suspend) and
/// `CLOCK_MONOTONIC` (pauses during S3 suspend). Immune to NTP wall-clock shifts.
#[cfg(target_os = "linux")]
pub fn s3_suspend_delta_ms() -> i64 {
    unsafe {
        let mut tb: libc::timespec = std::mem::zeroed();
        let mut tm: libc::timespec = std::mem::zeroed();
        if libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut tb) != 0 {
            return 0;
        }
        if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut tm) != 0 {
            return 0;
        }
        #[allow(clippy::unnecessary_cast)]
        let b_ms = (tb.tv_sec as i64).saturating_mul(1000).saturating_add((tb.tv_nsec / 1_000_000) as i64);
        #[allow(clippy::unnecessary_cast)]
        let m_ms = (tm.tv_sec as i64).saturating_mul(1000).saturating_add((tm.tv_nsec / 1_000_000) as i64);
        b_ms.saturating_sub(m_ms)
    }
}

#[cfg(not(target_os = "linux"))]
pub fn s3_suspend_delta_ms() -> i64 {
    0
}

/// Pure function to evaluate whether the `CLOCK_BOOTTIME - CLOCK_MONOTONIC` difference indicates
/// an S3 wake transition since the previous sample.
pub fn detect_s3_jump(prev: Option<i64>, current: i64) -> Option<i64> {
    let p = prev?;
    let jump = current.saturating_sub(p);
    (jump >= S3_JUMP_THRESHOLD_MS).then_some(jump)
}

/// Read `/proc` directly (zero `fork` / zero `pgrep`) to identify the live `QtCar` process and its
/// kernel boot-relative start time (`pid:starttime`).
pub fn detect_qtcar_signature(system_root: &Path) -> Option<String> {
    let proc_dir = system_root.join("proc");
    let entries = fs::read_dir(proc_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else { continue };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let cmdline = match fs::read(entry.path().join("cmdline")) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let is_qtcar = cmdline
            .split(|&b| b == 0)
            .filter(|part| !part.is_empty())
            .any(|part| {
                let s = String::from_utf8_lossy(part);
                s == "QtCar" || s.ends_with("/QtCar")
            });
        if !is_qtcar {
            continue;
        }
        let starttime = fs::read_to_string(entry.path().join("stat"))
            .ok()
            .and_then(|stat| {
                let after_comm = stat.rsplit_once(')')?.1;
                // Field 22 in /proc/pid/stat is the 20th whitespace-separated field after `)`.
                after_comm.split_whitespace().nth(19).map(str::to_owned)
            })
            .unwrap_or_default();
        return Some(format!("{pid_str}:{starttime}"));
    }
    None
}

fn sv_service_ui(system_root: &Path, up: bool) {
    let sv = system_root.join("usr/bin/sv");
    let svc_dir = system_root.join("etc/sv/service-ui");
    if !sv.is_file() || !svc_dir.is_dir() {
        return;
    }
    let arg = if up { "up" } else { "down" };
    let _ = Command::new(sv).args([arg, "service-ui"]).output();
}

fn active_persisted_entries(core: &Core, now: u64) -> BTreeMap<String, PersistedModeEntry> {
    core.settings.read(|s| {
        s.car_modes
            .iter()
            .filter(|(id, entry)| {
                find_spec(id).is_some_and(|spec| spec.persistable && is_active_value(spec, &entry.value))
                    && entry.policy != ModePersistPolicy::Session
                    && entry.expires_at.is_none_or(|exp| exp > now)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

/// Remove any expired `Hours24` entries from `settings.car_modes`, returning the expired mode IDs.
pub fn take_expired_ids(core: &Core) -> Vec<String> {
    let now = core.now();
    let mut expired = Vec::new();
    let _ = core.settings.change(|s| {
        s.car_modes.retain(|id, entry| {
            let valid = find_spec(id).is_some_and(|spec| spec.persistable && is_active_value(spec, &entry.value))
                && entry.policy != ModePersistPolicy::Session
                && entry.expires_at.is_none_or(|exp| exp > now);
            if !valid {
                expired.push(id.clone());
            }
            valid
        });
    });
    expired
}

pub fn prune_expired(core: &Core) -> usize {
    take_expired_ids(core).len()
}

fn mode_signal_keys(id: &str) -> &'static [&'static str] {
    match id {
        "service_mode" => &["GUI_serviceMode", "GUI_serviceModePlus"],
        "passenger_play" => &[
            "FEATURE_disablePassengerPlay",
            "FEATURE_ignorePassengerPlaySeatSensor",
            "GUI_arcadePassengerPlayAllowed",
            "GUI_theaterIsLimitedToAudioOnly",
            "GUI_rearTheaterIsLimitedToAudioOnly",
            "GUI_browserIsLimitedToAudioOnly",
        ],
        "factory_mode" => &["GUI_factoryMode", "GUI_factoryModeLimitOverride"],
        _ => find_spec(id)
            .map(|s| std::slice::from_ref(&s.primary_signal))
            .unwrap_or(&[]),
    }
}

fn release_mode_keys(core: &Core, id: &str) {
    for &k in mode_signal_keys(id) {
        core.vehicle.release_key(k);
    }
}

fn dv_bool(readings: &BTreeMap<String, Option<String>>, key: &str) -> Option<bool> {
    let raw = readings.get(key)?.as_deref()?;
    match raw.trim() {
        "true" | "True" | "1" | "On" => Some(true),
        "false" | "False" | "0" | "Off" => Some(false),
        _ => None,
    }
}

async fn read_mode_signals(core: &Core) -> BTreeMap<String, Option<String>> {
    if !core.vehicle.is_connected() {
        return BTreeMap::new();
    }
    let names: Vec<String> = [
        "GUI_serviceMode",
        "GUI_serviceModePlus",
        "GUI_developerMode",
        "GUI_debugToolsMenu",
        "GUI_dasDebugOn",
        "GUI_chromiumDebugLogsEnabled",
        "GUI_showroomMode",
        "GUI_screenCleaningMode",
        "GUI_arcadePassengerPlayAllowed",
        "FEATURE_disablePassengerPlay",
        "FEATURE_ignorePassengerPlaySeatSensor",
        "GUI_theaterIsLimitedToAudioOnly",
        "GUI_rearTheaterIsLimitedToAudioOnly",
        "GUI_browserIsLimitedToAudioOnly",
        "GUI_007Mode",
        "GUI_factoryMode",
        "GUI_factoryModeLimitOverride",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    match core.vehicle.raw_read(&names).await {
        Ok(list) => list.into_iter().map(|r| (r.name, r.value)).collect(),
        Err(_) => BTreeMap::new(),
    }
}

fn parse_bool_val(v: &Value) -> Result<bool, String> {
    if let Some(b) = v.as_bool() {
        return Ok(b);
    }
    match v.as_str() {
        Some("true" | "on" | "1") => Ok(true),
        Some("false" | "off" | "0") => Ok(false),
        _ => Err("参数 value 应为布尔值".into()),
    }
}

fn parse_policy(v: &Value) -> Result<Option<ModePersistPolicy>, String> {
    if v.is_null() {
        return Ok(None);
    }
    match v.as_str() {
        Some("session") => Ok(Some(ModePersistPolicy::Session)),
        Some("hours24" | "24h") => Ok(Some(ModePersistPolicy::Hours24)),
        Some("always") => Ok(Some(ModePersistPolicy::Always)),
        _ => Err("policy 仅支持 session、hours24 或 always".into()),
    }
}

fn outcome_err(label: &str, outcome: &Outcome) -> String {
    match outcome {
        Outcome::Offline => format!("{label}失败：当前未连接到车机总线"),
        Outcome::Timeout => format!("{label}超时：车机没有及时回应"),
        Outcome::Rejected { reason } if reason == "interlock_not_parked" => "请先挂入 P 挡并停稳".into(),
        Outcome::Rejected { reason } if reason == "firmware_unsupported" => "当前车机处于只读基础模式，不支持写入车辆信号".into(),
        Outcome::Rejected { reason } => format!("{label}被车机拒绝（{reason}）"),
        Outcome::Confirmed | Outcome::Written => String::new(),
    }
}

async fn write_mode_dv(core: &Core, key: &str, value: &str, require_park: bool) -> Result<Option<String>, String> {
    let r = core.vehicle.raw_write_direct(MODE_OWNER, key, value, require_park).await;
    match r.outcome {
        Outcome::Confirmed | Outcome::Written => Ok(r.now),
        other => Err(outcome_err(&format!("写入 {key}"), &other)),
    }
}

async fn apply_passenger_play(core: &Core, enable: bool, driving: bool) -> Result<(), String> {
    if enable {
        let pairs = [
            ("FEATURE_disablePassengerPlay", "false"),
            ("FEATURE_ignorePassengerPlaySeatSensor", "true"),
            ("GUI_arcadePassengerPlayAllowed", "true"),
            ("GUI_theaterIsLimitedToAudioOnly", "false"),
            ("GUI_rearTheaterIsLimitedToAudioOnly", "false"),
            ("GUI_browserIsLimitedToAudioOnly", "false"),
        ];
        let mut any_ok = false;
        let mut first_err = None;
        for (k, v) in pairs {
            match write_mode_dv(core, k, v, false).await {
                Ok(_) => any_ok = true,
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !any_ok {
            return Err(first_err.unwrap_or_else(|| "写入副驾娱乐信号失败".into()));
        }
    } else {
        let _ = write_mode_dv(core, "GUI_arcadePassengerPlayAllowed", "false", false).await;
        let _ = write_mode_dv(core, "FEATURE_ignorePassengerPlaySeatSensor", "false", false).await;
        let _ = write_mode_dv(core, "FEATURE_disablePassengerPlay", "true", false).await;
        if driving {
            let _ = write_mode_dv(core, "GUI_theaterIsLimitedToAudioOnly", "true", false).await;
            let _ = write_mode_dv(core, "GUI_rearTheaterIsLimitedToAudioOnly", "true", false).await;
            let _ = write_mode_dv(core, "GUI_browserIsLimitedToAudioOnly", "true", false).await;
        }
        release_mode_keys(core, "passenger_play");
    }
    Ok(())
}

/// Apply one mode change from Settings, StatusBar, or remote phone (exits are always permitted
/// remotely so the owner can never get locked inside Factory Mode or Screen Cleaning Mode).
pub async fn set_mode(
    core: &Arc<Core>,
    id: &str,
    value: &Value,
    policy_val: &Value,
    confirmed: bool,
    in_car: bool,
) -> Result<Value, String> {
    let spec = find_spec(id).ok_or_else(|| format!("没有这个模式：{id}"))?;
    let desired = match spec.kind {
        "service_level" => {
            let s = value.as_str().ok_or("服务模式应为 off、std 或 plus")?;
            if !matches!(s, "off" | "std" | "plus") {
                return Err("服务模式仅支持 off、std 或 plus".into());
            }
            s.to_owned()
        }
        _ => if parse_bool_val(value)? { "true".into() } else { "false".into() },
    };
    let enabling = is_active_value(spec, &desired);
    let requested_policy = parse_policy(policy_val)?;
    if let Some(pol) = requested_policy
        && pol != ModePersistPolicy::Session
        && !spec.persistable
    {
        return Err(format!("「{}」仅限当次有效，不支持唤醒后保持", spec.title));
    }

    // Physical safety guardrails apply ONLY when enabling. Turning OFF is always allowed even
    // remotely from a phone or while driving so the owner always has an escape hatch.
    if enabling {
        if spec.in_car_only_enable && !in_car {
            return Err(format!("开启「{}」只能在车机屏幕上操作（退出可随时在手机或顶栏进行）", spec.title));
        }
        if spec.park_only_enable && core.vehicle.snapshot().connected && !core.vehicle.is_parked() {
            return Err(format!("开启「{}」前请先挂入 P 挡并停稳", spec.title));
        }
        if spec.requires_confirm && !confirmed {
            return Err(format!("开启「{}」需要先完成红字确认", spec.title));
        }
    }

    let snap = core.vehicle.snapshot();
    let driving = snap.connected && !core.vehicle.is_parked();
    let message: String = match id {
        "service_mode" => match desired.as_str() {
            "off" => {
                if snap.connected {
                    let _ = write_mode_dv(core, "GUI_serviceModePlus", "false", false).await;
                    let _ = write_mode_dv(core, "GUI_serviceMode", "false", false).await;
                }
                release_mode_keys(core, "service_mode");
                let sys = core.cfg.system_root.clone();
                let _ = tokio::task::spawn_blocking(move || sv_service_ui(&sys, false)).await;
                "已退出服务模式".into()
            }
            "std" => {
                if snap.connected {
                    let _ = write_mode_dv(core, "GUI_serviceModePlus", "false", false).await;
                }
                core.vehicle.release_key("GUI_serviceModePlus");
                let sys = core.cfg.system_root.clone();
                let _ = tokio::task::spawn_blocking(move || sv_service_ui(&sys, false)).await;
                write_mode_dv(core, "GUI_serviceMode", "true", false).await?;
                "已开启标准服务模式".into()
            }
            "plus" => {
                write_mode_dv(core, "GUI_serviceMode", "true", false).await?;
                write_mode_dv(core, "GUI_serviceModePlus", "true", false).await?;
                let sys = core.cfg.system_root.clone();
                let _ = tokio::task::spawn_blocking(move || sv_service_ui(&sys, true)).await;
                "已开启 Service Mode Plus（已尝试拉起 service-ui）".into()
            }
            _ => unreachable!(),
        },
        "passenger_play" => {
            if snap.connected || enabling {
                apply_passenger_play(core, enabling, driving).await?;
            } else if !enabling {
                release_mode_keys(core, "passenger_play");
            }
            if enabling {
                "已开启副驾行车娱乐（离 P 挡时自动跟随维持）".into()
            } else {
                "已关闭副驾行车娱乐".into()
            }
        }
        "factory_mode" => {
            if enabling {
                // Hard hardware protection: ALWAYS assert and verify LimitOverride BEFORE FactoryMode.
                let now_val = write_mode_dv(core, "GUI_factoryModeLimitOverride", "true", true).await?;
                let confirmed_override = now_val.as_deref().is_some_and(|v| matches!(v.trim(), "true" | "True" | "1"));
                if !confirmed_override {
                    let _ = write_mode_dv(core, "GUI_factoryModeLimitOverride", "false", false).await;
                    core.vehicle.release_key("GUI_factoryModeLimitOverride");
                    return Err("安全中止：防限速标志（GUI_factoryModeLimitOverride）未确认生效，已取消进入工厂模式".into());
                }
                tokio::time::sleep(Duration::from_millis(if cfg!(test) { 20 } else { 500 })).await;
                if let Err(e) = write_mode_dv(core, "GUI_factoryMode", "true", true).await {
                    let _ = write_mode_dv(core, "GUI_factoryModeLimitOverride", "false", false).await;
                    core.vehicle.release_key("GUI_factoryModeLimitOverride");
                    return Err(e);
                }
                "防限速已确认并触发临时工厂模式（原车界面将重载约 5 秒，可随时在顶栏或手机退出）".into()
            } else {
                // CRITICAL EXIT ORDER: disable `GUI_factoryMode` FIRST while `LimitOverride` is still `"true"`,
                // and only clear `LimitOverride` AFTER `FactoryMode` is off!
                if snap.connected {
                    let _ = write_mode_dv(core, "GUI_factoryMode", "false", false).await;
                    let _ = write_mode_dv(core, "GUI_factoryModeLimitOverride", "false", false).await;
                }
                release_mode_keys(core, "factory_mode");
                "已退出临时工厂模式并撤销防限速标志（原车桌面将恢复）".into()
            }
        }
        _ => {
            if enabling {
                write_mode_dv(core, spec.primary_signal, &desired, spec.park_only_enable).await?;
                format!("已开启「{}」", spec.title)
            } else {
                if snap.connected {
                    let _ = write_mode_dv(core, spec.primary_signal, "false", false).await;
                }
                release_mode_keys(core, id);
                format!("已关闭「{}」", spec.title)
            }
        }
    };

    // Update runtime active map + persisted wake-maintain map.
    {
        let mut g = core.modes.inner.lock().unwrap();
        if enabling {
            g.runtime_active.insert(id.to_owned(), desired.clone());
        } else {
            g.runtime_active.remove(id);
        }
    }
    let now = core.now();
    let _ = core.settings.change(|s| {
        if !enabling {
            s.car_modes.remove(id);
        } else if spec.persistable {
            let eff_policy = requested_policy.unwrap_or_else(|| {
                s.car_modes.get(id).map_or(ModePersistPolicy::Session, |e| e.policy)
            });
            if eff_policy == ModePersistPolicy::Session {
                s.car_modes.remove(id);
            } else {
                let expires_at = match eff_policy {
                    ModePersistPolicy::Hours24 => Some(now + HOURS_24_S),
                    ModePersistPolicy::Always | ModePersistPolicy::Session => None,
                };
                s.car_modes.insert(id.to_owned(), PersistedModeEntry { value: desired.clone(), policy: eff_policy, expires_at });
            }
        }
    });

    core.audit("evuios", None, "system", &message);
    core.modes.wake.notify_one();
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({"message": message, "summary": core.modes.active_summary(core)}))
}

/// Immediately clear all wake-maintain targets and exit every active engineering/scene mode in a
/// safe order (disables `service-ui`, exits Factory Mode cleanly, restores ledger entries).
/// Performs zero D-Bus writes when no engineering/scene mode is active.
pub async fn exit_all(core: &Arc<Core>) -> Result<Value, String> {
    let had_persisted = core.settings.read(|s| !s.car_modes.is_empty());
    let _ = core.settings.change(|s| s.car_modes.clear());
    let active_rt: BTreeMap<String, String> = {
        let mut g = core.modes.inner.lock().unwrap();
        std::mem::take(&mut g.runtime_active)
    };
    let has_ledger = core.vehicle.ledger_entries().iter().any(|(_, e)| e.owner == MODE_OWNER);
    let had_any = had_persisted || !active_rt.is_empty() || has_ledger;

    if had_any {
        if core.vehicle.is_connected() && active_rt.contains_key("factory_mode") {
            // CRITICAL EXIT ORDER: turn OFF `GUI_factoryMode` BEFORE clearing `LimitOverride`!
            let _ = core.vehicle.raw_write_direct(MODE_OWNER, "GUI_factoryMode", "false", false).await;
            let _ = core.vehicle.raw_write_direct(MODE_OWNER, "GUI_factoryModeLimitOverride", "false", false).await;
        }
        // Always mark ledger entries for restoration even if currently offline so reconnect restores
        // originals instead of re-enabling exited modes!
        core.vehicle.release(MODE_OWNER);
        let sys = core.cfg.system_root.clone();
        let _ = tokio::task::spawn_blocking(move || sv_service_ui(&sys, false)).await;
    }

    let msg = if had_any { "已退出全部工程与场景模式并清除唤醒保持" } else { "已清除全部工程模式设置" };
    if had_any {
        core.audit("evuios", None, "system", msg);
    }
    core.modes.wake.notify_one();
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    Ok(json!({"message": msg, "summary": core.modes.active_summary(core)}))
}

/// Build the full Settings view of all 10 engineering & scene modes, combining live vehicle
/// readbacks with configured wake-maintain policies.
pub async fn view(core: &Arc<Core>) -> Value {
    prune_expired(core);
    let now = core.now();
    let live = read_mode_signals(core).await;
    let connected = core.vehicle.is_connected();
    let persisted = core.settings.read(|s| s.car_modes.clone());
    let (rt_active, last_reconcile_at, last_wake_reason, s3_wake_count, reconcile_count) = {
        let g = core.modes.inner.lock().unwrap();
        (
            g.runtime_active.clone(),
            g.last_reconcile_at,
            g.last_wake_reason.clone(),
            g.s3_wake_count,
            g.reconcile_count,
        )
    };

    let items: Vec<Value> = MODE_SPECS
        .iter()
        .map(|spec| {
            let saved = persisted.get(spec.id);
            let live_val: Option<String> = if connected {
                match spec.kind {
                    "service_level" => {
                        let plus = dv_bool(&live, "GUI_serviceModePlus").unwrap_or(false);
                        let std = dv_bool(&live, "GUI_serviceMode").unwrap_or(false);
                        Some(if plus { "plus" } else if std { "std" } else { "off" }.into())
                    }
                    _ => dv_bool(&live, spec.primary_signal).map(|b| if b { "true" } else { "false" }.into()),
                }
            } else {
                None
            };
            let current = live_val
                .clone()
                .or_else(|| rt_active.get(spec.id).cloned())
                .or_else(|| saved.map(|e| e.value.clone()))
                .unwrap_or_else(|| if spec.kind == "service_level" { "off".into() } else { "false".into() });
            let active = is_active_value(spec, &current);
            let policy = saved.map_or(ModePersistPolicy::Session, |e| e.policy);
            let expires_in_s = saved.and_then(|e| e.expires_at).map(|exp| exp.saturating_sub(now));
            json!({
                "id": spec.id,
                "title": spec.title,
                "subtitle": spec.subtitle,
                "group": spec.group,
                "kind": spec.kind,
                "value": current,
                "active": active,
                "live_known": live_val.is_some(),
                "persistable": spec.persistable,
                "policy": policy,
                "expires_in_s": expires_in_s,
                "park_only_enable": spec.park_only_enable,
                "in_car_only_enable": spec.in_car_only_enable,
                "requires_confirm": spec.requires_confirm,
                "signal": spec.primary_signal,
            })
        })
        .collect();

    json!({
        "connected": connected,
        "parked": core.vehicle.is_parked(),
        "items": items,
        "summary": core.modes.active_summary(core),
        "wake": {
            "s3_wake_count": s3_wake_count,
            "reconcile_count": reconcile_count,
            "last_reconcile_at": last_reconcile_at,
            "last_wake_reason": last_wake_reason,
        },
    })
}

/// Diff-only reconciliation of persisted modes (or live `passenger_play` while driving).
/// First batch-reads current DataValues and only writes signals whose actual value drifted.
pub async fn reconcile_now(core: &Arc<Core>, reason: &str, only_passenger: bool) -> usize {
    prune_expired(core);
    if core.is_stopped() || !core.vehicle.is_connected() {
        return 0;
    }
    let now = core.now();
    let persisted = active_persisted_entries(core, now);
    let rt_passenger = core.modes.is_runtime_active("passenger_play");
    let want_passenger = rt_passenger || persisted.contains_key("passenger_play");

    if only_passenger && !want_passenger {
        return 0;
    }
    if !only_passenger && persisted.is_empty() && !want_passenger {
        return 0;
    }

    let live = read_mode_signals(core).await;
    let mut written = 0usize;

    if !only_passenger {
        for (id, entry) in &persisted {
            if id == "passenger_play" {
                continue;
            }
            let Some(spec) = find_spec(id) else { continue };
            match spec.kind {
                "service_level" => {
                    if entry.value == "std" {
                        if dv_bool(&live, "GUI_serviceMode") != Some(true)
                            && write_mode_dv(core, "GUI_serviceMode", "true", false).await.is_ok()
                        {
                            written += 1;
                        }
                    } else if entry.value == "plus" {
                        if dv_bool(&live, "GUI_serviceMode") != Some(true)
                            && write_mode_dv(core, "GUI_serviceMode", "true", false).await.is_ok()
                        {
                            written += 1;
                        }
                        if dv_bool(&live, "GUI_serviceModePlus") != Some(true)
                            && write_mode_dv(core, "GUI_serviceModePlus", "true", false).await.is_ok()
                        {
                            written += 1;
                        }
                        let sys = core.cfg.system_root.clone();
                        let _ = tokio::task::spawn_blocking(move || sv_service_ui(&sys, true)).await;
                    }
                }
                _ => {
                    if entry.value == "true"
                        && dv_bool(&live, spec.primary_signal) != Some(true)
                        && write_mode_dv(core, spec.primary_signal, "true", false).await.is_ok()
                    {
                        written += 1;
                    }
                }
            }
        }
    }

    if want_passenger {
        let targets = [
            ("FEATURE_disablePassengerPlay", false, "false"),
            ("FEATURE_ignorePassengerPlaySeatSensor", true, "true"),
            ("GUI_arcadePassengerPlayAllowed", true, "true"),
            ("GUI_theaterIsLimitedToAudioOnly", false, "false"),
            ("GUI_rearTheaterIsLimitedToAudioOnly", false, "false"),
            ("GUI_browserIsLimitedToAudioOnly", false, "false"),
        ];
        for (key, want_b, want_str) in targets {
            if dv_bool(&live, key) != Some(want_b)
                && write_mode_dv(core, key, want_str, false).await.is_ok()
            {
                written += 1;
            }
        }
    }

    {
        let mut g = core.modes.inner.lock().unwrap();
        g.last_reconcile_at = Some(now);
        g.last_wake_reason = Some(reason.into());
        if written > 0 {
            g.reconcile_count += 1;
        }
    }
    if written > 0 {
        tracing::info!(reason, written, "reconciled persisted car modes");
        core.statusbar.notify();
    }
    written
}

fn spawn_stepped_reconcile(core: Arc<Core>, reason: &'static str) {
    tokio::spawn(async move {
        for &delay_s in WAKE_STEP_DELAYS_S {
            tokio::time::sleep(Duration::from_secs(delay_s)).await;
            if core.is_stopped() {
                return;
            }
            if active_persisted_entries(&core, core.now()).is_empty() && !core.modes.is_runtime_active("passenger_play") {
                return;
            }
            reconcile_now(&core, reason, false).await;
        }
    });
}

/// Check Showroom Mode auto-off rules (leaving Park or SOC <= 20%) on live telemetry changes.
async fn enforce_showroom_guards(core: &Arc<Core>) {
    if !core.modes.is_runtime_active("showroom_mode") {
        return;
    }
    let snap = core.vehicle.snapshot();
    if !snap.connected {
        return;
    }
    let left_park = snap.gear.is_some_and(|g| g != Gear::Park);
    let low_soc = snap.soc_percent.is_some_and(|p| p <= SHOWROOM_MIN_SOC);
    if !left_park && !low_soc {
        return;
    }
    if core.vehicle.is_connected() {
        let _ = write_mode_dv(core, "GUI_showroomMode", "false", false).await;
    }
    release_mode_keys(core, "showroom_mode");
    core.modes.inner.lock().unwrap().runtime_active.remove("showroom_mode");
    let reason = if low_soc {
        format!("电量已降至 {SHOWROOM_MIN_SOC}%，已自动关闭展厅常亮模式")
    } else {
        "已离开 P 挡，自动关闭展厅常亮模式".into()
    };
    core.audit("evuios", None, "system", &reason);
    notices::show(core, "evuios", "showroom-auto-off", &reason, "info");
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
}

/// Event-driven background supervisor for S3 wake detection, `QtCar` reload tracking, Showroom
/// safety guards, and driving-mode `passenger_play` enforcement. Zero D-Bus traffic when idle.
pub async fn run(core: Arc<Core>) {
    {
        let mut g = core.modes.inner.lock().unwrap();
        g.last_s3_delta_ms = Some(s3_suspend_delta_ms());
        g.last_qtcar_sig = detect_qtcar_signature(&core.cfg.system_root);
    }

    let mut car_rx = core.vehicle.watch();
    let mut prev_connected = car_rx.borrow().connected;
    let mut prev_gear = car_rx.borrow().gear;
    let mut clock_tick = tokio::time::interval(Duration::from_secs(5));
    clock_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut driving_tick = tokio::time::interval(PASSENGER_DRIVING_RECHECK);
    driving_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = core.modes.wake.notified() => {
                let expired_ids = take_expired_ids(&core);
                if !expired_ids.is_empty() {
                    {
                        let mut g = core.modes.inner.lock().unwrap();
                        for id in &expired_ids {
                            g.runtime_active.remove(id);
                        }
                    }
                    for id in &expired_ids {
                        if id == "service_mode" {
                            let sys = core.cfg.system_root.clone();
                            let _ = tokio::task::spawn_blocking(move || sv_service_ui(&sys, false)).await;
                        }
                        release_mode_keys(&core, id);
                    }
                    core.statusbar.notify();
                    core.bus.send(To::System, "state.changed", json!({}));
                }
                enforce_showroom_guards(&core).await;
            }
            changed = car_rx.changed() => {
                if changed.is_err() {
                    return;
                }
                let snap = car_rx.borrow().clone();
                if snap.connected && !prev_connected {
                    // Vehicle plugin connected/reconnected (e.g. startup or QtCar bridge restart).
                    if !active_persisted_entries(&core, core.now()).is_empty() {
                        spawn_stepped_reconcile(core.clone(), "vehicle_reconnect");
                    }
                }
                if snap.gear != prev_gear {
                    enforce_showroom_guards(&core).await;
                    let want_pass = core.modes.is_runtime_active("passenger_play")
                        || active_persisted_entries(&core, core.now()).contains_key("passenger_play");
                    if want_pass && snap.gear.is_some_and(|g| g != Gear::Park) {
                        reconcile_now(&core, "gear_change", true).await;
                    }
                }
                prev_connected = snap.connected;
                prev_gear = snap.gear;
            }
            _ = clock_tick.tick() => {
                // Lightweight 2-syscall S3 wake check; emits `car.woke_s3` for modes, statusbar & launcher.
                let delta = s3_suspend_delta_ms();
                let jumped = {
                    let mut g = core.modes.inner.lock().unwrap();
                    let j = detect_s3_jump(g.last_s3_delta_ms, delta);
                    g.last_s3_delta_ms = Some(delta);
                    j
                };
                if let Some(ms) = jumped {
                    tracing::info!(suspend_ms = ms, "detected S3 suspend/resume");
                    core.modes.record_s3_wake("s3_wake");
                    let persisted_now = active_persisted_entries(&core, core.now());
                    // Clear session-only ("仅当次有效") runtime modes across S3 sleep so they never re-fire next drive.
                    let cleared_session: Vec<String> = {
                        let mut g = core.modes.inner.lock().unwrap();
                        let gone: Vec<String> = g
                            .runtime_active
                            .keys()
                            .filter(|id| !persisted_now.contains_key(*id))
                            .cloned()
                            .collect();
                        g.runtime_active.retain(|id, _| persisted_now.contains_key(id));
                        gone
                    };
                    for id in &cleared_session {
                        release_mode_keys(&core, id);
                    }
                    core.bus.send(To::System, "car.woke_s3", json!({"suspend_ms": ms}));
                    core.statusbar.notify();
                    if !cleared_session.is_empty() {
                        core.bus.send(To::System, "state.changed", json!({}));
                    }
                    if !persisted_now.is_empty() {
                        spawn_stepped_reconcile(core.clone(), "s3_wake");
                    }
                }
                // Only inspect `/proc` for QtCar PID restarts when persisted modes actually exist.
                if !core.is_stopped() && !active_persisted_entries(&core, core.now()).is_empty() {
                    let sys = core.cfg.system_root.clone();
                    if let Ok(sig) = tokio::task::spawn_blocking(move || detect_qtcar_signature(&sys)).await {
                        let qt_restarted = {
                            let mut g = core.modes.inner.lock().unwrap();
                            let changed = g.last_qtcar_sig.is_some() && sig.is_some() && g.last_qtcar_sig != sig;
                            if sig.is_some() {
                                g.last_qtcar_sig = sig;
                            }
                            changed
                        };
                        if qt_restarted {
                            tracing::info!("detected QtCar restart; reconciling persisted car modes");
                            spawn_stepped_reconcile(core.clone(), "qtcar_reload");
                        }
                    }
                }
                let expired_ids = take_expired_ids(&core);
                if !expired_ids.is_empty() {
                    {
                        let mut g = core.modes.inner.lock().unwrap();
                        for id in &expired_ids {
                            g.runtime_active.remove(id);
                        }
                    }
                    for id in &expired_ids {
                        if id == "service_mode" {
                            let sys = core.cfg.system_root.clone();
                            let _ = tokio::task::spawn_blocking(move || sv_service_ui(&sys, false)).await;
                        }
                        release_mode_keys(&core, id);
                    }
                    core.statusbar.notify();
                    core.bus.send(To::System, "state.changed", json!({}));
                }
            }
            _ = driving_tick.tick() => {
                // Only runs when passenger_play is active, driving (non-Park), and screen is ON.
                let snap = core.vehicle.snapshot();
                if snap.connected
                    && snap.display_on != Some(false)
                    && snap.gear.is_some_and(|g| g != Gear::Park)
                    && (core.modes.is_runtime_active("passenger_play")
                        || active_persisted_entries(&core, core.now()).contains_key("passenger_play"))
                {
                    reconcile_now(&core, "passenger_driving", true).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn tmp_root(tag: &str) -> std::path::PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("evuios-modes-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn s3_jump_detection_ignores_small_jitter_and_catches_real_suspend() {
        assert_eq!(detect_s3_jump(None, 5_000), None);
        assert_eq!(detect_s3_jump(Some(1_000), 1_200), None);
        assert_eq!(detect_s3_jump(Some(1_000), 3_999), None);
        assert_eq!(detect_s3_jump(Some(1_000), 4_000), Some(3_000));
        assert_eq!(detect_s3_jump(Some(1_000), 120_000), Some(119_000));
    }

    #[test]
    fn detect_qtcar_signature_reads_proc_without_pgrep() {
        let root = tmp_root("proc");
        let p1 = root.join("proc/4321");
        fs::create_dir_all(&p1).unwrap();
        fs::write(p1.join("cmdline"), b"/usr/tesla/UI/bin/QtCar\0--flag\0").unwrap();
        // Standard /proc/<pid>/stat format with field 22 (20th after `)`) = 987654
        let mut fields = vec!["S"];
        fields.extend(std::iter::repeat_n("0", 18));
        fields.push("987654");
        fs::write(p1.join("stat"), format!("4321 (QtCar) {}", fields.join(" "))).unwrap();
        assert_eq!(detect_qtcar_signature(&root).as_deref(), Some("4321:987654"));

        // Different PID or starttime means QtCar restarted.
        let _ = fs::remove_dir_all(&p1);
        let p2 = root.join("proc/5555");
        fs::create_dir_all(&p2).unwrap();
        fs::write(p2.join("cmdline"), b"/usr/tesla/UI/bin/QtCar\0").unwrap();
        fs::write(p2.join("stat"), format!("5555 (QtCar) {}", fields.join(" "))).unwrap();
        assert_eq!(detect_qtcar_signature(&root).as_deref(), Some("5555:987654"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mode_specs_enforce_non_persistable_safety_modes() {
        for id in ["factory_mode", "showroom_mode", "screen_cleaning"] {
            assert!(!find_spec(id).unwrap().persistable, "{id} must never persist across wake");
        }
        for id in ["service_mode", "passenger_play", "developer_mode", "debug_tools", "das_debug", "chromium_logs", "mode_007"] {
            assert!(find_spec(id).unwrap().persistable, "{id} should support optional wake-maintain");
        }
        assert!(find_spec("factory_mode").unwrap().requires_confirm);
        assert!(find_spec("factory_mode").unwrap().park_only_enable);
        assert!(find_spec("screen_cleaning").unwrap().park_only_enable);
    }
}
