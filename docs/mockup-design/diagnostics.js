/* Session diagnostics are produced at subsystem boundaries. Never pass transcript text, file paths, URLs, or arbitrary exception messages to write(). */
(() => {
  'use strict';
  const browser = navigator.userAgent.match(/Edg\/\d+/)?.[0] || navigator.userAgent.match(/(?:Firefox|Chrome|Version)\/\d+/)?.[0] || 'Browser';
  const lines = [`Utterlane Desktop · browser preview · diagnostics v1 · ${browser}`];
  const knownFiles = new Set(['index.html', 'app.js', 'studio.js', 'hud.js', 'settings.js', 'hotkeys.js', 'capture-preferences.js', 'home-demo.js', 'statistics.js', 'diagnostics.js', 'theme.js']);

  function write(component, message, level = 'INFO') {
    const line = `${new Date().toISOString()} ${level} [${component}] ${message}`;
    lines.push(line);
    const output = document.querySelector('#modal[open] #diagnostic-output');
    if (!output) return;
    const follow = output.scrollHeight - output.clientHeight - output.scrollTop < 3;
    output.append(document.createTextNode('\n' + line));
    if (follow) output.scrollTop = output.scrollHeight;
  }

  // Locations and error classes help locate defects without exporting access keys, local paths, or interpolated user input from a stack.
  function sourceName(url) {
    try {
      const file = new URL(url, location.href).pathname.split('/').pop();
      return knownFiles.has(file) ? file : 'page';
    } catch { return 'page'; }
  }
  function errorType(error) {
    if (error instanceof DOMException) {
      const names = ['AbortError', 'NotAllowedError', 'NotFoundError', 'NotReadableError', 'QuotaExceededError', 'SecurityError'];
      return names.includes(error.name) ? error.name : 'DOMException';
    }
    for (const type of [TypeError, RangeError, ReferenceError, SyntaxError]) {
      if (error instanceof type) return type.name;
    }
    return 'Error';
  }
  window.addEventListener('error', event => {
    if (event instanceof ErrorEvent) {
      write('Runtime', `${errorType(event.error)} at ${sourceName(event.filename)}:${event.lineno}:${event.colno}`, 'ERROR');
    } else if (event.target instanceof HTMLElement) {
      write('Runtime', `Could not load ${sourceName(event.target.src || event.target.href)} (${event.target.localName}).`, 'ERROR');
    }
  }, true);
  window.addEventListener('unhandledrejection', event => {
    write('Runtime', `Unhandled promise rejection (${errorType(event.reason)}).`, 'ERROR');
  });

  function open() {
    app.dialog('Application debug logs', `<div class="stack">
      <p>All diagnostic events from this preview session, including the sample decoder. Reloading starts a new log. Native installation logs are not available here.</p>
      <pre id="diagnostic-output" role="region" aria-label="Session log" tabindex="0"></pre>
      <small class="muted">Review before sharing. No transcript content, audio, file names from imports, or clipboard contents are included. Nothing is sent automatically.</small>
      <div class="toolrow"><button class="btn" data-log-action="copy">${app.icon('copy')} Copy logs</button><button class="btn primary" data-log-action="download">Download logs</button></div>
      <small id="diagnostic-status" role="status"></small></div>`);
    const output = document.getElementById('diagnostic-output');
    output.textContent = lines.join('\n');
    output.scrollTop = output.scrollHeight;
  }

  document.addEventListener('click', async event => {
    const control = event.target.closest('[data-log-action]');
    if (!control) return;
    const action = control.dataset.logAction;
    if (action === 'open') { open(); return; }
    const status = document.getElementById('diagnostic-status');
    if (!status) return;
    const report = lines.join('\n');
    if (action === 'copy') {
      try {
        await navigator.clipboard.writeText(report);
        status.textContent = 'Logs copied to clipboard.';
      } catch (error) {
        write('Diagnostics', `Clipboard export failed (${errorType(error)}).`, 'WARN');
        status.textContent = 'Clipboard unavailable. Download the log or select its text to copy manually.';
      }
    } else if (action === 'download') {
      const url = URL.createObjectURL(new Blob([report], {type: 'text/plain;charset=utf-8'}));
      const link = document.createElement('a');
      link.href = url;
      link.download = `utterlane-debug-${new Date().toISOString().replace(/[:.]/g, '-')}.txt`;
      link.click();
      // Allow the browser to accept the download before releasing its temporary backing data.
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      status.textContent = 'Log download requested.';
    }
  });
  window.diagnostics = {write};
  write('App', 'Browser preview started. Times are UTC.');
  write('Engine', 'CrispASR not connected; this preview uses a sample decoder.');
})();
