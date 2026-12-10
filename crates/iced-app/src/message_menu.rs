//! Right-click targets for presented error and notice messages.
//!
//! The workspace and the nonactivating HUD share one rule: a right-click on a
//! message opens the host's compact "Copy message" menu, while a left click
//! keeps its ordinary behavior and never copies. The widget only reports the
//! intent and the pointer's window position; the host owns the menu state,
//! the clipboard write and the transient confirmation.

use iced::advanced::{
    Clipboard, Layout, Renderer as _, Shell, Widget, layout, mouse, renderer,
    widget::{Id, Operation, Tree, operation::Focusable, tree},
};
use iced::keyboard::{Key, key::Named};
use iced::{Border, Color, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme};

/// The named menu item, so a keyboard open can place focus on it.
pub(crate) const COPY_ID: &str = "message-menu-copy";
pub(crate) const COPY_LABEL: &str = "Copy message";
pub(crate) const COPIED_LABEL: &str = "Copied";
pub(crate) const COPY_FAILED_LABEL: &str = "Could not copy the message";

#[derive(Default)]
struct Focus(bool);

impl Focusable for Focus {
    fn is_focused(&self) -> bool {
        self.0
    }
    fn focus(&mut self) {
        self.0 = true;
    }
    fn unfocus(&mut self) {
        self.0 = false;
    }
}

#[derive(Default)]
struct State {
    focus: Focus,
    /// The last untranslated pointer position from the native event stream.
    ///
    /// A scrollable translates the `cursor` argument it passes to its content,
    /// but it forwards the event payload unchanged. Keeping that raw position
    /// lets the host pin its menu in window coordinates even when the message
    /// card is scrolled.
    window_cursor: Option<Point>,
}

struct MessageArea<'a, M> {
    name: &'static str,
    id: Id,
    content: Element<'a, M>,
    /// A pointer-only target keeps an existing surface's tab order unchanged.
    focusable: bool,
    on_open: Box<dyn Fn(&'static str, Option<Point>) -> M + 'a>,
}

/// Wrap one presented message in a right-click and Menu-key target.
///
/// `on_open` receives the stable message name and the pointer's window
/// position, or `None` when the menu was requested from the keyboard.
pub(crate) fn message_area<'a, M: Clone + 'a>(
    name: &'static str,
    content: impl Into<Element<'a, M>>,
    on_open: impl Fn(&'static str, Option<Point>) -> M + 'a,
) -> Element<'a, M> {
    message_area_with_focus(name, content, on_open, true)
}

/// Offer the copy menu without adding a tab stop.
///
/// Use this where the message sits inside a surface that already owns a
/// keyboard action order, such as the saved-take card: inserting a stop before
/// its commands would change what Enter and Space already reach.
pub(crate) fn message_area_pointer_only<'a, M: Clone + 'a>(
    name: &'static str,
    content: impl Into<Element<'a, M>>,
    on_open: impl Fn(&'static str, Option<Point>) -> M + 'a,
) -> Element<'a, M> {
    message_area_with_focus(name, content, on_open, false)
}

fn message_area_with_focus<'a, M: Clone + 'a>(
    name: &'static str,
    content: impl Into<Element<'a, M>>,
    on_open: impl Fn(&'static str, Option<Point>) -> M + 'a,
    focusable: bool,
) -> Element<'a, M> {
    Element::new(MessageArea {
        name,
        id: Id::from(name),
        content: content.into(),
        focusable,
        on_open: Box::new(on_open),
    })
}

/// Report a click without consuming it.
///
/// The host uses this as a layer below an open menu so the first click outside
/// closes the menu and still reaches the control the user aimed at. Publishing
/// the dismissal and leaving the event uncaptured is the whole point; a
/// `mouse_area` would swallow the click instead.
struct DismissOnPress<M> {
    message: Option<M>,
}

pub(crate) fn dismiss_on_press<'a, M: Clone + 'a>(
    message: Option<M>,
) -> Element<'a, M> {
    Element::new(DismissOnPress { message })
}

impl<M: Clone> Widget<M, Theme, Renderer> for DismissOnPress<M> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _: &mut Tree,
        _: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, Length::Fill, Length::Fill)
    }

    fn update(
        &mut self,
        _: &mut Tree,
        event: &Event,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        _: &Rectangle,
    ) {
        if matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(_))
                | Event::Touch(iced::touch::Event::FingerPressed { .. })
        ) && let Some(message) = &self.message
        {
            shell.publish(message.clone());
            // Deliberately no `capture_event`: the click keeps its ordinary meaning.
        }
    }

    fn draw(
        &self,
        _: &Tree,
        _: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
    }

    fn mouse_interaction(
        &self,
        _: &Tree,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        mouse::Interaction::None
    }
}

