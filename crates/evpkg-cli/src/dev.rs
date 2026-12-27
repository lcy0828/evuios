//! The real daemon with a pretend car, on this computer.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use evuios_daemon::core::Core;
use evuios_daemon::{Config, simulator, store};

use crate::{Args, Res, pack};

struct Platform {
    core: Arc<Core>,
    key: Option<[u8; 32]>,
    url: String,
    panel: String,
}

fn runtime() -> Res<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| e.to_string())
}

async fn start(dir: &Path, port: u16, a: &Args) -> Res<Platform> {
    // What the app saves survives until this folder is deleted.
    let root = std::path::absolute(dir.join(".evpkg-dev")).map_err(|e| e.to_string())?;
    let key = if a.has("official") { Some(official_key(&root)?) } else { None };
    // Socket paths have to be short.
    let run = std::env::temp_dir().join(format!("evpkg-{}", std::process::id()));
    let cfg = Config {
        bind: (if a.has("lan") { [0, 0, 0, 0] } else { [127, 0, 0, 1] }, port).into(),
        remote: None,
        store_root: root,
        run_root: run.clone(),
        system_root: "/".into(),
        dev: true,
        plugin_host: std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let (core, listener) = evuios_daemon::start(cfg).await.map_err(|e| format!("端口 {port} 无法使用：{e}"))?;
    simulator::start(run.join("vehicle.sock"), ([127, 0, 0, 1], port + 1).into());
    tokio::spawn(evuios_daemon::accept(core.clone(), listener));
    Ok(Platform { core, key, url: format!("http://127.0.0.1:{port}"), panel: format!("http://127.0.0.1:{}", port + 1) })
}

fn port(a: &Args) -> Res<u16> {
    a.get("port").map_or(Ok(49610), |p| p.parse().ok().filter(|p| *p < u16::MAX).ok_or("--port 应为端口号".into()))
}

/// EvuiOS' own apps use interfaces that need the official signature. Here any key can be that one.
fn official_key(root: &Path) -> Res<[u8; 32]> {
    let file = root.join("official.secret");
    if let Some(k) = std::fs::read_to_string(&file).ok().and_then(|s| hex::decode(s.trim()).ok()).and_then(|b| b.try_into().ok()) {
        return Ok(k);
    }
    let (seed, public) = evpkg_spec::generate_ed25519_keypair().map_err(|e| e.to_string())?;
    crate::write(&root.join("local-repos/official.pub"), hex::encode(public))?;
    crate::write(&file, hex::encode(seed))?;
    Ok(seed)
}

/// An app that is being worked on, and what runs on this computer in place of its program.
type Project = (PathBuf, Option<PathBuf>);

async fn put_in(p: &Platform, project: &Project) -> Res<String> {
    let (d, program) = project.clone();
    let packed = tokio::task::spawn_blocking(move || pack::build(&d).and_then(|()| pack::check_dir(&d, program.as_deref()))).await.map_err(|e| e.to_string())??;
    let sig = p.key.map(|k| evpkg_spec::sign_digest_ed25519(&k, &packed.sha256));
    let prepared = store::check(&p.core, packed, sig, None, None).await?;
    store::commit(&p.core, prepared, None).await
}

/// The first one is the one being worked on, and `--program` belongs to it; others are installed beside it.
fn projects(a: &Args) -> Res<Vec<Project>> {
    let real = |p: &Path| std::fs::canonicalize(p).map_err(|e| format!("{}：{e}", p.display()));
    let dirs = if a.plain.is_empty() { vec![PathBuf::from(".")] } else { a.plain.iter().map(PathBuf::from).collect() };
    let mut all = dirs.iter().map(|d| Ok((real(d)?, None))).collect::<Res<Vec<Project>>>()?;
    if let Some(p) = a.get("program") {
        if pack::manifest(&all[0].0)?.native.is_none() {
            return Err("--program 代替的是清单里的 native.service，这个应用没有写".into());
        }
        all[0].1 = Some(real(Path::new(p))?);
    }
    Ok(all)
}

/// Programs are made for the car, and this may be a different kind of computer.
fn cannot_run_here(service: &Path) -> bool {
    let mut start = [0; 4];
    let is_for_linux = std::fs::File::open(service).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut start)).is_ok_and(|()| start == *b"\x7fELF");
    is_for_linux && !cfg!(all(target_os = "linux", target_arch = "x86_64"))
}

fn say_how_programs_run(all: &[Project]) {
    for (dir, program) in all {
        let Ok(m) = pack::manifest(dir) else { continue };
        let (Some(how), Some(n)) = (pack::runs_as(&m), &m.native) else { continue };
        println!("“{}”的程序在这台电脑上以你自己的身份运行，没有隔离。在车上{how}", m.name);
        if program.is_none() && cannot_run_here(&dir.join(&n.service)) {
            println!("{} 是给车机编译的，这台电脑运行不了。用 --program 指定在这里代替它的程序", n.service);
        }
        println!();
    }
}

