//! Offline ISO-18004 SVG QR Code Generator & Mobile "Phone Pocket Remote" H5 Control Page.
//!
//! Enables 100% underground-garage offline QR code rendering on the Tesla 15.4" display,
//! and serves a responsive mobile H5 control panel (`GET /pocket/<token>`) so the owner
//! never has to type long URLs, Tailscale Auth Keys, Cookies, or Repository URLs on the car screen.

use qrcodegen::{QrCode, QrCodeEcc};

/// Render any text or URL into a crisp, high-contrast SVG QR code completely offline.
pub fn render_qr_svg(payload: &str, border: i32) -> String {
    let Ok(qr) = QrCode::encode_text(payload, QrCodeEcc::Medium) else {
        return r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="100" height="100" fill="#fff"/></svg>"##.into();
    };
    let size = qr.size();
    let dim = size + border * 2;
    let mut path_d = String::with_capacity((size * size) as usize * 8);

    for y in 0..size {
        for x in 0..size {
            if qr.get_module(x, y) {
                let px = x + border;
                let py = y + border;
                path_d.push_str(&format!("M{px},{py}h1v1h-1z"));
            }
        }
    }

    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {dim} {dim}" shape-rendering="crispEdges" style="width:188px;height:188px;border-radius:14px;background:#FFFFFF;display:block;"><rect width="100%" height="100%" fill="#FFFFFF"/><path d="{path_d}" fill="#111214"/></svg>"##
    )
}

/// Detect the car's reachable LAN / SoftAP IPv4 address (`192.168.49.1` SoftAP or Wi-Fi/Tailscale IP)
/// so the QR code opens directly on the owner's phone.
pub fn detect_pocket_base_url(bind_port: u16) -> String {
    if let Ok(explicit) = std::env::var("EVUIOS_POCKET_BASE_URL")
        && !explicit.trim().is_empty()
    {
        return explicit.trim_end_matches('/').to_owned();
    }
    // Probe preferred non-loopback IPv4 address via UDP socket connect trick (0 packets sent)
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0")
        && sock.connect("192.168.49.2:80").is_ok()
        && let Ok(local) = sock.local_addr()
        && !local.ip().is_loopback()
    {
        return format!("http://{}:{bind_port}", local.ip());
    }
    format!("http://192.168.49.1:{bind_port}")
}

