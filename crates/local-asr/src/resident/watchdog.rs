use std::time::{Duration, Instant};

pub(super) struct RecognitionDeadline {
    end: Instant,
    budget: Duration,
    completed: u64,
}

impl RecognitionDeadline {
    pub(super) fn new(now: Instant, budget: Duration) -> Self {
        Self { end: now + budget, budget, completed: 0 }
    }

    pub(super) fn end(&self) -> Instant {
        self.end
    }

    pub(super) fn progress(&mut self, now: Instant, completed: u64) {
        if now < self.end && completed > self.completed {
            self.completed = completed;
            self.end = now + self.budget;
        }
    }

    pub(super) fn stalled(&self) -> bool {
        self.completed != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_advancing_native_work_can_keep_a_decode_alive() {
        let start = Instant::now();
        let seconds = Duration::from_secs;
        let mut deadline = RecognitionDeadline::new(start, seconds(5));
        deadline.progress(start + seconds(1), 0);
        assert_eq!(deadline.end(), start + seconds(5));
        assert!(!deadline.stalled(), "a silent request has no measurable computational stall");
        deadline.progress(start + seconds(3), 7);
        assert_eq!(deadline.end(), start + seconds(8));
        assert!(deadline.stalled());
        deadline.progress(start + seconds(4), 7);
        deadline.progress(start + seconds(6), 4);
        assert_eq!(deadline.end(), start + seconds(8));
        deadline.progress(start + seconds(8), 9);
        assert_eq!(deadline.end(), start + seconds(8), "late packets cannot revive a timed-out request");
    }
}
