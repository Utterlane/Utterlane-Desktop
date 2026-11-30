use std::io::{self, Write};
use std::time::Duration;

fn main() {
    // A faulty backend can acknowledge the session and then never consume its next PCM request.
    io::stdout().write_all(b"READY 1\n").unwrap();
    io::stdout().flush().unwrap();
    std::thread::sleep(Duration::from_secs(10));
}
