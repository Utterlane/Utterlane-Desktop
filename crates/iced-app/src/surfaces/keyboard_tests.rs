use super::*;
use iced::advanced::{
    Layout, Shell, clipboard, layout, mouse,
    widget::{Operation, Tree, operation},
};
use iced::keyboard::{
    self, Key,
    key::{Code, Named, Physical},
};
use iced::{Event, Font, Pixels, Point, Rectangle, Renderer, Size};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Exercise normal Iced focus operations and key events in memory, with no window, OS clipboard or app update side effects.
struct Surface<'a> {
    view: Element<'a, Message>,
    renderer: Renderer,
    tree: Tree,
    node: layout::Node,
}

impl<'a> Surface<'a> {
    fn new(view: Element<'a, Message>) -> Self {
        Self::at_size(view, Size::new(800., 600.))
    }

    fn at_size(mut view: Element<'a, Message>, size: Size) -> Self {
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut tree = Tree::new(view.as_widget());
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, size),
        );
        Self {
            view,
            renderer,
            tree,
            node,
        }
    }

    fn focus(&mut self, op: impl Operation + 'static) {
        let mut op: Box<dyn Operation> = Box::new(op);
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

    fn press(&mut self, key: Named, repeat: bool) -> Vec<Message> {
        let code = if key == Named::Space {
            Code::Space
        } else {
            Code::Enter
        };
        let event = Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(key),
            modified_key: Key::Named(key),
            physical_key: Physical::Code(code),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: None,
            repeat,
        });
        self.event(&event, &mut clipboard::Null)
    }

    fn event(&mut self, event: &Event, clipboard: &mut dyn iced::advanced::Clipboard) -> Vec<Message> {
        self.update_event(event, mouse::Cursor::Unavailable, clipboard)
    }

    fn update_event(
        &mut self,
        event: &Event,
        cursor: mouse::Cursor,
        clipboard: &mut dyn iced::advanced::Clipboard,
    ) -> Vec<Message> {
        let mut messages = Vec::new();
        self.view.as_widget_mut().update(
            &mut self.tree,
            event,
            Layout::new(&self.node),
            cursor,
            &self.renderer,
            clipboard,
            &mut Shell::new(&mut messages),
            &Rectangle::with_size(self.node.size()),
        );
        messages
    }

    fn click(&mut self, point: Point) -> Vec<Message> {
        let mut messages = Vec::new();
        let mut clipboard = clipboard::Null;
        for event in [
            Event::Mouse(mouse::Event::CursorMoved { position: point }),
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ] {
            messages.extend(self.update_event(
                &event,
                mouse::Cursor::Available(point),
                &mut clipboard,
            ));
        }
        messages
    }

    fn bounds_of(&mut self, id: &str) -> Rectangle {
        use iced::advanced::widget::{Id, operation::Focusable};
        struct Find {
            id: Id,
            bounds: Option<Rectangle>,
        }
        impl Operation for Find {
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
                visit(self);
            }

            fn focusable(
                &mut self,
                current: Option<&Id>,
                bounds: Rectangle,
                _: &mut dyn Focusable,
            ) {
                if current == Some(&self.id) {
                    self.bounds = Some(bounds);
                }
            }
        }
        let mut find = Find {
            id: Id::from(id.to_owned()),
            bounds: None,
        };
        self.view.as_widget_mut().operate(
            &mut self.tree,
            Layout::new(&self.node),
            &self.renderer,
            &mut find,
        );
        find.bounds
            .unwrap_or_else(|| panic!("control {id} has no layout bounds"))
    }
}

#[test]
fn keyboard_pick_list_changes_only_on_a_deliberate_arrow_press() {
    use crate::workspace;
    use utterlane_controller::service::capture_preferences::CapturePreference;
    let languages = workspace::keyboard_pick_list(["en", "fr", "de"], Some("en"), "", |language| {
        Message::Preferences(crate::preferences::Message::Routes(
            crate::preferences::RouteMessage::Change(
                CapturePreference::Language(Some(language.into())),
            ),
        ))
    });
    let mut surface = Surface::new(languages);
    assert!(surface.press(Named::ArrowDown, false).is_empty());
    surface.focus(operation::focusable::focus_next());
    assert!(surface.press(Named::ArrowDown, true).is_empty());
    assert!(surface.press(Named::ArrowUp, false).is_empty());
    assert!(matches!(
        surface.press(Named::ArrowDown, false).as_slice(),
        [Message::Preferences(crate::preferences::Message::Routes(crate::preferences::RouteMessage::Change(
            CapturePreference::Language(Some(language))
        )))] if language == "fr"
    ));
}

#[test]
fn notes_retry_uses_the_open_result_id_and_is_disabled_while_pending() {
    use utterlane_controller::service::NoteResult;
    use utterlane_desktop::notes::DeliveryState;
    let mut result = NoteResult {
        id: "take-notes-selected".into(),
        title: "Notes take".into(),
        destination: Some("selected.md".into()),
        state: DeliveryState::Uncertain,
        can_retry: true,
        has_staged_entry: true,
        busy: false,
        issue: None,
    };
    for busy in [false, true] {
        result.busy = busy;
        let mut surface = Surface::at_size(
            library::note_detail(&result, "## Prepared\nPrivate text", false),
            Size::new(440., 560.),
        );
        let mut retry = false;
        for _ in 0..10 {
            surface.focus(operation::focusable::focus_next());
            for message in surface.press(Named::Enter, false) {
                if let Message::RetryNote(id) = message {
                    assert_eq!(id, "take-notes-selected");
                    retry = true;
                }
            }
        }
        assert_eq!(retry, !busy);
    }
    let prepared = "## Prepared\nPrivate text";
    for dark in [false, true] {
        check_selectable_text(library::note_detail(&result, prepared, false), prepared, dark);
    }
}

