//! Look of the program: colours and font of the desktop, or the theme picked in the settings.

use egui::{Color32, CornerRadius, FontData, FontFamily, FontId, RichText, Stroke, TextStyle, Visuals};
use super::system_colors::{self, SystemColors};
use crate::config::{Config, ThemeMode, ThemeSettings};
use parking_lot::RwLock;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub window: Color32,
    /// Text fields and slider tracks.
    pub field: Color32,
    pub button: Color32,
    pub button_hover: Color32,
    pub line: Color32,
    /// Check boxes, slider handles; needs more contrast than a button.
    pub knob: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub accent: Color32,
    /// Text on `accent`.
    pub on_accent: Color32,
    /// Errors.
    pub negative: Color32,
    pub warning: Color32,
    dark: bool,
}

/// Recording is always this red: colour schemes may define their "negative" colour as pastel.
pub const RECORD: Color32 = Color32::from_rgb(0xda, 0x36, 0x33);

pub const RADIUS: u8 = 4;
/// Width of the label column of every settings form.
pub const LABEL_W: f32 = 170.0;

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

fn luminance(c: Color32) -> f32 {
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

impl Palette {
    /// The colours as they are set right now.
    pub fn load() -> Palette {
        Palette::of(&Config::load().general.theme)
    }

    pub fn of(t: &ThemeSettings) -> Palette {
        let rgb = |c: [u8; 3]| Color32::from_rgb(c[0], c[1], c[2]);
        Palette::new(&match t.mode {
            ThemeMode::System => system_colors::load(),
            ThemeMode::Dark => SystemColors { dark: Some(true), ..Default::default() },
            ThemeMode::Light => SystemColors { dark: Some(false), ..Default::default() },
            ThemeMode::Custom => SystemColors { base: Some((rgb(t.background), rgb(t.text))), accent: Some(rgb(t.accent)), ..Default::default() },
        })
    }

    fn new(c: &SystemColors) -> Palette {
        let rgb = Color32::from_rgb;
        let (window, text) = match c.base {
            Some((w, t)) if contrast(w, t) >= 4.5 => (w, t),
            // Unreadable together: keep the background.
            Some((w, _)) => (w, if contrast(w, Color32::BLACK) > contrast(w, Color32::WHITE) { Color32::BLACK } else { Color32::WHITE }),
            None if c.dark == Some(false) => (rgb(0xf4, 0xf5, 0xf6), rgb(0x23, 0x26, 0x29)),
            None => (rgb(0x20, 0x23, 0x26), rgb(0xfc, 0xfc, 0xfc)),
        };
        let dark = luminance(window) < luminance(text);
        let readable = |c: Option<Color32>, min: f32, or: Color32| c.filter(|c| contrast(*c, window) >= min).unwrap_or(or);
        let accent = readable(c.accent, 1.5, rgb(0x3d, 0xae, 0xe9));
        let on_accent = if contrast(accent, Color32::BLACK) >= contrast(accent, Color32::WHITE) { Color32::BLACK } else { Color32::WHITE };
        Palette {
            window,
            field: if dark { mix(window, Color32::BLACK, 0.32) } else { mix(window, Color32::WHITE, 0.7) },
            button: mix(window, text, 0.10),
            button_hover: mix(window, text, 0.17),
            line: mix(window, text, 0.13),
            knob: mix(window, text, 0.28),
            text,
            dim: readable(c.dim, 4.0, mix(window, text, 0.65)),
            accent,
            on_accent,
            negative: readable(c.negative, 3.0, if dark { rgb(0xf0, 0x6a, 0x74) } else { rgb(0xb3, 0x26, 0x1e) }),
            warning: readable(c.warning, 3.0, if dark { rgb(0xf6, 0xa0, 0x3c) } else { rgb(0x9a, 0x54, 0x00) }),
            dark,
        }
    }
}

static CURRENT: RwLock<Option<Palette>> = RwLock::new(None);

/// Colours of the overlay window.
pub fn palette() -> Palette {
    if let Some(p) = *CURRENT.read() {
        return p;
    }
    *CURRENT.write().get_or_insert_with(Palette::load)
}

/// Switch the window to another theme.
pub fn set(ctx: &egui::Context, t: &ThemeSettings) {
    *CURRENT.write() = Some(Palette::of(t));
    apply_colors(ctx);
}

/// Changes whenever `Palette::load` may return something else.
pub fn stamp() -> Vec<Option<std::time::SystemTime>> {
    let mut s = system_colors::stamp();
    s.push(std::fs::metadata(crate::config::config_path()).and_then(|m| m.modified()).ok());
    s
}

pub fn hint(s: impl Into<String>) -> RichText {
    RichText::new(s).size(12.5).color(palette().dim)
}

pub fn bold(s: impl Into<String>, size: f32) -> RichText {
    RichText::new(s).font(FontId::new(size, FontFamily::Name("bold".into()))).color(palette().text)
}

fn load_fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    // egui's own fonts stay behind the system font as a fallback for missing glyphs.
    let fallback = defs.families[&FontFamily::Proportional].clone();
    let mut bold = fallback.clone();
    for (name, pattern) in [("system", "sans-serif"), ("system-bold", "sans-serif:bold")] {
        match crate::toast::font_file(pattern) {
            Ok(data) => {
                defs.font_data.insert(name.into(), Arc::new(FontData::from_owned(data)));
                let family = if name == "system" { defs.families.get_mut(&FontFamily::Proportional).unwrap() } else { &mut bold };
                family.insert(0, name.into());
            }
            Err(e) => log::warn!("{e:#}"),
        }
    }
    defs.families.insert(FontFamily::Name("bold".into()), bold);
    ctx.set_fonts(defs);
}

