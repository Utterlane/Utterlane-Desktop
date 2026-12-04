//! Shared private GIO session-bus publisher. Renderers receive only the fixed v1 HUD presentation.
use super::*;
use crate::gnome_hud::{
    self as hud, Credentials, Endpoint, Event, Frame, Identity, Keyboard, Meter, NAME, Open,
    OwnerLoss, Receipt, Renderer, SHELL, Snapshot, View,
};
use std::{
    fs::{self, File},
    io::Read,
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Mutex,
};

mod helper;
mod wire;
#[cfg(feature = "wlroots-hud")]
mod wlroots_client;

#[cfg(feature = "wlroots-hud")]
pub use wlroots_client::{Client, CompositorPeer, Parent, Presentation};

const PATH: &CStr = c"/io/github/lrq3000/Utterlane/Hud";
const EXTENSIONS: &str = "org.gnome.Shell.Extensions";
const EXT_PATHS: [&str; 2] = ["/org/gnome/Shell", "/org/gnome/Shell/Extensions"];
const UUID: &str = "utterlane-hud@utterlane.github.io";

type Render = dyn FnMut(&Snapshot, &Meter, View, Instant) -> (Frame, Option<Instant>) + Send;
type Events = dyn Fn(Event) -> bool + Send;

#[derive(Clone, Debug)]
pub struct DisplayIdentity(Arc<OwnedFd>);

impl DisplayIdentity {
    pub fn from_window(
        window: &(impl raw_window_handle::HasDisplayHandle + ?Sized),
    ) -> io::Result<Self> {
        use raw_window_handle::RawDisplayHandle;
        let display = window.display_handle().map_err(io::Error::other)?;
        let RawDisplayHandle::Wayland(display) = display.as_raw() else {
            return Err(unsupported("The workspace is not on a Wayland connection"));
        };
        // Winit supplies a live libwayland wl_display here. Use that socket, not a reconstruction from environment variables: an inherited WAYLAND_SOCKET can select a different compositor.
        let library = Library(unsafe { dlopen(c"libwayland-client.so.0".as_ptr(), 2) });
        if library.0.is_null() {
            std::mem::forget(library);
            return Err(unsupported(
                "The workspace Wayland connection could not be verified",
            ));
        }
        let function = unsafe { dlsym(library.0, c"wl_display_get_fd".as_ptr()) };
        if function.is_null() {
            return Err(unsupported(
                "The workspace Wayland socket could not be verified",
            ));
        }
        let get_fd =
            unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn(Ptr) -> c_int>(function) };
        let fd = unsafe { get_fd(display.display.as_ptr()) };
        if fd < 0 {
            return Err(bad());
        }
        let fd = rustix::io::fcntl_dupfd_cloexec(unsafe { BorrowedFd::borrow_raw(fd) }, 0)?;
        let identity = Self(Arc::new(fd));
        identity
            .credentials()
            .ok_or_else(|| unsupported("The workspace Wayland peer could not be verified"))?;
        Ok(identity)
    }

    fn credentials(&self) -> Option<Credentials> {
        self.connected().then_some(())?;
        let peer = rustix::net::sockopt::socket_peercred(&*self.0).ok()?;
        Some(Credentials {
            uid: peer.uid.as_raw(),
            pid: peer.pid.as_raw_nonzero().get().try_into().ok()?,
        })
    }

    fn connected(&self) -> bool {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        poll(
            &mut [PollFd::new(&*self.0, PollFlags::RDHUP)],
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            }),
        ) == Ok(0)
    }
}

struct Mailbox {
    presentation: (Snapshot, Meter),
    version: u64,
    probe: bool,
    wake: Option<(usize, unsafe extern "C" fn(Ptr))>,
}

