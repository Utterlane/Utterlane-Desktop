/* The Home field follows the originating take, independently of the visible page and History retention. */
(() => {
  'use strict';
  let current = null;
  function render() {
    const esc = app.esc;
    return `<section class="panel home-demo stack" aria-label="Home dictation"><div class="sectionhead"><h2>Live dictation</h2>
      <button class="btn slim" data-home-copy${current?.finished ? '' : ' disabled'}>${app.icon('copy')} Copy transcript</button></div>
      <textarea readonly rows="3" aria-label="Home transcript" placeholder="Start Dictation here to see your words appear.">${esc(current?.text || '')}</textarea>
      <small class="muted" data-home-status role="status">${esc(current?.status || 'Home-started dictation copies to your clipboard when it finishes. HUD and shortcut starts keep their own destination.')}</small></section>`;
  }
  function refresh() {
    const field = document.querySelector('.home-demo textarea');
    if (!field || !current) return;
    if (field.value !== current.text) {
      const atEnd = field.scrollHeight - field.scrollTop - field.clientHeight < 3;
      field.value = current.text;
      if (atEnd) field.scrollTop = field.scrollHeight;
    }
    const status = document.querySelector('[data-home-status]');
    if (status.textContent !== current.status) status.textContent = current.status;
    document.querySelector('[data-home-copy]').disabled = !current.finished;
  }
  function start(take) {
    current = {order: take.order, text: '', status: 'Listening for sample words…', finished: false};
  }
  function update(take) {
    if (current?.order !== take.order) return;
    current.text = take.preview.trimEnd();
    current.status = 'Streaming into Home';
    refresh();
  }
  function stop(take) {
    if (current?.order !== take.order) return;
    current.status = 'Recording stopped · finishing the transcript…';
    refresh();
  }
  async function copy(entry) {
    try {
      await navigator.clipboard.writeText(entry.text);
      window.diagnostics?.write('Delivery', `Take ${entry.order}: Home transcript copied to clipboard.`);
      entry.status = 'Copied to clipboard.';
    } catch {
      window.diagnostics?.write('Delivery', `Take ${entry.order}: clipboard unavailable; Home transcript preserved.`, 'WARN');
      entry.status = 'Clipboard unavailable. Use Copy transcript to retry, or select and copy the text here.';
    }
    if (entry === current) refresh();
  }
  // Serialize background deliveries. A slow clipboard write from a previous take must never overtake a newer one.
  let delivery = Promise.resolve();
  function finish(parts, text) {
    const entry = {order: parts.at(-1).order, text, status: 'Finished · copying to clipboard…', finished: true};
    if (entry.order === current?.order) current = entry;
    refresh();
    delivery = delivery.then(() => copy(entry));
  }
  document.addEventListener('click', event => {
    if (event.target.closest('[data-home-copy]') && current?.finished) copy(current);
  });
  window.homeDemo = {start, update, stop, finish, render};
})();
