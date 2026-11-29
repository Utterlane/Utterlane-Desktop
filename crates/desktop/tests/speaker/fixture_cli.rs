//! Stand-in for the external CrispASR process. Only accepts the probe or the synthetic test WAV; performs no inference.
use std::{
    env, fs,
    io::{self, Read},
    path::Path,
};

fn main() {
    let args: Vec<_> = env::args_os().collect();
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
        println!("Bonjour. 世界。");
    }
}
