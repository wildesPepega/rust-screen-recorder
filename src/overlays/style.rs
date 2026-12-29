//! Shared look of the drawn overlays: the colours of the Plasma desktop, flat shapes.

use crate::gui::theme::Palette;
use crate::toast::draw_text;
use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use std::time::{Duration, Instant, SystemTime};
use tiny_skia::{BlendMode, Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

pub type Rgb = (u8, u8, u8);
pub const ID: Transform = Transform { sx: 1.0, kx: 0.0, ky: 0.0, sy: 1.0, tx: 0.0, ty: 0.0 };

#[derive(Clone, PartialEq)]
pub struct Look {
    /// Keys and housings.
    pub surface: Rgb,
    /// Parts set into a surface: stick wells, d-pad, wheel slot.
    pub well: Rgb,
    /// Movable parts on a well.
    pub knob: Rgb,
    pub edge: Rgb,
    pub text: Rgb,
    /// Pressed, and the text on it.
    pub accent: Rgb,
    pub on_accent: Rgb,
}

/// The video shines through a little.
const SURFACE_ALPHA: u8 = 215;

impl Look {
    fn new(p: &Palette) -> Look {
        let c = |c: egui::Color32| (c.r(), c.g(), c.b());
        Look { surface: c(p.window), well: c(p.field), knob: c(p.knob), edge: c(p.line), text: c(p.text), accent: c(p.accent), on_accent: c(p.on_accent) }
    }

    pub fn load() -> Look {
        Look::new(&Palette::load())
    }

    pub fn fill(&self, pm: &mut Pixmap, path: &Path, down: bool) {
        let p = if down { paint(self.accent, 255) } else { paint(self.surface, SURFACE_ALPHA) };
        pm.fill_path(path, &p, FillRule::Winding, ID, None);
        if !down {
            self.outline(pm, path);
        }
    }

    /// Like `fill`, for parts inside a housing.
    pub fn fill_well(&self, pm: &mut Pixmap, path: &Path, down: bool) {
        pm.fill_path(path, &paint(if down { self.accent } else { self.well }, 255), FillRule::Winding, ID, None);
    }

    pub fn outline(&self, pm: &mut Pixmap, path: &Path) {
        pm.stroke_path(path, &paint(self.edge, 255), &line(1.0), ID, None);
    }

    /// Colour of labels and symbols.
    pub fn ink(&self, down: bool) -> Rgb {
        if down { self.on_accent } else { self.text }
    }
}

/// Follows changes of the Plasma colour scheme while an overlay is running.
pub struct LiveLook {
    pub look: Look,
    changed: Option<SystemTime>,
    checked: Instant,
}

fn scheme_changed() -> Option<SystemTime> {
    std::fs::metadata(crate::gui::theme::scheme_path()?).and_then(|m| m.modified()).ok()
}

impl LiveLook {
    pub fn new() -> LiveLook {
        LiveLook { changed: scheme_changed(), look: Look::load(), checked: Instant::now() }
    }

    /// Returns true when the colours are different now.
    pub fn update(&mut self) -> bool {
        if self.checked.elapsed() < Duration::from_secs(2) {
            return false;
        }
        self.checked = Instant::now();
        let changed = scheme_changed();
        if changed == self.changed {
            return false;
        }
        self.changed = changed;
        let look = Look::load();
        let different = look != self.look;
        self.look = look;
        different
    }
}

pub fn paint((r, g, b): Rgb, a: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.anti_alias = true;
    p.set_color(Color::from_rgba8(r, g, b, a));
    p
}

/// Removes what is below, so that translucent shapes do not add up.
pub fn clear(pm: &mut Pixmap, path: &Path) {
    let mut p = Paint::default();
    p.anti_alias = true;
    p.blend_mode = BlendMode::Clear;
    pm.fill_path(path, &p, FillRule::Winding, ID, None);
}

pub fn line(width: f32) -> Stroke {
    Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() }
}

pub fn circle(cx: f32, cy: f32, r: f32) -> Path {
    PathBuilder::from_circle(cx, cy, r).unwrap()
}

pub fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = r * 0.4477; // distance of the control points from the corner for a circular arc
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + k, x + k, y, x + r, y);
    pb.close();
    pb.finish().unwrap()
}

fn text_width(font: &FontVec, size: f32, text: &str) -> f32 {
    let f = font.as_scaled(PxScale::from(size));
    text.chars().map(|c| f.h_advance(f.glyph_id(c))).sum()
}

pub fn centered_text(pm: &mut Pixmap, font: &FontVec, size: f32, cx: f32, cy: f32, text: &str, rgb: Rgb) {
    let w = text_width(font, size, text);
    // Capitals and digits are centred, not the line: that is what most labels consist of.
    let cap = font.outline_glyph(font.glyph_id('H').with_scale(PxScale::from(size))).map_or(size * 0.7, |g| g.px_bounds().height());
    draw_text(pm, font, size, cx - w / 2.0, cy + cap / 2.0, w + 8.0, text, rgb, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_sit_in_the_middle() {
        let fonts = crate::toast::Fonts::load().unwrap();
        let mut pm = Pixmap::new(80, 40).unwrap();
        centered_text(&mut pm, &fonts.bold, 16.0, 40.0, 20.0, "H", (255, 255, 255));
        let hit: Vec<(i32, i32)> = (0..80 * 40).filter(|i| pm.data()[*i as usize * 4 + 3] > 100).map(|i| (i % 80, i / 80)).collect();
        let mid = |f: fn(&(i32, i32)) -> i32| (hit.iter().map(f).min().unwrap() + hit.iter().map(f).max().unwrap() + 1) as f32 / 2.0;
        assert!((mid(|p| p.0) - 40.0).abs() <= 1.0 && (mid(|p| p.1) - 20.0).abs() <= 1.0, "{} {}", mid(|p| p.0), mid(|p| p.1));
    }
}
