//! Settings pages of the in-game overlay (there is no separate settings window).

use super::theme::{bold, hint, palette, LABEL_W};
use super::{fmt_duration, send_async};
use crate::config::*;
use crate::ipc::{Request, Status};
use egui::{ComboBox, DragValue, Grid, RichText, Slider};
use std::sync::mpsc::{channel, Receiver};

pub fn parse_tab(s: &str) -> Option<Tab> {
    Some(match s {
        "capture" => Tab::Home,
        "videos" => Tab::Videos,
        "general" | "global" | "hotkeys" => Tab::General,
        "overlay" | "overlays" => Tab::Overlay,
        "replay" => Tab::Replay,
        "recording" => Tab::Recording,
        "fireshare" => Tab::FireShare,
        "games" => Tab::Games,
        "status" => Tab::Status,
        _ => return None,
    })
}

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Tab {
    /// The tiles, no settings page.
    Home,
    Replay,
    Recording,
    General,
    Overlay,
    Games,
    FireShare,
    Videos,
    Status,
}

impl Tab {
    /// Pages behind the gear button.
    pub const SETTINGS: [Tab; 6] = [Tab::General, Tab::Overlay, Tab::Games, Tab::FireShare, Tab::Videos, Tab::Status];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Home => "",
            Tab::Replay => "Instant Replay",
            Tab::Recording => "Record",
            Tab::Overlay => "Video overlays",
            Tab::Videos => "Videos",
            Tab::General => "General",
            Tab::Games => "Games",
            Tab::FireShare => "FireShare",
            Tab::Status => "Status",
        }
    }
}

/// Groups on the pages of Instant Replay and Record.
const FUNCTION_GROUPS: [&str; 6] = ["Capture", "Video", "Audio", "Saving", "Hotkeys", "Upload"];

#[derive(Clone, Copy, PartialEq)]
enum PathField {
    ReplayOut,
    ReplayBuffer,
    RecordingOut,
}

#[derive(Clone, Copy, PartialEq)]
enum KeyField {
    Overlay,
    Save,
    Replay,
    Record,
}

pub struct SettingsEditor {
    pub cfg: Config,
    saved: Config,
    tab: Tab,
    /// Groups that are folded out.
    unfolded: Vec<&'static str>,
    audio_sources: Vec<AudioDevice>,
    browse: Option<(PathField, Receiver<Option<String>>)>,
    capture_key: Option<KeyField>,
    info: String,
    /// Result of "Test connection" (running / done).
    fs_test: Option<Receiver<Result<String, String>>>,
    fs_result: Option<Result<String, String>>,
    show_token: bool,
    /// Overlay tab state.
    ov_sel: Corner,
    ov_input_tex: Option<(InputOverlay, egui::TextureHandle, [usize; 2])>,
    ov_pad_tex: Option<(ControllerOverlay, egui::TextureHandle, [usize; 2])>,
    /// Live picture of the selected website overlay.
    ov_web: Option<WebPreview>,
    /// Page settings the preview should show, and since when (restart only once typing stopped).
    ov_web_want: Option<(PreviewPage, std::time::Instant)>,
    ov_drag: Option<CropDrag>,
    ov_access: bool,
}

type PreviewPage = (WebsiteOverlay, Option<crate::overlays::web::Fit>);

/// A headless browser rendering the whole page of one website overlay for the editor.
struct WebPreview {
    corner: Corner,
    /// What is being rendered (cut-out removed, preview frame rate).
    cfg: PreviewPage,
    slot: std::sync::Arc<crate::overlays::Slot>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    error: std::sync::Arc<parking_lot::Mutex<Option<String>>>,
    /// Version of the frame that is in `tex`.
    version: u64,
    tex: Option<(egui::TextureHandle, [usize; 2])>,
}

impl WebPreview {
    /// The part of an overlay's settings that changes what the browser renders.
    fn page_of(w: &WebsiteOverlay) -> WebsiteOverlay {
        WebsiteOverlay { crop_x: 0, crop_y: 0, crop_w: 0, crop_h: 0, fps: 10, url: w.url.trim().to_string(), ..w.clone() }
    }

    fn start(corner: Corner, cfg: PreviewPage) -> WebPreview {
        let slot = std::sync::Arc::new(crate::overlays::Slot::default());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let error = std::sync::Arc::new(parking_lot::Mutex::new(None));
        let (c2, s2, st2, e2) = (cfg.clone(), slot.clone(), stop.clone(), error.clone());
        std::thread::spawn(move || {
            if let Err(e) = crate::overlays::web::run(&c2.0, c2.1, &s2, &st2) {
                *e2.lock() = Some(format!("{e:#}"));
            }
        });
        WebPreview { corner, cfg, slot, stop, error, version: 0, tex: None }
    }

    /// Take over a new frame, if there is one.
    fn update(&mut self, ctx: &egui::Context) {
        if let Some((img, version)) = self.slot.get() {
            if version != self.version || self.tex.is_none() {
                let tex = ctx.load_texture("web-preview", to_color_image(&img), egui::TextureOptions::LINEAR);
                self.tex = Some((tex, [img.w as usize, img.h as usize]));
                self.version = version;
            }
        }
    }
}

impl Drop for WebPreview {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Cut-out of a website overlay in page pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Crop {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// What a drag on the page preview does to the cut-out.
#[derive(Clone, Copy, PartialEq, Debug)]
enum CropGrab {
    /// Draw a new rectangle.
    New,
    Move,
    /// Pull the named edges (a corner pulls two).
    Resize { left: bool, right: bool, top: bool, bottom: bool },
}

#[derive(Clone, Copy)]
struct CropDrag {
    grab: CropGrab,
    /// Pointer position (page pixels) and cut-out when the drag started.
    start: (f32, f32),
    orig: Option<Crop>,
}

const CROP_MIN: f32 = 8.0;

/// What would a drag starting at `p` grab? `tol` = how close to an edge counts as on it.
fn crop_grab(crop: Option<Crop>, p: (f32, f32), tol: f32) -> CropGrab {
    let Some(c) = crop else { return CropGrab::New };
    let (x1, y1) = (c.x + c.w, c.y + c.h);
    if p.0 < c.x - tol || p.0 > x1 + tol || p.1 < c.y - tol || p.1 > y1 + tol {
        return CropGrab::New;
    }
    // On a small rectangle the edge zones must not swallow the whole inside.
    let (tx, ty) = (tol.min(c.w / 3.0), tol.min(c.h / 3.0));
    let (left, right) = (p.0 < c.x + tx, p.0 > x1 - tx);
    let (top, bottom) = (p.1 < c.y + ty, p.1 > y1 - ty);
    if left || right || top || bottom {
        CropGrab::Resize { left, right, top, bottom }
    } else {
        CropGrab::Move
    }
}

/// The cut-out after dragging from `d.start` to `now`, kept inside the page.
fn crop_drag(d: &CropDrag, now: (f32, f32), page: (f32, f32)) -> Option<Crop> {
    let clamp = |v: f32, max: f32| v.clamp(0.0, max);
    let (nx, ny) = (clamp(now.0, page.0), clamp(now.1, page.1));
    match (d.grab, d.orig) {
        (CropGrab::Move, Some(o)) => Some(Crop {
            x: clamp(o.x + now.0 - d.start.0, (page.0 - o.w).max(0.0)),
            y: clamp(o.y + now.1 - d.start.1, (page.1 - o.h).max(0.0)),
            ..o
        }),
        (CropGrab::Resize { left, right, top, bottom }, Some(o)) => {
            let (mut x0, mut y0, mut x1, mut y1) = (o.x, o.y, o.x + o.w, o.y + o.h);
            if left {
                x0 = nx.min(x1 - CROP_MIN);
            }
            if right {
                x1 = nx.max(x0 + CROP_MIN);
            }
            if top {
                y0 = ny.min(y1 - CROP_MIN);
            }
            if bottom {
                y1 = ny.max(y0 + CROP_MIN);
            }
            Some(Crop { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
        }
        _ => {
            let (sx, sy) = (clamp(d.start.0, page.0), clamp(d.start.1, page.1));
            let c = Crop { x: sx.min(nx), y: sy.min(ny), w: (sx - nx).abs(), h: (sy - ny).abs() };
            // A click without a real drag keeps the old cut-out.
            if c.w >= CROP_MIN && c.h >= CROP_MIN { Some(c) } else { d.orig }
        }
    }
}

impl SettingsEditor {
    pub fn new(tab: Tab) -> SettingsEditor {
        let cfg = Config::load();
        SettingsEditor {
            saved: cfg.clone(),
            cfg,
            tab,
            unfolded: Self::unfolded_at_first(tab),
            audio_sources: crate::audio::list_devices(),
            browse: None,
            capture_key: None,
            info: String::new(),
            fs_test: None,
            fs_result: None,
            show_token: false,
            ov_sel: Corner::BottomLeft,
            ov_input_tex: None,
            ov_pad_tex: None,
            ov_web: None,
            ov_web_want: None,
            ov_drag: None,
            ov_access: crate::overlays::input::has_access(),
        }
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Go to another page. Unsaved changes stay in the editor.
    pub fn open(&mut self, t: Tab) {
        self.reload();
        self.info.clear();
        self.capture_key = None;
        self.stop_previews();
        self.tab = t;
        self.unfolded = Self::unfolded_at_first(t);
    }

    /// The configuration as it is on disk.
    pub fn saved(&self) -> &Config {
        &self.saved
    }

    /// True while a hotkey is being recorded (Esc must not close the overlay then).
    pub fn is_capturing_key(&self) -> bool {
        self.capture_key.is_some()
    }

    pub fn is_dirty(&self) -> bool {
        self.cfg != self.saved
    }

    fn reload(&mut self) {
        if !self.is_dirty() {
            self.cfg = Config::load();
            self.saved = self.cfg.clone();
        }
    }

    /// Draw the settings of the current page, at most `max_height` high.
    pub fn show(&mut self, ui: &mut egui::Ui, st: Option<&Status>, max_height: f32) {
        self.poll_browse();
        let ctx = ui.ctx().clone();
        if let Some(field) = self.capture_key {
            if let Some(k) = key_string(&ctx) {
                if k != "Escape" {
                    let target = match field {
                        KeyField::Overlay => &mut self.cfg.hotkeys.toggle_overlay,
                        KeyField::Save => &mut self.cfg.hotkeys.save_replay,
                        KeyField::Replay => &mut self.cfg.hotkeys.toggle_replay,
                        KeyField::Record => &mut self.cfg.hotkeys.toggle_recording,
                    };
                    *target = k;
                }
                self.capture_key = None;
            }
        }

        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
        egui::ScrollArea::vertical().id_salt(self.groups()[0]).max_height(max_height).auto_shrink([false, true]).show(ui, |ui| {
            // Keep the controls clear of the scroll bar.
            ui.set_max_width(ui.available_width() - 8.0);
            for (i, group) in self.groups().into_iter().enumerate() {
                if i > 0 {
                    let line = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 1.0));
                    ui.painter().rect_filled(line, 0.0, palette().line);
                    ui.add_space(5.0);
                }
                let open = self.unfolded.contains(&group);
                let top = ui.cursor().min;
                let clicked = group_header(ui, group, open);
                if clicked {
                    self.unfolded.retain(|g| *g != group);
                    if !open {
                        self.unfolded.push(group);
                    } else if group == Tab::Overlay.title() {
                        self.stop_previews();
                    }
                }
                if self.unfolded.contains(&group) {
                    ui.add_space(4.0);
                    ui.push_id(group, |ui| self.group_ui(ui, group, st));
                    ui.add_space(12.0);
                    if clicked {
                        let height = (ui.cursor().top() - top.y).min(max_height);
                        ui.scroll_to_rect(egui::Rect::from_min_size(top, egui::vec2(1.0, height)), None);
                    }
                }
            }
        });
    }

    fn unfolded_at_first(tab: Tab) -> Vec<&'static str> {
        vec![if matches!(tab, Tab::Replay | Tab::Recording) { FUNCTION_GROUPS[0] } else { tab.title() }]
    }

    /// Groups of the open page.
    pub fn groups(&self) -> Vec<&'static str> {
        match self.tab {
            Tab::Replay | Tab::Recording => FUNCTION_GROUPS.to_vec(),
            _ => Tab::SETTINGS.map(Tab::title).to_vec(),
        }
    }

