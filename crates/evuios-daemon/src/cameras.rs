//! Real-Time 6-Camera Tesla INFOZ (`eth0` `224.0.0.155`) RTP H.264 Live Engine.
//!
//! Subscribes on-demand with `SO_REUSEADDR` + `SO_REUSEPORT` (read-only multicast share, zero
//! interference with `dashcam-*` or `QtCar` `videod` backup camera) to the Autopilot APE H.264
//! RTP streams defined in `/etc/dashcam/dashcam.conf`:
//! - `front`          (`9898`, 前视主摄)
//! - `back`           (`9900`, 后视)
//! - `left_repeater`  (`9897`, 左翼子板)
//! - `right_repeater` (`9896`, 右翼子板)
//! - `left_pillar`    (`9893`, 左 B 柱盲区)
//! - `right_pillar`   (`9892`, 右 B 柱盲区)
//!
//! On HW3 a single selectable channel supplies either a full-resolution pillar
//! or a grid. Only the two external crops of the latter may leave `pair`.
//!
//! Depacketizes RFC 6184 RTP H.264 (`Single NAL`, `STAP-A`, `FU-A`) directly in Rust into
//! self-contained Annex-B access units for `<100ms` hardware WebCodecs `VideoDecoder` playback,
//! automatically closes sockets after 8s of zero viewers (0% idle CPU).

use std::collections::{BTreeMap, VecDeque};
use std::ffi::CStr;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::FromRawFd;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use evuios_api::{ApiError, ErrorCode};
use evuios_vehicle::picked::{self, PickedCamera, Pillar, Refusal};
use serde::Serialize;
use tokio::net::UdpSocket;
use tokio::sync::broadcast;

mod pair;

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    Four,
    Six,
    Pillars,
}

const DEFAULT_MCAST_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 155);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct CameraFeedSpec {
    pub slot: &'static str,
    pub label_zh: &'static str,
    pub udp_port: u16,
}

pub const SIX_CAMERA_SPECS: [CameraFeedSpec; 6] = [
    CameraFeedSpec {
        slot: "front",
        label_zh: "前视主摄",
        udp_port: 9898,
    },
    CameraFeedSpec {
        slot: "back",
        label_zh: "后视",
        udp_port: 9900,
    },
    CameraFeedSpec {
        slot: "left_repeater",
        label_zh: "左翼子板",
        udp_port: 9897,
    },
    CameraFeedSpec {
        slot: "right_repeater",
        label_zh: "右翼子板",
        udp_port: 9896,
    },
    CameraFeedSpec {
        slot: "left_pillar",
        label_zh: "左 B 柱",
        udp_port: 9893,
    },
    CameraFeedSpec {
        slot: "right_pillar",
        label_zh: "右 B 柱",
        udp_port: 9892,
    },
];

pub fn lookup_camera_spec(slot: &str) -> Option<CameraFeedSpec> {
    SIX_CAMERA_SPECS.into_iter().find(|c| c.slot == slot)
}

#[derive(Clone, Debug)]
pub struct LiveH264Frame {
    pub is_keyframe: bool,
    pub timestamp_ms: u32,
    pub codec_str: String,
    pub annexb: Arc<Vec<u8>>,
}

