use super::{DEFAULT_QUIET_JOIN_MS, LiveMonitor, LivePhase, MAX_SAFE_SEAMS, QUIET_PEAK, SHORT_QUIET_JOIN_MS};
use super::owned_seam::WindowText;
use super::owned_windows::OwnedWindows;
use crate::live_speakers::MAX_INFERRED_WORD_MS;
use crate::recording::tracks::release::{Stamp, journal_path, part_stamps};
use crate::finalization::{ProofDiagnostics, ProofRejection};
use crate::transcription::{EngineSelection, ImportVersion, SpeechInputs};
use capture_store::{Record, Recovered, State, Summary, Tail};
use local_asr::{Cancellation, TimedWord};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::{io, ops::Range, path::Path};
use std::sync::atomic::Ordering;
use utterlane_audio_input::InputFormat;

/// Internal seam around the recovered journal so repair streaming can use the
/// capture store's ranged PCM visitor and tests can count delivered ranges.
pub(crate) trait RepairPcmJournal {
    fn visit_pcm_ranges(
        &mut self,
        ranges: &[Range<u64>],
        visit: impl FnMut(u64, &[u8]) -> io::Result<()>,
    ) -> io::Result<()>;
}

impl RepairPcmJournal for Recovered {
    fn visit_pcm_ranges(
        &mut self,
        ranges: &[Range<u64>],
        visit: impl FnMut(u64, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        Recovered::visit_pcm_ranges(self, ranges, visit)
    }
}

/// Bound the amount of PCM copied into memory for the fast path (2 MiB).
pub(super) const MAX_TAIL_SAMPLES: u64 = 1_048_576;
/// Direct repair request copy bound (4 MiB of i16 samples). Larger gaps stream
/// from the sealed journal in bounded owned windows; there is no duration/8 MiB rejection cap.
const MAX_DIRECT_REPAIR_SAMPLES: u64 = 2 * MAX_TAIL_SAMPLES;
/// The resident owned timed request accepts at most 12 s of source audio after 16 kHz normalization.
const TIMED_OWNED_FRAME_LIMIT: u64 = 192_000;
/// Receipt-reconciled gaps decode with enough context to keep stable interior
/// anchors well away from the local input edges where CTC/attention edge words
/// can drift. The guard is excluded from receipt agreement.
const RECEIPT_REPAIR_CONTEXT_SECONDS: u64 = 2;
const RECEIPT_REPAIR_EDGE_GUARD_MS: u64 = 500;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoundaryWord {
    pub start_frame: u64,
    pub end_frame: Option<u64>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum WindowCommitValidation {
    SharedWordJoin,
    BoundaryFallback,
    ConflictRecovery,
    FinalTail,
    TimestampOwned,
}

/// A sealed forward per-window commit contract recorded at commit time and
/// bound to the journal segment range, route/model proof and local join verdict.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowCommitReceipt {
    pub start_frame: u64,
    pub end_frame: u64,
    pub validation: WindowCommitValidation,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub first_words: Vec<BoundaryWord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_words: Vec<BoundaryWord>,
    /// Binds this receipt's metadata and boundary words to the exact committed
    /// journal segment text. Legacy receipts without the digest fail closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<[u8; 32]>,
}

fn validation_tag(validation: WindowCommitValidation) -> u8 {
    match validation {
        WindowCommitValidation::SharedWordJoin => 1,
        WindowCommitValidation::BoundaryFallback => 2,
        WindowCommitValidation::ConflictRecovery => 3,
        WindowCommitValidation::FinalTail => 4,
        WindowCommitValidation::TimestampOwned => 5,
    }
}

fn hash_boundary_word(hash: &mut Sha256, word: &BoundaryWord) {
    hash.update(word.start_frame.to_le_bytes());
    match word.end_frame {
        Some(end) => {
            hash.update([1]);
            hash.update(end.to_le_bytes());
        }
        None => hash.update([0]),
    }
    hash.update((word.text.len() as u64).to_le_bytes());
    hash.update(word.text.as_bytes());
}

impl WindowCommitReceipt {
    /// Hash every persisted receipt field except the digest itself together
    /// with the exact segment text stored in the journal. This prevents a
    /// receipt from being paired with different committed words or boundary
    /// metadata, while keeping the digest independent of file timestamps.
    pub(crate) fn computed_content_sha256(&self, segment_text: &str) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"utterlane-window-receipt-v1\0");
        hash.update(self.start_frame.to_le_bytes());
        hash.update(self.end_frame.to_le_bytes());
        hash.update([validation_tag(self.validation)]);
        hash.update((self.first_words.len() as u64).to_le_bytes());
        for word in &self.first_words {
            hash_boundary_word(&mut hash, word);
        }
        hash.update((self.last_words.len() as u64).to_le_bytes());
        for word in &self.last_words {
            hash_boundary_word(&mut hash, word);
        }
        hash.update((segment_text.len() as u64).to_le_bytes());
        hash.update(segment_text.as_bytes());
        hash.finalize().into()
    }

    pub(crate) fn seal_with_segment_text(mut self, segment_text: &str) -> Self {
        self.content_sha256 = Some(self.computed_content_sha256(segment_text));
        self
    }
}

fn journal_content_sha256(root: &Path, id: &str) -> io::Result<[u8; 32]> {
    let mut file = std::fs::File::open(journal_path(root, id))?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hash.finalize().into())
}

#[derive(Clone, Debug)]
pub(crate) struct RepairGap {
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) leading_guard: bool,
    pub(crate) trailing_guard: bool,
    pub(crate) receipt_reconciled: bool,
    pub(crate) left_receipt: Vec<BoundaryWord>,
    pub(crate) right_receipt: Vec<BoundaryWord>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RepairPlan {
    pub(crate) frames: u64,
    pub(crate) gaps: Vec<RepairGap>,
    /// Preserved text before the first gap, between consecutive gaps, and after the last gap.
    pub(crate) preserved_text: Vec<String>,
    pub(crate) total_gap_frames: u64,
    pub(crate) total_gap_samples: u64,
    pub(crate) windowed_repair: bool,
    /// When true, local gap decoding assigns words by start timestamp and does
    /// not compare hypotheses at the preserved-receipt boundaries.
    pub(crate) timestamp_join: bool,
}

pub(crate) struct VerifiedLive {
    pub(crate) text: String,
    /// Direct in-memory tail for legacy timed-prefix proofs and manual tests.
    /// Seam-repair plans stream gap PCM from the recovered journal and leave this empty.
    pub(crate) tail: Vec<i16>,
    pub(crate) suffix_text: String,
    pub(crate) tail_frames: u64,
    pub(crate) suffix_frames: u64,
    pub(crate) channels: u16,
    pub(crate) leading_guard: bool,
    pub(crate) trailing_guard: bool,
    pub(crate) windowed_repair: bool,
    plan: Option<RepairPlan>,
}

/// One bounded timed decode request over the live repair tail. `owned_start..owned_end` is the
/// source-owned part used to project monotone finalization progress even when the live window
/// includes overlap context.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub(crate) struct RepairWindow {
    pub(crate) first_frame: u64,
    pub(crate) owned_start: u64,
    pub(crate) owned_end: u64,
    pub(crate) input_frames: u64,
}

impl VerifiedLive {
    pub(crate) fn has_repair_work(&self) -> bool {
        !self.tail.is_empty()
            || self
                .plan
                .as_ref()
                .is_some_and(|plan| !plan.gaps.is_empty())
    }

    pub(crate) fn uses_streaming_plan(&self) -> bool {
        self.plan.is_some()
    }

    /// Keep a timed prefix on its recognition route. A missing word clock or a word starting inside the verified pause cannot authorize this continuation.
    #[cfg(test)]
    pub(crate) fn decode_timed_tail(
        &self,
        sample_rate: u32,
        mut decode: impl FnMut(&[i16]) -> io::Result<Option<Vec<TimedWord>>>,
    ) -> io::Result<String> {
        self.decode_repair(sample_rate, |pcm, _| decode(pcm), |_| {})
    }

