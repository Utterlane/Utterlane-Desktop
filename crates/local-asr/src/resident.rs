//! Owned pipe session for the version-matched bundled CrispASR. External CLI selections never load a companion library.
use super::speech_protocol::{
    CAPTION_PROTOCOL_ENV, CAPTIONS, FULL_SOURCE, FULL_TIMING, FULL_TIMING_ENV,
    MAX_CAPTION_BYTES, MAX_TIMING_BYTES, OWNED_FRAMES, OWNERSHIP_PROTOCOL_ENV, PCM_PROGRESS,
    PCM_PROGRESS_ENV, PCM_PROGRESS_PROTOCOL, PCM_TIMING_ENV, TIMED_WORD_PROTOCOL, WORD_ENDS_ENV,
    resident_backend_supported, supports_optional_timing,
};
use super::{
    AsrError, Cancellation, DecodeEvent, DecodeObserver, DecodeProgress, Input, OwnedChild,
    RecordingPriority, command, parse_timed_words, transcript, write_pcm,
};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::{Path, PathBuf},
    process::{ChildStdin, Stdio},
    sync::{
        Arc, Mutex, TryLockError, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

mod admission;
mod watchdog;
use admission::{Admission, Permit};
use watchdog::RecognitionDeadline;

const NEVER: u32 = u32::MAX;
const MAX_SAMPLES: u32 = 32_000_000;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static WORK_PENDING: AtomicBool = AtomicBool::new(false);
static ADMISSION: Admission = Admission::new();
static IDLE: AtomicU32 = AtomicU32::new(20);
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static CONTROL: Mutex<Option<Weak<Mutex<OwnedChild>>>> = Mutex::new(None);
static SELECTED: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

pub fn enable() {
    ADMISSION.set_enabled(true);
}

pub(super) fn close_recording_input(priority: &RecordingPriority) {
    ADMISSION.close_input(priority);
}

pub(super) fn wake_cancelled_requests() {
    ADMISSION.wake_cancelled();
}

pub fn set_idle_minutes(minutes: Option<u32>) {
    IDLE.store(minutes.unwrap_or(NEVER), Ordering::Relaxed);
    reap_idle();
}

pub fn maintain(work_pending: bool) {
    WORK_PENDING.store(work_pending, Ordering::Release);
    reap_idle();
}

/// None represents an external or unset model. A queued request retains its original selection until it drains.
pub fn select(model: Option<PathBuf>) {
    *SELECTED.lock().unwrap_or_else(|error| error.into_inner()) =
        Some(model.and_then(|path| path.canonicalize().ok()));
    reap_idle();
}

pub(crate) fn stop_for_switch() -> Result<(), crate::engine::EngineError> {
    interrupt_child();
    let mut slot = match SESSION.try_lock() {
        Ok(slot) => slot,
        Err(TryLockError::WouldBlock) => {
            return Err(crate::engine::EngineError::ResidentBusy(
                "The resident speech worker is still busy.".into(),
            ));
        }
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
    };
    if let Some(session) = slot.take() {
        session
            .child
            .terminate_and_reap()
            .map_err(|_| {
                crate::engine::EngineError::ResidentBusy(
                    "The resident speech worker could not be stopped.".into(),
                )
            })?;
    } else {
        let child = CONTROL
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(child) = child {
            child
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .terminate_and_reap()
                .map_err(|_| {
                    crate::engine::EngineError::ResidentBusy(
                        "The resident speech worker could not be stopped.".into(),
                    )
                })?;
        }
    }
    let still_attached = CONTROL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .and_then(Weak::upgrade)
        .is_some();
    if still_attached {
        return Err(crate::engine::EngineError::ResidentBusy(
            "The resident speech worker is still attached.".into(),
        ));
    }
    Ok(())
}

pub fn shutdown() {
    ADMISSION.set_enabled(false);
    WORK_PENDING.store(false, Ordering::Release);
    // The controller can interrupt even a blocked PCM write. Never wait for the request mutex before stopping its child.
    interrupt_child();
    SESSION
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
}

fn interrupt_child() {
    let child = CONTROL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .and_then(Weak::upgrade);
    if let Some(child) = child {
        let _ = child.lock().unwrap_or_else(|error| error.into_inner()).terminate_and_reap();
    }
}

/// Request I/O never takes this lock; Quit can stop the child while the input writer is blocked.
struct ChildControl(Arc<Mutex<OwnedChild>>);

impl ChildControl {
    fn attach(child: OwnedChild) -> io::Result<Self> {
        let mut control = CONTROL.lock().unwrap_or_else(|error| error.into_inner());
        if !ADMISSION.is_enabled() {
            return Err(super::cancelled_error());
        }
        let child = Arc::new(Mutex::new(child));
        *control = Some(Arc::downgrade(&child));
        Ok(Self(child))
    }

    fn terminate_and_reap(&self) -> io::Result<()> {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).terminate_and_reap()
    }

    #[cfg(test)]
    fn id(&self) -> u32 {
        self.0.lock().unwrap().0.id()
    }
}

impl Drop for ChildControl {
    fn drop(&mut self) {
        CONTROL.lock().unwrap_or_else(|error| error.into_inner()).take();
    }
}

pub fn available() -> bool {
    ADMISSION.is_enabled()
        && crate::engine::active_executable()
            .and_then(|engine| bundle_paths(&engine))
            .is_some()
}

fn reap_idle() {
    if ACTIVE.load(Ordering::Acquire) != 0 || WORK_PENDING.load(Ordering::Acquire) {
        return;
    }
    let mut slot = match SESSION.try_lock() {
        Ok(slot) => slot,
        Err(TryLockError::Poisoned(error)) => {
            let mut slot = error.into_inner();
            slot.take();
            SESSION.clear_poison();
            return;
        }
        Err(TryLockError::WouldBlock) => return,
    };
    if slot.as_ref().is_some_and(|session| {
            let deselected = SELECTED
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .is_some_and(|selected| selected.as_ref() != Some(&session.model));
            deselected
                || expired(
                    session.last_used,
                    Instant::now(),
                    IDLE.load(Ordering::Relaxed),
                )
        })
    {
        slot.take();
    }
}

fn expired(since: Instant, now: Instant, minutes: u32) -> bool {
    minutes != NEVER
        && now.saturating_duration_since(since) >= Duration::from_secs(u64::from(minutes) * 60)
}

/// The controller can block until the resident model's actual deadline when it has no other work.
pub fn next_idle_check() -> Option<Duration> {
    let minutes = IDLE.load(Ordering::Relaxed);
    if minutes == NEVER {
        return None;
    }
    let slot = match SESSION.try_lock() {
        Ok(slot) => slot,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
        Err(TryLockError::WouldBlock) => return Some(Duration::from_millis(100)),
    };
    let session = slot.as_ref()?;
    if ACTIVE.load(Ordering::Acquire) != 0 || WORK_PENDING.load(Ordering::Acquire) {
        // A currently held lease could release without another controller request.
        return Some(Duration::from_secs(1));
    }
    Some(Duration::from_secs(u64::from(minutes) * 60).saturating_sub(session.last_used.elapsed()))
}

#[derive(Clone, Debug)]
pub(super) struct Lease {
    state: Arc<LeaseState>,
    pub(super) recording: Option<RecordingPriority>,
}

#[derive(Debug)]
struct LeaseState {
    paths: Paths,
    active: AtomicBool,
    usable: AtomicBool,
}

struct AdmittedSession {
    slot: std::sync::MutexGuard<'static, Option<Session>>,
    // Drop the session lock before making the next request eligible.
    _permit: Permit<'static>,
}

impl Lease {
    #[cfg(feature = "test-fixtures")]
    pub(super) fn fixture_lease(worker: PathBuf, dll: PathBuf, backend: String) -> Self {
        Self {
            state: Arc::new(LeaseState {
                paths: Paths {
                    worker,
                    dll,
                    backend,
                },
                active: AtomicBool::new(false),
                usable: AtomicBool::new(true),
            }),
            recording: None,
        }
    }

    pub(super) fn for_engine(executable: &Path, backend: &str) -> Option<Self> {
        if !ADMISSION.is_enabled()
            || !crate::engine::is_packaged_or_managed_executable(executable)
        {
            return None;
        }
        Self::for_resolved_bundle(executable, backend)
    }

