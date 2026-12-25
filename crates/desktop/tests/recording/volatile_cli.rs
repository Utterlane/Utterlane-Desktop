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
    if model.file_stem().and_then(|stem| stem.to_str()) == Some("background-marker") {
        let _ = std::fs::write(model.with_extension("ran"), b"ran");
    }
    let mut wav = Vec::new();
    io::stdin().read_to_end(&mut wav).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    if model.file_stem().and_then(|stem| stem.to_str()) == Some("live-fail") {
        let calls = model.with_extension("calls");
        let count = std::fs::read_to_string(&calls)
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        let _ = std::fs::write(&calls, count.to_string());
        if count == 1 {
            println!("live committed prefix");
            return;
        }
        eprintln!("synthetic live backend failure");
        std::process::exit(1);
    }
    if model.file_stem().unwrap() == "count-decoded" {
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16000);
        println!("{} decoded frames", (wav.len() - 44) / 2);
        return;
    }
    if let Some(rate) = match model.file_stem().and_then(|stem| stem.to_str()) {
        Some("count-frames") => Some(16_000),
        Some("count-import") => Some(16_000),
        Some("background-marker") => Some(16_000),
        _ => None,
    } {
        let pcm = &wav[44..];
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), rate);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(pcm.len() % 2, 0);
        let last = i16::from_le_bytes(pcm[pcm.len() - 2..].try_into().unwrap());
        if pcm.len() == 2 && last == -1 {
            return; // Force the tail-only attempt to need more context.
        }
        if pcm.len() == 2 && last == -2 {
            println!("{}", "x".repeat(8193));
            return; // Only the PCM-window API has the 8 KiB response limit.
        }
        println!("{} frames ending in {last}", pcm.len() / 2);
        return;
    }
    assert_eq!(wav.len(), 44 + 30 * 2);
    assert_eq!(&wav[44..46], &1000i16.to_le_bytes());
    assert!(wav[46..].iter().all(|&v| v == 0));
    if model.file_stem().unwrap() == "oversize" {
        println!("{}", "x".repeat(8193));
    } else {
        println!("temporary synthetic caption");
    }
}
