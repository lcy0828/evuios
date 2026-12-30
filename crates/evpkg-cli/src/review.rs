//! What somebody who decides about a package for a store wants to see before they do: whose it is,
//! what it can do, what is different from the version before, and where to look more closely.
//!
//! It says what is there. What to make of it is up to them: no list of findings proves that an app
//! means well.

use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use evpkg_spec::net::{ANY_WEBSITE, host_matches_rules};
use evpkg_spec::{Cap, CarTable, KeyTransfer, Level, Manifest, SignedEnvelope, sha256_read, verify_digest_ed25519};
use evuios_api::rules::{OnPaper, describe};
use evuios_scanner::{Package, Trust, inspect};
use memchr::memmem;
use serde_json::{Value, json};

use crate::pack::{sidecar, size};
use crate::{Args, Res, read};

/// The package comes from a stranger, and this is somebody's own computer.
const MAX_UNPACKED: u64 = 8 << 30;
/// Files above this are named, but nobody looks into them.
const MAX_LOOK: u64 = 256 << 20;
const MAX_TEXT: u64 = 8 << 20;
/// Of one kind. All of them are in `--json`.
const SHOWN: usize = 12;
/// Nobody writes a line like this by hand.
const LONG_LINE: usize = 20_000;

struct Opened {
    file: PathBuf,
    sha256: String,
    bytes: u64,
    /// The key it is signed with.
    publisher: Option<String>,
    package: Package,
}

fn open(file: &Path) -> Res<Opened> {
    let at = |e: String| format!("{}：{e}", file.display());
    let read_it = || File::open(file).map_err(|e| at(e.to_string()));
    let (digest, bytes) = sha256_read(read_it()?).map_err(|e| at(e.to_string()))?;
    let publisher = if sidecar(file).exists() {
        let sig: SignedEnvelope = serde_json::from_slice(&read(&sidecar(file))?).map_err(|e| at(format!("签名文件不能用：{e}")))?;
        verify_digest_ed25519(&digest, &sig, None).map_err(|_| at("签名和内容对不上。包在签名以后被改过，或者签名不是这个包的".into()))?;
        Some(sig.publisher_pubkey_hex.to_ascii_lowercase())
    } else {
        None
    };
    let mut left = MAX_UNPACKED;
    let room = &mut |n: u64| left.checked_sub(n).map(|l| left = l).ok_or_else(|| format!("解开后超过 {} GB，没有继续", MAX_UNPACKED >> 30));
    let package = inspect(read_it()?, &std::env::temp_dir(), Trust { official: true }, room).map_err(|r| at(format!("车机不会安装它：{}", r.first_reason())))?;
    if package.report.blocked() {
        return Err(at(format!("车机不会安装它：{}", package.report.first_reason())));
    }
    Ok(Opened { file: file.into(), sha256: hex::encode(digest), bytes, publisher, package })
}

/// The version before `new`: `from` is it, or a folder that has it.
fn before(from: &Path, new: &Opened) -> Res<Option<Opened>> {
    let m = &new.package.manifest;
    if !from.is_dir() {
        let old = open(from)?;
        return if old.package.manifest.app_id == m.app_id { Ok(Some(old)) } else { Err(format!("{} 是另一个应用：{}", from.display(), old.package.manifest.app_id)) };
    }
    let mut best: Option<Opened> = None;
    for e in std::fs::read_dir(from).map_err(|e| format!("{}：{e}", from.display()))?.flatten() {
        // `evpkg pack` names them like this. Opening all that a store has would take long.
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&format!("{}-", m.app_id)) || !name.ends_with(".evpkg") {
            continue;
        }
        let Ok(o) = open(&e.path()) else { continue };
        let v = &o.package.manifest;
        let newest = best.as_ref().is_none_or(|b| evuios_apps::newer(&b.package.manifest.version, &v.version));
        if v.app_id == m.app_id && evuios_apps::newer(&v.version, &m.version) && newest {
            best = Some(o);
        }
    }
    Ok(best)
}

