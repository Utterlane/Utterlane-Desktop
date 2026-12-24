//! Child end of the app-owned lifeline and the shared v1 publisher connection.
use super::*;
use crate::gnome_hud::{Command, layer_host::Invocation};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    net::{RecvFlags, SendFlags, SocketType, recv, send, sockopt},
};
use std::os::fd::FromRawFd;

const BOOTSTRAP_FD: c_int = 3;
const MAX_BOOTSTRAP: usize = 320;
const COMMAND_LIMIT: usize = 32;

unsafe extern "C" {
    fn getppid() -> c_int;
    fn getuid() -> u32;
    fn dup(fd: c_int) -> c_int;
}

pub struct Parent {
    lifeline: OwnedFd,
    publisher: String,
    nonce: String,
    credentials: Credentials,
    display: Credentials,
}

#[derive(Clone, Copy)]
pub struct CompositorPeer(Credentials);

impl CompositorPeer {
    pub fn verify_window(
        self,
        window: &(impl raw_window_handle::HasDisplayHandle + ?Sized),
    ) -> io::Result<()> {
        let display = DisplayIdentity::from_window(window)?;
        (display.credentials() == Some(self.0))
            .then_some(())
            .ok_or_else(|| unsupported("The HUD window belongs to a different compositor"))
    }
}

impl Parent {
    pub fn from_launcher() -> io::Result<Self> {
        let fd = unsafe { dup(BOOTSTRAP_FD) };
        if fd < 0 {
            return Err(unsupported("The HUD was not launched by Utterlane"));
        }
        let inherited = unsafe { OwnedFd::from_raw_fd(BOOTSTRAP_FD) };
        let copy = unsafe { OwnedFd::from_raw_fd(fd) };
        let lifeline = rustix::io::fcntl_dupfd_cloexec(&copy, 4)?;
        drop(inherited);
        drop(copy);
        let credentials = peer(&lifeline)?;
        if sockopt::socket_type(&lifeline)? != SocketType::SEQPACKET
            || credentials.pid <= 1
            || i32::try_from(credentials.pid).ok() != Some(unsafe { getppid() })
            || credentials.uid != unsafe { getuid() }
        {
            return Err(bad());
        }
        let mut ready = [PollFd::new(&lifeline, PollFlags::IN)];
        if poll(
            &mut ready,
            Some(&Timespec {
                tv_sec: 1,
                tv_nsec: 500_000_000,
            }),
        )? != 1
            || ready[0].revents() != PollFlags::IN
        {
            return Err(bad());
        }
        let mut packet = [0; MAX_BOOTSTRAP];
        let (_, length) = recv(
            &lifeline,
            &mut packet[..],
            RecvFlags::DONTWAIT | RecvFlags::TRUNC,
        )?;
        let (publisher, nonce) = std::str::from_utf8(packet.get(..length).ok_or_else(bad)?)
            .map_err(io::Error::other)?
            .split_once(' ')
            .ok_or_else(bad)?;
        let (first, last) = publisher
            .strip_prefix(':')
            .and_then(|name| name.split_once('.'))
            .ok_or_else(bad)?;
        if publisher.len() > 255
            || [first, last]
                .iter()
                .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
            || !hex(nonce, 64)
        {
            return Err(bad());
        }
        let display = std::env::var("UTTERLANE_HUD_COMPOSITOR").map_err(io::Error::other)?;
        let (pid, uid) = display.split_once(':').ok_or_else(bad)?;
        let display = Credentials {
            pid: pid.parse().map_err(io::Error::other)?,
            uid: uid.parse().map_err(io::Error::other)?,
        };
        if display.pid <= 1 {
            return Err(bad());
        }
        Ok(Self {
            lifeline,
            publisher: publisher.into(),
            nonce: nonce.into(),
            credentials,
            display,
        })
    }

    pub fn verify_display(&self, socket: &impl std::os::fd::AsFd) -> io::Result<()> {
        (peer(socket)? == self.display)
            .then_some(())
            .ok_or_else(|| unsupported("The HUD is not connected to the workspace compositor"))
    }

    pub fn compositor(&self) -> CompositorPeer {
        CompositorPeer(self.display)
    }
}

