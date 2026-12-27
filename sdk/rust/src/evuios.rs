//! EvuiOS 插件 SDK。
//!
//! 插件没有主循环：EvuiOS 每次送来一件事，处理完就返回。调用接口的结果也是一件事，所以用回调接收。
//! 处理多久都行，只是后面的事要等着。要算很久时隔一会儿写一条日志：60 秒没有任何动静，会当成卡住了重新启动。
//!
//! ```ignore
//! use evuios_plugin::*;
//!
//! #[derive(Default)]
//! struct Demo { parked: bool }
//!
//! impl Plugin for Demo {
//!     fn event(&mut self, host: &mut Host<Self>, event: Event) {
//!         if let Event::Vehicle(v) = event {
//!             if v.parked && !self.parked {
//!                 host.send("notify.show", json!({"text": "已停车"}));
//!             }
//!             self.parked = v.parked;
//!         }
//!     }
//! }
//! export!(Demo);
//! ```
#![allow(dead_code)]

use std::collections::BTreeMap;

use serde::Deserialize;
pub use serde_json::{Value, json};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Reading<T> {
    /// `None`：读不到。不能当作“已停车”或“为零”。
    pub value: Option<T>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct VehicleState {
    /// `park`、`reverse`、`neutral`、`drive`
    pub gear: Reading<String>,
    pub speed: Reading<f64>,
    pub soc: Reading<f64>,
    pub day_mode: Reading<bool>,
    pub display_on: Reading<bool>,
    /// 原车是否开启哨兵模式，读不到时为 None。
    pub sentry: Reading<bool>,
    /// 确认在 P 挡且车速为 0。
    pub parked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// 需要在 `plugin.events` 里写 `vehicle.state.changed`，并申请 `vehicle.state` 权限（“始终允许”）。
    Vehicle(VehicleState),
    /// `timer.set` 设的定时器到时，附它的 id。
    Timer(String),
    /// 自己的页面用 `evuios.plugin.send` 发来的内容，或者原生程序、自动化规则用 `plugin.send` 发来的。
    Message(Value),
    /// 车主修改了设置，附全部设置值。
    Settings(Value),
    /// 有应用或自动化请你执行 `provides.actions` 里的动作，`from` 是请你帮忙的应用。需要在 `plugin.events`
    /// 里写 `actions.run`，做完或做不到都要用 [`Host::answer`] 回一次。对方一般只等 10 秒，要做更久的先回答，再慢慢做。
    Action { run: String, action: String, value: Value, from: String },
    /// 其他应用的读数变了，键是完整名字，例如 `community.tires/front_left`。null 表示现在不知道。
    Signals(BTreeMap<String, Value>),
    /// 用 `net.connect` 或 `devices.connect` 打开的连接收到内容，附你给它起的名字。
    Socket { socket: String, got: Got },
    Other { name: String, data: Value },
}

/// 打开的连接带来的内容。
#[derive(Clone, Debug, PartialEq)]
pub enum Got {
    Text(String),
    Bytes(Vec<u8>),
    /// 断了，之后不会再有内容。要不要重连由你决定，常见做法是用 `timer.set` 过一分钟再试。
    Closed { code: u16, reason: String },
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

type Then<P> = Box<dyn FnOnce(&mut P, &mut Host<P>, Result<Value, ApiError>)>;

pub struct Host<P> {
    next: u64,
    waiting: BTreeMap<String, Then<P>>,
}

pub trait Plugin: Default + 'static {
    /// 启动后调用一次。插件会随应用更新和车辆休眠重启，需要保留的内容请存到 `storage`。
    fn start(&mut self, _host: &mut Host<Self>) {}
    fn event(&mut self, host: &mut Host<Self>, event: Event);
}

impl<P: Plugin> Host<P> {
    /// 调用接口，结果交给 `then`。可以一次调用很多个，不用等前一个有结果。
    pub fn call(&mut self, method: &str, params: Value, then: impl FnOnce(&mut P, &mut Self, Result<Value, ApiError>) + 'static) {
        self.next += 1;
        let id = self.next.to_string();
        emit(&json!({"id": id, "method": method, "params": params}));
        self.waiting.insert(id, Box::new(then));
    }

    /// 调用接口，不关心结果。失败会写进应用日志。
    pub fn send(&mut self, method: &'static str, params: Value) {
        self.call(method, params, move |_, host, r| {
            if let Err(e) = r {
                host.warn(&format!("{method}：{}", e.message));
            }
        });
    }

    /// 发给自己的页面，页面用 `evuios.plugin.onMessage` 接收。
    pub fn to_page(&mut self, message: Value) {
        self.send("plugin.send", json!({"message": message}));
    }

    /// 更新自己在 `provides.signals` 里写的读数。5 分钟没有再更新会变成“不知道”，所以没变化也要定期发。
    pub fn publish(&mut self, values: Value) {
        self.send("signals.publish", json!({"values": values}));
    }

    /// 回答 [`Event::Action`]。`Ok` 里的内容会带回给对方，没有要带的就写 `Value::Null`；`Err` 里的话会显示给车主。
    pub fn answer(&mut self, run: &str, r: Result<Value, String>) {
        self.send("actions.answer", match r {
            Ok(value) => json!({"run": run, "ok": true, "value": value}),
            Err(why) => json!({"run": run, "ok": false, "message": why}),
        });
    }

    /// 从打开的连接发出文字。
    pub fn say(&mut self, socket: &str, text: &str) {
        self.send("socket.send", json!({"socket": socket, "text": text}));
    }

    /// 从打开的连接发出二进制内容。
    pub fn say_bytes(&mut self, socket: &str, bytes: &[u8]) {
        self.send("socket.send", json!({"socket": socket, "base64": to_base64(bytes)}));
    }

    pub fn info(&self, text: &str) {
        write_log(1, text);
    }

    pub fn warn(&self, text: &str) {
        write_log(2, text);
    }

    /// 1970 年以来的毫秒数。
    pub fn now_ms(&self) -> i64 {
        now()
    }
}

#[cfg(target_arch = "wasm32")]
mod host_calls {
    #[link(wasm_import_module = "evuios")]
    unsafe extern "C" {
        pub fn send(ptr: *const u8, len: usize);
        pub fn log(level: u32, ptr: *const u8, len: usize);
        pub fn now_ms() -> i64;
        pub fn random(ptr: *mut u8, len: usize);
    }
}

fn emit(v: &Value) {
    let s = v.to_string();
    #[cfg(target_arch = "wasm32")]
    // SAFETY: the host only reads this range, and only during the call.
    unsafe {
        host_calls::send(s.as_ptr(), s.len())
    };
    #[cfg(not(target_arch = "wasm32"))]
    testing::SENT.with(|q| q.borrow_mut().push(serde_json::from_str(&s).expect("valid")));
}

fn write_log(level: u32, s: &str) {
    #[cfg(target_arch = "wasm32")]
    // SAFETY: as above.
    unsafe {
        host_calls::log(level, s.as_ptr(), s.len())
    };
    #[cfg(not(target_arch = "wasm32"))]
    println!("[{level}] {s}");
}

fn now() -> i64 {
    #[cfg(target_arch = "wasm32")]
    // SAFETY: no arguments, no memory.
    return unsafe { host_calls::now_ms() };
    #[cfg(not(target_arch = "wasm32"))]
    testing::NOW.with(std::cell::Cell::get)
}

/// 用随机数填满 `out`，例如生成编号和密钥。别的库要随机数时也接到这里。
pub fn random(out: &mut [u8]) {
    #[cfg(target_arch = "wasm32")]
    // SAFETY: the host fills this range, and only during the call.
    unsafe {
        host_calls::random(out.as_mut_ptr(), out.len())
    };
    #[cfg(not(target_arch = "wasm32"))]
    testing::fill(out);
}

/// 插件和它等待中的回调。由 [`export!`] 使用；测试时可以直接创建，见 [`testing`]。
pub struct Runner<P: Plugin> {
    pub plugin: P,
    host: Host<P>,
}

impl<P: Plugin> Default for Runner<P> {
    fn default() -> Self {
        Self { plugin: P::default(), host: Host { next: 0, waiting: BTreeMap::new() } }
    }
}

impl<P: Plugin> Runner<P> {
    pub fn handle(&mut self, mut m: Value) {
        match m["type"].as_str() {
            Some("start") => self.plugin.start(&mut self.host),
            Some("reply") => {
                let Some(then) = m["id"].as_str().and_then(|id| self.host.waiting.remove(id)) else { return };
                let r = if m["ok"] == true { Ok(m["result"].take()) } else { Err(serde_json::from_value(m["error"].take()).unwrap_or_default()) };
                then(&mut self.plugin, &mut self.host, r);
            }
            Some("event") => {
                let mut data = m["data"].take();
                let e = match m["name"].as_str().unwrap_or_default() {
                    "vehicle.state.changed" => Event::Vehicle(serde_json::from_value(data).unwrap_or_default()),
                    "timer" => Event::Timer(data["id"].as_str().unwrap_or_default().to_owned()),
                    "plugin.message" => Event::Message(data["message"].take()),
                    "settings.changed" => Event::Settings(data),
                    "actions.run" => Event::Action {
                        run: data["run"].as_str().unwrap_or_default().to_owned(),
                        action: data["action"].as_str().unwrap_or_default().to_owned(),
                        from: data["from"].as_str().unwrap_or_default().to_owned(),
                        value: data["value"].take(),
                    },
                    "signals.changed" => Event::Signals(serde_json::from_value(data["values"].take()).unwrap_or_default()),
                    name @ ("socket.message" | "socket.closed") => {
                        let text = |k: &str| data[k].as_str().unwrap_or_default().to_owned();
                        let got = match () {
                            () if name == "socket.closed" => Got::Closed { code: data["code"].as_u64().unwrap_or_default() as u16, reason: text("reason") },
                            () if data["text"].is_string() => Got::Text(text("text")),
                            () => Got::Bytes(from_base64(&text("base64")).unwrap_or_default()),
                        };
                        Event::Socket { socket: text("socket"), got }
                    }
                    name => Event::Other { name: name.to_owned(), data },
                };
                self.plugin.event(&mut self.host, e);
            }
            _ => {}
        }
    }
}

/// 把插件交给 EvuiOS。整个工程里只写一次。
#[macro_export]
macro_rules! export {
    ($plugin:ty) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            thread_local! {
                static RUNNER: std::cell::RefCell<$crate::evuios::Runner<$plugin>> = std::cell::RefCell::default();
            }
            #[unsafe(no_mangle)]
            extern "C" fn evuios_alloc(len: usize) -> *mut u8 {
                Box::leak(vec![0u8; len].into_boxed_slice()).as_mut_ptr()
            }
            #[unsafe(no_mangle)]
            extern "C" fn evuios_handle(ptr: *mut u8, len: usize) {
                // SAFETY: exactly the block that `evuios_alloc` has just given out.
                let bytes = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) };
                if let Ok(m) = $crate::evuios::parse(&bytes) {
                    RUNNER.with(|r| r.borrow_mut().handle(m));
                }
            }
        };
    };
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// 每个字符代表的数。64 表示不是 base64 里的字符。
const FROM_BASE64: [u8; 256] = {
    let (mut all, mut i) = ([64; 256], 0);
    while i < 64 {
        all[BASE64[i] as usize] = i as u8;
        i += 1;
    }
    all
};

