// SPDX-License-Identifier: Apache-2.0
use std::{env, path::PathBuf};

fn embed_windows_icon(binary: &str) {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let assets = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"))
        .join("../../assets/windows");
    let resource = assets.join("utterlane.rc");
    println!("cargo:rerun-if-changed={}", resource.display());
    println!("cargo:rerun-if-changed={}", assets.join("utterlane.ico").display());
    embed_resource::compile_for(resource, [binary], embed_resource::ParamsIncludeDirs([assets]))
        .manifest_required()
        .expect("embed Utterlane executable icon");
}
