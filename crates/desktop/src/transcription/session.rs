//! Faithful Rust port of Mobile `TranscriptionSession.kt` (standard windowed
//! path): file and live sources share ownership, corrections and append-only
//! result delivery. At Stop only the pending tail window is decoded once.

use crate::settings::LiveJoinMode;
use crate::transcription::{
    backend::WindowDecode,
    corrections::StreamingCorrections,
    seam::{BoundaryCommit, BoundarySafeWindow, SeamReconciler},
    segmenter::{AudioSegmenter, AudioWindow, StreamingOptions, Word},
};
use std::{io, time::Instant};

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
type Skipped = Box<dyn FnMut(u64, u64) + Send>;

struct Output {
    mode: LiveJoinMode,
    rate: u32,
    seam: SeamReconciler,
    boundary: Option<BoundarySafeWindow>,
    corrections: StreamingCorrections,
    sink: Sink,
    on_processed: Option<Processed>,
    on_skipped: Option<Skipped>,
    committed_segments: u64,
    last_owned_end: u64,
    total_samples: u64,
    failure: Option<String>,
}

impl Output {
    fn emit_segment(
        &mut self,
        start_frame: u64,
        end_frame: u64,
        text: &str,
        words: Vec<Word>,
    ) -> io::Result<()> {
        let corrected = self.corrections.accept(text);
        if corrected.is_empty() {
            return Ok(());
        }
        let segment = CommittedSegment {
            start_frame,
            end_frame,
            text: corrected,
            words,
        };
        if let Err(error) = (self.sink)(segment) {
            self.failure = Some(error.to_string());
            return Err(error);
        }
        self.committed_segments += 1;
        Ok(())
    }

    fn emit_commit(&mut self, commit: BoundaryCommit) -> io::Result<()> {
        self.emit_segment(
            commit.start_frame,
            commit.end_frame,
            &commit.text,
            commit.words,
        )
    }

    fn flush_boundary(&mut self) -> io::Result<()> {
        if let Some(previous) = self.boundary.take() {
            let commit = previous.finish();
            self.emit_commit(commit)?;
        }
        Ok(())
    }

    fn fail_decode(&mut self, error: String) -> io::Error {
        if self.mode == LiveJoinMode::DesktopBoundarySafe {
            let _ = self.flush_boundary();
        }
        self.failure = Some(error.clone());
        io::Error::other(error)
    }

    fn process(
        &mut self,
        window: &AudioWindow,
        decoded: WindowDecode,
        started: Instant,
    ) -> io::Result<()> {
        match decoded.candidates {
            Some(candidates) if self.mode == LiveJoinMode::MobileTimestamp => {
                let owned = self.seam.accept(window, candidates);
                let text = owned
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<String>()
                    .trim()
                    .to_owned();
                self.emit_segment(
                    window.owned_start.max(0) as u64,
                    window.owned_end.max(0) as u64,
                    &text,
                    owned,
                )?;
            }
            Some(candidates) if self.mode == LiveJoinMode::DesktopBoundarySafe => {
                let current = BoundarySafeWindow::new(window, candidates);
                if let Some(previous) = self.boundary.take() {
                    let quiet = quiet_boundary(&previous, &current, window, self.rate);
                    match previous.join(current, i64::from(self.rate), quiet) {
                        Ok((commit, next)) => {
                            self.emit_commit(commit)?;
                            self.boundary = Some(next);
                        }
                        Err((commit, skip)) => {
                            self.emit_commit(commit)?;
                            self.boundary = None;
                            if let Some(observe) = &mut self.on_skipped {
                                observe(skip.start_frame, skip.end_frame);
                            }
                        }
                    }
                } else {
                    self.boundary = Some(current);
                }
            }
            None => {
                self.flush_boundary()?;
                self.emit_segment(
                    window.owned_start.max(0) as u64,
                    window.owned_end.max(0) as u64,
                    decoded.text.as_deref().unwrap_or_default(),
                    Vec::new(),
                )?;
            }
            Some(_) => unreachable!("all LiveJoinMode variants are handled above"),
        }
        self.last_owned_end = window.owned_end.max(0) as u64;
        if let Some(observe) = &mut self.on_processed {
            observe(window.owned_end.max(0) as u64, started.elapsed().as_millis() as u64);
        }
        Ok(())
    }
}