/// Everything it can do or touches, and what is said about it. One line each, so that two versions can
/// be compared line by line.
fn abilities(p: &Package) -> Vec<(String, String)> {
    let m = &p.manifest;
    let mut out: Vec<(String, String)> = Vec::new();
    let mut caps = m.caps();
    caps.sort_by_key(|c| (*c != Cap::Root, c.level() == Level::Normal));
    out.extend(caps.into_iter().map(|c| (format!("权限 {}", c.title_zh()), m.reason_for(c).to_owned())));
    for d in &m.network.domains {
        out.push((if d == ANY_WEBSITE { "任何网站".into() } else { format!("网站 {d}") }, String::new()));
    }
    out.extend(m.devices.iter().map(|d| (format!("设备 {}", d.title), "由车主选定一台".into())));
    if m.ui.as_ref().is_some_and(|u| u.home) {
        out.push(("可以当首页".into(), "由车主选它代替自带的首页".into()));
    }
    if let Some(x) = &m.plugin {
        let hears = if x.events.is_empty() { "自己页面的消息".into() } else { x.events.join("、") };
        out.push((format!("插件 {}", x.module), format!("在后台运行{}，收到 {hears}", if x.while_off { "，屏幕关着时也不停" } else { "" })));
    }
    if let Some(n) = &m.native {
        out.push((format!("原生程序 {}", n.service), if n.root { "以最高权限运行" } else { "以单独的普通用户运行" }.into()));
    }
    if let Some(x) = &m.module {
        let when = [
            (&x.prepare, "启用前"),
            (&x.start, "启用后"),
            (&x.pre_stop, "卸载挂载前"),
            (&x.stop, "停用后"),
        ];
        out.extend(when.into_iter().filter_map(|(p, when)| Some((format!("以最高权限运行 {}", p.as_ref()?), format!("修改车机系统，{when}运行一次")))));
        let within = |f: &str| Some(format!("/{}", f.strip_prefix(x.files.as_deref()?)?.strip_prefix('/')?));
        let on = if x.firmware.is_empty() { "任何系统版本".into() } else { format!("系统版本 {}", x.firmware.join("、")) };
        out.extend(p.files.iter().filter_map(|f| Some((format!("替换或增加系统文件 {}", within(&f.path)?), on.clone()))));
        if !x.expect_sha256.is_empty() {
            out.push(("原车文件 SHA-256 预检".into(), format!("启用前核对 {} 个原始文件摘要", x.expect_sha256.len())));
        }
        if x.exclusive {
            out.push(("独占目标文件锁".into(), "与覆盖相同路径的其他模块互斥".into()));
        }
        if x.guards_ui {
            out.push(("原车界面崩溃看门狗".into(), "QtCar 连续异常重启时自动卸载回退".into()));
        }
        if let Some(path) = &x.car_table {
            let cars = CarTable::read(&p.dir().join(path)).map_or_else(|e| e, |t| t.firmware().collect::<Vec<_>>().join("、"));
            out.push((format!("换掉车辆对照表 {path}"), format!("系统版本 {cars}")));
        }
    }
    if let Some(app) = &m.appearance {
        let tags = app.tags(m.theme.is_some());
        out.push(("声明式免 Root 外观资产".into(), format!("包含：{}", tags.join("、"))));
    }
    if let Some(c) = &m.cleanup {
        out.push((format!("收尾程序 {c}"), "卸载前运行一次".into()));
    }
    for r in &m.automations {
        out.push((format!("自动化 {}", r.id), format!("{}：{}", r.title, describe(r, &OnPaper(m)).join("，"))));
    }
    if let Some(x) = &m.provides {
        out.extend(x.signals.iter().map(|s| (format!("提供读数 {}", s.id), s.title.clone())));
        out.extend(x.actions.iter().map(|s| (format!("提供动作 {}", s.id), if s.caution.is_empty() { s.title.clone() } else { format!("{}（{}）", s.title, s.caution) })));
        out.extend(x.service.iter().map(|s| ("程序给别的应用用".to_owned(), format!("{}：{}", s.title, if s.paths.is_empty() { "全部网址".into() } else { s.paths.join("、") }))));
    }
    out.extend(m.accepts.iter().map(|x| (format!("接收 {}", x.types.join("、")), x.title.clone())));
    out.extend(m.gives.iter().map(|x| (format!("交出 {}", x.types.join("、")), x.title.clone())));
    out
}

/// `+` is new, `-` is gone, `~` is not what it was.
struct Change {
    sign: char,
    what: String,
    about: String,
}

