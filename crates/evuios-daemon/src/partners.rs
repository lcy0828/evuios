//! Apps that help each other, and what the owner has said about it.
//!
//! An app can offer things that it does, and its whole program, to others. The owner is asked when one
//! app first wants something of another, and the answer counts for everything that is offered: who may use
//! the garage is a question about two apps, not about each way to do it. The permission `actions` of the
//! app that asks is the switch for all of them together.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use evpkg_spec::provide::{Act, Confirm, Provides};
use evpkg_spec::{Cap, Grant, Manifest, app_site};
use evuios_api::{ApiError, Context, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::Caller;
use crate::core::Core;
use crate::prompts::{self, Deed};
use crate::wants;

/// Something that the owner allows an app, or not.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Right {
    Cap(Cap),
    /// To use what this app offers.
    App(String),
}

const APP: &str = "app:";

impl From<Cap> for Right {
    fn from(c: Cap) -> Self {
        Self::Cap(c)
    }
}

impl From<Right> for String {
    fn from(r: Right) -> Self {
        match r {
            Right::Cap(c) => c.wire().into(),
            Right::App(id) => format!("{APP}{id}"),
        }
    }
}

impl TryFrom<String> for Right {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        match s.strip_prefix(APP) {
            Some(id) => Ok(Self::App(id.into())),
            None => Cap::parse(&s).map(Self::Cap).ok_or_else(|| format!("no such right: {s}")),
        }
    }
}

impl Right {
    /// The permission that it takes in any case.
    pub fn cap(&self) -> Cap {
        match self {
            Self::Cap(c) => *c,
            Self::App(_) => Cap::Actions,
        }
    }

    pub fn choices(&self) -> &'static [Grant] {
        match self {
            Self::Cap(c) => c.choices(),
            Self::App(_) => &[Grant::Always, Grant::EveryTime, Grant::Deny],
        }
    }
}

/// What the owner has said about an app that helps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    grant: Grant,
    /// Whose app it was. One day somebody else's may have the same name.
    publisher: String,
}

impl Word {
    /// Whether it can be true, and is about an app from a publisher like that.
    pub fn is_of(&self, publisher: impl Fn(&str) -> bool) -> bool {
        self.grant != Grant::Ask && Right::App(String::new()).choices().contains(&self.grant) && publisher(&self.publisher)
    }
}

/// By the app that asks and the one that helps.
pub type Words = BTreeMap<String, BTreeMap<String, Word>>;

/// Whether `app_id` may use what `other` offers, without regard to the permission for all of them.
pub fn word(core: &Core, app_id: &str, other: &str) -> Grant {
    let said = core.partners.read(|w| w.get(app_id)?.get(other).cloned());
    said.filter(|w| core.apps.get(other).is_some_and(|a| w.is_of(|p| p == a.publisher))).map_or(Grant::Ask, |w| w.grant)
}

pub fn decide(core: &Core, app_id: &str, other: &str, grant: Grant) -> Result<(), ApiError> {
    let right = Right::App(other.into());
    if grant != Grant::Ask && !right.choices().contains(&grant) {
        return Err(ApiError::invalid("没有这个选项"));
    }
    let asks = core.apps.manifest(app_id).is_some_and(|m| m.declares(Cap::Actions));
    // It would be waiting there for whoever comes next under this name.
    let helper = core.apps.get(other).filter(|_| asks && app_id != other).ok_or_else(|| ApiError::new(ErrorCode::NotDeclared, "其中一个应用已经卸载，或者不再需要另一个"))?;
    let word = Word { grant, publisher: helper.publisher.clone() };
    let changed = core.partners.change(|all| {
        let mine = all.entry(app_id.into()).or_default();
        if grant == Grant::Ask { mine.remove(other) } else { mine.insert(other.into(), word) };
        all.retain(|_, w| !w.is_empty());
    });
    changed.map_err(|_| ErrorCode::Internal.into())
}

pub fn forget_app(core: &Core, app_id: &str) {
    if core.partners.read(|all| all.iter().any(|(k, w)| k == app_id || w.contains_key(app_id))) {
        let _ = core.partners.change(|all| {
            all.remove(app_id);
            all.values_mut().for_each(|w| drop(w.remove(app_id)));
            all.retain(|_, w| !w.is_empty());
        });
    }
}

