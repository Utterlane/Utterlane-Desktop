//! A selectable multiline field with one scroll owner: the viewport, never the editor.
use super::style::{Colors, surface};
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, mouse, renderer,
    widget::{Operation, Tree, tree},
};
use iced::widget::{
    Scrollable, container, scrollable, text_editor,
    text_editor::{Binding, Content},
};
use iced::{Color, Element, Event, Fill, Length, Rectangle, Renderer, Size, Theme};

pub(super) const FOCUS_ID: &str = "multiline-editor";
const SCROLL_ID: &str = "multiline-viewport";

pub(super) fn viewport<'a, M: 'a>(
    value: &'a str,
    placeholder: &'static str,
    id: &'static str,
    height: f32,
) -> Scrollable<'a, M> {
    scrolling(
        Field {
            source: Source::Text(value),
            placeholder,
        },
        id,
        height,
    )
}

pub(super) fn read_only<'a, M: 'a>(value: &'a str, height: f32) -> Element<'a, M> {
    read_only_in(value, SCROLL_ID, height)
}

pub(super) fn read_only_in<'a, M: 'a>(value: &'a str, viewport_id: &'static str, height: f32) -> Element<'a, M> {
    bordered(viewport(value, "", viewport_id, height))
}

pub(super) fn controlled<'a, M: 'a>(
    content: &'a Content,
    height: f32,
    on_action: fn(text_editor::Action) -> M,
    on_copy: fn() -> M,
) -> Element<'a, M> {
    bordered(scrolling(
        Field {
            source: Source::Controlled {
                content,
                on_action,
                on_copy,
            },
            placeholder: "",
        },
        SCROLL_ID,
        height,
    ))
}

fn bordered<'a, M: 'a>(viewport: Scrollable<'a, M>) -> Element<'a, M> {
    container(viewport)
        .width(Fill)
        .style(|theme: &Theme| {
            let c = Colors::new(theme.extended_palette().is_dark);
            surface(c.tint, c.on_tint, c.outline, 7., 1.)(theme)
        })
        .into()
}

fn scrolling<'a, M: 'a>(field: Field<'a, M>, id: &'static str, height: f32) -> Scrollable<'a, M> {
    scrollable(Element::new(field))
        .id(id)
        .width(Fill)
        .height(height)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(9)
                .scroller_width(7)
                .margin(2)
                .spacing(1),
        ))
        .style(|theme, status| {
            let c = Colors::new(theme.extended_palette().is_dark);
            let mut style = scrollable::default(theme, status);
            style.vertical_rail.background = Some(c.tint.into());
            style.vertical_rail.scroller.background = c.outline.into();
            style
        })
}

struct Field<'a, M> {
    source: Source<'a, M>,
    placeholder: &'static str,
}

enum Source<'a, M> {
    Text(&'a str),
    Controlled {
        content: &'a Content,
        on_action: fn(text_editor::Action) -> M,
        on_copy: fn() -> M,
    },
}

impl<M> Source<'_, M> {
    fn content<'a>(&'a self, owned: &'a Option<OwnedText>) -> &'a Content {
        match self {
            Self::Text(_) => &owned.as_ref().expect("text field owns its content").content,
            Self::Controlled { content, .. } => content,
        }
    }
}

struct EditorState {
    owned: Option<OwnedText>,
    child: Tree,
}

struct OwnedText {
    source: String,
    content: Content,
}

impl OwnedText {
    fn sync(&mut self, value: &str) {
        if self.source == value {
            return;
        }
        // Appending captions must not steal a selection the reader is copying.
        if let Some(suffix) = value.strip_prefix(&self.source) {
            let cursor = self.content.cursor();
            self.content
                .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
            let follow_end = cursor == self.content.cursor();
            self.content
                .perform(text_editor::Action::Edit(text_editor::Edit::Paste(
                    std::sync::Arc::new(suffix.to_owned()),
                )));
            if !follow_end {
                self.content.move_to(cursor);
            }
            self.source.push_str(suffix);
        } else {
            self.content = Content::with_text(value);
            value.clone_into(&mut self.source);
        }
    }
}

#[derive(Clone)]
enum EditorAction {
    Select(text_editor::Action),
    CopySelection,
}

impl<M> Field<'_, M> {
    fn editor<'c>(&self, content: &'c Content) -> Element<'c, EditorAction> {
        let use_platform_copy = matches!(self.source, Source::Controlled { .. });
        text_editor(content)
            .id(FOCUS_ID)
            .placeholder(self.placeholder)
            .size(14)
            .padding([8, 10])
            .height(Length::Shrink)
            .on_action(EditorAction::Select)
            .key_binding(move |key| match Binding::from_key_press(key)? {
                Binding::Copy if use_platform_copy => {
                    Some(Binding::Custom(EditorAction::CopySelection))
                }
                binding @ (Binding::Copy
                | Binding::Move(_)
                | Binding::Select(_)
                | Binding::SelectAll
                | Binding::SelectWord
                | Binding::SelectLine
                | Binding::Unfocus) => Some(binding),
                _ => None,
            })
            .style(|theme: &Theme, _| {
                let c = Colors::new(theme.extended_palette().is_dark);
                text_editor::Style {
                    background: Color::TRANSPARENT.into(),
                    border: iced::Border::default(),
                    placeholder: c.on_tint,
                    value: c.on_tint,
                    selection: Color { a: 0.35, ..c.blue },
                }
            })
            .into()
    }
}

impl<M> Widget<M, Theme, Renderer> for Field<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<EditorState>()
    }

    fn state(&self) -> tree::State {
        let owned = match self.source {
            Source::Text(value) => Some(OwnedText {
                source: value.into(),
                content: Content::with_text(value),
            }),
            Source::Controlled { .. } => None,
        };
        let child = Tree::new(self.editor(self.source.content(&owned)).as_widget());
        tree::State::new(EditorState { owned, child })
    }

    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<EditorState>();
        match (&self.source, &mut state.owned) {
            (Source::Text(value), Some(owned)) => owned.sync(value),
            (Source::Controlled { .. }, None) => {}
            _ => tree.state = self.state(),
        }
    }

    fn size(&self) -> Size<Length> {
        Size::new(Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<EditorState>();
        self.editor(self.source.content(&state.owned))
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
        self.editor(self.source.content(&state.owned))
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
        self.editor(self.source.content(&state.owned))
            .as_widget()
            .draw(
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
        _: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) && cursor.is_over(*viewport) {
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
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        if matches!(event, Event::Mouse(mouse::Event::WheelScrolled { .. })) {
            return;
        }

        let state = tree.state.downcast_mut::<EditorState>();
        let mut actions = Vec::new();
        let mut local = Shell::new(&mut actions);
        self.editor(self.source.content(&state.owned))
            .as_widget_mut()
            .update(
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
        for action in actions {
            // Read-only fields retain native selection and copy; no IME or edits are forwarded.
            match action {
                EditorAction::Select(action) if !action.is_edit() => {
                    match &self.source {
                        Source::Text(_) => {
                            state
                                .owned
                                .as_mut()
                                .expect("text field owns its content")
                                .content
                                .perform(action);
                        }
                        Source::Controlled { on_action, .. } => shell.publish(on_action(action)),
                    }
                    shell.invalidate_layout();
                    shell.request_redraw();
                }
                EditorAction::CopySelection => {
                    if let Source::Controlled { on_copy, .. } = self.source {
                        shell.publish(on_copy());
                    }
                }
                _ => {}
            }
        }
    }
}
