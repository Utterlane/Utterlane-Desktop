use super::{main_thread, pointer_anchor};
use crate::{Bindings, Chord, EventSink, Intent, PlatformEvent, Shortcut};
use objc2::{rc::Retained, runtime::{NSObjectProtocol, ProtocolObject}};
use objc2_foundation::{NSNotificationCenter, NSOperationQueue, ns_string};
use std::{cell::Cell, ffi::c_void, io, ptr::NonNull, sync::atomic::{AtomicI32, Ordering}};

unsafe extern "C" {
    fn utterlane_mac_hotkeys_install(
        dispatch: extern "C" fn(*mut c_void, u32),
        context: *mut c_void,
        binding_count: u32,
    ) -> *mut c_void;
    fn utterlane_mac_hotkeys_remove(context: *mut c_void);
    fn utterlane_mac_hotkey_code(key: u16, modifiers: u32) -> i32;
    fn utterlane_mac_hotkey_register(id: u32, code: u32, modifiers: u32, binding: *mut *mut c_void) -> i32;
    fn utterlane_mac_hotkey_unregister(binding: *mut c_void) -> i32;
    fn utterlane_mac_watch_layout(watch: bool);
}

static PASTE_KEY: AtomicI32 = AtomicI32::new(-1);

pub(super) fn paste_key() -> Option<u16> {
    u16::try_from(PASTE_KEY.load(Ordering::Acquire)).ok()
}

pub(super) struct KeyboardLayout(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl KeyboardLayout {
    pub(super) fn observe(events: EventSink) -> io::Result<Self> {
        main_thread()?;
        let update = move || {
            PASTE_KEY.store(unsafe { utterlane_mac_hotkey_code(u16::from(b'V'), 8) }, Ordering::Release);
            events.send(PlatformEvent::KeyboardLayoutChanged);
        };
        PASTE_KEY.store(unsafe { utterlane_mac_hotkey_code(u16::from(b'V'), 8) }, Ordering::Release);
        let block = block2::RcBlock::new(move |_: std::ptr::NonNull<objc2_foundation::NSNotification>| update());
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(ns_string!("UtterlaneKeyboardLayoutChanged")),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &block,
            )
        };
        unsafe { utterlane_mac_watch_layout(true) };
        Ok(Self(observer))
    }
}

impl Drop for KeyboardLayout {
    fn drop(&mut self) {
        unsafe {
            utterlane_mac_watch_layout(false);
            NSNotificationCenter::defaultCenter().removeObserver((&*self.0).as_ref());
        }
    }
}

struct Dispatch {
    ids: Cell<[Option<u32>; Shortcut::COUNT]>,
    events: EventSink,
}

extern "C" fn emit(context: *mut c_void, id: u32) {
    // Carbon calls this on the application thread while Hotkeys owns the installed event handler.
    let dispatch = unsafe { &*context.cast::<Dispatch>() };
    let Some(shortcut) = Shortcut::ALL.into_iter().find(|s| dispatch.ids.get()[*s as usize] == Some(id)) else {
        return;
    };
    dispatch.events.send(match shortcut {
        Shortcut::Record => PlatformEvent::Action(Intent::ToggleRecording),
        Shortcut::Notes => PlatformEvent::Action(Intent::Notes),
        Shortcut::Recents => PlatformEvent::HistoryPicker { pointer: pointer_anchor().ok() },
        Shortcut::KeyboardControl => PlatformEvent::Action(Intent::KeyboardControl),
    });
}

pub(super) struct Hotkeys {
    _main: objc2::MainThreadMarker,
    handler: NonNull<c_void>,
    dispatch: Box<Dispatch>,
    bindings: Bindings,
    native: [Option<NonNull<c_void>>; Shortcut::COUNT],
    codes: [Option<u32>; Shortcut::COUNT],
    next_id: u32,
}

impl Hotkeys {
    pub(super) fn install(bindings: Bindings, events: EventSink) -> io::Result<Self> {
        let main = main_thread()?;
        let dispatch = Box::new(Dispatch { ids: Cell::new([None; Shortcut::COUNT]), events });
        let context = (&*dispatch as *const Dispatch).cast_mut().cast::<c_void>();
        let handler = NonNull::new(unsafe { utterlane_mac_hotkeys_install(emit, context, Shortcut::COUNT as u32) })
            .ok_or_else(|| io::Error::other("Could not install the macOS global shortcut handler"))?;
        Ok(Self {
            _main: main,
            handler,
            dispatch,
            bindings,
            native: [None; Shortcut::COUNT],
            codes: [None; Shortcut::COUNT],
            next_id: Shortcut::COUNT as u32,
        })
    }

