//! Pure update-center state machine. All network, staging, installation and window effects are returned to the host.

use local_asr::engine::{ActiveEngineStatus, EngineSource};
use semver::Version;
use std::{
    ffi::OsString,
    path::PathBuf,
    time::Duration,
};
use update::{
    AppAvailability, AppRelease, AppUpdateContext, Availability, CancelToken, CheckOutcome,
    DataMigration, EngineAvailability, EngineUpdateContext, PendingNotification,
    PreparedAppUpdate, StagedEngine, UpdateError, UpdateProgress, UpdateState,
};
pub use update::UpdateComponent;
use utterlane_controller::service::{EngineOperationError, EngineSummary, UpdateReadiness};

const APP_UPDATE_EFFECT: &str =
    "Utterlane will quit, replace its files in the current folder and restart.";
const ENGINE_UPDATE_EFFECT: &str =
    "Active recording, import, finalization and speaker work must be idle. The engine will restart on its next use, and the bundled engine remains available as a fallback.";
const BACKUP_STATEMENT: &str =
    "Affected settings, models, vocabulary, transcripts or history will be backed up and the original data preserved.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateConfirmation {
    pub component: UpdateComponent,
    pub current_version: String,
    pub target_version: String,
    pub download_bytes: Option<u64>,
    pub effect: &'static str,
    pub migrations: Vec<DataMigration>,
    pub release_url: String,
}

