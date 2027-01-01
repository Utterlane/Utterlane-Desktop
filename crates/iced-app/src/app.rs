use crate::{launch, models, preferences, surfaces, workspace};
use iced::futures::channel::mpsc as async_mpsc;
use iced::{Element, Point, Size, Subscription, Task, Theme, keyboard, window};
use platform_actions::{Activation, Intent, PlatformActions, PlatformEvent, PointerAnchor, Shortcut};
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use utterlane_controller::service::{self, CaptureOrigin, HistoryDeleteScope, HistoryFilter, HistoryPinTarget, ImportQueue, ImportStage, NoteResult, RecordingSetup, Request, Row, TranscriptVersion, Update};
use utterlane_desktop::{app_data::AppData, notes::Destination};
use workspace::{Action, Page};
use crate::update_center::{
    AppLaunchInfo, CardStatus, UpdateCenter, UpdateComponent, UpdateEffect, UpdateUserAction,
    UpdateView,
};
mod discard;

const RECORDING_SETUP_CANCEL: &str = "recording-setup-cancel";
const RECORDING_SETUP_OPEN: &str = "recording-setup-open";
const RECORDING_SETUP_SCOPE: &str = "recording-setup-controls";
const QUIT_CANCEL: &str = "quit-cancel";
const QUIT_CONFIRM: &str = "quit-confirm";
const RECENTS_WIDTH: u32 = 416;
const RECENTS_HEIGHT: u32 = 340;

struct RecordingSetupDialog {
    id: window::Id,
    issue: RecordingSetup,
    origin: CaptureOrigin,
}

struct ImportOptionsDialog {
    id: window::Id,
    paths: Vec<PathBuf>,
    speakers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeleteDialogStage {
    Choices,
    Confirm(HistoryDeleteScope),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeleteDialog {
    pub id: String,
    pub transcript_id: String,
    pub transcript_count: usize,
    pub choices: Vec<HistoryDeleteScope>,
    pub stage: DeleteDialogStage,
}

pub(crate) fn delete_scope_label(scope: HistoryDeleteScope, transcript_count: usize) -> String {
    match scope {
        HistoryDeleteScope::Audio => "Delete audio recording".into(),
        HistoryDeleteScope::Transcript => "Delete this transcript".into(),
        HistoryDeleteScope::AllTranscripts => {
            format!("Delete all linked transcripts ({transcript_count})")
        }
        HistoryDeleteScope::AudioAndTranscript => "Delete audio and this transcript".into(),
        HistoryDeleteScope::AudioAndAllTranscripts => {
            format!("Delete audio and all linked transcripts ({transcript_count})")
        }
    }
}

pub(crate) fn delete_scope_choice_id(scope: HistoryDeleteScope) -> &'static str {
    match scope {
        HistoryDeleteScope::Audio => "delete-choice-audio",
        HistoryDeleteScope::Transcript => "delete-choice-transcript",
        HistoryDeleteScope::AllTranscripts => "delete-choice-all-transcripts",
        HistoryDeleteScope::AudioAndTranscript => "delete-choice-audio-transcript",
        HistoryDeleteScope::AudioAndAllTranscripts => "delete-choice-audio-all-transcripts",
    }
}

fn import_options_request(dialog: &ImportOptionsDialog, speaker_model: Option<&PathBuf>) -> Option<Request> {
    if dialog.speakers && speaker_model.is_none() {
        return None;
    }
    Some(Request::ImportWithOptions {
        paths: dialog.paths.clone(),
        speaker_model: if dialog.speakers { speaker_model.cloned() } else { None },
    })
}

pub(crate) mod hud;
#[cfg(target_os = "linux")]
mod gnome_hud;
#[cfg(target_os = "macos")]
mod mac_hud;
mod reminders;
mod original;
pub(crate) mod playback;
pub(crate) mod detail_audio;
#[cfg(test)]
mod manual_label_tests;

#[cfg(test)]
mod notes_tests {
    use super::*;
    use utterlane_desktop::notes::DeliveryState;

    #[test]
    fn late_note_updates_leave_the_selected_result_and_its_entry_intact() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let row = |id: &str, state| NoteResult {
            id: id.into(), title: "Notes".into(), destination: Some(format!("{id}.md").into()),
            state, can_retry: true, has_staged_entry: true, busy: false, issue: None,
        };
        let old = "take-notes-old";
        let selected = "take-notes-selected";
        let _ = app.update(Message::SessionResults(true));
        let _ = app.service_event(Update::NotesResults(vec![
            row(old, DeliveryState::Pending), row(selected, DeliveryState::Uncertain),
        ]));
        let _ = app.update(Message::OpenNote(old.into()));
        let old_request = app.sequence;
        let _ = app.update(Message::OpenNote(selected.into()));
        let _ = app.service_event(Update::NoteDetail {
            id: selected.into(), request_id: app.sequence, entry: Ok("Selected entry".into()),
        });
        let _ = app.service_event(Update::NotesResults(vec![
            row(old, DeliveryState::Confirmed), row(selected, DeliveryState::Uncertain),
        ]));
        // Audio can expire independently of the text. Notes availability is governed by the Notes catalog.
        let _ = app.service_event(Update::HistoryChanged { id: selected.into() });
        let _ = app.service_event(Update::NoteDetail {
            id: old.into(), request_id: old_request, entry: Ok("Old entry".into()),
        });
        assert_eq!(app.note_detail, Some((selected.into(), "Selected entry".into())));
        assert!(app.notes_results.iter().any(|note| note.id == selected && note.state == DeliveryState::Uncertain));
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn idle_workspace_has_no_periodic_ui_subscription() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        assert_eq!(app.subscriptions().units(), 4, "only window, theme and input events are needed while idle");
    }

    #[test]
    fn progress_style_change_requests_immediate_hud_sync_without_adding_a_subscription() {
        let directory = tempfile::tempdir().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(directory.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        });
        app.hud = Some(iced::window::Id::unique());
        app.hud_state.ready = true;
        let subscriptions = app.subscriptions().units();
        let task = app.update(Message::Preferences(
            crate::preferences::Message::ProgressBarStyle(
                crate::progress::ProgressBarStyle::Simplified,
            ),
        ));
        assert_eq!(
            app.prefs.progress_bar_style(),
            crate::progress::ProgressBarStyle::Simplified
        );
        assert!(
            task.units() > 0,
            "a progress-bar style change must immediately synchronize the HUD"
        );
        assert_eq!(
            app.subscriptions().units(),
            subscriptions,
            "immediate HUD synchronization must not add a periodic subscription"
        );
    }

    #[test]
    fn meeting_activity_and_provisional_labels_use_a_separate_live_line_in_both_themes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        app.hud = Some(iced::window::Id::unique());
        let capture = |active| Update::Capture {
            mode: "Meeting".into(), active, can_stop: active, can_start: !active, ready_to_capture: !active,
            can_edit_notes: !active, status: String::new(),
        };
        for dark in [false, true] {
            app.system_dark = dark;
            let _ = app.service_event(capture(true));
            let _ = app.service_event(Update::HudLive(String::new(), String::new()));
            let activity = "Speaking: Speaker 2";
            let _ = app.service_event(Update::HudSpeakerCaption(Some(activity.into())));
            let home = crate::surfaces::main_body(&app, iced::widget::space().into());
            assert!(crate::surfaces::surface_words(home).iter().any(|text| text == activity));
            assert!(crate::surfaces::surface_words(hud::view(&app)).iter().any(|text| text == activity));

            let _ = app.service_event(Update::HudLive("Current plain caption".into(), "Listening".into()));
            let provisional = "Speaking: Speaker 2 · Provisional Speaker 1: earlier";
            let _ = app.service_event(Update::HudSpeakerCaption(Some(provisional.into())));
            let widgets = crate::surfaces::surface_words(hud::view(&app));
            assert!(widgets.iter().any(|text| text == "Current plain caption"), "{widgets:?}");
            assert!(widgets.iter().any(|text| text == provisional), "{widgets:?}");
            let home = crate::surfaces::main_body(&app, iced::widget::space().into());
            assert!(crate::surfaces::surface_words(home).iter().any(|text| text == provisional));

            let _ = app.service_event(capture(false));
            let widgets = crate::surfaces::surface_words(hud::view(&app));
            assert!(!widgets.iter().any(|text| text == provisional));
        }
    }

    #[test]
    fn recording_clock_follows_live_input_across_stop_and_restart() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let capture = |active, can_stop| Update::Capture {
            mode: "Dictation".into(), active, can_stop, can_start: !can_stop, ready_to_capture: !can_stop,
            can_edit_notes: !can_stop, status: String::new(),
        };
        let _ = app.service_event(capture(false, true));
        assert!(app.recording_started.is_none(), "opening the device does not count");
        let _ = app.service_event(capture(true, true));
        let start = app.recording_started.unwrap();
        let _ = app.service_event(capture(true, true));
        assert_eq!(app.recording_started, Some(start), "ordinary Stop still captures its tail");
        let _ = app.service_event(capture(false, false));
        assert!(app.recording_started.is_none(), "finalization does not count");
        let _ = app.service_event(capture(true, true));
        assert!(app.recording_started.unwrap() >= start);
    }

    #[test]
    fn capture_opening_shows_status_and_stop_on_home_and_hud_without_active_recording_chrome() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        app.hud = Some(iced::window::Id::unique());
        app.levels = vec![100; 64];
        let opening = "Opening sources; awaiting first saved audio block";
        let _ = app.service_event(Update::CaptureGeneration(Some(11)));
        let _ = app.service_event(Update::Capture {
            mode: "Dictation".into(),
            active: false,
            can_stop: true,
            can_start: false,
            ready_to_capture: false,
            can_edit_notes: false,
            status: opening.into(),
        });
        for dark in [false, true] {
            app.system_dark = dark;
            let home = surfaces::surface_words(workspace::page(&app.workspace, dark).map(Message::Workspace));
            assert!(home.iter().any(|text| text == opening), "Home status missing: {home:?}");
            assert!(home.iter().any(|text| text == "Stop recording"), "Home Stop missing: {home:?}");
            assert!(!home.iter().any(|text| text == "Listening…"), "Home claimed listening: {home:?}");
            let hud = surfaces::surface_words(hud::view(&app));
            assert!(hud.iter().any(|text| text == opening), "HUD status missing: {hud:?}");
            assert!(
                !hud.iter().any(|text| text == "Recording" || text.starts_with("Recording ·")),
                "HUD claimed recording before input: {hud:?}"
            );
        }
        assert!(app.hud_has_output(), "the opening status must be visible in the HUD output area");
        assert!(app.workspace.can_stop && !app.workspace.active);
        assert!(app.recording_started.is_none());
        assert!(app.recording_elapsed().is_none());
        assert!(app.hud_caption().is_none());
        let _ = app.service_event(Update::Capture {
            mode: "Dictation".into(),
            active: true,
            can_stop: true,
            can_start: false,
            ready_to_capture: false,
            can_edit_notes: false,
            status: "Recording · selected sources: Fixture mic".into(),
        });
        assert!(app.recording_started.is_some());
        assert!(app.workspace.active);
        let _ = app.service_event(Update::Capture {
            mode: "Dictation".into(),
            active: false,
            can_stop: false,
            can_start: true,
            ready_to_capture: true,
            can_edit_notes: true,
            status: "Ready to start · Fixture mic".into(),
        });
        assert!(app.recording_started.is_none());
        assert!(app.recording_elapsed().is_none());
        let home = surfaces::surface_words(workspace::page(&app.workspace, false).map(Message::Workspace));
        assert!(!home.iter().any(|text| text == opening), "closed opening state stuck on Home: {home:?}");
        let hud = surfaces::surface_words(hud::view(&app));
        assert!(!hud.iter().any(|text| text == opening), "closed opening state stuck in the HUD: {hud:?}");
    }

    #[test]
    fn degraded_capture_keeps_stop_and_shows_nonmodal_status_in_both_themes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        for dark in [false, true] {
            app.system_dark = dark;
            let _ = app.service_event(Update::HudLive(String::new(), "Transcription unavailable".into()));
            let _ = app.service_event(Update::Capture {
                mode: "Dictation".into(), active: false, can_stop: true, can_start: false, ready_to_capture: false,
                can_edit_notes: false, status: "Opening sources".into(),
            });
            assert!(app.recording_started.is_none());
            assert!(app.workspace.can_stop);
            assert!(app.recording_setup.is_none());
            let _ = app.service_event(Update::Capture {
                mode: "Dictation".into(), active: true, can_stop: true, can_start: false, ready_to_capture: false,
                can_edit_notes: false, status: "Recording · selected sources: Fixture mic".into(),
            });
            let body = surfaces::main_body(&app, iced::widget::space().into());
            assert!(surfaces::surface_words(body).iter().any(|text| text == "Transcription unavailable"));
            assert!(app.workspace.can_stop);
            assert!(app.recording_setup.is_none());
        }
    }

    #[test]
    fn start_can_offer_setup_without_claiming_recording_is_ready() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let _ = app.service_event(Update::Capture {
            mode: "Dictation".into(), active: false, can_stop: false, can_start: true, ready_to_capture: false,
            can_edit_notes: false, status: "Capture unavailable: this recorder requires explicit local storage".into(),
        });
        assert!(app.workspace.can_start);
        let body = workspace::page(&app.workspace, true).map(Message::Workspace);
        let words = surfaces::surface_words(body);
        assert!(words.iter().any(|text| text == "Start recording"));
        assert!(!words.iter().any(|text| text == "Ready to dictate."));
    }

    #[test]
    fn a_burst_wakes_the_ui_and_drains_in_order_before_disconnect() {
        use iced::futures::{StreamExt, executor::block_on};
        let (wake, signals) = async_mpsc::channel(0);
        let (send, receive) = wake_on_input("test-events", wake).unwrap();
        for value in 0..256 {
            send.send(value).unwrap();
        }
        drop(send);
        let wakes = block_on(signals.count());
        assert!(wakes > 0);
        assert!(receive.into_iter().eq(0..256));
    }

    #[test]
    fn disconnected_workspace_clears_a_partially_decoded_hud_take() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let (updates, receiver) = mpsc::channel();
        let id = String::from("take-test");
        updates.send(Update::HudCaption { id: id.clone(), caption: "Last words".into() }).unwrap();
        updates.send(Update::HudProgress {
            id,
            progress: local_asr::DecodeProgress { completed: 2, total: 4 },
            at: std::time::Instant::now(),
        }).unwrap();
        app.runtime = Some(Runtime {
            tx: mpsc::channel().0, updates: receiver, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        let _ = app.tick();
        let take = app.hud_finishing.visible(false).unwrap();
        assert_eq!(take.fraction(), Some(0.5));
        assert_eq!(take.caption, "Last words");
        drop(updates);
        let _ = app.tick();
        assert!(app.hud_finishing.visible(false).is_none());
    }

    #[test]
    fn closing_to_an_available_tray_does_not_stop_the_current_take() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let (tx, requests) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        app.workspace.can_tray = true;
        app.workspace.active = true;
        assert!(app.close(app.main).units() > 0);
        assert!(requests.try_recv().is_err(), "hiding the workspace must not send Quit");
        assert!(!app.quitting && app.workspace.active);
    }

    #[test]
    fn hud_cancel_requires_two_deliberate_clicks_and_disarms_on_timeout_leave_or_new_take() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        app.capture_generation = Some(7);
        app.workspace.can_stop = true;
        app.workspace.active = true;
        let (tx, requests) = mpsc::channel();
        let (_updates_tx, updates) = mpsc::channel();
        let (_intents_tx, intents) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates, intents,
            registration: None, platform: None, worker: None,
        });
        let idle_units = app.subscriptions().units();
        let first = std::time::Instant::now();
        let _ = app.hud_cancel_pressed_at(7, first, first);
        assert_eq!(
            app.workspace.discard_warning.as_deref(),
            Some("Click again to cancel recording within 2 s")
        );
        assert!(app.hud_cancel_armed());
        assert_eq!(
            app.subscriptions().units(),
            idle_units + 1,
            "armed cancel must arm one deadline wake so its timeout clears without another event"
        );
        assert!(requests.try_recv().is_err());
        // A second press queued before the warning was visible cannot confirm.
        let queued = first + Duration::from_millis(50);
        let _ = app.hud_cancel_pressed_at(7, queued, queued);
        assert!(requests.try_recv().is_err());
        assert!(app.hud_cancel_armed());
        let confirmed = first + Duration::from_millis(150);
        let _ = app.hud_cancel_pressed_at(7, confirmed, confirmed);
        assert!(matches!(
            requests.try_recv(),
            Ok(Request::CancelTake { generation: 7 })
        ));
        assert!(!app.hud_cancel_armed());
        assert!(app.workspace.discard_warning.is_none());
        assert_eq!(
            app.subscriptions().units(),
            idle_units,
            "confirming cancel drops the deadline wake"
        );
        // A click from a previous capture generation is ignored and clears the arm.
        let rearm = first + Duration::from_millis(200);
        let _ = app.hud_cancel_pressed_at(7, rearm, rearm);
        assert!(app.hud_cancel_armed());
        let stale = first + Duration::from_millis(300);
        let _ = app.hud_cancel_pressed_at(8, stale, stale);
        assert!(!app.hud_cancel_armed());
        assert!(app.workspace.discard_warning.is_none());
        assert!(requests.try_recv().is_err());
        // The two-second deadline clears the armed prompt and message.
        let expired = std::time::Instant::now() - Duration::from_secs(3);
        let _ = app.hud_cancel_pressed_at(7, expired, expired);
        assert!(app.hud_cancel_armed());
        let _ = app.tick();
        assert!(!app.hud_cancel_armed());
        assert!(app.workspace.discard_warning.is_none());
        // Leaving the control/HUD disarms without cancelling the take.
        let id = iced::window::Id::unique();
        app.hud = Some(id);
        app.hud_state.ready = true;
        app.hud_state.linger_until = std::time::Instant::now() - Duration::from_secs(1);
        assert_eq!(app.hud_poll_period(), Some(Duration::from_secs(3)));
        assert_eq!(app.periodic_period(), Some(Duration::from_secs(3)));
        let now = std::time::Instant::now();
        let _ = app.hud_cancel_pressed_at(7, now, now);
        assert!(app.hud_cancel_armed());
        assert_eq!(
            app.periodic_period(),
            Some(Duration::from_millis(120)),
            "an armed cancel must outrank a steady HUD poll so the 2 s timeout wakes on time"
        );
        let _ = app.hud_event(id, hud::Event::CancelHover(false));
        assert!(!app.hud_cancel_armed());
        assert_eq!(app.periodic_period(), Some(Duration::from_secs(3)));
        assert!(app.workspace.discard_warning.is_none());
        assert!(requests.try_recv().is_err());
        let expired = std::time::Instant::now() - Duration::from_secs(3);
        let _ = app.hud_cancel_pressed_at(7, expired, expired);
        assert!(app.hud_cancel_armed());
        assert_eq!(app.periodic_period(), Some(Duration::from_millis(120)));
        let _ = app.tick();
        assert!(!app.hud_cancel_armed());
        assert!(app.workspace.discard_warning.is_none());
        assert_eq!(app.periodic_period(), Some(Duration::from_secs(3)));
        // Pointer hover tint cannot leak from one take into the next generation or a stopped take.
        let _ = app.hud_event(id, hud::Event::CancelHover(true));
        assert!(app.hud_state.cancel_hover);
        let _ = app.service_event(Update::CaptureGeneration(Some(8)));
        assert!(!app.hud_state.cancel_hover);
        let _ = app.hud_event(id, hud::Event::CancelHover(true));
        let _ = app.service_event(Update::Capture {
            mode: "Dictation".into(), active: false, can_stop: false, can_start: true,
            ready_to_capture: false, can_edit_notes: false, status: "Releasing audio input.".into(),
        });
        assert!(!app.hud_state.cancel_hover);
    }

    #[test]
    fn active_take_keeps_its_start_route_label_across_live_mode_switches_until_stop() {
        use utterlane_desktop::settings::AudioRoute;
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let routes = |input: &str| vec![AudioRoute::Input(Some(input.into()))];
        let preferences = service::capture_preferences::CapturePreferences {
            routes: std::collections::BTreeMap::from([
                ("Dictation".into(), routes("Dictation mic")),
                ("Meeting".into(), routes("Meeting mic")),
            ]),
            ..Default::default()
        };
        let _ = app.service_event(Update::CapturePreferences(preferences));
        let capture = |mode: &str, active: bool, can_stop: bool| Update::Capture {
            mode: mode.into(), active, can_stop, can_start: !can_stop, ready_to_capture: !can_stop,
            can_edit_notes: !can_stop, status: String::new(),
        };
        let _ = app.service_event(capture("Dictation", true, true));
        assert_eq!(app.workspace.route_name, "Dictation mic");
        let _ = app.service_event(capture("Meeting", true, true));
        assert_eq!(
            app.workspace.route_name, "Dictation mic",
            "live mode switching must keep displaying the active take's frozen start route"
        );
        // A later preference acknowledgement during capture also leaves the active route label alone.
        let _ = app.service_event(Update::CapturePreferences(service::capture_preferences::CapturePreferences {
            routes: std::collections::BTreeMap::from([
                ("Dictation".into(), routes("New dictation mic")),
                ("Meeting".into(), routes("New meeting mic")),
            ]),
            ..Default::default()
        }));
        assert_eq!(app.workspace.route_name, "Dictation mic");
        let _ = app.service_event(capture("Meeting", false, false));
        assert_eq!(
            app.workspace.route_name, "New meeting mic",
            "stopping the take refreshes the displayed route for the current mode"
        );
    }

    #[test]
    fn hud_stop_and_hide_remain_distinct_from_cancel() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let (tx, requests) = mpsc::channel();
        let (_updates_tx, updates) = mpsc::channel();
        let (_intents_tx, intents) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates, intents,
            registration: None, platform: None, worker: None,
        });
        app.capture_generation = Some(4);
        app.workspace.can_stop = true;
        app.workspace.active = true;
        let id = iced::window::Id::unique();
        app.hud = Some(id);
        // The HUD mode menu applies non-Lecture modes live and refuses Lecture first.
        let _ = app.hud_event(id, hud::Event::Mode("Lecture"));
        assert!(requests.try_recv().is_err(), "Lecture must not be sent during capture");
        let _ = app.hud_event(id, hud::Event::Mode("Notes"));
        assert!(matches!(requests.try_recv(), Ok(Request::Mode(mode)) if mode == "Notes"));
        let now = std::time::Instant::now();
        let _ = app.hud_cancel_pressed_at(4, now, now);
        let _ = app.update(Message::HideHud);
        assert!(app.workspace.can_stop && app.workspace.active);
        assert!(!app.hud_cancel_armed());
        assert!(requests.try_recv().is_err(), "hiding controls must not stop or cancel the take");
        let _ = app.hud_cancel_pressed_at(4, now, now);
        let _ = app.update(Message::HudStop);
        assert!(matches!(requests.try_recv(), Ok(Request::Stop)));
        // A finalization state with no active take clears the armed prompt.
        let _ = app.service_event(Update::Capture {
            mode: "Dictation".into(), active: false, can_stop: false, can_start: false,
            ready_to_capture: false, can_edit_notes: false, status: "Transcribing".into(),
        });
        let _ = app.service_event(Update::CaptureGeneration(None));
        assert!(!app.hud_cancel_armed());
        assert!(app.workspace.discard_warning.is_none());
    }

    #[test]
    fn queued_discard_presses_cannot_confirm_before_the_warning() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        app.capture_generation = Some(7);
        let (tx, requests) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        let now = std::time::Instant::now();
        let _ = app.discard_pressed(7, now - Duration::from_millis(300));
        assert!(app.workspace.discard_warning.is_some());
        let _ = app.discard_pressed(7, now - Duration::from_millis(100));
        assert!(requests.try_recv().is_err(), "presses queued before the warning must not discard");
        assert!(app.workspace.discard_warning.is_some());
    }

    #[test]
    fn sidebar_quit_requires_confirmation() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let (tx, requests) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        let _ = app.workspace_action(Action::Quit);
        let dialog = app.quit_dialog.unwrap();
        assert!(requests.try_recv().is_err());
        let _ = app.update(Message::Escape(dialog, std::time::Instant::now()));
        assert!(app.quit_dialog.is_none());
        let _ = app.workspace_action(Action::Quit);
        let _ = app.update(Message::ConfirmQuit(app.quit_dialog.unwrap()));
        assert!(matches!(requests.try_recv(), Ok(Request::Quit)));
        assert!(app.quitting && app.quit_dialog.is_none());
    }

    #[test]
    fn tray_quit_cancellation_keeps_the_take_running() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let (tx, requests) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        app.workspace.active = true;
        app.capture_generation = Some(7);
        for escape in [true, false] {
            let _ = app.platform_event(PlatformEvent::Action(Intent::Quit));
            let dialog = app.quit_dialog.expect("tray Quit must open the confirmation");
            assert!(requests.try_recv().is_err());
            if escape {
                let _ = app.update(Message::Escape(dialog, Instant::now()));
            } else {
                let _ = app.update(Message::Close(dialog));
            }
            assert!(app.quit_dialog.is_none());
            assert!(!app.quitting && app.workspace.active);
            assert_eq!(app.capture_generation, Some(7));
            assert!(requests.try_recv().is_err());
        }
    }

    #[test]
    fn repeated_quit_intents_share_one_confirmation_and_shutdown_request() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let (tx, requests) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        let _ = app.workspace_action(Action::Quit);
        let dialog = app.quit_dialog.unwrap();
        let _ = app.platform_event(PlatformEvent::Action(Intent::Quit));
        assert_eq!(app.quit_dialog, Some(dialog));
        assert!(requests.try_recv().is_err());
        let _ = app.update(Message::ConfirmQuit(dialog));
        assert!(app.quitting);
        assert!(app.quit_dialog.is_none());
        assert!(matches!(requests.try_recv(), Ok(Request::Quit)));
        let _ = app.update(Message::ConfirmQuit(dialog));
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn no_tray_window_close_stays_on_the_graceful_path() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let (tx, requests) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        app.workspace.active = true;
        let _ = app.update(Message::Close(app.main));
        assert!(app.quitting && app.quit_dialog.is_none());
        assert!(matches!(requests.try_recv(), Ok(Request::Quit)));
    }

    #[test]
    fn reopening_settings_preserves_the_original_invoker_until_navigation() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        app.runtime = Some(Runtime {
            tx: mpsc::channel().0, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        let _ = app.workspace_action(Action::Settings);
        let window = app.settings.unwrap();
        let _ = app.workspace_action(Action::SettingsSection("Models", "later-invoker"));
        assert_eq!(app.settings, Some(window));
        assert_eq!(app.settings_invoker.as_ref().unwrap().target.control, workspace::SETTINGS_BUTTON_ID);
        let _ = app.workspace_action(Action::Navigate(Page::History));
        let _ = app.workspace_action(Action::Navigate(Page::Home));
        assert!(app.settings_invoker.is_none(), "leaving and returning to a page cannot revalidate an old invoker");
    }

    #[test]
    fn tray_settings_reaches_the_same_surface_and_window_as_the_workspace_command() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        app.runtime = Some(Runtime {
            tx: mpsc::channel().0, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        let _ = app.platform_event(PlatformEvent::Action(Intent::Settings));
        let window = app.settings.expect("the tray Settings command must open the settings surface");
        assert_eq!(
            app.settings_invoker.as_ref().expect("Settings opens with its in-app invoker").target.control,
            workspace::SETTINGS_BUTTON_ID,
            "the tray entry must open the same surface the in-app control opens"
        );
        // A repeated tray command reuses that window instead of creating a duplicate surface.
        let _ = app.platform_event(PlatformEvent::Action(Intent::Settings));
        assert_eq!(app.settings, Some(window));
        // The in-app command still reaches the same window.
        let _ = app.workspace_action(Action::Settings);
        assert_eq!(app.settings, Some(window));
    }

    #[test]
    fn tray_settings_keeps_a_tucked_workspace_and_an_active_take_untouched() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let (tx, requests) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: None,
        });
        app.workspace.active = true;
        app.capture_generation = Some(7);
        app.main_hidden = true;
        let page = app.workspace.page;
        let _ = app.platform_event(PlatformEvent::Action(Intent::Settings));
        assert!(app.settings.is_some(), "the surface must still open");
        assert!(app.workspace.active, "opening Settings cannot stop a take");
        assert_eq!(app.capture_generation, Some(7));
        assert!(app.main_hidden, "opening Settings must not restore the workspace");
        assert_eq!(app.workspace.page, page);
        assert!(
            requests.try_recv().is_err(),
            "the tray entry must not send a recording or navigation command"
        );
    }

    #[test]
    fn quit_exits_even_if_the_service_ends_without_its_final_event() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        assert!(app.runtime.is_none());
        let (tx, requests) = mpsc::channel();
        let worker = thread::spawn(move || assert!(matches!(requests.recv(), Ok(Request::Quit))));
        app.runtime = Some(Runtime {
            tx, updates: mpsc::channel().1, intents: mpsc::channel().1,
            registration: None, platform: None, worker: Some(worker),
        });
        let _ = app.quit(false);
        let worker = app.runtime.as_ref().unwrap().worker.as_ref().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !worker.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(app.tick().units() > 0, "Quit must still dispatch an Iced exit task");
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let options = launch::Options::parse(raw_args.iter().cloned())?;
    if options.help {
        println!("utterlane [--data-dir DIR] [--startup] [--no-tray] [--no-shortcuts]");
        return Ok(());
    }
    local_asr::resident::enable();
    iced::daemon(move || App::boot_with_args(&options, raw_args.clone()), App::update, App::view)
        .title(App::title)
        .subscription(App::subscriptions)
        .theme(|app: &App, id| if app.hud == Some(id) { hud::theme(app.dark()) } else { app.theme() })
        .scale_factor(|app, id| {
            if app.hud == Some(id) {
                app.hud_scale()
            } else {
                1.0
            }
        })
        .run()?;
    Ok(())
}

/// The controller owns the sole workspace lock. A second launch that cannot acquire it must not register shortcuts or touch the microphone.
struct Runtime {
    tx: Sender<Request>,
    updates: Receiver<Update>,
    intents: Receiver<PlatformEvent>,
    registration: Option<(platform_actions::Options, Sender<PlatformEvent>)>,
    platform: Option<PlatformActions>,
    worker: Option<JoinHandle<()>>,
}

impl Runtime {
    fn open(data: AppData, options: &launch::Options) -> io::Result<(Self, Task<Message>)> {
        let (tx, rx) = mpsc::channel();
        let (wake, wakes) = async_mpsc::channel(0);
        let (out, updates) = wake_on_input("workspace-events", wake.clone())?;
        let (send_intent, intents) = wake_on_input("desktop-events", wake)?;
        let sender = tx.clone();
        let worker = thread::Builder::new()
            .name("utterlane-workspace".into())
            .spawn(move || service::run(data, rx, sender, out))?;
        let registration = (options.tray || options.shortcuts).then_some((
            platform_actions::Options {
                tray: options.tray,
                shortcuts: options.shortcuts,
            },
            send_intent,
        ));
        Ok((Self {
            tx,
            updates,
            intents,
            registration,
            platform: None,
            worker: Some(worker),
        }, Task::run(wakes, |()| Message::Tick)))
    }
}

