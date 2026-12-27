//! Reads the per-frame driving data Tesla embeds in dashcam MP4 files (firmware 2025.44.25+, HW3+).
//!
//! Format: <https://github.com/teslamotors/dashcam> (`dashcam.proto`, `dashcam-mp4.js`). Each frame may
//! be preceded by an H.264 SEI NAL (type 6, payload 5) holding padding `0x42…`, a `0x69` marker and one
//! protobuf message. Only NAL headers and SEI bytes are read, never the picture data.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use serde::Serialize;

const MAX_MOOV_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SEI_BYTES: u32 = 4096;
const MAX_NALS: usize = 400_000;
const PADDING: u8 = 0x42;
const MARKER: u8 = 0x69;
/// Enough for a readable speed overlay without sending ~2200 points per minute.
const MIN_POINT_GAP_S: f64 = 0.2;

/// `None` where the car has written something that nobody here knows.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DrivePoint {
    #[serde(rename = "at_s")]
    pub t: f64,
    #[serde(rename = "speed")]
    pub speed_kph: f32,
    pub gear: Option<&'static str>,
    pub steering_deg: f32,
    pub blinker_left: bool,
    pub blinker_right: bool,
    pub brake: bool,
    pub assist: Option<&'static str>,
    #[serde(rename = "latitude")]
    pub lat: Option<f64>,
    #[serde(rename = "longitude")]
    pub lon: Option<f64>,
    pub heading_deg: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ClipDriveData {
    pub duration_s: f64,
    pub frames: usize,
    pub points: Vec<DrivePoint>,
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// `(content_start, content_end)` of a top-level box.
fn find_top_box(f: &mut File, file_len: u64, name: &[u8; 4]) -> io::Result<(u64, u64)> {
    let mut pos = 0u64;
    while pos + 8 <= file_len {
        f.seek(SeekFrom::Start(pos))?;
        let mut head = [0u8; 16];
        f.read_exact(&mut head[..8])?;
        let mut size = u64::from(u32::from_be_bytes(head[..4].try_into().unwrap()));
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut head[8..])?;
            size = u64::from_be_bytes(head[8..].try_into().unwrap());
            header = 16;
        } else if size == 0 {
            size = file_len - pos;
        }
        if size < header {
            return Err(bad("broken box size"));
        }
        let end = pos.checked_add(size).ok_or_else(|| bad("broken box size"))?;
        if &head[4..8] == name {
            // A clip cut off by power loss can claim more data than was written.
            return Ok((pos + header, end.min(file_len)));
        }
        pos = end;
    }
    Err(bad("box not found"))
}

fn child_box<'a>(data: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let mut rest = data;
    while rest.len() >= 8 {
        let size = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        if size < 8 || size > rest.len() {
            return None;
        }
        if &rest[4..8] == name {
            return Some(&rest[8..size]);
        }
        rest = &rest[size..];
    }
    None
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// `(frame count, duration of each)` runs, in seconds.
fn frame_durations(moov: &[u8]) -> Option<Vec<(u32, f64)>> {
    let mdia = child_box(child_box(moov, b"trak")?, b"mdia")?;
    let mdhd = child_box(mdia, b"mdhd")?;
    let timescale = be32(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 })?;
    let stts = child_box(child_box(child_box(mdia, b"minf")?, b"stbl")?, b"stts")?;
    if timescale == 0 {
        return None;
    }
    let count = be32(stts, 4)? as usize;
    (0..count.min(stts.len() / 8))
        .map(|i| Some((be32(stts, 8 + i * 8)?, f64::from(be32(stts, 12 + i * 8)?) / f64::from(timescale))))
        .collect()
}

fn frame_time(durations: &[(u32, f64)], frame: usize) -> f64 {
    let (mut left, mut t) = (frame as f64, 0.0);
    for (count, each) in durations {
        let n = left.min(f64::from(*count));
        t += n * each;
        left -= n;
        if left <= 0.0 {
            break;
        }
    }
    t
}

/// NAL bytes starting at the NAL header.
fn decode_sei(nal: &[u8]) -> Option<DrivePoint> {
    if nal.len() < 6 || nal[1] != 5 {
        return None;
    }
    let pad = nal[3..].iter().take_while(|b| **b == PADDING).count();
    let marker = 3 + pad;
    if pad == 0 || nal.get(marker) != Some(&MARKER) || marker + 1 >= nal.len() {
        return None;
    }
    let msg: Vec<u8> = message_bytes(&nal[..nal.len() - 1], marker + 1).map(|(_, b)| b).collect();
    decode_message(&msg)
}

