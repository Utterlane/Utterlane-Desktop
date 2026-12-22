use super::Action;
use super::artwork::Glyph;
use super::style::{Colors, Look, border, semibold, surface};
use super::style::{BUTTON_PADDING, BUTTON_PADDING_SLIM};
use iced::advanced::Renderer as _;
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer,
    widget::{Operation, Tree, operation::Focusable, tree},
};
use iced::keyboard::{Key, key::Named};
use iced::widget::{Button, Column, Text, button, container, row, text, tooltip};
use iced::{Center, Color, Element, Event, Fill, Length, Rectangle, Renderer, Size, Theme, Vector};
use std::borrow::{Borrow, Cow};

/// Keep the covered page painted and its scroll/selection state intact, but omit it from pointer, keyboard, clipboard and focus operations while the navigation drawer is open.
pub(crate) fn covered<'a, M: 'a>(body: Element<'a, M>) -> Element<'a, M> {
    struct Covered<'a, M>(Element<'a, M>);
    impl<M> Widget<M, Theme, Renderer> for Covered<'_, M> {
        fn tag(&self) -> tree::Tag {
            self.0.as_widget().tag()
        }
        fn state(&self) -> tree::State {
            self.0.as_widget().state()
        }
        fn children(&self) -> Vec<Tree> {
            self.0.as_widget().children()
        }
        fn diff(&self, tree: &mut Tree) {
            self.0.as_widget().diff(tree);
        }
        fn size(&self) -> Size<Length> {
            self.0.as_widget().size()
        }
        fn layout(
            &mut self,
            tree: &mut Tree,
            renderer: &Renderer,
            limits: &layout::Limits,
        ) -> layout::Node {
            self.0.as_widget_mut().layout(tree, renderer, limits)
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
            self.0
                .as_widget()
                .draw(tree, renderer, theme, style, layout, cursor, viewport);
        }
    }
    Element::new(Covered(body))
}

pub(super) fn heading<'a>(
    label: impl Into<Cow<'a, str>>,
    size: impl Into<iced::Pixels>,
    color: Color,
) -> Text<'a> {
    text(label.into()).size(size).font(semibold()).color(color)
}

pub(super) fn body<'a>(value: impl Into<Cow<'a, str>>, color: Color) -> Text<'a> {
    text(value.into()).size(14).color(color)
}

pub(super) fn panel<'a>(
    content: impl Into<Element<'a, Action>>,
    padding: f32,
    c: Colors,
) -> Element<'a, Action> {
    container(content)
        .width(Fill)
        .padding(padding)
        .style(surface(c.paper, c.ink, c.line, 14., 1.))
        .into()
}

pub(super) fn line(c: Colors) -> Element<'static, Action> {
    container(iced::widget::space())
        .width(Fill)
        .height(1)
        .style(surface(c.line, c.ink, c.line, 0., 0.))
        .into()
}

pub(super) fn hint<'a>(
    control: Element<'a, Action>,
    label: impl Into<Cow<'a, str>>,
    position: tooltip::Position,
    c: Colors,
) -> Element<'a, Action> {
    tooltip(control, text(label.into()).size(12), position)
        .gap(5)
        .padding(6)
        .snap_within_viewport(true)
        .style(surface(c.paper, c.ink, c.outline, 6., 1.))
        .into()
}

pub(super) fn command<'a>(
    label: &'a str,
    glyph: Glyph,
    action: Option<Action>,
    c: Colors,
) -> Element<'a, Action> {
    let icon_color = if action.is_some() {
        c.blue
    } else {
        Color { a: 0.55, ..c.blue }
    };
    let btn = button(
        row![
            glyph.icon(16., icon_color),
            text(label).size(13).font(semibold())
        ]
        .align_y(Center)
        .spacing(8),
    )
    .padding(BUTTON_PADDING)
    .style(Look::Command.style());
    workspace_action_button(btn, action, c.blue)
}

pub(super) fn link<'a>(label: &'a str, action: Action, c: Colors) -> Element<'a, Action> {
    let btn = button(
        row![
            text(label).size(12).font(semibold()),
            Glyph::Arrow.icon(14., c.blue)
        ]
        .spacing(5)
        .align_y(Center),
    )
    .padding([5, 3])
    .style(Look::Link.style());
    workspace_action_button(btn, Some(action), c.blue)
}

pub(super) fn workspace_action_button<'a>(
    button: Button<'a, Action>,
    action: Option<Action>,
    ring: Color,
) -> Element<'a, Action> {
    let id = action.as_ref().and_then(|action| match action {
        Action::Settings => Some(super::SETTINGS_BUTTON_ID),
        Action::SettingsSection(_, invoker) => Some(*invoker),
        Action::HomeRoutes(_) => Some(super::HOME_ROUTES_ID),
        Action::ImportFiles => Some(super::IMPORT_FILES_ID),
        _ => None,
    });
    key_button(button, action, Some(ring), id.map(Into::into))
}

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

