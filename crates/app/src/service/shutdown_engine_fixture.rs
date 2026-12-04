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
    let parent = File::options()
        .read(true)
        .write(true)
        .open(model.with_file_name("fixture-owner.lock"))
        .unwrap();
    let mut witness = File::options()
        .create_new(true)
        .write(true)
        .open(model.with_extension("lock"))
        .unwrap();
    witness.lock().unwrap();
    writeln!(witness, "{}", std::process::id()).unwrap();
    // The ready marker cannot precede the lock. Never read stdin: the PCM writer can block even before reaching its original child.wait().
    fs::write(model.with_extension("ready"), b"ready").unwrap();
    // The test owns this lock for its whole scenario. A slow test cannot let the child finish before Quit; if the test goes away, the helper can exit on its own.
    loop {
        match parent.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(25)),
            Err(error) => panic!("checking the test owner lock: {error}"),
        }
    }
    let _ = fs::write(model.with_extension("finished"), b"fixture owner exited");
}
