use capture_store::{PcmFormat, Store};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
        .arg("--data-dir")
        .arg(root)
        .arg("notes")
        .args(args)
        .output()
        .unwrap()
}
fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn take(root: &Path, id: &str, text: &str) {
    let mut r = Store::open(root)
        .unwrap()
        .start(
            id,
            PcmFormat {
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
    r.append_pcm(&[1, 2]).unwrap();
    r.commit_segment(0, 2, text).unwrap();
    r.finish().unwrap();
}

#[test]
fn restarted_cli_honors_snapshot_order_prefix_separator_and_conflict_fallback() {
    let private = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = private.path();
    let book = dest.path().join("inbox.md");
    fs::write(&book, "Existing").unwrap();
    let a = "take-946728000000000000";
    let b = "take-946728060000000000";
    take(root, a, "First");
    take(root, b, "Second");
    ok(
        root,
        &[
            "configure",
            "notebook",
            book.to_str().unwrap(),
            "## {date} {time}\n",
            "\n---\n",
        ],
    );
    ok(root, &["prepare", a]);
    ok(root, &["prepare", b]);
    ok(
        root,
        &[
            "configure",
            "folder",
            dest.path().to_str().unwrap(),
            "ignored",
            "!",
        ],
    );
    assert!(!run(root, &["deliver", b, "--segments"]).status.success());
    assert_eq!(fs::read_to_string(&book).unwrap(), "Existing");
    ok(root, &["deliver", a, "--segments"]);
    ok(root, &["deliver", b, "--segments"]);
    let output = fs::read_to_string(&book).unwrap();
    assert!(output.contains("2000-01-0") && !output.contains("{time}"));
    assert!(
        output.starts_with("Existing\n---\n## ")
            && output.contains("First\n---\n## ")
            && output.ends_with("Second")
    );
    ok(root, &["deliver", a, "--segments"]);
    assert_eq!(fs::read_to_string(&book).unwrap(), output);
    let receipt = root.join("notes").join(format!("note-{a}"));
    assert!(!receipt.join("body.json").exists());
    assert!(!receipt.join("markdown-delivery.json").exists());
    assert!(!run(root, &["text", a]).status.success());
    // No finished recognition result exists. A receipt-only retry still succeeds.
    ok(root, &["deliver", a]);
    let c = "take-946728120000000000";
    take(root, c, "Third");
    ok(root, &["configure", "notebook", book.to_str().unwrap()]);
    ok(root, &["prepare", c]);
    fs::write(&book, "External edit").unwrap();
    assert!(!run(root, &["deliver", c, "--segments"]).status.success());
    assert_eq!(fs::read_to_string(&book).unwrap(), "External edit");
    assert!(ok(root, &["text", c]).contains("Third"));
    ok(root, &["discard", c, "--confirm"]);
    ok(root, &["discard", c, "--confirm"]);
    assert!(!run(root, &["text", c]).status.success());
    assert!(!run(root, &["deliver", c, "--segments"]).status.success());
    assert_eq!(fs::read_to_string(&book).unwrap(), "External edit");
}

#[test]
fn split_files_are_unique_and_never_adopt_or_overwrite_existing_files() {
    let private = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = private.path();
    ok(
        root,
        &[
            "configure",
            "folder",
            dest.path().to_str().unwrap(),
            "Note: ",
        ],
    );
    let a = "take-946728000000000000";
    let b = "take-946728060000000000";
    for id in [a, b] {
        take(root, id, "Hello");
        ok(root, &["prepare", id]);
    }
    let collision = dest.path().join(format!("{a}.md"));
    fs::write(&collision, "Unrelated").unwrap();
    assert!(!run(root, &["deliver", a, "--segments"]).status.success());
    assert!(ok(root, &["text", a]).contains("Note: Hello"));
    assert_eq!(fs::read_to_string(collision).unwrap(), "Unrelated");
    // A completed recognition result, different from the stored segment, is the default source.
    let job = root.join("transcription-jobs").join(format!("take-{b}"));
    fs::create_dir_all(&job).unwrap();
    fs::write(
        job.join("result.json"),
        r#"{"raw":"hello","corrected":"Hello, corrected.","recovery_warning":null}"#,
    )
    .unwrap();
    ok(root, &["deliver", b]);
    ok(root, &["deliver", b]);
    assert_eq!(
        fs::read_to_string(dest.path().join(format!("{b}.md"))).unwrap(),
        "Note: Hello, corrected."
    );
}

#[test]
fn explicit_prepare_understands_versioned_plain_and_notes_ids_after_relaunch() {
    let private = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = private.path();
    ok(
        root,
        &[
            "configure",
            "folder",
            dest.path().to_str().unwrap(),
            "{date} ",
        ],
    );
    for id in ["take-v2-946728000000000000", "notes-v2-946728060000000000"] {
        take(root, id, "Saved words");
        ok(root, &["prepare", id]);
        ok(root, &["deliver", id, "--segments"]);
        ok(root, &["deliver", id, "--segments"]);
        let note = fs::read_to_string(dest.path().join(format!("{id}.md"))).unwrap();
        assert!(note.starts_with("2000-01-0"), "{note}");
        assert_eq!(note.matches("Saved words").count(), 1);
    }
}
