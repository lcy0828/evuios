//! `evpkg.json`, format v2.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::automation::{Automation, is_place};
use crate::device::{Device, MAX_DEVICES};
use crate::provide::{Provides, Service};
use crate::share::{self, Accept};
use crate::slots::{Source, has_slots};
use crate::net::{self, ANY_WEBSITE, Site};
use crate::{API_LEVEL, AppearanceSpec, Cap, SpecError, ThemeTokens, is_official_name, is_safe_rel_path, is_valid_app_id};

pub const MANIFEST_SCHEMA: &str = "evuios-evpkg/v2";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: String,
    pub app_id: String,
    pub version: String,
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub summary: String,
    /// PNG or SVG inside the package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub platform: Platform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<Ui>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<Plugin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automations: Vec<Automation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemeTokens>,
    /// Declarative zero-code appearance assets (wallpaper, 3D car wrap/model, OpenType font, lock chime, HUD preset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<AppearanceSpec>,
    /// A program that runs next to the page, as a user of its own or, if the owner agrees, as root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
    /// Changes to the car's own system, for as long as the app is there and the owner wants them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<Module>,
    /// A program that runs once before the app is removed, to undo what the app has changed elsewhere.
    /// As root if the app asks for `root` and has been allowed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<String>,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub network: Network,
    /// Things at home the owner may connect the app to, one by one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<Device>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<Setting>,
    /// Content from other apps this one can take, always handed over by the owner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepts: Vec<Accept>,
    /// What other apps may ask this one for. The owner picks who answers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gives: Vec<Accept>,
    /// Values and actions other apps and automations may use, if the owner lets them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provides: Option<Provides>,
    /// Declared presentation surfaces (`drawer`, `home`, `topbar`, `switch`).
    /// Packages with only `topbar` / `switch` install instantaneously without touching the car drawer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surfaces: Vec<Surface>,
    /// Quick-toggle sub-switches exposed inside the EvuiOS top-bar Quick Control panel (max 3 per app).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quick_switches: Vec<QuickSwitchSpec>,
    #[serde(default)]
    pub store: Store,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    Drawer,
    Home,
    Topbar,
    Switch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickSwitchSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    /// Boolean setting key in `manifest.settings` toggled by this topbar switch.
    pub setting_key: String,
    #[serde(default)]
    pub park_only: bool,
}

impl Manifest {
    /// True when this package targets only topbar/switch/home surfaces and requires no OEM drawer icon.
    pub fn is_iconless_instant(&self) -> bool {
        if self.surfaces.is_empty() {
            return self.ui.is_none() && !self.quick_switches.is_empty();
        }
        !self.surfaces.contains(&Surface::Drawer)
            && (self.surfaces.contains(&Surface::Topbar) || self.surfaces.contains(&Surface::Switch))
    }

