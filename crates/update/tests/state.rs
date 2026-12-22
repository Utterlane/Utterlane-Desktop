mod support;

use semver::Version;
use sha2::{Digest, Sha256};
use support::{FixtureResponse, FixtureServer, test_client};
use update::{
    ActiveEngineStatus, AppAvailability, AppRelease, CHECK_INTERVAL_SECS, CheckOutcome,
    DataMigration, EngineAvailability, EngineFile, EngineIdentity, EngineRelease, EngineSource,
    LastCheckResult, UpdateComponent, UpdateManifest, UpdateState, compute_availability, run_check,
};

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn sha(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

fn engine_identity(engine_id: &str) -> EngineIdentity {
    EngineIdentity {
        schema: 1,
        engine_id: engine_id.to_string(),
        version: "CrispASR 1.0".into(),
        crispasr_revision: "a".repeat(40),
        ggml_revision: "b".repeat(40),
        platform: local_asr::engine::current_platform().into(),
        min_app_version: "0.51.0".into(),
        files: vec![EngineFile {
            path: "crispasr/crispasr".into(),
            bytes: 10,
            sha256: sha('a'),
            mode: None,
        }],
    }
}

fn bundled_engine_status() -> ActiveEngineStatus {
    ActiveEngineStatus {
        source: EngineSource::Bundled,
        identity: Some(engine_identity("engine-active")),
        root: None,
        executable: None,
    }
}

fn stored_latest_with_manifest(version: &str, engine_id: &str) -> update::StoredLatest {
    let mut manifest = UpdateManifest {
        schema: 1,
        version: version.into(),
        tag: format!("v{version}"),
        release_url: update::canonical_release_url(version),
        platforms: Default::default(),
        engines: Default::default(),
    };
    for platform in update::PLATFORMS {
        let format = if platform == "windows-x64" {
            update::ArchiveFormat::Zip
        } else {
            update::ArchiveFormat::TarGz
        };
        manifest.platforms.insert(
            platform.into(),
            AppRelease {
                asset: update::app_asset_name(version, platform, format),
                bytes: 100,
                sha256: sha('1'),
                format,
                installer: None,
                data_migrations: vec![DataMigration {
                    id: "settings-v2".into(),
                    summary: "Update settings layout".into(),
                }],
            },
        );
        manifest.engines.insert(
            platform.into(),
            EngineRelease {
                engine_id: engine_id.into(),
                version: "CrispASR 2.0".into(),
                crispasr_revision: "c".repeat(40),
                ggml_revision: "d".repeat(40),
                asset: update::engine_asset_name(engine_id, platform, format),
                bytes: 200,
                sha256: sha('2'),
                format,
                min_app_version: "0.51.0".into(),
                data_migrations: vec![],
            },
        );
    }
    update::StoredLatest {
        version: version.into(),
        tag: format!("v{version}"),
        release_url: update::canonical_release_url(version),
        manifest: Some(manifest),
    }
}

fn valid_manifest_bytes(version: &str) -> Vec<u8> {
    let engine_id = update::derive_engine_id(&"a".repeat(40), &"b".repeat(40)).unwrap();
    let mut manifest = UpdateManifest {
        schema: 1,
        version: version.into(),
        tag: format!("v{version}"),
        release_url: update::canonical_release_url(version),
        platforms: Default::default(),
        engines: Default::default(),
    };
    for platform in update::PLATFORMS {
        let format = if platform == "windows-x64" {
            update::ArchiveFormat::Zip
        } else {
            update::ArchiveFormat::TarGz
        };
        manifest.platforms.insert(
            platform.into(),
            AppRelease {
                asset: update::app_asset_name(version, platform, format),
                bytes: 100,
                sha256: sha('1'),
                format,
                installer: None,
                data_migrations: vec![DataMigration {
                    id: "settings-v2".into(),
                    summary: "Update settings layout".into(),
                }],
            },
        );
        manifest.engines.insert(
            platform.into(),
            EngineRelease {
                engine_id: engine_id.clone(),
                version: "CrispASR 2.0".into(),
                crispasr_revision: "a".repeat(40),
                ggml_revision: "b".repeat(40),
                asset: update::engine_asset_name(&engine_id, platform, format),
                bytes: 200,
                sha256: sha('2'),
                format,
                min_app_version: "0.51.0".into(),
                data_migrations: vec![],
            },
        );
    }
    serde_json::to_vec_pretty(&manifest).unwrap()
}

fn release_fixture(version: &str, with_manifest: bool) -> (FixtureServer, Vec<u8>) {
    let manifest_bytes = valid_manifest_bytes(version);
    let manifest_hash = sha256(&manifest_bytes);
    let manifest_len = manifest_bytes.len();
    let version_string = version.to_string();
    let visible = manifest_bytes.clone();
    let handler_version = version_string.clone();
    let server = FixtureServer::new(move |request| {
        let host = request
            .headers
            .get("host")
            .map(String::as_str)
            .unwrap_or("127.0.0.1");
        let assets = if with_manifest {
            serde_json::json!([{
                "name": format!("Utterlane-Desktop-{handler_version}-update.json"),
                "size": manifest_len,
                "digest": format!("sha256:{manifest_hash}"),
                "browser_download_url": format!("http://{host}/assets/update.json"),
            }])
        } else {
            serde_json::json!([])
        };
        let body = serde_json::json!({
            "draft": false,
            "prerelease": false,
            "tag_name": format!("v{handler_version}"),
            "html_url": update::canonical_release_url(&handler_version),
            "assets": assets,
        })
        .to_string();
        if request.target.ends_with("/assets/update.json") {
            FixtureResponse::new(200, vec![], visible.clone())
        } else if request.header("if-none-match") == Some("\"e1\"") {
            FixtureResponse::new(304, vec![], vec![])
        } else {
            FixtureResponse::json(200, &body).header("etag", "\"e1\"")
        }
    });
    (server, manifest_bytes)
}

#[test]
fn state_persists_atomically_and_clears_dismissal_and_notification_only_for_new_identity() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = UpdateState::default();
    let latest = stored_latest_with_manifest("0.52.0", "engine-a");
    let engine = bundled_engine_status();
    let outcome = CheckOutcome::Updated {
        at_unix: 1000,
        etag: Some("\"e1\"".into()),
        latest: Some(latest.clone()),
    };
    state.apply_check(&outcome, &Version::new(0, 51, 0), &engine);
    state.save(dir.path()).unwrap();
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, ["update-state.json"]);
    let mut reopened = UpdateState::load(dir.path());
    assert_eq!(reopened.latest.as_ref().unwrap().version, "0.52.0");
    let avail = compute_availability(
        reopened.latest.as_ref(),
        &Version::new(0, 51, 0),
        &engine,
    );
    let notice = reopened.take_pending_notifications(&avail).unwrap();
    assert_eq!(notice.app_version.as_deref(), Some("0.52.0"));
    assert_eq!(notice.engine_version.as_deref(), Some("CrispASR 2.0"));
    assert!(reopened.take_pending_notifications(&avail).is_none());
    reopened.dismiss(UpdateComponent::App, "0.52.0");
    reopened.dismiss(UpdateComponent::Engine, "engine-a");
    assert!(!reopened.banners(&avail).app && !reopened.banners(&avail).engine);
    reopened.apply_check(
        &CheckOutcome::Updated {
            at_unix: 2000,
            etag: None,
            latest: Some(stored_latest_with_manifest("0.53.0", "engine-b")),
        },
        &Version::new(0, 51, 0),
        &engine,
    );
    assert!(reopened.dismissed_app_version.is_none() && reopened.dismissed_engine_id.is_none());
    assert!(reopened.notified_app_version.is_none() && reopened.notified_engine_id.is_none());
}

