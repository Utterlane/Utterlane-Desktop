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
        .stream_finalized(&mut take, &observer, true, |pcm, timing, _events| {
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
    let ReplayEvidence::Timed(replay) = jobs.checked_replay(TAKE, Some(source), words) else {
        panic!("sealed source must retain its timing");
    };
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
fn native_window_progress_maps_monotonically_before_captions_and_completion() {
    let root = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(root.path()).unwrap();
    let mut take = sealed_meeting(root.path()).recover(TAKE).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let events = events.clone();
        move |event| events.lock().unwrap().push(event)
    };
    let mut calls = 0;
    let FinalStream { text, words } = jobs
        .stream_finalized(&mut take, &observer, false, |_pcm, timing, progress| {
            assert!(!timing);
            calls += 1;
            match calls {
                1 => {
                    progress(local_asr::DecodeEvent::Progress(
                        DecodeProgress { completed: 1, total: 4 },
                    ));
                    progress(local_asr::DecodeEvent::Progress(
                        DecodeProgress { completed: 2, total: 4 },
                    ));
                    // A decoder reporting less completed work cannot move the bar backwards.
                    progress(local_asr::DecodeEvent::Progress(
                        DecodeProgress { completed: 1, total: 4 },
                    ));
                    Ok(("first".into(), None))
                }
                2 => {
                    progress(local_asr::DecodeEvent::Progress(
                        DecodeProgress { completed: 1, total: 4 },
                    ));
                    progress(local_asr::DecodeEvent::Progress(
                        DecodeProgress { completed: 1, total: 4 },
                    ));
                    Ok(("last".into(), None))
                }
                _ => panic!("a window was decoded twice"),
            }
        })
        .unwrap()
        .unwrap();
    assert_eq!(calls, 2);
    assert_eq!(text, "first last");
    assert!(words.is_none());
    let progress = |completed| {
        JobProgress::Decoder(DecodeProgress {
            completed,
            total: 450,
        })
    };
    assert_eq!(
        *events.lock().unwrap(),
        [
            progress(45),
            progress(90),
            JobProgress::Caption("first".into()),
            progress(180),
            progress(360),
            progress(382),
            JobProgress::Caption("last".into()),
            progress(450),
        ]
    );
}

#[test]
fn failed_stream_window_propagates_without_emitting_fake_completion() {
    let root = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(root.path()).unwrap();
    let mut take = sealed_meeting(root.path()).recover(TAKE).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let events = events.clone();
        move |event| events.lock().unwrap().push(event)
    };
    let result = jobs.stream_finalized(&mut take, &observer, false, |_, _, progress| {
        progress(local_asr::DecodeEvent::Progress(
            DecodeProgress { completed: 1, total: 4 },
        ));
        Err(io::Error::other("decoder failed"))
    });
    assert!(result.is_err());
    assert_eq!(
        *events.lock().unwrap(),
        [JobProgress::Decoder(DecodeProgress {
            completed: 45,
            total: 450,
        })]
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
            .stream_finalized(&mut take, &|_| {}, true, |_, timing, _events| {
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
        .stream_finalized(&mut take, &|_| {}, true, |_, _, _events| {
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
    assert!(matches!(
        jobs.checked_replay(TAKE, Some(source), words),
        ReplayEvidence::SourceChanged
    ));
    assert_eq!(plain, "yes yes");
}

#[test]
fn timing_budget_stops_future_requests_without_changing_plain_windows() {
    let word_heavy = "a ".repeat(2048);
    let byte_heavy = "é".repeat(4095) + "a";
    for (text, word_count, windows) in [(word_heavy.trim_end(), 2048, 34), (&byte_heavy, 1, 130)] {
        let root = tempfile::tempdir().unwrap();
        let jobs = JobStore::open(root.path()).unwrap();
        let store = Store::open(root.path()).unwrap();
        let mut recorder = store.start(TAKE, FORMAT).unwrap();
        let mut window = vec![900; 174 * 2];
        window.extend([0; 6 * 2]);
        recorder.append_pcm(&window.repeat(windows)).unwrap();
        recorder.finish().unwrap();
        let mut take = store.recover(TAKE).unwrap();
        let mut calls = 0;
        let stream = jobs
            .stream_finalized(&mut take, &|_| {}, true, |_, timing, _events| {
                calls += 1;
                // First exceed the aggregate budget on the penultimate request, despite every individual window fitting its budget.
                assert_eq!(timing, calls < windows, "request {calls} of {windows}");
                let words = timing.then(|| {
                    if word_count == 1 {
                        return vec![word(0, None, text)];
                    }
                    (0..word_count)
                        .map(|index| {
                            word(
                                (index * 179 / word_count) as u32,
                                None,
                                if index == 0 { "a" } else { " a" },
                            )
                        })
                        .collect()
                });
                Ok((text.to_owned(), words))
            })
            .unwrap()
            .unwrap();
        assert_eq!(calls, windows);
        assert_eq!(stream.text, vec![text; windows].join(" "));
        assert!(stream.words.is_none());
    }
}

#[test]
fn inferred_interval_cannot_cross_the_originating_window_end() {
    let root = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(root.path()).unwrap();
    let mut take = sealed_meeting(root.path()).recover(TAKE).unwrap();
    let mut starts = [179, 2].into_iter();
    let stream = jobs
        .stream_finalized(&mut take, &|_| {}, true, |_, _, _events| {
            Ok((
                "yes".into(),
                Some(vec![word(starts.next().unwrap(), None, "yes")]),
            ))
        })
        .unwrap()
        .unwrap();
    let words = stream.words.unwrap();
    assert_eq!(words[0], word(179, Some(180), "yes"));
    assert_eq!(words[1], word(362, None, " yes"));
}