pub fn apply(ctx: &egui::Context) {
    load_fonts(ctx);
    apply_colors(ctx);
    apply_spacing(ctx);
}

fn apply_colors(ctx: &egui::Context) {
    let p = palette();
    let mut v = if p.dark { Visuals::dark() } else { Visuals::light() };
    v.window_fill = p.window;
    v.panel_fill = p.window;
    v.window_stroke = Stroke::new(1.0_f32, p.line);
    v.extreme_bg_color = p.field;
    v.text_edit_bg_color = Some(p.field);
    v.code_bg_color = p.field;
    v.faint_bg_color = mix(p.window, p.text, 0.04);
    v.selection.bg_fill = p.accent;
    v.selection.stroke = Stroke::new(1.0_f32, p.on_accent);
    v.hyperlink_color = p.accent;
    v.error_fg_color = p.negative;
    v.warn_fg_color = p.warning;
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: Color32::from_black_alpha(90) };
    let none = Stroke::NONE;
    let w = &mut v.widgets;
    for (state, fill, border) in [
        (&mut w.noninteractive, p.window, Stroke::new(1.0_f32, p.line)),
        (&mut w.inactive, p.button, none),
        (&mut w.hovered, p.button_hover, none),
        (&mut w.active, p.button_hover, none),
        (&mut w.open, p.button_hover, none),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = border;
        state.fg_stroke = Stroke::new(1.0_f32, p.text);
        state.corner_radius = CornerRadius::same(RADIUS);
        state.expansion = 0.0;
    }
    // Check boxes, radio buttons and slider handles use `bg_fill`.
    w.inactive.bg_fill = p.knob;
    w.hovered.bg_fill = mix(p.window, p.text, 0.38);
    w.active.bg_fill = w.hovered.bg_fill;
    ctx.set_visuals(v);
}

fn apply_spacing(ctx: &egui::Context) {
    ctx.style_mut(|s| {
        for (style, size) in [(TextStyle::Body, 14.0), (TextStyle::Button, 14.0), (TextStyle::Small, 12.5), (TextStyle::Monospace, 13.0)] {
            s.text_styles.insert(style, FontId::new(size, if size == 13.0 { FontFamily::Monospace } else { FontFamily::Proportional }));
        }
        s.text_styles.insert(TextStyle::Heading, FontId::new(16.0, FontFamily::Name("bold".into())));
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 4.0);
        s.spacing.interact_size.y = 26.0;
        s.spacing.icon_width = 16.0;
        s.spacing.icon_spacing = 8.0;
        s.spacing.slider_width = 240.0;
        s.spacing.slider_rail_height = 4.0;
        s.animation_time = 0.08;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_the_colours_of_the_system() {
        let (bg, text, accent) = (Color32::from_rgb(0x27, 0x1d, 0x1c), Color32::from_rgb(241, 222, 220), Color32::from_rgb(0xff, 0xb4, 0xac));
        let p = Palette::new(&SystemColors { base: Some((bg, text)), accent: Some(accent), ..Default::default() });
        assert_eq!((p.window, p.text, p.accent, p.on_accent), (bg, text, accent, Color32::BLACK));
    }

    #[test]
    fn every_theme_stays_readable() {
        let g = Color32::from_gray;
        let base = |w, t| SystemColors { base: Some((w, t)), ..Default::default() };
        for c in [
            SystemColors::default(),
            SystemColors { dark: Some(false), ..Default::default() },
            SystemColors { dim: Some(g(230)), ..base(g(240), g(38)) },
            SystemColors { accent: Some(g(16)), ..base(g(16), g(32)) },
            SystemColors { accent: Some(Color32::YELLOW), ..base(Color32::WHITE, Color32::YELLOW) },
            base(g(118), g(128)),
        ] {
            let p = Palette::new(&c);
            assert!(contrast(p.text, p.window) >= 4.5, "text: {c:?}");
            assert!(contrast(p.dim, p.window) >= 2.0 && contrast(p.on_accent, p.accent) >= 4.5, "colours: {c:?}");
        }
    }

    #[test]
    fn simple_and_own_themes_ignore_the_system() {
        let of = |mode| Palette::of(&ThemeSettings { mode, background: [1, 2, 3], text: [250, 250, 250], accent: [200, 100, 0] });
        assert!(of(ThemeMode::Dark).dark && !of(ThemeMode::Light).dark);
        let p = of(ThemeMode::Custom);
        assert_eq!((p.window, p.accent), (Color32::from_rgb(1, 2, 3), Color32::from_rgb(200, 100, 0)));
    }
}
