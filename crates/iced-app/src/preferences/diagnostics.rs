//! In-memory session diagnostics. Only allowlisted event descriptions, timestamps and session ordinals enter the report. Opaque IDs are keyed per process and never displayed.
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque, hash_map::RandomState},
    fmt::{self, Write},
    hash::BuildHasher,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use utterlane_controller::service::{Row, Update};

const MAX_EVENTS: usize = 256;
const MAX_JOBS: usize = 128;
const MAX_FINALIZATION_TRACES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferStage {
    Preparing,
    Transferring,
    Verifying,
    CheckingCompatibility,
    AwaitingDownload,
    Selected,
    Canceled,
    Failed,
}

impl TransferStage {
    pub(super) fn busy(self) -> bool {
        matches!(self, Self::Preparing | Self::Transferring | Self::Verifying | Self::CheckingCompatibility)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum DiagnosticFailure {
    Application,
    SpeakerLabeling,
    ReportExport,
}

#[derive(Clone, Copy)]
struct Correlation(&'static str, u64, Option<u64>);

struct Event {
    at: SystemTime,
    severity: &'static str,
    subsystem: &'static str,
    subject: Option<Correlation>,
    summary: Cow<'static, str>,
}

/// Plan numbers only: sampled frames and throughput never include captions, audio or paths.
#[derive(Clone, Copy)]
struct FinalizationPlanTrace {
    sample_rate: u32,
    total_frames: u64,
    reused_frames: u64,
    cut_frame: u64,
    tail_frames: u64,
    seed: f64,
}

impl FinalizationPlanTrace {
    fn from_plan(plan: &utterlane_desktop::finalization::FinishingPlan) -> Self {
        use utterlane_desktop::finalization::StagePlan;
        let frames = |stage: &StagePlan| -> u64 {
            if plan.sample_rate == 0 {
                0
            } else {
                (stage.total.as_secs_f64() * f64::from(plan.sample_rate)).round() as u64
            }
        };
        let total_frames = frames(&plan.live_asr);
        let tail_frames = plan.final_asr.as_ref().map(frames).unwrap_or(0);
        let tail_frames = if total_frames == 0 {
            tail_frames
        } else {
            tail_frames.min(total_frames)
        };
        let reused_frames = total_frames.saturating_sub(tail_frames);
        let seed = plan
            .final_asr
            .as_ref()
            .map_or(plan.live_asr.rate, |stage| stage.rate);
        Self {
            sample_rate: plan.sample_rate,
            total_frames,
            reused_frames,
            cut_frame: reused_frames,
            tail_frames,
            seed,
        }
    }

    fn seconds(self, frames: u64) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            frames as f64 / f64::from(self.sample_rate)
        }
    }

    /// The actual remainder cut follows the saved-audio pass input, not the earlier plan estimate.
    /// A mismatched clock or impossible frame count stays unavailable rather than inventing a cut.
    fn remainder_reuse(
        self,
        pass: utterlane_desktop::finalization::SavedSpeechPass,
    ) -> Option<FinalizationReuse> {
        (self.total_frames > 0
            && self.sample_rate > 0
            && self.sample_rate == pass.sample_rate
            && pass.frames <= self.total_frames
            && pass.frames.saturating_add(pass.reused_suffix_frames) <= self.total_frames)
            .then(|| {
                let reused_frames = self.total_frames - pass.frames;
                FinalizationReuse {
                    cut_frame: reused_frames - pass.reused_suffix_frames,
                    reused_frames,
                    tail_frames: pass.frames,
                    reused_suffix_frames: pass.reused_suffix_frames,
                    sample_rate: pass.sample_rate,
                }
            })
    }

    fn full_reuse(self) -> FinalizationReuse {
        FinalizationReuse {
            cut_frame: self.total_frames,
            reused_frames: self.total_frames,
            tail_frames: 0,
            reused_suffix_frames: 0,
            sample_rate: self.sample_rate,
        }
    }

    fn timing(self) -> String {
        format!(
            "Finalization timing: total {:.3}s ({} frames), reused {:.3}s ({} frames), cut frame {}, tail {:.3}s ({} frames), seed {} audio-s/wall-s",
            self.seconds(self.total_frames),
            self.total_frames,
            self.seconds(self.reused_frames),
            self.reused_frames,
            self.cut_frame,
            self.seconds(self.tail_frames),
            self.tail_frames,
            rate_text(Some(self.seed)),
        )
    }
}

#[derive(Clone, Copy)]
struct FinalizationReuse {
    cut_frame: u64,
    reused_frames: u64,
    tail_frames: u64,
    reused_suffix_frames: u64,
    sample_rate: u32,
}

impl FinalizationReuse {
    fn seconds(self, frames: u64) -> f64 {
        pass_seconds(frames, self.sample_rate)
    }
}

#[derive(Clone, Copy)]
enum TraceReuse {
    Plan,
    Observed(FinalizationReuse),
    Unavailable,
}

struct FinalizationAttemptTrace {
    attempt: u32,
    input_frames: u64,
    sample_rate: u32,
    started_at: Instant,
    active_at: Option<Instant>,
    last_fraction: f64,
    last_at: Instant,
    last_effective: Option<f64>,
}

struct FinalizationTrace {
    subject: Option<Correlation>,
    origin: Option<Instant>,
    plan: Option<FinalizationPlanTrace>,
    reuse: TraceReuse,
    attempt: Option<FinalizationAttemptTrace>,
    passes: u32,
    progress_updates: u32,
    saved_progress: Option<(u64, u64)>,
    reused_logged: bool,
    last_effective: Option<f64>,
}

impl FinalizationTrace {
    fn new(subject: Option<Correlation>) -> Self {
        Self {
            subject,
            origin: None,
            plan: None,
            reuse: TraceReuse::Plan,
            attempt: None,
            passes: 0,
            progress_updates: 0,
            saved_progress: None,
            reused_logged: false,
            last_effective: None,
        }
    }

    fn stamp(&mut self, at: Instant) -> Instant {
        *self.origin.get_or_insert(at)
    }

    fn start_plan(&mut self, plan: Option<&utterlane_desktop::finalization::FinishingPlan>) -> Cow<'static, str> {
        self.plan = plan.map(FinalizationPlanTrace::from_plan);
        match self.plan {
            Some(plan) => Cow::Owned(plan.timing()),
            None => Cow::Borrowed("Finalization timing: unavailable (no plan)"),
        }
    }

