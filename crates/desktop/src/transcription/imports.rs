//! Import attempt control and progress metering (non-live queue surfaces).
//! Import jobs share cancellation/publication ownership and measured progress;
//! the live streaming pipeline lives in the sibling modules.

pub use self::import_progress::{
    ImportAudioProgress, import_queue_eta, import_queue_eta_at,
};
use self::import_progress::ImportMeter;
use crate::transcription::ImportTiming;
use local_asr::Cancellation;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Recognizing,
    Cancelled,
    Publishing,
}

#[derive(Debug, Default)]
struct ImportControl {
    phase: Phase,
    meeting_model: Option<PathBuf>,
    meeting_generation: u64,
    /// Whole-file accepted timing held only while this import attempt is alive in the controller; it is never written for text-off jobs.
    timing: Option<ImportTiming>,
}

/// One import's cancellation and publication share a decision point before any result is written.
#[derive(Clone, Debug, Default)]
pub struct ImportAttempt {
    control: Arc<Mutex<ImportControl>>,
    audio: Arc<Mutex<ImportMeter>>,
    changed: Arc<AtomicBool>,
    pub(crate) recognition: Cancellation,
}

impl ImportAttempt {
    pub fn new(total: Option<Duration>) -> Self {
        let run = Self::default();
        if let Some(total) = total {
            run.set_audio_total(total);
        }
        run
    }

    pub fn audio_progress(&self) -> ImportAudioProgress {
        self.audio.lock().expect("import meter").snapshot()
    }

    /// The attempt owns the choice before and during recognition. A late request cannot revive a cancelled import or alter one already saving.
    pub fn set_meeting_model(&self, model: Option<PathBuf>) -> bool {
        let mut control = self.control.lock().expect("import controls");
        if control.phase != Phase::Recognizing {
            return false;
        }
        if control.meeting_model != model {
            control.meeting_model = model;
            control.meeting_generation = control.meeting_generation.wrapping_add(1);
        }
        true
    }

    pub fn meeting_model(&self) -> Option<PathBuf> {
        self.control.lock().expect("import controls").meeting_model.clone()
    }

    /// Stable identity for one Meeting choice; label work from an earlier choice can never publish against a newer one.
    pub fn meeting_generation(&self) -> u64 {
        self.control.lock().expect("import controls").meeting_generation
    }

    /// True only for the model and generation that still own this file's Meeting choice.
    pub fn labels_current(&self, model: &Path, generation: u64) -> bool {
        let control = self.control.lock().expect("import controls");
        control.phase != Phase::Cancelled
            && control.meeting_generation == generation
            && control.meeting_model.as_deref() == Some(model)
    }

    /// Serialize optional-label publication with Cancel and Meeting changes. `None` means the request was superseded or cancelled before publication.
    pub fn publish_import_labels<T>(
        &self,
        model: &Path,
        generation: u64,
        publish: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let control = self.control.lock().expect("import controls");
        if control.phase == Phase::Cancelled
            || control.meeting_generation != generation
            || control.meeting_model.as_deref() != Some(model)
        {
            return Ok(None);
        }
        publish().map(Some)
    }

    /// True when the worker retained an accepted-word clock in bounded memory that covers the whole plain transcript.
    pub fn has_bound_clock(&self, plain: &str) -> bool {
        self.control
            .lock()
            .expect("import controls")
            .timing
            .as_ref()
            .is_some_and(|timing| timing.binds(plain))
    }

    pub(super) fn store_timing(&self, timing: Option<ImportTiming>) {
        self.control.lock().expect("import controls").timing = timing;
    }

    pub(super) fn timing(&self) -> Option<ImportTiming> {
        self.control.lock().expect("import controls").timing.clone()
    }

    pub fn take_progress_changed(&self) -> bool {
        self.take_progress_changed_at(Instant::now())
    }

    fn take_progress_changed_at(&self, now: Instant) -> bool {
        let changed = self.changed.swap(false, Ordering::AcqRel);
        let expired = self.audio.lock().expect("import meter").take_expired(now);
        changed || expired
    }

    pub fn pause_progress(&self, paused: bool) {
        self.update_audio(|audio| audio.pause(paused));
    }

    pub fn reset_rate(&self) {
        self.update_audio(ImportMeter::reset_rate);
    }

    pub(super) fn set_audio_total(&self, total: Duration) {
        self.update_audio(|audio| audio.set_total(total));
    }

    pub(super) fn report_decode_start(&self, processed: Duration) {
        self.update_audio(|audio| audio.start_decode(processed, Instant::now()));
    }

    pub(super) fn report_audio(&self, duration: Duration) {
        self.update_audio(|audio| audio.observe(duration, Instant::now()));
    }