/// Encodes a live H.264 Annex-B frame into our compact streaming wire envelope:
/// `[u32 big-endian len][u8 flags (1 = keyframe)][u32 big-endian ts_ms][Annex-B bytes]`
pub fn encode_wire_frame(frame: &LiveH264Frame) -> Vec<u8> {
    let len = frame.annexb.len() as u32;
    let mut out = Vec::with_capacity(9 + frame.annexb.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.push(if frame.is_keyframe { 1 } else { 0 });
    out.extend_from_slice(&frame.timestamp_ms.to_be_bytes());
    out.extend_from_slice(&frame.annexb);
    out
}

/// 16-byte stream handshake header: `b"EVH2"` + `[u8 codec_len]` + `11-byte padded codec string`
pub fn encode_stream_handshake(codec: &str) -> [u8; 16] {
    let mut hdr = [0u8; 16];
    hdr[0..4].copy_from_slice(b"EVH2");
    let b = codec.as_bytes();
    let n = b.len().min(11);
    hdr[4] = n as u8;
    hdr[5..5 + n].copy_from_slice(&b[..n]);
    hdr
}

/// Pure-Rust RFC 6184 RTP H.264 Depacketizer (`Single NAL`, `STAP-A`, `FU-A`).
pub struct RtpH264Assembler {
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    codec_str: String,
    last_seq: Option<u16>,
    current_rtp_ts: Option<u32>,
    fua_buf: Vec<u8>,
    fua_active: bool,
    au_nals: Vec<(u8, Vec<u8>)>,
    first_rtp_ts: Option<u32>,
}

impl Default for RtpH264Assembler {
    fn default() -> Self {
        Self {
            sps: None,
            pps: None,
            codec_str: "avc1.4d401f".into(),
            last_seq: None,
            current_rtp_ts: None,
            fua_buf: Vec::with_capacity(64 * 1024),
            fua_active: false,
            au_nals: Vec::new(),
            first_rtp_ts: None,
        }
    }
}

impl RtpH264Assembler {
    pub fn codec_string(&self) -> &str {
        &self.codec_str
    }

    /// Feeds one raw UDP RTP packet and returns 0..=2 completed `LiveH264Frame`s.
    pub fn push_rtp_packet(&mut self, pkt: &[u8]) -> Vec<LiveH264Frame> {
        let mut emitted = Vec::new();
        if pkt.len() < 12 || (pkt[0] >> 6) != 2 {
            return emitted;
        }
        let has_padding = (pkt[0] & 0x20) != 0;
        let has_ext = (pkt[0] & 0x10) != 0;
        let csrc_count = (pkt[0] & 0x0F) as usize;
        let marker = (pkt[1] & 0x80) != 0;
        let seq = u16::from_be_bytes([pkt[2], pkt[3]]);
        let rtp_ts = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);

        let mut offset = 12 + csrc_count * 4;
        if pkt.len() <= offset {
            return emitted;
        }
        if has_ext {
            if pkt.len() < offset + 4 {
                return emitted;
            }
            let ext_words = u16::from_be_bytes([pkt[offset + 2], pkt[offset + 3]]) as usize;
            offset += 4 + ext_words * 4;
        }
        let mut end = pkt.len();
        if has_padding {
            let pad_len = pkt[pkt.len() - 1] as usize;
            if pad_len == 0 || pad_len >= end.saturating_sub(offset) {
                return emitted;
            }
            end -= pad_len;
        }
        if offset >= end {
            return emitted;
        }

        // Detect sequence gap to discard torn FU-A fragments cleanly
        if let Some(prev_seq) = self.last_seq
            && seq != prev_seq.wrapping_add(1)
        {
            self.fua_buf.clear();
            self.fua_active = false;
        }
        self.last_seq = Some(seq);

        // Flush previous timestamp's access unit if RTP timestamp advanced without marker bit
        if let Some(cur_ts) = self.current_rtp_ts
            && cur_ts != rtp_ts
            && !self.au_nals.is_empty()
            && let Some(frame) = self.flush_access_unit(cur_ts)
        {
            emitted.push(frame);
        }
        self.current_rtp_ts = Some(rtp_ts);

        let payload = &pkt[offset..end];
        let nal_type = payload[0] & 0x1F;

        match nal_type {
            1..=23 => {
                self.fua_active = false;
                self.fua_buf.clear();
                self.ingest_complete_nal(payload);
            }
            24 => {
                // STAP-A: multiple [u16 len][NAL] units
                self.fua_active = false;
                self.fua_buf.clear();
                let mut p = 1usize;
                while p + 2 <= payload.len() {
                    let nlen = u16::from_be_bytes([payload[p], payload[p + 1]]) as usize;
                    p += 2;
                    if nlen > 0 && p + nlen <= payload.len() {
                        self.ingest_complete_nal(&payload[p..p + nlen]);
                    }
                    p += nlen;
                }
            }
            28 if payload.len() >= 2 => {
                // FU-A fragmented NAL
                let fu_ind = payload[0];
                let fu_hdr = payload[1];
                let is_start = (fu_hdr & 0x80) != 0;
                let is_end = (fu_hdr & 0x40) != 0;
                let orig_nal_hdr = (fu_ind & 0xE0) | (fu_hdr & 0x1F);

                if is_start {
                    self.fua_buf.clear();
                    self.fua_buf.push(orig_nal_hdr);
                    self.fua_buf.extend_from_slice(&payload[2..]);
                    self.fua_active = true;
                } else if self.fua_active {
                    self.fua_buf.extend_from_slice(&payload[2..]);
                    if is_end {
                        let complete = std::mem::take(&mut self.fua_buf);
                        self.fua_active = false;
                        self.ingest_complete_nal(&complete);
                    }
                }
            }
            _ => {}
        }

        if marker
            && !self.fua_active
            && !self.au_nals.is_empty()
            && let Some(frame) = self.flush_access_unit(rtp_ts)
        {
            emitted.push(frame);
        }

        emitted
    }

    fn ingest_complete_nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        let nt = nal[0] & 0x1F;
        match nt {
            7 => {
                if nal.len() >= 4 {
                    self.codec_str = format!("avc1.{:02x}{:02x}{:02x}", nal[1], nal[2], nal[3]);
                }
                self.sps = Some(nal.to_vec());
            }
            8 => {
                self.pps = Some(nal.to_vec());
            }
            _ => {
                if self.au_nals.len() < 32 {
                    self.au_nals.push((nt, nal.to_vec()));
                }
            }
        }
    }

    fn flush_access_unit(&mut self, rtp_ts: u32) -> Option<LiveH264Frame> {
        if self.au_nals.is_empty() {
            return None;
        }
        let base_ts = *self.first_rtp_ts.get_or_insert(rtp_ts);
        let ts_ms = ((rtp_ts.wrapping_sub(base_ts) as u64) * 1000 / 90_000) as u32;

        let has_idr = self.au_nals.iter().any(|(nt, _)| *nt == 5);
        let has_vcl = self.au_nals.iter().any(|(nt, _)| matches!(*nt, 1 | 5));
        if !has_vcl {
            self.au_nals.clear();
            return None;
        }

        let mut annexb = Vec::with_capacity(32 * 1024);
        if has_idr {
            if let Some(sps) = &self.sps {
                annexb.extend_from_slice(&[0, 0, 0, 1]);
                annexb.extend_from_slice(sps);
            }
            if let Some(pps) = &self.pps {
                annexb.extend_from_slice(&[0, 0, 0, 1]);
                annexb.extend_from_slice(pps);
            }
        }
        for (_, nal) in self.au_nals.drain(..) {
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(&nal);
        }

        Some(LiveH264Frame {
            is_keyframe: has_idr,
            timestamp_ms: ts_ms,
            codec_str: self.codec_str.clone(),
            annexb: Arc::new(annexb),
        })
    }
}

