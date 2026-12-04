//! Compositor-independent state for a layer-shell client of the shared HUD publisher. The native adapter owns surfaces, seats and drawing.
use super::{Capture, Command, Frame, Keyboard, Snapshot, View};
use std::time::{Duration, Instant};

const HOVER_DELAY: Duration = Duration::from_millis(115);
const DOT_HOLD: Duration = Duration::from_secs(1);
const KEYBOARD_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Interactivity {
    None,
    OnDemand,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Invocation {
    pub command: Command,
    pub epoch: u64,
}

struct Press {
    invocation: Invocation,
    hold_at: Option<Instant>,
    held: bool,
}

pub struct Host {
    version: u32,
    state: Option<Snapshot>,
    frame: Option<Frame>,
    last_frame: u64,
    configured: bool,
    mapped: bool,
    hover_at: Option<Instant>,
    hovered: bool,
    press: Option<Press>,
    keyboard: Keyboard,
    keyboard_at: Option<Instant>,
    released_serial: Option<u64>,
}

impl Host {
    /// Create only after binding the layer-shell global on the intended compositor connection.
    pub fn new(version: u32) -> Option<Self> {
        (version != 0).then_some(Self {
            version,
            state: None,
            frame: None,
            last_frame: 0,
            configured: false,
            mapped: false,
            hover_at: None,
            hovered: false,
            press: None,
            keyboard: Keyboard::Inactive,
            keyboard_at: None,
            released_serial: None,
        })
    }

    pub fn snapshot(&mut self, mut state: Snapshot, now: Instant) -> bool {
        if state.instance.is_empty()
            || self.state.as_ref().is_some_and(|prior| {
                state.instance != prior.instance
                    || state.revision <= prior.revision
                    || state.generation < prior.generation
                    || state.epoch < prior.epoch
                    || state.keyboard_serial < prior.keyboard_serial
            })
        {
            return false;
        }
        let prior = self.state.as_ref();
        if prior.is_some_and(|prior| state.generation != prior.generation) {
            self.frame = None;
        }
        if prior.is_some_and(|prior| state.epoch != prior.epoch) {
            self.press = None;
        }
        let new_keyboard = prior.is_none_or(|prior| {
            state.keyboard_serial != prior.keyboard_serial || !prior.keyboard_wanted
        });
        if !state.visible {
            // A remap must not reassert a keyboard request that survived an older snapshot.
            self.released_serial = Some(state.keyboard_serial);
            self.reset_surface();
            state.caption = None;
            state.speaker = None;
            state.warning = None;
        }
        self.state = Some(state);
        self.sync_keyboard(new_keyboard, now);
        true
    }

    pub fn frame(&mut self, frame: Frame) -> bool {
        let valid_level = |value: &f64| (0.0..=1.0).contains(value);
        if !self.mapped
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.generation != frame.generation)
            || frame.sequence <= self.last_frame
            || frame.levels.len() > 192
            || !frame.levels.iter().all(valid_level)
            || !valid_level(&frame.reveal)
            || !valid_level(&frame.stripe_phase)
        {
            return false;
        }
        self.last_frame = frame.sequence;
        self.frame = Some(frame);
        true
    }

    pub fn cursors(&self) -> (u64, u64) {
        (
            self.state.as_ref().map_or(0, |state| state.revision),
            self.last_frame,
        )
    }

    pub fn presentation(&self) -> Option<(&Snapshot, Option<&Frame>)> {
        let state = self.state.as_ref().filter(|state| state.visible)?;
        Some((state, self.frame.as_ref()))
    }

    /// Called only after acknowledging this surface's first configure.
    pub fn configured(&mut self) -> bool {
        self.configured = self.presentation().is_some();
        self.configured
    }

    /// Called after the initial buffer commit, never on a bus reply or a configure alone.
    pub fn mapped(&mut self, now: Instant) -> bool {
        if self.configured && self.presentation().is_some() && !self.mapped {
            self.mapped = true;
            self.sync_keyboard(true, now);
        }
        self.mapped
    }

    /// The published session must be detached on owner loss, layer close or an unusable surface.
    pub fn closed(&mut self) {
        self.reset_surface();
        self.state = None;
        self.last_frame = 0;
        self.released_serial = None;
    }

    fn reset_surface(&mut self) {
        self.configured = false;
        self.mapped = false;
        self.frame = None;
        self.hover_at = None;
        self.hovered = false;
        self.press = None;
        self.keyboard = Keyboard::Inactive;
        self.keyboard_at = None;
    }

    pub fn view(&self, meter_width: u32) -> View {
        View {
            mapped: self.mapped,
            width: if self.mapped {
                meter_width.min(8192)
            } else {
                0
            },
            hovered: self.hovered,
            held: self.press.as_ref().is_some_and(|press| press.held),
            keyboard: self.keyboard,
            serial: self.state.as_ref().map_or(0, |state| state.keyboard_serial),
        }
    }

    fn sync_keyboard(&mut self, new_request: bool, now: Instant) {
        let request = self.state.as_ref().filter(|state| {
            self.mapped
                && state.keyboard_wanted
                && self.released_serial != Some(state.keyboard_serial)
        });
        match request {
            None => self.set_keyboard(Keyboard::Inactive, None),
            Some(_) if self.version < 4 => self.set_keyboard(Keyboard::Unavailable, None),
            Some(_) if new_request => {
                self.set_keyboard(Keyboard::Pending, Some(now + KEYBOARD_TIMEOUT))
            }
            _ => {}
        }
    }

    fn set_keyboard(&mut self, state: Keyboard, deadline: Option<Instant>) {
        self.keyboard = state;
        self.keyboard_at = deadline;
    }

    pub fn interactivity(&self) -> Interactivity {
        match self.keyboard {
            Keyboard::Pending | Keyboard::Focused => Interactivity::OnDemand,
            _ => Interactivity::None,
        }
    }

    pub fn keyboard_entered(&mut self, now: Instant) -> bool {
        self.tick(now);
        if self.keyboard != Keyboard::Pending {
            return false;
        }
        self.set_keyboard(Keyboard::Focused, None);
        true
    }

    /// Escape and real keyboard-leave events release the current serial without changing capture.
    pub fn release_keyboard(&mut self) -> Option<Invocation> {
        if self.interactivity() == Interactivity::None {
            return None;
        }
        let state = self.state.as_ref()?;
        let invocation = Invocation {
            command: Command::KeyboardLeave(state.keyboard_serial),
            epoch: state.epoch,
        };
        self.released_serial = Some(state.keyboard_serial);
        self.set_keyboard(Keyboard::Inactive, None);
        Some(invocation)
    }

    pub fn pointer_hover(&mut self, inside: bool, now: Instant) {
        if !inside {
            self.hovered = false;
            self.hover_at = None;
        } else if self.mapped && self.press.is_none() && !self.hovered && self.hover_at.is_none() {
            if self.frame.as_ref().is_some_and(|frame| frame.reveal > 0.0) {
                self.hovered = true;
            } else {
                self.hover_at = Some(now + HOVER_DELAY);
            }
        }
    }

    /// The adapter maintains the initiating seat/device until release or cancellation.
    pub fn capture_press(&mut self, dot: bool, now: Instant) -> bool {
        let Some(state) = self
            .state
            .as_ref()
            .filter(|_| self.mapped && self.press.is_none())
        else {
            return false;
        };
        let command = match state.capture {
            Capture::Idle => Command::Record,
            Capture::Recording | Capture::StopTail if !dot => Command::Stop,
            _ => return false,
        };
        self.press = Some(Press {
            invocation: Invocation {
                command,
                epoch: state.epoch,
            },
            hold_at: dot.then(|| now + DOT_HOLD),
            held: false,
        });
        self.hover_at = None;
        true
    }

    pub fn capture_release(&mut self, inside: bool, now: Instant) -> Option<Invocation> {
        self.tick(now);
        let press = self.press.take()?;
        (inside && !press.held).then_some(press.invocation)
    }

    pub fn cancel_capture_press(&mut self) {
        self.press = None;
    }

    /// Pointer/keyboard actions other than a capture press use the currently displayed epoch.
    pub fn command(&self, command: Command) -> Option<Invocation> {
        let state = self.state.as_ref().filter(|_| self.mapped)?;
        match command {
            Command::KeyboardLeave(_) => None,
            Command::Record
                if self.keyboard != Keyboard::Focused || state.capture != Capture::Idle =>
            {
                None
            }
            Command::Stop
                if self.keyboard != Keyboard::Focused
                    || !matches!(state.capture, Capture::Recording | Capture::StopTail) =>
            {
                None
            }
            _ => Some(Invocation {
                command,
                epoch: state.epoch,
            }),
        }
    }

    /// Wake only for an outstanding gesture or keyboard timeout. Waveform, reveal and stripes come from the publisher.
    pub fn deadline(&self) -> Option<Instant> {
        [
            self.hover_at,
            self.keyboard_at,
            self.press.as_ref().and_then(|press| press.hold_at),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn tick(&mut self, now: Instant) {
        if self.hover_at.is_some_and(|deadline| now >= deadline) {
            self.hover_at = None;
            self.hovered = true;
        }
        if let Some(press) = &mut self.press
            && press.hold_at.is_some_and(|deadline| now >= deadline)
        {
            press.hold_at = None;
            press.held = true;
        }
        if self.keyboard_at.is_some_and(|deadline| now >= deadline) {
            self.set_keyboard(Keyboard::Unavailable, None);
        }
    }
}