impl UpdateConfirmation {
    pub fn backup_statement(&self) -> Option<&'static str> {
        (!self.migrations.is_empty()).then_some(BACKUP_STATEMENT)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineSourceLabel {
    Bundled,
    InstalledSeparately,
    External,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardStatus {
    UpToDate,
    UpdateAvailable { version: String, installable: bool },
    CheckOnly { version: String },
    Checking,
    LastChecked { at_unix: u64, failed: Option<String> },
    Downloading { bytes: u64, total: u64 },
    Verifying,
    Extracting,
    Probing,
    UpdateReady,
    Applying,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateAction {
    None,
    Check,
    Update,
    ViewRelease { url: String },
    RestartAndUpdate,
    CancelDownload,
    UseBundledEngine,
    OpenEngineSettings,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BannerDisplay {
    pub app_version: Option<String>,
    pub engine_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateView {
    pub app_version: String,
    pub app_status: CardStatus,
    pub app_action: UpdateAction,
    pub app_release_url: Option<String>,
    pub engine_version: String,
    pub engine_source: EngineSourceLabel,
    pub engine_status: CardStatus,
    pub engine_action: UpdateAction,
    pub engine_use_bundled: bool,
    pub engine_release_url: Option<String>,
    pub check_enabled: bool,
    pub checking: bool,
    pub automatic_checks: bool,
    pub native_notifications: bool,
    pub update_disabled_reason: Option<String>,
    pub confirmation: Option<UpdateConfirmation>,
    pub banners: BannerDisplay,
}

impl Default for UpdateView {
    fn default() -> Self {
        Self {
            app_version: String::new(),
            app_status: CardStatus::LastChecked {
                at_unix: 0,
                failed: None,
            },
            app_action: UpdateAction::None,
            app_release_url: None,
            engine_version: String::new(),
            engine_source: EngineSourceLabel::Bundled,
            engine_status: CardStatus::LastChecked {
                at_unix: 0,
                failed: None,
            },
            engine_action: UpdateAction::None,
            engine_use_bundled: false,
            engine_release_url: None,
            check_enabled: false,
            checking: false,
            automatic_checks: true,
            native_notifications: true,
            update_disabled_reason: None,
            confirmation: None,
            banners: BannerDisplay::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateUserAction {
    CheckNow,
    RequestUpdate(UpdateComponent),
    SetAutomaticChecks(bool),
    SetNativeNotifications(bool),
    Confirm,
    CancelConfirmation,
    CancelDownload,
    RestartAndUpdate,
    DismissBanner(UpdateComponent),
    ReviewUpdate,
    OpenRelease(String),
    UseBundledEngine,
    OpenEngineSettings,
}

pub enum Operation {
    Idle,
    Checking {
        request: CheckRequest,
    },
    Downloading {
        component: UpdateComponent,
        bytes: u64,
        total: u64,
        cancel: CancelToken,
    },
    Verifying(UpdateComponent),
    Extracting(UpdateComponent),
    Probing,
    UpdateReady {
        prepared: PreparedAppUpdate,
        context: AppUpdateContext,
    },
    InstallingEngine {
        request_id: u64,
        staged: StagedEngine,
    },
    SwitchingEngine {
        request_id: u64,
    },
    ApplyingApp {
        prepared: PreparedAppUpdate,
        context: AppUpdateContext,
    },
    Failed {
        component: UpdateComponent,
        message: String,
    },
}

#[derive(Clone, Debug)]
pub struct AppLaunchInfo {
    pub current_exe: PathBuf,
    pub launch_args: Vec<OsString>,
    pub parent_pid: u32,
    pub model: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRequest {
    pub id: u64,
    pub manual: bool,
    pub etag: Option<String>,
}

#[derive(Debug)]
pub enum UpdateEffect {
    SaveState,
    ScheduleAutoCheck(Duration),
    StartCheck(CheckRequest),
    Notify(PendingNotification),
    StartAppUpdate {
        context: AppUpdateContext,
        package: AppRelease,
    },
    StartEngineUpdate {
        context: EngineUpdateContext,
    },
    InstallEngine {
        request_id: u64,
        staged_root: PathBuf,
        identity: local_asr::engine::EngineIdentity,
        migrations: Vec<DataMigration>,
    },
    ApplyApp {
        prepared: PreparedAppUpdate,
        context: AppUpdateContext,
    },
    UseBundledEngine {
        request_id: u64,
    },
    OpenReleaseUrl(String),
    OpenEngineSettings,
}

pub struct UpdateCenter {
    root: PathBuf,
    state: UpdateState,
    version: Version,
    engine: ActiveEngineStatus,
    readiness: UpdateReadiness,
    automatic_checks: bool,
    native_notifications: bool,
    launch: AppLaunchInfo,
    operation: Operation,
    confirmation: Option<UpdateConfirmation>,
    notice: Option<String>,
    check_id: u64,
    request_id: u64,
    /// Cached installation/backend eligibility for the release version in
    /// `availability`. It is computed at construction and on release or
    /// eligibility transitions, never during `view()` projection.
    app_eligibility: Option<(String, Result<(), update::BackendFallback>)>,
    #[cfg(test)]
    app_eligibility_override: Option<Result<(), update::BackendFallback>>,
    #[cfg(test)]
    app_eligibility_probe_count: usize,
}

fn bounded(message: &str, max: usize) -> String {
    let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(max.saturating_sub(1)).collect();
    out.push('.');
    out
}

impl UpdateCenter {
    pub fn new(
        root: PathBuf,
        installed_version: Version,
        engine: ActiveEngineStatus,
        readiness: UpdateReadiness,
        automatic_checks: bool,
        native_notifications: bool,
        launch: AppLaunchInfo,
    ) -> Self {
        let state = UpdateState::load(&root);
        let mut center = Self {
            root,
            state,
            version: installed_version,
            engine,
            readiness,
            automatic_checks,
            native_notifications,
            launch,
            operation: Operation::Idle,
            confirmation: None,
            notice: None,
            check_id: 0,
            request_id: 0,
            app_eligibility: None,
            #[cfg(test)]
            app_eligibility_override: None,
            #[cfg(test)]
            app_eligibility_probe_count: 0,
        };
        center.refresh_app_eligibility();
        center
    }

    fn availability(&self) -> Availability {
        update::compute_availability(self.state.latest.as_ref(), &self.version, &self.engine)
    }

    fn app_update_context(
        &self,
        version: &str,
        release_url: String,
        manifest: update::UpdateManifest,
    ) -> Option<AppUpdateContext> {
        let target_version = Version::parse(version).ok()?;
        Some(AppUpdateContext {
            app_data: self.root.clone(),
            current_exe: self.launch.current_exe.clone(),
            launch_args: self.launch.launch_args.clone(),
            parent_pid: self.launch.parent_pid,
            installed_version: self.version.clone(),
            target_version,
            platform: local_asr::engine::current_platform().to_owned(),
            release_url,
            manifest,
        })
    }

    /// Compute eligibility outside the render path for the current release
    /// state. Callers invoke this at startup, after checks, and on other
    /// relevant installation or release transitions.
    fn refresh_app_eligibility(&mut self) {
        let availability = self.availability();
        self.app_eligibility = match &availability.app {
            AppAvailability::Available {
                version,
                release_url,
                ..
            } => {
                let result = self.compute_app_eligibility(version, release_url);
                Some((version.clone(), result))
            }
            _ => None,
        };
    }

    /// Probe the same installation/backend selection the staging worker uses
    /// so the projected card never promises an in-place update that will be
    /// refused. Tests substitute the probe result and count probe invocations.
    fn compute_app_eligibility(
        &mut self,
        version: &str,
        release_url: &str,
    ) -> Result<(), update::BackendFallback> {
        #[cfg(test)]
        {
            self.app_eligibility_probe_count += 1;
            if let Some(result) = &self.app_eligibility_override {
                return result.clone();
            }
        }
        let Some(manifest) = self
            .state
            .latest
            .as_ref()
            .and_then(|latest| latest.manifest.clone())
        else {
            return Err(update::BackendFallback::UnsupportedLayout);
        };
        let Some(context) = self.app_update_context(version, release_url.to_owned(), manifest)
        else {
            return Err(update::BackendFallback::UnsupportedLayout);
        };
        let installation = update::detect_installation(&context.current_exe, &context.platform);
        let backend = update::PortableBackend::system();
        match update::select_app_backend(&backend, &[], &installation, &context) {
            update::BackendChoice::Backend(_) => Ok(()),
            update::BackendChoice::Fallback(reason) => Err(reason),
        }
    }

    /// Read the cached eligibility for the currently projected release state.
    /// This never touches the filesystem.
    fn app_update_eligibility(&self, availability: &Availability) -> Result<(), update::BackendFallback> {
        let AppAvailability::Available { version, .. } = &availability.app else {
            return Ok(());
        };
        match &self.app_eligibility {
            Some((cached_version, result)) if cached_version == version => result.clone(),
            _ => Err(update::BackendFallback::UnsupportedLayout),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_app_eligibility_for_test(
        &mut self,
        result: Result<(), update::BackendFallback>,
    ) {
        self.app_eligibility_override = Some(result);
        self.refresh_app_eligibility();
    }

    fn persist(&self) {
        let _ = self.state.save(&self.root);
    }

    fn engine_label(&self) -> EngineSourceLabel {
        match &self.engine.source {
            EngineSource::Bundled => EngineSourceLabel::Bundled,
            EngineSource::Managed { .. } => EngineSourceLabel::InstalledSeparately,
            EngineSource::External => EngineSourceLabel::External,
        }
    }

    fn engine_version_text(&self) -> String {
        self.engine
            .identity
            .as_ref()
            .map(|identity| identity.version.clone())
            .unwrap_or_else(|| "Version unavailable".to_owned())
    }

    pub fn installed_version(&self) -> &Version {
        &self.version
    }

    pub fn readiness(&self) -> UpdateReadiness {
        self.readiness
    }

    pub fn download_cancel(&self) -> Option<CancelToken> {
        match &self.operation {
            Operation::Downloading { cancel, .. } => Some(cancel.clone()),
            _ => None,
        }
    }

    pub fn set_model(&mut self, model: Option<PathBuf>) {
        self.launch.model = model;
    }

    pub fn set_readiness(&mut self, readiness: UpdateReadiness) -> Vec<UpdateEffect> {
        self.readiness = readiness;
        Vec::new()
    }

    pub fn set_engine_status(&mut self, engine: ActiveEngineStatus) -> Vec<UpdateEffect> {
        self.engine = engine;
        let availability = self.availability();
        if let Some(pending) = self.state.take_pending_notifications(&availability) {
            self.persist();
            vec![UpdateEffect::SaveState, UpdateEffect::Notify(pending)]
        } else {
            Vec::new()
        }
    }

    pub fn set_preferences(
        &mut self,
        automatic_checks: bool,
        native_notifications: bool,
        now_unix: u64,
    ) -> Vec<UpdateEffect> {
        let was_auto = self.automatic_checks;
        self.automatic_checks = automatic_checks;
        self.native_notifications = native_notifications;
        if automatic_checks && !was_auto
            && let Some(delay) = self.state.next_check_delay(true, now_unix)
        {
            return vec![UpdateEffect::ScheduleAutoCheck(delay)];
        }
        Vec::new()
    }

    pub fn startup_effects(&mut self, now_unix: u64) -> Vec<UpdateEffect> {
        if !self.automatic_checks {
            return Vec::new();
        }
        let delay = if self.state.last_checked_unix.is_none() {
            Duration::from_secs(update::STARTUP_CHECK_DELAY_SECS)
        } else {
            self.state.next_check_delay(true, now_unix).unwrap_or(Duration::ZERO)
        };
        vec![UpdateEffect::ScheduleAutoCheck(delay)]
    }

    pub fn begin_check(&mut self, manual: bool, now_unix: u64) -> Option<CheckRequest> {
        if !matches!(self.operation, Operation::Idle | Operation::Failed { .. })
            || self.confirmation.is_some()
        {
            return None;
        }
        if !manual
            && self.state.next_check_delay(self.automatic_checks, now_unix)
                != Some(Duration::ZERO)
        {
            return None;
        }
        self.check_id += 1;
        let request = CheckRequest {
            id: self.check_id,
            manual,
            etag: self.state.etag.clone(),
        };
        self.operation = Operation::Checking {
            request: request.clone(),
        };
        if manual {
            self.notice = None;
        }
        Some(request)
    }

    pub fn finish_check(
        &mut self,
        request: CheckRequest,
        outcome: CheckOutcome,
        now_unix: u64,
    ) -> Vec<UpdateEffect> {
        let current = match &self.operation {
            Operation::Checking { request: current } => current.id == request.id,
            _ => false,
        };
        if !current {
            return Vec::new();
        }
        self.operation = Operation::Idle;
        let failed_message = match &outcome {
            CheckOutcome::Failed { message, .. } => Some(bounded(message, 160)),
            _ => None,
        };
        self.state.apply_check(&outcome, &self.version, &self.engine);
        // A fresh check re-evaluates the current installation and release
        // state instead of preserving an older staging refusal.
        self.refresh_app_eligibility();
        if let Some(message) = failed_message {
            if request.manual {
                self.notice = Some(message);
            }
        } else {
            self.notice = None;
        }
        let availability = self.availability();
        let pending = self.state.take_pending_notifications(&availability);
        self.persist();
        let mut effects = vec![UpdateEffect::SaveState];
        if let Some(pending) = pending {
            effects.push(UpdateEffect::Notify(pending));
        }
        if let Some(delay) = self.state.next_check_delay(self.automatic_checks, now_unix) {
            effects.push(UpdateEffect::ScheduleAutoCheck(delay));
        }
        effects
    }

    pub fn handle(&mut self, action: UpdateUserAction, now_unix: u64) -> Vec<UpdateEffect> {
        match action {
            UpdateUserAction::CheckNow => {
                if let Some(request) = self.begin_check(true, now_unix) {
                    vec![UpdateEffect::StartCheck(request)]
                } else {
                    Vec::new()
                }
            }
            UpdateUserAction::RequestUpdate(component) => {
                if self.confirmation.is_some()
                    || self.readiness.busy
                    || !matches!(self.operation, Operation::Idle | Operation::Failed { .. })
                {
                    return Vec::new();
                }
                let availability = self.availability();
                match component {
                    UpdateComponent::App => {
                        if self.app_update_eligibility(&availability).is_err() {
                            return Vec::new();
                        }
                        if let AppAvailability::Available {
                            version,
                            release_url,
                            package,
                        } = availability.app
                        {
                            self.confirmation = Some(UpdateConfirmation {
                                component: UpdateComponent::App,
                                current_version: self.version.to_string(),
                                target_version: version,
                                download_bytes: Some(package.bytes),
                                effect: APP_UPDATE_EFFECT,
                                migrations: package.data_migrations.clone(),
                                release_url,
                            });
                        }
                    }
                    UpdateComponent::Engine => {
                        if matches!(self.engine.source, EngineSource::External) {
                            return Vec::new();
                        }
                        if let EngineAvailability::Available { target, release_url } =
                            availability.engine
                        {
                            self.confirmation = Some(UpdateConfirmation {
                                component: UpdateComponent::Engine,
                                current_version: self.engine_version_text(),
                                target_version: target.version.clone(),
                                download_bytes: Some(target.bytes),
                                effect: ENGINE_UPDATE_EFFECT,
                                migrations: target.data_migrations.clone(),
                                release_url,
                            });
                        }
                    }
                }
                Vec::new()
            }
            UpdateUserAction::CancelConfirmation => {
                self.confirmation = None;
                Vec::new()
            }
            UpdateUserAction::Confirm => self.confirm(),
            UpdateUserAction::CancelDownload => {
                if let Operation::Downloading { cancel, .. } = &self.operation {
                    cancel.cancel();
                }
                Vec::new()
            }
            UpdateUserAction::SetAutomaticChecks(enabled) => {
                self.set_preferences(enabled, self.native_notifications, now_unix)
            }
            UpdateUserAction::SetNativeNotifications(enabled) => {
                self.set_preferences(self.automatic_checks, enabled, now_unix)
            }
            UpdateUserAction::RestartAndUpdate => {
                if self.readiness.busy || !matches!(self.operation, Operation::UpdateReady { .. }) {
                    return Vec::new();
                }
                let Operation::UpdateReady { prepared, context } =
                    std::mem::replace(&mut self.operation, Operation::Idle)
                else {
                    unreachable!();
                };
                self.operation = Operation::ApplyingApp {
                    prepared: prepared.clone(),
                    context: context.clone(),
                };
                vec![UpdateEffect::ApplyApp { prepared, context }]
            }
            UpdateUserAction::DismissBanner(component) => {
                let availability = self.availability();
                let key = match component {
                    UpdateComponent::App => availability.app_version().map(str::to_owned),
                    UpdateComponent::Engine => availability
                        .engine_target()
                        .map(|target| target.engine_id.clone()),
                };
                let Some(key) = key else {
                    return Vec::new();
                };
                self.state.dismiss(component, &key);
                self.persist();
                vec![UpdateEffect::SaveState]
            }
            UpdateUserAction::ReviewUpdate => Vec::new(),
            UpdateUserAction::OpenRelease(url) => {
                let Some(latest) = self.state.latest.as_ref() else {
                    return Vec::new();
                };
                let candidate_version = latest.version.clone();
                if update::canonical_release_url(&candidate_version) != url {
                    return Vec::new();
                }
                let availability = self.availability();
                let matches_app = matches!(
                    &availability.app,
                    AppAvailability::Available { version, .. }
                        | AppAvailability::CheckOnly { version, .. }
                        if version == &candidate_version
                );
                let matches_engine = matches!(
                    &availability.engine,
                    EngineAvailability::Available { release_url, .. } if release_url == &url
                );
                if matches_app || matches_engine {
                    vec![UpdateEffect::OpenReleaseUrl(url)]
                } else {
                    Vec::new()
                }
            }
            UpdateUserAction::UseBundledEngine => {
                if !matches!(self.engine.source, EngineSource::Managed { .. })
                    || self.readiness.busy
                    || !matches!(self.operation, Operation::Idle)
                {
                    return Vec::new();
                }
                self.request_id += 1;
                let request_id = self.request_id;
                self.operation = Operation::SwitchingEngine { request_id };
                vec![UpdateEffect::UseBundledEngine { request_id }]
            }
            UpdateUserAction::OpenEngineSettings => vec![UpdateEffect::OpenEngineSettings],
        }
    }

    fn confirm(&mut self) -> Vec<UpdateEffect> {
        let Some(confirmation) = self.confirmation.take() else {
            return Vec::new();
        };
        if self.readiness.busy {
            self.notice = self
                .readiness
                .reason
                .map(|reason| reason.message().to_owned());
            return Vec::new();
        }
        if !matches!(self.operation, Operation::Idle | Operation::Failed { .. }) {
            self.notice = Some("An update is already in progress.".into());
            return Vec::new();
        }
        let availability = self.availability();
        match confirmation.component {
            UpdateComponent::App => {
                let AppAvailability::Available {
                    version,
                    release_url,
                    package,
                } = &availability.app
                else {
                    self.notice = Some("The update is no longer available.".into());
                    return Vec::new();
                };
                let (version, release_url, package) =
                    (version.clone(), release_url.clone(), package.clone());
                if version != confirmation.target_version {
                    self.notice = Some("The available update changed. Review it again.".into());
                    return Vec::new();
                }
                if let Err(reason) = self.app_update_eligibility(&availability) {
                    self.app_eligibility = Some((version, Err(reason.clone())));
                    self.notice = Some(bounded(&reason.message(), 160));
                    return Vec::new();
                }
                let Some(manifest) = self
                    .state
                    .latest
                    .as_ref()
                    .and_then(|latest| latest.manifest.clone())
                else {
                    self.notice = Some("The update metadata is no longer available.".into());
                    return Vec::new();
                };
                let Some(context) =
                    self.app_update_context(&version, release_url, manifest)
                else {
                    self.notice = Some("The update version is invalid.".into());
                    return Vec::new();
                };
                let total = package.bytes;
                self.operation = Operation::Downloading {
                    component: UpdateComponent::App,
                    bytes: 0,
                    total,
                    cancel: CancelToken::new(),
                };
                self.notice = None;
                vec![UpdateEffect::StartAppUpdate { context, package }]
            }
            UpdateComponent::Engine => {
                let EngineAvailability::Available { target, .. } = availability.engine
                else {
                    self.notice = Some("The update is no longer available.".into());
                    return Vec::new();
                };
                if target.version != confirmation.target_version {
                    self.notice = Some("The available update changed. Review it again.".into());
                    return Vec::new();
                }
                let Some(manifest) = self
                    .state
                    .latest
                    .as_ref()
                    .and_then(|latest| latest.manifest.clone())
                else {
                    self.notice = Some("The update metadata is no longer available.".into());
                    return Vec::new();
                };
                let context = EngineUpdateContext {
                    app_data: self.root.clone(),
                    installed_app_version: self.version.clone(),
                    platform: local_asr::engine::current_platform().to_owned(),
                    manifest,
                    model: self.launch.model.clone().filter(|path| path.is_file()),
                };
                let total = target.bytes;
                self.operation = Operation::Downloading {
                    component: UpdateComponent::Engine,
                    bytes: 0,
                    total,
                    cancel: CancelToken::new(),
                };
                self.notice = None;
                vec![UpdateEffect::StartEngineUpdate { context }]
            }
        }
    }

    pub fn download_progress(&mut self, component: UpdateComponent, bytes: u64, total: u64) {
        if let Operation::Downloading {
            component: active,
            bytes: current_bytes,
            total: current_total,
            ..
        } = &mut self.operation
            && *active == component
        {
            *current_bytes = bytes;
            *current_total = total;
        }
    }

    pub fn app_progress(&mut self, progress: update::AppUpdateProgress) {
        use update::AppUpdateProgress;
        match progress {
            AppUpdateProgress::Downloading { bytes, total } => {
                self.download_progress(UpdateComponent::App, bytes, total)
            }
            AppUpdateProgress::Verifying | AppUpdateProgress::VerifyingPayload => {
                if matches!(
                    self.operation,
                    Operation::Downloading {
                        component: UpdateComponent::App,
                        ..
                    } | Operation::Verifying(UpdateComponent::App)
                        | Operation::Extracting(UpdateComponent::App)
                ) {
                    self.operation = Operation::Verifying(UpdateComponent::App);
                }
            }
            AppUpdateProgress::Extracting => {
                if matches!(
                    self.operation,
                    Operation::Downloading {
                        component: UpdateComponent::App,
                        ..
                    } | Operation::Verifying(UpdateComponent::App)
                        | Operation::Extracting(UpdateComponent::App)
                ) {
                    self.operation = Operation::Extracting(UpdateComponent::App);
                }
            }
            AppUpdateProgress::Ready => {}
        }
    }

    pub fn engine_progress(&mut self, progress: update::UpdateProgress) {
        match progress {
            UpdateProgress::Downloading { bytes, total } => {
                self.download_progress(UpdateComponent::Engine, bytes, total)
            }
            UpdateProgress::Verifying | UpdateProgress::VerifyingPayload => {
                if matches!(
                    self.operation,
                    Operation::Downloading {
                        component: UpdateComponent::Engine,
                        ..
                    } | Operation::Verifying(UpdateComponent::Engine)
                        | Operation::Extracting(UpdateComponent::Engine)
                        | Operation::Probing
                ) {
                    self.operation = Operation::Verifying(UpdateComponent::Engine);
                }
            }
            UpdateProgress::Extracting => {
                if matches!(
                    self.operation,
                    Operation::Downloading {
                        component: UpdateComponent::Engine,
                        ..
                    } | Operation::Verifying(UpdateComponent::Engine)
                        | Operation::Extracting(UpdateComponent::Engine)
                ) {
                    self.operation = Operation::Extracting(UpdateComponent::Engine);
                }
            }
            UpdateProgress::Probing => {
                if matches!(
                    self.operation,
                    Operation::Downloading {
                        component: UpdateComponent::Engine,
                        ..
                    } | Operation::Verifying(UpdateComponent::Engine)
                        | Operation::Extracting(UpdateComponent::Engine)
                        | Operation::Probing
                ) {
                    self.operation = Operation::Probing;
                }
            }
            UpdateProgress::Ready => {}
        }
    }

    pub fn finish_app_staging(
        &mut self,
        result: Result<(PreparedAppUpdate, AppUpdateContext), UpdateError>,
        readiness: UpdateReadiness,
    ) -> Vec<UpdateEffect> {
        self.readiness = readiness;
        let active = matches!(
            self.operation,
            Operation::Downloading {
                component: UpdateComponent::App,
                ..
            } | Operation::Verifying(UpdateComponent::App)
                | Operation::Extracting(UpdateComponent::App)
        );
        if !active {
            return Vec::new();
        }
        match result {
            Err(error) if error.is_cancelled() => {
                self.operation = Operation::Idle;
                self.notice = None;
                Vec::new()
            }
            Err(UpdateError::Ineligible(reason)) => {
                let message = bounded(&reason.message(), 160);
                let version = self
                    .availability()
                    .app_version()
                    .map(str::to_owned)
                    .or_else(|| {
                        self.state
                            .latest
                            .as_ref()
                            .map(|latest| latest.version.clone())
                    })
                    .unwrap_or_default();
                self.app_eligibility = Some((version, Err(reason)));
                self.operation = Operation::Idle;
                self.notice = Some(message);
                Vec::new()
            }
            Err(error) => {
                let message = bounded(&error.user_message(), 160);
                self.operation = Operation::Failed {
                    component: UpdateComponent::App,
                    message: message.clone(),
                };
                self.notice = Some(message);
                Vec::new()
            }
            Ok((prepared, context)) => {
                self.notice = None;
                if readiness.busy {
                    self.operation = Operation::UpdateReady { prepared, context };
                    Vec::new()
                } else {
                    self.operation = Operation::ApplyingApp {
                        prepared: prepared.clone(),
                        context: context.clone(),
                    };
                    vec![UpdateEffect::ApplyApp { prepared, context }]
                }
            }
        }
    }

    pub fn finish_engine_staging(
        &mut self,
        result: Result<StagedEngine, UpdateError>,
    ) -> Vec<UpdateEffect> {
        let active = matches!(
            self.operation,
            Operation::Downloading {
                component: UpdateComponent::Engine,
                ..
            } | Operation::Verifying(UpdateComponent::Engine)
                | Operation::Extracting(UpdateComponent::Engine)
                | Operation::Probing
        );
        if !active {
            return Vec::new();
        }
        match result {
            Err(error) if error.is_cancelled() => {
                self.operation = Operation::Idle;
                self.notice = None;
                Vec::new()
            }
            Err(error) => {
                let message = bounded(&error.user_message(), 160);
                self.operation = Operation::Failed {
                    component: UpdateComponent::Engine,
                    message: message.clone(),
                };
                self.notice = Some(message);
                Vec::new()
            }
            Ok(staged) => {
                self.notice = None;
                self.request_id += 1;
                let request_id = self.request_id;
                let migrations = self
                    .availability()
                    .engine_target()
                    .map(|target| target.data_migrations.clone())
                    .unwrap_or_default();
                let effect = UpdateEffect::InstallEngine {
                    request_id,
                    staged_root: staged.root.clone(),
                    identity: staged.identity.clone(),
                    migrations,
                };
                self.operation = Operation::InstallingEngine {
                    request_id,
                    staged,
                };
                vec![effect]
            }
        }
    }

    pub fn engine_install_finished(
        &mut self,
        request_id: u64,
        result: Result<EngineSummary, EngineOperationError>,
    ) -> Vec<UpdateEffect> {
        let matches_request = match &self.operation {
            Operation::InstallingEngine { request_id: active, .. }
            | Operation::SwitchingEngine { request_id: active } => *active == request_id,
            _ => false,
        };
        if !matches_request {
            return Vec::new();
        }
        self.operation = Operation::Idle;
        match result {
            Ok(summary) => {
                self.engine = summary.status;
                self.notice = None;
                let availability = self.availability();
                if let Some(pending) = self.state.take_pending_notifications(&availability) {
                    self.persist();
                    vec![UpdateEffect::SaveState, UpdateEffect::Notify(pending)]
                } else {
                    Vec::new()
                }
            }
            Err(EngineOperationError::Busy(reason)) => {
                self.notice = Some(bounded(reason.message(), 160));
                Vec::new()
            }
            Err(EngineOperationError::Failed(message)) => {
                let message = bounded(&message, 160);
                self.operation = Operation::Failed {
                    component: UpdateComponent::Engine,
                    message: message.clone(),
                };
                self.notice = Some(message);
                Vec::new()
            }
        }
    }

    pub fn apply_failed(&mut self, message: String) {
        let message = bounded(&message, 160);
        self.operation = Operation::Failed {
            component: UpdateComponent::App,
            message: message.clone(),
        };
        self.notice = Some(message);
    }

    pub fn notification_result(
        &mut self,
        _sequence: u64,
        _outcome: platform_actions::reminders::Outcome,
    ) {
    }

    pub fn state(&self) -> &UpdateState {
        &self.state
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn view(&self) -> UpdateView {
        let availability = self.availability();
        let last_failed = match &self.state.last_result {
            Some(update::LastCheckResult::Failed { message }) => Some(message.clone()),
            _ => None,
        };
        let last_checked = self.state.last_checked_unix;
        let quiet_status = || match (&last_failed, last_checked) {
            (Some(message), at) => CardStatus::LastChecked {
                at_unix: at.unwrap_or(0),
                failed: Some(message.clone()),
            },
            (None, Some(_)) => CardStatus::UpToDate,
            (None, None) => CardStatus::LastChecked {
                at_unix: 0,
                failed: None,
            },
        };
        let app_eligible = match &availability.app {
            AppAvailability::Available { .. } => {
                if matches!(
                    self.operation,
                    Operation::Downloading { component: UpdateComponent::App, .. }
                        | Operation::Verifying(UpdateComponent::App)
                        | Operation::Extracting(UpdateComponent::App)
                        | Operation::UpdateReady { .. }
                        | Operation::ApplyingApp { .. }
                ) {
                    // The staging worker already admitted this install; live
                    // progress and failure transitions retain their own state.
                    true
                } else {
                    self.app_update_eligibility(&availability).is_ok()
                }
            }
            _ => false,
        };
        let mut app_status = match &availability.app {
            AppAvailability::Available { version, .. } if app_eligible => {
                CardStatus::UpdateAvailable {
                    version: version.clone(),
                    installable: true,
                }
            }
            AppAvailability::Available { version, .. } => CardStatus::CheckOnly {
                version: version.clone(),
            },
            AppAvailability::CheckOnly { version, .. } => CardStatus::CheckOnly {
                version: version.clone(),
            },
            AppAvailability::None => quiet_status(),
        };
        let mut engine_status = match &availability.engine {
            EngineAvailability::Available { target, .. } => CardStatus::UpdateAvailable {
                version: target.version.clone(),
                installable: true,
            },
            EngineAvailability::Unavailable => {
                CardStatus::Failed("Engine updates are unavailable for this release.".into())
            }
            EngineAvailability::External | EngineAvailability::None => quiet_status(),
        };
        let external = matches!(self.engine.source, EngineSource::External);
        let app_base = match &availability.app {
            AppAvailability::Available { .. } if app_eligible => UpdateAction::Update,
            AppAvailability::Available { version, .. }
            | AppAvailability::CheckOnly { version, .. } => UpdateAction::ViewRelease {
                url: update::canonical_release_url(version),
            },
            AppAvailability::None => UpdateAction::None,
        };
        let engine_base = if external {
            UpdateAction::OpenEngineSettings
        } else {
            match &availability.engine {
                EngineAvailability::Available { .. } => UpdateAction::Update,
                _ => UpdateAction::None,
            }
        };
        let engine_other = if external {
            UpdateAction::OpenEngineSettings
        } else {
            UpdateAction::None
        };
        let (app_action, engine_action) = match &self.operation {
            Operation::Idle | Operation::Failed { .. } => (app_base, engine_base),
            Operation::Checking { .. } => (UpdateAction::None, engine_other),
            Operation::Downloading {
                component: UpdateComponent::App,
                ..
            } => (UpdateAction::CancelDownload, engine_other),
            Operation::Downloading {
                component: UpdateComponent::Engine,
                ..
            } => (UpdateAction::None, UpdateAction::CancelDownload),
            Operation::Verifying(UpdateComponent::App)
            | Operation::Extracting(UpdateComponent::App)
            | Operation::ApplyingApp { .. } => (UpdateAction::None, engine_other),
            Operation::Verifying(UpdateComponent::Engine)
            | Operation::Extracting(UpdateComponent::Engine)
            | Operation::Probing
            | Operation::InstallingEngine { .. }
            | Operation::SwitchingEngine { .. } => (UpdateAction::None, engine_other),
            Operation::UpdateReady { .. } => (UpdateAction::RestartAndUpdate, engine_other),
        };
        match &self.operation {
            Operation::Checking { .. } => {
                app_status = CardStatus::Checking;
                engine_status = CardStatus::Checking;
            }
            Operation::Downloading {
                component: UpdateComponent::App,
                bytes,
                total,
                ..
            } => {
                app_status = CardStatus::Downloading {
                    bytes: *bytes,
                    total: *total,
                };
            }
            Operation::Downloading {
                component: UpdateComponent::Engine,
                bytes,
                total,
                ..
            } => {
                engine_status = CardStatus::Downloading {
                    bytes: *bytes,
                    total: *total,
                };
            }
            Operation::Verifying(UpdateComponent::App) => app_status = CardStatus::Verifying,
            Operation::Verifying(UpdateComponent::Engine) => engine_status = CardStatus::Verifying,
            Operation::Extracting(UpdateComponent::App) => app_status = CardStatus::Extracting,
            Operation::Extracting(UpdateComponent::Engine) => engine_status = CardStatus::Extracting,
            Operation::Probing => engine_status = CardStatus::Probing,
            Operation::UpdateReady { .. } => app_status = CardStatus::UpdateReady,
            Operation::ApplyingApp { .. } => app_status = CardStatus::Applying,
            Operation::InstallingEngine { .. } | Operation::SwitchingEngine { .. } => {
                engine_status = CardStatus::Applying;
            }
            Operation::Failed { component, message } => match component {
                UpdateComponent::App => {
                    if app_eligible {
                        app_status = CardStatus::Failed(message.clone());
                    }
                }
                UpdateComponent::Engine => engine_status = CardStatus::Failed(message.clone()),
            },
            Operation::Idle => {}
        }
        let busy_reason = self
            .readiness
            .reason
            .map(|reason| reason.message().to_owned());
        let operation_reason = match &self.operation {
            Operation::Downloading { .. }
            | Operation::Verifying(_)
            | Operation::Extracting(_)
            | Operation::Probing
            | Operation::InstallingEngine { .. }
            | Operation::SwitchingEngine { .. }
            | Operation::ApplyingApp { .. } => Some("An update is already in progress.".to_owned()),
            _ => None,
        };
        let update_disabled_reason = busy_reason.or(operation_reason);
        let banners = self.state.banners(&availability);
        let banner_display = BannerDisplay {
            app_version: banners
                .app
                .then(|| availability.app_version().map(str::to_owned))
                .flatten(),
            engine_version: banners
                .engine
                .then(|| {
                    availability
                        .engine_target()
                        .map(|target| target.version.clone())
                })
                .flatten(),
        };
        let app_release_url = match &availability.app {
            AppAvailability::Available { version, .. }
            | AppAvailability::CheckOnly { version, .. } => {
                Some(update::canonical_release_url(version))
            }
            AppAvailability::None => None,
        };
        let engine_release_url = match &availability.engine {
            EngineAvailability::Available { release_url, .. } => Some(release_url.clone()),
            _ => None,
        };
        UpdateView {
            app_version: self.version.to_string(),
            app_status,
            app_action,
            app_release_url,
            engine_version: self.engine_version_text(),
            engine_source: self.engine_label(),
            engine_status,
            engine_action,
            engine_use_bundled: matches!(self.engine.source, EngineSource::Managed { .. })
                && !self.readiness.busy
                && matches!(self.operation, Operation::Idle),
            engine_release_url,
            check_enabled: matches!(self.operation, Operation::Idle | Operation::Failed { .. }),
            checking: matches!(self.operation, Operation::Checking { .. }),
            automatic_checks: self.automatic_checks,
            native_notifications: self.native_notifications,
            update_disabled_reason,
            confirmation: self.confirmation.clone(),
            banners: banner_display,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use local_asr::engine::{current_platform, ActiveEngineStatus, EngineIdentity, EngineSource};
    use std::{
        collections::BTreeMap,
        fs,
        path::Path,
        time::Duration,
    };
    use update::{
        AppRelease, ArchiveFormat, DataMigration, EngineRelease, StoredLatest, UpdateManifest,
        UpdateProgress,
    };
    use utterlane_controller::service::UpdateBusyReason;

    fn idle() -> UpdateReadiness {
        UpdateReadiness {
            busy: false,
            reason: None,
        }
    }

    fn busy(reason: UpdateBusyReason) -> UpdateReadiness {
        UpdateReadiness {
            busy: true,
            reason: Some(reason),
        }
    }

    fn engine_identity(id: &str, version: &str) -> EngineIdentity {
        EngineIdentity {
            schema: 1,
            engine_id: id.into(),
            version: version.into(),
            crispasr_revision: "a".repeat(40),
            ggml_revision: "b".repeat(40),
            platform: current_platform().into(),
            min_app_version: "0.50.0".into(),
            files: Vec::new(),
        }
    }

    fn bundled(engine_id: &str, version: &str) -> ActiveEngineStatus {
        ActiveEngineStatus {
            source: EngineSource::Bundled,
            identity: Some(engine_identity(engine_id, version)),
            root: None,
            executable: None,
        }
    }

    fn managed(engine_id: &str, version: &str) -> ActiveEngineStatus {
        ActiveEngineStatus {
            source: EngineSource::Managed {
                engine_id: engine_id.into(),
            },
            identity: Some(engine_identity(engine_id, version)),
            root: None,
            executable: None,
        }
    }

    fn external() -> ActiveEngineStatus {
        ActiveEngineStatus {
            source: EngineSource::External,
            identity: None,
            root: None,
            executable: None,
        }
    }

    fn manifest(
        version: &str,
        app_migrations: Vec<DataMigration>,
        engine_migrations: Vec<DataMigration>,
    ) -> UpdateManifest {
        let platform = current_platform().to_owned();
        let mut platforms = BTreeMap::new();
        platforms.insert(
            platform.clone(),
            AppRelease {
                asset: update::app_asset_name(version, &platform, ArchiveFormat::Zip),
                bytes: 1234,
                sha256: "c".repeat(64),
                format: ArchiveFormat::Zip,
                installer: None,
                data_migrations: app_migrations,
            },
        );
        let mut engines = BTreeMap::new();
        engines.insert(
            platform.clone(),
            EngineRelease {
                engine_id: "engine-new".into(),
                version: "CrispASR 2.0".into(),
                crispasr_revision: "a".repeat(40),
                ggml_revision: "b".repeat(40),
                asset: update::engine_asset_name("engine-new", &platform, ArchiveFormat::Zip),
                bytes: 5678,
                sha256: "d".repeat(64),
                format: ArchiveFormat::Zip,
                min_app_version: "0.50.0".into(),
                data_migrations: engine_migrations,
            },
        );
        UpdateManifest {
            schema: 1,
            version: version.into(),
            tag: format!("v{version}"),
            release_url: update::canonical_release_url(version),
            platforms,
            engines,
        }
    }

    fn stored_latest(version: &str, manifest: Option<UpdateManifest>) -> StoredLatest {
        StoredLatest {
            version: version.into(),
            tag: format!("v{version}"),
            release_url: update::canonical_release_url(version),
            manifest,
        }
    }

    fn updated_outcome(version: &str, manifest: Option<UpdateManifest>, at: u64) -> CheckOutcome {
        CheckOutcome::Updated {
            at_unix: at,
            etag: Some("\"e1\"".into()),
            latest: Some(stored_latest(version, manifest)),
        }
    }

    fn center_with(
        root: &Path,
        status: ActiveEngineStatus,
        automatic: bool,
        native: bool,
    ) -> UpdateCenter {
        let mut center = UpdateCenter::new(
            root.to_path_buf(),
            Version::new(0, 50, 0),
            status,
            idle(),
            automatic,
            native,
            AppLaunchInfo {
                current_exe: PathBuf::from("C:/Apps/Utterlane/utterlane.exe"),
                launch_args: vec!["--data-dir".into(), "C:/Data".into()],
                parent_pid: 4242,
                model: None,
            },
        );
        // Unit fixtures are not real installations. Eligibility tests clear this seam
        // or exercise detect_installation directly against a portable fixture.
        center.app_eligibility_override = Some(Ok(()));
        center
    }

    fn section_words(view: &UpdateView) -> Vec<String> {
        crate::surfaces::surface_words(
            crate::update_center_view::updates_section(view)
                .map(crate::app::Message::Preferences),
        )
    }

    fn check_outcome() -> CheckOutcome {
        updated_outcome(
            "0.52.0",
            Some(manifest(
                "0.52.0",
                vec![DataMigration {
                    id: "settings-v2".into(),
                    summary: "Update settings layout".into(),
                }],
                Vec::new(),
            )),
            1000,
        )
    }

    fn portable_install_fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let platform = current_platform();
        let install = dir.path().join("install");
        fs::create_dir_all(&install).unwrap();
        let exe = match platform {
            "windows-x64" => install.join("utterlane.exe"),
            "linux-x64" => install.join("utterlane"),
            _ => install.join("Utterlane.app/Contents/MacOS/utterlane"),
        };
        if let Some(parent) = exe.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&exe, b"exe").unwrap();
        let helper = match platform {
            "windows-x64" => install.join("utterlane-updater.exe"),
            "linux-x64" => install.join("utterlane-updater"),
            _ => install.join("Utterlane.app/Contents/MacOS/utterlane-updater"),
        };
        fs::write(&helper, b"helper").unwrap();
        let engine_json = match platform {
            "windows-x64" | "linux-x64" => install.join("engine.json"),
            _ => install.join("Utterlane.app/Contents/MacOS/engine.json"),
        };
        fs::write(&engine_json, b"{}").unwrap();
        fs::write(install.join("manifest.json"), b"{}").unwrap();
        (dir, exe)
    }

    fn center_with_release(
        version: &str,
        app_migrations: Vec<DataMigration>,
        engine_migrations: Vec<DataMigration>,
    ) -> (UpdateCenter, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut center = center_with(dir.path(), bundled("engine-old", "CrispASR 1.0"), true, true);
        let request = center.begin_check(false, 1000).unwrap();
        center.finish_check(
            request,
            updated_outcome(
                version,
                Some(manifest(version, app_migrations, engine_migrations)),
                1000,
            ),
            1000,
        );
        (center, dir)
    }

    fn check_center(root: &Path, status: ActiveEngineStatus) -> UpdateCenter {
        let mut center = center_with(root, status, true, true);
        let request = center.begin_check(false, 1000).unwrap();
        center.finish_check(
            request,
            updated_outcome(
                "0.52.0",
                Some(manifest("0.52.0", Vec::new(), Vec::new())),
                1000,
            ),
            1000,
        );
        center
    }

    fn app_context() -> AppUpdateContext {
        let version = "0.52.0";
        AppUpdateContext {
            app_data: PathBuf::from("C:/Data"),
            current_exe: PathBuf::from("C:/Apps/Utterlane/utterlane.exe"),
            launch_args: vec!["--startup".into()],
            parent_pid: 4242,
            installed_version: Version::new(0, 50, 0),
            target_version: Version::new(0, 52, 0),
            platform: current_platform().into(),
            release_url: update::canonical_release_url(version),
            manifest: manifest(version, Vec::new(), Vec::new()),
        }
    }

    fn prepared_fixture() -> PreparedAppUpdate {
        PreparedAppUpdate::fixture("portable", "0.50.0", "0.52.0", ())
    }

    fn staged_engine() -> StagedEngine {
        let staging = tempfile::Builder::new()
            .prefix(".staging-test-")
            .tempdir()
            .unwrap();
        let root = staging.path().join("engine-new");
        fs::create_dir(&root).unwrap();
        StagedEngine::fixture(engine_identity("engine-new", "CrispASR 2.0"), root, staging)
    }

    #[test]
    fn confirmation_lists_every_declared_migration_and_cancel_changes_nothing() {
        let (mut center, _dir) = center_with_release(
            "0.52.0",
            vec![
                DataMigration {
                    id: "settings-v2".into(),
                    summary: "Update settings layout".into(),
                },
                DataMigration {
                    id: "catalog-v2".into(),
                    summary: "Rewrite the model catalog".into(),
                },
            ],
            vec![DataMigration {
                id: "engine-v2".into(),
                summary: "Update engine settings".into(),
            }],
        );
        let draft = center.handle(
            UpdateUserAction::RequestUpdate(UpdateComponent::App),
            1001,
        );
        assert!(draft.is_empty());
        let confirmation = center.view().confirmation.unwrap();
        assert_eq!(
            confirmation
                .migrations
                .iter()
                .map(|m| m.summary.as_str())
                .collect::<Vec<_>>(),
            ["Update settings layout", "Rewrite the model catalog"]
        );
        assert!(confirmation.backup_statement().unwrap().contains("backed up"));
        assert_eq!(confirmation.download_bytes, Some(1234));
        assert!(confirmation.effect.contains("quit"));
        let _ = center.handle(UpdateUserAction::CancelConfirmation, 1002);
        assert!(center.view().confirmation.is_none());
        assert!(matches!(center.operation, Operation::Idle));
    }

    #[test]
    fn update_ready_holds_after_work_starts_during_download_and_requires_explicit_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = check_center(dir.path(), bundled("engine-old", "CrispASR 1.0"));
        center.handle(
            UpdateUserAction::RequestUpdate(UpdateComponent::App),
            1001,
        );
        let effects = center.handle(UpdateUserAction::Confirm, 1002);
        assert!(matches!(
            effects.as_slice(),
            [UpdateEffect::StartAppUpdate { .. }]
        ));
        assert!(matches!(center.operation, Operation::Downloading { .. }));
        let effects = center.finish_app_staging(
            Ok((prepared_fixture(), app_context())),
            busy(UpdateBusyReason::Recording),
        );
        assert!(effects.iter().all(|effect| !matches!(effect, UpdateEffect::ApplyApp { .. })));
        assert_eq!(center.view().app_status, CardStatus::UpdateReady);
        assert_eq!(center.view().app_action, UpdateAction::RestartAndUpdate);
        assert_eq!(
            center.view().update_disabled_reason.as_deref(),
            Some(UpdateBusyReason::Recording.message())
        );
        assert!(center
            .handle(UpdateUserAction::RestartAndUpdate, 1003)
            .is_empty());
        let effects = center.set_readiness(idle());
        assert!(effects.iter().all(|effect| !matches!(effect, UpdateEffect::ApplyApp { .. })));
        let effects = center.handle(UpdateUserAction::RestartAndUpdate, 1004);
        assert!(matches!(
            effects.as_slice(),
            [UpdateEffect::ApplyApp { .. }]
        ));
        assert!(matches!(center.operation, Operation::ApplyingApp { .. }));
    }

    #[test]
    fn startup_schedule_24_hours_manual_due_and_toggle() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = center_with(dir.path(), bundled("engine-old", "1.0"), true, true);
        assert!(matches!(
            center.startup_effects(1000).as_slice(),
            [UpdateEffect::ScheduleAutoCheck(delay)] if *delay == Duration::from_secs(5)
        ));
        let request = center.begin_check(false, 1000).unwrap();
        assert!(center.begin_check(false, 1000).is_none());
        center.finish_check(
            request,
            updated_outcome("0.52.0", Some(manifest("0.52.0", vec![], vec![])), 1000),
            1000,
        );
        assert!(matches!(
            center.begin_check(false, 1000 + 100),
            None
        ));
        assert!(center.begin_check(false, 1000 + update::CHECK_INTERVAL_SECS).is_some());
        // Restart from persisted state for toggle behavior.
        center.persist();
        let mut center = center_with(dir.path(), bundled("engine-old", "1.0"), true, true);
        assert!(matches!(
            center.startup_effects(2000).as_slice(),
            [UpdateEffect::ScheduleAutoCheck(delay)] if *delay == Duration::from_secs(85_400)
        ));
        center.handle(UpdateUserAction::SetAutomaticChecks(false), 0);
        assert!(center.startup_effects(0).is_empty());
        assert!(center
            .begin_check(false, 1000 + update::CHECK_INTERVAL_SECS)
            .is_none());
        let mut center = center_with(dir.path(), bundled("engine-old", "1.0"), false, true);
        let effects = center.handle(UpdateUserAction::SetAutomaticChecks(true), 2000);
        assert!(matches!(
            effects.as_slice(),
            [UpdateEffect::ScheduleAutoCheck(delay)] if *delay == Duration::from_secs(85_400)
        ));
    }

    #[test]
    fn check_deduplicates_stale_and_preserves_availability_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = center_with(dir.path(), bundled("engine-old", "1.0"), true, false);
        let request = center.begin_check(true, 1000).unwrap();
        let mut stale = request.clone();
        stale.id += 99;
        assert!(center
            .finish_check(
                stale,
                updated_outcome("0.52.0", Some(manifest("0.52.0", vec![], vec![])), 1000),
                1000
            )
            .is_empty());
        assert!(matches!(center.operation, Operation::Checking { .. }));
        let effects = center.finish_check(
            request,
            updated_outcome("0.52.0", Some(manifest("0.52.0", vec![], vec![])), 1000),
            1000,
        );
        assert!(effects.iter().any(|effect| matches!(effect, UpdateEffect::Notify(_))));
        assert!(center.view().app_status == CardStatus::UpdateAvailable { version: "0.52.0".into(), installable: true });
        let request = center.begin_check(true, 1100).unwrap();
        let effects = center.finish_check(
            request,
            CheckOutcome::Failed {
                at_unix: 1100,
                message: "Could not reach GitHub Releases to check for updates.".into(),
            },
            1100,
        );
        assert!(effects.iter().all(|effect| !matches!(effect, UpdateEffect::Notify(_))));
        assert_eq!(
            center.notice(),
            Some("Could not reach GitHub Releases to check for updates.")
        );
        assert_eq!(
            center.view().app_status,
            CardStatus::UpdateAvailable {
                version: "0.52.0".into(),
                installable: true
            }
        );
        // Automatic failures stay quiet and keep availability.
        let last = center.begin_check(true, 1200).unwrap();
        center.finish_check(last, CheckOutcome::NotModified { at_unix: 1200 }, 1200);
        assert!(center.notice().is_none());
        let due = 1200 + update::CHECK_INTERVAL_SECS;
        let request = center.begin_check(false, due).unwrap();
        center.finish_check(
            request,
            CheckOutcome::Failed {
                at_unix: due,
                message: "offline".into(),
            },
            due,
        );
        assert!(center.notice().is_none());
        assert_eq!(
            center.view().app_status,
            CardStatus::UpdateAvailable {
                version: "0.52.0".into(),
                installable: true
            }
        );
    }

    #[test]
    fn confirm_creates_download_operation_cancel_and_progress_states() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = check_center(dir.path(), bundled("engine-old", "1.0"));
        center.handle(
            UpdateUserAction::RequestUpdate(UpdateComponent::App),
            1001,
        );
        let effects = center.handle(UpdateUserAction::Confirm, 1002);
        let [UpdateEffect::StartAppUpdate { context, package }] = effects.as_slice() else {
            panic!("expected StartAppUpdate");
        };
        assert_eq!(context.parent_pid, 4242);
        assert_eq!(package.bytes, 1234);
        assert!(matches!(center.operation, Operation::Downloading { .. }));
        assert_eq!(
            center.view().app_status,
            CardStatus::Downloading { bytes: 0, total: 1234 }
        );
        assert_eq!(center.view().app_action, UpdateAction::CancelDownload);
        center.download_progress(UpdateComponent::App, 400, 1234);
        assert_eq!(
            center.view().app_status,
            CardStatus::Downloading {
                bytes: 400,
                total: 1234
            }
        );
        let cancel = center.download_cancel().unwrap();
        center.handle(UpdateUserAction::CancelDownload, 1003);
        assert!(cancel.is_cancelled());
        let _ = center.finish_app_staging(Err(UpdateError::Cancelled), idle());
        assert!(matches!(center.operation, Operation::Idle));

        let progress_dir = tempfile::tempdir().unwrap();
        let mut center = check_center(progress_dir.path(), bundled("engine-old", "1.0"));
        center.handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1);
        let _ = center.handle(UpdateUserAction::Confirm, 2);
        let kept = center.download_cancel().unwrap();
        center.app_progress(update::AppUpdateProgress::Verifying);
        assert_eq!(center.view().app_status, CardStatus::Verifying);
        center.app_progress(update::AppUpdateProgress::Extracting);
        assert_eq!(center.view().app_status, CardStatus::Extracting);
        // Cancellation is not allowed after verification/extraction begins.
        center.handle(UpdateUserAction::CancelDownload, 1004);
        assert!(!kept.is_cancelled());
        assert!(matches!(center.operation, Operation::Extracting(UpdateComponent::App)));
    }

    #[test]
    fn legacy_release_check_only_external_engine_and_managed_bundled_action() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = center_with(dir.path(), external(), true, true);
        let request = center.begin_check(true, 1000).unwrap();
        center.finish_check(
            request,
            updated_outcome("0.52.0", None, 1000),
            1000,
        );
        let view = center.view();
        assert_eq!(view.app_status, CardStatus::CheckOnly { version: "0.52.0".into() });
        assert_eq!(
            view.app_action,
            UpdateAction::ViewRelease {
                url: update::canonical_release_url("0.52.0")
            }
        );
        assert_eq!(view.engine_source, EngineSourceLabel::External);
        assert_eq!(view.engine_action, UpdateAction::OpenEngineSettings);
        assert_eq!(view.engine_status, CardStatus::UpToDate);
        assert!(!view.engine_use_bundled);
        assert!(center
            .handle(
                UpdateUserAction::RequestUpdate(UpdateComponent::Engine),
                1001
            )
            .is_empty());
        assert!(center.view().confirmation.is_none());
        let effects = center.handle(UpdateUserAction::OpenEngineSettings, 1002);
        assert!(matches!(
            effects.as_slice(),
            [UpdateEffect::OpenEngineSettings]
        ));
        assert!(matches!(
            center
                .handle(
                    UpdateUserAction::OpenRelease(update::canonical_release_url("0.52.0")),
                    1003
                )
                .as_slice(),
            [UpdateEffect::OpenReleaseUrl(url)] if *url == update::canonical_release_url("0.52.0")
        ));
        for bad in [
            "http://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0",
            "https://example.invalid/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0",
            "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.53.0",
            "javascript:alert(1)",
        ] {
            assert!(center.handle(UpdateUserAction::OpenRelease(bad.into()), 1004).is_empty());
        }

        let legacy_dir = tempfile::tempdir().unwrap();
        let mut legacy = center_with(
            legacy_dir.path(),
            bundled("engine-old", "CrispASR 1.0"),
            true,
            true,
        );
        let request = legacy.begin_check(true, 1000).unwrap();
        legacy.finish_check(request, updated_outcome("0.52.0", None, 1000), 1000);
        assert_eq!(
            legacy.view().engine_status,
            CardStatus::Failed("Engine updates are unavailable for this release.".into())
        );
        assert_eq!(legacy.view().engine_action, UpdateAction::None);

        let managed_dir = tempfile::tempdir().unwrap();
        let mut managed_center =
            check_center(managed_dir.path(), managed("engine-old", "CrispASR 1.0"));
        let view = managed_center.view();
        assert_eq!(view.engine_source, EngineSourceLabel::InstalledSeparately);
        assert_eq!(view.engine_action, UpdateAction::Update);
        assert!(view.engine_use_bundled);
        managed_center.set_readiness(busy(UpdateBusyReason::Speaker));
        assert!(!managed_center.view().engine_use_bundled);
        assert!(managed_center
            .handle(UpdateUserAction::UseBundledEngine, 1000)
            .is_empty());
        managed_center.set_readiness(idle());
        let effects = managed_center.handle(UpdateUserAction::UseBundledEngine, 1001);
        assert!(matches!(
            effects.as_slice(),
            [UpdateEffect::UseBundledEngine { request_id: 1 }]
        ));
        assert!(matches!(managed_center.operation, Operation::SwitchingEngine { request_id: 1 }));
        let effects = managed_center.engine_install_finished(
            1,
            Ok(EngineSummary {
                status: bundled("engine-old", "CrispASR 1.0"),
            }),
        );
        assert!(effects.is_empty());
        assert_eq!(managed_center.view().engine_source, EngineSourceLabel::Bundled);
    }

    #[test]
    fn engine_staging_emits_install_engine_with_migrations_and_finishes() {
        let (mut center, _dir) = center_with_release(
            "0.52.0",
            Vec::new(),
            vec![DataMigration {
                id: "engine-v2".into(),
                summary: "Update engine settings".into(),
            }],
        );
        let effects = center.handle(
            UpdateUserAction::RequestUpdate(UpdateComponent::Engine),
            1001,
        );
        assert!(effects.is_empty());
        let confirmation = center.view().confirmation.unwrap();
        assert_eq!(confirmation.migrations.len(), 1);
        assert!(confirmation.effect.contains("next use"));
        let effects = center.handle(UpdateUserAction::Confirm, 1002);
        let [UpdateEffect::StartEngineUpdate { context }] = effects.as_slice() else {
            panic!("expected StartEngineUpdate");
        };
        assert_eq!(context.installed_app_version, Version::new(0, 50, 0));
        center.engine_progress(UpdateProgress::Verifying);
        assert_eq!(center.view().engine_status, CardStatus::Verifying);
        center.engine_progress(UpdateProgress::Extracting);
        assert_eq!(center.view().engine_status, CardStatus::Extracting);
        center.engine_progress(UpdateProgress::Probing);
        assert_eq!(center.view().engine_status, CardStatus::Probing);
        let effects = center.finish_engine_staging(Ok(staged_engine()));
        let [UpdateEffect::InstallEngine {
            request_id,
            staged_root,
            identity,
            migrations,
        }] = effects.as_slice()
        else {
            panic!("expected InstallEngine");
        };
        assert_eq!(*request_id, 1);
        assert!(staged_root.exists(), "operation holds the staged directory alive");
        assert_eq!(identity.engine_id, "engine-new");
        assert_eq!(migrations[0].id, "engine-v2");
        assert!(matches!(center.operation, Operation::InstallingEngine { request_id: 1, .. }));
        assert!(center
            .engine_install_finished(99, Ok(EngineSummary { status: bundled("engine-new", "CrispASR 2.0") }))
            .is_empty());
        let effects = center.engine_install_finished(
            1,
            Ok(EngineSummary {
                status: bundled("engine-new", "CrispASR 2.0"),
            }),
        );
        assert!(effects.is_empty());
        assert_eq!(center.view().engine_status, CardStatus::UpToDate);
        assert_eq!(center.view().engine_version, "CrispASR 2.0");

        // Busy and failed engine installs are surfaced without corruption.
        let busy_dir = tempfile::tempdir().unwrap();
        let mut busy_center = check_center(busy_dir.path(), managed("engine-old", "CrispASR 1.0"));
        let _ = busy_center.handle(UpdateUserAction::UseBundledEngine, 1);
        let _ = busy_center.engine_install_finished(
            1,
            Err(EngineOperationError::Busy(UpdateBusyReason::Import)),
        );
        assert!(matches!(busy_center.operation, Operation::Idle));
        assert_eq!(
            busy_center.notice(),
            Some(UpdateBusyReason::Import.message())
        );
        let failed_dir = tempfile::tempdir().unwrap();
        let mut failed_center =
            check_center(failed_dir.path(), managed("engine-old", "CrispASR 1.0"));
        let _ = failed_center.handle(UpdateUserAction::UseBundledEngine, 1);
        let _ = failed_center.engine_install_finished(
            1,
            Err(EngineOperationError::Failed("The managed engine could not be activated.".into())),
        );
        assert_eq!(
            failed_center.view().engine_status,
            CardStatus::Failed("The managed engine could not be activated.".into())
        );
    }

    #[test]
    fn dismissal_banners_and_notifications_are_deduplicated_per_version() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = center_with(dir.path(), bundled("engine-old", "CrispASR 1.0"), true, true);
        let request = center.begin_check(true, 1000).unwrap();
        let effects = center.finish_check(
            request,
            updated_outcome(
                "0.52.0",
                Some(manifest("0.52.0", vec![], vec![])),
                1000,
            ),
            1000,
        );
        let pending = effects
            .iter()
            .find_map(|effect| match effect {
                UpdateEffect::Notify(pending) => Some(pending.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(pending.app_version.as_deref(), Some("0.52.0"));
        assert_eq!(pending.engine_version.as_deref(), Some("CrispASR 2.0"));
        let view = center.view();
        assert_eq!(view.banners.app_version.as_deref(), Some("0.52.0"));
        assert_eq!(view.banners.engine_version.as_deref(), Some("CrispASR 2.0"));
        let effects = center.handle(UpdateUserAction::DismissBanner(UpdateComponent::App), 1001);
        assert!(matches!(effects.as_slice(), [UpdateEffect::SaveState]));
        assert!(center.view().banners.app_version.is_none());
        assert!(center.view().banners.engine_version.is_some());
        // Reloading keeps the dismissal.
        let mut reloaded = center_with(dir.path(), bundled("engine-old", "CrispASR 1.0"), true, true);
        assert!(reloaded.view().banners.app_version.is_none());
        let request = reloaded.begin_check(true, 1002).unwrap();
        let effects = reloaded.finish_check(
            request,
            updated_outcome(
                "0.52.0",
                Some(manifest("0.52.0", vec![], vec![])),
                1002,
            ),
            1002,
        );
        // Same release is not notified again, and dismissal remains for the dismissed component.
        assert!(effects.iter().all(|effect| !matches!(effect, UpdateEffect::Notify(_))));
        // A newer version clears dismissal and notifies again.
        let request = reloaded.begin_check(true, 1003).unwrap();
        let effects = reloaded.finish_check(
            request,
            updated_outcome(
                "0.53.0",
                Some(manifest("0.53.0", vec![], vec![])),
                1003,
            ),
            1003,
        );
        assert!(effects.iter().any(|effect| matches!(effect, UpdateEffect::Notify(_))));
        assert_eq!(reloaded.view().banners.app_version.as_deref(), Some("0.53.0"));
    }

    #[test]
    fn ineligible_development_and_read_only_installs_project_view_release_with_canonical_url() {
        let dir = tempfile::tempdir().unwrap();
        // Development path: detect_installation identifies the target/debug layout
        // without needing a filesystem fixture, and PortableBackend rejects it.
        let mut development = center_with(dir.path(), bundled("engine-old", "CrispASR 1.0"), true, true);
        development.app_eligibility_override = None;
        development.launch.current_exe = std::env::temp_dir()
            .join("UtterlaneRepo/target/debug/utterlane.exe");
        let request = development.begin_check(true, 1000).unwrap();
        development.finish_check(request, check_outcome(), 1000);
        let view = development.view();
        assert_eq!(
            view.app_status,
            CardStatus::CheckOnly {
                version: "0.52.0".into()
            }
        );
        assert_eq!(
            view.app_action,
            UpdateAction::ViewRelease {
                url: update::canonical_release_url("0.52.0")
            }
        );
        assert_eq!(
            view.app_release_url.as_deref(),
            Some(update::canonical_release_url("0.52.0").as_str())
        );
        let words = section_words(&view);
        assert!(words.iter().any(|word| word == "View release"), "{words:?}");
        assert!(
            !words.iter().any(|word| word.contains("Update Utterlane Desktop")),
            "ineligible development build must not offer in-place Update: {words:?}"
        );
        assert!(development
            .handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1001)
            .is_empty());
        assert!(development.view().confirmation.is_none());
        assert!(matches!(
            development
                .handle(
                    UpdateUserAction::OpenRelease(update::canonical_release_url("0.52.0")),
                    1002
                )
                .as_slice(),
            [UpdateEffect::OpenReleaseUrl(url)]
                if *url == update::canonical_release_url("0.52.0")
        ));

        // Read-only/protected installation: the same seam reports the backend
        // fallback and the card offers View release instead of Update.
        let mut read_only = center_with(dir.path(), bundled("engine-old", "CrispASR 1.0"), true, true);
        read_only.app_eligibility_override = Some(Err(update::BackendFallback::ReadOnlyInstall));
        let request = read_only.begin_check(true, 1100).unwrap();
        read_only.finish_check(request, check_outcome(), 1100);
        let view = read_only.view();
        assert_eq!(
            view.app_status,
            CardStatus::CheckOnly {
                version: "0.52.0".into()
            }
        );
        assert_eq!(
            view.app_action,
            UpdateAction::ViewRelease {
                url: update::canonical_release_url("0.52.0")
            }
        );
        let words = section_words(&view);
        assert!(words.iter().any(|word| word == "View release"), "{words:?}");
        assert!(!words.iter().any(|word| word.contains("Update Utterlane Desktop")), "{words:?}");
        assert!(read_only
            .handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1101)
            .is_empty());
        assert!(read_only.view().confirmation.is_none());
    }

    #[test]
    fn repeated_views_use_cached_eligibility_and_refresh_on_release_or_error_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = center_with(dir.path(), bundled("engine-old", "CrispASR 1.0"), true, true);
        center.app_eligibility_override = Some(Ok(()));
        assert_eq!(center.app_eligibility_probe_count, 0);

        let request = center.begin_check(true, 1000).unwrap();
        center.finish_check(request, check_outcome(), 1000);
        assert_eq!(center.app_eligibility_probe_count, 1);

        // Repeated view/sync projections must read the cache without probing.
        for _ in 0..8 {
            let view = center.view();
            assert_eq!(
                view.app_status,
                CardStatus::UpdateAvailable {
                    version: "0.52.0".into(),
                    installable: true,
                }
            );
            assert_eq!(view.app_action, UpdateAction::Update);
            let _ = section_words(&view);
            center.set_readiness(idle());
            center.set_preferences(true, true, 1000);
            center.set_engine_status(bundled("engine-old", "CrispASR 1.0"));
        }
        assert_eq!(
            center.app_eligibility_probe_count, 1,
            "render/sync projection must not invoke the eligibility probe"
        );

        // A changed release state refreshes the cached eligibility once.
        center.app_eligibility_override = Some(Err(update::BackendFallback::ReadOnlyInstall));
        let request = center.begin_check(true, 1001).unwrap();
        center.finish_check(
            request,
            updated_outcome("0.53.0", Some(manifest("0.53.0", vec![], vec![])), 1001),
            1001,
        );
        assert_eq!(center.app_eligibility_probe_count, 2);
        for _ in 0..8 {
            let view = center.view();
            assert_eq!(
                view.app_status,
                CardStatus::CheckOnly {
                    version: "0.53.0".into(),
                }
            );
            assert_eq!(
                view.app_action,
                UpdateAction::ViewRelease {
                    url: update::canonical_release_url("0.53.0"),
                }
            );
            let _ = section_words(&view);
        }
        assert_eq!(center.app_eligibility_probe_count, 2);

        // Recovery on a later release refreshes the cache again.
        center.app_eligibility_override = Some(Ok(()));
        let request = center.begin_check(true, 1002).unwrap();
        center.finish_check(
            request,
            updated_outcome("0.54.0", Some(manifest("0.54.0", vec![], vec![])), 1002),
            1002,
        );
        assert_eq!(center.app_eligibility_probe_count, 3);
        assert_eq!(
            center.view().app_status,
            CardStatus::UpdateAvailable {
                version: "0.54.0".into(),
                installable: true,
            }
        );

        // A staging Ineligible transition caches the reported fallback without
        // re-running the probe, and the next check re-evaluates it.
        center.handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1003);
        assert!(center.view().confirmation.is_some());
        let _ = center.handle(UpdateUserAction::Confirm, 1004);
        let effects = center.finish_app_staging(
            Err(UpdateError::Ineligible(update::BackendFallback::ReadOnlyInstall)),
            idle(),
        );
        assert!(effects.is_empty());
        assert_eq!(center.app_eligibility_probe_count, 3);
        let view = center.view();
        assert_eq!(
            view.app_status,
            CardStatus::CheckOnly {
                version: "0.54.0".into(),
            }
        );
        assert_eq!(
            view.app_action,
            UpdateAction::ViewRelease {
                url: update::canonical_release_url("0.54.0"),
            }
        );
        for _ in 0..4 {
            let _ = center.view();
        }
        assert_eq!(center.app_eligibility_probe_count, 3);

        center.app_eligibility_override = Some(Ok(()));
        let request = center.begin_check(true, 1005).unwrap();
        center.finish_check(
            request,
            updated_outcome("0.55.0", Some(manifest("0.55.0", vec![], vec![])), 1005),
            1005,
        );
        assert_eq!(center.app_eligibility_probe_count, 4);
        assert_eq!(
            center.view().app_status,
            CardStatus::UpdateAvailable {
                version: "0.55.0".into(),
                installable: true,
            }
        );
    }

    #[test]
    fn eligible_portable_install_keeps_explicit_confirmation_and_renders_update() {
        let (dir, exe) = portable_install_fixture();
        let mut center = center_with(dir.path(), bundled("engine-old", "CrispASR 1.0"), true, true);
        center.app_eligibility_override = None;
        center.launch.current_exe = exe;
        let request = center.begin_check(true, 1000).unwrap();
        center.finish_check(request, check_outcome(), 1000);
        let view = center.view();
        assert_eq!(
            view.app_status,
            CardStatus::UpdateAvailable {
                version: "0.52.0".into(),
                installable: true
            }
        );
        assert_eq!(view.app_action, UpdateAction::Update);
        let words = section_words(&view);
        assert!(words.iter().any(|word| word == "Update Utterlane Desktop…"), "{words:?}");
        assert!(!words.iter().any(|word| word == "View release"), "{words:?}");
        assert!(center
            .handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1001)
            .is_empty());
        let confirmation = center.view().confirmation.unwrap();
        assert_eq!(confirmation.target_version, "0.52.0");
        assert_eq!(confirmation.migrations.len(), 1);
        let _ = center.handle(UpdateUserAction::CancelConfirmation, 1002);
        assert!(center.view().confirmation.is_none());
        assert!(matches!(center.operation, Operation::Idle));
    }

    #[test]
    fn download_progress_and_stage_errors_preserve_availability() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = check_center(dir.path(), bundled("engine-old", "CrispASR 1.0"));
        center.handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1);
        let _ = center.handle(UpdateUserAction::Confirm, 2);
        assert!(matches!(center.operation, Operation::Downloading { .. }));
        // A backend Eligibility failure transitions the card to CheckOnly/ViewRelease
        // instead of continuing to offer an in-place Update button.
        let effects = center.finish_app_staging(
            Err(UpdateError::Ineligible(update::BackendFallback::ReadOnlyInstall)),
            idle(),
        );
        assert!(effects.is_empty());
        assert!(matches!(center.operation, Operation::Idle));
        let view = center.view();
        assert_eq!(
            view.app_status,
            CardStatus::CheckOnly {
                version: "0.52.0".into()
            }
        );
        assert_eq!(
            view.app_action,
            UpdateAction::ViewRelease {
                url: update::canonical_release_url("0.52.0")
            }
        );
        assert_eq!(
            center.notice(),
            Some(update::BackendFallback::ReadOnlyInstall.message().as_str())
        );
        assert!(center
            .handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 3)
            .is_empty());
        assert!(center.view().confirmation.is_none());
        let words = section_words(&view);
        assert!(words.iter().any(|word| word == "View release"), "{words:?}");
        assert!(!words.iter().any(|word| word.contains("Update Utterlane Desktop")), "{words:?}");
        assert!(matches!(
            center
                .handle(
                    UpdateUserAction::OpenRelease(update::canonical_release_url("0.52.0")),
                    4
                )
                .as_slice(),
            [UpdateEffect::OpenReleaseUrl(url)]
                if *url == update::canonical_release_url("0.52.0")
        ));

        // Other staging errors remain retryable while preserving availability,
        // and cancellation still releases the download token.
        let cancel_dir = tempfile::tempdir().unwrap();
        let mut cancellable = check_center(cancel_dir.path(), bundled("engine-old", "CrispASR 1.0"));
        cancellable.handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1);
        let cancel = {
            let _ = cancellable.handle(UpdateUserAction::Confirm, 2);
            let cancel = cancellable.download_cancel().unwrap();
            let _ = cancellable.handle(UpdateUserAction::CancelDownload, 4);
            cancel
        };
        let effects = cancellable.finish_app_staging(Err(UpdateError::Cancelled), idle());
        assert!(effects.is_empty());
        assert!(matches!(cancellable.operation, Operation::Idle));
        assert!(cancel.is_cancelled());

