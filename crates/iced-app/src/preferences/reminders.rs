//! One session's reminder presentation. The controller owns elapsed time and emits only completed live-recording hours.
use super::{
    Effect, Message, Preferences,
    view::{action, card, hint},
};
use iced::{
    Element,
    widget::{column, row},
};
use platform_actions::reminders::{Command, Outcome, Reminder};
use std::{io, path::Path};

const IN_APP_TEST: &str = "In-app test reminder: this is a test of the hourly recording reminder.";

#[derive(Debug, Clone)]
pub enum ReminderAction {
    Allow,
    SystemSettings,
    InAppOnly,
    Test,
    DismissTest,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn local_opt_in_is_separate_from_os_permission_and_an_idle_test_never_starts_a_take() {
        let dir = tempdir().unwrap();
        let mut prefs = Preferences::default();
        assert!(matches!(
            prefs
                .reminder_action(ReminderAction::Test, dir.path())
                .unwrap(),
            Effect::None
        ));
        assert!(prefs.reminders.test.unwrap().contains("In-app test"));
        assert!(prefs.recording_reminder(1).is_none());
        let Effect::Notify(id, Command::RequestPermission) = prefs
            .reminder_action(ReminderAction::Allow, dir.path())
            .unwrap()
        else {
            panic!("expected explicit permission request")
        };
        assert!(prefs.reminders.permission.is_none());
        assert!(
            Preferences::load(dir.path())
                .unwrap()
                .saved
                .unwrap()
                .desktop_reminders
        );
        prefs.reminder_result(id, Outcome::Blocked);
        assert_eq!(prefs.reminders.permission, Some(Outcome::Blocked));
        let Effect::Notify(id, Command::Show(Reminder::Test)) = prefs
            .reminder_action(ReminderAction::Test, dir.path())
            .unwrap()
        else {
            panic!("expected desktop test")
        };
        prefs.reminder_result(id, Outcome::Unavailable);
        assert!(prefs.reminders.test.unwrap().contains("In-app test"));
        prefs
            .reminder_action(ReminderAction::DismissTest, dir.path())
            .unwrap();
        assert!(prefs.reminders.test.is_none());
        prefs
            .reminder_action(ReminderAction::InAppOnly, dir.path())
            .unwrap();
        assert!(
            !Preferences::load(dir.path())
                .unwrap()
                .saved
                .unwrap()
                .desktop_reminders
        );
        assert!(prefs.hourly_reminders());
    }

    #[test]
    fn only_the_current_live_hour_is_reported_and_stop_starts_a_fresh_clock() {
        let dir = tempdir().unwrap();
        let mut prefs = Preferences::default();
        assert!(prefs.recording_reminder(1).is_none());
        prefs.reminder_capture(true);
        assert!(prefs.recording_reminder(0).is_none());
        assert!(matches!(prefs.recording_reminder(1), Some((1, None))));
        prefs.clear_desktop_reminder();
        assert!(prefs.recording_reminder(1).is_none());
        let Effect::Notify(id, Command::RequestPermission) = prefs
            .reminder_action(ReminderAction::Allow, dir.path())
            .unwrap()
        else {
            panic!()
        };
        prefs.reminder_result(id, Outcome::Granted);
        let Some((5, Some(Effect::Notify(ticket, Command::Show(Reminder::Recording(5)))))) =
            prefs.recording_reminder(5)
        else {
            panic!("resume should emit only the current hour")
        };
        assert!(prefs.recording_reminder(3).is_none());
        prefs.reminder_capture(false);
        prefs.clear_desktop_reminder();
        prefs.reminder_result(ticket, Outcome::Submitted);
        assert_eq!(prefs.reminders.permission, Some(Outcome::Granted));
        assert!(prefs.recording_reminder(6).is_none());
        prefs.reminder_capture(true);
        assert!(matches!(
            prefs.recording_reminder(1),
            Some((
                1,
                Some(Effect::Notify(_, Command::Show(Reminder::Recording(1))))
            ))
        ));
        prefs
            .update(Message::HourlyReminders(false), dir.path())
            .unwrap();
        assert!(prefs.recording_reminder(2).is_none());
        assert!(matches!(
            prefs
                .reminder_action(ReminderAction::Test, dir.path())
                .unwrap(),
            Effect::None
        ));
    }

    #[test]
    fn an_unwritable_consent_file_does_not_request_or_stage_desktop_permission() {
        let dir = tempdir().unwrap();
        let mut prefs = Preferences::default();
        std::fs::write(dir.path().join(super::super::storage::FILE), b"invalid").unwrap();
        assert!(
            prefs
                .reminder_action(ReminderAction::Allow, dir.path())
                .is_err()
        );
        assert!(prefs.ui_draft.is_none() && prefs.reminders.pending.is_none());
        prefs.reminder_capture(true);
        assert!(matches!(prefs.recording_reminder(1), Some((1, None))));
    }

