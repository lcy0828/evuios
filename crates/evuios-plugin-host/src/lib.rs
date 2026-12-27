//! Runs one app's `plugin.wasm` in a process of its own.
//!
//! The process owns no files and no network: everything a plugin does is a JSON message to the
//! daemon, which checks it exactly like a call from the app's page. If the interpreter itself had a
//! hole, the process around it could still do next to nothing.
//!
//! ```text
//! daemon -> host   {"init":{"wasm":"<base64>","memory_mb":1024}} once
//!                  {"deliver":{...}}                             an event or a reply for the plugin,
//!                                                                without blanks around what it is
//! host -> daemon   {"ready":true,"sandbox":"full"}               or {"fault":"..."} and exit
//!                  {"call":{"id":"1","method":"...","params":{}}}
//!                  {"log":{"level":1,"text":"..."}}
//!                  {"done":true}                                 after every delivery
//! ```
//!
//! The plugin exports `memory`, `evuios_alloc(len) -> ptr` and `evuios_handle(ptr, len)`, and may
//! import `evuios.send(ptr, len)`, `evuios.log(level, ptr, len)`, `evuios.now_ms() -> i64` and
//! `evuios.random(ptr, len)`.
//!
//! How long it takes is not counted here. The daemon ends a process that does not answer any more.

mod harden;

use std::io::{BufRead, Write};

use base64::Engine as _;
use serde_json::{Value, json};
use wasmi::errors::LimiterError;
use wasmi::{Caller, Config, Engine, Error, Linker, Memory, Module, ResourceLimiter, Store, TypedFunc};

/// Longest single message in either direction, the same as for a page. All of it is in memory more than once.
pub const MAX_MESSAGE: usize = 33 * 1024 * 1024;
/// Functions that call each other, and what they keep meanwhile. It is on the heap, so this is not about
/// the stack of this process. A compiler has a limit of its own in the memory of the plugin.
const MAX_DEPTH: usize = 100_000;
const MAX_STACK_BYTES: usize = 64 * 1024 * 1024;
/// About one thing. Nobody reads more, and one that goes on for ever says the same all the time.
const MAX_LINES: u32 = 10_000;

struct Host {
    room: Room,
    out: Box<dyn FnMut(Value)>,
    lines: u32,
}

/// For the memory of the plugin.
struct Room {
    mb: u32,
    /// It wanted more. Most programs then only say that they cannot go on.
    refused: bool,
}

impl ResourceLimiter for Room {
    fn memory_growing(&mut self, _: usize, desired: usize, _: Option<usize>) -> Result<bool, LimiterError> {
        self.refused = desired as u64 > u64::from(self.mb) << 20;
        Ok(!self.refused)
    }

    fn table_growing(&mut self, _: usize, _: usize, _: Option<usize>) -> Result<bool, LimiterError> {
        Ok(true)
    }

    fn instances(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        1000
    }

    /// What is refused is counted for one.
    fn memories(&self) -> usize {
        1
    }
}

pub struct Plugin {
    store: Store<Host>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    handle: TypedFunc<(u32, u32), ()>,
}

fn engine() -> Engine {
    let mut c = Config::default();
    c.set_max_recursion_depth(MAX_DEPTH).set_max_stack_height(MAX_STACK_BYTES);
    Engine::new(&c)
}

fn memory_of(caller: &Caller<'_, Host>) -> Result<Memory, Error> {
    caller.get_export("memory").and_then(|e| e.into_memory()).ok_or_else(|| Error::new("no memory"))
}