        let failed_dir = tempfile::tempdir().unwrap();
        let mut failed = check_center(failed_dir.path(), bundled("engine-old", "CrispASR 1.0"));
        failed.handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1);
        let _ = failed.handle(UpdateUserAction::Confirm, 2);
        let failed_effects = failed.finish_app_staging(
            Err(UpdateError::Verification("The downloaded package was corrupt.".into())),
            idle(),
        );
        assert!(failed_effects.is_empty());
        assert_eq!(
            failed.view().app_status,
            CardStatus::Failed("The downloaded package was corrupt.".into())
        );
        assert_eq!(failed.view().app_action, UpdateAction::Update);
        assert!(failed
            .handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 3)
            .is_empty());
        assert!(failed.view().confirmation.is_some());

        // Idle completion emits ApplyApp immediately.
        let ready_dir = tempfile::tempdir().unwrap();
        let mut ready = check_center(ready_dir.path(), bundled("engine-old", "CrispASR 1.0"));
        ready.handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1);
        let _ = ready.handle(UpdateUserAction::Confirm, 2);
        let effects = ready.finish_app_staging(
            Ok((prepared_fixture(), app_context())),
            idle(),
        );
        assert!(matches!(effects.as_slice(), [UpdateEffect::ApplyApp { .. }]));
        ready.apply_failed("The update helper is missing.".into());
        assert_eq!(
            ready.view().app_status,
            CardStatus::Failed("The update helper is missing.".into())
        );
    }

    #[test]
    fn view_busy_reason_keeps_manual_check_available_and_disables_update_actions() {
        let dir = tempfile::tempdir().unwrap();
        let mut center = check_center(dir.path(), managed("engine-old", "CrispASR 1.0"));
        center.set_readiness(busy(UpdateBusyReason::Finalization));
        let view = center.view();
        assert_eq!(
            view.update_disabled_reason.as_deref(),
            Some(UpdateBusyReason::Finalization.message())
        );
        assert_eq!(view.app_action, UpdateAction::Update);
        assert_eq!(view.engine_action, UpdateAction::Update);
        assert!(view.check_enabled);
        assert!(!view.engine_use_bundled);
        assert!(center
            .handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1)
            .is_empty());
        center.set_readiness(idle());
        let view = center.view();
        assert!(view.update_disabled_reason.is_none());
        assert!(view.check_enabled);
        let request = center.handle(UpdateUserAction::CheckNow, 2);
        assert!(matches!(request.as_slice(), [UpdateEffect::StartCheck(_)]));
        assert!(matches!(center.operation, Operation::Checking { .. }));
        let view = center.view();
        assert!(view.checking);
        assert!(!view.check_enabled);
        assert_eq!(view.app_status, CardStatus::Checking);
        assert_eq!(view.engine_status, CardStatus::Checking);
    }
}
