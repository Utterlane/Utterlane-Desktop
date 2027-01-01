use super::*;
use super::waveform::{VISIBLE, Waveform};
use crate::workspace::{
    Look, action_button, named_action_button, standard_button, standard_button_widget,
};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, renderer, widget::{Tree, tree}};
use iced::widget::{
    button, column, container, mouse_area, pin, responsive, row, scrollable, sensor, space, stack,
    svg, text, tooltip,
};
use iced::{Border, Center, Color, Degrees, Fill, Length, Renderer, Theme, color, gradient};
use renderer::Renderer as _;
use std::sync::LazyLock;

fn shape(fill: Color, radius: f32) -> container::Style {
    container::Style::default()
        .background(fill)
        .border(Border::default().rounded(radius))
}

const DOT_RADIUS: f32 = 8.;

fn mixed_color(from: Color, to: Color, progress: f32) -> Color {
    let mix = |a, b| motion::mix(a, b, progress);
    Color::from_rgba(mix(from.r, to.r), mix(from.g, to.g), mix(from.b, to.b), mix(from.a, to.a))
}

fn dot_color(theme: &Theme, recording: bool) -> Color {
    if recording { theme.palette().danger } else { color!(0x238763) }
}

/// One pointer keeps ownership even when the dot has already become a panel.
struct DotInput {
    id: window::Id,
    active: Option<Pointer>,
    accept_press: bool,
    origin: Point,
    scale: f32,
}

struct DotInputState {
    active: Option<Pointer>,
    // Button events carry no point. Keep the last actual move in event order;
    // Iced's cursor snapshot may already show a later event in the batch.
    cursor: Option<Option<Point>>,
    origin: Point,
}

impl Widget<Message, Theme, Renderer> for DotInput {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<DotInputState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(DotInputState { active: self.active, cursor: None, origin: self.origin })
    }

    fn diff(&self, tree: &mut Tree) {
        tree.state.downcast_mut::<DotInputState>().active = self.active;
    }

    fn size(&self) -> Size<Length> {
        Size::new(Fill, Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, Fill, Fill)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        use iced::{Event as Input, touch::Event as Touch};
        use mouse::{Button::Left, Event as Mouse};
        let bounds = layout.bounds();
        let mouse = Pointer::Mouse;
        let state = tree.state.downcast_mut::<DotInputState>();
        let pointer_event = matches!(event, Input::Mouse(_) | Input::Touch(_));
        match *event {
            Input::Window(window::Event::Moved(point)) => {
                state.origin = Point::new(point.x * self.scale, point.y * self.scale);
            }
            Input::Mouse(Mouse::CursorMoved { position }) => state.cursor = Some(Some(position)),
            Input::Mouse(Mouse::CursorLeft) => state.cursor = Some(None),
            Input::Mouse(Mouse::CursorEntered) => state.cursor = Some(cursor.position()),
            _ => {}
        }
        let cursor = state.cursor.unwrap_or_else(|| cursor.position());
        let screen = |point: Point| state.origin + Vector::new(point.x * self.scale, point.y * self.scale);
        let inside = |point: Point| bounds.contains(point);
        let can_press = self.accept_press && state.active.is_none();
        let action = match *event {
            Input::Mouse(Mouse::ButtonPressed(Left)) if can_press => {
                cursor.filter(|&point| inside(point)).map(|point| Event::DotPress(mouse, screen(point)))
            }
            Input::Touch(Touch::FingerPressed { id, position }) if can_press && inside(position) => {
                Some(Event::DotPress(Pointer::Finger(id), screen(position)))
            }
            Input::Mouse(Mouse::CursorMoved { position }) if state.active == Some(mouse) => {
                Some(Event::DotMotion(mouse, screen(position)))
            }
            Input::Touch(Touch::FingerMoved { id, position }) if state.active == Some(Pointer::Finger(id)) => {
                Some(Event::DotMotion(Pointer::Finger(id), screen(position)))
            }
            Input::Mouse(Mouse::ButtonReleased(Left)) if state.active == Some(mouse) => {
                Some(Event::DotUp(mouse, cursor.filter(|&point| inside(point)).map(screen)))
            }
            Input::Touch(Touch::FingerLifted { id, position }) if state.active == Some(Pointer::Finger(id)) => {
                Some(Event::DotUp(Pointer::Finger(id), inside(position).then(|| screen(position))))
            }
            Input::Touch(Touch::FingerLost { id, .. }) if state.active == Some(Pointer::Finger(id)) => {
                Some(Event::DotUp(Pointer::Finger(id), None))
            }
            Input::Window(window::Event::Unfocused) => state.active.map(|pointer| Event::DotUp(pointer, None)),
            _ => None,
        };
        if let Some(event) = action {
            // Apply this before publishing: Iced can deliver a release in this very batch.
            match event {
                Event::DotPress(pointer, _) => state.active = Some(pointer),
                Event::DotUp(_, _) => state.active = None,
                _ => {}
            }
            shell.publish(Message::HudEvent(self.id, event));
        }
        if pointer_event && (action.is_some() || state.active.is_some() || self.accept_press) {
            shell.capture_event();
        }
    }

    fn draw(&self, _: &Tree, _: &mut Renderer, _: &Theme, _: &renderer::Style, _: Layout<'_>, _: mouse::Cursor, _: &Rectangle) {}

    fn mouse_interaction(&self, _: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, _: &Rectangle, _: &Renderer) -> mouse::Interaction {
        if self.accept_press && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }
}