    pub(super) fn rebind(&mut self, shortcut: Shortcut, wanted: Option<Chord>) -> io::Result<()> {
        let slot = shortcut as usize;
        let mut next = self.bindings;
        next.replace(shortcut, wanted)?;
        let Some(chord) = wanted else {
            if let Some(old) = self.native[slot] {
                let status = unsafe { utterlane_mac_hotkey_unregister(old.as_ptr()) };
                if status != 0 {
                    return Err(io::Error::other(format!("macOS could not release the shortcut (OSStatus {status})")));
                }
            }
            let mut ids = self.dispatch.ids.get();
            ids[slot] = None;
            self.dispatch.ids.set(ids);
            self.native[slot] = None;
            self.codes[slot] = None;
            self.bindings = next;
            return Ok(());
        };
        if chord.key == u16::from(b'V') && chord.modifiers == 8 {
            return Err(io::Error::other("Cmd+V is reserved for ordinary Paste"));
        }
        let code = u32::try_from(unsafe { utterlane_mac_hotkey_code(chord.key, chord.modifiers) })
            .map_err(|_| io::Error::other(format!("{chord} is unavailable in the active macOS keyboard layout")))?;
        if self.native[slot].is_some() && self.codes[slot] == Some(code)
            && self.bindings.get(shortcut).is_some_and(|binding| binding.modifiers == chord.modifiers)
        {
            self.bindings = next;
            return Ok(());
        }
        // Keep the old binding alive on a denied replacement. Unique IDs discard events still queued for the retired binding.
        let next_id = self.next_id.checked_add(Shortcut::COUNT as u32).ok_or_else(|| io::Error::other("Global shortcut ID exhausted"))?;
        let id = self.next_id + slot as u32;
        self.next_id = next_id;
        let mut binding = std::ptr::null_mut();
        let status = unsafe { utterlane_mac_hotkey_register(id, code, chord.modifiers, &mut binding) };
        let new = NonNull::new(binding).filter(|_| status == 0).ok_or_else(|| {
            io::Error::other(format!("macOS could not register {chord} (OSStatus {status})"))
        })?;
        if let Some(old) = self.native[slot] {
            let status = unsafe { utterlane_mac_hotkey_unregister(old.as_ptr()) };
            if status != 0 {
                unsafe { utterlane_mac_hotkey_unregister(new.as_ptr()) };
                return Err(io::Error::other(format!("macOS could not release the previous shortcut (OSStatus {status})")));
            }
        }
        let mut ids = self.dispatch.ids.get();
        ids[slot] = Some(id);
        self.dispatch.ids.set(ids);
        self.native[slot] = Some(new);
        self.codes[slot] = Some(code);
        self.bindings = next;
        Ok(())
    }

    pub(super) fn refresh_layout(&mut self) -> Vec<(Shortcut, String)> {
        // Release moved physical codes together, so two logical keys can swap positions across layouts.
        let bindings = self.bindings;
        for shortcut in Shortcut::ALL {
            let slot = shortcut as usize;
            let Some(chord) = bindings.get(shortcut) else { continue };
            let code = u32::try_from(unsafe { utterlane_mac_hotkey_code(chord.key, chord.modifiers) }).ok();
            if self.codes[slot] != code && let Some(binding) = self.native[slot] {
                let mut ids = self.dispatch.ids.get();
                ids[slot] = None;
                self.dispatch.ids.set(ids);
                self.codes[slot] = None;
                if unsafe { utterlane_mac_hotkey_unregister(binding.as_ptr()) } == 0 {
                    self.native[slot] = None;
                }
            }
        }
        Shortcut::ALL.into_iter().filter_map(|s| {
            self.rebind(s, bindings.get(s)).err().map(|error| (s, error.to_string()))
        }).collect()
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        for binding in self.native.into_iter().flatten() {
            unsafe { utterlane_mac_hotkey_unregister(binding.as_ptr()) };
        }
        unsafe { utterlane_mac_hotkeys_remove(self.handler.as_ptr()) };
    }
}
