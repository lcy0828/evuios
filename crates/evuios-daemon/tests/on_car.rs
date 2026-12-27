//! The part of `scripts/evuios.sh` that runs on the car, tried out where there is no car.

#[cfg(target_os = "linux")]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A store and a place for temporary files, with the script cut out the way `build_linux_amd64.sh` does it.
fn place(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("evt-car-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for d in ["evuios/bin", "tmp"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let all = include_str!("../../../scripts/evuios.sh");
    let (_, rest) = all.split_once("<<'REMOTE'\n").unwrap();
    let (script, _) = rest.split_once("\nREMOTE\n").unwrap();
    std::fs::write(root.join("on_car.sh"), format!("{script}\n")).unwrap();
    root
}

fn run(root: &Path, args: &[&str]) -> Output {
    let mut child = Command::new("bash")
        .arg(root.join("on_car.sh"))
        .args(args)
        .env("EVUIOS_STORE_ROOT", root.join("evuios"))
        .env("EVUIOS_RUN_ROOT", root.join("run"))
        .env("EVUIOS_BIND_ADDR", "127.0.0.1:49600")
        .env("EVUIOS_ICON_ROOTS", root.join("icons"))
        .env("TMPDIR", root.join("tmp"))
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(root.join("out")).unwrap())
        .stderr(std::fs::File::create(root.join("err")).unwrap())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(150);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > end {
            let _ = child.kill();
            panic!("{args:?} does not come to an end");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Output { status, stdout: std::fs::read(root.join("out")).unwrap(), stderr: std::fs::read(root.join("err")).unwrap() }
}

fn names(dir: &Path) -> Vec<String> {
    let mut n: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    n.sort();
    n
}

#[test]
fn status_after_a_reboot_recognises_the_installation_without_starting_it() {
    let root = place("reboot");
    let check = |state: &str| {
        let o = run(&root, &["status"]);
        let said = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success() && o.stderr.is_empty(), "{said}\n{}", String::from_utf8_lossy(&o.stderr));
        assert!(said.contains(state), "{said}");
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok();
        let number = said.lines().find_map(|s| s.strip_prefix("车机本次开机编号：")).and_then(|s| s.split('（').next());
        assert_eq!(number, boot.as_deref().and_then(|id| id.split('-').next()), "{said}");
        assert!(!root.join("run").exists());
    };
    check("已安装，未运行");
    std::fs::remove_dir(root.join("evuios/bin")).unwrap();
    check("未安装");
    let _ = std::fs::remove_dir_all(&root);
}