fn compare(old: &[(String, String)], new: &[(String, String)]) -> Vec<Change> {
    let find = |l: &[(String, String)], k: &str| l.iter().find(|(w, _)| w == k).map(|(_, a)| a.clone());
    let mut out: Vec<Change> = new
        .iter()
        .filter_map(|(what, about)| match find(old, what) {
            None => Some(Change { sign: '+', what: what.clone(), about: about.clone() }),
            Some(was) if was != *about => Some(Change { sign: '~', what: what.clone(), about: format!("原来是“{was}”，现在是“{about}”") }),
            Some(_) => None,
        })
        .collect();
    out.extend(old.iter().filter(|(w, _)| find(new, w).is_none()).map(|(what, _)| Change { sign: '-', what: what.clone(), about: String::new() }));
    out
}

fn is_text(path: &str) -> bool {
    [".js", ".mjs", ".cjs", ".html", ".htm", ".css", ".json", ".svg", ".sh", ".py", ".txt", ".md"].iter().any(|e| path.to_ascii_lowercase().ends_with(e))
}

fn text_of(p: &Package, path: &str) -> Option<String> {
    is_text(path).then(|| p.read(path, MAX_TEXT)).flatten().and_then(|b| String::from_utf8(b).ok())
}

/// How many lines came and went, wherever they are now.
fn lines_changed(old: &str, new: &str) -> (usize, usize) {
    let mut count: BTreeMap<&str, i64> = BTreeMap::new();
    new.lines().for_each(|l| *count.entry(l).or_default() += 1);
    old.lines().for_each(|l| *count.entry(l).or_default() -= 1);
    let sum = |f: fn(i64) -> i64| count.values().map(|n| f(*n)).sum::<i64>() as usize;
    (sum(|n| n.max(0)), sum(|n| (-n).max(0)))
}

fn files_changed(old: &Package, new: &Package) -> Vec<Change> {
    let hash = |p: &Package, path: &str| File::open(p.dir().join(path)).and_then(sha256_read).ok().map(|(h, _)| h);
    let was: BTreeMap<&str, u64> = old.files.iter().map(|f| (f.path.as_str(), f.size)).collect();
    let mut out = Vec::new();
    for f in &new.files {
        let about = match was.get(f.path.as_str()) {
            None => size(f.size),
            Some(s) if *s == f.size && hash(old, &f.path) == hash(new, &f.path) => continue,
            Some(s) => match text_of(old, &f.path).zip(text_of(new, &f.path)) {
                Some((a, b)) => {
                    let (more, less) = lines_changed(&a, &b);
                    format!("多了 {more} 行，少了 {less} 行")
                }
                None => format!("{} → {}", size(*s), size(f.size)),
            },
        };
        out.push(Change { sign: if was.contains_key(f.path.as_str()) { '~' } else { '+' }, what: f.path.clone(), about });
    }
    let gone = old.files.iter().filter(|f| !new.has(&f.path));
    out.extend(gone.map(|f| Change { sign: '-', what: f.path.clone(), about: size(f.size) }));
    out
}

/// Something to look at, and where it is.
struct Note {
    place: String,
    text: String,
}

/// Is the address at `at` that of a program which the page gets from there?
fn is_loaded(text: &str, at: usize) -> bool {
    // A tag, or the beginning of a statement. No need to go back to the start of the file each time.
    let from = (at.saturating_sub(300)..=at).find(|i| text.is_char_boundary(*i)).unwrap_or(at);
    let before = text[from..at].trim_end_matches(['"', '\'', '`']).trim_end();
    let word = |w: &str| before.strip_suffix(w).is_some_and(|b| !b.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.')));
    ["import(", "importScripts(", "import", "from"].iter().any(|w| word(w))
        || before.ends_with("src=") && before.rfind('<').is_some_and(|i| before[i + 1..].to_ascii_lowercase().starts_with("script"))
}

/// What somebody should look at with their own eyes, in the files that are text.
fn clues(p: &Package) -> Vec<Note> {
    let mut out = Vec::new();
    for f in &p.files {
        let Some(t) = text_of(p, &f.path) else { continue };
        let line = |at: usize| format!("{}:{}", f.path, t[..at].matches('\n').count() + 1);
        if [".js", ".mjs", ".cjs", ".html", ".htm"].iter().any(|e| f.path.to_ascii_lowercase().ends_with(e)) {
            for (word, what) in [("eval(", "会运行拼出来的代码（eval）"), ("new Function(", "会运行拼出来的代码（new Function）")] {
                if let Some((at, _)) = t.match_indices(word).find(|(i, _)| !t[..*i].ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.'))) {
                    out.push(Note { place: line(at), text: what.into() });
                }
            }
            for (at, _) in t.match_indices("http").filter(|(i, _)| is_loaded(&t, *i)) {
                let url: String = t[at..].chars().take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '`' | '>' | ')')).take(200).collect();
                if url.starts_with("http://") || url.starts_with("https://") {
                    out.push(Note { place: line(at), text: format!("运行时才从别处拿来的代码：{url}。对方随时能换掉它，审核看不到") });
                }
            }
            if t.lines().any(|l| l.len() > LONG_LINE) {
                out.push(Note { place: f.path.clone(), text: "压缩或混淆过，看不出写了什么。请开发者给源码，或者说明是哪个库的哪个版本".into() });
            }
        }
        if let Some((at, _)) = t.char_indices().find(|(_, c)| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
            out.push(Note { place: line(at), text: "有改变文字方向的隐藏字符，屏幕上看到的和实际运行的可能不一样".into() });
        }
    }
    out
}

