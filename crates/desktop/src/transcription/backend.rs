//! Faithful port of Mobile `RecognitionBackend.kt`'s bounded window contract.

use crate::transcription::queue::{CallLease, TurnCancel, call_queue};
use crate::transcription::segmenter::{AudioWindow, StreamingOptions, WindowText};
use crate::transcription::EngineSelection;
use local_asr::{Cancellation, CrispAsr, RecordingPriority};

/// One window decode result. `tokens`, `timestamps` (seconds relative to the
/// supplied window samples) and optional native word `ends` mirror Mobile's
/// `WindowResult`. A plain backend may return only `text`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowResult {
    pub tokens: Vec<String>,
    pub timestamps: Vec<f32>,
    pub text: Option<String>,
    pub ends: Vec<f32>,
}

impl WindowResult {
    pub fn from_text(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            ..Self::default()
        }
    }
}

/// One window decode: timestamped overlap models yield candidates for the
/// shared seam join; other backends yield raw text.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowDecode {
    pub text: Option<String>,
    pub candidates: Option<Vec<crate::transcription::segmenter::Word>>,
}

impl WindowDecode {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            candidates: None,
        }
    }
}

/// Backends expose the same bounded, timestamped contract to every input path.
pub trait RecognitionBackend: Send {
    /// Load/warm-up is separate so a published candidate can be aborted during preparation.
    fn prepare(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn is_available(&self) -> bool {
        true
    }

    fn transcribe_window(&mut self, samples: &[i16]) -> Result<WindowResult, String>;
}

/// Without usable overlap timings, send only this window's owned samples so
/// text cannot repeat at cuts (Mobile `decodePlainWindow`).
pub fn decode_plain_window(
    backend: &mut dyn RecognitionBackend,
    window: &AudioWindow,
    owned_audio_only: bool,
    word_fallback_ms: u32,
) -> Result<String, String> {
    let pcm = if owned_audio_only {
        owned_slice(window)
    } else {
        &window.samples
    };
    let result = backend.transcribe_window(pcm)?;
    Ok(result.text.unwrap_or_else(|| {
        WindowText::owned_words(
            &result.tokens,
            &result.timestamps,
            window,
            &result.ends,
            crate::transcription::DEFAULT_SAMPLE_RATE,
            word_fallback_ms,
        )
        .into_iter()
        .map(|word| word.text)
        .collect::<String>()
        .trim()
        .to_owned()
    }))
}

/// Decode once and retain either raw text (disjoint-owned/untimed models) or
/// all timestamped candidate words (overlap models) for the shared seam join.
pub fn decode_window(
    backend: &mut dyn RecognitionBackend,
    window: &AudioWindow,
    owned_audio_only: bool,
    options: &StreamingOptions,
) -> Result<WindowDecode, String> {
    let pcm = if owned_audio_only {
        owned_slice(window)
    } else {
        &window.samples
    };
    let result = backend.transcribe_window(pcm)?;
    if !owned_audio_only && WindowText::has_timings(&result) {
        return Ok(WindowDecode {
            text: None,
            candidates: Some(WindowText::candidate_words(
                &result.tokens,
                &result.timestamps,
                window,
                &result.ends,
                options.sample_rate,
                options.word_fallback_ms,
            )?),
        });
    }
    Ok(WindowDecode {
        text: Some(result.text.unwrap_or_else(|| {
            WindowText::select(
                &result.tokens,
                &result.timestamps,
                window,
                options.sample_rate,
            )
        })),
        candidates: None,
    })
}

fn owned_slice(window: &AudioWindow) -> &[i16] {
    let start = (window.owned_start - window.start_sample).max(0) as usize;
    let end = (window.owned_end - window.start_sample)
        .max(0)
        .min(window.samples.len() as i64) as usize;
    if start >= end {
        &[]
    } else {
        &window.samples[start..end]
    }
}

/// Desktop's real CrispASR backend for the shared windowed pipeline. A
/// negotiated resident worker supplies timed words (overlap candidates); other
/// engines decode only each window's owned samples as plain text, exactly like
/// Mobile's `decodePlainWindow` fallback.
pub struct CrispBackend {
    engine: CrispAsr,
    cancellation: Cancellation,
    priority: Option<RecordingPriority>,
    lease: Option<CallLease>,
    cancel: TurnCancel,
    timed: bool,
    sample_rate: u32,
    channels: u16,
}

impl CrispBackend {
    pub fn new(
        selection: &EngineSelection,
        cancellation: Cancellation,
        recording: bool,
    ) -> Result<Self, String> {
        let engine = selection
            .engine(&cancellation)
            .map_err(|error| error.to_string())?;
        Ok(Self::from_engine(engine, cancellation, recording))
    }

