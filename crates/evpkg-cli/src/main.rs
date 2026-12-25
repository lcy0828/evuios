//! `evpkg`: MIT Open-Source Developer CLI for EvuiOS packages & static community repositories.
//!
//! Commands:
//! - `evpkg keygen <out_dir>`
//! - `evpkg init <publisher.app> <out_dir> [--switch]`
//! - `evpkg lint <pkg_src_dir>`
//! - `evpkg pack <pkg_src_dir> <out_dir> [--key <publisher.secret>]`
//! - `evpkg verify <archive.evpkg> [--sig <archive.evpkg.sig.json>] [--pubkey <hex>]`
//! - `evpkg repo-build <pkgs_dir> <out_dir> <base_url>`

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use evpkg_spec::{
    AppKind, Capability, DeclarativeSettingItem, DrivingPolicy, EVPKG_SCHEMA_V1, EvpkgManifest,
    REPO_SCHEMA_V1, RepoCatalog, RepoPackageEntry, SignedEnvelope, StoreMetadata,
    generate_ed25519_keypair, sign_payload_ed25519, verify_payload_ed25519,
};
use evuios_scanner::{ScanVerdict, scan_evpkg_archive_bytes};
use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{Builder, Header};

fn build_deterministic_evpkg_bytes(src_dir: &Path) -> Result<Vec<u8>, String> {
    let mut files = Vec::new();
    collect_regular_files(src_dir, src_dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut tar = Builder::new(&mut gz);
        for (rel_path, full_path) in files {
            let data = std::fs::read(&full_path)
                .map_err(|e| format!("failed reading {}: {e}", full_path.display()))?;
            let mut hdr = Header::new_gnu();
            hdr.set_size(data.len() as u64);
            let mode = if rel_path.starts_with("bin/") || rel_path.starts_with("service/") || rel_path.ends_with(".sh") {
                0o755
            } else {
                0o644
            };
            hdr.set_mode(mode);
            hdr.set_mtime(1_735_084_800);
            hdr.set_uid(0);
            hdr.set_gid(0);
            hdr.set_cksum();
            tar.append_data(&mut hdr, &rel_path, &data[..])
                .map_err(|e| format!("tar append {rel_path}: {e}"))?;
        }
        tar.finish().map_err(|e| format!("tar finish: {e}"))?;
    }
    gz.finish().map_err(|e| format!("gzip finish: {e}"))
}

fn collect_regular_files(
    root: &Path,
    cur: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let rd = std::fs::read_dir(cur).map_err(|e| format!("read_dir {}: {e}", cur.display()))?;
    for ent_res in rd {
        let ent = ent_res.map_err(|e| e.to_string())?;
        let name = ent.file_name().to_string_lossy().into_owned();
        // Skip macOS AppleDouble `._*`, `.DS_Store`, and `.git`
        if name == ".DS_Store" || name == ".git" || name.starts_with("._") {
            continue;
        }
        let ft = ent.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            return Err(format!(
                "forbidden symlink '{}' (Tesla /opt/games enforces nosymfollow)",
                ent.path().display()
            ));
        }
        let p = ent.path();
        if ft.is_dir() {
            collect_regular_files(root, &p, out)?;
        } else if ft.is_file() {
            let rel = p
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, p));
        }
    }
    Ok(())
}

fn cmd_keygen(out_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let (seed, pk) = generate_ed25519_keypair().map_err(|e| e.to_string())?;
    let sec_path = out_dir.join("publisher.secret");
    let pub_path = out_dir.join("publisher.pub");
    std::fs::write(&sec_path, hex::encode(seed)).map_err(|e| e.to_string())?;
    std::fs::write(&pub_path, hex::encode(pk)).map_err(|e| e.to_string())?;
    println!("Generated Ed25519 keypair:");
    println!("  Public key  : {} ({})", pub_path.display(), hex::encode(pk));
    println!("  Secret seed : {} (DO NOT COMMIT TO GIT)", sec_path.display());
    Ok(())
}

