//! Synthetic codec and recognizer for testing job recovery without FFmpeg or a speech model.
use std::{
    env, fs,
    io::{self, Read, Write},
    path::Path,
    process,
};

fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args[0] == "probe" {
        return;
    }
    if args[0] == "decode" {
        let exe = env::current_exe().unwrap();
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        if exe.with_file_name("change-codec-pcm").exists() {
            let mut first = [0; 2];
            input.read_exact(&mut first).unwrap();
            output.write_all(&3000_i16.to_le_bytes()).unwrap();
        }
        io::copy(&mut input, &mut output).unwrap();
        output.flush().unwrap();
        if exe.with_file_name("fail-codec-eof").exists() {
            process::exit(5);
        }
        return;
    }
    let model = Path::new(&args[args.iter().position(|arg| arg == "--model").unwrap() + 1]);
    if args.iter().any(|arg| arg == "--dry-run-resolve") {
        eprintln!(
            "backend: parakeet\nstatus: cached/local\npath: {}",
            model.display()
        );
        return;
    }
    let mut wav = Vec::new();
    io::stdin().read_to_end(&mut wav).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    let pcm = &wav[44..];
    let first = i16::from_le_bytes(pcm[..2].try_into().unwrap());
    let last = i16::from_le_bytes(pcm[pcm.len() - 2..].try_into().unwrap());
    let folder = model.parent().unwrap();
    let mut trace = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("recognitions"))
        .unwrap();
    writeln!(trace, "{}:{first}:{last}", pcm.len() / 2).unwrap();
    if first == 2000 && folder.join("fail-tail").exists() {
        process::exit(6);
    }
    println!("words from {first} through {last}");
}
