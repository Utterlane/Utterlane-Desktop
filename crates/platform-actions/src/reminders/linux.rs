use super::{Command, Outcome};
use std::process::{Command as Process, Stdio};

// Use the existing local freedesktop session bus, without starting an alternate daemon or acquiring anything. gdbus explicitly bounds each call's reply time.
fn call(member: &str, args: &[&str]) -> Result<String, Outcome> {
    let output = Process::new("/usr/bin/gdbus")
        .args([
            "call",
            "--session",
            "--timeout",
            "3",
            "--dest",
            "org.freedesktop.Notifications",
            "--object-path",
            "/org/freedesktop/Notifications",
            "--method",
            member,
        ])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| Outcome::Unavailable)?;
    if !output.status.success() {
        return Err(
            if String::from_utf8_lossy(&output.stderr).contains("AccessDenied") {
                Outcome::Blocked
            } else {
                Outcome::Unavailable
            },
        );
    }
    String::from_utf8(output.stdout).map_err(|_| Outcome::Unavailable)
}

#[derive(Default)]
pub(super) struct Backend {
    shown: Option<u32>,
}

impl Backend {
    pub fn run(&mut self, command: Command, _: usize) -> Outcome {
        match command {
            Command::OpenSystemSettings => Outcome::Unavailable,
            Command::RequestPermission => {
                call("org.freedesktop.Notifications.GetServerInformation", &[])
                    .map_or_else(|e| e, |_| Outcome::Managed)
            }
            Command::Show(reminder) => {
                let replace = self.shown.unwrap_or(0).to_string();
                let body = reminder.body();
                let result = call(
                    "org.freedesktop.Notifications.Notify",
                    &[
                        "Utterlane",
                        &replace,
                        "",
                        "Utterlane · Recording reminder",
                        &body,
                        "[]",
                        "{'transient': <true>, 'suppress-sound': <true>}",
                        "10000",
                    ],
                );
                match result {
                    Ok(reply) => {
                        self.shown = reply
                            .trim()
                            .strip_prefix("(uint32 ")
                            .and_then(|s| s.strip_suffix(",)"))
                            .and_then(|s| s.parse().ok());
                        if self.shown.is_some() {
                            Outcome::Submitted
                        } else {
                            Outcome::Failed
                        }
                    }
                    Err(e) => e,
                }
            }
        }
    }
    pub fn clear(&mut self) {
        if let Some(id) = self.shown.take() {
            let _ = call(
                "org.freedesktop.Notifications.CloseNotification",
                &[&id.to_string()],
            );
        }
    }
}
