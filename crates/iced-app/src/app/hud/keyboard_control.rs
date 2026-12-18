use super::{App, Event, Message};
use iced::{Task, window};
use std::{
    io,
    sync::{Arc, Mutex},
};

#[cfg(any(windows, target_os = "linux"))]
use platform_actions::{HudKeyboardFocus as NativeFocus, begin_hud_keyboard_control as begin};

// W3's AppKit panel has no Iced window ID and handles its own keyboard visit.
#[cfg(not(any(windows, target_os = "linux")))]
#[derive(Debug)]
enum NativeFocus {}

#[cfg(not(any(windows, target_os = "linux")))]
impl NativeFocus {
    fn restore(self) -> io::Result<()> {
        match self {}
    }
    fn owns_focus(&self) -> io::Result<bool> {
        match *self {}
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn begin(_: &dyn window::Window) -> io::Result<NativeFocus> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Keyboard control is unavailable for this floating window",
    ))
}

#[derive(Debug)]
enum VisitState {
    Pending,
    Active(NativeFocus),
    Returning(Option<NativeFocus>),
    Ended,
}

/// Keep one token across the window action and its asynchronous app acknowledgement.
#[derive(Clone, Debug)]
pub(crate) struct KeyboardVisit(Arc<Mutex<VisitState>>);

impl KeyboardVisit {
    fn start(&self, native: &dyn window::Window) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        if matches!(*state, VisitState::Pending) {
            *state = VisitState::Active(begin(native)?);
        }
        Ok(())
    }

    fn start_return(&self) -> bool {
        let mut state = self.0.lock().unwrap();
        match std::mem::replace(&mut *state, VisitState::Ended) {
            VisitState::Pending => *state = VisitState::Returning(None),
            VisitState::Active(token) => *state = VisitState::Returning(Some(token)),
            already_ending => {
                *state = already_ending;
                return false;
            }
        }
        true
    }

    pub(super) fn return_focus(&self) -> io::Result<()> {
        let ending = std::mem::replace(&mut *self.0.lock().unwrap(), VisitState::Ended);
        match ending {
            VisitState::Returning(Some(token)) => token.restore(),
            _ => Ok(()),
        }
    }

    pub(super) fn check_on_focus_out(self, id: window::Id) -> Task<Message> {
        let check = self.clone();
        window::run(id, move |_| {
            let mut state = check.0.lock().unwrap();
            if let VisitState::Active(token) = &*state
                && matches!(token.owns_focus(), Ok(false))
            {
                *state = VisitState::Ended;
                return true;
            }
            false
        })
        .then(move |lost| {
            if lost {
                Task::done(Message::HudKeyboardFinished(id, self.clone(), Ok(())))
            } else {
                Task::none()
            }
        })
    }
}

impl App {
    fn current_keyboard_visit(&self, id: window::Id, visit: &KeyboardVisit) -> bool {
        self.hud == Some(id)
            && self
                .hud_state
                .keyboard_visit
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(&active.0, &visit.0))
    }

    pub(in crate::app) fn enter_hud_keyboard_control(&mut self) -> Task<Message> {
        let Some(id) = self.hud.filter(|_| self.hud_state.ready && !self.quitting) else {
            return Task::none();
        };
        if self.hud_state.keyboard_visit.is_some() {
            return Task::none();
        }
        let visit = KeyboardVisit(Arc::new(Mutex::new(VisitState::Pending)));
        self.hud_state.keyboard_visit = Some(visit.clone());
        let start = visit.clone();
        window::run(id, move |native| start.start(native)).map(move |result| {
            Message::HudKeyboardStarted(id, visit.clone(), result.map_err(|e| e.to_string()))
        })
    }

    pub(in crate::app) fn hud_keyboard_started(
        &mut self,
        id: window::Id,
        visit: KeyboardVisit,
        result: Result<(), String>,
    ) -> Task<Message> {
        if !self.current_keyboard_visit(id, &visit) {
            return Task::none();
        }
        let expected = match result {
            Ok(()) => matches!(*visit.0.lock().unwrap(), VisitState::Active(_)),
            Err(_) => matches!(*visit.0.lock().unwrap(), VisitState::Pending),
        };
        if !expected {
            return Task::none();
        }
        match result {
            Ok(()) => {
                self.hud_state.keyboard = true;
                self.hud_event(id, Event::Reveal)
            }
            Err(error) => {
                self.hud_state.keyboard_visit = None;
                self.workspace.notice = format!("Could not enter Keyboard control: {error}");
                Task::none()
            }
        }
    }

    pub(in crate::app) fn leave_hud_keyboard_control(
        &mut self,
        id: window::Id,
        closing: bool,
    ) -> Option<Task<Message>> {
        if self.hud != Some(id) {
            return None;
        }
        let visit = self.hud_state.keyboard_visit.clone()?;
        if !visit.start_return() && !closing {
            return Some(Task::none());
        }
        self.hud_state.keyboard = false;
        self.hud_state.focus_grip_when_open = false;
        self.hud_state.scale_menu = false;
        self.hud_state.modes = false;
        self.hud_state.linger_until = std::time::Instant::now() + super::GRACE;
        // Keep the visit registered until the OS-thread action acknowledges it. Further Escapes queued for this window must not arm recording discard.
        let returning = visit.clone();
        Some(
            window::run(id, move |_| returning.return_focus()).map(move |result| {
                Message::HudKeyboardFinished(id, visit.clone(), result.map_err(|e| e.to_string()))
            }),
        )
    }

    pub(in crate::app) fn hud_keyboard_finished(
        &mut self,
        id: window::Id,
        visit: KeyboardVisit,
        result: Result<(), String>,
    ) -> Task<Message> {
        if !self.current_keyboard_visit(id, &visit) {
            return Task::none();
        }
        self.hud_state.keyboard_visit = None;
        if let Err(error) = result {
            self.workspace.notice =
                format!("Could not restore focus after Keyboard control: {error}");
        }
        self.hud_event(id, Event::Keyboard(false))
    }

    pub(in crate::app) fn clear_closed_hud_keyboard_visit(&mut self) {
        self.hud_state.keyboard_visit = None;
    }
}
