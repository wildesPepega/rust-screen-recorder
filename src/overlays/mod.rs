//! Video overlays burned into recordings / replay clips: keyboard & mouse input display, controller
//! input display, webcam, websites (rendered by a headless browser) and the now-playing card of Oxytide. One source per screen corner.
//!
//! Every source renders into an [`Image`] (straight-alpha BGRA). Encoders ask the [`OverlayHub`]
//! for the current [`Layer`]s each frame and composite them – on the GPU with `overlay_vaapi`
//! (zero-copy path) or in software on the CPU path.

pub mod controller;
pub mod input;
pub mod style;
pub mod webcam;
pub mod web;

use crate::config::{Corner, OverlayKind, OverlaySettings, OverlaySlot};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// Straight (non-premultiplied) alpha, BGRA byte order.
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

/// Latest image of one source.
#[derive(Default)]
pub struct Slot {
    latest: Mutex<Option<Arc<Image>>>,
    version: AtomicU64,
}

impl Slot {
    pub fn put(&self, img: Image) {
        *self.latest.lock() = Some(Arc::new(img));
        self.version.fetch_add(1, Ordering::Relaxed);
    }
    pub fn clear(&self) {
        *self.latest.lock() = None;
        self.version.fetch_add(1, Ordering::Relaxed);
    }
    pub fn get(&self) -> Option<(Arc<Image>, u64)> {
        self.latest.lock().clone().map(|i| (i, self.version.load(Ordering::Relaxed)))
    }
}

#[derive(Clone)]
pub struct Layer {
    pub corner: Corner,
    pub image: Arc<Image>,
    /// Changes whenever the image content changes (GPU upload cache key).
    pub version: u64,
    pub opacity: f32,
    pub size_percent: f32,
    pub margin_percent: f32,
}

impl Layer {
    /// Destination rectangle (x, y, w, h) inside an `out_w` × `out_h` frame (even values).
    pub fn rect(&self, out_w: u32, out_h: u32) -> (u32, u32, u32, u32) {
        place(self.corner, self.size_percent, self.margin_percent, self.image.w, self.image.h, out_w, out_h)
    }
}

pub fn place(corner: Corner, size_percent: f32, margin_percent: f32, img_w: u32, img_h: u32, out_w: u32, out_h: u32) -> (u32, u32, u32, u32) {
    let even = |v: f32| ((v.round() as u32).max(2)) & !1;
    let w = even(out_w as f32 * (size_percent / 100.0).clamp(0.02, 1.0)).min(out_w & !1);
    let h = even(w as f32 * img_h.max(1) as f32 / img_w.max(1) as f32).min(out_h & !1);
    let m = even(out_h as f32 * (margin_percent / 100.0).clamp(0.0, 0.3)) & !1;
    let x = match corner {
        Corner::TopLeft | Corner::BottomLeft => m,
        _ => out_w.saturating_sub(w + m),
    };
    let y = match corner {
        Corner::TopLeft | Corner::TopRight => m,
        _ => out_h.saturating_sub(h + m),
    };
    (x & !1, y & !1, w, h)
}

/// A running source; dropping it stops the source.
struct Running {
    corner: Corner,
    cfg: OverlaySlot,
    slot: Arc<Slot>,
    stop: Arc<AtomicBool>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Shared by the daemon and all encoders. The daemon starts/stops the sources; encoders only
/// read layers, so overlays can be changed while recording.
#[derive(Default)]
pub struct OverlayHub {
    running: Mutex<Vec<Running>>,
    cfg: Mutex<Option<OverlaySettings>>,
}

impl OverlayHub {
    pub fn new() -> Arc<OverlayHub> {
        Arc::new(OverlayHub::default())
    }

