//! Home transcript chrome: follow the live text and resize its viewport.
use super::{Action, multiline};
use super::style::{Colors, surface};
use iced::advanced::{
    Clipboard, Layout, Renderer as _, Shell, Widget, layout, mouse, renderer,
    widget::{Tree, tree},
};
use iced::widget::{column, container, row, space};
use iced::{Color, Element, Event, Fill, Length, Rectangle, Renderer, Size, Theme};

pub(super) const LIVE_DEFAULT: f32 = 82.;
pub(crate) const LIVE_SCROLL: &str = "home-live-transcript";

pub(super) fn field(value: &str, colors: Colors, height: f32) -> Element<'_, Action> {
    let viewport = multiline::viewport(
        value,
        "Start Dictation here to see your words appear.",
        LIVE_SCROLL,
        height,
    )
    .on_scroll(|viewport| Action::HomeScroll(viewport.absolute_offset_reversed().y <= 1.));
    container(column![
        viewport,
        row![space().width(Fill), Element::new(ResizeGrip { height, color: colors.muted })],
    ])
    .width(Fill)
    .style(surface(colors.tint, colors.on_tint, colors.outline, 7., 1.))
    .into()
}

struct ResizeGrip {
    height: f32,
    color: Color,
}

#[derive(Default)]
struct ResizeDrag {
    pointer_y: Option<f32>,
    start: Option<(f32, f32)>,
}