/// One private worker for this HUD. The Iced loop supplies the newest presentation without blocking on the compositor or animation.
pub struct Publisher {
    mailbox: Arc<Mutex<Mailbox>>,
    stop: Arc<Stop>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Publisher {
    pub fn start(
        renderer: Renderer,
        helper_root: PathBuf,
        display: DisplayIdentity,
        snapshot: Snapshot,
        meter: Meter,
        mut render: impl FnMut(&Snapshot, &Meter, View, Instant) -> (Frame, Option<Instant>)
        + Send
        + 'static,
        events: impl Fn(Event) -> bool + Send + 'static,
    ) -> io::Result<Self> {
        if renderer == Renderer::Wlroots && !cfg!(feature = "wlroots-hud") {
            return Err(unsupported(
                "The wlroots floating component is unavailable in this build",
            ));
        }
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .map_err(|_| unsupported("No local HUD session bus"))?;
        if !local_session(&address) {
            return Err(unsupported(
                "The floating controls require one local Unix session bus",
            ));
        }
        let stop = Arc::new(Stop::default());
        let mailbox = Arc::new(Mutex::new(Mailbox {
            presentation: (snapshot, meter),
            version: 1,
            probe: false,
            wake: None,
        }));
        let worker_mailbox = mailbox.clone();
        let cancel = stop.clone();
        let thread = thread::Builder::new()
            .name("wayland-hud".into())
            .spawn(move || {
                if let Err(reason) = serve(
                    &address,
                    renderer,
                    helper_root,
                    &display,
                    &worker_mailbox,
                    &cancel,
                    &mut render,
                    &events,
                ) && !cancel.requested()
                {
                    events(Event::Unavailable(reason));
                }
            })?;
        Ok(Self {
            mailbox,
            stop,
            thread: Some(thread),
        })
    }

    pub fn present(&self, snapshot: Snapshot, meter: Meter) {
        let mut mailbox = self.mailbox.lock().unwrap();
        if mailbox.presentation.0 != snapshot || mailbox.presentation.1 != meter {
            mailbox.presentation = (snapshot, meter);
            mailbox.version += 1;
            wake(&mailbox);
        }
    }

    pub fn running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    pub fn probe_view(&self) {
        let mut mailbox = self.mailbox.lock().unwrap();
        mailbox.probe = true;
        wake(&mailbox);
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.stop.stop();
        wake(&self.mailbox.lock().unwrap());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn wake(mailbox: &Mailbox) {
    if let Some((context, wakeup)) = mailbox.wake {
        // The worker clears the pointer while holding this same lock, before destroying its context.
        unsafe { wakeup(context as Ptr) };
    }
}

struct WakeRegistration<'a>(&'a Mutex<Mailbox>);
impl Drop for WakeRegistration<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().wake = None;
    }
}

struct Broker<'a> {
    bus: &'a Bus<'a>,
    display: &'a DisplayIdentity,
    digest: Option<&'a str>,
    package_watch: RefCell<Option<OwnedFd>>,
    helper: RefCell<Option<helper::Launcher>>,
}

