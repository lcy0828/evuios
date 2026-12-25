//! Real-Time 6-Camera Tesla INFOZ (`eth0` `224.0.0.155`) Zero-Transcode RTP H.264 Live Engine.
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
//! Depacketizes RFC 6184 RTP H.264 (`Single NAL`, `STAP-A`, `FU-A`) directly in Rust into
//! self-contained Annex-B access units for `<100ms` hardware WebCodecs `VideoDecoder` playback,
//! automatically closes sockets after 8s of zero viewers (0% idle CPU), and stores manual
//! snapshots exclusively under `<store_root>/captures` (zero writes to `/mnt/usb`).

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::net::UdpSocket;
use tokio::sync::broadcast;

const DEFAULT_MCAST_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 155);
const MAX_CAPTURES_RETAINED: usize = 120;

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
    last_packet_at: Arc<Mutex<Option<Instant>>>,
}

#[derive(Clone, Default)]
pub struct LiveCameraHub {
    channels: Arc<Mutex<BTreeMap<&'static str, CameraChannelState>>>,
}

impl LiveCameraHub {
    pub fn subscribe_camera(
        &self,
        spec: CameraFeedSpec,
    ) -> (broadcast::Receiver<LiveH264Frame>, Option<LiveH264Frame>) {
        let mut map = self.channels.lock().unwrap();
        if let Some(existing) = map.get(spec.slot) {
            let rx = existing.tx.subscribe();
            let cached = existing.latest_idr.lock().unwrap().clone();
            return (rx, cached);
        }

        let (tx, rx) = broadcast::channel::<LiveH264Frame>(48);
        let latest_idr = Arc::new(Mutex::new(None));
        let last_packet_at = Arc::new(Mutex::new(None));

        map.insert(
            spec.slot,
            CameraChannelState {
                tx: tx.clone(),
                latest_idr: latest_idr.clone(),
                last_packet_at: last_packet_at.clone(),
            },
        );
        drop(map);

        let hub_channels = self.channels.clone();
        tokio::spawn(async move {
            run_on_demand_camera_reader(spec, tx, latest_idr, last_packet_at).await;
            hub_channels.lock().unwrap().remove(spec.slot);
        });

        (rx, None)
    }

    pub fn active_stream_status(&self) -> BTreeMap<&'static str, bool> {
        let map = self.channels.lock().unwrap();
        let mut out = BTreeMap::new();
        for spec in SIX_CAMERA_SPECS {
            let live = map
                .get(spec.slot)
                .and_then(|c| *c.last_packet_at.lock().unwrap())
                .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
            out.insert(spec.slot, live);
        }
        out
    }
}

