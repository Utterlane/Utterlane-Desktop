//! Ephemeral routing for live Dictation and Agentic finals. History and recovery keep their own individual results; neither reconstructs these tickets.
//!
//! Controller splice points:
//! - Declare `pub mod overlap;` in `service.rs`. Keep one `Overlap<platform_actions::Target>` inside `TakeDelivery`. After a successful recorder start, call `begin` in capture order, using a monotonically increasing session ordinal and the final job key (`take-{id}`). Reuse that ordinal on duplicate notifications. Do not wait for a decision before starting capture.
//! - Publish `pending()` to the UI when it changes. Label the actions “Append to take N” and “Keep separate”; send back the exact `Pair` from that prompt. On `decide` error, display its message and refresh the list rather than selecting another predecessor. Neither target tickets nor text belong in UI decision messages, logs or persisted settings.
//! - Keep the existing live-caption policy and use `targets_external_field` for the HUD activation guard. On ASR success pass the corrected text to `finish` instead of calling the old final-delivery path. An empty or held final is not a clipboard success; do not overwrite a newer active Home preview with an older result. On stop without a queued final, queue/spawn/worker failure call `failed`; on actual cancel or discard call `cancel`. Use the same job key at every site. Notes, imports and explicit recovery never acquire tickets.
//! - Run all commands returned by `finish`, `failed`, `cancel` or `decide` in order, once. `Home` uses the existing clipboard/HomeFinal path; `Original` uses the checked `insert_text` against the supplied ticket, never the currently focused field. The first job identifies the combined delivery; individual committed results remain independent. Preserve the selectable text on failure/uncertainty and offer manual copy. Never feed these commands back into the queue. Drop this state on shutdown.

use super::CaptureOrigin;
use std::collections::VecDeque;
use std::ops::Range;

#[derive(Clone, PartialEq, Eq)]
pub enum Destination<T> {
    Home,
    Original(T),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub earlier: u64,
    pub later: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begin {
    /// No live predecessor for this destination. An already-issued delivery is never reopened.
    Independent,
    Ask(Pair),
    Ineligible,
    DuplicateOrStale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Append,
    KeepSeparate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionError {
    AlreadyDecided,
    /// The displayed pair no longer exists (e.g. older take issued or discarded). Never rebind to another predecessor. Offer manual copy if the user still wants to combine results.
    PairUnavailable,
}

impl std::fmt::Display for DecisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::AlreadyDecided => "The choice for these takes was already made.",
            Self::PairUnavailable => "These takes can no longer be joined. No text was resent. To combine them manually, copy the available results.",
        })
    }
}

/// Owned, single-use authorization for a delivery attempt. Intentionally neither Clone nor Debug.
pub struct Delivery<T> {
    pub destination: Destination<T>,
    pub jobs: Vec<String>,
    pub text: String,
    pub parts: Vec<Range<usize>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Separate,
    Ask,
    Append,
}

struct Take {
    order: u64,
    job: String,
    /// Relation to the immediately preceding live entry in this destination's start order.
    link: Link,
    text: Option<String>,
}

struct Lane<T> {
    destination: Destination<T>,
    takes: VecDeque<Take>,
}

impl<T: Clone> Lane<T> {
    fn pop_ready(&mut self) -> Option<Delivery<T>> {
        let mut count = 0;
        for take in &self.takes {
            if count > 0 {
                match take.link {
                    Link::Separate => break,
                    Link::Ask => return None,
                    Link::Append => (),
                }
            }
            take.text.as_ref()?;
            count += 1;
        }
        if count == 0 {
            return None;
        }

        // Once this prefix leaves the lane, no completion, retry or failed OS acknowledgment can reissue it.
        let mut jobs = Vec::with_capacity(count);
        let mut parts = Vec::with_capacity(count);
        let mut text = String::new();
        for take in self.takes.drain(..count) {
            let part = take.text.expect("all group members have a final");
            if !jobs.is_empty() {
                text.push(' ');
            }
            let start = text.len();
            text.push_str(&part);
            parts.push(start..text.len());
            jobs.push(take.job);
        }
        Some(Delivery {
            destination: self.destination.clone(),
            jobs,
            text,
            parts,
        })
    }
}

