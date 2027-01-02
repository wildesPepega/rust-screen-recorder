//! Colours of the desktop the program runs on.
//!
//! * KDE Plasma: `kdeglobals`
//! * LXQt: the palette in `lxqt.conf`
//! * everything else: colours the user set for GTK (also written by matugen and similar tools),
//!   pywal, the GTK theme, and the desktop portal for the accent colour and light or dark

use egui::Color32;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// What a desktop tells about its colours; anything may be missing.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SystemColors {
    /// Background and text, only as a pair: mixed from two sources they could be unreadable.
    pub base: Option<(Color32, Color32)>,
    pub dim: Option<Color32>,
    pub accent: Option<Color32>,
    pub negative: Option<Color32>,
    pub warning: Option<Color32>,
    pub dark: Option<bool>,
}

impl SystemColors {
    /// Fill the gaps with what `other` knows.
    fn or(self, other: SystemColors) -> SystemColors {
        let same_base = self.base.is_none();
        SystemColors {
            base: self.base.or(other.base),
            dim: self.dim.or(other.dim.filter(|_| same_base)),
            accent: self.accent.or(other.accent),
            negative: self.negative.or(other.negative),
            warning: self.warning.or(other.warning),
            dark: self.dark.or(other.dark),
        }
    }
}

/// `r,g,b` (KDE), `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(…)` and `rgba(…)`.
pub fn parse_color(s: &str) -> Option<Color32> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix('#') {
        let v = u32::from_str_radix(h, 16).ok()?;
        let b = |shift: u32| (v >> shift) as u8;
        return match h.len() {
            3 => Some(Color32::from_rgb((b(8) & 15) * 17, (b(4) & 15) * 17, (b(0) & 15) * 17)),
            6 => Some(Color32::from_rgb(b(16), b(8), b(0))),
            8 => Some(Color32::from_rgb(b(24), b(16), b(8))),
            _ => None,
        };
    }
    let list = s.strip_prefix("rgba").or_else(|| s.strip_prefix("rgb")).unwrap_or(s).trim().trim_start_matches('(').trim_end_matches(')');
    let p: Vec<u8> = list.split(',').take(3).map(|x| x.trim().parse().ok()).collect::<Option<_>>()?;
    (p.len() == 3).then(|| Color32::from_rgb(p[0], p[1], p[2]))
}

/// (group, key) → value
fn parse_ini(s: &str) -> HashMap<(String, String), String> {
    let mut group = String::new();
    let mut map = HashMap::new();
    for l in s.lines() {
        if let Some(g) = l.trim().strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = g.to_string();
        } else if let Some((k, v)) = l.split_once('=') {
            map.insert((group.clone(), k.trim().to_string()), v.trim().to_string());
        }
    }
    map
}

fn from_kdeglobals(s: &str) -> SystemColors {
    let ini = parse_ini(s);
    let get = |g: &str, k: &str| ini.get(&(format!("Colors:{g}"), k.to_string())).and_then(|v| parse_color(v));
    SystemColors {
        base: get("Window", "BackgroundNormal").zip(get("Window", "ForegroundNormal")),
        dim: get("Window", "ForegroundInactive"),
        accent: get("Selection", "BackgroundNormal"),
        negative: get("Window", "ForegroundNegative"),
        warning: get("Window", "ForegroundNeutral"),
        dark: None,
    }
}

fn from_lxqt(s: &str) -> SystemColors {
    let ini = parse_ini(s);
    let get = |k: &str| ini.get(&("Palette".to_string(), k.to_string())).and_then(|v| parse_color(v));
    SystemColors { base: get("window_color").zip(get("window_text_color")), accent: get("highlight_color"), ..Default::default() }
}

/// `@define-color name value;` of a GTK style sheet.
fn from_gtk_css(css: &str) -> SystemColors {
    let defs: HashMap<&str, &str> = css
        .split("@define-color")
        .skip(1)
        .filter_map(|d| d.split_once(';')?.0.trim().split_once(char::is_whitespace))
        .map(|(k, v)| (k, v.trim()))
        .collect();
    let get = |names: &[&str]| {
        names.iter().find_map(|name| {
            let mut v = *defs.get(name)?;
            for _ in 0..8 {
                match v.strip_prefix('@') {
                    Some(other) => v = defs.get(other)?,
                    None => break,
                }
            }
            match v {
                "white" => Some(Color32::WHITE),
                "black" => Some(Color32::BLACK),
                _ => parse_color(v),
            }
        })
    };
    SystemColors {
        base: get(&["window_bg_color", "theme_bg_color", "bg_color"]).zip(get(&["window_fg_color", "theme_fg_color", "fg_color"])),
        accent: get(&["accent_bg_color", "theme_selected_bg_color", "selected_bg_color"]),
        negative: get(&["error_color"]),
        warning: get(&["warning_color"]),
        ..Default::default()
    }
}