impl<M: Clone> Widget<M, Theme, Renderer> for MessageArea<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.content.as_widget())]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.children[0].diff(self.content.as_widget());
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        if self.focusable {
            operation.focusable(
                Some(&self.id),
                layout.bounds(),
                &mut tree.state.downcast_mut::<State>().focus,
            );
        }
        self.content.as_widget_mut().operate(
            &mut tree.children[0],
            layout,
            renderer,
            operation,
        );
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        if let Event::Mouse(mouse::Event::CursorMoved { position }) = event {
            state.window_cursor = Some(*position);
        }
        let focused = self.focusable && state.focus.is_focused();
        if focused
            && let Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key,
                modifiers,
                repeat: false,
                ..
            }) = event
        {
            let open = match key {
                Key::Named(Named::ContextMenu) => modifiers.is_empty(),
                Key::Named(Named::F10) => *modifiers == iced::keyboard::Modifiers::SHIFT,
                _ => false,
            };
            if open {
                shell.publish((self.on_open)(self.name, None));
                shell.capture_event();
                return;
            }
        }
        if matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
        ) && cursor.is_over(layout.bounds())
        {
            shell.publish((self.on_open)(self.name, state.window_cursor));
            shell.capture_event();
            return;
        }
        if matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(_))
                | Event::Touch(iced::touch::Event::FingerPressed { .. })
        ) && focused
            && !cursor.is_over(layout.bounds())
        {
            state.focus.unfocus();
            shell.request_redraw();
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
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
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        if self.focusable && tree.state.downcast_ref::<State>().focus.is_focused() {
            let primary = theme.extended_palette().primary.base;
            renderer.fill_quad(
                renderer::Quad {
                    bounds: layout.bounds(),
                    border: Border {
                        color: primary.color,
                        width: 3.,
                        radius: 8.0.into(),
                    },
                    ..Default::default()
                },
                Color::TRANSPARENT,
            );
            renderer.fill_quad(
                renderer::Quad {
                    bounds: layout.bounds().shrink(2.),
                    border: Border {
                        color: primary.text,
                        width: 1.,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                },
                Color::TRANSPARENT,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }
}

impl<'a, M: Clone + 'a> From<MessageArea<'a, M>> for Element<'a, M> {
    fn from(area: MessageArea<'a, M>) -> Self {
        Element::new(area)
    }
}

impl<'a, M: Clone + 'a> From<DismissOnPress<M>> for Element<'a, M> {
    fn from(layer: DismissOnPress<M>) -> Self {
        Element::new(layer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::{
        clipboard, layout,
        widget::{Operation, Tree, operation},
    };
    use iced::keyboard::{self, Key, key::{Code, Named, Physical}};
    use iced::{Font, Pixels};

    #[derive(Clone, Debug, PartialEq)]
    enum Test {
        Open(&'static str, Option<Point>),
        Dismiss,
    }

    struct Surface {
        view: Element<'static, Test>,
        tree: Tree,
        node: layout::Node,
        renderer: Renderer,
        bounds: Rectangle,
    }

    impl Surface {
        fn new() -> Self {
            Self::from_view(message_area(
                "card",
                iced::widget::text("Presented message"),
                |name, at| Test::Open(name, at),
            ))
        }

        fn pointer_only() -> Self {
            Self::from_view(message_area_pointer_only(
                "card",
                iced::widget::text("Presented message"),
                |name, at| Test::Open(name, at),
            ))
        }

        fn from_view(mut view: Element<'static, Test>) -> Self {
            let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let mut tree = Tree::new(view.as_widget());
            let size = Size::new(320., 80.);
            let node = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, size),
            );
            Self {
                view,
                tree,
                node,
                renderer,
                bounds: Rectangle::with_size(size),
            }
        }

        fn event(&mut self, event: Event, cursor: mouse::Cursor) -> Vec<Test> {
            let mut messages = Vec::new();
            self.view.as_widget_mut().update(
                &mut self.tree,
                &event,
                Layout::new(&self.node),
                cursor,
                &self.renderer,
                &mut clipboard::Null,
                &mut Shell::new(&mut messages),
                &self.bounds,
            );
            messages
        }

        fn press(&mut self, button: mouse::Button, at: Point) -> Vec<Test> {
            self.cursor_moved(at);
            self.event(
                Event::Mouse(mouse::Event::ButtonPressed(button)),
                mouse::Cursor::Available(at),
            )
        }

        fn cursor_moved(&mut self, at: Point) {
            let _ = self.event(
                Event::Mouse(mouse::Event::CursorMoved { position: at }),
                mouse::Cursor::Available(at),
            );
        }

        fn focus(&mut self) {
            let mut op: Box<dyn Operation> = Box::new(operation::focusable::focus(Id::from("card")));
            loop {
                self.view.as_widget_mut().operate(
                    &mut self.tree,
                    Layout::new(&self.node),
                    &self.renderer,
                    &mut *op,
                );
                match op.finish() {
                    operation::Outcome::Chain(next) => op = next,
                    _ => break,
                }
            }
        }

        fn key(&mut self, key: Named, modifiers: keyboard::Modifiers) -> Vec<Test> {
            self.event(
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key: Key::Named(key),
                    modified_key: Key::Named(key),
                    physical_key: Physical::Code(if key == Named::F10 {
                        Code::F10
                    } else {
                        Code::ContextMenu
                    }),
                    location: keyboard::Location::Standard,
                    modifiers,
                    text: None,
                    repeat: false,
                }),
                mouse::Cursor::Unavailable,
            )
        }
    }

    /// A right-click on the presented message is the only pointer input that opens the menu.
    #[test]
    fn opening_uses_the_right_button_and_the_window_pointer_position() {
        let mut surface = Surface::new();
        assert_eq!(
            surface.press(mouse::Button::Right, Point::new(10., 10.)),
            [Test::Open("card", Some(Point::new(10., 10.)))]
        );
    }

    /// The regression this protects: a left click on a message must keep its
    /// previous meaning and must never start a copy.
    #[test]
    fn a_left_click_never_opens_the_menu() {
        let mut surface = Surface::new();
        assert!(surface.press(mouse::Button::Left, Point::new(10., 10.)).is_empty());
    }

    /// A right-click outside the message belongs to whatever the user actually hit.
    #[test]
    fn a_right_click_outside_the_message_does_not_open_it() {
        let mut surface = Surface::new();
        assert!(
            surface
                .press(mouse::Button::Right, Point::new(500., 500.))
                .is_empty()
        );
    }

    /// The standard keyboard route works only after the message itself has focus.
    #[test]
    fn the_context_menu_key_and_shift_f10_open_a_focused_message() {
        let mut surface = Surface::new();
        assert!(surface.key(Named::ContextMenu, keyboard::Modifiers::empty()).is_empty());
        surface.focus();
        assert_eq!(
            surface.key(Named::ContextMenu, keyboard::Modifiers::empty()),
            [Test::Open("card", None)]
        );
        assert_eq!(
            surface.key(Named::F10, keyboard::Modifiers::SHIFT),
            [Test::Open("card", None)]
        );
        assert!(surface.key(Named::F10, keyboard::Modifiers::empty()).is_empty());
    }

    /// Click-away must both dismiss the menu and let the clicked control work.
    /// Capturing the event here would make every outside click a dead click.
    #[test]
    fn a_click_away_reports_dismissal_without_swallowing_the_click() {
        let mut view = dismiss_on_press(Some(Test::Dismiss));
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut tree = Tree::new(view.as_widget());
        let bounds = Rectangle::with_size(Size::new(320., 80.));
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, bounds.size()),
        );
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        view.as_widget_mut().update(
            &mut tree,
            &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Layout::new(&node),
            mouse::Cursor::Available(Point::new(10., 10.)),
            &renderer,
            &mut clipboard::Null,
            &mut shell,
            &bounds,
        );
        assert!(!shell.is_event_captured());
        assert_eq!(messages, [Test::Dismiss]);
    }

    /// The saved-take card keeps its existing first action on Tab/Enter, so it
    /// uses this pointer-only variant; the copy menu still opens on right-click.
    #[test]
    fn a_pointer_only_target_does_not_add_a_tab_stop() {
        let mut surface = Surface::pointer_only();
        surface.focus();
        assert!(
            surface
                .key(Named::ContextMenu, keyboard::Modifiers::empty())
                .is_empty()
        );
        assert_eq!(
            surface.press(mouse::Button::Right, Point::new(10., 10.)),
            [Test::Open("card", Some(Point::new(10., 10.)))]
        );
    }

    #[test]
    fn an_inactive_dismiss_layer_reports_nothing() {
        let mut view = dismiss_on_press(None::<Test>);
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut tree = Tree::new(view.as_widget());
        let bounds = Rectangle::with_size(Size::new(320., 80.));
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, bounds.size()),
        );
        let mut messages = Vec::new();
        view.as_widget_mut().update(
            &mut tree,
            &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Layout::new(&node),
            mouse::Cursor::Available(Point::new(10., 10.)),
            &renderer,
            &mut clipboard::Null,
            &mut Shell::new(&mut messages),
            &bounds,
        );
        assert!(messages.is_empty());
    }
}
