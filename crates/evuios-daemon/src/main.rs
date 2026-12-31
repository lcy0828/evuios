use std::path::PathBuf;

use evuios_daemon::{Config, simulator};

const HELP: &str = "evuios-daemon [选项]
  --bind <地址:端口>        车机屏幕用的入口，默认 0.0.0.0:49600
  --remote <地址:端口>      远程入口，要输隐私密码，默认 0.0.0.0:49601，写 off 关闭
  --store-root <目录>       应用、设置和数据，默认 /opt/games/usr/evuios
  --run-root <目录>         运行时文件，默认 /run/evuios
  --simulate <地址:端口>    不连真车，改用模拟车辆，并在这个地址提供控制面板
  --role keeper             看护模式：意外退出后自动重新启动，新版本反复出错时退回上一版
  --self-test               热自升级预检：验证二进制、配置解析与内嵌资源后立即退出
  --version";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = evuios_daemon::helper(&args) {
        std::process::exit(code);
    }
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let store_root = PathBuf::from(value("--store-root").unwrap_or_else(|| "/opt/games/usr/evuios".into()));
    let run_root = PathBuf::from(value("--run-root").unwrap_or_else(|| "/run/evuios".into()));
    if args.iter().any(|a| a == "--self-test") {
        match evuios_daemon::updates::self_test(&store_root) {
            Ok(msg) => {
                println!("{msg}");
                return;
            }
            Err(e) => {
                eprintln!("self-test 失败：{e}");
                std::process::exit(42);
            }
        }
    }
    if value("--role").as_deref() == Some("keeper") {
        let i = args.iter().position(|a| a == "--role").unwrap_or(0);
        let rest = [&args[..i], &args[i + 2..]].concat();
        std::process::exit(evuios_daemon::keeper::run(&rest, &store_root, &run_root));
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        return println!("{}", env!("CARGO_PKG_VERSION"));
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return println!("{HELP}");
    }
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().with_env_filter(filter).with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout())).init();
    match start(value, store_root, run_root) {
        Ok(false) => {}
        Ok(true) => std::process::exit(evuios_daemon::keeper::AGAIN),
        Err(e) => {
            eprintln!("EvuiOS 无法启动：{e}");
            std::process::exit(1);
        }
    }
}

fn start(value: impl Fn(&str) -> Option<String>, store_root: PathBuf, run_root: PathBuf) -> Result<bool, Box<dyn std::error::Error>> {
    // SAFETY: no other thread exists yet.
    unsafe { libc::umask(0o022) };
    let simulate = value("--simulate");
    let remote = match value("--remote").as_deref() {
        Some("off") => None,
        Some(a) => Some(a.parse()?),
        // Nobody wants to reach a pretend car from outside.
        None => simulate.is_none().then_some(([0, 0, 0, 0], 49601).into()),
    };
    let cfg = Config {
        bind: value("--bind").as_deref().unwrap_or("0.0.0.0:49600").parse()?,
        remote,
        store_root,
        run_root,
        system_root: "/".into(),
        dev: simulate.is_some(),
        plugin_host: evuios_daemon::keeper::current_binary()?,
    };
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async {
        if let Some(panel) = simulate {
            simulator::start(cfg.run_root.join("vehicle.sock"), panel.parse()?);
        }
        evuios_daemon::run(cfg).await.map_err(Into::into)
    })
}