/// `files.write`、`socket.send` 等接口用 base64 传二进制内容。
pub fn to_base64(b: &[u8]) -> String {
    let mut o = Vec::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = u32::from_be_bytes([0, c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)]);
        let four = [18, 12, 6, 0].map(|by| BASE64[(n >> by & 63) as usize]);
        o.extend_from_slice(&four[..=c.len()]);
        o.extend_from_slice(&b"=="[..3 - c.len()]);
    }
    String::from_utf8(o).unwrap_or_default()
}

/// 格式有误时为 `None`。
pub fn from_base64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=').as_bytes();
    let mut o = Vec::with_capacity(s.len() / 4 * 3 + 2);
    for c in s.chunks(4) {
        let mut n = 0u32;
        for i in 0..4 {
            let part = c.get(i).map_or(0, |x| FROM_BASE64[*x as usize]);
            if part == 64 {
                return None;
            }
            n = n << 6 | u32::from(part);
        }
        o.extend_from_slice(&n.to_be_bytes()[1..c.len()]);
    }
    (s.len() % 4 != 1).then_some(o)
}

pub fn parse(b: &[u8]) -> Result<Value, serde_json::Error> {
    serde_json::from_slice(b)
}

/// 在电脑上测试插件：`cargo test`。
#[cfg(not(target_arch = "wasm32"))]
pub mod testing {
    use super::*;
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub(super) static SENT: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
        pub static NOW: Cell<i64> = const { Cell::new(0) };
        static NEXT: Cell<u64> = const { Cell::new(1) };
    }

    /// 测试里的随机数：每次都不同，重新运行时又一样。
    pub(super) fn fill(out: &mut [u8]) {
        for b in out {
            NEXT.set(NEXT.get().wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407));
            *b = (NEXT.get() >> 56) as u8;
        }
    }

    /// 取走插件到目前为止发出的调用。
    pub fn sent() -> Vec<Value> {
        SENT.with(|q| std::mem::take(&mut *q.borrow_mut()))
    }

    impl<P: Plugin> Runner<P> {
        pub fn start(&mut self) {
            self.handle(json!({"type": "start"}));
        }
        pub fn event(&mut self, name: &str, data: Value) {
            self.handle(json!({"type": "event", "name": name, "data": data}));
        }
        pub fn reply(&mut self, call: &Value, result: Value) {
            self.handle(json!({"type": "reply", "id": call["id"], "ok": true, "result": result}));
        }
        pub fn vehicle(&mut self, gear: &str, speed: f64, soc: f64) {
            let v = |x: Value| json!({"value": x, "age_ms": 0});
            let parked = gear == "park" && speed == 0.0;
            self.event("vehicle.state.changed", json!({"gear": v(json!(gear)), "speed": v(json!(speed)), "soc": v(json!(soc)), "day_mode": v(json!(false)), "display_on": v(json!(true)), "parked": parked}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Counter {
        n: u64,
        last: String,
    }

    impl Plugin for Counter {
        fn start(&mut self, host: &mut Host<Self>) {
            host.call("storage.get", json!({"key": "n"}), |me, _, r| me.n = r.ok().and_then(|v| v["value"].as_u64()).unwrap_or(0));
        }
        fn event(&mut self, host: &mut Host<Self>, e: Event) {
            match e {
                Event::Timer(id) => self.last = id,
                Event::Action { run, action, from, value } => host.answer(&run, if action == "add" { Ok(json!([from, value])) } else { Err("不会".into()) }),
                Event::Vehicle(v) if v.parked => {
                    self.n += 1;
                    host.send("storage.set", json!({"key": "n", "value": self.n}));
                }
                _ => {}
            }
        }
    }

    #[test]
    fn bytes_survive_as_text() {
        for (b, s) in [(&b""[..], ""), (b"f", "Zg=="), (b"fo", "Zm8="), (b"foo", "Zm9v"), (b"\xff\xfe\x00\x10", "//4AEA==")] {
            assert_eq!((to_base64(b).as_str(), from_base64(s).as_deref()), (s, Some(b)));
        }
        assert!(from_base64("Z").is_none() && from_base64("Zm9v!").is_none() && from_base64("Zm9vé").is_none());
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(from_base64(&to_base64(&all)), Some(all));
        #[derive(Default)]
        struct Line(Vec<Got>);
        impl Plugin for Line {
            fn event(&mut self, host: &mut Host<Self>, e: Event) {
                if let Event::Socket { socket, got } = e {
                    if got == Got::Text("ping".into()) {
                        host.say(&socket, "pong");
                        host.say_bytes(&socket, &[0, 255]);
                    }
                    self.0.push(got);
                }
            }
        }
        let mut r = Runner::<Line>::default();
        r.event("socket.message", json!({"socket": "a", "text": "ping"}));
        r.event("socket.message", json!({"socket": "a", "base64": "AP8="}));
        r.event("socket.closed", json!({"socket": "a", "code": 4900, "reason": "连接断了"}));
        assert_eq!(r.plugin.0[1..], [Got::Bytes(vec![0, 255]), Got::Closed { code: 4900, reason: "连接断了".into() }]);
        let sent = testing::sent();
        assert_eq!((&sent[0]["params"], &sent[1]["params"]["base64"]), (&json!({"socket": "a", "text": "pong"}), &json!("AP8=")));
    }

    #[test]
    fn random_numbers_differ_from_one_time_to_the_next() {
        let (mut a, mut b) = ([0; 16], [0; 16]);
        random(&mut a);
        random(&mut b);
        assert!(a != b && a != [0; 16]);
    }

    #[test]
    fn replies_reach_their_callback_and_unknown_values_are_not_parked() {
        let mut r = Runner::<Counter>::default();
        r.start();
        let asked = testing::sent();
        r.reply(&asked[0], json!({"value": 4}));
        r.vehicle("park", 0.0, 50.0);
        assert_eq!((r.plugin.n, testing::sent()[0]["params"]["value"].as_u64()), (5, Some(5)));
        r.event("vehicle.state.changed", json!({"gear": {"value": null}}));
        r.event("timer", json!({"id": "t"}));
        assert_eq!((r.plugin.n, r.plugin.last.as_str()), (5, "t"));
        r.event("actions.run", json!({"run": "7", "action": "fly", "value": null}));
        assert_eq!(testing::sent()[0]["params"], json!({"run": "7", "ok": false, "message": "不会"}));
        r.event("actions.run", json!({"run": "8", "action": "add", "value": 2, "from": "a.b"}));
        assert_eq!(testing::sent()[0]["params"], json!({"run": "8", "ok": true, "value": ["a.b", 2]}));
    }
}
