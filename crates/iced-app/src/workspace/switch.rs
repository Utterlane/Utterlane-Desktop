//! Animated gradient switch for a single two-state preference. The caller keeps the label and information tooltip; this widget paints only the 52 × 26 control.
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, renderer, text,
    widget::tree::{self, Tree},
};
use iced::animation::{Animation, Easing};
use iced::time::{Duration, Instant};
use iced::{
    Border, Color, Degrees, Element, Font, Length, Pixels, Point, Rectangle, Renderer, Size, Theme,
    color, font, gradient, mouse, touch, window,
};

const WIDTH: f32 = 52.;
const HEIGHT: f32 = 26.;
const INSET: f32 = 3.;
const KNOB: f32 = 20.;
const TRAVEL: f32 = WIDTH - KNOB - (2. * INSET);
const DURATION: Duration = Duration::from_millis(180);
const FRAME_TIME: Duration = Duration::from_millis(16);
const LABEL_SIZE: f32 = 9.;

pub(crate) fn animated_switch<'a, M: Clone + 'a>(
    is_on: bool,
    enabled: bool,
    animate: bool,
    on_toggle: M,
) -> Element<'a, M> {
    Element::new(Switch {
        is_on,
        enabled,
        animate,
        on_toggle,
    })
}

struct Switch<M> {
    is_on: bool,
    enabled: bool,
    animate: bool,
    on_toggle: M,
}

struct State {
    animation: Animation<f32>,
    target: bool,
    pressed: bool,
    progress: f32,
}

impl State {
    fn new(is_on: bool) -> Self {
        Self {
            animation: animation(is_on),
            target: is_on,
            pressed: false,
            progress: if is_on { 1. } else { 0. },
        }
    }
}

fn animation(is_on: bool) -> Animation<f32> {
    Animation::new(if is_on { 1. } else { 0. })
        .duration(DURATION)
        .easing(Easing::EaseOutCubic)
}

fn mix(from: Color, to: Color, amount: f32) -> Color {
    let amount = amount.clamp(0., 1.);
    Color {
        r: from.r + (to.r - from.r) * amount,
        g: from.g + (to.g - from.g) * amount,
        b: from.b + (to.b - from.b) * amount,
        a: from.a + (to.a - from.a) * amount,
    }
}