pub struct Overlap<T> {
    // The platform ticket exposes Eq, not a stable hash or public field identity. Store only destinations with outstanding work.
    lanes: Vec<Lane<T>>,
    last_start: Option<u64>,
}

impl<T> Default for Overlap<T> {
    fn default() -> Self {
        Self {
            lanes: Vec::new(),
            last_start: None,
        }
    }
}

impl<T: Eq + Clone> Overlap<T> {
    pub fn begin(
        &mut self,
        order: u64,
        job: &str,
        mode: &str,
        origin: CaptureOrigin,
        target: Option<T>,
    ) -> Begin {
        if self.last_start.is_some_and(|last| order <= last) {
            return Begin::DuplicateOrStale;
        }
        self.last_start = Some(order);
        if self.find_job(job).is_some() {
            return Begin::DuplicateOrStale;
        }
        let destination = match (mode, origin, target) {
            ("Dictation" | "Agentic", CaptureOrigin::Home, _) => Destination::Home,
            ("Dictation" | "Agentic", CaptureOrigin::Shortcut, Some(ticket)) => {
                Destination::Original(ticket)
            }
            _ => return Begin::Ineligible,
        };
        let index = self
            .lanes
            .iter()
            .position(|lane| lane.destination == destination);
        let lane = match index {
            Some(index) => &mut self.lanes[index],
            None => {
                self.lanes.push(Lane {
                    destination,
                    takes: VecDeque::new(),
                });
                self.lanes.last_mut().expect("just added lane")
            }
        };
        let predecessor = lane.takes.back().map(|take| take.order);
        lane.takes.push_back(Take {
            job: job.to_owned(),
            order,
            link: if predecessor.is_some() {
                Link::Ask
            } else {
                Link::Separate
            },
            text: None,
        });
        match predecessor {
            Some(earlier) => Begin::Ask(Pair {
                earlier,
                later: order,
            }),
            None => Begin::Independent,
        }
    }

    pub fn pending(&self) -> Vec<Pair> {
        let mut pairs = Vec::new();
        for lane in &self.lanes {
            for (earlier, later) in lane.takes.iter().zip(lane.takes.iter().skip(1)) {
                if later.link == Link::Ask {
                    pairs.push(Pair {
                        earlier: earlier.order,
                        later: later.order,
                    });
                }
            }
        }
        pairs.sort_unstable_by_key(|pair| pair.later);
        pairs
    }

    pub fn decide(
        &mut self,
        pair: Pair,
        choice: Choice,
    ) -> Result<Vec<Delivery<T>>, DecisionError> {
        for (index, lane) in self.lanes.iter_mut().enumerate() {
            let Some(child) = lane.takes.iter().position(|take| take.order == pair.later) else {
                continue;
            };
            if child == 0 || lane.takes[child - 1].order != pair.earlier {
                return Err(DecisionError::PairUnavailable);
            }
            let link = &mut lane.takes[child].link;
            if *link != Link::Ask {
                return Err(DecisionError::AlreadyDecided);
            }
            *link = match choice {
                Choice::Append => Link::Append,
                Choice::KeepSeparate => Link::Separate,
            };
            return Ok(self.release_ready(index));
        }
        Err(DecisionError::PairUnavailable)
    }

    fn find_job(&self, job: &str) -> Option<(usize, usize)> {
        self.lanes.iter().enumerate().find_map(|(index, lane)| {
            lane.takes
                .iter()
                .position(|take| take.job == job)
                .map(|pos| (index, pos))
        })
    }

    /// A verified external target is also the reason not to raise a new HUD over that recording.
    pub fn targets_external_field(&self, job: &str) -> bool {
        self.find_job(job).is_some_and(|(index, _)| {
            matches!(self.lanes[index].destination, Destination::Original(_))
        })
    }

    pub fn contains(&self, job: &str) -> bool {
        self.find_job(job).is_some()
    }

    #[must_use = "execute released deliveries exactly once"]
    pub fn finish(&mut self, job: &str, text: String) -> Vec<Delivery<T>> {
        let Some((index, pos)) = self.find_job(job) else {
            return Vec::new();
        };
        if self.lanes[index].takes[pos].text.is_some() {
            return Vec::new();
        }
        if text.trim().is_empty() {
            return self.remove(index, pos);
        }
        self.lanes[index].takes[pos].text = Some(text);
        self.release_ready(index)
    }

