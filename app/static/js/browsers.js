// The browsers page. The server draws the list, for each role what it may use, and this file
// sends what a button says and puts a fresh copy of the list on the page.
(() => {
  'use strict';
  const live = document.getElementById('browsers-live');
  const stale = document.getElementById('browsers-stale');
  const dialog = document.getElementById('browser-add');
  const errors = new Map(); // What the server refused, by browser, until the next try.
  let shown = live.innerHTML;
  let asked = dialog?.innerHTML; // The dialog as the server drew it, with its workers.
  let busy = 0;
  let timer = 0;
  let turn = 0;
  let readAt = new Date();

  const keyOf = card => `${card.dataset.workerId}/${card.dataset.desktopId}`;
  const cards = () => [...live.querySelectorAll('article[data-desktop-id]')];
  const cardOf = key => cards().find(card => keyOf(card) === key);
  const urlOf = key => {
    const [worker, id] = key.split('/');
    return `/api/workers/${encodeURIComponent(worker)}/desktops/${encodeURIComponent(id)}`;
  };
  const nameOf = card => card.querySelector('h2').textContent;

  function drawErrors() {
    live.querySelectorAll('.cpb-error').forEach(el => el.remove());
    for (const [key, text] of errors) {
      const card = cardOf(key);
      if (!card) { errors.delete(key); continue; }
      const el = document.createElement('p');
      el.className = 'cpb-error';
      el.setAttribute('role', 'alert');
      el.textContent = text;
      card.querySelector('.cpb-actions').before(el);
    }
  }

  // The place of a control in its card, so the focus and an open part survive a new list.
  const placeOf = el => {
    const card = el.closest('article[data-desktop-id]');
    const all = card ? [...card.querySelectorAll('summary, [data-action], a[href]')] : [];
    return card && { key: keyOf(card), action: el.dataset.action || '', n: all.indexOf(el) };
  };

  function put(html) {
    if (html === shown) return;
    const open = cards().flatMap(card => [...card.querySelectorAll('details')]
      .map((part, n) => part.open && [keyOf(card), n]).filter(Boolean));
    const active = live.contains(document.activeElement) ? document.activeElement : null;
    const place = active && placeOf(active);
    live.innerHTML = html;
    shown = html;
    for (const [key, n] of open) {
      const part = cardOf(key)?.querySelectorAll('details')[n];
      if (part) part.open = true;
    }
    drawErrors();
    if (!active) return;
    const card = place && cardOf(place.key);
    const same = card && (place.action
      ? card.querySelector(`[data-action="${place.action}"]`)
      : card.querySelectorAll('summary, [data-action], a[href]')[place.n]);
    // Start became Stop, or the browser is gone: the next best place, never the top of the page.
    const next = same || card?.querySelector('.cpb-actions button') || live.querySelector('[data-action=add]');
    next?.focus({ preventScroll: true });
  }

  // A worker that came or went changes the dialog too. Not while somebody fills it in.
  function putDialog(html) {
    if (!dialog || dialog.open || !html || html === asked) return;
    dialog.innerHTML = html;
    asked = html;
  }

  async function refresh() {
    clearTimeout(timer);
    const mine = ++turn;
    try {
      const res = await fetch(window.CP_URL('/browsers'), { cache: 'no-store' });
      // Signed out: the server sent the sign-in page instead.
      if (res.redirected) { location.reload(); return; }
      const page = new DOMParser().parseFromString(await res.text(), 'text/html');
      const fresh = page.getElementById('browsers-live');
      if (!res.ok || !fresh) throw new Error(String(res.status));
      // A list read before an action ended, or before a later one, would show an old state.
      if (!busy && mine === turn) {
        put(fresh.innerHTML);
        putDialog(page.getElementById('browser-add')?.innerHTML);
        readAt = new Date();
        stale.hidden = true;
      }
    } catch {
      stale.textContent = t('browsers.stale', { time: readAt.toLocaleTimeString() });
      stale.hidden = false;
    }
    plan();
  }

  function plan() {
    clearTimeout(timer);
    const soon = live.querySelector('article [data-state="starting"]');
    timer = setTimeout(() => (document.hidden || busy ? plan() : refresh()), soon ? 3000 : 30000);
  }

  async function send(key, button, path, method) {
    const card = cardOf(key);
    // It went away while a question about it was open.
    if (!card) { await refresh(); return; }
    errors.delete(key);
    drawErrors();
    busy += 1;
    card.setAttribute('aria-busy', 'true');
    // aria-disabled and not disabled, which would take the focus away.
    card.querySelectorAll('[data-action]').forEach(el => el.setAttribute('aria-disabled', 'true'));
    button.classList.add('is-busy');
    try {
      await CP.api(urlOf(key) + path, { method });
    } catch (err) {
      errors.set(key, err.message);
    }
    busy -= 1;
    card.removeAttribute('aria-busy');
    card.querySelectorAll('[data-action]').forEach(el => el.removeAttribute('aria-disabled'));
    button.classList.remove('is-busy');
    drawErrors();
    await refresh();
  }

  const actions = {
    add: () => openAdd(),
    view: (key) => { location.href = window.CP_URL(`/browsers/${key}`); },
    start: (key, button) => send(key, button, '/start', 'POST'),
    stop: (key, button) => send(key, button, '/stop', 'POST'),
    'update-image': (key, button) => send(key, button, '/update-image', 'POST'),
    verify: (key, button) => send(key, button, '/verify', 'POST'),
    'copy-proof': (key, button) => CP.copyText(button.dataset.proof),
    delete: async (key, button, name) => {
      const yes = await CP.askConfirm({
        title: t('browsers.delete.title', { name }), text: t('browsers.delete.keep_text'), ok: t('app.ask.delete'), danger: true,
      });
      if (yes) await send(key, button, '?delete_profile=false', 'DELETE');
    },
    // The logins can hold a wallet that exists nowhere else, so its name has to be typed.
    'delete-with-profile': async (key, button, name) => {
      const yes = await CP.askConfirm({
        title: t('browsers.delete.all_title', { name }), text: t('browsers.delete.all_text'), typed: name.trim(),
      });
      if (yes) await send(key, button, '?delete_profile=true', 'DELETE');
    },
  };

  live.addEventListener('click', (event) => {
    const button = event.target.closest('[data-action]');
    if (!button || button.getAttribute('aria-disabled') === 'true') return;
    const card = button.closest('article[data-desktop-id]');
    const run = actions[button.dataset.action];
    if (run && (card || button.dataset.action === 'add')) run(card && keyOf(card), button, card && nameOf(card));
  });

  // ---- Add a browser ----
  function openAdd() {
    if (!dialog) return;
    const error = document.getElementById('browser-add-error');
    if (error) error.hidden = true;
    dialog.showModal();
    dialog.querySelector('form').elements.name?.select?.();
  }

  if (dialog) {
    // On the dialog itself, because its content is replaced.
    dialog.addEventListener('click', (event) => {
      if (event.target.closest('[data-browser-add="close"]')) dialog.close();
    });
    // The page's own Escape and "/" must not run behind the dialog.
    dialog.addEventListener('keydown', event => event.stopPropagation());
    dialog.addEventListener('submit', async (event) => {
      event.preventDefault();
      const form = event.target;
      const error = document.getElementById('browser-add-error');
      const submit = form.querySelector('[type="submit"]');
      const fields = form.elements;
      error.hidden = true;
      submit.disabled = true;
      busy += 1;
      let made = null;
      try {
        made = await CP.api(`/api/workers/${fields.worker.value}/desktops`, {
          method: 'POST', body: { name: fields.name.value.trim(), route: { via: 'fenced' } },
        });
      } catch (err) {
        error.textContent = err.message;
        error.hidden = false;
      }
      busy -= 1;
      submit.disabled = false;
      if (made) dialog.close();
      await refresh();
      if (made) cardOf(`${fields.worker.value}/${made.id}`)?.scrollIntoView({ block: 'nearest' });
    });
  }

  document.addEventListener('visibilitychange', () => { if (!document.hidden && !busy) refresh(); });
  plan();
})();
