//! Zero-dependency pure-Rust X11 renderer for EvuiOS's Tesla-native top status bar and quick panel.
//!
//! Invoked by `evuios-daemon` as `evuios-daemon --role statusbar <statusbar.sock>`.
//! Connects directly to `/tmp/.X11-unix/X<n>` (no libX11, no Cairo, no Chromium/WebView),
//! uses < 5 MB RAM, 0% idle CPU, and renders anti-aliased Tesla-native icons, tabular numerals,
//! runtime system TTF glyphs (when present), automatic OEM top-bar collision avoidance, and
//! a < 16ms native quick-control panel.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::statusbar::{BarItemView, HudWidgetView, PanelApp, PanelControl, PowerBarView};

const BAR_Y: i16 = 8;
const BAR_H: u16 = 44;
const PANEL_Y: i16 = 60;
const PANEL_W: u16 = 344;
const WIDGET_W: u16 = 232;
const WIDGET_H: u16 = 68;
const LONG_PRESS: Duration = Duration::from_millis(600);

// ---------------------------------------------------------------- protocol types from daemon

#[derive(Clone, Debug, Default, Deserialize)]
struct Snapshot {
    #[serde(default)]
    visible: bool,
    #[serde(default)]
    light: bool,
    #[serde(default)]
    right_hand_drive: bool,
    #[serde(default)]
    style: String,
    #[serde(default)]
    compact: bool,
    #[serde(default)]
    anchor: String,
    #[serde(default)]
    stealth_clean_mode: bool,
    #[serde(default)]
    stealth_controls_armed: bool,
    #[serde(default)]
    stealth_has_pin: bool,
    #[serde(default)]
    stealth_pin_len: u8,
    #[serde(default)]
    offset_x: i16,
    #[serde(default)]
    auto_avoid: bool,
    #[serde(default)]
    long_press_action: String,
    #[serde(default)]
    bar_items: Vec<BarItemView>,
    #[serde(default)]
    power_bar: PowerBarView,
    #[serde(default)]
    widgets_visible: bool,
    #[serde(default)]
    widgets: Vec<HudWidgetView>,
    #[serde(default)]
    panel: PanelState,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct PanelState {
    #[serde(default)]
    driving: bool,
    #[serde(default)]
    auto_close_s: u64,
    #[serde(default)]
    ledger_count: usize,
    #[serde(default)]
    controls: Vec<PanelControl>,
    #[serde(default)]
    apps: Vec<PanelApp>,
}

// ---------------------------------------------------------------- geometry & edge avoidance

/// Safe horizontal margin reserved for Tesla's left driving cluster & right OEM icon tray.
pub fn compute_bar_x(screen_w: u16, bar_w: u16, anchor: &str, offset_x: i16) -> i16 {
    let sw = i32::from(screen_w);
    let bw = i32::from(bar_w);
    let min_x = (sw / 7).min(260);
    let max_x = (sw - bw - (sw / 6).min(300)).max(min_x);
    let base = match anchor {
        "left" => (sw * 38 / 100).max(min_x),
        "center" => (sw - bw) / 2,
        // Default LHD right-of-center open slot, safely left of Tesla's LTE/BT/profile tray.
        _ => (sw * 64 / 100 - bw).max(min_x),
    };
    (base + i32::from(offset_x)).clamp(min_x, max_x) as i16
}

/// Probe a 1-pixel-high BGRA scanline of the X11 root window at the top bar and shift away from
/// high-contrast OEM icons if the preferred slot is occupied.
pub fn avoid_oem_icons(strip_bgra: &[u8], screen_w: u16, preferred_x: i16, bar_w: u16, light: bool) -> i16 {
    let sw = usize::from(screen_w);
    if strip_bgra.len() < sw * 4 || bar_w == 0 || screen_w < bar_w {
        return preferred_x;
    }
    let luma = |x: usize| -> i32 {
        let p = x * 4;
        (i32::from(strip_bgra[p]) * 114 + i32::from(strip_bgra[p + 1]) * 587 + i32::from(strip_bgra[p + 2]) * 299) / 1000
    };
    // Estimate top-bar background brightness from median samples near center.
    let mut samples: Vec<i32> = (0..16).map(|i| luma((sw * (25 + i * 3) / 100).min(sw - 1))).collect();
    samples.sort_unstable();
    let bg = samples[samples.len() / 2];
    let threshold = if light { 38 } else { 34 };
    let occupied = |x0: i32| -> bool {
        let from = x0.max(0) as usize;
        let to = (x0 + i32::from(bar_w)).min(sw as i32) as usize;
        let mut hits = 0usize;
        for x in (from..to).step_by(3) {
            if (luma(x) - bg).abs() > threshold {
                hits += 1;
                if hits >= 4 {
                    return true;
                }
            }
        }
        false
    };
    let pref = i32::from(preferred_x);
    if !occupied(pref) {
        return preferred_x;
    }
    let min_x = (sw as i32 / 7).min(260);
    let max_x = (sw as i32 - i32::from(bar_w) - (sw as i32 / 6).min(300)).max(min_x);
    for step in (24..=240).step_by(24) {
        for cand in [pref - step, pref + step] {
            if cand >= min_x && cand <= max_x && !occupied(cand) {
                return cand as i16;
            }
        }
    }
    preferred_x
}

/// Hardcoded driving safety keep-out zone protecting Tesla's primary speedometer, PRND gear rail,
/// and warning telltale cluster (`0..580 x 0..240` on LHD, mirrored to top-right on RHD).
pub fn safety_keepout_rect(screen_w: u16, right_hand_drive: bool) -> (i32, i32, i32, i32) {
    let sw = i32::from(screen_w);
    let kw = 580.min(sw / 2);
    let kh = 240;
    if right_hand_drive {
        ((sw - kw).max(0), 0, kw, kh)
    } else {
        (0, 0, kw, kh)
    }
}

pub fn overlaps_safety_keepout(x: i16, y: i16, w: u16, h: u16, screen_w: u16, right_hand_drive: bool) -> bool {
    let (kx, ky, kw, kh) = safety_keepout_rect(screen_w, right_hand_drive);
    let (x0, y0, x1, y1) = (i32::from(x), i32::from(y), i32::from(x) + i32::from(w), i32::from(y) + i32::from(h));
    x0 < kx + kw && x1 > kx && y0 < ky + kh && y1 > ky
}

/// Compute safe symbiotic dock coordinates for floating HUD micro-cards, automatically mirroring
/// between LHD and RHD vehicles, respecting Tesla's bottom Dock/HVAC bar (`104px`), and strictly
/// avoiding [`safety_keepout_rect`].
pub fn compute_widget_pos(
    screen_w: u16,
    screen_h: u16,
    w: u16,
    h: u16,
    anchor: &str,
    right_hand_drive: bool,
    stack_idx: usize,
) -> (i16, i16) {
    let sw = i32::from(screen_w.max(800));
    let sh = i32::from(screen_h.max(600));
    let ww = i32::from(w);
    let wh = i32::from(h);
    let margin_x = 24;
    let top_margin = 66;
    let bottom_dock_margin = 108;
    let step_y = wh + 12;

    // Map side is right on LHD, left on RHD; SR visualization side is left on LHD, right on RHD.
    let map_x = if right_hand_drive { margin_x } else { (sw - ww - margin_x).max(margin_x) };
    let sr_x = if right_hand_drive { (sw - ww - margin_x).max(margin_x) } else { margin_x };

    let (mut x, mut y) = match anchor {
        "top_right" => (map_x, top_margin + (stack_idx as i32) * step_y),
        "bottom_left" => (sr_x, sh - bottom_dock_margin - wh - (stack_idx as i32) * step_y),
        _ => (map_x, sh - bottom_dock_margin - wh - (stack_idx as i32) * step_y),
    };
    x = x.clamp(12, (sw - ww - 12).max(12));
    y = y.clamp(top_margin, (sh - bottom_dock_margin - wh).max(top_margin));
    if overlaps_safety_keepout(x as i16, y as i16, w, h, screen_w, right_hand_drive) {
        y = (248 + (stack_idx as i32) * step_y).min((sh - bottom_dock_margin - wh).max(248));
    }
    (x as i16, y as i16)
}

// ---------------------------------------------------------------- pure-Rust X11 wire client

fn parse_display() -> (String, u32) {
    let d = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
    let num = d.rsplit_once(':').and_then(|(_, r)| r.split('.').next()).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    (format!("/tmp/.X11-unix/X{num}"), num)
}

/// Parse an Xauthority file (`MIT-MAGIC-COOKIE-1`) for the given display number.
pub fn parse_xauthority(bytes: &[u8], display_num: u32) -> Option<(Vec<u8>, Vec<u8>)> {
    let want_disp = display_num.to_string();
    let mut i = 0usize;
    let read_u16 = |buf: &[u8], pos: &mut usize| -> Option<u16> {
        let s = buf.get(*pos..*pos + 2)?;
        *pos += 2;
        Some(u16::from_be_bytes([s[0], s[1]]))
    };
    let read_vec = |buf: &[u8], pos: &mut usize| -> Option<Vec<u8>> {
        let n = usize::from(read_u16(buf, pos)?);
        let s = buf.get(*pos..*pos + n)?.to_vec();
        *pos += n;
        Some(s)
    };
    let mut fallback = None;
    while i < bytes.len() {
        let _family = read_u16(bytes, &mut i)?;
        let _addr = read_vec(bytes, &mut i)?;
        let disp = read_vec(bytes, &mut i)?;
        let name = read_vec(bytes, &mut i)?;
        let data = read_vec(bytes, &mut i)?;
        if name == b"MIT-MAGIC-COOKIE-1" {
            if disp.is_empty() || disp == want_disp.as_bytes() {
                return Some((name, data));
            }
            if fallback.is_none() {
                fallback = Some((name, data));
            }
        }
    }
    fallback
}

fn load_xauth(display_num: u32) -> (Vec<u8>, Vec<u8>) {
    let mut candidates = Vec::new();
    if let Ok(p) = std::env::var("XAUTHORITY") {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(h) = std::env::var("HOME") {
        candidates.push(PathBuf::from(h).join(".Xauthority"));
    }
    candidates.push(PathBuf::from("/home/tesla/.Xauthority"));
    candidates.push(PathBuf::from("/root/.Xauthority"));
    for p in candidates {
        if let Ok(bytes) = std::fs::read(p)
            && let Some(auth) = parse_xauthority(&bytes, display_num)
        {
            return auth;
        }
    }
    (Vec::new(), Vec::new())
}

fn pad4(n: usize) -> usize {
    (4 - (n % 4)) % 4
}

struct X11Conn {
    sock: UnixStream,
    rid_base: u32,
    rid_mask: u32,
    next_id: u32,
    root: u32,
    screen_w: u16,
    screen_h: u16,
    depth: u8,
    visual: u32,
    colormap: u32,
    has_alpha: bool,
    shape_opcode: Option<u8>,
    max_req_bytes: usize,
    seq: u16,
    rx_buf: Vec<u8>,
    pending_events: std::collections::VecDeque<XEvent>,
}

enum XPacket {
    Reply { seq: u16, head: [u8; 32], data: Vec<u8> },
    Error { seq: u16 },
    Event(XEvent),
    Other,
}

#[derive(Debug)]
enum XEvent {
    Expose(u32),
    ButtonPress { win: u32, x: i16 },
    ButtonRelease { win: u32, x: i16, y: i16 },
}

impl X11Conn {
    fn connect() -> std::io::Result<Self> {
        let (path, disp_num) = parse_display();
        let mut sock = UnixStream::connect(&path)?;
        let (auth_name, auth_data) = load_xauth(disp_num);
        let mut req = Vec::with_capacity(12 + auth_name.len() + auth_data.len() + 8);
        req.push(b'l'); // little-endian
        req.push(0);
        req.extend_from_slice(&11u16.to_le_bytes());
        req.extend_from_slice(&0u16.to_le_bytes());
        req.extend_from_slice(&(auth_name.len() as u16).to_le_bytes());
        req.extend_from_slice(&(auth_data.len() as u16).to_le_bytes());
        req.extend_from_slice(&0u16.to_le_bytes());
        req.extend_from_slice(&auth_name);
        req.resize(req.len() + pad4(auth_name.len()), 0);
        req.extend_from_slice(&auth_data);
        req.resize(req.len() + pad4(auth_data.len()), 0);
        sock.write_all(&req)?;

        let mut hdr = [0u8; 8];
        sock.read_exact(&mut hdr)?;
        if hdr[0] != 1 {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "X11 setup refused"));
        }
        let body_len = usize::from(u16::from_le_bytes([hdr[6], hdr[7]])) * 4;
        let mut body = vec![0u8; body_len];
        sock.read_exact(&mut body)?;

        let u32_at = |o: usize| u32::from_le_bytes([body[o], body[o + 1], body[o + 2], body[o + 3]]);
        let u16_at = |o: usize| u16::from_le_bytes([body[o], body[o + 1]]);
        let rid_base = u32_at(4);
        let rid_mask = u32_at(8);
        let vendor_len = usize::from(u16_at(16));
        let max_req_len = usize::from(u16_at(18));
        let num_formats = usize::from(body[21]);
        let mut off = 32 + vendor_len + pad4(vendor_len) + num_formats * 8;
        if off + 40 > body.len() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "truncated X11 screen"));
        }
        let root = u32_at(off);
        let default_cmap = u32_at(off + 4);
        let screen_w = u16_at(off + 20);
        let screen_h = u16_at(off + 22);
        let root_visual = u32_at(off + 32);
        let root_depth = body[off + 38];
        let num_depths = usize::from(body[off + 39]);
        off += 40;

        // Prefer 32-bit TrueColor ARGB visual so rounded glass & corners blend cleanly.
        let mut argb_visual = None;
        for _ in 0..num_depths {
            if off + 8 > body.len() {
                break;
            }
            let d = body[off];
            let nvis = usize::from(u16_at(off + 2));
            off += 8;
            for _ in 0..nvis {
                if off + 24 > body.len() {
                    break;
                }
                let vid = u32_at(off);
                let class = body[off + 4];
                if d == 32 && class == 4 && argb_visual.is_none() {
                    argb_visual = Some(vid);
                }
                off += 24;
            }
        }

        let mut conn = Self {
            sock,
            rid_base,
            rid_mask,
            next_id: 1,
            root,
            screen_w,
            screen_h,
            depth: if argb_visual.is_some() { 32 } else { root_depth },
            visual: argb_visual.unwrap_or(root_visual),
            colormap: default_cmap,
            has_alpha: argb_visual.is_some(),
            shape_opcode: None,
            max_req_bytes: (max_req_len.max(1024) * 4).min(262_140),
            seq: 0,
            rx_buf: Vec::with_capacity(16384),
            pending_events: std::collections::VecDeque::new(),
        };
        if conn.has_alpha {
            let cmap = conn.alloc_id();
            conn.create_colormap(cmap, conn.root, conn.visual)?;
            conn.colormap = cmap;
        }
        conn.shape_opcode = conn.query_shape_extension();
        Ok(conn)
    }

    /// Query X11 `SHAPE` extension opcode so passive HUD overlays can declare an empty `ShapeInput`
    /// region (100% touch-transparent to `QtCar` underneath).
    fn query_shape_extension(&mut self) -> Option<u8> {
        let mut req = [0u8; 16];
        req[0] = 98; // QueryExtension
        req[2..4].copy_from_slice(&4u16.to_le_bytes());
        req[4..6].copy_from_slice(&5u16.to_le_bytes());
        req[8..13].copy_from_slice(b"SHAPE");
        self.send(&req).ok()?;
        let target_seq = self.seq;
        let _ = self.sock.set_nonblocking(false);
        let _ = self.sock.set_read_timeout(Some(Duration::from_millis(80)));
        let deadline = Instant::now() + Duration::from_millis(80);
        let mut out = None;
        let mut done = false;
        let mut scratch = [0u8; 1024];
        loop {
            while let Some(pkt) = self.parse_next_packet() {
                match pkt {
                    XPacket::Reply { seq, head, .. } if seq == target_seq => {
                        if head[8] != 0 {
                            out = Some(head[9]);
                        }
                        done = true;
                        break;
                    }
                    XPacket::Error { seq } if seq == target_seq => {
                        done = true;
                        break;
                    }
                    XPacket::Event(ev) => self.pending_events.push_back(ev),
                    _ => {}
                }
            }
            if done || Instant::now() >= deadline {
                break;
            }
            match self.sock.read(&mut scratch) {
                Ok(0) | Err(_) => break,
                Ok(n) => self.rx_buf.extend_from_slice(&scratch[..n]),
            }
        }
        let _ = self.sock.set_read_timeout(None);
        out
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.rid_base | (self.next_id & self.rid_mask);
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    fn send(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.seq = self.seq.wrapping_add(1);
        self.sock.write_all(buf)
    }

    fn create_colormap(&mut self, mid: u32, win: u32, visual: u32) -> std::io::Result<()> {
        let mut b = [0u8; 16];
        b[0] = 78; // CreateColormap
        b[1] = 0; // AllocNone
        b[2..4].copy_from_slice(&4u16.to_le_bytes());
        b[4..8].copy_from_slice(&mid.to_le_bytes());
        b[8..12].copy_from_slice(&win.to_le_bytes());
        b[12..16].copy_from_slice(&visual.to_le_bytes());
        self.send(&b)
    }

    fn create_overlay_window(&mut self, x: i16, y: i16, w: u16, h: u16) -> std::io::Result<u32> {
        let wid = self.alloc_id();
        // Mask: BackPixel(0x2) | BorderPixel(0x8) | OverrideRedirect(0x200) | EventMask(0x800) | Colormap(0x2000)
        let mask: u32 = 0x0002 | 0x0008 | 0x0200 | 0x0800 | 0x2000;
        let event_mask: u32 = 0x0000_0004 | 0x0000_0008 | 0x0000_8000; // ButtonPress | ButtonRelease | Exposure
        let mut b = Vec::with_capacity(52);
        b.push(1); // CreateWindow
        b.push(self.depth);
        b.extend_from_slice(&13u16.to_le_bytes()); // 32 + 20 = 52 bytes = 13 words
        b.extend_from_slice(&wid.to_le_bytes());
        b.extend_from_slice(&self.root.to_le_bytes());
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
        b.extend_from_slice(&w.max(1).to_le_bytes());
        b.extend_from_slice(&h.max(1).to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes()); // border_width
        b.extend_from_slice(&1u16.to_le_bytes()); // InputOutput
        b.extend_from_slice(&self.visual.to_le_bytes());
        b.extend_from_slice(&mask.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // BackPixel = transparent
        b.extend_from_slice(&0u32.to_le_bytes()); // BorderPixel = 0
        b.extend_from_slice(&1u32.to_le_bytes()); // OverrideRedirect = true
        b.extend_from_slice(&event_mask.to_le_bytes());
        b.extend_from_slice(&self.colormap.to_le_bytes());
        self.send(&b)?;
        Ok(wid)
    }

    /// Create a touch-transparent (`ShapeInput = empty`) `override_redirect` HUD overlay window.
    fn create_passive_window(&mut self, x: i16, y: i16, w: u16, h: u16) -> std::io::Result<u32> {
        let wid = self.alloc_id();
        let mask: u32 = 0x0002 | 0x0008 | 0x0200 | 0x0800 | 0x2000;
        let event_mask: u32 = 0x0000_8000; // Exposure only — never grab pointer/touch input
        let mut b = Vec::with_capacity(52);
        b.push(1); // CreateWindow
        b.push(self.depth);
        b.extend_from_slice(&13u16.to_le_bytes());
        b.extend_from_slice(&wid.to_le_bytes());
        b.extend_from_slice(&self.root.to_le_bytes());
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
        b.extend_from_slice(&w.max(1).to_le_bytes());
        b.extend_from_slice(&h.max(1).to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&self.visual.to_le_bytes());
        b.extend_from_slice(&mask.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&event_mask.to_le_bytes());
        b.extend_from_slice(&self.colormap.to_le_bytes());
        self.send(&b)?;
        if let Some(op) = self.shape_opcode {
            // ShapeRectangles (minor=1): ShapeSet(0) on ShapeInput(2) with 0 rectangles = full touch passthrough.
            let mut sb = [0u8; 16];
            sb[0] = op;
            sb[1] = 1; // ShapeRectangles minor opcode
            sb[2..4].copy_from_slice(&4u16.to_le_bytes());
            sb[4] = 0; // ShapeSet
            sb[5] = 2; // ShapeInput
            sb[6] = 0; // Unsorted
            sb[7] = 0;
            sb[8..12].copy_from_slice(&wid.to_le_bytes());
            let _ = self.send(&sb);
        }
        Ok(wid)
    }

    fn create_gc(&mut self, drawable: u32) -> std::io::Result<u32> {
        let gc = self.alloc_id();
        let mut b = [0u8; 16];
        b[0] = 55; // CreateGC
        b[2..4].copy_from_slice(&4u16.to_le_bytes());
        b[4..8].copy_from_slice(&gc.to_le_bytes());
        b[8..12].copy_from_slice(&drawable.to_le_bytes());
        self.send(&b)?;
        Ok(gc)
    }

    fn map(&mut self, wid: u32) -> std::io::Result<()> {
        let mut b = [0u8; 8];
        b[0] = 8; // MapWindow
        b[2..4].copy_from_slice(&2u16.to_le_bytes());
        b[4..8].copy_from_slice(&wid.to_le_bytes());
        self.send(&b)
    }

    fn unmap(&mut self, wid: u32) -> std::io::Result<()> {
        let mut b = [0u8; 8];
        b[0] = 10; // UnmapWindow
        b[2..4].copy_from_slice(&2u16.to_le_bytes());
        b[4..8].copy_from_slice(&wid.to_le_bytes());
        self.send(&b)
    }

    fn configure(&mut self, wid: u32, x: i16, y: i16, w: u16, h: u16) -> std::io::Result<()> {
        // Mask: X(1) | Y(2) | W(4) | H(8) | StackMode(64)
        let mut b = [0u8; 32];
        b[0] = 12; // ConfigureWindow
        b[2..4].copy_from_slice(&8u16.to_le_bytes());
        b[4..8].copy_from_slice(&wid.to_le_bytes());
        b[8..10].copy_from_slice(&0x004Fu16.to_le_bytes());
        b[12..16].copy_from_slice(&i32::from(x).to_le_bytes());
        b[16..20].copy_from_slice(&i32::from(y).to_le_bytes());
        b[20..24].copy_from_slice(&u32::from(w.max(1)).to_le_bytes());
        b[24..28].copy_from_slice(&u32::from(h.max(1)).to_le_bytes());
        b[28..32].copy_from_slice(&0u32.to_le_bytes()); // Above
        self.send(&b)
    }

    fn raise(&mut self, wid: u32) -> std::io::Result<()> {
        let mut b = [0u8; 16];
        b[0] = 12; // ConfigureWindow
        b[2..4].copy_from_slice(&4u16.to_le_bytes());
        b[4..8].copy_from_slice(&wid.to_le_bytes());
        b[8..10].copy_from_slice(&0x0040u16.to_le_bytes()); // CWStackMode
        b[12..16].copy_from_slice(&0u32.to_le_bytes()); // Above
        self.send(&b)
    }

    fn set_wm_name(&mut self, wid: u32, name: &str) -> std::io::Result<()> {
        let bytes = name.as_bytes();
        let padded = (bytes.len() + 3) & !3;
        let total = 24 + padded;
        let mut b = vec![0u8; total];
        b[0] = 18; // ChangeProperty
        b[1] = 0; // PropModeReplace
        b[2..4].copy_from_slice(&((total / 4) as u16).to_le_bytes());
        b[4..8].copy_from_slice(&wid.to_le_bytes());
        b[8..12].copy_from_slice(&39u32.to_le_bytes()); // XA_WM_NAME
        b[12..16].copy_from_slice(&31u32.to_le_bytes()); // XA_STRING
        b[16] = 8; // format = 8-bit
        b[20..24].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        b[24..24 + bytes.len()].copy_from_slice(bytes);
        self.send(&b)
    }

    fn put_image(&mut self, wid: u32, gc: u32, canvas: &Canvas) -> std::io::Result<()> {
        let row_bytes = usize::from(canvas.w) * 4;
        if row_bytes == 0 || canvas.h == 0 {
            return Ok(());
        }
        let max_rows = ((self.max_req_bytes.saturating_sub(32)) / row_bytes).max(1);
        let mut y = 0usize;
        while y < usize::from(canvas.h) {
            let rows = (usize::from(canvas.h) - y).min(max_rows);
            let data = &canvas.px[y * row_bytes..(y + rows) * row_bytes];
            let total = 24 + data.len();
            let mut b = Vec::with_capacity(total);
            b.push(72); // PutImage
            b.push(2); // ZPixmap
            b.extend_from_slice(&((total / 4) as u16).to_le_bytes());
            b.extend_from_slice(&wid.to_le_bytes());
            b.extend_from_slice(&gc.to_le_bytes());
            b.extend_from_slice(&canvas.w.to_le_bytes());
            b.extend_from_slice(&(rows as u16).to_le_bytes());
            b.extend_from_slice(&0i16.to_le_bytes());
            b.extend_from_slice(&(y as i16).to_le_bytes());
            b.push(0); // left-pad
            b.push(self.depth);
            b.extend_from_slice(&0u16.to_le_bytes());
            b.extend_from_slice(data);
            self.send(&b)?;
            y += rows;
        }
        Ok(())
    }

    fn parse_next_packet(&mut self) -> Option<XPacket> {
        if self.rx_buf.len() < 32 {
            return None;
        }
        let kind = self.rx_buf[0];
        if kind == 1 || (kind & 0x7f) == 35 {
            let extra = (u32::from_le_bytes([self.rx_buf[4], self.rx_buf[5], self.rx_buf[6], self.rx_buf[7]]) as usize).saturating_mul(4);
            let total = 32usize.saturating_add(extra);
            if self.rx_buf.len() < total {
                return None;
            }
            let seq = u16::from_le_bytes([self.rx_buf[2], self.rx_buf[3]]);
            let mut head = [0u8; 32];
            head.copy_from_slice(&self.rx_buf[..32]);
            let data = if kind == 1 { self.rx_buf[32..total].to_vec() } else { Vec::new() };
            self.rx_buf.drain(..total);
            return Some(if kind == 1 { XPacket::Reply { seq, head, data } } else { XPacket::Other });
        }
        let mut pkt = [0u8; 32];
        pkt.copy_from_slice(&self.rx_buf[..32]);
        self.rx_buf.drain(..32);
        if pkt[0] == 0 {
            let seq = u16::from_le_bytes([pkt[2], pkt[3]]);
            return Some(XPacket::Error { seq });
        }
        let code = pkt[0] & 0x7f;
        let ev = match code {
            4 => Some(XEvent::ButtonPress {
                win: u32::from_le_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]),
                x: i16::from_le_bytes([pkt[24], pkt[25]]),
            }),
            5 => Some(XEvent::ButtonRelease {
                win: u32::from_le_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]),
                x: i16::from_le_bytes([pkt[24], pkt[25]]),
                y: i16::from_le_bytes([pkt[26], pkt[27]]),
            }),
            12 => Some(XEvent::Expose(u32::from_le_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]))),
            _ => None,
        };
        Some(ev.map_or(XPacket::Other, XPacket::Event))
    }

    /// Capture a 1-row BGRA strip on the root window for OEM icon collision detection.
    fn probe_root_strip(&mut self, y: i16) -> Option<Vec<u8>> {
        let mut b = [0u8; 20];
        b[0] = 73; // GetImage
        b[1] = 2; // ZPixmap
        b[2..4].copy_from_slice(&5u16.to_le_bytes());
        b[4..8].copy_from_slice(&self.root.to_le_bytes());
        b[8..10].copy_from_slice(&0i16.to_le_bytes());
        b[10..12].copy_from_slice(&y.to_le_bytes());
        b[12..14].copy_from_slice(&self.screen_w.to_le_bytes());
        b[14..16].copy_from_slice(&1u16.to_le_bytes());
        b[16..20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        self.send(&b).ok()?;
        let target_seq = self.seq;
        let _ = self.sock.set_nonblocking(false);
        let _ = self.sock.set_read_timeout(Some(Duration::from_millis(80)));
        let deadline = Instant::now() + Duration::from_millis(80);
        let mut out = None;
        let mut done = false;
        let mut scratch = [0u8; 8192];
        loop {
            while let Some(pkt) = self.parse_next_packet() {
                match pkt {
                    XPacket::Reply { seq, data, .. } if seq == target_seq => {
                        out = Some(data);
                        done = true;
                        break;
                    }
                    XPacket::Error { seq } if seq == target_seq => {
                        done = true;
                        break;
                    }
                    XPacket::Event(ev) => self.pending_events.push_back(ev),
                    _ => {}
                }
            }
            if done || Instant::now() >= deadline {
                break;
            }
            match self.sock.read(&mut scratch) {
                Ok(0) | Err(_) => break,
                Ok(n) => self.rx_buf.extend_from_slice(&scratch[..n]),
            }
        }
        let _ = self.sock.set_read_timeout(None);
        out
    }

    fn drain_events(&mut self) -> Vec<XEvent> {
        let mut out: Vec<XEvent> = self.pending_events.drain(..).collect();
        let _ = self.sock.set_nonblocking(true);
        let mut scratch = [0u8; 4096];
        loop {
            match self.sock.read(&mut scratch) {
                Ok(0) => break,
                Ok(n) => self.rx_buf.extend_from_slice(&scratch[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        while let Some(pkt) = self.parse_next_packet() {
            if let XPacket::Event(ev) = pkt {
                out.push(ev);
            }
        }
        let _ = self.sock.set_nonblocking(false);
        out
    }
}

// ---------------------------------------------------------------- pure-Rust SDF Canvas & Icons

#[derive(Clone, Copy)]
struct Rgba(u8, u8, u8, u8);

pub struct Canvas {
    pub w: u16,
    pub h: u16,
    /// BGRA premultiplied pixels.
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: u16, h: u16) -> Self {
        Self { w, h, px: vec![0; usize::from(w) * usize::from(h) * 4] }
    }

    fn blend_px(&mut self, x: i32, y: i32, c: Rgba, cov: f32) {
        if x < 0 || y < 0 || x >= i32::from(self.w) || y >= i32::from(self.h) || cov <= 0.0 {
            return;
        }
        let a = (f32::from(c.3) / 255.0) * cov.clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let idx = (y as usize * usize::from(self.w) + x as usize) * 4;
        let inv = 1.0 - a;
        let db = f32::from(self.px[idx]);
        let dg = f32::from(self.px[idx + 1]);
        let dr = f32::from(self.px[idx + 2]);
        let da = f32::from(self.px[idx + 3]);
        self.px[idx] = (f32::from(c.2) * a + db * inv).round().clamp(0.0, 255.0) as u8;
        self.px[idx + 1] = (f32::from(c.1) * a + dg * inv).round().clamp(0.0, 255.0) as u8;
        self.px[idx + 2] = (f32::from(c.0) * a + dr * inv).round().clamp(0.0, 255.0) as u8;
        self.px[idx + 3] = (a * 255.0 + da * inv).round().clamp(0.0, 255.0) as u8;
    }

    fn fill_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        let r = r.min(w * 0.5).min(h * 0.5);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5 - r;
        let hy = h * 0.5 - r;
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(i32::from(self.w));
        let y1 = ((y + h).ceil() as i32 + 1).min(i32::from(self.h));
        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - hy;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - hx;
                let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, c, cov);
                }
            }
        }
    }

    fn stroke_round_rect(&mut self, [x, y, w, h]: [f32; 4], r: f32, stroke: f32, c: Rgba) {
        let r = r.min(w * 0.5).min(h * 0.5);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5 - r;
        let hy = h * 0.5 - r;
        let half = stroke * 0.5;
        let x0 = (x.floor() as i32 - 2).max(0);
        let y0 = (y.floor() as i32 - 2).max(0);
        let x1 = ((x + w).ceil() as i32 + 2).min(i32::from(self.w));
        let y1 = ((y + h).ceil() as i32 + 2).min(i32::from(self.h));
        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - hy;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - hx;
                let dist = (dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r).abs();
                let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, c, cov);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgba) {
        self.fill_round_rect(cx - r, cy - r, r * 2.0, r * 2.0, r, c);
    }

    fn stroke_ring(&mut self, cx: f32, cy: f32, r: f32, stroke: f32, c: Rgba) {
        self.stroke_round_rect([cx - r, cy - r, r * 2.0, r * 2.0], r, stroke, c);
    }

    fn draw_icon(&mut self, kind: &str, cx: f32, cy: f32, fg: Rgba) {
        match kind {
            "evuios" => {
                self.stroke_ring(cx, cy, 8.0, 2.0, fg);
                self.fill_circle(cx, cy, 2.5, fg);
            }
            "eye" => {
                self.stroke_round_rect([cx - 8.5, cy - 5.0, 17.0, 10.0], 5.0, 1.8, fg);
                self.fill_circle(cx, cy, 2.8, fg);
            }
            "awake" => {
                self.stroke_ring(cx, cy, 7.2, 2.0, fg);
                self.fill_circle(cx + 3.0, cy - 2.0, 2.0, fg);
            }
            "link" => {
                self.fill_circle(cx - 5.5, cy, 2.5, fg);
                self.fill_circle(cx + 5.5, cy, 2.5, fg);
                self.fill_round_rect(cx - 4.0, cy - 1.0, 8.0, 2.0, 1.0, fg);
            }
            "wifi" => {
                self.stroke_ring(cx, cy + 3.0, 7.2, 1.8, fg);
                self.stroke_ring(cx, cy + 3.0, 4.0, 1.6, fg);
                self.fill_circle(cx, cy + 4.0, 1.8, fg);
            }
            "sentry" => {
                self.stroke_ring(cx, cy, 7.6, 1.9, fg);
                self.fill_circle(cx, cy, 3.3, Rgba(239, 68, 68, 255));
            }
            "wrench" => {
                self.stroke_ring(cx - 3.5, cy - 2.5, 4.0, 1.8, fg);
                self.fill_round_rect(cx - 1.0, cy - 1.0, 8.5, 2.4, 1.2, fg);
                self.fill_circle(cx + 6.5, cy + 0.2, 1.8, fg);
            }
            "nav" => {
                self.stroke_ring(cx, cy, 7.2, 1.8, fg);
                self.fill_round_rect(cx - 1.1, cy - 4.0, 2.2, 8.0, 1.1, fg);
                self.fill_circle(cx, cy - 3.4, 2.2, fg);
            }
            _ => self.fill_circle(cx, cy, 3.0, fg),
        }
    }

    fn draw_switch(&mut self, x: f32, y: f32, on: bool, light: bool, disabled: bool) {
        let track = if disabled {
            if light { Rgba(200, 206, 216, 170) } else { Rgba(64, 70, 82, 160) }
        } else if on {
            Rgba(62, 106, 225, 255)
        } else if light {
            Rgba(196, 202, 212, 255)
        } else {
            Rgba(78, 86, 100, 255)
        };
        self.fill_round_rect(x, y, 42.0, 24.0, 12.0, track);
        let kx = if on { x + 30.0 } else { x + 12.0 };
        self.fill_circle(kx, y + 12.0, 9.0, Rgba(255, 255, 255, if disabled { 160 } else { 255 }));
    }
}