    /// Build a lease for a bundle whose worker, library and resolved backend have already
    /// been selected. The bundled-engine admission check stays in `for_engine`; tests use
    /// this seam with the synthetic worker fixture instead of a real GPU or model.
    fn for_resolved_bundle(executable: &Path, backend: &str) -> Option<Self> {
        if !resident_backend_supported(backend) {
            return None;
        }
        let paths = paths(executable, backend)?;
        Some(Self {
            state: Arc::new(LeaseState {
                paths,
                active: AtomicBool::new(false),
                usable: AtomicBool::new(true),
            }),
            recording: None,
        })
    }

    pub(super) fn supports_timed_words(
        &self,
        model: &Path,
        model_file: &File,
        cancel: &Cancellation,
        threads: Option<u16>,
    ) -> Result<bool, AsrError> {
        let slot = self.open_session(model, model_file, cancel, false, threads)?;
        Ok(slot.as_ref().and_then(|session| session.slot.as_ref())
            .is_some_and(|session| session.protocol >= TIMED_WORD_PROTOCOL))
    }

    pub(super) fn recovery_inputs(&self) -> [PathBuf; 2] {
        [self.state.paths.worker.clone(), self.state.paths.dll.clone()]
    }

    fn open_session(
        &self,
        model: &Path,
        model_file: &File,
        cancel: &Cancellation,
        draft: bool,
        threads: Option<u16>,
    ) -> Result<Option<AdmittedSession>, AsrError> {
        if !self.state.usable.load(Ordering::Acquire) {
            return Ok(None);
        }
        if !self.state.active.swap(true, Ordering::AcqRel) {
            ACTIVE.fetch_add(1, Ordering::AcqRel);
        }
        let wait_error = |error| AsrError::Io("Wait for speech session", error);
        let recording = self.recording.as_ref();
        let permit = if draft {
            let Some(permit) = ADMISSION.try_opportunistic(recording, cancel).map_err(wait_error)?
            else {
                return Ok(None);
            };
            permit
        } else {
            ADMISSION.acquire(recording, cancel).map_err(wait_error)?
        };
        let mut slot = if draft {
            match SESSION.try_lock() {
                Ok(slot) => slot,
                Err(TryLockError::Poisoned(error)) => error.into_inner(),
                Err(TryLockError::WouldBlock) => return Ok(None),
            }
        } else {
            SESSION.lock().unwrap_or_else(|error| error.into_inner())
        };
        cancel.check().map_err(wait_error)?;
        if !ADMISSION.is_enabled() {
            return Err(wait_error(super::cancelled_error()));
        }
        if slot.as_ref().is_some_and(|session| !session.matches(&self.state.paths, model, model_file, threads)) {
            slot.take();
        }
        if slot.is_none() {
            match Session::open(&self.state.paths, model, model_file, cancel, threads) {
                Ok(session) => *slot = Some(session),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    return Err(AsrError::Io("Start resident speech worker", error));
                }
                // An older or incomplete bundle can still use its checked CLI, before any PCM was sent.
                Err(_) => {
                    self.state.usable.store(false, Ordering::Release);
                    return Ok(None);
                }
            }
        }
        Ok(Some(AdmittedSession { slot, _permit: permit }))
    }

    pub(super) fn transcribe(
        &self,
        model: &Path,
        model_file: &File,
        input: &mut Input<'_>,
        language: Option<&str>,
        cancel: &Cancellation,
        observer: Option<DecodeObserver<'_>>,
        draft: bool,
        threads: Option<u16>,
        owned: Option<Range<u32>>,
    ) -> Result<Option<String>, AsrError> {
        let owns_frames = owned.is_some();
        if !self.state.usable.load(Ordering::Acquire) {
            return if owns_frames {
                Err(AsrError::Io(
                    "Decode a timed speech window",
                    io::Error::other("resident speech worker is unavailable after an earlier failure"),
                ))
            } else {
                Ok(None)
            };
        }
        let Some(pcm) = request(input).map_err(|e| AsrError::Io("Read resident audio", e))? else {
            return if owns_frames {
                Err(AsrError::Io(
                    "Decode a timed speech window",
                    io::Error::other("resident speech worker cannot read this timed window"),
                ))
            } else {
                Ok(None)
            };
        };
        let Some(mut admitted) = self.open_session(model, model_file, cancel, draft, threads)? else {
            return if owns_frames {
                Err(AsrError::Io(
                    "Decode a timed speech window",
                    io::Error::other("resident speech worker is unavailable"),
                ))
            } else {
                Ok(None)
            };
        };
        let slot = &mut admitted.slot;
        let session = slot.as_mut().expect("a session was opened under the lock");
        if owns_frames && session.protocol < TIMED_WORD_PROTOCOL {
            return Err(AsrError::Io(
                "Decode a timed speech window",
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "resident speech worker does not support timed words",
                ),
            ));
        }
        let result = session.decode(input, pcm, language, cancel, observer, owned);
        match result {
            Ok((bytes, timing)) => {
                session.last_used = Instant::now();
                cancel
                    .check()
                    .map_err(|e| AsrError::Io("Resident speech worker", e))?;
                if owns_frames {
                    String::from_utf8(bytes)
                        .map(Some)
                        .map_err(|error| AsrError::Io("Read timed speech result", io::Error::other(error)))
                } else {
                    let text = transcript(&bytes)?;
                    if let Some(DecodeObserver::FullTiming { words, .. }) = observer
                        && let Some(timing) = timing
                        && let Ok(parsed) = parse_timed_words(&timing, pcm.samples / u32::from(pcm.channels))
                        && parsed.iter().map(|word| word.text.as_str()).collect::<String>().trim() == text
                    {
                        *words.lock().expect("speech timings receiver is not poisoned") = Some(parsed);
                    }
                    Ok(Some(text))
                }
            }
            Err(error) => {
                slot.take();
                if error.kind() == io::ErrorKind::Interrupted || !ADMISSION.is_enabled() {
                    return Err(AsrError::Io("Resident speech worker", error));
                }
                self.state.usable.store(false, Ordering::Release);
                if let Some(observer) = observer {
                    observer.progress(DecodeProgress::RESET);
                }
                let operation = if owns_frames {
                    "Decode a timed speech window"
                } else {
                    "Decode a resident speech window"
                };
                Err(AsrError::Io(operation, error))
            }
        }
    }
}

