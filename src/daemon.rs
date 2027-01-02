//! The background daemon: owns the capture, the encoders, hotkeys, tray and IPC.

use crate::capture::{Capture, FrameSlot, Source};
use crate::config::{CaptureMode, CaptureSource, Config, Purpose, ReplayStorage};
use crate::games::{self, GameInfo};
use crate::hotkeys::{self, HotkeyAction};
use crate::ipc::{Request, Response, Status};
use crate::kwin::{self, KwinSink, WindowInfo, WindowUpdate};
use crate::session::{self, EncoderSession, Output, ReplaySession};
use crate::toast::ToastKind;
use crate::wayland::{StreamSource, Wayland};
use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

pub enum Event {
    Req(Request, Option<oneshot::Sender<Response>>),
    Hotkey(HotkeyAction),
    Windows(WindowUpdate),
    SaveDone(Result<(PathBuf, f64, String), String>),
    /// (result, file name)
    UploadDone(Result<crate::fireshare::Uploaded, String>, String),
}

struct ActiveCapture {
    source: StreamSource,
    stream_id: u64,
    cap: Capture,
}

struct Recording {
    enc: EncoderSession,
    path: PathBuf,
    game: Option<String>,
    /// The settings it was started with; changing them does not affect a running recording.
    settings: CaptureSource,
    source: StreamSource,
    handle: Arc<Source>,
}

struct Replay {
    session: ReplaySession,
    source: StreamSource,
    handle: Arc<Source>,
    /// Game name for clip folders (None = desktop/window).
    game: Option<String>,
}

struct Daemon {
    cfg: Config,
    wl: Wayland,
    dbus: zbus::Connection,
    tx: mpsc::UnboundedSender<Event>,
    encoders: Vec<(crate::config::Codec, crate::config::Backend)>,
    captures: Vec<ActiveCapture>,
    replay: Option<Replay>,
    recording: Option<Recording>,
    windows: Vec<WindowInfo>,
    active_window: String,
    replay_window: String,
    recording_window: String,
    game: Option<(String, GameInfo)>,
    /// (window id, caption) → detection result cache
    detect_cache: HashMap<(String, String), Option<GameInfo>>,
    overlay: Option<Child>,
    last_message: String,
    last_saved: String,
    saving: bool,
    tray: Option<ksni::Handle<crate::tray::Tray>>,
    toaster: Option<crate::toast::Toaster>,
    /// Last saved clip (path, game) – for FireShare uploads.
    last_clip: Option<(PathBuf, Option<String>)>,
    uploading: bool,
    last_link: String,
    upload_queue: std::collections::VecDeque<(PathBuf, Option<String>)>,
    upload: Option<UploadJob>,
    /// Video overlays shared with all encoders.
    overlays: Arc<crate::overlays::OverlayHub>,
}

struct UploadJob {
    name: String,
    progress: Arc<crate::fireshare::Progress>,
}

pub fn run() -> Result<()> {
    let update_note = startup_update();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async_main(update_note))
}

/// Auto-update before anything is captured. Returns a message for the user (toast).
fn startup_update() -> Option<(ToastKind, String, String)> {
    use crate::updater::{self, Outcome};
    if let Ok(from) = std::env::var(updater::ENV_UPDATED_FROM) {
        // We are the freshly installed version (re-executed after the update).
        unsafe { std::env::remove_var(updater::ENV_UPDATED_FROM) };
        return Some((ToastKind::Success, format!("Updated to v{}", updater::CURRENT), format!("Rust Screen Recorder was updated from v{from}")));
    }
    if !Config::load().general.auto_update || std::env::var_os("RSR_NO_UPDATE").is_some() {
        return None;
    }
    let exe = crate::self_exe();
    match updater::check_and_install(&exe) {
        Ok(Outcome::UpToDate) => {
            log::info!("up to date (v{})", updater::CURRENT);
            None
        }
        Ok(Outcome::Available(tag, why)) => {
            log::info!("update {tag} available but not installed: {why}");
            Some((ToastKind::Info, format!("Update {tag} available"), format!("Not installed automatically: {why}")))
        }
        Ok(Outcome::Installed(tag)) => {
            log::info!("installed {tag} – restarting");
            use std::os::unix::process::CommandExt;
            let err = std::process::Command::new(&exe)
                .args(std::env::args_os().skip(1))
                .env(updater::ENV_UPDATED_FROM, updater::CURRENT)
                .exec();
            log::error!("could not restart into the new version: {err}");
            Some((ToastKind::Info, format!("Updated to {tag}"), "Restart Rust Screen Recorder to use the new version".into()))
        }
        Err(e) => {
            log::warn!("update check failed: {e:#}");
            None
        }
    }
}

