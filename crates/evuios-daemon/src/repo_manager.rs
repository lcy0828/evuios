//! Online & Offline Repository Subscription Manager (`repo.json`), Cryptographic SHA-256 + Ed25519
//! Package Downloader, SSRF / Local-File Containment Guard, and SemVer Hot-Upgrade Resolver.

use std::path::{Component, Path, PathBuf};
use std::process::Command;

use evpkg_spec::{RepoCatalog, RepoPackageEntry, verify_payload_ed25519};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const MAX_REMOTE_FETCH_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubscribedRepoRecord {
    pub url: String,
    pub repo_id: String,
    pub repo_name: String,
    pub publisher_pubkey_hex: String,
    pub package_count: usize,
    pub is_official: bool,
    pub last_synced_epoch_s: u64,
}

/// Compare two version strings (`1.1.0` vs `1.0.0`); returns `true` iff `candidate > installed`.
pub fn is_newer_version(installed: &str, candidate: &str) -> bool {
    match (Version::parse(installed.trim()), Version::parse(candidate.trim())) {
        (Ok(cur), Ok(cand)) => cand > cur,
        _ => candidate.trim() != installed.trim() && candidate.trim() > installed.trim(),
    }
}

/// Resolve a relative `download_url` in `repo.json` against the `repo.json` base URL.
/// Prevents remote `http(s)://` catalogs from downgrading/redirecting `download_url` to `file://` or `/...`.
pub fn resolve_package_url(repo_url: &str, download_url: &str) -> Result<String, String> {
    let repo_is_local = repo_url.starts_with("file://") || repo_url.starts_with('/');
    if download_url.starts_with("file://") || download_url.starts_with('/') {
        if !repo_is_local {
            return Err("安全拦截：远端在线软件源严禁引用车机本地 file:// 路径".into());
        }
        return Ok(download_url.to_owned());
    }
    if download_url.starts_with("http://") || download_url.starts_with("https://") {
        return Ok(download_url.to_owned());
    }
    if let Some((base, _)) = repo_url.rsplit_once('/') {
        Ok(format!("{base}/{}", download_url.trim_start_matches("./")))
    } else {
        Ok(download_url.to_owned())
    }
}

fn validate_local_repo_file_path(raw_path: &str, store_root: Option<&Path>) -> Result<PathBuf, String> {
    let p = Path::new(raw_path);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("安全拦截：禁止本地软件源路径包含 .. 越界".into());
    }
    let canon = std::fs::canonicalize(p)
        .map_err(|e| format!("本地软件源文件不存在或无法访问 ({raw_path}): {e}"))?;

    let mut allowed_roots: Vec<PathBuf> = vec![
        PathBuf::from("/mnt/usb"),
        PathBuf::from("/mnt/media"),
        PathBuf::from("/media"),
        PathBuf::from("/run/media"),
    ];
    if let Some(sr) = store_root {
        allowed_roots.push(sr.join("local-repos"));
    }
    if let Ok(extra) = std::env::var("EVUIOS_ALLOW_LOCAL_REPO_DIR")
        && !extra.trim().is_empty()
    {
        allowed_roots.push(PathBuf::from(extra.trim()));
    }

    let permitted = allowed_roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|cr| canon.starts_with(&cr))
            .unwrap_or_else(|_| canon.starts_with(root))
    });
    if !permitted {
        return Err(format!(
            "安全策略拦截：本地文件源仅允许访问 local-repos 或外接 U 盘目录 (拒绝读取 {})",
            canon.display()
        ));
    }
    Ok(canon)
}

fn reject_forbidden_internal_host(host: &str) -> Result<(), String> {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty()
        || h.starts_with("192.168.90.")
        || h.starts_with("169.254.")
        || h == "0.0.0.0"
    {
        return Err(format!("安全防火墙拦截：严禁软件源访问车内网关或链路本地地址 '{h}'"));
    }
    Ok(())
}