#[test]
fn general_live_join_radio_activates_with_space_and_stays_disabled_when_read_only() {
    use crate::preferences::{self, Section};
    use utterlane_controller::service::Update;
    use utterlane_controller::service::capture_preferences::{
        CapturePreference, CapturePreferences,
    };
    use utterlane_desktop::settings::LiveJoinMode;

    let mut preferences = preferences::Preferences::default();
    preferences.show(Section::General);
    preferences.observe(&Update::Options {
        writable: true,
        history: true,
        job_store: true,
        engine: None,
        model: None,
        mic: None,
        vocabulary: Vec::new(),
    });
    preferences.observe(&Update::CapturePreferences(CapturePreferences::default()));
    {
        let mut surface = Surface::at_size(
            preferences.view().map(Message::Preferences),
            Size::new(800., 600.),
        );
        surface.focus(operation::scope(
            iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
            operation::focusable::focus(preferences::LIVE_JOIN_BOUNDARY_SAFE_ID.into()),
        ));
        assert!(matches!(
            surface.press(Named::Enter, false).as_slice(),
            [Message::Preferences(preferences::Message::Routes(
                preferences::RouteMessage::Change(CapturePreference::LiveJoinMode(
                    LiveJoinMode::DesktopBoundarySafe
                ))
            ))]
        ));
        surface.focus(operation::scope(
            iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
            operation::focusable::focus(preferences::LIVE_JOIN_MOBILE_TIMESTAMP_ID.into()),
        ));
        assert!(surface.press(Named::Space, true).is_empty());
        assert!(matches!(
            surface.press(Named::Space, false).as_slice(),
            [Message::Preferences(preferences::Message::Routes(
                preferences::RouteMessage::Change(CapturePreference::LiveJoinMode(
                    LiveJoinMode::MobileTimestamp
                ))
            ))]
        ));
    }

    preferences.observe(&Update::Options {
        writable: false,
        history: true,
        job_store: true,
        engine: None,
        model: None,
        mic: None,
        vocabulary: Vec::new(),
    });
    let mut read_only = Surface::at_size(
        preferences.view().map(Message::Preferences),
        Size::new(800., 600.),
    );
    read_only.focus(operation::scope(
        iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
        operation::focusable::focus(preferences::LIVE_JOIN_MOBILE_TIMESTAMP_ID.into()),
    ));
    assert!(read_only.press(Named::Space, false).is_empty());
}

#[test]
fn general_live_join_radio_activates_with_pointer_and_blocks_pointer_when_read_only() {
    use crate::preferences::{self, Section};
    use utterlane_controller::service::Update;
    use utterlane_controller::service::capture_preferences::{
        CapturePreference, CapturePreferences,
    };
    use utterlane_desktop::settings::LiveJoinMode;

    let mut preferences = preferences::Preferences::default();
    preferences.show(Section::General);
    preferences.observe(&Update::Options {
        writable: true,
        history: true,
        job_store: true,
        engine: None,
        model: None,
        mic: None,
        vocabulary: Vec::new(),
    });
    preferences.observe(&Update::CapturePreferences(CapturePreferences::default()));
    let (boundary_bounds, mobile_bounds) = {
        let mut surface = Surface::at_size(
            preferences.view().map(Message::Preferences),
            Size::new(1200., 4000.),
        );
        let boundary = surface.bounds_of(preferences::LIVE_JOIN_BOUNDARY_SAFE_ID);
        let mobile = surface.bounds_of(preferences::LIVE_JOIN_MOBILE_TIMESTAMP_ID);
        let active = surface.click(mobile.center());
        assert!(active.iter().any(|message| matches!(
            message,
            Message::Preferences(preferences::Message::Routes(
                preferences::RouteMessage::Change(CapturePreference::LiveJoinMode(
                    LiveJoinMode::MobileTimestamp
                ))
            ))
        )), "pointer activation must request Mobile-style join: {active:?}");
        let active = surface.click(boundary.center());
        assert!(active.iter().any(|message| matches!(
            message,
            Message::Preferences(preferences::Message::Routes(
                preferences::RouteMessage::Change(CapturePreference::LiveJoinMode(
                    LiveJoinMode::DesktopBoundarySafe
                ))
            ))
        )), "pointer activation must request Boundary-safe join: {active:?}");
        (boundary, mobile)
    };

    preferences.observe(&Update::Options {
        writable: false,
        history: true,
        job_store: true,
        engine: None,
        model: None,
        mic: None,
        vocabulary: Vec::new(),
    });
    let mut read_only = Surface::at_size(
        preferences.view().map(Message::Preferences),
        Size::new(1200., 4000.),
    );
    assert!(
        read_only.click(boundary_bounds.center()).is_empty(),
        "a read-only Boundary-safe radio must ignore pointer activation"
    );
    assert!(
        read_only.click(mobile_bounds.center()).is_empty(),
        "a read-only Mobile-style radio must ignore pointer activation"
    );
    let mut keyboard = Surface::at_size(
        preferences.view().map(Message::Preferences),
        Size::new(1200., 4000.),
    );
    keyboard.focus(operation::scope(
        iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
        operation::focusable::focus(preferences::LIVE_JOIN_MOBILE_TIMESTAMP_ID.into()),
    ));
    assert!(
        keyboard.press(Named::Enter, false).is_empty(),
        "read-only radios must also ignore Enter activation"
    );
}

#[test]
fn narrow_settings_catalog_radio_activates_from_the_keyboard() {
    use crate::preferences::{self, Section};
    let mut preferences = preferences::Preferences::default();
    preferences.set_model_catalog(
        crate::models::catalog(std::path::Path::new(".")).unwrap_or_default(),
    );
    preferences.show(Section::Models);
    preferences.observe(&utterlane_controller::service::Update::Options {
        writable: true,
        history: true,
        job_store: true,
        engine: None,
        model: None,
        mic: None,
        vocabulary: Vec::new(),
    });
    let mut surface = Surface::at_size(preferences.view().map(Message::Preferences), Size::new(440., 560.));
    for _ in 0..28 {
        surface.focus(operation::scope(
            iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
            operation::focusable::focus_next(),
        ));
        if matches!(surface.press(Named::Space, false).as_slice(),
            [Message::Preferences(preferences::Message::ActivateCatalogModel(id))] if id == "parakeet-ultra-q8_0")
        {
            assert!(surface.press(Named::Space, true).is_empty());
            return;
        }
    }
    panic!("Tab and Space could not activate the first Models radio at a narrow width");
}

#[test]
fn narrow_advanced_settings_reveals_focused_info_below_a_notice() {
    use crate::preferences::{self, Section};
    use utterlane_controller::service::Update;

    let mut preferences = preferences::Preferences::default();
    preferences.show(Section::Advanced);
    preferences.observe(&Update::Notice("A service notice takes up room in Settings. ".repeat(20)));
    let size = Size::new(360., 300.);
    let mut surface = Surface::at_size(preferences.view().map(Message::Preferences), size);
    // Shift+Tab with no current focus selects the last control, the info icon.
    surface.focus(operation::scope(
        iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
        operation::focusable::focus_previous(),
    ));
    surface.focus(crate::workspace::reveal_operation());
    surface.event(
        &Event::Window(iced::window::Event::RedrawRequested(iced::time::Instant::now())),
        &mut clipboard::Null,
    );
    assert!(
        surface.view.as_widget_mut().overlay(
            &mut surface.tree,
            Layout::new(&surface.node),
            &surface.renderer,
            &Rectangle::with_size(size),
            iced::Vector::ZERO,
        ).is_some(),
        "keyboard focus did not scroll the Advanced information icon into view",
    );
}

