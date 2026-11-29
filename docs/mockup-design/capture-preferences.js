/* Device choices are illustrative. Snapshot them at capture start so editing another mode cannot reroute a take. */
(() => {
  'use strict';
  const inputs = ['Laptop microphone', 'USB microphone', 'Bluetooth microphone', 'Room microphone'];
  const outputs = ['Computer playback', 'Headphones playback'];
  const languages = ['Auto', 'English', 'French', 'German', 'Spanish', 'Italian', 'Portuguese', 'Dutch', 'Polish', 'Japanese', 'Korean', 'Chinese', 'Arabic', 'Hindi', 'Ukrainian'];
  const selections = new Map();
  let editingMode = null;

  function routes(mode) {
    return [...(selections.get(mode) || (mode === 'Lecture' ? [outputs[0]] : [inputs[0]]))];
  }
  function languageField() {
    return `<label class="field">Recognition language<select data-capture-language>${languages.map(name =>
      `<option value="${name}"${window.prefs.language === name ? ' selected' : ''}>${name === 'Auto' ? 'Detect automatically' : name}</option>`).join('')}</select></label>`;
  }
  function routesPage() {
    const mode = editingMode || studio.mode;
    function group(title, devices) {
      return `<fieldset class="route-group"><legend>${title}</legend>${devices.map(device =>
        `<label><input type="checkbox" data-route="${device}"${routes(mode).includes(device) ? ' checked' : ''}> ${device}</label>`).join('')}</fieldset>`;
    }
    return `<section class="panel stack"><h2>Capture sources</h2><p class="muted">Choose one or more sources for each mode. Changes apply to the next recording in that mode.</p>
      <label class="field">Configure routes for<select data-route-mode>${studio.modes.map(name => `<option${name === mode ? ' selected' : ''}>${name}</option>`).join('')}</select></label>
      ${group('Audio inputs', inputs)}${mode === 'Lecture' ? group('Audio outputs · loopback', outputs) : '<p class="muted">Computer playback is available in Lecture mode.</p>'}
      <small class="muted" data-route-help role="status">Sample routes only. No device access is requested.</small></section>`;
  }
  function enginePage() {
    const status = studio.live ? 'Transcribing sample' : studio.pending ? 'Processing sample' : 'Ready';
    return `<div class="stack"><section class="panel stack"><span class="eyebrow">Engine status</span><h2>Local transcription engine</h2>
      <div class="rowline"><strong>CrispASR</strong><span class="chip">Not connected</span></div>
      <p class="muted">This browser preview does not start a native recognition service. Its health cannot be verified here.</p>
      <div class="rowline"><span>Sample decoder</span><strong>${status}</strong></div></section>
      <section class="panel stack"><h2>Diagnostics</h2><p class="muted">Inspect app and engine events together, or save a report to share with the developer.</p>
      <div><button type="button" class="btn" data-log-action="open">View debug logs</button></div></section></div>`;
  }
  // Contextual links from Home and Capture modes target that mode instead of the last one inspected in Settings.
  document.addEventListener('click', event => {
    const source = event.target.closest('[data-routes-for]');
    if (source && studio.modes.includes(source.dataset.routesFor)) editingMode = source.dataset.routesFor;
  });
  document.addEventListener('change', ({ target }) => {
    if (target.matches('[data-capture-language]') && languages.includes(target.value)) {
      window.prefs.language = target.value;
      window.diagnostics?.write('Settings', `Recognition language: ${target.value}.`);
      document.querySelectorAll('[data-capture-language]').forEach(field => { field.value = target.value; });
    }
    if (target.matches('[data-route-mode]') && studio.modes.includes(target.value)) {
      editingMode = target.value;
      // A different mode has a different set of checked controls, even if the user just edited the old set.
      target.closest('section').outerHTML = routesPage();
      document.querySelector('[data-route-mode]').focus();
    }
    if (!target.matches('[data-route]')) return;
    const mode = editingMode || studio.mode;
    const device = target.dataset.route;
    const allowed = mode === 'Lecture' ? [...inputs, ...outputs] : inputs;
    if (!allowed.includes(device)) return;
    const selected = new Set(routes(mode));
    if (target.checked) selected.add(device);
    else selected.delete(device);
    const help = target.closest('section').querySelector('[data-route-help]');
    if (!selected.size) {
      target.checked = true;
      help.textContent = 'Keep at least one source selected. Select the replacement first.';
      return;
    }
    selections.set(mode, allowed.filter(name => selected.has(name)));
    window.diagnostics?.write('Audio', `${mode}: ${selected.size} source(s) selected for future takes.`);
    help.textContent = `Saved for the next ${mode} recording.`;
    document.querySelectorAll('[data-route-summary]').forEach(label => {
      label.textContent = routes(label.dataset.routeSummary).join(', ');
    });
  });
  window.capturePreferences = {routes, routeSummary: mode => routes(mode).join(', '), languageField, enginePage, routesPage};
})();
