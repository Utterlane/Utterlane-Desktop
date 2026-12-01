use super::*;
use capture_store::{PcmFormat, Store};

#[test]
fn final_decode_requires_ordered_commits_and_checks_the_real_stereo_tail() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    for (id, ranges, tail, finish, expected) in [
        (
            "complete",
            [(0, 2), (2, 4)],
            [0, 0],
            true,
            Some("first last"),
        ),
        (
            "quiet-tail",
            [(0, 2), (2, 3)],
            [0, 0],
            true,
            Some("first last"),
        ),
        ("right-channel", [(0, 2), (2, 3)], [0, 1], true, Some("first last")),
        ("mid-word-cut", [(0, 2), (2, 3)], [256, 512], true, None),
        ("gap", [(0, 1), (2, 4)], [0, 0], true, None),
        ("overlap", [(0, 3), (2, 4)], [0, 0], true, None),
        ("prefix", [(1, 2), (2, 4)], [0, 0], true, None),
        ("reordered", [(2, 4), (0, 2)], [0, 0], true, None),
        ("interrupted", [(0, 2), (2, 4)], [0, 0], false, None),
    ] {
        let mut recorder = store
            .start(
                id,
                PcmFormat {
                    sample_rate: 16_000,
                    channels: 2,
                },
            )
            .unwrap();
        let prefix = if id == "mid-word-cut" { [5, 5, 5, 5, 256, 512] } else { [5; 6] };
        recorder.append_pcm(&prefix).unwrap();
        recorder.append_pcm(&tail).unwrap();
        recorder
            .commit_segment(ranges[0].0, ranges[0].1, "first")
            .unwrap();
        recorder
            .commit_segment(ranges[1].0, ranges[1].1, "last")
            .unwrap();
        if finish {
            recorder.finish().unwrap();
        } else {
            drop(recorder);
        }
        let mut take = store.recover(id).unwrap();
        let proof = StoppedLiveCoverage {
            take_id: id.into(),
            selection: EngineSelection {
                executable: root.path().join("unused.exe"),
                model: root.path().join("unused.gguf"),
                language: None,
                resources: Default::default(),
            },
            version: ImportVersion::capture(root.path(), id).unwrap(),
            parts: part_stamps(root.path(), id).unwrap(),
            frames: 4,
            segments: 2,
            decoded_end: ranges[1].1,
            checked_joins: true,
        };
        let verified = proof.verified_live(&mut take).unwrap();
        assert_eq!(verified.as_ref().map(|value| value.text.as_str()), expected, "{id}");
        if let Some(verified) = verified {
            let samples: &[i16] = if id == "right-channel" { &[0, 1] } else { &[] };
            assert_eq!(verified.tail, samples, "{id}");
        }
    }
}
