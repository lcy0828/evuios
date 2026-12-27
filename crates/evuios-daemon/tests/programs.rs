//! Programs that come with an app: when they may run, what they can ask of EvuiOS, and what is kept from them.

mod common;

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use common::{DEMO, PAGE, SITE, TALK, World, manifest, package, with_program};
use evpkg_spec::Cap;
use evuios_daemon::{native, program_door, store};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// What the program has kept under this name in its folder.
async fn kept(w: &World, app_id: &str, name: &str) -> String {
    let path = w.core.apps.data_dir(app_id).unwrap().join(name);
    let end = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(Instant::now() < end, "never kept {name}: {:?} {:?}", w.core.native.view(&w.core, app_id), w.core.logs.after(app_id, 0));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    std::fs::read_to_string(path).unwrap()
}

fn runs(w: &World) -> bool {
    w.core.native.is_running(DEMO)
}

fn is_there(pid: &str) -> bool {
    // SAFETY: signal 0 only asks.
    unsafe { libc::kill(pid.trim().parse().expect("a number"), 0) == 0 }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_wants_every_right_waits_for_the_owner() {
    let w = World::new("waits").await;
    let script = "trap 'echo bye; exit 0' TERM\necho '{\"state\":\"up\"}' >\"$EVUIOS_RUNTIME_DIR/status.json\"\nwhile :; do sleep 0.05; done";
    assert_eq!(w.install(&with_program(DEMO, true, script), 1).await["ok"], true);
    let detail = async || w.system("app.detail", json!({"app_id": DEMO})).await["result"].clone();
    let d = detail().await;
    assert_eq!((&d["high"], &d["native"]["running"], &d["native"]["waiting"]), (&json!(true), &json!(false), &json!(true)), "{d}");
    assert_eq!(w.system("overview", json!({})).await["result"]["wants"][0]["titles"], json!(["最高权限"]));

    // As soon as the owner has the app in front of them.
    let mut o = w.open(DEMO).await;
    let token = o.token.clone();
    let p = w.answer(&mut o, "every_time").await;
    assert_eq!(p["title"], "“演示”想要使用最高权限");
    assert!(p["caution"].as_str().unwrap().contains("包括其他应用的数据") && p["code"].is_null(), "{p}");
    let status = async || w.call(SITE, &token, "native.status", json!({})).await["result"].clone();
    w.until("it to run", runs).await;
    while status().await["status"]["state"] != "up" {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(status().await, json!({"running": true, "waiting": false, "reason": null, "status": {"state": "up"}}));
    assert!(!detail().await.to_string().contains("\"state\""), "what it says is between the program and its page");

    // "Only this once" is over when it ends.
    let control = async |action: &str| w.call(SITE, &token, "native.control", json!({"action": action})).await;
    assert_eq!(control("stop").await["result"]["running"], false);
    assert!(w.system("app.logs", json!({"app_id": DEMO})).await.to_string().contains("bye"));
    for (value, ok) in [("cancel", false), ("always", true)] {
        let (r, _) = tokio::join!(control("start"), w.answer(&mut o, value));
        assert_eq!(r["ok"], ok, "{r}");
        assert!(ok || r["error"]["code"] == "cancelled_by_owner" && !runs(&w), "{r}");
    }
    w.until("it to run again", runs).await;
    for action in ["restart", "stop", "start"] {
        let r = tokio::time::timeout(Duration::from_secs(5), control(action)).await.expect("nobody is asked again");
        assert_eq!(r["ok"], true, "{r}");
    }
    w.until("it to run once more", runs).await;

    // What the owner decides in the settings is done at once, both ways.
    w.agree(DEMO, "root", "deny").await;
    w.until("it to end", |w| !runs(w)).await;
    assert_eq!(control("start").await["error"]["code"], "permission_denied");
    let s = status().await;
    assert!(s["waiting"] == false && s["reason"].as_str().unwrap().contains("没有允许"), "{s}");
    w.agree(DEMO, "root", "always").await;
    w.until("it to come back", runs).await;
    // As with everything in the background.
    w.system("app.set_background", json!({"app_id": DEMO, "on": false})).await;
    assert!(!runs(&w));
    for action in ["start", "restart"] {
        let r = control(action).await;
        assert!(r["error"]["code"] == "permission_denied" && r["error"]["message"] == status().await["reason"], "{r}");
        assert!(r["error"]["message"].as_str().unwrap().contains("后台运行关着") && !runs(&w), "{r}");
    }
    w.system("app.set_background", json!({"app_id": DEMO, "on": true})).await;
    w.until("it to run as before", runs).await;
}

/// It is not tried again, and the owner can tell whose words these are.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_does_not_suit_the_car_says_why() {
    let w = World::new("unsuited").await;
    for (id, status, reason) in [
        ("community.new", r#"{"message":"要“新款”的车"}"#, "这台车不支持，程序说的是“要‘新款’的车”"),
        ("community.old", r#"{"message":""}"#, "这台车不支持"),
    ] {
        let script = format!("echo >>\"$EVUIOS_DATA_DIR/tries\"\necho '{status}' >\"$EVUIOS_RUNTIME_DIR/status.json\"\nexit 3");
        assert_eq!(w.install(&with_program(id, true, &script), 1).await["ok"], true);
        w.agree(id, "root", "always").await;
        w.until("it to give up", |w| w.core.native.view(&w.core, id)["reason"].as_str().is_some_and(|r| r.starts_with("这台车"))).await;
        assert_eq!(w.core.native.view(&w.core, id)["reason"], reason);
        assert_eq!(kept(&w, id, "tries").await, "\n");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_is_as_much_a_part_of_its_app_as_the_page() {
    let w = World::new("part").await;
    let script = [
        "#!/bin/bash\n", TALK, r#"
call storage.set '{"key":"a","value":5}' >/dev/null
call vehicle.vin.get '{}' | keep refused
call permissions.request '{"cap":"location"}' | keep later
call share.receive '{}' | keep page-only
(EVUIOS_API=${EVUIOS_API%/*}/0000; call system.info '{}') | keep wrong
ask GET events ''
exec 4<&3
echo | keep ready
while IFS= read -r line <&4; do
  case $line in
    *plugin.message*) call plugin.send '{"message":"heard"}' >/dev/null ;;
    *actions.run*) run=${line#*\"run\":\"}; call actions.answer "{\"run\":\"${run%%\"*}\",\"ok\":true}" >/dev/null ;;
  esac
done"#,
    ]
    .concat();
    let mut m = manifest(DEMO, "1.0.0", "allowed", &["root", "location"]);
    m["native"] = json!({"service": "native/run.sh", "root": true});
    m["provides"] = json!({"actions": [{"id": "lift", "title": "打开", "confirm": false}]});
    assert_eq!(w.install(&package(&m, &[PAGE, ("native/run.sh", script.as_bytes())]), 1).await["ok"], true);
    w.agree(DEMO, "root", "always").await;
    kept(&w, DEMO, "ready").await;

    // It has the permissions of the app, and nobody can be asked through it.
    for (name, code) in [("refused", "not_declared"), ("later", "permission_required"), ("page-only", "not_supported"), ("wrong", "EVUIOS_API")] {
        let said = kept(&w, DEMO, name).await;
        assert!(said.contains(code), "{name}: {said}");
    }
    assert!(w.core.wants.has(DEMO, &Cap::Location.into()));

    // Another app asks it for something, although it has neither a page nor a plugin.
    w.install(&package(&manifest("community.other", "1.0.0", "allowed", &["actions"]), &[PAGE]), 2).await;
    w.agree("community.other", "actions", "always").await;
    let other = w.open("community.other").await;
    let r = w.call("community--other.localhost", &other.token, "actions.run", json!({"action": "community.demo/lift"})).await;
    assert_eq!(r["ok"], true, "{r}");

    // Both keep the same things, and talk to each other.
    let o = w.open(DEMO).await;
    assert_eq!(w.call(SITE, &o.token, "storage.get", json!({"key": "a"})).await["result"]["value"], 5);
    let mut page = w.events(SITE, &format!("/api/v2/events?s={}", o.token)).await;
    assert_eq!(w.call(SITE, &o.token, "plugin.send", json!({"message": {"n": 1}})).await["ok"], true);
    assert_eq!(page.next("plugin.message").await, json!({"from": "program", "message": "heard"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_with_every_right_is_read_and_agreed_to_by_the_owner() {
    let w = World::new("rootrun").await;
    let hello = ("bin/hello.sh", b"#!/bin/sh\necho \"hello $1\"\n".as_slice());
    assert_eq!(w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["root"]), &[PAGE, hello]), 1).await["ok"], true);
    let mut o = w.open(DEMO).await;
    let token = o.token.clone();
    let run = async |p: Value| w.call(SITE, &token, "root.run", p).await;
    // What cannot work is not worth a question.
    assert_eq!(run(json!({"command": " "})).await["error"]["code"], "invalid_params");

    let what = json!({"command": "echo \"$1\"; cat; echo oops >&2; exit 4", "args": ["a  b"], "stdin": "typed\n"});
    let (r, p) = tokio::join!(run(what.clone()), w.answer(&mut o, "every_time"));
    assert_eq!(p["title"], "“演示”想要以最高权限执行一条命令");
    assert_eq!(p["code"], "echo \"$1\"; cat; echo oops >&2; exit 4\n$1 = a  b\n标准输入：\ntyped\n");
    assert_eq!(r["result"], json!({"code": 4, "stdout": "a  b\ntyped\n", "stderr": "oops\n", "truncated": false}), "{r}");
    let (r, p) = tokio::join!(run(json!({"command": "exit"})), w.answer(&mut o, "always"));
    assert!(r["result"]["code"] == 0 && p["code"] == "exit" && p["choices"][1]["label"] == "以后不再问", "{r} {p}");
    let log = w.system("audit.list", json!({})).await.to_string();
    assert!(log.contains("以最高权限执行一条命令：echo \\\"$1\\\"; cat; echo oops >&2; exit 4 $1 = a b"), "{log}");

    // From here on nobody is asked. Its own programs can be run, and it starts in its own folder.
    let r = run(json!({"command": "\"$EVUIOS_APP_DIR/bin/hello.sh\" you; pwd"})).await;
    let folder = std::fs::canonicalize(w.core.apps.data_dir(DEMO).unwrap()).unwrap();
    assert_eq!(r["result"]["stdout"], format!("hello you\n{}\n", folder.display()), "{r}");
    let r = run(json!({"command": "head -c 5000000 /dev/zero | tr '\\0' x"})).await;
    assert_eq!((r["result"]["stdout"].as_str().unwrap().len(), &r["result"]["truncated"]), (4 << 20, &json!(true)));

    // It ends when its time is up, and what it has started ends with it.
    let long = json!({"command": "sleep 1000 & echo $! >pid.new; mv pid.new pid; wait", "timeout_s": 1});
    let r = run(long.clone()).await;
    assert_eq!(r["error"]["code"], "timeout", "{r}");
    assert!(!is_there(&kept(&w, DEMO, "pid").await));
    // Or when the owner takes it back.
    std::fs::remove_file(folder.join("pid")).unwrap();
    let mut long = long;
    long["timeout_s"] = json!(100);
    let back = async {
        kept(&w, DEMO, "pid").await;
        assert_eq!(w.core.root.processes().len(), 1);
        w.agree(DEMO, "root", "deny").await;
    };
    let (r, ()) = tokio::join!(run(long), back);
    assert_eq!(r["error"]["code"], "permission_denied", "{r}");
    assert!(!is_there(&std::fs::read_to_string(folder.join("pid")).unwrap()) && w.core.root.processes().is_empty());
    assert_eq!(run(what).await["error"]["code"], "permission_denied");
}

/// Something at home. It answers a request with what it was asked, and gives everything else back.
async fn at_home() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut b = vec![0; 4096];
                while let Ok(n) = s.read(&mut b).await && n > 0 {
                    if b.starts_with(b"GET ") {
                        let _ = s.write_all(&[b"HTTP/1.1 200 OK\r\n\r\n", &b[..n]].concat()).await;
                        return;
                    }
                    let _ = s.write_all(&b[..n]).await;
                }
            });
        }
    });
    port
}

/// Everything until the other side ends it.
async fn rest(s: &mut TcpStream) -> String {
    let mut all = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut all)).await.expect("an end").unwrap();
    String::from_utf8_lossy(&all).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_only_way_out_leads_where_the_app_may_go() {
    let w = World::dev("wayout").await;
    let port = at_home().await;
    w.core.devices.remember("nas.local", Ipv4Addr::LOCALHOST);
    w.install(&package(&manifest(DEMO, "1.0.0", "allowed", &["network", "network.local"]), &[PAGE]), 1).await;
    let here = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let door = program_door::open(&w.core, DEMO, here(), true).unwrap();
    let env: BTreeMap<_, _> = door.environment().into_iter().collect();
    let proxy = env["https_proxy"].strip_prefix("http://").unwrap().to_owned();
    assert_eq!((&env["HTTP_PROXY"], &env["ALL_PROXY"]), (&format!("http://{proxy}"), &format!("socks5h://{proxy}")));
    let say = async |bytes: &[u8]| {
        let mut s = TcpStream::connect(&proxy).await.unwrap();
        s.write_all(bytes).await.unwrap();
        s
    };

    // The owner has not decided yet. The program is told, and so are they, later.
    let plain = format!("GET http://nas.local:{port}/a?b=1 HTTP/1.1\r\nHost: nas.local\r\nProxy-Connection: keep-alive\r\nProxy-Authorization: x\r\nX-A: 1\r\nConnection: keep-alive\r\n\r\n");
    let r = rest(&mut say(plain.as_bytes()).await).await;
    assert!(r.starts_with("HTTP/1.1 403") && r.contains("车主还没有决定"), "{r}");
    assert!(w.core.wants.has(DEMO, &Cap::NetworkLocal.into()));
    w.agree(DEMO, "network.local", "always").await;
    let r = rest(&mut say(plain.as_bytes()).await).await;
    assert_eq!(r, format!("HTTP/1.1 200 OK\r\n\r\nGET /a?b=1 HTTP/1.1\r\nHost: nas.local:{port}\r\nX-A: 1\r\nConnection: close\r\n\r\n"));

    // Anything encrypted, and anything that is not a website.
    let tunnel = async || {
        let mut s = say(format!("CONNECT nas.local:{port} HTTP/1.1\r\n\r\nhi").as_bytes()).await;
        let mut b = [0; 41];
        s.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"HTTP/1.1 200 Connection established\r\n\r\nhi");
        s
    };
    let socks = async |what: u8, to: &[u8], port: u16| {
        let mut s = say(&[5, 2, 2, 0]).await;
        let mut b = [0; 2];
        s.read_exact(&mut b).await.unwrap();
        assert_eq!(b, [5, 0]);
        s.write_all(&[&[5, what, 0], to, &port.to_be_bytes()].concat()).await.unwrap();
        let mut b = [0; 10];
        s.read_exact(&mut b).await.unwrap();
        (b[1], s)
    };
    let (code, mut s) = socks(1, b"\x03\x09nas.local", port).await;
    assert_eq!(code, 0);
    let mut open = tunnel().await;
    for s in [&mut s, &mut open] {
        s.write_all(b"ping").await.unwrap();
        let mut b = [0; 4];
        s.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ping");
    }

    // Neither the car nor a website that the owner has not been told of.
    for (to, why) in [("example.org:443", "example.org"), ("127.0.0.1:4035", "车"), ("192.168.90.100:22", "车"), ("[::1]:80", "车"), ("nowhere", "主机:端口")] {
        let r = rest(&mut say(format!("CONNECT {to} HTTP/1.1\r\n\r\n").as_bytes()).await).await;
        assert!((r.starts_with("HTTP/1.1 403") || to == "nowhere") && r.contains(why), "{to}: {r}");
    }
    assert_eq!(socks(1, &[1, 127, 0, 0, 1], 4035).await.0, 2);
    assert_eq!(socks(3, &[1, 0, 0, 0, 0], 0).await.0, 7, "single packets");
    assert!(w.core.logs.after(DEMO, 0).iter().any(|l| l.text.contains("连接 example.org:443 → network_blocked")));

    // What was allowed ends when it no longer is, and when the program ends.
    w.agree(DEMO, "network.local", "deny").await;
    for s in [&mut s, &mut open] {
        assert_eq!(rest(s).await, "");
    }
    w.agree(DEMO, "network.local", "always").await;
    let mut open = tunnel().await;
    drop(door);
    assert_eq!(rest(&mut open).await, "");
    assert!(TcpStream::connect(&proxy).await.is_err());

    // Whoever has the network of the car needs none of this.
    let door = program_door::open(&w.core, DEMO, here(), false).unwrap();
    let env = door.environment();
    assert!(env.len() == 1 && env[0].0 == "EVUIOS_API", "{env:?}");
    let at = env[0].1.strip_prefix("http://").unwrap().split('/').next().unwrap().to_owned();
    for ask in [plain, "CONNECT nas.local:80 HTTP/1.1\r\n\r\n".into()] {
        let mut s = TcpStream::connect(&at).await.unwrap();
        s.write_all(ask.as_bytes()).await.unwrap();
        let r = rest(&mut s).await;
        assert!(r.starts_with("HTTP/1.1 404"), "{r}");
    }
}

/// The folder of an app is also that of its program, which can change it at any time.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_app_has_stored_leads_nowhere_else() {
    use std::os::unix::fs::symlink;
    let w = World::new("nowhere").await;
    for id in [DEMO, "community.other"] {
        w.install(&package(&manifest(id, "1.0.0", "allowed", &[]), &[PAGE]), 1).await;
    }
    let (own, other) = (w.core.apps.data_dir(DEMO).unwrap(), w.core.apps.data_dir("community.other").unwrap());
    std::fs::write(other.join("kv.json"), r#"{"a":"secret"}"#).unwrap();
    symlink(other.join("kv.json"), own.join("kv.json")).unwrap();
    let o = w.open(DEMO).await;
    let call = async |method: &str, params: Value| w.call(SITE, &o.token, method, params).await;
    assert_eq!(call("storage.get", json!({"key": "a"})).await["result"]["value"], Value::Null);
    for file in ["mine.txt", "later.txt"] {
        assert_eq!(call("files.write", json!({"path": file, "base64": "bWluZQ=="})).await["ok"], true);
    }
    symlink(other.join("kv.json"), own.join("files/link")).unwrap();
    symlink(&other, own.join("files/away")).unwrap();
    for path in ["link", "away/kv.json"] {
        for (method, params) in [("files.read", json!({"path": path})), ("files.share", json!({"paths": [path]}))] {
            let r = call(method, params).await;
            assert_eq!(r["error"]["message"], "文件不存在", "{method} {path}: {r}");
        }
    }
    assert_eq!(call("files.write", json!({"path": "away/new", "base64": "bWluZQ=="})).await["ok"], false);
    let list = call("files.list", json!({})).await["result"]["files"].clone();
    let list: Vec<_> = list.as_array().unwrap().iter().map(|f| (f["path"].as_str().unwrap(), f["size"].as_u64().unwrap())).collect();
    assert_eq!(list, [("later.txt", 4), ("mine.txt", 4)]);

    // Nor does it afterwards, once the owner has agreed to hand something over.
    let shared = call("files.share", json!({"paths": ["mine.txt", "later.txt"]})).await["result"]["path"].as_str().unwrap().to_owned();
    std::fs::remove_file(own.join("files/later.txt")).unwrap();
    symlink(other.join("kv.json"), own.join("files/later.txt")).unwrap();
    let (first, second) = (w.get("192.168.1.9", &format!("{shared}/f/0")).await, w.get("192.168.1.9", &format!("{shared}/f/1")).await);
    assert_eq!((first.status, first.text().as_str(), second.status), (200, "mine", 404), "{}", second.text());
    assert!(first.head.contains("application/octet-stream"), "{}", first.head);

    // What it saves now is its own, and that of the other app is as it was.
    assert_eq!(call("storage.set", json!({"key": "a", "value": 1})).await["ok"], true);
    assert_eq!(std::fs::read_to_string(other.join("kv.json")).unwrap(), r#"{"a":"secret"}"#);
    assert_eq!(call("storage.get", json!({"key": "a"})).await["result"]["value"], 1);
}

/// `program` runs next to the page, `cleanup` once at the end.
fn that_tidies_up(app_id: &str, root: bool, program: &str, cleanup: &str) -> Vec<u8> {
    let mut m = manifest(app_id, "1.0.0", "allowed", if root { &["root"] } else { &[] });
    m["native"] = json!({"service": "native/run.sh", "root": root});
    m["cleanup"] = json!("native/undo.sh");
    let bash = |script: &str| format!("#!/bin/bash\n{script}\n").into_bytes();
    package(&m, &[PAGE, ("native/run.sh", &bash(program)), ("native/undo.sh", &bash(cleanup))])
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_puts_things_back_before_it_goes() {
    let w = World::new("undo").await;
    let at = |name: &str| w.root.join(name).display().to_string();
    let lines = |name: &str| std::fs::read_to_string(w.root.join(name)).unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();
    let program = format!("trap 'sleep 0.3; echo stopped >>{0}; exit 0' TERM\necho mine >\"$EVUIOS_DATA_DIR/note\"; echo changed >>{0}\nwhile :; do sleep 0.05; done", at("done"));
    let undo = format!("touch {1}; until [ -e {2} ]; do sleep 0.02; done; echo \"undone $EVUIOS_DELETE_DATA $(cat \"$EVUIOS_DATA_DIR/note\")\" >>{0}", at("done"), at("begun"), at("go"));
    assert_eq!(w.install(&that_tidies_up(DEMO, true, &program, &undo), 1).await["ok"], true);
    let detail = async || w.system("app.detail", json!({"app_id": DEMO})).await["result"].clone();
    assert_eq!(detail().await["cleanup"], "own", "nobody has allowed it anything");
    w.agree(DEMO, "root", "always").await;
    assert_eq!(detail().await["cleanup"], "root");
    let o = w.open(DEMO).await;
    w.until("it to change something", |_| lines("done") == ["changed"]).await;
    let meanwhile = async {
        w.until("it to put things back", |w| w.root.join("begun").exists()).await;
        // Its page is still there, and must not undo the undoing.
        assert_eq!(w.call(SITE, &o.token, "native.control", json!({"action": "start"})).await["result"]["running"], false);
        assert_eq!(w.call(SITE, &o.token, "root.run", json!({"command": "true"})).await["error"]["message"], "应用正在卸载");
        let again = w.system("app.uninstall", json!({"app_id": DEMO})).await;
        assert!(again["error"].to_string().contains("正在卸载“演示”"), "{again}");
        std::fs::write(w.root.join("go"), "").unwrap();
    };
    let (r, ()) = tokio::join!(w.system("app.uninstall", json!({"app_id": DEMO, "delete_data": true})), meanwhile);
    assert_eq!(r["result"], json!({"left": null}), "{r}");
    assert_eq!(lines("done"), ["changed", "stopped", "undone 1 mine"]);
    assert!(w.core.apps.get(DEMO).is_none() && !native::folder(&w.core, DEMO).exists());

    // Neither does what it still wanted to know outlive it.
    assert_eq!(w.install(&that_tidies_up(DEMO, true, "sleep 1000", "exit"), 1).await["ok"], true);
    let mut o = w.open(DEMO).await;
    let id = o.events.next("prompt").await["id"].clone();
    assert_eq!(w.system("app.uninstall", json!({"app_id": DEMO})).await["result"]["left"], Value::Null);
    assert_eq!(o.events.next("prompt.closed").await["id"], id);
    assert_eq!(w.system("prompt.answer", json!({"id": id, "value": "always"})).await["result"]["taken"], false);
    let r = w.system("app.set_grant", json!({"app_id": DEMO, "cap": "root", "grant": "always"})).await;
    assert!(r["ok"] == false && w.core.grants.read(|g| !g.contains_key(DEMO)), "{r}");

    // It goes in any case. What it leaves behind is said where the owner sees it.
    let undo = format!("echo {{}} >>{}; echo working; echo 'cannot write' >&2; echo still working; exit 5", at("tried"));
    for (id, grant, why) in [("community.bad", "always", "异常退出（5），最后说的是“cannot write”"), ("community.back", "deny", "没有允许"), ("community.new", "ask", "")] {
        assert_eq!(w.install(&that_tidies_up(id, true, "sleep 1000", &undo.replace("{}", id)), 1).await["ok"], true);
        w.agree(id, "root", grant).await;
        let left = w.system("app.uninstall", json!({"app_id": id})).await["result"]["left"].clone();
        assert!(if why.is_empty() { left.is_null() } else { left.as_str().is_some_and(|l| l.contains(why) && l.ends_with("改过的东西可能还在")) }, "{id}: {left}");
        assert!(w.core.apps.get(id).is_none());
        assert!(left.is_null() || w.system("audit.list", json!({})).await.to_string().contains(left.as_str().unwrap()));
    }
    assert_eq!(lines("tried"), ["community.bad"]);

    // Before everything goes: as long as something is left behind, the owner may still think again.
    for (id, code) in [("community.good", 0), ("community.bad", 1)] {
        let (program, undo) = (format!("echo up >>{}; sleep 1000", at(id)), format!("exit {code}"));
        assert_eq!(w.install(&that_tidies_up(id, true, &program, &undo), 1).await["ok"], true);
        w.agree(id, "root", "always").await;
        w.until("it to run", |_| lines(id).len() == 1).await;
    }
    let left = store::clean_up_all(&w.core, true, true).await;
    assert_eq!(left, [("演示".to_owned(), "它的收尾程序没有做完，异常退出（1）。它在车机里改过的东西可能还在".to_owned())]);
    for id in ["community.good", "community.bad"] {
        w.until("it to run again", |_| lines(id).len() == 2).await;
    }
    assert!(w.system("app.uninstall", json!({"app_id": "community.bad"})).await["ok"] == true);
    assert!(store::clean_up_all(&w.core, true, true).await.is_empty());
}

/// Only Linux can do it, and there only root.
#[cfg(target_os = "linux")]
mod kept_apart {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use evuios_daemon::cage::{Cage, NO_CAGE, NOT_CAGED, Room};
    use evuios_daemon::native_host::{self, Order, RUN_DIR};
    use evuios_daemon::{procs, usage};

    fn possible() -> bool {
        let Err(e) = Room::new(None).map(drop) else { return true };
        // SAFETY: a plain C call.
        let root = unsafe { libc::geteuid() } == 0;
        assert!(!root, "nothing can be kept apart here, as in a container without SYS_ADMIN and NET_ADMIN: {e}");
        eprintln!("skipped, because only root can do it: {e}");
        false
    }

    /// Otherwise nobody would know what this car lacks.
    #[tokio::test]
    async fn if_it_cannot_be_kept_apart_it_says_what_is_missing() {
        if !possible() {
            return;
        }
        let (room, _door) = Room::new(None).unwrap();
        let nowhere = std::env::temp_dir().join(format!("evuios-no-stage-{}", std::process::id()));
        let cage = Cage { user: 100_000, stage: nowhere.join("in/a/file"), package: "/usr/bin".into(), program: "/usr/bin".into(), own: Vec::new(), net: room.fd() };
        std::fs::write(&nowhere, "").unwrap();
        let order = Order { stop_s: 1, cage: Some(cage), ..Order::default() };
        let host = Path::new(env!("CARGO_BIN_EXE_evuios-daemon"));
        let mut c = native_host::command(host, &order);
        let out = tokio::time::timeout(Duration::from_secs(20), c.args(["sh", "-c", "echo started"]).output()).await.unwrap().unwrap();
        std::fs::remove_file(&nowhere).unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        assert_eq!((out.status.code(), out.stdout.as_slice()), (Some(NOT_CAGED), &b""[..]), "{said}");
        assert!(said.starts_with(NO_CAGE) && said.contains(nowhere.to_str().unwrap()) && said.lines().count() == 1, "{said}");
    }

    /// Everything it can see and do, and then it answers whoever comes to its door.
    const LOOK: &str = r#"
import ctypes, errno, json, os, socket, urllib.error, urllib.request
app, data, run = (os.environ[k] for k in ("EVUIOS_APP_DIR", "EVUIOS_DATA_DIR", "EVUIOS_RUNTIME_DIR"))
libc = ctypes.CDLL(None, use_errno=True)

def fails(f):
    try:
        f()
    except OSError as e:
        return errno.errorcode.get(e.errno, str(e))

def call(name, *args):
    return errno.errorcode.get(ctypes.get_errno()) if getattr(libc, name)(*args) < 0 else None

def write(folder):
    path = os.path.join(folder, "written")
    open(path, "w").close()
    os.remove(path)

def get(url):
    try:
        return urllib.request.urlopen(url, timeout=5).status
    except urllib.error.HTTPError as e:
        return f"{e.code} {e.read().decode()}"

status = dict(l.split(":\t", 1) for l in open("/proc/self/status").read().splitlines() if ":\t" in l)
report = {
    "ids": [os.getuid(), os.getgid(), *os.getgroups()],
    "files": sorted(os.listdir("/")),
    "home": sorted(os.listdir(os.path.dirname(data))),
    "processes": sorted(int(p) for p in os.listdir("/proc") if p.isdigit()),
    "networks": [l.split(":")[0].strip() for l in open("/proc/net/dev").read().splitlines()[2:]],
    "writes": {k: fails(lambda: write(d)) for k, d in {"app": app, "data": data, "run": run, "tmp": "/tmp", "shm": "/dev/shm", "/": "/", "usr": "/usr", "etc": "/etc", "dev": "/dev"}.items()},
    "rights": [status[k] for k in ("CapEff", "CapBnd", "NoNewPrivs", "Seccomp")],
    "calls": {
        "mount": call("mount", b"none", b"/tmp", b"tmpfs", 0, None),
        "unshare": call("unshare", 0x10000000),
        "packets": fails(lambda: socket.socket(socket.AF_PACKET, socket.SOCK_RAW)),
        "chown": fails(lambda: os.chown(data, 0, 0)),
    },
    "daemon": fails(lambda: socket.create_connection(("127.0.0.1", PORT), 2)),
    "website": get("http://example.org/"),
}
door = socket.create_server(("127.0.0.1", 8080))
with open(os.path.join(data, "report.new"), "w") as f:
    json.dump(report, f)
os.rename(os.path.join(data, "report.new"), os.path.join(data, "report"))
while True:
    s, _ = door.accept()
    s.sendall(s.recv(100).upper())
    s.close()
"#;

    #[tokio::test(flavor = "multi_thread")]
    async fn an_ordinary_program_has_what_is_its_own_and_nothing_else() {
        if !possible() {
            return;
        }
        let w = World::new("apart").await;
        let look = LOOK.replace("PORT", &w.port.to_string());
        let script = [
            "#!/bin/bash\n", TALK, r#"
trap 'echo bye; exit 0' TERM
echo by-name >/dev/stdout; echo so-too >/dev/stderr
printf '#!/bin/sh\necho ran' >/tmp/new; chmod +x /tmp/new; /tmp/new | keep new
call storage.set '{"key":"a","value":5}' | keep stored
head -c 60000000 /dev/zero >/tmp/large
setsid bash -c 'trap "" TERM; sleep 1000' &
python3 "$EVUIOS_APP_DIR/native/look.py" &
wait"#,
        ]
        .concat();
        let mut m = manifest(DEMO, "1.0.0", "allowed", &["network"]);
        m["native"] = json!({"service": "native/run.sh"});
        let p = package(&m, &[PAGE, ("native/run.sh", script.as_bytes()), ("native/look.py", look.as_bytes())]);
        assert_eq!(w.install(&p, 1).await["ok"], true);
        // Nobody is asked: it can do nothing that a page could not.
        let r: Value = serde_json::from_str(&kept(&w, DEMO, "report").await).unwrap();
        let logs = w.core.logs.after(DEMO, 0).iter().map(|l| l.text.clone()).collect::<Vec<_>>();

        let user = r["ids"][0].as_u64().unwrap();
        assert!(user >= 100_000 && r["ids"].as_array().unwrap().iter().all(|i| *i == user), "{r}");
        for hidden in ["home", "root", "opt", "sys", "mnt", "media", "boot"] {
            let sees = r["files"].as_array().unwrap().iter().any(|f| f == hidden);
            assert!(!sees || hidden == "sys", "{hidden}: {r}");
        }
        assert_eq!(r["home"].as_array().unwrap().len(), 1, "other apps are not even known by name: {r}");
        assert!(r["processes"].as_array().unwrap().len() < 10 && r["processes"][0] == 1, "{r}");
        assert_eq!(r["networks"], json!(["lo"]));
        let writes = r["writes"].as_object().unwrap();
        for (place, answer) in writes {
            let own = ["data", "run", "tmp", "shm"].contains(&place.as_str());
            assert_eq!(answer.is_null(), own, "{place}: {r}");
        }
        assert_eq!(r["rights"], json!(["0000000000000000", "0000000000000000", "1", "2"]));
        assert_eq!(r["calls"], json!({"mount": "EPERM", "unshare": "EPERM", "packets": "EAFNOSUPPORT", "chown": "EPERM"}));
        assert_eq!(r["daemon"], "ECONNREFUSED", "it cannot even knock");
        assert!(r["website"].as_str().unwrap().starts_with("403 "), "{r}");
        assert_eq!(kept(&w, DEMO, "new").await, "ran\n");
        assert!(kept(&w, DEMO, "stored").await.contains("\"ok\":true"));
        assert!(logs.iter().any(|l| l == "by-name") && logs.iter().any(|l| l == "so-too"), "{logs:?}");

        // From outside it can be talked to, and what it keeps in memory is counted.
        let place = w.core.native.place(DEMO).unwrap();
        let mut s = place.connect(8080).await.unwrap();
        s.write_all(b"hello").await.unwrap();
        assert_eq!(rest(&mut s).await, "HELLO");
        assert!(place.connect(8081).await.is_err());
        let used = usage::memory_size(&w.core, DEMO).unwrap();
        assert!(used > 60_000_000, "{used}");

        // Nothing is left of it, not even of what has moved away and does not listen.
        let run = native::runtime_dir(&w.core, DEMO);
        assert!(procs::with_env(RUN_DIR, &run).len() > 3);
        let began = Instant::now();
        native::stop(&w.core, DEMO).await;
        assert!(procs::with_env(RUN_DIR, &run).is_empty() && began.elapsed() < Duration::from_secs(6), "{:?}", began.elapsed());
        assert!(w.core.logs.after(DEMO, 0).iter().any(|l| l.text == "bye"));
        assert!(w.core.native.place(DEMO).is_none() && place.connect(8080).await.is_err());
    }

    /// EvuiOS stores what the page of the app wants, and the program can go on with it.
    #[tokio::test(flavor = "multi_thread")]
    async fn page_and_program_share_one_folder() {
        if !possible() {
            return;
        }
        let w = World::new("shared").await;
        let script = r#"cd "$EVUIOS_DATA_DIR"; mkdir -p files/theirs; echo a >files/theirs/a; mkfifo files/pipe; ln -s /etc/passwd files/link
i=0; d=.; while [ $((i += 1)) -lt 40 ]; do mkdir "$d/deep"; d=$d/deep; done
until [ -e files/ours/b ]; do sleep 0.05; done
until [ -e kv.json ]; do sleep 0.05; done
echo more >>files/ours/b && echo c >files/ours/c && rm kv.json && cat files/ours/b >seen.new && mv seen.new seen
sleep 1000"#;
        w.install(&with_program(DEMO, false, script), 1).await;
        let o = w.open(DEMO).await;
        let call = async |method: &str, params: Value| w.call(SITE, &o.token, method, params).await;
        w.until("the program", |w| w.core.apps.data_dir(DEMO).unwrap().join("files/link").symlink_metadata().is_ok()).await;
        assert_eq!(call("files.read", json!({"path": "theirs/a"})).await["result"]["base64"], "YQo=");
        for not_there in ["pipe", "link"] {
            assert_eq!(call("files.read", json!({"path": not_there})).await["ok"], false, "{not_there}");
        }
        for (method, params) in [("files.write", json!({"path": "ours/b", "base64": "YQo="})), ("files.write", json!({"path": "theirs/a", "base64": "Ygo=", "append": true})), ("storage.set", json!({"key": "a", "value": 1}))] {
            assert_eq!(call(method, params).await["ok"], true, "{method}");
        }
        assert_eq!(kept(&w, DEMO, "seen").await, "a\nmore\n");
        assert_eq!(call("files.read", json!({"path": "theirs/a"})).await["result"]["base64"], "YQpiCg==");
        let made = w.system("backup.make", json!({})).await;
        assert_eq!(made["result"]["left_out"], json!([]), "{made}");
        assert_eq!(w.system("app.uninstall", json!({"app_id": DEMO, "delete_data": true})).await["ok"], true);
        assert_eq!(std::fs::read_dir(w.root.join("data")).unwrap().count(), 0);
    }

    /// How the car mounts the drive with the apps: nobody can run anything from there, or follow a link.
    const AS_IN_THE_CAR: libc::c_ulong = libc::MS_NOEXEC | libc::MS_NOSYMFOLLOW | libc::MS_NOSUID | libc::MS_NODEV;

    /// Unmounts it.
    struct Mounted(CString);

    impl Mounted {
        fn new(at: &Path, flags: libc::c_ulong) -> Self {
            std::fs::create_dir_all(at).unwrap();
            let at = CString::new(at.as_os_str().as_bytes()).unwrap();
            // SAFETY: a plain C call on valid strings.
            let r = unsafe { libc::mount(c"tmpfs".as_ptr(), at.as_ptr(), c"tmpfs".as_ptr(), flags, std::ptr::null()) };
            assert_eq!(r, 0, "{}", std::io::Error::last_os_error());
            Self(at)
        }
    }

    impl Drop for Mounted {
        fn drop(&mut self) {
            // SAFETY: a plain C call on a valid string.
            unsafe { libc::umount2(self.0.as_ptr(), libc::MNT_DETACH) };
        }
    }

    /// What can be run is in memory. The rest may be larger than that, and is only read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_finds_all_that_came_with_it() {
        if !possible() {
            return;
        }
        let mut mounted = Vec::new();
        let as_in_the_car = |root: &PathBuf| {
            mounted.push(Mounted::new(root, AS_IN_THE_CAR));
            common::on_screen(root);
            mounted.push(Mounted::new(&root.join("run"), 0));
        };
        let w = World::with("whole", as_in_the_car).await;
        let _mounted = mounted;
        let script = br#"#!/bin/sh
cd "$EVUIOS_APP_DIR"
{ tools/hello; readlink -f tools/hello; wc -c <data/map; touch data/map || echo stays; cp -r . "$EVUIOS_DATA_DIR/copy" && echo copied; } >"$EVUIOS_DATA_DIR/out.new" 2>/dev/null
mv "$EVUIOS_DATA_DIR/out.new" "$EVUIOS_DATA_DIR/out"; sleep 1000"#;
        let files: [(&str, &[u8]); 4] = [PAGE, ("service/run", script), ("tools/hello", b"#!/bin/sh\necho hello"), ("data/map", &[7; 3 << 20])];
        // One that may also run commands as root finds small files outside of its cage too.
        for (id, optional) in [("community.one", json!([])), ("community.two", json!([{"cap": "root", "reason": "试试"}]))] {
            let mut m = manifest(id, "1.0.0", "allowed", &[]);
            (m["native"], m["permissions"]["optional"]) = (json!({"service": "service/run"}), optional.clone());
            assert_eq!(w.install(&package(&m, &files), 1).await["ok"], true);
            let out = kept(&w, id, "out").await;
            let f = native::folders(&w.core, id).unwrap();
            assert_eq!(out, format!("hello\n{}\n{}\nstays\ncopied\n", f.program.join("tools/hello").display(), 3 << 20));
            let not_from_here = std::process::Command::new(f.package.join("tools/hello")).output();
            assert_eq!(not_from_here.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            assert!(f.program.join("tools/hello").exists() && f.program.join("data/map").exists() == (optional != json!([])));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_can_run_what_it_has_fetched() {
        if !possible() {
            return;
        }
        let mut mounted = None;
        let w = World::with("noexec", |root| mounted = Some(Mounted::new(&root.join("data"), AS_IN_THE_CAR))).await;
        // It goes before the folder that it is on.
        let _mounted = mounted;
        let script = r#"cd "$EVUIOS_DATA_DIR"; mkdir -p cache/1.0; printf '#!/bin/sh\necho ran' >cache/1.0/tool; chmod +x cache/1.0/tool
ln -s 1.0 cache/current; cache/current/tool >out.new 2>&1; mv out.new out; sleep 1000"#;
        assert_eq!(w.install(&with_program(DEMO, false, script), 1).await["ok"], true);
        assert_eq!(kept(&w, DEMO, "out").await, "ran\n");
        let cache = w.core.apps.data_dir(DEMO).unwrap().join("cache");
        let from_here = std::process::Command::new(cache.join("1.0/tool")).output();
        assert_eq!(from_here.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        assert!(std::fs::read(cache.join("current/tool")).is_err());
    }

    /// Whoever could not change anything about the car still has something to say goodbye to.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ordinary_program_tidies_up_as_itself() {
        if !possible() {
            return;
        }
        let w = World::new("goodbye").await;
        let undo = [TALK, "ls / >/dev/null; echo \"$(id -u) $(cat \"$EVUIOS_DATA_DIR/who\") $EVUIOS_DELETE_DATA\" >\"$EVUIOS_DATA_DIR/last\"; call storage.set '{\"key\":\"a\",\"value\":1}' >&2; exit 1"].concat();
        assert_eq!(w.install(&that_tidies_up(DEMO, false, "id -u >\"$EVUIOS_DATA_DIR/who\"; sleep 1000", &undo), 1).await["ok"], true);
        assert_eq!(w.system("app.detail", json!({"app_id": DEMO})).await["result"]["cleanup"], "own");
        w.until("it to run", |w| std::fs::read_to_string(w.core.apps.data_dir(DEMO).unwrap().join("who")).is_ok_and(|t| t.ends_with('\n'))).await;
        let data = w.core.apps.data_dir(DEMO).unwrap();
        let r = w.system("app.uninstall", json!({"app_id": DEMO})).await;
        let left = r["result"]["left"].as_str().unwrap();
        assert!(left.starts_with("它的收尾程序没有做完，异常退出（1），最后说的是“") && left.contains("\"ok\":true") && !left.contains("可能还在"), "{left}");
        let last = std::fs::read_to_string(data.join("last")).unwrap();
        let ids: Vec<&str> = last.split_whitespace().collect();
        assert!(ids.len() == 3 && ids[0] == ids[1] && ids[0].parse::<u32>().unwrap() >= 100_000 && ids[2] == "0", "{last}");
    }

    /// What is in its folder stays its own, whoever it was before.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_may_become_one_with_every_right_and_back() {
        use std::os::unix::fs::MetadataExt;
        if !possible() {
            return;
        }
        let w = World::new("change").await;
        let script = "echo \"$(id -u)\" >>\"$EVUIOS_DATA_DIR/ids\"; mkdir -p \"$EVUIOS_DATA_DIR/deep\"; echo x >>\"$EVUIOS_DATA_DIR/deep/file\"; sleep 1000";
        w.install(&with_program("community.other", false, "sleep 1000"), 1).await;
        let ids = async |n: usize| {
            let path = w.core.apps.data_dir(DEMO).unwrap().join("ids");
            let read = || std::fs::read_to_string(&path).unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();
            let end = Instant::now() + Duration::from_secs(15);
            while read().len() < n {
                assert!(Instant::now() < end, "{:?} {:?}", read(), w.core.logs.after(DEMO, 0));
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            read()
        };
        for (n, root) in [(1, false), (2, true), (3, false)] {
            assert_eq!(w.install(&with_program(DEMO, root, script), 1).await["ok"], true);
            if root {
                w.agree(DEMO, "root", "always").await;
            }
            let all = ids(n).await;
            assert_eq!(all[n - 1] == "0", root, "{all:?}");
        }
        let all = ids(3).await;
        assert_eq!(all[0], all[2]);
        let other = std::fs::metadata(w.core.apps.data_dir("community.other").unwrap()).unwrap().uid();
        assert!(other >= 100_000 && all[0] != other.to_string(), "{all:?} {other}");
    }
}