    pub(super) fn reset_audio(&self) {
        self.update_audio(ImportMeter::reset);
    }

    pub(super) fn finish_audio(&self) {
        self.update_audio(ImportMeter::finish);
    }

    fn update_audio(&self, update: impl FnOnce(&mut ImportMeter)) {
        let mut audio = self.audio.lock().expect("import meter");
        let old = audio.snapshot();
        update(&mut audio);
        if audio.snapshot() != old {
            self.changed.store(true, Ordering::Release);
        }
    }

    pub fn cancel(&self) {
        {
            let mut control = self.control.lock().expect("import controls");
            if control.phase != Phase::Recognizing {
                return;
            }
            control.phase = Phase::Cancelled;
        }
        self.recognition.cancel();
    }

    pub fn cancelled(&self) -> bool {
        self.control.lock().expect("import controls").phase == Phase::Cancelled
    }

    pub fn publishing(&self) -> bool {
        self.control.lock().expect("import controls").phase == Phase::Publishing
    }

    pub fn shutdown(&self) {
        self.recognition.cancel();
    }

    pub(super) fn begin_publication(&self) -> io::Result<()> {
        let mut control = self.control.lock().expect("import controls");
        if control.phase != Phase::Recognizing {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "This import was cancelled before saving its result.",
            ));
        }
        control.phase = Phase::Publishing;
        self.changed.store(true, Ordering::Release);
        Ok(())
    }
}

/// Import progress surface and queue ETA. This is import queue progress, not
/// the removed live finishing-time planner.
pub mod import_progress {
    use crate::rate::{RateEstimate, estimate_expired, estimate_expiry};
    use local_asr::DecodeProgress;
    use std::time::{Duration, Instant};

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct ImportAudioProgress {
        pub processed: Option<Duration>,
        pub total: Option<Duration>,
        /// Recognition reached a verified EOF. Optional work and publication can still be pending.
        pub decoded: bool,
        /// Throughput measured from advancing decoder observations; ignored once its observation window expires.
        pub rate: Option<RateEstimate>,
        /// Monotone time of the last advancing observation or decoder window entry that refreshed the estimate.
        pub last_observation: Option<Instant>,
    }

    impl ImportAudioProgress {
        pub fn percent(self) -> Option<u8> {
            let total = self.total?.as_nanos();
            if total == 0 {
                return None;
            }
            let processed = self.processed.unwrap_or_default().as_nanos();
            let limit = if self.decoded { 100 } else { 99 };
            Some((100 * processed / total).min(limit) as u8)
        }

        fn pending_remaining(self) -> Option<(Duration, RateEstimate)> {
            if self.decoded {
                return None;
            }
            let remaining = self.total?.checked_sub(self.processed?)?;
            if remaining.is_zero() {
                return None;
            }
            Some((remaining, self.rate?))
        }

        /// True only after a rate-based estimate existed and the inclusive five-second observation window expired.
        pub fn estimate_unavailable_at(self, now: Instant) -> bool {
            self.pending_remaining().is_some()
                && self
                    .last_observation
                    .is_some_and(|observed| estimate_expired(observed, now))
        }

        /// The one-shot monotone deadline at which a rate-based estimate becomes unavailable, if one is pending.
        pub fn stale_at(self) -> Option<Instant> {
            self.pending_remaining()?;
            self.last_observation.and_then(estimate_expiry)
        }

        pub fn eta_at(self, now: Instant) -> Option<Duration> {
            let remaining = self.total?.checked_sub(self.processed?)?;
            if self.decoded || remaining.is_zero() {
                return None;
            }
            if self.estimate_unavailable_at(now) {
                return None;
            }
            wall_time(remaining, self.rate?)
        }

        pub fn eta(self) -> Option<Duration> {
            self.eta_at(Instant::now())
        }
    }

    #[derive(Debug, Default, Clone)]
    pub(super) struct ImportMeter {
        audio: ImportAudioProgress,
        last_sample: Option<Instant>,
        paused: bool,
        stale_reported: bool,
    }

    impl ImportMeter {
        pub(super) fn set_total(&mut self, total: Duration) {
            self.audio.total = (!total.is_zero()
                && self.audio.processed.is_none_or(|done| done <= total))
            .then_some(total);
        }

