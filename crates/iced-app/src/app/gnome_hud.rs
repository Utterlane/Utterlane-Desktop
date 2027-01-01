//! Project Iced's current take into the paired Wayland HUD and route its fixed commands through the existing app/controller paths.
use super::{App, CaptureOrigin, Message, Request, async_mpsc};
use iced::Task;
use platform_actions::gnome_hud::{
    Capture, Command, DisplayIdentity, Event, Frame, Meter, Publisher, Renderer, Snapshot, View,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::Ordering,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct Lifecycle {
    attachment: Option<Event>,
    keyboard: Option<Event>,
}

#[derive(Default)]
pub(super) struct Controller {
    renderer: Option<Renderer>,
    worker: Option<Publisher>,
    events: Option<Receiver<Event>>,
    lifecycle: Option<Arc<Mutex<Lifecycle>>>,
    resolving_display: bool,
    workspace_closed: bool,
    desired: bool,
    attached: bool,
    keyboard_wanted: bool,
    keyboard_serial: u64,
    raise_serial: u64,
    capture_generation: u32,
    capture: Capture,
    notice: Option<String>,
}

impl Controller {
    pub(super) fn capture(
        &mut self,
        generation: u32,
        active: bool,
        has_take: bool,
        can_start: bool,
        stop_tail: bool,
    ) {
        self.capture_generation = generation;
        self.capture = match (has_take, active, can_start, stop_tail) {
            (true, _, _, true) => Capture::StopTail,
            (true, true, _, _) => Capture::Recording,
            (true, false, _, _) => Capture::Starting,
            (false, _, true, _) => Capture::Idle,
            _ => Capture::Unavailable,
        };
    }

    pub(super) fn visible(&self) -> bool {
        self.attached && self.desired
    }

    pub(super) fn stop(&mut self) {
        self.attached = false;
        self.keyboard_wanted = false;
        self.worker = None;
        self.events = None;
        self.lifecycle = None;
        self.resolving_display = false;
    }

    pub(super) fn workspace_closed(&mut self) {
        self.capture = Capture::Unavailable;
        self.workspace_closed = true;
        self.stop();
    }

    pub(super) fn keyboard_enter(&mut self) -> bool {
        if !self.visible() {
            return false;
        }
        if !self.keyboard_wanted {
            self.keyboard_serial += 1;
            self.keyboard_wanted = true;
        }
        true
    }

    pub(super) fn uses_wayland_helper(&self) -> bool {
        self.renderer.is_some_and(Renderer::uses_helper)
    }

    fn has_take(&self) -> bool {
        matches!(
            self.capture,
            Capture::Starting | Capture::Recording | Capture::StopTail
        )
    }

    fn epoch(&self) -> u64 {
        // The generation and phase came from one service message, so a capped UI drain cannot publish a backwards epoch.
        u64::from(self.capture_generation) * 2 + u64::from(!self.has_take())
    }
}

#[derive(Default)]
struct Motion {
    wave: hud_core::Waveform,
    reveal: hud_core::Reveal,
    take: Option<u64>,
    presented: bool,
    stripe_clock: Option<Instant>,
}

impl Motion {
    fn frame(
        &mut self,
        state: &Snapshot,
        meter: &Meter,
        view: View,
        now: Instant,
    ) -> (Frame, Option<Instant>) {
        if self.take != state.take {
            self.wave = hud_core::Waveform::default();
            self.take = state.take;
        }
        let capture = matches!(
            state.capture,
            Capture::Starting | Capture::Recording | Capture::StopTail
        );
        let expand = !state.collapse
            || capture
            || state.finishing
            || state.warning.is_some()
            || view.hovered
            || view.held
            || state.keyboard_wanted;
        let reveal = f64::from(self.reveal.at(now, expand, self.presented));
        self.presented = true;
        let columns = ((view.width as usize).div_ceil(3)).min(192);
        let mut levels = Vec::new();
        let mut next = None;
        if capture && columns != 0 && !meter.levels.is_empty() {
            self.wave.observe(meter.sequence, &meter.levels, now);
            let frame = self.wave.frame(now);
            let step = columns as f32 / hud_core::VISIBLE as f32;
            levels.extend((0..columns).rev().map(|column| {
                f64::from(frame.level_at_x(column as f32, step).unwrap_or(0.)) / 100.
            }));
            next = self.wave.request_frame(now);
        }
        if self.reveal.moving() {
            let next_reveal = now + Duration::from_micros(16_667);
            next = next.into_iter().chain([next_reveal]).min();
        }
        let stale = state.estimate_unavailable
            || state.estimate_deadline.is_some_and(|deadline| now >= deadline);
        let mut stripe_phase = 0.;
        if state.finishing
            && state.progress_style == crate::progress::ProgressBarStyle::BarberPole
            && !stale
            && state
                .fraction
                .is_some_and(|fraction| 0. < fraction && fraction < 1.)
        {
            let start = *self.stripe_clock.get_or_insert(now);
            stripe_phase = (now.saturating_duration_since(start).as_secs_f64() / 1.85).fract();
            next = next
                .into_iter()
                .chain([now + Duration::from_millis(33)])
                .min();
        } else {
            self.stripe_clock = None;
        }
        // Wake once at the healthy estimate expiry so the frame stops even before the app
        // publishes the stale snapshot. No repeating timer is armed while unavailable.
        if state.finishing
            && !stale
            && let Some(deadline) = state.estimate_deadline.filter(|deadline| *deadline > now)
        {
            next = next.into_iter().chain([deadline]).min();
        }
        (
            Frame {
                meter_sequence: meter.sequence,
                levels,
                reveal,
                stripe_phase,
                ..Frame::default()
            },
            next,
        )
    }
}

impl App {
    fn gnome_snapshot(&self) -> (Snapshot, Meter) {
        self.gnome_snapshot_at(Instant::now())
    }

    fn gnome_snapshot_at(&self, now: Instant) -> (Snapshot, Meter) {
        let native = &self.gnome_hud;
        let capture = native.capture;
        let live = matches!(capture, Capture::Recording | Capture::StopTail);
        let capturing = matches!(capture, Capture::Starting | Capture::Recording | Capture::StopTail);
        let finishing = self.hud_finishing.visible(native.has_take());
        let elapsed = self.recording_started.map_or(0, |start| {
            start.elapsed().as_secs().min(u32::MAX.into()) as u32
        });
        let recognition = self
            .caption_status
            .strip_prefix("Draft caption · ")
            .unwrap_or(&self.caption_status);
        let live_recognition = match recognition {
            status if status.starts_with("Live recognition failed") => {
                Some("Live recognition failed")
            }
            "Live captions unavailable" => Some("Live captions unavailable"),
            "Transcription unavailable" => Some("Transcription unavailable"),
            status if status.starts_with("Preparing live recognition") => {
                Some("Preparing live recognition")
            }
            status if status.starts_with("Listening for a caption") => {
                Some("Listening for a caption")
            }
            status if status.starts_with("Recognizing a local segment") => {
                Some("Recognizing a local segment")
            }
            _ => None,
        }
        .filter(|_| live);
        let status = match capture {
            Capture::Unavailable => "Recording unavailable",
            Capture::Idle if !self.workspace.ready_to_capture => "Recording setup required",
            Capture::Idle => "Ready",
            Capture::Starting => platform_actions::gnome_hud::opening_status(
                &self.workspace.capture_status,
            ),
            Capture::Recording => live_recognition.unwrap_or("Recording"),
            Capture::StopTail if recognition == "Transcription unavailable" => "Finishing capture · transcription unavailable",
            Capture::StopTail => "Recording · finishing capture…",
        };
        let interruption = self.capture_interruption();
        let status = if live {
            status
        } else {
            interruption.map_or(status, |alert| alert.native_title())
        };
        let caption = finishing
            .map(|take| take.caption.as_str())
            .or_else(|| live.then_some(self.caption.as_str()))
            .map(|text| crate::caption::tail(text, 512))
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let warning = self
            .workspace
            .discard_warning
            .as_ref()
            .filter(|_| capturing)
            .cloned()
            .or_else(|| self.warning.as_ref().filter(|_| live).cloned())
            .or_else(|| self.capture_route_warning().map(str::to_owned))
            .or_else(|| interruption.map(|alert| alert.native_detail()));
        let take = native
            .has_take()
            .then_some(u64::from(native.capture_generation));
        (
            Snapshot {
                epoch: native.epoch(),
                take,
                mode: self.workspace.mode.clone(),
                visible: native.desired,
                collapse: self.prefs.collapse_hud(),
                dark: self.dark(),
                scale: (self.prefs.hud_scale() * 100.).round() as u32,
                capture,
                status: status.into(),
                elapsed,
                caption,
                speaker: self.speaker_caption.clone().filter(|_| live),
                warning,
                recognition: live_recognition.map(str::to_owned),
                finishing: finishing.is_some(),
                progress_title: finishing.map(|take| take.title().into()),
                progress_reason: finishing.and_then(|take| take.reason().map(str::to_owned)),
                replay: finishing.is_some_and(|take| take.replay()),
                progress_style: self.prefs.progress_bar_style(),
                fraction: finishing.and_then(|take| take.fraction_at(now)),
                // The simplified post-Stop view reports measured progress only; it does not project an ETA.
                eta: None,
                estimate_unavailable: finishing.is_some_and(|take| take.estimate_unavailable_at(now)),
                estimate_deadline: finishing.and_then(|take| take.stale_deadline(now)),
                keyboard_wanted: native.keyboard_wanted,
                keyboard_serial: native.keyboard_serial,
                cancel_armed: self.hud_cancel_armed(),
                raise: native.raise_serial,
                ..Snapshot::default()
            },
            Meter {
                sequence: self.meter_sequence,
                levels: if live {
                    self.levels.clone()
                } else {
                    Vec::new()
                },
            },
        )
    }

    pub(super) fn open_gnome_hud(&mut self, renderer: Renderer, explicit: bool) -> Task<Message> {
        if self.runtime.is_none() || self.quitting || self.gnome_hud.workspace_closed {
            return Task::none();
        }
        self.gnome_hud.desired = true;
        if explicit {
            // The compositor decides stacking for a layer surface, but the GNOME
            // chrome actor still has siblings. A new counter is the one raise
            // request carried by the existing snapshot protocol.
            self.gnome_hud.raise_serial = self.gnome_hud.raise_serial.wrapping_add(1);
        }
        if self.gnome_hud.resolving_display {
            return Task::none();
        }
        if self.gnome_hud.attached
            && let Some(worker) = self
                .gnome_hud
                .worker
                .as_ref()
                .filter(|worker| worker.running())
        {
            self.sync_gnome_hud();
            if renderer.uses_helper() && explicit {
                worker.probe_view();
            }
            return Task::none();
        }
        // The W6 peer attaches on a new publisher name owner. Explicit Show after a failed handshake starts a fresh owner.
        self.gnome_hud.stop();
        self.gnome_hud.renderer = Some(renderer);
        self.gnome_hud.resolving_display = true;
        self.gnome_fallback(match renderer {
            Renderer::Gnome => "Waiting for the enabled, paired GNOME Shell extension",
            Renderer::Kde => "Waiting for the enabled, paired KDE component",
            Renderer::Wlroots => "Waiting for the enabled, paired wlroots component",
        });
        iced::window::run(self.main, |window| {
            DisplayIdentity::from_window(window).map_err(|error| error.to_string())
        })
        .map(Message::GnomeHudDisplay)
    }

    pub(super) fn start_gnome_hud(
        &mut self,
        display: Result<DisplayIdentity, String>,
    ) -> Task<Message> {
        self.gnome_hud.resolving_display = false;
        let Some(renderer) = self.gnome_hud.renderer else {
            return Task::none();
        };
        if self.runtime.is_none() || self.quitting || self.gnome_hud.workspace_closed {
            return Task::none();
        }
        let display = match display {
            Ok(display) => display,
            Err(error) => {
                self.gnome_fallback(&error);
                return Task::none();
            }
        };
        let (snapshot, meter) = self.gnome_snapshot();
        let (wake, signals) = async_mpsc::channel(0);
        let (send, events) = mpsc::sync_channel(32);
        let mut motion = Motion::default();
        let lifecycle = Arc::new(Mutex::new(Lifecycle::default()));
        let updates = lifecycle.clone();
        // A single Iced wake is enough for the bounded burst. Rendering and D-Bus round trips never wake the workspace.
        let wake = std::sync::Mutex::new(wake);
        match Publisher::start(
            renderer,
            self.root.join(match renderer {
                Renderer::Wlroots => "wayland-hud",
                _ => "kde-hud",
            }),
            display,
            snapshot,
            meter,
            move |state, meter, view, now| motion.frame(state, meter, view, now),
            move |event| {
                match event {
                    Event::Command { .. } => {
                        if send.try_send(event).is_err() {
                            return false;
                        }
                    }
                    Event::KeyboardLost(_) => updates.lock().unwrap().keyboard = Some(event),
                    Event::Attached | Event::Unavailable(_) => {
                        updates.lock().unwrap().attachment = Some(event)
                    }
                }
                !wake
                    .lock()
                    .unwrap()
                    .try_send(())
                    .is_err_and(|error| error.is_disconnected())
            },
        ) {
            Ok(worker) => {
                self.gnome_hud.worker = Some(worker);
                self.gnome_hud.events = Some(events);
                self.gnome_hud.lifecycle = Some(lifecycle);
                Task::run(signals, |()| Message::Tick)
            }
            Err(error) => {
                self.gnome_fallback(&error.to_string());
                Task::none()
            }
        }
    }

    pub(super) fn sync_gnome_hud(&self) {
        if let Some(worker) = &self.gnome_hud.worker {
            let (snapshot, meter) = self.gnome_snapshot();
            worker.present(snapshot, meter);
        }
    }

    fn gnome_fallback(&mut self, reason: &str) {
        let notice = format!(
            "Floating controls are unavailable: {reason}. Recording controls remain in the workspace."
        );
        self.workspace.notice = notice.clone();
        self.gnome_hud.notice = Some(notice);
    }

    pub(super) fn gnome_hud_updates(&mut self) -> Vec<Task<Message>> {
        let lifecycle = self
            .gnome_hud
            .lifecycle
            .as_ref()
            .map(|updates| std::mem::take(&mut *updates.lock().unwrap()))
            .unwrap_or_default();
        let commands: Vec<_> = self
            .gnome_hud
            .events
            .as_ref()
            .into_iter()
            .flat_map(|events| events.try_iter().take(32))
            .collect();
        let mut tasks = Vec::new();
        if commands.len() == 32 {
            tasks.push(Task::done(Message::Tick));
        }
        for event in lifecycle
            .attachment
            .into_iter()
            .chain(lifecycle.keyboard)
            .chain(commands)
        {
            if self.quitting {
                break;
            }
            match event {
                Event::Attached => {
                    self.gnome_hud.attached = true;
                    if self.gnome_hud.notice.take().as_ref() == Some(&self.workspace.notice) {
                        self.workspace.notice.clear();
                    }
                }
                Event::Unavailable(reason) => {
                    self.gnome_hud.attached = false;
                    self.gnome_hud.keyboard_wanted = false;
                    if self.gnome_hud.desired {
                        self.gnome_fallback(reason);
                    }
                }
                Event::KeyboardLost(serial) => {
                    if serial == self.gnome_hud.keyboard_serial {
                        self.gnome_hud.keyboard_wanted = false;
                    }
                }
                Event::Command {
                    command,
                    epoch,
                    current,
                } => {
                    if !current.load(Ordering::Acquire) || !self.gnome_hud.visible() {
                        continue;
                    }
                    if !matches!(command, Command::KeyboardLeave(_))
                        && epoch != self.gnome_hud.epoch()
                    {
                        continue;
                    }
                    if self.gnome_hud.uses_wayland_helper()
                        && matches!(
                            command,
                            Command::Recents | Command::Settings | Command::Restore
                        )
                    {
                        self.gnome_hud.keyboard_wanted = false;
                    }
                    match command {
                        Command::Record if self.workspace.can_start => {
                            self.send(Request::StartAfterRelease {
                                generation: self.gnome_hud.capture_generation,
                                origin: CaptureOrigin::Hud,
                            })
                        }
                        Command::Stop if self.workspace.can_stop => {
                            self.send(Request::StopHudTake(self.gnome_hud.capture_generation))
                        }
                        Command::CancelRecording => {
                            if let Some(generation) = self.capture_generation {
                                tasks.push(self.hud_cancel_pressed(generation, Instant::now()));
                            }
                        }
                        Command::CancelRecordingDisarm => {
                            self.clear_hud_cancel_prompt();
                        }
                        Command::Mode(index) => {
                            if let Some(mode) = hud_core::live_modes::MODES.get(index as usize)
                                && hud_core::live_modes::switch_block_reason(
                                    &self.workspace.mode,
                                    mode,
                                    self.workspace.can_stop,
                                )
                                .is_none()
                                && self.workspace.mode != *mode
                            {
                                tasks.push(
                                    self.workspace_action(super::workspace::Action::Mode(
                                        (*mode).into(),
                                    )),
                                );
                            }
                        }
                        Command::Recents => tasks.push(self.open_picker(false, None)),
                        Command::Settings => tasks.push(self.open_settings(None)),
                        Command::Restore => tasks.push(self.restore()),
                        Command::Hide => {
                            self.clear_discard_prompt();
                            self.gnome_hud.desired = false;
                            self.gnome_hud.keyboard_wanted = false;
                        }
                        Command::StepScale(increase) => tasks.push(self.step_hud_scale(increase)),
                        Command::KeyboardEnter => {
                            self.gnome_hud.keyboard_enter();
                        }
                        Command::KeyboardLeave(serial)
                            if serial == self.gnome_hud.keyboard_serial =>
                        {
                            self.gnome_hud.keyboard_wanted = false;
                        }
                        _ => {}
                    }
                }
            }
        }
        tasks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let file = tempfile::NamedTempFile::new().unwrap();
        App::boot(&crate::launch::Options {
            root: Some(file.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        })
        .0
    }

    #[test]
    fn kde_shortcut_requests_keyboard_only_on_the_attached_visible_surface() {
        use platform_actions::{Intent, PlatformEvent};

        let mut app = app();
        let lifecycle = Arc::new(Mutex::new(Lifecycle::default()));
        app.gnome_hud.lifecycle = Some(lifecycle.clone());
        app.gnome_hud.renderer = Some(Renderer::Kde);
        app.gnome_hud.desired = true;
        let shortcut = || PlatformEvent::Action(Intent::KeyboardControl);

        let _ = app.platform_event(shortcut());
        assert_eq!(app.gnome_hud.keyboard_serial, 0);
        lifecycle.lock().unwrap().attachment = Some(Event::Attached);
        let _ = app.gnome_hud_updates();
        let _ = app.platform_event(shortcut());
        assert!(app.gnome_hud.keyboard_wanted);
        assert_eq!(app.gnome_hud.keyboard_serial, 1);
        let _ = app.platform_event(shortcut());
        assert_eq!(app.gnome_hud.keyboard_serial, 1);

        app.gnome_hud.capture(4, true, true, false, false);
        lifecycle.lock().unwrap().attachment = Some(Event::Unavailable(
            "The KDE floating component disconnected",
        ));
        let _ = app.gnome_hud_updates();
        let _ = app.platform_event(shortcut());
        assert!(!app.gnome_hud.keyboard_wanted);
        assert_eq!(app.gnome_hud.keyboard_serial, 1);
        assert_eq!(app.gnome_snapshot().0.take, Some(4));
        assert!(
            app.workspace
                .notice
                .contains("Recording controls remain in the workspace")
        );
    }

    #[test]
    fn loss_disarms_presentation_and_preserves_a_running_take_and_workspace() {
        let mut app = app();
        let (events, rx) = mpsc::sync_channel(32);
        app.gnome_hud.events = Some(rx);
        let lifecycle = Arc::new(Mutex::new(Lifecycle::default()));
        app.gnome_hud.lifecycle = Some(lifecycle.clone());
        app.gnome_hud.desired = true;
        app.workspace.can_stop = true;
        app.workspace.active = true;
        app.capture_generation = Some(8);
        app.caption = "current take".into();
        let main = app.main;
        lifecycle.lock().unwrap().attachment = Some(Event::Attached);
        let _ = app.gnome_hud_updates();
        assert!(app.gnome_hud.keyboard_enter());
        for _ in 0..32 {
            events
                .try_send(Event::Command {
                    command: Command::Stop,
                    epoch: 0,
                    current: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                })
                .unwrap();
        }
        lifecycle.lock().unwrap().attachment = Some(Event::Unavailable(
            "GNOME Shell changed its session bus owner",
        ));
        let _ = app.gnome_hud_updates();
        assert!(!app.gnome_hud.visible() && !app.gnome_hud.keyboard_wanted);
        assert!(
            app.workspace
                .notice
                .contains("Recording controls remain in the workspace")
        );
        assert!(app.workspace.active && app.workspace.can_stop);
        assert_eq!(app.caption, "current take");
        assert_eq!(app.main, main);
    }

    #[test]
    fn the_snapshot_uses_the_current_capture_stage_and_never_uses_workspace_notices() {
        let mut app = app();
        app.gnome_hud.desired = true;
        app.gnome_hud.capture(7, false, true, false, false);
        app.workspace.can_stop = true;
        app.capture_generation = Some(7);
        app.workspace.capture_status = "/private/route".into();
        app.workspace.discard_warning = Some("Click again to cancel recording within 2 s".into());
        let (starting, _) = app.gnome_snapshot();
        assert_eq!(
            (starting.capture, starting.epoch, starting.take),
            (Capture::Starting, 14, Some(7))
        );
        assert_eq!(
            starting.warning.as_deref(),
            Some("Click again to cancel recording within 2 s"),
            "the Cancel confirmation warning must be visible while the device is opening"
        );
        app.workspace.active = true;
        app.gnome_hud.capture(7, true, true, false, true);
        app.caption = "last word".into();
        app.system_dark = true;
        let (tail, _) = app.gnome_snapshot();
        assert_eq!(tail.capture, Capture::StopTail);
        assert_eq!(tail.caption.as_deref(), Some("last word"));
        assert!(tail.dark);
        assert!(!tail.status.contains("/private"));
        app.workspace.discard_warning = None;
        app.workspace.can_stop = false;
        app.workspace.active = false;
        app.workspace.can_start = true;
        app.capture_generation = None;
        app.gnome_hud.capture(7, false, false, true, false);
        let (idle, _) = app.gnome_snapshot();
        assert!(idle.epoch > tail.epoch);
        assert!(idle.caption.is_none() && idle.take.is_none());
        assert!(idle.warning.is_none());
    }

    #[test]
    fn opening_snapshot_preserves_the_real_service_status_and_has_no_active_meter() {
        let mut app = app();
        app.gnome_hud.capture(14, false, true, false, false);
        app.workspace.can_stop = true;
        app.workspace.active = false;
        app.capture_generation = Some(14);
        app.levels = vec![90; 32];
        for (mode, status) in [
            ("Dictation", "Opening sources; awaiting first saved audio block"),
            (
                "Lecture",
                "Opening Lecture sources · no audio or captions retained",
            ),
        ] {
            app.workspace.mode = mode.into();
            app.workspace.capture_status = status.into();
            let (snapshot, meter) = app.gnome_snapshot();
            assert_eq!(snapshot.capture, Capture::Starting);
            assert_eq!(snapshot.status, status);
            assert_eq!(snapshot.elapsed, 0);
            assert_eq!(snapshot.take, Some(14));
            assert!(meter.levels.is_empty());
        }
        app.workspace.capture_status = "/private/route".into();
        let (snapshot, _) = app.gnome_snapshot();
        assert_eq!(snapshot.status, "Opening audio input…");
        assert!(!snapshot.status.contains("/private"));
    }

    #[test]
    fn degraded_gnome_capture_keeps_its_status_through_the_stop_tail() {
        let mut app = app();
        app.caption_status = "Transcription unavailable".into();
        app.gnome_hud.capture(7, true, true, false, false);
        assert_eq!(app.gnome_snapshot().0.status, "Transcription unavailable");
        app.gnome_hud.capture(7, true, true, false, true);
        assert_eq!(app.gnome_snapshot().0.status, "Finishing capture · transcription unavailable");
    }
}
