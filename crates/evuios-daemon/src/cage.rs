//! What a program gets to see that has not asked to be root: the system's own programs and libraries,
//! its own files, and nothing else. It runs as a user of its own, in process, file and network spaces
//! of its own, and kernel calls that no ordinary program needs do not exist for it.
//!
//! Its host puts all of this together between fork and exec, see [`crate::native_host`]. If any part of
//! it does not work on this car, the program does not start: a wall with a hole in it is worse than
//! none, because somebody would count on it.

use std::os::fd::RawFd;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cage {
    /// Its user and its group. Nobody else has them.
    pub user: u32,
    /// An empty folder on which its view of the system is put together.
    pub stage: PathBuf,
    /// What came with the program, to be seen at `program`. None of it can be changed.
    pub package: PathBuf,
    /// Outside, only what can be run is there. It is at the same place inside.
    pub program: PathBuf,
    /// So are these.
    pub own: Vec<PathBuf>,
    /// The network it gets, see [`Room`].
    pub net: RawFd,
}

/// What a host answers that could not put the cage together. The last line it writes begins like this and says why.
pub const NOT_CAGED: i32 = 113;
pub const NO_CAGE: &str = "这台车做不到隔离，程序没有启动";

#[cfg(not(target_os = "linux"))]
pub use elsewhere::{Outside, Room, enter};
#[cfg(target_os = "linux")]
pub use linux::{Outside, Room, enter};
#[cfg(target_os = "linux")]
pub(crate) use linux::{check, mount, text};

/// Developers work on other systems too. There, a program runs without all this, or not at all.
#[cfg(not(target_os = "linux"))]
mod elsewhere {
    use std::io;
    use std::os::fd::RawFd;

