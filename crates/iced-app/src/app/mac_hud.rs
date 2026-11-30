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

    fn show(&mut self, state: HudCaptureState, status: &str, scale: f64) -> io::Result<()> {
        self.update(state, status);
        self.panel.show(state, scale)?;
        self.visible = true;
        Ok(())
    }
}

impl App {
    fn mac_capture_state(&self) -> HudCaptureState {
        if self.workspace.can_stop {
            HudCaptureState::Recording
        } else if self.workspace.can_start {
            HudCaptureState::Idle
        } else {
            HudCaptureState::Unavailable
        }
    }

    pub(super) fn open_hud(&mut self) -> Task<Message> {
        let state = self.mac_capture_state();
        let scale = f64::from(self.prefs.hud_scale());
        let up = self.prefs.next_hud_scale(true).is_some();
        let down = self.prefs.next_hud_scale(false).is_some();
        let mut show = || -> io::Result<Task<Message>> {
            if let Some(hud) = &mut self.mac_hud {
                hud.panel.set_scale_actions(up, down);
                hud.show(state, &self.workspace.capture_status, scale)?;
                return Ok(Task::none());
            }
            let (mut panel, events) = FloatingPanel::new()?;
            panel.panel.set_scale_actions(up, down);
            panel.show(state, &self.workspace.capture_status, scale)?;
            self.mac_hud = Some(panel);
            Ok(events)
        };
        match show() {
            Ok(events) => events,
            Err(e) => {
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

    pub(super) fn mac_panel_updates(&mut self) -> Vec<Task<Message>> {
        let state = self.mac_capture_state();
        let finishing = self.hud_finishing.visible(self.workspace.can_stop)
            .map(|take| format!("Transcribing · {}", take.measurement()));
        let Some(hud) = &mut self.mac_hud else {
            return Vec::new();
        };
        if hud.visible {
            let recognition = self.workspace.active.then_some(self.caption_status.as_str())
                .filter(|status| !status.is_empty());
            let failure = recognition.filter(|status| {
                status.starts_with("Live recognition failed") || *status == "Live captions unavailable"
            });
            let status = failure
                .or(self.warning.as_deref())
                .or((self.workspace.active && !self.caption.is_empty()).then_some(self.caption.as_str()))
                .or(recognition)
                .or(finishing.as_deref())
                .unwrap_or(&self.workspace.capture_status);
            hud.update(state, status);
        }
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
                HudAction::Recents => tasks.push(self.open_picker(false, None, None)),
                HudAction::Settings => tasks.push(self.open_settings()),
                HudAction::Restore => tasks.push(self.restore()),
                HudAction::StepScale(increase) => tasks.push(self.step_hud_scale(increase)),
                HudAction::Hide => {
                    if let Some(hud) = &mut self.mac_hud {
                        hud.visible = false;
                    }
                }
            }
        }
        tasks
    }
}