async fn run_on_demand_camera_reader(
    spec: CameraFeedSpec,
    tx: broadcast::Sender<LiveH264Frame>,
    latest_idr: Arc<Mutex<Option<LiveH264Frame>>>,
    last_packet_at: Arc<Mutex<Option<Instant>>>,
) {
    let Ok(sock) = bind_shared_camera_udp(spec.udp_port) else {
        return;
    };

    let mut assembler = RtpH264Assembler::default();
    let mut buf = vec![0u8; 65536];
    let mut zero_subs_since: Option<Instant> = None;

    loop {
        if tx.receiver_count() == 0 {
            match zero_subs_since {
                None => zero_subs_since = Some(Instant::now()),
                Some(t) if t.elapsed() >= Duration::from_secs(8) => break,
                _ => {}
            }
        } else {
            zero_subs_since = None;
        }

        match tokio::time::timeout(Duration::from_secs(1), sock.recv(&mut buf)).await {
            Ok(Ok(n)) if n >= 12 => {
                *last_packet_at.lock().unwrap() = Some(Instant::now());
                for frame in assembler.push_rtp_packet(&buf[..n]) {
                    if frame.is_keyframe {
                        *latest_idr.lock().unwrap() = Some(frame.clone());
                    }
                    let _ = tx.send(frame);
                }
            }
            Ok(Err(_)) => break,
            _ => {}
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
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            return Err("socket() failed".into());
        }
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

/// Finds the latest completed rolling 60-second `.mp4` clip in `/mnt/usb/TeslaCam/RecentClips`
/// for a given camera slot (`front`, `back`, `left_repeater`, `right_repeater`, `left_pillar`, `right_pillar`).
pub fn find_latest_recent_clip_rel_path(teslacam_root: &Path, slot: &str) -> Option<String> {
    if lookup_camera_spec(slot).is_none() {
        return None;
    }
    let suffix = format!("-{slot}.mp4");
    let recent_dir = teslacam_root.join("RecentClips");
    let Ok(rd) = fs::read_dir(&recent_dir) else {
        return None;
    };
    let mut best_name: Option<String> = None;
    for entry in rd.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname.ends_with(&suffix)
            && entry.metadata().map(|m| m.len() > 32 * 1024).unwrap_or(false)
            && best_name.as_ref().is_none_or(|cur| &fname > cur)
        {
            best_name = Some(fname);
        }
    }
    best_name.map(|f| format!("RecentClips/{f}"))
}

#[derive(Clone, Debug, Serialize)]
pub struct SavedCaptureItem {
    pub file_name: String,
    pub camera_slot: String,
    pub created_epoch_s: u64,
    pub size_bytes: u64,
}

pub fn captures_dir(store_root: &Path) -> PathBuf {
    store_root.join("captures")
}

pub fn is_safe_capture_filename(name: &str) -> bool {
    name.starts_with("snap-")
        && (name.ends_with(".png") || name.ends_with(".jpg"))
        && name.len() <= 96
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.contains("..")
}

/// Minimal dependency-free RFC 4648 Base64 decoder for PNG/JPEG live snapshots.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut vals = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err("非法 Base64 字符".into()),
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        if chunk.len() < 2 {
            break;
        }
        out.push((chunk[0] << 2) | (chunk[1] >> 4));
        if chunk.len() >= 3 {
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        if chunk.len() >= 4 {
            out.push((chunk[2] << 6) | chunk[3]);
        }
    }
    Ok(out)
}

pub fn list_saved_captures(store_root: &Path) -> Vec<SavedCaptureItem> {
    let dir = captures_dir(store_root);
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in rd.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if !is_safe_capture_filename(&fname) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        // Format: `snap-<epoch>-<slot>.png`
        let mut parts = fname
            .trim_end_matches(".png")
            .trim_end_matches(".jpg")
            .splitn(3, '-');
        let _ = parts.next();
        let raw_ts = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let ts = if raw_ts > 10_000_000_000 { raw_ts / 1000 } else { raw_ts };
        let cam = parts.next().unwrap_or("front").to_owned();
        items.push(SavedCaptureItem {
            file_name: fname,
            camera_slot: cam,
            created_epoch_s: ts,
            size_bytes: meta.len(),
        });
    }
    items.sort_by(|a, b| b.created_epoch_s.cmp(&a.created_epoch_s));
    items
}

pub fn save_png_capture(
    store_root: &Path,
    camera_slot: &str,
    png_bytes: &[u8],
) -> Result<SavedCaptureItem, String> {
    if lookup_camera_spec(camera_slot).is_none() {
        return Err("未知的摄像头机位".into());
    }
    if png_bytes.len() < 24 || png_bytes.len() > 8 * 1024 * 1024 {
        return Err("抓拍图像大小异常".into());
    }
    let ext = if png_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if png_bytes.starts_with(b"\xff\xd8\xff") {
        "jpg"
    } else {
        return Err("仅支持 PNG 或 JPEG 图像格式".into());
    };

    let dir = captures_dir(store_root);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let now_s = now_ms / 1000;
    let fname = format!("snap-{now_ms}-{camera_slot}.{ext}");
    fs::write(dir.join(&fname), png_bytes).map_err(|e| e.to_string())?;

    // Prune oldest captures beyond MAX_CAPTURES_RETAINED
    let all = list_saved_captures(store_root);
    if all.len() > MAX_CAPTURES_RETAINED {
        for old in &all[MAX_CAPTURES_RETAINED..] {
            let _ = fs::remove_file(dir.join(&old.file_name));
        }
    }

    Ok(SavedCaptureItem {
        file_name: fname,
        camera_slot: camera_slot.to_owned(),
        created_epoch_s: now_s,
        size_bytes: png_bytes.len() as u64,
    })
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
}
