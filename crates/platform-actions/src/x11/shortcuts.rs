//! Opt-in native X11 shortcuts. The unit tests inject grab denials and XKB maps; they do not contact a display. Runtime qualification still requires a private native server: compete with a second client for a lock variant, change XKB groups, check action delivery and ordinary typing, then stop the worker and reacquire its former grabs.
use crate::{Bindings, Chord, EventSink, Intent, PlatformEvent, Shortcut};
use std::{collections::BTreeSet, io};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xkb::{self, ConnectionExt as _},
        xproto::{self, ConnectionExt as _},
    },
    rust_connection::RustConnection,
};

mod layout;
pub(super) use layout::paste_keys;
use layout::Layout;
#[cfg(target_os = "linux")]
mod worker;
#[cfg(target_os = "linux")]
pub use worker::PlatformActions;

type Failures = Vec<(Shortcut, String)>;
const DEVICE: u16 = 256; // XkbUseCoreKbd

#[derive(Clone, Copy, Debug, Ord, PartialOrd, Eq, PartialEq)]
struct Grab {
    root: u32,
    code: u8,
    mods: u16,
}

trait Grabs {
    fn reserve(&self, grab: Grab) -> io::Result<()>;
    fn release(&self, grab: Grab) -> io::Result<()>;
}

impl Grabs for RustConnection {
    fn reserve(&self, g: Grab) -> io::Result<()> {
        self.grab_key(
            false,
            g.root,
            g.mods.into(),
            g.code,
            xproto::GrabMode::ASYNC,
            xproto::GrabMode::SYNC,
        )
        .map_err(|error| io::Error::new(io::ErrorKind::ConnectionAborted, error))?
        .check()
        .map_err(|error| {
            use x11rb::errors::ReplyError;
            let kind = match &error {
                ReplyError::ConnectionError(_) => io::ErrorKind::ConnectionAborted,
                ReplyError::X11Error(x) if x.error_kind == x11rb::protocol::ErrorKind::Access => {
                    io::ErrorKind::PermissionDenied
                }
                _ => io::ErrorKind::Other,
            };
            io::Error::new(kind, error)
        })
    }
    fn release(&self, g: Grab) -> io::Result<()> {
        self.ungrab_key(g.code, g.root, g.mods.into())
            .map_err(io::Error::other)?
            .check()
            .map_err(io::Error::other)
    }
}

#[derive(Default)]
struct Registry {
    bindings: Bindings,
    active: [BTreeSet<Grab>; Shortcut::COUNT],
}

impl Registry {
    fn replace(
        &mut self,
        server: &impl Grabs,
        command: Shortcut,
        chord: Option<Chord>,
        wanted: BTreeSet<Grab>,
    ) -> io::Result<()> {
        let mut next = self.bindings;
        next.replace(command, chord)?;
        for other in Shortcut::ALL {
            if other != command && !wanted.is_disjoint(&self.active[other as usize]) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} overlaps {} in this layout", command.label(), other.label()),
                ));
            }
        }
        let active = &mut self.active[command as usize];
        let mut acquired = Vec::new();
        for &grab in wanted.difference(active) {
            if let Err(error) = server.reserve(grab) {
                for g in acquired {
                    server
                        .release(g)
                        .map_err(|error| io::Error::new(io::ErrorKind::ConnectionAborted, error))?;
                }
                return Err(io::Error::new(
                    error.kind(),
                    format!("{} could not be registered: {error}", command.label()),
                ));
            }
            acquired.push(grab);
        }
        // No former grab is released until all new keycodes, lock variants and roots have been acknowledged by the server.
        for &g in active.difference(&wanted) {
            server
                .release(g)
                .map_err(|error| io::Error::new(io::ErrorKind::ConnectionAborted, error))?;
        }
        *active = wanted;
        self.bindings = next;
        Ok(())
    }

    fn clear(&mut self, server: &impl Grabs) -> io::Result<()> {
        for set in &mut self.active {
            for &g in set.iter() {
                server.release(g)?;
            }
            set.clear();
        }
        Ok(())
    }

    fn command(&self, g: Grab, event_group: u8, active_group: u8) -> Option<Shortcut> {
        if event_group != active_group {
            return None;
        }
        Shortcut::ALL
            .into_iter()
            .find(|s| self.active[*s as usize].contains(&g))
    }
}

fn action(
    command: Shortcut,
    pointer: impl FnOnce() -> Option<crate::PointerAnchor>,
) -> PlatformEvent {
    match command {
        Shortcut::Record => PlatformEvent::Action(Intent::ToggleRecording),
        Shortcut::Notes => PlatformEvent::Action(Intent::Notes),
        Shortcut::Recents => PlatformEvent::HistoryPicker {
            pointer: pointer(),
        },
        Shortcut::KeyboardControl => PlatformEvent::Action(Intent::KeyboardControl),
    }
}

fn press(
    held: &mut Option<u8>,
    code: u8,
    command: Option<Shortcut>,
) -> (xproto::Allow, Option<Shortcut>) {
    if let Some(command) = command.filter(|_| held.is_none_or(|current| current == code)) {
        let first = held.replace(code).is_none();
        (xproto::Allow::SYNC_KEYBOARD, first.then_some(command))
    } else {
        *held = None;
        (xproto::Allow::REPLAY_KEYBOARD, None)
    }
}

