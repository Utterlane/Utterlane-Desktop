//! Shared Wayland HUD v1 state. The transport supplies the broker identity, and the UI supplies bounded presentation data and fixed intents.
use crate::ProgressBarStyle;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(all(target_os = "linux", feature = "wlroots-hud"))]
pub use crate::linux_portal::gnome::{Client, CompositorPeer, Parent, Presentation};
#[cfg(target_os = "linux")]
pub use crate::linux_portal::gnome::{DisplayIdentity, Publisher};
pub mod layer_host;
#[cfg(test)]
mod tests;
pub(crate) mod wire;

pub(crate) const NAME: &str = "io.github.lrq3000.Utterlane.Hud1";
pub(crate) const SHELL: &str = "org.gnome.Shell";
pub(crate) const CAPABILITY: &str = "gnome-shell-hud";
const KDE_CAPABILITY: &str = "kde-plasma-layer-shell";
const KDE_DISPLAY_CAPABILITY: &str = "kde-verified-wayland-peer";
const WLROOTS_CAPABILITY: &str = "wlroots-layer-shell";
const WLROOTS_DISPLAY_CAPABILITY: &str = "wlroots-verified-wayland-peer";
const MAX_COUNTER: u64 = (1 << 53) - 1;
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renderer {
    Gnome,
    Kde,
    Wlroots,
}

impl Renderer {
    pub fn from_session(session: &str, desktop: &str) -> Option<Self> {
        if !session.eq_ignore_ascii_case("wayland") {
            return None;
        }
        let has = |name| {
            desktop
                .split(':')
                .any(|part| part.eq_ignore_ascii_case(name))
        };
        if has("GNOME") {
            Some(Self::Gnome)
        } else if has("KDE") || has("Plasma") {
            Some(Self::Kde)
        } else {
            None
        }
    }

    #[cfg(target_os = "linux")]
    pub fn current() -> Option<Self> {
        let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        if session.eq_ignore_ascii_case("x11") {
            return None;
        }
        let wayland = session.eq_ignore_ascii_case("wayland")
            || std::env::var_os("WAYLAND_DISPLAY").is_some()
            || std::env::var_os("WAYLAND_SOCKET").is_some();
        if !wayland {
            return None;
        }
        Self::from_session("wayland", &desktop)
            .or_else(|| cfg!(feature = "wlroots-hud").then_some(Self::Wlroots))
    }

    pub fn uses_helper(self) -> bool {
        matches!(self, Self::Kde | Self::Wlroots)
    }

