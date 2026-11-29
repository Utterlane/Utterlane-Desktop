use super::controls::{activate, body, heading, panel};
use super::style::Look;
use super::{Action, Colors, ViewState};
use iced::widget::{button, column, container, progress_bar, row, text};
use iced::{Center, Color, Element, Fill};
use utterlane_desktop::statistics::{Activity, Counts, Day, Days, Kind, Period, Report, today};

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    Session,
    History,
    Examples,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Session => "This session",
            Self::History => "Retained History",
            Self::Examples => "Example data",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Session => {
                "This session · Transcription jobs completed since Utterlane opened, regardless of History retention. Live-only captions have no completed transcription job."
            }
            Self::History => {
                "Retained History · Completed jobs with a readable retained transcript. Expired transcripts and audio-only entries are excluded."
            }
            Self::Examples => {
                "Example data · Fictional daily totals. These examples are separate from your activity and do not measure your writing."
            }
        }
    }
}

#[derive(Debug, Copy, Clone, Default)]
pub struct Filters {
    pub source: Source,
    pub period: Period,
}

fn examples(today: Day) -> Activity {
    let mut data = Activity::default();
    for (ago, kind, words, seconds) in [
        (0, Kind::Writing, 160, Some(60.)),
        (0, Kind::Import, 0, None),
        (1, Kind::Writing, 240, Some(120.)),
        (2, Kind::Writing, 96, Some(48.)),
        (3, Kind::OtherLive, 0, None),
        (6, Kind::Import, 0, None),
        (9, Kind::Writing, 300, Some(180.)),
        (40, Kind::Writing, 140, None),
    ] {
        data.record(today.checked_sub_days(Days::new(ago)), kind, words, seconds);
    }
    data
}

fn metric(
    name: &'static str,
    value: impl ToString,
    ink: Color,
    c: Colors,
) -> Element<'static, Action> {
    container(
        column![
            text(name).size(13).color(c.muted),
            heading(value.to_string(), 25, ink)
        ]
        .spacing(4),
    )
    .width(170)
    .into()
}

fn choice(label: String, selected: bool, next: Filters, c: Colors) -> Element<'static, Action> {
    let label = if selected {
        format!("● {label}")
    } else {
        label
    };
    activate(
        button(text(label).size(13))
            .padding([6, 10])
            .style(Look::Mode(selected).style(c)),
        Some(Action::StatisticsFilter(next)),
        c.blue,
    )
}

fn writing(total: Counts, pad: f32, c: Colors) -> Element<'static, Action> {
    let mut metrics = row![metric("Writing words", total.writing_words, c.ink, c)].spacing(12);
    if total.writing_takes > 0 {
        metrics = metrics.push(metric(
            "Words per writing take",
            (total.writing_words as f64 / total.writing_takes as f64).round() as u64,
            c.ink,
            c,
        ));
    }
    let timing = if let Some((pace, saved)) = total.pace_and_savings() {
        metrics = metrics
            .push(metric("Writing pace", format!("{pace} wpm"), c.ink, c))
            .push(metric(
                "Estimated time saved",
                format!("{saved} min"),
                c.ink,
                c,
            ));
        format!(
            "{} timed writing takes · {} timed words in {:.1} recorded minutes. Typing the same words at 40 words/minute is the baseline. Savings exclude processing and editing time.",
            total.timed_takes,
            total.timed_words,
            total.recorded_seconds / 60.
        )
    } else {
        "Pace and estimated time saved need writing words paired with a known positive recording duration. Typing baseline: 40 words/minute.".into()
    };
    panel(column![
        heading("Writing with voice", 18, c.ink),
        body("Dictation, Notes and Agentic only. Meetings, lectures and imported files do not count toward personal writing.", c.muted),
        metrics.wrap(), body(timing, c.muted),
    ].spacing(12), pad, c)
}