enum KeyAction<M> {
    Activate(M),
    ActivateWithHint(M),
    Choose { previous: Option<M>, next: Option<M> },
    RevealTooltip,
    FocusAnchor,
}

pub(super) fn focus_anchor<'a, M: Clone + 'a>(id: &'static str, inner: Element<'a, M>) -> Element<'a, M> {
    Element::new(KeyButton { inner, action: Some(KeyAction::FocusAnchor), ring: None, id: Some(id.into()) })
}

pub(super) fn hinted_button<'a>(
    id: Option<&'static str>,
    button: Button<'a, Action>,
    action: Option<Action>,
    label: impl Into<Cow<'a, str>>,
    position: tooltip::Position,
    colors: Colors,
) -> Element<'a, Action> {
    let inner = hint(button.on_press_maybe(action.clone()).into(), label, position, colors);
    if let Some(action) = action {
        Element::new(KeyButton {
            inner,
            action: Some(KeyAction::ActivateWithHint(action)),
            ring: None,
            id: id.map(Into::into),
        })
    } else {
        inner
    }
}

/// Give Iced's pointer controls normal focus traversal and a visible focus ring.
struct KeyButton<'a, M> {
    inner: Element<'a, M>,
    action: Option<KeyAction<M>>,
    ring: Option<Color>,
    id: Option<iced::widget::Id>,
}

pub(super) fn activate<'a, M: Clone + 'a>(
    button: Button<'a, M>,
    action: Option<M>,
    ring: Color,
) -> Element<'a, M> {
    key_button(button, action, Some(ring), None)
}

/// Use one intention for pointer and keyboard. `None` disables the button and removes its tab stop.
pub(crate) fn action_button<'a, M: Clone + 'a>(
    button: Button<'a, M>,
    action: Option<M>,
) -> Element<'a, M> {
    key_button(button, action, None, None)
}

/// The one command-button recipe: 13/600 label, 9 x 13 padding, 8 radius and a 1-unit border.
/// The caller picks the semantic colour through [`Look`]; compact is the 12/600, 6 x 10 HUD form.
pub(crate) fn standard_button_widget<'a, M>(
    label: impl Into<Cow<'a, str>>,
    look: Look,
    compact: bool,
) -> Button<'a, M> {
    button(
        text(label.into())
            .size(if compact { 12 } else { 13 })
            .font(semibold()),
    )
    .padding(if compact {
        BUTTON_PADDING_SLIM
    } else {
        BUTTON_PADDING
    })
    .style(look.style())
}

pub(crate) fn standard_button<'a, M: Clone + 'a>(
    label: impl Into<Cow<'a, str>>,
    action: Option<M>,
    look: Look,
    compact: bool,
) -> Element<'a, M> {
    action_button(standard_button_widget(label, look, compact), action)
}

/// The shared "Copy message" menu surface.
///
/// Home draws it as a popover near the clicked message; the HUD draws the same
/// recipe inline below its message area. Both keep the complete payload in the
/// host, so this builder only renders the command, an optional failure reason
/// and the transient confirmation.
pub(crate) fn message_menu_panel<'a, M: Clone + 'a>(
    copy: Option<M>,
    error: Option<&'a str>,
    copied: bool,
    compact: bool,
    dark: bool,
) -> Element<'a, M> {
    let c = Colors::new(dark);
    let mut body = Column::new().spacing(4);
    if copied {
        body = body.push(
            container(
                text(crate::message_menu::COPIED_LABEL)
                    .size(if compact { 12 } else { 13 })
                    .font(semibold())
                    .color(c.local),
            )
            .padding([6, 8])
            .width(Fill),
        );
    } else {
        if let Some(error) = error {
            body = body.push(text(error).size(12).color(c.warning));
        }
        body = body.push(named_action_button(
            crate::message_menu::COPY_ID,
            standard_button_widget(crate::message_menu::COPY_LABEL, Look::Command, compact)
                .width(Fill),
            copy,
        ));
    }
    container(body)
        .width(if compact { 170. } else { 210. })
        .padding(4)
        .style(surface(c.paper, c.ink, c.outline, 8., 1.))
        .into()
}

/// Support explicit focus placement without implicitly activating the action.
pub(crate) fn named_action_button<'a, M: Clone + 'a>(
    id: impl Into<iced::widget::Id>,
    button: Button<'a, M>,
    action: Option<M>,
) -> Element<'a, M> {
    key_button(button, action, None, Some(id.into()))
}

