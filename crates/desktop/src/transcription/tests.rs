//! Model-free regression tests ported from Mobile's core transcription suite
//! (`AudioSegmenterPauseTest`, `SeamReconcilerTest`, `CoreTranscriptionRegressionTest`,
//! `RecognitionCallQueueTest`, `RecognitionSessionPreparationTest`) plus explicit
//! long-take regressions for the retired Desktop Stop/full-replay failures.

use super::*;
use crate::settings::LiveJoinMode;
use crate::transcription::queue::{CallLease, TurnCancel};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};

fn options(window: f64, min: f64, left: f64, right: f64) -> StreamingOptions {
    StreamingOptions {
        sample_rate: 16_000,
        window_seconds: window,
        min_seconds: min,
        left_context_seconds: left,
        right_context_seconds: right,
        silence_duration_ms: 600,
        silence_amplitude: 200,
        word_fallback_ms: 400,
    }
}

fn windows_with(
    audio: &[i16],
    options: &StreamingOptions,
    block: usize,
) -> Vec<AudioWindow> {
    let mut out = Vec::new();
    let mut segmenter = AudioSegmenter::new(options, false).unwrap();
    for chunk in audio.chunks(block.max(1)) {
        segmenter
            .accept(chunk, |window| {
                out.push(window.clone());
                Ok::<(), ()>(())
            })
            .unwrap();
    }
    segmenter
        .finish(|window| {
            out.push(window.clone());
            Ok::<(), ()>(())
        })
        .unwrap();
    out
}

#[test]
fn quiet_cut_is_centered_in_the_pause() {
    let opts = StreamingOptions {
        sample_rate: 100,
        window_seconds: 5.0,
        min_seconds: 2.0,
        left_context_seconds: 0.5,
        right_context_seconds: 0.5,
        silence_duration_ms: 600,
        silence_amplitude: 200,
        word_fallback_ms: 400,
    };
    let audio: Vec<i16> = (0..500).map(|i| if (300..=450).contains(&i) { 0 } else { 1000 }).collect();
    let first = windows_with(&audio, &opts, audio.len()).remove(0);
    // Quiet begins at sample 300 and reaches 600 ms at sample 360. The
    // centered cut is half a pause earlier: 360 - 30 = 330.
    assert_eq!(first.owned_end, 330);
    assert_eq!(first.samples.len(), 380);
    assert_eq!(first.owned_start, 0);
}

#[test]
fn centered_cut_falls_back_when_midpoint_would_violate_minimum() {
    let opts = StreamingOptions {
        sample_rate: 100,
        window_seconds: 5.0,
        min_seconds: 2.0,
        left_context_seconds: 0.0,
        right_context_seconds: 0.0,
        silence_duration_ms: 600,
        silence_amplitude: 200,
        word_fallback_ms: 400,
    };
    let audio: Vec<i16> = (0..300).map(|i| if i >= 150 { 0 } else { 1000 }).collect();
    let first = windows_with(&audio, &opts, audio.len()).remove(0);
    assert_eq!(first.owned_end, 210);
}

#[test]
fn adaptive_floor_cuts_in_background_noise_above_absolute_threshold() {
    let opts = StreamingOptions {
        sample_rate: 100,
        window_seconds: 10.0,
        min_seconds: 2.0,
        left_context_seconds: 0.5,
        right_context_seconds: 0.5,
        silence_duration_ms: 600,
        silence_amplitude: 200,
        word_fallback_ms: 400,
    };
    let audio: Vec<i16> = (0..800)
        .map(|index| match index {
            0..100 => 350,
            100..400 => 3000,
            _ => 350,
        })
        .collect();
    let first = windows_with(&audio, &opts, audio.len()).remove(0);
    assert!(first.owned_end < 500, "expected adaptive cut, got {}", first.owned_end);
    assert_eq!(first.owned_end, 431);
}

#[test]
fn constant_loud_speech_is_never_mistaken_for_background_noise() {
    let opts = StreamingOptions {
        sample_rate: 100,
        window_seconds: 5.0,
        min_seconds: 2.0,
        left_context_seconds: 0.5,
        right_context_seconds: 0.5,
        silence_duration_ms: 600,
        silence_amplitude: 200,
        word_fallback_ms: 400,
    };
    let audio = vec![1000i16; 800];
    let first = windows_with(&audio, &opts, audio.len()).remove(0);
    assert_eq!(first.owned_end, 500);
}

#[test]
fn centered_adaptive_cuts_are_independent_of_input_partitioning() {
    let opts = StreamingOptions {
        sample_rate: 100,
        window_seconds: 3.0,
        min_seconds: 1.0,
        left_context_seconds: 0.3,
        right_context_seconds: 0.4,
        silence_duration_ms: 300,
        silence_amplitude: 200,
        word_fallback_ms: 400,
    };
    let audio: Vec<i16> = (0..1400)
        .map(|index| {
            if (500..=620).contains(&index) || (900..=1050).contains(&index) {
                350
            } else {
                2500
            }
        })
        .collect();
    let baseline = windows_with(&audio, &opts, audio.len());
    for block in [1, 13, 97, audio.len()] {
        let actual = windows_with(&audio, &opts, block);
        assert_eq!(baseline.len(), actual.len());
        for (expected, got) in baseline.iter().zip(&actual) {
            assert_eq!(expected.start_sample, got.start_sample);
            assert_eq!(expected.owned_start, got.owned_start);
            assert_eq!(expected.owned_end, got.owned_end);
            assert_eq!(expected.is_final, got.is_final);
            assert_eq!(expected.samples, got.samples);
        }
    }
}

fn words(
    window: &AudioWindow,
    tokens: &[&str],
    times: &[f32],
) -> Vec<Word> {
    let tokens: Vec<String> = tokens.iter().map(|token| (*token).to_owned()).collect();
    WindowText::candidate_words(&tokens, times, window, &[], 100, 400).unwrap()
}

