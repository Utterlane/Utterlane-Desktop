use super::{DEFAULT_QUIET_JOIN_MS, LiveMonitor, LivePhase, QUIET_PEAK, SHORT_QUIET_JOIN_MS};
use crate::recording::tracks::release::{Stamp, part_stamps};
use crate::transcription::{EngineSelection, ImportVersion, SpeechInputs};
use capture_store::{Record, Recovered, State, Summary, Tail};
use local_asr::TimedWord;
use serde::{Deserialize, Serialize};
use std::{io, path::Path};
use std::sync::atomic::Ordering;

/// Bound the amount of PCM copied into memory for the fast path (2 MiB).
pub(super) const MAX_TAIL_SAMPLES: u64 = 1_048_576;

pub(crate) struct VerifiedLive {
    pub(crate) text: String,
    pub(crate) tail: Vec<i16>,
}

impl VerifiedLive {
    /// Keep a timed prefix on its recognition route. A missing word clock or a word starting inside the verified pause cannot authorize this continuation.
    pub(crate) fn decode_timed_tail(
        &self,
        sample_rate: u32,
        decode: impl FnOnce(&[i16]) -> io::Result<Option<Vec<TimedWord>>>,
    ) -> io::Result<String> {
        let quiet = (u64::from(sample_rate) * u64::from(DEFAULT_QUIET_JOIN_MS)).div_ceil(1000);
        let words = decode(&self.tail)?.filter(|words| {
            words.first().is_some_and(|first| u64::from(first.start_frame) >= quiet)
        }).ok_or_else(|| io::Error::other("The saved suffix has no reliable timed continuation."))?;
        let text: String = words.iter().map(|word| word.text.as_str()).collect();
        if text.trim().is_empty() {
            return Err(io::Error::other("The saved suffix has no qualifying text."));
        }
        Ok(text)
    }
}

/// An explicit Stop can nominate the actual durable recognition route for reuse. Counters are only a cheap eligibility check; the worker must still verify the journal before publishing any text.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoppedLiveCoverage {
    take_id: String,
    selection: EngineSelection,
    version: ImportVersion,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parts: Vec<Stamp>,
    frames: u64,
    segments: u64,
    decoded_end: u64,
    #[serde(default)]
    checked_joins: bool,
    #[serde(default = "default_quiet_join_ms")]
    quiet_join_ms: u16,
    #[serde(default)]
    timestamp_owned: bool,
    #[serde(default)]
    independent_timed_boundary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timed_inputs: Option<SpeechInputs>,
}

fn default_quiet_join_ms() -> u16 {
    DEFAULT_QUIET_JOIN_MS
}

impl StoppedLiveCoverage {
    pub(crate) fn is_timed(&self) -> bool {
        self.timestamp_owned
    }

    pub(crate) fn is_timed_prefix(&self) -> bool {
        self.independent_timed_boundary
    }

    pub fn from_stop(
        root: &Path,
        id: &str,
        selection: &EngineSelection,
        monitor: &LiveMonitor,
        journal: Summary,
    ) -> Option<Self> {
        if monitor.0.selection.as_ref() != Some(selection) {
            return None;
        }
        let status = monitor.snapshot();
        let timestamp_owned = monitor.0.timestamp_owned.load(Ordering::Relaxed);
        let complete_timed = timestamp_owned
            && monitor.0.timestamp_eof.load(Ordering::Relaxed)
            && status.committed_frames == journal.frames
            && status.error.is_none();
        let independent_timed_boundary = timestamp_owned && !complete_timed;
        // A later failure can invalidate a pending hypothesis without invalidating a separately proven, already journal-committed cut.
        let end = if independent_timed_boundary {
            monitor.0.quiet_prefix.load(Ordering::Relaxed)
        } else {
            monitor.reusable_frames(&status)?
        };
        if end == 0 || end > status.committed_frames || (independent_timed_boundary && end >= journal.frames) {
            return None;
        }
        let possible = status.phase == LivePhase::Stopped
            && (status.error.is_none() || independent_timed_boundary)
            && status.pending_frames == 0
            && status.captured_frames == journal.frames
            && status.committed_segments == journal.segments
            && journal.state == State::Completed
            && journal.tail == Tail::Clean;
        if !possible {
            return None;
        }
        let timed_inputs = if timestamp_owned {
            let inputs = monitor.0.timed_inputs.lock().ok()?.clone()?;
            inputs.verify().ok()?;
            Some(inputs)
        } else {
            None
        };
        Some(Self {
            take_id: id.to_owned(),
            selection: selection.clone(),
            version: ImportVersion::capture(root, id).ok()?,
            parts: part_stamps(root, id).ok()?,
            frames: journal.frames,
            segments: journal.segments,
            decoded_end: end,
            // Both old formats must reject timed proof: the first requires checked_joins, and the short-pause reader accepts false only with 150 ms.
            checked_joins: false,
            quiet_join_ms: if timestamp_owned { DEFAULT_QUIET_JOIN_MS } else { SHORT_QUIET_JOIN_MS },
            timestamp_owned,
            independent_timed_boundary,
            timed_inputs,
        })
    }

