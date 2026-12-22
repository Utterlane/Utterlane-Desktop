//! Local desktop notifications. Recording reminders accept only a test marker or a completed-hour count; update notices accept only validated version tokens and fixed copy. Callers cannot supply captions, paths, device names or arbitrary text.
use super::PlatformActions;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reminder {
    Test,
    Recording(u64),
}

impl Reminder {
    fn body(self) -> String {
        match self {
            Self::Test => "This is a test of the hourly recording reminder.".into(),
            Self::Recording(hour) => format!(
                "Recording is still running after {hour} {}. Open Utterlane to stop it.",
                if hour == 1 { "hour" } else { "hours" }
            ),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateNotice {
    App { version: String },
    Engine { version: String },
    Both { app_version: String, engine_version: String },
}

fn safe_token(token: &str) -> bool {
    !token.is_empty()
        && token.chars().count() <= 64
        && token.trim() == token
        && !token
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
}

impl UpdateNotice {
    pub fn new(app_version: Option<&str>, engine_version: Option<&str>) -> Option<Self> {
        match (app_version, engine_version) {
            (None, None) => None,
            (Some(app), None) if safe_token(app) => Some(Self::App {
                version: app.to_owned(),
            }),
            (None, Some(engine)) if safe_token(engine) => Some(Self::Engine {
                version: engine.to_owned(),
            }),
            (Some(app), Some(engine)) if safe_token(app) && safe_token(engine) => Some(Self::Both {
                app_version: app.to_owned(),
                engine_version: engine.to_owned(),
            }),
            _ => None,
        }
    }

    pub fn title(&self) -> &'static str {
        "Utterlane · Update available"
    }

    pub fn body(&self) -> String {
        match self {
            Self::App { version } => format!("Utterlane Desktop {version} is available"),
            Self::Engine { version } => format!("CrispASR engine {version} is available"),
            Self::Both {
                app_version,
                engine_version,
            } => format!(
                "Utterlane Desktop {app_version} and CrispASR engine {engine_version} are available"
            ),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    RequestPermission,
    OpenSystemSettings,
    Show(Reminder),
    ShowUpdate(UpdateNotice),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Granted,
    /// This notification service has no reliable per-application permission query.
    Managed,
    SettingsOpened,
    Blocked,
    Unavailable,
    Failed,
    /// The OS accepted a request. This is not confirmation that the user saw it.
    Submitted,
}

#[cfg(windows)]
#[path = "reminders/windows.rs"]
mod native;
#[cfg(target_os = "linux")]
#[path = "reminders/linux.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "reminders/macos.rs"]
mod native;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod native {
    use super::*;
    #[derive(Default)]
    pub(super) struct Backend;
    impl Backend {
        pub fn run(&mut self, _: Command, _: usize) -> Outcome {
            Outcome::Unavailable
        }
        pub fn clear_reminders(&mut self) {}
        pub fn clear_updates(&mut self) {}
    }
}

enum BackendCall {
    Run(Command, usize),
    ClearReminders,
    ClearUpdates,
}

enum Work {
    Run {
        sequence: u64,
        epoch: u64,
        command: Command,
        window: usize,
    },
    ClearReminders,
    ClearUpdates,
}

pub struct Client {
    work: mpsc::Sender<Work>,
    results: mpsc::Receiver<(u64, Outcome)>,
    reminder_epoch: Arc<AtomicU64>,
    update_epoch: Arc<AtomicU64>,
}

impl Client {
    pub fn open() -> io::Result<Self> {
        Self::with_backend(|| {
            let mut backend = native::Backend::default();
            move |operation| match operation {
                BackendCall::Run(command, window) => backend.run(command, window),
                BackendCall::ClearReminders => {
                    backend.clear_reminders();
                    Outcome::Managed
                }
                BackendCall::ClearUpdates => {
                    backend.clear_updates();
                    Outcome::Managed
                }
            }
        })
    }

    fn with_backend<F>(make: impl FnOnce() -> F + Send + 'static) -> io::Result<Self>
    where
        F: FnMut(BackendCall) -> Outcome,
    {
        let (work, inbox) = mpsc::channel();
        let (reply, results) = mpsc::channel();
        let reminder_epoch = Arc::new(AtomicU64::new(0));
        let update_epoch = Arc::new(AtomicU64::new(0));
        let current_reminder = reminder_epoch.clone();
        let current_update = update_epoch.clone();
        thread::Builder::new()
            .name("recording-reminders".into())
            .spawn(move || {
                let mut perform = make();
                for message in inbox {
                    match message {
                        Work::Run {
                            sequence,
                            epoch,
                            command,
                            window,
                        } => {
                            let stale = match &command {
                                Command::Show(_) => {
                                    epoch != current_reminder.load(Ordering::Acquire)
                                }
                                Command::ShowUpdate(_) => {
                                    epoch != current_update.load(Ordering::Acquire)
                                }
                                Command::RequestPermission | Command::OpenSystemSettings => false,
                            };
                            if stale {
                                continue;
                            }
                            let outcome = perform(BackendCall::Run(command, window));
                            let _ = reply.send((sequence, outcome));
                        }
                        Work::ClearReminders => {
                            perform(BackendCall::ClearReminders);
                        }
                        Work::ClearUpdates => {
                            perform(BackendCall::ClearUpdates);
                        }
                    }
                }
                perform(BackendCall::ClearReminders);
                perform(BackendCall::ClearUpdates);
            })?;
        Ok(Self {
            work,
            results,
            reminder_epoch,
            update_epoch,
        })
    }

    pub fn request(
        &self,
        sequence: u64,
        command: Command,
        platform: Option<&PlatformActions>,
    ) -> io::Result<()> {
        #[cfg(windows)]
        let window = platform.map_or(0, PlatformActions::reminder_window);
        #[cfg(not(windows))]
        let window = {
            let _ = platform;
            0
        };
        let epoch = match &command {
            Command::Show(_) => self.reminder_epoch.load(Ordering::Acquire),
            Command::ShowUpdate(_) => self.update_epoch.load(Ordering::Acquire),
            Command::RequestPermission | Command::OpenSystemSettings => 0,
        };
        self.work
            .send(Work::Run {
                sequence,
                epoch,
                command,
                window,
            })
            .map_err(|_| io::Error::other("Notification worker unavailable"))
    }

    pub fn results(&self) -> impl Iterator<Item = (u64, Outcome)> + '_ {
        self.results.try_iter()
    }

    pub fn clear_reminders(&self) {
        self.reminder_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.work.send(Work::ClearReminders);
    }

    pub fn clear_updates(&self) {
        self.update_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.work.send(Work::ClearUpdates);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.clear_reminders();
        self.clear_updates();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::Mutex,
        time::{Duration, Instant},
    };

    #[test]
    fn notification_text_is_limited_to_test_or_elapsed_recording_time() {
        assert_eq!(
            Reminder::Test.body(),
            "This is a test of the hourly recording reminder."
        );
        assert_eq!(
            Reminder::Recording(1).body(),
            "Recording is still running after 1 hour. Open Utterlane to stop it."
        );
        assert!(Reminder::Recording(12).body().contains("12 hours"));
    }

    #[test]
    fn macos_bridge_submits_after_not_determined_grant_and_when_already_authorized() {
        let bridge = include_str!("reminders/macos.m");
        let rust = include_str!("reminders/macos.rs");
        // Locate the authorization helper and the notification submission path.
        let authorize_start = bridge
            .find("static int utterlane_ensure_authorized")
            .expect("bridge must separate authorization from submission");
        let notify_start = bridge
            .find("static int utterlane_notify")
            .expect("notification bridge entry point");
        let notify_end = bridge[notify_start..]
            .find("\nint utterlane_reminder")
            .map(|offset| notify_start + offset)
            .expect("reminder bridge entry point");
        let authorize = &bridge[authorize_start..notify_start];
        let notify = &bridge[notify_start..notify_end];
        // Not-determined: request authorization, return only if denied or failed,
        // re-read settings after the grant, and do not stop at the grant result.
        assert!(authorize.contains("UNAuthorizationStatusNotDetermined"));
        assert!(authorize.contains("requestAuthorizationWithOptions"));
        assert!(
            authorize.contains("if (answer != 1) return answer;"),
            "a granted request must continue instead of returning early: {authorize}"
        );
        assert!(
            !authorize.contains("return waitFor(answered, 30) ? answer : 0;"),
            "not-determined authorization must not return before submission"
        );
        assert!(
            bridge.contains("getNotificationSettingsWithCompletionHandler"),
            "authorization must read the current notification settings"
        );
        assert!(
            authorize.matches("utterlane_settings(").count() >= 2,
            "authorization must be re-read after a fresh grant: {authorize}"
        );
        // Already-authorized: the authorization helper returns granted before any
        // request, and utterlane_notify always reaches submission when a body exists.
        assert!(authorize.contains("UNAuthorizationStatusAuthorized"));
        assert!(
            !notify.contains("if (requestPermission) return 1;"),
            "an already-authorized update with requestPermission must still submit: {notify}"
        );
        assert!(notify.contains("if (authorization != 1) return authorization;"));
        assert!(notify.contains("if (!submit) return 1;"));
        let submit_start = notify
            .find("addNotificationRequest")
            .expect("submission follows authorization");
        assert!(
            submit_start > notify.find("if (!submit) return 1;").unwrap(),
            "authorization gate must precede submission"
        );
        assert!(bridge.contains("utterlane_update(bool requestPermission, const char *body)"));
        assert!(bridge.contains("body != NULL"));
        // Rust backend: if a bridge reports Granted to an update call, continue
        // with the submission attempt instead of dropping the notification.
        assert!(rust.contains("outcome == Outcome::Granted && request_permission"));
        assert!(rust.contains("utterlane_update(false, body.as_ptr())"));
    }

    #[test]
    fn update_text_is_fixed_and_accepts_only_safe_version_tokens() {
        assert_eq!(
            UpdateNotice::new(Some("0.51.0"), None).unwrap().body(),
            "Utterlane Desktop 0.51.0 is available"
        );
        assert_eq!(
            UpdateNotice::new(None, Some("CrispASR 1.2.3"))
                .unwrap()
                .body(),
            "CrispASR engine CrispASR 1.2.3 is available"
        );
        assert_eq!(
            UpdateNotice::new(Some("0.51.0"), Some("1.2.3"))
                .unwrap()
                .body(),
            "Utterlane Desktop 0.51.0 and CrispASR engine 1.2.3 are available"
        );
        assert_eq!(
            UpdateNotice::new(Some("0.51.0"), None).unwrap().title(),
            "Utterlane · Update available"
        );
        assert!(UpdateNotice::new(None, None).is_none());
        let long = "x".repeat(65);
        for bad in ["", "a\nb", "path/to", "a\\b", long.as_str(), " a", "a "] {
            assert!(UpdateNotice::new(Some(bad), None).is_none(), "{bad:?}");
            assert!(UpdateNotice::new(Some("0.51.0"), Some(bad)).is_none());
        }
    }

    #[test]
    fn stop_invalidates_queued_notifications_while_permission_is_pending() {
        let (entered, started) = mpsc::channel();
        let (answer, wait) = mpsc::channel();
        let (clear, cleared) = mpsc::channel();
        let mut wait = Some(wait);
        let client = Client::with_backend(move || {
            let mut wait = wait.take();
            let entered = entered.clone();
            let clear = clear.clone();
            move |op| match op {
                BackendCall::Run(Command::RequestPermission, _) => {
                    if let Some(wait) = wait.take() {
                        entered.send(()).unwrap();
                        wait.recv_timeout(Duration::from_secs(3)).unwrap();
                    }
                    Outcome::Blocked
                }
                BackendCall::Run(_, _) => {
                    panic!("stale notification, unexpected post or settings launch")
                }
                BackendCall::ClearReminders => {
                    let _ = clear.send(());
                    Outcome::Managed
                }
                BackendCall::ClearUpdates => Outcome::Managed,
            }
        })
        .unwrap();
        client.request(1, Command::RequestPermission, None).unwrap();
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        client
            .request(2, Command::Show(Reminder::Recording(1)), None)
            .unwrap();
        client.clear_reminders();
        answer.send(()).unwrap();
        cleared.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            client.results().collect::<Vec<_>>(),
            [(1, Outcome::Blocked)]
        );
    }

    #[test]
    fn clearing_reminders_leaves_queued_and_delivered_update_notifications_alone() {
        #[derive(Default)]
        struct Fake {
            reminder: Option<u64>,
            update: Option<String>,
        }
        let state = Arc::new(Mutex::new(Fake::default()));
        let (log_tx, log_rx) = mpsc::channel();
        let (entered, _started) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let backend_state = state.clone();
        let client = Client::with_backend(move || {
            let state = backend_state.clone();
            let log = log_tx.clone();
            let entered = entered.clone();
            let mut gate = Some(gate);
            move |op| {
                let label = match &op {
                    BackendCall::Run(Command::RequestPermission, _) => "run:permission",
                    BackendCall::Run(Command::Show(Reminder::Recording(hour)), _) => {
                        state.lock().unwrap().reminder = Some(*hour);
                        "run:reminder"
                    }
                    BackendCall::Run(Command::ShowUpdate(_), _) => {
                        let Command::ShowUpdate(notice) = op_command(&op) else {
                            unreachable!()
                        };
                        state.lock().unwrap().update = Some(notice.body());
                        "run:update"
                    }
                    BackendCall::Run(Command::Show(_), _) => "run:other",
                    BackendCall::Run(_, _) => "run:other",
                    BackendCall::ClearReminders => {
                        state.lock().unwrap().reminder = None;
                        "clear_reminders"
                    }
                    BackendCall::ClearUpdates => {
                        state.lock().unwrap().update = None;
                        "clear_updates"
                    }
                };
                let _ = log.send(label.to_owned());
                match op {
                    BackendCall::Run(Command::RequestPermission, _) => {
                        if let Some(gate) = gate.take() {
                            let _ = entered.send(());
                            let _ = gate.recv_timeout(Duration::from_secs(3));
                        }
                        Outcome::Managed
                    }
                    BackendCall::Run(Command::ShowUpdate(_) | Command::Show(_), _) => {
                        Outcome::Submitted
                    }
                    BackendCall::Run(_, _) => Outcome::Unavailable,
                    BackendCall::ClearReminders | BackendCall::ClearUpdates => Outcome::Managed,
                }
            }
        })
        .unwrap();
        // RequestPermission holds the worker while the reminder, update and clear queue behind it.
        client.request(1, Command::RequestPermission, None).unwrap();
        log_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        client
            .request(2, Command::Show(Reminder::Recording(1)), None)
            .unwrap();
        let notice = UpdateNotice::new(Some("0.51.0"), None).unwrap();
        client
            .request(3, Command::ShowUpdate(notice), None)
            .unwrap();
        client.clear_reminders();
        release.send(()).unwrap();
        let next: Vec<_> = (0..2)
            .map(|_| log_rx.recv_timeout(Duration::from_secs(3)).unwrap())
            .collect();
        assert_eq!(next, ["run:update", "clear_reminders"]);
        {
            let state = state.lock().unwrap();
            assert_eq!(state.reminder, None);
            assert_eq!(
                state.update.as_deref(),
                Some("Utterlane Desktop 0.51.0 is available")
            );
        }
        let results: Vec<_> = client.results().collect();
        assert!(results.contains(&(1, Outcome::Managed)) || results.contains(&(1, Outcome::Blocked)));
        assert!(results.contains(&(3, Outcome::Submitted)), "{results:?}");
        assert!(!results.iter().any(|(sequence, _)| *sequence == 2));
        // The delivered update survives an independent reminder clear.
        client
            .request(4, Command::Show(Reminder::Recording(5)), None)
            .unwrap();
        assert_eq!(
            log_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            "run:reminder"
        );
        client.clear_updates();
        assert_eq!(
            log_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            "clear_updates"
        );
        assert_eq!(state.lock().unwrap().reminder, Some(5));
        assert!(state.lock().unwrap().update.is_none());
        // Clearing reminders after clear_updates only affects the reminder slot.
        client.clear_reminders();
        assert_eq!(
            log_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            "clear_reminders"
        );
        assert!(state.lock().unwrap().reminder.is_none());
    }

    fn op_command(op: &BackendCall) -> Command {
        match op {
            BackendCall::Run(command, _) => command.clone(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn blocked_update_delivery_is_reported_without_panicking_or_losing_sequence() {
        let client = Client::with_backend(|| {
            move |op| match op {
                BackendCall::Run(Command::ShowUpdate(_), _) => Outcome::Blocked,
                BackendCall::Run(_, _) => Outcome::Unavailable,
                BackendCall::ClearReminders | BackendCall::ClearUpdates => Outcome::Managed,
            }
        })
        .unwrap();
        let notice = UpdateNotice::new(None, Some("CrispASR 2.0")).unwrap();
        client
            .request(99, Command::ShowUpdate(notice), None)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let results: Vec<_> = client.results().collect();
            if !results.is_empty() {
                assert_eq!(results, [(99, Outcome::Blocked)]);
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }
}