#[test]
fn settings_storage_is_reachable_by_keyboard() {
    use crate::preferences::{self, Section};
    let preferences = preferences::Preferences::default();
    let mut surface = Surface::new(preferences.view().map(Message::Preferences));
    for _ in 0..20 {
        surface.focus(operation::scope(
            iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
            operation::focusable::focus_next(),
        ));
        if matches!(
            surface.press(Named::Enter, false).as_slice(),
            [Message::Preferences(preferences::Message::Navigate(Section::Storage))]
        ) {
            return;
        }
    }
    panic!("Tab could not reach Settings → Storage & privacy");
}

#[test]
fn update_confirmation_scrolls_every_migration_at_minimum_window_height() {
    use crate::preferences::Message as PreferencesMessage;
    use crate::update_center::{UpdateComponent, UpdateConfirmation, UpdateUserAction};
    use crate::update_center_view::{
        update_confirmation_dialog, UPDATE_DIALOG_CANCEL_ID, UPDATE_DIALOG_CONFIRM_ID,
        UPDATE_DIALOG_SCOPE, UPDATE_DIALOG_SCROLL_ID,
    };
    use iced::advanced::widget::{
        Id,
        operation::{Focusable, Scrollable, scrollable::AbsoluteOffset},
    };
    let window = iced::window::Id::unique();
    let migrations: Vec<_> = (0..28)
        .map(|index| update::DataMigration {
            id: format!("migration-{index:02}"),
            summary: format!("Apply local data migration step {index:02} after installing"),
        })
        .collect();
    let confirmation = UpdateConfirmation {
        component: UpdateComponent::App,
        current_version: "0.50.0".into(),
        target_version: "0.52.0".into(),
        download_bytes: Some(12_300_000),
        effect: "Utterlane will quit, replace its files in the current folder and restart.",
        migrations: migrations.clone(),
        release_url: "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0".into(),
    };
    let size = Size::new(360., 280.);
    let mut surface = Surface::at_size(
        ordered_dialog(
            update_confirmation_dialog(&confirmation).map(Message::Preferences),
            window,
            true,
            false,
        ),
        size,
    );

    struct Geometry {
        text: Vec<(String, Rectangle)>,
        cancel: Option<Rectangle>,
        confirm: Option<Rectangle>,
        viewport: Option<Rectangle>,
        content: Option<Rectangle>,
        offset: f32,
    }
    impl Geometry {
        fn collect(surface: &mut Surface<'_>) -> Self {
            let mut result = Self {
                text: Vec::new(),
                cancel: None,
                confirm: None,
                viewport: None,
                content: None,
                offset: 0.,
            };
            {
                struct Read<'a>(&'a mut Geometry);
                impl Operation for Read<'_> {
                    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
                        visit(self);
                    }
                    fn text(&mut self, _: Option<&Id>, bounds: Rectangle, value: &str) {
                        self.0.text.push((value.to_owned(), bounds));
                    }
                    fn focusable(&mut self, id: Option<&Id>, bounds: Rectangle, _: &mut dyn Focusable) {
                        if id == Some(&Id::from(UPDATE_DIALOG_CANCEL_ID)) {
                            self.0.cancel = Some(bounds);
                        }
                        if id == Some(&Id::from(UPDATE_DIALOG_CONFIRM_ID)) {
                            self.0.confirm = Some(bounds);
                        }
                    }
                    fn scrollable(
                        &mut self,
                        id: Option<&Id>,
                        bounds: Rectangle,
                        content: Rectangle,
                        offset: iced::Vector,
                        _: &mut dyn Scrollable,
                    ) {
                        if id == Some(&Id::from(UPDATE_DIALOG_SCROLL_ID)) {
                            self.0.viewport = Some(bounds);
                            self.0.content = Some(content);
                            self.0.offset = offset.y;
                        }
                    }
                }
                let mut read = Read(&mut result);
                surface.view.as_widget_mut().operate(
                    &mut surface.tree,
                    Layout::new(&surface.node),
                    &surface.renderer,
                    &mut read,
                );
            }
            result
        }
    }

    let initial = Geometry::collect(&mut surface);
    let words: Vec<_> = initial.text.iter().map(|(word, _)| word.as_str()).collect();
    for migration in &migrations {
        assert!(
            words.iter().any(|word| word.contains(&migration.summary)),
            "missing migration summary {}",
            migration.summary
        );
    }
    let last_migration = words
        .iter()
        .position(|word| word.contains(&migrations.last().unwrap().summary))
        .unwrap();
    let backup = words.iter().position(|word| word.contains("will be backed up")).unwrap();
    let cancel = words.iter().rposition(|word| *word == "Cancel").unwrap();
    let confirm = words.iter().rposition(|word| *word == "Update Utterlane Desktop").unwrap();
    assert!(last_migration < backup && backup < cancel && cancel < confirm);
    let viewport = initial.viewport.expect("dialog body scroll viewport");
    let content = initial.content.expect("dialog body scroll content");
    assert!(
        content.height > viewport.height + 20.,
        "many migration summaries must overflow the scrollable body: {content:?} vs {viewport:?}"
    );
    assert_eq!(initial.offset, 0.);
    let bounds = iced::Rectangle::with_size(size);
    let inside = |rect: Rectangle| {
        rect.width > 0.
            && rect.height > 0.
            && rect.x >= bounds.x
            && rect.y >= bounds.y
            && rect.x + rect.width <= bounds.x + bounds.width + 0.5
            && rect.y + rect.height <= bounds.y + bounds.height + 0.5
    };
    assert!(
        inside(initial.cancel.expect("cancel bounds")),
        "Cancel must remain visible at minimum height: {:?}",
        initial.cancel
    );
    assert!(
        inside(initial.confirm.expect("confirm bounds")),
        "Confirm must remain visible at minimum height: {:?}",
        initial.confirm
    );

    // Scroll to the end of the dialog body; the last summary remains in the
    // scrollable content, while the fixed action row stays inside the viewport.
    {
        struct ScrollEnd;
        impl Operation for ScrollEnd {
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
                visit(self);
            }
            fn scrollable(
                &mut self,
                id: Option<&Id>,
                _: Rectangle,
                _: Rectangle,
                _: iced::Vector,
                state: &mut dyn Scrollable,
            ) {
                if id == Some(&Id::from(UPDATE_DIALOG_SCROLL_ID)) {
                    state.scroll_to(AbsoluteOffset {
                        x: None,
                        y: Some(1_000_000.),
                    });
                }
            }
        }
        let mut scroll = ScrollEnd;
        surface.view.as_widget_mut().operate(
            &mut surface.tree,
            Layout::new(&surface.node),
            &surface.renderer,
            &mut scroll,
        );
    }
    surface.node = surface.view.as_widget_mut().layout(
        &mut surface.tree,
        &surface.renderer,
        &iced::advanced::layout::Limits::new(Size::ZERO, size),
    );
    let scrolled = Geometry::collect(&mut surface);
    assert!(
        scrolled.offset > initial.offset,
        "wheel/scroll action must move the dialog body: {}",
        scrolled.offset
    );
    let last_summary = &migrations.last().unwrap().summary;
    let (_, last_bounds) = scrolled
        .text
        .iter()
        .find(|(word, _)| word.contains(last_summary))
        .expect("last migration summary laid out");
    let scrolled_viewport = scrolled.viewport.expect("scroll viewport after layout");
    let visible_top = last_bounds.y - scrolled.offset;
    assert!(
        visible_top >= scrolled_viewport.y - 1.
            && visible_top + last_bounds.height
                <= scrolled_viewport.y + scrolled_viewport.height + 1.,
        "last migration summary must be reachable at the end of the scrollable body: {last_bounds:?} at offset {} in {scrolled_viewport:?}",
        scrolled.offset
    );
    assert!(
        inside(scrolled.cancel.expect("cancel bounds after scroll"))
            && inside(scrolled.confirm.expect("confirm bounds after scroll")),
        "fixed action row must remain visible after scrolling"
    );

    // Cancel remains the default focused action and activation still routes.
    surface.focus(operation::scope(
        UPDATE_DIALOG_SCOPE.into(),
        operation::focusable::focus(UPDATE_DIALOG_CANCEL_ID.into()),
    ));
    assert!(matches!(
        surface.press(Named::Enter, false).as_slice(),
        [Message::Preferences(PreferencesMessage::Update(UpdateUserAction::CancelConfirmation))]
    ));
}

