use super::PointerAnchor;
use crate::Activation;
use std::io;
use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        xproto::{AtomEnum, ConnectionExt as _, Window},
    },
};

type Rect = (i32, i32, i32, i32);

mod hud;
#[cfg(target_os = "linux")]
pub use hud::{
    HudKeyboardFocus, begin_hud_keyboard_control, configure_hud, ensure_hud_visible_on_top,
    hud_presence, show_hud,
};
mod shortcuts;
#[cfg(target_os = "linux")]
pub use shortcuts::PlatformActions;

fn local_x11_display(
    display: Option<&str>,
    session: Option<&str>,
    wayland: bool,
) -> Option<String> {
    if wayland || session.is_some_and(|kind| !kind.eq_ignore_ascii_case("x11")) {
        return None;
    }
    let display = display?;
    // Do not use an SSH-forwarded display or query Xwayland's incomplete view of a compositor-owned desktop.
    display.starts_with(':').then(|| display.to_owned())
}

pub(crate) fn display() -> io::Result<String> {
    if ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Global desktop access is disabled over SSH",
        ));
    }
    local_x11_display(
        std::env::var("DISPLAY").ok().as_deref(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").is_some(),
    )
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "A local native X11 session is required",
        )
    })
}

fn work_rect(values: &[u32]) -> Option<Rect> {
    let &[x, y, width, height] = values else {
        return None;
    };
    let (x, y) = (x as i32, y as i32);
    let right = x.checked_add(i32::try_from(width).ok()?)?;
    let bottom = y.checked_add(i32::try_from(height).ok()?)?;
    (right > x && bottom > y).then_some((x, y, right, bottom))
}

fn select_anchor(
    point: (i32, i32),
    monitors: &[Rect],
    per_monitor: &[u32],
    desktop: Option<Rect>,
) -> Option<PointerAnchor> {
    let (x, y) = point;
    let &(ml, mt, mr, mb) = monitors
        .iter()
        .find(|&&(l, t, r, b)| l <= x && x < r && t <= y && y < b)?;
    // _NET_WORKAREA describes the entire desktop. On multiple monitors demand a compositor-published per-monitor work area instead of mistaking the bounding box for usable space.
    let (areas, trailing) = per_monitor.as_chunks::<4>();
    if !trailing.is_empty() {
        return None;
    }
    let (left, top, right, bottom) = areas
        .iter()
        .filter_map(|area| work_rect(area))
        .find(|&(l, t, r, b)| l >= ml && t >= mt && r <= mr && b <= mb)
        .or_else(|| {
            if monitors.len() == 1 {
                desktop.map(|(l, t, r, b)| (l.max(ml), t.max(mt), r.min(mr), b.min(mb)))
            } else {
                None
            }
        })?;
    (left < right && top < bottom).then_some(PointerAnchor {
        x,
        y,
        left,
        top,
        right,
        bottom,
    })
}

fn cardinals(
    conn: &impl Connection,
    root: Window,
    name: &[u8],
    offset: u32,
    count: u32,
) -> io::Result<Vec<u32>> {
    let atom = conn
        .intern_atom(true, name)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?
        .atom;
    if atom == x11rb::NONE {
        return Ok(Vec::new());
    }
    let property = conn
        .get_property(false, root, atom, AtomEnum::CARDINAL, offset, count)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    if property.type_ != u32::from(AtomEnum::CARDINAL) {
        return Ok(Vec::new());
    }
    Ok(property.value32().into_iter().flatten().collect())
}

pub fn pointer_anchor() -> io::Result<PointerAnchor> {
    let display = display()?;
    let (conn, _) = x11rb::connect(Some(&display)).map_err(io::Error::other)?;
    for screen in &conn.setup().roots {
        let pointer = conn
            .query_pointer(screen.root)
            .map_err(io::Error::other)?
            .reply()
            .map_err(io::Error::other)?;
        if pointer.same_screen {
            return anchor_for(&conn, screen.root, (pointer.root_x, pointer.root_y));
        }
    }
    Err(io::Error::other("Pointer screen unavailable"))
}

