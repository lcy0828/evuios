//! Who gets in where: the browser on the car's screen, and everybody else.

mod common;

use common::{Answer, DEMO, PAGE, SITE, World, http, manifest, package};
use serde_json::json;

/// What a tunnel makes of the car's address.
const NAME: &str = "car.example.com";

fn demo() -> Vec<u8> {
    package(&manifest(DEMO, "1.0.0", "allowed", &[]), &[PAGE])
}

impl From<&Answer> for Seen {
    fn from(a: &Answer) -> Self {
        let t = a.text();
        if t.contains("\"owner\":") {
            Self::Everything
        } else if t.contains("\"reason\":\"setup_in_car\"") {
            Self::NoPasscodeYet
        } else if t.contains("\"reason\":\"passcode\"") {
            Self::Locked
        } else {
            Self::Nothing(a.status)
        }
    }
}

#[derive(Debug, PartialEq)]
enum Seen {
    Everything,
    NoPasscodeYet,
    Locked,
    Nothing(u16),
}

#[tokio::test(flavor = "multi_thread")]
async fn the_remote_entrance_never_opens_without_the_passcode() {
    let w = World::new("remote").await;
    w.install(&demo(), 1).await;
    let owner = w.core.keys.owner.clone();
    let through = async |method: &str, path: &str, more: &[(&str, &str)], body: &str| {
        let headers = [&[("X-Forwarded-For", "203.0.113.9"), ("Accept", "text/html")], more].concat();
        http(w.remote, NAME, method, path, &headers, body.as_bytes()).await
    };
    let site = format!("https://{NAME}:{}", w.remote);
    let give = async |pass: &str, page: &str| through("POST", "/api/v2/privacy/unlock", &[("Origin", page)], &json!({"passcode": pass}).to_string()).await;
    let call = json!({"method": "overview", "params": {}}).to_string();
    let o = w.open(DEMO).await;
    assert_eq!(w.call(SITE, &o.token, "files.write", json!({"path": "a.txt", "base64": "aGk="})).await["ok"], true);
    let shared = w.call(SITE, &o.token, "files.share", json!({"paths": ["a.txt"]})).await["result"]["path"].as_str().unwrap().to_owned();

    // Whoever comes first must not be the one who chooses the passcode.
    assert_eq!(Seen::from(&through("GET", "/", &[], "").await), Seen::NoPasscodeYet);
    assert_eq!(give("2468", &site).await.status, 423);
    let first = through("POST", "/api/v2/privacy/first", &[("Origin", &site)], r#"{"passcode":"2468"}"#).await;
    assert_eq!((first.status, w.core.privacy_cfg.get().has_passcode()), (403, false), "{}", first.text());
    assert_eq!(through("POST", "/api/v2/system/call", &[("X-EvuiOS-Owner", &owner)], &call).await.status, 423, "not even with the owner's key");
    assert_eq!(w.system("privacy.configure", json!({"new_passcode": "2468"})).await["ok"], true);

    for path in ["/", &shared] {
        assert_eq!(Seen::from(&through("GET", path, &[], "").await), Seen::Locked, "{path}");
    }
    assert_eq!(through("POST", "/api/v2/system/call", &[("X-EvuiOS-Owner", &owner)], &call).await.status, 423);
    // Only its own page may ask, and it has to be right.
    for (page, status) in [("https://evil.example.com", 403), ("null", 404), (&*site, 401)] {
        assert_eq!(give("1111", page).await.status, status, "{page}");
    }
    let open = give("2468", &site).await;
    assert_eq!(open.status, 200, "{}", open.text());
    let cookie = open.head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().to_owned();
    assert!(cookie.ends_with("; HttpOnly; SameSite=Strict; Secure"), "{cookie}");
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let mine = [("Cookie", cookie.as_str()), ("X-EvuiOS-Owner", owner.as_str())];

    // Everything is there, but as seen from far away, and an app has no site of its own here.
    let desk = through("GET", "/", &mine, "").await.info("__SYS__");
    assert_eq!((desk["owner"].as_str(), desk["in_car"].as_bool()), (Some(owner.as_str()), Some(false)));
    let cameras = json!({"method": "privacy.configure", "params": {"current_passcode":"2468", "remote_camera":true}}).to_string();
    assert!(!w.core.privacy_cfg.get().remote_camera);
    assert_eq!(through("POST", "/api/v2/system/call", &mine, &cameras).await.json()["ok"], false);
    assert!(!w.core.privacy_cfg.get().remote_camera);
    assert_eq!(w.system("privacy.configure", json!({"current_passcode":"2468","remote_camera":true})).await["ok"], true);
    assert!(w.core.privacy_cfg.get().remote_camera);
    let zone = json!({"method": "clock.set", "params": {"name": "Asia/Tokyo", "ahead": [[0, 32_400]]}}).to_string();
    assert_eq!(through("POST", "/api/v2/system/call", &mine, &zone).await.json()["ok"], false, "it may be somewhere else than the car");
    let put = json!({"method": "shell.open", "params": {"page": desk["page"], "app_id": DEMO}}).to_string();
    let page = through("POST", "/api/v2/system/call", &mine, &put).await.json()["result"].clone();
    assert_eq!((page["own_site"].as_bool(), page["sandbox"].as_str().unwrap().contains("allow-same-origin")), (Some(false), false), "{page}");
    let app = through("GET", page["src"].as_str().unwrap(), &[], "").await;
    assert_eq!((app.status, app.info("__EVUIOS__")["in_car"].as_bool()), (200, Some(false)));
    assert_eq!(http(w.remote, SITE, "GET", "/", &mine, b"").await.status, 403);
    // What an app gives to the owner is there too, for the browser that is open already.
    assert_eq!(through("GET", &format!("{shared}/f/0"), &mine, "").await.text(), "hi");
    // The links that a phone scans off the screen stay with the screen.
    assert_eq!(through("GET", &format!("/phone/{}", w.core.keys.pocket), &mine, "").await.status, 404);
    assert_eq!(w.http("127.0.0.1", "GET", "/", &[("X-Forwarded-For", "203.0.113.9")], b"").await.status, 403, "nor is the screen's port one for tunnels");

    // What was opened there is open nowhere else.
    assert_eq!(w.system("privacy.configure", json!({"current_passcode": "2468", "policy": "in_car_and_remote"})).await["ok"], true);
    assert_eq!(Seen::from(&w.http("127.0.0.1", "GET", "/", &mine, b"").await), Seen::Locked);
    assert_eq!(Seen::from(&through("GET", "/", &mine, "").await), Seen::Everything);

    // Whoever guesses locks out who comes the same way, not the owner in the car.
    for _ in 0..5 {
        assert_eq!(give("0000", &site).await.status, 401);
    }
    assert_eq!(give("2468", &site).await.status, 429);
    assert_eq!(Seen::from(&through("GET", "/", &mine, "").await), Seen::Everything, "who is in already stays");
    let own = format!("http://127.0.0.1:{}", w.port);
    let here = w.http("127.0.0.1", "POST", "/api/v2/privacy/unlock", &[("Origin", &own)], br#"{"passcode":"2468"}"#).await;
    assert_eq!(here.status, 200, "{}", here.text());
    let here = here.head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap().to_owned();
    let log = w.http("127.0.0.1", "GET", "/settings", &[("Cookie", &here)], b"").await;
    assert_eq!(Seen::from(&log), Seen::Everything);
    let said: Vec<String> = w.core.audit_log().list().into_iter().map(|e| e.detail).collect();
    assert!(said.iter().any(|d| d.contains("从远程打开")) && said.iter().any(|d| d.contains("连续输错")), "{said:?}");

    // Switched off: nobody, and nobody any more either.
    let off = json!({"method": "privacy.configure", "params": {"current_passcode": "2468", "remote_access": false}}).to_string();
    let r = w.http("127.0.0.1", "POST", "/api/v2/system/call", &[("Cookie", &here), ("X-EvuiOS-Owner", &owner)], off.as_bytes()).await.json();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(Seen::from(&through("GET", "/", &mine, "").await), Seen::Nothing(403));
}

/// Tests cannot come from another address, so this is what stands behind the door.
#[tokio::test(flavor = "multi_thread")]
async fn the_owners_phone_chooses_the_first_passcode_and_only_the_first() {
    use evuios_daemon::privacy::{Way, choose};
    let w = World::new("first").await;
    let phone = Way::Remote("100.64.0.99".parse().unwrap());
    assert_eq!(choose(&w.core, phone, "123").unwrap_err().0, 422);
    assert!(!w.core.privacy_cfg.get().has_passcode());
    assert!(!choose(&w.core, phone, " 2468 ").unwrap().is_empty());
    assert_eq!(choose(&w.core, phone, "9999").unwrap_err().0, 409);
    assert!(w.core.notices.list().iter().any(|n| n.text.contains("100.64.0.99")), "the owner sees it in the car");
    let site = format!("https://{NAME}:{}", w.remote);
    let open = http(w.remote, NAME, "POST", "/api/v2/privacy/unlock", &[("X-Forwarded-For", "203.0.113.9"), ("Origin", &site)], br#"{"passcode":"2468"}"#).await;
    assert_eq!(open.status, 200, "{}", open.text());
}

/// A program in the car that is not its browser, here a shell. Tunnels are of that kind.
#[cfg(target_os = "linux")]
mod programs {
    use super::*;
    use std::process::Command;

    const ASK: &str = "exec 3<>/dev/tcp/127.0.0.1/$PORT; printf '%b' \"$ASK\" >&3; cat <&3";

    fn head(method: &str, host: &str, more: &str) -> String {
        format!("{method} HTTP/1.1\\r\\nHost: {host}\\r\\nAccept: text/html\\r\\n{more}\\r\\n")
    }

    fn by_shell(port: u16, ask: &str) -> Answer {
        let out = Command::new("bash").args(["-c", ASK]).envs([("PORT", port.to_string()), ("ASK", ask.to_owned())]).output().unwrap();
        let all = String::from_utf8(out.stdout).unwrap();
        let (head, body) = all.split_once("\r\n\r\n").unwrap_or_else(|| panic!("no answer: {all} {}", String::from_utf8_lossy(&out.stderr)));
        Answer { status: head.split(' ').nth(1).unwrap().parse().unwrap(), head: head.into(), body: body.into() }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_in_the_car_is_not_its_screen() {
        let w = World::new("tunnel").await;
        let shell = std::fs::canonicalize(if std::path::Path::new("/bin/bash").exists() { "/bin/bash" } else { "/usr/bin/bash" }).unwrap();
        w.install(&demo(), 1).await;
        let owner = w.core.keys.owner.clone();
        let ask = |request: String| {
            let port = w.port;
            async move { tokio::task::spawn_blocking(move || by_shell(port, &request)).await.unwrap() }
        };

        let r = ask(head("GET /", "127.0.0.1", "")).await;
        assert_eq!(Seen::from(&r), Seen::Nothing(403));
        let t = r.text();
        assert!(t.contains(shell.to_str().unwrap()) && t.contains(&format!("端口 {}", w.remote)) && t.contains("evuios.sh browser"), "{t}");
        for (what, host, more) in [
            ("POST /api/v2/system/call", "127.0.0.1", format!("X-EvuiOS-Owner: {owner}\\r\\nContent-Length: 0\\r\\n")),
            ("GET /", SITE, String::new()),
            ("GET /settings", "localhost", String::new()),
            ("GET /healthz", "127.0.0.1", String::new()),
        ] {
            assert_eq!(ask(head(what, host, &more)).await.status, 403, "{what}");
        }
        // Its links work wherever they are opened, and it may knock at the other door.
        assert_eq!(ask(head(&format!("GET /phone/{}", w.core.keys.pocket), "127.0.0.1", "")).await.status, 200);
        let remote = w.remote;
        let r = tokio::task::spawn_blocking(move || by_shell(remote, &head("GET /", "127.0.0.1", ""))).await.unwrap();
        assert_eq!(Seen::from(&r), Seen::NoPasscodeYet);
        assert_eq!(Seen::from(&w.get("127.0.0.1", "/").await), Seen::Everything);

        // The owner says that this is the car's browser. Another process of it each time.
        let list = w.root.join(evuios_daemon::browser::FILE);
        std::fs::write(&list, format!("{}\n{}\n", std::fs::read_to_string(&list).unwrap(), shell.display())).unwrap();
        for _ in 0..2 {
            assert_eq!(Seen::from(&ask(head("GET /", "127.0.0.1", "")).await), Seen::Everything);
        }
        assert_eq!(Seen::from(&w.get("127.0.0.1", "/").await), Seen::Everything);

        // An app may well start the same browser. That does not make the app the owner.
        let script = format!("export PORT={} ASK='{}'\nsetsid bash -c '{}' >\"$EVUIOS_DATA_DIR/seen\"\ntouch \"$EVUIOS_DATA_DIR/done\"\nsleep 1000", w.port, head("GET /", "127.0.0.1", ""), ASK.replace('\'', "'\\''"));
        w.run_as_root("community.shell", &script).await;
        let data = w.core.apps.data_dir("community.shell").unwrap();
        w.until("the app to look", |_| data.join("done").exists()).await;
        let seen = std::fs::read_to_string(data.join("seen")).unwrap();
        assert!(seen.starts_with("HTTP/1.1 403") && !seen.contains(&owner), "{seen}");
        evuios_daemon::native::stop(&w.core, "community.shell").await;
    }
}
