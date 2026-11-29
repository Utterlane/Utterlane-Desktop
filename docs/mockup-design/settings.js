/* Secondary screens for the desktop study. Only appearance persists across reloads. */
(() => {
  'use strict';

  const models = [
    { name: 'Moondream Parakeet Ultra Q8', detail: 'The default speech model for this desktop preview.' },
    { name: 'R2T2 quantized', detail: 'An optional alternative to the default model.' }
  ];
  // Matches Utterlane Mobile's DiarizationModel.definition; pin the publisher revision so the displayed size and digest stay valid.
  const speakerModelURL = 'https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/52a432672732425e4c19765b9fec9b5810e6f4ba/Nemotron-3-Diarization.q8_0.gguf?download=true';
  // Same idle intervals and default as Mobile's ModelIdlePolicy. No model is loaded by this study.
  const idleDurations = ['Immediately', '5 minutes', '20 minutes', '1 hour', '3 hours', '24 hours', 'Never'];
  const hudScales = [50, 55, 60, 70, 80, 90, 100, 120, 150, 175, 200, 250, 300];
  const shortcuts = [
    [['Ctrl', 'Space'], 'Record or stop', 'Use the current capture mode.'],
    [['Alt', 'Shift', 'F9'], 'Record a note', 'Start or stop a Notes take.'],
    [['Alt', 'Shift', 'F10'], 'Recent transcripts', 'Choose a recent result for the captured text target.']
  ];
  const rules = [
    { id: 1, heard: 'utter lane', written: 'Utterlane' },
    { id: 2, heard: 'crisp A S R', written: 'CrispASR' }
  ];
  let nextId = 3;
  let draft = null;
  let sampleText = 'Open utter lane and choose crisp A S R.';
  let inputBound = false;
  const guide = { step: 'welcome', back: [], voiceActive: false, text: '', fileTried: false, folder: false, labels: false };

  const esc = text => app.esc(String(text));
  const icon = name => `<span aria-hidden="true">${app.icon(name)}</span>`;

  function button(action, label, options = {}) {
    const value = options.value == null ? '' : ` data-value="${esc(options.value)}"`;
    return `<button type="button" class="btn${options.primary ? ' primary' : ''}" data-act="pref-${action}"${value}>${options.icon ? icon(options.icon) + ' ' : ''}${esc(label)}</button>`;
  }

  function panel(title, content, aside = '') {
    return `<section class="panel"><div class="sectionhead"><h2>${title}</h2>${aside}</div><div class="stack">${content}</div></section>`;
  }

  function selectField(key, label, values, current) {
    const options = values.map(value => `<option${value === current ? ' selected' : ''}>${esc(value)}</option>`).join('');
    return `<label class="field">${label}<select data-change="pref-${key}">${options}</select></label>`;
  }

  function checkbox(key, label, checked) {
    return `<label class="choice"><input type="checkbox" data-change="pref-${key}"${checked ? ' checked' : ''}> ${label}</label>`;
  }

  function destination(page, label) {
    return `<button type="button" class="btn" data-go="${esc(page)}">${esc(label)} ${icon('chevron')}</button>`;
  }

  function modelPage() {
    const choices = models.map(model => {
      const selected = prefs.model === model.name;
      const control = selected
        ? `<span class="chip">${icon('check')} Selected</span>`
        : button('model', 'Use this model', { value: model.name });
      return `<div class="listrow rowline"><div><strong>${esc(model.name)}</strong><p class="muted">${model.detail}</p></div>${control}</div>`;
    }).join('');
    return `<div class="stack">
      ${panel('Speech models', `<p class="muted">Choose the model for the next sample. Your existing transcripts stay as they are.</p><div>${choices}</div>`, '<span class="chip">Preview catalog</span>')}
      ${panel('Multi-speaker diarization', `<div><strong>NVIDIA Nemotron-3-Diarization · Q8_0</strong><p class="muted">Adds speaker labels such as “Speaker 1” and “Speaker 2”. Plain transcription does not require this model.</p></div>
        <div class="toolrow"><a id="diarization-download" class="btn" href="${speakerModelURL}" target="_blank" rel="noopener noreferrer" data-act="pref-download-speaker">Download diarization model</a><span class="muted">GGUF · 107 MB · Hugging Face</span></div>
        <small class="muted">This saves the actual model file. Use your browser’s Downloads to track or cancel it. The preview uses sample speaker labels and cannot install the file into CrispASR.</small>`)}
      ${panel('Speech recognition', `<div class="rowline"><strong>CrispASR</strong>${destination('Engine', 'Engine status')}</div>
        ${window.capturePreferences.languageField()}
        ${selectField('idleUnload', 'Unload the model after it is idle for', idleDurations, prefs.idleUnload)}
        <small class="muted">Release model memory between jobs. The next take can capture audio while the model reloads.</small>
        ${checkbox('fullFinalDecode', 'Run a full final decode after Stop', prefs.fullFinalDecode)}
        <small class="muted">An extra pass over the whole take can revise the streaming text, but takes more time. No inference runs in this preview.</small>
        <div class="rowline"><span>Word corrections</span>${destination('Vocabulary', 'Edit vocabulary')}</div>`)}
      ${panel('Other compatible models', `<p class="muted">Local import is an alternative for compatible CrispASR speech models. This preview does not import files or run recognition.</p>
        <div>${button('import-info', 'Preview local import', { icon: 'folder' })}</div>`)}
    </div>`;
  }

  // Replace literal phrases once, longest first. A correction never feeds another correction or matches inside a longer word.
  function corrected(text) {
    const lookup = new Map(rules.map(rule => [rule.heard.toLowerCase(), rule.written]));
    if (!lookup.size) return text;
    const phrases = [...lookup.keys()].sort((a, b) => b.length - a.length)
      .map(phrase => phrase.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
    const pattern = new RegExp(`(?<![\\p{L}\\p{N}\\p{M}_])(?:${phrases.join('|')})(?![\\p{L}\\p{N}\\p{M}_])`, 'giu');
    return text.replace(pattern, phrase => lookup.get(phrase.toLowerCase()) ?? phrase);
  }

  function editField(key, label, value, placeholder) {
    return `<label class="field">${label}<input type="text" data-change="pref-${key}" value="${esc(value)}" placeholder="${placeholder}" maxlength="120" autocomplete="off"></label>`;
  }

  function editor() {
    return `<div class="stack">
      ${editField('heard', 'When a transcript says', draft.heard, 'Example: utter lane')}
      ${editField('written', 'Write it as', draft.written, 'Example: Utterlane')}
      <p id="pref-rule-error" role="status" class="muted"${draft.error ? '' : ' hidden'}>${esc(draft.error)}</p>
      <div class="toolrow">${button('save-rule', 'Save correction', { primary: true })}${button('cancel-rule', 'Cancel')}${draft.id !== null ? button('remove-rule', 'Remove correction') : ''}</div></div>`;
  }

  function bindTextInput() {
    // Clicks and changes are dispatched by the shell. Listen only for typing so drafts survive repaints and the sample updates without moving the caret.
    if (!inputBound) {
      document.addEventListener('input', event => captureText(event.target));
      inputBound = true;
    }
  }

  function vocabularyPage() {
    bindTextInput();
    const rows = rules.map(rule => `<div class="listrow rowline">
      <div><span class="muted">${esc(rule.heard)}</span> <span aria-label="becomes">→</span> <strong>${esc(rule.written)}</strong></div>
      ${button('edit-rule', 'Edit', { value: rule.id })}</div>`).join('');
    return `<div class="stack">
      ${panel('Personal corrections', `<p class="muted">Set the spelling of names and phrases that recognition gets wrong. Changes stay in this tab.</p><div>${rows || '<p>No corrections yet.</p>'}</div>`,
        button('add-rule', 'Add correction', { icon: 'plus' }))}
      ${panel('Try a sample phrase', `<label class="field">Before correction<textarea rows="2" data-change="pref-sample">${esc(sampleText)}</textarea></label>
        <div class="stack"><strong>After correction</strong><output id="pref-sample-result" style="white-space:pre-wrap;overflow-wrap:anywhere">${esc(corrected(sampleText))}</output></div>
        <small class="muted">Uses your saved corrections. Existing History entries are unchanged.</small>`)}
    </div>`;
  }

  function captureText(element, key = element?.dataset?.change) {
    if (element.dataset?.importLimit) {
      limitDraft[element.dataset.importLimit] = element.value;
      return true;
    }
    if (key === 'pref-practice-text' && !guide.voiceActive) {
      guide.text = element.value;
      return true;
    }
    if (key === 'pref-sample') {
      sampleText = element.value;
      const output = document.getElementById('pref-sample-result');
      if (output) output.textContent = corrected(sampleText);
      return true;
    }
    if (draft && (key === 'pref-heard' || key === 'pref-written')) {
      draft[key.slice(5)] = element.value;
      draft.error = '';
      const error = document.getElementById('pref-rule-error');
      if (error) error.hidden = true;
      return true;
    }
    return false;
  }

  function saveRule() {
    if (!draft) return;
    const heard = draft.heard.trim();
    const written = draft.written.trim();
    let invalidField;
    if (!heard || !written) {
      draft.error = 'Enter both the recognized phrase and the spelling to use.';
      invalidField = heard ? 'written' : 'heard';
    } else if (rules.some(rule => rule.id !== draft.id && rule.heard.toLowerCase() === heard.toLowerCase())) {
      draft.error = 'This recognized phrase already has a correction. Edit the existing one instead.';
      invalidField = 'heard';
    }
    if (invalidField) {
      window.diagnostics?.write('Vocabulary', 'Correction was not saved: missing or duplicate entry.', 'WARN');
      const error = document.getElementById('pref-rule-error');
      error.textContent = draft.error;
      error.hidden = false;
      document.querySelector(`[data-change="pref-${invalidField}"]`)?.focus();
      return;
    }
    if (draft.id === null) rules.push({ id: nextId++, heard, written });
    else Object.assign(rules.find(rule => rule.id === draft.id), { heard, written });
    window.diagnostics?.write('Vocabulary', 'Correction saved in this tab.');
    draft = null;
    app.close();
    app.paint();
    app.toast('Correction saved in this tab.');
  }

  function shortcutRows() {
    return shortcuts.map(([keys, label, description]) => `<div class="listrow rowline">
      <div><strong>${label}</strong><p class="muted">${description}</p></div>
      <span class="chip" aria-label="${keys.join('+')}">${keys.map(key => `<kbd>${key}</kbd>`).join(' + ')}</span></div>`).join('');
  }

  const limitDraft = {};
  const retentionWindows = [[1, '1 hour'], [6, '6 hours'], [24, '1 day'], [168, '7 days'], [720, '30 days'], [2160, '90 days'], [Infinity, 'Forever']];
  function retentionWindow(key, label) {
    const options = retentionWindows.map(([hours, name]) => `<option value="${hours}"${prefs[key] === hours ? ' selected' : ''}>${name}</option>`);
    return `<label class="field">${label}<select data-change="pref-${key}">${options.join('')}</select></label>`;
  }

  function limitField(key, label) {
    return `<label class="field">${label}<input type="number" min="0" step="any" placeholder="No limit" data-import-limit="${key}" value="${esc(limitDraft[key] ?? prefs[key] ?? '')}"></label>`;
  }

  function generalPage() {
    return `<div class="stack">
      ${panel('Appearance', `${selectField('theme', 'Theme', window.appearance.choices, window.appearance.choice)}
        <small class="muted">System follows your device’s light or dark appearance.</small>`)}
      ${panel('Voice input &amp; shortcuts', `${checkbox('startCue', 'Play a short cue when capture starts', prefs.startCue)}
        <details><summary>Keyboard shortcuts</summary>${shortcutRows()}<small class="muted">Preview bindings only. No system shortcuts are registered.</small></details>`)}
      ${panel('Getting started', `<p class="muted">Revisit the introduction, adjust the optional setup, or try a sample recording.</p>
        <div>${button('guide', 'Open Getting started', { icon: 'book' })}</div>`)}
    </div>`;
  }

  function floatingControlsPage() {
    return panel('HUD appearance', `${checkbox('hud', 'Show the HUD when a recording starts', prefs.hud)}
      ${checkbox('collapseHUD', 'Collapse idle HUD to a green dot', prefs.collapseHUD)}
      ${selectField('hudScale', 'HUD scale', hudScales.map(value => `${value}%`), `${prefs.hudScale}%`)}
      <div class="rowline"><span class="muted">During a sample take</span>${prefs.hud ? `<span class="chip">${icon('mic')} Dictation · Recording</span>` : '<span class="muted">HUD hidden</span>'}</div>`);
  }

  function remindersPage() {
    const permission = window.isSecureContext && window.Notification ? Notification.permission : 'unavailable';
    const notificationHelp = {
      granted: 'Desktop notification permission is granted.',
      denied: 'Desktop notifications are blocked. Allow them in site settings, or use in-app reminders.',
      default: 'Allow desktop notifications to receive reminders outside this tab.',
      unavailable: 'This browser cannot send desktop notifications here. Reminders appear in the preview.'
    };
    return panel('Hourly notification', `${checkbox('hourlyReminder', 'Remind me every hour while recording', prefs.hourlyReminder)}
      ${prefs.hourlyReminder ? `<small class="muted">${notificationHelp[permission]} The mockup labels reminders as sample recordings.</small>
        <div class="toolrow">${permission === 'default' ? button('allow-notifications', 'Allow desktop notifications') : ''}${button('preview-reminder', 'Test recording reminder')}</div>` : ''}`);
  }

  function storagePage() {
    bindTextInput();
    return panel('History retention', `${checkbox('retain', 'Keep new sample transcripts in History', prefs.retain)}
        ${retentionWindow('textHours', 'Text retention window')}
        ${checkbox('retainAudio', 'Keep sample audio in History', prefs.retainAudio)}
        ${retentionWindow('audioHours', 'Audio retention window')}
        <small class="muted">Each window starts when the result enters History. Recents lists only unexpired text. Lecture also uses its own capture options. The four built-in History examples do not expire.</small>
        <strong>Imported audio limits</strong>
        <small class="muted">Limits apply only to archiving imported audio. Sample transcripts, live takes and original files are unaffected. Leave either field blank for no limit.</small>
        ${limitField('importMaxSeconds', 'Maximum imported duration (seconds)')}
        ${limitField('importMaxMB', 'Maximum imported size (MB)')}
        <div>${button('apply-limits', 'Apply import limits')}</div>
         <small class="muted">Tighter settings also apply to unfinished work. More permissive choices apply only to new work. Existing History entries keep their original expiry times. Everything resets on refresh.</small>
         <div>${destination('Imports', 'Open imports')}</div>`);
  }

  // Original Utterlane illustrations (Apache-2.0), adapted from Mobile's res/drawable/onboarding_*.xml. Keep the independent primary/accent layers; no external asset requests.
  const artwork = {
    speaking: `<path d="M22,7 C21,14 22,19 26,24 C28,27 32,30 34,31 C35.5,32 34,34 32,34.5 C30.5,35 29,34.7 28.5,35 C28,36.5 28.8,37.8 30,38.6 C31.7,39.1 33,40.3 33.5,41.4 C32.5,42.1 31.3,42.4 30.5,42.8 C31.4,43.5 32.9,44.2 33,45.4 C32.8,46.7 30.9,47.2 29.6,48 C28.7,49.4 30.4,51.3 30.8,53.4 C31.5,58 28.2,61.4 23,62.9 C20,63.9 18.1,66.8 17,70.8 L15.5,77"/><path stroke="#7955a4" d="M51,38 Q57,45 51,52 M63,27 Q78,45 63,63 M76,16 Q100,45 76,74"/>`,
    note: `<path fill="currentColor" fill-opacity=".14" stroke="none" d="M9,5 H47 Q54,5 54,12 V61 Q54,68 47,68 H9 Q2,68 2,61 V12 Q2,5 9,5 Z"/><path stroke-width="3.2" d="M13,23 H41 M13,35 H41 M13,47 H30"/>`,
    speakers: `<path d="M34,46 A10,10 0,1 1,14 46 A10,10 0,1 1,34 46 M9,80 V70 C9,62 15,58 24,58 C33,58 39,62 39,70 V80 M16,70 V80 M32,70 V80 M20.5,47 Q24,50.5 27.5,47 M14,8 H33 A8,8 0,0 1,41 16 V18 A8,8 0,0 1,33 26 H26 L19,32 V26 H14 A8,8 0,0 1,6 18 V16 A8,8 0,0 1,14 8 Z M15,17 L18,14 22,20 26,14 29,17 M38,15 Q48,2 58,15"/><path stroke="#7955a4" d="M82,46 A10,10 0,1 1,62 46 A10,10 0,1 1,82 46 M57,80 V70 C57,62 63,58 72,58 C81,58 87,62 87,70 V80 M64,70 V80 M80,70 V80 M68.5,47 Q72,50.5 75.5,47 M63,8 H82 A8,8 0,0 1,90 16 V18 A8,8 0,0 1,82 26 H77 V32 L70,26 H63 A8,8 0,0 1,55 18 V16 A8,8 0,0 1,63 8 Z M67,17 L70,14 74,20 78,14 81,17 M58,19 Q48,32 38,19"/>`
  };

  function art(kind, size = 70) {
    return `<svg aria-hidden="true" focusable="false" style="color:var(--blue,#2369b6);flex:none" width="${size}" height="${size}" viewBox="0 0 ${kind === 'note' ? '64 72' : '96 84'}" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">${artwork[kind]}</svg>`;
  }

  function illustratedRow(kind, title, detail) {
    return `<div class="listrow" style="display:flex;align-items:center;gap:16px">${art(kind)}<div><h3>${title}</h3><p class="muted">${detail}</p></div></div>`;
  }

  function setupSummary() {
    const choices = [
      ['Speech model', `${prefs.model} · Language: ${prefs.language}`], ['Dictation sources', window.capturePreferences.routeSummary('Dictation')],
      ['Voice controls', `HUD ${prefs.hud ? 'on' : 'off'} · Start cue ${prefs.startCue ? 'on' : 'off'}`],
      ['History', prefs.retain ? 'Keep new transcripts in this tab' : 'Skip new transcripts'],
      ['Folder preview', guide.folder ? 'Voice notes · sample folder' : 'Not selected'],
      ['Speaker-label preview', guide.labels ? 'Numbered voices' : 'Off']
    ];
    return `<dl>${choices.map(([label, value]) => `<div class="listrow"><dt class="muted">${label}</dt><dd style="margin:0"><strong>${esc(value)}</strong></dd></div>`).join('')}</dl>`;
  }

  // Discover → Make it yours → Try it out follows OnboardingContent.kt. Desktop combines the model/download and microphone/input pages; no OS setup is required in the study.
  const steps = [
    { id: 'welcome', phase: 'Discover', title: 'Less typing. More freedom.', next: 'Let’s begin', body: () => `
      <p>Turn a spoken thought into a message or a note, right where you work.</p>
      ${illustratedRow('speaking', 'Coffee after the walk?', 'Your spoken reply → “Meet you at the usual place.”')}
      <p class="muted">Utterlane is free and open source. Speech recognition is designed to work offline after model setup. No account or subscription is needed.</p>
      <small class="muted">Desktop preview · prepared examples only. Nothing is recorded or downloaded.</small>` },
    { id: 'uses', phase: 'Discover', title: 'Your voice has a head start.', next: 'Make it yours', body: () => `
      <div>${illustratedRow('speaking', 'Say it instead of typing.', 'Dictate at the cursor with a shortcut or the floating microphone.')}
      ${illustratedRow('note', 'Read a voice note.', 'Import a recording and read the message when you cannot listen.')}
      ${illustratedRow('speakers', 'Follow the conversation.', 'Use optional speaker labels to keep track of turns in meetings and interviews.')}</div>` },
    { id: 'model', phase: 'Make it yours', title: 'Choose a local speech model', next: 'Continue', body: () => `
      <p class="muted">A model turns audio into words. Choose a preview model now or keep the default and change it later in Models.</p>
      ${selectField('model', 'Speech model', models.map(model => model.name), prefs.model)}
      <div class="rowline"><span>CrispASR</span><span class="chip">Language: ${esc(prefs.language)}</span></div>
      <div>${destination('Models', 'Model and language settings')}</div>
      <p class="muted">A native installation can use a compatible local model file. This guide never requests one.</p>` },
    { id: 'input', phase: 'Make it yours', title: 'Choose how you start speaking', next: 'Continue', body: () => `
      <p class="muted">Start from Home, use the floating controls, or press Ctrl+Space. File transcription needs none of these.</p>
      <div class="rowline"><span>Dictation: ${esc(window.capturePreferences.routeSummary('Dictation'))}</span>${destination('Audio routes', 'Configure audio routes')}</div>
      ${checkbox('hud', 'Show the capture HUD', prefs.hud)}${checkbox('startCue', 'Play a start cue', prefs.startCue)}
      <details><summary>Desktop shortcuts</summary>${shortcutRows()}</details>
      <small class="muted">The guide does not change OS shortcuts or request microphone permission.</small>` },
    { id: 'folders', phase: 'Make it yours', title: 'One file or a whole folder?', next: 'Continue', body: () => `
      <p>Use Imports for a single voice note or add a folder of recordings to the queue. A single file never needs folder monitoring.</p>
      ${checkbox('guide-folder', 'Preview watching the “Voice notes” folder', guide.folder)}
      <p class="muted">${guide.folder ? 'Example: a new recording arrives in Voice notes and appears in the import queue. No real folder is watched.' : 'Leave monitoring off to choose recordings one at a time.'}</p>` },
    { id: 'speakers', phase: 'Make it yours', title: 'Tell voices apart.', next: 'Try it out', body: () => `
      ${illustratedRow('speakers', 'Meeting speaker labels', 'Labels distinguish voices. They do not identify people. Plain transcription does not need them.')}
      ${checkbox('guide-labels', 'Show speaker labels in this example', guide.labels)}
      <div class="listrow"><p>${guide.labels ? '<strong>Speaker 1:</strong> ' : ''}Shall we meet tomorrow?</p><p>${guide.labels ? '<strong>Speaker 2:</strong> ' : ''}Yes, that works for me.</p></div>` },
    { id: 'voice', phase: 'Try it out', title: 'Something to say?', next: 'Continue to file sample', body: () => `
      <p class="muted">Try starting and stopping a take. The guide uses a prepared sentence; the microphone stays closed.</p>
      <div class="toolrow">${button('voice-sample', guide.voiceActive ? 'Stop sample' : 'Start sample', { icon: 'mic' })}
        <span class="chip">${guide.voiceActive ? 'Sample take in progress' : esc(window.capturePreferences.routeSummary('Dictation'))}</span></div>
      <label class="field">Your practice text<textarea rows="3" data-change="pref-practice-text" placeholder="Stop a sample to see its text, or type here."${guide.voiceActive ? ' readonly' : ''}>${esc(guide.text)}</textarea></label>
      <small class="muted">With a real microphone, speak close to it in noisy places. Practice text stays here and is not added to History.</small>` },
    { id: 'file', phase: 'Try it out', title: 'Voice note in. Words out.', next: 'Review setup', body: () => `
      ${illustratedRow('note', 'Station message.wav', 'Example recording · use Imports on desktop instead of the mobile share sheet. No microphone or folder access needed.')}
      <div>${button('file-sample', guide.fileTried ? 'Close sample' : 'Open sample recording', { icon: 'folder' })}</div>
      ${guide.fileTried ? '<div class="listrow"><strong>Illustrative transcript</strong><p>The train arrives at six. I will call when I am nearby.</p></div>' : ''}
      <small class="muted">This is prepared text from the mobile design study. No file is read or transcribed.</small>` },
    { id: 'complete', phase: 'Try it out', title: 'Your setup at a glance', next: 'Start using Utterlane', body: () => `
      <p>Your next message, idea, or conversation can start from Home. Revisit this guide from Settings at any time.</p>${setupSummary()}` }
  ];

  function guidePage() {
    bindTextInput();
    const index = steps.findIndex(step => step.id === guide.step);
    const step = steps[index];
    const untried = (step.id === 'voice' && !guide.text) || (step.id === 'file' && !guide.fileTried);
    const controls = [
      button(index === steps.length - 1 ? 'finish' : 'next', untried ? 'Skip this test' : step.next, { primary: true }),
      ['welcome', 'input'].includes(step.id) && button('file-path', 'Try a file only'),
      guide.back.length > 0 && button('back', 'Back'),
      index < steps.length - 1 && button('skip', 'Leave guide')
    ].filter(Boolean).join('');
    return panel(step.title, `${step.body()}<div class="toolrow">${controls}</div>`, `<span class="chip">${step.phase} · ${index + 1}/${steps.length}</span>`);
  }

  function moveGuide(step) {
    guide.back.push(guide.step);
    guide.step = step;
    guide.voiceActive = false;
    paintGuideStep();
  }

  function paintGuideStep() {
    app.paint();
    const heading = document.querySelector('#content .panel h2');
    if (heading) {
      heading.tabIndex = -1;
      heading.focus();
    }
  }

  function resetGuideNavigation() {
    guide.step = 'welcome';
    guide.back.length = 0;
    guide.voiceActive = false;
  }

  function setModel(name) {
    if (!models.some(model => model.name === name)) return;
    prefs.model = name;
    window.diagnostics?.write('Settings', `Selected preview model: ${name}.`);
    app.paint();
    app.toast(`${name} selected for the preview.`);
  }

  const prefs = window.prefs = {
    model: models[0].name,
    language: 'Auto',
    idleUnload: '20 minutes',
    fullFinalDecode: false,
    startCue: true,
    retain: true,
    retainAudio: false,
    textHours: 1,
    audioHours: 1,
    importMaxSeconds: null,
    importMaxMB: null,
    hud: true,
    collapseHUD: true,
    hudScale: 100,
    hourlyReminder: true,
    render(page) {
      switch (String(page).trim().toLowerCase()) {
        case 'models': return modelPage();
        case 'vocabulary': return vocabularyPage();
        case 'settings':
        case 'general': return generalPage();
        case 'floating controls': return floatingControlsPage();
        case 'recording reminders': return remindersPage();
        case 'capture modes': return window.studio.renderCapture();
        case 'audio routes': return window.capturePreferences.routesPage();
        case 'engine': return window.capturePreferences.enginePage();
        case 'storage & privacy': return storagePage();
        case 'getting started':
        case 'getting-started':
        case 'setup': return guidePage();
        default: return '';
      }
    },
    handle(action, element) {
      const value = element?.dataset?.value;
      switch (action) {
        case 'pref-allow-notifications':
          // Ask only from this explicit user gesture, never from the capture hotkey or an hourly timer.
          if (window.Notification?.permission === 'default') {
            Notification.requestPermission().then(() => { if (app.settingsSection === 'Recording reminders') app.paint(); })
              .catch(() => app.toast('Desktop notifications are unavailable. In-app reminders remain on.'));
          }
          break;
        case 'pref-preview-reminder': window.studio.testReminder(); break;
        case 'pref-model': setModel(value); break;
        case 'pref-speaker-model':
          app.openSettings('Models', element);
          document.getElementById('diarization-download').focus();
          break;
        case 'pref-download-speaker':
          // A browser-managed transfer has no observable completion event here; never mark the native model installed.
          window.diagnostics?.write('Models', 'Requested Nemotron-3-Diarization Q8_0 download in the browser.');
          break;
        case 'pref-import-info':
          app.dialog('Local model import preview', `<div class="stack"><p>In the desktop design, you choose compatible model files from disk, check their format against CrispASR, then select the model for a future take.</p><p class="muted">This prototype does not read local files, check compatibility, or add a model.</p><div>${button('close-preview', 'Back to models')}</div></div>`);
          break;
        case 'pref-close-preview': app.close(); break;
        case 'pref-apply-limits': {
          const fields = [...document.querySelectorAll('[data-import-limit]')];
          if (!fields.every(field => field.reportValidity())) return true;
          for (const field of fields) prefs[field.dataset.importLimit] = field.value === '' ? null : field.valueAsNumber;
          window.diagnostics?.write('Settings', 'Applied import audio retention limits.');
          window.studio.restrictPendingRetention();
          app.toast('Import audio limits applied.');
          break;
        }
        case 'pref-add-rule':
        case 'pref-edit-rule': {
          const rule = action === 'pref-edit-rule' ? rules.find(item => item.id === Number(value)) : { id: null, heard: '', written: '' };
          if (!rule) return false;
          draft = { ...rule, error: '' };
          app.dialog(draft.id === null ? 'New correction' : 'Edit correction', editor());
          document.querySelector('[data-change="pref-heard"]')?.focus();
          break;
        }
        case 'pref-save-rule': saveRule(); break;
        case 'pref-remove-rule': {
          const index = rules.findIndex(rule => rule.id === draft?.id);
          if (index < 0) return false;
          rules.splice(index, 1);
          window.diagnostics?.write('Vocabulary', 'Correction removed.');
          draft = null;
          app.close();
          app.paint();
          document.querySelector('[data-act="pref-add-rule"]')?.focus();
          app.toast('Correction removed from this tab.');
          break;
        }
        case 'pref-cancel-rule': draft = null; app.close(); break;
        case 'pref-guide':
          resetGuideNavigation();
          app.go('Getting started');
          break;
        case 'pref-next': {
          const next = steps[steps.findIndex(step => step.id === guide.step) + 1];
          if (next) moveGuide(next.id);
          break;
        }
        case 'pref-back':
          guide.step = guide.back.pop() || 'welcome';
          guide.voiceActive = false;
          paintGuideStep();
          break;
        case 'pref-file-path': moveGuide('file'); break;
        case 'pref-voice-sample':
          if (guide.voiceActive) guide.text += (guide.text ? ' ' : '') + 'Less typing. More freedom.';
          guide.voiceActive = !guide.voiceActive;
          app.paint();
          break;
        case 'pref-file-sample': guide.fileTried = !guide.fileTried; app.paint(); break;
        case 'pref-finish':
        case 'pref-skip': {
          resetGuideNavigation();
          app.go('Home');
          app.toast(action === 'pref-finish' ? 'Guide complete. Reopen it in Settings.' : 'Guide closed. You can revisit it in Settings.');
          break;
        }
        default: return false;
      }
      return true;
    },
    change(key, element) {
      if (captureText(element, key)) return true;
      switch (key) {
        case 'pref-theme': return window.appearance.select(element.value);
        case 'pref-model': setModel(element.value); return true;
        case 'pref-idleUnload':
          if (!idleDurations.includes(element.value)) return false;
          prefs.idleUnload = element.value;
          break;
        case 'pref-fullFinalDecode': prefs.fullFinalDecode = element.checked; break;
        case 'pref-startCue': prefs.startCue = element.checked; break;
        case 'pref-hudScale': {
          const scale = Number.parseInt(element.value, 10);
          if (!hudScales.includes(scale)) return false;
          prefs.hudScale = scale;
          window.studio.refreshHUD();
          return true; // The select already shows the new value; keep focus for the next size step.
        }
        case 'pref-hourlyReminder':
          prefs.hourlyReminder = element.checked;
          window.studio.remindersChanged();
          break;
        case 'pref-guide-folder': guide.folder = element.checked; break;
        case 'pref-guide-labels': guide.labels = element.checked; break;
        case 'pref-hud': prefs.hud = element.checked; break;
        case 'pref-collapseHUD':
          prefs.collapseHUD = element.checked;
          window.studio.refreshHUD();
          break;
        case 'pref-retain':
        case 'pref-retainAudio':
          prefs[key.slice(5)] = element.checked;
          window.studio.restrictPendingRetention();
          break;
        case 'pref-textHours':
        case 'pref-audioHours': {
          const hours = Number(element.value);
          if (!retentionWindows.some(([value]) => value === hours)) return false;
          prefs[key.slice(5)] = hours;
          window.studio.restrictPendingRetention();
          break;
        }
        default: return false;
      }
      app.paint();
      return true;
    }
  };
})();
