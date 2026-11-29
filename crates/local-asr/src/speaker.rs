use super::{AsrError, CrispAsr, Input, local_selection, open_gguf, open_wav, run, validate_wav};
use std::{fs::File, path::Path};

/// An anonymous, recording-local estimate, with times relative to the beginning of the supplied WAV. An unattributed interval remains in the result with `speaker: None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeakerSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    /// One-based display number. Different runs, including adjacent chunks of one meeting, do not share speaker identities.
    pub speaker: Option<u8>,
    pub text: String,
}

impl CrispAsr {
    /// Optionally label a previously transcribed WAV. Publish/store `plain` first and keep it regardless of this result. Run on a worker, once per recording: the CLI runs the same speech selection again and then applies Sortformer to its timed segments. No audio, text or ancillary output is written by this adapter.
    pub fn label_wav(
        &self,
        wav: impl AsRef<Path>,
        speaker_model: impl AsRef<Path>,
        plain: &str,
    ) -> Result<Vec<SpeakerSegment>, AsrError> {
        let wav = open_wav(&local_selection(wav.as_ref())?)?;
        self.label_wav_file(wav, speaker_model, plain)
    }

    /// Stream the verified input handle into the optional speaker pass, without reopening the user's pathname or staging a WAV.
    pub fn label_wav_file(
        &self,
        wav: File,
        speaker_model: impl AsRef<Path>,
        plain: &str,
    ) -> Result<Vec<SpeakerSegment>, AsrError> {
        let wav = validate_wav(wav)?;
        self.label_input(Input::Wav(wav), speaker_model.as_ref(), plain)
    }

    pub(super) fn label_input(
        &self,
        input: Input<'_>,
        speaker_model: &Path,
        plain: &str,
    ) -> Result<Vec<SpeakerSegment>, AsrError> {
        if plain.trim().is_empty() {
            return Err(AsrError::NoTranscript);
        }
        let speaker_model = local_selection(speaker_model)?;
        let _speaker = open_gguf(&speaker_model)?;
        let _speech = open_gguf(&self.model)?;
        let mut command = self.inference_command();
        // Never use `auto`: it would download the speaker GGUF. Do not use `--diarize-speakers`, which selects the separate pyannote/embedding pipeline.
        command
            .args([
                "--diarize",
                "--diarize-method",
                "sortformer",
                "--diarize-model",
            ])
            .arg(speaker_model);
        // CrispASR's Tiron marker detection examines decoded *text*, even for other speech backends. With --diarize it would resolve an automatic embedder if that text happened to contain a Tiron marker. An explicit null-device path with a forward slash bypasses registry resolution; a successful Sortformer pass never needs an embedder.
        command.args([
            "--diarize-embedder",
            if cfg!(windows) { "./NUL" } else { "/dev/null" },
        ]);
        let (stdout, diagnostic) = run(
            command,
            input,
            "speaker labeling",
            &self.cancellation,
        )
        .map_err(|err| {
            match err {
                // The pass must emit diagnostics to prove that it used Sortformer. Those diagnostics can include local paths or text; do not expose them to the caller's UI or logs.
                AsrError::Engine { stage, status, .. } => AsrError::Engine {
                    stage,
                    status,
                    diagnostic: "The local speaker pass could not complete.".to_owned(),
                },
                other => other,
            }
        })?;
        confirmed_segments(&stdout, &diagnostic, plain)
    }
}

pub(super) fn confirmed_segments(
    stdout: &[u8],
    diagnostic: &str,
    plain: &str,
) -> Result<Vec<SpeakerSegment>, AsrError> {
    // The CLI can exit successfully with plain or model-native labels even when Sortformer failed or was bypassed. Require the positive global-pass diagnostic before accepting any labels.
    let ran = diagnostic.lines().any(|line| {
        line.strip_prefix("crispasr[diarize]: sortformer global pass — ")
            .and_then(|tail| tail.split_once(" turn(s) over "))
            .and_then(|(count, _)| count.parse::<usize>().ok())
            .is_some_and(|count| count > 0)
    });
    if !ran {
        return Err(AsrError::InvalidOutput(
            "CrispASR did not confirm any Sortformer speaker turns.",
        ));
    }
    speaker_segments(stdout, plain)
}

fn timestamp_ms(text: &str) -> Option<u64> {
    let (h, tail) = text.split_once(':')?;
    let (m, tail) = tail.split_once(':')?;
    let (s, ms) = tail.split_once('.')?;
    if h.len() < 2
        || m.len() != 2
        || s.len() != 2
        || ms.len() != 3
        || ![h, m, s, ms]
            .iter()
            .all(|v| v.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let minutes = m.parse::<u64>().ok()?;
    let seconds = s.parse::<u64>().ok()?;
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    h.parse::<u64>()
        .ok()?
        .checked_mul(3_600_000)?
        .checked_add(minutes * 60_000 + seconds * 1000 + ms.parse::<u64>().ok()?)
}

pub(super) fn speaker_segments(bytes: &[u8], plain: &str) -> Result<Vec<SpeakerSegment>, AsrError> {
    let malformed =
        || AsrError::InvalidOutput("CrispASR returned malformed time-aligned speaker output.");
    let mismatch =
        || AsrError::InvalidOutput("The speaker pass did not match the retained transcript.");
    let output = std::str::from_utf8(bytes).map_err(|_| malformed())?;
    let mut remaining = plain;
    let mut segments: Vec<SpeakerSegment> = Vec::new();
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let (times, body) = line
            .strip_prefix('[')
            .and_then(|s| s.split_once("]  "))
            .ok_or_else(malformed)?;
        let (start, end) = times.split_once(" --> ").ok_or_else(malformed)?;
        let start_ms = timestamp_ms(start).ok_or_else(malformed)?;
        let end_ms = timestamp_ms(end).ok_or_else(malformed)?;
        if end_ms <= start_ms || segments.last().is_some_and(|s| s.start_ms > start_ms) {
            return Err(malformed());
        }
        let (speaker, text) = match body.strip_prefix("(speaker ") {
            Some(tail) => {
                let (id, words) = tail.split_once(") ").ok_or_else(malformed)?;
                let id = id
                    .parse::<u8>()
                    .ok()
                    .filter(|id| *id < 8)
                    .ok_or_else(malformed)?;
                (Some(id + 1), words.trim())
            }
            None => (None, body.trim()),
        };
        if text.is_empty() {
            return Err(malformed());
        }
        // Only enrich if every segment maps back to the authoritative words, including the last one. ASR can change its wording between runs. Boundaries need no intervening space in scripts such as Chinese.
        remaining = remaining
            .trim_start()
            .strip_prefix(text)
            .ok_or_else(mismatch)?;
        segments.push(SpeakerSegment {
            start_ms,
            end_ms,
            speaker,
            text: text.to_owned(),
        });
    }
    if !remaining.trim().is_empty() {
        return Err(mismatch());
    }
    if !segments.iter().any(|s| s.speaker.is_some()) {
        return Err(AsrError::InvalidOutput(
            "CrispASR did not attribute any transcript segments to a speaker.",
        ));
    }
    Ok(segments)
}
