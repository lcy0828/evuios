//! Checking, packing, signing and publishing.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use evpkg_spec::repo::{RepoCatalog, RepoPackageEntry};
use evpkg_spec::{
    Cap, CarTable, ICON_MAX, KeyTransfer, Manifest, PlatformRelease, REPO_SCHEMA, SignedEnvelope, Withdrawn, generate_ed25519_keypair, sha256_read, sign_digest_ed25519, sign_key_transfer,
    sign_payload_ed25519, verify_digest_ed25519, verify_payload_ed25519,
};
use evuios_api::rules::{OnPaper, describe};
use evuios_scanner::{Content, FindingLevel, MAX_PLUGIN_BYTES, Package, Trust, inspect, list_folder, pack_into};
use evuios_store::{Received, Receiving};
use memchr::memmem;
use serde_json::Value;

use crate::{Args, Res, read, write};

/// Runs the project's own build steps: `npm run build` and the plugin written in Rust.
pub fn build(dir: &Path) -> Res {
    let dir = &std::path::absolute(dir).map_err(|e| e.to_string())?;
    let package_json = std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if package_json.is_some_and(|v| v["scripts"]["build"].is_string()) {
        if !dir.join("node_modules").exists() {
            step(Command::new("npm").args(["install", "--no-audit", "--no-fund"]).current_dir(dir), "npm install")?;
        }
        step(Command::new("npm").args(["run", "--silent", "build"]).current_dir(dir), "npm run build")?;
    }
    if let Some(src) = plugin_source(dir) {
        let m = manifest(dir)?;
        let module = m.plugin.map(|p| p.module).ok_or("有插件源码，但 evpkg.json 里没有 plugin")?;
        let name = crate_name(&src)?;
        let mut cargo = Command::new("cargo");
        cargo.args(["build", "--release", "--target", "wasm32-unknown-unknown", "--target-dir", "target"]).arg("--manifest-path").arg(src.join("Cargo.toml")).current_dir(dir);
        if let Some(home) = home() {
            // Every panic names its file with the whole path. Flags for wasm of the project's own win over this one.
            cargo.args(["--config", &format!("build.rustflags=[{}]", Value::from(format!("--remap-path-prefix={home}=~")))]);
        }
        step(&mut cargo, "编译插件（需要先运行 rustup target add wasm32-unknown-unknown）")?;
        let wasm = dir.join("target/wasm32-unknown-unknown/release").join(format!("{}.wasm", name.replace('-', "_")));
        write(&dir.join(module), read(&wasm)?)?;
    }
    Ok(())
}

fn step(c: &mut Command, what: &str) -> Res {
    match c.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err(format!("失败：{what}")),
        Err(e) => Err(format!("无法运行 {what}：{e}")),
    }
}

/// The folder of whoever sits at this computer. Often it is their name.
fn home() -> Option<String> {
    let home = std::env::var("HOME").ok()?.trim_end_matches('/').to_owned();
    (!matches!(home.as_str(), "" | "/root")).then_some(home)
}

/// The files that say where they were made.
fn naming<'a>(files: &'a [(String, Content)], place: &str) -> Vec<&'a str> {
    files.iter().filter(|(_, c)| contains(c, place.as_bytes()).unwrap_or(false)).map(|(p, _)| p.as_str()).collect()
}

/// A file may be larger than what fits into memory.
fn contains(c: &Content, what: &[u8]) -> std::io::Result<bool> {
    let mut from: Box<dyn Read> = match c {
        Content::Bytes(b) => Box::new(&b[..]),
        Content::File(p) => Box::new(File::open(p)?),
    };
    let mut buf = Vec::new();
    loop {
        buf.drain(..buf.len().saturating_sub(what.len() - 1));
        if from.by_ref().take(1 << 20).read_to_end(&mut buf)? == 0 {
            return Ok(false);
        }
        if memmem::find(&buf, what).is_some() {
            return Ok(true);
        }
    }
}

/// The folder of the project with the source of its plugin. That of a program may be next to it.
pub fn plugin_source(dir: &Path) -> Option<PathBuf> {
    let is_library = |p: &PathBuf| std::fs::read_to_string(p.join("Cargo.toml")).is_ok_and(|t| t.contains("cdylib"));
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| !p.ends_with("target") && is_library(p))
}

