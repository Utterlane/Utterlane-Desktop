//! Blocking, offline adapter for the native CrispASR CLI. Run on a worker, independently of audio capture. The caller owns the source audio and any committed transcript.
//!
//! Supply a trusted executable and a local speech GGUF. Selection probes the CLI's non-downloading resolver; inference loads the selected model in a separate process per call. For long recordings, feed bounded, speech-aligned segments from the decoder or recovery store: the CLI buffers each WAV input.

use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    thread,
    time::{Duration, Instant},
};

mod catalog;
pub mod custom;
pub mod engine;
mod gguf;
pub mod media;
pub mod resident;
mod speaker;
pub mod speaker_stream;
mod speech_protocol;
mod cpu;
pub use catalog::{
    MODEL_CATALOG, ModelArtifact, ModelKind, SpeakerPin, speaker_pin_for, verify_file_bytes,
};
pub use cpu::{
    BundledEngine, CpuFeatures, CpuIsaRefusal, CpuTier, bundled_engine, bundled_engine_choice,
    cpu_isa_refusal, engine_in_root, fallback_engines, fallback_in_root,
};
pub use engine::{
    ActiveEngineStatus, EngineSource, ResolvedEngine, active_engine, active_engine_status,
    active_executable, configure_managed_root, configured_managed_root, fallback_engines_for,
    is_packaged_or_managed_executable, read_identity_for_platform, resolve_bundled_engine,
    resolve_engine, validate_identity_for_platform, verify_inventory_for_platform,
};
pub use engine::{
    EngineSwitchGuard, ManagedEngines, ResolvedManagedEngine, begin_engine_switch,
    probe_engine_executable,
};
pub use gguf::architecture as gguf_architecture;
pub use speaker::SpeakerSegment;

/// Architecture names accepted by the bundled speech and speaker runtimes. A user-added GGUF is never enabled before this check.
pub fn supported_architecture(kind: ModelKind, architecture: &str) -> bool {
    let architecture = architecture.trim().to_ascii_lowercase();
    match kind {
        ModelKind::Speech => matches!(
            architecture.as_str(),
            "parakeet"
                | "qwen3"
                | "qwen3-asr"
                | "qwen3_asr"
                | "qwen3-1.7b"
                | "r2t2"
                | "confucius4-r2t2"
                | "cohere-transcribe-v2"
        ),
        ModelKind::Speaker => matches!(architecture.as_str(), "sortformer" | "nemotron"),
    }
}

/// A one-way cancellation scope. Clones share it; independently created scopes never affect each other.
#[derive(Clone, Debug, Default)]
pub struct Cancellation(Arc<CancellationState>);

#[derive(Debug, Default)]
struct CancellationState {
    cancelled: AtomicBool,
    spawn_gate: Mutex<()>,
}

impl Cancellation {
    /// Request cancellation without waiting for a concurrently spawning child.
    /// For optional workers that check this flag on their own bounded polling loop.
    pub fn request(&self) {
        self.0.cancelled.store(true, Ordering::Release);
    }

    /// Non-blocking cancellation check for queue waits.
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        {
            let _gate = self.0.spawn_gate.lock().unwrap_or_else(|e| e.into_inner());
            self.request();
        }
        resident::wake_cancelled_requests();
    }

    pub fn check(&self) -> io::Result<()> {
        // The resident queue checks under its own lock; checking must never wait for process creation.
        if self.0.cancelled.load(Ordering::Acquire) {
            Err(cancelled_error())
        } else {
            Ok(())
        }
    }

    fn spawn(&self, command: &mut Command) -> Result<OwnedChild, AsrError> {
        // Serialize cancellation with spawning, not with I/O: after cancel returns no further child can start in this scope.
        let _gate = self.0.spawn_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.check().map_err(|error| AsrError::Io("CrispASR", error))?;
        command
            .spawn()
            .map(OwnedChild)
            .map_err(|e| AsrError::Io("Start CrispASR", e))
    }
}

/// One recording's resident-decoder priority. Clones share a one-way input-close transition.
#[derive(Clone, Debug)]
pub struct RecordingPriority {
    input_open: Arc<AtomicBool>,
}