        pub(super) fn observe(&mut self, processed: Duration, now: Instant) {
            if self.audio.decoded
                || self
                    .audio
                    .processed
                    .is_some_and(|previous| processed <= previous)
            {
                return;
            }
            if self.audio.last_observation.is_some_and(|previous| now < previous)
                || self.last_sample.is_some_and(|previous| now < previous)
            {
                return;
            }
            if let Some((previous, before)) = self.audio.processed.zip(self.last_sample)
                && let Some(elapsed) = now.checked_duration_since(before).filter(|time| !time.is_zero())
            {
                let delta = processed - previous;
                match self.audio.rate.as_mut() {
                    Some(rate) => rate.observe(delta, elapsed),
                    None => {
                        self.audio.rate =
                            Some(RateEstimate::new(delta.as_secs_f64() / elapsed.as_secs_f64()))
                    }
                }
            }
            self.audio.processed = Some(processed);
            if self.audio.total.is_some_and(|total| processed > total) {
                // Container metadata or resampling may disagree with work on the decoder's clock. Report measured time until verified EOF instead of clamping away evidence.
                self.audio.total = None;
            }
            if self.paused {
                self.last_sample = None;
                self.audio.last_observation = None;
            } else {
                self.last_sample = Some(now);
                self.audio.last_observation = Some(now);
                self.stale_reported = false;
            }
        }

        /// Record entry into a real recognition window after any background yield wait. A window starting at the current processed offset refreshes freshness without inventing progress or extending an earlier rate interval.
        pub(super) fn start_decode(&mut self, processed: Duration, now: Instant) {
            if self.audio.decoded || self.paused {
                return;
            }
            if self.audio.last_observation.is_some_and(|previous| now < previous)
                || self.last_sample.is_some_and(|previous| now < previous)
            {
                return;
            }
            match self.audio.processed {
                None => {
                    self.audio.processed = Some(processed);
                    if self.audio.total.is_some_and(|total| processed > total) {
                        self.audio.total = None;
                    }
                    self.last_sample = Some(now);
                    self.audio.last_observation = Some(now);
                    self.stale_reported = false;
                }
                Some(previous) if processed > previous => self.observe(processed, now),
                Some(previous) if processed == previous => {
                    self.audio.last_observation = Some(now);
                    self.stale_reported = false;
                }
                Some(_) => {}
            }
        }

        pub(super) fn pause(&mut self, paused: bool) {
            if self.paused != paused {
                self.paused = paused;
                self.reset_rate();
            }
        }

        pub(super) fn reset_rate(&mut self) {
            self.last_sample = None;
            self.audio.rate = None;
            self.audio.last_observation = None;
            self.stale_reported = false;
        }

        pub(super) fn reset(&mut self) {
            self.audio.processed = None;
            self.audio.decoded = false;
            self.reset_rate();
        }

        pub(super) fn finish(&mut self) {
            // A whole-file decoder may have no intermediate timed events. Its verified input total is genuine progress only after recognition returns.
            let total = self.audio.processed.filter(|time| !time.is_zero()).or(self.audio.total);
            self.audio.processed = total;
            self.audio.total = total;
            self.audio.decoded = true;
            self.reset_rate();
        }

        pub(super) fn stale_at(&self) -> Option<Instant> {
            self.audio.stale_at()
        }

        /// Consume the one-shot transition into rate-estimate staleness so the controller wakes the UI once.
        pub(super) fn take_expired(&mut self, now: Instant) -> bool {
            if self.stale_reported {
                return false;
            }
            if self.stale_at().is_some_and(|deadline| now >= deadline) {
                self.stale_reported = true;
                true
            } else {
                false
            }
        }

        pub(super) fn snapshot(&self) -> ImportAudioProgress {
            self.audio
        }
    }

    pub(super) fn window_progress_duration(
        start: Duration,
        end: Duration,
        sample: DecodeProgress,
    ) -> Option<Duration> {
        if sample.completed == 0 || sample.total == 0 || sample.completed > sample.total || start >= end {
            return None;
        }
        let span = end.checked_sub(start)?;
        let nanos = span.as_nanos().checked_mul(u128::from(sample.completed))?
            / u128::from(sample.total);
        let offset = Duration::from_nanos(u64::try_from(nanos).ok()?);
        start.checked_add(offset).filter(|at| *at <= end)
    }

    fn wall_time(audio: Duration, rate: RateEstimate) -> Option<Duration> {
        Duration::try_from_secs_f64(audio.as_secs_f64() / rate.audio_per_wall()).ok()
    }

    /// Estimate the drain time with only the parallel capacity already demonstrated by running imports. Use the slowest observed fresh lane for waiting work; unavailable or expired lanes or totals make the result unknown.
    pub fn import_queue_eta(
        running: &[ImportAudioProgress],
        queued: impl IntoIterator<Item = Option<Duration>>,
    ) -> Option<Duration> {
        import_queue_eta_at(Instant::now(), running, queued)
    }

