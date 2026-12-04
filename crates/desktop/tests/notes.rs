use std::fs;
use tempfile::tempdir;
use utterlane_desktop::notes::deliver;
use utterlane_desktop::notes::{self, Destination, NotesPreferences};

#[test]
fn result_projection_uses_private_receipts_even_when_the_notebook_is_unavailable() {
    let root = tempdir().unwrap();
    let book = root.path().join("chosen.md");
    fs::write(&book, "Unrelated entry").unwrap();
    let selected = book.canonicalize().unwrap();
    let prefs = NotesPreferences::selected(
        Destination::Notebook(book.clone()),
        "## Entry\n".into(),
        "\n---\n".into(),
    )
    .unwrap();
    notes::prepare(root.path(), "notes-a", std::time::SystemTime::now(), &prefs).unwrap();
    fs::rename(&book, root.path().join("moved.md")).unwrap();
    assert!(notes::deliver_take(root.path(), "notes-a", Some("Final text")).is_err());
    let projected = notes::delivery_state(root.path(), "notes-a").unwrap();
    assert_eq!(projected.destination, selected);
    assert_eq!(projected.state, notes::DeliveryState::Uncertain);
    assert!(projected.has_staged_entry);
    assert_eq!(
        notes::prepared_entry(root.path(), "notes-a", || panic!("Use the frozen entry")).unwrap(),
        "## Entry\nFinal text"
    );
    assert_eq!(fs::read(root.path().join("moved.md")).unwrap(), b"Unrelated entry");
    assert!(!book.exists());
}

#[test]
fn notebook_unavailable_at_start_preserves_destination_and_entry_without_appending() {
    let root = tempdir().unwrap();
    let book = root.path().join("chosen.md");
    fs::write(&book, "Unrelated entry").unwrap();
    let prefs = NotesPreferences::selected(
        Destination::Notebook(book.clone()), "## Entry\n".into(), "\n\n".into(),
    ).unwrap();
    let moved = root.path().join("moved.md");
    fs::rename(&book, &moved).unwrap();
    assert!(notes::prepare(root.path(), "notes-a", std::time::SystemTime::now(), &prefs).is_err());
    let destination = notes::prepare_for_capture(root.path(), "notes-a", std::time::SystemTime::now(), &prefs).unwrap();
    fs::rename(moved, &book).unwrap();
    let projected = notes::delivery_state(root.path(), "notes-a").unwrap();
    assert_eq!(projected.destination, destination);
    assert_eq!(projected.state, notes::DeliveryState::Uncertain);
    assert!(!projected.can_retry && !projected.has_staged_entry);
    assert_eq!(
        notes::prepared_entry(root.path(), "notes-a", || Ok("Final text".into())).unwrap(),
        "## Entry\nFinal text"
    );
    assert!(notes::deliver_take(root.path(), "notes-a", Some("Final text")).is_err());
    assert_eq!(fs::read(&book).unwrap(), b"Unrelated entry");
}

#[test]
fn retry_recognizes_a_complete_unconfirmed_append_and_preserves_a_later_entry() {
    let root = tempdir().unwrap();
    let path = root.path().join("notebook.md");
    fs::write(&path, "Earlier entry").unwrap();
    let prefs = NotesPreferences::selected(
        Destination::Notebook(path.clone()), "## Entry\n".into(), "\n---\n".into(),
    ).unwrap();
    notes::prepare(root.path(), "notes-a", std::time::SystemTime::now(), &prefs).unwrap();
    let dir = root.path().join("notes/note-notes-a");
    let plan: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("plan.json")).unwrap()).unwrap();
    fs::write(dir.join("body.json"), serde_json::to_vec("## Entry\nExact words").unwrap()).unwrap();
    fs::write(dir.join("markdown-delivery.json"), serde_json::json!({
        "destination": plan["path"], "offset": 13, "preceding": [],
        "addition": "\n---\n## Entry\nExact words", "original": plan["baseline"],
    }).to_string()).unwrap();
    let original = b"Earlier entry\n---\n## Entry\nExact words\nAnother person's entry";
    fs::write(&path, original).unwrap();
    for _ in 0..2 {
        notes::deliver_take(root.path(), "notes-a", None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
    }
    let projected = notes::delivery_state(root.path(), "notes-a").unwrap();
    assert_eq!(projected.state, notes::DeliveryState::Confirmed);
    assert!(!projected.has_staged_entry && !projected.can_retry);
}

