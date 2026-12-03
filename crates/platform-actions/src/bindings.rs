use super::Shortcut;
use std::{fmt, io, str::FromStr};

impl Shortcut {
    pub const COUNT: usize = 4;
    pub const ALL: [Self; Self::COUNT] =
        [Self::Record, Self::Notes, Self::Recents, Self::KeyboardControl];

    pub const fn default_chord(self) -> Chord {
        let (modifiers, key) = match self {
            Self::Record => (2, 0x20),
            Self::Notes => (5, 0x78),
            Self::Recents => (5, b'V' as u16),
            Self::KeyboardControl => (5, b'K' as u16),
        };
        Chord { modifiers, key }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Record => "Record or stop",
            Self::Notes => "Record a note",
            Self::Recents => "Transcript history",
            Self::KeyboardControl => "Keyboard control",
        }
    }
}

// Use logical key names rather than the scan code or the physical US-keyboard position supplied by the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub(crate) modifiers: u32,
    pub(crate) key: u16,
}

// The numeric encoding doubles as Win32's virtual key and modifier mask. Keep unsupported layout-specific symbols explicit rather than silently substituting a physical key.
const MODIFIERS: [(&str, u32); 4] = [("Ctrl", 2), ("Alt", 1), ("Shift", 4), ("Meta", 8)];
const NAMED: [(&str, u16); 12] = [
    ("Space", 0x20),
    ("Backspace", 0x08),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("ArrowLeft", 0x25),
    ("ArrowUp", 0x26),
    ("ArrowRight", 0x27),
    ("ArrowDown", 0x28),
    ("Insert", 0x2d),
    ("Delete", 0x2e),
];

impl FromStr for Chord {
    type Err = io::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Use Ctrl, Alt or Meta with A–Z, 0–9, Space or a navigation key, or use F1–F24.",
            )
        };
        let mut parts = value.split('+');
        let name = parts.next_back().ok_or_else(invalid)?;
        let mut modifiers = 0;
        for part in parts {
            let (_, mask) = MODIFIERS
                .iter()
                .find(|(label, _)| part.eq_ignore_ascii_case(label))
                .ok_or_else(invalid)?;
            if modifiers & mask != 0 {
                return Err(invalid());
            }
            modifiers |= mask;
        }
        let key = if let Some((_, vk)) = NAMED
            .iter()
            .find(|(label, _)| name.eq_ignore_ascii_case(label))
        {
            *vk
        } else if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
            u16::from(name.as_bytes()[0].to_ascii_uppercase())
        } else {
            let number = name
                .strip_prefix(['F', 'f'])
                .and_then(|n| n.parse::<u16>().ok())
                .filter(|n| (1..=24).contains(n) && name.len() == if *n < 10 { 2 } else { 3 })
                .ok_or_else(invalid)?;
            0x6f + number
        };
        if modifiers & (1 | 2 | 8) == 0 && !(0x70..=0x87).contains(&key) {
            return Err(invalid());
        }
        Ok(Self { modifiers, key })
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, mask) in MODIFIERS {
            if self.modifiers & mask != 0 {
                write!(f, "{name}+")?;
            }
        }
        if let Some((name, _)) = NAMED.iter().find(|(_, key)| *key == self.key) {
            f.write_str(name)
        } else if (0x70..=0x87).contains(&self.key) {
            write!(f, "F{}", self.key - 0x6f)
        } else {
            write!(f, "{}", char::from(self.key as u8))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bindings([Option<Chord>; Shortcut::COUNT]);

impl Default for Bindings {
    fn default() -> Self {
        Self(Shortcut::ALL.map(|s| Some(s.default_chord())))
    }
}

impl Bindings {
    pub fn get(&self, shortcut: Shortcut) -> Option<Chord> {
        self.0[shortcut as usize]
    }

    pub fn set(&mut self, shortcut: Shortcut, chord: Chord) -> io::Result<()> {
        self.replace(shortcut, Some(chord))
    }

    pub(crate) fn replace(&mut self, shortcut: Shortcut, chord: Option<Chord>) -> io::Result<()> {
        if chord.is_none() && shortcut != Shortcut::KeyboardControl {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "This command requires a shortcut."));
        }
        if let Some(chord) = chord
            && let Some(other) = Shortcut::ALL
            .into_iter()
            .find(|&other| other != shortcut && self.get(other) == Some(chord))
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{chord} is assigned to {}.", other.label()),
            ));
        }
        self.0[shortcut as usize] = chord;
        Ok(())
    }

    /// Migrate legacy preferences without overriding a customized shortcut.
    pub fn new(record: Chord, notes: Chord, recents: Chord) -> io::Result<Self> {
        let preferred = Shortcut::KeyboardControl.default_chord();
        let keyboard_control = (![record, notes, recents].contains(&preferred)).then_some(preferred);
        Self::with_keyboard_control(record, notes, recents, keyboard_control)
    }

    /// Validate the complete saved configuration, including permutations of the defaults.
    pub fn with_keyboard_control(
        record: Chord,
        notes: Chord,
        recents: Chord,
        keyboard_control: Option<Chord>,
    ) -> io::Result<Self> {
        let mut bindings = Self([Some(record), Some(notes), Some(recents), keyboard_control]);
        for shortcut in Shortcut::ALL {
            bindings.replace(shortcut, bindings.get(shortcut))?;
        }
        Ok(bindings)
    }
}
