use crate::retention::{AudioFormat, RetentionPolicy, RetentionWindow};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub const SPEECH_MODEL_IDLE_CHOICES: [Option<u32>; 7] = [
    Some(0), Some(5), Some(20), Some(60), Some(180), Some(1440), None,
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecodeResources {
    pub threads: Option<u16>,
    pub processors: Option<u16>,
}

impl DecodeResources {
    pub const THREAD_COUNTS: [u16; 11] = [0, 1, 2, 3, 4, 6, 8, 12, 16, 24, 32];
    pub const PROCESSOR_COUNTS: [u16; 9] = [0, 1, 2, 3, 4, 5, 6, 7, 8];

    pub fn automatic(&self) -> bool {
        self.threads.is_none() && self.processors.is_none()
    }
}

/// How adjacent timed live windows own boundary words. Desktop's accurate
/// shared-word join is the default; Mobile-style timestamp ownership is an opt-in fast path.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveJoinMode {
    #[default]
    DesktopBoundarySafe,
    MobileTimestamp,
}

impl LiveJoinMode {
    pub const OPTIONS: [Self; 2] = [Self::DesktopBoundarySafe, Self::MobileTimestamp];
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum DiscardKey {
    Off,
    #[default]
    Escape,
    F8,
    F9,
    F10,
    F11,
}

impl DiscardKey {
    pub const OPTIONS: [Self; 6] = [Self::Off, Self::Escape, Self::F8, Self::F9, Self::F10, Self::F11];
}

impl std::fmt::Display for DiscardKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Off => "Off",
            Self::Escape => "Esc",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
        })
    }
}

/// `None` follows the system default for this source kind. An output is never silently replaced by a microphone.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioRoute {
    Input(Option<String>),
    Playback(Option<String>),
}

fn default_text_retention() -> RetentionWindow {
    RetentionWindow::SevenDays
}

fn default_audio_retention() -> RetentionWindow {
    RetentionWindow::OneDay
}

fn default_audio_format() -> AudioFormat {
    AudioFormat::M4aAacLc
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub model: Option<PathBuf>,
    /// An explicit override. Otherwise use the distribution's bundled executable when available.
    pub engine: Option<PathBuf>,
    pub microphone: Option<String>,
    /// Missing mode entries inherit the legacy microphone, except Lecture which defaults to playback.
    pub capture_routes: BTreeMap<String, Vec<AudioRoute>>,
    pub recognition_language: Option<String>,
    pub meeting_speaker_labels: bool,
    pub meeting_one_speaker: bool,
    pub onboarding_complete: bool,
    pub start_cue: bool,
    pub start_cue_file: Option<PathBuf>,
    pub completion_cue: bool,
    pub completion_cue_file: Option<PathBuf>,
    pub auto_hud: bool,
    /// Copy a successful live Dictation or Agentic final even when no paste is requested.
    pub auto_copy: bool,
    /// Copy and paste global-shortcut dictation into the currently focused field.
    pub auto_paste: bool,
    /// Type committed shortcut dictation into the focused field instead of automatically pasting the final.
    pub stream_typing: bool,
    pub background_jobs: u8,
    pub decoder_resources: DecodeResources,
    /// Convert supported timed live speech to mono 16 kHz before submitting overlapping windows.
    pub pre_normalize_live_audio: bool,
    /// Timed live window boundary ownership. Legacy files default to the Desktop boundary-safe join.
    #[serde(default)]
    pub live_join_mode: LiveJoinMode,
    pub discard_key: DiscardKey,
    /// Preserve the original setting name and existing users' transcript opt-out.
    pub keep_history: bool,
    #[serde(default = "default_text_retention")]
    pub text_retention: RetentionWindow,
    /// Missing keep_audio in legacy files stays off so audio remains opt-in; explicit choices are preserved. `Settings::default` is for a fresh workspace.
    #[serde(default)]
    pub keep_audio: bool,
    #[serde(default = "default_audio_retention")]
    pub audio_retention: RetentionWindow,
    #[serde(default = "default_audio_format")]
    pub audio_format: AudioFormat,
    pub import_max_seconds: Option<f64>,
    pub import_max_mb: Option<f64>,
    /// Minutes after the last recognition work. `None` means explicitly keep the model resident. Legacy process-per-call builds wrote an ineffective `idle_unload_minutes` value.
    #[serde(rename = "model_idle_minutes")]
    pub idle_unload_minutes: Option<u32>,
    /// Force a new pass after Stop even when the entire durable input is accounted for by committed live recognition.
    pub final_decode: bool,
    pub vocabulary: Vec<(String, String)>,
    /// None until the user explicitly chooses an existing external notebook or folder.
    pub notes: Option<crate::notes::NotesPreferences>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model: None,
            engine: None,
            microphone: None,
            capture_routes: BTreeMap::new(),
            recognition_language: None,
            meeting_speaker_labels: false,
            meeting_one_speaker: false,
            onboarding_complete: false,
            start_cue: true,
            start_cue_file: None,
            completion_cue: true,
            completion_cue_file: None,
            auto_hud: true,
            auto_copy: true,
            auto_paste: true,
            stream_typing: false,
            background_jobs: 1,
            decoder_resources: DecodeResources::default(),
            pre_normalize_live_audio: false,
            live_join_mode: LiveJoinMode::default(),
            discard_key: DiscardKey::default(),
            keep_history: true,
            text_retention: default_text_retention(),
            keep_audio: true,
            audio_retention: default_audio_retention(),
            audio_format: default_audio_format(),
            import_max_seconds: None,
            import_max_mb: None,
            idle_unload_minutes: Some(20),
            final_decode: false,
            vocabulary: Vec::new(),
            notes: None,
        }
    }
}

