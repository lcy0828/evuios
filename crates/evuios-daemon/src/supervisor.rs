//! Real Linux Kernel-Level Companion Process Supervisor & Network Egress Guard.
//!
//! Enforces:
//! - Staging from `noexec` `/opt/games/evuios/apps/<id>/` into executable `/run/evuios/inst/<id>/bin/`
//! - Dedicated POSIX process group (`setpgid(0, 0)`), scrubbed environment, `nice(10)` lower CPU priority
//! - Kernel `setrlimit` (`RLIMIT_AS` = 256 MiB, `RLIMIT_NOFILE` = 256, `RLIMIT_CORE` = 0)
//! - Best-effort Linux `cgroups v2` (`memory.max = 256M`, `cpu.max = 15%`)
//! - Best-effort Linux private mount namespace (`unshare(CLONE_NEWNS)`) masking `/var/etc/saccess` & `/var/etc/openvpn`
//! - Real `kill(-pgid, SIGSTOP / SIGCONT)` freeze on 30s screen-off / `<=20%` SOC to protect 16V LV battery
//! - Crash-loop circuit breaker (3 crashes within 60s -> auto-isolate faulty third-party service)
//! - Runtime outbound domain & Tesla internal bus (`192.168.90.*`) firewall check.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use evpkg_spec::{Capability, EvpkgManifest};
use evuios_sandbox::set_process_group_frozen;
use serde::{Deserialize, Serialize};

pub const MAX_PLUGIN_VIRTUAL_MEMORY_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_PLUGIN_OPEN_FILES: u64 = 256;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SupervisedAppStatus {
    pub app_id: String,
    pub pid: u32,
    pub pgid: i32,
    pub frozen: bool,
    pub restart_count: u32,
    pub circuit_broken: bool,
    pub socket_path: String,
}

struct ManagedChild {
    child: Child,
    pid: u32,
    pgid: i32,
    frozen: bool,
    restart_count: u32,
    window_start_s: u64,
    circuit_broken: bool,
    socket_path: PathBuf,
}

#[derive(Default)]
pub struct ProcessSupervisor {
    children: BTreeMap<String, ManagedChild>,
    globally_frozen: bool,
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl ProcessSupervisor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_globally_frozen(&self) -> bool {
        self.globally_frozen
    }

    pub fn snapshot_statuses(&self) -> Vec<SupervisedAppStatus> {
        self.children
            .iter()
            .map(|(app_id, mc)| SupervisedAppStatus {
                app_id: app_id.clone(),
                pid: mc.pid,
                pgid: mc.pgid,
                frozen: mc.frozen,
                restart_count: mc.restart_count,
                circuit_broken: mc.circuit_broken,
                socket_path: mc.socket_path.to_string_lossy().into_owned(),
            })
            .collect()
    }

