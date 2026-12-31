//! Getting apps onto the car and off it again.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use evpkg_spec::{Cap, Grant, KeyTransfer, Manifest, SignedEnvelope};
use evuios_api::{ApiError, ErrorCode};
use evuios_apps::installed::{InstallError, Prepared, Request};
use evuios_apps::sources::{Offer, Source};
use evuios_scanner::{FindingLevel, MAX_PLUGIN_BYTES};
use evuios_store::Received;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::{Instant, interval_at};

use crate::bus::To;
use crate::core::{Core, publisher_zh};
use crate::session::random_hex;
use crate::{fetch, launcher, module, native, partners, plugins, receive, updates, usage};

/// How long something waits for the owner, who may be busy with something else, or gone for the night.
const REVIEW_TIME: Duration = Duration::from_secs(12 * 3600);
/// Of different apps. More than that nobody has looked at.
const MAX_HELD: usize = 16;
/// Most apps are there before anybody could have read how far they are.
const SAY_AFTER: Duration = Duration::from_millis(700);
const SAY_EVERY: Duration = Duration::from_millis(500);
/// Where a source is. Some addresses carry a long signature.
pub const MAX_URL: usize = 2000;
/// What it offers, with the icon of each app.
const MAX_INDEX: usize = 64 * 1024 * 1024;

pub fn not_installed(why: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::InstallFailed, why)
}

fn text(e: InstallError) -> String {
    match e {
        InstallError::Refused(r) => {
            let all: Vec<&str> = r.findings.iter().filter(|f| f.level == FindingLevel::Block).map(|f| f.message.as_str()).collect();
            if all.is_empty() { r.first_reason().to_owned() } else { all.join("；") }
        }
        InstallError::PublisherChanged => "已安装的同名应用来自另一个发布者。如果确实要换，请先卸载原来的应用".into(),
        InstallError::Unsigned => "安装包没有签名。只有打开开发者模式后才能安装这类包".into(),
        InstallError::Io(e) => format!("写入失败，原来的版本没有变化：{e}"),
    }
}

// ---------------------------------------------------------------- sources

const STORE_URL: &str = "https://dl.evui.cn/store/repo.json";

pub fn is_catalog(core: &Core, source: &Source) -> bool {
    source.url == STORE_URL && core.store_key.as_ref() == Some(&source.pubkey)
}

fn bundled_url(core: &Core) -> String {
    format!("file://{}", core.cfg.store_root.join("local-repos/repo.json").display())
}

/// The file with a longer name in the same place. What follows a `?` is a key that opens both.
fn next_to(url: &str, more: &str) -> String {
    let (file, rest) = url.split_at(url.find('?').unwrap_or(url.len()));
    format!("{file}{more}{rest}")
}

pub async fn sync(core: &Core, url: &str) -> Result<Source, String> {
    if url.len() > MAX_URL || !["https://", "http://", "file://"].iter().any(|p| url.starts_with(p)) {
        return Err("地址应以 https:// 开头".into());
    }
    let root = &core.cfg.store_root;
    let r = async {
        let index = fetch::download(url, root, MAX_INDEX).await?;
        let sig = fetch::download(&next_to(url, ".sig.json"), root, 64 * 1024).await.map_err(|e| format!("读不到签名文件：{e}"))?;
        let pinned = if url == STORE_URL {
            core.store_key.as_deref()
        } else {
            core.official_key.as_deref().filter(|_| url == bundled_url(core) || Some(url) == updates::ONLINE_SOURCE)
        };
        core.sources.accept(url, &index, &sig, pinned, core.now())
    };
    let r = r.await;
    match &r {
        Ok(_) => crate::car_table::refresh(core),
        Err(e) => core.sources.note_error(url, e),
    }
    r
}

