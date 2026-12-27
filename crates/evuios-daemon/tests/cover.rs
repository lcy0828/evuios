//! Files over those of a car, on a computer that only plays one. Only Linux can do it, and there only root.
#![cfg(target_os = "linux")]

#[path = "common/car.rs"]
mod car;

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use car::{Car, everything, mount, names};
use evuios_daemon::cover::{self, Plan};

impl Car {
    fn module(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn try_on(&self, name: &str) -> Result<Vec<(String, bool)>, String> {
        let dir = self.module(name);
        let plan = Plan::new(&dir.join("files"), &self.0.join("car"), &[])?;
        plan.put_on(&dir.join("work"))?;
        Ok(plan.changes.into_iter().map(|c| (c.path, c.new)).collect())
    }

    /// Something in place of what is in the car.
    fn put_on(&self, name: &str, files: &[&str]) -> Vec<(String, bool)> {
        self.write(&format!("{name}/files"), files);
        self.try_on(name).unwrap()
    }

    fn take_off(&self, name: &str) {
        let dir = self.module(name);
        cover::take_off(&dir).unwrap();
        assert!(cover::places(&dir).unwrap().is_empty());
        cover::clear(&dir).unwrap();
        assert!(!dir.exists());
    }
}

#[test]
fn a_file_is_somebody_elses_until_it_is_taken_off() {
    let Some(car) = Car::new("file", &["usr/bin/tool", "usr/share/a b", "usr/share/other"]) else { return };
    let tool = car.0.join("real/usr/bin/tool");
    chown(&tool, Some(7), Some(8)).unwrap();
    fs::set_permissions(&tool, Permissions::from_mode(0o4751)).unwrap();
    symlink("usr/bin", car.0.join("real/bin")).unwrap();
    let car = car.locked();
    let before = everything(&car.at(""));

    let changes = car.put_on("m", &["bin/tool", "usr/share/a b"]);
    assert_eq!(changes, [("/usr/bin/tool".into(), false), ("/usr/share/a b".into(), false)]);
    assert_eq!((car.read("usr/bin/tool"), car.read("bin/tool"), car.read("usr/share/a b")), ("m/files:bin/tool".into(), "m/files:bin/tool".into(), "m/files:usr/share/a b".into()));
    assert_eq!(car.read("usr/share/other"), "real:usr/share/other");
    // Whoever was allowed to do something with it still is, and nobody else.
    let m = fs::metadata(car.at("usr/bin/tool")).unwrap();
    assert_eq!((m.mode() & 0o7777, m.uid(), m.gid()), (0o4751, 7, 8));
    assert_eq!(fs::write(car.at("usr/bin/tool"), "x").unwrap_err().kind(), ErrorKind::ReadOnlyFilesystem);
    assert_eq!(cover::places(&car.module("m")).unwrap().len(), 2);
    assert!(cover::clear(&car.module("m")).unwrap_err().to_string().contains("还没有取下"));
    // Nothing of the car itself has been touched.
    assert_eq!(fs::read_to_string(tool).unwrap(), "real:usr/bin/tool");

    car.take_off("m");
    assert_eq!(everything(&car.at("")), before);
}

#[test]
fn a_folder_with_something_new_keeps_all_that_was_in_it() {
    let Some(car) = Car::new("folder", &["usr/share/a", "usr/share/b", "usr/share/sub/x", "usr/share/sub/y", "usr/share/mounted/hidden", "etc/hosts.real"]) else { return };
    let share = car.0.join("real/usr/share");
    chown(&share, Some(3), Some(4)).unwrap();
    fs::set_permissions(&share, Permissions::from_mode(0o751)).unwrap();
    symlink("a", share.join("link")).unwrap();
    symlink("/nowhere", share.join("broken")).unwrap();
    symlink("hosts.real", car.0.join("real/etc/hosts")).unwrap();
    let car = car.locked();
    // Somebody else had something there before.
    mount("tmpfs", &car.at("usr/share/mounted"), "tmpfs", 0).unwrap();
    fs::write(car.at("usr/share/mounted/theirs"), "theirs").unwrap();
    let before = everything(&car.at(""));

    let changes = car.put_on("m", &["usr/share/n", "usr/share/deep/er/n", "usr/share/b", "usr/share/sub/x", "etc/hosts"]);
    assert_eq!(changes, [("/etc/hosts", false), ("/usr/share/b", false), ("/usr/share/deep", true), ("/usr/share/n", true), ("/usr/share/sub/x", false)].map(|(p, n)| (p.to_owned(), n)));
    assert_eq!(names(&car.at("usr/share")), ["a", "b", "broken", "deep", "link", "mounted", "n", "sub"]);
    assert_eq!([car.read("usr/share/n"), car.read("usr/share/deep/er/n"), car.read("usr/share/b")], ["n", "deep/er/n", "b"].map(|n| format!("m/files:usr/share/{n}")));
    assert_eq!([car.read("usr/share/sub/x"), car.read("usr/share/sub/y"), car.read("usr/share/mounted/theirs")], ["m/files:usr/share/sub/x", "real:usr/share/sub/y", "theirs"]);
    // It was a link, and what it led to is still what it was.
    assert_eq!([car.read("etc/hosts"), car.read("etc/hosts.real")], ["m/files:etc/hosts", "real:etc/hosts.real"]);
    let now = everything(&car.at(""));
    for same in ["usr/share/a", "usr/share/link", "usr/share/broken", "usr/share/sub/y", "usr/share/mounted/theirs", "etc/hosts.real"] {
        // The links are new ones, and say the same.
        let what = |all: &BTreeMap<String, String>| if same.ends_with("link") || same.ends_with("broken") { all[same].split_once("-> ").unwrap().1.to_owned() } else { all[same].clone() };
        assert_eq!(what(&now), what(&before), "{same}");
    }
    let m = fs::metadata(car.at("usr/share")).unwrap();
    assert_eq!((m.mode() & 0o7777, m.uid(), m.gid()), (0o751, 3, 4));
    for new in ["usr/share/x", "usr/share/deep/x", "usr/share/sub/x"] {
        assert_eq!(fs::write(car.at(new), "x").unwrap_err().kind(), ErrorKind::ReadOnlyFilesystem, "{new}");
    }

    car.take_off("m");
    assert_eq!(everything(&car.at("")), before);
}

/// If we are killed, whoever stops EvuiOS after that removes its folder.
#[test]
fn nothing_leads_from_our_folder_to_the_car() {
    let Some(car) = Car::new("killed", &["usr/share/a", "usr/share/sub/x"]) else { return };
    let car = car.locked();
    // Can be written to, as the owner's files can.
    mount("tmpfs", &car.at("usr/share/sub"), "tmpfs", 0).unwrap();
    fs::write(car.at("usr/share/sub/precious"), "precious").unwrap();
    car.put_on("m", &["usr/share/n"]);
    let real = everything(&car.0.join("real"));
    let ours = everything(&car.module("m"));
    assert!(ours.contains_key("work/0/sub") && !ours.keys().any(|k| k.contains("precious")), "{ours:?}");
    assert!(ours["work/0/a"].ends_with(' '), "there is nothing in it: {ours:?}");
    let said = std::process::Command::new("rm").arg("-rf").arg(car.module("m")).output().unwrap();
    assert!(!said.status.success(), "what is in use cannot go");
    assert_eq!((car.read("usr/share/sub/precious"), car.read("usr/share/a")), ("precious".into(), "real:usr/share/a".into()));
    assert_eq!(everything(&car.0.join("real")), real);
    car.take_off("m");
    assert_eq!((car.read("usr/share/sub/precious"), names(&car.at("usr/share"))), ("precious".into(), vec!["a".to_owned(), "sub".to_owned()]));
}

#[test]
fn nobody_finds_a_folder_half_done() {
    let Some(car) = Car::new("atonce", &["usr/share/a"]) else { return };
    let many: Vec<String> = (0..500).map(|i| format!("usr/share/{i}")).collect();
    car.write("real", &many.iter().map(String::as_str).collect::<Vec<_>>());
    let car = car.locked();
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let look = s.spawn(|| {
            let mut n = 0;
            while !done.load(Ordering::Relaxed) {
                for f in ["usr/share/a", "usr/share/0", "usr/share/499"] {
                    assert_eq!(car.read(f), format!("real:{f}"), "after {n}");
                }
                assert!(names(&car.at("usr/share")).len() >= 501);
                n += 1;
            }
            n
        });
        for _ in 0..20 {
            car.put_on("m", &["usr/share/n"]);
            car.take_off("m");
        }
        done.store(true, Ordering::Relaxed);
        assert!(look.join().unwrap() > 20);
    });
}