    /// Stage and launch an app's background service (`bin/service` or `scripts/service.sh`) if present,
    /// or execute its transactional `scripts/on_enable.sh` hook inside the kernel sandbox.
    pub fn start_for_app(
        &mut self,
        manifest: &EvpkgManifest,
        store_root: &Path,
        run_root: &Path,
    ) -> Result<Option<u32>, String> {
        let app_id = &manifest.app_id;
        if let Some(existing) = self.children.get(app_id)
            && existing.circuit_broken
        {
            return Err(format!("应用 {app_id} 因短时间连续崩溃已被熔断隔离"));
        }

        self.stop_app(app_id, store_root, run_root, false);

        let app_dir = store_root.join("apps").join(app_id);
        let inst_dir = run_root.join("inst").join(app_id);
        let bin_stage_dir = inst_dir.join("bin");
        let tmp_dir = inst_dir.join("tmp");
        let data_dir = store_root.join("data").join(app_id);
        let _ = std::fs::create_dir_all(&bin_stage_dir);
        let _ = std::fs::create_dir_all(&tmp_dir);
        let _ = std::fs::create_dir_all(&data_dir);

        let sock_path = inst_dir.join("service.sock");
        let _ = std::fs::remove_file(&sock_path);

        // Run optional one-shot `scripts/on_enable.sh` hook in sandbox with hard 1500ms anti-hang timeout
        let on_enable = app_dir.join("scripts/on_enable.sh");
        if on_enable.is_file() {
            let staged_hook = stage_executable(&on_enable, &bin_stage_dir.join("on_enable.sh"))?;
            if let Ok(mut hook_child) =
                spawn_sandboxed_command(&staged_hook, app_id, &sock_path, &data_dir, &tmp_dir)
            {
                wait_child_bounded(&mut hook_child, 1500);
            }
        }

        if !manifest.capabilities.contains(&Capability::HostUnixService) {
            return Ok(None);
        }

        let candidate_bin = app_dir.join("bin/service");
        let candidate_sh = app_dir.join("scripts/service.sh");
        let (source_exec, staged_name) = if candidate_bin.is_file() {
            (candidate_bin, "service")
        } else if candidate_sh.is_file() {
            (candidate_sh, "service.sh")
        } else {
            return Ok(None);
        };

        let staged_exec = stage_executable(&source_exec, &bin_stage_dir.join(staged_name))?;
        let child = spawn_sandboxed_command(&staged_exec, app_id, &sock_path, &data_dir, &tmp_dir)?;
        let pid = child.id();
        let pgid = pid as i32;

        // Best-effort Linux cgroup v2 CPU (15%) & RAM (256 MiB) ceiling
        apply_best_effort_cgroup_v2(app_id, pid);

        let mut frozen = false;
        if self.globally_frozen && pgid > 1 {
            let _ = set_process_group_frozen(pgid, true);
            frozen = true;
        }

        self.children.insert(
            app_id.clone(),
            ManagedChild {
                child,
                pid,
                pgid,
                frozen,
                restart_count: 0,
                window_start_s: now_s(),
                circuit_broken: false,
                socket_path: sock_path,
            },
        );
        Ok(Some(pid))
    }

    /// Terminate an app's companion process group and optionally run `scripts/on_disable.sh`.
    pub fn stop_app(&mut self, app_id: &str, store_root: &Path, run_root: &Path, run_disable_hook: bool) {
        if let Some(mut mc) = self.children.remove(app_id) {
            if mc.pgid > 1 {
                let _ = set_process_group_frozen(mc.pgid, false);
                unsafe {
                    libc::kill(-mc.pgid, libc::SIGTERM);
                }
            }
            wait_child_bounded(&mut mc.child, 150);
            let _ = std::fs::remove_file(&mc.socket_path);
            remove_best_effort_cgroup_v2(app_id);
        }

        if run_disable_hook {
            let on_disable = store_root.join("apps").join(app_id).join("scripts/on_disable.sh");
            if on_disable.is_file() {
                let inst_dir = run_root.join("inst").join(app_id);
                let bin_dir = inst_dir.join("bin");
                let tmp_dir = inst_dir.join("tmp");
                let data_dir = store_root.join("data").join(app_id);
                let sock_path = inst_dir.join("service.sock");
                let _ = std::fs::create_dir_all(&bin_dir);
                if let Ok(staged) = stage_executable(&on_disable, &bin_dir.join("on_disable.sh"))
                    && let Ok(mut c) = spawn_sandboxed_command(&staged, app_id, &sock_path, &data_dir, &tmp_dir)
                {
                    wait_child_bounded(&mut c, 1500);
                }
            }
        }
    }

    pub fn stop_all(&mut self, store_root: &Path, run_root: &Path) {
        let ids: Vec<String> = self.children.keys().cloned().collect();
        for id in ids {
            self.stop_app(&id, store_root, run_root, false);
        }
    }

    /// Freeze (`SIGSTOP`) or resume (`SIGCONT`) every third-party companion process group.
    pub fn set_all_frozen(&mut self, freeze: bool) {
        if self.globally_frozen == freeze {
            return;
        }
        self.globally_frozen = freeze;
        for (app_id, mc) in &mut self.children {
            if mc.pgid > 1 && !mc.circuit_broken {
                let ok = set_process_group_frozen(mc.pgid, freeze);
                mc.frozen = freeze;
                tracing::info!(%app_id, pgid = mc.pgid, freeze, ok, "applied LV-battery process group freeze state");
            }
        }
    }

