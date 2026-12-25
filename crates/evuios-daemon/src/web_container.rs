//! Borderless `tesla-chromium` App-Window Manager & Car-Grade Extension Injector.
//!
//! Solves `X-Frame-Options: DENY` / `CSP frame-ancestors` on major external web apps
//! (Bilibili, Amap, NetEase Music, QQ Music, YouTube) by:
//! 1. Generating an unpacked Chromium extension (`<run_root>/chromium-ext/`) that injects:
//!    - Tesla V12 OEM high-contrast touch targets + floating "← 返回 EvuiOS" blind-touch pill
//!    - Live day/night theme sync from `http://127.0.0.1:49600/api/v1/telemetry-cors`
//!    - Automatic D-gear `<video>` pause & anti-distraction safety shield for `park_only_video` apps
//!    - Physical steering-wheel scroll-wheel media prev/next/play-pause event dispatch
//! 2. Spawning borderless `tesla-chromium --app=<url>` with per-app persistent login profile
//!    (`<store_root>/data/<app_id>/browser-profile`) so cookies survive reboots and Tesla OTAs.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use evpkg_spec::{DrivingPolicy, EvpkgManifest};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveExternalWindow {
    pub app_id: String,
    pub url: String,
    pub pid: Option<u32>,
    pub driving_policy: DrivingPolicy,
    pub mode: String, // "native_kiosk" | "fallback_url"
}

pub struct WebWindowManager {
    active_child: Option<(ActiveExternalWindow, Child)>,
    ext_dir: PathBuf,
}

impl WebWindowManager {
    pub fn new(run_root: &Path, daemon_bind_port: u16) -> Self {
        let ext_dir = run_root.join("chromium-ext");
        let _ = materialize_car_grade_extension(&ext_dir, daemon_bind_port);
        Self {
            active_child: None,
            ext_dir,
        }
    }

    pub fn extension_dir(&self) -> &Path {
        &self.ext_dir
    }

    pub fn active_window(&mut self) -> Option<ActiveExternalWindow> {
        if let Some((_, child)) = &mut self.active_child
            && let Ok(Some(_)) = child.try_wait()
        {
            self.active_child = None;
        }
        self.active_child.as_ref().map(|(meta, _)| meta.clone())
    }

    /// Launch an external WebApp in borderless car-grade `tesla-chromium` window,
    /// or return `mode: "fallback_url"` if running in a headless container without Chromium installed.
    pub fn launch_external_webapp(
        &mut self,
        manifest: &EvpkgManifest,
        url_override: Option<&str>,
        store_root: &Path,
    ) -> Result<ActiveExternalWindow, String> {
        self.close_active_window();

        let target_url = url_override
            .map(str::to_owned)
            .or_else(|| manifest.entry_url.clone())
            .ok_or_else(|| format!("应用 '{}' 未配置 entry_url", manifest.app_id))?;

        // Keep runtime Chromium profile on executable/symlink-friendly `/run/evuios` tmpfs
        // because Tesla `/opt/games/usr` is mounted `nosymfollow` (which breaks Chromium `SingletonLock` symlinks!).
        let profile_dir = self
            .ext_dir
            .parent()
            .unwrap_or(store_root)
            .join("browser-profiles")
            .join(&manifest.app_id);
        let _ = std::fs::create_dir_all(&profile_dir);

        // Write active app policy marker read by injected content script
        let policy_str = match manifest.driving_policy {
            DrivingPolicy::AllowInDrive => "allow_in_drive",
            DrivingPolicy::ParkOnlyVideo => "park_only_video",
            DrivingPolicy::ParkOnlyStrict => "park_only_strict",
        };
        let _ = std::fs::write(
            self.ext_dir.join("active-context.json"),
            format!(
                r#"{{"app_id":"{}","driving_policy":"{}"}}"#,
                manifest.app_id, policy_str
            ),
        );

        let Some(browser_bin) = detect_car_chromium_binary() else {
            return Ok(ActiveExternalWindow {
                app_id: manifest.app_id.clone(),
                url: target_url,
                pid: None,
                driving_policy: manifest.driving_policy,
                mode: "fallback_url".into(),
            });
        };

        let mut cmd = Command::new(browser_bin);
        if unsafe { libc::geteuid() == 0 } {
            cmd.arg("--no-sandbox");
        }
        cmd.arg(format!("--app={target_url}"))
            .arg("--window-position=0,60")
            .arg("--window-size=1920,1040")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-infobars")
            .arg("--disable-session-crashed-bubble")
            .arg("--autoplay-policy=no-user-gesture-required")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg(format!("--disable-extensions-except={}", self.ext_dir.display()))
            .arg(format!("--load-extension={}", self.ext_dir.display()))
            .env("DISPLAY", std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);

        let child = cmd
            .spawn()
            .map_err(|e| format!("启动无边框车载浏览器失败: {e}"))?;
        let pid = child.id();
        let info = ActiveExternalWindow {
            app_id: manifest.app_id.clone(),
            url: target_url,
            pid: Some(pid),
            driving_policy: manifest.driving_policy,
            mode: "native_kiosk".into(),
        };
        self.active_child = Some((info.clone(), child));
        Ok(info)
    }

