use super::App;
use platform_actions::reminders::{Client, Command, Outcome};

impl App {
    pub(super) fn notify_reminder(&mut self, sequence: u64, command: Command) {
        if self.reminder_client.is_none() {
            self.reminder_client = Client::open().ok();
        }
        let platform = self.runtime.as_ref().and_then(|r| r.platform.as_ref());
        if !self
            .reminder_client
            .as_ref()
            .is_some_and(|client| client.request(sequence, command, platform).is_ok())
        {
            self.prefs.reminder_result(sequence, Outcome::Unavailable);
        }
    }

    pub(super) fn clear_reminder(&mut self) {
        self.reminder = None;
        self.prefs.clear_desktop_reminder();
        if let Some(client) = &self.reminder_client {
            client.clear_reminders();
        }
    }

    pub(crate) fn test_reminder_banner(&self) -> Option<&'static str> {
        self.prefs.test_reminder_banner()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{App, Message, Request, Runtime, Update, launch, mpsc, preferences};

    #[test]
    fn fallback_survives_while_hidden_dismiss_leaves_capture_running_and_stop_never_starts() {
        // Boot against a non-directory so the real service, tray and microphone cannot start. No Iced window task is executed.
        let file = tempfile::NamedTempFile::new().unwrap();
        let (mut app, _unopened) = App::boot(&launch::Options {
            root: Some(file.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        });
        assert!(app.runtime.is_none());
        let (tx, requests) = mpsc::channel();
        app.runtime = Some(Runtime {
            tx,
            updates: mpsc::channel().1,
            intents: mpsc::channel().1,
            registration: None,
            platform: None,
            worker: None,
        });
        let capture = |active| Update::Capture {
            mode: "Dictation".into(),
            can_edit_notes: false,
            active,
            can_start: !active,
            ready_to_capture: !active,
            can_stop: active,
            status: String::new(),
        };
        let test_action = |action| Message::Preferences(preferences::Message::Reminder(action));
        let _ = app.update(test_action(preferences::ReminderAction::Test));
        assert!(app.test_reminder_banner().is_some() && app.reminder.is_none());
        let _ = app.update(test_action(preferences::ReminderAction::DismissTest));
        assert!(app.test_reminder_banner().is_none());
        let _ = app.service_event(capture(true));
        let _ = app.service_event(Update::HourlyReminder(1));
        assert_eq!(app.reminder, Some(1));
        let _ = app.update(Message::DismissReminder);
        assert!(app.reminder.is_none() && app.workspace.active);
        let _ = app.update(Message::StopReminder);
        assert!(requests.try_recv().is_err());
        let _ = app.service_event(Update::HourlyReminder(3));
        assert_eq!(app.reminder, Some(3));
        let _ = app.update(Message::StopReminder);
        assert!(matches!(requests.try_recv(), Ok(Request::Stop)));
        let _ = app.service_event(capture(false));
        let _ = app.update(Message::StopReminder);
        let _ = app.service_event(Update::HourlyReminder(4));
        assert!(app.reminder.is_none() && requests.try_recv().is_err());
        let _ = app.service_event(capture(true));
        let _ = app.service_event(Update::HourlyReminder(1));
        assert_eq!(app.reminder, Some(1));
        assert!(app.reminder_client.is_none());
    }
}
