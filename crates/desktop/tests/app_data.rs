use std::fs;
use utterlane_desktop::app_data::AppData;

#[test]
fn a_second_app_must_not_offer_recovery_for_a_live_instance() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("userdata");
    let first = AppData::open(&dir).unwrap();
    assert!(dir.is_dir());
    assert!(AppData::open(&dir).is_err());
    fs::write(dir.join("take"), b"intact").unwrap();
    drop(first);
    let restarted = AppData::open(&dir).unwrap();
    assert_eq!(fs::read(restarted.root.join("take")).unwrap(), b"intact");
}