    fn speech(
        &mut self,
        event: &utterlane_desktop::finalization::SpeechPassEvent,
        at: Instant,
        out: &mut Vec<Cow<'static, str>>,
    ) {
        use utterlane_desktop::finalization::{SpeechPassKind, SpeechPassUpdate};
        match event.update {
            SpeechPassUpdate::Started(pass) => {
                let newer = self
                    .attempt
                    .as_ref()
                    .is_none_or(|prior| event.attempt > prior.attempt);
                if !newer {
                    return;
                }
                self.stamp(at);
                let input_seconds = pass_seconds(pass.frames, pass.sample_rate);
                let (resume, reused) = match (self.plan, pass.kind) {
                    (Some(plan), SpeechPassKind::Remainder) => match plan.remainder_reuse(pass) {
                        Some(actual) => (
                            Some(actual.cut_frame),
                            Some((actual.reused_frames, actual.seconds(actual.reused_frames))),
                        ),
                        None => (None, None),
                    },
                    (None, SpeechPassKind::Remainder) => (None, None),
                    _ => (Some(0), Some((0, 0.0))),
                };
                self.reuse = match (self.plan, pass.kind) {
                    (Some(plan), SpeechPassKind::Remainder) => plan
                        .remainder_reuse(pass)
                        .map_or(TraceReuse::Unavailable, TraceReuse::Observed),
                    (Some(_), _) => TraceReuse::Observed(FinalizationReuse {
                        cut_frame: 0,
                        reused_frames: 0,
                        tail_frames: pass.frames,
                        reused_suffix_frames: 0,
                        sample_rate: pass.sample_rate,
                    }),
                    (None, _) => TraceReuse::Plan,
                };
                let resume_text = resume.map_or_else(
                    || "resume frame unavailable".into(),
                    |frame| format!("resume frame {frame}"),
                );
                let reused_text = reused.map_or_else(
                    || "reused unavailable".into(),
                    |(frames, seconds)| {
                        if pass.reused_suffix_frames > 0 {
                            format!(
                                "reused {frames} frames ({seconds:.3}s), preserved suffix {} frames ({:.3}s)",
                                pass.reused_suffix_frames,
                                pass_seconds(pass.reused_suffix_frames, pass.sample_rate),
                            )
                        } else {
                            format!("reused {frames} frames ({seconds:.3}s)")
                        }
                    },
                );
                let kind = match pass.kind {
                    SpeechPassKind::Remainder => "remainder",
                    SpeechPassKind::Initial { .. } => "initial",
                    SpeechPassKind::Requested => "requested",
                    SpeechPassKind::UnsafeJoin => "unsafe-join",
                    SpeechPassKind::MissingProof => "missing-proof",
                    SpeechPassKind::RemainderFailed => "remainder-failed",
                    SpeechPassKind::SpeakerTiming => "speaker-timing",
                };
                self.passes = self.passes.saturating_add(1);
                self.attempt = Some(FinalizationAttemptTrace {
                    attempt: event.attempt,
                    input_frames: pass.frames,
                    sample_rate: pass.sample_rate,
                    started_at: at,
                    active_at: None,
                    last_fraction: 0.0,
                    last_at: at,
                    last_effective: None,
                });
                out.push(Cow::Owned(format!(
                    "Finalization attempt {} started: {kind}, input {} frames ({input_seconds:.3}s), {resume_text}, {reused_text}, seed {} audio-s/wall-s",
                    event.attempt,
                    pass.frames,
                    rate_text(pass.measured_audio_per_wall),
                )));
            }
            SpeechPassUpdate::Decoder { completed, total } => {
                if total == 0 || completed > total {
                    return;
                }
                let Some(attempt) = self.attempt.as_mut().filter(|attempt| {
                    attempt.attempt == event.attempt
                        && at >= attempt.last_at
                        && at >= attempt.started_at
                }) else {
                    return;
                };
                let fraction = completed as f64 / total as f64;
                if fraction <= attempt.last_fraction {
                    return;
                }
                let input_seconds = pass_seconds(attempt.input_frames, attempt.sample_rate);
                let elapsed = at.saturating_duration_since(attempt.active_at.unwrap_or(attempt.started_at));
                let effective = (!elapsed.is_zero())
                    .then(|| input_seconds * fraction / elapsed.as_secs_f64())
                    .filter(|value| value.is_finite() && *value > 0.0);
                attempt.last_fraction = fraction;
                attempt.last_at = at;
                attempt.last_effective = effective;
                self.last_effective = effective;
                self.progress_updates = self.progress_updates.saturating_add(1);
                let stage = if completed == total { "completed" } else { "progress" };
                out.push(Cow::Owned(format!(
                    "Finalization attempt {} {stage} at +{:.3}s: {completed}/{total} ({:.1}% of pass), effective {} audio-s/wall-s",
                    event.attempt,
                    elapsed.as_secs_f64(),
                    fraction * 100.0,
                    effective_text(effective),
                )));
            }
            SpeechPassUpdate::Reused if event.attempt == 0 => {
                if self.reused_logged || self.passes > 0 {
                    return;
                }
                self.reused_logged = true;
                self.stamp(at);
                let summary = match self.plan {
                    Some(plan) => {
                        let actual = plan.full_reuse();
                        self.reuse = TraceReuse::Observed(actual);
                        format!(
                            "Finalization speech reused: no saved-audio decoder pass, reused {:.3}s ({} frames), cut frame {}",
                            actual.seconds(actual.reused_frames),
                            actual.reused_frames,
                            actual.cut_frame,
                        )
                    }
                    None => "Finalization speech reused: no saved-audio decoder pass, reused unavailable".into(),
                };
                out.push(Cow::Owned(summary));
            }
            SpeechPassUpdate::Active => {
                if let Some(attempt) = self.attempt.as_mut().filter(|attempt| {
                    attempt.attempt == event.attempt && at >= attempt.started_at
                }) && attempt.active_at.is_none_or(|previous| at >= previous)
                {
                    attempt.active_at = Some(at);
                    attempt.last_at = attempt.last_at.max(at);
                }
            }
            SpeechPassUpdate::Reused => {}
            SpeechPassUpdate::Diagnostics(diagnostics) => {
                use utterlane_desktop::finalization::{
                    LiveProofOutcome, ProofRejection,
                };
                let kind = diagnostics
                    .full_pass
                    .map_or("none", speech_kind_label);
                let proof = match diagnostics.proof {
                    LiveProofOutcome::Absent => "absent",
                    LiveProofOutcome::Accepted => "accepted",
                    LiveProofOutcome::IdentityMismatch => "identity-mismatch",
                    LiveProofOutcome::RejectedValidation => "rejected-validation",
                    LiveProofOutcome::WorkerOrTimingFailure => "worker-or-timing-failure",
                    LiveProofOutcome::UnsafeJoin => "unsafe-join",
                };
                let rejection = match diagnostics.rejection {
                    ProofRejection::None => "none",
                    ProofRejection::UnsupportedTiming => "unsupported-timing",
                    ProofRejection::IdentityMismatch => "identity-mismatch",
                    ProofRejection::JournalMismatch => "journal-mismatch",
                    ProofRejection::QuietGuard => "quiet-guard",
                    ProofRejection::Coverage => "coverage",
                    ProofRejection::BoundaryOwnership => "boundary-ownership",
                    ProofRejection::UnsupportedGaps => "unsupported-gaps",
                    ProofRejection::GapTooLarge => "gap-too-large",
                };
                out.push(Cow::Owned(format!(
                    "Finalization diagnostics: full-pass {kind}, proof {proof}, rejection {rejection}, gaps {} ({} frames, {} samples), joins {} attempts, {} conflicts (no-shared {}, ambiguous-repeat {}), safe seams {}/{} recorded/candidates (timing {}, pcm {}, words {}, overflow {})",
                    diagnostics.gap_count,
                    diagnostics.gap_frames,
                    diagnostics.gap_samples,
                    diagnostics.joins.join_attempts,
                    diagnostics.joins.join_conflicts,
                    diagnostics.joins.join_conflict_no_shared,
                    diagnostics.joins.join_conflict_ambiguous_repeat,
                    diagnostics.joins.safe_seams_recorded,
                    diagnostics.joins.safe_seam_candidates,
                    diagnostics.joins.safe_seam_rejected_timing,
                    diagnostics.joins.safe_seam_rejected_pcm,
                    diagnostics.joins.safe_seam_rejected_words,
                    diagnostics.joins.safe_seam_ledger_overflow,
                )));
            }
        }
    }