fn crate_name(src: &Path) -> Res<String> {
    let t = String::from_utf8_lossy(&read(&src.join("Cargo.toml"))?).into_owned();
    let line = t.lines().find_map(|l| l.trim().strip_prefix("name")).and_then(|l| l.trim().strip_prefix('='));
    Ok(line.ok_or("Cargo.toml 里没有 name")?.trim().trim_matches('"').to_owned())
}

pub fn manifest(dir: &Path) -> Res<Manifest> {
    Manifest::parse(&read(&dir.join("evpkg.json"))?).map_err(|e| format!("evpkg.json：{e}"))
}

fn print(f: &evuios_scanner::Finding) {
    let word = match f.level {
        FindingLevel::Block => "✗",
        _ => "!",
    };
    eprintln!("  {word} {}{}{}", f.file, if f.file.is_empty() { "" } else { "：" }, f.message);
}

/// As strict as the car: the namespace of EvuiOS is only accepted with its key.
fn inspect_and_report(packed: &Path, trust: Trust) -> Res<Package> {
    let file = File::open(packed).map_err(|e| unreadable(packed, e))?;
    let p = inspect(file, &std::env::temp_dir(), trust, &mut |_| Ok(())).map_err(|r| {
        r.findings.iter().for_each(print);
        "没有通过检查".to_owned()
    })?;
    p.report.findings.iter().for_each(print);
    if p.report.blocked() { Err("没有通过检查".into()) } else { Ok(p) }
}

fn unreadable(path: &Path, e: std::io::Error) -> String {
    format!("读不到 {}：{e}", path.display())
}

fn trust_for(app_id: &str) -> Trust {
    Trust { official: evpkg_spec::is_official_name(app_id) }
}

const ICON_SIDE: u32 = 192;

/// The car's launcher and the store list need a PNG, an SVG stays sharp everywhere else.
fn rendered_icon(m: &Manifest, files: &[(String, Content)]) -> Res<Option<(String, Content)>> {
    let Some(icon) = m.icon.as_ref().filter(|i| evpkg_spec::icon_png_path(i) != **i) else { return Ok(None) };
    let to = evpkg_spec::icon_png_path(icon);
    let Some((_, svg)) = files.iter().find(|(p, _)| p == icon).filter(|_| files.iter().all(|(p, _)| *p != to)) else { return Ok(None) };
    let bad = |e: String| format!("{icon} 不能转换成图片：{e}");
    let svg = svg.read().map_err(|e| bad(e.to_string()))?;
    if String::from_utf8_lossy(&svg).contains("<text") {
        eprintln!("  ! {icon}：图标里的文字不会显示在车机主屏幕上，请先转成路径");
    }
    let tree = resvg::usvg::Tree::from_data_nested(&svg, &Default::default(), &Default::default()).map_err(|e| bad(e.to_string()))?;
    let mut canvas = resvg::tiny_skia::Pixmap::new(ICON_SIDE, ICON_SIDE).ok_or_else(|| bad("内存不足".into()))?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let k = ICON_SIDE as f32 / w.max(h);
    let middle = |x: f32| (ICON_SIDE as f32 - x * k) / 2.0;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_row(k, 0.0, 0.0, k, middle(w), middle(h)), &mut canvas.as_mut());
    Ok(Some((to, Content::Bytes(canvas.encode_png().map_err(|e| bad(e.to_string()))?))))
}

/// The package, in the folder of this computer for things that do not last. `program`: what runs on this
/// computer in place of `native.service`, which is made for the car.
pub fn check_dir(dir: &Path, program: Option<&Path>) -> Res<Received> {
    let raw = read(&dir.join("evpkg.json"))?;
    let v: Value = serde_json::from_slice(&raw).map_err(|e| format!("evpkg.json 不是有效的 JSON：{e}"))?;
    let m = manifest(dir)?;
    for w in Manifest::warnings(&v) {
        eprintln!("  ! {w}");
    }
    let mut files = list_folder(dir)?;
    files.extend(rendered_icon(&m, &files)?);
    if let Some((program, n)) = program.zip(m.native.as_ref()) {
        files.retain(|(p, _)| *p != n.service);
        let script = format!("#!/bin/sh\nexec '{}' \"$@\"\n", program.display().to_string().replace('\'', "'\\''"));
        files.push((n.service.clone(), Content::Bytes(script.into_bytes())));
    }
    let packed = Receiving::new(&std::env::temp_dir()).and_then(|to| pack_into(&files, to)).map_err(|e| format!("打包失败：{e}"))?.finish();
    let p = inspect_and_report(&packed.path(), trust_for(&m.app_id))?;
    evuios_scanner::code::look(&p).iter().for_each(print);
    if let Some(plugin) = &p.manifest.plugin {
        evuios_plugin_host::validate(&p.read(&plugin.module, MAX_PLUGIN_BYTES).unwrap_or_default())?;
    }
    Ok(packed)
}

