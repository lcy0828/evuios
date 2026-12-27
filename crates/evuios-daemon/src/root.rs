//! `root.run`: one command that may do anything, as `su -c` is on a phone. The owner has agreed before
//! it gets here, see `api`, and has read it if they want to be asked each time.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evpkg_spec::Manifest;
use evuios_api::{ApiError, ErrorCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;
use tokio::sync::watch;

use crate::core::Core;
use crate::native_host::{self, Order};
use crate::session::random_hex;
use crate::native;

const USUAL_TIME_S: u64 = 60;
/// Before the owner says yes to a command.
pub const CAUTION: &str = "命令是应用写的，能查看和修改车机里的一切，执行以后撤销不了。";
const MAX_TIME_S: u64 = 86_400;
/// Of each of the two. They are in memory until the command is done.
const MAX_OUTPUT: usize = 4 * 1024 * 1024;
/// The system itself takes no more than 128 KB in one piece, and 2 MB together with the environment.
const MAX_PIECE: usize = 120 * 1024;
const MAX_COMMAND: usize = 1024 * 1024;
const AT_ONCE: usize = 64;
/// For a command that is told to stop.
const STOP_TIME: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize)]
pub struct Command {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    stdin: Option<String>,
    #[serde(default)]
    timeout_s: Option<u64>,
}

impl Command {
    pub fn read(p: &Value) -> Result<Self, ApiError> {
        let c = Self::deserialize(p).map_err(|e| ApiError::invalid(format!("参数有误：{e}")))?;
        let all = || c.args.iter().chain([&c.command]);
        if c.command.trim().is_empty() {
            return Err(ApiError::invalid("command 不能为空"));
        }
        if all().any(|a| a.contains('\0')) {
            return Err(ApiError::invalid("命令和参数里不能有空字符"));
        }
        if all().any(|a| a.len() > MAX_PIECE) || all().map(|a| a.len() + 1).sum::<usize>() > MAX_COMMAND {
            return Err(ApiError::invalid("命令和每个参数最多 120 KB，加起来最多 1 MB，更长的内容请放在 stdin 里"));
        }
        if c.timeout_s.is_some_and(|s| !(1..=MAX_TIME_S).contains(&s)) {
            return Err(ApiError::invalid(format!("timeout_s 应为 1 到 {MAX_TIME_S}")));
        }
        Ok(c)
    }
}

/// Everything that decides what a command does, for the owner to read. In a rule some of it only comes later.
pub fn in_full(p: &Value) -> String {
    let say = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let mut all = say(&p["command"]);
    match &p["args"] {
        Value::Array(args) => all.extend(args.iter().enumerate().map(|(i, a)| format!("\n${} = {}", i + 1, say(a)))),
        Value::Null => {}
        later => all += &format!("\n$1、$2…… = {}", say(later)),
    }
    if !p["stdin"].is_null() {
        all += &format!("\n标准输入：\n{}", say(&p["stdin"]));
    }
    all
}

struct App {
    running: BTreeSet<i32>,
    /// Reserved for those that have no number yet.
    starting: usize,
    /// Nothing that was started before may go on.
    end: watch::Sender<()>,
}

/// The commands that are running now.
#[derive(Default)]
pub struct Commands(Mutex<BTreeMap<String, App>>);

/// One of them. Counts until it is really gone.
struct One<'a> {
    of: &'a Commands,
    app_id: String,
    pid: Option<i32>,
    ended: watch::Receiver<()>,
}

