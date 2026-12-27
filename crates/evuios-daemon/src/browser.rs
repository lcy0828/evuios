//! Tells the car's own browser from everything else that connects from within the car.
//!
//! The address proves nothing. A tunnel, an SSH forwarding, or Tailscale without a network card of
//! its own hand over what somebody far away sends as if this computer had sent it, and any program
//! here can connect as well. But Linux knows which process holds the other end, and the browser lives
//! where nobody can put anything. On a developer's computer the address has to do.

use std::collections::BTreeSet;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::net::TcpStream;

use crate::core::Core;
use crate::privacy::is_this_car;
use crate::procs;

/// Below the store: further browsers, one path per line. `evuios.sh browser` writes it for a car that
/// keeps its own somewhere else.
pub const FILE: &str = "browsers";

#[derive(Default)]
pub struct Browser {
    /// Which process it was the last time. The browser makes all its connections from the same one.
    last: Mutex<Option<i32>>,
    /// Going through every process takes a while. Nobody can have that done twice at a time.
    search: tokio::sync::Mutex<()>,
}

/// The other end and ours.
fn ends(s: &TcpStream) -> Option<[SocketAddr; 2]> {
    let plain = |a: SocketAddr| SocketAddr::new(a.ip().to_canonical(), a.port());
    Some([plain(s.peer_addr().ok()?), plain(s.local_addr().ok()?)])
}

/// The network in which a connection is, the way `/proc/<pid>/ns/net` calls it, if it is not ours: see
/// [`crate::browser_nets`].
#[cfg(target_os = "linux")]
fn network(s: &TcpStream) -> Option<PathBuf> {
    use std::os::fd::{AsRawFd, FromRawFd};
    /// `SIOCGSKNS`
    const NETWORK_OF: u32 = 0x894C;
    // SAFETY: a plain C call. What it answers is a new file, and nobody else's.
    let file = unsafe {
        let fd = libc::ioctl(s.as_raw_fd(), NETWORK_OF as _);
        (fd >= 0).then(|| fs::File::from_raw_fd(fd))
    }?;
    let there = PathBuf::from(format!("net:[{}]", file.metadata().ok()?.ino()));
    (fs::read_link("/proc/self/ns/net").ok()? != there).then_some(there)
}

#[cfg(not(target_os = "linux"))]
fn network(_: &TcpStream) -> Option<PathBuf> {
    None
}

/// Whether the browser on the car's screen is at the other end. Nobody can tell about somebody who has
/// already hung up. That page is gone, or it asks again.
pub async fn is_there(core: &Arc<Core>, s: &TcpStream) -> bool {
    let Some([theirs, ours]) = ends(s).filter(|[t, _]| is_this_car(t.ip())) else { return false };
    if core.cfg.dev || !cfg!(target_os = "linux") {
        return theirs.ip().is_loopback();
    }
    let (core, net) = (core.clone(), network(s));
    let find = move || {
        let last = *core.browser.last.lock().unwrap();
        socket(net.as_deref(), last, theirs, ours).is_some_and(|x| look(&core, &x))
    };
    tokio::task::spawn_blocking(find).await.unwrap_or(false)
}

/// What is there instead, for the owner to read.
pub async fn program(core: &Arc<Core>, s: &TcpStream) -> Option<PathBuf> {
    let ([theirs, ours], net) = (ends(s)?, network(s));
    let _one = core.browser.search.lock().await;
    let find = move || {
        let socket = socket(net.as_deref(), None, theirs, ours)?;
        let pid = procs::numbers().find(|p| holds(*p, &socket))?;
        fs::read_link(format!("/proc/{pid}/exe")).ok()
    };
    tokio::task::spawn_blocking(find).await.ok().flatten()
}

fn look(core: &Core, socket: &str) -> bool {
    let more = further(core);
    let has_it = |p: &i32| is_browser(*p, &more) && holds(*p, socket);
    let last = *core.browser.last.lock().unwrap();
    let Some(pid) = last.filter(has_it).or_else(|| procs::numbers().find(has_it)) else { return false };
    *core.browser.last.lock().unwrap() = Some(pid);
    // An app's program can start the browser too. Then it is not the owner who looks at the page.
    let apps: Vec<i32> = core.native.processes().into_iter().map(|(_, p)| p).collect();
    !std::iter::successors(Some(pid), |p| procs::parent(*p)).take(100).any(|p| apps.contains(&p))
}

fn further(core: &Core) -> Vec<PathBuf> {
    let listed = fs::read_to_string(core.cfg.store_root.join(FILE)).unwrap_or_default();
    let ours = std::env::var_os("EVUIOS_CHROMIUM").map(PathBuf::from);
    listed.lines().map(str::trim).filter(|l| l.starts_with('/')).map(PathBuf::from).chain(ours).filter_map(|p| fs::canonicalize(p).ok()).collect()
}

/// `/usr` is read-only on the car. What has this name in there is its browser, or a part of it.
fn built_in(p: &Path) -> bool {
    p.starts_with("/usr") && p.iter().any(|n| n.to_string_lossy().contains("chrom"))
}

fn is_browser(pid: i32, more: &[PathBuf]) -> bool {
    let link = PathBuf::from(format!("/proc/{pid}/exe"));
    let Ok(path) = fs::read_link(&link) else { return false };
    if !built_in(&path) && !more.contains(&path) {
        return false;
    }
    // A program with file systems of its own can have any path. It has to be the same file for us.
    let file = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    file(&link).is_some_and(|f| Some(f) == file(&path))
}

