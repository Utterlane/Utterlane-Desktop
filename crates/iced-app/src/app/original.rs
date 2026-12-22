use utterlane_desktop::transcription::ImportReference;

#[derive(Clone, Debug)]
pub(crate) enum OpenError {
    Unverified,
    Launch(String),
}

/// Reopen the submission, not a path supplied by a button or copied from the displayed label.
pub(super) async fn open(reference: ImportReference) -> Result<(), OpenError> {
    let file = reference.open_verified().map_err(|_| OpenError::Unverified)?;

    #[cfg(windows)]
    {
        let launched = open_windows(reference.path().as_os_str());
        drop(file);
        if !launched {
            return Err(OpenError::Launch(
                "Windows could not open the original file in its associated application.".into(),
            ));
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
            .map_err(|_| OpenError::Launch("The desktop portal could not open the original file.".into()))?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata().map_err(|e| OpenError::Launch(e.to_string()))?;
        // macOS's file-reference path identifies the object even if the user renames its directory before Launch Services handles the request.
        let file_ref = format!("/.vol/{}/{}", metadata.dev(), metadata.ino());
        let status = std::process::Command::new("/usr/bin/open")
            .arg(file_ref)
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|e| OpenError::Launch(e.to_string()))?;
        if !status.success() {
            return Err(OpenError::Launch("macOS could not open the original file.".into()));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn open_windows(destination: &std::ffi::OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{
        Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    };
    let destination: Vec<u16> = destination.encode_wide().chain([0]).collect();
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: windows_sys::core::w!("open"),
        lpFile: destination.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // The target stays live through the synchronous dispatch; no command interpreter is involved.
    unsafe { ShellExecuteExW(&mut request) != 0 }
}

pub(super) async fn open_about_link(link: crate::preferences::AboutLink) -> Result<(), String> {
    open_url(link.url().to_owned()).await
}

pub(super) async fn open_url(url: String) -> Result<(), String> {
    let url = url.as_str();
    #[cfg(windows)]
    let launched = open_windows(url.as_ref());
    #[cfg(target_os = "linux")]
    let launched = {
        // ashpd 0.11 renamed OpenUriRequest to OpenFileRequest. Its send_uri
        // request is still the portal's OpenURI method; the return shape is
        // unchanged, so the link is opened by the same desktop portal.
        use ashpd::desktop::open_uri::OpenFileRequest;
        OpenFileRequest::default()
            .send_uri(&url.parse().map_err(|_| "Invalid project link.")?)
            .await
            .and_then(|request| request.response())
            .is_ok()
    };
    #[cfg(target_os = "macos")]
    let launched = std::process::Command::new("/usr/bin/open")
        .arg(url)
        .status()
        .is_ok_and(|status| status.success());
    if launched { Ok(()) } else { Err(format!("Could not open {url} in your browser.")) }
}