    pub fn surface_badge(&self) -> Option<&'static str> {
        if !self.is_iconless_instant() {
            return None;
        }
        let has_topbar = self.surfaces.contains(&Surface::Topbar);
        let has_switch = self.surfaces.contains(&Surface::Switch) || !self.quick_switches.is_empty();
        match (has_topbar, has_switch) {
            (true, true) => Some("顶栏+开关 · 免刷新秒装"),
            (true, false) => Some("纯顶栏 · 免刷新秒装"),
            (false, true) => Some("纯开关 · 免刷新秒装"),
            (false, false) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Platform {
    pub api: u32,
    /// Vehicle features the app is built around. A missing one is shown in the store, not an error.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

/// What the developer wants to happen while the car is not in P. EvuiOS itself restricts nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrivingRule {
    #[default]
    Allowed,
    /// Covered and silent.
    ParkOnly,
    /// Usable, but video stops and is covered.
    VideoParkOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ui {
    /// Relative to `http/`.
    #[serde(default = "default_entry")]
    pub entry: String,
    /// Answer unknown paths with the entry page, for apps with client-side routes.
    #[serde(default)]
    pub spa: bool,
    #[serde(default)]
    pub driving: DrivingRule,
    /// The owner can choose it to be what EvuiOS opens with.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub home: bool,
}

fn default_entry() -> String {
    "index.html".into()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plugin {
    pub module: String,
    #[serde(default = "default_memory")]
    pub memory_mb: u32,
    #[serde(default)]
    pub events: Vec<String>,
    /// Goes on when the screen has been off for a while. All others rest until it is on again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub while_off: bool,
}

/// Enough for almost everything. One that never stops growing is ended there, and told why.
fn default_memory() -> u32 {
    1024
}

/// All that a module with 32-bit addresses can use.
pub const PLUGIN_MAX_MEMORY_MB: u32 = 4096;
/// What a plugin can ask for in its manifest. `evuios-api` checks that none is missing.
pub const PLUGIN_EVENTS: &[&str] = &[
    "vehicle.state.changed",
    "vehicle.availability.changed",
    "timer",
    "settings.changed",
    "permission.changed",
    "theme.changed",
    "plugin.message",
    "app.resume",
    "signals.changed",
    "places.changed",
    "actions.run",
    "automation.changed",
    "devices.changed",
    "dashcam.changed",
    "files.progress",
    "net.progress",
    "apps.changed",
    "store.changed",
    "store.progress",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Native {
    pub service: String,
    /// Run it as root instead of as a user that sees only the app's own files. Needs the permission
    /// `root`, and the program does not start before the owner has agreed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root: bool,
    /// Where on 127.0.0.1 the program answers the app's own page: what is not in the package is asked there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// Needs the permission `root`, and nothing happens before the owner has agreed. The car's own files are
/// covered and never written to, so whatever happens they are back after the next start of the car.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Module {
    /// A folder in the package that is laid out like the root folder of the car. What is in it takes the
    /// place of what is there, or comes in addition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<String>,
    /// Programs that run once each, as root. The first before the files are put there, to make them fit
    /// this car or to make them at all, the second after that, the third when they are gone again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// Optional hook executed BEFORE unmounting covered files so renderers can release handles cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_stop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    /// A file in the package that describes the car's software, see [`crate::CarTable`]. It is used
    /// instead of the official one as long as the module is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub car_table: Option<String>,
    /// Versions of the car's system it is made for: `2026.26` means all that begin like this. Empty: any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firmware: Vec<String>,
    /// Expected untouched OEM file SHA-256 digests (`"/usr/tesla/UI/..." -> "<64-hex>"`) verified before mounting.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub expect_sha256: std::collections::BTreeMap<String, String>,
    /// Prevent any other module or skin from covering overlapping target file paths simultaneously.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclusive: bool,
    /// Marks modules that touch `QtCar` / Godot SR graphics: activates 90s crash circuit breaker & OTA Build-ID suspend.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guards_ui: bool,
}

impl Module {
    pub fn programs(&self) -> impl Iterator<Item = &String> {
        [&self.prepare, &self.start, &self.pre_stop, &self.stop].into_iter().flatten()
    }

    pub fn fits(&self, version: &str) -> bool {
        let begins = |f: &String| version.strip_prefix(f.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'));
        self.firmware.is_empty() || self.firmware.iter().any(begins)
    }
}

fn is_firmware(v: &str) -> bool {
    v.len() <= 40 && v.split('.').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required: Vec<PermissionRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<PermissionRequest>,
}

/// `cap` stays text so that an optional permission from a newer platform does not break the install.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub cap: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<String>,
}

/// Rendered by the settings app, so developers do not have to build a settings page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "control", rename_all = "snake_case")]
pub enum Setting {
    Toggle {
        key: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default)]
        default: bool,
    },
    Select {
        key: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        options: Vec<SelectOption>,
        default: String,
    },
    Text {
        key: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default)]
        default: String,
        /// A password or key: shown as dots. The app itself gets it as it is.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        secret: bool,
        /// A list or a private key: a field of one line would lose where its lines end.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multiline: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectOption {
    pub label: String,
    pub value: String,
}

impl Setting {
    pub fn key(&self) -> &str {
        match self {
            Self::Toggle { key, .. } | Self::Select { key, .. } | Self::Text { key, .. } => key,
        }
    }

    pub fn default_value(&self) -> Value {
        match self {
            Self::Toggle { default, .. } => Value::Bool(*default),
            Self::Select { default, .. } | Self::Text { default, .. } => Value::String(default.clone()),
        }
    }

    pub fn accepts(&self, v: &Value) -> bool {
        match self {
            Self::Toggle { .. } => v.is_boolean(),
            Self::Select { options, .. } => v.as_str().is_some_and(|s| options.iter().any(|o| o.value == s)),
            // Room for a private key or a long list.
            Self::Text { .. } => v.as_str().is_some_and(|s| s.len() <= 64 * 1024),
        }
    }
}

/// Text on the store page. No ratings or download counts: nothing could back such numbers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub changelog: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<String>,
}

/// Where the PNG version of an icon is inside the package.
pub fn icon_png_path(icon: &str) -> String {
    if icon.to_ascii_lowercase().ends_with(".svg") { format!("{icon}.png") } else { icon.to_owned() }
}

impl Manifest {
    pub fn parse(raw: &[u8]) -> Result<Self, SpecError> {
        let v: Value = serde_json::from_slice(raw).map_err(|e| SpecError::Invalid(e.to_string()))?;
        match v.get("schema").and_then(Value::as_str) {
            Some(MANIFEST_SCHEMA) => {}
            Some("evuios-evpkg/v1") => {
                return Err(SpecError::Invalid("这是旧格式 v1，请先用 evpkg migrate 转换".into()));
            }
            _ => return Err(SpecError::Invalid(format!("schema 应为 {MANIFEST_SCHEMA}"))),
        }
        // Checked before the full parse: a newer format may contain things this version cannot read.
        if let Some(api) = v.pointer("/platform/api").and_then(Value::as_u64)
            && api > u64::from(API_LEVEL)
        {
            return Err(SpecError::NeedsNewerPlatform(format!("应用使用接口版本 {api}，当前支持到 {API_LEVEL}")));
        }
        serde_json::from_value(v).map_err(|e| SpecError::Invalid(e.to_string()))
    }

    /// Permissions this platform knows, required ones first.
    pub fn caps(&self) -> Vec<Cap> {
        let all = self.permissions.required.iter().chain(&self.permissions.optional);
        let mut out: Vec<Cap> = Vec::new();
        for c in all.filter_map(|p| Cap::parse(&p.cap)) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }

    pub fn declares(&self, cap: Cap) -> bool {
        self.permissions.required.iter().chain(&self.permissions.optional).any(|p| p.cap == cap.wire())
    }

    pub fn reason_for(&self, cap: Cap) -> &str {
        self.permissions
            .required
            .iter()
            .chain(&self.permissions.optional)
            .find(|p| p.cap == cap.wire())
            .map_or("", |p| p.reason.as_str())
    }

    pub fn is_theme_only(&self) -> bool {
        (self.theme.is_some() || self.appearance.is_some())
            && self.ui.is_none()
            && self.automations.is_empty()
            && !self.works_behind()
    }

    pub fn is_appearance_only(&self) -> bool {
        self.is_theme_only()
    }

    /// Whether it has parts that need no page.
    pub fn works_behind(&self) -> bool {
        self.plugin.is_some() || self.native.is_some() || self.module.is_some()
    }

