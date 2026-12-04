//! Load the desktop's existing GIO runtime only when portal shortcuts are requested. All GObjects, subscriptions and callbacks stay on a private worker/main context. No GTK initialization, system bus, executable helper or shared application connection.
use super::*;
use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::{CStr, CString, c_char, c_int, c_uint, c_void},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Ptr = *mut c_void;
type Str = *const c_char;
type Signal = unsafe extern "C" fn(Ptr, Str, Str, Str, Str, Ptr, Ptr);
type Method = unsafe extern "C" fn(Ptr, Str, Str, Str, Str, Ptr, Ptr, Ptr);
type GetProperty = unsafe extern "C" fn(Ptr, Str, Str, Str, Str, *mut Ptr, Ptr) -> Ptr;
#[repr(C)]
struct VTable {
    method: Method,
    get: Option<GetProperty>,
    set: Option<unsafe extern "C" fn()>,
    padding: [usize; 8],
}
pub(crate) mod gnome;
mod tray;
#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(name: Str, flags: c_int) -> Ptr;
    fn dlsym(lib: Ptr, name: Str) -> Ptr;
    fn dlclose(lib: Ptr) -> c_int;
}
struct Library(Ptr);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            dlclose(self.0);
        }
    }
}

macro_rules! gio {
    ($(fn $name:ident($($arg:ty),*) -> $ret:ty;)*) => {
        struct Gio { $( $name: unsafe extern "C" fn($($arg),*) -> $ret, )* _library:Library }
        impl Gio {
            fn load() -> io::Result<Self>{
                // GIO registers process-global GTypes and may retain worker threads. Release this handle but never unload their code (Linux RTLD_NODELETE).
                let lib=Library(unsafe {dlopen(c"libgio-2.0.so.0".as_ptr(),2|0x1000)});
                if lib.0.is_null(){std::mem::forget(lib);return Err(unsupported("GIO is unavailable"));}
                Ok(Self { $($name:{
                    let p=unsafe{dlsym(lib.0,concat!(stringify!($name),"\0").as_ptr().cast())};
                    if p.is_null(){return Err(unsupported("GIO is missing a required desktop bus operation"));}
                    unsafe {std::mem::transmute::<Ptr,unsafe extern "C" fn($($arg),*) -> $ret>(p)}
                },)* _library:lib })
            }
        }
    };
}
gio! {
    fn g_main_context_new()->Ptr;
    fn g_main_context_push_thread_default(Ptr)->();
    fn g_main_context_pop_thread_default(Ptr)->();
    fn g_main_context_unref(Ptr)->();
    fn g_main_context_iteration(Ptr,c_int)->c_int;
    fn g_main_context_wakeup(Ptr)->();
    fn g_timeout_source_new(c_uint)->Ptr;
    fn g_source_set_callback(Ptr,unsafe extern "C" fn(Ptr)->c_int,Ptr,Ptr)->();
    fn g_source_attach(Ptr,Ptr)->c_uint;
    fn g_source_unref(Ptr)->();
    fn g_source_destroy(Ptr)->();
    fn g_cancellable_new()->Ptr;
    fn g_cancellable_cancel(Ptr)->();
    fn g_dbus_connection_new_for_address_sync(Str,c_uint,Ptr,Ptr,*mut Ptr)->Ptr;
    fn g_dbus_connection_get_unique_name(Ptr)->Str;
    fn g_dbus_connection_set_exit_on_close(Ptr,c_int)->();
    fn g_dbus_connection_is_closed(Ptr)->c_int;
    fn g_dbus_connection_call_sync(Ptr,Str,Str,Str,Str,Ptr,Ptr,c_uint,c_int,Ptr,*mut Ptr)->Ptr;
    fn g_dbus_connection_signal_subscribe(Ptr,Str,Str,Str,Str,Str,c_uint,Signal,Ptr,Ptr)->c_uint;
    fn g_dbus_connection_signal_unsubscribe(Ptr,c_uint)->();
    fn g_dbus_connection_close(Ptr,Ptr,Ptr,Ptr)->();
    fn g_dbus_connection_close_sync(Ptr,Ptr,*mut Ptr)->c_int;
    fn g_dbus_connection_emit_signal(Ptr,Str,Str,Str,Str,Ptr,*mut Ptr)->c_int;
    fn g_object_unref(Ptr)->();
    fn g_variant_parse(Ptr,Str,Str,*mut Str,*mut Ptr)->Ptr;
    fn g_variant_unref(Ptr)->();
    fn g_variant_ref(Ptr)->Ptr;
    fn g_variant_take_ref(Ptr)->Ptr;
    fn g_variant_n_children(Ptr)->usize;
    fn g_variant_get_type_string(Ptr)->Str;
    fn g_variant_get_child_value(Ptr,usize)->Ptr;
    fn g_variant_lookup_value(Ptr,Str,Ptr)->Ptr;
    fn g_variant_get_string(Ptr,*mut usize)->Str;
    fn g_variant_get_uint32(Ptr)->u32;
    fn g_variant_get_uint64(Ptr)->u64;
    fn g_variant_get_double(Ptr)->f64;
    fn g_variant_get_int32(Ptr)->i32;
    fn g_variant_get_boolean(Ptr)->c_int;
    fn g_dbus_node_info_new_for_xml(Str,*mut Ptr)->Ptr;
    fn g_dbus_node_info_lookup_interface(Ptr,Str)->Ptr;
    fn g_dbus_node_info_unref(Ptr)->();
    fn g_dbus_connection_register_object(Ptr,Str,Ptr,*const VTable,Ptr,Ptr,*mut Ptr)->c_uint;
    fn g_dbus_connection_unregister_object(Ptr,c_uint)->c_int;
    fn g_dbus_method_invocation_return_value(Ptr,Ptr)->();
    fn g_dbus_method_invocation_return_dbus_error(Ptr,Str,Str)->();
    fn g_checksum_new(c_int)->Ptr;
    fn g_checksum_update(Ptr,*const u8,isize)->();
    fn g_checksum_get_string(Ptr)->Str;
    fn g_checksum_free(Ptr)->();
}

