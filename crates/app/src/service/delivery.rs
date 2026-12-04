//! Publish each live final once. Home may combine pending takes; shortcut paste uses the focus at delivery time. Recovery never reconstructs an automatic paste.

use super::overlap::{Begin, Choice, DecisionError, Delivery, Overlap, Pair};
use super::{CaptureOrigin, Update};
use platform_actions::{Fallback, Insertion};
use std::{
    collections::BTreeMap,
    io,
    sync::mpsc::Sender,
};
#[cfg(any(test, feature = "workspace-ui"))]
use std::sync::mpsc::Receiver;
#[cfg(any(test, feature = "workspace-ui"))]
use super::stream_text::StreamText;

/// Exact ASR job keys. Sending a paste shortcut cannot confirm delivery.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum StartedDelivery {
    Clipboard(String),
    CurrentFocus(String),
    /// No automatic writing destination belongs to this adapter (e.g. HUD or Notes). Other stages may still require delivery.
    NoDestination,
    /// Preserve the existing requirement. A repeated notification cannot relax the release gate.
    DuplicateOrStale,
}

#[derive(Clone, Copy)]
struct ClipboardRequest {
    order: u64,
    direct: bool,
    paste_current: bool,
}

pub(super) struct TakeDelivery {
    overlap: Overlap,
    paste_text: fn(&str) -> Insertion,
    order: u64,
    choices: Vec<Pair>,
    clipboard: BTreeMap<String, ClipboardRequest>,
    last_clipboard_order: u64,
    last_live: (String, String),
    #[cfg(any(test, feature = "workspace-ui"))]
    last_speaker_caption: Option<String>,
    home_preview: Option<String>,
    capturing_for_home: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    home_segments: Option<Receiver<String>>,
    #[cfg(any(test, feature = "workspace-ui"))]
    stream: Option<StreamText>,
    #[cfg(any(test, feature = "workspace-ui"))]
    type_text: fn(&str) -> Insertion,
    confirmed_jobs: Vec<String>,
    // Keep only source IDs so every read still observes the original per-take retention.
    pub(super) joined_groups: BTreeMap<String, Vec<String>>,
}

impl Default for TakeDelivery {
    fn default() -> Self {
        #[cfg(not(test))]
        return Self::new(platform_actions::paste_text);
        #[cfg(test)]
        Self::new(|_| panic!("an automatic test must supply its own paste action"))
    }
}

impl TakeDelivery {
    fn new(paste_text: fn(&str) -> Insertion) -> Self {
        Self {
            overlap: Overlap::default(),
            paste_text,
            order: 0,
            choices: Vec::new(),
            clipboard: BTreeMap::new(),
            last_clipboard_order: 0,
            last_live: Default::default(),
            #[cfg(any(test, feature = "workspace-ui"))]
            last_speaker_caption: None,
            home_preview: None,
            capturing_for_home: false,
            #[cfg(any(test, feature = "workspace-ui"))]
            home_segments: None,
            #[cfg(any(test, feature = "workspace-ui"))]
            stream: None,
            #[cfg(any(test, feature = "workspace-ui"))]
            type_text,
            confirmed_jobs: Vec::new(),
            joined_groups: BTreeMap::new(),
        }
    }