impl<M: Clone> Widget<M, Theme, Renderer> for Switch<M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::new(self.is_on))
    }

    fn children(&self) -> Vec<Tree> {
        Vec::new()
    }

    fn diff(&self, _: &mut Tree) {}

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(WIDTH), Length::Fixed(HEIGHT))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, Length::Fixed(WIDTH), Length::Fixed(HEIGHT))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        _: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let now = match event {
            iced::Event::Window(window::Event::RedrawRequested(now)) => *now,
            _ => Instant::now(),
        };
        if self.is_on != state.target {
            state.target = self.is_on;
            if self.animate {
                state
                    .animation
                    .go_mut(if self.is_on { 1. } else { 0. }, now);
            } else {
                state.animation = animation(self.is_on);
            }
            state.progress = state.animation.interpolate_with(|value| value, now);
        } else {
            state.progress = state.animation.interpolate_with(|value| value, now);
        }
        let bounds = layout.bounds();
        if self.enabled {
            match event {
                iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                    if cursor.is_over(bounds) =>
                {
                    state.pressed = true;
                }
                iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                    let activate = state.pressed && cursor.is_over(bounds);
                    state.pressed = false;
                    if activate {
                        shell.publish(self.on_toggle.clone());
                    }
                }
                iced::Event::Mouse(mouse::Event::CursorLeft) => state.pressed = false,
                iced::Event::Touch(touch::Event::FingerPressed { position, .. })
                    if bounds.contains(*position) =>
                {
                    state.pressed = true;
                }
                iced::Event::Touch(touch::Event::FingerLifted { position, .. }) => {
                    let activate = state.pressed && bounds.contains(*position);
                    state.pressed = false;
                    if activate {
                        shell.publish(self.on_toggle.clone());
                    }
                }
                iced::Event::Touch(touch::Event::FingerLost { .. }) => state.pressed = false,
                _ => {}
            }
        } else {
            state.pressed = false;
        }
        if state.animation.is_animating(now) {
            shell.request_redraw_at(now + FRAME_TIME);
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::renderer::Renderer as _;
        use iced::advanced::text::Renderer as _;
        let state = tree.state.downcast_ref::<State>();
        let progress = state.progress.clamp(0., 1.);
        let opacity = if self.enabled { 1. } else { 0.55 };
        let fade = |value: Color| Color {
            a: value.a * opacity,
            ..value
        };
        let dark = theme.extended_palette().is_dark;
        let (line, outline, blue, on_primary, paper, violet, muted) = if dark {
            (
                color!(0x29374D),
                color!(0x8393AA),
                color!(0xA4C7FF),
                color!(0x082957),
                color!(0x182438),
                color!(0xD0B7FF),
                color!(0xADBAD0),
            )
        } else {
            (
                color!(0xE5EAF3),
                color!(0x748198),
                color!(0x155ECC),
                Color::WHITE,
                Color::WHITE,
                color!(0x7750BC),
                color!(0x617088),
            )
        };
        let bounds = layout.bounds();
        let radius = HEIGHT / 2.;
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border::default().rounded(radius),
                ..Default::default()
            },
            fade(line),
        );
        if progress > 0. {
            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    border: Border::default().rounded(radius),
                    ..Default::default()
                },
                gradient::Linear::new(Degrees(90.))
                    .add_stop(
                        0.,
                        fade(Color {
                            a: progress,
                            ..violet
                        }),
                    )
                    .add_stop(
                        1.,
                        fade(Color {
                            a: progress,
                            ..blue
                        }),
                    ),
            );
        }
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border::default()
                    .rounded(radius)
                    .color(fade(mix(outline, blue, progress)))
                    .width(1.),
                ..Default::default()
            },
            Color::TRANSPARENT,
        );

        let font = Font {
            weight: font::Weight::Semibold,
            ..Font::DEFAULT
        };
        let text_bounds = Size::new(18., 10.);
        let label = |renderer: &mut Renderer, content: &str, center: Point, value: Color| {
            renderer.fill_text(
                text::Text {
                    content: content.to_owned(),
                    font,
                    size: Pixels(LABEL_SIZE),
                    line_height: text::LineHeight::default(),
                    bounds: text_bounds,
                    align_x: text::Alignment::Center,
                    align_y: iced::alignment::Vertical::Center,
                    shaping: text::Shaping::Auto,
                    wrapping: text::Wrapping::None,
                },
                center,
                fade(value),
                *viewport,
            );
        };
        label(
            renderer,
            "Off",
            Point::new(bounds.x + bounds.width - 12., bounds.y + bounds.height / 2.),
            Color {
                a: 1. - progress,
                ..muted
            },
        );
        label(
            renderer,
            "On",
            Point::new(bounds.x + 12., bounds.y + bounds.height / 2.),
            Color {
                a: progress,
                ..on_primary
            },
        );

        let x = bounds.x + INSET + (TRAVEL * progress);
        let knob = Rectangle::new(Point::new(x, bounds.y + INSET), Size::new(KNOB, KNOB));
        renderer.fill_quad(
            renderer::Quad {
                bounds: knob,
                border: Border::default()
                    .rounded(KNOB / 2.)
                    .color(Color {
                        a: (1. - progress) * opacity,
                        ..line
                    })
                    .width(1.),
                ..Default::default()
            },
            fade(mix(paper, on_primary, progress)),
        );
    }

    fn mouse_interaction(
        &self,
        _: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        if self.enabled && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::clipboard;
    use iced::advanced::renderer::Headless;
    use iced::advanced::renderer::Renderer as _;
    use iced::window::RedrawRequest;

    fn switch(is_on: bool, enabled: bool, animate: bool) -> Switch<&'static str> {
        Switch {
            is_on,
            enabled,
            animate,
            on_toggle: "toggle",
        }
    }

    fn tree<'a>(widget: &'a Switch<&'static str>) -> Tree {
        Tree::new(widget as &dyn Widget<&'static str, Theme, Renderer>)
    }

    fn node(
        widget: &mut Switch<&'static str>,
        tree: &mut Tree,
        renderer: &Renderer,
    ) -> layout::Node {
        widget.layout(
            tree,
            renderer,
            &layout::Limits::new(Size::ZERO, Size::new(WIDTH, HEIGHT)),
        )
    }

    fn progress(tree: &Tree) -> f32 {
        tree.state.downcast_ref::<State>().progress
    }

    fn redraw(
        widget: &mut Switch<&'static str>,
        tree: &mut Tree,
        node: &layout::Node,
        at: Instant,
        renderer: &Renderer,
        bounds: Rectangle,
    ) -> (RedrawRequest, Vec<&'static str>) {
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        widget.update(
            tree,
            &iced::Event::Window(window::Event::RedrawRequested(at)),
            Layout::new(node),
            mouse::Cursor::Unavailable,
            renderer,
            &mut clipboard::Null,
            &mut shell,
            &bounds,
        );
        (shell.redraw_request(), messages)
    }

    #[test]
    fn target_change_animates_and_requests_frames_only_while_moving() {
        let now = Instant::now();
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut off = switch(false, true, true);
        let mut tree = tree(&off);
        let node = self::node(&mut switch(false, true, true), &mut tree, &renderer);
        let bounds = Rectangle::with_size(Size::new(WIDTH, HEIGHT));
        let (request, messages) = redraw(&mut off, &mut tree, &node, now, &renderer, bounds);
        assert_eq!(request, RedrawRequest::Wait);
        assert_eq!(progress(&tree), 0.);
        assert!(messages.is_empty());

        let start = now + Duration::from_millis(1);
        let mut on = switch(true, true, true);
        let (request, messages) = redraw(&mut on, &mut tree, &node, start, &renderer, bounds);
        assert_eq!(request, (start + FRAME_TIME).into());
        assert_eq!(progress(&tree), 0.);
        assert!(messages.is_empty());

        let middle = start + Duration::from_millis(90);
        let (request, messages) = redraw(&mut on, &mut tree, &node, middle, &renderer, bounds);
        assert!((progress(&tree) - 0.875).abs() < 0.001);
        assert_eq!(request, (middle + FRAME_TIME).into());
        assert!(messages.is_empty());

        let settled = start + Duration::from_millis(181);
        let (request, messages) = redraw(&mut on, &mut tree, &node, settled, &renderer, bounds);
        assert_eq!(progress(&tree), 1.);
        assert_eq!(request, RedrawRequest::Wait);
        assert!(messages.is_empty());
    }

    #[test]
    fn reduced_motion_jumps_to_the_target_without_frames() {
        let now = Instant::now();
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let off = switch(false, true, false);
        let mut tree = tree(&off);
        let node = node(&mut switch(false, true, false), &mut tree, &renderer);
        let bounds = Rectangle::with_size(Size::new(WIDTH, HEIGHT));
        let mut messages: Vec<&'static str> = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let mut on = switch(true, true, false);
        on.update(
            &mut tree,
            &iced::Event::Window(window::Event::RedrawRequested(now)),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &renderer,
            &mut clipboard::Null,
            &mut shell,
            &bounds,
        );
        assert_eq!(progress(&tree), 1.);
        assert_eq!(shell.redraw_request(), RedrawRequest::Wait);
    }

    fn activate(enabled: bool, release_inside: bool) -> Vec<&'static str> {
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut widget = switch(false, enabled, true);
        let mut tree = tree(&widget);
        let node = node(&mut switch(false, enabled, true), &mut tree, &renderer);
        let bounds = Rectangle::with_size(Size::new(WIDTH, HEIGHT));
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let inside = mouse::Cursor::Available(Point::new(10., 10.));
        let release = if release_inside {
            inside
        } else {
            mouse::Cursor::Available(Point::new(100., 100.))
        };
        widget.update(
            &mut tree,
            &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Layout::new(&node),
            inside,
            &renderer,
            &mut clipboard::Null,
            &mut shell,
            &bounds,
        );
        widget.update(
            &mut tree,
            &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            Layout::new(&node),
            release,
            &renderer,
            &mut clipboard::Null,
            &mut shell,
            &bounds,
        );
        messages
    }

    #[test]
    fn a_pointer_release_inside_publishes_once_and_release_outside_or_disabled_does_not() {
        assert_eq!(activate(true, true), ["toggle"]);
        assert!(activate(true, false).is_empty());
        assert!(activate(false, true).is_empty());
    }

    fn render(progress: f32, dark: bool) -> Vec<u8> {
        let widget = switch(progress >= 0.5, true, false);
        let mut tree = tree(&widget);
        let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let bounds = Rectangle::with_size(Size::new(WIDTH, HEIGHT));
        let node = node(
            &mut switch(progress >= 0.5, true, false),
            &mut tree,
            &renderer,
        );
        tree.state.downcast_mut::<State>().progress = progress;
        renderer.reset(bounds);
        widget.draw(
            &tree,
            &mut renderer,
            &super::super::theme(dark),
            &renderer::Style::default(),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &bounds,
        );
        renderer.screenshot(Size::new(WIDTH as u32, HEIGHT as u32), 1., Color::WHITE)
    }

    fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
        let index = ((y * WIDTH as u32 + x) * 4) as usize;
        pixels[index..index + 4].try_into().unwrap()
    }

    #[test]
    fn off_mid_and_on_render_distinct_knob_and_track_states_in_both_themes() {
        for dark in [false, true] {
            let off = render(0., dark);
            let mid = render(0.5, dark);
            let on = render(1., dark);
            assert_ne!(pixel(&off, 13, 13), pixel(&on, 13, 13));
            assert_ne!(pixel(&off, 26, 13), pixel(&mid, 26, 13));
            assert_ne!(pixel(&on, 26, 13), pixel(&mid, 26, 13));
            assert_ne!(pixel(&off, 42, 13), pixel(&on, 42, 13));
        }
    }
}
