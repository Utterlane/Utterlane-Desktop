/* Classic script: the shell owns navigation, dialogs and click delegation. All examples live only in this page. */
(() => {
  'use strict';

  const modes = ['Dictation', 'Notes', 'Meeting', 'Lecture', 'Agentic'];
  const profiles = {
    Dictation: { icon: 'mic', color: '#466ca5', tint: '#edf3fa', summary: 'Put spoken text at the cursor.', title: 'A change of plans', lines: ['Let us meet at the garden entrance instead.', 'I will bring the field guide and an extra pencil.'] },
    Notes: { icon: 'note', color: '#477a61', tint: '#edf5ef', summary: 'Collect ideas in a Markdown note.', title: 'Field notes from the courtyard', lines: ['The quietest spot is under the pear tree.', 'Add a bench here and leave the path clear for the morning walk.'] },
    Meeting: { icon: 'meeting', color: '#7b609b', tint: '#f3eef8', summary: 'Follow a conversation by speaker.', title: 'A plan for the listening walk', lines: ['Can we walk the route before the first visitors arrive?', 'Yes. I will mark the quieter stops on the map.'] },
    Lecture: { icon: 'lecture', color: '#966a37', tint: '#faf2e7', summary: 'Caption playback and choose what to keep.', title: 'Listening for the room', lines: ['A room changes the sound before it reaches the listener.', 'Listen for the tail of the final note as it reflects off the far wall.'] },
    Agentic: { icon: 'agent', color: '#626b83', tint: '#eff1f6', summary: 'Use plain dictation while agent actions are unavailable.' }
  };
  const importSamples = [
    { file: 'Orchard walk.m4a', title: 'Orchard walk', seconds: 155, sizeMB: 3, text: 'The gravel gives way to grass just after the gate. From there the loudest sound is the water moving under the footbridge.' },
    { file: 'Rain on glass.wav', title: 'Rain on glass', seconds: 74, sizeMB: 5, text: 'From inside the greenhouse the rain sounds like a handful of seeds falling on paper.' },
    { file: 'Afternoon bells.mp3', title: 'Afternoon bells', seconds: 138, sizeMB: 6, text: 'The small bell rings twice before the hour. Keep a little silence at the end of the recording.' }
  ];
  const records = [
    { id: 'garden', title: 'The listening garden', mode: 'Notes', duration: '02:14', time: 'Today, 10:42 AM', text: 'The garden sounds different before the gates open. Put the first listening bench beside the birches, where the leaves move even on a still morning.\n\nFor the next walk: bring a small map and leave room for people to mark what they hear.', destination: 'Notes/Inbox.md' },
    { id: 'review', title: 'Weekly design review', mode: 'Meeting', duration: '18:36', time: 'Today, 9:15 AM', text: 'Speaker 1: The new entrance sign is easier to read from the path.\nSpeaker 2: Let us try it at the lower height before we send it to print.\nSpeaker 1: I will bring both versions on Thursday.' },
    { id: 'memory', title: 'Sound and memory', mode: 'Lecture', duration: '32:08', time: 'Yesterday, 3:20 PM', text: 'A familiar sound can bring back a place before we can name it. Think of a door closing in a house you have not visited for years.', tracks: ['Computer playback'] },
    { id: 'follow-up', title: 'A quick follow-up', mode: 'Dictation', duration: '00:28', time: 'Yesterday, 11:06 AM', text: 'I have added the revised map to the meeting notes. Let me know if the west entrance needs a clearer label.' }
  ];
  const notebooks = new Map([[records[0].destination, records[0].text]]);
  const prefs = { layout: 'append', file: 'Notes/Inbox.md', folder: 'Notes', separator: '\n\n', prefix: '', labels: true, captions: false, audio: false };
  const finishing = new Map();
  const jobs = [];
  let mode = 'Dictation';
  let active = null;
  let sequence = 0;
  let lastCapture = null;
  let viewedResult = null;
  let expiryTimer;
  let nextExpiry = Infinity;
  let historyFilter = 'All';
  let searchText = '';
  let demoClipboard = '';
  let demoEditor = '';
  let lastPointer;
  let recentAnchor;
  let recentInvoker;
  let hud = null;
  let hudPlacement;
  let hudMenu = false;
  let cueContext;
  let recordingTimer;
  let hostNotice;
  const hour = 3_600_000;
  const wordTimeout = 5_000;

  // The prepared sample has a quiet passage. Volume and phrase availability can also be varied independently in Capture modes.
  const sampleSignal = [
    { at: 0, volume: 'normal', decoding: true }, { at: 6000, volume: 'silent', decoding: false }, { at: 14000, volume: 'normal', decoding: true }
  ];

  const app = () => window.app;
  const esc = text => app().esc(String(text));
  const icon = name => app().icon(name);
  const dictation = name => name === 'Dictation' || name === 'Agentic';
  const routeFor = take => take.home ? 'Home transcript' : take.mode === 'Notes' ? take.destination || 'Transcript only' : take.mode === 'Lecture' ? 'Live captions' : dictation(take.mode) ? 'Demo editor' : take.retain || take.retainAudio ? 'History' : 'Current result';
  const duration = seconds => [Math.floor(seconds / 60), seconds % 60].map(n => String(n).padStart(2, '0')).join(':');
  const timeLabel = at => `Today, ${new Date(at).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}`;

  function button(action, label, glyph, options = {}) {
    const { cls = 'btn', data = {}, pressed, disabled, style } = options;
    let attrs = Object.entries(data).map(([key, value]) => ` data-${key}="${esc(value)}"`).join('');
    if (action === 'mode') attrs += ` title="${esc(profiles[data.value].summary)}"`;
    return `<button type="button" class="${cls}" data-act="studio-${action}"${attrs}${pressed === undefined ? '' : ` aria-pressed="${pressed}"`}${disabled ? ' disabled' : ''}${style ? ` style="${style}"` : ''}>${glyph ? icon(glyph) : ''}${esc(label)}</button>`;
  }

  function badge(name) {
    if (app().mark) return app().mark(name);
    const p = profiles[name];
    return `<span aria-hidden="true" style="display:inline-grid;place-items:center;flex:0 0 36px;height:36px;border-radius:10px;color:${p.color};background:${p.tint}">${icon(p.icon)}</span>`;
  }

  function homeCaption() {
    if (active) return `Recording sample · ${active.mode}`;
    if ([...finishing.values()].some(take => take.choice === 'ask')) return 'Choose where to put the next take';
    if (finishing.size) return 'Finishing · ready to record again';
    if (jobs.some(job => !job.record)) return 'Importing · ready to record';
    return `${mode} ready`;
  }

  function paint() {
    app().paint();
    if (hud) drawHUD();
  }

  function setMode(name) {
    if (!modes.includes(name)) return;
    if (active && name !== mode) {
      app().toast('Stop this sample before changing its mode.');
      return;
    }
    mode = name;
    hudMenu = false;
    paint();
  }

  function sampleText(take, count = 2) {
    const profile = profiles[take.mode === 'Agentic' ? 'Dictation' : take.mode];
    let lines = profile.lines;
    if (take.candidate) lines = ['One more thing: the west gate closes early.', 'I will add that to the invitation.'];
    return lines.slice(0, count).map((line, index) => {
      if (take.mode === 'Meeting' && take.labels) return `Speaker ${index + 1}: ${line}`;
      if (take.mode === 'Lecture' && take.routes.includes('Room microphone') && index === 1) return 'Room microphone: Could you play that final note again?';
      return line;
    }).join(take.mode === 'Meeting' || take.mode === 'Lecture' ? '\n' : ' ');
  }

  function startCue(take) {
    if (window.prefs?.startCue === false) { take.cue = 'Start cue off'; return; }
    take.cue = 'Start cue simulated';
    const Audio = window.AudioContext || window.webkitAudioContext;
    if (!Audio || !window.navigator?.userActivation?.isActive) return;
    // The tiny synthesized cue is output only. A blocked or delayed audio context never gates capture.
    try {
      cueContext ||= new Audio();
      const play = () => {
        if (active !== take || cueContext.state !== 'running') return;
        const tone = cueContext.createOscillator();
        const gain = cueContext.createGain();
        const at = cueContext.currentTime;
        tone.frequency.value = 660;
        gain.gain.setValueAtTime(0.0001, at);
        gain.gain.exponentialRampToValueAtTime(0.035, at + 0.008);
        gain.gain.exponentialRampToValueAtTime(0.0001, at + 0.085);
        tone.connect(gain); gain.connect(cueContext.destination);
        tone.onended = () => { tone.disconnect(); gain.disconnect(); };
        tone.start(at); tone.stop(at + 0.09);
        take.cue = 'Start cue played';
        if (hud) drawHUD();
      };
      if (cueContext.state === 'running') play();
      else cueContext.resume().then(play).catch(() => {});
    } catch { /* Keep the labeled, simulated cue when sound is unavailable. */ }
  }

  function dismissReminder() {
    document.getElementById('recording-reminder').hidden = true;
    if (hostNotice) {
      try { hostNotice.close(); } catch { /* Revoked permission must not interrupt Stop. */ }
      hostNotice = null;
    }
  }

  function sendReminder(take, elapsedHours) {
    const testing = !take;
    const body = testing ? 'This is a test of the hourly recording reminder.'
      : `Your sample recording is still running after ${elapsedHours} ${elapsedHours === 1 ? 'hour' : 'hours'}. Open Utterlane to stop it.`;
    dismissReminder();
    const inApp = () => {
      if (!window.prefs.hourlyReminder || (!testing && active !== take)) return;
      window.diagnostics?.write('Reminders', 'Using in-app recording reminder.');
      const panel = document.getElementById('recording-reminder');
      panel.querySelector('p').textContent = body;
      panel.querySelector('[data-act=studio-reminder-stop]').hidden = testing;
      panel.hidden = false;
    };
    if (window.Notification?.permission !== 'granted' || !window.isSecureContext) { inApp(); return; }
    try {
      const notice = new Notification('Utterlane · Recording reminder', { body, tag: 'utterlane-preview-recording' });
      window.diagnostics?.write('Reminders', 'Desktop recording reminder requested.');
      hostNotice = notice;
      notice.onerror = () => { if (hostNotice === notice) inApp(); };
      notice.onclick = () => {
        window.focus();
        if (take && active === take) showHUD();
        notice.close();
      };
    } catch { inApp(); }
  }

  function checkRecording() {
    clearTimeout(recordingTimer);
    if (!active) return;
    const now = Date.now();
    const elapsed = Math.max(0, now - active.started);
    const segment = sampleSignal.findLast(part => part.at <= elapsed);
    const nextSegment = sampleSignal.find(part => part.at > elapsed);
    const volume = active.sampleVolume || segment.volume;
    const decoding = active.sampleDecoding ? active.sampleDecoding === 'deliver' : segment.decoding;
    const previousLines = active.lines;
    if (decoding && active.deliverPhrase) active.nextPhraseAt ??= now + 800;
    else active.nextPhraseAt = null;
    const received = active.nextPhraseAt != null && now >= active.nextPhraseAt;
    if (received) active.deliverPhrase(now);

    // Only an actual phrase resets this deadline. Restoring the input level is not evidence that recognition resumed.
    const wordDeadline = (active.lastWordAt ?? active.started) + wordTimeout;
    let warning = '';
    if (now >= wordDeadline) warning = 'no-words';
    else if (active.lastWordAt != null && volume !== 'normal') warning = 'low-volume';
    const changed = active.volume !== volume || active.warning !== warning;
    if (warning !== (active.warning || '')) {
      window.diagnostics?.write('Engine', `Take ${active.order}: ${warning || 'warning cleared'}.`, warning ? 'WARN' : 'INFO');
    }
    active.volume = volume;
    active.warning = warning;
    if (active.lines !== previousLines) paint();
    else if (hud && (received || changed)) drawHUD();
    // Evaluate the take's elapsed time after sleep or timer throttling. Coalesce missed hours to one current notice.
    const completed = Math.floor(elapsed / hour);
    if (completed > active.remindedHour) {
      active.remindedHour = completed;
      if (window.prefs.hourlyReminder) sendReminder(active, completed);
    }
    const next = Math.min(nextSegment ? active.started + nextSegment.at : Infinity, active.nextPhraseAt ?? Infinity,
      now < wordDeadline ? wordDeadline : Infinity, window.prefs.hourlyReminder ? active.started + (completed + 1) * hour : Infinity);
    if (Number.isFinite(next)) recordingTimer = setTimeout(checkRecording, Math.max(0, next - Date.now()));
  }

  function remindersChanged() {
    dismissReminder();
    if (active) {
      active.remindedHour = Math.floor(Math.max(0, Date.now() - active.started) / hour);
      checkRecording();
    }
  }

  function start(origin) {
    const { retain, retainAudio } = window.prefs;
    const home = origin === 'home' && dictation(mode);
    const candidate = dictation(mode) ? [...finishing.values()].reverse().find(take => take.home === home && dictation(take.mode) && take.retain === retain && take.retainAudio === retainAudio) : null;
    const order = ++sequence;
    const destination = prefs.layout === 'append' ? prefs.file.trim() : prefs.folder.trim() ? `${prefs.folder.trim()}/Field note ${order}.md` : '';
    const take = { order, mode, home, destination, started: Date.now(), ...prefs, retain, retainAudio, routes: capturePreferences.routes(mode), language: window.prefs.language, model: window.prefs.model, candidate, choice: candidate ? 'ask' : 'new', lines: 0 };
    restrictRetention(take);
    active = take;
    window.diagnostics?.write('Capture', `Take ${order} started: ${mode}, ${take.routes.length} source(s), destination ${home ? 'Home' : 'mode default'}.`);
    window.diagnostics?.write('Engine', `Take ${order}: sample decoder started; model ${take.model}, language ${take.language}.`);
    if (home) homeDemo.start(take);
    active.remindedHour = 0;
    startCue(take);
    hudMenu = false;
    if (window.prefs?.hud !== false) ensureHUD();
    // Leave enough phrases after the scripted quiet passage to demonstrate real decoding recovery.
    const text = sampleText(take);
    const phrases = text.match(/(?:\S+\s*){1,3}/g);
    let next = 0;
    take.preview = '';
    take.deliverPhrase = now => {
      if (next === 0) window.diagnostics?.write('Engine', `Take ${order}: first decoded words after ${now - take.started} ms.`);
      take.preview += phrases[next++];
      take.lastWordAt = now;
      if (take.home) homeDemo.update(take);
      take.lines = next === phrases.length ? 2 : Number(take.preview.length >= sampleText(take, 1).length);
      take.nextPhraseAt = next < phrases.length ? now + 1200 : null;
      if (next === phrases.length) take.deliverPhrase = null;
    };
    checkRecording();
    paint();
  }

  function stop() {
    const take = active;
    active = null;
    if (take.home) homeDemo.stop(take);
    clearTimeout(recordingTimer);
    dismissReminder();
    take.seconds = Math.max(1, Math.round((Date.now() - take.started) / 1000));
    window.diagnostics?.write('Capture', `Take ${take.order} stopped after ${take.seconds} s; finalization queued.`);
    finishing.set(take.order, take);
    paint();
    app().toast('Finishing in the background. You can record again now.');
    setTimeout(() => {
      take.ready = true;
      settle();
    }, 4000);
  }

  function toggle(origin) {
    if (active) stop();
    else start(origin);
  }

  function insertRecord(record) {
    // Order by capture/import start rather than asynchronous completion.
    const index = records.findIndex(other => (other.order || 0) < record.order);
    records.splice(index < 0 ? records.length : index, 0, record);
  }

  // Consent can narrow while work is pending. Re-enabling retention applies to future jobs, never retroactively.
  function restrictRetention(item) {
    const settings = window.prefs;
    item.retain &&= settings.retain;
    item.retainAudio &&= settings.retainAudio;
    item.textHours = Math.min(item.textHours ?? Infinity, settings.textHours);
    item.audioHours = Math.min(item.audioHours ?? Infinity, settings.audioHours);
    if (!item.retainAudio || !item.sample) return;
    if (settings.importMaxSeconds != null && item.sample.seconds > settings.importMaxSeconds) item.audioNotice = 'Audio skipped: import duration limit exceeded.';
    else if (settings.importMaxMB != null && item.sample.sizeMB > settings.importMaxMB) item.audioNotice = 'Audio skipped: import size limit exceeded.';
    if (item.audioNotice) item.retainAudio = false;
  }

  function restrictPendingRetention() {
    if (active) restrictRetention(active);
    finishing.forEach(restrictRetention);
    for (const job of jobs) if (!job.record) restrictRetention(job);
  }

  function clearArchivedText(archived) {
    // A destination can reveal the full Markdown notebook. Audio-only History gets neither that link nor the entry.
    if (!archived.file) archived.title = `${archived.mode} · Take ${archived.order}`;
    archived.text = '';
    delete archived.markdownEntry;
    delete archived.destination;
    delete archived.notice;
    delete archived.textUntil;
  }

  function scheduleExpiry(deadline) {
    clearTimeout(expiryTimer);
    nextExpiry = deadline;
    // setTimeout accepts a signed 32-bit delay; re-check the wall clock for longer windows or after suspension.
    if (Number.isFinite(deadline)) expiryTimer = setTimeout(() => {
      if (Date.now() < nextExpiry) scheduleExpiry(nextExpiry);
      else expireHistory();
    }, Math.min(2_147_483_647, Math.max(0, deadline - Date.now())));
  }

  function expireHistory() {
    const now = Date.now();
    if (now < nextExpiry) return;
    let next = Infinity;
    const changed = new Set();
    for (let i = records.length - 1; i >= 0; i--) {
      const record = records[i];
      if (record.textUntil <= now) {
        clearArchivedText(record);
        changed.add(record);
      }
      if (record.audioUntil <= now) {
        if (record.audioUrls) {
          // Revoking a URL alone does not stop a player that has already buffered the clip.
          for (const player of document.querySelectorAll('#modal audio')) {
            if (!record.audioUrls.includes(player.getAttribute('src'))) continue;
            player.pause();
            player.removeAttribute('src');
            player.load();
          }
          record.audioUrls.forEach(url => URL.revokeObjectURL(url));
        }
        delete record.audioUrls;
        delete record.audioUntil;
        record.tracks = [];
        record.audioNotice = 'Archived audio expired.';
        changed.add(record);
      }
      if (changed.has(record) && !record.text && !record.tracks?.length) records.splice(i, 1);
      next = Math.min(next, record.textUntil ?? Infinity, record.audioUntil ?? Infinity);
    }
    scheduleExpiry(next);
    if (!changed.size) return;
    window.diagnostics?.write('History', `Retention expiry updated ${changed.size} record(s).`);
    if (['Home', 'History', 'Imports'].includes(app().page)) app().paint();
    const modal = document.getElementById('modal');
    if (!modal.open) return;
    if (modal.querySelector('[data-recents]')) refreshRecentRows();
    else if (viewedResult && modal.querySelector('[data-retention-view]')) {
      const { record, view } = viewedResult;
      const archived = view === 'history' ? record : record.archive;
      if (!changed.has(archived)) return;
      if (view === 'history' && !record.text && !record.tracks?.length) {
        viewedResult = null;
        app().dialog('History entry expired', '<p>This entry has no remaining transcript or audio in History.</p>');
      } else {
        showRecord(record, view);
      }
    }
  }

  function archiveResult(result, policy, tracks) {
    window.diagnostics?.write('History', `Result ${result.order}: retain text=${Boolean(policy.retain)}, audio tracks=${tracks.length}.`);
    if (!policy.retain && !tracks.length) return null;
    const now = Date.now();
    const archived = { ...result, tracks };
    if (policy.retain) archived.textUntil = now + policy.textHours * 3_600_000;
    else clearArchivedText(archived);
    if (tracks.length) archived.audioUntil = now + policy.audioHours * 3_600_000;
    insertRecord(archived);
    // Current results own their delivered text; only their History entry owns retained audio and its lifetime.
    result.archive = archived;
    const deadline = Math.min(archived.textUntil ?? Infinity, archived.audioUntil ?? Infinity);
    if (deadline < nextExpiry) scheduleExpiry(deadline);
    if (archived.text) refreshRecentRows();
    return archived;
  }

  function finishGroup(take, parts) {
    const transcripts = parts.map(part => sampleText(part));
    window.diagnostics?.write('Engine', `Sample finalization complete for take(s) ${parts.map(part => part.order).join(', ')}.`);
    parts.forEach((part, index) => usageStats.recordTake({mode: part.mode, started: part.started, seconds: part.seconds, text: transcripts[index]}));
    const text = transcripts.join(' ');
    const seconds = parts.reduce((total, part) => total + part.seconds, 0);
    parts.forEach(restrictRetention);
    const retain = parts.every(part => part.retain) && (take.mode !== 'Lecture' || take.captions);
    const retainAudio = parts.every(part => part.retainAudio) && (take.mode !== 'Lecture' || take.audio);
    if (take.mode === 'Lecture' && !take.captions && !retainAudio) {
      window.diagnostics?.write('History', `Take ${take.order}: live captions ended; neither transcript nor audio retained.`);
      return 'Live captions ended. Nothing was kept.';
    }
    const profile = profiles[take.mode === 'Agentic' ? 'Dictation' : take.mode];
    const record = {
      id: `take-${take.order}`, order: take.order, title: take.candidate ? 'One more thing' : profile.title,
      mode: take.mode, time: timeLabel(take.started), duration: duration(seconds), seconds,
      text: take.mode === 'Lecture' && !take.captions ? '' : text, model: take.model,
      source: [...new Set(parts.flatMap(part => part.routes))].join(', '), language: [...new Set(parts.map(part => part.language))].join(', ')
    };
    if (take.mode === 'Notes' && /\.md$/i.test(take.destination)) {
      record.destination = take.destination;
      const previous = notebooks.get(take.destination);
      const started = new Date(take.started);
      const prefix = take.prefix.replaceAll('{date}', started.toLocaleDateString()).replaceAll('{time}', started.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }));
      record.markdownEntry = prefix + text;
      notebooks.set(take.destination, previous ? previous + take.separator + record.markdownEntry : record.markdownEntry);
      window.diagnostics?.write('Delivery', `Take ${take.order}: Markdown entry saved to the demo notebook.`);
    }
    if (take.mode === 'Notes' && !record.destination) {
      record.notice = 'No Markdown file was written. Choose a .md notebook or a folder in Capture modes.';
      window.diagnostics?.write('Delivery', `Take ${take.order}: invalid Markdown destination; transcript remains available.`, 'WARN');
    }
    const tracks = retainAudio ? [...new Set(parts.flatMap(part => part.routes))] : [];
    if (take.home) homeDemo.finish(parts, text);
    else if (dictation(take.mode)) {
      demoEditor += `${demoEditor ? '\n\n' : ''}${text}`;
      window.diagnostics?.write('Delivery', `Take ${take.order}: transcript delivered to demo editor.`);
    }
    lastCapture = record;
    const archived = archiveResult(record, {
      retain,
      textHours: Math.min(...parts.map(part => part.textHours)),
      audioHours: Math.min(...parts.map(part => part.audioHours))
    }, tracks);
    if (record.notice) return 'Markdown destination unavailable. The transcript is ready in Capture modes.';
    return archived ? `“${archived.title}” is ready in History.` : 'Sample finished. View the last result in Capture modes; nothing was added to History.';
  }

  function settle() {
    let message;
    const outstanding = [...finishing.values(), ...(active ? [active] : [])];
    function root(take) {
      while (take.choice === 'append') take = take.candidate;
      return take;
    }
    for (const take of finishing.values()) {
      if (!take.ready || take.choice !== 'new') continue;
      const parts = outstanding.filter(other => root(other) === take);
      // Hold a possible append until its routing decision is known. Deliver the group once, in spoken order.
      if (parts.some(part => !part.ready) || outstanding.some(other => other.choice === 'ask' && root(other.candidate) === take)) continue;
      if (dictation(take.mode) && [...finishing.values()].some(other => other.order < take.order && dictation(other.mode))) continue;
      message = finishGroup(take, parts);
      for (const part of parts) finishing.delete(part.order);
    }
    paint();
    if (message) app().toast(message);
  }

  function routing() {
    const takes = [...finishing.values(), ...(active ? [active] : [])];
    return takes.filter(take => take.choice === 'ask').map(take => `
      <div class="stack" style="padding:10px 0" role="group" aria-label="Route take ${take.order}">
        <strong>Where should take ${take.order} go?</strong>
        <small>Take ${take.candidate.order} was finishing when you started.</small>
        <div class="toolrow">${button('route', `Append to take ${take.candidate.order}`, 'plus', { data: { id: take.order, choice: 'append' } })}
        ${button('route', 'Keep separate', 'layers', { data: { id: take.order, choice: 'new' } })}</div>
      </div>`).join('');
  }

  function recordRow(record) {
    const summary = record.text || 'Audio tracks only · no transcript retained';
    return `<button type="button" class="listrow" data-act="studio-open" data-id="${esc(record.id)}" style="display:flex;align-items:center;gap:12px;width:100%;text-align:left;font:inherit;color:inherit">
      ${badge(record.mode)}<span style="flex:1;min-width:0"><strong style="display:block">${esc(record.title)}</strong><small class="muted" style="display:block;overflow:hidden;white-space:nowrap;text-overflow:ellipsis">${esc(summary)}</small></span>
      <small class="muted" style="white-space:nowrap;text-align:right">${esc(record.mode)} · ${esc(record.duration)}<br>${esc(record.time)}</small>${icon('chevron')}</button>`;
  }

  const searchKey = text => text.trim().replace(/\s+/g, ' ').toLowerCase();
  const matchesHistory = (record, query) => !query || searchKey(`${record.title} ${record.file || ''} ${record.text || ''}`).includes(query);

  function historyRows() {
    expireHistory();
    const needle = searchKey(searchText);
    const modeFilter = historyFilter === 'Imports' ? 'Import' : historyFilter;
    const visible = records.filter(record => (modeFilter === 'All' || record.mode === modeFilter) && matchesHistory(record, needle));
    return visible.map(record => recordRow(record)).join('') || '<p class="muted">No matching recordings. Try another mode or search term.</p>';
  }

  function renderHistory() {
    expireHistory();
    return `<div class="stack">
      ${finishing.size ? `<div class="panel stack"><strong>${icon('clock')} ${finishing.size} ${finishing.size === 1 ? 'take' : 'takes'} finishing</strong>${routing()}<small class="muted">Only retained text or audio appears below.</small></div>` : ''}
      <section class="panel stack"><div class="sectionhead"><div><span class="eyebrow">Library</span><h2>Recordings</h2></div><span class="chip">${records.length} entries</span></div>
        <div class="toolrow">${icon('search')}<input class="field" id="studio-search" type="search" aria-label="Search recordings" placeholder="Search titles and transcripts" value="${esc(searchText)}" style="flex:1;min-width:12ch"></div>
        <div class="toolrow" aria-label="Filter recordings">${['All', 'Imports', ...modes].map(name => button('filter', name, null, { cls: historyFilter === name ? 'btn primary' : 'btn', data: { value: name }, pressed: historyFilter === name })).join('')}</div>
        <div id="studio-record-list">${historyRows()}</div></section></div>`;
  }

  function transcriptHtml(record) {
    if (!record.text) return '<p class="muted">No transcript retained.</p>';
    if (record.mode === 'Meeting') return record.text.split('\n').map(line => {
      const tag = /^(Speaker \d+): (.*)$/.exec(line);
      return tag ? `<p><span class="chip">${esc(tag[1])}</span> ${esc(tag[2])}</p>` : `<p>${esc(line)}</p>`;
    }).join('');
    return `<p style="white-space:pre-wrap;line-height:1.65">${esc(record.text)}</p>`;
  }

  // The media is a quiet one-second PCM example, regardless of the illustrative source duration.
  function syntheticClip(track) {
    const pitch = { 'Computer playback': 330, 'Room microphone': 220, 'Orchard walk.m4a': 392, 'Rain on glass.wav': 440, 'Afternoon bells.mp3': 523 }[track] || 262;
    const rate = 8000;
    const bytes = new Uint8Array(44 + rate);
    const view = new DataView(bytes.buffer);
    const tag = (offset, text) => bytes.set(new TextEncoder().encode(text), offset);
    tag(0, 'RIFF');
    view.setUint32(4, bytes.length - 8, true);
    tag(8, 'WAVEfmt ');
    view.setUint32(16, 16, true); // Standard PCM format header.
    view.setUint16(20, 1, true);  // PCM.
    view.setUint16(22, 1, true);  // Mono.
    view.setUint32(24, rate, true);
    view.setUint32(28, rate, true); // Each frame is a single unsigned byte.
    view.setUint16(32, 1, true);
    view.setUint16(34, 8, true);
    tag(36, 'data');
    view.setUint32(40, rate, true);
    for (let i = 0; i < rate; i++) {
      const t = i / rate;
      bytes[44 + i] = Math.round(128 + 12 * Math.sin(2 * Math.PI * pitch * t) * Math.sin(Math.PI * t) ** 2);
    }
    return URL.createObjectURL(new Blob([bytes], { type: 'audio/wav' }));
  }

  function openRecord(id, view = 'history') {
    expireHistory();
    let record;
    if (view === 'history') record = records.find(item => item.id === id);
    if (view === 'capture' && lastCapture?.id === id) record = lastCapture;
    if (view === 'queue') record = jobs.find(job => job.record?.id === id)?.record;
    if (!record) return;
    showRecord(record, view);
  }

  function showRecord(record, view) {
    const id = record.id;
    viewedResult = { record, view };
    const archived = view === 'history' ? record : record.archive;
    const tracks = archived?.tracks || [];
    if (tracks.length) archived.audioUrls ??= tracks.map(syntheticClip);
    app().dialog(record.title, `<div class="stack" data-retention-view>
      <div class="toolrow"><span class="chip">${icon(record.mode === 'Import' ? 'folder' : profiles[record.mode].icon)} ${esc(record.mode)}</span><span class="muted">${esc(record.time)} · ${esc(record.duration)}</span></div>
      ${record.file ? `<small class="muted">Sample file: ${esc(record.file)} · ${esc(record.sizeMB)} MB · Language: ${esc(record.language)} · prepared example, no recognition</small>` : ''}
      ${view === 'history' ? '' : '<small class="muted">Current result · available only in this page. History follows your retention choices.</small>'}
      ${record.source ? `<small class="muted">Sample input: ${esc(record.source)} · ${esc(record.model)} model preview${record.language ? ` · Language: ${esc(record.language)}` : ''}</small>` : ''}
      <section><span class="eyebrow">Transcript</span>${transcriptHtml(record)}</section>
      ${record.notice ? `<p>${esc(record.notice)}</p>` : ''}
      ${record.destination ? `<div class="rowline"><span>${icon('folder')} ${esc(record.destination)}</span>${button('markdown', view === 'history' ? 'View Markdown entry' : 'View Markdown notebook', 'note', { data: { id } })}</div>` : ''}
      <section class="stack"><span class="eyebrow">Audio</span>${tracks.length ? `<small class="muted">Synthetic audio preview · one-second tones, not the original recording or spoken transcript.</small>${tracks.map((track, index) => `<div class="stack"><strong>${esc(track)}</strong><audio aria-label="${esc(track)} · synthetic preview" controls preload="metadata" style="max-width:100%" src="${esc(archived.audioUrls[index])}"></audio></div>`).join('')}` : `<span class="muted">${esc(archived?.audioNotice || record.audioNotice || 'No audio retained.')}</span>`}</section>
      ${record.mode === 'Agentic' ? '<p class="muted">Plain dictation was used. No agent was contacted.</p>' : ''}
      ${record.text ? button('copy', 'Copy to demo clipboard', 'copy', { data: { id } }) : ''}</div>`);
  }

  function importBatch(samples) {
    samples.forEach((sample, index) => {
      const job = { order: ++sequence, started: Date.now(), sample, stage: 0, language: window.prefs.language, retain: window.prefs.retain, retainAudio: window.prefs.retainAudio };
      window.diagnostics?.write('Imports', `Import ${job.order} queued.`);
      restrictRetention(job);
      jobs.unshift(job);
      setTimeout(() => {
        job.stage = 1;
        window.diagnostics?.write('Engine', `Import ${job.order}: processing prepared sample.`);
        paint();
      }, 650 + 250 * index);
      setTimeout(() => {
        job.stage = 2;
        restrictRetention(job);
        job.record = { id: `import-${job.order}`, order: job.order, title: sample.title, mode: 'Import', file: sample.file, sizeMB: sample.sizeMB, language: job.language, time: timeLabel(job.started), text: sample.text, duration: duration(sample.seconds), audioNotice: job.audioNotice };
        const retained = archiveResult(job.record, job, job.retainAudio ? [sample.file] : []);
        window.diagnostics?.write('Imports', `Import ${job.order} complete.${job.audioNotice ? ' Imported audio exceeded a retention limit.' : ''}`);
        usageStats.recordImport({started: job.started});
        paint();
        app().toast(`“${sample.title}” is ready in ${retained ? 'History' : 'the import queue'}.`);
      }, 3800 + 1100 * index);
    });
    paint();
    app().toast(`${samples.length === 1 ? 'One sample' : `${samples.length} samples`} queued. You can keep recording.`);
  }

  function renderImports() {
    expireHistory();
    const running = jobs.filter(job => !job.record).length;
    function historyStatus(job) {
      const archived = job.record?.archive;
      const retained = [archived?.text && 'text', archived?.tracks?.length && 'audio'].filter(Boolean);
      if (retained.length) return `History: ${retained.join(' and ')}`;
      return archived ? 'History entry expired' : 'Not kept in History';
    }
    return `<div class="stack"><section class="panel stack">
      <div class="sectionhead"><div><span class="eyebrow">Audio to text</span><h2>Import recordings</h2></div>${icon('upload')}</div>
      <p class="muted">Try a prepared file or the three examples in the Field sounds folder. Open each sample transcript here; find retained text and audio in History.</p>
      <div class="toolrow">${button('import-file', 'Add sample file', 'upload', { cls: 'btn primary' })}${button('import-folder', 'Add sample folder', 'folder')}${button('import-history', 'View imports in History', 'history')}</div></section>
      <section class="panel stack"><div class="sectionhead"><h2>Import queue</h2><span class="chip">${running ? `${running} in progress` : 'Ready'}</span></div>
      ${jobs.length ? jobs.map(job => `<div class="listrow rowline"><div class="toolrow">${icon('audio')}<span><strong>${esc(job.sample.file)}</strong><br><small class="muted">${duration(job.sample.seconds)} · ${job.sample.sizeMB} MB · ${['Queued', 'Processing example', 'Complete'][job.stage]}${job.record ? ` · ${historyStatus(job)}` : ''}${job.record && job.audioNotice ? ` · ${esc(job.audioNotice)}` : ''}</small></span></div>
        ${job.record ? button('open', 'View transcript', 'arrow', { data: { id: job.record.id, view: 'queue' } }) : `<span class="chip">${icon('clock')} ${job.stage ? 'Processing' : 'Waiting'}</span>`}</div>`).join('') : '<p class="muted">No files queued. Add a sample to see it progress here.</p>'}</section>
      <small class="muted">Prepared transcripts and illustrative file sizes and durations. No original file is opened, changed or uploaded.</small></div>`;
  }

  function settingRow(label, help, control) {
    return `<div class="listrow rowline"><div><strong>${label}</strong><br><small class="muted">${help}</small></div>${control}</div>`;
  }

  function switchButton(key) {
    return button('pref', prefs[key] ? 'On' : 'Off', prefs[key] ? 'check' : null, { data: { key }, pressed: prefs[key], disabled: !!active });
  }

  function modeSettings() {
    if (mode === 'Notes') {
      const append = prefs.layout === 'append';
      return settingRow('Markdown layout', 'Demo files exist only in this preview.', `<div class="toolrow">${['append', 'split'].map(key => button('layout', key === 'append' ? 'One notebook' : 'File per take', null, { data: { key }, pressed: prefs.layout === key, disabled: !!active, cls: prefs.layout === key ? 'btn primary' : 'btn' })).join('')}</div>`) +
        settingRow(append ? 'Notebook' : 'Folder', append ? 'New takes append in spoken order.' : 'Each take gets its own Markdown file.', `<label><input class="field" aria-label="Demo Markdown destination" id="studio-note-dest" value="${esc(append ? prefs.file : prefs.folder)}" ${active ? 'disabled' : ''}></label>`) +
        (append ? settingRow('Between additions', 'Defaults to two line breaks. Enter any separator.', `<textarea rows="2" aria-label="Between additions" data-note-format="separator" ${active ? 'disabled' : ''}>${esc(prefs.separator)}</textarea>`) : '') +
        settingRow('Prefix template', 'Optional Markdown before each take. Use {date} or {time} for the start of the recording.', `<textarea rows="2" aria-label="Prefix template" data-note-format="prefix" placeholder="## {date}" ${active ? 'disabled' : ''}>${esc(prefs.prefix)}</textarea>`);
    }
    if (mode === 'Meeting') return settingRow('Speaker labels', 'Mark the two voices in the sample conversation.', `<div class="toolrow">${switchButton('labels')}<button type="button" class="btn" data-act="pref-speaker-model">Get speaker model</button></div>`);
    if (mode === 'Lecture') return settingRow('Keep transcript', 'Include captions in the result. History also requires text retention in Settings.', switchButton('captions')) +
      settingRow('Keep separate audio tracks', 'Keep a synthetic sample for each selected source when audio retention is on in Settings.', switchButton('audio'));
    return settingRow('Destination', mode === 'Agentic' ? 'No agent is connected. Your words follow the Dictation route.' : 'Finished text is inserted into the simulated editor.', button('editor', 'Demo editor', 'monitor'));
  }

  function renderCapture() {
    const p = profiles[mode];
    const sampleControl = (key, label, options) => `<label class="field">${label}<select data-watch="${key}">${Object.entries(options).map(([value, text]) => `<option value="${value}"${(active[key] || '') === value ? ' selected' : ''}>${text}</option>`).join('')}</select></label>`;
    return `<div class="stack"><section class="panel stack">
      <div class="sectionhead"><div><span class="eyebrow">Capture setup</span><h2>Choose a mode</h2></div></div>
      <div class="toolrow" aria-label="Capture mode">${modes.map(name => button('mode', name, profiles[name].icon, { cls: name === mode ? 'btn primary' : 'btn', data: { value: name }, pressed: mode === name, disabled: !!active && name !== mode })).join('')}</div>
      <div class="rowline" style="padding-top:12px"><div class="toolrow">${badge(mode)}<div><strong>${esc(mode)}</strong><br><small class="muted">${esc(p.summary)}</small></div></div><span class="chip">Sample input</span></div>
      ${settingRow('Audio routes', esc(capturePreferences.routeSummary(mode)), `<button class="btn" data-go="Audio routes" data-routes-for="${mode}">Choose sources</button>`)}${modeSettings()}</section>
      <section class="panel stack"><div class="sectionhead"><div><span class="eyebrow">Preview</span><h2>${active ? 'Recording sample' : 'Try a capture'}</h2></div><span class="chip">${esc(homeCaption())}</span></div>
      <p class="muted">${active ? esc(active.lines ? sampleText(active, active.lines) : 'Listening to the sample…') : 'Start a sample here or use the floating controls while you browse the app.'}</p>
      <div class="toolrow">${button('toggle', active ? 'Stop recording' : finishing.size ? 'Record again' : 'Start recording', 'mic', { cls: 'btn primary' })}${button('hud', 'Show floating controls', 'monitor')}${lastCapture ? button('open', 'View last result', 'history', { data: { id: lastCapture.id, view: 'capture' } }) : ''}</div>${routing()}
      ${active ? `<div class="toolrow">${sampleControl('sampleVolume', 'Sample volume', { '': 'Scripted', normal: 'Normal', low: 'Low', silent: 'Silent' })}${sampleControl('sampleDecoding', 'Sample decoding', { '': 'Scripted', deliver: 'Deliver phrases', pause: 'Pause phrases' })}</div>` : ''}
      <small class="muted">The scripted sample pauses from 0:06 to 0:14. Each take plays through its prepared phrases once. While the preview is focused: ${esc(hotkeys.label('record'))} starts or stops recording, ${esc(hotkeys.label('notes'))} records Notes, and ${esc(hotkeys.label('history'))} opens transcript history.</small></section></div>`;
  }

  // Snapshot the anchor on open. Moving the mouse through the results must not move the menu with it.
  function rememberPointer(event) {
    if (event.isPrimary) lastPointer = { x: event.clientX, y: event.clientY };
  }
  document.addEventListener('pointermove', rememberPointer, { passive: true });
  document.addEventListener('pointerdown', rememberPointer, { passive: true });
  document.addEventListener('pointerout', event => { if (!event.relatedTarget) lastPointer = null; });

  function positionRecents() {
    const list = document.getElementById('recent-results');
    if (!list || !list.closest('dialog').open) return;
    updateOlderButton(list);
    const dialog = list.closest('dialog');
    const { width, height } = dialog.getBoundingClientRect();
    const availableX = document.documentElement.clientWidth - width;
    const availableY = window.innerHeight - height;
    const x = recentAnchor?.x ?? availableX / 2;
    const y = recentAnchor?.y ?? availableY / 2;
    dialog.style.setProperty('--recent-left', `${Math.max(8, Math.min(x, availableX - 8))}px`);
    dialog.style.setProperty('--recent-top', `${Math.max(8, Math.min(y, availableY - 8))}px`);
  }
  window.addEventListener('resize', positionRecents);

  function updateOlderButton(list) {
    list.parentElement.querySelector('#recent-older').hidden = list.scrollTop + list.clientHeight >= list.scrollHeight - 1;
  }

  function refreshRecentRows(resetScroll = false) {
    const list = document.getElementById('recent-results');
    if (!list || !list.closest('dialog').open) return;
    const search = document.getElementById('recent-search');
    const query = searchKey(search.value);
    const focusedId = list.contains(document.activeElement) ? document.activeElement.dataset.id : null;
    const olderHadFocus = document.activeElement.id === 'recent-older';
    const scrollTop = resetScroll ? 0 : list.scrollTop;
    const matches = records.filter(record => record.text && matchesHistory(record, query));
    list.innerHTML = matches.map(record => button('select-recent', record.text.replace(/\s+/g, ' ').trim(), null, { cls: 'recent-preview', data: { id: record.id } })).join('')
      || `<p class="muted" role="status">${query ? 'No matching transcripts.' : 'No retained transcripts yet.'}</p>`;
    list.scrollTop = scrollTop;
    positionRecents();
    // Never leave a stale row actionable after expiry, or discard a search field's focus, caret or query.
    if (focusedId) (list.querySelector(`[data-id="${CSS.escape(focusedId)}"]`) || search).focus();
    else if (olderHadFocus && document.getElementById('recent-older').hidden) search.focus();
  }

  function recents(action) {
    expireHistory();
    const dialog = document.getElementById('modal');
    const opener = document.activeElement;
    if (!dialog.open) recentInvoker = opener;
    const box = opener !== document.body && !dialog.contains(opener) ? opener.getBoundingClientRect() : null;
    recentAnchor = (action === 'insert' && lastPointer) || (box && { x: box.left, y: box.bottom });
    app().dialog('Recent transcripts', `<div data-recents>
      <input id="recent-search" type="search" placeholder="Search transcripts" aria-label="Search transcripts" aria-controls="recent-results" autofocus>
      <div id="recent-results" role="group" aria-label="Matching transcripts"></div>
      <div class="recent-footer"><select id="recent-action" aria-label="Action when selecting a transcript"><option value="copy">Copy to demo clipboard</option><option value="insert">Insert into demo editor</option></select>
      <button type="button" class="iconbtn" id="recent-older" title="Older matching transcripts" aria-label="Older matching transcripts" aria-controls="recent-results" hidden>${icon('arrow')}</button></div></div>`);
    document.getElementById('recent-action').value = action;
    const search = document.getElementById('recent-search');
    const list = document.getElementById('recent-results');
    search.addEventListener('input', () => { expireHistory(); refreshRecentRows(true); });
    list.addEventListener('scroll', () => updateOlderButton(list));
    document.getElementById('recent-older').addEventListener('click', () => {
      const bottom = list.getBoundingClientRect().bottom;
      const next = Array.from(list.children).find(row => row.getBoundingClientRect().bottom > bottom + 1);
      if (!next) return;
      next.scrollIntoView({ block: 'start' });
      next.focus({ preventScroll: true });
      updateOlderButton(list);
    });
    search.parentElement.addEventListener('keydown', event => {
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.isComposing) return;
      if (event.key === 'Escape') {
        // A native search field otherwise consumes the first Escape to clear its value.
        event.preventDefault();
        event.stopPropagation();
        dialog.close();
        return;
      }
      const first = list.querySelector('button');
      const row = event.target.closest('.recent-preview');
      if (!first || (!row && event.target !== search)) return;
      if (event.key === 'ArrowDown') (row?.nextElementSibling || row || first).focus();
      else if (event.key === 'ArrowUp') (row?.previousElementSibling || search).focus();
      else if (event.key === 'Enter' && event.target === search) first.click();
      else return;
      event.preventDefault();
    });
    refreshRecentRows(true);
    search.focus({ preventScroll: true });
  }

  function hideHUD() {
    if (hud) hudPlacement = hud.remove();
    hud = null;
    hudMenu = false;
  }

  function positionHUD() {
    hud?.position();
  }

  function ensureHUD() {
    hud ??= new FloatingHUD(icon, hudPlacement);
  }

  function drawHUD() {
    const menu = hudMenu ? `<div class="toolrow" aria-label="Choose capture mode">${modes.map(name => button('mode', name, profiles[name].icon, { data: { value: name }, pressed: name === mode })).join('')}</div>` : '';
    hud.update({ mode, menu: hudMenu, recording: !!active, started: active?.started, caption: active?.preview?.trimEnd() || '',
      scale: window.prefs.hudScale, volume: active?.volume, warning: active?.warning,
      busy: !!active || !!finishing.size || hudMenu, autoCollapse: window.prefs.collapseHUD,
      detail: active ? `Recording sample · ${routeFor(active)} · ${active.cue}` : finishing.size ? homeCaption() : '',
      extra: menu + routing() });
  }

  function showHUD(expand = true) {
    ensureHUD();
    drawHUD();
    if (expand) {
      hud.reveal(document.activeElement?.matches('[data-act="hud"]:focus-visible,[data-act="studio-hud"]:focus-visible'));
      hud.scheduleCollapse(1800);
    }
  }

  function handle(action, control) {
    const data = control?.dataset || {};
    switch (action) {
      case 'studio-mode': setMode(data.value); break;
      case 'studio-toggle': toggle(); break;
      case 'studio-hud': showHUD(); break;
      case 'studio-hide': hideHUD(); break;
      case 'studio-hud-menu': hudMenu = !hudMenu; drawHUD(); break;
      case 'studio-reminder-stop': if (active) stop(); break;
      case 'studio-reminder-dismiss': dismissReminder(); break;
      case 'studio-open': openRecord(data.id, data.view); break;
      case 'studio-import-history':
        historyFilter = 'Imports';
        searchText = '';
        app().go('History');
        break;
      case 'studio-filter': historyFilter = data.value; paint(); break;
      case 'studio-route': {
        const take = active?.order === Number(data.id) ? active : finishing.get(Number(data.id));
        if (!take || take.choice !== 'ask' || !['append', 'new'].includes(data.choice)) break;
        take.choice = data.choice;
        window.diagnostics?.write('Delivery', `Take ${take.order}: ${take.choice === 'append' ? 'appended to preceding take' : 'kept separate'}.`);
        settle();
        break;
      }
      case 'studio-layout':
        if (!active && ['append', 'split'].includes(data.key)) { prefs.layout = data.key; paint(); }
        break;
      case 'studio-pref':
        if (!active && ['captions', 'audio', 'labels'].includes(data.key)) { prefs[data.key] = !prefs[data.key]; paint(); }
        break;
      case 'studio-import-file': importBatch([importSamples[0]]); break;
      case 'studio-import-folder': importBatch(importSamples); break;
      case 'studio-markdown': {
        expireHistory();
        const record = viewedResult?.record;
        if (record?.id !== data.id || !record.destination) break;
        const entryOnly = viewedResult.view === 'history';
        const markdown = entryOnly ? record.markdownEntry ?? record.text : notebooks.get(record.destination);
        app().dialog(record.destination, `<div class="stack"${entryOnly ? ' data-retention-view' : ''}><span class="eyebrow">${entryOnly ? 'Retained Markdown entry' : 'In-memory Markdown notebook'}</span><pre style="white-space:pre-wrap;overflow-wrap:anywhere">${esc(markdown || '')}</pre></div>`);
        break;
      }
      case 'studio-editor':
        app().dialog('Demo editor', `<p style="white-space:pre-wrap">${esc(demoEditor || 'Text from Dictation will appear here.')}</p>`);
        break;
      case 'studio-recents': recents('copy'); break;
      case 'studio-copy':
      case 'studio-select-recent': {
        expireHistory();
        const record = action === 'studio-copy' ? viewedResult?.record : records.find(item => item.id === data.id);
        if (record?.id !== data.id || !record.text) break;
        if (action === 'studio-select-recent' && document.getElementById('recent-action')?.value === 'insert') {
          demoEditor += `${demoEditor ? '\n\n' : ''}${record.text}`;
          app().dialog('Inserted into demo editor', `<p style="white-space:pre-wrap">${esc(record.text)}</p>`);
        } else {
          demoClipboard = record.text;
          app().dialog('Demo clipboard', `<p style="white-space:pre-wrap">${esc(demoClipboard)}</p>`);
        }
        if (action === 'studio-select-recent') document.querySelector('#modal [data-act="close"]').focus();
        break;
      }
      default: return false;
    }
    return true;
  }

  document.getElementById('modal').addEventListener('close', event => {
    if (event.currentTarget.open) return;
    viewedResult = null;
    document.querySelectorAll('#modal audio').forEach(player => player.pause());
    const content = document.getElementById('modal-content');
    if (content.querySelector('[data-retention-view],[data-recents]')) content.replaceChildren();
    if (recentInvoker && (document.activeElement === document.body || event.currentTarget.contains(document.activeElement))) {
      // The idle HUD can collapse, or a background completion can replace the original workspace control.
      if (recentInvoker.closest('#studio-hud')) hud?.reveal();
      const fallback = document.querySelector('dialog[open] [tabindex="-1"], #desk:not([hidden]) [data-act="restore"]') || document.getElementById('content');
      (recentInvoker !== document.body && recentInvoker.isConnected && recentInvoker.checkVisibility() ? recentInvoker : fallback).focus({ preventScroll: true });
    }
    recentInvoker = null;
  });
  document.addEventListener('visibilitychange', () => { if (!document.hidden) expireHistory(); });
  window.addEventListener('pageshow', expireHistory);
  document.addEventListener('change', event => {
    if (active && ['sampleVolume', 'sampleDecoding'].includes(event.target.dataset.watch)) {
      active[event.target.dataset.watch] = event.target.value;
      checkRecording();
    }
    if (event.target.dataset?.change === 'pref-hud') {
      if (event.target.checked) showHUD();
      else hideHUD();
    }
  });
  document.addEventListener('input', event => {
    if (event.target.id === 'studio-search') {
      searchText = event.target.value;
      const rows = document.getElementById('studio-record-list');
      if (rows) rows.innerHTML = historyRows();
    }
    // Track each keystroke: a shell repaint or immediate shortcut must not discard the edited destination.
    if (event.target.id === 'studio-note-dest' && !active) prefs[prefs.layout === 'append' ? 'file' : 'folder'] = event.target.value;
    if (!active && ['prefix','separator'].includes(event.target.dataset.noteFormat)) prefs[event.target.dataset.noteFormat] = event.target.value;
  });
  document.addEventListener('keydown', event => {
    if (!app() || !document.hasFocus()) return;
    const command = hotkeys.match(event);
    if (!command) return;
    event.preventDefault();
    if (command === 'record') toggle();
    else if (command === 'history') recents('insert');
    else if (active && active.mode !== 'Notes') app().toast('Stop the active sample before starting Notes.');
    else { mode = 'Notes'; toggle(); }
  });
  window.addEventListener('resize', positionHUD);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) checkRecording(); });
  window.addEventListener('pageshow', checkRecording);
  document.addEventListener('scroll', positionHUD, true);

  window.studio = {
    get mode() { return mode; }, modes, get records() { expireHistory(); return records; },
    get live() { return !!active; },
    get pending() { return finishing.size + jobs.filter(job => !job.record).length; },
    setMode, toggle, homeCaption, renderHistory, renderImports, renderCapture, openRecord, handle, showHUD, positionHUD, restrictPendingRetention,
    refreshHUD() { if (hud) drawHUD(); }, remindersChanged,
    testReminder() { if (window.prefs.hourlyReminder) sendReminder(null, 0); }
  };
})();
