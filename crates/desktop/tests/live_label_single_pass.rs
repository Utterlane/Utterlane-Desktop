//! Deterministic witness for the live single-decode speaker-label invariant.
//!
//! The model-dependent `streaming_speakers_attach_to_the_committed_meeting_without_another_decode`
//! test in `tests/live.rs` proves the same contract with real workers and catalog weights. This
//! test keeps the scheduling inputs synthetic: a scripted timed decoder supplies the word clock,
//! and a fake streaming speaker backend supplies one 10 ms observation row per input block. No
//! GGUF, microphone, network, child process or audio device is opened.
//!
//! The invariant has three parts:
//! 1. Each owned recognition window is decoded exactly once. Speaker labels reuse those words;
//!    they never launch a second speech pass.
//! 2. A word's label becomes visible only after the capture writer has committed its journal
//!    boundary. A label prepared ahead of the journal stays hidden.
//! 3. On success every committed word receives exactly one label, and the labelled text is the
//!    committed word sequence.

use super::{LiveMonitor, OwnedWindows, recognize_windows};
use crate::live_speakers::{
    CaptureSpeakers, LiveSpeakerCaption, LiveSpeakerResult,
    backend::{Backend, Capabilities, Delivery, Factory},
    backend_tests::SERIAL,
};
use local_asr::{Cancellation, TimedWord, speaker_stream::SPEAKER_CHANNELS};
use std::{
    collections::BTreeSet,
    io::{self, Cursor},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use utterlane_audio_input::InputFormat;

const RATE: u32 = 16_000;
const FRAMES_PER_MS: u64 = RATE as u64 / 1000;
const TOTAL_SECONDS: u64 = 12;
const WORD_PERIOD_MS: u64 = 500;
const WORD_LENGTH_MS: u64 = 300;
const TOTAL_WORDS: u64 = 24;

fn format() -> InputFormat {
    InputFormat {
        sample_rate: RATE,
        channels: 1,
    }
}

/// A continuous ramp whose first sample identifies the absolute source frame of a window.
/// The fake decoder uses this marker to place its words on the original clock, exactly as the
/// production decoder receives context before the owned interval.
fn ramp(seconds: u64) -> Vec<i16> {
    (0..seconds * u64::from(RATE))
        .map(|frame| (1000 + frame / 32) as i16)
        .collect()
}

/// One timed word every 500 ms, each 300 ms long. The 5 s early cut falls on the start of word
/// 10, so the shared seam has matching words on both sides and each word remains owned once.
fn word_table() -> Vec<(u64, u64, String)> {
    (0..TOTAL_WORDS)
        .map(|index| {
            let start_ms = index * WORD_PERIOD_MS;
            (
                start_ms * FRAMES_PER_MS,
                (start_ms + WORD_LENGTH_MS) * FRAMES_PER_MS,
                format!("w{index}"),
            )
        })
        .collect()
}

/// Voices alternate every word. Adjacent spans therefore cannot merge, which makes the number
/// of returned spans equal to the number of committed words.
fn active_speaker(row: u64) -> Option<u8> {
    let ms = row * 10;
    let slot = ms / WORD_PERIOD_MS;
    (ms % WORD_PERIOD_MS < WORD_LENGTH_MS).then_some((slot % 2) as u8 + 1)
}

struct WordClockFactory {
    pushed: Arc<AtomicU64>,
}

struct WordClockBackend {
    frames: u64,
    pending: Vec<[f32; SPEAKER_CHANNELS]>,
    pushed: Arc<AtomicU64>,
}

impl Factory for WordClockFactory {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            delivery: Delivery::Streaming,
            live_lag_frames: 159,
            final_lag_frames: 159,
        }
    }

    fn start(&self, _: &Path, _: Cancellation) -> io::Result<Box<dyn Backend + Send>> {
        Ok(Box::new(WordClockBackend {
            frames: 0,
            pending: Vec::new(),
            pushed: Arc::clone(&self.pushed),
        }))
    }
}