#[test]
fn legacy_managed_retry_checks_for_an_edit_before_the_saved_boundary() {
    let root = tempdir().unwrap();
    let book = root.path().join("notebook.md");
    let original = "a".repeat(5000);
    fs::write(&book, &original).unwrap();
    let prefs = NotesPreferences::selected(Destination::Notebook(book.clone()), "".into(), "\n".into()).unwrap();
    notes::prepare(root.path(), "notes-a", std::time::SystemTime::now(), &prefs).unwrap();
    let dir = root.path().join("notes/note-notes-a");
    fs::write(dir.join("body.json"), r#""New entry""#).unwrap();
    fs::write(dir.join("markdown-delivery.json"), serde_json::json!({
        "destination": book.canonicalize().unwrap(), "offset": original.len(),
        "preceding": original.as_bytes()[904..], "addition": "\nNew entry",
    }).to_string()).unwrap();
    let edited = format!("b{}", &original[1..]);
    fs::write(&book, &edited).unwrap();
    assert!(notes::deliver_take(root.path(), "notes-a", None).is_err());
    assert_eq!(fs::read_to_string(&book).unwrap(), edited);
    assert!(notes::delivery_state(root.path(), "notes-a").unwrap().has_staged_entry);
}

#[test]
fn startup_scrubs_only_matching_direct_retry_without_needing_the_notebook() {
    let root = tempdir().unwrap();
    let external = tempdir().unwrap();
    let book = external.path().join("book.md");
    let exports = root.path().join("note-delivery");
    let dir = exports.join("file-abc");
    fs::write(&book, "Previous").unwrap();
    deliver(&dir, &book, "\n", "Secret").unwrap();
    let intent = serde_json::json!({
        "destination": book.canonicalize().unwrap(), "offset": 8, "preceding": b"Previous",
        "addition": "\nSecret"
    });
    let pending = "markdown-delivery.json";
    let verified = "markdown-verified.json";
    fs::write(dir.join(pending), intent.to_string()).unwrap();
    for name in [
        "unknown",
        "take-pending",
        "take-mismatch",
        "take-linked",
        "file-corrupt",
        "file-current",
    ] {
        let other = exports.join(name);
        fs::create_dir(&other).unwrap();
        fs::write(other.join("notes.lock"), []).unwrap();
        if name != "take-pending" {
            fs::copy(dir.join(verified), other.join(verified)).unwrap();
        }
        let mut other_intent = intent.clone();
        if name == "take-mismatch" {
            other_intent["addition"] = "\nEdited".into();
        }
        if name == "file-current" {
            // Modern intents contain a stamp rather than preceding notebook bytes.
            let hash = b"Previous".iter().fold(0xcbf29ce484222325u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
            });
            other_intent["original"] = serde_json::json!({"len": 8, "hash": hash});
            other_intent["preceding"] = serde_json::json!([]);
        }
        if name == "file-corrupt" {
            fs::write(other.join(verified), b"{").unwrap();
        }
        fs::write(other.join(pending), other_intent.to_string()).unwrap();
    }
    fs::hard_link(
        exports.join("take-linked").join(pending),
        external.path().join("linked-copy"),
    )
    .unwrap();
    fs::write(dir.join("unrelated"), "private user file").unwrap();
    fs::rename(&book, external.path().join("moved.md")).unwrap();
    // Malformed siblings may be reported, but cannot block a proven cleanup.
    for _ in 0..2 {
        let _ = notes::resume_retry_cleanup(root.path());
        assert!(!dir.join(pending).exists());
        assert!(!exports.join("file-current").join(pending).exists());
        assert!(dir.join(verified).is_file() && dir.join("unrelated").is_file());
        for name in [
            "unknown",
            "take-pending",
            "take-mismatch",
            "take-linked",
            "file-corrupt",
        ] {
            assert!(exports.join(name).join(pending).is_file());
        }
        assert!(!book.exists());
    }
    fs::write(&book, "User replacement").unwrap();
    assert!(deliver(&dir, &book, "\n", "Secret").is_err());
    let mismatch = exports.join("take-mismatch");
    assert!(deliver(&mismatch, &book, "\n", "Secret").is_err());
    assert!(mismatch.join(pending).is_file());
    assert_eq!(fs::read_to_string(&book).unwrap(), "User replacement");
    assert_eq!(
        fs::read_to_string(external.path().join("moved.md")).unwrap(),
        "Previous\nSecret"
    );
}

#[test]
fn restart_scrubs_verified_long_prefix_legacy_retry_after_notebook_edit() {
    let root = tempdir().unwrap();
    let external = tempdir().unwrap();
    let book = external.path().join("notes.md");
    let prefix = "a".repeat(5000);
    fs::write(&book, format!("{prefix}\nSec")).unwrap();
    let receipt = root.path().join("note-delivery/take-legacy");
    fs::create_dir_all(&receipt).unwrap();
    let pending = receipt.join("markdown-delivery.json");
    let intent = serde_json::json!({
        "destination": book.canonicalize().unwrap(), "offset": prefix.len(),
        "preceding": &prefix.as_bytes()[prefix.len() - 4096..], "addition": "\nSecret"
    });
    fs::write(&pending, intent.to_string()).unwrap();
    deliver(&receipt, &book, "\n", "Secret").unwrap();
    assert_eq!(fs::read_to_string(&book).unwrap(), format!("{prefix}\nSecret"));

    // Restore exactly the state between publishing the verification receipt and unlinking the intent.
    fs::write(&book, "My replacement notebook").unwrap();
    let mut mismatch = intent.clone();
    mismatch["preceding"][0] = 98.into();
    fs::write(&pending, mismatch.to_string()).unwrap();
    assert!(notes::resume_retry_cleanup(root.path()).is_err());
    assert!(pending.is_file());
    fs::write(&pending, intent.to_string()).unwrap();
    let verified = receipt.join("markdown-verified.json");
    let saved = fs::read(&verified).unwrap();
    let mut old_receipt: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    old_receipt.as_object_mut().unwrap().remove("before_preceding");
    fs::write(&verified, old_receipt.to_string()).unwrap();
    assert!(notes::resume_retry_cleanup(root.path()).is_err());
    assert!(pending.is_file());
    fs::write(verified, saved).unwrap();
    notes::resume_retry_cleanup(root.path()).unwrap();
    assert!(!pending.exists());
    assert_eq!(fs::read_to_string(book).unwrap(), "My replacement notebook");
}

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