/// Fetch raw bytes from validated `file://` (whitelisted directories only), `http://`, or `https://`.
pub async fn fetch_url_bytes(url: &str, store_root: Option<&Path>) -> Result<Vec<u8>, String> {
    if let Some(local) = url.strip_prefix("file://") {
        let safe_path = validate_local_repo_file_path(local, store_root)?;
        return std::fs::read(&safe_path)
            .map_err(|e| format!("读取本地源失败 ({}): {e}", safe_path.display()));
    }
    if url.starts_with('/') {
        let safe_path = validate_local_repo_file_path(url, store_root)?;
        return std::fs::read(&safe_path)
            .map_err(|e| format!("读取本地源失败 ({}): {e}", safe_path.display()));
    }
    if let Some(rest) = url.strip_prefix("http://") {
        return fetch_plain_http(rest).await;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or("").split(':').next().unwrap_or("");
        reject_forbidden_internal_host(host)?;
        let url_owned = url.to_owned();
        return tokio::task::spawn_blocking(move || {
            let out = Command::new("curl")
                .args([
                    "-fsSL",
                    "--proto",
                    "=https",
                    "--max-redirs",
                    "3",
                    "--connect-timeout",
                    "8",
                    "--max-time",
                    "30",
                    "--max-filesize",
                    "33554432",
                    &url_owned,
                ])
                .output()
                .map_err(|e| format!("HTTPS 下载器启动失败: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "HTTPS 拉取失败 ({}): {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            if out.stdout.len() > MAX_REMOTE_FETCH_BYTES {
                return Err("远端包体积超过 32MB 安全上限".into());
            }
            Ok(out.stdout)
        })
        .await
        .map_err(|e| format!("下载任务异常: {e}"))?;
    }
    Err(format!("不支持的软件源协议: {url}"))
}

async fn fetch_plain_http(rest: &str) -> Result<Vec<u8>, String> {
    let (host_port, path_part) = match rest.split_once('/') {
        Some((hp, p)) => (hp, format!("/{p}")),
        None => (rest, "/".to_owned()),
    };
    let host_header = host_port.split(':').next().unwrap_or(host_port);
    reject_forbidden_internal_host(host_header)?;

    let connect_addr = if host_port.contains(':') {
        host_port.to_owned()
    } else {
        format!("{host_port}:80")
    };

    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        TcpStream::connect(&connect_addr),
    )
    .await
    .map_err(|_| format!("连接软件源超时 ({connect_addr})"))?
    .map_err(|e| format!("连接软件源失败 ({connect_addr}): {e}"))?;

    let req = format!(
        "GET {path_part} HTTP/1.0\r\nHost: {host_header}\r\nUser-Agent: EvuiOS/0.2\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("发送请求失败: {e}"))?;

    let mut raw = Vec::with_capacity(16 * 1024);
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("读取响应失败: {e}"))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > MAX_REMOTE_FETCH_BYTES + 16384 {
            return Err("响应超过 32MB 安全上限".into());
        }
    }

    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("无效的 HTTP 响应头".into());
    };
    let hdr_text = String::from_utf8_lossy(&raw[..hdr_end]);
    let status_line = hdr_text.lines().next().unwrap_or("");
    if !status_line.contains(" 200 ") {
        return Err(format!("软件源返回非 200 状态: {status_line}"));
    }
    Ok(raw[hdr_end + 4..].to_vec())
}

/// Fetch and parse a remote or whitelisted local `repo.json` catalog.
pub async fn fetch_repo_catalog(repo_url: &str, store_root: Option<&Path>) -> Result<RepoCatalog, String> {
    let bytes = fetch_url_bytes(repo_url, store_root).await?;
    serde_json::from_slice::<RepoCatalog>(&bytes)
        .map_err(|e| format!("解析 repo.json 失败 ({repo_url}): {e}"))
}

/// Download a `.evpkg` entry from a `RepoCatalog` and verify both its SHA-256 digest
/// and its Ed25519 publisher signature before passing it to the 5-Gate Malware Scanner.
pub async fn download_and_verify_repo_package(
    repo_url: &str,
    publisher_pubkey_hex: &str,
    entry: &RepoPackageEntry,
    store_root: Option<&Path>,
) -> Result<Vec<u8>, String> {
    let pkg_url = resolve_package_url(repo_url, &entry.download_url)?;
    let bytes = fetch_url_bytes(&pkg_url, store_root).await?;

    let actual_sha = hex::encode(Sha256::digest(&bytes));
    if !actual_sha.eq_ignore_ascii_case(entry.signature.sha256_hex.trim()) {
        return Err(format!(
            "软件包 SHA-256 摘要不匹配（期望 {}，实际 {}），已阻断防篡改",
            entry.signature.sha256_hex, actual_sha
        ));
    }

    let expected_pin = if publisher_pubkey_hex.trim().is_empty() {
        None
    } else {
        Some(publisher_pubkey_hex.trim())
    };
    verify_payload_ed25519(&bytes, &entry.signature, expected_pin)
        .map_err(|e| format!("软件包 Ed25519 签名校验失败: {e}"))?;

    Ok(bytes)
}