impl Drop for LeaseState {
    fn drop(&mut self) {
        if self.active.load(Ordering::Acquire) {
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
        }
        reap_idle();
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Paths {
    worker: PathBuf,
    dll: PathBuf,
    /// Resolved CrispASR backend passed to the worker argv, session open call and reuse identity.
    backend: String,
}

#[cfg(unix)]
impl Paths {
    fn identity(&self) -> io::Result<[FileIdentity; 2]> {
        Ok([file_identity(&File::open(&self.worker)?)?, file_identity(&File::open(&self.dll)?)?])
    }
}

fn bundle_paths(engine: &Path) -> Option<(PathBuf, PathBuf)> {
    let basename = match std::env::consts::OS {
        "windows" => "crispasr.dll",
        "linux" => "libcrispasr.so",
        "macos" => "libcrispasr.dylib",
        _ => return None,
    };
    let canonical_engine = engine.canonicalize().ok()?;
    let expected = engine.with_file_name(basename);
    let expected_worker = engine.with_file_name(format!("utterlane-speech-worker{}", std::env::consts::EXE_SUFFIX));
    let worker = expected_worker.canonicalize().ok()?;
    let dll = expected.canonicalize().ok()?;
    let parent = canonical_engine.parent()?;
    // POSIX shared-library version aliases may resolve within their own bundle. Never look outside it.
    let library_local = dll.parent() == Some(parent);
    (library_local
        && dll.is_file()
        && worker.is_file()
        && worker.parent() == Some(parent))
        .then_some((worker, dll))
}

fn paths(engine: &Path, backend: &str) -> Option<Paths> {
    let (worker, dll) = bundle_paths(engine)?;
    Some(Paths {
        worker,
        dll,
        backend: backend.to_owned(),
    })
}

#[derive(Clone, Copy)]
struct Pcm {
    samples: u32,
    rate: u32,
    channels: u16,
}

impl Pcm {
    fn supported(self) -> bool {
        (8_000..=384_000).contains(&self.rate)
            && self.channels != 0
            && (1..=MAX_SAMPLES).contains(&self.samples)
            && self.samples.is_multiple_of(u32::from(self.channels))
            && (u64::from(self.samples / u32::from(self.channels)) * 16_000)
                .div_ceil(u64::from(self.rate))
                <= u64::from(MAX_SAMPLES)
    }
}

fn request(input: &mut Input<'_>) -> io::Result<Option<Pcm>> {
    match input {
        Input::None => Ok(None),
        Input::Pcm { header, samples } => {
            let channels = u16::from_le_bytes(header[22..24].try_into().unwrap());
            let rate = u32::from_le_bytes(header[24..28].try_into().unwrap());
            Ok(u32::try_from(samples.len())
                .ok()
                .map(|samples| Pcm {
                    samples,
                    rate,
                    channels,
                })
                .filter(|pcm| pcm.supported()))
        }
        Input::Wav(file) => wav_pcm(file),
    }
}

fn wav_pcm(file: &mut File) -> io::Result<Option<Pcm>> {
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return Ok(None);
    }
    let file_length = file.metadata()?.len();
    let mut format = None;
    while file.stream_position()?.saturating_add(8) <= file_length {
        file.read_exact(&mut header[..8])?;
        let length = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let position = file.stream_position()?;
        let end = position + u64::from(length);
        if end > file_length {
            return Ok(None);
        }
        match &header[..4] {
            b"fmt " if length >= 16 => {
                let mut bytes = [0; 16];
                file.read_exact(&mut bytes)?;
                let code = u16::from_le_bytes(bytes[..2].try_into().unwrap());
                let channels = u16::from_le_bytes(bytes[2..4].try_into().unwrap());
                let rate = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
                let frame_bytes = u16::from_le_bytes(bytes[12..14].try_into().unwrap());
                let bits = u16::from_le_bytes(bytes[14..16].try_into().unwrap());
                if code != 1
                    || bits != 16
                    || channels == 0
                    || !matches!(rate, 8_000..=384_000)
                    || channels.checked_mul(2) != Some(frame_bytes)
                {
                    return Ok(None);
                }
                format = Some((rate, channels, u32::from(frame_bytes)));
            }
            b"data" => {
                return Ok(format.and_then(|(rate, channels, frame_bytes)| {
                    let pcm = Pcm {
                        samples: length / 2,
                        rate,
                        channels,
                    };
                    (length.is_multiple_of(frame_bytes) && pcm.supported()).then_some(pcm)
                }));
            }
            _ => (),
        }
        file.seek(SeekFrom::Start(end + u64::from(length % 2)))?;
    }
    Ok(None)
}

struct Session {
    child: ChildControl,
    _model: File,
    paths: Paths,
    #[cfg(unix)]
    model_identity: FileIdentity,
    #[cfg(unix)]
    bundle_identity: [FileIdentity; 2],
    model: PathBuf,
    threads: Option<u16>,
    stdin: ChildStdin,
    output: Receiver<io::Result<Event>>,
    protocol: u8,
    last_used: Instant,
}

#[derive(Debug)]
enum Event {
    Ready(u8),
    Progress(DecodeProgress),
    Caption(String),
    Words(Vec<u8>),
    Text(Vec<u8>),
}

#[cfg(unix)]
type FileIdentity = (u64, u64, u64, i64, i64, i64, i64);

#[cfg(unix)]
fn file_identity(file: &File) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    file.metadata().map(|m| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()))
}

impl Session {
    fn matches(&self, paths: &Paths, model: &Path, file: &File, threads: Option<u16>) -> bool {
        if self.model != model || self.threads != threads || &self.paths != paths {
            return false;
        }
        #[cfg(unix)]
        {
            // POSIX can replace a running image or mapped library without changing its pathname.
            file_identity(file).is_ok_and(|new| new == self.model_identity)
                && paths.identity().is_ok_and(|new| new == self.bundle_identity)
        }
        #[cfg(not(unix))]
        {
            let _ = file;
            true
        }
    }

    fn open(paths: &Paths, model: &Path, handle: &File, cancel: &Cancellation, threads: Option<u16>) -> io::Result<Self> {
        let _engine_gate = crate::engine::engine_use_gate()
            .map_err(|_| io::Error::other("The CrispASR engine is being updated."))?;
        #[cfg(unix)]
        let (identity, bundle_identity) = (file_identity(handle)?, paths.identity()?);
        let mut cmd = command(&paths.worker);
        cmd.args([
            paths.dll.as_os_str(),
            model.as_os_str(),
            std::ffi::OsStr::new(&paths.backend),
        ])
        .env(CAPTION_PROTOCOL_ENV, "1")
        .env(OWNERSHIP_PROTOCOL_ENV, "2")
        .env(WORD_ENDS_ENV, "1")
        .env(FULL_TIMING_ENV, "1")
        .env(PCM_TIMING_ENV, "1")
        .env(PCM_PROGRESS_ENV, "1")
        .stdin(Stdio::piped())
        .stderr(Stdio::null());
        if let Some(threads) = threads {
            cmd.arg(threads.to_string());
        }
        let mut child = cancel.spawn(&mut cmd).map_err(|error| match error {
            AsrError::Io(_, error) => error,
            error => io::Error::other(error),
        })?;
        let stdin = child.0.stdin.take().expect("piped session input");
        let stdout = child.0.stdout.take().expect("piped session output");
        let child = ChildControl::attach(child)?;
        let (send, output) = mpsc::sync_channel(8);
        thread::Builder::new()
            .name("utterlane-speech-pipe".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let parsed = read_event(&mut reader);
                    let done = parsed.is_err();
                    if send.send(parsed).is_err() || done {
                        break;
                    }
                }
            })?;
        let Event::Ready(protocol) = receive(&output, Duration::from_secs(45), cancel, Duration::ZERO)? else {
            return Err(io::Error::other("Unexpected speech worker handshake"));
        };
        #[cfg(unix)]
        if file_identity(&File::open(model)?)? != identity || paths.identity()? != bundle_identity {
            return Err(io::Error::other("The selected model or bundle changed during worker startup"));
        }
        Ok(Self {
            child,
            _model: handle.try_clone()?,
            paths: paths.clone(),
            #[cfg(unix)]
            model_identity: identity,
            #[cfg(unix)]
            bundle_identity,
            model: model.to_owned(),
            threads,
            stdin,
            output,
            protocol,
            last_used: Instant::now(),
        })
    }

    fn decode(
        &mut self,
        input: &mut Input<'_>,
        pcm: Pcm,
        language: Option<&str>,
        cancel: &Cancellation,
        observer: Option<DecodeObserver<'_>>,
        owned: Option<Range<u32>>,
    ) -> io::Result<(Vec<u8>, Option<String>)> {
        let live = matches!(input, Input::Pcm { .. });
        let captions = observer.and_then(DecodeObserver::captions).filter(|_| self.protocol >= 2);
        let full_timing = supports_optional_timing(self.protocol, !live)
            && matches!(observer, Some(DecodeObserver::FullTiming { .. }));
        let pcm_progress = live
            && self.protocol >= PCM_PROGRESS_PROTOCOL
            && matches!(observer, Some(DecodeObserver::Progress(_)));
        let mode = if owned.is_some() {
            OWNED_FRAMES
        } else {
            request_mode(!live, captions.is_some())
                | (u8::from(full_timing) * FULL_TIMING)
                | (u8::from(pcm_progress) * PCM_PROGRESS)
        };
        let live_limit = if owned.is_some() { 128 * 1024 } else { 8 * 1024 };
        let stdin = &mut self.stdin;
        let output = &self.output;
        thread::scope(|scope| {
            // Drain while sending, including on a stalled pipe. Close the owning child before any scoped join on failed I/O.
            let writer = scope.spawn(move || write_request(stdin, input, pcm, language, mode, owned));
            let result = (|| {
                let mut timing = None;
                let mut deadline = RecognitionDeadline::new(Instant::now(), Duration::from_secs(120));
                let mut cancelled = None;
                loop {
                    // A live Stop gives an already-running bounded request a short chance to return warm.
                    let event = receive_until(output, deadline.end(), cancel, Duration::from_secs(3), &mut cancelled)
                        .map_err(|error| {
                            if error.kind() != io::ErrorKind::TimedOut {
                                return error;
                            }
                            let detail = if deadline.stalled() {
                                "Speech recognition stalled: no new completed native work"
                            } else {
                                "Speech recognition did not return within its response budget; computational progress is unavailable"
                            };
                            io::Error::new(io::ErrorKind::TimedOut, detail)
                        })?;
                    match event {
                        Event::Text(bytes) => {
                            if live && bytes.len() > live_limit {
                                return Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    "Speech response exceeded the live PCM limit",
                                ));
                            }
                            return Ok((bytes, timing.flatten()));
                        }
                        Event::Progress(sample) => {
                            deadline.progress(Instant::now(), sample.completed);
                            if let Some(observer) = observer {
                                observer.progress(sample);
                            }
                        }
                        Event::Caption(text) => {
                            if let Some(observe) = captions
                                && cancel.check().is_ok()
                            {
                                observe(DecodeEvent::Caption(text));
                            }
                        }
                        Event::Words(words) if full_timing => {
                            // Keep consuming a valid response even when its optional metadata is damaged or duplicated.
                            timing = Some(if timing.is_none() { String::from_utf8(words).ok() } else { None });
                        }
                        Event::Words(_) => (),
                        Event::Ready(_) => {
                            return Err(io::Error::other("Unexpected speech worker handshake"));
                        }
                    }
                }
            })();
            // A valid child can only send a result after reading the full payload. Bound a broken child that replies too soon.
            let writer_deadline = Instant::now() + Duration::from_secs(1);
            while result.is_ok() && !writer.is_finished() && Instant::now() < writer_deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if result.is_err() || !writer.is_finished() {
                let _ = self.child.terminate_and_reap();
            }
            let written = writer
                .join()
                .map_err(|_| io::Error::other("Speech input writer stopped"))?;
            let bytes = result?;
            written?;
            Ok(bytes)
        })
    }
}

