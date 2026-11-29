//! Read-only multiline selection, including ordinary platform Copy. Keep editor state inside the widget so the host supplies just the authoritative Home text.
use super::Action;
use super::style::{Colors, border};
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, mouse, renderer,
    widget::{Operation, Tree, tree},
};
use iced::widget::{
    text_editor,
    text_editor::{Binding, Content},
};
use iced::{Element, Event, Fill, Length, Rectangle, Renderer, Size, Theme};

struct Field<'a> {
    value: &'a str,
    colors: Colors,
    height: f32,
    placeholder: &'static str,
}

struct EditorState {
    source: String,
    content: Content,
    child: Tree,
}

pub(super) fn field(value: &str, colors: Colors) -> Element<'_, Action> {
    Element::new(Field {
        value,
        colors,
        height: 82.,
        placeholder: "Start Dictation here to see your words appear.",
    })
}

pub(super) fn result(value: &str, colors: Colors, height: f32) -> Element<'_, Action> {
    Element::new(Field {
        value,
        colors,
        height,
        placeholder: "",
    })
}

impl Field<'_> {
    fn editor<'c>(&self, content: &'c Content) -> Element<'c, text_editor::Action> {
        let c = self.colors;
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
                background: c.tint.into(),
                border: border(c.outline, 7., 1.),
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
        Size::new(Fill, Length::Fixed(self.height))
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
