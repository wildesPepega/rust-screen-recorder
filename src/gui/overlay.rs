//! Full-screen, translucent in-game overlay (toggled with Alt+Z by default): one large tile for each
//! of the two functions, a click opens its menu. Settings pages replace the tiles.

use super::settings::{SettingsEditor, Tab};
use super::theme::{self, bold, hint, palette};
use super::{fmt_duration, send_async, StatusPoller};
use crate::config::{expand_path, Purpose, ThemeSettings};
use crate::ipc::{Request, Status};
use egui::{Align2, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText, Shape, Stroke, StrokeKind, Ui, Vec2};
use std::time::Duration;

pub fn run(tab: Option<&str>) -> anyhow::Result<()> {
    let tab = tab.and_then(super::settings::parse_tab).unwrap_or(Tab::Home);
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(crate::kwin::OVERLAY_TITLE)
            .with_app_id("rust-screen-recorder-overlay")
            .with_decorations(false)
            .with_transparent(true)
            .with_fullscreen(true)
            .with_always_on_top(),
        ..Default::default()
    };
    eframe::run_native(
        crate::kwin::OVERLAY_TITLE,
        opts,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let editor = SettingsEditor::new(tab);
            Ok(Box::new(Overlay {
                poller: StatusPoller::start(cc.egui_ctx.clone(), Duration::from_millis(350)),
                menu: None,
                theme: editor.cfg.general.theme.clone(),
                editor,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

struct Overlay {
    poller: StatusPoller,
    /// Tile whose menu is open.
    menu: Option<Purpose>,
    editor: SettingsEditor,
    /// Theme on screen: changes show before they are saved.
    theme: ThemeSettings,
}

const HEADER_H: f32 = 72.0;
const ROW_H: f32 = 40.0;
const GAP: f32 = 12.0;
const ROUND: u8 = 10;

#[derive(Clone, Copy, PartialEq)]
enum Icon {
    Replay,
    Record,
    Gear,
    Start,
    Stop,
    Power,
    Save,
    Folder,
    Back,
    Close,
}

/// Draws into a square with the half side length `r`.
fn draw_icon(painter: &egui::Painter, icon: Icon, c: Pos2, r: f32, color: Color32, dot: Color32) {
    let at = |x: f32, y: f32| c + Vec2::new(x, y) * r;
    let line = Stroke::new((r * 0.17).max(2.0), color);
    // Degrees, clockwise from the right.
    let on_circle = |deg: f32, radius: f32| at(radius * deg.to_radians().cos(), radius * deg.to_radians().sin());
    let path = |points: Vec<Pos2>| {
        for end in [points[0], points[points.len() - 1]] {
            painter.circle_filled(end, line.width / 2.0, color);
        }
        painter.add(Shape::line(points, line));
    };
    let arc = |from: f32, to: f32, radius: f32| path((0..=48).map(|i| on_circle(from + (to - from) * i as f32 / 48.0, radius)).collect());
    let polygon = |points: Vec<Pos2>| {
        painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
    };
    match icon {
        Icon::Replay => {
            for start in [-82.0, 38.0, 158.0] {
                let tip = start + 104.0;
                arc(start, tip - 20.0, 0.9);
                polygon(vec![on_circle(tip - 22.0, 1.13), on_circle(tip, 0.9), on_circle(tip - 22.0, 0.67)]);
            }
            painter.circle_filled(c, r * 0.42, dot);
        }
        Icon::Record => {
            arc(90.0, 330.0, 0.9);
            painter.circle_filled(c, r * 0.42, dot);
        }
        Icon::Gear => {
            painter.circle_stroke(c, r * 0.55, Stroke::new(r * 0.32, color));
            for i in 0..8 {
                let a = i as f32 * 45.0;
                polygon(vec![on_circle(a - 17.0, 0.66), on_circle(a - 11.0, 1.0), on_circle(a + 11.0, 1.0), on_circle(a + 17.0, 0.66)]);
            }
        }
        Icon::Start => polygon(vec![at(-0.6, -0.85), at(0.85, 0.0), at(-0.6, 0.85)]),
        Icon::Stop => {
            painter.rect_filled(Rect::from_center_size(c, Vec2::splat(r * 1.4)), 2.0, color);
        }
        Icon::Power => {
            arc(-50.0, 230.0, 0.8);
            path(vec![at(0.0, -1.0), at(0.0, -0.1)]);
        }
        Icon::Save => {
            path(vec![at(0.0, -0.9), at(0.0, 0.25)]);
            path(vec![at(-0.45, -0.2), at(0.0, 0.25), at(0.45, -0.2)]);
            path(vec![at(-0.85, 0.35), at(-0.85, 0.85), at(0.85, 0.85), at(0.85, 0.35)]);
        }
        Icon::Folder => path(vec![at(-0.9, 0.7), at(-0.9, -0.7), at(-0.25, -0.7), at(0.0, -0.4), at(0.9, -0.4), at(0.9, 0.7), at(-0.9, 0.7)]),
        Icon::Back => {
            path(vec![at(-0.1, -0.7), at(-0.8, 0.0), at(-0.1, 0.7)]);
            path(vec![at(-0.8, 0.0), at(0.85, 0.0)]);
        }
        Icon::Close => {
            path(vec![at(-0.7, -0.7), at(0.7, 0.7)]);
            path(vec![at(0.7, -0.7), at(-0.7, 0.7)]);
        }
    }
}

/// One line of text centred on `center`, shortened to `width`.
fn centered(ui: &Ui, text: RichText, center: Pos2, width: f32, color: Color32) {
    let galley = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Truncate), width, egui::TextStyle::Body);
    ui.painter().galley(center - galley.size() / 2.0, galley, color);
}

fn clickable(ui: &Ui, rect: Rect, name: &str) -> egui::Response {
    let resp = ui.interact(rect, ui.id().with(name), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    resp
}

fn icon_button(ui: &Ui, rect: Rect, icon: Icon, name: &str, fill: Color32) -> bool {
    let p = palette();
    let resp = clickable(ui, rect, name).on_hover_text(name);
    let hot = resp.hovered() || resp.has_focus();
    ui.painter().rect_filled(rect, CornerRadius::same(ROUND), if hot { p.button_hover } else { fill });
    draw_icon(ui.painter(), icon, rect.center(), rect.width() * 0.2, p.text, p.text);
    resp.clicked()
}

struct Row {
    icon: Icon,
    text: &'static str,
    key: String,
    action: Action,
}

#[derive(Clone)]
enum Action {
    Send(Request),
    OpenFolder(String),
    Settings(Tab),
}

impl Overlay {
    fn rows(&self, of: Purpose, st: &Status) -> Vec<Row> {
        let cfg = self.editor.saved();
        let keys = &cfg.hotkeys;
        let row = |icon, text, key: &str, action| Row { icon, text, key: key.into(), action };
        match of {
            Purpose::Replay => {
                let mut rows = vec![];
                if st.replay_active {
                    rows.push(row(Icon::Save, "Save clip", &keys.save_replay, Action::Send(Request::SaveReplay)));
                }
                let toggle = if st.replay_active { "Turn off" } else { "Turn on" };
                rows.push(row(Icon::Power, toggle, &keys.toggle_replay, Action::Send(Request::ToggleReplay)));
                rows.push(row(Icon::Folder, "Open folder", "", Action::OpenFolder(cfg.replay.output_dir.clone())));
                rows.push(row(Icon::Gear, "Settings", "", Action::Settings(Tab::Replay)));
                rows
            }
            Purpose::Recording => {
                let (icon, text) = if st.recording_active { (Icon::Stop, "Stop and save") } else { (Icon::Start, "Start") };
                vec![
                    row(icon, text, &keys.toggle_recording, Action::Send(Request::ToggleRecording)),
                    row(Icon::Folder, "Open folder", "", Action::OpenFolder(cfg.recording.output_dir.clone())),
                    row(Icon::Gear, "Settings", "", Action::Settings(Tab::Recording)),
                ]
            }
        }
    }

    fn header(&mut self, ui: &mut Ui, area: Rect) {
        let p = palette();
        let bar = Rect::from_min_size(area.min, Vec2::new(area.width(), HEADER_H));
        ui.painter().rect_filled(bar, CornerRadius::ZERO, p.window.gamma_multiply(0.94));
        centered(ui, bold("Rust Screen Recorder", 24.0), bar.center(), bar.width() - 160.0, p.text);
        let close = Rect::from_center_size(Pos2::new(bar.right() - HEADER_H / 2.0, bar.center().y), Vec2::splat(40.0));
        if icon_button(ui, close, Icon::Close, "Close", Color32::TRANSPARENT) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn tile(&mut self, ui: &mut Ui, rect: Rect, of: Purpose, st: &Status) {
        let p = palette();
        let (title, icon, state, active, target) = match of {
            Purpose::Replay => {
                let state = if st.replay_active { format!("On, last {} s", st.replay_secs) } else { "Off".into() };
                ("Instant Replay", Icon::Replay, state, st.replay_active.then_some(p.accent), &st.replay_target)
            }
            Purpose::Recording => {
                let state = if st.recording_active { fmt_duration(st.recording_secs) } else { "Not recording".into() };
                ("Record", Icon::Record, state, st.recording_active.then_some(p.negative), &st.recording_target)
            }
        };
        let open = self.menu == Some(of);
        let resp = clickable(ui, rect, title);
        let hot = resp.hovered() || resp.has_focus();
        let fill = if open || hot { p.window } else { p.window.gamma_multiply(0.9) };
        let border = if open { Stroke::new(2.0_f32, p.accent) } else { Stroke::new(1.0_f32, if hot { p.dim } else { p.line }) };
        ui.painter().rect(rect, CornerRadius::same(ROUND), fill, border, StrokeKind::Inside);
        let (x, h, w) = (rect.center().x, rect.height(), rect.width() - 32.0);
        centered(ui, bold(title, 16.0), Pos2::new(x, rect.top() + h * 0.13), w, p.text);
        draw_icon(ui.painter(), icon, Pos2::new(x, rect.top() + h * 0.47), h * 0.22, p.text, active.unwrap_or(p.text));
        centered(ui, RichText::new(state).size(14.0), Pos2::new(x, rect.top() + h * 0.80), w, active.unwrap_or(p.text));
        centered(ui, hint(target), Pos2::new(x, rect.top() + h * 0.89), w, p.dim);
        if resp.clicked() {
            self.menu = if open { None } else { Some(of) };
        }
    }

    fn menu(&mut self, ui: &mut Ui, tile: Rect, of: Purpose, st: &Status) {
        let p = palette();
        let rows = self.rows(of, st);
        let rect = Rect::from_min_size(tile.left_bottom() + Vec2::new(0.0, GAP), Vec2::new(tile.width(), ROW_H * rows.len() as f32));
        ui.painter().rect(rect, CornerRadius::same(ROUND), p.window, Stroke::new(1.0_f32, p.line), StrokeKind::Outside);
        for (i, row) in rows.iter().enumerate() {
            let r = Rect::from_min_size(rect.min + Vec2::new(0.0, ROW_H * i as f32), Vec2::new(rect.width(), ROW_H));
            let resp = clickable(ui, r, row.text);
            if resp.hovered() || resp.has_focus() {
                ui.painter().rect(r.shrink(3.0), CornerRadius::same(ROUND - 3), p.button, Stroke::new(2.0_f32, p.accent), StrokeKind::Inside);
            }
            draw_icon(ui.painter(), row.icon, r.left_center() + Vec2::new(22.0, 0.0), 7.5, p.text, p.text);
            let font = FontId::new(14.0, egui::FontFamily::Name("bold".into()));
            ui.painter().text(r.left_center() + Vec2::new(40.0, 0.0), Align2::LEFT_CENTER, row.text, font, p.text);
            ui.painter().text(r.right_center() - Vec2::new(12.0, 0.0), Align2::RIGHT_CENTER, &row.key, FontId::proportional(12.5), p.dim);
            if resp.clicked() {
                match row.action.clone() {
                    Action::Send(r) => send_async(r),
                    Action::OpenFolder(dir) => super::open_folder(&expand_path(&dir)),
                    Action::Settings(tab) => self.editor.open(tab),
                }
            }
        }
    }

    fn home(&mut self, ui: &mut Ui, area: Rect, st: &Status) {
        // A click beside the menu closes it. First, so that the tiles lie above it.
        if ui.interact(area, ui.id().with("background"), egui::Sense::click()).clicked() {
            self.menu = None;
        }
        let side = (area.height() * 0.2).clamp(190.0, 260.0).min((area.width() - 160.0) / 2.0).round();
        let left = Rect::from_min_size(Pos2::new((area.center().x - side - GAP / 2.0).round(), (area.top() + area.height() * 0.28).round()), Vec2::splat(side));
        let right = left.translate(Vec2::new(side + GAP, 0.0));
        let gear = Rect::from_min_size(right.right_bottom() + Vec2::new(GAP, -48.0), Vec2::splat(48.0));
        self.tile(ui, left, Purpose::Replay, st);
        self.tile(ui, right, Purpose::Recording, st);
        if icon_button(ui, gear, Icon::Gear, "Settings for everything else", palette().window.gamma_multiply(0.9)) {
            self.editor.open(Tab::General);
        }
        match self.menu {
            Some(Purpose::Replay) => self.menu(ui, left, Purpose::Replay, st),
            Some(Purpose::Recording) => self.menu(ui, right, Purpose::Recording, st),
            None => {}
        }
        if self.editor.has_notice() {
            let size = Vec2::new(2.0 * side + GAP, 46.0);
            let rect = Rect::from_center_size(Pos2::new(area.center().x, area.bottom() - 60.0), size);
            card(ui, rect, |ui| self.editor.save_bar(ui));
        }
    }

    fn settings(&mut self, ui: &mut Ui, area: Rect, st: &Status) {
        let width = (area.width() - 64.0).min(680.0);
        let top = area.top() + HEADER_H + 28.0;
        let rect = Rect::from_min_max(Pos2::new((area.center().x - width / 2.0).round(), top), Pos2::new((area.center().x + width / 2.0).round(), (area.bottom() - 28.0).min(top + 600.0)));
        card(ui, rect, |ui| {
            let title = match self.editor.tab() {
                t if Tab::SETTINGS.contains(&t) => "Settings".to_string(),
                t => format!("{} settings", t.title()),
            };
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(34.0), egui::Sense::hover());
                if icon_button(ui, r, Icon::Back, "Back", palette().button) {
                    self.editor.open(Tab::Home);
                }
                ui.add_space(4.0);
                ui.label(bold(title, 20.0));
            });
            ui.add_space(8.0);
            let reserved = if self.editor.has_notice() { 46.0 } else { 0.0 };
            let height = ui.max_rect().bottom() - ui.cursor().top() - reserved;
            if self.editor.tab() != Tab::Home {
                self.editor.show(ui, Some(st), height.max(80.0));
            }
            if self.editor.has_notice() {
                ui.add_space(8.0);
                self.editor.save_bar(ui);
            }
        });
    }

    fn draw(&mut self, ctx: &egui::Context) {
        if self.theme != self.editor.cfg.general.theme {
            self.theme = self.editor.cfg.general.theme.clone();
            theme::set(ctx, &self.theme);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !self.editor.is_capturing_key() {
            if self.editor.tab() == Tab::Home {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                self.editor.open(Tab::Home);
            }
        }
        let st = self.poller.get();
        egui::CentralPanel::default().frame(Frame::new().fill(Color32::from_black_alpha(130))).show(ctx, |ui| {
            let Some(st) = st else {
                ui.centered_and_justified(|ui| ui.label(RichText::new("Connecting to the recorder…").size(16.0).color(Color32::WHITE)));
                return;
            };
            let area = ui.max_rect();
            if self.editor.tab() == Tab::Home {
                self.home(ui, area, &st);
            } else {
                self.settings(ui, area, &st);
            }
            self.header(ui, area);
            if !st.screencast_available && self.editor.tab() == Tab::Home {
                let rect = Rect::from_center_size(Pos2::new(area.center().x, area.top() + HEADER_H + 44.0), Vec2::new(620.0_f32.min(area.width() - 32.0), 44.0));
                card(ui, rect, |ui| {
                    ui.label(RichText::new("KWin has not granted screen capture yet. Restart the app once after installing.").color(palette().negative));
                });
            }
        });
    }
}

/// Panel at the top of `rect`, as high as its content.
fn card(ui: &mut Ui, rect: Rect, content: impl FnOnce(&mut Ui)) {
    let p = palette();
    let pad = if rect.height() > 100.0 { 20.0 } else { 10.0 };
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        Frame::new().fill(p.window).stroke(Stroke::new(1.0_f32, p.line)).corner_radius(ROUND).inner_margin(Margin::same(pad as i8)).show(ui, |ui| {
            ui.set_width(rect.width() - 2.0 * pad - 2.0);
            content(ui);
        });
    });
}

