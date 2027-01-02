# rust-screen-recorder

ShadowPlay-style instant replay, recording and game capture for **KDE Plasma 6 (Wayland)**, written in Rust.

![Overlay (Alt+Z)](docs/screenshots/overview.png)

## Screenshots

| | |
|---|---|
| ![Instant Replay settings](docs/screenshots/settings-replay.png) **Instant Replay settings** | ![Recording settings](docs/screenshots/settings-recording.png) **Recording settings** |
| ![Video overlays](docs/screenshots/settings-overlay.png) **Video overlays** | ![General](docs/screenshots/settings-general.png) **General** |
| ![Games](docs/screenshots/settings-games.png) **Games** | ![Status](docs/screenshots/settings-status.png) **Status** |

## Highlights

- **No portal dialog, ever.** Capture uses KWin's privileged `zkde_screencast_unstable_v1`
  protocol directly (the way Spectacle does it). The KDE "Select what to share" dialog is never shown,
  and no permission or restore token is written to any KDE / portal config.
- **Game mode.** The game's *window* is captured (not the screen), so overlays, notifications and
  alt-tab don't end up in the clip. Games are detected through Steam, Lutris, Heroic, Faugus, Bottles
  and umu/Proton. Launchers (EA app, Rockstar, Ubisoft Connect, Battle.net, `*launcher` …) are ignored.
- **Capture modes:**
  - **Auto** (default): Instant Replay and recording capture the desktop. When a game starts
    they switch to the game window, and when the game closes they switch back. The switch is
    seamless: the encoders keep running and only get a new frame source. A clip saved right
    after the game started therefore still contains the desktop part before it, and a
    recording stays one continuous file. Different sizes and aspect ratios are letterboxed on
    the GPU into a fixed output size (the monitor resolution, or the preset limit).
  - **Game only**, **Desktop**, **Window** and **Region**.
  - Set separately for Instant Replay and recording, so both can capture different things at the
    same time.
- **Clips per game.** Clips are saved to `<output>/<Game name>/…`. The name comes from the launcher's
  library (Steam appmanifest / non-Steam shortcuts, Lutris `GAME_NAME`, Heroic library cache,
  Faugus `games.json`).
- **Instant replay** with a RAM (`/dev/shm`) or disk ring buffer. Saving is a lossless concat of
  2 s segments and is done about 0.3 s after the key press (H.264/HEVC with AAC/Opus; with FLAC
  audio or AV1 it waits for the running segment, up to 2 s). The clip ends at the moment you press
  the key and is exactly as long as configured in MP4/MOV; other containers start at the previous
  keyframe and can be up to one keyframe interval longer.
- **Recording** with its own codec, preset and output folder, separate from instant replay.
- **Zero-copy GPU pipeline (VA-API, AMD/Intel):** KWin hands out DMA-BUFs. They are imported into
  VA-API, then colour-converted, scaled and encoded on the GPU, so no pixel goes through the CPU.
  Measured on an RX 6700 with replay + recording at 1080p60: about 8 % of one CPU core,
  against about 75 % for the CPU copy path.
- **Encoders:** H.264, HEVC, AV1 and VP9 via VA-API, NVENC, AMF, Quick Sync, Vulkan Video or CPU
  (x264/x265/SVT-AV1/libvpx). Working encoders are probed at start-up. Non-VA-API encoders get
  frames through the CPU path; GPU frames are downloaded automatically when needed.
- **Presets:** 480p, 720p and 1080p (60 fps, VBR), plus **Custom** (codec, encoder, resolution, fps,
  CBR/VBR/constant quality, bitrate, speed, keyframe interval, 10-bit, container).
- **Audio:** any number of outputs (sink monitors) and inputs (microphones), each with its own
  volume. They can be mixed into one track or kept as one named track per device. Codecs: AAC,
  Opus or FLAC.