pub fn size(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 1000.0 { format!("{kb:.1} KB") } else { format!("{:.1} MB", kb / 1024.0) }
}

/// As whom the program of an app runs in a car.
pub fn runs_as(m: &Manifest) -> Option<&'static str> {
    m.native.as_ref().map(|n| match n.root {
        true => "以最高权限运行，车主同意后才启动",
        false => "以单独的普通用户运行，只看得到自己的文件，上网经过 EvuiOS。需要最高权限时写 native.root",
    })
}

/// Built and checked, to be given to others.
fn finished(dir: &Path) -> Res<Received> {
    build(dir)?;
    let packed = check_dir(dir, None)?;
    if let Some(home) = home() {
        let files = list_folder(dir)?;
        let named = naming(&files, &home);
        if let Some(first) = named.first() {
            let all = if named.len() > 1 { format!("{first} 等 {} 个文件", named.len()) } else { (*first).into() };
            eprintln!("  ! {all}：写着这台电脑的用户目录 {home}，装了应用的人都看得到。编译程序时，Rust 加 --remap-path-prefix，Go 加 -trimpath，就不会带上");
        }
    }
    Ok(packed)
}

pub fn check(a: &Args) -> Res {
    let packed = finished(&a.dir())?;
    let m = manifest(&a.dir())?;
    println!("通过：{} {}，{}", m.name, m.version, size(packed.size));
    for c in m.caps() {
        println!("  权限 {}：{}", c.title_zh(), m.reason_for(c));
    }
    for r in &m.automations {
        println!("  自动化“{}”，车主启用时看到：{}", r.title, describe(r, &OnPaper(&m)).join("，"));
    }
    if let Some(how) = runs_as(&m) {
        println!("  原生程序：在车上{how}");
    }
    if m.module.is_some() {
        println!("  修改车机系统：车主同意后才生效，停用、卸载或重启车机后恢复原样。evpkg dev 不会改动这台电脑");
    }
    if m.cleanup.is_some() {
        println!("  收尾程序：卸载前运行一次{}", if m.declares(Cap::Root) { "，以最高权限，前提是车主允许过" } else { "" });
    }
    Ok(())
}

pub fn keygen(a: &Args) -> Res {
    let dir = PathBuf::from(a.plain.first().ok_or("请写明存放密钥的目录")?);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (seed, public) = generate_ed25519_keypair().map_err(|e| e.to_string())?;
    let secret = dir.join("publisher.secret");
    // Never overwrites: a lost key means users can no longer update.
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&secret).map_err(|e| format!("{}：{e}", secret.display()))?;
    std::io::Write::write_all(&mut f, hex::encode(seed).as_bytes()).map_err(|e| e.to_string())?;
    write(&dir.join("publisher.pub"), hex::encode(public))?;
    println!("公钥 {}\n私钥 {}\n请备份私钥，不要提交到 git。丢失后，用户无法再收到更新。", hex::encode(public), secret.display());
    Ok(())
}

fn seed(path: &str) -> Res<[u8; 32]> {
    let t = String::from_utf8_lossy(&read(Path::new(path))?).trim().to_owned();
    hex::decode(t).ok().and_then(|v| v.try_into().ok()).ok_or(format!("{path} 不是有效的私钥"))
}

pub fn pack(a: &Args) -> Res {
    let dir = a.dir();
    let packed = finished(&dir)?;
    let m = manifest(&dir)?;
    let file = PathBuf::from(a.get("out").unwrap_or("dist")).join(format!("{}-{}.evpkg", m.app_id, m.version));
    let digest = packed.sha256;
    let put = std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).and_then(|()| packed.move_to(&file));
    put.map_err(|e| format!("{}：{e}", file.display()))?;
    match a.get("key") {
        Some(k) => {
            write(&sidecar(&file), serde_json::to_vec_pretty(&sign_digest_ed25519(&seed(k)?, &digest)).unwrap_or_default())?;
            println!("{}（已签名）", file.display());
        }
        None => println!("{}（没有签名，只能在开发者模式安装）", file.display()),
    }
    Ok(())
}