fn key_button<'a, M: Clone + 'a>(
    button: Button<'a, M>,
    action: Option<M>,
    ring: Option<Color>,
    id: Option<iced::widget::Id>,
) -> Element<'a, M> {
    Element::new(KeyButton {
        inner: button.on_press_maybe(action.clone()).into(),
        action: action.map(KeyAction::Activate),
        ring,
        id,
    })
}

/// Give pointer-only choice controls the same keyboard focus and activation as command buttons.
pub(crate) fn keyboard_choice<'a, M: Clone + 'a>(
    control: Element<'a, M>,
    action: Option<M>,
) -> Element<'a, M> {
    Element::new(KeyButton { inner: control, action: action.map(KeyAction::Activate), ring: None, id: None })
}

/// Same keyboard focusable choice with a stable name for dialog focus restoration and traversal.
pub(crate) fn named_keyboard_choice<'a, M: Clone + 'a>(
    id: &'static str,
    control: Element<'a, M>,
    action: Option<M>,
) -> Element<'a, M> {
    Element::new(KeyButton {
        inner: control,
        action: action.map(KeyAction::Activate),
        ring: None,
        id: Some(id.into()),
    })
}

/// Iced's pick list handles pointer selection. The focused field also accepts the standard directional keys without opening its pointer menu.
pub(crate) fn keyboard_pick_list<'a, T, M>(
    options: impl Borrow<[T]> + 'a,
    selected: Option<T>,
    placeholder: &str,
    on_select: impl Fn(T) -> M + 'a,
) -> Element<'a, M>
where
    T: ToString + PartialEq + Clone + 'a,
    M: Clone + 'a,
{
    pick_list_with_id(None, options, selected, placeholder, on_select)
}

/// Same shared keyboard pick list with a stable name for dialog focus traversal and tests.
pub(crate) fn named_keyboard_pick_list<'a, T, M>(
    id: &'static str,
    options: impl Borrow<[T]> + 'a,
    selected: Option<T>,
    placeholder: &str,
    on_select: impl Fn(T) -> M + 'a,
) -> Element<'a, M>
where
    T: ToString + PartialEq + Clone + 'a,
    M: Clone + 'a,
{
    pick_list_with_id(Some(id.into()), options, selected, placeholder, on_select)
}

fn pick_list_with_id<'a, T, M>(
    id: Option<iced::widget::Id>,
    options: impl Borrow<[T]> + 'a,
    selected: Option<T>,
    placeholder: &str,
    on_select: impl Fn(T) -> M + 'a,
) -> Element<'a, M>
where
    T: ToString + PartialEq + Clone + 'a,
    M: Clone + 'a,
{
    let choices = options.borrow();
    let index = selected.as_ref().and_then(|current| choices.iter().position(|choice| choice == current));
    let previous = index.and_then(|index| index.checked_sub(1)).and_then(|index| choices.get(index));
    let next = choices.get(index.map_or(0, |index| index + 1));
    let action = (!choices.is_empty()).then(|| KeyAction::Choose {
        previous: previous.cloned().map(&on_select),
        next: next.cloned().map(&on_select),
    });
    let picker = iced::widget::pick_list(options, selected, on_select)
        .width(Fill)
        .placeholder(placeholder);
    Element::new(KeyButton { inner: picker.into(), action, ring: None, id })
}

pub(crate) fn keyboard_toggle<'a, M: Clone + 'a>(
    checked: bool,
    label: impl Into<String>,
    enabled: bool,
    on_toggle: impl Fn(bool) -> M + 'a,
) -> Element<'a, M> {
    let action = enabled.then(|| on_toggle(!checked));
    let label: String = label.into();
    let widget = iced::widget::checkbox(checked).label(label)
        .text_wrapping(text::Wrapping::WordOrGlyph)
        .on_toggle_maybe(enabled.then_some(on_toggle));
    keyboard_choice(widget.into(), action)
}

fn keyboard_radio_with_id<'a, T, M>(
    id: Option<iced::widget::Id>,
    label: impl Into<String>,
    value: T,
    selected: Option<T>,
    enabled: bool,
    on_select: impl Fn(T) -> M + 'a,
) -> Element<'a, M>
where
    T: Eq + Copy + 'a,
    M: Clone + 'a,
{
    let action = enabled.then(|| on_select(value));
    let widget = iced::widget::radio(label, value, selected, on_select)
        .size(16)
        .spacing(8)
        .text_size(16)
        .text_wrapping(text::Wrapping::WordOrGlyph);
    Element::new(KeyButton {
        inner: widget.into(),
        action: action.map(KeyAction::Activate),
        ring: None,
        id,
    })
}

