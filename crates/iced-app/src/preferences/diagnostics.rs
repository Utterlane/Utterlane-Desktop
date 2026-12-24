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
            Update::HudProgress { .. }
            | Update::HudFinished(_)
            | Update::HudCaption { .. }
            | Update::HudSpeakerStarted(..)
            | Update::HudSpeakerProgress { .. }
            | Update::HudLiveSpeaker { .. } => {}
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
        log.observe(&capture(false));
        log.observe(&Update::HomeFinal { id, text: "private".into(), copied: false });
        let report = log.report();
        assert_eq!(report.matches("Take #1").count(), 3);
        assert!(!report.contains("Take #2") && !report.contains("private"));
    }
}