fn from_pywal(json: &str) -> SystemColors {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return Default::default() };
    let get = |g: &str, k: &str| v[g][k].as_str().and_then(parse_color);
    SystemColors { base: get("special", "background").zip(get("special", "foreground")), accent: get("colors", "color4"), ..Default::default() }
}

/// `org.freedesktop.appearance` of the desktop portal.
#[derive(Debug, Default, Clone, Copy)]
struct Portal {
    dark: Option<bool>,
    accent: Option<(f64, f64, f64)>,
}

impl Portal {
    fn colors(self) -> SystemColors {
        // The specification uses values outside 0 … 1 for "no accent colour".
        let accent = self.accent.filter(|(r, g, b)| [r, g, b].iter().all(|v| (0.0..=1.0).contains(*v)));
        let byte = |v: f64| (v * 255.0).round() as u8;
        SystemColors { accent: accent.map(|(r, g, b)| Color32::from_rgb(byte(r), byte(g), byte(b))), dark: self.dark, ..Default::default() }
    }

    fn read() -> Portal {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            let _ = tx.send(rt.block_on(Portal::ask()).unwrap_or_default());
        });
        // A portal that has to be started first must not delay the overlay.
        rx.recv_timeout(Duration::from_millis(500)).unwrap_or_default()
    }

    async fn ask() -> zbus::Result<Portal> {
        let bus = zbus::Connection::session().await?;
        let portal = zbus::Proxy::new(&bus, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings").await?;
        // `Read` wraps the value twice but, unlike `ReadOne`, exists in every version.
        let read = async |key: &str| portal.call::<_, _, zbus::zvariant::OwnedValue>("Read", &("org.freedesktop.appearance", key)).await.ok();
        let dark = match read("color-scheme").await.and_then(|v| u32::try_from(unwrap_variant(&v)).ok()) {
            Some(1) => Some(true),
            Some(2) => Some(false),
            _ => None,
        };
        let accent = read("accent-color").await.and_then(|v| <(f64, f64, f64)>::try_from(unwrap_variant(&v).try_clone().ok()?).ok());
        Ok(Portal { dark, accent })
    }
}

fn unwrap_variant<'a>(v: &'a zbus::zvariant::Value<'a>) -> &'a zbus::zvariant::Value<'a> {
    match v {
        zbus::zvariant::Value::Value(inner) => unwrap_variant(inner),
        v => v,
    }
}

struct Desktop {
    /// Lower-case names from XDG_CURRENT_DESKTOP.
    names: Vec<String>,
    config: PathBuf,
    cache: PathBuf,
    /// Directories with GTK themes.
    themes: Vec<PathBuf>,
}

impl Desktop {
    fn current() -> Desktop {
        let home = dirs::home_dir().unwrap_or_default();
        let mut themes = vec![home.join(".themes"), dirs::data_dir().unwrap_or_default().join("themes")];
        let data = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        themes.extend(data.split(':').map(|d| Path::new(d).join("themes")));
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Desktop {
            names: var("XDG_CURRENT_DESKTOP").or_else(|| var("XDG_SESSION_DESKTOP")).unwrap_or_default().to_lowercase().split(':').map(String::from).collect(),
            config: dirs::config_dir().unwrap_or_default(),
            cache: dirs::cache_dir().unwrap_or_default(),
            themes,
        }
    }