    /// Decode only the unreused region. A direct request fits the resident owned limit; a longer
    /// continuous gap is split into the same bounded overlapping windows and shared-word joins as
    /// live recognition, with any unresolved disagreement rejecting the optimization. Verified
    /// cumulative final text is published through `on_verified` only after each accepted piece.
    pub(crate) fn decode_repair(
        &self,
        sample_rate: u32,
        mut decode: impl FnMut(&[i16], RepairWindow) -> io::Result<Option<Vec<TimedWord>>>,
        mut on_verified: impl FnMut(&str),
    ) -> io::Result<String> {
        if self.plan.is_some() {
            return Err(io::Error::other(
                "The verified repair plan must stream its gap PCM from the sealed journal.",
            ));
        }
        if sample_rate == 0 || self.channels == 0 || self.tail_frames == 0 {
            return Err(io::Error::other("The saved suffix has no reliable timed continuation."));
        }
        let prefix = self.text.trim();
        let suffix = self.suffix_text.trim();
        if !self.windowed_repair {
            let window = RepairWindow {
                first_frame: 0,
                owned_start: 0,
                owned_end: self.tail_frames,
                input_frames: self.tail_frames,
            };
            let words = decode(&self.tail, window)?
                .ok_or_else(|| io::Error::other("The saved suffix has no reliable timed continuation."))?;
            validate_words(
                &words,
                0,
                self.tail_frames,
                self.tail_frames,
                sample_rate,
                self.leading_guard,
                self.trailing_guard,
            )?;
            let decoded: String = words.iter().map(|word| word.text.as_str()).collect();
            let decoded = decoded.trim();
            if decoded.is_empty() {
                return Err(io::Error::other("The saved suffix has no qualifying text."));
            }
            let tail = join_with_suffix(decoded, suffix);
            let final_text = join_prefix_tail(prefix, &tail);
            if !final_text.is_empty() {
                on_verified(&final_text);
            }
            return Ok(tail);
        }
        let channels = usize::from(self.channels);
        let expected_samples = self.tail_frames
            .checked_mul(u64::from(self.channels))
            .and_then(|value| usize::try_from(value).ok());
        if expected_samples != Some(self.tail.len()) {
            return Err(io::Error::other("The saved suffix PCM does not match its frame clock."));
        }
        let format = InputFormat {
            sample_rate,
            channels: self.channels,
        };
        let mut windows = OwnedWindows::new(format)
            .ok_or_else(|| io::Error::other("The saved suffix cannot be bounded into timed windows."))?;
        let mut previous: Option<WindowText> = None;
        let mut decoded = String::new();
        {
            let mut emit = |first: u64, owned: Range<u64>, pcm: &[i16]| -> io::Result<()> {
                let input_frames = (pcm.len() / channels) as u64;
                let info = RepairWindow {
                    first_frame: first,
                    owned_start: owned.start,
                    owned_end: owned.end,
                    input_frames,
                };
                let Some(words) = decode(pcm, info)? else {
                    return Err(io::Error::other("The local seam repair has no reliable timed continuation."));
                };
                validate_words(
                    &words,
                    first,
                    input_frames,
                    self.tail_frames,
                    sample_rate,
                    self.leading_guard,
                    self.trailing_guard,
                )?;
                let mut next = WindowText::new(first, owned, words);
                if let Some(prior) = previous.take() {
                    let segment = prior.join(&mut next, sample_rate, None)
                        .map_err(|_| io::Error::other("The local seam repair join disagrees."))?;
                    let text = segment.text.trim();
                    if !text.is_empty() {
                        if !decoded.is_empty() {
                            decoded.push(' ');
                        }
                        decoded.push_str(text);
                        let cumulative = join_prefix_tail(prefix, &decoded);
                        if !cumulative.is_empty() {
                            on_verified(&cumulative);
                        }
                    }
                }
                previous = Some(next);
                Ok(())
            };
            let block = 320usize.saturating_mul(channels).max(channels);
            for chunk in self.tail.chunks(block) {
                windows.accept(chunk, &mut emit)?;
            }
            windows.finish(&mut emit)?;
        }
        if let Some(last) = previous.take() {
            let segment = last.finish(sample_rate, None);
            let text = segment.text.trim();
            if !text.is_empty() {
                if !decoded.is_empty() {
                    decoded.push(' ');
                }
                decoded.push_str(text);
            }
        }
        let decoded = decoded.trim();
        if decoded.is_empty() {
            return Err(io::Error::other("The saved suffix has no qualifying text."));
        }
        let tail = join_with_suffix(decoded, suffix);
        let final_text = join_prefix_tail(prefix, &tail);
        if !final_text.is_empty() {
            on_verified(&final_text);
        }
        Ok(tail)
    }

    /// Stream every uncommitted gap from the sealed journal in one ordered
    /// range-visitor pass and bounded windows, preserving verified text between
    /// gaps and publishing only validated cumulative text. Memory is bounded by
    /// one owned window or the small direct request buffer, independent of
    /// recording length or gap count.
    pub(crate) fn decode_repair_streaming(
        &self,
        journal: &mut impl RepairPcmJournal,
        sample_rate: u32,
        cancellation: &Cancellation,
        mut decode: impl FnMut(&[i16], RepairWindow) -> io::Result<Option<Vec<TimedWord>>>,
        mut on_verified: impl FnMut(&str),
    ) -> io::Result<String> {
        let Some(plan) = &self.plan else {
            return Err(io::Error::other(
                "The verified repair has no journal streaming plan.",
            ));
        };
        if sample_rate == 0 || self.channels == 0 {
            return Err(io::Error::other(
                "The saved suffix has no reliable timed continuation.",
            ));
        }
        if plan.gaps.iter().any(|gap| gap.start >= gap.end)
            || plan.gaps.windows(2).any(|pair| pair[0].end > pair[1].start)
        {
            return Err(io::Error::other("The repair gap clock is invalid."));
        }
        if plan.preserved_text.len() != plan.gaps.len() + 1 {
            return Err(io::Error::other("The repair text plan is inconsistent."));
        }
        if plan.gaps.is_empty() {
            let full = streaming_cumulative(plan, &[], None);
            if full.trim().is_empty() {
                return Err(io::Error::other("The saved suffix has no qualifying text."));
            }
            return Ok(streaming_tail(plan, &[]));
        }
        let mut spans: Vec<(u64, u64)> = plan
            .gaps
            .iter()
            .map(|gap| {
                if gap.receipt_reconciled {
                    let context = u64::from(sample_rate)
                        .saturating_mul(RECEIPT_REPAIR_CONTEXT_SECONDS);
                    let left_ctx = if gap.leading_guard {
                        context.min(gap.start)
                    } else {
                        0
                    };
                    let right_ctx = if gap.trailing_guard {
                        context.min(plan.frames.saturating_sub(gap.end))
                    } else {
                        0
                    };
                    (gap.start - left_ctx, gap.end + right_ctx)
                } else {
                    (gap.start, gap.end)
                }
            })
            .collect();
        for index in 1..spans.len() {
            if spans[index].0 < spans[index - 1].1 {
                let left_gap_end = plan.gaps[index - 1].end;
                let right_gap_start = plan.gaps[index].start;
                let boundary = left_gap_end + (right_gap_start - left_gap_end) / 2;
                spans[index - 1].1 = spans[index - 1].1.min(boundary).max(left_gap_end);
                spans[index].0 = spans[index].0.max(boundary).min(right_gap_start);
                if spans[index].0 > spans[index].1 {
                    return Err(io::Error::other("The repair gap context is invalid."));
                }
            }
        }
        let mut metas = Vec::<GapMeta>::with_capacity(plan.gaps.len());
        let mut pass_offset = 0u64;
        for (index, gap) in plan.gaps.iter().enumerate() {
            let (range_start, range_end) = spans[index];
            if range_start >= range_end
                || range_end > plan.frames
                || range_start > gap.start
                || range_end < gap.end
            {
                return Err(io::Error::other("The repair gap context is invalid."));
            }
            let meta = GapMeta::from_gap(
                gap,
                range_start,
                range_end,
                pass_offset,
                sample_rate,
                self.channels,
                plan.timestamp_join,
            )?;
            pass_offset = pass_offset
                .checked_add(meta.gap_frames)
                .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?;
            metas.push(meta);
        }
        if pass_offset != plan.total_gap_frames {
            return Err(io::Error::other(
                "The repair plan's decoded frame total does not match its gaps.",
            ));
        }
        let ranges: Vec<Range<u64>> = metas
            .iter()
            .map(|meta| meta.range_start..meta.range_end)
            .collect();
        let mut decoded_gaps = Vec::<String>::with_capacity(plan.gaps.len());
        let mut active: Option<ActiveGap> = None;
        let mut next_gap = 0usize;
        journal.visit_pcm_ranges(&ranges, |slice_start, bytes| {
            cancellation.check()?;
            if active.is_none() {
                let Some(meta) = metas.get(next_gap).cloned() else {
                    return Err(io::Error::other("The journal delivered an unexpected repair span."));
                };
                if slice_start < meta.range_start || slice_start >= meta.range_end {
                    return Err(io::Error::other("The journal delivered a repair span out of order."));
                }
                active = Some(ActiveGap::new(meta)?);
            }
            let complete = {
                let gap = active.as_mut().expect("active repair gap");
                if slice_start < gap.meta.range_start || slice_start >= gap.meta.range_end {
                    return Err(io::Error::other("The journal delivered a repair span out of order."));
                }
                {
                    let mut on_partial = |partial: &str| {
                        let cumulative = streaming_cumulative(plan, &decoded_gaps, Some(partial));
                        if !cumulative.is_empty() {
                            on_verified(&cumulative);
                        }
                    };
                    gap.feed(slice_start, bytes, cancellation, &mut decode, &mut on_partial)?;
                }
                gap.consumed == gap.meta.range_frames
            };
            if complete {
                let finished = active.take().expect("completed repair gap");
                let mut on_partial = |partial: &str| {
                    let cumulative = streaming_cumulative(plan, &decoded_gaps, Some(partial));
                    if !cumulative.is_empty() {
                        on_verified(&cumulative);
                    }
                };
                let gap_text = finished.finish(cancellation, &mut decode, &mut on_partial)?;
                cancellation.check()?;
                decoded_gaps.push(gap_text);
                next_gap += 1;
                let cumulative = streaming_cumulative(plan, &decoded_gaps, None);
                if !cumulative.is_empty() {
                    on_verified(&cumulative);
                }
            }
            Ok(())
        })?;
        if active.is_some() || next_gap != metas.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "saved PCM does not cover the planned repair gap",
            ));
        }
        if decoded_gaps.len() != plan.gaps.len() {
            return Err(io::Error::other(
                "The repair plan's decoded gap count does not match its gaps.",
            ));
        }
        let full = streaming_cumulative(plan, &decoded_gaps, None);
        if full.trim().is_empty() {
            return Err(io::Error::other("The saved suffix has no qualifying text."));
        }
        Ok(streaming_tail(plan, &decoded_gaps))
    }
}

