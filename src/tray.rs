//! System tray icon (StatusNotifierItem) for Plasma.

use crate::daemon::Event;
use crate::ipc::Request;
use crate::gui::theme::{self, Palette};
use eframe::egui::Color32;
use tokio::sync::mpsc::UnboundedSender;

const IDLE: &str = include_str!("../assets/tray/video-camera-bold.svg");
const REPLAY: &str = include_str!("../assets/tray/video-camera-fill.svg");
const RECORDING: &str = include_str!("../assets/tray/record-fill.svg");

fn render(svg: &str, color: Color32, opacity: f32, size: u32) -> Option<ksni::Icon> {
    let svg = svg.replace("currentColor", &format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b()));
    let tree = resvg::usvg::Tree::from_str(&svg, &Default::default()).ok()?;
    let mut pm = tiny_skia::Pixmap::new(size, size)?;
    let scale = size as f32 / tree.size().width();
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pm.as_mut());
    let argb = pm.pixels().iter().flat_map(|p| {
        let c = p.demultiply();
        [(c.alpha() as f32 * opacity).round() as u8, c.red(), c.green(), c.blue()]
    });
    Some(ksni::Icon { width: size as i32, height: size as i32, data: argb.collect() })
}

pub struct Tray {
    pub tx: UnboundedSender<Event>,
    pub replay: bool,
    pub recording: bool,
    pub target: String,
    pub text: Color32,
    pub negative: Color32,
}

impl Tray {
    fn send(&self, r: Request) {
        let _ = self.tx.send(Event::Req(r, None));
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "rust-screen-recorder".into()
    }
    fn title(&self) -> String {
        "Rust Screen Recorder".into()
    }
    // No icon name: trays look names up in different ways. Plasma with Papirus showed the logo of the
    // game Rust for "rust-screen-recorder-...", Quickshell did not find the file.
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // The shape has to tell the state: some trays paint all icons in one colour.
        let (svg, color, opacity) = if self.recording {
            (RECORDING, self.negative, 1.0)
        } else if self.replay {
            (REPLAY, self.text, 1.0)
        } else {
            (IDLE, self.text, 0.6)
        };
        [16, 22, 24, 32, 48, 64].into_iter().filter_map(|size| render(svg, color, opacity, size)).collect()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        let mut s = vec![];
        if self.recording {
            s.push("● Recording");
        }
        if self.replay {
            s.push("Instant Replay on");
        }
        if s.is_empty() {
            s.push("Idle");
        }
        ksni::ToolTip {
            title: "Rust Screen Recorder".into(),
            description: format!("{}\n{}", s.join(" · "), self.target),
            ..Default::default()
        }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Request::ToggleOverlay);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem {
                label: self.target.clone(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Show overlay".into(),
                icon_name: "view-fullscreen".into(),
                activate: Box::new(|t: &mut Self| t.send(Request::ToggleOverlay)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Save instant replay".into(),
                icon_name: "document-save".into(),
                enabled: self.replay,
                activate: Box::new(|t: &mut Self| t.send(Request::SaveReplay)),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Instant replay".into(),
                checked: self.replay,
                activate: Box::new(|t: &mut Self| t.send(Request::ToggleReplay)),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Recording".into(),
                checked: self.recording,
                activate: Box::new(|t: &mut Self| t.send(Request::ToggleRecording)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Global settings…".into(),
                icon_name: "configure".into(),
                activate: Box::new(|t: &mut Self| t.send(Request::OpenSettings(Some("general".into())))),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Self| t.send(Request::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Reading the system colours can wait for the desktop portal, so not on the async threads.
async fn colors() -> (Color32, Color32) {
    let p = tokio::task::spawn_blocking(|| Palette::of(&Default::default())).await;
    p.map(|p| (p.text, p.negative)).unwrap_or((Color32::WHITE, Color32::RED))
}

pub async fn spawn(tx: UnboundedSender<Event>) -> Option<ksni::Handle<Tray>> {
    use ksni::TrayMethods;
    let mut stamp = theme::stamp();
    let (text, negative) = colors().await;
    let handle = match (Tray { tx, replay: false, recording: false, target: String::new(), text, negative }).spawn().await {
        Ok(h) => h,
        Err(e) => {
            log::warn!("tray icon unavailable: {e}");
            return None;
        }
    };
    let tray = handle.clone();
    tokio::spawn(async move {
        while !tray.is_closed() {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let now = theme::stamp();
            if now != stamp {
                stamp = now;
                let (text, negative) = colors().await;
                tray.update(move |t| (t.text, t.negative) = (text, negative)).await;
            }
        }
    });
    Some(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray as _;

    #[test]
    fn every_state_has_its_own_picture() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut seen = std::collections::HashSet::new();
        for (replay, recording) in [(false, false), (true, false), (false, true), (true, true)] {
            let t = Tray { tx: tx.clone(), replay, recording, target: String::new(), text: Color32::WHITE, negative: Color32::RED };
            assert!(t.icon_name().is_empty());
            let icons = t.icon_pixmap();
            assert_eq!(icons.len(), 6);
            for i in &icons {
                assert_eq!(i.data.len() as i32, i.width * i.height * 4);
                assert!(i.data.chunks(4).any(|p| p[0] > 140) && i.data.chunks(4).any(|p| p[0] == 0));
            }
            seen.insert(icons[1].data.clone());
        }
        assert_eq!(seen.len(), 3);
    }
}