    /// Start the sources for `cfg` (no-op when the same configuration is already running).
    pub fn start(&self, cfg: &OverlaySettings) {
        if self.cfg.lock().as_ref() == Some(cfg) && !self.running.lock().is_empty() {
            return;
        }
        self.stop();
        if !cfg.active() {
            return;
        }
        let mut v = vec![];
        for corner in Corner::ALL {
            let sc = cfg.slot(corner).clone();
            let slot = Arc::new(Slot::default());
            let stop = Arc::new(AtomicBool::new(false));
            let started = match sc.kind {
                OverlayKind::None => continue,
                OverlayKind::Input => input::spawn(sc.input.clone(), slot.clone(), stop.clone()),
                OverlayKind::Webcam => webcam::spawn(sc.webcam.clone(), slot.clone(), stop.clone()),
                OverlayKind::Website => web::spawn(sc.website.clone(), None, slot.clone(), stop.clone()),
                OverlayKind::Oxytide => {
                    let (page, fit) = sc.oxytide.page(corner);
                    web::spawn(page, fit, slot.clone(), stop.clone())
                }
                OverlayKind::Controller => controller::spawn(sc.controller.clone(), slot.clone(), stop.clone()),
            };
            match started {
                Ok(()) => v.push(Running { corner, cfg: sc, slot, stop }),
                Err(e) => log::warn!("{} overlay ({}): {e:#}", sc.kind.label(), corner.label()),
            }
        }
        log::info!("{} overlay source(s) running", v.len());
        *self.running.lock() = v;
        *self.cfg.lock() = Some(cfg.clone());
    }

    pub fn stop(&self) {
        self.running.lock().clear();
        *self.cfg.lock() = None;
    }

    pub fn layers(&self) -> Vec<Layer> {
        self.running
            .lock()
            .iter()
            .filter_map(|r| {
                let (image, version) = r.slot.get()?;
                Some(Layer {
                    corner: r.corner,
                    image,
                    version,
                    opacity: r.cfg.opacity.clamp(0.05, 1.0),
                    size_percent: r.cfg.size_percent,
                    margin_percent: r.cfg.margin_percent,
                })
            })
            .collect()
    }
}

/// Software compositing for the encoders that do not run on VA-API.
#[derive(Default)]
pub struct Blender {
    /// The layers in the size they have in the video.
    scaled: std::collections::HashMap<Corner, (Arc<Image>, Image)>,
}

impl Blender {
    fn scaled(&mut self, l: &Layer, w: u32, h: u32) -> &Image {
        let is_current = self.scaled.get(&l.corner).is_some_and(|(src, img)| Arc::ptr_eq(src, &l.image) && (img.w, img.h) == (w, h));
        if !is_current {
            self.scaled.insert(l.corner, (l.image.clone(), scale(&l.image, w, h)));
        }
        &self.scaled[&l.corner].1
    }

    /// Alpha-blend `layers` onto a BGRx/BGRA frame.
    pub fn bgra(&mut self, frame: &mut [u8], fw: u32, fh: u32, layers: &[Layer]) {
        for l in layers {
            let (x0, y0, w, h) = l.rect(fw, fh);
            let img = self.scaled(l, w, h);
            for y in 0..h.min(fh.saturating_sub(y0)) {
                for x in 0..w.min(fw.saturating_sub(x0)) {
                    let (bgr, a) = img.pixel(x, y, l.opacity);
                    let d = (((y0 + y) * fw + x0 + x) * 4) as usize;
                    for c in 0..3 {
                        frame[d + c] = mix(frame[d + c], bgr[c], a);
                    }
                }
            }
        }
    }

    /// Alpha-blend `layers` onto an NV12 frame (even size).
    pub fn nv12(&mut self, frame: &mut [u8], fw: u32, fh: u32, layers: &[Layer]) {
        let (luma, chroma) = frame.split_at_mut((fw * fh) as usize);
        for l in layers {
            // All even, so that every colour sample belongs to four pixels of the layer.
            let (x0, y0, w, h) = l.rect(fw, fh);
            let img = self.scaled(l, w, h);
            let (w, h) = (w.min(fw.saturating_sub(x0)), h.min(fh.saturating_sub(y0)));
            for y in (0..h).step_by(2) {
                for x in (0..w).step_by(2) {
                    let (mut u, mut v, mut sum) = (0.0, 0.0, 0.0);
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let ([b, g, r], a) = img.pixel(x + dx, y + dy, l.opacity);
                        let d = ((y0 + y + dy) * fw + x0 + x + dx) as usize;
                        luma[d] = mix(luma[d], 16.0 + 0.257 * r + 0.504 * g + 0.098 * b, a);
                        u += a * (128.0 - 0.148 * r - 0.291 * g + 0.439 * b);
                        v += a * (128.0 + 0.439 * r - 0.368 * g - 0.071 * b);
                        sum += a;
                    }
                    if sum > 0.0 {
                        let d = ((y0 + y) / 2 * fw + x0 + x) as usize;
                        chroma[d] = mix(chroma[d], u / sum, sum / 4.0);
                        chroma[d + 1] = mix(chroma[d + 1], v / sum, sum / 4.0);
                    }
                }
            }
        }
    }
}