fn streaming_cumulative(
    plan: &RepairPlan,
    decoded: &[String],
    partial: Option<&str>,
) -> String {
    let mut out = String::new();
    if let Some(prefix) = plan.preserved_text.first() {
        push_segment_text(&mut out, prefix);
    }
    for (index, gap_text) in decoded.iter().enumerate() {
        push_segment_text(&mut out, gap_text);
        if let Some(preserved) = plan.preserved_text.get(index + 1) {
            push_segment_text(&mut out, preserved);
        }
    }
    if let Some(partial) = partial {
        push_segment_text(&mut out, partial);
    }
    out
}

fn streaming_tail(plan: &RepairPlan, decoded: &[String]) -> String {
    let mut out = String::new();
    for (index, gap_text) in decoded.iter().enumerate() {
        push_segment_text(&mut out, gap_text);
        if let Some(preserved) = plan.preserved_text.get(index + 1) {
            push_segment_text(&mut out, preserved);
        }
    }
    out
}

#[derive(Clone)]
struct GapMeta {
    gap: RepairGap,
    range_start: u64,
    range_end: u64,
    range_frames: u64,
    gap_frames: u64,
    left_ctx: u64,
    pass_offset: u64,
    sample_rate: u32,
    channels: u16,
    timestamp_join: bool,
}

impl GapMeta {
    #[allow(clippy::too_many_arguments)]
    fn from_gap(
        gap: &RepairGap,
        range_start: u64,
        range_end: u64,
        pass_offset: u64,
        sample_rate: u32,
        channels: u16,
        timestamp_join: bool,
    ) -> io::Result<Self> {
        let gap_frames = gap
            .end
            .checked_sub(gap.start)
            .filter(|&frames| frames > 0)
            .ok_or_else(|| io::Error::other("The repair gap clock is invalid."))?;
        let range_frames = range_end
            .checked_sub(range_start)
            .filter(|&frames| frames > 0)
            .ok_or_else(|| io::Error::other("The repair gap context is invalid."))?;
        if gap.start < range_start || gap.end > range_end {
            return Err(io::Error::other("The repair gap context is invalid."));
        }
        Ok(Self {
            gap: gap.clone(),
            range_start,
            range_end,
            range_frames,
            gap_frames,
            left_ctx: gap.start - range_start,
            pass_offset,
            sample_rate,
            channels,
            timestamp_join: timestamp_join && gap.receipt_reconciled,
        })
    }
}

struct ActiveGap {
    meta: GapMeta,
    consumed: u64,
    state: ActiveGapState,
}

enum ActiveGapState {
    Direct { pcm: Vec<i16> },
    Windowed(WindowedGap),
}

impl ActiveGap {
    fn new(meta: GapMeta) -> io::Result<Self> {
        if gap_needs_windows(meta.range_frames, meta.channels, meta.sample_rate.into()) {
            let windows = OwnedWindows::new(InputFormat {
                sample_rate: meta.sample_rate,
                channels: meta.channels,
            })
            .ok_or_else(|| io::Error::other("The saved suffix cannot be bounded into timed windows."))?;
            let chunk = Vec::with_capacity(960 * usize::from(meta.channels));
            return Ok(Self {
                meta,
                consumed: 0,
                state: ActiveGapState::Windowed(WindowedGap {
                    windows,
                    previous: None,
                    decoded: String::new(),
                    all_words: Vec::new(),
                    chunk,
                }),
            });
        }
        let samples = meta
            .range_frames
            .checked_mul(u64::from(meta.channels))
            .and_then(|samples| usize::try_from(samples).ok())
            .ok_or_else(|| io::Error::other("The repair copy bound is invalid."))?;
        Ok(Self {
            meta,
            consumed: 0,
            state: ActiveGapState::Direct {
                pcm: Vec::with_capacity(samples),
            },
        })
    }

    fn feed(
        &mut self,
        start_frame: u64,
        bytes: &[u8],
        cancellation: &Cancellation,
        decode: &mut impl FnMut(&[i16], RepairWindow) -> io::Result<Option<Vec<TimedWord>>>,
        on_partial: &mut impl FnMut(&str),
    ) -> io::Result<()> {
        cancellation.check()?;
        let channels = usize::from(self.meta.channels);
        let frame_bytes = channels * 2;
        if bytes.is_empty() || !bytes.len().is_multiple_of(frame_bytes) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "saved PCM is not frame aligned",
            ));
        }
        let frames = (bytes.len() / frame_bytes) as u64;
        let expected = self
            .meta
            .range_start
            .checked_add(self.consumed)
            .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?;
        if start_frame != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "saved PCM does not cover the planned repair gap in order",
            ));
        }
        let next = self
            .consumed
            .checked_add(frames)
            .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?;
        if next > self.meta.range_frames {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "saved PCM exceeds the planned repair range",
            ));
        }
        match &mut self.state {
            ActiveGapState::Direct { pcm } => {
                pcm.extend(
                    bytes
                        .chunks_exact(2)
                        .map(|pair| i16::from_le_bytes([pair[0], pair[1]])),
                );
            }
            ActiveGapState::Windowed(windowed) => {
                windowed.accept_bytes(bytes, &self.meta, cancellation, decode, on_partial)?;
            }
        }
        self.consumed = next;
        Ok(())
    }

    fn finish(
        self,
        cancellation: &Cancellation,
        decode: &mut impl FnMut(&[i16], RepairWindow) -> io::Result<Option<Vec<TimedWord>>>,
        on_partial: &mut impl FnMut(&str),
    ) -> io::Result<String> {
        let Self { meta, consumed, state } = self;
        if consumed != meta.range_frames {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "saved PCM does not cover the planned repair gap",
            ));
        }
        match state {
            ActiveGapState::Direct { pcm } => {
                finish_direct_gap(pcm, &meta, cancellation, decode)
            }
            ActiveGapState::Windowed(windowed) => {
                windowed.finish(&meta, cancellation, decode, on_partial)
            }
        }
    }
}

struct WindowedGap {
    windows: OwnedWindows,
    previous: Option<WindowText>,
    decoded: String,
    all_words: Vec<BoundaryWord>,
    chunk: Vec<i16>,
}