/// Keep the service and platform's synchronous APIs. A blocked forwarder costs no periodic wake, and its single pending signal can cover a whole burst.
fn wake_on_input<T: Send + 'static>(
    name: &str,
    mut wake: async_mpsc::Sender<()>,
) -> io::Result<(Sender<T>, Receiver<T>)> {
    let (input, source) = mpsc::channel();
    let (output, destination) = mpsc::channel();
    thread::Builder::new().name(name.into()).stack_size(128 * 1024).spawn(move || {
        for event in source {
            if output.send(event).is_err() || wake.try_send(()).is_err_and(|e| e.is_disconnected()) {
                return;
            }
        }
        // On service shutdown, observe channel closure after its last update, even if no Quit event was sent.
        drop(output);
        let _ = wake.try_send(());
    })?;
    Ok((input, destination))
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.tx.send(Request::Quit);
        if let Some(platform) = self.platform.take() {
            let _ = platform.stop();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    RecordingClock,
    Tick,
    MainOpened(launch::Options),
    InsertionFinished(String, String, platform_actions::Insertion),
    SpeakerRestored(Result<Option<PathBuf>, String>),
    Idle,
    Theme(iced::theme::Mode),
    Resize(window::Id, Size),
    Close(window::Id),
    ConfirmQuit(window::Id),
    HudSettings,
    Escape(window::Id, std::time::Instant),
    Key(window::Id, keyboard::Key, keyboard::Modifiers, std::time::Instant),
    Workspace(Action),
    Preferences(preferences::Message),
    OpenRecordingSetup,
    ImportFolder,
    ImportPathsPicked(Option<Vec<PathBuf>>),
    ImportOptionsSpeakers(bool),
    ImportOptionsCancel(window::Id),
    ImportOptionsConfirm(window::Id),
    SetImportMeeting { id: String, enabled: bool },
    Search(Option<window::Id>, String),
    More(bool),
    OlderRecents(window::Id),
    RecentsScrolled(window::Id, bool),
    RecentsAdvanced(window::Id, Option<bool>),
    Filter(HistoryFilter),
    Recent(Option<window::Id>, String),
    Closed(window::Id),
    DismissReminder,
    DismissCaptureInterruption(u32),
    ReviewCaptureInterruption { generation: u32, from_hud: bool },
    StopReminder,
    ShowHistory(HistoryFilter),
    SkippedImportPage(usize),
    CopyText(String),
    /// Open the copy menu for one stable message name.
    OpenMessageMenu(&'static str, Option<Point>),
    CopyMessage(String),
    DismissMessageMenu,
    MessageCopied(String, u64, Result<(), String>),
    MessageCopiedExpired(u64),
    Retry(String),
    CancelImport(String),
    RecoveryReview,
    RecoveryTranscribe(String),
    RecoverSession(String),
    RecoverArchived(String),
    RecoveryDefer(String),
    RecoveryConfirm(String),
    RecoveryKeep,
    RecoveryDiscard(String),
    ExportAudio(String),
    RecoveryDestination(String, Option<PathBuf>),
    ChooseOverlap {
        earlier: String,
        later: String,
        append: bool,
    },
    TranscriptCopied(Result<(), String>),
    DiagnosticResult(Result<Option<&'static str>, String>),
    CloseDetail,
    PickRecents,
    #[cfg(any(windows, target_os = "linux"))]
    HudRecentsAnchor(window::Id, Option<PointerAnchor>),
    HudEvent(window::Id, hud::Event),
    HudEnsure(window::Id, Result<platform_actions::HudEnsure, String>),
    HideHud,
    HudShown(window::Id, Result<(), String>),
    #[cfg(target_os = "linux")]
    GnomeHudDisplay(Result<platform_actions::gnome_hud::DisplayIdentity, String>),
    HudKeyboardControl(window::Id),
    HudKeyboardStarted(window::Id, hud::KeyboardVisit, Result<(), String>),
    HudKeyboardFinished(window::Id, hud::KeyboardVisit, Result<(), String>),
    SaveTrack(String, u16),
    OpenQueued(String),
    OpenNote(String),
    RetryNote(String),
    CopyNote(String),
    SaveNote(String),
    ConfirmDiscardNoteRetry(String),
    KeepNoteRetry,
    DiscardNoteRetry(String),
    OpenOriginal(String),
    OriginalOpened(String, Result<(), original::OpenError>),
    AboutLinkOpened(Result<(), String>),
    SessionResults(bool),
    CopyDetail,
    SaveDetail,
    TranscriptSaved(Option<Result<(), String>>),
    OpenTranscriptVersion { id: String, transcript_id: String },
    SetHistoryPin {
        id: String,
        transcript_id: String,
        target: HistoryPinTarget,
        pinned: bool,
    },
    RetranscribeRecording {
        id: String,
        transcript_id: String,
        use_current_model: bool,
    },
    ConfirmDeleteTranscript(String),
    ChooseDeleteScope(HistoryDeleteScope),
    CancelDeleteTranscript,
    DeleteHistory {
        id: String,
        transcript_id: String,
        scope: HistoryDeleteScope,
    },
    DetailAudio(detail_audio::Action),
    HudStart,
    HudStop,
    Restore,
    Error(String),
    LabelSpeakers(String),
    LabelsReady(String, Result<Vec<local_asr::SpeakerSegment>, String>),
    ModelWorkFinished,
    ModelReadiness(Result<Vec<String>, String>),
    HfAdded(Result<(), String>),
    CustomRemoved(String, Result<(), String>),
    LocalModelPicked(window::Id, Option<models::LocalModel>),
    SettingsPickFinished(window::Id, Option<String>),
    EnginePicked(window::Id, Option<PathBuf>),
    Update(UpdateEvent),
}

#[derive(Clone, Debug)]
pub enum UpdateEvent {
    UserAction(UpdateUserAction),
    AutoCheckDue,
    CheckFinished {
        request: crate::update_center::CheckRequest,
        outcome: update::CheckOutcome,
    },
    AppStageProgress(update::AppUpdateProgress),
    AppStageFinished(
        Result<(update::PreparedAppUpdate, update::AppUpdateContext), update::UpdateError>,
    ),
    EngineStageProgress(update::UpdateProgress),
    EngineStageFinished(Result<update::StagedEngine, update::UpdateError>),
    EngineServiceResult {
        request_id: u64,
        result: Result<service::EngineSummary, service::EngineOperationError>,
    },
    EngineSummary(service::EngineSummary),
    Readiness(service::UpdateReadiness),
    NotificationResult {
        sequence: u64,
        outcome: platform_actions::reminders::Outcome,
    },
    ResultWatch(Option<update::UpdateResultRecord>),
}

#[derive(Default)]
pub struct Recovery {
    pub id: String,
    pub title: String,
    pub info: String,
    pub text: String,
    pub loss: String,
    pub can_transcribe: bool,
    pub can_export: bool,
    pub export_outcome: Option<Result<String, String>>,
    pub session_retry: bool,
    pub speech_setup: Option<RecordingSetup>,
    pub busy: bool,
    pub deferred: usize,
    pub confirming: Option<String>,
    pub(crate) choosing_audio: Option<RecoveryPicker>,
}

pub(crate) struct RecoveryPicker {
    id: String,
    current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuSurface {
    Main,
    Hud,
}

/// The single compact copy menu shared by Home and the HUD.
///
/// `id` names the presented message; its text is resolved when Copy runs so a
/// live failure is copied in the form the user is looking at. `anchor` is a
/// window-space pointer position for Home's popover; the HUD places its inline
/// menu below the message area instead.
#[derive(Clone, Debug)]
pub(crate) struct MessageMenu {
    pub id: String,
    pub surface: MenuSurface,
    pub anchor: Option<Point>,
    pub busy: bool,
    pub copied: bool,
    pub error: Option<String>,
    pub serial: u64,
}

fn presented_text(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_owned())
}

/// Keep a Home popover inside the logical window, four units below the pointer.
fn message_menu_position(anchor: Option<Point>, window: Size, panel: Size) -> Point {
    let anchor = anchor.unwrap_or_else(|| Point::new(24., 96.));
    Point::new(
        (anchor.x + 4.).clamp(8., (window.width - panel.width - 8.).max(8.)),
        (anchor.y + 4.).clamp(8., (window.height - panel.height - 8.).max(8.)),
    )
}

impl Recovery {
    pub(crate) fn actionable(&self, id: &str) -> bool {
        !id.is_empty() && self.id == id && !self.busy
            && self.choosing_audio.as_ref().is_none_or(|picker| picker.id != id)
    }

    pub(crate) fn can_choose_export(&self) -> bool {
        self.can_export && !self.id.is_empty() && !self.busy
            && self.confirming.is_none() && self.choosing_audio.is_none()
    }

    fn selected_destination(&mut self, id: &str, path: Option<PathBuf>) -> Option<PathBuf> {
        if self.choosing_audio.as_ref().is_none_or(|picker| picker.id != id) {
            return None;
        }
        let picker = self.choosing_audio.take()?;
        // A nonmodal workspace or service update may have selected a different take while Save was open.
        if !picker.current || self.id != id || !self.can_choose_export() {
            return None;
        }
        path
    }

    fn picker_for_update(&mut self, id: &str, can_export: bool, busy: bool) -> Option<RecoveryPicker> {
        self.choosing_audio.take().map(|mut picker| {
            picker.current &= picker.id == id && can_export && !busy;
            picker
        })
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn audio_picker_is_take_bound_and_releases_selection_on_cancel() {
        let mut recovery = Recovery {
            id: "first".into(),
            can_export: true,
            ..Default::default()
        };
        assert!(recovery.can_choose_export());
        recovery.choosing_audio = Some(RecoveryPicker { id: "first".into(), current: true });
        assert!(!recovery.can_choose_export());
        assert_eq!(recovery.selected_destination("first", None), None);
        assert!(recovery.can_choose_export());
        recovery.choosing_audio = Some(RecoveryPicker { id: "first".into(), current: true });
        recovery.id = "second".into();
        let path = PathBuf::from("first.wav");
        assert_eq!(recovery.selected_destination("first", Some(path)), None);
        assert!(recovery.can_choose_export());
        recovery.choosing_audio = Some(RecoveryPicker { id: "second".into(), current: true });
        let path = PathBuf::from("second.wav");
        recovery.choosing_audio = recovery.picker_for_update("", false, true);
        recovery.choosing_audio = recovery.picker_for_update("second", true, false);
        assert_eq!(recovery.selected_destination("second", Some(path.clone())), None);
        recovery.choosing_audio = Some(RecoveryPicker { id: "second".into(), current: true });
        assert_eq!(recovery.selected_destination("second", Some(path.clone())), Some(path));
        recovery.can_export = false;
        assert!(!recovery.can_choose_export());
    }
}

#[derive(Default)]
pub struct Search {
    pub query: String,
    pub rows: Vec<Row>,
    pub filter: HistoryFilter,
    pub has_more: bool,
    pub unavailable: usize,
    pub first_older: Option<usize>,
    pub recents_hidden_rows: Option<bool>,
    pub selected: Option<String>,
    pending: Option<u64>,
    append: bool,
}

impl Search {
    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }

    fn move_selection(&mut self, up: bool) -> Option<usize> {
        let current = self.selected.as_ref().and_then(|id| self.rows.iter().position(|row| row.0 == *id));
        let last = self.rows.len().checked_sub(1)?;
        let next = match (current, up) {
            (Some(index), true) => index.saturating_sub(1),
            (Some(index), false) => (index + 1).min(last),
            (None, true) => last,
            (None, false) => 0,
        };
        self.selected = Some(self.rows[next].0.clone());
        Some(next)
    }

    /// Only move keyboard focus for a page the user explicitly requested. A newer search can replace a request while its worker is reading an old result.
    fn finish_page(&mut self, request: u64, rows: Vec<Row>, has_more: bool, unavailable: usize) -> bool {
        if self.pending != Some(request) {
            return false;
        }
        self.pending = None;
        if !self.append {
            self.rows.clear();
        }
        self.first_older = (self.append && !rows.is_empty()).then_some(self.rows.len());
        self.rows.extend(rows);
        self.selected = self.selected.take().filter(|id| self.rows.iter().any(|row| row.0 == *id));
        self.has_more = has_more;
        self.unavailable = unavailable;
        self.recents_hidden_rows = None;
        self.first_older.is_some()
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn completed_imports_handoff_clears_a_hidden_query_and_rejects_its_late_page() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let _ = app.workspace_action(Action::Navigate(Page::History));
        let _ = app.update(Message::Filter(HistoryFilter::Meeting));
        let _ = app.update(Message::Search(None, "hidden query".into()));
        let stale = app.history.pending.unwrap();
        let _ = app.workspace_action(Action::Navigate(Page::Imports));
        let _ = app.update(Message::OpenQueued("old-selection".into()));
        let opened = app.opening_detail.as_ref().unwrap().0;
        let _ = app.update(Message::ShowHistory(HistoryFilter::Imports));
        let _ = app.service_event(Update::QueuedDetail {
            request_id: Some(opened),
            id: "old-selection".into(), title: "Old selection".into(), info: String::new(),
            text: "Old selection text".into(), original: None, session_only: false, labels: Vec::new(),
        });
        assert_eq!(app.workspace.page, Page::History);
        assert!(app.detail.is_none(), "late detail must not cover the History list");
        assert_eq!(app.history.filter, HistoryFilter::Imports);
        assert!(app.history.query.is_empty());
        let current = app.history.pending.unwrap();
        for (request_id, id) in [(stale, "stale"), (current, "import"), (stale, "late")] {
            let _ = app.service_event(Update::HistoryPage {
                request_id, rows: vec![(id.into(), id.into(), id.into())], has_more: false, unavailable: 0,
            });
        }
        assert_eq!(app.history.rows.len(), 1);
        assert_eq!(app.history.rows[0].0, "import");
    }

    #[test]
    fn escape_dismisses_a_queued_result_even_before_its_detail_arrives() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let _ = app.workspace_action(Action::Navigate(Page::Imports));
        let _ = app.update(Message::OpenQueued("pending-import".into()));
        let request_id = app.opening_detail.as_ref().unwrap().0;
        let _ = app.update(Message::Escape(app.main, Instant::now()));
        let _ = app.service_event(Update::QueuedDetail {
            request_id: Some(request_id),
            id: "pending-import".into(), title: "Pending import".into(), info: String::new(),
            text: "Previously requested text".into(), original: None, session_only: false, labels: Vec::new(),
        });
        assert!(app.detail.is_none(), "Escape must prevent a late detail from covering the list");
    }

    #[test]
    fn live_finishing_summary_keeps_the_other_take_when_one_finishes() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        for id in ["take-first", "take-second"] {
            let _ = app.service_event(Update::HudCaption { id: id.into(), caption: String::new() });
        }
        let _ = app.service_event(Update::HudFinished("take-first".into()));
        let _ = app.service_event(Update::HudFinished("file-unrelated".into()));
        assert_eq!(app.finishing_count(), 1);
        assert!(app.workspace.history.is_empty());
        let _ = app.service_event(Update::HudFinished("take-second".into()));
        assert_eq!(app.finishing_count(), 0);
    }

    #[test]
    fn only_an_explicit_page_request_reveals_the_first_new_match() {
        let row = |id: &str| (id.to_owned(), id.to_owned(), "A full result".to_owned());
        let mut search = Search::default();
        search.pending = Some(11);
        assert!(!search.finish_page(11, vec![row("latest"), row("second")], true, 1));
        search.pending = Some(13);
        search.append = true;
        assert!(!search.finish_page(12, vec![row("stale")], false, 5));
        assert_eq!(search.rows.len(), 2);
        assert!(search.finish_page(13, vec![row("older")], false, 1));
        assert_eq!(search.first_older, Some(2));
        assert_eq!(search.rows[2].0, "older");
        assert!(!search.has_more);
        assert!(!search.finish_page(13, vec![row("duplicate")], false, 0));
        assert_eq!(search.rows.len(), 3);
    }
}

#[derive(Clone)]
pub struct Detail {
    pub id: String,
    pub transcript_id: String,
    pub title: String,
    pub info: String,
    pub text: String,
    pub(crate) queued: bool,
    pub can_retry_archive: bool,
    pub original: Option<service::OriginalFile>,
    pub session_only: bool,
    pub delivery_fallback: bool,
    pub versions: Vec<TranscriptVersion>,
    pub text_pinned: bool,
    pub audio_pinned: bool,
    pub audio_cleanup_pending: bool,
    pub can_pin_transcript: bool,
    pub can_retranscribe: bool,
    pub original_model: String,
    pub current_model: Option<String>,
}

fn transcript_save_name(original: Option<&Path>) -> String {
    original
        .and_then(Path::file_name)
        .and_then(|name| Path::new(name).with_extension("txt").into_os_string().into_string().ok())
        .unwrap_or_else(|| "transcript.txt".into())
}

enum ModelAction {
    Activate(preferences::CatalogEntry, Option<window::Id>),
    Download(preferences::CatalogEntry),
    Import(models::LocalModel, models::Storage),
}

enum ModelTransfer {
    Progress(models::Progress),
    Finished(io::Result<models::AcquiredModel>),
    OfferDownload(String, Option<window::Id>),
}

#[derive(Clone, Debug)]
enum Pick {
    Engine,
    Cue(service::capture_preferences::CueKind),
    Notebook,
    NotesFolder,
    Files,
    ImportFolder,
    Text { id: String, queued: bool, file_name: String },
    Note(String),
    Track(String, u16, utterlane_desktop::retention::AudioFormat),
}

struct FocusReturn {
    window: window::Id,
    scope: &'static str,
    control: &'static str,
}

struct WorkspaceInvoker {
    target: FocusReturn,
    page: Page,
    detail: Option<String>,
    note: Option<String>,
    recovery: Option<String>,
    guide_step: usize,
    session_results: bool,
}

pub struct App {
    runtime: Option<Runtime>,
    root: PathBuf,
    main: window::Id,
    main_hidden: bool,
    hud: Option<window::Id>,
    hud_state: hud::State,
    /// Set only after an explicit ensure fails. The next Closed event recreates
    /// the HUD once with the same preserved state and live take.
    hud_recreate: Option<window::Id>,
    /// Consecutive monitor audits that found the HUD outside its top-most band.
    /// Two consecutive losses mark `hud_top_most_lost`, which makes the next
    /// explicit Show recreate the surface instead of only retrying the request.
    hud_top_most_failures: u8,
    hud_top_most_lost: bool,
    capture_generation: Option<u32>,
    recording_started: Option<Instant>,
    discard_confirmation: discard::Confirmation,
    hud_cancel_confirmation: discard::Confirmation,
    #[cfg(target_os = "macos")]
    mac_hud: Option<mac_hud::FloatingPanel>,
    #[cfg(target_os = "linux")]
    gnome_hud: gnome_hud::Controller,
    settings: Option<window::Id>,
    settings_invoker: Option<WorkspaceInvoker>,
    recording_setup: Option<RecordingSetupDialog>,
    import_options: Option<ImportOptionsDialog>,
    import_invoker: Option<WorkspaceInvoker>,
    picker: Option<window::Id>,
    picker_global: bool,
    picker_focused: bool,
    #[cfg(target_os = "linux")]
    picker_scale_anchor: Option<PointerAnchor>,
    after_close: Option<(window::Id, String)>,
    deliver_result: Option<(u64, String)>,
    inserting: bool,
    home_result: Option<String>,
    pub overlaps: Vec<(String, String)>,
    pub workspace: workspace::ViewState,
    prefs: preferences::Preferences,
    pub recovery: Recovery,
    capture_interruptions: Vec<service::CaptureInterruption>,
    capture_route_lost: bool,
    pub detail: Option<Detail>,
    pub queue: Vec<Row>,
    pub import_queue: ImportQueue,
    pub skipped_imports: Vec<String>,
    pub skipped_import_page: usize,
    pub session_results: Vec<(String, String)>,
    pub notes_results: Vec<NoteResult>,
    note_detail: Option<(String, String)>,
    opening_detail: Option<(u64, String)>,
    opening_note: Option<(u64, String)>,
    discard_note_confirmation: Option<String>,
    pub viewing_session: bool,
    pub history: Search,
    pub recents: Search,
    sequence: u64,
    pub caption: String,
    hud_finishing: hud::Finishing,
    finishing_takes: HashSet<String>,
    pub caption_status: String,
    pub speaker_caption: Option<String>,
    pub levels: Vec<u8>,
    meter_sequence: u64,
    pub warning: Option<String>,
    pub(crate) message_menu: Option<MessageMenu>,
    message_menu_serial: u64,
    main_size: Size,
    pub reminder: Option<u64>,
    reminder_client: Option<platform_actions::reminders::Client>,
    launch_args: Vec<std::ffi::OsString>,
    pending_handshake: Option<PathBuf>,
    pub platform_notice: String,
    pub shortcut_notice: String,
    transfer: Option<Receiver<ModelTransfer>>,
    model_picker: Option<(window::Id, &'static str)>,
    settings_picker: Option<(window::Id, &'static str)>,
    model_invoker: Option<iced::widget::Id>,
    speaker_model: Option<PathBuf>,
    pub speaker_labels: Vec<local_asr::SpeakerSegment>,
    pub audio_tracks: Vec<(u16, utterlane_desktop::retention::AudioFormat)>,
    pub(crate) detail_audio: detail_audio::DetailAudio,
    pub(crate) delete_confirmation: Option<DeleteDialog>,
    pub(crate) deleting_history: Option<String>,
    pub(crate) retranscribing: Option<String>,
    pub labeling: Option<String>,
    system_dark: bool,
    quit_dialog: Option<window::Id>,
    quit_invoker: Option<WorkspaceInvoker>,
    quitting: bool,
    updates: Option<UpdateCenter>,
    update_confirm_dialog: Option<window::Id>,
    update_invoker: Option<WorkspaceInvoker>,
    update_sequence: u64,
    #[cfg(test)]
    startup_exit_requested: bool,
}

#[cfg(test)]
mod recent_picker_tests {
    use super::*;
    use keyboard::{Modifiers, key::Named};

    fn ready_picker(app: &mut App) -> window::Id {
        let _ = app.open_picker(true, None);
        let id = app.picker.unwrap();
        let _ = app.update(Message::HudEvent(id, hud::Event::Keyboard(true)));
        app.recents.pending = None;
        app.recents.rows = ["recent", "older", "oldest"].map(|id| {
            (id.into(), "Same title".into(), "Same preview".into())
        }).into();
        id
    }

    #[test]
    fn arrows_only_select_and_enter_accepts_the_selected_id_after_reordering() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let id = ready_picker(&mut app);
        let press = |key, mods| Message::Key(id, keyboard::Key::Named(key), mods, Instant::now());
        let _ = app.update(press(Named::Enter, Modifiers::empty()));
        assert_eq!(app.picker, Some(id));
        for key in [Named::ArrowDown, Named::ArrowDown, Named::ArrowDown, Named::ArrowUp] {
            let _ = app.update(press(key, Modifiers::empty()));
        }
        assert_eq!(app.picker, Some(id));
        assert!(app.after_close.is_none(), "focusing or selecting must not deliver");
        let mut reordered = app.recents.rows.clone();
        reordered.swap(0, 1);
        let _ = app.service_event(Update::Catalog { completed: vec![], queue: vec![] });
        let request_id = app.recents.pending.unwrap();
        assert!(app.recents.rows.is_empty());
        let _ = app.service_event(Update::HistoryPage { request_id, rows: reordered, has_more: false, unavailable: 0 });
        let _ = app.update(press(Named::Enter, Modifiers::SHIFT));
        assert_eq!(app.picker, Some(id));
        let _ = app.update(press(Named::Enter, Modifiers::empty()));
        assert_eq!(app.after_close, Some((id, "older".into())));
    }

    #[test]
    fn losing_picker_focus_closes_only_the_picker_without_delivering() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        });
        let picker = ready_picker(&mut app);
        let _ = app.update(Message::HudEvent(app.main, hud::Event::Keyboard(false)));
        assert_eq!(app.picker, Some(picker));

        let _ = app.update(Message::HudEvent(picker, hud::Event::Keyboard(false)));
        let _ = app.update(Message::Key(picker, keyboard::Key::Named(Named::Enter), Modifiers::empty(), Instant::now()));
        assert_eq!(app.picker, None);
        assert!(app.recents.pending.is_none());
        assert!(app.after_close.is_none() && app.deliver_result.is_none());
    }

    #[test]
    fn query_change_and_old_window_activations_cannot_deliver() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let first = ready_picker(&mut app);
        let _ = app.update(Message::Key(first, keyboard::Key::Named(Named::ArrowDown), Modifiers::empty(), Instant::now()));
        let _ = app.update(Message::Search(Some(first), "no matches yet".into()));
        let _ = app.update(Message::Recent(Some(first), "recent".into()));
        let _ = app.update(Message::Key(first, keyboard::Key::Named(Named::Enter), Modifiers::empty(), Instant::now()));
        assert!(app.after_close.is_none());
        let _ = app.update(Message::Escape(first, Instant::now()));
        let now = ready_picker(&mut app);
        let _ = app.update(Message::Recent(Some(first), "recent".into()));
        assert_eq!(app.picker, Some(now));
        assert!(app.after_close.is_none());
    }

    #[test]
    fn either_delivery_failure_keeps_the_exact_snapshot_for_copy_and_save() {
        use platform_actions::{Fallback, Insertion};
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        for failure in [Fallback::ClipboardUnavailable, Fallback::InputBlocked] {
            let transcript = "Unabridged\n\nDeuxième ligne 🖊";
            let _ = app.update(Message::InsertionFinished("selected".into(), transcript.into(), Insertion::Fallback(failure)));
            let detail = app.detail.as_ref().unwrap();
            assert!(detail.delivery_fallback);
            assert_eq!(detail.text, transcript);
            assert!(app.update(Message::CopyDetail).units() > 0);
            assert!(app.update(Message::SaveDetail).units() > 0);
        }
    }
}

#[cfg(test)]
mod message_menu {
    #[cfg(test)]
    mod tests {
        use super::super::*;
        use std::time::Instant;

        fn app() -> App {
            let blocked = tempfile::NamedTempFile::new().unwrap();
            let (mut app, _) = App::boot(&launch::Options {
                root: Some(blocked.path().to_owned()),
                tray: false,
                shortcuts: false,
                startup: false,
                help: false,
            });
            // A file used as the root makes boot report a settings error; the
            // menu tests want a clean presented-message state.
            app.workspace.notice.clear();
            app
        }

        /// The HUD's payload is the whole presented message area: the complete
        /// caption (not the two painted lines), every status line and every
        /// newline of the failure diagnostic.
        #[test]
        fn hud_copy_payload_keeps_the_full_caption_and_multiline_error() {
            let mut app = app();
            app.workspace.active = true;
            app.workspace.can_stop = true;
            app.caption = format!("{} tail", "spoken words ".repeat(60));
            app.caption_status = "Recognizing locally".into();
            app.speaker_caption = Some("Speaking: Speaker 2".into());
            let error = "CrispASR model probe failed with status 1.\nworker stdout:\n  model: missing metadata\nworker stderr:\n  path: C:\\Models\\broken.gguf";
            app.warning = Some(error.into());
            let expected = format!(
                "{}\nRecognizing locally\nSpeaking: Speaker 2\n{}",
                app.caption, error
            );
            let payload = app.message_text(hud::MESSAGE_ID).unwrap();
            assert_eq!(payload, expected);
            assert!(payload.len() > 512, "the painted tail is capped; the copy payload is not");
        }

        #[test]
        fn home_notices_and_the_saved_take_message_are_copied_whole() {
            let mut app = app();
            let notice = "CrispASR model probe failed with status 1.\nstdout:\n  first line\n  second line\nstderr:\n  final line";
            app.workspace.notice = notice.into();
            assert_eq!(app.message_text(workspace::NOTICE_ID).as_deref(), Some(notice));
            let shortcut = "Notes shortcut unavailable: Alt+Shift+F9 is already registered by another application.";
            app.shortcut_notice = shortcut.into();
            assert_eq!(
                app.message_text(surfaces::SHORTCUT_NOTICE_ID).as_deref(),
                Some(shortcut)
            );
            app.recovery.id = "take-42".into();
            app.recovery.title = "Recording saved".into();
            app.recovery.info = "CrispASR model probe failed with status 1.\nThe saved audio is available.".into();
            app.recovery.export_outcome = Some(Err("Could not write the destination".into()));
            let expected = "Recording saved\nCrispASR model probe failed with status 1.\nThe saved audio is available.\nCould not write the destination. The take is still available; choose a different destination or retry.";
            assert_eq!(
                app.message_text(surfaces::RECOVERY_MESSAGE_ID).as_deref(),
                Some(expected)
            );
        }

        #[test]
        fn opening_requires_a_present_message_and_the_menu_closes_with_escape_or_click_away() {
            let mut app = app();
            assert_eq!(
                app.update(Message::OpenMessageMenu(workspace::NOTICE_ID, None))
                    .units(),
                0
            );
            assert!(app.message_menu.is_none());
            app.workspace.notice = "A presented error".into();
            let _ = app.update(Message::OpenMessageMenu(
                workspace::NOTICE_ID,
                Some(Point::new(12., 24.)),
            ));
            let menu = app.message_menu.as_ref().unwrap();
            assert_eq!(menu.id, workspace::NOTICE_ID);
            assert_eq!(menu.anchor, Some(Point::new(12., 24.)));
            assert!(app
                .update(Message::Escape(app.main, Instant::now()))
                .units()
                > 0);
            assert!(app.message_menu.is_none());
            let _ = app.update(Message::OpenMessageMenu(workspace::NOTICE_ID, None));
            assert_eq!(app.update(Message::DismissMessageMenu).units(), 0);
            assert!(app.message_menu.is_none());
        }

        #[test]
        fn a_message_that_disappears_closes_its_menu() {
            let mut app = app();
            app.workspace.notice = "A transient error".into();
            let _ = app.update(Message::OpenMessageMenu(workspace::NOTICE_ID, None));
            assert!(app.message_menu.is_some());
            app.workspace.notice.clear();
            let _ = app.update(Message::Idle);
            assert!(app.message_menu.is_none());
        }

        #[test]
        fn copy_marks_the_command_busy_and_only_the_matching_serial_expires_the_chip() {
            let mut app = app();
            app.workspace.notice = "A presented error".into();
            let _ = app.update(Message::OpenMessageMenu(workspace::NOTICE_ID, None));
            assert!(app
                .update(Message::CopyMessage(workspace::NOTICE_ID.into()))
                .units()
                > 0);
            assert!(app.message_menu.as_ref().unwrap().busy);
            let serial = app.message_menu.as_ref().unwrap().serial;
            app.message_menu.as_mut().unwrap().copied = true;
            let _ = app.update(Message::MessageCopiedExpired(serial + 1));
            assert!(app.message_menu.is_some());
            let _ = app.update(Message::MessageCopiedExpired(serial));
            assert!(app.message_menu.is_none());
        }

        /// Opt-in visual witness for the composited Home surface. CI runs this
        /// as a no-op; a local run with UTTERLANE_COPY_MENU_EVIDENCE=<directory>
        /// writes both schemes. The HUD witness lives in the HUD test module,
        /// where its private window state is available.
        #[test]
        fn write_home_evidence_when_requested() {
            let Ok(directory) = std::env::var("UTTERLANE_COPY_MENU_EVIDENCE") else {
                return;
            };
            let directory = std::path::PathBuf::from(directory);
            std::fs::create_dir_all(&directory).unwrap();
            let mut app = app();
            app.workspace.notice = "CrispASR model probe failed with status 1.\nworker stderr:\n  model metadata is missing\n  path: C:\\Models\\broken.gguf".into();
            app.warning = Some("The saved audio remains available in Recovery.\nChoose a compatible model to transcribe it again.".into());
            let _ = app.update(Message::OpenMessageMenu(
                workspace::NOTICE_ID,
                Some(Point::new(420., 210.)),
            ));
            let size = iced::Size::new(1150., 760.);
            for dark in [false, true] {
                use iced::advanced::{Layout, layout, mouse, renderer::Headless, widget::Tree};
                app.system_dark = dark;
                let theme = crate::workspace::theme(dark);
                let mut element = app.view(app.main);
                let mut renderer = iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(15.));
                let mut tree = Tree::new(element.as_widget());
                let node = element.as_widget_mut().layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(iced::Size::ZERO, size),
                );
                element.as_widget().draw(
                    &tree,
                    &mut renderer,
                    &theme,
                    &iced::advanced::renderer::Style {
                        text_color: theme.palette().text,
                    },
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &iced::Rectangle::with_size(size),
                );
                let pixels = renderer.screenshot(
                    iced::Size::new(size.width as u32, size.height as u32),
                    1.,
                    theme.palette().background,
                );
                image::save_buffer(
                    directory.join(if dark { "home-dark.png" } else { "home-light.png" }),
                    &pixels,
                    size.width as u32,
                    size.height as u32,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
        }
    }
}