fn run_pair(left: &[(&str, f32)], right: &[(&str, f32)]) -> String {
    let left_window = AudioWindow {
        samples: vec![0; 300],
        start_sample: 0,
        owned_start: 0,
        owned_end: 200,
        is_final: false,
    };
    let right_window = AudioWindow {
        samples: vec![0; 400],
        start_sample: 100,
        owned_start: 200,
        owned_end: 400,
        is_final: false,
    };
    let left_tokens: Vec<&str> = left.iter().map(|(token, _)| *token).collect();
    let left_times: Vec<f32> = left.iter().map(|(_, time)| *time).collect();
    let right_tokens: Vec<&str> = right.iter().map(|(token, _)| *token).collect();
    let right_times: Vec<f32> = right.iter().map(|(_, time)| *time).collect();
    let left_words = words(&left_window, &left_tokens, &left_times);
    let right_words = words(&right_window, &right_tokens, &right_times);
    let mut reconciler = SeamReconciler::new(100, 320, 1000);
    let first = reconciler
        .accept(&left_window, left_words)
        .into_iter()
        .map(|word| word.text)
        .collect::<String>()
        .trim()
        .to_owned();
    let second = reconciler
        .accept(&right_window, right_words)
        .into_iter()
        .map(|word| word.text)
        .collect::<String>()
        .trim()
        .to_owned();
    [first, second]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn double_kept_multi_piece_word_keeps_one_copy() {
    assert_eq!(run_pair(&[(" ex", 1.96), ("tent", 2.04)], &[(" extent", 1.04)]), "extent");
}

#[test]
fn double_dropped_word_is_restored_from_the_later_window() {
    assert_eq!(run_pair(&[(" Currently", 2.01)], &[(" Currently", 0.96)]), "Currently");
}

#[test]
fn one_copy_already_kept_is_not_duplicated() {
    assert_eq!(run_pair(&[(" once", 1.96)], &[(" once", 0.96)]), "once");
}

#[test]
fn spoken_repeat_present_in_both_windows_is_kept() {
    assert_eq!(
        run_pair(&[(" that", 1.89), (" that", 2.10)], &[(" that", 0.89), (" that", 1.10)]),
        "that that"
    );
}

#[test]
fn differing_words_at_the_seam_are_both_kept() {
    assert_eq!(run_pair(&[(" a", 1.96)], &[(" cat", 1.04)]), "a cat");
}

#[test]
fn far_repetition_is_not_mistaken_for_a_seam_duplicate() {
    assert_eq!(run_pair(&[(" very", 1.72)], &[(" very", 1.25)]), "very very");
}

#[test]
fn exact_cut_belongs_to_the_later_window_once() {
    assert_eq!(run_pair(&[(" here", 2.00)], &[(" here", 1.00)]), "here");
}

#[test]
fn single_occurrence_ambiguity_remains_the_documented_limit() {
    assert_eq!(run_pair(&[(" very", 1.88)], &[(" very", 1.12)]), "very");
}

#[test]
fn punctuation_and_case_do_not_hide_the_same_word() {
    assert_eq!(run_pair(&[(" Café,", 1.96)], &[(" café,", 1.04)]), "Café,");
}

#[test]
fn unicode_letters_participate_in_matching() {
    assert_eq!(run_pair(&[(" Привет", 1.96)], &[(" привет", 1.04)]), "Привет");
}

#[test]
fn non_contiguous_windows_do_not_reconcile() {
    let left_window = AudioWindow {
        samples: vec![0; 300],
        start_sample: 0,
        owned_start: 0,
        owned_end: 200,
        is_final: false,
    };
    let right_window = AudioWindow {
        samples: vec![0; 400],
        start_sample: 100,
        owned_start: 220,
        owned_end: 420,
        is_final: false,
    };
    let mut reconciler = SeamReconciler::new(100, 320, 1000);
    let left = words(&left_window, &[" extent"], &[1.96]);
    let right = words(&right_window, &[" extent"], &[1.24]);
    assert_eq!(
        reconciler.accept(&left_window, left).into_iter().map(|w| w.text).collect::<String>().trim(),
        "extent"
    );
    assert_eq!(
        reconciler.accept(&right_window, right).into_iter().map(|w| w.text).collect::<String>().trim(),
        "extent"
    );
}

#[test]
fn single_window_keeps_exact_timestamp_ownership() {
    let window = AudioWindow {
        samples: vec![0; 320],
        start_sample: 0,
        owned_start: 0,
        owned_end: 100,
        is_final: false,
    };
    let tokens = vec![" a".to_owned(), " context".to_owned(), " b".to_owned()];
    let times = vec![0.1f32, 0.9, 1.2];
    let expected = WindowText::owned_words(&tokens, &times, &window, &[], 100, 400);
    let candidates = WindowText::candidate_words(&tokens, &times, &window, &[], 100, 400).unwrap();
    let mut reconciler = SeamReconciler::new(100, 320, 1000);
    assert_eq!(reconciler.accept(&window, candidates), expected);
}

#[test]
fn standard_pause_and_seam_pipeline_keeps_reference_words_and_bounded_work() {
    let mut options = options(3.0, 0.5, 0.1, 0.1);
    options.silence_duration_ms = 100;
    let audio: Vec<i16> = (0..48_000)
        .map(|index| if (12_000..15_000).contains(&index) { 0 } else { 1000 })
        .collect();
    let decoded_windows: Arc<Mutex<Vec<AudioWindow>>> = Arc::new(Mutex::new(Vec::new()));
    let published: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let decoded = Arc::clone(&decoded_windows);
    let published_sink = Arc::clone(&published);
    let mut session = TranscriptionSession::new(
        options,
        StreamingCorrections::empty(),
        move |window| {
            decoded.lock().unwrap().push(window.clone());
            let result = match window.owned_start {
                0 => WindowResult {
                    tokens: vec![" alpha".into(), " Currently".into()],
                    timestamps: vec![0.10, 13_000.0 / 16_000.0],
                    ..WindowResult::default()
                },
                12_800 => WindowResult {
                    tokens: vec![" Currently".into(), " omega".into()],
                    timestamps: vec![
                        (12_600.0 - window.start_sample as f32) / 16_000.0,
                        (30_000.0 - window.start_sample as f32) / 16_000.0,
                    ],
                    ..WindowResult::default()
                },
                other => return Err(format!("Unexpected window start {other}")),
            };
            Ok(decode_window_from_result(result, window))
        },
        move |segment| {
            published_sink.lock().unwrap().push(segment.text);
            Ok(())
        },
    )
    .unwrap();
    session.accept(&audio).unwrap();
    session.finish().unwrap();
    assert_eq!(published.lock().unwrap().join(" "), "alpha Currently omega");
    let decoded = decoded_windows.lock().unwrap();
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].owned_start, 0);
    assert_eq!(decoded[0].owned_end, 12_800);
    assert_eq!(decoded[1].owned_start, 12_800);
    assert_eq!(decoded[1].owned_end, 48_000);
    let decoded_samples: usize = decoded.iter().map(|window| window.samples.len()).sum();
    assert!(
        decoded_samples <= audio.len() * 5 / 4,
        "window context duplicated too much audio: {decoded_samples}"
    );
}

fn decode_window_from_result(result: WindowResult, window: &AudioWindow) -> WindowDecode {
    if WindowText::has_timings(&result) {
        WindowDecode {
            text: None,
            candidates: WindowText::candidate_words(
                &result.tokens,
                &result.timestamps,
                window,
                &result.ends,
                16_000,
                400,
            )
            .ok(),
        }
    } else {
        WindowDecode::text(result.text.unwrap_or_default())
    }
}

#[test]
fn malformed_or_failed_backend_preserves_prefix_and_keeps_session_open_for_error_reporting() {
    let mut calls = 0;
    let mut session = TranscriptionSession::new(
        options(3.0, 0.5, 0.1, 0.1),
        StreamingCorrections::empty(),
        move |_| {
            calls += 1;
            if calls == 1 {
                Ok(WindowDecode::text("first window"))
            } else {
                Err("malformed native result".into())
            }
        },
        |_segment| Ok(()),
    )
    .unwrap();
    // One loud window emits during accept (first decode succeeds); the final
    // owned tail decodes once at Stop and fails.
    session.accept(&vec![1000i16; 49_600]).unwrap();
    let failure = session.finish().unwrap_err();
    assert!(failure.to_string().contains("malformed native result"));
    assert!(!session.finished());
    session.close();
    assert!(session.accept(&[1i16; 8]).is_err());
    assert_eq!(session.finish().unwrap(), ());
}

