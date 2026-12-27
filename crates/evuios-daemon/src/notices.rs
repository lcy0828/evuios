//! Reminders from apps. Shown by EvuiOS's own pages, always with the app's name in front.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::json;

use crate::bus::To;
use crate::core::Core;

/// When there are more, the oldest goes.
const PER_APP: usize = 50;

#[derive(Clone, Debug, Serialize)]
pub struct Notice {
    pub app_id: String,
    pub app_name: String,
    pub id: String,
    pub text: String,
    pub level: String,
    pub at: u64,
}

#[derive(Default)]
pub struct Notices(Mutex<BTreeMap<(String, String), Notice>>);

impl Notices {
    pub fn list(&self) -> Vec<Notice> {
        let mut v: Vec<Notice> = self.0.lock().unwrap().values().cloned().collect();
        v.sort_by_key(|n| std::cmp::Reverse(n.at));
        v
    }

    pub fn forget_app(&self, app_id: &str) {
        self.0.lock().unwrap().retain(|(a, _), _| a != app_id);
    }

    pub fn clear(&self, core: &Core, app_id: &str, id: &str) {
        if self.0.lock().unwrap().remove(&(app_id.into(), id.into())).is_some() {
            core.bus.send(To::System, "notice.cleared", json!({"app_id": app_id, "id": id}));
        }
    }
}

/// Returns whether a page on the car's screen can show it right now.
pub fn show(core: &Core, app_id: &str, id: &str, text: &str, level: &str) -> bool {
    let n = Notice {
        app_id: app_id.into(),
        app_name: core.app_name(app_id),
        id: id.into(),
        text: text.into(),
        level: level.into(),
        at: core.now(),
    };
    {
        let mut g = core.notices.0.lock().unwrap();
        g.insert((app_id.into(), id.into()), n.clone());
        while g.keys().filter(|(a, _)| a == app_id).count() > PER_APP {
            let oldest = g.iter().filter(|((a, _), _)| a == app_id).min_by_key(|(_, n)| n.at).map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                g.remove(&k);
            }
        }
    }
    core.bus.send(To::System, "notice", json!(n));
    core.sessions.has_display()
}
