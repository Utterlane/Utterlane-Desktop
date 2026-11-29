use super::controls::{body, heading, panel};
use super::{Action, Colors, ViewState, WritingStatistics};
use iced::widget::{column, container, row, text};
use iced::{Color, Element, Fill};

/// Only timed words have a matching denominator. Counting every writing word here would reward missing timing data.
pub(super) fn pace_and_savings(stats: &WritingStatistics) -> Option<(u64, u64)> {
    if stats.timed_words == 0 || !stats.recorded_seconds.is_finite() || stats.recorded_seconds <= 0.
    {
        return None;
    }
    let minutes = stats.recorded_seconds / 60.;
    let words = stats.timed_words as f64;
    Some((
        (words / minutes).round() as u64,
        (words / 40. - minutes).max(0.).round() as u64,
    ))
}

fn metric<'a>(
    name: &'static str,
    value: impl ToString,
    ink: Color,
    c: Colors,
) -> Element<'a, Action> {
    container(
        column![
            text(name).size(13).color(c.muted),
            heading(value.to_string(), 26, ink)
        ]
        .spacing(4),
    )
    .width(170)
    .into()
}

pub(super) fn page(s: &ViewState, c: Colors) -> Element<'_, Action> {
    let pad = s.layout().panel_padding;
    let scope = body("Retained History · Completed local results", c.muted);
    let Some(stats) = &s.statistics else {
        return column![
            scope,
            panel(
                column![
                    heading("Activity overview", 18, c.ink),
                    body("Retained activity totals are not available yet.", c.muted)
                ]
                .spacing(8),
                pad,
                c
            )
        ]
        .spacing(14)
        .into();
    };
    let mut activity = column![
        heading("Activity overview", 18, c.ink),
        row![
            metric("Live takes", stats.live_takes, c.blue, c),
            metric("Imported files", stats.imports, c.violet, c)
        ]
        .spacing(12)
        .wrap(),
    ]
    .spacing(14);
    if stats.live_takes == 0 && stats.imports == 0 {
        activity = activity.push(body(
            if stats.unavailable == 0 {
                "No completed results in retained History."
            } else {
                "No readable results in retained History."
            },
            c.muted,
        ));
    }
    if stats.unavailable != 0 {
        activity = activity.push(body(
            format!(
                "Unavailable results: {}. These entries are excluded from all totals.",
                stats.unavailable
            ),
            c.warning,
        ));
    }
    let mut metrics = row![metric("Writing words", stats.writing_words, c.ink, c)].spacing(12);
    if stats.writing_takes > 0 {
        let average = (stats.writing_words as f64 / stats.writing_takes as f64).round() as u64;
        metrics = metrics.push(metric("Words per writing take", average, c.ink, c));
    }
    let timing = if let Some((pace, saved)) = pace_and_savings(stats) {
        metrics = metrics
            .push(metric("Writing pace", format!("{pace} wpm"), c.ink, c))
            .push(metric(
                "Estimated time saved",
                format!("{saved} min"),
                c.ink,
                c,
            ));
        "Pace uses words per recorded minute. Estimated time saved compares typing those timed words at 40 words/minute with recording time. It excludes editing and processing time."
    } else {
        "Pace and time saved need writing text and a known positive recording duration."
    };
    column![
        scope, panel(activity, pad, c),
        panel(column![
            heading("Writing with voice", 18, c.ink),
            body("Dictation, Notes and Agentic dictation only. Meetings, lectures and imported recordings are excluded.", c.muted),
            metrics.wrap(), body(timing, c.muted),
        ].spacing(14), pad, c),
        text("These totals reflect the readable results currently retained on this device. They do not include deleted results.").size(12).color(c.muted),
    ].width(Fill).spacing(14).into()
}
