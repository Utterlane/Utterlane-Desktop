//! Synthetic local CLI protocol fixture. It only accepts the test waveform and writes its result to the pipe.
use std::{
    env,
    io::{self, Read},
    path::Path,
};

fn main() {
    let args: Vec<_> = env::args_os().collect();
    let model = Path::new(&args[args.iter().position(|s| s == "--model").unwrap() + 1]);
    if args.iter().any(|s| s == "--dry-run-resolve") {
        eprintln!(
            "backend: parakeet\nstatus: cached/local\npath: {}",
            model.display()
        );
        return;
    }
    let mut wav = Vec::new();
    io::stdin().read_to_end(&mut wav).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(wav.len(), 44 + 20 * 2);
    assert_eq!(&wav[44..46], &1000i16.to_le_bytes());
    assert!(wav[46..].iter().all(|&v| v == 0));
    if model.file_stem().unwrap() == "oversize" {
        println!("{}", "x".repeat(8193));
    } else {
        println!("temporary synthetic caption");
    }
}