pub async fn sync_all(core: &Arc<Core>) {
    // Remember each default once, even when offline. A failed fetch is retried on the
    // next sync, while removing one source never opts the owner back into either.
    if let (Some(url), Some(key)) = (updates::ONLINE_SOURCE, core.official_key.as_deref())
        && !core.settings.read(|s| s.online_source_done)
        && core.sources.remember(url, "EvuiOS 系统更新", key).is_ok()
    {
        let _ = core.settings.change(|s| s.online_source_done = true);
    }
    if let Some(key) = core.store_key.as_deref()
        && !core.settings.read(|s| s.store_source_done)
        && core.sources.remember(STORE_URL, "EvuiOS 应用商店", key).is_ok()
    {
        let _ = core.settings.change(|s| s.store_source_done = true);
    }
    for url in core.sources.urls() {
        if let Err(e) = sync(core, &url).await {
            tracing::warn!(url, e, "source not updated");
        }
    }
    crate::backup::bring_back(core).await;
    core.bus.send(To::System, "state.changed", json!({}));
}

// ---------------------------------------------------------------- installing

pub fn find_offer(core: &Core, app_id: &str, source_url: &str) -> Option<Offer> {
    let mine = core.sources.offers_of(app_id).into_iter().filter(|o| o.source_url == source_url);
    mine.reduce(|a, b| if evuios_apps::newer(&a.entry.manifest.version, &b.entry.manifest.version) { b } else { a })
}

/// Something that is on its way from a source.
pub struct Fetching {
    name: String,
    have: AtomicU64,
    all: u64,
    stop: Notify,
    /// The app that has asked for it. `None`: the owner, or EvuiOS by itself.
    by: Option<String>,
}

/// As long as it is on its way, and no longer.
struct OnItsWay<'a> {
    core: &'a Core,
    app_id: &'a str,
    it: Arc<Fetching>,
}

impl<'a> OnItsWay<'a> {
    fn begin(core: &'a Core, m: &'a Manifest, all: u64, by: Option<&str>) -> Result<Self, ApiError> {
        let it = Arc::new(Fetching { name: m.name.clone(), have: AtomicU64::new(0), all, stop: Notify::new(), by: by.map(Into::into) });
        let mut r = core.runtime.lock().unwrap();
        if r.fetching.contains_key(&m.app_id) {
            return Err(not_installed(format!("“{}”已经在下载了", m.name)));
        }
        r.fetching.insert(m.app_id.clone(), it.clone());
        Ok(Self { core, app_id: &m.app_id, it })
    }

    async fn tell(&self) -> Infallible {
        let mut every = interval_at(Instant::now() + SAY_AFTER, SAY_EVERY);
        loop {
            every.tick().await;
            self.core.bus.send(To::System, "install.progress", progress(self.app_id, &self.it));
            self.tell_app(if self.it.have.load(Relaxed) < self.it.all { "downloading" } else { "checking" });
        }
    }

    fn tell_app(&self, state: &str) {
        if let Some(by) = &self.it.by {
            let v = json!({"app_id": self.app_id, "have": self.it.have.load(Relaxed), "all": self.it.all, "state": state});
            self.core.bus.send(To::App(by.clone()), "store.progress", v);
        }
    }
}

impl Drop for OnItsWay<'_> {
    fn drop(&mut self) {
        self.core.runtime.lock().unwrap().fetching.remove(self.app_id);
        self.core.bus.send(To::System, "install.progress", json!({"app_id": self.app_id, "over": true}));
        self.tell_app("over");
    }
}

/// Once `have` is all there is, it is being unpacked and checked.
fn progress(app_id: &str, f: &Fetching) -> Value {
    json!({"app_id": app_id, "name": f.name, "have": f.have.load(Relaxed), "all": f.all})
}

/// Nobody wants to wait for it any more. `by`: an app can only end what it has asked for itself.
pub fn stop_fetching(core: &Core, app_id: &str, by: Option<&str>) -> bool {
    let r = core.runtime.lock().unwrap();
    let f = r.fetching.get(app_id).filter(|f| by.is_none() || f.by.as_deref() == by);
    f.inspect(|f| f.stop.notify_one()).is_some()
}

