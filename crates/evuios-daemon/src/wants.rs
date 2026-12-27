//! What apps needed in the background before the owner had decided about it.
//!
//! A page asks at the moment it needs something. A plugin or a rule works while the car is parked and
//! its screen is off. It goes without, what it needed is written down here, and the owner is asked
//! when they next look: on the home page, or when they open the app.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evpkg_spec::{Cap, Grant, Manifest};
use evuios_api::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bus::To;
use crate::core::Core;
use crate::partners::{self, Right};
use crate::prompts::At;
use crate::state::Saved;
use crate::{consent, prompts};

/// "以后再说", or no answer.
const PUT_OFF_S: u64 = 24 * 3600;
/// An app that was just opened shows itself first, and may have a question of its own.
const LET_IT_OPEN: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Want {
    since: u64,
    /// Not asked by itself before then. `None`: never again, the answer was "only while I use it".
    ask_from: Option<u64>,
}

type ByApp = BTreeMap<String, BTreeMap<Right, Want>>;

pub struct Wants {
    saved: Saved<ByApp>,
    /// Pages on which the questions are being asked right now, one after the other.
    asking: Mutex<BTreeSet<String>>,
}

/// Could the owner's answer still change anything?
fn is_open(grant: Grant, right: &Right) -> bool {
    match grant {
        Grant::Ask => true,
        Grant::WhileUsing => right.choices().contains(&Grant::Always),
        // Each start of a program is asked about.
        Grant::EveryTime => *right == Right::Cap(Cap::Root),
        _ => false,
    }
}

impl Wants {
    pub fn open(path: PathBuf) -> Self {
        Self { saved: Saved::open(path), asking: Mutex::default() }
    }

    fn get(&self, app_id: &str, right: &Right) -> Option<Want> {
        self.saved.read(|w| w.get(app_id)?.get(right).cloned())
    }

    /// Is there something to ask about?
    pub fn has(&self, app_id: &str, right: &Right) -> bool {
        self.get(app_id, right).is_some_and(|w| w.ask_from.is_some())
    }

    /// Those whose help it wanted.
    pub fn partners(&self, app_id: &str) -> Vec<String> {
        let app = |r: &Right| if let Right::App(id) = r { Some(id.clone()) } else { None };
        self.saved.read(|w| w.get(app_id).into_iter().flat_map(|c| c.keys()).filter_map(app).collect())
    }

    /// The owner has made a new choice, so whatever was noted about the old one is over.
    pub fn decided(&self, app_id: &str, right: &Right) {
        if self.get(app_id, right).is_some() {
            let _ = self.saved.change(|w| {
                w.get_mut(app_id).and_then(|c| c.remove(right));
                w.retain(|_, c| !c.is_empty());
            });
        }
    }

    /// The owner knows that it is about the background and does not want it there.
    pub fn only_while_using(&self, core: &Core, app_id: &str, cap: Cap) {
        if !is_open(Grant::WhileUsing, &cap.into()) {
            return;
        }
        let w = Want { since: core.now(), ask_from: None };
        let _ = self.saved.change(|all| all.entry(app_id.into()).or_default().insert(cap.into(), w));
    }

    pub fn forget_app(&self, app_id: &str) {
        let help = Right::App(app_id.into());
        if self.saved.read(|w| w.iter().any(|(k, c)| k == app_id || c.contains_key(&help))) {
            let _ = self.saved.change(|w| {
                w.remove(app_id);
                for c in w.values_mut() {
                    c.remove(&help);
                }
                w.retain(|_, c| !c.is_empty());
            });
        }
    }

    fn put_off(&self, app_id: &str, until: u64) {
        let _ = self.saved.change(|w| {
            for x in w.get_mut(app_id).into_iter().flat_map(|c| c.values_mut()).filter(|x| x.ask_from.is_some()) {
                x.ask_from = Some(until);
            }
        });
    }
}

/// The app has just gone without something. Returns what it is told.
pub fn note(core: &Arc<Core>, m: &Manifest, right: impl Into<Right>) -> ApiError {
    let (app_id, right) = (m.app_id.as_str(), right.into());
    match core.wants.get(app_id, &right) {
        Some(Want { ask_from: None, .. }) => return ApiError::new(ErrorCode::PermissionDenied, "车主只允许在打开应用时使用"),
        Some(_) => {}
        None => {
            let w = Want { since: core.now(), ask_from: Some(0) };
            if core.wants.saved.change(|all| all.entry(app_id.into()).or_default().insert(right.clone(), w)).is_ok() {
                let what = if let Right::App(other) = &right { format!("在后台要用“{}”，当时没有问你", core.app_name(other)) } else { "在后台用到，当时没有问你".into() };
                core.audit(app_id, Some(right.cap()), "waiting", &what);
                core.bus.send(To::System, "state.changed", json!({}));
                // The home page hears of it and asks. Another app is left alone; this one is not.
                if let Some(page) = core.sessions.screen_of(app_id) {
                    opened(core, &page);
                }
            }
        }
    }
    let what = if let Right::App(other) = &right { format!("使用“{}”", core.app_name(other)) } else { format!("“{}”", right.cap().title_zh()) };
    ApiError::new(ErrorCode::PermissionRequired, format!("车主还没有决定要不要允许{what}，下次打开 EvuiOS 时会问"))
}

