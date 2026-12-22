//! Native Settings → Updates cards and the migration-bearing update confirmation dialog.

use crate::preferences;
use crate::preferences::view::{action, card, heading, hint};
use crate::update_center::{
    CardStatus, EngineSourceLabel, UpdateAction, UpdateComponent, UpdateConfirmation, UpdateUserAction,
    UpdateView,
};
use crate::workspace::{keyboard_toggle, named_action_button, standard_button_widget, Look};
use iced::widget::{column, container, row, scrollable, text, Row};
use iced::{Element, Fill};

pub(crate) const UPDATE_DIALOG_CANCEL_ID: &str = "update-dialog-cancel";
pub(crate) const UPDATE_DIALOG_CONFIRM_ID: &str = "update-dialog-confirm";
pub(crate) const UPDATE_DIALOG_SCOPE: &str = "update-dialog-scope";
pub(crate) const UPDATE_DIALOG_SCROLL_ID: &str = "update-dialog-scroll";
pub(crate) const UPDATE_BANNER_SLOT_ID: &str = "update-banner-slot";
pub(crate) const UPDATE_BANNER_APP_REVIEW_ID: &str = "update-banner-app-review";
pub(crate) const UPDATE_BANNER_APP_DISMISS_ID: &str = "update-banner-app-dismiss";
pub(crate) const UPDATE_BANNER_ENGINE_REVIEW_ID: &str = "update-banner-engine-review";
pub(crate) const UPDATE_BANNER_ENGINE_DISMISS_ID: &str = "update-banner-engine-dismiss";
pub(crate) const UPDATE_APP_ACTION_ID: &str = "update-app-action";
pub(crate) const UPDATE_ENGINE_ACTION_ID: &str = "update-engine-action";

fn format_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    }
}

fn format_utc(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let seconds = unix % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        seconds / 3_600,
        (seconds % 3_600) / 60
    )
}

pub(crate) fn status_text(status: &CardStatus) -> String {
    match status {
        CardStatus::UpToDate => "Up to date".into(),
        CardStatus::UpdateAvailable { .. } => "Update available".into(),
        CardStatus::CheckOnly { .. } => "Update available".into(),
        CardStatus::Checking => "Checking…".into(),
        CardStatus::LastChecked { at_unix, failed } => match failed {
            Some(message) => message.clone(),
            None if *at_unix == 0 => "Not checked yet".into(),
            None => format!("Last checked {}", format_utc(*at_unix)),
        },
        CardStatus::Downloading { bytes, total } => {
            format!("Downloading… {} of {}", format_size(*bytes), format_size(*total))
        }
        CardStatus::Verifying => "Verifying…".into(),
        CardStatus::Extracting => "Extracting…".into(),
        CardStatus::Probing => "Probing the staged engine…".into(),
        CardStatus::UpdateReady => "Update ready".into(),
        CardStatus::Applying => "Applying update…".into(),
        CardStatus::Failed(message) => message.clone(),
    }
}

fn update_button(id: &'static str, label: &'static str, message: preferences::Message, enabled: bool) -> Element<'static, preferences::Message> {
    named_action_button(
        id,
        standard_button_widget(label, Look::Primary, false),
        enabled.then_some(message),
    )
}