fn peer(socket: &impl std::os::fd::AsFd) -> io::Result<Credentials> {
    let peer = sockopt::socket_peercred(socket)?;
    Ok(Credentials {
        uid: peer.uid.as_raw(),
        pid: peer
            .pid
            .as_raw_nonzero()
            .get()
            .try_into()
            .map_err(io::Error::other)?,
    })
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Clone)]
pub struct Presentation {
    pub snapshot: Snapshot,
    pub frame: Option<Frame>,
}

#[derive(Default)]
struct Pending {
    view: Option<View>,
    commands: VecDeque<Invocation>,
    incoming: Option<Presentation>,
    wake: Option<(usize, unsafe extern "C" fn(Ptr))>,
    closed: bool,
}

impl Pending {
    fn wake(&self) {
        if let Some((context, wakeup)) = self.wake {
            unsafe { wakeup(context as Ptr) };
        }
    }
}

pub struct Client {
    pending: Arc<Mutex<Pending>>,
    stop: Arc<Stop>,
}

impl Client {
    /// `layer_version` must come from the verified connection before the renderer advertises a capability.
    pub fn start(
        parent: Parent,
        layer_version: u32,
        notify: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        if layer_version == 0 {
            return Err(unsupported("The compositor does not advertise layer-shell"));
        }
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").map_err(io::Error::other)?;
        if !local_session(&address) {
            return Err(bad());
        }
        let pending = Arc::new(Mutex::new(Pending::default()));
        let stop = Arc::new(Stop::default());
        let worker_pending = pending.clone();
        let worker_stop = stop.clone();
        thread::Builder::new()
            .name("wlroots-hud-peer".into())
            .spawn(move || {
                let _ = run(&parent, &address, &worker_pending, &worker_stop, &notify);
                {
                    let mut pending = worker_pending.lock().unwrap();
                    pending.closed = true;
                    pending.incoming = None;
                }
                notify();
            })?;
        Ok(Self { pending, stop })
    }

    pub fn take(&self) -> Result<Option<Presentation>, io::Error> {
        let mut pending = self.pending.lock().unwrap();
        if pending.closed {
            return Err(unsupported("The HUD publisher disconnected"));
        }
        Ok(pending.incoming.take())
    }

    pub fn report(&self, view: View) {
        let mut pending = self.pending.lock().unwrap();
        pending.view = Some(view);
        pending.wake();
    }

    pub fn command(&self, command: Invocation) -> bool {
        let mut pending = self.pending.lock().unwrap();
        if pending.closed || pending.commands.len() == COMMAND_LIMIT {
            return false;
        }
        pending.commands.push_back(command);
        pending.wake();
        true
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop.stop();
        self.pending.lock().unwrap().wake();
    }
}

struct ClearWake<'a>(&'a Mutex<Pending>);
impl Drop for ClearWake<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().wake = None;
    }
}

