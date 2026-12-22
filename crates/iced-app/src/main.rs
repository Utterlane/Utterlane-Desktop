#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    match app::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Utterlane: {error}");
            #[cfg(windows)]
            rfd::MessageDialog::new()
                .set_title("Utterlane could not start")
                .set_description(error.to_string())
                .show();
            std::process::ExitCode::FAILURE
        }
    }
}

mod app;
mod caption;
mod launch;
mod message_menu;
mod model_card;
mod models;
mod preferences;
mod progress;
mod surfaces;
mod update_center;
mod update_center_view;
mod update_runtime;
mod update_startup;
mod workspace;
