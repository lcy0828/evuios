//! Unpacks a package into a folder of its own and looks through it. Nothing in there runs, or is
//! installed, before somebody has decided that it should be.
//!
//! This finds broken packages and obvious mistakes. It does not prove that an app is harmless; what
//! an app can really do is limited while it runs, by its own origin, permissions and confirmations.
//!
//! A package may be as large as there is room for. So it is never in memory as a whole.

pub mod code;

use std::collections::BTreeSet;
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use evpkg_spec::{Cap, CarTable, Level, Manifest, is_safe_rel_path};
use evuios_store::Draft;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use tar::{Archive, Builder, EntryType, Header};

/// All their names are in memory. Not a limit that any app should meet.
pub const MAX_FILES: usize = 200_000;
/// These are in memory as a whole when they are used.
pub const MAX_PLUGIN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
/// Text beyond this is not searched for hints.
const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;
/// So many files of a module are named one by one.
const NAMED: usize = 5;
/// As much of a program as says what it was made for.
const START: usize = 20;
/// Above this, packing as small as possible takes longer than anybody wants to wait.
const LARGE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingLevel {
    /// Cannot be installed.
    Block,
    /// The owner should know before installing.
    Notice,
    /// Only useful to the developer.
    Hint,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub level: FindingLevel,
    pub rule: String,
    pub file: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub app_id: String,
    pub files: usize,
    pub bytes: u64,
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn blocked(&self) -> bool {
        self.findings.iter().any(|f| f.level == FindingLevel::Block)
    }

    pub fn refused(rule: &str, message: impl Into<String>) -> Self {
        let mut r = Self::default();
        r.add(FindingLevel::Block, rule, "", message);
        r
    }

    pub fn first_reason(&self) -> &str {
        self.findings.iter().find(|f| f.level == FindingLevel::Block).map_or("", |f| &f.message)
    }

    pub fn add(&mut self, level: FindingLevel, rule: &str, file: &str, message: impl Into<String>) {
        self.findings.push(Finding { level, rule: rule.into(), file: file.into(), message: message.into() });
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Trust {
    pub official: bool,
}

/// One file of a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    start: Vec<u8>,
}

/// What came out of a package. The folder goes when this does, unless somebody has moved it away.
#[derive(Debug)]
pub struct Package {
    pub manifest: Manifest,
    pub files: Vec<Entry>,
    pub report: Report,
    folder: Draft,
}

impl Package {
    /// Where the files are.
    pub fn dir(&self) -> PathBuf {
        self.folder.path().join(FILES)
    }

    pub fn has(&self, path: &str) -> bool {
        self.files.iter().any(|f| f.path == path)
    }

    /// A file that is to be looked at as a whole. `None` when it is not there, or longer than that.
    pub fn read(&self, path: &str, most: u64) -> Option<Vec<u8>> {
        let f = self.files.iter().find(|f| f.path == path && f.size <= most)?;
        fs::read(self.dir().join(&f.path)).ok()
    }
}

const FILES: &str = "files";

/// Asked before so many more bytes are written. `Err` says why there is no room for them.
pub type Room<'a> = &'a mut dyn FnMut(u64) -> Result<(), String>;

/// `beside`: in here it gets a folder of its own. `Err` when the archive or manifest cannot be read at
/// all; otherwise see [`Report::blocked`].
pub fn inspect(packed: impl Read, beside: &Path, trust: Trust, room: Room<'_>) -> Result<Package, Box<Report>> {
    let refuse = |rule: &str, msg: String| Box::new(Report::refused(rule, msg));
    let folder = Draft::new(beside).map_err(|e| refuse("not_written", format!("写入失败：{e}")))?;
    let dir = folder.path().join(FILES);
    let files = unpack(packed, &dir, room).map_err(|(rule, e)| refuse(rule, e))?;
    let Some(own) = files.iter().find(|f| f.path == "evpkg.json") else {
        return Err(refuse("no_manifest", "包里没有 evpkg.json".into()));
    };
    if own.size > MAX_MANIFEST_BYTES {
        return Err(refuse("bad_manifest", format!("evpkg.json 超过 {} MB", MAX_MANIFEST_BYTES >> 20)));
    }
    let raw = &fs::read(dir.join("evpkg.json")).map_err(|e| refuse("not_written", format!("读取失败：{e}")))?;
    let manifest = Manifest::parse(raw).map_err(|e| refuse("bad_manifest", e.to_string()))?;
    let mut report = Report { app_id: manifest.app_id.clone(), files: files.len(), bytes: files.iter().map(|f| f.size).sum(), findings: Vec::new() };
    if let Err(e) = manifest.validate(trust.official, &evuios_api::rules::check) {
        report.add(FindingLevel::Block, "bad_manifest", "evpkg.json", e.to_string());
    }
    for w in serde_json::from_slice(raw).map(|v| Manifest::warnings(&v)).unwrap_or_default() {
        report.add(FindingLevel::Hint, "manifest_hint", "evpkg.json", w);
    }
    for p in manifest.automations.iter().flat_map(evuios_api::shape::rule_problems) {
        report.add(FindingLevel::Hint, "rule_params", "evpkg.json", p.text);
    }
    for f in files.iter().filter(|f| started(&manifest).any(|s| *s == f.path)) {
        fs::set_permissions(dir.join(&f.path), Permissions::from_mode(0o755)).map_err(|e| refuse("not_written", format!("写入失败：{e}")))?;
    }
    check_references(&manifest, &files, &mut report);
    check_module(&manifest, &files, &dir, &mut report);
    check_programs(&manifest, &files, &dir, &mut report);
    if manifest.is_appearance_only() {
        check_appearance_only(&manifest, &files, &mut report);
    }
    describe_permissions(&manifest, &mut report);
    if manifest.ui.is_some() {
        hint_undeclared_hosts(&manifest, &files, &dir, &mut report);
    }
    Ok(Package { manifest, files, report, folder })
}

/// Which rule was broken, and how.
type Refusal = (&'static str, String);

fn unpack(packed: impl Read, into: &Path, room: Room<'_>) -> Result<Vec<Entry>, Refusal> {
    let bad = |e: String| ("bad_archive", e);
    let unreadable = |e: io::Error| bad(format!("无法解压：{e}"));
    let not_written = |e: io::Error| ("not_written", format!("写入失败：{e}"));
    let mut archive = Archive::new(GzDecoder::new(io::BufReader::with_capacity(BLOCK, packed)));
    let (mut out, mut names, mut buf) = (Vec::new(), BTreeSet::new(), vec![0; BLOCK]);
    fs::create_dir_all(into).map_err(not_written)?;
    for entry in archive.entries().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        let path = String::from_utf8(entry.path_bytes().into_owned()).map_err(|_| bad("文件名必须是 UTF-8".into()))?;
        let path = path.strip_prefix("./").unwrap_or(&path).to_owned();
        match entry.header().entry_type() {
            EntryType::Directory => continue,
            EntryType::Regular => {}
            // Written by macOS and GNU tar next to long names; carries no file.
            EntryType::XHeader | EntryType::XGlobalHeader => continue,
            _ => return Err(bad(format!("'{path}' 是链接或特殊文件，不允许放进应用包"))),
        }
        if !is_safe_rel_path(&path) {
            return Err(bad(format!("路径 '{path}' 无效")));
        }
        if !names.insert(path.clone()) {
            return Err(bad(format!("'{path}' 在包里出现了两次")));
        }
        if names.len() > MAX_FILES {
            return Err(bad(format!("文件超过 {MAX_FILES} 个")));
        }
        // Exactly so many follow, or the archive is broken.
        let size = entry.size();
        room(size).map_err(|why| ("no_room", why))?;
        let to = into.join(&path);
        let made = fs::create_dir_all(to.parent().unwrap_or(into)).and_then(|()| File::options().write(true).create_new(true).open(&to));
        let mut file = made.map_err(|e| match e.kind() {
            // One name is a file and the folder of another, or this system takes two names for the same.
            io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory => bad(format!("'{path}' 和包里的另一个文件冲突")),
            _ => not_written(e),
        })?;
        let mut start = Vec::new();
        loop {
            let n = match entry.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(bad(format!("无法解压 '{path}'：{e}"))),
            };
            start.extend(&buf[..n.min(START - start.len())]);
            file.write_all(&buf[..n]).map_err(not_written)?;
        }
        if is_program(&path, &start, size) {
            file.set_permissions(Permissions::from_mode(0o755)).map_err(not_written)?;
        }
        out.push(Entry { path, size, start });
    }
    Ok(out)
}

