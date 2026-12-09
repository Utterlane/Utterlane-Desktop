use crate::{HudEnsure, HudPresence, HudTopMost};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{io, sync::Arc};
use x11rb::{
    connection::Connection as _,
    properties::WmHints,
    protocol::xproto::{
        Atom, AtomEnum, ClientMessageData, ClientMessageEvent, ConfigureWindowAux,
        ConnectionExt as _, EventMask, GetInputFocusReply, InputFocus, MapState, PropMode,
        StackMode, Window, WindowClass,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

// A GetInputFocus reply can name this special target instead of a window XID.
const POINTER_ROOT: Window = 1;

x11rb::atom_manager! {
    HudAtoms: HudAtomsCookie {
        _NET_SUPPORTED,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_RESTACK_WINDOW,
        WM_PROTOCOLS,
        WM_TAKE_FOCUS,
    }
}

impl HudAtoms {
    fn window_type(&self) -> [Atom; 1] {
        [self._NET_WM_WINDOW_TYPE_UTILITY]
    }

    fn states(&self) -> [Atom; 3] {
        [
            self._NET_WM_STATE_ABOVE,
            self._NET_WM_STATE_SKIP_TASKBAR,
            self._NET_WM_STATE_SKIP_PAGER,
        ]
    }
}

fn x11_window(handle: RawWindowHandle) -> io::Result<Window> {
    match handle {
        RawWindowHandle::Xlib(handle) => u32::try_from(handle.window)
            .ok()
            .filter(|&window| window != x11rb::NONE)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid X11 HUD window")),
        RawWindowHandle::Xcb(handle) => Ok(handle.window.get()),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The Iced floating controls require native X11; Wayland requires compositor support",
        )),
    }
}

pub(super) fn connect(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<(RustConnection, Window)> {
    let xid = x11_window(window.window_handle().map_err(io::Error::other)?.as_raw())?;
    let display = super::display()?;
    let (connection, _) = x11rb::connect(Some(&display)).map_err(io::Error::other)?;
    Ok((connection, xid))
}

fn nonactivating_hints(mut hints: WmHints) -> WmHints {
    hints.input = Some(false);
    hints
}

fn can_prepare(map: MapState, class: WindowClass, override_redirect: bool) -> bool {
    map == MapState::UNMAPPED && class == WindowClass::INPUT_OUTPUT && !override_redirect
}

fn check_hidden(conn: &RustConnection, xid: Window) -> io::Result<()> {
    let attributes = conn
        .get_window_attributes(xid)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    if !can_prepare(
        attributes.map_state,
        attributes.class,
        attributes.override_redirect,
    ) {
        return Err(io::Error::other(
            "The X11 HUD must be an unmapped, managed window",
        ));
    }
    Ok(())
}

fn read_atoms(conn: &RustConnection, xid: Window, property: Atom) -> io::Result<Vec<Atom>> {
    let reply = conn
        .get_property(false, xid, property, AtomEnum::ATOM, 0, 4096)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    if reply.type_ == AtomEnum::NONE.into() {
        return Ok(Vec::new());
    }
    if reply.type_ != AtomEnum::ATOM.into() || reply.bytes_after != 0 {
        return Err(io::Error::other("Invalid X11 HUD atom property"));
    }
    reply
        .value32()
        .map(Iterator::collect)
        .ok_or_else(|| io::Error::other("Invalid X11 HUD atom format"))
}

fn read_hints(conn: &RustConnection, xid: Window) -> io::Result<WmHints> {
    Ok(WmHints::get(conn, xid)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?
        .unwrap_or_default())
}

/// Prepare the newly opened, still-unmapped Iced window. Leave event masks and input regions untouched so pointer gestures stay available.
pub fn configure_hud(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<()> {
    let (conn, xid) = connect(window)?;
    check_hidden(&conn, xid)?;
    let atoms = HudAtoms::new(&conn)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    let root = conn
        .get_geometry(xid)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?
        .root;
    let supported = read_atoms(&conn, root, atoms._NET_SUPPORTED)?;
    let required = [atoms._NET_WM_WINDOW_TYPE, atoms._NET_WM_STATE]
        .into_iter()
        .chain(atoms.window_type())
        .chain(atoms.states());
    if !required.into_iter().all(|atom| supported.contains(&atom)) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The X11 window manager does not advertise the required utility window hints",
        ));
    }
    let hints = nonactivating_hints(read_hints(&conn, xid)?);
    if read_atoms(&conn, xid, atoms.WM_PROTOCOLS)?.contains(&atoms.WM_TAKE_FOCUS) {
        return Err(io::Error::other(
            "The X11 HUD still requests the WM_TAKE_FOCUS protocol",
        ));
    }
    let window_type = conn
        .change_property32(
            PropMode::REPLACE,
            xid,
            atoms._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &atoms.window_type(),
        )
        .map_err(io::Error::other)?;
    let state = conn
        .change_property32(
            PropMode::REPLACE,
            xid,
            atoms._NET_WM_STATE,
            AtomEnum::ATOM,
            &atoms.states(),
        )
        .map_err(io::Error::other)?;
    let input = hints.set(&conn, xid).map_err(io::Error::other)?;
    window_type.check().map_err(io::Error::other)?;
    state.check().map_err(io::Error::other)?;
    input.check().map_err(io::Error::other)
}

