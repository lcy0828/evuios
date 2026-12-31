//! HW3 Octa can contain cabin video. Only an independently encoded pair of crops
//! may reach the broadcast channel. No input metadata or encoded bytes are reused.
use super::{
    HOLD, LOOK, LiveH264Frame, PickedCamera, Pillar, RtpH264Assembler, bind_shared_camera_udp,
    picked,
};
use std::collections::VecDeque;
use std::io::{Error, Result};
use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{broadcast, mpsc};
use tokio::time::{sleep, timeout};

const GST: &str = "/usr/bin/gst-launch-1.0";
const GST_INSPECT: &str = "/usr/bin/gst-inspect-1.0";
const FFMPEG: &str = "/usr/bin/ffmpeg";
const WIDTH: usize = 1280;
const HEIGHT: usize = 960;
const SIDE: usize = 368;
const ROWS: usize = 256;
const LEFT: usize = 32;
const TOP: usize = (HEIGHT - ROWS) / 2;
const RAW_SIZE: usize = WIDTH * HEIGHT * 3 / 2;
const PAIR_SIZE: usize = SIDE * 2 * ROWS * 3 / 2;
const STARTUP_LATE: Duration = Duration::from_secs(10);
const LATE: Duration = Duration::from_secs(5);
const CONFIRM_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GstDec {
    Avdec,
    Openh264,
    Vaapi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GstEnc {
    X264,
    Openh264,
    Vaapi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FfmpegEnc {
    Libx264,
    Libopenh264,
    Vaapi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Gst { dec: GstDec, enc: GstEnc },
    Ffmpeg { enc: FfmpegEnc },
}

fn gst_has(element: &str) -> bool {
    StdCommand::new(GST_INSPECT)
        .env("GST_REGISTRY", "/tmp/evuios-gst-registry.bin")
        .env("HOME", "/tmp")
        .arg(element)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn probe_backend() -> Option<Backend> {
    if Path::new(GST).is_file() {
        if Path::new(GST_INSPECT).is_file() {
            if gst_has("h264parse") && gst_has("rawvideoparse") && gst_has("rtph264pay") && gst_has("rtpstreampay") {
                let dec = if gst_has("avdec_h264") {
                    Some(GstDec::Avdec)
                } else if gst_has("openh264dec") {
                    Some(GstDec::Openh264)
                } else if gst_has("vaapih264dec") && Path::new("/dev/dri/renderD128").exists() {
                    Some(GstDec::Vaapi)
                } else {
                    None
                };
                let enc = if gst_has("x264enc") {
                    Some(GstEnc::X264)
                } else if gst_has("openh264enc") {
                    Some(GstEnc::Openh264)
                } else if gst_has("vaapih264enc") && Path::new("/dev/dri/renderD128").exists() {
                    Some(GstEnc::Vaapi)
                } else {
                    None
                };
                if let (Some(dec), Some(enc)) = (dec, enc) {
                    tracing::info!(?dec, ?enc, "B-pillar pair transcode using GStreamer");
                    return Some(Backend::Gst { dec, enc });
                }
            }
        }
    }
    if Path::new(FFMPEG).is_file() {
        if let Ok(out) = StdCommand::new(FFMPEG)
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let enc = if text.contains(" libx264") {
                Some(FfmpegEnc::Libx264)
            } else if text.contains(" h264_vaapi") && Path::new("/dev/dri/renderD128").exists() {
                Some(FfmpegEnc::Vaapi)
            } else if text.contains(" libopenh264") {
                Some(FfmpegEnc::Libopenh264)
            } else {
                None
            };
            if let Some(enc) = enc {
                tracing::info!(?enc, "B-pillar pair transcode using FFmpeg");
                return Some(Backend::Ffmpeg { enc });
            }
        }
    }
    tracing::warn!("B-pillar pair transcode unavailable: no working H.264 encoder in GStreamer or FFmpeg");
    None
}

fn detected_backend() -> Option<Backend> {
    static BACKEND: OnceLock<Option<Backend>> = OnceLock::new();
    *BACKEND.get_or_init(probe_backend)
}

pub(super) fn available() -> bool {
    detected_backend().is_some()
}

// Each crop is inside the measured 56/64 by 40/48 inner area of its cell.
// Use fixed packed I420 caps with no scaler. Copy Y, U and V separately.
fn extract(grid: &[u8], pair: &mut [u8]) {
    let mut src = 0;
    let mut dst = 0;
    for d in [1, 2, 2] {
        let stride = WIDTH / d;
        let n = SIDE / d;
        for y in TOP / d..(TOP + ROWS) / d {
            let row = src + y * stride;
            for x in [LEFT / d, stride - LEFT / d - n] {
                pair[dst..dst + n].copy_from_slice(&grid[row + x..row + x + n]);
                dst += n;
            }
        }
        src += stride * (HEIGHT / d);
    }
    debug_assert_eq!(dst, PAIR_SIZE);
}

fn spawn_pipe(program: &str, args: &[String]) -> Result<(Child, ChildStdin, ChildStdout)> {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/tmp")
        .env("XDG_CACHE_HOME", "/tmp")
        .env("GST_REGISTRY", "/tmp/evuios-gst-registry.bin")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: async-signal-safe rlimit restore between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            crate::procs::usual_files();
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    let input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    if let Some(err_pipe) = child.stderr.take() {
        let prog = program.to_owned();
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = err_pipe.take(4096).read_to_end(&mut buf).await;
            let msg = String::from_utf8_lossy(&buf).trim().to_owned();
            if !msg.is_empty() {
                tracing::warn!(program = %prog, stderr = %msg, "B-pillar transcode pipe stderr");
            }
        });
    }
    Ok((child, input, output))
}