fn receive(
    output: &Receiver<io::Result<Event>>,
    timeout: Duration,
    cancel: &Cancellation,
    grace: Duration,
) -> io::Result<Event> {
    receive_until(output, Instant::now() + timeout, cancel, grace, &mut None)
}

fn receive_until(
    output: &Receiver<io::Result<Event>>,
    end: Instant,
    cancel: &Cancellation,
    grace: Duration,
    cancelled: &mut Option<Instant>,
) -> io::Result<Event> {
    loop {
        if cancel.check().is_err()
            && Instant::now() >= *cancelled.get_or_insert_with(|| Instant::now() + grace)
        {
            return Err(super::cancelled_error());
        }
        if !ADMISSION.is_enabled() {
            return Err(super::cancelled_error());
        }
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Speech worker did not respond"));
        }
        match output.recv_timeout(Duration::from_millis(50).min(remaining)) {
            Ok(event) => return event,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Speech worker exited",
                ));
            }
            Err(RecvTimeoutError::Timeout) => (),
        }
    }
}

fn request_mode(full_source: bool, captions: bool) -> u8 {
    (u8::from(full_source) * FULL_SOURCE) | (u8::from(captions) * CAPTIONS)
}

fn write_request(
    stdin: &mut ChildStdin,
    input: &mut Input<'_>,
    pcm: Pcm,
    language: Option<&str>,
    mode: u8,
    owned: Option<Range<u32>>,
) -> io::Result<()> {
    let language = language.unwrap_or("").as_bytes();
    stdin.write_all(&pcm.samples.to_le_bytes())?;
    stdin.write_all(&pcm.rate.to_le_bytes())?;
    stdin.write_all(&pcm.channels.to_le_bytes())?;
    stdin.write_all(&[language.len() as u8, mode])?;
    stdin.write_all(language)?;
    if let Some(owned) = owned {
        stdin.write_all(&owned.start.to_le_bytes())?;
        stdin.write_all(&owned.end.to_le_bytes())?;
    }
    match input {
        Input::Wav(file) => {
            let bytes = u64::from(pcm.samples) * 2;
            if io::copy(&mut file.take(bytes), stdin)? != bytes {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "WAV ended inside resident audio",
                ));
            }
        }
        Input::Pcm { samples, .. } => write_pcm(&mut *stdin, &[], samples)?,
        Input::None => unreachable!("resident requests always have PCM"),
    }
    stdin.flush()
}

fn read_event(reader: &mut impl BufRead) -> io::Result<Event> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected resident speech response",
        )
    };
    let mut header = Vec::new();
    if reader.take(96).read_until(b'\n', &mut header)? == 0 || !header.ends_with(b"\n") {
        return Err(invalid());
    }
    let text = std::str::from_utf8(&header)
        .map_err(|_| invalid())?
        .trim_end();
    if text == "ERROR" || text.starts_with("ERROR ") {
        let detail = text["ERROR".len()..].trim();
        let message = if detail.is_empty() {
            "resident speech worker reported an error".to_owned()
        } else {
            format!("resident speech worker reported an error: {detail}")
        };
        return Err(io::Error::other(message));
    }
    if let Some(version @ ("1" | "2" | "3" | "4" | "5" | "6" | "7")) = text.strip_prefix("READY ") {
        return Ok(Event::Ready(version.as_bytes()[0] - b'0'));
    }
    if let Some(length) = text.strip_prefix("WORDS ") {
        let length = length.parse::<usize>().map_err(|_| invalid())?;
        if !(1..=MAX_TIMING_BYTES).contains(&length) {
            return Err(invalid());
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes)?;
        return Ok(Event::Words(bytes));
    }
    if let Some(length) = text.strip_prefix("CAPTION ") {
        let length = length.parse::<usize>().map_err(|_| invalid())?;
        if !(1..=MAX_CAPTION_BYTES).contains(&length) {
            return Err(invalid());
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes)?;
        return String::from_utf8(bytes).map(Event::Caption).map_err(|_| invalid());
    }
    if let Some(length) = text.strip_prefix("TEXT ") {
        let length = length.parse::<usize>().map_err(|_| invalid())?;
        if length > 1024 * 1024 {
            return Err(invalid());
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes)?;
        return Ok(Event::Text(bytes));
    }
    if let Some(values) = text.strip_prefix("PROGRESS ") {
        let (completed, total) = values.split_once(' ').ok_or_else(invalid)?;
        let completed = completed.parse::<u64>().map_err(|_| invalid())?;
        let total = total.parse::<u64>().map_err(|_| invalid())?;
        if completed <= total && total > 0 {
            return Ok(Event::Progress(DecodeProgress { completed, total }));
        }
    }
    Err(invalid())
}

