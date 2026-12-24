use capture_store::{PcmFormat, Store};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use utterlane_desktop::{
    notes::{Destination, NotesPreferences},
    settings::Settings,
};

fn run_cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
        .arg("--data-dir")
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

fn live_settings(root: &Path) -> Settings {
    let notes_destination = root.join("notes-out");
    fs::create_dir_all(&notes_destination).unwrap();
    Settings {
        keep_history: true,
        keep_audio: false,
        engine: Some(root.join("missing-engine.exe")),
        model: Some(root.join("model.gguf")),
        microphone: Some("Utterlane missing CLI microphone".into()),
        notes: Some(
            NotesPreferences::selected(
                Destination::Folder(notes_destination),
                String::new(),
                "\n".into(),
            )
            .unwrap(),
        ),
        ..Default::default()
    }
}

fn receipts(root: &Path) -> Vec<(String, Value)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("trackset-") {
            continue;
        }
        let path = entry.path().join("routes.json");
        if !path.is_file() {
            continue;
        }
        let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let take = value["take_id"].as_str().unwrap().to_owned();
        found.push((take, value));
    }
    found
}

fn journal(root: &Path, take: &str, pcm: &[i16], segment: Option<(u64, u64, &str)>) {
    let mut recorder = Store::open(root)
        .unwrap()
        .start(
            take,
            PcmFormat {
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
    recorder.append_pcm(pcm).unwrap();
    if let Some((start, end, text)) = segment {
        recorder.commit_segment(start, end, text).unwrap();
    }
    recorder.finish().unwrap();
}

#[test]
fn cli_record_and_notes_record_persist_streamed_live_provenance() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    live_settings(root).save(root).unwrap();
    for args in [&["record"][..], &["notes", "record"][..]] {
        let output = run_cli(root, args);
        assert!(
            !output.status.success(),
            "a missing microphone must fail cleanly: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let mut receipts = receipts(root);
    receipts.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(receipts.len(), 2, "record and notes record each own a route receipt");
    assert!(receipts.iter().any(|(take, _)| take.starts_with("take-v2-")));
    assert!(receipts.iter().any(|(take, _)| take.starts_with("notes-v2-")));
    for (take, receipt) in receipts {
        assert_eq!(
            receipt["streamed_live"], true,
            "{take} must retain live streaming provenance"
        );
    }
}

#[test]
fn cli_transcribe_respects_streamed_provenance_for_empty_and_prefix_takes() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    live_settings(root).save(root).unwrap();

    let empty = "notes-v2-42";
    let prefix = "take-v2-43";
    for (take, live) in [(empty, false), (prefix, true)] {
        let group = root.join(format!("trackset-{take}"));
        fs::create_dir_all(&group).unwrap();
        let receipt = serde_json::json!({
            "version": 2,
            "take_id": take,
            "started_unix_ms": 1,
            "language": null,
            "streamed_live": true,
            "retention": {
                "text": "OneHour",
                "audio": null,
                "import_max_seconds": null,
                "import_max_mb": null
            },
            "tracks": [{"journal_id": take, "source": {"Input": null}}]
        });
        fs::write(group.join("routes.json"), serde_json::to_vec(&receipt).unwrap()).unwrap();
        if live {
            journal(root, take, &[1200; 16_000], Some((0, 16_000, "live committed prefix")));
        } else {
            journal(root, take, &[1200; 16_000], None);
        }
    }

    let output = run_cli(root, &["transcribe", empty]);
    assert!(
        output.status.success(),
        "empty streamed take must not invoke the missing engine: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains(&format!("take-{empty}")), "{stdout}");
    assert!(stderr.contains("not replayed"), "{stderr}");
    let manifest: Value = serde_json::from_slice(
        &fs::read(root.join(format!("transcription-jobs/take-{empty}/job.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["streamed_live"], true);
    assert!(manifest["capture_warning"].is_null());

    let output = run_cli(root, &["transcribe", prefix]);
    assert!(
        output.status.success(),
        "prefix streamed take must publish committed words without the missing engine: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("live committed prefix"), "{stdout}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("missing-engine"));

    // A persisted live warning reaches the CLI result and survives job reopen.
    // Simulate a fresh prefix job manifest from the same recorded take (the prior CLI run committed the first job).
    let warning = "Live recognition failed: Decode a timed speech window: resident speech worker reported an error. Committed words were kept without replaying saved audio.";
    let second = "take-v2-44";
    let group = root.join(format!("trackset-{second}"));
    fs::create_dir_all(&group).unwrap();
    let receipt = serde_json::json!({
        "version": 2,
        "take_id": second,
        "started_unix_ms": 1,
        "language": null,
        "streamed_live": true,
        "retention": {
            "text": "OneHour",
            "audio": null,
            "import_max_seconds": null,
            "import_max_mb": null
        },
        "tracks": [{"journal_id": second, "source": {"Input": null}}]
    });
    fs::write(group.join("routes.json"), serde_json::to_vec(&receipt).unwrap()).unwrap();
    journal(root, second, &[1200; 16_000], Some((0, 16_000, "warned prefix")));
    fs::write(
        root.join(format!("capture-live-warning-{second}.json")),
        serde_json::to_vec(&serde_json::json!({"version": 1, "warning": warning})).unwrap(),
    )
    .unwrap();
    let output = run_cli(root, &["transcribe", second]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Live recognition failed"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("warned prefix"));
    let reopened = run_cli(root, &["result", &format!("take-{second}")]);
    assert!(reopened.status.success());
    assert!(
        String::from_utf8_lossy(&reopened.stderr).contains("Live recognition failed"),
        "reopened result must retain the warning: {}",
        String::from_utf8_lossy(&reopened.stderr)
    );
    assert_eq!(
        fs::read(root.join(format!("transcription-jobs/take-{second}/job.json")))
            .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap()["capture_warning"]
                .as_str()
                .is_some_and(|value| value.contains("Live recognition failed")))
            .unwrap(),
        true
    );
}
