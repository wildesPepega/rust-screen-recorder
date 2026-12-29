//! Video on its way to the FFmpeg child: a NUT stream whose timestamps are the wall clock.
//!
//! FFmpeg's PulseAudio input stamps audio with the wall clock too, so `-isync` can line both up.
//! Without that FFmpeg starts every input at 0, although audio is opened later than video. The
//! sound is then early, and FFmpeg keeps pausing the video that seems to be ahead.

use crate::ffi::*;
use crate::gpu::{check, cstr};
use anyhow::{bail, Result};
use std::io::Write;
use std::os::raw::{c_int, c_void};
use std::ptr;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

/// The moment of frame 0, on the clock that paces the video and on the one that stamps audio.
#[derive(Clone, Copy)]
pub struct Epoch {
    pub mono: Instant,
    unix_us: i64,
}

fn unix_us() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_micros() as i64).unwrap_or(0)
}

impl Epoch {
    pub fn now() -> Epoch {
        Epoch { mono: Instant::now(), unix_us: unix_us() }
    }

    /// How far the two clocks have moved apart, in seconds (suspend, time synchronisation).
    pub fn drift(&self) -> f64 {
        ((unix_us() - self.unix_us) as f64 / 1e6 - self.mono.elapsed().as_secs_f64()).abs()
    }
}

