//! Runtime helpers for update discovery, staging workers, release links and notification routing.

use crate::app::{Message, UpdateEvent};
use crate::update_center::CheckRequest;
use iced::Task;
use iced::futures::channel::mpsc as async_mpsc;
use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use update::{
    AppUpdateContext, AppUpdateProgress, BackendChoice, CancelToken, CheckOutcome,
    EngineUpdateContext, PreparedAppUpdate, ReleaseClient, StagedEngine, UpdateError,
    UpdateProgress, UpdateState,
};

pub(crate) const NOTIFICATION_UPDATE_SEQUENCE_BASE: u64 = 1 << 32;
const RELEASE_PREFIX: &str = "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/";

pub(crate) fn is_release_url(url: &str) -> bool {
    let Some(tag) = url.strip_prefix(RELEASE_PREFIX) else {
        return false;
    };
    !tag.is_empty()
        && !tag.contains(|ch: char| {
            ch.is_control() || ch.is_whitespace() || matches!(ch, '/' | '\\' | '?' | '#' | '%')
        })
        && update::parse_release_tag(tag).is_some()
}

pub(crate) fn release_url_for(version: &str) -> String {
    update::canonical_release_url(version)
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub(crate) fn is_update_notification(sequence: u64) -> bool {
    sequence >= NOTIFICATION_UPDATE_SEQUENCE_BASE
}

pub(crate) fn schedule_auto_check(delay: Duration) -> Task<Message> {
    Task::perform(
        async move {
            tokio::time::sleep(delay).await;
        },
        |()| Message::Update(UpdateEvent::AutoCheckDue),
    )
}

fn worker_failed(task: &str) -> UpdateError {
    UpdateError::Helper(format!("The {task} worker could not be started."))
}

pub(crate) fn start_check(
    request: CheckRequest,
    state: UpdateState,
    installed_version: semver::Version,
    started_unix: u64,
) -> Task<Message> {
    let (tx, rx) = async_mpsc::unbounded();
    let fallback = tx.clone();
    let request_for_failure = request.clone();
    let spawned = std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            let app_version = utterlane_desktop::PRODUCT_VERSION;
            let outcome = match ReleaseClient::github(app_version) {
                Ok(client) => update::run_check(&client, &state, &installed_version, started_unix),
                Err(error) => CheckOutcome::Failed {
                    at_unix: started_unix,
                    message: error.user_message(),
                },
            };
            let _ = tx.unbounded_send(UpdateEvent::CheckFinished { request, outcome });
        });
    if spawned.is_err() {
        let _ = fallback.unbounded_send(UpdateEvent::CheckFinished {
            request: request_for_failure,
            outcome: CheckOutcome::Failed {
                at_unix: started_unix,
                message: "The update check worker could not be started.".into(),
            },
        });
    }
    Task::run(rx, Message::Update)
}

pub(crate) fn selected_backend() -> update::PortableBackend {
    update::PortableBackend::system()
}

pub(crate) fn start_app_update(context: AppUpdateContext, cancel: CancelToken) -> Task<Message> {
    let (tx, rx) = async_mpsc::unbounded();
    let fallback = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("update-app-stage".into())
        .spawn(move || {
            let progress_tx = tx.clone();
            let mut progress = move |value: AppUpdateProgress| {
                let _ = progress_tx.unbounded_send(UpdateEvent::AppStageProgress(value));
            };
            let outcome = (|| -> Result<(PreparedAppUpdate, AppUpdateContext), UpdateError> {
                let installation =
                    update::detect_installation(&context.current_exe, &context.platform);
                let backend = selected_backend();
                match update::select_app_backend(&backend, &[], &installation, &context) {
                    BackendChoice::Fallback(reason) => Err(UpdateError::Ineligible(reason)),
                    BackendChoice::Backend(backend) => {
                        let client = ReleaseClient::github(utterlane_desktop::PRODUCT_VERSION)?;
                        let prepared = backend.prepare(
                            &context,
                            &installation,
                            &client,
                            &mut progress,
                            &cancel,
                        )?;
                        Ok((prepared, context))
                    }
                }
            })();
            let _ = tx.unbounded_send(UpdateEvent::AppStageFinished(outcome));
        });
    if spawned.is_err() {
        let _ = fallback.unbounded_send(UpdateEvent::AppStageFinished(Err(worker_failed(
            "application update",
        ))));
    }
    Task::run(rx, Message::Update)
}