struct CameraChannelState {
    tx: broadcast::Sender<LiveH264Frame>,
    latest_idr: Arc<Mutex<Option<LiveH264Frame>>>,
}

/// How long a picture that nobody looks at any more is kept coming, in case they come back.
const LINGER: Duration = Duration::from_secs(8);
/// Shorter for the one that has to be asked for: the car or the other side may want it.
const LINGER_PICKED: Duration = Duration::from_secs(2);
/// How often the car is asked what comes from that port, and how late its pictures are because of that.
const LOOK: Duration = Duration::from_millis(200);
const HOLD: Duration = Duration::from_millis(300);
/// Without an answer for this long nothing is shown any more.
const SILENT: Duration = Duration::from_secs(5);
/// A car that does not say what it shows is believed after this long.
const SWITCHING: Duration = Duration::from_secs(2);

pub type Subscription = (broadcast::Receiver<LiveH264Frame>, Option<LiveH264Frame>);

#[derive(Clone)]
pub struct LiveCameraHub {
    channels: Arc<Mutex<BTreeMap<&'static str, CameraChannelState>>>,
    picked: Arc<PickedCamera>,
    /// One after the other, or two would each take it from the other.
    turn: Arc<tokio::sync::Mutex<()>>,
}

// Virtual, deliberately absent from lookup_camera_spec and the simulator's UDP feeds.
const PAIR: CameraFeedSpec = CameraFeedSpec { slot: "pillar_pair", label_zh: "双 B 柱", udp_port: 0 };
const SELECTABLE: [(&str, Pillar); 3] = [("left_pillar", Pillar::Left), ("right_pillar", Pillar::Right), (PAIR.slot, Pillar::Pair)];

