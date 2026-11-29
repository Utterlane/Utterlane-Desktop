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
    { file: 'Orchard walk.m4a', title: 'Orchard walk', seconds: 155, text: 'The gravel gives way to grass just after the gate. From there the loudest sound is the water moving under the footbridge.' },
    { file: 'Rain on glass.wav', title: 'Rain on glass', seconds: 74, text: 'From inside the greenhouse the rain sounds like a handful of seeds falling on paper.' },
    { file: 'Afternoon bells.mp3', title: 'Afternoon bells', seconds: 138, text: 'The small bell rings twice before the hour. Keep a little silence at the end of the recording.' }
  ];
  const records = [
    { id: 'garden', title: 'The listening garden', mode: 'Notes', duration: '02:14', time: 'Today, 10:42 AM', text: 'The garden sounds different before the gates open. Put the first listening bench beside the birches, where the leaves move even on a still morning.\n\nFor the next walk: bring a small map and leave room for people to mark what they hear.', destination: 'Notes/Inbox.md' },
    { id: 'review', title: 'Weekly design review', mode: 'Meeting', duration: '18:36', time: 'Today, 9:15 AM', text: 'Speaker 1: The new entrance sign is easier to read from the path.\nSpeaker 2: Let us try it at the lower height before we send it to print.\nSpeaker 1: I will bring both versions on Thursday.' },
    { id: 'memory', title: 'Sound and memory', mode: 'Lecture', duration: '32:08', time: 'Yesterday, 3:20 PM', text: 'A familiar sound can bring back a place before we can name it. Think of a door closing in a house you have not visited for years.', tracks: ['Computer playback'] },
    { id: 'follow-up', title: 'A quick follow-up', mode: 'Dictation', duration: '00:28', time: 'Yesterday, 11:06 AM', text: 'I have added the revised map to the meeting notes. Let me know if the west entrance needs a clearer label.' }
  ];
  const notebooks = new Map([[records[0].destination, records[0].text]]);
  const prefs = { layout: 'append', file: 'Notes/Inbox.md', folder: 'Notes', separator: '\n\n', prefix: '', labels: true, captions: false, audio: false, extraMic: false };
  const finishing = new Map();
  const jobs = [];
  let mode = 'Dictation';
  let active = null;
  let sequence = 0;
  let lastCapture = null;
  let historyFilter = 'All';
  let searchText = '';
  let demoClipboard = '';
  let demoEditor = '';
  let recentAction = 'copy';
  let hud = null;
  let hudPinned = false;
  let hudMenu = false;
  let hudPosition = { x: 0.5, y: 0.94 };
  const hudWidths = { compact: 350, lecture: 510 };
  let cueContext;

  const app = () => window.app;
  const esc = text => app().esc(String(text));
  const icon = name => app().icon(name);
  const dictation = name => name === 'Dictation' || name === 'Agentic';
  const keepHistory = () => window.prefs?.retain !== false;
  const routeFor = take => take.mode === 'Notes' ? take.destination || 'Transcript only' : take.mode === 'Lecture' ? 'Live captions' : dictation(take.mode) ? 'Demo editor' : keepHistory() ? 'History' : 'Current result';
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
      if (take.mode === 'Lecture' && take.extraMic && index === 1) return 'Room microphone: Could you play that final note again?';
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

  function start() {
    const retain = keepHistory();
    const candidate = dictation(mode) ? [...finishing.values()].reverse().find(take => dictation(take.mode) && take.retain === retain) : null;
    const order = ++sequence;
    const destination = prefs.layout === 'append' ? prefs.file.trim() : prefs.folder.trim() ? `${prefs.folder.trim()}/Field note ${order}.md` : '';
    const take = { order, mode, destination, started: Date.now(), ...prefs, retain, mic: window.prefs?.mic || 'Laptop microphone', model: window.prefs?.model || 'English', candidate, choice: candidate ? 'ask' : 'new', lines: 0 };
    active = take;
    startCue(take);
    hudMenu = false;
    if (window.prefs?.hud !== false) ensureHUD();
    paint();
    // Only publish a change when a new sample segment arrives. No polling or microphone lifecycle to manage.
    for (const [i, delay] of [800, 2300].entries()) {
      setTimeout(() => {
        if (active !== take) return;
        take.lines = i + 1;
        paint();
      }, delay);
    }
  }

  function stop() {
    const take = active;
    active = null;
    take.seconds = Math.max(1, Math.round((Date.now() - take.started) / 1000));
    finishing.set(take.order, take);
    paint();
    app().toast('Finishing in the background. You can record again now.');
    setTimeout(() => {
      take.ready = true;
      settle();
    }, 4000);
  }

  function toggle() {
    if (active) stop();
    else start();
  }

  function insertRecord(record) {
    // Order by capture/import start rather than asynchronous completion.
    const index = records.findIndex(other => (other.order || 0) < record.order);
    records.splice(index < 0 ? records.length : index, 0, record);
  }

  function finishGroup(take, parts) {
    const text = parts.map(part => sampleText(part)).join(' ');
    const seconds = parts.reduce((total, part) => total + part.seconds, 0);
    const retain = parts.every(part => part.retain) && keepHistory();
    if (take.mode === 'Lecture' && !take.captions && !take.audio) return 'Live captions ended. Nothing was kept.';
    const profile = profiles[take.mode === 'Agentic' ? 'Dictation' : take.mode];
    const record = {
      id: `take-${take.order}`, order: take.order, title: take.candidate ? 'One more thing' : profile.title,
      mode: take.mode, time: timeLabel(take.started), duration: duration(seconds), seconds,
      text: take.mode === 'Lecture' && !take.captions ? '' : text, model: take.model,
      source: take.mode === 'Lecture' ? 'Computer playback' : take.mic
    };
    if (take.mode === 'Notes' && /\.md$/i.test(take.destination)) {
      record.destination = take.destination;
      const previous = notebooks.get(take.destination);
      const started = new Date(take.started);
      const prefix = take.prefix.replaceAll('{date}', started.toLocaleDateString()).replaceAll('{time}', started.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }));
      const entry = prefix + text;
      notebooks.set(take.destination, previous ? previous + take.separator + entry : entry);
    }
    if (take.mode === 'Notes' && !record.destination) record.notice = 'No Markdown file was written. Choose a .md notebook or a folder in Capture modes.';
    if (take.mode === 'Lecture') record.tracks = take.audio ? (take.extraMic ? ['Computer playback', 'Room microphone'] : ['Computer playback']) : [];
    if (dictation(take.mode)) demoEditor += `${demoEditor ? '\n\n' : ''}${text}`;
    lastCapture = record;
    if (retain) insertRecord(record);
    if (record.notice) return 'Markdown destination unavailable. The transcript is ready in Capture modes.';
    return retain ? `“${record.title}” is ready in History.` : 'Sample finished. View the last result in Capture modes; History is off.';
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
    if (!active && !finishing.size && !hudPinned) hideHUD();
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

  function recordRow(record, recent = false) {
    const summary = record.text || 'Audio tracks only · no transcript retained';
    return `<button type="button" class="listrow" data-act="studio-${recent ? 'select-recent' : 'open'}" data-id="${esc(record.id)}" style="display:flex;align-items:center;gap:12px;width:100%;text-align:left;font:inherit;color:inherit">
      ${badge(record.mode)}<span style="flex:1;min-width:0"><strong style="display:block">${esc(record.title)}</strong><small class="muted" style="display:block;overflow:hidden;white-space:nowrap;text-overflow:ellipsis">${esc(summary)}</small></span>
      <small class="muted" style="white-space:nowrap;text-align:right">${esc(record.mode)} · ${esc(record.duration)}<br>${esc(record.time)}</small>${icon('chevron')}</button>`;
  }

  function historyRows() {
    const needle = searchText.trim().toLowerCase();
    const visible = records.filter(record => (historyFilter === 'All' || record.mode === historyFilter) && `${record.title} ${record.text}`.toLowerCase().includes(needle));
    return visible.map(record => recordRow(record)).join('') || '<p class="muted">No matching recordings. Try another mode or search term.</p>';
  }

  function renderHistory() {
    return `<div class="stack">
      ${finishing.size ? `<div class="panel stack"><strong>${icon('clock')} ${finishing.size} ${finishing.size === 1 ? 'take' : 'takes'} finishing</strong>${routing()}<small class="muted">${keepHistory() ? 'Retained takes appear below.' : 'History is off. View the last result in Capture modes.'}</small></div>` : ''}
      <section class="panel stack"><div class="sectionhead"><div><span class="eyebrow">Library</span><h2>Recordings</h2></div><span class="chip">${records.length} entries</span></div>
        <div class="toolrow">${icon('search')}<input class="field" id="studio-search" type="search" aria-label="Search recordings" placeholder="Search titles and transcripts" value="${esc(searchText)}" style="flex:1;min-width:12ch"></div>
        <div class="toolrow" aria-label="Filter by mode">${['All', ...modes].map(name => button('filter', name, null, { cls: historyFilter === name ? 'btn primary' : 'btn', data: { value: name }, pressed: historyFilter === name })).join('')}</div>
        <div id="studio-record-list">${historyRows()}</div></section></div>`;
  }

  function transcriptHtml(record) {
    if (!record.text) return '<p class="muted">No transcript retained for this lecture.</p>';
    if (record.mode === 'Meeting') return record.text.split('\n').map(line => {
      const tag = /^(Speaker \d+): (.*)$/.exec(line);
      return tag ? `<p><span class="chip">${esc(tag[1])}</span> ${esc(tag[2])}</p>` : `<p>${esc(line)}</p>`;
    }).join('');
    return `<p style="white-space:pre-wrap;line-height:1.65">${esc(record.text)}</p>`;
  }

  function findRecord(id) {
    if (id == null) return null;
    const key = String(id);
    return records.find(item => String(item.id) === key) || (lastCapture && String(lastCapture.id) === key ? lastCapture : jobs.find(job => job.record && String(job.record.id) === key)?.record);
  }

  function openRecord(id) {
    const record = findRecord(id);
    if (!record) return;
    const tracks = record.tracks || [];
    app().dialog(record.title, `<div class="stack">
      <div class="toolrow"><span class="chip">${icon(profiles[record.mode].icon)} ${esc(record.mode)}</span><span class="muted">${esc(record.time)} · ${esc(record.duration)}</span></div>
      ${record.source ? `<small class="muted">Sample input: ${esc(record.source)} · ${esc(record.model)} model preview</small>` : ''}
      <section><span class="eyebrow">Transcript</span>${transcriptHtml(record)}</section>
      ${record.notice ? `<p>${esc(record.notice)}</p>` : ''}
      ${record.destination ? `<div class="rowline"><span>${icon('folder')} ${esc(record.destination)}</span>${button('markdown', 'View Markdown', 'note', { data: { id } })}</div>` : ''}
      ${record.mode === 'Lecture' ? `<div class="stack"><span class="eyebrow">Retained audio · simulated</span>${tracks.length ? tracks.map(track => `<span>${icon('audio')} ${esc(track)} · ${esc(record.duration)}</span>`).join('') : '<span class="muted">No audio retained.</span>'}</div>` : ''}
      ${record.mode === 'Agentic' ? '<p class="muted">Plain dictation was used. No agent was contacted.</p>' : ''}
      ${record.text ? button('copy', 'Copy to demo clipboard', 'copy', { data: { id } }) : ''}</div>`);
  }

  function importBatch(samples) {
    samples.forEach((sample, index) => {
      const job = { order: ++sequence, started: Date.now(), sample, stage: 0, retain: keepHistory() };
      jobs.unshift(job);
      setTimeout(() => { job.stage = 1; paint(); }, 650 + 250 * index);
      setTimeout(() => {
        job.stage = 2;
        job.record = { id: `import-${job.order}`, order: job.order, title: sample.title, mode: 'Dictation', time: timeLabel(job.started), text: sample.text, duration: duration(sample.seconds) };
        const retain = job.retain && keepHistory();
        if (retain) insertRecord(job.record);
        paint();
        app().toast(`“${sample.title}” is ready in ${retain ? 'History' : 'the import queue'}.`);
      }, 3800 + 1100 * index);
    });
    paint();
    app().toast(`${samples.length === 1 ? 'One sample' : `${samples.length} samples`} queued. You can keep recording.`);
  }

  function renderImports() {
    const running = jobs.filter(job => !job.record).length;
    return `<div class="stack"><section class="panel stack">
      <div class="sectionhead"><div><span class="eyebrow">Audio to text</span><h2>Import recordings</h2></div>${icon('upload')}</div>
      <p class="muted">Try a sample file or the three recordings in the Field sounds folder. ${keepHistory() ? 'Each transcript appears in History as soon as it is ready.' : 'History is off. Open finished transcripts from this queue.'}</p>
      <div class="toolrow">${button('import-file', 'Add sample file', 'upload', { cls: 'btn primary' })}${button('import-folder', 'Add sample folder', 'folder')}</div></section>
      <section class="panel stack"><div class="sectionhead"><h2>Import queue</h2><span class="chip">${running ? `${running} in progress` : 'Ready'}</span></div>
      ${jobs.length ? jobs.map(job => `<div class="listrow rowline"><div class="toolrow">${icon('audio')}<span><strong>${esc(job.sample.file)}</strong><br><small class="muted">${duration(job.sample.seconds)} · ${['Queued', 'Transcribing sample', 'Complete'][job.stage]}</small></span></div>
        ${job.record ? button('open', 'View transcript', 'arrow', { data: { id: job.record.id } }) : `<span class="chip">${icon('clock')} ${job.stage ? 'Transcribing' : 'Waiting'}</span>`}</div>`).join('') : '<p class="muted">No files queued. Add a sample to see it progress here.</p>'}</section>
      <small class="muted">Demo files only. Nothing is opened, uploaded or written.</small></div>`;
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
    if (mode === 'Meeting') return settingRow('Microphone', 'Choose the input for this conversation.', `<select aria-label="Meeting microphone" data-change="pref-mic" ${active ? 'disabled' : ''}>${['Laptop microphone','USB microphone','Bluetooth microphone'].map(mic => `<option${window.prefs.mic === mic ? ' selected' : ''}>${mic}</option>`).join('')}</select>`) + settingRow('Speaker labels', 'Mark the two voices in the sample conversation.', switchButton('labels'));
    if (mode === 'Lecture') return settingRow('Room microphone', 'Add a second source beside computer playback.', switchButton('extraMic')) +
      settingRow('Keep transcript', 'Live captions appear even when this is off.', switchButton('captions')) +
      settingRow('Keep separate audio tracks', 'Retain a simulated track for each selected source.', switchButton('audio'));
    return settingRow('Destination', mode === 'Agentic' ? 'No agent is connected. Your words follow the Dictation route.' : 'Finished text is inserted into the simulated editor.', button('editor', 'Demo editor', 'monitor'));
  }

  function renderCapture() {
    const p = profiles[mode];
    return `<div class="stack"><section class="panel stack">
      <div class="sectionhead"><div><span class="eyebrow">Capture setup</span><h2>Choose a mode</h2></div></div>
      <div class="toolrow" aria-label="Capture mode">${modes.map(name => button('mode', name, profiles[name].icon, { cls: name === mode ? 'btn primary' : 'btn', data: { value: name }, pressed: mode === name, disabled: !!active && name !== mode })).join('')}</div>
      <div class="rowline" style="padding-top:12px"><div class="toolrow">${badge(mode)}<div><strong>${esc(mode)}</strong><br><small class="muted">${esc(p.summary)}</small></div></div><span class="chip">Sample input</span></div>
      ${modeSettings()}</section>
      <section class="panel stack"><div class="sectionhead"><div><span class="eyebrow">Preview</span><h2>${active ? 'Recording sample' : 'Try a capture'}</h2></div><span class="chip">${esc(homeCaption())}</span></div>
      <p class="muted">${active ? esc(active.lines ? sampleText(active, active.lines) : 'Listening to the sample…') : 'Start a sample here or use the floating controls while you browse the app.'}</p>
      <div class="toolrow">${button('toggle', active ? 'Stop recording' : finishing.size ? 'Record again' : 'Start recording', 'mic', { cls: 'btn primary' })}${button('hud', 'Show floating controls', 'monitor')}${lastCapture ? button('open', 'View last result', 'history', { data: { id: lastCapture.id } }) : ''}</div>${routing()}
      <small class="muted">While this preview is focused: Alt+Shift+F8 records · F9 with the same modifiers records Notes · F10 opens Recents.</small></section></div>`;
  }

  function recents(action = recentAction) {
    recentAction = action;
    const recent = records.filter(record => record.text).slice(0, 6);
    app().dialog('Recent transcripts', `<div class="stack"><div class="toolrow">${['copy', 'insert'].map(key => button('recent-action', key === 'copy' ? 'Copy' : 'Insert into demo editor', key === 'copy' ? 'copy' : 'monitor', { data: { key }, pressed: key === action, cls: key === action ? 'btn primary' : 'btn' })).join('')}</div>
      <small class="muted">Choose a transcript to ${action === 'copy' ? 'copy to the demo clipboard' : 'insert into the demo editor'}.</small>${recent.map(record => recordRow(record, true)).join('')}</div>`);
  }

  function hideHUD() {
    if (hud) hud.remove();
    hud = null;
    hudPinned = false;
    hudMenu = false;
  }

  function hudBounds() {
    const region = document.querySelector('#desk:not([hidden])') || document.querySelector('.bodypane') || document.documentElement;
    const rect = region.getBoundingClientRect();
    const left = Math.max(0, Math.min(rect.left, window.innerWidth - 1));
    const right = Math.min(window.innerWidth, rect.right);
    const top = Math.max(0, Math.min(rect.top, window.innerHeight - 1));
    const bottom = Math.min(window.innerHeight, rect.bottom);
    return { left, top, width: Math.max(1, right - left), height: Math.max(1, bottom - top) };
  }

  const clamp = (value, max) => Math.max(0, Math.min(value, max));
  function positionHUD() {
    if (!hud) return;
    const b = hudBounds();
    hud.style.width = `${Math.min(hudWidths[mode === 'Lecture' ? 'lecture' : 'compact'], b.width)}px`;
    hud.style.maxHeight = `${b.height}px`;
    hud.style.left = `${b.left + hudPosition.x * Math.max(0, b.width - hud.offsetWidth)}px`;
    hud.style.top = `${b.top + hudPosition.y * Math.max(0, b.height - hud.offsetHeight)}px`;
  }

  function moveHUD(x, y) {
    const b = hudBounds();
    hudPosition = { x: clamp((x - b.left) / Math.max(1, b.width - hud.offsetWidth), 1), y: clamp((y - b.top) / Math.max(1, b.height - hud.offsetHeight), 1) };
    positionHUD();
  }

  function resizeHUD(width, x, y) {
    const max = hudBounds().width;
    hudWidths[mode === 'Lecture' ? 'lecture' : 'compact'] = Math.min(max, Math.max(260, width));
    positionHUD();
    moveHUD(x, y);
  }

  function ensureHUD() {
    if (hud) return;
    hud = document.createElement('section');
    hud.id = 'studio-hud';
    hud.setAttribute('aria-label', 'Floating recording controls');
    hud.className = 'panel';
    hud.style.cssText = 'position:fixed;box-sizing:border-box;z-index:25;padding:12px;overflow:auto;box-shadow:0 5px 28px #192d3a2e;';
    document.body.appendChild(hud);
    // Capture on the stable outer element so newly arrived captions do not interrupt a drag.
    let drag;
    hud.addEventListener('pointerdown', event => {
      const grip = event.target.closest('[data-studio-grip]');
      if (event.button !== 0 || !grip) return;
      const rect = hud.getBoundingClientRect();
      drag = { x: event.clientX - rect.left, y: event.clientY - rect.top, pointer: event.pointerId, resize: grip.dataset.studioGrip === 'resize', left: rect.left, top: rect.top, startX: event.clientX, width: hud.offsetWidth };
      hud.setPointerCapture(event.pointerId);
      event.preventDefault();
    });
    hud.addEventListener('pointermove', event => {
      if (!drag || drag.pointer !== event.pointerId) return;
      if (drag.resize) resizeHUD(drag.width + event.clientX - drag.startX, drag.left, drag.top);
      else moveHUD(event.clientX - drag.x, event.clientY - drag.y);
    });
    hud.addEventListener('lostpointercapture', () => { drag = null; });
    hud.addEventListener('keydown', event => {
      const grip = event.target.closest('[data-studio-grip]');
      if (!grip) return;
      const step = { ArrowUp: [0, -12], ArrowDown: [0, 12], ArrowLeft: [-12, 0], ArrowRight: [12, 0] }[event.key];
      if (!step) return;
      event.preventDefault();
      const rect = hud.getBoundingClientRect();
      if (grip.dataset.studioGrip === 'resize') resizeHUD(hud.offsetWidth + step[0], rect.left, rect.top);
      else moveHUD(rect.left + step[0], rect.top + step[1]);
    });
  }

  function drawHUD() {
    if (!hud.isConnected) document.body.appendChild(hud);
    const focus = hud.contains(document.activeElement) ? document.activeElement : null;
    const caption = active && active.lines ? sampleText(active, active.lines).split('\n').pop() : homeCaption();
    const wave = active ? ['▂▃▆▂▅▃▂', '▃▆▃▅▂▆▂', '▂▅▃▆▃▅▂'][active.lines] : '▁▁▁▁▁▁▁';
    hud.innerHTML = `<div class="hudbar"><button class="iconbtn" type="button" data-studio-grip="move" title="Drag to move; arrow keys also move" aria-label="Move floating controls" style="cursor:grab;touch-action:none">${icon('grip')}</button>
      ${button('toggle', active ? 'Stop' : 'Record', active ? 'stop' : 'mic', { cls: 'btn primary' })}
      ${button('hud-menu', mode, 'chevron', { disabled: !!active, pressed: hudMenu })}
      <span class="hudwave" aria-hidden="true" title="Simulated waveform">${wave}</span>
      <button class="iconbtn" data-act="studio-recents" title="Recent transcripts" aria-label="Recent transcripts">${icon('history')}</button>
      <button type="button" class="iconbtn" data-studio-grip="resize" aria-label="Resize controls; use left or right arrow" title="Drag to resize" style="cursor:ew-resize;touch-action:none">↔</button><button type="button" class="iconbtn" data-act="studio-hide" aria-label="Hide controls" title="Hide controls">${icon('x')}</button></div>
      ${active ? `<p class="hudcaption ${mode === 'Lecture' ? 'lecture-caption' : ''}">${esc(caption)}</p><small class="muted">${esc(routeFor(active))} · ${esc(active.cue)}</small>` : finishing.size ? `<p class="hudcaption">${esc(caption)}</p>` : ''}
      ${hudMenu ? `<div class="toolrow" aria-label="Choose capture mode" style="margin-top:8px">${modes.map(name => button('mode', name, profiles[name].icon, { data: { value: name }, pressed: name === mode })).join('')}</div>` : ''}${routing()}`;
    positionHUD();
    if (focus) {
      const controls = [...hud.querySelectorAll('button:not([disabled])')];
      const replacement = controls.find(control => control.dataset.act === focus.dataset.act && control.dataset.value === focus.dataset.value && control.textContent === focus.textContent) || controls.find(control => control.dataset.act === 'studio-toggle');
      replacement?.focus({ preventScroll: true });
    }
  }

  function showHUD() {
    hudPinned = true;
    ensureHUD();
    drawHUD();
  }

  function handle(action, control) {
    const data = control?.dataset || {};
    const record = findRecord(data.id);
    switch (action) {
      case 'studio-mode': setMode(data.value); break;
      case 'studio-toggle': toggle(); break;
      case 'studio-hud': showHUD(); break;
      case 'studio-hide': hideHUD(); break;
      case 'studio-hud-menu': hudMenu = !hudMenu; drawHUD(); break;
      case 'studio-open': openRecord(data.id); break;
      case 'studio-filter': historyFilter = data.value; paint(); break;
      case 'studio-route': {
        const take = active?.order === Number(data.id) ? active : finishing.get(Number(data.id));
        if (!take || take.choice !== 'ask' || !['append', 'new'].includes(data.choice)) break;
        take.choice = data.choice;
        settle();
        break;
      }
      case 'studio-layout':
        if (!active && ['append', 'split'].includes(data.key)) { prefs.layout = data.key; paint(); }
        break;
      case 'studio-pref':
        if (!active && ['captions', 'audio', 'extraMic', 'labels'].includes(data.key)) { prefs[data.key] = !prefs[data.key]; paint(); }
        break;
      case 'studio-import-file': importBatch([importSamples[0]]); break;
      case 'studio-import-folder': importBatch(importSamples); break;
      case 'studio-markdown':
        if (record?.destination) app().dialog(record.destination, `<div class="stack"><span class="eyebrow">In-memory Markdown file</span><pre style="white-space:pre-wrap;overflow-wrap:anywhere">${esc(notebooks.get(record.destination) || '')}</pre></div>`);
        break;
      case 'studio-editor':
        app().dialog('Demo editor', `<p style="white-space:pre-wrap">${esc(demoEditor || 'Text from Dictation will appear here.')}</p>`);
        break;
      case 'studio-recents': recents('copy'); break;
      case 'studio-recent-action': recents(data.key); break;
      case 'studio-copy':
      case 'studio-select-recent':
        if (!record?.text) break;
        if (action === 'studio-select-recent' && recentAction === 'insert') {
          demoEditor += `${demoEditor ? '\n\n' : ''}${record.text}`;
          app().dialog('Demo editor', `<p style="white-space:pre-wrap">${esc(demoEditor)}</p>`);
        } else {
          demoClipboard = record.text;
          app().dialog('Demo clipboard', `<p style="white-space:pre-wrap">${esc(demoClipboard)}</p>`);
        }
        break;
      default: return false;
    }
    return true;
  }

  document.addEventListener('change', event => {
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
    if (!app() || event.repeat || event.defaultPrevented || !event.altKey || !event.shiftKey || event.ctrlKey || event.metaKey) return;
    const key = event.code || event.key;
    if (!['F8', 'F9', 'F10'].includes(key)) return;
    event.preventDefault();
    if (key === 'F10') recents('insert');
    else if (key === 'F8') toggle();
    else if (active && active.mode !== 'Notes') app().toast('Stop the active sample before starting Notes.');
    else { mode = 'Notes'; toggle(); }
  });
  window.addEventListener('resize', positionHUD);
  document.addEventListener('scroll', positionHUD, true);

  window.studio = {
    get mode() { return mode; }, modes, records,
    get live() { return !!active; },
    get pending() { return finishing.size + jobs.filter(job => !job.record).length; },
    setMode, toggle, homeCaption, renderHistory, renderImports, renderCapture, openRecord, handle, showHUD, positionHUD
  };
})();
