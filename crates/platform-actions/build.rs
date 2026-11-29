use std::{env, path::PathBuf, process::Command};

// A small Objective-C bridge uses the macOS SDK's notification completion blocks. Other targets need no native compiler for this adapter.
fn main() {
    println!("cargo:rerun-if-changed=src/reminders/macos.m");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        arch => panic!("unsupported macOS target: {arch}"),
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let obj = out.join("reminders.o");
    let archive = out.join("libutterlane_reminders.a");
    let mut cc = Command::new("xcrun");
    cc.args([
        "--sdk",
        "macosx",
        "clang",
        "-arch",
        arch,
        "-fobjc-arc",
        "-fblocks",
        "-c",
        "src/reminders/macos.m",
        "-o",
    ])
    .arg(&obj);
    assert!(
        cc.status().expect("macOS SDK clang").success(),
        "could not compile the macOS notification bridge"
    );
    assert!(
        Command::new("xcrun")
            .args(["--sdk", "macosx", "ar", "rcs"])
            .arg(archive)
            .arg(obj)
            .status()
            .expect("macOS SDK ar")
            .success()
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=utterlane_reminders");
    println!("cargo:rustc-link-lib=framework=UserNotifications");
    println!("cargo:rustc-link-lib=framework=Foundation");
}