#[test]
fn update_confirmation_contains_focus_cancels_on_escape_and_restores_scope() {
    use crate::update_center::{UpdateComponent, UpdateConfirmation, UpdateUserAction};
    use crate::update_center_view::{
        update_confirmation_dialog, UPDATE_DIALOG_CANCEL_ID, UPDATE_DIALOG_CONFIRM_ID,
        UPDATE_DIALOG_SCOPE,
    };
    use crate::preferences::Message as PreferencesMessage;
    let window = iced::window::Id::unique();
    let confirmation = UpdateConfirmation {
        component: UpdateComponent::App,
        current_version: "0.50.0".into(),
        target_version: "0.52.0".into(),
        download_bytes: Some(12_300_000),
        effect: "Utterlane will quit, replace its files in the current folder and restart.",
        migrations: vec![update::DataMigration {
            id: "settings-v2".into(),
            summary: "Update settings layout".into(),
        }],
        release_url: "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0".into(),
    };
    let mut view = Surface::at_size(
        ordered_dialog(
            update_confirmation_dialog(&confirmation).map(Message::Preferences),
            window,
            true,
            false,
        ),
        Size::new(520., 620.),
    );
    view.focus(operation::scope(
        UPDATE_DIALOG_SCOPE.into(),
        operation::focusable::focus(UPDATE_DIALOG_CANCEL_ID.into()),
    ));
    assert!(matches!(
        view.press(Named::Enter, false).as_slice(),
        [Message::Preferences(PreferencesMessage::Update(UpdateUserAction::CancelConfirmation))]
    ));
    view.focus(operation::scope(
        UPDATE_DIALOG_SCOPE.into(),
        operation::focusable::focus(UPDATE_DIALOG_CONFIRM_ID.into()),
    ));
    assert!(matches!(
        view.press(Named::Enter, false).as_slice(),
        [Message::Preferences(PreferencesMessage::Update(UpdateUserAction::Confirm))]
    ));
    view.focus(crate::workspace::cycle_operation(UPDATE_DIALOG_SCOPE, false));
    assert!(matches!(
        view.press(Named::Enter, false).as_slice(),
        [Message::Preferences(PreferencesMessage::Update(UpdateUserAction::OpenRelease(_)))]
    ));
    for _ in 0..3 {
        view.focus(crate::workspace::cycle_operation(UPDATE_DIALOG_SCOPE, false));
        assert!(
            matches!(
                view.press(Named::Enter, false).as_slice(),
                [Message::Preferences(PreferencesMessage::Update(_))]
            ),
            "focus escaped the confirmation controls"
        );
    }
    assert!(matches!(
        view.press(Named::Escape, false).as_slice(),
        [Message::Escape(id, _)] if *id == window
    ));
}

#[test]
fn narrow_settings_model_confirmation_contains_focus_and_starts_on_cancel() {
    use crate::preferences::{self, Section};
    use crate::workspace::cycle_operation;
    let mut prefs = preferences::Preferences::default();
    prefs.show(Section::Models);
    prefs.offer_model_storage(crate::models::LocalModel {
        kind: crate::models::LocalKind::CustomSpeech,
        path: "test-model.gguf".into(),
    });
    let mut view = Surface::at_size(prefs.view().map(Message::Preferences), Size::new(360., 300.));
    view.focus(operation::scope(
        preferences::MODEL_CONFIRM_SCOPE.into(),
        operation::focusable::focus(preferences::MODEL_CANCEL_ID.into()),
    ));
    assert!(matches!(view.press(Named::Enter, false).as_slice(),
        [Message::Preferences(preferences::Message::CancelModelImport)]));
    for _ in 0..2 {
        view.focus(cycle_operation(preferences::MODEL_CONFIRM_SCOPE, false));
        assert!(matches!(view.press(Named::Enter, false).as_slice(),
            [Message::Preferences(preferences::Message::ModelStorage(_))]));
    }
    view.focus(cycle_operation(preferences::MODEL_CONFIRM_SCOPE, false));
    assert!(matches!(view.press(Named::Enter, false).as_slice(),
        [Message::Preferences(preferences::Message::CancelModelImport)]));
}