impl Default for RecordingPriority {
    fn default() -> Self {
        Self {
            input_open: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl RecordingPriority {
    /// Call when the recorder has finished its tail and closed input, before waiting for recognition to drain.
    pub fn input_closed(&self) {
        resident::close_recording_input(self);
    }

    fn is_open(&self) -> bool {
        self.input_open.load(Ordering::Acquire)
    }
}

fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Local recognition cancelled.")
}

struct OwnedChild(Child);

impl OwnedChild {
    fn terminate_and_reap(&mut self) -> io::Result<()> {
        if self.0.try_wait()?.is_none() {
            // On Windows the process can exit between try_wait and kill; its exit status is conclusive in that case.
            if let Err(error) = self.0.kill()
                && self.0.try_wait()?.is_none()
            {
                return Err(error);
            }
            self.0.wait()?;
        }
        Ok(())
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        // The Child retains its OS identity until reaped; no executable names, process groups or PID lookups.
        let _ = self.terminate_and_reap();
    }
}

#[derive(Debug)]
pub enum AsrError {
    InvalidSelection(&'static str),
    InvalidAudio(&'static str),
    Io(&'static str, io::Error),
    Engine {
        stage: &'static str,
        status: ExitStatus,
        diagnostic: String,
    },
    InvalidOutput(&'static str),
    Busy(&'static str),
    NoTranscript,
}

impl std::fmt::Display for AsrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSelection(message)
            | Self::InvalidAudio(message)
            | Self::InvalidOutput(message)
            | Self::Busy(message) => f.write_str(message),
            Self::Io(operation, error) => write!(f, "{operation}: {error}"),
            Self::Engine {
                stage,
                status,
                diagnostic,
            } => write!(f, "CrispASR {stage} failed ({status}): {diagnostic}"),
            Self::NoTranscript => f.write_str("CrispASR returned no recognized text."),
        }
    }
}

impl std::error::Error for AsrError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        if let Self::Io(_, error) = self {
            Some(error)
        } else {
            None
        }
    }
}

/// A checked engine/model selection. A successful probe is not evidence that the model weights will load or that speech will be recognized.
#[derive(Clone, Debug)]
pub struct CrispAsr {
    cancellation: Cancellation,
    executable: PathBuf,
    model: PathBuf,
    backend: String,
    language: Option<String>,
    background_paused: Option<Arc<std::sync::atomic::AtomicBool>>,
    threads: Option<u16>,
    processors: Option<u16>,
    live: bool,
    progress_supported: bool,
    resident: Option<resident::Lease>,
}

/// Serialize every test in this process that enables or shuts down the global
/// resident session. Shutdown runs while the same lock is held, so a test
/// cannot tear down another test's worker.
#[cfg(any(test, feature = "test-fixtures"))]
#[doc(hidden)]
pub struct ResidentTestGuard {
    _serial: std::sync::MutexGuard<'static, ()>,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl ResidentTestGuard {
    pub fn enabled() -> Self {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = Self {
            _serial: SERIAL
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        };
        resident::enable();
        guard
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
impl Drop for ResidentTestGuard {
    fn drop(&mut self) {
        resident::shutdown();
    }
}

static LIVE_CLI: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Copy, PartialEq, Eq)]
enum DecodeRoute {
    AllowCli,
    Resident,
    Draft,
    ImportResident,
}

/// Completed work reported by the decoder itself. Indivisible passes may report no intermediate slices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeProgress {
    pub completed: u64,
    pub total: u64,
}

impl DecodeProgress {
    /// An optional resident attempt failed. The CLI still has the original input and starts a new measurement.
    pub const RESET: Self = Self { completed: 0, total: 0 };
}

type ProgressObserver<'a> = &'a (dyn Fn(DecodeProgress) + Sync);

/// Optional information emitted by the current decode attempt. The returned transcript is authoritative.
#[derive(Clone, Eq, PartialEq)]
pub enum DecodeEvent {
    Progress(DecodeProgress),
    /// One recognized segment, when the engine emits it. Engines may emit none or emit them just before returning.
    Caption(String),
}

impl std::fmt::Debug for DecodeEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Progress(sample) => f.debug_tuple("Progress").field(sample).finish(),
            Self::Caption(_) => f.write_str("Caption(<redacted>)"),
        }
    }
}

type EventObserver<'a> = &'a (dyn Fn(DecodeEvent) + Sync);

#[derive(Clone, Copy)]
enum DecodeObserver<'a> {
    Progress(ProgressObserver<'a>),
    Events(EventObserver<'a>),
    FullTiming {
        events: Option<EventObserver<'a>>,
        captions: bool,
        words: &'a std::sync::Mutex<Option<Vec<TimedWord>>>,
    },
}

impl<'a> DecodeObserver<'a> {
    fn progress(self, sample: DecodeProgress) {
        match self {
            Self::Progress(observe) => observe(sample),
            Self::Events(observe) => observe(DecodeEvent::Progress(sample)),
            Self::FullTiming { events, .. } => {
                if let Some(observe) = events {
                    observe(DecodeEvent::Progress(sample));
                }
            }
        }
    }

    fn captions(self) -> Option<EventObserver<'a>> {
        match self {
            Self::Progress(_) => None,
            Self::Events(events) => Some(events),
            Self::FullTiming {
                events, captions, ..
            } => events.filter(|_| captions),
        }
    }
}

/// A distribution may ship its own CrispASR in a private directory next to the host. Do not search PATH or an audio application's installation.
///
/// The release ships one complete engine per CPU tier (see [`CpuTier`]). This
/// returns the most capable one the host can actually run, falling back to the
/// generic baseline, so a package built on an AVX-512 machine still starts on a
/// CPU without AVX-512. The resident decoder, the speaker worker and the CLI all
/// derive their files from this path, so they always agree.
pub fn bundled_executable() -> Option<PathBuf> {
    bundled_engine_choice().map(|choice| choice.executable)
}