#[test]
fn schedule_enforces_24_hours_even_after_clock_rollback_and_manual_is_outside_it() {
    let state = UpdateState {
        last_checked_unix: Some(1_000_000),
        ..Default::default()
    };
    assert!(state.next_check_delay(false, 1_000_100).is_none());
    assert_eq!(
        state.next_check_delay(true, 1_000_100),
        Some(std::time::Duration::from_secs(86_300))
    );
    assert_eq!(
        state.next_check_delay(true, 1_000_000 + CHECK_INTERVAL_SECS),
        Some(std::time::Duration::ZERO)
    );
    assert!(
        state.next_check_delay(true, 999_000).unwrap()
            > std::time::Duration::from_secs(CHECK_INTERVAL_SECS)
    );
    let fresh = UpdateState::default();
    assert_eq!(
        fresh.next_check_delay(true, 10),
        Some(std::time::Duration::ZERO)
    );
    assert_eq!(
        fresh.next_check_delay(false, 10),
        None
    );
}

#[test]
fn missing_corrupt_and_unsupported_state_loads_empty_and_failures_preserve_availability() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(UpdateState::load(dir.path()).schema, 1);
    std::fs::write(dir.path().join("update-state.json"), b"not-json").unwrap();
    assert!(UpdateState::load(dir.path()).latest.is_none());
    std::fs::write(
        dir.path().join("update-state.json"),
        br#"{"schema":2,"latest":{"version":"0.99.0","tag":"v0.99.0","release_url":"x"}}"#,
    )
    .unwrap();
    assert!(UpdateState::load(dir.path()).latest.is_none());

    let engine = bundled_engine_status();
    let mut state = UpdateState::default();
    state.apply_check(
        &CheckOutcome::Updated {
            at_unix: 100,
            etag: Some("\"e\"".into()),
            latest: Some(stored_latest_with_manifest("0.52.0", "engine-b")),
        },
        &Version::new(0, 51, 0),
        &engine,
    );
    state.apply_check(
        &CheckOutcome::Failed {
            at_unix: 200,
            message: "boom\nwith detail".into(),
        },
        &Version::new(0, 51, 0),
        &engine,
    );
    assert_eq!(state.etag.as_deref(), Some("\"e\""));
    assert!(state.latest.is_some());
    assert_eq!(state.last_checked_unix, Some(200));
    assert!(matches!(
        state.last_result,
        Some(LastCheckResult::Failed { ref message }) if !message.contains('\n')
    ));
    state.apply_check(
        &CheckOutcome::NotModified { at_unix: 300 },
        &Version::new(0, 51, 0),
        &engine,
    );
    assert_eq!(state.last_result, Some(LastCheckResult::Ok));
    assert_eq!(state.last_checked_unix, Some(300));
}