fn hint<'a>(control: Element<'a, Message>, label: &'static str) -> Element<'a, Message> {
    tooltip(
        control,
        text(label).size(12),
        tooltip::Position::FollowCursor,
    )
    .padding(5)
    .style(container::rounded_box)
    .snap_within_viewport(true)
    .into()
}

// Reuse the approved paths. A handle, rather than re-parsed SVG text, is shared across telemetry updates.
macro_rules! icon {
    ($source:expr,$color:expr) => {{
        static ART: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory($source));
        svg(ART.clone())
            .width(16)
            .height(16)
            .style(move |_, _| svg::Style {
                color: Some($color),
            })
    }};
}

fn tool<'a>(
    content: impl Into<Element<'a, Message>>,
    label: &'static str,
    action: Option<Message>,
    width: f32,
) -> Element<'a, Message> {
    let button = button(container(content).center_x(Fill).center_y(Fill))
        .padding(0)
        .width(width)
        .height(28)
        .style(button::text);
    let control = if matches!(action, Some(Message::HudSettings)) {
        crate::workspace::named_action_button(super::SETTINGS_ID, button, action)
    } else {
        action_button(button, action)
    };
    hint(control, label)
}

fn gradient_bar(theme: &Theme) -> container::Style {
    let stops = if theme.extended_palette().is_dark {
        [color!(0x6542AA), color!(0x3459B4), color!(0x086FAC)]
    } else {
        [color!(0x7750BC), color!(0x365ECD), color!(0x067BC9)]
    };
    container::Style::default()
        .background(
            gradient::Linear::new(Degrees(90.))
                .add_stop(0., stops[0])
                .add_stop(0.5, stops[1])
                .add_stop(1., stops[2]),
        )
        .border(Border::default().rounded(16))
}

struct Signal<'a> {
    sequence: u64,
    levels: &'a [u8],
}

