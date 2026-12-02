use super::*;
use capture_store::PcmFormat;
use std::sync::Mutex;

const TAKE: &str = "quiet-meeting";
const FORMAT: PcmFormat = PcmFormat {
    sample_rate: 10,
    channels: 2,
};

fn sealed_meeting(root: &Path) -> Store {
    let store = Store::open(root).unwrap();
    let mut recorder = store.start(TAKE, FORMAT).unwrap();
    let mut phrase = vec![900; 84 * 2];
    phrase.extend([0; 6 * 2]);
    let audio = phrase.repeat(2);
    for block in audio.chunks(14) {
        recorder.append_pcm(block).unwrap();
    }
    // At 18 seconds the first window closes. At 36 seconds an all-zero window closes. The final window starts on the source's frame 360.
    recorder.append_pcm(&[0; 180 * 2]).unwrap();
    recorder.append_pcm(&phrase).unwrap();
    recorder.finish().unwrap();
    store
}

fn word(start_frame: u32, end_frame: Option<u32>, text: &str) -> TimedWord {
    TimedWord {
        start_frame,
        end_frame,
        text: text.into(),
    }
}

#[test]
fn quiet_windows_preserve_plain_captions_and_stitch_timing_on_the_original_clock() {
    let root = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(root.path()).unwrap();
    let store = sealed_meeting(root.path());
    let source = SpeakerSource::read(root.path(), TAKE).unwrap();
    let mut take = store.recover(TAKE).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let events = events.clone();
        move |event| events.lock().unwrap().push(event)
    };
    let mut calls = 0;
    let FinalStream { text: plain, words } = jobs
        .stream_finalized(&mut take, &observer, true, |pcm, timing| {
            assert!(timing);
            calls += 1;
            // The middle quiet window never reaches the decoder; the 36-second offset still counts both preceding windows.
            match calls {
                1 => {
                    assert_eq!(pcm.len(), 360);
                    Ok((
                        "  Café  déjà \n".into(),
                        Some(vec![
                            word(2, Some(11), "  Café"),
                            word(12, None, "  déjà \n"),
                        ]),
                    ))
                }
                2 => {
                    assert_eq!(pcm.len(), 180);
                    Ok((
                        "\tencore ! ".into(),
                        Some(vec![word(4, Some(18), "\tencore ! ")]),
                    ))
                }
                _ => panic!("a window was decoded twice"),
            }
        })
        .unwrap()
        .unwrap();
    let replay = jobs
        .checked_replay_words(TAKE, Some(source), words)
        .unwrap();
    assert_eq!(calls, 2);
    assert_eq!(plain, "Café  déjà encore !");
    assert_eq!(
        replay.words,
        [
            word(2, Some(11), "Café"),
            word(12, None, "  déjà"),
            word(364, Some(378), " encore !"),
        ]
    );
    let progress = |completed| {
        JobProgress::Decoder(DecodeProgress {
            completed,
            total: 450,
        })
    };
    assert_eq!(
        *events.lock().unwrap(),
        [
            JobProgress::Caption("  Café  déjà \n".into()),
            progress(180),
            progress(360),
            JobProgress::Caption("\tencore ! ".into()),
            progress(450),
        ]
    );
}

#[test]
fn missing_or_invalid_window_timing_preserves_the_complete_plain_result() {
    let root = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(root.path()).unwrap();
    let mut take = sealed_meeting(root.path()).recover(TAKE).unwrap();
    let last = || Some(vec![word(2, Some(3), "last")]);
    for (first_timing, last_timing, request_last) in [
        (None, last(), false),
        (Some(vec![word(180, None, "first")]), last(), false),
        (Some(vec![word(0, Some(181), "first")]), last(), false),
        (Some(vec![word(0, None, "changed")]), last(), false),
        (Some(vec![word(2, Some(3), "first")]), None, true),
    ] {
        let mut responses =
            [("first".into(), first_timing), ("last".into(), last_timing)].into_iter();
        let mut requests = [true, request_last].into_iter();
        let FinalStream {
            text,
            words: timing,
        } = jobs
            .stream_finalized(&mut take, &|_| {}, true, |_, timing| {
                assert_eq!(Some(timing), requests.next());
                Ok(responses.next().unwrap())
            })
            .unwrap()
            .unwrap();
        assert_eq!(text, "first last");
        assert!(timing.is_none());
        assert!(responses.next().is_none());
    }
}

#[test]
fn changed_journal_stamp_discards_replay_words_without_discarding_plain() {
    let root = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(root.path()).unwrap();
    let store = sealed_meeting(root.path());
    let source = SpeakerSource::read(root.path(), TAKE).unwrap();
    let mut take = store.recover(TAKE).unwrap();
    let FinalStream { text: plain, words } = jobs
        .stream_finalized(&mut take, &|_| {}, true, |_, _| {
            Ok(("yes".into(), Some(vec![word(1, Some(2), "yes")])))
        })
        .unwrap()
        .unwrap();
    assert!(words.is_some());
    drop(take);
    let path = crate::recording::tracks::release::journal_path(root.path(), TAKE);
    let journal = OpenOptions::new().write(true).open(path).unwrap();
    journal
        .set_len(journal.metadata().unwrap().len() + 1)
        .unwrap();
    assert!(
        jobs.checked_replay_words(TAKE, Some(source), words)
            .is_none()
    );
    assert_eq!(plain, "yes yes");
}
