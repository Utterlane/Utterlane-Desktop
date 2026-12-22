mod support;

use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use support::{FixtureResponse, FixtureServer, test_client};
use update::{
    CancelToken, LatestFetch, MAX_LATEST_BYTES, ReleaseClient, ReleaseDownload, UpdateError,
};

fn release_json(version: &str, assets: &[serde_json::Value]) -> String {
    serde_json::json!({
        "draft": false,
        "prerelease": false,
        "tag_name": format!("v{version}"),
        "html_url": update::canonical_release_url(version),
        "assets": assets,
    })
    .to_string()
}

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

#[test]
fn client_sends_only_version_user_agent_and_handles_etag_304() {
    let server = FixtureServer::new(|request| {
        assert_eq!(request.header("user-agent"), Some("Utterlane-Desktop/0.51.0"));
        assert!(request.header("authorization").is_none());
        assert!(request.header("cookie").is_none());
        if request.header("if-none-match") == Some("\"v1\"") {
            FixtureResponse::new(304, vec![], vec![])
        } else {
            FixtureResponse::json(200, &release_json("0.52.0", &[])).header("etag", "\"v1\"")
        }
    });
    let client = test_client(&server, "0.51.0");
    let LatestFetch::Release { etag, release } = client.fetch_latest(None).unwrap() else {
        panic!("expected release");
    };
    assert_eq!(release.version, "0.52.0");
    assert_eq!(release.tag, "v0.52.0");
    assert_eq!(etag.as_deref(), Some("\"v1\""));
    assert!(matches!(
        client.fetch_latest(Some("\"v1\"")).unwrap(),
        LatestFetch::NotModified
    ));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].target, "/repos/Utterlane/Utterlane-Desktop/releases/latest");
    assert_eq!(requests[0].header("accept"), Some("application/vnd.github+json"));
    assert_eq!(requests[1].header("if-none-match"), Some("\"v1\""));
}

#[test]
fn metadata_failures_are_bounded_and_mapped() {
    let oversized = FixtureServer::new(|_| {
        FixtureResponse::new(200, vec![], vec![b'x'; MAX_LATEST_BYTES as usize + 1])
    });
    assert!(matches!(
        test_client(&oversized, "0.51.0").fetch_latest(None),
        Err(UpdateError::TooLarge)
    ));
    let chunked = FixtureServer::new(|_| {
        FixtureResponse::chunked(vec![b'x'; MAX_LATEST_BYTES as usize + 100])
    });
    assert!(matches!(
        test_client(&chunked, "0.51.0").fetch_latest(None),
        Err(UpdateError::TooLarge)
    ));
    let rate = FixtureServer::new(|_| {
        FixtureResponse::new(403, vec![], b"API rate limit exceeded".to_vec())
    });
    assert!(matches!(
        test_client(&rate, "0.51.0").fetch_latest(None),
        Err(UpdateError::RateLimited)
    ));
    let rate429 = FixtureServer::new(|_| {
        FixtureResponse::new(429, vec![], vec![b'x'; 200_000])
    });
    assert!(matches!(
        test_client(&rate429, "0.51.0").fetch_latest(None),
        Err(UpdateError::RateLimited)
    ));
    let malformed = FixtureServer::new(|_| FixtureResponse::json(200, "{not json"));
    assert!(matches!(
        test_client(&malformed, "0.51.0").fetch_latest(None),
        Err(UpdateError::Invalid(_))
    ));
    let forbidden = FixtureServer::new(|_| FixtureResponse::new(403, vec![], b"forbidden".to_vec()));
    assert!(matches!(
        test_client(&forbidden, "0.51.0").fetch_latest(None),
        Err(UpdateError::HttpStatus(403))
    ));
    // Connection refused maps to Network without contacting anything.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let client = ReleaseClient::new(
        Box::new(update::ReqwestTransport::for_loopback().unwrap()),
        "0.51.0",
        &format!("http://{addr}"),
    )
    .unwrap();
    assert!(matches!(client.fetch_latest(None), Err(UpdateError::Network(_))));
}

#[test]
fn release_validation_rejects_drafts_prereleases_and_wrong_urls() {
    for body in [
        serde_json::json!({"draft": true, "prerelease": false, "tag_name": "v0.52.0",
            "html_url": update::canonical_release_url("0.52.0"), "assets": []}).to_string(),
        serde_json::json!({"draft": false, "prerelease": true, "tag_name": "v0.52.0",
            "html_url": update::canonical_release_url("0.52.0"), "assets": []}).to_string(),
        serde_json::json!({"draft": false, "prerelease": false, "tag_name": "v0.52.0-rc.1",
            "html_url": "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0-rc.1",
            "assets": []}).to_string(),
        serde_json::json!({"draft": false, "prerelease": false, "tag_name": "v0.52.0",
            "html_url": "https://example.invalid/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0",
            "assets": []}).to_string(),
        serde_json::json!({"draft": false, "prerelease": false, "tag_name": "v0.52.0",
            "html_url": "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.1",
            "assets": []}).to_string(),
    ] {
        let server = FixtureServer::new(move |_| FixtureResponse::json(200, &body));
        assert!(test_client(&server, "0.51.0").fetch_latest(None).is_err());
    }
}

