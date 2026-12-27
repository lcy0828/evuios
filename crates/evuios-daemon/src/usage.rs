//! Keeps the car going when an app takes too much memory or space, and tells the owner which one it is.
//!
//! Linux ends programs by itself once memory is gone, and [`procs::Rank`] says which ones first. But long
//! before that everything becomes slow, and this computer shows the speed and the rear camera. So EvuiOS
//! acts a little earlier. The pages of apps belong to the car's own browser and are not counted here.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evuios_api::{ApiError, ErrorCode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::bus::To;
use crate::core::Core;
use crate::{module, native, notices, procs, store};

const MB: u64 = 1024 * 1024;
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// A peak that is over by then is nobody's business.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// Until the numbers show that something has ended.
const SETTLE: Duration = Duration::from_secs(10);
/// Ending anything smaller would not help.
const WORTH_IT: u64 = 128 * MB;
/// Written between two looks by a program although there is no space left.
const FILLING: u64 = 5 * MB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Amount {
    pub total: u64,
    pub free: u64,
}

#[derive(Default)]
struct State {
    /// `(memory, space)`, by tests.
    pretended: (Option<Amount>, Option<Amount>),
    memory_low: bool,
    space_low: bool,
}

#[derive(Default)]
pub struct Usage(Mutex<State>);

impl Usage {
    /// Instead of what the computer says. For tests.
    pub fn pretend(&self, memory: Option<Amount>, space: Option<Amount>) {
        self.0.lock().unwrap().pretended = (memory, space);
    }
}

/// What has to stay free for the car itself.
pub fn memory_kept(total: u64) -> u64 {
    (total / 20).clamp(256 * MB, 512 * MB)
}

/// Below this, pages that nobody looks at are closed. That is long before a program has to go.
pub fn memory_easy(total: u64) -> u64 {
    3 * memory_kept(total)
}

pub fn space_kept(total: u64) -> u64 {
    (total / 50).clamp(200 * MB, 1024 * MB)
}

pub fn memory(core: &Core) -> Option<Amount> {
    let pretended = core.usage.0.lock().unwrap().pretended.0;
    pretended.or_else(|| procs::memory().map(|(total, free)| Amount { total, free }))
}

pub fn space(core: &Core) -> Option<Amount> {
    let pretended = core.usage.0.lock().unwrap().pretended.1;
    pretended.or_else(|| disk(&core.cfg.store_root))
}

/// Of the file system that holds it.
#[allow(clippy::unnecessary_cast)] // field widths differ between Linux and macOS
pub fn disk(path: &Path) -> Option<Amount> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: both pointers are valid for the call.
    let st = unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut st) == 0).then_some(st)?
    };
    let unit = st.f_frsize as u64;
    Some(Amount { total: st.f_blocks as u64 * unit, free: st.f_bavail as u64 * unit })
}

pub fn size(bytes: u64) -> String {
    if bytes >= 1000 * MB { format!("{:.1} GB", bytes as f64 / 1024.0 / MB as f64) } else { format!("{} MB", bytes / MB) }
}

/// How much more may be stored at the moment. `None` when nobody can tell.
pub fn room(core: &Core) -> Option<u64> {
    space(core).map(|s| s.free.saturating_sub(space_kept(s.total)))
}

/// Before an app or the owner adds something. What is kept free is for the car, and for what EvuiOS and
/// apps have to note down. `Err` can be shown to the owner.
pub fn room_for(core: &Core, bytes: u64) -> Result<(), String> {
    let Some(s) = space(core) else { return Ok(()) };
    let kept = space_kept(s.total);
    if s.free >= kept.saturating_add(bytes) {
        return Ok(());
    }
    Err(format!("车机存储空间不够：剩余 {}，要给车机留出 {}。可以在设置的“内存与空间”里看看是谁占用的", size(s.free), size(kept)))
}

/// The same for what an app wants to keep.
pub fn may_store(core: &Core, bytes: u64) -> Result<(), ApiError> {
    room_for(core, bytes).map_err(|why| ApiError::new(ErrorCode::QuotaExceeded, why))
}

