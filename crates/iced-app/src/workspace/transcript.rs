//! Read-only multiline selection, including ordinary platform Copy. Keep editor state inside the widget so the host supplies just the authoritative Home text.
use super::Action;
use super::style::{Colors, border, surface};
use iced::advanced::{
    Clipboard, Layout, Renderer as _, Shell, Widget, layout, mouse, renderer,
    widget::{Operation, Tree, tree},
};
use iced::widget::{
    column, container, row, scrollable, space, text_editor,
    text_editor::{Binding, Content},
};
use iced::{Color, Element, Event, Fill, Length, Rectangle, Renderer, Size, Theme};

pub(super) const LIVE_DEFAULT: f32 = 82.;
pub(crate) const LIVE_SCROLL: &str = "home-live-transcript";

struct Field<'a> {
    value: &'a str,
    colors: Colors,
    height: Length,
    placeholder: &'static str,
}

struct EditorState {
    source: String,
    content: Content,
    child: Tree,
}

pub(super) fn field(value: &str, colors: Colors, height: f32) -> Element<'_, Action> {
    let editor = Element::new(Field {
        value,
        colors,
        height: Length::Shrink,
        placeholder: "Start Dictation here to see your words appear.",
    });
    let viewport = scrollable(editor)
        .id(LIVE_SCROLL)
        .width(Fill)
        .height(height)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new().width(9).scroller_width(7).margin(2).spacing(1),
        ))
        .style(move |theme, status| {
            let mut style = scrollable::default(theme, status);
            style.vertical_rail.background = Some(colors.tint.into());
            style.vertical_rail.scroller.background = colors.outline.into();
            style
        })
        .on_scroll(|viewport| Action::HomeScroll(viewport.absolute_offset_reversed().y <= 1.));
    container(column![
        viewport,
        row![space().width(Fill), Element::new(ResizeGrip { height, color: colors.muted })],
    ])
    .width(Fill)
    .style(surface(colors.tint, colors.on_tint, colors.outline, 7., 1.))
    .into()
}

pub(super) fn result(value: &str, colors: Colors, height: f32) -> Element<'_, Action> {
    Element::new(Field {
        value,
        colors,
        height: Length::Fixed(height),
        placeholder: "",
    })
}

impl Field<'_> {
    fn editor<'c>(&self, content: &'c Content) -> Element<'c, text_editor::Action> {
        let c = self.colors;
        let live = self.height == Length::Shrink;
        text_editor(content)
            .placeholder(self.placeholder)
            .size(14)
            .padding([8, 10])
            .height(self.height)
            .on_action(std::convert::identity)
            .key_binding(|press| {
                Binding::from_key_press(press).filter(|binding| {
                    matches!(
                        binding,
                        Binding::Copy
                            | Binding::Move(_)
                            | Binding::Select(_)
                            | Binding::SelectAll
                            | Binding::SelectWord
                            | Binding::SelectLine
                            | Binding::Unfocus
                    )
                })
            })
            .style(move |_, _| text_editor::Style {
                background: if live { Color::TRANSPARENT } else { c.tint }.into(),
                border: if live { iced::Border::default() } else { border(c.outline, 7., 1.) },
                placeholder: c.on_tint,
                value: c.on_tint,
                selection: iced::Color { a: 0.35, ..c.blue },
            })
            .into()
    }
}

impl Widget<Action, Theme, Renderer> for Field<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<EditorState>()
    }
    fn state(&self) -> tree::State {
        let content = Content::with_text(self.value);
        let child = Tree::new(self.editor(&content).as_widget());
        tree::State::new(EditorState {
            source: self.value.into(),
            content,
            child,
        })
    }
    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<EditorState>();
        if state.source == self.value {
            return;
        }
        // Ordinary append-only background updates must not steal a selection the user is copying.
        if let Some(suffix) = self.value.strip_prefix(&state.source) {
            let cursor = state.content.cursor();
            state
                .content
                .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
            let follow_end = cursor == state.content.cursor();
            state
                .content
                .perform(text_editor::Action::Edit(text_editor::Edit::Paste(
                    std::sync::Arc::new(suffix.to_owned()),
                )));
            if !follow_end {
                state.content.move_to(cursor);
            }
            state.source.push_str(suffix);
        } else {
            state.content = Content::with_text(self.value);
            self.value.clone_into(&mut state.source);
        }
    }
    fn size(&self) -> Size<Length> {
        Size::new(Fill, self.height)
    }
    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<EditorState>();
        self.editor(&state.content)
            .as_widget_mut()
            .layout(&mut state.child, renderer, limits)
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        op: &mut dyn Operation,
    ) {
        let state = tree.state.downcast_mut::<EditorState>();
        self.editor(&state.content)
            .as_widget_mut()
            .operate(&mut state.child, layout, renderer, op);
    }
    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<EditorState>();
        self.editor(&state.content).as_widget().draw(
            &state.child,
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }
    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::None
        }
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Action>,
        viewport: &Rectangle,
    ) {
        // The Live field lays out the full wrapped text. Let the enclosing viewport own wheel input so the editor does not scroll itself as well.
        if self.height == Length::Shrink && matches!(event, Event::Mouse(mouse::Event::WheelScrolled { .. })) {
            return;
        }
        let state = tree.state.downcast_mut::<EditorState>();
        let mut actions = Vec::new();
        let mut local = Shell::new(&mut actions);
        self.editor(&state.content).as_widget_mut().update(
            &mut state.child,
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            &mut local,
            viewport,
        );
        if local.is_event_captured() {
            shell.capture_event();
        }
        shell.request_redraw_at(local.redraw_request());
        // No IME request, paste, cut, or edit is forwarded from a read-only field.
        for action in actions.into_iter().filter(|action| !action.is_edit()) {
            state.content.perform(action);
            shell.invalidate_layout();
            shell.request_redraw();
        }
    }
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
    use iced::advanced::widget::{Id, operation::Scrollable};
    use iced::{Font, Pixels, Point, Vector};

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
