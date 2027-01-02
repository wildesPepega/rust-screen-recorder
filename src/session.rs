//! Encoder sessions: one per consumer (recording / instant replay).
//!
//! * GPU path (VA-API + DMA-BUF capture): frames are scaled and encoded on the GPU inside this
//!   process; only the compressed bitstream goes to the FFmpeg child (audio + muxing).
//! * CPU path: raw frames are piped to FFmpeg, which uploads/encodes them.

use crate::capture::{Frame, FrameData, Source};
use crate::config::{AudioSettings, Backend, Codec, Container, ReplayStorage, VideoParams};
use crate::encoders::{self, RawInput};
use crate::nut::{Epoch, NutWriter, PipeQueue};
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

pub enum Output {
    File(PathBuf),
    Segments { dir: PathBuf, seg_secs: f32 },
}

pub struct EncoderSession {
    child: Child,
    stop: Arc<AtomicBool>,
    writer: Option<std::thread::JoinHandle<()>>,
    pub started: Instant,
    epoch: Epoch,
    pub codec: Codec,
    pub container: Container,
    pub gpu: bool,
}

pub fn log_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join("rust-screen-recorder")
}

/// Segment container used for the replay ring buffer.
fn segment_format(codec: Codec, audio: &AudioSettings, container: Container) -> (&'static str, &'static str) {
    let flac = encoders::effective_audio_codec(audio.codec, container) == crate::config::AudioCodec::Flac;
    match codec {
        Codec::H264 | Codec::Hevc if !flac => ("mpegts", "ts"),
        _ => ("matroska", "mkv"),
    }
}

impl EncoderSession {
    /// `size_hint`: the size the output is planned for (e.g. the monitor in Auto mode, so a later
    /// switch to the desktop keeps full resolution). Defaults to the first frame's size.
    pub fn spawn(
        name: &str,
        src: Arc<Source>,
        size_hint: Option<(u32, u32)>,
        video: &VideoParams,
        audio: &AudioSettings,
        available: &[(Codec, Backend)],
        out: Output,
        overlays: Option<Arc<crate::overlays::OverlayHub>>,
    ) -> Result<EncoderSession> {
        let first = src
            .get()
            .wait_first(Duration::from_secs(4))
            .ok_or_else(|| anyhow!("no video frames received from KWin (is the window minimized?)"))?;
        let backend = encoders::resolve_backend(video.codec, video.backend, available)
            .ok_or_else(|| anyhow!("no working encoder for {:?} on this system", video.codec))?;
        let container = encoders::effective_container(video.codec, video.container);
        let gpu = first.is_gpu() && backend == Backend::Vaapi;
        let (ain, n_audio) = encoders::audio_input_args(audio);

        let mut cmd = encoders::ffmpeg_cmd();
        cmd.args(["-loglevel", "warning", "-y"]);
        let (base_w, base_h) = size_hint.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or((first.width, first.height));
        let input = RawInput {
            pix_fmt: if first.is_gpu() { "nv12" } else { first.format.ffmpeg() },
            width: base_w & !1,
            height: base_h & !1,
        };
        if gpu {
            // The video is already encoded; FFmpeg only adds audio and muxes.
            cmd.args(["-f", "nut", "-i", "pipe:0"]);
            cmd.args(ain);
            cmd.args(["-map", "0:v", "-c:v", "copy"]);
        } else {
            cmd.args(encoders::hw_init_args(backend));
            cmd.args(["-f", "nut", "-i", "pipe:0"]);
            cmd.args(ain);
            cmd.args(encoders::video_args(video, backend, input)?);
        }
        cmd.args(encoders::audio_output_args(audio, n_audio, container));

        match &out {
            Output::File(path) => {
                if let Some(d) = path.parent() {
                    std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
                }
                cmd.args(encoders::muxer_args(container, video.codec, true));
                cmd.arg(path);
            }
            Output::Segments { dir, seg_secs } => {
                std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
                let (fmt, ext) = segment_format(video.codec, audio, container);
                cmd.args([
                    "-f", "segment", "-segment_time", &format!("{seg_secs}"), "-segment_format", fmt,
                    "-reset_timestamps", "0",
                ]);
                if fmt == "mpegts" {
                    // Write every packet through at once instead of in 256 KiB blocks: a clip can
                    // then be cut from the running segment without waiting for it to finish.
                    cmd.args(["-segment_format_options", "flush_packets=1"]);
                }
                cmd.arg(dir.join(format!("seg_%08d.{ext}")));
            }
        }

        let ld = log_dir();
        let _ = std::fs::create_dir_all(&ld);
        let logf = std::fs::File::create(ld.join(format!("ffmpeg-{name}.log")))?;
        log::info!("starting {name} encoder: {:?}", cmd);
        cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(logf);
        let mut child = cmd.spawn().context("failed to start ffmpeg (is it installed?)")?;
        let stdin = child.stdin.take().unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let st2 = stop.clone();
        let fps_n = video.fps.max(1);
        // Enough for the time FFmpeg needs to open the audio devices.
        let frame_bytes = (input.width * input.height * 4) as usize;
        let pipe = PipeQueue::new(stdin, if gpu { 32 << 20 } else { frame_bytes * 16 })?;
        let epoch = Epoch::now();
        let writer = if gpu {
            let (ow, oh) = encoders::output_size(base_w, base_h, video.width, video.height);
            let enc = crate::gpu::GpuEncoder::new(video, ow, oh, pipe, epoch, overlays);
            std::thread::Builder::new().name(format!("gpu-enc-{name}")).spawn(move || gpu_loop(enc, src, fps_n, epoch, st2))?
        } else {
            std::thread::Builder::new()
                .name(format!("writer-{name}"))
                .spawn(move || writer_loop(pipe, src, input, fps_n, epoch, st2, overlays))?
        };

        Ok(EncoderSession {
            child,
            stop,
            writer: Some(writer),
            started: Instant::now(),
            epoch,
            codec: video.codec,
            container,
            gpu,
        })
    }

