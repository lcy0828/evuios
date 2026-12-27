//! `repo.json`: the list of packages a software source offers.
//!
//! The file is signed as a whole (`repo.json.sig.json`). `serial` only grows, so an old index that
//! still lists a withdrawn version cannot be replayed.

use serde::{Deserialize, Serialize};

use crate::{CarTable, KeyTransfer, Manifest, SignedEnvelope};

pub const REPO_SCHEMA: &str = "evuios-repo/v2";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepoCatalog {
    pub schema: String,
    pub repo_id: String,
    pub repo_name: String,
    /// RFC 3339, UTC. Shown to the owner; `serial` decides which index is newer.
    pub generated_at: String,
    pub serial: u64,
    pub packages: Vec<RepoPackageEntry>,
    /// What nobody should use any more, and why. Whoever has it installed is told.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withdrawn: Vec<Withdrawn>,
    /// A newer EvuiOS. Only looked at in an index signed with the official key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<PlatformRelease>,
    /// How to talk to newer car software. The same rule applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub car_table: Option<CarTable>,
}

/// The index is signed as a whole, so the checksum vouches for the archive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlatformRelease {
    pub version: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
    #[serde(default)]
    pub notes: String,
    /// Car software for which this release has vehicle support. On others the store still works.
    #[serde(default)]
    pub firmware: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Withdrawn {
    pub app_id: String,
    /// Whose app of that name: the public key it is signed with. Without it only those are meant that were
    /// installed from this source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    /// Empty: every version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<String>,
    /// For the owner of the car to read.
    pub reason: String,
}

impl Withdrawn {
    pub fn check(&self) -> Result<(), String> {
        let id = &self.app_id;
        if !crate::is_valid_app_id(id) {
            return Err(format!("app_id '{id}' 无效"));
        }
        if self.publisher.as_ref().is_some_and(|k| k.len() != 64 || !k.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(format!("{id} 的 publisher 应为 64 位十六进制公钥"));
        }
        if let Some(v) = self.versions.iter().find(|v| semver::Version::parse(v).is_err()) {
            return Err(format!("{id} 的 versions 里 '{v}' 应为 1.2.3 这样的格式"));
        }
        if !crate::is_line(&self.reason, 200) {
            return Err(format!("{id} 要写明原因 reason，一段话，最多 200 个字"));
        }
        Ok(())
    }

    /// Whether it is about this version of this app, signed with this key.
    pub fn means(&self, app_id: &str, version: &str, publisher: &str) -> bool {
        self.app_id == app_id
            && self.publisher.as_ref().is_none_or(|k| k.eq_ignore_ascii_case(publisher))
            && (self.versions.is_empty() || self.versions.iter().any(|v| v == version))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepoPackageEntry {
    pub manifest: Manifest,
    pub download_url: String,
    /// Nobody loads more than that.
    pub size_bytes: u64,
    /// What it takes up once it is installed. 0: not known before it is there.
    #[serde(default)]
    pub unpacked_bytes: u64,
    pub signature: SignedEnvelope,
    /// Present after the publisher changed keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_transfer: Option<KeyTransfer>,
    /// PNG in base64, so that the store has a picture before anything is downloaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png: Option<String>,
}

impl RepoPackageEntry {
    /// `None` when missing, too large, or not a PNG.
    pub fn icon(&self) -> Option<Vec<u8>> {
        use base64::Engine;
        let b64 = self.icon_png.as_ref().filter(|b| b.len() <= ICON_MAX * 4 / 3 + 4)?;
        base64::engine::general_purpose::STANDARD.decode(b64).ok().filter(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"))
    }
}

pub const ICON_MAX: usize = 96 * 1024;
