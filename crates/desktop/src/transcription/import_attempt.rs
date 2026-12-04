use local_asr::Cancellation;
use std::{io, sync::{Arc, atomic::{AtomicU8, Ordering}}};

const RECOGNIZING: u8 = 0;
const CANCELLED: u8 = 1;
const PUBLISHING: u8 = 2;

/// One import's cancellation and publication share a decision point before any result is written.
#[derive(Clone, Debug, Default)]
pub struct ImportAttempt {
    phase: Arc<AtomicU8>,
    pub(super) recognition: Cancellation,
}

impl ImportAttempt {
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
            .map(|_| ())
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
