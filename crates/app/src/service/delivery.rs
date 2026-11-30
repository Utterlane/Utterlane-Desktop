//! Controller-side adapter. Call `started` after microphone start, not from retry, relaunch or History. The UI round-trips decimal take numbers from `OverlapChoices` (not job IDs). Updating those choices must not focus a window.
//!
//! Three additional hooks: dispatch `ChooseOverlap` to `choose`; replace ticket removal on failure/discard with `terminal`; gate automatic HUD activation on `!protects_focus()`. Final job keys are `take-{journal_id}`. In `stop`, include failure of `store()` itself in the enqueue result before handling that result. Only revoke a discarded journal after discard succeeds. Keep source retention and session-only results in the service.
//!
//! `HomeFinal.id` is empty for joined text: no History job represents the group. Iced should set `home_result = (!id.is_empty()).then_some(id)` for any per-job bookkeeping. Explicit Home Copy must use the displayed `home_text`, including for single session-only results. History Copy remains keyed to its own retained job.
//!
//! For journal release, bind the requirement returned by `started` to the original take's release key. Drain confirmed job IDs after `finished`, `choose` and `terminal`; any of these can release an earlier group. A receipt acknowledges the destination action only, not durable archival, and never authorizes deleting audio on its own. Losing this in-memory queue on restart leaves delivery unconfirmed; do not reconstruct it from History, GUI notifications or retries.

use super::overlap::{Begin, Choice, DecisionError, Delivery, Destination, Overlap, Pair};
use super::{CaptureOrigin, Update};
use platform_actions::{Insertion, Target};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::mpsc::Sender,
};
#[cfg(any(test, feature = "workspace-ui"))]
use std::sync::mpsc::Receiver;

/// Exact ASR job keys, never field tickets. A missing shortcut target is an unmet requirement, not a successful private delivery.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum StartedDelivery {
    HomeClipboard(String),
    OriginalField(String),
    MissingOriginalField(String),
    /// No automatic writing destination belongs to this adapter (e.g. HUD or Notes). Other stages may still require delivery.
    NoDestination,
    /// Preserve the existing requirement. A repeated notification cannot relax the release gate.
    DuplicateOrStale,
}

pub(super) struct TakeDelivery<T = Target> {
    overlap: Overlap<T>,
    insert: fn(&T, &str) -> Insertion,
    order: u64,
    choices: Vec<Pair>,
    external_jobs: BTreeSet<String>,
    last_live: (String, String),
    home_preview: Option<String>,
    capturing_for_home: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    home_segments: Option<Receiver<String>>,
    confirmed_jobs: Vec<String>,
    // Source IDs only: a failed joined delivery must be reconstructible without retaining another copy of private or expiring text.
    pub(super) fallback_groups: BTreeMap<String, Vec<String>>,
}

impl Default for TakeDelivery<Target> {
    fn default() -> Self {
        Self::new(platform_actions::insert_text)
    }
}

impl<T: Clone + Eq> TakeDelivery<T> {
    fn new(insert: fn(&T, &str) -> Insertion) -> Self {
        Self {
            overlap: Overlap::default(),
            insert,
            order: 0,
            choices: Vec::new(),
            external_jobs: BTreeSet::new(),
            last_live: Default::default(),
            home_preview: None,
            capturing_for_home: false,
            #[cfg(any(test, feature = "workspace-ui"))]
            home_segments: None,
            confirmed_jobs: Vec::new(),
            fallback_groups: BTreeMap::new(),
        }
    }

    pub(super) fn started(
        &mut self,
        id: &str,
        mode: &str,
        origin: CaptureOrigin,
        target: Option<T>,
        auto_paste: bool,
        ui: &Sender<Update>,
    ) -> StartedDelivery {
        let job = format!("take-{id}");
        self.order = self.order.saturating_add(1);
        let target = target.filter(|_| auto_paste);
        let begin = self.overlap.begin(self.order, &job, mode, origin, target);
        if begin == Begin::DuplicateOrStale {
            return StartedDelivery::DuplicateOrStale;
        }
        let requirement = if self.overlap.targets_external_field(&job) {
            self.external_jobs.insert(job.clone());
            StartedDelivery::OriginalField(job)
        } else if begin != Begin::Ineligible {
            StartedDelivery::HomeClipboard(job)
        } else if auto_paste && origin == CaptureOrigin::Shortcut && matches!(mode, "Dictation" | "Agentic") {
            StartedDelivery::MissingOriginalField(job)
        } else {
            StartedDelivery::NoDestination
        };
        self.capturing_for_home = matches!(requirement, StartedDelivery::HomeClipboard(_));
        self.last_live = Default::default();
        let _ = ui.send(Update::HudLive(String::new(), String::new()));
        if let StartedDelivery::HomeClipboard(job) = &requirement {
            // Only a new Home take supersedes the displayed Home preview. A private take may start before it finishes.
            self.home_preview = Some(job.clone());
            #[cfg(any(test, feature = "workspace-ui"))]
            {
                self.home_segments = None;
                let _ = ui.send(Update::HomeStarted(job.clone()));
            }
            #[cfg(not(any(test, feature = "workspace-ui")))]
            let _ = ui.send(Update::Live(String::new(), String::new()));
        }
        self.publish_choices(ui, false);
        requirement
    }

