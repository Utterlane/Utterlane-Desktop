//! Faithful port of Mobile `RecognitionCallQueue.kt` and
//! `RecognitionSessionPreparation.kt`: one non-preemptible model operation at a
//! time; priority belongs to a ready live call at the next boundary, never to an
//! entire recording.

use crate::transcription::segmenter::StreamingOptions;
use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

/// Shared liveness for a capture lease. A stopped lease demotes its already
/// waiting live calls without losing their original arrival position.
#[derive(Clone, Default)]
pub struct CallLease(Arc<AtomicBool>);

impl CallLease {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }

    pub fn stop(&self) {
        self.0.store(false, Ordering::Release);
    }

    pub fn is_live(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Shared cancellation token for a queued or granted call. Mobile cancels only
/// the caller's await; a granted native operation still completes and releases
/// its turn at the reply boundary.
#[derive(Clone, Default)]
pub struct TurnCancel(Arc<AtomicBool>);

impl TurnCancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

struct Waiter {
    id: usize,
    lease: Option<CallLease>,
}

struct QueueState {
    busy: bool,
    granted: Option<usize>,
    next_id: usize,
    waiting: Vec<Waiter>,
    live: Vec<usize>,
}

/// One nonpreemptible model operation at a time.
pub struct CallQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

/// Process-wide model-call queue shared by live and background windows.
pub(crate) fn call_queue() -> &'static CallQueue {
    static QUEUE: OnceLock<CallQueue> = OnceLock::new();
    QUEUE.get_or_init(CallQueue::new)
}

impl Default for CallQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl CallQueue {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(QueueState {
                busy: false,
                granted: None,
                next_id: 0,
                waiting: Vec::new(),
                live: Vec::new(),
            }),
            ready: Condvar::new(),
        }
    }

    /// Run `call` while owning the sole model turn. A waiting live call wins at
    /// the next reply boundary; a stopped live call is demoted without losing
    /// its original arrival position in the waiting order. A cancelled waiter
    /// skips its call and still releases any granted turn.
    pub fn with_turn<T>(
        &self,
        lease: Option<&CallLease>,
        cancel: Option<&TurnCancel>,
        call: impl FnOnce() -> T,
    ) -> Option<T> {
        self.acquire(lease, cancel);
        struct ReleaseGuard<'a>(&'a CallQueue);
        impl Drop for ReleaseGuard<'_> {
            fn drop(&mut self) {
                self.0.release();
            }
        }
        // Release the turn even if the caller's operation panics, so a failed
        // preparation can never strand later work.
        let _guard = ReleaseGuard(self);
        if cancel.is_some_and(TurnCancel::is_cancelled) {
            return None;
        }
        Some(call())
    }

    fn acquire(&self, lease: Option<&CallLease>, cancel: Option<&TurnCancel>) -> usize {
        let cancel = cancel.cloned().unwrap_or_default();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = state.next_id;
        state.next_id += 1;
        if !state.busy && state.granted.is_none() {
            state.busy = true;
            return id;
        }
        let live = lease.is_some_and(CallLease::is_live);
        state.waiting.push(Waiter {
            id,
            lease: lease.cloned(),
        });
        if live {
            state.live.push(id);
        }
        let _ = cancel;
        loop {
            if state.granted == Some(id) {
                state.granted = None;
                state.busy = true;
                return id;
            }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(state.busy);
        let next = self.select_next(&mut state);
        match next {
            Some(next) => {
                // Keep the turn reserved until the selected waiter claims it;
                // otherwise a newly arriving call could barge in between the
                // grant and the selected waiter waking.
                state.granted = Some(next);
            }
            None => {
                state.busy = false;
                state.granted = None;
            }
        }
        self.ready.notify_all();
    }

    fn select_next(&self, state: &mut QueueState) -> Option<usize> {
        // Only choose the next owner at the actual reply boundary. Live calls
        // are scanned in arrival order; a demoted call is removed from `live`
        // but stays in `waiting` at its original position.
        let index = 0;
        while index < state.live.len() {
            let id = state.live.remove(index);
            if let Some(position) = state.waiting.iter().position(|waiter| waiter.id == id) {
                if state.waiting[position]
                    .lease
                    .as_ref()
                    .is_none_or(CallLease::is_live)
                {
                    state.waiting.remove(position);
                    return Some(id);
                }
            }
        }
        if state.waiting.is_empty() {
            None
        } else {
            Some(state.waiting.remove(0).id)
        }
    }
}

/// The session's option-selection and inference-queue boundary, without any
/// platform dependency. Selects exactly one immutable snapshot before the wait.
pub struct RecognitionSessionPreparation {
    queue: Arc<CallQueue>,
    read_options: Box<dyn Fn() -> StreamingOptions + Send + Sync>,
}

impl RecognitionSessionPreparation {
    pub fn new(
        queue: Arc<CallQueue>,
        read_options: impl Fn() -> StreamingOptions + Send + Sync + 'static,
    ) -> Self {
        Self {
            queue,
            read_options: Box::new(read_options),
        }
    }

    /// Run `block` inside the model turn with one validated options snapshot.
    /// If `wait_for_lease` reports an incompatible session draining, the turn
    /// is released while the drain waits, then preparation retries.
    pub fn prepare<T>(
        &self,
        provided: Option<StreamingOptions>,
        lease: Option<&CallLease>,
        cancel: Option<&TurnCancel>,
        mut wait_for_lease: impl FnMut() -> Option<Box<dyn FnOnce() + Send>>,
        mut block: impl FnMut(&StreamingOptions) -> T,
    ) -> Result<Option<T>, String> {
        // Select exactly once before the inference wait. An entry point's
        // snapshot is authoritative even if preferences change while queued.
        let snapshot = provided.unwrap_or_else(|| (self.read_options)());
        snapshot.validate()?;
        loop {
            let outcome = self.queue.with_turn(lease, cancel, || {
                if let Some(drain) = wait_for_lease() {
                    Err(drain)
                } else {
                    Ok(block(&snapshot))
                }
            });
            match outcome {
                None => return Ok(None),
                Some(Ok(value)) => return Ok(Some(value)),
                Some(Err(drain)) => drain(),
            }
        }
    }
}