- **FireShare upload** ([FireShare](https://github.com/ShaneIsrael/fireshare), self-hosted):
  - Clips are uploaded with an *upload token* (FireShare → Settings → Security → Upload Tokens),
    so no password is stored.
  - Saved clips can be uploaded automatically, and finished recordings optionally too.
  - The share link (`<server>/watch/<id>`) is copied to the clipboard right away.
  - Clips are linked to the game in FireShare's library (if FireShare knows the game), with an
    optional folder per game.
  - The upload is chunked (8 MB), so it also works behind proxies with body limits; MKV is
    remuxed losslessly to MP4.
  - A toast when an upload starts and one when it finishes (with the link). Live progress is
    shown in the overlay under *Settings → Videos*; the CLI shows a text progress bar.
    Several clips are queued and uploaded one after another.
  - In the overlay: *Upload* / *Copy link* next to the last saved video. CLI: `rust-screen-recorder upload <file> [game]`.
- **Video overlays** (*Video overlays* page): a 16:9 monitor preview with one slot per
  corner. Overlays are burned into recordings and clips, composited on the GPU in the zero-copy
  path and in software on the CPU path. Size, opacity and edge distance are set per corner.
  - **Keyboard & mouse:** the whole keyboard or the gaming half (Esc–5/T/G/B, modifiers,
    space), with DE/US labels. A mouse next to it shows left, right and middle click, scroll
    up/down and both side buttons. On Wayland this reads `/dev/input`, which needs the `input`
    group: run `sudo usermod -aG input $USER` once and log in again.
  - **Controller:** buttons, sticks, triggers and d-pad of any connected gamepad, drawn as an
    Xbox or a PlayStation controller (the look is a setting, independent of the pad in use).
    Controllers that are switched on later are picked up automatically. By default it is only
    shown while the controller is used and fades out after 5 s without input (adjustable).
  - **Webcam:** any V4L2 camera, optionally mirrored.
  - **Website:** any URL (alerts, chat, widgets), rendered by a headless Chromium-based browser
    (Chromium, Chrome, Brave, Edge, Vivaldi) with a transparent background. Page size, zoom,
    update rate and custom CSS are set per overlay. The settings show the page live; draw a
    cut-out with the mouse, move it, or resize it at its edges and corners (or type exact
    pixels). A page that cannot be reached yet is retried every few seconds.
  - **Oxytide:** the song that plays in [Oxytide](https://github.com/wildesPepega/oxytide), with the
    lyrics if you like. Needs *Overlay web page* in Oxytide (*Settings → Overlay & API*) and a
    browser as above. The picture is cut to the card by itself. Look and lyrics follow Oxytide or
    are set per overlay. It does not matter which program starts first.
  - Keyboard, mouse and controller are drawn in the colours of the program; a change shows up
    in a running recording.
- **In-game notifications:** Instant Replay on/off, clip saved (with the real clip length),
  recording started/saved and game detected. They are drawn on a layer-shell overlay surface above
  fullscreen games, never take focus and let clicks through, and always appear on the primary
  monitor (top right).
- **Overlay** (Alt+Z) is the whole UI; there is no separate settings window. There is one tile each
  for *Instant Replay* and *Record*. A click opens its menu: save a clip, turn on or off, start or
  stop, open the folder, and the settings of that function only, including its hotkeys. The gear
  next to the tiles opens everything else. Settings are one page with groups that fold out. Esc goes back one step. You never have to leave the game.
- **Colours of your desktop** in the overlay, the notifications and the drawn video overlays, light
  or dark:
  - KDE Plasma: the colour scheme. LXQt: its palette.
  - GNOME, COSMIC, Pantheon: accent colour and light or dark from the desktop portal.
  - Xfce, Cinnamon, MATE, Budgie, Deepin: the GTK theme, then the portal.
  - Hyprland, Sway, niri, i3, River and other window managers: your GTK colours (as matugen and
    similar tools write them), pywal, the GTK theme, then the portal.

  *Settings → General → Colours* switches to a plain dark or light theme or to your own colours.
  This is about colours only: capturing needs KWin, see [Requirements](#requirements).
- **Tray icon** that shows the state: a dimmed camera when idle, rewind arrows while Instant Replay is on
  (red while also recording), a red record button while only recording. Plasma colours it to match
  the panel. Icons: [Phosphor](https://phosphoricons.com), [MIT License](assets/tray/LICENSE).
- Desktop notifications and global hotkeys via KGlobalAccel; the hotkeys work while
  a game has focus.

## Requirements

- **KDE Plasma 6** on Wayland (KWin provides the portal-free screencast interface)
- **PipeWire** and glibc 2.36 or newer. Releases contain **FFmpeg**; no FFmpeg package is needed.
- For zero-copy GPU encoding: a VA-API driver (Mesa for AMD/Intel)

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/wildesPepega/rust-screen-recorder/main/install.sh | bash
```

The script:
- downloads the latest release and verifies its SHA-256 checksum
- installs to `~/.local/bin` (no root needed)
- sets up the launcher entry that KWin checks for portal-free capture
- starts the recorder; press **Alt+Z** for the overlay

Options:

```sh
curl -fsSL https://raw.githubusercontent.com/wildesPepega/rust-screen-recorder/main/install.sh | bash -s -- --uninstall
curl -fsSL https://raw.githubusercontent.com/wildesPepega/rust-screen-recorder/main/install.sh | bash -s -- --version v0.2.0
curl -fsSL https://raw.githubusercontent.com/wildesPepega/rust-screen-recorder/main/install.sh | bash -s -- --no-start
```

`--uninstall` keeps your settings and clips.

**Automatic updates:** at every start the recorder checks GitHub for a new release, verifies it,
installs it and restarts itself – before anything is captured, so no replay is lost. A toast
tells you about the new version. You can turn this off in *General → Updates*,
or update by hand with `rust-screen-recorder update`. Development builds (run from `target/`) and
read-only installs (e.g. a distribution package in `/usr/bin`) are never overwritten; they only
get a notice.

The release binary contains FFmpeg 9.1 and is built on Debian 12 (`packaging/build-release.sh`).
FFmpeg updates of your distribution do not affect it.

On the very first start KWin may not yet know the launcher entry. If the overlay says "screen
capture not permitted", run `rust-screen-recorder ctl quit` and start it once more.

### Nix

On NixOS, add the flake to your inputs, import its module and turn the program on:

```nix
inputs.rust-screen-recorder.url = "github:wildesPepega/rust-screen-recorder";

# in the configuration
imports = [ rust-screen-recorder.nixosModules.default ];
programs.rust-screen-recorder.enable = true;
```

For home-manager there is `rust-screen-recorder.packages.${pkgs.stdenv.hostPlatform.system}.default`,
and `rust-screen-recorder.overlays.default` adds `pkgs.rust-screen-recorder`. The flake follows the
main branch, and Nix builds from source with the FFmpeg of nixpkgs. This copy does not update
itself: `nix flake update` brings the new version. The keyboard, mouse and controller overlays need
`users.users.<name>.extraGroups = [ "input" ];`.

## Build from source

There are two ways. The first one is recommended.

### With FFmpeg included (recommended)

This is how the releases are made. You only need **Docker** (running, and usable by your user) and
an internet connection. FFmpeg and all build tools stay inside the container.

```sh
git clone https://github.com/wildesPepega/rust-screen-recorder
cd rust-screen-recorder
packaging/build-release.sh
```

The first build takes several minutes; later ones are much faster. Results:

- `dist/rust-screen-recorder-v<version>-x86_64-linux.tar.gz` and its `.sha256` file
- `target/portable/build/release/rust-screen-recorder`, the finished program

Install and start it:

```sh
~/.local/bin/rust-screen-recorder ctl quit     # only if it is already running
install -Dm755 target/portable/build/release/rust-screen-recorder ~/.local/bin/rust-screen-recorder
~/.local/bin/rust-screen-recorder              # starts in the background (again: shows the overlay)
```

Automatic updates replace this build as soon as a newer release exists. To keep your own build,
turn them off in *General → Updates*.

### With the FFmpeg of your system

Faster to build and handy for development, but the program must be **rebuilt after every major
FFmpeg update**. It is tested with FFmpeg 9.1. Needs Rust (stable), clang/libclang, pkg-config, and
the development files of FFmpeg, libva, PipeWire and Wayland. On Arch:

```sh
sudo pacman -S --needed rust clang gcc pkgconf ffmpeg libva libdrm pipewire libpulse wayland libxkbcommon
cargo build --release
./target/release/rust-screen-recorder
```

If you use `rustup`, leave out `rust` and run `rustup default stable` once. With Nix, `nix develop`
opens a shell with everything the build needs, and `nix build` builds the package.

### First start

On first start the app writes its launcher entry
`~/.local/share/applications/rust-screen-recorder.desktop`. KWin grants the screencast interface
based on the `X-KDE-Wayland-Interfaces` key in that file, and checks it against the binary path in
`Exec=`. If you move the binary, start it once from the new location (or run
`rust-screen-recorder install`), then restart the daemon.

## Default hotkeys

| Action                   | Key           |
|--------------------------|---------------|
| Overlay                  | Alt+Z         |
| Save instant replay      | Alt+F10       |
| Instant replay on/off    | Alt+Shift+F10 |
| Start/stop recording     | Alt+F9        |

## CLI

```
rust-screen-recorder daemon | settings | overlay | install | uninstall | update | upload <file>
rust-screen-recorder ctl save-replay | toggle-replay | toggle-recording | toggle-overlay | status | reload | quit
```

`ctl status` also lists all windows and shows which ones are detected as games.

## Files

- Config: `~/.config/rust-screen-recorder/config.toml`
- Logs: `~/.cache/rust-screen-recorder/` (`daemon.log`, `ffmpeg-replay.log`, `ffmpeg-recording.log`)

## Architecture

```
GPU path (VA-API):
KWin ─zkde_screencast─▶ PipeWire (DMA-BUF, LINEAR) ─▶ hwmap→VA surface ─▶ VPP copy (NV12) ─▶ FrameSlot
   FrameSlot ─▶ [encoder thread] scale_vaapi ─▶ h264/hevc/av1_vaapi ─▶ NUT pipe ─▶ ffmpeg (+audio, mux) ─▶ file / replay segments

CPU path (other encoders / fallback):
KWin ─▶ PipeWire (memfd BGRx) ─▶ FrameSlot ─▶ raw pipe ─▶ ffmpeg (upload/encode + audio) ─▶ file / segments

KWin script (runtime, via D-Bus) ─▶ window list + PIDs ─▶ game detection (/proc environ + launcher libraries)
Toasts: own Wayland connection ─▶ zwlr_layer_shell overlay surface (tiny-skia rendering)
```

Building needs the FFmpeg and libva development headers plus libclang: the bindings are
generated at build time (`build.rs`). With `RSR_FFMPEG_DIR` set, FFmpeg is linked statically and
the program starts itself as `ffmpeg` (see `packaging/Dockerfile`).

## License

GPL-3.0-or-later – see [LICENSE](LICENSE).
`protocols/zkde-screencast-unstable-v1.xml` is from KDE's plasma-wayland-protocols
(LGPL-2.1-or-later, © Aleix Pol Gonzalez).
