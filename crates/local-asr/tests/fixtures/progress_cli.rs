//! Synthetic external CrispASR executable for final-decode progress tests. It never performs inference.
use std::{
    env,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

fn main() {
    let args: Vec<_> = env::args_os().collect();
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    let index = args.iter().position(|arg| arg == "--model").expect("model");
    let model = PathBuf::from(&args[index + 1]);
    let role = model.file_stem().unwrap().to_str().unwrap().to_owned();
    if role == "noflag" && has("--print-progress") {
        std::process::exit(7);
    }
    if role == "swapped" && has("--print-progress") && !has("--dry-run-resolve") {
        eprintln!("swapped resolver backend does not support progress");
        std::process::exit(9);
    }
    if has("--dry-run-resolve") {
        let backend = if role == "swapped" && has("--print-progress") {
            "qwen3"
        } else {
            "parakeet"
        };
        eprintln!(
            "backend: {backend}\nstatus: cached/local\npath: {}",
            model.display()
        );
        return;
    }
    if !has("--print-progress") && !matches!(role.as_str(), "noflag" | "swapped" | "import" | "warmupguard") {
        eprintln!("missing --print-progress");
        std::process::exit(42);
    }
    let mut wav = Vec::new();
    io::stdin().read_to_end(&mut wav).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    let mut out = io::stdout().lock();
    let mut err = io::stderr().lock();
    match role.as_str() {
        "malformed" => {
            err.write_all(b"crispasr: progress =  99% (1/4 slices)\n").unwrap();
            err.write_all(b"crispasr: progress = 0% (0/4 slices)\n").unwrap();
            err.write_all(b"crispasr: progress = 100% (5/4 slices)\n").unwrap();
            err.write_all(b"crispasr: progress = 100% (4/4 slices) trailing\n").unwrap();
            err.write_all(b"crispasr: progress = 50% (").unwrap();
            err.write_all(&[0xff, 0xfe]).unwrap();
            err.write_all(b"/4 slices)\n").unwrap();
            err.write_all(&[b'x'; 200]).unwrap();
            err.write_all(b"\n").unwrap();
            err.flush().unwrap();
            writeln!(out, "safe malformed transcript").unwrap();
            out.flush().unwrap();
        }
        "noflag" => {
            writeln!(out, "plain external transcript").unwrap();
            out.flush().unwrap();
        }
        "swapped" => {
            writeln!(out, "plain swapped transcript").unwrap();
            out.flush().unwrap();
        }
        "warmupguard" => {
            let calls = model.with_extension("calls");
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&calls).unwrap();
            writeln!(file, "{}", wav.len()).unwrap();
            file.flush().unwrap();
            writeln!(out, "external warmup guard transcript").unwrap();
            out.flush().unwrap();
        }
        "import" => {
            let entered = Path::new(&model).with_extension("entered");
            let begin = Path::new(&model).with_extension("begin");
            let release = Path::new(&model).with_extension("release");
            if !entered.exists() {
                std::fs::write(&entered, b"entered").unwrap();
                let deadline = Instant::now() + Duration::from_secs(10);
                while !begin.exists() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(2));
                }
            }
            writeln!(err, "crispasr: progress =  25% (1/4 slices)").unwrap();
            err.flush().unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !release.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            writeln!(err, "crispasr: progress =  75% (3/4 slices)").unwrap();
            writeln!(err, "crispasr: progress = 100% (4/4 slices)").unwrap();
            err.flush().unwrap();
            writeln!(out, "import progress transcript").unwrap();
            out.flush().unwrap();
        }
        _ => {
            writeln!(err, "crispasr: progress =  25% (1/4 slices)").unwrap();
            err.flush().unwrap();
            let release = Path::new(&model).with_extension("release");
            let deadline = Instant::now() + Duration::from_secs(10);
            while !release.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            writeln!(err, "crispasr: progress =  75% (3/4 slices)").unwrap();
            writeln!(err, "crispasr: progress = 100% (4/4 slices)").unwrap();
            err.flush().unwrap();
            writeln!(out, "external progress transcript").unwrap();
            out.flush().unwrap();
        }
    }
}