    fn is(&self, names: &[&str]) -> bool {
        self.names.iter().any(|n| names.contains(&n.as_str()))
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.config.join(file)).unwrap_or_default()
    }

    fn gtk_theme_name(&self) -> Option<String> {
        if self.is(&["xfce"]) {
            let xml = self.read(XFCE);
            let line = xml.lines().find(|l| l.contains("\"ThemeName\""))?;
            return Some(line.split("value=\"").nth(1)?.split('"').next()?.to_string());
        }
        let schema = if self.is(&["x-cinnamon", "cinnamon"]) {
            "org.cinnamon.desktop.interface"
        } else if self.is(&["mate"]) {
            "org.mate.interface"
        } else {
            let ini = parse_ini(&self.read("gtk-3.0/settings.ini"));
            if let Some(name) = ini.get(&("Settings".to_string(), "gtk-theme-name".to_string())) {
                return Some(name.clone());
            }
            "org.gnome.desktop.interface"
        };
        let out = std::process::Command::new("gsettings").args(["get", schema, "gtk-theme"]).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().trim_matches('\'').to_string()).filter(|s| !s.is_empty())
    }

    fn gtk_theme(&self, name: &str, dark: bool) -> SystemColors {
        let files: &[&str] = if dark { &["gtk-dark.css", "gtk.css"] } else { &["gtk.css"] };
        for dir in self.themes.iter().flat_map(|t| ["gtk-4.0", "gtk-3.0"].map(|v| t.join(name).join(v))) {
            for file in files {
                let colors = std::fs::read_to_string(dir.join(file)).map(|css| from_gtk_css(&css)).unwrap_or_default();
                if colors.base.is_some() {
                    return colors;
                }
            }
        }
        // Many themes keep their colours in a compiled resource; the name still tells light from dark.
        SystemColors { dark: name.to_lowercase().contains("dark").then_some(true), ..Default::default() }
    }

    fn colors(&self, portal: impl FnOnce() -> Portal) -> SystemColors {
        if self.is(&["kde"]) {
            return from_kdeglobals(&self.read(KDE));
        }
        let mut c = SystemColors::default();
        if self.is(&["lxqt"]) {
            c = from_lxqt(&self.read(LXQT));
        }
        for css in GTK_CSS {
            c = c.or(from_gtk_css(&self.read(css)));
        }
        if !self.is(&DESKTOPS) {
            c = c.or(from_pywal(&std::fs::read_to_string(self.cache.join(PYWAL)).unwrap_or_default()));
        }
        let portal = portal().colors();
        // libadwaita desktops ignore the GTK theme, which there only applies to old programs.
        if c.base.is_none() && !self.is(&["gnome", "cosmic", "pantheon"]) {
            if let Some(name) = self.gtk_theme_name() {
                let theme = self.gtk_theme(&name, portal.dark == Some(true));
                let fits = |dark: bool| theme.base.is_none_or(|(bg, fg)| (bg.intensity() < fg.intensity()) == dark);
                if portal.dark.is_none_or(fits) {
                    c = c.or(SystemColors { accent: portal.accent.or(theme.accent), ..theme });
                }
            }
        }
        c.or(portal)
    }

    fn files(&self) -> Vec<PathBuf> {
        let mut f: Vec<PathBuf> = [KDE, LXQT, XFCE, "gtk-3.0/settings.ini", "dconf/user"].iter().chain(&GTK_CSS).map(|f| self.config.join(f)).collect();
        f.push(self.cache.join(PYWAL));
        f
    }
}

const KDE: &str = "kdeglobals";
const LXQT: &str = "lxqt/lxqt.conf";
const XFCE: &str = "xfce4/xfconf/xfce-perchannel-xml/xsettings.xml";
/// Files of the user, including those that tools like matugen write and import.
const GTK_CSS: [&str; 4] = ["gtk-4.0/gtk.css", "gtk-4.0/colors.css", "gtk-3.0/gtk.css", "gtk-3.0/colors.css"];
const PYWAL: &str = "wal/colors.json";
/// Full desktops have their own settings; pywal is for window managers, which have none.
const DESKTOPS: [&str; 10] = ["gnome", "cosmic", "pantheon", "budgie", "xfce", "x-cinnamon", "cinnamon", "mate", "lxqt", "deepin"];

pub fn load() -> SystemColors {
    Desktop::current().colors(Portal::read)
}