/// Writes to a pipe from its own thread, so a reader that pauses does not stall the encoder.
pub struct PipeQueue {
    tx: Option<Sender<Vec<u8>>>,
    /// Bytes that are queued, and whether the pipe is broken.
    state: Arc<(parking_lot::Mutex<(usize, bool)>, parking_lot::Condvar)>,
    limit: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PipeQueue {
    pub fn new(mut pipe: impl Write + Send + 'static, limit: usize) -> Result<PipeQueue> {
        let (tx, rx): (_, Receiver<Vec<u8>>) = channel();
        let state = Arc::new((parking_lot::Mutex::new((0, false)), parking_lot::Condvar::new()));
        let s2 = state.clone();
        let thread = std::thread::Builder::new().name("pipe".into()).spawn(move || {
            for buf in rx {
                let ok = pipe.write_all(&buf).is_ok();
                let mut s = s2.0.lock();
                s.0 -= buf.len();
                s.1 |= !ok;
                s2.1.notify_all();
                if !ok {
                    return;
                }
            }
        })?;
        Ok(PipeQueue { tx: Some(tx), state, limit, thread: Some(thread) })
    }
}

impl Write for PipeQueue {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut s = self.state.0.lock();
        while !s.1 && s.0 > 0 && s.0 + buf.len() > self.limit {
            self.state.1.wait(&mut s);
        }
        if s.1 {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        s.0 += buf.len();
        drop(s);
        let sent = self.tx.as_ref().is_some_and(|tx| tx.send(buf.to_vec()).is_ok());
        if sent { Ok(buf.len()) } else { Err(std::io::ErrorKind::BrokenPipe.into()) }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeQueue {
    /// Hands over what is still queued, then closes the pipe.
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe extern "C" fn write_cb(opaque: *mut c_void, buf: *const u8, size: c_int) -> c_int {
    let w = unsafe { &mut *(opaque as *mut PipeQueue) };
    match w.write_all(unsafe { std::slice::from_raw_parts(buf, size as usize) }) {
        Ok(()) => size,
        Err(_) => -(libc::EPIPE),
    }
}

pub struct NutWriter {
    oc: *mut AVFormatContext,
    stream: *mut AVStream,
    frame_tb: AVRational,
    epoch_us: i64,
    _pipe: Box<PipeQueue>,
}

unsafe impl Send for NutWriter {}

impl NutWriter {
    /// `describe` fills in the codec parameters of the video stream.
    pub fn new(pipe: PipeQueue, fps: u32, epoch: Epoch, describe: impl FnOnce(*mut AVCodecParameters) -> Result<()>) -> Result<NutWriter> {
        unsafe {
            let mut oc = ptr::null_mut();
            check(avformat_alloc_output_context2(&mut oc, ptr::null(), cstr("nut").as_ptr(), ptr::null()), "nut muxer")?;
            let mut w = NutWriter { oc, stream: ptr::null_mut(), frame_tb: AVRational { num: 1, den: fps as c_int }, epoch_us: epoch.unix_us, _pipe: Box::new(pipe) };
            let size = 1 << 16;
            let opaque = &mut *w._pipe as *mut PipeQueue as *mut c_void;
            (*oc).pb = avio_alloc_context(av_malloc(size) as *mut u8, size as c_int, 1, opaque, None, Some(write_cb), None);
            (*oc).flags |= (AVFMT_FLAG_CUSTOM_IO | AVFMT_FLAG_FLUSH_PACKETS) as c_int;
            w.stream = avformat_new_stream(oc, ptr::null());
            if (*oc).pb.is_null() || w.stream.is_null() {
                bail!("nut muxer: out of memory");
            }
            describe((*w.stream).codecpar)?;
            // Fine enough to place frame 0 between two ticks of 1/fps.
            (*w.stream).time_base = AVRational { num: 1, den: 90_000 };
            (*w.stream).avg_frame_rate = AVRational { num: fps as c_int, den: 1 };
            check(avformat_write_header(oc, ptr::null_mut()), "write header")?;
            Ok(w)
        }
    }

    /// Raw frames, as FFmpeg names the pixel format.
    pub fn raw(pipe: PipeQueue, pix_fmt: &str, w: u32, h: u32, fps: u32, epoch: Epoch) -> Result<NutWriter> {
        NutWriter::new(pipe, fps, epoch, |par| unsafe {
            (*par).codec_type = AVMediaType::AVMEDIA_TYPE_VIDEO;
            (*par).codec_id = AVCodecID::AV_CODEC_ID_RAWVIDEO;
            let fmt = av_get_pix_fmt(cstr(pix_fmt).as_ptr());
            (*par).format = fmt as c_int;
            (*par).codec_tag = avcodec_pix_fmt_to_codec_tag(fmt);
            (*par).width = w as c_int;
            (*par).height = h as c_int;
            Ok(())
        })
    }

    /// Write a packet with timestamps in frames since the epoch.
    pub fn write(&mut self, pkt: *mut AVPacket) -> Result<()> {
        unsafe {
            let tb = (*self.stream).time_base;
            av_packet_rescale_ts(pkt, self.frame_tb, tb);
            let epoch = av_rescale_q(self.epoch_us, AVRational { num: 1, den: 1_000_000 }, tb);
            (*pkt).pts += epoch;
            (*pkt).dts += epoch;
            (*pkt).stream_index = 0;
            check(av_write_frame(self.oc, pkt), "write packet").map(|_| ())
        }
    }

    pub fn write_raw(&mut self, frame: &[u8], tick: i64) -> Result<()> {
        unsafe {
            let mut pkt = av_packet_alloc();
            // Not reference counted: `av_write_frame` is done with the data when it returns.
            (*pkt).data = frame.as_ptr() as *mut u8;
            (*pkt).size = frame.len() as c_int;
            (*pkt).pts = tick;
            (*pkt).dts = tick;
            (*pkt).duration = 1;
            (*pkt).flags |= AV_PKT_FLAG_KEY as c_int;
            let r = self.write(pkt);
            av_packet_free(&mut pkt);
            r
        }
    }

    pub fn finish(&mut self) {
        unsafe {
            av_write_trailer(self.oc);
            avio_flush((*self.oc).pb);
        }
    }
}

impl Drop for NutWriter {
    fn drop(&mut self) {
        unsafe {
            if !(*self.oc).pb.is_null() {
                av_freep(&mut (*(*self.oc).pb).buffer as *mut *mut u8 as *mut c_void);
                avio_context_free(&mut (*self.oc).pb);
            }
            avformat_free_context(self.oc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_paused_reader_does_not_stall_the_writer() {
        let (mut rx, tx) = std::io::pipe().unwrap();
        let mut q = PipeQueue::new(tx, 1 << 20).unwrap();
        let start = Instant::now();
        for i in 0..100u8 {
            q.write_all(&[i; 5000]).unwrap(); // far more than the pipe holds
        }
        assert!(start.elapsed() < Duration::from_millis(500));
        let reader = std::thread::spawn(move || {
            let mut v = vec![];
            std::io::Read::read_to_end(&mut rx, &mut v).unwrap();
            v
        });
        drop(q);
        let v = reader.join().unwrap();
        assert!(v.len() == 500_000 && v.chunks(5000).enumerate().all(|(i, c)| c.iter().all(|b| *b == i as u8)));
    }

    #[test]
    fn a_closed_reader_is_reported() {
        let (rx, tx) = std::io::pipe().unwrap();
        drop(rx);
        let mut q = PipeQueue::new(tx, 1000).unwrap();
        assert!((0..100).any(|_| q.write_all(&[0; 500]).is_err()));
    }
}