/// Validate an explicitly selected engine path without starting a process.
pub fn validate_executable(path: &Path) -> Result<PathBuf, AsrError> {
    let executable = local_selection(path)?;
    #[cfg(windows)]
    {
        fn is_pe(path: &Path) -> io::Result<bool> {
            let mut file = File::open(path)?;
            let mut dos_header = [0; 64];
            file.read_exact(&mut dos_header)?;
            let offset = u32::from_le_bytes(dos_header[60..64].try_into().unwrap());
            if &dos_header[..2] != b"MZ" || offset < 64 {
                return Ok(false);
            }
            file.seek(io::SeekFrom::Start(u64::from(offset)))?;
            let mut signature = [0; 4];
            file.read_exact(&mut signature)?;
            Ok(&signature == b"PE\0\0")
        }
        if !executable.extension().is_some_and(|suffix| suffix.eq_ignore_ascii_case("exe"))
            || !is_pe(&executable).unwrap_or(false)
        {
            return Err(AsrError::InvalidSelection(
                "Select a native CrispASR Windows executable.",
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = executable.metadata().map_err(|e| AsrError::Io("Read executable permissions", e))?;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(AsrError::InvalidSelection("The selected CrispASR file is not executable."));
        }
    }
    Ok(executable)
}

/// Validate a local speech-model file when no engine is available to probe it yet.
pub fn validate_model_file(path: &Path) -> Result<(), AsrError> {
    let mut file = open_gguf(&local_selection(path)?)?;
    // The magic alone is not even a GGUF header. Check the version and nonempty table counts without loading tensors.
    let mut header = [0; 20];
    file.read_exact(&mut header).map_err(|e| AsrError::Io("Read GGUF header", e))?;
    let version = u32::from_le_bytes(header[..4].try_into().unwrap());
    if !matches!(version, 2 | 3) || header[4..12] == [0; 8] || header[12..20] == [0; 8] {
        return Err(AsrError::InvalidSelection("Select a supported GGUF speech model with a complete header."));
    }
    Ok(())
}

impl CrispAsr {
    pub fn with_resources(mut self, threads: Option<u16>, processors: Option<u16>) -> Self {
        self.threads = threads.filter(|value| *value > 0);
        self.processors = processors.filter(|value| *value > 0);
        if self.processors.is_some_and(|value| value > 1) {
            // The single-context resident interface cannot honor CLI processor fan-out.
            self.resident = None;
        }
        self
    }

    /// Both paths must be absolute. Run this on a worker: it starts the selected CLI once, with stdin closed and no audio.
    pub fn new(executable: impl AsRef<Path>, model: impl AsRef<Path>) -> Result<Self, AsrError> {
        Self::new_with_cancellation(executable, model, Cancellation::default())
    }

    pub fn new_with_cancellation(
        executable: impl AsRef<Path>,
        model: impl AsRef<Path>,
        cancellation: Cancellation,
    ) -> Result<Self, AsrError> {
        let _engine_gate = engine::engine_use_gate()
            .map_err(|_| AsrError::Busy("The CrispASR engine is being updated."))?;
        let selected = validate_executable(executable.as_ref())?;
        let model = local_selection(model.as_ref())?;
        let _selected_model = open_gguf(&model)?;
        // The package's own layout decides whether a lower tier can be tried. The
        // engine's guard is the final authority on what this CPU executes, so a
        // refusal from the selected tier continues on the next installed one
        // instead of failing recognition outright.
        let package_executable = std::env::current_exe().ok();
        let managed_root = engine::configured_managed_root();
        let mut fallbacks = engine::fallback_engines_for(
            &selected,
            package_executable.as_deref(),
            managed_root.as_deref(),
        )
        .into_iter();
        let mut candidate = selected;
        loop {
            let error = match probe_backend(&candidate, &model, &cancellation) {
                Ok(backend) => {
                    let resident = resident::Lease::for_engine(&candidate, &backend);
                    // Bundled engines always support the flag. A selected external CrispASR must
                    // accept --print-progress in the same bounded resolver probe before options
                    // that may reject unknown flags are passed to a real decode.
                    let progress_supported =
                        engine::is_packaged_or_managed_executable(&candidate)
                            || supports_print_progress(&candidate, &model, &backend, &cancellation);
                    return Ok(Self {
                        cancellation,
                        executable: candidate,
                        model,
                        backend,
                        language: None,
                        background_paused: None,
                        live: false,
                        threads: None,
                        processors: None,
                        progress_supported,
                        resident,
                    });
                }
                Err(error) => error,
            };
            let refused = matches!(
                &error,
                AsrError::Engine { diagnostic, .. } if cpu::cpu_isa_refusal(diagnostic).is_some()
            );
            match (refused, fallbacks.next()) {
                (true, Some(choice)) => candidate = choice.executable,
                // No lower engine is installed: report the refusal itself so the
                // application can explain the instruction-set mismatch.
                _ => return Err(error),
            }
        }
    }

    /// Set a caller-selected spoken language (such as `en`, `fr`, or `auto`), without requesting translation. Some R2T2 quantizations return no text in automatic-language mode even for clear speech.
    pub fn with_language(mut self, language: &str) -> Result<Self, AsrError> {
        if language == "auto" {
            self.language = None;
        } else if (2..=3).contains(&language.len())
            && language.bytes().all(|b| b.is_ascii_alphabetic())
        {
            self.language = Some(language.to_ascii_lowercase());
        } else {
            return Err(AsrError::InvalidSelection(
                "Specify a two- or three-letter spoken language code, or auto.",
            ));
        }
        Ok(self)
    }

    /// Transcribe one finalized RIFF/WAVE file. The source is opened read-only and never handed to the engine by pathname.
    pub fn transcribe_wav(&self, path: impl AsRef<Path>) -> Result<String, AsrError> {
        self.transcribe(Input::Wav(open_wav(path.as_ref())?))
    }

    pub fn transcribe_wav_with_progress(
        &self,
        path: impl AsRef<Path>,
        observe: ProgressObserver<'_>,
    ) -> Result<String, AsrError> {
        self.transcribe_inner(
            Input::Wav(open_wav(path.as_ref())?),
            Some(DecodeObserver::Progress(observe)),
            DecodeRoute::AllowCli,
        )
    }

    /// Observe actual decoder events while recognizing a finalized WAV. The observer may run on a worker thread and must return promptly. Captions are best effort and may be discarded on fallback; `Progress(DecodeProgress::RESET)` signals an abandoned attempt.
    pub fn transcribe_wav_with_events(
        &self,
        path: impl AsRef<Path>,
        observe: EventObserver<'_>,
    ) -> Result<String, AsrError> {
        self.transcribe_inner(
            Input::Wav(open_wav(path.as_ref())?),
            Some(DecodeObserver::Events(observe)),
            DecodeRoute::AllowCli,
        )
    }

    /// Ask for optional word intervals from the very same decode that supplies the returned text.
    /// Older workers and the checked CLI still return plain text through the usual fallback.
    pub fn transcribe_wav_with_timing(
        &self,
        path: impl AsRef<Path>,
        events: Option<EventObserver<'_>>,
    ) -> Result<(String, Option<Vec<TimedWord>>), AsrError> {
        self.transcribe_with_timing(
            Input::Wav(open_wav(path.as_ref())?),
            events,
            events.is_some(),
            DecodeRoute::AllowCli,
        )
    }

    pub fn transcribe_open_wav_with_timing(
        &self,
        file: File,
        events: Option<EventObserver<'_>>,
    ) -> Result<(String, Option<Vec<TimedWord>>), AsrError> {
        self.transcribe_with_timing(
            Input::Wav(validate_wav(file)?),
            events,
            events.is_some(),
            DecodeRoute::AllowCli,
        )
    }

    fn transcribe_with_timing(
        &self,
        input: Input<'_>,
        events: Option<EventObserver<'_>>,
        captions: bool,
        route: DecodeRoute,
    ) -> Result<(String, Option<Vec<TimedWord>>), AsrError> {
        let words = std::sync::Mutex::new(None);
        let text = self.transcribe_inner(
            input,
            Some(DecodeObserver::FullTiming {
                events,
                captions,
                words: &words,
            }),
            route,
        )?;
        let timing = words.into_inner().expect("speech timings receiver is not poisoned");
        Ok((text, timing))
    }

    /// Decode the already opened local file (e.g. an expiry-checked archive) without reopening its pathname or making a temporary audio copy.
    pub fn transcribe_wav_file(&self, file: File) -> Result<String, AsrError> {
        self.transcribe(Input::Wav(validate_wav(file)?))
    }

    /// Observe decoder work on a verified descriptor without reopening the imported pathname.
    pub fn transcribe_wav_file_with_progress(
        &self,
        file: File,
        observe: ProgressObserver<'_>,
    ) -> Result<String, AsrError> {
        self.transcribe_inner(
            Input::Wav(validate_wav(file)?),
            Some(DecodeObserver::Progress(observe)),
            DecodeRoute::AllowCli,
        )
    }

    /// Like [`Self::transcribe_wav_with_events`], using an already opened descriptor.
    pub fn transcribe_wav_file_with_events(
        &self,
        file: File,
        observe: EventObserver<'_>,
    ) -> Result<String, AsrError> {
        self.transcribe_inner(
            Input::Wav(validate_wav(file)?),
            Some(DecodeObserver::Events(observe)),
            DecodeRoute::AllowCli,
        )
    }

    /// Transcribe one window of interleaved signed PCM16. Pass the decoded sample rate (Hz) and channel count; CrispASR handles mixing and resampling. No intermediate audio file is written. A response exceeding 8 KiB (including CLI framing) fails the window without returning a partial caption. Use `transcribe_wav` for complete files.
    pub fn transcribe_pcm16(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
    ) -> Result<String, AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe(Input::Pcm { header, samples })
    }

    /// A recoverable prefix must not mix text from the resident and CLI routes. An observer sees validated
    /// native slice pairs from the same decode attempt on the resident route when the negotiated worker
    /// supports the progress-only PCM request (READY 7), and on capability-gated CLI routes. Older resident
    /// workers omitting that capability keep plain recognition without receiving the new mode bit.
    pub fn transcribe_import_pcm16(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
        want_timing: bool,
        observe: Option<ProgressObserver<'_>>,
    ) -> Result<(String, Option<Vec<TimedWord>>), AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        let input = Input::Pcm { header, samples };
        let route = if self.has_resident_session() { DecodeRoute::ImportResident } else { DecodeRoute::AllowCli };
        if want_timing {
            if let Some(observe) = observe {
                let events = move |event: DecodeEvent| {
                    if let DecodeEvent::Progress(sample) = event {
                        observe(sample);
                    }
                };
                self.transcribe_with_timing(input, Some(&events), false, route)
            } else {
                self.transcribe_with_timing(input, None, false, route)
            }
        } else if let Some(observe) = observe {
            self.transcribe_inner(input, Some(DecodeObserver::Progress(observe)), route)
                .map(|text| (text, None))
        } else {
            self.transcribe_inner(input, None, route).map(|text| (text, None))
        }
    }

    /// Observe decoded windows without requesting timing, captions or owned frames; keeps the normal resident/CLI
    /// fallback route and the negotiated progress-only PCM capability.
    pub(crate) fn transcribe_pcm16_with_progress(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
        observe: ProgressObserver<'_>,
    ) -> Result<String, AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe_inner(
            Input::Pcm { header, samples },
            Some(DecodeObserver::Progress(observe)),
            DecodeRoute::AllowCli,
        )
    }

    /// Like [`Self::transcribe_pcm16`], with best-effort events from that same decode attempt.
    pub fn transcribe_pcm16_with_events(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
        observe: EventObserver<'_>,
    ) -> Result<String, AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe_inner(
            Input::Pcm { header, samples },
            Some(DecodeObserver::Events(observe)),
            DecodeRoute::AllowCli,
        )
    }

    /// Whether preview requests can reuse the bundled model rather than starting a fresh CLI each time.
    pub fn has_resident_session(&self) -> bool {
        self.resident.is_some()
    }

    /// Ask the installed worker for its negotiated capability before sending any live audio. Call only off the capture path; a cold worker may load the model here.
    pub fn supports_timed_words(&self) -> Result<bool, AsrError> {
        self.wait_for_background()?;
        self.supports_timed_words_after_gate()
    }

    /// Ask for timed capability after the caller already waited outside any
    /// global model queue.
    pub fn supports_timed_words_after_gate(&self) -> Result<bool, AsrError> {
        if let Some(resident) = &self.resident {
            let model_file = open_gguf(&self.model)?;
            return resident.supports_timed_words(&self.model, &model_file, &self.cancellation, self.threads);
        }
        Ok(false)
    }

    /// An optional early draft never waits behind final work and never launches a fallback CLI.
    pub fn draft_pcm16(&self, samples: &[i16], sample_rate: u32, channels: u16) -> Result<String, AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe_inner(Input::Pcm { header, samples }, None, DecodeRoute::Draft)
    }

    /// Queue a durable PCM window without launching a CLI for it. The caller can choose a single full-source fallback.
    pub fn transcribe_resident_pcm16(&self, samples: &[i16], sample_rate: u32, channels: u16) -> Result<String, AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe_inner(Input::Pcm { header, samples }, None, DecodeRoute::Resident)
    }

    /// Decode one PCM window that the caller already cleared through the
    /// background gate. Never waits on the gate inside a model-queue turn.
    pub fn transcribe_pcm16_after_gate(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
    ) -> Result<String, AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe_inner_after_gate(Input::Pcm { header, samples }, None, DecodeRoute::AllowCli)
    }

    /// Queue a durable resident window and request optional word intervals from the decode that supplies its text.
    pub fn transcribe_resident_pcm16_with_timing(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
    ) -> Result<(String, Option<Vec<TimedWord>>), AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe_with_timing(Input::Pcm { header, samples }, None, false, DecodeRoute::Resident)
    }

    /// Like [`Self::transcribe_resident_pcm16_with_timing`], forwarding native progress events from the same decode attempt without requesting captions.
    pub fn transcribe_resident_pcm16_with_timing_events(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
        observe: EventObserver<'_>,
    ) -> Result<(String, Option<Vec<TimedWord>>), AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe_with_timing(
            Input::Pcm { header, samples },
            Some(observe),
            false,
            DecodeRoute::Resident,
        )
    }

    /// Queue a durable resident PCM window with best-effort events from that same decode attempt.
    pub fn transcribe_resident_pcm16_with_events(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
        observe: EventObserver<'_>,
    ) -> Result<String, AsrError> {
        let header = pcm_header(samples.len(), sample_rate, channels)?;
        self.transcribe_inner(
            Input::Pcm { header, samples },
            Some(DecodeObserver::Events(observe)),
            DecodeRoute::Resident,
        )
    }

    /// Decode one contextual window and return verified word starts on the source frame clock.
    /// `None` means this backend cannot prove word ownership; an empty vector is a successful wordless result.
    pub fn transcribe_timed_pcm16(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
    ) -> Result<Option<Vec<TimedWord>>, AsrError> {
        self.transcribe_timed_pcm16_inner(samples, sample_rate, channels, None)
    }

    /// Timed window decode after the caller already waited on the background
    /// gate outside any global model queue.
    pub fn transcribe_timed_pcm16_after_gate(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
    ) -> Result<Option<Vec<TimedWord>>, AsrError> {
        self.transcribe_timed_pcm16_inner_after_gate(samples, sample_rate, channels, None)
    }

    /// Like [`Self::transcribe_timed_pcm16`], with progress from that same timed decode attempt.
    pub fn transcribe_timed_pcm16_with_events(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
        observe: EventObserver<'_>,
    ) -> Result<Option<Vec<TimedWord>>, AsrError> {
        self.transcribe_timed_pcm16_inner(
            samples,
            sample_rate,
            channels,
            Some(DecodeObserver::Events(observe)),
        )
    }

    fn transcribe_timed_pcm16_inner(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
        observer: Option<DecodeObserver<'_>>,
    ) -> Result<Option<Vec<TimedWord>>, AsrError> {
        self.wait_for_background()?;
        self.transcribe_timed_pcm16_inner_after_gate(samples, sample_rate, channels, observer)
    }

    fn transcribe_timed_pcm16_inner_after_gate(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
        observer: Option<DecodeObserver<'_>>,
    ) -> Result<Option<Vec<TimedWord>>, AsrError> {
        if let Some(resident) = &self.resident {
            let header = pcm_header(samples.len(), sample_rate, channels)?;
            let frames = samples.len() / usize::from(channels);
            if (frames as u64 * 16_000).div_ceil(u64::from(sample_rate)) > 192_000
            {
                return Err(AsrError::Io("Validate owned audio", io::ErrorKind::InvalidInput.into()));
            }
            let selected_model = open_gguf(&self.model)?;
            let result = resident.transcribe(
                &self.model, &selected_model, &mut Input::Pcm { header, samples }, self.language.as_deref(),
                &self.cancellation, observer, false, self.threads, Some(0..frames as u32),
            )?;
            let Some(text) = result else {
                return Ok(None);
            };
            return parse_timed_words(&text, frames as u32)
                .map(Some)
                .map_err(|error| AsrError::Io("Parse timed speech words", error));
        }
        Ok(None)
    }

    fn transcribe(&self, input: Input<'_>) -> Result<String, AsrError> {
        self.transcribe_inner(input, None, DecodeRoute::AllowCli)
    }

    fn transcribe_inner(
        &self,
        input: Input<'_>,
        observer: Option<DecodeObserver<'_>>,
        route: DecodeRoute,
    ) -> Result<String, AsrError> {
        self.wait_for_background()?;
        self.transcribe_inner_after_gate(input, observer, route)
    }

    fn transcribe_inner_after_gate(
        &self,
        input: Input<'_>,
        observer: Option<DecodeObserver<'_>>,
        route: DecodeRoute,
    ) -> Result<String, AsrError> {
        // Recheck after settings selection: a removed model must never turn into a registry lookup or cached substitute. Windows also holds a read-sharing handle throughout inference.
        let _selected_model = open_gguf(&self.model)?;
        let mut input = input;
        if let Some(resident) = &self.resident {
            if let Some(text) = resident.transcribe(
                &self.model, &_selected_model, &mut input, self.language.as_deref(),
                &self.cancellation, observer, route == DecodeRoute::Draft, self.threads, None,
            )? {
                return Ok(text);
            }
            if let Input::Wav(file) = &mut input {
                file.rewind().map_err(|e| AsrError::Io("Rewind checked audio", e))?;
            }
        }
        if route != DecodeRoute::AllowCli {
            if route == DecodeRoute::ImportResident {
                return Err(AsrError::Io("Use resident import decoder", io::ErrorKind::Unsupported.into()));
            }
            return Err(AsrError::NoTranscript);
        }
        // A failed resident handshake can fall back here on the same call. Apply the single live CLI limit at launch, not when selecting the resident route.
        let _live_slot = if self.live {
            Some(match LIVE_CLI.try_lock() {
                Ok(slot) => slot,
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(AsrError::Io("Start live speech CLI", io::ErrorKind::WouldBlock.into()));
                }
            })
        } else {
            None
        };
        let observer = observer.filter(|_| self.progress_supported);
        let observe_progress = |sample| {
            if let Some(observer) = observer {
                observer.progress(sample);
            }
        };
        let progress = observer.map(|_| &observe_progress as ProgressObserver<'_>);
        let mut command = self.inference_command();
        command.args(["--no-prints", "--no-timestamps"]);
        if progress.is_some() {
            command.arg("--print-progress");
        }
        let (stdout, _) = run_with_progress(command, input, "transcription", &self.cancellation, progress)?;
        transcript(&stdout)
    }

    /// Associate this worker's durable requests with a recording until its input closes.
    pub fn for_recording(mut self, priority: Option<RecordingPriority>) -> Self {
        self.live = true;
        if let Some(resident) = &mut self.resident {
            resident.recording = priority;
        }
        self
    }

    /// Background imports cannot hold the resident decoder used by live speech across a transcription window.
    pub fn for_background(mut self, paused: Arc<std::sync::atomic::AtomicBool>, reuse_resident: bool) -> Self {
        self.background_paused = Some(paused);
        if !reuse_resident {
            self.resident = None;
        }
        self
    }

    /// Wait until a background job may use the engine. Callers that hold a
    /// global model queue turn must not call this; wait before acquiring it.
    pub fn wait_for_background(&self) -> Result<(), AsrError> {
        while self.background_paused() {
            self.cancellation.check().map_err(|error| AsrError::Io("Wait for live transcription", error))?;
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }

    /// True while live capture asks background work to yield. Read-only.
    pub fn background_paused(&self) -> bool {
        self.background_paused
            .as_ref()
            .is_some_and(|pause| pause.load(std::sync::atomic::Ordering::Acquire))
    }

    #[cfg(feature = "test-fixtures")]
    #[doc(hidden)]
    pub fn fixture_resident_worker(
        executable: impl Into<PathBuf>,
        model: impl Into<PathBuf>,
        worker: impl Into<PathBuf>,
        dll: impl Into<PathBuf>,
        backend: impl Into<String>,
    ) -> Self {
        let backend = backend.into();
        Self {
            cancellation: Cancellation::default(),
            executable: executable.into(),
            model: model.into(),
            backend: backend.clone(),
            language: None,
            background_paused: None,
            threads: None,
            processors: None,
            live: false,
            progress_supported: false,
            resident: Some(resident::Lease::fixture_lease(
                worker.into(),
                dll.into(),
                backend,
            )),
        }
    }

    fn inference_command(&self) -> Command {
        let mut command = command(&self.executable);
        command
            .arg("--model")
            .arg(&self.model)
            .arg("--backend")
            .arg(&self.backend)
            .args(["--lid-backend", "off", "--no-auto-aligner", "--file", "-"]);
        if let Some(language) = &self.language {
            command.arg("--language").arg(language);
        }
        if let Some(threads) = self.threads {
            command.args(["--threads", &threads.to_string()]);
        }
        if let Some(processors) = self.processors {
            command.args(["--processors", &processors.to_string()]);
        }
        command
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct TimedWord {
    pub start_frame: u32,
    pub end_frame: Option<u32>,
    pub text: String,
}

fn parse_timed_words(mut data: &str, frames: u32) -> io::Result<Vec<TimedWord>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid timed word frame");
    let mut words = Vec::new();
    let mut previous = 0;
    while !data.is_empty() {
        let (header, bytes) = data.split_once('\n').ok_or_else(invalid)?;
        let (start, length) = header.split_once(' ').ok_or_else(invalid)?;
        let (start, end_frame) = start.split_once(':').map_or((start, None), |(start, end)| {
            (start, end.parse::<u32>().ok())
        });
        let start = start.parse().map_err(|_| invalid())?;
        let length: usize = length.parse().map_err(|_| invalid())?;
        if start < previous || start >= frames || length == 0 {
            return Err(invalid());
        }
        let text = bytes.get(..length).ok_or_else(invalid)?;
        let end_frame = end_frame.filter(|&end| (start + 1..=frames).contains(&end));
        words.push(TimedWord { start_frame: start, end_frame, text: text.to_owned() });
        previous = start;
        data = &bytes[length..];
    }
    // An older worker can frame a placeholder timestamp without rejecting it. Do not let that response prove saved coverage.
    if words.len() > 1 && words[0].start_frame == previous {
        return Err(invalid());
    }
    Ok(words)
}

#[cfg(test)]
#[test]
fn older_workers_cannot_claim_ownership_with_collapsed_timing() {
    assert!(parse_timed_words("0 5\nfirst0 7\n second", 16_000).is_err());
    assert_eq!(parse_timed_words("0 5\nfirst0 7\n second3840 6\n third", 16_000).unwrap().len(), 3);
    assert!(parse_timed_words("", 16_000).unwrap().is_empty());
}

#[cfg(test)]
#[test]
fn native_word_end_is_optional_and_bounded_by_the_pcm_clock() {
    let words = parse_timed_words("0:1600 3\none1600:99999 4\n two3200 6\n three", 9600).unwrap();
    assert_eq!(words.iter().map(|word| word.end_frame).collect::<Vec<_>>(), [Some(1600), None, None]);
}

fn open_wav(path: &Path) -> Result<File, AsrError> {
    reject_remote_path(path)?;
    if !fs::metadata(path)
        .map_err(|e| AsrError::Io("Inspect WAV", e))?
        .is_file()
    {
        return Err(AsrError::InvalidAudio("Select a regular WAV file."));
    }
    let file = File::open(path).map_err(|e| AsrError::Io("Open WAV", e))?;
    validate_wav(file)
}

fn validate_wav(mut file: File) -> Result<File, AsrError> {
    file.rewind().map_err(|e| AsrError::Io("Rewind WAV", e))?;
    let len = file
        .metadata()
        .map_err(|e| AsrError::Io("Inspect WAV", e))?
        .len();
    let mut header = [0; 12];
    file.read_exact(&mut header)
        .map_err(|e| AsrError::Io("Read WAV header", e))?;
    let declared = u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap())) + 8;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" || declared < 12 || declared > len {
        return Err(AsrError::InvalidAudio(
            "Expected a finalized, untruncated RIFF/WAVE file.",
        ));
    }
    file.rewind().map_err(|e| AsrError::Io("Rewind WAV", e))?;
    Ok(file)
}

