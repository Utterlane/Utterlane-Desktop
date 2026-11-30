use std::{env, fs, path::PathBuf};

use image::{ExtendedColorType, codecs::ico::{IcoEncoder, IcoFrame}, imageops::FilterType};

fn main() {
    const LOGO: &str = "src/workspace/assets/utterlane-icon.png";
    println!("cargo:rerun-if-changed={LOGO}");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    let logo = image::open(LOGO).expect("decode Utterlane logo");
    let frames: Vec<_> = [16, 24, 32, 48, 64, 128, 256]
        .into_iter()
        .map(|size| {
            let rgba = logo.resize_exact(size, size, FilterType::Lanczos3).into_rgba8();
            IcoFrame::as_png(&rgba, size, size, ExtendedColorType::Rgba8)
                .expect("encode Utterlane icon frame")
        })
        .collect();
    let file = fs::File::create(out.join("utterlane.ico")).expect("create Windows icon");
    IcoEncoder::new(file).encode_images(&frames).expect("write Windows icon");

    // Resource 1 is also used by the Windows tray adapter; use the same licensed mark as the workspace sidebar.
    let script = out.join("utterlane.rc");
    fs::write(&script, "1 ICON \"utterlane.ico\"\n").expect("write Windows icon resource script");
    embed_resource::compile_for(script, ["utterlane"], embed_resource::NONE)
        .manifest_required()
        .expect("embed Windows launcher icon");
}
