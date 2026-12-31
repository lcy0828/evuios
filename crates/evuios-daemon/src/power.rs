//! Letting the car sleep, and keeping it awake when the owner said so. Only for as long as EvuiOS is
//! there to look at the battery: it ends when EvuiOS ends, and goes on after a crash or with a new version.
//! The car itself is only ever asked for a little while and then again, so that it goes to sleep all the
//! same when EvuiOS is gone without a word.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evuios_api::rules::how_long;
use evuios_api::{ApiError, ErrorCode};
use evuios_policy::power::{BLIND_S, CONTINUOUS_UNTIL, MAX_KEEP_AWAKE_S, power_state_with_min_soc};
use evuios_policy::{EndReason, PowerInput, PowerState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bus::To;
use crate::clock::rfc3339;
use crate::core::{Config, Core, now_s};
use crate::{car_system, notices};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeepAwake {
    pub app_id: String,
    pub since: u64,
    pub until: u64,
}

const FILE: &str = "state/keep-awake.json";
/// For how long the car is asked at a time. What it was asked for last may not be taken back, so this is
/// also how long it takes until it can sleep.
const AT_A_TIME_S: u64 = 20 * 60;

/// What the owner wants, and what the car knows of it.
pub struct Awake {
    /// Where the car's own programs are. `None`: no car, only a developer's computer.
    system: Option<PathBuf>,
    file: PathBuf,
    now: Mutex<Option<KeepAwake>>,
    /// Held while the car is being told.
    pub told: Mutex<Told>,
}

#[derive(Default)]
pub struct Told {
    /// Until when it stays awake without being asked again.
    pub until: u64,
    pub tried: u64,
}

impl Awake {
    pub fn new(cfg: &Config) -> Arc<Self> {
        let file = cfg.store_root.join(FILE);
        Arc::new(Self { system: (!cfg.dev).then(|| cfg.system_root.clone()), now: Mutex::new(load(&cfg.store_root)), told: Mutex::default(), file })
    }

    pub fn get(&self) -> Option<KeepAwake> {
        self.now.lock().unwrap().clone()
    }

    /// Answers what it was before. A full disk must not keep the car awake: what counts is in memory, the
    /// file is only for after a crash.
    pub fn set(&self, to: Option<KeepAwake>) -> Option<KeepAwake> {
        let mut now = self.now.lock().unwrap();
        match &to {
            Some(k) => _ = evuios_store::save_json(&self.file, k).inspect_err(|e| tracing::warn!(%e, "keep-awake not saved")),
            None => {
                for f in [&self.file.with_extension("json.bak"), &self.file] {
                    let _ = std::fs::remove_file(f);
                }
            }
        }
        std::mem::replace(&mut now, to)
    }

    /// Tells the car what counts by now. One after the other: who had to wait may have been overtaken.
    pub fn tell(&self) -> Result<(), String> {
        let mut told = self.told.lock().unwrap();
        let now = now_s();
        let minutes = self.get().map_or(0, |k| k.until.saturating_sub(now).min(AT_A_TIME_S).div_ceil(60));
        if let Some(system) = &self.system {
            car_system::keep_awake(system, minutes)?;
        }
        told.until = now + minutes * 60;
        Ok(())
    }

    /// Whether it is time to ask the car again, well before it falls asleep.
    fn is_due(&self, k: &KeepAwake, now: u64) -> bool {
        // It is being told something right now.
        let Ok(mut told) = self.told.try_lock() else { return false };
        let left = told.until.saturating_sub(now);
        // More than it was ever asked for: the clock was set back.
        let enough = left <= AT_A_TIME_S && (left > AT_A_TIME_S / 2 || told.until >= k.until);
        let due = !enough && now.abs_diff(told.tried) >= 60;
        if due {
            told.tried = now;
        }
        due
    }
}

pub fn load(store_root: &Path) -> Option<KeepAwake> {
    evuios_store::load_json(&store_root.join(FILE)).value()
}

pub fn min_soc(core: &Core) -> u8 {
    core.settings.read(|s| s.keep_awake_min_soc.clamp(15, 50))
}

pub fn is_continuous(k: &KeepAwake) -> bool {
    k.until == CONTINUOUS_UNTIL
}

/// How long it may be, and whether that is because the battery level is not known.
pub fn allowed(core: &Core, minutes: &Value) -> Result<(u64, bool), ApiError> {
    let cutoff = min_soc(core);
    let wants_continuous = minutes.as_str() == Some("continuous");
    if wants_continuous {
        return match battery(core) {
            Some(p) if p <= cutoff => Err(ApiError::new(
                ErrorCode::VehicleRejected,
                format!("电量只剩 {p}%，高于 {cutoff}% 时才能开启持续保持唤醒"),
            )),
            Some(_) => Ok((0, false)),
            None => Err(ApiError::new(
                ErrorCode::VehicleRejected,
                "当前读不到车辆电量，无法开启“持续”模式；请选择 30 分钟或 1 小时定时档位",
            )),
        };
    }
    let most = MAX_KEEP_AWAKE_S / 60;
    let minutes = minutes.as_u64().filter(|m| (1..=most).contains(m)).ok_or_else(|| ApiError::invalid(format!("minutes 应为 1 到 {most}（{}）、0，或 continuous", how_long(most * 60))))?;
    match battery(core) {
        Some(p) if p <= cutoff => {
            Err(ApiError::new(ErrorCode::VehicleRejected, format!("电量只剩 {p}%，高于 {cutoff}% 时才能保持唤醒")))
        }
        Some(_) => Ok((minutes, false)),
        None => Ok((minutes.min(BLIND_S / 60), minutes > BLIND_S / 60)),
    }
}

/// `None` when nobody can say right now.
pub fn battery(core: &Core) -> Option<u8> {
    let s = core.vehicle.snapshot();
    s.soc_percent.filter(|_| s.is_fresh(Instant::now()))
}

pub async fn keep_awake(core: &Arc<Core>, app_id: &str, minutes: &Value) -> Result<Value, ApiError> {
    if *minutes == 0 {
        core.end_keep_awake();
        return Ok(json!({"until": null, "continuous": false}));
    }
    let wants_continuous = minutes.as_str() == Some("continuous");
    let (minutes, _) = allowed(core, minutes)?;
    let since = core.now();
    let until = if wants_continuous { CONTINUOUS_UNTIL } else { since + minutes * 60 };
    let k = KeepAwake { app_id: app_id.into(), since, until };
    let before = core.awake.set(Some(k.clone()));
    let awake = core.awake.clone();
    let told = tokio::task::spawn_blocking(move || awake.tell()).await.unwrap_or_else(|e| Err(e.to_string()));
    // Unless somebody has decided something else by now.
    if told.is_err() && core.awake.get().as_ref() == Some(&k) {
        core.awake.set(before);
    }
    core.statusbar.notify();
    core.bus.send(To::System, "state.changed", json!({}));
    told.map_err(|why| ApiError::new(ErrorCode::VehicleRejected, why))?;
    Ok(json!({
        "until": (!wants_continuous).then(|| rfc3339(k.until)),
        "continuous": wants_continuous,
        "min_soc": min_soc(core),
    }))
}

/// Asks the car again, and says so when that is no use.
fn go_on(core: Arc<Core>, k: KeepAwake) {
    let Err(why) = core.awake.tell() else { return };
    tracing::warn!(%why, "the car was not asked to stay awake");
    // Otherwise there is still time to try again.
    if core.awake.told.lock().unwrap().until <= core.now() && core.awake.get().as_ref() == Some(&k) {
        core.end_keep_awake();
        notices::show(&core, &k.app_id, "keep-awake-ended", "没能让车继续保持唤醒，锁车后会照常休眠", "warning");
    }
}

pub async fn run(core: Arc<Core>) {
    // Not heard of the battery yet, but only since now.
    core.runtime.lock().unwrap().battery.0 = core.now();
    let mut every = tokio::time::interval(Duration::from_secs(5));
    loop {
        every.tick().await;
        step(&core);
    }
}

pub fn step(core: &Arc<Core>) {
    let s = core.vehicle.snapshot();
    let (now, level_now, keep) = (core.now(), battery(core), core.awake.get());
    let (heard, level) = {
        let mut r = core.runtime.lock().unwrap();
        if let Some(p) = level_now {
            r.battery = (now, Some(p));
        }
        r.battery
    };
    // What the battery was like before says nothing about tonight.
    let since = keep.as_ref().map_or(now, |k| k.since);
    let input = PowerInput {
        display_on: s.display_on.filter(|_| s.is_fresh(Instant::now())),
        display_off_s: s.display_off_s,
        soc_percent: level.filter(|_| heard >= since),
        soc_unknown_s: now.saturating_sub(heard.max(since)),
        keep_awake_s: keep.as_ref().map(|k| (k.since, k.until)),
        now_s: now,
    };
    let cutoff = min_soc(core);
    let state = power_state_with_min_soc(&input, cutoff);
    if let (PowerState::EndKeepAwake(why), Some(k)) = (state, &keep) {
        core.end_keep_awake();
        let text = match why {
            EndReason::TimeIsUp => None,
            EndReason::LowBattery => Some(format!("电量偏低（已降至 {cutoff}% 以下），已自动停止保持唤醒")),
            EndReason::BatteryUnknown => Some("超过 1 小时读不到电量，已停止保持唤醒".into()),
        };
        if let Some(t) = text {
            notices::show(core, &k.app_id, "keep-awake-ended", &t, "warning");
        }
    }
    if let (PowerState::Running | PowerState::KeptAwake, Some(k)) = (state, keep)
        && core.awake.is_due(&k, now)
    {
        let core = core.clone();
        tokio::task::spawn_blocking(move || go_on(core, k));
    }
    let suspend = state == PowerState::Suspended;
    let changed = {
        let mut r = core.runtime.lock().unwrap();
        std::mem::replace(&mut r.suspended, suspend) != suspend
    };
    if changed {
        tracing::info!(suspend, "background work");
        // Native programs are not frozen: one that draws above the car's own screen must be able to
        // get out of the way of the reversing camera at any moment.
        let (name, more) = if suspend { ("app.suspend", json!({"reason": "屏幕已关闭"})) } else { ("app.resume", json!({})) };
        core.bus.send(To::Everyone, name, more);
    }
}
