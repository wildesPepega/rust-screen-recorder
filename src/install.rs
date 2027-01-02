//! Desktop integration.
//!
//! KWin hands its privileged `zkde_screencast_unstable_v1` interface only to programs whose
//! application .desktop entry (matched by the absolute executable path in `Exec=`) declares it
//! in `X-KDE-Wayland-Interfaces`. This is how Spectacle records without the portal.
//! We only install our *own* launcher entry – no KDE/KWin/portal configuration is touched.

use anyhow::Result;
use std::path::{Path, PathBuf};

pub const DESKTOP_ID: &str = "rust-screen-recorder.desktop";

fn exe() -> Result<PathBuf> {
    Ok(crate::self_exe().canonicalize()?)
}

fn applications_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from("~/.local/share")).join("applications")
}

fn desktop_entry(exe: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Rust Screen Recorder\n\
         GenericName=Screen Recorder\n\
         Comment=Instant replay, game and screen recording for KDE Plasma\n\
         Exec={exe}\n\
         Icon=media-record\n\
         Terminal=false\n\
         Categories=AudioVideo;Video;Recorder;\n\
         Keywords=record;replay;clip;shadowplay;screencast;\n\
         X-KDE-Wayland-Interfaces=zkde_screencast_unstable_v1\n\
         StartupNotify=false\n"
    )
}

/// Does a package (Nix, a distribution) bring a launcher entry for exactly this program? An own
/// entry would hide that one and keep starting the old version after an update.
fn is_packaged(exe: &Path) -> bool {
    let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty());
    has_entry_for(exe, dirs.as_deref().unwrap_or("/usr/local/share:/usr/share"))
}

fn has_entry_for(exe: &Path, data_dirs: &str) -> bool {
    let line = format!("Exec={}", exe.display());
    data_dirs.split(':').any(|dir| {
        std::fs::read_to_string(Path::new(dir).join("applications").join(DESKTOP_ID)).is_ok_and(|entry| entry.lines().any(|l| l == line))
    })
}

/// Write (or refresh) the launcher entry. Returns true when something changed.
pub fn ensure_desktop_entry() -> Result<bool> {
    let exe = exe()?;
    let dir = applications_dir();
    let path = dir.join(DESKTOP_ID);
    if is_packaged(&exe) {
        if !path.exists() {
            return Ok(false);
        }
        std::fs::remove_file(&path)?;
        refresh_service_cache();
        return Ok(true);
    }
    std::fs::create_dir_all(&dir)?;
    let content = desktop_entry(&exe.to_string_lossy());
    if std::fs::read_to_string(&path).ok().as_deref() == Some(content.as_str()) {
        return Ok(false);
    }
    std::fs::write(&path, content)?;
    refresh_service_cache();
    log::info!("installed {}", path.display());
    Ok(true)
}

/// Lets KWin see a changed launcher entry immediately.
fn refresh_service_cache() {
    let _ = std::process::Command::new("kbuildsycoca6")
        .arg("--noincremental")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Optional login autostart (user opt-in from the settings).
pub fn set_autostart(enabled: bool) -> Result<()> {
    let dir = dirs::config_dir().unwrap_or_else(|| PathBuf::from("~/.config")).join("autostart");
    let path = dir.join("rust-screen-recorder-daemon.desktop");
    if enabled {
        std::fs::create_dir_all(&dir)?;
        let exe = exe()?;
        // The path of a Nix package changes with every version.
        let exe = if is_packaged(&exe) { PathBuf::from("rust-screen-recorder") } else { exe };
        std::fs::write(
            &path,
            format!(
                "[Desktop Entry]\nType=Application\nName=Rust Screen Recorder (background)\nExec={} daemon\nIcon=media-record\nX-KDE-autostart-phase=2\nNoDisplay=true\n",
                exe.display()
            ),
        )?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let p = applications_dir().join(DESKTOP_ID);
    if p.exists() {
        std::fs::remove_file(&p)?;
    }
    let icons = crate::tray::icons_dir();
    if icons.exists() {
        std::fs::remove_dir_all(&icons)?;
    }
    set_autostart(false)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_entry_for_this_program_counts_as_packaged() {
        let dir = std::env::temp_dir().join(format!("rsr-install-test-{}", std::process::id()));
        let apps = dir.join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        let exe = Path::new("/nix/store/new/bin/rust-screen-recorder");
        let data_dirs = format!("/nonexistent:{}", dir.display());
        assert!(!has_entry_for(exe, &data_dirs));
        std::fs::write(apps.join(DESKTOP_ID), desktop_entry("/nix/store/old/bin/rust-screen-recorder")).unwrap();
        assert!(!has_entry_for(exe, &data_dirs));
        std::fs::write(apps.join(DESKTOP_ID), desktop_entry(&exe.to_string_lossy())).unwrap();
        assert!(has_entry_for(exe, &data_dirs));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