    fn saved_progress(
        &mut self,
        progress: local_asr::DecodeProgress,
        at: Instant,
    ) -> Option<Cow<'static, str>> {
        if progress.total == 0 || progress.completed > progress.total {
            self.saved_progress = None;
            return None;
        }
        if progress.completed == 0 || self.saved_progress == Some((progress.completed, progress.total)) {
            return None;
        }
        let origin = self.stamp(at);
        self.saved_progress = Some((progress.completed, progress.total));
        let elapsed = at.saturating_duration_since(origin);
        let fraction = progress.completed as f64 / progress.total as f64;
        let percent = fraction * 100.0;
        let effective = self.plan.and_then(|plan| {
            let frames = if plan.tail_frames > 0 {
                plan.tail_frames
            } else {
                plan.total_frames
            };
            let audio = plan.seconds(frames) * fraction;
            (!elapsed.is_zero())
                .then(|| audio / elapsed.as_secs_f64())
                .filter(|value| value.is_finite() && *value > 0.0)
        });
        if let Some(effective) = effective {
            self.last_effective = Some(effective);
        }
        Some(Cow::Owned(format!(
            "Finalization saved-audio progress: {}/{} ({percent:.1}%) at +{:.3}s, effective {} audio-s/wall-s",
            progress.completed,
            progress.total,
            elapsed.as_secs_f64(),
            effective_text(effective),
        )))
    }

    fn finish(&self) -> String {
        let effective = self.last_effective.or_else(|| {
            self.attempt
                .as_ref()
                .and_then(|attempt| attempt.last_effective)
        });
        let speech = match self.reuse {
            TraceReuse::Observed(actual) => {
                let suffix = if actual.reused_suffix_frames > 0 {
                    format!(
                        ", preserved suffix {:.3}s ({} frames)",
                        actual.seconds(actual.reused_suffix_frames),
                        actual.reused_suffix_frames,
                    )
                } else {
                    String::new()
                };
                format!(
                    "reused {:.3}s ({} frames), cut frame {}, tail {:.3}s ({} frames){suffix}",
                    actual.seconds(actual.reused_frames),
                    actual.reused_frames,
                    actual.cut_frame,
                    actual.seconds(actual.tail_frames),
                    actual.tail_frames,
                )
            }
            TraceReuse::Unavailable => {
                "reused unavailable, cut frame unavailable, tail unavailable".into()
            }
            TraceReuse::Plan => match self.plan {
                Some(plan) => format!(
                    "reused {:.3}s ({} frames), cut frame {}, tail {:.3}s ({} frames)",
                    plan.seconds(plan.reused_frames),
                    plan.reused_frames,
                    plan.cut_frame,
                    plan.seconds(plan.tail_frames),
                    plan.tail_frames,
                ),
                None => "reused unavailable, cut frame unavailable, tail unavailable".into(),
            },
        };
        format!(
            "Finalization finished: passes {}, progress updates {}, effective {} audio-s/wall-s, {speech}",
            self.passes,
            self.progress_updates,
            effective_text(effective),
        )
    }
}

fn speech_kind_label(kind: utterlane_desktop::finalization::SpeechPassKind) -> &'static str {
    use utterlane_desktop::finalization::SpeechPassKind;
    match kind {
        SpeechPassKind::Remainder => "remainder",
        SpeechPassKind::Initial { .. } => "initial",
        SpeechPassKind::Requested => "requested",
        SpeechPassKind::UnsafeJoin => "unsafe-join",
        SpeechPassKind::MissingProof => "missing-proof",
        SpeechPassKind::RemainderFailed => "remainder-failed",
        SpeechPassKind::SpeakerTiming => "speaker-timing",
    }
}

fn pass_seconds(frames: u64, sample_rate: u32) -> f64 {
    if sample_rate == 0 {
        0.0
    } else {
        frames as f64 / f64::from(sample_rate)
    }
}

fn rate_text(rate: Option<f64>) -> String {
    match rate {
        Some(rate) if rate.is_finite() && rate > 0.0 => format!("{rate:.2}"),
        _ => "unavailable".into(),
    }
}