/// Ends everything that this app has asked for: it is gone, or may not do that any more.
pub fn stop_for(core: &Core, by: &str) {
    let r = core.runtime.lock().unwrap();
    r.fetching.values().filter(|f| f.by.as_deref() == Some(by)).for_each(|f| f.stop.notify_one());
}

pub async fn fetch_offer(core: &Arc<Core>, o: &Offer, by: Option<&str>) -> Result<Prepared, ApiError> {
    let (e, want) = (&o.entry, &o.entry.manifest);
    let url = fetch::file_of(&o.source_url, &e.download_url).map_err(not_installed)?;
    usage::room_for(core, e.size_bytes.saturating_add(e.unpacked_bytes)).map_err(|m| ApiError::new(ErrorCode::QuotaExceeded, m))?;
    let way = OnItsWay::begin(core, want, e.size_bytes, by)?;
    let mut look = |have: u64, _: Option<u64>| {
        way.it.have.store(have, Relaxed);
        if have > e.size_bytes {
            return Err(not_installed("下载到的文件比软件源里写的大，没有安装"));
        }
        usage::may_store(core, e.size_bytes - have)
    };
    let work = async {
        let packed = receive::download(&url, &core.cfg.store_root, &core.apps.receiving(), &mut look).await?;
        check(core, packed, Some(e.signature.clone()), e.key_transfer.clone(), Some(o.source_url.clone())).await.map_err(not_installed)
    };
    let p = tokio::select! {
        p = work => p?,
        () = way.it.stop.notified() => return Err(ApiError::new(ErrorCode::CancelledByOwner, "已取消下载")),
        never = way.tell() => match never {},
    };
    let got = &p.package.manifest;
    if (&got.app_id, &got.version) != (&want.app_id, &want.version) {
        return Err(not_installed("下载到的应用和软件源里写的不一致"));
    }
    Ok(p)
}

/// Everything that takes time, without holding anything up.
pub async fn check(
    core: &Arc<Core>,
    packed: Received,
    signature: Option<SignedEnvelope>,
    transfer: Option<KeyTransfer>,
    source: Option<String>,
) -> Result<Prepared, String> {
    let c = core.clone();
    let done = tokio::task::spawn_blocking(move || {
        let developer_mode = c.settings.read(|s| s.developer_mode);
        // Unpacked, next to the version that is there already.
        let room = &mut |bytes| usage::room_for(&c, bytes);
        let r = Request { packed, signature: signature.as_ref(), transfer: transfer.as_ref(), source, developer_mode, room };
        let p = c.apps.prepare(r).map_err(text)?;
        if let Some(plugin) = &p.package.manifest.plugin {
            let wasm = p.package.read(&plugin.module, MAX_PLUGIN_BYTES).ok_or_else(|| format!("包里没有 {}", plugin.module))?;
            evuios_plugin_host::validate(&wasm)?;
        }
        Ok(p)
    });
    done.await.map_err(|_| "内部错误".to_owned())?
}

/// Whether the owner has to agree first. An update goes ahead: what it asks for now and did not
/// before is asked when it is used for the first time, as with everything else.
pub fn needs_review(p: &Prepared) -> bool {
    p.replaces.is_none() || p.publisher == evuios_apps::UNSIGNED
}

/// Whether what is there now is an older version of it.
pub fn is_newer(p: &Prepared) -> bool {
    p.replaces.as_ref().is_some_and(|old| evuios_apps::newer(old, &p.package.manifest.version))
}

