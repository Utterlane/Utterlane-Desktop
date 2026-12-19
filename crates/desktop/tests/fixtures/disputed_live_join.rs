//! The decoder supplies deterministic timed words. The real scheduler follows the real PCM journal.
use super::{Cancellation, InputFormat, LiveMonitor, OwnedWindows, TimedWord, recognize_windows};
use crate::live::StoppedLiveCoverage;
use crate::transcription::{EngineSelection, SpeechInputs};
use capture_store::{PcmFollower, PcmFormat, Record, State, Store, Summary};
use std::{
    fs,
    io::{self, Read},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RATE: usize = 16_000;
const SECONDS: usize = 42;
const STOP: usize = 41 * RATE + RATE / 2;
const FIRST_COMMIT: u64 = 5 * RATE as u64;
const TIMEOUT: Duration = Duration::from_secs(8);

struct ObservedFollower {
    reader: PcmFollower,
    decoded_windows: Arc<AtomicUsize>,
    requested_after_dispute: Arc<AtomicBool>,
}

impl Read for ObservedFollower {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // The third decode's return precedes the disputed join. Only a scheduler
        // that processed that join and continued can ask for more PCM here.
        if self.decoded_windows.load(Ordering::Acquire) >= 3 {
            self.requested_after_dispute.store(true, Ordering::Release);
        }
        self.reader.read(buf)
    }
}

struct Observation {
    root: PathBuf,
    monitor: LiveMonitor,
    summary: Summary,
    live_word_before_stop: bool,
    worker_running_before_stop: bool,
    words_after_stop: Vec<String>,
    skipped_frames: u64,
    decode_error: Option<String>,
    requests: Vec<(usize, usize)>,
    saved_segments: Vec<(u64, u64, String)>,
}

fn selection_paths(root: &PathBuf) -> EngineSelection {
    EngineSelection {
        executable: root.join("unused-engine"),
        model: root.join("synthetic-model"),
        language: None,
        resources: Default::default(),
    }
}

fn synthetic_selection(root: &PathBuf) -> EngineSelection {
    let selection = selection_paths(root);
    fs::write(&selection.model, b"synthetic model identity").unwrap();
    selection
}

fn set_captured(monitor: &LiveMonitor, frames: usize) {
    let mut state = monitor.state();
    state.captured_frames = frames as u64;
}