fn unsupported(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, reason)
}
fn bad() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Unexpected desktop portal response",
    )
}
fn c(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(io::Error::other)
}
unsafe fn text<'a>(p: Str) -> io::Result<&'a str> {
    if p.is_null() {
        return Err(bad());
    }
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .map_err(io::Error::other)
}
struct Variant<'a>(&'a Gio, Ptr);
impl Drop for Variant<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.g_variant_unref)(self.1) }
    }
}
impl<'a> Variant<'a> {
    fn parse(g: &'a Gio, value: &str) -> io::Result<Self> {
        let value = c(value)?;
        let parsed = Self::wrap(g, unsafe {
            (g.g_variant_parse)(null_mut(), value.as_ptr(), null(), null_mut(), null_mut())
        })?;
        unsafe { (g.g_variant_take_ref)(parsed.1) };
        Ok(parsed)
    }

    fn wrap(g: &'a Gio, p: Ptr) -> io::Result<Self> {
        if p.is_null() {
            Err(bad())
        } else {
            Ok(Self(g, p))
        }
    }
    fn kind(&self) -> &str {
        unsafe { text((self.0.g_variant_get_type_string)(self.1)) }.unwrap_or("")
    }
    fn len(&self) -> usize {
        unsafe { (self.0.g_variant_n_children)(self.1) }
    }
    fn child(&self, n: usize) -> io::Result<Self> {
        if !matches!(
            self.kind().as_bytes().first(),
            Some(b'(' | b'a' | b'{' | b'v')
        ) || n >= self.len()
        {
            return Err(bad());
        }
        Self::wrap(self.0, unsafe {
            (self.0.g_variant_get_child_value)(self.1, n)
        })
    }
    fn field(&self, key: &CStr) -> io::Result<Self> {
        if self.kind() != "a{sv}" {
            return Err(bad());
        }
        Self::wrap(self.0, unsafe {
            (self.0.g_variant_lookup_value)(self.1, key.as_ptr(), null_mut())
        })
    }
    fn string(&self) -> io::Result<&str> {
        if !matches!(self.kind(), "s" | "o") {
            return Err(bad());
        }
        unsafe { text((self.0.g_variant_get_string)(self.1, null_mut())) }
    }
    fn rows(&self) -> io::Result<Vec<(String, String)>> {
        if self.kind() != "a(sa{sv})" || self.len() > 64 {
            return Err(bad());
        }
        (0..self.len())
            .map(|i| {
                let row = self.child(i)?;
                Ok((
                    row.child(0)?.string()?.to_owned(),
                    row.child(1)?
                        .field(c"trigger_description")?
                        .string()?
                        .to_owned(),
                ))
            })
            .collect()
    }
}