impl Identity for Broker<'_> {
    fn owner(&self, name: &str) -> Option<String> {
        let reply = self
            .bus
            .call(
                DBUS,
                DBUS_PATH,
                DBUS,
                "GetNameOwner",
                &format!("({},)", wire::quote(name)),
            )
            .ok()?;
        (reply.kind() == "(s)").then_some(())?;
        Some(reply.child(0).ok()?.string().ok()?.into())
    }

    fn credentials(&self, sender: &str) -> Option<Credentials> {
        let reply = self
            .bus
            .call(
                DBUS,
                DBUS_PATH,
                DBUS,
                "GetConnectionCredentials",
                &format!("({},)", wire::quote(sender)),
            )
            .ok()?;
        (reply.kind() == "(a{sv})").then_some(())?;
        let fields = reply.child(0).ok()?;
        Some(Credentials {
            uid: wire::uint32(&fields.field(c"UnixUserID").ok()?).ok()?,
            pid: wire::uint32(&fields.field(c"ProcessID").ok()?).ok()?,
        })
    }

    fn compositor(&self) -> Option<Credentials> {
        self.display.credentials()
    }

    fn approved_shell(&self, pid: u32) -> bool {
        // An argv, process name, same UID or claimed path is insufficient. Compare the running inode to the trusted system package inode.
        let Ok(applied) = fs::metadata(format!("/proc/{pid}/exe")) else {
            return false;
        };
        fs::metadata("/usr/bin/gnome-shell").is_ok_and(|installed| {
            installed.is_file()
                && installed.uid() == 0
                && installed.mode() & 0o022 == 0
                && installed.dev() == applied.dev()
                && installed.ino() == applied.ino()
        })
    }

    fn paired_extension(&self, owner: &str) -> bool {
        // Query the attested Shell directly. Never activate or trust a separate process which claims the extension service name.
        let args = format!("('{UUID}',)");
        let Some(reply) = EXT_PATHS.iter().find_map(|path| {
            self.bus
                .call(owner, path, EXTENSIONS, "GetExtensionInfo", &args)
                .ok()
        }) else {
            return false;
        };
        (|| -> Option<()> {
            (reply.kind() == "(a{sv})").then_some(())?;
            let info = reply.child(0).ok()?;
            extension_enabled(&info).then_some(())?;
            let path = info.field(c"path").ok()?;
            let directory = Path::new(path.string().ok()?);
            (directory.is_absolute() && directory.file_name()?.to_str()? == UUID).then_some(())?;
            use rustix::fs::{Mode, OFlags, inotify, open, openat};
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let directory = open(directory, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
            let watch =
                inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)
                    .ok()?;
            use inotify::WatchFlags as Watch;
            inotify::add_watch(
                &watch,
                format!("/proc/self/fd/{}", directory.as_raw_fd()),
                Watch::MODIFY
                    | Watch::ATTRIB
                    | Watch::CLOSE_WRITE
                    | Watch::MOVED_FROM
                    | Watch::MOVED_TO
                    | Watch::CREATE
                    | Watch::DELETE
                    | Watch::DELETE_SELF
                    | Watch::MOVE_SELF,
            )
            .ok()?;
            let read = |name: &str| -> Option<Vec<u8>> {
                // Refuse special files, links and unbounded reads even within the candidate extension directory.
                let file = File::from(
                    openat(&directory, name, flags | OFlags::NONBLOCK, Mode::empty()).ok()?,
                );
                file.metadata().ok()?.is_file().then_some(())?;
                inotify::add_watch(
                    &watch,
                    format!("/proc/self/fd/{}", file.as_raw_fd()),
                    Watch::MODIFY
                        | Watch::ATTRIB
                        | Watch::CLOSE_WRITE
                        | Watch::DELETE_SELF
                        | Watch::MOVE_SELF,
                )
                .ok()?;
                let mut bytes = Vec::new();
                file.take(128 * 1024 + 1).read_to_end(&mut bytes).ok()?;
                (bytes.len() <= 128 * 1024).then_some(bytes)
            };
            (hud::matches_package(read, self.digest?) && unchanged_package(&watch)).then_some(())?;
            self.package_watch.replace(Some(watch));
            Some(())
        })()
        .is_some()
    }

    fn launched_helper(&self, renderer: Renderer, sender: &str, credential: Credentials) -> bool {
        self.helper
            .borrow_mut()
            .as_mut()
            .is_some_and(|launcher| launcher.authorizes(renderer, sender, credential))
    }
}

fn unchanged_package(watch: &OwnedFd) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    // Nothing needs to consume events: any write, replacement, lost watch or overflow invalidates this exact verified installation.
    poll(
        &mut [PollFd::new(watch, PollFlags::IN)],
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }),
    ) == Ok(0)
}

fn extension_enabled(info: &Variant<'_>) -> bool {
    let Ok(state) = info.field(c"state") else {
        return false;
    };
    match state.kind() {
        "d" => unsafe { (state.0.g_variant_get_double)(state.1) == 1.0 },
        "i" => unsafe { (state.0.g_variant_get_int32)(state.1) == 1 },
        "u" => unsafe { (state.0.g_variant_get_uint32)(state.1) == 1 },
        _ => false,
    }
}

struct Checksum<'a>(&'a Gio, Ptr);
impl Drop for Checksum<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.g_checksum_free)(self.1) };
    }
}

fn digest(gio: &Gio, source: impl Read, stop: &Stop, limit: u64) -> io::Result<String> {
    let ptr = unsafe { (gio.g_checksum_new)(2) }; // G_CHECKSUM_SHA256
    if ptr.is_null() {
        return Err(bad());
    }
    let checksum = Checksum(gio, ptr);
    let mut file = source.take(limit + 1);
    let mut buffer = vec![0; 128 * 1024];
    let mut total = 0;
    loop {
        if stop.requested() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let length = file.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        total += length as u64;
        unsafe { (gio.g_checksum_update)(checksum.1, buffer.as_ptr(), length as isize) };
    }
    if total == 0 || total > limit {
        return Err(bad());
    }
    Ok(unsafe { text((gio.g_checksum_get_string)(checksum.1)) }?.into())
}