/// Everything that runs for an app, with whatever it has started. Without `/proc` nothing is known.
fn memory_by_app(core: &Core) -> BTreeMap<String, u64> {
    let all = procs::all();
    let mut used = BTreeMap::new();
    let native = core.native.processes();
    let first = native.iter().cloned().chain(core.root.processes()).chain(core.plugins.processes()).chain(core.windows.process());
    for (app, pid) in first {
        if let Some(n) = procs::memory_of(pid) {
            let more: u64 = procs::below(pid, &all).into_iter().filter_map(procs::memory_of).sum();
            *used.entry(app).or_default() += n + more;
        }
    }
    // Files that are kept in memory: below `/run`, and what a program has put where only it can see it.
    for (app, n) in &mut used {
        *n += evuios_store::folder_size(&native::folder(core, app));
    }
    for (app, pid) in native.iter().filter(|(app, _)| core.native.is_caged(app)) {
        let inside = all.iter().find(|p| p.parent == *pid).map(|p| format!("/proc/{}/root", p.pid)).unwrap_or_default();
        let files = ["tmp", "dev/shm"].iter().filter_map(|d| disk(&Path::new(&inside).join(d)));
        *used.entry(app.clone()).or_default() += files.map(|a| a.total.saturating_sub(a.free)).sum::<u64>();
    }
    used
}

/// Together with what it has put over the car's files. That stays when the app is ended.
fn all_memory_by_app(core: &Core) -> BTreeMap<String, u64> {
    let mut used = memory_by_app(core);
    for id in core.apps.ids() {
        let files = module::folder(core, &id).join("files");
        if files.exists() {
            // Its programs have been put there to be run, whether they still are or not.
            let programs = if used.contains_key(&id) { 0 } else { evuios_store::folder_size(&native::folder(core, &id)) };
            *used.entry(id).or_default() += evuios_store::folder_size(&files) + programs;
        }
    }
    used
}

async fn blocking<T: Send + Default + 'static>(core: &Arc<Core>, f: impl FnOnce(&Core) -> T + Send + 'static) -> T {
    let core = core.clone();
    tokio::task::spawn_blocking(move || f(&core)).await.unwrap_or_default()
}

pub async fn run(core: Arc<Core>) {
    let mut written = BTreeMap::new();
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        if check_memory(&core).await {
            tokio::time::sleep(SETTLE).await;
        }
        check_space(&core, &mut written).await;
    }
}

/// Whether something had to be ended. That is not started again by itself: it would only do the same.
pub async fn check_memory(core: &Arc<Core>) -> bool {
    if memory(core).is_some_and(|m| m.free < memory_easy(m.total)) {
        // Only the desk knows which. It closes one, and hears this again if that was not enough.
        core.bus.send(To::System, "memory.low", json!({}));
    }
    let low = || memory(core).is_some_and(|m| m.free < memory_kept(m.total));
    let now = low();
    let before = std::mem::replace(&mut core.usage.0.lock().unwrap().memory_low, now);
    if !now {
        return false;
    }
    tokio::time::sleep(LOOK_AGAIN).await;
    if !low() {
        return false;
    }
    let used = blocking(core, memory_by_app).await;
    let Some((app, n)) = used.into_iter().max_by_key(|(_, n)| *n).filter(|(_, n)| *n >= WORTH_IT) else {
        if !before {
            tracing::warn!("little memory is left, but no app has much of it");
        }
        return false;
    };
    end(core, &app, &format!("占用了 {} 内存，车机内存快用完了，已停止", size(n))).await;
    true
}

