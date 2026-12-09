use super::*;
use raw_window_handle::{WaylandWindowHandle, XcbWindowHandle, XlibWindowHandle};
use std::{num::NonZeroU32, ptr::NonNull};
use x11rb::x11_utils::Serialize;

#[test]
fn x11_window_ids_are_checked_without_accepting_wayland_surfaces() {
    let xid = 0x0200_0003;
    assert_eq!(
        x11_window(XlibWindowHandle::new(xid.into()).into()).unwrap(),
        xid
    );
    assert_eq!(
        x11_window(XcbWindowHandle::new(NonZeroU32::new(xid).unwrap()).into()).unwrap(),
        xid
    );
    assert!(x11_window(XlibWindowHandle::new(0).into()).is_err());
    assert!(x11_window(WaylandWindowHandle::new(NonNull::dangling()).into()).is_err());
}

#[test]
fn utility_state_has_the_required_ewmh_atoms() {
    let atoms = HudAtoms {
        _NET_SUPPORTED: 80,
        _NET_WM_WINDOW_TYPE: 81,
        _NET_WM_WINDOW_TYPE_UTILITY: 82,
        _NET_WM_STATE: 83,
        _NET_WM_STATE_ABOVE: 84,
        _NET_WM_STATE_SKIP_TASKBAR: 85,
        _NET_WM_STATE_SKIP_PAGER: 86,
        _NET_RESTACK_WINDOW: 87,
        WM_PROTOCOLS: 88,
        WM_TAKE_FOCUS: 89,
    };
    assert_eq!(atoms.window_type(), [82]);
    assert_eq!(atoms.states(), [84, 85, 86]);
}

#[test]
fn input_hint_has_icccm_layout_and_preserves_window_group() {
    let bytes = nonactivating_hints(WmHints {
        input: Some(true),
        window_group: Some(0x0200_0001),
        ..WmHints::default()
    })
    .serialize();
    let values: Vec<_> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_ne_bytes(*word))
        .collect();
    assert_eq!(bytes.len(), 36);
    assert_eq!(values, [0x41, 0, 0, 0, 0, 0, 0, 0, 0x0200_0001]);
}

#[test]
fn only_a_hidden_managed_input_output_window_can_be_prepared() {
    assert!(can_prepare(
        MapState::UNMAPPED,
        WindowClass::INPUT_OUTPUT,
        false
    ));
    assert!(!can_prepare(
        MapState::VIEWABLE,
        WindowClass::INPUT_OUTPUT,
        false
    ));
    assert!(!can_prepare(
        MapState::UNVIEWABLE,
        WindowClass::INPUT_OUTPUT,
        false
    ));
    assert!(!can_prepare(
        MapState::UNMAPPED,
        WindowClass::INPUT_ONLY,
        false
    ));
    assert!(!can_prepare(
        MapState::UNMAPPED,
        WindowClass::INPUT_OUTPUT,
        true
    ));
}
