/* One registry drives the shortcut editor, keyboard dispatch, and visible hints. Bind letters by layout, not QWERTY key position. */
(() => {
  'use strict';
  const commands = [
    {id: 'record', label: 'Record or stop', description: 'Start or stop recording in the current capture mode.', chord: 'Ctrl+Space'},
    {id: 'notes', label: 'Record a note', description: 'Start or stop a Notes take.', chord: 'Alt+Shift+F9'},
    {id: 'history', label: 'Transcript history', description: 'Open searchable recent transcripts at the pointer.', chord: 'Alt+Shift+V'}
  ];
  const defaults = Object.fromEntries(commands.map(({id, chord}) => [id, chord]));
  const storageKey = 'utterlane.mockup.hotkeys';
  const modifiers = [['Ctrl', 'ctrlKey'], ['Alt', 'altKey'], ['Shift', 'shiftKey'], ['Meta', 'metaKey']];
  const functionKey = /^F(?:[1-9]|1\d|2[0-4])$/;
  const namedKeys = new Set(['Space', 'Home', 'End', 'PageUp', 'PageDown', 'Insert', 'Delete', 'Backspace', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight']);
  let bindings = {...defaults};

  function validChord(chord) {
    if (typeof chord !== 'string') return false;
    const parts = chord.split('+');
    const key = parts.pop();
    const canonical = modifiers.map(([name]) => name).filter(name => parts.includes(name));
    if (parts.join('+') !== canonical.join('+')) return false;
    if (functionKey.test(key)) return true;
    return parts.some(name => name !== 'Shift') && (namedKeys.has(key) || /^[\p{L}\p{N}]$/u.test(key) && key === key.toUpperCase());
  }
  try {
    const saved = JSON.parse(localStorage.getItem(storageKey));
    if (saved && commands.every(({id}) => validChord(saved[id])) && new Set(commands.map(({id}) => saved[id])).size === commands.length) {
      bindings = Object.fromEntries(commands.map(({id}) => [id, saved[id]]));
    }
  } catch { /* Unsupported storage or damaged data must never disable the default shortcuts. */ }

  function eventChord(event) {
    if (event.isComposing || event.getModifierState('AltGraph')) return '';
    const key = event.key === ' ' ? 'Space' : /^[\p{L}]$/u.test(event.key) ? event.key.toUpperCase() : event.key;
    return [...modifiers.filter(([, prop]) => event[prop]).map(([name]) => name), key].join('+');
  }
  function save(next) {
    bindings = next;
    try {
      if (commands.every(({id}) => bindings[id] === defaults[id])) localStorage.removeItem(storageKey);
      else localStorage.setItem(storageKey, JSON.stringify(bindings));
      return true;
    } catch { return false; }
  }
  function keys(id) {
    return bindings[id].split('+').map(key => `<kbd>${app.esc(key)}</kbd>`).join(' ');
  }
  function rows(editable = false) {
    return commands.map(({id, label, description}) => `<div class="listrow rowline"><div><strong>${label}</strong><p class="muted">${description}</p></div>
      <div class="toolrow"><span class="chip" aria-label="${app.esc(bindings[id])}">${keys(id)}</span>${editable ? `<button class="btn slim" data-hotkey-edit="${id}" aria-label="Edit ${label.toLowerCase()} hotkey">Edit</button>` : ''}</div></div>`).join('');
  }
  function openEditor(id) {
    const command = commands.find(item => item.id === id);
    if (!command) return;
    app.dialog(`Edit hotkey: ${command.label}`, `<div class="stack" data-hotkey-editor="${id}">
      <p>Press the combination you want to use, then choose Save. The current hotkey is <strong>${app.esc(bindings[id])}</strong>.</p>
      <label class="field">New hotkey<input id="hotkey-input" readonly placeholder="Press a key combination" aria-describedby="hotkey-feedback"></label>
      <small id="hotkey-feedback" role="status">Use Ctrl, Alt or Meta with a letter, number, Space or navigation key, or use a function key. Shift is optional.</small>
      <div class="toolrow"><button class="btn primary" data-hotkey-save disabled>Save hotkey</button><button class="btn" data-act="close">Cancel</button></div></div>`);
    document.getElementById('hotkey-input').focus();
  }
  document.addEventListener('keydown', event => {
    if (event.target.id !== 'hotkey-input' || ['Escape', 'Tab', 'Enter'].includes(event.key)) return;
    event.preventDefault();
    if (event.repeat || ['Control', 'Alt', 'Shift', 'Meta'].includes(event.key)) return;
    const editor = event.target.closest('[data-hotkey-editor]');
    const chord = eventChord(event);
    const other = commands.find(({id}) => id !== editor.dataset.hotkeyEditor && bindings[id] === chord);
    const valid = validChord(chord) && !other;
    event.target.value = chord;
    editor.querySelector('[data-hotkey-save]').disabled = !valid;
    editor.querySelector('[role=status]').textContent = other ? `Already assigned to ${other.label}. Choose another combination.`
      : valid ? 'Ready to save.' : 'Choose a modified letter, number, Space or navigation key, or a function key.';
  });
  document.addEventListener('click', event => {
    const edit = event.target.closest('[data-hotkey-edit]');
    if (edit) { openEditor(edit.dataset.hotkeyEdit); return; }
    const reset = event.target.closest('[data-hotkey-reset]');
    if (!reset && !event.target.closest('[data-hotkey-save]')) return;
    let next = {...defaults};
    if (!reset) {
      const editor = document.querySelector('#modal[open] [data-hotkey-editor]');
      if (!editor || editor.querySelector('[data-hotkey-save]').disabled) return;
      next = {...bindings, [editor.dataset.hotkeyEditor]: editor.querySelector('input').value};
      app.close();
    }
    const persisted = save(next);
    app.paint();
    app.toast(persisted ? (reset ? 'Default hotkeys restored.' : 'Hotkey saved.') : 'Hotkeys changed for this tab. Browser storage is unavailable.');
  });

  window.hotkeys = {
    label: id => bindings[id], keys, rows,
    match(event) {
      if (event.repeat || event.defaultPrevented || document.querySelector('#modal[open] [data-hotkey-editor]')) return null;
      const chord = eventChord(event);
      return commands.find(({id}) => bindings[id] === chord)?.id;
    }
  };
})();
