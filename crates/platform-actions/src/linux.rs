use crate::{
    Availability, Bindings, Chord, EventSink, Intent, Options, PlatformEvent, Shortcut,
    linux_portal, x11,
};
use std::{io, sync::mpsc::Sender};

/// Tray and shortcut registrations have independent connections and lifetimes. Neither a missing watcher nor an unanswered portal prompt blocks the workspace.
pub struct PlatformActions {
    pub availability: Availability,
    x11: Option<x11::PlatformActions>,
    _portal: Option<linux_portal::Worker>,
    _tray: Option<linux_portal::Worker>,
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
        let ssh = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
            .iter()
            .any(|key| std::env::var_os(key).is_some());
        let wayland = std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|s| s.eq_ignore_ascii_case("wayland"))
            || std::env::var_os("WAYLAND_DISPLAY").is_some();
        let mut availability = Availability::default();
        let mut native = None;
        let mut portal = None;
        if options.shortcuts {
            let status = if ssh {
                Some("Global shortcuts are disabled over SSH".into())
            } else if wayland {
                match linux_portal::Worker::start(bindings, sink.clone(), false) {
                    Ok(worker) => {
                        portal = Some(worker);
                        Some("Awaiting desktop portal shortcut confirmation".into())
                    }
                    Err(e) => Some(e.to_string()),
                }
            } else {
                match x11::PlatformActions::launch(options, bindings, sink.clone()) {
                    Ok(worker) => {
                        availability.shortcut_failures =
                            worker.availability.shortcut_failures.clone();
                        native = Some(worker);
                        None
                    }
                    Err(e) => Some(e.to_string()),
                }
            };
            if let Some(reason) = status {
                availability.shortcut_failures =
                    Shortcut::ALL.map(|s| (s, reason.clone())).to_vec();
            }
        }
        let tray = if options.tray && !ssh && (wayland || x11::display().is_ok()) {
            linux_portal::Worker::start(bindings, sink, true).ok()
        } else {
            None
        };
        Ok(Self {
            availability,
            x11: native,
            _portal: portal,
            _tray: tray,
        })
    }
    pub fn rebind(&mut self, cmd: Shortcut, chord: Option<Chord>) -> io::Result<()> {
        if let Some(worker) = &mut self.x11 {
            worker.rebind(cmd, chord)?;
            self.availability.shortcut_failures = worker.availability.shortcut_failures.clone();
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "No editable native registration. On Wayland change shortcuts through the desktop's global shortcut settings.",
            ))
        }
    }
    pub fn stop(mut self) -> io::Result<()> {
        self.x11.take().map_or(Ok(()), |worker| worker.stop())
    }
}