fn local_selection(path: &Path) -> Result<PathBuf, AsrError> {
    if !path.is_absolute() || path.to_string_lossy().chars().any(char::is_control) {
        return Err(AsrError::InvalidSelection(
            "Select a local file by absolute path.",
        ));
    }
    reject_remote_path(path)?;
    let path = path
        .canonicalize()
        .map_err(|e| AsrError::Io("Locate selected file", e))?;
    reject_remote_path(&path)?;
    if !path.is_file() {
        return Err(AsrError::InvalidSelection(
            "Selected path is not a regular file.",
        ));
    }
    Ok(path)
}

fn reject_remote_path(path: &Path) -> Result<(), AsrError> {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if let Some(Component::Prefix(p)) = path.components().next()
            && !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        {
            return Err(AsrError::InvalidSelection(
                "Network and device paths are not supported.",
            ));
        }
    }
    let _ = path;
    Ok(())
}

fn open_gguf(path: &Path) -> Result<File, AsrError> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // FILE_SHARE_READ, so resolution and inference see the selected file.
    }
    let mut file = options
        .open(path)
        .map_err(|e| AsrError::Io("Open selected GGUF", e))?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)
        .map_err(|e| AsrError::Io("Read GGUF header", e))?;
    if &magic != b"GGUF" {
        return Err(AsrError::InvalidSelection(
            "The selected file is not a GGUF model.",
        ));
    }
    Ok(file)
}