/// The bytes of a message with their places in `buf`. H.264 puts a 3 behind two zeros in a row, so that
/// nothing looks like the start of a picture; those are left out.
fn message_bytes(buf: &[u8], from: usize) -> impl Iterator<Item = (usize, u8)> + '_ {
    let mut zeros = 0;
    buf[from..].iter().enumerate().filter_map(move |(i, &b)| {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            return None;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        Some((from + i, b))
    })
}

/// How much a piece of a clip has to show on both sides of what is sent, so that every message in it
/// can be read in full. They are about 100 bytes long.
pub const EDGE: usize = 1024;

/// Turns the coordinates in any piece of a clip into numbers that are no place on earth. Nothing else
/// changes, the length neither. It looks for the messages themselves and not through the index of the
/// file, so it works from any point on, and for a clip that was cut off as well.
pub fn hide_places(buf: &mut [u8]) {
    let mut from = 1;
    while let Some(i) = buf.get(from..).and_then(|b| b.iter().position(|b| *b == MARKER)) {
        let marker = from + i;
        from = marker + 1;
        for i in coordinate_bytes(buf, marker) {
            buf[i] = PADDING;
        }
    }
}

/// Where the coordinates are written in the message behind this marker. Empty if there is none.
fn coordinate_bytes(buf: &[u8], marker: usize) -> Vec<usize> {
    fn number(msg: &mut impl Iterator<Item = (usize, u8)>) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (_, b) = msg.next()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut hide = Vec::new();
    let run = buf[..marker].iter().rev().take_while(|b| **b == PADDING).count();
    // `5, size, 0x42…, 0x69`, and the size itself may look like more padding.
    let (size, pad) = match buf[..marker - run] {
        [.., 5, 0xff, n] if run > 0 => (255 + usize::from(n), run),
        [.., 5, n] if run > 0 => (usize::from(n), run),
        [.., 5] if run > 1 => (usize::from(PADDING), run - 1),
        _ => return hide,
    };
    let mut msg = message_bytes(buf, marker + 1).take(size.saturating_sub(pad + 1));
    let mut last = 0;
    while let Some(key) = number(&mut msg) {
        let (field, kind) = (key >> 3, key & 7);
        // Written in order. Anything else is a picture that happens to look like a message.
        if field <= last {
            break;
        }
        last = field;
        let len = match kind {
            0 if number(&mut msg).is_some() => continue,
            1 => 8,
            2 => number(&mut msg).map_or(usize::MAX, |n| n as usize),
            5 => 4,
            _ => break,
        };
        let value: Vec<(usize, u8)> = msg.by_ref().take(len).collect();
        let limit = match (field, kind) {
            (11, 1) => 90.0,
            (12, 1) => 180.0,
            _ => continue,
        };
        let Ok(bytes) = <[u8; 8]>::try_from(value.iter().map(|(_, b)| *b).collect::<Vec<_>>()) else { break };
        if !(1e-6..=limit).contains(&f64::from_le_bytes(bytes).abs()) {
            continue;
        }
        // The two zeros in front of an inserted 3 stay, or that 3 would become part of the message.
        let guarded = |i: usize| value.windows(2).any(|w| w[1].0 - w[0].0 > 1 && (w[0].0 == i || w[0].0 == i + 1));
        hide.extend(value.iter().map(|(i, _)| *i).filter(|i| !guarded(*i)));
    }
    hide
}

fn varint(buf: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = buf.split_first()?;
        *buf = rest;
        value |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn take<'a>(buf: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    if n > buf.len() {
        return None;
    }
    let (head, rest) = buf.split_at(n);
    *buf = rest;
    Some(head)
}

fn decode_message(mut buf: &[u8]) -> Option<DrivePoint> {
    // Protobuf omits zero values, so an absent gear means Park.
    let mut p = DrivePoint { gear: Some("park"), ..DrivePoint::default() };
    let (mut lat, mut lon) = (0f64, 0f64);
    while !buf.is_empty() {
        let key = varint(&mut buf)?;
        let field = key >> 3;
        match key & 7 {
            0 => {
                let v = varint(&mut buf)?;
                match field {
                    2 => p.gear = ["park", "drive", "reverse", "neutral"].get(v as usize).copied(),
                    7 => p.blinker_left = v != 0,
                    8 => p.blinker_right = v != 0,
                    9 => p.brake = v != 0,
                    10 => p.assist = ["", "fsd", "autosteer", "tacc"].get(v as usize).copied().filter(|a| !a.is_empty()),
                    _ => {}
                }
            }
            1 => {
                let v = f64::from_le_bytes(take(&mut buf, 8)?.try_into().ok()?);
                match field {
                    11 => lat = v,
                    12 => lon = v,
                    13 => p.heading_deg = v as f32,
                    _ => {}
                }
            }
            2 => {
                let n = varint(&mut buf)?;
                take(&mut buf, usize::try_from(n).ok()?)?;
            }
            5 => {
                let v = f32::from_le_bytes(take(&mut buf, 4)?.try_into().ok()?);
                match field {
                    4 => p.speed_kph = v * 3.6,
                    6 => p.steering_deg = v,
                    _ => {}
                }
            }
            _ => return None,
        }
    }
    if !p.speed_kph.is_finite() || !p.steering_deg.is_finite() || !p.heading_deg.is_finite() {
        return None;
    }
    if (lat, lon) != (0.0, 0.0) && lat.abs() <= 90.0 && lon.abs() <= 180.0 {
        (p.lat, p.lon) = (Some(lat), Some(lon));
    }
    Some(p)
}

