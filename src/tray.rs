//! System tray icon (StatusNotifierItem) for Plasma.

use crate::daemon::Event;
use crate::ipc::Request;
use std::path::PathBuf;
use tokio::sync::mpsc::UnboundedSender;

/// No dashes in the names: Plasma shortens an unknown name at each dash, and themes like Papirus have
/// an icon "rust", the logo of the game.
const ICONS: [(&str, &str); 4] = [
    ("rustscreenrecorder_idle", include_str!("../assets/tray/rustscreenrecorder_idle.svg")),
    ("rustscreenrecorder_rewind", include_str!("../assets/tray/rustscreenrecorder_rewind.svg")),
    ("rustscreenrecorder_recording", include_str!("../assets/tray/rustscreenrecorder_recording.svg")),
    ("rustscreenrecorder_rewind_recording", include_str!("../assets/tray/rustscreenrecorder_rewind_recording.svg")),
];

pub fn icons_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("rust-screen-recorder/icons")
}

/// Plasma colours the icons to match the panel. Other trays show the colour in the file, so that is
/// the text colour of the system.
fn write_icons() -> std::io::Result<PathBuf> {
    let base = icons_dir();
    let dir = base.join("hicolor/scalable/status");
    std::fs::create_dir_all(&dir)?;
    let text = crate::gui::theme::Palette::of(&Default::default()).text;
    let text = format!("#{:02x}{:02x}{:02x}", text.r(), text.g(), text.b());
    for (name, svg) in ICONS {
        std::fs::write(dir.join(format!("{name}.svg")), svg.replace("#fcfcfc", &text))?;
    }
    Ok(base)
}

pub struct Tray {
    pub tx: UnboundedSender<Event>,
    pub replay: bool,
    pub recording: bool,
    pub target: String,
    /// None: the icons could not be written, use those of the icon theme.
    icons: Option<PathBuf>,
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
    fn icon_name(&self) -> String {
        match (self.icons.is_some(), self.replay, self.recording) {
            (true, false, false) => "rustscreenrecorder_idle",
            (true, true, false) => "rustscreenrecorder_rewind",
            (true, false, true) => "rustscreenrecorder_recording",
            (true, true, true) => "rustscreenrecorder_rewind_recording",
            (false, _, true) => "media-record",
            (false, true, false) => "media-playlist-repeat",
            (false, false, false) => "camera-video",
        }
        .into()
    }
    fn icon_theme_path(&self) -> String {
        self.icons.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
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

pub async fn spawn(tx: UnboundedSender<Event>) -> Option<ksni::Handle<Tray>> {
    use ksni::TrayMethods;
    // Not on this thread: reading the system colours can wait for the desktop portal.
    let icons = tokio::task::spawn_blocking(write_icons).await.ok()?.inspect_err(|e| log::warn!("tray icons: {e}")).ok();
    match (Tray { tx, replay: false, recording: false, target: String::new(), icons }).spawn().await {
        Ok(h) => Some(h),
        Err(e) => {
            log::warn!("tray icon unavailable: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray as _;

    #[test]
    fn every_state_has_its_own_icon() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut names = std::collections::HashSet::new();
        for (replay, recording) in [(false, false), (true, false), (false, true), (true, true)] {
            let t = Tray { tx: tx.clone(), replay, recording, target: String::new(), icons: Some(PathBuf::new()) };
            assert!(ICONS.iter().any(|(n, svg)| *n == t.icon_name() && svg.contains("#fcfcfc") && svg.matches("</svg>").count() == 1));
            assert!(!t.icon_name().contains('-'));
            names.insert(t.icon_name());
        }
        assert_eq!(names.len(), ICONS.len());
    }
}