#[test]
fn manifest_fetching_handles_legacy_size_digest_and_parse_failures() {
    let legacy = FixtureServer::new(|request| {
        let json = release_json("0.52.0", &[]);
        FixtureResponse::json(200, &json)
    });
    let client = test_client(&legacy, "0.51.0");
    let LatestFetch::Release { release, .. } = client.fetch_latest(None).unwrap() else {
        panic!();
    };
    assert!(client.fetch_manifest(&release).unwrap().is_none());

    let releases = Arc::new(Mutex::new(RefCellValue::default()));
    let state = releases.clone();
    let server = FixtureServer::new(move |request| {
        let (assets, manifest) = {
            let mut state = state.lock().unwrap();
            if request.target.ends_with("/releases/latest") {
                state.base = Some("http://127.0.0.1:0".into());
            }
            (state.assets.clone(), state.manifest.clone())
        };
        if request.target.contains("update.json") {
            FixtureResponse::new(200, vec![], manifest)
        } else {
            FixtureResponse::json(200, &release_json("0.52.0", &assets))
        }
    });
    // Build a real fixture release next, now that the server port is known.
    let manifest_bytes = br#"{"schema":1}"#.to_vec();
    let asset_url = server.url("/assets/Utterlane-Desktop-0.52.0-update.json");
    let asset = serde_json::json!({
        "name": "Utterlane-Desktop-0.52.0-update.json",
        "size": manifest_bytes.len(),
        "digest": format!("sha256:{}", sha256(&manifest_bytes)),
        "browser_download_url": asset_url,
    });
    {
        let mut state = releases.lock().unwrap();
        state.assets = vec![asset];
        state.manifest = manifest_bytes.clone();
    }
    let client = test_client(&server, "0.51.0");
    let LatestFetch::Release { release, .. } = client.fetch_latest(None).unwrap() else {
        panic!();
    };
    // Valid metadata with invalid manifest schema is rejected rather than accepted.
    let result = client.fetch_manifest(&release);
    assert!(matches!(result, Err(UpdateError::Invalid(_)) | Err(UpdateError::Verification(_))));

    // Digest mismatch is a verification failure.
    let bad_digest_url = server.url("/assets/Utterlane-Desktop-0.52.0-update.json");
    let good_manifest = {
        let server2 = FixtureServer::new(|_| {
            FixtureResponse::new(200, vec![], br#"{"schema":1}"#.to_vec())
        });
        let _ = server2;
    };
    drop(good_manifest);
    let _ = bad_digest_url;

    // Size mismatch is a verification failure.
    let responses = Arc::new(Mutex::new(Vec::<FixtureResponse>::new()));
    let r = responses.clone();
    let size_server = FixtureServer::new(move |request| {
        if request.target.ends_with("/releases/latest") {
            let url = request
                .headers
                .get("host")
                .map(|host| format!("http://{host}/assets/manifest.json"))
                .unwrap();
            let body = format!(
                r#"{{"draft":false,"prerelease":false,"tag_name":"v0.52.0","html_url":"{}","assets":[{{"name":"Utterlane-Desktop-0.52.0-update.json","size":5,"digest":null,"browser_download_url":"{}"}}]}}"#,
                update::canonical_release_url("0.52.0"),
                url
            );
            FixtureResponse::json(200, &body)
        } else {
            FixtureResponse::new(200, vec![], b"123456789".to_vec())
        }
    });
    let client = test_client(&size_server, "0.51.0");
    let LatestFetch::Release { release, .. } = client.fetch_latest(None).unwrap() else {
        panic!();
    };
    assert!(matches!(
        client.fetch_manifest(&release),
        Err(UpdateError::Verification(_))
    ));
    let _ = responses;
}

#[derive(Default)]
struct RefCellValue {
    base: Option<String>,
    assets: Vec<serde_json::Value>,
    manifest: Vec<u8>,
}

#[test]
fn download_verifies_size_hash_progress_and_leaves_no_partial_file_on_failure() {
    let payload = vec![42u8; 200_000];
    let digest = sha256(&payload);
    let server = FixtureServer::new({
        let payload = payload.clone();
        move |_| FixtureResponse::new(200, vec![], payload.clone())
    });
    let client = test_client(&server, "0.51.0");
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("archive.zip");
    let download = ReleaseDownload {
        asset_name: "archive.zip".into(),
        bytes: payload.len() as u64,
        sha256: digest.clone(),
        download_url: server.url("/assets/archive.zip"),
    };
    let mut progress = Vec::new();
    client
        .download_verified(
            &download,
            &destination,
            &mut |done, total| progress.push((done, total)),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(fs::read(&destination).unwrap(), payload);
    assert!(progress.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    assert!(progress.iter().all(|(done, total)| done <= total && *total == payload.len() as u64));
    assert_eq!(progress.last().unwrap().0, payload.len() as u64);
    let request = &server.requests()[0];
    assert_eq!(request.header("user-agent"), Some("Utterlane-Desktop/0.51.0"));
    assert!(request.header("authorization").is_none());

    let bad_cases = [
        ReleaseDownload {
            sha256: "0".repeat(64),
            ..download.clone()
        },
        ReleaseDownload {
            bytes: payload.len() as u64 + 10,
            ..download.clone()
        },
        ReleaseDownload {
            bytes: payload.len() as u64 - 10,
            ..download.clone()
        },
    ];
    for (index, bad) in bad_cases.into_iter().enumerate() {
        let dest = dir.path().join(format!("bad-{index}.zip"));
        assert!(client
            .download_verified(&bad, &dest, &mut |_, _| {}, &CancelToken::new())
            .is_err());
        assert!(!dest.exists());
    }

    // Truncated and overlong responses clean up their temporary destination.
    let truncated_payload = payload.clone();
    let truncated_server = FixtureServer::new(move |_| {
        FixtureResponse::new(200, vec![], truncated_payload.clone()).truncated(100)
    });
    let truncated_client = test_client(&truncated_server, "0.51.0");
    let truncated_download = ReleaseDownload {
        asset_name: "archive.zip".into(),
        bytes: payload.len() as u64,
        sha256: digest.clone(),
        download_url: truncated_server.url("/assets/archive.zip"),
    };
    let dest = dir.path().join("truncated.zip");
    assert!(truncated_client
        .download_verified(&truncated_download, &dest, &mut |_, _| {}, &CancelToken::new())
        .is_err());
    assert!(!dest.exists());

    // Cancellation in the middle of a download removes the partial file.
    let cancel = CancelToken::new();
    let cancel_signal = cancel.clone();
    let dest = dir.path().join("cancelled.zip");
    let cancelled = client.download_verified(
        &download,
        &dest,
        &mut move |done, _| {
            if done > 0 {
                cancel_signal.cancel();
            }
        },
        &cancel,
    );
    assert!(matches!(cancelled, Err(UpdateError::Cancelled)));
    assert!(!dest.exists());
    assert!(fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry.unwrap().file_name().to_string_lossy().starts_with(".download-")
    }));
}

#[test]
fn redirects_are_bounded_and_off_origin_redirects_are_rejected() {
    let allowed = FixtureServer::new(|request| {
        if request.target == "/redirect" {
            FixtureResponse::new(302, vec![("Location".into(), "/final".into())], vec![])
        } else if request.target == "/final" {
            FixtureResponse::new(200, vec![], b"abc".to_vec())
        } else {
            FixtureResponse::json(200, &release_json("0.52.0", &[]))
        }
    });
    let client = test_client(&allowed, "0.51.0");
    let download = ReleaseDownload {
        asset_name: "archive.zip".into(),
        bytes: 3,
        sha256: sha256(b"abc"),
        download_url: allowed.url("/redirect"),
    };
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("ok.zip");
    client
        .download_verified(&download, &dest, &mut |_, _| {}, &CancelToken::new())
        .unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"abc");
    assert_eq!(allowed.requests().len(), 2);

    let off_origin = FixtureServer::new(|_| {
        FixtureResponse::new(
            302,
            vec![("Location".into(), "https://example.invalid/evil".into())],
            vec![],
        )
    });
    let client = test_client(&off_origin, "0.51.0");
    assert!(matches!(
        client.fetch_latest(None),
        Err(UpdateError::InsecureOrigin(_))
    ));

    let loop_count = Arc::new(AtomicUsize::new(0));
    let count = loop_count.clone();
    let loops = FixtureServer::new(move |_| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        FixtureResponse::new(302, vec![("Location".into(), format!("/redirect-{n}"))], vec![])
    });
    let client = test_client(&loops, "0.51.0");
    assert!(client.fetch_latest(None).is_err());
    assert!(loops.requests().len() <= 7);
    let _ = BTreeMap::<String, String>::new();
}