impl Commands {
    fn begin(&self, app_id: &str) -> Result<One<'_>, ApiError> {
        let mut g = self.0.lock().unwrap();
        let a = g.entry(app_id.into()).or_insert_with(|| App { running: BTreeSet::new(), starting: 0, end: watch::Sender::new(()) });
        if a.running.len() + a.starting >= AT_ONCE {
            return Err(ApiError::new(ErrorCode::RateLimited, format!("最多同时执行 {AT_ONCE} 条命令")));
        }
        a.starting += 1;
        Ok(One { of: self, app_id: app_id.into(), pid: None, ended: a.end.subscribe() })
    }

    pub fn processes(&self) -> Vec<(String, i32)> {
        self.0.lock().unwrap().iter().flat_map(|(id, a)| a.running.iter().map(|p| (id.clone(), *p))).collect()
    }

    /// The app is about to go, or may not do this any more.
    pub fn end(&self, app_id: &str) {
        if let Some(a) = self.0.lock().unwrap().get(app_id) {
            a.end.send_replace(());
        }
    }

    /// Returns when all of them are gone.
    pub async fn end_and_wait(&self, app_id: &str) {
        self.end(app_id);
        let left = || self.0.lock().unwrap().contains_key(app_id);
        let gone = async { while left() { tokio::time::sleep(Duration::from_millis(20)).await } };
        let _ = tokio::time::timeout(native_host::longest(STOP_TIME) + Duration::from_secs(2), gone).await;
    }
}

impl One<'_> {
    fn has_number(&mut self, pid: Option<i32>) {
        if let (Some(p), Some(a)) = (pid, self.of.0.lock().unwrap().get_mut(&self.app_id)) {
            a.running.insert(p);
            a.starting -= 1;
            self.pid = Some(p);
        }
    }
}

impl Drop for One<'_> {
    fn drop(&mut self) {
        let mut g = self.of.0.lock().unwrap();
        if let Some(a) = g.get_mut(&self.app_id) {
            match self.pid {
                Some(p) => drop(a.running.remove(&p)),
                None => a.starting -= 1,
            }
            if a.running.is_empty() && a.starting == 0 {
                g.remove(&self.app_id);
            }
        }
    }
}

/// What the command reads, in a file that nobody can find: it is gone with the last who has it open.
fn input(core: &Core, text: &str) -> io::Result<File> {
    let path = core.cfg.run_root.join(format!("input-{}", random_hex::<8>()));
    let mut f = File::options().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
    fs::remove_file(&path)?;
    f.write_all(text.as_bytes())?;
    f.rewind()?;
    Ok(f)
}

fn spawn(core: &Core, app_id: &str, c: &Command) -> io::Result<Child> {
    let f = native::folders(core, app_id)?;
    let input = c.stdin.as_deref().map(|t| input(core, t)).transpose()?;
    let order = Order { stop_s: STOP_TIME.as_secs(), input: input.as_ref().map(AsRawFd::as_raw_fd), ..Order::default() };
    let mut p = native_host::command(&core.cfg.plugin_host, &order);
    p.args(["sh", "-c", &c.command, "sh"]).args(&c.args).current_dir(&f.data);
    native::environment(core, &mut p, &f);
    native::see_the_screen(&mut p);
    p.spawn()
}

/// The beginning of what it says. The rest is read all the same: a command that nobody listens to stands still.
async fn beginning(from: Option<impl AsyncRead + Unpin>) -> (Vec<u8>, bool) {
    let (mut kept, mut more, mut buf) = (Vec::new(), false, vec![0; 16 * 1024]);
    let Some(mut from) = from else { return (kept, more) };
    while let Ok(n) = from.read(&mut buf).await && n > 0 {
        let fits = n.min(MAX_OUTPUT - kept.len());
        kept.extend_from_slice(&buf[..fits]);
        more |= fits < n;
    }
    (kept, more)
}

fn text((bytes, cut): &(Vec<u8>, bool)) -> String {
    let s = String::from_utf8_lossy(bytes);
    // Half a letter at the end is our doing.
    if *cut { s.trim_end_matches('\u{fffd}').to_owned() } else { s.into_owned() }
}

