use super::import_progress::{ImportAudioProgress, ImportMeter};
use super::import_recovery::ImportTiming;
use local_asr::Cancellation;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Recognizing,
    Cancelled,
    Publishing,
}

#[derive(Debug, Default)]
struct ImportControl {
    phase: Phase,
    meeting_model: Option<PathBuf>,
    meeting_generation: u64,
    /// Whole-file accepted timing held only while this import attempt is alive in the controller; it is never written for text-off jobs.
    timing: Option<ImportTiming>,
}

/// One import's cancellation and publication share a decision point before any result is written.
#[derive(Clone, Debug, Default)]
pub struct ImportAttempt {
    control: Arc<Mutex<ImportControl>>,
    audio: Arc<Mutex<ImportMeter>>,
    changed: Arc<AtomicBool>,
    pub(super) recognition: Cancellation,
}

impl ImportAttempt {
    pub fn new(total: Option<Duration>) -> Self {
        let run = Self::default();
        if let Some(total) = total {
            run.set_audio_total(total);
        }
        run
    }

    pub fn audio_progress(&self) -> ImportAudioProgress {
        self.audio.lock().expect("import meter").snapshot()
    }

    /// The attempt owns the choice before and during recognition. A late request cannot revive a cancelled import or alter one already saving.
    pub fn set_meeting_model(&self, model: Option<PathBuf>) -> bool {
        let mut control = self.control.lock().expect("import controls");
        if control.phase != Phase::Recognizing {
            return false;
        }
        if control.meeting_model != model {
            control.meeting_model = model;
            control.meeting_generation = control.meeting_generation.wrapping_add(1);
        }
        true
    }

    pub fn meeting_model(&self) -> Option<PathBuf> {
        self.control.lock().expect("import controls").meeting_model.clone()
    }

    /// Stable identity for one Meeting choice; label work from an earlier choice can never publish against a newer one.
    pub fn meeting_generation(&self) -> u64 {
        self.control.lock().expect("import controls").meeting_generation
    }

    /// True only for the model and generation that still own this file's Meeting choice.
    pub fn labels_current(&self, model: &Path, generation: u64) -> bool {
        let control = self.control.lock().expect("import controls");
        control.phase != Phase::Cancelled
            && control.meeting_generation == generation
            && control.meeting_model.as_deref() == Some(model)
    }

    /// Serialize optional-label publication with Cancel and Meeting changes. `None` means the request was superseded or cancelled before publication.
    pub fn publish_import_labels<T>(
        &self,
        model: &Path,
        generation: u64,
        publish: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let control = self.control.lock().expect("import controls");
        if control.phase == Phase::Cancelled
            || control.meeting_generation != generation
            || control.meeting_model.as_deref() != Some(model)
        {
            return Ok(None);
        }
        publish().map(Some)
    }

    /// True when the worker retained an accepted-word clock in bounded memory that covers the whole plain transcript.
    pub fn has_bound_clock(&self, plain: &str) -> bool {
        self.control.lock().expect("import controls").timing.as_ref().is_some_and(|timing| timing.binds(plain))
    }

    pub(super) fn store_timing(&self, timing: Option<ImportTiming>) {
        self.control.lock().expect("import controls").timing = timing;
    }

    pub(super) fn timing(&self) -> Option<ImportTiming> {
        self.control.lock().expect("import controls").timing.clone()
    }

    pub fn take_progress_changed(&self) -> bool {
        self.take_progress_changed_at(Instant::now())
    }

    fn take_progress_changed_at(&self, now: Instant) -> bool {
        let changed = self.changed.swap(false, Ordering::AcqRel);
        let expired = self.audio.lock().expect("import meter").take_expired(now);
        changed || expired
    }

    pub fn pause_progress(&self, paused: bool) {
        self.update_audio(|audio| audio.pause(paused));
    }

    pub fn reset_rate(&self) {
        self.update_audio(ImportMeter::reset_rate);
    }

    pub(super) fn set_audio_total(&self, total: Duration) {
        self.update_audio(|audio| audio.set_total(total));
    }

    pub(super) fn report_decode_start(&self, processed: Duration) {
        self.update_audio(|audio| audio.start_decode(processed, Instant::now()));
    }

    pub(super) fn report_audio(&self, duration: Duration) {
        self.update_audio(|audio| audio.observe(duration, Instant::now()));
    }

    pub(super) fn reset_audio(&self) {
        self.update_audio(ImportMeter::reset);
    }

    pub(super) fn finish_audio(&self) {
        self.update_audio(ImportMeter::finish);
    }

    fn update_audio(&self, update: impl FnOnce(&mut ImportMeter)) {
        let mut audio = self.audio.lock().expect("import meter");
        let old = audio.snapshot();
        update(&mut audio);
        if audio.snapshot() != old {
            self.changed.store(true, Ordering::Release);
        }
    }