/// What there is to ask about, the oldest first, and whether it is time.
fn list(core: &Core) -> Vec<(Manifest, Right, bool)> {
    let (all, now) = (core.wants.saved.get(), core.now());
    let mut out = Vec::new();
    for (app_id, rights) in all {
        let Some(m) = core.apps.manifest(&app_id) else { continue };
        for (right, w) in rights {
            // The apps may have been updated, or the permissions restored from a backup.
            let there = if let Right::App(other) = &right { core.apps.manifest(other).is_some_and(|o| partners::helps(&o).is_some()) } else { true };
            let Some(from) = w.ask_from.filter(|_| there && m.declares(right.cap()) && is_open(core.grant_for(&app_id, &right), &right)) else { continue };
            out.push((w.since, (m.clone(), right, from <= now)));
        }
    }
    out.sort_by_key(|(since, _)| *since);
    out.into_iter().map(|(_, x)| x).collect()
}

/// For the home page: one entry for each app.
pub fn view(core: &Core) -> Vec<Value> {
    let mut apps: Vec<(Manifest, Vec<String>, bool)> = Vec::new();
    for (m, right, due) in list(core) {
        let title = if let Right::App(other) = &right { core.app_name(other) } else { right.cap().title_zh().to_owned() };
        match apps.iter_mut().find(|(x, ..)| x.app_id == m.app_id) {
            Some((_, titles, any)) => {
                titles.push(title);
                *any |= due;
            }
            None => apps.push((m, vec![title], due)),
        }
    }
    apps.into_iter().map(|(m, titles, due)| json!({"app_id": m.app_id, "app_name": m.name, "titles": titles, "due": due})).collect()
}

struct Asking<'a>(&'a Core, &'a str);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.wants.asking.lock().unwrap().remove(self.1);
    }
}

/// Asks on this page about everything that is due, one question after the other. With `app_id` only
/// about what that app needs, and with `tapped` also about what was put off: the owner wants to decide now.
pub async fn ask(core: &Arc<Core>, page: &str, app_id: Option<&str>, tapped: bool) {
    if core.is_stopped() || !core.wants.asking.lock().unwrap().insert(page.to_owned()) {
        return;
    }
    let _asking = Asking(core, page);
    let mut asked = BTreeSet::new();
    let next = |asked: &BTreeSet<(String, Right)>| {
        let fits = |(m, right, due): &(Manifest, Right, bool)| (*due || tapped) && app_id.is_none_or(|a| a == m.app_id) && !asked.contains(&(m.app_id.clone(), right.clone()));
        list(core).into_iter().find(fits)
    };
    while let Some((m, right, _)) = next(&asked) {
        asked.insert((m.app_id.clone(), right.clone()));
        let answered = match right {
            Right::Cap(Cap::Root) if consent::wants_root(&m) => consent::ask(core, &m, At::Page(page)).await,
            _ => prompts::permission_needed_earlier(core, &m, &right, page).await.map(drop),
        };
        match answered {
            Ok(()) => {}
            // An answer too.
            Err(e) if e.code == ErrorCode::PermissionDenied => {}
            Err(e) if e.code == ErrorCode::CancelledByOwner => {
                // Not one question after the other from an app that has just been told to wait.
                core.wants.put_off(&m.app_id, core.now() + PUT_OFF_S);
                core.bus.send(To::System, "state.changed", json!({}));
                if tapped {
                    return;
                }
            }
            // The page is gone, or the app has asked too often. Next time.
            Err(_) => return,
        }
    }
}

/// The owner has this app in front of them.
pub fn opened(core: &Arc<Core>, page: &str) {
    let Some(app_id) = core.sessions.app_on(page).filter(|a| list(core).iter().any(|(m, _, due)| *due && m.app_id == *a)) else { return };
    let (core, page) = (core.clone(), page.to_owned());
    tokio::spawn(async move {
        tokio::time::sleep(LET_IT_OPEN).await;
        ask(&core, &page, Some(&app_id), false).await;
    });
}