pub(crate) fn start_engine_update(
    context: EngineUpdateContext,
    cancel: CancelToken,
) -> Task<Message> {
    let (tx, rx) = async_mpsc::unbounded();
    let fallback = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("update-engine-stage".into())
        .spawn(move || {
            let progress_tx = tx.clone();
            let mut progress = move |value: UpdateProgress| {
                let _ = progress_tx.unbounded_send(UpdateEvent::EngineStageProgress(value));
            };
            let outcome: Result<StagedEngine, UpdateError> = (|| {
                let client = ReleaseClient::github(utterlane_desktop::PRODUCT_VERSION)?;
                update::stage_engine_update(&client, &context, &mut progress, &cancel)
            })();
            let _ = tx.unbounded_send(UpdateEvent::EngineStageFinished(outcome));
        });
    if spawned.is_err() {
        let _ = fallback.unbounded_send(UpdateEvent::EngineStageFinished(Err(worker_failed(
            "engine update",
        ))));
    }
    Task::run(rx, Message::Update)
}

pub(crate) fn result_watch(root: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            for _ in 0..20 {
                if let Some(record) = update::take_result_record(&root) {
                    return Some(record);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            None
        },
        |record| Message::Update(UpdateEvent::ResultWatch(record)),
    )
}

#[cfg(test)]
static APP_ACTIVATE_FORCE_OK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn force_app_activate_ok(enabled: bool) {
    APP_ACTIVATE_FORCE_OK.store(enabled, std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn activate_app_update(
    prepared: &PreparedAppUpdate,
    context: &AppUpdateContext,
) -> Result<(), UpdateError> {
    #[cfg(test)]
    if APP_ACTIVATE_FORCE_OK.load(std::sync::atomic::Ordering::SeqCst) {
        return Ok(());
    }
    if prepared.backend() != "portable" {
        return Err(UpdateError::Ineligible(
            update::BackendFallback::UnsupportedInstaller,
        ));
    }
    use update::AppUpdateBackend;
    selected_backend().activate(prepared, context)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_url_allowlist_accepts_only_canonical_repository_release_tags() {
        assert!(is_release_url(
            "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0"
        ));
        assert_eq!(
            release_url_for("0.51.0"),
            "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0"
        );
        for bad in [
            "http://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0",
            "https://example.invalid/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0",
            "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0?x=1",
            "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0\n",
            "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0-rc.1",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!is_release_url(bad), "{bad:?}");
        }
    }

    #[test]
    fn update_notification_sequences_are_disjoint_from_reminder_sequences() {
        assert!(NOTIFICATION_UPDATE_SEQUENCE_BASE > u32::MAX as u64);
        assert!(!is_update_notification(1));
        assert!(!is_update_notification(u32::MAX as u64));
        assert!(is_update_notification(NOTIFICATION_UPDATE_SEQUENCE_BASE));
        assert!(is_update_notification(NOTIFICATION_UPDATE_SEQUENCE_BASE + 1));
        assert!(now_unix() > 0);
    }

    #[test]
    fn fixture_activation_fails_cleanly_instead_of_panicking() {
        let context = AppUpdateContext {
            app_data: PathBuf::from("C:/Data"),
            current_exe: PathBuf::from("C:/Apps/Utterlane/utterlane.exe"),
            launch_args: Vec::new(),
            parent_pid: 1,
            installed_version: semver::Version::new(0, 50, 0),
            target_version: semver::Version::new(0, 51, 0),
            platform: local_asr::engine::current_platform().into(),
            release_url: release_url_for("0.51.0"),
            manifest: update::UpdateManifest {
                schema: 1,
                version: "0.51.0".into(),
                tag: "v0.51.0".into(),
                release_url: release_url_for("0.51.0"),
                platforms: std::collections::BTreeMap::new(),
                engines: std::collections::BTreeMap::new(),
            },
        };
        let prepared = PreparedAppUpdate::fixture("portable", "0.50.0", "0.51.0", ());
        assert!(activate_app_update(&prepared, &context).is_err());
        let unknown = PreparedAppUpdate::fixture("installer", "0.50.0", "0.51.0", ());
        assert!(matches!(
            activate_app_update(&unknown, &context),
            Err(UpdateError::Ineligible(update::BackendFallback::UnsupportedInstaller))
        ));
    }
}