fn holds(pid: i32, socket: &str) -> bool {
    fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten().any(|e| fs::read_link(e.path()).is_ok_and(|l| l.as_os_str() == socket))
}

/// The other end of a connection, the way `/proc/<pid>/fd` calls it. `net`: where it is, if not in our
/// network. `last`: who may well be there.
fn socket(net: Option<&Path>, last: Option<i32>, theirs: SocketAddr, ours: SocketAddr) -> Option<String> {
    let find = |of: &str| {
        [("tcp", false), ("tcp6", true)].into_iter().find_map(|(table, six)| {
            let all = fs::read_to_string(format!("/proc/{of}/net/{table}")).ok()?;
            Some(format!("socket:[{}]", number(&all, &written(theirs, six)?, &written(ours, six)?)?))
        })
    };
    let network_of = |n: &i32| fs::read_link(format!("/proc/{n}/ns/net")).ok();
    if let Some(net) = net {
        // Everybody who is in it has the same table, unless they are just leaving.
        let inside = last.into_iter().chain(procs::numbers()).filter(|n| network_of(n).as_deref() == Some(net));
        return inside.take(3).find_map(|n| find(&n.to_string()));
    }
    find("self").or_else(|| {
        // Not from this very computer, but from a part of the car that has a network of its own.
        let mut seen = BTreeSet::new();
        let mut others = procs::numbers().filter(|_| !theirs.ip().is_loopback()).filter(|n| network_of(n).is_some_and(|ns| seen.insert(ns)));
        others.find_map(|n| find(&n.to_string()))
    })
}

/// An address the way the kernel prints it: words in the byte order of this computer, then the port.
fn written(a: SocketAddr, six: bool) -> Option<String> {
    let bytes = match (a.ip(), six) {
        (IpAddr::V4(v), false) => v.octets().to_vec(),
        (IpAddr::V4(v), true) => v.to_ipv6_mapped().octets().to_vec(),
        (IpAddr::V6(v), true) => v.octets().to_vec(),
        (IpAddr::V6(_), false) => return None,
    };
    let words: String = bytes.chunks(4).map(|w| format!("{:08X}", u32::from_ne_bytes([w[0], w[1], w[2], w[3]]))).collect();
    Some(format!("{words}:{:04X}", a.port()))
}

/// `  12: 0100007F:D3A2 0100007F:C1C0 01 00000000:00000000 00:00000000 00000000  1000        0 4711 …`
fn number(table: &str, theirs: &str, ours: &str) -> Option<u64> {
    table.lines().find_map(|l| {
        let mut c = l.split_ascii_whitespace().skip(1);
        let it = c.next()? == theirs && c.next()? == ours;
        // Nobody holds a connection any more that has the number 0.
        it.then(|| c.nth(6)?.parse().ok()).flatten().filter(|n| *n != 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_other_end_is_found_in_the_kernels_table() {
        let a = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert_eq!(written(a("127.0.0.1:54178"), false).as_deref(), Some("0100007F:D3A2"));
        assert_eq!(written(a("127.0.0.1:54178"), true).as_deref(), Some("0000000000000000FFFF00000100007F:D3A2"));
        assert_eq!(written(a("[::1]:80"), true).as_deref(), Some("00000000000000000000000001000000:0050"));
        assert_eq!(written(a("[::1]:80"), false), None);
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 0100007F:C1C0 0100007F:D3A2 01 00000000:00000000 00:00000000 00000000     0        0 11 1 0\n\
             1: 0100007F:D3A2 0100007F:C1C0 01 00000000:00000000 00:00000000 00000000  1000        0 4711 1 0\n\
             2: 0100007F:D3A3 0100007F:C1C0 06 00000000:00000000 03:00001770 00000000     0        0 0 3 0\n";
        assert_eq!(number(table, "0100007F:D3A2", "0100007F:C1C0"), Some(4711));
        assert_eq!(number(table, "0100007F:D3A3", "0100007F:C1C0"), None, "closed meanwhile");
        assert_eq!(number(table, "0100007F:D3A4", "0100007F:C1C0"), None);
    }

    #[test]
    fn only_what_is_part_of_the_car_counts_without_being_listed() {
        for yes in ["/usr/lib/tesla-chromium/tesla-chromium", "/usr/lib/tesla-chromium/chrome", "/usr/bin/chromium", "/usr/tesla/UI/bin/tesla-chromium"] {
            assert!(built_in(Path::new(yes)), "{yes}");
        }
        for no in ["/run/chromium/chrome", "/opt/games/usr/tesla-chromium", "/usr/sbin/sshd", "/usrchrome/chrome", "/usr/bin/python3"] {
            assert!(!built_in(Path::new(no)), "{no}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_says_who_is_at_the_other_end() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, theirs) = l.accept().unwrap();
        let socket = socket(None, None, theirs, s.local_addr().unwrap()).unwrap();
        let me = std::process::id() as i32;
        assert!(holds(me, &socket));
        let own = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(is_browser(me, &[own]) && !is_browser(me, &["/usr/bin/other".into()]));
        drop(c);
        assert!(!holds(me, &socket));
    }
}