/// Run the CLI's non-downloading resolver once and return the speech backend it
/// reports. `Input::None` keeps this on the probe path, including its 15-second
/// bound.
fn probe_backend(
    executable: &Path,
    model: &Path,
    cancellation: &Cancellation,
) -> Result<String, AsrError> {
    let mut probe = command(executable);
    probe
        .args(["--no-prints", "--dry-run-resolve", "--model"])
        .arg(model);
    let (_, diagnostic) = run(probe, Input::None, "model probe", cancellation)?;
    Ok(speech_backend(&diagnostic, model)?.to_owned())
}

/// Probe whether an external CrispASR accepts `--print-progress` without loading or decoding
/// audio. A rejection or changed resolver response disables the option for real transcriptions.
fn supports_print_progress(
    executable: &Path,
    model: &Path,
    expected_backend: &str,
    cancellation: &Cancellation,
) -> bool {
    let mut probe = command(executable);
    probe
        .args(["--no-prints", "--dry-run-resolve", "--print-progress", "--model"])
        .arg(model);
    match run(probe, Input::None, "progress probe", cancellation) {
        Ok((_, diagnostic)) => matches!(
            speech_backend(&diagnostic, model),
            Ok(actual) if actual == expected_backend
        ),
        Err(_) => false,
    }
}

