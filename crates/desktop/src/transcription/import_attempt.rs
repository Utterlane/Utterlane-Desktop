use super::import_progress::{ImportAudioProgress, ImportMeter};
use local_asr::Cancellation;
use std::{
    io,
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU8, Ordering}},
    time::{Duration, Instant},
};

const RECOGNIZING: u8 = 0;
const CANCELLED: u8 = 1;
const PUBLISHING: u8 = 2;

/// One import's cancellation and publication share a decision point before any result is written.
#[derive(Clone, Debug, Default)]
pub struct ImportAttempt {
    phase: Arc<AtomicU8>,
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
        if self.phase.compare_exchange(RECOGNIZING, CANCELLED, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            self.recognition.cancel();
        }
    }

    pub fn cancelled(&self) -> bool {
        self.phase.load(Ordering::Acquire) == CANCELLED
    }

    pub fn publishing(&self) -> bool {
        self.phase.load(Ordering::Acquire) == PUBLISHING
    }

    pub fn shutdown(&self) {
        self.recognition.cancel();
    }

    pub(super) fn begin_publication(&self) -> io::Result<()> {
        self.phase.compare_exchange(RECOGNIZING, PUBLISHING, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| self.changed.store(true, Ordering::Release))
            .map_err(|_| io::Error::new(io::ErrorKind::Interrupted, "This import was cancelled before saving its result."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