const BLOCK: usize = 128 * 1024;

/// What goes into a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Bytes(Vec<u8>),
    File(PathBuf),
}

impl Content {
    pub fn read(&self) -> io::Result<Vec<u8>> {
        match self {
            Self::Bytes(b) => Ok(b.clone()),
            Self::File(p) => fs::read(p),
        }
    }

    fn size(&self) -> io::Result<u64> {
        Ok(match self {
            Self::Bytes(b) => b.len() as u64,
            Self::File(p) => fs::metadata(p)?.len(),
        })
    }
}

/// The same input always gives the same bytes, so a signature can be checked by rebuilding.
pub fn pack_into<W: Write>(files: &[(String, Content)], out: W) -> io::Result<W> {
    let mut sorted = files.iter().map(|(p, c)| Ok((p, c, c.size()?))).collect::<io::Result<Vec<_>>>()?;
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let large = sorted.iter().map(|(.., n)| n).sum::<u64>() > LARGE;
    let mut tar = Builder::new(GzEncoder::new(out, if large { Compression::default() } else { Compression::best() }));
    for (path, content, size) in sorted {
        let mut h = Header::new_gnu();
        h.set_size(size);
        h.set_mode(0o644);
        h.set_mtime(0);
        h.set_cksum();
        match content {
            Content::Bytes(b) => tar.append_data(&mut h, path, b.as_slice())?,
            Content::File(p) => {
                let mut f = File::open(p)?.take(size);
                tar.append_data(&mut h, path, &mut f)?;
                if f.limit() > 0 {
                    return Err(io::Error::other(format!("{} 在打包时变短了", p.display())));
                }
            }
        }
    }
    let mut gz = tar.into_inner()?;
    gz.flush()?;
    gz.finish()
}

/// The same in memory, for small ones.
pub fn pack(files: &[(String, Vec<u8>)]) -> io::Result<Vec<u8>> {
    let all: Vec<_> = files.iter().map(|(p, b)| (p.clone(), Content::Bytes(b.clone()))).collect();
    pack_into(&all, Vec::new())
}

/// Where a developer writes what else is not for the car, one thing in a line, as for Git.
const IGNORE: &str = ".evpkgignore";

struct Ignore(Vec<Vec<String>>);

impl Ignore {
    fn read(dir: &Path) -> Result<Self, String> {
        let text = match fs::read_to_string(dir.join(IGNORE)) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("读取 {IGNORE} 失败：{e}")),
        };
        let mut all = Vec::new();
        for (i, line) in text.lines().map(str::trim).enumerate().filter(|(_, l)| !l.is_empty() && !l.starts_with('#')) {
            // It would be packed all the same, and nobody would notice.
            if line.contains("**") || line.contains(['?', '[', '\\']) || line.starts_with('!') {
                return Err(format!("{IGNORE} 第 {} 行“{line}”：只能写名字、路径和代替一段名字的 *", i + 1));
            }
            // Without a slash inside it is a name that may be anywhere.
            let path = line.trim_end_matches('/');
            let anywhere = (!path.contains('/')).then(String::new);
            all.push(anywhere.into_iter().chain(path.trim_start_matches('/').split('/').map(str::to_owned)).collect());
        }
        Ok(Self(all))
    }

    fn has(&self, path: &str) -> bool {
        let at: Vec<&str> = path.split('/').collect();
        self.0.iter().any(|rule| match rule.as_slice() {
            [first, name] if first.is_empty() => fits(name, at[at.len() - 1]),
            rule => rule.len() == at.len() && rule.iter().zip(&at).all(|(r, name)| fits(r, name)),
        })
    }
}

/// `*` stands for any number of letters.
fn fits(rule: &str, name: &str) -> bool {
    let Some((first, rest)) = rule.split_once('*') else { return rule == name };
    let Some(mut name) = name.strip_prefix(first) else { return false };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let last = parts.pop().unwrap_or_default();
    for p in parts {
        let Some(i) = name.find(p) else { return false };
        name = &name[i + p.len()..];
    }
    name.ends_with(last)
}

