#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    match app::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Utterlane: {error}");
            #[cfg(all(windows, not(debug_assertions)))]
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
mod models;
mod preferences;
mod surfaces;
mod workspace;
