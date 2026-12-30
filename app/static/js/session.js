// The session of a page that stays open or is shown again.
// Loaded by base.html (signed in) and by the sign-in mode of auth.html.
(() => {
  'use strict';
  const base = window.CP_BASE || '';
  // Each reverse-proxy prefix can serve a different installation.
  const MARK = 'cp-signing-out:' + base;
  const signOut = document.querySelector('form[action$="/logout"]');
  if (!signOut) {
    // The sign-in page takes the mark away; the storage event tells the other tabs.
    try { localStorage.removeItem(MARK); } catch { /* storage blocked */ }
    return;
  }

  signOut.addEventListener('submit', () => {
    try { localStorage.setItem(MARK, '1'); } catch { /* storage blocked */ }
  });

  // A page from the back/forward cache is loaded again from the server.
  window.addEventListener('pageshow', (event) => {
    if (!event.persisted) return;
    document.documentElement.style.visibility = 'hidden';
    location.reload();
  });

  // Another tab signs out: a 401 opens the sign-in page, anything else keeps this one.
  let unanswered = false;
  const check = () => {
    unanswered = true;
    fetch('/api/mode', { cache: 'no-store' }).then((res) => {
      if (res.status === 401) location.replace(`${base}/login`);
      else if (res.ok) unanswered = false;
    }).catch(() => { /* asked again when the tab is next shown */ });
  };
  const marked = () => {
    try { return localStorage.getItem(MARK) !== null; } catch { return false; }
  };
  window.addEventListener('storage', (event) => {
    if (event.key === MARK && event.newValue === null) check();
  });
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible' && (unanswered || marked())) check();
  });
})();