    /// Transfers receipts once, in delivery order and then spoken order within each joined group.
    pub(super) fn drain_confirmed_jobs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.confirmed_jobs)
    }

    pub(super) fn caption(&mut self, view: (String, String), ui: &Sender<Update>) {
        if self.last_live == view {
            return;
        }
        if self.capturing_for_home {
            #[cfg(any(test, feature = "workspace-ui"))]
            if self.home_segments.is_some() {
                if self.last_live.1 != view.1 {
                    let _ = ui.send(Update::HomeLive { append: String::new(), status: Some(view.1.clone()) });
                }
            } else {
                let _ = ui.send(Update::Live(view.0.clone(), view.1.clone()));
            }
            #[cfg(not(any(test, feature = "workspace-ui")))]
            let _ = ui.send(Update::Live(view.0.clone(), view.1.clone()));
        }
        let _ = ui.send(Update::HudLive(view.0.clone(), view.1.clone()));
        self.last_live = view;
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    pub(super) fn watch_home_segments(&mut self, committed: Receiver<String>) {
        if self.home_preview.is_some() {
            self.home_segments = Some(committed);
        }
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    pub(super) fn flush_home_segments(&self, ui: &Sender<Update>) {
        let Some(committed) = &self.home_segments else { return };
        let mut append = String::new();
        for segment in committed.try_iter() {
            let text = segment.trim();
            if text.is_empty() {
                continue;
            }
            if !append.is_empty() {
                append.push(' ');
            }
            append.push_str(text);
        }
        if !append.is_empty() {
            let _ = ui.send(Update::HomeLive { append, status: None });
        }
    }

    fn clear_home_preview(&mut self) {
        self.home_preview = None;
        self.capturing_for_home = false;
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            self.home_segments = None;
        }
    }

    /// An undecided external group still owns its original ticket after its microphone has stopped.
    pub(super) fn protects_focus(&self) -> bool {
        !self.external_jobs.is_empty()
    }

    fn publish_choices(&mut self, ui: &Sender<Update>, force: bool) {
        let pending = self.overlap.pending();
        if force || pending != self.choices {
            let rows = pending
                .iter()
                .map(|p| (p.earlier.to_string(), p.later.to_string()))
                .collect();
            self.choices = pending;
            let _ = ui.send(Update::OverlapChoices(rows));
        }
    }

    pub(super) fn finished(
        &mut self,
        job: &str,
        text: String,
        ui: &Sender<Update>,
        copy: impl FnMut(&str) -> io::Result<()>,
    ) -> String {
        // Do not reload a retained result here. The supplied final can be session-only, or intentionally contain blank lines.
        // This capture can no longer own a live preview. Even a silent final can release an older, nonempty Home result.
        if self.home_preview.as_deref() == Some(job) {
            #[cfg(any(test, feature = "workspace-ui"))]
            self.flush_home_segments(ui);
            self.clear_home_preview();
        }
        let commands = self.overlap.finish(job, text);
        self.update_focus_guard(job);
        self.publish_choices(ui, false);
        self.dispatch(commands, ui, copy)
    }

    pub(super) fn choose(
        &mut self,
        earlier: &str,
        later: &str,
        append: bool,
        ui: &Sender<Update>,
        copy: impl FnMut(&str) -> io::Result<()>,
    ) {
        // Accept only selectors the UI could have received. The state machine also checks whether this exact edge still exists and is undecided.
        fn ordinal(value: &str) -> Option<u64> {
            let number: u64 = value.parse().ok()?;
            (number.to_string() == value).then_some(number)
        }
        let pair = ordinal(earlier)
            .zip(ordinal(later))
            .map(|(earlier, later)| Pair { earlier, later });
        let choice = if append {
            Choice::Append
        } else {
            Choice::KeepSeparate
        };
        let result = pair
            .ok_or(DecisionError::PairUnavailable)
            .and_then(|p| self.overlap.decide(p, choice));
        self.publish_choices(ui, result.is_err());
        let feedback = match result {
            Ok(commands) => self.dispatch(commands, ui, copy),
            Err(error) => error.to_string(),
        };
        Self::notice(ui, feedback);
    }

    pub(super) fn terminal(
        &mut self,
        job: &str,
        discarded: bool,
        ui: &Sender<Update>,
        copy: impl FnMut(&str) -> io::Result<()>,
    ) {
        let commands = if discarded {
            self.overlap.cancel(job)
        } else {
            self.overlap.failed(job)
        };
        if self.home_preview.as_deref() == Some(job) {
            #[cfg(any(test, feature = "workspace-ui"))]
            if !discarded {
                self.flush_home_segments(ui);
            }
            self.clear_home_preview();
        }
        self.update_focus_guard(job);
        self.publish_choices(ui, false);
        Self::notice(ui, self.dispatch(commands, ui, copy));
    }

    fn update_focus_guard(&mut self, job: &str) {
        if self.external_jobs.contains(job) && !self.overlap.targets_external_field(job) {
            self.external_jobs.remove(job);
        }
    }

    fn notice(ui: &Sender<Update>, message: String) {
        if !message.is_empty() {
            let _ = ui.send(Update::Notice(message.trim_start().to_owned()));
        }
    }

    fn dispatch(
        &mut self,
        commands: Vec<Delivery<T>>,
        ui: &Sender<Update>,
        mut copy: impl FnMut(&str) -> io::Result<()>,
    ) -> String {
        let mut feedback = String::new();
        for Delivery {
            destination,
            jobs,
            text,
        } in commands
        {
            // The state machine consumed every authorization before returning the owned commands.
            for job in &jobs {
                self.external_jobs.remove(job);
            }
            let status = match destination {
                Destination::Home => {
                    let copied = copy(&text).is_ok();
                    if !copied && jobs.len() > 1 {
                        self.fallback_groups
                            .insert(format!("joined-{}", jobs[0]), jobs.clone());
                    }
                    let owns_field = self
                        .home_preview
                        .as_ref()
                        .is_none_or(|current| jobs.contains(current));
                    if owns_field {
                        self.clear_home_preview();
                        let id = if jobs.len() == 1 {
                            jobs[0].clone()
                        } else {
                            String::new()
                        };
                        let _ = ui.send(Update::HomeFinal { id, text, copied });
                    }
                    if copied {
                        self.confirmed_jobs.extend(jobs);
                        " Copied to clipboard."
                    } else if owns_field {
                        " Clipboard unavailable. Select Copy on the Home transcript to retry."
                    } else {
                        " Clipboard unavailable. The newer preview is still active; copy the earlier source results explicitly."
                    }
                }
                Destination::Original(ticket) => match (self.insert)(&ticket, &text) {
                    // Win32 acknowledged processing EM_REPLACESEL. Neither that message nor this API returns the resulting text. Do not turn submission into evidence for releasing the source journal.
                    Insertion::Submitted => " Text submitted to the original control.",
                    Insertion::Fallback(_) => {
                        if jobs.len() > 1 {
                            self.fallback_groups
                                .insert(format!("joined-{}", jobs[0]), jobs);
                        }
                        " Destination unavailable. Copy the source results manually."
                    }
                    Insertion::Unconfirmed => {
                        if jobs.len() > 1 {
                            self.fallback_groups
                                .insert(format!("joined-{}", jobs[0]), jobs);
                        }
                        " Insertion unconfirmed. Check the original control before copying; insertion will not be retried."
                    }
                },
            };
            feedback.push_str(status);
        }
        feedback
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn no_insert(_: &u8, _: &str) -> Insertion {
        panic!("unexpected insertion")
    }
    fn no_copy(_: &str) -> io::Result<()> {
        panic!("unexpected clipboard write")
    }

    #[test]
    fn home_preview_receives_every_commit_even_when_hud_only_sees_the_last_caption() {
        let mut delivery = TakeDelivery::new(no_insert);
        let (ui, events) = mpsc::channel();
        let (segments, committed) = mpsc::channel();
        delivery.started("first", "Dictation", CaptureOrigin::Home, None, true, &ui);
        delivery.watch_home_segments(committed);
        segments.send("First words.".into()).unwrap();
        delivery.flush_home_segments(&ui);
        segments.send("Same words.".into()).unwrap();
        segments.send("Same words.".into()).unwrap();
        delivery.caption(("Same words.".into(), "Recognizing".into()), &ui);
        delivery.flush_home_segments(&ui);
        delivery.caption((String::new(), "Finishing".into()), &ui);
        delivery.flush_home_segments(&ui);

        let mut appends = Vec::new();
        let mut statuses = Vec::new();
        let mut hud = Vec::new();
        for event in events.try_iter() {
            match event {
                Update::HomeLive { append, status } => {
                    if !append.is_empty() {
                        appends.push(append);
                    }
                    statuses.extend(status);
                }
                Update::HudLive(text, _) if !text.is_empty() => hud.push(text),
                Update::Live(text, _) if !text.is_empty() => panic!("Home received a replacing caption: {text}"),
                _ => (),
            }
        }
        assert_eq!(appends, ["First words.", "Same words. Same words."]);
        assert_eq!(statuses, ["Recognizing", "Finishing"]);
        assert_eq!(hud, ["Same words."]);

        delivery.started("second", "Dictation", CaptureOrigin::Hud, None, true, &ui);
        segments.send("Late Home text.".into()).unwrap();
        delivery.caption(("Private HUD text.".into(), "Recognizing".into()), &ui);
        delivery.flush_home_segments(&ui);
        let updates: Vec<_> = events.try_iter().filter(|event| matches!(event, Update::HomeLive { .. })).collect();
        assert!(matches!(&updates[..], [Update::HomeLive { append, status: None }] if append == "Late Home text."));

        segments.send("Before failure.".into()).unwrap();
        delivery.terminal("take-first", false, &ui, no_copy);
        assert!(events.try_iter().any(|event| {
            matches!(event, Update::HomeLive { append, status: None } if append == "Before failure.")
        }));

        delivery.started("third", "Dictation", CaptureOrigin::Home, None, true, &ui);
        let (segments, committed) = mpsc::channel();
        delivery.watch_home_segments(committed);
        delivery.started("fourth", "Dictation", CaptureOrigin::Home, None, true, &ui);
        assert!(segments.send("Stale Home text.".into()).is_err());
        delivery.flush_home_segments(&ui);
        assert!(!events.try_iter().any(|event| matches!(event, Update::HomeLive { .. })));
    }

    #[test]
    fn user_choice_releases_raw_home_group_once_without_aliasing_a_history_result() {
        let mut service = TakeDelivery::new(no_insert);
        let (ui, events) = mpsc::channel();
        service.started("a", "Dictation", CaptureOrigin::Home, None, true, &ui);
        service.started("b", "Agentic", CaptureOrigin::Home, None, true, &ui);
        let choices = events.try_iter().find_map(|e| match e {
            Update::OverlapChoices(pairs) => Some(pairs),
            _ => None,
        });
        assert_eq!(choices, Some(vec![("1".into(), "2".into())]));
        service.finished("take-b", "second\r\n".into(), &ui, no_copy);
        service.finished("take-a", "first\nline".into(), &ui, no_copy);
        service.choose("01", "2", true, &ui, no_copy);
        service.choose("2", "1", false, &ui, no_copy);
        let mut copied = Vec::new();
        service.choose("1", "2", true, &ui, |text| {
            copied.push(text.to_owned());
            Err(io::Error::other("busy"))
        });
        service.choose("1", "2", true, &ui, no_copy);
        service.finished("take-b", "duplicate".into(), &ui, no_copy);
        assert_eq!(copied, ["first\nline second\r\n"]);
        assert!(service.drain_confirmed_jobs().is_empty());
        let finals: Vec<_> = events
            .try_iter()
            .filter_map(|e| match e {
                Update::HomeFinal { id, text, copied } => Some((id, text, copied)),
                _ => None,
            })
            .collect();
        assert_eq!(
            finals,
            [(String::new(), "first\nline second\r\n".into(), false)]
        );
    }

    #[test]
    fn failed_cancelled_or_silent_successor_restores_predecessor_to_home() {
        for ending in ["failure", "discard", "silence"] {
            let mut service = TakeDelivery::new(no_insert);
            let (ui, events) = mpsc::channel();
            service.started("first", "Dictation", CaptureOrigin::Home, None, true, &ui);
            service.started("next", "Dictation", CaptureOrigin::Home, None, true, &ui);
            service.finished("take-first", "original\r\n".into(), &ui, no_copy);
            let mut attempts = Vec::new();
            let mut copy = |text: &str| {
                attempts.push(text.to_owned());
                Err(io::Error::other("clipboard denied"))
            };
            match ending {
                "silence" => {
                    service.finished("take-next", "\n".into(), &ui, &mut copy);
                }
                _ => service.terminal("take-next", ending == "discard", &ui, &mut copy),
            }
            service.terminal("take-next", true, &ui, no_copy);
            assert_eq!(attempts, ["original\r\n"]);
            assert!(service.drain_confirmed_jobs().is_empty(), "{ending}");
            assert!(events.try_iter().any(|update| matches!(update, Update::HomeFinal { id, text, copied: false } if id == "take-first" && text == "original\r\n")), "{ending}");
        }
    }

    #[test]
    fn checked_external_failures_never_copy_or_repeat_or_activate_a_window() {
        use std::cell::RefCell;
        thread_local! { static INSERTS: RefCell<Vec<(u8,String)>> = const { RefCell::new(Vec::new()) }; }
        fn insert(target: &u8, text: &str) -> Insertion {
            INSERTS.with_borrow_mut(|records| records.push((*target, text.into())));
            match *target {
                1 => Insertion::Submitted,
                2 => Insertion::Fallback(platform_actions::Fallback::TargetChanged),
                _ => Insertion::Unconfirmed,
            }
        }
        for (ticket, expected_status) in [(1, "submitted"), (2, "unavailable"), (3, "unconfirmed")]
        {
            let (ui, events) = mpsc::channel();
            let mut service = TakeDelivery::new(insert);
            let shortcut = CaptureOrigin::Shortcut;
            service.started("old", "Agentic", shortcut, Some(ticket), true, &ui);
            service.started("new", "Dictation", shortcut, Some(ticket), true, &ui);
            service.finished("take-old", "one\nline".into(), &ui, no_copy);
            // Neither a late worker failure on the held final nor another private HUD start can release focus protection.
            service.terminal("take-old", false, &ui, no_copy);
            service.started("hud", "Dictation", CaptureOrigin::Hud, Some(ticket), true, &ui);
            service.caption(("private caption".into(), "active".into()), &ui);
            service.finished("take-hud", "private final".into(), &ui, no_copy);
            assert!(service.protects_focus());
            service.choose("1", "2", true, &ui, no_copy);
            let feedback = service.finished("take-new", "two\r\n".into(), &ui, no_copy);
            assert!(feedback.contains(expected_status));
            assert!(!service.protects_focus());
            service.finished("take-new", "late".into(), &ui, no_copy);
            assert_eq!(INSERTS.take(), [(ticket, "one\nline two\r\n".into())]);
            if ticket == 1 {
                assert!(service.fallback_groups.is_empty());
            } else {
                assert_eq!(
                    service.fallback_groups["joined-take-old"],
                    ["take-old", "take-new"]
                );
            }
            assert!(
                service.drain_confirmed_jobs().is_empty(),
                "{expected_status} is not a verified edit"
            );
            for update in events.try_iter() {
                // A prompt updates inline UI only; private text never opens a result or writes to Home.
                assert!(matches!(
                    update,
                    Update::OverlapChoices(_) | Update::HudLive(..) | Update::Notice(_)
                ));
            }
        }
    }

    #[test]
    fn keep_separate_does_not_replace_a_newer_live_home_preview() {
        let (ui, events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_insert);
        service.started("one", "Dictation", CaptureOrigin::Home, None, true, &ui);
        service.started("two", "Dictation", CaptureOrigin::Home, None, true, &ui);
        service.finished("take-one", "older".into(), &ui, no_copy);
        service.caption(("newer preview".into(), "listening".into()), &ui);
        service.choose("1", "2", false, &ui, |text| {
            assert_eq!(text, "older");
            Ok(())
        });
        assert!(
            !events
                .try_iter()
                .any(|event| matches!(event, Update::HomeFinal { .. }))
        );
        service.finished("take-two", "newer final".into(), &ui, |text| {
            assert_eq!(text, "newer final");
            Ok(())
        });
        assert!(events.try_iter().any(|e| matches!(e, Update::HomeFinal { id, text, copied: true } if id == "take-two" && text == "newer final")));
    }

    #[test]
    fn confirmed_jobs_follow_actual_home_copy_after_out_of_order_choices_and_finals() {
        let (ui, _events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_insert);
        for id in ["a", "b", "c"] {
            service.started(id, "Dictation", CaptureOrigin::Home, None, true, &ui);
        }
        service.choose("2", "3", true, &ui, no_copy);
        service.finished("take-c", "third".into(), &ui, no_copy);
        service.finished("take-a", "first".into(), &ui, no_copy);
        service.finished("take-b", "second".into(), &ui, no_copy);
        service.choose("1", "3", true, &ui, no_copy); // Not a valid edge.
        assert!(service.drain_confirmed_jobs().is_empty());
        service.choose("1", "2", true, &ui, |text| {
            assert_eq!(text, "first second third");
            Ok(())
        });
        assert_eq!(
            service.drain_confirmed_jobs(),
            ["take-a", "take-b", "take-c"]
        );
        service.choose("1", "2", true, &ui, no_copy);
        service.finished("take-a", "duplicate".into(), &ui, no_copy);
        assert!(service.drain_confirmed_jobs().is_empty());
    }

    #[test]
    fn start_requirement_names_exact_job_and_does_not_treat_an_unknown_field_as_private() {
        let (ui, _events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_insert);
        assert_eq!(
            service.started("home", "Agentic", CaptureOrigin::Home, Some(9), true, &ui),
            StartedDelivery::HomeClipboard("take-home".into())
        );
        assert_eq!(
            service.started("home", "Dictation", CaptureOrigin::Shortcut, None, true, &ui),
            StartedDelivery::DuplicateOrStale
        );
        assert_eq!(
            service.started("field", "Dictation", CaptureOrigin::Shortcut, Some(8), true, &ui),
            StartedDelivery::OriginalField("take-field".into())
        );
        assert_eq!(
            service.started("missing", "Agentic", CaptureOrigin::Shortcut, None, true, &ui),
            StartedDelivery::MissingOriginalField("take-missing".into())
        );
        assert_eq!(
            service.started("paste-off", "Dictation", CaptureOrigin::Shortcut, Some(8), false, &ui),
            StartedDelivery::NoDestination
        );
        assert_eq!(
            service.started("private", "Dictation", CaptureOrigin::Hud, Some(8), true, &ui),
            StartedDelivery::NoDestination
        );
        assert_eq!(
            service.started("notes", "Notes", CaptureOrigin::Shortcut, Some(8), true, &ui),
            StartedDelivery::NoDestination
        );
        for job in ["take-missing", "take-private", "take-notes", "unknown-job"] {
            service.finished(job, "no ticket".into(), &ui, no_copy);
        }
        assert!(service.drain_confirmed_jobs().is_empty());
    }

    #[test]
    fn one_decision_releasing_two_separate_copies_receipts_only_the_successful_one() {
        let (ui, _events) = mpsc::channel();
        for accepted in ["first", "second"] {
            let mut service = TakeDelivery::new(no_insert);
            service.started("one", "Dictation", CaptureOrigin::Home, None, true, &ui);
            service.started("two", "Dictation", CaptureOrigin::Home, None, true, &ui);
            service.finished("take-two", "second".into(), &ui, no_copy);
            service.finished("take-one", "first".into(), &ui, no_copy);
            service.choose("1", "2", false, &ui, |text| {
                if text == accepted {
                    Ok(())
                } else {
                    Err(io::Error::other("denied"))
                }
            });
            let expected = if accepted == "first" {
                "take-one"
            } else {
                "take-two"
            };
            assert_eq!(service.drain_confirmed_jobs(), [expected]);
            assert!(service.drain_confirmed_jobs().is_empty());
        }
    }

    #[test]
    fn terminating_the_successor_can_confirm_only_the_copied_predecessor() {
        let (ui, _events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_insert);
        service.started("survivor", "Dictation", CaptureOrigin::Home, None, true, &ui);
        service.started("cancelled", "Agentic", CaptureOrigin::Home, None, true, &ui);
        service.finished("take-survivor", "survives".into(), &ui, no_copy);
        service.terminal("take-cancelled", true, &ui, |text| {
            assert_eq!(text, "survives");
            Ok(())
        });
        service.finished("take-cancelled", "late".into(), &ui, no_copy);
        assert_eq!(service.drain_confirmed_jobs(), ["take-survivor"]);
        assert!(service.drain_confirmed_jobs().is_empty());
    }
}