#[test]
fn a_large_folder_does_not_take_long() {
    let Some(car) = Car::new("large", &[]) else { return };
    let many: Vec<String> = (0..3000).map(|i| format!("usr/bin/{i}")).collect();
    car.write("real", &many.iter().map(String::as_str).collect::<Vec<_>>());
    let car = car.locked();
    let start = Instant::now();
    car.put_on("m", &["usr/bin/new"]);
    let on = start.elapsed();
    assert_eq!(names(&car.at("usr/bin")).len(), 3001);
    car.take_off("m");
    let all = start.elapsed();
    println!("on after {on:?}, off again after {all:?}");
    assert!(all < Duration::from_secs(20), "{all:?}");
}

#[test]
fn what_comes_later_lies_on_top() {
    let Some(car) = Car::new("two", &["usr/share/a", "usr/share/b"]) else { return };
    let car = car.locked();
    car.put_on("one", &["usr/share/a", "usr/share/one"]);
    // Its folder can only be read either, so the next one can be put over it in the same way.
    car.put_on("two", &["usr/share/a", "usr/share/two"]);
    assert_eq!(names(&car.at("usr/share")), ["a", "b", "one", "two"]);
    assert_eq!((car.read("usr/share/a"), car.read("usr/share/one"), car.read("usr/share/b")), ("two/files:usr/share/a".into(), "one/files:usr/share/one".into(), "real:usr/share/b".into()));
    let places = |n: &str| cover::places(&car.module(n)).unwrap();
    assert!(cover::touch(&places("one"), &places("two")));
    // The other way round it would take off the wrong one.
    assert!(cover::take_off(&car.module("one")).unwrap_err().to_string().contains("又被别的程序盖住了"));
    assert_eq!(car.read("usr/share/two"), "two/files:usr/share/two");
    car.take_off("two");
    assert_eq!((car.read("usr/share/a"), names(&car.at("usr/share"))), ("one/files:usr/share/a".into(), ["a", "b", "one"].map(str::to_owned).to_vec()));
    car.take_off("one");
    assert_eq!((car.read("usr/share/a"), names(&car.at("usr/share"))), ("real:usr/share/a".into(), ["a", "b"].map(str::to_owned).to_vec()));
}