#[test]
fn availability_handles_legacy_external_managed_min_version_and_identity() {
    let latest = stored_latest_with_manifest("0.52.0", "engine-b");
    let current = Version::new(0, 51, 0);
    let engine = bundled_engine_status();
    let available = compute_availability(Some(&latest), &current, &engine);
    let AppAvailability::Available { version, package, .. } = &available.app else {
        panic!("app available");
    };
    assert_eq!(version, "0.52.0");
    assert_eq!(package.data_migrations[0].id, "settings-v2");
    let EngineAvailability::Available { target, .. } = &available.engine else {
        panic!("engine available");
    };
    assert_eq!(target.engine_id, "engine-b");
    assert_eq!(available.engine_target().unwrap().engine_id, "engine-b");

    // Legacy release: check-only app, unavailable engine.
    let mut legacy = latest.clone();
    legacy.manifest = None;
    let legacy_avail = compute_availability(Some(&legacy), &current, &engine);
    assert!(matches!(legacy_avail.app, AppAvailability::CheckOnly { .. }));
    assert_eq!(legacy_avail.engine, EngineAvailability::Unavailable);

    // External engine is authoritative and never offers an engine update.
    let external = ActiveEngineStatus {
        source: EngineSource::External,
        identity: None,
        root: None,
        executable: None,
    };
    assert_eq!(
        compute_availability(Some(&latest), &current, &external).engine,
        EngineAvailability::External
    );

    // Managed engine with same target identity is up to date.
    let managed_same = ActiveEngineStatus {
        source: EngineSource::Managed {
            engine_id: "engine-b".into(),
        },
        identity: Some(engine_identity("engine-b")),
        root: None,
        executable: None,
    };
    assert_eq!(
        compute_availability(Some(&latest), &current, &managed_same).engine,
        EngineAvailability::None
    );
    // Missing active identity: engine unavailable.
    let no_identity = ActiveEngineStatus {
        identity: None,
        ..engine.clone()
    };
    assert_eq!(
        compute_availability(Some(&latest), &current, &no_identity).engine,
        EngineAvailability::Unavailable
    );
    // min_app_version greater than installed: engine unavailable.
    let mut newer_floor = latest.clone();
    newer_floor
        .manifest
        .as_mut()
        .unwrap()
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap()
        .min_app_version = "0.60.0".into();
    assert_eq!(
        compute_availability(Some(&newer_floor), &current, &engine).engine,
        EngineAvailability::Unavailable
    );
    // Release older than installed: no availability.
    let older = stored_latest_with_manifest("0.50.0", "engine-b");
    let old_avail = compute_availability(Some(&older), &current, &engine);
    assert_eq!(old_avail.app, AppAvailability::None);
    assert_eq!(old_avail.engine, EngineAvailability::None);
    // After app update, engine target remains available while app is up to date.
    let after = compute_availability(Some(&latest), &Version::new(0, 52, 0), &engine);
    assert_eq!(after.app, AppAvailability::None);
    assert!(matches!(after.engine, EngineAvailability::Available { .. }));
    // No release at all.
    let none = compute_availability(None, &current, &engine);
    assert_eq!(none.app, AppAvailability::None);
    assert_eq!(none.engine, EngineAvailability::None);
}