/// A car is rarely at hand. The one time it is, the check must not stop halfway or change anything.
#[test]
fn the_check_comes_to_its_end_on_any_computer_and_leaves_nothing_behind() {
    let root = place("probe");
    let o = run(&root, &["probe"]);
    let said = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{said}\n{}", String::from_utf8_lossy(&o.stderr));
    for part in ["系统", "开机与后台", "图标与界面", "浏览器", "车辆数据", "声音与蓝牙", "U 盘与记录仪", "网络", "EvuiOS"] {
        assert!(said.contains(&format!("【{part}】\n")), "{part} is missing:\n{said}");
    }
    assert!(said.contains("\n=== 资料 ===\n"), "{said}");
    assert_eq!(names(&root.join("evuios")), ["bin"]);
    assert_eq!(names(&root.join("tmp")), [""; 0]);
    assert!(!names(Path::new("/run")).iter().any(|n| n.starts_with("evuios-probe")));
    assert!(!root.join("run").exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// The other half of the script, for which the car is seldom at hand either.
#[test]
fn the_computer_keeps_all_that_the_car_has_said_even_if_it_stops_halfway() {
    use std::os::unix::fs::PermissionsExt;
    // The car cuts long lines, here within a letter.
    for (name, code) in [("said", 0), ("broken", 1)] {
        let root = place(name);
        let ssh = root.join("ssh");
        let text = format!("#!/bin/bash\ncat >/dev/null\nprintf '【系统】\\nhalf \\xe5\\x8d\\n=== 资料 ===\\nmore\\n'\nexit {code}\n");
        std::fs::write(&ssh, text).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/evuios.sh");
        let o = Command::new("bash").arg(script).arg("probe").env("TESLA_SSH_HELPER", &ssh).env("LC_ALL", "C.UTF-8").current_dir(&root).output().unwrap();
        let wrong = String::from_utf8_lossy(&o.stderr);
        assert!(o.stdout.starts_with("【系统】\nhalf ".as_bytes()), "{wrong}");
        assert_eq!((o.status.code(), wrong.contains("没有检查完")), (Some(code), code != 0), "{wrong}");
        assert!(!String::from_utf8_lossy(&o.stdout).contains("more"));
        let kept = names(&root).into_iter().find(|n| n.starts_with("evuios-probe-")).expect("a report");
        assert!(std::fs::read(root.join(kept)).unwrap().ends_with(b"half \xe5\x8d\n=== \xe8\xb5\x84\xe6\x96\x99 ===\nmore\n"));
        let _ = std::fs::remove_dir_all(&root);
    }
}


#[test]
fn icons_that_lead_nowhere_without_evuios_go_and_no_others() {
    let root = place("icons");
    // Version 1 only noted which apps there were.
    std::fs::create_dir_all(root.join("evuios/state")).unwrap();
    std::fs::write(root.join("evuios/state/index.json"), r#"{"installed_manifests":{"evui.old":{},"evui.taken":{}}}"#).unwrap();
    for (id, window, ours) in [
        ("evuios.hub", "evuios.hub", false),
        ("community.demo", "community.demo", true),
        ("community.demo--web-x", "community.demo--web-x", true),
        ("evui.old", "evui.old", false),
        ("evui.taken", "somebody.else", false),
        ("other.shop", "other.shop", false),
        ("tesla.theater", "tesla.theater", false),
    ] {
        let dir = root.join("icons").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config"), format!("export X11_WINDOW_NAME=\"WebApp.{window}\"\n")).unwrap();
        if ours {
            std::fs::write(dir.join("evuios"), "").unwrap();
        }
    }
    let o = run(&root, &["stop"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(names(&root.join("icons")), ["evui.taken", "other.shop", "tesla.theater"]);
    // An owner who has never allowed anything has nothing to wait for either.
    let o = run(&root, &["uninstall", "1", "0"]);
    assert!(o.status.success() && o.stderr.is_empty() && !root.join("evuios").exists(), "{}", String::from_utf8_lossy(&o.stderr));
    let _ = std::fs::remove_dir_all(&root);
}

/// Whoever clears the folder of EvuiOS must not clear what an app has put over the car's files.
#[test]
#[cfg(target_os = "linux")]
fn what_a_killed_daemon_has_left_over_the_cars_files_is_taken_off_first() {
    use common::car;
    use evuios_daemon::cover::Plan;

    let Some(it) = car::Car::new("killed", &["usr/share/a b", "usr/share/other", "usr/share/sub/c"]) else { return };
    let (it, root) = (it.locked(), place("killed"));
    let before = car::everything(&it.at(""));
    let put = |app: &str, files: &[&str]| {
        let dir = root.join("run/modules").join(app);
        for f in files {
            let p = dir.join("files").join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, app).unwrap();
        }
        Plan::new(&dir.join("files"), &it.at(""), &[]).unwrap().put_on(&dir.join("work")).unwrap();
    };
    put("one", &["usr/share/a b", "usr/share/new"]);
    put("two", &["usr/share/a b", "usr/share/sub/c", "usr/share/sub/new"]);
    assert_eq!((it.read("usr/share/a b"), it.read("usr/share/new"), it.read("usr/share/sub/c")), ("two".into(), "one".into(), "two".into()));
    let o = run(&root, &["stop"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(car::everything(&it.at("")), before);
    assert!(!root.join("run").exists());
    // There is nothing to take off now, and nothing in the way either.
    assert!(run(&root, &["stop"]).status.success());
    let _ = std::fs::remove_dir_all(&root);
}

/// From the first day to the last, with the real program and the real script.
#[cfg(target_os = "linux")]
mod life {
    use std::fs;

    use serde_json::{Value, json};

    use super::*;
    use crate::common::car::{Car, everything};
    use crate::common::{DEMO, PAGE, children, http, kill, manifest, package, signature};
    use evuios_daemon::procs;

    const PORT: u16 = 49600;

    /// What `build_linux_amd64.sh` makes, as far as the script looks at it, where the computer puts it.
    /// Answers how large it is.
    fn deliver(root: &Path, version: &str) -> String {
        let (from, to) = (root.join("package/evuios"), root.join("evuios/.incoming"));
        for d in ["bin", "scripts", "local-repos", "apps/evuios.hub", "apps/EvuiOSHub"] {
            fs::create_dir_all(from.join(d)).unwrap();
        }
        fs::copy(env!("CARGO_BIN_EXE_evuios-daemon"), from.join("bin/evuios-daemon")).unwrap();
        fs::write(from.join("bin/version"), version).unwrap();
        fs::write(from.join("apps/evuios.hub/config"), include_str!("../../../apps/evuios.hub/config")).unwrap();
        fs::write(from.join("apps/evuios.hub/webapp.json"), include_str!("../../../apps/evuios.hub/webapp.json")).unwrap();
        fs::write(from.join("apps/evuios.hub/icon.png"), include_bytes!("../../../apps/evuios.hub/icon.png")).unwrap();
        fs::copy(root.join("on_car.sh"), from.join("scripts/on_car.sh")).unwrap();
        fs::write(from.join("scripts/run_evuios_on_car.sh"), include_str!("../../../scripts/run_evuios_on_car.sh")).unwrap();
        fs::create_dir_all(&to).unwrap();
        let packed = to.join("package");
        assert!(Command::new("tar").arg("-czf").arg(&packed).arg("-C").arg(root.join("package")).arg("evuios").status().unwrap().success());
        fs::remove_dir_all(root.join("package")).unwrap();
        fs::metadata(&packed).unwrap().len().to_string()
    }

    fn done(root: &Path, args: &[&str]) -> String {
        let o = run(root, args);
        let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        let log = fs::read_to_string(root.join("run/evuios-daemon.log")).unwrap_or_default();
        assert!(o.status.success() && err.is_empty(), "{args:?}: {out}{err}{log}");
        out.into_owned()
    }

    /// Whom the script tells to stop EvuiOS.
    fn told(root: &Path) -> i32 {
        fs::read_to_string(root.join("run/daemon.pid")).unwrap().trim().parse().unwrap()
    }

    /// The runsvdir and the runsv, where there are such, and below them the keeper and EvuiOS itself.
    fn layers(root: &Path) -> (Vec<i32>, i32, i32) {
        let told = told(root);
        let outer = if procs::named("runsv").contains(&told) { vec![procs::parent(told).unwrap(), told] } else { vec![] };
        let first = |p: i32| children(p as u32).first().copied().unwrap_or_default();
        let keeper = if outer.is_empty() { told } else { first(told) };
        (outer, keeper, first(keeper))
    }

    /// As the owner in front of the car's screen, who has just opened EvuiOS there.
    async fn owner() -> String {
        http(PORT, "127.0.0.1", "GET", "/", &[], b"").await.info("__SYS__")["owner"].as_str().unwrap().to_owned()
    }

    async fn system(method: &str, params: Value) -> Value {
        let body = json!({"method": method, "params": params}).to_string();
        let r = http(PORT, "127.0.0.1", "POST", "/api/v2/system/call", &[("X-EvuiOS-Owner", &owner().await)], body.as_bytes()).await.json();
        assert_eq!(r["ok"], true, "{method}: {r}");
        r["result"].clone()
    }

    async fn install(packed: &[u8]) {
        let headers = [("X-EvuiOS-Owner", owner().await), ("X-EvuiOS-Signature", signature(packed, 9))];
        let headers: Vec<_> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let held = http(PORT, "127.0.0.1", "POST", "/api/v2/system/upload", &headers, packed).await.json();
        system("store.install", json!({"id": held["result"]["id"]})).await;
    }

    async fn is_on() {
        for _ in 0..200 {
            let m = &system("app.detail", json!({"app_id": DEMO})).await["module"];
            if m["on"] == true {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{}", system("app.detail", json!({"app_id": DEMO})).await);
    }

    /// What an app has changed in the car stays as long as EvuiOS goes on, and no longer.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_apps_have_changed_in_the_car_outlives_a_version_but_not_evuios() {
        let Some(car) = Car::new("life", &["usr/share/a", "usr/share/b"]) else { return };
        if std::net::TcpListener::bind(("127.0.0.1", PORT)).is_err() {
            return eprintln!("skipped, because something else is where EvuiOS has to be");
        }
        let (car, root) = (car.locked(), place("life"));
        fs::remove_dir(root.join("evuios/bin")).unwrap();
        let (before, notes) = (everything(&car.at("")), car.0.join("notes"));
        let noted = || {
            let all = fs::read_to_string(&notes).unwrap_or_default();
            let _ = fs::remove_file(&notes);
            all.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        fs::create_dir(root.join("icons")).unwrap();
        let icons = || names(&root.join("icons"));

        let size = deliver(&root, "1");
        let said = done(&root, &["activate", "1", &size]);
        assert!(said.contains("已启动，版本") && said.contains("设置隐私密码"), "{said}");
        assert!(said.contains("已找到 EvuiOS 图标和配置文件"), "{said}");
        let icon = root.join("icons/evuios.hub/icon.png");
        fs::remove_file(&icon).unwrap();
        assert!(done(&root, &["status"]).contains("缺少 EvuiOS 图标或配置文件"));
        fs::copy(root.join("evuios/apps/evuios.hub/icon.png"), icon).unwrap();
        assert!(!root.join("evuios/.previous").exists(), "there is nothing to go back to");
        done(&root, &["browser", std::env::current_exe().unwrap().to_str().unwrap()]);

        let share = car.at("usr/share");
        let below = format!("m/files{}", share.display());
        let mut m = manifest(DEMO, "1.0.0", "allowed", &["root"]);
        m["module"] = json!({"files": "m/files", "start": "m/start", "stop": "m/stop"});
        let script = |name: &str| format!("#!/bin/bash\necho \"{name} $(cat '{}/a')\" >>'{}'\n", share.display(), notes.display()).into_bytes();
        let (a, new, start, stop) = (format!("{below}/a"), format!("{below}/new"), script("start"), script("stop"));
        let packed = package(&m, &[PAGE, (&a, b"mine"), (&new, b"new"), ("m/start", &start), ("m/stop", &stop)]);
        install(&packed).await;
        system("app.set_grant", json!({"app_id": DEMO, "cap": "root", "grant": "always"})).await;
        is_on().await;
        assert_eq!((car.read("usr/share/a"), car.read("usr/share/new"), noted()), ("mine".into(), "new".into(), vec!["start mine".to_owned()]));
        assert_eq!(icons(), [DEMO, "evuios.hub"]);

        // Locked with Sentry Mode on, the car kills what hangs directly below process 1 and is no runsvdir.
        // Whatever else may end, there is somebody to start it again.
        let (outer, keeper, daemon) = layers(&root);
        match &outer[..] {
            [] => eprintln!("without runit, which this computer does not have"),
            [dir, _] => {
                assert!(procs::named("runsvdir").contains(dir));
                kill(keeper, libc::SIGKILL);
                let end = Instant::now() + Duration::from_secs(20);
                while [0, daemon].contains(&layers(&root).2) || tokio::net::TcpStream::connect(("127.0.0.1", PORT)).await.is_err() {
                    assert!(Instant::now() < end, "{}", fs::read_to_string(root.join("run/evuios-daemon.log")).unwrap());
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                assert_eq!(layers(&root).0, outer);
                is_on().await;
                assert_eq!(noted(), ["stop real:usr/share/a", "start mine"]);
            }
            _ => unreachable!(),
        }

        // Somebody else takes over, twice, and nobody who uses the car can tell.
        let (changed, first) = (everything(&car.at("")), told(&root));
        let size = deliver(&root, "2");
        assert!(done(&root, &["activate", "1", &size]).contains("已启动，版本"));
        let second = told(&root);
        assert_eq!(everything(&car.at("")), changed);
        is_on().await;
        done(&root, &["start"]);
        assert_ne!((first, second), (second, told(&root)));
        is_on().await;
        assert_eq!((everything(&car.at("")), noted()), (changed.clone(), vec![]));
        assert!(!root.join("run/again").exists());

        // An older version may not know how to go on from there, nor of what has come since.
        install(&package(&manifest("community.later", "1.0.0", "allowed", &[]), &[PAGE])).await;
        assert_eq!(icons(), [DEMO, "community.later", "evuios.hub"]);
        assert!(done(&root, &["roll_back"]).contains("已退回"));
        // They come right after it has started, and that can be a moment later.
        for _ in 0..200 {
            if icons().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(icons(), [DEMO, "evuios.hub"]);
        assert!(!root.join("evuios/apps/community.later").exists());
        assert_eq!(fs::read_to_string(root.join("evuios/bin/version")).unwrap(), "1");
        is_on().await;
        assert_eq!(noted(), ["stop real:usr/share/a", "start mine"]);

        let (outer, keeper, daemon) = layers(&root);
        assert!(done(&root, &["stop"]).contains("已停止"));
        assert!(!procs::numbers().any(|p| outer.contains(&p) || [keeper, daemon].contains(&p)));
        assert_eq!((everything(&car.at("")), noted()), (before.clone(), vec!["stop real:usr/share/a".to_owned()]));
        assert!(!root.join("run").exists() && icons().is_empty());
        assert!(done(&root, &["status"]).contains("已安装，未运行"));

        // The day it goes, nobody is left to put anything back.
        done(&root, &["start"]);
        is_on().await;
        let (outer, keeper, daemon) = layers(&root);
        // The keeper comes last, or EvuiOS would still tidy up.
        outer.into_iter().chain([daemon, keeper]).for_each(|p| kill(p, libc::SIGKILL));
        assert_eq!(car.read("usr/share/a"), "mine");
        assert!(done(&root, &["uninstall", "0", "0"]).contains("已卸载"));
        assert_eq!(everything(&car.at("")), before);
        assert!(!root.join("run").exists() && !root.join("evuios/bin").exists() && root.join("evuios/state/settings.json").exists());
        assert!(icons().is_empty() && noted() == ["start mine"]);

        // It comes back one day. What the owner has said still counts, only the programs are not there.
        let size = deliver(&root, "3");
        done(&root, &["activate", "1", &size]);
        let r = http(PORT, "127.0.0.1", "GET", &format!("/open/{DEMO}"), &[], b"").await;
        assert!(r.status == 503 && r.text().contains("再装一次"), "{}", r.text());
        (m["version"], m["cleanup"]) = (json!("1.1.0"), json!("undo"));
        let undo = format!("#!/bin/bash\necho \"undone $EVUIOS_DELETE_DATA\" >>'{}'\n", notes.display());
        install(&package(&m, &[PAGE, (&a, b"mine"), (&new, b"new"), ("m/start", &start), ("m/stop", &stop), ("undo", undo.as_bytes())])).await;
        is_on().await;
        assert_eq!((icons(), noted()), (vec![DEMO.to_owned(), "evuios.hub".into()], vec!["start mine".to_owned()]));

        // What else apps have changed only they can undo, and only while EvuiOS is there.
        done(&root, &["stop"]);
        let o = run(&root, &["uninstall", "1", "0"]);
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("请先用 start 启动"));
        done(&root, &["start"]);
        is_on().await;
        noted();
        let said = done(&root, &["uninstall", "1", "0"]);
        assert!(said.contains("最多两分钟") && !said.contains("没有恢复完"), "{said}");
        assert_eq!(noted(), ["stop real:usr/share/a", "undone 1"]);
        assert!(!root.join("evuios").exists() && !root.join("run").exists() && icons().is_empty());
        assert_eq!(everything(&car.at("")), before);
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_browser_is_noted_once_and_only_if_there_is_such_a_program() {
    let root = place("browser");
    let there = std::fs::canonicalize("/bin/sh").unwrap();
    let list = root.join("evuios/browsers");
    for none in ["/no/such/program", "/etc/hosts", "/etc"] {
        assert!(!run(&root, &["browser", none]).status.success(), "{none}");
        assert!(!list.exists());
    }
    for _ in 0..2 {
        assert!(run(&root, &["browser", "/bin/sh"]).status.success());
    }
    assert_eq!(std::fs::read_to_string(&list).unwrap(), format!("{}\n", there.display()));
    let _ = std::fs::remove_dir_all(&root);
}