/// Report whether the prepared HUD is hidden, viewable and in the EWMH above band.
pub fn hud_presence(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<HudPresence> {
    let (conn, xid) = connect(window)?;
    let attributes = conn
        .get_window_attributes(xid)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    if attributes.map_state != MapState::VIEWABLE {
        return Ok(HudPresence::Hidden);
    }
    let atoms = HudAtoms::new(&conn)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    let states = read_atoms(&conn, xid, atoms._NET_WM_STATE)?;
    Ok(HudPresence::Visible(
        if states.contains(&atoms._NET_WM_STATE_ABOVE) {
            HudTopMost::Asserted
        } else {
            HudTopMost::NotAsserted
        },
    ))
}

struct X11Surface<'a> {
    conn: &'a RustConnection,
    root: Window,
    xid: Window,
    atoms: &'a HudAtoms,
    verify_next: bool,
}

impl hud_core::HudSurface for X11Surface<'_> {
    type Error = io::Error;

    fn presence(&mut self) -> Result<HudPresence, Self::Error> {
        if self.verify_next {
            self.verify_next = false;
            return Ok(HudPresence::Visible(HudTopMost::Unknown));
        }
        let attributes = self
            .conn
            .get_window_attributes(self.xid)
            .map_err(io::Error::other)?
            .reply()
            .map_err(io::Error::other)?;
        if attributes.map_state != MapState::VIEWABLE {
            return Ok(HudPresence::Hidden);
        }
        let states = read_atoms(self.conn, self.xid, self.atoms._NET_WM_STATE)?;
        Ok(HudPresence::Visible(
            if states.contains(&self.atoms._NET_WM_STATE_ABOVE) {
                HudTopMost::Asserted
            } else {
                HudTopMost::NotAsserted
            },
        ))
    }

    fn show_top_most(&mut self) -> Result<(), Self::Error> {
        let attributes = self
            .conn
            .get_window_attributes(self.xid)
            .map_err(io::Error::other)?
            .reply()
            .map_err(io::Error::other)?;
        if attributes.map_state == MapState::VIEWABLE {
            return self.reassert_top_most();
        }
        // A hidden existing HUD cannot be mapped by this adapter: winit owns the
        // map and a window mapped behind its back is unmapped again. The owner
        // must recreate it from a freshly prepared hidden window.
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The hidden X11 HUD must be recreated by its owner",
        ))
    }

    fn reassert_top_most(&mut self) -> Result<(), Self::Error> {
        add_above(self.conn, self.root, self.xid, self.atoms)?;
        // The window manager applies the request asynchronously. Report an
        // unverified band only for this ensure call; the next three-second audit
        // reads the WM-owned property again and detects a refusal.
        self.verify_next = true;
        Ok(())
    }

    fn recreate_top_most(&mut self) -> Result<(), Self::Error> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The HUD owner must recreate this window",
        ))
    }
}

/// The one idempotent operation used by every show path. An unmapped window is
/// validated for the caller's map; a viewable window is re-stated above and
/// restacked to the front of its layer without activation.
pub fn ensure_hud_visible_on_top(
    window: &(impl HasWindowHandle + ?Sized),
) -> io::Result<HudEnsure> {
    let (conn, xid) = connect(window)?;
    let atoms = HudAtoms::new(&conn)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    let root = conn
        .get_geometry(xid)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?
        .root;
    let mut surface = X11Surface {
        conn: &conn,
        root,
        xid,
        atoms: &atoms,
        verify_next: false,
    };
    hud_core::ensure_visible_on_top(&mut surface).map_err(|error| match error {
        hud_core::EnsureError::Surface(error) => error,
        other => io::Error::other(format!("HUD top-most fallback required: {other:?}")),
    })
}