fn run(
    parent: &Parent,
    address: &str,
    pending: &Mutex<Pending>,
    stop: &Stop,
    notify: &impl Fn(),
) -> io::Result<()> {
    let gio = Gio::load()?;
    let bus = Bus::connect(&gio, address, stop)?;
    let credentials = |method| -> io::Result<u32> {
        let reply = bus.call(
            DBUS,
            DBUS_PATH,
            DBUS,
            method,
            &format!("({},)", wire::quote(&parent.publisher)),
        )?;
        if reply.kind() != "(u)" {
            return Err(bad());
        }
        wire::uint32(&reply.child(0)?)
    };
    let owner_matches = || -> io::Result<bool> {
        let reply = bus.call(
            DBUS,
            DBUS_PATH,
            DBUS,
            "GetNameOwner",
            &format!("('{NAME}',)"),
        )?;
        Ok(reply.kind() == "(s)" && reply.child(0)?.string()? == parent.publisher)
    };
    if !owner_matches()?
        || credentials("GetConnectionUnixProcessID")? != parent.credentials.pid
        || credentials("GetConnectionUnixUser")? != parent.credentials.uid
    {
        return Err(bad());
    }
    bus.watch(DBUS, DBUS_PATH, DBUS, Some("NameOwnerChanged"), Some(NAME))?;
    bus.watch(
        &parent.publisher,
        PATH.to_str().map_err(io::Error::other)?,
        NAME,
        Some("Changed"),
        None,
    )?;
    let unique = unsafe { text((gio.g_dbus_connection_get_unique_name)(bus.conn)) }?;
    let echo = format!("{unique} {}", parent.nonce);
    if !owner_matches()?
        || send(
            &parent.lifeline,
            echo.as_bytes(),
            SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
        )? != echo.len()
    {
        return Err(bad());
    }
    let call = |method, args: &str| {
        bus.call(
            &parent.publisher,
            PATH.to_str().map_err(io::Error::other)?,
            NAME,
            method,
            args,
        )
    };
    let open = call(
        "Open",
        "(uint32 1, uint32 0, ['wlroots-layer-shell', 'wlroots-verified-wayland-peer', 'render-ready-frames', 'typed-commands'])",
    )?;
    if open.kind() != "(sa{sv})" {
        return Err(bad());
    }
    let token = open.child(0)?;
    if !hex(token.string()?, 48) {
        return Err(bad());
    }
    let token = wire::quote(token.string()?);
    let mut latest = Presentation {
        snapshot: decode_snapshot(&open.child(1)?)?,
        frame: None,
    };
    drop(open);
    pending.lock().unwrap().wake = Some((bus.context as usize, gio.g_main_context_wakeup));
    let _wake = ClearWake(pending);
    let mut dirty = true;
    let mut sequence = 0;
    let mut request_id = 0;
    while !stop.requested() {
        if !lifeline_open(&parent.lifeline)
            || bus.inbox.overflow.get()
            || unsafe { (gio.g_dbus_connection_is_closed)(bus.conn) } != 0
        {
            return Err(bad());
        }
        while let Some(signal) = bus.inbox.queue.borrow_mut().pop_front() {
            let body = Variant(&gio, signal.body);
            if signal.member == "NameOwnerChanged" {
                return Err(bad());
            }
            if signal.member == "Changed"
                && body.kind() == "(s)"
                && wire::quote(body.child(0)?.string()?) == token
            {
                dirty = true;
            }
        }
        if dirty {
            dirty = false;
            if !lifeline_open(&parent.lifeline) || !owner_matches()? {
                return Err(bad());
            }
            let reply = call(
                "Read",
                &format!(
                    "({token}, uint64 {}, uint64 {sequence})",
                    latest.snapshot.revision
                ),
            )?;
            if reply.kind() != "(a{sv}a{sv})" {
                return Err(bad());
            }
            let snapshot = reply.child(0)?;
            if snapshot.len() != 0 {
                let snapshot = decode_snapshot(&snapshot)?;
                if snapshot.instance != latest.snapshot.instance
                    || snapshot.revision <= latest.snapshot.revision
                {
                    return Err(bad());
                }
                if latest.snapshot.generation != snapshot.generation || !snapshot.visible {
                    latest.frame = None;
                }
                latest.snapshot = snapshot;
            }
            let frame = reply.child(1)?;
            if frame.len() != 0 {
                let frame = decode_frame(&frame)?;
                if frame.generation != latest.snapshot.generation || frame.sequence <= sequence {
                    return Err(bad());
                }
                sequence = frame.sequence;
                latest.frame = Some(frame);
            }
            pending.lock().unwrap().incoming = Some(latest.clone());
            notify();
        }
        let (view, commands) = {
            let mut mailbox = pending.lock().unwrap();
            (mailbox.view.take(), std::mem::take(&mut mailbox.commands))
        };
        if let Some(view) = view {
            let keyboard = match view.keyboard {
                Keyboard::Inactive => "inactive",
                Keyboard::Pending => "pending",
                Keyboard::Focused => "focused",
                Keyboard::Unavailable => "unavailable",
            };
            call(
                "ReportView",
                &format!(
                    "({token}, {}, uint32 {}, {}, {}, '{keyboard}', uint64 {})",
                    view.mapped, view.width, view.hovered, view.held, view.serial
                ),
            )?;
        }
        for action in commands {
            if !lifeline_open(&parent.lifeline) || !owner_matches()? {
                return Err(bad());
            }
            request_id += 1;
            let (opcode, args) = command_args(action.command);
            let reply = call(
                "Command",
                &format!(
                    "({token}, uint64 {request_id}, uint64 {}, '{opcode}', {args})",
                    action.epoch
                ),
            )?;
            if reply.kind() != "(s)"
                || !matches!(
                    reply.child(0)?.string()?,
                    "accepted" | "stale" | "unavailable"
                )
            {
                return Err(bad());
            }
        }
        // The private Bus already has a bounded heartbeat for lifeline/connection failure; redraws only follow directed Changed signals.
        wait(&bus, None);
    }
    let _ = call("Close", &format!("({token},)"));
    Ok(())
}