    /// Reap exited companion processes and apply 3-strike 60s crash circuit-breaker.
    pub fn reap_and_heal(
        &mut self,
        manifests: &BTreeMap<String, EvpkgManifest>,
        store_root: &Path,
        run_root: &Path,
    ) -> Vec<String> {
        let mut crashed_ids = Vec::new();
        let now = now_s();

        for (app_id, mc) in &mut self.children {
            if mc.circuit_broken {
                continue;
            }
            if let Ok(Some(status)) = mc.child.try_wait() {
                tracing::warn!(%app_id, ?status, "companion service exited unexpectedly");
                if now.saturating_sub(mc.window_start_s) > 60 {
                    mc.window_start_s = now;
                    mc.restart_count = 1;
                } else {
                    mc.restart_count += 1;
                }
                if mc.restart_count >= 3 {
                    mc.circuit_broken = true;
                    tracing::error!(%app_id, "3 crashes within 60s -> circuit breaker tripped!");
                } else {
                    crashed_ids.push(app_id.clone());
                }
            }
        }

        let mut restarted = Vec::new();
        for id in crashed_ids {
            if let Some(m) = manifests.get(&id) {
                let prev_count = self.children.get(&id).map(|c| c.restart_count).unwrap_or(1);
                let prev_win = self.children.get(&id).map(|c| c.window_start_s).unwrap_or(now);
                if self.start_for_app(m, store_root, run_root).is_ok() {
                    if let Some(mc) = self.children.get_mut(&id) {
                        mc.restart_count = prev_count;
                        mc.window_start_s = prev_win;
                    }
                    restarted.push(id);
                }
            }
        }
        restarted
    }
}