fn speech_backend<'a>(probe: &'a str, selected: &Path) -> Result<&'a str, AsrError> {
    // The same CLI dispatches speech synthesis and other operations. Only start a tested family of speech recognizers, with the exact backend returned by the engine's resolver.
    let mut backend = None;
    let mut local = false;
    let mut exact_path = false;
    for line in probe.lines().map(str::trim) {
        if line == "companion:" {
            return Err(AsrError::InvalidSelection(
                "This model requires an additional component.",
            ));
        }
        if let Some(name) = line.strip_prefix("backend:") {
            backend = Some(name.trim());
        }
        if let Some(status) = line.strip_prefix("status:") {
            local = status.trim() == "cached/local";
        }
        if let Some(path) = line.strip_prefix("path:") {
            exact_path = Path::new(path.trim()) == selected;
        }
    }
    match backend {
        Some(name @ ("parakeet" | "qwen3" | "qwen3-1.7b" | "confucius4-r2t2" | "r2t2" | "cohere_v2"))
            if local && exact_path =>
        {
            Ok(name)
        }
        _ => Err(AsrError::InvalidSelection(
            "CrispASR did not resolve a supported local speech GGUF; check the model format and CLI version.",
        )),
    }
}

fn command(executable: &Path) -> Command {
    let mut cmd = Command::new(executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW: model work should not steal focus from dictation.
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}

enum Input<'a> {
    None,
    Wav(File),
    Pcm {
        header: [u8; 44],
        samples: &'a [i16],
    },
}

