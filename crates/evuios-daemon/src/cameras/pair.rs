//! HW3 Octa can contain cabin video. Only an independently encoded pair of crops
//! may reach the broadcast channel. No input metadata or encoded bytes are reused.
use super::{
    HOLD, LOOK, LiveH264Frame, PickedCamera, Pillar, RtpH264Assembler, bind_shared_camera_udp,
    picked,
};
use std::collections::VecDeque;
use std::io::{Error, Result};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{broadcast, mpsc};
use tokio::time::{sleep, timeout};

const GST: &str = "/usr/bin/gst-launch-1.0";
const WIDTH: usize = 1280;
const HEIGHT: usize = 960;
const SIDE: usize = 368;
const ROWS: usize = 256;
const LEFT: usize = 32;
const TOP: usize = (HEIGHT - ROWS) / 2;
const RAW_SIZE: usize = WIDTH * HEIGHT * 3 / 2;
const PAIR_SIZE: usize = SIDE * 2 * ROWS * 3 / 2;
const LATE: Duration = Duration::from_secs(3);

pub(super) fn available() -> bool {
    Path::new(GST).is_file()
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

fn pipe(elements: &str) -> Result<(Child, ChildStdin, ChildStdout)> {
    let mut cmd = Command::new(GST);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args(["-q", "fdsrc", "fd=0", "!"])
        .args(elements.split_ascii_whitespace())
        .args(["!", "fdsink", "fd=1", "sync=false"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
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
    Ok((child, input, output))
}

async fn transcode(
    mut input: mpsc::Receiver<LiveH264Frame>,
    tx: &broadcast::Sender<LiveH264Frame>,
) -> Result<()> {
    let (_decoder, mut source, mut raw) = pipe(&format!(
        "video/x-h264,stream-format=byte-stream ! h264parse ! avdec_h264 max-threads=2 ! video/x-raw,format=I420,width={WIDTH},height={HEIGHT}"
    ))?;
    let (_encoder, mut cropped, mut encoded) = pipe(&format!(
        "rawvideoparse format=i420 width={} height={ROWS} framerate=24/1 ! x264enc speed-preset=ultrafast tune=zerolatency threads=2 key-int-max=24 bitrate=1300 ! video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au ! rtph264pay config-interval=-1 ! rtpstreampay",
        SIDE * 2
    ))?;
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
        let mut assembler = RtpH264Assembler::default();
        let mut packet = [0; 2048];
        loop {
            let len = timeout(LATE, encoded.read_u16()).await?? as usize;
            if !(12..=packet.len()).contains(&len) {
                return Err(Error::other("bad encoder packet"));
            }
            encoded.read_exact(&mut packet[..len]).await?;
            for frame in assembler.push_rtp_packet(&packet[..len]) {
                if tx.send(frame).is_err() {
                    return Ok(());
                }
            }
        }
    };
    tokio::select! { r=feed=>r, r=crop=>r, r=send=>r }
}

async fn confirmed(car: &PickedCamera, p: Pillar) -> Result<bool> {
    let state = timeout(Duration::from_millis(350), car.look()).await??;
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
    loop {
        tokio::select! {
            biased;
            _ = look.tick() => {
                let at = Instant::now();
                if !confirmed(car, Pillar::Pair).await? { return Err(Error::other("source changed")); }
                while held.front().is_some_and(|(t,_)| at.duration_since(*t) >= HOLD) {
                    let (_,frame) = held.pop_front().unwrap();
                    input.try_send(frame).map_err(|_| Error::other("decoder stalled"))?;
                }
            }
            got = socket.recv(&mut buf) => {
                let n = got?;
                if n < 12 { continue; }
                let time = u32::from_be_bytes(buf[4..8].try_into().unwrap());
                if ts.replace(time) != Some(time) { bytes = 0; }
                bytes += n;
                if bytes > 2*1024*1024 || held.len() >= 32 { return Err(Error::other("oversized camera input")); }
                for frame in assembler.push_rtp_packet(&buf[..n]) {
                    held.push_back((Instant::now(),frame));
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
    let stream = async {
        settled(car, Pillar::Pair).await?;
        let (input, output) = mpsc::channel(16);
        tokio::select! { biased; r=collect(car,input)=>r, r=transcode(output,tx)=>r }
    };
    tokio::select! {
        r = stream => r,
        _ = tx.closed() => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
