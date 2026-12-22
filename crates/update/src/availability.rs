use crate::{AppRelease, EngineRelease, StoredLatest};
use semver::Version;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppAvailability {
    None,
    CheckOnly {
        version: String,
        release_url: String,
    },
    Available {
        version: String,
        release_url: String,
        package: AppRelease,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineAvailability {
    None,
    Unavailable,
    External,
    Available {
        target: EngineRelease,
        release_url: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Availability {
    pub app: AppAvailability,
    pub engine: EngineAvailability,
}

impl Availability {
    pub fn app_version(&self) -> Option<&str> {
        match &self.app {
            AppAvailability::None => None,
            AppAvailability::CheckOnly { version, .. }
            | AppAvailability::Available { version, .. } => Some(version),
        }
    }

    pub fn engine_target(&self) -> Option<&EngineRelease> {
        match &self.engine {
            EngineAvailability::Available { target, .. } => Some(target),
            _ => None,
        }
    }
}

fn current_platform() -> &'static str {
    local_asr::engine::current_platform()
}

pub fn compute_availability(
    latest: Option<&StoredLatest>,
    installed_app: &Version,
    engine: &local_asr::engine::ActiveEngineStatus,
) -> Availability {
    if matches!(engine.source, local_asr::engine::EngineSource::External) {
        let app = match latest {
            None => AppAvailability::None,
            Some(latest) => match Version::parse(&latest.version) {
                Ok(version) if crate::is_newer(installed_app, &version) => {
                    if let Some(manifest) = &latest.manifest
                        && let Some(package) = manifest.platforms.get(current_platform())
                    {
                        AppAvailability::Available {
                            version: latest.version.clone(),
                            release_url: latest.release_url.clone(),
                            package: package.clone(),
                        }
                    } else {
                        AppAvailability::CheckOnly {
                            version: latest.version.clone(),
                            release_url: latest.release_url.clone(),
                        }
                    }
                }
                _ => AppAvailability::None,
            },
        };
        return Availability {
            app,
            engine: EngineAvailability::External,
        };
    }
    let Some(latest) = latest else {
        return Availability {
            app: AppAvailability::None,
            engine: EngineAvailability::None,
        };
    };
    let Ok(release_version) = Version::parse(&latest.version) else {
        return Availability {
            app: AppAvailability::None,
            engine: EngineAvailability::Unavailable,
        };
    };
    let app = if crate::is_newer(installed_app, &release_version) {
        if let Some(manifest) = &latest.manifest
            && let Some(package) = manifest.platforms.get(current_platform())
        {
            AppAvailability::Available {
                version: latest.version.clone(),
                release_url: latest.release_url.clone(),
                package: package.clone(),
            }
        } else {
            AppAvailability::CheckOnly {
                version: latest.version.clone(),
                release_url: latest.release_url.clone(),
            }
        }
    } else {
        AppAvailability::None
    };
    let engine_availability = if release_version < *installed_app {
        EngineAvailability::None
    } else {
        let Some(manifest) = &latest.manifest else {
            return Availability {
                app,
                engine: EngineAvailability::Unavailable,
            };
        };
        let Some(target) = manifest.engines.get(current_platform()) else {
            return Availability {
                app,
                engine: EngineAvailability::Unavailable,
            };
        };
        let minimum_ok = Version::parse(&target.min_app_version)
            .is_ok_and(|minimum| *installed_app >= minimum);
        if !minimum_ok {
            EngineAvailability::Unavailable
        } else {
            let Some(identity) = &engine.identity else {
                return Availability {
                    app,
                    engine: EngineAvailability::Unavailable,
                };
            };
            if identity.engine_id == target.engine_id {
                EngineAvailability::None
            } else {
                EngineAvailability::Available {
                    target: target.clone(),
                    release_url: latest.release_url.clone(),
                }
            }
        }
    };
    Availability {
        app,
        engine: engine_availability,
    }
}
