//! Keep the reviewed executable, broker identity and admission generation tied to one launched Wayland HUD child.
use super::*;
use crate::gnome_hud::HelperPeer;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{Dir, Mode, OFlags, inotify, open, openat},
    net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, recv, send, socketpair},
};
use std::{
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
};

const PIN: &str = "trusted-host.sha256";
const RECEIPT: &str = "installed.json";
const MARKER: &str = "enabled";
pub(super) const LOCKER: &str = "org.freedesktop.ScreenSaver";
pub(super) const LOCKER_PATH: &str = "/ScreenSaver";
pub(super) const LOCKED: &str = "The Plasma session is locked";
pub(super) const LOST: &str = "The Wayland floating component disconnected";
const INVALID: &str =
    "The Wayland floating component is missing, disabled or does not match the trusted package";
const STARTUP: Duration = Duration::from_secs(8);
const CLOSE_GRACE: Duration = Duration::from_millis(500);
const OUTPUT_REMOVED: i32 = 75;
const SCREEN_LOCKED: i32 = 76;

const KDE_SOURCES: [(&str, &[u8]); 5] = [
    (
        "manifest.json",
        include_bytes!("../../../../../../native/kde-hud/manifest.json"),
    ),
    (
        "HudView.qml",
        include_bytes!("../../../../../../native/kde-hud/HudView.qml"),
    ),
    (
        "Surface.qml",
        include_bytes!("../../../../../../native/kde-hud/Surface.qml"),
    ),
    (
        "view-state.js",
        include_bytes!("../../../../../../native/kde-hud/view-state.js"),
    ),
    (
        "LICENSE-APACHE",
        include_bytes!("../../../../../LICENSE-APACHE"),
    ),
];

const WLROOTS_SOURCES: [(&str, &[u8]); 3] = [
    (
        "manifest.json",
        include_bytes!("../../../../../../native/wayland-hud/manifest.json"),
    ),
    (
        "LICENSE-GPL",
        include_bytes!("../../../../../../licenses/GPL-3.0-only.txt"),
    ),
    (
        "LICENSE-APACHE",
        include_bytes!("../../../../../LICENSE-APACHE"),
    ),
];

fn payload(
    renderer: Renderer,
) -> (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static [u8])],
) {
    match renderer {
        Renderer::Kde => (
            "io.github.lrq3000.Utterlane.KdeHud",
            "utterlane-kde-hud",
            &KDE_SOURCES,
        ),
        Renderer::Wlroots => (
            "io.github.lrq3000.Utterlane.WlrootsHud",
            "utterlane-wlroots-hud",
            &WLROOTS_SOURCES,
        ),
        Renderer::Gnome => unreachable!("Shell extensions are not launched as children"),
    }
}

const FILE_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);
const DIRECTORY_EVENTS: inotify::WatchFlags = inotify::WatchFlags::DELETE_SELF
    .union(inotify::WatchFlags::MOVE_SELF)
    .union(inotify::WatchFlags::ATTRIB);
const FILE_EVENTS: inotify::WatchFlags = DIRECTORY_EVENTS
    .union(inotify::WatchFlags::MODIFY)
    .union(inotify::WatchFlags::CLOSE_WRITE);

struct Package {
    binary: File,
    watch: OwnedFd,
}

fn watch_fd(watch: &OwnedFd, file: &File, events: inotify::WatchFlags) -> io::Result<()> {
    inotify::add_watch(watch, format!("/proc/self/fd/{}", file.as_raw_fd()), events)?;
    Ok(())
}

fn private_dir(file: &File, uid: u32) -> io::Result<()> {
    let mode = file.metadata()?;
    if mode.uid() != uid || mode.mode() & 0o077 != 0 {
        return Err(bad());
    }
    Ok(())
}

