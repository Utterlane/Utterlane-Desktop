//! Protocol fixture for one owned timed decode or one resident PCM timing-with-events decode. It
//! holds the response open after real progress so the parent must forward progress before it can
//! receive the terminal word frame. The model file's suffix selects success (`GGUFprogress`) or
//! failure (`GGUFfail`).
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    if args.iter().any(|arg| arg == "--dry-run-resolve") {
        let model = PathBuf::from(&args[args.iter().position(|arg| arg == "--model").unwrap() + 1]);
        eprintln!("backend: parakeet\nstatus: cached/local\npath: {}", model.display());
        return;
    }
    let model = PathBuf::from(&args[2]);
    let backend = args
        .get(3)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::fs::write(format!("{}.backend", model.display()), backend)
        .expect("record backend argument");
    let behavior = std::fs::read(&model).unwrap_or_default();
    let fail = behavior.ends_with(b"fail");
    let legacy = behavior.ends_with(b"legacy");
    let drop_timing = behavior.ends_with(b"droptiming");
    let badtiming = behavior.ends_with(b"badtiming");
    let old_protocol = behavior.ends_with(b"oldprotocol");
    if behavior.ends_with(b"warmupfail") {
        writeln!(io::stdout().lock(), "ERROR").expect("write warm-up readiness failure");
        io::stdout().lock().flush().expect("flush warm-up readiness failure");
        std::process::exit(1);
    }
    let marker = PathBuf::from(format!("{}.continue", model.display()));
    let received = PathBuf::from(format!("{}.pcm", model.display()));
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    writeln!(output, "READY {}", if old_protocol { 3 } else if legacy { 6 } else { 7 }).expect("write handshake");
    output.flush().expect("flush handshake");
    let mut calls = 0_u32;
    loop {
        calls += 1;
        let mut header = [0u8; 12];
        match input.read(&mut header[..1]) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) => {
                eprintln!("fixture request header: {error}");
                std::process::exit(1);
            }
        }
        input.read_exact(&mut header[1..]).expect("complete request header");
        let samples = u32::from_le_bytes(header[..4].try_into().unwrap());
        let channels = u16::from_le_bytes(header[8..10].try_into().unwrap());
        let language = usize::from(header[10]);
        let mode = header[11];
        let mut ignored = vec![0; language];
        input.read_exact(&mut ignored).expect("language bytes");
        let owned = if mode & 4 != 0 {
            let mut range = [0u8; 8];
            input.read_exact(&mut range).expect("owned range");
            Some((
                u32::from_le_bytes(range[..4].try_into().unwrap()),
                u32::from_le_bytes(range[4..].try_into().unwrap()),
            ))
        } else {
            None
        };
        let mut pcm = vec![0u8; samples as usize * 2];
        input.read_exact(&mut pcm).expect("pcm bytes");
        std::fs::write(&received, &pcm).expect("record received pcm");
        if legacy {
            assert_eq!(mode, 0, "a legacy READY 6 worker must not receive the new progress-only PCM bit");
            let text = "legacy plain";
            writeln!(output, "TEXT {}", text.len()).expect("write legacy text header");
            output.write_all(text.as_bytes()).expect("write legacy text");
            output.flush().expect("flush legacy text");
            continue;
        }
        if drop_timing && calls == 1 {
            assert_eq!(mode, 8, "the first dropped-timing window requests timing without captions or owned frames");
            let text = "hello";
            writeln!(output, "TEXT {}", text.len()).expect("write plain text header");
            output.write_all(text.as_bytes()).expect("write plain text");
            output.flush().expect("flush plain text");
            continue;
        }
        if drop_timing {
            if mode == 16 {
                writeln!(output, "PROGRESS 1 4").expect("write first progress");
                output.flush().expect("flush first progress");
                let deadline = Instant::now() + Duration::from_secs(3);
                while !marker.exists() {
                    if Instant::now() >= deadline {
                        eprintln!("timed worker was not released after progress");
                        std::process::exit(3);
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                writeln!(output, "PROGRESS 2 4").expect("write second progress");
                output.flush().expect("flush second progress");
                let text = "hello";
                writeln!(output, "TEXT {}", text.len()).expect("write text header");
                output.write_all(text.as_bytes()).expect("write text");
                output.flush().expect("flush text");
                continue;
            }
            let text = "fallback";
            writeln!(output, "TEXT {}", text.len()).expect("write fallback header");
            output.write_all(text.as_bytes()).expect("write fallback");
            output.flush().expect("flush fallback");
            continue;
        }
        if let Some((start, end)) = owned {
            assert_eq!((start, end), (0, samples / u32::from(channels)));
            assert_eq!(mode, 4, "owned timed mode must not request captions or full-source decode");
            writeln!(output, "PROGRESS 1 4").expect("write first progress");
            output.flush().expect("flush first progress");
            let deadline = Instant::now() + Duration::from_secs(3);
            while !marker.exists() {
                if Instant::now() >= deadline {
                    eprintln!("timed worker was not released after progress");
                    std::process::exit(3);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            if fail {
                writeln!(output, "ERROR").expect("write failure");
                output.flush().expect("flush failure");
                return;
            }
            writeln!(output, "PROGRESS 2 4").expect("write second progress");
            output.flush().expect("flush second progress");
            let words = if badtiming {
                "0 5\nhello0 5\nhello"
            } else {
                "0:160 5\nhello"
            };
            writeln!(output, "TEXT {}", words.len()).expect("write word header");
            output.write_all(words.as_bytes()).expect("write words");
            output.flush().expect("flush words");
        } else if matches!(mode, 2 | 8 | 16) {
            assert!(
                matches!(mode, 2 | 8 | 16),
                "PCM event mode must be captions, timing or the progress-only request without full-source decode"
            );
            writeln!(output, "PROGRESS 1 4").expect("write first progress");
            output.flush().expect("flush first progress");
            let deadline = Instant::now() + Duration::from_secs(3);
            while !marker.exists() {
                if Instant::now() >= deadline {
                    eprintln!("timed PCM worker was not released after progress");
                    std::process::exit(3);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            if fail {
                writeln!(output, "ERROR").expect("write failure");
                output.flush().expect("flush failure");
                return;
            }
            writeln!(output, "PROGRESS 2 4").expect("write second progress");
            output.flush().expect("flush second progress");
            if mode & 8 != 0 {
                let words = "0:160 5\nhello";
                writeln!(output, "WORDS {}", words.len()).expect("write words header");
                output.write_all(words.as_bytes()).expect("write words");
            }
            let text = "hello";
            writeln!(output, "TEXT {}", text.len()).expect("write text header");
            output.write_all(text.as_bytes()).expect("write text");
            output.flush().expect("flush terminal text");
        } else {
            let text = "fallback";
            writeln!(output, "TEXT {}", text.len()).expect("write fallback header");
            output.write_all(text.as_bytes()).expect("write fallback");
            output.flush().expect("flush fallback");
        }
    }
}
