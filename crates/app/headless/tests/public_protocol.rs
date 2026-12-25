//! Compile as an external client against the default library, where the Iced protocol is not selected.
#![cfg(not(feature = "workspace-ui"))]

use utterlane_app_controller_tests::service::{
    Update, WritingStatistics, capture_preferences::CapturePreference,
};

#[test]
fn standalone_hosts_can_still_match_the_public_protocol_exhaustively() {
    fn can_start(update: Update) -> bool {
        match update {
            Update::Capture {
                mode: _,
                can_edit_notes: _,
                active,
                can_start,
                status: _,
            } => can_start && !active,
            Update::OverlapChoices(_)
            | Update::Ready
            | Update::Guide
            | Update::Live(..)
            | Update::HudLive(..)
            | Update::Meter { .. }
            | Update::HourlyReminder(_)
            | Update::CapturePreferences(_)
            | Update::RetentionPolicy(_)
            | Update::RetentionPolicySaved { .. }
            | Update::HomeFinal { .. }
            | Update::HistoryPage { .. }
            | Update::Statistics(_)
            | Update::HistoryAudio { id: _, tracks: _ }
            | Update::QueuedDetail { id: _, title: _, info: _, text: _, .. }
            | Update::SpeakerLabels { .. }
            | Update::HistoryChanged { .. }
            | Update::PickedTranscript { .. }
            | Update::NotesSettings(_)
            | Update::Notice(_)
            | Update::Options { .. }
            | Update::Inputs(_)
            | Update::ShowHud
            | Update::ClearDraft(..)
            | Update::Catalog { .. }
            | Update::Detail { id: _, title: _, info: _, text: _ }
            | Update::Recovery {
                id: _, title: _, info: _, text: _, loss: _, can_transcribe: _, busy: _, deferred: _,
            }
            | Update::CaptureInterrupted(_)
            | Update::CapturePreservationChecked(..)
            | Update::CaptureRecoveryUnavailable(_)
            | Update::CaptureRouteLost
            | Update::UpdateReadiness(_)
            | Update::EngineSummary(_)
            | Update::EngineInstallFinished { .. }
            | Update::Quit => false,
        }
    }
    assert!(can_start(Update::Capture {
        mode: "Dictation".into(),
        can_edit_notes: false,
        active: false,
        can_start: true,
        status: String::new(),
    }));
    let stats = WritingStatistics {
        live_takes: 0,
        imports: 0,
        writing_takes: 0,
        writing_words: 0,
        timed_words: 0,
        recorded_seconds: 0.0,
        unavailable: 0,
    };
    assert!(!can_start(Update::Statistics(stats)));
    fn affects_language(value: CapturePreference) -> bool {
        match value {
            CapturePreference::Language(_) => true,
            CapturePreference::Route { .. }
            | CapturePreference::LectureTranscript(_)
            | CapturePreference::LectureAudioTracks(_)
            | CapturePreference::MeetingSpeakerLabels(_) => false,
        }
    }
    assert!(affects_language(CapturePreference::Language(None)));
}