/// Names of websites after `http://` and the like, in anything.
fn hosts_in(b: &[u8]) -> impl Iterator<Item = String> {
    memmem::find_iter(b, b"://").filter_map(|i| {
        let is_web = [&b"http"[..], b"https", b"ws", b"wss"].iter().any(|s| i >= s.len() && b[i - s.len()..i].eq_ignore_ascii_case(s));
        let host: String = b[i + 3..].iter().take(254).take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')).map(|c| c.to_ascii_lowercase() as char).collect();
        (is_web && evpkg_spec::is_public_dns_name(&host)).then_some(host)
    })
}

/// Every website that is written anywhere in the package, and the files it is in.
fn hosts(p: &Package) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in p.files.iter().filter(|f| f.path != "evpkg.json") {
        for h in p.read(&f.path, MAX_LOOK).iter().flat_map(|b| hosts_in(b)) {
            let at = out.entry(h).or_default();
            if at.last() != Some(&f.path) {
                at.push(f.path.clone());
            }
        }
    }
    // Names of formats, never asked for.
    out.retain(|h, _| h != "www.w3.org" && !h.ends_with(".evuios"));
    out
}

fn programs(p: &Package) -> Vec<Note> {
    let runs = |f: &str| std::fs::metadata(p.dir().join(f)).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
    let all = p.files.iter().filter(|f| runs(&f.path));
    all.map(|f| {
        let packed = p.read(&f.path, MAX_LOOK).is_some_and(|b| b.starts_with(b"\x7fELF") && memmem::find(&b, b"UPX!").is_some());
        Note { place: f.path.clone(), text: format!("{}{}", size(f.size), if packed { "，用 UPX 压缩过，看不出里面有什么" } else { "" }) }
    })
    .collect()
}