fn run(
    command: Command,
    input: Input<'_>,
    stage: &'static str,
    cancellation: &Cancellation,
) -> Result<(Vec<u8>, String), AsrError> {
    run_with_progress(command, input, stage, cancellation, None)
}

fn run_with_progress(
    mut command: Command,
    input: Input<'_>,
    stage: &'static str,
    cancellation: &Cancellation,
    progress: Option<ProgressObserver<'_>>,
) -> Result<(Vec<u8>, String), AsrError> {
    let probing = matches!(input, Input::None);
    let (stdin, pcm) = match input {
        Input::None => (Stdio::null(), None),
        Input::Wav(file) => (Stdio::from(file), None),
        Input::Pcm { header, samples } => (Stdio::piped(), Some((header, samples))),
    };
    if probing {
        // Resolution is reported on stderr. Do not buffer an unrelated stdout stream while preparing a live capture.
        command.stdout(Stdio::null());
    }
    thread::scope(|scope| {
        // Keep the child guard inside the scope body so it closes the pipes before scoped threads are implicitly joined on any error or unwind.
        let mut child = cancellation.spawn(command.stdin(stdin))?;
        let stdout = child.0.stdout.take();
        let stderr = child.0.stderr.take().expect("configured piped stderr");
        // Drain both pipes while sending PCM: a backend can log more than the OS pipe capacity before it ever reads audio.
        let diagnostic = scope.spawn(move || diagnostic_tail(stderr, progress));
        let live_pcm = pcm.is_some() && stage != "speaker labeling";
        let output = scope.spawn(move || match stdout {
            None => Ok(Vec::new()),
            Some(stdout) => read_transcript_output(stdout, live_pcm),
        });
        let writer = pcm.map(|(header, samples)| {
            let stdin = child.0.stdin.take().expect("configured piped stdin");
            scope.spawn(move || write_pcm(stdin, &header, samples))
        });
        let probe_started = Instant::now();
        let status = loop {
            if let Err(cancelled) = cancellation.check() {
                child
                    .terminate_and_reap()
                    .map_err(|e| AsrError::Io("Stop CrispASR", e))?;
                return Err(AsrError::Io("CrispASR", cancelled));
            }
            if let Some(status) = child
                .0
                .try_wait()
                .map_err(|e| AsrError::Io("Wait for CrispASR", e))?
            {
                break status;
            }
            if probing && probe_started.elapsed() >= Duration::from_secs(15) {
                child.terminate_and_reap().map_err(|e| AsrError::Io("Stop CrispASR", e))?;
                return Err(AsrError::Io("Check CrispASR model",
                    io::Error::new(io::ErrorKind::TimedOut, "The selected engine did not finish the compatibility check.")));
            }
            thread::sleep(Duration::from_millis(20));
        };
        let diagnostic = diagnostic
            .join()
            .expect("stderr reader panicked")
            .map_err(|e| AsrError::Io("Read CrispASR diagnostics", e))?;
        let output = output.join().expect("stdout reader panicked");
        if !status.success() {
            // A model load failure can also close stdin early. Report the actual engine failure instead of the resulting BrokenPipe.
            return Err(AsrError::Engine {
                stage,
                status,
                diagnostic,
            });
        }
        if let Some(writer) = writer {
            writer
                .join()
                .expect("stdin writer panicked")
                .map_err(|e| AsrError::Io("Send PCM to CrispASR", e))?;
        }
        Ok((output?, diagnostic))
    })
}