    #[test]
    fn hourly_delivery_does_not_consume_a_pending_test_or_claim_it_was_seen() {
        let root = tempdir().unwrap();
        let mut prefs = Preferences::default();
        let Effect::Notify(permission, _) = prefs
            .reminder_action(ReminderAction::Allow, root.path())
            .unwrap()
        else {
            panic!()
        };
        prefs.reminder_result(permission, Outcome::Managed);
        prefs.reminder_capture(true);
        for (hour, outcome) in [
            (1, Outcome::Blocked),
            (2, Outcome::Failed),
            (3, Outcome::Unavailable),
            (4, Outcome::Submitted),
        ] {
            let Effect::Notify(test, Command::Show(Reminder::Test)) = prefs
                .reminder_action(ReminderAction::Test, root.path())
                .unwrap()
            else {
                panic!()
            };
            let Some((_, Some(Effect::Notify(live, _)))) = prefs.recording_reminder(hour) else {
                panic!()
            };
            prefs.reminder_result(test, outcome);
            assert_eq!(
                prefs.test_reminder_banner().is_some(),
                outcome != Outcome::Submitted
            );
            assert!(prefs.reminders.test.is_some());
            prefs.reminder_result(live, outcome);
            assert_eq!(prefs.reminders.permission, Some(outcome));
        }
    }
}

#[derive(Default)]
pub(super) struct Reminders {
    active: bool,
    last_hour: u64,
    sequence: u64,
    pending: Option<(u64, Command)>,
    pending_hour: Option<u64>,
    permission: Option<Outcome>,
    test: Option<&'static str>,
}

impl Reminders {
    fn issue(&mut self, command: Command) -> Effect {
        self.sequence += 1;
        if matches!(&command, Command::Show(Reminder::Recording(_))) {
            self.pending_hour = Some(self.sequence);
        } else {
            self.pending = Some((self.sequence, command.clone()));
        }
        Effect::Notify(self.sequence, command)
    }
}

impl Preferences {
    pub fn reminder_capture(&mut self, active: bool) {
        if self.reminders.active != active {
            self.reminders.active = active;
            self.reminders.last_hour = 0;
        }
    }