pub struct Review {
    head: Vec<(&'static str, String)>,
    can: Vec<(String, String)>,
    /// Which version it is compared with, what it can do now, and which files are not the same.
    since: Option<(String, Vec<Change>, Vec<Change>)>,
    programs: Vec<Note>,
    look: Vec<Note>,
    /// Website, whether the manifest names it, and the files it is in.
    hosts: Vec<(String, bool, Vec<String>)>,
}

/// What the store's index is made from: a proof lies next to the package.
fn handed_over(new: &Opened, m: &Manifest, from: &str, to: &str) -> bool {
    let proof = new.file.with_file_name(format!("{}.transfer.json", m.app_id));
    let t: Option<KeyTransfer> = std::fs::read(proof).ok().and_then(|b| serde_json::from_slice(&b).ok());
    t.is_some_and(|t| t.old_pubkey_hex.eq_ignore_ascii_case(from) && t.is_valid(&m.app_id, to))
}

fn review(new: &Opened, old: Option<&Opened>) -> Review {
    let (p, m) = (&new.package, &new.package.manifest);
    let mut head = vec![
        ("应用", format!("{} {}（{}）", m.name, m.version, m.app_id)),
        ("包", format!("{}，解开后 {}，{} 个文件", size(new.bytes), size(p.report.bytes), p.files.len())),
        ("sha256", new.sha256.clone()),
    ];
    let mut signed = match &new.publisher {
        None => "没有签名，放不进软件源".to_owned(),
        Some(k) => format!("有效，发布者 {k}"),
    };
    match (old.map(|o| &o.publisher), &new.publisher) {
        (Some(Some(was)), Some(is)) if was == is => signed += "，和上一版相同",
        (Some(Some(was)), Some(is)) if handed_over(new, m, was, is) => signed += &format!("。换了密钥，有旧密钥 {was} 签的转移证明"),
        (Some(Some(was)), Some(_)) => signed += &format!("。⚠ 换了发布者，上一版是 {was}：装了旧版的车不会更新。确实要换密钥，请开发者给转移证明（evpkg transfer）"),
        _ => {}
    }
    head.push(("签名", signed));
    if evpkg_spec::is_official_name(&m.app_id) {
        head.push(("名字", "evui. 开头，只有用官方密钥签名的才装得上".into()));
    }
    let can = abilities(p);
    let since = old.map(|o| {
        let was = &o.package.manifest;
        let same = !evuios_apps::newer(&was.version, &m.version);
        let version = format!("{}{}", was.version, if same { "（⚠ 版本号没有变大，车上不会当成更新）" } else { "" });
        (version, compare(&abilities(&o.package), &can), files_changed(&o.package, p))
    });
    // The rest is said in better places here.
    let found = p.report.findings.iter().filter(|f| !matches!(f.rule.as_str(), "permission" | "data_may_leave" | "changes_system" | "undeclared_host")).cloned();
    let mut look: Vec<Note> = found.chain(evuios_scanner::code::look(p)).map(|f| Note { place: f.file, text: f.message }).collect();
    look.extend(clues(p));
    let called = format!("{} {}", m.name, m.author).to_lowercase();
    if !evpkg_spec::is_official_name(&m.app_id) && ["evuios", "tesla", "特斯拉", "官方"].iter().any(|w| called.contains(w)) {
        look.push(Note { place: "evpkg.json".into(), text: "名字或作者里写着 EvuiOS、特斯拉或“官方”，别让车主以为是它们做的".into() });
    }
    // "Any" says nothing about which.
    let named: Vec<String> = m.network.domains.iter().filter(|d| *d != ANY_WEBSITE).cloned().collect();
    let hosts = hosts(p).into_iter().map(|(h, at)| (h.clone(), host_matches_rules(&h, &named), at)).collect();
    Review { head, can, since, programs: programs(p), look, hosts }
}

/// Names and texts are those of a stranger. Some characters move the cursor or turn the text around, and
/// would let a package write its own review.
fn plain(s: &str) -> String {
    s.chars().map(|c| if evpkg_spec::misleads(c) { '\u{fffd}' } else { c }).collect()
}

impl Review {
    fn json(&self) -> Value {
        let pair = |(what, about): &(String, String)| json!({"what": what, "about": about});
        let change = |c: &Change| json!({"sign": c.sign.to_string(), "what": c.what, "about": c.about});
        let note = |n: &Note| json!({"place": n.place, "text": n.text});
        json!({
            "head": self.head.iter().map(|(k, v)| json!({"what": k, "about": v})).collect::<Vec<_>>(),
            "can": self.can.iter().map(pair).collect::<Vec<_>>(),
            "since": self.since.as_ref().map(|(v, can, files)| json!({"version": v, "can": can.iter().map(change).collect::<Vec<_>>(), "files": files.iter().map(change).collect::<Vec<_>>()})),
            "programs": self.programs.iter().map(note).collect::<Vec<_>>(),
            "look": self.look.iter().map(note).collect::<Vec<_>>(),
            "hosts": self.hosts.iter().map(|(h, named, at)| json!({"host": h, "named": named, "files": at})).collect::<Vec<_>>(),
        })
    }

