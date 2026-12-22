use crate::{Availability, EngineAvailability, UpdateManifest};
use semver::Version;
use std::{
    fs,
    io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
pub const STARTUP_CHECK_DELAY_SECS: u64 = 5;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredLatest {
    pub version: String,
    pub tag: String,
    pub release_url: String,
    #[serde(default)]
    pub manifest: Option<UpdateManifest>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LastCheckResult {
    Ok,
    Failed { message: String },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateState {
    pub schema: u32,
    pub last_checked_unix: Option<u64>,
    pub last_result: Option<LastCheckResult>,
    pub etag: Option<String>,
    pub latest: Option<StoredLatest>,
    pub notified_app_version: Option<String>,
    pub notified_engine_id: Option<String>,
    pub dismissed_app_version: Option<String>,
    pub dismissed_engine_id: Option<String>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            schema: 1,
            last_checked_unix: None,
            last_result: None,
            etag: None,
            latest: None,
            notified_app_version: None,
            notified_engine_id: None,
            dismissed_app_version: None,
            dismissed_engine_id: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateComponent {
    App,
    Engine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Banners {
    pub app: bool,
    pub engine: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingNotification {
    pub app_version: Option<String>,
    pub engine_version: Option<String>,
}

#[derive(Clone, Debug)]
pub struct StoredCheckOutcome {
    pub etag: Option<String>,
    pub latest: Option<StoredLatest>,
    pub failed_message: Option<String>,
}

#[derive(Clone, Debug)]
pub enum CheckOutcome {
    NotModified {
        at_unix: u64,
    },
    Updated {
        at_unix: u64,
        etag: Option<String>,
        latest: Option<StoredLatest>,
    },
    Failed {
        at_unix: u64,
        message: String,
    },
}

fn bounded_message(message: &str) -> String {
    let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 160 {
        collapsed
    } else {
        let mut value: String = collapsed.chars().take(159).collect();
        value.push('…');
        value
    }
}

fn platform() -> &'static str {
    local_asr::engine::current_platform()
}

fn latest_engine_id(latest: Option<&StoredLatest>) -> Option<&str> {
    latest?
        .manifest
        .as_ref()?
        .engines
        .get(platform())
        .map(|engine| engine.engine_id.as_str())
}

impl UpdateState {
    pub fn load(app_data: &Path) -> Self {
        let path = app_data.join("update-state.json");
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            return Self::default();
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > 4 * 1024 * 1024 {
            return Self::default();
        }
        let Ok(bytes) = fs::read(&path) else {
            return Self::default();
        };
        let Ok(state) = serde_json::from_slice::<Self>(&bytes) else {
            return Self::default();
        };
        if state.schema != 1 {
            return Self::default();
        }
        state
    }

    pub fn save(&self, app_data: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let mut temp = tempfile::NamedTempFile::new_in(app_data)?;
        std::io::Write::write_all(&mut temp, &bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(app_data.join("update-state.json"))
            .map_err(|error| error.error)?;
        Ok(())
    }

    pub fn apply_check(
        &mut self,
        outcome: &CheckOutcome,
        _installed_app: &Version,
        _engine: &local_asr::engine::ActiveEngineStatus,
    ) {
        match outcome {
            CheckOutcome::NotModified { at_unix } => {
                self.last_checked_unix = Some(*at_unix);
                self.last_result = Some(LastCheckResult::Ok);
            }
            CheckOutcome::Failed { at_unix, message } => {
                self.last_checked_unix = Some(*at_unix);
                self.last_result = Some(LastCheckResult::Failed {
                    message: bounded_message(message),
                });
            }
            CheckOutcome::Updated {
                at_unix,
                etag,
                latest,
            } => {
                self.last_checked_unix = Some(*at_unix);
                self.last_result = Some(LastCheckResult::Ok);
                let old_version = self.latest.as_ref().map(|latest| latest.version.as_str());
                let old_engine = latest_engine_id(self.latest.as_ref()).map(str::to_owned);
                self.etag = etag.clone();
                if latest.is_none() {
                    self.latest = None;
                    return;
                }
                let new_version = latest.as_ref().map(|latest| latest.version.as_str());
                if new_version != old_version {
                    self.notified_app_version = None;
                    self.dismissed_app_version = None;
                }
                let new_engine = latest_engine_id(latest.as_ref()).map(str::to_owned);
                if new_engine != old_engine && new_engine.is_some() {
                    self.notified_engine_id = None;
                    self.dismissed_engine_id = None;
                }
                self.latest = latest.clone();
            }
        }
    }

    pub fn dismiss(&mut self, component: UpdateComponent, key: &str) {
        match component {
            UpdateComponent::App => self.dismissed_app_version = Some(key.to_owned()),
            UpdateComponent::Engine => self.dismissed_engine_id = Some(key.to_owned()),
        }
    }

    pub fn banners(&self, availability: &Availability) -> Banners {
        let app = availability
            .app_version()
            .is_some_and(|version| self.dismissed_app_version.as_deref() != Some(version));
        let engine = availability
            .engine_target()
            .is_some_and(|target| self.dismissed_engine_id.as_deref() != Some(target.engine_id.as_str()));
        Banners { app, engine }
    }

    pub fn take_pending_notifications(&mut self, availability: &Availability) -> Option<PendingNotification> {
        let app_version = availability.app_version().and_then(|version| {
            if self.notified_app_version.as_deref() == Some(version) {
                None
            } else {
                self.notified_app_version = Some(version.to_owned());
                Some(version.to_owned())
            }
        });
        let engine_version = match &availability.engine {
            EngineAvailability::Available { target, .. } => {
                if self.notified_engine_id.as_deref() == Some(target.engine_id.as_str()) {
                    None
                } else {
                    self.notified_engine_id = Some(target.engine_id.clone());
                    Some(target.version.clone())
                }
            }
            _ => None,
        };
        if app_version.is_none() && engine_version.is_none() {
            None
        } else {
            Some(PendingNotification {
                app_version,
                engine_version,
            })
        }
    }

    pub fn next_check_delay(&self, automatic: bool, now_unix: u64) -> Option<Duration> {
        if !automatic {
            return None;
        }
        let Some(last) = self.last_checked_unix else {
            return Some(Duration::ZERO);
        };
        if last == 0 {
            return Some(Duration::ZERO);
        }
        let due = last.saturating_add(CHECK_INTERVAL_SECS);
        if now_unix >= due {
            Some(Duration::ZERO)
        } else {
            Some(Duration::from_secs(due - now_unix))
        }
    }
}

pub fn run_check(
    client: &crate::ReleaseClient,
    state: &UpdateState,
    installed_app: &Version,
    now_unix: u64,
) -> CheckOutcome {
    let release = match client.fetch_latest(state.etag.as_deref()) {
        Ok(crate::LatestFetch::NotModified) => {
            return CheckOutcome::NotModified { at_unix: now_unix };
        }
        Ok(crate::LatestFetch::Release { etag, release }) => (etag, release),
        Err(error) => {
            return CheckOutcome::Failed {
                at_unix: now_unix,
                message: error.user_message(),
            };
        }
    };
    let (etag, release) = release;
    let Ok(version) = Version::parse(&release.version) else {
        return CheckOutcome::Failed {
            at_unix: now_unix,
            message: "The update release version is invalid.".into(),
        };
    };
    if !crate::is_newer(installed_app, &version) {
        return CheckOutcome::Updated {
            at_unix: now_unix,
            etag,
            latest: None,
        };
    }
    let manifest = match client.fetch_manifest(&release) {
        Ok(Some(manifest)) => Some(manifest),
        Ok(None) | Err(_) => None,
    };
    CheckOutcome::Updated {
        at_unix: now_unix,
        etag,
        latest: Some(StoredLatest {
            version: release.version,
            tag: release.tag,
            release_url: release.release_url,
            manifest,
        }),
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}
