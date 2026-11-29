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
use utterlane_desktop::{app_data::AppData, recording, settings::Settings, transcription};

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
  discard TAKE_ID --confirm  Delete that capture journal, including its committed segments.";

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
        if job.status == transcription::JobStatus::Pending {
            println!(
                "{}: Pending · {:?} · no transcription started",
                job.id, job.source
            );
        }
    }
    for (id, error) in listing.unavailable {
        eprintln!("Cannot inspect job {id}: {error}");
    }
    Ok(())
}

fn record(root: &Path, microphone: Option<&str>) -> Result<(), Box<dyn Error>> {
    let id = format!(
        "take-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let take = recording::RunningTake::start(root, &id, microphone)?;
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
        ("record", []) => record(root, Settings::load(root)?.microphone.as_deref())?,
        ("record", [mic]) => record(root, Some(mic))?,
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