pub fn sidecar(package: &Path) -> PathBuf {
    PathBuf::from(format!("{}.sig.json", package.display()))
}

fn digest_of(file: &Path) -> Res<([u8; 32], u64)> {
    File::open(file).and_then(sha256_read).map_err(|e| unreadable(file, e))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn repo(a: &Args) -> Res {
    let dir = PathBuf::from(a.plain.first().ok_or("请写明存放应用包的目录")?);
    let key = seed(a.need("key")?)?;
    let base = a.get("base-url").unwrap_or("").trim_end_matches('/');
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).map_err(|e| format!("{}：{e}", dir.display()))?.flatten().map(|e| e.path()).collect();
    files.retain(|p| p.extension().is_some_and(|e| e == "evpkg"));
    files.sort();
    let mut packages = Vec::new();
    for f in files {
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (digest, size_bytes) = digest_of(&f)?;
        let signature: SignedEnvelope = serde_json::from_slice(&read(&sidecar(&f))?).map_err(|e| format!("{name} 的签名文件：{e}"))?;
        verify_digest_ed25519(&digest, &signature, None).map_err(|e| format!("{name}：{e}"))?;
        let p = inspect_and_report(&f, Trust { official: true }).map_err(|e| format!("{name}：{e}"))?;
        let png = p.manifest.icon.as_ref().and_then(|i| p.read(&evpkg_spec::icon_png_path(i), ICON_MAX as u64));
        let icon_png = png.map(|b| base64::engine::general_purpose::STANDARD.encode(b));
        let (unpacked_bytes, manifest) = (p.report.bytes, p.manifest.clone());
        let transfer = dir.join(format!("{}.transfer.json", manifest.app_id));
        let key_transfer: Option<KeyTransfer> = if transfer.exists() {
            let t: KeyTransfer = serde_json::from_slice(&read(&transfer)?).map_err(|e| format!("{}：{e}", transfer.display()))?;
            if !t.is_valid(&manifest.app_id, &signature.publisher_pubkey_hex) {
                return Err(format!("{} 和应用包的签名对不上", transfer.display()));
            }
            Some(t)
        } else {
            None
        };
        println!("  {} {}，{}", manifest.app_id, manifest.version, size(size_bytes));
        let download_url = if base.is_empty() { name } else { format!("{base}/{name}") };
        packages.push(RepoPackageEntry { manifest, download_url, size_bytes, unpacked_bytes, signature, key_transfer, icon_png });
    }
    let platform = match a.get("platform") {
        None => None,
        Some(f) => {
            let (digest, size_bytes) = digest_of(Path::new(f))?;
            println!("  EvuiOS {}", a.need("platform-version")?);
            Some(PlatformRelease {
                version: a.need("platform-version")?.trim_start_matches('v').into(),
                download_url: format!("{base}/{}", Path::new(f).file_name().unwrap_or_default().to_string_lossy()).trim_start_matches('/').into(),
                size_bytes,
                sha256_hex: hex::encode(digest),
                notes: a.get("notes").unwrap_or_default().into(),
                firmware: a.get("firmware").unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(Into::into).collect(),
            })
        }
    };
    let car_table = a.get("car-table").map(car_table).transpose()?;
    let withdrawn = withdrawn(&dir.join("withdrawn.json"), &packages)?;
    if packages.is_empty() && platform.is_none() && withdrawn.is_empty() {
        return Err(format!("{} 里没有应用包", dir.display()));
    }
    let n = packages.len();
    let t = now();
    let index = RepoCatalog {
        schema: REPO_SCHEMA.into(),
        repo_id: a.get("id").unwrap_or("evuios.repo").into(),
        repo_name: a.need("name")?.into(),
        generated_at: evuios_daemon::clock::rfc3339(t),
        // Must grow with every release: the car ignores an older list than the one it knows.
        serial: t,
        packages,
        withdrawn,
        platform,
        car_table,
    };
    write_signed(&dir.join("repo.json"), &serde_json::to_vec_pretty(&index).map_err(|e| e.to_string())?, &key)?;
    println!("{} 个应用 → {}", n, dir.join("repo.json").display());
    Ok(())
}