    fn no<T>() -> io::Result<T> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "只有 Linux 能把程序隔离开"))
    }

    pub struct Outside;

    impl Outside {
        pub fn leave() -> io::Result<Self> {
            no()
        }
        pub fn back(self) -> io::Result<()> {
            no()
        }
    }

    pub struct Room;

    impl Room {
        pub fn new(_: Option<u16>) -> io::Result<(Self, std::net::TcpListener)> {
            no()
        }
        pub fn fd(&self) -> RawFd {
            -1
        }
        pub async fn connect(&self, _: u16) -> io::Result<tokio::net::TcpStream> {
            no()
        }
    }

    pub fn enter(_: &super::Cage) -> io::Result<()> {
        no()
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::CString;
    use std::fs::{self, File};
    use std::io;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::path::Path;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use tokio::net::{TcpSocket, TcpStream};
    use tokio::sync::oneshot;

    use evuios_store::files_below;

    use super::Cage;
    use crate::native_host::LEFTOVER_TIME;

    /// Processes and threads together. The system has room for some ten thousand of all apps.
    const MOST_THREADS: u64 = 4096;
    /// Files in memory: as large as it takes, but not everything the car has. It counts as used by the
    /// app, see [`crate::usage`].
    const IN_MEMORY: &str = "mode=1777,size=25%";

    pub(crate) fn check(r: libc::c_int) -> io::Result<libc::c_int> {
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
    }

    // ------------------------------------------------------------ process space

    /// This process, while its next child begins a process space of its own. It cannot start threads
    /// until it is back.
    pub struct Outside(File);

    impl Outside {
        pub fn leave() -> io::Result<Self> {
            let here = File::open("/proc/self/ns/pid")?;
            // SAFETY: a plain C call.
            check(unsafe { libc::unshare(libc::CLONE_NEWPID) })?;
            Ok(Self(here))
        }

        pub fn back(self) -> io::Result<()> {
            // SAFETY: the file stays open meanwhile.
            check(unsafe { libc::setns(self.0.as_raw_fd(), libc::CLONE_NEWPID) }).map(drop)
        }
    }

    // ------------------------------------------------------------ going in

    /// Called in the child, the first of its process space. Returns in a child of its own, which goes on
    /// to become the program. The first one stays behind and looks after it.
    pub fn enter(c: &Cage) -> io::Result<()> {
        named("单独的空间", spaces(c))?;
        files(c)?;
        named("用户", become_user(c.user))?;
        named("系统调用", forget_calls())?;
        // SAFETY: a plain C call.
        named("工作目录", check(unsafe { libc::chdir(text(&c.program)?.as_ptr()) }).map(drop))?;
        named("进程", split())
    }

    fn named<T>(what: &str, r: io::Result<T>) -> io::Result<T> {
        r.map_err(|e| io::Error::other(format!("{what}：{e}")))
    }

    pub(crate) fn text(p: impl AsRef<Path>) -> io::Result<CString> {
        Ok(CString::new(p.as_ref().as_os_str().as_bytes())?)
    }

    fn spaces(c: &Cage) -> io::Result<()> {
        const NAME: &[u8] = b"evuios";
        // SAFETY: plain C calls on valid memory.
        unsafe {
            libc::umask(0o022);
            check(libc::unshare(libc::CLONE_NEWNS | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS))?;
            check(libc::setns(c.net, libc::CLONE_NEWNET))?;
            check(libc::sethostname(NAME.as_ptr().cast(), NAME.len() as _))?;
        }
        // Nothing that happens here is seen outside.
        mount(None, Path::new("/"), None, libc::MS_REC | libc::MS_PRIVATE, None)
    }

    pub(crate) fn mount(from: Option<&Path>, to: &Path, kind: Option<&str>, flags: libc::c_ulong, data: Option<&str>) -> io::Result<()> {
        let from = from.map(text).transpose()?;
        let (to, kind, data) = (text(to)?, kind.map(CString::new).transpose()?, data.map(CString::new).transpose()?);
        let or_null = |s: &Option<CString>| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        // SAFETY: every pointer is a valid string or null.
        check(unsafe { libc::mount(or_null(&from), to.as_ptr(), or_null(&kind), flags, or_null(&data).cast()) }).map(drop)
    }

    const READ_ONLY: libc::c_ulong = libc::MS_RDONLY | libc::MS_NODEV;

    /// Shows a folder or a file in another place.
    fn bind(from: &Path, to: &Path, flags: libc::c_ulong) -> io::Result<()> {
        let bound = || {
            if fs::metadata(from)?.is_dir() {
                fs::create_dir_all(to)?;
            } else if !to.exists() {
                fs::create_dir_all(to.parent().unwrap_or(to))?;
                File::create(to)?;
            }
            mount(Some(from), to, None, libc::MS_BIND, None)?;
            mount(None, to, None, libc::MS_REMOUNT | libc::MS_BIND | libc::MS_NOSUID | flags, None)
        };
        named(&from.display().to_string(), bound())
    }

    fn new_folder(kind: &str, to: &Path, flags: libc::c_ulong, options: &str) -> io::Result<()> {
        named(&format!("{kind} {}", to.display()), fs::create_dir_all(to).and_then(|()| mount(Some(Path::new(kind)), to, Some(kind), libc::MS_NOSUID | flags, Some(options))))
    }

    const SYSTEM: &[&str] = &["usr", "bin", "sbin", "lib", "lib32", "lib64", "libx32"];
    /// What ordinary programs look for there. Nothing about the car, its owner, or who may log in.
    const SETTINGS: &[&str] = &[
        "ssl", "ca-certificates", "pki", "fonts", "ld.so.cache", "ld.so.conf", "ld.so.conf.d", "ld-musl-x86_64.path", "localtime", "timezone", "alternatives",
        "mime.types", "services", "protocols", "terminfo", "os-release", "gai.conf", "bash.bashrc", "profile", "python3",
    ];
    const DEVICES: &[&str] = &["null", "zero", "full", "random", "urandom", "tty"];

    fn files(c: &Cage) -> io::Result<()> {
        let root = &c.stage;
        let inside = |p: &Path| root.join(p.strip_prefix("/").unwrap_or(p));
        new_folder("tmpfs", root, libc::MS_NODEV, "mode=0755,size=16m")?;
        for name in SYSTEM {
            let from = Path::new("/").join(name);
            match fs::symlink_metadata(&from) {
                // `/bin` is a part of `/usr` on most systems.
                Ok(m) if m.is_symlink() => named(name, fs::read_link(&from).and_then(|to| symlink(to, root.join(name))))?,
                Ok(_) => bind(&from, &root.join(name), READ_ONLY)?,
                Err(_) => {}
            }
        }
        let etc = root.join("etc");
        named("/etc", settings(&etc, c))?;
        for name in SETTINGS {
            // Some of them are links to places that are not here.
            if let Ok(from) = fs::canonicalize(Path::new("/etc").join(name)) {
                bind(&from, &etc.join(name), READ_ONLY)?;
            }
        }
        new_folder("proc", &root.join("proc"), libc::MS_NODEV | libc::MS_NOEXEC, "")?;
        // How many processors there are.
        let cpu = Path::new("/sys/devices/system/cpu");
        if cpu.exists() {
            bind(cpu, &inside(cpu), READ_ONLY)?;
        }
        devices(&root.join("dev"))?;
        new_folder("tmpfs", &root.join("tmp"), libc::MS_NODEV, IN_MEMORY)?;
        named("/var", fs::create_dir_all(root.join("var")).and_then(|()| symlink("/tmp", root.join("var/tmp"))))?;
        named("/run", fs::create_dir_all(root.join("run")))?;
        bind(&c.package, &inside(&c.program), READ_ONLY)?;
        // Seen like this, its drive might let them run as well. Those in memory certainly do.
        for name in files_below(&c.program)? {
            let p = c.program.join(name);
            let m = fs::symlink_metadata(&p)?;
            if m.is_file() && m.mode() & 0o100 != 0 {
                bind(&p, &inside(&p), READ_ONLY)?;
            }
        }
        for own in &c.own {
            bind(own, &inside(own), libc::MS_NODEV)?;
        }
        named("根目录", turn_around(root))?;
        mount(None, Path::new("/"), None, libc::MS_REMOUNT | libc::MS_BIND | libc::MS_NOSUID | READ_ONLY, None)
    }

    fn settings(etc: &Path, c: &Cage) -> io::Result<()> {
        fs::create_dir_all(etc)?;
        let (id, home) = (c.user, c.own.first().map_or(Path::new("/"), |p| p));
        fs::write(etc.join("passwd"), format!("root:x:0:0:root:/:/bin/false\napp:x:{id}:{id}:app:{}:/bin/sh\nnobody:x:65534:65534:nobody:/:/bin/false\n", home.display()))?;
        fs::write(etc.join("group"), format!("root:x:0:\napp:x:{id}:\nnogroup:x:65534:\n"))?;
        fs::write(etc.join("hosts"), "127.0.0.1 localhost evuios\n::1 localhost\n")?;
        fs::write(etc.join("hostname"), "evuios\n")?;
        fs::write(etc.join("nsswitch.conf"), "passwd: files\ngroup: files\nhosts: files dns\n")?;
        // Nobody answers there, and that at once. Names are looked up by the proxy.
        fs::write(etc.join("resolv.conf"), "nameserver 127.0.0.1\noptions timeout:1 attempts:1\n")
    }

    fn devices(dev: &Path) -> io::Result<()> {
        new_folder("tmpfs", dev, 0, "mode=0755,size=64k")?;
        for name in DEVICES {
            bind(&Path::new("/dev").join(name), &dev.join(name), 0)?;
        }
        for (name, to) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2")] {
            symlink(to, dev.join(name))?;
        }
        new_folder("tmpfs", &dev.join("shm"), libc::MS_NODEV | libc::MS_NOEXEC, IN_MEMORY)?;
        // Only for programs that open terminals, so it may be missing.
        if new_folder("devpts", &dev.join("pts"), libc::MS_NOEXEC, "newinstance,ptmxmode=0666,mode=0620").is_ok() {
            symlink("pts/ptmx", dev.join("ptmx"))?;
        }
        mount(None, dev, None, libc::MS_REMOUNT | libc::MS_BIND | libc::MS_NOSUID | libc::MS_RDONLY, None)
    }

    /// The new root becomes the only one.
    fn turn_around(root: &Path) -> io::Result<()> {
        let (root, here) = (text(root)?, c".");
        // SAFETY: plain C calls on valid strings.
        unsafe {
            check(libc::chdir(root.as_ptr()))?;
            check(libc::syscall(libc::SYS_pivot_root, here.as_ptr(), here.as_ptr()) as libc::c_int)?;
            check(libc::umount2(here.as_ptr(), libc::MNT_DETACH))?;
            check(libc::chdir(c"/".as_ptr())).map(drop)
        }
    }

    fn become_user(id: u32) -> io::Result<()> {
        // SAFETY: plain system calls on this process.
        unsafe {
            // Whoever writes to `/dev/stdout` opens it again, and may only open what is theirs.
            for output in [1, 2] {
                let mut s: libc::stat = std::mem::zeroed();
                check(libc::fstat(output, &mut s))?;
                if s.st_mode & libc::S_IFMT == libc::S_IFIFO {
                    check(libc::fchown(output, id, id))?;
                }
            }
            for (what, most) in [(libc::RLIMIT_CORE, 0), (libc::RLIMIT_NPROC, MOST_THREADS)] {
                let r = libc::rlimit { rlim_cur: most as libc::rlim_t, rlim_max: most as libc::rlim_t };
                check(libc::setrlimit(what, &r))?;
            }
            // Not even a program that belongs to root may give any of them back. The kernel knows fewer than this.
            for right in 0..64 {
                libc::prctl(libc::PR_CAPBSET_DROP, right, 0, 0, 0);
            }
            check(libc::setgroups(0, std::ptr::null()))?;
            check(libc::setresgid(id, id, id))?;
            check(libc::setresuid(id, id, id))?;
            check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)).map(drop)
        }
    }

    // ------------------------------------------------------------ kernel calls

    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc000_00b7;

    /// For whoever looks after a computer. An ordinary user could hardly do anything with them; most of
    /// the holes that let one become root were in here.
    const NEVER: &[libc::c_long] = &[
        libc::SYS_mount, libc::SYS_umount2, libc::SYS_pivot_root, libc::SYS_chroot, libc::SYS_open_tree, libc::SYS_move_mount, libc::SYS_fsopen, libc::SYS_fsconfig, libc::SYS_fsmount,
        libc::SYS_fspick, libc::SYS_mount_setattr, libc::SYS_unshare, libc::SYS_setns, libc::SYS_bpf, libc::SYS_perf_event_open, libc::SYS_userfaultfd, libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter, libc::SYS_io_uring_register, libc::SYS_keyctl, libc::SYS_add_key, libc::SYS_request_key, libc::SYS_init_module, libc::SYS_finit_module,
        libc::SYS_delete_module, libc::SYS_kexec_load, libc::SYS_reboot, libc::SYS_swapon, libc::SYS_swapoff, libc::SYS_syslog, libc::SYS_acct, libc::SYS_quotactl, libc::SYS_quotactl_fd,
        libc::SYS_settimeofday, libc::SYS_clock_settime, libc::SYS_adjtimex, libc::SYS_clock_adjtime, libc::SYS_name_to_handle_at, libc::SYS_open_by_handle_at, libc::SYS_lookup_dcookie,
        libc::SYS_nfsservctl, libc::SYS_vhangup,
    ];
    const FAMILIES: &[libc::c_int] = &[libc::AF_UNIX, libc::AF_INET, libc::AF_INET6, libc::AF_NETLINK];
    const NEW_SPACES: u32 =
        (libc::CLONE_NEWNS | libc::CLONE_NEWCGROUP | libc::CLONE_NEWUTS | libc::CLONE_NEWIPC | libc::CLONE_NEWUSER | libc::CLONE_NEWPID | libc::CLONE_NEWNET) as u32;

    fn rules() -> Vec<libc::sock_filter> {
        const LOAD: u16 = 0x20;
        const EQUALS: u16 = 0x15;
        const AT_LEAST: u16 = 0x35;
        const HAS_ANY: u16 = 0x45;
        const ANSWER: u16 = 0x06;
        const ALLOW: u32 = 0x7fff_0000;
        const ARG_0: u32 = 16;
        const ARG_1: u32 = 24;
        let op = |code, yes, no, k| libc::sock_filter { code, jt: yes, jf: no, k };
        let refuse = |error: i32| op(ANSWER, 0, 0, libc::SECCOMP_RET_ERRNO | error as u32);
        let allow = op(ANSWER, 0, 0, ALLOW);
        let mut p = vec![op(LOAD, 0, 0, 4), op(EQUALS, 1, 0, ARCH), refuse(libc::ENOSYS), op(LOAD, 0, 0, 0)];
        if cfg!(target_arch = "x86_64") {
            // The same calls once more under other numbers.
            p.extend([op(AT_LEAST, 0, 1, 0x4000_0000), refuse(libc::ENOSYS)]);
        }
        for n in NEVER {
            p.extend([op(EQUALS, 0, 1, *n as u32), refuse(libc::EPERM)]);
        }
        // What it is asked for is in memory, where a filter cannot look. Everybody then falls back to the older one.
        p.extend([op(EQUALS, 0, 1, libc::SYS_clone3 as u32), refuse(libc::ENOSYS)]);
        p.extend([op(EQUALS, 0, 4, libc::SYS_clone as u32), op(LOAD, 0, 0, ARG_0), op(HAS_ANY, 0, 1, NEW_SPACES), refuse(libc::EPERM), allow]);
        let n = FAMILIES.len() as u8;
        p.extend([op(EQUALS, 0, n + 3, libc::SYS_socket as u32), op(LOAD, 0, 0, ARG_0)]);
        p.extend(FAMILIES.iter().enumerate().map(|(i, f)| op(EQUALS, n - i as u8, 0, *f as u32)));
        p.extend([refuse(libc::EAFNOSUPPORT), allow]);
        // Typing into somebody else's terminal.
        p.extend([op(EQUALS, 0, 5, libc::SYS_ioctl as u32), op(LOAD, 0, 0, ARG_1), op(EQUALS, 1, 0, 0x5412), op(EQUALS, 0, 1, 0x541c), refuse(libc::EPERM), allow]);
        p.push(allow);
        p
    }

    fn forget_calls() -> io::Result<()> {
        let mut rules = rules();
        let all = libc::sock_fprog { len: rules.len() as u16, filter: rules.as_mut_ptr() };
        // SAFETY: `all` points to a valid program that outlives the call.
        check(unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &raw const all) }).map(drop)
    }

    // ------------------------------------------------------------ the first process

    static PROGRAM: AtomicI32 = AtomicI32::new(0);

    extern "C" fn pass_on(_: libc::c_int) {
        let p = PROGRAM.load(Ordering::Relaxed);
        if p > 0 {
            // SAFETY: allowed in a signal handler. The whole group, as a terminal would.
            unsafe { libc::kill(-p, libc::SIGTERM) };
        }
    }

    /// The kernel ends everybody in a process space together with its first process, and that one has to
    /// collect whoever has lost its parent. A program expects neither, so it is the second.
    fn split() -> io::Result<()> {
        // SAFETY: plain C calls on local values. There is only this one thread.
        unsafe {
            let (mut term, mut before) = (std::mem::zeroed(), std::mem::zeroed());
            libc::sigemptyset(&mut term);
            libc::sigaddset(&mut term, libc::SIGTERM);
            // Kept until somebody is there to hear it.
            libc::sigprocmask(libc::SIG_BLOCK, &term, &mut before);
            match check(libc::fork())? {
                0 => {
                    libc::setpgid(0, 0);
                    libc::sigprocmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
                    Ok(())
                }
                program => {
                    // Whoever of the two is first.
                    libc::setpgid(program, program);
                    PROGRAM.store(program, Ordering::Relaxed);
                    libc::signal(libc::SIGTERM, pass_on as *const () as libc::sighandler_t);
                    // Whoever reads what the program writes waits until nobody has the other end any more.
                    if libc::syscall(libc::SYS_close_range, 0, u32::MAX, 0) != 0 {
                        (0..4096).for_each(|fd| _ = libc::close(fd));
                    }
                    libc::sigprocmask(libc::SIG_UNBLOCK, &term, std::ptr::null_mut());
                    libc::_exit(look_after(program))
                }
            }
        }
    }

    /// Returns how the program ended, once nothing of it is left.
    fn look_after(program: libc::pid_t) -> i32 {
        let mut code = 0;
        // SAFETY: plain C calls on local values.
        unsafe {
            loop {
                let mut status = 0;
                let p = libc::waitpid(-1, &mut status, 0);
                if p == program {
                    code = if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) };
                    break;
                }
                if p < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
            // The time that a host gives to helpers outside of a cage. After that the kernel ends them.
            PROGRAM.store(0, Ordering::Relaxed);
            libc::kill(-1, libc::SIGTERM);
            let until = Instant::now() + LEFTOVER_TIME;
            while Instant::now() < until {
                let mut status = 0;
                match libc::waitpid(-1, &mut status, libc::WNOHANG) {
                    0 => std::thread::sleep(Duration::from_millis(20)),
                    -1 => break,
                    _ => {}
                }
            }
        }
        code
    }

    // ------------------------------------------------------------ network

    /// A network of its own. Nothing is in it but the program and the one door that the daemon answers.
    pub struct Room {
        space: File,
        /// Sockets belong to the network of the thread that makes them, and one thread lives there.
        make: mpsc::Sender<(IpAddr, oneshot::Sender<io::Result<OwnedFd>>)>,
    }

    impl Room {
        /// `taken`: the port that the program itself wants to have.
        pub fn new(taken: Option<u16>) -> io::Result<(Self, std::net::TcpListener)> {
            let (make, wanted) = mpsc::channel::<(IpAddr, oneshot::Sender<io::Result<OwnedFd>>)>();
            let (tell, told) = mpsc::channel();
            std::thread::Builder::new().name("program-network".into()).spawn(move || {
                let _ = tell.send(furnish(taken));
                // As long as anybody may want to talk to the program.
                while let Ok((at, to)) = wanted.recv() {
                    let _ = to.send(socket(at));
                }
            })?;
            let (space, door) = told.recv().map_err(io::Error::other)??;
            Ok((Self { space, make }, door))
        }

        pub fn fd(&self) -> RawFd {
            self.space.as_raw_fd()
        }

        /// As if somebody inside had asked for it.
        pub async fn connect(&self, port: u16) -> io::Result<TcpStream> {
            let mut last = io::Error::from(io::ErrorKind::ConnectionRefused);
            for at in [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)] {
                let (to, got) = oneshot::channel();
                self.make.send((at, to)).map_err(io::Error::other)?;
                let fd = got.await.map_err(io::Error::other)??;
                // SAFETY: a new socket that nobody else has.
                let s = unsafe { TcpSocket::from_raw_fd(fd.into_raw_fd()) };
                match s.connect(SocketAddr::new(at, port)).await {
                    Ok(s) => return Ok(s),
                    Err(e) => last = e,
                }
            }
            Err(last)
        }
    }

    fn socket(at: IpAddr) -> io::Result<OwnedFd> {
        let family = if at.is_ipv4() { libc::AF_INET } else { libc::AF_INET6 };
        // SAFETY: a plain C call, and what it returns is ours.
        unsafe { Ok(OwnedFd::from_raw_fd(check(libc::socket(family, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0))?)) }
    }

    /// Runs in the thread that lives there.
    fn furnish(taken: Option<u16>) -> io::Result<(File, std::net::TcpListener)> {
        // SAFETY: plain C calls on valid memory. Only this thread moves.
        unsafe {
            check(libc::unshare(libc::CLONE_NEWNET))?;
            let s = OwnedFd::from_raw_fd(check(libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0))?);
            let mut lo: libc::ifreq = std::mem::zeroed();
            lo.ifr_name[..2].copy_from_slice(&[b'l' as libc::c_char, b'o' as libc::c_char]);
            check(libc::ioctl(s.as_raw_fd(), libc::SIOCGIFFLAGS as _, &mut lo))?;
            lo.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
            check(libc::ioctl(s.as_raw_fd(), libc::SIOCSIFFLAGS as _, &lo))?;
        }
        // Its own network, so it may have port 80 as well.
        let _ = fs::write("/proc/sys/net/ipv4/ip_unprivileged_port_start", "0");
        let door = loop {
            let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            if Some(l.local_addr()?.port()) != taken {
                break l;
            }
        };
        Ok((File::open("/proc/thread-self/ns/net")?, door))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// What the kernel would answer to one call.
        fn asked(arch: u32, nr: libc::c_long, arg_0: u32, arg_1: u32) -> u32 {
            let rules = rules();
            let (mut at, mut have) = (0, 0u32);
            loop {
                let r = &rules[at];
                let jump = |yes: bool| at + 1 + usize::from(if yes { r.jt } else { r.jf });
                at = match r.code {
                    0x20 => {
                        have = match r.k { 0 => nr as u32, 4 => arch, 16 => arg_0, 24 => arg_1, k => panic!("{k}") };
                        at + 1
                    }
                    0x15 => jump(have == r.k),
                    0x35 => jump(have >= r.k),
                    0x45 => jump(have & r.k != 0),
                    0x06 => return r.k,
                    c => panic!("{c}"),
                };
            }
        }

        #[test]
        fn only_what_nobody_needs_is_refused() {
            let no = |e: i32| libc::SECCOMP_RET_ERRNO | e as u32;
            let yes = 0x7fff_0000;
            for n in [libc::SYS_read, libc::SYS_execve, libc::SYS_ptrace, libc::SYS_personality, libc::SYS_accept4, libc::SYS_close_range] {
                assert_eq!(asked(ARCH, n, 0, 0), yes, "{n}");
            }
            for n in NEVER {
                assert_eq!(asked(ARCH, *n, 0, 0), no(libc::EPERM), "{n}");
            }
            assert_eq!(asked(ARCH, libc::SYS_clone3, 0, 0), no(libc::ENOSYS));
            assert_eq!(asked(ARCH, libc::SYS_clone, 0x3d_0f00, 0), yes, "a thread");
            for f in [libc::CLONE_NEWUSER, libc::CLONE_NEWNS, libc::CLONE_NEWNET] {
                assert_eq!(asked(ARCH, libc::SYS_clone, f as u32 | 17, 0), no(libc::EPERM));
            }
            for f in FAMILIES {
                assert_eq!(asked(ARCH, libc::SYS_socket, *f as u32, 0), yes, "{f}");
            }
            for f in [libc::AF_PACKET, libc::AF_VSOCK, libc::AF_ALG, libc::AF_BLUETOOTH, libc::AF_CAN] {
                assert_eq!(asked(ARCH, libc::SYS_socket, f as u32, 0), no(libc::EAFNOSUPPORT), "{f}");
            }
            assert_eq!([0x5412, 0x541c, 0x5413].map(|c| asked(ARCH, libc::SYS_ioctl, 0, c)), [no(libc::EPERM), no(libc::EPERM), yes]);
            assert_eq!(asked(0x4000_0003, libc::SYS_read, 0, 0), no(libc::ENOSYS), "32 bit");
            if cfg!(target_arch = "x86_64") {
                assert_eq!(asked(ARCH, 0x4000_0000, 0, 0), no(libc::ENOSYS));
            }
        }
    }
}
