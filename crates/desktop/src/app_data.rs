use std::{
    env,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

pub struct AppData {
    pub root: PathBuf,
    _instance: File,
}

impl AppData {
    pub fn default_location() -> io::Result<PathBuf> {
        #[cfg(target_os = "windows")]
        let parent = env::var_os("LOCALAPPDATA").map(PathBuf::from);
        #[cfg(target_os = "macos")]
        let parent =
            env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let parent = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
        let parent = parent.filter(|p| p.is_absolute()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "No per-user data directory is available",
            )
        })?;
        Ok(parent.join("Utterlane Desktop"))
    }

    pub fn open(root: &Path) -> io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(root)?;
        let instance = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("workspace.lock"))?;
        // OS releases the lock on abrupt process exit. Do not use a PID or a
        // stale timestamp as permission to recover another writer's recording.
        instance.try_lock()?;
        Ok(Self {
            root: root.canonicalize()?,
            _instance: instance,
        })
    }
}