fn pillar(slot: &str) -> Option<Pillar> {
    SELECTABLE.into_iter().find(|(name, _)| *name == slot).map(|(_, p)| p)
}

fn why_not(r: Refusal) -> ApiError {
    match r {
        Refusal::Away => ErrorCode::VehicleOffline.into(),
        Refusal::Taken => ApiError::new(ErrorCode::VehicleRejected, "原车正在用这一路摄像头，用完后会自动恢复"),
        Refusal::Ignored => ApiError::new(ErrorCode::VehicleRejected, "原车没有切换到这一路画面，正在重试"),
    }
}

impl LiveCameraHub {
    pub fn new(root: &Path, run_root: &Path) -> Self {
        Self { channels: Arc::default(), picked: Arc::new(PickedCamera::new(root, run_root)), turn: Arc::default() }
    }

    fn join(&self, slot: &str) -> Option<Subscription> {
        let map = self.channels.lock().unwrap();
        let c = map.get(slot)?;
        Some((c.tx.subscribe(), c.latest_idr.lock().unwrap().clone()))
    }

    fn is_watched(&self, slot: &str) -> bool {
        self.channels.lock().unwrap().get(slot).is_some_and(|c| c.tx.receiver_count() > 0)
    }

    /// Wire slots 0..5 are the ordinary cameras. 6 is one already-cropped pair.
    pub fn grid(&self, layout: Layout) -> Vec<(u8, CameraFeedSpec)> {
        let mut feeds = Vec::new();
        if !matches!(layout, Layout::Pillars) {
            feeds.extend((0..4).map(|i| (i as u8, SIX_CAMERA_SPECS[i])));
        }
        if !matches!(layout, Layout::Four) {
            if self.picked.is_needed() {
                if self.picked.has_grid() && pair::available() {
                    feeds.push((6, PAIR));
                } else {
                    // Unknown layout. Preserve the original single-side preview.
                    feeds.push((4, SIX_CAMERA_SPECS[4]));
                }
            } else {
                feeds.extend((4..6).map(|i| (i as u8, SIX_CAMERA_SPECS[i])));
            }
        }
        feeds
    }