fn lifeline_open(fd: &OwnedFd) -> bool {
    poll(
        &mut [PollFd::new(fd, PollFlags::IN | PollFlags::RDHUP)],
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }),
    ) == Ok(0)
}

fn command_args(command: Command) -> (&'static str, String) {
    let opcode = match command {
        Command::Record => "Record",
        Command::Stop => "Stop",
        Command::CancelRecording => "CancelRecording",
        Command::CancelRecordingDisarm => "CancelRecordingDisarm",
        Command::Mode(index) => {
            return (
                "Mode",
                format!("{{'index': <int32 {index}>}}"),
            );
        }
        Command::Recents => "Recents",
        Command::Settings => "Settings",
        Command::Restore => "Restore",
        Command::Hide => "Hide",
        Command::StepScale(increase) => {
            return (
                "StepScale",
                format!("{{'step': <int32 {}>}}", if increase { 1 } else { -1 }),
            );
        }
        Command::KeyboardEnter => return ("KeyboardControl", "{'action': <'enter'>}".into()),
        Command::KeyboardLeave(serial) => {
            return (
                "KeyboardControl",
                format!("{{'action': <'leave'>, 'serial': <uint64 {serial}>}}"),
            );
        }
    };
    (opcode, wire::empty())
}

fn string(value: &Variant<'_>, limit: usize) -> io::Result<String> {
    let value = value.string()?;
    if value.encode_utf16().count() > limit {
        return Err(bad());
    }
    Ok(value.into())
}

fn counter(value: &Variant<'_>) -> io::Result<u64> {
    if value.kind() != "t" {
        return Err(bad());
    }
    let result = unsafe { (value.0.g_variant_get_uint64)(value.1) };
    (result < 1 << 53).then_some(result).ok_or_else(bad)
}

fn unit(value: &Variant<'_>) -> io::Result<f64> {
    if value.kind() != "d" {
        return Err(bad());
    }
    let result = unsafe { (value.0.g_variant_get_double)(value.1) };
    (0.0..=1.0)
        .contains(&result)
        .then_some(result)
        .ok_or_else(bad)
}