/// What the owner sees before agreeing.
pub fn review(core: &Core, id: &str, p: &Prepared, by: Option<&str>) -> Value {
    let m = &p.package.manifest;
    let title = match &p.replaces {
        None => format!("安装“{}” {}？", m.name, m.version),
        Some(_) if is_newer(p) => format!("更新“{}”到 {}？", m.name, m.version),
        Some(old) if *old == m.version => format!("把“{}” {} 重新装一遍？", m.name, m.version),
        Some(old) => format!("把“{}”从 {old} 换成 {}？", m.name, m.version),
    };
    let permissions: Vec<Value> = m
        .caps()
        .into_iter()
        .map(|c| {
            json!({"cap": c, "title": c.title_zh(), "description": c.description_zh(), "level": c.level(),
                   "reason": m.reason_for(c), "new": p.new_permissions.contains(&c)})
        })
        .collect();
    let mut warnings: Vec<String> = Vec::new();
    if let Some((by, w)) = core.sources.withdrawn(&m.app_id, &m.version, &p.publisher, p.source.as_deref()) {
        warnings.push(format!("软件源“{by}”已经撤下这个版本：{}。", w.reason.trim_end_matches('。')));
    }
    if p.publisher == evuios_apps::UNSIGNED {
        warnings.push("没有签名，无法确认是谁做的，也无法确认内容没有被改过。".into());
    }
    warnings.extend(m.may_leave_zh(&m.caps()));
    let missing: Vec<&String> = m.platform.features.iter().filter(|f| core.unavailable(f).is_some()).collect();
    if !missing.is_empty() {
        warnings.push("这台车目前缺少它需要的部分功能，可能无法完整使用。".into());
    }
    let findings: Vec<Value> = p.package.report.findings.iter().map(|f| json!({"level": f.level, "file": f.file, "message": f.message})).collect();
    let publisher = publisher_zh(p.official, &p.publisher, m);
    json!({"id": id, "title": title, "by": by.map(|b| core.app_name(b)), "app_id": m.app_id, "name": m.name, "version": m.version, "summary": m.summary, "publisher": publisher,
        "official": p.official, "high": m.declares(Cap::Root), "replaces": p.replaces, "permissions": permissions, "domains": m.network.domains, "devices": m.devices.iter().map(|d| &d.title).collect::<Vec<_>>(), "new_domains": p.new_domains,
        "warnings": warnings, "findings": findings, "background": m.works_behind(), "while_off": m.works_while_off(), "bytes": p.package.report.bytes})
}

/// A checked package that waits for the owner.
pub struct Held {
    since: Instant,
    view: Value,
    package: Prepared,
    /// The app that has asked for it. `None`: somebody with the owner's key, or a phone.
    by: Option<String>,
    /// The owner is looking at the question.
    asking: bool,
}

impl Held {
    fn is_for(&self, app_id: &str) -> bool {
        self.package.package.manifest.app_id == app_id
    }
}

/// Keeps a checked package until the owner has decided. One of the same app that is still waiting has
/// had its time. `asking`: whoever has it asks at once.
pub fn hold(core: &Arc<Core>, p: Prepared, by: Option<&str>, asking: bool) -> Value {
    let (id, app_id) = (random_hex::<8>(), p.package.manifest.app_id.clone());
    let held = Held { since: Instant::now(), view: review(core, &id, &p, by), package: p, by: by.map(Into::into), asking };
    let view = held.view.clone();
    let oldest = {
        let mut r = core.runtime.lock().unwrap();
        let oldest = r.pending_installs.iter().min_by_key(|(_, h)| h.since).map(|(id, _)| id.clone()).filter(|_| r.pending_installs.len() >= MAX_HELD);
        r.pending_installs.insert(id.clone(), held);
        oldest
    };
    let_go(core, |i, h| i != id && (h.is_for(&app_id) || Some(i) == oldest.as_deref()));
    let core = core.clone();
    tokio::spawn(async move {
        tokio::time::sleep(REVIEW_TIME).await;
        let_go(&core, |i, _| i == id);
    });
    view
}

/// Removing the files of such a package can take a while, so nobody waits for it.
pub fn let_go(core: &Core, which: impl Fn(&str, &Held) -> bool) {
    let gone: Vec<Held> = {
        let mut r = core.runtime.lock().unwrap();
        let ids: Vec<String> = r.pending_installs.iter().filter(|(id, h)| which(id, h)).map(|(id, _)| id.clone()).collect();
        ids.iter().filter_map(|id| r.pending_installs.remove(id)).collect()
    };
    if !gone.is_empty() {
        tokio::task::spawn_blocking(move || drop(gone));
    }
    core.bus.send(To::System, "state.changed", json!({}));
}