fn effective_text(effective: Option<f64>) -> String {
    match effective {
        Some(effective) if effective.is_finite() && effective > 0.0 => format!("{effective:.2}"),
        _ => "unavailable".into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Pending,
    Queued,
    Running,
    Complete,
    Failed,
    Damaged,
    Cancelling,
    Cancelled,
}

impl Stage {
    // Catalog has no typed status field. Match only the controller's fixed labels, ignoring any trailing reason. Unknown labels never become report data.
    fn classify(value: &str) -> Option<Self> {
        match value.split(" · ").next()? {
            "Pending" => Some(Self::Pending),
            "Queued" => Some(Self::Queued),
            "Transcribing locally" => Some(Self::Running),
            "Completed" => Some(Self::Complete),
            "Pending retry" => Some(Self::Failed),
            "Damaged result" => Some(Self::Damaged),
            "Cancelling…" => Some(Self::Cancelling),
            "Cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    fn description(self) -> (&'static str, &'static str) {
        match self {
            Self::Pending => ("INFO", "Pending transcription"),
            Self::Queued => ("INFO", "Queued for transcription"),
            Self::Running => ("INFO", "Local transcription running"),
            Self::Complete => ("INFO", "Completed result reported"),
            Self::Failed => ("ERROR", "Transcription requires retry"),
            Self::Damaged => ("ERROR", "Damaged result reported"),
            Self::Cancelling => ("INFO", "Cancellation requested"),
            Self::Cancelled => ("INFO", "Import cancelled"),
        }
    }
}

#[derive(Default)]
pub(super) struct SessionLog {
    entries: VecDeque<Event>,
    discarded: u64,
    ready: bool,
    hashes: RandomState,
    jobs: HashMap<u64, (Option<Correlation>, Stage)>,
    take_count: u64,
    import_count: u64,
    capture_count: u64,
    capture_subject: Option<Correlation>,
    recording: bool,
    first_caption: bool,
    decoder_ready: bool,
    decoder_failed: bool,
    audio_warning: bool,
    writable: Option<bool>,
    transfer: Option<TransferStage>,
    finalizations: HashMap<u64, FinalizationTrace>,
    finalization_order: VecDeque<u64>,
}

impl SessionLog {
    fn push(
        &mut self,
        severity: &'static str,
        subsystem: &'static str,
        subject: Option<Correlation>,
        summary: impl Into<Cow<'static, str>>,
    ) {
        if self.entries.len() == MAX_EVENTS {
            self.entries.pop_front();
            self.discarded = self.discarded.saturating_add(1);
        }
        self.entries.push_back(Event {
            at: SystemTime::now(),
            severity,
            subsystem,
            subject,
            summary: summary.into(),
        });
    }

    fn finalization(&mut self, key: u64, subject: Option<Correlation>) -> &mut FinalizationTrace {
        if !self.finalizations.contains_key(&key) {
            if self.finalizations.len() == MAX_FINALIZATION_TRACES
                && let Some(oldest) = self.finalization_order.pop_front()
            {
                self.finalizations.remove(&oldest);
            }
            self.finalization_order.push_back(key);
        }
        self.finalizations
            .entry(key)
            .and_modify(|trace| *trace = FinalizationTrace::new(subject))
            .or_insert_with(|| FinalizationTrace::new(subject))
    }

    fn recording_id(&self) -> Option<Correlation> {
        self.capture_subject
    }

    fn job_subject(&mut self, id: &str) -> Option<Correlation> {
        let key = self.hashes.hash_one(id);
        let known = self.capture_subject.filter(|subject| subject.2 == Some(key))
            .or_else(|| self.jobs.get(&key).and_then(|(subject, _)| *subject))
            .or_else(|| {
                self.entries.iter().rev().filter_map(|event| event.subject)
                    .find(|subject| subject.2 == Some(key))
            });
        known.or_else(|| {
            let (kind, counter) = if id.starts_with("take-") {
                ("Take", &mut self.take_count)
            } else if id.starts_with("file-") {
                ("Import", &mut self.import_count)
            } else {
                return None;
            };
            *counter += 1;
            Some(Correlation(kind, *counter, Some(key)))
        })
    }

    pub(super) fn observe(&mut self, update: &Update) {
        match update {
            Update::Ready if !self.ready => {
                self.ready = true;
                self.push("INFO", "Application", None, "Workspace ready");
            }
            Update::Options { writable, .. } if self.writable != Some(*writable) => {
                self.writable = Some(*writable);
                if !writable {
                    self.push("WARN", "Settings", None, "Saved preferences unavailable");
                }
            }
            Update::DiagnosticTake(id) => self.capture_subject = self.job_subject(id),
            Update::CaptureInterrupted(alert) => {
                self.push("ERROR", "Capture", self.recording_id(), alert.cause.diagnostic());
            }
            Update::CaptureRouteLost => {
                self.push("WARN", "Capture", self.recording_id(), "One audio source stopped; another selected source is still recording");
            }
            Update::Capture { active, .. } if *active != self.recording => {
                if *active {
                    if self.capture_subject.is_none() {
                        self.capture_count += 1;
                        self.capture_subject = Some(Correlation("Recording", self.capture_count, None));
                    }
                    self.recording = true;
                    self.first_caption = false;
                    self.decoder_ready = false;
                    self.decoder_failed = false;
                    self.audio_warning = false;
                    self.push("INFO", "Capture", self.recording_id(), "Recording active");
                } else {
                    self.push(
                        "INFO",
                        "Capture",
                        self.recording_id(),
                        "Recording no longer active",
                    );
                    self.recording = false;
                    self.capture_subject = None;
                }
            }
            Update::HudLive(caption, status) if self.recording => {
                let stage = status.strip_prefix("Draft caption · ").unwrap_or(status);
                if !self.decoder_ready && (stage.starts_with("Listening for a caption") || stage.starts_with("Recognizing a local segment")) {
                    self.decoder_ready = true;
                    self.push("INFO", "Decoder", self.recording_id(), "Live decoder ready");
                }
                if !self.first_caption && !caption.is_empty() {
                    self.first_caption = true;
                    self.push(
                        "INFO",
                        "Decoder",
                        self.recording_id(),
                        "First live caption received",
                    );
                }
                if !self.decoder_failed && stage.starts_with("Live recognition failed:") {
                    self.decoder_failed = true;
                    self.push(
                        "ERROR",
                        "Decoder",
                        self.recording_id(),
                        "Live recognition failed",
                    );
                }
            }
            Update::Meter {
                warning: Some(_), ..
            } if self.recording && !self.audio_warning => {
                self.audio_warning = true;
                self.push(
                    "WARN",
                    "Capture",
                    self.recording_id(),
                    "Recording awareness warning",
                );
            }
            Update::Catalog { queue, .. } => self.catalog(queue),
            Update::HudFinishing { id, plan, .. } => {
                let subject = self.job_subject(id);
                self.push("INFO", "Decoder", subject, "Preparing final transcription");
                let key = self.hashes.hash_one(id);
                let summary = self.finalization(key, subject).start_plan(plan.as_ref());
                self.push("INFO", "Decoder", subject, summary);
            }
            Update::HudSpeechPass { id, event, at } => {
                let key = self.hashes.hash_one(id);
                let subject = self.finalizations.get(&key).and_then(|trace| trace.subject);
                let mut summaries = Vec::new();
                if let Some(trace) = self.finalizations.get_mut(&key) {
                    trace.speech(event, *at, &mut summaries);
                }
                for summary in summaries {
                    self.push("INFO", "Decoder", subject, summary);
                }
            }
            Update::HudProgress { id, progress, at } | Update::HudLiveDrain { id, progress, at } => {
                let key = self.hashes.hash_one(id);
                let subject = self.finalizations.get(&key).and_then(|trace| trace.subject);
                let summary = self
                    .finalizations
                    .get_mut(&key)
                    .and_then(|trace| trace.saved_progress(*progress, *at));
                if let Some(summary) = summary {
                    self.push("INFO", "Decoder", subject, summary);
                }
            }
            Update::HudFinished(id) => {
                let key = self.hashes.hash_one(id);
                if let Some(trace) = self.finalizations.remove(&key) {
                    self.finalization_order.retain(|entry| *entry != key);
                    let subject = trace.subject;
                    let summary = trace.finish();
                    self.push("INFO", "Decoder", subject, summary);
                }
            }
            Update::HomeFinal { id, copied, .. } => {
                let subject = self.job_subject(id);
                if *copied {
                    self.push("INFO", "Delivery", subject, "Home result copied");
                } else {
                    self.push("INFO", "Delivery", subject, "Home result available");
                }
            }
            Update::PickedTranscript { result: Err(_), .. } => {
                self.push("WARN", "History", None, "Requested transcript unavailable")
            }
            // Notice has no severity or subsystem and may contain paths, raw errors, or byte counters. It is never a diagnostic event.
            _ => {}
        }
    }

    fn catalog(&mut self, rows: &[Row]) {
        let mut next = HashMap::with_capacity(rows.len().min(MAX_JOBS));
        // The controller publishes newest first. Process this bounded window in chronological order; the startup inventory is a baseline, not session activity.
        for (id, _, status) in rows.iter().take(MAX_JOBS).rev() {
            let Some(stage) = Stage::classify(status) else {
                continue;
            };
            let key = self.hashes.hash_one(id);
            let previous = self.jobs.get(&key).copied();
            let mut subject = previous.and_then(|(subject, _)| subject);
            if self.ready && previous.is_none_or(|(_, prior)| prior != stage) {
                if subject.is_none() {
                    subject = self.job_subject(id);
                }
                let (severity, label) = stage.description();
                self.push(severity, "Transcription", subject, label);
            }
            next.insert(key, (subject, stage));
        }
        self.jobs = next;
    }

    pub(super) fn transfer(&mut self, stage: TransferStage) {
        if self.transfer == Some(stage) {
            return;
        }
        self.transfer = Some(stage);
        let (severity, label) = match stage {
            TransferStage::Preparing => ("INFO", "Preparing model setup"),
            TransferStage::Transferring => ("INFO", "Transferring model"),
            TransferStage::Verifying => ("INFO", "Verifying model"),
            TransferStage::CheckingCompatibility => ("INFO", "Checking speech compatibility"),
            TransferStage::AwaitingDownload => ("INFO", "Waiting for explicit model download confirmation"),
            TransferStage::Selected => ("INFO", "Selection saved"),
            TransferStage::Canceled => ("INFO", "Model setup canceled"),
            TransferStage::Failed => ("ERROR", "Model setup failed"),
        };
        self.push(severity, "Models", None, label);
    }

    pub(super) fn failure(&mut self, failure: DiagnosticFailure) {
        let (subsystem, summary) = match failure {
            DiagnosticFailure::Application => ("Application", "Application action failed"),
            DiagnosticFailure::SpeakerLabeling => ("Speaker labels", "Speaker labeling failed"),
            DiagnosticFailure::ReportExport => ("Diagnostics", "Report export failed"),
        };
        self.push("ERROR", subsystem, None, summary);
    }

    pub(super) fn report(&self) -> String {
        let mut out = String::from("Utterlane session diagnostics · UTC\n");
        if self.discarded > 0 {
            let _ = writeln!(out, "{} older events omitted.", self.discarded);
        }
        if self.entries.is_empty() {
            out.push_str("No session events yet.\n");
        }
        for event in &self.entries {
            let _ = write!(
                out,
                "{} [{}] {}",
                Utc(event.at),
                event.severity,
                event.subsystem
            );
            if let Some(Correlation(kind, n, _)) = event.subject {
                let _ = write!(out, " · {kind} #{n}");
            }
            let _ = writeln!(out, " · {}", event.summary);
        }
        out
    }
}

struct Utc(SystemTime);

impl fmt::Display for Utc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Ok(elapsed) = self.0.duration_since(UNIX_EPOCH) else {
            return f.write_str("UTC time unavailable");
        };
        let seconds = elapsed.as_secs();
        // Gregorian civil date from epoch days, using a March-based 400-year era. No locale, network, or platform timezone dependency.
        let days = seconds / 86400 + 719468;
        let era = days / 146097;
        let day_of_era = days % 146097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let march_month = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * march_month + 2) / 5 + 1;
        let month = (march_month + 2) % 12 + 1;
        let year = era * 400 + year_of_era + u64::from(month <= 2);
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
            seconds / 3600 % 24,
            seconds / 60 % 60,
            seconds % 60,
            elapsed.subsec_millis()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn utc_dates_cover_midnight_leap_day_and_gregorian_century() {
        for (seconds, expected) in [
            (0, "1970-01-01T00:00:00.125Z"),
            (951782400, "2000-02-29T00:00:00.125Z"),
            (4107542400, "2100-03-01T00:00:00.125Z"),
        ] {
            assert_eq!(
                Utc(UNIX_EPOCH + Duration::new(seconds, 125_000_000)).to_string(),
                expected
            );
        }
    }

    #[test]
    fn both_report_and_correlation_cache_have_fixed_bounds() {
        let mut log = SessionLog::default();
        for _ in 0..300 {
            log.failure(DiagnosticFailure::Application);
        }
        let report = log.report();
        assert_eq!(report.matches("Application action failed").count(), 256);
        assert!(report.contains("44 older events omitted"));
        let history = (0..2000)
            .map(|i| (format!("file-{i}"), String::new(), "Completed".into()))
            .collect::<Vec<_>>();
        log.catalog(&history);
        assert_eq!(log.jobs.len(), 128);
        assert_eq!(log.report(), report);
    }

    #[test]
    fn retries_reuse_session_ordinals_and_startup_history_is_not_new_work() {
        let mut log = SessionLog::default();
        let row =
            |id: &str, event: &str| (id.to_owned(), "private basename".into(), event.to_owned());
        let past = row("file-private0", "Completed");
        log.catalog(std::slice::from_ref(&past));
        log.observe(&Update::Ready);
        for stage in [
            "Queued",
            "Transcribing locally",
            "Pending retry · private failure",
            "Queued",
            "Transcribing locally",
            "Completed",
        ] {
            let snapshot = [
                row("file-private1", stage),
                row("take-private2", stage),
                past.clone(),
            ];
            log.catalog(&snapshot);
            log.catalog(&snapshot);
        }
        log.observe(&Update::HomeFinal {
            id: "take-private2".into(),
            text: "private clipboard".into(),
            copied: true,
        });
        let report = log.report();
        assert_eq!(report.matches("Take #1").count(), 7);
        assert_eq!(report.matches("Import #1").count(), 6);
        assert_eq!(report.matches("Completed result reported").count(), 2);
        assert!(!report.contains("private"));
    }

    #[test]
    fn capture_and_decoder_deduplicate_high_frequency_events_without_storing_payloads() {
        let mut log = SessionLog::default();
        log.observe(&Update::Ready);
        let active = |active| Update::Capture {
            mode: "private mode".into(),
            active,
            can_start: false,
            ready_to_capture: false,
            can_stop: active,
            can_edit_notes: false,
            status: "private path".into(),
        };
        log.observe(&Update::DiagnosticTake("take-private".into()));
        log.observe(&active(true));
        for _ in 0..300 {
            log.observe(&active(true));
            log.observe(&Update::Meter {
                levels: vec![254],
                sequence: 1,
                warning: Some("private warning".into()),
            });
            log.observe(&Update::Meter {
                levels: vec![],
                sequence: 0,
                warning: None,
            });
            log.observe(&Update::HudLive(
                "private words".into(),
                "Live recognition failed: private path".into(),
            ));
        }
        log.observe(&active(false));
        log.catalog(&[("take-private".into(), "private filename".into(), "Queued".into())]);
        log.catalog(&[]);
        log.observe(&Update::HomeFinal {
            id: "take-private".into(), text: "private clipboard".into(), copied: true,
        });
        let report = log.report();
        assert_eq!(report.matches("Take #1").count(), 7);
        assert!(!report.contains("Take #2") && !report.contains("Recording #"));
        assert!(report.contains("[ERROR] Decoder"));
        assert!(!report.contains("private") && !report.contains("omitted"));
    }

    #[test]
    fn finalization_trace_records_numeric_reuse_cut_rate_updates_attempts_and_finish_without_content() {
        use std::time::Instant;
        use utterlane_desktop::finalization::{
            FinishingPlan, SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
            StagePlan,
        };
        let mut log = SessionLog::default();
        let start = Instant::now();
        let id = "take-private".to_owned();
        log.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private words must stay out".into(),
            plan: Some(
                FinishingPlan::new(100, StagePlan::from_seconds(10.0, 3.0, 2.0))
                    .with_final_asr(Some(StagePlan::from_seconds(7.0, 0.0, 2.0))),
            ),
                         at: std::time::Instant::now(),
                     });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 700,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            at: start,
        });
        for (completed, total, offset) in [(1, 4, 1), (2, 4, 2), (1, 1, 4)] {
            log.observe(&Update::HudSpeechPass {
                id: id.clone(),
                event: SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Decoder { completed, total },
                },
                at: start + Duration::from_secs(offset),
            });
        }
        log.observe(&Update::HudFinished(id));
        let report = log.report();
        for expected in [
            "Finalization timing: total 10.000s (1000 frames), reused 3.000s (300 frames), cut frame 300, tail 7.000s (700 frames), seed 2.00 audio-s/wall-s",
            "Finalization attempt 1 started: remainder, input 700 frames (7.000s), resume frame 300, reused 300 frames (3.000s), seed 2.00 audio-s/wall-s",
            "Finalization attempt 1 progress at +1.000s: 1/4 (25.0% of pass), effective 1.75 audio-s/wall-s",
            "Finalization attempt 1 progress at +2.000s: 2/4 (50.0% of pass), effective 1.75 audio-s/wall-s",
            "Finalization attempt 1 completed at +4.000s: 1/1 (100.0% of pass), effective 1.75 audio-s/wall-s",
            "Finalization finished: passes 1, progress updates 3, effective 1.75 audio-s/wall-s, reused 3.000s (300 frames), cut frame 300, tail 7.000s (700 frames)",
        ] {
            assert!(report.contains(expected), "missing {expected:?} in:\n{report}");
        }
        for private in ["private", "words", "take-"] {
            assert!(!report.contains(private), "content leaked into diagnostics:\n{report}");
        }
    }

    #[test]
    fn finalization_trace_uses_decoder_entry_as_effective_rate_origin() {
        use std::time::Instant;
        use utterlane_desktop::finalization::{
            FinishingPlan, SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
            StagePlan,
        };
        let mut log = SessionLog::default();
        let start = Instant::now();
        let id = "take-private".to_owned();
        log.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: String::new(),
            plan: Some(FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
                .with_final_asr(Some(StagePlan::from_seconds(10.0, 0.0, 2.0)))),
            at: start,
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::UnsafeJoin,
                    frames: 1_000,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            at: start,
        });
        // Preparation takes eight seconds; effective work starts only when the decoder enters.
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Active,
            },
            at: start + Duration::from_secs(8),
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 1, total: 4 },
            },
            at: start + Duration::from_secs(11),
        });
        log.observe(&Update::HudFinished(id));
        let report = log.report();
        assert!(report.contains(
            "Finalization attempt 1 progress at +3.000s: 1/4 (25.0% of pass), effective 0.83 audio-s/wall-s"
        ), "{report}");
        assert_eq!(report.matches("Finalization attempt 1 progress").count(), 1);
        assert!(!report.contains("take-") && !report.contains("private"));
    }

    #[test]
    fn finalization_trace_keeps_attempts_and_saved_audio_progress_bounded_and_numeric() {
        use std::time::Instant;
        use utterlane_desktop::finalization::{
            FinishingPlan, SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
            StagePlan,
        };
        let mut log = SessionLog::default();
        let start = Instant::now();
        let id = "take-bounded".to_owned();
        log.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private caption".into(),
            plan: Some(
                FinishingPlan::new(100, StagePlan::from_seconds(10.0, 3.0, 2.0))
                    .with_final_asr(Some(StagePlan::from_seconds(7.0, 0.0, 2.0))),
            ),
                         at: std::time::Instant::now(),
                     });
        log.observe(&Update::HudProgress {
            id: id.clone(),
            progress: local_asr::DecodeProgress { completed: 1, total: 4 },
            at: start,
        });
        log.observe(&Update::HudProgress {
            id: id.clone(),
            progress: local_asr::DecodeProgress { completed: 1, total: 4 },
            at: start + Duration::from_secs(1),
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 700,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            at: start + Duration::from_secs(2),
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 1, total: 4 },
            },
            at: start + Duration::from_secs(3),
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 2,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::RemainderFailed,
                    frames: 1_000,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            at: start + Duration::from_secs(4),
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 2,
                update: SpeechPassUpdate::Decoder { completed: 1, total: 300 },
            },
            at: start + Duration::from_secs(4) + Duration::from_millis(1),
        });
        log.observe(&Update::HudFinished(id.clone()));
        let report = log.report();
        assert!(report.contains("Finalization saved-audio progress: 1/4 (25.0%)"));
        assert_eq!(report.matches("Finalization saved-audio progress: 1/4 (25.0%)").count(), 1);
        assert!(report.contains("Finalization attempt 2 started: remainder-failed, input 1000 frames (10.000s), resume frame 0, reused 0 frames (0.000s), seed 2.00 audio-s/wall-s"));
        assert!(report.contains("Finalization finished: passes 2,"));
        assert!(!report.contains("private") && !report.contains("bounded") && !report.contains("caption"));

        // Even a flood of genuine advancing updates remains bounded and keeps content out.
        let mut flood = SessionLog::default();
        flood.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private caption".into(),
            plan: None,
                           at: std::time::Instant::now(),
                       });
        flood.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 1_000,
                    sample_rate: 100,
                    measured_audio_per_wall: None,
                    reused_suffix_frames: 0,
                }),
            },
            at: start,
        });
        for step in 1..=400 {
            flood.observe(&Update::HudSpeechPass {
                id: id.clone(),
                event: SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Decoder { completed: step, total: 400 },
                },
                at: start + Duration::from_millis(step),
            });
        }
        let flooded = flood.report();
        assert!(flooded.contains("older events omitted"));
        assert!(flooded.lines().count() <= 260, "unbounded diagnostic report");
        assert!(flooded.contains("Finalization attempt 1 completed at +0.400s: 400/400 (100.0% of pass), effective 25.00 audio-s/wall-s"));
        assert!(!flooded.contains("private") && !flooded.contains("caption"));
    }

    #[test]
    fn finalization_trace_derives_remainder_resume_from_the_actual_saved_audio_pass() {
        use std::time::Instant;
        use utterlane_desktop::finalization::{
            FinishingPlan, SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
            StagePlan,
        };
        let start = Instant::now();
        let plan = || {
            FinishingPlan::new(100, StagePlan::from_frames(1_000, 600, 100, 2.0))
                .with_final_asr(Some(StagePlan::from_frames(400, 0, 100, 2.0)))
        };
        let mut timed = SessionLog::default();
        let id = "take-timed-partial".to_owned();
        timed.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private timed caption".into(),
            plan: Some(plan()),
                           at: std::time::Instant::now(),
                       });
        timed.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 640,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            at: start,
        });
        timed.observe(&Update::HudFinished(id));
        let report = timed.report();
        for expected in [
            "Finalization timing: total 10.000s (1000 frames), reused 6.000s (600 frames), cut frame 600, tail 4.000s (400 frames), seed 2.00 audio-s/wall-s",
            "Finalization attempt 1 started: remainder, input 640 frames (6.400s), resume frame 360, reused 360 frames (3.600s), seed 2.00 audio-s/wall-s",
            "Finalization finished: passes 1, progress updates 0, effective unavailable audio-s/wall-s, reused 3.600s (360 frames), cut frame 360, tail 6.400s (640 frames)",
        ] {
            assert!(report.contains(expected), "missing {expected:?} in:\n{report}");
        }
        assert!(!report.contains("private") && !report.contains("take-"));

        let mut full = SessionLog::default();
        let id = "take-full-replay".to_owned();
        full.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private replay caption".into(),
            plan: Some(plan()),
                          at: std::time::Instant::now(),
                      });
        full.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::UnsafeJoin,
                    frames: 1_000,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            at: start,
        });
        full.observe(&Update::HudFinished(id));
        let report = full.report();
        assert!(report.contains(
            "Finalization attempt 1 started: unsafe-join, input 1000 frames (10.000s), resume frame 0, reused 0 frames (0.000s), seed 2.00 audio-s/wall-s"
        ), "{report}");
        assert!(report.contains(
            "Finalization finished: passes 1, progress updates 0, effective unavailable audio-s/wall-s, reused 0.000s (0 frames), cut frame 0, tail 10.000s (1000 frames)"
        ), "{report}");

        let mut reused = SessionLog::default();
        let id = "take-full-reuse".to_owned();
        reused.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private reuse caption".into(),
            plan: Some(plan()),
                            at: std::time::Instant::now(),
                        });
        reused.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 0,
                update: SpeechPassUpdate::Reused,
            },
            at: start,
        });
        reused.observe(&Update::HudFinished(id));
        let report = reused.report();
        assert!(report.contains(
            "Finalization timing: total 10.000s (1000 frames), reused 6.000s (600 frames), cut frame 600, tail 4.000s (400 frames), seed 2.00 audio-s/wall-s"
        ), "{report}");
        assert!(report.contains(
            "Finalization speech reused: no saved-audio decoder pass, reused 10.000s (1000 frames), cut frame 1000"
        ), "{report}");
        assert!(report.contains(
            "Finalization finished: passes 0, progress updates 0, effective unavailable audio-s/wall-s, reused 10.000s (1000 frames), cut frame 1000, tail 0.000s (0 frames)"
        ), "{report}");

        let mut planless = SessionLog::default();
        let id = "take-planless-remainder".to_owned();
        planless.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private planless caption".into(),
            plan: None,
                              at: std::time::Instant::now(),
                          });
        planless.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 640,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            at: start,
        });
        planless.observe(&Update::HudFinished(id));
        let report = planless.report();
        assert!(report.contains(
            "Finalization attempt 1 started: remainder, input 640 frames (6.400s), resume frame unavailable, reused unavailable, seed 2.00 audio-s/wall-s"
        ), "{report}");
        assert!(report.contains(
            "Finalization finished: passes 1, progress updates 0, effective unavailable audio-s/wall-s, reused unavailable, cut frame unavailable, tail unavailable"
        ), "{report}");
        assert!(!report.contains("private") && !report.contains("take-"));
    }

    #[test]
    fn finalization_trace_attributes_resumed_prefix_and_preserved_suffix_separately() {
        use std::time::Instant;
        use utterlane_desktop::finalization::{
            FinishingPlan, SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
            StagePlan,
        };
        let start = Instant::now();
        let id = "take-seam-repair".to_owned();
        let mut log = SessionLog::default();
        log.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private seam caption".into(),
            plan: Some(
                FinishingPlan::new(100, StagePlan::from_frames(2_000, 1_500, 100, 2.0))
                    .with_final_asr(Some(StagePlan::from_frames(500, 0, 100, 2.0))),
            ),
                         at: std::time::Instant::now(),
                     });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 500,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 700,
                }),
            },
            at: start,
        });
        log.observe(&Update::HudFinished(id));
        let report = log.report();
        assert!(report.contains(
            "Finalization attempt 1 started: remainder, input 500 frames (5.000s), resume frame 800, reused 1500 frames (15.000s), preserved suffix 700 frames (7.000s), seed 2.00 audio-s/wall-s"
        ), "{report}");
        assert!(report.contains(
            "Finalization finished: passes 1, progress updates 0, effective unavailable audio-s/wall-s, reused 15.000s (1500 frames), cut frame 800, tail 5.000s (500 frames), preserved suffix 7.000s (700 frames)"
        ), "{report}");
        assert!(!report.contains("private") && !report.contains("take-"));
    }

    #[test]
    fn finalization_trace_keeps_suffix_on_repair_reset_then_reports_the_full_fallback() {
        use std::time::{Duration, Instant};
        use utterlane_desktop::finalization::{
            FinishingPlan, SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
            StagePlan,
        };
        let start = Instant::now();
        let id = "take-seam-reset".to_owned();
        let mut log = SessionLog::default();
        log.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private reset caption".into(),
            plan: Some(
                FinishingPlan::new(100, StagePlan::from_frames(2_000, 1_500, 100, 2.0))
                    .with_final_asr(Some(StagePlan::from_frames(500, 0, 100, 2.0))),
            ),
                         at: std::time::Instant::now(),
                     });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 500,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 700,
                }),
            },
            at: start,
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 125, total: 500 },
            },
            at: start + Duration::from_secs(1),
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 2,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 500,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 700,
                }),
            },
            at: start + Duration::from_secs(2),
        });
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 3,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::RemainderFailed,
                    frames: 2_000,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            at: start + Duration::from_secs(3),
        });
        log.observe(&Update::HudFinished(id));
        let report = log.report();
        assert!(report.contains(
            "Finalization attempt 2 started: remainder, input 500 frames (5.000s), resume frame 800, reused 1500 frames (15.000s), preserved suffix 700 frames (7.000s), seed 2.00 audio-s/wall-s"
        ), "{report}");
        assert!(!report.contains(
            "Finalization attempt 2 started: remainder, input 500 frames (5.000s), resume frame 1500"
        ), "{report}");
        assert!(report.contains(
            "Finalization attempt 3 started: remainder-failed, input 2000 frames (20.000s), resume frame 0, reused 0 frames (0.000s), seed 2.00 audio-s/wall-s"
        ), "{report}");
        let finished = report.lines().find(|line| line.contains("Finalization finished:"))
            .expect("finish trace line");
        assert!(finished.contains("passes 3"), "{finished}");
        assert!(
            finished.contains("reused 0.000s (0 frames), cut frame 0, tail 20.000s (2000 frames)"),
            "{finished}"
        );
        assert!(!finished.contains("preserved suffix"), "{finished}");
        assert!(!report.contains("private") && !report.contains("take-"));
    }

    #[test]
    fn finalization_trace_records_reused_speech_and_planless_timing_without_content() {
        use std::time::Instant;
        use utterlane_desktop::finalization::{
            FinishingPlan, SpeechPassEvent, SpeechPassUpdate, StagePlan,
        };
        let mut reused = SessionLog::default();
        let start = Instant::now();
        let id = "take-reused-private".to_owned();
        reused.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private reused caption".into(),
            plan: Some(FinishingPlan::new(
                100,
                StagePlan::from_seconds(10.0, 10.0, 2.0),
            )),
                            at: std::time::Instant::now(),
                        });
        reused.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 0,
                update: SpeechPassUpdate::Reused,
            },
            at: start,
        });
        reused.observe(&Update::HudFinished(id));
        let report = reused.report();
        assert!(report.contains(
            "Finalization speech reused: no saved-audio decoder pass, reused 10.000s (1000 frames), cut frame 1000"
        ), "{report}");
        assert!(report.contains(
            "Finalization finished: passes 0, progress updates 0, effective unavailable audio-s/wall-s, reused 10.000s (1000 frames), cut frame 1000, tail 0.000s (0 frames)"
        ), "{report}");
        assert!(!report.contains("private") && !report.contains("take-"));

        let mut planless = SessionLog::default();
        let id = "take-planless-private".to_owned();
        planless.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private planless caption".into(),
            plan: None,
                              at: std::time::Instant::now(),
                          });
        planless.observe(&Update::HudProgress {
            id: id.clone(),
            progress: local_asr::DecodeProgress {
                completed: 1,
                total: 4,
            },
            at: start,
        });
        planless.observe(&Update::HudProgress {
            id: id.clone(),
            progress: local_asr::DecodeProgress {
                completed: 2,
                total: 4,
            },
            at: start + Duration::from_secs(2),
        });
        planless.observe(&Update::HudFinished(id));
        let report = planless.report();
        assert!(report.contains("Finalization timing: unavailable (no plan)"), "{report}");
        assert!(report.contains(
            "Finalization saved-audio progress: 1/4 (25.0%) at +0.000s, effective unavailable audio-s/wall-s"
        ), "{report}");
        assert!(report.contains(
            "Finalization saved-audio progress: 2/4 (50.0%) at +2.000s, effective unavailable audio-s/wall-s"
        ), "{report}");
        assert!(report.contains(
            "Finalization finished: passes 0, progress updates 0, effective unavailable audio-s/wall-s, reused unavailable, cut frame unavailable, tail unavailable"
        ), "{report}");
        assert!(!report.contains("private") && !report.contains("take-"));
    }

    #[test]
    fn finalization_diagnostics_are_numeric_private_and_distinguish_fallback_causes() {
        use std::time::Instant;
        use utterlane_desktop::finalization::{
            LiveFinalizationDiagnostics, LiveJoinDiagnostics, LiveProofOutcome, ProofRejection,
            SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
        };
        let mut log = SessionLog::default();
        let start = Instant::now();
        let id = "take-private-path".to_owned();
        log.observe(&Update::HudFinishing {
            id: id.clone(),
            caption: "private words".into(),
            plan: None,
            at: start,
        });
        let diagnostic = LiveFinalizationDiagnostics {
            joins: LiveJoinDiagnostics {
                join_attempts: 4,
                join_conflicts: 2,
                join_conflict_no_shared: 1,
                join_conflict_ambiguous_repeat: 1,
                safe_seam_candidates: 3,
                safe_seams_recorded: 1,
                safe_seam_rejected_timing: 1,
                safe_seam_rejected_pcm: 0,
                safe_seam_rejected_words: 1,
                safe_seam_ledger_overflow: true,
            },
            proof: LiveProofOutcome::RejectedValidation,
            rejection: ProofRejection::QuietGuard,
            gap_count: 2,
            gap_frames: 480,
            gap_samples: 960,
            full_pass: Some(SpeechPassKind::MissingProof),
        };
        log.observe(&Update::HudSpeechPass {
            id: id.clone(),
            event: SpeechPassEvent {
                attempt: 0,
                update: SpeechPassUpdate::Diagnostics(diagnostic),
            },
            at: start,
        });
        log.observe(&Update::HudFinished(id));
        let report = log.report();
        for expected in [
            "Finalization diagnostics:",
            "full-pass missing-proof",
            "proof rejected-validation",
            "rejection quiet-guard",
            "gaps 2 (480 frames, 960 samples)",
            "joins 4 attempts, 2 conflicts (no-shared 1, ambiguous-repeat 1)",
            "safe seams 1/3 recorded/candidates (timing 1, pcm 0, words 1, overflow true)",
        ] {
            assert!(report.contains(expected), "missing {expected:?} in:\n{report}");
        }
        for private in ["private", "take-", "C:\\"] {
            assert!(!report.contains(private), "content leaked into diagnostics:\n{report}");
        }
    }

    #[test]
    fn the_active_take_keeps_its_ordinal_when_the_log_rolls_over() {
        let mut log = SessionLog::default();
        let id = String::from("take-private");
        let capture = |active| Update::Capture {
            mode: "Dictation".into(), active, can_start: !active, can_stop: active,
            ready_to_capture: true, can_edit_notes: !active, status: String::new(),
        };
        log.observe(&Update::DiagnosticTake(id.clone()));
        log.observe(&capture(true));
        for _ in 0..MAX_EVENTS {
            log.failure(DiagnosticFailure::Application);
        }
        log.observe(&Update::HudFinishing { id: id.clone(), caption: "private".into(), plan: None, at: std::time::Instant::now() });
        log.observe(&capture(false));
        log.observe(&Update::HomeFinal { id, text: "private".into(), copied: false });
        let report = log.report();
        assert_eq!(report.matches("Take #1").count(), 4);
        assert!(!report.contains("Take #2") && !report.contains("private"));
    }
}
