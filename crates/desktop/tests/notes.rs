use std::fs;
use tempfile::tempdir;
use utterlane_desktop::notes::deliver;

#[test]
fn retry_after_interrupted_write_finishes_the_suffix_only() {
    let root = tempdir().unwrap();
    let path = root.path().join("inbox.md");
    let receipt = root.path().join("take1");
    fs::write(&path, "Earlier").unwrap();
    deliver(&receipt, &path, "\n---\n", "## Today\nSome words").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "Earlier\n---\n## Today\nSome words"
    );
    // Simulate the durable intent surviving with only the leading new bytes on disk.
    fs::write(&path, "Earlier\n---\n## T").unwrap();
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