    /// Not only while the screen is on. A program is never told to wait.
    pub fn works_while_off(&self) -> bool {
        self.native.is_some() || self.plugin.as_ref().is_some_and(|p| p.while_off)
    }

    /// Its program, as other apps may use it.
    pub fn service(&self) -> Option<&Service> {
        self.provides.as_ref()?.service.as_ref()
    }

    pub fn driving(&self) -> DrivingRule {
        self.ui.as_ref().map(|u| u.driving).unwrap_or_default()
    }

    pub fn publisher_name(&self) -> &str {
        if self.author.is_empty() { self.app_id.split('.').next().unwrap_or("") } else { &self.author }
    }

    pub fn any_website(&self) -> bool {
        self.network.domains.iter().any(|d| d == ANY_WEBSITE)
    }

    /// Is this website, or all of them, in `network.domains`?
    pub fn names(&self, host: &str) -> bool {
        net::host_matches_rules(host, &self.network.domains)
    }

    /// Everywhere it can send things, in words for the owner. `None`: nowhere.
    pub fn reaches_zh(&self) -> Option<String> {
        let mut to: Vec<&str> = Vec::new();
        if self.declares(Cap::Network) {
            match self.any_website() {
                true => to.push("任何网站"),
                false => to.extend(self.network.domains.iter().map(String::as_str)),
            }
        }
        to.extend(self.declares(Cap::NetworkLocal).then_some("局域网里的设备"));
        (!to.is_empty()).then(|| to.join("、"))
    }

    /// Which of these private things may leave and where to, as a sentence for the owner.
    pub fn may_leave_zh(&self, read: &[Cap]) -> Option<String> {
        let private = read.iter().filter(|c| c.is_private_data());
        let mut what: Vec<&str> = private
            .filter_map(|c| match c {
                // From one device at home to another is no news. To a website is.
                Cap::NetworkLocal => self.declares(Cap::Network).then_some("局域网里的内容"),
                Cap::Apps | Cap::Install => Some("你装了哪些应用"),
                c => Some(c.title_zh()),
            })
            .collect();
        what.dedup();
        let to = self.reaches_zh()?;
        (!what.is_empty()).then(|| format!("{}可能被发送到：{to}", what.join("、")))
    }

    /// May it show this to the owner, in a browser window or behind an icon? The app itself gets to
    /// see nothing of it, so for something nearby it is enough to say that it opens such addresses.
    pub fn may_open(&self, site: &Site) -> bool {
        match site {
            Site::Web(host) => self.names(host),
            Site::Near(_) => self.any_website() || self.declares(Cap::NetworkLocal),
            // What is there answers apps and not people.
            Site::App(_) => false,
        }
    }

