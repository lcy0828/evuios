//! The rules of apps: which there are, which of them the owner has switched on, and how they read. A rule
//! only ever does what its text says. If the app changes it, it is off again until the owner has seen the
//! new text. What happens once it is on is up to [`engine`].

use evpkg_spec::automation::{Automation, When, is_place};
use evpkg_spec::provide::{Shape, split_name};
use evpkg_spec::{Cap, Grant, Manifest};
use evuios_api::rules::{self, Words};
use evuios_api::{ApiError, Context, ErrorCode, shape};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::{self, Caller};
use crate::core::Core;
use crate::partners::Right;
use crate::{engine, prompts, provided};

const MAX_OWN: usize = 500;

/// What the owner agreed to when they switched it on.
pub fn fingerprint(r: &Automation) -> String {
    hex::encode(&Sha256::digest(serde_json::to_vec(r).unwrap_or_default())[..12])
}

/// Every rule of an app: from the package and added by the app itself.
fn all(core: &Core, m: &Manifest) -> Vec<(Automation, bool, &'static str)> {
    let own = core.settings.read(|s| s.rules.get(&m.app_id).cloned()).unwrap_or_default();
    let on = |r: &Automation| own.enabled.get(&r.id).is_some_and(|f| *f == fingerprint(r));
    let from_package = m.automations.iter().map(|r| (r.clone(), on(r), "manifest"));
    from_package.chain(own.own.iter().map(|r| (r.clone(), on(r), "owner"))).collect()
}

/// Those that are on.
pub fn active(core: &Core, m: &Manifest) -> impl Iterator<Item = Automation> + use<> {
    all(core, m).into_iter().filter(|(_, on, _)| *on).map(|(r, ..)| r)
}

/// Is there one that waits for this event?
pub fn waits_for(core: &Core, m: &Manifest, event: &str) -> bool {
    active(core, m).any(|r| r.starts().any(|w| w == When::Event(event)))
}

fn find(core: &Core, m: &Manifest, id: &str) -> Result<(Automation, bool), ApiError> {
    all(core, m).into_iter().find(|(r, ..)| r.id == id).map(|(r, on, _)| (r, on)).ok_or_else(|| ApiError::invalid("没有这条规则"))
}

pub fn list(core: &Core, m: &Manifest) -> Vec<Value> {
    all(core, m).into_iter().map(|(r, on, source)| json!({"text": describe(core, m, &r).join("\n"), "rule": r, "enabled": on, "source": source})).collect()
}

pub fn put(core: &Core, m: &Manifest, rule: Automation) -> Result<(), ApiError> {
    rules::check(m, &rule).map_err(ApiError::invalid)?;
    if let Some(p) = shape::rule_problems(&rule).into_iter().find(|p| p.kind != shape::Kind::UnknownName) {
        return Err(ApiError::invalid(p.text));
    }
    if m.automations.iter().any(|r| r.id == rule.id) {
        return Err(ApiError::invalid("这个 id 已经被应用自带的规则使用"));
    }
    let r = core.settings.change(|s| {
        let own = &mut s.rules.entry(m.app_id.clone()).or_default().own;
        match own.iter().position(|o| o.id == rule.id) {
            Some(i) => own[i] = rule,
            None if own.len() < MAX_OWN => own.push(rule),
            None => return false,
        }
        true
    });
    core.automations.look_again();
    match r {
        Ok(true) => Ok(()),
        Ok(false) => Err(ApiError::new(ErrorCode::QuotaExceeded, format!("最多 {MAX_OWN} 条规则"))),
        Err(_) => Err(ErrorCode::Internal.into()),
    }
}

pub fn remove(core: &Core, m: &Manifest, id: &str) -> Result<(), ApiError> {
    let r = core.settings.change(|s| {
        let r = s.rules.entry(m.app_id.clone()).or_default();
        r.own.retain(|o| o.id != id);
        if !m.automations.iter().any(|o| o.id == id) {
            r.enabled.remove(id);
        }
    });
    core.automations.look_again();
    r.map_err(|_| ErrorCode::Internal.into())
}

pub async fn set_enabled(core: &Core, m: &Manifest, id: &str, on: bool, session: Option<&str>) -> Result<(), ApiError> {
    let (rule, was) = find(core, m, id)?;
    if on == was {
        return Ok(());
    }
    if on {
        if let Some(name) = refused(core, m, &rule) {
            return Err(ApiError::new(ErrorCode::PermissionDenied, format!("没有启用：你不允许它使用“{name}”，可以在设置里改")));
        }
        prompts::enable_rule(core, m, &rule, session).await?;
        for cap in missing(core, m, &rule) {
            prompts::permission_in_background(core, m, cap, session).await?;
        }
        // An enabled rule that can never do anything would only be puzzling.
        if let Some(cap) = missing(core, m, &rule).first() {
            return Err(ApiError::new(ErrorCode::PermissionDenied, format!("没有启用：还需要“{}”权限，可以在设置里改", cap.title_zh())));
        }
    }
    switch(core, &m.app_id, &rule, on)
}

