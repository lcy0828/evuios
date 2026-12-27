//! The owner's word on an app that goes on as root by itself: with its [`native`] program, or with the
//! [`module`] it puts into the car. It is asked for when it is first needed, and one word covers both.
//! What an app does once and for a moment is asked in `api`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use evpkg_spec::{Cap, Grant, Manifest};
use evuios_api::{ApiError, ErrorCode};
use tokio::sync::Notify;

use crate::core::Core;
use crate::prompts::{self, At, Deed};
use crate::{module, native, wants};

#[derive(Default)]
pub struct Consent {
    /// The owner has agreed until it ends, and wants to be asked again after that.
    once: Mutex<BTreeSet<String>>,
    /// Apps about whose rights the owner has just decided, see [`keep_in_step`].
    decided: Mutex<BTreeSet<String>>,
    changed: Notify,
}

impl Consent {
    /// The owner has changed their mind about `Cap::Root`.
    pub fn decided(&self, app_id: &str) {
        self.decided.lock().unwrap().insert(app_id.into());
        self.changed.notify_one();
    }

    pub fn is_once(&self, app_id: &str) -> bool {
        self.once.lock().unwrap().contains(app_id)
    }

    /// Whatever ends now is about to start again, and that is not a new question.
    pub fn still(&self, app_id: &str) {
        self.once.lock().unwrap().insert(app_id.into());
    }

    pub fn over(&self, app_id: &str) {
        self.once.lock().unwrap().remove(app_id);
    }
}

pub fn wants_root(m: &Manifest) -> bool {
    native::wants_root(m) || m.module.is_some()
}

pub fn may_be_root(core: &Core, app_id: &str) -> bool {
    match core.grant(app_id, Cap::Root) {
        Grant::Always => true,
        Grant::EveryTime => core.consent.is_once(app_id),
        _ => false,
    }
}

fn deed(core: &Core, m: &Manifest) -> Deed {
    let wants = match (m.module.is_some(), native::wants_root(m)) {
        (true, true) => "修改车机系统，并使用最高权限",
        (true, false) => "修改车机系统",
        _ => "使用最高权限",
    };
    let back = if m.module.is_some() { "停用它或者重启车机后，被它替换的系统文件会恢复原样，另外改过的东西不会。" } else { "以后收回权限，改过的东西也不会还原。" };
    Deed {
        wants: wants.into(),
        button: "允许这一次".into(),
        caution: format!("它能查看和修改车机里的一切，包括其他应用的数据。{back}"),
        code: module::announced(core, m),
    }
}

/// Asks the owner, and starts what has been waiting for it.
pub async fn ask(core: &Arc<Core>, m: &Manifest, at: At<'_>) -> Result<(), ApiError> {
    prompts::act(core, m, Cap::Root, &deed(core, m), at).await?;
    if core.grant(&m.app_id, Cap::Root) == Grant::EveryTime {
        core.consent.still(&m.app_id);
    }
    core.wants.decided(&m.app_id, &Cap::Root.into());
    start(core, &m.app_id);
    Ok(())
}

/// For whoever starts something without having been allowed to. A plugin or a program has no page on
/// which anybody could be asked.
pub async fn or_ask(core: &Arc<Core>, m: &Manifest, session: Option<&str>) -> Result<(), ApiError> {
    match session {
        Some(s) => ask(core, m, At::Session(s)).await,
        None if core.grant(&m.app_id, Cap::Root) == Grant::Deny => Err(ErrorCode::PermissionDenied.into()),
        None => Err(wants::note(core, m, Cap::Root)),
    }
}

fn start(core: &Arc<Core>, app_id: &str) {
    module::start(core, app_id);
    native::start(core, app_id);
}

/// Does at once what the owner has decided in the settings, and not only when the car next starts.
pub async fn keep_in_step(core: Arc<Core>) {
    loop {
        core.consent.changed.notified().await;
        let decided = std::mem::take(&mut *core.consent.decided.lock().unwrap());
        for id in &decided {
            let Some(m) = core.apps.manifest(id).filter(wants_root) else { continue };
            match core.grant(id, Cap::Root) {
                Grant::Always => start(&core, id),
                // What they have agreed to goes on until it ends.
                Grant::EveryTime => {}
                _ => {
                    if native::wants_root(&m) {
                        native::stop(&core, id).await;
                    }
                    module::leave(&core, id);
                }
            }
        }
    }
}
