//! End-to-end check of recordings and clips against real FFmpeg, PipeWire and VA-API:
//!
//!     cargo test --release av_sync -- --ignored --nocapture --test-threads 1
//!
//! A bright flash and a tone start together every 2 s. The tone goes to a temporary null sink, so
//! nothing can be heard.

use crate::capture::{Frame, FrameData, FrameSlot, PixFmt, Source};
use crate::config::*;
use crate::session::{EncoderSession, Output, ReplaySession};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PERIOD: f64 = 2.0;
const FLASH: f64 = 0.3;
const SIZE: (u32, u32) = (1280, 720);

struct NullSink(String, String);

impl NullSink {
    fn new(test: &str) -> NullSink {
        let name = format!("rsr_test_{test}_{}", std::process::id());
        let o = Command::new("pactl")
            .args(["load-module", "module-null-sink", &format!("sink_name={name}"), "sink_properties=priority.session=0"])
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        NullSink(name, String::from_utf8(o.stdout).unwrap().trim().into())
    }
}

impl Drop for NullSink {
    fn drop(&mut self) {
        let _ = Command::new("pactl").args(["unload-module", &self.1]).status();
    }
}

/// The first flash comes one period after the start.
fn bright(t: f64) -> bool {
    t >= PERIOD && t % PERIOD < FLASH
}

fn test_frame(gpu: bool, luma: u8, seed: u32) -> Frame {
    let data = if gpu {
        FrameData::Gpu(crate::gpu::test_frame(SIZE.0, SIZE.1, luma, seed).unwrap())
    } else {
        let mut x = seed;
        let mut noise = || {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            luma + (x >> 24) as u8 % 24
        };
        FrameData::Cpu((0..SIZE.0 * SIZE.1 * 4).map(|_| noise()).collect())
    };
    Frame { width: SIZE.0, height: SIZE.1, format: PixFmt::Bgrx, data }
}

/// 200 Hz video feed, like a game that renders faster than the recording.
fn feed(slot: Arc<FrameSlot>, gpu: bool, start: Instant, stop: Arc<AtomicBool>) {
    let frames: Vec<[Arc<Frame>; 2]> = (1..9).map(|i| [20, 200].map(|luma| Arc::new(test_frame(gpu, luma, i)))).collect();
    std::thread::spawn(move || {
        for [dark, light] in frames.iter().cycle() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            slot.put(if bright(start.elapsed().as_secs_f64()) { light.clone() } else { dark.clone() });
            std::thread::sleep(Duration::from_millis(5));
        }
    });
}