/// For the settings page, where the owner has the text in front of them already.
pub async fn switch_by_owner(core: &Core, m: &Manifest, id: &str, on: bool) -> Result<(), ApiError> {
    let (rule, was) = find(core, m, id)?;
    if on == was {
        return Ok(());
    }
    if on {
        if let Some(cap) = missing(core, m, &rule).first() {
            return Err(ApiError::new(ErrorCode::PermissionRequired, format!("请先在上面把“{}”改成“始终允许”", cap.title_zh())));
        }
        if let Some(name) = refused(core, m, &rule) {
            return Err(ApiError::new(ErrorCode::PermissionRequired, format!("请先在上面允许它使用“{name}”")));
        }
        // The whole of a command is not in that text.
        if rule.calls().any(|(call, _)| call == "root.run") {
            prompts::enable_rule(core, m, &rule, None).await?;
        }
    }
    switch(core, &m.app_id, &rule, on)
}

/// Permissions it takes that the owner has not given yet, or not for when nobody is looking.
fn missing(core: &Core, m: &Manifest, r: &Automation) -> Vec<Cap> {
    let mut out = Vec::new();
    for (cap, _) in rules::needs(m, r, &|k| chosen(core, m, k)) {
        let grant = core.grant(&m.app_id, cap);
        let short = grant == Grant::WhileUsing && cap.only_in_front();
        if (short || matches!(grant, Grant::Ask | Grant::Deny)) && !out.contains(&cap) {
            out.push(cap);
        }
    }
    out
}

/// An app that it needs and that the owner does not want it to use.
fn refused(core: &Core, m: &Manifest, r: &Automation) -> Option<String> {
    let denied = |app: &String| core.grant_for(&m.app_id, &Right::App(app.clone())) == Grant::Deny;
    rules::helpers(m, r, &|k| chosen(core, m, k)).into_iter().find(denied).map(|app| core.app_name(&app))
}

fn switch(core: &Core, app_id: &str, rule: &Automation, on: bool) -> Result<(), ApiError> {
    let r = core.settings.change(|s| {
        let e = &mut s.rules.entry(app_id.to_owned()).or_default().enabled;
        if on {
            e.insert(rule.id.clone(), fingerprint(rule));
        } else {
            e.remove(&rule.id);
        }
    });
    core.automations.look_again();
    r.map_err(|_| ErrorCode::Internal.into())
}

/// `automation.run`
pub fn run(core: &std::sync::Arc<Core>, m: &Manifest, id: &str, value: Value) -> Result<Value, ApiError> {
    let (rule, on) = find(core, m, id)?;
    if !on {
        return Err(ApiError::new(ErrorCode::PermissionRequired, "这条规则还没有启用"));
    }
    let r = engine::begin(core, &engine::On::new(&m.app_id, rule), value, engine::By::App);
    Ok(json!({"started": r.is_ok(), "reason": r.err()}))
}

fn chosen(core: &Core, m: &Manifest, key: &str) -> Option<Value> {
    core.settings.read(|s| s.values_for(m)).remove(key)
}

// ---------------------------------------------------------------- what it may know

/// The owner read what the rule looks at before switching it on. Saying no to the permission later counts more.
pub fn may_look(core: &Core, m: &Manifest, signal: &str) -> bool {
    let not_denied = |cap| m.declares(cap) && core.grant(&m.app_id, cap) != Grant::Deny;
    match split_name(signal) {
        Some((app, _)) => app == m.app_id || not_denied(Cap::Signals),
        None => !is_place(signal) || not_denied(Cap::Places),
    }
}

/// The same for something that it hands on.
pub fn may_hand_on(core: &Core, m: &Manifest, signal: &str) -> bool {
    let read = |method| api::may(core, m, method, &Value::Null, &Caller { app_id: m.app_id.clone(), ctx: Context::Automation, session: None });
    match split_name(signal) {
        Some((app, _)) => app == m.app_id || read("signals.list"),
        None => read(if is_place(signal) { "places.list" } else { "vehicle.state.get" }),
    }
}

// ---------------------------------------------------------------- how it reads

struct Here<'a>(&'a Core, &'a Manifest);

impl Words for Here<'_> {
    fn manifest(&self) -> &Manifest {
        self.1
    }
    fn signal(&self, name: &str) -> Option<(String, Shape)> {
        provided::signal_words(self.0, name)
    }
    fn action(&self, name: &str, value: &Value) -> Option<(String, bool)> {
        provided::action_words(self.0, &self.1.app_id, name, value)
    }
    fn place(&self, id: &str) -> Option<String> {
        self.0.places.get(id).map(|p| p.name)
    }
    fn chosen(&self, key: &str) -> Option<Value> {
        chosen(self.0, self.1, key)
    }
    fn app(&self, id: &str) -> Option<String> {
        self.0.apps.manifest(id).map(|m| m.name.clone())
    }
    fn asks(&self, cap: Cap) -> bool {
        self.0.grant(&self.1.app_id, cap) == Grant::EveryTime
    }
}

pub fn describe(core: &Core, m: &Manifest, r: &Automation) -> Vec<String> {
    rules::describe(r, &Here(core, m))
}

pub fn describe_step(core: &Core, m: &Manifest, r: &Automation, i: usize) -> String {
    rules::describe_step(r, i, &Here(core, m))
}