#[test]
fn corrections_span_windows_and_preserve_rule_order() {
    let mut corrections =
        StreamingCorrections::new(&[("new york".into(), "NYC".into())]).unwrap();
    let first = corrections.accept("I love New");
    // The rule keeps a bounded suffix so "New York" can span windows.
    assert_eq!(first, "I");
    let second = corrections.accept("York city");
    assert_eq!(second, "love");
    assert_eq!(corrections.finish(), "NYC city");

    let mut chained = StreamingCorrections::new(&[
        ("a".into(), "hello".into()),
        ("hello b".into(), "combined".into()),
    ])
    .unwrap();
    let first = chained.accept("a");
    let second = chained.accept("b");
    let tail = chained.finish();
    assert_eq!(
        [first.as_str(), second.as_str(), tail.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        "combined"
    );
}

#[test]
fn long_take_streams_progressively_and_stop_decodes_only_pending_tail_once() {
    let options = StreamingOptions::default();
    let sample_rate = 16_000u32;
    let total_seconds = 305u64;
    let total_samples = (total_seconds * u64::from(sample_rate)) as usize;
    // Synthetic speech-like signal: constant energy gives deterministic max-window cuts.
    let audio = vec![1200i16; total_samples];

    let decoded_windows: Arc<Mutex<Vec<AudioWindow>>> = Arc::new(Mutex::new(Vec::new()));
    let committed: Arc<Mutex<Vec<CommittedSegment>>> = Arc::new(Mutex::new(Vec::new()));
    let processed: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let decode_errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let windows_for_decode = Arc::clone(&decoded_windows);
    let errors = Arc::clone(&decode_errors);
    let commits = Arc::clone(&committed);
    let processed_sink = Arc::clone(&processed);
    let mut session = TranscriptionSession::new(
        options.clone(),
        StreamingCorrections::empty(),
        move |window| {
            {
                let mut list = windows_for_decode.lock().unwrap();
                list.push(window.clone());
                if let Some(previous) = list.len().checked_sub(2).and_then(|i| list.get(i))
                    && window.owned_start < previous.owned_end
                {
                    errors.lock().unwrap().push(format!(
                        "overlapping owned ranges {}..{} after {}..{}",
                        window.owned_start, window.owned_end, previous.owned_start, previous.owned_end
                    ));
                }
            }
            // One decode per bounded window: the fake engine only reads this
            // window's owned range and never sees a whole-take request.
            if window.samples.len() > 12 * sample_rate as usize {
                errors.lock().unwrap().push(format!("oversized window {}", window.samples.len()));
            }
            if window.owned_end - window.owned_start > 10 * i64::from(sample_rate) {
                errors.lock().unwrap().push(format!(
                    "oversized owned range {}..{}",
                    window.owned_start, window.owned_end
                ));
            }
            let timestamp = ((window.owned_start - window.start_sample) as f32 + 1.0) / 16_000.0;
            let _ = timestamp;
            Ok(WindowDecode {
                text: None,
                candidates: Some(vec![Word {
                    text: format!(" w{}", window.owned_start / 16_000),
                    start: window.owned_start + 1,
                    end: window.owned_start + 1600,
                    coarse: false,
                }]),
            })
        },
        move |segment| {
            commits.lock().unwrap().push(segment);
            Ok(())
        },
    )
    .unwrap()
    .with_processed_observer(move |samples, _| {
        processed_sink.lock().unwrap().push(samples);
    });

    // Simulate live recording in 200 ms blocks.
    let block = (sample_rate / 5) as usize;
    for chunk in audio.chunks(block) {
        session.accept(chunk).unwrap();
    }
    let before_stop = decoded_windows.lock().unwrap().len();
    let committed_before_stop = committed.lock().unwrap().len();
    // Progressive commitment during recording: many windows, not one huge gap.
    assert!(
        before_stop >= 10,
        "expected progressive live windows, got {before_stop}"
    );
    assert!(committed_before_stop >= 10);
    let last_live = decoded_windows.lock().unwrap().last().unwrap().clone();
    assert!(
        last_live.owned_end >= i64::from(sample_rate) * 110,
        "live processing lagged far behind capture: {}",
        last_live.owned_end
    );

    session.finish().unwrap();
    let windows = decoded_windows.lock().unwrap();
    let after_stop = windows.len();
    assert_eq!(
        after_stop,
        before_stop + 1,
        "Stop must decode only the remaining pending tail once"
    );
    let tail = windows.last().unwrap();
    assert_eq!(tail.owned_start, last_live.owned_end);
    assert_eq!(tail.owned_end, total_samples as i64);
    assert!(tail.is_final);
    assert!(tail.owned_end - tail.owned_start <= 10 * i64::from(sample_rate));
    // No decode restarts from the beginning or spans the whole take.
    assert_eq!(
        windows.iter().filter(|window| window.owned_start == 0).count(),
        1
    );
    assert!(windows.iter().all(|window| window.owned_end < total_samples as i64 || window.is_final));
    // Total decoded samples stay proportional to the take, not history-squared.
    let decoded_samples: usize = windows.iter().map(|window| window.samples.len()).sum();
    assert!(
        decoded_samples <= total_samples + windows.len() * 2 * sample_rate as usize,
        "decoded {decoded_samples} samples for {total_samples} input"
    );
    assert!(decode_errors.lock().unwrap().is_empty(), "{:?}", decode_errors.lock().unwrap());
    assert!(session.finished());
    let processed = processed.lock().unwrap();
    assert_eq!(processed.last().copied(), Some(total_samples as u64));
    assert!(processed.iter().all(|samples| *samples <= total_samples as u64));
    // Committed ranges cover the whole take append-only without a full replay.
    let committed = committed.lock().unwrap();
    assert!(committed.len() >= 29);
    assert_eq!(committed.first().unwrap().start_frame, 0);
    assert_eq!(committed.last().unwrap().end_frame, total_samples as u64);
    for pair in committed.windows(2) {
        assert!(pair[0].end_frame <= pair[1].start_frame);
    }
    // Post-Stop work covers only the uncommitted tail: no window restarts at 0,
    // no owned range is decoded twice, and each owned interval is bounded by
    // Mobile's maximum window plus its context.
    let mut owned_ranges = windows.iter().map(|w| (w.owned_start, w.owned_end)).collect::<Vec<_>>();
    owned_ranges.sort_unstable();
    owned_ranges.dedup();
    assert_eq!(owned_ranges.len(), windows.len(), "an owned range was decoded twice");
    for pair in windows.windows(2) {
        assert_eq!(pair[1].owned_start, pair[0].owned_end, "ownership must be contiguous");
    }
    assert!(tail.samples.len() <= 12 * sample_rate as usize);
}

#[test]
fn legacy_error_and_malformed_timing_never_trigger_a_full_replay() {
    let sample_rate = 16_000usize;
    let total_samples = 45 * sample_rate;
    let audio = vec![1200i16; total_samples];
    for failure in [
        "Decode a timed speech window: resident speech worker reported an error",
        "Parse timed speech words: invalid timed word frame",
    ] {
        let calls: Arc<Mutex<Vec<(i64, i64)>>> = Arc::new(Mutex::new(Vec::new()));
        let committed: Arc<Mutex<Vec<CommittedSegment>>> = Arc::new(Mutex::new(Vec::new()));
        let windows = Arc::clone(&calls);
        let segments = Arc::clone(&committed);
        let mut session = TranscriptionSession::new(
            StreamingOptions::default(),
            StreamingCorrections::empty(),
            move |window| {
                let mut calls = windows.lock().unwrap();
                calls.push((window.owned_start, window.owned_end));
                if calls.len() == 3 {
                    return Err(failure.to_owned());
                }
                Ok(WindowDecode {
                    text: None,
                    candidates: Some(vec![Word {
                        text: format!(" w{}", window.owned_start / 16_000),
                        start: window.owned_start + 1,
                        end: window.owned_start + 1600,
                        coarse: false,
                    }]),
                })
            },
            move |segment| {
                segments.lock().unwrap().push(segment);
                Ok(())
            },
        )
        .unwrap();
        let mut reported = None;
        for chunk in audio.chunks(3_200) {
            if let Err(error) = session.accept(chunk) {
                reported = Some(error.to_string());
                break;
            }
        }
        assert!(reported.as_deref().is_some_and(|m| m == failure), "failure must be reported: {reported:?}");
        let observed_calls = calls.lock().unwrap().clone();
        assert_eq!(observed_calls.len(), 3, "no fallback decode may follow the failed window");
        assert_eq!(observed_calls.iter().filter(|(start, _)| *start == 0).count(), 1);
        for pair in observed_calls.windows(2) {
            assert_eq!(pair[1].0, pair[0].1, "no committed/owned audio may be re-decoded");
        }
        assert!(observed_calls.iter().all(|(start, end)| end - start <= 10 * sample_rate as i64));
        assert_eq!(committed.lock().unwrap().len(), 2, "committed prefix remains");
        session.close();
        assert!(session.finish().is_ok());
        assert_eq!(calls.lock().unwrap().len(), 3, "close must not replay or start a full pass");
    }
}

fn wait_for_waiters(queue: &CallQueue, expected: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while queue.waiting_len() < expected {
        assert!(
            std::time::Instant::now() < deadline,
            "expected {expected} queued waiters, saw {}",
            queue.waiting_len()
        );
        std::thread::yield_now();
    }
}

#[test]
fn call_queue_prefers_a_waiting_live_call_at_the_next_boundary() {
    let queue = Arc::new(CallQueue::new());
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (owner_entered_tx, owner_entered_rx) = mpsc::channel();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_file_tx, release_file_rx) = mpsc::channel::<()>();
    let (release_live_tx, release_live_rx) = mpsc::channel::<()>();
    {
        let queue = Arc::clone(&queue);
        let events = Arc::clone(&events);
        std::thread::spawn(move || {
            queue.with_turn(None, None, || {
                events.lock().unwrap().push("file window");
                owner_entered_tx.send(()).unwrap();
                release_file_rx.recv().unwrap();
                events.lock().unwrap().push("file window done");
            });
        });
    }
    owner_entered_rx.recv().unwrap();
    let file_eof = {
        let queue = Arc::clone(&queue);
        let events = Arc::clone(&events);
        std::thread::spawn(move || {
            queue.with_turn(None, None, || {
                events.lock().unwrap().push("file speaker EOF");
            });
        })
    };
    wait_for_waiters(&queue, 1);
    let live = {
        let queue = Arc::clone(&queue);
        let events = Arc::clone(&events);
        let lease = CallLease::new();
        std::thread::spawn(move || {
            queue.with_turn(Some(&lease), None, || {
                events.lock().unwrap().push("live preparation");
                entered_tx.send(()).unwrap();
                release_live_rx.recv().unwrap();
            });
            queue.with_turn(Some(&lease), None, || {
                events.lock().unwrap().push("live window");
            });
        })
    };
    wait_for_waiters(&queue, 2);
    release_file_tx.send(()).unwrap();
    entered_rx.recv().unwrap();
    release_live_tx.send(()).unwrap();
    file_eof.join().unwrap();
    live.join().unwrap();
    let events = events.lock().unwrap();
    assert_eq!(events.first().copied(), Some("file window"));
    assert!(events.contains(&"live preparation"));
    assert!(events.contains(&"file speaker EOF"));
    assert!(events.contains(&"live window"));
}

