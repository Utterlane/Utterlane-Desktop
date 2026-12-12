use std::{collections::{BTreeMap, VecDeque}, path::PathBuf, time::Duration};
use utterlane_desktop::transcription::ImportAttempt;
#[cfg(any(test, feature = "workspace-ui"))]
use utterlane_desktop::transcription::ImportAudioProgress;

/// The controller owns per-file choices before any worker is admitted. Starting recognition transfers that same attempt.
#[derive(Default)]
pub(super) struct PendingImports(BTreeMap<String, ImportAttempt>);

impl PendingImports {
    pub(super) fn enqueue(&mut self, id: String, audio_duration: Option<Duration>, meeting_model: Option<PathBuf>) {
        self.0.entry(id).or_insert_with(|| {
            let attempt = ImportAttempt::new(audio_duration);
            attempt.set_meeting_model(meeting_model);
            attempt
        });
    }

    pub(super) fn start(&mut self, id: &str) -> Option<ImportAttempt> {
        self.0.remove(id)
    }

    pub(super) fn cancel(&mut self, id: &str) {
        if let Some(attempt) = self.0.remove(id) {
            attempt.cancel();
        }
    }
}

#[cfg(any(test, feature = "workspace-ui"))]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportQueue {
    pub jobs: Vec<ActiveImport>,
    pub eta: Option<Duration>,
}

#[cfg(any(test, feature = "workspace-ui"))]
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveImport {
    pub id: String,
    pub title: String,
    pub stage: ImportStage,
    pub audio: ImportAudioProgress,
}

#[cfg(any(test, feature = "workspace-ui"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportStage {
    Queued,
    AwaitingLive,
    Decoding,
    Yielding,
    Finishing,
    Saving,
    Cancelling,
}

#[cfg(any(test, feature = "workspace-ui"))]
impl ImportStage {
    pub(super) fn running(cancelled: bool, publishing: bool, decoded: bool, paused: bool) -> Self {
        if cancelled {
            Self::Cancelling
        } else if publishing {
            Self::Saving
        } else if decoded {
            Self::Finishing
        } else if paused {
            Self::Yielding
        } else {
            Self::Decoding
        }
    }

    pub fn can_cancel(self) -> bool {
        !matches!(self, Self::Saving | Self::Cancelling)
    }
}

pub(super) fn next_job(
    waiting: &mut VecDeque<String>,
    live_busy: bool,
    limit: usize,
    active: usize,
    foreground_running: bool,
    is_live: impl Fn(&str) -> bool,
) -> Option<String> {
    if !foreground_running && let Some(position) = waiting.iter().position(|id| is_live(id)) {
        return waiting.remove(position);
    }
    if live_busy || foreground_running || active >= limit {
        return None;
    }
    waiting.pop_front()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_final_preempts_parallel_import_admission() {
        let mut waiting = VecDeque::from(["file-a".into(), "live".into(), "file-b".into()]);
        let live = |id: &str| id == "live";
        assert_eq!(next_job(&mut waiting, true, 2, 1, false, live).as_deref(), Some("live"));
        assert_eq!(next_job(&mut waiting, true, 2, 1, true, live), None);
        assert_eq!(next_job(&mut waiting, false, 1, 1, false, live), None);
        assert_eq!(next_job(&mut waiting, false, 2, 1, false, live).as_deref(), Some("file-a"));
        assert_eq!(next_job(&mut waiting, false, 2, 2, false, live), None);
        assert_eq!(next_job(&mut waiting, false, 2, 0, false, live).as_deref(), Some("file-b"));
    }

    #[test]
    fn decoded_audio_still_has_a_cancellable_finishing_stage_before_publication() {
        let finishing = ImportStage::running(false, false, true, true);
        assert_eq!(finishing, ImportStage::Finishing);
        assert!(finishing.can_cancel());
        let saving = ImportStage::running(false, true, true, true);
        assert_eq!(saving, ImportStage::Saving);
        assert!(!saving.can_cancel());
        let cancelling = ImportStage::running(true, false, true, false);
        assert_eq!(cancelling, ImportStage::Cancelling);
        assert!(!cancelling.can_cancel());
    }

    #[test]
    fn meeting_choice_follows_only_its_file_from_queue_admission_into_the_worker() {
        let mut waiting = VecDeque::from(["first".into(), "second".into(), "elsewhere".into()]);
        let mut pending = PendingImports::default();
        pending.enqueue("first".into(), Some(Duration::from_secs(30)), Some("speaker.gguf".into()));
        pending.enqueue("second".into(), None, None);
        pending.enqueue("elsewhere".into(), None, Some("another.gguf".into()));
        let first = next_job(&mut waiting, false, 1, 0, false, |_| false).unwrap();
        let running = pending.start(&first).unwrap();
        assert_eq!(running.meeting_model(), Some("speaker.gguf".into()));
        let controller = running.clone();
        assert!(controller.set_meeting_model(None));
        assert_eq!(running.meeting_model(), None);
        assert_eq!(running.audio_progress().total, Some(Duration::from_secs(30)));
        pending.cancel("elsewhere");
        assert!(pending.start("elsewhere").is_none());
        let second = pending.start("second").unwrap();
        assert_eq!(second.meeting_model(), None);
        assert!(second.set_meeting_model(Some("second.gguf".into())));
        assert_eq!(second.meeting_model(), Some("second.gguf".into()));
        assert_eq!(running.meeting_model(), None);
        assert!(!second.cancelled());
    }
}