#[test]
fn import_options_use_the_shared_two_state_switch_with_contained_focus() {
    use crate::surfaces::{IMPORT_OPTIONS_SCOPE, IMPORT_OPTIONS_SPEAKERS};
    use std::path::PathBuf;
    let id = iced::window::Id::unique();
    let paths = [PathBuf::from("first.wav"), PathBuf::from("second.wav")];
    let mut view = Surface::at_size(
        ordered_dialog(import_options(&paths, false, true, id), id, true, false),
        Size::new(560., 380.),
    );
    view.focus(crate::workspace::cycle_operation(IMPORT_OPTIONS_SCOPE, false));
    assert!(matches!(
        view.press(Named::Space, false).as_slice(),
        [Message::ImportOptionsSpeakers(true)]
    ));
    view.focus(crate::workspace::cycle_operation(IMPORT_OPTIONS_SCOPE, false));
    assert!(matches!(
        view.press(Named::Enter, false).as_slice(),
        [Message::ImportOptionsCancel(window)] if *window == id
    ));
    view.focus(crate::workspace::cycle_operation(IMPORT_OPTIONS_SCOPE, false));
    assert!(matches!(
        view.press(Named::Enter, false).as_slice(),
        [Message::ImportOptionsConfirm(window)] if *window == id
    ));
    view.focus(crate::workspace::cycle_operation(IMPORT_OPTIONS_SCOPE, false));
    assert!(matches!(
        view.press(Named::Enter, false).as_slice(),
        [Message::ImportOptionsSpeakers(true)]
    ));
    view.focus(operation::focusable::focus(IMPORT_OPTIONS_SPEAKERS.into()));
    assert!(matches!(
        view.press(Named::Enter, false).as_slice(),
        [Message::ImportOptionsSpeakers(true)]
    ));
    assert!(matches!(
        view.press(Named::Escape, false).as_slice(),
        [Message::Escape(window, _)] if *window == id
    ));

    let mut unavailable = Surface::at_size(
        ordered_dialog(import_options(&paths, false, false, id), id, true, false),
        Size::new(380., 320.),
    );
    unavailable.focus(crate::workspace::cycle_operation(IMPORT_OPTIONS_SCOPE, false));
    assert!(
        matches!(unavailable.press(Named::Enter, false).as_slice(), [Message::ImportOptionsCancel(window)] if *window == id),
        "disabled Meeting choice must not be a tab stop"
    );
    for expected in [
        "No speaker model is selected. Choose one in Settings → Models to enable speaker labels.",
        "Off · Plain transcription only.",
    ] {
        let words = surface_words(import_options(&paths, false, false, id));
        assert!(words.iter().any(|word| word == expected), "missing {expected}: {words:?}");
    }
}

#[test]
fn active_import_meeting_switch_is_per_file_and_requires_a_speaker_model() {
    use utterlane_controller::service::{ActiveImport, ImportStage};
    let job = |id: &str, meeting| ActiveImport {
        id: id.into(),
        title: format!("{id}.wav"),
        stage: ImportStage::Queued,
        audio: Default::default(),
        meeting,
    };
    let first = job("first", false);
    let mut toggles = Vec::new();
    let mut view = Surface::new(library::active_import_row(&first, true));
    for _ in 0..4 {
        view.focus(operation::focusable::focus_next());
        toggles.extend(view.press(Named::Space, false));
    }
    assert!(
        toggles.iter().any(|message| matches!(
            message,
            Message::SetImportMeeting { id, enabled: true } if id == "first"
        )),
        "{toggles:?}"
    );

    let second = job("second", true);
    let mut toggles = Vec::new();
    let mut view = Surface::new(library::active_import_row(&second, false));
    for _ in 0..4 {
        view.focus(operation::focusable::focus_next());
        toggles.extend(view.press(Named::Enter, false));
    }
    assert!(
        toggles.iter().any(|message| matches!(
            message,
            Message::SetImportMeeting { id, enabled: false } if id == "second"
        )),
        "Meeting can always be turned off: {toggles:?}"
    );

    let third = job("third", false);
    let words = surface_words(library::active_import_row(&third, false));
    assert!(words.iter().any(|word| word == "Meeting · speaker model needed"), "{words:?}");
    let mut available = Surface::new(library::active_import_row(&third, false));
    let mut messages = Vec::new();
    for _ in 0..4 {
        available.focus(operation::focusable::focus_next());
        messages.extend(available.press(Named::Enter, false));
    }
    assert!(
        !messages.iter().any(|message| matches!(message, Message::SetImportMeeting { .. })),
        "disabled Meeting choice must not be a tab stop: {messages:?}"
    );
}

#[test]
fn active_import_time_states_distinguish_estimate_unavailable_and_yielding() {
    use std::time::{Duration, Instant};
    use utterlane_controller::service::{ActiveImport, ImportStage};
    use utterlane_desktop::finalization::RateEstimate;
    use utterlane_desktop::transcription::ImportAudioProgress;
    let now = Instant::now();
    let row = |stage, audio| ActiveImport {
        id: "file-state".into(),
        title: "state.wav".into(),
        stage,
        audio,
        meeting: false,
    };
    let measured = |at| ImportAudioProgress {
        processed: Some(Duration::from_secs(12)),
        total: Some(Duration::from_secs(48)),
        decoded: false,
        rate: Some(RateEstimate::new(4.0)),
        last_observation: Some(at),
    };
    let fresh = surface_words(library::active_import_row(&row(ImportStage::Decoding, measured(now)), true));
    assert!(fresh.iter().any(|word| word == "≈ 9s left to transcribe"), "{fresh:?}");
    assert!(fresh.iter().all(|word| word != "Estimate unavailable"));

    let stale = surface_words(library::active_import_row(
        &row(ImportStage::Decoding, measured(now - Duration::from_secs(6))),
        true,
    ));
    for expected in ["0:12 / 0:48 decoded · 25%", "Estimate unavailable"] {
        assert!(stale.iter().any(|word| word == expected), "missing {expected}: {stale:?}");
    }
    assert!(stale.iter().all(|word| word != "Estimating time left…" && word != "Time unavailable" && !word.contains("left to transcribe")), "{stale:?}");

    let initial = surface_words(library::active_import_row(
        &row(ImportStage::Decoding, ImportAudioProgress {
            processed: Some(Duration::from_secs(12)),
            total: Some(Duration::from_secs(48)),
            last_observation: Some(now),
            ..Default::default()
        }),
        true,
    ));
    assert!(initial.iter().any(|word| word == "Estimating time left…"), "{initial:?}");
    assert!(initial.iter().all(|word| word != "Estimate unavailable"));

    let unknown = surface_words(library::active_import_row(
        &row(ImportStage::Decoding, ImportAudioProgress {
            processed: Some(Duration::from_secs(12)),
            ..Default::default()
        }),
        true,
    ));
    assert!(unknown.iter().any(|word| word == "Time unavailable"), "{unknown:?}");
    assert!(unknown.iter().any(|word| word.contains("Total duration unavailable")), "{unknown:?}");
    assert!(unknown.iter().all(|word| word != "Estimate unavailable"));

    let yielding = surface_words(library::active_import_row(
        &row(ImportStage::Yielding, measured(now - Duration::from_secs(6))),
        false,
    ));
    assert!(yielding.iter().any(|word| word == "Yielding to live transcription"), "{yielding:?}");
    assert!(yielding.iter().all(|word| word != "Estimate unavailable" && !word.contains("left to transcribe")), "{yielding:?}");
}

#[test]
fn delete_confirmation_wraps_through_its_actions_only() {
    let mut view = Surface::new(library::delete_confirmation("selected-take"));
    view.focus(operation::scope(
        DELETE_SCOPE.into(),
        operation::focusable::focus(DELETE_KEEP.into()),
    ));
    assert!(matches!(view.press(Named::Enter, false).as_slice(), [Message::CancelDeleteTranscript]));
    view.focus(crate::workspace::cycle_operation(DELETE_SCOPE, false));
    assert!(matches!(view.press(Named::Enter, false).as_slice(), [Message::DeleteTranscript(id)] if id == "selected-take"));
    view.focus(crate::workspace::cycle_operation(DELETE_SCOPE, false));
    assert!(matches!(view.press(Named::Enter, false).as_slice(), [Message::CancelDeleteTranscript]));
}

