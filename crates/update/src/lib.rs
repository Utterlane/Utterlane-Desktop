pub mod archive;
pub mod availability;
pub mod backend;
pub mod cancel;
pub mod client;
pub mod engine_update;
pub mod error;
pub mod helper;
pub mod model;
pub mod portable;
pub mod state;
pub mod storage;
pub mod transport;

pub use archive::{
    AppArchivePlan, ArchiveLimits, ExtractedApp, ExtractedEngine, Extractor,
    verify_app_payload, verify_engine_payload,
};
pub use backend::{
    AppUpdateBackend, AppUpdateContext, AppUpdateProgress, BackendChoice, BackendEligibility,
    DetectedInstallation, InstallationKind, PreparedAppUpdate, detect_installation,
    select_app_backend,
};
pub use engine_update::{
    EngineProber, EngineUpdateContext, LocalEngineProber, StagedEngine, UpdateProgress,
    stage_engine_update,
};
pub use availability::{
    AppAvailability, Availability, EngineAvailability, compute_availability,
};
pub use client::{
    LatestFetch, MAX_LATEST_BYTES, MAX_MANIFEST_BYTES, RELEASES_LATEST_PATH, ReleaseAsset,
    ReleaseClient, ReleaseDownload, ReleaseInfo, USER_AGENT_PREFIX, manifest_download,
};
pub use state::{
    Banners, CHECK_INTERVAL_SECS, CheckOutcome, LastCheckResult, PendingNotification,
    STARTUP_CHECK_DELAY_SECS, StoredCheckOutcome, StoredLatest, UpdateComponent, UpdateState,
    run_check,
};
pub use helper::{
    ENV_UPDATE_HANDSHAKE, ENV_UPDATE_RESULT, HelperLaunchSpec, UpdateResultOutcome,
    UpdateResultReason, UpdateResultRecord, backup_root_for, handshake_path, launch_helper,
    result_record_path, take_result_record,
};
pub use storage::ensure_free_space;
pub use portable::{
    PortableBackend, ProcessSpawner, StorageProbe, SystemSpawner, SystemStorageProbe,
    pending_migrations_path, write_pending_migrations,
};
pub use cancel::CancelToken;
pub use error::{BackendFallback, UpdateError};
pub use model::*;
pub use transport::{ReleaseTransport, ReqwestTransport, TransportRequest, TransportResponse};
pub use local_asr::engine::{
    ActiveEnginePointer, ActiveEngineStatus, EngineFile, EngineIdentity, EngineSource,
};
pub use local_asr::engine::{
    ACTIVE_POINTER_FILE, ENGINE_FILE, ENGINE_SCHEMA, derive_engine_id, normalize_version,
};