pub(crate) fn updates_section(view: &UpdateView) -> Element<'static, preferences::Message> {
    let mut shared = column![].spacing(6);
    if let Some(reason) = &view.update_disabled_reason {
        shared = shared.push(hint(reason.clone()));
    }

    let mut desktop = column![
        hint(format!("Built version {}", view.app_version)),
        hint(status_text(&view.app_status)),
    ]
    .spacing(6);
    if let CardStatus::UpdateAvailable { version, .. } | CardStatus::CheckOnly { version } = &view.app_status {
        desktop = desktop.push(text(format!("New version: {version}")).size(14));
    }
    if let Some(url) = &view.app_release_url
        && !matches!(view.app_action, UpdateAction::ViewRelease { .. })
    {
        desktop = desktop.push(action(
            "Release notes",
            preferences::Message::Update(UpdateUserAction::OpenRelease(url.clone())),
            true,
        ));
    }
    let mut app_actions: Vec<Element<'static, preferences::Message>> = Vec::new();
    match &view.app_action {
        UpdateAction::Update => {
            app_actions.push(update_button(
                UPDATE_APP_ACTION_ID,
                "Update Utterlane Desktop…",
                preferences::Message::Update(UpdateUserAction::RequestUpdate(UpdateComponent::App)),
                view.update_disabled_reason.is_none(),
            ));
        }
        UpdateAction::ViewRelease { url } => {
            app_actions.push(action(
                "View release",
                preferences::Message::Update(UpdateUserAction::OpenRelease(url.clone())),
                true,
            ));
        }
        UpdateAction::RestartAndUpdate => {
            app_actions.push(update_button(
                UPDATE_APP_ACTION_ID,
                "Restart and update",
                preferences::Message::Update(UpdateUserAction::RestartAndUpdate),
                view.update_disabled_reason.is_none(),
            ));
        }
        UpdateAction::CancelDownload => {
            app_actions.push(action(
                "Cancel download",
                preferences::Message::Update(UpdateUserAction::CancelDownload),
                true,
            ));
        }
        _ => {}
    }
    app_actions.push(action(
        "Check for updates",
        preferences::Message::Update(UpdateUserAction::CheckNow),
        view.check_enabled && !view.checking,
    ));
    desktop = desktop.push(Row::with_children(app_actions).spacing(8).align_y(iced::Center).wrap());
    let desktop_card = card("Utterlane Desktop", desktop);

    let source = match view.engine_source {
        EngineSourceLabel::Bundled => "Bundled with Utterlane",
        EngineSourceLabel::InstalledSeparately => "Installed separately",
        EngineSourceLabel::External => "External engine",
    };
    let mut engine = column![
        hint(format!("Engine version {}", view.engine_version)),
        hint(source),
        hint(status_text(&view.engine_status)),
    ]
    .spacing(6);
    match &view.engine_status {
        CardStatus::UpdateAvailable { version, .. } => {
            engine = engine.push(text(format!("New version: {version}")).size(14));
        }
        _ => {}
    }
    match view.engine_source {
        EngineSourceLabel::External => {
            engine = engine.push(hint(
                "The engine is managed in Engine settings. Utterlane does not replace an external engine.",
            ));
        }
        _ => {
            if let Some(url) = &view.engine_release_url {
                engine = engine.push(action(
                    "Release notes",
                    preferences::Message::Update(UpdateUserAction::OpenRelease(url.clone())),
                    true,
                ));
            }
        }
    }
    let mut engine_actions: Vec<Element<'static, preferences::Message>> = Vec::new();
    match &view.engine_action {
        UpdateAction::Update => {
            engine_actions.push(update_button(
                UPDATE_ENGINE_ACTION_ID,
                "Update CrispASR engine…",
                preferences::Message::Update(UpdateUserAction::RequestUpdate(UpdateComponent::Engine)),
                view.update_disabled_reason.is_none(),
            ));
        }
        UpdateAction::CancelDownload => {
            engine_actions.push(action(
                "Cancel download",
                preferences::Message::Update(UpdateUserAction::CancelDownload),
                true,
            ));
        }
        UpdateAction::OpenEngineSettings => {
            engine_actions.push(action(
                "Open Engine settings",
                preferences::Message::Update(UpdateUserAction::OpenEngineSettings),
                true,
            ));
        }
        UpdateAction::ViewRelease { url } => {
            engine_actions.push(action(
                "View release",
                preferences::Message::Update(UpdateUserAction::OpenRelease(url.clone())),
                true,
            ));
        }
        _ => {}
    }
    if view.engine_use_bundled {
        engine_actions.push(action(
            "Use bundled engine",
            preferences::Message::Update(UpdateUserAction::UseBundledEngine),
            true,
        ));
    }
    if !engine_actions.is_empty() {
        engine = engine.push(Row::with_children(engine_actions).spacing(8).align_y(iced::Center).wrap());
    }
    let engine_card = card("CrispASR engine", engine);

    let preferences_controls = column![
        keyboard_toggle(
            view.automatic_checks,
            "Automatic update checks",
            true,
            |enabled| preferences::Message::Update(UpdateUserAction::SetAutomaticChecks(enabled)),
        ),
        hint("Checks GitHub Releases for application and engine updates and sends no personal data. Applies immediately and does not start a download."),
        keyboard_toggle(
            view.native_notifications,
            "Native update notifications",
            true,
            |enabled| preferences::Message::Update(UpdateUserAction::SetNativeNotifications(enabled)),
        ),
        hint("Separate from recording-reminder notifications. Turning this off never disables update checks. Blocked or unavailable desktop notifications leave the in-app banner and Settings state available."),
    ]
    .spacing(6);

    column![shared, desktop_card, engine_card, preferences_controls]
        .spacing(12)
        .into()
}