/// Everything that waits for the owner to come by.
pub fn waiting(core: &Core) -> Vec<Value> {
    core.runtime.lock().unwrap().pending_installs.values().filter(|h| !h.asking).map(|h| h.view.clone()).collect()
}

/// How many of them this app has asked for.
pub fn waiting_for(core: &Core, by: &str) -> usize {
    core.runtime.lock().unwrap().pending_installs.values().filter(|h| h.by.as_deref() == Some(by)).count()
}

/// Nobody was there to be asked.
pub fn ask_later(core: &Core, id: &str) {
    if let Some(h) = core.runtime.lock().unwrap().pending_installs.get_mut(id) {
        h.asking = false;
    }
    core.bus.send(To::System, "state.changed", json!({}));
}

/// What such an app looks like, and where its files are.
pub fn held(core: &Core, app_id: &str) -> Option<(Manifest, PathBuf)> {
    let r = core.runtime.lock().unwrap();
    let p = &r.pending_installs.values().find(|h| h.is_for(app_id))?.package.package;
    Some((p.manifest.clone(), p.dir()))
}

pub async fn commit_held(core: &Arc<Core>, id: &str) -> Result<String, String> {
    let held = core.runtime.lock().unwrap().pending_installs.remove(id);
    let held = held.ok_or("安装请求已过期，请重新开始")?;
    commit(core, held.package, held.by.as_deref()).await
}

pub async fn commit(core: &Arc<Core>, p: Prepared, by: Option<&str>) -> Result<String, String> {
    let c = core.clone();
    let looked = tokio::task::spawn_blocking(move || (module::stays(&c, &p.package), p)).await;
    let (stays, p) = looked.map_err(|_| "内部错误")?;
    let id = p.package.manifest.app_id.clone();
    let updating = p.replaces.is_some();
    let mut news = String::new();
    if updating && !p.new_permissions.is_empty() {
        news += &format!("，新增权限：{}", p.new_permissions.iter().map(|c| c.title_zh()).collect::<Vec<_>>().join("、"));
    }
    if updating && !p.new_domains.is_empty() {
        let any = p.package.manifest.any_website();
        news += &format!("，新增网站：{}", if any { "任何网站".into() } else { p.new_domains.join("、") });
    }
    if let Some(by) = by {
        news += &format!("，由“{}”请求", core.app_name(by));
    }
    core.logs.say_again(&id);
    if updating {
        core.bus.send(To::App(id.clone()), "app.suspend", json!({"reason": "正在更新"}));
    }
    halt_programs(core, &id).await;
    if !stays {
        module::stop(core, &id).await;
    }
    let c = core.clone();
    let done = tokio::task::spawn_blocking(move || c.apps.commit(p, c.now()).map_err(text)).await;
    let done = done.map_err(|_| "内部错误".to_owned()).and_then(|r| r);
    if done.is_ok() {
        crate::backup::settle(core, &id);
        // What is still waiting has been compared with a version that is not there any more.
        let_go(core, |_, h| h.is_for(&id));
    }
    // Also after a failure: the old version is still there and keeps running.
    activate(core, &id);
    let app = done?;
    if app.manifest().theme.is_some() || app.manifest().appearance.is_some() {
        let c_skin = core.clone();
        let _ = tokio::task::spawn_blocking(move || crate::car_skin::sync_all(&c_skin)).await;
        core.theme_changed();
    }
    tracing::info!(app = id, version = app.manifest().version, "installed");
    core.audit(&id, None, "system", &format!("{}版本 {}{news}", if updating { "更新到" } else { "安装了" }, app.manifest().version));
    core.bus.send(To::App(id.clone()), "app.reload", json!({}));
    core.bus.send(To::System, "state.changed", json!({"app_id": id}));
    Ok(id)
}

pub async fn halt(core: &Core, app_id: &str) {
    halt_programs(core, app_id).await;
    module::stop(core, app_id).await;
}

