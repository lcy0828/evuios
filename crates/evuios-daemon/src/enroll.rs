//! Temporary owner setup. An existing root SSH connection authorizes its own
//! Tailscale address once. This is not a car view and cannot change SSH or vehicle grants.
use std::fs;
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use evpkg_spec::{Cap, Grant};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::core::Core;
use crate::http::Request;
use crate::privacy::{self, Way};
use crate::session::random_hex;

const EXPIRED: &str =
    "请在发起设置的电脑上打开。授权仅一次，30 分钟内有效，过期请重新运行 evuios.sh pair";
const UNAVAILABLE: &str = "车上的远程服务还没有就绪，请稍后重试";
const REMOTE: &str = "evui.remote";
const SENTRY: &str = "evui.sentry-viewer";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choices {
    current_passcode: String,
    screen: bool,
    camera: bool,
    connect: bool,
}

fn belongs(file: &Path, peer: IpAddr, dest: IpAddr) -> bool {
    let Ok(m) = fs::symlink_metadata(file) else {
        return false;
    };
    if !(m.is_file()
        && m.uid() == 0
        && m.mode() & 0o077 == 0
        && m.len() < 128
        && m.modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(1800)))
    {
        return false;
    }
    let Ok(raw) = fs::read_to_string(file) else {
        return false;
    };
    let mut parts = raw.split_whitespace();
    let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    a.parse::<IpAddr>().ok().map(|ip| ip.to_canonical()) == Some(peer.to_canonical())
        && b.parse::<IpAddr>().ok().map(|ip| ip.to_canonical()) == Some(dest.to_canonical())
}

fn addresses(req: &Request, way: Way) -> Option<(IpAddr, IpAddr)> {
    let Way::Remote(peer) = way else { return None };
    let host_raw = req.host();
    let host_ip = host_raw
        .strip_prefix('[')
        .and_then(|s| s.split(']').next())
        .unwrap_or(&host_raw);
    let dest = host_ip.parse::<IpAddr>().ok()?;
    if !privacy::may_choose(way, &req.headers)
        || !privacy::may_knock(dest)
        || privacy::is_this_car(dest)
        || peer == dest
    {
        return None;
    }
    let host = req.header("host")?;
    let origin = req.header("origin")?;
    if origin != format!("http://{host}") && origin != format!("https://{host}") {
        return None;
    }
    Some((peer, dest))
}

pub async fn setup(
    core: &Arc<Core>,
    req: &Request,
    way: Way,
    params: Value,
) -> Result<Value, String> {
    let (peer, dest) = addresses(req, way).ok_or(EXPIRED)?;
    let path = core.cfg.run_root.join("owner-pair");
    if !belongs(&path, peer, dest) {
        return Err(EXPIRED.into());
    }
    if !core.preinstalled.upgrade_channel(REMOTE)
        || !core.apps.get(REMOTE).is_some_and(|a| a.official)
    {
        return Err(UNAVAILABLE.into());
    }
    if params == json!({"check": true}) {
        return Ok(json!({"ready":true}));
    }
    let opts = serde_json::from_value::<Choices>(params).map_err(|_| "请检查设置选项")?;
    if !(opts.camera || opts.connect || opts.screen) {
        return Err("请至少选择一项".into());
    }
    if opts.camera && !core.apps.get(SENTRY).is_some_and(|a| a.official) {
        return Err("请先安装官方哨兵记录仪".into());
    }
    let c = core.clone();
    let password = opts.current_passcode;
    let cfg = tokio::task::spawn_blocking(move || privacy::confirm_setup(&c, way, &password))
        .await
        .map_err(|_| "验证失败")??;
    let socket = core.cfg.run_root.join("channel-evui.remote/door.sock");
    let channel = if opts.connect || opts.screen {
        Some(UnixStream::connect(socket).await.map_err(|_| UNAVAILABLE)?)
    } else {
        None
    };
    // Consume by atomic rename; simultaneous requests cannot share the approval.
    let claimed = core
        .cfg
        .run_root
        .join(format!("owner-pair-{}", random_hex::<12>()));
    fs::rename(&path, &claimed).map_err(|_| EXPIRED)?;
    let allowed = belongs(&claimed, peer, dest);
    let _ = fs::remove_file(claimed);
    if !allowed
        || core.privacy_cfg.read(|now| {
            now.passcode_hash_hex != cfg.passcode_hash_hex || !now.remote_access_enabled
        })
    {
        return Err(EXPIRED.into());
    }
    core.audit(
        "evuios",
        None,
        "system",
        &format!(
            "使用一次性远程设置（{peer} {dest}），连接 {}，看屏幕 {}，摄像头 {}",
            opts.connect, opts.screen, opts.camera
        ),
    );
    let mut result = json!({"phase":"saved"});
    if let Some(s) = channel {
        let body = json!({"screen":opts.screen,"connect":opts.connect}).to_string();
        result = tokio::time::timeout(Duration::from_secs(20), apply(s, body))
            .await
            .map_err(|_| "等待远程服务超时，请先查看使用记录")?
            .map_err(|_| "没有收到设置结果，请先查看使用记录")?;
        if let Some(message) = result["error"]["message"].as_str() {
            return Err(message.to_owned());
        }
    }
    if opts.camera {
        if !matches!(
            core.grant(SENTRY, Cap::CameraLive),
            Grant::Always | Grant::WhileUsing
        ) {
            core.set_grant(SENTRY, Cap::CameraLive, Grant::WhileUsing)
                .map_err(|e| e.message)?;
        }
        let enabled = core
            .privacy_cfg
            .change(|now| {
                if now.passcode_hash_hex != cfg.passcode_hash_hex || !now.remote_access_enabled {
                    return false;
                }
                now.remote_camera = true;
                true
            })
            .map_err(|_| "无法保存摄像头设置")?;
        if !enabled {
            return Err("隐私设置已改变，未开启远程摄像头".into());
        }
        privacy::write_summary(core);
    }
    crate::notices::show(
        core,
        "evuios",
        "owner-pair",
        "已使用一次性远程设置。可在「隐私与远程」和「远程」查看与停用。",
        "warning",
    );
    Ok(result)
}

// The private channel never receives a password, an arbitrary route or client headers.
async fn apply(mut s: UnixStream, body: String) -> std::io::Result<Value> {
    let request = format!(
        "POST /enroll HTTP/1.1\r\nHost: channel\r\nConnection: close\r\nX-EvuiOS-Setup: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(request.as_bytes()).await?;
    let mut from = BufReader::new(s);
    let head = crate::exchange::read_head(&mut from).await?;
    let mut response = vec![];
    from.take(4096).read_to_end(&mut response).await?;
    let v: Value = serde_json::from_slice(&response)?;
    if (head.status != 200 || !v["phase"].is_string()) && !v["error"]["message"].is_string() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(v)
}
