// Settings is owner-only. The server decides which readings count and prices
// them. Even identical balances never select or link a source in this UI.
(() => {
  'use strict';
  const card = document.getElementById('set-accounts');
  if (!card || window._userRole !== 'owner') return;
  const get = name => card.querySelector('#mapping-' + name);
  const options = get('options');
  const sources = get('sources');
  const status = get('status');
  const preview = get('preview');
  const review = get('review');
  const apply = get('apply');
  const cancel = get('cancel');
  const headers = [...review.querySelectorAll('thead th')].map(th => th.textContent);
  const number = new Intl.NumberFormat(document.documentElement.lang, { maximumSignificantDigits: 17 });
  const accounts = new Map();
  let revision = 0;
  let proposal = null;

  async function request(path, body) {
    const response = await fetch('/api/earnings/accounts' + path, {
      cache: 'no-store',
      ...(body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }),
    });
    if (!response.ok) throw response;
    return response.json();
  }

  function element(tag, text) {
    const el = document.createElement(tag);
    el.textContent = text;
    return el;
  }

  function amount(value, unit) {
    if (!Number.isFinite(value)) throw new Error();
    return number.format(value) + ' ' + unit;
  }

  function describe(account) {
    return account.platform + ' · ' + account.source + ' · ' +
      (account.account_id || t('mapping.legacy') + ' · ' + account.id);
  }

  function sourceRow(account) {
    const label = document.createElement('label');
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.value = account.id;
    const info = element('span', describe(account));
    const group = account.canonical_id;
    if (group) info.append(element('small', t('mapping.group') + ' · ' + group));
    if (account.pending_date) {
      const next = account.pending_canonical_id || t('mapping.split');
      info.append(element('small', t('mapping.effective') + ' ' + account.pending_date + ' UTC · ' + next));
    }
    label.append(input, info, element('bdi', amount(account.balance, account.currency)));
    return label;
  }

  function selected() {
    return [...sources.querySelectorAll(':checked')].map(input => accounts.get(input.value));
  }

  function invalidate() {
    revision++;
    proposal = null;
    review.hidden = true;
    status.textContent = '';
    const chosen = selected();
    const first = chosen[0];
    for (const input of sources.querySelectorAll('input')) {
      input.disabled = !!first && accounts.get(input.value).platform !== first.platform;
    }
    preview.disabled = !first || (chosen.length === 1 && !!first.account_id &&
      !first.canonical_id && !first.pending_date);
  }

  async function load(saved = false) {
    get('retry').hidden = true;
    options.hidden = true;
    sources.replaceChildren();
    accounts.clear();
    options.querySelector('[value="future"]').checked = true;
    invalidate();
    status.textContent = t('settings.loading');
    try {
      const data = await request('');
      for (const account of data.accounts) {
        accounts.set(account.id, account);
        sources.append(sourceRow(account));
      }
      options.hidden = !accounts.size;
      status.textContent = saved ? t('mapping.saved') : accounts.size ? '' : t('mapping.empty');
    } catch {
      status.textContent = (saved ? t('mapping.saved') + '. ' : '') + t('mapping.error');
      get('retry').hidden = false;
    }
    if (saved) status.focus();
  }

  function balances(total) {
    return Object.keys(total.balances).sort().map(unit => amount(total.balances[unit], unit)).join('\n') || '—';
  }

  function accrued(total) {
    const excluded = total.unpriced || [];
    const native = total.accrued_native || {};
    const values = [amount(total.accrued_usd, 'USD')];
    for (const unit of Object.keys(native).sort()) {
      if (unit !== 'USD') values.push(amount(native[unit], unit));
    }
    return values.join('\n') +
      (excluded.length ? '\n' + t('mapping.unpriced') + ' · ' + excluded.join(', ') : '');
  }

  function comparison(label, { before, after }) {
    const row = document.createElement('tr');
    const title = element('th', label);
    title.scope = 'row';
    row.append(title);
    for (const value of [balances(before), balances(after), accrued(before), accrued(after)]) {
      const cell = element('td', value);
      cell.className = 'c-num';
      cell.dataset.label = headers[row.cells.length];
      row.append(cell);
    }
    return row;
  }

  const isDay = date => /^\d{4}-\d{2}-\d{2}$/.test(date);
  function show(data, chosen, scope) {
    if (typeof data.token !== 'string' || !data.token || !isDay(data.effective_date) ||
        !Array.isArray(data.changes)) throw new Error();
    const rows = document.createDocumentFragment();
    rows.append(comparison(t('mapping.total'), data));
    for (const day of data.changes) {
      if (scope === 'future' || !isDay(day.date)) throw new Error();
      rows.append(comparison(day.date, day));
    }
    review.querySelector('tbody').replaceChildren(rows);
    get('action').textContent = chosen.length === 1 ? t('mapping.split') : t('mapping.link');
    get('selection').textContent = chosen.map(describe).join(' + ');
    get('effective').textContent = (scope === 'history' ? t('mapping.history') : t('mapping.future')) +
      ' ' + t('mapping.effective') + ' ' + data.effective_date + ' UTC';
    if (chosen.some(account => account.pending_date)) {
      get('effective').textContent += ' ' + t('mapping.scheduled');
    }
    status.textContent = '';
    review.hidden = false;
    get('action').focus();
  }

  function failed(error) {
    invalidate();
    status.textContent = error.status === 409 ? t('mapping.stale') : t('mapping.error');
    status.focus();
  }

  options.addEventListener('change', invalidate);
  get('retry').addEventListener('click', () => load());
  preview.addEventListener('click', async () => {
    invalidate();
    const current = revision;
    const chosen = selected();
    const scope = options.querySelector('input[type=radio]:checked').value;
    const body = { ids: chosen.map(account => account.id), scope };
    preview.disabled = true;
    status.textContent = t('settings.loading');
    try {
      const data = await request('/preview', body);
      // Even changing back to the original selection requires a new preview.
      if (current !== revision) return;
      show(data, chosen, scope);
      proposal = { ...body, token: data.token };
    } catch (error) {
      if (current === revision) failed(error);
    }
  });

  cancel.addEventListener('click', () => {
    sources.querySelectorAll('input').forEach(input => { input.checked = false; });
    options.querySelector('[value="future"]').checked = true;
    invalidate();
    sources.querySelector('input').focus();
  });

  async function refreshTotal() {
    const total = document.getElementById('topbar-total');
    if (!total) return;
    // The header covers every provider, so the preview alone cannot update it.
    total.textContent = '—';
    try {
      const data = await CP.api('/api/earnings/summary', { cache: 'no-store' });
      if (Number.isFinite(data.total)) total.textContent = CP.formatCurrency(data.total);
    } catch {
      // Leave it unknown. The server has already confirmed the change.
    }
  }

  apply.addEventListener('click', async () => {
    if (!proposal) return;
    const body = { ...proposal, approve: true };
    proposal = null;
    options.disabled = apply.disabled = cancel.disabled = true;
    try {
      const result = await request('/apply', body);
      if (result.ok !== true) throw new Error();
      void refreshTotal();
      await load(true);
    } catch (error) {
      failed(error);
    } finally {
      options.disabled = apply.disabled = cancel.disabled = false;
    }
  });
  load();
})();