#[test]
fn earlier_dismissal_wins_over_activation_in_one_widget_batch() {
    let id = iced::window::Id::unique();
    let mut delete = Surface::new(ordered_dialog(library::delete_confirmation("selected"), id, true, false));
    delete.focus(operation::focusable::focus(DELETE_KEEP.into()));
    delete.focus(crate::workspace::cycle_operation(DELETE_SCOPE, false));
    assert!(matches!(delete.press(Named::Escape, false).as_slice(), [Message::Escape(window, _)] if *window == id));
    assert!(delete.press(Named::Enter, false).is_empty(), "queued Enter must not delete");

    let mut state = Search::default();
    state.rows.push(("selected".into(), "Title".into(), "Preview".into()));
    let view = search(&state, Some((id, true)));
    let mut picker = Surface::new(ordered_dialog(view, id, true, true));
    picker.focus(operation::focusable::focus("recent-search".into()));
    picker.focus(operation::focusable::focus_next());
    assert!(matches!(picker.event(&Event::Window(iced::window::Event::Unfocused), &mut clipboard::Null).as_slice(),
        [Message::Close(window)] if *window == id));
    assert!(picker.press(Named::Enter, false).is_empty(), "a closed picker must not commit");
}

/// Tab through the actual detail controls and copy the complete expected value into an in-process clipboard.
pub(crate) fn check_selectable_text(view: Element<'_, Message>, expected: &str, dark: bool) {
    use iced::advanced::renderer::{Headless, Style};
    #[derive(Default)]
    struct LocalClipboard(String);
    impl iced::advanced::Clipboard for LocalClipboard {
        fn read(&self, _: clipboard::Kind) -> Option<String> {
            None
        }
        fn write(&mut self, _: clipboard::Kind, value: String) {
            self.0 = value;
        }
    }
    let mut board = LocalClipboard::default();
    let mut surface = Surface::at_size(view, Size::new(380., 640.));
    surface.event(
        &Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        )),
        &mut board,
    );
    let theme = crate::workspace::theme(dark);
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    surface.view.as_widget().draw(
        &surface.tree,
        &mut renderer,
        &theme,
        &Style::default(),
        Layout::new(&surface.node),
        mouse::Cursor::Unavailable,
        &Rectangle::with_size(surface.node.size()),
    );
    let pixels = renderer.screenshot(Size::new(380, 640), 1., theme.palette().background);
    assert!(pixels.chunks_exact(4).any(|pixel| pixel != &pixels[..4]));
    for _ in 0..12 {
        surface.focus(operation::focusable::focus_next());
        for (letter, code) in [("a", Code::KeyA), ("c", Code::KeyC)] {
            let key = Key::Character(letter.into());
            surface.event(
                &Event::Keyboard(keyboard::Event::KeyPressed {
                    key: key.clone(),
                    modified_key: key,
                    physical_key: Physical::Code(code),
                    modifiers: keyboard::Modifiers::COMMAND,
                    text: None,
                    location: keyboard::Location::Standard,
                    repeat: false,
                }),
                &mut board,
            );
        }
        if board.0 == expected {
            return;
        }
    }
    panic!("The full expected text could not be selected and copied");
}

// Count controls that accept keyboard focus. A static hint is not focusable, so this
// distinguishes an editable pick list from a read-only value with the same wording.
pub(crate) fn surface_focusable_count(view: Element<'_, Message>) -> usize {
    struct Count(Arc<AtomicUsize>);

    impl Operation for Count {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
            visit(self);
        }

        fn focusable(
            &mut self,
            _: Option<&iced::advanced::widget::Id>,
            _: Rectangle,
            _: &mut dyn iced::advanced::widget::operation::Focusable,
        ) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let mut surface = Surface::at_size(view, Size::new(380., 640.));
    let total = Arc::new(AtomicUsize::new(0));
    let mut count = Count(total.clone());
    surface.view.as_widget_mut().operate(
        &mut surface.tree,
        Layout::new(&surface.node),
        &surface.renderer,
        &mut count,
    );
    total.load(Ordering::Relaxed)
}

// Iced's pick list paints its selected label directly rather than through a text
// widget. Focus it and activate the next choice to prove an editable picker is
// present and to observe the value it would submit.
pub(crate) fn surface_choose_next(view: Element<'_, Message>) -> Vec<Message> {
    let mut surface = Surface::at_size(view, Size::new(380., 640.));
    surface.focus(operation::focusable::focus_next());
    surface.press(Named::ArrowDown, false)
}

// Native widget operations expose the text that actually made it into the laid-out result.
pub(crate) fn surface_words(view: Element<'_, Message>) -> Vec<String> {
    #[derive(Default)]
    struct Words(Vec<String>);
    impl Operation for Words {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
            visit(self);
        }
        fn text(&mut self, _: Option<&iced::advanced::widget::Id>, _: Rectangle, value: &str) {
            self.0.push(value.into());
        }
    }
    let mut surface = Surface::at_size(view, Size::new(380., 640.));
    let mut words = Words::default();
    surface.view.as_widget_mut().operate(
        &mut surface.tree,
        Layout::new(&surface.node),
        &surface.renderer,
        &mut words,
    );
    words.0
}

#[test]
fn picker_tab_then_enter_delivers_only_the_explicitly_activated_result() {
    let mut search_state = Search::default();
    search_state
        .rows
        .push(("file-4".into(), "Title".into(), "Preview".into()));
    let picker = iced::window::Id::unique();
    let mut surface = Surface::new(search(&search_state, Some((picker, false))));
    surface.focus(operation::focusable::focus("recent-search".into()));
    surface.focus(operation::focusable::focus_next()); // Result.
    assert!(surface.press(Named::Enter, true).is_empty());
    assert!(
        matches!(surface.press(Named::Enter, false).as_slice(), [Message::Recent(Some(window), id)] if *window == picker && id == "file-4")
    );
}

#[test]
fn session_result_opens_its_exact_queue_id_only_on_activation() {
    let rows = vec![
        ("take-private".to_owned(), "Same title".to_owned()),
        ("joined-take-next".to_owned(), "Same title".to_owned()),
    ];
    let mut surface = Surface::new(session_results(&rows, &[]));
    for (expected, _) in &rows {
        surface.focus(operation::focusable::focus_next());
        assert!(surface.press(Named::Enter, true).is_empty());
        assert!(
            matches!(surface.press(Named::Enter, false).as_slice(), [Message::OpenQueued(id)] if id == expected)
        );
    }
}