impl Widget<Action, Theme, Renderer> for ResizeGrip {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ResizeDrag>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ResizeDrag::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(24.), Length::Fixed(17.))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, _: &layout::Limits) -> layout::Node {
        layout::Node::new(Size::new(24., 17.))
    }

    fn draw(&self, _: &Tree, renderer: &mut Renderer, _: &Theme, _: &renderer::Style, layout: Layout<'_>, _: mouse::Cursor, _: &Rectangle) {
        let bounds = layout.bounds();
        for row in 0..3 {
            for col in 0..=row {
                renderer.fill_quad(renderer::Quad {
                    bounds: Rectangle { x: bounds.x + 17. - col as f32 * 4., y: bounds.y + 3. + row as f32 * 4., width: 2., height: 2. },
                    ..Default::default()
                }, self.color);
            }
        }
    }

    fn mouse_interaction(&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle, _: &Renderer) -> mouse::Interaction {
        if tree.state.downcast_ref::<ResizeDrag>().start.is_some()
            || (cursor.is_over(layout.bounds()) && cursor.is_over(*viewport))
        {
            mouse::Interaction::ResizingVertically
        } else {
            mouse::Interaction::None
        }
    }

    fn update(&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor, _: &Renderer, _: &mut dyn Clipboard, shell: &mut Shell<'_, Action>, viewport: &Rectangle) {
        let drag = tree.state.downcast_mut::<ResizeDrag>();
        match event {
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                drag.pointer_y = Some(position.y);
                let Some((start, height)) = drag.start else { return };
                // CursorMoved stays in window coordinates even after the pointer leaves the outer workspace viewport.
                shell.publish(Action::ResizeHome(height + position.y - start));
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                if cursor.is_over(*viewport) && cursor.is_over(layout.bounds()) =>
            {
                drag.start = drag.pointer_y.map(|y| (y, self.height));
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                | Event::Mouse(mouse::Event::CursorLeft)
                | Event::Window(iced::window::Event::Unfocused) if drag.start.is_some() =>
            {
                drag.start = None;
            }
            _ => return,
        }
        shell.capture_event();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::widget::{Id, Operation, operation::Scrollable};
    use iced::{Font, Pixels, Point, Vector, widget::scrollable};

    #[test]
    fn history_text_routes_wheel_to_one_viewport_without_relayout() {
        let value = "A transcript long enough to wrap many times.\n".repeat(90);
        assert_viewport_scrolls(crate::workspace::result_transcript(&value), 200.);
        assert_viewport_scrolls(crate::workspace::original_path(&value), 56.);
    }

    #[test]
    fn diagnostics_text_routes_wheel_to_its_viewport_without_emitting_editor_actions() {
        let value = "2026-12-01T10:00:00Z INFO · An event long enough to wrap.\n".repeat(80);
        let content = iced::widget::text_editor::Content::with_text(&value);
        assert_viewport_scrolls(crate::workspace::diagnostic_log(&content, |_| (), || ()), 280.);
    }

    fn assert_viewport_scrolls<M>(mut widget: Element<'_, M>, height: f32) {
        struct Scroll(Option<(f32, f32, f32)>);
        impl Operation for Scroll {
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
                visit(self);
            }
            fn scrollable(&mut self, _: Option<&Id>, bounds: Rectangle, content: Rectangle, offset: Vector, _: &mut dyn Scrollable) {
                assert!(self.0.replace((bounds.height, content.height, offset.y)).is_none());
            }
        }

        let mut tree = Tree::new(widget.as_widget());
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let bounds = Rectangle::new(Point::ORIGIN, Size::new(280., 450.));
        let limits = layout::Limits::new(Size::ZERO, bounds.size());
        let node = widget.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let mut before = Scroll(None);
        widget.as_widget_mut().operate(&mut tree, Layout::new(&node), &renderer, &mut before);
        assert!(matches!(before.0, Some((actual, content, 0.)) if actual == height && content > height));

        let mut actions = Vec::new();
        let mut shell = Shell::new(&mut actions);
        widget.as_widget_mut().update(
            &mut tree,
            &Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x: 0., y: -43. },
            }),
            Layout::new(&node),
            mouse::Cursor::Available(Point::new(40., 40.)),
            &renderer,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
            &bounds,
        );
        assert!(shell.is_event_captured());
        assert!(!shell.is_layout_invalid(), "wheel should not drive the text editor's internal scroll");
        assert!(actions.is_empty(), "a static field should scroll without publishing an action");
        let mut after = Scroll(None);
        widget.as_widget_mut().operate(&mut tree, Layout::new(&node), &renderer, &mut after);
        assert!(matches!(after.0, Some((actual, _, 43.)) if actual == height));
    }

    #[test]
    fn long_live_text_has_one_scroll_viewport_with_overflow() {
        struct Viewport {
            state: Vec<(f32, f32, f32)>,
            set_offset: bool,
        }
        impl Operation for Viewport {
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
                visit(self);
            }
            fn scrollable(&mut self, _: Option<&Id>, bounds: Rectangle, content: Rectangle, offset: Vector, state: &mut dyn Scrollable) {
                self.state.push((bounds.height, content.height, offset.y));
                if self.set_offset {
                    state.scroll_to(scrollable::AbsoluteOffset { x: None, y: Some(60.) });
                }
            }
        }
        let words = "A line of spoken text that wraps as the transcript grows. ".repeat(32);
        let longer = words.clone() + &words;
        let mut widget = field(&words, Colors::new(false), LIVE_DEFAULT);
        let mut tree = Tree::new(widget.as_widget());
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let limits = layout::Limits::new(Size::ZERO, Size::new(320., 720.));
        let inspect = |widget: &mut Element<'_, Action>, tree: &mut Tree, set_offset| {
            let node = widget.as_widget_mut().layout(tree, &renderer, &limits);
            let mut viewports = Viewport { state: Vec::new(), set_offset };
            widget.as_widget_mut().operate(tree, Layout::new(&node), &renderer, &mut viewports);
            viewports.state
        };
        assert!(matches!(inspect(&mut widget, &mut tree, true).as_slice(), [(height, content, 0.)] if *height == 82. && content > height));
        widget = field(&longer, Colors::new(true), 160.);
        tree.diff(widget.as_widget());
        assert!(matches!(inspect(&mut widget, &mut tree, false).as_slice(), [(160., content, 60.)] if *content > 160.));
    }

    #[test]
    fn wheel_and_corner_drag_are_handled_by_the_live_field() {
        let words = "One two three four five six seven eight nine ten. ".repeat(32);
        let mut widget = field(&words, Colors::new(false), 82.);
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut tree = Tree::new(widget.as_widget());
        let node = widget.as_widget_mut().layout(
            &mut tree, &renderer, &layout::Limits::new(Size::ZERO, Size::new(320., 720.)),
        );
        let bounds = Rectangle::new(Point::ORIGIN, Size::new(320., 720.));
        let mut send = |event, x, y: f32| {
            let mut actions = Vec::new();
            let mut shell = Shell::new(&mut actions);
            let cursor = if y.is_finite() {
                mouse::Cursor::Available(Point::new(x, y))
            } else {
                mouse::Cursor::Unavailable
            };
            widget.as_widget_mut().update(
                &mut tree, &Event::Mouse(event), Layout::new(&node),
                cursor, &renderer,
                &mut iced::advanced::clipboard::Null, &mut shell, &bounds,
            );
            let captured = shell.is_event_captured();
            (captured, actions)
        };
        assert!(matches!(send(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0., y: -1. },
        }, 100., 30.), (true, actions) if matches!(actions.as_slice(), [Action::HomeScroll(false)])));
        let _ = send(mouse::Event::CursorMoved { position: Point::new(307., 90.) }, 307., 90.);
        assert!(send(mouse::Event::ButtonPressed(mouse::Button::Left), 307., 90.).0);
        assert!(matches!(send(mouse::Event::CursorMoved {
            position: Point::new(307., 140.),
        }, 307., f32::NAN), (true, actions) if matches!(actions.as_slice(), [Action::ResizeHome(132.)])));
        let _ = send(mouse::Event::ButtonReleased(mouse::Button::Left), 307., 140.);
        assert!(send(mouse::Event::CursorMoved {
            position: Point::new(307., 150.),
        }, 307., 150.).1.is_empty());
    }
}