#[test]
fn what_goes_wrong_halfway_leaves_no_trace() {
    let Some(car) = Car::new("wrong", &["etc/conf", "usr/share/a", "var/log"]) else { return };
    let car = car.locked();
    mount("tmpfs", &car.at("usr/share"), "tmpfs", 0).unwrap();
    fs::write(car.at("usr/share/a"), "a").unwrap();
    let before = everything(&car.at(""));
    // Something can be put over a single file there, but whatever comes into the folder later would not be seen.
    car.put_on("m", &["usr/share/a"]);
    assert_eq!(car.read("usr/share/a"), "m/files:usr/share/a");
    fs::write(car.at("usr/share/a"), "changed").expect("as writable as before");
    car.take_off("m");
    car.write("m/files", &["etc/conf", "usr/share/n"]);
    assert!(car.try_on("m").unwrap_err().contains("usr/share 是可以写的文件夹"));
    assert!(cover::places(&car.module("m")).unwrap().is_empty(), "found out before anything was done");
    fs::remove_dir_all(car.module("m")).unwrap();

    car.write("m/files", &["etc/conf", "var/x/n"]);
    let pipe = CString::new(car.module("m").join("files/var/x/pipe").as_os_str().as_bytes()).unwrap();
    // SAFETY: a plain C call on a valid string.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let why = car.try_on("m").unwrap_err();
    assert!(why.contains("盖不住") && why.contains("特殊文件"), "{why}");
    assert_eq!(car.read("etc/conf"), "m/files:etc/conf");
    car.take_off("m");
    assert_eq!(everything(&car.at("")), before);
}