    /// Timestamped form of [`import_queue_eta`] sharing the inclusive five-second staleness boundary.
    pub fn import_queue_eta_at(
        now: Instant,
        running: &[ImportAudioProgress],
        queued: impl IntoIterator<Item = Option<Duration>>,
    ) -> Option<Duration> {
        let mut lanes = running
            .iter()
            .map(|file| file.eta_at(now))
            .collect::<Option<Vec<_>>>()?;
        let rate = running
            .iter()
            .filter(|file| !file.estimate_unavailable_at(now))
            .filter_map(|file| file.rate)
            .min_by(|a, b| a.audio_per_wall().total_cmp(&b.audio_per_wall()))?;
        for total in queued {
            let lane = lanes.iter_mut().min()?;
            *lane = lane.checked_add(wall_time(total?, rate)?)?;
        }
        lanes.into_iter().max()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::rate::ESTIMATE_STALE_AFTER;

        #[test]
        fn known_total_uses_completed_audio_and_observed_throughput() {
            let start = Instant::now();
            let mut meter = ImportMeter::default();
            meter.set_total(Duration::from_secs(10));
            meter.observe(Duration::from_secs(2), start);
            meter.observe(Duration::from_secs(4), start + Duration::from_secs(1));
            let snapshot = meter.snapshot();
            assert_eq!(snapshot.percent(), Some(40));
            assert_eq!(snapshot.rate.unwrap().audio_per_wall(), 2.0);
            assert_eq!(snapshot.eta_at(start + Duration::from_secs(1)), Some(Duration::from_secs(3)));
        }

        #[test]
        fn stale_rate_does_not_keep_frozen_eta() {
            let start = Instant::now();
            let mut meter = ImportMeter::default();
            meter.set_total(Duration::from_secs(10));
            meter.observe(Duration::from_secs(2), start);
            meter.observe(Duration::from_secs(4), start + Duration::from_secs(1));
            let stale = start + Duration::from_secs(1) + ESTIMATE_STALE_AFTER;
            assert!(meter.snapshot().estimate_unavailable_at(stale));
            assert_eq!(meter.snapshot().eta_at(stale), None);
            assert!(meter.take_expired(stale));
            assert!(!meter.take_expired(stale + Duration::from_secs(1)));
        }

        #[test]
        fn aggregate_drains_parallel_lanes_and_refuses_unknown_work() {
            let start = Instant::now();
            let mut first = ImportMeter::default();
            first.set_total(Duration::from_secs(10));
            first.observe(Duration::from_secs(2), start);
            first.observe(Duration::from_secs(4), start + Duration::from_secs(1));
            let mut second = first.clone();
            let running = [first.snapshot(), second.snapshot()];
            let eta = import_queue_eta_at(start + Duration::from_secs(1), &running, [Some(Duration::from_secs(2))]);
            assert_eq!(eta, Some(Duration::from_secs(4)));
            assert_eq!(import_queue_eta_at(start + Duration::from_secs(1), &running, [None]), None);
            let _ = &mut second;
        }
    }
}

/// Preserve paths the OS can open but JSON strings cannot represent. Keep the existing string representation for UTF-8 paths, including in import recovery bindings.
pub mod import_path {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
    use std::path::{Path, PathBuf};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StoredPath {
        Text(PathBuf),
        #[cfg(unix)]
        Unix { unix_bytes: Vec<u8> },
        #[cfg(windows)]
        Windows { windows_wide: Vec<u16> },
    }

    pub(crate) fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        if path.to_str().is_some() {
            return path.serialize(serializer);
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            #[derive(Serialize)]
            struct NativePath<'a> {
                unix_bytes: &'a [u8],
            }
            NativePath {
                unix_bytes: path.as_os_str().as_bytes(),
            }
            .serialize(serializer)
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            #[derive(Serialize)]
            struct NativePath {
                windows_wide: Vec<u16>,
            }
            NativePath {
                windows_wide: path.as_os_str().encode_wide().collect(),
            }
            .serialize(serializer)
        }
        #[cfg(not(any(unix, windows)))]
        path.serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PathBuf, D::Error> {
        match StoredPath::deserialize(deserializer)? {
            StoredPath::Text(path) => Ok(path),
            #[cfg(unix)]
            StoredPath::Unix { unix_bytes } => {
                use std::{ffi::OsString, os::unix::ffi::OsStringExt};
                if unix_bytes.contains(&0) {
                    return Err(D::Error::custom("Invalid native import path"));
                }
                Ok(OsString::from_vec(unix_bytes).into())
            }
            #[cfg(windows)]
            StoredPath::Windows { windows_wide } => {
                use std::{ffi::OsString, os::windows::ffi::OsStringExt};
                if windows_wide.contains(&0) {
                    return Err(D::Error::custom("Invalid native import path"));
                }
                Ok(OsString::from_wide(&windows_wide).into())
            }
        }
    }
}