    /// A late worker error cannot discard an already accepted final.
    #[must_use = "execute released deliveries exactly once"]
    pub fn failed(&mut self, job: &str) -> Vec<Delivery<T>> {
        let Some((index, pos)) = self.find_job(job) else {
            return Vec::new();
        };
        if self.lanes[index].takes[pos].text.is_some() {
            return Vec::new();
        }
        self.remove(index, pos)
    }

    #[must_use = "execute released deliveries exactly once"]
    pub fn cancel(&mut self, job: &str) -> Vec<Delivery<T>> {
        let Some((index, pos)) = self.find_job(job) else {
            return Vec::new();
        };
        self.remove(index, pos)
    }

    fn remove(&mut self, index: usize, pos: usize) -> Vec<Delivery<T>> {
        let lane = &mut self.lanes[index];
        lane.takes.remove(pos);
        if let Some(successor) = lane.takes.get_mut(pos) {
            // Its prompt or consent named the removed take, not the new neighbor.
            successor.link = Link::Separate;
        }
        self.release_ready(index)
    }

    fn release_ready(&mut self, index: usize) -> Vec<Delivery<T>> {
        let lane = &mut self.lanes[index];
        let mut commands = Vec::new();
        while let Some(command) = lane.pop_ready() {
            commands.push(command);
        }
        if lane.takes.is_empty() {
            self.lanes.swap_remove(index);
        }
        commands
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(earlier: u64, later: u64) -> Pair {
        Pair { earlier, later }
    }

    fn home(state: &mut Overlap<u8>, order: u64, job: &str) -> Begin {
        state.begin(order, job, "Dictation", CaptureOrigin::Home, None)
    }

    fn texts(commands: Vec<Delivery<u8>>) -> Vec<String> {
        commands.into_iter().map(|command| command.text).collect()
    }

    #[test]
    fn a_second_home_start_records_a_decision_without_blocking_start() {
        let mut state = Overlap::<u8>::default();
        assert_eq!(
            state.begin(1, "take-a", "Dictation", CaptureOrigin::Home, None),
            Begin::Independent
        );
        assert_eq!(
            state.begin(2, "take-b", "Agentic", CaptureOrigin::Home, None),
            Begin::Ask(Pair {
                earlier: 1,
                later: 2
            })
        );
    }

    #[test]
    fn both_finals_wait_for_consent_then_emit_once_with_original_formatting() {
        let mut state = Overlap::<u8>::default();
        home(&mut state, 1, "first");
        home(&mut state, 2, "second");
        assert!(state.finish("first", "first\r\nline".into()).is_empty());
        assert!(state.finish("second", "second\n".into()).is_empty());
        assert!(state.finish("first", "replacement".into()).is_empty());
        assert!(state.failed("first").is_empty());
        let commands = state.decide(pair(1, 2), Choice::Append).unwrap();
        assert_eq!(commands.len(), 1);
        let command = &commands[0];
        assert!(matches!(command.destination, Destination::Home));
        assert_eq!(command.jobs, ["first", "second"]);
        assert_eq!(command.text, "first\r\nline second\n");
        // Whether the OS accepted, rejected, or timed out is unknown here. None authorizes replay.
        assert!(state.finish("second", "late".into()).is_empty());
        assert!(state.cancel("first").is_empty());
        assert_eq!(home(&mut state, 1, "first"), Begin::DuplicateOrStale);
        assert!(matches!(
            state.decide(pair(1, 2), Choice::KeepSeparate),
            Err(DecisionError::PairUnavailable)
        ));
        assert!(state.pending().is_empty());
    }

    #[test]
    fn keep_separate_releases_the_first_without_waiting_for_the_second_final() {
        let mut state = Overlap::<u8>::default();
        home(&mut state, 1, "first");
        home(&mut state, 2, "second");
        assert!(state.finish("first", "one".into()).is_empty());
        assert_eq!(
            texts(state.decide(pair(1, 2), Choice::KeepSeparate).unwrap()),
            ["one"]
        );
        assert_eq!(texts(state.finish("second", "two".into())), ["two"]);
    }

    #[test]
    fn ineligible_starts_have_no_final_and_do_not_join_home() {
        let mut state = Overlap::<u8>::default();
        home(&mut state, 1, "home");
        for (i, (mode, origin, ticket)) in [
            ("Dictation", CaptureOrigin::Hud, Some(7)),
            ("Agentic", CaptureOrigin::Shortcut, None),
            ("Notes", CaptureOrigin::Home, None),
            ("Meeting", CaptureOrigin::Shortcut, Some(7)),
            ("Lecture", CaptureOrigin::Home, None),
        ]
        .into_iter()
        .enumerate()
        {
            let job = format!("private-{i}");
            assert_eq!(
                state.begin(2 + i as u64, &job, mode, origin, ticket),
                Begin::Ineligible
            );
            assert!(state.finish(&job, "private".into()).is_empty());
        }
        assert!(state.pending().is_empty());
        assert_eq!(
            texts(state.finish("home", "home only".into())),
            ["home only"]
        );
    }

    #[test]
    fn independent_field_and_home_deliver_while_an_external_decision_is_pending() {
        let mut state = Overlap::default();
        let editor = (10, 12, 95); // Window, field, selection/caret; the real ticket defines Eq.
        let other_field = (10, 13, 95);
        let moved_caret = (10, 12, 99);
        let shortcut = CaptureOrigin::Shortcut;
        state.begin(1, "a", "Dictation", shortcut, Some(editor));
        assert_eq!(
            state.begin(2, "b", "Agentic", shortcut, Some(editor)),
            Begin::Ask(pair(1, 2))
        );
        assert!(state.finish("a", "held".into()).is_empty());
        assert!(state.targets_external_field("b"));
        for (order, ticket) in [(3, other_field), (4, moved_caret)] {
            let job = format!("other-{order}");
            assert_eq!(
                state.begin(order, &job, "Dictation", shortcut, Some(ticket)),
                Begin::Independent
            );
            let deliveries = state.finish(&job, "another field".into());
            assert_eq!(deliveries.len(), 1);
            assert!(matches!(deliveries[0].destination, Destination::Original(t) if t == ticket));
            assert_eq!(deliveries[0].text, "another field");
        }
        assert_eq!(
            state.begin(5, "home", "Agentic", CaptureOrigin::Home, Some(editor)),
            Begin::Independent
        );
        assert!(!state.targets_external_field("home"));
        let deliveries = state.finish("home", "home".into());
        assert!(matches!(deliveries[0].destination, Destination::Home));
        assert_eq!(state.pending(), [pair(1, 2)]);
        assert!(matches!(
            state.decide(pair(3, 2), Choice::Append),
            Err(DecisionError::PairUnavailable)
        ));
        assert!(state.decide(pair(1, 2), Choice::Append).unwrap().is_empty());
        let deliveries = state.finish("b", "here".into());
        assert_eq!(deliveries.len(), 1);
        assert!(matches!(deliveries[0].destination, Destination::Original(t) if t == editor));
        assert_eq!(deliveries[0].text, "held here");
    }

    #[test]
    fn pending_prompts_follow_global_start_order_without_cross_destination_edges() {
        let mut state = Overlap::<u8>::default();
        home(&mut state, 1, "one");
        state.begin(2, "two", "Agentic", CaptureOrigin::Shortcut, Some(7));
        state.begin(3, "three", "Dictation", CaptureOrigin::Shortcut, Some(7));
        home(&mut state, 4, "four");
        home(&mut state, 5, "five");
        assert_eq!(state.pending(), [pair(2, 3), pair(1, 4), pair(4, 5)]);
        assert!(matches!(
            state.decide(pair(3, 4), Choice::Append),
            Err(DecisionError::PairUnavailable)
        ));
        assert!(state.decide(pair(4, 5), Choice::Append).unwrap().is_empty());
        assert!(matches!(
            state.decide(pair(4, 5), Choice::KeepSeparate),
            Err(DecisionError::AlreadyDecided)
        ));
        assert_eq!(state.pending(), [pair(2, 3), pair(1, 4)]);
    }

    #[test]
    fn cancelling_the_middle_never_turns_consent_for_b_into_consent_for_a() {
        let mut state = Overlap::<u8>::default();
        home(&mut state, 1, "a");
        home(&mut state, 2, "b");
        home(&mut state, 3, "c");
        assert!(state.decide(pair(2, 3), Choice::Append).unwrap().is_empty());
        assert!(state.finish("c", "three".into()).is_empty());
        assert!(state.finish("a", "one".into()).is_empty());
        assert_eq!(texts(state.cancel("b")), ["one", "three"]);
        assert!(matches!(
            state.decide(pair(1, 2), Choice::Append),
            Err(DecisionError::PairUnavailable)
        ));
        assert!(state.cancel("b").is_empty());
        assert!(state.finish("b", "discarded".into()).is_empty());
    }

    #[test]
    fn failure_empty_final_and_explicit_discard_each_release_the_survivor() {
        for terminal in ["failed", "empty", "discard"] {
            for missing in ["first", "second"] {
                let mut state = Overlap::<u8>::default();
                home(&mut state, 1, "first");
                home(&mut state, 2, "second");
                assert!(state.decide(pair(1, 2), Choice::Append).unwrap().is_empty());
                let survivor = if missing == "first" {
                    "second"
                } else {
                    "first"
                };
                assert!(state.finish(survivor, "survivor".into()).is_empty());
                let output = match terminal {
                    "failed" => state.failed(missing),
                    "empty" => state.finish(missing, " \n".into()),
                    _ => state.cancel(missing),
                };
                assert_eq!(texts(output), ["survivor"]);
                assert!(state.finish(missing, "late".into()).is_empty());
            }
        }
    }

    #[test]
    fn a_late_append_after_issue_cannot_pull_the_older_text_back_into_a_new_take() {
        let mut state = Overlap::<u8>::default();
        home(&mut state, 1, "old");
        assert_eq!(
            texts(state.finish("old", "already submitted".into())),
            ["already submitted"]
        );
        assert_eq!(home(&mut state, 2, "new"), Begin::Independent);
        assert!(matches!(
            state.decide(pair(1, 2), Choice::Append),
            Err(DecisionError::PairUnavailable)
        ));
        assert_eq!(texts(state.finish("new", "new only".into())), ["new only"]);
    }

    #[test]
    fn discard_of_a_finished_but_held_take_revokes_its_delivery() {
        let mut state = Overlap::<u8>::default();
        home(&mut state, 1, "old");
        home(&mut state, 2, "new");
        assert!(state.finish("old", "keep".into()).is_empty());
        assert!(state.finish("new", "discard".into()).is_empty());
        assert_eq!(texts(state.cancel("new")), ["keep"]);
        assert!(state.finish("new", "stale completion".into()).is_empty());
        assert!(state.pending().is_empty());
    }

    #[test]
    fn three_takes_all_consent_combinations_and_completion_orders() {
        use Choice::{Append, KeepSeparate};

        #[derive(Clone, Copy, Debug)]
        enum Event {
            Final(&'static str),
            Decide(Pair, Choice),
        }

        fn visit_orders(events: &mut [Event], next: usize, check: &mut impl FnMut(&[Event])) {
            if next == events.len() {
                check(events);
                return;
            }
            for index in next..events.len() {
                events.swap(next, index);
                visit_orders(events, next + 1, check);
                events.swap(next, index);
            }
        }

        for (ab, bc, expected) in [
            (Append, Append, vec!["a b c"]),
            (Append, KeepSeparate, vec!["a b", "c"]),
            (KeepSeparate, Append, vec!["a", "b c"]),
            (KeepSeparate, KeepSeparate, vec!["a", "b", "c"]),
        ] {
            let mut events = [
                Event::Final("a"),
                Event::Final("b"),
                Event::Final("c"),
                Event::Decide(pair(1, 2), ab),
                Event::Decide(pair(2, 3), bc),
            ];
            visit_orders(&mut events, 0, &mut |order| {
                let mut state = Overlap::<u8>::default();
                for (index, job) in ["a", "b", "c"].iter().enumerate() {
                    home(&mut state, index as u64 + 1, job);
                }
                let mut output = Vec::new();
                for &event in order {
                    let commands = match event {
                        Event::Final(job) => state.finish(job, job.into()),
                        Event::Decide(pair, choice) => state.decide(pair, choice).unwrap(),
                    };
                    output.extend(texts(commands));
                }
                assert_eq!(output, expected, "{order:?}");
            });
        }
    }
}