impl WindowedGap {
    fn accept_bytes(
        &mut self,
        bytes: &[u8],
        meta: &GapMeta,
        cancellation: &Cancellation,
        decode: &mut impl FnMut(&[i16], RepairWindow) -> io::Result<Option<Vec<TimedWord>>>,
        on_partial: &mut impl FnMut(&str),
    ) -> io::Result<()> {
        let frame_bytes = usize::from(meta.channels) * 2;
        let Self {
            windows,
            previous,
            decoded,
            all_words,
            chunk,
        } = self;
        for block in bytes.chunks(960 * frame_bytes) {
            cancellation.check()?;
            chunk.clear();
            chunk.extend(
                block
                    .chunks_exact(2)
                    .map(|pair| i16::from_le_bytes([pair[0], pair[1]])),
            );
            let mut emit = |first: u64, owned: Range<u64>, pcm: &[i16]| {
                emit_window(
                    meta,
                    previous,
                    decoded,
                    all_words,
                    first,
                    owned,
                    pcm,
                    cancellation,
                    decode,
                    on_partial,
                )
            };
            windows.accept(&chunk[..], &mut emit)?;
        }
        Ok(())
    }

    fn finish(
        self,
        meta: &GapMeta,
        cancellation: &Cancellation,
        decode: &mut impl FnMut(&[i16], RepairWindow) -> io::Result<Option<Vec<TimedWord>>>,
        on_partial: &mut impl FnMut(&str),
    ) -> io::Result<String> {
        let Self {
            mut windows,
            mut previous,
            mut decoded,
            mut all_words,
            chunk: _,
        } = self;
        {
            let mut emit = |first: u64, owned: Range<u64>, pcm: &[i16]| {
                emit_window(
                    meta,
                    &mut previous,
                    &mut decoded,
                    &mut all_words,
                    first,
                    owned,
                    pcm,
                    cancellation,
                    decode,
                    on_partial,
                )
            };
            windows.finish(&mut emit)?;
        }
        cancellation.check()?;
        if meta.gap.receipt_reconciled {
            if let Some(last) = previous.take() {
                let committed = if meta.timestamp_join {
                    last.timestamp_owned_collect(meta.sample_rate)
                } else {
                    last.finish_collect(meta.sample_rate).1
                };
                all_words.extend(committed.into_iter().map(|word| BoundaryWord {
                    start_frame: meta.range_start + word.start_frame,
                    end_frame: word.end_frame.map(|end| meta.range_start + end),
                    text: word.text,
                }));
            }
            if meta.timestamp_join {
                Ok(timestamp_owned_text(all_words, &meta.gap))
            } else {
                reconcile_gap_words(
                    all_words,
                    &meta.gap,
                    meta.range_start,
                    meta.range_end,
                    meta.sample_rate,
                )
            }
        } else {
            if let Some(last) = previous.take() {
                let segment = last.finish(meta.sample_rate, None);
                let text = segment.text.trim();
                if !text.is_empty() {
                    if !decoded.is_empty() {
                        decoded.push(' ');
                    }
                    decoded.push_str(text);
                    on_partial(&decoded);
                }
            }
            Ok(decoded)
        }
    }
}