    fn group_ui(&mut self, ui: &mut egui::Ui, group: &str, st: Option<&Status>) {
        match self.tab {
            Tab::Replay => self.replay_ui(ui, group, st),
            Tab::Recording => self.recording_ui(ui, group, st),
            _ => match Tab::SETTINGS.into_iter().find(|t| t.title() == group) {
                Some(Tab::General) => self.general_tab(ui),
                Some(Tab::Overlay) => self.overlay_tab(ui),
                Some(Tab::Games) => self.games_tab(ui, st),
                Some(Tab::FireShare) => self.fireshare_ui(ui),
                Some(Tab::Videos) => self.videos_tab(ui, st),
                Some(Tab::Status) => self.status_tab(ui, st),
                _ => {}
            },
        }
    }

    #[cfg(test)]
    pub fn unfold_only(&mut self, group: &'static str) {
        self.unfolded = vec![group];
    }

    /// Is there something for the save bar to show?
    pub fn has_notice(&self) -> bool {
        self.is_dirty() || !self.info.is_empty()
    }

    pub fn save_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if !self.is_dirty() {
                ui.label(hint(&self.info));
                return;
            }
            ui.label(if self.info.is_empty() { hint("You have unsaved changes.") } else { RichText::new(&self.info).color(palette().negative) });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let p = palette();
                if ui.add(egui::Button::new(RichText::new("Save").color(p.on_accent)).fill(p.accent)).clicked() {
                    self.save();
                }
                if ui.button("Discard").clicked() {
                    self.cfg = self.saved.clone();
                    self.info.clear();
                }
            });
        });
    }
}

/// Line that folds a group out or in. Returns true when it was clicked.
fn group_header(ui: &mut egui::Ui, title: &str, open: bool) -> bool {
    let p = palette();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    if resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(rect, super::theme::RADIUS, p.button);
    }
    let c = rect.left_center() + egui::vec2(14.0, 0.0);
    let arrow = if open { [(-4.5, -2.0), (0.0, 2.5), (4.5, -2.0)] } else { [(-2.0, -4.5), (2.5, 0.0), (-2.0, 4.5)] };
    ui.painter().add(egui::Shape::line(arrow.map(|(x, y)| c + egui::vec2(x, y)).to_vec(), egui::Stroke::new(1.8_f32, p.dim)));
    let font = egui::FontId::new(15.0, egui::FontFamily::Name("bold".into()));
    ui.painter().text(rect.left_center() + egui::vec2(30.0, 0.0), egui::Align2::LEFT_CENTER, title, font, p.text);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Heading between two groups of settings.
fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(22.0);
    ui.label(bold(title, 16.0));
    ui.add_space(4.0);
}

/// Text field as high as the buttons next to it.
fn line_edit(text: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(egui::Margin::symmetric(8, 4))
}

/// Editor for a list with one name per line. Returns true when it was changed.
fn name_list(ui: &mut egui::Ui, id: &str, text: &mut String) -> bool {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(200.0)
        .show(ui, |ui| ui.add(egui::TextEdit::multiline(text).desired_rows(12).desired_width(f32::INFINITY).code_editor()).changed())
        .inner
}

/// Two-column form; the labels are equally wide everywhere, so the controls line up.
fn form(id: impl std::hash::Hash) -> Grid {
    Grid::new(id).num_columns(2).min_col_width(LABEL_W).spacing([16.0, 10.0])
}

fn browse_dir(start: &str) -> Receiver<Option<String>> {
    let (tx, rx) = channel();
    let start = expand_path(start);
    std::thread::spawn(move || {
        let r = std::process::Command::new("kdialog")
            // The overlay's KWin script keeps windows titled "Rust Screen Recorder - …" on top.
            .args(["--title", "Rust Screen Recorder - Choose folder"])
            .arg("--getexistingdirectory")
            .arg(&start)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
        let _ = tx.send(r);
    });
    rx
}

fn combo<T: PartialEq + Copy>(ui: &mut egui::Ui, id: &str, v: &mut T, all: &[T], label: impl Fn(T) -> String) {
    ComboBox::from_id_salt(id).width(300.0).selected_text(label(*v)).show_ui(ui, |ui| {
        for &o in all {
            ui.selectable_value(v, o, label(o));
        }
    });
}

impl SettingsEditor {
    fn path_row(&mut self, ui: &mut egui::Ui, label: &str, field: PathField) {
        ui.label(label);
        ui.horizontal(|ui| {
            let val = match field {
                PathField::ReplayOut => &mut self.cfg.replay.output_dir,
                PathField::ReplayBuffer => &mut self.cfg.replay.disk_buffer_dir,
                PathField::RecordingOut => &mut self.cfg.recording.output_dir,
            };
            ui.add(line_edit(val).desired_width(250.0));
            let start = val.clone();
            if ui.button("Browse…").clicked() && self.browse.is_none() {
                self.browse = Some((field, browse_dir(&start)));
            }
            if ui.button("Open").clicked() {
                super::open_folder(&expand_path(&start));
            }
        });
        ui.end_row();
    }

    fn poll_browse(&mut self) {
        if let Some((field, rx)) = &self.browse {
            if let Ok(r) = rx.try_recv() {
                if let Some(p) = r {
                    match field {
                        PathField::ReplayOut => self.cfg.replay.output_dir = p,
                        PathField::ReplayBuffer => self.cfg.replay.disk_buffer_dir = p,
                        PathField::RecordingOut => self.cfg.recording.output_dir = p,
                    }
                }
                self.browse = None;
            }
        }
    }

    fn save(&mut self) {
        match self.cfg.save() {
            Ok(()) => {
                self.saved = self.cfg.clone();
                send_async(Request::ReloadConfig);
                self.info = "Settings saved.".into();
            }
            Err(e) => self.info = format!("Could not save: {e:#}"),
        }
    }
}

/// Names of the overlay themes the user wrote for Oxytide.
fn own_oxytide_themes() -> Vec<String> {
    let Some(dir) = dirs::config_dir().map(|d| d.join("oxytide/themes/overlay")) else { return vec![] };
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_string());
    let mut names: Vec<String> = files.filter_map(|f| f.strip_suffix(".css").map(String::from)).filter(|n| !OxytideOverlay::THEMES.contains(&n.as_str())).collect();
    names.sort();
    names
}

fn upload_ui(ui: &mut egui::Ui, enabled: bool, on: &mut bool, text: &str) {
    ui.add_enabled(enabled, egui::Checkbox::new(on, text));
    if !enabled {
        ui.label(hint("FireShare is not connected. Set it up behind the gear, under FireShare."));
    }
}