/// Whether `other` may do this for the app now. The owner is asked if they have not said yet, or if
/// whoever offers it wants them to be asked each time.
pub async fn agreed(core: &Arc<Core>, m: &Manifest, who: &Caller, other: &str, confirm: Confirm, it: &Deed) -> Result<(), ApiError> {
    if other == m.app_id {
        return Ok(());
    }
    let (right, session, by_rule) = (Right::App(other.into()), who.session.as_deref(), who.ctx == Context::Automation);
    let now = core.grant_for(&m.app_id, &right);
    let settled = match confirm {
        _ if now == Grant::Deny => {
            core.audit(&m.app_id, Some(Cap::Actions), "denied", &it.on_record());
            return Err(ApiError::new(ErrorCode::PermissionDenied, format!("车主不让它使用“{}”", core.app_name(other))));
        }
        Confirm::No => true,
        // They have read what the rule does when they switched it on.
        Confirm::Once => now == Grant::Always || now == Grant::Ask && by_rule,
        Confirm::EveryTime => false,
    };
    if settled {
        core.audit(&m.app_id, Some(Cap::Actions), if by_rule { "automation" } else { "allowed" }, &it.on_record());
        return Ok(());
    }
    if confirm == Confirm::EveryTime {
        return prompts::confirm(core, m, right, it, session).await;
    }
    match prompts::act(core, m, right.clone(), it, session).await {
        // Nobody is there to ask. The owner settles it when they next look.
        Err(e) if e.code == ErrorCode::NoDisplay && session.is_none() && now == Grant::Ask => Err(wants::note(core, m, right)),
        r => r,
    }
}

/// Where something may end up that is handed to this app.
pub fn passed_on(helper: &Manifest) -> Option<String> {
    helper.reaches_zh().map(|to| format!("交给“{}”的内容可能被发送到：{to}", helper.name))
}

/// Everything that one word is about.
pub fn offered(helper: &Manifest) -> String {
    let all = helper.provides.iter().flat_map(|p| p.actions.iter().map(|a| a.title.as_str()).chain(p.service.iter().map(|s| s.title.as_str())));
    format!("“{}”提供：{}。", helper.name, all.collect::<Vec<_>>().join("、"))
}

pub fn helps(m: &Manifest) -> Option<&Provides> {
    m.provides.as_ref().filter(|p| !p.actions.is_empty() || p.service.is_some())
}

/// `actions.list`
pub fn list(core: &Core, m: &Manifest) -> Value {
    let mut apps = Vec::new();
    for a in core.apps.snapshot().apps.values() {
        let o = a.manifest();
        let Some(p) = helps(o).filter(|_| o.app_id != m.app_id) else { continue };
        let named = |x: &Act| {
            let mut v = json!(x);
            v["name"] = json!(format!("{}/{}", o.app_id, x.id));
            v
        };
        let mut v = json!({
            "app_id": o.app_id, "name": o.name, "grant": core.grant_for(&m.app_id, &Right::App(o.app_id.clone())),
            "actions": p.actions.iter().map(named).collect::<Vec<_>>(),
        });
        if let Some(s) = &p.service {
            v["service"] = json!({"title": s.title, "url": format!("{}/", app_site(&o.app_id)), "paths": s.paths, "confirm": s.confirm});
        }
        apps.push(v);
    }
    json!({"apps": apps})
}

/// For the settings page of the app that asks: those about whom the owner has said something, or should.
pub fn owner_view(core: &Core, m: &Manifest) -> Vec<Value> {
    if !m.declares(Cap::Actions) {
        return Vec::new();
    }
    let mut all: BTreeSet<String> = core.partners.read(|w| w.get(&m.app_id).map(|x| x.keys().cloned().collect())).unwrap_or_default();
    all.extend(core.wants.partners(&m.app_id));
    let there = all.into_iter().filter(|id| core.apps.get(id).is_some());
    there.map(|id| json!({"app_id": id, "name": core.app_name(&id), "grant": word(core, &m.app_id, &id)})).collect()
}

/// The same from the other side: who may use what this app offers.
pub fn users(core: &Core, app_id: &str) -> Vec<Value> {
    let all: Vec<String> = core.partners.read(|w| w.iter().filter(|(_, x)| x.contains_key(app_id)).map(|(k, _)| k.clone()).collect());
    all.iter().map(|id| json!({"app_id": id, "name": core.app_name(id), "grant": word(core, id, app_id)})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_kinds_can_be_the_key_of_a_list() {
        let all = BTreeMap::from([(Right::Cap(Cap::NetworkLocal), 1), (Right::App("community.garage".into()), 2)]);
        let text = serde_json::to_string(&all).unwrap();
        assert_eq!(text, r#"{"network.local":1,"app:community.garage":2}"#);
        assert_eq!(serde_json::from_str::<BTreeMap<Right, i32>>(&text).unwrap(), all);
        assert!(serde_json::from_str::<Right>("\"nothing\"").is_err());
    }
}