#[test]
fn call_queue_demotes_a_stopped_waiting_call_without_losing_its_place() {
    let queue = Arc::new(CallQueue::new());
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (owner_entered_tx, owner_entered_rx) = mpsc::channel();
    let (release_owner_tx, release_owner_rx) = mpsc::channel::<()>();
    {
        let queue = Arc::clone(&queue);
        let events = Arc::clone(&events);
        std::thread::spawn(move || {
            queue.with_turn(None, None, || {
                events.lock().unwrap().push("owner");
                owner_entered_tx.send(()).unwrap();
                release_owner_rx.recv().unwrap();
            });
        });
    }
    owner_entered_rx.recv().unwrap();
    let old_mic = CallLease::new();
    let current = CallLease::new();
    let mut threads = Vec::new();
    {
        let (queue, events) = (Arc::clone(&queue), Arc::clone(&events));
        threads.push(std::thread::spawn(move || {
            queue.with_turn(None, None, || events.lock().unwrap().push("first file"));
        }));
    }
    wait_for_waiters(&queue, 1);
    {
        let (queue, events, old_mic) = (Arc::clone(&queue), Arc::clone(&events), old_mic.clone());
        threads.push(std::thread::spawn(move || {
            queue.with_turn(Some(&old_mic), None, || events.lock().unwrap().push("old mic EOF"));
        }));
    }
    wait_for_waiters(&queue, 2);
    {
        let (queue, events) = (Arc::clone(&queue), Arc::clone(&events));
        threads.push(std::thread::spawn(move || {
            queue.with_turn(None, None, || events.lock().unwrap().push("second file"));
        }));
    }
    wait_for_waiters(&queue, 3);
    old_mic.stop();
    {
        let (queue, events, current) = (Arc::clone(&queue), Arc::clone(&events), current.clone());
        threads.push(std::thread::spawn(move || {
            queue.with_turn(Some(&current), None, || events.lock().unwrap().push("new mic"));
        }));
    }
    wait_for_waiters(&queue, 4);
    release_owner_tx.send(()).unwrap();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(
        *events.lock().unwrap(),
        vec!["owner", "new mic", "first file", "old mic EOF", "second file"]
    );
}

