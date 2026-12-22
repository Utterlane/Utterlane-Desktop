use crate::{BackendFallback, UpdateError};
use std::path::Path;

#[cfg(windows)]
fn available_bytes(path: &Path) -> Result<u64, UpdateError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 path; output pointers are valid for the call.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            &mut total,
            &mut free,
        )
    };
    if ok == 0 {
        return Err(UpdateError::Io(std::io::Error::last_os_error()));
    }
    Ok(available)
}

#[cfg(unix)]
fn available_bytes(path: &Path) -> Result<u64, UpdateError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let c_path = CString::new(bytes)
        .map_err(|_| UpdateError::Invalid("Invalid storage path.".into()))?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid C string and `stats` is writable for the duration of the call.
    let result = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };
    if result != 0 {
        return Err(UpdateError::Io(std::io::Error::last_os_error()));
    }
    let block_size = if stats.f_frsize > 0 {
        u64::from(stats.f_frsize)
    } else {
        u64::from(stats.f_bsize)
    };
    Ok(u64::from(stats.f_bavail).saturating_mul(block_size))
}

#[cfg(not(any(windows, unix)))]
fn available_bytes(_path: &Path) -> Result<u64, UpdateError> {
    Err(UpdateError::Invalid(
        "Free space cannot be probed on this platform.".into(),
    ))
}

pub fn ensure_free_space(directory: &Path, required_bytes: u64) -> Result<u64, UpdateError> {
    if directory.as_os_str().is_empty() || directory.parent().is_none() {
        return Err(UpdateError::Invalid(
            "Refusing to use a filesystem root as a storage target.".into(),
        ));
    }
    let metadata = std::fs::symlink_metadata(directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(UpdateError::Invalid(
            "Storage target must be a regular directory.".into(),
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(UpdateError::Invalid(
                "Storage target must not be a reparse point.".into(),
            ));
        }
    }
    let available = available_bytes(directory)?;
    if available < required_bytes {
        return Err(UpdateError::Ineligible(BackendFallback::InsufficientSpace));
    }
    Ok(available)
}