fn mix(below: u8, above: f32, a: f32) -> u8 {
    (above * a + below as f32 * (1.0 - a)).round() as u8
}

impl Image {
    fn pixel(&self, x: u32, y: u32, opacity: f32) -> ([f32; 3], f32) {
        let i = ((y * self.w + x) * 4) as usize;
        let p = &self.bgra[i..i + 4];
        ([p[0] as f32, p[1] as f32, p[2] as f32], p[3] as f32 / 255.0 * opacity)
    }
}

/// Every pixel becomes the average of the area it covers; small text stays readable that way.
fn scale(img: &Image, w: u32, h: u32) -> Image {
    let span = |i: u32, from: u32, to: u32| {
        let a = (i as u64 * from as u64 / to as u64) as u32;
        let b = ((i as u64 + 1) * from as u64).div_ceil(to as u64) as u32;
        a..b.max(a + 1).min(from)
    };
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (mut sum, mut alpha, mut n) = ([0u32; 3], 0u32, 0u32);
            for sy in span(y, img.h, h) {
                for sx in span(x, img.w, w) {
                    let i = ((sy * img.w + sx) * 4) as usize;
                    let a = img.bgra[i + 3] as u32;
                    for c in 0..3 {
                        sum[c] += img.bgra[i + c] as u32 * a;
                    }
                    alpha += a;
                    n += 1;
                }
            }
            bgra.extend(sum.map(|s| (s / alpha.max(1)) as u8));
            bgra.push((alpha / n.max(1)) as u8);
        }
    }
    Image { w, h, bgra }
}

/// Convert a tiny-skia (premultiplied RGBA) pixmap into a straight-alpha BGRA image.
pub fn image_from_pixmap(pm: tiny_skia::Pixmap) -> Image {
    let (w, h) = (pm.width(), pm.height());
    let mut px = pm.take();
    for p in px.chunks_exact_mut(4) {
        let a = p[3];
        if a > 0 && a < 255 {
            for c in 0..3 {
                p[c] = ((p[c] as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
            }
        }
        p.swap(0, 2);
    }
    Image { w, h, bgra: px }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(bgra: [u8; 4], opacity: f32) -> Layer {
        let image = Arc::new(Image { w: 8, h: 4, bgra: bgra.repeat(32) });
        Layer { corner: Corner::BottomRight, image, version: 1, opacity, size_percent: 25.0, margin_percent: 0.0 }
    }

    #[test]
    fn overlays_on_nv12() {
        let (w, h) = (64usize, 32usize);
        let draw = |l: Layer| {
            let mut f = [vec![16u8; w * h], vec![128u8; w * h / 2]].concat();
            Blender::default().nv12(&mut f, w as u32, h as u32, &[l]);
            f
        };
        let f = draw(layer([0, 0, 255, 255], 1.0));
        // The distance to the edge is at least 2 pixels.
        let last = (h - 3) * w + w - 3;
        let uv = w * h + (h / 2 - 2) * w + w - 4;
        assert_eq!((f[last], f[uv], f[uv + 1]), (82, 90, 240));
        assert_eq!((f[0], f[w * h], f[last - 16]), (16, 128, 16));
        assert_eq!(f[..w * h].iter().filter(|y| **y != 16).count(), 16 * 8);
        assert_eq!(draw(layer([255, 255, 255, 255], 0.5))[last], 126);
        assert!(draw(layer([255, 255, 255, 0], 1.0)).iter().all(|b| *b == 16 || *b == 128));
    }

    #[test]
    fn overlays_on_bgra() {
        let mut f = vec![0u8; 64 * 32 * 4];
        Blender::default().bgra(&mut f, 64, 32, &[layer([10, 20, 30, 255], 1.0)]);
        let last = (29 * 64 + 61) * 4;
        assert_eq!((&f[last..last + 3], f[0]), (&[10, 20, 30][..], 0));
    }

    #[test]
    fn scaling_ignores_the_colour_of_clear_pixels() {
        let img = Image { w: 2, h: 1, bgra: vec![200, 100, 50, 255, 0, 0, 0, 0] };
        assert_eq!(scale(&img, 1, 1).bgra, [200, 100, 50, 127]);
    }
}
