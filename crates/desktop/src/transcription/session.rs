//! Faithful Rust port of Mobile `TranscriptionSession.kt` (standard windowed
//! path): file and live sources share ownership, corrections and append-only
//! result delivery. At Stop only the pending tail window is decoded once.

use crate::transcription::{
    backend::WindowDecode,
    corrections::StreamingCorrections,
    seam::SeamReconciler,
    segmenter::{AudioSegmenter, AudioWindow, StreamingOptions, Word},
};
use std::{
    io,
    time::Instant,
};

/// A committed append-only segment with its owned frame range and the owned
/// timed words of the same window (for progressive speaker labeling).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedSegment {
    pub start_frame: u64,
    pub end_frame: u64,
    pub text: String,
    pub words: Vec<Word>,
}

type Sink = Box<dyn FnMut(CommittedSegment) -> io::Result<()> + Send>;
type Decode = Box<dyn FnMut(&AudioWindow) -> Result<WindowDecode, String> + Send>;
type Processed = Box<dyn FnMut(u64, u64) + Send>;

/// One bounded-window transcription session. It never replays accepted audio
/// and emits only owned, seam-reconciled, corrected text in append order.
pub struct TranscriptionSession {
    options: StreamingOptions,
    corrections: StreamingCorrections,
    seam: SeamReconciler,
    segmenter: AudioSegmenter,
    decode: Decode,
    sink: Sink,
    on_processed: Option<Processed>,
    closed: bool,
    finished: bool,
    failure: Option<String>,
    total_samples: u64,
    last_owned_end: u64,
    committed_segments: u64,
}

impl TranscriptionSession {
    pub fn new(
        options: StreamingOptions,
        corrections: StreamingCorrections,
        decode: impl FnMut(&AudioWindow) -> Result<WindowDecode, String> + Send + 'static,
        sink: impl FnMut(CommittedSegment) -> io::Result<()> + Send + 'static,
    ) -> Result<Self, String> {
        let segmenter = AudioSegmenter::new(&options, false)?;
        let seam = SeamReconciler::new(options.sample_rate, 320, 1000);
        Ok(Self {
            options,
            corrections,
            seam,
            segmenter,
            decode: Box::new(decode),
            sink: Box::new(sink),
            on_processed: None,
            closed: false,
            finished: false,
            failure: None,
            total_samples: 0,
            last_owned_end: 0,
            committed_segments: 0,
        })
    }

    pub fn with_processed_observer(
        mut self,
        observe: impl FnMut(u64, u64) + Send + 'static,
    ) -> Self {
        self.on_processed = Some(Box::new(observe));
        self
    }

    pub fn options(&self) -> &StreamingOptions {
        &self.options
    }