    pub fn close_active_window(&mut self) -> bool {
        if let Some((_, mut child)) = self.active_child.take() {
            let pgid = child.id() as i32;
            if pgid > 1 {
                unsafe {
                    libc::kill(-pgid, libc::SIGTERM);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            return true;
        }
        false
    }
}

fn detect_car_chromium_binary() -> Option<PathBuf> {
    let candidates = [
        "/usr/lib/tesla-chromium/tesla-chromium",
        "/usr/tesla/UI/bin/tesla-chromium",
        "/usr/bin/tesla-chromium",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ];
    for c in candidates {
        let p = Path::new(c);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

/// Generate the unpacked Chromium extension injected into all hosted external WebApps.
pub fn materialize_car_grade_extension(ext_dir: &Path, daemon_port: u16) -> Result<(), std::io::Error> {
    std::fs::create_dir_all(ext_dir)?;

    let manifest_json = r#"{
  "manifest_version": 2,
  "name": "EvuiOS Car-Grade OEM Enhancer",
  "version": "1.0.0",
  "description": "Tesla V12 big-touch UI adaptation, D-gear video safety lock, and steering-wheel media bridge.",
  "permissions": ["http://127.0.0.1/*"],
  "content_scripts": [
    {
      "matches": ["http://*/*", "https://*/*"],
      "exclude_matches": ["http://127.0.0.1/*"],
      "css": ["evuios-car-inject.css"],
      "js": ["evuios-car-inject.js"],
      "run_at": "document_end"
    }
  ]
}
"#;
    std::fs::write(ext_dir.join("manifest.json"), manifest_json)?;

    let inject_css = r#"/* EvuiOS Car-Grade Touch & Anti-Lag Injection */
* {
  backdrop-filter: none !important;
  -webkit-backdrop-filter: none !important;
}
::-webkit-scrollbar { width: 10px; height: 10px; }
::-webkit-scrollbar-thumb { background: rgba(128,128,128,0.45); border-radius: 999px; }

#evuios-return-pill {
  position: fixed !important;
  left: 18px !important;
  bottom: 18px !important;
  z-index: 2147483646 !important;
  min-height: 54px !important;
  padding: 0 22px !important;
  border-radius: 999px !important;
  background: #18191C !important;
  color: #F4F4F6 !important;
  border: 1.5px solid rgba(255,255,255,0.18) !important;
  font: 600 17px/54px -apple-system, system-ui, sans-serif !important;
  cursor: pointer !important;
  box-shadow: 0 6px 18px rgba(0,0,0,0.45) !important;
  user-select: none !important;
}
#evuios-drive-lock-shield {
  position: fixed !important;
  inset: 0 !important;
  z-index: 2147483645 !important;
  background: #111214 !important;
  color: #F4F4F6 !important;
  display: none;
  flex-direction: column !important;
  align-items: center !important;
  justify-content: center !important;
  gap: 14px !important;
  font-family: -apple-system, system-ui, sans-serif !important;
}
"#;
    std::fs::write(ext_dir.join("evuios-car-inject.css"), inject_css)?;

    let inject_js = format!(
        r#"(function() {{
  'use strict';
  const DAEMON = 'http://127.0.0.1:{daemon_port}';
  let lastSeq = 0;

  const pill = document.createElement('button');
  pill.id = 'evuios-return-pill';
  pill.textContent = '← 返回 EvuiOS';
  pill.onclick = function() {{
    fetch(DAEMON + '/api/v1/close-external', {{ method: 'POST' }}).finally(function() {{
      location.href = DAEMON + '/';
    }});
  }};
  document.documentElement.appendChild(pill);

  const shield = document.createElement('div');
  shield.id = 'evuios-drive-lock-shield';
  shield.innerHTML = '<div style="padding:6px 14px;border-radius:8px;background:#2A2012;color:#F59E0B;font-size:15px;font-weight:700;">行车安全硬联锁（当前 D 挡行驶中）</div>' +
                     '<div style="font-size:26px;font-weight:700;">视频画面已自动锁定防分心，挂回 P 挡立即恢复</div>';
  document.documentElement.appendChild(shield);

  function dispatchSteeringKey(key) {{
    const media = document.querySelector('video, audio');
    if (key === 'play_pause' && media) {{
      if (media.paused) media.play().catch(function(){{}});
      else media.pause();
      return;
    }}
    const nextSel = '[aria-label*="下一"], [title*="下一"], .btn-next, .next';
    const prevSel = '[aria-label*="上一"], [title*="上一"], .btn-prev, .prev';
    if (key === 'next') {{
      const btn = document.querySelector(nextSel);
      if (btn) btn.click();
      else if (media) media.currentTime += 15;
    }} else if (key === 'prev') {{
      const btn = document.querySelector(prevSel);
      if (btn) btn.click();
      else if (media) media.currentTime = Math.max(0, media.currentTime - 15);
    }}
  }}

  setInterval(function() {{
    fetch(DAEMON + '/api/v1/telemetry-cors?since=' + lastSeq)
      .then(function(r) {{ return r.json(); }})
      .then(function(d) {{
        document.documentElement.style.colorScheme = d.day_mode ? 'light' : 'dark';
        const lockVideo = (d.gear && d.gear !== 'park' && d.active_driving_policy !== 'allow_in_drive');
        shield.style.display = lockVideo ? 'flex' : 'none';
        if (lockVideo) {{
          document.querySelectorAll('video').forEach(function(v) {{ if (!v.paused) v.pause(); }});
        }}
        if (Array.isArray(d.steering_events)) {{
          d.steering_events.forEach(function(ev) {{
            if (ev.seq > lastSeq) {{
              lastSeq = ev.seq;
              dispatchSteeringKey(ev.key);
            }}
          }});
        }}
      }})
      .catch(function(){{}});
  }}, 750);
}})();
"#
    );
    std::fs::write(ext_dir.join("evuios-car-inject.js"), inject_js)?;
    Ok(())
}