    /// Returns false if FFmpeg exited.
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Video and audio follow different clocks after the system was suspended or its time was
    /// set. Only a new session brings them back together.
    pub fn clock_jumped(&self) -> bool {
        self.epoch.drift() > 0.2
    }

    /// Gracefully finish the file.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Normally done at once. FFmpeg does not read on while an audio device delivers nothing.
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.writer.as_ref().is_some_and(|w| !w.is_finished()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGINT);
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
    }
}

/// Schedule of the fixed-rate loop. `tick` is the slot of the current frame.
struct Pacer {
    interval: Duration,
    next: Instant,
    tick: i64,
}

impl Pacer {
    fn new(fps: u32, now: Instant) -> Pacer {
        Pacer { interval: Duration::from_secs_f64(1.0 / fps as f64), next: now, tick: 0 }
    }

    /// Move on to the next frame and return how long to wait for it.
    fn advance(&mut self, now: Instant) -> Duration {
        self.next += self.interval;
        self.tick += 1;
        let behind = now.saturating_duration_since(self.next);
        if behind > self.interval * 4 {
            // Fell behind: don't burst, but skip the missed slots in the timestamps as well.
            // Otherwise the video clock would lag behind the audio from here on.
            let missed = (behind.as_nanos() / self.interval.as_nanos()) as i64;
            self.next += Duration::from_nanos(self.interval.as_nanos() as u64 * missed as u64);
            self.tick += missed;
        }
        self.next.saturating_duration_since(now)
    }
}

/// Fixed-rate pacing: always emit `fps` frames per second, repeating the latest frame. When the
/// source is closed or being swapped, the last frame is repeated until new frames arrive.
/// The callback gets the frame and its timestamp in units of 1/fps.
fn pace(fps: u32, epoch: Epoch, stop: &AtomicBool, src: &Source, mut f: impl FnMut(&Arc<Frame>, i64) -> bool) {
    let mut pacer = Pacer::new(fps, epoch.mono);
    let mut last: Option<Arc<Frame>> = None;
    while !stop.load(Ordering::SeqCst) {
        if let Some(fr) = src.get().latest() {
            last = Some(fr);
        }
        if let Some(frame) = &last {
            if !f(frame, pacer.tick) {
                break;
            }
        }
        let wait = pacer.advance(Instant::now());
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
    }
}