struct Received {
    path: String,
    member: String,
    body: Ptr,
}
struct Inbox<'a> {
    gio: &'a Gio,
    queue: RefCell<VecDeque<Received>>,
    overflow: std::cell::Cell<bool>,
}
unsafe extern "C" fn signal(_: Ptr, _: Str, path: Str, _: Str, member: Str, body: Ptr, data: Ptr) {
    // Only this private GMainContext invokes the callback. No RefCell borrow is held across an iteration.
    let inbox = unsafe { &*data.cast::<Inbox<'_>>() };
    let mut queue = inbox.queue.borrow_mut();
    if queue.len() >= 128 {
        inbox.overflow.set(true);
        return;
    }
    if let (Ok(path), Ok(member)) = unsafe { (text(path), text(member)) } {
        queue.push_back(Received {
            path: path.into(),
            member: member.into(),
            body: unsafe { (inbox.gio.g_variant_ref)(body) },
        });
    }
}

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

#[derive(Default)]
struct Stop {
    requested: AtomicBool,
    cancel: std::sync::Mutex<Option<(usize, unsafe extern "C" fn(Ptr))>>,
}
impl Stop {
    fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }
    fn stop(&self) {
        self.requested.store(true, Ordering::Release);
        if let Ok(guard) = self.cancel.lock()
            && let Some((ptr, cancel)) = *guard
        {
            unsafe {
                cancel(ptr as Ptr);
            }
        }
    }
}
unsafe extern "C" fn heartbeat(_: Ptr) -> c_int {
    1
}
struct Bus<'a> {
    gio: &'a Gio,
    conn: Ptr,
    context: Ptr,
    cancel: Ptr,
    inbox: Box<Inbox<'a>>,
    subs: RefCell<Vec<u32>>,
    stop: &'a Stop,
}
impl Drop for Bus<'_> {
    fn drop(&mut self) {
        unsafe {
            for id in self.subs.get_mut().drain(..) {
                (self.gio.g_dbus_connection_signal_unsubscribe)(self.conn, id);
            }
            if !self.conn.is_null() {
                (self.gio.g_dbus_connection_close)(self.conn, null_mut(), null_mut(), null_mut());
                (self.gio.g_object_unref)(self.conn);
            }
            if let Ok(mut cancel) = self.stop.cancel.lock() {
                *cancel = None;
            }
            (self.gio.g_object_unref)(self.cancel);
            while let Some(s) = self.inbox.queue.get_mut().pop_front() {
                (self.gio.g_variant_unref)(s.body);
            }
            (self.gio.g_main_context_pop_thread_default)(self.context);
            (self.gio.g_main_context_unref)(self.context);
        }
    }
}
impl<'a> Bus<'a> {
    fn connect(gio: &'a Gio, address: &str, stop: &'a Stop) -> io::Result<Self> {
        let addr = c(address)?;
        let context = unsafe { (gio.g_main_context_new)() };
        if context.is_null() {
            return Err(bad());
        }
        unsafe {
            (gio.g_main_context_push_thread_default)(context);
        }
        let cancel = unsafe { (gio.g_cancellable_new)() };
        let mut bus = Self {
            gio,
            context,
            cancel,
            conn: null_mut(),
            inbox: Box::new(Inbox {
                gio,
                queue: RefCell::default(),
                overflow: Default::default(),
            }),
            subs: RefCell::default(),
            stop,
        };
        *stop.cancel.lock().map_err(|_| bad())? = Some((cancel as usize, gio.g_cancellable_cancel));
        if stop.requested() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        bus.conn = unsafe {
            (gio.g_dbus_connection_new_for_address_sync)(
                addr.as_ptr(),
                1 | 8,
                null_mut(),
                cancel,
                null_mut(),
            )
        };
        if bus.conn.is_null() {
            return Err(unsupported("Could not connect to the local session bus"));
        }
        unsafe {
            (gio.g_dbus_connection_set_exit_on_close)(bus.conn, 0);
            let timer = (gio.g_timeout_source_new)(500);
            (gio.g_source_set_callback)(timer, heartbeat, null_mut(), null_mut());
            (gio.g_source_attach)(timer, context);
            (gio.g_source_unref)(timer);
        }
        Ok(bus)
    }
    fn call(
        &self,
        to: &str,
        path: &str,
        iface: &str,
        method: &str,
        args: &str,
    ) -> io::Result<Variant<'a>> {
        let args = Variant::parse(self.gio, args)?;
        let response = unsafe {
            (self.gio.g_dbus_connection_call_sync)(
                self.conn,
                c(to)?.as_ptr(),
                c(path)?.as_ptr(),
                c(iface)?.as_ptr(),
                c(method)?.as_ptr(),
                args.1,
                null_mut(),
                0,
                1500,
                self.cancel,
                null_mut(),
            )
        };
        if response.is_null() {
            return Err(unsupported(&format!(
                "Desktop bus did not acknowledge {method}"
            )));
        }
        Ok(Variant(self.gio, response))
    }
    fn watch(
        &self,
        to: &str,
        path: &str,
        iface: &str,
        member: Option<&str>,
        arg0: Option<&str>,
    ) -> io::Result<u32> {
        let member = member.map(c).transpose()?;
        let arg0 = arg0.map(c).transpose()?;
        let id = unsafe {
            (self.gio.g_dbus_connection_signal_subscribe)(
                self.conn,
                c(to)?.as_ptr(),
                c(iface)?.as_ptr(),
                member.as_ref().map_or(null(), |s| s.as_ptr()),
                c(path)?.as_ptr(),
                arg0.as_ref().map_or(null(), |s| s.as_ptr()),
                0,
                signal,
                (&*self.inbox as *const Inbox<'_>).cast_mut().cast(),
                null_mut(),
            )
        };
        if id == 0 {
            return Err(bad());
        }
        self.subs.borrow_mut().push(id);
        Ok(id)
    }
    fn unwatch(&self, id: u32) {
        self.subs.borrow_mut().retain(|&active| active != id);
        unsafe { (self.gio.g_dbus_connection_signal_unsubscribe)(self.conn, id) };
    }
    fn next(&self, deadline: Option<Instant>) -> io::Result<(String, String, Variant<'a>)> {
        loop {
            if self.stop.requested() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.inbox.overflow.get()
                || unsafe { (self.gio.g_dbus_connection_is_closed)(self.conn) } != 0
            {
                return Err(unsupported("Desktop bus closed or events were lost"));
            }
            if deadline.is_some_and(|time| Instant::now() >= time) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Some(msg) = self.inbox.queue.borrow_mut().pop_front() {
                let body = Variant(self.gio, msg.body);
                if msg.member == "Closed" || msg.member == "NameOwnerChanged" {
                    return Err(unsupported(
                        "Desktop portal session closed or changed owner",
                    ));
                }
                return Ok((msg.path, msg.member, body));
            }
            unsafe {
                (self.gio.g_main_context_iteration)(self.context, 1);
            }
        }
    }
    fn request(
        &mut self,
        owner: &str,
        expected: &str,
        method: &str,
        args: &str,
    ) -> io::Result<Variant<'a>> {
        self.watch(
            owner,
            expected,
            "org.freedesktop.portal.Request",
            Some("Response"),
            None,
        )?;
        let reply = self.call(owner, ROOT, IFACE, method, args)?;
        if reply.child(0)?.string()? != expected {
            return Err(bad());
        }
        let deadline = Some(Instant::now() + Duration::from_secs(120));
        loop {
            let (path, signal, body) = self.next(deadline)?;
            if path == expected && signal == "Response" {
                if body.kind() != "(ua{sv})" {
                    return Err(bad());
                }
                accepted_response(unsafe { (self.gio.g_variant_get_uint32)(body.child(0)?.1) })?;
                return body.child(1);
            }
        }
    }
}