fn read_transcript_output(mut stdout: impl Read, live_pcm: bool) -> Result<Vec<u8>, AsrError> {
    const PCM_OUTPUT_LIMIT: u64 = 8 * 1024;
    let read_error = |error| AsrError::Io("Read CrispASR output", error);
    let mut output = Vec::new();
    if live_pcm {
        // Continue consuming to EOF even if the response is invalid: the child may be waiting to finish its writes before it reads our PCM from the other pipe.
        (&mut stdout)
            .take(PCM_OUTPUT_LIMIT)
            .read_to_end(&mut output)
            .map_err(read_error)?;
        if io::copy(&mut stdout, &mut io::sink()).map_err(read_error)? != 0 {
            return Err(AsrError::InvalidOutput(
                "CrispASR exceeded the 8 KiB response limit for one PCM window.",
            ));
        }
    } else {
        // Whole-file recognition and speaker labeling must retain every segment regardless of recording length.
        stdout.read_to_end(&mut output).map_err(read_error)?;
    }
    Ok(output)
}

fn diagnostic_tail(mut source: impl Read, progress: Option<ProgressObserver<'_>>) -> io::Result<String> {
    const LIMIT: usize = 16 * 1024;
    const LINE_LIMIT: usize = 96;
    let mut tail = Vec::new();
    let mut chunk = [0; 4096];
    let mut line = Vec::new();
    let mut overlong = false;
    loop {
        let n = match source.read(&mut chunk) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            break;
        }
        if let Some(observe) = progress {
            for part in chunk[..n].split_inclusive(|&byte| byte == b'\n') {
                if !overlong && line.len() + part.len() <= LINE_LIMIT {
                    line.extend_from_slice(part);
                } else {
                    overlong = true;
                }
                if part.ends_with(b"\n") {
                    if !overlong && let Some(progress) = decode_progress(&line) {
                        observe(progress);
                    }
                    line.clear();
                    overlong = false;
                }
            }
        }
        let excess = (tail.len() + n).saturating_sub(LIMIT);
        tail.drain(..excess);
        tail.extend_from_slice(&chunk[..n]);
    }
    Ok(String::from_utf8_lossy(&tail).trim().to_owned())
}

fn decode_progress(line: &[u8]) -> Option<DecodeProgress> {
    let payload = std::str::from_utf8(line).ok()?.trim_end().strip_prefix("crispasr: progress = ")?;
    let (percent, slices) = payload.trim_start().split_once("% (")?;
    let (completed, total) = slices.strip_suffix(" slices)")?.split_once('/')?;
    let completed = completed.parse::<u64>().ok()?;
    let total = total.parse::<u64>().ok()?;
    (completed > 0 && total > 1 && completed <= total
        && u128::from(completed) * 100 / u128::from(total) == percent.parse::<u128>().ok()?)
        .then_some(DecodeProgress { completed, total })
}

fn transcript(bytes: &[u8]) -> Result<String, AsrError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| AsrError::InvalidOutput("CrispASR returned invalid UTF-8."))?
        .trim();
    if text.is_empty() {
        return Err(AsrError::NoTranscript);
    }
    Ok(text.to_owned())
}

fn pcm_header(count: usize, rate: u32, channels: u16) -> Result<[u8; 44], AsrError> {
    if count == 0 || rate == 0 || channels == 0 || !count.is_multiple_of(usize::from(channels)) {
        return Err(AsrError::InvalidAudio(
            "PCM must contain complete, nonempty frames with a positive sample rate and channel count.",
        ));
    }
    let overflow = || {
        AsrError::InvalidAudio(
            "PCM does not fit in one RIFF/WAVE input; check the format or submit smaller segments.",
        )
    };
    let align = channels.checked_mul(2).ok_or_else(overflow)?;
    let byte_rate = rate.checked_mul(u32::from(align)).ok_or_else(overflow)?;
    let bytes = u32::try_from(count)
        .ok()
        .and_then(|n| n.checked_mul(2))
        .ok_or_else(overflow)?;
    let riff_size = bytes.checked_add(36).ok_or_else(overflow)?;
    let mut h = [0; 44];
    h[..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes()); // size of the PCM format chunk
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&align.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&bytes.to_le_bytes());
    Ok(h)
}

fn write_pcm(mut sink: impl Write, header: &[u8], samples: &[i16]) -> io::Result<()> {
    sink.write_all(header)?;
    let mut bytes = [0; 8192];
    for chunk in samples.chunks(bytes.len() / 2) {
        let used = &mut bytes[..chunk.len() * 2];
        for (dst, sample) in used.chunks_exact_mut(2).zip(chunk) {
            dst.copy_from_slice(&sample.to_le_bytes());
        }
        sink.write_all(used)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