#[test]
fn call_queue_cancellation_while_queued_does_not_run_or_strand_a_turn() {
    let queue = Arc::new(CallQueue::new());
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let cancel = TurnCancel::new();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (entered_tx, entered_rx) = mpsc::channel();
    {
        let queue = Arc::clone(&queue);
        let events = Arc::clone(&events);
        std::thread::spawn(move || {
            queue.with_turn(None, None, || {
                events.lock().unwrap().push("owner");
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        });
    }
    entered_rx.recv().unwrap();
    let cancelled = {
        let (queue, events, cancel) = (Arc::clone(&queue), Arc::clone(&events), cancel.clone());
        std::thread::spawn(move || {
            queue.with_turn(Some(&CallLease::new()), Some(&cancel), || {
                events.lock().unwrap().push("cancelled")
            });
        })
    };
    cancel.cancel();
    release_tx.send(()).unwrap();
    cancelled.join().unwrap();
    let later = {
        let (queue, events) = (Arc::clone(&queue), Arc::clone(&events));
        std::thread::spawn(move || {
            queue.with_turn(None, None, || events.lock().unwrap().push("later"));
        })
    };
    later.join().unwrap();
    assert_eq!(*events.lock().unwrap(), vec!["owner", "later"]);
}

#[test]
fn call_queue_cancelled_waiter_unblocks_while_owner_holds_turn() {
    let queue = Arc::new(CallQueue::new());
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let cancel = TurnCancel::new();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (entered_tx, entered_rx) = mpsc::channel();
    {
        let (queue, events) = (Arc::clone(&queue), Arc::clone(&events));
        std::thread::spawn(move || {
            queue.with_turn(None, None, || {
                events.lock().unwrap().push("owner");
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        });
    }
    entered_rx.recv().unwrap();
    let (cancelled_tx, cancelled_rx) = mpsc::channel();
    {
        let (queue, events, cancel) = (Arc::clone(&queue), Arc::clone(&events), cancel.clone());
        std::thread::spawn(move || {
            let result = queue.with_turn(Some(&CallLease::new()), Some(&cancel), || {
                events.lock().unwrap().push("cancelled")
            });
            assert!(result.is_none());
            cancelled_tx.send(()).unwrap();
        });
    }
    wait_for_waiters(&queue, 1);
    cancel.cancel();
    cancelled_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("a cancelled waiter must unblock without waiting for the current owner");
    assert_eq!(*events.lock().unwrap(), vec!["owner"]);
    release_tx.send(()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let later = {
        let (queue, events) = (Arc::clone(&queue), Arc::clone(&events));
        std::thread::spawn(move || {
            queue.with_turn(None, None, || events.lock().unwrap().push("later"));
        })
    };
    later.join().unwrap();
    assert_eq!(*events.lock().unwrap(), vec!["owner", "later"]);
}

#[test]
fn call_queue_turn_cancel_observes_linked_cancellation_scope() {
    let scope = local_asr::Cancellation::default();
    let cancel = TurnCancel::from_cancellation(scope.clone());
    assert!(!cancel.is_cancelled());
    scope.request();
    assert!(cancel.is_cancelled());
}

#[test]
fn session_preparation_snapshots_options_once_and_survives_queue_wait() {
    let queue = Arc::new(CallQueue::new());
    let reads = Arc::new(AtomicUsize::new(0));
    let reads_for_reader = Arc::clone(&reads);
    let preferences = Arc::new(Mutex::new(StreamingOptions {
        word_fallback_ms: 111,
        ..StreamingOptions::default()
    }));
    let preferences_for_reader = Arc::clone(&preferences);
    let preparation = Arc::new(RecognitionSessionPreparation::new(
        Arc::clone(&queue),
        move || {
            reads_for_reader.fetch_add(1, Ordering::SeqCst);
            preferences_for_reader.lock().unwrap().clone()
        },
    ));
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (owner_entered_tx, owner_entered_rx) = mpsc::channel();
    {
        let queue = Arc::clone(&queue);
        std::thread::spawn(move || {
            queue.with_turn(None, None, || {
                owner_entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        });
    }
    owner_entered_rx.recv().unwrap();
    let supplied = StreamingOptions {
        word_fallback_ms: 222,
        ..StreamingOptions::default()
    };
    let preparation_thread = Arc::clone(&preparation);
    let provided = supplied.clone();
    let handle = std::thread::spawn(move || {
        preparation_thread
            .prepare(
                Some(provided),
                None,
                None,
                || None,
                |options| {
                    assert_eq!(options.word_fallback_ms, 222);
                    options.clone()
                },
            )
            .unwrap()
            .unwrap()
    });
    // Editing preferences while queued must not change the supplied snapshot.
    preferences.lock().unwrap().word_fallback_ms = 999;
    release_tx.send(()).unwrap();
    let prepared = handle.join().unwrap();
    assert_eq!(prepared, supplied);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    // Without a supplied snapshot, read exactly once before the wait.
    let snapshot = preparation
        .prepare(None, None, None, || None, |options| options.clone())
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.word_fallback_ms, 999);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn session_preparation_waits_for_incompatible_drain_and_releases_turn_on_failure() {
    let queue = Arc::new(CallQueue::new());
    let options = StreamingOptions::default();
    let preparation = RecognitionSessionPreparation::new(Arc::clone(&queue), {
        let options = options.clone();
        move || options.clone()
    });
    let drain = Arc::new(AtomicUsize::new(0));
    let drain_for_wait = Arc::clone(&drain);
    let mut first = true;
    let value = preparation
        .prepare(
            Some(options.clone()),
            None,
            None,
            move || {
                if first {
                    first = false;
                    let drain = Arc::clone(&drain_for_wait);
                    Some(Box::new(move || {
                        drain.fetch_add(1, Ordering::SeqCst);
                    }))
                } else {
                    None
                }
            },
            |snapshot| snapshot.word_fallback_ms,
        )
        .unwrap()
        .unwrap();
    assert_eq!(value, 400);
    assert_eq!(drain.load(Ordering::SeqCst), 1);
    // A failed preparation releases the turn for the next caller.
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = preparation.prepare(Some(options.clone()), None, None, || None, |_| {
            panic!("preparation failed")
        });
    }));
    assert!(failed.is_err());
    let next = preparation
        .prepare(Some(options), None, None, || None, |snapshot| snapshot.word_fallback_ms)
        .unwrap()
        .unwrap();
    assert_eq!(next, 400);
}

#[test]
fn normal_streaming_join_never_restarts_or_decodes_the_whole_take() {
    let options = StreamingOptions::default();
    let sample_rate = 16_000usize;
    let total_seconds = 65usize;
    let total_samples = total_seconds * sample_rate;
    let audio = vec![1200i16; total_samples];
    let decoded: Arc<Mutex<Vec<AudioWindow>>> = Arc::new(Mutex::new(Vec::new()));
    let committed: Arc<Mutex<Vec<CommittedSegment>>> = Arc::new(Mutex::new(Vec::new()));
    let windows = Arc::clone(&decoded);
    let segments = Arc::clone(&committed);
    let mut session = TranscriptionSession::new(
        options,
        StreamingCorrections::empty(),
        move |window| {
            windows.lock().unwrap().push(window.clone());
            // Mobile-style seam candidates: every window owns one word in its
            // own range; overlap context is decoded but never replayed whole.
            Ok(WindowDecode {
                text: None,
                candidates: Some(vec![Word {
                    text: format!(" w{}", window.owned_start / 16_000),
                    start: window.owned_start + 1,
                    end: window.owned_start + 1600,
                    coarse: false,
                }]),
            })
        },
        move |segment| {
            segments.lock().unwrap().push(segment);
            Ok(())
        },
    )
    .unwrap();

    for chunk in audio.chunks(3_200) {
        session.accept(chunk).unwrap();
    }
    let live = decoded.lock().unwrap().len();
    assert!(live >= 5, "expected progressive live windows, got {live}");
    session.finish().unwrap();
    session.finish().unwrap();
    session.close();

    let windows = decoded.lock().unwrap();
    assert_eq!(windows.len(), live + 1, "Stop must add one pending-tail decode only");
    assert_eq!(windows.iter().filter(|w| w.owned_start == 0).count(), 1);
    assert_eq!(windows[0].owned_start, 0);
    for pair in windows.windows(2) {
        assert_eq!(pair[1].owned_start, pair[0].owned_end, "windows must progress, never restart");
    }
    for window in windows.iter() {
        assert!(window.owned_end - window.owned_start <= 10 * sample_rate as i64);
        assert!(window.samples.len() <= 12 * sample_rate);
    }
    let last = windows.last().unwrap();
    assert_eq!(last.owned_start, windows[windows.len() - 2].owned_end);
    assert_eq!(last.owned_end, total_samples as i64);
    assert!(last.is_final);
    let decoded_samples: usize = windows.iter().map(|w| w.samples.len()).sum();
    assert!(decoded_samples <= total_samples + windows.len() * 2 * sample_rate);
    assert_eq!(committed.lock().unwrap().last().unwrap().end_frame, total_samples as u64);
}

#[test]
fn backend_error_degrades_without_restarting_or_starting_a_second_full_pass() {
    let options = StreamingOptions::default();
    let sample_rate = 16_000usize;
    let total_samples = 45 * sample_rate;
    let audio = vec![1200i16; total_samples];
    let calls: Arc<Mutex<Vec<(i64, i64)>>> = Arc::new(Mutex::new(Vec::new()));
    let committed: Arc<Mutex<Vec<CommittedSegment>>> = Arc::new(Mutex::new(Vec::new()));
    let windows = Arc::clone(&calls);
    let segments = Arc::clone(&committed);
    let mut session = TranscriptionSession::new(
        options,
        StreamingCorrections::empty(),
        move |window| {
            let mut calls = windows.lock().unwrap();
            calls.push((window.owned_start, window.owned_end));
            if calls.len() == 3 {
                return Err("synthetic transient backend failure".into());
            }
            Ok(WindowDecode {
                text: None,
                candidates: Some(vec![Word {
                    text: format!(" w{}", window.owned_start / 16_000),
                    start: window.owned_start + 1,
                    end: window.owned_start + 1600,
                    coarse: false,
                }]),
            })
        },
        move |segment| {
            segments.lock().unwrap().push(segment);
            Ok(())
        },
    )
    .unwrap();

    let mut failed = None;
    for chunk in audio.chunks(3_200) {
        if let Err(error) = session.accept(chunk) {
            failed = Some(error);
            break;
        }
    }
    let error = failed.expect("the synthetic backend failure must surface");
    assert!(error.to_string().contains("transient backend failure"));
    assert!(!session.finished());
    let calls_at_error = calls.lock().unwrap().clone();
    assert_eq!(calls_at_error.len(), 3, "the worker stops on error, it does not restart");
    assert_eq!(calls_at_error.iter().filter(|(start, _)| *start == 0).count(), 1);
    for pair in calls_at_error.windows(2) {
        assert_eq!(pair[1].0, pair[0].1, "error path must not restart earlier audio");
    }
    assert_eq!(committed.lock().unwrap().len(), 2, "only the committed prefix survives");
    // A failed session refuses accept/finish retries with the same error:
    // no retry, no tail replay, no second full pass over the saved audio.
    let retry = session.finish().expect_err("failed session must not retry");
    assert!(retry.to_string().contains("transient backend failure"));
    let retry = session.accept(&[1i16; 8]).expect_err("failed session must not accept more audio");
    assert!(retry.to_string().contains("transient backend failure"));
    assert_eq!(calls.lock().unwrap().len(), calls_at_error.len());
    assert_eq!(committed.lock().unwrap().len(), 2);
    session.close();
    assert!(session.finish().is_ok());
    assert_eq!(calls.lock().unwrap().len(), calls_at_error.len());
}

#[test]
fn stop_decodes_only_the_pending_tail_once_and_never_replays() {
    let options = StreamingOptions::default();
    let sample_rate = 16_000usize;
    let total_samples = 25 * sample_rate;
    let audio = vec![1200i16; total_samples];
    let decoded: Arc<Mutex<Vec<AudioWindow>>> = Arc::new(Mutex::new(Vec::new()));
    let windows = Arc::clone(&decoded);
    let mut session = TranscriptionSession::new(
        options,
        StreamingCorrections::empty(),
        move |window| {
            windows.lock().unwrap().push(window.clone());
            Ok(WindowDecode::text(format!("w{}", window.owned_start)))
        },
        |_| Ok(()),
    )
    .unwrap();
    for chunk in audio.chunks(3_200) {
        session.accept(chunk).unwrap();
    }
    let before = decoded.lock().unwrap().len();
    assert!(before >= 1);
    let live_last_end = decoded.lock().unwrap().last().unwrap().owned_end;
    session.finish().unwrap();
    let after = decoded.lock().unwrap().len();
    assert_eq!(after, before + 1, "Stop decodes the pending tail exactly once");
    let tail = decoded.lock().unwrap().last().unwrap().clone();
    assert_eq!(tail.owned_start, live_last_end);
    assert_eq!(tail.owned_end, total_samples as i64);
    assert!(tail.is_final);
    assert_eq!(decoded.lock().unwrap().iter().filter(|w| w.owned_start == 0).count(), 1);
    session.finish().unwrap();
    session.close();
    assert_eq!(decoded.lock().unwrap().len(), after, "repeat Stop/close must not decode again");
}

#[test]
fn streamed_take_without_committed_words_never_restarts_saved_audio() {
    use crate::recording::PcmSink;
    use crate::retention::{AudioFormat, RetentionPolicy, RetentionWindow};
    use crate::vocabulary::Vocabulary;
    use utterlane_audio_input::InputFormat;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let take = "dictation-streamed-empty";
    let mut sink = PcmSink::new(root, take).unwrap();
    sink.accept(
        InputFormat { channels: 1, sample_rate: 16_000 },
        &[1200; 32_000],
    )
    .unwrap();
    sink.finish().unwrap();
    let selection = EngineSelection {
        executable: root.join("missing-engine"),
        model: root.join("missing-model.gguf"),
        language: None,
        resources: Default::default(),
    };
    let policy = RetentionPolicy {
        text: Some(RetentionWindow::OneHour),
        audio: None,
        audio_format: AudioFormat::Wav,
        import_max_seconds: None,
        import_max_mb: None,
    };
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_streamed_take(take, &selection, policy).unwrap();
    let result = store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert_eq!(result.raw, "");
    assert_eq!(result.corrected, "");
    assert!(
        result.recovery_warning.as_deref().is_some_and(|w| w.contains("not replayed")),
        "empty streamed take must report degradation without replay: {result:?}"
    );
    assert_eq!(store.get(&job.id).unwrap().status, JobStatus::Completed);
}

#[test]
fn streamed_take_uses_committed_live_words_without_any_saved_audio_decode() {
    use crate::recording::PcmSink;
    use crate::retention::{AudioFormat, RetentionPolicy, RetentionWindow};
    use crate::vocabulary::Vocabulary;
    use utterlane_audio_input::InputFormat;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let take = "dictation-streamed-words";
    let mut sink = PcmSink::new(root, take).unwrap();
    sink.accept(
        InputFormat { channels: 1, sample_rate: 16_000 },
        &[1200; 32_000],
    )
    .unwrap();
    sink.commit_segment(0, 32_000, "live committed words").unwrap();
    sink.finish().unwrap();
    let selection = EngineSelection {
        executable: root.join("missing-engine"),
        model: root.join("missing-model.gguf"),
        language: None,
        resources: Default::default(),
    };
    let policy = RetentionPolicy {
        text: Some(RetentionWindow::OneHour),
        audio: None,
        audio_format: AudioFormat::Wav,
        import_max_seconds: None,
        import_max_mb: None,
    };
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_streamed_take(take, &selection, policy).unwrap();
    let result = store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert_eq!(result.raw, "live committed words");
    assert_eq!(result.corrected, "live committed words");
    assert_eq!(result.recovery_warning, None);
    assert_eq!(store.get(&job.id).unwrap().status, JobStatus::Completed);
}


#[test]
fn streamed_take_with_capture_warning_keeps_prefix_and_surfaces_warning() {
    use crate::recording::{PcmSink, read_live_warning, write_live_warning};
    use crate::retention::{AudioFormat, RetentionPolicy, RetentionWindow};
    use crate::vocabulary::Vocabulary;
    use utterlane_audio_input::InputFormat;

    for warning in [
        "Live recognition failed: Decode a timed speech window: resident speech worker reported an error. Committed words were kept without replaying saved audio.",
        "Live recognition failed: Parse timed speech words: invalid timed word frame. Committed words were kept without replaying saved audio.",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let take = "dictation-streamed-warning";
        let mut sink = PcmSink::new(root, take).unwrap();
        sink.accept(
            InputFormat { channels: 1, sample_rate: 16_000 },
            &[1200; 32_000],
        )
        .unwrap();
        sink.commit_segment(0, 16_000, "committed prefix").unwrap();
        sink.finish().unwrap();
        write_live_warning(root, take, warning).unwrap();
        assert_eq!(read_live_warning(root, take).unwrap().as_deref(), Some(warning));
        let selection = EngineSelection {
            executable: root.join("missing-engine"),
            model: root.join("missing-model.gguf"),
            language: None,
            resources: Default::default(),
        };
        let policy = RetentionPolicy {
            text: Some(RetentionWindow::OneHour),
            audio: None,
            audio_format: AudioFormat::Wav,
            import_max_seconds: None,
            import_max_mb: None,
        };
        let store = JobStore::open(root).unwrap();
        let job = store.enqueue_streamed_take(take, &selection, policy).unwrap();
        assert!(read_live_warning(root, take).unwrap().is_none(), "manifest owns the warning after enqueue");
        // A reopened store must still surface the warning from the manifest without any engine call.
        let reopened = JobStore::open(root).unwrap();
        let result = reopened.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
        assert_eq!(result.raw, "committed prefix");
        assert_eq!(result.corrected, "committed prefix");
        assert_eq!(result.recovery_warning.as_deref(), Some(warning));
        assert_eq!(reopened.get(&job.id).unwrap().status, JobStatus::Completed);
    }
}

#[test]
fn streamed_take_provenance_from_capture_consent_prevents_replay() {
    use crate::recording::PcmSink;
    use crate::retention::{AudioFormat, RetentionPolicy, RetentionWindow};
    use crate::vocabulary::Vocabulary;
    use utterlane_audio_input::InputFormat;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let take = "notes-v2-7";
    let policy = RetentionPolicy {
        text: Some(RetentionWindow::OneHour),
        audio: None,
        audio_format: AudioFormat::Wav,
        import_max_seconds: None,
        import_max_mb: None,
    };
    let mut sink = PcmSink::new(root, take).unwrap();
    sink.accept(InputFormat { channels: 1, sample_rate: 16_000 }, &[1200; 16_000]).unwrap();
    sink.finish().unwrap();
    // A v2 capture receipt records that the live streaming session ran.
    let group = root.join(format!("trackset-{take}"));
    std::fs::create_dir(&group).unwrap();
    std::fs::write(
        group.join("routes.json"),
        serde_json::json!({
            "version": 2,
            "take_id": take,
            "started_unix_ms": 1,
            "language": null,
            "streamed_live": true,
            "retention": policy,
            "tracks": [{"journal_id": take, "source": {"Input": null}}]
        })
        .to_string(),
    )
    .unwrap();
    let selection = EngineSelection {
        executable: root.join("missing-engine"),
        model: root.join("missing-model.gguf"),
        language: None,
        resources: Default::default(),
    };
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_recovered_take(take, &selection, None).unwrap();
    let result = store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert_eq!(result.raw, "");
    assert!(result.recovery_warning.as_deref().is_some_and(|w| w.contains("not replayed")));
}


#[test]
fn background_gate_pauses_import_and_explicit_recovery_before_the_engine_starts() {
    use crate::recording::PcmSink;
    use crate::retention::{AudioFormat, RetentionPolicy, RetentionWindow};
    use crate::vocabulary::Vocabulary;
    use utterlane_audio_input::InputFormat;
    use std::process::Command;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let executable = root.join(format!("synthetic{}", std::env::consts::EXE_SUFFIX));
    assert!(Command::new("rustc")
        .args(["--edition=2024", "-o"])
        .arg(&executable)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recording/volatile_cli.rs"))
        .status()
        .unwrap()
        .success());
    let model = root.join("background-marker.gguf");
    std::fs::write(&model, b"GGUF").unwrap();
    let selection = EngineSelection {
        executable,
        model: model.clone(),
        language: None,
        resources: Default::default(),
    };
    let policy = RetentionPolicy {
        text: Some(RetentionWindow::OneHour),
        audio: None,
        audio_format: AudioFormat::Wav,
        import_max_seconds: None,
        import_max_mb: None,
    };
    let mut sink = PcmSink::new(root, "source").unwrap();
    sink.accept(
        InputFormat { channels: 1, sample_rate: 16_000 },
        &[234; 4096],
    )
    .unwrap();
    sink.finish().unwrap();
    let source = root.join("source.wav");
    crate::recording::export_wav(root, "source", &source).unwrap();

    // Import job.
    let paused = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let store = JobStore::open(root).unwrap().with_background_gate(paused.clone(), false);
    let job = store.enqueue_file_with_retention(&source, &selection, policy).unwrap();
    let worker = store.spawn(&job.id, Vocabulary::new(&[]).unwrap()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(180));
    assert!(!model.with_extension("ran").exists(), "background import started while live work was active");
    assert!(!worker.is_finished());
    paused.store(false, std::sync::atomic::Ordering::Release);
    let result = worker.join().unwrap().unwrap();
    assert!(result.corrected.contains("4096 frames ending in 234"), "{result:?}");
    assert!(model.with_extension("ran").exists());

    // Explicit recovery of a take with no committed live text uses the same gate.
    std::fs::remove_file(model.with_extension("ran")).unwrap();
    let take = "background-recovery";
    let mut sink = PcmSink::new(root, take).unwrap();
    sink.accept(
        InputFormat { channels: 1, sample_rate: 16_000 },
        &[234; 4096],
    )
    .unwrap();
    sink.finish().unwrap();
    let paused = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let store = JobStore::open(root).unwrap().with_background_gate(paused.clone(), false);
    let job = store.enqueue_take_with_retention(take, &selection, policy).unwrap();
    let worker = store.spawn(&job.id, Vocabulary::new(&[]).unwrap()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(180));
    assert!(!model.with_extension("ran").exists(), "explicit recovery started while live work was active");
    assert!(!worker.is_finished());
    paused.store(false, std::sync::atomic::Ordering::Release);
    let result = worker.join().unwrap().unwrap();
    assert!(result.corrected.contains("4096 frames ending in 234"), "{result:?}");
    assert!(model.with_extension("ran").exists());
}


#[test]
fn live_worker_error_after_a_committed_prefix_persists_warning_and_prefix() {
    use crate::recording::{PcmSink, read_live_warning};
    use crate::retention::{AudioFormat, RetentionPolicy, RetentionWindow};
    use crate::vocabulary::Vocabulary;
    use utterlane_audio_input::InputFormat;
    use std::process::Command;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let executable = root.join(format!("synthetic{}", std::env::consts::EXE_SUFFIX));
    assert!(Command::new("rustc")
        .args(["--edition=2024", "-o"])
        .arg(&executable)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recording/volatile_cli.rs"))
        .status()
        .unwrap()
        .success());
    let model = root.join("live-fail.gguf");
    std::fs::write(&model, b"GGUF").unwrap();
    let selection = EngineSelection {
        executable,
        model,
        language: None,
        resources: Default::default(),
    };
    let take = "dictation-live-fail";
    let mut sink = PcmSink::new_with_live(root, take, selection.clone()).unwrap();
    let monitor = sink.live_monitor().unwrap();
    sink.accept(
        InputFormat { channels: 1, sample_rate: 16_000 },
        &vec![1200i16; 23 * 16_000],
    )
    .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while monitor.snapshot().error.is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(monitor.snapshot().error.is_some(), "second live window must fail: {:?}", monitor.snapshot());
    sink.finish().unwrap();
    let warning = read_live_warning(root, take).unwrap().expect("live failure warning must persist");
    assert!(warning.contains("Live recognition failed"), "{warning}");
    assert!(warning.contains("without replaying saved audio"), "{warning}");

    let policy = RetentionPolicy {
        text: Some(RetentionWindow::OneHour),
        audio: None,
        audio_format: AudioFormat::Wav,
        import_max_seconds: None,
        import_max_mb: None,
    };
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_streamed_take(take, &selection, policy).unwrap();
    let result = store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert_eq!(result.raw, "live committed prefix");
    assert_eq!(result.corrected, "live committed prefix");
    let result_warning = result.recovery_warning.expect("prefix result must carry the warning");
    assert!(result_warning.contains("Live recognition failed"), "{result_warning}");
    assert_eq!(store.get(&job.id).unwrap().status, JobStatus::Completed);

    // A sidecar write failure must not block recorder sealing; the in-memory
    // monitor warning remains available for Stop and enqueue still succeeds.
    let sealed_dir = tempfile::tempdir().unwrap();
    let sealed_root = sealed_dir.path();
    let second_exe = sealed_root.join(format!("synthetic{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(&selection.executable, &second_exe).unwrap();
    let second_model = sealed_root.join("live-fail.gguf");
    std::fs::write(&second_model, b"GGUF").unwrap();
    let second_selection = EngineSelection {
        executable: second_exe,
        model: second_model,
        language: None,
        resources: Default::default(),
    };
    let second_take = "dictation-live-fail-sidecar";
    std::fs::create_dir(sealed_root.join(format!("capture-live-warning-{second_take}.json")))
        .unwrap();
    let mut sink = PcmSink::new_with_live(sealed_root, second_take, second_selection.clone())
        .unwrap();
    let monitor = sink.live_monitor().unwrap();
    sink.accept(
        InputFormat { channels: 1, sample_rate: 16_000 },
        &vec![1200i16; 23 * 16_000],
    )
    .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while monitor.snapshot().error.is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(monitor.snapshot().error.is_some(), "second live window must fail");
    sink.finish()
        .expect("a live warning sidecar I/O failure must not block sealing the recorder");
    assert!(monitor.warning().is_some());
    assert!(read_live_warning(sealed_root, second_take).is_err());
    let store = JobStore::open(sealed_root).unwrap();
    let job = store
        .enqueue_streamed_take(second_take, &second_selection, policy)
        .expect("a damaged warning sidecar must not block enqueue");
    assert_eq!(store.get(&job.id).unwrap().status, JobStatus::Pending);
}


#[test]
fn live_decode_is_not_blocked_by_a_paused_background_window_on_the_shared_queue() {
    use crate::transcription::backend::CrispBackend;
    use local_asr::Cancellation;
    use std::process::Command as ProcessCommand;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let executable = root.join(format!("synthetic{}", std::env::consts::EXE_SUFFIX));
    assert!(ProcessCommand::new("rustc")
        .args(["--edition=2024", "-o"])
        .arg(&executable)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recording/volatile_cli.rs"))
        .status()
        .unwrap()
        .success());
    let model = root.join("count-frames.gguf");
    std::fs::write(&model, b"GGUF").unwrap();
    let selection = EngineSelection {
        executable,
        model,
        language: None,
        resources: Default::default(),
    };
    let samples = vec![234i16; 320];
    let gate = Arc::new(AtomicBool::new(false));
    let background_cancel = Cancellation::default();
    let background_engine = selection
        .engine(&background_cancel)
        .unwrap()
        .for_background(gate.clone(), true);
    let mut background = CrispBackend::from_engine(background_engine, background_cancel, false);
    background.prepare().unwrap();
    gate.store(true, Ordering::Release);
    let background_thread = {
        let samples = samples.clone();
        std::thread::spawn(move || background.transcribe_window(&samples))
    };
    std::thread::sleep(Duration::from_millis(100));
    let mut live = CrispBackend::new(&selection, Cancellation::default(), true).unwrap();
    live.prepare().unwrap();
    let (live_tx, live_rx) = mpsc::channel();
    let live_thread = {
        let samples = samples.clone();
        std::thread::spawn(move || {
            let _ = live_tx.send(live.transcribe_window(&samples));
        })
    };
    let live_outcome = live_rx.recv_timeout(Duration::from_secs(5));
    if live_outcome.is_err() {
        gate.store(false, Ordering::Release);
    }
    let live_result = live_outcome
        .expect("live decode must not wait behind a paused background window")
        .expect("live backend returned");
    assert!(
        live_result
            .text
            .as_deref()
            .is_some_and(|text| text.contains("320 frames ending in 234")),
        "live window did not decode its owned audio"
    );
    assert!(
        !background_thread.is_finished(),
        "background window must remain yielded while the gate is held"
    );
    gate.store(false, Ordering::Release);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !background_thread.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(background_thread.is_finished(), "background window did not resume after the gate cleared");
    let background_result = background_thread.join().unwrap();
    assert!(
        background_result
            .unwrap()
            .text
            .as_deref()
            .is_some_and(|text| text.contains("320 frames ending in 234"))
    );
    live_thread.join().unwrap();
}

#[test]
fn live_warning_sidecar_bounds_oversized_diagnostics_consistently() {
    use crate::recording::{read_live_warning, write_live_warning};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let medium = format!("Live recognition failed: {}", "m".repeat(12 * 1024));
    write_live_warning(root, "take-medium", &medium).unwrap();
    assert_eq!(
        read_live_warning(root, "take-medium").unwrap().as_deref(),
        Some(medium.as_str()),
        "a diagnostic above the old 8 KiB read limit must round-trip"
    );
    let huge = format!("Live recognition failed: {}", "h".repeat(20 * 1024));
    write_live_warning(root, "take-huge", &huge).unwrap();
    let bounded = read_live_warning(root, "take-huge")
        .unwrap()
        .expect("bounded warning must remain readable");
    assert!(bounded.len() < huge.len());
    assert!(bounded.ends_with("… [truncated]"), "{}", &bounded[bounded.len().saturating_sub(40)..]);
    assert!(bounded.starts_with("Live recognition failed: "));
}

#[test]
fn streamed_enqueue_survives_damaged_sidecar_and_keeps_bounded_oversized_warning() {
    use crate::recording::{PcmSink, read_live_warning, write_live_warning};
    use crate::retention::{AudioFormat, RetentionPolicy, RetentionWindow};
    use crate::vocabulary::Vocabulary;
    use utterlane_audio_input::InputFormat;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let policy = RetentionPolicy {
        text: Some(RetentionWindow::OneHour),
        audio: None,
        audio_format: AudioFormat::Wav,
        import_max_seconds: None,
        import_max_mb: None,
    };
    let selection = EngineSelection {
        executable: root.join("missing-engine"),
        model: root.join("missing-model.gguf"),
        language: None,
        resources: Default::default(),
    };

    let damaged_take = "dictation-damaged-warning-sidecar";
    let mut sink = PcmSink::new(root, damaged_take).unwrap();
    sink.accept(InputFormat { channels: 1, sample_rate: 16_000 }, &[1200; 16_000])
        .unwrap();
    sink.finish().unwrap();
    std::fs::create_dir(root.join(format!("capture-live-warning-{damaged_take}.json"))).unwrap();
    assert!(read_live_warning(root, damaged_take).is_err());
    let store = JobStore::open(root).unwrap();
    let job = store
        .enqueue_streamed_take(damaged_take, &selection, policy)
        .expect("a damaged warning sidecar must not block enqueue");
    let result = store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert!(result.raw.is_empty());
    assert!(
        result
            .recovery_warning
            .as_deref()
            .is_some_and(|warning| warning.contains("not replayed")),
        "{result:?}"
    );

    let oversized_take = "dictation-oversized-warning-sidecar";
    let mut sink = PcmSink::new(root, oversized_take).unwrap();
    sink.accept(InputFormat { channels: 1, sample_rate: 16_000 }, &[1200; 16_000])
        .unwrap();
    sink.finish().unwrap();
    let huge = format!("Live recognition failed: {}", "x".repeat(20 * 1024));
    write_live_warning(root, oversized_take, &huge).unwrap();
    let job = store
        .enqueue_streamed_take(oversized_take, &selection, policy)
        .expect("an oversized warning sidecar must not block enqueue");
    assert!(read_live_warning(root, oversized_take).unwrap().is_none());
    let result = store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    let warning = result.recovery_warning.expect("oversized warning must persist");
    assert!(warning.contains("Live recognition failed"));
    assert!(warning.len() < huge.len());
    assert!(warning.ends_with("… [truncated]"));
}

fn boundary_window(
    owned_start: i64,
    owned_end: i64,
    start_sample: i64,
    sample_count: usize,
    words: &[(&str, i64)],
) -> crate::transcription::seam::BoundarySafeWindow {
    let window = AudioWindow {
        samples: vec![0; sample_count],
        start_sample,
        owned_start,
        owned_end,
        is_final: false,
    };
    let words = words
        .iter()
        .map(|(text, start)| Word {
            text: (*text).to_owned(),
            start: *start,
            end: *start + 50,
            coarse: false,
        })
        .collect();
    crate::transcription::seam::BoundarySafeWindow::new(&window, words)
}

#[test]
fn boundary_safe_join_commits_one_shared_word_and_keeps_order() {
    let left = boundary_window(0, 200, 0, 300, &[(" alpha", 100), (" beta", 190)]);
    let right = boundary_window(200, 400, 100, 400, &[(" beta", 190), (" gamma", 260)]);
    let (first, next) = left.join(right, 100, false).expect("shared boundary word");
    assert_eq!(first.text, "alpha");
    let second = next.finish();
    assert_eq!(format!("{} {}", first.text, second.text), "alpha beta gamma");
    assert_eq!(first.words.len() + second.words.len(), 3);
}

#[test]
fn boundary_safe_quiet_fallback_skips_only_the_disputed_window_on_conflict() {
    let quiet_left = boundary_window(0, 200, 0, 300, &[(" left", 180)]);
    let quiet_right = boundary_window(200, 400, 100, 400, &[(" right", 220)]);
    let (first, next) = quiet_left.join(quiet_right, 100, true).expect("quiet boundary");
    assert_eq!(first.text, "left");
    assert_eq!(format!("{} {}", first.text, next.finish().text), "left right");

    let loud_left = boundary_window(0, 200, 0, 300, &[(" left", 180)]);
    let loud_right = boundary_window(200, 400, 100, 400, &[(" right", 220)]);
    let (committed, skipped) = loud_left
        .join(loud_right, 100, false)
        .expect_err("disagreement without quiet proof must not guess");
    assert_eq!(committed.text, "left");
    assert_eq!(skipped.start_frame, 200);
    assert_eq!(skipped.end_frame, 400);
}

#[test]
fn boundary_safe_mode_stops_with_one_tail_flush_and_never_replays() {
    let options = StreamingOptions::default();
    let sample_rate = 16_000usize;
    let total_samples = 25 * sample_rate;
    let audio = vec![1200i16; total_samples];
    let decoded: Arc<Mutex<Vec<AudioWindow>>> = Arc::new(Mutex::new(Vec::new()));
    let windows = Arc::clone(&decoded);
    let mut session = TranscriptionSession::new(
        options,
        StreamingCorrections::empty(),
        move |window| {
            windows.lock().unwrap().push(window.clone());
            Ok(WindowDecode::text(format!("w{}", window.owned_start)))
        },
        |_| Ok(()),
    )
    .unwrap()
    .with_join_mode(LiveJoinMode::DesktopBoundarySafe);
    for chunk in audio.chunks(3_200) {
        session.accept(chunk).unwrap();
    }
    let before = decoded.lock().unwrap().len();
    assert!(before >= 1);
    let last_live_end = decoded.lock().unwrap().last().unwrap().owned_end;
    session.finish().unwrap();
    let windows = decoded.lock().unwrap();
    assert_eq!(windows.len(), before + 1, "Stop decodes only the pending tail once");
    let tail = windows.last().unwrap();
    assert_eq!(tail.owned_start, last_live_end);
    assert_eq!(tail.owned_end, total_samples as i64);
    assert!(tail.is_final);
    assert_eq!(windows.iter().filter(|w| w.owned_start == 0).count(), 1);
    drop(windows);
    session.finish().unwrap();
    session.close();
    assert_eq!(decoded.lock().unwrap().len(), before + 1);
}

#[test]
fn boundary_safe_decode_error_preserves_the_pending_prefix_without_retry() {
    let options = StreamingOptions::default();
    let sample_rate = 16_000usize;
    let audio = vec![1200i16; 25 * sample_rate];
    let calls: Arc<Mutex<Vec<(i64, i64)>>> = Arc::new(Mutex::new(Vec::new()));
    let committed: Arc<Mutex<Vec<CommittedSegment>>> = Arc::new(Mutex::new(Vec::new()));
    let call_log = Arc::clone(&calls);
    let segments = Arc::clone(&committed);
    let mut session = TranscriptionSession::new(
        options,
        StreamingCorrections::empty(),
        move |window| {
            let mut calls = call_log.lock().unwrap();
            calls.push((window.owned_start, window.owned_end));
            if calls.len() == 2 {
                return Err("synthetic boundary decode failure".into());
            }
            Ok(WindowDecode {
                text: None,
                candidates: Some(vec![Word {
                    text: format!(" w{}", window.owned_start),
                    start: window.owned_start + 1,
                    end: window.owned_start + 1600,
                    coarse: false,
                }]),
            })
        },
        move |segment| {
            segments.lock().unwrap().push(segment);
            Ok(())
        },
    )
    .unwrap()
    .with_join_mode(LiveJoinMode::DesktopBoundarySafe);
    let mut failed = None;
    for chunk in audio.chunks(3_200) {
        if let Err(error) = session.accept(chunk) {
            failed = Some(error);
            break;
        }
    }
    assert!(failed.unwrap().to_string().contains("synthetic boundary decode failure"));
    assert_eq!(committed.lock().unwrap().len(), 1, "the already decoded prefix is committed before failing");
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(calls.lock().unwrap().iter().filter(|(start, _)| *start == 0).count(), 1);
    assert!(session.finish().is_err());
    assert_eq!(calls.lock().unwrap().len(), 2, "failure never retries or replays");
}

#[test]
fn boundary_safe_conflict_skips_only_the_disputed_window_and_continues_without_replay() {
    let mut opts = StreamingOptions::default();
    opts.sample_rate = 100;
    opts.window_seconds = 2.0;
    opts.min_seconds = 1.0;
    opts.left_context_seconds = 0.5;
    opts.right_context_seconds = 0.5;
    opts.silence_duration_ms = 100;
    let audio = vec![1200i16; 500];
    let calls: Arc<Mutex<Vec<(i64, i64)>>> = Arc::new(Mutex::new(Vec::new()));
    let committed: Arc<Mutex<Vec<CommittedSegment>>> = Arc::new(Mutex::new(Vec::new()));
    let skipped: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    let call_log = Arc::clone(&calls);
    let segments = Arc::clone(&committed);
    let skips = Arc::clone(&skipped);
    let mut session = TranscriptionSession::new(
        opts,
        StreamingCorrections::empty(),
        move |window| {
            call_log
                .lock()
                .unwrap()
                .push((window.owned_start, window.owned_end));
            let word = match window.owned_start {
                0 => (" alpha", 180),
                200 => (" beta", 220),
                _ => (" gamma", 420),
            };
            Ok(WindowDecode {
                text: None,
                candidates: Some(vec![Word {
                    text: word.0.to_owned(),
                    start: word.1,
                    end: word.1 + 10,
                    coarse: false,
                }]),
            })
        },
        move |segment| {
            segments.lock().unwrap().push(segment);
            Ok(())
        },
    )
    .unwrap()
    .with_join_mode(LiveJoinMode::DesktopBoundarySafe)
    .with_skipped_observer(move |start, end| skips.lock().unwrap().push((start, end)));
    for chunk in audio.chunks(17) {
        session.accept(chunk).unwrap();
    }
    session.finish().unwrap();
    assert_eq!(
        calls.lock().unwrap().iter().map(|&(s, e)| (s, e)).collect::<Vec<_>>(),
        vec![(0, 200), (200, 400), (400, 500)]
    );
    assert_eq!(&*skipped.lock().unwrap(), &[(200, 400)]);
    let texts: Vec<_> = committed
        .lock()
        .unwrap()
        .iter()
        .map(|segment| segment.text.clone())
        .collect();
    assert_eq!(texts, vec!["alpha".to_owned(), "gamma".to_owned()]);
    assert_eq!(
        calls.lock().unwrap().iter().filter(|(start, _)| *start == 0).count(),
        1,
        "a disputed seam never restarts the take"
    );
}