/// What of a project folder belongs into the package. Sources, tools and hidden files stay behind.
pub fn list_folder(dir: &Path) -> Result<Vec<(String, Content)>, String> {
    fn walk(dir: &Path, prefix: &str, ignore: &Ignore, out: &mut Vec<(String, Content)>) -> io::Result<()> {
        for e in fs::read_dir(dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let kind = e.file_type()?;
            let top = prefix.is_empty();
            let tool = matches!(name.as_str(), "node_modules" | "target" | "dist" | "tests" | "package.json" | "package-lock.json" | "tsconfig.json" | "README.md");
            if name.starts_with('.') || (top && tool) || name.ends_with(".evpkg") || name.ends_with(".sig.json") || ignore.has(&format!("{prefix}{name}")) {
                continue;
            }
            if kind.is_dir() {
                // The source of a plugin; only the compiled module belongs into the package.
                if !(top && (e.path().join("Cargo.toml").exists() || name == "src")) {
                    walk(&e.path(), &format!("{prefix}{name}/"), ignore, out)?;
                }
            } else if kind.is_file() {
                out.push((format!("{prefix}{name}"), Content::File(e.path())));
            }
            if out.len() > MAX_FILES {
                return Err(io::Error::other(format!("文件超过 {MAX_FILES} 个")));
            }
        }
        Ok(())
    }
    if !dir.join("evpkg.json").is_file() {
        return Err(format!("{} 里没有 evpkg.json", dir.display()));
    }
    let mut files = Vec::new();
    walk(dir, "", &Ignore::read(dir)?, &mut files).map_err(|e| format!("读取 {} 失败：{e}", dir.display()))?;
    Ok(files)
}

fn is_image(p: &str) -> bool {
    matches!(p.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref(), Some("png" | "jpg" | "jpeg" | "webp" | "svg"))
}

const MAX_APPEARANCE_ASSET_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RASTER_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CAR_MESH_BYTES: u64 = 15 * 1024 * 1024;
const MAX_CHIME_BYTES: u64 = 2 * 1024 * 1024;

fn is_allowed_appearance_file(m: &Manifest, f: &Entry) -> bool {
    if f.path == "evpkg.json" {
        return true;
    }
    if is_program(&f.path, &f.start, f.size) {
        return false;
    }
    if is_image(&f.path) {
        return true;
    }
    let Some(app) = &m.appearance else { return false };
    let ext = f.path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("ttf" | "otf" | "ttc") => app.font.is_some(),
        Some("wav") => app.sounds.is_some(),
        Some("glb" | "mesh") => app.car_model.is_some(),
        _ => false,
    }
}

fn check_appearance_only(m: &Manifest, files: &[Entry], report: &mut Report) {
    if files.iter().any(|f| !is_allowed_appearance_file(m, f)) {
        if m.appearance.is_none() {
            report.add(FindingLevel::Block, "theme_with_code", "", "主题包只能包含 evpkg.json 和图片");
        } else {
            report.add(
                FindingLevel::Block,
                "theme_with_code",
                "",
                "主题与外观包不允许包含任何脚本、网页或可执行代码，只能放已声明的静态图片、字体、WAV 音效或 3D 静态模型",
            );
        }
    }
}

