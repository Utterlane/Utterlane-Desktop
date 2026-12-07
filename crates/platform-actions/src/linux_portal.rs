//! GlobalShortcuts uses a long-lived session-bus connection. A successful method return only identifies a request; the subsequent Response signal carries the user's decision.
use crate::{Bindings, Chord, Intent, PlatformEvent, Shortcut};
#[cfg(target_os = "linux")]
use {crate::EventSink, std::io};

const COMMANDS: [(&str, Shortcut); Shortcut::COUNT] = [
    ("record", Shortcut::Record),
    ("notes", Shortcut::Notes),
    ("recents", Shortcut::Recents),
    ("keyboard-control", Shortcut::KeyboardControl),
];

/// Static StatusNotifierItem menu generation, shared with the device-independent tests.
mod menu;

fn trigger(chord: Chord) -> String {
    let key = chord.to_string();
    let key = key.rsplit('+').next().unwrap_or("");
    let keysym = match key {
        "Space" => "space",
        "Backspace" => "BackSpace",
        "PageUp" => "Prior",
        "PageDown" => "Next",
        "ArrowLeft" => "Left",
        "ArrowRight" => "Right",
        "ArrowDown" => "Down",
        "ArrowUp" => "Up",
        _ => key,
    };
    let mut parts = Vec::new();
    for (bit, name) in [(2, "CTRL"), (1, "ALT"), (4, "SHIFT"), (8, "LOGO")] {
        if chord.modifiers & bit != 0 {
            parts.push(name);
        }
    }
    parts.push(keysym);
    parts.join("+")
}

struct Grants {
    session: String,
    bindings: Bindings,
    approved: [bool; Shortcut::COUNT],
    held: [bool; Shortcut::COUNT],
}

impl Grants {
    fn new(session: String, bindings: Bindings) -> Self {
        Self {
            session,
            bindings,
            approved: [false; Shortcut::COUNT],
            held: [false; Shortcut::COUNT],
        }
    }

    fn update(&mut self, rows: &[(String, String)]) -> Vec<(Shortcut, String)> {
        let mut failures = Vec::new();
        for (id, command) in COMMANDS {
            let Some(chord) = self.bindings.get(command) else { continue };
            let mut responses = rows.iter().filter(|(key, _)| key == id);
            let description = responses.next().map(|(_, value)| value.as_str());
            // trigger_description is free-form/localized. Never present a suggested key as registered on the basis of an ID alone.
            let matched = description.is_some_and(|text| description_matches(text, chord))
                && responses.next().is_none();
            self.approved[command as usize] = matched;
            if !matched {
                self.held[command as usize] = false;
                failures.push((command, format!("The desktop portal did not confirm {chord}; review the shortcut in desktop settings.")));
            }
        }
        failures
    }

    fn activation(&mut self, session: &str, id: &str, down: bool) -> Option<PlatformEvent> {
        let (_, cmd) = COMMANDS.iter().find(|(key, _)| *key == id)?;
        let index = *cmd as usize;
        if session != self.session
            || !self.approved[index]
            || std::mem::replace(&mut self.held[index], down)
            || !down
        {
            return None;
        }
        Some(match cmd {
            Shortcut::Record => PlatformEvent::Action(Intent::ToggleRecording),
            Shortcut::Notes => PlatformEvent::Action(Intent::Notes),
            Shortcut::Recents => PlatformEvent::HistoryPicker {
                pointer: None,
            },
            Shortcut::KeyboardControl => PlatformEvent::Action(Intent::KeyboardControl),
        })
    }
}

fn description_matches(text: &str, chord: Chord) -> bool {
    if text.eq_ignore_ascii_case(&trigger(chord)) {
        return true;
    }
    let description = text
        .split('+')
        .map(|s| match s.trim() {
            "Super" | "Logo" => "Meta",
            "Control" => "Ctrl",
            other => other,
        })
        .collect::<Vec<_>>()
        .join("+");
    description
        .parse::<Chord>()
        .is_ok_and(|parsed| parsed == chord)
}

fn local_session(address: &str) -> bool {
    // Do not permit autolaunch, remote transports, or fallback address lists.
    !address.contains(';')
        && (address.starts_with("unix:path=/") || address.starts_with("unix:abstract="))
}

fn accepted_response(code: u32) -> std::io::Result<()> {
    match code {
        0 => Ok(()),
        1 => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Desktop shortcut request was cancelled",
        )),
        2 => Err(std::io::Error::other(
            "Desktop portal rejected the shortcut request",
        )),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Unknown desktop portal response code",
        )),
    }
}

fn tray_registered<'a>(host: bool, ours: &str, mut items: impl Iterator<Item = &'a str>) -> bool {
    host && items.any(|item| item == ours)
}

#[cfg(target_os = "linux")]
mod gio;
#[cfg(target_os = "linux")]
pub(crate) use gio::gnome;
#[cfg(target_os = "linux")]
pub(crate) use gio::Worker;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirmed_current_session_grants_dispatch_once() {
        let mut state = Grants::new("/session/a".into(), Bindings::default());
        assert!(state.activation("/session/a", "record", true).is_none());
        let mut rows = vec![
            ("record".into(), "Ctrl+Space".into()),
            ("notes".into(), "Super+N".into()),
            ("keyboard-control".into(), "Alt+Shift+K".into()),
        ];
        assert_eq!(state.update(&rows).len(), 2);
        assert!(state.activation("/session/b", "record", true).is_none());
        assert!(state.activation("/session/a", "notes", true).is_none());
        assert_eq!(
            state.activation("/session/a", "keyboard-control", true),
            Some(PlatformEvent::Action(Intent::KeyboardControl))
        );
        assert_eq!(
            state.activation("/session/a", "record", true),
            Some(PlatformEvent::Action(Intent::ToggleRecording))
        );
        assert!(state.activation("/session/a", "record", true).is_none());
        assert!(state.activation("/session/a", "record", false).is_none());
        assert!(state.activation("/session/a", "record", true).is_some());
        rows.push(rows[0].clone());
        assert_eq!(state.update(&rows).len(), 3);
        assert!(state.activation("/session/a", "record", true).is_none());
    }

    #[test]
    fn portal_names_are_not_physical_keycodes_and_local_bus_has_no_tcp_fallback() {
        assert_eq!(
            trigger("Ctrl+Meta+ArrowLeft".parse().unwrap()),
            "CTRL+LOGO+Left"
        );
        assert!(local_session("unix:path=/run/user/1000/bus"));
        assert!(!local_session("unix:path=/tmp/bus;tcp:host=test"));
        assert!(!local_session("autolaunch:"));
    }

    #[test]
    fn request_denial_and_watcher_loss_leave_controls_unavailable() {
        assert!(accepted_response(0).is_ok());
        for code in [1, 2, 3, u32::MAX] {
            assert!(accepted_response(code).is_err());
        }
        let ours = ":1.8/StatusNotifierItem";
        assert!(!tray_registered(
            true,
            ours,
            [":1.9/StatusNotifierItem"].into_iter()
        ));
        assert!(!tray_registered(false, ours, [ours].into_iter()));
        assert!(tray_registered(true, ours, [ours].into_iter()));
    }
}