impl eframe::App for Overlay {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    struct Ui {
        ctx: egui::Context,
        overlay: Overlay,
        texts: Vec<(String, Pos2)>,
        closed: bool,
        time: f64,
    }

    fn ready() -> Status {
        Status { screencast_available: true, ..Default::default() }
    }

    impl Ui {
        fn new(tab: Tab, status: Status) -> Ui {
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            let poller = StatusPoller { status: std::sync::Arc::new(parking_lot::Mutex::new(Some(status))) };
            let editor = SettingsEditor::new(tab);
            let overlay = Overlay { poller, menu: None, theme: editor.cfg.general.theme.clone(), editor };
            let mut ui = Ui { ctx, overlay, texts: vec![], closed: false, time: 0.0 };
            ui.frame(vec![]);
            ui.frame(vec![]);
            ui
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.1;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))), time: Some(self.time), events, ..Default::default() };
            let overlay = &mut self.overlay;
            let out = self.ctx.run(input, |ctx| overlay.draw(ctx));
            self.closed |= out.viewport_output.values().any(|v| v.commands.contains(&egui::ViewportCommand::Close));
            self.texts.clear();
            for s in out.shapes {
                if let Shape::Text(t) = s.shape {
                    self.texts.push((t.galley.text().to_string(), t.pos + t.galley.size() / 2.0));
                }
            }
        }

        fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|(t, _)| t == text)
        }

        fn click(&mut self, text: &str) {
            let pos = self.texts.iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("'{text}' is not shown")).1;
            let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            // Until scrolling to an opened group is finished.
            for _ in 0..6 {
                self.frame(vec![]);
            }
        }

        fn escape(&mut self) {
            self.frame(vec![Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        }
    }

    #[test]
    fn unsaved_changes_survive_a_page_change_and_can_be_discarded() {
        let mut ui = Ui::new(Tab::General, ready());
        assert!(!ui.shows("Save"));
        ui.click("Start in the background when I log in");
        assert!(ui.shows("Save") && ui.shows("Discard"));
        ui.click("General");
        ui.click("Games");
        assert!(ui.shows("Fullscreen") && ui.shows("Save"));
        ui.escape();
        assert!(ui.overlay.editor.tab() == Tab::Home && ui.shows("Save"));
        ui.click("Discard");
        assert!(!ui.shows("Save") && !ui.overlay.editor.is_dirty());
    }

    #[test]
    fn escape_returns_to_the_controls_before_it_closes() {
        let mut ui = Ui::new(Tab::Games, ready());
        ui.escape();
        assert!(ui.overlay.editor.tab() == Tab::Home && !ui.closed);
        ui.escape();
        assert!(ui.closed);
    }

    #[test]
    fn a_tile_opens_its_menu_and_the_menu_its_settings() {
        for (tile, page, setting) in [("Instant Replay", Tab::Replay, "Replay length"), ("Record", Tab::Recording, "Monitor")] {
            let mut ui = Ui::new(Tab::Home, ready());
            assert!(!ui.shows("Settings"));
            ui.click(tile);
            assert!(ui.shows("Settings") && ui.shows("Open folder"));
            ui.click(tile);
            assert!(!ui.shows("Settings"));
            ui.click(tile);
            ui.click("Settings");
            assert!(ui.overlay.editor.tab() == page && ui.shows(setting) && ui.shows("Capture"));
        }
    }

    #[test]
    fn each_settings_page_shows_only_its_own() {
        let replay = ["Replay length", "Save clips to", "Save clip", "Turn on / off", "Upload every saved clip to FireShare"];
        let record = ["Save recordings to", "Start / stop", "Upload every finished recording to FireShare"];
        let global = ["Overlay hotkey", "Updates"];
        for (tab, own) in [(Tab::Replay, &replay[..]), (Tab::Recording, &record), (Tab::General, &global)] {
            let mut ui = Ui::new(tab, ready());
            let mut shown = vec![];
            for group in ui.overlay.editor.groups() {
                ui.overlay.editor.unfold_only(group);
                ui.frame(vec![]);
                ui.frame(vec![]);
                shown.extend(ui.texts.iter().map(|(t, _)| t.clone()));
            }
            for text in replay.iter().chain(&record).chain(&global) {
                assert_eq!(shown.iter().any(|t| t == text), own.contains(text), "{text} on the page {tab:?}");
            }
        }
    }

    #[test]
    fn the_source_is_set_separately_for_replay_and_recording() {
        let mut ui = Ui::new(Tab::Recording, ready());
        let replay = ui.overlay.editor.cfg.replay.source.clone();
        ui.click("Region");
        assert!(ui.overlay.editor.cfg.recording.source.capture_mode == crate::config::CaptureMode::Region);
        assert!(ui.overlay.editor.cfg.replay.source == replay && ui.shows("Save"));
    }

    #[test]
    fn groups_fold_out_and_in() {
        let mut ui = Ui::new(Tab::Replay, ready());
        assert!(ui.shows("Replay length") && !ui.shows("Turn on / off"));
        ui.click("Hotkeys");
        assert!(ui.shows("Replay length") && ui.shows("Turn on / off"));
        ui.click("Capture");
        assert!(!ui.shows("Replay length") && ui.shows("Turn on / off"));
    }

    #[test]
    fn a_group_that_does_not_fit_scrolls_into_view() {
        let mut ui = Ui::new(Tab::Replay, ready());
        ui.overlay.editor.cfg.replay.video.preset = crate::config::Preset::Custom;
        let y = |ui: &Ui| ui.texts.iter().find(|(t, _)| t == "Video").unwrap().1.y;
        let before = y(&ui);
        ui.click("Video");
        assert!(y(&ui) < before - 50.0 && ui.shows("Container"));
    }

    #[test]
    fn tiles_and_menus_show_what_the_recorder_does() {
        let mut ui = Ui::new(Tab::Home, ready());
        ui.click("Instant Replay");
        assert!(ui.shows("Off") && ui.shows("Not recording") && ui.shows("Turn on") && !ui.shows("Save clip"));
        *ui.overlay.poller.status.lock() = Some(Status { replay_active: true, replay_secs: 60, recording_active: true, recording_secs: 65, ..ready() });
        ui.frame(vec![]);
        assert!(ui.shows("On, last 60 s") && ui.shows("00:01:05") && ui.shows("Save clip") && ui.shows("Turn off"));
        ui.click("Record");
        assert!(ui.shows("Stop and save") && !ui.shows("Save clip"));
    }
}
