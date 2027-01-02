//! Icon, version and manifest of the Windows program. host/win/tinydroid.o is made from tinydroid.rc by
//! `zig rc /:auto-includes none /:output-format coff /:target x64 tinydroid.rc tinydroid.o`.
//! And with TINYDROID_OWN=<file.zip> those parts of the image that belong to this very version: see `own.rs`.
fn main() {
    println!("cargo:rerun-if-changed=win/tinydroid.o");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        let win = format!("{}/win", std::env::var("CARGO_MANIFEST_DIR").unwrap());
        // On Windows itself gcc links a manifest of its own, puts it in front, and Windows sees nothing else: no icon and no version. It joins the two only
        // if ours comes from windres, which every gcc there has beside it.
        let own = format!("{}/tinydroid.o", std::env::var("OUT_DIR").unwrap());
        let here = std::env::var("HOST").is_ok_and(|h| h.contains("windows")) && std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "gnu");
        let made = here && std::process::Command::new("windres").args(["tinydroid.rc", "-O", "coff", "-o", &own]).current_dir(&win).status().is_ok_and(|s| s.success());
        for f in ["rc", "ico", "manifest"] { println!("cargo:rerun-if-changed=win/tinydroid.{f}"); }
        println!("cargo:rustc-link-arg-bins={}", if made { own } else { format!("{win}/tinydroid.o") });
    }
    println!("cargo:rerun-if-changed=src/camera/mac_av.m");
    println!("cargo:rerun-if-changed=src/movie.m");
    println!("cargo:rerun-if-changed=src/mic/mac_mic.m");
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let mut b = cc::Build::new();
        b.file("src/camera/mac_av.m").file("src/mic/mac_mic.m").file("src/movie.m").flag("-fobjc-arc").flag("-fblocks").opt_level(2);
        b.compile("td_cam_mac");
        for fw in ["AVFoundation", "AudioToolbox", "CoreAudio", "CoreGraphics", "CoreMedia", "CoreVideo", "Foundation", "VideoToolbox"] {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }
    println!("cargo:rerun-if-env-changed=TINYDROID_OWN");
    let own = std::env::var("TINYDROID_OWN").unwrap_or_default();
    if !own.is_empty() { println!("cargo:rerun-if-changed={own}"); }
    let b = if own.is_empty() { vec![] } else { std::fs::read(&own).expect("TINYDROID_OWN") };
    std::fs::write(format!("{}/own.zip", std::env::var("OUT_DIR").unwrap()), b).unwrap();
}
