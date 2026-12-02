use platform_actions::{Fallback, Insertion};
use std::sync::mpsc::Receiver;

const MAX_STREAM_BYTES: usize = 64 * 1024;
const MAX_INPUT_BYTES: usize = 4096;

pub(super) struct StreamText {
    job: String,
    segments: Receiver<String>,
    sent: String,
    allow_partial: bool,
    failed: bool,
}

impl StreamText {
    pub(super) fn new(job: String, segments: Receiver<String>, allow_partial: bool) -> Self {
        Self { job, segments, sent: String::new(), allow_partial, failed: false }
    }

    pub(super) fn owns(&self, job: &str) -> bool {
        self.job == job
    }

    pub(super) fn flush(&mut self, mut insert: impl FnMut(&str) -> Insertion) -> &'static str {
        for segment in self.segments.try_iter() {
            if !self.allow_partial || self.failed {
                continue;
            }
            let segment = segment.trim();
            if segment.is_empty() {
                continue;
            }
            let separator = if self.sent.is_empty() { "" } else { " " };
            if self.sent.len() + separator.len() + segment.len() > MAX_STREAM_BYTES {
                self.failed = true;
                return "Live typing reached its size limit. The complete transcript remains available.";
            }
            let delta = format!("{separator}{segment}");
            let feedback = submit(&delta, !self.sent.is_empty(), &mut insert);
            if !feedback.is_empty() {
                self.failed = true;
                return feedback;
            }
            self.sent.push_str(&delta);
        }
        ""
    }

    pub(super) fn finish(self, final_text: &str, mut insert: impl FnMut(&str) -> Insertion) -> &'static str {
        if self.failed {
            return " Live typing stopped before completion.";
        }
        let final_text = final_text.trim();
        let suffix = if self.sent.is_empty() {
            final_text
        } else {
            let Some(suffix) = final_text.strip_prefix(&self.sent)
                .filter(|suffix| suffix.is_empty() || suffix.starts_with(char::is_whitespace))
            else {
                return " The final differs from text already sent; the focused field was not edited again.";
            };
            suffix
        };
        let feedback = submit(suffix, !self.sent.is_empty(), &mut insert);
        if !feedback.is_empty() {
            feedback
        } else if final_text.is_empty() {
            ""
        } else {
            " Text input sent to the focused field."
        }
    }
}

fn submit(mut text: &str, mut submitted: bool, insert: &mut impl FnMut(&str) -> Insertion) -> &'static str {
    const PARTIAL_INPUT: &str = " Direct text input may have been partial. Check the focused field before copying the transcript.";
    while !text.is_empty() {
        let (chunk, rest) = text.split_at(text.floor_char_boundary(MAX_INPUT_BYTES));
        match insert(chunk) {
            Insertion::Submitted => {
                submitted = true;
                text = rest;
            }
            Insertion::Fallback(_) if submitted => return PARTIAL_INPUT,
            Insertion::Fallback(Fallback::UnsupportedPlatform) => return " Direct text input is unavailable in this desktop session.",
            Insertion::Fallback(_) => return " The desktop blocked direct text input.",
            Insertion::Unconfirmed => return PARTIAL_INPUT,
        }
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn sends_committed_words_then_only_the_verified_suffix() {
        let (send, receive) = mpsc::channel();
        let mut stream = StreamText::new("take-first".into(), receive, true);
        let mut sent = Vec::new();
        let mut input = |text: &str| {
            sent.push(text.to_owned());
            Insertion::Submitted
        };
        send.send("café".into()).unwrap();
        assert!(stream.flush(&mut input).is_empty());
        send.send(" déja ".into()).unwrap();
        assert!(stream.flush(&mut input).is_empty());
        assert!(stream.owns("take-first"));
        assert!(!stream.owns("take-second"));
        let _ = stream.finish("café déja vu", &mut input);
        assert_eq!(sent, ["café", " déja", " vu"]);
    }

    #[test]
    fn never_retypes_an_uncertain_or_disputed_prefix() {
        let (send, receive) = mpsc::channel();
        let mut stream = StreamText::new("take-first".into(), receive, true);
        send.send("car".into()).unwrap();
        stream.flush(|_| Insertion::Submitted);
        assert!(!stream.finish("cart again", |_| panic!("cannot overwrite sent text")).is_empty());

        let (send, receive) = mpsc::channel();
        let mut stream = StreamText::new("take-second".into(), receive, true);
        send.send("first".into()).unwrap();
        assert!(!stream.flush(|_| Insertion::Unconfirmed).is_empty());
        assert!(!stream.finish("first last", |_| panic!("partial submission must not be repeated")).is_empty());
    }

    #[test]
    fn stream_reports_partial_text_when_a_later_chunk_is_refused() {
        let (send, receive) = mpsc::channel();
        let mut stream = StreamText::new("take-first".into(), receive, true);
        let segment = format!("{}z", "a".repeat(MAX_INPUT_BYTES));
        send.send(segment.clone()).unwrap();
        let mut chunks = Vec::new();
        let notice = stream.flush(|chunk| {
            chunks.push(chunk.to_owned());
            if chunks.len() == 1 { Insertion::Submitted } else { Insertion::Fallback(Fallback::InputBlocked) }
        });
        assert_eq!(chunks, ["a".repeat(MAX_INPUT_BYTES), "z".into()]);
        assert!(notice.contains("partial"), "{notice}");
        stream.finish(&segment, |_| panic!("an accepted prefix must not be sent again"));
    }

    #[test]
    fn full_text_only_mode_uses_the_corrected_result() {
        let (send, receive) = mpsc::channel();
        let mut stream = StreamText::new("take-first".into(), receive, false);
        send.send("rough draft".into()).unwrap();
        assert!(stream.flush(|_| panic!("this take needs full-text processing")).is_empty());
        let _ = stream.finish("corrected draft", |text| {
            assert_eq!(text, "corrected draft");
            Insertion::Submitted
        });
    }

    #[test]
    fn complete_stream_is_not_replayed_when_final_arrives() {
        let (send, receive) = mpsc::channel();
        let mut stream = StreamText::new("take-first".into(), receive, true);
        send.send("finished words".into()).unwrap();
        stream.flush(|_| Insertion::Submitted);
        let _ = stream.finish("finished words", |_| panic!("the whole result already went out"));
    }
}