    pub async fn subscribe_camera(&self, spec: CameraFeedSpec) -> Result<Subscription, ApiError> {
        let pair = spec.slot == PAIR.slot;
        if spec.udp_port == picked::PORT || pair && !(self.picked.has_grid() && pair::available()) {
            return Err(ApiError::new(ErrorCode::NotSupported, "当前固件不支持双 B 柱预览，请单独选择左侧或右侧"));
        }
        let Some(p) = pillar(spec.slot).filter(|_| pair || self.picked.is_needed()) else {
            return Ok(self.join(spec.slot).unwrap_or_else(|| self.open(spec, None)));
        };
        let _turn = self.turn.lock().await;
        if let Some(s) = self.join(spec.slot) {
            return Ok(s);
        }
        let others = || SELECTABLE.into_iter().filter(|(_, v)| *v != p).map(|(name, _)| name);
        // Who goes from one side to the other has just let go of the first.
        let until = Instant::now() + Duration::from_secs(1);
        while others().any(|other| self.is_watched(other)) {
            if Instant::now() > until {
                return Err(ApiError::new(ErrorCode::VehicleRejected, "另一个页面正在看 B 柱，请先关闭那个页面"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for other in others() {
            self.channels.lock().unwrap().remove(other);
        }
        if let Err(r) = self.picked.take(p).await {
            self.give_back_later(p);
            return Err(why_not(r));
        }
        Ok(self.open(spec, Some(p)))
    }

    fn open(&self, spec: CameraFeedSpec, p: Option<Pillar>) -> Subscription {
        let (tx, rx) = broadcast::channel::<LiveH264Frame>(48);
        let latest_idr = Arc::new(Mutex::new(None));
        self.channels.lock().unwrap().insert(spec.slot, CameraChannelState { tx: tx.clone(), latest_idr: latest_idr.clone() });
        let hub = self.clone();
        tokio::spawn(async move {
            match p {
                None => run_on_demand_camera_reader(spec, tx, latest_idr.clone()).await,
                Some(Pillar::Pair) => tokio::select! {
                    _ = pair::run(&hub.picked, &tx) => {}
                    () = hub.is_replaced(spec.slot, &latest_idr) => {}
                },
                // Somebody may go over to the other side.
                Some(p) => tokio::select! {
                    () = read_picked_camera(p, &hub.picked, tx, latest_idr.clone()) => {}
                    () = hub.is_replaced(spec.slot, &latest_idr) => {}
                },
            }
            {
                let mut map = hub.channels.lock().unwrap();
                if map.get(spec.slot).is_some_and(|c| Arc::ptr_eq(&c.latest_idr, &latest_idr)) {
                    map.remove(spec.slot);
                }
            }
            if let Some(p) = p {
                hub.give_back_later(p);
            }
        });
        (rx, None)
    }

    async fn is_replaced(&self, slot: &str, mine: &Arc<Mutex<Option<LiveH264Frame>>>) {
        while self.channels.lock().unwrap().get(slot).is_some_and(|c| Arc::ptr_eq(&c.latest_idr, mine)) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn give_back_later(&self, p: Pillar) {
        let hub = self.clone();
        tokio::spawn(async move { hub.settle(Some(p)).await });
    }

    /// `None`: what a crash has left behind, whichever it is.
    async fn settle(&self, p: Option<Pillar>) {
        loop {
            {
                let _turn = self.turn.lock().await;
                // Somebody looks again: whoever reads for them gives it back.
                let looks_again = match p {
                    Some(p) => self.is_open(p),
                    None => SELECTABLE.iter().any(|(_, p)| self.is_open(*p)),
                };
                if looks_again || self.picked.give_back(p).await {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    fn is_open(&self, p: Pillar) -> bool {
        self.channels.lock().unwrap().keys().any(|name| pillar(name) == Some(p))
    }

    pub async fn clean_up_after_a_crash(self) {
        self.settle(None).await;
    }

    /// Before the program ends.
    pub async fn give_back(&self) {
        self.picked.end().await;
    }
}

/// Whether nobody has looked for `linger`.
fn is_forgotten(tx: &broadcast::Sender<LiveH264Frame>, since: &mut Option<Instant>, linger: Duration) -> bool {
    if tx.receiver_count() > 0 {
        *since = None;
        return false;
    }
    since.get_or_insert_with(Instant::now).elapsed() >= linger
}

fn hand_out(frame: LiveH264Frame, tx: &broadcast::Sender<LiveH264Frame>, latest_idr: &Mutex<Option<LiveH264Frame>>) {
    if frame.is_keyframe {
        *latest_idr.lock().unwrap() = Some(frame.clone());
    }
    let _ = tx.send(frame);
}

async fn run_on_demand_camera_reader(
    spec: CameraFeedSpec,
    tx: broadcast::Sender<LiveH264Frame>,
    latest_idr: Arc<Mutex<Option<LiveH264Frame>>>,
) {
    let Ok(sock) = bind_shared_camera_udp(spec.udp_port) else {
        return;
    };
    let mut assembler = RtpH264Assembler::default();
    let mut buf = vec![0u8; 65536];
    let mut alone_since = None;
    while !is_forgotten(&tx, &mut alone_since, LINGER) {
        match tokio::time::timeout(Duration::from_secs(1), sock.recv(&mut buf)).await {
            Ok(Ok(n)) if n >= 12 => assembler.push_rtp_packet(&buf[..n]).into_iter().for_each(|f| hand_out(f, &tx, &latest_idr)),
            Ok(Err(_)) => break,
            _ => {}
        }
    }
}

/// The same for the port that the car also uses for others, even the one inside the car. A picture goes on
/// only when the car has said after its arrival that this is still the right camera.
async fn read_picked_camera(p: Pillar, car: &PickedCamera, tx: broadcast::Sender<LiveH264Frame>, latest_idr: Arc<Mutex<Option<LiveH264Frame>>>) {
    // The grid has its own reader. After switching from it, never infer a
    // single camera merely from elapsed time or an absent Active signal.
    if p == Pillar::Pair { return; }
    let strict = car.has_grid();
    if strict && pair::settled(car, p).await.is_err() {
        return;
    }
    let Ok(sock) = bind_shared_camera_udp(picked::PORT) else {
        return;
    };
    let mut assembler = RtpH264Assembler::default();
    let mut buf = vec![0u8; 65536];
    let mut alone_since = None;
    let began = Instant::now();
    let mut look = tokio::time::interval(LOOK);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut held: VecDeque<(Instant, LiveH264Frame)> = VecDeque::new();
    // Since when it is this one, and when the car has said so the last time.
    let mut is_it = false;
    let mut sure = began;
    while !is_forgotten(&tx, &mut alone_since, LINGER_PICKED) {
        let due = held.front().filter(|(at, _)| *at < sure && (!strict || *at + HOLD <= sure)).map(|(at, _)| *at + HOLD);
        tokio::select! {
            _ = look.tick() => {
                let asked = Instant::now();
                match car.look().await {
                    // The car has taken it for itself.
                    Ok(now) if !now.is_wanted(p) => break,
                    Ok(now) if now.is_showing(p) || !strict && !now.is_showing_another(p) && began.elapsed() > SWITCHING => {
                        if !is_it {
                            // Half a picture of another camera (or packets queued during the D-Bus poll) may be in there.
                            while sock.try_recv(&mut buf).is_ok() {}
                            assembler = RtpH264Assembler::default();
                        }
                        (is_it, sure) = (true, asked);
                    }
                    Ok(_) if strict => break,
                    Ok(_) => {
                        is_it = false;
                        held.clear();
                    }
                    Err(_) if strict || sure.elapsed() > SILENT => break,
                    Err(_) => {}
                }
            }
            () = tokio::time::sleep_until(due.unwrap_or(began).into()), if due.is_some() => {
                if let Some((_, f)) = held.pop_front() {
                    hand_out(f, &tx, &latest_idr);
                }
            }
            got = sock.recv(&mut buf) => match got {
                Ok(n) if n >= 12 && is_it => held.extend(assembler.push_rtp_packet(&buf[..n]).into_iter().map(|f| (Instant::now(), f))),
                Ok(_) => {}
                Err(_) => break,
            },
        }
    }
}

fn resolve_interface_ipv4(iface_name: &str) -> Option<Ipv4Addr> {
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 || ifap.is_null() {
            return None;
        }
        let mut cur = ifap;
        let mut found = None;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy();
                if name == iface_name && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip_u32 = u32::from_be(sin.sin_addr.s_addr);
                    found = Some(Ipv4Addr::from(ip_u32));
                    break;
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(ifap);
        found
    }
}

fn bind_shared_camera_udp(port: u16) -> Result<UdpSocket, String> {
    let mcast_group: Ipv4Addr = std::env::var("EVUIOS_LIVE_MCAST_GROUP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_MCAST_GROUP);
    let iface_name = std::env::var("EVUIOS_LIVE_IFACE").unwrap_or_else(|_| "eth0".into());

    unsafe {
        // Programs started while someone watches must not inherit it: they would see the cameras
        // without the permission, and the port would never be let go.
        #[cfg(target_os = "linux")]
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        #[cfg(not(target_os = "linux"))]
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            return Err("socket() failed".into());
        }
        #[cfg(not(target_os = "linux"))]
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let one: libc::c_int = 1;
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&raw const one).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEPORT,
            (&raw const one).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        let rcvbuf: libc::c_int = 512 * 1024;
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw const rcvbuf).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );

        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = port.to_be();
        addr.sin_addr.s_addr = Ipv4Addr::UNSPECIFIED.to_bits().to_be();

        if libc::bind(
            fd,
            (&raw const addr).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) != 0
        {
            libc::close(fd);
            return Err(format!("bind(0.0.0.0:{port}) failed"));
        }

        let std_sock = std::net::UdpSocket::from_raw_fd(fd);
        let _ = std_sock.set_nonblocking(true);
        if mcast_group.is_multicast() {
            let iface_ip = resolve_interface_ipv4(&iface_name).unwrap_or(Ipv4Addr::UNSPECIFIED);
            let _ = std_sock.join_multicast_v4(&mcast_group, &iface_ip);
        } else {
            let _ = SocketAddrV4::new(mcast_group, port);
        }
        UdpSocket::from_std(std_sock).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_rtp(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
        let mut p = Vec::with_capacity(12 + payload.len());
        p.push(0x80); // V=2
        p.push(if marker { 0x80 | 96 } else { 96 });
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&ts.to_be_bytes());
        p.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        p.extend_from_slice(payload);
        p
    }

    #[tokio::test]
    async fn programs_started_meanwhile_do_not_inherit_the_cameras() {
        use std::os::fd::AsRawFd;
        let sock = bind_shared_camera_udp(0).unwrap();
        let flags = unsafe { libc::fcntl(sock.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
    }

    #[test]
    fn reassembles_stap_a_sps_pps_and_fu_a_idr_into_self_contained_annexb() {
        let mut asm = RtpH264Assembler::default();

        // 1. STAP-A packet carrying SPS (type 7: High Profile 64 00 28) + PPS (type 8)
        let sps = [0x67, 0x64, 0x00, 0x28, 0xAC];
        let pps = [0x68, 0xEE, 0x3C, 0x80];
        let mut stap = vec![24u8];
        stap.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        stap.extend_from_slice(&sps);
        stap.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        stap.extend_from_slice(&pps);
        assert!(asm.push_rtp_packet(&make_rtp(10, 9000, false, &stap)).is_empty());
        assert_eq!(asm.codec_string(), "avc1.640028");

        // 2. FU-A fragmented IDR slice (type 5, split across 2 RTP packets)
        let fua_start = [0x7C, 0x85, 0xAA, 0xBB, 0xCC]; // indicator=0x60|28, hdr=S|5
        let fua_end = [0x7C, 0x45, 0xDD, 0xEE]; // indicator=0x60|28, hdr=E|5
        assert!(asm.push_rtp_packet(&make_rtp(11, 9000, false, &fua_start)).is_empty());
        let frames = asm.push_rtp_packet(&make_rtp(12, 9000, true, &fua_end));
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert!(f.is_keyframe);
        assert_eq!(f.codec_str, "avc1.640028");
        // Self-contained Annex-B must include [0,0,0,1,SPS] + [0,0,0,1,PPS] + [0,0,0,1,0x65,AA,BB,CC,DD,EE]
        assert!(f.annexb.windows(9).any(|w| w == [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xAC]));
        assert!(f.annexb.ends_with(&[0, 0, 0, 1, 0x65, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE]));
    }

    /// The last byte says which camera it is.
    fn picture(seq: u16, camera: u8) -> Vec<u8> {
        let mut stap = vec![24u8];
        for nal in [&[0x67, 0x64, 0x00, 0x28, 0xAC][..], &[0x68, 0xEE, 0x3C, 0x80], &[0x65, 0xAA, camera]] {
            stap.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            stap.extend_from_slice(nal);
        }
        make_rtp(seq, u32::from(seq) * 3000, true, &stap)
    }

    async fn next(s: &mut Subscription) -> Option<u8> {
        let f = tokio::time::timeout(Duration::from_secs(5), s.0.recv()).await.expect("no picture").ok()?;
        f.annexb.last().copied()
    }

    #[tokio::test]
    async fn the_pillars_take_turns_and_the_car_comes_first() {
        use evuios_vehicle::fake::{Signals, start};

        let root = std::path::PathBuf::from(format!("/tmp/evt-pillars-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("var/etc")).unwrap();
        std::fs::write(root.join("var/etc/dashw"), "4\n").unwrap();
        let car = Arc::new(Mutex::new(Signals::default()));
        car.lock().unwrap().turn(0, 0);
        let bus = start(&root.join("var/run/dbus/system_bus_socket"), car.clone());
        let is = |what: &str| car.lock().unwrap().now[&format!("GUI_selectableCamera{what}")].clone();

        // The car sends whichever camera is on, and nothing otherwise.
        let c = car.clone();
        let sends = tokio::spawn(async move {
            let out = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            for seq in 1.. {
                let camera = match c.lock().unwrap().now["GUI_selectableCameraActive"].as_str() {
                    "LeftPillar" => 5,
                    "RightPillar" => 7,
                    "Selfie" => 1,
                    _ => 0,
                };
                if camera != 0 {
                    let _ = out.send_to(&picture(seq, camera), ("127.0.0.1", picked::PORT)).await;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });

        let hub = LiveCameraHub::new(&root, &root);
        let [left, right] = ["left_pillar", "right_pillar"].map(|s| lookup_camera_spec(s).unwrap());
        let mut l = hub.subscribe_camera(left).await.unwrap();
        assert_eq!(next(&mut l).await, Some(5));
        let e = hub.subscribe_camera(right).await.err().unwrap();
        assert_eq!((e.code, e.retryable), (ErrorCode::VehicleRejected, true));

        // Over to the other side. The car goes on sending the left one for a moment.
        drop(l);
        car.lock().unwrap().switches_late = true;
        let mut r = hub.subscribe_camera(right).await.unwrap();
        assert_eq!((is("Request"), is("Active")), ("RightPillar".into(), "LeftPillar".into()));
        let c = car.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let mut c = c.lock().unwrap();
            c.switches_late = false;
            c.now.insert("GUI_selectableCameraActive".into(), "RightPillar".into());
        });
        assert_eq!(next(&mut r).await, Some(7));

        // The car takes it for a video call: ours ends, and never shows that picture.
        car.lock().unwrap().turn(3, 1);
        let mut last = Some(7);
        while let Some(now) = next(&mut r).await {
            last = Some(now);
        }
        assert_eq!(last, Some(7));
        assert!(hub.subscribe_camera(right).await.is_err());
        car.lock().unwrap().turn(3, 0);
        let mut r = hub.subscribe_camera(right).await.unwrap();
        assert_eq!(next(&mut r).await, Some(7));

        // Nobody looks any more.
        drop(r);
        let until = Instant::now() + Duration::from_secs(8);
        while is("Request") != "None" {
            assert!(Instant::now() < until, "the camera stays on");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        sends.abort();
        bus.abort();
        let _ = std::fs::remove_dir_all(&root);
    }
}
