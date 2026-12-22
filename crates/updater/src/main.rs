use std::{ffi::OsString, process::ExitCode};

fn main() -> ExitCode {
    let config = match utterlane_updater::parse_args(std::env::args_os().skip(1)) {
        Ok(config) => config,
        Err(_) => return ExitCode::from(2),
    };
    match utterlane_updater::run(&config) {
        utterlane_updater::HelperOutcome::Updated => ExitCode::SUCCESS,
        utterlane_updater::HelperOutcome::RolledBack | utterlane_updater::HelperOutcome::Aborted => {
            ExitCode::from(1)
        }
    }
}