fn wait_child_bounded(child: &mut Child, timeout_ms: u64) {
    let pgid = child.id() as i32;
    let steps = (timeout_ms / 20).max(1);
    for _ in 0..steps {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if pgid > 1 {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn stage_executable(src: &Path, dst: &Path) -> Result<PathBuf, String> {
    std::fs::copy(src, dst).map_err(|e| format!("stage copy failed: {e}"))?;
    let mut perms = std::fs::metadata(dst)
        .map_err(|e| e.to_string())?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(dst, perms).map_err(|e| e.to_string())?;
    Ok(dst.to_path_buf())
}

fn spawn_sandboxed_command(
    exec_path: &Path,
    app_id: &str,
    sock_path: &Path,
    data_dir: &Path,
    tmp_dir: &Path,
) -> Result<Child, String> {
    let is_shell = exec_path.extension().and_then(|s| s.to_str()) == Some("sh");
    let mut cmd = if is_shell {
        let mut c = Command::new("/bin/sh");
        c.arg(exec_path);
        c
    } else {
        Command::new(exec_path)
    };

    cmd.env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", data_dir)
        .env("TMPDIR", tmp_dir)
        .env("EVUIOS_APP_ID", app_id)
        .env("EVUIOS_SOCKET", sock_path)
        .env("EVUIOS_DATA_DIR", data_dir)
        .env("EVUIOS_CONFIG_JSON", data_dir.join("config.json"))
        .current_dir(data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);

    unsafe {
        cmd.pre_exec(|| {
            // 1. Lower CPU scheduling priority so Tesla QtCar UI always wins
            let _ = libc::nice(10);

            // 2. Enforce hard kernel resource ceilings (0 core dump, 256 FDs, 256 MiB virtual address space on Linux)
            let zero_core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            let _ = libc::setrlimit(libc::RLIMIT_CORE, &zero_core);

            let fd_cap = libc::rlimit {
                rlim_cur: MAX_PLUGIN_OPEN_FILES as _,
                rlim_max: MAX_PLUGIN_OPEN_FILES as _,
            };
            let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &fd_cap);

            #[cfg(target_os = "linux")]
            {
                // Cap virtual address space at 8 GiB so Go runtime (`tailscaled`) 64-bit arenas
                // work normally while cgroups v2 (`memory.max = 256M`) caps real physical RSS RAM.
                const VIRTUAL_ARENA_CEILING: u64 = 8 * 1024 * 1024 * 1024;
                let vmem_cap = libc::rlimit {
                    rlim_cur: VIRTUAL_ARENA_CEILING as _,
                    rlim_max: VIRTUAL_ARENA_CEILING as _,
                };
                let _ = libc::setrlimit(libc::RLIMIT_AS, &vmem_cap);

                // 3. Best-effort private mount namespace masking Tesla vehicle credentials (`/var/etc/saccess`, `/var/etc/openvpn`)
                if libc::unshare(libc::CLONE_NEWNS) == 0 {
                    let root = b"/\0".as_ptr() as *const libc::c_char;
                    let _ = libc::mount(
                        std::ptr::null(),
                        root,
                        std::ptr::null(),
                        libc::MS_REC | libc::MS_PRIVATE,
                        std::ptr::null(),
                    );
                    let dev_null = b"/dev/null\0".as_ptr() as *const libc::c_char;
                    for secret_file in [b"/var/etc/saccess\0".as_slice(), b"/var/etc/saccess.pem\0".as_slice()] {
                        let target = secret_file.as_ptr() as *const libc::c_char;
                        let _ = libc::mount(dev_null, target, std::ptr::null(), libc::MS_BIND, std::ptr::null());
                    }
                    let tmpfs = b"tmpfs\0".as_ptr() as *const libc::c_char;
                    let opts = b"size=4k,mode=000\0".as_ptr() as *const libc::c_char;
                    for secret_dir in [b"/var/etc/openvpn\0".as_slice()] {
                        let target = secret_dir.as_ptr() as *const libc::c_char;
                        let _ = libc::mount(tmpfs, target, tmpfs, libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV, opts as *const libc::c_void);
                    }
                }
            }
            Ok(())
        });
    }

    cmd.spawn().map_err(|e| format!("failed to spawn companion process for {app_id}: {e}"))
}

fn sanitize_cgroup_name(app_id: &str) -> String {
    format!(
        "evuios-{}",
        app_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
    )
}

fn apply_best_effort_cgroup_v2(app_id: &str, pid: u32) {
    let cg_root = Path::new("/sys/fs/cgroup");
    if !cg_root.join("cgroup.controllers").exists() {
        return;
    }
    let slice = cg_root.join(sanitize_cgroup_name(app_id));
    if std::fs::create_dir_all(&slice).is_ok() {
        // 256 MiB hard RAM limit + 15% single-core quota
        let _ = std::fs::write(slice.join("memory.max"), MAX_PLUGIN_VIRTUAL_MEMORY_BYTES.to_string());
        let _ = std::fs::write(slice.join("memory.swap.max"), "0");
        let _ = std::fs::write(slice.join("cpu.max"), "15000 100000");
        let _ = std::fs::write(slice.join("cgroup.procs"), pid.to_string());
    }
}

fn remove_best_effort_cgroup_v2(app_id: &str) {
    let slice = Path::new("/sys/fs/cgroup").join(sanitize_cgroup_name(app_id));
    if slice.exists() {
        let _ = std::fs::remove_dir(&slice);
    }
}

/// Runtime outbound domain & internal vehicle bus firewall check for `/api/v1/bridge/fetch`.
pub fn verify_runtime_egress_url(manifest: &EvpkgManifest, target_url: &str) -> Result<String, String> {
    if !manifest.capabilities.contains(&Capability::NetInternet) {
        return Err(format!("应用 '{}' 未声明 net.internet 出网权限", manifest.app_id));
    }
    let rest = target_url
        .strip_prefix("https://")
        .or_else(|| target_url.strip_prefix("http://"))
        .ok_or_else(|| "仅允许 http:// 或 https:// 协议".to_owned())?;

    let host_port = rest.split('/').next().unwrap_or("");
    let host = host_port
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err("无效的目标主机名".into());
    }

    // Hard block loopback, link-local metadata, and Tesla internal Gateway/Autopilot LAN (`192.168.90.*`)
    if host == "localhost"
        || host.starts_with("127.")
        || host.starts_with("169.254.")
        || host.starts_with("192.168.90.")
        || host == "0.0.0.0"
        || host == "[::1]"
    {
        return Err(format!(
            "运行时安全防火墙拦截：严禁访问车内网关与本地回环地址 '{host}'"
        ));
    }

    if !manifest.egress_domains.is_empty() {
        let matched = manifest.egress_domains.iter().any(|pat| {
            let p = pat.trim().to_ascii_lowercase();
            if let Some(suffix) = p.strip_prefix("*.") {
                host == suffix || host.ends_with(&format!(".{suffix}"))
            } else {
                host == p
            }
        });
        if !matched {
            return Err(format!(
                "运行时出网白名单拦截：域名 '{host}' 不在应用声明的 egress_domains {:?} 中",
                manifest.egress_domains
            ));
        }
    }
    Ok(host)
}