/// Newest change among the files a developer edits, not among those the build creates.
fn newest((dir, program): &Project) -> SystemTime {
    fn walk(d: &Path, top: bool, skip: &[PathBuf], t: &mut SystemTime) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let (p, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            if name.starts_with('.') || name == "node_modules" || name == "target" || (top && name == "dist") || skip.contains(&p) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                walk(&p, false, skip, t);
            } else if let Ok(x) = m.modified() {
                *t = (*t).max(x);
            }
        }
    }
    let plugin = pack::plugin_source(dir);
    // The source of a program is not in the package, and its developer builds it.
    let mut skip: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("Cargo.toml").exists() && Some(p) != plugin.as_ref()).collect();
    if let Ok(m) = pack::manifest(dir) {
        skip.extend(m.plugin.filter(|_| plugin.is_some()).map(|p| dir.join(p.module)));
    }
    // With a build step, `http` is its output.
    if dir.join("package.json").exists() && dir.join("src").exists() {
        skip.push(dir.join("http"));
    }
    let mut t = program.as_ref().and_then(|p| p.metadata().ok()?.modified().ok()).unwrap_or(SystemTime::UNIX_EPOCH);
    walk(dir, true, &skip, &mut t);
    t
}

pub fn run(a: &Args) -> Res {
    let all = projects(a)?;
    let port = port(a)?;
    tracing_subscriber::fmt().with_env_filter("warn").init();
    runtime()?.block_on(async {
        let p = start(&all[0].0, port, a).await?;
        let mut ids = Vec::new();
        for x in &all {
            ids.push(put_in(&p, x).await?);
        }
        let id = ids[0].clone();
        println!("\n应用      {}/open/{id}\n首页设置  {}\n模拟车辆  {}\n", p.url, p.url, p.panel);
        say_how_programs_run(&all);
        println!("修改文件后自动刷新，按 Ctrl+C 结束");
        if a.has("open") {
            let _ = Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" }).arg(format!("{}/open/{id}", p.url)).spawn();
        }
        let core = p.core.clone();
        tokio::spawn(async move {
            let mut after = vec![0; ids.len()];
            loop {
                for (app, after) in ids.iter().zip(&mut after) {
                    for l in core.logs.after(app, *after) {
                        *after = l.at_ms;
                        println!("[{app} {}] {}", l.from, l.text);
                    }
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        });
        let mut seen: Vec<_> = all.iter().map(newest).collect();
        // One for the whole loop: a new one each time would miss a Ctrl+C pressed while files are being checked.
        let mut stop = std::pin::pin!(tokio::signal::ctrl_c());
        loop {
            tokio::select! {
                _ = &mut stop => break,
                () = tokio::time::sleep(Duration::from_millis(400)) => {}
            }
            for (x, seen) in all.iter().zip(&mut seen) {
                if newest(x) != *seen {
                    match put_in(&p, x).await {
                        Ok(id) => println!("已刷新 {id}"),
                        Err(e) => eprintln!("{e}"),
                    }
                    *seen = newest(x);
                }
            }
        }
        evuios_daemon::shut_down(&p.core, false).await;
        let _ = std::fs::remove_dir_all(&p.core.cfg.run_root);
        Ok(())
    })
}

/// The tests are the developer's; they find the platform and the pretend car in the environment.
pub fn test(a: &Args) -> Res {
    let project = projects(a)?.remove(0);
    let dir = &project.0;
    let port = port(a)?;
    let command = if a.rest.is_empty() { vec!["npm".to_owned(), "test".to_owned()] } else { a.rest.clone() };
    tracing_subscriber::fmt().with_env_filter("warn").init();
    let ok = runtime()?.block_on(async {
        let p = start(dir, port, a).await?;
        let id = put_in(&p, &project).await?;
        let mut c = tokio::process::Command::new(&command[0]);
        c.args(&command[1..]).current_dir(dir);
        c.env("EVUIOS_URL", &p.url).env("EVUIOS_APP_URL", format!("{}/open/{id}", p.url)).env("EVUIOS_CAR", &p.panel);
        let s = c.status().await.map_err(|e| format!("无法运行 {}：{e}", command[0]))?;
        evuios_daemon::shut_down(&p.core, false).await;
        let _ = std::fs::remove_dir_all(&p.core.cfg.run_root);
        Ok::<_, String>(s.success())
    })?;
    if ok { Ok(()) } else { Err("测试没有通过".into()) }
}
