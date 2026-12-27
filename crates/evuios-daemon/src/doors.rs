//! How many may be connected at a time, and how much they may make the car remember. The car's own
//! screen is never turned away, however many knock.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// A remote page with an app that has all the connections it may keep, see [`crate::live`], stays below.
const PER_ADDRESS: usize = 320;
/// Everybody who comes through a tunnel has the address of the car.
const THROUGH_TUNNELS: usize = 640;
const ALTOGETHER: usize = 960;
/// For everything large that is being received at the same time.
const ROOM_KB: usize = 96 * 1024;

pub struct Doors {
    taken: Mutex<BTreeMap<IpAddr, usize>>,
    room: Arc<Semaphore>,
}

impl Default for Doors {
    fn default() -> Self {
        Self { taken: Mutex::default(), room: Arc::new(Semaphore::new(ROOM_KB)) }
    }
}

pub struct Seat<'a>(Option<(&'a Doors, IpAddr)>);

impl Doors {
    /// `None` when it is too crowded. No address: the car's own screen.
    pub fn enter(&self, from: Option<IpAddr>) -> Option<Seat<'_>> {
        let Some(ip) = from else { return Some(Seat(None)) };
        let mut g = self.taken.lock().unwrap();
        let most = if ip.is_loopback() { THROUGH_TUNNELS } else { PER_ADDRESS };
        if g.values().sum::<usize>() >= ALTOGETHER || g.get(&ip).is_some_and(|n| *n >= most) {
            return None;
        }
        *g.entry(ip).or_default() += 1;
        Some(Seat(Some((self, ip))))
    }

    /// Waits until others are done.
    pub async fn room(&self, bytes: usize) -> Option<OwnedSemaphorePermit> {
        let kb = u32::try_from(bytes.div_ceil(1024).min(ROOM_KB)).ok()?;
        self.room.clone().acquire_many_owned(kb).await.ok()
    }
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        let Some((doors, ip)) = self.0 else { return };
        let mut g = doors.taken.lock().unwrap();
        if let Some(n) = g.get_mut(&ip) {
            *n -= 1;
            if *n == 0 {
                g.remove(&ip);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crowd_outside_does_not_lock_out_the_car() {
        let d = Doors::default();
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        let mut seats: Vec<_> = (0..THROUGH_TUNNELS).map(|_| d.enter(ip("127.0.0.1")).unwrap()).collect();
        assert!(d.enter(ip("127.0.0.1")).is_none());
        seats.extend((0..PER_ADDRESS - 1).map(|_| d.enter(ip("192.168.22.7")).unwrap()));
        assert!(d.enter(ip("100.100.1.1")).is_some(), "someone else still gets in");
        seats.push(d.enter(ip("192.168.22.7")).unwrap());
        assert!(d.enter(ip("192.168.22.7")).is_none() && d.enter(ip("100.100.1.1")).is_none());
        assert!(d.enter(None).is_some());
        seats.clear();
        assert!(d.taken.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn large_content_waits_for_its_turn() {
        let d = Doors::default();
        let all = d.room(crate::http::MAX_BODY * 2).await.unwrap();
        let more = d.room(crate::http::MAX_BODY);
        tokio::pin!(more);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut more).await.is_err());
        drop(all);
        assert!(more.await.is_some());
    }
}
