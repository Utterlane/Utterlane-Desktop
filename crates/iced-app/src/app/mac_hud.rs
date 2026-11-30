//! AppKit owns this nonactivating panel; it has no Iced window ID. Keep its callback a queue of fixed intentions and perform controller/window actions on the normal event loop.
use super::{App, CaptureOrigin, Message, Request};
use iced::Task;
use platform_actions::{HudAction, HudCaptureState, MacHudPanel};
use std::{
    io,
    sync::mpsc::{self, Receiver},
};

pub(super) struct FloatingPanel {
    panel: MacHudPanel,
    actions: Receiver<HudAction>,
    visible: bool,
    state: Option<HudCaptureState>,
    status: String,
}

impl FloatingPanel {
    fn new() -> io::Result<Self> {
        let (sender, actions) = mpsc::channel();
        Ok(Self {
            panel: MacHudPanel::new(sender)?,
            actions,
            visible: false,
            state: None,
            status: String::new(),
        })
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
        let mut show = || -> io::Result<()> {
            if self.mac_hud.is_none() {
                self.mac_hud = Some(FloatingPanel::new()?);
            }
            if let Some(hud) = &mut self.mac_hud {
                hud.update(state, &self.workspace.capture_status);
                hud.panel.show(state)?;
                hud.visible = true;
            }
            Ok(())
        };
        if let Err(e) = show() {
            self.workspace.notice = format!(
                "Floating controls unavailable: {e}. Recording controls remain in the workspace."
            );
        }
        Task::none()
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