fn cmd_init(app_id: &str, out_dir: &Path, template: &str) -> Result<(), String> {
    let is_switch = template == "switch";
    let is_service = template == "service";
    let is_external_web = template == "web";
    let pkg_dir = out_dir.join(app_id);
    std::fs::create_dir_all(&pkg_dir).map_err(|e| e.to_string())?;

    let mut caps = BTreeSet::from([Capability::VehicleTelemetryBasic]);
    if is_service {
        caps.insert(Capability::HostUnixService);
    }
    if is_external_web {
        caps.insert(Capability::NetInternet);
    }

    let manifest = EvpkgManifest {
        schema: EVPKG_SCHEMA_V1.into(),
        app_id: app_id.into(),
        name: format!("示例模块 ({app_id})"),
        version: "0.1.0".into(),
        author: "CommunityDeveloper".into(),
        summary: "基于 EvuiOS SDK 构建的车规级独立隔离应用".into(),
        category: if is_switch { "system".into() } else { "tools".into() },
        kind: if is_switch { AppKind::SystemSwitch } else { AppKind::WebApp },
        driving_policy: DrivingPolicy::AllowInDrive,
        provides_slot: None,
        capabilities: caps,
        egress_domains: if is_external_web { vec!["*.example.com".into()] } else { vec![] },
        entry_url: if is_switch {
            None
        } else if is_external_web {
            Some("https://example.com/".into())
        } else {
            Some("local://index.html".into())
        },
        required_entitlement: None,
        declarative_ui: vec![DeclarativeSettingItem::Toggle {
            key: "auto_night_contrast".into(),
            title: "夜间高对比度护眼增强".into(),
            subtitle: "由 EvuiOS 原厂级声明式设置引擎自动渲染".into(),
            default_value: true,
        }],
        store: StoreMetadata::default(),
        theme_tokens: None,
    };
    manifest
        .validate(app_id.starts_with("evui."))
        .map_err(|e| e.to_string())?;

    std::fs::write(
        pkg_dir.join("evpkg.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .map_err(|e| e.to_string())?;

    if !is_switch && !is_external_web {
        std::fs::create_dir_all(pkg_dir.join("http")).map_err(|e| e.to_string())?;
        let html = format!(
            r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <title>{app_id}</title>
  <link rel="stylesheet" href="/sdk/tesla-v12-oem.css" />
</head>
<body style="padding:28px;">
  <div class="evui-oem-card">
    <h2 style="margin:0 0 8px 0;">{app_id}</h2>
    <p style="margin:0;color:var(--evui-muted);">自动继承 Tesla V12 原厂日夜主题与 ≥64px 盲操触控规范</p>
  </div>
  <script src="/sdk/evuios-bridge.js"></script>
</body>
</html>
"#
        );
        std::fs::write(pkg_dir.join("http/index.html"), html).map_err(|e| e.to_string())?;
    }

    if is_service {
        std::fs::create_dir_all(pkg_dir.join("scripts")).map_err(|e| e.to_string())?;
        let svc = "#!/bin/sh\n# Runs inside EvuiOS 256MB kernel sandbox; bind $EVUIOS_SOCKET for private RPC\nwhile true; do sleep 30; done\n";
        std::fs::write(pkg_dir.join("scripts/service.sh"), svc).map_err(|e| e.to_string())?;
    }

    println!("Initialized EvuiOS package scaffold ({template}) at {}", pkg_dir.display());
    Ok(())
}

fn cmd_lint(src_dir: &Path) -> Result<(), String> {
    let bytes = build_deterministic_evpkg_bytes(src_dir)?;
    let raw_manifest = std::fs::read(src_dir.join("evpkg.json"))
        .map_err(|e| format!("missing evpkg.json: {e}"))?;
    let m: EvpkgManifest = serde_json::from_slice(&raw_manifest).map_err(|e| e.to_string())?;
    let is_official = m.app_id.starts_with("evui.");
    let (_, report) = scan_evpkg_archive_bytes(&bytes, is_official)?;

    println!(
        "EvuiOS 5-Gate Security Report for {} -> {:?}",
        report.app_id, report.verdict
    );
    for f in &report.findings {
        println!("  [Gate {} | {:?} | {}] {}", f.gate, f.severity, f.rule_id, f.message_zh);
    }
    if report.verdict == ScanVerdict::BlockedRed {
        return Err("package blocked by EvuiOS local security scanner".into());
    }
    Ok(())
}

fn cmd_pack(src_dir: &Path, out_dir: &Path, key_file: Option<&Path>) -> Result<(), String> {
    let bytes = build_deterministic_evpkg_bytes(src_dir)?;
    let raw_manifest = std::fs::read(src_dir.join("evpkg.json")).map_err(|e| e.to_string())?;
    let m: EvpkgManifest = serde_json::from_slice(&raw_manifest).map_err(|e| e.to_string())?;
    let (_, report) = scan_evpkg_archive_bytes(&bytes, m.app_id.starts_with("evui."))?;
    if report.verdict == ScanVerdict::BlockedRed {
        for f in &report.findings {
            eprintln!("  [BLOCKED {}] {}", f.rule_id, f.message_zh);
        }
        return Err("refusing to pack package failing 5-Gate Security Audit".into());
    }

    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let pkg_filename = format!("{}-{}.evpkg", m.app_id, m.version);
    let pkg_path = out_dir.join(&pkg_filename);
    std::fs::write(&pkg_path, &bytes).map_err(|e| e.to_string())?;
    println!("Packed {} ({} bytes, verdict={:?})", pkg_path.display(), bytes.len(), report.verdict);

    if let Some(kf) = key_file {
        let hex_str = std::fs::read_to_string(kf).map_err(|e| e.to_string())?;
        let seed_vec = hex::decode(hex_str.trim()).map_err(|_| "invalid secret key hex")?;
        let seed: [u8; 32] = seed_vec.try_into().map_err(|_| "secret seed must be 32 bytes")?;
        let env = sign_payload_ed25519(&seed, &bytes);
        let sig_path = out_dir.join(format!("{pkg_filename}.sig.json"));
        std::fs::write(&sig_path, serde_json::to_vec_pretty(&env).unwrap())
            .map_err(|e| e.to_string())?;
        println!("Signed Ed25519 envelope -> {}", sig_path.display());
    }
    Ok(())
}

fn cmd_verify(pkg_path: &Path, sig_path: Option<&Path>, pubkey_hex: Option<&str>) -> Result<(), String> {
    let bytes = std::fs::read(pkg_path).map_err(|e| e.to_string())?;
    if let Some(sp) = sig_path {
        let raw_sig = std::fs::read(sp).map_err(|e| e.to_string())?;
        let env: SignedEnvelope = serde_json::from_slice(&raw_sig).map_err(|e| e.to_string())?;
        verify_payload_ed25519(&bytes, &env, pubkey_hex).map_err(|e| e.to_string())?;
        println!("Ed25519 signature OK (publisher={})", env.publisher_pubkey_hex);
    }
    let (m, report) = scan_evpkg_archive_bytes(&bytes, true)?;
    println!("5-Gate Local Security Scan: app={} version={} verdict={:?}", m.app_id, m.version, report.verdict);
    if report.verdict == ScanVerdict::BlockedRed {
        return Err("5-Gate security verification failed".into());
    }
    Ok(())
}

fn cmd_repo_build(
    pkgs_dir: &Path,
    out_dir: &Path,
    base_url: &str,
    repo_id: &str,
    repo_name: &str,
) -> Result<(), String> {
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    let mut dir_items: Vec<PathBuf> = std::fs::read_dir(pkgs_dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .collect();
    dir_items.sort();

    for path in dir_items {
        if path.extension().and_then(|e| e.to_str()) != Some("evpkg") {
            continue;
        }
        let fname = path.file_name().unwrap().to_string_lossy().into_owned();
        let sig_file = pkgs_dir.join(format!("{fname}.sig.json"));
        if !sig_file.exists() {
            return Err(format!("missing Ed25519 signature file for {fname}"));
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        let env: SignedEnvelope =
            serde_json::from_slice(&std::fs::read(&sig_file).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        verify_payload_ed25519(&bytes, &env, None).map_err(|e| e.to_string())?;
        let (manifest, report) =
            scan_evpkg_archive_bytes(&bytes, fname.starts_with("evui."))?;
        if report.verdict == ScanVerdict::BlockedRed {
            return Err(format!("refusing to index malicious package {fname}"));
        }
        let dest = out_dir.join(&fname);
        if path != dest {
            std::fs::copy(&path, &dest).map_err(|e| e.to_string())?;
        }
        let dl_url = if base_url == "." || base_url.is_empty() {
            fname.clone()
        } else {
            format!("{}/{}", base_url.trim_end_matches('/'), fname)
        };
        entries.push(RepoPackageEntry {
            manifest,
            download_url: dl_url,
            size_bytes: bytes.len() as u64,
            signature: env,
        });
    }

    let catalog = RepoCatalog {
        schema: REPO_SCHEMA_V1.into(),
        repo_id: repo_id.into(),
        repo_name: repo_name.into(),
        generated_at: "2026-12-25T18:15:00Z".into(),
        packages: entries,
    };
    let raw = serde_json::to_vec_pretty(&catalog).unwrap();
    let repo_json_path = out_dir.join("repo.json");
    std::fs::write(&repo_json_path, &raw).map_err(|e| e.to_string())?;
    std::fs::write(out_dir.join("catalog.json"), &raw).map_err(|e| e.to_string())?;
    println!("Built signed EvuiOS repository index -> {}", repo_json_path.display());
    Ok(())
}

fn print_usage() {
    eprintln!(
        "evpkg {} - EvuiOS Open-Source Package & Security Audit CLI (MIT)\n\
         Usage:\n\
         \x20 evpkg keygen <out_dir>\n\
         \x20 evpkg init <publisher.app> <out_dir> [--switch]\n\
         \x20 evpkg lint <pkg_src_dir>\n\
         \x20 evpkg pack <pkg_src_dir> <out_dir> [--key <publisher.secret>]\n\
         \x20 evpkg verify <archive.evpkg> [--sig <sig.json>] [--pubkey <hex>]\n\
         \x20 evpkg repo-build <pkgs_dir> <out_dir> <base_url>",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print_usage();
        return;
    }
    if args[0] == "--version" || args[0] == "-V" {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let res = match args[0].as_str() {
        "keygen" if args.len() >= 2 => cmd_keygen(Path::new(&args[1])),
        "init" if args.len() >= 3 => {
            let tpl = if args.iter().any(|a| a == "--switch") {
                "switch"
            } else {
                args.iter()
                    .position(|a| a == "--template")
                    .and_then(|i| args.get(i + 1))
                    .map(|s| s.as_str())
                    .unwrap_or("offline")
            };
            cmd_init(&args[1], Path::new(&args[2]), tpl)
        }
        "lint" if args.len() >= 2 => cmd_lint(Path::new(&args[1])),
        "pack" if args.len() >= 3 => {
            let key_pos = args.iter().position(|a| a == "--key");
            let kf = key_pos.and_then(|i| args.get(i + 1)).map(Path::new);
            cmd_pack(Path::new(&args[1]), Path::new(&args[2]), kf)
        }
        "verify" if args.len() >= 2 => {
            let sig = args
                .iter()
                .position(|a| a == "--sig")
                .and_then(|i| args.get(i + 1))
                .map(Path::new);
            let pk = args
                .iter()
                .position(|a| a == "--pubkey")
                .and_then(|i| args.get(i + 1))
                .map(|s| s.as_str());
            cmd_verify(Path::new(&args[1]), sig, pk)
        }
        "repo-build" if args.len() >= 4 => {
            let rid = args
                .iter()
                .position(|a| a == "--repo-id")
                .and_then(|i| args.get(i + 1))
                .map(|s| s.as_str())
                .unwrap_or("community-repo");
            let rname = args
                .iter()
                .position(|a| a == "--repo-name")
                .and_then(|i| args.get(i + 1))
                .map(|s| s.as_str())
                .unwrap_or("EvuiOS Community Repository");
            cmd_repo_build(Path::new(&args[1]), Path::new(&args[2]), &args[3], rid, rname)
        }
        _ => {
            print_usage();
            std::process::exit(2);
        }
    };

    if let Err(e) = res {
        eprintln!("ERROR: {e}");
        std::process::exit(1);
    }
}