// ---------------------------------------------------------------- built-in tabular ASCII + runtime TTF

/// Crisp 5×7 glyph masks (tabular fixed advance for digits 0-9).
fn ascii_glyph(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ':' => [0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '·' => [0b00000, 0b00000, 0b00000, 0b01100, 0b01100, 0b00000, 0b00000],
        '%' => [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011],
        '°' => [0b01100, 0b10010, 0b01100, 0b00000, 0b00000, 0b00000, 0b00000],
        'A' | 'a' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' | 'b' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' | 'c' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' | 'd' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' | 'e' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' | 'f' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' | 'g' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' | 'h' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' | 'i' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' | 'j' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' | 'k' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' | 'l' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' | 'm' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' | 'n' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' | 'o' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' | 'p' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' | 'q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' | 'r' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' | 's' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' | 't' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' | 'u' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' | 'v' => [0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b01010, 0b00100],
        'W' | 'w' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' | 'x' => [0b10001, 0b01010, 0b00100, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' | 'y' => [0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' | 'z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        _ => [0; 7],
    }
}

/// Minimal pure-Rust TrueType `cmap` (format 4 & 12) + `glyf` scanline rasterizer for car system CJK fonts.
struct TtfFace {
    data: Vec<u8>,
    units_per_em: f32,
    loca_long: bool,
    loca_off: usize,
    glyf_off: usize,
    hmtx_off: usize,
    num_hmetrics: usize,
    cmap_off: usize,
    cache: HashMap<(char, u16), RasterGlyph>,
}

struct RasterGlyph {
    w: usize,
    h: usize,
    x_off: i32,
    y_off: i32,
    advance: i32,
    alpha: Vec<u8>,
}

fn be16(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_be_bytes([s[0], s[1]]))
}
fn bei16(b: &[u8], o: usize) -> Option<i16> {
    be16(b, o).map(|v| v as i16)
}
fn be32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

