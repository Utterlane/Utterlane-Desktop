use std::{
    env,
    error::Error,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use utterlane_audio_input::InputStatus;
use utterlane_desktop::{
    app_data::AppData,
    notes::{self, Destination, NotesPreferences},
    recording,
    settings::Settings,
    transcription,
};

const USAGE: &str = "\
Utterlane · local recording and recovery
Usage: utterlane-desktop [--data-dir DIR] [COMMAND]

  (no command), list       Inspect takes and pending jobs. Never starts the microphone or a model.
  microphones             List available recording devices.
  engine                  Show which bundled speech engine this CPU will run.
  record [MICROPHONE]      Record from the default or named microphone until Enter.
  configure ENGINE MODEL   Choose a local CrispASR executable and compatible GGUF.
  transcribe TAKE_ID [--keep-text-one-hour]  Print the transcript. For a legacy take with no job or retention receipt, text is session-only unless this first submission explicitly keeps it for one hour (for result retrieval or Notes delivery). Audio is not archived.
  import FILE_OR_FOLDER    Transcribe local audio, including supported audio tracks in 3GP.
  jobs | result JOB_ID     Inspect job state or read a finished transcript.
  segments TAKE_ID         Read the text committed during a take.
  export TAKE_ID NEW.wav|NEW.m4a   Export recoverable audio without replacing existing files.
  discard TAKE_ID --confirm  Delete that capture journal, including its committed segments.
  notes configure notebook EXISTING.md [PREFIX [SEPARATOR]]
  notes configure folder EXISTING_FOLDER [PREFIX [SEPARATOR]]
                           Defaults: empty prefix, two newlines. Pass literal text; {date}/{time} use take start.
  notes record [MICROPHONE] Record, transcribe locally and deliver to the selected destination.
  notes prepare TAKE_ID    Explicitly assign current Notes settings to an existing timestamped take.
  notes deliver TAKE_ID [--segments]  Deliver the finished transcript (or explicitly use committed segments).
  notes text TAKE_ID       Print staged text while delivery is unconfirmed. Confirmed text lives in Markdown.
  notes skip TAKE_ID --confirm  Release notebook order; keep staged text for manual recovery.
  notes discard TAKE_ID --confirm  Release notebook order and delete private retry copies. Leaves Markdown untouched.";

/// Name the instruction sets this CPU provides, for the `engine` diagnostic.
fn describe_features(features: local_asr::CpuFeatures) -> String {
    let present = features.present();
    if present.is_empty() {
        "baseline x86-64 only".to_owned()
    } else {
        present.join(", ")
    }
}

/// Human-readable absolute path. `canonicalize` yields the `\\?\` verbatim prefix
/// on Windows, which is correct for the system and noise in a support message.
fn display_path(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

fn list(root: &Path) -> io::Result<()> {
    let takes = recording::discover(root)?;
    if takes.is_empty() {
        println!("No saved takes.");
    }
    for take in takes {
        print!("{}: {:?}", take.id, take.evidence);
        if let Some(s) = take.summary {
            print!(
                " · {} frames at {} Hz · {} committed segments",
                s.frames, s.format.sample_rate, s.segments
            );
        }
        if let Some(reason) = take.detail {
            print!(" · {reason}");
        }
        println!();
        if matches!(
            take.evidence,
            recording::Evidence::Interrupted | recording::Evidence::Damaged
        ) && take.summary.is_some_and(|s| s.frames > 0)
        {
            println!(
                "  To transcribe saved audio: transcribe {}. To keep for later, just close the app. To discard the journal: discard {} --confirm.",
                take.id, take.id
            );
        }
    }
    let listing = transcription::JobStore::open(root)?.scan()?;
    for job in listing.jobs {
        if job.status != transcription::JobStatus::Completed {
            println!(
                "{}: {:?} · {:?} · no transcription started",
                job.id, job.status, job.source
            );
        }
    }
    for (id, error) in listing.unavailable {
        eprintln!("Cannot inspect job {id}: {error}");
    }
    Ok(())
}

fn record(
    root: &Path,
    settings: &Settings,
    microphone: Option<&String>,
    notes: Option<&NotesPreferences>,
) -> Result<String, Box<dyn Error>> {
    let started = SystemTime::now();
    let mode = if notes.is_some() { "notes" } else { "take" };
    let id = format!(
        "{mode}-v2-{}",
        started.duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let source =
        recording::CaptureSource::Input(microphone.or(settings.microphone.as_ref()).cloned());
    let selection = settings
        .speech_engine()
        .zip(settings.model.as_ref())
        .map(|(executable, model)| utterlane_desktop::transcription::EngineSelection {
            executable,
            model: model.clone(),
            language: settings.recognition_language.clone(),
            resources: settings.decode_resources(),
        });
    let take = recording::tracks::MultiTrackTake::start_with_retention(
        root,
        &id,
        vec![source],
        selection,
        settings.recognition_language.as_deref(),
        settings.retention_policy(),
    )?;
    // Group setup also returns per-route open failures. A microphone that never opened must not reserve a notebook position.
    if let Some(primary) = take.primary() {
        if let Some(prefs) = notes
            && let Err(e) = notes::prepare(root, &id, started, prefs)
        {
            eprintln!(
                "Notes destination could not be saved: {e}. Recording {id} continues. Choose a destination and use `notes prepare {id}`."
            );
        }
        wait_for_stop(primary, &id)?;
    }
    let outcome = take
        .stop()
        .pop()
        .ok_or_else(|| io::Error::other("Missing microphone capture outcome."))?;
    if let Some(warning) = outcome.metadata_error {
        eprintln!("Timing metadata unavailable for {id}: {warning}");
    }
    outcome.result?;
    println!("Capture stopped. Use `transcribe {id}` or `export {id} NEW.wav`.");
    Ok(id)
}

fn wait_for_stop(take: &recording::RunningTake, id: &str) -> io::Result<()> {
    let (stop, input) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = stop.send(io::stdin().read_line(&mut line));
    });
    println!("Opening microphone. Press Enter to stop.");
    let mut announced = false;
    loop {
        match take.status() {
            InputStatus::Ready if !announced => {
                println!("Recording · {id}");
                announced = true;
            }
            InputStatus::Failed(error) => {
                eprintln!("Capture interrupted: {error}");
                break;
            }
            _ => {}
        }
        match input.recv_timeout(Duration::from_millis(100)) {
            Ok(read) => {
                if read? > 0 && matches!(take.status(), InputStatus::Ready) {
                    println!("Finishing capture…");
                    let deadline = Instant::now() + recording::STOP_TAIL;
                    while matches!(take.status(), InputStatus::Ready) {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        thread::sleep(remaining.min(Duration::from_millis(20)));
                    }
                }
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    Ok(())
}

fn deliver_note(root: &Path, id: &str, segments: bool) -> Result<(), Box<dyn Error>> {
    let dest = notes::deliver_take_using(root, id, || {
        if segments {
            let mut body = String::new();
            recording::visit_segments(root, id, |_, _, text| {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(text);
                Ok(())
            })?;
            Ok(body)
        } else {
            let result = transcription::JobStore::open(root)?.result(&format!("take-{id}"))?
                .ok_or_else(|| io::Error::other(format!("No finished transcript. Run `transcribe {id}`, or explicitly choose `notes deliver {id} --segments`.")))?;
            Ok(result.corrected)
        }
    }).map_err(|e| io::Error::new(e.kind(), format!("Notes delivery: {e}. For unconfirmed deliveries, recover staged text with `notes text {id}`.")))?;
    println!("Delivered {}", dest.display());
    Ok(())
}

fn notes_command(root: &Path, args: &[String]) -> Result<(), Box<dyn Error>> {
    match args {
        [cmd, layout, path, formatting @ ..] if cmd == "configure" && formatting.len() <= 2 => {
            let destination = match layout.as_str() {
                "notebook" => Destination::Notebook(path.into()),
                "folder" => Destination::Folder(path.into()),
                _ => return Err("Choose notebook or folder.".into()),
            };
            let mut settings = Settings::load(root)?;
            settings.notes = Some(NotesPreferences::selected(
                destination,
                formatting.first().cloned().unwrap_or_default(),
                formatting.get(1).cloned().unwrap_or_else(|| "\n\n".into()),
            )?);
            settings.save(root)?;
            println!("Notes destination selected. Existing takes keep their saved destination.");
        }
        [cmd, mic @ ..] if cmd == "record" && mic.len() <= 1 => {
            let settings = Settings::load(root)?;
            settings.require_history()?;
            let prefs = settings
                .notes
                .as_ref()
                .ok_or("Use notes configure to select a destination first.")?;
            let id = record(root, &settings, mic.first(), Some(prefs))?;
            transcription::run_command(root, &settings, "transcribe", std::slice::from_ref(&id))?;
            deliver_note(root, &id, false)?;
        }
        [cmd, id] if cmd == "prepare" => {
            let take = recording::inspect(root, id)?;
            if take.summary.is_none() {
                return Err("Take is unavailable or has no readable capture header.".into());
            }
            let ns: u64 = id
                .strip_prefix("notes-v2-")
                .or_else(|| id.strip_prefix("take-v2-"))
                .or_else(|| id.strip_prefix("take-"))
                .ok_or("Take has no recorded start timestamp.")?
                .parse()?;
            let settings = Settings::load(root)?;
            let prefs = settings
                .notes
                .as_ref()
                .ok_or("Select a Notes destination first.")?;
            println!(
                "{}",
                notes::prepare(root, id, UNIX_EPOCH + Duration::from_nanos(ns), prefs)?.display()
            );
        }
        [cmd, id] if cmd == "deliver" => deliver_note(root, id, false)?,
        [cmd, id, flag] if cmd == "deliver" && flag == "--segments" => {
            deliver_note(root, id, true)?
        }
        [cmd, id] if cmd == "text" => print!("{}", notes::text(root, id)?),
        [cmd, id, flag] if cmd == "skip" && flag == "--confirm" => notes::skip(root, id)?,
        [cmd, id, flag] if cmd == "discard" && flag == "--confirm" => notes::discard(root, id)?,
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn engine_diagnostic() -> String {
    use std::fmt::Write;

    // Support and QA entry point: name the engine this exact CPU will launch,
    // without starting it. Active resolution makes the same decision for real
    // transcription, the resident decoder and speaker labels, so this output is
    // the truth for those paths too.
    let features = local_asr::CpuFeatures::detect();
    let status = local_asr::active_engine_status(None);
    let source = match &status.source {
        local_asr::EngineSource::Bundled => "bundled",
        local_asr::EngineSource::Managed { .. } => "managed",
        local_asr::EngineSource::External => "external",
    };
    let mut output = String::new();
    let _ = writeln!(output, "CPU instruction sets: {}", describe_features(features));
    let _ = writeln!(output, "Active engine: {source}");
    let _ = writeln!(
        output,
        "Engine version: {}",
        status.identity.as_ref().map_or("unknown", |identity| identity.version.as_str())
    );
    let _ = writeln!(
        output,
        "Engine ID: {}",
        status.identity.as_ref().map_or("unknown", |identity| identity.engine_id.as_str())
    );
    let _ = writeln!(
        output,
        "Source path: {}",
        status.root.as_deref().map_or_else(|| "none".into(), display_path)
    );
    let _ = writeln!(
        output,
        "Executable: {}",
        status.executable.as_deref().map_or_else(|| "none".into(), display_path)
    );
    match local_asr::active_engine() {
        Some(choice) => {
            let _ = writeln!(output, "Engine CPU tier: {}", choice.tier.label());
        }
        None => output.push_str("Engine CPU tier: none\n"),
    }
    output
}

fn run() -> Result<(), Box<dyn Error>> {
    run_with_args(env::args().skip(1).collect())
}

fn run_with_args(mut args: Vec<String>) -> Result<(), Box<dyn Error>> {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let root = if args.first().is_some_and(|arg| arg == "--data-dir") {
        if args.len() < 2 {
            return Err("Missing --data-dir path".into());
        }
        let path = PathBuf::from(&args[1]);
        args.drain(..2);
        path
    } else {
        AppData::default_location()?
    };
    let (command, rest) = args
        .split_first()
        .map(|(cmd, rest)| (cmd.as_str(), rest))
        .unwrap_or(("list", &[]));
    // Reject an opted-out Start before even creating workspace.lock. Check again under the instance lock for a preference change while acquiring it.
    if (command == "record" && rest.len() <= 1)
        || (command == "notes"
            && matches!(rest, [cmd, mic @ ..] if cmd == "record" && mic.len() <= 1))
    {
        Settings::load(&root)?.require_history()?;
    }
    let data = AppData::open(&root)?;
    let root = data.root.as_path();
    local_asr::engine::configure_managed_root(Some(&root.join("engines")));
    // Recovery and export stay available even if the preferences are damaged.
    match (command, rest) {
        ("list", []) => list(root)?,
        ("microphones", []) => {
            for mic in utterlane_audio_input::list_input_devices()? {
                println!("{mic}");
            }
        }
        ("record", mic) if mic.len() <= 1 => {
            let settings = Settings::load(root)?;
            settings.require_history()?;
            record(root, &settings, mic.first(), None)?;
        }
        ("notes", params) => notes_command(root, params)?,
        ("segments", [id]) => recording::visit_segments(root, id, |_, _, text| {
            println!("{text}");
            Ok(())
        })?,
        ("export", [id, dest]) => recording::export_audio(root, id, Path::new(dest))?,
        ("discard", [id, confirm]) if confirm == "--confirm" => recording::discard(root, id)?,
        ("engine", []) => print!("{}", engine_diagnostic()),
        ("configure", [binary, model]) => {
            let (binary, model) = (
                Path::new(binary).canonicalize()?,
                Path::new(model).canonicalize()?,
            );
            local_asr::CrispAsr::new(&binary, &model)?;
            let mut settings = Settings::load(root)?;
            settings.engine = Some(binary);
            settings.model = Some(model);
            settings.save(root)?;
            println!("Local recognizer selected.");
        }
        ("jobs" | "result", params) => {
            transcription::run_command(root, &Settings::default(), command, params)?
        }
        ("transcribe" | "import", params) => {
            transcription::run_command(root, &Settings::load(root)?, command, params)?
        }
        _ => return Err(format!("Invalid arguments.\n{USAGE}").into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Utterlane: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn sha256(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    }

    #[test]
    fn cli_engine_diagnostic_uses_the_configured_managed_engine() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let engines = base.join("engines");
        let crispasr_revision = "a".repeat(40);
        let ggml_revision = "b".repeat(40);
        let engine_id =
            local_asr::engine::derive_engine_id(&crispasr_revision, &ggml_revision).unwrap();
        let engine_root = engines.join(&engine_id);
        fs::create_dir_all(engine_root.join("crispasr")).unwrap();
        let rel = format!("crispasr/crispasr{}", std::env::consts::EXE_SUFFIX);
        let data = b"managed-engine";
        fs::write(engine_root.join(&rel), data).unwrap();
        let identity = local_asr::engine::EngineIdentity {
            schema: 1,
            engine_id: engine_id.clone(),
            version: "CrispASR 2.0".into(),
            crispasr_revision,
            ggml_revision,
            platform: local_asr::engine::current_platform().into(),
            min_app_version: "0.50.0".into(),
            files: vec![local_asr::engine::EngineFile {
                path: rel.clone(),
                bytes: data.len() as u64,
                sha256: sha256(data),
                mode: None,
            }],
        };
        fs::write(
            engine_root.join("engine.json"),
            serde_json::to_vec_pretty(&identity).unwrap(),
        )
        .unwrap();
        let pointer = local_asr::engine::ActiveEnginePointer {
            schema: 1,
            engine_id: engine_id.clone(),
            directory: engine_id.clone(),
            manifest_digest: local_asr::engine::manifest_digest(&engine_root).unwrap(),
            previous_directory: None,
        };
        fs::write(
            engines.join("active.json"),
            serde_json::to_vec_pretty(&pointer).unwrap(),
        )
        .unwrap();

        run_with_args(vec![
            "--data-dir".into(),
            base.to_string_lossy().into_owned(),
            "engine".into(),
        ])
        .unwrap();
        assert_eq!(
            local_asr::engine::configured_managed_root()
                .map(|path| path.canonicalize().unwrap()),
            Some(engines.canonicalize().unwrap())
        );
        let report = engine_diagnostic();
        assert!(report.contains("Active engine: managed"), "{report}");
        assert!(report.contains("Engine version: CrispASR 2.0"), "{report}");
        assert!(report.contains(&format!("Engine ID: {engine_id}")), "{report}");
        let expected_executable = engine_root.join(&rel);
        assert_eq!(
            Settings::default()
                .speech_engine()
                .map(|path| path.canonicalize().unwrap()),
            Some(expected_executable.canonicalize().unwrap()),
            "settings and transcription resolve the active managed engine"
        );
        local_asr::engine::configure_managed_root(None);
    }
}
