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
    Clipboard(String),
    OriginalField(String),
    MissingOriginalField(String),
    /// No automatic writing destination belongs to this adapter (e.g. HUD or Notes). Other stages may still require delivery.
    NoDestination,
    /// Preserve the existing requirement. A repeated notification cannot relax the release gate.
    DuplicateOrStale,
}

#[derive(Clone, Copy)]
struct ClipboardRequest {
    order: u64,
    copy: bool,
    missing_destination: bool,
    direct: bool,
}

pub(super) struct TakeDelivery<T = Target> {
    overlap: Overlap<T>,
    insert: fn(&T, &str) -> Insertion,
    order: u64,
    choices: Vec<Pair>,
    external_jobs: BTreeSet<String>,
    clipboard: BTreeMap<String, ClipboardRequest>,
    last_clipboard_order: u64,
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
            clipboard: BTreeMap::new(),
            last_clipboard_order: 0,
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
        auto_copy: bool,
        auto_paste: bool,
        ui: &Sender<Update>,
    ) -> StartedDelivery {
        let job = format!("take-{id}");
        if self.clipboard.contains_key(&job) {
            return StartedDelivery::DuplicateOrStale;
        }
        self.order = self.order.saturating_add(1);
        let target = target.filter(|_| auto_paste);
        let begin = self.overlap.begin(self.order, &job, mode, origin, target);
        if begin == Begin::DuplicateOrStale {
            return StartedDelivery::DuplicateOrStale;
        }
        let eligible = matches!(mode, "Dictation" | "Agentic");
        let external = self.overlap.targets_external_field(&job);
        let missing_destination = eligible && auto_paste && origin == CaptureOrigin::Shortcut && !external;
        if eligible && (auto_copy || missing_destination) {
            self.clipboard.insert(job.clone(), ClipboardRequest {
                order: self.order,
                copy: auto_copy,
                missing_destination,
                direct: begin == Begin::Ineligible,
            });
        }
        let requirement = if external {
            self.external_jobs.insert(job.clone());
            StartedDelivery::OriginalField(job.clone())
        } else if missing_destination {
            StartedDelivery::MissingOriginalField(job.clone())
        } else if eligible && auto_copy {
            StartedDelivery::Clipboard(job.clone())
        } else {
            StartedDelivery::NoDestination
        };
        self.capturing_for_home = eligible && origin == CaptureOrigin::Home;
        self.last_live = Default::default();
        let _ = ui.send(Update::HudLive(String::new(), String::new()));
        if self.capturing_for_home {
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
        mut copy: impl FnMut(&str) -> io::Result<()>,
    ) -> String {
        // Do not reload a retained result here. The supplied final can be session-only, or intentionally contain blank lines.
        // This capture can no longer own a live preview. Even a silent final can release an older, nonempty Home result.
        if self.home_preview.as_deref() == Some(job) {
            #[cfg(any(test, feature = "workspace-ui"))]
            self.flush_home_segments(ui);
            self.clear_home_preview();
        }
        if self.clipboard.get(job).is_some_and(|request| request.direct) {
            let request = self.clipboard.remove(job).expect("checked clipboard request");
            if text.trim().is_empty() {
                return String::new();
            }
            let (mut feedback, copied) = self.copy_automatic(
                request.copy.then_some(request.order), &text, &mut copy,
            );
            if request.missing_destination {
                feedback.push_str(" Paste unavailable: no verified original field.");
            } else if copied {
                self.confirmed_jobs.push(job.to_owned());
            }
            return feedback;
        }
        let silent = text.trim().is_empty();
        let commands = self.overlap.finish(job, text);
        if silent && !self.overlap.contains(job) {
            self.clipboard.remove(job);
        }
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
        if !self.overlap.contains(job) {
            self.clipboard.remove(job);
        }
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

    fn copy_automatic(
        &mut self,
        order: Option<u64>,
        text: &str,
        copy: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> (String, bool) {
        let Some(order) = order else { return (String::new(), false) };
        if order <= self.last_clipboard_order {
            return (" A newer dictation is already on the clipboard.".into(), false);
        }
        if copy(text).is_ok() {
            self.last_clipboard_order = order;
            (" Copied to clipboard.".into(), true)
        } else {
            (" Clipboard unavailable. Use Copy on the transcript to retry.".into(), false)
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
            parts,
        } in commands
        {
            // The state machine consumed every authorization before returning the owned commands.
            let mut authorized = Vec::new();
            let mut newest = None;
            for (job, part) in jobs.iter().zip(parts) {
                self.external_jobs.remove(job);
                if let Some(request) = self.clipboard.remove(job).filter(|request| request.copy) {
                    newest = newest.max(Some(request.order));
                    if request.order > self.last_clipboard_order {
                        authorized.push((job, &text[part]));
                    }
                }
            }
            let selected;
            let copy_text = if authorized.len() == jobs.len() {
                text.as_str()
            } else {
                selected = authorized.iter().map(|(_, part)| *part).collect::<Vec<_>>().join(" ");
                selected.as_str()
            };
            let (copy_status, copied) = self.copy_automatic(newest, copy_text, &mut copy);
            feedback.push_str(&copy_status);
            let status = match destination {
                Destination::Home => {
                    let copied_all = copied && authorized.len() == jobs.len();
                    if !copied_all && jobs.len() > 1 {
                        self.fallback_groups
                            .insert(format!("joined-{}", jobs[0]), jobs.clone());
                    }
                    if copied {
                        self.confirmed_jobs.extend(authorized.into_iter().map(|(job, _)| job.clone()));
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
                        let _ = ui.send(Update::HomeFinal { id, text, copied: copied_all });
                    }
                    ""
                }
                Destination::Original(ticket) => match (self.insert)(&ticket, &text) {
                    // Win32 acknowledged processing EM_REPLACESEL. Neither that message nor this API returns the resulting text. Do not turn submission into evidence for releasing the source journal.
                    Insertion::Submitted => " Text submitted to the original control.",
                    Insertion::Fallback(_) => {
                        if jobs.len() > 1 {
                            self.fallback_groups
                                .insert(format!("joined-{}", jobs[0]), jobs);
                        }
                        if copied {
                            " Paste unavailable. Use the clipboard to paste manually."
                        } else {
                            " Destination unavailable. Copy the source results manually."
                        }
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
    fn shortcut_without_a_verified_target_still_copies_the_final() {
        let (ui, _events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_insert);
        service.started("pending", "Dictation", CaptureOrigin::Shortcut, None, true, true, &ui);
        let mut written = Vec::new();
        let feedback = service.finished("take-pending", "Final words".into(), &ui, |text| {
            written.push(text.to_owned());
            Ok(())
        });
        assert_eq!(written, ["Final words"]);
        assert!(feedback.contains("Paste unavailable"));
        assert!(service.drain_confirmed_jobs().is_empty(), "copy must not confirm the missing insertion");
        service.finished("take-pending", "duplicate".into(), &ui, no_copy);
    }

    #[test]
    fn shortcut_copy_and_paste_are_independent_even_if_copy_fails() {
        use std::cell::Cell;
        thread_local! { static PASTED: Cell<bool> = const { Cell::new(false) }; }
        let insert = |target: &u8, text: &str| {
            assert_eq!((*target, text), (5, "Final text"));
            PASTED.set(true);
            Insertion::Submitted
        };
        for (copy, paste, copy_works) in [
            (false, false, true),
            (true, false, true),
            (false, true, true),
            (true, true, true),
            (true, true, false),
        ] {
            let (ui, _) = mpsc::channel();
            let mut service = TakeDelivery::new(insert);
            service.started("test", "Dictation", CaptureOrigin::Shortcut, Some(5), copy, paste, &ui);
            let mut attempted = false;
            service.finished("take-test", "Final text".into(), &ui, |text| {
                assert_eq!(text, "Final text");
                attempted = true;
                if copy_works { Ok(()) } else { Err(io::Error::other("fixture copy failure")) }
            });
            assert_eq!(attempted, copy);
            assert_eq!(PASTED.replace(false), paste);
        }
    }

    #[test]
    fn appending_home_takes_copies_only_the_part_that_authorized_it() {
        let (ui, events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_insert);
        service.started("private", "Dictation", CaptureOrigin::Home, None, false, true, &ui);
        service.started("copy", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
        service.finished("take-private", "Privé".into(), &ui, no_copy);
        service.finished("take-copy", "À copier".into(), &ui, no_copy);
        service.choose("1", "2", true, &ui, |text| {
            assert_eq!(text, "À copier");
            Ok(())
        });
        assert!(events.try_iter().any(|event| matches!(
            event, Update::HomeFinal { text, copied: false, .. } if text == "Privé À copier"
        )));
        assert_eq!(service.drain_confirmed_jobs(), ["take-copy"]);
    }

    #[test]
    fn home_preview_receives_every_commit_even_when_hud_only_sees_the_last_caption() {
        let mut delivery = TakeDelivery::new(no_insert);
        let (ui, events) = mpsc::channel();
        let (segments, committed) = mpsc::channel();
        delivery.started("first", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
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

        delivery.started("second", "Dictation", CaptureOrigin::Hud, None, false, true, &ui);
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

        delivery.started("third", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
        let (segments, committed) = mpsc::channel();
        delivery.watch_home_segments(committed);
        delivery.started("fourth", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
        assert!(segments.send("Stale Home text.".into()).is_err());
        delivery.flush_home_segments(&ui);
        assert!(!events.try_iter().any(|event| matches!(event, Update::HomeLive { .. })));
    }

    #[test]
    fn user_choice_releases_raw_home_group_once_without_aliasing_a_history_result() {
        let mut service = TakeDelivery::new(no_insert);
        let (ui, events) = mpsc::channel();
        service.started("a", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
        service.started("b", "Agentic", CaptureOrigin::Home, None, true, true, &ui);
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
            service.started("first", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
            service.started("next", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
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
            service.started("old", "Agentic", shortcut, Some(ticket), false, true, &ui);
            service.started("new", "Dictation", shortcut, Some(ticket), false, true, &ui);
            service.finished("take-old", "one\nline".into(), &ui, no_copy);
            // Neither a late worker failure on the held final nor another private HUD start can release focus protection.
            service.terminal("take-old", false, &ui, no_copy);
            service.started("hud", "Dictation", CaptureOrigin::Hud, Some(ticket), false, true, &ui);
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
        service.started("one", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
        service.started("two", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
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
            service.started(id, "Dictation", CaptureOrigin::Home, None, true, true, &ui);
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
            service.started("home", "Agentic", CaptureOrigin::Home, Some(9), true, true, &ui),
            StartedDelivery::Clipboard("take-home".into())
        );
        assert_eq!(
            service.started("home", "Dictation", CaptureOrigin::Shortcut, None, false, true, &ui),
            StartedDelivery::DuplicateOrStale
        );
        assert_eq!(
            service.started("field", "Dictation", CaptureOrigin::Shortcut, Some(8), false, true, &ui),
            StartedDelivery::OriginalField("take-field".into())
        );
        assert_eq!(
            service.started("missing", "Agentic", CaptureOrigin::Shortcut, None, false, true, &ui),
            StartedDelivery::MissingOriginalField("take-missing".into())
        );
        assert_eq!(
            service.started("paste-off", "Dictation", CaptureOrigin::Shortcut, Some(8), false, false, &ui),
            StartedDelivery::NoDestination
        );
        assert_eq!(
            service.started("private", "Dictation", CaptureOrigin::Hud, Some(8), false, true, &ui),
            StartedDelivery::NoDestination
        );
        assert_eq!(
            service.started("notes", "Notes", CaptureOrigin::Shortcut, Some(8), false, true, &ui),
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
            service.started("one", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
            service.started("two", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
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
        service.started("survivor", "Dictation", CaptureOrigin::Home, None, true, true, &ui);
        service.started("cancelled", "Agentic", CaptureOrigin::Home, None, true, true, &ui);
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
