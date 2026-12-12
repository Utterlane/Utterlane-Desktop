//! Explicit no-retention Lecture. This API takes no workspace path or take ID. Only selected routes open, only the primary feeds ASR, and Stop produces counts rather than a journal, job, or transcript.

use super::{
    CaptureSource, EngineSelection, HourlyReminder, InputError, InputFormat, InputStatus,
    RecordingAwareness, WordClock, recording_warning,
    tracks::{MAX_LABEL, MAX_ROUTES},
};
use crate::live::{Live, LiveMonitor, LivePhase};
use std::{
    fmt, io,
    sync::{Arc, Mutex},
    thread,
    time::{Instant, SystemTime},
};
use utterlane_audio_input::{InputSession, group_status, start_source};

const MAX_CAPTION_BYTES: usize = 8192;

#[derive(Clone, Default, Eq, PartialEq)]
pub struct TransientCaption {
    /// None means recognition was not configured. Failed means captions are unavailable; selected healthy inputs can still be active.
    pub phase: Option<LivePhase>,
    pub text: String,
}

impl fmt::Debug for TransientCaption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransientCaption")
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

struct MemorySink {
    live: Option<Live>,
    frames: u64,
}

impl MemorySink {
    fn drain(&mut self, words: &WordClock) {
        if let Some(live) = &mut self.live {
            live.drain(|segment| {
                // Live retains only the most recent accepted segment. An invalid oversized result disables captions alone, never the physical input.
                if segment.text.len() > MAX_CAPTION_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "caption exceeded the in-memory limit",
                    ));
                }
                if segment.text.chars().any(char::is_alphanumeric) {
                    words.received();
                }
                Ok(()) // Accept for transient display only. No Store, file, job, or recovery checkpoint.
            });
        }
    }
}

struct Primary {
    sink: Mutex<MemorySink>,
    monitor: Option<LiveMonitor>,
    words: WordClock,
}

impl Primary {
    fn new(selection: Option<EngineSelection>) -> Self {
        let live = selection.map(Live::start);
        let monitor = live.as_ref().map(|live| live.monitor.clone());
        Self {
            sink: Mutex::new(MemorySink { live, frames: 0 }),
            monitor,
            words: WordClock::default(),
        }
    }

    fn accept(&self, format: InputFormat, pcm: &[i16]) {
        if self.monitor.is_none() {
            return;
        }
        let mut sink = self.sink.lock().unwrap_or_else(|p| p.into_inner());
        sink.drain(&self.words);
        sink.frames += (pcm.len() / usize::from(format.channels)) as u64;
        let end = sink.frames;
        if let Some(live) = &mut sink.live {
            live.offer(format, end, pcm);
        }
    }

    fn caption(&self) -> TransientCaption {
        // A render endpoint may deliver no more buffers when playback pauses. The service tick can still collect previously decoded words without waiting for another packet or inference.
        if let Ok(mut sink) = self.sink.try_lock() {
            sink.drain(&self.words);
        }
        let Some(monitor) = &self.monitor else {
            return TransientCaption::default();
        };
        let snapshot = monitor.snapshot();
        TransientCaption {
            phase: Some(snapshot.phase),
            text: snapshot.tentative.or(snapshot.latest).map(|s| s.text).unwrap_or_default(),
        }
    }
}

#[cfg(test)]
fn unavailable() -> InputStatus {
    InputStatus::Failed(InputError::Input(
        "Selected lecture source unavailable.".into(),
    ))
}

fn private_error(error: InputError) -> InputError {
    match error {
        InputError::Input(_) => InputError::Input("Selected lecture source unavailable.".into()),
        InputError::Consumer(_) => InputError::Consumer("Lecture input processing stopped.".into()),
        error => error,
    }
}