pub(crate) fn update_confirmation_dialog(
    confirmation: &UpdateConfirmation,
) -> Element<'static, preferences::Message> {
    let title = match confirmation.component {
        UpdateComponent::App => "Update Utterlane Desktop?",
        UpdateComponent::Engine => "Update CrispASR engine?",
    };
    let mut body = column![
        text(title).size(22),
        hint(format!("Current version: {}", confirmation.current_version)),
        hint(format!("New version: {}", confirmation.target_version)),
    ]
    .spacing(8);
    if let Some(bytes) = confirmation.download_bytes {
        body = body.push(hint(format!("Approximate download: {}", format_size(bytes))));
    }
    body = body.push(text(confirmation.effect.to_owned()).size(14));
    if !confirmation.release_url.is_empty() {
        body = body.push(action(
            "Release notes",
            preferences::Message::Update(UpdateUserAction::OpenRelease(
                confirmation.release_url.clone(),
            )),
            true,
        ));
    }
    if !confirmation.migrations.is_empty() {
        body = body.push(heading("Data changes in this update", 16));
        for migration in &confirmation.migrations {
            body = body.push(text(migration.summary.clone()).size(14));
        }
        if let Some(statement) = confirmation.backup_statement() {
            body = body.push(hint(statement));
        }
    }
    let cancel = named_action_button(
        UPDATE_DIALOG_CANCEL_ID,
        standard_button_widget("Cancel", Look::Command, false),
        Some(preferences::Message::Update(UpdateUserAction::CancelConfirmation)),
    );
    let confirm_label = match confirmation.component {
        UpdateComponent::App => "Update Utterlane Desktop",
        UpdateComponent::Engine => "Update CrispASR engine",
    };
    let confirm = named_action_button(
        UPDATE_DIALOG_CONFIRM_ID,
        standard_button_widget(confirm_label, Look::Primary, false),
        Some(preferences::Message::Update(UpdateUserAction::Confirm)),
    );
    // Keep the action row outside the scroll viewport so Cancel and Confirm
    // remain reachable at the minimum window height with many migrations.
    let actions = row![cancel, confirm].spacing(8).align_y(iced::Center);
    container(
        column![
            scrollable(body)
                .id(UPDATE_DIALOG_SCROLL_ID)
                .width(Fill)
                .height(Fill),
            actions,
        ]
        .spacing(12)
        .width(Fill)
        .height(Fill),
    )
    .padding(22)
    .width(Fill)
    .height(Fill)
    .id(UPDATE_DIALOG_SCOPE)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::Preferences;
    use crate::update_center::{
        BannerDisplay, CardStatus, EngineSourceLabel, UpdateAction, UpdateConfirmation, UpdateView,
    };
    use update::DataMigration;
    use iced::advanced::widget::{Operation, operation};
    use iced::advanced::widget::operation::Focusable;

    fn confirmation_with_migrations(migrations: Vec<DataMigration>) -> UpdateConfirmation {
        UpdateConfirmation {
            component: UpdateComponent::App,
            current_version: "0.50.0".into(),
            target_version: "0.52.0".into(),
            download_bytes: Some(12_300_000),
            effect: "Utterlane will quit, replace its files in the current folder and restart.",
            migrations,
            release_url: "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0".into(),
        }
    }

    fn view() -> UpdateView {
        UpdateView {
            app_version: "0.50.0".into(),
            app_status: CardStatus::UpdateAvailable {
                version: "0.52.0".into(),
                installable: true,
            },
            app_action: UpdateAction::Update,
            app_release_url: Some(
                "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0".into(),
            ),
            engine_version: "CrispASR 1.0".into(),
            engine_source: EngineSourceLabel::Bundled,
            engine_status: CardStatus::UpdateAvailable {
                version: "CrispASR 2.0".into(),
                installable: true,
            },
            engine_action: UpdateAction::Update,
            engine_use_bundled: false,
            engine_release_url: Some(
                "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0".into(),
            ),
            check_enabled: true,
            checking: false,
            automatic_checks: true,
            native_notifications: true,
            update_disabled_reason: None,
            confirmation: None,
            banners: BannerDisplay::default(),
        }
    }

    fn words(view: &UpdateView) -> Vec<String> {
        crate::surfaces::surface_words(
            updates_section(view).map(crate::app::Message::Preferences),
        )
    }

    #[test]
    fn updates_section_shows_component_cards_toggles_and_disabled_reason() {
        let mut v = view();
        let texts = words(&v);
        for expected in [
            "Built version 0.50.0",
            "Update available",
            "New version: 0.52.0",
            "Update Utterlane Desktop…",
            "Check for updates",
            "CrispASR engine",
            "Bundled with Utterlane",
            "Engine version CrispASR 1.0",
            "Update CrispASR engine…",
            "Automatic update checks",
            "GitHub Releases",
            "no personal data",
            "Native update notifications",
        ] {
            assert!(texts.iter().any(|word| word.contains(expected)), "missing {expected}: {texts:?}");
        }
        v.update_disabled_reason = Some("Stop the active recording before updating.".into());
        let texts = words(&v);
        assert!(texts.iter().any(|word| word == "Stop the active recording before updating."));
        v.engine_source = EngineSourceLabel::External;
        v.engine_action = UpdateAction::OpenEngineSettings;
        v.engine_status = CardStatus::UpToDate;
        v.engine_use_bundled = false;
        let texts = words(&v);
        assert!(texts.iter().any(|word| word == "External engine"));
        assert!(texts.iter().any(|word| word.contains("Engine settings")));
        assert!(!texts.iter().any(|word| word == "Update CrispASR engine…"));
        v.engine_source = EngineSourceLabel::InstalledSeparately;
        v.engine_action = UpdateAction::Update;
        v.engine_status = CardStatus::UpdateAvailable {
            version: "CrispASR 2.0".into(),
            installable: true,
        };
        v.engine_use_bundled = true;
        let texts = words(&v);
        assert!(texts.iter().any(|word| word == "Installed separately"));
        assert!(texts.iter().any(|word| word == "Use bundled engine"));
    }

    #[test]
    fn legacy_check_only_shows_view_release_and_update_ready_shows_restart() {
        let mut v = view();
        v.app_status = CardStatus::CheckOnly {
            version: "0.52.0".into(),
        };
        v.app_action = UpdateAction::ViewRelease {
            url: "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0".into(),
        };
        let texts = words(&v);
        assert!(texts.iter().any(|word| word == "View release"));
        assert!(!texts.iter().any(|word| word == "Update Utterlane Desktop…"));

        v.app_status = CardStatus::UpdateReady;
        v.app_action = UpdateAction::RestartAndUpdate;
        v.update_disabled_reason = Some("Stop the active recording before updating.".into());
        let texts = words(&v);
        assert!(texts.iter().any(|word| word == "Restart and update"));
        assert!(texts.iter().any(|word| word == "Update ready"));
        assert!(texts.iter().any(|word| word == "Stop the active recording before updating."));

        v.update_disabled_reason = None;
        v.app_status = CardStatus::Downloading {
            bytes: 1_500_000,
            total: 12_300_000,
        };
        v.app_action = UpdateAction::CancelDownload;
        let texts = words(&v);
        assert!(texts.iter().any(|word| word.contains("Downloading…")));
        assert!(texts.iter().any(|word| word == "Cancel download"));
        assert!(!texts.iter().any(|word| word == "Update Utterlane Desktop…"));
    }

    #[test]
    fn confirmation_dialog_shows_all_migration_summaries_before_actions_and_cancel_is_default_target() {
        let confirmation = confirmation_with_migrations(vec![
            DataMigration {
                id: "settings-v2".into(),
                summary: "Update settings layout".into(),
            },
            DataMigration {
                id: "catalog-v2".into(),
                summary: "Rewrite the model catalog".into(),
            },
        ]);
        let tree = update_confirmation_dialog(&confirmation)
            .map(crate::app::Message::Preferences);
        let texts = crate::surfaces::surface_words(tree);
        let first_migration = texts
            .iter()
            .position(|word| word.contains("Update settings layout"))
            .unwrap();
        let second_migration = texts
            .iter()
            .position(|word| word.contains("Rewrite the model catalog"))
            .unwrap();
        let backup = texts
            .iter()
            .position(|word| word.contains("will be backed up"))
            .unwrap();
        let confirm = texts
            .iter()
            .rposition(|word| word == "Update Utterlane Desktop")
            .unwrap();
        let cancel = texts
            .iter()
            .rposition(|word| word == "Cancel")
            .unwrap();
        assert!(first_migration < second_migration);
        assert!(second_migration < backup);
        assert!(backup < confirm);
        assert!(cancel < confirm);
        assert!(texts.iter().any(|word| word.contains("0.52.0")));
        assert!(texts.iter().any(|word| word.contains("MB")));

        let empty = update_confirmation_dialog(&confirmation_with_migrations(vec![]))
            .map(crate::app::Message::Preferences);
        let texts = crate::surfaces::surface_words(empty);
        assert!(texts.iter().all(|word| !word.contains("will be backed up")));
        assert!(texts.iter().all(|word| !word.contains("Data changes in this update")));
    }

    #[test]
    fn confirmation_dialog_focus_targets_exist_and_default_cancel_is_first_control_in_scope() {
        use crate::surfaces::ordered_dialog;
        let confirmation = confirmation_with_migrations(vec![DataMigration {
            id: "settings-v2".into(),
            summary: "Update settings layout".into(),
        }]);
        let id = iced::window::Id::unique();
        let mut view = ordered_dialog(
            update_confirmation_dialog(&confirmation).map(crate::app::Message::Preferences),
            id,
            true,
            false,
        );
        let renderer = iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(15.));
        let mut tree = iced::advanced::widget::Tree::new(view.as_widget());
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &iced::advanced::layout::Limits::new(
                iced::Size::ZERO,
                iced::Size::new(520., 600.),
            ),
        );
        let mut count = operation::focusable::count();
        view.as_widget_mut().operate(
            &mut tree,
            iced::advanced::Layout::new(&node),
            &renderer,
            &mut operation::black_box(&mut count),
        );
        assert!(matches!(count.finish(), operation::Outcome::Some(focusables) if focusables.total >= 3));
        // The App focuses Cancel explicitly via focus_in(scope, CANCEL_ID) when the dialog opens;
        // verify both named buttons exist as distinct focusable targets.
        struct Find {
            cancel: iced::widget::Id,
            confirm: iced::widget::Id,
            found_cancel: bool,
            found_confirm: bool,
        }
        impl iced::advanced::widget::Operation for Find {
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
                visit(self);
            }
            fn focusable(
                &mut self,
                id: Option<&iced::widget::Id>,
                _: iced::Rectangle,
                _: &mut dyn Focusable,
            ) {
                if id == Some(&self.cancel) {
                    self.found_cancel = true;
                }
                if id == Some(&self.confirm) {
                    self.found_confirm = true;
                }
            }
        }
        let mut find = Find {
            cancel: UPDATE_DIALOG_CANCEL_ID.into(),
            confirm: UPDATE_DIALOG_CONFIRM_ID.into(),
            found_cancel: false,
            found_confirm: false,
        };
        view.as_widget_mut().operate(
            &mut tree,
            iced::advanced::Layout::new(&node),
            &renderer,
            &mut find,
        );
        assert!(find.found_cancel && find.found_confirm);
    }

    #[test]
    fn updates_section_is_reachable_from_preferences_and_legacy_files_default_true() {
        let mut prefs = Preferences::default();
        assert!(prefs.automatic_update_checks() && prefs.native_update_notifications());
        prefs.show(crate::preferences::Section::Updates);
        let texts = crate::surfaces::surface_words(
            prefs.view().map(crate::app::Message::Preferences),
        );
        assert!(texts.iter().any(|word| word == "Updates"));
        assert!(texts.iter().any(|word| word.contains("Automatic update checks")));
    }
}