    pub fn cancel(&self) {
        {
            let mut control = self.control.lock().expect("import controls");
            if control.phase != Phase::Recognizing {
                return;
            }
            control.phase = Phase::Cancelled;
        }
        self.recognition.cancel();
    }

    pub fn cancelled(&self) -> bool {
        self.control.lock().expect("import controls").phase == Phase::Cancelled
    }

    pub fn publishing(&self) -> bool {
        self.control.lock().expect("import controls").phase == Phase::Publishing
    }

    pub fn shutdown(&self) {
        self.recognition.cancel();
    }

    pub(super) fn begin_publication(&self) -> io::Result<()> {
        let mut control = self.control.lock().expect("import controls");
        if control.phase != Phase::Recognizing {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "This import was cancelled before saving its result."));
        }
        control.phase = Phase::Publishing;
        self.changed.store(true, Ordering::Release);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn import_cancel_and_publication_have_one_winner() {
        let cancelled = ImportAttempt::default();
        cancelled.cancel();
        assert_eq!(cancelled.begin_publication().unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(cancelled.cancelled());
        assert!(cancelled.recognition.check().is_err());

        let saving = ImportAttempt::default();
        saving.begin_publication().unwrap();
        saving.cancel();
        assert!(saving.publishing());
        assert!(!saving.cancelled());
        assert!(saving.recognition.check().is_ok());
    }

    #[test]
    fn meeting_changes_leave_recognition_running_and_cannot_cross_the_result_boundary() {
        let run = ImportAttempt::default();
        assert!(run.set_meeting_model(Some(Path::new("speaker.gguf").to_owned())));
        assert!(run.set_meeting_model(None));
        assert!(run.recognition.check().is_ok());
        assert_eq!(run.meeting_model(), None);
        run.begin_publication().unwrap();
        assert!(!run.set_meeting_model(Some(Path::new("late.gguf").to_owned())));
        assert_eq!(run.meeting_model(), None);

        let cancelled = ImportAttempt::default();
        cancelled.cancel();
        assert!(!cancelled.set_meeting_model(Some(Path::new("speaker.gguf").to_owned())));
    }

    #[test]
    fn expiry_change_notification_is_one_shot_and_rearms_after_fresh_progress() {
        let start = Instant::now();
        let run = ImportAttempt::new(Some(Duration::from_secs(48)));
        run.update_audio(|meter| {
            meter.observe(Duration::from_secs(12), start);
            meter.observe(Duration::from_secs(24), start + Duration::from_secs(3));
        });
        let deadline = start + Duration::from_secs(3) + crate::finalization::ESTIMATE_STALE_AFTER;
        assert!(run.take_progress_changed_at(start + Duration::from_secs(3)));
        assert!(!run.take_progress_changed_at(deadline - Duration::from_nanos(1)));
        assert!(run.take_progress_changed_at(deadline));
        assert!(!run.take_progress_changed_at(deadline + Duration::from_secs(1)));
        run.update_audio(|meter| {
            meter.observe(Duration::from_secs(30), deadline + Duration::from_secs(2));
        });
        assert!(run.take_progress_changed_at(deadline + Duration::from_secs(2)));
        assert!(!run.take_progress_changed_at(deadline + Duration::from_secs(3)));
        assert!(run.take_progress_changed_at(deadline + Duration::from_secs(2) + crate::finalization::ESTIMATE_STALE_AFTER));
        run.pause_progress(true);
        assert!(run.take_progress_changed_at(deadline + Duration::from_secs(20)));
        assert!(!run.take_progress_changed_at(deadline + Duration::from_secs(21)));
    }

    #[test]
    fn stale_label_publication_is_rejected_without_touching_the_new_choice() {
        let run = ImportAttempt::default();
        let model = Path::new("speaker.gguf");
        assert!(run.set_meeting_model(Some(model.to_owned())));
        let generation = run.meeting_generation();
        assert!(run.labels_current(model, generation));
        assert!(run.set_meeting_model(None));
        assert!(!run.labels_current(model, generation));
        let mut published = false;
        assert!(
            run.publish_import_labels(model, generation, || {
                published = true;
                Ok(())
            }).unwrap()
            .is_none(),
            "turning Meeting off before the label pass must discard its publication"
        );
        assert!(!published);
        assert!(!run.cancelled());
        assert!(run.recognition.check().is_ok());

        assert!(run.set_meeting_model(Some(model.to_owned())));
        let newer = run.meeting_generation();
        assert_ne!(generation, newer);
        assert!(run.publish_import_labels(model, newer, || Ok("current")).unwrap() == Some("current"));
        assert!(run.publish_import_labels(model, generation, || Ok("stale")).unwrap().is_none());
    }
}