    pub fn finished(&self) -> bool {
        self.finished
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    pub fn committed_segments(&self) -> u64 {
        self.committed_segments
    }

    /// Feed captured audio. Output is identical regardless of chunk sizes.
    pub fn accept(&mut self, samples: &[i16]) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Transcription session is closed",
            ));
        }
        if self.finished {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Transcription session is finished",
            ));
        }
        if let Some(error) = &self.failure {
            return Err(io::Error::other(error.clone()));
        }
        if samples.is_empty() {
            return Ok(());
        }
        self.total_samples = self.total_samples.saturating_add(samples.len() as u64);
        let Self {
            segmenter,
            corrections,
            seam,
            decode,
            sink,
            on_processed,
            committed_segments,
            last_owned_end,
            options,
            failure: session_failure,
            ..
        } = self;
        let mut failure: Option<io::Error> = None;
        let mut process = |window: &AudioWindow| -> io::Result<()> {
            let started = Instant::now();
            let decoded = match decode(window) {
                Ok(decoded) => decoded,
                Err(error) => {
                    *session_failure = Some(error.clone());
                    return Err(io::Error::other(error));
                }
            };
            let (text, words) = if let Some(candidates) = decoded.candidates {
                let owned = seam.accept(window, candidates);
                let text = owned
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<String>()
                    .trim()
                    .to_owned();
                (text, owned)
            } else {
                (decoded.text.unwrap_or_default(), Vec::new())
            };
            let corrected = corrections.accept(&text);
            *last_owned_end = window.owned_end.max(0) as u64;
            if !corrected.is_empty() {
                let segment = CommittedSegment {
                    start_frame: window.owned_start.max(0) as u64,
                    end_frame: window.owned_end.max(0) as u64,
                    text: corrected,
                    words,
                };
                if let Err(error) = sink(segment) {
                    *session_failure = Some(error.to_string());
                    return Err(error);
                }
                *committed_segments += 1;
            }
            if let Some(observe) = on_processed.as_mut() {
                observe(
                    window.owned_end.max(0) as u64,
                    started.elapsed().as_millis() as u64,
                );
            }
            let _ = options;
            Ok(())
        };
        let result = segmenter.accept(samples, |window| {
            if let Err(error) = process(window) {
                failure = Some(error);
                Err(())
            } else {
                Ok(())
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        result.map_err(|_| io::Error::other("segmenter consume failed"))
    }

    /// Finish the stream: decode only the pending owned tail (once) and flush
    /// the bounded correction suffix. Idempotent after success; a failed sink
    /// or decode keeps the session unfinished so a caller can report it.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.finished || self.closed {
            return Ok(());
        }
        if let Some(error) = &self.failure {
            return Err(io::Error::other(error.clone()));
        }
        let Self {
            segmenter,
            corrections,
            seam,
            decode,
            sink,
            on_processed,
            committed_segments,
            last_owned_end,
            total_samples,
            options,
            finished,
            failure: session_failure,
            ..
        } = self;
        let mut failure: Option<io::Error> = None;
        let mut process = |window: &AudioWindow| -> io::Result<()> {
            let started = Instant::now();
            let decoded = match decode(window) {
                Ok(decoded) => decoded,
                Err(error) => {
                    *session_failure = Some(error.clone());
                    return Err(io::Error::other(error));
                }
            };
            let (text, words) = if let Some(candidates) = decoded.candidates {
                let owned = seam.accept(window, candidates);
                let text = owned
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<String>()
                    .trim()
                    .to_owned();
                (text, owned)
            } else {
                (decoded.text.unwrap_or_default(), Vec::new())
            };
            let corrected = corrections.accept(&text);
            *last_owned_end = window.owned_end.max(0) as u64;
            if !corrected.is_empty() {
                let segment = CommittedSegment {
                    start_frame: window.owned_start.max(0) as u64,
                    end_frame: window.owned_end.max(0) as u64,
                    text: corrected,
                    words,
                };
                if let Err(error) = sink(segment) {
                    *session_failure = Some(error.to_string());
                    return Err(error);
                }
                *committed_segments += 1;
            }
            if let Some(observe) = on_processed.as_mut() {
                observe(
                    window.owned_end.max(0) as u64,
                    started.elapsed().as_millis() as u64,
                );
            }
            let _ = options;
            Ok(())
        };
        let segment_result = segmenter.finish(|window| {
            if let Err(error) = process(window) {
                failure = Some(error);
                Err(())
            } else {
                Ok(())
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        segment_result.map_err(|_| io::Error::other("segmenter consume failed"))?;
        let tail = corrections.finish();
        if !tail.is_empty() {
            let end = (*total_samples).max(1);
            let start = (*last_owned_end).min(end.saturating_sub(1));
            if let Err(error) = sink(CommittedSegment {
                start_frame: start,
                end_frame: end,
                text: tail,
                words: Vec::new(),
            }) {
                *session_failure = Some(error.to_string());
                return Err(error);
            }
            *committed_segments += 1;
        }
        *finished = true;
        Ok(())
    }

    /// Close without flushing. A later accept is rejected and finish is a no-op.
    pub fn close(&mut self) {
        self.closed = true;
    }
}
