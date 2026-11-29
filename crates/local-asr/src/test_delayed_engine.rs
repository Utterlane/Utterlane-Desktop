//! Standalone native executable compiled only by shutdown tests. Holds a locked witness until the OS closes its handles at process exit.
use std::{
    env,
    fs::{self, File},
    io::Write,
    path::Path,
    thread,
    time::Duration,
};

fn main() {
    let args: Vec<_> = env::args_os().collect();
    let model = Path::new(&args[args.iter().position(|s| s == "--model").unwrap() + 1]);
    if args.iter().any(|s| s == "--dry-run-resolve") && model.file_stem().unwrap() != "probe" {
        eprintln!(
            "backend: parakeet\nstatus: cached/local\npath: {}",
            model.display()
        );
        return;
    }
    if model.with_extension("allow").exists() {
        println!("synthetic recovery");
        return;
    }
    let mut witness = File::options()
        .create_new(true)
        .write(true)
        .open(model.with_extension("lock"))
        .unwrap();
    witness.lock().unwrap();
    writeln!(witness, "{}", std::process::id()).unwrap();
    // The ready marker cannot precede the lock. Never read stdin: the PCM writer can block even before reaching its original child.wait().
    fs::write(model.with_extension("ready"), b"ready").unwrap();
    thread::sleep(Duration::from_secs(12));
    fs::write(model.with_extension("finished"), b"natural exit").unwrap();
    println!("synthetic result");
}
