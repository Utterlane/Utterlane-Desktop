use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendFallback {
    DevelopmentBuild,
    UnsupportedLayout,
    MissingPackageManifest,
    MissingHelper,
    ReadOnlyInstall,
    InsufficientSpace,
    UnsupportedInstaller,
    Unavailable(String),
}

impl BackendFallback {
    pub fn message(&self) -> String {
        match self {
            Self::DevelopmentBuild => {
                "This development build cannot install updates in place. View the release page instead."
                    .into()
            }
            Self::UnsupportedLayout => {
                "This installation layout cannot be updated in place. View the release page instead."
                    .into()
            }
            Self::MissingPackageManifest => {
                "The package manifest is missing, so this installation cannot be updated in place."
                    .into()
            }
            Self::MissingHelper => {
                "The update helper is missing from this installation. View the release page instead."
                    .into()
            }
            Self::ReadOnlyInstall => {
                "The installation folder is read-only. View the release page instead.".into()
            }
            Self::InsufficientSpace => {
                "There is not enough free space for this update. View the release page instead.".into()
            }
            Self::UnsupportedInstaller => {
                "The declared installer backend is not available. View the release page instead."
                    .into()
            }
            Self::Unavailable(detail) => {
                format!("This installation cannot be updated in place. {detail}")
            }
        }
    }
}

#[derive(Debug)]
pub enum UpdateError {
    Io(std::io::Error),
    Network(String),
    RateLimited,
    HttpStatus(u16),
    TooLarge,
    Invalid(String),
    InsecureOrigin(String),
    Verification(String),
    Cancelled,
    Archive(String),
    Ineligible(BackendFallback),
    Helper(String),
}

impl UpdateError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    pub fn user_message(&self) -> String {
        let message = match self {
            Self::Io(_) => "The update could not be read or saved.".into(),
            Self::Network(_) => "Could not reach GitHub Releases to check for updates.".into(),
            Self::RateLimited => "GitHub rate limit reached; try again later.".into(),
            Self::HttpStatus(code) => format!("GitHub returned HTTP {code}."),
            Self::TooLarge => "The update response was too large.".into(),
            Self::Invalid(detail) | Self::Verification(detail) | Self::Archive(detail) => {
                if detail.trim().is_empty() {
                    "The update metadata could not be verified.".into()
                } else {
                    detail.trim().to_owned()
                }
            }
            Self::InsecureOrigin(_) => {
                "The update link did not use an allowed GitHub origin.".into()
            }
            Self::Cancelled => "Update cancelled.".into(),
            Self::Ineligible(reason) => reason.message(),
            Self::Helper(detail) => {
                if detail.trim().is_empty() {
                    "The update helper could not be started.".into()
                } else {
                    detail.trim().to_owned()
                }
            }
        };
        bounded(&message, 160)
    }
}

fn bounded(message: &str, max: usize) -> String {
    let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.user_message())
    }
}

impl Clone for UpdateError {
    fn clone(&self) -> Self {
        match self {
            Self::Io(error) => Self::Io(std::io::Error::new(error.kind(), error.to_string())),
            Self::Network(value) => Self::Network(value.clone()),
            Self::RateLimited => Self::RateLimited,
            Self::HttpStatus(code) => Self::HttpStatus(*code),
            Self::TooLarge => Self::TooLarge,
            Self::Invalid(value) => Self::Invalid(value.clone()),
            Self::InsecureOrigin(value) => Self::InsecureOrigin(value.clone()),
            Self::Verification(value) => Self::Verification(value.clone()),
            Self::Cancelled => Self::Cancelled,
            Self::Archive(value) => Self::Archive(value.clone()),
            Self::Ineligible(reason) => Self::Ineligible(reason.clone()),
            Self::Helper(value) => Self::Helper(value.clone()),
        }
    }
}

impl std::error::Error for UpdateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for UpdateError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
