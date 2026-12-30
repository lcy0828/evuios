//! Global cabin audio focus & Tesla `/var/run/audiod/audiod.sock` arbiter (`<run_root>/audio-focus.sock`).
//!
//! Why this belongs in EvuiOS rather than inside individual native apps (`evui.connect`, media players, games):
//! 1. Multiple apps directly sending `stream <owner> enable/disable mediaserver cabin` to `audiod.sock`
//!    clobber each other's cabin route or fail when another app already enabled `mediaserver`.
//! 2. If a native app crashes or is `SIGKILL`ed while holding `mediaserver`, only an OS-level socket
//!    supervisor can guarantee RAII `Drop` release of `audiod` when the client socket closes.
//! 3. When cabin media focus is acquired, EvuiOS automatically pauses conflicting non-Bluetooth native
//!    Tesla media playback so two music streams never play over each other.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

const AUDIOD_REL_PATH: &str = "var/run/audiod/audiod.sock";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireMode {
    Owned,
    Shared,
}

impl AcquireMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owned => "owned",
            Self::Shared => "shared",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudiodState {
    Absent,
    OwnedByUs(&'static str),
    SharedCabin,
    Busy,
    Error,
}

#[derive(Clone, Debug)]
struct Lease {
    app_id: String,
    media: bool,
}

struct Inner {
    audiod_sock: PathBuf,
    leases: BTreeMap<u64, Lease>,
    owned_tag: Option<&'static str>,
}

/// System-wide cabin audio focus coordinator owned by `Core`.
pub struct AudioFocusHub {
    next_id: AtomicU64,
    system_root: PathBuf,
    inner: Mutex<Inner>,
}

impl AudioFocusHub {
    pub fn new(system_root: PathBuf) -> Arc<Self> {
        let audiod_sock = system_root.join(AUDIOD_REL_PATH);
        let hub = Arc::new(Self {
            next_id: AtomicU64::new(1),
            system_root,
            inner: Mutex::new(Inner {
                audiod_sock,
                leases: BTreeMap::new(),
                owned_tag: None,
            }),
        });
        hub.recover_blocking();
        hub
    }

    /// Cleans up any orphaned `evuios` (or legacy `evui`) `mediaserver` route when no client holds focus.
    pub fn recover_blocking(&self) {
        let mut g = self.inner.lock().unwrap();
        if g.leases.values().any(|l| l.media) || !g.audiod_sock.exists() {
            return;
        }
        if let AudiodState::OwnedByUs(owner) = query_audiod(&g.audiod_sock) {
            let cmd = format!("stream {owner} disable mediaserver\n");
            let ok = audiod_request(&g.audiod_sock, &cmd).is_some();
            tracing::info!(owner, ok, "recovered orphaned audiod mediaserver cabin route");
        }
        g.owned_tag = None;
    }

    pub fn active_media_holders(&self) -> usize {
        self.inner.lock().unwrap().leases.values().filter(|l| l.media).count()
    }

    fn acquire_media_blocking(&self, client_id: u64, app_id: &str) -> Result<(AcquireMode, bool), &'static str> {
        let mut g = self.inner.lock().unwrap();
        let was_any = g.leases.values().any(|l| l.media);
        let already_this = g.leases.get(&client_id).is_some_and(|l| l.media);
        if already_this {
            let mode = if g.owned_tag.is_some() { AcquireMode::Owned } else { AcquireMode::Shared };
            return Ok((mode, false));
        }
        let mode = if !was_any {
            if !g.audiod_sock.exists() {
                // Dev / simulator / bench without `audiod.sock`: grant virtual shared lease cleanly.
                g.owned_tag = None;
                AcquireMode::Shared
            } else {
                match query_audiod(&g.audiod_sock) {
                    AudiodState::Absent => {
                        if audiod_request(&g.audiod_sock, "stream evuios enable mediaserver cabin\n").is_none() {
                            if let AudiodState::OwnedByUs(owner) = query_audiod(&g.audiod_sock) {
                                let _ = audiod_request(&g.audiod_sock, &format!("stream {owner} disable mediaserver\n"));
                            }
                            return Err("audiod_enable_failed");
                        }
                        g.owned_tag = Some("evuios");
                        tracing::info!(app_id, "audiod mediaserver cabin acquired by EvuiOS");
                        AcquireMode::Owned
                    }
                    AudiodState::OwnedByUs(owner) => {
                        g.owned_tag = Some(owner);
                        AcquireMode::Owned
                    }
                    AudiodState::SharedCabin => {
                        g.owned_tag = None;
                        tracing::info!(app_id, "audiod mediaserver cabin shared with native stream");
                        AcquireMode::Shared
                    }
                    AudiodState::Busy => return Err("audiod_busy"),
                    AudiodState::Error => return Err("audiod_unreachable"),
                }
            }
        } else if g.owned_tag.is_some() {
            AcquireMode::Owned
        } else {
            AcquireMode::Shared
        };
        g.leases.insert(
            client_id,
            Lease {
                app_id: app_id.to_owned(),
                media: true,
            },
        );
        Ok((mode, !was_any))
    }

    fn release_client_blocking(&self, client_id: u64, remove_entry: bool) {
        let mut g = self.inner.lock().unwrap();
        let had_media = if remove_entry {
            g.leases.remove(&client_id).is_some_and(|l| {
                tracing::debug!(client_id, app_id = %l.app_id, "cabin audio focus lease dropped");
                l.media
            })
        } else if let Some(l) = g.leases.get_mut(&client_id) {
            std::mem::replace(&mut l.media, false)
        } else {
            false
        };
        if !had_media || g.leases.values().any(|l| l.media) {
            return;
        }
        if let Some(owner) = g.owned_tag.take()
            && g.audiod_sock.exists()
            && matches!(query_audiod(&g.audiod_sock), AudiodState::OwnedByUs(_))
        {
            let cmd = format!("stream {owner} disable mediaserver\n");
            let ok = audiod_request(&g.audiod_sock, &cmd).is_some();
            tracing::info!(owner, ok, "audiod mediaserver cabin released by EvuiOS");
        }
    }
}

