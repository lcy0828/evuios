//! What the page can ask for. Only the page: whoever comes some other way does not know the key.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::fail::Fail;
use crate::http::Request;
use crate::jobs::{self, Clash, Order};
use crate::names::{self, new_name, path, to_text};
use crate::{App, archive, files, live, mounts, part, term::Terms, text, trash, walk};

/// A phone at the edge of the network takes its time.
const SLOW: Duration = Duration::from_secs(60);
const PIECE: usize = 1024 * 1024;

/// What a browser may show as it is. Nothing here can run anything, so whatever lies on a drive cannot
/// speak in the name of this app. Everything else is only ever saved.
const SHOWN: [(&str, &str); 25] = [
    ("aac", "audio/aac"), ("avif", "image/avif"), ("bmp", "image/bmp"), ("flac", "audio/flac"), ("gif", "image/gif"), ("ico", "image/x-icon"), ("jpeg", "image/jpeg"), ("jpg", "image/jpeg"),
    ("jfif", "image/jpeg"), ("m4a", "audio/mp4"), ("m4b", "audio/mp4"), ("m4v", "video/mp4"), ("mkv", "video/x-matroska"), ("mov", "video/mp4"), ("mp3", "audio/mpeg"), ("mp4", "video/mp4"),
    ("oga", "audio/ogg"), ("ogg", "audio/ogg"), ("ogv", "video/ogg"), ("opus", "audio/ogg"), ("png", "image/png"), ("wav", "audio/wav"), ("webm", "video/webm"), ("webp", "image/webp"), ("weba", "audio/webm"),
];

#[derive(Deserialize)]
struct New {
    dir: String,
    name: String,
    folder: bool,
}

#[derive(Deserialize)]
struct Rename {
    path: String,
    name: String,
}

#[derive(Deserialize)]
struct Mode {
    paths: Vec<String>,
    mode: u32,
}

#[derive(Deserialize)]
struct Save {
    path: String,
    #[serde(flatten)]
    what: text::Save,
}

#[derive(Deserialize)]
struct Names {
    names: Vec<String>,
    to: String,
}

#[derive(Deserialize)]
struct Id {
    id: u64,
}

#[derive(Deserialize)]
struct Shell {
    cwd: Option<String>,
    run: Option<String>,
}

/// Takes as long for a wrong one as for the right one.
fn is_key(said: &str, key: &[u8]) -> bool {
    said.len() == key.len() && said.bytes().zip(key).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

pub fn connection(app: &Arc<App>, stream: TcpStream) {
    let Ok(Some(mut req)) = Request::read(stream) else { return };
    // Other apps come by way of EvuiOS as well, and only for what one offers them. This one offers nothing.
    let ours = req.header("x-evuios-key").is_some_and(|k| is_key(k, &app.key)) && req.header("x-evuios-from").is_none();
    let done = if ours { answer(app, &mut req) } else { Err(Fail::new(403, "forbidden", "只能从 EvuiOS 里打开")) };
    if let Err(f) = done {
        let _ = req.refuse(&f);
        // What has not been read would take the answer away with it. Whoever hears the answer sends no more.
        let _ = req.stream.shutdown(std::net::Shutdown::Write);
        let _ = req.stream.set_read_timeout(Some(Duration::from_secs(2)));
        let (begun, mut buf) = (Instant::now(), vec![0; 64 * 1024]);
        while begun.elapsed() < SLOW && matches!(crate::read(&mut req.stream, &mut buf), Ok(1..)) {}
    }
}

fn answer(app: &Arc<App>, req: &mut Request) -> Result<(), Fail> {
    let at = |p: &str| path(p, &app.home).map(names::reach);
    let real = |p: &str| names::real(p, &app.home);
    let (method, route) = (req.method.clone(), req.path.clone());
    let v: Value = match (&*method, route.strip_prefix("/api/").unwrap_or_default()) {
        ("GET", "live") => return live::page(app, req),
        ("GET", "term") => return app.terms.attach(req),
        ("GET", "list") => files::list(&real(req.need("path")?)?)?,
        ("GET", "info") => files::info(&at(req.need("path")?)?)?,
        ("GET", "text") => text::read(&real(req.need("path")?)?, req.asked("from") == Some("end"))?,
        ("GET", "peek") => archive::peek(&real(req.need("path")?)?)?,
        ("GET", "trash") => trash::list(),
        ("GET", "raw") => return raw(app, req),
        ("GET", "search") => {
            let (p, q) = (real(req.need("path")?)?, req.need("q")?.to_owned());
            let mut l = req.lines()?;
            let _ = walk::search(&p, &q, &mut |v| l.say(&v));
            return Ok(());
        }
        ("GET", "sizes") => {
            let p = real(req.need("path")?)?;
            fs::read_dir(&p)?;
            let mut l = req.lines()?;
            let _ = walk::sizes(&p, &mut |v| l.say(&v));
            return Ok(());
        }
        ("POST", "new") => {
            let New { dir, name, folder } = req.json()?;
            let p = real(&dir)?.join(new_name(&name)?);
            jobs::guard_target_in(app, &mounts::all(), &p)?;
            if folder { fs::create_dir(&p)? } else { drop(OpenOptions::new().write(true).create_new(true).open(&p)?) }
            mounts::flush_soon(&p);
            json!({"path": to_text(&p)})
        }
        ("POST", "rename") => {
            let Rename { path, name } = req.json()?;
            let from = at(&path)?;
            let all = mounts::all();
            jobs::guard_entry_in(app, &all, &from)?;
            let to = from.with_file_name(new_name(&name)?);
            let same_entry = fs::symlink_metadata(&from)
                .and_then(|a| fs::symlink_metadata(&to).map(|b| (a.dev(), a.ino()) == (b.dev(), b.ino())))
                .unwrap_or(false);
            if same_entry {
                jobs::guard_entry_in(app, &all, &to)?;
            } else {
                jobs::guard_target_in(app, &all, &to)?;
            }
            files::rename(&from, &to)?;
            mounts::flush_soon(&to);
            json!({"path": to_text(&to)})
        }
        ("POST", "mode") => {
            let Mode { paths, mode } = req.json()?;
            paths.iter().try_for_each(|p| {
                let target = at(p)?;
                jobs::guard_target(&target)?;
                let resolved = real(p)?;
                jobs::guard_target(&resolved)?;
                files::set_mode(&resolved, mode).map_err(Fail::from)
            })?;
            json!({})
        }
        ("POST", "save") => {
            let s: Save = req.json()?;
            let target = at(&s.path)?;
            jobs::guard_target_in(app, &mounts::all(), &target)?;
            json!({"mark": text::save(&target, &s.what)?})
        }
        ("POST", "clash") => {
            let Names { names, to } = req.json()?;
            let to = real(&to)?;
            let there: Vec<_> = names.iter().filter_map(|n| Some((n, to.join(new_name(n).ok()?)))).filter(|(_, p)| names::is_taken(p)).collect();
            json!({"clash": there.iter().map(|(n, _)| n).collect::<Vec<_>>(), "folders": there.iter().any(|(_, p)| p.is_dir())})
        }
        ("POST", "upload") => upload(app, req)?,
        ("POST", "job") => {
            let o: Order = req.json()?;
            json!({"id": jobs::begin(app, o)?})
        }
        ("POST", "job/stop") => {
            app.jobs.stop(req.json::<Id>()?.id);
            json!({})
        }
        ("POST", "job/forget") => {
            app.jobs.forget(req.json::<Id>()?.id);
            app.live.tell_now(|| Some(json!({"jobs": app.jobs.view()})));
            json!({})
        }
        ("POST", "term/new") => {
            let Shell { cwd, run } = req.json()?;
            json!({"id": Terms::open(app, cwd.map(|p| real(&p)).transpose()?, run)?})
        }
        ("POST", "term/close") => {
            app.terms.close(req.json::<Id>()?.id)?;
            json!({})
        }
        _ => return Err(Fail::new(404, "not_found", "没有这个接口")),
    };
    req.answer(&v)?;
    Ok(())
}

/// As `encodeURIComponent` does it.
fn encode(name: &std::ffi::OsStr) -> String {
    name.as_bytes().iter().map(|b| if b.is_ascii_alphanumeric() || b"-_.".contains(b) { char::from(*b).to_string() } else { format!("%{b:02X}") }).collect()
}

fn raw(app: &App, req: &mut Request) -> Result<(), Fail> {
    let p = names::reach(path(req.need("path")?, &app.home)?);
    let f = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(names::follow(p.clone()))?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(Fail::bad("这不是普通文件"));
    }
    let end = p.extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let shown = SHOWN.iter().find(|(x, _)| *x == end && req.asked("as") != Some("download"));
    let save = format!("Content-Disposition: attachment; filename*=UTF-8''{}\r\n", encode(p.file_name().unwrap_or_default()));
    let (kind, more) = shown.map_or(("application/octet-stream", &*save), |(_, k)| (k, ""));
    // A video that is paused takes nothing for as long as the owner likes.
    let _ = req.send_file(f, &m, kind, more);
    Ok(())
}

