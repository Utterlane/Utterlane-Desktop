use super::{LiveMonitor, LivePhase};
use crate::recording::tracks::release::{Stamp, part_stamps};
use crate::transcription::{EngineSelection, ImportVersion};
use capture_store::{Record, Recovered, State, Summary, Tail};
use serde::{Deserialize, Serialize};
use std::{io, path::Path, sync::atomic::Ordering};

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
}

impl StoppedLiveCoverage {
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
        let end = status.latest.as_ref()?.end_frame;
        let possible = status.phase == LivePhase::Stopped
            && status.error.is_none()
            && status.pending_frames == 0
            && status.captured_frames == journal.frames
            && status.committed_segments == journal.segments
            && status.committed_frames == end
            && monitor.0.last_nonzero_end.load(Ordering::Relaxed) <= end
            && end > 0
            && journal.frames.checked_sub(end) == Some(status.skipped_frames)
            && journal.state == State::Completed
            && journal.tail == Tail::Clean;
        if !possible {
            return None;
        }
        Some(Self {
            take_id: id.to_owned(),
            selection: selection.clone(),
            version: ImportVersion::capture(root, id).ok()?,
            parts: part_stamps(root, id).ok()?,
            frames: journal.frames,
            segments: journal.segments,
            decoded_end: end,
        })
    }

    pub(crate) fn matches(&self, root: &Path, id: &str, selection: &EngineSelection) -> bool {
        self.take_id == id
            && &self.selection == selection
            && ImportVersion::capture(root, id).is_ok_and(|version| version == self.version)
            && part_stamps(root, id).is_ok_and(|parts| parts == self.parts)
    }

    /// Read only the locked, sealed journal. A stop commonly leaves a partial window: only exact digital zero in *every channel* proves that such a suffix contains no words. A single nonzero sample requires full decoding, however quiet it is.
    pub(crate) fn verified_text(&self, take: &mut Recovered) -> io::Result<Option<String>> {
        let summary = take.summary();
        if summary.state != State::Completed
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
        take.visit(|record| {
            match record {
                Record::Pcm(bytes) => {
                    let start = audio_end;
                    audio_end += bytes.len() as u64 / frame_bytes;
                    if covered && audio_end > self.decoded_end {
                        let suffix =
                            (self.decoded_end.saturating_sub(start) * frame_bytes) as usize;
                        covered = bytes[suffix..].iter().all(|&byte| byte == 0);
                    }
                }
                Record::Segment {
                    start_frame,
                    end_frame,
                    text,
                } if covered => {
                    let text = text.trim();
                    covered =
                        start_frame == text_end && end_frame > start_frame && !text.is_empty();
                    if covered {
                        if !raw.is_empty() {
                            raw.push(' ');
                        }
                        raw.push_str(text);
                        text_end = end_frame;
                    }
                }
                Record::Segment { .. } => {}
            }
            Ok(())
        })?;
        Ok((covered && text_end == self.decoded_end && audio_end == self.frames).then_some(raw))
    }
}

#[cfg(test)]
#[path = "final_decode_tests.rs"]
mod tests;
