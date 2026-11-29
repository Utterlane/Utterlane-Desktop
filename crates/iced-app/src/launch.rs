use std::{ffi::OsString, io, path::PathBuf};

#[derive(Clone, Debug)]
pub struct Options {
    pub root: Option<PathBuf>,
    pub tray: bool,
    pub shortcuts: bool,
    pub help: bool,
}

impl Options {
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> io::Result<Self> {
        let mut options = Self {
            root: None,
            tray: true,
            shortcuts: true,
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
