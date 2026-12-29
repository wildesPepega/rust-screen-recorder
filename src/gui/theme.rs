//! Look of the overlay: colours and font of the Plasma desktop it runs on (Breeze Dark otherwise).

use egui::{Color32, CornerRadius, FontData, FontFamily, FontId, RichText, Stroke, TextStyle, Visuals};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[derive(Clone, PartialEq)]
pub struct Palette {
    pub window: Color32,
    /// Navigation column, slightly set off from the content.
    pub sidebar: Color32,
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

/// KDE writes colours as `r,g,b` or `#rrggbb`.
fn parse_color(s: &str) -> Option<Color32> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix('#') {
        let v = u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6)?;
        return Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
    }
    let p: Vec<u8> = s.split(',').map(|x| x.trim().parse().ok()).collect::<Option<_>>()?;
    (p.len() >= 3).then(|| Color32::from_rgb(p[0], p[1], p[2]))
}

impl Palette {
    /// The colours as they are set right now.
    pub fn load() -> Palette {
        Palette::from_kdeglobals(&scheme_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default())
    }

    /// Read the colours from the contents of `kdeglobals`.
    fn from_kdeglobals(ini: &str) -> Palette {
        let mut colors: HashMap<(String, String), Color32> = HashMap::new();
        let mut group = String::new();
        for l in ini.lines() {
            if let Some(g) = l.trim().strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                group = g.to_string();
            } else if let Some((k, v)) = l.split_once('=') {
                if let Some(c) = group.starts_with("Colors:").then(|| parse_color(v)).flatten() {
                    colors.insert((group.clone(), k.trim().to_string()), c);
                }
            }
        }
        let get = |g: &str, k: &str| colors.get(&(format!("Colors:{g}"), k.to_string())).copied();
        let rgb = Color32::from_rgb;

        // Background and text only as a pair, otherwise a partial scheme could be unreadable.
        let (window, text) = match (get("Window", "BackgroundNormal"), get("Window", "ForegroundNormal")) {
            (Some(w), Some(t)) if contrast(w, t) >= 4.5 => (w, t),
            _ => (rgb(0x20, 0x23, 0x26), rgb(0xfc, 0xfc, 0xfc)),
        };
        let dark = luminance(window) < luminance(text);
        let readable = |c: Option<Color32>, min: f32, or: Color32| c.filter(|c| contrast(*c, window) >= min).unwrap_or(or);
        let accent = readable(get("Selection", "BackgroundNormal"), 1.5, rgb(0x3d, 0xae, 0xe9));
        let on_accent = if contrast(accent, Color32::BLACK) >= contrast(accent, Color32::WHITE) { Color32::BLACK } else { Color32::WHITE };
        Palette {
            window,
            sidebar: mix(window, Color32::BLACK, if dark { 0.16 } else { 0.05 }),
            field: if dark { mix(window, Color32::BLACK, 0.32) } else { mix(window, Color32::WHITE, 0.7) },
            button: mix(window, text, 0.10),
            button_hover: mix(window, text, 0.17),
            line: mix(window, text, 0.13),
            knob: mix(window, text, 0.28),
            text,
            dim: readable(get("Window", "ForegroundInactive"), 4.0, mix(window, text, 0.65)),
            accent,
            on_accent,
            negative: readable(get("Window", "ForegroundNegative"), 3.0, if dark { rgb(0xf0, 0x6a, 0x74) } else { rgb(0xb3, 0x26, 0x1e) }),
            warning: readable(get("Window", "ForegroundNeutral"), 3.0, if dark { rgb(0xf6, 0xa0, 0x3c) } else { rgb(0x9a, 0x54, 0x00) }),
            dark,
        }
    }
}

/// Where Plasma keeps the active colour scheme.
pub fn scheme_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|d| d.join("kdeglobals"))
}

/// Colours of the overlay window; it is a new process every time it opens.
pub fn palette() -> &'static Palette {
    static P: OnceLock<Palette> = OnceLock::new();
    P.get_or_init(Palette::load)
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
    fn uses_the_plasma_colours() {
        let p = Palette::from_kdeglobals(
            "[Colors:Window]\nBackgroundNormal=#271d1c\nForegroundNormal=241,222,220\n[Colors:Selection]\nBackgroundNormal=#ffb4ac\n",
        );
        assert_eq!(p.window, Color32::from_rgb(0x27, 0x1d, 0x1c));
        assert_eq!(p.text, Color32::from_rgb(241, 222, 220));
        assert_eq!((p.accent, p.on_accent), (Color32::from_rgb(0xff, 0xb4, 0xac), Color32::BLACK));
    }

    #[test]
    fn every_scheme_stays_readable() {
        for ini in [
            "",
            "[Colors:Window]\nBackgroundNormal=239,240,241\nForegroundNormal=35,38,41\nForegroundInactive=230,230,230\n",
            "[Colors:Window]\nBackgroundNormal=#101010\n",
            "[Colors:Window]\nBackgroundNormal=#101010\nForegroundNormal=#202020\n[Colors:Selection]\nBackgroundNormal=#101010\n",
        ] {
            let p = Palette::from_kdeglobals(ini);
            assert!(contrast(p.text, p.window) >= 4.5 && contrast(p.text, p.button_hover) >= 4.5, "text: {ini}");
            assert!(contrast(p.dim, p.window) >= 4.0, "dim text: {ini}");
            assert!(contrast(p.negative, p.window) >= 3.0 && contrast(p.on_accent, p.accent) >= 4.5, "colours: {ini}");
        }
    }
}
