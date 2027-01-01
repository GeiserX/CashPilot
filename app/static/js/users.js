/* ============================================================
   CashPilotClub — Users card on Settings (#set-users)

   Adds, changes and deletes accounts over the routes that already exist:
   POST /register, GET/PATCH/DELETE /api/users and
   POST /api/users/{id}/password. The server decides what is allowed (owner
   only, the last owner stays, an owner's own password for owner access);
   this file only shows its answer. Loaded after app.js.
   ============================================================ */

(() => {
  'use strict';

  const card = document.getElementById('set-users');
  if (!card) return;
  const list = document.getElementById('users-list');
  const status = document.getElementById('users-status');
  const addForm = document.getElementById('users-add');
  const self = card.dataset.self;
  const ROLES = ['viewer', 'writer', 'owner'];
  const MIN_PASSWORD = 10;

  const esc = (v) => String(v == null ? '' : v).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const roleName = (role) => (ROLES.includes(role) ? t(`base.role.${role}`) : role); // i18n-keys: base.role.viewer, base.role.writer, base.role.owner
  const saving = new Set(); // ids of the users with a change on its way
  let users = [];
  let loads = 0;

  function say(text, failed = false) {
    status.textContent = text;
    status.classList.toggle('text-fail', failed);
  }

  // Closing the password prompt is an answer, not an error to report.
  function refused(err) {
    if (err.code === 'step_up_required') say('');
    else say(err.message, true);
  }

  // The buttons read the same in every row, so each is described by its user's name.
  function row(user) {
    const id = Number(user.id);
    const named = `aria-describedby="user-name-${id}"`;
    const mine = user.username === self;
    const controls = mine
      ? `<button type="button" class="btn btn-secondary btn-sm" data-action="openChangePasswordModal">${esc(t('base.change_password'))}</button>`
      : `<span class="grp"><select class="form-input form-input-select" data-user-role aria-label="${esc(t('app.users.role_of', { name: user.username }))}">
          ${ROLES.map((r) => `<option value="${r}"${r === user.role ? ' selected' : ''}>${esc(roleName(r))}</option>`).join('')}</select>
        <button type="button" class="btn btn-secondary btn-sm" data-user-do="role" ${named} disabled>${esc(t('app.users.change_role'))}</button></span>
        <button type="button" class="btn btn-secondary btn-sm" data-user-do="reset" ${named} aria-expanded="false">${esc(t('app.users.reset'))}</button>
        <button type="button" class="btn btn-danger btn-sm" data-user-do="delete" ${named}>${esc(t('app.users.delete'))}</button>`;
    return `<li class="user-row" data-user="${id}">
      <div class="user-who"><span class="user-name" id="user-name-${id}">${esc(user.username)}</span>
        <span class="muted">${esc(roleName(user.role))}${mine ? ` · ${esc(t('app.users.you'))}` : ''}</span></div>
      <div class="grp user-do">${controls}</div>
    </li>`;
  }

  async function load() {
    const turn = ++loads;
    try {
      const fresh = await CP.api('/api/users');
      if (turn !== loads) return; // a newer answer is on its way
      users = fresh;
      list.innerHTML = `<ul class="user-list">${users.map(row).join('')}</ul>`;
      saving.forEach(setControls);
    } catch (err) {
      if (turn !== loads) return;
      list.innerHTML = `<p class="text-fail">${esc(t('app.users.load_failed', { error: err.message }))}</p>`;
    }
  }

  const rowOf = (id) => list.querySelector(`[data-user="${Number(id)}"]`);
  const focusIn = (id, selector) => { const el = rowOf(id)?.querySelector(selector); if (el) el.focus(); };

  // A row is off while its change is on its way. Change role is also off while
  // the list shows the role the user has.
  function setControls(id) {
    const el = rowOf(id);
    if (!el) return;
    const off = saving.has(id);
    el.querySelectorAll('select, button').forEach((c) => { c.disabled = off; });
    const role = users.find((u) => u.id === id).role;
    el.querySelector('[data-user-do="role"]').disabled = off || el.querySelector('[data-user-role]').value === role;
  }

  // One change at a time per user: of two on their way, the one that arrives
  // last would win. Answers whether the work succeeded.
  async function locked(id, work) {
    if (saving.has(id)) return false;
    saving.add(id);
    setControls(id);
    try {
      await work();
      return true;
    } catch (err) {
      refused(err);
      return false;
    } finally {
      saving.delete(id);
      setControls(id);
    }
  }

  // The same for a button outside the list.
  async function busy(button, work) {
    if (button.disabled) return;
    button.disabled = true;
    try {
      await work();
    } catch (err) {
      refused(err);
    } finally {
      button.disabled = false;
    }
  }

  async function changeRole(user) {
    const role = rowOf(user.id).querySelector('[data-user-role]').value;
    const changed = await locked(user.id, async () => {
      try {
        await CP.api(`/api/users/${user.id}`, {
          method: 'PATCH',
          body: { role },
          promptContext: role === 'owner' ? t('app.users.owner_ask', { name: user.username }) : '',
        });
      } finally {
        await load(); // also after a failure: the change can have arrived without its answer
      }
    });
    if (changed) say(t('app.users.role_changed', { name: user.username, role: roleName(role) }));
    focusIn(user.id, '[data-user-role]');
  }

  async function deleteUser(user) {
    if (!await CP.askConfirm({ text: t('app.users.delete_ask', { name: user.username }), ok: t('app.users.delete'), danger: true })) return;
    const deleted = await locked(user.id, async () => {
      await CP.api(`/api/users/${user.id}`, { method: 'DELETE' });
      await load();
    });
    if (!deleted) return;
    say(t('app.users.deleted', { name: user.username }));
    // The row and its button are gone: keep the keyboard in this card.
    document.getElementById('h-users').focus();
  }

  function closeReset(focus = true) {
    const form = list.querySelector('form');
    if (!form) return;
    const toggle = form.closest('[data-user]').querySelector('[data-user-do="reset"]');
    form.remove();
    toggle.setAttribute('aria-expanded', 'false');
    if (focus) toggle.focus();
  }

  function openReset(user, button) {
    const open = button.getAttribute('aria-expanded') === 'true';
    closeReset(false);
    if (open) return;
    const form = document.createElement('form');
    form.className = 'user-reset';
    form.noValidate = true;
    form.setAttribute('aria-labelledby', 'user-reset-hint');
    form.innerHTML = `<p class="form-hint" id="user-reset-hint">${esc(t('app.users.reset_hint', { name: user.username }))}</p>
      <div class="form-row">
        <div class="form-group"><label class="form-label" for="user-pw">${esc(t('base.pw.new'))}</label>
          <input class="form-input" type="password" id="user-pw" autocomplete="new-password" aria-describedby="user-pw-hint">
          <div class="form-hint" id="user-pw-hint">${esc(t('base.pw.hint'))}</div></div>
        <div class="form-group"><label class="form-label" for="user-pw2">${esc(t('base.pw.confirm'))}</label>
          <input class="form-input" type="password" id="user-pw2" autocomplete="new-password"></div>
      </div>
      <p class="text-fail" role="alert"></p>
      <div class="s-foot"><button type="submit" class="btn btn-primary btn-sm">${esc(t('app.users.reset_do'))}</button>
        <button type="button" class="btn btn-ghost btn-sm" data-user-do="cancel">${esc(t('app.cancel'))}</button></div>`;
    form.addEventListener('submit', (ev) => { ev.preventDefault(); resetPassword(user, form); });
    form.addEventListener('keydown', (ev) => { if (ev.key === 'Escape' && !saving.has(user.id)) closeReset(); });
    rowOf(user.id).appendChild(form);
    button.setAttribute('aria-expanded', 'true');
    form.querySelector('#user-pw').focus();
  }

  // The same checks as the server's, said next to the field before anything is sent.
  function passwordProblem(first, second, mismatch) {
    if ([...first.value].length < MIN_PASSWORD) { first.focus(); return t('app.pwd.too_short'); }
    if (first.value !== second.value) { second.focus(); return mismatch; }
    return '';
  }

  async function resetPassword(user, form) {
    const [first, second] = form.querySelectorAll('input');
    const line = form.querySelector('[role="alert"]');
    line.textContent = passwordProblem(first, second, t('app.pwd.mismatch'));
    if (line.textContent) return;
    let done = false;
    await locked(user.id, async () => {
      try {
        await CP.api(`/api/users/${user.id}/password`, {
          method: 'POST',
          body: { new_password: first.value },
          promptContext: t('app.users.reset_hint', { name: user.username }),
        });
        done = true;
      } catch (err) {
        if (err.code !== 'step_up_required') line.textContent = err.message;
      }
    });
    if (!done) return;
    closeReset();
    say(t('app.users.reset_done', { name: user.username }));
  }

  // POST /register answers a page: a redirect once the account exists, else the
  // form again with the reason in it.
  async function register(username, password, again) {
    const res = await fetch('/register', {
      method: 'POST',
      redirect: 'manual',
      body: new URLSearchParams({ username, password, password_confirm: again }),
    }).catch(() => { throw new Error(t('app.api.network_error')); });
    if (res.type === 'opaqueredirect') return;
    const body = await res.text();
    let why = '';
    if ((res.headers.get('content-type') || '').includes('json')) {
      const detail = JSON.parse(body).detail;
      if (typeof detail === 'string') why = detail;
    } else {
      why = new DOMParser().parseFromString(body, 'text/html').querySelector('.auth-error')?.textContent.trim() || '';
    }
    throw new Error(why || t('app.api.error_status', { status: res.status }));
  }

  addForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    const [name, first, second] = addForm.querySelectorAll('input');
    const line = addForm.querySelector('[role="alert"]');
    const username = name.value.trim();
    line.textContent = passwordProblem(first, second, t('auth.error.mismatch'));
    if (line.textContent) return;
    busy(addForm.querySelector('[type="submit"]'), async () => {
      try {
        await register(username, first.value, second.value);
      } catch (err) {
        line.textContent = err.message;
        return;
      }
      addForm.reset();
      await load();
      say(t('app.users.added', { name: username }));
      name.focus();
    });
  });

  list.addEventListener('change', (ev) => {
    if (!ev.target.matches('[data-user-role]')) return;
    setControls(Number(ev.target.closest('[data-user]').dataset.user));
  });

  list.addEventListener('click', (ev) => {
    const button = ev.target.closest('[data-user-do]');
    if (!button) return;
    const id = Number(button.closest('[data-user]').dataset.user);
    const user = users.find((u) => u.id === id);
    const act = { role: changeRole, reset: openReset, delete: deleteUser, cancel: () => closeReset() }[button.dataset.userDo];
    act(user, button);
  });

  load();
})();