/// Constant-time token equality check for `/pocket/<token>` endpoints.
pub fn verify_pocket_token(expected: &str, candidate: &str) -> bool {
    if expected.is_empty() || expected.len() != candidate.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.bytes().zip(candidate.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Render the full Mobile Phone Pocket Remote H5 application (`GET /pocket/<token>`).
pub fn render_mobile_pocket_html(token: &str, installed_app_ids: &[String]) -> String {
    let options_html: String = installed_app_ids
        .iter()
        .map(|id| format!(r#"<option value="{id}">{id}</option>"#))
        .collect();

    format!(
        r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no" />
<title>EvuiOS 手机免打字遥控器</title>
<style>
  :root {{ --bg:#111214; --card:#1C1E22; --border:rgba(255,255,255,0.1); --text:#F4F4F6; --muted:#9CA3AF; --primary:#3E6AE1; --ok:#22C55E; --warn:#F59E0B; --err:#EF4444; }}
  * {{ box-sizing:border-box; }}
  body {{ margin:0; padding:18px; background:var(--bg); color:var(--text); font-family:-apple-system,BlinkMacSystemFont,"PingFang SC",sans-serif; }}
  h1 {{ font-size:21px; margin:0 0 4px 0; }}
  .sub {{ font-size:13px; color:var(--muted); margin-bottom:18px; }}
  .card {{ background:var(--card); border:1px solid var(--border); border-radius:18px; padding:16px; margin-bottom:14px; }}
  .card h2 {{ font-size:16px; margin:0 0 10px 0; }}
  input, select, textarea {{
    width:100%; padding:12px 14px; border-radius:12px; border:1px solid var(--border);
    background:#131518; color:var(--text); font-size:15px; margin-bottom:10px; outline:none;
  }}
  button {{
    width:100%; min-height:48px; border-radius:12px; border:0; background:var(--primary);
    color:#fff; font-size:16px; font-weight:600; cursor:pointer;
  }}
  button:active {{ opacity:0.88; }}
  .toast {{ padding:12px 14px; border-radius:12px; font-size:14px; margin-bottom:14px; display:none; line-height:1.5; word-break:break-all; }}
</style>
</head>
<body>
  <h1>EvuiOS 手机口袋遥控器</h1>
  <div class="sub">已加密连接当前特斯拉车机 · 免车屏打字秒传</div>
  <div id="toast" class="toast"></div>

  <div class="card">
    <h2>1. 投送网页 / 视频链接到车屏</h2>
    <input id="push-url" type="url" placeholder="粘贴 https:// 网址（B站/播客/NAS面板等）" />
    <button onclick="pushUrl()">立即在车机全屏打开</button>
  </div>

  <div class="card">
    <h2>2. 注入应用密钥 / 配置（免车屏输入）</h2>
    <select id="cfg-app">{options_html}</select>
    <input id="cfg-key" type="text" value="auth_key" placeholder="配置键名（如 auth_key / cookie）" />
    <textarea id="cfg-val" rows="2" placeholder="粘贴 Tailscale AuthKey 或令牌..."></textarea>
    <button onclick="pushConfig()">写入车机持久化配置</button>
  </div>

  <div class="card">
    <h2>3. 订阅第三方开源社区源 (repo.json)</h2>
    <input id="repo-url" type="url" placeholder="https://example.com/evuios/repo.json" />
    <button onclick="addRepo()">添加并同步软件源</button>
  </div>

  <div class="card">
    <h2>4. 手机本地直传 .evpkg 安装（过 5 道本地安检）</h2>
    <input id="pkg-file" type="file" accept=".evpkg,.gz" />
    <button onclick="uploadPkg()">上传并执行车机 5 道安检安装</button>
  </div>

  <div class="card">
    <h2>5. 地库纯离线导入 EVUI Pro 权益证书</h2>
    <textarea id="cert-json" rows="3" placeholder="粘贴手机扫码页签发的 Ed25519 离线权益证书 JSON..."></textarea>
    <button onclick="importOfflineCert()">离线验签并激活车机 Pro 权益</button>
  </div>

<script>
  const TOKEN = "{token}";
  function showToast(msg, ok) {{
    const el = document.getElementById('toast');
    el.style.display = 'block';
    el.style.background = ok ? 'rgba(34,197,94,0.16)' : 'rgba(239,68,68,0.18)';
    el.style.border = '1px solid ' + (ok ? '#22C55E' : '#EF4444');
    el.textContent = msg;
  }}

  async function api(path, body) {{
    const res = await fetch(path, {{
      method: 'POST',
      headers: {{ 'Content-Type': 'application/json', 'X-EvuiOS-Pocket-Token': TOKEN }},
      body: JSON.stringify(body)
    }});
    const data = await res.json().catch(() => ({{}}));
    return {{ status: res.status, ok: res.ok, data }};
  }}

  async function pushUrl() {{
    const url = document.getElementById('push-url').value.trim();
    if (!url) return showToast('请先粘贴网址', false);
    const r = await api('/api/v1/pocket/push-url', {{ token: TOKEN, url }});
    showToast(r.ok ? '已投送到车机屏幕！' : ('投送失败: ' + JSON.stringify(r.data)), r.ok);
  }}

  async function pushConfig() {{
    const app_id = document.getElementById('cfg-app').value;
    const key = document.getElementById('cfg-key').value.trim();
    const value = document.getElementById('cfg-val').value.trim();
    if (!app_id || !key) return showToast('请选择应用并填写配置项', false);
    const patch = {{}};
    patch[key] = value;
    const r = await api('/api/v1/app-config', {{ app_id, values: patch }});
    showToast(r.ok ? ('已写入 ' + app_id + ' 配置！') : '写入失败', r.ok);
  }}

  async function addRepo() {{
    const url = document.getElementById('repo-url').value.trim();
    if (!url) return showToast('请输入 repo.json 地址', false);
    const r = await api('/api/v1/repos/add', {{ url }});
    showToast(r.ok ? ('已同步软件源：发现 ' + (r.data.synced_packages || 0) + ' 款应用') : ('源同步失败: ' + (r.data.error || '')), r.ok);
  }}

  async function uploadPkg() {{
    const f = document.getElementById('pkg-file').files[0];
    if (!f) return showToast('请先选择 .evpkg 文件', false);
    const buf = new Uint8Array(await f.arrayBuffer());
    let hex = '';
    for (let i = 0; i < buf.length; i++) hex += buf[i].toString(16).padStart(2, '0');
    let r = await api('/api/v1/install-evpkg', {{ archive_hex: hex, owner_confirmed: false }});
    if (r.status === 202 && r.data.report) {{
      const msg = (r.data.report.findings || []).map(x => x.message_zh).join('；') || '第三方社区包权限确认';
      if (confirm('车机 5 道安检黄色提示：\n' + msg + '\n\n确认授权安装到车机吗？')) {{
        r = await api('/api/v1/install-evpkg', {{ archive_hex: hex, owner_confirmed: true }});
      }} else {{
        return showToast('已取消安装', false);
      }}
    }}
    if (r.ok && r.data.installed) {{
      showToast('安装成功！车机应用中心已实时生效（0 次重启）', true);
    }} else {{
      const reason = (r.data.report && r.data.report.findings) ? r.data.report.findings.map(x => x.message_zh).join('；') : JSON.stringify(r.data);
      showToast('车机 5 道安检拦截：' + reason, false);
    }}
  }}

  async function importOfflineCert() {{
    const raw = document.getElementById('cert-json').value.trim();
    if (!raw) return showToast('请先粘贴离线权益证书 JSON', false);
    let parsed;
    try {{
      parsed = JSON.parse(raw);
    }} catch (_) {{
      return showToast('JSON 格式有误，请粘贴完整的离线证书内容', false);
    }}
    const r = await api('/api/v1/account/import-cert', parsed);
    if (r.ok) {{
      showToast('Ed25519 离线验签通过！车机 EVUI Pro 权益已激活并落盘持久化。', true);
    }} else {{
      showToast('证书验签未通过：' + (r.data.error || JSON.stringify(r.data)), false);
    }}
  }}
</script>
</body>
</html>
"##
    )
}