fn random_hex<const N: usize>() -> io::Result<String> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct State {
    endpoint: Endpoint,
    mailbox_version: u64,
    meter: Meter,
    next_frame: Option<Instant>,
    dirty_frame: bool,
    last_frame: Option<Instant>,
    fatal: Option<&'static str>,
}

struct Service<'a> {
    broker: Broker<'a>,
    owner: &'a str,
    mailbox: &'a Mutex<Mailbox>,
    events: &'a Events,
    renderer: Renderer,
    state: RefCell<State>,
}

impl Service<'_> {
    fn check_transport(&self, state: &mut State) -> Result<(), &'static str> {
        if let Some(reason) = state.fatal {
            return Err(reason);
        }
        let result = self.poll_transport(state);
        if let Err(reason) = result {
            state.fatal = Some(reason);
            self.retire(state, reason);
        }
        result
    }

    fn poll_transport(&self, state: &mut State) -> Result<(), &'static str> {
        let bus = self.broker.bus;
        if !self.broker.display.connected() {
            return Err("The workspace Wayland connection closed");
        }
        if bus.inbox.overflow.get()
            || unsafe { (bus.gio.g_dbus_connection_is_closed)(bus.conn) } != 0
        {
            return Err("The HUD session bus disconnected");
        }
        while let Some(message) = bus.inbox.queue.borrow_mut().pop_front() {
            let body = Variant(bus.gio, message.body);
            match message.member.as_str() {
                "NameOwnerChanged" if body.kind() == "(sss)" => {
                    let name = body.child(0).ok();
                    let old = body.child(1).ok();
                    if self.renderer == Renderer::Kde
                        && name.as_ref().and_then(|name| name.string().ok()) == Some(helper::LOCKER)
                    {
                        return Err("The Plasma screen locker changed its session bus owner");
                    }
                    let lost = name.as_ref().zip(old.as_ref()).and_then(|(name, old)| {
                        state.endpoint.owner_lost(
                            name.string().ok()?,
                            old.string().ok()?,
                            self.owner,
                        )
                    });
                    match lost {
                        Some(OwnerLoss::Publisher) => {
                            return Err("The HUD publisher lost its bus name");
                        }
                        Some(OwnerLoss::Renderer) => {
                            let reason = if self.renderer.uses_helper() {
                                helper::LOST
                            } else {
                                "GNOME Shell changed its session bus owner"
                            };
                            self.retire(state, reason);
                        }
                        _ => {}
                    }
                }
                "ExtensionStateChanged"
                    if !body.child(1).is_ok_and(|info| extension_enabled(&info)) =>
                {
                    self.retire(state, "The GNOME HUD extension is no longer enabled");
                }
                "ExtensionStatusChanged"
                    if !body.child(1).is_ok_and(|status| {
                        status.kind() == "i"
                            && unsafe { (status.0.g_variant_get_int32)(status.1) } == 1
                    }) =>
                {
                    self.retire(state, "The GNOME HUD extension is no longer enabled");
                }
                "ActiveChanged" if self.renderer == Renderer::Kde => {
                    let locked = body
                        .child(0)
                        .and_then(|value| wire::boolean(&value))
                        .map_err(|_| "The Plasma screen lock could not be verified")?;
                    if let Some(launcher) = self.broker.helper.borrow_mut().as_mut() {
                        launcher.set_locked(locked);
                    }
                    if locked {
                        self.end_helper(state, helper::LOCKED);
                    }
                }
                _ => {}
            }
        }
        if self.renderer == Renderer::Gnome
            && state.endpoint.owner().is_some()
            && !self
                .broker
                .package_watch
                .borrow()
                .as_ref()
                .is_some_and(unchanged_package)
        {
            self.retire(state, "The installed GNOME HUD package changed");
        }
        if self.renderer.uses_helper() {
            let visible = self.mailbox.lock().unwrap().presentation.0.visible;
            let changed = self
                .broker
                .helper
                .borrow_mut()
                .as_mut()
                .expect("HUD launcher is initialized before serving")
                .refresh(&self.broker, self.owner, visible)?;
            match changed {
                Some(helper::Change::Replace(reason)) => self.end_helper(state, reason),
                Some(helper::Change::Disconnect) => {
                    self.retire(state, helper::LOST);
                }
                None => {}
            }
            if state
                .endpoint
                .notification_deadline()
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err("The Wayland floating component did not acknowledge a view update");
            }
        }
        Ok(())
    }

    fn end_helper(&self, state: &mut State, reason: &'static str) {
        // Invalidate queued commands before closing the old process and attempting a fresh launch.
        if !self.retire(state, reason) {
            (self.events)(Event::Unavailable(reason));
        }
        if let Some(launcher) = self.broker.helper.borrow_mut().as_mut() {
            launcher.stop_helper();
        }
    }

    fn update(&self, state: &mut State) {
        if state.endpoint.owner().is_none() {
            return;
        }
        let mut mailbox = self.mailbox.lock().unwrap();
        if std::mem::take(&mut mailbox.probe) {
            state.endpoint.probe();
        }
        if mailbox.version != state.mailbox_version {
            state.dirty_frame = true;
            state.mailbox_version = mailbox.version;
            state.endpoint.update(mailbox.presentation.0.clone());
            state.meter.clone_from(&mailbox.presentation.1);
        }
    }

    fn retire(&self, state: &mut State, reason: &'static str) -> bool {
        if let Some((destination, token, notify)) = state.endpoint.revoke_peer() {
            self.broker.package_watch.replace(None);
            if let Some(launcher) = self.broker.helper.borrow_mut().as_mut() {
                launcher.disconnected();
                launcher.clear_watch(self.broker.bus);
            }
            // Prompt a still-running peer to Read and unmap on the failed token; never include presentation data.
            if notify {
                let _ = self.changed(&destination, &token);
            }
            state.next_frame = None;
            state.mailbox_version = 0;
            (self.events)(Event::Unavailable(reason));
            true
        } else {
            false
        }
    }

    fn changed(&self, destination: &str, token: &str) -> io::Result<()> {
        let bus = self.broker.bus;
        let body = Variant::parse(bus.gio, &format!("({},)", wire::quote(token)))?;
        let sent = unsafe {
            (bus.gio.g_dbus_connection_emit_signal)(
                bus.conn,
                c(destination)?.as_ptr(),
                PATH.as_ptr(),
                c(NAME)?.as_ptr(),
                c"Changed".as_ptr(),
                body.1,
                null_mut(),
            )
        };
        if sent == 0 { Err(bad()) } else { Ok(()) }
    }

    fn handle(&self, sender: &str, method: &str, args: Variant<'_>) -> io::Result<String> {
        use wire::Request;
        let mut state = self.state.borrow_mut();
        self.check_transport(&mut state).map_err(unsupported)?;
        let now = Instant::now();
        if state
            .endpoint
            .deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            self.retire(&mut state, "The HUD did not confirm its session");
        }
        let call = wire::request(method, &args)?;
        self.update(&mut state);
        if let Request::Open(major, minor, capabilities) = call {
            // A failed attempt from an unrelated process never disturbs the working presentation.
            let caps: Vec<_> = capabilities.iter().map(String::as_str).collect();
            if self.renderer.uses_helper() && state.endpoint.owner().is_some() {
                return Err(unsupported("A Wayland HUD session is already open"));
            }
            let token = random_hex::<24>()?;
            let open = Open {
                publisher: self.owner,
                sender,
                version: (major, minor),
                capabilities: &caps,
            };
            if !state
                .endpoint
                .open(open, &self.broker, token.clone(), Instant::now())
            {
                if state.endpoint.owner() == Some(sender) {
                    self.retire(&mut state, "The HUD integration could not be verified");
                }
                return Err(unsupported("Unverified HUD"));
            }
            if let Some(launcher) = self.broker.helper.borrow_mut().as_mut()
                && let Err(error) = launcher.watch_peer(self.broker.bus, sender)
            {
                state.endpoint.revoke_peer();
                return Err(error);
            }
            self.check_transport(&mut state).map_err(unsupported)?;
            if !state.endpoint.authorizes(sender, &token) {
                return Err(unsupported("Unverified HUD"));
            }
            self.update(&mut state);
            // A replacement session may Open before the app has processed the old session's loss. It must not inherit a focus request.
            if let Some(serial) = state.endpoint.disarm_keyboard() {
                (self.events)(Event::KeyboardLost(serial));
            }
            state.next_frame = None;
            state.dirty_frame = true;
            return Ok(format!(
                "({}, {})",
                wire::quote(&token),
                wire::snapshot(&state.endpoint.state)
            ));
        }
        let attached = state.endpoint.attached();
        if let Request::Read(token, ..) | Request::Command(token, ..) = &call
            && state.endpoint.authorizes(sender, token)
            && (self
                .broker
                .owner(self.renderer.renderer_name(sender))
                .as_deref()
                != Some(sender)
                || self.broker.owner(NAME).as_deref() != Some(self.owner))
        {
            self.retire(&mut state, "The HUD bus ownership changed");
            return Err(unsupported("The HUD bus ownership changed"));
        }
        self.check_transport(&mut state).map_err(unsupported)?;
        let now = Instant::now();
        let reply = match call {
            Request::Read(token, revision, sequence) => {
                let (snapshot, frame) = state
                    .endpoint
                    .read(sender, &token, revision, sequence, now)
                    .ok_or_else(bad)?;
                format!(
                    "({}, {})",
                    snapshot.map_or_else(wire::empty, wire::snapshot),
                    frame.map_or_else(wire::empty, wire::frame)
                )
            }
            Request::Report(token, view) => {
                let previous = state.endpoint.view();
                state
                    .endpoint
                    .report(sender, &token, view, now)
                    .ok_or_else(bad)?;
                state.dirty_frame |= previous != state.endpoint.view();
                let snapshot = &state.endpoint.state;
                if snapshot.keyboard_wanted
                    && snapshot.keyboard_serial == view.serial
                    && (!view.mapped
                        || view.keyboard == Keyboard::Unavailable
                        || (self.renderer.uses_helper()
                            && view.keyboard == Keyboard::Inactive
                            && previous.is_some_and(|previous| {
                                previous.serial == view.serial
                                    && previous.keyboard == Keyboard::Focused
                            })))
                {
                    (self.events)(Event::KeyboardLost(view.serial));
                }
                "()".into()
            }
            Request::Close(token) => {
                if !state.endpoint.close(sender, &token) {
                    return Err(bad());
                }
                if let Some(launcher) = self.broker.helper.borrow_mut().as_mut() {
                    launcher.disconnected();
                    launcher.clear_watch(self.broker.bus);
                }
                self.broker.package_watch.replace(None);
                state.mailbox_version = 0;
                state.next_frame = None;
                (self.events)(Event::Unavailable("The HUD was disabled or disconnected"));
                return Ok("()".into());
            }
            Request::Command(token, id, epoch, command) => {
                let result = state
                    .endpoint
                    .command(sender, &token, id, epoch, command, now)
                    .ok_or_else(bad)?;
                let result = if result == Receipt::Dispatch {
                    let current = state.endpoint.command_guard().ok_or_else(bad)?;
                    let result = if (self.events)(Event::Command {
                        command,
                        epoch,
                        current,
                    }) {
                        Receipt::Accepted
                    } else {
                        Receipt::Unavailable
                    };
                    state.endpoint.receipt(id, result);
                    result
                } else {
                    result
                };
                match result {
                    Receipt::Accepted => "('accepted',)",
                    Receipt::Stale => "('stale',)",
                    _ => "('unavailable',)",
                }
                .into()
            }
            Request::Open(..) => unreachable!(),
        };
        if !attached && state.endpoint.attached() {
            if let Some(launcher) = self.broker.helper.borrow_mut().as_mut() {
                launcher.mapped();
            }
            (self.events)(Event::Attached);
        } else if attached && !state.endpoint.attached() && state.endpoint.state.visible {
            (self.events)(Event::Unavailable(
                "The Wayland floating component is not mapped",
            ));
        }
        Ok(reply)
    }
}

