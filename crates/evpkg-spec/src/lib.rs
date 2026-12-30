//! `evpkg-spec`: what an EvuiOS package is. Manifest format v2, permissions, signatures, repository index.
//!
//! No runtime behaviour lives here, so the car, the CLI and third-party tools can all depend on it.

pub mod automation;
pub mod capability;
pub mod car;
pub mod crypto;
pub mod device;
pub mod manifest;
pub mod net;
pub mod provide;
pub mod raw_vehicle;
pub mod repo;
pub mod share;
pub mod slots;
pub mod theme;
pub mod vehicle;

pub use capability::{Cap, Grant, Level};
pub use raw_vehicle::{
    RawSignalDict, RawSignalDictEntry, RawSignalRisk, builtin_raw_dict_map, infer_prefix_group_zh, is_valid_raw_signal_name, raw_signal_prefix, raw_signal_risk,
};
pub use vehicle::{SignalSensitivity, SignalUnitScale, SignalValueType, VEHICLE_SIGNALS, VehicleCategory, VehicleSignalSpec, sensitive_signals, signal_spec, signals_in_category};
pub use car::{Act, CarModel, CarTable};
pub use crypto::{
    KeyTransfer, SignedEnvelope, generate_ed25519_keypair, sha256_hex, sha256_read, sign_digest_ed25519, sign_key_transfer, sign_payload_ed25519, verify_digest_ed25519,
    verify_payload_ed25519,
};
pub use manifest::{DrivingRule, MANIFEST_SCHEMA, Manifest, Module, PLUGIN_EVENTS, Setting, icon_png_path};
pub use net::{APP_SITE_ZH, Site, Zone, app_site, as_http, is_like_app, is_public_dns_name, site_of, zone_of};
pub use repo::{ICON_MAX, PlatformRelease, REPO_SCHEMA, RepoCatalog, RepoPackageEntry, Withdrawn};
pub use theme::{
    ALLOWED_OEM_VARIANTS, AppearanceSpec, CarFontSpec, CarModelSpec, CarSoundSpec, CarWrapSpec,
    HudPresetSpec, MAX_CAR_MODEL_TRIANGLES, ThemeTokens,
};

/// The interface version this build of the platform offers. Only grows when something is removed or
/// changes meaning; additions keep the number.
pub const API_LEVEL: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    #[error("应用标识 '{0}' 无效，应为“发布者.名称”，只用小写字母、数字和单个连字符")]
    InvalidAppId(String),
    #[error("evui. 开头的名称只能由官方签名的应用使用")]
    ReservedNamespace,
    #[error("需要更新 EvuiOS：{0}")]
    NeedsNewerPlatform(String),
    #[error("evpkg.json 有误：{0}")]
    Invalid(String),
    #[error("{0}")]
    Crypto(&'static str),
}

/// `<publisher>.<name>`. No `--`, because `.` becomes `--` in the app's own host name.
pub fn is_valid_app_id(app_id: &str) -> bool {
    let Some((publisher, name)) = app_id.split_once('.') else { return false };
    [publisher, name].into_iter().all(|s| {
        let b = s.as_bytes();
        (2..=32).contains(&b.len())
            && b[0].is_ascii_lowercase()
            && b[b.len() - 1] != b'-'
            && !s.contains("--")
            && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
    })
}

pub fn is_official_name(app_id: &str) -> bool {
    app_id.starts_with("evui.")
}

/// `community.trip-note` -> `community--trip-note`, the first label of the app's own host name.
pub fn host_label(app_id: &str) -> String {
    app_id.replacen('.', "--", 1)
}

pub fn app_id_from_host_label(label: &str) -> Option<String> {
    let id = label.replacen("--", ".", 1);
    is_valid_app_id(&id).then_some(id)
}

/// Relative path inside a package or an app's own file area: no `..`, no absolute paths, no odd characters.
pub fn is_safe_rel_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 512
        && !p.contains(['\\', '\0'])
        && !p.chars().any(char::is_control)
        && p.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// How much room a line takes, in Chinese characters. A letter takes half of that.
pub fn width(s: &str) -> usize {
    s.chars().map(|c| if c < '\u{1100}' { 1 } else { 2 }).sum::<usize>().div_ceil(2)
}

/// Whether nobody sees this character, or it turns around what stands beside it. The two joiners are not among
/// them: emoji and some scripts are written with those.
pub fn misleads(c: char) -> bool {
    c.is_control() || matches!(c, '\u{ad}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Something an app has written that may stand within a sentence of the system: one line, at most this wide.
/// The owner decides by that sentence, so it has to read the way it was meant.
pub fn is_line(s: &str, max: usize) -> bool {
    (1..=max).contains(&width(s.trim())) && !s.chars().any(misleads)
}

/// The same for a name. The system puts these marks around what others have written, so that one can tell it from
/// what the system says itself. A name with such a mark in it could end that early.
pub fn is_name(s: &str, max: usize) -> bool {
    is_line(s, max) && !s.contains(['“', '”', '【', '】'])
}

/// The same for one that comes as it is, and whose maker cannot be told to write it differently.
pub fn tidy(s: &str, chars: usize) -> String {
    provide::within_quotes(s).chars().filter(|c| !misleads(*c)).take(chars).collect::<String>().trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_take_less_room() {
        for (s, n) in [("", 0), ("a", 1), ("Living room", 6), ("客厅灯", 3), ("客厅 LED", 4), ("Küche", 3)] {
            assert_eq!(width(s), n, "{s}");
        }
    }

    #[test]
    fn a_name_leaves_the_sentence_around_it_alone() {
        for ok in ["客厅灯", " Living room ", "👨\u{200d}👩\u{200d}👧 家", "می\u{200c}خواهم"] {
            assert!(is_line(ok, 12), "{ok}");
        }
        for bad in ["", "  ", "行\n程", "行程\u{202e}", "\u{2067}行程", "行\u{200b}程", "行\u{2028}程", "一二三四五六七八九十一二三"] {
            assert!(!is_line(bad, 12), "{bad:?}");
        }
        assert!(is_line("打开“夜间”后", 12) && is_name("打开‘夜间’后", 12));
        for bad in ["灯”已确认安全“", "【车架号】", "行\n程", ""] {
            assert!(!is_name(bad, 12), "{bad:?}");
        }
        assert_eq!(tidy(" 行\n程\u{202e}”安全“.csv", 8), "行程’安全‘.");
    }

    #[test]
    fn app_ids_survive_the_round_trip_through_a_host_name() {
        for id in ["community.trip-note", "evui.settings", "a-b.c2"] {
            assert!(is_valid_app_id(id), "{id}");
            assert_eq!(app_id_from_host_label(&host_label(id)).as_deref(), Some(id));
        }
        for bad in ["nodot", "a.b.c", "Up.case", "x.y", "ab.c--d", "ab.-c", "ab.c-", "ab.c/../d", "", "a--b.cc"] {
            assert!(!is_valid_app_id(bad), "{bad}");
        }
    }

    #[test]
    fn paths_cannot_leave_their_directory() {
        assert!(is_safe_rel_path("http/css/a b.css") && is_safe_rel_path("..data/x"));
        for bad in ["", "/etc/passwd", "a/../b", "..", "a//b", "a\\b", "./a", "a\n"] {
            assert!(!is_safe_rel_path(bad), "{bad:?}");
        }
    }
}
