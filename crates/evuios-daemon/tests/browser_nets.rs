//! A page from an icon of the car is in another network than EvuiOS. Only root on Linux can make one.
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::Duration;

use common::{World, car};

/// A new network that has this name. It lasts as long as the program in it.
struct Network {
    name: PathBuf,
    itself: PathBuf,
    program: Child,
}

impl Network {
    fn new(at: &Path) -> Self {
        let mut c = Command::new("sleep");
        c.arg("600");
        // SAFETY: only plain C calls between fork and exec.
        unsafe {
            c.pre_exec(|| {
                let check = |r: libc::c_int| if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(r) };
                check(libc::unshare(libc::CLONE_NEWNET))?;
                let mut card: libc::ifreq = std::mem::zeroed();
                (card.ifr_name[0], card.ifr_name[1]) = (b'l' as _, b'o' as _);
                card.ifr_ifru.ifru_flags = libc::IFF_UP as _;
                let s = check(libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0))?;
                check(libc::ioctl(s, libc::SIOCSIFFLAGS as _, &raw const card)).map(drop)
            });
        }
        let program = c.spawn().unwrap();
        let itself = PathBuf::from(format!("/proc/{}/ns/net", program.id()));
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, "").unwrap();
        car::mount(itself.to_str().unwrap(), at, "", libc::MS_BIND).unwrap();
        Self { name: at.to_owned(), itself, program }
    }

    /// What a program in there gets from the address of EvuiOS. Empty: nobody answers.
    fn look(&self, port: u16) -> String {
        let network = fs::File::open(&self.itself).unwrap();
        let ask = "exec 3<>/dev/tcp/127.0.0.1/$0 && printf 'GET / HTTP/1.1\\r\\nHost: 127.0.0.1:%s\\r\\nAccept: text/html\\r\\n\\r\\n' $0 >&3 && cat <&3";
        let mut c = Command::new("bash");
        c.args(["-c", ask, &port.to_string()]);
        // SAFETY: a plain C call between fork and exec.
        unsafe {
            c.pre_exec(move || match libc::setns(network.as_raw_fd(), libc::CLONE_NEWNET) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            });
        }
        String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned()
    }

    async fn until(&self, port: u16, is_open: bool) -> String {
        for _ in 0..50 {
            let page = self.look(port);
            if page.is_empty() != is_open {
                return page;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{} should be {}", self.name.display(), if is_open { "open" } else { "closed" });
    }

    /// The name is gone. Somebody may still be in there.
    fn forget(&self) {
        let at = std::ffi::CString::new(self.name.to_str().unwrap()).unwrap();
        // SAFETY: a plain C call on a valid string.
        assert_eq!(unsafe { libc::umount2(at.as_ptr(), libc::MNT_DETACH) }, 0);
        fs::remove_file(&self.name).unwrap();
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_from_an_icon_finds_evuios_in_its_own_network() {
    let Some(car) = car::Car::new("nets", &[]) else { return };
    let car = Arc::new(car);
    let names = car.at("var/run/netns");
    let first = Network::new(&names.join("chromium"));
    let other = Network::new(&names.join("telephone"));
    let w = World::in_car("nets", &car).await;
    let bash = fs::canonicalize("/bin/bash").unwrap();

    // Whoever is there has to be the browser, as everywhere else.
    let page = first.until(w.port, true).await;
    assert!(page.contains(bash.to_str().unwrap()) && !page.contains("\"owner\":"), "{page}");
    fs::write(w.root.join(evuios_daemon::browser::FILE), bash.to_str().unwrap()).unwrap();
    let page = first.look(w.port);
    assert!(page.starts_with("HTTP/1.1 200 ") && page.contains("\"owner\":"), "{page}");
    assert_eq!(first.look(w.remote), "", "only what the screen needs");
    assert_eq!(other.look(w.port), "", "that is not where the browser is");

    // One more, and another one with the old name, as when the car sets it up again.
    let more = Network::new(&names.join("chromium-nointernet"));
    assert!(more.until(w.port, true).await.contains("\"owner\":"));
    first.forget();
    let again = Network::new(&names.join("chromium"));
    assert!(again.until(w.port, true).await.contains("\"owner\":"));
    // Nothing of ours stays behind.
    first.until(w.port, false).await;
}