    pub(super) fn started(
        &mut self,
        id: &str,
        mode: &str,
        origin: CaptureOrigin,
        auto_copy: bool,
        auto_paste: bool,
        ui: &Sender<Update>,
    ) -> StartedDelivery {
        let job = format!("take-{id}");
        if self.clipboard.contains_key(&job) {
            return StartedDelivery::DuplicateOrStale;
        }
        self.order = self.order.saturating_add(1);
        let begin = self.overlap.begin(self.order, &job, mode, origin);
        if begin == Begin::DuplicateOrStale {
            return StartedDelivery::DuplicateOrStale;
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        self.stream.take();
        let eligible = matches!(mode, "Dictation" | "Agentic");
        let paste_current = eligible && auto_paste && origin == CaptureOrigin::Shortcut;
        if eligible && (auto_copy || paste_current) {
            self.clipboard.insert(job.clone(), ClipboardRequest {
                order: self.order,
                direct: begin == Begin::Ineligible,
                paste_current,
            });
        }
        let requirement = if paste_current {
            StartedDelivery::CurrentFocus(job.clone())
        } else if eligible && auto_copy {
            StartedDelivery::Clipboard(job.clone())
        } else {
            StartedDelivery::NoDestination
        };
        self.capturing_for_home = eligible && origin == CaptureOrigin::Home;
        self.last_live = Default::default();
        #[cfg(any(test, feature = "workspace-ui"))]
        self.speaker_caption(None, ui);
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

    pub(super) fn started_audio_only(&mut self, ui: &Sender<Update>) {
        // There is no transcript to append. Keep earlier Home finals independent of this take while it owns the live HUD.
        self.capturing_for_home = false;
        self.last_live = Default::default();
        #[cfg(any(test, feature = "workspace-ui"))]
        self.speaker_caption(None, ui);
        self.caption((String::new(), "Transcription unavailable".into()), ui);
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
    pub(super) fn speaker_caption(&mut self, caption: Option<String>, ui: &Sender<Update>) {
        if self.last_speaker_caption != caption {
            let _ = ui.send(Update::HudSpeakerCaption(caption.clone()));
            self.last_speaker_caption = caption;
        }
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    pub(super) fn watch_home_segments(&mut self, committed: Receiver<String>) {
        if self.home_preview.is_some() {
            self.home_segments = Some(committed);
        }
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    pub(super) fn watch_stream(&mut self, job: String, committed: Receiver<String>, allow_partial: bool) {
        self.stream = Some(StreamText::new(job, committed, allow_partial));
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    pub(super) fn flush_stream(&mut self, ui: &Sender<Update>) {
        if let Some(stream) = &mut self.stream {
            Self::notice(ui, stream.flush(self.type_text).into());
        }
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    pub(super) fn finish_stream(&mut self, job: &str, final_text: Option<&str>) -> &'static str {
        if self.stream.as_ref().is_some_and(|stream| stream.owns(job)) {
            let stream = self.stream.take().expect("checked stream owner");
            if let Some(text) = final_text {
                return stream.finish(text, self.type_text);
            }
        }
        ""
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

    #[cfg(any(test, feature = "workspace-ui"))]
    pub(super) fn awaits_delivery(&self, id: &str) -> bool {
        self.overlap.contains(id) || self.clipboard.contains_key(id)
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
            if request.paste_current {
                // Every requested paste must use this take's text, even if a newer take finished first.
                let result = (self.paste_text)(&text);
                if result == Insertion::Fallback(Fallback::ClipboardUnavailable) {
                    return " Clipboard unavailable. Select or save the transcript manually.".into();
                }
                // Confirm the clipboard write only; the destination may process the keyboard event later or ignore it.
                self.last_clipboard_order = self.last_clipboard_order.max(request.order);
                self.confirmed_jobs.push(job.to_owned());
                return match result {
                    Insertion::Submitted => " Copied to clipboard. Paste shortcut sent.",
                    Insertion::Fallback(_) => " The desktop did not accept the paste shortcut. Paste manually from the clipboard.",
                    Insertion::Unconfirmed => " Paste shortcut was not fully sent. Check the focused field before pasting manually.",
                }.into();
            }
            let (feedback, copied) = self.copy_automatic(Some(request.order), &text, &mut copy);
            if copied {
                self.confirmed_jobs.push(job.to_owned());
            }
            return feedback;
        }
        let silent = text.trim().is_empty();
        let commands = self.overlap.finish(job, text);
        if silent && !self.overlap.contains(job) {
            self.clipboard.remove(job);
        }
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
            .filter(|pair| self.choices.contains(pair))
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
        #[cfg(any(test, feature = "workspace-ui"))]
        self.finish_stream(job, None);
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
        self.publish_choices(ui, false);
        Self::notice(ui, self.dispatch(commands, ui, copy));
    }

    pub(super) fn text_expired(
        &mut self,
        jobs: &[String],
        ui: &Sender<Update>,
        copy: impl FnMut(&str) -> io::Result<()>,
    ) {
        for job in jobs {
            self.clipboard.remove(job);
            if self.home_preview.as_deref() == Some(job) {
                self.clear_home_preview();
            }
        }
        self.joined_groups.retain(|_, members| !members.iter().any(|id| jobs.contains(id)));
        // Remove all expired members before releasing anyone: detaching one could unblock another.
        let commands = self.overlap.expire(jobs);
        self.publish_choices(ui, false);
        Self::notice(ui, self.dispatch(commands, ui, copy));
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
        self.write_clipboard(order, text, copy)
    }

    fn write_clipboard(
        &mut self,
        order: u64,
        text: &str,
        copy: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> (String, bool) {
        if copy(text).is_ok() {
            self.last_clipboard_order = self.last_clipboard_order.max(order);
            (" Copied to clipboard.".into(), true)
        } else {
            (" Clipboard unavailable. Use Copy on the transcript to retry.".into(), false)
        }
    }

    fn dispatch(
        &mut self,
        commands: Vec<Delivery>,
        ui: &Sender<Update>,
        mut copy: impl FnMut(&str) -> io::Result<()>,
    ) -> String {
        let mut feedback = String::new();
        for Delivery {
            jobs,
            text,
            parts,
        } in commands
        {
            // The state machine consumed every authorization before returning the owned commands.
            let mut authorized = Vec::new();
            let mut newest = None;
            for (job, part) in jobs.iter().zip(parts) {
                if let Some(request) = self.clipboard.remove(job) {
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
            let copied_all = copied && authorized.len() == jobs.len();
            if jobs.len() > 1 {
                self.joined_groups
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
        }
        feedback
    }
}

#[cfg(all(feature = "workspace-ui", not(test)))]
fn type_text(text: &str) -> Insertion {
    platform_actions::type_text(text)
}

#[cfg(test)]
fn type_text(_: &str) -> Insertion {
    panic!("automatic delivery tests must supply an isolated input action");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn no_paste(_: &str) -> Insertion {
        panic!("unexpected paste")
    }
    fn no_copy(_: &str) -> io::Result<()> {
        panic!("unexpected clipboard write")
    }

    #[test]
    fn new_capture_revokes_old_typing_without_replaying_the_final() {
        let (ui, _) = mpsc::channel();
        let (send, receive) = mpsc::channel();
        let mut delivery = TakeDelivery::new(no_paste);
        delivery.type_text = |text| {
            assert_eq!(text, "Already sent");
            Insertion::Submitted
        };
        delivery.started("old", "Dictation", CaptureOrigin::Shortcut, false, false, &ui);
        delivery.watch_stream("take-old".into(), receive, true);
        send.send("Already sent".into()).unwrap();
        delivery.flush_stream(&ui);

        delivery.started("new", "Dictation", CaptureOrigin::Shortcut, false, false, &ui);
        assert!(send.send("Never send this after new capture".into()).is_err());
        assert!(delivery.finish_stream("take-old", Some("Already sent late tail")).is_empty());
        delivery.finished("take-old", "Already sent late tail".into(), &ui, no_copy);
    }

    #[test]
    fn blocked_stream_still_copies_the_complete_final_when_enabled() {
        let (ui, _) = mpsc::channel();
        let (send, receive) = mpsc::channel();
        let mut delivery = TakeDelivery::new(no_paste);
        delivery.type_text = |_| Insertion::Fallback(Fallback::InputBlocked);
        delivery.started("blocked", "Dictation", CaptureOrigin::Shortcut, true, false, &ui);
        delivery.watch_stream("take-blocked".into(), receive, true);
        send.send("Opening words".into()).unwrap();
        delivery.flush_stream(&ui);

        delivery.type_text = |_| panic!("a blocked stream must not submit the final");
        let final_text = "Opening words and ending";
        assert!(delivery.finish_stream("take-blocked", Some(final_text)).contains("stopped"));
        let mut copied = Vec::new();
        delivery.finished("take-blocked", final_text.into(), &ui, |text| {
            copied.push(text.to_owned());
            Ok(())
        });
        assert_eq!(copied, [final_text]);
    }

    #[test]
    fn clipboard_paste_uses_this_takes_text_even_without_an_original_field() {
        use std::cell::RefCell;
        thread_local! { static ACTIONS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) }; }
        let (ui, _) = mpsc::channel();
        let copy = |text: &str| {
            ACTIONS.with_borrow_mut(|actions| actions.push(text.into()));
            Ok(())
        };
        let mut service = TakeDelivery::new(|text| {
            if text == "Unavailable" {
                return Insertion::Fallback(Fallback::ClipboardUnavailable);
            }
            ACTIONS.with_borrow_mut(|actions| actions.extend([text.into(), "paste".into()]));
            Insertion::Submitted
        });

        service.started("without-ticket", "Dictation", CaptureOrigin::Shortcut, false, true, &ui);
        service.finished("take-without-ticket", "Final words".into(), &ui, no_copy);
        service.finished("take-without-ticket", "Duplicate".into(), &ui, no_copy);
        assert_eq!(ACTIONS.take(), ["Final words", "paste"]);
        assert_eq!(service.drain_confirmed_jobs(), ["take-without-ticket"]);

        service.started("copy-only", "Dictation", CaptureOrigin::Shortcut, true, false, &ui);
        service.finished("take-copy-only", "Copy only".into(), &ui, copy);
        assert_eq!(ACTIONS.take(), ["Copy only"]);
        assert_eq!(service.drain_confirmed_jobs(), ["take-copy-only"]);

        service.started("failed-copy", "Dictation", CaptureOrigin::Shortcut, true, true, &ui);
        service.finished("take-failed-copy", "Unavailable".into(), &ui, no_copy);
        assert!(ACTIONS.take().is_empty());
        assert!(service.drain_confirmed_jobs().is_empty());

        service.started("older", "Dictation", CaptureOrigin::Shortcut, false, true, &ui);
        service.started("newer", "Agentic", CaptureOrigin::Shortcut, false, true, &ui);
        service.finished("take-newer", "Newer".into(), &ui, no_copy);
        service.finished("take-older", "Older".into(), &ui, no_copy);
        assert_eq!(ACTIONS.take(), ["Newer", "paste", "Older", "paste"]);
    }

    #[test]
    fn appending_home_takes_copies_only_the_part_that_authorized_it() {
        let (ui, events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_paste);
        service.started("private", "Dictation", CaptureOrigin::Home, false, true, &ui);
        service.started("copy", "Dictation", CaptureOrigin::Home, true, true, &ui);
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
        let mut delivery = TakeDelivery::new(no_paste);
        let (ui, events) = mpsc::channel();
        let (segments, committed) = mpsc::channel();
        delivery.started("first", "Dictation", CaptureOrigin::Home, true, true, &ui);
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

        delivery.started("second", "Dictation", CaptureOrigin::Hud, false, true, &ui);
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

        delivery.started("third", "Dictation", CaptureOrigin::Home, true, true, &ui);
        let (segments, committed) = mpsc::channel();
        delivery.watch_home_segments(committed);
        delivery.started("fourth", "Dictation", CaptureOrigin::Home, true, true, &ui);
        assert!(segments.send("Stale Home text.".into()).is_err());
        delivery.flush_home_segments(&ui);
        assert!(!events.try_iter().any(|event| matches!(event, Update::HomeLive { .. })));
    }

    #[test]
    fn user_choice_releases_raw_home_group_once_without_aliasing_a_history_result() {
        let mut service = TakeDelivery::new(no_paste);
        let (ui, events) = mpsc::channel();
        service.started("a", "Dictation", CaptureOrigin::Home, true, true, &ui);
        service.started("b", "Agentic", CaptureOrigin::Home, true, true, &ui);
        assert!(!events.try_iter().any(|e| matches!(e, Update::OverlapChoices(pairs) if !pairs.is_empty())));
        service.choose("1", "2", true, &ui, no_copy);
        service.finished("take-b", "second\r\n".into(), &ui, no_copy);
        let choices = events.try_iter().find_map(|e| match e {
            Update::OverlapChoices(pairs) if !pairs.is_empty() => Some(pairs),
            _ => None,
        });
        assert_eq!(choices, Some(vec![("1".into(), "2".into())]));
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
            let mut service = TakeDelivery::new(no_paste);
            let (ui, events) = mpsc::channel();
            service.started("first", "Dictation", CaptureOrigin::Home, true, true, &ui);
            service.started("next", "Dictation", CaptureOrigin::Home, true, true, &ui);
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
    fn successful_append_remains_available_after_a_third_final() {
        let (ui, _events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_paste);
        for id in ["a", "b"] {
            service.started(id, "Dictation", CaptureOrigin::Home, true, true, &ui);
        }
        service.finished("take-a", "one".into(), &ui, no_copy);
        service.finished("take-b", "two".into(), &ui, no_copy);
        service.started("c", "Dictation", CaptureOrigin::Home, true, true, &ui);
        service.finished("take-c", "three".into(), &ui, no_copy);
        let mut sent = Vec::new();
        service.choose("1", "2", true, &ui, |text| {
            sent.push(text.to_owned());
            Ok(())
        });
        assert_eq!(sent, ["one two", "three"]);
        assert_eq!(service.joined_groups.get("joined-take-a").unwrap(), &["take-a", "take-b"]);
    }

    #[test]
    fn expiry_removes_every_expired_word_before_releasing_a_surviving_take() {
        let (ui, events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_paste);
        for id in ["a", "b", "c"] {
            service.started(id, "Dictation", CaptureOrigin::Home, true, true, &ui);
        }
        for (job, text) in [("take-a", "expired A"), ("take-b", "expired B"), ("take-c", "keep C")] {
            service.finished(job, text.into(), &ui, no_copy);
        }
        service.choose("1", "2", true, &ui, no_copy); // Waits for C's choice before dispatch.
        let mut sent = Vec::new();
        service.text_expired(&["take-a".into(), "take-b".into()], &ui, |text| {
            sent.push(text.to_owned());
            Ok(())
        });
        service.choose("2", "3", true, &ui, no_copy);
        assert_eq!(sent, ["keep C"]);
        assert_eq!(service.drain_confirmed_jobs(), ["take-c"]);
        assert!(service.joined_groups.is_empty());
        let finals: Vec<_> = events.try_iter().filter_map(|event| match event {
            Update::HomeFinal { text, .. } => Some(text),
            _ => None,
        }).collect();
        assert_eq!(finals, ["keep C"]);
    }

    #[test]
    fn keep_separate_for_ready_takes_does_not_replace_a_third_live_home_preview() {
        let (ui, events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_paste);
        service.started("one", "Dictation", CaptureOrigin::Home, true, true, &ui);
        service.started("two", "Dictation", CaptureOrigin::Home, true, true, &ui);
        service.finished("take-one", "older".into(), &ui, no_copy);
        service.finished("take-two", "second".into(), &ui, no_copy);
        service.started("three", "Dictation", CaptureOrigin::Home, true, true, &ui);
        service.caption(("newer preview".into(), "listening".into()), &ui);
        let mut copied = Vec::new();
        service.choose("1", "2", false, &ui, |text| {
            copied.push(text.to_owned());
            Ok(())
        });
        assert_eq!(copied, ["older", "second"]);
        assert!(
            !events
                .try_iter()
                .any(|event| matches!(event, Update::HomeFinal { .. }))
        );
        service.finished("take-three", "newer final".into(), &ui, |text| {
            assert_eq!(text, "newer final");
            Ok(())
        });
        assert!(events.try_iter().any(|e| matches!(e, Update::HomeFinal { id, text, copied: true } if id == "take-three" && text == "newer final")));
    }

    #[test]
    fn confirmed_jobs_follow_actual_home_copy_after_out_of_order_choices_and_finals() {
        let (ui, _events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_paste);
        for id in ["a", "b", "c"] {
            service.started(id, "Dictation", CaptureOrigin::Home, true, true, &ui);
        }
        service.finished("take-c", "third".into(), &ui, no_copy);
        service.choose("2", "3", true, &ui, no_copy);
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
    fn start_requirement_names_exact_jobs_for_copy_and_paste() {
        let (ui, _events) = mpsc::channel();
        let mut service = TakeDelivery::new(no_paste);
        assert_eq!(
            service.started("home", "Agentic", CaptureOrigin::Home, true, true, &ui),
            StartedDelivery::Clipboard("take-home".into())
        );
        assert_eq!(
            service.started("home", "Dictation", CaptureOrigin::Shortcut, false, true, &ui),
            StartedDelivery::DuplicateOrStale
        );
        assert_eq!(
            service.started("field", "Dictation", CaptureOrigin::Shortcut, false, true, &ui),
            StartedDelivery::CurrentFocus("take-field".into())
        );
        assert_eq!(
            service.started("agentic", "Agentic", CaptureOrigin::Shortcut, false, true, &ui),
            StartedDelivery::CurrentFocus("take-agentic".into())
        );
        assert_eq!(
            service.started("paste-off", "Dictation", CaptureOrigin::Shortcut, false, false, &ui),
            StartedDelivery::NoDestination
        );
        assert_eq!(
            service.started("private", "Dictation", CaptureOrigin::Hud, false, true, &ui),
            StartedDelivery::NoDestination
        );
        assert_eq!(
            service.started("notes", "Notes", CaptureOrigin::Shortcut, false, true, &ui),
            StartedDelivery::NoDestination
        );
        for job in ["take-paste-off", "take-private", "take-notes", "unknown-job"] {
            service.finished(job, "No automatic delivery".into(), &ui, no_copy);
        }
        assert!(service.drain_confirmed_jobs().is_empty());
    }

    #[test]
    fn one_decision_releasing_two_separate_copies_receipts_only_the_successful_one() {
        let (ui, _events) = mpsc::channel();
        for accepted in ["first", "second"] {
            let mut service = TakeDelivery::new(no_paste);
            service.started("one", "Dictation", CaptureOrigin::Home, true, true, &ui);
            service.started("two", "Dictation", CaptureOrigin::Home, true, true, &ui);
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
        let mut service = TakeDelivery::new(no_paste);
        service.started("survivor", "Dictation", CaptureOrigin::Home, true, true, &ui);
        service.started("cancelled", "Agentic", CaptureOrigin::Home, true, true, &ui);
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