fn finish_direct_gap(
    pcm: Vec<i16>,
    meta: &GapMeta,
    cancellation: &Cancellation,
    decode: &mut impl FnMut(&[i16], RepairWindow) -> io::Result<Option<Vec<TimedWord>>>,
) -> io::Result<String> {
    let expected_samples = meta
        .range_frames
        .checked_mul(u64::from(meta.channels))
        .and_then(|samples| usize::try_from(samples).ok());
    if expected_samples != Some(pcm.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "saved PCM does not cover the planned repair gap",
        ));
    }
    cancellation.check()?;
    let owned_end = meta
        .pass_offset
        .checked_add(meta.gap_frames)
        .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?;
    let window = RepairWindow {
        first_frame: 0,
        owned_start: meta.pass_offset,
        owned_end,
        input_frames: meta.range_frames,
    };
    let Some(words) = decode(&pcm, window)? else {
        return Err(io::Error::other(
            "The local seam repair has no reliable timed continuation.",
        ));
    };
    cancellation.check()?;
    if meta.gap.receipt_reconciled {
        validate_words(
            &words,
            0,
            meta.range_frames,
            meta.range_frames,
            meta.sample_rate,
            false,
            false,
        )?;
        let words: Vec<BoundaryWord> = words
            .into_iter()
            .map(|word| BoundaryWord {
                start_frame: meta.range_start + u64::from(word.start_frame),
                end_frame: word.end_frame.map(|end| meta.range_start + u64::from(end)),
                text: word.text.trim().to_owned(),
            })
            .collect();
        if meta.timestamp_join {
            Ok(timestamp_owned_text(words, &meta.gap))
        } else {
            reconcile_gap_words(
                words,
                &meta.gap,
                meta.range_start,
                meta.range_end,
                meta.sample_rate,
            )
        }
    } else {
        validate_words(
            &words,
            0,
            meta.gap_frames,
            meta.gap_frames,
            meta.sample_rate,
            meta.gap.leading_guard,
            meta.gap.trailing_guard,
        )?;
        let mut decoded = String::new();
        for word in &words {
            decoded.push_str(&word.text);
        }
        Ok(decoded.trim().to_owned())
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_window(
    meta: &GapMeta,
    previous: &mut Option<WindowText>,
    decoded: &mut String,
    all_words: &mut Vec<BoundaryWord>,
    first: u64,
    owned: Range<u64>,
    pcm: &[i16],
    cancellation: &Cancellation,
    decode: &mut impl FnMut(&[i16], RepairWindow) -> io::Result<Option<Vec<TimedWord>>>,
    on_partial: &mut impl FnMut(&str),
) -> io::Result<()> {
    cancellation.check()?;
    let channels = usize::from(meta.channels);
    let input_frames = (pcm.len() / channels) as u64;
    let window = if meta.gap.receipt_reconciled {
        let gap_local_start = meta.left_ctx;
        let gap_local_end = meta.left_ctx + meta.gap_frames;
        let intersect_start = owned.start.max(gap_local_start).min(gap_local_end);
        let intersect_end = owned.end.min(gap_local_end).max(gap_local_start);
        let (owned_start, owned_end) = if intersect_start < intersect_end {
            (
                meta.pass_offset
                    .checked_add(intersect_start - gap_local_start)
                    .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?,
                meta.pass_offset
                    .checked_add(intersect_end - gap_local_start)
                    .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?,
            )
        } else if owned.end <= gap_local_start {
            (meta.pass_offset, meta.pass_offset)
        } else {
            let end = meta
                .pass_offset
                .checked_add(meta.gap_frames)
                .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?;
            (end, end)
        };
        RepairWindow {
            first_frame: first,
            owned_start,
            owned_end,
            input_frames,
        }
    } else {
        RepairWindow {
            first_frame: first,
            owned_start: meta
                .pass_offset
                .checked_add(owned.start)
                .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?,
            owned_end: meta
                .pass_offset
                .checked_add(owned.end)
                .ok_or_else(|| io::Error::other("The repair frame clock overflowed."))?,
            input_frames,
        }
    };
    let Some(words) = decode(pcm, window)? else {
        return Err(io::Error::other(
            "The local seam repair has no reliable timed continuation.",
        ));
    };
    let gap = &meta.gap;
    if gap.receipt_reconciled {
        validate_words(
            &words,
            first,
            input_frames,
            meta.range_frames,
            meta.sample_rate,
            false,
            false,
        )?;
        cancellation.check()?;
        let mut next = WindowText::new(first, owned, words);
        if let Some(prior) = previous.take() {
            let committed = if meta.timestamp_join {
                prior.timestamp_owned_collect(meta.sample_rate)
            } else {
                let (_segment, committed) = prior
                    .join_collect(&mut next, meta.sample_rate)
                    .map_err(|_| io::Error::other("The local seam repair join disagrees."))?;
                committed
            };
            all_words.extend(committed.into_iter().map(|word| BoundaryWord {
                start_frame: meta.range_start + word.start_frame,
                end_frame: word.end_frame.map(|end| meta.range_start + end),
                text: word.text,
            }));
        }
        *previous = Some(next);
    } else {
        validate_words(
            &words,
            first,
            input_frames,
            meta.gap_frames,
            meta.sample_rate,
            gap.leading_guard,
            gap.trailing_guard,
        )?;
        cancellation.check()?;
        let mut next = WindowText::new(first, owned, words);
        if let Some(prior) = previous.take() {
            let segment = prior
                .join(&mut next, meta.sample_rate, None)
                .map_err(|_| io::Error::other("The local seam repair join disagrees."))?;
            let text = segment.text.trim();
            if !text.is_empty() {
                if !decoded.is_empty() {
                    decoded.push(' ');
                }
                decoded.push_str(text);
                on_partial(decoded);
            }
        }
        *previous = Some(next);
    }
    Ok(())
}

fn word_identity(text: &str) -> String {
    // Keep punctuation tokens distinct. Stripping punctuation made "...", "!"
    // and other changed boundary tokens compare equal; collapse only whitespace
    // and case so identical decoder tokens still match.
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn compare_boundary_context(
    actual: &[&BoundaryWord],
    expected: &[&BoundaryWord],
    jitter: u64,
    side: &str,
) -> io::Result<()> {
    if actual.len() != expected.len() {
        return Err(io::Error::other(format!(
            "The local repair {side} boundary disagrees with the committed window receipt."
        )));
    }
    for (actual, expected) in actual.iter().zip(expected) {
        if word_identity(&actual.text) != word_identity(&expected.text)
            || actual.start_frame.abs_diff(expected.start_frame) > jitter
        {
            return Err(io::Error::other(format!(
                "The local repair {side} boundary disagrees with the committed window receipt."
            )));
        }
    }
    Ok(())
}

fn reconcile_gap_words(
    words: Vec<BoundaryWord>,
    gap: &RepairGap,
    range_start: u64,
    range_end: u64,
    rate: u32,
) -> io::Result<String> {
    let jitter = (u64::from(rate) * 3 / 10).max(1);
    // Exclude words close to the local decode input boundaries from receipt
    // agreement. Attention/CTC decoders can change or drop those edge words
    // because the local window supplies different context there; stable interior
    // words still anchor both committed sides without weakening exact ownership.
    let edge_guard = (u64::from(rate) * RECEIPT_REPAIR_EDGE_GUARD_MS)
        .div_ceil(1000)
        .max(1);
    let left_stable_start = range_start.saturating_add(edge_guard);
    let right_stable_end = range_end.saturating_sub(edge_guard);
    let left_context: Vec<&BoundaryWord> = words
        .iter()
        .filter(|word| {
            word.start_frame >= left_stable_start && word.start_frame < gap.start
        })
        .collect();
    let expected_left: Vec<&BoundaryWord> = gap
        .left_receipt
        .iter()
        .filter(|word| {
            word.start_frame >= left_stable_start && word.start_frame < gap.start
        })
        .collect();
    if gap.leading_guard {
        compare_boundary_context(&left_context, &expected_left, jitter, "left")?;
    } else if !left_context.is_empty() || words.iter().any(|word| word.start_frame < gap.start) {
        return Err(io::Error::other(
            "The local repair decoded text before a missing left receipt.",
        ));
    }
    let right_context: Vec<&BoundaryWord> = words
        .iter()
        .filter(|word| word.start_frame >= gap.end && word.start_frame < right_stable_end)
        .collect();
    let expected_right: Vec<&BoundaryWord> = gap
        .right_receipt
        .iter()
        .filter(|word| word.start_frame >= gap.end && word.start_frame < right_stable_end)
        .collect();
    if gap.trailing_guard {
        compare_boundary_context(&right_context, &expected_right, jitter, "right")?;
    } else if !right_context.is_empty() || words.iter().any(|word| word.start_frame >= gap.end) {
        return Err(io::Error::other(
            "The local repair decoded text after a missing right receipt.",
        ));
    }
    // When both stable interiors are empty there is no context word near the
    // gap boundaries to mis-own; local gap words remain filtered by their
    // validated frame range. Any actual interior word would already have failed
    // the exact list comparison above.
    // A committed right window can own a shared boundary word whose left
    // hypothesis timestamp sits slightly before the gap end. Preserved right
    // text already contains that word, so the local repair must drop it too.
    let mut right_owned_before_end: Vec<&BoundaryWord> = gap
        .right_receipt
        .iter()
        .filter(|word| word.start_frame < gap.end)
        .collect();
    let mut previous_start = gap.start;
    let mut text = String::new();
    for word in words {
        if word.start_frame < gap.start || word.start_frame >= gap.end {
            continue;
        }
        if let Some(index) = right_owned_before_end.iter().position(|owned| {
            word_identity(&owned.text) == word_identity(&word.text)
                && owned.start_frame.abs_diff(word.start_frame) <= jitter
        }) {
            right_owned_before_end.swap_remove(index);
            continue;
        }
        if word.start_frame < previous_start {
            return Err(io::Error::other(
                "The local repair words are out of order.",
            ));
        }
        if let Some(end) = word.end_frame
            && (end <= word.start_frame || end > gap.end)
        {
            return Err(io::Error::other(
                "A local repair word crosses the bounded span boundary.",
            ));
        }
        previous_start = word.start_frame;
        push_segment_text(&mut text, &word.text);
    }
    if !right_owned_before_end.is_empty() {
        return Err(io::Error::other(
            "A right-owned boundary word was not reproduced by the local repair.",
        ));
    }
    Ok(text)
}

fn timestamp_owned_text(words: Vec<BoundaryWord>, gap: &RepairGap) -> String {
    let mut text = String::new();
    for word in words {
        if word.start_frame >= gap.start && word.start_frame < gap.end {
            push_segment_text(&mut text, &word.text);
        }
    }
    text
}

fn join_prefix_tail(prefix: &str, tail: &str) -> String {
    match (prefix.is_empty(), tail.is_empty()) {
        (true, _) => tail.to_owned(),
        (false, true) => prefix.to_owned(),
        (false, false) => format!("{prefix} {tail}"),
    }
}

fn join_with_suffix(decoded: &str, suffix: &str) -> String {
    match (decoded.is_empty(), suffix.is_empty()) {
        (true, _) => suffix.to_owned(),
        (false, true) => decoded.to_owned(),
        (false, false) => format!("{decoded} {suffix}"),
    }
}

fn validate_words(
    words: &[TimedWord],
    first_frame: u64,
    input_frames: u64,
    gap_frames: u64,
    sample_rate: u32,
    leading_guard: bool,
    trailing_guard: bool,
) -> io::Result<()> {
    if sample_rate == 0 || input_frames == 0 || gap_frames == 0 {
        return Err(io::Error::other("The saved suffix has no reliable timed continuation."));
    }
    let mut previous = 0u64;
    for (index, word) in words.iter().enumerate() {
        let start_local = u64::from(word.start_frame);
        if start_local >= input_frames || (index > 0 && start_local < previous) {
            return Err(io::Error::other("The saved suffix has unreliable word timing."));
        }
        previous = start_local;
        let start = first_frame.checked_add(start_local)
            .ok_or_else(|| io::Error::other("The saved suffix word clock overflowed."))?;
        if start >= gap_frames {
            return Err(io::Error::other("The saved suffix word lies outside the repair region."));
        }
        if let Some(end) = word.end_frame {
            let end_local = u64::from(end);
            let end_global = first_frame.checked_add(end_local)
                .ok_or_else(|| io::Error::other("The saved suffix word clock overflowed."))?;
            if end_local <= start_local || end_local > input_frames || end_global > gap_frames {
                return Err(io::Error::other("The saved suffix has an invalid word interval."));
            }
        }
    }
    let quiet = (u64::from(sample_rate) * u64::from(DEFAULT_QUIET_JOIN_MS)).div_ceil(1000).max(1);
    if leading_guard
        && let Some(first) = words.first()
        && first_frame.saturating_add(u64::from(first.start_frame)) < quiet
    {
        return Err(io::Error::other("A word starts inside the verified leading pause."));
    }
    if trailing_guard {
        let boundary = gap_frames.checked_sub(quiet)
            .ok_or_else(|| io::Error::other("The saved suffix has no trailing quiet guard."))?;
        let max_inferred = (u64::from(sample_rate) * MAX_INFERRED_WORD_MS).div_ceil(1000);
        for word in words {
            let start = first_frame.checked_add(u64::from(word.start_frame))
                .ok_or_else(|| io::Error::other("The saved suffix word clock overflowed."))?;
            if start >= boundary {
                return Err(io::Error::other("A repair word starts inside the verified trailing pause."));
            }
            match word.end_frame {
                Some(end) => {
                    let end = first_frame.checked_add(u64::from(end))
                        .ok_or_else(|| io::Error::other("The saved suffix word clock overflowed."))?;
                    if end > boundary {
                        return Err(io::Error::other("A repair word crosses the verified trailing pause."));
                    }
                }
                None => {
                    if start.checked_add(max_inferred).is_none_or(|end| end > boundary) {
                        return Err(io::Error::other(
                            "A repair word without an end cannot be bounded before the verified pause.",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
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
    /// New proof format: retain independently quiet seams so committed chunks on both sides of a disputed join can be reused while only the gap is repaired.
    #[serde(default)]
    seam_repair: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    safe_seams: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timed_inputs: Option<SpeechInputs>,
    /// Forward per-window commit receipts recorded for each committed journal segment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    window_receipts: Vec<WindowCommitReceipt>,
    /// True when this take used the opt-in Mobile-style timestamp ownership join.
    #[serde(default)]
    mobile_timestamp_join: bool,
    /// Content digest of the sealed journal file, independent of file metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_sha256: Option<[u8; 32]>,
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
        let ledger = if independent_timed_boundary {
            monitor.safe_seams()
        } else {
            None
        };
        let window_receipts = if timestamp_owned {
            monitor.window_receipts().unwrap_or_default()
        } else {
            Vec::new()
        };
        let seam_repair = independent_timed_boundary
            && (ledger.is_some() || !window_receipts.is_empty());
        let safe_seams = ledger
            .unwrap_or_default()
            .into_iter()
            .filter(|&frame| frame > 0 && frame < journal.frames)
            .collect::<Vec<_>>();
        let nominated = if independent_timed_boundary {
            end > 0
                || (seam_repair && (!safe_seams.is_empty() || !window_receipts.is_empty()))
        } else {
            end > 0
        };
        // `decoded_end`/`quiet_prefix` are absolute source-frame positions, while
        // `committed_frames` is the sum of covered spans and excludes skipped gaps.
        // Compare proof positions with the sealed absolute frame bounds instead.
        if !nominated
            || end > journal.frames
            || (independent_timed_boundary && end >= journal.frames)
        {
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
            seam_repair,
            safe_seams,
            timed_inputs,
            window_receipts,
            mobile_timestamp_join: monitor.join_mode()
                == crate::settings::LiveJoinMode::MobileTimestamp,
            journal_sha256: journal_content_sha256(root, id).ok(),
        })
    }

    pub(crate) fn matches(&self, root: &Path, id: &str, selection: &EngineSelection) -> bool {
        let journal_matches = match self.journal_sha256 {
            Some(expected) => {
                journal_content_sha256(root, id).is_ok_and(|actual| actual == expected)
            }
            // Legacy proofs predate content binding and remain usable only for
            // their old non-receipt paths; receipt proofs are sealed with a digest.
            None => self.window_receipts.is_empty(),
        };
        journal_matches
            && self.take_id == id
            && &self.selection == selection
            && (!self.timestamp_owned || self.timed_inputs.as_ref().is_some_and(|inputs| inputs.verify().is_ok()))
            && ImportVersion::capture(root, id).is_ok_and(|version| version == self.version)
            && part_stamps(root, id).is_ok_and(|parts| parts == self.parts)
    }

    /// Validate the complete committed prefix and preserve every unprocessed sample in the bounded suffix. Only exact digital zero in every channel can skip decoding that suffix.
    #[cfg(test)]
    pub(crate) fn verified_live(&self, take: &mut Recovered) -> io::Result<Option<VerifiedLive>> {
        self.verify_live_detailed(take).0
    }

    /// Typed verification outcome and numeric gap diagnostics for the same validation.
    pub(crate) fn verify_live_detailed(
        &self,
        take: &mut Recovered,
    ) -> (io::Result<Option<VerifiedLive>>, ProofDiagnostics) {
        let mut diagnostics = ProofDiagnostics::default();
        let result = if !self.window_receipts.is_empty() {
            self.verified_window_receipts(take, &mut diagnostics)
        } else if self.seam_repair {
            self.verified_seam_repair(take, &mut diagnostics)
        } else {
            self.verified_contiguous_live(take, &mut diagnostics)
        };
        (result, diagnostics)
    }

    fn verified_contiguous_live(
        &self,
        take: &mut Recovered,
        diagnostics: &mut ProofDiagnostics,
    ) -> io::Result<Option<VerifiedLive>> {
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
            diagnostics.rejection = if !valid_join_proof {
                ProofRejection::UnsupportedTiming
            } else if summary.state != State::Completed
                || summary.tail != Tail::Clean
                || summary.frames != self.frames
                || summary.segments != self.segments
            {
                ProofRejection::JournalMismatch
            } else {
                ProofRejection::Coverage
            };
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
        if !(covered
            && !raw.is_empty()
            && text_end == self.decoded_end
            && audio_end == self.frames
            && safe_tail)
        {
            diagnostics.rejection = if audio_end != self.frames {
                ProofRejection::JournalMismatch
            } else if !covered || raw.is_empty() || text_end != self.decoded_end {
                ProofRejection::Coverage
            } else {
                ProofRejection::QuietGuard
            };
            return Ok(None);
        }
        let channels = summary.format.channels;
        let tail_frames = if channels == 0 { 0 } else { tail.len() as u64 / u64::from(channels) };
        diagnostics.rejection = ProofRejection::None;
        diagnostics.gap_count = u32::from(tail_frames > 0);
        diagnostics.gap_frames = tail_frames;
        diagnostics.gap_samples = tail.len() as u64;
        Ok(Some(VerifiedLive {
            text: raw,
            tail,
            suffix_text: String::new(),
            tail_frames,
            suffix_frames: 0,
            channels,
            leading_guard: self.decoded_end > 0,
            trailing_guard: false,
            windowed_repair: false,
            plan: None,
        }))
    }

    fn verified_seam_repair(
        &self,
        take: &mut Recovered,
        diagnostics: &mut ProofDiagnostics,
    ) -> io::Result<Option<VerifiedLive>> {
        let summary = take.summary();
        if !self.timestamp_owned
            || !self.independent_timed_boundary
            || self.checked_joins
            || self.quiet_join_ms != DEFAULT_QUIET_JOIN_MS
        {
            diagnostics.rejection = ProofRejection::UnsupportedTiming;
            return Ok(None);
        }
        if summary.state != State::Completed
            || summary.tail != Tail::Clean
            || summary.frames != self.frames
            || summary.segments != self.segments
        {
            diagnostics.rejection = ProofRejection::JournalMismatch;
            return Ok(None);
        }
        if self.segments == 0
            || self.frames == 0
            || self.decoded_end > summary.frames
            || self.safe_seams.len() > MAX_SAFE_SEAMS
            || !self.safe_seams.windows(2).all(|pair| pair[0] < pair[1])
            || self.safe_seams.iter().any(|&frame| frame == 0 || frame >= summary.frames)
        {
            diagnostics.rejection = ProofRejection::Coverage;
            return Ok(None);
        }
        let format = summary.format;
        let rate = u64::from(format.sample_rate);
        if rate == 0 || format.channels == 0 {
            diagnostics.rejection = ProofRejection::UnsupportedTiming;
            return Ok(None);
        }
        let quiet_frames = (rate * u64::from(DEFAULT_QUIET_JOIN_MS)).div_ceil(1000);
        if quiet_frames == 0 {
            diagnostics.rejection = ProofRejection::UnsupportedTiming;
            return Ok(None);
        }
        let frame_bytes = u64::from(format.channels) * 2;
        let mut audio_end = 0u64;
        let mut segments = Vec::<(u64, u64, String)>::new();
        let mut segment_count = 0u64;
        let mut quiet: Vec<bool> = self.safe_seams.iter().map(|&seam| {
            seam >= quiet_frames && seam.checked_add(quiet_frames).is_some_and(|end| end <= summary.frames)
        }).collect();
        let mut invalid = false;
        take.visit(|record| {
            match record {
                Record::Pcm(bytes) => {
                    let start = audio_end;
                    let frames = bytes.len() as u64 / frame_bytes;
                    audio_end += frames;
                    for (index, &seam) in self.safe_seams.iter().enumerate() {
                        if !quiet[index] {
                            continue;
                        }
                        let from_frame = seam.saturating_sub(quiet_frames);
                        let to_frame = seam + quiet_frames;
                        if start < to_frame && audio_end > from_frame {
                            let first = (from_frame.saturating_sub(start) * frame_bytes) as usize;
                            let last = ((audio_end.min(to_frame) - start) * frame_bytes) as usize;
                            let all_quiet = bytes.get(first..last).is_some_and(|slice| {
                                slice.chunks_exact(2).all(|pair| {
                                    i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() <= QUIET_PEAK
                                })
                            });
                            if !all_quiet {
                                quiet[index] = false;
                            }
                        }
                    }
                }
                Record::Segment {
                    start_frame,
                    end_frame,
                    text,
                } => {
                    segment_count += 1;
                    if start_frame >= end_frame
                        || end_frame > summary.frames
                        || segments.last().is_some_and(|&(_, prior_end, _)| start_frame < prior_end)
                    {
                        invalid = true;
                    } else {
                        segments.push((start_frame, end_frame, text.to_owned()));
                    }
                }
            }
            Ok(())
        })?;
        if invalid || audio_end != summary.frames || segment_count != self.segments || segments.is_empty() {
            diagnostics.rejection = if audio_end != summary.frames || segment_count != self.segments {
                ProofRejection::JournalMismatch
            } else {
                ProofRejection::Coverage
            };
            return Ok(None);
        }
        let has_boundary = |frame: u64| {
            segments
                .iter()
                .any(|&(start, end, _)| start == frame || end == frame)
        };
        let mut cuts = vec![0u64, summary.frames];
        for (index, &seam) in self.safe_seams.iter().enumerate() {
            if quiet[index] && has_boundary(seam) {
                cuts.push(seam);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut preserved = Vec::<(u64, u64)>::new();
        for pair in cuts.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            if start >= end {
                continue;
            }
            let mut position = start;
            let mut covered = true;
            for &(segment_start, segment_end, _) in &segments {
                if segment_end <= start || segment_start >= end {
                    continue;
                }
                if segment_start != position || segment_end > end {
                    covered = false;
                    break;
                }
                position = segment_end;
            }
            if covered && position == end {
                if let Some(last) = preserved.last_mut() && last.1 == start {
                    last.1 = end;
                } else {
                    preserved.push((start, end));
                }
            }
        }
        if preserved.is_empty() {
            diagnostics.rejection = if !self.safe_seams.is_empty() && quiet.iter().all(|&ok| !ok) {
                ProofRejection::QuietGuard
            } else {
                ProofRejection::Coverage
            };
            return Ok(None);
        }
        if preserved.len() == 1 && preserved[0] == (0, summary.frames) {
            let combined = collect_complete_text(take)?;
            if combined.trim().is_empty() {
                diagnostics.rejection = ProofRejection::Coverage;
                return Ok(None);
            }
            diagnostics.rejection = ProofRejection::None;
            diagnostics.gap_count = 0;
            diagnostics.gap_frames = 0;
            diagnostics.gap_samples = 0;
            return Ok(Some(VerifiedLive {
                text: combined,
                tail: Vec::new(),
                suffix_text: String::new(),
                tail_frames: 0,
                suffix_frames: 0,
                channels: format.channels,
                leading_guard: false,
                trailing_guard: false,
                windowed_repair: false,
                plan: None,
            }));
        }
        let mut holes = Vec::<(u64, u64)>::new();
        let mut cursor = 0u64;
        for &(start, end) in &preserved {
            if cursor < start {
                holes.push((cursor, start));
            }
            cursor = end;
        }
        if cursor < summary.frames {
            holes.push((cursor, summary.frames));
        }
        if holes.is_empty() || holes.iter().any(|&(start, end)| start >= end) {
            diagnostics.rejection = ProofRejection::Coverage;
            return Ok(None);
        }
        let mut total_gap_frames = 0u64;
        let mut total_gap_samples = 0u64;
        let mut plan = RepairPlan {
            frames: summary.frames,
            gaps: Vec::with_capacity(holes.len()),
            preserved_text: vec![String::new(); holes.len() + 1],
            total_gap_frames: 0,
            total_gap_samples: 0,
            windowed_repair: false,
            timestamp_join: false,
        };
        for &(start, end) in &holes {
            let frames = end - start;
            let Some(samples) = frames.checked_mul(u64::from(format.channels)) else {
                diagnostics.rejection = ProofRejection::Coverage;
                return Ok(None);
            };
            let Some(next_frames) = total_gap_frames.checked_add(frames) else {
                diagnostics.rejection = ProofRejection::Coverage;
                return Ok(None);
            };
            let Some(next_samples) = total_gap_samples.checked_add(samples) else {
                diagnostics.rejection = ProofRejection::Coverage;
                return Ok(None);
            };
            total_gap_frames = next_frames;
            total_gap_samples = next_samples;
            plan.gaps.push(RepairGap {
                start,
                end,
                leading_guard: start > 0,
                trailing_guard: end < summary.frames,
                receipt_reconciled: false,
                left_receipt: Vec::new(),
                right_receipt: Vec::new(),
            });
        }
        plan.total_gap_frames = total_gap_frames;
        plan.total_gap_samples = total_gap_samples;
        // Preserve all committed text around each hole in source order. The
        // prefix before the first hole remains a verified fallback even when
        // several later holes need repair.
        let mut segment_cursor = 0usize;
        for &(start, end) in &preserved {
            while segment_cursor < segments.len() && segments[segment_cursor].1 <= start {
                segment_cursor += 1;
            }
            let slot = holes.partition_point(|&(_, gap_end)| gap_end <= start);
            let mut index = segment_cursor;
            while index < segments.len() && segments[index].0 < end {
                let (segment_start, segment_end, ref text) = segments[index];
                if segment_start >= start && segment_end <= end {
                    push_segment_text(&mut plan.preserved_text[slot], text);
                }
                index += 1;
            }
        }
        if plan.preserved_text.iter().all(|text| text.trim().is_empty()) {
            diagnostics.rejection = ProofRejection::Coverage;
            return Ok(None);
        }
        plan.windowed_repair = plan
            .gaps
            .iter()
            .any(|gap| gap_needs_windows(gap.end - gap.start, format.channels, rate));
        let prefix_text = plan.preserved_text[0].clone();
        let mut suffix_text = String::new();
        for text in &plan.preserved_text[1..] {
            push_segment_text(&mut suffix_text, text);
        }
        let prefix_frames = preserved
            .first()
            .filter(|&&(start, _)| start == 0)
            .map_or(0, |&(start, end)| end - start);
        let total_preserved_frames: u64 = preserved.iter().map(|&(start, end)| end - start).sum();
        let suffix_frames = total_preserved_frames.saturating_sub(prefix_frames);
        diagnostics.rejection = ProofRejection::None;
        diagnostics.gap_count = u32::try_from(plan.gaps.len()).unwrap_or(u32::MAX);
        diagnostics.gap_frames = plan.total_gap_frames;
        diagnostics.gap_samples = plan.total_gap_samples;
        let leading_guard = plan.gaps.first().is_some_and(|gap| gap.leading_guard);
        let trailing_guard = plan.gaps.last().is_some_and(|gap| gap.trailing_guard);
        let windowed_repair = plan.windowed_repair;
        Ok(Some(VerifiedLive {
            text: prefix_text,
            tail: Vec::new(),
            suffix_text,
            tail_frames: plan.total_gap_frames,
            suffix_frames,
            channels: format.channels,
            leading_guard,
            trailing_guard,
            windowed_repair,
            plan: Some(plan),
        }))
    }

    fn verified_window_receipts(
        &self,
        take: &mut Recovered,
        diagnostics: &mut ProofDiagnostics,
    ) -> io::Result<Option<VerifiedLive>> {
        let summary = take.summary();
        if !self.timestamp_owned {
            diagnostics.rejection = ProofRejection::UnsupportedTiming;
            return Ok(None);
        }
        if summary.state != State::Completed
            || summary.tail != Tail::Clean
            || summary.frames != self.frames
            || summary.segments != self.segments
            || self.segments == 0
            || self.frames == 0
        {
            diagnostics.rejection = ProofRejection::JournalMismatch;
            return Ok(None);
        }
        if self.window_receipts.len() as u64 != self.segments {
            diagnostics.rejection = ProofRejection::JournalMismatch;
            return Ok(None);
        }
        if self.journal_sha256.is_none() {
            diagnostics.rejection = ProofRejection::JournalMismatch;
            return Ok(None);
        }
        for receipt in &self.window_receipts {
            let mode_matches = if self.mobile_timestamp_join {
                receipt.validation == WindowCommitValidation::TimestampOwned
            } else {
                receipt.validation != WindowCommitValidation::TimestampOwned
            };
            if !mode_matches {
                diagnostics.rejection = ProofRejection::JournalMismatch;
                return Ok(None);
            }
        }
        let format = summary.format;
        let rate = u64::from(format.sample_rate);
        if rate == 0 || format.channels == 0 {
            diagnostics.rejection = ProofRejection::UnsupportedTiming;
            return Ok(None);
        }
        let frame_bytes = u64::from(format.channels) * 2;
        let mut audio_end = 0u64;
        let mut segment_count = 0u64;
        let mut segments = Vec::<(u64, u64, String)>::new();
        let mut invalid = false;
        take.visit(|record| {
            match record {
                Record::Pcm(bytes) => {
                    if !bytes.len().is_multiple_of(frame_bytes as usize) {
                        invalid = true;
                    } else {
                        audio_end += bytes.len() as u64 / frame_bytes;
                    }
                }
                Record::Segment {
                    start_frame,
                    end_frame,
                    text,
                } => {
                    segment_count += 1;
                    if start_frame >= end_frame
                        || end_frame > summary.frames
                        || segments
                            .last()
                            .is_some_and(|&(_, prior_end, _)| start_frame < prior_end)
                    {
                        invalid = true;
                    } else {
                        segments.push((start_frame, end_frame, text.to_owned()));
                    }
                }
            }
            Ok(())
        })?;
        if invalid
            || audio_end != summary.frames
            || segment_count != self.segments
            || segments.len() != self.window_receipts.len()
        {
            diagnostics.rejection = ProofRejection::JournalMismatch;
            return Ok(None);
        }
        for ((start, end, text), receipt) in segments.iter().zip(&self.window_receipts) {
            if *start != receipt.start_frame
                || *end != receipt.end_frame
                || receipt.content_sha256 != Some(receipt.computed_content_sha256(text))
            {
                diagnostics.rejection = ProofRejection::JournalMismatch;
                return Ok(None);
            }
        }
        // Consecutive committed segment runs are verified chunks; every
        // remaining hole is a bounded local decode span.
        let mut runs = Vec::<(u64, u64, String)>::new();
        for (start, end, text) in &segments {
            if let Some(last) = runs.last_mut()
                && last.1 == *start
            {
                last.1 = *end;
                push_segment_text(&mut last.2, text);
            } else {
                let mut run_text = String::new();
                push_segment_text(&mut run_text, text);
                runs.push((*start, *end, run_text));
            }
        }
        if runs.len() == 1 && runs[0].0 == 0 && runs[0].1 == summary.frames {
            let combined = &runs[0].2;
            if combined.trim().is_empty() {
                diagnostics.rejection = ProofRejection::Coverage;
                return Ok(None);
            }
            diagnostics.rejection = ProofRejection::None;
            diagnostics.gap_count = 0;
            diagnostics.gap_frames = 0;
            diagnostics.gap_samples = 0;
            return Ok(Some(VerifiedLive {
                text: combined.clone(),
                tail: Vec::new(),
                suffix_text: String::new(),
                tail_frames: 0,
                suffix_frames: 0,
                channels: format.channels,
                leading_guard: false,
                trailing_guard: false,
                windowed_repair: false,
                plan: None,
            }));
        }
        let mut holes = Vec::<(u64, u64)>::new();
        let mut cursor = 0u64;
        for &(start, end, _) in &runs {
            if cursor < start {
                holes.push((cursor, start));
            }
            cursor = end;
        }
        if cursor < summary.frames {
            holes.push((cursor, summary.frames));
        }
        if holes.is_empty() || holes.iter().any(|&(start, end)| start >= end) {
            diagnostics.rejection = ProofRejection::Coverage;
            return Ok(None);
        }
        let mut plan = RepairPlan {
            frames: summary.frames,
            gaps: Vec::with_capacity(holes.len()),
            preserved_text: vec![String::new(); holes.len() + 1],
            total_gap_frames: 0,
            total_gap_samples: 0,
            windowed_repair: false,
            timestamp_join: self.mobile_timestamp_join,
        };
        for &(start, end) in &holes {
            let frames = end - start;
            let Some(samples) = frames.checked_mul(u64::from(format.channels)) else {
                diagnostics.rejection = ProofRejection::Coverage;
                return Ok(None);
            };
            let Some(next_frames) = plan.total_gap_frames.checked_add(frames) else {
                diagnostics.rejection = ProofRejection::Coverage;
                return Ok(None);
            };
            let Some(next_samples) = plan.total_gap_samples.checked_add(samples) else {
                diagnostics.rejection = ProofRejection::Coverage;
                return Ok(None);
            };
            plan.total_gap_frames = next_frames;
            plan.total_gap_samples = next_samples;
            let left_receipt = if start > 0 {
                segments
                    .iter()
                    .zip(&self.window_receipts)
                    .rev()
                    .find(|((_, e, _), _)| *e == start)
                    .map(|(_, receipt)| receipt.last_words.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            // A boundary-safe shared-word join can commit the words before a
            // match selected after owned.end, so the preserved left text can
            // already contain words whose start_frame is inside this repaired
            // hole. Local reconciliation only subtracts right-owned crossing
            // words and filters local output by the hole range; letting a
            // left-owned crossing word through could duplicate it when the
            // local decoder emits it, or silently accept a missing receipt word
            // when the local decoder omits it. Reject the proof conservatively
            // and fall back to full replay instead of guessing ownership.
            if left_receipt
                .iter()
                .any(|word| word.start_frame >= start)
            {
                diagnostics.rejection = ProofRejection::BoundaryOwnership;
                return Ok(None);
            }
            let right_receipt = if end < summary.frames {
                segments
                    .iter()
                    .zip(&self.window_receipts)
                    .find(|((s, _, _), _)| *s == end)
                    .map(|(_, receipt)| receipt.first_words.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            plan.gaps.push(RepairGap {
                start,
                end,
                leading_guard: start > 0,
                trailing_guard: end < summary.frames,
                receipt_reconciled: true,
                left_receipt,
                right_receipt,
            });
        }
        for &(start, _, ref text) in &runs {
            let slot = holes.partition_point(|&(_, gap_end)| gap_end <= start);
            push_segment_text(&mut plan.preserved_text[slot], text);
        }
        if plan.preserved_text.iter().all(|text| text.trim().is_empty()) {
            diagnostics.rejection = ProofRejection::Coverage;
            return Ok(None);
        }
        plan.windowed_repair = plan
            .gaps
            .iter()
            .any(|gap| gap_needs_windows(gap.end - gap.start, format.channels, rate));
        let prefix_text = plan.preserved_text[0].clone();
        let mut suffix_text = String::new();
        for text in &plan.preserved_text[1..] {
            push_segment_text(&mut suffix_text, text);
        }
        let prefix_frames = runs
            .first()
            .filter(|&&(start, _, _)| start == 0)
            .map_or(0, |&(start, end, _)| end - start);
        let total_preserved_frames: u64 = runs.iter().map(|&(start, end, _)| end - start).sum();
        let suffix_frames = total_preserved_frames.saturating_sub(prefix_frames);
        diagnostics.rejection = ProofRejection::None;
        diagnostics.gap_count = u32::try_from(plan.gaps.len()).unwrap_or(u32::MAX);
        diagnostics.gap_frames = plan.total_gap_frames;
        diagnostics.gap_samples = plan.total_gap_samples;
        let leading_guard = plan.gaps.first().is_some_and(|gap| gap.leading_guard);
        let trailing_guard = plan.gaps.last().is_some_and(|gap| gap.trailing_guard);
        let windowed_repair = plan.windowed_repair;
        Ok(Some(VerifiedLive {
            text: prefix_text,
            tail: Vec::new(),
            suffix_text,
            tail_frames: plan.total_gap_frames,
            suffix_frames,
            channels: format.channels,
            leading_guard,
            trailing_guard,
            windowed_repair,
            plan: Some(plan),
        }))
    }
}

fn gap_needs_windows(frames: u64, channels: u16, rate: u64) -> bool {
    let normalized = (u128::from(frames) * 16_000).div_ceil(u128::from(rate));
    normalized > u128::from(TIMED_OWNED_FRAME_LIMIT)
        || frames
            .checked_mul(u64::from(channels))
            .is_none_or(|samples| samples > MAX_DIRECT_REPAIR_SAMPLES)
}

fn push_segment_text(target: &mut String, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    if !target.is_empty() {
        target.push(' ');
    }
    target.push_str(text);
}

fn collect_complete_text(take: &mut Recovered) -> io::Result<String> {
    let mut text = String::new();
    take.visit(|record| {
        if let Record::Segment { text: segment, .. } = record {
            push_segment_text(&mut text, segment);
        }
        Ok(())
    })?;
    Ok(text)
}

#[cfg(test)]
#[path = "final_decode_tests.rs"]
mod tests;