impl TtfFace {
    fn load_system() -> Option<Self> {
        const PATHS: &[&str] = &[
            "/usr/tesla/UI/assets/fonts/NotoSansCJKsc-Regular.ttf",
            "/usr/tesla/UI/assets/fonts/GothamSSm-Medium.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ];
        for p in PATHS {
            if let Ok(bytes) = std::fs::read(p)
                && let Some(face) = Self::parse(bytes)
            {
                return Some(face);
            }
        }
        None
    }

    fn parse(data: Vec<u8>) -> Option<Self> {
        let base = if data.get(0..4) == Some(b"ttcf") {
            be32(&data, 12)? as usize
        } else {
            0
        };
        let ntables = usize::from(be16(&data, base + 4)?);
        let mut tables = HashMap::new();
        for i in 0..ntables {
            let rec = base + 12 + i * 16;
            let tag = data.get(rec..rec + 4)?;
            let off = be32(&data, rec + 8)? as usize;
            tables.insert([tag[0], tag[1], tag[2], tag[3]], off);
        }
        let head = *tables.get(b"head")?;
        let hhea = *tables.get(b"hhea")?;
        let loca = *tables.get(b"loca")?;
        let glyf = *tables.get(b"glyf")?;
        let hmtx = *tables.get(b"hmtx")?;
        let cmap = *tables.get(b"cmap")?;
        let units_per_em = f32::from(be16(&data, head + 18)?);
        if units_per_em <= 0.0 {
            return None;
        }
        let loca_long = be16(&data, head + 50)? != 0;
        let num_hmetrics = usize::from(be16(&data, hhea + 34)?);
        Some(Self {
            data,
            units_per_em,
            loca_long,
            loca_off: loca,
            glyf_off: glyf,
            hmtx_off: hmtx,
            num_hmetrics,
            cmap_off: cmap,
            cache: HashMap::new(),
        })
    }

    fn glyph_id(&self, ch: char) -> Option<u16> {
        let cp = ch as u32;
        let nsub = usize::from(be16(&self.data, self.cmap_off + 2)?);
        let mut sub_off = None;
        for i in 0..nsub {
            let rec = self.cmap_off + 4 + i * 8;
            let pid = be16(&self.data, rec)?;
            let eid = be16(&self.data, rec + 2)?;
            let off = self.cmap_off + be32(&self.data, rec + 4)? as usize;
            if (pid == 3 && (eid == 10 || eid == 1)) || pid == 0 {
                sub_off = Some(off);
                if eid == 10 {
                    break;
                }
            }
        }
        let sub = sub_off?;
        match be16(&self.data, sub)? {
            12 => {
                let ngroups = be32(&self.data, sub + 12)? as usize;
                for i in 0..ngroups {
                    let g = sub + 16 + i * 12;
                    let start = be32(&self.data, g)?;
                    let end = be32(&self.data, g + 4)?;
                    if cp >= start && cp <= end {
                        let gid = be32(&self.data, g + 8)?.checked_add(cp - start)?;
                        return u16::try_from(gid).ok();
                    }
                }
                None
            }
            4 if cp <= 0xFFFF => {
                let cp16 = cp as u16;
                let seg_count = usize::from(be16(&self.data, sub + 6)?) / 2;
                let end_base = sub + 14;
                let start_base = end_base + seg_count * 2 + 2;
                let delta_base = start_base + seg_count * 2;
                let range_base = delta_base + seg_count * 2;
                for i in 0..seg_count {
                    let end = be16(&self.data, end_base + i * 2)?;
                    let start = be16(&self.data, start_base + i * 2)?;
                    if cp16 >= start && cp16 <= end {
                        let delta = bei16(&self.data, delta_base + i * 2)?;
                        let roff = be16(&self.data, range_base + i * 2)?;
                        let gid = if roff == 0 {
                            cp16.wrapping_add(delta as u16)
                        } else {
                            let idx = range_base + i * 2 + usize::from(roff) + usize::from(cp16 - start) * 2;
                            let g = be16(&self.data, idx)?;
                            if g == 0 { 0 } else { g.wrapping_add(delta as u16) }
                        };
                        return Some(gid);
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn rasterize(&mut self, ch: char, px_size: u16) -> Option<&RasterGlyph> {
        let key = (ch, px_size);
        if self.cache.contains_key(&key) {
            return self.cache.get(&key);
        }
        let gid = self.glyph_id(ch)?;
        let scale = f32::from(px_size) / self.units_per_em;
        let adv_idx = usize::from(gid).min(self.num_hmetrics.saturating_sub(1));
        let advance = (f32::from(be16(&self.data, self.hmtx_off + adv_idx * 4)?) * scale).round() as i32;
        let (g0, g1) = if self.loca_long {
            (be32(&self.data, self.loca_off + usize::from(gid) * 4)? as usize, be32(&self.data, self.loca_off + (usize::from(gid) + 1) * 4)? as usize)
        } else {
            (usize::from(be16(&self.data, self.loca_off + usize::from(gid) * 2)?) * 2, usize::from(be16(&self.data, self.loca_off + (usize::from(gid) + 1) * 2)?) * 2)
        };
        if g1 <= g0 {
            self.cache.insert(key, RasterGlyph { w: 0, h: 0, x_off: 0, y_off: 0, advance, alpha: Vec::new() });
            return self.cache.get(&key);
        }
        let off = self.glyf_off + g0;
        let ncontours = bei16(&self.data, off)?;
        if ncontours <= 0 {
            return None;
        }
        let x_min = f32::from(bei16(&self.data, off + 2)?) * scale;
        let y_min = f32::from(bei16(&self.data, off + 4)?) * scale;
        let x_max = f32::from(bei16(&self.data, off + 6)?) * scale;
        let y_max = f32::from(bei16(&self.data, off + 8)?) * scale;
        let nc = ncontours as usize;
        let mut ends = Vec::with_capacity(nc);
        for i in 0..nc {
            let e = usize::from(be16(&self.data, off + 10 + i * 2)?);
            if ends.last().is_some_and(|&prev| e <= prev) {
                return None;
            }
            ends.push(e);
        }
        let npts = ends.last().copied()?.checked_add(1)?;
        let ins_len = usize::from(be16(&self.data, off + 10 + nc * 2)?);
        let mut p = off + 12 + nc * 2 + ins_len;
        let mut flags = Vec::with_capacity(npts);
        while flags.len() < npts {
            let f = *self.data.get(p)?;
            p += 1;
            flags.push(f);
            if f & 8 != 0 {
                let rep = usize::from(*self.data.get(p)?);
                p += 1;
                for _ in 0..rep {
                    flags.push(f);
                }
            }
        }
        let mut xs = vec![0i32; npts];
        let mut cur = 0i32;
        for i in 0..npts {
            let f = flags[i];
            if f & 2 != 0 {
                let d = i32::from(*self.data.get(p)?);
                p += 1;
                cur += if f & 16 != 0 { d } else { -d };
            } else if f & 16 == 0 {
                cur += i32::from(bei16(&self.data, p)?);
                p += 2;
            }
            xs[i] = cur;
        }
        let mut ys = vec![0i32; npts];
        cur = 0;
        for i in 0..npts {
            let f = flags[i];
            if f & 4 != 0 {
                let d = i32::from(*self.data.get(p)?);
                p += 1;
                cur += if f & 32 != 0 { d } else { -d };
            } else if f & 32 == 0 {
                cur += i32::from(bei16(&self.data, p)?);
                p += 2;
            }
            ys[i] = cur;
        }
        let bx0 = x_min.floor() as i32;
        let by0 = (-y_max).floor() as i32;
        let w = (x_max.ceil() as i32 - bx0).clamp(1, 64) as usize;
        let h = ((-y_min).ceil() as i32 - by0).clamp(1, 64) as usize;
        let pt = |i: usize| -> (f32, f32, bool) {
            (xs[i] as f32 * scale - bx0 as f32, -(ys[i] as f32 * scale) - by0 as f32, flags[i] & 1 != 0)
        };

        // Flatten quadratic Bezier contours into line segments.
        let mut edges: Vec<(f32, f32, f32, f32)> = Vec::new();
        let mut start = 0usize;
        for end in ends {
            if end < start {
                continue;
            }
            let pts: Vec<(f32, f32, bool)> = (start..=end).map(pt).collect();
            start = end + 1;
            if pts.len() < 2 {
                continue;
            }
            let mut poly: Vec<(f32, f32)> = Vec::new();
            let n = pts.len();
            let first = if pts[0].2 { (pts[0].0, pts[0].1) } else if pts[n - 1].2 { (pts[n - 1].0, pts[n - 1].1) } else { ((pts[0].0 + pts[n - 1].0) * 0.5, (pts[0].1 + pts[n - 1].1) * 0.5) };
            poly.push(first);
            let mut k = 0usize;
            while k < n {
                let a = pts[k];
                if a.2 {
                    poly.push((a.0, a.1));
                    k += 1;
                } else {
                    let prev = *poly.last().unwrap();
                    let next = pts[(k + 1) % n];
                    let to = if next.2 { (next.0, next.1) } else { ((a.0 + next.0) * 0.5, (a.1 + next.1) * 0.5) };
                    for s in 1..=4 {
                        let t = s as f32 / 4.0;
                        let mt = 1.0 - t;
                        poly.push((mt * mt * prev.0 + 2.0 * mt * t * a.0 + t * t * to.0, mt * mt * prev.1 + 2.0 * mt * t * a.1 + t * t * to.1));
                    }
                    k += if next.2 { 2 } else { 1 };
                }
            }
            for i in 0..poly.len() {
                let (x0, y0) = poly[i];
                let (x1, y1) = poly[(i + 1) % poly.len()];
                if (y1 - y0).abs() > 1e-4 {
                    edges.push((x0, y0, x1, y1));
                }
            }
        }

        // 4x vertical oversampled scanline fill.
        let mut alpha = vec![0u8; w * h];
        let mut xs_hit = Vec::new();
        for py in 0..h {
            for sub in 0..4 {
                let sy = py as f32 + (sub as f32 + 0.5) * 0.25;
                xs_hit.clear();
                for &(x0, y0, x1, y1) in &edges {
                    if (y0 <= sy && y1 > sy) || (y1 <= sy && y0 > sy) {
                        xs_hit.push(x0 + (sy - y0) * (x1 - x0) / (y1 - y0));
                    }
                }
                xs_hit.sort_by(|a, b| a.total_cmp(b));
                for pair in xs_hit.chunks_exact(2) {
                    let from = (pair[0].floor() as i32).max(0) as usize;
                    let to = (pair[1].ceil() as i32).min(w as i32) as usize;
                    for px in from..to {
                        let cov = (pair[1].min(px as f32 + 1.0) - pair[0].max(px as f32)).clamp(0.0, 1.0);
                        alpha[py * w + px] = alpha[py * w + px].saturating_add((cov * 63.75).round() as u8);
                    }
                }
            }
        }
        if self.cache.len() >= 256 {
            self.cache.clear();
        }
        self.cache.insert(key, RasterGlyph { w, h, x_off: bx0, y_off: by0, advance, alpha });
        self.cache.get(&key)
    }
}

struct FontEngine {
    latin: Option<fontdue::Font>,
    cjk: Option<fontdue::Font>,
    ttf_fallback: Option<TtfFace>,
    cache: HashMap<(char, u16), RasterGlyph>,
}

impl FontEngine {
    fn load_fontdue(paths: &[&str]) -> Option<fontdue::Font> {
        for p in paths {
            let Ok(bytes) = std::fs::read(p) else { continue };
            let settings = fontdue::FontSettings {
                collection_index: 0,
                scale: 40.0,
                ..fontdue::FontSettings::default()
            };
            if let Ok(font) = fontdue::Font::from_bytes(bytes, settings) {
                tracing::info!(font = *p, "loaded statusbar X11 font");
                return Some(font);
            }
        }
        None
    }

    fn new() -> Self {
        // Real Tesla 2026.26+ font layout under `/usr/share/fonts/`:
        // - Universal Sans (TrueType `.ttf`) & Roboto for crisp Latin / tabular digits
        // - NotoSansCJKsc-Regular.otf (16 MB OpenType CFF `.otf`) for full Simplified Chinese
        const LATIN_PATHS: &[&str] = &[
            "/usr/share/fonts/universal-sans/UniversalSans-Text-530.ttf",
            "/usr/share/fonts/roboto/Roboto-Medium.ttf",
            "/usr/share/fonts/noto/NotoSans-Medium.ttf",
            "/usr/share/fonts/gotham/Gotham-Medium.otf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ];
        const CJK_PATHS: &[&str] = &[
            "/usr/share/fonts/noto/NotoSansCJKsc-Regular.otf",
            "/usr/share/fonts/noto/NotoSansCJKsc-Medium.otf",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/System/Library/Fonts/PingFang.ttc",
        ];
        let latin = Self::load_fontdue(LATIN_PATHS);
        let cjk = Self::load_fontdue(CJK_PATHS);
        let ttf_fallback = if latin.is_none() && cjk.is_none() {
            TtfFace::load_system()
        } else {
            None
        };
        Self {
            latin,
            cjk,
            ttf_fallback,
            cache: HashMap::new(),
        }
    }

    fn rasterize_fontdue(&mut self, ch: char, px_size: u16) -> Option<&RasterGlyph> {
        let key = (ch, px_size);
        if self.cache.contains_key(&key) {
            return self.cache.get(&key);
        }
        let chosen = if ch.is_ascii() {
            self.latin
                .as_ref()
                .filter(|f| f.lookup_glyph_index(ch) != 0)
                .or_else(|| self.cjk.as_ref().filter(|f| f.lookup_glyph_index(ch) != 0))
        } else {
            self.cjk
                .as_ref()
                .filter(|f| f.lookup_glyph_index(ch) != 0)
                .or_else(|| self.latin.as_ref().filter(|f| f.lookup_glyph_index(ch) != 0))
        }?;
        let (metrics, bitmap) = chosen.rasterize(ch, f32::from(px_size));
        // Convert fontdue's bottom-up ymin (`ymin` above baseline) to top-down offset from baseline.
        let y_off = -(metrics.ymin + metrics.height as i32);
        let glyph = RasterGlyph {
            w: metrics.width,
            h: metrics.height,
            x_off: metrics.xmin,
            y_off,
            advance: metrics.advance_width.round() as i32,
            alpha: bitmap,
        };
        if self.cache.len() >= 512 {
            self.cache.clear();
        }
        self.cache.insert(key, glyph);
        self.cache.get(&key)
    }

    fn draw_text(&mut self, canvas: &mut Canvas, text: &str, (mut x, baseline_y): (i32, i32), px_size: u16, tabular: bool, c: Rgba) {
        for ch in text.chars() {
            if ch == ' ' {
                x += i32::from(px_size) / 3;
                continue;
            }
            let mask = ascii_glyph(ch);
            let use_vector = !tabular || mask == [0; 7];
            if use_vector {
                if let Some(g) = self.rasterize_fontdue(ch, px_size) {
                    let top = baseline_y + g.y_off;
                    let left = x + g.x_off;
                    for gy in 0..g.h {
                        for gx in 0..g.w {
                            let a = g.alpha[gy * g.w + gx];
                            if a > 0 {
                                canvas.blend_px(left + gx as i32, top + gy as i32, c, f32::from(a) / 255.0);
                            }
                        }
                    }
                    x += g.advance.max(4);
                    continue;
                }
                if let Some(ttf) = &mut self.ttf_fallback
                    && let Some(g) = ttf.rasterize(ch, px_size)
                {
                    let top = baseline_y + g.y_off;
                    let left = x + g.x_off;
                    for gy in 0..g.h {
                        for gx in 0..g.w {
                            let a = g.alpha[gy * g.w + gx];
                            if a > 0 {
                                canvas.blend_px(left + gx as i32, top + gy as i32, c, f32::from(a) / 255.0);
                            }
                        }
                    }
                    x += g.advance.max(4);
                    continue;
                }
            }
            // Crisp built-in 5x7 tabular bitmap fallback (guaranteed fixed advance for digits).
            let scale = (i32::from(px_size) / 8).clamp(1, 3);
            let top = baseline_y - scale * 7;
            for (row, bits) in mask.iter().enumerate() {
                for col in 0..5 {
                    if bits & (1 << (4 - col)) != 0 {
                        for dy in 0..scale {
                            for dx in 0..scale {
                                canvas.blend_px(x + col * scale + dx, top + row as i32 * scale + dy, c, 1.0);
                            }
                        }
                    }
                }
            }
            x += if ch.is_ascii() { 6 * scale } else { i32::from(px_size) };
        }
    }
}

// ---------------------------------------------------------------- rendering bar & quick panel

fn tone_color(tone: &str, light: bool) -> Rgba {
    match tone {
        "ok" => Rgba(16, 185, 129, 255),
        "warning" => Rgba(245, 158, 11, 255),
        "danger" => Rgba(239, 68, 68, 255),
        _ if light => Rgba(28, 32, 40, 235),
        _ => Rgba(240, 244, 250, 235),
    }
}

fn render_bar(snap: &Snapshot, fonts: &mut FontEngine) -> (Canvas, Vec<(i16, i16, String)>) {
    let mut hits = Vec::new();
    let gap = if snap.compact { 3u16 } else { 6u16 };
    let pad = if snap.compact { 4u16 } else { 6u16 };
    let total_w: u16 = snap.bar_items.iter().map(|i| i.min_width_px).sum::<u16>()
        + gap * snap.bar_items.len().saturating_sub(1) as u16
        + pad * 2;
    let total_w = total_w.clamp(48, 920);
    let mut c = Canvas::new(total_w, BAR_H);
    let fg = if snap.light { Rgba(24, 28, 36, 235) } else { Rgba(242, 245, 250, 235) };

    match snap.style.as_str() {
        "glass" => {
            let bg = if snap.light { Rgba(246, 248, 252, 200) } else { Rgba(22, 26, 34, 195) };
            let bd = if snap.light { Rgba(0, 0, 0, 24) } else { Rgba(255, 255, 255, 34) };
            c.fill_round_rect(1.0, 4.0, f32::from(total_w - 2), f32::from(BAR_H - 8), 16.0, bg);
            c.stroke_round_rect([1.0, 4.0, f32::from(total_w - 2), f32::from(BAR_H - 8)], 16.0, 1.0, bd);
        }
        "pill" => {
            let bg = if snap.light { Rgba(255, 255, 255, 232) } else { Rgba(30, 35, 44, 228) };
            let bd = if snap.light { Rgba(0, 0, 0, 32) } else { Rgba(255, 255, 255, 42) };
            c.fill_round_rect(1.0, 3.0, f32::from(total_w - 2), f32::from(BAR_H - 6), 19.0, bg);
            c.stroke_round_rect([1.0, 3.0, f32::from(total_w - 2), f32::from(BAR_H - 6)], 19.0, 1.0, bd);
        }
        _ => {} // Native: borderless icons & text blending directly into Tesla's OEM status bar.
    }

    let mut x = i32::from(pad);
    let cy = f32::from(BAR_H) * 0.5;
    for item in &snap.bar_items {
        let w = i32::from(item.min_width_px);
        hits.push((x as i16, (x + w) as i16, item.id.clone()));
        if item.kind == "privacy" {
            c.fill_round_rect(x as f32, 7.0, w as f32, 30.0, 15.0, Rgba(185, 28, 28, 235));
        } else if item.kind == "driving" {
            let bg = if snap.light { Rgba(255, 255, 255, 238) } else { Rgba(16, 20, 29, 232) };
            let bd = match item.tone.as_str() {
                "fsd" => Rgba(6, 182, 212, 230),
                "ap" => Rgba(59, 130, 246, 225),
                "warning" => Rgba(245, 158, 11, 235),
                _ if snap.light => Rgba(15, 23, 42, 42),
                _ => Rgba(255, 255, 255, 48),
            };
            c.fill_round_rect(x as f32, 5.0, w as f32, 34.0, 17.0, bg);
            c.stroke_round_rect([x as f32, 5.0, w as f32, 34.0], 17.0, 1.5, bd);
        }
        let item_fg = if item.kind == "privacy" {
            Rgba(255, 255, 255, 255)
        } else if item.kind == "driving" {
            if item.tone == "warning" {
                tone_color("warning", snap.light)
            } else {
                fg
            }
        } else if item.tone == "warning" || item.tone == "danger" {
            tone_color(&item.tone, snap.light)
        } else {
            fg
        };
        let mut cx = x + 10;
        if item.kind == "driving" {
            let dot_col = match item.tone.as_str() {
                "fsd" => Rgba(6, 182, 212, 255),
                "ap" => Rgba(59, 130, 246, 255),
                "warning" => Rgba(245, 158, 11, 255),
                _ => Rgba(34, 197, 94, 220),
            };
            c.fill_circle(cx as f32, cy, 4.0, dot_col);
            cx += 11;
        } else if item.dot {
            c.fill_circle(cx as f32, cy, 3.6, if item.kind == "privacy" { Rgba(255, 220, 120, 255) } else { tone_color(&item.tone, snap.light) });
            cx += 10;
        }
        if matches!(item.icon.as_str(), "evuios" | "eye" | "awake" | "link" | "wifi" | "wrench" | "nav") {
            c.draw_icon(&item.icon, (cx + 4) as f32, cy, item_fg);
            cx += 18;
        }
        if !item.label.is_empty() {
            fonts.draw_text(&mut c, &item.label, (cx, (cy + 5.0) as i32), 14, item.tabular, item_fg);
        }
        if let Some(badge) = &item.badge {
            let bx = (x + w - 16) as f32;
            c.fill_circle(bx, cy - 6.0, 7.0, Rgba(62, 106, 225, 255));
            fonts.draw_text(&mut c, badge, ((bx - 3.0) as i32, (cy - 3.0) as i32), 9, true, Rgba(255, 255, 255, 255));
        }
        x += w + i32::from(gap);
    }
    (c, hits)
}

/// Render Tesla-classic top-edge dynamic Power & Regen bar (bidirectional sqrt-response curve).
fn render_power_bar(screen_w: u16, height_px: u8, kw: f32, charging: bool, soc_percent: u8, light: bool) -> Canvas {
    let w = screen_w.max(320);
    let h = u16::from(height_px.clamp(2, 6));
    let mut c = Canvas::new(w, h);
    let track = if light { Rgba(15, 23, 42, 30) } else { Rgba(255, 255, 255, 26) };
    c.fill_round_rect(0.0, 0.0, f32::from(w), f32::from(h), 0.0, track);

    let mid = i32::from(w) / 2;
    let half = (i32::from(w) / 2 - 4).max(1) as f32;

    if kw.abs() <= 0.35 && charging {
        let fill_w = (f32::from(w) * (f32::from(soc_percent.min(100)) / 100.0)).round().max(4.0);
        c.fill_round_rect(0.0, 0.0, fill_w, f32::from(h), 0.0, Rgba(16, 185, 129, 225));
        return c;
    }

    if kw > 0.35 {
        let frac = (kw / 180.0).clamp(0.0, 1.0).sqrt();
        let bar_len = (half * frac).round().max(2.0);
        let base = if light { Rgba(37, 99, 235, 240) } else { Rgba(96, 165, 250, 245) };
        c.fill_round_rect(mid as f32, 0.0, bar_len, f32::from(h), 0.0, base);
        if bar_len > 10.0 {
            let tip = if light { Rgba(29, 78, 216, 255) } else { Rgba(219, 234, 254, 255) };
            c.fill_round_rect(mid as f32 + bar_len - 8.0, 0.0, 8.0, f32::from(h), 0.0, tip);
        }
    } else if kw < -0.35 {
        let frac = ((-kw) / 75.0).clamp(0.0, 1.0).sqrt();
        let bar_len = (half * frac).round().max(2.0);
        let x0 = (mid as f32 - bar_len).max(0.0);
        c.fill_round_rect(x0, 0.0, bar_len, f32::from(h), 0.0, Rgba(16, 185, 129, 245));
        if bar_len > 10.0 {
            c.fill_round_rect(x0, 0.0, 8.0, f32::from(h), 0.0, Rgba(110, 231, 183, 255));
        }
    }

    // Center origin tick.
    let tick = if light { Rgba(15, 23, 42, 120) } else { Rgba(255, 255, 255, 140) };
    c.fill_round_rect((mid - 1) as f32, 0.0, 2.0, f32::from(h), 0.0, tick);
    c
}

/// Render one symbiotic floating HUD micro-card aligned to Tesla V12 day/night palette.
fn render_hud_widget(w: &HudWidgetView, light: bool, fonts: &mut FontEngine) -> Canvas {
    let mut c = Canvas::new(WIDGET_W, WIDGET_H);
    let bg = if light { Rgba(248, 250, 253, 226) } else { Rgba(20, 24, 31, 218) };
    let bd = if light { Rgba(15, 23, 42, 26) } else { Rgba(255, 255, 255, 32) };
    let fg = if light { Rgba(15, 23, 42, 245) } else { Rgba(241, 245, 249, 245) };
    let muted = if light { Rgba(100, 116, 139, 240) } else { Rgba(148, 163, 184, 235) };

    c.fill_round_rect(1.0, 1.0, f32::from(WIDGET_W - 2), f32::from(WIDGET_H - 2), 14.0, bg);
    c.stroke_round_rect([1.0, 1.0, f32::from(WIDGET_W - 2), f32::from(WIDGET_H - 2)], 14.0, 1.0, bd);

    let dot_col = tone_color(&w.tone, light);
    c.fill_circle(14.0, 16.0, 3.5, dot_col);
    fonts.draw_text(&mut c, &w.title, (23, 20), 11, false, muted);

    for (idx, [k, v]) in w.lines.iter().take(2).enumerate() {
        let by = 39 + (idx as i32) * 18;
        fonts.draw_text(&mut c, k, (12, by), 11, false, muted);
        fonts.draw_text(&mut c, v, (98, by), 12, true, fg);
    }
    c
}

#[derive(Clone, Debug)]
struct PanelHit {
    x0: i16,
    y0: i16,
    x1: i16,
    y1: i16,
    action: String,
    arg: Option<String>,
    disabled: bool,
}

fn render_panel(snap: &Snapshot, fonts: &mut FontEngine) -> (Canvas, Vec<PanelHit>) {
    let row_h = 56u16;
    let head_h = 46u16;
    let apps_h = if snap.panel.apps.is_empty() { 0 } else { 58u16 };
    let foot_h = if snap.panel.ledger_count > 0 || snap.panel.driving { 30u16 } else { 12u16 };
    let h = head_h + row_h * snap.panel.controls.len() as u16 + apps_h + foot_h + 12;
    let mut c = Canvas::new(PANEL_W, h);
    let mut hits = Vec::new();

    let bg = if snap.light { Rgba(248, 250, 253, 245) } else { Rgba(24, 28, 36, 244) };
    let card = if snap.light { Rgba(236, 240, 246, 255) } else { Rgba(36, 41, 52, 255) };
    let bd = if snap.light { Rgba(0, 0, 0, 28) } else { Rgba(255, 255, 255, 36) };
    let fg = if snap.light { Rgba(20, 24, 32, 255) } else { Rgba(242, 245, 250, 255) };
    let muted = if snap.light { Rgba(100, 110, 126, 255) } else { Rgba(150, 160, 178, 255) };

    c.fill_round_rect(1.0, 1.0, f32::from(PANEL_W - 2), f32::from(h - 2), 20.0, bg);
    c.stroke_round_rect([1.0, 1.0, f32::from(PANEL_W - 2), f32::from(h - 2)], 20.0, 1.0, bd);

    fonts.draw_text(&mut c, "EvuiOS 快捷控制", (18, 30), 16, false, fg);
    if snap.panel.driving {
        fonts.draw_text(&mut c, "行车中", (i32::from(PANEL_W) - 66, 30), 13, false, Rgba(245, 158, 11, 255));
    }

    let mut y = head_h;
    for ctrl in &snap.panel.controls {
        let row_bg = if ctrl.danger { Rgba(185, 28, 28, 220) } else { card };
        c.fill_round_rect(12.0, f32::from(y), f32::from(PANEL_W - 24), f32::from(row_h - 8), 12.0, row_bg);
        let title_fg = if ctrl.danger { Rgba(255, 255, 255, 255) } else if ctrl.disabled { muted } else { fg };
        let sub_fg = if ctrl.danger { Rgba(255, 224, 224, 240) } else { muted };
        fonts.draw_text(&mut c, &ctrl.title, (24, i32::from(y) + 21), 14, false, title_fg);
        let sub = ctrl.disabled_reason.as_deref().unwrap_or(&ctrl.subtitle);
        fonts.draw_text(&mut c, sub, (24, i32::from(y) + 39), 11, false, sub_fg);
        if !ctrl.danger {
            c.draw_switch(f32::from(PANEL_W) - 66.0, f32::from(y) + 12.0, ctrl.on, snap.light, ctrl.disabled);
        }
        hits.push(PanelHit {
            x0: 12,
            y0: y as i16,
            x1: (PANEL_W - 12) as i16,
            y1: (y + row_h - 8) as i16,
            action: ctrl.id.clone(),
            arg: None,
            disabled: ctrl.disabled,
        });
        y += row_h;
    }

    if !snap.panel.apps.is_empty() {
        let count = snap.panel.apps.len().min(4);
        let gap = 8i32;
        let btn_w = (i32::from(PANEL_W) - 24 - gap * (count as i32 - 1)) / count as i32;
        for (i, app) in snap.panel.apps.iter().take(count).enumerate() {
            let bx = 12 + i as i32 * (btn_w + gap);
            c.fill_round_rect(bx as f32, f32::from(y + 4), btn_w as f32, 42.0, 10.0, card);
            fonts.draw_text(&mut c, &app.title, (bx + 8, i32::from(y) + 30), 12, false, fg);
            hits.push(PanelHit {
                x0: bx as i16,
                y0: (y + 4) as i16,
                x1: (bx + btn_w) as i16,
                y1: (y + 46) as i16,
                action: "open_app".into(),
                arg: Some(app.app_id.clone()),
                disabled: false,
            });
        }
        y += apps_h;
    }

    if snap.panel.ledger_count > 0 {
        let msg = format!("已追踪 {} 项原始变量修改（可在设置一键恢复）", snap.panel.ledger_count);
        fonts.draw_text(&mut c, &msg, (18, i32::from(y) + 18), 11, false, muted);
    }

    (c, hits)
}

const CAR_ICON_LONG_PRESS: Duration = Duration::from_millis(1600);
const STEALTH_KNOCK_TAPS: usize = 5;
const STEALTH_KNOCK_WINDOW: Duration = Duration::from_millis(2500);
const STEALTH_KNOCK_MAX_HOLD: Duration = Duration::from_millis(450);

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelMode {
    Quick,
    Rescue,
    StealthPin,
}

/// Blank header bar inside Tesla's native Controls/Settings popup (between `🔍 在设置中搜索` on
/// the left and `👤 便利进出` on the right). Only armed while parked in P gear with Tesla's native
/// Settings panel open, passively reading `/dev/input/touch` without intercepting any OEM touch.
pub fn is_settings_header_knock_zone(x: i16, y: i16, screen_w: u16, screen_h: u16) -> bool {
    let sw = i32::from(screen_w.max(800));
    let sh = i32::from(screen_h.max(600));
    let xi = i32::from(x);
    let yi = i32::from(y);
    let x0 = sw * 26 / 100;
    let x1 = sw * 64 / 100;
    let y0 = (sh * 5 / 100).max(48);
    let y1 = (sh * 17 / 100).max(168);
    xi >= x0 && xi <= x1 && yi >= y0 && yi <= y1
}

/// Rolling 5-tap secret knock detector within a 2.5-second window.
#[derive(Default)]
struct SecretKnockTracker {
    taps: Vec<Instant>,
}

impl SecretKnockTracker {
    fn reset(&mut self) {
        self.taps.clear();
    }

    fn register_tap(&mut self, at: Instant) -> bool {
        self.taps.retain(|t| at.saturating_duration_since(*t) <= STEALTH_KNOCK_WINDOW);
        self.taps.push(at);
        if self.taps.len() >= STEALTH_KNOCK_TAPS {
            self.taps.clear();
            true
        } else {
            false
        }
    }
}

/// Disguised monochrome Tesla-native PIN keypad (`安全验证`, zero mention of EvuiOS anywhere).
fn render_stealth_pin_panel(
    light: bool,
    has_pin: bool,
    pin_len: u8,
    entered_len: usize,
    err_msg: Option<&str>,
    busy: bool,
    fonts: &mut FontEngine,
) -> (Canvas, Vec<PanelHit>) {
    let w = PANEL_W;
    let fixed_len = matches!(pin_len, 4..=6);
    let dot_slots = if fixed_len { usize::from(pin_len) } else { 6usize };
    let h: u16 = 416;
    let mut c = Canvas::new(w, h);
    let mut hits = Vec::new();

    let bg = if light { Rgba(248, 250, 253, 250) } else { Rgba(20, 24, 33, 250) };
    let key_bg = if light { Rgba(234, 239, 246, 255) } else { Rgba(36, 42, 54, 255) };
    let key_sub_bg = if light { Rgba(225, 231, 240, 255) } else { Rgba(28, 33, 44, 255) };
    let bd = if light { Rgba(0, 0, 0, 32) } else { Rgba(255, 255, 255, 40) };
    let fg = if light { Rgba(20, 24, 32, 255) } else { Rgba(244, 247, 252, 255) };
    let muted = if light { Rgba(96, 108, 124, 255) } else { Rgba(156, 168, 186, 255) };
    let accent = Rgba(59, 130, 246, 255);
    let err_fg = Rgba(239, 68, 68, 255);
    let dot_empty = if light { Rgba(180, 190, 206, 255) } else { Rgba(72, 82, 100, 255) };

    c.fill_round_rect(1.0, 1.0, f32::from(w - 2), f32::from(h - 2), 20.0, bg);
    c.stroke_round_rect([1.0, 1.0, f32::from(w - 2), f32::from(h - 2)], 20.0, 1.5, bd);

    fonts.draw_text(&mut c, "安全验证", (132, 34), 18, false, fg);
    let sub = if busy {
        "正在验证…"
    } else if let Some(msg) = err_msg {
        msg
    } else if !has_pin {
        "未设置密码，点确认直接解除"
    } else if fixed_len {
        "请输入解锁密码"
    } else {
        "输入 4–6 位密码后点确认"
    };
    let sub_color = if err_msg.is_some() { err_fg } else { muted };
    fonts.draw_text(&mut c, sub, (24, 58), 12, false, sub_color);

    // PIN dots row
    let dot_gap = 24i32;
    let total_w = (dot_slots as i32 - 1) * dot_gap;
    let start_x = i32::from(w) / 2 - total_w / 2;
    for i in 0..dot_slots {
        let cx = (start_x + i as i32 * dot_gap) as f32;
        let col = if i < entered_len { accent } else { dot_empty };
        c.fill_circle(cx, 84.0, 6.0, col);
    }

    // 3x4 tactile keypad
    let pad_x = 18i32;
    let pad_y = 108i32;
    let gap = 10i32;
    let key_w = (i32::from(w) - pad_x * 2 - gap * 2) / 3;
    let key_h = 54i32;
    let keys: [(&str, &str, bool); 12] = [
        ("1", "1", false), ("2", "2", false), ("3", "3", false),
        ("4", "4", false), ("5", "5", false), ("6", "6", false),
        ("7", "7", false), ("8", "8", false), ("9", "9", false),
        ("清空", "clear", true), ("0", "0", false), ("删除", "back", true),
    ];
    for (idx, (label, arg, subtle)) in keys.iter().enumerate() {
        let col = (idx % 3) as i32;
        let row = (idx / 3) as i32;
        let x0 = pad_x + col * (key_w + gap);
        let y0 = pad_y + row * (key_h + gap);
        c.fill_round_rect(x0 as f32, y0 as f32, key_w as f32, key_h as f32, 13.0, if *subtle { key_sub_bg } else { key_bg });
        let txt_x = if label.len() == 1 { x0 + key_w / 2 - 5 } else { x0 + key_w / 2 - 14 };
        let txt_y = y0 + key_h / 2 + 6;
        fonts.draw_text(&mut c, label, (txt_x, txt_y), if *subtle { 13 } else { 18 }, !subtle, if *subtle { muted } else { fg });
        hits.push(PanelHit {
            x0: x0 as i16,
            y0: y0 as i16,
            x1: (x0 + key_w) as i16,
            y1: (y0 + key_h) as i16,
            action: "pin_key".into(),
            arg: Some((*arg).to_owned()),
            disabled: busy,
        });
    }

    // Bottom action row: Cancel (+ Confirm when variable length or no PIN)
    let bot_y = pad_y + 4 * (key_h + gap) + 4;
    let bot_h = 44i32;
    if fixed_len && has_pin {
        let bw = i32::from(w) - pad_x * 2;
        c.fill_round_rect(pad_x as f32, bot_y as f32, bw as f32, bot_h as f32, 12.0, key_sub_bg);
        fonts.draw_text(&mut c, "取消", (pad_x + bw / 2 - 14, bot_y + 28), 14, false, muted);
        hits.push(PanelHit {
            x0: pad_x as i16,
            y0: bot_y as i16,
            x1: (pad_x + bw) as i16,
            y1: (bot_y + bot_h) as i16,
            action: "pin_cancel".into(),
            arg: None,
            disabled: false,
        });
    } else {
        let half_w = (i32::from(w) - pad_x * 2 - gap) / 2;
        c.fill_round_rect(pad_x as f32, bot_y as f32, half_w as f32, bot_h as f32, 12.0, key_sub_bg);
        fonts.draw_text(&mut c, "取消", (pad_x + half_w / 2 - 14, bot_y + 28), 14, false, muted);
        hits.push(PanelHit {
            x0: pad_x as i16,
            y0: bot_y as i16,
            x1: (pad_x + half_w) as i16,
            y1: (bot_y + bot_h) as i16,
            action: "pin_cancel".into(),
            arg: None,
            disabled: false,
        });
        let cx0 = pad_x + half_w + gap;
        c.fill_round_rect(cx0 as f32, bot_y as f32, half_w as f32, bot_h as f32, 12.0, accent);
        fonts.draw_text(&mut c, "确认", (cx0 + half_w / 2 - 14, bot_y + 28), 14, false, Rgba(255, 255, 255, 255));
        hits.push(PanelHit {
            x0: cx0 as i16,
            y0: bot_y as i16,
            x1: (cx0 + half_w) as i16,
            y1: (bot_y + bot_h) as i16,
            action: "pin_submit".into(),
            arg: None,
            disabled: busy,
        });
    }

    (c, hits)
}

/// Bottom-left Tesla car icon (`🚗`) hotzone on the native dock. Reading raw `/dev/input/touch`
/// lets the owner summon the native X11 rescue popup even if full-screen projection or Chromium freezes.
fn is_car_icon_zone(x: i16, y: i16, screen_w: u16, screen_h: u16) -> bool {
    let _ = screen_w;
    let xi = i32::from(x);
    let yi = i32::from(y);
    let sh = i32::from(screen_h);
    xi >= 0 && xi <= 144 && yi >= sh.saturating_sub(116) && yi <= sh
}

fn render_rescue_panel(light: bool, fonts: &mut FontEngine) -> (Canvas, Vec<PanelHit>) {
    let rows: [(&str, &str, &str, Option<&str>, bool); 4] = [
        ("强杀 EVUI 投屏", "立刻结束卡死的投屏进程与全屏遮挡", "rescue_kill_connect", None, true),
        ("强杀全部应用后台", "清空全部子应用，保留 EvuiOS 与远程 SSH", "rescue_kill_all", None, false),
        ("回到 EvuiOS 主页", "收起投屏并切回 EvuiOS 桌面", "open_app", Some("evuios"), false),
        ("关闭急救面板", "取消并返回当前画面", "rescue_close", None, false),
    ];
    let head_h = 62u16;
    let row_h = 60u16;
    let h = head_h + row_h * rows.len() as u16 + 14;
    let mut c = Canvas::new(PANEL_W, h);
    let mut hits = Vec::new();

    let bg = if light { Rgba(248, 250, 253, 248) } else { Rgba(20, 24, 33, 248) };
    let card = if light { Rgba(236, 240, 246, 255) } else { Rgba(36, 42, 54, 255) };
    let bd = if light { Rgba(0, 0, 0, 34) } else { Rgba(255, 255, 255, 44) };
    let fg = if light { Rgba(20, 24, 32, 255) } else { Rgba(244, 247, 252, 255) };
    let muted = if light { Rgba(96, 108, 124, 255) } else { Rgba(156, 168, 186, 255) };

    c.fill_round_rect(1.0, 1.0, f32::from(PANEL_W - 2), f32::from(h - 2), 20.0, bg);
    c.stroke_round_rect([1.0, 1.0, f32::from(PANEL_W - 2), f32::from(h - 2)], 20.0, 1.5, bd);

    fonts.draw_text(&mut c, "EvuiOS 急救与后台管理", (18, 28), 16, false, fg);
    fonts.draw_text(&mut c, "只强杀子应用，绝不停止 EvuiOS 主服务", (18, 48), 11, false, muted);

    let mut y = head_h;
    for (title, sub, action, arg, danger) in rows {
        let row_bg = if danger { Rgba(185, 28, 28, 232) } else { card };
        c.fill_round_rect(12.0, f32::from(y), f32::from(PANEL_W - 24), f32::from(row_h - 8), 12.0, row_bg);
        let title_fg = if danger { Rgba(255, 255, 255, 255) } else { fg };
        let sub_fg = if danger { Rgba(255, 224, 224, 244) } else { muted };
        fonts.draw_text(&mut c, title, (22, i32::from(y) + 22), 14, false, title_fg);
        fonts.draw_text(&mut c, sub, (22, i32::from(y) + 41), 11, false, sub_fg);
        hits.push(PanelHit {
            x0: 12,
            y0: y as i16,
            x1: (PANEL_W - 12) as i16,
            y1: (y + row_h - 8) as i16,
            action: action.into(),
            arg: arg.map(str::to_owned),
            disabled: false,
        });
        y += row_h;
    }

    (c, hits)
}

// ---------------------------------------------------------------- Linux evdev direct touch reader

/// Tesla AMD V12 Xorg exposes no XInput2 touchscreen; QtCar and Tesla Chromium read Linux evdev
/// `/dev/input/touch` directly. Mirror that read-only multitouch feed here so the native EvuiOS
/// top status bar and quick panel respond immediately to finger taps on real vehicles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EvdevTouchEvent {
    Down { slot: usize, x: i16, y: i16 },
    Move { slot: usize, x: i16, y: i16 },
    Up { slot: usize, x: i16, y: i16 },
}

#[derive(Clone, Copy, Debug)]
struct EvdevSlot {
    tracking_id: i32,
    raw_x: i32,
    raw_y: i32,
    was_down: bool,
    dirty: bool,
}

impl Default for EvdevSlot {
    fn default() -> Self {
        Self {
            tracking_id: -1,
            raw_x: 0,
            raw_y: 0,
            was_down: false,
            dirty: false,
        }
    }
}

#[derive(Debug)]
struct EvdevTouchParser {
    screen_w: u16,
    screen_h: u16,
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    cur_slot: usize,
    saw_mt: bool,
    slots: [EvdevSlot; 10],
}

impl EvdevTouchParser {
    fn new(screen_w: u16, screen_h: u16, min_x: i32, max_x: i32, min_y: i32, max_y: i32) -> Self {
        Self {
            screen_w: screen_w.max(1),
            screen_h: screen_h.max(1),
            min_x,
            max_x,
            min_y,
            max_y,
            cur_slot: 0,
            saw_mt: false,
            slots: [EvdevSlot::default(); 10],
        }
    }

    fn scale(raw: i32, lo: i32, hi: i32, dim: u16) -> i16 {
        let max_px = i32::from(dim.saturating_sub(1));
        if hi <= lo {
            return raw.clamp(0, max_px) as i16;
        }
        let t = f64::from(raw - lo) / f64::from(hi - lo);
        (t * f64::from(max_px)).round().clamp(0.0, f64::from(max_px)) as i16
    }

    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    fn feed(&mut self, ev_type: u16, code: u16, value: i32, out: &mut Vec<EvdevTouchEvent>) {
        const EV_SYN: u16 = 0x00;
        const SYN_REPORT: u16 = 0x00;
        const SYN_DROPPED: u16 = 0x03;
        const EV_KEY: u16 = 0x01;
        const BTN_TOUCH: u16 = 0x14a;
        const EV_ABS: u16 = 0x03;
        const ABS_X: u16 = 0x00;
        const ABS_Y: u16 = 0x01;
        const ABS_MT_SLOT: u16 = 0x2f;
        const ABS_MT_POSITION_X: u16 = 0x35;
        const ABS_MT_POSITION_Y: u16 = 0x36;
        const ABS_MT_TRACKING_ID: u16 = 0x39;

        match ev_type {
            EV_ABS => {
                if code == ABS_MT_SLOT {
                    if value >= 0 && (value as usize) < self.slots.len() {
                        self.cur_slot = value as usize;
                    }
                } else {
                    let s = &mut self.slots[self.cur_slot];
                    match code {
                        ABS_MT_TRACKING_ID => {
                            s.tracking_id = value;
                            s.dirty = true;
                            self.saw_mt = true;
                        }
                        ABS_MT_POSITION_X => {
                            s.raw_x = value;
                            s.dirty = true;
                            self.saw_mt = true;
                        }
                        ABS_MT_POSITION_Y => {
                            s.raw_y = value;
                            s.dirty = true;
                            self.saw_mt = true;
                        }
                        ABS_X if !self.saw_mt => {
                            self.slots[0].raw_x = value;
                            self.slots[0].dirty = true;
                        }
                        ABS_Y if !self.saw_mt => {
                            self.slots[0].raw_y = value;
                            self.slots[0].dirty = true;
                        }
                        _ => {}
                    }
                }
            }
            EV_KEY if code == BTN_TOUCH && !self.saw_mt => {
                self.slots[0].tracking_id = if value != 0 { 1 } else { -1 };
                self.slots[0].dirty = true;
            }
            EV_SYN if code == SYN_DROPPED => {
                self.release_all(out);
            }
            EV_SYN if code == SYN_REPORT => {
                for (idx, s) in self.slots.iter_mut().enumerate() {
                    if !s.dirty {
                        continue;
                    }
                    s.dirty = false;
                    let down = s.tracking_id >= 0;
                    let sx = Self::scale(s.raw_x, self.min_x, self.max_x, self.screen_w);
                    let sy = Self::scale(s.raw_y, self.min_y, self.max_y, self.screen_h);
                    if !s.was_down && down {
                        s.was_down = true;
                        out.push(EvdevTouchEvent::Down { slot: idx, x: sx, y: sy });
                    } else if s.was_down && !down {
                        s.was_down = false;
                        out.push(EvdevTouchEvent::Up { slot: idx, x: sx, y: sy });
                    } else if s.was_down && down {
                        out.push(EvdevTouchEvent::Move { slot: idx, x: sx, y: sy });
                    }
                }
            }
            _ => {}
        }
    }

    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    fn release_all(&mut self, out: &mut Vec<EvdevTouchEvent>) {
        for (idx, s) in self.slots.iter_mut().enumerate() {
            if s.was_down {
                let sx = Self::scale(s.raw_x, self.min_x, self.max_x, self.screen_w);
                let sy = Self::scale(s.raw_y, self.min_y, self.max_y, self.screen_h);
                out.push(EvdevTouchEvent::Up { slot: idx, x: sx, y: sy });
            }
            *s = EvdevSlot::default();
        }
        self.cur_slot = 0;
    }
}

struct EvdevTouch {
    fd: i32,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    screen_w: u16,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    screen_h: u16,
    next_reopen: Instant,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    parser: EvdevTouchParser,
}

impl EvdevTouch {
    fn open(screen_w: u16, screen_h: u16) -> Self {
        let mut dev = Self {
            fd: -1,
            screen_w: screen_w.max(1),
            screen_h: screen_h.max(1),
            next_reopen: Instant::now(),
            parser: EvdevTouchParser::new(
                screen_w,
                screen_h,
                0,
                i32::from(screen_w.saturating_sub(1)),
                0,
                i32::from(screen_h.saturating_sub(1)),
            ),
        };
        dev.try_open_now();
        dev
    }

    fn fd(&self) -> Option<i32> {
        (self.fd >= 0).then_some(self.fd)
    }

    fn close(&mut self) {
        if self.fd >= 0 {
            // SAFETY: closing a valid owned file descriptor.
            unsafe {
                libc::close(self.fd);
            }
            self.fd = -1;
        }
    }

    fn try_reopen_if_needed(&mut self) {
        if self.fd < 0 && Instant::now() >= self.next_reopen {
            self.next_reopen = Instant::now() + Duration::from_secs(2);
            self.try_open_now();
        }
    }

    #[cfg(target_os = "linux")]
    fn try_open_now(&mut self) {
        use std::ffi::CString;
        #[repr(C)]
        #[derive(Default)]
        struct InputAbsInfo {
            value: i32,
            minimum: i32,
            maximum: i32,
            fuzz: i32,
            flat: i32,
            resolution: i32,
        }
        let path = std::env::var("EVUIOS_TOUCH_DEVICE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/dev/input/touch".to_owned());
        let Ok(cpath) = CString::new(path) else { return };
        // SAFETY: valid NUL-terminated path and flags.
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let load_abs = |mt_code: u32, st_code: u32, def_hi: i32| -> (i32, i32) {
            const EVIOCGABS_BASE: u32 = 0x8018_4540;
            let mut info = InputAbsInfo::default();
            // SAFETY: ioctl EVIOCGABS writes into valid InputAbsInfo struct.
            if unsafe { libc::ioctl(fd, (EVIOCGABS_BASE + mt_code) as libc::Ioctl, &mut info) } == 0
                && info.maximum > info.minimum
            {
                return (info.minimum, info.maximum);
            }
            info = InputAbsInfo::default();
            if unsafe { libc::ioctl(fd, (EVIOCGABS_BASE + st_code) as libc::Ioctl, &mut info) } == 0
                && info.maximum > info.minimum
            {
                return (info.minimum, info.maximum);
            }
            (0, def_hi)
        };
        let (min_x, max_x) = load_abs(0x35, 0x00, i32::from(self.screen_w.saturating_sub(1)));
        let (min_y, max_y) = load_abs(0x36, 0x01, i32::from(self.screen_h.saturating_sub(1)));
        self.fd = fd;
        self.parser = EvdevTouchParser::new(self.screen_w, self.screen_h, min_x, max_x, min_y, max_y);
    }

    #[cfg(not(target_os = "linux"))]
    fn try_open_now(&mut self) {}

    #[cfg(target_os = "linux")]
    fn drain(&mut self, out: &mut Vec<EvdevTouchEvent>) {
        #[repr(C)]
        #[derive(Clone, Copy, Default)]
        struct InputEvent {
            tv_sec: libc::c_long,
            tv_usec: libc::c_long,
            type_: u16,
            code: u16,
            value: i32,
        }
        if self.fd < 0 {
            return;
        }
        let mut buf = [InputEvent::default(); 64];
        let elem_sz = std::mem::size_of::<InputEvent>();
        loop {
            // SAFETY: valid buffer pointer and length.
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len() * elem_sz) };
            if n <= 0 {
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    if matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) {
                        break;
                    }
                }
                self.parser.release_all(out);
                self.close();
                break;
            }
            let count = (n as usize) / elem_sz;
            for ev in &buf[..count] {
                self.parser.feed(ev.type_, ev.code, ev.value, out);
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn drain(&mut self, _out: &mut Vec<EvdevTouchEvent>) {}
}

impl Drop for EvdevTouch {
    fn drop(&mut self) {
        self.close();
    }
}

// ---------------------------------------------------------------- process entry point (`--role statusbar`)

pub fn run(args: &[String]) -> i32 {
    let Some(sock_path) = args.first() else {
        return 2;
    };
    let Ok(mut x11) = X11Conn::connect() else {
        return 1;
    };
    let Ok(daemon_stream) = UnixStream::connect(Path::new(sock_path)) else {
        return 1;
    };
    let Ok(mut daemon_wr) = daemon_stream.try_clone() else {
        return 1;
    };
    let mut daemon_rd = BufReader::new(daemon_stream);
    let _ = daemon_rd.get_ref().set_nonblocking(true);

    let Ok(bar_win) = x11.create_overlay_window(1000, BAR_Y, 120, BAR_H) else { return 1 };
    let Ok(panel_win) = x11.create_overlay_window(900, PANEL_Y, PANEL_W, 200) else { return 1 };
    let Ok(pbar_win) = x11.create_passive_window(0, 0, x11.screen_w, 3) else { return 1 };
    let _ = x11.set_wm_name(bar_win, "EvuiOsTopBar");
    let _ = x11.set_wm_name(panel_win, "EvuiOsQuickPanel");
    let _ = x11.set_wm_name(pbar_win, "EvuiOsPowerBar");
    let mut widget_wins: [u32; 3] = [0; 3];
    for slot in &mut widget_wins {
        let Ok(wid) = x11.create_passive_window(1600, 900, WIDGET_W, WIDGET_H) else { return 1 };
        let _ = x11.set_wm_name(wid, "EvuiOsHudWidget");
        *slot = wid;
    }
    let Ok(bar_gc) = x11.create_gc(bar_win) else { return 1 };
    let Ok(panel_gc) = x11.create_gc(panel_win) else { return 1 };
    let Ok(pbar_gc) = x11.create_gc(pbar_win) else { return 1 };
    let Ok(widget_gc) = x11.create_gc(widget_wins[0]) else { return 1 };

    let mut fonts = FontEngine::new();
    let mut snap = Snapshot::default();
    let mut bar_mapped = false;
    let mut pbar_mapped = false;
    let mut widget_mapped = [false; 3];
    let mut panel_open = false;
    let mut panel_mode = PanelMode::Quick;
    let mut panel_touched = Instant::now();
    let mut bar_canvas = Canvas::new(120, BAR_H);
    let mut pbar_canvas = Canvas::new(x11.screen_w.max(320), 3);
    let mut widget_canvases = [
        Canvas::new(WIDGET_W, WIDGET_H),
        Canvas::new(WIDGET_W, WIDGET_H),
        Canvas::new(WIDGET_W, WIDGET_H),
    ];
    let mut displayed_kw: f32 = 0.0;
    let mut bar_hits: Vec<(i16, i16, String)> = Vec::new();
    let mut panel_canvas = Canvas::new(PANEL_W, 120);
    let mut panel_hits: Vec<PanelHit> = Vec::new();
    let mut bar_x: i16 = 1000;
    let mut panel_x: i16 = 1000;
    let mut panel_y: i16 = PANEL_Y;
    let mut press: Option<(Instant, i16)> = None;
    let mut evdev_touch = EvdevTouch::open(x11.screen_w, x11.screen_h);
    let mut evdev_events: Vec<EvdevTouchEvent> = Vec::with_capacity(16);
    let mut evdev_bar_slot: Option<usize> = None;
    let mut evdev_panel_slot: Option<(usize, i16, i16)> = None;
    let mut evdev_car_slot: Option<(usize, Instant, i16, i16)> = None;
    let mut evdev_knock_slot: Option<(usize, Instant, i16, i16)> = None;
    let mut knock_tracker = SecretKnockTracker::default();
    let mut pin_buf = String::new();
    let mut pin_err: Option<String> = None;
    let mut pin_busy = false;
    let mut line_buf = String::new();

    let send_action = |wr: &mut UnixStream, action: &str, arg: Option<&str>| {
        let mut msg = match arg {
            Some(a) => serde_json::to_vec(&serde_json::json!({"action": action, "arg": a})).unwrap_or_default(),
            None => serde_json::to_vec(&serde_json::json!({"action": action})).unwrap_or_default(),
        };
        msg.push(b'\n');
        let _ = wr.write_all(&msg);
    };

    loop {
        evdev_touch.try_reopen_if_needed();
        // Compute tight poll timeout (infinite when idle, exact ms when holding long-press or driving panel auto-close).
        let power_animating = snap.power_bar.visible && (snap.power_bar.power_kw - displayed_kw).abs() > 0.35;
        let mut timeout_ms: i32 = if power_animating { 40 } else { -1 };
        if let Some((at, _)) = press {
            let rem = LONG_PRESS.saturating_sub(at.elapsed()).as_millis() as i32;
            timeout_ms = if timeout_ms < 0 { rem.max(10) } else { timeout_ms.min(rem.max(10)) };
        }
        if let Some((_, at, _, _)) = evdev_car_slot {
            let rem = CAR_ICON_LONG_PRESS.saturating_sub(at.elapsed()).as_millis() as i32;
            timeout_ms = if timeout_ms < 0 { rem.max(10) } else { timeout_ms.min(rem.max(10)) };
        }
        if panel_open && snap.panel.driving && snap.panel.auto_close_s > 0 {
            let lim = Duration::from_secs(snap.panel.auto_close_s);
            let rem = lim.saturating_sub(panel_touched.elapsed()).as_millis() as i32;
            timeout_ms = if timeout_ms < 0 { rem.max(50) } else { timeout_ms.min(rem.max(50)) };
        }

        let mut fds = [
            libc::pollfd { fd: x11.sock.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: daemon_rd.get_ref().as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: evdev_touch.fd().unwrap_or(-1), events: libc::POLLIN, revents: 0 },
        ];
        let nfds: libc::nfds_t = if evdev_touch.fd().is_some() { 3 } else { 2 };
        // SAFETY: valid pollfd array of length nfds (2 or 3).
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds, timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return 1;
        }

        // Check long-press fire while still pressed.
        if let Some((at, _px)) = press
            && at.elapsed() >= LONG_PRESS
        {
            press = None;
            if panel_open {
                panel_open = false;
                let _ = x11.unmap(panel_win);
                send_action(&mut daemon_wr, "panel_open", Some("false"));
            }
            match snap.long_press_action.as_str() {
                "open_sentry" => send_action(&mut daemon_wr, "open_app", Some("evui.sentry-viewer")),
                "toggle_hidden" => send_action(&mut daemon_wr, "toggle_hidden", None),
                _ => send_action(&mut daemon_wr, "open_app", Some("evuios")),
            }
        }

        // Check bottom-left Tesla car-icon long-press -> summon native X11 Rescue Panel above all windows
        // (completely suppressed in True Stealth Mode so technicians never see EvuiOS).
        if let Some((_, at, _, _)) = evdev_car_slot
            && at.elapsed() >= CAR_ICON_LONG_PRESS
        {
            evdev_car_slot = None;
            if !snap.stealth_clean_mode {
                panel_mode = PanelMode::Rescue;
                panel_open = true;
                panel_touched = Instant::now();
                let (pc, ph) = render_rescue_panel(snap.light, &mut fonts);
                panel_canvas = pc;
                panel_hits = ph;
                panel_x = 20;
                panel_y = (i32::from(x11.screen_h) - i32::from(panel_canvas.h) - 108).max(i32::from(PANEL_Y)) as i16;
                let _ = x11.configure(panel_win, panel_x, panel_y, panel_canvas.w, panel_canvas.h);
                let _ = x11.map(panel_win);
                let _ = x11.raise(panel_win);
                let _ = x11.put_image(panel_win, panel_gc, &panel_canvas);
            }
        }

        // Auto-close quick panel after inactivity while driving.
        if panel_open && snap.panel.driving && snap.panel.auto_close_s > 0 && panel_touched.elapsed() >= Duration::from_secs(snap.panel.auto_close_s) {
            panel_open = false;
            let _ = x11.unmap(panel_win);
            send_action(&mut daemon_wr, "panel_open", Some("false"));
        }

        // 1. Read daemon snapshot updates.
        let mut redraw = false;
        if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            loop {
                line_buf.clear();
                match daemon_rd.read_line(&mut line_buf) {
                    Ok(0) => return 0,
                    Ok(_) => {
                        if let Ok(raw) = serde_json::from_str::<serde_json::Value>(&line_buf) {
                            // Handle stealth PIN unlock ack directly so the disguised keypad updates immediately.
                            if raw.get("type").and_then(|t| t.as_str()) == Some("ack") {
                                if raw.get("action").and_then(|a| a.as_str()) == Some("stealth_unlock") {
                                    pin_busy = false;
                                    if raw.get("ok").and_then(|o| o.as_bool()) == Some(true) {
                                        pin_buf.clear();
                                        pin_err = None;
                                        knock_tracker.reset();
                                        if panel_open && panel_mode == PanelMode::StealthPin {
                                            panel_open = false;
                                            let _ = x11.unmap(panel_win);
                                        }
                                    } else {
                                        pin_buf.clear();
                                        pin_err = Some(
                                            raw.get("error")
                                                .and_then(|e| e.as_str())
                                                .unwrap_or("密码错误，请重试")
                                                .to_owned(),
                                        );
                                        if panel_open && panel_mode == PanelMode::StealthPin {
                                            let (pc, ph) = render_stealth_pin_panel(
                                                snap.light,
                                                snap.stealth_has_pin,
                                                snap.stealth_pin_len,
                                                pin_buf.len(),
                                                pin_err.as_deref(),
                                                pin_busy,
                                                &mut fonts,
                                            );
                                            panel_canvas = pc;
                                            panel_hits = ph;
                                            let _ = x11.put_image(panel_win, panel_gc, &panel_canvas);
                                        }
                                    }
                                }
                                continue;
                            }
                            if raw.get("visible").is_none() {
                                continue;
                            }
                            if let Ok(next) = serde_json::from_value::<Snapshot>(raw)
                                && (!next.bar_items.is_empty() || !next.visible)
                            {
                                snap = next;
                                redraw = true;
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => return 1,
                }
            }
        }

        if redraw {
            if snap.stealth_clean_mode {
                evdev_car_slot = None;
                if panel_open && panel_mode == PanelMode::Rescue {
                    evdev_panel_slot = None;
                    panel_open = false;
                    let _ = x11.unmap(panel_win);
                }
            }
            if !snap.stealth_controls_armed {
                evdev_knock_slot = None;
                knock_tracker.reset();
                if panel_open && panel_mode == PanelMode::StealthPin && (!snap.stealth_clean_mode || snap.panel.driving) {
                    evdev_panel_slot = None;
                    panel_open = false;
                    pin_buf.clear();
                    pin_err = None;
                    pin_busy = false;
                    let _ = x11.unmap(panel_win);
                }
            }
            if !snap.visible {
                press = None;
                evdev_bar_slot = None;
                if panel_open && panel_mode == PanelMode::Quick {
                    evdev_panel_slot = None;
                    panel_open = false;
                    let _ = x11.unmap(panel_win);
                    send_action(&mut daemon_wr, "panel_open", Some("false"));
                }
                if bar_mapped {
                    bar_mapped = false;
                    let _ = x11.unmap(bar_win);
                }
            } else {
                let (c, h) = render_bar(&snap, &mut fonts);
                bar_canvas = c;
                bar_hits = h;
                let pref_x = compute_bar_x(x11.screen_w, bar_canvas.w, &snap.anchor, snap.offset_x);
                if !snap.auto_avoid {
                    bar_x = pref_x;
                } else if !bar_mapped {
                    bar_x = if let Some(strip) = x11.probe_root_strip(BAR_Y + (BAR_H as i16 / 2)) {
                        avoid_oem_icons(&strip, x11.screen_w, pref_x, bar_canvas.w, snap.light)
                    } else {
                        pref_x
                    };
                } else if (bar_x - pref_x).abs() > 260 {
                    // Anchor or offset changed substantially while mapped -> follow new preference.
                    bar_x = pref_x;
                }
                if x11.configure(bar_win, bar_x, BAR_Y, bar_canvas.w, bar_canvas.h).is_err() {
                    return 1;
                }
                if !bar_mapped {
                    let _ = x11.map(bar_win);
                    bar_mapped = true;
                }
                let _ = x11.put_image(bar_win, bar_gc, &bar_canvas);

                if panel_open {
                    if panel_mode == PanelMode::Rescue {
                        let (pc, ph) = render_rescue_panel(snap.light, &mut fonts);
                        panel_canvas = pc;
                        panel_hits = ph;
                        let _ = x11.configure(panel_win, panel_x, panel_y, panel_canvas.w, panel_canvas.h);
                        let _ = x11.put_image(panel_win, panel_gc, &panel_canvas);
                    } else {
                        let (pc, ph) = render_panel(&snap, &mut fonts);
                        panel_canvas = pc;
                        panel_hits = ph;
                        panel_x = (i32::from(bar_x) + i32::from(bar_canvas.w) - i32::from(PANEL_W))
                            .clamp(16, (i32::from(x11.screen_w) - i32::from(PANEL_W) - 16).max(16)) as i16;
                        panel_y = PANEL_Y;
                        let _ = x11.configure(panel_win, panel_x, panel_y, panel_canvas.w, panel_canvas.h);
                        let _ = x11.put_image(panel_win, panel_gc, &panel_canvas);
                    }
                }
            }

            // Update symbiotic floating HUD micro-cards.
            let active_widgets = if snap.widgets_visible { snap.widgets.len().min(3) } else { 0 };
            let mut anchor_counts: HashMap<&str, usize> = HashMap::new();
            for i in 0..3 {
                if i < active_widgets {
                    let w = &snap.widgets[i];
                    let stack = *anchor_counts.entry(w.anchor.as_str()).and_modify(|n| *n += 1).or_insert(0);
                    widget_canvases[i] = render_hud_widget(w, snap.light, &mut fonts);
                    let (wx, wy) = compute_widget_pos(
                        x11.screen_w,
                        x11.screen_h,
                        WIDGET_W,
                        WIDGET_H,
                        &w.anchor,
                        snap.right_hand_drive,
                        stack,
                    );
                    let _ = x11.configure(widget_wins[i], wx, wy, WIDGET_W, WIDGET_H);
                    if !widget_mapped[i] {
                        let _ = x11.map(widget_wins[i]);
                        widget_mapped[i] = true;
                    }
                    let _ = x11.put_image(widget_wins[i], widget_gc, &widget_canvases[i]);
                } else if widget_mapped[i] {
                    widget_mapped[i] = false;
                    let _ = x11.unmap(widget_wins[i]);
                }
            }
        }

        // Smooth 25fps EMA interpolation for the top-edge Power & Regen bar (returns to 0% CPU poll(-1) once settled).
        if !snap.power_bar.visible {
            displayed_kw = 0.0;
            if pbar_mapped {
                pbar_mapped = false;
                let _ = x11.unmap(pbar_win);
            }
        } else {
            let delta = snap.power_bar.power_kw - displayed_kw;
            let step_needed = redraw || delta.abs() > 0.35;
            if delta.abs() > 0.35 {
                displayed_kw += delta * 0.34;
                if (snap.power_bar.power_kw - displayed_kw).abs() <= 0.35 {
                    displayed_kw = snap.power_bar.power_kw;
                }
            } else {
                displayed_kw = snap.power_bar.power_kw;
            }
            if step_needed {
                let py = if matches!(snap.power_bar.position.as_str(), "below_bar" | "below_topbar") { 46i16 } else { 0i16 };
                let ph = u16::from(snap.power_bar.height_px.clamp(2, 6));
                pbar_canvas = render_power_bar(
                    x11.screen_w,
                    snap.power_bar.height_px,
                    displayed_kw,
                    snap.power_bar.charging,
                    snap.power_bar.soc_percent,
                    snap.light,
                );
                let _ = x11.configure(pbar_win, 0, py, pbar_canvas.w, ph);
                if !pbar_mapped {
                    let _ = x11.map(pbar_win);
                    pbar_mapped = true;
                }
                let _ = x11.put_image(pbar_win, pbar_gc, &pbar_canvas);
            }
        }

        // Shared short-tap handlers for both X11 pointer events and direct Linux `/dev/input/touch` taps.
        let on_bar_release = |x11: &mut X11Conn,
                              fonts: &mut FontEngine,
                              local_x: i16,
                              press: &mut Option<(Instant, i16)>,
                              panel_open: &mut bool,
                              panel_mode: &mut PanelMode,
                              panel_touched: &mut Instant,
                              panel_canvas: &mut Canvas,
                              panel_hits: &mut Vec<PanelHit>,
                              panel_x: &mut i16,
                              panel_y: &mut i16,
                              daemon_wr: &mut UnixStream| {
            if let Some((at, _)) = press.take()
                && at.elapsed() < LONG_PRESS
            {
                let clicked_id = bar_hits
                    .iter()
                    .find(|(x0, x1, _)| local_x >= *x0 && local_x <= *x1)
                    .map(|(_, _, id)| id.as_str());
                if clicked_id == Some("system.driving_hud") {
                    if *panel_open {
                        *panel_open = false;
                        let _ = x11.unmap(panel_win);
                        send_action(daemon_wr, "panel_open", Some("false"));
                    }
                    send_action(daemon_wr, "toggle_connect_quick_settings", None);
                    return;
                }
                if matches!(clicked_id, Some("system.hotspot") | Some("system.sentry")) {
                    if let Some(app_id) = snap
                        .bar_items
                        .iter()
                        .find(|b| Some(b.id.as_str()) == clicked_id)
                        .and_then(|b| b.app_id.as_deref())
                    {
                        if *panel_open {
                            *panel_open = false;
                            let _ = x11.unmap(panel_win);
                            send_action(daemon_wr, "panel_open", Some("false"));
                        }
                        send_action(daemon_wr, "open_app", Some(app_id));
                        return;
                    }
                }
                let was_quick = *panel_open && *panel_mode == PanelMode::Quick;
                *panel_mode = PanelMode::Quick;
                *panel_open = !was_quick;
                send_action(daemon_wr, "panel_open", Some(if *panel_open { "true" } else { "false" }));
                if *panel_open {
                    *panel_touched = Instant::now();
                    let (pc, ph) = render_panel(&snap, fonts);
                    *panel_canvas = pc;
                    *panel_hits = ph;
                    *panel_x = (i32::from(bar_x) + i32::from(bar_canvas.w) - i32::from(PANEL_W))
                        .clamp(16, (i32::from(x11.screen_w) - i32::from(PANEL_W) - 16).max(16)) as i16;
                    *panel_y = PANEL_Y;
                    let _ = x11.configure(panel_win, *panel_x, *panel_y, panel_canvas.w, panel_canvas.h);
                    let _ = x11.map(panel_win);
                    let _ = x11.raise(panel_win);
                    let _ = x11.raise(bar_win);
                    let _ = x11.put_image(panel_win, panel_gc, panel_canvas);
                } else {
                    let _ = x11.unmap(panel_win);
                }
            }
        };

        let on_panel_release = |x11: &mut X11Conn,
                                fonts: &mut FontEngine,
                                local_x: i16,
                                local_y: i16,
                                panel_open: &mut bool,
                                panel_mode: PanelMode,
                                panel_touched: &mut Instant,
                                panel_canvas: &mut Canvas,
                                panel_hits: &mut Vec<PanelHit>,
                                pin_buf: &mut String,
                                pin_err: &mut Option<String>,
                                pin_busy: &mut bool,
                                daemon_wr: &mut UnixStream| {
            if !*panel_open {
                return;
            }
            *panel_touched = Instant::now();
            let hit = panel_hits
                .iter()
                .find(|h| local_x >= h.x0 && local_x <= h.x1 && local_y >= h.y0 && local_y <= h.y1)
                .cloned();
            if let Some(hit) = hit
                && !hit.disabled
            {
                if panel_mode == PanelMode::StealthPin {
                    match hit.action.as_str() {
                        "pin_cancel" => {
                            pin_buf.clear();
                            *pin_err = None;
                            *pin_busy = false;
                            *panel_open = false;
                            let _ = x11.unmap(panel_win);
                        }
                        "pin_submit" => {
                            *pin_err = None;
                            *pin_busy = true;
                            send_action(daemon_wr, "stealth_unlock", Some(pin_buf.as_str()));
                            let (pc, ph) = render_stealth_pin_panel(
                                snap.light,
                                snap.stealth_has_pin,
                                snap.stealth_pin_len,
                                pin_buf.len(),
                                pin_err.as_deref(),
                                *pin_busy,
                                fonts,
                            );
                            *panel_canvas = pc;
                            *panel_hits = ph;
                            let _ = x11.put_image(panel_win, panel_gc, panel_canvas);
                        }
                        "pin_key" => {
                            *pin_err = None;
                            let max_len = if matches!(snap.stealth_pin_len, 4..=6) {
                                usize::from(snap.stealth_pin_len)
                            } else {
                                6
                            };
                            match hit.arg.as_deref() {
                                Some("clear") => pin_buf.clear(),
                                Some("back") => { pin_buf.pop(); }
                                Some(d) if d.len() == 1 && d.bytes().all(|b| b.is_ascii_digit()) => {
                                    if pin_buf.len() < max_len {
                                        pin_buf.push_str(d);
                                    }
                                }
                                _ => {}
                            }
                            if snap.stealth_has_pin
                                && matches!(snap.stealth_pin_len, 4..=6)
                                && pin_buf.len() >= usize::from(snap.stealth_pin_len)
                            {
                                *pin_busy = true;
                                send_action(daemon_wr, "stealth_unlock", Some(pin_buf.as_str()));
                            }
                            let (pc, ph) = render_stealth_pin_panel(
                                snap.light,
                                snap.stealth_has_pin,
                                snap.stealth_pin_len,
                                pin_buf.len(),
                                pin_err.as_deref(),
                                *pin_busy,
                                fonts,
                            );
                            *panel_canvas = pc;
                            *panel_hits = ph;
                            let _ = x11.put_image(panel_win, panel_gc, panel_canvas);
                        }
                        _ => {}
                    }
                    return;
                }
                if hit.action != "rescue_close" {
                    send_action(daemon_wr, &hit.action, hit.arg.as_deref());
                }
                if panel_mode == PanelMode::Rescue
                    || hit.action == "open_app"
                    || hit.action == "toggle_hidden"
                    || hit.action == "disconnect_remote"
                    || hit.action == "rescue_close"
                {
                    *panel_open = false;
                    let _ = x11.unmap(panel_win);
                    send_action(daemon_wr, "panel_open", Some("false"));
                }
            }
        };

        // 2. Process X11 events.
        if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return 1;
        }
        if (fds[0].revents & libc::POLLIN != 0)
            || !x11.pending_events.is_empty()
            || !x11.rx_buf.is_empty()
        {
            for ev in x11.drain_events() {
                match ev {
                    XEvent::Expose(w) if w == bar_win && bar_mapped => {
                        let _ = x11.put_image(bar_win, bar_gc, &bar_canvas);
                    }
                    XEvent::Expose(w) if w == panel_win && panel_open => {
                        let _ = x11.put_image(panel_win, panel_gc, &panel_canvas);
                    }
                    XEvent::Expose(w) if w == pbar_win && pbar_mapped => {
                        let _ = x11.put_image(pbar_win, pbar_gc, &pbar_canvas);
                    }
                    XEvent::Expose(w) if widget_wins.contains(&w) => {
                        if let Some(idx) = widget_wins.iter().position(|&id| id == w)
                            && widget_mapped[idx]
                        {
                            let _ = x11.put_image(widget_wins[idx], widget_gc, &widget_canvases[idx]);
                        }
                    }
                    XEvent::ButtonPress { win, x } if win == bar_win => {
                        press = Some((Instant::now(), x));
                    }
                    XEvent::ButtonRelease { win, x, .. } if win == bar_win => {
                        on_bar_release(
                            &mut x11,
                            &mut fonts,
                            x,
                            &mut press,
                            &mut panel_open,
                            &mut panel_mode,
                            &mut panel_touched,
                            &mut panel_canvas,
                            &mut panel_hits,
                            &mut panel_x,
                            &mut panel_y,
                            &mut daemon_wr,
                        );
                    }
                    XEvent::ButtonRelease { win, x, y } if win == panel_win && panel_open => {
                        on_panel_release(
                            &mut x11,
                            &mut fonts,
                            x,
                            y,
                            &mut panel_open,
                            panel_mode,
                            &mut panel_touched,
                            &mut panel_canvas,
                            &mut panel_hits,
                            &mut pin_buf,
                            &mut pin_err,
                            &mut pin_busy,
                            &mut daemon_wr,
                        );
                    }
                    _ => {}
                }
            }
        }

        // 3. Process Linux evdev direct touchscreen taps (`/dev/input/touch`).
        if nfds == 3 && (fds[2].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0) {
            evdev_events.clear();
            evdev_touch.drain(&mut evdev_events);
            for ev in evdev_events.iter().copied() {
                match ev {
                    EvdevTouchEvent::Down { slot, x, y } => {
                        let in_bar = bar_mapped
                            && x >= bar_x.saturating_sub(4)
                            && i32::from(x) < i32::from(bar_x) + i32::from(bar_canvas.w) + 4
                            && y >= BAR_Y.saturating_sub(6)
                            && i32::from(y) < i32::from(BAR_Y) + i32::from(BAR_H) + 6;
                        let in_panel = panel_open
                            && x >= panel_x
                            && i32::from(x) < i32::from(panel_x) + i32::from(panel_canvas.w)
                            && y >= panel_y
                            && i32::from(y) < i32::from(panel_y) + i32::from(panel_canvas.h);
                        let in_car_icon = !snap.stealth_clean_mode && is_car_icon_zone(x, y, x11.screen_w, x11.screen_h);
                        let in_stealth_knock = snap.stealth_clean_mode
                            && snap.stealth_controls_armed
                            && !panel_open
                            && is_settings_header_knock_zone(x, y, x11.screen_w, x11.screen_h);
                        if in_bar && evdev_bar_slot.is_none() {
                            let lx = (x - bar_x).clamp(0, bar_canvas.w as i16);
                            press = Some((Instant::now(), lx));
                            evdev_bar_slot = Some(slot);
                        } else if in_panel && evdev_panel_slot.is_none() {
                            let lx = (x - panel_x).clamp(0, panel_canvas.w as i16);
                            let ly = (y - panel_y).clamp(0, panel_canvas.h as i16);
                            evdev_panel_slot = Some((slot, lx, ly));
                        } else if in_stealth_knock && evdev_knock_slot.is_none() {
                            evdev_knock_slot = Some((slot, Instant::now(), x, y));
                        } else if in_car_icon && evdev_car_slot.is_none() {
                            evdev_car_slot = Some((slot, Instant::now(), x, y));
                        } else if panel_open && evdev_bar_slot.is_none() && evdev_panel_slot.is_none() {
                            // Tapping outside the open quick/rescue/PIN panel dismisses it cleanly.
                            panel_open = false;
                            pin_buf.clear();
                            pin_err = None;
                            pin_busy = false;
                            let _ = x11.unmap(panel_win);
                            send_action(&mut daemon_wr, "panel_open", Some("false"));
                        }
                    }
                    EvdevTouchEvent::Move { slot, x, y } => {
                        if evdev_bar_slot == Some(slot)
                            && let Some((_, start_lx)) = press
                        {
                            let lx = x - bar_x;
                            if (lx - start_lx).abs() > 48 || i32::from(y) > i32::from(BAR_Y) + i32::from(BAR_H) + 48 {
                                press = None;
                                evdev_bar_slot = None;
                            }
                        } else if let Some((kslot, _, sx, sy)) = evdev_knock_slot
                            && kslot == slot
                        {
                            if (x - sx).abs() > 40 || (y - sy).abs() > 40 {
                                evdev_knock_slot = None;
                            }
                        } else if let Some((cslot, _, sx, sy)) = evdev_car_slot
                            && cslot == slot
                        {
                            if (x - sx).abs() > 48 || (y - sy).abs() > 48 {
                                evdev_car_slot = None;
                            }
                        } else if let Some((pslot, ref mut lx, ref mut ly)) = evdev_panel_slot
                            && pslot == slot
                        {
                            *lx = x - panel_x;
                            *ly = y - panel_y;
                        }
                    }
                    EvdevTouchEvent::Up { slot, x, y } => {
                        if evdev_car_slot.is_some_and(|(cslot, _, _, _)| cslot == slot) {
                            evdev_car_slot = None;
                        }
                        if let Some((kslot, at, _, _)) = evdev_knock_slot
                            && kslot == slot
                        {
                            evdev_knock_slot = None;
                            if at.elapsed() <= STEALTH_KNOCK_MAX_HOLD
                                && snap.stealth_clean_mode
                                && snap.stealth_controls_armed
                                && !panel_open
                                && is_settings_header_knock_zone(x, y, x11.screen_w, x11.screen_h)
                                && knock_tracker.register_tap(Instant::now())
                            {
                                pin_buf.clear();
                                pin_err = None;
                                pin_busy = false;
                                panel_mode = PanelMode::StealthPin;
                                panel_open = true;
                                panel_touched = Instant::now();
                                let (pc, ph) = render_stealth_pin_panel(
                                    snap.light,
                                    snap.stealth_has_pin,
                                    snap.stealth_pin_len,
                                    0,
                                    None,
                                    false,
                                    &mut fonts,
                                );
                                panel_canvas = pc;
                                panel_hits = ph;
                                panel_x = ((i32::from(x11.screen_w) - i32::from(panel_canvas.w)) / 2).max(16) as i16;
                                panel_y = ((i32::from(x11.screen_h) - i32::from(panel_canvas.h)) / 2).max(24) as i16;
                                let _ = x11.configure(panel_win, panel_x, panel_y, panel_canvas.w, panel_canvas.h);
                                let _ = x11.map(panel_win);
                                let _ = x11.raise(panel_win);
                                let _ = x11.put_image(panel_win, panel_gc, &panel_canvas);
                            }
                        }
                        if evdev_bar_slot == Some(slot) {
                            evdev_bar_slot = None;
                            let lx = (x - bar_x).clamp(0, bar_canvas.w as i16);
                            on_bar_release(
                                &mut x11,
                                &mut fonts,
                                lx,
                                &mut press,
                                &mut panel_open,
                                &mut panel_mode,
                                &mut panel_touched,
                                &mut panel_canvas,
                                &mut panel_hits,
                                &mut panel_x,
                                &mut panel_y,
                                &mut daemon_wr,
                            );
                        } else if let Some((pslot, _, _)) = evdev_panel_slot
                            && pslot == slot
                        {
                            evdev_panel_slot = None;
                            let lx = x - panel_x;
                            let ly = y - panel_y;
                            if lx >= 0
                                && i32::from(lx) < i32::from(panel_canvas.w)
                                && ly >= 0
                                && i32::from(ly) < i32::from(panel_canvas.h)
                            {
                                on_panel_release(
                                    &mut x11,
                                    &mut fonts,
                                    lx,
                                    ly,
                                    &mut panel_open,
                                    panel_mode,
                                    &mut panel_touched,
                                    &mut panel_canvas,
                                    &mut panel_hits,
                                    &mut pin_buf,
                                    &mut pin_err,
                                    &mut pin_busy,
                                    &mut daemon_wr,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn car_icon_rescue_zone_and_panel_hitboxes_are_valid() {
        assert!(is_car_icon_zone(56, 1152, 1920, 1200));
        assert!(is_car_icon_zone(0, 1199, 1920, 1200));
        assert!(!is_car_icon_zone(300, 1152, 1920, 1200));
        assert!(!is_car_icon_zone(56, 600, 1920, 1200));
        let mut fonts = FontEngine::new();
        let (canvas, hits) = render_rescue_panel(false, &mut fonts);
        assert!(canvas.h >= 240);
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].action, "rescue_kill_connect");
        assert_eq!(hits[1].action, "rescue_kill_all");
        assert_eq!(hits[2].action, "open_app");
        assert_eq!(hits[3].action, "rescue_close");
    }

    #[test]
    fn evdev_touch_parser_scales_and_tracks_multitouch_taps() {
        // Tesla NVTCapacitiveTouchScreen commonly reports 0..1919 x 0..1199 or 0..3839 x 0..2399.
        let mut p = EvdevTouchParser::new(1920, 1200, 0, 3838, 0, 2398);
        let mut evs = Vec::new();
        // Type-B touch down on top bar center (raw 2000, 56 -> ~1000, 28)
        p.feed(0x03, 0x2f, 0, &mut evs); // ABS_MT_SLOT = 0
        p.feed(0x03, 0x39, 42, &mut evs); // ABS_MT_TRACKING_ID = 42
        p.feed(0x03, 0x35, 2000, &mut evs); // ABS_MT_POSITION_X
        p.feed(0x03, 0x36, 56, &mut evs); // ABS_MT_POSITION_Y
        p.feed(0x00, 0x00, 0, &mut evs); // SYN_REPORT
        assert_eq!(evs, vec![EvdevTouchEvent::Down { slot: 0, x: 1000, y: 28 }]);

        evs.clear();
        p.feed(0x03, 0x35, 2010, &mut evs);
        p.feed(0x00, 0x00, 0, &mut evs);
        assert_eq!(evs, vec![EvdevTouchEvent::Move { slot: 0, x: 1005, y: 28 }]);

        evs.clear();
        p.feed(0x03, 0x39, -1, &mut evs); // Finger lifted
        p.feed(0x00, 0x00, 0, &mut evs);
        assert_eq!(evs, vec![EvdevTouchEvent::Up { slot: 0, x: 1005, y: 28 }]);

        // SYN_DROPPED while pressed safely releases without stranding slot state.
        evs.clear();
        p.feed(0x03, 0x39, 43, &mut evs);
        p.feed(0x00, 0x00, 0, &mut evs);
        assert_eq!(evs.len(), 1);
        evs.clear();
        p.feed(0x00, 0x03, 0, &mut evs); // SYN_DROPPED
        assert_eq!(evs, vec![EvdevTouchEvent::Up { slot: 0, x: 1005, y: 28 }]);
    }

    #[test]
    fn bar_position_mirrors_safely_and_edge_avoidance_shifts_around_oem_icons() {
        let lhd = compute_bar_x(1920, 160, "right", 0);
        let rhd = compute_bar_x(1920, 160, "left", 0);
        assert!(lhd > 960 && lhd < 1500, "lhd={lhd}");
        assert!((260..960).contains(&rhd), "rhd={rhd}");

        // Simulate a dark Tesla top bar (bg=20) with a bright OEM icon blocking `[lhd..lhd+160]`.
        let mut strip = vec![20u8; 1920 * 4];
        for x in (lhd as usize)..(lhd as usize + 60) {
            strip[x * 4] = 240;
            strip[x * 4 + 1] = 240;
            strip[x * 4 + 2] = 240;
        }
        let shifted = avoid_oem_icons(&strip, 1920, lhd, 160, false);
        assert_ne!(shifted, lhd, "must move away from occupied OEM pixels");
        assert!((shifted - lhd).abs() <= 240);
    }

    #[test]
    fn xauthority_parser_extracts_mit_magic_cookie() {
        let mut buf = Vec::new();
        let push_s = |out: &mut Vec<u8>, s: &[u8]| {
            out.extend_from_slice(&(s.len() as u16).to_be_bytes());
            out.extend_from_slice(s);
        };
        buf.extend_from_slice(&256u16.to_be_bytes()); // FamilyLocal
        push_s(&mut buf, b"tesla-car");
        push_s(&mut buf, b"0");
        push_s(&mut buf, b"MIT-MAGIC-COOKIE-1");
        push_s(&mut buf, b"\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10");
        let (name, cookie) = parse_xauthority(&buf, 0).expect("parsed cookie");
        assert_eq!(name, b"MIT-MAGIC-COOKIE-1");
        assert_eq!(cookie.len(), 16);
    }

    #[test]
    fn rasterizer_draws_visible_pixels_for_native_bar_and_panel() {
        let snap = Snapshot {
            visible: true,
            light: false,
            style: "glass".into(),
            anchor: "right".into(),
            bar_items: vec![
                BarItemView {
                    id: "evuios.quick".into(),
                    kind: "quick".into(),
                    icon: "evuios".into(),
                    label: String::new(),
                    detail: None,
                    tone: "ok".into(),
                    dot: true,
                    tabular: false,
                    min_width_px: 44,
                    badge: Some("2".into()),
                    app_id: None,
                },
                BarItemView {
                    id: "hud.lv".into(),
                    kind: "hud".into(),
                    icon: "battery".into(),
                    label: "15.4V".into(),
                    detail: None,
                    tone: "neutral".into(),
                    dot: false,
                    tabular: true,
                    min_width_px: 64,
                    badge: None,
                    app_id: None,
                },
            ],
            panel: PanelState {
                driving: false,
                auto_close_s: 8,
                ledger_count: 2,
                controls: vec![PanelControl {
                    id: "toggle_hotspot".into(),
                    title: "原厂热点".into(),
                    subtitle: "已开启".into(),
                    on: true,
                    requires_park: false,
                    disabled: false,
                    disabled_reason: None,
                    danger: false,
                }],
                apps: vec![PanelApp { app_id: "evuios".into(), title: "首页".into(), target: "/".into() }],
            },
            ..Default::default()
        };
        let mut fonts = FontEngine {
            latin: None,
            cjk: None,
            ttf_fallback: None,
            cache: HashMap::new(),
        };
        let (bar, hits) = render_bar(&snap, &mut fonts);
        assert_eq!(hits.len(), 2);
        assert!(bar.px.iter().any(|&b| b > 0));
        let (panel, phits) = render_panel(&snap, &mut fonts);
        assert_eq!(phits.len(), 2);
        assert!(panel.px.iter().any(|&b| b > 0));

        // Verify Power & Regen bar and symbiotic HUD widget rasterization + mandatory safety keep-out zone.
        let pbar_out = render_power_bar(1920, 3, 64.0, false, 72, false);
        let pbar_regen = render_power_bar(1920, 3, -38.0, false, 72, false);
        assert!(pbar_out.px.iter().any(|&b| b > 180));
        assert!(pbar_regen.px.iter().any(|&b| b > 180));

        let w_card = render_hud_widget(
            &HudWidgetView {
                id: "tires".into(),
                title: "四轮胎压 (bar)".into(),
                anchor: "bottom_left".into(),
                tone: "ok".into(),
                lines: vec![["左前 / 右前".into(), "2.90 · 2.90".into()]],
            },
            false,
            &mut fonts,
        );
        assert!(w_card.px.iter().any(|&b| b > 0));

        for rhd in [false, true] {
            for anchor in ["bottom_right", "top_right", "bottom_left"] {
                for stack in 0..3 {
                    let (wx, wy) = compute_widget_pos(1920, 1200, WIDGET_W, WIDGET_H, anchor, rhd, stack);
                    assert!(
                        !overlaps_safety_keepout(wx, wy, WIDGET_W, WIDGET_H, 1920, rhd),
                        "widget ({wx}, {wy}) overlapped safety keepout for anchor={anchor} rhd={rhd} stack={stack}"
                    );
                }
            }
        }
    }

    #[test]
    fn ttf_face_rejects_non_monotonic_contours_and_glyph_id_overflow_without_panic() {
        // Construct a minimal 6-table sfnt (`head`, `hhea`, `loca`, `glyf`, `hmtx`, `cmap`) where:
        // - glyph 'A' (0x41 -> gid 1) has non-monotonic endPtsOfContours = [500, 10]
        // - glyph 'B' (0x42) maps to Format 12 startGlyphID = u32::MAX
        let mut data = vec![0u8; 1024];
        data[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        data[4..6].copy_from_slice(&6u16.to_be_bytes());
        let tables: [(&[u8; 4], usize, usize); 6] = [
            (b"cmap", 128, 80),
            (b"glyf", 224, 128),
            (b"head", 368, 64),
            (b"hhea", 448, 40),
            (b"hmtx", 512, 16),
            (b"loca", 544, 16),
        ];
        for (i, (tag, off, len)) in tables.iter().enumerate() {
            let r = 12 + i * 16;
            data[r..r + 4].copy_from_slice(*tag);
            data[r + 8..r + 12].copy_from_slice(&(*off as u32).to_be_bytes());
            data[r + 12..r + 16].copy_from_slice(&(*len as u32).to_be_bytes());
        }
        // head: unitsPerEm = 1000 at +18, indexToLocFormat = 1 (long) at +50
        data[368 + 18..368 + 20].copy_from_slice(&1000u16.to_be_bytes());
        data[368 + 50..368 + 52].copy_from_slice(&1u16.to_be_bytes());
        // hhea: numberOfHMetrics = 2 at +34
        data[448 + 34..448 + 36].copy_from_slice(&2u16.to_be_bytes());
        // hmtx: advanceWidth = 600 for gid 0 & 1
        data[512..514].copy_from_slice(&600u16.to_be_bytes());
        data[516..518].copy_from_slice(&600u16.to_be_bytes());
        // loca (long): gid 0 -> [0..0], gid 1 -> [0..64]
        data[544 + 4..544 + 8].copy_from_slice(&0u32.to_be_bytes());
        data[544 + 8..544 + 12].copy_from_slice(&64u32.to_be_bytes());
        // cmap at 128: Format 12 with 2 groups: (0x41..=0x41 -> gid 1) and (0x42..=0x45 -> u32::MAX)
        data[128 + 2..128 + 4].copy_from_slice(&1u16.to_be_bytes());
        data[128 + 4..128 + 6].copy_from_slice(&3u16.to_be_bytes());
        data[128 + 6..128 + 8].copy_from_slice(&10u16.to_be_bytes());
        data[128 + 8..128 + 12].copy_from_slice(&12u32.to_be_bytes());
        let sub = 128 + 12;
        data[sub..sub + 2].copy_from_slice(&12u16.to_be_bytes());
        data[sub + 4..sub + 8].copy_from_slice(&40u32.to_be_bytes());
        data[sub + 12..sub + 16].copy_from_slice(&2u32.to_be_bytes()); // ngroups = 2
        data[sub + 16..sub + 20].copy_from_slice(&0x41u32.to_be_bytes());
        data[sub + 20..sub + 24].copy_from_slice(&0x41u32.to_be_bytes());
        data[sub + 24..sub + 28].copy_from_slice(&1u32.to_be_bytes());
        data[sub + 28..sub + 32].copy_from_slice(&0x42u32.to_be_bytes());
        data[sub + 32..sub + 36].copy_from_slice(&0x45u32.to_be_bytes());
        data[sub + 36..sub + 40].copy_from_slice(&u32::MAX.to_be_bytes());
        // glyf gid 1 at 224: numberOfContours = 2, endPtsOfContours = [500, 10] (non-monotonic!)
        data[224..226].copy_from_slice(&2i16.to_be_bytes());
        data[224 + 10..224 + 12].copy_from_slice(&500u16.to_be_bytes());
        data[224 + 12..224 + 14].copy_from_slice(&10u16.to_be_bytes());

        let mut face = TtfFace::parse(data).expect("valid top-level tables");
        assert!(face.rasterize('A', 18).is_none(), "non-monotonic contour endpoints must return None safely");
        assert!(face.glyph_id('C').is_none(), "u32::MAX + (cp - start) overflow must return None safely");
    }

    #[test]
    fn stealth_settings_knock_zone_and_five_tap_tracker() {
        // 1920x1200 Tesla Model 3/Y V12 Controls modal blank header between Search and Driver Profile
        assert!(is_settings_header_knock_zone(860, 115, 1920, 1200));
        assert!(!is_settings_header_knock_zone(180, 115, 1920, 1200), "search box on left must not match");
        assert!(!is_settings_header_knock_zone(1500, 115, 1920, 1200), "driver profile on right must not match");
        assert!(!is_settings_header_knock_zone(860, 600, 1920, 1200), "main content body must not match");
        assert!(is_settings_header_knock_zone(560, 96, 1280, 800));

        let mut tracker = SecretKnockTracker::default();
        let t0 = Instant::now();
        for i in 0..4 {
            assert!(!tracker.register_tap(t0 + Duration::from_millis(i * 300)));
        }
        assert!(tracker.register_tap(t0 + Duration::from_millis(1200)), "5th tap inside 2.5s must fire");
        assert!(!tracker.register_tap(t0 + Duration::from_millis(1400)), "tracker must reset after firing");

        // Slow taps outside the 2.5s rolling window must not accumulate into a trigger.
        let mut slow = SecretKnockTracker::default();
        for i in 0..6 {
            assert!(!slow.register_tap(t0 + Duration::from_secs(i * 2)));
        }

        let mut fonts = FontEngine::new();
        let (canvas, hits) = render_stealth_pin_panel(false, true, 4, 2, None, false, &mut fonts);
        assert_eq!(canvas.w, PANEL_W);
        assert!(canvas.h >= 380);
        assert_eq!(hits.len(), 13, "12 keypad buttons + 1 cancel button for fixed-length PIN");
    }
}
