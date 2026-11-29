/* Resolve appearance before the workspace paints. This preference is independent of all session data. */
(() => {
  'use strict';
  const choices = Object.freeze(['System', 'Light', 'Dark']);
  const key = 'utterlane.mockup.theme';
  const systemDark = window.matchMedia('(prefers-color-scheme: dark)');
  let choice = 'System';
  try {
    const saved = window.localStorage.getItem(key);
    if (choices.includes(saved)) choice = saved;
  } catch { /* An embedded preview or file URL may deny access to storage. */ }

  function apply() {
    const dark = choice === 'Dark' || (choice === 'System' && systemDark.matches);
    document.documentElement.dataset.theme = dark ? 'dark' : 'light';
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) meta.content = dark ? '#0E1727' : '#F1F5FB';
  }

  window.appearance = {
    choices,
    get choice() { return choice; },
    select(value) {
      if (!choices.includes(value)) return false;
      choice = value;
      apply();
      try { window.localStorage.setItem(key, choice); }
      catch { /* The selected theme still works for this page. */ }
      window.diagnostics?.write('Settings', 'Appearance changed to ' + choice + '.');
      return true;
    }
  };
  systemDark.addEventListener('change', () => { if (choice === 'System') apply(); });
  apply();
})();