impl Package {
    fn discover(root: &Path, uid: u32, bus: &Bus<'_>, renderer: Renderer) -> io::Result<Self> {
        let (component, host, sources) = payload(renderer);
        if !root.is_absolute() {
            return Err(bad());
        }
        let root = File::from(open(root, FILE_FLAGS | OFlags::DIRECTORY, Mode::empty())?);
        private_dir(&root, uid)?;
        let watch = inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)?;
        watch_fd(&watch, &root, DIRECTORY_EVENTS)?;
        let dir = File::from(openat(
            &root,
            component,
            FILE_FLAGS | OFlags::DIRECTORY,
            Mode::empty(),
        )?);
        private_dir(&dir, uid)?;
        use inotify::WatchFlags as Watch;
        watch_fd(
            &watch,
            &dir,
            FILE_EVENTS | Watch::CREATE | Watch::DELETE | Watch::MOVED_FROM | Watch::MOVED_TO,
        )?;
        for entry in Dir::read_from(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_str().map_err(io::Error::other)?;
            if !matches!(name, "." | ".." | PIN | RECEIPT | MARKER)
                && name != host
                && !sources.iter().any(|(source, _)| *source == name)
            {
                return Err(bad());
            }
        }
        let file = |name| -> io::Result<File> {
            let file = File::from(openat(&dir, name, FILE_FLAGS, Mode::empty())?);
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.uid() != uid || metadata.mode() & 0o6022 != 0 {
                return Err(bad());
            }
            watch_fd(&watch, &file, FILE_EVENTS)?;
            Ok(file)
        };
        let bytes = |name, limit: u64| -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            file(name)?.take(limit + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > limit {
                return Err(bad());
            }
            Ok(bytes)
        };
        let marker = bytes(MARKER, 32)?;
        if marker.len() != 32 || !lower_hex(&marker) {
            return Err(bad());
        }
        let pin = bytes(PIN, 64)?;
        if pin.len() != 64 || !lower_hex(&pin) {
            return Err(bad());
        }
        let receipt = bytes(RECEIPT, 4096)?;
        let receipt = Variant::parse(
            bus.gio,
            std::str::from_utf8(&receipt).map_err(io::Error::other)?,
        )?;
        if receipt.kind() != "a{ss}" || receipt.len() != sources.len() + 1 {
            return Err(bad());
        }
        let recorded = |name: &str, digest: &str| -> io::Result<()> {
            let mut matches = 0;
            for index in 0..receipt.len() {
                let row = receipt.child(index)?;
                if row.child(0)?.string()? == name && row.child(1)?.string()? == digest {
                    matches += 1;
                }
            }
            if matches == 1 { Ok(()) } else { Err(bad()) }
        };
        for &(name, source) in sources {
            let payload = bytes(name, source.len() as u64)?;
            if payload != source {
                return Err(bad());
            }
            recorded(
                name,
                &digest(bus.gio, payload.as_slice(), bus.stop, payload.len() as u64)?,
            )?;
        }
        let binary = file(host)?;
        if binary.metadata()?.mode() & 0o100 == 0 {
            return Err(bad());
        }
        let sha = digest(bus.gio, &binary, bus.stop, 128 * 1024 * 1024)?;
        if sha.as_bytes() != pin {
            return Err(bad());
        }
        recorded(host, &sha)?;
        if !unchanged_package(&watch) {
            return Err(bad());
        }
        Ok(Self { binary, watch })
    }
}