fn activity(report: &Report, pad: f32, c: Colors) -> Element<'static, Action> {
    let mut content = column![
        heading("Activity by date", 18, c.ink),
        row![
            metric("Live takes", report.total.live_takes, c.blue, c),
            metric("Imported files", report.total.imports, c.violet, c)
        ]
        .spacing(12)
        .wrap(),
    ]
    .spacing(10);
    let peak = report
        .rows
        .iter()
        .map(|r| r.live + r.imports)
        .max()
        .unwrap_or(0);
    if peak == 0 {
        content = content.push(body("No dated completions in this range.", c.muted));
    } else {
        for r in &report.rows {
            let date = if r.first == r.last {
                r.first.format("%b %d").to_string()
            } else {
                format!("{} – {}", r.first.format("%b %d"), r.last.format("%b %d"))
            };
            content = content.push(
                row![
                    text(date).size(13).width(108).color(c.ink),
                    progress_bar(0.0..=peak as f32, (r.live + r.imports) as f32).girth(7),
                    text(format!("{} live · {} imports", r.live, r.imports))
                        .size(13)
                        .width(106)
                        .color(c.muted)
                ]
                .align_y(Center)
                .spacing(8),
            );
        }
    }
    content = content.push(body(
        "Grouped by local start date. Each completed job counts once.",
        c.muted,
    ));
    if report.undated > 0 {
        content = content.push(body(
            format!(
                "{} completions have no verified start date. They appear only in All time totals.",
                report.undated
            ),
            c.muted,
        ));
    }
    panel(content, pad, c)
}

pub(super) fn page(s: &ViewState, c: Colors) -> Element<'_, Action> {
    let pad = s.layout().panel_padding;
    let filters = s.statistics_filters;
    let mut sources = row![].spacing(6);
    for source in [Source::Session, Source::History, Source::Examples] {
        sources = sources.push(choice(
            source.label().into(),
            source == filters.source,
            Filters { source, ..filters },
            c,
        ));
    }
    let mut ranges = row![].spacing(6);
    for period in [Period::Week, Period::Month, Period::All] {
        ranges = ranges.push(choice(
            period.to_string(),
            period == filters.period,
            Filters { period, ..filters },
            c,
        ));
    }
    let mut page = column![
        row![
            column![body("Data source", c.muted), sources.wrap()].spacing(6),
            column![body("Date range", c.muted), ranges.wrap()].spacing(6)
        ]
        .spacing(18)
        .wrap(),
        body(filters.source.description(), c.muted),
    ]
    .width(Fill)
    .spacing(14);
    let day = today();
    let report = match filters.source {
        Source::Examples => examples(day).report(filters.period, day),
        source => {
            let Some(stats) = &s.statistics else {
                return page
                    .push(body("Activity totals are not available yet.", c.muted))
                    .into();
            };
            if source == Source::History && stats.unavailable > 0 {
                page = page.push(body(
                    format!(
                        "{} unreadable History entries were excluded.",
                        stats.unavailable
                    ),
                    c.warning,
                ));
            }
            let data = if source == Source::Session {
                &stats.session
            } else {
                &stats.retained
            };
            data.report(filters.period, day)
        }
    };
    let next = [1_000, 10_000, 50_000, 100_000, 250_000, 500_000, 1_000_000]
        .into_iter()
        .find(|&n| n > report.all_words);
    let milestone = next.map_or_else(
        || format!("{} words · all milestones reached", report.all_words),
        |n| format!("{} of {n} words", report.all_words),
    );
    page.push(activity(&report, pad, c))
        .push(writing(report.total, pad, c))
        .push(panel(column![
            heading("All-time writing progress", 18, c.ink),
            row![metric("Current writing streak", format!("{} days", report.current_streak), c.ink, c), metric("Best writing streak", format!("{} days", report.best_streak), c.ink, c)].spacing(12).wrap(),
            body(milestone, c.ink),
            body("A writing day has at least one writing word. The current streak ends today or yesterday.", c.muted)
        ].spacing(10), pad, c))
        .push(body("Statistics keeps only aggregate counts in memory. Session totals reset when the app closes. Statistics does not store transcripts, file names or audio.", c.muted)).into()
}