fn decode_snapshot(value: &Variant<'_>) -> io::Result<Snapshot> {
    if value.kind() != "a{sv}" || value.len() > 32 {
        return Err(bad());
    }
    let field = |key| value.field(key);
    let optional_text = |key| field(key).ok().map(|value| string(&value, 512)).transpose();
    let instance = string(&field(c"instance")?, 48)?;
    let capture = match field(c"capture")?.string()? {
        "unavailable" => hud::Capture::Unavailable,
        "idle" => hud::Capture::Idle,
        "starting" => hud::Capture::Starting,
        "recording" => hud::Capture::Recording,
        "stop_tail" => hud::Capture::StopTail,
        _ => return Err(bad()),
    };
    let (finishing, estimate_unavailable) = match field(c"progressKind")?.string()? {
        "unavailable" => (false, false),
        "estimating" | "measured" | "finishing" => (true, false),
        "stale" => (true, true),
        _ => return Err(bad()),
    };
    let dark = match field(c"theme")?.string()? {
        "dark" => true,
        "light" => false,
        _ => return Err(bad()),
    };
    let scale = wire::uint32(&field(c"scale")?)?;
    if !hex(&instance, 48) || !(50..=300).contains(&scale) {
        return Err(bad());
    }
    Ok(Snapshot {
        instance,
        revision: counter(&field(c"revision")?)?,
        epoch: counter(&field(c"epoch")?)?,
        take: field(c"take")
            .ok()
            .map(|value| counter(&value))
            .transpose()?,
        generation: counter(&field(c"generation")?)?,
        mode: string(&field(c"mode")?, 32)?,
        visible: wire::boolean(&field(c"visible")?)?,
        collapse: wire::boolean(&field(c"collapse")?)?,
        dark,
        scale,
        capture,
        status: string(&field(c"status")?, 160)?,
        elapsed: wire::uint32(&field(c"elapsed")?)?,
        caption: optional_text(c"caption")?,
        speaker: optional_text(c"speaker")?,
        warning: optional_text(c"warning")?,
        recognition: optional_text(c"recognition")?,
        finishing,
        progress_title: optional_text(c"progressTitle")?,
        progress_reason: optional_text(c"progressReason")?,
        replay: field(c"replay").ok().map(|value| wire::boolean(&value)).transpose()?.unwrap_or(false),
        progress_style: match field(c"progressStyle")
            .ok()
            .map(|value| string(&value, 16))
            .transpose()?
            .as_deref()
        {
            None => crate::ProgressBarStyle::BarberPole,
            Some("barber_pole") => crate::ProgressBarStyle::BarberPole,
            Some("simplified") => crate::ProgressBarStyle::Simplified,
            Some(_) => return Err(bad()),
        },
        fraction: field(c"fraction")
            .ok()
            .map(|value| unit(&value))
            .transpose()?,
        eta: field(c"eta")
            .ok()
            .map(|value| wire::uint32(&value))
            .transpose()?,
        estimate_unavailable,
        estimate_deadline: None,
        keyboard_wanted: wire::boolean(&field(c"keyboardWanted")?)?,
        keyboard_serial: counter(&field(c"keyboardSerial")?)?,
        cancel_armed: field(c"cancelArmed")
            .ok()
            .map(|value| wire::boolean(&value))
            .transpose()?
            .unwrap_or(false),
        raise: field(c"raise")
            .ok()
            .map(|value| counter(&value))
            .transpose()?
            .unwrap_or(0),
    })
}

fn decode_frame(value: &Variant<'_>) -> io::Result<Frame> {
    if value.kind() != "a{sv}" || value.len() > 8 {
        return Err(bad());
    }
    let levels = value.field(c"levels")?;
    if levels.kind() != "ad" || levels.len() > 192 {
        return Err(bad());
    }
    Ok(Frame {
        generation: counter(&value.field(c"generation")?)?,
        sequence: counter(&value.field(c"sequence")?)?,
        meter_sequence: counter(&value.field(c"meterSequence")?)?,
        levels: (0..levels.len())
            .map(|i| unit(&levels.child(i)?))
            .collect::<io::Result<_>>()?,
        reveal: unit(&value.field(c"reveal")?)?,
        stripe_phase: unit(&value.field(c"stripePhase")?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Uses the optional Linux GIO library; no session bus required"]
    fn published_frame_and_snapshot_round_trip_without_a_bus() {
        let gio = Gio::load().unwrap();
        let state = Snapshot {
            instance: "a1".repeat(24),
            visible: true,
            finishing: true,
            progress_title: Some("Reprocessing audio".into()),
            progress_reason: Some("Reprocessing audio: live segments could not be joined reliably.".into()),
            replay: true,
            progress_style: crate::ProgressBarStyle::Simplified,
            fraction: Some(0.0),
            eta: Some(11),
            keyboard_wanted: true,
            keyboard_serial: 4,
            ..Snapshot::default()
        };
        let frame = Frame {
            sequence: 17,
            reveal: 0.5,
            levels: vec![0.1, 0.9],
            ..Frame::default()
        };
        assert_eq!(
            decode_snapshot(&Variant::parse(&gio, &wire::snapshot(&state)).unwrap()).unwrap(),
            state
        );
        assert_eq!(
            decode_frame(&Variant::parse(&gio, &wire::frame(&frame)).unwrap()).unwrap(),
            frame
        );
        assert_eq!(
            command_args(Command::KeyboardLeave(4)).1,
            "{'action': <'leave'>, 'serial': <uint64 4>}"
        );
    }
}