impl Backend for WordClockBackend {
    fn push(&mut self, pcm: &[i16]) -> io::Result<()> {
        self.pushed.fetch_add(pcm.len() as u64, Ordering::AcqRel);
        let before = self.frames / 160;
        self.frames += pcm.len() as u64;
        let after = self.frames / 160;
        for row in before..after {
            let mut observation = [0.0; SPEAKER_CHANNELS];
            if let Some(speaker) = active_speaker(row) {
                observation[usize::from(speaker - 1)] = 0.9;
            }
            self.pending.push(observation);
        }
        Ok(())
    }

    fn poll(&mut self) -> Vec<[f32; SPEAKER_CHANNELS]> {
        std::mem::take(&mut self.pending)
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn cancel(&mut self) {}
}

fn speaker_fixture(take: &str) -> (CaptureSpeakers, LiveSpeakerResult, Arc<AtomicU64>) {
    let pushed = Arc::new(AtomicU64::new(0));
    let (capture, result) = CaptureSpeakers::start_with(
        take,
        PathBuf::new(),
        WordClockFactory {
            pushed: Arc::clone(&pushed),
        },
        Duration::from_secs(2),
    )
    .expect("the fake speaker backend must start");
    (capture, result, pushed)
}

fn await_caption(
    speakers: &LiveSpeakerResult,
    what: &str,
    mut ready: impl FnMut(&LiveSpeakerCaption) -> bool,
) -> LiveSpeakerCaption {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(caption) = speakers.caption()
            && ready(&caption)
        {
            return caption;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Wait until the gated batch has been processed. The accepted caption is replaced by the
/// future-boundary batch and therefore disappears from `caption()` without becoming visible.
fn await_gated_word(speakers: &LiveSpeakerResult) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match speakers.caption() {
            None => return,
            Some(caption) if !caption.text.contains("future") => {}
            Some(caption) => panic!("future label visible before its journal commit: {caption:?}"),
        }
        assert!(
            Instant::now() < deadline,
            "the gated future word was not processed in time"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn expected_windows(format: InputFormat, pcm: &[i16]) -> Vec<(u64, u64, u64, u64)> {
    let channels = usize::from(format.channels);
    let mut windows = OwnedWindows::new(format).expect("the fixture format supports owned windows");
    let mut seen = Vec::new();
    windows
        .accept(pcm, &mut |first, owned, input| {
            seen.push((
                first,
                owned.start,
                owned.end,
                first + (input.len() / channels) as u64,
            ));
            Ok(())
        })
        .unwrap();
    windows
        .finish(&mut |first, owned, input| {
            seen.push((
                first,
                owned.start,
                owned.end,
                first + (input.len() / channels) as u64,
            ));
            Ok(())
        })
        .unwrap();
    seen
}

#[test]
fn single_decode_supplies_only_journal_committed_speaker_labels() {
    let _serial = SERIAL.lock().unwrap();
    let format = format();

    // Part 1: a label prepared for a later journal boundary stays hidden until that boundary is
    // committed. The visible "past" word establishes that the worker has processed the batch.
    let (mut capture, speakers, _) = speaker_fixture("journal-gate");
    let gating_pcm = ramp(2);
    assert!(capture.audio(0, format, &gating_pcm));
    let gating_words = capture.word_output();
    assert!(gating_words.words(vec![crate::live_speakers::SpeakerWord {
        start_ms: 500,
        end_ms: 800,
        text: " past".into(),
        journal_boundary: 0,
    }]));
    let past = await_caption(&speakers, "the committed past word", |caption| {
        !caption.provisional && caption.text.contains("past")
    });
    assert!(!past.text.contains("future"));
    assert!(gating_words.words(vec![crate::live_speakers::SpeakerWord {
        start_ms: 1000,
        end_ms: 1300,
        text: " future".into(),
        journal_boundary: 2 * u64::from(RATE),
    }]));
    await_gated_word(&speakers);
    assert!(
        speakers.caption().is_none(),
        "an uncommitted label was visible"
    );
    gating_words.committed(2 * u64::from(RATE));
    let future = await_caption(&speakers, "the journal-committed future word", |caption| {
        !caption.provisional && caption.text.contains("future")
    });
    assert_eq!(future.speaker, Some(1));
    capture.finish();
    let gating_labels = speakers.wait(&Cancellation::default()).unwrap();
    assert_eq!(gating_labels.len(), 2);
    assert!(gating_labels.iter().all(|label| label.speaker.is_some()));
    assert_eq!(
        gating_labels
            .iter()
            .map(|label| label.text.trim())
            .collect::<Vec<_>>(),
        ["past", "future"]
    );

    // Part 2: the same fake decoder words feed the real owned-window scheduler and the fake
    // speaker worker. Exactly one decode request is issued for each owned window; the returned
    // labels cover the committed words and no others.
    let pcm = ramp(TOTAL_SECONDS);
    let source: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    let expected = expected_windows(format, &pcm);
    assert_eq!(expected.len(), 2, "the fixture must exercise a seam");
    let (mut capture, speakers, pushed) = speaker_fixture("single-pass");
    assert!(capture.audio(0, format, &pcm));
    let words = capture.word_output();
    let acknowledged = words.clone();
    let table = word_table();
    let mut requests = Vec::new();
    let mut segments = Vec::new();
    let complete = recognize_windows(
        Cursor::new(source),
        format,
        OwnedWindows::new(format).unwrap(),
        &LiveMonitor::new(None),
        &Cancellation::default(),
        Some(words).into(),
        false,
        |window, input| {
            let first = (u64::try_from(window[0]).unwrap() - 1000) * 32;
            let frames = (window.len() / usize::from(input.channels)) as u64;
            let end = first + frames;
            requests.push((first, end));
            Ok(Some(
                table
                    .iter()
                    .filter_map(|(start, finish, text)| {
                        (*start >= first && *finish <= end).then(|| TimedWord {
                            start_frame: (start - first) as u32,
                            end_frame: Some((finish - first) as u32),
                            text: format!(" {text}"),
                        })
                    })
                    .collect(),
            ))
        },
        |segment| {
            // This is the journal-commit point. Only now may the speaker worker expose its labels.
            acknowledged.committed(segment.end_frame);
            segments.push(segment);
            Ok(())
        },
    )
    .unwrap();
    assert!(
        complete,
        "the timed decoder must complete the owned windows"
    );
    capture.finish();
    let labels = speakers.wait(&Cancellation::default()).unwrap();

    assert_eq!(
        requests.len(),
        expected.len(),
        "one recognition request per owned window"
    );
    assert_eq!(
        segments.len(),
        expected.len(),
        "one committed segment per owned window"
    );
    let unique: BTreeSet<_> = requests.iter().copied().collect();
    assert_eq!(
        unique.len(),
        requests.len(),
        "an owned window was decoded twice"
    );
    for (index, window) in expected.iter().enumerate() {
        assert_eq!(
            requests[index],
            (window.0, window.3),
            "request {index} did not cover its owned window"
        );
        assert_eq!(
            (segments[index].start_frame, segments[index].end_frame),
            (window.1, window.2),
            "segment {index} did not match its owned window"
        );
    }

    let committed: Vec<_> = segments
        .iter()
        .flat_map(|segment| segment.text.split_whitespace())
        .collect();
    assert_eq!(
        committed,
        (0..TOTAL_WORDS)
            .map(|index| format!("w{index}"))
            .collect::<Vec<_>>(),
        "the seam must preserve every committed word once"
    );
    assert_eq!(
        labels.len(),
        committed.len(),
        "each committed word must receive one label"
    );
    for (label, word) in labels.iter().zip(&committed) {
        assert_eq!(label.text.trim(), *word);
        assert!(
            label.speaker.is_some(),
            "the deterministic fixture labels every word"
        );
        let start = label.start_ms * FRAMES_PER_MS;
        let end = label.end_ms * FRAMES_PER_MS;
        assert!(
            segments
                .iter()
                .any(|segment| start >= segment.start_frame && end <= segment.end_frame),
            "label {label:?} falls outside the journal-committed windows"
        );
    }
    assert_eq!(
        pushed.load(Ordering::Acquire),
        pcm.len() as u64,
        "speaker inference consumed the owned audio exactly once"
    );
}