fn add_above(
    conn: &RustConnection,
    root: Window,
    xid: Window,
    atoms: &HudAtoms,
) -> io::Result<()> {
    // EWMH owns the state property, so request the change from the window manager
    // as well as recording it for the next presence read.
    let state = ClientMessageEvent::new(
        32,
        xid,
        atoms._NET_WM_STATE,
        ClientMessageData::from([1, atoms._NET_WM_STATE_ABOVE, 0, 1, 0]),
    );
    let restack = ClientMessageEvent::new(
        32,
        xid,
        atoms._NET_RESTACK_WINDOW,
        ClientMessageData::from([1, xid, 0, 0, 1]),
    );
    let masks = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    conn.send_event(false, root, masks, state)
        .map_err(io::Error::other)?
        .check()
        .map_err(io::Error::other)?;
    conn.send_event(false, root, masks, restack)
        .map_err(io::Error::other)?
        .check()
        .map_err(io::Error::other)?;
    // Some window managers ignore the pager-style restack message. A direct
    // configure request is the application path for its own window and is
    // harmless when the manager already raised it.
    conn.configure_window(
        xid,
        &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
    )
    .map_err(io::Error::other)?
    .check()
    .map_err(io::Error::other)?;
    // Do not write the WM-owned `_NET_WM_STATE` property here. A refusal must
    // stay visible to the next presence audit instead of being masked by the
    // application's own value.
    conn.flush().map_err(io::Error::other)?;
    Ok(())
}

fn check_prepared(conn: &RustConnection, xid: Window, atoms: &HudAtoms) -> io::Result<()> {
    let types = read_atoms(conn, xid, atoms._NET_WM_WINDOW_TYPE)?;
    let states = read_atoms(conn, xid, atoms._NET_WM_STATE)?;
    let protocols = read_atoms(conn, xid, atoms.WM_PROTOCOLS)?;
    if types != atoms.window_type()
        || !atoms
            .states()
            .into_iter()
            .all(|atom| states.contains(&atom))
        || protocols.contains(&atoms.WM_TAKE_FOCUS)
        || read_hints(conn, xid)?.input != Some(false)
    {
        return Err(io::Error::other(
            "The X11 HUD has no nonactivation configuration",
        ));
    }
    // PointerRoot delivers keys to the window under the pointer independently of ICCCM hints.
    if input_focus(conn)?.focus == POINTER_ROOT {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "X11 PointerRoot focus cannot keep key input out of the floating controls",
        ));
    }
    Ok(())
}

/// Authorize the one map of a prepared X11 HUD. The caller must map through Iced after success: winit would unmap a window mapped behind its back when it receives VisibilityNotify.
pub fn show_hud(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<()> {
    let (conn, xid) = connect(window)?;
    check_hidden(&conn, xid)?;
    let atoms = HudAtoms::new(&conn)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    check_prepared(&conn, xid, &atoms)
}

/// Focus to restore when explicitly leaving Keyboard control. Keep the same X connection so the saved XIDs cannot be applied to another display.
#[derive(Clone, Debug)]
pub struct HudKeyboardFocus {
    conn: Arc<RustConnection>,
    hud: Window,
    previous: GetInputFocusReply,
}

/// Take focus only on explicit W2 intent. Do not change the HUD's no-input hint, which still governs normal window-manager interaction.
pub fn begin_hud_keyboard_control(
    window: &(impl HasWindowHandle + ?Sized),
) -> io::Result<HudKeyboardFocus> {
    let (conn, hud) = connect(window)?;
    if read_hints(&conn, hud)?.input != Some(false) {
        return Err(io::Error::other("The X11 HUD is not configured"));
    }
    let previous = with_focus_change(&conn, || {
        let previous = input_focus(&conn)?;
        if previous.focus == hud || matches!(previous.focus, x11rb::NONE | POINTER_ROOT) {
            return Err(io::Error::other("There is no other X11 input window to restore"));
        }
        conn.set_input_focus(InputFocus::PARENT, hud, x11rb::CURRENT_TIME)
            .map_err(io::Error::other)?
            .check()
            .map_err(io::Error::other)?;
        if input_focus(&conn)?.focus != hud {
            return Err(io::Error::other("X11 did not give the HUD keyboard focus"));
        }
        Ok(previous)
    })?;
    Ok(HudKeyboardFocus {
        conn: Arc::new(conn),
        hud,
        previous,
    })
}

impl HudKeyboardFocus {
    pub fn owns_focus(&self) -> io::Result<bool> {
        Ok(input_focus(&self.conn)?.focus == self.hud)
    }

    pub fn restore(self) -> io::Result<()> {
        with_focus_change(&self.conn, || {
            if self.owns_focus()? {
                self.conn
                    .set_input_focus(self.previous.revert_to, self.previous.focus, x11rb::CURRENT_TIME)
                    .map_err(io::Error::other)?
                    .check()
                    .map_err(io::Error::other)?;
            }
            Ok(())
        })
    }
}

// Keep only the focus read and conditional write together. Always release the server before returning, including when a window disappeared and the change failed.
fn with_focus_change<T>(conn: &RustConnection, operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    conn.grab_server().map_err(io::Error::other)?.check().map_err(io::Error::other)?;
    let result = operation();
    conn.ungrab_server().map_err(io::Error::other)?.check().map_err(io::Error::other)?;
    result
}

fn input_focus(conn: &RustConnection) -> io::Result<GetInputFocusReply> {
    conn.get_input_focus()
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests;