    pub(crate) fn matches(&self, root: &Path, id: &str, selection: &EngineSelection) -> bool {
        self.take_id == id
            && &self.selection == selection
            && (!self.timestamp_owned || self.timed_inputs.as_ref().is_some_and(|inputs| inputs.verify().is_ok()))
            && ImportVersion::capture(root, id).is_ok_and(|version| version == self.version)
            && part_stamps(root, id).is_ok_and(|parts| parts == self.parts)
    }

    /// Validate the complete committed prefix and preserve every unprocessed sample in the bounded suffix. Only exact digital zero in every channel can skip decoding that suffix.
    pub(crate) fn verified_live(&self, take: &mut Recovered) -> io::Result<Option<VerifiedLive>> {
        let summary = take.summary();
        let valid_join_proof = if self.independent_timed_boundary {
            self.timestamp_owned && !self.checked_joins
                && self.quiet_join_ms == DEFAULT_QUIET_JOIN_MS && self.decoded_end < self.frames
        } else if self.timestamp_owned {
            !self.checked_joins && self.decoded_end == self.frames
        } else {
            matches!(
            (self.checked_joins, self.quiet_join_ms),
            (true, DEFAULT_QUIET_JOIN_MS) | (false, SHORT_QUIET_JOIN_MS)
            )
        };
        if !valid_join_proof
            || summary.state != State::Completed
            || summary.tail != Tail::Clean
            || summary.frames != self.frames
            || summary.segments != self.segments
            || self.segments == 0
            || self.decoded_end == 0
            || self.decoded_end > summary.frames
        {
            return Ok(None);
        }
        let frame_bytes = u64::from(summary.format.channels) * 2;
        let mut audio_end = 0;
        let mut text_end = 0;
        let mut raw = String::new();
        let mut covered = true;
        let mut silent = true;
        // A live window can reach its hard cap mid-word. Require a quiet boundary before trusting the two sides independently.
        let quiet_frames = (u64::from(summary.format.sample_rate) * u64::from(self.quiet_join_ms)).div_ceil(1000);
        let boundary_start = self.decoded_end.saturating_sub(quiet_frames);
        let boundary_end = if self.independent_timed_boundary {
            self.decoded_end.saturating_add(quiet_frames)
        } else {
            self.decoded_end
        };
        let mut quiet_boundary = self.decoded_end >= quiet_frames && boundary_end <= self.frames;
        let tail_samples = (self.frames - self.decoded_end).saturating_mul(u64::from(summary.format.channels));
        let mut tail = Vec::new();
        take.visit(|record| {
            match record {
                Record::Pcm(bytes) => {
                    let start = audio_end;
                    audio_end += bytes.len() as u64 / frame_bytes;
                    if quiet_boundary && start < boundary_end && audio_end > boundary_start {
                        let first = (boundary_start.saturating_sub(start) * frame_bytes) as usize;
                        let last = ((audio_end.min(boundary_end) - start) * frame_bytes) as usize;
                        quiet_boundary = bytes[first..last].chunks_exact(2)
                            .all(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() <= QUIET_PEAK);
                    }
                    if covered && audio_end > self.decoded_end {
                        let suffix =
                            (self.decoded_end.saturating_sub(start) * frame_bytes) as usize;
                        let samples = &bytes[suffix..];
                        silent &= samples.iter().all(|&byte| byte == 0);
                        if tail_samples <= MAX_TAIL_SAMPLES {
                            tail.extend(samples.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])));
                        }
                    }
                }
                Record::Segment {
                    start_frame,
                    end_frame,
                    text,
                } if covered && start_frame < self.decoded_end => {
                    let text = text.trim();
                    covered = start_frame == text_end && end_frame > start_frame && end_frame <= self.decoded_end
                        && (!text.is_empty() || self.timestamp_owned);
                    if covered {
                        if !text.is_empty() {
                            if !raw.is_empty() {
                                raw.push(' ');
                            }
                            raw.push_str(text);
                        }
                        text_end = end_frame;
                    }
                }
                Record::Segment { .. } if text_end != self.decoded_end => covered = false,
                Record::Segment { .. } => {}
            }
            Ok(())
        })?;
        if silent {
            tail.clear();
        }
        let safe_tail = if self.independent_timed_boundary {
            quiet_boundary && (silent || tail.len() as u64 == tail_samples)
        } else {
            silent || (quiet_boundary && tail.len() as u64 == tail_samples)
        };
        Ok((covered && !raw.is_empty() && text_end == self.decoded_end && audio_end == self.frames && safe_tail)
            .then_some(VerifiedLive { text: raw, tail }))
    }
}

#[cfg(test)]
#[path = "final_decode_tests.rs"]
mod tests;
