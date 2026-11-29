use utterlane_desktop::transcription::ImportReference;

/// Reopen the submission, not a path supplied by a button or copied from the displayed label.
pub(super) async fn open(reference: ImportReference) -> Result<(), String> {
    let file = reference.open_verified().map_err(|_| {
        "The original file is no longer available or could not be verified. Reopen the result to refresh its status.".to_owned()
    })?;

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::{
            Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        };
        let path: Vec<u16> = reference
            .path()
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect();
        let mut request = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: windows_sys::core::w!("open"),
            lpFile: path.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        // SAFETY: all pointers remain live through synchronous shell dispatch. The verified file denies write/delete sharing during handoff. No command interpreter or user-supplied arguments are involved.
        let launched = unsafe { ShellExecuteExW(&mut request) } != 0;
        drop(file);
        if !launched {
            return Err(
                "Windows could not open the original file in its associated application.".into(),
            );
        }
    }
    #[cfg(target_os = "linux")]
    {
        use ashpd::desktop::open_uri::OpenFileRequest;
        OpenFileRequest::default()
            .writeable(false)
            .send_file(&file)
            .await
            .and_then(|request| request.response())
            .map_err(|_| "The desktop portal could not open the original file.".to_owned())?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        // macOS's file-reference path identifies the object even if the user renames its directory before Launch Services handles the request.
        let file_ref = format!("/.vol/{}/{}", metadata.dev(), metadata.ino());
        let status = std::process::Command::new("/usr/bin/open")
            .arg(file_ref)
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("macOS could not open the original file.".into());
        }
    }
    Ok(())
}
