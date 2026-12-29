//! Full-screen, translucent in-game overlay (toggled with Alt+Z by default) with one window in it:
//! navigation on the left, the capture controls or a settings page on the right.

use super::settings::{SettingsEditor, Tab};
use super::theme::{self, bold, hint, palette};
use super::{fmt_duration, send_async, StatusPoller};
use crate::config::{expand_path, CaptureMode, Config};
use crate::ipc::{Request, Status};
use egui::{Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Ui, Vec2};
use std::path::Path;
use std::time::Duration;

pub fn run(tab: Option<&str>) -> anyhow::Result<()> {
    let tab = tab.and_then(super::settings::parse_tab).unwrap_or(Tab::Capture);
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
            Ok(Box::new(Overlay {
                poller: StatusPoller::start(cc.egui_ctx.clone(), Duration::from_millis(350)),
                show_windows: false,
                editor: SettingsEditor::new(tab),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

struct Overlay {
    poller: StatusPoller,
    show_windows: bool,
    editor: SettingsEditor,
}

const SIDEBAR_W: f32 = 190.0;

/// Navigation entry: text only, the current page is filled.
fn nav_item(ui: &mut Ui, selected: bool, text: &str) -> bool {
    let p = palette();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, text));
    if selected || resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(rect, theme::RADIUS, if selected { p.button_hover } else { p.button });
    }
    let color = if selected || resp.hovered() { p.text } else { p.dim };
    ui.painter().text(rect.left_center() + Vec2::new(12.0, 0.0), egui::Align2::LEFT_CENTER, text, egui::FontId::proportional(14.0), color);
    resp.clicked()
}

/// Button in a signal colour, for the one action that matters most in its place.
fn filled_button(ui: &mut Ui, text: &str, fill: Color32, color: Color32, enabled: bool) -> egui::Response {
    let b = if enabled { Button::new(RichText::new(text).color(color)).fill(fill) } else { Button::new(text) };
    ui.add_enabled(enabled, b)
}

/// One function of the recorder: name and state on the left, its actions on the right.
fn control_row(ui: &mut Ui, title: &str, state: RichText, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(bold(title, 16.0));
            ui.label(state);
        });
        ui.with_layout(Layout::right_to_left(Align::Center), actions);
    });
}

fn divider(ui: &mut Ui) {
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(10.0);
}

impl Overlay {
    fn sidebar(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 2.0;
        for (i, group) in Tab::NAV.iter().enumerate() {
            if i > 0 {
                ui.add_space(14.0);
            }
            for t in *group {
                if nav_item(ui, self.editor.tab() == *t, t.title()) {
                    self.editor.open(*t);
                }
            }
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if ui.add_sized([ui.available_width(), 30.0], Button::new("Close")).on_hover_text("Esc").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }

    fn capture_page(&mut self, ui: &mut Ui, st: &Status) {
        let p = palette();
        let cfg = self.editor.saved().clone();
        if !st.screencast_available {
            ui.label(RichText::new("KWin has not granted screen capture yet. Restart the app once after installing.").color(p.negative));
            divider(ui);
        }

        let state = if st.replay_active { format!("On, {} saves the last {} seconds", cfg.hotkeys.save_replay, st.replay_secs) } else { "Off".into() };
        control_row(ui, "Instant Replay", hint(state).size(14.0), |ui| {
            if filled_button(ui, "Save clip", p.accent, p.on_accent, st.replay_active).clicked() {
                send_async(Request::SaveReplay);
            }
            if ui.button(if st.replay_active { "Turn off" } else { "Turn on" }).clicked() {
                send_async(Request::ToggleReplay);
            }
        });
        divider(ui);

        let state = if st.recording_active {
            RichText::new(format!("Recording, {}", fmt_duration(st.recording_secs))).color(p.negative)
        } else {
            hint("Not recording").size(14.0)
        };
        control_row(ui, "Recording", state, |ui| {
            let clicked = if st.recording_active {
                filled_button(ui, "Stop recording", theme::RECORD, Color32::WHITE, true).clicked()
            } else {
                ui.button("Start recording").clicked()
            };
            if clicked {
                send_async(Request::ToggleRecording);
            }
            ui.label(hint(&cfg.hotkeys.toggle_recording));
        });
        divider(ui);

        self.source(ui, st);
        divider(ui);
        self.last_clip(ui, st, &cfg);
    }

    fn source(&mut self, ui: &mut Ui, st: &Status) {
        let mode = st.capture_mode.unwrap_or(CaptureMode::Auto);
        ui.label(bold("Source", 16.0));
        ui.horizontal(|ui| {
            for m in CaptureMode::ALL {
                if ui.selectable_label(mode == m, m.short()).on_hover_text(m.label()).clicked() {
                    if mode != m {
                        send_async(Request::SetCaptureMode(m));
                        self.editor.capture_mode_changed(m);
                    }
                    self.show_windows = m == CaptureMode::Window;
                }
            }
        });
        ui.label(hint(format!("Current: {}", st.target)).size(14.0));
        if !self.show_windows {
            return;
        }
        ui.add_space(4.0);
        Frame::new().fill(palette().field).corner_radius(CornerRadius::same(theme::RADIUS)).inner_margin(Margin::same(6)).show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(200.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if st.windows.is_empty() {
                    ui.label(hint("No windows are open."));
                }
                for w in &st.windows {
                    let sel = mode == CaptureMode::Window && w.id == st.selected_window;
                    if ui.add(Button::selectable(sel, format!("{}  ({}×{})", w.caption, w.w, w.h)).truncate()).on_hover_text(&w.class).clicked() {
                        send_async(Request::SelectWindow(w.id.clone()));
                        self.editor.capture_mode_changed(CaptureMode::Window);
                        self.show_windows = false;
                    }
                }
            });
        });
    }

    fn last_clip(&mut self, ui: &mut Ui, st: &Status, cfg: &Config) {
        ui.label(bold("Saved videos", 16.0));
        let last = Path::new(&st.last_saved);
        match last.file_name().filter(|_| last.exists()) {
            Some(name) => {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if st.fireshare_enabled {
                            if ui.add_enabled(!st.last_link.is_empty(), Button::new("Copy link")).on_hover_text(&st.last_link).clicked() {
                                send_async(Request::CopyLastLink);
                            }
                            if ui.add_enabled(st.has_last_clip, Button::new("Upload")).on_hover_text("Upload the last clip to FireShare").clicked() {
                                send_async(Request::UploadLastClip);
                            }
                        }
                        if ui.button("Play").clicked() {
                            super::open_path(last);
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(name.to_string_lossy()).truncate());
                        });
                    });
                });
            }
            None => {
                ui.label(hint("Nothing saved since the recorder started.").size(14.0));
            }
        }
        if st.fireshare_enabled && st.uploading {
            let (label, frac) = match st.upload_phase {
                0 => ("Preparing upload".to_string(), 0.0),
                2 => ("Finishing upload".to_string(), 1.0),
                _ => (
                    format!("Uploading {:.1} of {:.1} MB", st.upload_sent as f64 / 1e6, st.upload_total as f64 / 1e6),
                    st.upload_progress,
                ),
            };
            let queue = if st.upload_queue > 0 { format!(", {} more waiting", st.upload_queue) } else { String::new() };
            ui.add(egui::ProgressBar::new(frac).desired_height(4.0).corner_radius(2));
            ui.label(hint(format!("{label}{queue}")));
        }
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            if ui.button("Open clips folder").clicked() {
                super::open_folder(&expand_path(&cfg.replay.output_dir));
            }
            if ui.button("Open recordings folder").clicked() {
                super::open_folder(&expand_path(&cfg.recording.output_dir));
            }
        });
    }

    fn window(&mut self, ui: &mut Ui, st: &Status) {
        let p = palette();
        let side = Frame::new()
            .fill(p.sidebar)
            .corner_radius(CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 })
            .inner_margin(Margin::same(10));
        egui::SidePanel::left("nav").resizable(false).exact_width(SIDEBAR_W).frame(side).show_inside(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default().frame(Frame::new().inner_margin(Margin { left: 24, right: 24, top: 20, bottom: 14 })).show_inside(ui, |ui| {
            ui.label(bold(self.editor.tab().title(), 20.0));
            ui.add_space(12.0);
            if self.editor.tab() == Tab::Capture {
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.capture_page(ui, st));
            } else {
                self.editor.show(ui, Some(st));
            }
        });
    }
}