/// All that runs. What it has changed in the car stays.
pub async fn halt_programs(core: &Core, app_id: &str) {
    plugins::stop(core, app_id).await;
    native::stop(core, app_id).await;
    // Last, because the other two may have something to put back.
    core.root.end_and_wait(app_id).await;
    core.provided.forget_app(core, app_id);
}

/// Icon and background parts, according to what is installed and allowed.
pub fn activate(core: &Arc<Core>, app_id: &str) {
    let (Some(m), Some(dir)) = (core.apps.manifest(app_id), core.apps.dir(app_id)) else { return };
    if core.is_app_hidden(app_id) {
        if !core.cfg.dev {
            launcher::remove_app(app_id);
        }
        return;
    }
    if !core.cfg.dev {
        if launcher::wants_icon(core, &m) {
            launcher::put_app_for_core(core, &m, &dir);
        } else {
            launcher::remove_app(app_id);
        }
        for s in core.settings.read(|s| s.shortcuts.get(app_id).cloned().unwrap_or_default()) {
            launcher::put_shortcut(app_id, &s, core.port());
        }
    }
    if core.apps.is_here(app_id) {
        start_behind(core, app_id);
    }
}

/// The parts of it that need no page.
pub fn start_behind(core: &Arc<Core>, app_id: &str) {
    plugins::start(core, app_id);
    module::start(core, app_id);
    // Waits for what the module puts into the car.
    native::start(core, app_id);
}

pub async fn roll_back(core: &Arc<Core>, app_id: &str) -> Result<(), String> {
    halt(core, app_id).await;
    let r = core.apps.roll_back(app_id);
    activate(core, app_id);
    match r {
        Ok(Some(a)) => {
            if a.manifest().theme.is_some() || a.manifest().appearance.is_some() {
                let c_skin = core.clone();
                let _ = tokio::task::spawn_blocking(move || crate::car_skin::sync_all(&c_skin)).await;
                core.theme_changed();
            }
            core.audit(app_id, None, "system", &format!("退回到版本 {}", a.manifest().version));
            core.bus.send(To::App(app_id.into()), "app.reload", json!({}));
            core.bus.send(To::System, "state.changed", json!({"app_id": app_id}));
            Ok(())
        }
        Ok(None) => Err("没有保留上一个版本".into()),
        Err(e) => Err(format!("退回失败：{e}")),
    }
}

/// An app that puts things back before it goes. Nothing of it is started as long as this is there.
struct Leaving<'a>(&'a Core, &'a str);

impl<'a> Leaving<'a> {
    fn begin(core: &'a Core, app_id: &'a str) -> Result<Self, String> {
        let first = core.runtime.lock().unwrap().leaving.insert(app_id.into());
        if first { Ok(Self(core, app_id)) } else { Err(format!("正在卸载“{}”", core.app_name(app_id))) }
    }
}

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.0.runtime.lock().unwrap().leaving.remove(self.1);
    }
}

/// Before everything is erased, or EvuiOS itself goes. Answers which apps could not put things back, and
/// why. `go_on`: all of them run as before then, in case the owner wants to look into it first.
pub async fn clean_up_all(core: &Arc<Core>, delete_data: bool, go_on: bool) -> Vec<(String, String)> {
    let mut all = tokio::task::JoinSet::new();
    for id in core.apps.ids().into_iter().filter(|id| core.apps.manifest(id).is_some_and(|m| m.cleanup.is_some() || m.module.is_some())) {
        let core = core.clone();
        all.spawn(async move {
            let why = {
                let _leaving = Leaving::begin(&core, &id).ok()?;
                halt(&core, &id).await;
                native::clean_up(&core, &id, delete_data).await
            };
            Some((why, id))
        });
    }
    let all: Vec<_> = all.join_all().await.into_iter().flatten().collect();
    let mut left: Vec<_> = all.iter().filter_map(|(why, id)| Some((core.app_name(id), why.clone()?))).collect();
    if go_on && !left.is_empty() {
        all.iter().for_each(|(_, id)| activate(core, id));
    }
    left.sort();
    left
}

