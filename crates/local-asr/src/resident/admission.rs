use crate::{Cancellation, RecordingPriority, cancelled_error};
use std::{
    collections::VecDeque,
    io,
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

/// Orders requests before they take the session mutex. This lock never covers model loading, PCM I/O, or callbacks.
pub(super) struct Admission {
    enabled: AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    running: bool,
    next_ticket: u64,
    first_valid_ticket: u64,
    pending: VecDeque<Request>,
}

struct Request {
    ticket: u64,
    recording: Option<RecordingPriority>,
    cancel: Cancellation,
}

impl Admission {
    pub(super) const fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            state: Mutex::new(State {
                running: false,
                next_ticket: 0,
                first_valid_ticket: 0,
                pending: VecDeque::new(),
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn set_enabled(&self, enabled: bool) {
        let mut state = self.lock();
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            // A waiter from before Quit must not run even if a controller is subsequently restarted.
            state.first_valid_ticket = state.next_ticket;
            state.pending.clear();
            self.changed.notify_all();
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn pending(&self) -> usize {
        self.lock().pending.len()
    }

    pub(super) fn close_input(&self, recording: &RecordingPriority) {
        let _state = self.lock();
        if recording.input_open.swap(false, Ordering::AcqRel) {
            // Priority is read again at admission. A stopped waiter retains its original arrival position.
            self.changed.notify_all();
        }
    }

    pub(super) fn wake_cancelled(&self) {
        // Pair cancellation with the waiter's check-and-sleep under this mutex so no wakeup is lost.
        let _state = self.lock();
        self.changed.notify_all();
    }

    pub(super) fn acquire(
        &self,
        recording: Option<&RecordingPriority>,
        cancel: &Cancellation,
    ) -> io::Result<Permit<'_>> {
        self.register(recording, cancel)?.wait()
    }

    pub(super) fn register(
        &self,
        recording: Option<&RecordingPriority>,
        cancel: &Cancellation,
    ) -> io::Result<Waiter<'_>> {
        let mut state = self.lock();
        self.check(cancel)?;
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.pending.push_back(Request {
            ticket,
            recording: recording.cloned(),
            cancel: cancel.clone(),
        });
        Ok(Waiter {
            admission: self,
            ticket: Some(ticket),
            cancel: cancel.clone(),
        })
    }

    pub(super) fn try_opportunistic(
        &self,
        recording: Option<&RecordingPriority>,
        cancel: &Cancellation,
    ) -> io::Result<Option<Permit<'_>>> {
        let mut state = self.lock();
        self.check(cancel)?;
        if state.running
            || !state.pending.is_empty()
            || recording.is_some_and(|take| !take.is_open())
        {
            return Ok(None);
        }
        state.running = true;
        Ok(Some(Permit(self)))
    }

    fn check(&self, cancel: &Cancellation) -> io::Result<()> {
        if !self.is_enabled() {
            return Err(cancelled_error());
        }
        cancel.check()
    }
}

pub(super) struct Waiter<'a> {
    admission: &'a Admission,
    ticket: Option<u64>,
    cancel: Cancellation,
}

impl<'a> Waiter<'a> {
    pub(super) fn wait(mut self) -> io::Result<Permit<'a>> {
        let admission = self.admission;
        let ticket = self.ticket.expect("registered ticket");
        let mut state = admission.lock();
        loop {
            admission.check(&self.cancel)?;
            if ticket < state.first_valid_ticket {
                return Err(cancelled_error());
            }
            if !state.running {
                // Skip cancelled requests even if their calling threads have not woken to remove them yet.
                state
                    .pending
                    .retain(|request| request.cancel.check().is_ok());
                let next = state
                    .pending
                    .iter()
                    .position(|request| {
                        request
                            .recording
                            .as_ref()
                            .is_some_and(RecordingPriority::is_open)
                    })
                    .unwrap_or(0);
                if state
                    .pending
                    .get(next)
                    .is_some_and(|request| request.ticket == ticket)
                {
                    self.cancel.check()?;
                    state.pending.remove(next);
                    state.running = true;
                    self.ticket = None;
                    return Ok(Permit(admission));
                }
            }
            state = admission
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket {
            let mut state = self.admission.lock();
            state.pending.retain(|request| request.ticket != ticket);
            self.admission.changed.notify_all();
        }
    }
}

pub(super) struct Permit<'a>(&'a Admission);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.running = false;
        self.0.changed.notify_all();
    }
}
