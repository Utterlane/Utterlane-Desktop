use std::{env, path::PathBuf, process::Command};

// The bridges use the macOS SDK's notification and hotkey APIs. Other targets need no native compiler for this adapter.
fn main() {
    let bridges = [
        ("src/reminders/macos.m", "reminders.o"),
        ("src/mac/hotkeys.m", "hotkeys.o"),
        ("src/mac/panel/display_link.m", "hud_display_link.o"),
    ];
    for (source, _) in bridges {
        println!("cargo:rerun-if-changed={source}");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        arch => panic!("unsupported macOS target: {arch}"),
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let archive = out.join("libutterlane_reminders.a");
    for (source, object) in bridges {
        let compiled = Command::new("xcrun")
            .args(["--sdk", "macosx", "clang", "-arch", arch, "-fobjc-arc", "-fblocks", "-c", source, "-o"])
            .arg(out.join(object))
            .status()
            .expect("macOS SDK clang");
        assert!(compiled.success(), "could not compile {source}");
    }
    assert!(
        Command::new("xcrun")
            .args(["--sdk", "macosx", "ar", "rcs"])
            .arg(archive)
            .args(bridges.map(|(_, object)| out.join(object)))
            .status()
            .expect("macOS SDK ar")
            .success()
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=utterlane_reminders");
    println!("cargo:rustc-link-lib=framework=UserNotifications");
    println!("cargo:rustc-link-lib=framework=Foundation");
    println!("cargo:rustc-link-lib=framework=Carbon");
    println!("cargo:rustc-link-lib=framework=AppKit");
    println!("cargo:rustc-link-lib=framework=CoreVideo");
    println!("cargo:rustc-link-lib=framework=CoreGraphics");
}