/// Answers what the owner should know about what the app has left behind, if anything.
pub async fn uninstall(core: &Arc<Core>, app_id: &str, delete_data: bool) -> Result<Option<String>, String> {
    if let Some(why) = why_it_stays(core, app_id) {
        return Err(why);
    }
    let name = core.app_name(app_id);
    let leaving = Leaving::begin(core, app_id)?;
    halt(core, app_id).await;
    core.files.stop(app_id, None).await;
    let left = native::clean_up(core, app_id, delete_data).await;
    let data = core.apps.data_dir(app_id);
    if let Some(d) = &data {
        core.shelves.at(d.clone()).close().await;
    }
    let gone = core.apps.uninstall(app_id, delete_data, core.now());
    if let Some(d) = &data {
        core.shelves.forget(d);
    }
    drop(leaving);
    match gone {
        Ok(Some(_)) => {}
        Ok(None) => return Err("应用没有安装".into()),
        Err(e) => {
            activate(core, app_id);
            return Err(format!("卸载失败：{e}"));
        }
    }
    let_go(core, |_, h| h.is_for(app_id) || h.by.as_deref() == Some(app_id));
    stop_for(core, app_id);
    native::forget_app(core, app_id);
    module::forget_app(core, app_id);
    core.provided.forget_app(core, app_id);
    core.statusbar.clear_app_item(app_id);
    core.vehicle.release(app_id);
    if core.is_kept_awake_by(app_id) {
        core.end_keep_awake();
    }
    let (windows, id) = (core.windows.clone(), app_id.to_owned());
    let _ = tokio::task::spawn_blocking(move || windows.forget_app(&id)).await;
    let _ = core.grants.change(|g| g.remove(app_id));
    partners::forget_app(core, app_id);
    core.wants.forget_app(app_id);
    core.prompts.forget_app(app_id);
    let _ = core.devices.links.change(|l| l.remove(app_id));
    let _ = core.settings.change(|s| s.forget_app(app_id));
    let _ = std::fs::remove_file(crate::car_skin::custom_drawer_icon_path(core, app_id));
    {
        let c_skin = core.clone();
        let _ = tokio::task::spawn_blocking(move || crate::car_skin::sync_all(&c_skin)).await;
    }
    core.theme_changed();
    core.sessions.end_app(app_id);
    core.notices.forget_app(app_id);
    core.logs.forget_app(app_id);
    core.automations.forget_app(app_id);
    core.raw_snapshots.lock().unwrap().remove(app_id);
    core.limits.lock().unwrap().forget(app_id);
    if !core.cfg.dev {
        launcher::remove_app(app_id);
    }
    core.audit(app_id, None, "system", &format!("卸载了“{name}”{}", left.iter().map(|l| format!("。{l}")).collect::<String>()));
    core.bus.send(To::System, "state.changed", json!({"app_id": app_id}));
    Ok(left)
}

// ---------------------------------------------------------------- what comes with EvuiOS

/// `local-repos/preinstalled.json`: what a release puts on the car by itself.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Preinstalled {
    /// A part of EvuiOS. The owner cannot remove it, it comes back whenever it is missing, and nobody is
    /// asked whether it may run as root.
    built_in: BTreeSet<String>,
    /// A signed built-in may keep an authenticated connection through a planned upgrade.
    upgrade_channels: BTreeSet<String>,
    /// So is this. It is opened from the settings, and has no icon of its own.
    in_settings: BTreeSet<String>,
    /// Bundled apps kept in the repository/data but hidden from default UI & launcher unless the
    /// owner explicitly enables them in Advanced settings.
    hidden: BTreeSet<String>,
    /// What the owner removes stays away, and like everything else in the bundled source it is offered in
    /// the store.
    once: BTreeSet<String>,
    /// Legacy official apps superseded by built-in Settings/UI; automatically removed on upgrade.
    retired: BTreeSet<String>,
}