#[cfg(target_os = "linux")]
pub fn hud_picker_anchor(window: &(impl raw_window_handle::HasWindowHandle + ?Sized), height: u32, scale: f32) -> io::Result<PointerAnchor> {
    let (conn, id) = hud::connect(window)?;
    let geometry = conn.get_geometry(id).map_err(io::Error::other)?.reply().map_err(io::Error::other)?;
    let point = conn.translate_coordinates(id, geometry.root, 0, 0)
        .map_err(io::Error::other)?.reply().map_err(io::Error::other)?;
    let left = i32::from(point.dst_x);
    let top = i32::from(point.dst_y);
    let bottom = top + i32::from(geometry.height);
    let x = i16::try_from(left + i32::from(geometry.width) / 2).map_err(io::Error::other)?;
    let y = i16::try_from(top + i32::from(geometry.height) / 2).map_err(io::Error::other)?;
    let to_pixels = |logical| (logical as f32 * scale).ceil() as i32;
    Ok(anchor_for(&conn, geometry.root, (x, y))?.adjacent_to(left, top, bottom, to_pixels(8), to_pixels(height)))
}

/// Ask the X11 window manager to activate and raise one of our own top-level windows.
///
/// EWMH `_NET_ACTIVE_WINDOW` is a request, not a command: the window manager may refuse
/// it, apply focus-stealing prevention, or switch desktop. The client id is correct even
/// under a reparenting window manager, which owns the frame and does the raising.
#[cfg(target_os = "linux")]
pub fn activate_window(
    window: &(impl raw_window_handle::HasWindowHandle + ?Sized),
) -> io::Result<Activation> {
    use raw_window_handle::RawWindowHandle;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConfigureWindowAux, EventMask, StackMode};
    // A Wayland toplevel has no activation request of its own; the compositor alone
    // decides whether a newly mapped window is raised, so this is not an error.
    let handle = window.window_handle().map_err(io::Error::other)?;
    if !matches!(
        handle.as_raw(),
        RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)
    ) {
        return Ok(Activation::Unavailable);
    }
    let (conn, id) = match hud::connect(window) {
        Ok(connected) => connected,
        // The display helper also refuses an SSH-forwarded or Xwayland-only desktop. The
        // window still exists; only the native activation request is unavailable.
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            return Ok(Activation::Unavailable);
        }
        Err(error) => return Err(error),
    };
    let root = conn
        .get_geometry(id)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?
        .root;
    // Without the published atom this window manager does not implement EWMH activation,
    // and a synthetic message would be ignored.
    let atom = conn
        .intern_atom(true, b"_NET_ACTIVE_WINDOW")
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?
        .atom;
    if atom == x11rb::NONE {
        return Ok(Activation::Unavailable);
    }
    // Source indication 1 identifies an ordinary application request. The timestamp is
    // CURRENT_TIME because no input event accompanies a tray command here.
    let event = ClientMessageEvent::new(32, id, atom, [1u32, x11rb::CURRENT_TIME, 0, 0, 0]);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .map_err(io::Error::other)?;
    // Also raise inside the frame in case the manager honoured only the stacking part.
    conn.configure_window(id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
        .map_err(io::Error::other)?;
    conn.flush().map_err(io::Error::other)?;
    Ok(Activation::Requested)
}

fn anchor_for(
    conn: &impl Connection,
    root: Window,
    point: (i16, i16),
) -> io::Result<PointerAnchor> {
    let unavailable = || {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "The X11 window manager did not provide the pointer monitor's work area",
        )
    };
    let reply = conn
        .randr_get_monitors(root, true)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    let monitors: Vec<_> = reply
        .monitors
        .iter()
        .map(|m| {
            let (x, y) = (i32::from(m.x), i32::from(m.y));
            (x, y, x + i32::from(m.width), y + i32::from(m.height))
        })
        .collect();
    let desktops = cardinals(conn, root, b"_NET_CURRENT_DESKTOP", 0, 1)?;
    let &[desktop] = desktops.as_slice() else {
        return Err(unavailable());
    };
    let per_monitor = cardinals(
        conn,
        root,
        format!("_GTK_WORKAREAS_D{desktop}").as_bytes(),
        0,
        1024,
    )?;
    let global = if monitors.len() == 1 {
        work_rect(&cardinals(
            conn,
            root,
            b"_NET_WORKAREA",
            desktop.checked_mul(4).ok_or_else(unavailable)?,
            4,
        )?)
    } else {
        None
    };
    select_anchor(
        (i32::from(point.0), i32::from(point.1)),
        &monitors,
        &per_monitor,
        global,
    )
    .ok_or_else(unavailable)
}

