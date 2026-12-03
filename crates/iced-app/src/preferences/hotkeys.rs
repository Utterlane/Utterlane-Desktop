use super::*;
use iced::keyboard::{Key, Modifiers, key::Named};

fn conflicts_with_discard(chord: Chord, key: utterlane_desktop::settings::DiscardKey) -> bool {
    key.to_string().parse::<Chord>().is_ok_and(|discard| discard == chord)
}

#[derive(Clone, Copy)]
pub(super) struct Edit {
    pub shortcut: Shortcut,
    pub chord: Option<Chord>,
}

impl Preferences {
    pub fn bindings(&self) -> Bindings {
        self.saved.unwrap_or_default().bindings
    }

    /// The host enables editing only where it actually runs the rebind-capable platform listener.
    pub fn set_rebinding_available(&mut self, available: bool) {
        self.rebinding_available = available;
        if !available {
            self.cancel_hotkey();
        }
    }

    /// Forward non-repeat KeyPressed (logical key + modifiers) only for the Settings window while capturing. The host's Escape handler should try cancel_hotkey before closing.
    pub fn recording_hotkey(&self) -> bool {
        self.section == Section::Hotkeys && self.hotkey.is_some_and(|edit| edit.chord.is_none())
    }

    pub fn cancel_hotkey(&mut self) -> bool {
        let editing = self.hotkey.take().is_some();
        if editing {
            self.error = None;
        }
        editing
    }

    pub(super) fn start_edit(&mut self, shortcut: Shortcut, default: bool) -> io::Result<()> {
        if !self.rebinding_available {
            return Err(invalid(
                "Shortcut registration is unavailable in this session.",
            ));
        }
        self.show(Section::Hotkeys);
        self.hotkey = Some(Edit {
            shortcut,
            chord: None,
        });
        if default {
            self.capture_chord(shortcut.default_chord())?;
        }
        Ok(())
    }

    pub(super) fn capture_key(&mut self, key: Key, modifiers: Modifiers) -> io::Result<()> {
        if !self.recording_hotkey() {
            return Ok(());
        }
        let name = match key.as_ref() {
            Key::Named(Named::Escape) => {
                self.cancel_hotkey();
                return Ok(());
            }
            // Let keyboard-only users reach Cancel. Modifier-only presses are normal while entering a chord.
            Key::Named(
                Named::Tab
                | Named::Control
                | Named::Alt
                | Named::Shift
                | Named::Meta
                | Named::Super,
            ) => return Ok(()),
            Key::Named(named) => format!("{named:?}"),
            Key::Character(" ") => "Space".into(),
            Key::Character(c) => c.to_owned(),
            _ => {
                return Err(invalid(
                    "This logical key is unavailable for global shortcuts.",
                ));
            }
        };
        let mut chord = String::new();
        for (held, label) in [
            (modifiers.control(), "Ctrl+"),
            (modifiers.alt(), "Alt+"),
            (modifiers.shift(), "Shift+"),
            (modifiers.logo(), "Meta+"),
        ] {
            if held {
                chord.push_str(label);
            }
        }
        chord.push_str(&name);
        self.capture_chord(chord.parse()?)
    }

    pub(super) fn capture_chord(&mut self, chord: Chord) -> io::Result<()> {
        let Some(edit) = self.hotkey else {
            return Ok(());
        };
        self.bindings().set(edit.shortcut, chord)?;
        if conflicts_with_discard(chord, self.configured_discard_key()) {
            return Err(invalid("This key is already assigned to double-press recording discard."));
        }
        self.hotkey = Some(Edit {
            chord: Some(chord),
            ..edit
        });
        Ok(())
    }

    /// Call on Effect::Rebind with `|s, c| platform.rebind(s, c)`. A failed OS registration leaves disk alone; a failed disk save invokes the same callback with the previous binding. Neither failure discards the edit.
    pub fn commit_rebind(
        &mut self,
        shortcut: Shortcut,
        chord: Chord,
        root: &Path,
        mut register: impl FnMut(Shortcut, Option<Chord>) -> io::Result<()>,
    ) -> io::Result<()> {
        let result = (|| {
            if !self.rebinding_available
                || !self
                    .hotkey
                    .is_some_and(|e| e.shortcut == shortcut && e.chord == Some(chord))
            {
                return Err(invalid(
                    "Shortcut selection changed. Review the current binding.",
                ));
            }
            let mut next = self.saved.unwrap_or_default();
            let previous = next.bindings.get(shortcut);
            next.bindings.set(shortcut, chord)?;
            if conflicts_with_discard(chord, self.configured_discard_key()) {
                return Err(invalid("This key is already assigned to double-press recording discard."));
            }
            // Check before touching the OS as well as before publishing. An unreadable or stale preferences file must not induce needless system changes.
            if UiSettings::read(root)? != self.saved {
                return Err(invalid(
                    "UI preferences changed on disk. Reopen the workspace before saving.",
                ));
            }
            register(shortcut, Some(chord))?;
            let warning = match next.save(root, self.saved) {
                Ok(warning) => warning,
                Err(save_error) => {
                    if let Err(rollback_error) = register(shortcut, previous) {
                        self.shortcut_status =
                            format!("{}: current OS binding is unconfirmed.", shortcut.label());
                        return Err(io::Error::other(format!(
                            "Could not save {chord}: {save_error}. Could not restore the previous binding: {rollback_error}."
                        )));
                    }
                    return Err(save_error);
                }
            };
            self.saved = Some(next);
            self.report_sync_warning(warning);
            if let Some(draft) = self.ui_draft.as_mut() {
                draft.bindings = next.bindings;
            }
            self.hotkey = None;
            Ok(())
        })();
        self.error = result.as_ref().err().map(ToString::to_string);
        result
    }
}
