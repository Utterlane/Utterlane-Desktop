use super::{ADMISSION, Cancellation, admission::Waiter};
use crate::RecordingPriority;
use std::{
    io,
    sync::{Mutex, MutexGuard, mpsc},
    thread,
    time::Duration,
};

const DEADLINE: Duration = Duration::from_secs(5);

pub(super) struct Resident {
    _serial: MutexGuard<'static, ()>,
}

impl Resident {
    pub(super) fn enabled() -> Self {
        static SERIAL: Mutex<()> = Mutex::new(());
        let fixture = Self {
            _serial: SERIAL.lock().unwrap_or_else(|error| error.into_inner()),
        };
        super::enable();
        fixture
    }
}

impl Drop for Resident {
    fn drop(&mut self) {
        super::shutdown();
    }
}

fn start_waiters(
    requests: impl IntoIterator<Item = (&'static str, Waiter<'static>)>,
) -> (mpsc::Receiver<&'static str>, Vec<thread::JoinHandle<()>>) {
    let (started, order) = mpsc::channel();
    let waiters = requests
        .into_iter()
        .map(|(name, request)| {
            let started = started.clone();
            thread::spawn(move || {
                let _slot = request.wait().unwrap();
                started.send(name).unwrap();
            })
        })
        .collect();
    (order, waiters)
}

fn assert_order(
    order: mpsc::Receiver<&'static str>,
    waiters: Vec<thread::JoinHandle<()>>,
    expected: &[&str],
) {
    for next in expected {
        assert_eq!(order.recv_timeout(DEADLINE).unwrap(), *next);
    }
    for waiter in waiters {
        waiter.join().unwrap();
    }
}

#[test]
fn active_requests_run_next_then_stopped_and_imports_resume_in_order() {
    let _resident = Resident::enabled();
    let cancel = Cancellation::default();
    let import = ADMISSION.acquire(None, &cancel).unwrap();
    let stopped_a = RecordingPriority::default();
    stopped_a.input_closed();
    let live_b = RecordingPriority::default();
    let first = ADMISSION.register(Some(&stopped_a), &cancel).unwrap();
    let second = ADMISSION.register(None, &cancel).unwrap();
    let third = ADMISSION.register(Some(&live_b), &cancel).unwrap();
    let fourth = ADMISSION.register(Some(&live_b), &cancel).unwrap();
    let (order, waiters) = start_waiters([
        ("stopped A", first),
        ("next import", second),
        ("active B #1", third),
        ("active B #2", fourth),
    ]);

    assert!(
        ADMISSION
            .try_opportunistic(None, &cancel)
            .unwrap()
            .is_none()
    );
    assert!(
        order.try_recv().is_err(),
        "waiters cannot preempt the running import"
    );
    drop(import);
    assert_order(
        order,
        waiters,
        &["active B #1", "active B #2", "stopped A", "next import"],
    );
}

#[test]
fn input_close_demotes_a_queued_request_in_place_and_drafts_never_pass_waiters() {
    let _resident = Resident::enabled();
    let cancel = Cancellation::default();
    let import = ADMISSION.acquire(None, &cancel).unwrap();
    let recording = RecordingPriority::default();
    let first = ADMISSION.register(None, &cancel).unwrap();
    let take = ADMISSION.register(Some(&recording), &cancel).unwrap();
    let last = ADMISSION.register(None, &cancel).unwrap();
    recording.input_closed();
    drop(import);

    assert!(
        ADMISSION
            .try_opportunistic(None, &cancel)
            .unwrap()
            .is_none(),
        "a draft must see queued durable work even before those threads wake"
    );
    let (order, waiters) = start_waiters([
        ("earlier import", first),
        ("demoted take", take),
        ("later import", last),
    ]);
    assert_order(
        order,
        waiters,
        &["earlier import", "demoted take", "later import"],
    );
    assert!(
        ADMISSION
            .try_opportunistic(Some(&recording), &cancel)
            .unwrap()
            .is_none()
    );
    assert!(
        ADMISSION
            .try_opportunistic(None, &cancel)
            .unwrap()
            .is_some()
    );
}

#[test]
fn cancel_and_quit_wake_waiters_without_admitting_them() {
    let _resident = Resident::enabled();
    let cancel = Cancellation::default();
    let cancelled = Cancellation::default();
    let live = RecordingPriority::default();
    let import = ADMISSION.acquire(None, &cancel).unwrap();
    let cancelled_live = ADMISSION.register(Some(&live), &cancelled).unwrap();
    let survivor = ADMISSION.register(None, &cancel).unwrap();
    let (started, result) = mpsc::channel();
    let waiter = thread::spawn(move || {
        started
            .send(cancelled_live.wait().err().map(|error| error.kind()))
            .unwrap();
    });
    cancelled.cancel();
    assert_eq!(
        result.recv_timeout(DEADLINE).unwrap(),
        Some(io::ErrorKind::Interrupted)
    );
    waiter.join().unwrap();
    drop(import);

    let running = survivor.wait().unwrap();
    let next = ADMISSION.register(Some(&live), &cancel).unwrap();
    let stale = ADMISSION.register(None, &cancel).unwrap();
    let (started, result) = mpsc::channel();
    let waiter = thread::spawn(move || {
        started
            .send(next.wait().err().map(|error| error.kind()))
            .unwrap();
    });
    super::shutdown();
    assert_eq!(
        result.recv_timeout(DEADLINE).unwrap(),
        Some(io::ErrorKind::Interrupted)
    );
    assert_eq!(
        ADMISSION
            .try_opportunistic(None, &cancel)
            .err()
            .unwrap()
            .kind(),
        io::ErrorKind::Interrupted
    );
    waiter.join().unwrap();
    drop(running);

    super::enable();
    assert_eq!(
        stale.wait().err().unwrap().kind(),
        io::ErrorKind::Interrupted
    );
    assert!(
        ADMISSION
            .try_opportunistic(None, &cancel)
            .unwrap()
            .is_some()
    );
}

#[test]
fn admission_does_not_wait_for_a_child_spawn_in_the_same_cancellation_scope() {
    let _resident = Resident::enabled();
    let cancel = Cancellation::default();
    // Hold the gate used around Command::spawn without starting a process.
    let launching_child = cancel.0.spawn_gate.lock().unwrap();
    let scope = cancel.clone();
    let (started, result) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let _slot = ADMISSION.acquire(None, &scope).unwrap();
        started.send(()).unwrap();
    });
    let admitted = result.recv_timeout(DEADLINE);
    drop(launching_child);
    waiter.join().unwrap();
    assert!(
        admitted.is_ok(),
        "checking cancellation must not stall the queue during process creation"
    );
}