fn witness(dispute: bool) -> Observation {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("utterlane-join-{}-{nonce}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let store = Store::open(&root).unwrap();
    let format = InputFormat { sample_rate: RATE as u32, channels: 1 };
    let source_format = PcmFormat { sample_rate: format.sample_rate, channels: format.channels };
    let mut recorder = store.start("take", source_format).unwrap();
    // Every context start is a multiple of 32 frames; its first sample identifies its source offset.
    let source: Arc<[i16]> = (0..SECONDS * RATE)
        .map(|frame| i16::try_from(1000 + frame / 32).unwrap())
        .collect();
    let selection = synthetic_selection(&root);
    let monitor = LiveMonitor::new(Some(&selection));
    monitor.0.timestamp_owned.store(true, Ordering::Relaxed);
    *monitor.0.timed_inputs.lock().unwrap() =
        Some(SpeechInputs::read(vec![selection.model.clone()]).unwrap());
    let worker_monitor = monitor.clone();
    let input = ObservedFollower {
        reader: recorder.follow_pcm(),
        decoded_windows: Arc::new(AtomicUsize::new(0)),
        requested_after_dispute: Arc::new(AtomicBool::new(false)),
    };
    let requested_after_dispute = input.requested_after_dispute.clone();
    let decoded_windows = input.decoded_windows.clone();
    let observed_source = source.clone();
    let (send, commits) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        let mut accepted_end = 0;
        let result = recognize_windows(
            input,
            format,
            OwnedWindows::new(format).unwrap(),
            &worker_monitor,
            &Cancellation::default(),
            crate::live_speakers::SpeakerFeed::default(),
            false,
            |samples, observed_format| {
                assert_eq!(observed_format, format);
                let first = usize::try_from(samples[0] - 1000).unwrap() * 32;
                let end = first + samples.len();
                assert_eq!(samples, &observed_source[first..end]);
                requests.push((first, end));
                let words = (0..SECONDS).filter_map(|ordinal| {
                    let start = ordinal * RATE + RATE / 4;
                    let finish = start + RATE / 10;
                    (first <= start && finish <= end).then(|| TimedWord {
                        start_frame: (start - first) as u32,
                        end_frame: Some((finish - first) as u32),
                        text: if dispute && first == 14 * RATE && ordinal == 15 {
                            " conflicting".into()
                        } else {
                            format!(" word{ordinal:02}")
                        },
                    })
                }).collect();
                decoded_windows.store(requests.len(), Ordering::Release);
                Ok(Some(words))
            },
            |segment| {
                assert!(
                    segment.start_frame >= accepted_end,
                    "accepted segments must never overlap or move backwards",
                );
                accepted_end = segment.end_frame;
                send.send(segment).map_err(io::Error::other)
            },
        );
        (result.err().map(|error| error.to_string()), requests)
    });

    assert_eq!(recorder.append_pcm(&source[..16 * RATE]).unwrap(), (16 * RATE) as u64);
    set_captured(&monitor, 16 * RATE);
    let first = commits.recv_timeout(TIMEOUT).expect("an agreed join must supply a real checkpoint");
    assert_eq!((first.start_frame, first.end_frame), (0, FIRST_COMMIT));
    assert_eq!(first.text, "word00 word01 word02 word03 word04");
    recorder.commit_segment(first.start_frame, first.end_frame, &first.text).unwrap();

    // Withhold later input until the third decode either stops the scheduler or lets it ask for more.
    assert_eq!(recorder.append_pcm(&source[16 * RATE..26 * RATE]).unwrap(), (26 * RATE) as u64);
    set_captured(&monitor, 26 * RATE);
    wait_until(|| worker.is_finished() || requested_after_dispute.load(Ordering::Acquire));
    assert_eq!(recorder.append_pcm(&source[26 * RATE..STOP]).unwrap(), STOP as u64);
    set_captured(&monitor, STOP);
    let later_word = || monitor.state().tentative.as_ref()
        .is_some_and(|draft| draft.text.split_whitespace().any(|word| word == "word34"));
    wait_until(|| worker.is_finished() || later_word());
    let live_word_before_stop = later_word();
    let worker_running_before_stop = !worker.is_finished();

    assert_eq!(recorder.append_pcm(&source[STOP..]).unwrap(), source.len() as u64);
    set_captured(&monitor, source.len());
    recorder.end_pcm_followers();
    let (decode_error, requests) = worker.join().unwrap();
    for segment in commits {
        recorder.commit_segment(segment.start_frame, segment.end_frame, &segment.text).unwrap();
    }
    recorder.finish().unwrap();

    let mut recovered = store.recover("take").unwrap();
    let summary = recovered.summary();
    assert_eq!((summary.frames, summary.state), (source.len() as u64, State::Completed));
    let mut compared = 0;
    let mut saved_segments = Vec::new();
    recovered.visit(|record| {
        match record {
            Record::Pcm(bytes) => {
                for sample in bytes.chunks_exact(2) {
                    assert_eq!(sample, source[compared].to_le_bytes());
                    compared += 1;
                }
            }
            Record::Segment { start_frame, end_frame, text } => {
                saved_segments.push((start_frame, end_frame, text.to_owned()));
            }
        }
        Ok(())
    }).unwrap();
    assert_eq!(compared, source.len(), "check every sample after the failed caption join");
    let words_after_stop = saved_segments.iter()
        .flat_map(|(_, _, text)| text.split_whitespace().map(str::to_owned))
        .collect();
    let skipped_frames = monitor.state().skipped_frames;
    eprintln!(
        "dispute={dispute}; requests={requests:?}; later_draft_before_stop={live_word_before_stop}; \
         acknowledged_frames={compared}; journal_segments={}; decoder_error={decode_error:?}",
        summary.segments,
    );
    Observation {
        root,
        monitor,
        summary,
        live_word_before_stop,
        worker_running_before_stop,
        words_after_stop,
        skipped_frames,
        decode_error,
        requests,
        saved_segments,
    }
}