/// Native Iced radio with the shared keyboard focus and activation recipe and a stable name for focus traversal and tests.
pub(crate) fn named_keyboard_radio<'a, T, M>(
    id: &'static str,
    label: impl Into<String>,
    value: T,
    selected: Option<T>,
    enabled: bool,
    on_select: impl Fn(T) -> M + 'a,
) -> Element<'a, M>
where
    T: Eq + Copy + 'a,
    M: Clone + 'a,
{
    keyboard_radio_with_id(Some(id.into()), label, value, selected, enabled, on_select)
}

/// Give a passive information icon a tab stop that reveals the same tooltip as hover.
pub(crate) fn focusable_tooltip<'a, M: Clone + 'a>(
    info: tooltip::Tooltip<'a, M, Theme, Renderer>,
) -> Element<'a, M> {
    Element::new(KeyButton {
        inner: info.into(),
        action: Some(KeyAction::RevealTooltip),
        ring: None,
        id: None,
    })
}

impl<M: Clone> Widget<M, Theme, Renderer> for KeyButton<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Focus>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(Focus::default())
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.inner.as_widget())]
    }
    fn diff(&self, tree: &mut Tree) {
        if self.action.is_none() {
            tree.state.downcast_mut::<Focus>().unfocus();
        }
        tree.children[0].diff(self.inner.as_widget());
    }
    fn size(&self) -> Size<Length> {
        self.inner.as_widget().size()
    }
    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.inner
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        op: &mut dyn Operation,
    ) {
        if self.action.is_some() {
            op.focusable(
                self.id.as_ref(),
                layout.bounds(),
                tree.state.downcast_mut::<Focus>(),
            );
        }
        self.inner
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, op);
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
        if self.action.is_none() {
            return;
        }
        let focus = tree.state.downcast_mut::<Focus>();
        if focus.is_focused()
            && let Some(KeyAction::Choose { previous, next }) = &self.action
            && let Event::Keyboard(iced::keyboard::Event::KeyPressed { key, modifiers, repeat, .. }) = event
            && modifiers.is_empty()
        {
            let choice = match key {
                Key::Named(Named::ArrowUp | Named::ArrowLeft) => Some(previous),
                Key::Named(Named::ArrowDown | Named::ArrowRight) => Some(next),
                _ => None,
            };
            if let Some(choice) = choice {
                if !repeat && let Some(message) = choice {
                    shell.publish(message.clone());
                }
                shell.capture_event();
                return;
            }
        }
        if let Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key,
            modifiers,
            repeat,
            ..
        }) = event
            && (matches!(key, Key::Named(Named::Enter | Named::Space))
                || matches!(key, Key::Character(ch) if ch.as_str() == " "))
            && modifiers.is_empty()
            && focus.is_focused()
            && let Some(KeyAction::Activate(action) | KeyAction::ActivateWithHint(action)) = &self.action
        {
            if !repeat {
                shell.publish(action.clone());
            }
            shell.capture_event();
            return;
        }
        if focus.is_focused()
            && matches!(
                event,
                Event::Mouse(mouse::Event::ButtonPressed(_))
                    | Event::Touch(iced::touch::Event::FingerPressed { .. })
            )
        {
            focus.unfocus();
            shell.request_redraw();
        }
        // A focused icon reveals the same hint as hover. Synthesize a position only during redraw for clickable controls, never for an input event.
        let cursor = if focus.is_focused()
            && (matches!(self.action, Some(KeyAction::RevealTooltip))
                || (matches!(self.action, Some(KeyAction::ActivateWithHint(_)))
                    && matches!(event, Event::Window(iced::window::Event::RedrawRequested(_)))))
            && let Some(anchor) = viewport.intersection(&layout.bounds())
        {
            mouse::Cursor::Available(anchor.center())
        } else {
            cursor
        };
        self.inner.as_widget_mut().update(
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
        self.inner.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        if tree.state.downcast_ref::<Focus>().is_focused() {
            let primary = theme.extended_palette().primary.base;
            // A contrasting inner stroke keeps the ring visible even on a primary-filled button whose fill matches the accent.
            renderer.fill_quad(
                renderer::Quad {
                    bounds: layout.bounds(),
                    border: border(self.ring.unwrap_or(primary.color), 8., 3.),
                    ..Default::default()
                },
                Color::TRANSPARENT,
            );
            renderer.fill_quad(
                renderer::Quad {
                    bounds: layout.bounds().shrink(2.),
                    border: border(primary.text, 6., 1.),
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
        if self.action.is_none() {
            return mouse::Interaction::None;
        }
        self.inner.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }
    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        if matches!(self.action, Some(KeyAction::RevealTooltip | KeyAction::Choose { .. } | KeyAction::ActivateWithHint(_))) {
            self.inner.as_widget_mut().overlay(
                &mut tree.children[0], layout, renderer, viewport, translation,
            )
        } else {
            None
        }
    }
}
