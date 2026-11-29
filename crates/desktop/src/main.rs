use std::{
    env,
    error::Error,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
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
  record [MICROPHONE]      Record from the default or named microphone until Enter.
  configure ENGINE MODEL   Choose a local CrispASR executable and compatible GGUF.
  transcribe TAKE_ID       Transcribe saved audio on request.
  import FILE_OR_FOLDER    Transcribe supported WAV inputs.
  jobs | result JOB_ID     Inspect job state or read a finished transcript.
  segments TAKE_ID         Read the text committed during a take.
  export TAKE_ID NEW.wav   Export recoverable audio without replacing existing files.
  discard TAKE_ID --confirm  Delete that capture journal, including its committed segments.
  notes configure notebook EXISTING.md [PREFIX [SEPARATOR]]
  notes configure folder EXISTING_FOLDER [PREFIX [SEPARATOR]]
                           Defaults: empty prefix, two newlines. Pass literal text; {date}/{time} use take start.
  notes record [MICROPHONE] Record, transcribe locally and deliver to the selected destination.
  notes prepare TAKE_ID    Explicitly assign current Notes settings to an existing timestamped take.
  notes deliver TAKE_ID [--segments]  Deliver the finished transcript (or explicitly use committed segments).
  notes text TAKE_ID       Print the preserved Markdown text after a delivery conflict.
  notes skip TAKE_ID --confirm  Abandon pending delivery and release its place in notebook order.";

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
    microphone: Option<&str>,
    notes: Option<&NotesPreferences>,
) -> Result<String, Box<dyn Error>> {
    let started = SystemTime::now();
    let id = format!("take-{}", started.duration_since(UNIX_EPOCH)?.as_nanos());
    let take = recording::RunningTake::start(root, &id, microphone)?;
    if let Some(prefs) = notes
        && let Err(e) = notes::prepare(root, &id, started, prefs)
    {
        eprintln!(
            "Notes destination could not be saved: {e}. Recording {id} continues. Choose a destination and use `notes prepare {id}`."
        );
    }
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
                read?;
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    take.stop()?;
    println!("Capture stopped. Use `transcribe {id}` or `export {id} NEW.wav`.");
    Ok(id)
}

fn deliver_note(root: &Path, id: &str, segments: bool) -> Result<(), Box<dyn Error>> {
    let source = match notes::text(root, id) {
        Ok(_) => None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if segments {
                let mut body = String::new();
                recording::visit_segments(root, id, |_, _, text| {
                    if !body.is_empty() {
                        body.push('\n');
                    }
                    body.push_str(text);
                    Ok(())
                })?;
                Some(body)
            } else {
                let result = transcription::JobStore::open(root)?.result(&format!("take-{id}"))?
                    .ok_or_else(|| io::Error::other(format!("No finished transcript. Run `transcribe {id}`, or explicitly choose `notes deliver {id} --segments`.")))?;
                Some(result.corrected)
            }
        }
        Err(e) => return Err(e.into()),
    };
    let dest = notes::deliver_take(root,id,source.as_deref()).map_err(|e| io::Error::new(e.kind(),format!("Notes delivery: {e}. Recover saved text with `notes text {id}` or inspect the original transcript.")))?;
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
            let id = record(
                root,
                mic.first()
                    .map(String::as_str)
                    .or(settings.microphone.as_deref()),
                Some(prefs),
            )?;
            transcription::run_command(root, &settings, "transcribe", std::slice::from_ref(&id))?;
            deliver_note(root, &id, false)?;
        }
        [cmd, id] if cmd == "prepare" => {
            let take = recording::inspect(root, id)?;
            if take.summary.is_none() {
                return Err("Take is unavailable or has no readable capture header.".into());
            }
            let ns: u64 = id
                .strip_prefix("take-")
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
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1).collect::<Vec<_>>();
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
    let data = AppData::open(&root)?;
    let root = data.root.as_path();
    let (command, rest) = args
        .split_first()
        .map(|(cmd, rest)| (cmd.as_str(), rest))
        .unwrap_or(("list", &[]));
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
            record(
                root,
                mic.first()
                    .map(String::as_str)
                    .or(settings.microphone.as_deref()),
                None,
            )?;
        }
        ("notes", params) => notes_command(root, params)?,
        ("segments", [id]) => recording::visit_segments(root, id, |_, _, text| {
            println!("{text}");
            Ok(())
        })?,
        ("export", [id, dest]) => recording::export_wav(root, id, Path::new(dest))?,
        ("discard", [id, confirm]) if confirm == "--confirm" => recording::discard(root, id)?,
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