fn release(held: &mut Option<u8>, code: u8) -> xproto::Allow {
    if held.take() == Some(code) {
        xproto::Allow::SYNC_KEYBOARD
    } else {
        xproto::Allow::REPLAY_KEYBOARD
    }
}

fn native_server(name: &str, xwayland_extension: bool) -> bool {
    !xwayland_extension && matches!(name.trim_end(), "Xorg" | "Xvfb")
}

struct Service {
    conn: RustConnection,
    roots: Vec<u32>,
    layout: Layout,
    registry: Registry,
    failures: Failures,
    held: Option<u8>,
    valid_from: [u64; Shortcut::COUNT],
}

impl Service {
    fn open(conn: RustConnection, bindings: Bindings) -> io::Result<Self> {
        let roots = conn.setup().roots.iter().map(|s| s.root).collect();
        let xkb = conn
            .xkb_use_extension(1, 0)
            .map_err(io::Error::other)?
            .reply()
            .map_err(io::Error::other)?;
        if !xkb.supported {
            return Err(io::Error::other("Native XKB is required"));
        }
        let flags = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT
            | xkb::PerClientFlag::LOOKUP_STATE_WHEN_GRABBED
            | xkb::PerClientFlag::GRABS_USE_XKB_STATE;
        let actual = conn
            .xkb_per_client_flags(DEVICE, flags, flags, 0u8.into(), 0u8.into(), 0u8.into())
            .map_err(io::Error::other)?
            .reply()
            .map_err(io::Error::other)?;
        if actual.value & flags != flags {
            return Err(io::Error::other(
                "XKB cannot deliver unambiguous layout and repeat information",
            ));
        }
        let maps = xkb::MapPart::KEY_TYPES
            | xkb::MapPart::KEY_SYMS
            | xkb::MapPart::MODIFIER_MAP
            | xkb::MapPart::VIRTUAL_MODS;
        let details = xkb::SelectEventsAux {
            state_notify: Some(xkb::SelectEventsAuxStateNotify {
                affect_state: xkb::StatePart::GROUP_STATE,
                state_details: xkb::StatePart::GROUP_STATE,
            }),
            ..Default::default()
        };
        conn.xkb_select_events(
            DEVICE,
            0u8.into(),
            xkb::EventType::NEW_KEYBOARD_NOTIFY | xkb::EventType::MAP_NOTIFY,
            maps,
            maps,
            &details,
        )
        .map_err(io::Error::other)?
        .check()
        .map_err(io::Error::other)?;
        let layout = Layout::read(&conn)?;
        let mut service = Self {
            conn,
            roots,
            layout,
            registry: Registry {
                bindings,
                ..Default::default()
            },
            failures: vec![],
            held: None,
            valid_from: [0; Shortcut::COUNT],
        };
        service.register_all()?;
        Ok(service)
    }

    fn rebind(&mut self, command: Shortcut, chord: Option<Chord>) -> io::Result<()> {
        let grabs = chord.map(|chord| self.layout.grabs(chord, &self.roots))
            .transpose()?.unwrap_or_default();
        self.registry.replace(&self.conn, command, chord, grabs)?;
        // Buffered events from an earlier binding or group must not be attributed to a newly registered action. The sequence is extended by x11rb across wire-counter wraparound.
        let barrier = self
            .conn
            .no_operation()
            .map_err(|error| io::Error::new(io::ErrorKind::ConnectionAborted, error))?;
        self.valid_from[command as usize] = barrier.sequence_number();
        barrier
            .check()
            .map_err(|error| io::Error::new(io::ErrorKind::ConnectionAborted, error))?;
        self.failures.retain(|(s, _)| *s != command);
        Ok(())
    }

    fn register_all(&mut self) -> io::Result<()> {
        self.failures.clear();
        for s in Shortcut::ALL {
            if let Err(error) = self.rebind(s, self.registry.bindings.get(s)) {
                if error.kind() == io::ErrorKind::ConnectionAborted {
                    return Err(error);
                }
                self.failures.push((s, error.to_string()));
            }
        }
        Ok(())
    }

    fn reload(&mut self, sink: &EventSink) -> io::Result<()> {
        self.registry.clear(&self.conn)?;
        self.layout = Layout::read(&self.conn)?;
        let previous = self.failures.clone();
        self.register_all()?;
        if previous != self.failures {
            sink.send(PlatformEvent::ShortcutStatus(self.failures.clone()));
        }
        Ok(())
    }