async fn async_main(update_note: Option<(ToastKind, String, String)>) -> Result<()> {
    if !crate::encoders::ffmpeg_available() {
        return Err(anyhow!("ffmpeg was not found in PATH – please install ffmpeg"));
    }
    let changed = crate::install::ensure_desktop_entry().unwrap_or(false);
    if changed {
        // Give KWin's service cache a moment to see the new entry.
        tokio::time::sleep(Duration::from_millis(800)).await;
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<Event>();

    // D-Bus: single instance + KWin script sink.
    let (win_tx, mut win_rx) = mpsc::unbounded_channel::<WindowUpdate>();
    let dbus = zbus::connection::Builder::session()?
        .name(kwin::bus_name())?
        .serve_at("/KWin", KwinSink { tx: win_tx })?
        .build()
        .await
        .map_err(|e| anyhow!("cannot own D-Bus name (is the daemon already running?): {e}"))?;
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Some(u) = win_rx.recv().await {
                let _ = tx.send(Event::Windows(u));
            }
        });
    }

    let wl = tokio::task::spawn_blocking(Wayland::start).await??;
    let encoders = tokio::task::spawn_blocking(crate::encoders::detect_available).await?;

    let cfg = Config::load();

    if let Err(e) = kwin::load_script(&dbus).await {
        log::error!("could not load KWin window script: {e:#}");
    }

    // Hotkeys
    let (hk_tx, mut hk_rx) = mpsc::unbounded_channel::<HotkeyAction>();
    if kwin::instance().is_some() {
        log::info!("test instance {:?}: no global hotkeys, no tray", kwin::instance());
    } else if let Err(e) = hotkeys::register(&dbus, &cfg.hotkeys).await {
        log::error!("could not register global shortcuts: {e:#}");
    }
    {
        let conn = dbus.clone();
        let listen = kwin::instance().is_none();
        tokio::spawn(async move {
            if !listen {
                return;
            }
            if let Err(e) = hotkeys::listen(conn, hk_tx).await {
                log::error!("hotkey listener: {e:#}");
            }
        });
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Some(a) = hk_rx.recv().await {
                let _ = tx.send(Event::Hotkey(a));
            }
        });
    }

    // IPC server
    {
        let path = crate::ipc::socket_path();
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path)?;
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let resp = match serde_json::from_str::<Request>(&line) {
                            Ok(req) => {
                                let (otx, orx) = oneshot::channel();
                                let _ = tx.send(Event::Req(req, Some(otx)));
                                orx.await.unwrap_or(Response::Err("daemon busy".into()))
                            }
                            Err(e) => Response::Err(format!("bad request: {e}")),
                        };
                        let mut s = serde_json::to_string(&resp).unwrap_or_default();
                        s.push('\n');
                        if w.write_all(s.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
    }

    // Tray
    let tray = if kwin::instance().is_some() { None } else { crate::tray::spawn(tx.clone()).await };

    // Signals
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = term.recv() => {},
            }
            let _ = tx.send(Event::Req(Request::Quit, None));
        });
    }

    let mut d = Daemon {
        cfg,
        wl,
        dbus: dbus.clone(),
        tx: tx.clone(),
        encoders,
        captures: vec![],
        replay: None,
        recording: None,
        windows: vec![],
        active_window: String::new(),
        replay_window: String::new(),
        recording_window: String::new(),
        game: None,
        detect_cache: HashMap::new(),
        overlay: None,
        last_message: String::new(),
        last_saved: String::new(),
        saving: false,
        tray,
        last_clip: None,
        uploading: false,
        last_link: String::new(),
        upload_queue: Default::default(),
        upload: None,
        overlays: crate::overlays::OverlayHub::new(),
        toaster: match crate::toast::Toaster::start() {
            Ok(t) => Some(t),
            Err(e) => {
                log::warn!("in-game notifications unavailable: {e:#}");
                None
            }
        },
    };

    if !d.wl.available {
        d.notify(
            ToastKind::Error,
            "Screen capture not permitted yet",
            "KWin has not granted the screencast interface. The launcher entry was just installed – please restart Rust Screen Recorder.",
        )
        .await;
    }

    if let Some((kind, title, body)) = &update_note {
        d.notify(*kind, title, body).await;
    } else {
    d.notify(
        ToastKind::Info,
        "Rust Screen Recorder is running",
        &format!("{} opens the overlay with all settings", d.cfg.hotkeys.toggle_overlay),
    )
    .await;
    }

    // Desktop/Region mode: start replay right away.
    if d.cfg.replay.auto_start && matches!(d.cfg.replay.source.capture_mode, CaptureMode::Desktop | CaptureMode::Region | CaptureMode::Auto) {
        if d.blocking(|d| d.start_replay()).await.is_some() {
            let s = format!("Press {} to save the last {} seconds", d.cfg.hotkeys.save_replay, d.cfg.replay.duration_secs);
            d.notify(ToastKind::Success, "Instant Replay on", &s).await;
        }
    }

    let mut tick = tokio::time::interval(Duration::from_millis(1000));
    loop {
        tokio::select! {
            ev = rx.recv() => {
                let Some(ev) = ev else { break };
                if !d.handle(ev).await {
                    break;
                }
            }
            _ = tick.tick() => d.tick().await,
        }
    }

    d.shutdown();
    let _ = kwin::unload_script(&dbus).await;
    let _ = std::fs::remove_file(crate::ipc::socket_path());
    Ok(())
}