fn route_status(route: &Result<InputSession, InputError>) -> InputStatus {
    match route {
        Ok(input) => match input.status() {
            InputStatus::Failed(e) => InputStatus::Failed(private_error(e)),
            other => other,
        },
        Err(error) => InputStatus::Failed(error.clone()),
    }
}

fn validate_sources(sources: &[CaptureSource]) -> io::Result<()> {
    if !(1..=MAX_ROUTES).contains(&sources.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "select one or more lecture sources",
        ));
    }
    for (idx, source) in sources.iter().enumerate() {
        let name = match source {
            CaptureSource::Input(n) | CaptureSource::Playback(n) => n,
        };
        if sources[..idx].contains(source)
            || name
                .as_ref()
                .is_some_and(|s| s.trim().is_empty() || s.len() > MAX_LABEL)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid or duplicate lecture source",
            ));
        }
    }
    Ok(())
}

fn open_routes<S: Send>(
    sources: Vec<CaptureSource>,
    primary: &Arc<Primary>,
    open: impl Fn(CaptureSource, Option<Arc<Primary>>) -> Result<S, InputError> + Sync,
) -> Vec<Result<S, InputError>> {
    thread::scope(|scope| {
        let workers: Vec<_> = sources
            .into_iter()
            .enumerate()
            .map(|(index, source)| {
                let sink = (index == 0).then(|| primary.clone());
                let open = &open;
                thread::Builder::new()
                    .name(format!("lecture-input-{index}"))
                    .spawn_scoped(scope, move || open(source, sink))
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker
                    .ok()
                    .and_then(|worker| worker.join().ok())
                    .unwrap_or_else(|| {
                        Err(InputError::Input(
                            "Lecture capture worker unavailable.".into(),
                        ))
                    })
                    .map_err(private_error)
            })
            .collect()
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransientRouteStatus {
    pub index: usize,
    pub status: InputStatus,
    /// Delivered to the in-memory consumer; never a saved-frame count.
    pub accepted_frames: u64,
}

#[derive(Debug)]
pub struct TransientOutcome {
    pub index: usize,
    pub result: Result<u64, InputError>,
}

#[must_use = "dropping the lecture releases its inputs; there is no recoverable take"]
pub struct TransientLecture {
    routes: Vec<Result<InputSession, InputError>>,
    primary: Arc<Primary>,
    started: Instant,
    wall: SystemTime,
    reminder: HourlyReminder,
}

impl TransientLecture {
    /// Off the GUI thread. The caller must select this mode explicitly for a Lecture with both retention options off. There is no default source, device substitution, or durable fallback.
    pub fn start(
        sources: Vec<CaptureSource>,
        selection: Option<EngineSelection>,
    ) -> io::Result<Self> {
        validate_sources(&sources)?;
        let primary = Arc::new(Primary::new(selection));
        let routes = open_routes(sources, &primary, |source, sink| {
            start_source(source, move |format, pcm| {
                if let Some(primary) = &sink {
                    primary.accept(format, pcm);
                }
                Ok(())
            })
        });
        let started = primary.words.start();
        Ok(Self {
            routes,
            primary,
            started,
            wall: SystemTime::now(),
            reminder: HourlyReminder::default(),
        })
    }

    pub fn status(&self) -> InputStatus {
        let opened = self.routes.iter().flatten().map(|input| {
            let (status, failed_at) = input.status_and_failure_time();
            let private_status = match status {
                InputStatus::Failed(error) => InputStatus::Failed(private_error(error)),
                status => status,
            };
            (private_status, failed_at)
        });
        let unopened = self.routes.iter().filter_map(|route| route.as_ref().err())
            .map(|error| (InputStatus::Failed(error.clone()), None));
        group_status(opened.chain(unopened))
    }

    pub fn has_failed_route(&self) -> bool {
        self.routes.iter().any(|route| matches!(route_status(route), InputStatus::Failed(_)))
    }

    pub fn has_accepted_audio(&self) -> bool {
        self.routes.iter().flatten().any(|input| input.accepted_frames() > 0)
    }

    pub fn statuses(&self) -> Vec<TransientRouteStatus> {
        self.routes
            .iter()
            .enumerate()
            .map(|(index, route)| TransientRouteStatus {
                index,
                status: route_status(route),
                accepted_frames: route.as_ref().map_or(0, InputSession::accepted_frames),
            })
            .collect()
    }

    pub fn caption(&self) -> TransientCaption {
        let mut view = self.primary.caption();
        if view.phase.is_some() && matches!(route_status(&self.routes[0]), InputStatus::Failed(_)) {
            view.phase = Some(LivePhase::Failed);
        }
        view
    }

    pub fn awareness(&self) -> RecordingAwareness {
        let Some(input) = self.routes[0].as_ref().ok() else {
            return RecordingAwareness::default();
        };
        if matches!(input.status(), InputStatus::Failed(_)) {
            return RecordingAwareness::default();
        }
        let (sequence, levels) = input.meter_snapshot();
        let warning = recording_warning(
            self.started.elapsed(),
            self.primary.words.last_word(),
            &levels,
            self.primary.monitor.as_ref().is_some_and(LiveMonitor::has_wordless_decode),
        );
        RecordingAwareness { levels, sequence, warning }
    }

    pub fn take_hourly_reminder(&mut self, enabled: bool) -> Option<u64> {
        if self.status() != InputStatus::Ready {
            return None;
        }
        self.reminder.poll(
            self.started
                .elapsed()
                .max(self.wall.elapsed().unwrap_or_default()),
            enabled,
        )
    }

    fn signal_stop(&self) {
        for input in self.routes.iter().filter_map(|s| s.as_ref().ok()) {
            input.request_stop();
        }
    }

    pub fn release_devices(&self) -> io::Result<()> {
        self.signal_stop();
        for input in self.routes.iter().filter_map(|s| s.as_ref().ok()) {
            input.wait_for_device_release().map_err(io::Error::other)?;
        }
        Ok(())
    }

    /// Counts report delivery only. No text, raw audio, recovery ID or result path escapes on Stop.
    pub fn stop(mut self) -> Vec<TransientOutcome> {
        self.signal_stop();
        std::mem::take(&mut self.routes)
            .into_iter()
            .enumerate()
            .map(|(index, route)| TransientOutcome {
                index,
                result: route.and_then(InputSession::stop).map_err(private_error),
            })
            .collect()
    }
}

impl Drop for TransientLecture {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
        time::Duration,
    };

    #[test]
    fn invalid_transient_lecture_routes_never_open_the_default_microphone() {
        assert!(TransientLecture::start(vec![], None).is_err());
        let source = CaptureSource::Input(None);
        assert!(TransientLecture::start(vec![source.clone(), source], None).is_err());
    }

    #[test]
    fn one_failed_route_does_not_end_another_confirmed_stream() {
        assert_eq!(
            group_status([(unavailable(), None), (InputStatus::Ready, None)]),
            InputStatus::Ready
        );
        assert_eq!(
            group_status([(unavailable(), None), (InputStatus::Starting, None)]),
            InputStatus::Starting
        );
        assert!(matches!(
            group_status([(unavailable(), None), (unavailable(), None)]),
            InputStatus::Failed(_)
        ));
    }

    #[test]
    #[ignore = "invoked only in the isolated no-retention sandbox"]
    fn no_retention_child() {
        let role = std::env::var("UTTERLANE_VOLATILE_CASE").unwrap();
        let paths = PathBuf::from(std::env::var_os("UTTERLANE_VOLATILE_FIXTURES").unwrap());
        let selection = (role != "disabled").then(|| EngineSelection {
            executable: paths.join(format!("volatile-fixture{}", std::env::consts::EXE_SUFFIX)),
            model: paths.join(format!("{role}.gguf")),
            language: None,
            resources: Default::default(),
        });
        let primary = Arc::new(Primary::new(selection));
        let format = InputFormat {
            sample_rate: 10,
            channels: 1,
        };
        let mut pcm = [0i16; 30];
        pcm[0] = 1000;
        let sources = vec![
            CaptureSource::Playback(Some("private-test-playback".into())),
            CaptureSource::Input(Some("private-test-unavailable".into())),
            CaptureSource::Input(Some("private-test-aux".into())),
        ];
        validate_sources(&sources).unwrap();
        let opened = open_routes(sources, &primary, |route, sink| match route {
            CaptureSource::Playback(Some(name)) if name == "private-test-playback" => {
                sink.unwrap().accept(format, &pcm);
                Ok(pcm.len())
            }
            CaptureSource::Input(Some(name)) if name == "private-test-unavailable" => {
                assert!(sink.is_none());
                Err(InputError::Input(name))
            }
            CaptureSource::Input(Some(name)) if name == "private-test-aux" => {
                assert!(
                    sink.is_none(),
                    "a second route must never feed private audio into primary recognition"
                );
                Ok(12)
            }
            _ => panic!("opened an unselected route"),
        });
        assert_eq!(opened[0], Ok(30));
        assert!(matches!(&opened[1], Err(InputError::Input(s)) if !s.contains("private-test")));
        assert_eq!(opened[2], Ok(12));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let view = primary.caption();
            let reached = match role.as_str() {
                "success" => view.text == "temporary synthetic caption",
                "disabled" => view.phase.is_none() && view.text.is_empty(),
                "missing" | "oversize" => {
                    view.phase == Some(LivePhase::Failed) && view.text.is_empty()
                }
                _ => unreachable!(),
            };
            if reached {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected in-memory state not reached"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(primary.words.last_word().is_some(), role == "success");
        // After model failure additional PCM is still accepted, without secretly switching to a recoverable take.
        primary.accept(format, &[20; 16]);
        std::process::exit(37);
    }

    #[test]
    fn positive_failed_disabled_and_oversized_caption_runs_leave_no_files_even_after_abrupt_exit() {
        let root = tempfile::tempdir().unwrap();
        let fixtures = root.path().join("fixtures");
        fs::create_dir(&fixtures).unwrap();
        let executable = fixtures.join(format!("volatile-fixture{}", std::env::consts::EXE_SUFFIX));
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recording/volatile_cli.rs");
        assert!(
            Command::new("rustc")
                .arg("--edition=2024")
                .arg(fixture)
                .arg("-o")
                .arg(executable)
                .status()
                .unwrap()
                .success()
        );
        for role in ["success", "oversize"] {
            fs::write(fixtures.join(format!("{role}.gguf")), b"GGUF").unwrap();
        }
        for role in ["success", "missing", "disabled", "oversize"] {
            let sandbox = root.path().join(role);
            fs::create_dir(&sandbox).unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap());
            for key in [
                "TMP",
                "TEMP",
                "TMPDIR",
                "HOME",
                "APPDATA",
                "LOCALAPPDATA",
                "XDG_DATA_HOME",
                "XDG_CACHE_HOME",
                "XDG_STATE_HOME",
            ] {
                child.env(key, &sandbox);
            }
            let output = child
                .current_dir(&sandbox)
                .args([
                    "--ignored",
                    "--exact",
                    "recording::transient::tests::no_retention_child",
                ])
                .env("UTTERLANE_VOLATILE_CASE", role)
                .env("UTTERLANE_VOLATILE_FIXTURES", &fixtures)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(37),
                "{role}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            for captured in [&output.stdout, &output.stderr] {
                let logs = String::from_utf8_lossy(captured);
                assert!(!logs.contains("temporary synthetic caption"));
                assert!(!logs.contains("private-test-"));
            }
            assert_eq!(
                fs::read_dir(&sandbox).unwrap().count(),
                0,
                "{role} wrote application data"
            );
        }
    }
}
