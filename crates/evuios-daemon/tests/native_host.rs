//! Native programs and everything they start: on their own, and below a real keeper that loses its daemon.

mod common;

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{children, free_port, http, kill, on_screen, signature, with_program};
use evuios_daemon::native_host::{self, Order};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin};

struct Program {
    child: Child,
    /// Not left in `child`: waiting for that would close it, and that means "stop".
    lifeline: Option<ChildStdin>,
    dir: PathBuf,
}

/// Runs a script the way the daemon does and waits until it says that it is ready.
async fn start(name: &str, stop_s: u64, script: &str) -> Program {
    let dir = PathBuf::from(format!("/tmp/evt-host-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let turn = turn(&dir).expect("nobody else is there");
    let order = Order { stop_s, turn: Some(turn.as_raw_fd()), ..Order::default() };
    let mut c = native_host::command(Path::new(env!("CARGO_BIN_EXE_evuios-daemon")), &order);
    let mut child = c.args(["bash", "-c", script]).env("D", &dir).env("TURN", turn.as_raw_fd().to_string()).spawn().unwrap();
    drop(turn);
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(20), out.read_line(&mut line)).await.expect("ready in time").unwrap();
    assert_eq!(line, "ready\n");
    // From here on nobody listens, as if the daemon had gone.
    Program { lifeline: child.stdin.take(), child, dir }
}

fn turn(dir: &Path) -> Option<File> {
    let f = File::options().create(true).append(true).open(dir.join("turn")).unwrap();
    // SAFETY: a plain C call on an open file.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn alive(pid: &str) -> bool {
    // SAFETY: signal 0 only asks.
    unsafe { libc::kill(pid.trim().parse().expect("a number"), 0) == 0 }
}

impl Program {
    async fn stop(&mut self) -> (Option<i32>, Duration) {
        let began = Instant::now();
        drop(self.child.stderr.take());
        drop(self.lifeline.take());
        let s = tokio::time::timeout(Duration::from_secs(20), self.child.wait()).await.expect("an end").unwrap();
        (s.code(), began.elapsed())
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn a_program_can_tidy_up_even_if_nobody_listens_any_more() {
    let mut p = start("tidy", 10, "trap 'for i in {1..5000}; do echo bye; echo bye >&2; done; echo ok >$D/ok; exit 0' TERM; echo ready; while :; do sleep 0.05; done").await;
    assert_eq!(p.stop().await.0, Some(0));
    assert_eq!(read(p.dir.join("ok")), "ok\n");
}

#[tokio::test]
async fn one_that_does_not_listen_ends_by_force_and_its_answer_is_passed_on() {
    let mut p = start("deaf", 1, "trap '' TERM; echo ready; while :; do sleep 0.05; done").await;
    let (code, took) = p.stop().await;
    assert_eq!(code, Some(137));
    assert!((Duration::from_secs(1)..Duration::from_secs(4)).contains(&took), "{took:?}");

    let mut p = start("answer", 10, "echo ready; exit 3").await;
    let s = tokio::time::timeout(Duration::from_secs(10), p.child.wait()).await.expect("ends without being told").unwrap();
    assert_eq!(s.code(), Some(3));
}

#[tokio::test]
async fn the_next_one_has_to_wait_until_the_one_before_is_gone() {
    let mut p = start("turn", 10, "[ -e /dev/fd/$TURN ] && echo leaked >$D/leaked; trap 'touch $D/ending; sleep 0.5; exit 0' TERM; echo ready; while :; do sleep 0.05; done").await;
    assert!(turn(&p.dir).is_none(), "it is still running");
    drop(p.lifeline.take());
    while !p.dir.join("ending").exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(turn(&p.dir).is_none(), "it is still tidying up");
    p.stop().await;
    assert!(turn(&p.dir).is_some());
    assert!(!p.dir.join("leaked").exists(), "a helper could keep everybody waiting");
}

/// Only Linux can tell who has started whom once somebody in between is gone.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn whatever_a_program_has_started_ends_with_it() {
    // One that detaches itself and tidies up when asked, and one below it that detaches itself again.
    let helpers = r#"
        setsid bash -c '(setsid sleep 1000 & echo $! >$D/b); trap "echo tidy >$D/said; exit" TERM; echo $$ >$D/a; while :; do sleep 0.05; done' &
        while [ ! -s $D/a ]; do sleep 0.02; done
        echo ready
    "#;
    let gone = |p: &Program| {
        assert!(!alive(&read(p.dir.join("a"))) && !alive(&read(p.dir.join("b"))));
        assert_eq!(read(p.dir.join("said")), "tidy\n");
    };
    let mut p = start("helpers", 10, &format!("{helpers} exec sleep 1000")).await;
    assert!(alive(&read(p.dir.join("a"))) && alive(&read(p.dir.join("b"))));
    let (code, took) = p.stop().await;
    assert_eq!(code, Some(143));
    assert!(took < Duration::from_secs(2), "{took:?}");
    gone(&p);

    // The same when it ends by itself.
    let mut p = start("helpers-2", 10, &format!("{helpers} exit 3")).await;
    let s = tokio::time::timeout(Duration::from_secs(10), p.child.wait()).await.expect("ends without being told").unwrap();
    assert_eq!(s.code(), Some(3));
    gone(&p);

    // One that keeps starting new ones, each of them on its own and deaf.
    let mut p = start("many", 1, "trap '' TERM; echo ready; while :; do setsid bash -c 'trap \"\" TERM; echo $$ >>$D/all; sleep 1000' & sleep 0.01; done").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(p.stop().await.0, Some(137));
    let all = read(p.dir.join("all"));
    assert!(all.lines().count() > 5, "{all}");
    assert!(all.lines().all(|l| !alive(l)), "{all}");
}

async fn wait(what: &str, log: &Path, ok: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !ok() {
        assert!(Instant::now() < end, "waited in vain for {what}:\n{}", read(log));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The daemon says so itself. A program that another test is just starting may hold on to the port for a moment, and then something answers there.
async fn ready(log: &Path) {
    wait("the daemon", log, || read(log).contains("EvuiOS is ready")).await;
}

async fn as_owner(port: u16, method: &str, params: Value) -> Value {
    let owner = http(port, "127.0.0.1", "GET", "/settings", &[], b"").await.info("__SYS__")["owner"].as_str().unwrap().to_owned();
    let body = json!({"method": method, "params": params}).to_string();
    http(port, "127.0.0.1", "POST", "/api/v2/system/call", &[("X-EvuiOS-Owner", &owner)], body.as_bytes()).await.json()
}

#[tokio::test]
async fn a_daemon_that_is_started_again_never_runs_a_program_twice() {
    let root = PathBuf::from(format!("/tmp/evt-again-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("local-repos")).unwrap();
    std::fs::write(root.join("local-repos/official.pub"), evpkg_spec::sign_payload_ed25519(&[9; 32], b"").publisher_pubkey_hex).unwrap();
    on_screen(&root);
    let port = free_port();
    let mut keeper = std::process::Command::new(env!("CARGO_BIN_EXE_evuios-daemon"))
        .args(["--role", "keeper", "--bind", &format!("127.0.0.1:{port}"), "--remote", "off", "--store-root"])
        .arg(&root)
        .arg("--run-root")
        .arg(root.join("run"))
        .stdout(File::create(root.join("log")).unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let log = root.join("log");
    ready(&log).await;

    // Tells when it begins and when it ends, and takes its time in between.
    let script = "trap 'sleep 0.5; echo \"stop $$\" >>\"$EVUIOS_DATA_DIR/said\"; exit 0' TERM\necho \"start $$\" >>\"$EVUIOS_DATA_DIR/said\"\nwhile :; do sleep 0.05; done";
    let p = with_program("evui.connect", true, script);
    let owner = http(port, "127.0.0.1", "GET", "/settings", &[], b"").await.info("__SYS__")["owner"].as_str().unwrap().to_owned();
    let held = http(port, "127.0.0.1", "POST", "/api/v2/system/upload", &[("X-EvuiOS-Owner", &owner), ("X-EvuiOS-Signature", &signature(&p, 9))], &p).await.json();
    let done = as_owner(port, "store.install", json!({"id": held["result"]["id"]})).await;
    assert_eq!(done["ok"], true, "{done}");
    // Remembered across starts, like everything the owner decides.
    let agreed = as_owner(port, "app.set_grant", json!({"app_id": "evui.connect", "cap": "root", "grant": "always"})).await;
    assert_eq!(agreed["ok"], true, "{agreed}");

    let said = || {
        let all = std::fs::read_dir(root.join("data")).into_iter().flatten().flatten();
        let data = all.map(|e| e.path()).find(|p| p.file_name().unwrap().to_string_lossy().starts_with("evui.connect"));
        read(data.unwrap_or_default().join("said")).lines().map(str::to_owned).collect::<Vec<_>>()
    };
    wait("the program", &log, || said().len() == 1).await;
    let daemon = children(keeper.id())[0];
    #[cfg(target_os = "linux")]
    {
        // The daemon before the car, a program before the daemon. Not so whoever looks after it.
        let program: i32 = said()[0][6..].parse().unwrap();
        let host = evuios_daemon::procs::all().iter().find(|p| p.pid == program).unwrap().parent;
        let score = |pid: i32| read(format!("/proc/{pid}/oom_score_adj")).trim().to_owned();
        assert_eq!([daemon, host, program].map(score), ["300", "300", "1000"]);
    }
    kill(daemon, libc::SIGKILL);
    wait("the program to come back", &log, || said().len() == 3).await;
    let s = said();
    assert_eq!(s[1], s[0].replace("start", "stop"), "the first one ends in order, and before the second begins: {s:?}");
    assert!(s[2].starts_with("start") && s[2] != s[0], "{s:?}");

    // Even if whoever looks after the program is killed, what is left of it goes first.
    if cfg!(target_os = "linux") {
        let second: i32 = s[2][6..].parse().unwrap();
        let host = evuios_daemon::procs::all().iter().find(|p| p.pid == second).unwrap().parent;
        kill(host, libc::SIGKILL);
        wait("the program to come back once more", &log, || said().len() == 5).await;
        let s = said();
        assert_eq!(s[3], s[2].replace("start", "stop"), "{s:?}");
        assert!(s[4].starts_with("start"), "{s:?}");
    }

    kill(keeper.id() as i32, libc::SIGTERM);
    assert_eq!(keeper.wait().unwrap().code(), Some(0));
    let s = said();
    assert_eq!(*s.last().unwrap(), s[s.len() - 2].replace("start", "stop"), "{s:?}");
    std::fs::remove_dir_all(root).unwrap();
}

/// Nobody else would take a window away from in front of the reversing camera.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_browser_window_does_not_outlive_the_daemon() {
    use std::os::unix::fs::PermissionsExt;
    let root = PathBuf::from(format!("/tmp/evt-window-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let browser = root.join("browser.sh");
    std::fs::write(&browser, "#!/bin/bash\ntrap '' TERM\ncat /proc/self/oom_score_adj >$D/score\necho $$ >$D/window\nwhile :; do sleep 0.05; done\n").unwrap();
    std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (port, log) = (free_port(), root.join("log"));
    let mut daemon = std::process::Command::new(env!("CARGO_BIN_EXE_evuios-daemon"))
        .args(["--bind", &format!("127.0.0.1:{port}"), "--simulate", &format!("127.0.0.1:{}", free_port()), "--store-root"])
        .arg(&root)
        .arg("--run-root")
        .arg(root.join("run"))
        .envs([("EVUIOS_CHROMIUM", &browser), ("D", &root)])
        .stdout(File::create(&log).unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    ready(&log).await;
    // Not before somebody can tell when the car backs up.
    let end = Instant::now() + Duration::from_secs(10);
    while as_owner(port, "window.open", json!({"url": "https://example.com/"})).await["result"]["opened"] != true {
        assert!(Instant::now() < end, "never opened:\n{}", read(&log));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    wait("the window", &log, || read(root.join("window")).ends_with('\n')).await;
    assert_eq!(read(root.join("score")), "800\n");
    // Longer than an idle thread of the daemon lives: only the daemon's own end counts.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let window = read(root.join("window"));
    assert!(alive(&window));
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    wait("the window to go", &log, || !std::path::Path::new("/proc").join(window.trim()).exists()).await;
    std::fs::remove_dir_all(root).unwrap();
}
