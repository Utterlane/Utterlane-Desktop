//! Local desktop notifications. The interface accepts only a test marker or a completed-hour count; callers cannot supply captions, paths, device names or arbitrary text.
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    RequestPermission,
    OpenSystemSettings,
    Show(Reminder),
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
        pub fn clear(&mut self) {}
    }
}

enum Work {
    Run {
        sequence: u64,
        epoch: u64,
        command: Command,
        window: usize,
    },
    Clear,
}

pub struct Client {
    work: mpsc::Sender<Work>,
    results: mpsc::Receiver<(u64, Outcome)>,
    epoch: Arc<AtomicU64>,
}

impl Client {
    pub fn open() -> io::Result<Self> {
        Self::with_backend(|| {
            let mut backend = native::Backend::default();
            move |operation| match operation {
                Some((command, window)) => backend.run(command, window),
                None => {
                    backend.clear();
                    Outcome::Managed
                }
            }
        })
    }

    fn with_backend<F>(make: impl FnOnce() -> F + Send + 'static) -> io::Result<Self>
    where
        F: FnMut(Option<(Command, usize)>) -> Outcome,
    {
        let (work, inbox) = mpsc::channel();
        let (reply, results) = mpsc::channel();
        let epoch = Arc::new(AtomicU64::new(0));
        let current = epoch.clone();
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
                            if matches!(command, Command::Show(_))
                                && epoch != current.load(Ordering::Acquire)
                            {
                                continue;
                            }
                            let outcome = perform(Some((command, window)));
                            let _ = reply.send((sequence, outcome));
                        }
                        Work::Clear => {
                            perform(None);
                        }
                    }
                }
                perform(None);
            })?;
        Ok(Self {
            work,
            results,
            epoch,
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
        self.work
            .send(Work::Run {
                sequence,
                epoch: self.epoch.load(Ordering::Acquire),
                command,
                window,
            })
            .map_err(|_| io::Error::other("Notification worker unavailable"))
    }

    pub fn results(&self) -> impl Iterator<Item = (u64, Outcome)> + '_ {
        self.results.try_iter()
    }
    pub fn clear(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.work.send(Work::Clear);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
    fn stop_invalidates_queued_notifications_while_permission_is_pending() {
        let (entered, started) = mpsc::channel();
        let (answer, wait) = mpsc::channel();
        let (clear, cleared) = mpsc::channel();
        let client = Client::with_backend(move || {
            move |op| match op {
                Some((Command::RequestPermission, _)) => {
                    entered.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(3)).unwrap();
                    Outcome::Blocked
                }
                Some(_) => panic!("stale notification, unexpected post or settings launch"),
                None => {
                    let _ = clear.send(());
                    Outcome::Managed
                }
            }
        })
        .unwrap();
        client.request(1, Command::RequestPermission, None).unwrap();
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        client
            .request(2, Command::Show(Reminder::Recording(1)), None)
            .unwrap();
        client.clear();
        answer.send(()).unwrap();
        cleared.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            client.results().collect::<Vec<_>>(),
            [(1, Outcome::Blocked)]
        );
    }
}