    fn event(&mut self, event: Event, sequence: u64, sink: &EventSink) -> io::Result<()> {
        match event {
            Event::XkbMapNotify(_) | Event::XkbNewKeyboardNotify(_) => self.reload(sink)?,
            Event::XkbStateNotify(e) if u8::from(e.group) != self.layout.group => {
                self.reload(sink)?
            }
            Event::KeyRelease(e) if e.response_type == xproto::KEY_RELEASE_EVENT => {
                let mode = release(&mut self.held, e.detail);
                self.thaw(mode, e.time)?;
            }
            Event::KeyPress(e) if e.response_type == xproto::KEY_PRESS_EVENT => {
                let state = u16::from(e.state);
                let g = Grab {
                    root: e.root,
                    code: e.detail,
                    mods: state & 0xff,
                };
                let command = self
                    .registry
                    .command(g, ((state >> 13) & 3) as u8, self.layout.group)
                    .filter(|s| sequence >= self.valid_from[*s as usize]);
                // The server freezes only this passive activation. If the key no longer matches (or the user typed another key while holding the shortcut), let the server route that original event normally.
                let (mode, fire) = press(&mut self.held, e.detail, command);
                self.thaw(mode, e.time)?;
                if let Some(command) = fire {
                    let event = action(command, || {
                        super::anchor_for(&self.conn, e.root, (e.root_x, e.root_y)).ok()
                    });
                    sink.send(event);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn thaw(&self, mode: xproto::Allow, time: u32) -> io::Result<()> {
        self.conn
            .allow_events(mode, time)
            .map_err(io::Error::other)?
            .check()
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn held_shortcut_fires_once_and_unrelated_input_is_replayed_by_the_server() {
        let mut held = None;
        let record = Some(Shortcut::Record);
        assert_eq!(
            press(&mut held, 20, record),
            (xproto::Allow::SYNC_KEYBOARD, record)
        );
        assert_eq!(
            press(&mut held, 20, record),
            (xproto::Allow::SYNC_KEYBOARD, None)
        );
        assert_eq!(release(&mut held, 20), xproto::Allow::SYNC_KEYBOARD);
        assert_eq!(
            press(&mut held, 20, record),
            (xproto::Allow::SYNC_KEYBOARD, record)
        );
        assert_eq!(release(&mut held, 37), xproto::Allow::REPLAY_KEYBOARD);
        assert_eq!(
            press(&mut held, 20, record),
            (xproto::Allow::SYNC_KEYBOARD, record)
        );
        assert_eq!(
            press(&mut held, 26, None),
            (xproto::Allow::REPLAY_KEYBOARD, None)
        );
        assert_eq!(held, None);
    }

    #[test]
    fn xwayland_and_forwarding_peers_are_refused_even_with_an_x11_session_hint() {
        assert!(native_server("Xorg\n", false));
        assert!(native_server("Xvfb", false));
        for name in ["Xwayland", "ssh", "sshd", "Xephyr", "", "X"] {
            assert!(!native_server(name, false));
        }
        assert!(!native_server("Xorg", true));
    }

    #[derive(Default)]
    struct FakeServer {
        reserved: RefCell<BTreeSet<Grab>>,
        denied: Option<Grab>,
    }

    impl Grabs for FakeServer {
        fn reserve(&self, g: Grab) -> io::Result<()> {
            if self.denied == Some(g) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "BadAccess"));
            }
            assert!(self.reserved.borrow_mut().insert(g));
            Ok(())
        }
        fn release(&self, g: Grab) -> io::Result<()> {
            assert!(self.reserved.borrow_mut().remove(&g));
            Ok(())
        }
    }

    #[test]
    fn failed_rebind_releases_partial_grabs_and_old_binding_still_dispatches() {
        let mut server = FakeServer::default();
        let mut registry = Registry::default();
        let old = Grab {
            root: 1,
            code: 20,
            mods: 4,
        };
        let new = Grab { code: 21, ..old };
        let denied = Grab { root: 2, ..new };
        let before = registry.bindings;
        registry
            .replace(
                &server,
                Shortcut::Record,
                before.get(Shortcut::Record),
                [old].into(),
            )
            .unwrap();
        server.denied = Some(denied);
        let new_chord = "Ctrl+K".parse().unwrap();
        assert!(
            registry
                .replace(&server, Shortcut::Record, Some(new_chord), [new, denied].into())
                .is_err()
        );
        assert_eq!(*server.reserved.borrow(), [old].into());
        assert_eq!(registry.bindings, before);
        assert_eq!(registry.command(old, 1, 1), Some(Shortcut::Record));
        assert_eq!(registry.command(old, 0, 1), None);
        assert_eq!(registry.command(new, 1, 1), None);
        server.denied = None;
        registry
            .replace(&server, Shortcut::Record, Some(new_chord), [new, denied].into())
            .unwrap();
        assert_eq!(registry.command(old, 1, 1), None);
        assert_eq!(registry.command(new, 1, 1), Some(Shortcut::Record));
        registry.clear(&server).unwrap();
        assert!(server.reserved.borrow().is_empty());
    }

    #[test]
    fn events_do_not_claim_a_verified_foreign_text_field() {
        assert_eq!(
            action(Shortcut::Record, || unreachable!()),
            PlatformEvent::Action(Intent::ToggleRecording)
        );
        assert_eq!(
            action(Shortcut::Notes, || unreachable!()),
            PlatformEvent::Action(Intent::Notes)
        );
        assert_eq!(
            action(Shortcut::Recents, || None),
            PlatformEvent::HistoryPicker {
                pointer: None
            }
        );
    }
}