pub async fn run(core: &Arc<Core>, m: &Manifest, c: Command) -> Result<Value, ApiError> {
    if core.runtime.lock().unwrap().leaving.contains(&m.app_id) {
        return Err(ApiError::new(ErrorCode::PermissionDenied, "应用正在卸载"));
    }
    let mut one = core.root.begin(&m.app_id)?;
    let time = Duration::from_secs(c.timeout_s.unwrap_or(USUAL_TIME_S));
    let (at, id) = (core.clone(), m.app_id.clone());
    let started = tokio::task::spawn_blocking(move || {
        let _rt = tokio::runtime::Handle::current().enter();
        spawn(&at, &id, &c)
    });
    let started = started.await.unwrap_or_else(|_| Err(io::Error::other("内部错误")));
    let mut child = started.map_err(|e| ApiError::new(ErrorCode::Internal, format!("命令无法启动：{e}")))?;
    one.has_number(child.id().map(|p| p as i32));
    // The command ends when this closes, also if whoever wanted it does not wait any longer.
    let lifeline = child.stdin.take();
    let said = tokio::spawn({
        let (out, err) = (child.stdout.take(), child.stderr.take());
        async move { tokio::join!(beginning(out), beginning(err)) }
    });
    let ended = tokio::select! {
        s = child.wait() => Ok(s),
        () = tokio::time::sleep(time) => Err(ApiError::new(ErrorCode::Timeout, format!("命令在 {} 秒内没有结束，已停止", time.as_secs()))),
        _ = one.ended.changed() => Err(ApiError::new(ErrorCode::PermissionDenied, "命令已停止：应用被停用，或者车主收回了最高权限")),
    };
    drop(lifeline);
    let status = match ended {
        Ok(s) => s.map_err(|e| ApiError::new(ErrorCode::Internal, e.to_string()))?,
        Err(why) => {
            if tokio::time::timeout(native_host::longest(STOP_TIME) + Duration::from_secs(1), child.wait()).await.is_err() {
                let _ = child.kill().await;
            }
            return Err(why);
        }
    };
    let (out, err) = said.await.map_err(|_| ApiError::from(ErrorCode::Internal))?;
    Ok(json!({"code": status.code().unwrap_or(-1), "stdout": text(&out), "stderr": text(&err), "truncated": out.1 || err.1}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_cannot_work_is_refused_before_anybody_is_asked() {
        let read = |v: Value| Command::read(&v).map(|_| in_full(&v)).map_err(|e| e.message);
        assert_eq!(read(json!({"command": "id"})).unwrap(), "id");
        assert_eq!(read(json!({"command": "cp \"$1\" \"$2\"", "args": ["a b", "c"], "stdin": "x"})).unwrap(), "cp \"$1\" \"$2\"\n$1 = a b\n$2 = c\n标准输入：\nx");
        for (bad, why) in [
            (json!({"command": " \n"}), "不能为空"),
            (json!({"command": "a\u{0}b"}), "空字符"),
            (json!({"command": "a", "args": ["x".repeat(MAX_PIECE + 1)]}), "stdin"),
            (json!({"command": "a", "args": vec!["x".repeat(MAX_PIECE); 9]}), "stdin"),
            (json!({"command": "a", "timeout_s": 0}), "timeout_s"),
            (json!({"command": "a", "timeout_s": 86_401}), "timeout_s"),
        ] {
            assert!(read(bad).unwrap_err().contains(why), "{why}");
        }
    }

    #[test]
    fn everybody_is_counted_until_they_are_gone() {
        let c = Commands::default();
        let mut all: Vec<One> = (0..AT_ONCE).map(|_| c.begin("a.b").unwrap()).collect();
        assert!(c.begin("a.b").is_err() && c.begin("a.c").is_ok());
        for (i, o) in all.iter_mut().enumerate().take(3) {
            o.has_number(Some(100 + i as i32));
        }
        assert_eq!(c.processes().len(), 3);
        all.truncate(1);
        assert!(!all[0].ended.has_changed().unwrap() && c.begin("a.b").is_ok());
        c.end("a.b");
        assert!(all[0].ended.has_changed().unwrap());
        assert!(!c.begin("a.b").unwrap().ended.has_changed().unwrap(), "what comes later is not meant");
        all.clear();
        assert!(c.0.lock().unwrap().is_empty());
    }
}