fn wait_until(mut satisfied: impl FnMut() -> bool) {
    let start = Instant::now();
    while !satisfied() {
        assert!(start.elapsed() < TIMEOUT, "scheduler did not reach the next controlled boundary");
        thread::park_timeout(Duration::from_millis(2));
    }
}

fn phrase(words: impl IntoIterator<Item = usize>) -> String {
    words.into_iter().map(|word| format!("word{word:02}")).collect::<Vec<_>>().join(" ")
}

#[test]
fn matching_joins_show_and_commit_every_synthetic_word() {
    let observed = witness(false);
    assert!(observed.live_word_before_stop);
    assert!(observed.worker_running_before_stop);
    assert!(observed.decode_error.is_none());
    assert_eq!(observed.words_after_stop, (0..SECONDS).map(|word| format!("word{word:02}")).collect::<Vec<_>>());
    assert_eq!(observed.skipped_frames, 0);
    assert_eq!(observed.saved_segments.last().unwrap().1, (SECONDS * RATE) as u64);
}

#[test]
fn disputed_join_allows_later_drafts_but_does_not_extend_the_checkpoint() {
    let observed = witness(true);
    assert_eq!(
        &observed.requests[..5],
        &[
            (0, 6 * RATE),
            (4 * RATE, 16 * RATE),
            (14 * RATE, 26 * RATE),
            (24 * RATE, 36 * RATE),
            (34 * RATE, 42 * RATE),
        ],
        "the scheduler must keep reading and decode a fresh window after the dispute",
    );
    assert!(
        observed.live_word_before_stop && observed.worker_running_before_stop,
        "later live captions must advance before Stop; worker error: {:?}",
        observed.decode_error,
    );
    assert!(observed.decode_error.is_none(), "a seam dispute is not a capture failure");
    assert_eq!(
        observed.saved_segments,
        [
            (0, FIRST_COMMIT, phrase(0..5)),
            (5 * RATE as u64, 15 * RATE as u64, phrase(5..15)),
            (25 * RATE as u64, 35 * RATE as u64, phrase(25..35)),
            (35 * RATE as u64, (SECONDS * RATE) as u64, phrase(35..SECONDS)),
        ],
        "the already left-validated window is committed; only the conflicting next window is locally unresolved",
    );
    assert_eq!(
        observed.words_after_stop,
        phrase((0..15).chain(25..SECONDS)).split_whitespace().map(str::to_owned).collect::<Vec<_>>(),
        "live words stay ordered and unique around the bounded local dispute",
    );
    assert!(
        !observed.words_after_stop.iter().any(|word| word == "word15"),
        "the disputed hypothesis must never become accepted text",
    );
    assert_eq!(
        observed.skipped_frames,
        (10 * RATE) as u64,
        "only the discarded local window span is reported skipped",
    );
}

