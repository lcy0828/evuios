//! `evpkg-spec`: Package specification (`evpkg.json`), Ed25519 cryptographic signing,
//! Exclusive Capability Slots (`slot.*`), 3-Tier Dynamic Permissions, and Declarative OEM UI schema
//! for the EvuiOS Tesla in-car runtime and open-source `evuios-sdk`.

use std::collections::BTreeSet;

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const EVPKG_SCHEMA_V1: &str = "evuios-evpkg/v1";
pub const REPO_SCHEMA_V1: &str = "evuios-repo/v1";

#[derive(Debug, Error)]
pub enum SpecError {
    #[error("invalid app_id '{0}': must match '<publisher>.<name>' (lowercase ASCII letters/hyphens only)")]
    InvalidAppId(String),
    #[error("reserved official namespace 'evui.*' cannot be signed by a third-party community key")]
    ReservedOfficialNamespace,
    #[error("Tier 0 forbidden capability requested: {0}")]
    Tier0Forbidden(String),
    #[error("privacy capability ({0}) combined with internet access requires non-empty egress_domains whitelist")]
    PrivacyRequiresEgressWhitelist(String),
    #[error("invalid Ed25519 key or signature: {0}")]
    Crypto(&'static str),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// System-wide mutually exclusive capability slots (`provides_slot`).
/// At most ONE package across all installed official + community apps may hold an active slot at any moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ExclusiveSlot {
    /// OTA update protection / blocker (`slot.ota_guard`)
    #[serde(rename = "slot.ota_guard")]
    OtaGuard,
    /// Timed lock-car keep-awake lease (`slot.keep_awake`, subject to >20% SOC cutoff)
    #[serde(rename = "slot.keep_awake")]
    KeepAwake,
    /// `phy0` 5GHz concurrent SoftAP radio (`slot.softap_5g`, e.g. `EVUI Connect` `ve-evui0`)
    #[serde(rename = "slot.softap_5g")]
    SoftAp5G,
    /// Virtual mesh VPN tunnel (`slot.mesh_vpn`, e.g. Tailscale / ZeroTier)
    #[serde(rename = "slot.mesh_vpn")]
    MeshVpn,
    /// Foreground steering-wheel scroll-wheel media key focus (`slot.steering_media`)
    #[serde(rename = "slot.steering_media")]
    SteeringMedia,
}

impl ExclusiveSlot {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OtaGuard => "slot.ota_guard",
            Self::KeepAwake => "slot.keep_awake",
            Self::SoftAp5G => "slot.softap_5g",
            Self::MeshVpn => "slot.mesh_vpn",
            Self::SteeringMedia => "slot.steering_media",
        }
    }

    pub fn display_title_zh(self) -> &'static str {
        match self {
            Self::OtaGuard => "OTA 升级保护控制权",
            Self::KeepAwake => "锁车防休眠电源租约",
            Self::SoftAp5G => "5GHz 车载并发热点射频",
            Self::MeshVpn => "异地组网虚拟网卡隧道",
            Self::SteeringMedia => "方向盘滚轮媒体焦点",
        }
    }
}

/// Fine-grained capabilities classified into Tier 1 (Parked Body Control) and Tier 2 (Owner Privacy),
/// plus standard non-sensitive runtime capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Capability {
    /// Outbound HTTPS/WSS access (restricted to `egress_domains` when paired with Tier 2 privacy caps)
    #[serde(rename = "net.internet")]
    NetInternet,
    /// Read non-sensitive vehicle state (gear, speed, day/night, cabin temp, battery SOC)
    #[serde(rename = "vehicle.telemetry_basic")]
    VehicleTelemetryBasic,
    /// Transactional `DataValue` override recorded in the rollback ledger
    #[serde(rename = "vehicle.dv_ledger_override")]
    VehicleDvLedgerOverride,
    /// Background companion service listening on private Unix Domain Socket (`service.sock`)
    #[serde(rename = "host.unix_service")]
    HostUnixService,
    /// Top status-bar minimal 16-char text indicator (globally muteable by owner)
    #[serde(rename = "ui.top_capsule")]
    UiTopCapsule,

    // --- Tier 1: High-sensitivity body/comfort controls (User Grant + P-Gear & 0 km/h Hard Interlock) ---
    #[serde(rename = "cap.body.windows_vent")]
    BodyWindowsVent,
    #[serde(rename = "cap.body.trunks_chargeport")]
    BodyTrunksChargePort,
    #[serde(rename = "cap.body.door_locks")]
    BodyDoorLocks,
    #[serde(rename = "cap.body.hvac_comfort")]
    BodyHvacComfort,

    // --- Tier 2: Owner privacy data (iOS-style dynamic grant + anonymized dummy fallback) ---
    #[serde(rename = "cap.privacy.vin")]
    PrivacyVin,
    #[serde(rename = "cap.privacy.location")]
    PrivacyLocation,
    #[serde(rename = "cap.privacy.usb_readonly")]
    PrivacyUsbReadonly,
}