impl Overlay {
    fn draw(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !self.editor.is_capturing_key() {
            if self.editor.tab() == Tab::Capture {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                self.editor.open(Tab::Capture);
            }
        }
        let st = self.poller.get();
        egui::CentralPanel::default().frame(Frame::new().fill(Color32::from_black_alpha(140))).show(ctx, |ui| {
            let Some(st) = st else {
                ui.centered_and_justified(|ui| ui.label(RichText::new("Connecting to the recorder…").size(16.0).color(Color32::WHITE)));
                return;
            };
            let p = palette();
            let area = ui.max_rect();
            let size = Vec2::new((area.width() - 64.0).min(1040.0), (area.height() - 64.0).min(720.0));
            let rect = egui::Rect::from_center_size(area.center(), size);
            ui.painter().rect(rect, 6.0, p.window, Stroke::new(1.0_f32, p.line), egui::StrokeKind::Outside);
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| self.window(ui, &st));
        });
    }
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
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape};

    struct Ui {
        ctx: egui::Context,
        overlay: Overlay,
        texts: Vec<(String, Pos2)>,
        closed: bool,
        time: f64,
    }

    impl Ui {
        fn new(tab: Tab, status: Status) -> Ui {
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            let poller = StatusPoller { status: std::sync::Arc::new(parking_lot::Mutex::new(Some(status))) };
            let overlay = Overlay { poller, show_windows: false, editor: SettingsEditor::new(tab) };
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
            self.frame(vec![]);
        }

        fn escape(&mut self) {
            self.frame(vec![Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        }
    }

    #[test]
    fn unsaved_changes_survive_a_page_change_and_can_be_discarded() {
        let mut ui = Ui::new(Tab::General, Status::default());
        assert!(!ui.shows("Save"));
        ui.click("Show the cursor in captures");
        assert!(ui.shows("Save") && ui.shows("Discard"));
        ui.click("Games");
        assert!(ui.overlay.editor.tab() == Tab::Games && ui.shows("Save"));
        ui.click("Discard");
        assert!(!ui.shows("Save") && !ui.overlay.editor.is_dirty());
    }

    #[test]
    fn escape_returns_to_the_controls_before_it_closes() {
        let mut ui = Ui::new(Tab::Hotkeys, Status::default());
        ui.escape();
        assert!(ui.overlay.editor.tab() == Tab::Capture && !ui.closed);
        ui.escape();
        assert!(ui.closed);
    }

    #[test]
    fn capture_page_shows_what_the_recorder_does() {
        let mut ui = Ui::new(Tab::Capture, Status { screencast_available: true, ..Default::default() });
        assert!(ui.shows("Turn on") && ui.shows("Start recording") && ui.shows("Not recording"));
        *ui.overlay.poller.status.lock() = Some(Status { screencast_available: true, replay_active: true, recording_active: true, recording_secs: 65, ..Default::default() });
        ui.frame(vec![]);
        assert!(ui.shows("Turn off") && ui.shows("Stop recording") && ui.shows("Recording, 00:01:05"));
    }
}