/// Changes whenever the colours may have changed. Only looks at file times: GNOME and its relatives
/// store every setting in the dconf file.
pub fn stamp() -> Vec<Option<SystemTime>> {
    Desktop::current().files().iter().map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BG: Color32 = Color32::from_rgb(0x10, 0x20, 0x30);
    const FG: Color32 = Color32::from_rgb(0xee, 0xee, 0xee);
    const BLUE: Color32 = Color32::from_rgb(0x35, 0x84, 0xe4);

    fn desktop(name: &str, files: &[(&str, &str)]) -> (Desktop, PathBuf) {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rsr-colors-{}-{n}", std::process::id()));
        for (f, text) in files {
            let f = dir.join(f);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        let d = Desktop { names: name.to_lowercase().split(':').map(String::from).collect(), config: dir.join("config"), cache: dir.join("cache"), themes: vec![dir.join("themes")] };
        (d, dir)
    }

    fn colors(name: &str, files: &[(&str, &str)], portal: Portal) -> SystemColors {
        let (d, dir) = desktop(name, files);
        let c = d.colors(|| portal);
        std::fs::remove_dir_all(dir).unwrap();
        c
    }

    const PORTAL: Portal = Portal { dark: Some(true), accent: Some((0x35 as f64 / 255.0, 0x84 as f64 / 255.0, 0xe4 as f64 / 255.0)) };
    const THEME: &str = "@define-color theme_bg_color #102030;\n@define-color theme_fg_color #eee;\n@define-color theme_selected_bg_color rgb(1, 2, 3);";

    #[test]
    fn color_formats() {
        for s in ["16,32,48", "#102030", "#102030ff", "rgb(16,32,48)", "rgba(16, 32, 48, 0.5)"] {
            assert_eq!(parse_color(s), Some(BG), "{s}");
        }
        assert_eq!(parse_color("#eee"), Some(FG));
        for s in ["", "#12", "mix(red, blue, 0.5)", "#zzzzzz"] {
            assert_eq!(parse_color(s), None, "{s}");
        }
    }

    #[test]
    fn plasma_uses_its_colour_scheme_only() {
        let kde = "[Colors:Window]\nBackgroundNormal=16,32,48\nForegroundNormal=238,238,238\n[Colors:Selection]\nBackgroundNormal=#3584e4\n";
        let c = colors("KDE", &[("config/kdeglobals", kde), ("config/gtk-4.0/gtk.css", "@define-color window_bg_color #fff; @define-color window_fg_color #000;")], Portal::default());
        assert_eq!((c.base, c.accent), (Some((BG, FG)), Some(BLUE)));
    }

    #[test]
    fn gnome_and_cosmic_use_the_portal_and_not_the_old_gtk_theme() {
        for name in ["GNOME", "ubuntu:GNOME", "COSMIC", "Pantheon"] {
            let c = colors(name, &[("config/gtk-3.0/settings.ini", "[Settings]\ngtk-theme-name=T\n"), ("themes/T/gtk-3.0/gtk.css", THEME)], PORTAL);
            assert_eq!((c.base, c.accent, c.dark), (None, Some(BLUE), Some(true)), "{name}");
        }
    }

    #[test]
    fn xfce_uses_its_gtk_theme() {
        let xml = "<property name=\"Net\" type=\"empty\">\n<property name=\"ThemeName\" type=\"string\" value=\"T\"/>\n</property>";
        let c = colors("XFCE", &[("config/xfce4/xfconf/xfce-perchannel-xml/xsettings.xml", xml), ("themes/T/gtk-3.0/gtk.css", THEME)], Portal::default());
        assert_eq!((c.base, c.accent), (Some((BG, FG)), Some(Color32::from_rgb(1, 2, 3))));
    }

    #[test]
    fn lxqt_uses_its_palette() {
        let conf = "[Palette]\nwindow_color=#102030\nwindow_text_color=#eeeeee\nhighlight_color=#3584e4\n";
        let c = colors("LXQt", &[("config/lxqt/lxqt.conf", conf)], Portal::default());
        assert_eq!((c.base, c.accent), (Some((BG, FG)), Some(BLUE)));
    }

    #[test]
    fn window_managers_use_gtk_colours_of_the_user_then_pywal_then_the_theme() {
        let wal = r##"{"special":{"background":"#102030","foreground":"#eeeeee"},"colors":{"color4":"#3584e4"}}"##;
        let css = "@define-color surface #000;\n@define-color window_bg_color @surface;\n@define-color window_fg_color white;\n@define-color accent_bg_color #ff0000;";
        for name in ["Hyprland", "sway", "i3", "niri", "river", ""] {
            let c = colors(name, &[("cache/wal/colors.json", wal), ("config/gtk-4.0/colors.css", css)], Portal::default());
            assert_eq!((c.base, c.accent), (Some((Color32::BLACK, Color32::WHITE)), Some(Color32::from_rgb(255, 0, 0))), "{name}");
            let c = colors(name, &[("cache/wal/colors.json", wal)], Portal::default());
            assert_eq!((c.base, c.accent), (Some((BG, FG)), Some(BLUE)), "{name}");
            let c = colors(name, &[("config/gtk-3.0/settings.ini", "[Settings]\ngtk-theme-name=T\n"), ("themes/T/gtk-3.0/gtk.css", THEME)], Portal::default());
            assert_eq!(c.base, Some((BG, FG)), "{name}");
        }
    }

    #[test]
    fn a_portal_without_an_accent_colour_gives_none() {
        let c = Portal { dark: Some(false), accent: Some((-1.0, -1.0, -1.0)) }.colors();
        assert_eq!((c.accent, c.dark), (None, Some(false)));
    }

    #[test]
    fn a_broken_reference_chain_ends() {
        assert_eq!(from_gtk_css("@define-color window_bg_color @a; @define-color a @window_bg_color; @define-color window_fg_color #fff;").base, None);
    }
}
