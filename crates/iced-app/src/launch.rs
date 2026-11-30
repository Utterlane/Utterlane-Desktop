use std::{ffi::OsString, io, path::PathBuf};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{set_system_startup, system_startup};

#[cfg(not(windows))]
pub fn system_startup() -> io::Result<bool> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "System startup registration is unavailable on this platform."))
}

#[cfg(not(windows))]
pub fn set_system_startup(_: bool) -> io::Result<bool> {
    system_startup()
}

#[derive(Clone, Debug)]
pub struct Options {
    pub root: Option<PathBuf>,
    pub tray: bool,
    pub shortcuts: bool,
    pub startup: bool,
    pub help: bool,
}

impl Options {
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> io::Result<Self> {
        let mut options = Self {
            root: None,
            tray: true,
            shortcuts: true,
            startup: false,
            help: false,
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--data-dir") => {
                    options.root = Some(
                        args.next()
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| io::Error::other("--data-dir requires a directory"))?
                            .into(),
                    )
                }
                Some("--no-tray") => options.tray = false,
                Some("--no-shortcuts") => options.shortcuts = false,
                Some("--startup") => options.startup = true,
                Some("--help" | "-h") => options.help = true,
                _ => {
                    return Err(io::Error::other(format!(
                        "Unknown argument: {}",
                        arg.to_string_lossy()
                    )));
                }
            }
        }
        Ok(options)
    }

    pub fn show_workspace(&self, tray_ready: bool) -> bool {
        !self.startup || !self.tray || !tray_ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_launch_keeps_the_workspace_in_the_tray_only_if_it_is_reachable() {
        let ordinary = Options::parse([]).unwrap();
        let login = Options::parse(["--startup"].map(Into::into)).unwrap();
        let isolated = Options::parse(["--startup", "--no-tray"].map(Into::into)).unwrap();
        assert!(ordinary.show_workspace(true));
        assert!(!login.show_workspace(true));
        assert!(login.show_workspace(false));
        assert!(isolated.show_workspace(true));
    }

    #[test]
    fn isolated_launch_disables_host_integrations_independently() {
        let args = Options::parse(
            ["--data-dir", "private test", "--no-tray", "--no-shortcuts"].map(Into::into),
        )
        .unwrap();
        assert_eq!(args.root, Some("private test".into()));
        assert!(!args.tray && !args.shortcuts);
        assert!(Options::parse(["--data-dir"].map(Into::into)).is_err());
        assert!(Options::parse(["--unknown"].map(Into::into)).is_err());
    }
}