#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn paste_clipboard() -> crate::Insertion {
    use crate::{Fallback, Insertion};
    use x11rb::connection::RequestConnection;
    use x11rb::protocol::{xkb, xproto, xtest::{self, ConnectionExt as _}};

    let Some((conn, screen)) = display().ok().and_then(|name| x11rb::connect(Some(&name)).ok()) else {
        return Insertion::Fallback(Fallback::UnsupportedPlatform);
    };
    if !matches!(conn.extension_information(xtest::X11_EXTENSION_NAME), Ok(Some(_))) {
        return Insertion::Fallback(Fallback::InputBlocked);
    }
    if xkb::use_extension(&conn, 1, 0).ok().and_then(|cookie| cookie.reply().ok()).is_none_or(|reply| !reply.supported) {
        return Insertion::Fallback(Fallback::InputBlocked);
    }
    let Ok((control, v)) = shortcuts::paste_keys(&conn) else {
        return Insertion::Fallback(Fallback::InputBlocked);
    };
    let root = conn.setup().roots[screen].root;
    let events = [
        (xproto::KEY_PRESS_EVENT, control),
        (xproto::KEY_PRESS_EVENT, v),
        (xproto::KEY_RELEASE_EVENT, v),
        (xproto::KEY_RELEASE_EVENT, control),
    ];
    let mut replies = Vec::with_capacity(events.len());
    for (event, key) in events {
        let Ok(reply) = conn.xtest_fake_input(event, key, x11rb::CURRENT_TIME, root, 0, 0, 0) else {
            return Insertion::Unconfirmed;
        };
        replies.push(reply);
    }
    let mut confirmed = true;
    for reply in replies {
        confirmed &= reply.check().is_ok();
    }
    if confirmed { Insertion::Submitted } else { Insertion::Unconfirmed }
}

#[cfg(target_os = "linux")]
pub(super) fn copy_text(text: &str) -> io::Result<()> {
    use arboard::{Clipboard, SetExtLinux};
    use std::sync::Mutex;
    display()?;
    if text.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clipboard text contains NUL",
        ));
    }
    // X11 uses lazy selection ownership. Retain the connection for the application's lifetime so the offered text can actually be pasted.
    static OWNER: Mutex<Option<Clipboard>> = Mutex::new(None);
    let mut owner = OWNER
        .lock()
        .map_err(|_| io::Error::other("Clipboard service stopped"))?;
    if owner.is_none() {
        *owner = Some(Clipboard::new().map_err(io::Error::other)?);
    }
    let clipboard = owner
        .as_mut()
        .ok_or_else(|| io::Error::other("Clipboard unavailable"))?;
    let result = clipboard
        .set()
        .exclude_from_history()
        .text(text)
        .map_err(io::Error::other);
    if result.is_err() {
        owner.take();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_and_wayland_displays_are_never_used_as_local_x11() {
        assert_eq!(
            local_x11_display(Some(":0"), Some("x11"), false).as_deref(),
            Some(":0")
        );
        assert_eq!(local_x11_display(Some("localhost:10.0"), None, false), None);
        assert_eq!(local_x11_display(Some(":0"), Some("wayland"), false), None);
        assert_eq!(local_x11_display(Some(":0"), None, true), None);
    }

    #[test]
    fn only_the_pointer_monitors_work_area_is_used_on_multihead_desktops() {
        let monitors = [(0, 0, 1920, 1080), (1920, 0, 3200, 1024)];
        let global = Some((0, 32, 3200, 1080));
        assert_eq!(select_anchor((3190, 1000), &monitors, &[], global), None);
        let areas = [0, 32, 1920, 1048, 1920, 0, 1280, 980];
        let anchor = select_anchor((3190, 1000), &monitors, &areas, global).unwrap();
        assert_eq!(anchor.placement(400, 300), Some((2800, 680, 400, 300)));
        assert_eq!(
            select_anchor((1, 2), &monitors[..1], &[], global)
                .unwrap()
                .top,
            32
        );
        assert_eq!(work_rect(&[0, 0, u32::MAX, 10]), None);
    }
}
