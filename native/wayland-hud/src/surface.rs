// SPDX-License-Identifier: Apache-2.0
use crate::wayland;
use platform_actions::ProgressBarStyle;
use iced::{
    Color, Element, Event, Length, Pixels, Point, Rectangle, Size, Subscription, Task, Vector,
    keyboard::{self, Key, key::Named},
    mouse, touch,
    widget::canvas::{self, Canvas, Path, Stroke},
    window,
};
use iced_exwlshell::{
    reexport::{Anchor, KeyboardInteractivity, Layer},
    settings::{LayerShellSettings, LayerSize, Margin},
    to_layer_message,
};
use platform_actions::gnome_hud::{
    Capture, Client, Command, CompositorPeer, Frame, Keyboard, Parent, Snapshot, View,
    layer_host::{Host, Interactivity, Invocation},
};
use std::{
    hash::{Hash, Hasher},
    io,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use tokio::sync::watch;

const NAMESPACE: &str = "utterlane-hud";
const DOT: f32 = 28.;
const ROW: f32 = 40.;
const MIN_WIDTH: f32 = 260.;
const CONTROLS_REVEAL: f32 = 0.45;
// The keyboard control is an icon beside Record, so the right-hand strip holds only these four.
const CONTROLS: [(&str, Command); 4] = [
    ("Recents", Command::Recents),
    ("Settings", Command::Settings),
    ("Show", Command::Restore),
    ("Hide", Command::Hide),
];

#[to_layer_message]
#[derive(Debug, Clone)]
enum Message {
    Peer,
    Native(Event, window::Id),
    PointerEntered(Point),
    FirstFrame(Instant),
    Mapped(bool),
    InputRegion(bool),
    Deadline(Instant),
}

#[derive(Clone)]
struct Wake(watch::Receiver<u64>);

impl Hash for Wake {
    fn hash<H: Hasher>(&self, state: &mut H) {
        NAMESPACE.hash(state);
    }
}

fn updates(wake: &Wake) -> iced::futures::stream::BoxStream<'static, Message> {
    Box::pin(iced::futures::stream::unfold(
        wake.0.clone(),
        |mut rx| async move {
            rx.changed().await.ok()?;
            Some((Message::Peer, rx))
        },
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pointer {
    Mouse,
    Finger(touch::Finger),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Edges(i8, i8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Capture,
    Grip,
    Keyboard,
    Edge(Edges),
    Action(usize),
    Scale(bool),
    ModeLabel,
    Mode(usize),
}

#[derive(Clone, Copy)]
struct Gesture {
    owner: Pointer,
    hit: Hit,
    start: Point,
    geometry: Rectangle,
    dot: bool,
    moved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Extent {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    radius: u32,
}

impl Extent {
    fn contains(self, point: Point) -> bool {
        Rectangle::with_size(Size::new(self.width as f32, self.height as f32)).contains(point)
    }

    fn hit(
        self,
        point: Point,
        bar_height: f32,
        zoom: f32,
        reveal: f32,
        menu: bool,
        modes: bool,
        cancel: bool,
    ) -> Option<Hit> {
        if !self.contains(point) {
            return None;
        }
        let (width, height) = (self.width as f32, self.height as f32);
        if reveal <= CONTROLS_REVEAL {
            // The animated background can already be wider than the original capture dot.
            let bar_height = bar_height.min(height);
            let dot = (DOT * zoom).min(width).min(bar_height);
            return Rectangle::new(
                Point::new((width - dot) / 2., (bar_height - dot) / 2.),
                Size::new(dot, dot),
            )
            .contains(point)
            .then_some(Hit::Capture);
        }
        if menu {
            if point.y >= height - ROW * zoom {
                return Some(Hit::Scale(point.x < width / 2.));
            }
        } else if modes {
            let bounds = Rectangle::with_size(Size::new(width, height));
            for index in 0..platform_actions::live_modes::MODES.len() {
                if mode_label_box(bounds, index, zoom).contains(point) {
                    return Some(Hit::Mode(index));
                }
            }
        }
        let edge = |position, end| {
            if position < 5. * zoom {
                -1
            } else if position >= end - 5. * zoom {
                1
            } else {
                0
            }
        };
        let edges = Edges(edge(point.x, width), edge(point.y, height));
        if edges != Edges(0, 0) {
            return Some(Hit::Edge(edges));
        }
        if point.y > bar_height {
            return None;
        }
        let (grip, keyboard, capture, tools) = columns(width, zoom);
        let count = tool_count(cancel);
        // The utility strip is painted after Record and can overlap its column during reveal.
        if point.x >= width - tools {
            return (0..count).find_map(|index| {
                let (left, size) = tool_box(width, tools, index, count);
                (point.x >= left && point.x < left + size).then_some(Hit::Action(index))
            });
        }
        if point.x < grip {
            return Some(Hit::Grip);
        }
        if point.x < grip + keyboard {
            return Some(Hit::Keyboard);
        }
        if point.x < grip + keyboard + capture {
            return Some(Hit::Capture);
        }
        if point.x < width - tools {
            return Some(Hit::ModeLabel);
        }
        None
    }
}

struct App {
    client: Client,
    host: Host,
    compositor: CompositorPeer,
    wake: Wake,
    id: Option<window::Id>,
    first_frame: bool,
    mapped: bool,
    reveal: f32,
    work: Size,
    sizes: [Size; 2],
    origin: Point,
    extent: Extent,
    pointer: Option<Point>,
    gesture: Option<Gesture>,
    last_view: Option<View>,
    keyboard: Interactivity,
    focus: usize,
    menu: bool,
    modes: bool,
    cancel_hover: bool,
    deadline: Option<Instant>,
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let parent = Parent::from_launcher()?;
    let (version, work, connection) = wayland::prepare(&parent)?;
    let compositor = parent.compositor();
    let (tx, rx) = watch::channel(0_u64);
    let (ready, initial) = mpsc::sync_channel(1);
    let client = Client::start(parent, version, move || {
        tx.send_modify(|count| *count = count.wrapping_add(1));
        let _ = ready.try_send(());
    })?;
    initial.recv_timeout(Duration::from_secs(3))?;
    let first = client
        .take()?
        .ok_or_else(|| io::Error::other("Missing initial HUD state"))?;
    let mut host = Host::new(version).ok_or_else(|| io::Error::other("Missing layer-shell"))?;
    let initially_open = !first.snapshot.collapse
        || first.snapshot.capture != Capture::Idle
        || first.snapshot.finishing;
    if !host.snapshot(first.snapshot, Instant::now()) || host.presentation().is_none() {
        return Err(io::Error::other("The initial HUD state is not visible").into());
    }
    let mut app = App {
        client,
        host,
        compositor,
        wake: Wake(rx),
        id: None,
        first_frame: true,
        mapped: false,
        reveal: if initially_open { 1. } else { 0. },
        work,
        sizes: [Size::new(400., ROW), Size::new(540., ROW)],
        origin: Point::new((work.width - 400.).max(0.) / 2., work.height - 90.),
        extent: Extent {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            radius: 0,
        },
        pointer: None,
        gesture: None,
        last_view: None,
        keyboard: Interactivity::None,
        focus: 0,
        menu: false,
        modes: false,
        cancel_hover: false,
        deadline: None,
    };
    // The first commit only establishes the layer role. Private drawing and input wait for the real display check.
    app.extent.width = 1;
    app.extent.height = 1;
    let start = app.extent;
    let boot = Arc::new(Mutex::new(Some(app)));
    iced_exwlshell::layershell::application(
        move || boot.lock().unwrap().take().expect("single HUD process"),
        NAMESPACE,
        App::update,
        App::view,
    )
    .with_connection(connection)
    .layer_settings(LayerShellSettings {
        size: LayerSize::px(start.width, start.height),
        anchor: Anchor::Top | Anchor::Left,
        layer: Layer::Top,
        margin: Margin {
            top: start.y,
            left: start.x,
            ..Margin::default()
        },
        exclusive_zone: 0,
        keyboard_interactivity: KeyboardInteractivity::None,
        ..LayerShellSettings::default()
    })
    .style(|_, _| iced::theme::Style {
        background_color: Color::TRANSPARENT,
        text_color: Color::WHITE,
    })
    .subscription(App::subscription)
    .run()?;
    Ok(())
}

impl App {
    fn subscription(&self) -> Subscription<Message> {
        let events = iced::event::listen_with(|event, _, id| Some(Message::Native(event, id)));
        let first = if self.first_frame {
            window::frames().map(Message::FirstFrame)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            events,
            first,
            Subscription::run_with(self.wake.clone(), updates),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let now = Instant::now();
        let mut tasks = Vec::new();
        match message {
            Message::Peer => match self.client.take() {
                Ok(Some(presentation)) => {
                    if self.host.snapshot(presentation.snapshot, now)
                        && self.host.presentation().is_none()
                    {
                        return self.exit();
                    }
                    if let Some(frame) = presentation.frame {
                        let reveal = frame.reveal as f32;
                        if self.host.frame(frame) {
                            self.reveal = reveal;
                        }
                    }
                }
                Ok(None) => {}
                Err(_) => return self.exit(),
            },
            Message::PointerEntered(position) => {
                self.pointer = Some(position);
                self.host.pointer_hover(self.inside(position), now);
            }
            Message::Native(event, id) => match event {
                Event::Window(window::Event::Opened { .. }) => {
                    self.id = Some(id);
                    self.host.configured();
                }
                Event::Window(window::Event::Closed | window::Event::CloseRequested) => {
                    return self.exit();
                }
                Event::Window(window::Event::Focused) => {
                    self.host.keyboard_entered(now);
                }
                Event::Window(window::Event::Unfocused) => {
                    self.focus = 0;
                    self.menu = false;
                    self.modes = false;
                    self.cancel();
                    if let Some(action) = self.host.release_keyboard() {
                        if !self.client.command(action) {
                            return self.exit();
                        }
                    }
                }
                Event::Window(window::Event::Resized(size)) if self.mapped => {
                    let radius = self.extent.radius;
                    tasks.push(
                        window::run(id, move |window| {
                            wayland::input_region(
                                window,
                                size.width.max(0.) as u32,
                                size.height.max(0.) as u32,
                                radius,
                            )
                            .is_ok()
                        })
                        .map(Message::InputRegion),
                    );
                }
                Event::Mouse(mouse::Event::CursorMoved { position }) => {
                    self.pointer = Some(position);
                    let over_cancel = self.hit(position) == Some(Hit::Action(0))
                        && self.cancel_visible();
                    if self.cancel_hover && !over_cancel {
                        self.disarm_cancel();
                    }
                    self.cancel_hover = over_cancel;
                    self.host.pointer_hover(self.inside(position), now);
                    self.moved(Pointer::Mouse, position, now);
                }
                Event::Mouse(mouse::Event::CursorLeft) => {
                    self.pointer = None;
                    if self.cancel_hover {
                        self.disarm_cancel();
                    }
                    self.cancel_hover = false;
                    self.host.pointer_hover(false, now);
                }
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                    if let Some(position) = self.pointer {
                        self.pressed(Pointer::Mouse, position, now);
                    }
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                    if !self.released(Pointer::Mouse, self.pointer, now) {
                        return self.exit();
                    }
                }
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                    if self.pointer.and_then(|point| self.hit(point)) == Some(Hit::Grip) {
                        self.menu = !self.menu;
                        self.modes = false;
                    }
                }
                Event::Touch(touch::Event::FingerPressed { id, position }) => {
                    self.pressed(Pointer::Finger(id), position, now)
                }
                Event::Touch(touch::Event::FingerMoved { id, position }) => {
                    self.moved(Pointer::Finger(id), position, now)
                }
                Event::Touch(touch::Event::FingerLifted { id, position }) => {
                    if !self.released(Pointer::Finger(id), Some(position), now) {
                        return self.exit();
                    }
                }
                Event::Touch(touch::Event::FingerLost { id, .. }) => {
                    if self
                        .gesture
                        .is_some_and(|gesture| gesture.owner == Pointer::Finger(id))
                    {
                        self.cancel();
                    }
                }
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    repeat: false,
                    ..
                }) => {
                    if !self.key(key, modifiers) {
                        return self.exit();
                    }
                }
                _ => {}
            },
            Message::FirstFrame(_) if self.first_frame => {
                if let Some(id) = self.id {
                    self.first_frame = false;
                    // The run callback is queued after the renderer's first frame. Reject a helper that cannot supply the layer's Wayland handles.
                    let compositor = self.compositor;
                    tasks.push(
                        window::run(id, move |window| {
                            compositor
                                .verify_window(window)
                                .and_then(|_| wayland::input_region(window, 0, 0, 0))
                                .is_ok()
                        })
                        .map(Message::Mapped),
                    );
                }
            }
            Message::FirstFrame(_) => {}
            Message::Mapped(true) => {
                self.mapped = self.host.mapped(now);
            }
            Message::Mapped(false) | Message::InputRegion(false) => return self.exit(),
            Message::InputRegion(true) => {}
            Message::Deadline(expected) => {
                if self.deadline == Some(expected) {
                    self.deadline = None;
                }
            }
            _ => {}
        }
        self.host.tick(now);
        let extent = if self.mapped {
            self.extent()
        } else {
            self.extent
        };
        if extent != self.extent {
            let prior = self.extent;
            self.extent = extent;
            if (prior.width, prior.height) != (extent.width, extent.height) {
                tasks.push(Task::done(Message::LayoutChange {
                    anchor: Anchor::Top | Anchor::Left,
                    size: LayerSize::px(extent.width, extent.height),
                }));
            }
            if (prior.x, prior.y) != (extent.x, extent.y) {
                tasks.push(Task::done(Message::MarginChange(Margin {
                    top: extent.y,
                    left: extent.x,
                    ..Margin::default()
                })));
            }
        }
        let keyboard = self.host.interactivity();
        if keyboard != self.keyboard {
            self.keyboard = keyboard;
            tasks.push(Task::done(Message::KeyboardInteractivityChange(
                match keyboard {
                    Interactivity::None => KeyboardInteractivity::None,
                    Interactivity::OnDemand => KeyboardInteractivity::OnDemand,
                },
            )));
        }
        let mut view = self.host.view(self.meter_width());
        view.held |= self.menu
            || self.modes
            || self.gesture.is_some_and(|gesture| !gesture.dot);
        if self.last_view != Some(view) {
            self.last_view = Some(view);
            self.client.report(view);
        }
        let next = self.host.deadline();
        if self.deadline != next {
            self.deadline = next;
            if let Some(next) = next {
                tasks.push(Task::perform(
                    async move {
                        tokio::time::sleep(next.saturating_duration_since(Instant::now())).await;
                        next
                    },
                    Message::Deadline,
                ));
            }
        }
        Task::batch(tasks)
    }

    fn exit(&mut self) -> Task<Message> {
        self.host.closed();
        self.client.report(self.host.view(0));
        iced::exit()
    }

    fn view(&self) -> Element<'_, Message> {
        Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn lecture(&self) -> usize {
        usize::from(
            self.host
                .presentation()
                .is_some_and(|(state, _)| state.mode == "Lecture"),
        )
    }

    fn zoom(&self) -> f32 {
        let requested = self
            .host
            .presentation()
            .map_or(1., |(state, _)| state.scale as f32 / 100.);
        requested
            .min(self.work.width / MIN_WIDTH)
            .min(self.work.height / 150.)
            .max(0.1)
    }

    fn reveal(&self) -> f32 {
        self.reveal
    }

    fn full(&self) -> Rectangle {
        let mut size = self.sizes[self.lecture()];
        let zoom = self.zoom();
        size.width = (size.width * zoom).min(self.work.width);
        size.height = (size.height * zoom).min(self.work.height);
        Rectangle::new(self.origin, size)
    }

    fn extent(&self) -> Extent {
        let full = self.full();
        let scale = self.zoom();
        let dot = (DOT * scale).min(full.width).min(full.height);
        let reveal = self.reveal();
        let width = dot + (full.width - dot) * reveal;
        let bar = dot + (full.height - dot) * reveal;
        let extra = self.host.presentation().map_or(0., |(state, _)| {
            19. * [
                state.caption.is_some(),
                state.speaker.is_some(),
                state.warning.is_some(),
            ]
            .into_iter()
            .filter(|present| *present)
            .count() as f32
        }) + if self.menu || self.modes { ROW } else { 0. };
        let height = (bar + extra * scale * reveal).min(self.work.height);
        let x = (full.x + (full.width - width) / 2.).clamp(0., (self.work.width - width).max(0.));
        let y = (full.y + (full.height - bar) / 2.).clamp(0., (self.work.height - height).max(0.));
        Extent {
            x: x.round() as i32,
            y: y.round() as i32,
            width: width.round().max(1.) as u32,
            height: height.round().max(1.) as u32,
            radius: (14. * scale).round() as u32,
        }
    }

    fn inside(&self, point: Point) -> bool {
        self.extent.contains(point)
    }

    fn cancel_visible(&self) -> bool {
        self.host.presentation().is_some_and(|(state, _)| {
            matches!(
                state.capture,
                Capture::Starting | Capture::Recording | Capture::StopTail
            )
        })
    }

    fn disarm_cancel(&mut self) {
        if self.host.presentation().is_some_and(|(state, _)| state.cancel_armed) {
            let _ = self.host.command(Command::CancelRecordingDisarm);
        }
    }

    fn hit(&self, point: Point) -> Option<Hit> {
        self.extent.hit(
            point,
            self.full().height,
            self.zoom(),
            self.reveal(),
            self.menu,
            self.modes,
            self.cancel_visible(),
        )
    }

    fn meter_width(&self) -> u32 {
        if self.reveal() < 0.8 {
            return 0;
        }
        let width = self.extent.width as f32;
        let (grip, keyboard, capture, tools) = columns(width, self.zoom());
        (width - grip - keyboard - capture - tools - 8. * self.zoom()).max(0.) as u32
    }

    fn pressed(&mut self, owner: Pointer, point: Point, now: Instant) {
        if !self.mapped || self.gesture.is_some() {
            return;
        }
        let Some(hit) = self.hit(point) else {
            return;
        };
        let dot = self.reveal() <= CONTROLS_REVEAL
            && self
                .host
                .presentation()
                .is_some_and(|(state, _)| state.capture == Capture::Idle);
        if hit == Hit::Capture && !self.host.capture_press(dot, now) {
            return;
        }
        let geometry = self.full();
        self.gesture = Some(Gesture {
            owner,
            hit,
            start: self.on_output(point),
            geometry,
            dot,
            moved: false,
        });
    }

    fn on_output(&self, local: Point) -> Point {
        Point::new(
            local.x + self.extent.x as f32,
            local.y + self.extent.y as f32,
        )
    }

    fn moved(&mut self, owner: Pointer, point: Point, now: Instant) {
        let Some(mut gesture) = self.gesture.filter(|gesture| gesture.owner == owner) else {
            return;
        };
        let point = self.on_output(point);
        let (dx, dy) = (point.x - gesture.start.x, point.y - gesture.start.y);
        if !gesture.moved && dx.abs().max(dy.abs()) < 4. {
            return;
        }
        self.host.tick(now);
        gesture.moved = true;
        self.gesture = Some(gesture);
        match gesture.hit {
            Hit::Grip => self.place(gesture.geometry, dx, dy, Edges(0, 0)),
            Hit::Edge(edge) => self.place(gesture.geometry, dx, dy, edge),
            Hit::Capture if gesture.dot && self.host.view(0).held => {
                self.place(gesture.geometry, dx, dy, Edges(0, 0))
            }
            Hit::Capture => self.host.cancel_capture_press(),
            _ => {}
        }
    }

    fn released(&mut self, owner: Pointer, point: Option<Point>, now: Instant) -> bool {
        let Some(gesture) = self.gesture.filter(|gesture| gesture.owner == owner) else {
            return true;
        };
        self.gesture = None;
        let over = point.and_then(|point| self.hit(point));
        let action = if gesture.hit == Hit::Capture {
            self.host
                .capture_release(over == Some(Hit::Capture) && !gesture.moved, now)
        } else if !gesture.moved && over == Some(gesture.hit) {
            self.activate(gesture.hit)
        } else {
            None
        };
        action.is_none_or(|action| self.client.command(action))
    }

    fn cancel(&mut self) {
        self.gesture = None;
        self.host.cancel_capture_press();
    }

    fn activate(&mut self, hit: Hit) -> Option<Invocation> {
        if hit == Hit::ModeLabel {
            if self.host.presentation().is_some() {
                self.modes = !self.modes;
                self.menu = false;
            }
            return None;
        }
        if let Hit::Mode(index) = hit {
            let (mode, capture) = {
                let state = &self.host.presentation()?.0;
                (state.mode.clone(), state.capture)
            };
            let target = *platform_actions::live_modes::MODES.get(index)?;
            let capturing = matches!(
                capture,
                Capture::Starting | Capture::Recording | Capture::StopTail
            );
            if platform_actions::live_modes::switch_block_reason(&mode, target, capturing)
                .is_some()
                || mode == target
            {
                return None;
            }
            self.modes = false;
            return self.host.command(Command::Mode(index as u8));
        }
        let cancel = self.cancel_visible();
        let command = match hit {
            Hit::Capture => {
                if self.host.presentation()?.0.capture == Capture::Idle {
                    Command::Record
                } else {
                    Command::Stop
                }
            }
            Hit::Keyboard => Command::KeyboardEnter,
            Hit::Action(index) => {
                if cancel && index == 0 {
                    Command::CancelRecording
                } else {
                    CONTROLS.get(index - usize::from(cancel))?.1
                }
            }
            Hit::Scale(increase) => Command::StepScale(increase),
            _ => return None,
        };
        if matches!(
            command,
            Command::Recents
                | Command::Settings
                | Command::Restore
                | Command::Hide
                | Command::CancelRecording
        ) {
            self.menu = false;
            self.modes = false;
        }
        if matches!(
            command,
            Command::Recents | Command::Settings | Command::Restore | Command::Hide
        ) {
            if let Some(leave) = self.host.release_keyboard() {
                let _ = self.client.command(leave);
            }
        }
        self.host.command(command)
    }

    fn key(&mut self, key: Key, modifiers: keyboard::Modifiers) -> bool {
        if self.host.view(0).keyboard != Keyboard::Focused {
            return true;
        }
        let count = if self.menu {
            2
        } else if self.modes {
            5
        } else {
            tool_count(self.cancel_visible()) + 4
        };
        match key.as_ref() {
            Key::Named(Named::Escape) if self.menu || self.modes => {
                self.menu = false;
                self.modes = false;
                self.focus = 0;
            }
            Key::Named(Named::Escape) => {
                return self
                    .host
                    .release_keyboard()
                    .is_none_or(|action| self.client.command(action));
            }
            Key::Named(Named::Tab) => {
                self.focus = (self.focus + if modifiers.shift() { count - 1 } else { 1 }) % count
            }
            Key::Named(Named::ContextMenu | Named::F10) if self.focus == 0 => {
                self.menu = !self.menu;
                self.modes = false;
            }
            Key::Named(Named::Enter | Named::Space) => {
                let hit = if self.menu {
                    Hit::Scale(self.focus == 0)
                } else if self.modes {
                    Hit::Mode(self.focus.min(4))
                } else {
                    match self.focus {
                        0 => Hit::Grip,
                        1 => Hit::Keyboard,
                        2 => Hit::Capture,
                        3 => Hit::ModeLabel,
                        index => Hit::Action(index - 4),
                    }
                };
                return self
                    .activate(hit)
                    .is_none_or(|action| self.client.command(action));
            }
            Key::Named(key) if self.focus == 0 && !self.menu && !self.modes => {
                let (x, y) = match key {
                    Named::ArrowLeft => (-1, 0),
                    Named::ArrowRight => (1, 0),
                    Named::ArrowUp => (0, -1),
                    Named::ArrowDown => (0, 1),
                    _ => return true,
                };
                let edge = if modifiers.shift() {
                    Edges(i8::from(x != 0), i8::from(y != 0))
                } else {
                    Edges(0, 0)
                };
                self.place(self.full(), x as f32 * 8., y as f32 * 8., edge);
            }
            _ => {}
        }
        true
    }

    fn place(&mut self, before: Rectangle, dx: f32, dy: f32, edge: Edges) {
        let zoom = self.zoom();
        let rect = adjust(
            before,
            self.work,
            Size::new(MIN_WIDTH * zoom, ROW * zoom),
            dx,
            dy,
            edge,
        );
        self.origin = rect.position();
        if edge != Edges(0, 0) {
            let slot = self.lecture();
            self.sizes[slot] = Size::new(rect.width / zoom, rect.height / zoom);
        }
    }
}

/// Left-to-right columns: move grip, keyboard icon, Record/Stop, then the utility strip.
fn columns(width: f32, scale: f32) -> (f32, f32, f32, f32) {
    (
        22. * scale,
        24. * scale,
        53. * scale,
        // The four remaining labels share what the old five-slot strip reserved, so the keyboard
        // icon costs no waveform width at the 260-point minimum.
        (width * 0.48).min(220. * scale),
    )
}

fn tool_count(cancel: bool) -> usize {
    CONTROLS.len() + usize::from(cancel)
}

fn tool_entry(index: usize, cancel: bool) -> Option<(&'static str, Command)> {
    if cancel && index == 0 {
        Some(("Cancel", Command::CancelRecording))
    } else {
        CONTROLS.get(index - usize::from(cancel)).copied()
    }
}

/// The utility controls share the strip evenly now that the keyboard control has left it.
fn tool_box(width: f32, tools: f32, index: usize, count: usize) -> (f32, f32) {
    let slot = tools / count.max(1) as f32;
    (width - tools + slot * index as f32, slot)
}

fn mode_label_box(bounds: Rectangle, index: usize, zoom: f32) -> Rectangle {
    let slot = bounds.width / 5.;
    Rectangle {
        x: slot * index as f32,
        y: bounds.height - 36. * zoom,
        width: slot,
        height: 18. * zoom,
    }
}

fn mode_reason_box(bounds: Rectangle, zoom: f32) -> Rectangle {
    Rectangle {
        x: 0.,
        y: bounds.height - 18. * zoom,
        width: bounds.width,
        height: 18. * zoom,
    }
}

/// The focus ring follows the visible entries of an open menu instead of the
/// underlying control bar that keyboard indices normally address.
fn menu_focus_box(
    bounds: Rectangle,
    focus: usize,
    menu: bool,
    modes: bool,
    zoom: f32,
) -> Option<Rectangle> {
    if menu {
        let width = bounds.width / 2.;
        Some(Rectangle {
            x: if focus == 0 { 0. } else { width },
            y: bounds.height - ROW * zoom,
            width,
            height: ROW * zoom,
        })
    } else if modes {
        Some(mode_label_box(bounds, focus.min(4), zoom))
    } else {
        None
    }
}

fn adjust(rect: Rectangle, work: Size, minimum: Size, dx: f32, dy: f32, edge: Edges) -> Rectangle {
    fn axis(
        start: f32,
        length: f32,
        limit: f32,
        minimum: f32,
        movement: f32,
        edge: i8,
        move_both: bool,
    ) -> (f32, f32) {
        let start = start.clamp(0., limit);
        let end = (start + length).min(limit);
        match edge {
            -1 => {
                let left = (start + movement).clamp(0., (end - minimum).max(0.));
                (left, end - left)
            }
            1 => (
                start,
                (end + movement).clamp((start + minimum).min(limit), limit) - start,
            ),
            _ if move_both => {
                let length = length.min(limit);
                ((start + movement).clamp(0., limit - length), length)
            }
            _ => (start, end - start),
        }
    }
    let move_both = edge == Edges(0, 0);
    let (x, width) = axis(
        rect.x,
        rect.width,
        work.width,
        minimum.width,
        dx,
        edge.0,
        move_both,
    );
    let (y, height) = axis(
        rect.y,
        rect.height,
        work.height,
        minimum.height,
        dy,
        edge.1,
        move_both,
    );
    Rectangle {
        x,
        y,
        width,
        height,
    }
}

impl canvas::Program<Message> for App {
    type State = ();

    fn update(
        &self,
        _: &mut (),
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        // The runtime has the Wayland enter position, but its public CursorEntered event has no coordinates.
        if matches!(event, Event::Mouse(mouse::Event::CursorEntered)) {
            return cursor
                .position_in(bounds)
                .map(|position| canvas::Action::publish(Message::PointerEntered(position)));
        }
        None
    }

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        if !self.mapped {
            return Vec::new();
        }
        let Some((state, shared)) = self.host.presentation() else {
            return Vec::new();
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let zoom = self.zoom();
        let reveal = self.reveal();
        let live = matches!(state.capture, Capture::Recording | Capture::StopTail);
        let color = if state.dark {
            Color::from_rgb8(24, 36, 56)
        } else {
            Color::WHITE
        };
        let ink = if state.dark {
            Color::from_rgb8(233, 239, 252)
        } else {
            Color::from_rgb8(21, 38, 63)
        };
        let blue = if state.dark {
            Color::from_rgb8(164, 199, 255)
        } else {
            Color::from_rgb8(21, 94, 204)
        };
        let red = if state.dark {
            Color::from_rgb8(242, 184, 181)
        } else {
            Color::from_rgb8(179, 38, 30)
        };
        let green = Color::from_rgb8(37, 143, 89);
        let amber = if state.dark {
            Color::from_rgb8(244, 204, 117)
        } else {
            Color::from_rgb8(169, 117, 11)
        };
        let cancel = matches!(
            state.capture,
            Capture::Starting | Capture::Recording | Capture::StopTail
        );
        let dot = if live { red } else { green };
        let blend = Color {
            r: dot.r + (color.r - dot.r) * reveal,
            g: dot.g + (color.g - dot.g) * reveal,
            b: dot.b + (color.b - dot.b) * reveal,
            a: 1.,
        };
        let shape = Path::rounded_rectangle(Point::ORIGIN, bounds.size(), (14. * zoom).into());
        frame.fill(&shape, blend);
        if reveal > CONTROLS_REVEAL {
            let (grip, keyboard, capture, tools) = columns(bounds.width, zoom);
            let alpha = ((reveal - CONTROLS_REVEAL) / (1. - CONTROLS_REVEAL)).clamp(0., 1.);
            let ink = Color { a: alpha, ..ink };
            let label = |frame: &mut canvas::Frame, value: &str, x: f32, y: f32, color| {
                frame.fill_text(canvas::Text {
                    content: value.into(),
                    position: Point::new(x, y),
                    color,
                    size: Pixels(11. * zoom),
                    ..Default::default()
                });
            };
            let bar = self.full().height.min(bounds.height);
            let y = (bar / 2. - 7. * zoom).max(3.);
            label(&mut frame, "⠿", 6. * zoom, y, ink);
            // The approved 24-unit, 1.65-stroke keyboard glyph at the shared 16-unit optical size.
            draw_keyboard(
                &mut frame,
                grip + (keyboard - 16. * zoom) / 2.,
                bar / 2. - 8. * zoom,
                16. * zoom,
                ink,
            );
            label(
                &mut frame,
                if live {
                    "Stop"
                } else if state.capture == Capture::Starting {
                    "Opening"
                } else {
                    "Record"
                },
                grip + keyboard,
                y,
                if live {
                    red
                } else if state.capture == Capture::Starting {
                    blue
                } else {
                    amber
                },
            );
            let meter_x = grip + keyboard + capture;
            let meter_width = (bounds.width - meter_x - tools - 8. * zoom).max(0.);
            frame.with_clip(
                Rectangle {
                    x: meter_x,
                    y: 0.,
                    width: meter_width,
                    height: bar,
                },
                |frame| {
                    frame.translate(Vector::new(meter_x, 0.));
                    if state.finishing {
                        draw_progress(frame, state, shared, 0., meter_width, bar, blue, zoom);
                        let status = if state.estimate_unavailable {
                            "Estimate unavailable".into()
                        } else {
                            match (state.fraction, state.eta) {
                                (Some(1.0), _) => "Finishing…".into(),
                                (_, Some(seconds)) => format!("≈{seconds}s left"),
                                (Some(_), None) => "Estimating…".into(),
                                _ => "Time unavailable".into(),
                            }
                        };
                        label(frame, &status, 3. * zoom, y, ink);
                    } else {
                        if let Some(shared) = shared {
                            draw_wave(frame, shared, 0., meter_width, bar, blue);
                        }
                        let status = if live {
                            format!("{} · {}", state.mode, elapsed(state.elapsed))
                        } else {
                            state.mode.clone()
                        };
                        label(frame, &status, 3. * zoom, y, ink);
                    }
                },
            );
            let count = tool_count(cancel);
            let cancel_hover = cancel
                && self
                    .pointer
                    .and_then(|point| self.hit(point))
                    == Some(Hit::Action(0));
            for index in 0..count {
                let Some((name, _)) = tool_entry(index, cancel) else {
                    continue;
                };
                let (x, width) = tool_box(bounds.width, tools, index, count);
                let is_cancel = cancel && index == 0;
                let armed = is_cancel && state.cancel_armed;
                frame.with_clip(
                    Rectangle {
                        x,
                        y: 0.,
                        width,
                        height: bar,
                    },
                    |frame| {
                        frame.translate(Vector::new(x, 0.));
                        if armed {
                            frame.fill_rectangle(
                                Point::new(2. * zoom, 5. * zoom),
                                Size::new((width - 4. * zoom).max(1.), (bar - 10. * zoom).max(1.)),
                                Color { a: 0.18, ..red },
                            );
                        }
                        let color = if is_cancel && (armed || cancel_hover) {
                            red
                        } else {
                            ink
                        };
                        label(frame, name, 2. * zoom, y, color);
                    },
                );
            }
            if self.host.view(0).keyboard == Keyboard::Focused {
                let path = if let Some(rect) =
                    menu_focus_box(bounds, self.focus, self.menu, self.modes, zoom)
                {
                    Path::rounded_rectangle(
                        Point::new(rect.x + 2. * zoom, rect.y + 2. * zoom),
                        Size::new(
                            (rect.width - 4. * zoom).max(1.),
                            (rect.height - 4. * zoom).max(1.),
                        ),
                        (4. * zoom).into(),
                    )
                } else {
                    let (x, width) = match self.focus {
                        0 => (4. * zoom, grip - 4. * zoom),
                        1 => (grip, keyboard),
                        2 => (grip + keyboard, capture),
                        3 => (meter_x, meter_width),
                        index => tool_box(bounds.width, tools, index - 4, count),
                    };
                    Path::rounded_rectangle(
                        Point::new(x, 4. * zoom),
                        Size::new(width, (bar - 8. * zoom).max(1.)),
                        (4. * zoom).into(),
                    )
                };
                frame.stroke(
                    &path,
                    Stroke::default().with_width(2. * zoom).with_color(blue),
                );
            }
            let mut line = bar;
            for text in [&state.caption, &state.speaker, &state.warning]
                .into_iter()
                .filter_map(Option::as_deref)
            {
                frame.with_clip(
                    Rectangle {
                        x: 7. * zoom,
                        y: line,
                        width: (bounds.width - 14. * zoom).max(0.),
                        height: 19. * zoom,
                    },
                    |frame| {
                        frame.translate(Vector::new(7. * zoom, line));
                        label(
                            frame,
                            &text.lines().collect::<Vec<_>>().join(" "),
                            0.,
                            2. * zoom,
                            ink,
                        );
                    },
                );
                line += 19. * zoom;
            }
            if self.menu {
                label(
                    &mut frame,
                    "+ font size",
                    10. * zoom,
                    bounds.height - 25. * zoom,
                    blue,
                );
                label(
                    &mut frame,
                    "- font size",
                    bounds.width / 2.,
                    bounds.height - 25. * zoom,
                    blue,
                );
            } else if self.modes {
                let capturing = matches!(
                    state.capture,
                    Capture::Starting | Capture::Recording | Capture::StopTail
                );
                for (index, target) in platform_actions::live_modes::MODES.iter().enumerate() {
                    let blocked =
                        platform_actions::live_modes::switch_block_reason(&state.mode, target, capturing);
                    let label_box = mode_label_box(bounds, index, zoom);
                    frame.with_clip(
                        label_box,
                        |frame| {
                            label(
                                frame,
                                target,
                                label_box.x + 4. * zoom,
                                label_box.y,
                                if blocked.is_some() { ink } else { blue },
                            );
                        },
                    );
                }
                let reason = platform_actions::live_modes::switch_block_reason(
                    &state.mode,
                    "Lecture",
                    capturing,
                )
                .or_else(|| {
                    platform_actions::live_modes::switch_block_reason(
                        &state.mode,
                        &state.mode,
                        capturing,
                    )
                });
                if let Some(reason) = reason {
                    let reason_box = mode_reason_box(bounds, zoom);
                    frame.with_clip(
                        reason_box,
                        |frame| {
                            label(
                                frame,
                                reason,
                                8. * zoom,
                                reason_box.y,
                                ink,
                            );
                        },
                    );
                }
            }
        }
        vec![frame.into_geometry()]
    }
}

fn draw_wave(
    frame: &mut canvas::Frame,
    shared: &Frame,
    x: f32,
    width: f32,
    height: f32,
    color: Color,
) {
    let pitch = width / shared.levels.len().max(1) as f32;
    for (index, level) in shared.levels.iter().enumerate() {
        let bar = (height * *level as f32 * 0.8).max(1.);
        frame.fill_rectangle(
            Point::new(x + pitch * index as f32, (height - bar) / 2.),
            Size::new((pitch * 0.64).max(0.5), bar),
            Color { a: 0.45, ..color },
        );
    }
}

/// Draw the approved keyboard glyph inside a `size` box at `(x, y)`, matching the 24-unit canvas
/// and 1.65 stroke of the shared icon set.
fn draw_keyboard(frame: &mut canvas::Frame, x: f32, y: f32, size: f32, ink: Color) {
    let unit = size / 24.;
    let cap = Path::rounded_rectangle(
        Point::new(x + 2. * unit, y + 6. * unit),
        Size::new(20. * unit, 13. * unit),
        (2. * unit).into(),
    );
    frame.stroke(
        &cap,
        Stroke::default()
            .with_width(1.65 * unit)
            .with_color(ink)
            .with_line_join(canvas::LineJoin::Round),
    );
    let keys = Path::new(|builder| {
        for key in [5., 9., 13., 17., 21.] {
            builder.move_to(Point::new(x + key * unit, y + 10. * unit));
            builder.line_to(Point::new(x + (key + 1.) * unit, y + 10. * unit));
        }
        builder.move_to(Point::new(x + 6. * unit, y + 14. * unit));
        builder.line_to(Point::new(x + 7. * unit, y + 14. * unit));
        builder.move_to(Point::new(x + 10. * unit, y + 14. * unit));
        builder.line_to(Point::new(x + 17. * unit, y + 14. * unit));
    });
    frame.stroke(
        &keys,
        Stroke::default()
            .with_width(1.65 * unit)
            .with_color(ink)
            .with_line_cap(canvas::LineCap::Round)
            .with_line_join(canvas::LineJoin::Round),
    );
}

fn draw_progress(
    frame: &mut canvas::Frame,
    state: &Snapshot,
    shared: Option<&Frame>,
    x: f32,
    width: f32,
    height: f32,
    color: Color,
    zoom: f32,
) {
    let Some(fraction) = state.fraction else {
        return;
    };
    let fill = width * fraction as f32;
    let rect = Rectangle {
        x,
        y: 4. * zoom,
        width: fill,
        height: (height - 8. * zoom).max(0.),
    };
    frame.fill_rectangle(rect.position(), rect.size(), Color { a: 0.2, ..color });
    if let Some(shared) = shared.filter(|_| {
        state.progress_style != ProgressBarStyle::Simplified
            && fraction > 0.
            && fraction < 1.
    }) {
        frame.with_clip(rect, |frame| {
            let pitch = 8. * zoom;
            let phase = if state.estimate_unavailable { 0. } else { shared.stripe_phase };
            let offset = phase as f32 * pitch;
            for index in 0..((fill + height) / pitch).ceil() as usize {
                let left = index as f32 * pitch + offset - height;
                frame.stroke(
                    &Path::line(Point::new(left, height), Point::new(left + height, 0.)),
                    Stroke::default().with_color(Color { a: 0.25, ..color }),
                );
            }
        });
    }
}

fn elapsed(seconds: u32) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}min {}s", seconds / 60, seconds % 60),
        3600..86400 => format!("{}h {}min", seconds / 3600, seconds / 60 % 60),
        _ => format!("{}d {}h", seconds / 86400, seconds / 3600 % 24),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_visible_hide_control_is_not_the_capture_dot_during_reveal() {
        let extent = Extent {
            x: 0,
            y: 0,
            width: 251,
            height: 35,
            radius: 14,
        };
        assert_eq!(
            extent.hit(Point::new(238., 18.), 40., 1., 0.6, false, false, false),
            Some(Hit::Action(3)),
        );
        let compact = Extent {
            width: 140,
            ..extent
        };
        assert_eq!(
            compact.hit(Point::new(80., 18.), 40., 1., 0.48, false, false, false),
            Some(Hit::Action(0)),
        );
        assert_eq!(
            extent.hit(Point::new(140., 18.), 40., 1., 0.6, false, false, true),
            Some(Hit::Action(0)),
        );
        assert_eq!(
            extent.hit(Point::new(110., 18.), 40., 1., 0.6, false, false, true),
            Some(Hit::ModeLabel),
        );
    }

    #[test]
    fn mode_menu_hit_testing_uses_only_the_visible_label_boxes() {
        let bounds = Rectangle {
            x: 0.,
            y: 0.,
            width: 300.,
            height: 100.,
        };
        let extent = Extent {
            x: 0,
            y: 0,
            width: 300,
            height: 100,
            radius: 14,
        };
        for index in 0..platform_actions::live_modes::MODES.len() {
            let label = mode_label_box(bounds, index, 1.);
            let point = Point::new(label.x + label.width / 2., label.y + label.height / 2.);
            assert_eq!(
                extent.hit(point, 40., 1., 1., false, true, false),
                Some(Hit::Mode(index)),
                "label {index} at {point:?}"
            );
        }
        let reason = mode_reason_box(bounds, 1.);
        assert_eq!(
            extent.hit(
                Point::new(reason.x + reason.width / 2., reason.y + reason.height / 2.),
                40.,
                1.,
                1.,
                false,
                true,
                false,
            ),
            None,
            "the Lecture reason row is informational, not a mode button"
        );
        let label = mode_label_box(bounds, 0, 1.);
        assert_eq!(
            extent.hit(
                Point::new(label.x + 2., label.y - 2.),
                40.,
                1.,
                1.,
                false,
                true,
                false,
            ),
            None,
            "gaps around the visible label boxes do not activate a mode"
        );
    }

    #[test]
    fn open_menu_focus_rings_follow_visible_menu_entries() {
        let bounds = Rectangle {
            x: 0.,
            y: 0.,
            width: 300.,
            height: 100.,
        };
        for index in 0..platform_actions::live_modes::MODES.len() {
            assert_eq!(
                menu_focus_box(bounds, index, false, true, 1.),
                Some(mode_label_box(bounds, index, 1.)),
                "mode entry {index}"
            );
        }
        assert_eq!(
            menu_focus_box(bounds, 0, true, false, 1.),
            Some(Rectangle {
                x: 0.,
                y: bounds.height - ROW,
                width: 150.,
                height: ROW,
            })
        );
        assert_eq!(
            menu_focus_box(bounds, 1, true, false, 1.),
            Some(Rectangle {
                x: 150.,
                y: bounds.height - ROW,
                width: 150.,
                height: ROW,
            })
        );
        assert_eq!(menu_focus_box(bounds, 3, false, false, 1.), None);
    }

    #[test]
    fn an_expanding_background_outside_the_dot_cannot_start_capture() {
        let extent = Extent {
            x: 0,
            y: 0,
            width: 140,
            height: 32,
            radius: 14,
        };
        assert_eq!(
            extent.hit(Point::new(125., 16.), 40., 1., 0.3, false, false, false),
            None
        );
        assert_eq!(
            extent.hit(Point::new(70., 16.), 40., 1., 0.3, false, false, false),
            Some(Hit::Capture),
        );
    }

    #[test]
    fn mode_menu_titles_and_reason_stay_inside_their_clipped_slots() {
        let bounds = Rectangle {
            x: 0.,
            y: 0.,
            width: 260.,
            height: 100.,
        };
        let mut previous_right = -1.;
        for index in 0..5 {
            let label_box = mode_label_box(bounds, index, 1.);
            assert!(label_box.x >= 0.);
            assert!(label_box.width > 0. && label_box.width < bounds.width);
            assert!(label_box.x >= previous_right - 0.001);
            assert!(label_box.x + label_box.width <= bounds.width + 0.001);
            assert!(label_box.y >= 0. && label_box.y + label_box.height <= bounds.height);
            previous_right = label_box.x + label_box.width;
        }
        let reason_box = mode_reason_box(bounds, 1.);
        assert_eq!(reason_box.x, 0.);
        assert!(reason_box.width <= bounds.width);
        assert!(reason_box.y >= 0. && reason_box.y + reason_box.height <= bounds.height);
        assert_eq!(
            tool_entry(0, true),
            Some(("Cancel", Command::CancelRecording)),
        );
    }

    #[test]
    fn north_west_resize_cannot_move_the_opposite_edges_or_leave_the_output() {
        let rect = Rectangle {
            x: 40.,
            y: 50.,
            width: 300.,
            height: 60.,
        };
        let changed = adjust(
            rect,
            Size::new(800., 600.),
            Size::new(260., 40.),
            -80.,
            100.,
            Edges(-1, -1),
        );
        assert_eq!(
            changed,
            Rectangle {
                x: 0.,
                y: 70.,
                width: 340.,
                height: 40.
            }
        );
    }
}