impl Preinstalled {
    pub fn read(root: &Path) -> Self {
        let list = std::fs::read(root.join("local-repos/preinstalled.json")).ok();
        list.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn is_in_settings(&self, app_id: &str) -> bool {
        self.in_settings.contains(app_id)
    }

    pub fn is_hidden(&self, app_id: &str) -> bool {
        self.hidden.contains(app_id)
    }

    pub fn hidden_ids(&self) -> Vec<String> {
        self.hidden.iter().cloned().collect()
    }

    pub fn upgrade_channel(&self, app_id: &str) -> bool {
        self.built_in.contains(app_id) && self.upgrade_channels.contains(app_id)
    }

    fn is_part(&self, app_id: &str) -> bool {
        self.built_in.contains(app_id) || self.is_in_settings(app_id)
    }
}

pub fn why_it_stays(core: &Core, app_id: &str) -> Option<String> {
    let why = || format!("“{}”是 EvuiOS 的一部分，不能卸载。不想让它在后台运行，可以在设置里关掉", core.app_name(app_id));
    core.preinstalled.is_part(app_id).then(why)
}

/// What nobody is asked about, because having EvuiOS answers it: a store that comes with it is there to
/// install apps, and what is a part of it may run as root like the rest of it. Whatever the owner has decided
/// about that stays, also to be asked.
fn may_from_the_start(core: &Core, app_id: &str, is_new: bool) {
    let Some(a) = core.apps.get(app_id).filter(|a| a.official) else { return };
    let store = [Cap::Apps, Cap::Install].into_iter().filter(|_| is_new);
    // An unprofiled car should not start a hotspot or projection on first install.
    let ask_first = core.basic_mode && matches!(app_id, "evui.connect" | "evui.hotspot");
    let root = (core.preinstalled.built_in.contains(app_id) && !ask_first).then_some(Cap::Root);
    let is_open = |c: &Cap| a.manifest().declares(*c) && core.grants.read(|g| g.get(app_id).is_none_or(|of| !of.contains_key(c)));
    for cap in store.chain(root).filter(is_open) {
        let _ = core.set_grant(app_id, cap, Grant::Always);
    }
}

pub async fn install_bundled(core: &Arc<Core>) {
    // Automatically clean up retired official apps superseded by built-in system UI (e.g. legacy `evui.workshop`).
    let retired: Vec<String> = core
        .preinstalled
        .retired
        .iter()
        .filter(|id| core.apps.get(id).is_some_and(|a| a.official))
        .cloned()
        .collect();
    for id in retired {
        match uninstall(core, &id, true).await {
            Ok(_) => tracing::info!(app = %id, "removed retired legacy bundled app"),
            Err(e) => tracing::warn!(app = %id, e, "could not remove retired legacy bundled app"),
        }
    }
    let url = bundled_url(core);
    if !core.cfg.store_root.join("local-repos/repo.json").exists() {
        return;
    }
    if let Err(e) = sync(core, &url).await {
        tracing::error!(e, "the bundled source is not usable");
        return;
    }
    let ids: BTreeSet<String> =
        core.sources.offers().into_iter().filter(|o| o.source_url == url && o.official).map(|o| o.entry.manifest.app_id).collect();
    for id in ids {
        if core.is_app_hidden(&id) {
            continue;
        }
        let Some(o) = find_offer(core, &id, &url) else { continue };
        let once = core.preinstalled.once.contains(&id) && !core.settings.read(|s| s.bundled.contains(&id));
        let wanted = match core.apps.get(&id) {
            Some(a) => a.official && (evuios_apps::newer(&a.manifest().version, &o.entry.manifest.version) || !core.apps.is_here(&id)),
            None => once || core.preinstalled.is_part(&id),
        };
        let is_new = core.apps.get(&id).is_none();
        if wanted {
            let r = match fetch_offer(core, &o, None).await {
                Ok(p) => commit(core, p, None).await,
                Err(e) => Err(e.message),
            };
            if let Err(e) = r {
                tracing::error!(app = id, e, "bundled app not installed");
                continue;
            }
        }
        may_from_the_start(core, &id, is_new);
        if once {
            let _ = core.settings.change(|s| s.bundled.insert(id));
        }
    }
}
