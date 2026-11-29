//! Volatile usage counters. The report has no field for a transcript, job ID, file name, audio or exact start time.
pub use chrono::Days;
use chrono::{DateTime, Local, NaiveDate, TimeZone};
use std::collections::BTreeMap;

pub type Day = NaiveDate;

fn day_in<T: TimeZone>(nanos: u128, zone: &T) -> Option<Day> {
    let instant = DateTime::from_timestamp(
        (nanos / 1_000_000_000).try_into().ok()?,
        (nanos % 1_000_000_000) as u32,
    )?;
    Some(instant.with_timezone(zone).date_naive())
}

pub fn local_start_day(nanos: u128) -> Option<Day> {
    // Reject corrupt/future timestamps before asking the OS for a historical local offset.
    if nanos
        > std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos()
    {
        return None;
    }
    day_in(nanos, &Local)
}

pub fn today() -> Day {
    Local::now().date_naive()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Writing,
    OtherLive,
    Import,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counts {
    pub live_takes: usize,
    pub imports: usize,
    pub writing_takes: usize,
    pub writing_words: usize,
    pub timed_takes: usize,
    pub timed_words: usize,
    pub recorded_seconds: f64,
}

impl Counts {
    fn record(&mut self, kind: Kind, words: usize, seconds: Option<f64>) {
        match kind {
            Kind::Import => self.imports += 1,
            Kind::OtherLive | Kind::Writing => self.live_takes += 1,
        }
        if kind == Kind::Writing && words > 0 {
            self.writing_takes += 1;
            self.writing_words += words;
            if let Some(seconds) = seconds.filter(|s| s.is_finite() && *s > 0.) {
                self.timed_takes += 1;
                self.timed_words += words;
                self.recorded_seconds += seconds;
            }
        }
    }

    fn add(&mut self, other: Self) {
        self.live_takes += other.live_takes;
        self.imports += other.imports;
        self.writing_takes += other.writing_takes;
        self.writing_words += other.writing_words;
        self.timed_takes += other.timed_takes;
        self.timed_words += other.timed_words;
        self.recorded_seconds += other.recorded_seconds;
    }

    pub fn pace_and_savings(self) -> Option<(u64, u64)> {
        if self.timed_words == 0
            || !self.recorded_seconds.is_finite()
            || self.recorded_seconds <= 0.
        {
            return None;
        }
        let minutes = self.recorded_seconds / 60.;
        let words = self.timed_words as f64;
        Some((
            (words / minutes).round() as u64,
            (words / 40. - minutes).max(0.).round() as u64,
        ))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    days: BTreeMap<Day, Counts>,
    undated: Counts,
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub enum Period {
    #[default]
    Week,
    Month,
    All,
}

impl std::fmt::Display for Period {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Week => "Last 7 days",
            Self::Month => "Last 30 days",
            Self::All => "All time",
        })
    }
}

pub struct ActivityRow {
    pub first: Day,
    pub last: Day,
    pub live: usize,
    pub imports: usize,
}

pub struct Report {
    pub total: Counts,
    pub rows: Vec<ActivityRow>,
    pub undated: usize,
    pub current_streak: usize,
    pub best_streak: usize,
    pub all_words: usize,
}

impl Activity {
    pub fn record(&mut self, day: Option<Day>, kind: Kind, words: usize, seconds: Option<f64>) {
        match day {
            Some(day) => self.days.entry(day).or_default(),
            None => &mut self.undated,
        }
        .record(kind, words, seconds);
    }

    pub fn report(&self, period: Period, today: Day) -> Report {
        let first = match period {
            Period::Week => today - Days::new(6),
            Period::Month => today - Days::new(29),
            Period::All => self
                .days
                .first_key_value()
                .map_or(today, |(day, _)| (*day).min(today)),
        };
        let span = (today - first).num_days() as u64 + 1;
        let width = span.div_ceil(7);
        let rows = (0..span.div_ceil(width))
            .map(|i| ActivityRow {
                first: first + Days::new(i * width),
                last: first + Days::new(((i + 1) * width).min(span) - 1),
                live: 0,
                imports: 0,
            })
            .collect();
        let mut report = Report {
            total: if period == Period::All {
                self.undated
            } else {
                Counts::default()
            },
            undated: self.undated.live_takes + self.undated.imports,
            rows,
            current_streak: 0,
            best_streak: 0,
            all_words: self.undated.writing_words,
        };
        let mut previous = None;
        let mut streak = 0;
        for (&day, &counts) in self.days.range(..=today) {
            report.all_words += counts.writing_words;
            if counts.writing_takes > 0 {
                streak = if previous.is_some() && previous == day.pred_opt() {
                    streak + 1
                } else {
                    1
                };
                report.best_streak = report.best_streak.max(streak);
                if (today - day).num_days() <= 1 {
                    report.current_streak = streak;
                }
                previous = Some(day);
            }
            if day >= first {
                report.total.add(counts);
                let row = &mut report.rows[((day - first).num_days() as u64 / width) as usize];
                row.live += counts.live_takes;
                row.imports += counts.imports;
            }
        }
        report
    }
}

#[cfg(test)]
mod tests;