#[test]
fn disputed_stop_reuses_sealed_windows_and_locally_decodes_only_the_conflict_span() {
    let observed = witness(true);
    let selection = selection_paths(&observed.root);
    {
        let mut state = observed.monitor.state();
        state.phase = crate::live::LivePhase::Stopped;
        state.captured_frames = (SECONDS * RATE) as u64;
        state.committed_frames = (32 * RATE) as u64;
        state.committed_segments = 4;
    }
    let store = Store::open(&observed.root).unwrap();
    let mut recovered = store.recover("take").unwrap();
    let proof = StoppedLiveCoverage::from_stop(
        &observed.root,
        "take",
        &selection,
        &observed.monitor,
        observed.summary,
    )
    .expect("forward per-window receipts authorize reuse without quiet coverage");
    assert!(proof.is_timed_prefix());
    let verified = proof
        .verified_live(&mut recovered)
        .unwrap()
        .expect("sealed window receipts preserve both sides of the conflict");
    assert_eq!(verified.text, phrase(0..15));
    assert!(verified.tail.is_empty());
    assert_eq!(verified.tail_frames, (10 * RATE) as u64);
    let mut decoded_ranges = Vec::new();
    let mut edge_drift = Vec::new();
    let mut published = Vec::new();
    let tail = verified
        .decode_repair_streaming(
            &mut recovered,
            RATE as u32,
            &Cancellation::default(),
            |pcm, window| {
                let first = usize::try_from(pcm[0] - 1000).unwrap() * 32;
                let end = first + pcm.len();
                decoded_ranges.push(first..end);
                assert!(window.input_frames > 0 && window.input_frames == pcm.len() as u64);
                let edge = RATE / 2;
                let words = (0..SECONDS)
                    .filter_map(|ordinal| {
                        let start = ordinal * RATE + RATE / 4;
                        let finish = start + RATE / 10;
                        if !(first <= start && finish <= end) {
                            return None;
                        }
                        // Context-dependent CTC/attention behavior on continuous
                        // speech: words near the local input edges can drift or
                        // disappear when local context differs from the live
                        // window context. Stable interior words remain anchored.
                        if start < first + edge || finish > end - edge {
                            edge_drift.push(ordinal);
                            return None;
                        }
                        Some(TimedWord {
                            start_frame: (start - first) as u32,
                            end_frame: Some((finish - first) as u32),
                            text: format!(" word{ordinal:02}"),
                        })
                    })
                    .collect();
                Ok(Some(words))
            },
            |text| published.push(text.to_owned()),
        )
        .expect("local repair reconciles anchored receipts and decodes only the conflict span");
    assert_eq!(
        decoded_ranges,
        vec![13 * RATE..19 * RATE, 17 * RATE..27 * RATE],
        "the conflict span is repaired with two seconds of context in two bounded windows"
    );
    assert_eq!(
        edge_drift,
        vec![13, 17],
        "the context-dependent witness must exercise drift at both local input edges"
    );
    assert_eq!(tail, phrase(15..SECONDS));
    let full = format!("{} {}", verified.text, tail);
    assert_eq!(full, phrase(0..SECONDS));
    for text in &published {
        assert!(full.starts_with(text), "published unverified text: {text:?}");
    }
    assert_eq!(published.last().map(String::as_str), Some(full.as_str()));
    assert_eq!(observed.monitor.snapshot().skipped_frames, (10 * RATE) as u64);
}

/// The live scheduler is journal-only here; this asserts the recovery invariant at
/// the boundary a final engine failure would expose: the full original PCM and the
/// committed prefix remain readable even when the replay engine cannot run.
#[test]
fn a_failed_final_engine_keeps_audio_and_the_committed_prefix() {
    use capture_store::Recovered;
    fn failing_replay(recovered: &mut Recovered) -> io::Result<String> {
        let mut pcm = Vec::new();
        recovered.visit(|record| {
            if let Record::Pcm(bytes) = record {
                pcm.extend_from_slice(bytes);
            }
            Ok(())
        })?;
        assert_eq!(pcm.len(), SECONDS * RATE * 2);
        Err(io::Error::other("final engine unavailable"))
    }

    let observed = witness(true);
    let store = Store::open(&observed.root).unwrap();
    let mut recovered = store.recover("take").unwrap();
    let before = recovered.summary();
    assert!(failing_replay(&mut recovered).is_err());
    let after = store.recover("take").unwrap().summary();
    assert_eq!(before, after);
    assert_eq!((after.frames, after.state), ((SECONDS * RATE) as u64, State::Completed));
    assert_eq!(after.segments, 4);
    assert_eq!(observed.saved_segments.first().unwrap().0, 0);
}
