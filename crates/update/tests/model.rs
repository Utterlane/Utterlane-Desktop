use semver::Version;
use std::collections::BTreeMap;
use update::{ArchiveFormat, DataMigration, EngineRelease, UpdateManifest};

fn sha(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

fn valid_manifest() -> serde_json::Value {
    let crispasr = "a".repeat(40);
    let ggml = "b".repeat(40);
    let engine_id = update::derive_engine_id(&crispasr, &ggml).unwrap();
    let mut platforms = BTreeMap::new();
    let mut engines = BTreeMap::new();
    for platform in update::PLATFORMS {
        let format = if platform == "windows-x64" {
            ArchiveFormat::Zip
        } else {
            ArchiveFormat::TarGz
        };
        platforms.insert(
            platform.to_string(),
            serde_json::json!({
                "asset": update::app_asset_name("0.51.0", platform, format),
                "bytes": 1024,
                "sha256": sha('1'),
                "format": format,
                "data_migrations": [],
            }),
        );
        engines.insert(
            platform.to_string(),
            serde_json::json!({
                "engine_id": engine_id,
                "version": "CrispASR 1.2.3",
                "crispasr_revision": crispasr,
                "ggml_revision": ggml,
                "asset": update::engine_asset_name(&engine_id, platform, format),
                "bytes": 2048,
                "sha256": sha('2'),
                "format": format,
                "min_app_version": "0.51.0",
                "data_migrations": [],
            }),
        );
    }
    serde_json::json!({
        "schema": 1,
        "version": "0.51.0",
        "tag": "v0.51.0",
        "release_url": update::canonical_release_url("0.51.0"),
        "platforms": platforms,
        "engines": engines,
    })
}

#[test]
fn manifest_requires_exact_platforms_assets_migrations_and_engine_identity() {
    let bytes = serde_json::to_vec(&valid_manifest()).unwrap();
    let parsed = update::parse_manifest(&bytes, "0.51.0", "v0.51.0").unwrap();
    assert_eq!(parsed.version, "0.51.0");
    assert_eq!(parsed.platforms.len(), 4);
    assert_eq!(parsed.engines.len(), 4);
    for mutate in [
        |v: &mut serde_json::Value| {
            v["schema"] = 2.into();
        },
        |v: &mut serde_json::Value| {
            v["tag"] = "v0.51.1".into();
        },
        |v: &mut serde_json::Value| {
            v["release_url"] = "https://example.invalid/v0.51.0".into();
        },
        |v: &mut serde_json::Value| {
            v["platforms"].as_object_mut().unwrap().remove("macos-x64");
        },
        |v: &mut serde_json::Value| {
            v["engines"].as_object_mut().unwrap().remove("linux-x64");
        },
        |v: &mut serde_json::Value| {
            v["platforms"]["windows-x64"]["asset"] =
                "Utterlane-Desktop-0.51.0-windows-x64.tar.gz".into();
        },
        |v: &mut serde_json::Value| {
            v["engines"]["windows-x64"]["engine_id"] = "wrong".into();
        },
        |v: &mut serde_json::Value| {
            v["engines"]["windows-x64"]["data_migrations"] = serde_json::json!([
                {"id":"same","summary":"one"},{"id":"same","summary":"two"}]);
        },
        |v: &mut serde_json::Value| {
            v["platforms"]["linux-x64"]["data_migrations"] =
                serde_json::json!([{"id":"m","summary":"line\u{0007}break"}]);
        },
        |v: &mut serde_json::Value| {
            v["platforms"]["linux-x64"]["data_migrations"] =
                serde_json::json!([{"id":"Bad ID","summary":"summary"}]);
        },
        |v: &mut serde_json::Value| {
            v["platforms"]["linux-x64"]["data_migrations"] =
                serde_json::json!([{"id":"ok","summary":"line\nbreak"}]);
        },
        |v: &mut serde_json::Value| {
            v["platforms"]["linux-x64"]["sha256"] = "A".repeat(64).into();
        },
        |v: &mut serde_json::Value| {
            v["engines"]["linux-x64"]["min_app_version"] = "not-semver".into();
        },
        |v: &mut serde_json::Value| {
            v["extra"] = serde_json::json!(true);
        },
        |v: &mut serde_json::Value| {
            v["platforms"]["linux-x64"]["extra"] = serde_json::json!(true);
        },
        |v: &mut serde_json::Value| {
            v["platforms"]["linux-x64"]["installer"] = serde_json::json!({
                "backend":"bad backend","asset":"setup.exe","bytes":10,"sha256":sha('3')
            });
        },
    ] {
        let mut v = valid_manifest();
        mutate(&mut v);
        assert!(
            update::parse_manifest(&serde_json::to_vec(&v).unwrap(), "0.51.0", "v0.51.0").is_err()
        );
    }
    assert!(update::parse_manifest(&bytes, "0.52.0", "v0.52.0").is_err());
    assert!(update::parse_manifest(&bytes, "0.51.0", "v0.51.1").is_err());
    assert!(update::parse_release_tag("v0.51.0-rc.1").is_none());
    assert!(update::parse_release_tag("0.51.0").is_none());
    assert_eq!(
        update::parse_release_tag("v0.51.0"),
        Some(Version::parse("0.51.0").unwrap())
    );
    assert!(update::is_newer(
        &Version::new(0, 50, 0),
        &Version::new(0, 51, 0)
    ));
    assert!(update::is_newer(
        &Version::parse("0.51.0-rc.1").unwrap(),
        &Version::parse("0.51.0").unwrap()
    ));
    assert!(!update::is_newer(
        &Version::new(0, 51, 0),
        &Version::new(0, 51, 0)
    ));
    assert_eq!(
        update::app_asset_name("0.51.0", "macos-arm64", ArchiveFormat::TarGz),
        "Utterlane-Desktop-0.51.0-macos-arm64.tar.gz"
    );
    assert_eq!(
        update::engine_asset_name(
            "crispasr-aaaaaaaaaaaa-ggml-bbbbbbbbbbbb",
            "windows-x64",
            ArchiveFormat::Zip
        ),
        "Utterlane-CrispASR-crispasr-aaaaaaaaaaaa-ggml-bbbbbbbbbbbb-windows-x64.zip"
    );
    assert_eq!(
        update::release_download_url("0.51.0", "asset.zip"),
        "https://github.com/Utterlane/Utterlane-Desktop/releases/download/v0.51.0/asset.zip"
    );
}

#[test]
fn manifest_accepts_declared_migrations_and_installer_metadata() {
    let mut value = valid_manifest();
    let migrations = serde_json::json!([
        {"id": "settings-v2", "summary": "Update settings layout"},
        {"id": "catalog.v2_x", "summary": "Refresh the model catalog"}
    ]);
    value["platforms"]["windows-x64"]["data_migrations"] = migrations.clone();
    value["platforms"]["windows-x64"]["installer"] = serde_json::json!({
        "backend": "msix", "asset": "Utterlane-Desktop-0.51.0-windows-x64.msix",
        "bytes": 5000, "sha256": sha('4')
    });
    value["engines"]["windows-x64"]["data_migrations"] = migrations;
    let parsed = update::parse_manifest(
        &serde_json::to_vec(&value).unwrap(),
        "0.51.0",
        "v0.51.0",
    )
    .unwrap();
    assert_eq!(parsed.platforms["windows-x64"].data_migrations.len(), 2);
    assert_eq!(parsed.engines["windows-x64"].data_migrations.len(), 2);
    assert_eq!(
        parsed.platforms["windows-x64"].installer.as_ref().unwrap().backend,
        "msix"
    );
    // JSON serialization uses the fixed keys and archive formats.
    let json = serde_json::to_value(&parsed).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!(json["platforms"]["windows-x64"]["format"], "zip");
    assert_eq!(json["engines"]["linux-x64"]["format"], "tar.gz");
    assert!(json["platforms"]["windows-x64"]["installer"].is_object());
}

#[test]
fn model_types_roundtrip_and_migration_validation_is_explicit() {
    let valid = vec![DataMigration {
        id: "settings-v2".into(),
        summary: "Update settings layout".into(),
    }];
    update::validate_data_migrations(&valid).unwrap();
    update::validate_data_migrations(&[]).unwrap();
    for bad in [
        DataMigration {
            id: "".into(),
            summary: "ok".into(),
        },
        DataMigration {
            id: "UPPER".into(),
            summary: "ok".into(),
        },
        DataMigration {
            id: "ok".into(),
            summary: "".into(),
        },
        DataMigration {
            id: "ok".into(),
            summary: " padded".into(),
        },
        DataMigration {
            id: "ok".into(),
            summary: "x".repeat(201),
        },
    ] {
        assert!(update::validate_data_migrations(&[bad]).is_err());
    }
    let app = update::AppRelease {
        asset: "a.zip".into(),
        bytes: 1,
        sha256: sha('a'),
        format: ArchiveFormat::Zip,
        installer: None,
        data_migrations: vec![],
    };
    let engine = EngineRelease {
        engine_id: "crispasr-aaaaaaaaaaaa-ggml-bbbbbbbbbbbb".into(),
        version: "CrispASR 1.2.3".into(),
        crispasr_revision: "a".repeat(40),
        ggml_revision: "b".repeat(40),
        asset: "e.zip".into(),
        bytes: 2,
        sha256: sha('b'),
        format: ArchiveFormat::Zip,
        min_app_version: "0.51.0".into(),
        data_migrations: vec![],
    };
    let manifest = UpdateManifest {
        schema: 1,
        version: "0.51.0".into(),
        tag: "v0.51.0".into(),
        release_url: update::canonical_release_url("0.51.0"),
        platforms: BTreeMap::from([("windows-x64".into(), app)]),
        engines: BTreeMap::from([("windows-x64".into(), engine)]),
    };
    let value = serde_json::to_value(&manifest).unwrap();
    let back: UpdateManifest = serde_json::from_value(value).unwrap();
    assert_eq!(back, manifest);
    assert!(update::UpdateError::Cancelled.is_cancelled());
    assert!(update::UpdateError::RateLimited.user_message().len() <= 160);
}