/// What is captured for `p`.
fn source_ui(ui: &mut egui::Ui, p: Purpose, s: &mut CaptureSource, st: Option<&Status>) {
    form(("source", p == Purpose::Replay)).show(ui, |ui| {
        ui.label("Source");
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                for m in CaptureMode::ALL {
                    ui.selectable_value(&mut s.capture_mode, m, m.short());
                }
            });
            ui.label(hint(s.capture_mode.label()));
        });
        ui.end_row();
        match s.capture_mode {
            CaptureMode::Auto | CaptureMode::Desktop => {
                ui.label("Monitor");
                let cur = if s.monitor.is_empty() { "Primary monitor".to_string() } else { s.monitor.clone() };
                ComboBox::from_id_salt("mon").width(300.0).selected_text(cur).show_ui(ui, |ui| {
                    ui.selectable_value(&mut s.monitor, String::new(), "Primary monitor");
                    for o in st.iter().flat_map(|s| &s.outputs) {
                        ui.selectable_value(&mut s.monitor, o.name.clone(), format!("{} – {} ({}×{})", o.name, o.description, o.width, o.height));
                    }
                });
                ui.end_row();
            }
            CaptureMode::Window => {
                ui.label("Window");
                window_list(ui, p, st);
                ui.end_row();
            }
            CaptureMode::Region => {
                ui.label("Region");
                ui.horizontal(|ui| {
                    ui.add(DragValue::new(&mut s.region_x).prefix("x "));
                    ui.add(DragValue::new(&mut s.region_y).prefix("y "));
                    ui.add(DragValue::new(&mut s.region_w).range(16..=16384).prefix("w "));
                    ui.add(DragValue::new(&mut s.region_h).range(16..=16384).prefix("h "));
                });
                ui.end_row();
            }
            CaptureMode::Game => {}
        }
    });
}

/// Open windows do not outlive a session, so the choice goes to the recorder and not into the settings.
fn window_list(ui: &mut egui::Ui, p: Purpose, st: Option<&Status>) {
    let Some(st) = st else { return };
    let selected = if p == Purpose::Replay { &st.replay_window } else { &st.recording_window };
    egui::Frame::new().fill(palette().field).corner_radius(super::theme::RADIUS).inner_margin(6).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("windows").max_height(160.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            if st.windows.is_empty() {
                ui.label(hint("No windows are open."));
            }
            for w in &st.windows {
                let text = format!("{}  ({}×{})", w.caption, w.w, w.h);
                if ui.add(egui::Button::selectable(w.id == *selected, text).truncate()).on_hover_text(&w.class).clicked() {
                    send_async(Request::SelectWindow(p, w.id.clone()));
                }
            }
        });
    });
}

