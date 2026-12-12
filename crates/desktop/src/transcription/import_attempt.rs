use super::import_progress::{ImportAudioProgress, ImportMeter};
use local_asr::Cancellation;
use std::{
    io,
    path::PathBuf,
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
        control.meeting_model = model;
        true
    }

    pub fn meeting_model(&self) -> Option<PathBuf> {
        self.control.lock().expect("import controls").meeting_model.clone()
    }

    pub fn take_progress_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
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
}