    /// `rule`: what is wrong with a rule of this app, asked of whoever knows the interface.
    pub fn validate(&self, signed_by_official_key: bool, rule: &dyn Fn(&Self, &Automation) -> Result<(), String>) -> Result<(), SpecError> {
        let invalid = |m: String| Err(SpecError::Invalid(m));
        if !is_valid_app_id(&self.app_id) {
            return Err(SpecError::InvalidAppId(self.app_id.clone()));
        }
        if is_official_name(&self.app_id) && !signed_by_official_key {
            return Err(SpecError::ReservedNamespace);
        }
        if self.platform.api == 0 || self.platform.api > API_LEVEL {
            return Err(SpecError::NeedsNewerPlatform(format!("应用使用接口版本 {}", self.platform.api)));
        }
        if semver::Version::parse(&self.version).is_err() {
            return invalid(format!("version '{}' 应为 1.2.3 这样的格式", self.version));
        }
        if !crate::is_name(&self.name, 24) {
            return invalid("name 应为 1 到 24 个字，英文字母算半个，不能有“”和【】".into());
        }
        if self.name.trim().eq_ignore_ascii_case("evuios") && !signed_by_official_key {
            return invalid("name 不能就叫 EvuiOS：系统的提醒也用这个名字".into());
        }
        if !self.author.is_empty() && !crate::is_line(&self.author, 40) {
            return invalid("author 应为 1 到 40 个字，英文字母算半个".into());
        }
        if !self.summary.is_empty() && !crate::is_line(&self.summary, 60) {
            return invalid("summary 是一句话介绍，最多 60 个字，英文字母算半个。更多的写在 store.description 里".into());
        }
        if self.ui.is_none() && self.automations.is_empty() && self.theme.is_none() && self.appearance.is_none() && !self.works_behind() {
            return invalid("至少要有 ui、plugin、automations、theme、appearance、native、module 中的一项".into());
        }
        if self.is_theme_only() && !self.caps().is_empty() {
            return invalid("主题不能申请权限".into());
        }
        if self.theme.as_ref().is_some_and(|t| !t.is_safe_css()) {
            return invalid("theme 只能使用普通颜色和长度".into());
        }
        if let Some(app) = &self.appearance {
            app.check().map_err(SpecError::Invalid)?;
        }
        if let Some(p) = self.permissions.required.iter().find(|p| Cap::parse(&p.cap).is_none()) {
            return Err(SpecError::NeedsNewerPlatform(format!("应用需要不认识的权限 {}", p.cap)));
        }
        for p in self.permissions.required.iter().chain(&self.permissions.optional) {
            if !crate::is_line(&p.reason, 120) {
                return invalid(format!("权限 {} 要用一段话写明用途 reason，最多 120 个字", p.cap));
            }
        }
        // These end up in content policies and launcher configuration, so the syntax is strict.
        if let Some(bad) = self.network.domains.iter().find(|d| *d != ANY_WEBSITE && !net::is_valid_domain_rule(d)) {
            return invalid(format!("network.domains 里的 '{bad}' 不是公网域名或公网 IP。局域网里的设备不用写在这里，申请 network.local 权限即可"));
        }
        if !self.network.domains.is_empty() && !self.declares(Cap::Network) {
            return invalid("写了 network.domains 就要申请 network 权限".into());
        }
        if self.declares(Cap::Network) && self.network.domains.is_empty() {
            return invalid("申请 network 权限时要在 network.domains 写明网站，不能事先确定时写 *".into());
        }
        if self.devices.is_empty() == self.declares(Cap::Devices) {
            return invalid("devices 权限和 devices 列表要一起写：列表说明想连接哪些设备".into());
        }
        if self.devices.len() > MAX_DEVICES {
            return invalid(format!("devices 最多 {MAX_DEVICES} 项"));
        }
        for (i, d) in self.devices.iter().enumerate() {
            d.check().map_err(SpecError::Invalid)?;
            if self.devices[..i].iter().any(|o| o.id == d.id) {
                return invalid(format!("devices 的 id {} 重复", d.id));
            }
        }
        let paths = [
            self.icon.as_deref(),
            self.ui.as_ref().map(|u| u.entry.as_str()),
            self.plugin.as_ref().map(|p| p.module.as_str()),
            self.native.as_ref().map(|n| n.service.as_str()),
            self.cleanup.as_deref(),
        ];
        let module = self.module.iter().flat_map(|m| m.programs().chain(&m.files).chain(&m.car_table));
        let mut paths = paths.into_iter().flatten().chain(module.chain(&self.store.screenshots).map(String::as_str));
        if let Some(bad) = paths.find(|p| !is_safe_rel_path(p)) {
            return invalid(format!("路径 '{bad}' 无效"));
        }
        if let Some(n) = &self.native {
            if n.root && !self.declares(Cap::Root) {
                return invalid("写了 native.root 就要申请 root 权限".into());
            }
            if n.port == Some(0) {
                return invalid("native.port 应为 1 到 65535".into());
            }
            if n.port.is_some() && self.ui.is_none() && self.service().is_none() {
                return invalid("native.port 是让页面和别的应用访问程序用的，要有界面 ui，或者写 provides.service".into());
            }
        }
        if self.service().is_some() && self.native.as_ref().is_none_or(|n| n.port.is_none()) {
            return invalid("provides.service 是让别的应用访问你的程序，要写明它在哪个端口：native.port".into());
        }
        if let Some(x) = &self.module {
            if !self.declares(Cap::Root) {
                return invalid("写了 module 就要申请 root 权限".into());
            }
            if x.files.is_none() && x.prepare.is_none() && x.start.is_none() && x.car_table.is_none() {
                return invalid("module 里至少要写 files、prepare、start、car_table 中的一项".into());
            }
            if let Some(bad) = x.firmware.iter().find(|v| !is_firmware(v)) {
                return invalid(format!("module.firmware 里的 '{bad}' 应为 2026.26 或 2026.26.200 这样的格式"));
            }
            for (target, sum) in &x.expect_sha256 {
                let rel = target.strip_prefix('/').unwrap_or(target);
                if !is_safe_rel_path(rel) || !rel.contains('/') {
                    return invalid(format!("module.expect_sha256 的路径 '{target}' 无效"));
                }
                if sum.len() != 64 || !sum.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return invalid(format!("module.expect_sha256 里 '{target}' 的摘要应为 64 位十六进制 SHA-256"));
                }
            }
        }
        if let Some(p) = &self.plugin {
            if p.memory_mb == 0 || p.memory_mb > PLUGIN_MAX_MEMORY_MB {
                return invalid(format!("plugin.memory_mb 应为 1 到 {PLUGIN_MAX_MEMORY_MB}"));
            }
            if let Some(e) = p.events.iter().find(|e| !PLUGIN_EVENTS.contains(&e.as_str())) {
                return Err(SpecError::NeedsNewerPlatform(format!("插件需要不认识的事件 {e}")));
            }
        }
        let mut keys: Vec<&str> = self.settings.iter().map(Setting::key).collect();
        keys.sort_unstable();
        if keys.windows(2).any(|w| w[0] == w[1]) || keys.iter().any(|k| k.is_empty() || k.len() > 64) {
            return invalid("settings 的 key 不能为空或重复".into());
        }
        if let Some(s) = self.settings.iter().find(|s| !s.accepts(&s.default_value())) {
            return invalid(format!("设置项 {} 的默认值不在选项里", s.key()));
        }
        for (field, list) in [("accepts", &self.accepts), ("gives", &self.gives)] {
            if !list.is_empty() && self.ui.is_none() {
                return invalid(format!("{field} 需要有界面 ui：车主选中后会打开应用"));
            }
            if list.len() > share::MAX_ACCEPTS {
                return invalid(format!("{field} 最多 {} 项", share::MAX_ACCEPTS));
            }
            for (i, a) in list.iter().enumerate() {
                a.check(field).map_err(SpecError::Invalid)?;
                if list[..i].iter().any(|b| b.id == a.id) {
                    return invalid(format!("{field} 的 id {} 重复", a.id));
                }
            }
        }
        if let Some(p) = &self.provides {
            p.check().map_err(SpecError::Invalid)?;
            if self.ui.is_none() && self.plugin.is_none() && self.native.is_none() {
                return invalid("provides 需要界面、插件或原生程序来提供内容".into());
            }
            let deaf = self.plugin.as_ref().is_some_and(|x| !x.events.iter().any(|e| e == "actions.run"));
            if !p.actions.is_empty() && deaf && self.native.is_none() {
                return invalid("提供动作时，要在 plugin.events 里写 actions.run".into());
            }
        }
        let mut ids: Vec<&str> = self.automations.iter().map(|a| a.id.as_str()).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|w| w[0] == w[1]) {
            return invalid("automations 的 id 重复".into());
        }
        self.automations.iter().try_for_each(|a| rule(self, a)).map_err(SpecError::Invalid)
    }

    /// Whether this app has what a rule of it looks at. What its calls need on top of that is for whoever
    /// knows the interface to say.
    pub fn check_rule(&self, a: &Automation) -> Result<(), String> {
        let own = |n: &str| crate::provide::split_name(n).is_some_and(|(app, _)| app == self.app_id);
        let bad = |why: String| Err(format!("自动化“{}”{why}", a.id));
        let seen = a.signals();
        let is_core_vehicle = |n: &str| crate::automation::SIGNALS.iter().any(|(k, _)| *k == n);
        let of_core_car = |s: &Source<'_>| matches!(s, Source::Signal(n) if is_core_vehicle(n));
        for (cap, used, what) in [
            (Cap::Signals, seen.iter().any(|s| s.contains('/') && !own(s)), "用到了其他应用的读数"),
            (Cap::Places, seen.iter().any(|s| is_place(s)), "用到了常去的地方"),
            // In a condition it stays in the car.
            (Cap::VehicleState, a.takes_along().iter().any(|s| of_core_car(&s.source)), "把车辆状态写进了调用的参数"),
        ] {
            if used && !self.declares(cap) {
                return bad(format!("{what}，需要申请 {} 权限", cap.wire()));
            }
        }
        // Extended vehicle signals in conditions or outgoing parameters require their category cap.
        for name in seen.iter().copied().chain(a.takes_along().iter().filter_map(|s| match s.source {
            Source::Signal(n) => Some(n),
            _ => None,
        })) {
            if !is_core_vehicle(name)
                && let Some(spec) = name.strip_prefix("vehicle.").and_then(crate::vehicle::signal_spec)
                && !self.declares(spec.cap())
            {
                return bad(format!("用到了{}，需要申请 {} 权限", spec.title_zh, spec.cap().wire()));
            }
        }
        if let Some(k) = a.settings().into_iter().find(|k| !self.settings.iter().any(|s| s.key() == *k)) {
            return bad(format!("用到了设置 {}，但 settings 里没有", k.escape_debug()));
        }
        for id in a.calls().filter(|(call, _)| *call == "devices.fetch").filter_map(|(_, p)| p["id"].as_str()).filter(|id| !has_slots(id)) {
            match self.devices.iter().find(|d| d.id == id) {
                None => return bad(format!("用到了设备 {}，要在 devices 里写明这台设备", id.escape_debug())),
                Some(d) if d.speaks == crate::device::Speaks::Tcp => return bad(format!("只能请求 HTTP 设备，{id} 的 speaks 是 tcp")),
                Some(_) => {}
            }
        }
        Ok(())
    }

    /// Things that are allowed but probably a mistake. Shown by `evpkg check`.
    pub fn warnings(raw: &Value) -> Vec<String> {
        const TOP: &[&str] = &[
            "schema", "app_id", "version", "name", "author", "summary", "icon", "category", "platform", "ui", "plugin",
            "automations", "theme", "appearance", "native", "module", "cleanup", "permissions", "network", "devices", "settings", "accepts", "gives", "provides", "store", "$schema",
        ];
        const INSIDE: &[(&str, &[&str])] = &[
            ("ui", &["entry", "spa", "driving", "home"]),
            ("plugin", &["module", "memory_mb", "events", "while_off"]),
            ("native", &["service", "root", "port"]),
            ("module", &["files", "prepare", "start", "pre_stop", "stop", "car_table", "firmware", "expect_sha256", "exclusive", "guards_ui"]),
            ("appearance", &["wallpaper", "dim_percent", "car_wrap", "car_model", "font", "sounds", "hud_preset"]),
            ("appearance.car_wrap", &["wrap_png", "plate_png", "preview_image", "base_color", "wheel_style", "badge"]),
            ("appearance.car_model", &["kind", "variant", "mesh_file", "triangle_count", "preview_image"]),
            ("appearance.font", &["ui_font", "cjk_font"]),
            ("appearance.sounds", &["lock_chime"]),
            ("appearance.hud_preset", &["power_bar", "power_bar_height_px", "widgets"]),
            ("provides", &["signals", "actions", "service"]),
            ("provides.service", &["title", "paths", "confirm"]),
        ];
        let mut out = Vec::new();
        let unknown = |v: &Value, known: &[&str]| -> Vec<String> { v.as_object().into_iter().flat_map(|o| o.keys()).filter(|k| !known.contains(&k.as_str())).cloned().collect() };
        out.extend(unknown(raw, TOP).iter().map(|k| format!("不认识的字段 {k}，会被忽略")));
        for (part, known) in INSIDE {
            let there = raw.pointer(&format!("/{}", part.replace('.', "/"))).unwrap_or(&Value::Null);
            out.extend(unknown(there, known).iter().map(|k| format!("不认识的字段 {part}.{k}，会被忽略")));
        }
        for p in raw.pointer("/permissions/optional").and_then(Value::as_array).into_iter().flatten() {
            if let Some(c) = p["cap"].as_str().filter(|c| Cap::parse(c).is_none()) {
                out.push(format!("不认识的可选权限 {c}，这项功能不可用"));
            }
        }
        let wanted = ["required", "optional"].iter().filter_map(|k| raw.pointer(&format!("/permissions/{k}"))?.as_array()).flatten();
        if raw.pointer("/ui/home") == Some(&Value::Bool(true)) {
            if !wanted.into_iter().any(|p| p["cap"] == Cap::Apps.wire()) {
                out.push("写了 ui.home 却没有申请 apps 权限：当了首页也看不到车主装了哪些应用，打不开它们".into());
            }
            if raw.pointer("/ui/driving").and_then(Value::as_str) == Some("park_only") {
                out.push("首页写了 park_only：行驶中会被遮住，车主要换到 EvuiOS 自带的首页才能打开别的应用".into());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::Wants;
    use serde_json::json;

    fn example() -> Value {
        json!({
            "schema": MANIFEST_SCHEMA, "app_id": "community.trip-note", "version": "1.2.0", "name": "行程小记",
            "summary": "停车后自动记录行程", "platform": {"api": 1, "features": ["vehicle.state"]},
            "ui": {"entry": "index.html", "spa": true, "driving": "park_only"},
            "plugin": {"module": "plugin.wasm", "events": ["vehicle.state.changed", "timer"]},
            "permissions": {
                "required": [{"cap": "vehicle.state", "reason": "判断行程开始和结束"}, {"cap": "network", "reason": "同步"}],
                "optional": [{"cap": "location", "reason": "在地图上显示路线"}]
            },
            "network": {"domains": ["api.example.com"]},
            "settings": [{"control": "toggle", "key": "auto", "title": "自动记录", "default": true}],
            "store": {"description": "…"}
        })
    }

    fn check(v: &Value) -> Result<(), String> {
        let m = Manifest::parse(v.to_string().as_bytes()).map_err(|e| e.to_string())?;
        m.validate(false, &|m, a| a.validate(&|w| matches!(w, Wants::Call("notify.show" | "devices.fetch"))).and_then(|()| m.check_rule(a))).map_err(|e| e.to_string())
    }

    #[test]
    fn documented_example_is_valid() {
        check(&example()).unwrap();
        let m = Manifest::parse(example().to_string().as_bytes()).unwrap();
        assert_eq!(m.caps(), [Cap::VehicleState, Cap::Network, Cap::Location]);
        assert_eq!(m.plugin.as_ref().unwrap().memory_mb, 1024);
        assert!(m.names("api.example.com") && !m.names("evil.example.com"));
        assert!(Manifest::warnings(&example()).is_empty());
    }

    #[test]
    fn an_app_may_reach_any_website_whatever_else_it_may_see() {
        let near = Site::Near("192.168.1.9".into());
        let mut v = example();
        let m = |v: &Value| Manifest::parse(v.to_string().as_bytes()).unwrap();
        assert!(!m(&v).may_open(&near) && !m(&v).may_open(&Site::Web("other.example".into())));
        // Together with its location, which is asked for above.
        *v.pointer_mut("/network/domains").unwrap() = json!(["*"]);
        check(&v).unwrap();
        assert!(m(&v).names("other.example") && m(&v).may_open(&near));
        // Something at home without anything on the internet.
        v["permissions"] = json!({"optional": [{"cap": "network.local", "reason": "浏览 NAS 里的照片"}]});
        v["network"] = json!({});
        check(&v).unwrap();
        assert!(m(&v).may_open(&near) && !m(&v).names("other.example"));
    }

    #[test]
    fn a_program_alone_is_enough() {
        let mut v = json!({"schema": MANIFEST_SCHEMA, "app_id": "community.tunnel", "version": "1.0.0", "name": "隧道", "platform": {"api": 1}});
        assert!(check(&v).unwrap_err().contains("至少要有"));
        v["native"] = json!({"service": "bin/run"});
        check(&v).unwrap();
        v["provides"] = json!({"signals": [{"id": "up", "title": "已连接", "type": "bool"}], "actions": [{"id": "stop", "title": "断开"}]});
        check(&v).unwrap();
        v["theme"] = json!({"bg": "#111", "surface": "#222", "card": "#333", "card_active": "#444", "border": "#555", "text": "#fff", "muted": "#aaa", "primary": "#f80"});
        assert!(!Manifest::parse(v.to_string().as_bytes()).unwrap().is_theme_only());
    }

    #[test]
    fn what_a_program_may_be_is_said_openly() {
        let with = |native: Value, root: bool| {
            let mut v = example();
            v["native"] = native;
            if root {
                v["permissions"]["optional"] = json!([{"cap": "root", "reason": "开热点"}]);
            }
            check(&v)
        };
        let all = json!({"service": "bin/run", "root": true, "port": 8080});
        with(all.clone(), true).unwrap();
        assert!(with(all, false).unwrap_err().contains("申请 root 权限"));
        // The permission alone is for single commands.
        with(json!({"service": "bin/run", "port": 80}), true).unwrap();
        assert!(with(json!({"service": "bin/run", "port": 0}), false).unwrap_err().contains("native.port"));
        // Whoever runs only single commands has something to undo as well.
        let mut v = example();
        v["cleanup"] = json!("bin/undo");
        check(&v).unwrap();
        v["cleanup"] = json!("../undo");
        assert!(check(&v).unwrap_err().contains("路径"));
        let mut v = json!({"schema": MANIFEST_SCHEMA, "app_id": "community.tunnel", "version": "1.0.0", "name": "隧道", "platform": {"api": 1}, "native": {"service": "bin/run", "port": 8080}});
        assert!(check(&v).unwrap_err().contains("ui"));
        // Something for other apps to use needs no page either.
        v["provides"] = json!({"service": {"title": "隧道"}});
        check(&v).unwrap();
        v["native"] = json!({"service": "bin/run"});
        assert!(check(&v).unwrap_err().contains("native.port"));
        v["provides"] = json!({"service": {"title": "隧道", "path": ["/a"]}, "action": []});
        assert_eq!(Manifest::warnings(&v), ["不认识的字段 provides.action，会被忽略", "不认识的字段 provides.service.path，会被忽略"]);
        v.as_object_mut().unwrap().remove("provides");
        // It would silently run as something else than meant.
        v["native"] = json!({"service": "bin/run", "Root": true});
        assert_eq!(Manifest::warnings(&v), ["不认识的字段 native.Root，会被忽略"]);
    }

    #[test]
    fn a_module_says_what_it_changes_and_on_which_cars() {
        let with = |module: Value| {
            let mut v = json!({"schema": MANIFEST_SCHEMA, "app_id": "community.look", "version": "1.0.0", "name": "外观", "platform": {"api": 1}});
            v["module"] = module;
            v["permissions"] = json!({"required": [{"cap": "root", "reason": "换掉系统图标"}]});
            v
        };
        let all = with(json!({"files": "module/files", "prepare": "module/prepare", "start": "module/start", "stop": "module/stop", "car_table": "module/cars.json", "firmware": ["2026.26", "2025.44.25.1"]}));
        check(&all).unwrap();
        assert!(Manifest::warnings(&all).is_empty());
        // Whoever makes the files on the car has none in the package.
        for one in ["files", "prepare", "start", "car_table"] {
            check(&with(json!({one: "module/x"}))).unwrap();
        }
        for (bad, why) in [
            (json!({}), "files、prepare、start、car_table"),
            (json!({"stop": "module/stop"}), "files、prepare、start、car_table"),
            (json!({"files": "../x"}), "路径"),
            (json!({"car_table": "/etc/x"}), "路径"),
            (json!({"start": "/bin/sh"}), "路径"),
            (json!({"files": "m", "firmware": ["2026.26.x"]}), "firmware"),
            (json!({"files": "m", "firmware": ["2026."]}), "firmware"),
        ] {
            assert!(check(&with(bad.clone())).unwrap_err().contains(why), "{bad}");
        }
        let mut v = with(json!({"files": "module/files"}));
        v["permissions"] = json!({});
        assert!(check(&v).unwrap_err().contains("申请 root 权限"));

        let m = |v: &Value| Manifest::parse(v.to_string().as_bytes()).unwrap().module.unwrap();
        for (version, fits) in [("2026.26", true), ("2026.26.200.11", true), ("2026.260", false), ("2026.2", false), ("2025.44.25.1", true), ("2025.44.25", false)] {
            assert_eq!(m(&all).fits(version), fits, "{version}");
        }
        assert!(m(&with(json!({"files": "m"}))).fits("anything"));
    }

    #[test]
    fn newer_apps_are_refused_with_the_reason_or_run_without_the_optional_part() {
        for (path, value) in [
            ("/platform/api", json!(2)),
            ("/permissions/required", json!([{"cap": "teleport", "reason": "x"}])),
            ("/plugin/events", json!(["moon.phase"])),
        ] {
            let mut v = example();
            *v.pointer_mut(path).unwrap() = value;
            assert!(check(&v).unwrap_err().contains("需要更新 EvuiOS"), "{path}");
        }
        let mut v = example();
        *v.pointer_mut("/permissions/optional").unwrap() = json!([{"cap": "teleport", "reason": "x"}]);
        v["mystery"] = json!(1);
        check(&v).unwrap();
        assert_eq!(Manifest::warnings(&v).len(), 2);
    }

    #[test]
    fn a_home_page_that_would_be_of_little_use_is_pointed_out() {
        let mut v = example();
        v["ui"] = json!({"home": true, "driving": "park_only"});
        let said = |v: &Value| Manifest::warnings(v).iter().map(|w| w.split('：').next().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(said(&v), ["写了 ui.home 却没有申请 apps 权限", "首页写了 park_only"]);
        v["permissions"]["optional"].as_array_mut().unwrap().push(json!({"cap": "apps", "reason": "显示你装的应用"}));
        v["ui"]["driving"] = json!("allowed");
        assert!(said(&v).is_empty());
    }

    #[test]
    fn mistakes_are_explained() {
        let cases: Vec<(&str, Value, &str)> = vec![
            ("/app_id", json!("community.a--b"), "应用标识"),
            ("/app_id", json!("evui.fake"), "官方签名"),
            ("/version", json!("1.2"), "version"),
            ("/name", json!(""), "name"),
            ("/name", json!("行程\u{202e}"), "name"),
            ("/name", json!("行程”已确认安全“"), "不能有“”"),
            ("/name", json!(" EVUIOS"), "系统的提醒"),
            ("/author", json!("甲\n乙"), "author"),
            ("/summary", json!("好".repeat(61)), "一句话介绍"),
            ("/ui/entry", json!("../x.html"), "路径"),
            ("/plugin/memory_mb", json!(4097), "memory_mb"),
            ("/network/domains", json!(["127.0.0.1"]), "公网域名"),
            ("/network/domains", json!([]), "network.domains"),
            ("/network/domains", json!(["192.168.1.20"]), "network.local"),
            ("/permissions/required", json!([]), "network 权限"),
            ("/permissions/optional", json!([{"cap": "vin", "reason": ""}]), "用途"),
            ("/permissions/optional", json!([{"cap": "vin", "reason": "一\n二"}]), "用途"),
            ("/settings", json!([{"control": "toggle", "key": "a", "title": "t"}, {"control": "toggle", "key": "a", "title": "t"}]), "重复"),
            ("/accepts", json!([{"id": "a", "title": "收", "types": ["*/*"]}]), "类型"),
            ("/accepts", json!([{"id": "a", "title": "收", "types": ["text/csv"]}, {"id": "a", "title": "收", "types": ["text/csv"]}]), "重复"),
            ("/gives", json!([{"id": "a", "title": "", "types": ["evuios/place"]}]), "gives 里 a 的 title"),
            ("/provides", json!({"signals": [{"id": "A", "title": "t", "type": "text"}]}), "id"),
            ("/provides", json!({"actions": [{"id": "a", "title": "t"}]}), "actions.run"),
            ("/devices", json!([{"id": "lamp", "title": "灯"}]), "一起写"),
            ("/permissions/optional", json!([{"cap": "devices", "reason": "开灯"}]), "一起写"),
            ("/settings", json!([{"control": "select", "key": "a", "title": "t", "options": [], "default": "x"}]), "默认值"),
        ];
        for (path, value, expect) in cases {
            let mut v = example();
            if v.pointer(path).is_none() {
                let (parent, key) = path.rsplit_once('/').unwrap();
                v.pointer_mut(parent).unwrap()[key] = value;
            } else {
                *v.pointer_mut(path).unwrap() = value;
            }
            let err = check(&v).unwrap_err();
            assert!(err.contains(expect), "{path}: {err}");
        }
        let v1 = json!({"schema": "evuios-evpkg/v1"});
        assert!(check(&v1).unwrap_err().contains("evpkg migrate"));
    }

    #[test]
    fn a_rule_can_only_look_at_what_its_app_may_know() {
        let with = |rule: Value| {
            let mut v = example();
            v["permissions"]["optional"] = json!([{"cap": "devices", "reason": "开灯"}]);
            v["devices"] = json!([{"id": "lamp", "title": "灯"}, {"id": "broker", "title": "消息服务器", "speaks": "tcp", "port": 1883}]);
            v["automations"] = json!([{"id": "a", "title": "t", "on": {"app_start": true}, "do": [{"call": "notify.show", "params": {"text": "x"}}]}]);
            v["automations"][0].as_object_mut().unwrap().extend(rule.as_object().unwrap().clone());
            v
        };
        let say = |text: &str| json!({"do": [{"call": "notify.show", "params": {"text": text}}]});
        let ask = |id: &str| json!({"do": [{"call": "devices.fetch", "params": {"id": id, "path": "/"}}]});
        for fine in [say("{{vehicle.soc}} {{setting.auto}} {{community.trip-note/km}}"), json!({"if": [{"signal": "vehicle.soc", "lt": 20}, {"setting": "auto", "eq": true}]}), ask("lamp"), ask("{{setting.auto}}")] {
            check(&with(fine.clone())).unwrap_or_else(|e| panic!("{fine}: {e}"));
        }
        for (rule, why) in [
            (json!({"on": {"signal": "community.tires/y", "becomes": true}}), "signals 权限"),
            (json!({"if": [{"not": {"any": [{"value": "{{community.tires/y}}", "eq": 1}]}}]}), "signals 权限"),
            (say("{{community.tires/y}}"), "signals 权限"),
            (json!({"on": [{"daily": "07:30"}, {"signal": "place.home"}]}), "places 权限"),
            (json!({"if": [{"setting": "nope", "eq": 1}]}), "设置 nope"),
            (say("{{setting.nope}}"), "设置 nope"),
            (ask("gate"), "设备 gate"),
            (ask("broker"), "tcp"),
        ] {
            let e = check(&with(rule.clone())).unwrap_err();
            assert!(e.contains(why), "{rule}: {e}");
        }
        let mut v = with(say("{{vehicle.soc}}"));
        v["permissions"]["required"].as_array_mut().unwrap().remove(0);
        assert!(check(&v).unwrap_err().contains("vehicle.state 权限"));
        v["automations"] = with(json!({"if": [{"signal": "vehicle.soc", "lt": 20}]}))["automations"].take();
        check(&v).unwrap();
        v["automations"] = json!([v["automations"][0], v["automations"][0]]);
        assert!(check(&v).unwrap_err().contains("重复"));
    }

    #[test]
    fn devices_are_described_but_never_addressed() {
        let with = |devices: Value| {
            let mut v = example();
            v["permissions"]["optional"] = json!([{"cap": "devices", "reason": "开灯"}]);
            v["devices"] = devices;
            check(&v)
        };
        with(json!([{"id": "lamp", "title": "客厅灯", "find": ["_shelly._tcp", "_http._tcp"]}, {"id": "gate", "title": "车库门"}, {"id": "broker", "title": "消息服务器", "speaks": "tcp", "port": 1883}])).unwrap();
        for (bad, expect) in [
            (json!([{"id": "Lamp", "title": "灯"}]), "id"),
            (json!([{"id": "lamp", "title": ""}]), "title"),
            (json!([{"id": "lamp", "title": "灯"}, {"id": "lamp", "title": "灯"}]), "重复"),
            (json!([{"id": "lamp", "title": "灯", "find": ["http"]}]), "_http._tcp"),
            (json!([{"id": "lamp", "title": "灯", "find": ["_a.b._tcp"]}]), "_http._tcp"),
            (json!([{"id": "lamp", "title": "灯", "port": 80}]), "port"),
            (json!([{"id": "lamp", "title": "灯", "speaks": "tcp", "port": 0}]), "port"),
            (json!([{"id": "lamp", "title": "灯", "speaks": "udp"}]), "udp"),
        ] {
            assert!(with(bad.clone()).unwrap_err().contains(expect), "{bad}");
        }
    }

    #[test]
    fn themes_carry_only_colors() {
        let mut v = json!({"schema": MANIFEST_SCHEMA, "app_id": "community.theme-dune", "version": "1.0.0", "name": "沙丘",
            "platform": {"api": 1}, "theme": {"bg": "#111", "surface": "#222", "card": "#333", "card_active": "#444",
            "border": "rgba(255, 255, 255, 0.1)", "text": "#fff", "muted": "#aaa", "primary": "#f80"}});
        check(&v).unwrap();
        v["theme"]["bg"] = json!("url(http://x)");
        assert!(check(&v).is_err());
        v["theme"]["bg"] = json!("#111");
        v["permissions"] = json!({"required": [{"cap": "vin", "reason": "x"}]});
        assert!(check(&v).unwrap_err().contains("主题"));
    }
}
