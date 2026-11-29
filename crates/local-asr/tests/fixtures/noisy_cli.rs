//! Synthetic native child: fill both output pipes before reading stdin to exercise real subprocess backpressure.
use std::{
    env,
    io::{self, Read, Write},
    path::PathBuf,
};

fn main() {
    let args: Vec<_> = env::args_os().collect();
    let index = args.iter().position(|arg| arg == "--model").unwrap();
    let model = PathBuf::from(&args[index + 1]);
    let mut out = io::stdout().lock();
    let mut err = io::stderr().lock();
    if args.iter().any(|arg| arg == "--dry-run-resolve") {
        for _ in 0..64 {
            out.write_all(&[b'p'; 4096]).unwrap();
        }
        writeln!(
            err,
            "backend: parakeet\nstatus: cached/local\npath: {}",
            model.display()
        )
        .unwrap();
        return;
    }
    let role = model.file_stem().unwrap().to_str().unwrap();
    match role {
        "exact" => out.write_all(&[b'x'; 8192]).unwrap(),
        "one-over" => out.write_all(&[b'x'; 8193]).unwrap(),
        _ => {
            for _ in 0..256 {
                out.write_all(&[b'x'; 4096]).unwrap();
                err.write_all(&[b'd'; 4096]).unwrap();
            }
            out.write_all(b"transcript end").unwrap();
            err.write_all(b"diagnostic end").unwrap();
        }
    }
    out.flush().unwrap();
    err.flush().unwrap();
    let mut header = [0; 12];
    io::stdin().read_exact(&mut header).unwrap();
    assert_eq!(&header[..4], b"RIFF");
    let remaining = io::copy(&mut io::stdin().lock(), &mut io::sink()).unwrap();
    assert_eq!(
        remaining + 12,
        u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap())) + 8
    );
    if role == "failed" {
        std::process::exit(17);
    }
}