fn gst_pipe(elements: &str) -> Result<(Child, ChildStdin, ChildStdout)> {
    let mut args = vec!["-q".into(), "fdsrc".into(), "fd=0".into(), "!".into()];
    args.extend(elements.split_ascii_whitespace().map(str::to_owned));
    args.extend(["!".into(), "fdsink".into(), "fd=1".into(), "sync=false".into()]);
    spawn_pipe(GST, &args)
}

/// Splits a raw Annex-B H.264 byte stream (from FFmpeg stdout) into self-contained `LiveH264Frame`s.
struct AnnexBSplitter {
    buf: Vec<u8>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    codec_str: String,
    frame_no: u32,
}

impl Default for AnnexBSplitter {
    fn default() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            sps: None,
            pps: None,
            codec_str: "avc1.42e01f".into(),
            frame_no: 0,
        }
    }
}

impl AnnexBSplitter {
    fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
        let mut i = from;
        while i + 3 < data.len() {
            if data[i] == 0 && data[i + 1] == 0 {
                if data[i + 2] == 1 {
                    return Some((i, 3));
                }
                if data[i + 2] == 0 && data[i + 3] == 1 {
                    return Some((i, 4));
                }
            }
            i += 1;
        }
        None
    }

    fn push(&mut self, chunk: &[u8]) -> Vec<LiveH264Frame> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            let Some((first_pos, first_len)) = Self::find_start_code(&self.buf, 0) else {
                if self.buf.len() > 4 {
                    self.buf.drain(..self.buf.len() - 4);
                }
                break;
            };
            let nal_start = first_pos + first_len;
            let Some((next_pos, _)) = Self::find_start_code(&self.buf, nal_start) else {
                if first_pos > 0 {
                    self.buf.drain(..first_pos);
                }
                break;
            };
            let nal = self.buf[nal_start..next_pos].to_vec();
            self.buf.drain(..next_pos);
            if nal.is_empty() {
                continue;
            }
            let nt = nal[0] & 0x1F;
            match nt {
                7 => {
                    if nal.len() >= 4 {
                        self.codec_str = format!("avc1.{:02x}{:02x}{:02x}", nal[1], nal[2], nal[3]);
                    }
                    self.sps = Some(nal);
                }
                8 => {
                    self.pps = Some(nal);
                }
                1 | 5 => {
                    let is_idr = nt == 5;
                    let mut annexb = Vec::with_capacity(nal.len() + 64);
                    if is_idr {
                        if let Some(sps) = &self.sps {
                            annexb.extend_from_slice(&[0, 0, 0, 1]);
                            annexb.extend_from_slice(sps);
                        }
                        if let Some(pps) = &self.pps {
                            annexb.extend_from_slice(&[0, 0, 0, 1]);
                            annexb.extend_from_slice(pps);
                        }
                    }
                    annexb.extend_from_slice(&[0, 0, 0, 1]);
                    annexb.extend_from_slice(&nal);
                    let ts_ms = self.frame_no.wrapping_mul(42);
                    self.frame_no = self.frame_no.wrapping_add(1);
                    out.push(LiveH264Frame {
                        is_keyframe: is_idr,
                        timestamp_ms: ts_ms,
                        codec_str: self.codec_str.clone(),
                        annexb: Arc::new(annexb),
                    });
                }
                _ => {}
            }
        }
        out
    }
}