    fn capability(self) -> &'static str {
        match self {
            Self::Gnome => CAPABILITY,
            Self::Kde => KDE_CAPABILITY,
            Self::Wlroots => WLROOTS_CAPABILITY,
        }
    }

    fn display_capability(self) -> Option<&'static str> {
        match self {
            Self::Gnome => None,
            Self::Kde => Some(KDE_DISPLAY_CAPABILITY),
            Self::Wlroots => Some(WLROOTS_DISPLAY_CAPABILITY),
        }
    }

    pub(crate) fn renderer_name(self, unique: &str) -> &str {
        match self {
            Self::Gnome => SHELL,
            Self::Kde | Self::Wlroots => unique,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Credentials {
    pub uid: u32,
    pub pid: u32,
}

pub(crate) trait Identity {
    fn owner(&self, name: &str) -> Option<String>;
    fn credentials(&self, sender: &str) -> Option<Credentials>;
    fn compositor(&self) -> Option<Credentials>;
    fn approved_shell(&self, pid: u32) -> bool;
    fn paired_extension(&self, owner: &str) -> bool;
    fn launched_helper(&self, renderer: Renderer, sender: &str, credential: Credentials) -> bool;
}

pub(crate) struct HelperPeer(String);

impl HelperPeer {
    pub fn from_echo(challenge: &str, packet: &[u8]) -> Option<Self> {
        let (owner, nonce) = std::str::from_utf8(packet).ok()?.split_once(' ')?;
        let (left, right) = owner.strip_prefix(':')?.split_once('.')?;
        (nonce == challenge
            && owner.len() <= 255
            && [left, right]
                .into_iter()
                .all(|half| !half.is_empty() && half.bytes().all(|byte| byte.is_ascii_digit())))
        .then(|| Self(owner.into()))
    }

    pub fn matches(&self, sender: &str, expected: Credentials, actual: Credentials) -> bool {
        self.0 == sender && expected.pid > 1 && expected == actual
    }
}

pub(crate) fn attest(
    identity: &impl Identity,
    renderer: Renderer,
    publisher: &str,
    sender: &str,
) -> bool {
    let owns_names = || {
        identity.owner(renderer.renderer_name(sender)).as_deref() == Some(sender)
            && identity.owner(NAME).as_deref() == Some(publisher)
    };
    if !sender.starts_with(':') || !owns_names() {
        return false;
    }
    let Some(peer) = identity.credentials(sender) else {
        return false;
    };
    if peer.pid == 0
        || !identity
            .credentials(publisher)
            .is_some_and(|app| app.uid == peer.uid)
    {
        return false;
    }
    let verified = match renderer {
        Renderer::Gnome => {
            identity.compositor() == Some(peer)
                && identity.approved_shell(peer.pid)
                && identity.paired_extension(sender)
        }
        Renderer::Kde | Renderer::Wlroots => identity.launched_helper(renderer, sender, peer),
    };
    // Reconfirm after consulting the external process and installed files.
    verified
        && identity.credentials(sender) == Some(peer)
        && owns_names()
        && match renderer {
            Renderer::Gnome => identity.approved_shell(peer.pid),
            Renderer::Kde | Renderer::Wlroots => identity.launched_helper(renderer, sender, peer),
        }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Capture {
    #[default]
    Unavailable,
    Idle,
    Starting,
    Recording,
    StopTail,
}

/// Preserve a real service opening status (including captions-only Lecture)
/// and fall back without echoing non-opening text such as private route paths.
pub fn opening_status(service_status: &str) -> &str {
    if service_status.starts_with("Opening ") {
        service_status
    } else {
        "Opening audio input…"
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub instance: String,
    pub revision: u64,
    pub epoch: u64,
    pub take: Option<u64>,
    pub generation: u64,
    pub mode: String,
    pub visible: bool,
    pub collapse: bool,
    pub dark: bool,
    pub scale: u32,
    pub capture: Capture,
    pub status: String,
    pub elapsed: u32,
    pub caption: Option<String>,
    pub speaker: Option<String>,
    pub warning: Option<String>,
    pub recognition: Option<String>,
    pub finishing: bool,
    pub progress_title: Option<String>,
    pub progress_reason: Option<String>,
    pub replay: bool,
    /// HUD progress-bar appearance; omitted/unknown wire values default to Barber pole.
    pub progress_style: ProgressBarStyle,
    pub fraction: Option<f64>,
    pub eta: Option<u32>,
    /// The shared tracker replaced a stale remaining estimate with the explicit unavailable state.
    pub estimate_unavailable: bool,
    /// Local monotone deadline for the render worker to stop stripe frames; never serialized on the wire.
    pub estimate_deadline: Option<Instant>,
    pub keyboard_wanted: bool,
    pub keyboard_serial: u64,
    /// The first HUD Cancel recording click is armed for a second deliberate
    /// click within the shared two-second window.
    pub cancel_armed: bool,
    /// Monotonic explicit-show counter. The GNOME Shell chrome actor raises itself
    /// above its siblings whenever this changes; other renderers may ignore it.
    pub raise: u64,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            instance: String::new(),
            revision: 0,
            epoch: 0,
            take: None,
            generation: 0,
            mode: "Dictation".into(),
            visible: false,
            collapse: true,
            dark: false,
            scale: 100,
            capture: Capture::Unavailable,
            status: String::new(),
            elapsed: 0,
            caption: None,
            speaker: None,
            warning: None,
            recognition: None,
            finishing: false,
            progress_title: None,
            progress_reason: None,
            replay: false,
            progress_style: ProgressBarStyle::BarberPole,
            fraction: None,
            eta: None,
            estimate_unavailable: false,
            estimate_deadline: None,
            keyboard_wanted: false,
            keyboard_serial: 0,
            cancel_armed: false,
            raise: 0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub generation: u64,
    pub sequence: u64,
    pub meter_sequence: u64,
    pub levels: Vec<f64>,
    pub reveal: f64,
    pub stripe_phase: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meter {
    pub sequence: u64,
    pub levels: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Keyboard {
    #[default]
    Inactive,
    Pending,
    Focused,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub mapped: bool,
    pub width: u32,
    pub hovered: bool,
    pub held: bool,
    pub keyboard: Keyboard,
    pub serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Record,
    Stop,
    CancelRecording,
    CancelRecordingDisarm,
    Mode(u8),
    Recents,
    Settings,
    Restore,
    Hide,
    StepScale(bool),
    KeyboardEnter,
    KeyboardLeave(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Receipt {
    Dispatch,
    Accepted,
    Stale,
    Unavailable,
}

pub enum Event {
    Attached,
    Unavailable(&'static str),
    KeyboardLost(u64),
    Command {
        command: Command,
        epoch: u64,
        current: Arc<AtomicBool>,
    },
}

struct Session {
    sender: String,
    token: String,
    provisional: Option<Instant>,
    notified: Option<Instant>,
    dirty: bool,
    current: Arc<AtomicBool>,
    view: View,
    keyboard_floor: u64,
    highest: u64,
    receipts: VecDeque<(u64, Receipt)>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.current.store(false, Ordering::Release);
    }
}

pub(crate) struct Endpoint {
    renderer: Renderer,
    pub state: Snapshot,
    latest: Option<Frame>,
    frame_sequence: u64,
    session: Option<Session>,
}

pub(crate) struct Open<'a> {
    pub publisher: &'a str,
    pub sender: &'a str,
    pub version: (u32, u32),
    pub capabilities: &'a [&'a str],
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OwnerLoss {
    Publisher,
    Renderer,
}

impl Endpoint {
    #[cfg(test)]
    pub fn new(instance: String) -> Self {
        Self::for_renderer(instance, Renderer::Gnome)
    }

    pub fn for_renderer(instance: String, renderer: Renderer) -> Self {
        Self {
            renderer,
            state: Snapshot {
                instance,
                ..Snapshot::default()
            },
            latest: None,
            frame_sequence: 0,
            session: None,
        }
    }

    pub fn open(
        &mut self,
        request: Open<'_>,
        identity: &impl Identity,
        token: String,
        now: Instant,
    ) -> bool {
        if request.version != (1, 0)
            || !request.capabilities.contains(&self.renderer.capability())
            || self
                .renderer
                .display_capability()
                .is_some_and(|capability| !request.capabilities.contains(&capability))
            || !attest(identity, self.renderer, request.publisher, request.sender)
        {
            return false;
        }
        self.revoke();
        self.session = Some(Session {
            sender: request.sender.into(),
            token,
            provisional: Some(now + CONFIRM_TIMEOUT),
            notified: None,
            dirty: false,
            current: Arc::new(AtomicBool::new(true)),
            view: View::default(),
            keyboard_floor: 0,
            highest: 0,
            receipts: VecDeque::new(),
        });
        true
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.session.as_ref()?.provisional
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        self.deadline().is_some_and(|deadline| now >= deadline) && self.revoke()
    }

    pub fn revoke(&mut self) -> bool {
        self.latest = None;
        self.session.take().is_some()
    }

    pub fn revoke_peer(&mut self) -> Option<(String, String, bool)> {
        let session = self.session.as_ref()?;
        let notice = (
            session.sender.clone(),
            session.token.clone(),
            session.notified.is_none() && session.provisional.is_none(),
        );
        self.revoke();
        self.state.caption = None;
        self.state.speaker = None;
        self.state.warning = None;
        Some(notice)
    }

    pub fn owner(&self) -> Option<&str> {
        Some(&self.session.as_ref()?.sender)
    }

    pub fn owner_lost(&self, name: &str, previous: &str, publisher: &str) -> Option<OwnerLoss> {
        match name {
            NAME if previous == publisher => Some(OwnerLoss::Publisher),
            _ if self.owner() == Some(previous)
                && name == self.renderer.renderer_name(previous) =>
            {
                Some(OwnerLoss::Renderer)
            }
            _ => None,
        }
    }

    fn session(&mut self, sender: &str, token: &str, now: Instant) -> Option<&mut Session> {
        self.expire(now);
        self.session
            .as_mut()
            .filter(|s| s.sender == sender && s.token == token)
    }

    pub fn close(&mut self, sender: &str, token: &str) -> bool {
        self.authorizes(sender, token) && self.revoke_peer().is_some()
    }

    pub fn authorizes(&self, sender: &str, token: &str) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.sender == sender && s.token == token)
    }

    pub fn update(&mut self, mut state: Snapshot) {
        if !state.visible {
            state.caption = None;
            state.speaker = None;
            state.warning = None;
        }
        // Only sanitized display text is cached. GVariant strings cannot carry embedded NUL.
        fn bound(text: &mut String, limit: usize) {
            let mut used = 0;
            let length = text
                .char_indices()
                .find_map(|(i, ch)| {
                    used += ch.len_utf16();
                    (used > limit).then_some(i)
                })
                .unwrap_or(text.len());
            text.truncate(length);
            text.retain(|ch| ch != '\0');
        }
        bound(&mut state.mode, 32);
        bound(&mut state.status, 160);
        if let Some(text) = &mut state.recognition {
            bound(text, 32);
        }
        if let Some(text) = &mut state.progress_title {
            bound(text, 32);
        }
        if let Some(text) = &mut state.progress_reason {
            bound(text, 160);
        }
        for text in [&mut state.caption, &mut state.speaker, &mut state.warning]
            .into_iter()
            .flatten()
        {
            bound(text, 512);
        }
        let prior = &self.state;
        if self
            .session
            .as_ref()
            .is_some_and(|session| state.keyboard_serial <= session.keyboard_floor)
        {
            state.keyboard_wanted = false;
        }
        state.instance.clone_from(&prior.instance);
        state.revision = prior.revision;
        state.generation = prior.generation;
        state.raise = state.raise.max(prior.raise);
        if state.take != prior.take
            || state.finishing != prior.finishing
            || state.mode != prior.mode
            || state.visible != prior.visible
        {
            state.generation += 1;
            self.latest = None;
        }
        if state != *prior {
            state.revision += 1;
            self.state = state;
            if let Some(s) = &mut self.session {
                s.dirty = true;
            }
        }
    }

    pub fn disarm_keyboard(&mut self) -> Option<u64> {
        let session = self.session.as_mut()?;
        session.keyboard_floor = self.state.keyboard_serial;
        if !self.state.keyboard_wanted {
            return None;
        }
        self.state.keyboard_wanted = false;
        self.state.revision += 1;
        Some(session.keyboard_floor)
    }

    pub fn frame(&mut self, mut frame: Frame) {
        let Some(s) = self.session.as_mut().filter(|_| self.state.visible) else {
            return;
        };
        frame.generation = self.state.generation;
        frame.sequence = self.frame_sequence;
        if self.latest.as_ref() != Some(&frame) {
            self.frame_sequence += 1;
            frame.sequence = self.frame_sequence;
            self.latest = Some(frame);
            s.dirty = true;
        }
    }

    pub fn probe(&mut self) {
        if let Some(session) = &mut self.session {
            session.dirty = true;
        }
    }

    pub fn notification_deadline(&self) -> Option<Instant> {
        self.renderer.display_capability()?;
        Some(self.session.as_ref()?.notified? + CONFIRM_TIMEOUT)
    }

    pub fn notify(&mut self, now: Instant) -> Option<(&str, &str)> {
        let s = self
            .session
            .as_mut()
            .filter(|s| s.provisional.is_none() && s.dirty && s.notified.is_none())?;
        s.notified = Some(now);
        Some((&s.sender, &s.token))
    }

    pub fn read(
        &mut self,
        sender: &str,
        token: &str,
        revision: u64,
        sequence: u64,
        now: Instant,
    ) -> Option<(Option<&Snapshot>, Option<&Frame>)> {
        if revision > self.state.revision || sequence > self.frame_sequence {
            return None;
        }
        let s = self.session(sender, token, now)?;
        s.provisional = None;
        s.notified = None;
        s.dirty = false;
        Some((
            (revision < self.state.revision).then_some(&self.state),
            self.latest
                .as_ref()
                .filter(|frame| frame.sequence > sequence),
        ))
    }

    pub fn report(
        &mut self,
        sender: &str,
        token: &str,
        mut view: View,
        now: Instant,
    ) -> Option<bool> {
        let keyboard_serial = self.state.keyboard_serial;
        let s = self.session(sender, token, now)?;
        let confirmed = s.provisional.take().is_some();
        view.width = if view.mapped { view.width.min(8192) } else { 0 };
        if view.serial != keyboard_serial {
            view.keyboard = s.view.keyboard;
            view.serial = s.view.serial;
        }
        s.view = view;
        if !view.mapped {
            self.latest = None;
        }
        Some(confirmed)
    }

    pub fn view(&self) -> Option<View> {
        self.session
            .as_ref()
            .filter(|s| s.provisional.is_none())
            .map(|s| s.view)
    }

    pub fn attached(&self) -> bool {
        self.view()
            .is_some_and(|view| self.renderer == Renderer::Gnome || view.mapped)
    }

    pub fn command(
        &mut self,
        sender: &str,
        token: &str,
        id: u64,
        epoch: u64,
        command: Command,
        now: Instant,
    ) -> Option<Receipt> {
        let keyboard_serial = self.state.keyboard_serial;
        let keyboard_wanted = self.state.keyboard_wanted;
        let current_epoch = self.state.epoch;
        let capture = self.state.capture;
        let mode = self.state.mode.clone();
        let visible = self.state.visible;
        let attached = self.attached();
        let s = self.session(sender, token, now)?;
        if s.provisional.is_some() {
            return None;
        }
        if id == 0 || id > MAX_COUNTER || id <= s.highest {
            return Some(
                s.receipts
                    .iter()
                    .find(|(seen, _)| *seen == id)
                    .map_or(Receipt::Stale, |(_, result)| *result),
            );
        }
        s.highest = id;
        let result = match command {
            Command::KeyboardLeave(serial) if !keyboard_wanted || serial != keyboard_serial => {
                Receipt::Stale
            }
            Command::KeyboardLeave(_) => Receipt::Dispatch,
            _ if epoch != current_epoch => Receipt::Stale,
            Command::Record if capture != Capture::Idle => Receipt::Unavailable,
            Command::Stop
                if !matches!(
                    capture,
                    Capture::Starting | Capture::Recording | Capture::StopTail
                ) =>
            {
                Receipt::Unavailable
            }
            Command::CancelRecording
                if !matches!(
                    capture,
                    Capture::Starting | Capture::Recording | Capture::StopTail
                ) =>
            {
                Receipt::Unavailable
            }
            Command::Mode(index)
                if hud_core::live_modes::MODES
                    .get(index as usize)
                    .is_none_or(|target| {
                        hud_core::live_modes::switch_block_reason(
                            &mode,
                            target,
                            matches!(
                                capture,
                                Capture::Starting | Capture::Recording | Capture::StopTail
                            ),
                        )
                        .is_some()
                    }) =>
            {
                Receipt::Unavailable
            }
            _ if !visible || !attached => Receipt::Unavailable,
            _ => Receipt::Dispatch,
        };
        if result != Receipt::Dispatch {
            self.receipt(id, result);
        }
        Some(result)
    }

    pub fn command_guard(&self) -> Option<Arc<AtomicBool>> {
        Some(self.session.as_ref()?.current.clone())
    }

    pub fn receipt(&mut self, id: u64, result: Receipt) {
        if let Some(s) = &mut self.session {
            if s.receipts.len() == 32 {
                s.receipts.pop_front();
            }
            s.receipts.push_back((id, result));
        }
    }
}

pub(crate) const PACKAGE: [(&str, &[u8]); 8] = {
    macro_rules! source {
        ($name:literal) => {
            (
                $name,
                include_bytes!(concat!(
                    "../../../native/gnome-hud/utterlane-hud@utterlane.github.io/",
                    $name
                )),
            )
        };
    }
    [
        source!("endpoint.js"),
        source!("extension.js"),
        source!("hud.js"),
        source!("metadata.json"),
        source!("peer.js"),
        source!("protocol.js"),
        source!("stylesheet.css"),
        source!("wire.js"),
    ]
};

pub(crate) fn matches_package(
    mut read: impl FnMut(&str) -> Option<Vec<u8>>,
    publisher_sha256: &str,
) -> bool {
    // The W6 packer emits a canonical paired profile. Exact package bytes prove this is the reviewed integration, and the profile must pin this running app.
    let profile = format!("{{\"publisherSha256\": \"{publisher_sha256}\"}}\n");
    read("profile.json").as_deref() == Some(profile.as_bytes())
        && PACKAGE
            .iter()
            .all(|(name, expected)| read(name).as_deref() == Some(*expected))
}
