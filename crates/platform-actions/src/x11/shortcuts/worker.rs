use super::*;
use crate::{Availability, Options};
use rustix::event::{PollFd, PollFlags, poll};
use std::{
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, JoinHandle},
};

struct Edit {
    command: Shortcut,
    chord: Chord,
    result: Sender<io::Result<Failures>>,
}
struct Worker {
    tx: Sender<Edit>,
    wake: UnixStream,
    thread: JoinHandle<io::Result<()>>,
}

pub struct PlatformActions {
    pub availability: Availability,
    worker: Option<Worker>,
}

impl PlatformActions {
    pub fn start(options: Options, sender: Sender<Intent>) -> io::Result<Self> {
        Self::launch(options, Bindings::default(), EventSink::Legacy(sender))
    }
    pub fn start_with_bindings(
        options: Options,
        bindings: Bindings,
        sender: Sender<PlatformEvent>,
    ) -> io::Result<Self> {
        Self::launch(options, bindings, EventSink::Contextual(sender))
    }
    fn launch(options: Options, bindings: Bindings, sink: EventSink) -> io::Result<Self> {
        if !options.shortcuts {
            return Ok(Self {
                availability: Availability::default(),
                worker: None,
            });
        }
        let display = super::super::display()?;
        // Explicit Unix transport prevents x11rb's normal fallback to TCP. The peer PID is supplied by the kernel; do not trust DISPLAY alone when Xwayland lacks the identifying extension.
        let (conn, _) =
            RustConnection::connect(Some(&format!("unix/{display}"))).map_err(io::Error::other)?;
        let peer = rustix::net::sockopt::socket_peercred(conn.stream())?;
        let name = std::fs::read_to_string(format!("/proc/{}/comm", peer.pid.as_raw_nonzero()))?;
        let xwayland = conn
            .query_extension(b"XWAYLAND")
            .map_err(io::Error::other)?
            .reply()
            .map_err(io::Error::other)?
            .present;
        if !native_server(&name, xwayland) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "A local native X11 server is required; Xwayland and forwarded displays cannot provide desktop-wide shortcuts",
            ));
        }
        let mut service = Service::open(conn, bindings)?;
        let availability = Availability {
            shortcut_failures: service.failures.clone(),
            tray_available: false,
        };
        let (wake, reader) = UnixStream::pair()?;
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("x11-shortcuts".into())
            .spawn(move || {
                let result = run(&mut service, reader, rx, &sink);
                // The worker is the sole owner of this dedicated X connection. Closing it releases every passive/active grab, including after protocol failures.
                drop(service);
                if let Err(error) = &result {
                    sink.send(PlatformEvent::ShortcutStatus(
                        Shortcut::ALL
                            .map(|s| (s, format!("X11 shortcut service stopped: {error}")))
                            .to_vec(),
                    ));
                }
                result
            })?;
        Ok(Self {
            availability,
            worker: Some(Worker { tx, wake, thread }),
        })
    }

    pub fn rebind(&mut self, command: Shortcut, chord: Chord) -> io::Result<()> {
        let worker = self.worker.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "Global shortcuts are disabled")
        })?;
        let (result, response) = mpsc::channel();
        worker
            .tx
            .send(Edit {
                command,
                chord,
                result,
            })
            .map_err(|_| io::Error::other("X11 shortcut service stopped"))?;
        worker.wake.write_all(&[1])?;
        self.availability.shortcut_failures = response
            .recv()
            .map_err(|_| io::Error::other("X11 shortcut service stopped"))??;
        Ok(())
    }
    fn finish(&mut self) -> io::Result<()> {
        if let Some(worker) = self.worker.take() {
            let _ = worker.wake.shutdown(Shutdown::Write);
            drop(worker.tx);
            worker
                .thread
                .join()
                .map_err(|_| io::Error::other("X11 shortcut worker panicked"))??;
        }
        Ok(())
    }
    pub fn stop(mut self) -> io::Result<()> {
        self.finish()
    }
}

impl Drop for PlatformActions {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn run(
    service: &mut Service,
    mut wake: UnixStream,
    commands: Receiver<Edit>,
    sink: &EventSink,
) -> io::Result<()> {
    loop {
        // Replies to checked requests may already have queued other X events; drain them before sleeping on the socket.
        for _ in 0..32 {
            let Some((event, sequence)) = service
                .conn
                .poll_for_event_with_sequence()
                .map_err(io::Error::other)?
            else {
                break;
            };
            service.event(event, sequence, sink)?;
        }
        match commands.try_recv() {
            Ok(edit) => {
                let result = service
                    .rebind(edit.command, edit.chord)
                    .map(|_| service.failures.clone());
                let fatal = result
                    .as_ref()
                    .is_err_and(|err| err.kind() == io::ErrorKind::ConnectionAborted);
                let _ = edit.result.send(result);
                if fatal {
                    return Err(io::Error::other("X11 could not confirm shortcut rollback"));
                }
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if let Some((event, sequence)) = service
            .conn
            .poll_for_event_with_sequence()
            .map_err(io::Error::other)?
        {
            service.event(event, sequence, sink)?;
            continue;
        }
        let mut fds = [
            PollFd::new(service.conn.stream(), PollFlags::IN),
            PollFd::new(&wake, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        if !fds[1].revents().is_empty() && wake.read(&mut [0u8; 64])? == 0 {
            return Ok(());
        }
    }
}
