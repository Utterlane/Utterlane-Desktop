use crate::app::Message;
use iced::{
    Element, Event, Length, Rectangle, Renderer, Size, Theme, Vector, keyboard, window,
    advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer,
        widget::{Operation, Tree, tree}},
};

/// Publish cancellation from the same widget update stream as activation. Iced delivers subscriptions after the widget messages in a native event batch.
pub(crate) fn ordered_dialog(
    body: Element<'_, Message>,
    id: window::Id,
    escape: bool,
    picker: bool,
) -> Element<'_, Message> {
    Element::new(Dialog { body, id, escape, picker })
}

struct Dialog<'a> {
    body: Element<'a, Message>,
    id: window::Id,
    escape: bool,
    picker: bool,
}

#[derive(Default)]
struct Input {
    arrow_selection: bool,
    dismissed: bool,
}

impl Widget<Message, Theme, Renderer> for Dialog<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Input>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Input::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.body.as_widget())]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.children[0].diff(self.body.as_widget());
        // A retained Settings window can cancel one nested prompt and keep receiving input.
        tree.state.downcast_mut::<Input>().dismissed = false;
    }

    fn size(&self) -> Size<Length> {
        self.body.as_widget().size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.body.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, op: &mut dyn Operation) {
        self.body.as_widget_mut().operate(&mut tree.children[0], layout, renderer, op);
    }

    fn update(
        &mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>,
        cursor: mouse::Cursor, renderer: &Renderer, clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>, viewport: &Rectangle,
    ) {
        use keyboard::{Key, key::Named};
        let input = tree.state.downcast_mut::<Input>();
        if input.dismissed {
            shell.capture_event();
            return;
        }
        let now = iced::time::Instant::now;
        let action = match event {
            Event::Window(window::Event::CloseRequested) => Some(Message::Close(self.id)),
            Event::Window(window::Event::Unfocused) if self.picker => Some(Message::Close(self.id)),
            Event::Window(window::Event::Focused) if self.picker => {
                Some(Message::HudEvent(self.id, crate::app::hud::Event::Keyboard(true)))
            }
            Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, repeat: false, .. })
                if modifiers.is_empty() => match key {
                    Key::Named(Named::Escape) if self.escape => Some(Message::Escape(self.id, now())),
                    Key::Named(Named::ArrowUp | Named::ArrowDown) if self.picker => {
                        input.arrow_selection = true;
                        Some(Message::Key(self.id, key.clone(), *modifiers, now()))
                    }
                    Key::Named(Named::Enter) if self.picker && input.arrow_selection => {
                        Some(Message::Key(self.id, key.clone(), *modifiers, now()))
                    }
                    Key::Named(Named::Tab) => {
                        input.arrow_selection = false;
                        None
                    }
                    _ => None,
                },
            Event::Keyboard(keyboard::Event::KeyPressed { key: Key::Named(Named::Tab), .. }) => {
                input.arrow_selection = false;
                None
            }
            _ => None,
        };
        if let Some(action) = action {
            input.dismissed = matches!(action, Message::Escape(..) | Message::Close(_));
            shell.publish(action);
            shell.capture_event();
        } else {
            self.body.as_widget_mut().update(
                &mut tree.children[0], event, layout, cursor, renderer, clipboard, shell, viewport,
            );
        }
    }

    fn draw(
        &self, tree: &Tree, renderer: &mut Renderer, theme: &Theme, style: &renderer::Style,
        layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle,
    ) {
        self.body.as_widget().draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
    }

    fn mouse_interaction(
        &self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.body.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn overlay<'a>(
        &'a mut self, tree: &'a mut Tree, layout: Layout<'a>, renderer: &Renderer,
        viewport: &Rectangle, translation: Vector,
    ) -> Option<overlay::Element<'a, Message, Theme, Renderer>> {
        self.body.as_widget_mut().overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}