static TABLE: VTable = VTable {
    method,
    get: None,
    set: None,
    padding: [0; 8],
};

unsafe extern "C" fn method(
    _: Ptr,
    sender: Str,
    _: Str,
    _: Str,
    member: Str,
    args: Ptr,
    invocation: Ptr,
    user: Ptr,
) {
    let service = unsafe { &*user.cast::<Service<'_>>() };
    let gio = service.broker.bus.gio;
    let result = (|| {
        let args = Variant(gio, unsafe { (gio.g_variant_ref)(args) });
        let reply = service.handle(unsafe { text(sender) }?, unsafe { text(member) }?, args)?;
        Variant::parse(gio, &reply)
    })();
    unsafe {
        if let Ok(value) = result {
            (gio.g_dbus_method_invocation_return_value)(invocation, value.1);
        } else {
            (gio.g_dbus_method_invocation_return_dbus_error)(
                invocation,
                c"io.github.lrq3000.Utterlane.Hud1.Unavailable".as_ptr(),
                c"HUD session unavailable".as_ptr(),
            );
        }
    }
}

struct Registration<'a>(&'a Bus<'a>, u32);
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.gio.g_dbus_connection_unregister_object)(self.0.conn, self.1) };
    }
}

fn serve(
    address: &str,
    renderer: Renderer,
    helper_root: PathBuf,
    display: &DisplayIdentity,
    mailbox: &Mutex<Mailbox>,
    stop: &Stop,
    render: &mut Render,
    events: &Events,
) -> Result<(), &'static str> {
    let gio = Gio::load().map_err(|_| "GIO is unavailable")?;
    // Hash the app for the GNOME paired profile before advertising the name, so Open stays inside the peer's timeout.
    let digest = if renderer == Renderer::Gnome {
        let app = fs::File::open("/proc/self/exe")
            .map_err(|_| "The installed Utterlane executable could not be verified")?;
        Some(
            digest(&gio, app, stop, 256 * 1024 * 1024)
                .map_err(|_| "The installed Utterlane executable could not be verified")?,
        )
    } else {
        None
    };
    let instance = random_hex::<24>().map_err(|_| "Could not create a private HUD session")?;
    let bus = Bus::connect(&gio, address, stop)
        .map_err(|_| "Could not connect to the local HUD session bus")?;
    let external = match renderer {
        Renderer::Gnome => Some(SHELL),
        Renderer::Kde => Some(helper::LOCKER),
        Renderer::Wlroots => None,
    };
    for name in [NAME].into_iter().chain(external) {
        bus.watch(DBUS, DBUS_PATH, DBUS, Some("NameOwnerChanged"), Some(name))
            .map_err(|_| "Could not monitor HUD ownership")?;
    }
    if renderer == Renderer::Gnome {
        for path in EXT_PATHS {
            for member in ["ExtensionStateChanged", "ExtensionStatusChanged"] {
                bus.watch(SHELL, path, EXTENSIONS, Some(member), Some(UUID))
                    .map_err(|_| "Could not monitor the GNOME HUD integration")?;
            }
        }
    } else if renderer == Renderer::Kde {
        bus.watch(
            helper::LOCKER,
            helper::LOCKER_PATH,
            helper::LOCKER,
            Some("ActiveChanged"),
            None,
        )
        .map_err(|_| "Could not monitor the Plasma screen lock")?;
    }
    let owner = unsafe { text((gio.g_dbus_connection_get_unique_name)(bus.conn)) }
        .map_err(|_| "The session bus did not assign a unique publisher name")?;
    let service = Service {
        broker: Broker {
            bus: &bus,
            display,
            digest: digest.as_deref(),
            package_watch: RefCell::new(None),
            helper: RefCell::new(None),
        },
        owner,
        mailbox,
        events,
        renderer,
        state: RefCell::new(State {
            endpoint: Endpoint::for_renderer(instance, renderer),
            mailbox_version: 0,
            meter: Meter::default(),
            next_frame: None,
            dirty_frame: true,
            last_frame: None,
            fatal: None,
        }),
    };
    if renderer.uses_helper() {
        let launcher = helper::Launcher::new(helper_root, &service.broker, owner, renderer)?;
        if launcher.locked() {
            events(Event::Unavailable(helper::LOCKED));
        }
        service.broker.helper.replace(Some(launcher));
    }
    let node = unsafe { (gio.g_dbus_node_info_new_for_xml)(wire::XML.as_ptr(), null_mut()) };
    if node.is_null() {
        return Err("The HUD interface could not be initialized");
    }
    let interface =
        unsafe { (gio.g_dbus_node_info_lookup_interface)(node, c(NAME).unwrap().as_ptr()) };
    let id = unsafe {
        (gio.g_dbus_connection_register_object)(
            bus.conn,
            PATH.as_ptr(),
            interface,
            &TABLE,
            (&service as *const Service<'_>).cast_mut().cast(),
            null_mut(),
            null_mut(),
        )
    };
    unsafe { (gio.g_dbus_node_info_unref)(node) };
    if id == 0 {
        return Err("The HUD interface could not be registered");
    }
    let _registration = Registration(&bus, id);
    let reply = bus
        .call(
            DBUS,
            DBUS_PATH,
            DBUS,
            "RequestName",
            &format!("('{NAME}', uint32 4)"),
        )
        .map_err(|_| "The local bus refused the HUD publisher name")?;
    if reply.child(0).and_then(|value| wire::uint32(&value)).ok() != Some(1) {
        return Err("Another application owns the HUD publisher name");
    }
    mailbox.lock().unwrap().wake = Some((bus.context as usize, gio.g_main_context_wakeup));
    let _wake = WakeRegistration(mailbox);
    while !stop.requested() {
        let now = Instant::now();
        let next = {
            let mut state = service.state.borrow_mut();
            service.check_transport(&mut state)?;
            if state
                .endpoint
                .deadline()
                .is_some_and(|deadline| now >= deadline)
            {
                service.retire(&mut state, "The HUD did not confirm its session");
            }
            service.update(&mut state);
            if let Some(view) = state
                .endpoint
                .view()
                .filter(|view| view.mapped && state.endpoint.state.visible)
            {
                let frame_due = state.next_frame.is_some_and(|next| now >= next);
                let first_allowed = state
                    .last_frame
                    .map_or(now, |last| last + Duration::from_micros(16_667));
                if (state.dirty_frame || frame_due) && now >= first_allowed {
                    let (frame, next) = render(&state.endpoint.state, &state.meter, view, now);
                    state.endpoint.frame(frame);
                    state.next_frame = next;
                    state.last_frame = Some(now);
                    state.dirty_frame = false;
                } else if state.dirty_frame || frame_due {
                    state.next_frame = Some(first_allowed);
                }
            } else {
                state.next_frame = None;
            }
            if let Some((destination, token)) = state.endpoint.notify(now)
                && service.changed(destination, token).is_err()
            {
                service.retire(&mut state, "Could not notify the HUD");
            }
            state
                .next_frame
                .into_iter()
                .chain(state.endpoint.deadline())
                .chain(state.endpoint.notification_deadline())
                .min()
        };
        wait(&bus, next);
    }
    // Closing synchronously on the private worker lets a user-requested retry advertise a fresh owner.
    unsafe { (gio.g_dbus_connection_close_sync)(bus.conn, null_mut(), null_mut()) };
    Ok(())
}

unsafe extern "C" fn once(_: Ptr) -> c_int {
    0
}

fn wait(bus: &Bus<'_>, deadline: Option<Instant>) {
    let gio = bus.gio;
    unsafe {
        let timer = if let Some(deadline) = deadline {
            let ms = deadline
                .saturating_duration_since(Instant::now())
                .as_micros()
                .div_ceil(1000)
                .max(1);
            let source = (gio.g_timeout_source_new)(ms as u32);
            (gio.g_source_set_callback)(source, once, null_mut(), null_mut());
            (gio.g_source_attach)(source, bus.context);
            source
        } else {
            null_mut()
        };
        (gio.g_main_context_iteration)(bus.context, 1);
        if !timer.is_null() {
            (gio.g_source_destroy)(timer);
            (gio.g_source_unref)(timer);
        }
    }
}
