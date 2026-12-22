//! AppKit has no Iced window ID. The native callback queues fixed intentions and the app routes them through its ordinary controller/window entry points.
use super::{
    App, CaptureOrigin, Intent, Message, PlatformEvent, Request, async_mpsc, wake_on_input,
};
use iced::Task;
use platform_actions::{
    HudAction, HudCaptureState, MacHudPanel, MacHudPresentation, MacHudProgress,
};
use std::{io, sync::mpsc::Receiver, time::Instant};
use utterlane_controller::service::capture_preferences::MODES;

pub(super) struct FloatingPanel {
    panel: MacHudPanel,
    actions: Receiver<HudAction>,
}

impl FloatingPanel {
    fn new() -> io::Result<(Self, Task<Message>)> {
        let (wake, signals) = async_mpsc::channel(0);
        let (sender, actions) = wake_on_input("hud-events", wake)?;
        let panel = MacHudPanel::new(sender, &MODES)?;
        Ok((
            Self { panel, actions },
            Task::run(signals, |()| Message::Tick),
        ))
    }

    pub(super) fn hide(&self) {
        self.panel.hide();
    }

    pub(super) fn intended_visible(&self) -> bool {
        self.panel.intended_visible()
    }
}

impl App {
    pub(super) fn mac_hud_visible(&self) -> bool {
        self.mac_hud.as_ref().is_some_and(|hud| hud.panel.visible())
    }

    pub(super) fn open_hud(&mut self, reveal: bool) -> Task<Message> {
        if self.quitting {
            return Task::none();
        }
        let show = (|| -> io::Result<Task<Message>> {
            let events = if self.mac_hud.is_none() {
                let (panel, events) = FloatingPanel::new()?;
                self.mac_hud = Some(panel);
                events
            } else {
                Task::none()
            };
            self.present_mac_hud(true)?;
            if let Some(hud) = &mut self.mac_hud {
                hud.panel.ensure_visible_top_most()?;
                hud.panel.show(reveal)?;
            }
            Ok(events)
        })();
        match show {
            Ok(events) => events,
            Err(error) => {
                self.mac_hud = None;
                self.workspace.notice = format!(
                    "Floating controls unavailable: {error}. Recording controls remain in the workspace."
                );
                Task::none()
            }
        }
    }

    pub(super) fn sync_mac_hud_presentation(&mut self, include_hidden: bool) {
        if let Err(error) = self.present_mac_hud(include_hidden) {
            self.workspace.notice = format!("Could not update floating controls: {error}");
        }
    }

    fn present_mac_hud(&mut self, include_hidden: bool) -> io::Result<()> {
        if self
            .mac_hud
            .as_ref()
            .is_none_or(|hud| !include_hidden && !hud.intended_visible())
        {
            return Ok(());
        }
        let capture = if self.workspace.can_stop {
            HudCaptureState::Recording
        } else if self.workspace.can_start {
            HudCaptureState::Idle
        } else {
            HudCaptureState::Unavailable
        };
        let dark = self.dark();
        let now = Instant::now();
        let finishing = self.hud_finishing.visible(self.workspace.can_stop);
        let elapsed = self.recording_elapsed();
        let scale = f64::from(self.prefs.hud_scale());
        let recognition = self
            .workspace
            .active
            .then_some(self.caption_status.as_str())
            .filter(|status| !status.is_empty());
        let caption = finishing
            .map(|take| take.caption.as_str())
            .or((self.workspace.active && !self.caption.is_empty())
                .then_some(self.caption.as_str()));
        let fraction = finishing.and_then(|take| take.fraction_at(now));
        let eta = finishing.map(|take| {
            (
                fraction,
                if take.reason().is_some() {
                    format!("{}%", super::hud::percentage(fraction.unwrap_or(0.0)))
                } else {
                    take.title().into()
                },
                take.measurement_at(now, false),
                take.measurement_at(now, true),
                take.reason(),
                take.replay(),
                take.reason().unwrap_or(take.title()),
                take.estimate_unavailable_at(now),
            )
        });
        let progress_style = self.prefs.progress_bar_style();
        let progress = eta
            .as_ref()
            .map(|(fraction, title, normal, compact, reason, replay, announcement, stale)| MacHudProgress {
                fraction: *fraction,
                title,
                normal_eta: normal,
                compact_eta: compact,
                reason: *reason,
                replay: *replay,
                progress_style,
                announcement: *announcement,
                stale: *stale,
            });
        let interruption = self.capture_interruption().map(|alert| alert.native_detail());
        let status = recognition.unwrap_or(&self.workspace.capture_status);
        let status = if self.workspace.can_stop {
            status
        } else {
            self.capture_interruption().map_or(status, |alert| alert.native_title())
        };
        let mode = self.workspace.mode.as_str();
        let snapshot = MacHudPresentation {
            capture,
            mode,
            capture_generation: self.capture_generation,
            meter: if self.workspace.active && self.capture_generation.is_some() {
                (self.meter_sequence, &self.levels)
            } else {
                (0, &[])
            },
            busy: self.workspace.can_stop
                || finishing.is_some()
                || self.reminder.is_some()
                || !self.overlaps.is_empty()
                || interruption.is_some(),
            status,
            caption: caption.map(|text| crate::caption::tail(text, 560)),
            speaker_caption: self
                .speaker_caption
                .as_deref()
                .filter(|_| self.workspace.active),
            warning: self
                .workspace
                .discard_warning
                .as_deref()
                .or(self.warning.as_deref())
                .or(self.capture_route_warning())
                .or(interruption.as_deref()),
            elapsed: elapsed.as_deref(),
            progress,
            cancel_armed: self.hud_cancel_armed(),
            dark,
            collapse_idle: self.prefs.collapse_hud(),
            scale,
            bar_size: self.prefs.mac_hud_bar_size(mode),
        };
        if let Some(hud) = &mut self.mac_hud {
            hud.panel.set_scale_actions(
                self.prefs.next_hud_scale(true).is_some(),
                self.prefs.next_hud_scale(false).is_some(),
            );
            hud.panel.present(snapshot, Instant::now())?;
        }
        Ok(())
    }