struct ClientLeaseGuard {
    id: u64,
    hub: Arc<AudioFocusHub>,
}

impl Drop for ClientLeaseGuard {
    fn drop(&mut self) {
        let hub = self.hub.clone();
        let id = self.id;
        // Release synchronously if fast, or on blocking pool if inside Tokio, guaranteeing zero leaked routes.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || hub.release_client_blocking(id, true));
        } else {
            hub.release_client_blocking(id, true);
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum FocusCmd {
    Acquire {
        #[serde(default)]
        app: String,
        #[serde(default)]
        role: String,
    },
    Release {
        #[serde(default)]
        role: String,
    },
}

fn peer_is_root_or_self(stream: &UnixStream) -> bool {
    let Ok(cred) = stream.peer_cred() else { return false };
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    cred.uid() == 0 || cred.uid() == unsafe { libc::geteuid() }
}

/// Bind `<run_root>/audio-focus.sock` (`0600`) and spawn the accept loop.
pub fn listen_at(path: &Path, hub: Arc<AudioFocusHub>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) if peer_is_root_or_self(&stream) => {
                    tokio::spawn(serve_client(stream, hub.clone()));
                }
                Ok(_) => tracing::warn!("refused non-root client on audio-focus.sock"),
                Err(e) => {
                    tracing::warn!(%e, "audio-focus accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });
    Ok(())
}

async fn serve_client(stream: UnixStream, hub: Arc<AudioFocusHub>) {
    let id = hub.next_id.fetch_add(1, Ordering::Relaxed);
    let _guard = ClientLeaseGuard { id, hub: hub.clone() };
    let (rd, mut wr) = stream.into_split();
    let mut lines = BufReader::new(rd).lines();

    while let Ok(Some(line)) = lines.next_line().await {
        let reply = match serde_json::from_str::<FocusCmd>(line.trim()) {
            Ok(FocusCmd::Acquire { app, role }) => {
                let app_id = if app.trim().is_empty() { "native".to_owned() } else { app };
                if matches!(role.as_str(), "" | "media" | "telephony") {
                    let h = hub.clone();
                    let app_clone = app_id.clone();
                    match tokio::task::spawn_blocking(move || h.acquire_media_blocking(id, &app_clone)).await {
                        Ok(Ok((mode, first))) => {
                            if first {
                                let sys_root = hub.system_root.clone();
                                tokio::spawn(async move {
                                    let _ = evuios_vehicle::bus::pause_native_media(&sys_root).await;
                                });
                            }
                            json!({"ok": true, "mode": mode.as_str()})
                        }
                        Ok(Err(reason)) => json!({"ok": false, "reason": reason}),
                        Err(_) => json!({"ok": false, "reason": "internal_error"}),
                    }
                } else {
                    // Navigation / announcement prompts mix via `app_out_announcement` without stealing `mediaserver`.
                    json!({"ok": true, "mode": "shared"})
                }
            }
            Ok(FocusCmd::Release { role }) => {
                if matches!(role.as_str(), "" | "media" | "telephony") {
                    let h = hub.clone();
                    let _ = tokio::task::spawn_blocking(move || h.release_client_blocking(id, false)).await;
                }
                json!({"ok": true})
            }
            Err(_) => json!({"ok": false, "reason": "invalid_command"}),
        };
        if wr.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
            break;
        }
    }
}

fn audiod_request(sock_path: &Path, cmd: &str) -> Option<String> {
    let mut stream = StdUnixStream::connect(sock_path).ok()?;
    let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut reply = String::new();
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut buf = [0u8; 4096];
    while reply.len() < 65536 && Instant::now() < deadline {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        reply.push_str(&String::from_utf8_lossy(&buf[..n]));
        if reply == "ok\n" || reply.ends_with("\nok\n") {
            return Some(reply);
        }
        if reply.starts_with("error ") {
            return None;
        }
    }
    None
}

fn query_audiod(sock_path: &Path) -> AudiodState {
    let Some(reply) = audiod_request(sock_path, "stream-dump\n") else {
        return AudiodState::Error;
    };
    if !reply.contains("stream list:") {
        return AudiodState::Error;
    }
    let mut name = String::new();
    let mut owner = String::new();
    let mut sink = String::new();
    let mut pcm = String::new();
    let mut enabled = false;
    let mut result = AudiodState::Absent;

    for line in reply.lines() {
        let mut fields = line.split_whitespace();
        let key = fields.next().unwrap_or_default();
        let val = fields.next().unwrap_or_default();
        if key == "stream:" || key.is_empty() || key == "ok" {
            if name == "mediaserver" || pcm == "mediaserver" {
                if owner.is_empty() || pcm.is_empty() || sink.is_empty() {
                    return AudiodState::Error;
                }
                if name == "mediaserver" && owner == "evuios" {
                    return AudiodState::OwnedByUs("evuios");
                }
                if name == "mediaserver" && owner == "evui" {
                    return AudiodState::OwnedByUs("evui");
                }
                if enabled && sink == "SINK_CABIN" {
                    result = AudiodState::SharedCabin;
                } else if name == "mediaserver" {
                    return AudiodState::Busy;
                }
            }
            name = if key == "stream:" { val.to_owned() } else { String::new() };
            owner.clear();
            pcm.clear();
            sink.clear();
            enabled = false;
        } else if key == "owner:" {
            owner = val.to_owned();
        } else if key == "pcm:" {
            pcm = val.to_owned();
        } else if key == "sink:" {
            sink = val.to_owned();
        } else if key == "enabled:" {
            enabled = val == "1";
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener as StdUnixListener;

    #[tokio::test]
    async fn refcounts_cabin_focus_and_auto_releases_audiod_on_client_crash() {
        let dir = std::env::temp_dir().join(format!("evuios-afocus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let audiod_dir = dir.join("var/run/audiod");
        std::fs::create_dir_all(&audiod_dir).unwrap();
        let audiod_path = audiod_dir.join("audiod.sock");
        let focus_path = dir.join("audio-focus.sock");

        let state = Arc::new(Mutex::new((false, String::new(), Vec::<String>::new())));
        let audiod_listener = StdUnixListener::bind(&audiod_path).unwrap();
        let st_srv = state.clone();
        std::thread::spawn(move || {
            for conn in audiod_listener.incoming().flatten() {
                let mut rd = std::io::BufReader::new(conn.try_clone().unwrap());
                let mut wr = conn;
                let mut line = String::new();
                if std::io::BufRead::read_line(&mut rd, &mut line).is_ok() {
                    let trimmed = line.trim().to_owned();
                    let mut g = st_srv.lock().unwrap();
                    g.2.push(trimmed.clone());
                    if trimmed == "stream-dump" {
                        let dump = if g.0 {
                            format!(
                                "stream list:\nstream: mediaserver\n  owner: {}\n  pcm: mediaserver\n  sink: SINK_CABIN\n  enabled: 1\nok\n",
                                g.1
                            )
                        } else {
                            "stream list:\nok\n".to_owned()
                        };
                        let _ = wr.write_all(dump.as_bytes());
                    } else if trimmed == "stream evuios enable mediaserver cabin" {
                        g.0 = true;
                        g.1 = "evuios".into();
                        let _ = wr.write_all(b"ok\n");
                    } else if trimmed == "stream evuios disable mediaserver" {
                        g.0 = false;
                        g.1.clear();
                        let _ = wr.write_all(b"ok\n");
                    } else {
                        let _ = wr.write_all(b"error bad\n");
                    }
                }
            }
        });

        let hub = AudioFocusHub::new(dir.clone());
        listen_at(&focus_path, hub.clone()).unwrap();

        // Client 1 acquires cabin media focus -> enables `mediaserver cabin` on audiod.
        let c1 = UnixStream::connect(&focus_path).await.unwrap();
        let (c1_rd, mut c1_wr) = c1.into_split();
        let mut c1_lines = BufReader::new(c1_rd).lines();
        c1_wr.write_all(b"{\"cmd\":\"acquire\",\"app\":\"evui.connect\",\"role\":\"media\"}\n").await.unwrap();
        let r1: serde_json::Value = serde_json::from_str(&c1_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["mode"], "owned");
        assert!(state.lock().unwrap().0);

        // Client 2 also acquires cabin media focus -> refcount becomes 2 without duplicate audiod enable.
        let c2 = UnixStream::connect(&focus_path).await.unwrap();
        let (c2_rd, mut c2_wr) = c2.into_split();
        let mut c2_lines = BufReader::new(c2_rd).lines();
        c2_wr.write_all(b"{\"cmd\":\"acquire\",\"app\":\"evui.player\",\"role\":\"media\"}\n").await.unwrap();
        let r2: serde_json::Value = serde_json::from_str(&c2_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r2["ok"], true);
        assert_eq!(hub.active_media_holders(), 2);

        // Client 1 crashes (drops socket without sending `release`) -> audiod stays enabled for Client 2!
        drop((c1_lines, c1_wr));
        for _ in 0..40 {
            if hub.active_media_holders() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(hub.active_media_holders(), 1);
        assert!(state.lock().unwrap().0);

        // Client 2 also crashes -> RAII guard releases audiod `mediaserver` route back to Tesla!
        drop((c2_lines, c2_wr));
        for _ in 0..40 {
            if !state.lock().unwrap().0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!state.lock().unwrap().0);
        assert_eq!(hub.active_media_holders(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