fn serve(address: &str, bindings: Bindings, sink: &EventSink, stop: &Stop) -> io::Result<()> {
    let gio = Gio::load()?;
    let mut bus = Bus::connect(&gio, address, stop)?;
    // A fresh private bus connection gives the deterministic request/session tokens a unique prefix. Resolve and watch the actual service owner; never accept signals from another session or a restarted portal.
    bus.call(
        DESKTOP,
        ROOT,
        "org.freedesktop.DBus.Properties",
        "Get",
        "('org.freedesktop.portal.GlobalShortcuts','version')",
    )?;
    bus.watch(
        DBUS,
        DBUS_PATH,
        DBUS,
        Some("NameOwnerChanged"),
        Some(DESKTOP),
    )?;
    let owner = bus
        .call(
            DBUS,
            DBUS_PATH,
            DBUS,
            "GetNameOwner",
            "('org.freedesktop.portal.Desktop',)",
        )?
        .child(0)?
        .string()?
        .to_owned();
    let unique = unsafe { text((gio.g_dbus_connection_get_unique_name)(bus.conn)) }?
        .strip_prefix(':')
        .ok_or_else(bad)?
        .replace('.', "_");
    if unique.is_empty()
        || !unique
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(bad());
    }
    let req = format!("{ROOT}/request/{unique}");
    let session = format!("{ROOT}/session/{unique}/utterlane");
    let created = bus.request(
        &owner,
        &format!("{req}/create"),
        "CreateSession",
        "({'handle_token': <'create'>, 'session_handle_token': <'utterlane'>},)",
    )?;
    if created.field(c"session_handle")?.string()? != session {
        return Err(bad());
    }
    bus.watch(
        &owner,
        &session,
        "org.freedesktop.portal.Session",
        Some("Closed"),
        None,
    )?;
    for member in ["Activated", "Deactivated", "ShortcutsChanged"] {
        bus.watch(&owner, ROOT, IFACE, Some(member), None)?;
    }
    let rows = COMMANDS.into_iter()
        .filter_map(|(id, s)| {
            let chord = bindings.get(s)?;
            Some(format!(
                "('{id}',{{'description': <'{}'>,'preferred_trigger': <'{}'>}})",
                s.label(),
                trigger(chord)
            ))
        })
        .collect::<Vec<_>>()
        .join(",");
    let args = format!("(objectpath '{session}',[{rows}],'',{{'handle_token': <'bind'>}})");
    let result = bus.request(&owner, &format!("{req}/bind"), "BindShortcuts", &args)?;
    let mut grants = Grants::new(session, bindings);
    let failures = grants.update(&result.field(c"shortcuts")?.rows()?);
    sink.send(PlatformEvent::ShortcutStatus(failures));
    loop {
        let (path, signal, body) = bus.next(None)?;
        if path != ROOT || body.child(0)?.string()? != grants.session {
            continue;
        }
        match signal.as_str() {
            "ShortcutsChanged" if body.kind() == "(oa(sa{sv}))" => {
                sink.send(PlatformEvent::ShortcutStatus(
                    grants.update(&body.child(1)?.rows()?),
                ));
            }
            "Activated" | "Deactivated" if body.kind() == "(osta{sv})" => {
                let id = body.child(1)?;
                if let Some(event) = grants.activation(
                    body.child(0)?.string()?,
                    id.string()?,
                    signal == "Activated",
                ) {
                    sink.send(event);
                }
            }
            _ => {}
        }
    }
}

pub(crate) struct Worker {
    stop: Arc<Stop>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Worker {
    pub(crate) fn start(bindings: Bindings, sink: EventSink, tray_mode: bool) -> io::Result<Self> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .map_err(|_| unsupported("No local desktop session bus"))?;
        if !local_session(&address) {
            return Err(unsupported(
                "Global shortcuts require a local desktop session bus",
            ));
        }
        let stop = Arc::new(Stop::default());
        let cancel = stop.clone();
        let thread = thread::Builder::new()
            .name(
                if tray_mode {
                    "desktop-tray"
                } else {
                    "portal-shortcuts"
                }
                .into(),
            )
            .spawn(move || {
                if tray_mode {
                    let _ = tray::serve(&address, &sink, &cancel);
                    return;
                }
                if let Err(e) = serve(&address, bindings, &sink, &cancel)
                    && !cancel.requested()
                {
                    sink.send(PlatformEvent::ShortcutStatus(
                        Shortcut::ALL.map(|s| (s, e.to_string())).to_vec(),
                    ));
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