fn gpu_loop(mut enc: crate::gpu::GpuEncoder, src: Arc<Source>, fps: u32, epoch: Epoch, stop: Arc<AtomicBool>) {
    let mut errors = 0;
    pace(fps, epoch, &stop, &src, |frame, pts| {
        let FrameData::Gpu(hw) = &frame.data else { return true };
        let r = enc.encode(hw, pts);
        match r {
            Ok(()) => {
                errors = 0;
                true
            }
            Err(e) => {
                errors += 1;
                log::error!("GPU encode: {e:#}");
                errors < 10
            }
        }
    });
    enc.finish();
}

fn writer_loop(
    pipe: PipeQueue,
    src: Arc<Source>,
    input: RawInput,
    fps: u32,
    epoch: Epoch,
    stop: Arc<AtomicBool>,
    overlays: Option<Arc<crate::overlays::OverlayHub>>,
) {
    let mut out = match NutWriter::raw(pipe, input.pix_fmt, input.width, input.height, fps, epoch) {
        Ok(o) => o,
        Err(e) => return log::error!("{e:#}"),
    };
    let mut scratch: Vec<u8> = Vec::new();
    let mut composed: Vec<u8> = Vec::new();
    let mut last_nv12: Vec<u8> = Vec::new();
    let mut blender = crate::overlays::Blender::default();
    pace(fps, epoch, &stop, &src, |frame, tick| {
        let layers = overlays.as_ref().map(|h| h.layers()).unwrap_or_default();
        let buf: &[u8] = match &frame.data {
            FrameData::Cpu(data) => {
                let base: &[u8] = if frame.width == input.width && frame.height == input.height {
                    data
                } else {
                    // The window was resized: letterbox into the fixed encoder size.
                    fit_into(frame, data, input.width, input.height, &mut scratch);
                    &scratch
                };
                if layers.is_empty() {
                    base
                } else {
                    composed.clear();
                    composed.extend_from_slice(base);
                    blender.bgra(&mut composed, input.width, input.height, &layers);
                    &composed
                }
            }
            FrameData::Gpu(hw) => {
                // A CPU encoder consuming GPU frames: download (NV12), letterbox if needed.
                if let Err(e) = hw.download_nv12(&mut scratch) {
                    log::error!("{e:#}");
                } else if hw.width() == input.width && hw.height() == input.height {
                    std::mem::swap(&mut scratch, &mut last_nv12);
                } else {
                    fit_nv12(&scratch, hw.width(), hw.height(), input.width, input.height, &mut last_nv12);
                }
                if last_nv12.is_empty() {
                    return true;
                }
                if layers.is_empty() {
                    &last_nv12
                } else {
                    composed.clone_from(&last_nv12);
                    blender.nv12(&mut composed, input.width, input.height, &layers);
                    &composed
                }
            }
        };
        out.write_raw(buf, tick).is_ok()
    });
    out.finish();
}

/// Nearest-neighbour letterbox for NV12 frames.
fn fit_nv12(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, out: &mut Vec<u8>) {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    out.clear();
    out.resize(dw * dh, 16);
    out.resize(dw * dh * 3 / 2, 128);
    if sw < 2 || sh < 2 || src.len() < sw * sh * 3 / 2 {
        return;
    }
    let s = f64::min(dw as f64 / sw as f64, dh as f64 / sh as f64);
    let tw = (((sw as f64 * s) as usize).max(2).min(dw)) & !1;
    let th = (((sh as f64 * s) as usize).max(2).min(dh)) & !1;
    let (ox, oy) = (((dw - tw) / 2) & !1, ((dh - th) / 2) & !1);
    for y in 0..th {
        let sy = y * sh / th;
        for x in 0..tw {
            out[(oy + y) * dw + ox + x] = src[sy * sw + x * sw / tw];
        }
    }
    let (suv, duv) = (&src[sw * sh..], dw * dh);
    for y in 0..th / 2 {
        let sy = (y * sh / th).min(sh / 2 - 1);
        for x in 0..tw / 2 {
            let sx = (x * sw / tw).min(sw / 2 - 1);
            let d = duv + (oy / 2 + y) * dw + (ox / 2 + x) * 2;
            out[d] = suv[sy * sw + sx * 2];
            out[d + 1] = suv[sy * sw + sx * 2 + 1];
        }
    }
}