impl Widget<Message, Theme, Renderer> for Signal<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Waveform>()
    }

    fn state(&self) -> tree::State {
        let mut waveform = Waveform::new();
        waveform.observe(self.sequence, self.levels, Instant::now());
        tree::State::new(waveform)
    }

    fn diff(&self, tree: &mut Tree) {
        tree.state.downcast_mut::<Waveform>().observe(self.sequence, self.levels, Instant::now());
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        if let iced::Event::Window(window::Event::RedrawRequested(now)) = event {
            if let Some(next) = tree.state.downcast_mut::<Waveform>().request_frame(*now) {
                // 60 Hz on the HUD window alone. `NextFrame` free-runs where the compositor does
                // not throttle, and a 16 ms app timer aliases a 60 Hz panel and rebuilds every window.
                shell.request_redraw_at(next);
            }
        }
    }

    fn size(&self) -> Size<Length> {
        Size::new(Fill, Length::Fixed(22.))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, Fill, 22.)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let count = VISIBLE.min((bounds.width / 3.) as usize);
        if count == 0 {
            return;
        }
        let step = bounds.width / count as f32;
        let frame = tree.state.downcast_ref::<Waveform>().frame(Instant::now());
        renderer.with_layer(bounds, |renderer| {
            // More display columns than measured samples: each column samples the envelope at its
            // fractional position, so the shape keeps moving between meter batches instead of
            // stepping one whole sample at a time.
            let pitch = 3.;
            let columns = (bounds.width / pitch).floor() as usize;
            for index in 0..columns {
                let from_right = index as f32 * pitch;
                let x = bounds.x + bounds.width - 1. - from_right;
                if x + 2. <= bounds.x {
                    break;
                }
                let Some(level) = frame.level_at_x(from_right, step) else {
                    continue;
                };
                let height = (bounds.height * level / 100.).max(1.);
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x,
                            y: bounds.y + (bounds.height - height) * 0.5,
                            width: 2.,
                            height,
                        },
                        border: Border::default().rounded(1.),
                        ..renderer::Quad::default()
                    },
                    Color::WHITE,
                );
            }
        });
    }
}

#[cfg(test)]
mod waveform_widget_tests {
    use super::*;
    use iced::advanced::renderer::Headless;
    use iced::{Font, Pixels};

    #[test]
    fn a_measured_peak_moves_between_columns_without_losing_height() {
        let mut signal = Signal {
            sequence: 10,
            levels: &[0, 100, 100, 0, 0, 0, 0, 0, 0, 0],
        };
        let mut tree = Tree::new(&signal as &dyn Widget<Message, Theme, Renderer>);
        let size = Size::new(192., 22.);
        let viewport = Rectangle::with_size(size);
        let paint = |signal: &mut Signal<'_>, tree: &mut Tree| {
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let node = signal.layout(tree, &renderer, &layout::Limits::new(Size::ZERO, size));
            signal.draw(
                tree,
                &mut renderer,
                &theme(false),
                &renderer::Style::default(),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &viewport,
            );
            let pixels = renderer.screenshot(Size::new(768, 88), 4., Color::BLACK);
            pixels[20 * 768 * 4..21 * 768 * 4]
                .chunks_exact(4)
                .position(|pixel| pixel == [255, 255, 255, 255])
                .expect("the measured peak must remain tall while it scrolls")
        };

        let initial = paint(&mut signal, &mut tree);
        // The clock advances with wall time, independently of a new meter batch.
        std::thread::sleep(Duration::from_millis(20));
        let between = paint(&mut signal, &mut tree);
        assert!(between < initial, "initial {initial} between {between}");
    }

    #[test]
    fn visible_waveform_draws_measured_columns_at_both_ends_of_the_transition() {
        let mut signal = Signal {
            sequence: 12,
            levels: &[20, 40, 60, 100, 100, 50, 20, 40, 60, 100, 100, 50],
        };
        let mut tree = Tree::new(&signal as &dyn Widget<Message, Theme, Renderer>);
        let size = Size::new(192., 22.);
        let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let node = signal.layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
        let viewport = Rectangle::with_size(size);
        for dark in [false, true] {
            renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            signal.draw(
                &tree,
                &mut renderer,
                &theme(dark),
                &renderer::Style::default(),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &viewport,
            );
            let pixels = renderer.screenshot(Size::new(192, 22), 1., Color::BLACK);
            assert!(pixels.chunks_exact(4).any(|pixel| pixel == [255, 255, 255, 255]));
        }
    }
}

fn edges(size: Size) -> [(window::Direction, Rectangle, mouse::Interaction); 8] {
    use mouse::Interaction::*;
    use window::Direction::*;
    let (w, h) = (size.width, size.height);
    let rect = |x, y, width, height| Rectangle {
        x,
        y,
        width,
        height,
    };
    [
        (
            North,
            rect(10., 0., (w - 20.).max(0.), 6.),
            ResizingVertically,
        ),
        (
            South,
            rect(10., h - 6., (w - 20.).max(0.), 6.),
            ResizingVertically,
        ),
        (
            West,
            rect(0., 10., 6., (h - 20.).max(0.)),
            ResizingHorizontally,
        ),
        (
            East,
            rect(w - 6., 10., 6., (h - 20.).max(0.)),
            ResizingHorizontally,
        ),
        (NorthWest, rect(0., 0., 10., 10.), ResizingDiagonallyDown),
        (NorthEast, rect(w - 10., 0., 10., 10.), ResizingDiagonallyUp),
        (SouthWest, rect(0., h - 10., 10., 10.), ResizingDiagonallyUp),
        (
            SouthEast,
            rect(w - 10., h - 10., 10., 10.),
            ResizingDiagonallyDown,
        ),
    ]
}

