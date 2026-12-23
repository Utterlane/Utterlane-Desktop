//! Opt-in verification against a real packaged CrispASR executable and its
//! verified `engine.json`. Set `UTTERLANE_REAL_CRISPASR_EXE` to a packaged
//! `crispasr.exe` and `UTTERLANE_REAL_ENGINE_ROOT` to the directory containing
//! the matching `engine.json`, then run this ignored test with `--ignored`.

use std::{env, path::PathBuf};
use update::{EngineProber, LocalEngineProber};

#[test]
#[ignore = "requires UTTERLANE_REAL_CRISPASR_EXE and UTTERLANE_REAL_ENGINE_ROOT from a verified package"]
fn real_packaged_engine_probe_matches_engine_identity() {
    let executable = PathBuf::from(
        env::var_os("UTTERLANE_REAL_CRISPASR_EXE")
            .expect("set UTTERLANE_REAL_CRISPASR_EXE to a packaged crispasr executable"),
    );
    let root = PathBuf::from(
        env::var_os("UTTERLANE_REAL_ENGINE_ROOT")
            .expect("set UTTERLANE_REAL_ENGINE_ROOT to the matching package root"),
    );
    let identity = local_asr::engine::read_identity(&root)
        .expect("the packaged engine.json must be a valid canonical identity");
    let probed = local_asr::probe_engine_executable(
        &executable,
        None,
        &local_asr::Cancellation::default(),
    )
    .expect("the packaged engine version probe must succeed");
    assert_eq!(probed, identity.version);
    assert_eq!(
        local_asr::engine::normalize_version(&identity.version).unwrap(),
        identity.version
    );
    let reported = EngineProber::probe(&LocalEngineProber, &executable, None)
        .expect("the update prober must accept the packaged engine");
    assert_eq!(reported, identity.version);
    // This is the same parse-and-compare check used by engine update staging
    // before it exposes the extracted tree for activation.
    let checked = local_asr::engine::parse_version_output(&reported)
        .expect("staging must accept the canonical probed version");
    assert_eq!(checked, identity.version);
    println!(
        "{}: probed={probed}, update_prober={reported}, engine.json={}",
        executable.display(),
        identity.version
    );
}