/// Nearest-neighbour scale with black bars (only used when a window changes size mid-session).
fn fit_into(f: &Frame, data: &[u8], dw: u32, dh: u32, out: &mut Vec<u8>) {
    let (dw, dh) = (dw as usize, dh as usize);
    out.clear();
    out.resize(dw * dh * 4, 0);
    let (sw, sh) = (f.width as usize, f.height as usize);
    let s = f64::min(dw as f64 / sw as f64, dh as f64 / sh as f64);
    let (tw, th) = (((sw as f64 * s) as usize).max(1).min(dw), ((sh as f64 * s) as usize).max(1).min(dh));
    let (ox, oy) = ((dw - tw) / 2, (dh - th) / 2);
    for y in 0..th {
        let sy = (y * sh / th).min(sh - 1);
        let srow = &data[sy * sw * 4..(sy + 1) * sw * 4];
        let drow = &mut out[((oy + y) * dw + ox) * 4..((oy + y) * dw + ox + tw) * 4];
        for x in 0..tw {
            let sx = (x * sw / tw).min(sw - 1);
            drow[x * 4..x * 4 + 4].copy_from_slice(&srow[sx * 4..sx * 4 + 4]);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Instant replay
// ---------------------------------------------------------------------------------------------

pub const SEGMENT_SECS: f32 = 2.0;

pub struct ReplaySession {
    pub enc: EncoderSession,
    pub dir: PathBuf,
    pub duration_secs: u32,
    track_titles: Vec<String>,
}

pub fn replay_buffer_dir(storage: ReplayStorage, disk_dir: &str) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%3f").to_string();
    match storage {
        ReplayStorage::Ram => {
            // /dev/shm is a tmpfs: the ring buffer lives entirely in RAM.
            let uid = unsafe { libc::getuid() };
            PathBuf::from(format!("/dev/shm/rust-screen-recorder-{uid}")).join(stamp)
        }
        ReplayStorage::Disk => crate::config::expand_path(disk_dir).join(stamp),
    }
}

impl ReplaySession {
    pub fn start(
        src: Arc<Source>,
        size_hint: Option<(u32, u32)>,
        video: &VideoParams,
        audio: &AudioSettings,
        available: &[(Codec, Backend)],
        dir: PathBuf,
        duration_secs: u32,
        overlays: Option<Arc<crate::overlays::OverlayHub>>,
    ) -> Result<ReplaySession> {
        let mut v = video.clone();
        // Segments must start on keyframes.
        v.keyframe_interval_secs = v.keyframe_interval_secs.min(SEGMENT_SECS);
        let enc = EncoderSession::spawn("replay", src, size_hint, &v, audio, available, Output::Segments { dir: dir.clone(), seg_secs: SEGMENT_SECS }, overlays)?;
        let track_titles = if audio.merge && audio.devices.len() > 1 {
            vec!["Mixed audio".into()]
        } else {
            audio.devices.iter().map(|d| d.label.clone()).collect()
        };
        Ok(ReplaySession { enc, dir, duration_secs, track_titles })
    }

    fn segments(&self) -> Vec<PathBuf> {
        list_segments(&self.dir)
    }

    /// Delete segments that are older than the replay window. Kept: everything a clip can need
    /// (the window itself, one segment before it for its start time, the one being written)
    /// plus some slack for segments that are shorter than `SEGMENT_SECS`.
    pub fn cleanup(&self) {
        let segs = self.segments();
        let keep = (self.duration_secs as f32 / SEGMENT_SECS).ceil() as usize + 5;
        if segs.len() > keep {
            for p in &segs[..segs.len() - keep] {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    /// Snapshot the current ring buffer into a job that can run in the background.
    ///
    /// The clip covers exactly the last `duration_secs` before this call. The segment FFmpeg is
    /// still writing is not touched here: its file is flushed in large blocks that end in the
    /// middle of a frame. The job waits until FFmpeg has finished it (at most one segment length).
    pub fn snapshot(&self, out: PathBuf) -> Result<SaveJob> {
        let press = unix_secs(SystemTime::now());
        let segs = self.segments();
        let Some((current, complete)) = segs.split_last() else {
            return Err(anyhow!("the replay buffer is still empty"));
        };
        // A segment is closed the moment the next one starts, so the modification times of the
        // finished segments are the segment boundaries on the wall clock.
        let closes = complete
            .iter()
            .map(|p| std::fs::metadata(p).and_then(|m| m.modified()).map(unix_secs))
            .collect::<std::io::Result<Vec<f64>>>()
            .context("reading the replay buffer")?;
        let first_start = match closes.first() {
            Some(c) => c - SEGMENT_SECS as f64,
            None => press - self.enc.started.elapsed().as_secs_f64(),
        };
        let plan = plan_clip(&closes, first_start, press, self.duration_secs as f64);
        let pending_start = closes.last().copied().unwrap_or(first_start);
        // Hard-link (or copy) the segments so the ring buffer can keep rotating while we mux.
        let tmp = self.dir.join(format!("save-{}", chrono::Local::now().format("%H%M%S%3f")));
        std::fs::create_dir_all(&tmp)?;
        let mut files = vec![];
        for p in &complete[plan.first.min(complete.len())..] {
            files.push(link_into(p, &tmp)?);
        }
        Ok(SaveJob {
            files,
            pending: current.clone(),
            pending_needed: (press - pending_start).max(0.0),
            dir: self.dir.clone(),
            offset: plan.offset,
            duration: plan.duration,
            tmp,
            out,
            codec: self.enc.codec,
            container: self.enc.container,
            track_titles: self.track_titles.clone(),
        })
    }

    pub fn stop(self) {
        self.enc.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn list_segments(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("seg_")))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn unix_secs(t: SystemTime) -> f64 {
    t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn link_into(p: &Path, dir: &Path) -> Result<PathBuf> {
    let dst = dir.join(p.file_name().unwrap());
    if std::fs::hard_link(p, &dst).is_err() {
        std::fs::copy(p, &dst).with_context(|| format!("copy {}", p.display()))?;
    }
    Ok(dst)
}

/// The part of the ring buffer a clip is cut from.
#[derive(Debug, PartialEq)]
struct ClipPlan {
    /// Index of the first segment to use (`closes.len()` = the segment still being written).
    first: usize,
    /// Seconds to skip at the start of that segment.
    offset: f64,
    /// Length of the clip in seconds.
    duration: f64,
}

/// Find the last `want` seconds before `press`. `closes[i]` is the time segment `i` was finished
/// (= the time segment `i + 1` started), `first_start` the time segment 0 started.
fn plan_clip(closes: &[f64], first_start: f64, press: f64, want: f64) -> ClipPlan {
    let start_of = |i: usize| if i == 0 { first_start } else { closes[i - 1] };
    let clip_start = press - want;
    let first = (0..=closes.len()).rev().find(|i| start_of(*i) <= clip_start).unwrap_or(0);
    let offset = (clip_start - start_of(first)).max(0.0);
    let duration = (press - start_of(first) - offset).clamp(0.0, want);
    ClipPlan { first, offset, duration }
}

pub struct SaveJob {
    /// Finished segments (already linked into `tmp`).
    files: Vec<PathBuf>,
    /// The segment that was still being written when the clip was requested.
    pending: PathBuf,
    /// How many seconds of `pending` the clip needs (time from its start to the key press).
    pending_needed: f64,
    /// The ring buffer directory.
    dir: PathBuf,
    /// Seconds to skip at the start of the first segment.
    offset: f64,
    duration: f64,
    tmp: PathBuf,
    pub out: PathBuf,
    codec: Codec,
    container: Container,
    track_titles: Vec<String>,
}

impl SaveJob {
    /// Concatenate the segments without re-encoding (blocking; waits for the running segment
    /// to contain the key press). Returns the file and the clip length in seconds.
    pub fn run(mut self) -> Result<(PathBuf, f64)> {
        let r = self.run_inner();
        let _ = std::fs::remove_dir_all(&self.tmp);
        r.map(|p| (p, self.duration))
    }

    /// Wait until FFmpeg has finished the segment that was being written (it is closed before
    /// the next one is created). Returns false if that never happens (encoder stopped).
    fn wait_for_pending(&self) -> bool {
        let name = self.pending.file_name().map(|n| n.to_os_string());
        let deadline = Instant::now() + Duration::from_secs_f32(SEGMENT_SECS * 3.0);
        loop {
            if list_segments(&self.dir).last().and_then(|p| p.file_name()).map(|n| n.to_os_string()) > name {
                return true;
            }
            if Instant::now() > deadline || !self.pending.exists() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// MPEG-TS only: copy the running segment as soon as it reaches the key press (plus a little
    /// slack so the audio, which is muxed slightly behind the video, is complete as well). The
    /// copy ends right before the newest video frame, which may still be half written.
    /// Returns None when the segment finished first or nothing usable arrived in time.
    fn cut_pending(&self) -> Option<PathBuf> {
        use std::io::Read;
        const SLACK: f64 = 0.25;
        let started = Instant::now();
        let deadline = started + Duration::from_secs_f32(SEGMENT_SECS * 3.0);
        let mut f = std::fs::File::open(&self.pending).ok()?;
        let mut data = vec![];
        let mut scan = TsScan::default();
        loop {
            f.read_to_end(&mut data).ok()?;
            scan.feed(&data);
            if let (Some(first), Some((last, cut))) = (scan.first_pts, scan.last) {
                let have = (last.wrapping_sub(first) & PTS_MASK) as f64 / 90_000.0;
                if have >= self.pending_needed + SLACK {
                    let dst = self.tmp.join(self.pending.file_name()?);
                    std::fs::write(&dst, &data[..cut]).ok()?;
                    log::info!("clip: cut the running segment after {:.0} ms ({have:.2} s of it)", started.elapsed().as_secs_f64() * 1000.0);
                    return Some(dst);
                }
            }
            let finished = list_segments(&self.dir).last().map(|p| p != &self.pending).unwrap_or(true);
            if finished || Instant::now() > deadline {
                log::info!(
                    "clip: running segment {} after {:.0} ms (needed {:.2} s, pts {:?}/{:?})",
                    if finished { "finished first" } else { "timed out" },
                    started.elapsed().as_secs_f64() * 1000.0,
                    self.pending_needed,
                    scan.first_pts,
                    scan.last,
                );
                return None;
            }
            // read_to_end stops at EOF; the next call continues from there.
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn run_inner(&mut self) -> Result<PathBuf> {
        let ts = self.pending.extension().is_some_and(|e| e == "ts");
        if let Some(f) = ts.then(|| self.cut_pending()).flatten() {
            self.files.push(f);
        } else if self.wait_for_pending() {
            let f = link_into(&self.pending, &self.tmp)?;
            self.files.push(f);
        } else {
            log::warn!("the newest replay segment was never finished – saving without it");
        }
        if self.files.is_empty() {
            return Err(anyhow!("the replay buffer is still empty"));
        }
        if let Some(d) = self.out.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut cmd = encoders::ffmpeg_cmd();
        cmd.args(["-loglevel", "error", "-y"]);
        // Video can only be cut at keyframes without re-encoding. MP4/MOV get the frames between
        // the keyframe and the real start as hidden pre-roll (negative timestamps → edit list), so
        // the clip plays from the exact position. Other containers cannot hide frames: there the
        // clip starts at the keyframe and is up to one keyframe interval longer.
        let exact_start = self.offset > 0.001 && matches!(self.container, Container::Mp4 | Container::Mov);
        if exact_start {
            cmd.args(["-itsoffset", &format!("-{:.3}", self.offset)]);
        }
        if ts {
            // MPEG-TS segments are byte-wise continuous: read them as one stream. ~10x faster
            // than the concat demuxer, which opens and probes every segment on its own.
            // Relative names (run inside `tmp`), so no path character can break the list.
            let names: Vec<String> = self.files.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
            cmd.current_dir(&self.tmp);
            cmd.arg("-i").arg(format!("concat:{}", names.join("|")));
        } else {
            let list = self.tmp.join("list.txt");
            let mut s = String::new();
            for f in &self.files {
                s.push_str(&format!("file '{}'\n", f.display().to_string().replace('\'', "'\\''")));
            }
            std::fs::write(&list, s)?;
            cmd.args(["-f", "concat", "-safe", "0", "-i"]);
            cmd.arg(&list);
        }
        cmd.args(["-map", "0", "-c", "copy"]);
        let length = if exact_start {
            self.duration
        } else {
            cmd.args(["-avoid_negative_ts", "make_zero"]);
            self.offset + self.duration
        };
        cmd.args(["-t", &format!("{length:.3}")]);
        cmd.args(encoders::muxer_args(self.container, self.codec, false));
        for (i, t) in self.track_titles.iter().enumerate() {
            cmd.arg(format!("-metadata:s:a:{i}")).arg(format!("title={t}"));
            cmd.arg(format!("-metadata:s:a:{i}")).arg(format!("handler_name={t}"));
        }
        let out = if self.out.is_absolute() { self.out.clone() } else { std::env::current_dir()?.join(&self.out) };
        cmd.arg(&out);
        let o = cmd.stdin(Stdio::null()).output()?;
        if !o.status.success() {
            return Err(anyhow!("ffmpeg concat failed: {}", String::from_utf8_lossy(&o.stderr).trim()));
        }
        Ok(self.out.clone())
    }
}

const PTS_MASK: u64 = (1 << 33) - 1;

/// Incremental MPEG-TS scan for the timestamps of video PES packets.
#[derive(Default)]
struct TsScan {
    /// Bytes already scanned (always a multiple of 188).
    pos: usize,
    first_pts: Option<u64>,
    /// PTS of the newest video frame and the offset of the TS packet it starts in.
    last: Option<(u64, usize)>,
}

impl TsScan {
    fn feed(&mut self, data: &[u8]) {
        while self.pos + 188 <= data.len() {
            let pkt = &data[self.pos..self.pos + 188];
            if pkt[0] != 0x47 {
                return; // out of sync – leave first/last as they are
            }
            let unit_start = pkt[1] & 0x40 != 0;
            let afc = (pkt[3] >> 4) & 3;
            let payload = match afc {
                1 => 4,
                3 => 5 + pkt[4] as usize,
                _ => 188,
            };
            if unit_start && payload + 14 <= 188 {
                let pes = &pkt[payload..];
                if pes[..3] == [0, 0, 1] && (0xE0..=0xEF).contains(&pes[3]) && pes[7] & 0x80 != 0 {
                    let b = &pes[9..14];
                    let pts = ((b[0] as u64 >> 1) & 7) << 30 | (b[1] as u64) << 22 | ((b[2] as u64) >> 1) << 15 | (b[3] as u64) << 7 | (b[4] as u64) >> 1;
                    self.first_pts.get_or_insert(pts);
                    self.last = Some((pts, self.pos));
                }
            }
            self.pos += 188;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audio follows the real clock, so video timestamps must too, also after a hitch.
    #[test]
    fn pacer_timestamps_follow_the_clock_after_hitches() {
        let start = Instant::now();
        let mut now = start;
        let mut p = Pacer::new(60, now);
        for i in 0..6000 {
            // Encoding takes 2 ms, but every 1000th frame hangs for 300 ms.
            now += Duration::from_millis(if i % 1000 == 500 { 300 } else { 2 });
            let before = p.tick;
            now += p.advance(now);
            assert!(p.tick > before, "timestamps must increase");
        }
        let real = (now - start).as_secs_f64();
        let video = p.tick as f64 / 60.0;
        assert!((real - video).abs() < 0.02, "video clock {video:.3} s, real clock {real:.3} s");
    }

    #[test]
    fn pacer_does_not_burst_after_a_hitch() {
        let mut now = Instant::now();
        let mut p = Pacer::new(60, now);
        now += Duration::from_secs(2);
        now += p.advance(now);
        assert!(!p.advance(now).is_zero(), "the frame after a hitch must be paced again");
    }

    /// Segments of 2 s: 0 = [100, 102), 1 = [102, 104), 2 = [104, 106), 3 (running) from 106.
    const CLOSES: [f64; 3] = [102.0, 104.0, 106.0];

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn clip_is_exactly_the_wanted_length() {
        // Pressed 0.5 s into the running segment, last 4 s wanted → starts 0.5 s into segment 1.
        let p = plan_clip(&CLOSES, 100.0, 106.5, 4.0);
        assert_eq!(p.first, 1);
        assert!(close(p.offset, 0.5) && close(p.duration, 4.0), "{p:?}");
    }

    #[test]
    fn clip_start_on_a_segment_boundary_needs_no_offset() {
        let p = plan_clip(&CLOSES, 100.0, 106.0, 4.0);
        assert_eq!(p.first, 1);
        assert!(close(p.offset, 0.0) && close(p.duration, 4.0), "{p:?}");
    }

    #[test]
    fn short_buffer_gives_everything_there_is() {
        let p = plan_clip(&CLOSES, 100.0, 107.0, 60.0);
        assert_eq!(p.first, 0);
        assert!(close(p.offset, 0.0) && close(p.duration, 7.0), "{p:?}");
    }

    #[test]
    fn clip_inside_the_running_segment() {
        let p = plan_clip(&CLOSES, 100.0, 107.5, 1.0);
        assert_eq!(p.first, 3);
        assert!(close(p.offset, 0.5) && close(p.duration, 1.0), "{p:?}");
        // No finished segment at all yet.
        let p = plan_clip(&[], 100.0, 101.0, 60.0);
        assert_eq!(p, ClipPlan { first: 0, offset: 0.0, duration: 1.0 });
    }

    #[test]
    fn ts_scan_finds_video_timestamps() {
        let dir = std::env::temp_dir().join(format!("rsr-ts-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.ts");
        let ok = encoders::ffmpeg_cmd()
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=3", "-f", "lavfi", "-i", "sine=d=3"])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-f", "mpegts"])
            .arg(&f)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return; // no ffmpeg/libx264 here
        }
        let data = std::fs::read(&f).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // Fed in uneven pieces, like a file that is still growing.
        let mut scan = TsScan::default();
        for end in [1000, 50_000, data.len()] {
            scan.feed(&data[..end.min(data.len())]);
        }
        let (first, (last, cut)) = (scan.first_pts.unwrap(), scan.last.unwrap());
        let span = (last - first) as f64 / 90_000.0;
        assert!((span - (3.0 - 1.0 / 30.0)).abs() < 0.01, "span {span}");
        assert_eq!(cut % 188, 0);
        assert!(cut < data.len());
    }

    #[test]
    fn uneven_segments_are_measured_not_assumed() {
        // Keyframe interval 1.5 s gives segments of 3 s and 1.5 s.
        let p = plan_clip(&[103.0, 104.5, 106.0], 100.0, 106.2, 2.0);
        assert_eq!(p.first, 1);
        assert!(close(p.offset, 1.2) && close(p.duration, 2.0), "{p:?}");
    }
}