#[cfg(test)]
mod home_preview_tests {
    use super::*;

    #[test]
    fn home_queue_counts_only_unfinished_imports() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        });
        let jobs = [
            pending_import("file-queued", ImportStage::Queued),
            pending_import("file-active", ImportStage::Decoding),
            pending_import("file-cancelling", ImportStage::Cancelling),
        ];
        let _ = app.service_event(Update::ImportQueue(ImportQueue { jobs: jobs.to_vec(), eta: None, speaker_model_available: false }));
        assert_eq!(app.workspace.imports_remaining, 2);

        let _ = app.service_event(Update::ImportQueue(ImportQueue::default()));
        assert_eq!(app.workspace.imports_remaining, 0);
    }

    fn pending_import(id: &str, stage: ImportStage) -> service::ActiveImport {
        service::ActiveImport { id: id.into(), title: id.into(), stage, audio: Default::default(), meeting: false }
    }

    #[test]
    fn import_queue_time_staleness_and_expiry_wake_are_honest_on_both_surfaces() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        });
        let now = Instant::now();
        let audio = |at, rate: Option<f64>| {
            let mut progress = utterlane_desktop::transcription::ImportAudioProgress {
                processed: Some(Duration::from_secs(12)),
                total: Some(Duration::from_secs(48)),
                last_observation: Some(at),
                ..Default::default()
            };
            progress.rate = rate.map(utterlane_desktop::rate::RateEstimate::new);
            progress
        };
        let job = |id: &str, stage, audio| service::ActiveImport {
            id: id.into(),
            title: format!("{id}.wav"),
            stage,
            audio,
            meeting: false,
        };
        let fresh = ImportQueue {
            jobs: vec![job("file-fresh", ImportStage::Decoding, audio(now, Some(4.0)))],
            eta: Some(Duration::from_secs(9)),
            speaker_model_available: true,
        };
        let _ = app.service_event(Update::ImportQueue(fresh));
        assert_eq!(app.subscriptions().units(), 5, "healthy import estimate arms one monotone expiry wake");
        let words = surfaces::surface_words(surfaces::imports(&app));
        assert!(words.iter().any(|word| word == "≈ 9s to transcribe the queue"), "{words:?}");
        assert!(words.iter().any(|word| word == "≈ 9s left to transcribe"), "{words:?}");
        let words = surfaces::surface_words(surfaces::history(&app.history, &app.import_queue));
        assert!(words.iter().any(|word| word == "≈ 9s to transcribe the queue"), "{words:?}");

        let stale = ImportQueue {
            jobs: vec![job("file-stale", ImportStage::Decoding, audio(now - Duration::from_secs(6), Some(4.0)))],
            eta: None,
            speaker_model_available: true,
        };
        let _ = app.service_event(Update::ImportQueue(stale));
        assert_eq!(app.subscriptions().units(), 4, "stale import drops the expiry wake");
        for words in [
            surfaces::surface_words(surfaces::imports(&app)),
            surfaces::surface_words(surfaces::history(&app.history, &app.import_queue)),
        ] {
            assert!(words.iter().any(|word| word == "Estimate unavailable"), "{words:?}");
            assert!(words.iter().any(|word| word == "0:12 / 0:48 decoded · 25%"), "{words:?}");
            assert!(words.iter().all(|word| word != "Queue time unavailable" && !word.contains("left to transcribe")), "{words:?}");
        }

        // A fresh observation after the paused/stale snapshot restores both surfaces and one expiry wake.
        let restored = ImportQueue {
            jobs: vec![job("file-fresh", ImportStage::Decoding, audio(now, Some(4.0)))],
            eta: Some(Duration::from_secs(9)),
            speaker_model_available: true,
        };
        let _ = app.service_event(Update::ImportQueue(restored));
        assert_eq!(app.subscriptions().units(), 5);
        let words = surfaces::surface_words(surfaces::imports(&app));
        assert!(words.iter().any(|word| word == "≈ 9s to transcribe the queue"), "{words:?}");
        assert!(words.iter().any(|word| word == "≈ 9s left to transcribe"), "{words:?}");
        assert!(words.iter().all(|word| word != "Estimate unavailable"));

        let initial = ImportQueue {
            jobs: vec![job("file-initial", ImportStage::Decoding, audio(now, None))],
            eta: None,
            speaker_model_available: false,
        };
        let _ = app.service_event(Update::ImportQueue(initial));
        let words = surfaces::surface_words(surfaces::imports(&app));
        assert!(words.iter().any(|word| word == "Estimating time left…"), "{words:?}");
        assert!(words.iter().any(|word| word == "Queue time unavailable"), "{words:?}");
        assert!(words.iter().all(|word| word != "Estimate unavailable"), "{words:?}");
        assert_eq!(app.subscriptions().units(), 4, "an unmeasured import has no expiry wake");

        let unknown = ImportQueue {
            jobs: vec![job("file-unknown", ImportStage::Decoding, utterlane_desktop::transcription::ImportAudioProgress {
                processed: Some(Duration::from_secs(12)),
                ..Default::default()
            })],
            eta: None,
            speaker_model_available: false,
        };
        let _ = app.service_event(Update::ImportQueue(unknown));
        let words = surfaces::surface_words(surfaces::imports(&app));
        assert!(words.iter().any(|word| word == "Time unavailable"), "{words:?}");
        assert!(words.iter().any(|word| word == "Queue time unavailable"), "{words:?}");
        assert!(words.iter().all(|word| word != "Estimate unavailable"), "{words:?}");
    }

    #[test]
    fn imports_and_history_share_progress_until_the_file_leaves_the_queue() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        });
        let mut first = pending_import("file-first", ImportStage::Yielding);
        first.audio.processed = Some(Duration::from_secs(12));
        first.audio.total = Some(Duration::from_secs(48));
        let second = pending_import("file-second", ImportStage::AwaitingLive);
        let _ = app.service_event(Update::ImportQueue(ImportQueue { jobs: vec![first, second.clone()], eta: None, speaker_model_available: true }));
        for words in [
            surfaces::surface_words(surfaces::imports(&app)),
            surfaces::surface_words(surfaces::history(&app.history, &app.import_queue)),
        ] {
            for label in ["file-first", "file-second", "0:12 / 0:48 decoded · 25%", "Yielding to live transcription"] {
                assert!(words.iter().any(|value| value == label), "missing {label}");
            }
        }
        let _ = app.service_event(Update::ImportQueue(ImportQueue { jobs: vec![second], eta: None, speaker_model_available: true }));
        let words = surfaces::surface_words(surfaces::history(&app.history, &app.import_queue));
        assert!(words.iter().any(|value| value == "file-second"));
        assert!(words.iter().all(|value| value != "file-first"));
    }

    #[test]
    fn import_options_window_keeps_an_extensible_choice_until_confirmed_or_cancelled() {
        let root = tempfile::tempdir().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(root.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let speaker = PathBuf::from("speaker.gguf");
        app.speaker_model = Some(speaker.clone());
        let paths = vec![root.path().join("first.wav"), root.path().join("second.wav")];
        let _ = app.open_import_options(paths.clone(), None);
        let id = app.import_options.as_ref().expect("real import options window").id;
        assert_eq!(app.title(id), "Utterlane · Import options");
        assert!(!app.import_options.as_ref().unwrap().speakers);
        let _ = app.update(Message::ImportOptionsSpeakers(true));
        let dialog = app.import_options.as_ref().unwrap();
        assert!(dialog.speakers);
        assert!(matches!(
            import_options_request(dialog, app.speaker_model.as_ref()),
            Some(Request::ImportWithOptions { paths: selected, speaker_model: Some(model) })
                if selected == paths && model == speaker
        ));
        let words = surfaces::surface_words(surfaces::import_options(
            &dialog.paths, dialog.speakers, true, id,
        ));
        for expected in [
            "Import options",
            "Transcribe with multi-speaker labeling",
            "On · Meeting speaker labels are requested for this import.",
            "2 recordings selected",
            "first.wav, second.wav. The same choice applies to every selected file.",
            "Cancel",
            "Import",
        ] {
            assert!(words.iter().any(|word| word == expected), "missing {expected}: {words:?}");
        }
        let _ = app.update(Message::ImportOptionsCancel(id));
        assert!(app.import_options.is_none());

        let mut plain = ImportOptionsDialog { id: window::Id::unique(), paths: paths.clone(), speakers: false };
        assert!(matches!(
            import_options_request(&plain, Some(&speaker)),
            Some(Request::ImportWithOptions { paths: selected, speaker_model: None }) if selected == paths
        ));
        plain.speakers = true;
        assert!(import_options_request(&plain, None).is_none(), "speaker labels require a configured model");
        app.speaker_model = None;
        let _ = app.open_import_options(paths, None);
        let id = app.import_options.as_ref().unwrap().id;
        let _ = app.update(Message::ImportOptionsSpeakers(true));
        assert!(!app.import_options.as_ref().unwrap().speakers, "unavailable speaker model cannot be requested");
        let _ = app.update(Message::Escape(id, Instant::now()));
        assert!(app.import_options.is_none());
    }

    #[test]
    fn session_only_import_detail_shows_optional_labels_without_claiming_history() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let id = "file-meeting-session".to_owned();
        app.opening_detail = Some((7, id.clone()));
        let _ = app.service_event(Update::QueuedDetail {
            request_id: Some(7),
            original: None,
            session_only: true,
            labels: vec![(0, 1_000, Some(2), "Hello".into())],
            id: id.clone(),
            title: "Voice note.wav".into(),
            info: "Available only in this session".into(),
            text: "Hello".into(),
        });
        assert_eq!(app.detail.as_ref().map(|detail| detail.text.as_str()), Some("Hello"));
        let words = surfaces::surface_words(surfaces::detail(&app));
        assert!(words.iter().any(|word| word == "Speaker 2 · 0:00"), "{words:?}");
        assert!(words.iter().any(|word| word.contains("stay in this session only")), "{words:?}");
        assert!(!words.iter().any(|word| word.contains("requires retained text")));
        let _ = app.service_event(Update::ImportTranscript { id: id.clone(), text: "Refreshed timed text".into() });
        assert_eq!(app.detail.as_ref().map(|detail| detail.text.as_str()), Some("Refreshed timed text"));
        assert_eq!(app.speaker_labels.len(), 1);
    }

    #[test]
    fn home_appends_segments_and_keeps_them_through_status_changes_until_final_text() {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
        });
        let _ = app.service_event(Update::HomeStarted("take-test".into()));
        for words in ["Word one.", "Words two."] {
            let _ = app.service_event(Update::HomeLive { append: words.into(), status: None });
        }
        let _ = app.service_event(Update::HomeLive { append: String::new(), status: Some("Finishing".into()) });
        assert_eq!(app.workspace.home_text, "Word one. Words two.");
        assert_eq!(app.workspace.home_status, "Finishing");
        let _ = app.service_event(Update::HomeDiscarded("take-other".into()));
        assert_eq!(app.workspace.home_text, "Word one. Words two.");
        let _ = app.service_event(Update::HomeDiscarded("take-test".into()));
        assert!(app.workspace.home_text.is_empty());

        let _ = app.service_event(Update::HomeStarted("take-test".into()));
        let _ = app.service_event(Update::HomeFinal {
            id: "take-test".into(), text: "Revised final text.".into(), copied: false,
        });
        assert_eq!(app.workspace.home_text, "Revised final text.");
        assert!(app.workspace.home_finished);
        let _ = app.service_event(Update::HomeDiscarded("take-test".into()));
        assert_eq!(app.workspace.home_text, "Revised final text.");

        let _ = app.service_event(Update::HomeStarted("take-next".into()));
        assert!(app.workspace.home_text.is_empty());
        assert!(!app.workspace.home_finished);
    }
}

impl App {
    fn boot(options: &launch::Options) -> (Self, Task<Message>) {
        Self::boot_with_args(options, Vec::new())
    }

    pub(crate) fn boot_with_args(
        options: &launch::Options,
        raw_args: Vec<std::ffi::OsString>,
    ) -> (Self, Task<Message>) {
        Self::boot_with_args_and_env(options, raw_args, |key| std::env::var_os(key))
    }