fn upload(app: &App, req: &mut Request) -> Result<Value, Fail> {
    let dir = names::follow(path(req.need("dir")?, &app.home)?);
    let name = new_name(req.need("name")?)?;
    let clash: Clash = serde_json::from_value(req.asked("clash").unwrap_or("both").into()).map_err(|_| Fail::bad("看不懂的请求"))?;
    if mounts::space(&dir).is_some_and(|s| s.free < req.left) {
        return Err(Fail::new(507, "no_space", "空间不够了"));
    }
    let own = dir.join(&name);
    let all = mounts::all();
    if clash == Clash::Skip && names::is_taken(&own) {
        return Ok(json!({"path": null}));
    }
    if clash == Clash::Replace && !own.is_dir() {
        jobs::guard_target_in(app, &all, &own)?;
    } else {
        jobs::guard_target_in(app, &all, &names::free(&dir, &name, false))?;
    }
    req.stream.set_read_timeout(Some(SLOW))?;
    let (mut f, new) = part::create(&dir)?;
    let (mut buf, mut pace) = (vec![0; PIECE], part::Pace::new());
    loop {
        match req.read(&mut buf)? {
            0 => break,
            n => {
                f.write_all(&buf[..n])?;
                if pace.wrote(n) {
                    pace.push(&f)?;
                }
            }
        }
    }
    let _ = f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644));
    f.sync_all()?;
    let to = if clash == Clash::Replace && !own.is_dir() {
        jobs::guard_target_in(app, &mounts::all(), &own)?;
        own
    } else {
        let free = names::free(&dir, &name, false);
        jobs::guard_target_in(app, &mounts::all(), &free)?;
        free
    };
    new.becomes(&to)?;
    let _ = File::open(&dir).and_then(|d| d.sync_all());
    Ok(json!({"path": to_text(&to)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_with_the_key() {
        assert!(is_key("abc", b"abc") && !is_key("abd", b"abc") && !is_key("", b"abc") && !is_key("abcd", b"abc"));
    }

    #[test]
    fn nothing_that_could_run() {
        assert!(SHOWN.iter().all(|(_, k)| ["audio/", "video/", "image/"].iter().any(|t| k.starts_with(t)) && !k.contains("svg") && !k.contains("xml")));
        assert_eq!(encode("照片 1.jpg".as_ref()), "%E7%85%A7%E7%89%87%201.jpg");
    }
}
