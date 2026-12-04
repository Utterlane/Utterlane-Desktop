// SPDX-License-Identifier: Apache-2.0
#[cfg(not(target_os = "linux"))]
compile_error!("The Utterlane wlroots HUD requires a Linux Wayland target");

#[cfg(target_os = "linux")]
mod surface;
#[cfg(target_os = "linux")]
mod wayland;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match surface::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => {
            // An error may originate at an IPC boundary. Never print its payload.
            eprintln!("Utterlane wlroots HUD could not open a verified layer surface.");
            std::process::ExitCode::FAILURE
        }
    }
}
