/* Offline preview: only daily counters survive a completion callback, and only until this page reloads. */
(() => {
  'use strict';

  const session = new Map();
  const examples = new Map();
  const writingModes = new Set(['Dictation', 'Notes', 'Agentic']);
  const liveModes = new Set([...writingModes, 'Meeting', 'Lecture']);
  const wordMilestones = [1000, 10000, 50000, 100000, 250000, 500000, 1000000];
  const number = new Intl.NumberFormat();
  const shortDate = new Intl.DateTimeFormat(undefined, {month: 'short', day: 'numeric', timeZone: 'UTC'});
  const fullDate = new Intl.DateTimeFormat(undefined, {dateStyle: 'long', timeZone: 'UTC'});
  const dayMs = 86_400_000;
  let sourceChoice = null;
  let range = 'week';

  // Represent a local calendar date as an ordinal. Adjacent local dates stay one apart even across a DST change.
  function localDay(timestamp) {
    const local = new Date(timestamp);
    return Date.UTC(local.getFullYear(), local.getMonth(), local.getDate()) / dayMs;
  }

  function counters() {
    return {live: 0, imports: 0, words: 0, writing: 0, timed: 0, timedWords: 0, seconds: 0};
  }

  // Fictional daily totals, entirely separate from History fixtures and from actions performed in this tab.
  const exampleToday = localDay(Date.now());
  for (const [ago, live, imports, writing, words, seconds] of [
    [40, 3, 0, 2, 310, 150], [22, 2, 1, 2, 270, 135], [16, 4, 3, 3, 390, 185],
    [9, 5, 1, 4, 640, 305], [6, 4, 2, 3, 405, 215], [5, 3, 0, 3, 360, 180],
    [3, 7, 1, 5, 750, 375], [2, 2, 3, 1, 145, 75], [1, 5, 0, 4, 560, 285], [0, 3, 1, 2, 285, 145]
  ]) {
    examples.set(exampleToday - ago, {live, imports, words, writing, timed: writing, timedWords: words, seconds});
  }

  function completionDay(started) {
    if (!Number.isFinite(started) || started > Date.now()) return null;
    const day = localDay(started);
    if (!Number.isFinite(day)) return null;
    if (!session.has(day)) session.set(day, counters());
    return session.get(day);
  }

  // Each hook represents one completed action. Callers own exactly-once delivery, including each take in an appended group.
  function recordTake({mode, started, seconds, text} = {}) {
    if (!liveModes.has(mode)) return;
    const day = completionDay(started);
    if (!day) return;
    day.live++;
    if (writingModes.has(mode) && typeof text === 'string') {
      // Count whitespace-delimited tokens without constructing an array of every word or retaining any input string.
      const tokens = /\S+/gu;
      let words = 0;
      while (tokens.test(text)) words++;
      if (words) {
        day.writing++;
        day.words += words;
        if (Number.isFinite(seconds) && seconds > 0) {
          day.timed++;
          day.timedWords += words;
          day.seconds += seconds;
        }
      }
    }
    refresh();
  }

  function recordImport({started} = {}) {
    const day = completionDay(started);
    if (!day) return;
    day.imports++;
    refresh();
  }

  function summarize(days, today) {
    const total = counters();
    let start = today - (range === 'week' ? 6 : 29);
    if (range === 'all') {
      start = today;
      for (const day of days.keys()) start = Math.min(start, day);
    }
    // Cap the chart at seven rows, even for a tab that has been open for many months. Never iterate the empty intervening dates.
    const span = today - start + 1;
    const width = Math.ceil(span / 7);
    const rows = Array.from({length: Math.ceil(span / width)}, (_, index) => ({
      first: start + width * index, last: Math.min(start + width * (index + 1) - 1, today), live: 0, imports: 0
    }));
    for (const [date, day] of days) {
      if (date < start || date > today) continue;
      for (const key of Object.keys(total)) total[key] += day[key];
      const row = rows[Math.floor((date - start) / width)];
      row.live += day.live;
      row.imports += day.imports;
    }
    return {total, rows};
  }

  function metric(label, value) {
    return `<div><dt>${label}</dt><dd>${value}</dd></div>`;
  }

  function chart(rows) {
    const max = Math.max(...rows.map(row => row.live + row.imports));
    const body = rows.map(({first, last, live, imports}) => {
      const date = shortDate.format(first * dayMs);
      const label = first === last ? date : `${date} – ${shortDate.format(last * dayMs)}`;
      const title = first === last ? fullDate.format(first * dayMs) : `${fullDate.format(first * dayMs)} – ${fullDate.format(last * dayMs)}`;
      return `<tr><th scope="row" title="${title}">${label}</th>
        <td aria-hidden="true"><div class="stats-track"><i class="stats-live" style="width:${live / max * 100}%"></i><i class="stats-import" style="width:${imports / max * 100}%"></i></div></td>
        <td>${number.format(live)}</td><td>${number.format(imports)}</td></tr>`;
    }).join('');
    return `<table class="stats-chart" aria-labelledby="stats-chart-title">
      <thead><tr><th scope="col">Date</th><th aria-hidden="true"></th><th scope="col"><i class="stats-key stats-live" aria-hidden="true"></i>Live</th><th scope="col"><i class="stats-key stats-import" aria-hidden="true"></i>Imports</th></tr></thead>
      <tbody>${body}</tbody></table>`;
  }

  function writingPanel(total) {
    const metrics = [metric('Writing words', number.format(total.words))];
    if (total.writing) metrics.push(metric('Words per writing take', number.format(Math.round(total.words / total.writing))));
    if (total.timed) {
      const minutes = total.seconds / 60;
      const saved = Math.max(0, Math.round(total.timedWords / 40 - minutes));
      metrics.push(metric('Writing pace', `${number.format(Math.round(total.timedWords / minutes))} wpm`));
      metrics.push(metric('Estimated time saved', `${number.format(saved)} min`));
    }
    return `<section class="panel stats-writing"><h2>Writing with voice</h2>
      <p class="muted">Dictation, Notes and Agentic dictation only. Meetings, lectures and imports are excluded.</p>
      <dl class="stats-metrics">${metrics.join('')}</dl>
      <p class="stats-footnote">${total.timed ? `Based on ${number.format(total.timed)} timed writing ${total.timed === 1 ? 'take' : 'takes'}. Pace is words per recorded minute. Time saved compares typing at 40 words/minute with recording time, rounded to whole minutes with a minimum of zero. It excludes editing and processing time.` : 'Pace and time saved need a writing take with both text and a known duration.'} Words are counted by whitespace. The demo uses prepared transcripts, so these estimates do not measure your personal performance.</p>
    </section>`;
  }

  function writingProgress(days, today) {
    let words = 0, current = 0, best = 0;
    for (const [date, day] of days) {
      if (!day.writing || date > today) continue;
      words += day.words;
      // Start each consecutive run only once. Completions can arrive out of order, and empty calendar gaps may be arbitrarily long.
      if (days.get(date - 1)?.writing) continue;
      let end = date;
      while (end < today && days.get(end + 1)?.writing) end++;
      const length = end - date + 1;
      best = Math.max(best, length);
      if (end >= today - 1) current = length;
    }
    const dayCount = count => `${number.format(count)} ${count === 1 ? 'day' : 'days'}`;
    const next = wordMilestones.find(goal => goal > words);
    const progressLabel = next ? `${number.format(words)} of ${number.format(next)} words` : `${number.format(words)} words`;
    return `<section class="panel"><h2>All-time writing progress</h2>
      <dl class="stats-metrics stats-progress">${metric('Current writing streak', dayCount(current))}${metric('Best writing streak', dayCount(best))}
        <div><dt id="stats-goal">${next ? 'Next word milestone' : 'All word milestones reached.'}</dt><dd>${progressLabel}
        ${next ? `<progress aria-labelledby="stats-goal" aria-valuetext="${progressLabel}" value="${words}" max="${next}"></progress>` : ''}</dd></div></dl>
      <p class="stats-footnote">A writing day has at least one word from Dictation, Notes or Agentic. The current streak counts consecutive writing days ending today or yesterday. These totals use every day in the selected data source.</p></section>`;
  }

  function report() {
    const isExample = sourceChoice === 'examples';
    const days = isExample ? examples : session;
    const today = localDay(Date.now());
    const {total, rows} = summarize(days, today);
    const activity = total.live + total.imports;
    return `<p class="stats-scope">${isExample ? 'Example data · Fictional daily totals, separate from this session.' : 'This session · Completed sample actions since this page opened.'}</p>
      <section class="panel"><h2 id="stats-chart-title">Activity by date</h2>
      <dl class="stats-metrics stats-counts">${metric('Live takes', number.format(total.live))}${metric('Imported files', number.format(total.imports))}</dl>
      ${activity ? chart(rows) : '<div class="stats-empty"><strong>No completed activity in this range.</strong><p>Finish a sample recording or import, or choose Example data to explore the chart.</p></div>'}
      <p class="stats-footnote">Grouped by local start date. Each finished take counts once, even when appended; each completed file counts as one import.</p></section>
      ${activity ? writingPanel(total) : ''}
      ${writingProgress(days, today)}
      <p class="stats-privacy">Statistics keeps only daily totals in this tab, independently of History retention. No transcript, audio or file names are stored by Statistics. Reloading clears session totals.</p>`;
  }

  function options(values, selected) {
    return Object.entries(values).map(([value, label]) => `<option value="${value}"${value === selected ? ' selected' : ''}>${label}</option>`).join('');
  }

  function render() {
    // Choose the initial view only on first entry; a background completion must not switch the data being read.
    sourceChoice ??= session.size ? 'session' : 'examples';
    return `<div id="usage-statistics" class="stack">
      <div class="toolrow stats-filters"><label class="field">Data source<select id="stats-source">${options({examples: 'Example data', session: 'This session'}, sourceChoice)}</select></label>
      <label class="field">Date range<select id="stats-range">${options({week: 'Last 7 days', month: 'Last 30 days', all: 'All time'}, range)}</select></label></div>
      <div id="stats-report" class="stack">${report()}</div></div>`;
  }

  function refresh() {
    const target = document.getElementById('stats-report');
    if (!target) return;
    target.innerHTML = report();
  }

  document.addEventListener('change', event => {
    if (event.target.id === 'stats-source') sourceChoice = event.target.value;
    else if (event.target.id === 'stats-range') range = event.target.value;
    else return;
    refresh();
  });

  window.usageStats = {render, recordTake, recordImport};
})();
