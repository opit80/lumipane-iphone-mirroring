//! Copy the FFmpeg DLLs (LGPL shared build) next to the executable so it runs
//! without touching PATH.

use std::path::{Path, PathBuf};

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resources();
        copy_ffmpeg_dlls();
    }
}

/// Icon (resource 1, also used as the window icon), the version info shown
/// in Explorer's file properties, and the manifest.
fn embed_resources() {
    let icon = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../packaging/lumipane.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let manifest = icon.with_file_name("Lumipane.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let mut res = winresource::WindowsResource::new();
    res.set_icon_with_id(icon.to_str().unwrap(), "1")
        .set_manifest_file(manifest.to_str().unwrap())
        .set("ProductName", "Lumipane")
        .set("FileDescription", "Lumipane")
        .set("CompanyName", "opit80")
        .set("LegalCopyright", "Copyright (c) 2026 AnasSAV (Mirrorly), opit80 (Lumipane). MIT License.")
        .set("OriginalFilename", "Lumipane.exe");
    if let Err(e) = res.compile() {
        println!("cargo:warning=could not embed the icon/version resource: {e}");
    }
}

fn copy_ffmpeg_dlls() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    // A new pinned build keeps its files' original dates, which can be older
    // than the last build: the pin file says when it changed.
    let pin = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../packaging/ffmpeg.txt");
    println!("cargo:rerun-if-changed={}", pin.display());
    let Ok(ffmpeg) = std::env::var("FFMPEG_DIR") else {
        println!("cargo:warning=FFMPEG_DIR not set; FFmpeg DLLs not copied");
        return;
    };
    let bin = PathBuf::from(ffmpeg).join("bin");
    // OUT_DIR is target/<profile>/build/app-<hash>/out, or since Cargo 1.100
    // target/<profile>/build/app/<hash>/out: go up to `build`, however deep.
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let build = out.ancestors().find(|d| d.file_name().is_some_and(|n| n == "build"));
    let Some(profile_dir) = build.and_then(Path::parent) else {
        println!("cargo:warning=no build folder above {}; FFmpeg DLLs not copied", out.display());
        return;
    };
    let Ok(entries) = std::fs::read_dir(&bin) else {
        println!("cargo:warning=no FFmpeg bin dir at {}", bin.display());
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")) {
            let dst = profile_dir.join(p.file_name().unwrap());
            // Same size is not the same build: compare the bytes.
            let stale = match (std::fs::read(&dst), std::fs::read(&p)) {
                (Ok(old), Ok(new)) => old != new,
                _ => true,
            };
            if stale {
                let _ = std::fs::copy(&p, &dst);
            }
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
}
