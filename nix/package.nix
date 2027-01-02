{
  lib,
  rustPlatform,
  pkg-config,
  makeDesktopItem,
  copyDesktopItems,
  ffmpeg,
  libva,
  libdrm,
  pipewire,
  pulseaudio,
  fontconfig,
  wl-clipboard,
  libGL,
  libxkbcommon,
  vulkan-loader,
  wayland,
  libx11,
  libxcursor,
  libxi,
  libxrandr,
}:

let
  # opened with dlopen by the overlay window, so nothing links them
  runtimeLibraries = [
    libGL
    libxkbcommon
    vulkan-loader
    wayland
    libx11
    libxcursor
    libxi
    libxrandr
  ];
in
rustPlatform.buildRustPackage (finalAttrs: {
  pname = "rust-screen-recorder";
  inherit ((lib.importTOML ../Cargo.toml).package) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../assets
      ../build.rs
      ../ffi
      ../protocols
      ../src
    ];
  };
  cargoLock.lockFile = ../Cargo.lock;

  # Full paths instead of a wrapper around the program: KWin allows the capture by comparing the
  # running executable with the launcher entry, and a wrapper is a different file.
  postPatch = ''
    substituteInPlace src/encoders.rs \
      --replace-fail 'Command::new("ffmpeg")' 'Command::new("${lib.getExe ffmpeg}")'
    substituteInPlace src/audio.rs \
      --replace-fail 'Command::new("pactl")' 'Command::new("${lib.getExe' pulseaudio "pactl"}")'
    substituteInPlace src/toast.rs \
      --replace-fail 'Command::new("fc-match")' 'Command::new("${lib.getExe' fontconfig "fc-match"}")'
    substituteInPlace src/fireshare.rs \
      --replace-fail 'Command::new("wl-copy")' 'Command::new("${lib.getExe' wl-clipboard "wl-copy"}")'
  '';

  nativeBuildInputs = [
    pkg-config
    rustPlatform.bindgenHook
    copyDesktopItems
  ];
  buildInputs = [
    ffmpeg
    libva
    libdrm
    pipewire
  ];

  preCheck = ''
    export HOME=$TMPDIR
  '';

  # the program looks for this entry and then writes none of its own (src/install.rs)
  desktopItems = [
    (makeDesktopItem {
      name = "rust-screen-recorder";
      desktopName = "Rust Screen Recorder";
      genericName = "Screen Recorder";
      comment = "Instant replay, game and screen recording for KDE Plasma";
      exec = "rust-screen-recorder";
      icon = "media-record";
      categories = [
        "AudioVideo"
        "Video"
        "Recorder"
      ];
      keywords = [
        "record"
        "replay"
        "clip"
        "shadowplay"
        "screencast"
      ];
      startupNotify = false;
      extraConfig.X-KDE-Wayland-Interfaces = "zkde_screencast_unstable_v1";
    })
  ];

  postFixup = ''
    # KWin compares the full path
    substituteInPlace $out/share/applications/rust-screen-recorder.desktop \
      --replace-fail "Exec=rust-screen-recorder" "Exec=$out/bin/rust-screen-recorder"
    patchelf --add-rpath ${lib.makeLibraryPath runtimeLibraries} $out/bin/rust-screen-recorder
  '';

  passthru = { inherit runtimeLibraries; };

  meta = {
    description = "Instant replay, game and screen recording for KDE Plasma";
    homepage = "https://github.com/wildesPepega/rust-screen-recorder";
    changelog = "https://github.com/wildesPepega/rust-screen-recorder/releases/tag/v${finalAttrs.version}";
    license = lib.licenses.gpl3Plus;
    mainProgram = "rust-screen-recorder";
    platforms = lib.platforms.linux;
  };
})