    pub(crate) fn boot_with_args_and_env(
        options: &launch::Options,
        raw_args: Vec<std::ffi::OsString>,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> (Self, Task<Message>) {
        let logo = image::load_from_memory_with_format(
            include_bytes!("workspace/assets/utterlane-icon.png"),
            image::ImageFormat::Png,
        ).ok().and_then(|image| {
            let rgba = image.into_rgba8();
            let (width, height) = rgba.dimensions();
            window::icon::from_rgba(rgba.into_raw(), width, height).ok()
        });
        let (main, open) = window::open(window::Settings {
            size: Size::new(1150.0, 760.0),
            min_size: Some(Size::new(340.0, 320.0)),
            visible: options.show_workspace(options.tray),
            exit_on_close_request: false,
            position: window::Position::Centered,
            icon: logo,
            ..Default::default()
        });
        let mut workspace = workspace::ViewState::default();
        let mut prefs = preferences::Preferences::default();
        let mut runtime = None;
        let mut runtime_events = Task::none();
        let mut root = PathBuf::new();
        let launch_args = crate::update_startup::raw_launch_args(raw_args);
        let mut pending_handshake = None;
        let mut startup_notice = None;
        let mut fatal_preflight = false;
        let result: io::Result<()> = (|| {
            let requested = match &options.root {
                Some(p) => p.clone(),
                None => AppData::default_location()?,
            };
            let before_lock = preferences::Preferences::load(&requested);
            let data = match AppData::open(&requested) {
                Ok(data) => data,
                Err(error) => {
                    // A second instance cannot take the workspace lock. Preserve the
                    // saved preferences so it does not act on default UI choices.
                    prefs = before_lock.unwrap_or_default();
                    root = requested;
                    return Err(error);
                }
            };
            root = data.root.clone();
            local_asr::engine::configure_managed_root(Some(&root.join("engines")));
            let prepared = match crate::update_startup::prepare_startup_with_registry(
                &root,
                utterlane_desktop::PRODUCT_VERSION,
                &utterlane_desktop::migration::timestamp_now(),
                env,
                utterlane_desktop::migration::APP_MIGRATIONS,
            ) {
                Ok(prepared) => prepared,
                Err(_) => {
                    fatal_preflight = true;
                    return Err(io::Error::other("Pending data migrations failed."));
                }
            };
            pending_handshake = prepared.handshake;
            startup_notice = prepared.notice;
            let load = preferences::Preferences::load(&root);
            let load_err = load.as_ref().err().map(ToString::to_string);
            prefs = load.unwrap_or_default();
            let (service, events) = Runtime::open(data, options)?;
            runtime = Some(service);
            runtime_events = events;
            if let Some(reason) = load_err {
                return Err(io::Error::other(reason));
            }
            Ok(())
        })();
        let startup_failed = result.is_err();
        if fatal_preflight {
            workspace.notice =
                "Update failed during data migration. The previous version will be restored.".into();
        } else if let Err(err) = result {
            workspace.notice = format!("Could not open the local workspace settings: {err}");
        } else if let Some(notice) = startup_notice {
            workspace.notice = notice;
        }
        if !fatal_preflight {
            prefs.set_model_catalog(models::catalog(&root).unwrap_or_default());
        }
        let mut updates = None;
        if runtime.is_some() && !fatal_preflight && !root.as_os_str().is_empty() {
            let installed_version = semver::Version::parse(utterlane_desktop::PRODUCT_VERSION)
                .unwrap_or_else(|_| semver::Version::new(0, 0, 0));
            let engine = local_asr::engine::active_engine_status(None);
            let center = UpdateCenter::new(
                root.clone(),
                installed_version,
                engine,
                service::UpdateReadiness {
                    busy: false,
                    reason: None,
                },
                prefs.automatic_update_checks(),
                prefs.native_update_notifications(),
                AppLaunchInfo {
                    current_exe: std::env::current_exe().unwrap_or_default(),
                    launch_args: launch_args.clone(),
                    parent_pid: std::process::id(),
                    model: prefs.selected_model_path().map(Path::to_path_buf),
                },
            );
            let view = center.view();
            prefs.set_update_view(view.clone());
            workspace.update_banners = view.banners;
            updates = Some(center);
        }
        if updates.is_none() {
            let mut view = UpdateView::default();
            view.app_version = utterlane_desktop::PRODUCT_VERSION.into();
            view.engine_version = "Version unavailable".into();
            let unavailable = "Updates are unavailable because the local workspace did not start.".to_owned();
            view.app_status = CardStatus::Failed(unavailable.clone());
            view.engine_status = CardStatus::Failed(unavailable);
            view.automatic_checks = prefs.automatic_update_checks();
            view.native_notifications = prefs.native_update_notifications();
            prefs.set_update_view(view);
        }
        let readiness_root = root.clone();
        let model_readiness = if fatal_preflight {
            Task::none()
        } else {
            Task::perform(
                async move { models::ready_ids(&readiness_root).map_err(|error| error.to_string()) },
                Message::ModelReadiness,
            )
        };
        let load_speaker = if runtime.is_some() {
            let dir = root.clone();
            Task::perform(
                async move { models::selected_speaker(&dir).map_err(|e| e.to_string()) },
                Message::SpeakerRestored,
            )
        } else {
            Task::none()
        };
        let launch_options = options.clone();
        let mut tasks = vec![
            open.map(move |_| Message::MainOpened(launch_options.clone())),
            iced::system::theme().map(Message::Theme),
            load_speaker,
            model_readiness,
            runtime_events,
        ];
        let exit_for_startup = fatal_preflight || (startup_failed && pending_handshake.is_some());
        if exit_for_startup {
            tasks.push(iced::exit());
        }
        (
            Self {
                runtime,
                root,
                main,
                main_hidden: !options.show_workspace(options.tray),
                hud: None,
                hud_state: hud::State::default(),
                hud_recreate: None,
                hud_top_most_failures: 0,
                hud_top_most_lost: false,
                capture_generation: None,
                recording_started: None,
                discard_confirmation: discard::Confirmation::default(),
                hud_cancel_confirmation: discard::Confirmation::default(),
                #[cfg(target_os = "macos")]
                mac_hud: None,
                #[cfg(target_os = "linux")]
                gnome_hud: gnome_hud::Controller::default(),
                settings: None,
                settings_invoker: None,
                recording_setup: None,
                import_options: None,
                import_invoker: None,
                picker: None,
                picker_global: false,
                picker_focused: false,
                #[cfg(target_os = "linux")]
                picker_scale_anchor: None,
                after_close: None,
                deliver_result: None,
                inserting: false,
                home_result: None,
                overlaps: vec![],
                workspace,
                prefs,
                recovery: Recovery::default(),
                capture_interruptions: Vec::new(),
                capture_route_lost: false,
                detail: None,
                queue: vec![],
                import_queue: ImportQueue::default(),
                skipped_imports: vec![],
                skipped_import_page: 0,
                session_results: vec![],
                notes_results: vec![],
                note_detail: None,
                opening_detail: None,
                opening_note: None,
                discard_note_confirmation: None,
                viewing_session: false,
                history: Search::default(),
                recents: Search::default(),
                sequence: 0,
                caption: String::new(),
                hud_finishing: hud::Finishing::default(),
                finishing_takes: HashSet::new(),
                caption_status: String::new(),
                speaker_caption: None,
                levels: vec![],
                meter_sequence: 0,
                warning: None,
                message_menu: None,
                message_menu_serial: 0,
                main_size: Size::new(1150., 760.),
                reminder: None,
                reminder_client: None,
                launch_args,
                pending_handshake,
                platform_notice: String::new(),
                shortcut_notice: String::new(),
                transfer: None,
                model_picker: None,
                settings_picker: None,
                model_invoker: None,
                speaker_model: None,
                speaker_labels: vec![],
                audio_tracks: vec![],
                detail_audio: Default::default(),
                delete_confirmation: None,
                deleting_history: None,
                retranscribing: None,
                labeling: None,
                system_dark: false,
                quit_dialog: None,
                quit_invoker: None,
                quitting: false,
                updates,
                update_confirm_dialog: None,
                update_invoker: None,
                update_sequence: crate::update_runtime::NOTIFICATION_UPDATE_SEQUENCE_BASE,
                #[cfg(test)]
                startup_exit_requested: exit_for_startup,
            },
            Task::batch(tasks),
        )
    }

    #[cfg(test)]
    pub(crate) fn has_runtime(&self) -> bool {
        self.runtime.is_some()
    }

    /// AppKit menu registration needs a running application on its main thread. The first window-open event supplies that boundary on every platform.
    fn register_platform(&mut self) {
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        let Some((options, sender)) = runtime.registration.take() else {
            return;
        };
        let bindings = self.prefs.bindings();
        match PlatformActions::start_with_bindings(options, bindings, sender) {
            Ok(actions) => {
                self.workspace.can_tray = actions.availability.tray_available;
                if options.tray && !self.workspace.can_tray {
                    self.platform_notice = "No system tray; use the workspace or HUD.".to_owned();
                }
                let failures = actions.availability.shortcut_failures.clone();
                self.prefs.set_rebinding_available(options.shortcuts);
                runtime.platform = Some(actions);
                if options.shortcuts {
                    self.update_shortcut_status(&failures);
                }
            }
            Err(e) => {
                self.platform_notice = format!("Desktop integration unavailable: {e}");
                self.prefs.set_shortcut_status(self.platform_notice.clone());
            }
        }
    }

    fn update_shortcut_status(&mut self, failures: &[(Shortcut, String)]) {
        self.workspace.shortcut = if failures.iter().any(|(key, _)| *key == Shortcut::Record) {
            String::new()
        } else {
            self.prefs.bindings().get(Shortcut::Record).map_or_else(String::new, |chord| chord.to_string())
        };
        self.shortcut_notice = failures
            .iter()
            .map(|(key, reason)| format!("{key:?} shortcut unavailable: {reason}"))
            .collect::<Vec<_>>()
            .join(" ");
        self.prefs.set_shortcut_status(if failures.is_empty() {
            "All configured shortcuts are registered.".into()
        } else {
            self.shortcut_notice.clone()
        });
    }

    pub(crate) fn dark(&self) -> bool {
        self.prefs.appearance().unwrap_or(self.system_dark)
    }
    pub(crate) fn progress_bar_style(&self) -> crate::progress::ProgressBarStyle {
        self.prefs.progress_bar_style()
    }
    fn theme(&self) -> Theme {
        workspace::theme(self.dark())
    }
    fn title(&self, id: window::Id) -> String {
        if self.update_confirm_dialog == Some(id) {
            "Utterlane — Update".into()
        } else if self.quit_dialog == Some(id) {
            "Quit Utterlane".into()
        } else if self.import_options.as_ref().is_some_and(|dialog| dialog.id == id) {
            "Utterlane · Import options".into()
        } else if self.recording_setup.as_ref().is_some_and(|dialog| dialog.id == id) {
            "Utterlane · Recording setup required".into()
        } else if self.hud == Some(id) {
            "Utterlane · Floating controls".into()
        } else if self.settings == Some(id) {
            "Utterlane · Settings".into()
        } else if self.picker == Some(id) {
            "Utterlane · Recent transcripts".into()
        } else {
            format!("Utterlane · {:?}", self.workspace.page)
        }
    }
    fn send(&mut self, request: Request) {
        if self.quitting {
            return;
        }
        if !self.try_send(request) {
            self.workspace.notice =
                "Workspace service unavailable. Close and reopen Utterlane.".into();
        }
    }
    fn try_send(&self, request: Request) -> bool {
        !self.quitting && self.runtime.as_ref().is_some_and(|runtime| runtime.tx.send(request).is_ok())
    }
    fn periodic_period(&self) -> Option<Duration> {
        let confirmation = (self.discard_confirmation.deadline().is_some()
            || self.hud_cancel_confirmation.deadline().is_some())
            .then_some(Duration::from_millis(120));
        let activity = (self.transfer.is_some()
            || self.prefs.reminder_pending()
            || self.detail_audio.polling())
            .then_some(Duration::from_millis(120));
        [confirmation, activity, self.hud_poll_period()]
            .into_iter()
            .flatten()
            .min()
    }
    fn subscriptions(&self) -> Subscription<Message> {
        let periodic = self.periodic_period();
        // Wake once at the earliest healthy estimate's monotone expiry boundary, including active imports.
        // When every estimate is already unavailable or the work finishes, this subscription disappears.
        let now = std::time::Instant::now();
        let hud_stale = self
            .hud_finishing
            .visible(self.workspace.can_stop)
            .and_then(|take| take.stale_deadline(now));
        let import_stale = self.import_queue.jobs.iter()
            .filter(|job| job.stage == ImportStage::Decoding)
            .filter_map(|job| job.audio.stale_at())
            .filter(|deadline| *deadline > now)
            .min();
        let stale_deadline = match (hud_stale, import_stale) {
            (Some(hud), Some(import)) => Some(hud.min(import)),
            (hud, import) => hud.or(import),
        };
        let stale = stale_deadline.map(|deadline| {
            let delay = deadline
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            iced::time::every(delay).with(deadline).map(|_| Message::Tick)
        });
        // Keep the copied acknowledgment transient without a blocking timer.
        // The subscription exists only while the chip is visible and clears it
        // once; the next rebuild drops the subscription.
        let copied = self
            .message_menu
            .as_ref()
            .filter(|menu| menu.copied)
            .map(|menu| {
                let serial = menu.serial;
                iced::time::every(Duration::from_millis(1800))
                    .with(serial)
                    .map(|(serial, _)| Message::MessageCopiedExpired(serial))
            });
        Subscription::batch([
            periodic.map_or_else(Subscription::none, |period| {
                iced::time::every(period).map(|_| Message::Tick)
            }),
            stale.map_or_else(Subscription::none, |stale| stale),
            copied.map_or_else(Subscription::none, |copied| copied),
            self.hud.zip(self.hud_motion_period()).map_or_else(Subscription::none, |(id, period)| {
                iced::time::every(period).with(id).map(|(id, _)| Message::HudEvent(id, hud::Event::Pulse))
            }),
            if self.recording_started.is_some() && self.recording_clock_visible() {
                iced::time::every(Duration::from_secs(1)).map(|_| Message::RecordingClock)
            } else {
                Subscription::none()
            },
            window::close_events().map(Message::Closed),
            window::resize_events().map(|(id, size)| Message::Resize(id, size)),
            iced::system::theme_changes().map(Message::Theme),
            iced::event::listen_with(|event, status, id| match event {
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::Escape),
                    repeat: false,
                    modifiers,
                    ..
                }) if modifiers.is_empty() && status == iced::event::Status::Ignored =>
                    Some(Message::Escape(id, std::time::Instant::now())),
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    repeat: false,
                    ..
                }) if status == iced::event::Status::Ignored =>
                    Some(Message::Key(id, key, modifiers, std::time::Instant::now())),
                iced::Event::Window(window::Event::CloseRequested) if status == iced::event::Status::Ignored =>
                    Some(Message::Close(id)),
                iced::Event::Window(window::Event::Moved(p)) => Some(Message::HudEvent(id,hud::Event::Moved(p))),
                iced::Event::Window(window::Event::Rescaled(_)) => Some(Message::HudEvent(id,hud::Event::Rescaled)),
                iced::Event::Window(window::Event::Focused) if status == iced::event::Status::Ignored =>
                    Some(Message::HudEvent(id,hud::Event::Keyboard(true))),
                iced::Event::Window(window::Event::Unfocused) if status == iced::event::Status::Ignored =>
                    Some(Message::HudEvent(id,hud::Event::Keyboard(false))),
                iced::Event::Mouse(iced::mouse::Event::CursorEntered) => Some(Message::HudEvent(id,hud::Event::Hover(true))),
                iced::Event::Mouse(iced::mouse::Event::CursorLeft) => Some(Message::HudEvent(id,hud::Event::Hover(false))),
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => Some(Message::HudEvent(id,hud::Event::Release)),
                _ => None,
            }),
        ])
    }
    fn view(&self, id: window::Id) -> Element<'_, Message> {
        if self.update_confirm_dialog == Some(id) {
            let confirmation = self
                .updates
                .as_ref()
                .and_then(|center| center.view().confirmation);
            let body: Element<'_, Message> = match confirmation {
                Some(confirmation) => {
                    crate::update_center_view::update_confirmation_dialog(&confirmation)
                        .map(Message::Preferences)
                }
                None => iced::widget::container(iced::widget::text(
                    "The update confirmation is no longer available.",
                ))
                .padding(22)
                .into(),
            };
            return surfaces::ordered_dialog(body, id, true, false);
        }
        if self.quit_dialog == Some(id) {
            use iced::widget::{column, container, row, text};
            let cancel = workspace::named_action_button(
                QUIT_CANCEL,
                workspace::standard_button_widget("Cancel", workspace::Look::Command, false),
                Some(Message::Close(id)),
            );
            let quit = workspace::named_action_button(
                QUIT_CONFIRM,
                workspace::standard_button_widget("Quit Utterlane", workspace::Look::Danger, false),
                Some(Message::ConfirmQuit(id)),
            );
            let body = container(column![
                text("Quit Utterlane?").size(22),
                text("Any active recording will stop. Recoverable audio is kept according to your settings.").size(15),
                container(row![cancel, quit].spacing(8)).id("quit-controls"),
            ].spacing(15)).padding(22).into();
            return surfaces::ordered_dialog(body, id, true, false);
        }
        if let Some(dialog) = &self.recording_setup
            && id == dialog.id
        {
            use iced::widget::{column, container, row, text};
            let (action, _) = surfaces::recording_setup_action(dialog.issue);
            let close = workspace::named_action_button(
                RECORDING_SETUP_CANCEL,
                workspace::standard_button_widget("Cancel", workspace::Look::Command, false),
                Some(Message::Close(id)),
            );
            let settings = workspace::named_action_button(
                RECORDING_SETUP_OPEN,
                workspace::standard_button_widget(action, workspace::Look::Primary, false),
                Some(Message::OpenRecordingSetup),
            );
            let body = container(
                column![
                    text("Recording setup required").size(22),
                    text(dialog.issue.message()),
                    row![close, settings].spacing(8),
                ]
                .spacing(15),
            )
            .padding(22)
            .id(RECORDING_SETUP_SCOPE)
            .into();
            return surfaces::ordered_dialog(body, id, true, false);
        }
        if let Some(dialog) = self.import_options.as_ref().filter(|dialog| dialog.id == id) {
            return surfaces::ordered_dialog(
                surfaces::import_options(&dialog.paths, dialog.speakers, self.speaker_model.is_some(), id),
                id,
                true,
                false,
            );
        }
        if Some(id) == self.settings {
            return surfaces::ordered_dialog(self.prefs.view().map(Message::Preferences), id, true, false);
        }
        if Some(id) == self.picker {
            return surfaces::ordered_dialog(surfaces::search(&self.recents, Some((id, self.picker_global))), id, true, true);
        }
        if Some(id) == self.hud {
            return surfaces::hud(self);
        }
        let opened_note = self.note_detail.as_ref().and_then(|(id, entry)| {
            self.notes_results.iter().find(|row| row.id == *id).map(|row| (row, entry.as_str()))
        });
        let body = if let Some((note, entry)) = opened_note {
            surfaces::note_detail(note, entry, self.discard_note_confirmation.as_ref() == Some(&note.id))
        } else if self.detail.is_some() {
            surfaces::detail(self)
        } else if self.viewing_session {
            surfaces::session_results(&self.session_results, &self.notes_results)
        } else {
            match self.workspace.page {
                Page::Home => workspace::home_page(
                    &self.workspace,
                    &self.prefs,
                    self.has_speaker_model(),
                    self.dark(),
                ).map(Message::Workspace),
                Page::Guide => workspace::page_with_preferences(
                    &self.workspace,
                    Some(&self.prefs),
                    self.dark(),
                ).map(Message::Workspace),
                Page::History => surfaces::history_with_style(
                    &self.history,
                    &self.import_queue,
                    self.progress_bar_style(),
                ),
                Page::Imports => surfaces::imports(self),
                _ => workspace::page_with_preferences(
                    &self.workspace,
                    Some(&self.prefs),
                    self.dark(),
                ).map(Message::Workspace),
            }
        };
        let body = workspace::shell(
            &self.workspace,
            surfaces::main_body(self, body),
            Message::Workspace,
            self.dark(),
        );
        let body = iced::widget::container(body).id(workspace::FOCUS_SCOPE);
        let body = if let Some(dialog) = &self.delete_confirmation {
            iced::widget::stack![workspace::covered(body.into()), surfaces::delete_confirmation(dialog)].into()
        } else {
            iced::widget::stack![body].into()
        };
        // Keep this layer in every main-window frame. Its children are inert
        // when the menu is closed, so opening one cannot reset the body's focus,
        // caret or scroll state.
        let body = self.message_menu_layer(body, id);
        surfaces::ordered_dialog(body, id, self.delete_confirmation.is_some(), false)
    }
    pub(crate) fn finishing_count(&self) -> usize {
        self.finishing_takes.len()
    }

    /// The newest stopped take that is still finalizing. Both the workspace and the HUD read the
    /// same measured-progress projection; there is no remaining-time estimate.
    pub(crate) fn finishing_progress(&self) -> Option<hud::FinishingDisplay> {
        self.finishing_progress_at(std::time::Instant::now())
    }

    pub(crate) fn finishing_progress_at(&self, now: std::time::Instant) -> Option<hud::FinishingDisplay> {
        let take = self.hud_finishing.visible(self.workspace.can_stop)?;
        Some(take.display_at(now))
    }

    fn refresh_search(&mut self, picker: bool, more: bool) {
        let existing = if picker {
            self.recents.pending
        } else {
            self.history.pending
        };
        if let Some(id) = existing {
            self.send(Request::CancelSearch(id));
        }
        let search = if picker {
            &mut self.recents
        } else {
            &mut self.history
        };
        self.sequence += 1;
        search.pending = Some(self.sequence);
        search.append = more;
        if !more {
            search.rows.clear();
            search.first_older = None;
            search.has_more = false;
            search.unavailable = 0;
            search.recents_hidden_rows = None;
        }
        let request_id = self.sequence;
        let query = search.query.clone();
        let offset = search.rows.len();
        let request = if picker {
            Request::SearchHistory {
                request_id,
                query,
                offset,
                limit: 8,
                imports_only: false,
            }
        } else {
            Request::SearchLibrary {
                request_id,
                query,
                offset,
                limit: 40,
                filter: search.filter,
            }
        };
        self.send(request);
    }
    #[cfg(not(target_os = "macos"))]
    fn open_hud(&mut self, reveal: bool) -> Task<Message> {
        #[cfg(target_os = "linux")]
        if let Some(renderer) = platform_actions::gnome_hud::Renderer::current() {
            return self.open_gnome_hud(renderer, !reveal);
        }
        if let Some(id) = self.hud {
            if self.hud_top_most_lost
                && !self.hud_state.keyboard_controlled()
                && !self.quitting
            {
                // The monitor audit already saw the band lost more than once.
                // This explicit Show is the user's evidence that the HUD is not
                // visible, so recreate it with top-most set at creation.
                self.hud_top_most_lost = false;
                self.hud_top_most_failures = 0;
                self.hud_recreate = Some(id);
                return self.close(id);
            }
            return self.hud_event(
                id,
                if reveal {
                    hud::Event::CaptureReveal
                } else {
                    hud::Event::Show
                },
            );
        }
        self.hud_top_most_failures = 0;
        self.hud_top_most_lost = false;
        let scale = self.prefs.hud_scale();
        let mut output = if self.hud_has_output() {
            self.hud_state.output.max(24.)
        } else {
            0.
        };
        if self.hud_state.scale_menu {
            output += hud::SCALE_MENU_HEIGHT;
        }
        let (size,position) = self.hud_state.initial_window(self.workspace.mode == "Lecture",scale,output);
        self.hud_state.reopen();
        let (id, open) = window::open(window::Settings {
            size,
            visible: false,
            transparent: true,
            position,
            min_size: Some(Size::new(28.0 * scale, 28.0 * scale)),
            decorations: false,
            level: window::Level::AlwaysOnTop,
            exit_on_close_request: false,
            ..Default::default()
        });
        self.hud = Some(id);
        open.then(move |_| {
            window::run(id, |w| {
                platform_actions::configure_hud(w)?;
                platform_actions::show_hud(w)
            })
            .then(move |result| {
                let ready = result.is_ok();
                let shown = Task::done(Message::HudShown(id, result.map_err(|e| e.to_string())));
                // On X11, winit must own the map so its visibility handler does not undo it.
                if cfg!(target_os = "linux") && ready {
                    window::set_mode(id, window::Mode::Windowed).chain(shown)
                } else {
                    shown
                }
            })
        })
    }
    fn workspace_invoker(&self, control: &'static str) -> WorkspaceInvoker {
        WorkspaceInvoker {
            target: FocusReturn { window: self.main, scope: workspace::FOCUS_SCOPE, control },
            page: self.workspace.page,
            detail: self.detail.as_ref().map(|detail| detail.id.clone()),
            note: self.note_detail.as_ref().map(|(id, _)| id.clone()),
            recovery: (control == surfaces::RECOVERY_SETTINGS_ID).then(|| self.recovery.id.clone()),
            guide_step: self.workspace.guide.step(),
            session_results: self.viewing_session,
        }
    }

    fn invalidate_workspace_invokers(&mut self) {
        self.settings_invoker = self.settings_invoker.take().filter(|invoker| invoker.target.window != self.main);
        self.quit_invoker = None;
    }

    fn restore_invoker(&self, invoker: Option<WorkspaceInvoker>) -> Task<Message> {
        let Some(invoker) = invoker else { return Task::none() };
        let target = invoker.target;
        if target.window == self.main {
            if self.main_hidden || self.workspace.page != invoker.page
                || self.detail.as_ref().map(|detail| &detail.id) != invoker.detail.as_ref()
                || self.note_detail.as_ref().map(|(id, _)| id) != invoker.note.as_ref()
                || invoker.recovery.as_ref().is_some_and(|id| *id != self.recovery.id || self.recovery.busy)
                || self.workspace.guide.step() != invoker.guide_step
                || self.viewing_session != invoker.session_results
            {
                return Task::none();
            }
        } else if self.hud != Some(target.window) {
            return Task::none();
        }
        let focus = workspace::focus_in(target.scope, target.control);
        if target.window == self.main {
            workspace::focus_target_exists(target.scope, target.control).then(move |_| {
                window::gain_focus(target.window).chain(workspace::focus_in(target.scope, target.control))
            })
        } else {
            // The HUD is nonactivating. Returning a widget highlight must not forcibly activate it.
            focus
        }
    }

    fn open_settings(&mut self, invoker: Option<WorkspaceInvoker>) -> Task<Message> {
        if self.runtime.is_none() || self.quitting {
            return Task::none();
        }
        if let Some(dialog) = self.quit_dialog {
            return window::gain_focus(dialog).chain(workspace::focus_in("quit-controls", QUIT_CANCEL));
        }
        if let Some(id) = self.settings {
            // Another open command does not create a new Settings visit or replace its return target.
            if self.model_picker.is_some() || self.settings_picker.is_some() {
                return Task::none();
            }
            return window::gain_focus(id);
        }
        let (id, open) = window::open(window::Settings {
            size: Size::new(880.0, 650.0),
            min_size: Some(Size::new(360.0, 300.0)),
            position: window::Position::Centered,
            exit_on_close_request: false,
            ..Default::default()
        });
        self.settings = Some(id);
        self.prefs.set_return_to_guide(invoker.as_ref().is_some_and(|entry| {
            entry.target.window == self.main && entry.page == Page::Guide
        }));
        self.settings_invoker = invoker;
        open.then(|_| workspace::focus_in(preferences::SETTINGS_FOCUS_SCOPE, preferences::SETTINGS_CLOSE_ID))
    }

    /// The tray Settings entry reaches exactly the surface the in-app control opens, then
    /// asks the desktop to raise the application and that window. It never restores the
    /// workspace, starts capture or moves HUD keyboard control, so a take in progress keeps
    /// its own focus and delivery target.
    fn open_settings_from_tray(&mut self) -> Task<Message> {
        let invoker = self.workspace_invoker(workspace::SETTINGS_BUTTON_ID);
        let opened = self.open_settings(Some(invoker));
        let Some(id) = self.settings else {
            // The surface was refused (quitting or no service), so there is nothing to
            // raise and the refusal stays visible through the ordinary notice.
            return opened;
        };
        if self.quitting || self.model_picker.is_some() || self.settings_picker.is_some() {
            // `open_settings` refuses during shutdown and while its own file picker is in
            // front; raising the window then would fight the dialog or the shutdown path.
            return opened;
        }
        opened.chain(Self::activate_settings(id))
    }

    /// Run the native activation after the Settings window exists. Each desktop decides
    /// how far it can go: AppKit activates the application and orders the window front,
    /// Windows takes the foreground within its lock rules, and an X11 window manager may
    /// refuse the request; a Wayland toplevel has no activation request of its own.
    fn activate_settings(id: window::Id) -> Task<Message> {
        window::run(id, |window| platform_actions::activate_window(window)).map(|result| {
            match result {
                Ok(Activation::Activated | Activation::Requested | Activation::Unavailable) => {
                    Message::Idle
                }
                Err(error) => Message::Error(format!(
                    "Settings opened, but its window could not be raised: {error}"
                )),
            }
        })
    }
    fn show_recording_setup(&mut self, setup: RecordingSetup, origin: CaptureOrigin) -> Task<Message> {
        self.workspace.notice = setup.message().into();
        if self.quitting {
            return Task::none();
        }
        if let Some(dialog) = &mut self.recording_setup {
            dialog.issue = setup;
            return window::gain_focus(dialog.id);
        }
        let (id, open) = window::open(window::Settings {
            size: Size::new(460.0, 182.0),
            min_size: Some(Size::new(340.0, 182.0)),
            position: window::Position::Centered,
            exit_on_close_request: false,
            resizable: false,
            ..Default::default()
        });
        self.recording_setup = Some(RecordingSetupDialog { id, issue: setup, origin });
        open.then(|_| workspace::focus_in(RECORDING_SETUP_SCOPE, RECORDING_SETUP_CANCEL))
    }
    fn open_import_options(&mut self, paths: Vec<PathBuf>, invoker: Option<WorkspaceInvoker>) -> Task<Message> {
        if self.runtime.is_none() || self.quitting || paths.is_empty() {
            return Task::none();
        }
        if let Some(dialog) = &self.import_options {
            return window::gain_focus(dialog.id);
        }
        let (id, open) = window::open(window::Settings {
            size: Size::new(560.0, 380.0),
            min_size: Some(Size::new(380.0, 320.0)),
            position: window::Position::Centered,
            exit_on_close_request: false,
            resizable: true,
            ..Default::default()
        });
        self.import_options = Some(ImportOptionsDialog { id, paths, speakers: false });
        self.import_invoker = invoker;
        let first = if self.speaker_model.is_some() {
            surfaces::IMPORT_OPTIONS_SPEAKERS
        } else {
            surfaces::IMPORT_OPTIONS_CANCEL
        };
        open.then(move |_| workspace::focus_in(surfaces::IMPORT_OPTIONS_SCOPE, first))
    }
    fn finish_import_options(&mut self, id: window::Id, confirm: bool) -> Task<Message> {
        let Some(dialog) = self.import_options.as_ref().filter(|dialog| dialog.id == id) else {
            return Task::none();
        };
        let request = if confirm {
            match import_options_request(dialog, self.speaker_model.as_ref()) {
                Some(request) => Some(request),
                None => {
                    self.workspace.notice = "Choose a local speaker model before enabling Meeting labels.".into();
                    return Task::none();
                }
            }
        } else {
            None
        };
        self.import_options = None;
        let invoker = self.import_invoker.take();
        let restore = window::close(id).chain(self.restore_invoker(invoker));
        if let Some(request) = request {
            self.send(request);
        }
        restore
    }
    fn open_picker(
        &mut self,
        global: bool,
        pointer: Option<PointerAnchor>,
    ) -> Task<Message> {
        if self.picker.is_some()
            || self.after_close.is_some()
            || self.deliver_result.is_some()
            || self.inserting
        {
            return Task::none();
        }
        self.picker_global = global;
        self.picker_focused = false;
        #[cfg(target_os = "linux")]
        {
            self.picker_scale_anchor = pointer;
        }
        self.recents = Search::default();
        self.refresh_search(true, false);
        let (id, open) = window::open(window::Settings {
            size: Size::new(RECENTS_WIDTH as f32, RECENTS_HEIGHT as f32),
            decorations: false,
            resizable: false,
            position: window::Position::Centered,
            level: window::Level::AlwaysOnTop,
            exit_on_close_request: false,
            ..Default::default()
        });
        self.picker = Some(id);
        open.then(move |_| {
            let placement = pointer.map_or_else(Task::none, |anchor| Self::place_recents(id, anchor));
            Task::batch([placement, workspace::focus_in(surfaces::RECENTS_PANE, "recent-search")])
        })
    }

    #[cfg(target_os = "linux")]
    fn place_recents(id: window::Id, anchor: PointerAnchor) -> Task<Message> {
        // On native X11 these are root pixels; ask the toolkit to move the managed window in its logical coordinates. A Wayland session supplies no native X11 anchor.
        window::scale_factor(id).then(move |scale| {
            let pixels = |logical| (logical as f32 * scale).ceil() as u32;
            let Some((x, y, w, h)) = anchor.placement(pixels(RECENTS_WIDTH), pixels(RECENTS_HEIGHT)) else {
                return Task::none();
            };
            window::resize(id, Size::new(w as f32 / scale, h as f32 / scale))
                .chain(window::move_to(id, iced::Point::new(x as f32 / scale, y as f32 / scale)))
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn place_recents(id: window::Id, anchor: PointerAnchor) -> Task<Message> {
        window::run(id, move |w| platform_actions::place_picker(w, anchor, RECENTS_WIDTH, RECENTS_HEIGHT))
            .map(|result| match result {
                Ok(()) => Message::Idle,
                Err(e) => Message::Error(format!("Picker opened at its default position: {e}")),
            })
    }

    fn accept_recent(&mut self, picker: window::Id, id: String) -> Task<Message> {
        if self.picker != Some(picker) || !self.picker_focused || self.quitting
            || !self.recents.rows.iter().any(|row| row.0 == id)
        {
            return Task::none();
        }
        self.after_close = Some((picker, id));
        self.close(picker)
    }
    fn restore(&mut self) -> Task<Message> {
        self.main_hidden = false;
        window::set_mode(self.main, window::Mode::Windowed)
            .chain(window::minimize(self.main, false))
            .chain(window::gain_focus(self.main))
    }

    fn focus_correction(&mut self) -> Task<Message> {
        self.prefs.take_correction_focus().map_or_else(Task::none, |control| {
            workspace::focus_in(preferences::SETTINGS_FOCUS_SCOPE, control)
        })
    }
    fn request_quit(&mut self, invoker: Option<WorkspaceInvoker>) -> Task<Message> {
        if self.quitting {
            return Task::none();
        }
        if let Some(dialog) = self.quit_dialog {
            return window::gain_focus(dialog);
        }
        let (id, open) = window::open(window::Settings {
            size: Size::new(460., 208.),
            position: window::Position::Centered,
            resizable: false,
            exit_on_close_request: false,
            ..Default::default()
        });
        self.quit_dialog = Some(id);
        self.quit_invoker = invoker;
        open.then(|_| workspace::focus_in("quit-controls", QUIT_CANCEL))
    }
    fn quit(&mut self, show_notice: bool) -> Task<Message> {
        if self.quitting {
            return Task::none();
        }
        self.detail_audio = Default::default();
        #[cfg(target_os = "linux")]
        self.gnome_hud.stop();
        if self
            .runtime
            .as_ref()
            .is_some_and(|r| r.tx.send(Request::Quit).is_ok())
        {
            self.quitting = true;
            #[cfg(target_os = "macos")]
            if let Some(hud) = &self.mac_hud { hud.hide(); }
            if show_notice {
                self.workspace.notice = "Closing · preserving audio and finishing active work".into();
            }
            Task::none()
        } else {
            iced::exit()
        }
    }
    fn close(&mut self, id: window::Id) -> Task<Message> {
        if self.update_confirm_dialog == Some(id) {
            self.update_confirm_dialog = None;
            if let Some(center) = &mut self.updates {
                let _ = center.handle(
                    UpdateUserAction::CancelConfirmation,
                    crate::update_runtime::now_unix(),
                );
            }
            let invoker = self.update_invoker.take();
            let restore = self.restore_update_invoker(invoker);
            let sync = self.sync_update_view();
            return Task::batch([window::close(id), restore, sync]);
        }
        if self.quit_dialog == Some(id) {
            self.quit_dialog = None;
            let invoker = self.quit_invoker.take();
            return window::close(id).chain(self.restore_invoker(invoker));
        }
        if self.recording_setup.as_ref().is_some_and(|dialog| dialog.id == id) {
            let dialog = self.recording_setup.take().unwrap();
            let restore = match dialog.origin {
                CaptureOrigin::Home if !self.main_hidden && self.workspace.page == Page::Home =>
                    workspace::focus_in(workspace::FOCUS_SCOPE, workspace::HOME_RECORD_ID),
                CaptureOrigin::Hud if self.hud.is_some() => workspace::focus_in(hud::FOCUS_SCOPE, hud::RECORD_ID),
                _ => Task::none(),
            };
            return window::close(id).chain(restore);
        }
        if self.import_options.as_ref().is_some_and(|dialog| dialog.id == id) {
            return self.finish_import_options(id, false);
        }
        if self.settings == Some(id) {
            if self.model_picker.is_some() || self.settings_picker.is_some() {
                return Task::none();
            }
            self.prefs.cancel_model_import();
            self.prefs.cancel_hotkey();
            self.prefs.end_visit();
            self.model_invoker = None;
            self.settings = None;
            let invoker = self.settings_invoker.take();
            let close_settings = window::close(id).chain(self.restore_invoker(invoker));
            if let Some(dialog) = self.update_confirm_dialog.take() {
                if let Some(center) = &mut self.updates {
                    let _ = center.handle(
                        UpdateUserAction::CancelConfirmation,
                        crate::update_runtime::now_unix(),
                    );
                }
                self.update_invoker = None;
                let sync = self.sync_update_view();
                return Task::batch([close_settings, window::close(dialog), sync]);
            }
            return close_settings;
        } else if self.picker == Some(id) {
            self.picker = None;
            self.picker_focused = false;
            #[cfg(target_os = "linux")]
            {
                self.picker_scale_anchor = None;
            }
            if let Some(serial) = self.recents.pending.take() {
                self.send(Request::CancelSearch(serial));
            }
        } else if self.hud == Some(id) {
            let leave = self.leave_hud_keyboard_control(id, true).unwrap_or_else(Task::none);
            self.clear_closed_hud_keyboard_visit();
            self.hud = None;
            self.clear_discard_prompt();
            #[cfg(windows)]
            self.sync_discard_key();
            return leave.chain(window::close(id));
        } else if id == self.main {
            self.detail_audio = Default::default();
            return if self.workspace.can_tray && !self.quitting {
                self.main_hidden = true;
                self.invalidate_workspace_invokers();
                window::set_mode(self.main, window::Mode::Hidden)
            } else {
                self.quit(false)
            };
        }
        window::close(id)
    }
    fn service_event(&mut self, event: Update) -> Task<Message> {
        let previous_discard_key = self.prefs.discard_key();
        self.prefs.observe(&event);
        if previous_discard_key != self.prefs.discard_key() {
            self.clear_discard_prompt();
        }
        match event {
            Update::Ready => {
                let handshake = self.pending_handshake.take();
                let mut tasks = Vec::new();
                if let Some(path) = handshake {
                    if crate::update_startup::write_handshake(&path).is_err() {
                        self.workspace.notice =
                            "Update could not be confirmed at startup. The previous version will be restored."
                                .into();
                        return iced::exit();
                    }
                    let _ = crate::update_startup::confirm_startup_commit(&self.root, &path);
                    tasks.push(crate::update_runtime::result_watch(self.root.clone()));
                }
                self.send(Request::HourlyReminders(self.prefs.hourly_reminders()));
                let mut effects = Vec::new();
                if let Some(center) = &mut self.updates {
                    effects = center.startup_effects(crate::update_runtime::now_unix());
                }
                tasks.push(self.execute_update_effects(effects));
                tasks.push(self.sync_update_view());
                return Task::batch(tasks);
            }
            Update::Guide => self.workspace.navigate(Page::Guide),
            Update::OverlapChoices(pairs) => self.overlaps = pairs,
            Update::Options { model, mic, .. } => {
                if let Some(center) = &mut self.updates {
                    center.set_model(model.clone());
                }
                self.workspace.model_name = model
                    .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
                    .unwrap_or_default();
                if !self.workspace.can_stop {
                    self.workspace.route_name = self
                        .prefs
                        .selected_route_label(&self.workspace.mode)
                        .or(mic)
                        .unwrap_or_else(|| "System default microphone".into());
                }
                self.workspace.recognition_status =
                    match (self.prefs.has_speech_engine(), self.workspace.model_name.is_empty()) {
                        (false, _) => "CrispASR unavailable".into(),
                        (true, true) => "Model not configured".into(),
                        (true, false) => "Configured locally".into(),
                    };
            }
            Update::Live(text, status) => {
                self.home_result = None;
                self.workspace.home_finished = false;
                self.workspace.home_status = status;
                self.workspace.home_text = text;
            }
            Update::HomeStarted(id) => {
                self.home_result = Some(id);
                self.workspace.home_finished = false;
                self.workspace.home_text.clear();
                self.workspace.home_status.clear();
                return iced::widget::operation::snap_to(workspace::LIVE_SCROLL, iced::widget::scrollable::RelativeOffset::END);
            }
            Update::HomeLive { append, status } => {
                if !append.is_empty() {
                    if !self.workspace.home_text.is_empty() {
                        self.workspace.home_text.push(' ');
                    }
                    self.workspace.home_text.push_str(&append);
                }
                if let Some(status) = status {
                    self.workspace.home_status = status;
                }
            }
            Update::HomeDiscarded(id) => {
                if !self.workspace.home_finished && self.home_result.as_deref() == Some(id.as_str()) {
                    self.home_result = None;
                    self.workspace.home_text.clear();
                    self.workspace.home_status.clear();
                }
            }
            Update::HudLive(text, status) => {
                self.caption = text;
                self.caption_status = status;
            }
            Update::HudSpeakerCaption(caption) => self.speaker_caption = caption,
            Update::HudProgress { id, progress, at } => self.hud_finishing.progress(&id, progress, at),
            Update::HudSpeakerStarted(id, at) => self.hud_finishing.speaker_started_at(&id, at),
            Update::HudSpeakerProgress { id, completed, total, at } => {
                self.hud_finishing.speaker_progress(&id, completed, total, at)
            }
            Update::HudLiveSpeaker { id, completed, audio_per_wall, finishing, at, .. } => {
                self.hud_finishing.live_speaker(&id, completed, audio_per_wall, finishing, at)
            }
            Update::HudCaption { id, caption } => {
                if self.finishing_takes.insert(id.clone()) {
                    self.hud_finishing.begin_at(id.clone(), caption.clone(), Instant::now());
                }
                self.hud_finishing.caption(&id, caption);
            }
            Update::HudFinished(id) => {
                self.finishing_takes.remove(&id);
                self.hud_finishing.finish(&id);
            }
            Update::ImportQueue(queue) => {
                self.workspace.imports_remaining = queue.jobs.iter()
                    .filter(|file| file.stage != ImportStage::Cancelling).count();
                self.import_queue = queue;
            }
            Update::HomeFinal { id, text, copied } => {
                self.home_result = Some(id);
                self.workspace.home_finished = true;
                self.workspace.home_text = text;
                self.workspace.home_status = if copied {
                    "Copied to clipboard"
                } else {
                    "Transcript ready · select Copy"
                }
                .into();
            }
            Update::Statistics(stats) => self.workspace.set_statistics(&stats),
            Update::CapturePreferences(_) => {
                if !self.workspace.can_stop
                    && let Some(routes) = self.prefs.selected_route_label(&self.workspace.mode)
                {
                    self.workspace.route_name = routes;
                }
            }
            Update::Meter { levels, sequence, warning } => {
                self.levels = levels;
                self.meter_sequence = sequence;
                self.warning = warning;
            }
            Update::HourlyReminder(hour) => {
                if let Some((hour, desktop)) = self.prefs.recording_reminder(hour) {
                    // An OS submission acknowledgment cannot establish that the user saw it. Keep Stop reachable without showing or focusing any window.
                    self.reminder = Some(hour);
                    if let Some(preferences::Effect::Notify(sequence, command)) = desktop {
                        self.notify_reminder(sequence, command);
                    }
                }
            }
            Update::Notice(text) => self.workspace.notice = text,
            Update::CaptureInterrupted(alert) => self.capture_interruptions.push(alert),
            Update::CaptureRouteLost => self.capture_route_lost = true,
            Update::CapturePreservationChecked(generation, preservation) => {
                if let Some(alert) = self.capture_interruptions.iter_mut().find(|alert| alert.generation == generation) {
                    if alert.preservation == service::CapturePreservation::Checking {
                        alert.preservation = preservation;
                    }
                }
            }
            Update::CaptureRecoveryUnavailable(id) => {
                for alert in &mut self.capture_interruptions {
                    if alert.preservation.recovery_id() == Some(id.as_str()) {
                        alert.preservation = service::CapturePreservation::Unavailable;
                    }
                }
            }
            Update::RecordingSetupRequired { setup, origin } => return self.show_recording_setup(setup, origin),
            Update::SkippedImports(reasons) => {
                self.skipped_imports = reasons;
                self.skipped_import_page = 0;
            }
            Update::TrackExportError(text) => {
                // Closing can deliver the error and Quit in one UI tick. Keep the explanation visible until dismissed.
                if self.quitting {
                    rfd::MessageDialog::new()
                        .set_level(rfd::MessageLevel::Error)
                        .set_title("Audio export")
                        .set_description(&text)
                        .show();
                }
                self.workspace.notice = text;
            }
            Update::SessionResults(rows) => {
                if self.detail.as_ref().is_some_and(|d| d.id.starts_with("joined-") && !rows.iter().any(|(id, _)| id == &d.id)) {
                    self.detail = None;
                    self.detail_audio = Default::default();
                    self.delete_confirmation = None;
                    self.workspace.notice = "A source transcript is no longer available. Reopen the remaining takes individually.".into();
                }
                self.session_results = rows;
            }
            Update::NotesResults(rows) => {
                if self.note_detail.as_ref().is_some_and(|(id, _)| !rows.iter().any(|note| &note.id == id)) {
                    self.note_detail = None;
                    self.discard_note_confirmation = None;
                }
                self.notes_results = rows;
            }
            Update::NoteDetail { id, request_id, entry } => {
                if self.viewing_session
                    && self.opening_note.as_ref().is_some_and(|(serial, job)| *serial == request_id && job == &id)
                {
                    self.opening_note = None;
                    match entry {
                        Ok(entry) if self.notes_results.iter().any(|note| note.id == id) => {
                            self.note_detail = Some((id, entry));
                        }
                        Ok(_) => {}
                        Err(error) => self.workspace.notice = error,
                    }
                }
            }
            Update::Capture {
                mode,
                active,
                can_stop,
                can_start,
                ready_to_capture,
                status,
                ..
            } => {
                if !active && self.workspace.active {
                    self.clear_reminder();
                }
                if !active {
                    self.capture_route_lost = false;
                }
                if active {
                    self.recording_started.get_or_insert_with(Instant::now);
                } else {
                    self.recording_started = None;
                }
                self.prefs.reminder_capture(active);
                let was_capturing = self.workspace.can_stop;
                if (!can_stop || !was_capturing)
                    && let Some(routes) = self.prefs.selected_route_label(&mode)
                {
                    self.workspace.route_name = routes;
                }
                if !can_stop {
                    self.hud_state.cancel_hover = false;
                }
                self.workspace.mode = mode;
                self.workspace.active = active;
                self.workspace.can_stop = can_stop;
                self.workspace.can_start = can_start;
                self.workspace.ready_to_capture = ready_to_capture;
                self.workspace.capture_status = status;
                if can_stop && let Some(dialog) = self.recording_setup.take() {
                    // A distinct Start may succeed through another surface while setup is open.
                    return window::close(dialog.id);
                }
            }
            Update::CaptureGeneration(generation) => {
                if self.capture_generation != generation {
                    #[cfg(target_os = "macos")]
                    {
                        // Capture state and meter batches are separate messages. Keep the HUD blank until the new take publishes its own samples.
                        self.levels.clear();
                        self.meter_sequence = 0;
                        self.warning = None;
                    }
                    self.capture_generation = generation;
                    self.clear_discard_prompt();
                }
            }
            #[cfg(target_os = "linux")]
            Update::GnomeHudCapture { generation, active, has_take, can_start, stop_tail } => {
                self.gnome_hud.capture(generation, active, has_take, can_start, stop_tail);
            }
            Update::Catalog { completed, queue } => {
                self.hud_state.catalog(&queue);
                if self.workspace.page == Page::Statistics {
                    self.send(Request::Statistics);
                }
                self.workspace.history = completed;
                self.workspace.history_loaded = true;
                self.queue = queue;
                if self.workspace.page == Page::History {
                    self.refresh_search(false, false);
                }
                if self.picker.is_some() {
                    self.refresh_search(true, false);
                }
            }
            Update::HistoryPage {
                request_id,
                rows,
                has_more,
                unavailable,
            } => {
                let picker = self.recents.pending == Some(request_id);
                let search = if picker { &mut self.recents } else { &mut self.history };
                if search.finish_page(request_id, rows, has_more, unavailable)
                    && (picker && self.picker.is_some() && self.recents.selected.is_none()
                        || !picker && self.workspace.page == Page::History)
                {
                    let (scope, id) = if picker {
                        (surfaces::RECENTS_PANE, "recents-first-older")
                    } else {
                        (workspace::FOCUS_SCOPE, "history-first-older")
                    };
                    return workspace::focus_in(scope, id);
                }
            }
            Update::PickedTranscript {
                request_id,
                id,
                result,
            } => {
                if !self.quitting && self
                    .deliver_result
                    .as_ref()
                    .is_some_and(|(serial, job)| *serial == request_id && job == &id)
                {
                    self.deliver_result = None;
                    let text = match result {
                        Ok(text) => text,
                        Err(err) => {
                            self.workspace.notice = err;
                            return self.restore();
                        }
                    };
                    let paste = self.picker_global;
                    self.inserting = true;
                    return Task::perform(
                        async move {
                            let result = if paste {
                                platform_actions::paste_text(&text)
                            } else if platform_actions::copy_text(&text).is_ok() {
                                platform_actions::Insertion::Submitted
                            } else {
                                platform_actions::Insertion::Fallback(platform_actions::Fallback::ClipboardUnavailable)
                            };
                            (id, text, result)
                        },
                        |(id, text, result)| Message::InsertionFinished(id, text, result),
                    );
                }
            }
            Update::Detail {
                request_id,
                original,
                id,
                transcript_id,
                title,
                info,
                text,
            } => {
                if !self.accept_detail(request_id, &id) {
                    return Task::none();
                }
                self.speaker_labels.clear();
                self.audio_tracks.clear();
                self.detail_audio = Default::default();
                self.delete_confirmation = None;
                self.detail = Some(Detail {
                    original,
                    id: id.clone(),
                    transcript_id: transcript_id.clone(),
                    title,
                    info,
                    text,
                    queued: false,
                    session_only: false,
                    delivery_fallback: false,
                    can_retry_archive: false,
                    versions: Vec::new(),
                    text_pinned: false,
                    audio_pinned: false,
                    audio_cleanup_pending: false,
                    can_pin_transcript: false,
                    can_retranscribe: false,
                    original_model: String::new(),
                    current_model: None,
                });
                // The History worker sends saved labels after the independently usable plain text.
                if !id.starts_with("take-meeting-") {
                    return self.read_labels(transcript_id);
                }
            }
            Update::QueuedDetail {
                request_id,
                original,
                session_only,
                labels,
                id,
                title,
                info,
                text,
            } => {
                if !self.accept_detail(request_id, &id) {
                    return Task::none();
                }
                self.speaker_labels = labels
                    .into_iter()
                    .map(|(start_ms, end_ms, speaker, text)| local_asr::SpeakerSegment {
                        start_ms,
                        end_ms,
                        speaker,
                        text,
                    })
                    .collect();
                self.audio_tracks.clear();
                self.detail_audio = Default::default();
                self.delete_confirmation = None;
                let saved_labels_id = id.clone();
                self.detail = Some(Detail {
                    original,
                    id: id.clone(),
                    transcript_id: id,
                    title,
                    info,
                    text,
                    queued: true,
                    session_only,
                    delivery_fallback: false,
                    can_retry_archive: false,
                    versions: Vec::new(),
                    text_pinned: false,
                    audio_pinned: false,
                    audio_cleanup_pending: false,
                    can_pin_transcript: false,
                    can_retranscribe: false,
                    original_model: String::new(),
                    current_model: None,
                });
                if !session_only {
                    return self.read_labels(saved_labels_id);
                }
            }
            Update::ImportTranscript { id, text } => {
                if let Some(detail) = self.detail.as_mut().filter(|detail| detail.id == id && detail.session_only) {
                    detail.text = text;
                }
            }
            Update::SpeakerLabels { id, segments } => {
                if self.detail.as_ref().is_some_and(|d| d.transcript_id == id && !d.text.is_empty()) {
                    self.speaker_labels = segments
                        .into_iter()
                        .map(
                            |(start_ms, end_ms, speaker, text)| local_asr::SpeakerSegment {
                                start_ms,
                                end_ms,
                                speaker,
                                text,
                            },
                        )
                        .collect();
                }
            }
            Update::SpeakerLabelingFinished { id, error } => {
                if self.labeling.as_ref() == Some(&id) {
                    self.labeling = None;
                }
                if let Some(reason) = error {
                    self.prefs.record_failure(preferences::DiagnosticFailure::SpeakerLabeling);
                    self.workspace.notice = reason;
                }
            }
            Update::ArchiveCapability(_) => (),
            Update::HistoryAudio {
                id,
                transcript_id,
                versions,
                text_pinned,
                audio_pinned,
                audio_cleanup_pending,
                can_pin_transcript,
                can_retranscribe,
                original_model,
                current_model,
                tracks,
                compressed_tracks,
                session_retry,
                playback_tracks,
            } => {
                if let Some(detail) = self
                    .detail
                    .as_mut()
                    .filter(|d| d.id == id && d.transcript_id == transcript_id)
                {
                    use utterlane_desktop::retention::AudioFormat;
                    detail.versions = versions;
                    detail.text_pinned = text_pinned;
                    detail.audio_pinned = audio_pinned;
                    detail.audio_cleanup_pending = audio_cleanup_pending;
                    detail.can_pin_transcript = can_pin_transcript;
                    detail.can_retranscribe = can_retranscribe;
                    detail.original_model = original_model;
                    detail.current_model = current_model;
                    self.audio_tracks = tracks.into_iter().map(|track| (track,if compressed_tracks.contains(&track) { AudioFormat::M4aAacLc } else { AudioFormat::Wav })).collect();
                    detail.can_retry_archive = session_retry;
                    self.detail_audio.metadata = playback_tracks;
                    self.detail_audio.inventory_loaded = true;
                }
            }
            Update::Pinned {
                id,
                transcript_id,
                versions,
                text_pinned,
                audio_pinned,
                result,
            } => {
                if let Some(detail) = self
                    .detail
                    .as_mut()
                    .filter(|d| d.id == id && d.transcript_id == transcript_id)
                {
                    detail.versions = versions;
                    detail.text_pinned = text_pinned;
                    detail.audio_pinned = audio_pinned;
                }
                self.workspace.notice = match result {
                    Ok(message) => message,
                    Err(error) => error,
                };
            }
            Update::HistoryDeleted {
                id,
                scope: _,
                versions,
                has_audio,
                result,
            } => {
                if self.deleting_history.as_deref() == Some(id.as_str()) {
                    self.deleting_history = None;
                }
                if self.delete_confirmation.as_ref().is_some_and(|dialog| dialog.id == id) {
                    self.delete_confirmation = None;
                }
                let selected = self
                    .detail
                    .as_ref()
                    .filter(|detail| detail.id == id)
                    .map(|detail| detail.transcript_id.clone());
                if let Some(selected) = selected {
                    let remain = versions
                        .iter()
                        .find(|version| version.id == selected)
                        .map(|version| version.id.clone())
                        .or_else(|| versions.first().map(|version| version.id.clone()));
                    if let Some(next) = remain {
                        self.open_version(id.clone(), next);
                    } else if has_audio {
                        self.open_result(id.clone(), false);
                    } else {
                        self.detail = None;
                        self.speaker_labels.clear();
                        self.audio_tracks.clear();
                        self.detail_audio = Default::default();
                    }
                }
                self.workspace.notice = match result {
                    Ok(message) => message,
                    Err(error) => error,
                };
            }
            Update::RetranscriptionStarted { id, result, .. } => match result {
                Ok(()) => {
                    self.retranscribing = Some(id);
                    self.workspace.notice =
                        "Re-transcription started. Existing transcript versions remain available."
                            .into();
                }
                Err(error) => {
                    if self.retranscribing.as_deref() == Some(id.as_str()) {
                        self.retranscribing = None;
                    }
                    self.workspace.notice = format!("Could not start re-transcription: {error}");
                }
            },
            Update::RetranscriptionFinished {
                id,
                version_id,
                result,
            } => {
                if self.retranscribing.as_deref() == Some(id.as_str()) {
                    self.retranscribing = None;
                }
                match result {
                    Ok(()) => {
                        self.workspace.notice = "New transcript version ready.".into();
                        if self.detail.as_ref().is_some_and(|detail| {
                            detail.id == id && !detail.queued && !detail.delivery_fallback
                        }) {
                            self.open_version(id, version_id);
                        }
                    }
                    Err(error) => {
                        self.workspace.notice = format!(
                            "Re-transcription failed: {error} Existing transcript versions were kept."
                        );
                    }
                }
            }
            Update::PlaybackReady { id, request, result } => self.detail_audio_ready(&id, request, result),
            Update::TranscriptDeleted { id, result } => {
                if self.deleting_history.as_ref() == Some(&id) { self.deleting_history = None; }
                match result {
                    Ok(()) => {
                        if let Some(detail) = self.detail.as_mut().filter(|detail| detail.transcript_id == id || detail.id == id) {
                            detail.text.clear();
                            detail.info = "Transcript deleted".into();
                            detail.session_only = false;
                            self.speaker_labels.clear();
                        }
                        if self.home_result.as_ref().is_some_and(|job| job == &id || job.is_empty()) {
                            self.home_result = None;
                            self.workspace.home_text.clear();
                            self.workspace.home_finished = false;
                        }
                        self.workspace.notice = "Transcript deleted.".into();
                    }
                    Err(error) => self.workspace.notice = format!("Could not delete the transcript: {error}"),
                }
            }
            Update::HistoryChanged { id } => {
                if self.opening_detail.as_ref().is_some_and(|(_, job)| job == &id) {
                    self.opening_detail = None;
                }
                if self.detail.as_ref().is_some_and(|d| {
                    d.id == id || d.transcript_id == id || d.versions.iter().any(|version| version.id == id)
                }) {
                    self.detail = None;
                    self.speaker_labels.clear();
                    self.audio_tracks.clear();
                    self.detail_audio = Default::default();
                    self.delete_confirmation = None;
                    self.workspace.notice =
                        "Retention changed for this entry. Reopen it to see what remains.".into();
                }
                // A joined Home result has no single History ID. Do not keep its words on screen after one of its possible sources expires.
                if self.workspace.home_finished
                    && self.home_result.as_ref().is_some_and(|job| job == &id || job.is_empty())
                {
                    self.home_result = None;
                    self.workspace.home_text.clear();
                    self.workspace.home_finished = false;
                }
            }
            Update::Recovery {
                id,
                title,
                info,
                text,
                loss,
                can_transcribe,
                can_export,
                export_outcome,
                session_retry,
                speech_setup,
                busy,
                deferred,
            } => {
                let choosing_audio = self.recovery.picker_for_update(&id, can_export, busy);
                let confirming = self
                    .recovery
                    .confirming
                    .take()
                    .filter(|old| *old == id && !busy);
                self.recovery = Recovery {
                    id,
                    title,
                    info,
                    text,
                    loss,
                    can_transcribe,
                    can_export,
                    export_outcome,
                    session_retry,
                    speech_setup,
                    busy,
                    deferred,
                    confirming,
                    choosing_audio,
                };
            }
            Update::ShowHud => return self.open_hud(true),
            Update::Quit => return iced::exit(),
            Update::EngineSummary(summary) => {
                return self.handle_update_event(UpdateEvent::EngineSummary(summary));
            }
            Update::UpdateReadiness(readiness) => {
                return self.handle_update_event(UpdateEvent::Readiness(readiness));
            }
            Update::EngineInstallFinished { request_id, result } => {
                return self.handle_update_event(UpdateEvent::EngineServiceResult {
                    request_id,
                    result,
                });
            }
            _ => {}
        }
        Task::none()
    }
    fn platform_event(&mut self, event: PlatformEvent) -> Task<Message> {
        if self.quitting {
            return Task::none();
        }
        let event = match event {
            #[cfg(windows)]
            PlatformEvent::RecordingDiscard { generation, key, at } => {
                if self.hud.is_some() && self.capture_generation == Some(generation)
                    && discard::virtual_key(self.prefs.discard_key()) == Some(key)
                {
                    return self.discard_pressed(generation, at);
                }
                return Task::none();
            }
            #[cfg(windows)]
            PlatformEvent::RecordingDiscardUnavailable(generation) => {
                if self.capture_generation == Some(generation) {
                    self.platform_notice = "Global recording discard is unavailable. The shortcut works while Utterlane is focused.".into();
                }
                return Task::none();
            }
            #[cfg(target_os = "linux")]
            PlatformEvent::TrayAvailable => {
                self.workspace.can_tray = true;
                return Task::none();
            }
            PlatformEvent::HistoryPicker { pointer } => {
                return self.open_picker(true, pointer);
            }
            PlatformEvent::ShortcutStatus(failures) => {
                self.update_shortcut_status(&failures);
                return Task::none();
            }
            #[cfg(target_os = "macos")]
            PlatformEvent::KeyboardLayoutChanged => {
                if let Some(failures) = self.runtime.as_mut()
                    .and_then(|runtime| runtime.platform.as_mut())
                    .and_then(PlatformActions::refresh_keyboard_layout)
                {
                    self.update_shortcut_status(&failures);
                }
                return Task::none();
            }
            PlatformEvent::Action(action) => action,
        };
        match event {
            Intent::Restore => return self.restore(),
            Intent::Settings => return self.open_settings_from_tray(),
            Intent::ShowHud => return self.open_hud(false),
            Intent::KeyboardControl => {
                #[cfg(target_os = "linux")]
                if self.gnome_hud.keyboard_enter() || self.gnome_hud.uses_wayland_helper() {
                    return Task::none();
                }
                #[cfg(target_os = "macos")]
                return self.mac_keyboard_control();
                #[cfg(not(target_os = "macos"))]
                return self.enter_hud_keyboard_control();
            }
            Intent::ToggleRecording => self.send(Request::Toggle),
            Intent::Notes => self.send(Request::Notes),
            Intent::Recents => return self.open_picker(true, platform_actions::pointer_anchor().ok()),
            Intent::TrayUnavailable => {
                self.workspace.can_tray = false;
                self.platform_notice = "Tray unavailable. Use the workspace controls.".into();
                return self.restore();
            }
            Intent::Quit => return self.request_quit(None),
        }
        Task::none()
    }
    fn tick(&mut self) -> Task<Message> {
        let now = Instant::now();
        let discard_expired = self
            .discard_confirmation
            .deadline()
            .is_some_and(|deadline| now >= deadline);
        let cancel_expired = self
            .hud_cancel_confirmation
            .deadline()
            .is_some_and(|deadline| now >= deadline);
        if discard_expired || cancel_expired {
            if discard_expired {
                self.discard_confirmation.clear();
            }
            if cancel_expired {
                self.hud_cancel_confirmation.clear();
            }
            if self.discard_confirmation.deadline().is_none()
                && self.hud_cancel_confirmation.deadline().is_none()
            {
                self.workspace.discard_warning = None;
            }
            #[cfg(target_os = "macos")]
            self.sync_mac_hud_presentation(false);
        }
        let results: Vec<_> = self
            .reminder_client
            .as_ref()
            .map(|client| client.results().collect())
            .unwrap_or_default();
        for (sequence, outcome) in results {
            if crate::update_runtime::is_update_notification(sequence) {
                if let Some(center) = &mut self.updates {
                    center.notification_result(sequence, outcome);
                }
            } else {
                self.prefs.reminder_result(sequence, outcome);
            }
        }
        let transfer = self.poll_model_transfer();
        let Some(runtime) = &self.runtime else {
            #[cfg(target_os = "macos")]
            return Task::batch(self.mac_panel_updates()).chain(transfer);
            #[cfg(not(target_os = "macos"))]
            return self.sync_hud().chain(transfer);
        };
        let mut updates = Vec::new();
        let mut finished = false;
        while updates.len() < 64 {
            match runtime.updates.try_recv() {
                Ok(update) => updates.push(update),
                Err(TryRecvError::Disconnected) => { finished = true; break; }
                Err(TryRecvError::Empty) => break,
            }
        }
        let intents: Vec<_> = runtime.intents.try_iter().take(16).collect();
        let more = updates.len() == 64 || intents.len() == 16 || (finished && (!updates.is_empty() || !intents.is_empty()));
        if finished && updates.is_empty() && intents.is_empty() {
            // The worker may unwind after accepting Quit. First drain its existing messages, including the outcome of any explicit export.
            if self.quitting {
                return iced::exit();
            }
            if self.workspace.active {
                self.clear_reminder();
                self.prefs.reminder_capture(false);
            }
            self.workspace.can_start = false;
            self.workspace.ready_to_capture = false;
            self.workspace.can_stop = false;
            self.workspace.active = false;
            self.recording_started = None;
            self.capture_generation = None;
            self.clear_discard_prompt();
            self.hud_finishing = hud::Finishing::default();
            self.finishing_takes.clear();
            self.hud_state.catalog(&[]);
            self.workspace.imports_remaining = 0;
            self.import_queue = ImportQueue::default();
            self.workspace.notice =
                "Workspace service stopped. Reopen to inspect saved audio.".into();
            self.prefs.service_stopped();
            #[cfg(target_os = "linux")]
            self.gnome_hud.workspace_closed();
            #[cfg(target_os = "macos")]
            return Task::batch(self.mac_panel_updates()).chain(transfer);
            #[cfg(not(target_os = "macos"))]
            return self.sync_hud().chain(transfer);
        }
        let mut tasks: Vec<_> = updates.into_iter().map(|u| self.service_event(u)).collect();
        tasks.push(transfer);
        tasks.extend(intents.into_iter().map(|i| self.platform_event(i)));
        #[cfg(target_os = "macos")]
        tasks.extend(self.mac_panel_updates());
        #[cfg(target_os = "macos")]
        self.sync_mac_hud_presentation(false);
        #[cfg(target_os = "linux")]
        tasks.extend(self.gnome_hud_updates());
        tasks.push(self.sync_hud());
        if more {
            tasks.push(Task::done(Message::Tick));
        }
        Task::batch(tasks)
    }

    fn clear_discard_prompt(&mut self) {
        self.discard_confirmation.clear();
        self.hud_cancel_confirmation.clear();
        self.hud_state.cancel_hover = false;
        self.workspace.discard_warning = None;
    }

    pub(super) fn clear_hud_cancel_prompt(&mut self) {
        self.hud_cancel_confirmation.clear();
        if self.discard_confirmation.deadline().is_none() {
            self.workspace.discard_warning = None;
        }
    }

    fn hud_cancel_pressed(&mut self, generation: u32, at: std::time::Instant) -> Task<Message> {
        self.hud_cancel_pressed_at(generation, at, std::time::Instant::now())
    }

    fn hud_cancel_pressed_at(
        &mut self,
        generation: u32,
        at: std::time::Instant,
        received: std::time::Instant,
    ) -> Task<Message> {
        if self.capture_generation != Some(generation) || !self.workspace.can_stop {
            self.clear_hud_cancel_prompt();
        } else {
            // Only one deliberate confirmation is armed at a time, so a
            // different HUD or shortcut gesture cannot complete this one.
            self.discard_confirmation.clear();
            if self.hud_cancel_confirmation.press(generation, at, received) {
                self.clear_hud_cancel_prompt();
                self.send(Request::CancelTake { generation });
            } else {
                self.workspace.discard_warning =
                    Some("Click again to cancel recording within 2 s".into());
            }
        }
        #[cfg(target_os = "macos")]
        self.sync_mac_hud_presentation(false);
        self.sync_hud()
    }

    fn discard_pressed(&mut self, generation: u32, at: std::time::Instant) -> Task<Message> {
        use utterlane_desktop::settings::DiscardKey;
        let key = self.prefs.discard_key();
        let received = std::time::Instant::now();
        if self.capture_generation != Some(generation) || key == DiscardKey::Off || received.duration_since(at) > Duration::from_millis(500) {
            self.clear_discard_prompt();
        } else if self.discard_confirmation.press(generation, at, received) {
            self.clear_discard_prompt();
            self.send(Request::DiscardActive { generation, key, at });
        } else {
            self.hud_cancel_confirmation.clear();
            self.workspace.discard_warning = Some(format!(
                "Press {} twice to stop & discard this recording. Press again to confirm.",
                key.to_string().to_uppercase(),
            ));
        }
        #[cfg(target_os = "macos")]
        self.sync_mac_hud_presentation(false);
        self.sync_hud()
    }
    fn pick(&self, kind: Pick) -> Task<Message> {
        let Some(runtime) = &self.runtime else {
            return Task::none();
        };
        Self::picker_task(runtime.tx.clone(), kind, None, rfd::AsyncFileDialog::new())
    }

    fn pick_in_settings(&mut self, kind: Pick, control: &'static str) -> Task<Message> {
        let Some(id) = self.settings else { return Task::none() };
        if self.settings_picker.is_some() || self.model_picker.is_some() {
            return Task::none();
        }
        let Some(tx) = self.runtime.as_ref().map(|runtime| runtime.tx.clone()) else { return Task::none() };
        self.settings_picker = Some((id, control));
        window::run(id, |parent| rfd::AsyncFileDialog::new().set_parent(parent))
            .then(move |dialog| Self::picker_task(tx.clone(), kind.clone(), Some(id), dialog))
    }

    fn picker_task(
        tx: mpsc::Sender<Request>,
        kind: Pick,
        settings: Option<window::Id>,
        dialog: rfd::AsyncFileDialog,
    ) -> Task<Message> {
        if matches!(kind, Pick::Engine) {
            let Some(settings) = settings else { return Task::none() };
            let dialog = dialog.set_title("Choose trusted local CrispASR executable");
            #[cfg(windows)]
            let dialog = dialog.add_filter("Executable", &["exe"]);
            return Task::perform(
                async move { dialog.pick_file().await.map(|file| file.path().to_owned()) },
                move |path| Message::EnginePicked(settings, path),
            );
        }
        if matches!(&kind, Pick::Files | Pick::ImportFolder) {
            return Task::perform(
                async move {
                    match kind {
                        Pick::Files => dialog
                            .set_title("Add audio files")
                            .add_filter("Audio recordings", local_asr::media::IMPORT_EXTENSIONS)
                            .pick_files()
                            .await
                            .map(|files| files.into_iter().map(|file| file.path().to_owned()).collect::<Vec<_>>()),
                        Pick::ImportFolder => dialog
                            .set_title("Add folder of recordings")
                            .pick_folder()
                            .await
                            .map(|folder| vec![folder.path().to_owned()]),
                        _ => unreachable!("import picker filter"),
                    }
                },
                Message::ImportPathsPicked,
            );
        }
        Task::perform(
            async move {
                let request = match kind {
                    Pick::Files | Pick::ImportFolder => unreachable!("import picks open the import options window"),
                    Pick::Notebook => Request::NoteDestination(Destination::Notebook(
                        dialog
                            .set_title("Choose existing notebook")
                            .add_filter("Markdown", &["md"])
                            .pick_file()
                            .await?
                            .path()
                            .into(),
                    )),
                    Pick::NotesFolder => Request::NoteDestination(Destination::Folder(
                        dialog
                            .set_title("Choose Notes folder")
                            .pick_folder()
                            .await?
                            .path()
                            .into(),
                    )),
                    Pick::Track(id, track, format) => Request::ExportTrack {
                        id,
                        track,
                        destination: dialog
                            .set_file_name(format!("track-{}.{}", u32::from(track) + 1, format.extension()))
                            .add_filter(format.extension().to_ascii_uppercase(), &[format.extension()])
                            .save_file()
                            .await?
                            .path()
                            .into(),
                    },
                    Pick::Text { id, queued, file_name } => {
                        let path = dialog
                            .set_file_name(file_name)
                            .save_file()
                            .await?
                            .path()
                            .into();
                        if queued {
                            Request::ExportQueued(id, path)
                        } else {
                            Request::Export(id, path)
                        }
                    }
                    Pick::Note(id) => Request::ExportNote(id, dialog
                        .set_title("Save a copy of the prepared entry")
                        .set_file_name("prepared-entry.md")
                        .save_file()
                        .await?
                        .path()
                        .into()),
                    Pick::Cue(kind) => {
                        let path = dialog
                            .set_title("Choose a short PCM WAV cue")
                            .add_filter("WAV audio", &["wav"])
                            .pick_file()
                            .await?
                            .path()
                            .to_owned();
                        Request::CapturePreference(service::capture_preferences::CapturePreference::CueFile(kind, Some(path)))
                    }
                    Pick::Engine => unreachable!("engine selection uses a controller acknowledgment"),
                };
                tx.send(request).err().map(|_| {
                    "Workspace service stopped before the selection could be used.".to_owned()
                })
            },
            move |error| match settings {
                Some(id) => Message::SettingsPickFinished(id, error),
                None => error.map_or(Message::Idle, Message::Error),
            },
        )
    }

    pub fn has_speaker_model(&self) -> bool {
        self.speaker_model.is_some()
    }

    fn read_labels(&self, id: String) -> Task<Message> {
        use utterlane_desktop::transcription::JobStore;
        let root = self.root.clone();
        Task::perform(
            async move {
                let result = (|| -> io::Result<_> {
                    let store = JobStore::open(&root)?;
                    let Some(plain) = store.result(&id)? else {
                        return Ok(vec![]);
                    };
                    Ok(store.speaker_labels(&id, &plain)?.unwrap_or_default())
                })()
                .map_err(|e| e.to_string());
                (id, result)
            },
            |(id, result)| Message::LabelsReady(id, result),
        )
    }

    fn pick_local_model(&mut self, kind: models::LocalKind) -> Task<Message> {
        let Some(settings) = self.settings else {
            return Task::none();
        };
        if self.transfer.is_some() || self.model_picker.is_some() || self.settings_picker.is_some() || self.prefs.choosing_model_storage()
            || self.prefs.model_selection_busy()
        {
            return Task::none();
        }
        let control = match kind {
            models::LocalKind::CustomSpeech => preferences::Message::PickModel,
            models::LocalKind::Speaker => preferences::Message::PickSpeakerModel,
        }.picker_invoker().unwrap();
        self.model_picker = Some((settings, control));
        window::run(settings, move |parent| {
                let title = match &kind {
                    models::LocalKind::CustomSpeech => "Choose custom speech model",
                    models::LocalKind::Speaker => "Choose optional speaker model",
                };
                let dialog = rfd::AsyncFileDialog::new()
                    .set_title(title)
                    .add_filter("GGUF", &["gguf"])
                    .set_parent(parent);
                (kind, dialog)
            })
            .then(move |(kind, dialog)| Task::perform(
                async move {
                    let file = dialog.pick_file().await?;
                    Some(models::LocalModel { kind, path: file.path().to_owned() })
                },
                move |model| Message::LocalModelPicked(settings, model),
            ))
    }

    fn model_task(&mut self, action: ModelAction) -> Task<Message> {
        if self.transfer.is_some() || self.model_picker.is_some() || self.prefs.choosing_model_storage()
            || self.prefs.model_selection_busy() || self.settings_picker.is_some()
            || self.runtime.is_none() || self.quitting
        {
            return Task::none();
        }
        // Transfer reports are rate-limited by the adapter and are consumed in order, including phase transitions just before completion.
        let (tx, rx) = mpsc::sync_channel(256);
        self.transfer = Some(rx);
        self.prefs.record_transfer(preferences::TransferStage::Preparing);
        let dir = self.root.clone();
        Task::perform(
            async move {
                let tx_progress = tx.clone();
                let progress: models::ProgressSink = std::sync::Arc::new(move |p| {
                    let _ = tx_progress.send(ModelTransfer::Progress(p));
                });
                let result = match action {
                    ModelAction::Activate(entry, settings) => {
                        let id = entry.id.clone();
                        let progress = progress.clone();
                        match models::activate_installed(&dir, &entry, progress) {
                            Ok(None) => ModelTransfer::OfferDownload(id, settings),
                            Ok(Some(model)) => ModelTransfer::Finished(Ok(model)),
                            Err(error) => ModelTransfer::Finished(Err(error)),
                        }
                    }
                    ModelAction::Download(entry) => {
                        let result = models::HfHub::new()
                            .map_err(io::Error::other)
                            .and_then(|hub| models::download_model(&dir, &entry, &hub, progress));
                        ModelTransfer::Finished(result)
                    }
                    ModelAction::Import(model, storage) => {
                        let progress = std::sync::Arc::new(std::sync::Mutex::new(progress));
                        ModelTransfer::Finished(models::import_local(&dir, &model, storage, move |event| {
                            if let Ok(progress) = progress.lock() {
                                progress(event);
                            }
                        }))
                    }
                };
                let _ = tx.send(result);
            },
            |()| Message::ModelWorkFinished,
        )
    }

    fn check_speech_selection(&mut self, request: Request) {
        use preferences::TransferStage;
        self.prefs.record_transfer(TransferStage::CheckingCompatibility);
        if !self.try_send(request) {
            self.prefs.record_transfer(TransferStage::Failed);
        }
    }

    fn poll_model_transfer(&mut self) -> Task<Message> {
        use preferences::TransferStage;
        let mut refresh_readiness = false;
        while let Some(event) = self.transfer.as_ref().map(Receiver::try_recv) {
            match event {
                Ok(ModelTransfer::Progress(progress)) => self.prefs.record_model_progress(progress),
                Ok(ModelTransfer::Finished(result)) => {
                    self.transfer = None;
                    match result {
                        Ok(models::AcquiredModel::Speech(path)) => {
                            self.check_speech_selection(Request::SelectSpeechModel(path));
                            refresh_readiness = true;
                        }
                        Ok(models::AcquiredModel::CopiedSpeech(staged, destination)) => {
                            self.check_speech_selection(Request::SelectCopiedSpeechModel(staged, destination));
                            refresh_readiness = true;
                        }
                        Ok(models::AcquiredModel::Speaker(path)) => {
                            // The verified speaker reference has already been published by its own independent store.
                            self.prefs.set_speaker_model(Some(path.clone()));
                            self.send(Request::SpeakerModel(Some(path.clone())));
                            self.speaker_model = Some(path);
                            self.prefs.record_transfer(TransferStage::Selected);
                            refresh_readiness = true;
                        }
                        Err(error) => {
                            self.prefs.record_transfer(TransferStage::Failed);
                            self.prefs.observe(&Update::Notice(error.to_string()));
                        }
                    }
                }
                Ok(ModelTransfer::OfferDownload(id, settings)) => {
                    self.transfer = None;
                    if self.quitting {
                        self.prefs.record_transfer(TransferStage::Canceled);
                        continue;
                    }
                    if let Some(settings) = settings
                        && self.settings == Some(settings)
                    {
                        let control = preferences::catalog_control_id(&id);
                        self.prefs.offer_model_download(id);
                        if self.prefs.choosing_model_storage() {
                            self.prefs.record_transfer(TransferStage::AwaitingDownload);
                            self.model_invoker = Some(control);
                            return workspace::focus_in(preferences::MODEL_CONFIRM_SCOPE, preferences::MODEL_CANCEL_ID);
                        }
                    } else if self.workspace.page == Page::Guide {
                        self.model_invoker = None;
                        let family = self
                            .prefs
                            .catalog_entry(&id)
                            .map(|entry| entry.family.clone());
                        self.prefs.offer_model_download(id);
                        if self.prefs.choosing_model_storage() {
                            self.prefs.record_transfer(TransferStage::AwaitingDownload);
                            if let Some(family) = family {
                                return workspace::focus_in(
                                    workspace::FOCUS_SCOPE,
                                    crate::model_card::confirm_id(&family),
                                );
                            }
                        }
                    }
                    self.prefs.record_transfer(TransferStage::Canceled);
                }
                Err(TryRecvError::Disconnected) => {
                    self.transfer = None;
                    self.prefs.record_transfer(TransferStage::Failed);
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        if refresh_readiness {
            self.reload_model_catalog()
        } else {
            Task::none()
        }
    }

    fn model_readiness_task(&self) -> Task<Message> {
        let root = self.root.clone();
        Task::perform(
            async move { models::ready_ids(&root).map_err(|error| error.to_string()) },
            Message::ModelReadiness,
        )
    }

    fn reload_model_catalog(&mut self) -> Task<Message> {
        match models::catalog(&self.root) {
            Ok(catalog) => self.prefs.set_model_catalog(catalog),
            Err(error) => self.workspace.notice = format!("Could not read the added-model catalog: {error}"),
        }
        self.model_readiness_task()
    }

    fn open_result(&mut self, id: String, queued: bool) {
        self.detail_audio = Default::default();
        self.delete_confirmation = None;
        self.sequence += 1;
        self.opening_detail = Some((self.sequence, id.clone()));
        self.send(Request::OpenWorkspaceResult { id, queued, request_id: self.sequence });
    }

    fn open_version(&mut self, id: String, transcript_id: String) {
        self.detail_audio = Default::default();
        self.delete_confirmation = None;
        self.sequence += 1;
        self.opening_detail = Some((self.sequence, id.clone()));
        self.send(Request::OpenVersion { id, transcript_id, request_id: self.sequence });
    }

    fn history_delete_choices(&self, detail: &Detail) -> (usize, Vec<HistoryDeleteScope>) {
        let has_text = !detail.text.trim().is_empty() || !detail.versions.is_empty();
        let transcript_count = if detail.versions.is_empty() {
            usize::from(has_text)
        } else {
            detail.versions.len()
        };
        let has_audio = !self.audio_tracks.is_empty() || detail.audio_cleanup_pending;
        let mut choices = Vec::new();
        if has_audio {
            choices.push(HistoryDeleteScope::Audio);
        }
        if has_text {
            choices.push(HistoryDeleteScope::Transcript);
            if transcript_count > 1 {
                choices.push(HistoryDeleteScope::AllTranscripts);
            }
        }
        if has_audio && has_text {
            choices.push(HistoryDeleteScope::AudioAndTranscript);
            if transcript_count > 1 {
                choices.push(HistoryDeleteScope::AudioAndAllTranscripts);
            }
        }
        (transcript_count, choices)
    }

    fn accept_detail(&mut self, request_id: Option<u64>, id: &str) -> bool {
        self.opening_detail.take_if(|(serial, job)| Some(*serial) == request_id && job.as_str() == id).is_some()
    }

    fn workspace_action(&mut self, action: Action) -> Task<Message> {
        match action {
            Action::Navigate(page) => {
                self.invalidate_workspace_invokers();
                self.detail = None;
                self.opening_detail = None;
                self.note_detail = None;
                self.opening_note = None;
                self.discard_note_confirmation = None;
                self.detail_audio = Default::default();
                self.delete_confirmation = None;
                self.viewing_session = false;
                self.workspace.navigate(page);
                if page == Page::History {
                    self.refresh_search(false, false);
                }
                if page == Page::Statistics {
                    self.send(Request::Statistics);
                }
                if page == Page::Guide {
                    return self.focus_guide_step();
                }
                let viewport = match page {
                    Page::History => surfaces::HISTORY_RESULTS,
                    Page::Imports => surfaces::IMPORT_JOBS,
                    _ => workspace::DOCUMENT_SCROLL_ID,
                };
                return iced::widget::operation::snap_to(viewport, iced::widget::scrollable::RelativeOffset::START)
                    .chain(workspace::focus_first_in(workspace::FOCUS_SCOPE, workspace::CONTENT_SCOPE));
            }
            Action::SkipWorkspace => {
                self.workspace.close_drawer();
                return workspace::focus_first_in(workspace::FOCUS_SCOPE, workspace::CONTENT_SCOPE);
            }
            Action::ToggleRail => {
                let was_drawer = self.workspace.drawer_open();
                self.workspace.expanded = !self.workspace.expanded;
                if self.workspace.drawer_open() {
                    return workspace::focus_in(workspace::FOCUS_SCOPE, workspace::SKIP_BUTTON_ID);
                }
                if was_drawer {
                    return workspace::focus_in(workspace::FOCUS_SCOPE, workspace::RAIL_BUTTON_ID);
                }
            }
            Action::Settings => return self.open_settings(Some(self.workspace_invoker(workspace::SETTINGS_BUTTON_ID))),
            Action::Hud => return self.open_hud(false),
            Action::Quit => return self.request_quit(Some(self.workspace_invoker(workspace::QUIT_BUTTON_ID))),
            Action::Tray => {
                let has_tray = self.workspace.can_tray;
                self.main_hidden = true;
                self.invalidate_workspace_invokers();
                return if has_tray {
                    window::set_mode(self.main, window::Mode::Hidden)
                } else {
                    window::minimize(self.main, true)
                };
            }
            Action::Start => self.send(Request::StartFrom(CaptureOrigin::Home)),
            Action::Stop => self.send(Request::Stop),
            Action::Mode(mode) => self.send(Request::Mode(mode)),
            Action::HomeSpeakerLabels(on) => {
                return self.update(Message::Preferences(preferences::Message::Routes(
                    preferences::RouteMessage::Change(
                        utterlane_controller::service::capture_preferences::CapturePreference::MeetingSpeakerLabels(on),
                    ),
                )));
            }
            Action::Open(id) => self.open_result(id, false),
            Action::ImportFiles => {
                self.import_invoker = Some(self.workspace_invoker(workspace::IMPORT_FILES_ID));
                return self.pick(Pick::Files);
            }
            Action::GuideComplete => {
                self.send(Request::Onboard);
                return self.workspace_action(Action::Navigate(Page::Home));
            }
            Action::RecordingPreference(message) => return self.update(Message::Preferences(message)),
            Action::HomeRoutes(mode) => {
                if self.prefs.choosing_model_storage() || self.model_picker.is_some() || self.settings_picker.is_some() {
                    return self.open_settings(None);
                }
                self.prefs.show_home_routes(mode);
                return self.open_settings(Some(self.workspace_invoker(workspace::HOME_ROUTES_ID)));
            }
            Action::SettingsSection(section, invoker) => {
                if self.prefs.choosing_model_storage() || self.model_picker.is_some() || self.settings_picker.is_some() {
                    return self.open_settings(None);
                }
                use preferences::Section::*;
                self.prefs.show(match section {
                    "Models" => Models,
                    "Audio routes" => Audio,
                    "Engine" => Engine,
                    "Vocabulary" => Vocabulary,
                    "Hotkeys" => Hotkeys,
                    "Capture modes" => Capture,
                    "Floating controls" => Floating,
                    "Appearance" => Appearance,
                    "Storage & privacy" => Storage,
                    "Updates" => Updates,
                    "About" => About,
                    _ => General,
                });
                return self.open_settings(Some(self.workspace_invoker(invoker)));
            }
            Action::OpenMessageMenu(id, pointer) => {
                return self.open_message_menu(id, pointer);
            }
            Action::CopyHome => {
                if self.workspace.can_copy_home() {
                    // Session-only and appended transcripts may have no matching History record. Copy exactly the text offered by Home.
                    let text = self.workspace.home_text.clone();
                    return Task::perform(
                        async move { platform_actions::copy_text(&text).map_err(|e| e.to_string()) },
                        Message::TranscriptCopied,
                    );
                }
            }
            Action::HomeScroll(true) => {
                return iced::widget::operation::snap_to(workspace::LIVE_SCROLL, iced::widget::scrollable::RelativeOffset::END);
            }
            Action::HomeScroll(false) => {}
            Action::ResizeHome(height) => self.workspace.home_height = height.clamp(64., 640.),
            Action::GuideTo(step) => {
                self.workspace.guide.go_to(step);
                return self.focus_guide_step();
            }
            Action::GuideBack => {
                self.workspace.guide.back();
                return self.focus_guide_step();
            }
            Action::GuidePractice(action) => self.workspace.guide.practice(action),
            Action::StatisticsFilter(filters) => self.workspace.statistics_filters = filters,
            Action::ReviewUpdate => {
                return self.handle_update_event(UpdateEvent::UserAction(
                    UpdateUserAction::ReviewUpdate,
                ));
            }
            Action::DismissUpdateBanner(component) => {
                return self.handle_update_event(UpdateEvent::UserAction(
                    UpdateUserAction::DismissBanner(component),
                ));
            }
        }
        Task::none()
    }

    fn focus_guide_step(&self) -> Task<Message> {
        iced::widget::operation::snap_to(workspace::DOCUMENT_SCROLL_ID, iced::widget::scrollable::RelativeOffset::START)
            .chain(workspace::focus_in(workspace::FOCUS_SCOPE, workspace::GUIDE_HEADING_ID))
    }

    fn step_hud_scale(&mut self, increase: bool) -> Task<Message> {
        match self.prefs.next_hud_scale(increase) {
            Some(percent) => self.update(Message::Preferences(preferences::Message::HudScale(percent))),
            None => Task::none(),
        }
    }

    /// Resolve one stable message name to the complete text currently presented.
    ///
    /// The HUD caption is deliberately taken from the full caption, not from the
    /// two-line tail the floating surface paints, so "Copy message" never copies
    /// a clipped diagnostic or drops a long transcription error.
    fn message_text(&self, id: &str) -> Option<String> {
        match id {
            workspace::NOTICE_ID => presented_text(&self.workspace.notice),
            workspace::DISCARD_WARNING_ID => self
                .workspace
                .discard_warning
                .as_deref()
                .and_then(presented_text),
            surfaces::PLATFORM_NOTICE_ID => presented_text(&self.platform_notice),
            surfaces::SHORTCUT_NOTICE_ID => presented_text(&self.shortcut_notice),
            surfaces::WARNING_ID => self.warning.as_deref().and_then(presented_text),
            surfaces::RECOVERY_MESSAGE_ID => surfaces::recovery_message(&self.recovery),
            hud::MESSAGE_ID => self.hud_message_text(),
            _ => None,
        }
    }

    /// A cheap existence check, used to close a menu whose message disappeared.
    fn message_target_exists(&self, id: &str) -> bool {
        match id {
            workspace::NOTICE_ID => !self.workspace.notice.trim().is_empty(),
            workspace::DISCARD_WARNING_ID => self
                .workspace
                .discard_warning
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            surfaces::PLATFORM_NOTICE_ID => !self.platform_notice.trim().is_empty(),
            surfaces::SHORTCUT_NOTICE_ID => !self.shortcut_notice.trim().is_empty(),
            surfaces::WARNING_ID => self
                .warning
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            surfaces::RECOVERY_MESSAGE_ID => {
                !self.recovery.id.is_empty()
                    && (!self.recovery.title.trim().is_empty()
                        || !self.recovery.info.trim().is_empty()
                        || self.recovery.export_outcome.is_some())
            }
            hud::MESSAGE_ID => {
                self.capture_interruption().is_some()
                    || self.workspace
                    .discard_warning
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty())
                    || self.hud_caption().is_some()
                    || self.capture_route_warning().is_some()
                    || (self.workspace.active && !self.caption_status.trim().is_empty())
                    || (self.workspace.active
                        && self
                            .speaker_caption
                            .as_deref()
                            .is_some_and(|text| !text.trim().is_empty()))
                    || self
                        .warning
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
            }
            _ => false,
        }
    }

    /// The whole message area in presentation order, with line breaks intact.
    fn hud_message_text(&self) -> Option<String> {
        let mut lines: Vec<&str> = Vec::new();
        let interruption = self.capture_interruption_text();
        if let Some(message) = interruption.as_deref() {
            lines.push(message);
        }
        if let Some(message) = self.capture_route_warning() {
            lines.push(message);
        }
        if let Some(warning) = self.workspace.discard_warning.as_deref() {
            lines.push(warning);
        }
        if let Some(caption) = self.hud_caption() {
            lines.push(caption);
        }
        if self.workspace.active {
            if !self.caption_status.trim().is_empty() {
                lines.push(&self.caption_status);
            }
            if let Some(speaker) = self
                .speaker_caption
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                lines.push(speaker);
            }
        }
        if let Some(warning) = self
            .warning
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        {
            lines.push(warning);
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    pub(crate) fn capture_interruption_text(&self) -> Option<String> {
        self.capture_interruption().map(|alert| {
            let newer = self.workspace.active && self.capture_generation != Some(alert.generation);
            alert.message(newer)
        })
    }

    pub(crate) fn capture_interruption(&self) -> Option<&service::CaptureInterruption> {
        self.capture_interruptions.last()
    }

    pub(crate) fn capture_route_warning(&self) -> Option<&'static str> {
        (self.workspace.active && self.capture_route_lost)
            .then_some("One audio source stopped. Recording continues on another selected source.")
    }

    fn open_message_menu(
        &mut self,
        id: &'static str,
        pointer: Option<Point>,
    ) -> Task<Message> {
        if !self.message_target_exists(id) {
            return Task::none();
        }
        let surface = if id == hud::MESSAGE_ID {
            MenuSurface::Hud
        } else {
            MenuSurface::Main
        };
        self.message_menu_serial += 1;
        self.message_menu = Some(MessageMenu {
            id: id.to_owned(),
            surface,
            anchor: pointer,
            busy: false,
            copied: false,
            error: None,
            serial: self.message_menu_serial,
        });
        let focus = iced::widget::operation::focus(crate::message_menu::COPY_ID);
        if surface == MenuSurface::Hud {
            self.sync_hud().chain(focus)
        } else {
            focus
        }
    }

    fn copy_message(&mut self, id: String) -> Task<Message> {
        let Some(text) = self.message_text(&id) else {
            self.message_menu = None;
            return Task::none();
        };
        let Some(menu) = self.message_menu.as_mut().filter(|menu| menu.id == id) else {
            return Task::none();
        };
        menu.busy = true;
        menu.error = None;
        let serial = menu.serial;
        let surface = menu.surface;
        let done_id = id;
        let copy = Self::copy_to_clipboard(text, move |result| {
            Message::MessageCopied(done_id.clone(), serial, result)
        });
        if surface == MenuSurface::Hud {
            self.sync_hud().chain(copy)
        } else {
            copy
        }
    }

    /// Close an open menu for the window that received Escape, returning focus
    /// to the message that offered it. A different window leaves it untouched.
    fn dismiss_message_menu(&mut self, window: window::Id) -> Option<Task<Message>> {
        let menu = self.message_menu.as_ref()?;
        let belongs = match menu.surface {
            MenuSurface::Main => window == self.main,
            MenuSurface::Hud => self.hud == Some(window),
        };
        if !belongs {
            return None;
        }
        let target = menu.id.clone();
        let surface = menu.surface;
        self.message_menu = None;
        Some(match surface {
            MenuSurface::Main => workspace::focus_in(workspace::FOCUS_SCOPE, target),
            MenuSurface::Hud => self
                .sync_hud()
                .chain(workspace::focus_in(hud::FOCUS_SCOPE, target)),
        })
    }

    /// The one clipboard path for programmatic copies: the platform adapter
    /// first, and the window clipboard only for an unsupported adapter (Wayland).
    fn copy_to_clipboard<F>(text: String, on_done: F) -> Task<Message>
    where
        F: Fn(Result<(), String>) -> Message + Send + 'static,
    {
        Task::future(async move { (platform_actions::copy_text(&text), text) }).then(
            move |(result, text)| {
                if result
                    .as_ref()
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::Unsupported)
                {
                    return iced::clipboard::write::<Message>(text)
                        .chain(Task::done(on_done(Ok(()))));
                }
                Task::done(on_done(result.map_err(|error| error.to_string())))
            },
        )
    }

    /// Home's menu is a popover above the whole page so later content cannot
    /// paint over it. The layer positions stay fixed whether the menu is open or
    /// closed, which preserves the body's focus, caret and scroll state.
    fn message_menu_layer<'a>(
        &'a self,
        body: Element<'a, Message>,
        id: window::Id,
    ) -> Element<'a, Message> {
        let menu = self
            .message_menu
            .as_ref()
            .filter(|menu| id == self.main && menu.surface == MenuSurface::Main);
        let dismiss = menu.map(|_| Message::DismissMessageMenu);
        let slot: Element<'a, Message> = if let Some(menu) = menu {
            let copy =
                (!menu.copied && !menu.busy).then(|| Message::CopyMessage(menu.id.clone()));
            let panel = workspace::message_menu_panel(
                copy,
                menu.error.as_deref(),
                menu.copied,
                false,
                self.dark(),
            );
            let size = Size::new(
                if menu.copied { 150. } else { 220. },
                if menu.copied {
                    40.
                } else if menu.error.is_some() {
                    110.
                } else {
                    52.
                },
            );
            iced::widget::pin(panel)
                .position(message_menu_position(menu.anchor, self.main_size, size))
                .into()
        } else {
            iced::widget::space().height(0).into()
        };
        iced::widget::stack![
            body,
            crate::message_menu::dismiss_on_press(dismiss),
            slot
        ]
        .width(iced::Fill)
        .height(iced::Fill)
        .into()
    }

    fn sync_update_view(&mut self) -> Task<Message> {
        let (view, confirmation, notice) = match self.updates.as_ref() {
            Some(center) => {
                let view = center.view();
                let confirmation = view.confirmation.clone();
                let notice = center.notice().map(str::to_owned);
                (Some(view), confirmation, notice)
            }
            None => (None, None, None),
        };
        let Some(view) = view else {
            return Task::none();
        };
        self.prefs.set_update_notice(notice);
        self.workspace.update_banners = view.banners.clone();
        if let Some(confirmation) = confirmation {
            self.prefs.set_update_view(view);
            if self.update_confirm_dialog.is_some() {
                return Task::none();
            }
            let (id, open) = window::open(window::Settings {
                size: Size::new(540.0, 520.0),
                min_size: Some(Size::new(360.0, 280.0)),
                position: window::Position::Centered,
                resizable: true,
                exit_on_close_request: false,
                ..Default::default()
            });
            self.update_confirm_dialog = Some(id);
            let invoker = self.settings.map(|settings| {
                let control = match confirmation.component {
                    UpdateComponent::App => crate::update_center_view::UPDATE_APP_ACTION_ID,
                    UpdateComponent::Engine => crate::update_center_view::UPDATE_ENGINE_ACTION_ID,
                };
                WorkspaceInvoker {
                    target: FocusReturn {
                        window: settings,
                        scope: preferences::SETTINGS_FOCUS_SCOPE,
                        control,
                    },
                    page: self.workspace.page,
                    detail: self.detail.as_ref().map(|detail| detail.id.clone()),
                    note: self.note_detail.as_ref().map(|(id, _)| id.clone()),
                    recovery: None,
                    guide_step: self.workspace.guide.step(),
                    session_results: self.viewing_session,
                }
            });
            self.update_invoker = invoker;
            return open.then(|_| {
                workspace::focus_in(
                    crate::update_center_view::UPDATE_DIALOG_SCOPE,
                    crate::update_center_view::UPDATE_DIALOG_CANCEL_ID,
                )
            });
        }
        self.prefs.set_update_view(view);
        if let Some(id) = self.update_confirm_dialog.take() {
            let invoker = self.update_invoker.take();
            return Task::batch([window::close(id), self.restore_update_invoker(invoker)]);
        }
        Task::none()
    }

    fn restore_update_invoker(&self, invoker: Option<WorkspaceInvoker>) -> Task<Message> {
        let Some(invoker) = invoker else {
            return Task::none();
        };
        let target_window = invoker.target.window;
        if target_window == self.main || self.hud == Some(target_window) {
            return self.restore_invoker(Some(invoker));
        }
        if self.settings == Some(target_window) {
            let target = &invoker.target;
            return window::gain_focus(target.window)
                .chain(workspace::focus_in(target.scope, target.control));
        }
        Task::none()
    }

    fn open_updates_settings(&mut self) -> Task<Message> {
        if self.runtime.is_none() || self.quitting {
            return Task::none();
        }
        self.prefs.show(preferences::Section::Updates);
        if let Some(id) = self.settings {
            if self.model_picker.is_some() || self.settings_picker.is_some() {
                return window::gain_focus(id);
            }
            return window::gain_focus(id).chain(workspace::focus_first_in(
                preferences::SETTINGS_FOCUS_SCOPE,
                preferences::SETTINGS_CONTENT_SCOPE,
            ));
        }
        self.open_settings(Some(self.workspace_invoker(workspace::SETTINGS_BUTTON_ID)))
    }

    fn open_engine_settings(&mut self) -> Task<Message> {
        if self.runtime.is_none() || self.quitting {
            return Task::none();
        }
        self.prefs.show(preferences::Section::Engine);
        if let Some(id) = self.settings {
            if self.model_picker.is_some() || self.settings_picker.is_some() {
                return window::gain_focus(id);
            }
            return window::gain_focus(id).chain(workspace::focus_first_in(
                preferences::SETTINGS_FOCUS_SCOPE,
                preferences::SETTINGS_CONTENT_SCOPE,
            ));
        }
        self.open_settings(Some(self.workspace_invoker(workspace::SETTINGS_BUTTON_ID)))
    }

    fn execute_update_effects(&mut self, effects: Vec<UpdateEffect>) -> Task<Message> {
        let mut tasks = Vec::new();
        for effect in effects {
            match effect {
                UpdateEffect::SaveState => {}
                UpdateEffect::ScheduleAutoCheck(delay) => {
                    tasks.push(crate::update_runtime::schedule_auto_check(delay));
                }
                UpdateEffect::StartCheck(request) => {
                    let Some((state, version)) = self.updates.as_ref().map(|center| {
                        (center.state().clone(), center.installed_version().clone())
                    }) else {
                        continue;
                    };
                    let started = crate::update_runtime::now_unix();
                    tasks.push(crate::update_runtime::start_check(
                        request,
                        state,
                        version,
                        started,
                    ));
                }
                UpdateEffect::Notify(pending) => {
                    if self.prefs.native_update_notifications()
                        && let Some(notice) = platform_actions::reminders::UpdateNotice::new(
                            pending.app_version.as_deref(),
                            pending.engine_version.as_deref(),
                        )
                    {
                        if self.reminder_client.is_none() {
                            self.reminder_client = platform_actions::reminders::Client::open().ok();
                        }
                        if let Some(client) = &self.reminder_client {
                            self.update_sequence = self.update_sequence.saturating_add(1);
                            let sequence = self.update_sequence;
                            let platform = self
                                .runtime
                                .as_ref()
                                .and_then(|runtime| runtime.platform.as_ref());
                            let _ = client.request(
                                sequence,
                                platform_actions::reminders::Command::ShowUpdate(notice),
                                platform,
                            );
                        }
                    }
                }
                UpdateEffect::StartAppUpdate {
                    context,
                    package: _,
                } => {
                    let cancel = self
                        .updates
                        .as_ref()
                        .and_then(UpdateCenter::download_cancel)
                        .unwrap_or_default();
                    tasks.push(crate::update_runtime::start_app_update(context, cancel));
                }
                UpdateEffect::StartEngineUpdate { context } => {
                    let cancel = self
                        .updates
                        .as_ref()
                        .and_then(UpdateCenter::download_cancel)
                        .unwrap_or_default();
                    tasks.push(crate::update_runtime::start_engine_update(context, cancel));
                }
                UpdateEffect::InstallEngine {
                    request_id,
                    staged_root,
                    identity,
                    migrations,
                } => {
                    let migrations = migrations
                        .into_iter()
                        .map(|migration| utterlane_desktop::migration::MigrationNotice {
                            id: migration.id,
                            summary: migration.summary,
                        })
                        .collect();
                    let request = Request::InstallEngine {
                        request_id,
                        staged_root,
                        identity,
                        migrations,
                    };
                    if !self.try_send(request)
                        && let Some(center) = &mut self.updates
                    {
                        let _ = center.engine_install_finished(
                            request_id,
                            Err(service::EngineOperationError::Failed(
                                "The workspace service is unavailable.".into(),
                            )),
                        );
                    }
                }
                UpdateEffect::ApplyApp { prepared, context } => {
                    match crate::update_runtime::activate_app_update(&prepared, &context) {
                        Ok(()) => {
                            tasks.push(self.quit(false));
                        }
                        Err(error) => {
                            let message = error.user_message();
                            if let Some(center) = &mut self.updates {
                                center.apply_failed(message.clone());
                            }
                            self.workspace.notice = message;
                        }
                    }
                }
                UpdateEffect::UseBundledEngine { request_id } => {
                    if !self.try_send(Request::UseBundledEngine { request_id })
                        && let Some(center) = &mut self.updates
                    {
                        let _ = center.engine_install_finished(
                            request_id,
                            Err(service::EngineOperationError::Failed(
                                "The workspace service is unavailable.".into(),
                            )),
                        );
                    }
                }
                UpdateEffect::OpenReleaseUrl(url) => {
                    if crate::update_runtime::is_release_url(&url) {
                        tasks.push(Task::perform(original::open_url(url), Message::AboutLinkOpened));
                    }
                }
                UpdateEffect::OpenEngineSettings => {
                    tasks.push(self.open_engine_settings());
                }
            }
        }
        Task::batch(tasks)
    }

    fn handle_update_event(&mut self, event: UpdateEvent) -> Task<Message> {
        let now = crate::update_runtime::now_unix();
        let mut effects = Vec::new();
        let mut ui_task = Task::none();
        match event {
            UpdateEvent::UserAction(action) => match action {
                UpdateUserAction::ReviewUpdate => {
                    ui_task = self.open_updates_settings();
                }
                UpdateUserAction::OpenEngineSettings => {
                    ui_task = self.open_engine_settings();
                }
                UpdateUserAction::SetAutomaticChecks(_)
                | UpdateUserAction::SetNativeNotifications(_) => {
                    if let Some(center) = &mut self.updates {
                        effects = center.set_preferences(
                            self.prefs.automatic_update_checks(),
                            self.prefs.native_update_notifications(),
                            now,
                        );
                    }
                }
                other => {
                    if let Some(center) = &mut self.updates {
                        effects = center.handle(other, now);
                    }
                }
            },
            UpdateEvent::AutoCheckDue => {
                let mut request = None;
                if let Some(center) = &mut self.updates {
                    request = center.begin_check(false, now);
                }
                if let Some(request) = request {
                    effects.push(UpdateEffect::StartCheck(request));
                }
            }
            UpdateEvent::CheckFinished { request, outcome } => {
                if let Some(center) = &mut self.updates {
                    effects = center.finish_check(request, outcome, now);
                }
            }
            UpdateEvent::AppStageProgress(progress) => {
                if let Some(center) = &mut self.updates {
                    center.app_progress(progress);
                }
            }
            UpdateEvent::AppStageFinished(result) => {
                if let Some(center) = &mut self.updates {
                    let readiness = center.readiness();
                    effects = center.finish_app_staging(result, readiness);
                }
            }
            UpdateEvent::EngineStageProgress(progress) => {
                if let Some(center) = &mut self.updates {
                    center.engine_progress(progress);
                }
            }
            UpdateEvent::EngineStageFinished(result) => {
                if let Some(center) = &mut self.updates {
                    effects = center.finish_engine_staging(result);
                }
            }
            UpdateEvent::EngineServiceResult { request_id, result } => {
                if let Some(center) = &mut self.updates {
                    effects = center.engine_install_finished(request_id, result);
                }
            }
            UpdateEvent::EngineSummary(summary) => {
                if let Some(center) = &mut self.updates {
                    effects = center.set_engine_status(summary.status);
                }
            }
            UpdateEvent::Readiness(readiness) => {
                if let Some(center) = &mut self.updates {
                    effects = center.set_readiness(readiness);
                }
            }
            UpdateEvent::NotificationResult { sequence, outcome } => {
                if let Some(center) = &mut self.updates {
                    center.notification_result(sequence, outcome);
                }
            }
            UpdateEvent::ResultWatch(record) => {
                if let Some(record) = record
                    && let Some(notice) = crate::update_startup::result_notice(&record, None)
                {
                    self.workspace.notice = notice;
                }
            }
        }
        let execution = self.execute_update_effects(effects);
        let sync = self.sync_update_view();
        Task::batch([ui_task, execution, sync])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.update_message(message);
        #[cfg(target_os = "linux")]
        self.sync_gnome_hud();
        task
    }

    fn update_message(&mut self, message: Message) -> Task<Message> {
        // A live notice, warning or saved-take message can disappear or be
        // replaced. Never leave a menu pointing at text the surface no longer
        // presents; the next presentation can open a fresh one.
        if self
            .message_menu
            .as_ref()
            .is_some_and(|menu| !self.message_target_exists(&menu.id))
        {
            self.message_menu = None;
        }
        let prior_hud_scale = matches!(&message, Message::Preferences(_)).then(|| self.prefs.hud_scale());
        let prior_progress_style =
            matches!(&message, Message::Preferences(_)).then(|| self.prefs.progress_bar_style());
        #[cfg(target_os = "macos")]
        let prior_dark = self.dark();
        #[cfg(target_os = "macos")]
        let prior_collapse = self.prefs.collapse_hud();
        match message {
            Message::Update(event) => return self.handle_update_event(event),
            Message::Idle => {}
            Message::MainOpened(options) => {
                self.register_platform();
                // Keep isolated launches and a second instance away from the host's startup registration.
                if self.runtime.is_some() && options.root.is_none() && options.tray
                    && let Ok(enabled) = launch::system_startup()
                {
                    self.prefs.set_system_startup(Ok(enabled));
                }
                let workspace = if options.startup && options.tray && options.show_workspace(self.workspace.can_tray) {
                    self.restore()
                } else {
                    Task::none()
                };
                let hud = if self.runtime.is_some() && self.prefs.open_hud_at_launch() {
                    self.open_hud(false)
                } else {
                    Task::none()
                };
                return Task::batch([workspace, hud]);
            }
            Message::InsertionFinished(id, text, result) => {
                self.inserting = false;
                if self.quitting {
                    return Task::none();
                }
                self.workspace.notice=match result {
                    platform_actions::Insertion::Submitted => return Task::none(),
                    platform_actions::Insertion::Unconfirmed => "The paste shortcut may have been partly sent. Check the focused field before pasting manually.",
                    platform_actions::Insertion::Fallback(platform_actions::Fallback::ClipboardUnavailable) => "Clipboard unavailable. Select or save the transcript below.",
                    platform_actions::Insertion::Fallback(_) => "This desktop did not accept the paste shortcut. The transcript was copied.",
                }.into();
                self.detail = Some(Detail {
                    original: None,
                    id: id.clone(),
                    transcript_id: id,
                    title: "Recent transcript".into(),
                    session_only: false,
                    delivery_fallback: true,
                    info: "Local transcript".into(),
                    text,
                    queued: false,
                    can_retry_archive: false,
                    versions: Vec::new(),
                    text_pinned: false,
                    audio_pinned: false,
                    audio_cleanup_pending: false,
                    can_pin_transcript: false,
                    can_retranscribe: false,
                    original_model: String::new(),
                    current_model: None,
                });
                self.speaker_labels.clear();
                self.audio_tracks.clear();
                self.detail_audio = Default::default();
                self.delete_confirmation = None;
                self.note_detail = None;
                self.opening_note = None;
                self.viewing_session = false;
                return self.restore();
            }
            Message::SpeakerRestored(result) => {
                if self.speaker_model.is_none() {
                    match result {
                        Ok(path) => {
                            self.prefs.set_speaker_model(path.clone());
                            self.send(Request::SpeakerModel(path.clone()));
                            self.speaker_model = path;
                        }
                        Err(reason) => self.prefs.observe(&Update::Notice(reason)),
                    }
                }
            }
            Message::Tick => return self.tick(),
            Message::RecordingClock => {
                #[cfg(target_os = "macos")]
                self.sync_mac_hud_presentation(false);
            }
            Message::Theme(mode) => self.system_dark = mode == iced::theme::Mode::Dark,
            Message::Resize(id, size) => {
                if self.hud == Some(id) { self.hud_resized(size); }
                if id == self.main {
                    self.workspace.width = size.width;
                    self.main_size = size;
                }
            }
            Message::Close(id) => return self.close(id),
            Message::ConfirmQuit(id) => {
                if self.quit_dialog == Some(id) {
                    self.quit_dialog = None;
                    self.quit_invoker = None;
                    return window::close(id).chain(self.quit(!self.main_hidden));
                }
            }
            Message::HudSettings => {
                let invoker = self.hud.map(|id| {
                    let mut invoker = self.workspace_invoker(hud::SETTINGS_ID);
                    invoker.target = FocusReturn { window: id, scope: hud::FOCUS_SCOPE, control: hud::SETTINGS_ID };
                    invoker
                });
                return self.open_settings(invoker);
            }
            Message::Key(id, key, mods, at) => {
                // Menus close from the same keyboard commands that opened them.
                // Home also closes on Tab; the HUD keeps its visit rules and
                // only toggles on the explicit context-menu keys.
                let tab = key == keyboard::Key::Named(keyboard::key::Named::Tab);
                let context_menu = key == keyboard::Key::Named(keyboard::key::Named::ContextMenu);
                let shift_f10 = key == keyboard::Key::Named(keyboard::key::Named::F10)
                    && mods == keyboard::Modifiers::SHIFT;
                if self.message_menu.is_some() {
                    if tab
                        && self
                            .message_menu
                            .as_ref()
                            .is_some_and(|menu| menu.surface == MenuSurface::Main)
                    {
                        self.message_menu = None;
                    } else if (context_menu || shift_f10)
                        && let Some(task) = self.dismiss_message_menu(id)
                    {
                        return task;
                    }
                }
                if self.picker == Some(id) && self.picker_focused && mods.is_empty() {
                    match key {
                        keyboard::Key::Named(keyboard::key::Named::ArrowUp | keyboard::key::Named::ArrowDown) => {
                            let up = key == keyboard::Key::Named(keyboard::key::Named::ArrowUp);
                            let previous = self.recents.selected.clone();
                            if let Some(index) = self.recents.move_selection(up) {
                                if !up && previous == self.recents.selected
                                    && self.recents.has_more && !self.recents.loading()
                                {
                                    self.refresh_search(true, true);
                                }
                                return workspace::focus_in(surfaces::RECENTS_PANE, "recent-search")
                                    .chain(surfaces::reveal_recent(index));
                            }
                            return Task::none();
                        }
                        keyboard::Key::Named(keyboard::key::Named::Enter) => {
                            if let Some(selected) = self.recents.selected.clone() {
                                return self.accept_recent(id, selected);
                            }
                            return Task::none();
                        }
                        _ => {}
                    }
                }
                if mods.is_empty()
                    && (id == self.main || self.hud == Some(id))
                    && self.prefs.discard_key() != utterlane_desktop::settings::DiscardKey::Escape
                    && discard::named(self.prefs.discard_key()).is_some_and(|expected| key == keyboard::Key::Named(expected))
                    && let Some(generation) = self.capture_generation
                {
                    return self.discard_pressed(generation, at);
                }
                if let Some(task) = self.hud_key(id,&key,mods) { return task; }
                if id == self.main && self.delete_confirmation.is_none()
                    && key == keyboard::Key::Named(keyboard::key::Named::F6)
                    && mods == keyboard::Modifiers::CTRL
                {
                    return self.workspace_action(Action::SkipWorkspace);
                }
                if key == keyboard::Key::Named(keyboard::key::Named::Tab)
                    && (mods.is_empty() || mods == keyboard::Modifiers::SHIFT)
                {
                    if self.update_confirm_dialog == Some(id) {
                        return workspace::cycle_focus(
                            crate::update_center_view::UPDATE_DIALOG_SCOPE,
                            mods.shift(),
                        );
                    }
                    if self.quit_dialog == Some(id) {
                        return workspace::cycle_focus("quit-controls", mods.shift());
                    }
                    if self.recording_setup.as_ref().is_some_and(|dialog| dialog.id == id) {
                        return workspace::cycle_focus(RECORDING_SETUP_SCOPE, mods.shift());
                    }
                    if self.import_options.as_ref().is_some_and(|dialog| dialog.id == id) {
                        return workspace::cycle_focus(surfaces::IMPORT_OPTIONS_SCOPE, mods.shift());
                    }
                    if self.picker == Some(id) {
                        return workspace::cycle_focus(surfaces::RECENTS_PANE, mods.shift());
                    }
                    if self.settings == Some(id) {
                        return workspace::cycle_focus(self.prefs.focus_scope(), mods.shift());
                    }
                    if id == self.main {
                        let scope = if self.delete_confirmation.is_some() {
                            surfaces::DELETE_SCOPE
                        } else if self.workspace.drawer_open() {
                            workspace::DRAWER_SCOPE
                        } else {
                            workspace::FOCUS_SCOPE
                        };
                        return workspace::cycle_focus(scope, mods.shift());
                    }
                }
                if self.settings == Some(id) && self.prefs.recording_hotkey() {
                    return self.update(Message::Preferences(preferences::Message::HotkeyPressed(
                        key, mods,
                    )));
                }
            }
            Message::Escape(id, at) => {
                if self.update_confirm_dialog == Some(id) {
                    return self.close(id);
                }
                if let Some(task) = self.dismiss_message_menu(id) {
                    return task;
                }
                if let Some(task) = self.dismiss_hud_modes(id) {
                    return task;
                }
                if let Some(task) = self.dismiss_hud_scale_menu(id) {
                    return task;
                }
                if let Some(task) = self.leave_hud_keyboard_control(id, false) {
                    return task;
                }
                if id == self.main && self.delete_confirmation.is_some() {
                    return self.update(Message::CancelDeleteTranscript);
                }
                if id == self.main && self.workspace.close_drawer() {
                    return workspace::focus_in(workspace::FOCUS_SCOPE, workspace::RAIL_BUTTON_ID);
                }
                if id == self.main && self.discard_note_confirmation.take().is_some() {
                    return Task::none();
                }
                if (id == self.main || self.hud == Some(id))
                    && self.prefs.discard_key() == utterlane_desktop::settings::DiscardKey::Escape
                    && self.recovery.confirming.is_none()
                    && self.detail.is_none()
                    && (id != self.main || self.note_detail.is_none())
                    && let Some(generation) = self.capture_generation
                {
                    return self.discard_pressed(generation, at);
                }
                if self.settings == Some(id) && self.prefs.choosing_model_storage() {
                    return self.update(Message::Preferences(preferences::Message::CancelModelImport));
                } else if self.settings == Some(id) && self.prefs.cancel_hotkey() {
                } else if id != self.main {
                    return self.close(id);
                } else {
                    if self.recovery.confirming.take().is_none() && !self.workspace.close_drawer() {
                        self.invalidate_workspace_invokers();
                        let note_closed = self.note_detail.take().is_some() || self.opening_note.is_some();
                        self.opening_note = None;
                        self.opening_detail = None;
                        if self.detail.take().is_none() && !note_closed { self.viewing_session = false; }
                        self.detail_audio = Default::default();
                    }
                }
            }
            Message::Workspace(action) => return self.workspace_action(action),
            Message::OpenRecordingSetup => {
                if let Some(dialog) = self.recording_setup.take() {
                    let (_, section) = surfaces::recording_setup_action(dialog.issue);
                    self.prefs.show(section);
                    let invoker = match dialog.origin {
                        CaptureOrigin::Home => Some(self.workspace_invoker(workspace::HOME_RECORD_ID)),
                        _ => None,
                    };
                    return window::close(dialog.id).chain(self.open_settings(invoker));
                }
            }
            Message::Preferences(preferences::Message::CancelModelImport) => {
                let pending = self.prefs.pending_download().map(str::to_owned);
                if self.prefs.cancel_model_import() {
                    if let Some(control) = self.model_invoker.take() {
                        return workspace::focus_in(preferences::SETTINGS_FOCUS_SCOPE, control);
                    }
                    if self.workspace.page == Page::Guide
                        && let Some(family) = pending
                            .as_deref()
                            .and_then(|id| self.prefs.catalog_entry(id))
                            .map(|entry| entry.family.clone())
                    {
                        return workspace::focus_in(
                            workspace::FOCUS_SCOPE,
                            crate::model_card::action_id(&family),
                        );
                    }
                }
            }
            Message::Preferences(msg) => match self.prefs.update(msg, &self.root) {
                Ok(preferences::Effect::None) => {}
                Ok(preferences::Effect::OpenAboutLink(link)) => {
                    return Task::perform(original::open_about_link(link), Message::AboutLinkOpened);
                }
                Ok(preferences::Effect::OpenGuide) => {
                    if let Some(id) = self.settings
                        && self.model_picker.is_none() && self.settings_picker.is_none()
                    {
                        let navigate = self.workspace_action(Action::Navigate(Page::Guide));
                        let close = self.close(id);
                        return close.chain(self.restore()).chain(navigate);
                    }
                }
                Ok(preferences::Effect::FocusCorrection) => return self.focus_correction(),
                Ok(preferences::Effect::FocusSection) => {
                    return workspace::focus_first_in(preferences::SETTINGS_FOCUS_SCOPE, preferences::SETTINGS_CONTENT_SCOPE);
                }
                Ok(preferences::Effect::FocusDiagnosticsInvoker) => {
                    return workspace::focus_in(preferences::SETTINGS_FOCUS_SCOPE, preferences::DIAGNOSTICS_OPEN_ID);
                }
                Ok(preferences::Effect::SetSystemStartup(enabled)) => {
                    self.prefs.set_system_startup(launch::set_system_startup(enabled));
                }
                Ok(preferences::Effect::Close) => {
                    if let Some(id) = self.settings {
                        return self.close(id);
                    }
                }
                Ok(preferences::Effect::Notify(sequence, command)) => self.notify_reminder(sequence, command),
                Ok(preferences::Effect::ClearTestReminder) => {
                    if self.reminder.is_none() {
                        self.clear_reminder();
                    }
                }
                Ok(preferences::Effect::ClearDesktopReminder) => {
                    if let Some(client) = &self.reminder_client { client.clear_reminders(); }
                }
                Ok(preferences::Effect::Update(action)) => {
                    return self.handle_update_event(UpdateEvent::UserAction(action));
                }
                Ok(preferences::Effect::Request(req)) => {
                    if matches!(&req, Request::SelectEngine(_)) {
                        if self.settings_picker.is_none() && self.model_picker.is_none()
                            && !self.prefs.choosing_model_storage() && !self.prefs.model_selection_busy()
                        {
                            self.check_speech_selection(req);
                        }
                        return Task::none();
                    }
                    if let Request::SaveCorrection { submission, .. } = &req {
                        let submission = *submission;
                        if !self.try_send(req) {
                            self.prefs.observe(&Update::CorrectionSaved { submission, applied: false });
                        }
                        return self.focus_correction();
                    }
                    if matches!(req, Request::HourlyReminders(false)) {
                        self.clear_reminder();
                    }
                    self.send(req);
                }
                Ok(preferences::Effect::PickModel) => {
                    return self.pick_local_model(models::LocalKind::CustomSpeech);
                }
                Ok(preferences::Effect::PickEngine) => return self.pick_in_settings(Pick::Engine, preferences::Message::PickEngine.picker_invoker().unwrap()),
                Ok(preferences::Effect::PickCue(kind)) => return self.pick_in_settings(Pick::Cue(kind), preferences::Message::PickCue(kind).picker_invoker().unwrap()),
                Ok(preferences::Effect::PickSpeakerModel) => {
                    return self.pick_local_model(models::LocalKind::Speaker);
                }
                Ok(preferences::Effect::ActivateCatalogModel(id)) => {
                    let Some(entry) = self.prefs.catalog_entry(&id).cloned() else {
                        self.workspace.notice = "This model is no longer in the local catalog.".into();
                        return Task::none();
                    };
                    let settings = if self.workspace.page == Page::Guide {
                        None
                    } else if self.settings.is_some() {
                        self.settings
                    } else {
                        self.workspace.notice = "Open Settings → Models to change models.".into();
                        return Task::none();
                    };
                    return self.model_task(ModelAction::Activate(entry, settings));
                }
                Ok(preferences::Effect::DownloadModel(id)) => {
                    let Some(entry) = self.prefs.catalog_entry(&id).cloned() else {
                        self.workspace.notice = "This model is no longer in the local catalog.".into();
                        return Task::none();
                    };
                    self.model_invoker = None;
                    return self.model_task(ModelAction::Download(entry));
                }
                Ok(preferences::Effect::ImportLocal(model, storage)) => {
                    self.model_invoker = None;
                    return self.model_task(ModelAction::Import(model, storage));
                }
                Ok(preferences::Effect::ResolveHf(url)) => {
                    return Task::perform(
                        async move {
                            let hub = models::HfHub::new()?;
                            models::resolve_hf(&url, &hub)
                        },
                        |result| Message::Preferences(preferences::Message::HfResolved(result)),
                    );
                }
                Ok(preferences::Effect::AddHf(preview)) => {
                    let root = self.root.clone();
                    return Task::perform(
                        async move { models::add_custom(&root, &preview).map_err(|error| error.to_string()) },
                        Message::HfAdded,
                    );
                }
                Ok(preferences::Effect::RemoveCustom(repo_id)) => {
                    let root = self.root.clone();
                    let completed = repo_id.clone();
                    return Task::perform(
                        async move { models::remove_custom(&root, &repo_id) },
                        move |result| Message::CustomRemoved(completed.clone(), result.map_err(|error| error.to_string())),
                    );
                }
                Ok(preferences::Effect::CopyDiagnostics(report)) => {
                    return Task::perform(
                        async move {
                            platform_actions::copy_text(&report)
                                .map(|()| Some("Diagnostic report copied."))
                                .map_err(|e| e.to_string())
                        },
                        Message::DiagnosticResult,
                    );
                }
                Ok(preferences::Effect::ExportDiagnostics(report)) => {
                    return Task::perform(
                        async move {
                            use std::io::Write;
                            let Some(file) = rfd::AsyncFileDialog::new()
                                .set_file_name("utterlane-diagnostics.txt")
                                .save_file()
                                .await
                            else {
                                return Ok(None);
                            };
                            let dest = file.path();
                            let parent =
                                dest.parent().ok_or("No destination directory selected.")?;
                            let mut staged = tempfile::NamedTempFile::new_in(parent)
                                .map_err(|e| e.to_string())?;
                            staged
                                .write_all(report.as_bytes())
                                .and_then(|_| staged.as_file().sync_all())
                                .map_err(|e| e.to_string())?;
                            staged.persist_noclobber(dest).map_err(|e| e.to_string())?;
                            Ok(Some("Diagnostic report exported."))
                        },
                        Message::DiagnosticResult,
                    );
                }
                Ok(preferences::Effect::PickNotebook) => return self.pick_in_settings(Pick::Notebook, preferences::Message::PickNotebook.picker_invoker().unwrap()),
                Ok(preferences::Effect::PickFolder) => return self.pick_in_settings(Pick::NotesFolder, preferences::Message::PickFolder.picker_invoker().unwrap()),
                Ok(preferences::Effect::Rebind(s, c)) => {
                    if let Some(platform) = self.runtime.as_mut().and_then(|r| r.platform.as_mut())
                    {
                        if let Err(e) = self.prefs.commit_rebind(s, c, &self.root, |key, chord| {
                            platform.rebind(key, chord)
                        }) {
                            self.workspace.notice = e.to_string();
                        } else if s == Shortcut::Record {
                            self.workspace.shortcut = c.to_string();
                        }
                    }
                }
                Err(e) => {
                    self.workspace.notice = e.to_string();
                    return self.focus_correction();
                }
            },
            Message::Search(picker, query) => {
                if let Some(id) = picker {
                    if self.picker != Some(id) {
                        return Task::none();
                    }
                    self.recents.selected = None;
                    self.recents.query = query;
                } else {
                    self.history.query = query;
                }
                self.refresh_search(picker.is_some(), false);
            }
            Message::Filter(filter) => {
                if self.history.filter != filter {
                    self.history.filter = filter;
                    self.refresh_search(false, false);
                }
            }
            Message::More(picker) => {
                let search = if picker { &self.recents } else { &self.history };
                if search.has_more && !search.loading() {
                    self.refresh_search(picker, true);
                }
            }
            Message::OlderRecents(id) if self.picker == Some(id) => {
                return surfaces::advance_recents().map(move |result| Message::RecentsAdvanced(id, result));
            }
            Message::RecentsScrolled(id, hidden) if self.picker == Some(id) => {
                self.recents.recents_hidden_rows = Some(hidden);
            }
            Message::RecentsAdvanced(id, result) if self.picker == Some(id) => {
                if let Some(hidden) = result {
                    self.recents.recents_hidden_rows = Some(hidden);
                } else {
                    self.recents.recents_hidden_rows = Some(false);
                    if self.recents.has_more && !self.recents.loading() {
                        self.refresh_search(true, true);
                    }
                }
            }
            Message::OlderRecents(_) | Message::RecentsScrolled(..) | Message::RecentsAdvanced(..) => {}
            Message::ShowHistory(filter) => {
                self.history.filter = filter;
                self.history.query.clear();
                return self.workspace_action(Action::Navigate(Page::History)).chain(
                    iced::widget::operation::snap_to(surfaces::HISTORY_RESULTS, iced::widget::scrollable::RelativeOffset::START),
                );
            }
            Message::DismissReminder => self.clear_reminder(),
            Message::DismissCaptureInterruption(generation) => {
                if self.capture_interruption().is_some_and(|alert| alert.generation == generation) {
                    self.capture_interruptions.pop();
                    #[cfg(target_os = "macos")]
                    self.sync_mac_hud_presentation(false);
                    return self.sync_hud();
                }
            }
            Message::ReviewCaptureInterruption { generation, from_hud } => {
                if let Some(id) = self.capture_interruption()
                    .filter(|alert| alert.generation == generation)
                    .and_then(|alert| alert.preservation.recovery_id())
                {
                    self.send(Request::ReviewInterrupted(id.to_owned()));
                    if from_hud {
                        return self.restore();
                    }
                }
            }
            Message::StopReminder => {
                if self.reminder.is_some() && self.workspace.active { self.send(Request::Stop); }
            }
            Message::ImportFolder => {
                self.import_invoker = Some(self.workspace_invoker(workspace::IMPORT_FOLDER_ID));
                return self.pick(Pick::ImportFolder);
            }
            Message::ImportPathsPicked(paths) => {
                let invoker = self.import_invoker.take();
                if let Some(paths) = paths {
                    return self.open_import_options(paths, invoker);
                }
            }
            Message::ImportOptionsSpeakers(enabled) => {
                if let Some(dialog) = &mut self.import_options
                    && (!enabled || self.speaker_model.is_some())
                {
                    dialog.speakers = enabled;
                }
            }
            Message::ImportOptionsCancel(id) => return self.finish_import_options(id, false),
            Message::ImportOptionsConfirm(id) => return self.finish_import_options(id, true),
            Message::SetImportMeeting { id, enabled } => self.send(Request::SetImportMeeting { id, enabled }),
            Message::SkippedImportPage(page) => self.skipped_import_page = page,
            Message::Recent(picker, id) => {
                if let Some(picker) = picker {
                    return self.accept_recent(picker, id);
                }
                self.open_result(id, false);
            }
            Message::Closed(id) => {
                if self.update_confirm_dialog == Some(id) {
                    self.update_confirm_dialog = None;
                    if let Some(center) = &mut self.updates {
                        let _ = center.handle(
                            UpdateUserAction::CancelConfirmation,
                            crate::update_runtime::now_unix(),
                        );
                    }
                    let invoker = self.update_invoker.take();
                    let restore = self.restore_update_invoker(invoker);
                    let sync = self.sync_update_view();
                    return Task::batch([restore, sync]);
                }
                if id == self.main || self.hud == Some(id) {
                    self.message_menu = None;
                }
                if self.hud == Some(id) {
                    self.clear_closed_hud_keyboard_visit();
                    self.hud = None;
                    self.clear_discard_prompt();
                    #[cfg(windows)]
                    self.sync_discard_key();
                }
                if self.hud_recreate == Some(id) {
                    self.hud_recreate = None;
                    if !self.quitting {
                        // Position, scale, mode size and expansion survive in
                        // `hud_state`; live captions and the take stay in the app.
                        return self.open_hud(false);
                    }
                }
                if self
                    .after_close
                    .as_ref()
                    .is_some_and(|(closed, _)| *closed == id)
                {
                    if let Some((_, job)) = self.after_close.take() {
                        self.sequence += 1;
                        self.deliver_result = Some((self.sequence, job.clone()));
                        self.send(Request::PickTranscript {
                            request_id: self.sequence,
                            id: job,
                        });
                    }
                }
            }
            Message::CopyText(text) => {
                return Self::copy_to_clipboard(text, Message::TranscriptCopied);
            }
            Message::OpenMessageMenu(id, pointer) => {
                return self.open_message_menu(id, pointer);
            }
            Message::CopyMessage(id) => return self.copy_message(id),
            Message::DismissMessageMenu => {
                let hud = self.hud_message_menu().is_some();
                self.message_menu = None;
                if hud {
                    return self.sync_hud();
                }
            }
            Message::MessageCopied(id, serial, result) => {
                let matches = self
                    .message_menu
                    .as_ref()
                    .is_some_and(|menu| menu.id == id && menu.serial == serial);
                if matches {
                    let surface = self.message_menu.as_ref().map(|menu| menu.surface);
                    let succeeded = result.is_ok();
                    if let Some(menu) = self.message_menu.as_mut() {
                        menu.busy = false;
                        if succeeded {
                            menu.copied = true;
                            menu.error = None;
                            self.message_menu_serial += 1;
                            menu.serial = self.message_menu_serial;
                        } else if let Err(reason) = &result {
                            menu.error = Some(format!(
                                "{}: {reason}",
                                crate::message_menu::COPY_FAILED_LABEL
                            ));
                        }
                    }
                    // A copied chip has no command left; return to the message.
                    // A failed copy keeps the same command available to retry.
                    let focus = match (surface, succeeded) {
                        (Some(MenuSurface::Main), true) => {
                            workspace::focus_in(workspace::FOCUS_SCOPE, id)
                        }
                        (Some(MenuSurface::Hud), true) => {
                            workspace::focus_in(hud::FOCUS_SCOPE, id)
                        }
                        (Some(_), false) => {
                            iced::widget::operation::focus(crate::message_menu::COPY_ID)
                        }
                        (None, _) => Task::none(),
                    };
                    let resize = if surface == Some(MenuSurface::Hud) {
                        self.sync_hud()
                    } else {
                        Task::none()
                    };
                    return Task::batch([focus, resize]);
                }
                if let Err(reason) = result {
                    self.workspace.notice = format!(
                        "{}: {reason}",
                        crate::message_menu::COPY_FAILED_LABEL
                    );
                }
            }
            Message::MessageCopiedExpired(serial) => {
                let Some(menu) = self.message_menu.as_ref() else {
                    return Task::none();
                };
                if menu.serial != serial {
                    return Task::none();
                }
                let hud = menu.surface == MenuSurface::Hud;
                self.message_menu = None;
                if hud {
                    return self.sync_hud();
                }
            }
            Message::Retry(id) => self.send(Request::RetryJob(id)),
            Message::CancelImport(id) => self.send(Request::CancelImport(id)),
            Message::RecoveryReview => self.send(Request::Review),
            Message::RecoveryTranscribe(id) => {
                if self.recovery.actionable(&id) && self.recovery.can_transcribe {
                    self.send(Request::Transcribe(id));
                }
            }
            Message::RecoverSession(id) => {
                if self.recovery.actionable(&id) && self.recovery.can_transcribe && self.recovery.session_retry {
                    self.send(Request::RecoverSession(id));
                }
            }
            Message::RecoverArchived(id) => self.send(Request::RecoverArchived(id)),
            Message::RecoveryDefer(id) => {
                if self.recovery.actionable(&id) {
                    self.send(Request::Defer(id));
                }
            }
            Message::RecoveryConfirm(id) => {
                if self.recovery.actionable(&id) {
                    self.recovery.confirming = Some(id);
                    return iced::widget::operation::focus(surfaces::RECOVERY_KEEP_ID);
                }
            }
            Message::RecoveryKeep => self.recovery.confirming = None,
            Message::RecoveryDiscard(id) => {
                if self.recovery.confirming.as_ref() == Some(&id) && self.recovery.actionable(&id) {
                    self.recovery.confirming = None;
                    self.send(Request::Discard(id));
                }
            }
            Message::ExportAudio(id) => {
                if self.runtime.is_some() && self.recovery.id == id && self.recovery.can_choose_export() {
                    self.recovery.choosing_audio = Some(RecoveryPicker { id: id.clone(), current: true });
                    return Task::perform(
                        async {
                            rfd::AsyncFileDialog::new()
                                .set_title("Save recovered audio")
                                .set_file_name("recovered.wav")
                                .add_filter("WAV", &["wav"])
                                .add_filter("M4A (AAC)", &["m4a"])
                                .save_file()
                                .await
                                .map(|file| file.path().to_owned())
                        },
                        move |path| Message::RecoveryDestination(id.clone(), path),
                    );
                }
            }
            Message::RecoveryDestination(id, path) => {
                if let Some(path) = self.recovery.selected_destination(&id, path) {
                    self.recovery.busy = true;
                    self.send(Request::ExportAudio(id, path));
                }
            }
            Message::ChooseOverlap {
                earlier,
                later,
                append,
            } => self.send(Request::ChooseOverlap {
                earlier,
                later,
                append,
            }),
            Message::TranscriptCopied(result) => {
                self.workspace.notice = match result {
                    Ok(()) => "Transcript copied.".into(),
                    Err(reason) => format!(
                        "Could not copy the transcript: {reason}. The text is still available."
                    ),
                }
            }
            Message::DiagnosticResult(result) => match result {
                Ok(Some(notice)) => self.prefs.observe(&Update::Notice(notice.to_owned())),
                Ok(None) => {}
                Err(e) => {
                    self.prefs
                        .record_failure(preferences::DiagnosticFailure::ReportExport);
                    self.prefs.observe(&Update::Notice(format!(
                        "Could not deliver the diagnostic report: {e}"
                    )));
                }
            },
            Message::CloseDetail => {
                self.invalidate_workspace_invokers();
                self.detail = None;
                self.opening_detail = None;
                self.note_detail = None;
                self.opening_note = None;
                self.discard_note_confirmation = None;
                self.detail_audio = Default::default();
                self.delete_confirmation = None;
            }
            Message::DetailAudio(action) => self.detail_audio_action(action),
            Message::OpenTranscriptVersion { id, transcript_id } => {
                if self.detail.as_ref().is_some_and(|detail| detail.id == id) && !self.quitting {
                    self.open_version(id, transcript_id);
                }
            }
            Message::SetHistoryPin { id, transcript_id, target, pinned } => {
                if self.detail.as_ref().is_some_and(|detail| {
                    detail.id == id && detail.transcript_id == transcript_id
                }) {
                    self.send(Request::SetPinned {
                        id,
                        transcript_id,
                        target,
                        pinned,
                    });
                }
            }
            Message::RetranscribeRecording {
                id,
                transcript_id,
                use_current_model,
            } => {
                if self.detail.as_ref().is_some_and(|detail| {
                    detail.id == id && detail.transcript_id == transcript_id
                }) && self.retranscribing.is_none()
                    && !self.quitting
                {
                    if self.try_send(Request::Retranscribe {
                        id: id.clone(),
                        transcript_id,
                        use_current_model,
                    }) {
                        self.retranscribing = Some(id);
                        self.workspace.notice = "Starting re-transcription.".into();
                    } else {
                        self.workspace.notice =
                            "Workspace service unavailable. Close and reopen Utterlane.".into();
                    }
                }
            }
            Message::ConfirmDeleteTranscript(id) => {
                let detail = self
                    .detail
                    .as_ref()
                    .filter(|detail| detail.id == id && !detail.delivery_fallback && !detail.queued)
                    .cloned();
                if let Some(detail) = detail
                    && self.deleting_history.is_none()
                    && self.retranscribing.is_none()
                {
                    let (transcript_count, choices) = self.history_delete_choices(&detail);
                    if choices.is_empty() {
                        self.workspace.notice = "Nothing is available to delete from History.".into();
                        return Task::none();
                    }
                    let stage = if choices.len() == 1 {
                        DeleteDialogStage::Confirm(choices[0])
                    } else {
                        DeleteDialogStage::Choices
                    };
                    let first = match stage {
                        DeleteDialogStage::Choices => delete_scope_choice_id(choices[0],
                        ).to_owned(),
                        DeleteDialogStage::Confirm(_) => surfaces::DELETE_KEEP.to_owned(),
                    };
                    self.delete_confirmation = Some(DeleteDialog {
                        id: detail.id,
                        transcript_id: detail.transcript_id,
                        transcript_count,
                        choices,
                        stage,
                    });
                    return workspace::focus_in(surfaces::DELETE_SCOPE, first);
                }
            }
            Message::ChooseDeleteScope(scope) => {
                if let Some(dialog) = &mut self.delete_confirmation
                    && dialog.stage == DeleteDialogStage::Choices
                    && dialog.choices.contains(&scope)
                {
                    dialog.stage = DeleteDialogStage::Confirm(scope);
                    return workspace::focus_in(surfaces::DELETE_SCOPE, surfaces::DELETE_KEEP);
                }
            }
            Message::CancelDeleteTranscript => {
                if self.delete_confirmation.take().is_some()
                    && self.detail.is_some()
                {
                    return workspace::focus_in(workspace::FOCUS_SCOPE, surfaces::DELETE_INVOKER);
                }
            }
            Message::DeleteHistory {
                id,
                transcript_id,
                scope,
            } => {
                let confirmed = self.delete_confirmation.as_ref().is_some_and(|dialog| {
                    dialog.id == id
                        && dialog.transcript_id == transcript_id
                        && dialog.choices.contains(&scope)
                        && dialog.stage == DeleteDialogStage::Confirm(scope)
                });
                let current = self.detail.as_ref().is_some_and(|detail| {
                    detail.id == id && detail.transcript_id == transcript_id
                });
                if confirmed && current && self.deleting_history.is_none() {
                    self.delete_confirmation = None;
                    if matches!(
                        scope,
                        HistoryDeleteScope::Audio
                            | HistoryDeleteScope::AudioAndTranscript
                            | HistoryDeleteScope::AudioAndAllTranscripts
                    ) {
                        self.detail_audio = Default::default();
                    }
                    if self.try_send(Request::DeleteHistory {
                        id: id.clone(),
                        transcript_id,
                        scope,
                    }) {
                        self.deleting_history = Some(id);
                    } else {
                        self.workspace.notice =
                            "Workspace service unavailable. Close and reopen Utterlane.".into();
                    }
                }
            }
            Message::PickRecents => {
                #[cfg(any(windows, target_os = "linux"))]
                if let Some(id) = self.hud {
                    return window::scale_factor(id).then(move |scale| {
                        window::run(id, move |w| platform_actions::hud_picker_anchor(w, RECENTS_HEIGHT, scale).ok())
                            .map(move |anchor| Message::HudRecentsAnchor(id, anchor))
                    });
                }
                return self.open_picker(false, platform_actions::pointer_anchor().ok());
            }
            #[cfg(any(windows, target_os = "linux"))]
            Message::HudRecentsAnchor(id, anchor) => {
                if self.hud == Some(id) {
                    return self.open_picker(false, anchor.or_else(|| platform_actions::pointer_anchor().ok()));
                }
            }
            Message::HudEvent(id, hud::Event::Keyboard(false)) if self.picker == Some(id) => {
                return self.close(id);
            }
            Message::HudEvent(id, hud::Event::Keyboard(true)) if self.picker == Some(id) => {
                self.picker_focused = true;
            }
            #[cfg(target_os = "linux")]
            Message::HudEvent(id, hud::Event::Rescaled) if self.picker == Some(id) => {
                if let Some(anchor) = self.picker_scale_anchor.take() {
                    return Self::place_recents(id, anchor);
                }
            }
            Message::HudEvent(id,event) => return self.hud_event(id,event),
            Message::HudEnsure(id, Err(reason)) if self.hud == Some(id) && !self.quitting => {
                if self.hud_recreate.is_none() {
                    // The platform could not raise the existing surface. Recreate
                    // it with top-most set; the HUD state and take are preserved.
                    self.hud_recreate = Some(id);
                    return self.close(id);
                }
                self.workspace.notice = format!(
                    "Floating controls could not be brought to the front: {reason}"
                );
            }
            Message::HudEnsure(id, Err(reason)) if self.hud_recreate == Some(id) => {
                // A second failure can arrive after `close` cleared `self.hud`
                // but before the new window exists. Report it instead of looping.
                self.workspace.notice = format!(
                    "Floating controls could not be brought to the front: {reason}"
                );
            }
            Message::HudEnsure(..) => {}
            Message::HideHud => {
                if let Some(id) = self.hud {
                    return self.close(id);
                }
            }
            Message::HudShown(id, Err(reason)) if self.hud == Some(id) => {
                self.workspace.notice = format!(
                    "Floating controls are unavailable: {reason}. Recording controls remain in the workspace."
                );
                return self.close(id);
            }
            Message::HudShown(id,Ok(())) if self.hud==Some(id) => return self.hud_event(id,hud::Event::Ready),
            Message::HudShown(..) => {}
            #[cfg(target_os = "linux")]
            Message::GnomeHudDisplay(result) => return self.start_gnome_hud(result),
            Message::HudKeyboardControl(id) if self.hud == Some(id) => return self.enter_hud_keyboard_control(),
            Message::HudKeyboardControl(_) => {}
            Message::HudKeyboardStarted(id, visit, result) => return self.hud_keyboard_started(id, visit, result),
            Message::HudKeyboardFinished(id, visit, result) => return self.hud_keyboard_finished(id, visit, result),
            Message::SaveTrack(id, track) => {
                if let Some((_,format)) = self.audio_tracks.iter().find(|(index,_)| *index == track) {
                    return self.pick(Pick::Track(id,track,*format));
                }
            }
            Message::OpenQueued(id) => {
                self.opening_note = None;
                self.open_result(id, true);
            }
            Message::OpenNote(id) => {
                if self.viewing_session && self.notes_results.iter().any(|note| note.id == id) {
                    self.opening_detail = None;
                    self.discard_note_confirmation = None;
                    self.sequence += 1;
                    self.opening_note = Some((self.sequence, id.clone()));
                    self.send(Request::OpenNote { id, request_id: self.sequence });
                }
            }
            Message::RetryNote(id) => {
                if self.note_detail.as_ref().is_some_and(|(shown, _)| *shown == id)
                    && self.discard_note_confirmation.is_none()
                    && let Some(note) = self.notes_results.iter_mut().find(|note| note.id == id && note.can_retry && !note.busy)
                {
                    note.busy = true;
                    self.send(Request::DeliverNote(id));
                }
            }
            Message::CopyNote(id) => {
                if self.note_detail.as_ref().is_some_and(|(shown, _)| *shown == id) {
                    self.send(Request::CopyNote(id));
                }
            }
            Message::SaveNote(id) => {
                if self.note_detail.as_ref().is_some_and(|(shown, _)| *shown == id) {
                    return self.pick(Pick::Note(id));
                }
            }
            Message::ConfirmDiscardNoteRetry(id) => {
                if self.note_detail.as_ref().is_some_and(|(shown, _)| *shown == id)
                    && self.notes_results.iter().any(|note| note.id == id && note.can_retry && !note.busy)
                {
                    self.discard_note_confirmation = Some(id);
                    return iced::widget::operation::focus("keep-note-retry").chain(workspace::reveal_focus());
                }
            }
            Message::KeepNoteRetry => self.discard_note_confirmation = None,
            Message::DiscardNoteRetry(id) => {
                if self.discard_note_confirmation.as_ref() == Some(&id)
                    && self.note_detail.as_ref().is_some_and(|(shown, _)| *shown == id)
                {
                    self.discard_note_confirmation = None;
                    // This view may contain the only staged copy, so clear it once the user confirms discard.
                    self.note_detail = None;
                    self.send(Request::DiscardNoteRetry(id));
                }
            }
            Message::OpenOriginal(id) => {
                if !self.quitting
                    && let Some(source) = self.detail.as_ref().filter(|d| d.id == id).and_then(|d| d.original.as_ref())
                    && source.available
                {
                    return Task::perform(original::open(source.reference.clone()), move |result| Message::OriginalOpened(id.clone(), result));
                }
            }
            Message::OriginalOpened(id, result) => {
                if let Some(source) = self.detail.as_mut().filter(|detail| detail.id == id).and_then(|detail| detail.original.as_mut()) {
                    use original::OpenError;
                    let notice = match result {
                        Ok(()) => String::new(),
                        Err(OpenError::Unverified) => {
                            source.available = false;
                            self.detail_audio_action(detail_audio::Action::Stop);
                            String::new() // The detail shows the last known path and the unavailable state.
                        }
                        Err(OpenError::Launch(reason)) => reason,
                    };
                    self.detail_audio.original_notice = notice;
                }
            }
            Message::AboutLinkOpened(result) => {
                if let Err(reason) = result {
                    self.prefs.observe(&Update::Notice(reason));
                }
            }
            Message::SessionResults(open) => {
                self.viewing_session = open;
                self.opening_detail = None;
                self.note_detail = None;
                self.opening_note = None;
                self.discard_note_confirmation = None;
            }
            Message::CopyDetail => {
                if let Some(d) = &self.detail {
                    if d.delivery_fallback {
                        return Task::done(Message::CopyText(d.text.clone()));
                    }
                    self.send(if d.queued {
                        Request::CopyQueued(d.transcript_id.clone())
                    } else {
                        Request::Copy(d.transcript_id.clone())
                    });
                }
            }
            Message::SaveDetail => {
                if let Some(d) = &self.detail {
                    let file_name = transcript_save_name(d.original.as_ref().map(|source| source.reference.path()));
                    if d.delivery_fallback {
                        let text = d.text.clone();
                        return window::run(self.main, move |parent| rfd::AsyncFileDialog::new()
                            .set_parent(parent)
                            .set_file_name(file_name))
                            .then(move |dialog| {
                                let text = text.clone();
                                Task::perform(async move {
                                    let file = dialog.save_file().await?;
                                    Some(service::save_text_file(file.path(), &text).map_err(|error| error.to_string()))
                                }, |result| Message::TranscriptSaved(result))
                            });
                    }
                    return self.pick(Pick::Text {
                        id: d.transcript_id.clone(),
                        queued: d.queued,
                        file_name,
                    });
                }
            }
            Message::HudStart => self.send(Request::StartFrom(CaptureOrigin::Hud)),
            Message::HudStop => self.send(Request::Stop),
            Message::Restore => return self.restore(),
            Message::Error(error) => {
                self.prefs
                    .record_failure(preferences::DiagnosticFailure::Application);
                self.workspace.notice = error;
            }
            Message::TranscriptSaved(result) => {
                if let Some(result) = result {
                    self.workspace.notice = match result {
                        Ok(()) => "Transcript saved.".into(),
                        Err(error) => format!("Could not save the transcript: {error}. The text is still available."),
                    };
                }
            }
            Message::LabelSpeakers(id) => {
                if !self.quitting && self.detail.as_ref().is_some_and(|d| d.transcript_id == id && !d.session_only)
                    && self.labeling.is_none()
                    && self.speaker_model.is_some()
                {
                    if self.runtime.as_ref().is_some_and(|r| r.tx.send(Request::LabelSpeakers(id.clone())).is_ok()) {
                        self.labeling = Some(id);
                    } else {
                        self.workspace.notice = "Workspace service unavailable. Close and reopen Utterlane.".into();
                    }
                }
            }
            Message::LabelsReady(id, result) => {
                if self.detail.as_ref().is_some_and(|d| d.transcript_id == id && !d.text.is_empty()) {
                    match result {
                        Ok(segments) if !segments.is_empty() => {
                            self.speaker_labels = segments
                        }
                        Err(reason) => {
                            self.prefs
                                .record_failure(preferences::DiagnosticFailure::SpeakerLabeling);
                            self.workspace.notice = format!(
                                "Speaker labels unavailable: {reason}. The plain transcript is still available."
                            );
                        }
                        _ => {}
                    }
                }
            }
            Message::ModelWorkFinished => return self.poll_model_transfer(),
            Message::ModelReadiness(result) => match result {
                Ok(ids) => self.prefs.set_ready_models(ids),
                Err(error) => self.workspace.notice = format!("Could not verify installed models: {error}"),
            },
            Message::HfAdded(result) => {
                match result {
                    Ok(()) => {
                        self.prefs.finish_hf_add();
                        self.workspace.notice = "Model added. Choose Download and enable to acquire its selected quant.".into();
                        return self.reload_model_catalog();
                    }
                    Err(error) => self.prefs.set_hf_error(error),
                }
            }
            Message::CustomRemoved(repo_id, result) => {
                match result {
                    Ok(()) => {
                        let speaker_removed = self.prefs.catalog().iter().any(|entry| {
                            entry.user_added
                                && entry.repo_id.as_deref() == Some(repo_id.as_str())
                                && self.speaker_model.as_deref() == Some(entry.expected_path.as_path())
                        });
                        let model_removed = self.prefs.catalog().iter().any(|entry| {
                            entry.user_added
                                && entry.repo_id.as_deref() == Some(repo_id.as_str())
                                && self.prefs.selected_model_path() == Some(entry.expected_path.as_path())
                        });
                        if speaker_removed {
                            self.speaker_model = None;
                            self.prefs.set_speaker_model(None);
                            self.send(Request::SpeakerModel(None));
                        }
                        self.prefs.finish_custom_removal(&repo_id);
                        self.workspace.notice = if model_removed {
                            "Added model removed. Choose another speech model for new recordings.".into()
                        } else {
                            "Added model removed. Native models were not changed.".into()
                        };
                        return self.reload_model_catalog();
                    }
                    Err(error) => self.workspace.notice = format!("Could not remove the added model: {error}"),
                }
            }
            Message::LocalModelPicked(settings, model) => {
                let Some((owner, control)) = self.model_picker else { return Task::none() };
                if owner != settings {
                    return Task::none();
                }
                self.model_picker = None;
                if self.settings == Some(settings) && !self.quitting {
                    if let Some(model) = model.filter(|_| self.transfer.is_none()) {
                        self.prefs.offer_model_storage(model);
                        self.model_invoker = Some(control.into());
                        return workspace::focus_in(preferences::MODEL_CONFIRM_SCOPE, preferences::MODEL_CANCEL_ID);
                    }
                    return workspace::focus_in(preferences::SETTINGS_FOCUS_SCOPE, control);
                }
            }
            Message::SettingsPickFinished(settings, error) => {
                if let Some((owner, control)) = self.settings_picker
                    && owner == settings
                {
                    self.settings_picker = None;
                    if let Some(error) = error {
                        self.prefs.observe(&Update::Notice(error));
                    }
                    if self.settings == Some(settings) && !self.quitting {
                        return workspace::focus_in(preferences::SETTINGS_FOCUS_SCOPE, control);
                    }
                }
            }
            Message::EnginePicked(settings, path) => {
                if let Some((owner, control)) = self.settings_picker && owner == settings {
                    self.settings_picker = None;
                    if self.settings == Some(settings) && !self.quitting {
                        if let Some(path) = path {
                            self.check_speech_selection(Request::SelectEngine(Some(path)));
                        }
                        return workspace::focus_in(preferences::SETTINGS_FOCUS_SCOPE, control);
                    }
                }
            }
        }
        if prior_hud_scale.is_some_and(|prior| prior != self.prefs.hud_scale())
            || prior_progress_style.is_some_and(|prior| prior != self.prefs.progress_bar_style())
        {
            #[cfg(target_os = "macos")]
            {
                return Task::done(Message::Tick);
            }
            #[cfg(not(target_os = "macos"))]
            return self.sync_hud();
        }
        #[cfg(target_os = "macos")]
        if prior_dark != self.dark() || prior_collapse != self.prefs.collapse_hud() {
            return Task::done(Message::Tick);
        }
        Task::none()
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use crate::update_center::UpdateAction;
    use crate::update_runtime::NOTIFICATION_UPDATE_SEQUENCE_BASE;
    use std::collections::BTreeMap;
    use std::fs;
    use update::{
        AppRelease, AppUpdateContext, ArchiveFormat, CheckOutcome, EngineRelease,
        PreparedAppUpdate, StoredLatest, UpdateManifest,
    };

    fn installed_version() -> semver::Version {
        semver::Version::parse(utterlane_desktop::PRODUCT_VERSION).unwrap()
    }

    fn target_version() -> String {
        let version = installed_version();
        format!("{}.{}.0", version.major, version.minor + 1)
    }

    fn manifest(target: &str) -> UpdateManifest {
        let platform = local_asr::engine::current_platform().to_owned();
        let mut platforms = BTreeMap::new();
        platforms.insert(
            platform.clone(),
            AppRelease {
                asset: update::app_asset_name(target, &platform, ArchiveFormat::Zip),
                bytes: 1234,
                sha256: "c".repeat(64),
                format: ArchiveFormat::Zip,
                installer: None,
                data_migrations: Vec::new(),
            },
        );
        let mut engines = BTreeMap::new();
        engines.insert(
            platform.clone(),
            EngineRelease {
                engine_id: "engine-new".into(),
                version: "CrispASR 2.0".into(),
                crispasr_revision: "a".repeat(40),
                ggml_revision: "b".repeat(40),
                asset: update::engine_asset_name("engine-new", &platform, ArchiveFormat::Zip),
                bytes: 5678,
                sha256: "d".repeat(64),
                format: ArchiveFormat::Zip,
                min_app_version: "0.50.0".into(),
                data_migrations: Vec::new(),
            },
        );
        UpdateManifest {
            schema: 1,
            version: target.into(),
            tag: format!("v{target}"),
            release_url: update::canonical_release_url(target),
            platforms,
            engines,
        }
    }

    fn bundled_engine() -> local_asr::engine::ActiveEngineStatus {
        let identity = local_asr::engine::EngineIdentity {
            schema: 1,
            engine_id: "engine-old".into(),
            version: "CrispASR 1.0".into(),
            crispasr_revision: "a".repeat(40),
            ggml_revision: "b".repeat(40),
            platform: local_asr::engine::current_platform().into(),
            min_app_version: "0.50.0".into(),
            files: Vec::new(),
        };
        local_asr::engine::ActiveEngineStatus {
            source: local_asr::engine::EngineSource::Bundled,
            identity: Some(identity),
            root: None,
            executable: None,
        }
    }

    fn idle() -> service::UpdateReadiness {
        service::UpdateReadiness {
            busy: false,
            reason: None,
        }
    }

    fn seed_center(root: &Path, status: local_asr::engine::ActiveEngineStatus) -> UpdateCenter {
        let platform = local_asr::engine::current_platform();
        let install = root.join("update-install");
        fs::create_dir_all(&install).unwrap();
        let exe = match platform {
            "windows-x64" => install.join("utterlane.exe"),
            "linux-x64" => install.join("utterlane"),
            _ => install.join("Utterlane.app/Contents/MacOS/utterlane"),
        };
        if let Some(parent) = exe.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&exe, b"exe").unwrap();
        let helper = match platform {
            "windows-x64" => install.join("utterlane-updater.exe"),
            "linux-x64" => install.join("utterlane-updater"),
            _ => install.join("Utterlane.app/Contents/MacOS/utterlane-updater"),
        };
        fs::write(&helper, b"helper").unwrap();
        let engine_json = match platform {
            "windows-x64" | "linux-x64" => install.join("engine.json"),
            _ => install.join("Utterlane.app/Contents/MacOS/engine.json"),
        };
        fs::write(&engine_json, b"{}").unwrap();
        fs::write(install.join("manifest.json"), b"{}").unwrap();
        let mut center = UpdateCenter::new(
            root.to_path_buf(),
            installed_version(),
            status,
            idle(),
            true,
            true,
            AppLaunchInfo {
                current_exe: exe,
                launch_args: vec!["--startup".into()],
                parent_pid: 4242,
                model: None,
            },
        );
        let request = center.begin_check(true, 1).unwrap();
        let target = target_version();
        center.finish_check(
            request,
            CheckOutcome::Updated {
                at_unix: 1,
                etag: Some("\"e\"".into()),
                latest: Some(StoredLatest {
                    version: target.clone(),
                    tag: format!("v{target}"),
                    release_url: update::canonical_release_url(&target),
                    manifest: Some(manifest(&target)),
                }),
            },
            1,
        );
        // The synthetic fixture launch path is not a real installed package;
        // declare the portable backend eligible for this state-machine test.
        center.set_app_eligibility_for_test(Ok(()));
        center
    }

    fn blocked_app(root: &Path) -> (App, Receiver<Request>) {
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _) = App::boot(&launch::Options {
            root: Some(blocked.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        });
        app.workspace.notice.clear();
        let (tx, rx) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx,
            updates: mpsc::channel().1,
            intents: mpsc::channel().1,
            registration: None,
            platform: None,
            worker: None,
        });
        app.root = root.to_path_buf();
        (app, rx)
    }

    fn install_center(app: &mut App, center: UpdateCenter) {
        app.updates = Some(center);
        let _ = app.sync_update_view();
    }

    #[test]
    fn update_confirmation_cancel_restores_invoker_and_escape_cancels() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _rx) = blocked_app(dir.path());
        let center = seed_center(dir.path(), bundled_engine());
        install_center(&mut app, center);
        let _ = app.open_settings(None);
        assert!(app.settings.is_some());
        let _ = app.update(Message::Update(UpdateEvent::UserAction(
            UpdateUserAction::RequestUpdate(UpdateComponent::App),
        )));
        assert!(app.update_confirm_dialog.is_some());
        assert!(app.prefs.update_view().confirmation.is_some());
        assert_eq!(
            app.update_invoker.as_ref().map(|invoker| invoker.target.control),
            Some(crate::update_center_view::UPDATE_APP_ACTION_ID)
        );
        let dialog = app.update_confirm_dialog.unwrap();
        let _ = app.update(Message::Close(dialog));
        assert!(app.update_confirm_dialog.is_none());
        assert!(app.prefs.update_view().confirmation.is_none());
        assert!(app.update_invoker.is_none());
        let _ = app.update(Message::Update(UpdateEvent::UserAction(
            UpdateUserAction::RequestUpdate(UpdateComponent::App),
        )));
        let dialog = app.update_confirm_dialog.unwrap();
        let _ = app.update(Message::Escape(dialog, Instant::now()));
        assert!(app.update_confirm_dialog.is_none());
        assert!(app.prefs.update_view().confirmation.is_none());
        assert!(app.update_invoker.is_none());
        let settings = app.settings.unwrap();
        let _ = app.update(Message::Update(UpdateEvent::UserAction(
            UpdateUserAction::RequestUpdate(UpdateComponent::App),
        )));
        assert!(app.update_confirm_dialog.is_some());
        let _ = app.update(Message::Close(settings));
        assert!(app.settings.is_none());
        assert!(app.update_confirm_dialog.is_none());
        assert!(app.prefs.update_view().confirmation.is_none());
    }

    #[test]
    fn update_ready_never_quits_during_work_and_restart_uses_normal_quit_path() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rx) = blocked_app(dir.path());
        let target = target_version();
        let mut center = seed_center(dir.path(), bundled_engine());
        let _ = center.handle(
            UpdateUserAction::RequestUpdate(UpdateComponent::App),
            2,
        );
        let effects = center.handle(UpdateUserAction::Confirm, 3);
        assert!(matches!(
            effects.as_slice(),
            [UpdateEffect::StartAppUpdate { .. }]
        ));
        let prepared = PreparedAppUpdate::fixture(
            "portable",
            &installed_version().to_string(),
            &target,
            (),
        );
        let context = AppUpdateContext {
            app_data: dir.path().to_path_buf(),
            current_exe: PathBuf::from("C:/Apps/Utterlane/utterlane.exe"),
            launch_args: vec!["--startup".into()],
            parent_pid: 4242,
            installed_version: installed_version(),
            target_version: semver::Version::parse(&target).unwrap(),
            platform: local_asr::engine::current_platform().into(),
            release_url: update::canonical_release_url(&target),
            manifest: manifest(&target),
        };
        let _ = center.finish_app_staging(
            Ok((prepared, context)),
            service::UpdateReadiness {
                busy: true,
                reason: Some(service::UpdateBusyReason::Recording),
            },
        );
        install_center(&mut app, center);
        assert_eq!(
            app.prefs.update_view().app_action,
            UpdateAction::RestartAndUpdate
        );
        assert_eq!(
            app.prefs.update_view().update_disabled_reason.as_deref(),
            Some(service::UpdateBusyReason::Recording.message())
        );
        let _ = app.update(Message::Update(UpdateEvent::UserAction(
            UpdateUserAction::RestartAndUpdate,
        )));
        assert!(rx.try_recv().is_err());
        assert!(!app.quitting);
        let _ = app.update(Message::Update(UpdateEvent::Readiness(idle())));
        assert!(app.prefs.update_view().update_disabled_reason.is_none());
        crate::update_runtime::force_app_activate_ok(true);
        let _ = app.update(Message::Update(UpdateEvent::UserAction(
            UpdateUserAction::RestartAndUpdate,
        )));
        crate::update_runtime::force_app_activate_ok(false);
        assert!(matches!(rx.try_recv(), Ok(Request::Quit)));
        assert!(app.quitting);
    }

    #[test]
    fn updates_reject_non_repository_release_urls_and_route_update_notification_sequences_apart() {
        assert!(crate::update_runtime::is_release_url(
            "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0"
        ));
        for bad in [
            "http://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0",
            "https://example.invalid/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0",
            "javascript:alert(1)",
        ] {
            assert!(!crate::update_runtime::is_release_url(bad));
        }
        assert!(NOTIFICATION_UPDATE_SEQUENCE_BASE > u32::MAX as u64);
        assert!(!crate::update_runtime::is_update_notification(7));
        assert!(crate::update_runtime::is_update_notification(
            NOTIFICATION_UPDATE_SEQUENCE_BASE + 1
        ));
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _rx) = blocked_app(dir.path());
        let center = seed_center(dir.path(), bundled_engine());
        install_center(&mut app, center);
        let _ = app
            .prefs
            .update(
                preferences::Message::Reminder(preferences::ReminderAction::Allow),
                dir.path(),
            )
            .unwrap();
        assert!(app.prefs.reminder_pending());
        let _ = app.update(Message::Update(UpdateEvent::NotificationResult {
            sequence: 1,
            outcome: platform_actions::reminders::Outcome::Granted,
        }));
        assert!(
            app.prefs.reminder_pending(),
            "update notification outcomes must not be passed to recording reminders"
        );
        let _ = app.update(Message::Update(UpdateEvent::NotificationResult {
            sequence: NOTIFICATION_UPDATE_SEQUENCE_BASE + 1,
            outcome: platform_actions::reminders::Outcome::Blocked,
        }));
        assert!(app.prefs.reminder_pending());
        assert!(!app.quitting);
    }

    #[test]
    fn banner_review_opens_updates_and_dismiss_persists_only_that_component() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _rx) = blocked_app(dir.path());
        let center = seed_center(dir.path(), bundled_engine());
        install_center(&mut app, center);
        let target = target_version();
        assert_eq!(
            app.workspace.update_banners.app_version.as_deref(),
            Some(target.as_str())
        );
        assert_eq!(
            app.workspace.update_banners.engine_version.as_deref(),
            Some("CrispASR 2.0")
        );
        let _ = app.update(Message::Workspace(Action::ReviewUpdate));
        assert!(app.settings.is_some());
        let words = surfaces::surface_words(app.prefs.view().map(Message::Preferences));
        assert!(words.iter().any(|word| word.contains("Automatic update checks")));
        assert!(words.iter().any(|word| word.contains("Updates")));
        let _ = app.update(Message::Workspace(Action::DismissUpdateBanner(
            UpdateComponent::App,
        )));
        assert!(app.workspace.update_banners.app_version.is_none());
        assert!(app.prefs.update_view().banners.app_version.is_none());
        assert!(app.workspace.update_banners.engine_version.is_some());
        let state = update::UpdateState::load(dir.path());
        assert_eq!(state.dismissed_app_version.as_deref(), Some(target.as_str()));
        assert!(dir.path().join("update-state.json").is_file());
    }

    #[test]
    fn update_preference_toggles_reach_center_and_remain_independent() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _rx) = blocked_app(dir.path());
        let center = seed_center(dir.path(), bundled_engine());
        install_center(&mut app, center);
        assert!(app.prefs.update_view().automatic_checks);
        assert!(app.prefs.update_view().native_notifications);
        let _ = app.update(Message::Preferences(preferences::Message::Update(
            UpdateUserAction::SetAutomaticChecks(false),
        )));
        assert!(!app.prefs.automatic_update_checks());
        assert!(app.prefs.native_update_notifications());
        assert!(!app.prefs.update_view().automatic_checks);
        assert!(app.prefs.update_view().native_notifications);
        let _ = app.update(Message::Preferences(preferences::Message::Update(
            UpdateUserAction::SetNativeNotifications(false),
        )));
        assert!(!app.prefs.automatic_update_checks());
        assert!(!app.prefs.native_update_notifications());
        assert!(!app.prefs.update_view().automatic_checks);
        assert!(!app.prefs.update_view().native_notifications);
    }

    #[test]
    fn old_version_restores_interrupted_batch_boots_and_shows_rollback_notice() {
        use utterlane_desktop::migration::{
            Migration, MigrationWorkspace, pending_migrations_path, run_pending_app_migrations,
        };

        let mut target = semver::Version::parse(utterlane_desktop::PRODUCT_VERSION).unwrap();
        target.patch = target.patch.saturating_add(1);
        let target_version = target.to_string();
        let from_version = utterlane_desktop::PRODUCT_VERSION.to_string();
        let introduced: &'static str = Box::leak(target_version.clone().into_boxed_str());
        fn affected_settings(_root: &Path) -> Vec<PathBuf> {
            vec![PathBuf::from("settings.json")]
        }
        fn apply_settings(workspace: &MigrationWorkspace) -> Result<(), String> {
            let old = workspace.read(Path::new("settings.json"))?;
            let text = String::from_utf8_lossy(&old);
            workspace.write(
                Path::new("settings.json"),
                format!("{text}+migrated").as_bytes(),
            )
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("settings.json"), b"old-settings").unwrap();
        fs::create_dir_all(root.join("updates")).unwrap();
        let pending = serde_json::json!({
            "schema": 1,
            "from_version": from_version.clone(),
            "to_version": target_version.clone(),
            "app": [{"id": "settings-v2", "summary": "Update settings layout"}],
            "engine": []
        });
        fs::write(
            pending_migrations_path(root),
            serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
        let registry = [Migration {
            id: "settings-v2",
            introduced_in: introduced,
            affected: affected_settings,
            apply: apply_settings,
        }];
        // Produce a real completed migration batch with its durable backup and
        // leave the pending declaration in place to model a crash before the
        // new application cleared it and before its handshake.
        run_pending_app_migrations(root, &target_version, "20261222T120000Z", &registry).unwrap();
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings+migrated"
        );
        fs::write(
            pending_migrations_path(root),
            serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
        let result = update::UpdateResultRecord {
            schema: 1,
            outcome: update::UpdateResultOutcome::RolledBack,
            reason: update::UpdateResultReason::StartupExited,
            from_version,
            to_version: target_version,
        };
        let result_path = update::result_record_path(root);
        fs::write(&result_path, serde_json::to_vec(&result).unwrap()).unwrap();

        let (app, _task) = App::boot_with_args(
            &launch::Options {
                root: Some(root.to_path_buf()),
                tray: false,
                shortcuts: false,
                startup: false,
                help: false,
            },
            Vec::new(),
        );
        assert!(!app.startup_exit_requested, "restored old app must not fatally exit");
        assert!(app.has_runtime(), "restored old app must start its service");
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings",
            "interrupted migration data is restored before preferences are read"
        );
        assert!(app.workspace.notice.contains("Update failed."), "{}", app.workspace.notice);
        assert!(app.workspace.notice.contains("restored"), "{}", app.workspace.notice);
    }

    #[test]
    fn external_engine_bundled_action_sends_one_explicit_bundled_request() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rx) = blocked_app(dir.path());
        let external = PathBuf::from("C:/External/crispasr.exe");
        app.prefs.observe(&Update::Options {
            writable: true,
            engine: Some(external.clone()),
            model: None,
            mic: None,
            history: false,
            job_store: true,
            vocabulary: Vec::new(),
        });
        app.prefs.observe(&Update::EngineSummary(service::EngineSummary {
            status: local_asr::engine::ActiveEngineStatus {
                source: local_asr::engine::EngineSource::Managed {
                    engine_id: "engine-managed".into(),
                },
                identity: None,
                root: None,
                executable: None,
            },
        }));
        assert!(app.prefs.managed_engine_present());
        let _ = app.update(Message::Preferences(preferences::Message::UseBundledEngine));
        match rx.try_recv() {
            Ok(Request::UseBundledEngine { request_id: 1 }) => {}
            Ok(_) => panic!("expected one explicit UseBundledEngine request, got another request"),
            Err(error) => panic!("expected one explicit UseBundledEngine request: {error}"),
        }
        assert!(rx.try_recv().is_err(), "no separate SelectEngine step may be queued");
    }

    #[test]
    fn service_ready_writes_handshake_schedules_check_and_result_watch_shows_notice() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _rx) = blocked_app(dir.path());
        let updates = dir.path().join("updates");
        std::fs::create_dir_all(&updates).unwrap();
        let handshake = updates.join("handshake-test.marker");
        app.pending_handshake = Some(handshake.clone());
        let center = seed_center(dir.path(), bundled_engine());
        install_center(&mut app, center);
        let task = app.service_event(Update::Ready);
        assert!(handshake.is_file());
        assert!(task.units() > 0);
        assert!(!app.quitting);
        let target = target_version();
        let record = update::UpdateResultRecord {
            schema: 1,
            outcome: update::UpdateResultOutcome::Updated,
            reason: update::UpdateResultReason::Success,
            from_version: installed_version().to_string(),
            to_version: target.clone(),
        };
        let _ = app.update(Message::Update(UpdateEvent::ResultWatch(Some(record))));
        assert_eq!(
            app.workspace.notice,
            format!("Utterlane Desktop {target} is installed.")
        );
    }

    #[test]
    fn startup_failure_under_a_pending_handshake_requests_prompt_exit() {
        let dir = tempfile::tempdir().unwrap();
        let handshake = dir.path().join("updates/handshake-startup.marker");
        std::fs::create_dir_all(dir.path().join("updates")).unwrap();
        std::fs::write(dir.path().join("ui-preferences.json"), b"not-json").unwrap();
        let (app, task) = App::boot_with_args_and_env(
            &launch::Options {
                root: Some(dir.path().to_owned()),
                tray: false,
                shortcuts: false,
                startup: false,
                help: false,
            },
            Vec::new(),
            |key| (key == update::ENV_UPDATE_HANDSHAKE).then(|| handshake.clone().into_os_string()),
        );
        assert!(app.startup_exit_requested);
        assert!(app.pending_handshake.is_some());
        assert!(!handshake.exists());
        assert!(task.units() > 0);
    }
}
