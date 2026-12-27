//! Things at the owner's home an app would like to reach. The app says what kind of thing it needs;
//! which one it gets, and where that is, is only ever decided by the owner.

use serde::{Deserialize, Serialize};

pub const MAX_DEVICES: usize = 64;
const MAX_FIND: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    /// "车库门控制盒"
    pub title: String,
    /// How such devices announce themselves (DNS-SD), e.g. `_shelly._tcp`. EvuiOS looks for them and
    /// offers the owner what it finds; the app never sees the list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub find: Vec<String>,
    /// How it is talked to. An app reads from this what it can expect, EvuiOS how to try it out.
    #[serde(default, skip_serializing_if = "Speaks::is_http")]
    pub speaks: Speaks,
    /// Where such devices usually listen, for owners who only know the address. Only without HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speaks {
    /// Requests, and WebSocket on the same address.
    #[default]
    Http,
    /// Something of its own, for example MQTT. The app gets the bytes as they are.
    Tcp,
}

impl Speaks {
    #[allow(clippy::trivially_copy_pass_by_ref)] // as serde wants it
    fn is_http(&self) -> bool {
        *self == Self::Http
    }
}

/// `_http._tcp`
pub fn is_service_type(s: &str) -> bool {
    s.strip_suffix("._tcp").and_then(|s| s.strip_prefix('_')).is_some_and(|n| {
        (1..=15).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !n.starts_with('-') && !n.ends_with('-')
    })
}

impl Device {
    pub fn check(&self) -> Result<(), String> {
        if !crate::provide::is_id(&self.id) {
            return Err(format!("devices 的 id '{}' 只能用小写字母、数字和 _，最多 32 个字符", self.id.escape_debug()));
        }
        if !crate::is_name(&self.title, 16) {
            return Err(format!("devices.{} 的 title 应为 1 到 16 个字，英文字母算半个，不能有“”和【】", self.id));
        }
        if self.find.len() > MAX_FIND {
            return Err(format!("devices.{} 的 find 最多 {MAX_FIND} 项", self.id));
        }
        if self.port == Some(0) || self.port.is_some() && self.speaks.is_http() {
            return Err(format!("devices.{} 的 port 只用于 speaks 为 tcp 的设备，应为 1 到 65535", self.id));
        }
        match self.find.iter().find(|f| !is_service_type(f)) {
            Some(f) => Err(format!("devices.{} 的 find '{}' 应为 _http._tcp 这样的格式", self.id, f.escape_debug())),
            None => Ok(()),
        }
    }
}