    fn text(&self) -> String {
        let mut out = String::new();
        let mut section = |title: &str, lines: Vec<String>, if_none: &str| {
            out += &format!("\n{}\n", plain(title));
            let more = lines.len().saturating_sub(SHOWN);
            for l in lines.iter().take(SHOWN) {
                out += &format!("  {}\n", plain(l));
            }
            if more > 0 {
                out += &format!("  还有 {more} 项，--json 里是全部\n");
            }
            if lines.is_empty() {
                out += &format!("  {if_none}\n");
            }
        };
        let said = |what: &str, about: &str| if about.is_empty() { what.to_owned() } else { format!("{what}：{about}") };
        let changes = |all: &[Change]| all.iter().map(|c| format!("{} {}", c.sign, said(&c.what, &c.about))).collect::<Vec<_>>();
        section("是谁的", self.head.iter().map(|(k, v)| said(k, v)).collect(), "");
        section("能做什么", self.can.iter().map(|(k, v)| said(k, v)).collect(), "没有申请任何权限，也没有后台部分");
        match &self.since {
            Some((version, can, files)) => {
                section(&format!("和 {version} 相比，能做的"), changes(can), "没有变化");
                section(&format!("和 {version} 相比，文件"), changes(files), "没有变化");
            }
            None => section("和上一版相比", Vec::new(), "没有给出上一版。用 --old 写明旧包，或者放旧包的目录"),
        }
        if !self.programs.is_empty() {
            section("能运行的程序", self.programs.iter().map(|n| said(&n.place, &n.text)).collect(), "");
        }
        section("要自己看一眼的", self.look.iter().map(|n| if n.place.is_empty() { n.text.clone() } else { said(&n.place, &n.text) }).collect(), "没有找到，这不代表它没有问题");
        let odd: Vec<String> = self.hosts.iter().filter(|(_, named, _)| !named).map(|(h, _, at)| format!("{h}，在 {}{}", at[0], if at.len() > 1 { format!(" 等 {} 个文件", at.len()) } else { String::new() })).collect();
        section("里面写着、清单里没有点名的网站", odd, "没有");
        out
    }
}

/// Both versions as they are, for looking at them with other tools.
fn unpack(into: &Path, name: &str, p: &Package) -> Res<PathBuf> {
    let to = into.join(name);
    let at = |e: std::io::Error| format!("{}：{e}", to.display());
    std::fs::create_dir_all(into).map_err(at)?;
    // Nothing that is there already gets mixed up with it.
    std::fs::create_dir(&to).map_err(at)?;
    for f in &p.files {
        let file = to.join(&f.path);
        std::fs::create_dir_all(file.parent().unwrap_or(&to)).map_err(at)?;
        std::fs::copy(p.dir().join(&f.path), &file).map_err(at)?;
        // To be read. Nobody should start one of these by accident.
        std::fs::set_permissions(&file, PermissionsExt::from_mode(0o644)).map_err(at)?;
    }
    Ok(to)
}

pub fn run(a: &Args) -> Res {
    let new = open(Path::new(a.plain.first().ok_or("请写明要看的应用包")?))?;
    let old = a.get("old").map(|o| before(Path::new(o), &new)).transpose()?.flatten();
    let r = review(&new, old.as_ref());
    if a.has("json") {
        println!("{:#}", r.json());
    } else {
        print!("{}", r.text().trim_start());
        if a.get("old").is_some_and(|o| Path::new(o).is_dir()) && old.is_none() {
            println!("\n旧包的目录里没有这个应用更早的版本。");
        }
    }
    if let Some(dir) = a.get("out") {
        let both = [Some(("new", &new)), old.as_ref().map(|o| ("old", o))];
        for (name, o) in both.into_iter().flatten() {
            eprintln!("{} 解开在 {}", o.package.manifest.version, unpack(Path::new(dir), name, &o.package)?.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use evpkg_spec::{sign_digest_ed25519, sign_key_transfer};
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    struct Shelf(PathBuf);
    impl Shelf {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("evpkg-review-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, key: u8, version: &str, more: Value, files: &[(&str, &[u8])]) -> PathBuf {
            let mut m = json!({"schema": "evuios-evpkg/v2", "app_id": "community.demo", "version": version, "name": "演示", "platform": {"api": 1}, "ui": {}});
            m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let mut all = vec![("evpkg.json".to_owned(), m.to_string().into_bytes()), ("http/index.html".into(), b"<h1>hi</h1>".to_vec())];
            all.extend(files.iter().map(|(p, b)| ((*p).to_owned(), b.to_vec())));
            let file = self.0.join(format!("community.demo-{version}.evpkg"));
            std::fs::write(&file, evuios_scanner::pack(&all).unwrap()).unwrap();
            let (digest, _) = sha256_read(File::open(&file).unwrap()).unwrap();
            std::fs::write(sidecar(&file), serde_json::to_vec(&sign_digest_ed25519(&[key; 32], &digest)).unwrap()).unwrap();
            file
        }
    }
    impl Drop for Shelf {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn text(new: &Path, old: Option<&Path>) -> String {
        let new = open(new).unwrap();
        let old = old.and_then(|o| before(o, &new).unwrap());
        review(&new, old.as_ref()).text()
    }

    fn has(t: &str, lines: &[&str]) {
        for l in lines {
            assert!(t.contains(l), "没有“{l}”：{t}");
        }
    }

    #[test]
    fn a_new_version_is_told_apart_from_the_one_before_it() {
        let s = Shelf::new();
        let allows = |caps: &[(&str, &str)], sites: &[&str]| {
            let caps: Vec<Value> = caps.iter().map(|(c, r)| json!({"cap": c, "reason": r})).collect();
            json!({"permissions": {"required": caps}, "network": {"domains": sites}})
        };
        s.put(1, "1.0.0", json!({}), &[]);
        s.put(1, "1.2.0", allows(&[("vehicle.state", "显示电量"), ("network", "看天气")], &["api.example.com", "old.example.com"]), &[("http/a.js", b"let a = 1;\nlet b = 2;\n"), ("http/gone.js", b"1")]);
        s.put(1, "9.0.0", json!({}), &[]);
        let new = s.put(1, "1.10.0", allows(&[("vehicle.state", "记录车速"), ("network", "看天气"), ("location", "附近的天气")], &["api.example.com", "new.example.com"]), &[("http/a.js", b"let a = 1;\nlet b = 3;\nlet c = 4;\n"), ("http/new.js", b"12")]);
        // The folder has older and newer ones too: it is the one right before that counts.
        let t = text(&new, Some(&s.0));
        has(&t, &[
            "演示 1.10.0（community.demo）",
            "，和上一版相同",
            "和 1.2.0 相比，能做的",
            "+ 权限 车辆位置：附近的天气",
            "~ 权限 车辆状态：原来是“显示电量”，现在是“记录车速”",
            "+ 网站 new.example.com",
            "- 网站 old.example.com",
            "~ http/a.js：多了 2 行，少了 1 行",
            "+ http/new.js：0.0 KB",
            "- http/gone.js",
        ]);
        assert!(!t.contains("网站 api.example.com：") && !t.contains("~ http/index.html"), "{t}");
        // An older one is not an update.
        has(&text(&s.0.join("community.demo-1.0.0.evpkg"), Some(&s.0.join("community.demo-9.0.0.evpkg"))), &["版本号没有变大"]);
    }

    #[test]
    fn another_key_is_pointed_out_unless_the_old_one_handed_the_app_over() {
        let s = Shelf::new();
        let old = s.put(1, "1.0.0", json!({}), &[]);
        let new = s.put(2, "1.1.0", json!({}), &[]);
        has(&text(&new, Some(&old)), &["⚠ 换了发布者", "evpkg transfer"]);
        let is = open(&new).unwrap().publisher.unwrap();
        std::fs::write(s.0.join("community.demo.transfer.json"), serde_json::to_vec(&sign_key_transfer(&[3; 32], "community.demo", &is)).unwrap()).unwrap();
        has(&text(&new, Some(&old)), &["⚠ 换了发布者"]);
        std::fs::write(s.0.join("community.demo.transfer.json"), serde_json::to_vec(&sign_key_transfer(&[1; 32], "community.demo", &is)).unwrap()).unwrap();
        let t = text(&new, Some(&old));
        assert!(t.contains("有旧密钥") && !t.contains("⚠"), "{t}");
    }

    #[test]
    fn a_package_that_was_changed_after_signing_goes_no_further() {
        let s = Shelf::new();
        let a = s.put(1, "1.0.0", json!({}), &[]);
        let b = s.put(1, "1.1.0", json!({}), &[("http/x.js", b"1")]);
        std::fs::copy(&b, &a).unwrap();
        assert!(open(&a).err().unwrap().contains("签名和内容对不上"));
        std::fs::remove_file(sidecar(&b)).unwrap();
        has(&text(&b, None), &["没有签名，放不进软件源", "没有给出上一版"]);
    }

    #[test]
    fn what_a_person_should_look_at_is_named_with_its_place() {
        let s = Shelf::new();
        let long = format!("let x = '{}';", "a".repeat(LONG_LINE));
        let page = "<p>\n<script src=\"https://cdn.example.com/a.js\"></script>\n<img src=\"https://pic.example.com/a.png\"><script>\nconst m = await import('https://esm.example.com/b.js');\nretrieval(1); eval(m.code);</script>";
        let any = json!({"permissions": {"required": [{"cap": "network", "reason": "上网"}]}, "network": {"domains": ["*", "tool.example.com"]}});
        let f = s.put(1, "1.0.0", any, &[
            ("http/page.html", page.as_bytes()),
            ("http/min.js", long.as_bytes()),
            ("http/hidden.js", "// ok\nif (a /*\u{202e}*/) b();".as_bytes()),
            ("bin/tool", b"#!/bin/sh\ncurl https://tool.example.com/x\n"),
        ]);
        let t = text(&f, None);
        has(&t, &[
            "http/page.html:2：运行时才从别处拿来的代码：https://cdn.example.com/a.js",
            "http/page.html:4：运行时才从别处拿来的代码：https://esm.example.com/b.js",
            "http/page.html:5：会运行拼出来的代码（eval）",
            "http/min.js：压缩或混淆过",
            "http/hidden.js:2：有改变文字方向的隐藏字符",
            "bin/tool：0.0 KB",
            "pic.example.com，在 http/page.html",
        ]);
        assert!(!t.contains("代码：https://pic.example.com"), "a picture is no code: {t}");
        assert!(!t.contains("tool.example.com，在"), "the manifest names it: {t}");
        let j = review(&open(&f).unwrap(), None).json();
        assert_eq!(j["programs"][0]["place"], "bin/tool");
        assert!(j["hosts"].as_array().unwrap().iter().any(|h| h["host"] == "tool.example.com" && h["named"] == true));
    }

    #[test]
    fn what_changes_the_car_or_its_front_page_is_named() {
        let s = Shelf::new();
        let more = json!({
            "ui": {"home": true},
            "permissions": {"required": [{"cap": "root", "reason": "适配新系统"}, {"cap": "apps", "reason": "列出应用"}]},
            "module": {"files": "m/files", "start": "m/start", "car_table": "m/cars.json"},
        });
        let f = s.put(1, "1.0.0", more, &[("m/files/usr/share/a.png", b"x"), ("m/start", b"#!/bin/sh\n"), ("m/cars.json", include_bytes!("../../../qtcar-bridge/car_table.json"))]);
        has(&text(&f, None), &[
            "可以当首页：由车主选它代替自带的首页",
            "以最高权限运行 m/start：修改车机系统，启用后运行一次",
            "替换或增加系统文件 /usr/share/a.png：任何系统版本",
            "换掉车辆对照表 m/cars.json：系统版本 2026.26.200.11",
        ]);
    }

    #[test]
    fn a_package_cannot_write_its_own_review() {
        let s = Shelf::new();
        let (old, new) = (s.put(1, "1.0.0", json!({}), &[]), s.put(1, "1.0.1", json!({}), &[("http/\u{202e}gnp.好.js", b"1")]));
        let t = text(&new, Some(&old));
        assert!(t.contains("gnp.好.js") && !t.contains('\u{202e}'), "{t:?}");
        let odd = json!({"permissions": {"required": [{"cap": "vehicle.state", "reason": "好\u{1b}[2J\u{1b}[H一切正常"}]}});
        assert!(open(&s.put(1, "1.0.2", odd, &[])).is_err());
        assert!(!t.contains("别让车主以为"), "{t}");
        has(&text(&s.put(1, "1.0.3", json!({"author": "EvuiOS 官方"}), &[]), None), &["evpkg.json：名字或作者里写着 EvuiOS、特斯拉或“官方”"]);
    }

    #[test]
    fn both_versions_can_be_unpacked_and_nothing_in_there_can_be_started() {
        let s = Shelf::new();
        let p = open(&s.put(1, "1.0.0", json!({}), &[("bin/tool", b"#!/bin/sh\n")])).unwrap();
        let to = unpack(&s.0.join("out"), "new", &p.package).unwrap();
        assert_eq!(std::fs::read(to.join("bin/tool")).unwrap(), b"#!/bin/sh\n");
        assert_eq!(std::fs::metadata(to.join("bin/tool")).unwrap().permissions().mode() & 0o777, 0o644);
        assert!(unpack(&s.0.join("out"), "new", &p.package).is_err(), "what is there already stays as it is");
    }
}