#[test]
fn narrow_history_renders_recordings_and_filter_on_both_blue_harmony_surfaces() {
    use iced::advanced::renderer::{Headless, Style};
    let mut state = Search::default();
    state.rows.push((
        "file-8".into(),
        "Field recording.wav".into(),
        "Audio only · no retained text".into(),
    ));
    let mut surface = Surface::at_size(search(&state, None), Size::new(340., 540.));
    // Iced sets a button's active/disabled paint state on RedrawRequested, before drawing the frame on a real window.
    surface.view.as_widget_mut().update(
        &mut surface.tree,
        &Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        )),
        Layout::new(&surface.node),
        mouse::Cursor::Unavailable,
        &surface.renderer,
        &mut clipboard::Null,
        &mut Shell::new(&mut Vec::new()),
        &Rectangle::with_size(surface.node.size()),
    );
    for dark in [false, true] {
        let theme = crate::workspace::theme(dark);
        let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        surface.view.as_widget().draw(
            &surface.tree,
            &mut renderer,
            &theme,
            &Style::default(),
            Layout::new(&surface.node),
            mouse::Cursor::Unavailable,
            &Rectangle::with_size(surface.node.size()),
        );
        let pixels = renderer.screenshot(Size::new(340, 540), 1., theme.palette().background);
        let count = |target: [u8; 4]| {
            pixels
                .chunks_exact(4)
                .filter(|pixel| pixel[..3] == target[..3])
                .count()
        };
        assert!(
            count(theme.extended_palette().secondary.base.color.into_rgba8()) > 4_000,
            "Missing recording panel; dark={dark}"
        );
        assert!(
            count(theme.palette().primary.into_rgba8()) > 200,
            "Missing active filter; dark={dark}"
        );
    }
}

#[test]
fn history_and_picker_can_focus_the_first_new_match_by_id_without_delivering_it() {
    for (picker, target) in [
        (false, "history-first-older"),
        (true, "recents-first-older"),
    ] {
        let mut state = Search::default();
        state.rows = (0..4)
            .map(|n| {
                (
                    format!("file-{n}"),
                    "Same title".into(),
                    "Same preview".into(),
                )
            })
            .collect();
        state.first_older = Some(2);
        let window = picker.then(iced::window::Id::unique);
        let mut surface = Surface::new(search(&state, window.map(|id| (id, false))));
        surface.focus(operation::focusable::focus(target.into()));
        assert!(matches!(
            surface.press(Named::Enter, false).as_slice(),
            [Message::Recent(surface, id)] if *surface == window && id == "file-2"
        ));
    }
}

#[test]
fn picker_close_button_targets_only_its_own_window() {
    let state = Search::default();
    let id = iced::window::Id::unique();
    let mut surface = Surface::new(search(&state, Some((id, false))));
    surface.focus(operation::focusable::focus("recents-close".into()));
    assert!(matches!(surface.press(Named::Enter, false).as_slice(), [Message::Close(closed)] if *closed == id));
}

#[test]
fn picker_offers_the_older_arrow_for_loaded_rows_below_the_viewport() {
    let mut state = Search::default();
    state.rows = (0..8)
        .map(|n| (format!("file-{n}"), "Title".into(), "Preview".into()))
        .collect();
    assert!(!state.has_more);
    let popup = Some((iced::window::Id::unique(), false));
    assert!(surface_words(search(&state, popup)).iter().any(|word| word == "↓"));
    let mut surface = Surface::new(search(&state, popup));
    let mut advance = super::library::advance_recents_operation();
    surface.view.as_widget_mut().operate(
        &mut surface.tree,
        Layout::new(&surface.node),
        &surface.renderer,
        &mut operation::black_box(&mut advance),
    );
    assert!(matches!(advance.finish(), operation::Outcome::Some(Some(false))));
}

#[test]
fn tabbing_to_an_older_match_reveals_it_above_the_bottom_of_the_picker() {
    use iced::advanced::widget::{
        Id,
        operation::{Focusable, Scrollable},
    };
    #[derive(Default)]
    struct Position {
        list: Option<Rectangle>,
        selected: Option<Rectangle>,
        offset: f32,
    }
    impl Operation for Position {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
            visit(self);
        }
        fn scrollable(
            &mut self,
            _: Option<&Id>,
            bounds: Rectangle,
            _: Rectangle,
            offset: iced::Vector,
            _: &mut dyn Scrollable,
        ) {
            self.list = Some(bounds);
            self.offset = offset.y;
        }
        fn focusable(&mut self, _: Option<&Id>, bounds: Rectangle, focus: &mut dyn Focusable) {
            if focus.is_focused() {
                self.selected = Some(bounds);
            }
        }
    }
    let mut state = Search::default();
    state.rows = (0..30)
        .map(|n| (format!("file-{n}"), format!("File {n}"), "Preview".into()))
        .collect();
    state.first_older = Some(29);
    let mut picker = Surface::new(search(&state, Some((iced::window::Id::unique(), false))));
    picker.focus(operation::focusable::focus("recents-first-older".into()));
    picker.focus(crate::workspace::reveal_operation());
    let mut position = Position::default();
    picker.view.as_widget_mut().operate(
        &mut picker.tree,
        Layout::new(&picker.node),
        &picker.renderer,
        &mut position,
    );
    let list = position.list.unwrap();
    let chosen = position.selected.unwrap();
    assert!(position.offset > 0.);
    let top = chosen.y - position.offset;
    assert!(top >= list.y && top + chosen.height <= list.y + list.height + 0.5);
}

#[test]
fn recovery_words_are_selectable_without_an_audio_save_action() {
    let take = Recovery {
        id: "words-only".into(),
        info: "Audio duration and journal text could not be verified.".into(),
        text: "First committed line.\nSecond committed line.".into(),
        ..Default::default()
    };
    for dark in [false, true] {
        check_selectable_text(recovery_panel(&take), &take.text, dark);
    }
    let mut surface = Surface::new(recovery_panel(&take));
    let mut copied = false;
    for _ in 0..8 {
        surface.focus(operation::focusable::focus_next());
        for action in surface.press(Named::Enter, false) {
            assert!(!matches!(action, Message::ExportAudio(_) | Message::RecoveryTranscribe(_)));
            copied |= matches!(action, Message::CopyText(text) if text == take.text);
        }
    }
    assert!(copied);
}

