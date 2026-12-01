//! Single-use assembly for overlapping live results shown in Home. Shortcut dictation pastes each result independently as it finishes.

use super::CaptureOrigin;
use std::collections::VecDeque;
use std::ops::Range;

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
pub struct Delivery {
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

#[derive(Default)]
pub struct Overlap {
    takes: VecDeque<Take>,
    last_start: Option<u64>,
}

impl Overlap {
    fn pop_ready(&mut self) -> Option<Delivery> {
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
            jobs,
            text,
            parts,
        })
    }

    pub fn begin(
        &mut self,
        order: u64,
        job: &str,
        mode: &str,
        origin: CaptureOrigin,
    ) -> Begin {
        if self.last_start.is_some_and(|last| order <= last) {
            return Begin::DuplicateOrStale;
        }
        self.last_start = Some(order);
        if self.find_job(job).is_some() {
            return Begin::DuplicateOrStale;
        }
        if origin != CaptureOrigin::Home || !matches!(mode, "Dictation" | "Agentic") {
            return Begin::Ineligible;
        }
        let predecessor = self.takes.back()
            .filter(|take| take.text.is_none())
            .map(|take| take.order);
        self.takes.push_back(Take {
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
        self.takes.iter().zip(self.takes.iter().skip(1))
            // Hold the pairing from Start, but ask only once the later transcript is ready.
            .filter(|(_, later)| later.link == Link::Ask && later.text.is_some())
            .map(|(earlier, later)| Pair { earlier: earlier.order, later: later.order })
            .collect()
    }

    pub fn decide(&mut self, pair: Pair, choice: Choice) -> Result<Vec<Delivery>, DecisionError> {
        let child = self.takes.iter().position(|take| take.order == pair.later)
            .ok_or(DecisionError::PairUnavailable)?;
        if child == 0 || self.takes[child - 1].order != pair.earlier {
            return Err(DecisionError::PairUnavailable);
        }
        let link = &mut self.takes[child].link;
        if *link != Link::Ask {
            return Err(DecisionError::AlreadyDecided);
        }
        *link = match choice {
            Choice::Append => Link::Append,
            Choice::KeepSeparate => Link::Separate,
        };
        Ok(self.release_ready())
    }

    fn find_job(&self, job: &str) -> Option<usize> {
        self.takes.iter().position(|take| take.job == job)
    }

    pub fn contains(&self, job: &str) -> bool {
        self.find_job(job).is_some()
    }

    #[must_use = "execute released deliveries exactly once"]
    pub fn finish(&mut self, job: &str, text: String) -> Vec<Delivery> {
        let Some(pos) = self.find_job(job) else {
            return Vec::new();
        };
        if self.takes[pos].text.is_some() {
            return Vec::new();
        }
        if text.trim().is_empty() {
            return self.remove(pos);
        }
        self.takes[pos].text = Some(text);
        self.release_ready()
    }

    /// A late worker error cannot discard an already accepted final.
    #[must_use = "execute released deliveries exactly once"]
    pub fn failed(&mut self, job: &str) -> Vec<Delivery> {
        let Some(pos) = self.find_job(job) else {
            return Vec::new();
        };
        if self.takes[pos].text.is_some() {
            return Vec::new();
        }
        self.remove(pos)
    }

    #[must_use = "execute released deliveries exactly once"]
    pub fn cancel(&mut self, job: &str) -> Vec<Delivery> {
        let Some(pos) = self.find_job(job) else {
            return Vec::new();
        };
        self.remove(pos)
    }

    #[must_use = "execute released deliveries exactly once"]
    pub fn expire(&mut self, jobs: &[String]) -> Vec<Delivery> {
        for job in jobs {
            if let Some(pos) = self.find_job(job) {
                self.detach(pos);
            }
        }
        self.release_ready()
    }

    fn remove(&mut self, pos: usize) -> Vec<Delivery> {
        self.detach(pos);
        self.release_ready()
    }

    fn detach(&mut self, pos: usize) {
        self.takes.remove(pos);
        if let Some(successor) = self.takes.get_mut(pos) {
            // Its prompt or consent named the removed take, not the new neighbor.
            successor.link = Link::Separate;
        }
    }

    fn release_ready(&mut self) -> Vec<Delivery> {
        let mut commands = Vec::new();
        while let Some(command) = self.pop_ready() {
            commands.push(command);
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

    fn home(state: &mut Overlap, order: u64, job: &str) -> Begin {
        state.begin(order, job, "Dictation", CaptureOrigin::Home)
    }

    fn texts(commands: Vec<Delivery>) -> Vec<String> {
        commands.into_iter().map(|command| command.text).collect()
    }

    #[test]
    fn a_second_home_start_records_a_decision_without_blocking_start() {
        let mut state = Overlap::default();
        assert_eq!(
            state.begin(1, "take-a", "Dictation", CaptureOrigin::Home),
            Begin::Independent
        );
        assert_eq!(
            state.begin(2, "take-b", "Agentic", CaptureOrigin::Home),
            Begin::Ask(Pair {
                earlier: 1,
                later: 2
            })
        );
    }

    #[test]
    fn both_finals_wait_for_consent_then_emit_once_with_original_formatting() {
        let mut state = Overlap::default();
        home(&mut state, 1, "first");
        home(&mut state, 2, "second");
        assert!(state.finish("first", "first\r\nline".into()).is_empty());
        assert!(state.finish("second", "second\n".into()).is_empty());
        assert!(state.finish("first", "replacement".into()).is_empty());
        assert!(state.failed("first").is_empty());
        let commands = state.decide(pair(1, 2), Choice::Append).unwrap();
        assert_eq!(commands.len(), 1);
        let command = &commands[0];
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
        let mut state = Overlap::default();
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
        let mut state = Overlap::default();
        home(&mut state, 1, "home");
        for (i, (mode, origin)) in [
            ("Dictation", CaptureOrigin::Hud),
            ("Agentic", CaptureOrigin::Shortcut),
            ("Notes", CaptureOrigin::Home),
            ("Meeting", CaptureOrigin::Shortcut),
            ("Lecture", CaptureOrigin::Home),
        ]
        .into_iter()
        .enumerate()
        {
            let job = format!("private-{i}");
            assert_eq!(
                state.begin(2 + i as u64, &job, mode, origin),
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
    fn cancelling_the_middle_never_turns_consent_for_b_into_consent_for_a() {
        let mut state = Overlap::default();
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
                let mut state = Overlap::default();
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
        let mut state = Overlap::default();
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
        let mut state = Overlap::default();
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
                let mut state = Overlap::default();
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