pub(crate) fn view(app: &App) -> Element<'_, Message> {
    let Some(id) = app.hud else {
        return space().into();
    };
    let event = move |e| Message::HudEvent(id, e);
    let state = &app.hud_state;
    let reveal = state.current.map_or(1., |frame| frame.reveal);
    let active = state.dot_press.map(|press| press.pointer);
    let input = Element::new(DotInput {
        id,
        active,
        accept_press: state.current.is_some_and(|frame| frame.collapsed && frame.reveal == 0.),
        origin: state.actual_origin.or_else(|| state.current.map(|frame| frame.rect.position())).unwrap_or(Point::ORIGIN),
        scale: state.scale(),
    });
    if reveal == 0. {
        let recording = app.workspace.active;
        let spot = container(space())
            .width(2. * DOT_RADIUS)
            .height(2. * DOT_RADIUS)
            .style(move |theme: &Theme| {
                shape(dot_color(theme, recording), DOT_RADIUS).border(
                    Border::default()
                        .rounded(DOT_RADIUS)
                        .width(2)
                        .color(theme.extended_palette().secondary.base.color),
                )
            });
        let keyboard_control = hint(
            named_action_button(
                "floating-controls-dot",
                button(container(spot).center_x(Fill).center_y(Fill))
                    .width(Fill)
                    .height(Fill)
                    .padding(0)
                    .style(button::text),
                Some(event(Event::Reveal)),
            ),
            "Tap to record · Hold to move",
        );
        return stack![keyboard_control, input].into();
    }
    let panel = responsive(move |size| {
        let width=tool_width(size.width);
        let ink=app.theme().palette().text;
        let grip_icon=icon!(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="none" stroke="black" stroke-linecap="round" stroke-width="3.4" stroke-dasharray=".1 5" d="M9 6v13m6-13v13"/></svg>"#.as_slice(),ink);
        let grip=mouse_area(container(grip_icon).center_x(Fill).center_y(Fill))
            .on_press(event(Event::StartMove))
            .on_right_press(event(Event::ToggleScaleMenu(false)))
            .interaction(mouse::Interaction::Grab);
        let grip=hint(named_action_button(GRIP,button(grip).width(width).height(28).padding(0).style(button::text),
            Some(event(Event::Reveal))),"Drag to move; right-click for size; Shift + arrows to resize");
        let w=&app.workspace;
        let finishing = app.hud_finishing.visible(w.can_stop);
        let record = container(space()).width(14).height(14).style(move |t: &Theme| {
            let fill = if w.can_stop {
                t.palette().danger
            } else {
                let rgb = hud_core::record_button_color(t.extended_palette().is_dark, false);
                Color::from_rgb8(rgb[0], rgb[1], rgb[2])
            };
            shape(fill, if w.can_stop { 3. } else { 7. })
        });
        let (label, action) = if w.can_stop {
            ("Stop recording", Some(Message::HudStop))
        } else {
            ("Start recording", w.can_start.then_some(Message::HudStart))
        };
        let record = hint(named_action_button(
            RECORD_ID,
            button(container(record).center_x(Fill).center_y(Fill))
                .padding(0).width(width).height(28).style(button::text),
            action,
        ), label);
        let mode=named_action_button(
            super::MODE_ID,
            button(text(&w.mode).size(12).color(Color::WHITE)).padding([1,3]).style(button::text),
            Some(event(Event::ToggleModes)),
        );
        let signal = if w.active {
            Signal { sequence: app.meter_sequence, levels: &app.levels }
        } else {
            Signal { sequence: 0, levels: &[] }
        };
        let wave_slots = if w.can_stop { 8. } else { 7. };
        let wave: Element<'_, Message> = if let Some(take) = finishing {
            crate::progress::hud_finishing(
                take,
                size.width - 16. - wave_slots * width,
                app.progress_bar_style(),
            )
        } else {
            let mut contents = row![Element::new(signal)].align_y(Center).spacing(4);
            if let Some(elapsed) = app.recording_elapsed() {
                let clock = container(text(elapsed).size(11).wrapping(text::Wrapping::None).color(color!(0xD6E5FF)))
                    .padding([0, 4]).style(|_| shape(color!(0x233954), 5.));
                if size.width - 16. - wave_slots * width < 145. {
                    let narrow_mode = named_action_button(
                        super::MODE_ID,
                        button(text(&w.mode).size(11).line_height(iced::widget::text::LineHeight::Absolute(12.0.into())).color(Color::WHITE))
                            .padding([0, 2]).style(button::text),
                        Some(event(Event::ToggleModes)),
                    );
                    contents = contents.push(column![
                        narrow_mode,
                        clock,
                    ].align_x(Center));
                } else {
                    contents = contents.push(mode).push(clock);
                }
            } else {
                contents = contents.push(mode);
            }
            container(contents)
                .padding([0,6]).width(Fill).height(28).align_y(Center).style(gradient_bar).into()
        };
        // The approved keyboard glyph from the mockup's 24-unit, 1.65-stroke set. It joins the other
        // top-row icons at the same 16-unit optical size, so its accessible name and tooltip carry the words.
        let keyboard=icon!(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g fill="none" stroke="black" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="6" width="20" height="13" rx="2"/><path d="M5 10h1m3 0h1m3 0h1m3 0h1M6 14h1m3 0h7"/></g></svg>"#.as_slice(),ink);
        let recents=icon!(include_bytes!("../../workspace/assets/history.svg").as_slice(),ink);
        let settings=icon!(include_bytes!("../../workspace/assets/settings.svg").as_slice(),ink);
        let restore=icon!(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g fill="none" stroke="black" stroke-width="1.65"><rect x="2.5" y="4" width="19" height="16" rx="2"/><path d="M3 9h18"/></g></svg>"#.as_slice(),ink);
        let close=icon!(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="none" stroke="black" stroke-width="1.65" d="m6 6 12 12M6 18 18 6"/></svg>"#.as_slice(),ink);
        let armed = app.hud_cancel_armed();
        let cancel_tint = if armed || state.cancel_hover {
            app.theme().palette().danger
        } else {
            ink
        };
        let cancel_icon = icon!(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g fill="none" stroke="black" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v6M14 11v6"/></g></svg>"#.as_slice(),cancel_tint);
        let cancel_content = mouse_area(
            container(cancel_icon).center_x(Fill).center_y(Fill),
        )
        .on_enter(event(Event::CancelHover(true)))
        .on_exit(event(Event::CancelHover(false)));
        let cancel_button = button(cancel_content)
            .padding(0)
            .width(width)
            .height(28)
            .style(move |theme: &Theme, status: button::Status| {
                let danger = theme.palette().danger;
                let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
                button::Style {
                    background: if armed {
                        Some(Color { a: 0.18, ..danger }.into())
                    } else if hovered {
                        Some(Color { a: 0.14, ..danger }.into())
                    } else {
                        None
                    },
                    text_color: if armed { danger } else { theme.palette().text },
                    border: if armed {
                        Border::default().rounded(8).width(1).color(danger)
                    } else {
                        Border::default().rounded(8).width(1).color(Color::TRANSPARENT)
                    },
                    ..Default::default()
                }
            });
        let cancel: Element<'_, Message> = hint(
            named_action_button(CANCEL_ID, cancel_button, Some(event(Event::CancelRecording))),
            "Cancel recording",
        );
        // Keep the keyboard control immediately left of Record: the move grip and its scale menu come first,
        // then the explicit keyboard visit, then the capture action the rest of the bar follows.
        let keyboard_control = hint(
            named_action_button(
                KEYBOARD,
                button(container(keyboard).center_x(Fill).center_y(Fill))
                    .padding(0).width(width).height(28).style(button::text),
                Some(Message::HudKeyboardControl(id)),
            ),
            if state.keyboard_visit.is_some() {
                "Keyboard control · Esc to leave"
            } else {
                "Keyboard control"
            },
        );
        let mut bar=row![grip,keyboard_control,record,wave];
        if w.can_stop {
            // The cancel control sits at the start of the right-hand utility group,
            // separated from Stop by the waveform and separated from Hide by the
            // three utility controls.
            bar = bar.push(cancel);
        }
        bar = bar.push(tool(recents,"Recent transcripts",Some(Message::PickRecents),width))
            .push(tool(settings,"Settings",Some(Message::HudSettings),width))
            .push(tool(restore,"Show main window",Some(Message::Restore),width))
            .push(tool(close,"Hide controls — recording continues",Some(Message::HideHud),width));
        let bar = bar
            .padding([6,8]).width(Fill).height(state.current.map_or(40.,|f|f.bar)).align_y(Center);
        let mut body = column![bar];
        if state.scale_menu {
            let item = |name, label, increase| {
                named_action_button(
                    name,
                    standard_button_widget(label, Look::Command, true).width(Fill).height(28),
                    app.prefs.next_hud_scale(increase).map(|_| event(Event::StepScale(increase))),
                )
            };
            let menu = column![
                item(SCALE_UP, "+ font size", true),
                item(SCALE_DOWN, "- font size", false),
            ].spacing(2).padding(4);
            body = body.push(container(container(menu).width(150).style(container::rounded_box))
                .height(SCALE_MENU_HEIGHT).padding([0, 8]));
        }
        if app.hud_has_output() {
            let mut output=column![].spacing(4).padding([0,8]).width(Fill);
            if app.capture_interruption().is_some() {
                output = output.push(crate::surfaces::capture_interruption(app, true));
            }
            if let Some(message) = app.capture_route_warning() {
                output = output.push(text(message).size(14).color(app.theme().palette().warning));
            }
            if let Some(reason) = finishing.and_then(|take| take.reason()) {
                output = output.push(text(reason).size(12).width(Fill));
            }
            if let Some(warning) = &w.discard_warning {
                output=output.push(text(warning).size(14).color(app.theme().palette().warning));
            }
            if let Some(caption) = app.hud_caption() {
                let font=if w.mode=="Lecture"{18.}else{15.};
                let line=1.4*font;
                // Bottom-anchored native text layout keeps the newest two wrapped lines, including CJK, instead of guessing line breaks from character count.
                output=output.push(container(scrollable(text(crate::caption::tail(caption,512)).size(font)
                    .line_height(iced::widget::text::LineHeight::Absolute(line.into())).width(Fill))
                    .anchor_bottom().height(Length::Shrink)).max_height(2.*line).clip(true));
            }
            if let Some(status) = app.hud_opening_status() {
                output=output.push(text(status).size(12));
            }
            if w.active && !app.caption_status.is_empty() {
                output=output.push(text(&app.caption_status).size(12));
            }
            if w.active && let Some(speaker) = &app.speaker_caption {
                output = output.push(text(speaker).size(12));
            }
            if let Some(warning)=&app.warning {output=output.push(text(warning).size(14).color(app.theme().palette().warning));}
            if let Some(hour)=app.reminder {output=output.push(standard_button(format!("Recording reminder · {hour} h · Dismiss"),Some(Message::DismissReminder),Look::Command,true));}
            if state.modes {
                let mut choices=row![].spacing(4);
                for mode in hud_core::live_modes::MODES {
                    let block = hud_core::live_modes::switch_block_reason(&w.mode, mode, w.can_stop);
                    let action = block.is_none().then(|| event(Event::Mode(mode)));
                    let button = standard_button(mode, action, Look::Command, true);
                    choices = choices.push(match block {
                        Some(reason) => hint(button, reason),
                        None => button,
                    });
                }
                output=output.push(choices.wrap());
                let reason = hud_core::live_modes::switch_block_reason(&w.mode, "Lecture", w.can_stop)
                    .or_else(|| hud_core::live_modes::switch_block_reason(&w.mode, &w.mode, w.can_stop));
                if let Some(reason) = reason {
                    output = output.push(text(reason).size(11).color(app.theme().palette().text));
                }
            }
            if let Some((earlier,later))=app.overlaps.first(){output=output.push(crate::surfaces::overlap_choice(earlier,later));}
            let output = crate::message_menu::message_area(
                MESSAGE_ID,
                output,
                |id, pointer| Message::OpenMessageMenu(id, pointer),
            );
            let measured=sensor(column![output, space().height(6)]).on_show(move |s|event(Event::Output(s.height)))
                .on_resize(move |s|event(Event::Output(s.height)));
            // Fill would pass the current window's remaining height to the sensor as a minimum and prevent shrinking after a caption becomes shorter.
            body=body.push(scrollable(measured).height(Length::Shrink));
            if let Some(menu) = app.hud_message_menu() {
                let panel = crate::workspace::message_menu_panel(
                    (!menu.copied && !menu.busy).then(|| Message::CopyMessage(menu.id.clone())),
                    menu.error.as_deref(),
                    menu.copied,
                    true,
                    app.dark(),
                );
                body = body.push(
                    container(panel)
                        .width(Fill)
                        .height(app.hud_message_menu_height())
                        .padding([0, 8]),
                );
            }
        }
        let radius = motion::mix(DOT_RADIUS, 18., reveal);
        let inset = (DOT_SIDE / 2. - DOT_RADIUS) * (1. - reveal);
        let paper = container(body).width(Fill).height(Fill).clip(true).style(move |t: &Theme| {
            let palette = t.extended_palette();
            let fill = mixed_color(dot_color(t, w.active), palette.secondary.base.color, reveal);
            let outline = mixed_color(palette.secondary.base.color, palette.background.strong.color, reveal);
            shape(fill, radius).border(
                Border::default().width(motion::mix(2., 1., reveal)).rounded(radius).color(outline)
            )
        });
        if reveal < 1. {
            return container(paper).width(Fill).height(Fill).padding(inset).clip(true).into();
        }
        let mut paper = mouse_area(paper);
        if state.scale_menu || state.modes || app.hud_message_menu().is_some() {
            paper = paper.on_press(event(Event::DismissMenus));
        }
        let mut layers=stack![paper];
        for (dir,rect,cursor) in edges(size) {
            let handle=mouse_area(space().width(rect.width).height(rect.height)).on_press(event(Event::StartResize(dir))).interaction(cursor);
            layers=layers.push(pin(handle).position(rect.position()));
        }
        layers.into()
    });
    container(stack![panel, input]).id(FOCUS_SCOPE).into()
}

pub(super) fn tool_width(hud_width: f32) -> f32 {
    // Eight top-row controls (including the active Cancel recording tool) and
    // the two shell insets must leave at least 100 units for both status
    // labels. Tighten the pointer slots before the waveform or a status label
    // loses readable width.
    if hud_width < 8. * 20. + 16. + 100. {
        18.
    } else if hud_width < 8. * 24. + 16. + 100. {
        20.
    } else if hud_width < 8. * 28. + 16. + 100. {
        24.
    } else {
        28.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn widening_the_hud_does_not_make_the_progress_slot_too_narrow() {
        // Eight slots while recording: the grip, the keyboard control, Record, the cancel tool and the four trailing icons.
        for width in 260..=340 {
            let bar_width = width as f32 - 8. * tool_width(width as f32) - 16.;
            assert!(bar_width >= 100., "HUD width {width} leaves only {bar_width} for progress");
        }
    }
    #[test]
    fn resize_hit_regions_cover_all_eight_directions_without_covering_record() {
        let handles = edges(Size::new(260., 40.));
        for point in [
            (1., 1.),
            (259., 1.),
            (1., 39.),
            (259., 39.),
            (120., 2.),
            (120., 38.),
            (2., 20.),
            (258., 20.),
        ] {
            assert_eq!(
                handles
                    .iter()
                    .filter(|(_, r, _)| r.contains(Point::from(point)))
                    .count(),
                1
            );
        }
        assert!(
            !handles
                .iter()
                .any(|(_, r, _)| r.contains(Point::new(45., 20.)))
        );
    }
}