fn video_ui(ui: &mut egui::Ui, id: &str, v: &mut VideoSettings, st: Option<&Status>) {
    let avail: Vec<(Codec, Backend)> = st.map(|s| s.encoders.clone()).unwrap_or_default();
    form(format!("{id}-preset")).show(ui, |ui| {
        ui.label("Quality preset");
        combo(ui, &format!("{id}-p"), &mut v.preset, &Preset::ALL, |p| p.label().into());
        ui.end_row();
    });
    if v.preset != Preset::Custom {
        let p = v.effective();
        let backend = crate::encoders::resolve_backend(p.codec, p.backend, &avail);
        ui.label(
            hint(format!(
                "{} · {} · up to {}×{} @ {} fps · {} kbit/s VBR · {}",
                p.codec.label(),
                backend.map(|b| b.label()).unwrap_or("no encoder found"),
                p.width,
                p.height,
                p.fps,
                p.bitrate_kbps,
                p.container.ext().to_uppercase()
            )),
        );
        if ui.button("Customize this preset…").clicked() {
            v.custom = p;
            v.preset = Preset::Custom;
        }
        return;
    }
    let c = &mut v.custom;
    form(format!("{id}-custom")).show(ui, |ui| {
        ui.label("Codec");
        ComboBox::from_id_salt(format!("{id}-codec")).width(300.0).selected_text(c.codec.label()).show_ui(ui, |ui| {
            for codec in Codec::ALL {
                let ok = avail.is_empty() || avail.iter().any(|(cc, _)| *cc == codec);
                let txt = if ok { codec.label().to_string() } else { format!("{} (no encoder)", codec.label()) };
                ui.selectable_value(&mut c.codec, codec, txt);
            }
        });
        ui.end_row();

        ui.label("Encoder");
        ComboBox::from_id_salt(format!("{id}-backend")).width(300.0).selected_text(c.backend.label()).show_ui(ui, |ui| {
            for b in Backend::ALL {
                let ok = b == Backend::Auto || avail.is_empty() || avail.contains(&(c.codec, b));
                let txt = if ok { b.label().to_string() } else { format!("{} – unavailable", b.label()) };
                ui.add_enabled_ui(ok, |ui| {
                    ui.selectable_value(&mut c.backend, b, txt);
                });
            }
        });
        ui.end_row();

        ui.label("Resolution");
        ui.horizontal(|ui| {
            let native = c.width == 0;
            if ui.selectable_label(native, "Native").clicked() {
                c.width = 0;
                c.height = 0;
            }
            for (w, h) in [(854, 480), (1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
                if ui.selectable_label(c.width == w && c.height == h, format!("{h}p")).clicked() {
                    c.width = w;
                    c.height = h;
                }
            }
        });
        ui.end_row();
        ui.label("");
        ui.horizontal(|ui| {
            ui.add(DragValue::new(&mut c.width).range(0..=7680).suffix(" w"));
            ui.label("×");
            ui.add(DragValue::new(&mut c.height).range(0..=4320).suffix(" h"));
            ui.label(hint("At most; 0 means native."));
        });
        ui.end_row();

        ui.label("Frame rate");
        ui.horizontal(|ui| {
            for f in [30, 60, 120, 144] {
                ui.selectable_value(&mut c.fps, f, format!("{f}"));
            }
            ui.add(DragValue::new(&mut c.fps).range(1..=240).suffix(" fps"));
        });
        ui.end_row();

        ui.label("Rate control");
        combo(ui, &format!("{id}-rc"), &mut c.rate_control, &RateControl::ALL, |r| r.label().into());
        ui.end_row();

        if c.rate_control == RateControl::Quality {
            ui.label("Quality (lower = better)");
            ui.add(Slider::new(&mut c.quality, 0..=51));
        } else {
            ui.label("Bitrate");
            ui.add(Slider::new(&mut c.bitrate_kbps, 500..=100_000).logarithmic(true).suffix(" kbit/s"));
        }
        ui.end_row();

        ui.label("Encoder speed");
        combo(ui, &format!("{id}-speed"), &mut c.speed, &Speed::ALL, |s| s.label().into());
        ui.end_row();

        ui.label("Keyframe interval");
        ui.add(Slider::new(&mut c.keyframe_interval_secs, 0.5..=10.0).suffix(" s"));
        ui.end_row();

        ui.label("10-bit color");
        ui.add_enabled(c.codec != Codec::H264, egui::Checkbox::new(&mut c.ten_bit, "HEVC / AV1 / VP9 only"));
        ui.end_row();

        ui.label("Container");
        combo(ui, &format!("{id}-cont"), &mut c.container, &Container::ALL, |x| x.ext().to_uppercase());
        ui.end_row();
    });
    if c.container == Container::Webm && matches!(c.codec, Codec::H264 | Codec::Hevc) {
        ui.label(RichText::new("WebM cannot hold H.264/HEVC – MKV will be used instead.").color(palette().negative));
    }
}

fn audio_ui(ui: &mut egui::Ui, id: &str, a: &mut AudioSettings, devices: &[AudioDevice]) {
    ui.label(hint("Outputs record what you hear, inputs record microphones."));
    let mut remove = None;
    Grid::new(format!("{id}-devs")).num_columns(5).spacing([16.0, 8.0]).show(ui, |ui| {
        for (i, d) in a.devices.iter_mut().enumerate() {
            let kind = match d.kind {
                AudioKind::Output => "Output",
                AudioKind::Input => "Input",
            };
            ui.label(hint(kind));
            ui.scope(|ui| {
                ui.set_max_width(210.0);
                ui.add(egui::Label::new(&d.label).truncate()).on_hover_text(&d.name);
            });
            ui.scope(|ui| {
                ui.spacing_mut().slider_width = 140.0;
                ui.add(Slider::new(&mut d.volume, 0..=200).suffix(" %"))
            })
            .response
            .on_hover_text("Volume");
            if !a.merge {
                ui.label(hint(format!("Track {}", i + 1)));
            }
            if ui.button("Remove").clicked() {
                remove = Some(i);
            }
            ui.end_row();
        }
    });
    if let Some(i) = remove {
        a.devices.remove(i);
    }
    if a.devices.is_empty() {
        ui.label(hint("No audio will be recorded."));
    }
    ui.horizontal(|ui| {
        for (kind, title) in [(AudioKind::Output, "Add output"), (AudioKind::Input, "Add input")] {
            ui.menu_button(title, |ui| {
                for d in devices.iter().filter(|d| d.kind == kind) {
                    let already = a.devices.iter().any(|x| x.name == d.name);
                    if ui.add_enabled(!already, egui::Button::new(&d.label)).on_hover_text(&d.name).clicked() {
                        a.devices.push(d.clone());
                        ui.close();
                    }
                }
            });
        }
    });
    form(format!("{id}-audio")).show(ui, |ui| {
        ui.label("Tracks");
        ui.horizontal(|ui| {
            ui.radio_value(&mut a.merge, true, "Mix into one track");
            ui.radio_value(&mut a.merge, false, "One track per device");
        });
        ui.end_row();
        ui.label("Audio codec");
        combo(ui, &format!("{id}-ac"), &mut a.codec, &AudioCodec::ALL, |c| c.label().into());
        ui.end_row();
        if a.codec != AudioCodec::Flac {
            ui.label("Audio bitrate");
            ui.add(Slider::new(&mut a.bitrate_kbps, 64..=320).suffix(" kbit/s"));
            ui.end_row();
        }
    });
}

fn key_string(ctx: &egui::Context) -> Option<String> {
    ctx.input(|i| {
        for ev in &i.events {
            if let egui::Event::Key { key, pressed: true, modifiers, .. } = ev {
                let mut parts = vec![];
                if modifiers.ctrl {
                    parts.push("Ctrl".to_string());
                }
                if modifiers.alt {
                    parts.push("Alt".to_string());
                }
                if modifiers.shift {
                    parts.push("Shift".to_string());
                }
                if modifiers.mac_cmd {
                    parts.push("Meta".to_string());
                }
                parts.push(key.name().to_string());
                return Some(parts.join("+"));
            }
        }
        None
    })
}

impl SettingsEditor {
    fn general_tab(&mut self, ui: &mut egui::Ui) {
        form("general").show(ui, |ui| {
            let g = &mut self.cfg.general;
            ui.label("Colours");
            ui.horizontal(|ui| {
                for m in ThemeMode::ALL {
                    ui.selectable_value(&mut g.theme.mode, m, m.label());
                }
            });
            ui.end_row();
            if g.theme.mode == ThemeMode::Custom {
                ui.label("");
                ui.horizontal(|ui| {
                    for (name, color) in [("Background", &mut g.theme.background), ("Text", &mut g.theme.text), ("Accent", &mut g.theme.accent)] {
                        ui.color_edit_button_srgb(color);
                        ui.label(name);
                        ui.add_space(8.0);
                    }
                });
                ui.end_row();
            }
            ui.label("Mouse cursor");
            ui.checkbox(&mut g.show_cursor, "Show the cursor in captures");
            ui.end_row();
            ui.label("Notifications");
            ui.vertical(|ui| {
                ui.checkbox(&mut g.overlay_notifications, "Show notifications over the game");
                ui.checkbox(&mut g.notifications, "Also send them to the Plasma notification centre");
            });
            ui.end_row();
            ui.label("GPU");
            ui.checkbox(&mut g.zero_copy, "Capture and encode on the GPU without copying (VA-API)");
            ui.end_row();
            ui.label("Updates");
            ui.checkbox(&mut g.auto_update, "Install new versions automatically at start");
            ui.end_row();
            ui.label("Autostart");
            ui.checkbox(&mut g.autostart, "Start in the background when I log in");
            ui.end_row();
            self.hotkey_row(ui, "Overlay hotkey", KeyField::Overlay);
        });
        section(ui, "Reset");
        if ui.button("Restore defaults").on_hover_text("Affects every page. Nothing changes until you save.").clicked() {
            self.cfg = Config::default();
        }
    }

    fn replay_ui(&mut self, ui: &mut egui::Ui, group: &str, st: Option<&Status>) {
        match group {
            "Capture" => {
                source_ui(ui, Purpose::Replay, &mut self.cfg.replay.source, st);
                form("replay").show(ui, |ui| {
                    let r = &mut self.cfg.replay;
                    ui.label("Replay length");
                    ui.add(Slider::new(&mut r.duration_secs, 5..=1200).suffix(" s").logarithmic(true));
                    ui.end_row();
                    ui.label("Automatic start");
                    ui.checkbox(&mut r.auto_start, "Turn on by itself");
                    ui.end_row();
                });
            }
            "Video" => video_ui(ui, "replay-v", &mut self.cfg.replay.video, st),
            "Audio" => audio_ui(ui, "replay-a", &mut self.cfg.replay.audio, &self.audio_sources),
            "Saving" => {
                form("replay-paths").show(ui, |ui| {
                    self.path_row(ui, "Save clips to", PathField::ReplayOut);
                    ui.label("Buffer storage");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.cfg.replay.storage, ReplayStorage::Ram, "RAM");
                        ui.radio_value(&mut self.cfg.replay.storage, ReplayStorage::Disk, "Disk");
                    });
                    ui.end_row();
                    if self.cfg.replay.storage == ReplayStorage::Disk {
                        self.path_row(ui, "Disk buffer folder", PathField::ReplayBuffer);
                    }
                });
                let v = self.cfg.replay.video.effective();
                let mb = (v.bitrate_kbps as u64 + self.cfg.replay.audio.bitrate_kbps as u64) * self.cfg.replay.duration_secs as u64 / 8 / 1000;
                let place = if self.cfg.replay.storage == ReplayStorage::Ram { "of RAM" } else { "of disk space" };
                ui.label(hint(format!("≈ {mb} MB {place} used for the buffer at the configured bitrate.")));
            }
            "Hotkeys" => {
                form("replay-keys").show(ui, |ui| {
                    self.hotkey_row(ui, "Save clip", KeyField::Save);
                    self.hotkey_row(ui, "Turn on / off", KeyField::Replay);
                });
            }
            _ => {
                let fs = &mut self.cfg.fireshare;
                upload_ui(ui, fs.enabled, &mut fs.auto_upload_replays, "Upload every saved clip to FireShare");
            }
        }
    }

    fn fireshare_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.fs_test {
            if let Ok(r) = rx.try_recv() {
                self.fs_result = Some(r);
                self.fs_test = None;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        ui.label(
            hint("Upload clips to your own FireShare server and get a link to share. Create the token in FireShare under Settings, Security, Upload Tokens."),
        );
        let fs = &mut self.cfg.fireshare;
        ui.checkbox(&mut fs.enabled, "Enable FireShare");
        if !fs.enabled {
            return;
        }
        let mut test = false;
        form("fireshare").show(ui, |ui| {
            ui.label("Server URL");
            ui.add(line_edit(&mut fs.url).hint_text("https://clips.example.com").desired_width(420.0));
            ui.end_row();
            ui.label("Upload token");
            ui.horizontal(|ui| {
                ui.add(line_edit(&mut fs.token).password(!self.show_token).hint_text("fsk_…").desired_width(330.0));
                if ui.button(if self.show_token { "Hide" } else { "Show" }).clicked() {
                    self.show_token = !self.show_token;
                }
            });
            ui.end_row();
            ui.label("");
            ui.horizontal(|ui| {
                test = ui.add_enabled(self.fs_test.is_none(), egui::Button::new("Test connection")).clicked();
                match (&self.fs_test, &self.fs_result) {
                    (Some(_), _) => {
                        ui.spinner();
                    }
                    (None, Some(Ok(user))) => {
                        ui.label(RichText::new(format!("Connected as {user}")).color(palette().accent));
                    }
                    (None, Some(Err(e))) => {
                        ui.label(RichText::new(e).color(palette().negative));
                    }
                    _ => {}
                }
            });
            ui.end_row();
            ui.label("Upload");
            ui.vertical(|ui| {
                ui.checkbox(&mut fs.copy_link, "Copy the share link to the clipboard");
                ui.label(hint("What is uploaded by itself is set for Instant Replay and Record separately."));
            });
            ui.end_row();
            ui.label("Games");
            ui.vertical(|ui| {
                ui.checkbox(&mut fs.link_game, "Link clips to the game in FireShare's library");
                ui.checkbox(&mut fs.folder_per_game, "Use a FireShare folder per game");
            });
            ui.end_row();
            if !fs.folder_per_game {
                ui.label("Folder");
                ui.add(line_edit(&mut fs.folder).hint_text("FireShare's default upload folder").desired_width(300.0));
                ui.end_row();
            }
        });
        ui.label(
            hint("MKV clips are converted to MP4 (lossless) for the upload. Whether the link is public depends on FireShare's privacy defaults."),
        );
        if test {
            let cfg = fs.clone();
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                let _ = tx.send(crate::fireshare::check(&cfg).map_err(|e| format!("{e:#}")));
            });
            self.fs_test = Some(rx);
            self.fs_result = None;
        }
    }

    fn overlay_tab(&mut self, ui: &mut egui::Ui) {
        self.sync_web_preview(ui.ctx());

        ui.label(
            hint("Overlays become part of recordings and clips; you do not see them on your screen. Click a corner to set it up."),
        );
        ui.checkbox(&mut self.cfg.overlays.enabled, "Show overlays in recordings and clips");
        ui.add_space(6.0);

        // ---- 16:9 monitor with the four corners -------------------------------------------------
        let mon_w = ui.available_width().min(560.0);
        let mon_h = mon_w * 9.0 / 16.0;
        let (resp, painter) = ui.allocate_painter(egui::vec2(mon_w, mon_h), egui::Sense::click());
        let screen = resp.rect;
        painter.rect_filled(screen, 0.0, egui::Color32::from_gray(0x5c));
        painter.text(screen.center(), egui::Align2::CENTER_CENTER, "Your video", egui::FontId::proportional(16.0), egui::Color32::from_white_alpha(110));

        self.ensure_input_preview(ui.ctx());
        self.ensure_controller_preview(ui.ctx());
        let enabled = self.cfg.overlays.enabled;
        for corner in Corner::ALL {
            let slot = self.cfg.overlays.slot(corner).clone();
            let (iw, ih) = self.estimated_size(corner, &slot);
            let (sw, sh) = (screen.width() as u32 * 4, screen.height() as u32 * 4); // sub-pixel precision
            let (x, y, w, h) = if slot.kind == OverlayKind::None {
                // empty corner: small placeholder box
                crate::overlays::place(corner, 18.0, 3.0, 16, 9, sw, sh)
            } else {
                crate::overlays::place(corner, slot.size_percent, slot.margin_percent, iw, ih, sw, sh)
            };
            let r = egui::Rect::from_min_size(
                screen.min + egui::vec2(x as f32 / 4.0, y as f32 / 4.0),
                egui::vec2(w as f32 / 4.0, h as f32 / 4.0),
            );
            let selected = self.ov_sel == corner;
            let hovered = resp.hover_pos().is_some_and(|p| r.contains(p));
            if slot.kind == OverlayKind::None {
                painter.rect_stroke(r, 6.0, egui::Stroke::new(1.5_f32, egui::Color32::from_white_alpha(if hovered { 200 } else { 110 })), egui::StrokeKind::Inside);
                painter.text(r.center(), egui::Align2::CENTER_CENTER, "Add", egui::FontId::proportional(13.0), egui::Color32::from_white_alpha(200));
            } else {
                let tint = egui::Color32::from_white_alpha(((if enabled { 255.0 } else { 110.0 }) * slot.opacity) as u8);
                let textured = match slot.kind {
                    OverlayKind::Input => self.ov_input_tex.as_ref().map(|(_, t, _)| t.id()),
                    OverlayKind::Controller => self.ov_pad_tex.as_ref().filter(|(c, _, _)| *c == slot.controller).map(|(_, t, _)| t.id()),
                    OverlayKind::Website | OverlayKind::Oxytide => self.ov_web.as_ref().filter(|p| p.corner == corner).and_then(|p| p.tex.as_ref()).map(|(t, _)| t.id()),
                    _ => None,
                };
                match textured {
                    Some(id) => {
                        let uv = if slot.kind == OverlayKind::Website { self.crop_uv(&slot) } else { egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)) };
                        if slot.kind == OverlayKind::Website && !slot.website.transparent {
                            painter.rect_filled(r, 0.0, egui::Color32::WHITE.gamma_multiply(tint.a() as f32 / 255.0));
                        }
                        if slot.kind == OverlayKind::Oxytide {
                            // Nothing else is there to see while no music plays.
                            painter.rect_stroke(r, 0.0, egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(70)), egui::StrokeKind::Inside);
                        }
                        painter.image(id, r, uv, tint);
                    }
                    None => {
                        painter.rect_filled(r, 6.0, egui::Color32::from_rgba_unmultiplied(20, 22, 28, 200));
                        let icon = match slot.kind {
                            OverlayKind::Webcam => "Webcam",
                            OverlayKind::Website => "Website",
                            _ => slot.kind.label(),
                        };
                        painter.text(r.center(), egui::Align2::CENTER_CENTER, icon, egui::FontId::proportional(13.0), egui::Color32::WHITE);
                    }
                }
            }
            if selected {
                painter.rect_stroke(r.expand(2.0), 7.0, egui::Stroke::new(2.0_f32, palette().accent), egui::StrokeKind::Outside);
            } else if hovered && slot.kind != OverlayKind::None {
                painter.rect_stroke(r.expand(1.0), 7.0, egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(160)), egui::StrokeKind::Outside);
            }
            if resp.clicked() && hovered {
                self.ov_sel = corner;
            }
        }
        // clicking anywhere selects the nearest corner
        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let left = p.x < screen.center().x;
                let top = p.y < screen.center().y;
                self.ov_sel = match (top, left) {
                    (true, true) => Corner::TopLeft,
                    (true, false) => Corner::TopRight,
                    (false, true) => Corner::BottomLeft,
                    (false, false) => Corner::BottomRight,
                };
            }
        }

        // ---- settings of the selected corner -------------------------------------------------
        ui.add_space(8.0);
        let corner = self.ov_sel;
        ui.label(bold(format!("{} corner", corner.label()), 16.0));
        let slot = self.cfg.overlays.slot_mut(corner);
        ui.horizontal_wrapped(|ui| {
            for k in OverlayKind::ALL {
                ui.selectable_value(&mut slot.kind, k, k.label());
            }
        });
        if slot.kind == OverlayKind::None {
            return;
        }
        form("ov-common").show(ui, |ui| {
            ui.label("Size");
            ui.add(Slider::new(&mut slot.size_percent, 2.0..=100.0).fixed_decimals(1).suffix(" % of the video width"));
            ui.end_row();
            ui.label("Opacity");
            let mut op = slot.opacity * 100.0;
            if ui.add(Slider::new(&mut op, 10.0..=100.0).suffix(" %")).changed() {
                slot.opacity = op / 100.0;
            }
            ui.end_row();
            ui.label("Distance to the edge");
            ui.add(Slider::new(&mut slot.margin_percent, 0.0..=30.0).fixed_decimals(1).suffix(" % of the video height"));
            ui.end_row();
        });
        ui.add_space(6.0);
        match slot.kind {
            OverlayKind::Input => {
                form("ov-input").show(ui, |ui| {
                    ui.label("Keyboard");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut slot.input.layout, KeyboardLayout::Gaming, "Gaming (left half)");
                        ui.radio_value(&mut slot.input.layout, KeyboardLayout::Full, "Whole keyboard");
                    });
                    ui.end_row();
                    ui.label("Mouse");
                    ui.checkbox(&mut slot.input.show_mouse, "Show the mouse");
                    ui.end_row();
                    ui.label("Key labels");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut slot.input.labels, KeyLabels::Auto, "Automatic");
                        ui.radio_value(&mut slot.input.labels, KeyLabels::De, "German (QWERTZ)");
                        ui.radio_value(&mut slot.input.labels, KeyLabels::Us, "US (QWERTY)");
                    });
                    ui.end_row();
                });
                if !self.ov_access {
                    ui.add_space(6.0);
                    egui::Frame::new().fill(palette().field).stroke(egui::Stroke::new(1.0_f32, palette().warning)).corner_radius(super::theme::RADIUS).inner_margin(10).show(ui, |ui| {
                        ui.label(RichText::new("Keyboard & mouse access needed").strong());
                        ui.label("Wayland does not let apps see global key presses. The overlay reads your keyboard and mouse directly, which needs membership in the 'input' group. Run this once, then log out and back in:");
                        let mut cmd = "sudo usermod -aG input $USER".to_string();
                        ui.add(line_edit(&mut cmd).code_editor().desired_width(320.0));
                        ui.label(hint("Note: every program you run can then read keyboard input. Rust Screen Recorder only uses the current key state for drawing and never stores it."));
                    });
                }
            }
            OverlayKind::Webcam => {
                let cams = crate::overlays::webcam::list();
                form("ov-cam").show(ui, |ui| {
                    ui.label("Camera");
                    let cur = if slot.webcam.device.is_empty() {
                        "First camera".to_string()
                    } else {
                        cams.iter().find(|(d, _)| *d == slot.webcam.device).map(|(d, n)| format!("{n} ({d})")).unwrap_or(slot.webcam.device.clone())
                    };
                    ComboBox::from_id_salt("ov-cam-dev").width(320.0).selected_text(cur).show_ui(ui, |ui| {
                        ui.selectable_value(&mut slot.webcam.device, String::new(), "First camera");
                        for (d, n) in &cams {
                            ui.selectable_value(&mut slot.webcam.device, d.clone(), format!("{n} ({d})"));
                        }
                    });
                    ui.end_row();
                    ui.label("Mirror");
                    ui.checkbox(&mut slot.webcam.mirror, "Mirror the image");
                    ui.end_row();
                });
                if cams.is_empty() {
                    ui.label(RichText::new("No webcam is connected right now.").color(palette().negative));
                }
            }
            OverlayKind::Website => {
                let w = &mut slot.website;
                let mut reload = false;
                form("ov-web").show(ui, |ui| {
                    ui.label("URL");
                    ui.add(line_edit(&mut w.url).hint_text("https://… (alerts, chat, widgets)").desired_width(420.0));
                    ui.end_row();
                    ui.label("Page size");
                    ui.horizontal(|ui| {
                        ui.add(DragValue::new(&mut w.page_width).range(200..=3840).suffix(" px"));
                        ui.label("×");
                        ui.add(DragValue::new(&mut w.page_height).range(100..=2160).suffix(" px"));
                        for (pw, ph) in [(1920, 1080), (1280, 720), (800, 600)] {
                            if ui.selectable_label(w.page_width == pw && w.page_height == ph, format!("{pw}×{ph}")).clicked() {
                                w.page_width = pw;
                                w.page_height = ph;
                            }
                        }
                    })
                    .response
                    .on_hover_text("The browser window the page is rendered in. The cut-out below is measured in these pixels.");
                    ui.end_row();
                    ui.label("Zoom");
                    ui.add(Slider::new(&mut w.zoom_percent, 25..=400).suffix(" %"))
                        .on_hover_text("Makes the page content bigger or smaller, like Ctrl + / Ctrl − in a browser.");
                    ui.end_row();
                    ui.label("Update rate");
                    ui.add(Slider::new(&mut w.fps, 1..=60).suffix(" fps"))
                        .on_hover_text("How often the overlay may change per second. Lower values need less CPU; the page is only redrawn when it changes anyway.");
                    ui.end_row();
                    ui.label("Background");
                    ui.checkbox(&mut w.transparent, "Transparent page background");
                    ui.end_row();
                    ui.label("Custom CSS");
                    ui.add(
                        egui::TextEdit::multiline(&mut w.custom_css)
                            .code_editor()
                            .desired_rows(2)
                            .desired_width(420.0)
                            .hint_text("body { font-size: 20px }  .ad { display: none }"),
                    )
                    .on_hover_text("Extra styles for the page: hide elements, change fonts or colours.");
                    ui.end_row();
                    ui.label("Preview");
                    ui.horizontal(|ui| {
                        let p = self.ov_web.as_ref().filter(|p| p.corner == corner);
                        let err = p.and_then(|p| p.error.lock().clone());
                        if w.url.trim().is_empty() {
                            ui.label(hint("Enter a URL to see the page."));
                        } else if let Some(e) = err {
                            ui.label(RichText::new(e).color(palette().negative));
                        } else if p.is_some_and(|p| p.tex.is_some()) && self.ov_web_want.is_none() {
                            ui.label(RichText::new("Live").color(palette().accent));
                        } else {
                            ui.spinner();
                            ui.label("Loading");
                        }
                        reload = ui.add_enabled(p.is_some(), egui::Button::new("Reload page")).clicked();
                    });
                    ui.end_row();
                });
                if crate::overlays::web::find_browser().is_none() {
                    ui.label(RichText::new("No Chromium-based browser found (Chromium, Chrome, Brave, Edge or Vivaldi is needed).").color(palette().negative));
                }
                if reload {
                    self.ov_web = None;
                }
                self.website_editor(ui, corner);
            }
            OverlayKind::Oxytide => {
                let o = &mut slot.oxytide;
                let mut reload = false;
                form("ov-oxytide").show(ui, |ui| {
                    ui.label("Look");
                    let name = |t: &str| if t.is_empty() { "As in Oxytide".to_string() } else { t.to_string() };
                    ComboBox::from_id_salt("ov-oxytide-theme").width(300.0).selected_text(name(&o.theme)).show_ui(ui, |ui| {
                        for t in std::iter::once(String::new()).chain(OxytideOverlay::THEMES.map(String::from)).chain(own_oxytide_themes()) {
                            let text = name(&t);
                            ui.selectable_value(&mut o.theme, t, text);
                        }
                    });
                    ui.end_row();
                    ui.label("Lyrics");
                    ui.horizontal(|ui| {
                        for l in OxytideLyrics::ALL {
                            ui.selectable_value(&mut o.lyrics, l, l.label());
                        }
                    });
                    ui.end_row();
                    ui.label("Port");
                    ui.add(DragValue::new(&mut o.port).range(1..=65535)).on_hover_text("As in Oxytide under Settings, Overlay & API");
                    ui.end_row();
                    ui.label("Preview");
                    ui.horizontal_wrapped(|ui| {
                        let p = self.ov_web.as_ref().filter(|p| p.corner == corner);
                        if let Some(e) = p.and_then(|p| p.error.lock().clone()) {
                            ui.label(RichText::new(e).color(palette().negative));
                        } else if p.is_some_and(|p| p.tex.is_some()) && self.ov_web_want.is_none() {
                            ui.label(RichText::new("Connected").color(palette().accent));
                        } else {
                            ui.spinner();
                            ui.label("Loading");
                        }
                        reload = ui.button("Reload").clicked();
                    });
                    ui.end_row();
                });
                ui.label(hint("Shows the song that plays in Oxytide, and nothing while the music is paused. Switch on \"Overlay web page\" in Oxytide under Settings, Overlay & API."));
                if crate::overlays::web::find_browser().is_none() {
                    ui.label(RichText::new("No Chromium-based browser found (Chromium, Chrome, Brave, Edge or Vivaldi is needed).").color(palette().negative));
                }
                if reload {
                    self.ov_web = None;
                }
            }
            OverlayKind::Controller => {
                form("ov-pad").show(ui, |ui| {
                    ui.label("Controller");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut slot.controller.model, ControllerModel::Xbox, "Xbox");
                        ui.radio_value(&mut slot.controller.model, ControllerModel::PlayStation, "PlayStation");
                    });
                    ui.end_row();
                    ui.label("Auto-hide");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut slot.controller.auto_hide, "Only show while the controller is used");
                        ui.add_enabled(
                            slot.controller.auto_hide,
                            egui::DragValue::new(&mut slot.controller.hide_after_secs).range(1..=60).suffix(" s"),
                        )
                        .on_hover_text("Fades out after this long without input");
                    });
                    ui.end_row();
                });
                ui.label(
                    hint("Shows buttons, sticks and triggers of any connected controller. The model only changes the look – a PlayStation pad can be shown as an Xbox controller and the other way round."),
                );
            }
            OverlayKind::None => {}
        }
    }

    /// Image size used for the preview boxes.
    fn estimated_size(&self, corner: Corner, slot: &OverlaySlot) -> (u32, u32) {
        match slot.kind {
            OverlayKind::Input => self.ov_input_tex.as_ref().map(|(_, _, s)| (s[0] as u32, s[1] as u32)).unwrap_or((700, 260)),
            OverlayKind::Webcam => (16, 9),
            OverlayKind::Controller => self.ov_pad_tex.as_ref().map(|(_, _, s)| (s[0] as u32, s[1] as u32)).unwrap_or((560, 384)),
            OverlayKind::Website => {
                let w = &slot.website;
                if w.crop_w > 0 && w.crop_h > 0 {
                    (w.crop_w, w.crop_h)
                } else {
                    (w.page_width.max(1), w.page_height.max(1))
                }
            }
            OverlayKind::Oxytide => {
                let p = self.ov_web.as_ref().filter(|p| p.corner == corner);
                p.and_then(|p| p.tex.as_ref()).map(|(_, s)| (s[0] as u32, s[1] as u32)).unwrap_or((320, 90))
            }
            OverlayKind::None => (16, 9),
        }
    }

    fn crop_uv(&self, slot: &OverlaySlot) -> egui::Rect {
        let w = &slot.website;
        let (pw, ph) = (w.page_width.max(1) as f32, w.page_height.max(1) as f32);
        if w.crop_w == 0 || w.crop_h == 0 {
            return egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        }
        egui::Rect::from_min_max(
            egui::pos2(w.crop_x as f32 / pw, w.crop_y as f32 / ph),
            egui::pos2(((w.crop_x + w.crop_w) as f32 / pw).min(1.0), ((w.crop_y + w.crop_h) as f32 / ph).min(1.0)),
        )
    }

    fn ensure_input_preview(&mut self, ctx: &egui::Context) {
        let Some(slot) = Corner::ALL.iter().map(|c| self.cfg.overlays.slot(*c)).find(|s| s.kind == OverlayKind::Input) else { return };
        if self.ov_input_tex.as_ref().is_some_and(|(c, _, _)| *c == slot.input) {
            return;
        }
        if let Some(img) = crate::overlays::input::preview(&slot.input) {
            let tex = ctx.load_texture("input-preview", to_color_image(&img), egui::TextureOptions::LINEAR);
            self.ov_input_tex = Some((slot.input.clone(), tex, [img.w as usize, img.h as usize]));
        }
    }

    fn ensure_controller_preview(&mut self, ctx: &egui::Context) {
        let Some(slot) = Corner::ALL.iter().map(|c| self.cfg.overlays.slot(*c)).find(|s| s.kind == OverlayKind::Controller) else { return };
        if self.ov_pad_tex.as_ref().is_some_and(|(c, _, _)| *c == slot.controller) {
            return;
        }
        if let Some(img) = crate::overlays::controller::preview(&slot.controller) {
            let tex = ctx.load_texture("controller-preview", to_color_image(&img), egui::TextureOptions::LINEAR);
            self.ov_pad_tex = Some((slot.controller.clone(), tex, [img.w as usize, img.h as usize]));
        }
    }

    /// Stop the website preview's browser (when the overlay tab is left).
    pub fn stop_previews(&mut self) {
        self.ov_web = None;
        self.ov_web_want = None;
    }

    /// Keep the live website preview in step with the selected corner and its page settings.
    fn sync_web_preview(&mut self, ctx: &egui::Context) {
        let slot = self.cfg.overlays.slot(self.ov_sel);
        let want = match slot.kind {
            OverlayKind::Website if !slot.website.url.trim().is_empty() => Some((WebPreview::page_of(&slot.website), None)),
            OverlayKind::Oxytide => {
                let (page, fit) = slot.oxytide.page(self.ov_sel);
                Some((WebPreview::page_of(&page), fit))
            }
            _ => None,
        };
        let want = want.filter(|_| crate::overlays::web::find_browser().is_some());
        let Some(want) = want else {
            self.stop_previews();
            return;
        };
        let corner = self.ov_sel;
        if self.ov_web.as_ref().is_some_and(|p| p.corner == corner && p.cfg == want) {
            self.ov_web_want = None;
        } else {
            // Start (or restart) once the settings have been stable for a moment, so typing a
            // URL does not launch a browser per keystroke.
            let now = std::time::Instant::now();
            let since = match &self.ov_web_want {
                Some((w, t)) if *w == want => *t,
                _ => now,
            };
            let first = self.ov_web.is_none() && self.ov_web_want.is_none();
            if first || now.duration_since(since) > std::time::Duration::from_millis(700) {
                self.ov_web = Some(WebPreview::start(corner, want));
                self.ov_web_want = None;
            } else {
                self.ov_web_want = Some((want, since));
            }
        }
        if let Some(p) = &mut self.ov_web {
            p.update(ctx);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    /// Live picture of the page with a cut-out that can be drawn, moved and resized.
    fn website_editor(&mut self, ui: &mut egui::Ui, corner: Corner) {
        let Some((tex, size)) = self.ov_web.as_ref().filter(|p| p.corner == corner).and_then(|p| p.tex.clone()) else { return };
        ui.add_space(4.0);
        ui.label(
            hint("Drag on the page to cut out the visible part. Drag inside the frame to move it, drag its edges or corners to resize it."),
        );
        let (pw, ph) = (size[0] as f32, size[1] as f32);
        let disp_w = ui.available_width().min(760.0);
        let disp_h = disp_w * ph / pw;
        let (resp, painter) = ui.allocate_painter(egui::vec2(disp_w, disp_h), egui::Sense::drag());
        let r = resp.rect;
        let slot = self.cfg.overlays.slot_mut(corner);
        let w = &mut slot.website;
        if w.transparent {
            // checkerboard so transparent parts are visible
            let cell = 12.0;
            let (nx, ny) = ((disp_w / cell).ceil() as i32, (disp_h / cell).ceil() as i32);
            for iy in 0..ny {
                for ix in 0..nx {
                    let col = if (ix + iy) % 2 == 0 { egui::Color32::from_gray(58) } else { egui::Color32::from_gray(42) };
                    let cr = egui::Rect::from_min_size(r.min + egui::vec2(ix as f32 * cell, iy as f32 * cell), egui::vec2(cell, cell)).intersect(r);
                    painter.rect_filled(cr, 0.0, col);
                }
            }
        } else {
            painter.rect_filled(r, 0.0, egui::Color32::WHITE);
        }
        painter.image(tex.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);

        let to_page = |p: egui::Pos2| ((p.x - r.min.x) / disp_w * pw, (p.y - r.min.y) / disp_h * ph);
        let current = (w.crop_w > 0 && w.crop_h > 0).then(|| Crop { x: w.crop_x as f32, y: w.crop_y as f32, w: w.crop_w as f32, h: w.crop_h as f32 });
        let tol = 9.0 * pw / disp_w;
        if resp.drag_started() {
            if let Some(p) = resp.interact_pointer_pos() {
                let start = to_page(p);
                self.ov_drag = Some(CropDrag { grab: crop_grab(current, start, tol), start, orig: current });
            }
        }
        if let (Some(d), Some(p)) = (&self.ov_drag, resp.interact_pointer_pos()) {
            if resp.dragged() || resp.drag_stopped() {
                if let Some(c) = crop_drag(d, to_page(p), (pw, ph)) {
                    w.crop_x = c.x.round() as u32;
                    w.crop_y = c.y.round() as u32;
                    w.crop_w = (c.w.round() as u32).max(1);
                    w.crop_h = (c.h.round() as u32).max(1);
                }
            }
        }
        if resp.drag_stopped() {
            self.ov_drag = None;
        }
        // Show what a drag would do.
        let grab = self.ov_drag.map(|d| d.grab).or_else(|| resp.hover_pos().map(|p| crop_grab(current, to_page(p), tol)));
        if let Some(g) = grab {
            ui.ctx().set_cursor_icon(match g {
                CropGrab::New => egui::CursorIcon::Crosshair,
                CropGrab::Move => egui::CursorIcon::Move,
                CropGrab::Resize { left, right, top, bottom } => match (left || right, top || bottom) {
                    (true, false) => egui::CursorIcon::ResizeHorizontal,
                    (false, true) => egui::CursorIcon::ResizeVertical,
                    _ if (left && top) || (right && bottom) => egui::CursorIcon::ResizeNwSe,
                    _ => egui::CursorIcon::ResizeNeSw,
                },
            });
        }
        // cut-out frame with handles, everything else dimmed
        if w.crop_w > 0 && w.crop_h > 0 {
            let cr = egui::Rect::from_min_size(
                r.min + egui::vec2(w.crop_x as f32 / pw * disp_w, w.crop_y as f32 / ph * disp_h),
                egui::vec2(w.crop_w as f32 / pw * disp_w, w.crop_h as f32 / ph * disp_h),
            )
            .intersect(r);
            let dim = egui::Color32::from_black_alpha(150);
            painter.rect_filled(egui::Rect::from_min_max(r.min, egui::pos2(r.max.x, cr.min.y)), 0.0, dim);
            painter.rect_filled(egui::Rect::from_min_max(egui::pos2(r.min.x, cr.max.y), r.max), 0.0, dim);
            painter.rect_filled(egui::Rect::from_min_max(egui::pos2(r.min.x, cr.min.y), egui::pos2(cr.min.x, cr.max.y)), 0.0, dim);
            painter.rect_filled(egui::Rect::from_min_max(egui::pos2(cr.max.x, cr.min.y), egui::pos2(r.max.x, cr.max.y)), 0.0, dim);
            painter.rect_stroke(cr, 0.0, egui::Stroke::new(2.0_f32, palette().accent), egui::StrokeKind::Outside);
            for (fx, fy) in [(0.0, 0.0), (0.5, 0.0), (1.0, 0.0), (0.0, 0.5), (1.0, 0.5), (0.0, 1.0), (0.5, 1.0), (1.0, 1.0)] {
                let c = egui::pos2(cr.min.x + cr.width() * fx, cr.min.y + cr.height() * fy);
                let h = egui::Rect::from_center_size(c, egui::vec2(8.0, 8.0));
                painter.rect_filled(h, 2.0, palette().accent);
                painter.rect_stroke(h, 2.0, egui::Stroke::new(1.0_f32, egui::Color32::BLACK), egui::StrokeKind::Outside);
            }
            let label = format!("{} × {} px", w.crop_w, w.crop_h);
            let below = cr.max.y + 20.0 < r.max.y;
            let pos = if below { egui::pos2(cr.min.x + 2.0, cr.max.y + 4.0) } else { egui::pos2(cr.min.x + 6.0, cr.max.y - 20.0) };
            let galley = painter.layout_no_wrap(label, egui::FontId::proportional(12.0), egui::Color32::WHITE);
            painter.rect_filled(egui::Rect::from_min_size(pos, galley.size()).expand(3.0), 3.0, egui::Color32::from_black_alpha(190));
            painter.galley(pos, galley, egui::Color32::WHITE);
        }
        let (pwu, phu) = (size[0] as u32, size[1] as u32);
        ui.horizontal(|ui| {
            ui.label("Cut-out");
            ui.add(DragValue::new(&mut w.crop_x).range(0..=pwu.saturating_sub(1)).prefix("x ").suffix(" px"));
            ui.add(DragValue::new(&mut w.crop_y).range(0..=phu.saturating_sub(1)).prefix("y ").suffix(" px"));
            ui.add(DragValue::new(&mut w.crop_w).range(0..=pwu - w.crop_x.min(pwu)).prefix("w ").suffix(" px"));
            ui.add(DragValue::new(&mut w.crop_h).range(0..=phu - w.crop_y.min(phu)).prefix("h ").suffix(" px"));
            if ui.button("Whole page").clicked() {
                w.crop_x = 0;
                w.crop_y = 0;
                w.crop_w = 0;
                w.crop_h = 0;
            }
        });
    }

    fn recording_ui(&mut self, ui: &mut egui::Ui, group: &str, st: Option<&Status>) {
        match group {
            "Capture" => source_ui(ui, Purpose::Recording, &mut self.cfg.recording.source, st),
            "Video" => video_ui(ui, "rec-v", &mut self.cfg.recording.video, st),
            "Audio" => audio_ui(ui, "rec-a", &mut self.cfg.recording.audio, &self.audio_sources),
            "Saving" => {
                form("rec").show(ui, |ui| self.path_row(ui, "Save recordings to", PathField::RecordingOut));
            }
            "Hotkeys" => {
                form("rec-keys").show(ui, |ui| self.hotkey_row(ui, "Start / stop", KeyField::Record));
            }
            _ => {
                let fs = &mut self.cfg.fireshare;
                upload_ui(ui, fs.enabled, &mut fs.upload_recordings, "Upload every finished recording to FireShare");
            }
        }
    }

    fn videos_tab(&mut self, ui: &mut egui::Ui, st: Option<&Status>) {
        let Some(st) = st else { return };
        let last = std::path::Path::new(&st.last_saved);
        match last.file_name().filter(|_| last.exists()) {
            Some(name) => {
                ui.label(hint("Last saved"));
                ui.add(egui::Label::new(name.to_string_lossy()).truncate());
                ui.horizontal(|ui| {
                    if ui.button("Play").clicked() {
                        super::open_path(last);
                    }
                    if st.fireshare_enabled {
                        if ui.add_enabled(st.has_last_clip, egui::Button::new("Upload")).on_hover_text("Upload the last clip to FireShare").clicked() {
                            send_async(Request::UploadLastClip);
                        }
                        if ui.add_enabled(!st.last_link.is_empty(), egui::Button::new("Copy link")).on_hover_text(&st.last_link).clicked() {
                            send_async(Request::CopyLastLink);
                        }
                    }
                });
            }
            None => {
                ui.label(hint("Nothing saved since the recorder started."));
            }
        }
        if st.fireshare_enabled && st.uploading {
            let (label, frac) = match st.upload_phase {
                0 => ("Preparing upload".to_string(), 0.0),
                2 => ("Finishing upload".to_string(), 1.0),
                _ => (format!("Uploading {:.1} of {:.1} MB", st.upload_sent as f64 / 1e6, st.upload_total as f64 / 1e6), st.upload_progress),
            };
            let queue = if st.upload_queue > 0 { format!(", {} more waiting", st.upload_queue) } else { String::new() };
            ui.add_space(6.0);
            ui.add(egui::ProgressBar::new(frac).desired_height(4.0).corner_radius(2));
            ui.label(hint(format!("{label}{queue}")));
        }
    }

    fn hotkey_row(&mut self, ui: &mut egui::Ui, label: &str, field: KeyField) {
        let v = match field {
            KeyField::Overlay => &mut self.cfg.hotkeys.toggle_overlay,
            KeyField::Save => &mut self.cfg.hotkeys.save_replay,
            KeyField::Replay => &mut self.cfg.hotkeys.toggle_replay,
            KeyField::Record => &mut self.cfg.hotkeys.toggle_recording,
        };
        ui.label(label);
        ui.horizontal(|ui| {
            ui.add(line_edit(v).desired_width(184.0));
            let waiting = self.capture_key == Some(field);
            if ui.button(if waiting { "Press keys…" } else { "Change" }).clicked() {
                self.capture_key = if waiting { None } else { Some(field) };
            }
            if ui.button("Clear").clicked() {
                v.clear();
            }
            if crate::hotkeys::parse_key(v).is_err() {
                ui.label(RichText::new("invalid").color(palette().negative));
            }
        });
        ui.end_row();
    }

    fn games_tab(&mut self, ui: &mut egui::Ui, st: Option<&Status>) {
        let gs = &mut self.cfg.games;
        form("games").show(ui, |ui| {
            ui.label("Folders");
            ui.checkbox(&mut gs.folder_per_game, "Save clips in a folder named after the game");
            ui.end_row();
            ui.label("Fullscreen");
            ui.checkbox(&mut gs.fullscreen_is_game, "Treat any fullscreen window as a game");
            ui.end_row();
            ui.label("Minimum game window");
            ui.horizontal(|ui| {
                ui.add(DragValue::new(&mut gs.min_width).range(0..=4000).suffix(" px"));
                ui.label("×");
                ui.add(DragValue::new(&mut gs.min_height).range(0..=4000).suffix(" px"));
            });
            ui.end_row();
        });
        ui.label(
            hint("Games are detected through Steam, Lutris, Heroic, Faugus, Bottles and umu/Proton. Their names come from the launcher's library."),
        );
        ui.add_space(8.0);
        ui.columns(2, |cols| {
            cols[0].label(RichText::new("Never treat as a game").strong());
            cols[0].label(hint("One exe name per line; *text matches a part of it."));
            let mut text = gs.launcher_blocklist.join("\n");
            if name_list(&mut cols[0], "blocklist", &mut text) {
                gs.launcher_blocklist = text.lines().map(|s| s.to_string()).collect();
            }
            if cols[0].horizontal(|ui| ui.button("Reset to defaults").clicked()).inner {
                gs.launcher_blocklist = crate::games::DEFAULT_LAUNCHER_BLOCKLIST.iter().map(|s| s.to_string()).collect();
            }
            cols[1].label(RichText::new("Always treat as a game").strong());
            cols[1].label(hint("One exe name per line."));
            let mut text = gs.extra_games.join("\n");
            if name_list(&mut cols[1], "extra-games", &mut text) {
                gs.extra_games = text.lines().map(|s| s.to_string()).collect();
            }
        });
        section(ui, "Open windows");
        if let Some(st) = st {
            Grid::new("wins").num_columns(3).striped(true).spacing([16.0, 6.0]).show(ui, |ui| {
                ui.label(RichText::new("Window").strong());
                ui.label(RichText::new("Size").strong());
                ui.label(RichText::new("Detected as").strong());
                ui.end_row();
                for w in &st.windows {
                    ui.scope(|ui| {
                        ui.set_max_width(260.0);
                        ui.add(egui::Label::new(&w.caption).truncate()).on_hover_text(&w.caption);
                    });
                    ui.label(format!("{}×{}", w.w, w.h));
                    match crate::games::detect(w, &self.cfg.games) {
                        Some(g) => ui.label(RichText::new(format!("{} ({})", g.name, g.source)).color(palette().accent)),
                        None => ui.label(hint("—")),
                    };
                    ui.end_row();
                }
            });
        }
    }

    fn status_tab(&mut self, ui: &mut egui::Ui, st: Option<&Status>) {
        let Some(st) = st else {
            ui.label(RichText::new("The daemon is not running.").color(palette().negative));
            return;
        };
        form("status").show(ui, |ui| {
            ui.label("Version");
            ui.label(format!("v{}", crate::updater::CURRENT));
            ui.end_row();
            ui.label("KWin screencast");
            if st.screencast_available {
                ui.label(RichText::new("Available").color(palette().accent));
            } else {
                ui.label(RichText::new("Not granted. Restart the app once.").color(palette().negative));
            }
            ui.end_row();
            ui.label("Replay captures");
            ui.add(egui::Label::new(&st.replay_target).truncate()).on_hover_text(&st.replay_target);
            ui.end_row();
            ui.label("Recording captures");
            ui.add(egui::Label::new(&st.recording_target).truncate()).on_hover_text(&st.recording_target);
            ui.end_row();
            ui.label("Video path");
            ui.label(if st.video_path.is_empty() { "Idle" } else { &st.video_path });
            ui.end_row();
            ui.label("Instant replay");
            ui.label(if st.replay_active { "On" } else { "Off" });
            ui.end_row();
            ui.label("Recording");
            ui.label(if st.recording_active { fmt_duration(st.recording_secs) } else { "Off".into() });
            ui.end_row();
            ui.label("Last message");
            ui.add(egui::Label::new(&st.last_message).truncate()).on_hover_text(&st.last_message);
            ui.end_row();
            ui.label("Last saved");
            ui.add(egui::Label::new(&st.last_saved).truncate()).on_hover_text(&st.last_saved);
            ui.end_row();
        });
        section(ui, "Working encoders on this system");
        form("enc").show(ui, |ui| {
            for codec in Codec::ALL {
                ui.label(codec.label());
                let list: Vec<&str> = st
                    .encoders
                    .iter()
                    .filter(|(c, _)| *c == codec)
                    .map(|(_, b)| match b {
                        Backend::Vaapi => "VA-API",
                        Backend::Nvenc => "NVENC",
                        Backend::Amf => "AMF",
                        Backend::Qsv => "QSV",
                        Backend::Vulkan => "Vulkan",
                        Backend::Cpu => "CPU",
                        Backend::Auto => "",
                    })
                    .collect();
                ui.label(if list.is_empty() { "—".to_string() } else { list.join(", ") });
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        ui.label(hint(format!("FFmpeg logs: {}", crate::session::log_dir().display())));
    }
}

/// Straight-alpha BGRA → egui image.
fn to_color_image(img: &crate::overlays::Image) -> egui::ColorImage {
    let mut rgba = img.bgra.clone();
    for p in rgba.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    egui::ColorImage::from_rgba_unmultiplied([img.w as usize, img.h as usize], &rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: Crop = Crop { x: 100.0, y: 100.0, w: 200.0, h: 100.0 };
    const PAGE: (f32, f32) = (1000.0, 500.0);

    fn drag(grab: CropGrab, start: (f32, f32), now: (f32, f32)) -> Option<Crop> {
        crop_drag(&CropDrag { grab, start, orig: Some(C) }, now, PAGE)
    }

    #[test]
    fn grab_depends_on_where_the_drag_starts() {
        assert_eq!(crop_grab(None, (10.0, 10.0), 8.0), CropGrab::New);
        assert_eq!(crop_grab(Some(C), (500.0, 400.0), 8.0), CropGrab::New);
        assert_eq!(crop_grab(Some(C), (200.0, 150.0), 8.0), CropGrab::Move);
        assert_eq!(crop_grab(Some(C), (102.0, 150.0), 8.0), CropGrab::Resize { left: true, right: false, top: false, bottom: false });
        // just outside the bottom right corner still grabs the corner
        assert_eq!(crop_grab(Some(C), (304.0, 203.0), 8.0), CropGrab::Resize { left: false, right: true, top: false, bottom: true });
    }

    #[test]
    fn tiny_cut_out_can_still_be_moved() {
        let small = Crop { x: 100.0, y: 100.0, w: 12.0, h: 12.0 };
        assert_eq!(crop_grab(Some(small), (106.0, 106.0), 8.0), CropGrab::Move);
    }

    #[test]
    fn move_keeps_the_size_and_stays_on_the_page() {
        assert_eq!(drag(CropGrab::Move, (200.0, 150.0), (230.0, 140.0)), Some(Crop { x: 130.0, y: 90.0, ..C }));
        assert_eq!(drag(CropGrab::Move, (200.0, 150.0), (5000.0, -900.0)), Some(Crop { x: 800.0, y: 0.0, ..C }));
    }

    #[test]
    fn resize_moves_only_the_grabbed_edges() {
        let right = CropGrab::Resize { left: false, right: true, top: false, bottom: false };
        assert_eq!(drag(right, (300.0, 150.0), (350.0, 480.0)), Some(Crop { w: 250.0, ..C }));
        // an edge cannot cross the opposite one
        assert_eq!(drag(right, (300.0, 150.0), (20.0, 150.0)), Some(Crop { w: CROP_MIN, ..C }));
        let top_left = CropGrab::Resize { left: true, right: false, top: true, bottom: false };
        assert_eq!(drag(top_left, (100.0, 100.0), (-50.0, 60.0)), Some(Crop { x: 0.0, y: 60.0, w: 300.0, h: 140.0 }));
    }

    #[test]
    fn new_rectangle_works_in_any_direction_and_ignores_clicks() {
        assert_eq!(drag(CropGrab::New, (600.0, 400.0), (500.0, 300.0)), Some(Crop { x: 500.0, y: 300.0, w: 100.0, h: 100.0 }));
        assert_eq!(drag(CropGrab::New, (600.0, 400.0), (602.0, 401.0)), Some(C));
    }
}