#[test]
fn recovery_skips_disabled_actions_and_requires_a_separate_discard_confirmation() {
    let mut take = Recovery {
        id: "take-8".into(),
        text: "Committed".into(),
        can_export: true,
        speech_setup: Some(RecordingSetup::ChooseModel),
        ..Default::default()
    };
    let mut surface = Surface::new(recovery_panel(&take));
    assert!(surface.press(Named::Enter, false).is_empty());
    surface.focus(operation::focusable::focus_next());
    surface.focus(operation::focusable::focus_next());
    assert!(
        matches!(surface.press(Named::Space, false).as_slice(), [Message::CopyText(t)] if t == "Committed")
    );
    surface.focus(operation::focusable::focus_next());
    assert!(matches!(
        surface.press(Named::Enter, false).as_slice(),
        [Message::Workspace(Action::SettingsSection("Models", super::RECOVERY_SETTINGS_ID))]
    ));
    for _ in 0..3 {
        surface.focus(operation::focusable::focus_next());
    }
    assert!(
        matches!(surface.press(Named::Enter, false).as_slice(), [Message::RecoveryConfirm(id)] if id == "take-8")
    );
    drop(surface);

    take.confirming = Some(take.id.clone());
    let mut confirm = Surface::new(recovery_panel(&take));
    confirm.focus(operation::focusable::focus(RECOVERY_KEEP_ID.into()));
    assert!(confirm.press(Named::Enter, true).is_empty());
    assert!(matches!(
        confirm.press(Named::Enter, false).as_slice(),
        [Message::RecoveryKeep]
    ));
    confirm.focus(operation::focusable::focus_next());
    assert!(
        matches!(confirm.press(Named::Space, false).as_slice(), [Message::RecoveryDiscard(id)] if id == "take-8")
    );
    confirm.focus(operation::focusable::focus_previous());
    assert!(matches!(
        confirm.press(Named::Space, false).as_slice(),
        [Message::RecoveryKeep]
    ));
}

#[test]
fn recovery_routes_engine_failure_to_engine_setup_without_requesting_transcription() {
    let take = Recovery {
        id: "take-8".into(),
        can_export: true,
        speech_setup: Some(utterlane_controller::service::RecordingSetup::EngineUnavailable),
        ..Default::default()
    };
    let mut surface = Surface::new(recovery_panel(&take));
    surface.focus(operation::focusable::focus_next());
    assert!(matches!(
        surface.press(Named::Enter, false).as_slice(),
        [Message::Workspace(Action::SettingsSection("Engine", super::RECOVERY_SETTINGS_ID))]
    ));
    surface.focus(operation::focusable::focus_next());
    assert!(matches!(
        surface.press(Named::Enter, false).as_slice(),
        [Message::ExportAudio(id)] if id == "take-8"
    ));
}

#[test]
fn retry_audio_export_is_reachable_only_for_the_idle_take() {
    let mut take = Recovery {
        id: "take-8".into(),
        can_export: true,
        export_outcome: Some(Err("Could not export audio to occupied.wav".into())),
        ..Default::default()
    };
    let mut idle = Surface::new(recovery_panel(&take));
    idle.focus(operation::focusable::focus_next());
    assert!(matches!(idle.press(Named::Enter, false).as_slice(), [Message::ExportAudio(id)] if id == "take-8"));
    drop(idle);
    take.busy = true;
    let mut busy = Surface::new(recovery_panel(&take));
    assert!(busy.press(Named::Enter, false).is_empty());
    busy.focus(operation::focusable::focus_next());
    assert!(busy.press(Named::Enter, false).is_empty());
}

#[test]
fn overlap_keyboard_choices_keep_the_original_pair_and_intent() {
    let mut surface = Surface::new(overlap_choice("take-1", "take-2"));
    for append in [true, false] {
        surface.focus(operation::focusable::focus_next());
        assert!(
            matches!(surface.press(Named::Enter, false).as_slice(), [Message::ChooseOverlap {earlier, later, append: choice}] if earlier == "take-1" && later == "take-2" && *choice == append)
        );
    }
}

#[test]
fn focused_primary_has_a_visible_ring_in_both_blue_harmony_themes() {
    use iced::advanced::renderer::{Headless, Style};
    for dark in [false, true] {
        let theme = crate::workspace::theme(dark);
        let mut surface = Surface::new(command("Keep", Message::RecoveryKeep));
        let render = |surface: &Surface<'_>| {
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            surface.view.as_widget().draw(
                &surface.tree,
                &mut renderer,
                &theme,
                &Style::default(),
                Layout::new(&surface.node),
                mouse::Cursor::Unavailable,
                &Rectangle::with_size(surface.node.size()),
            );
            renderer.screenshot(Size::new(120, 48), 1., theme.palette().background)
        };
        let idle = render(&surface);
        surface.focus(operation::focusable::focus_next());
        let focused = render(&surface);
        let changed = idle
            .chunks_exact(4)
            .zip(focused.chunks_exact(4))
            .filter(|(a, b)| (0..3).any(|i| a[i].abs_diff(b[i]) >= 64))
            .count();
        assert!(
            changed >= 30,
            "Focus did not produce a distinguishable ring: dark={dark}, pixels={changed}"
        );
    }
}

#[test]
fn appearance_progress_style_picker_changes_with_arrow_keys_and_persists() {
    use crate::preferences::{self, Section};
    use crate::progress::ProgressBarStyle;
    let dir = tempfile::tempdir().unwrap();
    let mut preferences = preferences::Preferences::load(dir.path()).unwrap();
    preferences.show(Section::Appearance);
    let messages = {
        let mut surface = Surface::at_size(
            preferences.view().map(Message::Preferences),
            Size::new(800., 600.),
        );
        surface.focus(operation::scope(
            iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
            operation::focusable::focus(preferences::PROGRESS_BAR_STYLE_PICKER_ID.into()),
        ));
        surface.press(Named::ArrowRight, false)
    };
    assert!(
        matches!(
            messages.as_slice(),
            [Message::Preferences(preferences::Message::ProgressBarStyle(
                ProgressBarStyle::Simplified
            ))]
        ),
        "{messages:?}"
    );
    let Message::Preferences(message) = messages.into_iter().next().unwrap() else {
        unreachable!()
    };
    assert!(matches!(
        preferences.update(message, dir.path()).unwrap(),
        preferences::Effect::None
    ));
    assert_eq!(preferences.progress_bar_style(), ProgressBarStyle::Simplified);
    assert_eq!(
        preferences::Preferences::load(dir.path())
            .unwrap()
            .progress_bar_style(),
        ProgressBarStyle::Simplified
    );

    let mut themed = preferences::Preferences::load(dir.path()).unwrap();
    themed.show(Section::Appearance);
    let mut theme_surface = Surface::at_size(
        themed.view().map(Message::Preferences),
        Size::new(800., 600.),
    );
    theme_surface.focus(operation::scope(
        iced::advanced::widget::Id::from(preferences::SETTINGS_FOCUS_SCOPE),
        operation::focusable::focus(preferences::THEME_PICKER_ID.into()),
    ));
    assert!(matches!(
        theme_surface.press(Named::ArrowRight, false).as_slice(),
        [Message::Preferences(preferences::Message::Theme(
            preferences::ThemeChoice::Light
        ))]
    ));
}
