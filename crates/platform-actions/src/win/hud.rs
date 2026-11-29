use super::*;

const HUD_SUBCLASS: usize = 1;
const HUD_EXSTYLE: u32 = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
const HUD_READY: windows_sys::core::PCWSTR = w!("Utterlane.NonactivatingControls.Ready");

fn hud_style(style: u32) -> u32 {
    (style | HUD_EXSTYLE) & !WS_EX_APPWINDOW
}

unsafe extern "system" fn hud_proc(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        match message {
            // Let the pointer event reach the control, including when hover-to-activate is enabled, without taking keyboard focus from the dictation target.
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_POINTERACTIVATE => PA_NOACTIVATE as LRESULT,
            WM_STYLECHANGING
                if wp as i32 == GWL_EXSTYLE
                    && lp != 0
                    && InSendMessageEx(null()) == ISMEX_NOSEND =>
            {
                let result = DefSubclassProc(hwnd, message, wp, lp);
                // Windows supplies a writable STYLESTRUCT for the duration of this synchronous style-change notification. Winit rebuilds the entire extended style when its window flags change.
                let styles = &mut *(lp as *mut STYLESTRUCT);
                styles.styleNew = hud_style(styles.styleNew);
                result
            }
            WM_NCDESTROY => {
                RemovePropW(hwnd, HUD_READY);
                RemoveWindowSubclass(hwnd, Some(hud_proc), id);
                DefSubclassProc(hwnd, message, wp, lp)
            }
            _ => DefSubclassProc(hwnd, message, wp, lp),
        }
    }
}

fn has_guard(hwnd: HWND) -> bool {
    // GetWindowSubclass is not exported by name by the system's default common-controls library. Mark the installed guard on this HWND only; remove it before destruction.
    unsafe { GetPropW(hwnd, HUD_READY) == hwnd }
}

/// Configure an already-created, still-hidden Iced HUD on its owning UI thread. Only the HUD gets this subclass; teardown is tied to its HWND lifetime.
pub fn configure_hud(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<()> {
    let hwnd = own_window(window)?;
    unsafe {
        let original = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if has_guard(hwnd) && hud_style(original) == original {
            return Ok(());
        }
        if IsWindowVisible(hwnd) != 0 || GetActiveWindow() == hwnd {
            return Err(io::Error::other(
                "Configure floating controls while their window is still hidden and inactive",
            ));
        }
        if SetWindowSubclass(hwnd, Some(hud_proc), HUD_SUBCLASS, 0) == 0 {
            return Err(io::Error::other(
                "Could not guard floating window activation",
            ));
        }
        SetWindowLongW(hwnd, GWL_EXSTYLE, hud_style(original) as i32);
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if style == hud_style(style)
            && SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED
                    | SWP_NOACTIVATE
                    | SWP_NOZORDER
                    | SWP_NOOWNERZORDER
                    | SWP_NOMOVE
                    | SWP_NOSIZE,
            ) != 0
            && SetPropW(hwnd, HUD_READY, hwnd) != 0
        {
            return Ok(());
        }
        RemoveWindowSubclass(hwnd, Some(hud_proc), HUD_SUBCLASS);
        SetWindowLongW(hwnd, GWL_EXSTYLE, original as i32);
        Err(io::Error::other(
            "Could not configure nonactivating floating controls",
        ))
    }
}

/// Show only a successfully configured HUD. Use this instead of Iced's `set_mode(Windowed)` or `gain_focus`; hide by closing the HUD and opening a new hidden one next time.
pub fn show_hud(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<()> {
    let hwnd = own_window(window)?;
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if !has_guard(hwnd) || style != hud_style(style) || GetActiveWindow() == hwnd {
            return Err(io::Error::other(
                "The floating window has no active nonactivation guard or already has focus",
            ));
        }
        if SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        if IsWindowVisible(hwnd) == 0 {
            return Err(io::Error::other("The floating controls remain hidden"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raw_window_handle::{Win32WindowHandle, WindowHandle};
    use std::num::NonZeroIsize;
    use windows_sys::Win32::System::StationsAndDesktops::*;

    #[test]
    #[ignore = "Creates a private, never-selected Win32 desktop for a native window lifecycle test."]
    fn nonactivating_hud_lifecycle_on_private_desktop() {
        // No SWITCHDESKTOP right is requested. Only this fresh worker attaches; the user's input desktop and the test runner's thread are never switched.
        let name = format!(
            "Utterlane.HudTest.{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let desktop = unsafe {
            CreateDesktopW(
                name.as_ptr(),
                null(),
                null(),
                0,
                DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS,
                null(),
            )
        };
        assert!(
            !desktop.is_null(),
            "private desktop: {}",
            io::Error::last_os_error()
        );
        let address = desktop as usize;
        let result = thread::spawn(move || unsafe {
            assert_ne!(
                SetThreadDesktop(address as HDESK),
                0,
                "private test thread: {}",
                io::Error::last_os_error()
            );
            // The predefined STATIC class is sufficient: there is no toolkit, emitter, tray, shortcut registration or external input in this test.
            let editor = CreateWindowExW(
                0,
                w!("STATIC"),
                w!("Private reference window"),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                180,
                90,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!editor.is_null());
            SetActiveWindow(editor);
            assert_eq!(GetActiveWindow(), editor);
            let hwnd = CreateWindowExW(
                WS_EX_APPWINDOW,
                w!("STATIC"),
                w!("Private HUD"),
                WS_POPUP,
                0,
                0,
                150,
                70,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(
                !hwnd.is_null(),
                "hidden window: {}",
                io::Error::last_os_error()
            );
            let raw = Win32WindowHandle::new(NonZeroIsize::new(hwnd as isize).unwrap());
            let window = WindowHandle::borrow_raw(RawWindowHandle::Win32(raw));
            let active = GetActiveWindow();
            assert!(show_hud(&window).is_err());
            assert_eq!(IsWindowVisible(hwnd), 0);
            configure_hud(&window).unwrap();
            configure_hud(&window).unwrap();
            assert_eq!(IsWindowVisible(hwnd), 0);
            // Winit can recompute the entire extended style after setup. Preserve its unrelated bits while guarding the HUD activation policy.
            SetWindowLongW(hwnd, GWL_EXSTYLE, (WS_EX_APPWINDOW | WS_EX_LAYERED) as i32);
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            assert_eq!(style & WS_EX_APPWINDOW, 0);
            assert_eq!(
                style & (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED),
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED
            );
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0),
                MA_NOACTIVATE as isize
            );
            assert_eq!(
                SendMessageW(hwnd, WM_POINTERACTIVATE, 0, 0),
                PA_NOACTIVATE as isize
            );
            show_hud(&window).unwrap();
            show_hud(&window).unwrap();
            assert_ne!(IsWindowVisible(hwnd), 0);
            assert_eq!(GetActiveWindow(), active);
            assert_ne!(DestroyWindow(hwnd), 0);
            assert_eq!(GetActiveWindow(), editor);
            assert_ne!(DestroyWindow(editor), 0);
        })
        .join();
        assert_ne!(unsafe { CloseDesktop(desktop) }, 0);
        result.unwrap();
    }
}
