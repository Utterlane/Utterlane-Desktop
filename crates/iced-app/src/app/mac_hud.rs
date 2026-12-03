//! AppKit owns this nonactivating panel; it has no Iced window ID. Keep its callback a queue of fixed intentions and perform controller/window actions on the normal event loop.
use super::{App, CaptureOrigin, Message, Request, async_mpsc, wake_on_input};
use iced::Task;
use platform_actions::{HudAction, HudCaptureState, MacHudPanel};
use std::{
    io,
    sync::mpsc::Receiver,
};

pub(super) struct FloatingPanel {
    panel: MacHudPanel,
    actions: Receiver<HudAction>,
    visible: bool,
    state: Option<HudCaptureState>,
    status: String,
    speaker_caption: Option<String>,
    recording_elapsed: Option<String>,
    transcription: Option<(Option<f64>, String, String, bool)>,
}

impl FloatingPanel {
    fn new() -> io::Result<(Self, Task<Message>)> {
        let (wake, signals) = async_mpsc::channel(0);
        let (sender, actions) = wake_on_input("hud-events", wake)?;
        Ok((Self {
            panel: MacHudPanel::new(sender)?,
            actions,
            visible: false,
            state: None,
            status: String::new(),
            speaker_caption: None,
            recording_elapsed: None,
            transcription: None,
        }, Task::run(signals, |()| Message::Tick)))
    }

    fn update(&mut self, state: HudCaptureState, status: &str) {
        if self.state != Some(state) {
            self.state = Some(state);
            self.panel.set_capture_state(state);
        }
        if self.status != status {
            self.panel.set_status(status);
            status.clone_into(&mut self.status);
        }
    }

    fn show(&mut self, state: HudCaptureState, scale: f64) -> io::Result<()> {
        self.panel.show(state, scale)?;
        self.visible = true;
        Ok(())
    }
}

impl App {
    pub(super) fn mac_hud_visible(&self) -> bool {
        self.mac_hud.as_ref().is_some_and(|hud| hud.visible)
    }

    fn mac_capture_state(&self) -> HudCaptureState {
        if self.workspace.can_stop {
            HudCaptureState::Recording
        } else if self.workspace.can_start {
            HudCaptureState::Idle
        } else {
            HudCaptureState::Unavailable
        }
    }

    pub(super) fn open_hud(&mut self, _reveal: bool) -> Task<Message> {
        let state = self.mac_capture_state();
        let scale = f64::from(self.prefs.hud_scale());
        let up = self.prefs.next_hud_scale(true).is_some();
        let down = self.prefs.next_hud_scale(false).is_some();
        let mut show = || -> io::Result<Task<Message>> {
            let events = if self.mac_hud.is_none() {
                let (panel, events) = FloatingPanel::new()?;
                self.mac_hud = Some(panel);
                events
            } else {
                Task::none()
            };
            self.sync_mac_hud_presentation(true);
            if let Some(hud) = &mut self.mac_hud {
                hud.panel.set_scale_actions(up, down);
                hud.show(state, scale)?;
            }
            Ok(events)
        };
        match show() {
            Ok(events) => events,
            Err(e) => {
                self.mac_hud = None;
                self.workspace.notice = format!(
                    "Floating controls unavailable: {e}. Recording controls remain in the workspace."
                );
                Task::none()
            }
        }
    }

    pub(super) fn sync_mac_hud_scale(&mut self) {
        let Some(hud) = &self.mac_hud else { return };
        hud.panel.set_scale_actions(
            self.prefs.next_hud_scale(true).is_some(),
            self.prefs.next_hud_scale(false).is_some(),
        );
        if hud.visible && let Err(error) = hud.panel.resize(f64::from(self.prefs.hud_scale())) {
            self.workspace.notice = format!("Could not resize floating controls: {error}");
        }
    }

    pub(super) fn sync_mac_hud_presentation(&mut self, include_hidden: bool) {
        let state = self.mac_capture_state();
        let dark = self.dark();
        let finishing = self.hud_finishing.visible(self.workspace.can_stop);
        let recording_elapsed = self.recording_elapsed();
        let scale = f64::from(self.prefs.hud_scale());
        let Some(hud) = self.mac_hud.as_mut().filter(|hud| hud.visible || include_hidden) else {
            return;
        };
        let recognition = self.workspace.active.then_some(self.caption_status.as_str())
            .filter(|status| !status.is_empty());
        let failure = recognition.filter(|status| {
            status.starts_with("Live recognition failed") || *status == "Live captions unavailable"
        });
        let status = self.workspace.discard_warning.as_deref()
            .or(finishing.map(|take| take.caption.as_str()))
            .or(failure)
            .or(self.warning.as_deref())
            .or((self.workspace.active && !self.caption.is_empty()).then_some(self.caption.as_str()))
            .or(recognition)
            .unwrap_or(&self.workspace.capture_status);
        hud.update(state, status);
        let speaker = self.speaker_caption.as_deref().filter(|_| self.workspace.active);
        if hud.speaker_caption.as_deref() != speaker {
            match hud.panel.set_speaker_caption(speaker, scale) {
                Ok(()) => hud.speaker_caption = speaker.map(str::to_owned),
                Err(error) => self.workspace.notice = format!("Could not resize floating controls: {error}"),
            }
        }
        if hud.recording_elapsed != recording_elapsed {
            match hud.panel.set_recording_elapsed(recording_elapsed.as_deref(), scale) {
                Ok(()) => hud.recording_elapsed = recording_elapsed,
                Err(error) => self.workspace.notice = format!("Could not resize floating controls: {error}"),
            }
        }
        let transcription = finishing.map(|take| (take.fraction(), take.measurement(false), take.measurement(true), dark));
        if hud.transcription != transcription {
            let labels = transcription.as_ref().map(|(_, normal, compact, _)| (normal.as_str(), compact.as_str()));
            match hud.panel.set_transcription(finishing.and_then(|take| take.fraction()), labels, dark, scale) {
                Ok(()) => hud.transcription = transcription,
                Err(error) => self.workspace.notice = format!("Could not resize floating controls: {error}"),
            }
        }
    }

    pub(super) fn mac_panel_updates(&mut self) -> Vec<Task<Message>> {
        self.sync_mac_hud_presentation(false);
        let Some(hud) = &self.mac_hud else {
            return Vec::new();
        };
        let actions: Vec<_> = hud.actions.try_iter().take(16).collect();
        let mut tasks = Vec::new();
        if actions.len() == 16 {
            tasks.push(Task::done(Message::Tick));
        }
        for action in actions {
            if self.quitting {
                break;
            }
            match action {
                HudAction::Record => self.send(Request::StartFrom(CaptureOrigin::Hud)),
                HudAction::Stop => self.send(Request::Stop),
                HudAction::Recents => tasks.push(self.open_picker(false, None)),
                HudAction::Settings => tasks.push(self.open_settings()),
                HudAction::Restore => tasks.push(self.restore()),
                HudAction::StepScale(increase) => tasks.push(self.step_hud_scale(increase)),
                HudAction::Hide => {
                    self.clear_discard_prompt();
                    if let Some(hud) = &mut self.mac_hud {
                        hud.panel.hide();
                        hud.visible = false;
                    }
                }
            }
        }
        tasks
    }
}
