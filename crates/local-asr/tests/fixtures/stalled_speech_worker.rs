use std::io::{self, Write};
use std::time::Duration;

fn main() {
    // A faulty backend can acknowledge the session and then never consume its next PCM request.
    use std::io::Read;
    io::stdout().write_all(b"READY 1\n").unwrap();
    io::stdout().flush().unwrap();
    let mut started = [0; 1];
    io::stdin().read_exact(&mut started).unwrap();
    io::stdout().write_all(b"PROGRESS 1 2\n").unwrap();
    io::stdout().flush().unwrap();
    std::thread::sleep(Duration::from_secs(10));
}
