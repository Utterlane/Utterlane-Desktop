//! Stand-in for the external CrispASR process. Only accepts the probe or the synthetic test WAV; performs no inference.
use std::{
    env, fs,
    io::{self, Read, Write},
    path::Path,
};

fn main() {
    let args: Vec<_> = env::args_os().collect();
    if args.get(2).is_some_and(|arg| arg == "16") {
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        output.write_all(b"ULSP\x01\0\0\0").unwrap();
        output.flush().unwrap();
        for request in 0..2 {
            let mut size = [0; 4];
            input.read_exact(&mut size).unwrap();
            assert_eq!(u32::from_le_bytes(size), 160);
            input.read_exact(&mut [0; 320]).unwrap();
            if request == 0 {
                output.write_all(&[0; 12]).unwrap();
                output.flush().unwrap();
            }
        }
        std::process::exit(19);
    }
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    if has("--dry-run-resolve") {
        let index = args.iter().position(|arg| arg == "--model").unwrap();
        eprintln!(
            "backend: parakeet\nstatus: cached/local\npath: {}",
            Path::new(&args[index + 1]).display()
        );
        return;
    }
    let mut wav = Vec::new();
    io::stdin().read_to_end(&mut wav).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[44..], &[1, 0, 2, 0, 3, 0]);
    if has("--diarize") {
        let index = args
            .iter()
            .position(|arg| arg == "--diarize-model")
            .unwrap();
        assert_eq!(fs::read(&args[index + 1]).unwrap(), b"GGUF");
        let folder = env::current_exe().unwrap();
        let folder = folder.parent().unwrap();
        eprintln!("crispasr[diarize]: sortformer global pass — 2 turn(s) over 0.2 s");
        println!("[00:00:00.000 --> 00:00:00.100]  (speaker 0) Bonjour.");
        if folder.join("mismatch").exists() {
            println!("[00:00:00.100 --> 00:00:00.200]  changed words");
        } else {
            println!("[00:00:00.100 --> 00:00:00.200]  世界。");
        }
    } else {
        let executable = env::current_exe().unwrap();
        let folder = executable.parent().unwrap();
        let replace = folder.join("replace-audio-path");
        if let Ok(relative) = fs::read_to_string(&replace) {
            // The input WAV has already been read. Preserve the old object so the replacement cannot reuse its identity.
            let source = folder.join(relative);
            let backup = folder.join(format!("prior-{}", source.file_name().unwrap().display()));
            fs::rename(&source, &backup).unwrap();
            fs::copy(&backup, &source).unwrap();
            fs::remove_file(replace).unwrap();
        }
        println!("Bonjour. 世界。");
    }
}