#[test]
fn run_check_maps_fixture_responses_legacy_and_manifest_failures() {
    let current = Version::new(0, 51, 0);
    let engine = bundled_engine_status();
    let (server, _manifest) = release_fixture("0.52.0", true);
    let client = test_client(&server, "0.51.0");
    {
        let update::LatestFetch::Release { release, .. } = client.fetch_latest(None).unwrap() else { panic!(); };
        let fetched = client.fetch_manifest(&release).expect("manifest fetch should succeed");
        assert!(fetched.is_some());
    }
    let state = UpdateState::default();
    let outcome = run_check(&client, &state, &current, 1000);
    let CheckOutcome::Updated { latest: Some(latest), etag, .. } = outcome else {
        panic!("expected updated release");
    };
    assert_eq!(latest.version, "0.52.0");
    assert_eq!(etag.as_deref(), Some("\"e1\""));
    assert!(latest.manifest.is_some());
    let avail = compute_availability(Some(&latest), &current, &engine);
    assert!(matches!(avail.app, AppAvailability::Available { .. }));
    assert!(matches!(avail.engine, EngineAvailability::Available { .. }));
    // Combined notification then dedup.
    let mut state = state;
    state.apply_check(
        &CheckOutcome::Updated {
            at_unix: 1000,
            etag: Some("\"e1\"".into()),
            latest: Some(latest),
        },
        &current,
        &engine,
    );
    assert!(state.take_pending_notifications(&avail).is_some());
    let mut state = state;
    assert!(state.take_pending_notifications(&avail).is_none());
    // ETag 304.
    let outcome = run_check(&client, &state, &current, 2000);
    assert!(matches!(outcome, CheckOutcome::NotModified { at_unix: 2000 }));

    // Legacy release: no manifest asset.
    let (legacy_server, _) = release_fixture("0.52.0", false);
    let legacy_client = test_client(&legacy_server, "0.51.0");
    let CheckOutcome::Updated { latest: Some(legacy), .. } =
        run_check(&legacy_client, &UpdateState::default(), &current, 3000)
    else {
        panic!("legacy updated");
    };
    assert!(legacy.manifest.is_none());
    let legacy_avail = compute_availability(Some(&legacy), &current, &engine);
    assert!(matches!(legacy_avail.app, AppAvailability::CheckOnly { .. }));
    assert_eq!(legacy_avail.engine, EngineAvailability::Unavailable);

    // Non-newer release is ignored (latest cleared).
    let (same_server, _) = release_fixture("0.51.0", true);
    let same_client = test_client(&same_server, "0.51.0");
    assert!(matches!(
        run_check(&same_client, &UpdateState::default(), &current, 4000),
        CheckOutcome::Updated { latest: None, .. }
    ));

    // Malformed manifest falls back to legacy check-only rather than failing discovery.
    let server_bad = FixtureServer::new(|request| {
        let host = request
            .headers
            .get("host")
            .map(String::as_str)
            .unwrap_or("127.0.0.1");
        if request.target.ends_with("/manifest.json") {
            FixtureResponse::new(200, vec![], b"not-a-manifest".to_vec())
        } else {
            FixtureResponse::json(
                200,
                &serde_json::json!({
                    "draft": false, "prerelease": false, "tag_name": "v0.52.0",
                    "html_url": update::canonical_release_url("0.52.0"),
                    "assets": [{
                        "name": "Utterlane-Desktop-0.52.0-update.json",
                        "size": 14,
                        "digest": format!("sha256:{}", sha256(b"not-a-manifest")),
                        "browser_download_url": format!("http://{host}/manifest.json")
                    }]
                })
                .to_string(),
            )
        }
    });
    let bad_client = test_client(&server_bad, "0.51.0");
    let bad_outcome = run_check(&bad_client, &UpdateState::default(), &current, 5000);
    let CheckOutcome::Updated { latest: Some(bad), .. } = bad_outcome else {
        panic!("malformed manifest fallback: {bad_outcome:?}");
    };
    assert!(bad.manifest.is_none());

    // Network failure is bounded and does not panic.
    let fail_server = FixtureServer::new(|_| FixtureResponse::new(500, vec![], vec![]));
    let fail_client = test_client(&fail_server, "0.51.0");
    let CheckOutcome::Failed { message, .. } =
        run_check(&fail_client, &UpdateState::default(), &current, 6000)
    else {
        panic!("expected failed check");
    };
    assert!(!message.is_empty() && message.chars().count() <= 160);
}