fn text_from(caller: &Caller<'_, Host>, ptr: u32, len: u32) -> Result<String, Error> {
    let mem = memory_of(caller)?;
    if len as usize > MAX_MESSAGE {
        return Err(Error::new(format!("一条消息有 {} MB，最多 {} MB", len >> 20, MAX_MESSAGE >> 20)));
    }
    let range = (ptr as usize).checked_add(len as usize);
    let bytes = range.and_then(|end| mem.data(caller).get(ptr as usize..end)).ok_or_else(|| Error::new("message outside of memory"))?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn linker(engine: &Engine) -> Result<Linker<Host>, Error> {
    let mut l = Linker::new(engine);
    l.func_wrap("evuios", "send", |mut c: Caller<'_, Host>, ptr: u32, len: u32| -> Result<(), Error> {
        let text = text_from(&c, ptr, len)?;
        let call: Value = serde_json::from_str(&text).map_err(|e| Error::new(format!("send: {e}")))?;
        (c.data_mut().out)(json!({"call": call}));
        Ok(())
    })?;
    l.func_wrap("evuios", "log", |mut c: Caller<'_, Host>, level: u32, ptr: u32, len: u32| -> Result<(), Error> {
        c.data_mut().lines += 1;
        let (level, text) = match c.data().lines {
            ..MAX_LINES => (level, text_from(&c, ptr, len)?.chars().take(4000).collect()),
            MAX_LINES => (2, "处理这一件事时写的日志太多，后面的没有记下".to_owned()),
            _ => return Ok(()),
        };
        (c.data_mut().out)(json!({"log": {"level": level, "text": text}}));
        Ok(())
    })?;
    l.func_wrap("evuios", "now_ms", || -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
    })?;
    // Nothing in the module itself could tell apart two cars that start at the same moment.
    l.func_wrap("evuios", "random", |mut c: Caller<'_, Host>, ptr: u32, len: u32| -> Result<(), Error> {
        let (mem, range) = (memory_of(&c)?, (ptr as usize).checked_add(len as usize));
        let out = range.and_then(|end| mem.data_mut(&mut c).get_mut(ptr as usize..end)).ok_or_else(|| Error::new("random: outside of memory"))?;
        getrandom::getrandom(out).map_err(|e| Error::new(format!("random: {e}")))
    })?;
    Ok(l)
}

/// What the plugin asks for must exist, or it can never start. Used by `evpkg check` and installs.
pub fn validate(wasm: &[u8]) -> Result<(), String> {
    read(&engine(), wasm).map(drop)
}

fn read(engine: &Engine, wasm: &[u8]) -> Result<Module, String> {
    let module = Module::new(engine, wasm).map_err(|e| format!("无法读取插件：{e}"))?;
    for i in module.imports() {
        if i.module() != "evuios" || !matches!(i.name(), "send" | "log" | "now_ms" | "random") {
            return Err(format!("插件需要 {}.{}，EvuiOS 不提供。请以 wasm32-unknown-unknown 为目标编译", i.module(), i.name()));
        }
    }
    for need in ["memory", "evuios_alloc", "evuios_handle"] {
        if !module.exports().any(|e| e.name() == need) {
            return Err(format!("插件没有导出 {need}"));
        }
    }
    Ok(module)
}

impl Plugin {
    pub fn load(wasm: &[u8], memory_mb: u32, out: Box<dyn FnMut(Value)>) -> Result<Self, String> {
        let engine = engine();
        let module = read(&engine, wasm)?;
        let start = || -> Result<Self, Error> {
            let mut store = Store::new(&engine, Host { room: Room { mb: memory_mb, refused: false }, out, lines: 0 });
            store.limiter(|h| &mut h.room);
            let inst = linker(&engine)?.instantiate_and_start(&mut store, &module)?;
            let memory = inst.get_memory(&store, "memory").ok_or_else(|| Error::new("no memory"))?;
            let alloc = inst.get_typed_func(&store, "evuios_alloc")?;
            let handle = inst.get_typed_func(&store, "evuios_handle")?;
            // Compilers for some languages put global constructors here.
            if let Ok(init) = inst.get_typed_func::<(), ()>(&store, "_initialize") {
                init.call(&mut store, ())?;
            }
            Ok(Self { store, memory, alloc, handle })
        };
        start().map_err(|e| format!("插件启动失败：{e}"))
    }

    /// `message` is JSON. An error means the plugin is in an unknown state and has to be restarted.
    pub fn deliver(&mut self, message: &str) -> Result<(), String> {
        let bytes = message.as_bytes();
        let mut run = || -> Result<(), Error> {
            self.store.data_mut().lines = 0;
            let ptr = self.alloc.call(&mut self.store, bytes.len() as u32)?;
            self.memory.write(&mut self.store, ptr as usize, bytes)?;
            self.handle.call(&mut self.store, (ptr, bytes.len() as u32))
        };
        run().map_err(|e| {
            let room = &self.store.data().room;
            let hint = if room.refused { format!("。它要的内存超过了 {} MB，可以在 evpkg.json 里写 plugin.memory_mb", room.mb) } else { String::new() };
            format!("插件出错：{e}{hint}")
        })
    }

