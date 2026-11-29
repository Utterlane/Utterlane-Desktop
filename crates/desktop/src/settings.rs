use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub model: Option<PathBuf>,
    pub engine: Option<PathBuf>,
    pub microphone: Option<String>,
    pub onboarding_complete: bool,
    pub start_cue: bool,
    pub auto_hud: bool,
    pub keep_history: bool,
    pub idle_unload_minutes: Option<u32>,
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
            onboarding_complete: false,
            start_cue: true,
            auto_hud: true,
            keep_history: true,
            idle_unload_minutes: Some(20),
            final_decode: false,
            vocabulary: Vec::new(),
            notes: None,
        }
    }
}

impl Settings {
    pub fn require_history(&self) -> io::Result<()> {
        if !self.keep_history {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "History is off. Recording and transcription require durable local storage in this build.",
            ));
        }
        Ok(())
    }

    pub fn load(root: &Path) -> io::Result<Self> {
        match fs::File::open(root.join("settings.json")) {
            Ok(file) => Ok(serde_json::from_reader(file)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, root: &Path) -> io::Result<()> {
        // Never truncate the only copy of a user's dictionary. Publish the fully
        // written replacement in the same directory, avoiding cross-volume moves.
        let mut next = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer_pretty(next.as_file_mut(), self)?;
        next.write_all(b"\n")?;
        next.as_file().sync_all()?;
        next.persist(root.join("settings.json"))?;
        #[cfg(unix)]
        fs::File::open(root)?.sync_all()?;
        Ok(())
    }
}