fn quiet_boundary(
    previous: &BoundarySafeWindow,
    current: &BoundarySafeWindow,
    window: &AudioWindow,
    rate: u32,
) -> bool {
    let seam = previous.owned_end();
    let quiet = i64::from(rate) * 250 / 1000;
    let audio_start = window.start_sample;
    let audio_end = audio_start + window.samples.len() as i64;
    if seam < audio_start + quiet || seam + quiet > audio_end {
        return false;
    }
    let start = (seam - quiet - audio_start).max(0) as usize;
    let end = (seam + quiet - audio_start).max(0) as usize;
    let pcm_quiet = window
        .samples
        .get(start..end)
        .is_some_and(|samples| samples.iter().all(|sample| sample.unsigned_abs() <= 256));
    pcm_quiet
        && previous.places_words_clear_of_seam(seam, quiet)
        && current.places_words_clear_of_seam(seam, quiet)
}

/// One bounded-window transcription session. It never replays accepted audio
/// and emits only owned, seam-reconciled, corrected text in append order.
pub struct TranscriptionSession {
    options: StreamingOptions,
    segmenter: AudioSegmenter,
    decode: Decode,
    output: Output,
    closed: bool,
    finished: bool,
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
        let rate = options.sample_rate;
        Ok(Self {
            options,
            segmenter,
            decode: Box::new(decode),
            output: Output {
                mode: LiveJoinMode::MobileTimestamp,
                rate,
                seam,
                boundary: None,
                corrections,
                sink: Box::new(sink),
                on_processed: None,
                on_skipped: None,
                committed_segments: 0,
                last_owned_end: 0,
                total_samples: 0,
                failure: None,
            },
            closed: false,
            finished: false,
        })
    }

    pub fn with_join_mode(mut self, mode: LiveJoinMode) -> Self {
        self.output.mode = mode;
        self
    }

    pub fn with_processed_observer(
        mut self,
        observe: impl FnMut(u64, u64) + Send + 'static,
    ) -> Self {
        self.output.on_processed = Some(Box::new(observe));
        self
    }

    pub fn with_skipped_observer(
        mut self,
        observe: impl FnMut(u64, u64) + Send + 'static,
    ) -> Self {
        self.output.on_skipped = Some(Box::new(observe));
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
        self.output.committed_segments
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
        if let Some(error) = &self.output.failure {
            return Err(io::Error::other(error.clone()));
        }
        if samples.is_empty() {
            return Ok(());
        }
        self.output.total_samples = self
            .output
            .total_samples
            .saturating_add(samples.len() as u64);
        let Self {
            segmenter,
            decode,
            output,
            ..
        } = self;
        let result = segmenter.accept(samples, |window| {
            let started = Instant::now();
            let decoded = match decode(window) {
                Ok(decoded) => decoded,
                Err(error) => return Err(output.fail_decode(error)),
            };
            output.process(window, decoded, started)
        });
        if output.failure.is_some() {
            result
        } else {
            result.map_err(|_| io::Error::other("segmenter consume failed"))
        }
    }

    /// Finish the stream: decode only the pending owned tail (once), join the
    /// pending boundary-safe window and flush the bounded correction suffix.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.finished || self.closed {
            return Ok(());
        }
        if let Some(error) = &self.output.failure {
            return Err(io::Error::other(error.clone()));
        }
        let Self {
            segmenter,
            decode,
            output,
            finished,
            ..
        } = self;
        let result = segmenter.finish(|window| {
            let started = Instant::now();
            let decoded = match decode(window) {
                Ok(decoded) => decoded,
                Err(error) => return Err(output.fail_decode(error)),
            };
            output.process(window, decoded, started)
        });
        if let Err(error) = result {
            if output.failure.is_some() {
                return Err(error);
            }
            return Err(io::Error::other("segmenter consume failed"));
        }
        if output.mode == LiveJoinMode::DesktopBoundarySafe {
            output.flush_boundary()?;
        }
        let tail = output.corrections.finish();
        if !tail.is_empty() {
            let end = output.total_samples.max(1);
            let start = output.last_owned_end.min(end.saturating_sub(1));
            if let Err(error) = (output.sink)(CommittedSegment {
                start_frame: start,
                end_frame: end,
                text: tail,
                words: Vec::new(),
            }) {
                output.failure = Some(error.to_string());
                return Err(error);
            }
            output.committed_segments += 1;
        }
        *finished = true;
        Ok(())
    }

    /// Close without flushing. A later accept is rejected and finish is a no-op.
    pub fn close(&mut self) {
        self.closed = true;
    }
}
