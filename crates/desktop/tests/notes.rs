use std::fs;
use tempfile::tempdir;
use utterlane_desktop::notes::deliver;
use utterlane_desktop::notes::{self, Destination, NotesPreferences};

#[test]
fn retry_after_interrupted_write_finishes_the_suffix_only() {
    let root = tempdir().unwrap();
    let path = root.path().join("inbox.md");
    let receipt = root.path().join("take1");
    // A legacy intent without a completion receipt is the state left by an interrupted append.
    fs::write(&path, "Earlier\n---\n## T").unwrap();
    fs::create_dir(&receipt).unwrap();
    fs::write(
        receipt.join("markdown-delivery.json"),
        serde_json::to_vec(&serde_json::json!({
            "destination": path.canonicalize().unwrap(), "offset": 7, "preceding": b"Earlier",
            "addition": "\n---\n## Today\nSome words"
        }))
        .unwrap(),
    )
    .unwrap();
    deliver(&receipt, &path, "\n---\n", "## Today\nSome words").unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .map(|mut f| {
            use std::io::Write;
            f.write_all(b"\nAn external addition").unwrap();
        })
        .unwrap();
    deliver(&receipt, &path, "\n---\n", "## Today\nSome words").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "Earlier\n---\n## Today\nSome words\nAn external addition"
    );
}

#[test]
fn conflicting_external_edit_is_kept_and_retry_returns_an_error() {
    let root = tempdir().unwrap();
    let path = root.path().join("new.md");
    let receipt = root.path().join("take2");
    deliver(&receipt, &path, "\n\n", "First").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "First");
    fs::write(&path, "Edited").unwrap();
    assert!(deliver(&receipt, &path, "\n\n", "First").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "Edited");
}

#[test]
fn verified_direct_export_does_not_keep_notebook_or_note_or_repair_user_edits() {
    let root = tempdir().unwrap();
    let path = root.path().join("private.md");
    let receipt = root.path().join("delivery");
    fs::write(&path, "Private previous entry").unwrap();
    deliver(&receipt, &path, "\n", "Secret note").unwrap();
    for entry in fs::read_dir(&receipt).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("Secret note"));
        assert!(!String::from_utf8_lossy(&bytes).contains("preceding"));
    }
    fs::write(&path, "Private previous entry\nSec").unwrap();
    assert!(deliver(&receipt, &path, "\n", "Secret note").is_err());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "Private previous entry\nSec"
    );
}

#[test]
fn legacy_completion_cleanup_is_targeted_resumable_and_never_replays_edits() {
    let private = tempdir().unwrap();
    let external = tempdir().unwrap();
    let book = external.path().join("notes.md");
    fs::write(&book, "Earlier").unwrap();
    let root = private.path();
    let prefs =
        NotesPreferences::selected(Destination::Notebook(book.clone()), "".into(), "\n".into())
            .unwrap();
    notes::prepare(root, "owned", std::time::SystemTime::now(), &prefs).unwrap();
    notes::deliver_take(root, "owned", Some("Secret")).unwrap();
    let dir = root.join("notes/note-owned");
    fs::write(dir.join("body.json"), r#""Secret""#).unwrap();
    // A non-file at a reserved name is not permission to recursively erase its contents.
    let unexpected = dir.join("markdown-delivery.json");
    fs::create_dir(&unexpected).unwrap();
    fs::write(unexpected.join("user"), "preserve").unwrap();
    fs::write(dir.join("unknown"), "preserve").unwrap();
    fs::write(&book, "I edited my notebook").unwrap();
    assert!(notes::cleanup_confirmed(root, "owned").is_err());
    assert!(unexpected.join("user").is_file());
    fs::rename(unexpected, dir.join("preserved-directory")).unwrap();
    for _ in 0..2 {
        assert!(notes::cleanup_confirmed(root, "owned").unwrap());
        assert!(notes::deliver_take(root, "owned", Some("new")).is_err());
        assert!(!dir.join("body.json").exists());
    }
    assert_eq!(fs::read_to_string(dir.join("unknown")).unwrap(), "preserve");
    assert_eq!(fs::read_to_string(&book).unwrap(), "I edited my notebook");
}

#[test]
fn uncertain_append_keeps_exact_text_until_explicit_discard() {
    let private = tempdir().unwrap();
    let external = tempdir().unwrap();
    let root = private.path();
    let path = external.path().join("notes.md");
    fs::write(&path, "Earlier").unwrap();
    let prefs =
        NotesPreferences::selected(Destination::Notebook(path.clone()), "".into(), "\n".into())
            .unwrap();
    notes::prepare(root, "a", std::time::SystemTime::now(), &prefs).unwrap();
    let dir = root.join("notes/note-a");
    fs::write(dir.join("body.json"), r#""Secret""#).unwrap();
    fs::write(
        dir.join("markdown-delivery.json"),
        serde_json::to_vec(&serde_json::json!({
            "destination": path.canonicalize().unwrap(), "offset": 7, "preceding": b"Earlier",
            "addition": "\nSecret"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(&path, "Earlier\nUser edit").unwrap();
    assert!(notes::deliver_take(root, "a", None).is_err());
    assert!(!notes::cleanup_confirmed(root, "a").unwrap());
    notes::skip(root, "a").unwrap();
    assert_eq!(notes::text(root, "a").unwrap(), "Secret");
    fs::write(dir.join("discarded.json"), "false").unwrap();
    assert!(notes::cleanup_confirmed(root, "a").is_err());
    assert!(dir.join("body.json").is_file());
    fs::remove_file(dir.join("discarded.json")).unwrap();
    for _ in 0..2 {
        notes::discard(root, "a").unwrap();
        assert!(notes::deliver_take(root, "a", Some("Do not restage")).is_err());
        assert!(!dir.join("body.json").exists() && !dir.join("markdown-delivery.json").exists());
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), "Earlier\nUser edit");
}