/// What should not be used any more. It goes on being written there for as long as somebody may have it.
fn withdrawn(file: &Path, packages: &[RepoPackageEntry]) -> Res<Vec<Withdrawn>> {
    if !file.exists() {
        return Ok(Vec::new());
    }
    let bad = |e: String| format!("{}：{e}", file.display());
    let all: Vec<Withdrawn> = serde_json::from_slice(&read(file)?).map_err(|e| bad(e.to_string()))?;
    for w in &all {
        w.check().map_err(bad)?;
        println!("  撤下 {} {}：{}", w.app_id, if w.versions.is_empty() { "全部版本".into() } else { w.versions.join("、") }, w.reason);
    }
    let still = packages.iter().map(|p| (&p.manifest, &p.signature.publisher_pubkey_hex)).filter(|(m, key)| all.iter().any(|w| w.means(&m.app_id, &m.version, key)));
    still.for_each(|(m, _)| println!("  ! {} {} 已经撤下，车上不会再提供，可以把它的包移走", m.app_id, m.version));
    Ok(all)
}

fn write_signed(file: &Path, bytes: &[u8], key: &[u8; 32]) -> Res {
    let sig = serde_json::to_vec_pretty(&sign_payload_ed25519(key, bytes)).map_err(|e| e.to_string())?;
    write(file, bytes)?;
    write(&index_sidecar(file), sig)
}

fn index_sidecar(file: &Path) -> PathBuf {
    PathBuf::from(format!("{}.sig.json", file.display()))
}

fn car_table(file: &str) -> Res<CarTable> {
    let t = CarTable::read(Path::new(file)).map_err(|e| format!("{file}：{e}"))?;
    println!("  车辆对照表第 {} 版：{}", t.version, t.firmware().collect::<Vec<_>>().join("、"));
    Ok(t)
}

/// A new car table in an index that is already published, with everything else as it was.
pub fn set_car_table(a: &Args) -> Res {
    let file = PathBuf::from(a.plain.first().ok_or("请写明 repo.json")?);
    let t = car_table(a.need("table")?)?;
    let key = seed(a.need("key")?)?;
    let old = read(&file)?;
    let sig: SignedEnvelope = serde_json::from_slice(&read(&index_sidecar(&file))?).map_err(|e| format!("签名文件：{e}"))?;
    let own = sign_payload_ed25519(&key, b"").publisher_pubkey_hex;
    verify_payload_ed25519(&old, &sig, Some(&own)).map_err(|_| format!("{} 不是用这把密钥签的，或者签名之后被改过", file.display()))?;
    let mut index: serde_json::Value = serde_json::from_slice(&old).map_err(|e| e.to_string())?;
    if index["car_table"]["version"].as_u64().is_some_and(|v| v >= u64::from(t.version)) {
        return Err("对照表的 version 要比现在的大，否则车上不会换".into());
    }
    index["car_table"] = serde_json::to_value(&t).map_err(|e| e.to_string())?;
    let s = now().max(index["serial"].as_u64().unwrap_or(0) + 1);
    index["serial"] = s.into();
    index["generated_at"] = evuios_daemon::clock::rfc3339(s).into();
    write_signed(&file, &serde_json::to_vec_pretty(&index).map_err(|e| e.to_string())?, &key)?;
    println!("已更新，把 {} 和它的签名文件一起上传", file.display());
    Ok(())
}

pub fn transfer(a: &Args) -> Res {
    let app_id = a.plain.first().ok_or("请写明应用标识")?;
    let to = a.need("to")?.to_ascii_lowercase();
    if to.len() != 64 || hex::decode(&to).is_err() {
        return Err("--to 应为新公钥，64 位十六进制".into());
    }
    let t = sign_key_transfer(&seed(a.need("key")?)?, app_id, &to);
    let file = PathBuf::from(a.get("out").unwrap_or("dist")).join(format!("{app_id}.transfer.json"));
    write(&file, serde_json::to_vec_pretty(&t).map_err(|e| e.to_string())?)?;
    println!("{}\n和用新密钥签名的应用包放在同一目录，再运行 evpkg repo", file.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_says_where_it_was_made_is_found_wherever_it_is() {
        let place = "/Users/someone";
        let after = |n: usize, text: &str| Content::Bytes([&vec![b'/'; n][..], text.as_bytes(), b"/x"].concat());
        let files = [("a", after(0, place)), ("b", after((1 << 20) - 5, place)), ("c", after(3 << 20, "/Users/some")), ("d", Content::Bytes(Vec::new()))];
        assert_eq!(naming(&files.map(|(p, c)| (p.to_owned(), c)), place), ["a", "b"]);
    }
}
