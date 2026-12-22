use crate::progress::ProgressBarStyle;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    fmt,
    fs::File,
    io::{self, Write},
    path::Path,
};

// The controller owns settings.json and its in-memory copy. UI choices must never race a controller save or rewrite its vocabulary.
pub(super) const FILE: &str = "ui-preferences.json";
pub(super) const SCALES: [u16; 13] = [50, 55, 60, 70, 80, 90, 100, 120, 150, 175, 200, 250, 300];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl fmt::Display for ThemeChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        })
    }
}

fn serialize_progress_bar_style<S: Serializer>(
    style: &ProgressBarStyle,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(style.wire_name())
}

fn deserialize_progress_bar_style<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<ProgressBarStyle, D::Error> {
    let name = String::deserialize(deserializer)?;
    ProgressBarStyle::from_wire_name(&name)
        .ok_or_else(|| serde::de::Error::unknown_variant(&name, &["barber_pole", "simplified"]))
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct UiSettings {
    pub appearance: ThemeChoice,
    #[serde(
        default,
        serialize_with = "serialize_progress_bar_style",
        deserialize_with = "deserialize_progress_bar_style"
    )]
    pub progress_bar_style: ProgressBarStyle,
    pub hud_percent: u16,
    pub collapse_hud: bool,
    #[serde(skip_serializing_if = "MacHudBars::is_empty")]
    pub mac_hud_bars: MacHudBars,
    // Accept the retired key without including its value in the stale-file comparison.
    #[serde(rename = "animate_hud", deserialize_with = "discard_legacy_motion", skip_serializing)]
    _legacy_animate_hud: (),
    pub open_hud_at_launch: bool,
    pub hourly_reminders: bool,
    pub desktop_reminders: bool,
    pub automatic_update_checks: bool,
    pub native_update_notifications: bool,
    #[serde(with = "hotkeys")]
    pub bindings: platform_actions::Bindings,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            appearance: ThemeChoice::System,
            progress_bar_style: ProgressBarStyle::BarberPole,
            hud_percent: 100,
            collapse_hud: true,
            mac_hud_bars: MacHudBars::default(),
            _legacy_animate_hud: (),
            open_hud_at_launch: true,
            hourly_reminders: true,
            desktop_reminders: false,
            automatic_update_checks: true,
            native_update_notifications: true,
            bindings: platform_actions::Bindings::default(),
        }
    }
}

// Keep the sizing data when reading/writing this preferences file on another desktop OS,
// but leave the key absent on installs that have never changed an AppKit HUD's size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "lowercase")]
pub(super) struct MacHudBars {
    #[serde(skip_serializing_if = "Option::is_none")]
    dictation: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    meeting: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lecture: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agentic: Option<[f64; 2]>,
}

impl MacHudBars {
    fn is_empty(&self) -> bool { *self == Self::default() }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn slot(&mut self, mode: &str) -> Option<&mut Option<[f64; 2]>> {
        Some(match mode {
            "Dictation" => &mut self.dictation,
            "Notes" => &mut self.notes,
            "Meeting" => &mut self.meeting,
            "Lecture" => &mut self.lecture,
            "Agentic" => &mut self.agentic,
            _ => return None,
        })
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn valid([width, height]: [f64; 2]) -> bool {
        width.is_finite() && height.is_finite() && width >= 260. && height >= 40.
    }
}

fn discard_legacy_motion<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<(), D::Error> {
    bool::deserialize(reader).map(drop)
}

// Persist logical chord spellings, not platform virtual-key codes. Parse the complete set together so valid permutations of the defaults round-trip.
mod hotkeys {
    use platform_actions::{Bindings, Shortcut};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bindings: &Bindings, writer: S) -> Result<S::Ok, S::Error> {
        Shortcut::ALL
            .map(|s| bindings.get(s).map(|chord| chord.to_string()))
            .serialize(writer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(reader: D) -> Result<Bindings, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum SavedBindings {
            Current(String, String, String, Option<String>),
            Legacy(String, String, String),
        }
        let chord = |value: String| value.parse().map_err(D::Error::custom);
        match SavedBindings::deserialize(reader)? {
            SavedBindings::Current(record, notes, recents, keyboard_control) => {
                Bindings::with_keyboard_control(
                    chord(record)?,
                    chord(notes)?,
                    chord(recents)?,
                    keyboard_control.map(chord).transpose()?,
                )
            }
            SavedBindings::Legacy(record, notes, recents) => {
                Bindings::new(chord(record)?, chord(notes)?, chord(recents)?)
            }
        }
        .map_err(D::Error::custom)
    }
}

impl UiSettings {
    pub fn read(root: &Path) -> io::Result<Option<Self>> {
        let file = match File::open(root.join(FILE)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let settings: Self = serde_json::from_reader(file).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Cannot read {FILE}: {e}"),
            )
        })?;
        if !SCALES.contains(&settings.hud_percent) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported HUD scale in UI preferences.",
            ));
        }
        Ok(Some(settings))
    }

    /// Err means the new preferences were not published. Once renamed, a directory sync warning cannot undo publication or justify rolling back a registered shortcut.
    pub fn save(self, root: &Path, previous: Option<Self>) -> io::Result<Option<io::Error>> {
        // AppData provides the workspace's single-writer lock. Re-read before replacement: a fallback Default after a failed load must never destroy the original.
        if Self::read(root)? != previous {
            return Err(io::Error::other(
                "UI preferences changed on disk. Reopen the workspace before saving.",
            ));
        }
        let mut temp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer_pretty(temp.as_file_mut(), &self)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        if previous.is_some() {
            temp.persist(root.join(FILE))?;
        } else {
            temp.persist_noclobber(root.join(FILE))?;
        }
        #[cfg(unix)]
        let warning = File::open(root)
            .and_then(|directory| directory.sync_all())
            .err();
        #[cfg(not(unix))]
        let warning = None;
        Ok(warning)
    }
}