    pub fn test_reminder_banner(&self) -> Option<&'static str> {
        self.reminders.test.filter(|text| *text == IN_APP_TEST)
    }

    /// Return the current reminder only once. Do not replay elapsed hours after resume, disable/re-enable, Dismiss, or a stale duplicate from the service.
    pub fn recording_reminder(&mut self, hour: u64) -> Option<(u64, Option<Effect>)> {
        if !self.reminders.active || hour <= self.reminders.last_hour {
            return None;
        }
        self.reminders.last_hour = hour;
        self.hourly_reminders().then(|| {
            let desktop = self.saved.unwrap_or_default().desktop_reminders;
            let effect = desktop.then(|| {
                self.reminders
                    .issue(Command::Show(Reminder::Recording(hour)))
            });
            (hour, effect)
        })
    }

    pub fn reminder_pending(&self) -> bool {
        self.reminders.pending.is_some() || self.reminders.pending_hour.is_some()
    }

    pub fn reminder_result(&mut self, sequence: u64, outcome: Outcome) {
        if self.reminders.pending_hour == Some(sequence) {
            self.reminders.pending_hour = None;
            self.reminders.permission = Some(outcome);
            return;
        }
        let Some((pending, _)) = &self.reminders.pending else {
            return;
        };
        if *pending != sequence {
            return;
        }
        let Some((_, command)) = self.reminders.pending.take() else {
            return;
        };
        self.reminders.permission = Some(outcome);
        if command == Command::Show(Reminder::Test) {
            self.reminders.test = Some(if outcome == Outcome::Submitted {
                "Test submitted to the desktop. Quiet modes may hide it."
            } else {
                IN_APP_TEST
            });
        }
    }

    pub fn clear_desktop_reminder(&mut self) {
        self.reminders.pending_hour = None;
        // Ignore a late result after Stop or Dismiss, without interfering with a concurrent permission request.
        if matches!(&self.reminders.pending, Some((_, Command::Show(_)))) {
            self.reminders.pending = None;
        }
    }

    pub(super) fn reset_reminder_feedback(&mut self) {
        self.reminders.pending_hour = None;
        self.reminders.pending = None;
        self.reminders.test = None;
    }

    fn save_notification_consent(&mut self, enabled: bool, root: &Path) -> io::Result<()> {
        if self.ui_draft.is_some() {
            return Err(io::Error::other(
                "Retry or revert the unsaved preference before changing desktop notifications.",
            ));
        }
        let mut settings = self.saved.unwrap_or_default();
        if settings.desktop_reminders != enabled {
            settings.desktop_reminders = enabled;
            // Preserve other drafts and avoid retrying a failed authorization as a side effect of an unrelated Settings edit.
            let warning = settings.save(root, self.saved)?;
            self.saved = Some(settings);
            self.report_sync_warning(warning);
        }
        Ok(())
    }

    pub(super) fn reminder_action(
        &mut self,
        action: ReminderAction,
        root: &Path,
    ) -> io::Result<Effect> {
        let settings = self.saved.unwrap_or_default();
        match action {
            ReminderAction::DismissTest => {
                self.reminders.test = None;
                Ok(Effect::ClearTestReminder)
            }
            ReminderAction::InAppOnly => {
                self.save_notification_consent(false, root)?;
                self.reset_reminder_feedback();
                self.reminders.permission = None;
                Ok(Effect::ClearDesktopReminder)
            }
            ReminderAction::Allow
                if settings.hourly_reminders && self.reminders.pending.is_none() =>
            {
                // Persist app-level consent separately from OS authorization. A later OS refusal is never recorded as a grant.
                self.save_notification_consent(true, root)?;
                Ok(self.reminders.issue(Command::RequestPermission))
            }
            ReminderAction::SystemSettings
                if settings.hourly_reminders
                    && settings.desktop_reminders
                    && self.reminders.pending.is_none() =>
            {
                Ok(self.reminders.issue(Command::OpenSystemSettings))
            }
            ReminderAction::Test
                if settings.hourly_reminders && self.reminders.pending.is_none() =>
            {
                if settings.desktop_reminders {
                    self.reminders.test = None;
                    Ok(self.reminders.issue(Command::Show(Reminder::Test)))
                } else {
                    self.reminders.test = Some(IN_APP_TEST);
                    Ok(Effect::None)
                }
            }
            _ => Ok(Effect::None),
        }
    }

    pub(super) fn reminders_view(&self) -> Element<'_, Message> {
        let saved = self.saved.unwrap_or_default();
        let mut body = column![
            crate::workspace::keyboard_toggle(
                self.ui_choice().hourly_reminders, "Remind me every hour while recording", true,
                Message::HourlyReminders,
            ),
            hint(
                "Only live recording time counts. After a pause or suspension, at most one current reminder appears. Stop ends reminders for that take."
            )
        ];
        if saved.hourly_reminders {
            let idle = self.reminders.pending.is_none();
            let status = if !saved.desktop_reminders {
                "Desktop notifications have not been enabled in Utterlane. Reminders appear in the app."
            } else if !idle {
                "Waiting for the desktop notification service…"
            } else {
                match self.reminders.permission {
                    Some(Outcome::Granted) => {
                        "Notification permission is granted by the operating system."
                    }
                    Some(Outcome::Blocked) => {
                        "The desktop blocked or silenced notifications. Use system notification settings or keep the in-app reminder."
                    }
                    Some(Outcome::Unavailable) => {
                        "Desktop notifications are unavailable. Reminders appear in the app."
                    }
                    Some(Outcome::Failed) => {
                        "The desktop notification could not be sent. The reminder is available in Utterlane."
                    }
                    Some(Outcome::Managed | Outcome::Submitted) => {
                        "The desktop controls notification delivery. An accepted request may still be silenced."
                    }
                    Some(Outcome::SettingsOpened) => {
                        "System notification settings opened. Choose your settings there, then test a reminder here."
                    }
                    None => {
                        "Desktop reminders are enabled in Utterlane; current OS delivery has not been checked."
                    }
                }
            };
            body = body.push(hint(status)).push(
                row![
                    action(
                        if saved.desktop_reminders {
                            "Check notification permission"
                        } else {
                            "Allow desktop notifications"
                        },
                        Message::Reminder(ReminderAction::Allow),
                        idle
                    ),
                    action(
                        "Test recording reminder",
                        Message::Reminder(ReminderAction::Test),
                        idle
                    ),
                ]
                .spacing(8)
                .wrap(),
            );
            if saved.desktop_reminders {
                if cfg!(any(windows, target_os = "macos")) {
                    body = body.push(action(
                        "Open system notification settings…",
                        Message::Reminder(ReminderAction::SystemSettings),
                        idle,
                    ));
                }
                body = body.push(action(
                    "Use in-app reminders only",
                    Message::Reminder(ReminderAction::InAppOnly),
                    true,
                ));
            }
            if let Some(test) = self.reminders.test {
                body = body.push(hint(test)).push(action(
                    "Dismiss test",
                    Message::Reminder(ReminderAction::DismissTest),
                    true,
                ));
            }
        }
        card("Hourly notification", body)
    }
}