impl Daemon {
    /// Run a blocking operation (spawning encoders etc.) without stalling the tokio runtime.
    async fn blocking<R>(&mut self, f: impl FnOnce(&mut Daemon) -> Result<R>) -> Option<R> {
        let r = tokio::task::block_in_place(|| f(self));
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                let msg = format!("{e:#}");
                log::error!("{msg}");
                self.last_message = msg.clone();
                self.notify(ToastKind::Error, "Rust Screen Recorder", &msg).await;
                None
            }
        }
    }

    async fn handle(&mut self, ev: Event) -> bool {
        match ev {
            Event::Req(req, reply) => {
                let quit = matches!(req, Request::Quit);
                let resp = self.request(req).await;
                if let Some(r) = reply {
                    let _ = r.send(resp);
                }
                self.update_tray().await;
                return !quit;
            }
            Event::Hotkey(a) => {
                let req = match a {
                    HotkeyAction::ToggleOverlay => Request::ToggleOverlay,
                    HotkeyAction::SaveReplay => Request::SaveReplay,
                    HotkeyAction::ToggleReplay => Request::ToggleReplay,
                    HotkeyAction::ToggleRecording => Request::ToggleRecording,
                };
                let _ = self.request(req).await;
                self.update_tray().await;
            }
            Event::Windows(u) => {
                self.windows = u.windows;
                self.active_window = u.active;
                self.on_windows_changed().await;
            }
            Event::UploadDone(r, name) => {
                self.uploading = false;
                self.upload = None;
                match r {
                    Ok(up) => {
                        self.last_link = up.url.clone();
                        let copied = self.cfg.fireshare.copy_link && crate::fireshare::copy_to_clipboard(&self.dbus, &up.url).await;
                        let title = if up.duplicate { "Already on FireShare" } else { "Upload successful" };
                        let body = if copied { "Share link copied to the clipboard".to_string() } else { name.clone() };
                        self.last_message = format!("{title}: {} ({name})", up.url);
                        self.notify(ToastKind::Success, title, &body).await;
                    }
                    Err(e) => {
                        self.last_message = format!("FireShare upload failed: {e}");
                        self.notify(ToastKind::Error, "FireShare upload failed", &format!("{name}: {e}")).await;
                    }
                }
                self.next_upload().await;
            }
            Event::SaveDone(r) => {
                self.saving = false;
                match r {
                    Ok((p, secs, what)) => {
                        self.last_saved = p.display().to_string();
                        self.last_message = format!("Saved {} ({secs:.0} s)", p.display());
                        let game = if what == "Desktop" { None } else { Some(what.clone()) };
                        self.last_clip = Some((p.clone(), game.clone()));
                        self.notify(ToastKind::Success, "Clip saved", &format!("Last {secs:.0} seconds · {what}")).await;
                        if self.cfg.fireshare.enabled && self.cfg.fireshare.auto_upload_replays {
                            self.start_upload(p, game).await;
                        }
                    }
                    Err(e) => {
                        log::error!("saving the clip failed: {e}");
                        self.last_message = format!("Saving failed: {e}");
                        self.notify(ToastKind::Error, "Saving the clip failed", &e).await;
                    }
                }
            }
        }
        true
    }

    async fn request(&mut self, req: Request) -> Response {
        match req {
            Request::Status => return Response::Status(Box::new(self.status())),
            Request::SaveReplay => self.save_replay().await,
            Request::StartReplay => {
                if self.replay.is_none() {
                    if self.blocking(|d| d.start_replay()).await.is_some() {
                        let s = format!("Press {} to save the last {} seconds", self.cfg.hotkeys.save_replay, self.cfg.replay.duration_secs);
                        self.notify(ToastKind::Success, "Instant Replay on", &s).await;
                    }
                }
            }
            Request::StopReplay => {
                if self.replay.is_some() {
                    self.stop_replay();
                    self.notify(ToastKind::Info, "Instant Replay off", "Clips can no longer be saved").await;
                }
            }
            Request::ToggleReplay => {
                let r = if self.replay.is_some() { Request::StopReplay } else { Request::StartReplay };
                return Box::pin(self.request(r)).await;
            }
            Request::StartRecording => {
                if self.recording.is_none() {
                    if let Some(what) = self.blocking(|d| d.start_recording()).await {
                        let body = format!("{what} · stop with {}", self.cfg.hotkeys.toggle_recording);
                        self.notify(ToastKind::Record, "Recording started", &body).await;
                    }
                }
            }
            Request::StopRecording => {
                self.finish_recording("").await;
            }
            Request::ToggleRecording => {
                let r = if self.recording.is_some() { Request::StopRecording } else { Request::StartRecording };
                return Box::pin(self.request(r)).await;
            }
            Request::ToggleOverlay => self.toggle_overlay(),
            Request::OpenSettings(tab) => self.open_overlay(tab),
            Request::UploadLastClip => match self.last_clip.clone() {
                Some((p, game)) if self.cfg.fireshare.enabled => self.start_upload(p, game).await,
                Some(_) => self.notify(ToastKind::Info, "FireShare is off", "Enable it in the Instant Replay settings").await,
                None => self.notify(ToastKind::Info, "No clip yet", &format!("Save a clip with {} first", self.cfg.hotkeys.save_replay)).await,
            },
            Request::CopyLastLink => {
                if !self.last_link.is_empty() && crate::fireshare::copy_to_clipboard(&self.dbus, &self.last_link).await {
                    self.notify(ToastKind::Success, "Link copied", &self.last_link.clone()).await;
                }
            }
            Request::ReloadConfig => {
                let old = std::mem::replace(&mut self.cfg, Config::load());
                if old.hotkeys != self.cfg.hotkeys {
                    if let Err(e) = hotkeys::register(&self.dbus, &self.cfg.hotkeys).await {
                        log::error!("hotkeys: {e:#}");
                    }
                }
                if old.general.autostart != self.cfg.general.autostart {
                    let _ = crate::install::set_autostart(self.cfg.general.autostart);
                }
                self.detect_cache.clear();
                if old.games != self.cfg.games {
                    self.game = None;
                }
                // Overlays can be changed live – the running encoders pick them up.
                if old.overlays != self.cfg.overlays && (self.replay.is_some() || self.recording.is_some()) {
                    self.overlays.start(&self.cfg.overlays);
                }
                // Restart replay with the new settings.
                let replay_source_changed = old.replay.source != self.cfg.replay.source;
                let mut start = replay_source_changed && self.cfg.replay.auto_start;
                if old.replay != self.cfg.replay
                    || old.general.show_cursor != self.cfg.general.show_cursor
                    || old.general.zero_copy != self.cfg.general.zero_copy
                {
                    start |= self.replay.is_some();
                    self.stop_replay();
                }
                if replay_source_changed || old.recording.source != self.cfg.recording.source {
                    self.on_windows_changed().await;
                }
                if start && self.replay.is_none() && self.desired_source(Purpose::Replay).is_ok() {
                    self.blocking(|d| d.start_replay()).await;
                }
                return Response::Ok("reloaded".into());
            }
            Request::SelectWindow(Purpose::Recording, id) => self.recording_window = id,
            Request::SelectWindow(Purpose::Replay, id) => {
                self.replay_window = id;
                if self.cfg.replay.source.capture_mode == CaptureMode::Window {
                    let had_replay = self.replay.is_some();
                    self.stop_replay();
                    if had_replay || self.cfg.replay.auto_start {
                        self.blocking(|d| d.start_replay()).await;
                    }
                }
            }
            Request::Quit => return Response::Ok("bye".into()),
        }
        Response::Ok(self.last_message.clone())
    }

    fn status(&mut self) -> Status {
        let gpu: Vec<bool> = self.replay.iter().map(|r| r.session.enc.gpu).chain(self.recording.iter().map(|r| r.enc.gpu)).collect();
        Status {
            replay_active: self.replay.is_some(),
            replay_secs: self.cfg.replay.duration_secs,
            recording_active: self.recording.is_some(),
            recording_secs: self.recording.as_ref().map(|r| r.enc.started.elapsed().as_secs()).unwrap_or(0),
            replay_target: self.target_label(Purpose::Replay),
            recording_target: self.target_label(Purpose::Recording),
            game: self.game.as_ref().map(|(_, g)| g.name.clone()),
            replay_window: self.replay_window.clone(),
            recording_window: self.recording_window.clone(),
            windows: self
                .windows
                .iter()
                .filter(|w| w.normal && w.caption != kwin::OVERLAY_TITLE && w.pid != std::process::id() as i32)
                .cloned()
                .collect(),
            outputs: self.wl.outputs(),
            encoders: self.encoders.clone(),
            screencast_available: self.wl.available,
            last_message: self.last_message.clone(),
            last_saved: self.last_saved.clone(),
            fireshare_enabled: self.cfg.fireshare.enabled,
            fireshare_auto: self.cfg.fireshare.auto_upload_replays,
            uploading: self.uploading,
            upload_name: self.upload.as_ref().map(|u| u.name.clone()).unwrap_or_default(),
            upload_progress: self.upload.as_ref().map(|u| u.progress.fraction()).unwrap_or(0.0),
            upload_sent: self.upload.as_ref().map(|u| u.progress.sent.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(0),
            upload_total: self.upload.as_ref().map(|u| u.progress.total.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(0),
            upload_phase: self.upload.as_ref().map(|u| u.progress.phase.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(0),
            upload_queue: self.upload_queue.len(),
            has_last_clip: self.last_clip.is_some(),
            last_link: self.last_link.clone(),
            video_path: if gpu.is_empty() {
                String::new()
            } else if gpu.iter().all(|g| *g) {
                "GPU zero-copy (DMA-BUF to VA-API)".into()
            } else if gpu.iter().any(|g| *g) {
                "mixed (GPU zero-copy + CPU)".into()
            } else {
                "CPU copy".into()
            },
        }
    }

    fn selected_window(&self, p: Purpose) -> Option<&WindowInfo> {
        let id = match p {
            Purpose::Replay => &self.replay_window,
            Purpose::Recording => &self.recording_window,
        };
        self.windows.iter().find(|w| w.id == *id)
    }

    fn target_label(&self, p: Purpose) -> String {
        let s = self.cfg.source(p);
        let desktop = if s.monitor.is_empty() { "Desktop".to_string() } else { format!("Desktop ({})", s.monitor) };
        match (s.capture_mode, &self.game) {
            (CaptureMode::Desktop, _) => desktop,
            (CaptureMode::Auto, None) => format!("Auto · {desktop}"),
            (CaptureMode::Auto, Some((_, g))) => format!("Auto · {}", g.name),
            (CaptureMode::Game, Some((_, g))) => g.name.clone(),
            (CaptureMode::Game, None) => "Waiting for a game".into(),
            (CaptureMode::Window, _) => self.selected_window(p).map_or_else(|| "No window selected".into(), |w| w.caption.clone()),
            (CaptureMode::Region, _) => format!("Region {}×{} at {},{}", s.region_w, s.region_h, s.region_x, s.region_y),
        }
    }

    // ------------------------------------------------------------------------------------------
    // Capture handling (a small pool: replay and recording may capture different sources)
    // ------------------------------------------------------------------------------------------

    /// What should be captured right now, plus the game name for file naming.
    fn desired_source(&self, p: Purpose) -> Result<(StreamSource, Option<String>)> {
        self.resolve_source(self.cfg.source(p), p)
    }

    fn resolve_source(&self, g: &CaptureSource, p: Purpose) -> Result<(StreamSource, Option<String>)> {
        let desktop = StreamSource::Output(g.monitor.clone());
        Ok(match g.capture_mode {
            CaptureMode::Desktop => (desktop, None),
            CaptureMode::Region => {
                (StreamSource::Region { x: g.region_x, y: g.region_y, w: g.region_w.max(16), h: g.region_h.max(16) }, None)
            }
            CaptureMode::Window => {
                let Some(w) = self.selected_window(p) else {
                    return Err(anyhow!("No window selected – pick one in the settings (Alt+Z)"));
                };
                (StreamSource::Window(w.id.clone()), games::detect(w, &self.cfg.games).map(|g| g.name))
            }
            CaptureMode::Game => match &self.game {
                Some((id, info)) => (StreamSource::Window(id.clone()), Some(info.name.clone())),
                None => return Err(anyhow!("No game detected – start a game first")),
            },
            CaptureMode::Auto => match &self.game {
                Some((id, info)) => (StreamSource::Window(id.clone()), Some(info.name.clone())),
                None => (desktop, None),
            },
        })
    }

    fn ensure_capture(&mut self, src: &StreamSource) -> Result<Arc<FrameSlot>> {
        if let Some(c) = self.captures.iter().find(|c| &c.source == src && !c.cap.slot.is_closed()) {
            return Ok(c.cap.slot.clone());
        }
        let (stream_id, node) = self.wl.start_stream(src.clone(), self.cfg.general.show_cursor)?;
        let cap = match Capture::start(node, self.want_gpu()) {
            Ok(c) => c,
            Err(e) => {
                self.wl.close_stream(stream_id);
                return Err(e);
            }
        };
        let slot = cap.slot.clone();
        self.captures.push(ActiveCapture { source: src.clone(), stream_id, cap });
        Ok(slot)
    }

    /// Use zero-copy DMA-BUF capture when an encoder will run on VA-API.
    fn want_gpu(&self) -> bool {
        if !self.cfg.general.zero_copy {
            return false;
        }
        [self.cfg.replay.video.effective(), self.cfg.recording.video.effective()].iter().any(|v| {
            crate::encoders::resolve_backend(v.codec, v.backend, &self.encoders) == Some(crate::config::Backend::Vaapi)
        })
    }

    /// Stop every capture that neither replay nor recording uses any more.
    fn release_unused(&mut self) {
        if self.replay.is_none() && self.recording.is_none() {
            self.overlays.stop();
        }
        let used: Vec<StreamSource> =
            self.replay.iter().map(|r| r.source.clone()).chain(self.recording.iter().map(|r| r.source.clone())).collect();
        let mut keep = vec![];
        for c in self.captures.drain(..) {
            if used.contains(&c.source) && !c.cap.slot.is_closed() {
                keep.push(c);
            } else {
                c.cap.stop();
                self.wl.close_stream(c.stream_id);
            }
        }
        self.captures = keep;
    }

    /// Planned encoder size: the monitor in Auto/Desktop mode (so switching between the desktop
    /// and a smaller game window keeps full resolution), otherwise the captured source.
    fn size_hint(&self, source: &CaptureSource) -> Option<(u32, u32)> {
        if !matches!(source.capture_mode, CaptureMode::Auto | CaptureMode::Desktop) {
            return None;
        }
        let outs = self.wl.outputs();
        let m = &source.monitor;
        outs.iter()
            .find(|o| !m.is_empty() && &o.name == m)
            .or_else(|| outs.first())
            .filter(|o| o.width > 0 && o.height > 0)
            .map(|o| (o.width as u32, o.height as u32))
    }

    fn output_file(&self, base: &str, game: Option<&str>, kind: &str, ext: &str) -> PathBuf {
        let base = crate::config::expand_path(base);
        let label = game.unwrap_or("Desktop").to_string();
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
        let file = format!("{}_{kind}_{stamp}.{ext}", games::sanitize(&label));
        if self.cfg.games.folder_per_game {
            base.join(games::sanitize(&label)).join(file)
        } else {
            base.join(file)
        }
    }

    // ------------------------------------------------------------------------------------------
    // Replay / recording
    // ------------------------------------------------------------------------------------------

    fn start_replay(&mut self) -> Result<()> {
        if self.replay.is_some() {
            return Ok(());
        }
        let (src, game) = self.desired_source(Purpose::Replay)?;
        let slot = self.ensure_capture(&src)?;
        let handle = Source::new(slot);
        let hint = self.size_hint(&self.cfg.replay.source);
        let r = &self.cfg.replay;
        let dir = session::replay_buffer_dir(r.storage, &r.disk_buffer_dir);
        if r.storage == ReplayStorage::Ram && !PathBuf::from("/dev/shm").is_dir() {
            return Err(anyhow!("/dev/shm is not available for RAM replay"));
        }
        self.overlays.start(&self.cfg.overlays);
        let ov = Some(self.overlays.clone());
        let r = &self.cfg.replay;
        match ReplaySession::start(handle.clone(), hint, &r.video.effective(), &r.audio, &self.encoders, dir, r.duration_secs.max(5), ov) {
            Ok(s) => {
                self.replay = Some(Replay { session: s, source: src, handle, game });
                self.last_message = "Instant Replay is on".into();
                Ok(())
            }
            Err(e) => {
                self.release_unused();
                Err(e)
            }
        }
    }

    fn stop_replay(&mut self) {
        if let Some(r) = self.replay.take() {
            tokio::task::block_in_place(|| r.session.stop());
            self.last_message = "Instant Replay is off".into();
        }
        self.release_unused();
    }

    /// Point replay and recording at whatever their settings mean now that a game started or ended.
    /// Returns whether the replay and the recording changed.
    async fn retarget(&mut self) -> (bool, bool) {
        let recording = self.retarget_recording().await;
        let replay = self.retarget_replay().await;
        self.release_unused();
        (replay, recording)
    }

    /// Auto mode switches *seamlessly*: the running encoder keeps going and only gets a new frame
    /// source, so the recording continues across desktop ↔ game.
    async fn retarget_recording(&mut self) -> bool {
        let Some(r) = self.recording.as_ref().filter(|r| r.settings.capture_mode == CaptureMode::Auto) else { return false };
        let Ok((want, _)) = self.resolve_source(&r.settings, Purpose::Recording) else { return false };
        if r.source == want {
            return false;
        }
        let w2 = want.clone();
        let Some(slot) = self.blocking(move |d| d.ensure_capture(&w2)).await else { return false };
        if let Some(r) = self.recording.as_mut() {
            log::info!("recording switched seamlessly to {want:?}");
            r.handle.set(slot);
            r.source = want;
        }
        true
    }

    async fn retarget_replay(&mut self) -> bool {
        let mode = self.cfg.replay.source.capture_mode;
        if !matches!(mode, CaptureMode::Auto | CaptureMode::Game) {
            return false;
        }
        let Ok((want, game)) = self.desired_source(Purpose::Replay) else {
            self.stop_replay();
            return false;
        };
        if self.replay.as_ref().is_some_and(|r| r.source == want) {
            return false;
        }
        if mode == CaptureMode::Auto && self.replay.is_some() {
            let w2 = want.clone();
            let Some(slot) = self.blocking(move |d| d.ensure_capture(&w2)).await else { return false };
            if let Some(r) = self.replay.as_mut() {
                log::info!("replay switched seamlessly to {want:?}");
                r.handle.set(slot);
                r.source = want;
                r.game = game;
            }
            return true;
        }
        let was_on = self.replay.is_some();
        self.stop_replay();
        if was_on || self.cfg.replay.auto_start {
            return self.blocking(|d| d.start_replay()).await.is_some();
        }
        false
    }

    async fn save_replay(&mut self) {
        let Some(r) = &self.replay else {
            self.last_message = "Instant Replay is not running".into();
            self.notify(ToastKind::Info, "Instant Replay is off", &format!("Turn it on with {}", self.cfg.hotkeys.toggle_replay)).await;
            return;
        };
        if self.saving {
            return;
        }
        let ext = r.session.enc.container.ext();
        let game = r.game.clone();
        let out = self.output_file(&self.cfg.replay.output_dir, game.as_deref(), "Replay", ext);
        match self.replay.as_ref().unwrap().session.snapshot(out) {
            Ok(job) => {
                self.saving = true;
                self.last_message = format!("Saving replay to {}", job.out.display());
                let tx = self.tx.clone();
                let what = game.unwrap_or_else(|| "Desktop".into());
                tokio::task::spawn_blocking(move || {
                    let t = std::time::Instant::now();
                    let r = job.run().map(|(p, secs)| (p, secs, what)).map_err(|e| format!("{e:#}"));
                    log::info!("clip saved in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
                    let _ = tx.send(Event::SaveDone(r));
                });
            }
            Err(e) => {
                self.last_message = format!("{e:#}");
                self.notify(ToastKind::Error, "Instant Replay", &format!("{e:#}")).await;
            }
        }
    }

    fn start_recording(&mut self) -> Result<String> {
        let settings = self.cfg.recording.source.clone();
        let (src, game) = self.desired_source(Purpose::Recording)?;
        let slot = self.ensure_capture(&src)?;
        let handle = Source::new(slot);
        let hint = self.size_hint(&settings);
        let rc = &self.cfg.recording;
        let v = rc.video.effective();
        let container = crate::encoders::effective_container(v.codec, v.container);
        let path = self.output_file(&rc.output_dir, game.as_deref(), "Recording", container.ext());
        self.overlays.start(&self.cfg.overlays);
        let ov = Some(self.overlays.clone());
        let rc = &self.cfg.recording;
        match EncoderSession::spawn("recording", handle.clone(), hint, &v, &rc.audio, &self.encoders, Output::File(path.clone()), ov) {
            Ok(enc) => {
                self.recording = Some(Recording { enc, path: path.clone(), game: game.clone(), settings, source: src, handle });
                self.last_message = format!("Recording to {}", path.display());
                Ok(game.unwrap_or_else(|| "Desktop".into()))
            }
            Err(e) => {
                self.release_unused();
                Err(e)
            }
        }
    }

    fn stop_recording(&mut self) -> Option<(PathBuf, u64, Option<String>)> {
        let r = self.recording.take()?;
        let secs = r.enc.started.elapsed().as_secs();
        tokio::task::block_in_place(|| r.enc.stop());
        self.last_message = format!("Saved {}", r.path.display());
        self.release_unused();
        Some((r.path, secs, r.game))
    }

    async fn finish_recording(&mut self, why: &str) {
        if let Some((p, secs, game)) = self.stop_recording() {
            if self.cfg.fireshare.enabled && self.cfg.fireshare.upload_recordings {
                self.start_upload(p.clone(), game).await;
            }
            self.last_saved = p.display().to_string();
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let body = if why.is_empty() { name } else { format!("{why} – {name}") };
            self.notify(ToastKind::Success, &format!("Recording saved ({})", crate::gui::fmt_duration(secs)), &body).await;
        }
    }

    // ------------------------------------------------------------------------------------------
    // Game mode
    // ------------------------------------------------------------------------------------------

    fn detect_cached(&mut self, w: &WindowInfo) -> Option<GameInfo> {
        let key = (w.id.clone(), w.caption.clone());
        if let Some(r) = self.detect_cache.get(&key) {
            return r.clone();
        }
        let r = games::detect(w, &self.cfg.games);
        if let Some(g) = &r {
            log::info!("detected game '{}' via {} (exe {}, window '{}')", g.name, g.source, g.exe, w.caption);
        }
        self.detect_cache.insert(key, r.clone());
        r
    }

    async fn on_windows_changed(&mut self) {
        // Drop cache entries for windows that no longer exist.
        let ids: std::collections::HashSet<String> = self.windows.iter().map(|w| w.id.clone()).collect();
        self.detect_cache.retain(|(id, _), _| ids.contains(id));

        // Selected windows that vanished.
        if !self.replay_window.is_empty() && !ids.contains(&self.replay_window) {
            self.replay_window.clear();
            if self.cfg.replay.source.capture_mode == CaptureMode::Window {
                self.stop_replay();
            }
        }
        if !self.recording_window.is_empty() && !ids.contains(&self.recording_window) {
            self.recording_window.clear();
        }
        let recorded = self.recording.as_ref().filter(|r| r.settings.capture_mode == CaptureMode::Window).map(|r| &r.source);
        if matches!(recorded, Some(StreamSource::Window(id)) if !ids.contains(id)) {
            self.finish_recording("The captured window was closed").await;
        }

        let running = self.recording.as_ref().map(|r| r.settings.capture_mode);
        let modes = [Some(self.cfg.replay.source.capture_mode), Some(self.cfg.recording.source.capture_mode), running];
        if !modes.iter().flatten().any(|m| matches!(m, CaptureMode::Game | CaptureMode::Auto)) {
            self.game = None;
            return;
        }

        // Current game still alive?
        if let Some((id, g)) = &self.game {
            if !ids.contains(id) {
                let name = g.name.clone();
                self.game = None;
                self.on_game_closed(&name).await;
            }
        }

        // Prefer the focused window; otherwise any game window.
        let mut candidate: Option<(String, GameInfo)> = None;
        let active = self.windows.iter().find(|w| w.id == self.active_window).cloned();
        if let Some(w) = active {
            if let Some(g) = self.detect_cached(&w) {
                candidate = Some((w.id.clone(), g));
            }
        }
        if candidate.is_none() && self.game.is_none() {
            let ws = self.windows.clone();
            for w in ws.iter().rev() {
                if let Some(g) = self.detect_cached(w) {
                    candidate = Some((w.id.clone(), g));
                    break;
                }
            }
        }
        let Some((id, info)) = candidate else { return };
        if self.game.as_ref().is_some_and(|(cur, _)| *cur == id) {
            return;
        }
        // Do not switch away from a game while it is being recorded.
        if self.game.is_some() && running == Some(CaptureMode::Game) {
            return;
        }
        self.game = Some((id, info.clone()));
        self.last_message = format!("Game detected: {}", info.name);
        let replay_was_on = self.replay.is_some();
        let (replay, recording) = self.retarget().await;
        if replay {
            let body = if replay_was_on && self.cfg.replay.source.capture_mode == CaptureMode::Auto {
                let rec = if recording { " · recording continues" } else { "" };
                format!("Now capturing the game – replay keeps the desktop part{rec}")
            } else {
                format!("Instant Replay on · {} saves the last {} s", self.cfg.hotkeys.save_replay, self.cfg.replay.duration_secs)
            };
            self.notify(ToastKind::Success, &info.name, &body).await;
        } else if recording {
            self.notify(ToastKind::Record, &info.name, "The recording now shows the game").await;
        } else if self.replay.is_none() {
            self.notify(ToastKind::Info, &info.name, &format!("Game detected · record with {}", self.cfg.hotkeys.toggle_recording)).await;
        }
        self.update_tray().await;
    }

    /// The game window is gone: save its recording, and in Auto mode go back to the desktop.
    async fn on_game_closed(&mut self, name: &str) {
        if self.recording.as_ref().is_some_and(|r| r.settings.capture_mode == CaptureMode::Game) {
            self.finish_recording(&format!("{name} was closed")).await;
        }
        self.last_message = format!("{name} was closed");
        let replay_was_on = self.replay.is_some();
        let (replay, recording) = self.retarget().await;
        if replay && replay_was_on {
            let rec = if recording { " · recording continues" } else { "" };
            self.notify(ToastKind::Info, "Back to desktop", &format!("{name} closed · replay keeps the game part{rec}")).await;
        } else if recording {
            self.notify(ToastKind::Info, "Back to desktop", &format!("{name} closed · recording continues")).await;
        }
        self.update_tray().await;
    }

    // ------------------------------------------------------------------------------------------

    async fn tick(&mut self) {
        // Captures that KWin closed (window gone, output unplugged …).
        let closed: Vec<StreamSource> = self.captures.iter().filter(|c| c.cap.slot.is_closed()).map(|c| c.source.clone()).collect();
        for src in closed {
            // The game window may close before KWin's window list update arrives.
            let closed_game = self.game.as_ref().filter(|(id, _)| src == StreamSource::Window(id.clone())).map(|(_, g)| g.name.clone());
            if let Some(name) = closed_game {
                self.game = None;
                self.on_game_closed(&name).await;
            } else {
                self.retarget().await;
            }
            if self.recording.as_ref().is_some_and(|r| r.source == src && r.settings.capture_mode != CaptureMode::Auto) {
                self.finish_recording("Capture ended").await;
            }
            if self.replay.as_ref().is_some_and(|r| r.source == src) && self.cfg.replay.source.capture_mode != CaptureMode::Auto {
                self.stop_replay();
            }
            self.release_unused();
        }
        if self.replay.as_ref().is_some_and(|r| r.session.enc.clock_jumped()) {
            log::warn!("the system clock jumped, restarting the replay buffer");
            self.stop_replay();
            if let Err(e) = self.start_replay() {
                log::error!("{e:#}");
                self.notify(ToastKind::Error, "Instant Replay stopped", &format!("{e:#}")).await;
            }
        }
        if self.recording.as_ref().is_some_and(|r| r.enc.clock_jumped()) {
            self.finish_recording("The system clock changed").await;
        }
        if let Some(r) = &mut self.replay {
            if !r.session.enc.alive() {
                log::error!("replay encoder exited – see {}", session::log_dir().join("ffmpeg-replay.log").display());
                if let Some(r) = self.replay.take() {
                    r.session.stop();
                }
                self.last_message = "Instant Replay encoder stopped unexpectedly (see ffmpeg-replay.log)".into();
                self.notify(ToastKind::Error, "Instant Replay stopped", "The encoder exited unexpectedly – check the encoder settings.").await;
                self.release_unused();
            } else {
                r.session.cleanup();
            }
        }
        if let Some(rec) = &mut self.recording {
            if !rec.enc.alive() {
                let p = rec.path.clone();
                self.recording = None;
                self.last_message = "Recording encoder stopped unexpectedly (see ffmpeg-recording.log)".into();
                self.notify(ToastKind::Error, "Recording stopped", &format!("The encoder exited unexpectedly. Partial file: {}", p.display())).await;
                self.release_unused();
            }
        }
        if let Some(o) = &mut self.overlay {
            if !matches!(o.try_wait(), Ok(None)) {
                self.overlay = None;
            }
        }
        self.update_tray().await;
    }

    fn toggle_overlay(&mut self) {
        if let Some(mut o) = self.overlay.take() {
            if matches!(o.try_wait(), Ok(None)) {
                let _ = o.kill();
                let _ = o.wait();
                return;
            }
        }
        self.open_overlay(None);
    }

    /// Show the overlay, optionally directly on a settings tab (replaces an open overlay).
    fn open_overlay(&mut self, tab: Option<String>) {
        if let Some(mut o) = self.overlay.take() {
            if matches!(o.try_wait(), Ok(None)) {
                if tab.is_none() {
                    self.overlay = Some(o);
                    return;
                }
                let _ = o.kill();
                let _ = o.wait();
            }
        }
        let mut cmd = std::process::Command::new(crate::self_exe());
        cmd.arg("overlay");
        if let Some(t) = tab {
            cmd.arg(t);
        }
        match cmd.spawn() {
            Ok(c) => self.overlay = Some(c),
            Err(e) => log::error!("overlay: {e}"),
        }
    }

    /// Queue a clip for upload to FireShare (uploads run one after another).
    async fn start_upload(&mut self, path: PathBuf, game: Option<String>) {
        if self.upload_queue.iter().any(|(p, _)| *p == path) || self.upload.as_ref().is_some_and(|u| path.ends_with(&u.name)) {
            return;
        }
        self.upload_queue.push_back((path, game));
        if self.uploading {
            return; // runs after the current upload
        }
        self.next_upload().await;
    }

    async fn next_upload(&mut self) {
        let Some((path, game)) = self.upload_queue.pop_front() else { return };
        self.uploading = true;
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let progress = Arc::new(crate::fireshare::Progress::default());
        self.upload = Some(UploadJob { name: name.clone(), progress: progress.clone() });

        // Toasts only at start and end; live progress is shown in the overlay.
        self.notify(ToastKind::Upload, "Uploading to FireShare…", &name).await;

        let cfg = self.cfg.fireshare.clone();
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let title = path.file_stem().map(|s| s.to_string_lossy().replace('_', " ")).unwrap_or_default();
            let r = crate::fireshare::upload(&cfg, &path, &title, game.as_deref(), progress).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Event::UploadDone(r, name));
        });
    }

    /// In-game toast and/or desktop notification (fire and forget – never blocks).
    async fn notify(&self, kind: ToastKind, summary: &str, body: &str) {
        if self.cfg.general.overlay_notifications {
            if let Some(t) = &self.toaster {
                t.show(kind, summary, body);
            }
        }
        if !self.cfg.general.notifications {
            return;
        }
        let conn = self.dbus.clone();
        let (summary, body) = (summary.to_string(), body.to_string());
        tokio::spawn(async move {
            let hints: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
            let args = ("Rust Screen Recorder", 0u32, "media-record", summary.as_str(), body.as_str(), Vec::<&str>::new(), hints, 4000i32);
            let call = conn.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &args,
            );
            match tokio::time::timeout(Duration::from_secs(5), call).await {
                Ok(Err(e)) => log::debug!("notification failed: {e}"),
                Err(_) => log::debug!("notification server did not answer"),
                _ => {}
            }
        });
    }

    async fn update_tray(&self) {
        if let Some(t) = &self.tray {
            let (rep, rec) = (self.replay.is_some(), self.recording.is_some());
            let (replay, recording) = (self.target_label(Purpose::Replay), self.target_label(Purpose::Recording));
            let target = if replay == recording { replay } else { format!("Replay: {replay} · Recording: {recording}") };
            t.update(move |t| {
                t.replay = rep;
                t.recording = rec;
                t.target = target;
            })
            .await;
        }
    }

    fn shutdown(&mut self) {
        if let Some(r) = self.recording.take() {
            r.enc.stop();
        }
        if let Some(r) = self.replay.take() {
            r.session.stop();
        }
        self.release_unused();
        if let Some(mut o) = self.overlay.take() {
            let _ = o.kill();
        }
    }
}
