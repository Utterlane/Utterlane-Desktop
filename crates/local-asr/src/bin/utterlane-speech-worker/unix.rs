use std::{
    ffi::{CStr, CString, c_void},
    fs::File,
    io,
    os::{fd::FromRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    ptr::NonNull,
};

pub(super) fn protocol_output() -> io::Result<File> {
    // Keep an independent protocol descriptor before any dependency can write to stdout.
    unsafe {
        let fd = libc::fcntl(libc::STDOUT_FILENO, libc::F_DUPFD_CLOEXEC, 3);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let output = File::from_raw_fd(fd);
        if libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(output)
    }
}

pub(super) fn checked_path(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected an absolute local path"));
    }
    let path = path.canonicalize()?;
    if !path.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected a regular file"));
    }
    Ok(path)
}

pub(super) fn open_model(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub(super) struct Library(NonNull<c_void>);

impl Library {
    pub(super) fn load(path: &Path) -> io::Result<Self> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        // The parent selected an absolute path in its bundle; dependencies resolve via the native library's loader paths.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        NonNull::new(handle).map(Self).ok_or_else(loader_error)
    }

    pub(super) fn symbol(&self, name: &CStr) -> io::Result<*const c_void> {
        self.find_symbol(name).ok_or_else(loader_error)
    }

    pub(super) fn find_symbol(&self, name: &CStr) -> Option<*const c_void> {
        let address = unsafe {
            libc::dlerror();
            libc::dlsym(self.0.as_ptr(), name.as_ptr())
        };
        (!address.is_null()).then_some(address.cast_const())
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { libc::dlclose(self.0.as_ptr()) };
    }
}

fn loader_error() -> io::Error {
    let detail = unsafe {
        let error = libc::dlerror();
        (!error.is_null()).then(|| CStr::from_ptr(error).to_string_lossy().into_owned())
    };
    io::Error::other(detail.unwrap_or_else(|| "CrispASR shared library is unavailable".into()))
}