#[cfg(test)]
mod admission_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundled_executable;

    #[test]
    fn idle_expiry_follows_the_last_use_and_never_needs_a_synthetic_deadline() {
        let last = Instant::now();
        assert!(!expired(last, last + Duration::from_secs(1199), 20));
        assert!(expired(last, last + Duration::from_secs(1200), 20));
        assert!(expired(last, last, 0));
        assert!(!expired(last, last + Duration::from_secs(172_800), NEVER));
    }

    #[test]
    fn speech_protocol_is_framed_even_when_the_text_contains_newlines() {
        let mut bytes = "READY 2\nPROGRESS 2 4\nCAPTION 9\ncafé\nouiTEXT 8\na\nb testTEXT 0\n".as_bytes();
        assert!(matches!(read_event(&mut bytes).unwrap(), Event::Ready(2)));
        assert!(matches!(
            read_event(&mut bytes).unwrap(),
            Event::Progress(DecodeProgress {
                completed: 2,
                total: 4
            })
        ));
        assert!(
            matches!(read_event(&mut bytes).unwrap(), Event::Caption(text) if text == "café\noui")
        );
        assert!(
            matches!(read_event(&mut bytes).unwrap(), Event::Text(data) if data == b"a\nb test")
        );
        assert!(matches!(read_event(&mut bytes).unwrap(), Event::Text(data) if data.is_empty()));
        assert!(read_event(&mut bytes).is_err());
    }

    #[test]
    fn older_worker_handshake_cannot_request_caption_frames() {
        let event = read_event(&mut &b"READY 1\n"[..]).unwrap();
        let Event::Ready(version) = event else { panic!("missing handshake") };
        let captions = version >= 2;
        assert!(!captions);
        assert_eq!(request_mode(true, captions), 1);
        assert_eq!(request_mode(false, captions), 0);
    }

    #[test]
    fn caption_frames_reject_oversized_or_truncated_payloads() {
        for mut bytes in [&b"CAPTION 8193\n"[..], &b"CAPTION 6\nsmall"[..], &b"CAPTION 1\n\xff"[..]] {
            assert!(read_event(&mut bytes).is_err());
        }
    }

    #[test]
    fn replay_word_frames_are_bounded_and_do_not_consume_plain_text() {
        let mut bytes = b"READY 5\nWORDS 11\n0:160 3\nouiTEXT 3\noui".as_slice();
        assert!(matches!(read_event(&mut bytes).unwrap(), Event::Ready(5)));
        assert!(matches!(read_event(&mut bytes).unwrap(), Event::Words(words) if words == b"0:160 3\noui"));
        assert!(matches!(read_event(&mut bytes).unwrap(), Event::Text(text) if text == b"oui"));
        assert!(read_event(&mut b"WORDS 131073\n".as_slice()).is_err());
        assert!(read_event(&mut b"WORDS 4\noui".as_slice()).is_err());
    }

    #[test]
    fn new_worker_handshake_accepts_optional_pcm_timing_protocol() {
        assert!(matches!(read_event(&mut b"READY 6\n".as_slice()).unwrap(), Event::Ready(6)));
        assert!(matches!(read_event(&mut b"READY 7\n".as_slice()).unwrap(), Event::Ready(7)));
    }

    struct FixtureDirectory(PathBuf);

    impl FixtureDirectory {
        fn new(case: &str) -> Self {
            let root = std::env::temp_dir().join(format!("utterlane-resident-{case}-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for FixtureDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join("test.gguf"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    fn unavailable_worker(root: &Path) -> super::super::CrispAsr {
        let model = root.join("test.gguf");
        std::fs::write(&model, b"GGUF").unwrap();
        super::super::CrispAsr {
            cancellation: Cancellation::default(),
            executable: root.join("no-cli.exe"),
            model,
            backend: "parakeet".into(),
            language: None,
            background_paused: None,
            live: false,
            threads: None,
            processors: None,
            progress_supported: false,
            resident: Some(Lease {
                state: Arc::new(LeaseState {
                    paths: Paths {
                        worker: root.join("no-worker.exe"),
                        dll: PathBuf::new(),
                        backend: "parakeet".into(),
                    },
                    active: AtomicBool::new(false),
                    usable: AtomicBool::new(true),
                }),
                recording: None,
            }),
        }
    }

    fn compile_timed_worker(root: &Path, name: &str) -> PathBuf {
        use std::process::Command;

        let worker = root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        assert!(
            Command::new("rustc")
                .args(["--edition=2024", "-C", "debuginfo=0"])
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fixtures/timed_suffix_worker.rs"),
                )
                .arg("-o")
                .arg(&worker)
                .status()
                .unwrap()
                .success()
        );
        worker
    }

    fn timed_worker_bundle(root: &Path, behavior: &str) -> (PathBuf, PathBuf, PathBuf) {
        let worker = compile_timed_worker(root, "timed-suffix-worker");
        let dll = root.join("dummy-library");
        std::fs::write(&dll, b"fixture").unwrap();
        let model = root.join("timed.gguf");
        std::fs::write(&model, format!("GGUF{behavior}")).unwrap();
        (worker, dll, model)
    }

    fn timed_engine_from_bundle(
        worker: &Path,
        dll: &Path,
        model: &Path,
        backend: &str,
    ) -> super::super::CrispAsr {
        super::super::CrispAsr {
            cancellation: Cancellation::default(),
            executable: model.with_file_name("unused-cli"),
            model: model.to_owned(),
            backend: backend.into(),
            language: None,
            background_paused: None,
            live: false,
            threads: None,
            processors: None,
            progress_supported: false,
            resident: Some(Lease {
                state: Arc::new(LeaseState {
                    paths: Paths {
                        worker: worker.to_owned(),
                        dll: dll.to_owned(),
                        backend: backend.into(),
                    },
                    active: AtomicBool::new(false),
                    usable: AtomicBool::new(true),
                }),
                recording: None,
            }),
        }
    }

    fn timed_worker_engine(root: &Path, behavior: &str) -> (super::super::CrispAsr, PathBuf) {
        let (worker, dll, model) = timed_worker_bundle(root, behavior);
        let engine = timed_engine_from_bundle(&worker, &dll, &model, "parakeet");
        (engine, model)
    }

    #[test]
    fn cohere_v2_lease_is_admitted_only_through_the_shared_resident_allowlist() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let _worker = compile_timed_worker(&root, "utterlane-speech-worker");
        let dll_name = match std::env::consts::OS {
            "windows" => "crispasr.dll",
            "linux" => "libcrispasr.so",
            "macos" => "libcrispasr.dylib",
            other => panic!("unsupported test platform {other}"),
        };
        std::fs::write(root.join(dll_name), b"fixture").unwrap();
        let executable = root.join(format!("crispasr{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&executable, b"fixture").unwrap();
        let cohere = Lease::for_resolved_bundle(&executable, "cohere_v2")
            .expect("cohere_v2 must receive a resident lease for the synthetic bundle");
        assert_eq!(cohere.state.paths.backend, "cohere_v2");
        assert_eq!(
            Lease::for_resolved_bundle(&executable, "parakeet")
                .expect("parakeet remains admitted")
                .state
                .paths
                .backend,
            "parakeet"
        );
        for backend in [
            "",
            "cohere",
            "cohere-transcribe",
            "cohere-translate",
            "arbitrary",
            "qwen3",
        ] {
            assert!(
                Lease::for_resolved_bundle(&executable, backend).is_none(),
                "{backend:?} must not receive a resident lease"
            );
        }
    }

    #[test]
    fn cohere_v2_session_passes_backend_into_worker_and_reopens_when_backend_changes() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (worker, dll, model) = timed_worker_bundle(root.path(), "progress");
        let cohere = timed_engine_from_bundle(&worker, &dll, &model, "cohere_v2");
        let parakeet = timed_engine_from_bundle(&worker, &dll, &model, "parakeet");
        let backend_log = PathBuf::from(format!("{}.backend", model.display()));
        assert!(cohere.supports_timed_words().unwrap());
        assert_eq!(std::fs::read_to_string(&backend_log).unwrap(), "cohere_v2");
        let first = SESSION
            .lock()
            .unwrap()
            .as_ref()
            .expect("cohere session remains open")
            .child
            .id();
        assert!(parakeet.supports_timed_words().unwrap());
        assert_eq!(std::fs::read_to_string(&backend_log).unwrap(), "parakeet");
        let second = SESSION
            .lock()
            .unwrap()
            .as_ref()
            .expect("parakeet session replaces cohere")
            .child
            .id();
        assert_ne!(
            first, second,
            "resident session reuse identity must include the resolved backend"
        );
    }

    #[test]
    fn held_open_timed_suffix_forwards_progress_before_words_and_resets_on_failure() {
        let _resident = admission_tests::Resident::enabled();
        for (behavior, failure) in [("progress", false), ("fail", true)] {
            let root = tempfile::tempdir().unwrap();
            let (engine, model) = timed_worker_engine(root.path(), behavior);
            let marker = PathBuf::from(format!("{}.continue", model.display()));
            let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
            let returned = Arc::new(AtomicBool::new(false));
            let returned_in_observer = returned.clone();
            let marker_in_observer = marker.clone();
            let events = Arc::new(Mutex::new(Vec::new()));
            let observed = events.clone();
            let result = engine.transcribe_timed_pcm16_with_events(
                &samples,
                16_000,
                1,
                &|event| {
                    assert!(
                        !returned_in_observer.load(Ordering::Acquire),
                        "progress must arrive while the timed decode is held open"
                    );
                    if event
                        == DecodeEvent::Progress(DecodeProgress {
                            completed: 1,
                            total: 4,
                        })
                    {
                        std::fs::write(&marker_in_observer, b"continue").unwrap();
                    }
                    observed.lock().unwrap().push(event);
                },
            );
            returned.store(true, Ordering::Release);
            let events = events.lock().unwrap().clone();
            if failure {
                let error = result.expect_err("worker ERROR must surface as a timed-decode failure");
                let message = error.to_string();
                assert!(
                    message.contains("reported an error") || message.contains("timed speech window"),
                    "unexpected error: {message}"
                );
                assert_eq!(
                    events,
                    [
                        DecodeEvent::Progress(DecodeProgress {
                            completed: 1,
                            total: 4
                        }),
                        DecodeEvent::Progress(DecodeProgress::RESET),
                    ]
                );
                let second = engine.transcribe_timed_pcm16(&samples, 16_000, 1);
                assert!(
                    second.is_err(),
                    "a disabled resident timed route must report an error, not Ok(None): {second:?}"
                );
            } else {
                assert_eq!(
                    result.unwrap(),
                    Some(vec![crate::TimedWord {
                        start_frame: 0,
                        end_frame: Some(160),
                        text: "hello".into(),
                    }])
                );
                assert_eq!(
                    events,
                    [
                        DecodeEvent::Progress(DecodeProgress {
                            completed: 1,
                            total: 4
                        }),
                        DecodeEvent::Progress(DecodeProgress {
                            completed: 2,
                            total: 4
                        }),
                    ]
                );
                let received = std::fs::read(format!("{}.pcm", model.display())).unwrap();
                let expected: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
                assert_eq!(received, expected, "the owned timed decode must receive the exact suffix PCM");
            }
        }
    }

    #[test]
    fn held_open_import_pcm_progress_reaches_observer_before_text() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (engine, model) = timed_worker_engine(root.path(), "progress");
        let marker = PathBuf::from(format!("{}.continue", model.display()));
        let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
        let returned = Arc::new(AtomicBool::new(false));
        let returned_in_observer = returned.clone();
        let marker_in_observer = marker.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = events.clone();
        let result = engine.transcribe_import_pcm16(
            &samples,
            16_000,
            1,
            true,
            Some(&|sample: DecodeProgress| {
                assert!(
                    !returned_in_observer.load(Ordering::Acquire),
                    "import progress must arrive while the PCM decode is held open"
                );
                if sample == (DecodeProgress { completed: 1, total: 4 }) {
                    std::fs::write(&marker_in_observer, b"continue").unwrap();
                }
                observed.lock().unwrap().push(sample);
            }),
        );
        returned.store(true, Ordering::Release);
        let (text, words) = result.unwrap();
        assert_eq!(text, "hello");
        assert_eq!(
            words,
            Some(vec![crate::TimedWord {
                start_frame: 0,
                end_frame: Some(160),
                text: "hello".into(),
            }])
        );
        assert_eq!(
            events.lock().unwrap().as_slice(),
            [
                DecodeProgress { completed: 1, total: 4 },
                DecodeProgress { completed: 2, total: 4 },
            ]
        );
    }

    #[test]
    fn resident_non_timing_import_pcm_emits_held_progress_before_text() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (engine, model) = timed_worker_engine(root.path(), "progress");
        let marker = PathBuf::from(format!("{}.continue", model.display()));
        let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
        let returned = Arc::new(AtomicBool::new(false));
        let returned_in_observer = returned.clone();
        let marker_in_observer = marker.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = events.clone();
        let result = engine.transcribe_import_pcm16(
            &samples,
            16_000,
            1,
            false,
            Some(&|sample: DecodeProgress| {
                assert!(
                    !returned_in_observer.load(Ordering::Acquire),
                    "non-timing import progress must arrive while the PCM decode is held open"
                );
                if sample == (DecodeProgress { completed: 1, total: 4 }) {
                    std::fs::write(&marker_in_observer, b"continue").unwrap();
                }
                observed.lock().unwrap().push(sample);
            }),
        );
        returned.store(true, Ordering::Release);
        let (text, timing) = result.unwrap();
        assert_eq!(text, "hello");
        assert_eq!(timing, None);
        assert_eq!(
            events.lock().unwrap().as_slice(),
            [
                DecodeProgress { completed: 1, total: 4 },
                DecodeProgress { completed: 2, total: 4 },
            ]
        );
    }

    #[test]
    fn resident_non_timing_pcm_with_progress_forwards_native_slices_before_text() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (engine, model) = timed_worker_engine(root.path(), "progress");
        let marker = PathBuf::from(format!("{}.continue", model.display()));
        let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
        let returned = Arc::new(AtomicBool::new(false));
        let returned_in_observer = returned.clone();
        let marker_in_observer = marker.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = events.clone();
        let text = engine
            .transcribe_pcm16_with_progress(&samples, 16_000, 1, &|sample: DecodeProgress| {
                assert!(
                    !returned_in_observer.load(Ordering::Acquire),
                    "media PCM progress must arrive while the resident decode is held open"
                );
                if sample == (DecodeProgress { completed: 1, total: 4 }) {
                    std::fs::write(&marker_in_observer, b"continue").unwrap();
                }
                observed.lock().unwrap().push(sample);
            })
            .unwrap();
        returned.store(true, Ordering::Release);
        assert_eq!(text, "hello");
        assert_eq!(
            events.lock().unwrap().as_slice(),
            [
                DecodeProgress { completed: 1, total: 4 },
                DecodeProgress { completed: 2, total: 4 },
            ]
        );
        let received = std::fs::read(format!("{}.pcm", model.display())).unwrap();
        let expected: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        assert_eq!(received, expected, "the progress-only request must preserve exact PCM");
    }

    #[test]
    fn legacy_resident_worker_omits_progress_only_bit_and_preserves_plain_non_timing_pcm() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (engine, model) = timed_worker_engine(root.path(), "legacy");
        let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = events.clone();
        let result = engine.transcribe_import_pcm16(
            &samples,
            16_000,
            1,
            false,
            Some(&|sample: DecodeProgress| observed.lock().unwrap().push(sample)),
        );
        let (text, timing) = result.unwrap();
        assert_eq!(text, "legacy plain");
        assert_eq!(timing, None);
        assert!(events.lock().unwrap().is_empty(), "a READY 6 worker must not receive the progress-only bit");
        let received = std::fs::read(format!("{}.pcm", model.display())).unwrap();
        let expected: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        assert_eq!(received, expected);
    }

    #[test]
    fn held_open_pcm_timing_progress_reaches_events_before_words_and_resets_on_failure() {
        let _resident = admission_tests::Resident::enabled();
        for (behavior, failure) in [("progress", false), ("fail", true)] {
            let root = tempfile::tempdir().unwrap();
            let (engine, model) = timed_worker_engine(root.path(), behavior);
            let marker = PathBuf::from(format!("{}.continue", model.display()));
            let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
            let returned = Arc::new(AtomicBool::new(false));
            let returned_in_observer = returned.clone();
            let marker_in_observer = marker.clone();
            let events = Arc::new(Mutex::new(Vec::new()));
            let observed = events.clone();
            let result = engine.transcribe_resident_pcm16_with_timing_events(
                &samples,
                16_000,
                1,
                &|event| {
                    assert!(
                        !returned_in_observer.load(Ordering::Acquire),
                        "progress must arrive while the PCM timing decode is held open"
                    );
                    if event
                        == DecodeEvent::Progress(DecodeProgress {
                            completed: 1,
                            total: 4,
                        })
                    {
                        std::fs::write(&marker_in_observer, b"continue").unwrap();
                    }
                    observed.lock().unwrap().push(event);
                },
            );
            returned.store(true, Ordering::Release);
            let events = events.lock().unwrap().clone();
            if failure {
                let error = result.expect_err("worker ERROR must surface as a resident timing failure");
                let message = error.to_string();
                assert!(
                    message.contains("reported an error") || message.contains("resident speech window"),
                    "unexpected error: {message}"
                );
                assert_eq!(
                    events,
                    [
                        DecodeEvent::Progress(DecodeProgress {
                            completed: 1,
                            total: 4
                        }),
                        DecodeEvent::Progress(DecodeProgress::RESET),
                    ]
                );
            } else {
                let (text, words) = result.unwrap();
                assert_eq!(text, "hello");
                assert_eq!(
                    words,
                    Some(vec![crate::TimedWord {
                        start_frame: 0,
                        end_frame: Some(160),
                        text: "hello".into(),
                    }])
                );
                assert_eq!(
                    events,
                    [
                        DecodeEvent::Progress(DecodeProgress {
                            completed: 1,
                            total: 4
                        }),
                        DecodeEvent::Progress(DecodeProgress {
                            completed: 2,
                            total: 4
                        }),
                    ]
                );
                let received = std::fs::read(format!("{}.pcm", model.display())).unwrap();
                let expected: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
                assert_eq!(received, expected, "the PCM timing decode must receive the exact window PCM");
            }
        }
    }

    #[test]
    fn held_open_pcm_events_forward_progress_before_text() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (engine, model) = timed_worker_engine(root.path(), "progress");
        let marker = PathBuf::from(format!("{}.continue", model.display()));
        let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
        let returned = Arc::new(AtomicBool::new(false));
        let returned_in_observer = returned.clone();
        let marker_in_observer = marker.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = events.clone();
        let text = engine
            .transcribe_resident_pcm16_with_events(&samples, 16_000, 1, &|event| {
                assert!(
                    !returned_in_observer.load(Ordering::Acquire),
                    "progress must arrive while the PCM decode is held open"
                );
                if event
                    == DecodeEvent::Progress(DecodeProgress {
                        completed: 1,
                        total: 4,
                    })
                {
                    std::fs::write(&marker_in_observer, b"continue").unwrap();
                }
                observed.lock().unwrap().push(event);
            })
            .unwrap();
        returned.store(true, Ordering::Release);
        assert_eq!(text, "hello");
        assert_eq!(
            events.lock().unwrap().as_slice(),
            [
                DecodeEvent::Progress(DecodeProgress {
                    completed: 1,
                    total: 4
                }),
                DecodeEvent::Progress(DecodeProgress {
                    completed: 2,
                    total: 4
                }),
            ]
        );
    }

    #[test]
    fn finalized_pcm_windows_wait_for_the_decoder_even_when_drafts_yield() {
        let _resident = admission_tests::Resident::enabled();
        for timing in [false, true] {
            let root = FixtureDirectory::new("queued");
            let engine = unavailable_worker(&root.0);
            let permit = ADMISSION.acquire(None, &Cancellation::default()).unwrap();
            assert!(matches!(engine.draft_pcm16(&[100; 160], 16_000, 1), Err(AsrError::NoTranscript)));
            let (send, received) = mpsc::channel();
            thread::scope(|scope| {
                scope.spawn(move || {
                    let result = if timing {
                        engine.transcribe_resident_pcm16_with_timing(&[100; 160], 16_000, 1).map(|(text, _)| text)
                    } else {
                        engine.transcribe_resident_pcm16(&[100; 160], 16_000, 1)
                    };
                    send.send(result).unwrap();
                });
                let early = received.recv_timeout(Duration::from_millis(250));
                drop(permit);
                assert!(matches!(early, Err(RecvTimeoutError::Timeout)), "a durable window gave up under contention: {early:?}");
                assert!(matches!(received.recv_timeout(Duration::from_secs(3)), Ok(Err(AsrError::NoTranscript))));
            });
        }
    }

    #[test]
    fn failed_warm_up_readiness_disables_resident_and_falls_back_without_hanging() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (engine, _model) = timed_worker_engine(root.path(), "warmupfail");
        assert!(!engine.supports_timed_words().unwrap());
        let error = engine.transcribe_pcm16(&[1; 160], 16_000, 1).unwrap_err();
        assert!(matches!(error, AsrError::Io(_, _)), "expected CLI route failure after resident readiness failure, got {error:?}");
    }

    #[test]
    fn failed_resident_handshake_cannot_bypass_the_live_cli_slot() {
        let _resident = admission_tests::Resident::enabled();
        let root = FixtureDirectory::new("cli");
        let engine = unavailable_worker(&root.0).for_recording(Some(crate::RecordingPriority::default()));
        let _occupied_cli = super::super::LIVE_CLI.lock().unwrap();
        assert!(matches!(
            engine.transcribe_pcm16(&[100; 160], 16_000, 1),
            Err(AsrError::Io(_, error)) if error.kind() == io::ErrorKind::WouldBlock
        ));
    }

    #[test]
    fn worker_error_response_is_parsed_as_an_error_not_an_event() {
        let mut bytes = b"READY 7\nERROR\n".as_slice();
        assert!(matches!(read_event(&mut bytes).unwrap(), Event::Ready(7)));
        let error = read_event(&mut bytes).expect_err("ERROR must not be ignored");
        assert!(
            error.to_string().contains("reported an error"),
            "unexpected ERROR message: {error}"
        );
        let detail = read_event(&mut b"ERROR native decode failed\n".as_slice()).unwrap_err();
        assert!(detail.to_string().contains("native decode failed"));
    }

    #[test]
    fn malformed_timed_words_are_surfaced_as_an_error_not_none() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (engine, model) = timed_worker_engine(root.path(), "badtiming");
        let marker = PathBuf::from(format!("{}.continue", model.display()));
        let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
        let result = engine.transcribe_timed_pcm16_with_events(&samples, 16_000, 1, &|event| {
            if event
                == DecodeEvent::Progress(DecodeProgress {
                    completed: 1,
                    total: 4,
                })
            {
                std::fs::write(&marker, b"continue").unwrap();
            }
        });
        let error = result.expect_err("malformed timing must fail the timed window");
        assert!(
            error.to_string().contains("timed word"),
            "unexpected malformed timing error: {error}"
        );
    }

    #[test]
    fn background_gate_pauses_timed_negotiation_and_decode_until_live_finishes() {
        let _resident = admission_tests::Resident::enabled();
        let negotiation_root = tempfile::tempdir().unwrap();
        let (engine, _) = timed_worker_engine(negotiation_root.path(), "progress");
        use std::sync::atomic::AtomicBool;
        let paused = Arc::new(AtomicBool::new(true));
        let engine = engine.for_background(paused.clone(), true);
        let gate = paused.clone();
        let negotiation = thread::spawn(move || engine.supports_timed_words());
        thread::sleep(Duration::from_millis(80));
        assert!(!negotiation.is_finished(), "background negotiation must wait while live capture is active");
        gate.store(false, Ordering::Release);
        assert!(negotiation.join().unwrap().unwrap());

        let root = tempfile::tempdir().unwrap();
        let (engine, model) = timed_worker_engine(root.path(), "progress");
        let marker = PathBuf::from(format!("{}.continue", model.display()));
        let paused = Arc::new(AtomicBool::new(true));
        let engine = engine.for_background(paused.clone(), true);
        let gate = paused.clone();
        let marker_for_worker = marker.clone();
        let samples: Vec<i16> = (0..320).map(|frame| (frame * 17) as i16).collect();
        let worker = thread::spawn(move || {
            engine.transcribe_timed_pcm16_with_events(&samples, 16_000, 1, &|event| {
                if event
                    == DecodeEvent::Progress(DecodeProgress {
                        completed: 1,
                        total: 4,
                    })
                {
                    std::fs::write(&marker_for_worker, b"continue").unwrap();
                }
            })
        });
        thread::sleep(Duration::from_millis(120));
        assert!(!marker.exists(), "background timed decode started while paused");
        assert!(!worker.is_finished());
        gate.store(false, Ordering::Release);
        let words = worker.join().unwrap().unwrap().unwrap();
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].text, "hello");
        assert!(marker.exists());
    }

    #[test]
    fn older_protocol_timed_call_is_an_explicit_error_not_ok_none() {
        let _resident = admission_tests::Resident::enabled();
        let root = tempfile::tempdir().unwrap();
        let (engine, _model) = timed_worker_engine(root.path(), "oldprotocol");
        assert!(!engine.supports_timed_words().unwrap());
        let error = engine
            .transcribe_timed_pcm16(&[1; 160], 16_000, 1)
            .expect_err("older resident protocol must not silently return None for a timed window");
        assert!(error.to_string().contains("does not support timed words"), "{error}");
    }

    #[test]
    fn malformed_optional_words_do_not_invalidate_the_following_plain_text() {
        let mut bytes = b"WORDS 1\n\xffTEXT 3\noui".as_slice();
        assert!(matches!(read_event(&mut bytes).unwrap(), Event::Words(_)));
        assert!(matches!(read_event(&mut bytes).unwrap(), Event::Text(text) if text == b"oui"));
    }

    #[test]
    fn cancellation_deadline_survives_another_native_event() {
        let _resident = admission_tests::Resident::enabled();
        let cancel = Cancellation::default();
        cancel.cancel();
        let (send, receive) = mpsc::channel();
        send.send(Ok(Event::Progress(DecodeProgress { completed: 1, total: 3 }))).unwrap();
        send.send(Ok(Event::Progress(DecodeProgress { completed: 2, total: 3 }))).unwrap();
        let mut deadline = None;
        let end = Instant::now() + Duration::from_secs(10);
        assert!(receive_until(&receive, end, &cancel, Duration::from_secs(3), &mut deadline).is_ok());
        assert!(deadline.is_some());
        deadline = Some(Instant::now());
        assert!(matches!(receive_until(&receive, end, &cancel, Duration::from_secs(3), &mut deadline),
            Err(error) if error.kind() == io::ErrorKind::Interrupted));
    }

    #[test]
    #[ignore = "requires the deliberately stalled worker fixture executable"]
    fn quit_unblocks_a_full_pcm_pipe_before_waiting_for_the_session() {
        let _resident = admission_tests::Resident::enabled();
        let worker: PathBuf = std::env::var_os("UTTERLANE_TEST_STALLED_WORKER")
            .unwrap()
            .into();
        let model = worker.clone();
        let (ready, started) = mpsc::sync_channel(0);
        let (closed, finished) = mpsc::sync_channel(0);
        let work = thread::spawn(move || {
            let paths = Paths {
                dll: worker.clone(), // The stalled fixture ignores the library argument.
                worker,
                backend: "parakeet".into(),
            };
            let cancel = Cancellation::default();
            let lease = Lease {
                state: Arc::new(LeaseState {
                    paths,
                    active: AtomicBool::new(false),
                    usable: AtomicBool::new(true),
                }),
                recording: None,
            };
            let handle = File::open(&model).unwrap();
            let mut admitted = lease
                .open_session(&model, &handle, &cancel, false, None)
                .unwrap()
                .unwrap();
            let session = admitted.slot.as_mut().unwrap();
            let pcm = Pcm {
                samples: 1_000_000,
                rate: 16_000,
                channels: 1,
            };
            let samples = vec![1; pcm.samples as usize];
            let mut input = Input::Pcm {
                header: super::super::pcm_header(samples.len(), pcm.rate, pcm.channels).unwrap(),
                samples: &samples,
            };
            let session_pid = session.child.id();
            let observe = |sample| {
                assert_eq!(sample, DecodeProgress { completed: 1, total: 2 });
                ready.send(session_pid).unwrap();
            };
            assert!(
                session
                    .decode(&mut input, pcm, None, &cancel, Some(DecodeObserver::Progress(&observe)), None)
                    .is_err()
            );
            assert!(session.child.0.lock().unwrap().0.try_wait().unwrap().is_some());
            admitted.slot.take();
        });
        assert!(started.recv_timeout(Duration::from_secs(4)).is_ok());
        assert!(SESSION.try_lock().is_err(), "the request owns the session");
        let waiting = ADMISSION.register(None, &Cancellation::default()).unwrap();
        let queued = thread::spawn(move || waiting.wait().err().unwrap().kind());
        let quit = thread::spawn(move || {
            shutdown();
            closed.send(()).unwrap();
        });
        finished
            .recv_timeout(Duration::from_secs(3))
            .expect("Quit must kill the owned stalled child without the request lock");
        quit.join().unwrap();
        work.join().unwrap();
        assert_eq!(queued.join().unwrap(), io::ErrorKind::Interrupted);
        assert!(CONTROL.lock().unwrap().is_none());
    }

    #[test]
    #[ignore = "requires a matching resident worker, local catalog weights and approved JFK WAV"]
    fn active_take_gets_the_next_native_decode_ahead_of_an_older_import() {
        let _resident = admission_tests::Resident::enabled();
        let wav = PathBuf::from(std::env::var_os("UTTERLANE_TEST_JFK_WAV").unwrap());
        let engine = crate::CrispAsr::new(
            bundled_executable().unwrap(),
            std::env::var_os("UTTERLANE_TEST_GGUF").unwrap(),
        ).unwrap();
        let model = crate::open_gguf(&engine.model).unwrap();
        let cancel = Cancellation::default();
        let wait_until_queued = |count| {
            let deadline = Instant::now() + Duration::from_secs(4);
            while ADMISSION.pending() < count {
                assert!(Instant::now() < deadline, "native request never entered the admission queue");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let (done, order) = mpsc::channel();
        thread::scope(|scope| {
            let mut in_flight = engine.resident.as_ref().unwrap()
                .open_session(&engine.model, &model, &cancel, false, None).unwrap().unwrap();
            let active = engine.clone().for_recording(Some(RecordingPriority::default()));
            let run = |client: &crate::CrispAsr, name| {
                let (text, timing) = client.transcribe_wav_with_timing(&wav, None).unwrap();
                assert!(text.to_lowercase().contains("your country"));
                assert!(timing.is_some(), "the request must use the native resident path");
                done.send((name, Instant::now())).unwrap();
            };
            let background = &engine;
            scope.spawn(move || run(background, "import"));
            wait_until_queued(1);
            scope.spawn(move || run(&active, "active take"));
            wait_until_queued(2);
            let mut input = Input::Wav(crate::open_wav(&wav).unwrap());
            let pcm = request(&mut input).unwrap().unwrap();
            let start = Instant::now();
            let (text, _) = in_flight.slot.as_mut().unwrap().decode(&mut input, pcm, None, &cancel, None, None).unwrap();
            assert!(String::from_utf8_lossy(&text).to_lowercase().contains("your country"));
            assert!(order.try_recv().is_err(), "capture must not preempt the in-flight native pass");
            let released = Instant::now();
            drop(in_flight);
            let (first, active_done) = order.recv_timeout(Duration::from_secs(30)).unwrap();
            let (second, import_done) = order.recv_timeout(Duration::from_secs(30)).unwrap();
            assert_eq!((first, second), ("active take", "import"));
            eprintln!("In-flight native decode {:.2?}; active result {:.2?} and queued import {:.2?} after admission reopened.",
                released - start, active_done - released, import_done - released);
        });
    }

    #[test]
    #[ignore = "requires the packaged Windows worker, its pinned CrispASR DLL, and the vetted Ultra/JFK fixtures"]
    fn bundled_model_is_reused_then_actually_released_and_reloaded() {
        let _resident = admission_tests::Resident::enabled();
        let model = std::env::var_os("UTTERLANE_TEST_GGUF").unwrap();
        let wav = std::env::var_os("UTTERLANE_TEST_JFK_WAV").unwrap();
        let pid = || {
            SESSION
                .lock()
                .unwrap()
                .as_ref()
                .map(|session| session.child.id())
        };
        let wav = Path::new(&wav);
        let run = || {
            let engine =
                super::super::CrispAsr::new(bundled_executable().unwrap(), &model).unwrap();
            assert!(engine.has_resident_session());
            let text = engine.transcribe_wav(wav).unwrap();
            assert!(text.to_lowercase().contains("your country"));
            text
        };
        set_idle_minutes(Some(20));
        let plain = run();
        let first = pid().expect("native child remains loaded past its request");
        let engine =
            super::super::CrispAsr::new(bundled_executable().unwrap(), &model).unwrap();
        let captions = Mutex::new(Vec::new());
        let observe = |event| {
            if let DecodeEvent::Caption(text) = event {
                captions.lock().unwrap().push(text);
            }
        };
        let text = engine.transcribe_wav_with_events(wav, &observe).unwrap();
        assert!(text == plain, "requesting captions changed the WAV result");
        assert!(captions.lock().unwrap().join(" ") == plain, "WAV callbacks did not match the recognized segments");

        captions.lock().unwrap().clear();
        let mut wav_file = File::open(wav).unwrap();
        let pcm = wav_pcm(&mut wav_file).unwrap().unwrap();
        let mut bytes = vec![0; pcm.samples as usize * 2];
        wav_file.read_exact(&mut bytes).unwrap();
        let samples: Vec<_> = bytes.chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let text = engine.transcribe_pcm16_with_events(&samples, pcm.rate, pcm.channels, &observe).unwrap();
        assert!(text == plain, "requesting captions changed the PCM result");
        assert!(captions.lock().unwrap().join(" ") == plain, "PCM callbacks did not match the recognized segments");
        drop(engine);
        assert_eq!(
            pid(),
            Some(first),
            "the second request reused the first process"
        );
        maintain(true);
        set_idle_minutes(Some(0));
        assert_eq!(
            pid(),
            Some(first),
            "pending final recognition must keep the model"
        );
        maintain(false);
        assert_eq!(pid(), None, "expired process has exited and been reaped");
        set_idle_minutes(Some(20));
        run();
        assert!(
            pid().is_some_and(|next| next != first),
            "next request reopened the model"
        );
        if let Some(long) = std::env::var_os("UTTERLANE_TEST_LONG_WAV") {
            let samples = Mutex::new(Vec::new());
            let engine =
                super::super::CrispAsr::new(bundled_executable().unwrap(), &model).unwrap();
            let text = engine
                .transcribe_wav_with_progress(long, &|sample| samples.lock().unwrap().push(sample))
                .unwrap();
            assert!(
                text.to_lowercase().matches("your country").count() >= 8,
                "long fixture lost speech"
            );
            let samples = samples.into_inner().unwrap();
            eprintln!("Actual worker progress: {samples:?}");
            assert!(
                samples
                    .iter()
                    .any(|sample| sample.completed > 0 && sample.completed < sample.total)
            );
            assert!(
                samples
                    .last()
                    .is_some_and(|sample| sample.completed == sample.total)
            );
        }
        shutdown();
        assert_eq!(pid(), None, "shutdown leaves no speech worker");
    }
}
