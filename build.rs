// Generates FFmpeg/libva bindings at build time.
//
// * default: against the system FFmpeg (dynamically linked)
// * RSR_FFMPEG_DIR=<prefix>: FFmpeg including the `ffmpeg` program is linked statically into the
//   binary (release builds, see packaging/Dockerfile)
fn main() {
    println!("cargo:rerun-if-env-changed=RSR_FFMPEG_DIR");
    println!("cargo:rustc-check-cfg=cfg(bundled_ffmpeg)");
    let mut include_paths = vec![];
    let bundled = std::env::var("RSR_FFMPEG_DIR").ok();
    if let Some(dir) = &bundled {
        println!("cargo:rustc-cfg=bundled_ffmpeg");
        println!("cargo:rustc-link-search=native={dir}/lib");
        // Dependents first: the linker resolves from left to right.
        for lib in [
            "fftools", "avdevice", "avfilter", "avformat", "avcodec", "swscale", "swresample", "avutil",
            "x264", "x265", "numa", "SvtAv1Enc", "vpx", "opus", "vpl", "stdc++",
        ] {
            println!("cargo:rustc-link-lib=static:-bundle={lib}");
        }
        for lib in ["libva-drm", "libdrm", "libpulse"] {
            pkg_config::Config::new().probe(lib).unwrap_or_else(|e| panic!("{lib} not found: {e}"));
        }
        println!("cargo:rustc-link-lib=m");
        include_paths.push(std::path::PathBuf::from(dir).join("include"));
    }
    let libs: &[&str] =
        if bundled.is_some() { &["libva"] } else { &["libavutil", "libavcodec", "libavformat", "libavfilter", "libva"] };
    for lib in libs {
        let l = pkg_config::Config::new().probe(lib).unwrap_or_else(|e| panic!("{lib} not found: {e}"));
        include_paths.extend(l.include_paths);
    }
    let mut b = bindgen::Builder::default()
        .header("ffi/wrapper.h")
        .allowlist_function("av_.*|avcodec_.*|avformat_.*|avfilter_.*|avio_.*|vaSyncSurface")
        .allowlist_type("AV.*|VA.*")
        .allowlist_var("AV_.*|AVERROR.*|AVIO_.*|AVFMT_.*|VA_STATUS_SUCCESS")
        .default_enum_style(bindgen::EnumVariation::Rust { non_exhaustive: false })
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));
    for p in include_paths {
        b = b.clang_arg(format!("-I{}", p.display()));
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("ffi.rs");
    b.generate().expect("bindgen failed").write_to_file(out).unwrap();
    println!("cargo:rerun-if-changed=ffi/wrapper.h");
}
