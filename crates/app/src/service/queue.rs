use std::collections::VecDeque;
#[cfg(any(test, feature = "workspace-ui"))]
use std::time::Duration;
#[cfg(any(test, feature = "workspace-ui"))]
use utterlane_desktop::transcription::ImportAudioProgress;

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
}
