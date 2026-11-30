use std::{io, os::windows::ffi::OsStrExt, path::Path};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
    System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
        RegSetKeyValueW,
    },
};

fn names() -> (Vec<u16>, Vec<u16>) {
    let wide = |text: &str| text.encode_utf16().chain([0]).collect();
    (wide(r"Software\Microsoft\Windows\CurrentVersion\Run"), wide("UtterlaneDesktop"))
}

pub fn system_startup() -> io::Result<bool> {
    let (key, value) = names();
    let expected = command(&std::env::current_exe()?)?;
    let mut registered = [0u16; 260];
    let mut bytes = (registered.len() * size_of::<u16>()) as u32;
    // Query our value only, without reading or modifying any other login entry.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            registered.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(registered.get(..bytes as usize / size_of::<u16>()) == Some(expected.as_slice())),
        ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA => Ok(false),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn command(executable: &Path) -> io::Result<Vec<u16>> {
    let mut command = vec![u16::from(b'"')];
    command.extend(executable.as_os_str().encode_wide());
    command.extend("\" --startup".encode_utf16());
    // Windows' Run entries are limited to 260 characters. Fail at the toggle rather than persist an unusable command.
    if command.len() >= 260 {
        return Err(io::Error::other("The executable path is too long for Windows startup."));
    }
    command.push(0);
    Ok(command)
}

pub fn set_system_startup(enabled: bool) -> io::Result<bool> {
    let (key, value) = names();
    let status = if enabled {
        let command = command(&std::env::current_exe()?)?;
        // REG_SZ takes its size in bytes, including the terminating UTF-16 NUL.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * size_of::<u16>()) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) }
    };
    if status != ERROR_SUCCESS && (enabled || status != ERROR_FILE_NOT_FOUND) {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    system_startup()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registered_command_quotes_the_unicode_executable_and_requests_login_launch() {
        let path = Path::new(r"C:\My Apps\Utterlané\utterlane.exe");
        let command = command(path).unwrap();
        assert_eq!(
            String::from_utf16(&command).unwrap(),
            "\"C:\\My Apps\\Utterlané\\utterlane.exe\" --startup\0"
        );
        assert!(super::command(Path::new(&"x".repeat(260))).is_err());
    }
}