fn play_tone(sink: &str, start: Instant, stop: Arc<AtomicBool>) -> std::process::Child {
    let mut c = Command::new("pacat")
        .args(["--playback", "--format=s16le", "--rate=48000", "--channels=2", "--latency-msec=20", "-d", sink])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = c.stdin.take().unwrap();
    std::thread::spawn(move || {
        let mut sample = (start.elapsed().as_secs_f64() * 48000.0) as u64;
        while !stop.load(Ordering::SeqCst) {
            let mut buf = vec![];
            while (sample as f64) < start.elapsed().as_secs_f64() * 48000.0 {
                let t = sample as f64 / 48000.0;
                let v = if bright(t) { ((t * 1000.0 * std::f64::consts::TAU).sin() * 12000.0) as i16 } else { 0 };
                buf.extend_from_slice(&v.to_le_bytes());
                buf.extend_from_slice(&v.to_le_bytes());
                sample += 1;
            }
            if pipe.write_all(&buf).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    c
}

fn ffmpeg(file: &Path, args: &[&str]) -> Vec<u8> {
    let o = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(file).args(args).arg("-").output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    o.stdout
}

/// Times at which `on` becomes true after it was false for at least half a second.
fn edges(v: impl Iterator<Item = bool>, rate: f64) -> Vec<f64> {
    let mut out = vec![];
    let mut off_for = 0.0;
    for (i, on) in v.enumerate() {
        if on && off_for > 0.5 {
            out.push(i as f64 / rate);
        }
        off_for = if on { 0.0 } else { off_for + 1.0 / rate };
    }
    out
}

struct Report {
    /// Tone start minus flash start, in ms (positive = audio late).
    offsets: Vec<f64>,
    fps: f64,
    longest_gap_ms: f64,
}

fn analyse(name: &str, file: &Path) -> Report {
    let video = ffmpeg(file, &["-map", "0:v", "-vf", "scale=1:1:flags=area,format=gray", "-fps_mode", "cfr", "-r", "500", "-f", "rawvideo"]);
    let audio = ffmpeg(file, &["-map", "0:a", "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", "48000", "-f", "s16le"]);
    let v = edges(video.iter().map(|b| *b > 110), 500.0);
    let a = edges(audio.chunks_exact(48 * 2).map(|c| c.chunks_exact(2).any(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 2000)), 1000.0);
    let offsets = v.iter().filter_map(|v| a.iter().map(|a| (a - v) * 1000.0).min_by(|x, y| x.abs().total_cmp(&y.abs()))).filter(|d| d.abs() < 900.0).collect();
    let o = Command::new("ffprobe").args(["-v", "error", "-select_streams", "v", "-show_entries", "packet=pts_time", "-of", "csv=p=0"]).arg(file).output().unwrap();
    let mut pts: Vec<f64> = String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.trim_end_matches(',').parse().ok()).collect();
    pts.sort_by(f64::total_cmp);
    let longest = pts.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max) * 1000.0;
    let r = Report { offsets, fps: (pts.len() - 1) as f64 / (pts[pts.len() - 1] - pts[0]), longest_gap_ms: longest };
    let list: Vec<String> = r.offsets.iter().map(|o| format!("{o:.0}")).collect();
    println!("{name}: {:.1} fps, longest gap {:.0} ms, audio offset [{}] ms", r.fps, r.longest_gap_ms, list.join(" "));
    r
}

fn run(name: &str, gpu: bool, backend: Backend) {
    let _ = env_logger::builder().is_test(true).try_init();
    let sink = NullSink::new(name);
    let dir = std::env::temp_dir().join(format!("rsr-av-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let slot = Arc::new(FrameSlot::default());
    feed(slot.clone(), gpu, start, stop.clone());
    let mut tone = play_tone(&sink.0, start, stop.clone());
    std::thread::sleep(Duration::from_millis(500));

    let video = VideoParams { codec: Codec::H264, backend, width: SIZE.0, height: SIZE.1, fps: 60, bitrate_kbps: 10_000, container: Container::Mp4, ..Default::default() };
    let device = AudioDevice { name: format!("{}.monitor", sink.0), label: "test".into(), kind: AudioKind::Output, volume: 100 };
    let audio = AudioSettings { devices: vec![device], ..Default::default() };
    let available = [(Codec::H264, backend)];
    let src = Source::new(slot);
    let rec_file = dir.join("rec.mp4");
    let rec = EncoderSession::spawn("test-rec", src.clone(), None, &video, &audio, &available, Output::File(rec_file.clone()), None).unwrap();
    assert_eq!(rec.gpu, gpu);
    let replay = ReplaySession::start(src, None, &video, &audio, &available, dir.join("ring"), 9, None).unwrap();
    std::thread::sleep(Duration::from_secs(15));
    let (clip, secs) = replay.snapshot(dir.join("clip.mp4")).unwrap().run().unwrap();
    replay.stop();
    rec.stop();
    stop.store(true, Ordering::SeqCst);
    let _ = tone.kill();
    let _ = tone.wait();

    let reports = [analyse(&format!("{name} recording"), &rec_file), analyse(&format!("{name} clip"), &clip)];
    let _ = std::fs::remove_dir_all(&dir);
    assert!((secs - 9.0).abs() < 0.1);
    for r in reports {
        assert!(r.offsets.len() >= 3, "flashes or tones are missing");
        // The tone passes through pacat and the null sink first, so it may be a little late.
        assert!(r.offsets.iter().all(|o| (-30.0..=80.0).contains(o)), "audio and video are out of sync");
        assert!(r.fps > 59.0 && r.longest_gap_ms < 70.0, "frames are missing");
    }
}

#[test]
#[ignore = "needs PipeWire and VA-API, takes 20 s"]
fn av_sync_gpu() {
    run("gpu", true, Backend::Vaapi);
}

#[test]
#[ignore = "needs PipeWire, takes 20 s"]
fn av_sync_cpu() {
    run("cpu", false, Backend::Cpu);
}
