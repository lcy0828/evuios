//! Files and a terminal for the whole car. The page asks, this does it, because a page can see neither.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

mod archive;
mod fail;
mod files;
mod http;
mod jobs;
mod live;
mod mounts;
mod names;
mod part;
mod serve;
mod term;
mod text;
mod trash;
mod walk;
mod ws;

/// EvuiOS gives us ten seconds, and needs some of them itself.
const GOODBYE: Duration = Duration::from_secs(6);

pub struct App {
    key: Vec<u8>,
    /// Where EvuiOS answers. It contains a key, so it is not shown to anybody.
    api: Option<String>,
    data: PathBuf,
    package: PathBuf,
    home: PathBuf,
    live: live::Live,
    jobs: jobs::Jobs,
    terms: term::Terms,
}

/// Something that went wrong in one thread does not concern the others.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads once. That something else has woken us up, as when all programs are held and let go again, does not mean
/// that anything is wrong.
pub fn read(from: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match from.read(buf) {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            r => return r,
        }
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn random() -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    // Seeded by the system. Only a name that nobody else uses, not a secret.
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

impl App {
    fn call(&self, method: &str, params: &Value) -> Option<Value> {
        let (host, path) = self.api.as_ref()?.strip_prefix("http://")?.split_once('/')?;
        let body = json!({"method": method, "params": params}).to_string();
        let mut s = TcpStream::connect(host).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
        s.write_all(format!("POST /{path}/call HTTP/1.0\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).ok()?;
        let mut all = Vec::new();
        // It may keep the connection open. What has come until then is enough.
        let _ = s.read_to_end(&mut all);
        let at = all.windows(4).position(|w| w == b"\r\n\r\n")?;
        let mut v: Value = serde_json::Deserializer::from_slice(&all[at + 4..]).into_iter().next()?.ok()?;
        v.get_mut("result").map(Value::take)
    }

    pub fn notify(&self, text: &str) {
        let _ = self.call("notify.show", &json!({"text": text}));
    }

    /// How far the owner's clock is from UTC, in seconds.
    pub fn offset(&self) -> Option<i64> {
        self.call("system.info", &json!({}))?["utc_offset_s"].as_i64()
    }
}

/// Where the owner of this program lives, if there is such a place. `HOME` is the folder of the app.
fn home(data: &Path) -> PathBuf {
    // SAFETY: a plain call.
    let me = unsafe { libc::getuid() }.to_string();
    let known = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let own = known.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|w| w.get(2) == Some(&&*me)).and_then(|w| w.get(5).map(PathBuf::from));
    own.filter(|p| p != Path::new("/") && p.is_dir()).unwrap_or_else(|| {
        let p = data.join("home");
        let _ = std::fs::create_dir_all(&p);
        p
    })
}

/// Holds back the signals that ask us to stop, in this thread and all that come from it.
fn stop_signals() -> libc::sigset_t {
    // SAFETY: a set that is initialised before it is used.
    unsafe {
        let mut s = std::mem::zeroed();
        libc::sigemptyset(&mut s);
        // Nobody waits for this one, and it would end us. See `jobs::is_written`.
        libc::sigaddset(&mut s, libc::SIGIO);
        libc::pthread_sigmask(libc::SIG_BLOCK, &s, std::ptr::null_mut());
        libc::sigemptyset(&mut s);
        libc::sigaddset(&mut s, libc::SIGTERM);
        libc::sigaddset(&mut s, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &s, std::ptr::null_mut());
        s
    }
}

fn main() {
    let stops = stop_signals();
    let var = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
    let (Some(port), Some(key), Some(data), Some(package)) = (var("PORT").and_then(|p| p.parse::<u16>().ok()), var("EVUIOS_PAGE_KEY"), var("EVUIOS_DATA_DIR"), var("EVUIOS_APP_DIR")) else {
        eprintln!("缺少 PORT、EVUIOS_PAGE_KEY、EVUIOS_DATA_DIR 或 EVUIOS_APP_DIR，请从 EvuiOS 里启动");
        exit(2);
    };
    let data = PathBuf::from(data);
    let app = Arc::new(App {
        key: key.into(),
        api: var("EVUIOS_API").map(|a| a.trim_end_matches('/').into()),
        home: home(&data),
        data,
        package: package.into(),
        live: live::Live::new(),
        jobs: jobs::Jobs::default(),
        terms: term::Terms::default(),
    });
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap_or_else(|e| {
        eprintln!("端口 {port} 用不了：{}", fail::say(&e));
        exit(1);
    });
    println!("已在端口 {port} 上等候");
    let a = app.clone();
    std::thread::spawn(move || {
        let mut which = 0;
        // SAFETY: a set that is initialised, and a number to write to.
        unsafe { libc::sigwait(&stops, &mut which) };
        let begun = Instant::now();
        a.jobs.stop_all();
        a.terms.close_all();
        while a.jobs.is_busy() && begun.elapsed() < GOODBYE {
            std::thread::sleep(Duration::from_millis(50));
        }
        exit(0);
    });
    live::begin(&app);
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let app = app.clone();
                let _ = std::thread::Builder::new().spawn(move || serve::connection(&app, s));
            }
            // Too many open files, most likely. They become fewer.
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}
