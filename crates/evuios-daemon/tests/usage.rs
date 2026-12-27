//! Apps that want more memory or space than there is.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::{DEMO, PAGE, SITE, World, manifest, package};
use evuios_daemon::bus::To;
use evuios_daemon::usage::{self, Amount};
use serde_json::json;

const MB: u64 = 1024 * 1024;

fn running(w: &World, app_id: &str) -> bool {
    w.core.native.view(&w.core, app_id)["running"] == true
}

#[tokio::test]
async fn what_the_car_needs_for_itself_is_not_given_to_apps() {
    let w = World::new("space").await;
    let p = package(&manifest(DEMO, "1.0.0", "allowed", &[]), &[PAGE]);
    assert_eq!(w.install(&p, 1).await["ok"], true);
    let o = w.open(DEMO).await;
    let write = json!({"path": "a.txt", "base64": "aGk="});
    assert_eq!(w.call(SITE, &o.token, "files.write", write.clone()).await["ok"], true);

    w.core.usage.pretend(None, Some(Amount { total: 172 * 1024 * MB, free: 500 * MB }));
    usage::check_space(&w.core, &mut BTreeMap::new()).await;
    let r = w.call(SITE, &o.token, "files.write", write.clone()).await;
    assert_eq!(r["error"]["code"], "quota_exceeded", "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("剩余 500 MB，要给车机留出 1.0 GB"), "{r}");
    // Settings are tiny and may still be noted down. What is there can be read, and removed.
    assert_eq!(w.call(SITE, &o.token, "storage.set", json!({"key": "a", "value": 1})).await["ok"], true);
    assert_eq!(w.call(SITE, &o.token, "files.read", json!({"path": "a.txt"})).await["result"]["base64"], "aGk=");
    let next = package(&manifest(DEMO, "1.1.0", "allowed", &[]), &[PAGE]);
    let r = w.upload(&next, Some(1)).await;
    assert!(r.status == 422 && r.text().contains("车机存储空间不够"), "{}", r.text());
    let notices = || async { w.system("overview", json!({})).await["result"]["notices"].to_string() };
    assert!(notices().await.contains("只剩 500 MB"));

    // Just above the limit is not enough to call it solved.
    w.core.usage.pretend(None, Some(Amount { total: 172 * 1024 * MB, free: 1030 * MB }));
    usage::check_space(&w.core, &mut BTreeMap::new()).await;
    assert!(notices().await.contains("只剩 500 MB"));
    w.core.usage.pretend(None, None);
    usage::check_space(&w.core, &mut BTreeMap::new()).await;
    assert_eq!(notices().await, "[]");
    assert_eq!(w.call(SITE, &o.token, "files.write", write).await["ok"], true);

    let v = w.system("usage.view", json!({})).await["result"].clone();
    assert_eq!(v["apps"][0]["app_id"], DEMO, "{v}");
    assert!(v["apps"][0]["program_bytes"].as_u64() > Some(100) && v["apps"][0]["data_bytes"].as_u64() > Some(2), "{v}");
}

#[tokio::test]
async fn a_program_that_fills_the_car_is_stopped_and_others_go_on() {
    let w = World::new("fill").await;
    w.run_as_root("community.greedy", "while :; do head -c 1000000 /dev/zero >>$EVUIOS_DATA_DIR/log; sleep 0.02; done").await;
    w.run_as_root("community.quiet", "echo hi >$EVUIOS_DATA_DIR/log; while :; do sleep 0.05; done").await;
    w.until("both to run", |w| running(w, "community.greedy") && running(w, "community.quiet")).await;
    w.core.usage.pretend(None, Some(Amount { total: 172 * 1024 * MB, free: 900 * MB }));
    let mut written = BTreeMap::new();
    for _ in 0..20 {
        usage::check_space(&w.core, &mut written).await;
        if !running(&w, "community.greedy") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(!running(&w, "community.greedy") && running(&w, "community.quiet"));
    let d = w.system("app.detail", json!({"app_id": "community.greedy"})).await["result"].clone();
    assert!(d["native"]["reason"].as_str().unwrap().starts_with("还在往快满的车机里写文件"), "{d}");
}

/// The desk closes what nobody looks at. How much there is only the daemon knows.
#[tokio::test]
async fn pages_are_asked_to_go_long_before_programs_have_to() {
    let w = World::new("pages").await;
    let page = w.get("127.0.0.1", "/").await.info("__SYS__")["page"].as_str().unwrap().to_owned();
    let mut desk = w.events("127.0.0.1", &format!("/api/v2/system/events?page={page}&k={}", w.core.keys.owner)).await;
    let look = async |free: u64, mark: &'static str| {
        w.core.usage.pretend(Some(Amount { total: 16 * 1024 * MB, free: free * MB }), None);
        assert!(!usage::check_memory(&w.core).await);
        w.core.bus.send(To::System, mark, json!({}));
    };
    look(1600, "enough").await;
    look(1500, "little").await;
    let mut heard = Vec::new();
    while !heard.contains(&"little".to_owned()) {
        heard.push(desk.any().await.0);
    }
    heard.retain(|n| ["enough", "memory.low", "little"].contains(&n.as_str()));
    assert!(heard[0] == "enough" && heard[1] == "memory.low", "{heard:?}");
}

/// How much a program uses is only known on Linux.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn whoever_takes_the_most_memory_goes_before_the_car_becomes_slow() {
    let w = World::new("memory").await;
    // The memory is not its own but that of a helper, which has moved away from it. It waits without
    // starting anything: what it shares with somebody who is just beginning is counted for both in part.
    let helper = "mkfifo $EVUIOS_DATA_DIR/never; setsid bash -c 'x=$(head -c 200000000 /dev/zero | tr \"\\0\" x); echo $$ >$EVUIOS_DATA_DIR/helper; read -r y <>$EVUIOS_DATA_DIR/never' & cat /proc/self/oom_score_adj >$EVUIOS_DATA_DIR/score; while :; do sleep 0.05; done";
    w.run_as_root("community.greedy", helper).await;
    w.run_as_root("community.quiet", "while :; do sleep 0.05; done").await;
    let data = w.core.apps.data_dir("community.greedy").unwrap();
    w.until("it to have taken it", |_| data.join("helper").exists()).await;
    assert_eq!(std::fs::read_to_string(data.join("score")).unwrap().trim(), "1000", "the kernel would end it first as well");
    let d = w.system("app.detail", json!({"app_id": "community.greedy"})).await["result"].clone();
    assert!((190 * MB..600 * MB).contains(&d["memory_bytes"].as_u64().unwrap()), "{d}");

    // Nobody is ended as long as there is enough, however much it takes.
    assert!(!usage::check_memory(&w.core).await && running(&w, "community.greedy"));
    w.core.usage.pretend(Some(Amount { total: 16 * 1024 * MB, free: 300 * MB }), None);
    usage::check_memory(&w.core).await;
    w.until("it to be ended", |w| !running(w, "community.greedy")).await;
    assert!(running(&w, "community.quiet"), "too small to be of any help");
    let helper = std::fs::read_to_string(data.join("helper")).unwrap();
    assert!(!std::path::Path::new("/proc").join(helper.trim()).exists());
    w.until("the owner to be told", |w| w.core.notices.list().iter().any(|n| n.app_id == "community.greedy" && n.text.contains("内存快用完了"))).await;
    usage::check_memory(&w.core).await;
    assert!(running(&w, "community.quiet"));

    // Only because the owner says so.
    w.core.usage.pretend(None, None);
    assert_eq!(w.system("app.set_background", json!({"app_id": "community.greedy", "on": true})).await["ok"], true);
    w.until("it to run again", |w| running(w, "community.greedy")).await;
}