fn check_appearance_assets(m: &Manifest, files: &[Entry], report: &mut Report) {
    let Some(app) = &m.appearance else { return };
    for (field, path) in app.paths() {
        let Some(f) = files.iter().find(|f| f.path == path) else {
            report.add(FindingLevel::Block, "missing_file", path, format!("{field} 指向的文件 {path} 不在包里"));
            continue;
        };
        if f.size > MAX_APPEARANCE_ASSET_BYTES {
            report.add(FindingLevel::Block, "asset_too_large", path, format!("{field} 超过 32 MB 上限"));
            continue;
        }
        let lower = path.to_ascii_lowercase();
        let is_raster_magic = f.start.starts_with(b"\x89PNG\r\n\x1a\n")
            || f.start.starts_with(&[0xFF, 0xD8, 0xFF])
            || (f.start.len() >= 12 && &f.start[..4] == b"RIFF" && &f.start[8..12] == b"WEBP");
        if field.ends_with("wrap_png") || field.ends_with("plate_png") {
            let cap = if field.ends_with("plate_png") { 2 * 1024 * 1024 } else { MAX_RASTER_IMAGE_BYTES };
            if f.size > cap {
                report.add(FindingLevel::Block, "asset_too_large", path, format!("{field} 超过 {} MB 上限", cap >> 20));
            } else if !f.start.starts_with(b"\x89PNG\r\n\x1a\n") {
                report.add(FindingLevel::Block, "bad_png", path, format!("{field} 不是合法的 PNG 图片"));
            }
        } else if field == "appearance.wallpaper" || field.ends_with("preview_image") {
            if f.size > MAX_RASTER_IMAGE_BYTES {
                report.add(FindingLevel::Block, "asset_too_large", path, format!("{field} 超过 8 MB 上限"));
            } else if !is_raster_magic {
                report.add(FindingLevel::Block, "bad_image", path, format!("{field} 不是合法的 PNG、JPEG 或 WebP 图片"));
            }
        } else if (lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc"))
            && !(f.start.starts_with(&[0x00, 0x01, 0x00, 0x00])
                || f.start.starts_with(b"OTTO")
                || f.start.starts_with(b"ttcf")
                || f.start.starts_with(b"true"))
        {
            report.add(FindingLevel::Block, "bad_font", path, format!("{field} 不是有效的 OpenType/TrueType 字体文件"));
        } else if lower.ends_with(".wav") {
            if f.size > MAX_CHIME_BYTES {
                report.add(FindingLevel::Block, "chime_too_large", path, "锁车音 lock_chime 不能超过 2 MB");
            } else if f.start.len() < 12 || &f.start[..4] != b"RIFF" || &f.start[8..12] != b"WAVE" {
                report.add(FindingLevel::Block, "bad_wav", path, "锁车音 lock_chime 不是合法的 RIFF WAVE 音频文件");
            }
        } else if lower.ends_with(".glb") || lower.ends_with(".mesh") {
            if f.size > MAX_CAR_MESH_BYTES {
                report.add(FindingLevel::Block, "mesh_too_large", path, "3D 车模文件不能超过 15 MB");
            } else if lower.ends_with(".glb") && !f.start.starts_with(b"glTF") {
                report.add(FindingLevel::Block, "bad_glb", path, "3D 车模 .glb 文件头无效（缺少 glTF 魔数）");
            } else if lower.ends_with(".mesh") && !(f.start.starts_with(b"RSRC") || f.start.starts_with(b"RSCC")) {
                report.add(FindingLevel::Block, "bad_mesh", path, "3D 车模 .mesh 文件头无效（缺少 Godot RSRC/RSCC 魔数）");
            }
        }
    }
}

fn check_references(m: &Manifest, files: &[Entry], report: &mut Report) {
    let find = |p: &str| files.iter().find(|f| f.path == p);
    let mut need = |field: &str, path: String| {
        if find(&path).is_none() {
            report.add(FindingLevel::Block, "missing_file", &path, format!("{field} 指向的文件 {path} 不在包里"));
        }
    };
    // A program that answers the page may just as well make it.
    if let Some(ui) = m.ui.as_ref().filter(|_| m.native.as_ref().is_none_or(|n| n.port.is_none())) {
        need("ui.entry", format!("http/{}", ui.entry));
    }
    if let Some(p) = &m.plugin {
        need("plugin.module", p.module.clone());
    }
    if let Some(n) = &m.native {
        need("native.service", n.service.clone());
    }
    if let Some(c) = &m.cleanup {
        need("cleanup", c.clone());
    }
    if let Some(x) = &m.module {
        for (field, p) in [
            ("module.prepare", &x.prepare),
            ("module.start", &x.start),
            ("module.pre_stop", &x.pre_stop),
            ("module.stop", &x.stop),
            ("module.car_table", &x.car_table),
        ] {
            if let Some(p) = p {
                need(field, p.clone());
            }
        }
    }
    if let Some(i) = &m.icon {
        need("icon", i.clone());
    }
    for s in &m.store.screenshots {
        need("store.screenshots", s.clone());
    }
    check_appearance_assets(m, files, report);
    if let Some(p) = &m.plugin
        && let Some(wasm) = find(&p.module)
    {
        if !wasm.start.starts_with(b"\0asm") {
            report.add(FindingLevel::Block, "bad_plugin", &p.module, "plugin.module 不是 WASM 文件");
        } else if wasm.size > MAX_PLUGIN_BYTES {
            report.add(FindingLevel::Block, "bad_plugin", &p.module, format!("插件超过 {} MB，它运行时要整个放进内存", MAX_PLUGIN_BYTES >> 20));
        }
    }
    for f in files.iter().filter(|f| is_probably_private(&f.path)) {
        report.add(FindingLevel::Hint, "private_file", &f.path, "这个文件看起来不是给别人看的，发布后任何人都能读到。用不到就从包里去掉");
    }
}

/// Said to the owner as it is: what the car will find in place of its own files.
fn check_module(m: &Manifest, files: &[Entry], at: &Path, report: &mut Report) {
    let Some(x) = &m.module else { return };
    if let Some(f) = x.car_table.as_ref().and_then(|p| files.iter().find(|f| f.path == *p)) {
        match CarTable::read(&at.join(&f.path)) {
            Ok(t) => {
                let cars = t.firmware().take(NAMED).collect::<Vec<_>>().join("、");
                report.add(FindingLevel::Notice, "changes_system", &f.path, format!("会换掉车辆对照表，用于车机系统 {cars}。EvuiOS 靠它读车况、控制车身，写错会让车机界面重启"));
            }
            Err(e) => report.add(FindingLevel::Block, "bad_car_table", &f.path, format!("车辆对照表不能用：{e}")),
        }
    }
    if let Some(dir) = &x.files {
        let inside: Vec<&str> = files.iter().filter_map(|f| f.path.strip_prefix(dir)?.strip_prefix('/')).collect();
        if inside.is_empty() {
            return report.add(FindingLevel::Block, "missing_file", dir, format!("module.files 指向的文件夹 {dir} 里没有文件"));
        }
        if let Some(p) = inside.iter().find(|p| !p.contains('/')) {
            report.add(FindingLevel::Block, "module_layout", &format!("{dir}/{p}"), format!("module.files 里的结构要和车机的根目录一样，例如 {dir}/usr/share/…。{p} 直接放在了最外层，根目录里不能增加文件"));
        }
        let named: Vec<String> = inside.iter().take(NAMED).map(|p| format!("/{p}")).collect();
        let more = if inside.len() > NAMED { format!(" 等 {} 个", inside.len()) } else { String::new() };
        report.add(FindingLevel::Notice, "changes_system", dir, format!("会替换或增加车机系统里的文件：{}{more}。停用后恢复原样", named.join("、")));
        // A module with a table is only put on in the cars that are in it.
        if x.firmware.is_empty() && x.prepare.is_none() && x.car_table.is_none() {
            report.add(FindingLevel::Hint, "any_firmware", "evpkg.json", "没有写 module.firmware，任何系统版本的车机上都会启用。车机升级后原来的文件可能已经变了：写明适用的版本，或者用 module.prepare 在车上现有的文件上修改");
        }
    }
    let programs: Vec<&str> = x.programs().map(String::as_str).collect();
    if !programs.is_empty() {
        report.add(FindingLevel::Notice, "changes_system", "", format!("启用和停用对系统的修改时，会以最高权限运行它自带的 {}", programs.join("、")));
    }
}

fn is_probably_private(p: &str) -> bool {
    let name = p.rsplit('/').next().unwrap_or(p);
    p.split('/').any(|s| s == "node_modules" || s == ".git") || name.starts_with(".env") || name.ends_with(".key") || name.ends_with(".pem")
}

/// Nothing here is forbidden: the owner should know, and the store may want to ask what it is for.
const TOUCHES_SYSTEM: &[(&str, &str)] = &[
    ("/var/etc/saccess", "特斯拉账号凭证"),
    ("/sys/kernel/security/", "内核安全设置"),
    ("authorized_keys", "SSH 登录密钥"),
    ("/etc/shadow", "系统密码"),
    ("remount,rw", "重新挂载系统分区"),
    ("/dev/nvme", "底层磁盘"),
    ("DAS_steeringControl", "转向控制"),
    ("ESP_brakeTorque", "制动控制"),
];

/// No script is longer than this.
const MAX_SCRIPT: u64 = 1024 * 1024;

/// These may be run, so they are where that is possible, and that is in memory. Most of them say
/// themselves what they are, also those for Windows. Scripts that do not are found by where they are,
/// but not whatever else is there.
fn is_program(path: &str, start: &[u8], size: u64) -> bool {
    let script = || size <= MAX_SCRIPT && !start.contains(&0) && ["bin/", "scripts/", "service/"].iter().any(|d| path.starts_with(d));
    [b"\x7fELF".as_slice(), b"#!", b"MZ"].iter().any(|m| start.starts_with(m)) || script()
}

/// What EvuiOS itself starts.
fn started(m: &Manifest) -> impl Iterator<Item = &String> {
    let service = m.native.iter().map(|n| &n.service);
    service.chain(&m.cleanup).chain(m.module.iter().flat_map(|x| x.programs()))
}

fn check_programs(m: &Manifest, files: &[Entry], dir: &Path, report: &mut Report) {
    for f in files.iter().filter(|f| is_program(&f.path, &f.start, f.size)) {
        let (p, b) = (&f.path, &f.start);
        if b.starts_with(b"\x7fELF") && (f.size < 64 || b[4] != 2 || u16::from_le_bytes([b[18], b[19]]) != 62) {
            // The rest is up to whoever starts it.
            let level = if started(m).any(|s| s == p) { FindingLevel::Block } else { FindingLevel::Hint };
            report.add(level, "wrong_arch", p, "程序不是为车机（64 位 x86）编译的");
        }
        // Without root there is no getting at any of these.
        if m.declares(Cap::Root) {
            for (needle, what) in mentioned(&dir.join(p), TOUCHES_SYSTEM).unwrap_or_default() {
                report.add(FindingLevel::Notice, "touches_system", p, format!("程序里提到了{what}（{needle}）"));
            }
        }
    }
}

type Word = (&'static str, &'static str);

/// Which of these words are in a file, however long it is.
fn mentioned(path: &Path, words: &'static [Word]) -> io::Result<Vec<&'static Word>> {
    let mut file = File::open(path)?;
    let longest = words.iter().map(|(w, _)| w.len()).max().unwrap_or(1);
    let (mut buf, mut have) = (vec![0; BLOCK + longest], 0);
    let mut found = BTreeSet::new();
    loop {
        let n = file.read(&mut buf[have..])?;
        if n == 0 {
            return Ok(found.into_iter().map(|i| &words[i]).collect());
        }
        have += n;
        found.extend((0..words.len()).filter(|i| memchr::memmem::find(&buf[..have], words[*i].0.as_bytes()).is_some()));
        // The end of this piece may be the beginning of a word.
        let rest = have.min(longest - 1);
        buf.copy_within(have - rest..have, 0);
        have = rest;
    }
}

fn describe_permissions(m: &Manifest, report: &mut Report) {
    for cap in m.caps().into_iter().filter(|c| c.level() != Level::Normal) {
        report.add(FindingLevel::Notice, "permission", "", format!("{}：{}", cap.title_zh(), cap.description_zh()));
    }
    if let Some(said) = m.may_leave_zh(&m.caps()) {
        report.add(FindingLevel::Notice, "data_may_leave", "", said);
    }
}

/// The browser blocks these requests anyway; telling the developer early saves a search.
fn hint_undeclared_hosts(m: &Manifest, files: &[Entry], dir: &Path, report: &mut Report) {
    let mut seen = BTreeSet::new();
    let is_text = |p: &str| [".js", ".html", ".css"].iter().any(|e| p.ends_with(e));
    for Entry { path, .. } in files.iter().filter(|f| is_text(&f.path) && f.size <= MAX_TEXT_BYTES) {
        let Ok(body) = fs::read(dir.join(path)) else { continue };
        for host in url_hosts(&String::from_utf8_lossy(&body)) {
            let known = host.ends_with("w3.org") || !evpkg_spec::is_public_dns_name(&host) || m.names(&host);
            if !known && seen.len() < 20 && seen.insert(host.clone()) {
                report.add(FindingLevel::Hint, "undeclared_host", path, format!("代码里有 {host}，但 network.domains 没有写，运行时会被阻止"));
            }
        }
    }
}

fn url_hosts(text: &str) -> BTreeSet<String> {
    let mut hosts = BTreeSet::new();
    for scheme in ["https://", "http://", "wss://"] {
        for rest in text.split(scheme).skip(1) {
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-')).unwrap_or(rest.len());
            hosts.insert(rest[..end].trim_matches('.').to_ascii_lowercase());
        }
    }
    hosts
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn manifest() -> Value {
        json!({"schema": "evuios-evpkg/v2", "app_id": "community.demo", "version": "1.0.0", "name": "演示",
            "platform": {"api": 1}, "ui": {"driving": "park_only"}})
    }

    fn build(m: &Value, extra: &[(&str, &[u8])]) -> Vec<u8> {
        let mut files = vec![("evpkg.json".to_owned(), m.to_string().into_bytes())];
        files.extend(extra.iter().map(|(p, b)| ((*p).to_owned(), b.to_vec())));
        pack(&files).unwrap()
    }

    fn inspect(packed: &[u8], trust: Trust) -> Result<Package, Box<Report>> {
        super::inspect(packed, &std::env::temp_dir().join("evuios-scanner"), trust, &mut |_| Ok(()))
    }

    fn rules(packed: &[u8], trust: Trust) -> Vec<(String, FindingLevel)> {
        match inspect(packed, trust) {
            Ok(p) => p.report.findings.into_iter().map(|f| (f.rule, f.level)).collect(),
            Err(r) => r.findings.into_iter().map(|f| (f.rule, f.level)).collect(),
        }
    }

    const HTML: (&str, &[u8]) = ("http/index.html", b"<h1>hi</h1>");

    #[test]
    fn an_ordinary_package_passes_and_packing_is_reproducible() {
        let a = build(&manifest(), &[HTML, ("http/a.js", b"1")]);
        assert_eq!(a, build(&manifest(), &[("http/a.js", b"1"), HTML]));
        let p = inspect(&a, Trust::default()).unwrap();
        assert!(!p.report.blocked() && p.report.findings.is_empty());
        assert_eq!((p.read("http/index.html", 100).as_deref(), p.read("http/index.html", 3), p.read("http/b.js", 100)), (Some(HTML.1), None, None));
        assert_eq!((p.report.files, p.report.bytes), (3, manifest().to_string().len() as u64 + 12));
        // Nothing is left of what nobody has taken.
        let dir = p.dir();
        assert!(dir.join("http/index.html").exists());
        drop(p);
        assert!(!dir.exists() && !dir.parent().unwrap().exists());
    }

    #[test]
    fn a_package_is_as_large_as_there_is_room_for() {
        let big: Vec<u8> = (0..3u32 << 20).map(|i| (i % 251) as u8).collect();
        let packed = build(&manifest(), &[HTML, ("http/map.bin", &big), ("bin/run", b"#!/bin/sh\n")]);
        let beside = std::env::temp_dir().join(format!("evuios-scanner-room-{}", std::process::id()));
        let mut asked = Vec::new();
        let p = super::inspect(packed.as_slice(), &beside, Trust::default(), &mut |n| {
            asked.push(n);
            Ok(())
        });
        let p = p.unwrap();
        assert_eq!(asked, [10, manifest().to_string().len() as u64, HTML.1.len() as u64, big.len() as u64]);
        assert!(!p.report.blocked() && fs::read(p.dir().join("http/map.bin")).unwrap() == big);
        let r = super::inspect(packed.as_slice(), &beside, Trust::default(), &mut |n| if n < 1000 { Ok(()) } else { Err("放不下".into()) }).unwrap_err();
        assert_eq!((r.findings[0].rule.as_str(), r.first_reason()), ("no_room", "放不下"));
        drop(p);
        assert_eq!(fs::read_dir(&beside).unwrap().count(), 0);
        fs::remove_dir(beside).unwrap();
    }

    #[test]
    fn what_can_be_run_is_told_from_what_lies_beside_it() {
        let mut m = manifest();
        m["native"] = json!({"service": "start"});
        let long = vec![b'a'; MAX_SCRIPT as usize + 1];
        let files: [(&str, &[u8], bool); 9] = [
            ("start", b"echo started by EvuiOS", true),
            ("lib/a.so", b"\x7fELF", true),
            ("lib/b.dll", b"MZ\x90\0", true),
            ("tools/c", b"#!/bin/sh\n", true),
            ("bin/d", b"echo it does not say what it is", true),
            ("tools/e", b"echo nor does this", false),
            ("bin/f.png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", false),
            ("bin/g.txt", &long, false),
            ("http/index.html", HTML.1, false),
        ];
        let p = inspect(&build(&m, &files.map(|(path, content, _)| (path, content))), Trust::default()).unwrap();
        assert!(!p.report.blocked(), "{:?}", p.report);
        let may_run = files.map(|(path, ..)| (path, fs::metadata(p.dir().join(path)).unwrap().permissions().mode() & 0o777 == 0o755));
        assert_eq!(may_run, files.map(|(path, _, may)| (path, may)));
    }

    #[test]
    fn a_folder_becomes_the_same_package_as_its_files() {
        let dir = std::env::temp_dir().join(format!("evuios-scanner-pack-{}", std::process::id()));
        for (p, b) in [("evpkg.json", "{}"), ("http/index.html", "hi"), ("http/dist/a.js", "1"), ("README.md", "x"), (".git/x", "x"), ("plugin/Cargo.toml", ""), ("dist/old.evpkg", "x")] {
            fs::create_dir_all(dir.join(p).parent().unwrap()).unwrap();
            fs::write(dir.join(p), b).unwrap();
        }
        let files = list_folder(&dir).unwrap();
        let want = [("http/index.html", b"hi".as_slice()), ("evpkg.json", b"{}"), ("http/dist/a.js", b"1")].map(|(p, b)| (p.to_owned(), b.to_vec()));
        assert_eq!(pack_into(&files, Vec::new()).unwrap(), pack(&want).unwrap());
        fs::remove_dir_all(&dir).unwrap();
        assert!(pack_into(&files, Vec::new()).is_err() && list_folder(&dir).is_err());
    }

    #[test]
    fn the_developer_can_name_what_else_stays_behind() {
        let dir = std::env::temp_dir().join(format!("evuios-scanner-ignore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let there = ["evpkg.json", "art/a.bin", "http/art/b.bin", "http/index.html", "http/draft-1.html", "http/sub/draft-1.html", "http/logo.psd", "notes.txt", "http/notes.txt", "go/main.go", "http/go/x.js"];
        for p in there {
            fs::create_dir_all(dir.join(p).parent().unwrap()).unwrap();
            fs::write(dir.join(p), p).unwrap();
        }
        let packed = || list_folder(&dir).map(|all| all.into_iter().map(|(p, _)| p).collect::<std::collections::BTreeSet<_>>());
        assert_eq!(packed().unwrap().len(), there.len());
        fs::write(dir.join(IGNORE), "# 素材\r\n art/ \n\n*.psd\n/http/draft*.html\n/notes.txt\n/go\n").unwrap();
        assert_eq!(packed().unwrap().into_iter().collect::<Vec<_>>(), ["evpkg.json", "http/go/x.js", "http/index.html", "http/notes.txt", "http/sub/draft-1.html"]);
        for bad in ["!a", "a/**/b", "a?", "[ab]"] {
            fs::write(dir.join(IGNORE), format!("a\n{bad}\n")).unwrap();
            assert!(packed().is_err_and(|e| e.contains("第 2 行")), "{bad}");
        }
        fs::remove_dir_all(&dir).unwrap();
        for (rule, name, does) in [("*", "a", true), ("a*b*c", "abc", true), ("a*b*c", "a-b-bc", true), ("a*b*c", "acb", false), ("a*a", "a", false), ("*.x", ".x", true), ("a", "ab", false), ("a**", "ab", true)] {
            assert_eq!(fits(rule, name), does, "{rule} {name}");
        }
    }

    #[test]
    fn hostile_archives_are_refused() {
        let raw = |path: &str, kind: EntryType, link: Option<&str>| {
            let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
            let mut h = Header::new_gnu();
            h.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
            h.set_entry_type(kind);
            h.set_size(0);
            if let Some(l) = link {
                h.set_link_name(l).unwrap();
            }
            h.set_cksum();
            tar.append(&h, &b""[..]).unwrap();
            tar.into_inner().unwrap().finish().unwrap()
        };
        for bad in [
            raw("../evil", EntryType::Regular, None),
            raw("/etc/passwd", EntryType::Regular, None),
            raw("http/x", EntryType::Symlink, Some("/etc/shadow")),
            raw("http/x", EntryType::Link, Some("evpkg.json")),
            raw("http/x", EntryType::Char, None),
            build(&manifest(), &[HTML, HTML]),
            build(&manifest(), &[HTML, ("http/index.html/x", b"")]),
            b"not a gzip".to_vec(),
            // Half of one.
            build(&manifest(), &[HTML])[..150].to_vec(),
        ] {
            assert_eq!(rules(&bad, Trust::default()), [("bad_archive".to_owned(), FindingLevel::Block)]);
        }
    }

    #[test]
    fn words_are_found_wherever_they_are_in_a_file() {
        let file = std::env::temp_dir().join(format!("evuios-scanner-words-{}", std::process::id()));
        let word = TOUCHES_SYSTEM[0].0;
        for at in [0, 5, BLOCK - 3, BLOCK, BLOCK + 9, 2 * BLOCK + 7] {
            let mut b = vec![b'/'; 2 * BLOCK + 100];
            b[at..at + word.len()].copy_from_slice(word.as_bytes());
            fs::write(&file, &b).unwrap();
            assert_eq!(mentioned(&file, TOUCHES_SYSTEM).unwrap(), [&TOUCHES_SYSTEM[0]], "{at}");
        }
        fs::write(&file, "nothing").unwrap();
        assert!(mentioned(&file, TOUCHES_SYSTEM).unwrap().is_empty());
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_program_is_nothing_special_until_it_wants_to_be_root() {
        let any = Trust::default();
        let mut m = manifest();
        m["native"] = json!({"service": "bin/run", "port": 8080});
        m["cleanup"] = json!("bin/undo");
        let sh = |rest: &str| format!("#!/bin/sh\n{rest}").into_bytes();
        // The page may be made by the program, and then there is none in the package.
        assert_eq!(rules(&build(&m, &[("bin/run", &sh("cat /etc/shadow")), ("bin/undo", &sh(""))]), any), []);
        assert_eq!(rules(&build(&m, &[("bin/run", &sh(""))]), any), [("missing_file".to_owned(), FindingLevel::Block)]);
        m["cleanup"] = json!(null);
        m["native"] = json!({"service": "bin/run", "root": true});
        m["permissions"] = json!({"required": [{"cap": "root", "reason": "开热点"}]});
        // What it is after is said, not judged.
        let curious = build(&m, &[HTML, ("bin/run", &sh("cat /var/etc/saccess"))]);
        assert_eq!(rules(&curious, any), [("touches_system".to_owned(), FindingLevel::Notice), ("permission".to_owned(), FindingLevel::Notice)]);
        let arm = [b"\x7fELF\x02".as_slice(), &[0; 80]].concat();
        let wrong = |level| ("wrong_arch".to_owned(), level);
        assert!(rules(&build(&m, &[HTML, ("bin/run", &arm)]), any).contains(&wrong(FindingLevel::Block)));
        assert!(rules(&build(&m, &[HTML, ("bin/run", &sh("")), ("bin/other", &arm)]), any).contains(&wrong(FindingLevel::Hint)));
    }

    #[test]
    fn what_a_module_changes_is_said_before_it_is_installed() {
        let mut m = manifest();
        m["permissions"] = json!({"required": [{"cap": "root", "reason": "换图标"}]});
        m["module"] = json!({"files": "module/files", "start": "module/start"});
        let found = |m: &Value, extra: &[(&str, &[u8])]| inspect(&build(m, &[&[HTML], extra].concat()), Trust::default()).unwrap().report;
        let said = |r: &Report, rule: &str| r.findings.iter().filter(|f| f.rule == rule).map(|f| f.message.clone()).collect::<Vec<_>>();
        let start = ("module/start", b"#!/bin/sh\n".as_slice());

        let r = found(&m, &[start, ("module/files/usr/share/a", b"1"), ("module/files/etc/b", b"2")]);
        assert!(!r.blocked(), "{:?}", r.findings);
        assert_eq!(said(&r, "changes_system"), ["会替换或增加车机系统里的文件：/etc/b、/usr/share/a。停用后恢复原样", "启用和停用对系统的修改时，会以最高权限运行它自带的 module/start"]);
        assert_eq!(said(&r, "any_firmware").len(), 1);
        m["module"]["firmware"] = json!(["2026.26"]);
        let many: Vec<String> = (0..7).map(|i| format!("module/files/usr/{i}")).collect();
        let many: Vec<(&str, &[u8])> = many.iter().map(|p| (p.as_str(), b"".as_slice())).chain([start]).collect();
        let r = found(&m, &many);
        assert!(said(&r, "changes_system")[0].contains("/usr/4 等 7 个") && said(&r, "any_firmware").is_empty());

        // What cannot work is found before it is in the car.
        assert!(said(&found(&m, &[start]), "missing_file")[0].contains("module/files"));
        assert!(said(&found(&m, &[("module/files/usr/a", b"")]), "missing_file")[0].contains("module.start"));
        let r = found(&m, &[start, ("module/files/a.png", b"")]);
        assert!(r.blocked() && said(&r, "module_layout")[0].contains("a.png"));
        let arm = [b"\x7fELF\x02".as_slice(), &[0; 80]].concat();
        assert!(found(&m, &[("module/start", &arm), ("module/files/usr/a", b"")]).blocked());
    }

    /// Mistakes in it would hit the car's own screen, so it is looked at before it gets there.
    #[test]
    fn a_car_table_has_to_be_sound() {
        let mut m = manifest();
        m["permissions"] = json!({"required": [{"cap": "root", "reason": "适配新系统"}]});
        m["module"] = json!({"car_table": "m/cars.json"});
        // Whoever makes one begins with ours.
        let ours = include_str!("../../../qtcar-bridge/car_table.json");
        let found = |files: &[(&str, &[u8])]| inspect(&build(&m, &[&[HTML], files].concat()), Trust::default()).unwrap().report;
        let said = |text: &str| {
            let r = found(&[("m/cars.json", text.as_bytes())]);
            let about = r.findings.iter().find(|f| f.file == "m/cars.json").map(|f| f.message.clone());
            (r.blocked(), about.unwrap_or_default())
        };
        assert_eq!(said(ours), (false, "会换掉车辆对照表，用于车机系统 2026.26.200.11。EvuiOS 靠它读车况、控制车身，写错会让车机界面重启".into()));
        for (bad, why) in [
            (ours.replace("\"gear\"", "\"gears\""), "缺少 reads.gear"),
            (ours.replace("2408", "2409"), "view_size"),
            (ours.replace("GUI_frontTrunkRequest", "system"), "acts.open_frunk"),
            ("[]".into(), "不能用"),
            (format!("{ours}{}", " ".repeat(1 << 20)), "太长"),
        ] {
            let (blocked, message) = said(&bad);
            assert!(blocked && message.contains(why), "{message}");
        }
        assert!(found(&[]).findings.iter().any(|f| f.rule == "missing_file" && f.message.contains("module.car_table")));
    }

    #[test]
    fn missing_and_private_files_and_leaking_combinations_are_named() {
        let mut m = manifest();
        m["icon"] = json!("icon.png");
        m["permissions"] = json!({"required": [{"cap": "network", "reason": "x"}, {"cap": "camera.live", "reason": "x"}]});
        m["network"] = json!({"domains": ["api.example.com"]});
        let pkg = build(&m, &[HTML, ("http/node_modules/a/x.js", b""), ("http/a.js", b"fetch('https://other.example.org/x')")]);
        let p = inspect(&pkg, Trust::default()).unwrap();
        let has = |rule: &str, text: &str| p.report.findings.iter().any(|f| f.rule == rule && f.message.contains(text));
        assert!(has("missing_file", "icon.png") && p.report.blocked());
        assert!(has("private_file", "任何人都能读到"));
        assert!(has("data_may_leave", "实时摄像头可能被发送到：api.example.com"));
        assert!(has("undeclared_host", "other.example.org"));
    }

    #[test]
    fn a_file_that_looks_private_is_the_business_of_the_developer() {
        let pkg = build(&manifest(), &[HTML, ("http/ca.pem", b"x"), ("http/node_modules/a.js", b"")]);
        assert_eq!(rules(&pkg, Trust::default()), [("private_file".to_owned(), FindingLevel::Hint), ("private_file".to_owned(), FindingLevel::Hint)]);
    }

    #[test]
    fn where_data_may_go_is_said_in_words() {
        let told = |caps: &[&str], domains: &[&str]| {
            let mut m = manifest();
            m["permissions"] = json!({"required": caps.iter().map(|c| json!({"cap": c, "reason": "x"})).collect::<Vec<_>>()});
            m["network"] = json!({"domains": domains});
            let p = inspect(&build(&m, &[HTML, ("http/a.js", b"fetch('https://other.example.org/x')")]), Trust::default()).unwrap();
            assert!(!p.report.blocked(), "{:?}", p.report.findings);
            let said = |rule: &str| p.report.findings.iter().find(|f| f.rule == rule).map(|f| f.message.clone()).unwrap_or_default();
            (said("data_may_leave"), said("undeclared_host"))
        };
        assert_eq!(told(&["camera.live", "network"], &["*"]), ("实时摄像头可能被发送到：任何网站".into(), String::new()));
        assert_eq!(told(&["camera.live", "network.local"], &[]).0, "实时摄像头可能被发送到：局域网里的设备");
        assert_eq!(told(&["network", "network.local"], &["a.example.com"]).0, "局域网里的内容可能被发送到：a.example.com、局域网里的设备");
        // From there to there: nothing to say.
        assert_eq!(told(&["network.local"], &[]).0, "");
    }

    #[test]
    fn themes_cannot_carry_code_and_official_names_need_the_official_key() {
        let mut t = manifest();
        t.as_object_mut().unwrap().remove("ui");
        t["theme"] = serde_json::to_value(evpkg_spec::ThemeTokens::default()).unwrap();
        assert!(rules(&build(&t, &[("preview.png", b"x")]), Trust::default()).is_empty());
        assert!(rules(&build(&t, &[("http/x.js", b"x")]), Trust::default()).iter().any(|r| r.0 == "theme_with_code"));
        let mut m = manifest();
        m["app_id"] = json!("evui.fake");
        assert!(rules(&build(&m, &[HTML]), Trust::default()).iter().any(|r| r.0 == "bad_manifest"));
        assert!(rules(&build(&m, &[HTML]), Trust { official: true }).is_empty());
    }

    #[test]
    fn declarative_appearance_suites_allow_verified_static_assets_and_block_hidden_code() {
        let mut s = manifest();
        s.as_object_mut().unwrap().remove("ui");
        s["appearance"] = json!({
            "wallpaper": "assets/wp.png",
            "car_wrap": { "wrap_png": "assets/wrap.png" },
            "car_model": { "kind": "glb_stage", "mesh_file": "assets/car.glb", "triangle_count": 12000 },
            "font": { "ui_font": "assets/ui.otf" },
            "sounds": { "lock_chime": "assets/chime.wav" }
        });
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0 \0\0\0 \x08\x02\0\0\0\0\0\0\0";
        let otf = [b"OTTO".as_slice(), &[0u8; 64]].concat();
        let wav = [b"RIFF\x24\0\0\0WAVEfmt ".as_slice(), &[0u8; 32]].concat();
        let glb = [b"glTF\x02\0\0\0\x20\0\0\0".as_slice(), &[0u8; 20]].concat();
        let valid_files: &[(&str, &[u8])] = &[
            ("assets/wp.png", png),
            ("assets/wrap.png", png),
            ("assets/car.glb", &glb),
            ("assets/ui.otf", &otf),
            ("assets/chime.wav", &wav),
        ];
        let rep = inspect(&build(&s, valid_files), Trust::default()).unwrap().report;
        assert!(!rep.blocked(), "{:?}", rep.findings);

        // Corrupt font magic (shell script masquerading as .otf) is blocked.
        let bad_font: &[(&str, &[u8])] = &[
            ("assets/wp.png", png),
            ("assets/wrap.png", png),
            ("assets/car.glb", &glb),
            ("assets/ui.otf", b"#!/bin/sh\necho pwn"),
            ("assets/chime.wav", &wav),
        ];
        assert!(inspect(&build(&s, bad_font), Trust::default()).unwrap().report.blocked());

        // Undeclared script inside an appearance package is blocked.
        let mut with_script = valid_files.to_vec();
        with_script.push(("assets/sneaky.sh", b"#!/bin/sh\nid"));
        assert!(
            rules(&build(&s, &with_script), Trust::default())
                .iter()
                .any(|(r, lvl)| r == "theme_with_code" && *lvl == FindingLevel::Block)
        );
    }
}