    pub fn memory_bytes(&self) -> usize {
        self.memory.data(&self.store).len()
    }
}

fn say(v: Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

/// Built from `selftest.wat`; a test keeps them equal.
pub const SELF_TEST: &[u8] = include_bytes!("selftest.wasm");

/// `evuios-daemon --role plugin-host`
pub fn run_stdio() -> i32 {
    let mut lines = std::io::stdin().lock().lines();
    let init = lines.next().and_then(Result::ok).and_then(|l| serde_json::from_str::<Value>(&l).ok());
    // The module may be large, and written like this it is not needed any more.
    let init = init.map(|v| v["init"].clone()).filter(Value::is_object).map(|v| {
        let wasm = base64::engine::general_purpose::STANDARD.decode(v["wasm"].as_str().unwrap_or_default());
        (wasm.unwrap_or_default(), v["memory_mb"].as_u64().unwrap_or(16) as u32, v["strict"] != false)
    });
    let Some((wasm, memory_mb, strict)) = init else {
        say(json!({"fault": "bad init"}));
        return 2;
    };
    // Everything the process needs from the system is open by now.
    let sandbox = harden::lock_down(memory_mb, wasm.len(), strict);
    let mut plugin = match Plugin::load(&wasm, memory_mb, Box::new(say)) {
        Ok(p) => p,
        Err(e) => {
            say(json!({"fault": e}));
            return 1;
        }
    };
    drop(wasm);
    say(json!({"ready": true, "sandbox": sandbox}));
    while let Some(Ok(line)) = lines.next() {
        // It can be long, and nobody but the plugin has to understand it.
        let Some(message) = line.strip_prefix("{\"deliver\":").and_then(|l| l.strip_suffix('}')) else { continue };
        match plugin.deliver(message) {
            Ok(()) => say(json!({"done": true})),
            Err(e) => {
                say(json!({"fault": e}));
                return 1;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    const HEAD: &str = r#"(module
        (import "evuios" "send" (func $send (param i32 i32)))
        (import "evuios" "log" (func $log (param i32 i32 i32)))
        (import "evuios" "random" (func $random (param i32 i32)))
        (memory (export "memory") 2)
        (func (export "evuios_alloc") (param i32) (result i32) (i32.const 65536))"#;

    #[test]
    fn the_self_test_is_current_and_works() {
        let wasm = wat::parse_str(include_str!("selftest.wat")).unwrap();
        if std::env::var_os("EVUIOS_WRITE").is_some() {
            std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/selftest.wasm"), &wasm).unwrap();
        }
        assert_eq!(wasm, std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/src/selftest.wasm")).unwrap());
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s = seen.clone();
        Plugin::load(&wasm, 16, Box::new(move |v| s.borrow_mut().push(v))).unwrap().deliver(r#"{"type":"start"}"#).unwrap();
        assert_eq!(seen.borrow().len(), 1);
    }

    fn plugin(body: &str) -> (Result<Plugin, String>, Rc<RefCell<Vec<Value>>>) {
        let wasm = wat::parse_str(format!("{HEAD}{body})")).unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s = seen.clone();
        (Plugin::load(&wasm, 16, Box::new(move |v| s.borrow_mut().push(v))), seen)
    }

    #[test]
    fn a_plugin_receives_events_and_sends_calls() {
        // Echoes whatever it gets.
        let (p, seen) = plugin(r#"(func (export "evuios_handle") (param i32 i32) (call $send (local.get 0) (local.get 1)))"#);
        p.unwrap().deliver(r#"{"id":"1","method":"notify.show"}"#).unwrap();
        assert_eq!(*seen.borrow(), [json!({"call": {"id": "1", "method": "notify.show"}})]);
    }

    #[test]
    fn random_numbers_come_from_the_system() {
        // Writes twenty digits, each one of ten letters, between two quotes, and sends them.
        let (p, seen) = plugin(
            r#"(func (export "evuios_handle") (param i32 i32) (local $i i32)
                 (i32.store8 (i32.const 0) (i32.const 34)) (i32.store8 (i32.const 21) (i32.const 34))
                 (call $random (i32.const 1) (i32.const 20))
                 (loop $l
                   (i32.store8 (i32.add (local.get $i) (i32.const 1)) (i32.add (i32.const 97) (i32.rem_u (i32.load8_u (i32.add (local.get $i) (i32.const 1))) (i32.const 10))))
                   (br_if $l (i32.ne (local.tee $i (i32.add (local.get $i) (i32.const 1))) (i32.const 20))))
                 (call $send (i32.const 0) (i32.const 22))
                 (call $random (local.get 0) (local.get 1)))"#,
        );
        let mut p = p.unwrap();
        p.deliver("").unwrap();
        p.deliver("").unwrap();
        let said: Vec<String> = seen.borrow().iter().map(|v| v["call"].as_str().unwrap().to_owned()).collect();
        assert!(said[0].len() == 20 && said[0] != said[1], "{said:?}");
    }

    #[test]
    fn what_cannot_be_done_is_said() {
        for (body, what) in [
            (r#"(func (export "evuios_handle") (param i32 i32) (call $send (i32.const 0x7fffff00) (i32.const 512)))"#, "outside"),
            (r#"(func (export "evuios_handle") (param i32 i32) (call $send (i32.const 0) (i32.const 0x7fffff00)))"#, "一条消息有 2047 MB，最多 33 MB"),
            (r#"(func (export "evuios_handle") (param i32 i32) (call $send (i32.const 0) (i32.const 1)))"#, "send: "),
            (r#"(func (export "evuios_handle") (param i32 i32) (call $random (i32.const 0x1ffff) (i32.const 2)))"#, "random: outside"),
            // Calls itself for ever.
            (r#"(func $f (export "evuios_handle") (param i32 i32) (call $f (local.get 0) (local.get 1)))"#, "插件出错"),
        ] {
            let (p, _) = plugin(body);
            let err = p.unwrap().deliver("{}").unwrap_err();
            assert!(err.contains(what) && !err.contains("memory_mb"), "{what}: {err}");
        }
    }

    #[test]
    fn one_that_has_a_lot_to_do_can_take_its_time() {
        // Millions of steps, fifty thousand calls inside of each other, and more to say than anybody reads.
        let (p, seen) = plugin(
            r#"(func $deep (param $n i32) (if (local.get $n) (then (call $deep (i32.sub (local.get $n) (i32.const 1))))))
               (func (export "evuios_handle") (param i32 i32) (local $i i32)
                 (call $deep (i32.const 50000))
                 (loop $l (br_if $l (i32.ne (local.tee $i (i32.add (local.get $i) (i32.const 1))) (i32.const 1000000))))
                 (local.set $i (i32.const 0))
                 (loop $l (call $log (i32.const 1) (local.get 0) (local.get 1))
                   (br_if $l (i32.ne (local.tee $i (i32.add (local.get $i) (i32.const 1))) (i32.const 12000)))))"#,
        );
        let mut p = p.unwrap();
        for _ in 0..2 {
            seen.borrow_mut().clear();
            p.deliver("5").unwrap();
            let s = seen.borrow();
            assert_eq!((s.len(), &s[0]), (MAX_LINES as usize, &json!({"log": {"level": 1, "text": "5"}})));
            assert!(s[s.len() - 1]["log"]["text"].as_str().unwrap().contains("日志太多"));
        }
    }

    #[test]
    fn memory_cannot_grow_past_the_limit() {
        let grow = r#"(func (export "evuios_handle") (param i32 i32)
            (loop $l (br_if $l (i32.ne (memory.grow (i32.const 16)) (i32.const -1)))) END)"#;
        let mut p = plugin(&grow.replace("END", "")).0.unwrap();
        p.deliver("{}").unwrap();
        assert!(p.memory_bytes() <= 16 * 1024 * 1024, "{}", p.memory_bytes());
        // Most give up when that happens, and then it helps to know why.
        let why = plugin(&grow.replace("END", "unreachable")).0.unwrap().deliver("{}").unwrap_err();
        assert!(why.contains("超过了 16 MB") && why.contains("plugin.memory_mb"), "{why}");
    }

    #[test]
    fn plugins_built_for_another_host_are_explained() {
        let wasi = wat::parse_str(r#"(module (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32))) (memory (export "memory") 1))"#).unwrap();
        assert!(validate(&wasi).unwrap_err().contains("wasm32-unknown-unknown"));
        let empty = wat::parse_str("(module (memory (export \"memory\") 1))").unwrap();
        assert!(validate(&empty).unwrap_err().contains("evuios_alloc"));
        assert!(validate(b"\0asm garbage").is_err());
    }
}