    pub(super) fn mac_keyboard_control(&self) -> Task<Message> {
        if !self.quitting
            && let Some(hud) = &self.mac_hud
            && hud.panel.visible()
        {
            hud.panel.keyboard_control();
        }
        Task::none()
    }

    pub(super) fn mac_panel_updates(&mut self) -> Vec<Task<Message>> {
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
                HudAction::CancelRecording => {
                    if let Some(generation) = self.capture_generation {
                        tasks.push(self.hud_cancel_pressed(generation, Instant::now()));
                    }
                }
                HudAction::CancelRecordingDisarm => self.clear_hud_cancel_prompt(),
                HudAction::Recents | HudAction::Settings | HudAction::Restore => {
                    if let Some(hud) = &self.mac_hud {
                        hud.panel.handoff();
                    }
                    tasks.push(match action {
                        HudAction::Recents => {
                            let anchor = self.mac_hud.as_ref()
                                .and_then(|hud| hud.panel.picker_anchor(super::RECENTS_HEIGHT).ok())
                                .or_else(|| platform_actions::pointer_anchor().ok());
                            self.open_picker(false, anchor)
                        }
                        HudAction::Settings => self.open_settings(None),
                        _ => self.restore(),
                    });
                }
                HudAction::StepScale(increase) => tasks.push(self.step_hud_scale(increase)),
                HudAction::KeyboardControl => {
                    tasks.push(self.platform_event(PlatformEvent::Action(Intent::KeyboardControl)))
                }
                HudAction::KeyboardUnavailable => {
                    self.workspace.notice = "Could not enter Keyboard control. Pointer and workspace controls remain available.".into();
                }
                HudAction::Mode(index) => {
                    if let Some(mode) = MODES.get(index)
                        && hud_core::live_modes::switch_block_reason(
                            &self.workspace.mode,
                            mode,
                            self.workspace.can_stop,
                        )
                        .is_none()
                        && self.workspace.mode != *mode
                    {
                        tasks.push(
                            self.workspace_action(super::workspace::Action::Mode((*mode).into())),
                        );
                    }
                }
                HudAction::Resize { mode, size } => {
                    if let Some(mode) = MODES.get(mode)
                        && let Err(error) = self.prefs.save_mac_hud_bar(mode, size, &self.root)
                    {
                        self.workspace.notice =
                            format!("Could not save floating control size: {error}");
                    }
                }
                HudAction::Hide => {
                    self.clear_discard_prompt();
                }
            }
        }
        self.sync_mac_hud_presentation(false);
        tasks
    }
}