/// `written`: how much each program had stored the last time.
pub async fn check_space(core: &Arc<Core>, written: &mut BTreeMap<String, u64>) {
    let Some(s) = space(core) else { return };
    let kept = space_kept(s.total);
    let before = core.usage.0.lock().unwrap().space_low;
    // It takes a little more until this is over, so that it does not come and go.
    let low = s.free < if before { kept + kept / 4 } else { kept };
    core.usage.0.lock().unwrap().space_low = low;
    if !low {
        written.clear();
        if before {
            core.notices.clear(core, "evuios", "space");
        }
        return;
    }
    if !before {
        notices::show(core, "evuios", "space", &format!("车机存储空间只剩 {}，应用暂时不能保存文件，也不能安装应用。可以在设置的“内存与空间”里看看是谁占用的", size(s.free)), "warning");
    }
    // Pages and plugins ask, and are refused. Native programs just write.
    let now = blocking(core, |core| {
        let each = core.native.processes().into_iter().filter_map(|(id, _)| Some((core.apps.data_dir(&id)?, id)));
        each.map(|(dir, id)| (id, evuios_store::folder_size(&dir))).collect::<BTreeMap<_, _>>()
    });
    let now = now.await;
    let grown = now.iter().filter_map(|(id, n)| Some((id, n.saturating_sub(*written.get(id)?))));
    let worst = grown.max_by_key(|(_, n)| *n).filter(|(_, n)| *n >= FILLING).map(|(id, _)| id.clone());
    if let Some(id) = worst {
        end(core, &id, &format!("还在往快满的车机里写文件，已经存了 {}，已停止", size(now[&id]))).await;
    }
    *written = now;
}

async fn end(core: &Arc<Core>, app_id: &str, why: &str) {
    // First what takes no time.
    core.windows.close_of(app_id);
    store::halt_programs(core, app_id).await;
    let _ = evuios_store::remove_tree(&native::runtime_dir(core, app_id));
    core.native.explain(app_id, why);
    core.plugins.explain(app_id, why);
    core.logs.add(app_id, "system", "warn", why);
    core.audit(app_id, None, "system", why);
    notices::show(core, app_id, "usage", &format!("{why}。需要时可以在设置里重新启动"), "warning");
    core.bus.send(To::System, "state.changed", json!({}));
}

/// For the settings. Looks at every file, so it takes a moment.
pub fn view(core: &Core) -> Value {
    let used = all_memory_by_app(core);
    let apps = core.apps.snapshot().apps;
    let each = apps.values().map(|a| {
        let (m, id) = (a.manifest(), &a.manifest().app_id);
        let runs = |v: Value| v["running"] == true;
        json!({
            "app_id": id, "name": m.name, "program_bytes": program_size(core, id), "data_bytes": data_size(core, id), "memory_bytes": used.get(id),
            "background": m.works_behind(), "saving": core.files.view(id).len(), "running": runs(core.plugins.view(id)) || runs(core.native.view(core, id)) || core.modules.is_on(id),
        })
    });
    let kept = |a: Option<Amount>, kept: fn(u64) -> u64| a.map(|a| json!({"total": a.total, "free": a.free, "kept": kept(a.total)}));
    json!({"memory": kept(memory(core), memory_kept), "space": kept(space(core), space_kept), "apps": each.collect::<Vec<_>>()})
}

pub fn data_size(core: &Core, app_id: &str) -> u64 {
    core.apps.data_dir(app_id).map_or(0, |d| evuios_store::folder_size(&d))
}

/// With the version before, which is kept for going back.
pub fn program_size(core: &Core, app_id: &str) -> u64 {
    core.apps.dir(app_id).and_then(|d| d.parent().map(evuios_store::folder_size)).unwrap_or(0)
}

/// `None` when nothing runs or nothing is known.
pub fn memory_size(core: &Core, app_id: &str) -> Option<u64> {
    all_memory_by_app(core).remove(app_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_car_keeps_fits_small_and_large_computers() {
        const GB: u64 = 1024 * MB;
        assert_eq!([2, 8, 16, 64].map(|n| memory_kept(n * GB) / MB), [256, 409, 512, 512]);
        assert_eq!([2, 16].map(|n| memory_easy(n * GB) / MB), [768, 1536]);
        assert_eq!([4, 32, 172].map(|n| space_kept(n * GB) / MB), [200, 655, 1024]);
        assert_eq!([0, 900 * MB, 1000 * MB, 1536 * MB].map(size), ["0 MB", "900 MB", "1.0 GB", "1.5 GB"]);
    }
}
