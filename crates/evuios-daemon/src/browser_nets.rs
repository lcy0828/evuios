//! The car keeps its browser in networks of its own, and a page from an icon is opened in one of them.
//! What it calls 127.0.0.1 is that network and not this computer, so EvuiOS answers there as well.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{fs, io, net};

use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::core::Core;
use crate::gateway::Door;

/// Where the car keeps their names, one file for each. `/var/run` is not `/run` there.
const PLACE: &str = "var/run/netns";
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The number of each, as in `/proc/<pid>/ns/net`, and a file that leads there.
fn networks(place: &Path) -> BTreeMap<u64, PathBuf> {
    let Ok(ours) = fs::metadata("/proc/self/ns/net") else { return BTreeMap::new() };
    let named = fs::read_dir(place).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().contains("chrom"));
    named
        .filter_map(|e| {
            // A name that leads nowhere is an ordinary file.
            let m = fs::metadata(e.path()).ok().filter(|m| m.dev() == ours.dev() && m.ino() != ours.ino())?;
            Some((m.ino(), e.path()))
        })
        .collect()
}

/// A socket stays in the network in which it was made. Only a thread goes there, and ends right after.
#[cfg(target_os = "linux")]
fn listen(network: &Path, port: u16) -> io::Result<net::TcpListener> {
    let file = fs::File::open(network)?;
    let there = move || {
        // SAFETY: a plain C call, and the file is open. It is about this thread only.
        match unsafe { libc::setns(std::os::fd::AsRawFd::as_raw_fd(&file), libc::CLONE_NEWNET) } {
            0 => net::TcpListener::bind((net::Ipv4Addr::LOCALHOST, port)),
            _ => Err(io::Error::last_os_error()),
        }
    };
    std::thread::Builder::new().spawn(there)?.join().unwrap_or_else(|_| Err(io::Error::other("内部错误")))
}

#[cfg(not(target_os = "linux"))]
fn listen(_: &Path, _: u16) -> io::Result<net::TcpListener> {
    Err(io::ErrorKind::Unsupported.into())
}

pub async fn run(core: Arc<Core>) {
    let place = core.cfg.system_root.join(PLACE);
    // `None`: it did not work, and that has been said.
    let mut doors: BTreeMap<u64, Option<JoinHandle<()>>> = BTreeMap::new();
    loop {
        let there = networks(&place);
        doors.retain(|n, door| {
            let stays = there.contains_key(n);
            // As long as something of ours is in it, a network that the car has given up lives on.
            if let Some(d) = door.as_ref().filter(|_| !stays) {
                d.abort();
            }
            stays
        });
        for (n, at) in there {
            if doors.get(&n).is_some_and(Option::is_some) {
                continue;
            }
            let open = listen(&at, core.port()).and_then(|l| l.set_nonblocking(true).and_then(|()| TcpListener::from_std(l)));
            let door = match open {
                Ok(l) => {
                    tracing::info!(network = %at.display(), "the car's browser finds EvuiOS here too");
                    Some(tokio::spawn(crate::receive(core.clone(), l, Door::Screen)))
                }
                Err(e) => {
                    if !doors.contains_key(&n) {
                        tracing::warn!(%e, network = %at.display(), "the car's browser does not find EvuiOS from here");
                    }
                    None
                }
            };
            doors.insert(n, door);
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}