/// Blocking: walks the whole clip. Returns an empty `points` list when the clip has no driving data.
pub fn read_drive_data(path: &Path) -> io::Result<ClipDriveData> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let (moov_start, moov_end) = find_top_box(&mut f, len, b"moov")?;
    if moov_end - moov_start > MAX_MOOV_BYTES {
        return Err(bad("index too large"));
    }
    let mut moov = vec![0u8; (moov_end - moov_start) as usize];
    f.seek(SeekFrom::Start(moov_start))?;
    f.read_exact(&mut moov)?;
    let durations = frame_durations(&moov).ok_or_else(|| bad("no frame times"))?;

    let (mdat_start, mdat_end) = find_top_box(&mut f, len, b"mdat")?;
    let mut r = BufReader::with_capacity(4096, f);
    r.seek(SeekFrom::Start(mdat_start))?;
    let mut pos = mdat_start;
    let mut out = ClipDriveData::default();
    let mut pending = None;
    for _ in 0..MAX_NALS {
        if pos + 6 > mdat_end {
            break;
        }
        let mut head = [0u8; 6];
        r.read_exact(&mut head)?;
        let size = u32::from_be_bytes(head[..4].try_into().unwrap());
        let next = pos + 4 + u64::from(size);
        if size < 2 || next > mdat_end {
            break;
        }
        let mut consumed = 2u32;
        match head[4] & 0x1f {
            6 if size <= MAX_SEI_BYTES => {
                let mut nal = vec![0u8; size as usize];
                nal[..2].copy_from_slice(&head[4..]);
                r.read_exact(&mut nal[2..])?;
                consumed = size;
                pending = decode_sei(&nal).or(pending);
            }
            // First slice of a picture: `first_mb_in_slice` is 0, coded as a leading 1 bit.
            1 | 5 if head[5] & 0x80 != 0 => {
                if let Some(mut p) = pending.take() {
                    p.t = frame_time(&durations, out.frames);
                    if out.points.last().is_none_or(|last: &DrivePoint| p.t - last.t >= MIN_POINT_GAP_S - 1e-6) {
                        out.points.push(p);
                    }
                }
                out.frames += 1;
            }
            _ => {}
        }
        r.seek_relative(i64::from(size - consumed))?;
        pos = next;
    }
    out.duration_s = frame_time(&durations, usize::MAX);
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn boxed(name: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut v = ((content.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(name);
        v.extend_from_slice(content);
        v
    }

    fn sei(speed_mps: f32, lat: f64, lon: f64, pad: usize) -> Vec<u8> {
        let mut msg = vec![0x08, 1, 0x10, 1, 0x25];
        msg.extend_from_slice(&speed_mps.to_le_bytes());
        msg.extend_from_slice(&[0x48, 1, 0x50, 1, 0x59]);
        msg.extend_from_slice(&lat.to_le_bytes());
        msg.push(0x61);
        msg.extend_from_slice(&lon.to_le_bytes());
        msg.push(0x69);
        msg.extend_from_slice(&271.5f64.to_le_bytes());
        let len = msg.len();
        let mut escaped = Vec::new();
        let mut zeros = 0;
        for b in msg {
            if zeros >= 2 && b <= 3 {
                escaped.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            escaped.push(b);
        }
        let mut nal = vec![0x06, 5, (len + pad + 1) as u8];
        nal.resize(3 + pad, 0x42);
        nal.push(0x69);
        nal.extend(escaped);
        nal.push(0x80);
        nal
    }

    /// A structurally valid clip: 10 fps, driving data on every frame.
    pub fn sample_clip(frames: u32) -> Vec<u8> {
        let mut mdhd = vec![0u8; 12];
        mdhd.extend_from_slice(&1000u32.to_be_bytes());
        mdhd.extend_from_slice(&[0; 8]);
        let mut stts = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stts.extend_from_slice(&frames.to_be_bytes());
        stts.extend_from_slice(&100u32.to_be_bytes());
        let stbl = boxed(b"stbl", &boxed(b"stts", &stts));
        let mdia = [boxed(b"mdhd", &mdhd), boxed(b"minf", &stbl)].concat();
        let moov = boxed(b"moov", &boxed(b"trak", &boxed(b"mdia", &mdia)));
        let mut mdat = Vec::new();
        for i in 0..frames {
            for nal in [sei(10.0 + i as f32, 31.25, 121.5, 3), vec![if i == 0 { 0x65 } else { 0x41 }, 0x9a, 1, 2, 3]] {
                mdat.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                mdat.extend(nal);
            }
        }
        [boxed(b"ftyp", b"mp42\0\0\0\0"), boxed(b"mdat", &mdat), moov].concat()
    }

    #[test]
    fn reads_speed_gear_and_position_per_frame() {
        let p = std::env::temp_dir().join(format!("evuios_sei_{}.mp4", std::process::id()));
        std::fs::write(&p, sample_clip(10)).unwrap();
        let d = read_drive_data(&p).unwrap();
        assert_eq!(d.frames, 10);
        assert!((d.duration_s - 1.0).abs() < 1e-9);
        // 10 fps thinned to 5 points per second.
        assert_eq!(d.points.len(), 5);
        assert!((d.points[1].t - 0.2).abs() < 1e-9);
        assert!((d.points[1].speed_kph - 43.2).abs() < 1e-3);
        assert_eq!((d.points[0].gear, d.points[0].assist, d.points[0].brake), (Some("drive"), Some("fsd"), true));
        assert_eq!((d.points[0].lat, d.points[0].lon), (Some(31.25), Some(121.5)));

        // Truncated, encrypted-looking and hostile input must fail cleanly.
        let whole = sample_clip(10);
        for cut in 0..whole.len() {
            std::fs::write(&p, &whole[..cut]).unwrap();
            let _ = read_drive_data(&p);
        }
        for i in 0..whole.len() {
            let mut broken = whole.clone();
            broken[i] ^= 0xff;
            std::fs::write(&p, &broken).unwrap();
            let _ = read_drive_data(&p);
        }
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_hidden_place_is_gone_and_everything_else_is_still_there() {
        // Round numbers have inserted bytes in them, long ones do not. Paris and the size 0x42 are there on purpose.
        let places = [(31.25, 121.5), (48.858_370_1, 2.294_481_3), (-33.856_784, -0.000_2), (1.0, 2.0), (31.230_416, 121.473_701)];
        for (lat, lon) in places {
            for pad in 1..60 {
                let before = sei(12.5, lat, lon, pad);
                let mut after = before.clone();
                hide_places(&mut after);
                assert_eq!(after.len(), before.len());
                let (was, now) = (decode_sei(&before).unwrap(), decode_sei(&after).expect("still a message"));
                assert_eq!((was.lat, was.lon), (Some(lat), Some(lon)));
                assert_eq!(now, DrivePoint { lat: None, lon: None, ..was.clone() }, "{lat} {lon} {pad}");
                assert!(!after.windows(8).any(|w| w == lat.to_le_bytes() || w == lon.to_le_bytes()));
                // Nothing may begin to look like the start of a picture.
                let starts = |b: &[u8]| b.windows(3).filter(|w| w[..2] == [0, 0] && w[2] < 3).count();
                assert_eq!(starts(&after[4 + pad..]), 0);
            }
        }
    }

    #[test]
    fn a_place_is_hidden_wherever_a_piece_begins_and_pictures_stay_as_they_are() {
        let clip = sample_clip(40);
        let mut whole = clip.clone();
        hide_places(&mut whole);
        assert!(whole != clip);
        let mut again = whole.clone();
        hide_places(&mut again);
        assert!(again == whole);
        for size in [1, 7, 64, 1000] {
            let mut out = Vec::new();
            for from in (0..clip.len()).step_by(size) {
                let (a, b) = (from.saturating_sub(EDGE), (from + size + EDGE).min(clip.len()));
                let mut piece = clip[a..b].to_vec();
                hide_places(&mut piece);
                out.extend_from_slice(&piece[from - a..(from - a + size).min(piece.len())]);
            }
            assert!(out == whole, "pieces of {size}");
        }
        // Four megabytes that could be anything.
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let noise: Vec<u8> = (0..4 << 20).map(|_| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 32) as u8 }).collect();
        let mut after = noise.clone();
        hide_places(&mut after);
        assert!(after == noise);
    }
}
