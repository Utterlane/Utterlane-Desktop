use super::*;
use chrono::{FixedOffset, NaiveDate, Utc};

#[test]
fn local_midnight_is_not_utc_midnight_and_a_nanosecond_changes_the_day() {
    let midnight_utc = 1_711_929_600_000_000_000; // April 1, 2024 UTC.
    let east = FixedOffset::east_opt(2 * 3600).unwrap();
    let west = FixedOffset::west_opt(7 * 3600).unwrap();
    let march = NaiveDate::from_ymd_opt(2024, 3, 31);
    let april = NaiveDate::from_ymd_opt(2024, 4, 1);
    assert_eq!(day_in(midnight_utc - 1, &Utc), march);
    assert_eq!(day_in(midnight_utc, &Utc), april);
    assert_eq!(day_in(midnight_utc, &west), march);
    let midnight_east = midnight_utc - 7_200_000_000_000;
    assert_eq!(day_in(midnight_east - 1, &east), march);
    assert_eq!(day_in(midnight_east, &east), april);
    assert_eq!(day_in(u128::MAX, &east), None);
}

#[test]
fn only_writing_words_with_matching_measured_time_contribute_to_pace() {
    let mut counts = Counts::default();
    for seconds in [
        None,
        Some(0.),
        Some(-1.),
        Some(f64::NAN),
        Some(f64::INFINITY),
    ] {
        counts.record(Kind::Writing, 6, seconds);
    }
    counts.record(Kind::Writing, 120, Some(60.));
    counts.record(Kind::Writing, 0, Some(100.));
    counts.record(Kind::OtherLive, 4_800, Some(3600.));
    counts.record(Kind::Import, 999, Some(45.));
    assert_eq!((counts.live_takes, counts.imports), (8, 1));
    assert_eq!((counts.writing_words, counts.writing_takes), (150, 6));
    assert_eq!((counts.timed_words, counts.timed_takes), (120, 1));
    assert_eq!(counts.recorded_seconds, 60.);
    assert_eq!(counts.pace_and_savings(), Some((120, 2)));
}

#[test]
fn ranges_exclude_undated_from_chart_and_streaks_ignore_nonwriting_days() {
    let today = NaiveDate::from_ymd_opt(2024, 4, 1).unwrap();
    let mut activity = Activity::default();
    for days_ago in [7, 6, 5, 2, 1] {
        activity.record(Some(today - Days::new(days_ago)), Kind::Writing, 10, None);
    }
    activity.record(Some(today), Kind::OtherLive, 100, None);
    activity.record(None, Kind::Import, 10, None);
    let week = activity.report(Period::Week, today);
    assert_eq!((week.total.live_takes, week.total.imports), (5, 0));
    assert_eq!(week.rows.len(), 7);
    assert_eq!((week.current_streak, week.best_streak), (2, 3));
    let all = activity.report(Period::All, today);
    assert_eq!((all.total.live_takes, all.total.imports), (6, 1));
    assert_eq!(all.undated, 1);
    assert_eq!(all.rows.iter().map(|r| r.imports).sum::<usize>(), 0);
}