impl Settings {
    pub const BACKGROUND_JOB_CHOICES: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    pub fn background_jobs(&self) -> u8 {
        self.background_jobs.clamp(1, 8)
    }

    pub fn decode_resources(&self) -> DecodeResources {
        DecodeResources {
            threads: self.decoder_resources.threads.filter(|value| *value > 0 && DecodeResources::THREAD_COUNTS.contains(value)),
            processors: self.decoder_resources.processors.filter(|value| *value > 0 && DecodeResources::PROCESSOR_COUNTS.contains(value)),
        }
    }

    pub fn speech_model_idle(&self) -> Option<u32> {
        if SPEECH_MODEL_IDLE_CHOICES.contains(&self.idle_unload_minutes) {
            self.idle_unload_minutes
        } else {
            Some(20)
        }
    }

    pub fn speech_engine(&self) -> Option<PathBuf> {
        self.engine.clone().or_else(local_asr::bundled_executable)
    }

    /// The CLI recorder and Notes command create a durable recovery journal. Respect the legacy opt-out before opening a device or creating a pending speech job.
    pub fn require_history(&self) -> io::Result<()> {
        if !self.keep_history {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "History is off. The command-line recorder and speech jobs require durable local storage."));
        }
        Ok(())
    }

    /// All modes use the same retention settings. Obsolete Lecture fields are ignored when reading settings.
    pub fn retention_policy(&self) -> RetentionPolicy {
        RetentionPolicy {
            text: self.keep_history.then_some(self.text_retention),
            audio: self.keep_audio.then_some(self.audio_retention),
            audio_format: self.audio_format,
            import_max_seconds: self.import_max_seconds,
            import_max_mb: self.import_max_mb,
        }
    }

    pub fn load(root: &Path) -> io::Result<Self> {
        match fs::File::open(root.join("settings.json")) {
            Ok(file) => {
                let settings: Self = serde_json::from_reader(file)?;
                settings.retention_policy().validate()?;
                Ok(settings)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, root: &Path) -> io::Result<()> {
        self.save_with_sync_warning(root)?.map_or(Ok(()), Err)
    }

    /// Once the replacement is visible, report a directory sync failure separately from an unpublished write.
    pub fn save_with_sync_warning(&self, root: &Path) -> io::Result<Option<io::Error>> {
        self.publish(root, |directory| {
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            #[cfg(not(unix))]
            let _ = directory;
            Ok(())
        })
    }

    fn publish(
        &self,
        root: &Path,
        sync_directory: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<Option<io::Error>> {
        self.retention_policy().validate()?;
        // Never truncate the only copy of a user's dictionary. Publish the fully written replacement in the same directory, avoiding cross-volume moves.
        let mut next = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer_pretty(next.as_file_mut(), self)?;
        next.write_all(b"\n")?;
        next.as_file().sync_all()?;
        next.persist(root.join("settings.json"))?;
        Ok(sync_directory(root).err())
    }
}

#[cfg(test)]
mod speech_model_idle_tests {
    use super::*;

    #[test]
    fn the_legacy_fixed_immediate_value_does_not_override_the_new_default() {
        let legacy: Settings = serde_json::from_str(r#"{"idle_unload_minutes":0}"#).unwrap();
        assert_eq!(legacy.speech_model_idle(), Some(20));
        for limit in SPEECH_MODEL_IDLE_CHOICES {
            let explicit = Settings { idle_unload_minutes: limit, ..Settings::default() };
            let reopened: Settings = serde_json::from_slice(&serde_json::to_vec(&explicit).unwrap()).unwrap();
            assert_eq!(reopened.speech_model_idle(), limit);
        }
    }

    #[test]
    fn a_saved_idle_choice_survives_relaunch_and_the_default_stays_twenty_minutes() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(Settings::default().speech_model_idle(), Some(20));
        // An external command-line engine cannot honour the timer, but the choice is
        // still persisted so a later bundled resident worker can apply it.
        let chosen = Settings {
            engine: Some("external-crispasr".into()),
            idle_unload_minutes: Some(180),
            ..Settings::default()
        };
        chosen.save(root.path()).unwrap();
        let reopened = Settings::load(root.path()).unwrap();
        assert_eq!(reopened.speech_model_idle(), Some(180));
        assert!(reopened.engine.is_some());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_directory_sync_failure_is_reported_after_the_replacement_is_visible() {
        use super::{Settings, io};
        let root = tempfile::tempdir().unwrap();
        Settings::default().save(root.path()).unwrap();
        let next = Settings {
            vocabulary: vec![("new words".into(), "Replacement".into())],
            ..Settings::default()
        };
        let warning = next.publish(root.path(), |directory| {
            assert_eq!(Settings::load(directory).unwrap().vocabulary, next.vocabulary);
            Err(io::Error::other("injected directory sync failure"))
        }).unwrap().unwrap();
        assert_eq!(warning.to_string(), "injected directory sync failure");
    }

    #[test]
    fn older_workspaces_default_to_original_audio_and_save_an_explicit_opt_in() {
        let legacy: super::Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap()["pre_normalize_live_audio"], false);
        let enabled: super::Settings = serde_json::from_str(r#"{"pre_normalize_live_audio":true}"#).unwrap();
        assert_eq!(serde_json::to_value(enabled).unwrap()["pre_normalize_live_audio"], true);
    }

    use super::*;

    #[test]
    fn automatic_dictation_copy_and_paste_default_on_and_preserve_independent_opt_outs() {
        let root = tempfile::tempdir().unwrap();
        assert!(Settings::load(root.path()).unwrap().auto_paste);
        assert!(Settings::load(root.path()).unwrap().auto_copy);
        let path = root.path().join("settings.json");
        fs::write(&path, br#"{"keep_history":true}"#).unwrap();
        assert!(Settings::load(root.path()).unwrap().auto_paste);
        fs::write(&path, br#"{"auto_paste":false}"#).unwrap();
        let settings = Settings::load(root.path()).unwrap();
        assert!(!settings.auto_paste);
        assert!(settings.auto_copy);
        settings.save(root.path()).unwrap();
        assert!(!Settings::load(root.path()).unwrap().auto_paste);
        fs::write(&path, br#"{"auto_copy":false}"#).unwrap();
        let settings = Settings::load(root.path()).unwrap();
        assert!(!settings.auto_copy && settings.auto_paste);
        settings.save(root.path()).unwrap();
        assert!(!Settings::load(root.path()).unwrap().auto_copy);
    }

    #[test]
    fn live_join_mode_defaults_to_desktop_boundary_safe_and_persists_mobile_style() {
        assert_eq!(
            Settings::default().live_join_mode,
            LiveJoinMode::DesktopBoundarySafe
        );
        let legacy: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.live_join_mode, LiveJoinMode::DesktopBoundarySafe);
        let explicit: Settings =
            serde_json::from_str(r#"{"live_join_mode":"mobile_timestamp"}"#).unwrap();
        assert_eq!(explicit.live_join_mode, LiveJoinMode::MobileTimestamp);
        let root = tempfile::tempdir().unwrap();
        let chosen = Settings {
            live_join_mode: LiveJoinMode::MobileTimestamp,
            ..Default::default()
        };
        chosen.save(root.path()).unwrap();
        assert_eq!(
            Settings::load(root.path()).unwrap().live_join_mode,
            LiveJoinMode::MobileTimestamp
        );
        let desktop: Settings =
            serde_json::from_str(r#"{"live_join_mode":"desktop_boundary_safe"}"#).unwrap();
        assert_eq!(desktop.live_join_mode, LiveJoinMode::DesktopBoundarySafe);
    }

    #[test]
    fn lecture_uses_global_retention_even_with_old_lecture_settings() {
        let root = tempfile::tempdir().unwrap();
        let fresh = Settings::load(root.path()).unwrap();
        assert_eq!(fresh.retention_policy().text, Some(RetentionWindow::SevenDays));
        assert_eq!(fresh.retention_policy().audio, Some(RetentionWindow::OneDay));
        assert_eq!(fresh.retention_policy().audio_format, AudioFormat::M4aAacLc);
        let path = root.path().join("settings.json");
        for (settings, text, audio) in [
            (
                br#"{"keep_history":true,"text_retention":"OneDay","keep_audio":true,"audio_retention":"SevenDays","lecture_keep_transcript":false,"lecture_keep_audio_tracks":false}"#.as_slice(),
                Some(RetentionWindow::OneDay),
                Some(RetentionWindow::SevenDays),
            ),
            (
                br#"{"keep_history":false,"keep_audio":true,"audio_retention":"OneHour","lecture_keep_transcript":true,"lecture_keep_audio_tracks":false}"#,
                None,
                Some(RetentionWindow::OneHour),
            ),
            (
                br#"{"keep_history":true,"keep_audio":false,"lecture_keep_transcript":false,"lecture_keep_audio_tracks":true}"#,
                Some(RetentionWindow::SevenDays),
                None,
            ),
            (
                br#"{"keep_history":false,"keep_audio":false,"lecture_keep_transcript":true,"lecture_keep_audio_tracks":true}"#,
                None,
                None,
            ),
        ] {
            fs::write(&path, settings).unwrap();
            let policy = Settings::load(root.path()).unwrap().retention_policy();
            assert_eq!(policy.text, text);
            assert_eq!(policy.audio, audio);
        }
    }

    #[test]
    fn fresh_workspaces_use_separate_text_and_audio_retention_defaults() {
        let root = tempfile::tempdir().unwrap();
        let policy = Settings::load(root.path()).unwrap().retention_policy();
        assert_eq!(policy.text, Some(RetentionWindow::SevenDays));
        assert_eq!(policy.audio, Some(RetentionWindow::OneDay));
        assert_eq!(policy.audio_format, AudioFormat::M4aAacLc);
    }

    #[test]
    fn existing_history_choices_and_legacy_audio_opt_out_are_preserved() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        fs::write(
            &path,
            br#"{"keep_history":true,"text_retention":"OneHour","keep_audio":false,"audio_retention":"OneDay","audio_format":"Wav"}"#,
        )
        .unwrap();
        let saved = Settings::load(root.path()).unwrap();
        assert_eq!(saved.retention_policy().text, Some(RetentionWindow::OneHour));
        assert_eq!(saved.retention_policy().audio, None);
        assert_eq!(saved.retention_policy().audio_format, AudioFormat::Wav);
        assert_eq!(saved.audio_retention, RetentionWindow::OneDay);

        // Missing retention fields in legacy files now receive the new defaults, while the
        // missing keep_audio opt-in stays off and explicit values above remain untouched.
        fs::write(&path, br#"{"keep_history":true,"keep_audio":true}"#).unwrap();
        let legacy = Settings::load(root.path()).unwrap().retention_policy();
        assert_eq!(legacy.text, Some(RetentionWindow::SevenDays));
        assert_eq!(legacy.audio, Some(RetentionWindow::OneDay));
        assert_eq!(legacy.audio_format, AudioFormat::M4aAacLc);

        fs::write(
            &path,
            br#"{"keep_history":true,"text_retention":"ThirtyDays","keep_audio":true,"audio_retention":"SevenDays","audio_format":"Wav"}"#,
        )
        .unwrap();
        let explicit = Settings::load(root.path()).unwrap().retention_policy();
        assert_eq!(explicit.text, Some(RetentionWindow::ThirtyDays));
        assert_eq!(explicit.audio, Some(RetentionWindow::SevenDays));
        assert_eq!(explicit.audio_format, AudioFormat::Wav);

        fs::write(&path, br#"{"keep_history":false}"#).unwrap();
        let legacy = Settings::load(root.path()).unwrap().retention_policy();
        assert_eq!(legacy.text, None);
        assert_eq!(legacy.audio, None);
    }
}
    #[test]
    fn streaming_typing_is_opt_in_for_new_and_existing_settings() {
        assert!(!Settings::default().stream_typing);
        let legacy: Settings = serde_json::from_str(r#"{"auto_paste":true}"#).unwrap();
        assert!(legacy.auto_paste);
        assert!(!legacy.stream_typing);
        let explicit: Settings = serde_json::from_str(r#"{"auto_paste":false,"stream_typing":true}"#).unwrap();
        assert!(explicit.stream_typing);
        assert!(!explicit.auto_paste);
    }