    /// Build a windowed backend around an engine already prepared by the job
    /// store (including background pause/resident-reuse policy). Background
    /// and recovery work always passes `recording = false`.
    pub fn from_engine(mut engine: CrispAsr, cancellation: Cancellation, recording: bool) -> Self {
        let priority = recording.then(RecordingPriority::default);
        if let Some(priority) = priority.clone() {
            engine = engine.for_recording(Some(priority));
        }
        let cancel = TurnCancel::from_cancellation(cancellation.clone());
        Self {
            engine,
            cancellation,
            priority,
            lease: recording.then(CallLease::new),
            cancel,
            timed: false,
            sample_rate: 16_000,
            channels: 1,
        }
    }

    pub fn supports_overlap_timings(&self) -> bool {
        self.timed
    }

    pub fn input_closed(&self) {
        if let Some(priority) = &self.priority {
            priority.input_closed();
        }
    }

    pub fn recording_priority(&self) -> Option<RecordingPriority> {
        self.priority.clone()
    }

    fn transcribe_window_inner(&mut self, samples: &[i16]) -> Result<WindowResult, String> {
        if self.timed {
            match self
                .engine
                .transcribe_timed_pcm16_after_gate(samples, self.sample_rate, self.channels)
                .map_err(|error| error.to_string())?
            {
                Some(words) => {
                    let rate = f64::from(self.sample_rate);
                    let tokens: Vec<String> = words.iter().map(|word| word.text.clone()).collect();
                    let timestamps: Vec<f32> = words
                        .iter()
                        .map(|word| word.start_frame as f32 / rate as f32)
                        .collect();
                    let ends: Vec<f32> = words
                        .iter()
                        .map(|word| {
                            word.end_frame
                                .map_or(0.0, |end| end as f32 / rate as f32)
                        })
                        .collect();
                    let text = tokens.concat();
                    return Ok(WindowResult {
                        tokens,
                        timestamps,
                        text: Some(text),
                        ends,
                    });
                }
                None => {
                    // Timed decoding was negotiated in prepare(); losing it
                    // mid-session must degrade/report, never silently restart
                    // the window on another backend.
                    return Err(
                        "Timed speech backend became unavailable after timed decoding was negotiated"
                            .into(),
                    );
                }
            }
        }
        let text = self
            .engine
            .transcribe_pcm16_after_gate(samples, self.sample_rate, self.channels)
            .map_err(|error| error.to_string())?;
        Ok(WindowResult::from_text(text))
    }
}

impl Drop for CrispBackend {
    fn drop(&mut self) {
        if let Some(lease) = &self.lease {
            lease.stop();
        }
    }
}

impl RecognitionBackend for CrispBackend {
    fn prepare(&mut self) -> Result<(), String> {
        self.cancellation
            .check()
            .map_err(|error| error.to_string())?;
        self.timed = self
            .engine
            .supports_timed_words()
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn transcribe_window(&mut self, samples: &[i16]) -> Result<WindowResult, String> {
        enum Attempt {
            Done(Result<WindowResult, String>),
            Yield,
        }
        loop {
            // Waiting for live work must happen outside the global model turn;
            // otherwise a paused background window would hold the queue that a
            // live capture needs while the pause status remains set.
            self.engine.wait_for_background().map_err(|error| error.to_string())?;
            let lease = self.lease.clone();
            let cancel = self.cancel.clone();
            let outcome = call_queue().with_turn(lease.as_ref(), Some(&cancel), || {
                if self.engine.background_paused() {
                    Attempt::Yield
                } else {
                    Attempt::Done(self.transcribe_window_inner(samples))
                }
            });
            match outcome {
                None => {
                    return Err(
                        "Speech recognition call was cancelled before it started".into(),
                    );
                }
                Some(Attempt::Yield) => continue,
                Some(Attempt::Done(result)) => return result,
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcription::segmenter::AudioWindow;
    use local_asr::Cancellation;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn compile_fixture(root: &Path, name: &str, source: &Path) -> PathBuf {
        let output = root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        assert!(Command::new("rustc")
            .args(["--edition=2024", "-C", "debuginfo=0", "-o"])
            .arg(&output)
            .arg(source)
            .status()
            .unwrap()
            .success());
        output
    }

    fn volatile_cli(root: &Path) -> PathBuf {
        compile_fixture(
            root,
            "synthetic-cli",
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recording/volatile_cli.rs"),
        )
    }

    fn timed_worker(root: &Path) -> PathBuf {
        compile_fixture(
            root,
            "timed-worker",
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../local-asr/tests/fixtures/timed_suffix_worker.rs"),
        )
    }

    #[test]
    fn prepare_negotiates_timed_words_and_timed_none_is_an_error() {
        let _resident = local_asr::ResidentTestGuard::enabled();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let executable = volatile_cli(root);
        let worker = timed_worker(root);
        let dll = root.join("dummy-library");
        std::fs::write(&dll, b"fixture").unwrap();
        let timed_model = root.join("timed-progress.gguf");
        std::fs::write(&timed_model, b"GGUFprogress").unwrap();
        let engine = local_asr::CrispAsr::fixture_resident_worker(
            &executable,
            &timed_model,
            &worker,
            &dll,
            "parakeet",
        );
        let mut timed = CrispBackend::from_engine(engine, Cancellation::default(), true);
        timed.prepare().unwrap();
        assert!(timed.supports_overlap_timings(), "READY 7 worker must negotiate timed words");
        local_asr::resident::shutdown();

        let plain_model = root.join("count-frames.gguf");
        std::fs::write(&plain_model, b"GGUF").unwrap();
        let selection = EngineSelection {
            executable,
            model: plain_model,
            language: None,
            resources: Default::default(),
        };
        let mut unavailable_timed =
            CrispBackend::new(&selection, Cancellation::default(), true).unwrap();
        unavailable_timed.prepare().unwrap();
        assert!(!unavailable_timed.supports_overlap_timings());
        // Simulate a backend that was timed during prepare but now cannot
        // return timed words; it must report an error, never decode plain.
        unavailable_timed.timed = true;
        let error = unavailable_timed
            .transcribe_window(&[1200; 320])
            .expect_err("timed None must be an error");
        assert!(
            error.contains("became unavailable after timed decoding was negotiated"),
            "{error}"
        );
    }

    #[test]
    fn timed_backend_error_does_not_fall_back_to_a_plain_redecode() {
        let _resident = local_asr::ResidentTestGuard::enabled();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let executable = volatile_cli(root);
        let worker = timed_worker(root);
        let dll = root.join("dummy-library");
        std::fs::write(&dll, b"fixture").unwrap();
        // The synthetic CLI would print a plain frame count if CrispBackend
        // fell back to the untimed path after the timed worker error.
        let model = root.join("count-frames.gguf");
        std::fs::write(&model, b"GGUFfail").unwrap();
        std::fs::write(root.join("count-frames.gguf.continue"), b"continue").unwrap();
        let engine = local_asr::CrispAsr::fixture_resident_worker(
            &executable,
            &model,
            &worker,
            &dll,
            "parakeet",
        );
        let mut backend = CrispBackend::from_engine(engine, Cancellation::default(), true);
        backend.prepare().unwrap();
        assert!(backend.supports_overlap_timings());
        let error = backend
            .transcribe_window(&[1200; 320])
            .expect_err("timed worker error must propagate");
        assert!(
            error.contains("resident speech worker reported an error"),
            "unexpected timed error: {error}"
        );
        assert!(
            !error.contains("frames ending"),
            "timed error must not fall back to a plain re-decode: {error}"
        );
        local_asr::resident::shutdown();
    }

    #[test]
    fn untimed_route_sends_only_the_owned_window_slice() {
        let _resident = local_asr::ResidentTestGuard::enabled();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let executable = volatile_cli(root);
        let model = root.join("count-frames.gguf");
        std::fs::write(&model, b"GGUF").unwrap();
        let selection = EngineSelection {
            executable,
            model,
            language: None,
            resources: Default::default(),
        };
        let mut backend = CrispBackend::new(&selection, Cancellation::default(), true).unwrap();
        backend.prepare().unwrap();
        assert!(!backend.supports_overlap_timings());
        let mut samples = vec![0i16; 480];
        samples[299] = 234;
        let window = AudioWindow {
            samples,
            start_sample: 0,
            owned_start: 100,
            owned_end: 300,
            is_final: false,
        };
        let options = StreamingOptions::default();
        let decoded = decode_window(&mut backend, &window, true, &options).unwrap();
        assert_eq!(decoded.text.as_deref(), Some("200 frames ending in 234"));
        assert!(decoded.candidates.is_none());
    }
}