impl Capability {
    pub fn is_tier1_body_control(self) -> bool {
        matches!(
            self,
            Self::BodyWindowsVent
                | Self::BodyTrunksChargePort
                | Self::BodyDoorLocks
                | Self::BodyHvacComfort
        )
    }

    pub fn is_tier2_privacy(self) -> bool {
        matches!(
            self,
            Self::PrivacyVin | Self::PrivacyLocation | Self::PrivacyUsbReadonly
        )
    }

    /// True if this capability MUST be hard-interlocked to `Gear == Park && speed_kph == 0`.
    pub fn requires_park_zero_speed_interlock(self) -> bool {
        matches!(
            self,
            Self::BodyWindowsVent | Self::BodyTrunksChargePort | Self::BodyDoorLocks
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppKind {
    /// Native VA-API / X11 flagship or Linux binary app (e.g. `evui.connect`)
    Native,
    /// Car-grade web application registered into Tesla App Drawer & hosted by EvuiOS
    WebApp,
    /// Headless system switch / daemon
    SystemSwitch,
    /// Pure visual UI theme package (`theme_tokens`) applied globally across EvuiOS Store & SDK apps
    Theme,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTokens {
    #[serde(default)]
    pub is_light: bool,
    pub bg: String,
    pub surface: String,
    pub card: String,
    pub card_active: String,
    pub border: String,
    pub text: String,
    pub muted: String,
    pub primary: String,
    #[serde(default = "default_radius_card")]
    pub radius_card: String,
    #[serde(default = "default_radius_btn")]
    pub radius_btn: String,
}

fn default_radius_card() -> String {
    "14px".into()
}
fn default_radius_btn() -> String {
    "10px".into()
}

impl Default for ThemeTokens {
    fn default() -> Self {
        Self {
            is_light: false,
            bg: "#111215".into(),
            surface: "#17191e".into(),
            card: "#1e2128".into(),
            card_active: "#282c35".into(),
            border: "rgba(255, 255, 255, 0.08)".into(),
            text: "#f3f4f6".into(),
            muted: "#8e95a2".into(),
            primary: "#3e6ae1".into(),
            radius_card: default_radius_card(),
            radius_btn: default_radius_btn(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPreviewSlide {
    pub title: String,
    pub caption: String,
    #[serde(default)]
    pub accent: String,
    #[serde(default)]
    pub badge: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppReviewItem {
    pub author: String,
    #[serde(default)]
    pub car_model: String,
    pub stars: u8,
    pub date: String,
    pub comment: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreMetadata {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub changelog: String,
    #[serde(default)]
    pub size_display: String,
    /// Rating × 10 (e.g. `49` -> `4.9`).
    #[serde(default)]
    pub rating_x10: u8,
    #[serde(default)]
    pub rating_count: u32,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub preview_slides: Vec<AppPreviewSlide>,
    #[serde(default)]
    pub featured_reviews: Vec<AppReviewItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrivingPolicy {
    /// Allowed during driving (navigation, music, CarPlay/CarWith projection)
    AllowInDrive,
    /// Video paused / screen locked in Drive gear, full-screen restored in Park gear (Bilibili, Theater)
    ParkOnlyVideo,
    /// Strictly accessible only while parked in P gear (system diagnostics, settings)
    ParkOnlyStrict,
}

/// Declarative OEM Settings control item so community developers don't build ugly custom settings pages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "control", rename_all = "snake_case")]
pub enum DeclarativeSettingItem {
    Toggle {
        key: String,
        title: String,
        subtitle: String,
        default_value: bool,
    },
    Segment {
        key: String,
        title: String,
        options: Vec<SegmentOption>,
        default_value: String,
    },
    ReadonlyStatus {
        key: String,
        title: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentOption {
    pub label: String,
    pub value: String,
}

/// `evpkg.json` manifest embedded at the root of every `.evpkg` package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvpkgManifest {
    pub schema: String,
    pub app_id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub summary: String,
    pub category: String,
    pub kind: AppKind,
    pub driving_policy: DrivingPolicy,
    /// Optional system-wide exclusive capability slot claimed when enabled.
    #[serde(default)]
    pub provides_slot: Option<ExclusiveSlot>,
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
    /// Mandatory outbound domain whitelist when `net.internet` + any Tier 2 privacy capability are both requested.
    #[serde(default)]
    pub egress_domains: Vec<String>,
    /// Optional target URL for `WebApp` wrappers (or `local://index.html` for bundled offline assets).
    #[serde(default)]
    pub entry_url: Option<String>,
    /// Optional commercial entitlement requirement (e.g. `"evui.pro"` verified via the account service).
    #[serde(default)]
    pub required_entitlement: Option<String>,
    /// Declarative Tesla V12 OEM settings controls rendered natively by EvuiOS Hub.
    #[serde(default)]
    pub declarative_ui: Vec<DeclarativeSettingItem>,
    /// Rich App Store product page metadata (descriptions, preview slides, ratings, downloads, reviews).
    #[serde(flatten, default)]
    pub store: StoreMetadata,
    /// Theme CSS design tokens when `kind == AppKind::Theme`.
    #[serde(default)]
    pub theme_tokens: Option<ThemeTokens>,
}

impl EvpkgManifest {
    /// Validate `<publisher>.<name>` format, Tier 0 prohibition, theme purity, and privacy × egress domain rules.
    pub fn validate(&self, is_official_publisher_key: bool) -> Result<(), SpecError> {
        let Some((publisher, app_name)) = self.app_id.split_once('.') else {
            return Err(SpecError::InvalidAppId(self.app_id.clone()));
        };
        if !is_valid_ident_segment(publisher) || !is_valid_ident_segment(app_name) {
            return Err(SpecError::InvalidAppId(self.app_id.clone()));
        }
        if publisher == "evui" && !is_official_publisher_key {
            return Err(SpecError::ReservedOfficialNamespace);
        }
        if self.kind == AppKind::Theme {
            if self.theme_tokens.is_none() {
                return Err(SpecError::Tier0Forbidden("theme package must define theme_tokens".into()));
            }
            if !self.capabilities.is_empty() || self.provides_slot.is_some() {
                return Err(SpecError::Tier0Forbidden("theme package cannot request capabilities or slots".into()));
            }
        }

        let has_net = self.capabilities.contains(&Capability::NetInternet);
        if has_net {
            for cap in &self.capabilities {
                if cap.is_tier2_privacy() && self.egress_domains.is_empty() {
                    return Err(SpecError::PrivacyRequiresEgressWhitelist(format!("{cap:?}")));
                }
            }
        }
        Ok(())
    }

    pub fn publisher(&self) -> &str {
        self.app_id.split_once('.').map(|(p, _)| p).unwrap_or("")
    }
}

fn is_valid_ident_segment(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes.len() > 32 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() || !bytes[bytes.len() - 1].is_ascii_lowercase() {
        return false;
    }
    bytes.iter().all(|b| b.is_ascii_lowercase() || *b == b'-')
}

/// Detached Ed25519 signature envelope for `.evpkg` archives and `catalog.json` repository indexes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedEnvelope {
    pub publisher_pubkey_hex: String,
    pub sha256_hex: String,
    pub signature_hex: String,
}

pub fn generate_ed25519_keypair() -> Result<([u8; 32], [u8; 32]), SpecError> {
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).map_err(|_| SpecError::Crypto("OS CSPRNG failure"))?;
    let sk = SigningKey::from_bytes(&seed);
    let pk = sk.verifying_key().to_bytes();
    Ok((seed, pk))
}

pub fn sign_payload_ed25519(secret_seed: &[u8; 32], payload: &[u8]) -> SignedEnvelope {
    let sk = SigningKey::from_bytes(secret_seed);
    let pk_hex = hex::encode(sk.verifying_key().to_bytes());
    let digest = Sha256::digest(payload);
    let sig: Signature = sk.sign(&digest);
    SignedEnvelope {
        publisher_pubkey_hex: pk_hex,
        sha256_hex: hex::encode(digest),
        signature_hex: hex::encode(sig.to_bytes()),
    }
}

pub fn verify_payload_ed25519(
    payload: &[u8],
    envelope: &SignedEnvelope,
    pinned_pubkey_hex: Option<&str>,
) -> Result<(), SpecError> {
    if let Some(pinned) = pinned_pubkey_hex
        && !pinned.eq_ignore_ascii_case(&envelope.publisher_pubkey_hex)
    {
        return Err(SpecError::Crypto("publisher public key does not match TOFU/official pin"));
    }
    let pk_raw = hex::decode(&envelope.publisher_pubkey_hex)
        .map_err(|_| SpecError::Crypto("invalid pubkey hex"))?;
    let pk_arr: [u8; 32] = pk_raw
        .try_into()
        .map_err(|_| SpecError::Crypto("Ed25519 pubkey must be 32 bytes"))?;
    let sig_raw = hex::decode(&envelope.signature_hex)
        .map_err(|_| SpecError::Crypto("invalid signature hex"))?;
    let sig_arr: [u8; 64] = sig_raw
        .try_into()
        .map_err(|_| SpecError::Crypto("Ed25519 signature must be 64 bytes"))?;

    let digest = Sha256::digest(payload);
    if !hex::encode(digest).eq_ignore_ascii_case(&envelope.sha256_hex) {
        return Err(SpecError::Crypto("SHA-256 digest mismatch"));
    }

    let vk = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|_| SpecError::Crypto("malformed Ed25519 public key"))?;
    let sig = Signature::from_bytes(&sig_arr);
    vk.verify(&digest, &sig)
        .map_err(|_| SpecError::Crypto("Ed25519 signature verification failed"))
}

/// Static or cloud repository index (`catalog.json`) compatible with GitHub Pages & the account service.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCatalog {
    pub schema: String,
    pub repo_id: String,
    pub repo_name: String,
    pub generated_at: String,
    pub packages: Vec<RepoPackageEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoPackageEntry {
    pub manifest: EvpkgManifest,
    pub download_url: String,
    pub size_bytes: u64,
    pub signature: SignedEnvelope,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(app_id: &str) -> EvpkgManifest {
        let mut caps = BTreeSet::new();
        caps.insert(Capability::NetInternet);
        caps.insert(Capability::PrivacyLocation);
        EvpkgManifest {
            schema: EVPKG_SCHEMA_V1.to_owned(),
            app_id: app_id.to_owned(),
            name: "行程轨迹助手".to_owned(),
            version: "1.0.0".to_owned(),
            author: "CommunityDev".to_owned(),
            summary: "离线缓存与白名单域名同步行程".to_owned(),
            category: "navigation".to_owned(),
            kind: AppKind::WebApp,
            driving_policy: DrivingPolicy::AllowInDrive,
            provides_slot: None,
            capabilities: caps,
            egress_domains: vec!["trip-sync.example.com".to_owned()],
            entry_url: Some("local://index.html".to_owned()),
            required_entitlement: None,
            declarative_ui: vec![],
            store: StoreMetadata::default(),
            theme_tokens: None,
        }
    }

    #[test]
    fn enforces_official_namespace_and_privacy_egress_whitelist() {
        let m_spoof = sample_manifest("evui.fake-ota");
        assert!(matches!(
            m_spoof.validate(false),
            Err(SpecError::ReservedOfficialNamespace)
        ));
        assert!(m_spoof.validate(true).is_ok());

        let mut m_no_whitelist = sample_manifest("community.trip-log");
        m_no_whitelist.egress_domains.clear();
        assert!(matches!(
            m_no_whitelist.validate(false),
            Err(SpecError::PrivacyRequiresEgressWhitelist(_))
        ));
    }

    #[test]
    fn ed25519_package_signature_roundtrip_and_tamper_rejection() {
        let (seed, pk) = generate_ed25519_keypair().unwrap();
        let pk_hex = hex::encode(pk);
        let archive = b"evpkg-tar-gz-binary-contents";
        let env = sign_payload_ed25519(&seed, archive);
        verify_payload_ed25519(archive, &env, Some(&pk_hex)).unwrap();
        assert!(verify_payload_ed25519(b"tampered", &env, Some(&pk_hex)).is_err());
    }
}