async fn transcode(
    backend: Backend,
    mut input: mpsc::Receiver<LiveH264Frame>,
    tx: &broadcast::Sender<LiveH264Frame>,
) -> Result<()> {
    let ((_decoder, mut source, mut raw), (_encoder, mut cropped, mut encoded), is_gst) = match backend {
        Backend::Gst { dec, enc } => {
            let dec_el = match dec {
                GstDec::Avdec => "avdec_h264 max-threads=2",
                GstDec::Openh264 => "openh264dec",
                GstDec::Vaapi => "vaapih264dec ! videoconvert",
            };
            let enc_el = match enc {
                GstEnc::X264 => "x264enc speed-preset=ultrafast tune=zerolatency threads=2 key-int-max=24 bitrate=1300",
                GstEnc::Openh264 => "openh264enc gop-size=24 bitrate=1300000",
                GstEnc::Vaapi => "videoconvert ! vaapih264enc rate-control=cbr bitrate=1300 keyframe-period=24",
            };
            let dec_pipe = gst_pipe(&format!(
                "video/x-h264,stream-format=byte-stream ! h264parse ! {dec_el} ! video/x-raw,format=I420,width={WIDTH},height={HEIGHT}"
            ))?;
            let enc_pipe = gst_pipe(&format!(
                "rawvideoparse format=i420 width={} height={ROWS} framerate=24/1 ! {enc_el} ! video/x-h264,stream-format=byte-stream,alignment=au ! rtph264pay config-interval=-1 ! rtpstreampay",
                SIDE * 2
            ))?;
            (dec_pipe, enc_pipe, true)
        }
        Backend::Ffmpeg { enc } => {
            let dec_args: Vec<String> = [
                "-hide_banner", "-loglevel", "error",
                "-f", "h264", "-i", "pipe:0",
                "-f", "rawvideo", "-pix_fmt", "yuv420p",
                "-s", &format!("{WIDTH}x{HEIGHT}"),
                "pipe:1",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect();
            let pair_size = format!("{}x{ROWS}", SIDE * 2);
            let enc_args: Vec<String> = match enc {
                FfmpegEnc::Libx264 => [
                    "-hide_banner", "-loglevel", "error",
                    "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", &pair_size, "-r", "24", "-i", "pipe:0",
                    "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
                    "-profile:v", "baseline", "-g", "24", "-b:v", "1300k",
                    "-f", "h264", "pipe:1",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
                FfmpegEnc::Libopenh264 => [
                    "-hide_banner", "-loglevel", "error",
                    "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", &pair_size, "-r", "24", "-i", "pipe:0",
                    "-c:v", "libopenh264", "-g", "24", "-b:v", "1300k",
                    "-f", "h264", "pipe:1",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
                FfmpegEnc::Vaapi => [
                    "-hide_banner", "-loglevel", "error",
                    "-vaapi_device", "/dev/dri/renderD128",
                    "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", &pair_size, "-r", "24", "-i", "pipe:0",
                    "-vf", "format=nv12,hwupload",
                    "-c:v", "h264_vaapi", "-g", "24", "-b:v", "1300k",
                    "-f", "h264", "pipe:1",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            };
            (spawn_pipe(FFMPEG, &dec_args)?, spawn_pipe(FFMPEG, &enc_args)?, false)
        }
    };

    let feed = async {
        let mut started = false;
        while let Some(f) = input.recv().await {
            if !started && !f.is_keyframe {
                continue;
            }
            started = true;
            source.write_all(&f.annexb).await?;
        }
        Err::<(), _>(Error::other("camera stopped"))
    };
    let crop = async {
        let mut grid = vec![0; RAW_SIZE];
        let mut pair = vec![0; PAIR_SIZE];
        loop {
            raw.read_exact(&mut grid).await?;
            extract(&grid, &mut pair);
            cropped.write_all(&pair).await?;
        }
    };
    let send = async {
        let mut got_first = false;
        if is_gst {
            let mut assembler = RtpH264Assembler::default();
            let mut packet = [0; 2048];
            loop {
                let wait = if got_first { LATE } else { STARTUP_LATE };
                let len = timeout(wait, encoded.read_u16()).await?? as usize;
                if !(12..=packet.len()).contains(&len) {
                    return Err(Error::other("bad encoder packet"));
                }
                encoded.read_exact(&mut packet[..len]).await?;
                for frame in assembler.push_rtp_packet(&packet[..len]) {
                    got_first = true;
                    if tx.send(frame).is_err() {
                        return Ok(());
                    }
                }
            }
        } else {
            let mut splitter = AnnexBSplitter::default();
            let mut chunk = [0u8; 8192];
            loop {
                let wait = if got_first { LATE } else { STARTUP_LATE };
                let n = timeout(wait, encoded.read(&mut chunk)).await??;
                if n == 0 {
                    return Err(Error::other("ffmpeg encoder exited"));
                }
                for frame in splitter.push(&chunk[..n]) {
                    got_first = true;
                    if tx.send(frame).is_err() {
                        return Ok(());
                    }
                }
            }
        }
    };
    tokio::select! { r = feed => r, r = crop => r, r = send => r }
}

async fn confirmed(car: &PickedCamera, p: Pillar) -> Result<bool> {
    let state = timeout(CONFIRM_TIMEOUT, car.look()).await??;
    if !state.is_wanted(p) {
        return Err(Error::other("request changed"));
    }
    Ok(state.is_showing(p))
}

async fn collect(car: &PickedCamera, input: mpsc::Sender<LiveH264Frame>) -> Result<()> {
    let socket = bind_shared_camera_udp(picked::PORT).map_err(Error::other)?;
    let mut assembler = RtpH264Assembler::default();
    let mut buf = vec![0; 65536];
    let mut look = tokio::time::interval(LOOK);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut held: VecDeque<(Instant, LiveH264Frame)> = VecDeque::new();
    let mut bytes = 0usize;
    let mut ts = None;
    let mut transient_err = 0u8;
    loop {
        tokio::select! {
            biased;
            _ = look.tick() => {
                let at = Instant::now();
                match confirmed(car, Pillar::Pair).await {
                    Ok(true) => {
                        transient_err = 0;
                    }
                    Ok(false) => return Err(Error::other("source changed")),
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut && transient_err < 2 => {
                        transient_err += 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
                while held.front().is_some_and(|(t, _)| at.duration_since(*t) >= HOLD) {
                    let (_, frame) = held.pop_front().unwrap();
                    match input.try_send(frame) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            // Drop excess frames while the transcoder warms up instead of killing the stream.
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            return Err(Error::other("decoder stopped"));
                        }
                    }
                }
            }
            got = socket.recv(&mut buf) => {
                let n = got?;
                if n < 12 { continue; }
                let time = u32::from_be_bytes(buf[4..8].try_into().unwrap());
                if ts.replace(time) != Some(time) { bytes = 0; }
                bytes += n;
                if bytes > 2 * 1024 * 1024 { return Err(Error::other("oversized camera input")); }
                for frame in assembler.push_rtp_packet(&buf[..n]) {
                    while held.len() >= 32 {
                        held.pop_front();
                    }
                    held.push_back((Instant::now(), frame));
                }
            }
        }
    }
}

// After switching in either direction, open a fresh socket only once the
// old source has drained. Frames waiting during a switch are never accepted.
pub(super) async fn settled(car: &PickedCamera, p: Pillar) -> Result<()> {
    timeout(LATE, async {
        while !confirmed(car, p).await? {
            sleep(LOOK).await;
        }
        sleep(HOLD).await;
        if !confirmed(car, p).await? {
            return Err(Error::other("unstable source"));
        }
        Ok(())
    })
    .await?
}

pub(super) async fn run(car: &PickedCamera, tx: &broadcast::Sender<LiveH264Frame>) -> Result<()> {
    if !car.has_grid() {
        return Err(Error::other("unknown layout"));
    }
    let Some(backend) = detected_backend() else {
        return Err(Error::other("no transcoder available"));
    };
    let stream = async {
        settled(car, Pillar::Pair).await?;
        let (input, output) = mpsc::channel(32);
        tokio::select! { biased; r = collect(car, input) => r, r = transcode(backend, output, tx) => r }
    };
    let res = tokio::select! {
        r = stream => r,
        _ = tx.closed() => Ok(()),
    };
    if let Err(ref e) = res {
        tracing::warn!(error = %e, "B-pillar pair pipeline ended");
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annexb_splitter_reassembles_sps_pps_and_idr_frames() {
        let mut s = AnnexBSplitter::default();
        let stream: Vec<u8> = [
            &[0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f][..],
            &[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80],
            &[0, 0, 0, 1, 0x65, 0x88, 0xaa],
            &[0, 0, 0, 1, 0x41, 0x9a, 0xbb],
            &[0, 0, 0, 1, 0x09, 0x10],
        ]
        .concat();
        let frames = s.push(&stream);
        assert_eq!(frames.len(), 2);
        assert!(frames[0].is_keyframe);
        assert_eq!(frames[0].codec_str, "avc1.42e01f");
        assert!(frames[0].annexb.starts_with(&[0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f]));
        assert!(!frames[1].is_keyframe);
        assert_eq!(frames[1].annexb.as_slice(), &[0, 0, 0, 1, 0x41, 0x9a, 0xbb]);
    }

    #[test]
    fn every_byte_is_from_the_expected_side_and_plane() {
        let mut output = vec![0; PAIR_SIZE];
        for other in [0, 254] {
            let mut grid = vec![other; RAW_SIZE];
            let mut base = 0;
            let mut want = Vec::new();
            for (plane, d) in [1, 2, 2].into_iter().enumerate() {
                let w = WIDTH / d;
                for y in 0..HEIGHT / d {
                    for (side, x) in [32 / d, 880 / d].into_iter().enumerate() {
                        if (352 / d..608 / d).contains(&y) {
                            let v = 1 + (plane * 70 + side * 30 + y % 29) as u8;
                            grid[base + x..base + x + 368 / d].fill(v);
                            want.resize(want.len() + 368 / d, v);
                        }
                    }
                    base += w;
                }
            }
            output.fill(255);
            extract(&grid, &mut output);
            assert!(output == want);
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn the_actual_source_must_stay_confirmed_in_both_directions() {
    use evuios_vehicle::fake::{Signals, start};
    use std::sync::{Arc, Mutex};
    let root = std::env::temp_dir().join(format!("evt-grid-check-{}", std::process::id()));
    std::fs::create_dir_all(root.join("var/etc")).unwrap();
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::write(root.join("var/etc/dashw"), "4").unwrap();
    let picked = PickedCamera::new(&root, &root);
    assert!(!picked.has_grid());
    std::fs::write(root.join("etc/customer-version"), "2026.26.200.11\n").unwrap();
    assert!(picked.has_grid());
    let state = Arc::new(Mutex::new(Signals::default()));
    let bus = start(&root.join("var/run/dbus/system_bus_socket"), state.clone());
    let active = |s: &str| {
        state
            .lock()
            .unwrap()
            .now
            .insert("GUI_selectableCameraActive".into(), s.into());
    };
    for (number, side) in [(10, Pillar::Pair), (5, Pillar::Left), (7, Pillar::Right)] {
        state.lock().unwrap().turn(0, number);
        assert!(confirmed(&picked, side).await.unwrap());
        let lose = async {
            sleep(Duration::from_millis(100)).await;
            active("Selfie");
        };
        let (result, ()) = tokio::join!(settled(&picked, side), lose);
        assert!(result.is_err());
        for s in ["None", "<invalid>", "Selfie"] {
            active(s);
            assert!(!confirmed(&picked, side).await.unwrap());
        }
    }
    bus.abort();
    let _ = std::fs::remove_dir_all(root);
}