fn lower_hex(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

unsafe extern "C" {
    fn dup2(old: c_int, new: c_int) -> c_int;
}

struct Helper {
    package: Package,
    child: Child,
    lifeline: OwnedFd,
    challenge: String,
    peer: Option<HelperPeer>,
    credentials: Credentials,
    deadline: Option<Instant>,
    revoked: bool,
}

impl Helper {
    fn start(
        root: &Path,
        broker: &Broker<'_>,
        owner: &str,
        uid: u32,
        renderer: Renderer,
    ) -> io::Result<Self> {
        let (component, host, _) = payload(renderer);
        let package = Package::discover(root, uid, broker.bus, renderer)?;
        let display = broker.display.credentials().ok_or_else(bad)?;
        let (lifeline, endpoint) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        let endpoint = rustix::io::fcntl_dupfd_cloexec(endpoint, 4)?;
        let executable = rustix::io::fcntl_dupfd_cloexec(&package.binary, 4)?;
        let challenge = random_hex::<32>()?;
        let hello = format!("{owner} {challenge}");
        if send(
            &lifeline,
            hello.as_bytes(),
            SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
        )? != hello.len()
            || !unchanged_package(&package.watch)
        {
            return Err(bad());
        }
        // Execute the reviewed inode even if the package path was replaced between checking and spawn. Of the launcher descriptors, only the child endpoint (FD 3) survives exec.
        let mut command = Command::new(format!("/proc/self/fd/{}", executable.as_raw_fd()));
        command
            .arg0(root.join(component).join(host))
            .env(
                "UTTERLANE_HUD_COMPOSITOR",
                format!("{}:{}", display.pid, display.uid),
            )
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if renderer == Renderer::Kde {
            command.env("QT_QPA_PLATFORM", "wayland");
        }
        unsafe {
            command.pre_exec(move || {
                if dup2(endpoint.as_raw_fd(), 3) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        let credentials = Credentials {
            uid,
            pid: child.id(),
        };
        Ok(Self {
            package,
            child,
            lifeline,
            challenge,
            peer: None,
            credentials,
            deadline: Some(Instant::now() + STARTUP),
            revoked: false,
        })
    }

    fn authorizes(&mut self, sender: &str, actual: Credentials) -> bool {
        if self.revoked
            || actual != self.credentials
            || !unchanged_package(&self.package.watch)
            || !socket_open(&self.lifeline)
            || !matches!(self.child.try_wait(), Ok(None))
        {
            return false;
        }
        let Ok(expected) = self.package.binary.metadata() else {
            return false;
        };
        let Ok(running) = fs::metadata(format!("/proc/{}/exe", self.child.id())) else {
            return false;
        };
        if (expected.dev(), expected.ino()) != (running.dev(), running.ino()) {
            return false;
        }
        if self.peer.is_none() {
            let mut packet = [0; 320];
            let Ok((_, length)) = recv(
                &self.lifeline,
                &mut packet[..],
                RecvFlags::DONTWAIT | RecvFlags::TRUNC,
            ) else {
                return false;
            };
            if length >= packet.len() {
                return false;
            }
            self.peer = HelperPeer::from_echo(&self.challenge, &packet[..length]);
        }
        self.peer
            .as_ref()
            .is_some_and(|peer| peer.matches(sender, self.credentials, actual))
    }
}

fn socket_open(fd: &OwnedFd) -> bool {
    poll(
        &mut [PollFd::new(fd, PollFlags::RDHUP)],
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }),
    ) == Ok(0)
}

impl Drop for Helper {
    fn drop(&mut self) {
        // Closing the channel immediately revokes the host. Kill/reap the exact child even if Qt is stalled; never touch a process selected by name.
        let _ = rustix::net::shutdown(&self.lifeline, rustix::net::Shutdown::Both);
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub(super) struct Launcher {
    root: PathBuf,
    renderer: Renderer,
    uid: u32,
    locker: Option<String>,
    locked: bool,
    helper: Option<Helper>,
    watch: Option<u32>,
}

pub(super) enum Change {
    Replace(&'static str),
    Disconnect,
}

fn screen_locked(bus: &Bus<'_>, owner: &str) -> Result<bool, &'static str> {
    let lock = bus
        .call(owner, LOCKER_PATH, LOCKER, "GetActive", "()")
        .map_err(|_| "The Plasma screen locker is unavailable")?;
    lock.child(0)
        .and_then(|value| wire::boolean(&value))
        .map_err(|_| "The Plasma screen lock could not be verified")
}

impl Launcher {
    pub fn new(
        root: PathBuf,
        broker: &Broker<'_>,
        owner: &str,
        renderer: Renderer,
    ) -> Result<Self, &'static str> {
        let locker = if renderer == Renderer::Kde {
            Some(
                broker
                    .owner(LOCKER)
                    .ok_or("The Plasma screen locker is unavailable")?,
            )
        } else {
            None
        };
        let locked = locker
            .as_deref()
            .map(|name| screen_locked(broker.bus, name))
            .transpose()?
            .unwrap_or(false);
        let uid = broker
            .credentials(owner)
            .ok_or("The HUD publisher credentials are unavailable")?
            .uid;
        Ok(Self {
            root,
            renderer,
            uid,
            locker,
            locked,
            helper: None,
            watch: None,
        })
    }

    pub fn locked(&self) -> bool {
        self.locked
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn stop_helper(&mut self) {
        self.helper = None;
    }

    pub fn authorizes(
        &mut self,
        renderer: Renderer,
        sender: &str,
        credential: Credentials,
    ) -> bool {
        self.renderer == renderer
            && !self.locked
            && self
                .helper
                .as_mut()
                .is_some_and(|helper| helper.authorizes(sender, credential))
    }

    pub fn watch_peer(&mut self, bus: &Bus<'_>, sender: &str) -> io::Result<()> {
        self.clear_watch(bus);
        self.watch = Some(bus.watch(
            DBUS,
            DBUS_PATH,
            DBUS,
            Some("NameOwnerChanged"),
            Some(sender),
        )?);
        Ok(())
    }

    pub fn clear_watch(&mut self, bus: &Bus<'_>) {
        if let Some(id) = self.watch.take() {
            bus.unwatch(id);
        }
    }

    pub fn mapped(&mut self) {
        if let Some(helper) = &mut self.helper {
            helper.deadline = None;
        }
    }

    pub fn disconnected(&mut self) {
        if let Some(helper) = &mut self.helper {
            let grace = Instant::now() + CLOSE_GRACE;
            helper.deadline = Some(
                helper
                    .deadline
                    .map_or(grace, |deadline| deadline.min(grace)),
            );
            helper.revoked = true;
        }
    }

    pub fn refresh(
        &mut self,
        broker: &Broker<'_>,
        owner: &str,
        visible: bool,
    ) -> Result<Option<Change>, &'static str> {
        if self.locked {
            return Ok(None);
        }
        if !visible {
            return Ok(self
                .helper
                .as_ref()
                .map(|_| Change::Replace("The Wayland floating component was hidden")));
        }
        let Some(helper) = &mut self.helper else {
            self.helper = Some(
                Helper::start(&self.root, broker, owner, self.uid, self.renderer)
                    .map_err(|_| INVALID)?,
            );
            return Ok(None);
        };
        // Discard the old session before considering a new admission generation. A fresh discovery that finds the marker removed will fail closed.
        if !unchanged_package(&helper.package.watch) {
            return Ok(Some(Change::Replace(
                "The installed Wayland floating component changed",
            )));
        }
        if let Some(exit) = helper.child.try_wait().map_err(|_| LOST)? {
            match exit.code() {
                Some(OUTPUT_REMOVED) => {
                    return Ok(Some(Change::Replace(
                        "The Wayland floating component's display was removed",
                    )));
                }
                Some(SCREEN_LOCKED) if self.locker.is_some() => {
                    // The child can see lock before this connection receives ActiveChanged. Use current state so a prior unlock is respected.
                    self.locked = screen_locked(broker.bus, self.locker.as_deref().unwrap())?;
                    return Ok(Some(Change::Replace(LOCKED)));
                }
                _ => return Err(LOST),
            }
        }
        if helper
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err("The Wayland floating component did not become available");
        }
        if !socket_open(&helper.lifeline) {
            self.disconnected();
            return Ok(Some(Change::Disconnect));
        }
        Ok(None)
    }
}
