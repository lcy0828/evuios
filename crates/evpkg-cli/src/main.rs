//! The developer's tool: create, try out, check, pack and publish apps.

mod car;
mod dev;
mod migrate;
mod new;
mod pack;
mod review;

use std::path::{Path, PathBuf};

const HELP: &str = "evpkg：EvuiOS 应用开发工具

开发
  evpkg new <应用标识> [--with ui,plugin,native,module,automation,theme] [--ts]
                                                 创建工程，--ts 使用 TypeScript
  evpkg dev [目录…] [--port 49610] [--open]      本地平台＋模拟车辆，改完自动刷新，可同时装几个应用
                       [--lan] [--official]      允许手机等设备打开；按官方签名运行（开发自带应用时用）
                       [--program 文件]          在这台电脑上代替 native.service 运行，它是给车机编译的
  evpkg test [目录] [-- 命令…]                   启动本地平台后运行你的测试，默认 npm test
  evpkg check [目录]                             与车机安装时相同的检查

发布
  evpkg keygen <目录>                            生成签名密钥
  evpkg pack [目录] [--out dist] [--key 私钥]    打包并签名
  evpkg repo <目录> --key 私钥 --name 名称 [--base-url 网址]
                                                 为目录里的应用包生成签名的软件源
  evpkg transfer <应用标识> --key 旧私钥 --to 新公钥 [--out dist]
                                                 更换签名密钥时的转移证明
  evpkg car-table <repo.json> --table 对照表 --key 官方私钥
                                                 只更新已发布软件源里的车辆对照表（EvuiOS 维护者用）

审核（决定要不要把别人的应用放进自己的商店）
  evpkg review <包.evpkg> [--old 旧包或放旧包的目录] [--out 目录] [--json]
                                                 谁做的、能做什么、和上一版差在哪、代码里要留意哪里；
                                                 --out 把新旧两版解开，方便自己看

车机（先在设置里打开开发者模式，设好隐私密码）
  evpkg install [目录或 .evpkg] --host <车机地址> --passcode <隐私密码>
  evpkg logs <应用标识> --host <车机地址> --passcode <隐私密码>
                                                 走远程入口，不写端口时是 49601

  evpkg migrate [目录]                           把 v1 的 evpkg.json 转成 v2，并列出要手工改的地方";

pub type Res<T = ()> = Result<T, String>;

/// Arguments: positional ones, `--name value` and `--flag`.
pub struct Args {
    pub plain: Vec<String>,
    options: Vec<(String, String)>,
    /// After `--`.
    pub rest: Vec<String>,
}

const FLAGS: &[&str] = &["ts", "open", "lan", "official", "json", "help"];

impl Args {
    fn parse(all: Vec<String>) -> Res<Self> {
        let mut a = Self { plain: Vec::new(), options: Vec::new(), rest: Vec::new() };
        let mut it = all.into_iter();
        while let Some(x) = it.next() {
            if x == "--" {
                a.rest = it.collect();
                break;
            }
            match x.strip_prefix("--") {
                Some(n) if FLAGS.contains(&n) => a.options.push((n.into(), String::new())),
                Some(n) => a.options.push((n.into(), it.next().ok_or(format!("--{n} 后面缺少内容"))?)),
                None => a.plain.push(x),
            }
        }
        Ok(a)
    }
    pub fn get(&self, name: &str) -> Option<&str> {
        self.options.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
    pub fn need(&self, name: &str) -> Res<&str> {
        self.get(name).ok_or(format!("缺少 --{name}"))
    }
    /// The project: the first positional argument or the current folder.
    pub fn dir(&self) -> PathBuf {
        self.plain.first().map_or_else(|| PathBuf::from("."), PathBuf::from)
    }
}

pub fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Res {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("{}：{e}", p.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}：{e}", path.display()))
}

pub fn read(path: &Path) -> Res<Vec<u8>> {
    std::fs::read(path).map_err(|e| format!("读不到 {}：{e}", path.display()))
}

fn main() {
    let mut all: Vec<String> = std::env::args().skip(1).collect();
    // The daemon inside `evpkg dev` starts plugins and programs with this same one.
    if let Some(code) = evuios_daemon::helper(&all) {
        std::process::exit(code);
    }
    if all.is_empty() || matches!(all[0].as_str(), "help" | "--help" | "-h") {
        return println!("{HELP}");
    }
    if matches!(all[0].as_str(), "--version" | "-V") {
        return println!("{}", env!("CARGO_PKG_VERSION"));
    }
    let what = all.remove(0);
    let r = Args::parse(all).and_then(|a| match what.as_str() {
        "new" => new::run(&a),
        "dev" => dev::run(&a),
        "test" => dev::test(&a),
        "check" => pack::check(&a),
        "keygen" => pack::keygen(&a),
        "pack" => pack::pack(&a),
        "repo" => pack::repo(&a),
        "transfer" => pack::transfer(&a),
        "car-table" => pack::set_car_table(&a),
        "review" => review::run(&a),
        "install" => car::install(&a),
        "logs" => car::logs(&a),
        "migrate" => migrate::run(&a),
        _ => Err(format!("没有命令 {what}\n\n{HELP}")),
    });
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