#[test]
fn notifications_are_single_component_and_banner_dismissal_is_per_key() {
    let latest = stored_latest_with_manifest("0.52.0", "engine-b");
    let current = Version::new(0, 51, 0);
    let engine = bundled_engine_status();
    let avail = compute_availability(Some(&latest), &current, &engine);
    let mut state = UpdateState::default();
    state.dismiss(UpdateComponent::App, "0.52.0");
    let banners = state.banners(&avail);
    assert!(!banners.app && banners.engine);
    let notice = state.take_pending_notifications(&avail).unwrap();
    assert_eq!(notice.app_version.as_deref(), Some("0.52.0"));
    assert_eq!(notice.engine_version.as_deref(), Some("CrispASR 2.0"));
    let mut app_only = latest.clone();
    app_only.manifest = None;
    let app_avail = compute_availability(Some(&app_only), &current, &engine);
    let mut state = UpdateState::default();
    let notice = state.take_pending_notifications(&app_avail).unwrap();
    assert_eq!(notice.app_version.as_deref(), Some("0.52.0"));
    assert!(notice.engine_version.is_none());
    let external = ActiveEngineStatus {
        source: EngineSource::External,
        identity: None,
        root: None,
        executable: None,
    };
    let ext_avail = compute_availability(Some(&latest), &current, &external);
    let mut state = UpdateState::default();
    let notice = state.take_pending_notifications(&ext_avail).unwrap();
    assert_eq!(notice.app_version.as_deref(), Some("0.52.0"));
    assert!(notice.engine_version.is_none());
    let _ = (AppAvailability::None, EngineAvailability::None);
}
