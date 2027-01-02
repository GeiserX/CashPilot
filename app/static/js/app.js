/* ============================================================
   CashPilot — Frontend Application (Vanilla JS)
   ============================================================ */

const CP = (() => {
  'use strict';

  const _isOwner = window._userRole === 'owner';
  const _canWrite = _isOwner || window._userRole === 'writer';
  // The read-only role: the server refuses it on every endpoint that does not
  // opt it in (deps._require_auth_api), so asking those is a 403, not a failure.
  const _isReader = window._userRole === 'reader';

  // -----------------------------------------------------------
  // API helper
  // -----------------------------------------------------------
  async function api(path, opts = {}) {
    const defaults = {
      headers: { 'Content-Type': 'application/json' },
    };
    const config = { ...defaults, ...opts };
    if (opts.body && typeof opts.body === 'object') {
      config.body = JSON.stringify(opts.body);
    }
    try {
      const res = await fetch(path, config);
      const data = await res.json().catch(() => null);
      if (!res.ok) {
        // An action that can take a wallet or node identity asks for the
        // owner's password again (app/step_up.py). Asked once, then the same
        // request is sent again with it; a refusal after that is shown as is.
        const asked = data && data.detail;
        const prompt = message => opts.promptContext ? `${opts.promptContext}\n\n${message}` : message;
        if (asked && asked.error === 'step_up_required' && !opts.steppedUp
            && opts.body && typeof opts.body === 'object') {
          const password = await askStepUp(prompt(asked.message || t('app.stepup.default')));
          if (password) {
            return api(path, { ...opts, steppedUp: true, body: { ...opts.body, step_up_password: password } });
          }
        }
        // A device id this deploy uses already runs on another box: two boxes
        // on one id look like one device to the provider. Asked once; OK sends
        // the same deploy again, saying the owner saw it.
        if (asked && asked.error === 'identity_in_use' && !opts.sharedOk
            && opts.body && typeof opts.body === 'object'
            && await askConfirm({ text: prompt(`${asked.message}\n\n${t('app.api.deploy_anyway')}`), danger: true })) {
          return api(path, { ...opts, sharedOk: true, body: { ...opts.body, allow_shared_identity: true } });
        }
        if (asked && asked.error === 'confirm_deploy_targets' && opts.body
            && !opts.body.expected_containers && (opts.targetsConfirmed || await askConfirm(prompt(asked.message)))) {
          return api(path, { ...opts, body: { ...opts.body, expected_containers: asked.expected_containers } });
        }
        // detail can be a structured refusal ({error, message, ...}); surface
        // its message instead of the useless "[object Object]".
        let detail = data && data.detail;
        const refusal = detail && typeof detail === 'object' ? detail : {};
        if (detail && typeof detail === 'object') detail = detail.message || JSON.stringify(detail);
        // The refusal's code and fields go with it, for a caller that offers a way out.
        throw Object.assign(new Error(detail || t('app.api.error_status', { status: res.status })), { code: refusal.error, refusal, status: res.status });
      }
      return data;
    } catch (err) {
      if (err.name === 'TypeError') {
        throw new Error(t('app.api.network_error'));
      }
      throw err;
    }
  }

  // One prompt at a time: the modal is shared, so a second prompt opened over a
  // first would take its buttons and its close would cancel the first.
  let stepUpQueue = Promise.resolve();

  // The password prompt of a step-up. Resolves to the typed password, or null
  // when the owner cancels or closes it (Escape and the overlay close every modal).
  // A prompt asked while another is open waits for that one to finish.
  function askStepUp(message) {
    const turn = stepUpQueue.then(() => showStepUp(message));
    stepUpQueue = turn.catch(() => null);
    return turn;
  }

  function showStepUp(message) {
    const overlay = document.getElementById('stepup-modal');
    const input = document.getElementById('stepup-password');
    if (!overlay || !input) return Promise.resolve(null);
    const text = document.getElementById('stepup-message');
    if (text) text.textContent = message || t('app.stepup.default');
    input.value = '';
    // Focus goes back where it was when the prompt closes, however it closes,
    // so a keyboard or screen-reader user keeps their place in the page.
    const before = document.activeElement;
    return new Promise((resolve) => {
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        watcher.disconnect();
        input.value = '';
        overlay.classList.remove('open');
        if (before && before.isConnected && typeof before.focus === 'function') before.focus();
        resolve(value);
      };
      const watcher = new MutationObserver(() => { if (!overlay.classList.contains('open')) finish(null); });
      watcher.observe(overlay, { attributes: true, attributeFilter: ['class'] });
      document.getElementById('stepup-submit').onclick = () => finish(input.value || null);
      document.getElementById('stepup-cancel').onclick = () => finish(null);
      document.getElementById('stepup-close').onclick = () => finish(null);
      // preventDefault: focus goes back to the button that opened the prompt,
      // and the same Enter would press it again and open a second prompt.
      input.onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); finish(input.value || null); } };
      overlay.classList.add('open');
      setTimeout(() => input.focus(), 50);
    });
  }

  // -----------------------------------------------------------
  // The one yes/no question of the app, in place of the browser's own dialog.
  //
  // A native <dialog> opened with showModal(): it sits above every open
  // .modal-overlay, the page behind it is inert and the focus stays inside.
  // Resolves true on the OK button and false on Cancel, Escape or close.
  //   danger: red OK button, and Cancel gets the focus, so a reflex Enter
  //           answers no.
  //   typed:  a word (the service's slug) to type before OK unlocks. For a
  //           delete of data that cannot be made again (a node identity, a
  //           wallet): Enter in the box does nothing until the word matches.
  // One question at a time: one asked while another is open waits its turn.
  // -----------------------------------------------------------
  let askQueue = Promise.resolve();
  let _askDialog = null;

  function askConfirm(options) {
    const opts = typeof options === 'string' ? { text: options } : (options || {});
    const turn = askQueue.then(() => showAsk(opts));
    askQueue = turn.catch(() => false);
    return turn;
  }

  function _askDialogEl() {
    if (_askDialog && _askDialog.isConnected) return _askDialog;
    const dlg = document.createElement('dialog');
    dlg.className = 'ask-dialog';
    dlg.id = 'ask-dialog';
    dlg.setAttribute('aria-labelledby', 'ask-dialog-title');
    dlg.setAttribute('aria-describedby', 'ask-dialog-text');
    dlg.innerHTML = `<form method="dialog" class="ask-form">
        <h2 class="ask-title" id="ask-dialog-title"></h2>
        <p class="ask-text" id="ask-dialog-text"></p>
        <div class="ask-typed" hidden>
          <label class="ask-typed-label" for="ask-dialog-input"></label>
          <input type="text" class="form-input ask-typed-input" id="ask-dialog-input"
            autocomplete="off" autocapitalize="off" spellcheck="false">
        </div>
        <div class="ask-actions">
          <button type="button" class="btn btn-ghost" data-ask="no"></button>
          <button type="button" class="btn btn-primary" data-ask="yes"></button>
        </div>
      </form>`;
    document.body.appendChild(dlg);
    _askDialog = dlg;
    return dlg;
  }

  function showAsk({ text = '', title = '', ok, danger = false, typed = '', help }) {
    const dlg = _askDialogEl();
    const titleEl = dlg.querySelector('.ask-title');
    const textEl = dlg.querySelector('.ask-text');
    const typedBox = dlg.querySelector('.ask-typed');
    const label = dlg.querySelector('.ask-typed-label');
    const input = dlg.querySelector('.ask-typed-input');
    const yes = dlg.querySelector('[data-ask="yes"]');
    const no = dlg.querySelector('[data-ask="no"]');
    const word = String(typed || '');
    // Without a title the question itself names the dialog.
    titleEl.textContent = title;
    titleEl.hidden = !title;
    textEl.textContent = text;
    if (help) {
      const link = document.createElement('a');
      link.href = help.href;
      link.textContent = help.label;
      link.target = '_blank';
      link.rel = 'noopener';
      textEl.append('\n\n', link);
    }
    dlg.setAttribute('aria-labelledby', title ? 'ask-dialog-title' : 'ask-dialog-text');
    if (title) dlg.setAttribute('aria-describedby', 'ask-dialog-text');
    else dlg.removeAttribute('aria-describedby');
    dlg.setAttribute('role', danger || word ? 'alertdialog' : 'dialog');
    dlg.classList.toggle('ask-danger', !!(danger || word));
    no.textContent = t('app.cancel');
    yes.textContent = ok || (word ? t('app.ask.delete') : t('app.ask.ok'));
    yes.className = `btn ${danger || word ? 'btn-danger' : 'btn-primary'}`;
    typedBox.hidden = !word;
    input.value = '';
    if (word) {
      // The word as code, so it reads as the exact text to type.
      label.innerHTML = escapeHtml(t('app.ask.type_label', { name: '\u0000' }))
        .replace('\u0000', `<code>${escapeHtml(word)}</code>`);
    }
    const matches = () => !word || input.value.trim() === word;
    yes.disabled = !matches();
    const opener = document.activeElement;
    return new Promise((resolve) => {
      let done = false;
      const finish = (answer) => {
        if (done) return;
        done = true;
        dlg.removeEventListener('keydown', onKey);
        dlg.removeEventListener('cancel', onCancel);
        dlg.removeEventListener('close', onClose);
        input.removeEventListener('input', onInput);
        yes.onclick = null;
        no.onclick = null;
        if (dlg.open) dlg.close();
        input.value = '';
        if (opener && opener.isConnected && typeof opener.focus === 'function') opener.focus();
        resolve(answer);
      };
      const onInput = () => { yes.disabled = !matches(); };
      // Every key stays in the dialog: Escape here must not also close the
      // modal under it (the page's Escape closes every .modal-overlay), and
      // the page's shortcuts ("/", "r") must not run behind it.
      const onKey = (e) => {
        e.stopPropagation();
        if (e.key === 'Escape') { e.preventDefault(); finish(false); return; }
        if (e.key === 'Enter' && e.target === input) {
          // Enter in the box answers yes only when the word matches.
          e.preventDefault();
          if (word && matches()) finish(true);
        }
      };
      const onCancel = (e) => { e.preventDefault(); finish(false); };
      // The close event is queued: the one from the question before this
      // one can arrive after this one opened. Only a close that left the
      // dialog shut is this question's.
      const onClose = () => { if (!dlg.open) finish(false); };
      dlg.addEventListener('keydown', onKey);
      dlg.addEventListener('cancel', onCancel);
      dlg.addEventListener('close', onClose);
      input.addEventListener('input', onInput);
      yes.onclick = () => { if (matches()) finish(true); };
      no.onclick = () => finish(false);
      dlg.showModal();
      // A dangerous question starts on Cancel: Enter, Enter by reflex answers no.
      (danger || word ? no : yes).focus();
    });
  }

  // -----------------------------------------------------------
  // Toast notifications
  // -----------------------------------------------------------
  function toast(message, type = 'info') {
    let container = document.querySelector('.toast-container');
    if (!container) {
      container = document.createElement('div');
      container.className = 'toast-container';
      document.body.appendChild(container);
    }

    const icons = {
      success: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><polyline points="20 6 9 17 4 12"/></svg>',
      error: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="10"/><line x1="15" y1="9" x2="9" y2="15"/><line x1="9" y1="9" x2="15" y2="15"/></svg>',
      warning: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M10.29 3.86L1.82 18a2 2 0 001.71 3h16.94a2 2 0 001.71-3L13.71 3.86a2 2 0 00-3.42 0z"/><line x1="12" y1="9" x2="12" y2="13"/><line x1="12" y1="17" x2="12.01" y2="17"/></svg>',
      info: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>',
    };

    const el = document.createElement('div');
    el.className = `toast ${type}`;
    el.innerHTML = `${icons[type] || icons.info}<span>${escapeHtml(message)}</span>`;
    container.appendChild(el);

    requestAnimationFrame(() => el.classList.add('show'));

    setTimeout(() => {
      el.classList.remove('show');
      setTimeout(() => el.remove(), 250);
    }, 4000);
  }

  // Escaped text with a break hint after each separator in names, ids, URLs
  // and image references ("motorola-one_fusion+ (1414f972)",
  // "ghcr.io/org/image@sha256:..."), so a long one wraps at a natural point
  // before the CSS has to break inside a word.
  function brk(str) {
    // "://" is one unit, so a URL never breaks between its two slashes.
    return escapeHtml(str).replace(/:\/\/|[-_.\/:@]/g, '$&<wbr>').replace(/\(/g, '<wbr>(');
  }

  function escapeHtml(str) {
    // Escape quotes too (the textContent/innerHTML trick doesn't), so values
    // interpolated into attributes like placeholder="..." can't break out.
    return String(str ?? '')
      .replaceAll('&', '&amp;')
      .replaceAll('<', '&lt;')
      .replaceAll('>', '&gt;')
      .replaceAll('"', '&quot;')
      .replaceAll("'", '&#39;');
  }

  const _pollMarkup = new WeakMap();

  function pollKey(...parts) {
    return escapeHtml(JSON.stringify(parts));
  }

  function disabledAccountAnchor(slug) {
    return `account-disabled-${encodeURIComponent(slug)}`;
  }

  function pollControlKey(control) {
    const row = control.closest('[data-poll-key]');
    if (!row) return null;
    const attributes = ['data-action', 'data-a1', 'data-a2', 'data-a3', 'href'];
    return JSON.stringify([row.dataset.pollKey, ...attributes.map(name => control.getAttribute(name))]);
  }

  function renderPollRegion(region, html) {
    // Browsers normalize entities during serialization. Compare the generated HTML.
    if (_pollMarkup.get(region) === html) return;
    const active = document.activeElement;
    const key = active && region.contains(active) ? pollControlKey(active) : null;
    region.innerHTML = html;
    _pollMarkup.set(region, html);
    if (key) {
      const replacement = [...region.querySelectorAll('a[href], button')].find(control => pollControlKey(control) === key);
      replacement?.focus({preventScroll: true});
    }
  }

  function sanitizeHint(html) {
    // Parse the hint in a template, then filter it.
    const el = document.createElement('template');
    el.innerHTML = html;
    const allowedSchemes = ['http:', 'https:', 'mailto:'];
    el.content.querySelectorAll('*').forEach(node => {
      if (!['A', 'B', 'CODE'].includes(node.tagName)) {
        node.replaceWith(document.createTextNode(node.textContent));
        return;
      }
      for (const attr of [...node.attributes]) {
        if (node.tagName === 'A' && attr.name === 'href') {
          const scheme = (attr.value || '').trim().toLowerCase();
          if (!allowedSchemes.some(s => scheme.startsWith(s))) node.removeAttribute('href');
          continue;
        }
        if (node.tagName === 'A' && attr.name === 'target') continue;
        node.removeAttribute(attr.name);
      }
      // Anything opening a new tab gets rel="noopener noreferrer", set HERE
      // rather than in the YAML.
      //
      // The loop above strips every attribute it does not explicitly keep, so a
      // rel written into a service's credential_hint would be removed on its
      // way to the DOM — the fix would look applied, pass review, and do
      // nothing. Setting it after sanitising covers all 13 existing hints and
      // every future one, and cannot be forgotten by whoever writes the next.
      //
      // Modern browsers imply noopener for target=_blank, so this is defence in
      // depth rather than a live hole; noreferrer is the part still worth
      // having, since these links point at a provider's dashboard and the
      // referrer would name the user's CashPilot host.
      if (node.tagName === 'A' && node.getAttribute('target')) {
        node.setAttribute('rel', 'noopener noreferrer');
      }
    });
    return el.innerHTML;
  }

  function capFirst(s) { return s ? s.charAt(0).toUpperCase() + s.slice(1) : ''; }

  // A catalog platform id as people write it: macos is macOS and ios is iOS,
  // which capitalising the first letter gets wrong.
  const PLATFORM_NAMES = { macos: 'macOS', ios: 'iOS', 'browser-extension': 'Browser extension' };
  function platformName(p) { return PLATFORM_NAMES[p] || capFirst(p); }

  // A container status as a label. The states Docker names are translated; any
  // other status shows as it came, capitalised.
  function statusLabelOf(s) {
    switch (s) {
      case 'running': return t('app.status.running');
      case 'exited': return t('app.status.exited');
      case 'stopped': return t('app.status.stopped');
      case 'paused': return t('app.status.paused');
      case 'restarting': return t('app.status.restarting');
      case 'created': return t('app.status.created');
      case 'dead': return t('app.status.dead');
      case 'removing': return t('app.status.removing');
      case 'missing': return t('app.status.missing');
      case 'unknown': return t('app.status.unknown');
      default: return capFirst(s);
    }
  }

  // A catalog category as a label: "Depin" in the badges, "DePIN" in the
  // catalog table (dePin true). Unknown categories show as they came, capitalised.
  function categoryLabel(c, dePin = false) {
    switch (c) {
      case 'bandwidth': return t('app.category.bandwidth');
      case 'depin': return dePin ? t('app.category.depin_table') : t('app.category.depin');
      case 'storage': return t('app.category.storage');
      case 'compute': return t('app.category.compute');
      case 'mining': return t('app.category.mining');
      case 'sensors': return t('app.category.sensors');
      default: return capFirst(c);
    }
  }

  function fmtNetBytes(b) {
    const n = Number(b);
    if (!Number.isFinite(n) || n < 1024) return (Number.isFinite(n) ? n : 0) + ' B';
    if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
    if (n < 1073741824) return (n / 1048576).toFixed(1) + ' MB';
    return (n / 1073741824).toFixed(2) + ' GB';
  }

  // -----------------------------------------------------------
  // Modal
  // -----------------------------------------------------------
  function openModal(id) {
    const overlay = document.getElementById(id);
    if (overlay) overlay.classList.add('open');
  }

  // A modal that keeps state while open (the share card) hears this when it closes.
  function _modalClosed(overlay) {
    overlay.dispatchEvent(new Event('cp-modal-closed', { bubbles: true }));
  }

  function closeModal(id) {
    const overlay = document.getElementById(id);
    if (overlay && overlay.classList.contains('open')) {
      overlay.classList.remove('open');
      _modalClosed(overlay);
    }
  }

  function closeAllModals() {
    document.querySelectorAll('.modal-overlay.open').forEach((m) => {
      m.classList.remove('open');
      _modalClosed(m);
    });
  }

  // Close modals on overlay click or Escape
  document.addEventListener('click', (e) => {
    if (e.target.classList.contains('modal-overlay')) closeAllModals();
  });
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') closeAllModals();
  });

  // -----------------------------------------------------------
  // Keyboard navigation
  //
  // "/" focuses the page's search box, "r" refreshes the dashboard. Ignored while
  // typing.
  // -----------------------------------------------------------
  function initSidebar() {
    const typing = (el) => el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName));
    document.addEventListener('keydown', (e) => {
      if (e.metaKey || e.ctrlKey || e.altKey || typing(e.target)) return;
      if (document.querySelector('.modal-overlay.open')) return;
      if (e.key === '/') {
        const search = document.querySelector('#catalog-search, #payout-filter');
        if (search) { e.preventDefault(); search.focus(); }
        return;
      }
      if (e.key === 'r' && document.body.dataset.page === 'dashboard') {
        e.preventDefault();
        refreshServices();
      }
    });
  }

  // -----------------------------------------------------------
  // Dashboard
  // -----------------------------------------------------------
  let earningsChart = null;
  let refreshTimer = null;

  let _exchangeRates = { fiat: { USD: 1 }, crypto_usd: {} };
  let _displayCurrency = 'USD';

  // Sort state — persisted across re-renders
  let _sortCol = 'name';
  let _sortAsc = true;

  function detectDefaultCurrency() {
    const locale = navigator.language || 'en-US';
    const map = {
      'en-US': 'USD', 'en-GB': 'GBP', 'en-AU': 'AUD', 'en-CA': 'CAD',
      'de': 'EUR', 'fr': 'EUR', 'es': 'EUR', 'it': 'EUR', 'pt': 'EUR',
      'nl': 'EUR', 'el': 'EUR', 'fi': 'EUR', 'et': 'EUR', 'lv': 'EUR',
      'lt': 'EUR', 'sk': 'EUR', 'sl': 'EUR', 'mt': 'EUR', 'ie': 'EUR',
      'ja': 'JPY', 'ko': 'KRW', 'zh': 'CNY', 'hi': 'INR',
      'pt-BR': 'BRL', 'ru': 'RUB', 'tr': 'TRY', 'pl': 'PLN',
      'cs': 'CZK', 'sv': 'SEK', 'nb': 'NOK', 'nn': 'NOK', 'da': 'DKK',
      'hu': 'HUF', 'ro': 'RON', 'bg': 'BGN', 'hr': 'EUR',
      'th': 'THB', 'id': 'IDR', 'ms': 'MYR', 'vi': 'VND',
      'ar': 'SAR', 'he': 'ILS', 'uk': 'UAH',
    };
    return map[locale] || map[locale.split('-')[0]] || 'USD';
  }

  // Which sources are currently stale, and what that means for what is shown.
  //
  // exchange_rates.py keeps a separate clock per source, each advanced only on
  // that source's own HTTP 200, and publishes crypto_stale / fiat_stale. No
  // caller ever asked. So if CoinGecko stopped responding after one successful
  // fetch, every token balance kept rendering at a price that could be hours or
  // days old, and nothing on screen changed (CashPilot-dfw).
  function staleRateNotice() {
    const cryptoStale = _exchangeRates.crypto_stale === true;
    // Fiat only matters when a conversion actually uses it — a viewer reading in
    // USD is not affected by a stale USD->X table, and warning them would be the
    // kind of noise that teaches people to ignore warnings.
    const fiatStale = _exchangeRates.fiat_stale === true && _displayCurrency !== 'USD';
    if (!cryptoStale && !fiatStale) return '';
    if (cryptoStale && fiatStale) return t('app.rates.stale_both', { currency: _displayCurrency });
    return cryptoStale ? t('app.rates.stale_crypto') : t('app.rates.stale_fiat', { currency: _displayCurrency });
  }

  function renderStaleRateNotice() {
    const note = document.getElementById('rates-stale-note');
    if (!note) return;
    const message = staleRateNotice();
    note.textContent = message;
    note.style.display = message ? '' : 'none';
  }

  let _ratesLoaded = false;

  async function loadExchangeRates() {
    try {
      _exchangeRates = await api('/api/exchange-rates');
      _ratesLoaded = true;
    } catch (err) {
      console.warn('Could not refresh exchange rates, keeping previous values:', err);
    }
    renderStaleRateNotice();
  }

  // Approval can finish while the initial Settings summary is still in flight.
  // Invalidate that read before awaiting either rates or the new summary.
  let topbarEarningsRevision = 0;
  async function loadTopbarEarnings() {
    const revision = ++topbarEarningsRevision;
    setTextContent('topbar-total', '—');
    try {
      if (!_ratesLoaded) await loadExchangeRates();
      if (revision !== topbarEarningsRevision) return;
      const data = await api('/api/earnings/summary', { cache: 'no-store' });
      if (revision === topbarEarningsRevision && data?.has_readings !== false && Number.isFinite(data?.total)) {
        setTextContent('topbar-total', formatCurrency(data.total));
      }
    } catch (err) {
      console.warn('Could not refresh topbar earnings:', err);
    }
  }

  async function loadDashboard() {
    await loadExchangeRates();
    await Promise.all([
      loadDashboardStats(),
      loadServicesTable(),
      loadEarningsChart('7'),
      loadPayoutQueue(),
      loadMoneyWaiting(),
      loadDailyRewards(),
      loadUsagePanel(),
      loadStarPrompt(),
    ]);

    // Auto-refresh every hour
    if (refreshTimer) clearInterval(refreshTimer);
    refreshTimer = setInterval(() => {
      loadDashboardStats();
      loadPayoutQueue();
      loadUsagePanel();
      refreshAccountLinks();
    }, 3600000);
  }

  // Resource use per server (/api/usage): hourly lines for one server's total,
  // or for one of its containers. A missing reading is null and draws a gap,
  // never a drop to 0: a host-network container has no traffic counters, and
  // a worker that was offline sent nothing.
  const USAGE_DASH = '—';
  // Where a worker that lost Docker finds the cause and the lasting fix (main.DOCKER_LOST_DOC).
  const DOCKER_LOST_DOC = 'https://geiserx.github.io/CashPilot/faq/#worker-lost-docker';
  const usageState = { days: '7', worker: null, container: '', step: 3600 };
  const usageCharts = {};

  function usageRate(v) {
    if (v === null || v === undefined) return USAGE_DASH;
    return `${fmtBytes(v) || USAGE_DASH}/s`;
  }

  function usageCpu(v) {
    return v === null || v === undefined ? USAGE_DASH : `${Number(v).toFixed(1)}%`;
  }

  function usageMem(mb) {
    if (mb === null || mb === undefined) return USAGE_DASH;
    return mb >= 1024 ? `${(mb / 1024).toFixed(2)} GB` : `${Math.round(mb)} MB`;
  }

  function usageLastIndex(values) {
    for (let i = values.length - 1; i >= 0; i -= 1) {
      if (values[i] !== null && values[i] !== undefined) return i;
    }
    return -1;
  }

  function usageLast(values) {
    const i = usageLastIndex(values);
    return i < 0 ? null : values[i];
  }

  function usagePeak(values) {
    let peak = null;
    for (const v of values) if (v !== null && v !== undefined && (peak === null || v > peak)) peak = v;
    return peak;
  }

  // The chart's data from the API payload. Pure, so scripts/usage_panel_check.mjs
  // can pin that a null reading stays null (a gap) all the way to Chart.js.
  function usageModel(data) {
    const s = (data && data.series) || {};
    const hours = (data && data.hours) || [];
    const pick = (k) => hours.map((_, i) => {
      const v = (s[k] || [])[i];
      return v === null || v === undefined ? null : Number(v);
    });
    return {
      hours,
      cpu: pick('cpu_percent'),
      mem: pick('memory_mb'),
      rx: pick('rx_rate'),
      tx: pick('tx_rate'),
      rxBytes: pick('rx_bytes'),
      txBytes: pick('tx_bytes'),
      partial: hours.map((_, i) => !!(s.traffic_partial || [])[i]),
      cpuPartial: hours.map((_, i) => !!(s.cpu_partial || [])[i]),
      memPartial: hours.map((_, i) => !!(s.memory_partial || [])[i]),
    };
  }

  function usageHourTitle(epoch, step) {
    const d = new Date(epoch * 1000);
    const start = d.toLocaleString(undefined, { weekday: 'short', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
    if (!step || step <= 3600) return start;
    const end = new Date((epoch + step) * 1000).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
    return t('app.usage.hour_range', { start, end });
  }

  // A weekday at each local midnight on 7 days, a date each week on 30. The
  // charts are small, so a tick label must stay a few characters wide.
  function usageTick(epoch, days) {
    const d = new Date(epoch * 1000);
    const prev = new Date((epoch - (Number(days) > 7 ? 6 * 3600 : 3600)) * 1000);
    if (d.getDate() === prev.getDate()) return '';
    if (Number(days) > 7) {
      const dayIndex = Math.floor((epoch - d.getTimezoneOffset() * 60) / 86400);
      if (dayIndex % 7 !== 0) return '';
      // The month only on the first tick in it: "Oct 1", "8", "15".
      return d.getDate() <= 7 ? d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' }) : String(d.getDate());
    }
    return d.toLocaleDateString(undefined, { weekday: 'short' });
  }

  // A vertical hairline at the hovered hour, across the plot.
  const usageCrosshair = {
    id: 'usageCrosshair',
    afterDatasetsDraw(chart) {
      const active = chart.tooltip && chart.tooltip.getActiveElements();
      if (!active || !active.length) return;
      const x = active[0].element.x;
      const { top, bottom } = chart.chartArea;
      const c = chart.ctx;
      c.save();
      c.strokeStyle = getComputedStyle(document.documentElement).getPropertyValue('--text-muted').trim();
      c.lineWidth = 1;
      c.beginPath();
      c.moveTo(x, top);
      c.lineTo(x, bottom);
      c.stroke();
      c.restore();
    },
  };

  function usageChart(id, datasets, yFormat, tooltipLabel) {
    const canvas = document.getElementById(id);
    if (!canvas || typeof Chart === 'undefined') return null;
    const cs = getComputedStyle(document.documentElement);
    const tok = (n) => cs.getPropertyValue(n).trim();
    const fontMono = tok('--font-mono');
    // A point with no neighbour on either side would be invisible with no
    // marker, so only those get a dot.
    const isolated = (ctx) => {
      const d = ctx.dataset.data;
      const i = ctx.dataIndex;
      const has = (j) => d[j] !== null && d[j] !== undefined;
      return has(i) && !has(i - 1) && !has(i + 1) ? 2 : 0;
    };
    return new Chart(canvas, {
      type: 'line',
      data: {
        labels: [],
        datasets: datasets.map(ds => ({
          label: ds.label,
          data: [],
          borderColor: tok(ds.color),
          backgroundColor: tok(ds.color),
          borderWidth: 2,
          pointRadius: isolated,
          pointHoverRadius: 4,
          pointHoverBorderColor: tok('--bg-card'),
          pointHoverBorderWidth: 2,
          spanGaps: false,
          tension: 0,
        })),
      },
      plugins: [usageCrosshair],
      options: {
        responsive: true,
        maintainAspectRatio: false,
        animation: false,
        // A day label sits centred on its midnight tick, and the last one can
        // fall near the right edge, where 'inner' align does not reach because
        // the last tick has no label. Room for half of "Dec 1" keeps it whole.
        layout: { padding: { right: 20 } },
        interaction: { mode: 'index', intersect: false },
        plugins: {
          legend: { display: false },
          tooltip: {
            backgroundColor: tok('--bg-secondary'),
            titleColor: tok('--text-primary'),
            bodyColor: tok('--text-secondary'),
            borderColor: tok('--border-color'),
            borderWidth: 1,
            padding: 10,
            callbacks: {
              title: (items) => (items.length ? usageHourTitle(Number(items[0].label), usageState.step) : ''),
              label: tooltipLabel,
            },
          },
        },
        scales: {
          x: {
            grid: { display: false },
            border: { color: tok('--border-color') },
            ticks: {
              color: tok('--text-muted'),
              font: { size: 12, family: fontMono },
              autoSkip: false,
              maxRotation: 0,
              align: 'inner',
              callback: function (value) { return usageTick(Number(this.getLabelForValue(value)), usageState.days); },
            },
          },
          y: {
            beginAtZero: true,
            grid: { color: tok('--border-color') },
            border: { display: false },
            ticks: { color: tok('--text-muted'), maxTicksLimit: 4, font: { size: 12, family: fontMono }, callback: yFormat },
          },
        },
      },
    });
  }

  function usageSetChart(key, labels, columns) {
    const chart = usageCharts[key];
    if (!chart) return;
    chart.data.labels = labels;
    columns.forEach((values, i) => { chart.data.datasets[i].data = values; });
    chart.update();
  }

  function usageFillPickers(data) {
    const serverSel = document.getElementById('usage-server');
    const containerSel = document.getElementById('usage-container');
    if (!serverSel || !containerSel) return null;
    const servers = data.servers || [];
    serverSel.innerHTML = servers.map(sv => `<option value="${escapeHtml(String(sv.worker_id))}">${escapeHtml(sv.name)}${sv.status === 'online' ? '' : escapeHtml(t('app.offline_suffix'))}</option>`).join('');
    serverSel.value = data.worker_id === null || data.worker_id === undefined ? '' : String(data.worker_id);
    const server = servers.find(sv => sv.worker_id === data.worker_id) || { containers: [], name: '' };
    containerSel.innerHTML = `<option value="">${escapeHtml(t('app.usage.all_containers'))}</option>` + server.containers.map(c =>
      `<option value="${escapeHtml(c.name)}">${escapeHtml(c.name === `cashpilot-${c.slug}` ? c.service : `${c.service} \u00b7 ${c.name}`)}</option>`).join('');
    containerSel.value = data.container || '';
    if (!serverSel.dataset.bound) {
      serverSel.dataset.bound = '1';
      serverSel.addEventListener('change', () => { usageState.worker = serverSel.value; usageState.container = ''; loadUsagePanel(); });
      containerSel.addEventListener('change', () => { usageState.container = containerSel.value; loadUsagePanel(); });
    }
    return server;
  }

  function usageFoot(data, server) {
    if (data.container) {
      const c = server.containers.find(x => x.name === data.container);
      if (!c || !c.no_counters) return '';
      return c.not_running ? t('app.usage.not_running_one') : t('app.usage.host_network_one');
    }
    const host = server.containers.filter(c => c.no_counters && !c.not_running).map(c => c.service);
    const down = server.containers.filter(c => c.no_counters && c.not_running).map(c => c.service);
    const parts = [t('app.usage.sum_note')];
    if (host.length) {
      const names = [...new Set(host)];
      parts.push(t('app.usage.host_network_some', { names: names.join(', '), n: names.length }));
    }
    if (down.length) parts.push(t('app.usage.not_running_some', { names: [...new Set(down)].join(', ') }));
    return parts.join(' ');
  }

  function renderUsage(data) {
    const charts = document.getElementById('usage-charts');
    const empty = document.getElementById('usage-empty');
    const foot = document.getElementById('usage-foot');
    const server = usageFillPickers(data);
    const hasData = server && server.containers.length > 0;
    if (charts) charts.hidden = !hasData;
    if (empty) {
      empty.hidden = !!hasData;
      empty.innerHTML = hasData ? '' : `<div class="block-empty">${t('app.usage.empty')}</div>`;
    }
    if (!hasData) { if (foot) foot.textContent = ''; return; }
    if (foot) foot.textContent = usageFoot(data, server);

    const m = usageModel(data);
    if (!usageCharts.cpu) {
      // A container whose stats read failed is missing from the sum: a floor.
      const geq = (flags, i) => (usageCharts.net._cpModel[flags][i] ? '\u2265 ' : '');
      usageCharts.cpu = usageChart('usage-cpu', [{ label: t('app.usage.cpu'), color: '--series-1' }], (v) => `${v}%`,
        (ctx) => `${t('app.usage.cpu')} ${geq('cpuPartial', ctx.dataIndex)}${usageCpu(ctx.parsed.y)}`);
      usageCharts.mem = usageChart('usage-mem', [{ label: t('app.usage.memory'), color: '--series-1' }], (v) => usageMem(v),
        (ctx) => `${t('app.usage.memory')} ${geq('memPartial', ctx.dataIndex)}${usageMem(ctx.parsed.y)}`);
      usageCharts.net = usageChart('usage-net', [{ label: t('app.usage.down'), color: '--series-1' }, { label: t('app.usage.up'), color: '--series-2' }],
        (v) => usageRate(v), (ctx) => {
          const cur = usageCharts.net._cpModel;
          const i = ctx.dataIndex;
          const bytes = ctx.datasetIndex === 0 ? cur.rxBytes[i] : cur.txBytes[i];
          const floor = cur.partial[i] ? '\u2265 ' : '';
          const moved = bytes === null ? '' : `, ${fmtBytes(bytes)}`;
          return `${ctx.dataset.label} ${floor}${usageRate(ctx.parsed.y)}${moved}`;
        });
    }
    if (usageCharts.net) usageCharts.net._cpModel = m;
    usageLastData = data;
    const labels = m.hours.map(String);
    usageSetChart('cpu', labels, [m.cpu]);
    usageSetChart('mem', labels, [m.mem]);
    usageSetChart('net', labels, [m.rx, m.tx]);

    const who = data.container || server.name;
    const describe = (id, title, values, fmt) => {
      const el = document.getElementById(id);
      if (el) el.setAttribute('aria-label', t('app.usage.describe', { title, who, days: data.days, now: fmt(usageLast(values)), peak: fmt(usagePeak(values)) }));
    };
    describe('usage-cpu', t('app.usage.cpu'), m.cpu, usageCpu);
    describe('usage-mem', t('app.usage.memory'), m.mem, usageMem);
    const net = document.getElementById('usage-net');
    if (net) {
      net.setAttribute('aria-label', t('app.usage.describe_net', { who, days: data.days, down: usageRate(usageLast(m.rx)), downPeak: usageRate(usagePeak(m.rx)), up: usageRate(usageLast(m.tx)), upPeak: usageRate(usagePeak(m.tx)) }));
    }
    const now = (id, text) => { const el = document.getElementById(id); if (el) el.textContent = text; };
    // The value and its "at least" mark come from the same point.
    const latest = (values, flags, fmt) => {
      const i = usageLastIndex(values);
      return i < 0 ? fmt(null) : `${flags[i] ? '\u2265 ' : ''}${fmt(values[i])}`;
    };
    now('usage-cpu-now', latest(m.cpu, m.cpuPartial, usageCpu));
    now('usage-mem-now', latest(m.mem, m.memPartial, usageMem));
    now('usage-rx-now', latest(m.rx, m.partial, usageRate));
    now('usage-tx-now', latest(m.tx, m.partial, usageRate));
  }

  // Each load gets a number; a response that arrives after a newer request
  // started is dropped, so a slow old answer cannot overwrite a newer one.
  let usageLoadSeq = 0;
  let usageLastData = null;

  // The charts read their colours from the theme once, when built, so a theme
  // switch rebuilds them from the last payload.
  new MutationObserver(() => {
    if (usageCharts.cpu) {
      for (const key of Object.keys(usageCharts)) {
        if (usageCharts[key]) usageCharts[key].destroy();
        delete usageCharts[key];
      }
      if (usageLastData) renderUsage(usageLastData);
    }
    if (earningsChart) {
      const canvas = earningsChart.canvas;
      const labels = earningsChart.data.labels;
      const values = earningsChart.data.datasets[0].data;
      earningsChart.destroy();
      earningsChart = null;
      renderEarningsChart(canvas, labels, values);
    }
  }).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

  function setUsageDays(days) {
    usageState.days = String(days);
    document.querySelectorAll('.usage-period-btn').forEach(btn => {
      btn.classList.toggle('active', btn.dataset.days === usageState.days);
    });
    loadUsagePanel();
  }

  async function loadUsagePanel() {
    const section = document.getElementById('usage-charts');
    if (!section) return;
    const seq = ++usageLoadSeq;
    const meta = document.getElementById('usage-meta');
    try {
      await _waitForChart();
      const q = new URLSearchParams({ days: usageState.days });
      if (usageState.worker) q.set('worker_id', usageState.worker);
      if (usageState.container) q.set('container', usageState.container);
      const data = await api(`/api/usage?${q}`);
      if (seq !== usageLoadSeq) return;
      usageState.worker = data.worker_id === null || data.worker_id === undefined ? null : String(data.worker_id);
      usageState.container = data.container || '';
      usageState.step = data.step || 3600;
      renderUsage(data);
      if (meta) meta.textContent = '';
    } catch (err) {
      if (seq !== usageLoadSeq) return;
      console.warn('Could not load resource use, keeping the previous graphs:', err);
      if (meta) meta.textContent = t('app.usage.refresh_failed');
      const empty = document.getElementById('usage-empty');
      if (empty && !usageCharts.cpu) {
        empty.hidden = false;
        empty.innerHTML = `<div class="block-empty block-error"><span>${err && err.message ? t('app.usage.load_failed_detail', { error: escapeHtml(err.message) }) : t('app.usage.load_failed')}</span></div>`;
      }
    }
  }

  // Payouts awaiting an answer.
  //
  // The backend has detected these for a while and had nowhere to ask: a
  // balance drop was recorded as a PROBABLE payout, and without an answer it
  // never counts toward lifetime earnings. So a real payout quietly looked like
  // a loss, which is the opposite of what the feature is for.
  let _pendingPayouts = [];
  async function loadPayoutQueue() {
    const card = document.getElementById('payout-queue-card');
    const list = document.getElementById('payout-queue-list');
    if (!card || !list) return;

    let pending;
    try {
      pending = (await api('/api/earnings/payouts')).probable || [];
    } catch (err) {
      // Unknown is not "nothing pending". Leave whatever is on screen rather
      // than hiding a question the user still owes an answer to.
      console.warn('Could not load pending payouts:', err);
      _attentionCount.payoutsUnknown = true;
      updateAttentionSummary(null, null);
      return;
    }

    _pendingPayouts = pending;
    _attentionCount.payoutsUnknown = false;
    _attentionCount.payouts = pending.length;
    updateAttentionSummary(null, null);
    if (!pending.length) {
      card.style.display = 'none';
      list.innerHTML = '';
      return;
    }

    card.style.display = '';
    list.innerHTML = pending.map(p => `
        <div class="payout-queue-item attn-row attn-ask" data-payout-id="${escapeHtml(String(p.id))}">
          <span class="attn-tag">${t('app.payq.tag')}</span>
          <span class="attn-what payout-queue-platform">${escapeHtml(p.platform || '')}</span>
          <span class="attn-why payout-queue-detail">${payoutQueueDetail(p)}</span>
          <span class="attn-actions payout-queue-actions">
            ${_canWrite ? `
            <button class="btn btn-primary btn-sm" data-action="confirmPayout" data-a1="${escapeHtml(String(p.id))}" data-a2="${escapeHtml(p.platform || '')}">${t('app.payq.yes')}</button>
            <button class="btn btn-ghost btn-sm" data-action="rejectPayout" data-a1="${escapeHtml(String(p.id))}" data-a2="${escapeHtml(p.platform || '')}">${t('app.payq.no')}</button>
            ` : `<span class="muted">${t('app.payq.writer_needed')}</span>`}
          </span>
        </div>
      `
    ).join('');
  }

  function payoutQueueDetail(p) {
    // The NATIVE amount leads, because it is what the provider actually paid
    // and it is what the user will see on the provider's own page when they
    // go to check. Everywhere else on the dashboard the display currency is
    // the right answer; here it is a converted approximation of a specific
    // real transaction, so it is shown second and marked as approximate.
    // A browser check caught this: a 24.90 USD payout rendered as "£18.55",
    // which is not a figure the user can match against anything.
    const nativeCurrency = p.currency || 'USD';
    const native = `${formatAmount(p.amount, nativeCurrency)} ${nativeCurrency}`;
    // Compare CURRENCY CODES, not the formatted strings. formatCurrency
    // returns "$24.90" via Intl while `native` is "24.90 USD", so a string
    // comparison finds them different for a USD payout on a USD dashboard
    // and renders "24.90 USD (≈ $24.90)" — the duplication this is meant to
    // suppress. The codes are the thing that actually decides whether a
    // conversion happened.
    const approx = effectiveDisplayCurrency(nativeCurrency) !== nativeCurrency
      ? ` <span class="muted">(≈ ${escapeHtml(formatCurrency(p.amount, nativeCurrency))})</span>`
      : '';
    return p.detected_at ? t('app.payq.dropped_on', { amount: escapeHtml(native), approx, day: escapeHtml(String(p.detected_at).slice(0, 10)) }) : t('app.payq.dropped', { amount: escapeHtml(native), approx });
  }

  function refreshPayoutQueueCurrency() {
    // Update the amount beside each question without replacing its buttons.
    for (const payout of _pendingPayouts) {
      const id = CSS.escape(String(payout.id));
      const detail = document.querySelector(`#payout-queue-list [data-payout-id="${id}"] .payout-queue-detail`);
      if (detail) detail.innerHTML = payoutQueueDetail(payout);
    }
  }

  // Money waiting (/api/obligations, docs/reminders.md): deadlines before a
  // provider writes off earnings, and balances ready to cash out. Catalog text
  // only goes through escapeHtml. Credential expiry is not repeated here: Needs
  // attention already shows it with its Renew button, and the push covers the
  // rest. A failed check reads "Could not check", never an all-clear.
  const OBLIGATION_TAGS = { claim: t('app.obl.tag.claim'), withdraw: t('app.obl.tag.withdraw'), 'keep-active': t('app.obl.tag.keep_active') };

  function obligationDate(iso) {
    // A due date is a calendar day, so it is drawn as that day, not shifted
    // by the viewer's offset from UTC.
    const d = new Date(`${iso}T00:00:00Z`);
    return d.toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC' });
  }

  // A fixed date is due the day before it (app/obligations.py safe_day): the
  // provider states no hour. On the date itself it may already be closed.
  function obligationCloses(item) {
    if (!item.closes) return '';
    return item.stage === 'closing' ? t('app.obl.closing') : t('app.obl.closes', { date: obligationDate(item.closes) });
  }

  function obligationWhen(item) {
    // On its last day the safe day is behind it: "1 day ago" would read as
    // missed, so the closing line (obligationCloses) says it all.
    if (!item.due || item.stage === 'closing') return '';
    const by = item.censored ? t('app.obl.by_or_earlier', { date: obligationDate(item.due) }) : t('app.obl.by', { date: obligationDate(item.due) });
    const n = item.days_left;
    if (n < 0) return t('app.obl.days_ago', { by, n: -n });
    if (n === 0) return t('app.obl.today', { by });
    return t('app.obl.days_left', { by, n });
  }

  // The rules link names what kind of rule and on which site, so nobody has to
  // click to learn what it opens: "Claim rules on help.example.com, checked 24 Nov 2026".
  const OBLIGATION_RULES = {
    claim: host => t('app.obl.rules.claim', { host }),
    withdraw: host => t('app.obl.rules.withdraw', { host }),
    'keep-active': host => t('app.obl.rules.keep_active', { host }),
  };

  // Which links to a provider a card may show. A provider with a referral link
  // (referral.code and signup_url) is in one of three states that never mix,
  // decided by the server from one snapshot per read (svc.in_use, app/main.py
  // _eligibility):
  //   false (not in use): its referral signup link only;
  //   true (in use):      its account links only (cashout.dashboard_url,
  //                       daily_reward.url, device_link.url, support_url, a
  //                       reminder's page), and no signup button;
  //   null (unknown, an input could not be read, or a field missing): no
  //                       provider link at all.
  // A provider without a referral link shows both. Every provider link renders
  // through signupLink() or accountLink(); tests/test_referral_render_matrix.py
  // renders every surface in both states and checks the links. Items the server
  // builds only for services in use, with their links already checked there
  // (reminders, claims, the bell, the payout dialog), pass svc = null.
  function hasReferral(svc) {
    return !!(svc && svc.referral && svc.referral.code && svc.referral.signup_url);
  }

  // A link from a catalog or an answer opens a web page, or it is left out.
  function webLink(url) {
    const text = String(url || '').trim();
    return /^https?:\/\/[^\/\s]/i.test(text) ? text : '';
  }

  function signupLink(svc) {
    if (!svc) return '';
    if (hasReferral(svc)) return svc.in_use === false ? webLink(svc.referral.signup_url) : '';
    return webLink((svc.referral && svc.referral.signup_url) || svc.website);
  }

  function accountLink(svc, url) {
    return hasReferral(svc) && svc.in_use !== true ? '' : webLink(url);
  }

  // A deploy can make the service in use: then its signup buttons on screen go
  // (every one carries data-signup="<slug>"). The server decides, not the
  // deploy: a node whose catalog names account_fields (MystNodes) is in use only
  // once its account sign-in is saved, and keeps the signup until then. The
  // deploy answer carries that decision (in_use, read after the deploy), so the
  // signup goes in the same step as the device link draws: true or null (unknown)
  // drops it, only false keeps it.
  function dropSignupLinks(slug, inUse) {
    if (inUse === false) return;
    document.querySelectorAll(`[data-signup="${CSS.escape(String(slug))}"]`).forEach(el => el.remove());
  }

  // Every citation (a catalog *.source or mining.dev_fee_source: the page a
  // fact is taken from) renders here and nowhere else, as a plain text link,
  // never as a primary button. scripts/referral_text_lint.py checks both.
  function citationLink(url, labelHtml, kind) {
    const cls = { rules: 'mw-rules', terms: 'claim-terms' }[kind] || 'citation-link';
    const href = webLink(url);
    if (!href) return labelHtml;
    return `<a class="${cls}" data-citation href="${escapeHtml(href)}" target="_blank" rel="noopener noreferrer">${labelHtml}</a>`;
  }

  function obligationRulesLink(item) {
    if (!item.source) return '';
    let host = '';
    try { host = new URL(item.source).hostname; } catch (_) { return ''; }
    const label = (OBLIGATION_RULES[item.action] || (h => t('app.obl.rules.act', { host: h })))(`<span class="mw-host">${escapeHtml(host)}</span>`);
    const text = item.checked
      ? t('app.obl.rules_checked', { rules: label, date: `<span class="mw-date">${escapeHtml(obligationDate(item.checked))}</span>` })
      : label;
    return citationLink(item.source, `${text}<span aria-hidden="true"> ↗</span><span class="sr-only"> ${t('app.obl.new_tab')}</span>`, 'rules');
  }

  // Every action sits on one line under the row text on a desktop: Open, the
  // answer, "Snooze [1 day] [1 week]" and "Mute [This reminder] [All name]".
  // Only a narrow panel (a phone) moves Snooze and Mute into More, which opens
  // in the flow under the line and covers nothing. The same buttons are drawn
  // twice, once per width; CSS shows one set (.mw-wide / .mw-overflow).
  function obligationRow(item) {
    const cash = item.kind === 'cash-out';
    let tag = OBLIGATION_TAGS[item.action] || t('app.obl.tag.act');
    if (cash) tag = t('app.obl.tag.cash_out');
    if (item.stage === 'overdue') tag = t('app.obl.tag.overdue');
    if (item.stage === 'closing') tag = t('app.obl.tag.closing');
    if (item.stage === 'recheck') tag = t('app.obl.tag.arrived');
    const level = item.stage === 'overdue' || item.stage === 'closing' ? 'fail'
      : (item.days_left != null && item.days_left <= 7) || item.stage === 'recheck' ? 'warn' : 'ask';
    const slug = escapeHtml(item.slug);
    const rule = escapeHtml(item.rule);
    const name = escapeHtml(item.name);
    let what = escapeHtml(item.title);
    if (cash && item.balance != null) {
      const cur = item.currency || 'USD';
      const approx = effectiveDisplayCurrency(cur) !== cur
        ? ` <span class="mw-nb">(≈ ${escapeHtml(formatCurrency(item.balance, cur))})</span>` : '';
      what += `: ${escapeHtml(`${formatAmount(item.balance, cur)} ${cur}`)}${approx}`;
    }
    const when = obligationWhen(item);
    const parts = [`<span class="mw-title">${what}</span>`];
    if (when) parts.push(`<span class="mw-when">${escapeHtml(when)}</span>`);
    if (item.stage === 'recheck') parts.push(`<span class="mw-loss">${t('app.obl.recheck')}</span>`);
    else if (item.stage === 'overdue') parts.push(`<span class="mw-loss">${t('app.obl.overdue')}</span>`);
    const closes = obligationCloses(item);
    if (closes) parts.push(`<span class="mw-loss">${escapeHtml(closes)}</span>`);
    parts.push(`<span class="mw-loss">${escapeHtml(item.loss)}</span>`);
    const meta = [];
    if (item.how) meta.push(`<details class="mw-how"><summary>${t('app.obl.how')}</summary><span class="mw-how-body">${escapeHtml(item.how)}</span></details>`);
    const rules = obligationRulesLink(item);
    if (rules) meta.push(rules);
    if (meta.length) parts.push(`<div class="mw-meta">${meta.join('')}</div>`);

    const bar = [];
    // A reminder exists only for a service in use (docs/reminders.md).
    if (webLink(item.url)) {
      bar.push(`<span class="mw-c-open"><a class="btn btn-primary btn-sm" href="${escapeHtml(accountLink(null, item.url))}" target="_blank" rel="noopener noreferrer">${t('app.obl.open', { name })}</a></span>`);
    }
    if (_canWrite) {
      if (item.can_done) {
        const label = item.stage === 'recheck' ? t('app.obl.arrived') : (cash || item.action === 'withdraw') ? t('app.obl.requested') : t('app.obl.done');
        bar.push(`<span class="mw-c-answer"><button class="btn btn-ghost btn-sm" data-action="obligationDone" data-a1="${slug}" data-a2="${rule}" data-a3="${escapeHtml(item.occurrence)}">${label}</button></span>`);
      }
      const snooze = (days, text, aria) => `<button class="btn btn-ghost btn-sm" data-action="obligationSnooze" data-a1="${slug}" data-a2="${rule}" data-a3="${days}"${aria ? ` aria-label="${aria}"` : ''}>${text}</button>`;
      const mute = (r, text, aria) => `<button class="btn btn-ghost btn-sm" data-action="obligationMute" data-a1="${slug}" data-a2="${r}"${aria ? ` aria-label="${aria}"` : ''}>${text}</button>`;
      const noSnooze = item.stage === 'overdue' ? t('app.obl.too_late') : t('app.obl.too_close');
      if (item.can_snooze) {
        bar.push(`<span class="mw-seg mw-wide" role="group" aria-label="${t('app.obl.snooze')}"><span class="mw-seg-label" aria-hidden="true">${t('app.obl.snooze')}</span>${snooze(1, t('app.obl.snooze_1d'), t('app.obl.snooze_1d_long'))}${snooze(7, t('app.obl.snooze_7d'), t('app.obl.snooze_7d_long'))}</span>`);
      } else {
        bar.push(`<span class="mw-note mw-wide">${noSnooze}</span>`);
      }
      bar.push(`<span class="mw-seg mw-mute mw-wide" role="group" aria-label="${t('app.obl.mute')}" aria-describedby="money-waiting-scope"><span class="mw-seg-label" aria-hidden="true">${t('app.obl.mute')}</span>${mute(rule, t('app.obl.mute_this'), t('app.obl.mute_this_long'))}${mute('*', t('app.obl.mute_all_short', { name }), t('app.obl.mute_all', { name }))}</span>`);
      const menu = item.can_snooze
        ? `${snooze(1, t('app.obl.snooze_day'))}${snooze(7, t('app.obl.snooze_week'))}<hr>`
        : `<span class="mw-menu-hint">${noSnooze}</span>`;
      bar.push(`<details class="mw-overflow"><summary class="btn btn-ghost btn-sm" aria-label="${t('app.obl.more_for', { name })}">${t('app.obl.more')}</summary><div class="mw-menu">${menu}${mute(rule, t('app.obl.mute_this_long'))}${mute('*', t('app.obl.mute_all', { name }))}<span class="mw-menu-hint">${t('app.obl.scope_short')}</span></div></details>`);
    }
    if (bar.length) parts.push(`<div class="mw-bar">${bar.join('')}</div>`);
    return `
      <div class="attn-row attn-${level} mw-row" data-obligation="${slug}:${rule}">
        <span class="attn-tag">${escapeHtml(tag)}</span>
        <span class="attn-what">${name}</span>
        <div class="mw-main">${parts.join('')}</div>
      </div>`;
  }

  // Open and the answer start at the same x on every row, so Done, Snooze and
  // Mute line up: the cells take the width of the widest button in the list.
  function alignObligationCells(list) {
    for (const [cell, prop] of [['.mw-c-open', '--mw-open-w'], ['.mw-c-answer', '--mw-answer-w']]) {
      let widest = 0;
      list.querySelectorAll(`${cell} > .btn`).forEach(b => { widest = Math.max(widest, b.offsetWidth); });
      if (widest) list.style.setProperty(prop, `${widest}px`);
    }
  }

  // Escape closes an open phone menu and gives the focus back to its More.
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    document.querySelectorAll('.mw-overflow[open]').forEach(d => {
      d.open = false;
      const summary = d.querySelector('summary');
      if (summary && d.contains(document.activeElement)) summary.focus();
    });
  });

  // Each panel draws only its newest read: an older read still on its way
  // when a removal re-reads the panel must not draw the links it held.
  const _panelReads = {};
  function _startRead(panel) { return (_panelReads[panel] = (_panelReads[panel] || 0) + 1); }
  function _isLatest(panel, read) { return _panelReads[panel] === read; }

  // After any change to what is in use (a deploy, a save or clear of
  // credentials, a removal, a forget, and the hourly read that sees a new
  // balance or a box's own container), every panel that draws a provider's
  // links reads again at once: the services table, the bell, Money waiting,
  // the daily rewards, and the signups still on screen. The server decides
  // each from one fresh snapshot.
  //
  // `acted`: after a start, stop, restart, deploy or removal. The server already
  // holds what the worker confirmed, so this read shows it. A report the worker
  // made just before the action can still replace that for a minute, so the page
  // reads once more when the next one (every 60 s) has arrived.
  const NEXT_REPORT_MS = 75000;
  let _nextReportTimer = null;
  // `reopens`: the action opens the service window again, which reads it itself.
  function refreshAccountLinks(acted, reopens) {
    if (acted) {
      clearTimeout(_nextReportTimer);
      _nextReportTimer = setTimeout(refreshAccountLinks, NEXT_REPORT_MS);
    }
    return Promise.all([loadServicesTable(), loadCollectorAlerts(), loadMoneyWaiting(), loadDailyRewards(), dropUsedSignups(), reopens ? null : refreshOpenServiceDetail()]);
  }

  function sdLinksHtml(svc) {
    const isDeployed = svc.deployed || false;
    // '' once a referral provider is in use: no signup button then.
    const signupUrl = signupLink(svc);
    const guideUrl = `https://geiserx.github.io/CashPilot/guides/${encodeURIComponent(svc.slug)}/`;
    let html = `
      <a href="${guideUrl}" target="_blank" rel="noopener" class="btn btn-ghost btn-sm">
        ${t('app.wiz.setup_guide')}
      </a>`;
    // A deployed service without a referral link may still need a signup
    // link (for example, MystNodes).
    if (signupUrl) html += `
        <a href="${escapeHtml(signupUrl)}"${hasReferral(svc) ? ` data-signup="${escapeHtml(svc.slug)}"` : ''} target="_blank" rel="noopener" class="btn ${isDeployed ? 'btn-ghost' : 'btn-primary'} btn-sm">
          ${!hasAccount(svc) ? t('app.wiz.visit_name', { name: escapeHtml(svc.name) }) : isDeployed ? t('app.detail.new_sign_up', { name: escapeHtml(svc.name) }) : t('app.detail.sign_up_or_in', { name: escapeHtml(svc.name) })}
        </a>
        ${referralNote(svc)}`;
    return html;
  }

  const _deviceLinkUrls = new Map();

  // The deploy answer leaves the address empty when the server could not tell that
  // the service is in use. A later read that can (svc.in_use) fills it from the
  // catalog's device_link, whose only placeholder is the device id.
  function _reconcileDeviceLink(slug, svc) {
    const inUse = svc ? svc.in_use : null;
    const link = (svc && svc.device_link) || {};
    const box = document.getElementById(`device-link-${escapeHtml(slug)}`);
    if (!box) return;
    const urls = _deviceLinkUrls.get(slug);
    box.querySelectorAll('.device-link-item').forEach(el => {
      const existing = el.querySelector('a[data-device-link], a[href]');
      if (inUse !== true) {
        if (existing) existing.remove();
      } else if (!existing && urls && urls.has(el.dataset.deviceId)) {
        const id = el.dataset.deviceId;
        const rawUrl = urls.get(id) || String(link.url || '').replaceAll(`\${${link.id_env}}`, () => encodeURIComponent(id));
        const href = rawUrl.includes('${') ? '' : accountLink(null, rawUrl);
        if (href) {
          el.insertAdjacentHTML(
            'beforeend',
            `<a href="${escapeHtml(href)}" target="_blank" rel="noopener" class="btn btn-primary btn-sm" data-device-link="1">${t('app.link.open')}</a>`,
          );
        }
      }
    });
  }

  // If a service's detail modal is open when credentials or deployments change
  // (e.g. clearing MystNodes's sign-in), refresh only its eligibility-dependent
  // links and daily-reward card from fresh server state, keeping unsaved form
  // inputs intact. A failed read is unknown and drops both.
  async function refreshOpenServiceDetail() {
    const modal = document.getElementById('service-detail-modal');
    const slug = (_detailSvc && _detailSvc.slug) || _detailSlug;
    if (!modal || !modal.classList.contains('open') || !slug) return;
    const read = _startRead('detail-links');
    let svc = null;
    try { svc = await api(`/api/services/${encodeURIComponent(slug)}`); } catch { svc = null; }
    if (!_isLatest('detail-links', read)) return;
    if (!modal.classList.contains('open') || _detailSlug !== slug) return;
    const fresh = svc || { ...(_detailSvc || { slug }), in_use: null };
    _detailSvc = fresh;
    const links = modal.querySelector('.sd-links');
    if (links) links.innerHTML = sdLinksHtml(fresh);
    _reconcileDeviceLink(slug, fresh);
    await loadDailyRewardCard(fresh);
  }

  // A signup drawn earlier (a setup form, a catalog card, a detail page) stays
  // only while its service is surely not in use. A failed read is unknown, and
  // unknown shows no signup. Also updates cached catalogServices eligibility and
  // redraws catalog actions and setup signup regions in both directions without
  // touching form inputs.
  async function dropUsedSignups() {
    const shown = new Set(Array.from(document.querySelectorAll('[data-signup]')).map(el => el.dataset.signup));
    const setupRegions = Array.from(document.querySelectorAll('[data-setup-signup]'));
    const hasCatalog = Array.isArray(catalogServices) && catalogServices.length > 0;
    if (!shown.size && !setupRegions.length && !hasCatalog && !_catalogPending) return;
    const read = _startRead('signups');
    let list = null;
    try { list = await api('/api/services/available'); } catch { list = null; }
    if (!_isLatest('signups', read)) return;
    const bySlug = new Map((Array.isArray(list) ? list : []).map(s => [s.slug, s]));
    _latestSignupState = bySlug;
    _latestSignupRead = read;
    let catalogChanged = false;
    if (Array.isArray(catalogServices) && catalogServices.length > 0) {
      catalogServices.forEach(s => {
        const fresh = bySlug.get(s.slug);
        const next = fresh ? fresh.in_use : null;
        if (s.in_use !== next) catalogChanged = true;
        s.in_use = next;
        if (!fresh || (s.deployed === fresh.deployed && s.running === fresh.running)) return;
        s.deployed = fresh.deployed;
        s.running = fresh.running;
        catalogChanged = true;
      });
    }
    if (catalogChanged && document.getElementById('catalog-grid')) {
      filterCatalog();
    }
    setupRegions.forEach(region => {
      const slug = region.dataset.setupSignup;
      const prev = _setupServices.get(slug);
      const fresh = bySlug.get(slug);
      const updated = fresh ? { ...(prev || {}), ...fresh } : prev ? { ...prev, in_use: null } : null;
      if (updated) {
        _setupServices.set(slug, updated);
        region.innerHTML = _setupSignupHtml(updated);
      }
      _reconcileDeviceLink(slug, updated);
    });
    shown.forEach(slug => {
      const fresh = bySlug.get(slug);
      if (fresh && !hasReferral(fresh)) return;
      dropSignupLinks(slug, fresh ? fresh.in_use : null);
    });
  }

  async function loadMoneyWaiting() {
    const read = _startRead('money');
    const section = document.getElementById('money-waiting');
    const list = document.getElementById('money-waiting-list');
    const foot = document.getElementById('money-waiting-muted');
    const count = document.getElementById('money-waiting-count');
    if (!section || !list) return;
    let data;
    try {
      data = await api('/api/obligations');
    } catch (err) {
      if (!_isLatest('money', read)) return;
      console.warn('Could not check the reminders:', err);
      section.hidden = false;
      if (count) count.textContent = '';
      list.innerHTML = `<div class="attn-row attn-unknown"><span class="attn-tag">${t('app.obl.unknown_tag')}</span><span class="attn-what">${t('app.obl.money_waiting')}</span><span class="attn-why">${t('app.obl.check_failed')}</span><span class="attn-actions"></span></div>`;
      if (foot) foot.hidden = true;
      return;
    }
    if (!_isLatest('money', read)) return;
    const items = (data.items || []).filter(i => i.kind !== 'credential');
    const muted = data.muted || [];
    list.innerHTML = items.map(obligationRow).join('');
    if (count) count.textContent = items.length ? String(items.length) : '';
    if (foot) {
      foot.hidden = !muted.length;
      foot.innerHTML = muted.length ? t('app.obl.muted_foot', { list: muted.map(m => `${escapeHtml(m.name)}, ${escapeHtml(m.title)}${_canWrite
        ? ` <button class="btn btn-link btn-sm" data-action="obligationUnmute" data-a1="${escapeHtml(m.slug)}" data-a2="${escapeHtml(m.rule)}">${t('app.obl.unmute')}</button>` : ''}`).join(' · ') }) : '';
    }
    // Hidden while there is nothing to do, like the payout card: an empty
    // panel every day teaches people to skip the one day it matters.
    section.hidden = !items.length && !muted.length;
    if (!section.hidden) alignObligationCells(list);
  }

  async function obligationPost(slug, rule, body, done) {
    try {
      await api(`/api/obligations/${encodeURIComponent(slug)}/${encodeURIComponent(rule)}`, { method: 'POST', body });
      toast(done, 'success');
    } catch (err) {
      toast(err.message, 'error');
    }
    // A dated reminder shows in the bell too, and Done here clears it there.
    await Promise.all([loadMoneyWaiting(), loadCollectorAlerts()]);
  }

  async function taxReminderDone() {
    try {
      await api('/api/reminders/tax-export/done', { method: 'POST' });
      toast(t('app.bell.dismissed'), 'success');
    } catch (err) {
      toast(err.message, 'error');
    }
    await loadCollectorAlerts();
  }

  function obligationDone(slug, rule, occurrence) {
    return obligationPost(slug, rule, { action: 'done', occurrence }, t('app.obl.marked_done'));
  }

  function obligationSnooze(slug, rule, days) {
    const n = Number(days);
    return obligationPost(slug, rule, { action: 'snooze', days: n }, n === 1 ? t('app.obl.snoozed_day') : t('app.obl.snoozed_week'));
  }

  function obligationMute(slug, rule) {
    return obligationPost(slug, rule, { action: 'mute' }, t('app.obl.muted'));
  }

  function obligationUnmute(slug, rule) {
    return obligationPost(slug, rule, { action: 'unmute' }, t('app.obl.unmuted'));
  }

  // Daily rewards (/api/claims, docs/daily-rewards.md): a reward the provider
  // gives only to someone who comes and takes it. Most providers' terms allow
  // nothing but their own page, so Claim opens that page in a new tab and the
  // user answers "I claimed it" or "Not today". Only where the terms allow it
  // and CashPilotClub has an adapter does the owner's Claim call the provider.
  // Catalog text and the quoted clause only go through escapeHtml.
  const CLAIM_TAGS = {
    due: ['warn', 'claims.tag.due'],
    done: ['ok', 'claims.tag.done'],
    waiting: ['ask', 'claims.tag.waiting'],
    needs_you: ['fail', 'claims.tag.needs_you'],
    unknown: ['unknown', 'claims.tag.unknown'],
  };
  const CLAIM_RESULTS = ['claimed', 'skipped', 'opened', 'not_due', 'captcha', 'rate_limited', 'auth', 'error', 'turned_off'];

  function claimTime(iso) {
    if (!iso) return '';
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    return d.toLocaleString(undefined, { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
  }

  function claimWindow(item) {
    if (item.window === 'rolling') return t('claims.window.rolling', { n: Number(item.hours) || 24 });
    return item.window === 'month' ? t('claims.window.month') : t('claims.window.day');
  }

  function claimResult(result) {
    return CLAIM_RESULTS.includes(result) ? t(`claims.result.${result}`) : escapeHtml(result || ''); // i18n-keys: claims.result.claimed, claims.result.skipped, claims.result.opened, claims.result.not_due, claims.result.captcha, claims.result.rate_limited, claims.result.auth, claims.result.error, claims.result.turned_off
  }

  function claimAmount(amount, currency) {
    if (amount == null || !currency) return '';
    return `${formatAmount(amount, currency)} ${currency}`;
  }

  // Why CashPilotClub will not claim it by itself: the terms first, with the
  // provider's own words and a link to them, so nobody has to take our word.
  function claimAutoReason(item) {
    const auto = item.auto || {};
    const name = escapeHtml(item.name);
    let text;
    if (auto.offered) text = t('claims.auto.offered', { name });
    else if (auto.reason === 'forbidden') text = t('claims.auto.forbidden', { name });
    else if (auto.reason === 'no_adapter') text = t('claims.auto.no_adapter', { name });
    else if (auto.reason === 'no_credentials') text = t('claims.auto.no_credentials', { name });
    else text = t('claims.auto.unknown', { name });
    const parts = [`<span class="claim-auto-text">${text}</span>`];
    if (auto.clause) parts.push(`<q class="claim-clause">${escapeHtml(auto.clause)}</q>`);
    let host = '';
    try { host = auto.source ? new URL(auto.source).hostname : ''; } catch (_) { host = ''; }
    if (host) {
      const label = auto.checked
        ? t('claims.auto.terms_checked', { host: escapeHtml(host), date: escapeHtml(obligationDate(auto.checked)) })
        : t('claims.auto.terms', { host: escapeHtml(host) });
      parts.push(citationLink(auto.source, label, 'terms'));
    }
    return parts.join(' ');
  }

  // Why auto-claim stopped, in plain words, and what the owner does next.
  // Only the owner can press Resume, so everyone else is told who can.
  function claimPausedText(item) {
    if (!_isOwner) return t('claims.paused.other');
    const name = escapeHtml(item.name);
    const why = (item.auto || {}).paused;
    if (why === 'captcha') return t('claims.paused.captcha', { name });
    if (why === 'auth') return t('claims.paused.auth', { name });
    if (why === 'failures') return t('claims.paused.failures', { name });
    return t('claims.needs_you');
  }

  // "at most once per <window>", for the question asked before auto-claim goes on.
  function claimPer(item) {
    if (item.window === 'rolling') return t('claims.auto.per_rolling', { n: Number(item.hours) || 24 });
    return item.window === 'month' ? t('claims.auto.per_month') : t('claims.auto.per_day');
  }

  function claimResumeButton(slug) {
    return `<button class="btn btn-primary btn-sm" data-action="claimRewardResume" data-a1="${slug}" data-a2="event">${t('claims.resume')}</button>`;
  }

  function claimRow(item) {
    let [level, tagKey] = CLAIM_TAGS[item.state] || CLAIM_TAGS.unknown;
    // "Not today" closes the window too, but nothing was claimed: say so.
    if (item.state === 'done' && item.last && item.last.result === 'skipped') [level, tagKey] = ['ask', 'claims.result.skipped'];
    const tag = t(tagKey); // i18n-keys: claims.tag.due, claims.tag.done, claims.tag.waiting, claims.tag.needs_you, claims.tag.unknown, claims.result.skipped
    const slug = escapeHtml(item.slug);
    const name = escapeHtml(item.name);
    const parts = [`<span class="mw-title">${escapeHtml(item.what)}</span>`];
    const facts = [claimWindow(item)];
    if (item.state === 'due' && item.amount != null) facts.push(t('claims.waiting_amount', { amount: escapeHtml(claimAmount(item.amount, item.currency)) }));
    if (item.next_window_at) facts.push(t('claims.next', { time: escapeHtml(claimTime(item.next_window_at)) }));
    if (item.state === 'unknown') facts.push(t('claims.unknown_why'));
    if (item.auto && item.auto.enabled) facts.push(t('claims.auto.on'));
    parts.push(`<span class="mw-when">${facts.join(' · ')}</span>`);
    if (item.state === 'needs_you') parts.push(`<span class="mw-loss">${claimPausedText(item)}</span>`);
    // An open page already asks "Did you get it?" below; saying "Last: Page opened" too repeats it.
    if (item.last && !(item.opened_at && item.last.result === 'opened')) {
      const amount = claimAmount(item.last.amount, item.last.currency);
      parts.push(`<span class="mw-loss">${t('claims.last', { result: claimResult(item.last.result), time: escapeHtml(claimTime(item.last.at)) })}${amount ? ` · ${escapeHtml(amount)}` : ''}</span>`);
    }
    if (item.opened_at) parts.push(`<span class="mw-loss claim-asked">${t('claims.opened_ask', { time: escapeHtml(claimTime(item.opened_at)) })}</span>`);
    if (item.how) parts.push(`<div class="mw-meta"><details class="mw-how"><summary>${t('app.obl.how')}</summary><span class="mw-how-body">${escapeHtml(item.how)}</span></details></div>`);

    const bar = [];
    const open = item.state !== 'done' && item.state !== 'waiting';
    if (item.manual === 'call' && _isOwner) {
      if (open && item.state !== 'needs_you') {
        bar.push(`<button class="btn btn-primary btn-sm" data-action="claimRewardCall" data-a1="${slug}" data-a2="event">${t('claims.claim')}</button>`);
      }
      if (item.state === 'unknown') {
        bar.push(`<button class="btn btn-ghost btn-sm" data-action="claimRewardCheck" data-a1="${slug}" data-a2="event">${t('claims.check')}</button>`);
      }
      if (item.state === 'needs_you') {
        // The text says to claim on the provider's page first: link it. A
        // plain link, as on the detail: the Claim route would claim in place.
        const why = (item.auto || {}).paused;
        if (webLink(item.url) && (why === 'captcha' || why === 'failures')) {
          bar.push(`<a class="btn btn-ghost btn-sm" href="${escapeHtml(accountLink(null, item.url))}" target="_blank" rel="noopener noreferrer">${t('claims.open', { name })}</a>`);
        }
        bar.push(claimResumeButton(slug));
      }
    } else if (webLink(item.url) && open) {
      // Opened from the click itself: a tab opened after an await is a popup.
      // The claims list holds only services in use (app/routers/claims.py items()).
      bar.push(`<a class="btn btn-primary btn-sm" href="${escapeHtml(accountLink(null, item.url))}" target="_blank" rel="noopener noreferrer" data-action="claimRewardOpen" data-a1="${slug}">${t('claims.open', { name })}</a>`);
    } else if (open && item.claim !== 'dashboard') {
      parts.push(`<span class="mw-loss">${item.claim === 'extension' ? t('claims.in_extension', { name }) : t('claims.in_app', { name })}</span>`);
    }
    if (_canWrite && open && item.manual !== 'call') {
      bar.push(`<button class="btn btn-ghost btn-sm" data-action="claimRewardMark" data-a1="${slug}" data-a2="claimed" data-a3="event">${t('claims.mark_claimed')}</button>`);
      bar.push(`<button class="btn btn-ghost btn-sm" data-action="claimRewardMark" data-a1="${slug}" data-a2="skipped" data-a3="event">${t('claims.mark_skipped')}</button>`);
    }
    if (bar.length) parts.push(`<div class="mw-bar">${bar.join('')}</div>`);
    return `
      <div class="attn-row attn-${level} mw-row claim-row" data-claim="${slug}">
        <span class="attn-tag">${tag}</span>
        <span class="attn-what">${name}</span>
        <div class="mw-main">${parts.join('')}</div>
      </div>`;
  }

  async function loadDailyRewards() {
    const read = _startRead('rewards');
    const section = document.getElementById('daily-rewards');
    const list = document.getElementById('daily-rewards-list');
    const count = document.getElementById('daily-rewards-count');
    if (!section || !list) return;
    let data;
    try {
      data = await api('/api/claims');
    } catch (err) {
      if (!_isLatest('rewards', read)) return;
      console.warn('Could not check the daily rewards:', err);
      section.hidden = false;
      if (count) count.textContent = '';
      list.innerHTML = `<div class="attn-row attn-unknown"><span class="attn-tag">${t('app.obl.unknown_tag')}</span><span class="attn-what">${t('claims.title')}</span><span class="attn-why">${t('claims.check_failed')}</span><span class="attn-actions"></span></div>`;
      return;
    }
    if (!_isLatest('rewards', read)) return;
    const items = data.items || [];
    // Due first, then what needs a person, then the rest.
    const order = { needs_you: 0, due: 1, unknown: 2, waiting: 3, done: 4 };
    items.sort((a, b) => (order[a.state] ?? 5) - (order[b.state] ?? 5));
    list.innerHTML = items.map(claimRow).join('');
    const due = items.filter(i => i.state === 'due' || i.state === 'needs_you').length;
    if (count) count.textContent = due ? String(due) : '';
    // Hidden when no service in use has a reward to claim.
    section.hidden = !items.length;
  }

  // The link opens the provider's page by itself (target=_blank); this only
  // records that it was opened, so the row can ask "Did you get it?".
  async function claimRewardOpen(slug) {
    try {
      await api(`/api/claims/${encodeURIComponent(slug)}/claim`, { method: 'POST' });
    } catch (err) {
      console.warn('Could not record the opened claim page:', err);
    }
    await loadDailyRewards();
  }

  function claimButton(ev) {
    const button = ev && ev.target ? ev.target.closest('button') : null;
    if (button) button.disabled = true;
  }

  async function claimRewardCall(slug, ev) {
    claimButton(ev);
    try {
      const res = await api(`/api/claims/${encodeURIComponent(slug)}/claim`, { method: 'POST' });
      if (res.result === 'claimed') {
        const amount = claimAmount(res.amount, res.currency);
        toast(amount ? t('claims.toast.claimed_amount', { amount }) : t('claims.toast.claimed'), 'success');
      } else if (res.result === 'not_due') {
        toast(t('claims.toast.not_due'), 'info');
      } else {
        toast(t('claims.toast.failed', { result: claimResult(res.result) }), 'error');
      }
    } catch (err) {
      toast(err.message, 'error');
    }
    await Promise.all([loadDailyRewards(), loadMoneyWaiting()]);
  }

  async function claimRewardCheck(slug, ev) {
    claimButton(ev);
    try {
      await api(`/api/claims/${encodeURIComponent(slug)}/check`, { method: 'POST' });
    } catch (err) {
      toast(err.message, 'error');
    }
    await loadDailyRewards();
  }

  async function claimRewardMark(slug, result, ev) {
    // Both answers go quiet at once: a second click must not log a second mark.
    const row = ev && ev.target ? ev.target.closest('.claim-row') : null;
    if (row) row.querySelectorAll('button[data-action="claimRewardMark"]').forEach(b => { b.disabled = true; });
    try {
      await api(`/api/claims/${encodeURIComponent(slug)}/mark`, { method: 'POST', body: { result } });
      toast(result === 'claimed' ? t('claims.toast.marked_claimed') : t('claims.toast.marked_skipped'), 'success');
    } catch (err) {
      toast(err.message, 'error');
    }
    await Promise.all([loadDailyRewards(), loadMoneyWaiting()]);
  }

  // The owner presses Resume after claiming by hand or fixing the login.
  async function claimRewardResume(slug, ev) {
    claimButton(ev);
    try {
      const row = await api(`/api/claims/${encodeURIComponent(slug)}/resume`, { method: 'POST' });
      // A wait the provider asked for still holds after Resume: name the time.
      const at = row && row.auto && row.auto.next_attempt_at;
      toast(at ? t('claims.auto.next_try', { time: escapeHtml(claimTime(at)) }) : t('claims.toast.resumed'), 'success');
    } catch (err) {
      toast(err.message, 'error');
    }
    await claimRefresh(slug);
  }

  // The auto-claim switch on the service detail. On asks once, in place;
  // off needs no question. The box stays off until the owner says yes.
  async function claimRewardAuto(slug, ev) {
    const box = ev && ev.target ? ev.target.closest('input') : null;
    if (!box) return;
    const on = box.checked;
    const item = (_dailyReward && _dailyReward.item.slug === slug) ? _dailyReward.item : { name: slug, window: 'day' };
    box.disabled = true;
    if (on) {
      box.checked = false;
      const yes = await inlineConfirm(box.closest('.claim-switch') || box, {
        title: t('claims.auto.confirm_title', { name: item.name }),
        text: t('claims.auto.confirm', { name: item.name, window: claimPer(item) }),
        ok: t('claims.auto.confirm_ok'),
      });
      if (!yes) {
        box.disabled = false;
        return;
      }
    }
    try {
      await api(`/api/claims/${encodeURIComponent(slug)}/auto`, { method: 'PUT', body: { enabled: on } });
      toast(on ? t('claims.toast.auto_on') : t('claims.toast.auto_off'), 'success');
    } catch (err) {
      toast(err.message, 'error');
    }
    await claimRefresh(slug);
  }

  async function claimRefresh(slug) {
    const jobs = [loadDailyRewards()];
    if (_dailyReward && _dailyReward.svc.slug === slug) jobs.push(loadDailyRewardCard(_dailyReward.svc));
    await Promise.all(jobs);
  }

  // The switch (owner only). The reason it is or is not offered goes under it.
  function claimAutoSwitch(item) {
    const auto = item.auto || {};
    if (!_isOwner) return '';
    return `<label class="claim-switch"><input type="checkbox" data-action="claimRewardAuto" data-a1="${escapeHtml(item.slug)}" data-a2="event"${auto.enabled ? ' checked' : ''}${auto.offered || auto.enabled ? '' : ' disabled'}> ${t('claims.auto.switch')}</label>`;
  }

  // What auto-claim does now: the next try, or why it stopped.
  // next_attempt_at is already the later of the next try and a provider's wait.
  function claimAutoState(item) {
    const auto = item.auto || {};
    if (!auto.enabled) return '';
    if (!_isOwner) return `<p class="claim-auto-state">${t('claims.auto.on')}</p>`;
    if (auto.paused) return `<p class="claim-auto-state">${claimPausedText(item)}</p><p>${claimResumeButton(escapeHtml(item.slug))}</p>`;
    const at = auto.next_attempt_at ? new Date(auto.next_attempt_at) : null;
    const soon = !at || Number.isNaN(at.getTime()) || at.getTime() <= Date.now();
    return `<p class="claim-auto-state">${soon ? t('claims.auto.next_soon') : t('claims.auto.next_try', { time: escapeHtml(claimTime(auto.next_attempt_at)) })}</p>`;
  }

  // The service detail: what the reward is, how to claim it, why
  // CashPilotClub will or will not claim it by itself, the auto-claim
  // switch, and the claim log.
  // Shown for any service the catalog lists a reward for, in use or not; the
  // link to the provider's reward page only once it is in use (accountLink).
  let _dailyReward = null;
  // Each load's number: a load that a later one overtook draws nothing.
  let _dailyRewardLoad = 0;
  async function loadDailyRewardCard(svc) {
    const card = document.getElementById('daily-reward-card');
    const body = document.getElementById('daily-reward-body');
    const reward = svc && svc.daily_reward;
    if (!card || !body || !reward || reward.exists !== true) return;
    const load = ++_dailyRewardLoad;
    const item = {
      slug: svc.slug, name: svc.name, what: reward.what || '', how: reward.how || '',
      window: reward.window, hours: reward.hours, claim: reward.claim, url: accountLink(svc, reward.url),
      // Without a live row (not in use here) "allowed" still needs the saved
      // login before CashPilotClub can claim; never fall through to "unclear".
      auto: { verdict: (reward.auto_claim || {}).verdict,
        reason: (reward.auto_claim || {}).verdict === 'allowed' ? 'no_credentials' : (reward.auto_claim || {}).verdict,
        clause: (reward.auto_claim || {}).clause, source: (reward.auto_claim || {}).source,
        checked: (reward.auto_claim || {}).checked },
    };
    // Each read on its own: a failed one says so, and never hides the other.
    const [listed, log] = await Promise.allSettled([
      api('/api/claims'),
      api(`/api/claims/${encodeURIComponent(svc.slug)}/log?limit=10`),
    ]);
    // Another service's detail opened meanwhile, or this one loaded again.
    if (load !== _dailyRewardLoad || document.getElementById('daily-reward-body') !== body) return;
    const failed = res => `<p class="text-fail">${t('app.load_failed', { error: escapeHtml((res.reason && res.reason.message) || res.reason) })}</p>`;
    if (listed.status === 'fulfilled') {
      const live = ((listed.value && listed.value.items) || []).find(i => i.slug === svc.slug);
      if (live) Object.assign(item, { auto: live.auto, state: live.state });
    } else {
      console.warn('Could not load the daily rewards:', listed.reason);
    }
    let entries = [];
    if (log.status === 'fulfilled') entries = (log.value && log.value.entries) || [];
    else console.warn('Could not load the claim log:', log.reason);
    const rows = entries.map(e => {
      const amount = claimAmount(e.amount, e.currency);
      const by = t(`claims.trigger.${['auto', 'user', 'system'].includes(e.trigger) ? e.trigger : 'manual'}`); // i18n-keys: claims.trigger.manual, claims.trigger.auto, claims.trigger.user, claims.trigger.system
      return `<tr><td>${escapeHtml(claimTime(e.at))}</td><td>${by}</td><td>${claimResult(e.result)}</td><td>${escapeHtml(amount)}</td></tr>`;
    }).join('');
    body.innerHTML = `
      <p class="claim-what">${escapeHtml(item.what)} <span class="mw-nb">(${claimWindow(item)})</span></p>
      ${item.how ? `<p class="claim-how">${escapeHtml(item.how)}</p>` : ''}
      ${item.url ? `<p><a class="btn btn-ghost btn-sm" href="${escapeHtml(accountLink(svc, item.url))}" target="_blank" rel="noopener noreferrer">${t('claims.open', { name: escapeHtml(item.name) })}</a></p>` : ''}
      ${listed.status === 'fulfilled'
        ? `${claimAutoSwitch(item)}
      <p class="claim-auto">${claimAutoReason(item)}</p>
      ${claimAutoState(item)}`
        // Unknown, not off: the catalog alone cannot say whether auto-claim is on.
        : failed(listed)}
      <h5 class="sd-h claim-log-h">${t('claims.log.title')}</h5>
      ${log.status !== 'fulfilled' ? failed(log) : rows
        ? `<table class="claim-log"><thead><tr><th>${t('claims.log.time')}</th><th>${t('claims.log.by')}</th><th>${t('claims.log.result')}</th><th>${t('claims.log.amount')}</th></tr></thead><tbody>${rows}</tbody></table>`
        : `<p class="empty-state-text">${t('claims.log.empty')}</p>`}`;
    _dailyReward = { svc, item };
    card.style.display = '';
  }

  // How far off is the next payout for this one service.
  //
  // Three separate questions that used to be one number which went DOWN when
  // the user got paid: what is sitting there now, what has this service earned
  // in total, and when can it be cashed out. The backend already answers all
  // three and states its own uncertainty precisely — "not enough history yet"
  // and "this is not earning" are different problems with different fixes — so
  // this renders that sentence rather than inventing a cheerier one.
  async function loadPayoutProgress() {
    const card = document.getElementById('payout-progress-card');
    const body = document.getElementById('payout-progress-body');
    if (!card || !body) return;
    const slug = card.dataset.slug;
    if (!slug) return;

    let data;
    try {
      data = await api(`/api/services/${encodeURIComponent(slug)}/payout-progress`);
    } catch (err) {
      // Leave the card hidden rather than showing a fabricated zero.
      console.warn('Could not load payout progress:', err);
      return;
    }

    const projection = data.projection || {};
    const balance = Number(data.current_balance || 0);

    // The endpoint reports what is LEFT, not the target, so the target is
    // derived. A service with no documented minimum omits `remaining`
    // entirely — checked against payouts.project() rather than assumed — and
    // that absence is what suppresses the bar. "No documented minimum" is not
    // "0% of the way there", and a bar stuck at zero would say the wrong thing
    // far more loudly than no bar at all.
    let bar = '';
    const remaining = projection.remaining;
    if (typeof remaining === 'number') {
      // The headline is pooled. Only one account can reach a cash-out minimum.
      const progressBalance = data.projection_balance ?? balance;
      const threshold = progressBalance + remaining;
      const pct = threshold > 0 ? Math.max(0, Math.min(100, (progressBalance / threshold) * 100)) : 100;
      const minimumLabel = (data.min_amount_exclusive ? '> ' : '') + formatAmount(threshold, data.balance_currency || card.dataset.currency);
      bar = `
        <div class="payout-progress-track" role="img"
             aria-label="${escapeHtml(t('app.progress.bar_aria', { pct: pct.toFixed(0), min: minimumLabel }))}">
          <div class="payout-progress-fill" style="width:${pct.toFixed(1)}%;"></div>
        </div>`;
    }

    // Everything in this card shares ONE unit, and it is the unit the balance is
    // actually recorded in — deliberately not the dashboard's display currency.
    // A browser check caught why: the balance rendered as "£3.73" directly above
    // "to the 20 minimum", so the two halves of a single comparison were in
    // different units and the progress bar agreed with neither.
    //
    // It used to be the CASHOUT currency from the catalog, which is right only
    // while the collector reports that same unit. Storj records USD and declares
    // its minimum in STORJ, so a $3.50 balance rendered as "3.50 STORJ" and
    // counted down to a threshold in tokens. The endpoint now converts the
    // minimum into the balance's unit and states what that unit is.
    const unit = data.balance_currency || card.dataset.currency || '';
    const money = value => (unit ? `${formatAmount(value, unit)} ${unit}` : formatCurrency(value));

    const paid = data.confirmed_payout_count || 0;

    // Nothing read and nothing ever paid out: there is no progress to show.
    //
    // The card used to appear anyway, asserting a definite 0.00 lifetime and a
    // 0%-of-minimum bar for a service CashPilot had never once looked at. It
    // already got "Balance now" right (`balance_known`), which made the two
    // fabricated figures beside it read as corroborated.
    //
    // Confirmed payouts alone are worth showing, so this hides the card only
    // when BOTH are absent. Same defect filed three times: CashPilot-3oa
    // (the API), -s2b (the lifetime figure), -jkd (the card and bar).
    // The record form stays reachable even with nothing collected: a cash-out
    // made before CashPilot was installed is exactly the one to enter.
    // null, not [], when the list could not be read: an empty list would invite
    // the user to record again a cash-out that is already there.
    const confirmed = await api(`/api/earnings/payouts?platform=${encodeURIComponent(slug)}`)
      .then(r => r.confirmed || [])
      .catch(err => { console.warn('Could not load cash-outs', err); return null; });
    card.style.display = '';
    const payoutRows = (confirmed || []).map(p => `
        <li class="payout-row">
          <span class="num">${escapeHtml(String(p.detected_at || '').slice(0, 10))} · ${escapeHtml(formatAmount(p.amount, p.currency))} ${escapeHtml(p.currency || '')}${p.method ? ` · ${escapeHtml(p.method)}` : ''}</span>
          ${_canWrite ? `<button type="button" class="btn btn-ghost btn-sm" data-remove-payout="${escapeHtml(String(p.id))}" title="${t('app.cashout.remove_tip')}">${t('app.cashout.remove')}</button>` : ''}
        </li>`).join('');
    const payoutList = confirmed === null
      ? `<p class="form-hint text-warn">${t('app.cashout.load_failed')}</p>`
      : (payoutRows ? `<ul class="payout-list">${payoutRows}</ul>` : '');
    const recordCurrency = data.record_currency;
    const recordForm = (_canWrite ? `
      <details class="payout-record">
        <summary>${t('app.cashout.record')}</summary>
        <form id="record-payout-form" class="payout-record-form">
          <input class="form-input form-input-price" name="amount" type="number" step="any" min="0" required placeholder="${unit && !recordCurrency ? escapeHtml(t('app.cashout.amount_unit', { unit })) : t('app.cashout.amount')}">
          ${recordCurrency ? `<input class="form-input" name="currency" type="text" maxlength="12" value="${escapeHtml(recordCurrency)}" aria-label="${escapeHtml(t('payouts.income.currency'))}" required>` : ''}
          <input class="form-input" name="method" type="text" maxlength="40" placeholder="${t('app.cashout.method')}">
          <input class="form-input" name="date" type="date">
          <button type="submit" class="btn btn-primary btn-sm">${t('app.save')}</button>
        </form>
        <p class="form-hint">${t('app.cashout.hint')}</p>
      </details>` : '') + payoutList;
    if (!data.balance_known && !paid) {
      body.innerHTML = recordForm;
      wirePayoutForm(card, slug);
      return;
    }
    body.innerHTML = `
      <div class="detail-grid">
        <div class="detail-item">
          <div class="detail-label">${t('app.progress.balance_now')}</div>
          <div class="detail-value">${data.balance_known ? escapeHtml(money(balance)) : `<span class="muted">${t('app.progress.not_collected')}</span>`}</div>
        </div>
        ${data.lifetime_earned == null ? '' : `<div class="detail-item">
          <div class="detail-label">${t('app.progress.earned_total')}</div>
          <div class="detail-value">${escapeHtml(money(data.lifetime_earned))}</div>
          ${paid ? `<div class="detail-sub">${t('app.progress.includes_paid', { n: paid })}</div>` : ''}
        </div>`}
      </div>
      ${bar}
      <p class="sd-note">${escapeHtml(projection.summary || '')}</p>
      ${recordForm}
    `;
    wirePayoutForm(card, slug);
  }

  function wirePayoutForm(card, slug) {
    const form = card.querySelector('#record-payout-form');
    if (form) {
      form.addEventListener('submit', async (ev) => {
        ev.preventDefault();
        const fd = new FormData(form);
        try {
          const out = await api('/api/earnings/payouts', {
            method: 'POST',
            body: {
              platform: slug,
              amount: Number(fd.get('amount')),
              currency: fd.get('currency') || null,
              method: String(fd.get('method') || ''),
              date: fd.get('date') || null,
            },
          });
          toast(out.priced === false ? t('app.cashout.recorded_unpriced') : t('app.cashout.recorded'), 'success');
          await Promise.all([loadPayoutProgress(), loadDashboardStats(), loadServicesTable()]);
        } catch (err) {
          toast(err.message || t('app.cashout.record_failed'), 'error');
        }
      });
    }
    card.querySelectorAll('[data-remove-payout]').forEach(btn => {
      btn.addEventListener('click', async () => {
        if (!await askConfirm({ text: t('app.cashout.remove_confirm'), ok: t('app.cashout.remove'), danger: true })) return;
        try {
          await api(`/api/earnings/payouts/${encodeURIComponent(btn.dataset.removePayout)}`, { method: 'DELETE' });
          await Promise.all([loadPayoutProgress(), loadDashboardStats(), loadServicesTable()]);
        } catch (err) {
          toast(err.message || t('app.cashout.remove_failed'), 'error');
        }
      });
    });
  }

  // What running this service actually does with the machine and connection.
  //
  // Two questions the deploy step never asked: whether strangers route traffic
  // through the user's IP under their name, and whether the container can be
  // kept off the home LAN. Both are answered by the backend already, and both
  // are things a person deserves to know BEFORE they click deploy rather than
  // after an ISP letter.
  //
  // "Nobody has documented this" is rendered as loudly as a known risk,
  // because unknown is not safe — that distinction is the whole design of
  // app/lan_isolation.py and dropping it here would undo it.
  //
  // Fills every risk card on the page: the detail modal has one, and the setup
  // wizard has one per selected service.
  async function loadDeployRisk() {
    await Promise.all(Array.from(document.querySelectorAll('.deploy-risk-card[data-slug]'), fillDeployRisk));
  }

  async function fillDeployRisk(card) {
    const body = card.querySelector('.deploy-risk-body');
    const slug = card.dataset.slug;
    if (!body || !slug) return;
    // Without a Docker image, CashPilot runs nothing: only the miner fee applies.
    const noImage = 'noImage' in card.dataset;

    let risk;
    try {
      risk = await api(`/api/services/${encodeURIComponent(slug)}/deploy-risk`);
    } catch (err) {
      console.warn('Could not load deploy risk:', err);
      if (noImage) return;
      body.innerHTML = `
        <div class="deploy-risk-block deploy-risk-unknown">
          <div class="deploy-risk-headline">${escapeHtml(t('app.risk.unavailable'))}</div>
        </div>`;
      card.style.display = '';
      return;
    }

    const attribution = noImage ? null : risk.attribution;
    const isolation = (!noImage && risk.isolation) || {};
    const mining = risk.mining;
    if (!attribution && !isolation.summary && !mining) { card.style.display = 'none'; return; }

    let html = '';
    if (attribution) {
      // documented === false means nobody checked, which is a different claim
      // from "no risk" and is styled to say so rather than to reassure.
      const tone = attribution.documented ? 'deploy-risk-known' : 'deploy-risk-unknown';
      html += `
        <div class="deploy-risk-block ${tone}">
          <div class="deploy-risk-headline">${escapeHtml(attribution.headline || '')}</div>
          <div class="deploy-risk-body-text">${escapeHtml(attribution.body || '')}</div>
          ${attribution.lateral_note ? `<div class="deploy-risk-body-text">${escapeHtml(attribution.lateral_note)}</div>` : ''}
          ${attribution.source ? `<div class="deploy-risk-source">${t('app.risk.source', { source: escapeHtml(attribution.source) })}</div>` : ''}
        </div>`;
    }
    if (isolation.summary) {
      html += `
        <div class="deploy-risk-block deploy-risk-info">
          <div class="deploy-risk-headline">${t('app.risk.lan')}</div>
          <div class="deploy-risk-body-text">${escapeHtml(isolation.summary)}</div>
        </div>`;
    }
    if (mining) {
      html += `
        <div class="deploy-risk-block deploy-risk-info">
          <div class="deploy-risk-headline">${t('app.risk.miner_fee', { pct: escapeHtml(String(mining.dev_fee_percent)) })}</div>
          ${mining.pool_fee_note ? `<div class="deploy-risk-body-text">${escapeHtml(mining.pool_fee_note)}</div>` : ''}
          <div class="deploy-risk-body-text">${mining.payout_model === 'internal'
            ? t('app.risk.pool_internal')
            : t('app.risk.pool_external')}</div>
          ${mining.dev_fee_source ? `<div class="deploy-risk-source">${citationLink(mining.dev_fee_source, t('app.risk.fee_source'))}</div>` : ''}
        </div>`;
    }
    card.style.display = '';
    body.innerHTML = html;
  }

  async function confirmPayout(payoutId, platform) {
    try {
      const res = await api(`/api/earnings/payouts/${encodeURIComponent(payoutId)}/confirm`, { method: 'POST' });
      toast(platform ? t('app.payq.confirmed', { platform }) : t('app.payq.confirmed_generic'), 'success');
      showStarPrompt(Boolean(res && res.star_prompt));
      // A confirmed cash-out can also change a discontinued service's remaining balance.
      await Promise.all([loadPayoutQueue(), loadDashboardStats(), loadCollectorAlerts(), loadServicesTable()]);
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  // The one-time star note (app/routers/star_prompt.py). The first payout
  // someone confirms arms it; the link or the cross ends it for the install.
  // It is only on the Dashboard, and only for people who can confirm payouts.
  // Each reverse-proxy prefix can serve a different installation.
  const starPromptKey = 'cp-star-pending:' + (globalThis.CP_BASE || '');

  function showStarPrompt(show) {
    const note = document.getElementById('star-note');
    if (note) note.hidden = !show;
  }

  async function loadStarPrompt() {
    if (!_canWrite || !document.getElementById('star-note')) return;
    let pending;
    try { pending = localStorage.getItem(starPromptKey); } catch { /* storage blocked */ }
    if (pending === 'clicked' || pending === 'dismissed') return starPromptDone(pending);
    try {
      if ((await api('/api/star-prompt')).show) showStarPrompt(true);
    } catch (err) {
      // Keep the current state. A payout may have been confirmed during the request.
    }
  }

  async function starPromptDone(action) {
    // A late response from the initial load must not bring the note back.
    showStarPrompt(false);
    document.getElementById('star-note')?.remove();
    // Save before sending so closing the page mid-request also retries on the next load.
    try { localStorage.setItem(starPromptKey, action); } catch { /* still send the answer */ }
    let reply;
    try {
      reply = await api('/api/star-prompt', { method: 'POST', body: { action } });
    } catch (err) {
      console.warn('Could not save the star note state:', err);
      return;
    }
    if (reply?.show === false) {
      try {
        if (localStorage.getItem(starPromptKey) === action) localStorage.removeItem(starPromptKey);
      } catch { /* storage blocked */ }
    }
  }

  async function rejectPayout(payoutId, platform) {
    // Rejection DELETES the row, and there is no undo, so it asks first.
    if (!await askConfirm({ text: t('app.payq.reject_confirm', { platform: platform || '' }), danger: true })) return;
    try {
      await api(`/api/earnings/payouts/${encodeURIComponent(payoutId)}/reject`, { method: 'POST' });
      toast(t('app.payq.rejected'), 'success');
      await Promise.all([loadPayoutQueue(), loadCollectorAlerts()]);
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  // ---- Share card (app/static/js/share_card.js) ----------------------------
  // A sample fleet by default, with no amount. The user's own only when they
  // pick them, and then as a rounded range of a real reading or as
  // percentages, never an exact amount or a name.
  // The PNG is drawn here and saved by the user: nothing is sent anywhere.
  let _shareLogo = null;
  let _shareReal = null;
  // Each render takes the next number, and closing the modal takes one too. A
  // render whose number is no longer current writes nothing after an await, so
  // a slow older render never draws over the mode the user picked since.
  let _shareGen = 0;
  let _shareDone = null;
  let _shareOpener = null;

  function _shareUsd(amount, currency) {
    const v = Number(amount);
    if (!Number.isFinite(v)) return null;
    const cur = String(currency || 'USD').toUpperCase();
    if (cur === 'USD') return v;
    const crypto = _exchangeRates.crypto_usd && _exchangeRates.crypto_usd[cur];
    if (crypto) return v * crypto;
    const fiat = _exchangeRates.fiat && _exchangeRates.fiat[cur];
    return fiat ? v / fiat : null;
  }

  async function _shareRealData() {
    const [summary, deployed, fleet] = await Promise.all([
      api('/api/earnings/summary'),
      api('/api/services/deployed'),
      api('/api/fleet/summary'),
    ]);
    const rows = Array.isArray(deployed) ? deployed : [];
    const byCategory = {};
    rows.forEach((row) => {
      if (!row || !row.balance_known || !(Number(row.balance) > 0)) return;
      const usd = _shareUsd(row.balance, row.currency);
      if (usd == null || !(usd > 0)) return;
      const cat = row.category || 'other';
      byCategory[cat] = (byCategory[cat] || 0) + usd;
    });
    // Before the first reading there is no month to show, not a month of $0.
    return {
      monthUsd: summary && summary.has_readings ? Number(summary.month) || 0 : null,
      // A discontinued service keeps its row for the notice, but it earns nothing.
      earners: rows.filter((row) => row && !row.discontinued).length,
      boxes: Number(fleet && fleet.total_workers) || 0,
      byCategory,
    };
  }

  function _shareText() {
    const lang = document.documentElement.lang || 'en';
    const money = new Intl.NumberFormat(lang, { style: 'currency', currency: 'USD', maximumFractionDigits: 0 });
    const pct = new Intl.NumberFormat(lang, { style: 'percent', maximumFractionDigits: 0 });
    return {
      headline: t('dashboard.share.card.headline'),
      month: t('dashboard.share.card.month'),
      fleet: (earners, boxes) => t('dashboard.share.card.fleet', { earners, boxes }),
      sample: t('dashboard.share.card.sample'),
      tagline: t('dashboard.share.card.tagline'),
      category: (c) => (c === 'other' ? t('dashboard.share.card.other') : categoryLabel(c, true)),
      money: (usd) => money.format(usd),
      percent: (n) => pct.format(n / 100),
    };
  }

  // The logo and the web fonts get 3 s at most. The fonts come from Google
  // Fonts, and on a box that blocks it the wait would last the network timeout,
  // with Download off all that time; the card draws in the fallback font instead.
  function _shareWait(promise) {
    return Promise.race([promise, new Promise((resolve) => setTimeout(resolve, 3000))]);
  }

  // Draw the picked mode. Resolves true when this render drew the card.
  async function _shareDraw(gen) {
    const canvas = document.getElementById('share-canvas');
    const card = window.CPShareCard;
    const picked = document.querySelector('input[name="share-mode"]:checked');
    let mode = picked ? picked.value : 'sample';
    const error = document.getElementById('share-error');
    if (error) error.hidden = true;
    const unread = document.getElementById('share-no-reading');
    if (unread) unread.hidden = true;
    if (!canvas || !card) return false;
    if (mode !== 'sample') {
      try {
        const real = _shareReal || await _shareRealData();
        if (gen !== _shareGen) return false;
        _shareReal = real;
      } catch (err) {
        if (gen !== _shareGen) return false;
        // Never a half-real card: the sample, and the reason.
        mode = 'sample';
        if (error) error.hidden = false;
      }
    }
    if (!_shareLogo) {
      const logo = new Image();
      logo.src = (globalThis.CP_BASE || '') + '/static/favicon.svg';
      try {
        const decoded = await _shareWait(logo.decode().then(() => true));
        _shareLogo = decoded ? logo : null;
      } catch (err) { _shareLogo = null; }
    }
    if (document.fonts && document.fonts.ready) await _shareWait(document.fonts.ready);
    if (gen !== _shareGen) return false;
    if (unread) unread.hidden = !(mode === 'range' && _shareReal && _shareReal.monthUsd == null);
    card.draw(canvas.getContext('2d'), card.model(mode, _shareReal), _shareText(), _shareLogo);
    return true;
  }

  // Download stays off until the current render has drawn, so it never saves
  // a blank or an outdated canvas.
  function renderShareCard() {
    _shareGen += 1;
    const gen = _shareGen;
    const download = document.getElementById('share-download');
    const canvas = document.getElementById('share-canvas');
    const failure = document.getElementById('share-render-error');
    if (canvas) canvas.hidden = true;
    if (download) download.disabled = true;
    if (failure) failure.hidden = true;
    _shareDone = _shareDraw(gen)
      .catch(() => false)
      .then((drawn) => {
        if (gen !== _shareGen) return false;
        if (download) download.disabled = !drawn;
        if (canvas) canvas.hidden = !drawn;
        if (failure) failure.hidden = drawn;
        return drawn;
      });
    return _shareDone;
  }

  function openShareCard() {
    // Every open starts on the sample: real numbers are picked each time.
    const sample = document.querySelector('input[name="share-mode"][value="sample"]');
    if (sample) sample.checked = true;
    _shareReal = null;
    _shareOpener = document.activeElement;
    const overlay = document.getElementById('share-modal');
    if (overlay) overlay.inert = false;
    // Hide any previous personal preview before the dialog becomes visible.
    renderShareCard();
    openModal('share-modal');
    // Focus moves into the dialog: the picked mode, where the choice is made.
    const first = document.querySelector('input[name="share-mode"]:checked');
    if (first && first.focus) first.focus();
  }

  // Closed by any route (the X, Escape, a click outside): drop a render in
  // flight, take the controls out of the tab order, give focus back.
  function _shareClosed() {
    _shareGen += 1;
    _shareDone = null;
    const overlay = document.getElementById('share-modal');
    if (overlay) overlay.inert = true;
    const opener = _shareOpener;
    _shareOpener = null;
    if (opener && opener.focus && document.contains(opener)) opener.focus();
  }

  // Tab and Shift+Tab stay inside the open dialog.
  function _shareTrapTab(event) {
    if (event.key !== 'Tab') return;
    const overlay = document.getElementById('share-modal');
    if (!overlay || !overlay.classList.contains('open')) return;
    const items = Array.from(overlay.querySelectorAll('button, input, [tabindex]:not([tabindex="-1"])'))
      .filter((n) => !n.disabled && n.offsetParent !== null);
    if (!items.length) return;
    const firstItem = items[0];
    const lastItem = items[items.length - 1];
    const inside = overlay.contains(document.activeElement);
    if (event.shiftKey && (!inside || document.activeElement === firstItem)) {
      event.preventDefault();
      lastItem.focus();
    } else if (!event.shiftKey && (!inside || document.activeElement === lastItem)) {
      event.preventDefault();
      firstItem.focus();
    }
  }

  async function downloadShareCard() {
    const canvas = document.getElementById('share-canvas');
    if (!canvas) return;
    const gen = _shareGen;
    if (!_shareDone || !(await _shareDone) || gen !== _shareGen) return;
    canvas.toBlob((blob) => {
      if (!blob) return;
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = 'cashpilotclub-card.png';
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    }, 'image/png');
  }

  document.addEventListener('change', (event) => {
    const el = event.target;
    if (el && el.name === 'share-mode') renderShareCard();
  });
  document.addEventListener('cp-modal-closed', (event) => {
    if (event.target && event.target.id === 'share-modal') _shareClosed();
  });
  document.addEventListener('keydown', _shareTrapTab);

  async function loadDashboardStats() {
    try {
      const data = await api('/api/earnings/summary');
      const totalBonus = data.total_bonus || 0;
      const displayTotal = totalBonus > 0 ? (data.total_adjusted || 0) : (data.total || 0);
      // "Nothing has been read yet" and "we read it and it was zero" are
      // different facts, and only one of them is a measurement. Rendering both
      // as $0.00 told a brand-new user their balance was zero before anything
      // had ever looked, and said exactly the same thing on an install whose
      // collection had silently stopped.
      const money = value => (data.has_readings === false ? '\u2014' : formatCurrency(value));
      setTextContent('total-earnings', money(displayTotal));
      setTextContent('today-earnings', money(data.today || 0));
      setTextContent('month-earnings', money(data.month || 0));
      // `|| 0` would render "could not be counted" as "nothing is running".
      // The endpoint sends null when the count could not be taken
      // (CashPilot-45k).
      setTextContent('active-services', data.active_services == null ? '\u2014' : data.active_services);

      for (const id of ['no-readings-note', 'today-no-readings-note', 'month-no-readings-note']) {
        const note = document.getElementById(id);
        if (note) note.style.display = data.has_readings === false ? '' : 'none';
      }

      // A balance keeps its last reading, so a collection that stopped still
      // shows a full total. Say when it was read, and warn once it is old.
      const ageNote = document.getElementById('total-age-note');
      if (ageNote) {
        const age = data.has_readings === false ? null : readingAge(data.latest_reading);
        if (age) {
          ageNote.textContent = age.stale
            ? t('app.stats.reading_old', { days: age.days })
            : t('app.stats.as_of', { date: age.date });
          ageNote.title = t('app.claim.as_of', { date: age.date });
          ageNote.classList.toggle('stat-note-warn', age.stale);
          ageNote.style.display = '';
        } else {
          ageNote.style.display = 'none';
        }
      }

      // Show promo offset footnote under total
      const bonusNote = document.getElementById('total-bonus-note');
      if (bonusNote) {
        if (totalBonus > 0) {
          bonusNote.textContent = t('app.stats.promo', { amount: `\u2212${formatCurrency(totalBonus)}` });
          bonusNote.style.display = '';
        } else {
          bonusNote.style.display = 'none';
        }
      }

      const allTime = document.getElementById('all-time-note');
      if (allTime) {
        const unpriced = data.unpriced_payouts || 0;
        const unpricedNote = unpriced > 0 ? t('app.stats.unpriced', { n: unpriced }) : '';
        if (data.paid_out === null) {
          allTime.textContent = t('app.stats.all_time_unread');
          allTime.style.display = '';
        } else if ((data.paid_out || 0) > 0 || unpriced > 0) {
          allTime.textContent = t('app.stats.all_time', { earned: formatCurrency(data.earned_all_time || 0), paid: formatCurrency(data.paid_out), unpriced: unpricedNote });
          allTime.style.display = '';
        } else {
          allTime.style.display = 'none';
        }
      }

      // Update topbar
      setTextContent('topbar-total', money(displayTotal));

      // Change indicators. With no readings, today_change is 0.0 against a
      // yesterday that was never measured: show no comparison, not "+0.0%".
      if (data.today_change !== undefined) {
        setChangeIndicator('today-change', data.has_readings === false ? null : data.today_change);
      }
      if (data.month_change !== undefined) {
        setChangeIndicator('month-change', data.month_change);
      }
    } catch (err) {
      // Keep whatever was already displayed — a transient fetch failure
      // must not look like the dashboard's earnings dropped to zero.
      toast(err.message || t('app.stats.refresh_failed'), 'error');
    }
  }

  // Readings are dated by UTC day (database.upsert_earnings), so their age is
  // whole days from today's UTC date. Two days or more is stale: a collector
  // that runs reads every service at least daily. null for a date it cannot read.
  const STALE_READING_DAYS = 2;
  function readingAge(date, now = Date.now()) {
    const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(String(date || ''));
    if (!m) return null;
    const day = Date.UTC(+m[1], +m[2] - 1, +m[3]);
    const today = new Date(now);
    const days = Math.max(0, Math.round((Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), today.getUTCDate()) - day) / 86400000));
    return {
      days,
      stale: days >= STALE_READING_DAYS,
      date: new Date(day).toLocaleDateString(undefined, { timeZone: 'UTC' }),
    };
  }

  // The cashout terms to judge a row's payout by. The breakdown's block is the
  // only one carrying min_amount_comparable and eligible, both worked out
  // against the balance's own unit; the deployed list carries the catalog's raw
  // block, which has neither. Reading the deployed one is what left every
  // Payout cell at "--" and made the Payout sort a no-op.
  function cashoutFor(svc, bk) {
    return (bk && bk.cashout) || svc.cashout || {};
  }

  function sortServices(services, breakdownMap) {
    const statusOrder = { running: 0, external: 1, restarting: 2, paused: 3, stopped: 4, exited: 5, error: 6, missing: 7 };
    services.sort((a, b) => {
      let va, vb;
      switch (_sortCol) {
        case 'name':
          va = (a.name || '').toLowerCase();
          vb = (b.name || '').toLowerCase();
          return _sortAsc ? va.localeCompare(vb) : vb.localeCompare(va);
        case 'status': {
          const sa = (a.container_status || 'stopped').toLowerCase();
          const sb = (b.container_status || 'stopped').toLowerCase();
          va = statusOrder[sa] ?? 99;
          vb = statusOrder[sb] ?? 99;
          break;
        }
        case 'health':
          va = a.health_score ?? -1;
          vb = b.health_score ?? -1;
          break;
        case 'balance': {
          const ba = breakdownMap[a.slug];
          const bb = breakdownMap[b.slug];
          va = (ba && ba.signup_bonus) ? (ba.balance_adjusted ?? ba.balance) : ((ba && ba.balance) || a.balance || 0);
          vb = (bb && bb.signup_bonus) ? (bb.balance_adjusted ?? bb.balance) : ((bb && bb.balance) || b.balance || 0);
          break;
        }
        case 'change': {
          const ba = breakdownMap[a.slug];
          const bb = breakdownMap[b.slug];
          va = ba ? ba.delta : 0;
          vb = bb ? bb.delta : 0;
          break;
        }
        case 'cpu':
          va = parseFloat(a.cpu) || 0;
          vb = parseFloat(b.cpu) || 0;
          break;
        case 'memory':
          va = parseFloat(a.memory) || 0;
          vb = parseFloat(b.memory) || 0;
          break;
        // Both sort UNKNOWN last in either direction rather than as zero.
        // `parseFloat(x) || 0` — the idiom used above — would rank a host whose
        // free space could not be read as the fullest disk on the fleet, which
        // is the same "absent read as a definite value" this codebase keeps
        // having to undo.
        case 'disk':
          va = sortableFreeBytes(a);
          vb = sortableFreeBytes(b);
          break;
        case 'gpu':
          va = sortableGpu(a);
          vb = sortableGpu(b);
          break;
        case 'payout': {
          const coA = cashoutFor(a, breakdownMap[a.slug]);
          const coB = cashoutFor(b, breakdownMap[b.slug]);
          const balA = coA.projection_balance ?? breakdownMap[a.slug]?.balance ?? a.balance ?? 0;
          const balB = coB.projection_balance ?? breakdownMap[b.slug]?.balance ?? b.balance ?? 0;
          // Sorting by "closest to payout" needs the same like-for-like ratio;
          // otherwise a USD balance over a token minimum sorts nonsensically.
          va = coA.min_amount_comparable > 0 ? (balA / coA.min_amount_comparable) : -1;
          vb = coB.min_amount_comparable > 0 ? (balB / coB.min_amount_comparable) : -1;
          break;
        }
        default:
          va = 0; vb = 0;
      }
      if (_sortCol !== 'name') {
        // Unknown sinks in BOTH directions. A sentinel number cannot do this:
        // -Infinity sorts last descending but FIRST ascending, which would put
        // every host whose free space could not be read at the top of "least
        // free space" -- stating a failed reading as the worst case.
        const aU = va === SORT_UNKNOWN;
        const bU = vb === SORT_UNKNOWN;
        if (aU || bU) return aU && bU ? 0 : (aU ? 1 : -1);
        return _sortAsc ? va - vb : vb - va;
      }
      return 0;
    });
  }

  // worker_id -> {disk, gpu} for the Disk and GPU columns, or null when the
  // worker list could not be read at all.
  let _hostResources = null;

  // Sort keys. Unknown must not collapse into a number that sorts like a real
  // reading, so both return this sentinel, which the comparator keeps at the
  // bottom regardless of direction.
  const SORT_UNKNOWN = Symbol('unknown');

  function sortableFreeBytes(svc) {
    const hosts = hostsFor(svc);
    if (!hosts) return SORT_UNKNOWN;
    const free = hosts
      .filter(h => h.disk && typeof h.disk.free_bytes === 'number')
      .map(h => h.disk.free_bytes);
    return free.length ? Math.min(...free) : SORT_UNKNOWN;
  }

  // Ranked has-one > known-none > unknown, matching what the cell says.
  function sortableGpu(svc) {
    const hosts = hostsFor(svc);
    if (!hosts) return SORT_UNKNOWN;
    if (hosts.some(h => h.gpu && h.gpu.available === true)) return 2;
    if (hosts.every(h => h.gpu && h.gpu.available === false)) return 1;
    return SORT_UNKNOWN;
  }

  function buildHostResourceMap(workers) {
    if (!Array.isArray(workers)) return null;
    const map = {};
    for (const w of workers) {
      const info = w.system_info || {};
      map[String(w.id)] = {
        name: w.name || 'worker',
        online: w.status === 'online',
        // The Android client does not collect either of these. Telling its
        // owner their worker "may predate the feature" would send them to
        // upgrade something that was never going to report it -- verified
        // against the live fleet, where the phone reports neither.
        android: info.device_type === 'android' || String(info.os || '').trim().toLowerCase() === 'android',
        disk: info.disk || null,
        gpu: info.gpu || null,
      };
    }
    return map;
  }

  function fmtBytes(n) {
    if (typeof n !== 'number' || !isFinite(n) || n < 0) return null;
    const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
    let i = 0;
    let v = n;
    while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
    return `${v >= 10 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
  }

  // The hosts a service actually runs on. A service can span several workers,
  // and the columns must describe THOSE hosts rather than the fleet.
  function hostsFor(svc) {
    if (!_hostResources) return null;
    // `instance_details`, NOT `instances` — the latter is a COUNT, and
    // `for...of` over a number throws, which would have taken the whole table
    // down rather than degrading one column. Checked against app/main.py:1229
    // instead of assumed from the name.
    const ids = new Set();
    for (const inst of (Array.isArray(svc.instance_details) ? svc.instance_details : [])) {
      if (inst && inst.worker_id != null) ids.add(String(inst.worker_id));
    }
    if (svc.worker_id != null) ids.add(String(svc.worker_id));
    const hosts = [...ids].map(id => _hostResources[id]).filter(Boolean);
    return hosts.length ? hosts : null;
  }

  const UNKNOWN_CELL = (why) => `<span class="muted" title="${escapeHtml(why)}">&mdash;</span>`;

  // Free space on the host filesystem, NOT the service's own volume.
  //
  // Storj is paid for what it stores, so free space is earning capacity — a
  // node that quietly fills up stops growing. The column is labelled "Host
  // disk" because those are two different numbers and showing one under the
  // other's name would be worse than showing neither.
  function diskCell(svc) {
    return diskCellForHosts(hostsFor(svc));
  }

  // One instance's own host, so a sub-row is exact rather than an aggregate.
  function hostForWorker(workerId) {
    if (!_hostResources || workerId == null) return null;
    const h = _hostResources[String(workerId)];
    return h ? [h] : null;
  }

  function diskCellForHosts(hosts) {
    if (!_hostResources) return UNKNOWN_CELL(t('app.host.no_list'));
    if (!hosts) return UNKNOWN_CELL(t('app.host.unknown_host'));
    const known = hosts.filter(h => h.disk && typeof h.disk.free_bytes === 'number' && h.disk.total_bytes > 0);
    if (!known.length) {
      if (hosts.every(h => h.android)) {
        return UNKNOWN_CELL(t('app.host.android_disk'));
      }
      const offline = hosts.every(h => !h.online);
      return UNKNOWN_CELL(offline
        ? t('app.host.disk_offline')
        : t('app.host.disk_unreported'));
    }
    // The tightest host is the one that decides whether the service can keep
    // growing, so a fleet-wide average would hide exactly the case that matters.
    const tightest = known.reduce((a, b) => (a.disk.free_bytes <= b.disk.free_bytes ? a : b));
    const free = tightest.disk.free_bytes;
    const total = tightest.disk.total_bytes;
    const usedPct = Math.round(((total - free) / total) * 100);
    const unreported = hosts.length - known.length;
    const detail = [
      t('app.host.disk_line', { name: tightest.name, free: fmtBytes(free), total: fmtBytes(total), pct: usedPct }),
      t('app.host.disk_note'),
      known.length > 1 ? t('app.host.disk_tightest', { n: known.length }) : '',
      unreported > 0 ? t('app.host.unreported', { n: unreported }) : '',
    ].filter(Boolean).join(' ');
    const warn = usedPct >= 90 ? ' style="color:var(--error);"' : usedPct >= 80 ? ' style="color:var(--warning);"' : '';
    return `<span${warn} title="${escapeHtml(detail)}">${fmtBytes(free)}</span>`;
  }

  // Three-valued on purpose. `available: false` is a real "this host has no
  // GPU"; `null` is "could not tell" — which is what a containerised worker
  // reports when the device was never passed through. Rendering the second as
  // the first would state as fact that a machine has no GPU when it has three
  // idle render nodes, which is precisely how the fleet looked.
  function gpuCell(svc) {
    return gpuCellForHosts(hostsFor(svc));
  }

  function gpuCellForHosts(hosts) {
    if (!_hostResources) return UNKNOWN_CELL(t('app.host.no_list'));
    if (!hosts) return UNKNOWN_CELL(t('app.host.unknown_host'));
    const withGpu = hosts.filter(h => h.gpu && h.gpu.available === true);
    if (withGpu.length) {
      // A worker that read sysfs names the vendors (app/gpu.py); an older one sends devices only.
      const GPU_VENDORS = { nvidia: 'NVIDIA', amd: 'AMD', intel: 'Intel' };
      const vendorNames = new Set(withGpu.flatMap(h => Object.keys(h.gpu.vendors || {}))
        .map(v => GPU_VENDORS[v]).filter(Boolean));
      if (vendorNames.size) {
        const names = [...vendorNames];
        const detail = withGpu.map(h => `${h.name}: ${(h.gpu.devices || [t('app.gpu.present')]).join(', ')}`).join(' | ');
        return `<span title="${escapeHtml(detail)}">${escapeHtml(names.join(', '))}</span>`;
      }
      const devices = withGpu.flatMap(h => h.gpu.devices || []);
      const label = devices.length ? devices[0] : t('app.gpu.yes');
      const detail = withGpu.map(h => `${h.name}: ${(h.gpu.devices || [t('app.gpu.present')]).join(', ')}`).join(' | ');
      const more = devices.length > 1 ? ` +${devices.length - 1}` : '';
      return `<span title="${escapeHtml(detail)}">${escapeHtml(String(label))}${more}</span>`;
    }
    // No host says yes. Only call it "None" when every host actually SAID no.
    if (hosts.every(h => h.gpu && h.gpu.available === false)) {
      return `<span class="muted" title="${t('app.gpu.none_tip', { n: hosts.length })}">${t('app.gpu.none')}</span>`;
    }
    if (hosts.every(h => h.android)) {
      return UNKNOWN_CELL(t('app.gpu.android'));
    }
    const reason = hosts.map(h => h.gpu && h.gpu.reason).find(Boolean);
    return UNKNOWN_CELL(reason
      ? t('app.gpu.unknown_reason', { reason })
      : t('app.gpu.unreported'));
  }

  // A refresh that started later wins: an older one whose requests answer
  // last must not overwrite the newer attention list.
  let _attentionSeq = 0;

  // The table lists what online workers report. A worker that stopped
  // reporting drops its copies from it, so say what is left out, as the fleet
  // page does, rather than let those services vanish without a word.
  // Locked-out workers have their own notice and are not counted here.
  function unreachableNote(workers) {
    let w = 0;
    let hidden = 0;
    for (const worker of (workers || [])) {
      if (worker.status === 'online' || worker.locked_out || worker.enrollment === 'incomplete') continue;
      w++;
      hidden += worker.container_count || 0;
    }
    if (!w) return '';
    const text = hidden > 0
      ? t('fleet.unreachable_note', { hidden, w })
      : t('fleet.unreachable_note_unknown', { w });
    return `<div class="inline-note inline-note-warn">${escapeHtml(text)} <a href="${globalThis.CP_BASE || ''}/fleet">${t('app.services.check_fleet')}</a></div>`;
  }

  // "Click a row with several instances" only while such a row is listed:
  // above an empty list it told people to click rows that were not there.
  function syncServicesHint(services) {
    const hint = document.getElementById('services-hint');
    if (hint) hint.hidden = !(services || []).some(svc => (svc.instance_details || []).length > 1);
  }

  async function loadServicesTable() {
    const container = document.getElementById('services-table-container');
    if (!container) return;

    // Show spinner while loading (only on first load, not refresh)
    if (!container.querySelector('.breakdown-table')) {
      container.innerHTML = `<div class="loading-line"><div class="spinner"></div> ${t('app.services.loading')}</div>`;
    }

    try {
      // Workers are fetched for the Disk and GPU columns. Both are facts about
      // the HOST a service runs on, not about the container, so they can only
      // come from the worker that reported them — which is what makes them work
      // for a remote host exactly as they do for the local one.
      //
      // .catch(() => null) rather than `[]`: an empty list would mean "no
      // workers", and the columns would render a confident em-dash for every
      // row. null means the lookup itself failed, which is a different answer
      // and gets a different tooltip.
      // Taken before the requests, so an older refresh that answers last
      // cannot claim the newest number.
      const seq = ++_attentionSeq;
      // Only the newest read draws: one sent before a removal that answers
      // after it would draw the removed row and its dashboard link again.
      const read = _startRead('services');
      const [services, breakdown, workers] = await Promise.all([
        api('/api/services/deployed'),
        api('/api/earnings/breakdown').catch(() => []),
        api('/api/workers').catch(() => null),
      ]);
      if (!_isLatest('services', read)) return;
      _hostResources = buildHostResourceMap(workers);
      // The GPU column only earns its width when some box has a GPU: on a
      // fleet without one every row read "None" or a dash. The cells are still
      // rendered, so the row keeps the header's shape; the container class
      // hides the column (style.css, .no-gpu).
      // A failed worker list keeps the column, so its cells can say why.
      container.classList.toggle('no-gpu', workers !== null && !Object.values(_hostResources || {}).some(h => h.gpu && h.gpu.available === true));
      renderPlacement(services || [], workers);
      renderAttention(services || [], workers, seq);
      syncServicesHint(services);

      if (!services || services.length === 0) {
        // The deployed list only includes workers marked online. An empty list
        // can also mean we can't see the services on some workers.
        let unreachable = 0;
        let lockedOut = 0;
        if (workers === null) {
          unreachable = -1;
        } else {
          for (const worker of workers) {
            if (worker.locked_out || worker.enrollment === 'incomplete') {
              lockedOut++;
            } else if (worker.status !== 'online') {
              unreachable++;
            }
          }
        }
        if (unreachable === 0 && lockedOut === 0) {
          container.innerHTML = `
          <div class="empty-state empty-state-first">
            <div class="empty-state-title">${t('app.services.empty_title')}</div>
            <div class="empty-state-text">${t('app.services.empty_text')}</div>
            <a href="${globalThis.CP_BASE || ''}/setup" class="btn btn-primary">${t('app.services.add')}</a>
          </div>`;
          return;
        }
        const notices = [];
        if (unreachable !== 0) {
          notices.push(`
          <div class="empty-state">
            <div class="empty-state-title">${unreachable > 0 ? t('app.services.unreachable_n', { n: escapeHtml(String(unreachable)) }) : t('app.services.unreachable_all')}</div>
            <div class="empty-state-text">${unreachable > 0 ? t('app.services.unreachable_text', { n: unreachable }) : t('app.services.unreachable_text_all')}</div>
            <a href="${globalThis.CP_BASE || ''}/fleet" class="btn btn-ghost">${t('app.services.check_fleet')}</a>
          </div>`);
        }
        if (lockedOut > 0) {
          notices.push(`
          <div class="empty-state">
            <div class="empty-state-title">${t('app.services.locked_out_n', { n: escapeHtml(String(lockedOut)) })}</div>
            <div class="empty-state-text">${t('app.services.locked_out_text', { n: lockedOut })}</div>
            <a href="${globalThis.CP_BASE || ''}/fleet" class="btn btn-ghost">${t('app.services.check_fleet')}</a>
          </div>`);
        }
        container.innerHTML = notices.join('');
        return;
      }

      // Merge breakdown data into services by slug
      const breakdownMap = {};
      (breakdown || []).forEach(b => { breakdownMap[b.platform] = b; });

      // Preserve expanded rows across re-renders
      const expandedSlugs = new Set();
      container.querySelectorAll('.breakdown-row.expanded').forEach(r => {
        const slug = r.dataset.slug;
        if (slug) expandedSlugs.add(slug);
      });

      // Sort services
      sortServices(services, breakdownMap);

      const rows = services.map(svc => renderServiceRow(svc, breakdownMap[svc.slug])).join('');
      const sortIcon = (col) => {
        if (_sortCol !== col) return '<span class="sort-indicator"></span>';
        return _sortAsc
          ? '<span class="sort-indicator active">&#9650;</span>'
          : '<span class="sort-indicator active">&#9660;</span>';
      };
      const sortTh = (col, label, cls) => `<th class="sortable ${cls}" data-sort="${col}">${label}${sortIcon(col)}</th>`;

      container.innerHTML = `
        <table class="breakdown-table">
          <thead>
            <tr>
              ${sortTh('name', t('app.col.service'), 'c-name')}
              ${sortTh('status', t('app.col.status'), 'c-status')}
              ${sortTh('health', t('app.col.health'), 'c-health c-num')}
              ${sortTh('balance', t('app.col.balance'), 'c-bal c-num')}
              ${sortTh('change', t('app.col.change'), 'c-chg c-num')}
              ${sortTh('cpu', t('app.usage.cpu'), 'c-cpu c-num')}
              ${sortTh('memory', t('app.usage.memory'), 'c-mem c-num')}
              ${sortTh('disk', t('app.col.disk'), 'c-disk c-num')}
              ${sortTh('gpu', t('app.col.gpu'), 'c-gpu')}
              ${sortTh('payout', t('app.col.payout'), 'c-pay')}
              <th class="c-act">${t('app.col.actions')}</th>
            </tr>
          </thead>
          <tbody>${rows}</tbody>
        </table>${unreachableNote(workers)}`;

      // Bind sort click handlers
      container.querySelectorAll('th.sortable').forEach(th => {
        th.addEventListener('click', () => {
          const col = th.dataset.sort;
          if (_sortCol === col) {
            _sortAsc = !_sortAsc;
          } else {
            _sortCol = col;
            _sortAsc = col === 'name' || col === 'status'; // text cols default A-Z, numeric cols default highest-first
          }
          loadServicesTable();
        });
      });

      // Restore expanded state
      expandedSlugs.forEach(slug => {
        const mainRow = container.querySelector(`.breakdown-row[data-slug="${slug}"]`);
        if (mainRow) {
          mainRow.classList.add('expanded');
          container.querySelectorAll(`.instance-row[data-parent="${slug}"]`).forEach(r => { r.style.display = ''; });
        }
      });
    } catch (err) {
      // Keep the existing table on a refresh failure. Only replace the
      // perpetual "Loading..." spinner with a clear error + retry affordance
      // when there was nothing on screen yet.
      if (!container.querySelector('.breakdown-table')) {
        container.innerHTML = `
          <div class="block-empty block-error">
            <span>${err && err.message ? t('app.services.load_failed_detail', { error: escapeHtml(err.message) }) : t('app.services.load_failed')}</span>
            <button class="btn btn-ghost btn-sm" data-action="loadServicesTable">${t('app.retry')}</button>
          </div>`;
      }
    }
  }

  // -----------------------------------------------------------
  // Operator view: placement grid and the attention list
  //
  // Both read the payloads loadServicesTable already fetched, so they never
  // disagree with the table under them.
  // -----------------------------------------------------------
  function instanceState(status) {
    const s = String(status || 'unknown').toLowerCase();
    if (s === 'running') return 'ok';
    if (s === 'exited' || s === 'stopped' || s === 'dead') return 'fail';
    return 'warn';
  }

  // A phone copy is an Android app, never a container. The phone says
  // "unknown" when it lacks the access to look (Detection.kt in
  // CashPilot-android), and that is a blind spot on the phone, not an app
  // that died, so it gets its own neutral state instead of red or amber.
  function copyState(inst) {
    if (inst && inst.is_android && String(inst.status || 'unknown').toLowerCase() === 'unknown') return 'unknown';
    return instanceState(inst && inst.status);
  }

  function copyWords(inst) {
    if (!inst || !inst.is_android) return inst && inst.status || t('app.place.status_unknown');
    const st = copyState(inst);
    if (st === 'ok') return t('app.place.phone_running');
    if (st === 'unknown') return t('app.place.phone_unknown');
    return t('app.place.phone_stopped');
  }

  function renderPlacement(services, workers) {
    const holder = document.getElementById('placement-grid');
    if (!holder) return;
    if (workers === null) {
      holder.innerHTML = `<p class="block-empty">${t('app.place.no_workers')}</p>`;
      return;
    }
    const boxes = (workers || []).slice().sort((a, b) => String(a.name).localeCompare(String(b.name)));
    if (!services.length || !boxes.length) {
      holder.innerHTML = `<p class="block-empty">${t('app.place.empty')}</p>`;
      return;
    }
    const rank = { fail: 0, warn: 1, unknown: 2, ok: 3 };
    const rows = services.map((svc) => {
      const details = svc.instance_details || [];
      const external = svc.container_status === 'external';
      const missing = svc.container_status === 'missing';
      const byBox = {};
      for (const inst of details) {
        const key = inst.worker_id != null ? String(inst.worker_id) : String(inst.node);
        (byBox[key] = byBox[key] || []).push(inst);
      }
      const states = details.map(copyState);
      const worst = missing
        ? 'fail'
        : states.reduce((w, st) => (rank[st] < rank[w] ? st : w), 'ok');
      const up = states.filter(st => st === 'ok').length;
      return { svc, byBox, external, missing, worst: external ? 'ext' : worst, up, total: details.length };
    });
    rows.sort((a, b) => {
      const ra = a.external ? 4 : rank[a.worst];
      const rb = b.external ? 4 : rank[b.worst];
      return ra - rb || String(a.svc.name).localeCompare(String(b.svc.name));
    });

    const head = boxes.map((w) => {
      const online = w.status === 'online';
      return `<th class="pg-box${online ? '' : ' pg-box-off'}" scope="col" title="${escapeHtml(w.name)}: ${online ? t('app.place.online') : t('app.place.not_reporting')}"><span class="pg-box-name">${escapeHtml(w.name)}</span></th>`;
    }).join('');

    const body = rows.map((r) => {
      const missingLabel = r.missing ? ` <span class="badge badge-missing">${escapeHtml(t('app.status.missing'))}</span>` : '';
      const name = `<th scope="row" class="pg-svc">${escapeHtml(r.svc.name)}${missingLabel}</th>`;
      if (r.external) {
        return `<tr class="pg-row pg-ext">${name}<td class="pg-ext-note" colspan="${boxes.length}">${t('app.place.external')}</td><td class="pg-count">${t('app.place.ext')}</td></tr>`;
      }
      const cells = boxes.map((w) => {
        const insts = r.byBox[String(w.id)] || r.byBox[String(w.name)] || [];
        if (!insts.length) return `<td><span class="cell cell-none" aria-label="${t('app.place.not_placed')}"></span></td>`;
        const st = insts.map(copyState).reduce((x, y) => (rank[y] < rank[x] ? y : x), 'ok');
        const words = insts.map(copyWords).join(', ');
        const n = insts.length > 1 ? `<span class="cell-n">${insts.length}</span>` : '';
        return `<td><span class="cell cell-${st}" title="${escapeHtml(t('app.place.cell_tip', { service: r.svc.name, box: w.name, words }))}" aria-label="${escapeHtml(words)}">${n}</span></td>`;
      }).join('');
      const countCls = r.missing || r.up < r.total ? ` pg-count-${r.worst}` : '';
      return `<tr class="pg-row">${name}${cells}<td class="pg-count${countCls}">${r.up}/${r.total}</td></tr>`;
    }).join('');

    holder.innerHTML = `
      <div class="table-scroll">
        <table class="placement-table">
          <thead><tr><th scope="col" class="pg-svc">${t('app.col.service')}</th>${head}<th scope="col" class="pg-count">${t('app.place.up')}</th></tr></thead>
          <tbody>${body}</tbody>
        </table>
      </div>`;
  }

  // Deployments CashPilot records that no box runs (the server's "missing"
  // check, past its grace period). Forget drops only CashPilot's record, so it
  // is the way out when the container was removed on purpose.
  function attentionAlertItems(alerts, services) {
    const items = [];
    for (const a of (alerts || [])) {
      // A proxied copy or its tunnel gone or down: the per-service rows
      // never list proxied copies, so without this the list says nothing is wrong.
      if (a.kind === 'proxied') {
        items.push({ key: [a.kind, a.focus_id ?? a.platform], level: 'fail', tag: t('app.attn.tag.proxied_down'), what: a.platform, why: escapeHtml(a.error), actions: `<a class="btn btn-ghost btn-sm" href="${globalThis.CP_BASE || ''}/fleet">${t('app.attn.open_fleet')}</a>` });
        continue;
      }
      // A box that reports in but cannot reach Docker: it looks online and manages nothing.
      // The message is cut at 200 characters, so the doc link is a button of its own.
      if (a.kind === 'docker') {
        items.push({ key: [a.kind, a.focus_id ?? a.platform], level: 'fail', tag: t('app.attn.tag.docker_lost'), what: a.platform, why: escapeHtml(a.error), actions: `<a class="btn btn-ghost btn-sm" href="${globalThis.CP_BASE || ''}/fleet">${t('app.attn.open_fleet')}</a> <a class="btn btn-ghost btn-sm" href="${DOCKER_LOST_DOC}" target="_blank" rel="noopener">${t('app.how_to_fix')}</a>` });
        continue;
      }
      // A running copy that carries almost no traffic: its own row says it runs, so only this says it idles.
      if (a.kind === 'stall') {
        items.push({ level: 'warn', tag: t('app.attn.tag.stall'), what: a.platform, why: escapeHtml(a.error) });
        continue;
      }
      if (a.kind === 'account_disabled') {
        // The provider can still be disabled when its box is offline. The alert
        // carries the catalog's name and Contact link for a missing deployment.
        const svc = services.find(s => s.slug === a.platform);
        if (!svc?.account_disabled && !svc?.discontinued) items.push(accountDisabledItem(svc || { slug: a.platform, name: a.name || a.platform, support_url: a.support_url }));
        continue;
      }
      if (a.kind !== 'missing') continue;
      const svc = services.find(s => s.slug === a.platform);
      let actions = '';
      if (_canWrite) {
        const targets = a.everywhere ? [{ worker_id: null, name: '' }] : (a.boxes || []);
        actions = targets.map(target => `<button class="btn btn-ghost btn-sm" data-action="forgetDeployment" data-a1="${escapeHtml(a.platform)}"${target.worker_id != null ? ` data-a2="${escapeHtml(String(target.worker_id))}"` : ''}>${target.name ? t('app.attn.forget_on', { name: escapeHtml(target.name) }) : t('app.attn.forget')}</button>`).join(' ');
      }
      items.push({ key: [a.kind, a.platform], level: 'fail', tag: a.everywhere === false ? t('app.attn.tag.gone_from_box') : a.everywhere ? t('app.attn.tag.runs_nowhere') : t('app.attn.tag.missing'), what: a.name || (svc && svc.name) || a.platform, why: escapeHtml(a.error), actions });
    }
    return items;
  }

  function attentionItemHtml(i) {
    return `
      <div class="attn-row attn-${i.level}"${i.id ? ` id="${escapeHtml(i.id)}"` : ''}${i.key ? ` data-poll-key="${pollKey(...i.key)}"` : ''}>
        <span class="attn-tag">${escapeHtml(i.tag)}</span>
        <span class="attn-what">${escapeHtml(i.what)}${i.where ? ` <span class="attn-where">${escapeHtml(i.where)}</span>` : ''}</span>
        <span class="attn-why">${i.why}</span>
        <span class="attn-actions">${i.actions || ''}</span>
      </div>`;
  }

  async function renderAttention(services, workers, seq, knownAlerts, draw) {
    const list = document.getElementById('attention-list');
    if (!list) return;
    // The alerts this draw read and the number of that read, null when it could not read them.
    let alertItems = null;
    let alertsRead = null;
    const items = [];
    if (workers === null) {
      items.push({ level: 'warn', tag: t('app.attn.tag.unknown'), what: t('app.attn.boxes'), why: t('app.attn.no_workers') });
    }
    const boxName = {};
    for (const w of (workers || [])) boxName[String(w.id)] = w.name;

    for (const w of (workers || [])) {
      if (w.status !== 'online') {
        const info = w.system_info || {};
        const phone = info.device_type === 'android' || String(info.os || '').trim().toLowerCase() === 'android';
        items.push({ key: ['offline', w.id], level: 'fail', tag: t('app.attn.tag.offline'), what: w.name, why: phone ? t('app.attn.offline_phone', { when: fmtTimestamp(w.last_heartbeat).text }) : t('app.attn.offline_box', { when: fmtTimestamp(w.last_heartbeat).text }), actions: `<a class="btn btn-ghost btn-sm" href="${globalThis.CP_BASE || ''}/fleet">${t('app.attn.open_fleet')}</a>` });
      }
    }
    for (const svc of services) {
      if (svc.discontinued) {
        // The provider ended this service: show one prominent red notice with
        // an explicit Remove button, never deleting containers unasked.
        items.push(discontinuedItem(svc, workers));
        continue;
      }
      if (svc.account_disabled) {
        // One cause for every box and for the missing balance: the provider
        // turned the account off. A card per crash-looping box with a Start
        // button, and a "Fix credentials" one, pointed at fixes that cannot work.
        items.push(accountDisabledItem(svc));
        continue;
      }
      for (const inst of (svc.instance_details || [])) {
        const st = copyState(inst);
        if (st === 'ok') continue;
        const where = inst.node === 'local' ? t('app.attn.local') : (boxName[String(inst.worker_id)] || inst.node);
        if (inst.is_android) {
          // An app on a phone: CashPilot cannot start it, only the phone can.
          items.push(st === 'unknown'
            ? { level: 'unknown', tag: t('app.attn.tag.unknown'), what: svc.name, where, why: t('app.attn.phone_unknown') }
            : { level: 'fail', tag: t('app.attn.tag.not_running'), what: svc.name, where, why: t('app.attn.phone_stopped') });
          continue;
        }
        // The copy number rides along, or Start and Logs act on copy one.
        const wid = inst.worker_id != null
          ? ` data-a2="${escapeHtml(String(inst.worker_id))}"${inst.instance > 1 ? ` data-a3="${escapeHtml(String(inst.instance))}"` : ''}`
          : '';
        const controllable = _canWrite && !inst.unmanaged && !svc.unmanaged && inst.can_command && !inst.is_android;
        if (inst.held) {
          // The worker's fence guard keeps it stopped (a fence-gated node): Start
          // is refused for the same reason, so the card says why and offers what works.
          items.push({
            key: ['held', svc.slug, inst.worker_id, inst.instance],
            level: 'fail',
            tag: t('app.attn.tag.held'),
            what: svc.name,
            where,
            why: t('app.attn.held', { reason: escapeHtml(inst.held) }),
            actions: _isOwner && !inst.unmanaged && inst.worker_id != null
              ? `<button class="btn btn-ghost btn-sm" data-action="viewLogs" data-a1="${escapeHtml(svc.slug)}"${wid}>${t('app.logs')}</button>
               <button class="btn btn-primary btn-sm" data-action="redeployOnWorker" data-a1="${escapeHtml(svc.slug)}" data-a2="${escapeHtml(String(inst.worker_id))}">${t('app.redeploy')}</button>`
              : '',
          });
          continue;
        }
        // Stopped on purpose is not a fault.
        if (inst.stopped_by_user) continue;
        items.push({
          key: ['instance', svc.slug, inst.worker_id, inst.instance],
          level: st,
          tag: st === 'fail' ? t('app.attn.tag.down') : t('app.attn.tag.degraded'),
          what: svc.name,
          where,
          why: inst.container_name
            ? t('app.attn.container_is_named_html', { status: escapeHtml(inst.status || t('app.place.status_unknown')), name: escapeHtml(inst.container_name) })
            : t('app.attn.container_is', { status: escapeHtml(inst.status || t('app.place.status_unknown')) }),
          actions: controllable
            ? `<button class="btn btn-ghost btn-sm" data-action="viewLogs" data-a1="${escapeHtml(svc.slug)}"${wid}>${t('app.logs')}</button>
               <button class="btn btn-primary btn-sm" data-action="startService" data-a1="${escapeHtml(svc.slug)}"${wid}>${t('app.start')}</button>`
            : '',
        });
      }
      for (const inst of (svc.instance_details || [])) {
        const where = inst.node === 'local' ? t('app.attn.local') : (boxName[String(inst.worker_id)] || inst.node);
        for (const hint of (inst.hints || [])) {
          items.push({ level: 'fail', tag: t('app.attn.tag.needs_fixing'), what: svc.name, where, why: escapeHtml(hint) });
        }
      }
      if (svc.unstable === true) {
        items.push({ level: 'warn', tag: t('app.attn.tag.unstable'), what: svc.name, why: t('app.attn.crashes', { n: svc.crashes_7d || 0 }) });
      }
      if (svc.collector_disconnected) {
        items.push({
          key: ['collector', svc.slug],
          level: 'warn', tag: t('app.attn.tag.no_reading'), what: svc.name,
          why: svc.balance_known === false ? t('app.row.no_reading_title') : t('app.attn.no_reading'),
          actions: _isOwner ? `<button class="btn btn-ghost btn-sm" data-action="openCredentialModal" data-a1="${escapeHtml(svc.slug)}">${t('app.attn.fix_credentials')}</button>` : '',
        });
      }
      if (svc.image_outdated === true) {
        const outdatedWhy = svc.custom
          ? t('app.attn.outdated_custom')
          : t('app.attn.outdated');
        items.push({ key: ['outdated', svc.slug], level: 'warn', tag: t('app.attn.tag.outdated'), what: svc.name, why: outdatedWhy, actions: `<button class="btn btn-ghost btn-sm" data-action="openServiceDetail" data-a1="${escapeHtml(svc.slug)}">${t('app.open')}</button>` });
      }
      // A container made before a catalog fix (app/drift.py). One row per box:
      // a redeploy there rebuilds every copy on it.
      const driftByBox = new Map();
      for (const inst of (svc.instance_details || [])) {
        if (!(inst.drift || []).length || driftByBox.has(String(inst.worker_id))) continue;
        driftByBox.set(String(inst.worker_id), inst);
      }
      for (const inst of driftByBox.values()) {
        const where = inst.node === 'local' ? t('app.attn.local') : (boxName[String(inst.worker_id)] || inst.node);
        const what = inst.drift.map(d => escapeHtml(d)).join('; ');
        const fix = inst.drift_has_record
          ? t('app.attn.drift_fix')
          : t('app.attn.drift_no_record');
        // A fence-gated node still on the host's network (app/drift.py move_advice):
        // the one action for this worker's isolation mode first, then what to fix
        // before it, then the reasons.
        const move = inst.drift_move;
        const why = move
          ? `${escapeHtml(move.action)}${move.warning ? ` ${escapeHtml(move.warning)}` : ''}${inst.drift_has_record ? '' : ` ${fix}`}${inst.drift.map(d => `<br>· ${escapeHtml(d)}`).join('')}`
          : t('app.attn.drift', { what, fix });
        let actions = '';
        if (_isOwner && !inst.unmanaged) {
          actions = inst.drift_has_record && inst.worker_id != null && !(move && move.redeploy === false)
            ? `<button class="btn btn-primary btn-sm" data-action="redeployOnWorker" data-a1="${escapeHtml(svc.slug)}" data-a2="${escapeHtml(String(inst.worker_id))}">${t('app.redeploy')}</button>`
            : `<button class="btn btn-ghost btn-sm" data-action="openServiceDetail" data-a1="${escapeHtml(svc.slug)}">${t('app.open')}</button>`;
          if (inst.worker_id != null) {
            actions += `<button class="btn btn-ghost btn-sm" data-action="ignoreDrift" data-a1="${escapeHtml(svc.slug)}" data-a2="${escapeHtml(String(inst.worker_id))}">${t('app.attn.ignore')}</button>`;
          }
        }
        items.push({ key: ['drift', svc.slug, inst.worker_id], level: 'fail', tag: t('app.attn.tag.needs_fixing'), what: svc.name, where, why, actions });
      }
    }

    const alertsAt = items.length;
    try {
      // The bell poll passes the alerts it just read, so its redraw cannot fail on a second fetch.
      const read = knownAlerts ? _attentionLatestRead : ++_attentionReads;
      const bell = knownAlerts ? { alerts: knownAlerts } : await api('/api/collector-alerts');
      alertItems = attentionAlertItems(bell.alerts, services);
      alertsRead = read;
      items.push(...alertItems);
    } catch (err) {
      console.warn('Could not load the missing-deployment alerts:', err);
      items.push({ level: 'warn', tag: t('app.attn.tag.unknown'), what: t('app.attn.deployments'), why: t('app.attn.no_missing_check') });
    }
    const alertsEnd = items.length;

    if (_isOwner) {
      let health = [];
      try {
        health = await api('/api/credentials/health');
      } catch (err) {
        console.warn('Could not load credential health:', err);
        items.push({ level: 'warn', tag: t('app.attn.tag.unknown'), what: t('app.attn.credentials'), why: t('app.attn.no_cred_check') });
      }
      for (const row of (Array.isArray(health) ? health : [])) {
        if (row.status !== 'expiring_soon' && row.status !== 'likely_expired') continue;
        if (items.some(i => i.tag === t('app.attn.tag.no_reading') && String(i.what).toLowerCase() === String(row.service).toLowerCase())) continue;
        items.push({
          key: ['forecast', row.service, row.field],
          level: 'warn', tag: row.status === 'likely_expired' ? t('app.attn.tag.expired') : t('app.attn.tag.expiring'),
          what: row.name || row.service,
          why: row.status === 'likely_expired' ? t('app.attn.cred_expired') : t('app.attn.cred_expiring'),
          actions: `<button class="btn btn-ghost btn-sm" data-action="openCredentialModal" data-a1="${escapeHtml(row.service)}">${t('app.attn.renew')}</button>`,
        });
      }
    }

    if (draw !== undefined && draw !== _attentionDrawSeq) return;
    if (seq !== undefined) {
      if (seq !== _attentionSeq) return;
      _attentionDrawSeq++;
    }
    // The bell read newer alerts while this draw waited (or this draw could not
    // read them): write those with this draw's services, so the list never goes
    // back to older alerts, not even until a second draw answers. A failed read
    // uses them only if they are no older than what the list drew last; else it
    // keeps its failure notice.
    const floor = alertsRead ?? _attentionDrawnRead;
    if (_attentionLatestAlerts && _attentionLatestRead > (alertsRead || 0) && _attentionLatestRead >= floor) {
      const rest = items.splice(alertsAt).slice(alertsEnd - alertsAt);
      alertItems = attentionAlertItems(_attentionLatestAlerts, services);
      items.push(...alertItems, ...rest);
      alertsRead = _attentionLatestRead;
    }
    _attentionAlertMarkup.set(list, alertItems?.map(attentionItemHtml).join('') ?? null);
    _attentionDrawnRead = Math.max(_attentionDrawnRead, alertsRead || 0);
    // A disabled account can come from either the service rows or the latest alerts.
    // The service rows skip every other row of a disabled account or discontinued
    // service; a newer alert hides the same ones here, so no Start, Redeploy or
    // Fix credentials stays.
    const disabled = new Set(items.filter(i => i.key?.[0] === 'disabled' || i.key?.[0] === 'discontinued').map(i => i.key[1]));
    const perAccount = ['forecast', 'instance', 'held', 'collector', 'drift', 'outdated'];
    const visible = items.filter(i => !perAccount.includes(i.key?.[0]) || !disabled.has(i.key[1]));
    const order = { fail: 0, warn: 1, unknown: 2 };
    visible.sort((a, b) => order[a.level] - order[b.level]);
    const hash = document.location?.hash;
    const anchor = hash?.startsWith('#account-disabled-') ? hash.slice(1) : '';
    const scrollToAccount = anchor && !document.getElementById(anchor);
    renderPollRegion(list, visible.map(attentionItemHtml).join(''));
    // The initial page has no target until this list has loaded.
    if (scrollToAccount) document.getElementById(anchor)?.scrollIntoView({ block: 'start' });
    // A phone that cannot see an app is shown, in grey, but it is not a
    // problem to count: nothing is known to be wrong.
    _attentionCount.problems = visible.filter(i => i.level !== 'unknown').length;
    updateAttentionSummary(services, workers);
  }

  // The copies "Stop on all servers" would act on: CashPilot's own containers
  // that are not already stopped.
  function stoppableCopies(svc) {
    return (svc.instance_details || []).filter(inst => inst.can_command && !inst.unmanaged && !inst.is_android
      && inst.worker_id != null && !['exited', 'stopped', 'dead'].includes(String(inst.status || '').toLowerCase()));
  }

  function proxiedEntrySlug(e) {
    if (!e || typeof e !== 'object') return '';
    if (e.slug) return String(e.slug);
    const m = /^cashpilot-(.+)-p\d+$/.exec(String(e.name || ''));
    return m ? m[1] : '';
  }

  function workerIsAndroid(w) {
    const info = (w && w.system_info) || {};
    return info.device_type === 'android' || String(info.os || '').trim().toLowerCase() === 'android';
  }

  function workerCanCommand(w) {
    if (!w || w.status !== 'online' || workerIsAndroid(w)) return false;
    const info = w.system_info || {};
    if (isDesktopWorker(w)) return Boolean(w.url);
    return info.docker_available !== false;
  }

  function workerHasProxied(w, slug) {
    const proxied = (w && w.system_info && w.system_info.proxied) || [];
    return Array.isArray(proxied) && proxied.some((e) => {
      if (!e || proxiedEntrySlug(e) !== slug) return false;
      if (String(e.status || '').toLowerCase() !== 'missing') return true;
      // Legacy per-service tunnels are cleaned by worker remove_all even when
      // the earner is already gone; shared tunnels are not.
      return e.tunnel_shared === false
        && Boolean(e.tunnel_status)
        && String(e.tunnel_status).toLowerCase() !== 'missing';
    });
  }

  function workerListIncomplete(w) {
    if (!w || w.status !== 'online') return true;
    const info = w.system_info || {};
    return info.docker_available === false || info.containers_listed === false || info.proxied_listed === false;
  }

  function workerHoldsService(w, slug, useRecorded) {
    if (!w || !slug) return false;
    const containers = Array.isArray(w.containers) ? w.containers : [];
    if (containers.some(
      c => c && c.slug === slug && c.deployed_by !== 'external' && String(c.status || '').toLowerCase() !== 'missing',
    )) return true;
    if (workerHasProxied(w, slug)) return true;
    return Boolean(useRecorded && Array.isArray(w.deployed_slugs) && w.deployed_slugs.includes(slug));
  }

  // The boxes "Remove everywhere" would act on: unique managed Docker boxes
  // running or holding CashPilot's own containers or proxied copies for this service.
  function removableBoxes(svc, workers, slug) {
    const seen = new Set();
    const out = [];
    for (const inst of ((svc && svc.instance_details) || [])) {
      if (!inst.can_command || inst.unmanaged || inst.is_android || inst.worker_id == null) continue;
      const key = String(inst.worker_id);
      if (seen.has(key)) continue;
      seen.add(key);
      out.push({ worker_id: inst.worker_id, node: inst.node });
    }
    const targetSlug = slug || (svc && svc.slug) || '';
    if (targetSlug && Array.isArray(workers)) {
      for (const w of workers) {
        if (!w || w.id == null || !workerCanCommand(w) || !workerHasProxied(w, targetSlug)) continue;
        const key = String(w.id);
        if (seen.has(key)) continue;
        seen.add(key);
        out.push({ worker_id: w.id, node: w.name || key });
      }
    }
    return out;
  }

  // Managed servers that cannot be commanded or have an incomplete inventory
  // and still hold this service (by last report, or recorded deployment when
  // offline / incomplete).
  function unreachableBoxes(slug, workers, removable) {
    if (!slug || !Array.isArray(workers)) return [];
    const already = new Set((removable || []).map(b => String(b.worker_id)));
    const seen = new Set();
    const out = [];
    for (const w of workers) {
      if (!w || workerIsAndroid(w)) continue;
      const key = w.id != null ? String(w.id) : String(w.name || '');
      if (already.has(key) || seen.has(key)) continue;
      const offline = w.status !== 'online';
      const incomplete = workerListIncomplete(w);
      const cantCommand = !workerCanCommand(w);
      if (!offline && !cantCommand && !incomplete) continue;
      if (!workerHoldsService(w, slug, offline || incomplete)) continue;
      seen.add(key);
      out.push({ worker_id: w.id, node: w.name || key });
    }
    return out;
  }

  function discontinuedItem(svc, workers) {
    const name = escapeHtml(svc.name);
    const boxes = removableBoxes(svc, workers);
    const unreachable = unreachableBoxes(svc.slug, workers, boxes);
    let actions = '';
    if (_canWrite && (boxes.length || unreachable.length)) {
      const label = (boxes.length + unreachable.length) > 1 ? t('app.attn.remove_everywhere') : t('app.attn.remove');
      actions += `<button class="btn btn-danger btn-sm" data-action="removeEverywhere" data-a1="${escapeHtml(svc.slug)}">${label}</button>`;
    } else if (_canWrite && (svc.container_status === 'external' || svc.container_status === 'missing')) {
      actions += `<button class="btn btn-danger btn-sm" data-action="forgetDeployment" data-a1="${escapeHtml(svc.slug)}">${t('app.attn.forget')}</button>`;
    }
    let why = t('app.attn.discontinued_why', { name });
    if (svc.balance_known !== false && svc.balance != null && svc.balance !== 0) {
      const amount = escapeHtml(formatCurrency(svc.balance, svc.currency || 'USD'));
      // Only a positive reading can have cash-outs deducted. A negative one is still the last reading.
      why = svc.balance < 0
        ? t('app.attn.discontinued_why_balance', { name, amount })
        : `${why} ${t('app.progress.balance_now')}: ${amount}`;
    }
    return {
      key: ['discontinued', svc.slug],
      level: 'fail',
      tag: t('app.attn.tag.discontinued'),
      what: svc.name,
      why,
      actions,
    };
  }

  function accountDisabledItem(svc) {
    const name = escapeHtml(svc.name);
    let actions = '';
    if (_canWrite && !svc.unmanaged && stoppableCopies(svc).length) {
      actions += `<button class="btn btn-ghost btn-sm" data-action="stopEverywhere" data-a1="${escapeHtml(svc.slug)}">${t('app.attn.stop_everywhere')}</button>`;
    }
    // The server sends support_url only while the service is in use; the
    // entry's in_use gates it here too.
    const support = accountLink(svc, svc.support_url);
    if (/^https:\/\//.test(support)) {
      actions += ` <a class="btn btn-ghost btn-sm" href="${escapeHtml(support)}" target="_blank" rel="noopener noreferrer">${t('app.attn.contact', { name })}</a>`;
    }
    // The Services table keeps showing the last balance read, so say that
    // figure here too: "no balance can be read" next to "$7.62" read as a
    // contradiction.
    const known = svc.balance_known !== false && svc.balance != null;
    return {
      id: disabledAccountAnchor(svc.slug),
      key: ['disabled', svc.slug],
      level: 'fail', tag: t('app.attn.tag.account_disabled'), what: svc.name,
      why: known
        ? t('app.attn.disabled_why_balance', { name, amount: escapeHtml(formatCurrency(svc.balance, svc.currency || 'USD')) })
        : t('app.attn.disabled_why', { name }),
      actions,
    };
  }

  const _attentionCount = { problems: 0, payouts: 0, payoutsUnknown: false, services: null, workers: null };

  function updateAttentionSummary(services, workers) {
    if (services) { _attentionCount.services = services; _attentionCount.workers = workers; }
    services = _attentionCount.services;
    workers = _attentionCount.workers;
    const total = _attentionCount.problems + _attentionCount.payouts;
    const count = document.getElementById('attention-count');
    if (count) count.textContent = total ? String(total) : '';
    const clear = document.getElementById('attention-clear');
    const section = document.getElementById('attention');
    if (section) section.classList.toggle('attention-quiet', total === 0);
    if (!clear) return;
    if (total) { clear.hidden = true; return; }
    const online = (workers || []).filter(w => w.status === 'online').length;
    clear.textContent = _attentionCount.payoutsUnknown
      ? t('app.attn.no_payout_check')
      : services
      ? t('app.attn.clear_boxes', { online, total: (workers || []).length })
      : t('app.attn.clear');
    clear.hidden = false;
  }

  // The attention list and the bell read the same alerts, but the list is
  // normally drawn when services refresh. The bell redraws it when its alert
  // rows change, including a change to an action's target or a replaced list.
  // The latest bell poll and the drawn list are tracked apart: a poll that
  // lands while a services response is on its way is drawn once that response
  // commits (renderAttention), not lost because it was the first poll.
  // Every alert read, the bell's and the services draw's, is numbered when it
  // is sent, so the newer of two reads wins whichever answers first.
  let _attentionReads = 0;
  let _attentionLatestAlerts = null;
  let _attentionLatestRead = 0;
  const _attentionAlertMarkup = new WeakMap();
  let _attentionDrawnRead = 0;
  // Bell redraws have their own generation, so a redraw never discards a
  // services response still in flight (renderAttention): the newest services
  // response commits, and only it or a newer redraw ends a redraw.
  let _attentionDrawSeq = 0;
  function refreshAttentionOnAlertChange(alerts, read = ++_attentionReads) {
    // A poll sent before the alerts the list or the bell already has: older news.
    if (read < _attentionLatestRead || read < _attentionDrawnRead) return null;
    _attentionLatestAlerts = (alerts || []).slice();
    _attentionLatestRead = read;
    const list = document.getElementById('attention-list');
    if (!_attentionCount.services || !list) return null;
    const markup = attentionAlertItems(alerts, _attentionCount.services).map(attentionItemHtml).join('');
    if (markup === _attentionAlertMarkup.get(list)) {
      // The list already shows these: a redraw still in flight has older alerts.
      _attentionDrawSeq++;
      return null;
    }
    // Its own generation: two redraws can be in flight at once, and only the
    // newest may write. A services response in flight still commits.
    return renderAttention(_attentionCount.services, _attentionCount.workers, undefined, alerts.slice(), ++_attentionDrawSeq);
  }

  // Action-button icons, extracted so the single-instance row and the per-node sub-row
  // share one copy each (cyc componentization). Byte-identical to the inline SVGs replaced.
  const ICON_RESTART = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><polyline points="23 4 23 10 17 10"/><path d="M20.49 15a9 9 0 11-2.12-9.36L23 10"/></svg>';
  const ICON_STOP = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="6" y="6" width="12" height="12" rx="1"/></svg>';
  const ICON_LOGS = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M14 2H6a2 2 0 00-2 2v16a2 2 0 002 2h12a2 2 0 002-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="16" y1="13" x2="8" y2="13"/><line x1="16" y1="17" x2="8" y2="17"/></svg>';

  // -------------------------------------------------------------------------
  // Shared fragment builders (CashPilot-cyc)
  //
  // These markup blocks were written out three and two times respectively, and
  // had already drifted: one env-input copy omitted the label's `for` and the
  // hint, and the two worker lists differed only in a class name. Duplicated
  // markup does not stay identical — it stays ALMOST identical, which is worse,
  // because a fix applied to one copy silently misses the others.
  // -------------------------------------------------------------------------

  // Services whose volume holds a node keypair or device identity even though
  // the catalog does not mark critical_volumes on them, plus services where
  // remove-and-redeploy advice is unsafe.
  const _NO_REMOVE_ADVICE_SLUGS = new Set(['bitping', 'presearch', 'traffmonetizer', 'idlepay', 'antgain']);

  function _skipRemoveAdvice(svc) {
    if (!svc) return false;
    const crit = (svc.docker && svc.docker.critical_volumes) || [];
    const dead = svc.status === 'dead' || svc.status === 'retired' || svc.status === 'discontinued' || svc.status === 'broken';
    return dead || crit.length > 0 || _NO_REMOVE_ADVICE_SLUGS.has(svc.slug);
  }

  function _changeSettingHint(svcOrSlug) {
    const svc = typeof svcOrSlug === 'string'
      ? ((_detailSvc && _detailSvc.slug === svcOrSlug)
        ? _detailSvc
        : _setupServices.get(svcOrSlug) || { slug: svcOrSlug, name: svcOrSlug })
      : svcOrSlug;
    const name = (svc && svc.name) || (svc && svc.slug) || '';
    const first = t('app.dep.form_no_edit_running', { name });
    if (_skipRemoveAdvice(svc)) return first;
    return `${first} ${t('app.dep.change_setting_remove', { name })}`;
  }

  function envInputFields(svc, envs, { withId = true, withHint = true, workers = null } = {}) {
    const workerList = Array.isArray(workers)
      ? workers
      : (svc === _detailSvc && Array.isArray(_detailWorkers) ? _detailWorkers : []);
    const online = onlineDeployWorkers(workerList);
    const allBoxesDeployed = online.length > 0 && online.every((w) => runsOn(w, svc.slug));
    const fields = (envs || []).map((env) => {
      // Never a text box: the seed goes to the node, not into CashPilot.
      if (env.seed_file) return walletSeedField(svc, env);
      const inputType = env.secret ? 'password' : 'text';
      const id = withId ? `env-${escapeHtml(svc.slug)}-${escapeHtml(env.key)}` : '';
      const label = withId
        ? `<label class="form-label" for="${id}">${escapeHtml(env.label)}</label>`
        : `<label class="form-label">${escapeHtml(env.label)}</label>`;
      const hint = withHint && env.description
        ? `<div class="form-hint">${escapeHtml(env.description)}</div>`
        : '';
      // A default containing {hostname} is a TEMPLATE, not a value. Prefilling
      // it put the literal text in the box, and the browser posted it straight
      // back as a user override — which outranks the default the server would
      // have substituted. Showing it as the placeholder keeps the hint visible
      // while leaving the field genuinely empty, so the server fills it in per
      // worker and each host registers under its own name.
      const defaultIsTemplate = String(env.default || '').includes('{hostname}');
      const minerDefault = svc.mining && env.default && !env.secret && !isIdentityField(env);
      const showPlaceholder = defaultIsTemplate || minerDefault;
      let placeholder = showPlaceholder ? String(env.default) : (env.description || '');
      let value = showPlaceholder ? '' : (env.default || '');
      if (allBoxesDeployed) {
        const secretSaved = Object.values(svc.saved_secrets || {})
          .some((keys) => Array.isArray(keys) && keys.includes(env.key));
        const workerEnvs = Object.values(svc.saved_env || {});
        const savedValues = (env.secret || env.per_device) ? [] : workerEnvs
          .map((m) => (m && typeof m[env.key] === 'string' ? m[env.key] : ''));
        const nonEmpty = savedValues.filter((v) => v !== '');
        const savedCommon = nonEmpty.length > 0 && nonEmpty.length === savedValues.length
          && nonEmpty.every((v) => v === nonEmpty[0]) ? nonEmpty[0] : '';
        const savedMixed = nonEmpty.length > 0 && !savedCommon;
        if (secretSaved) {
          placeholder = t('app.cred.set_keep');
          value = '';
        } else if (savedMixed) {
          placeholder = t('app.custom.unchanged');
          value = '';
        } else if (savedCommon) {
          placeholder = savedCommon;
          value = '';
        }
      }
      return `
      <div class="form-group">
        ${label}${identityPickButton(svc, env)}
        <input class="form-input" type="${inputType}"${withId ? ` id="${id}"` : ''}
               data-slug="${escapeHtml(svc.slug)}" data-key="${escapeHtml(env.key)}"
               placeholder="${escapeHtml(placeholder)}"
               value="${escapeHtml(value)}"
               ${env.secret ? 'autocomplete="new-password"' : ''}
               ${env.pattern ? `pattern="${escapeHtml(env.pattern)}"` : ''}
               ${env.required && !minerDefault ? 'required' : ''}>
        ${hint}${isIdentityField(env) && _isOwner ? `<div class="identity-pick" data-pick-slug="${escapeHtml(svc.slug)}" data-pick-key="${escapeHtml(env.key)}"></div>` : ''}
      </div>`;
    }).join('');
    if (allBoxesDeployed && fields) {
      return `${fields}<p class="form-hint">${escapeHtml(_changeSettingHint(svc))}</p>`;
    }
    return fields;
  }

  // A field whose value names the device to the provider (catalog per_device or
  // identifier). CashPilot keeps these after a removal, in Settings > Device ids.
  function isIdentityField(env) {
    return !!env && !env.secret && (env.per_device === true || env.identifier === true);
  }

  // Owner only: the ids are read through owner-only routes, so nobody else gets the button.
  function identityPickButton(svc, env) {
    if (!_isOwner || !isIdentityField(env)) return '';
    return ` <button type="button" class="btn btn-link btn-sm" data-action="pickPreviousIdentity"
      data-a1="${escapeHtml(svc.slug)}" data-a2="${escapeHtml(env.key)}">${t('app.dep.pick_identity')}</button>`;
  }

  // The class is a parameter rather than unified, deliberately: the setup wizard
  // and the detail view can both be in the DOM at once, and their deploy
  // handlers select by class. One shared class would make each pick up the
  // other's checkboxes.
  // One rule for "this box runs it", shared by the wizard's node list and the
  // catalog's Add link, so the two cannot disagree.
  function runsOn(worker, slug) {
    return workerCopies(worker, slug).length > 0;
  }

  // The copies of a service on one box: its containers, and a service routed
  // through a proxy from its deploy, which runs only as a proxied copy and so
  // is reported apart (app/route_gate.py). That copy carries its route.
  function workerCopies(worker, slug) {
    const copies = (worker.containers || []).filter((c) => c.slug === slug);
    const proxied = (worker.system_info || {}).proxied;
    for (const e of Array.isArray(proxied) ? proxied : []) {
      if (e && e.routed === true && e.slug === slug) {
        copies.push({
          slug, status: e.status || 'unknown', instance: 1,
          route: { proxy_id: e.proxy_id, exit_ip: e.exit_ip, exit_country: e.exit_country },
        });
      }
    }
    return copies;
  }

  // "via proxy 203.0.113.9 (DE)" for a routed copy; empty for a direct one.
  function routeBadge(container) {
    const r = container && container.route;
    if (!r) return '';
    const where = [r.exit_ip, r.exit_country ? `(${r.exit_country})` : ''].filter(Boolean).join(' ');
    return `<span class="badge badge-routed" title="${t('app.route.badge_title')}">${where ? t('app.route.via_proxy_at', { where: escapeHtml(where) }) : t('app.route.via_proxy')}</span>`;
  }

  // The security layers this copy really got (app/layers_ui.py): fenced or
  // not, and Standard or gVisor. Nothing when the worker does not report them.
  function layersBadge(inst) {
    const l = inst && inst.layers;
    if (!l || (l.fence == null && l.runtime == null)) return '';
    const parts = [];
    if (l.fence != null) parts.push(l.fence ? t('layers.earner.fenced') : t('layers.earner.not_fenced'));
    if (l.runtime) parts.push(l.runtime === 'gvisor' ? t('layers.runtime.gvisor') : t('layers.runtime.runc'));
    const tone = l.fence === false ? 'warn' : 'plain';
    return `<span class="badge badge-layers badge-layers-${tone}" title="${escapeHtml(t('layers.badge.tip'))}">${escapeHtml(parts.join(' · '))}</span>`;
  }

  // The deploy form's Route box: the box's own IP, or one of the owner's
  // proxies. Filled once the proxy list arrives (owner only). A service the
  // catalog cannot route says why instead. Where it is recorded as routed
  // (svc.routes, what a deploy with no route keeps), the first choice keeps
  // that route and Direct is its own choice, which leaves the route with the
  // owner's password.
  function routeChoiceSection(svc) {
    const slug = escapeHtml(svc.slug);
    if (svc.route_refusal) {
      return `<div class="form-hint route-hint">${t('app.route.refused', { reason: escapeHtml(svc.route_refusal) })}</div>`;
    }
    const routed = Object.values(svc.routes || {}).some(Boolean);
    const choices = routed
      ? `<option value="">${t('app.route.keep')}</option>
          <option value="0">${t('app.route.direct')}</option>`
      : `<option value="">${t('app.route.direct')}</option>`;
    // What lowers its isolation behind a proxy: one checkbox each, shown once a
    // proxy is chosen. The server refuses the route without every one of them.
    // Under "Keep" too where a box's recorded route lacks one (recorded before
    // its service needed it): the ticks given there add to the recorded ones.
    const needs = svc.route_needs || [];
    const keepAsks = routed && Object.values(svc.route_acks_missing || {}).some((missing) => (missing || []).length);
    const acks = needs.length ? `
        <div class="route-acks" data-slug="${slug}"${keepAsks ? ' data-keep="1"' : ' style="display:none;"'}>
          <div class="form-hint">${t('app.route.ack_title')}</div>
          ${needs.map((key) => `<label class="form-hint" style="display:block;"><input type="checkbox" data-route-ack="${escapeHtml(key)}"> ${escapeHtml(routeAckText(key, svc))}</label>`).join('')}
        </div>` : '';
    return `
      <div class="form-group route-choice">
        <label class="form-label" for="route-select-${slug}">${t('app.route.label')}</label>
        <select class="form-input" id="route-select-${slug}" data-slug="${slug}">
          ${choices}
        </select>
        <div class="form-hint">${t('app.route.hint')}</div>
        ${svc.route_udp ? `<div class="form-hint">${t('app.route.udp_hint')}</div>` : ''}
        ${acks}
      </div>`;
  }

  // ``svc`` names the service whose terms the account risk is about, and links them.
  function routeAckText(key, svc = {}) {
    const risk = ((svc.requirements || {}).proxy_risk) || {};
    return {
      net_admin: t('app.route.ack.net_admin'),
      net_raw: t('app.route.ack.net_raw'),
      tun_device: t('app.route.ack.tun_device'),
      no_inbound: t('app.route.ack.no_inbound'),
      account_risk: t('app.route.ack.account_risk', { name: svc.name || svc.slug || '', source: risk.source || '' }),
    }[key] || key;
  }

  // The acknowledgements ticked in ``slug``'s Route box, sent with a route to a proxy.
  function _routeAcks(root, slug) {
    const select = _routeSelect(root, slug);
    const box = select && select.closest('.route-choice');
    return box ? [...box.querySelectorAll('input[data-route-ack]:checked')].map((el) => el.dataset.routeAck) : [];
  }

  // The Route box of ``slug`` inside ``root``, the form that owns it. The setup
  // wizard and the service page both render one for the same service, and the
  // wizard's stays in the DOM when it is hidden, so a document-wide lookup by
  // id can return the other form's box.
  function _routeSelect(root, slug) {
    return (root && root.querySelector(`select[id="route-select-${slug}"]`)) || null;
  }

  async function loadRouteChoices(slug, root) {
    const select = _routeSelect(root, slug);
    if (!select || !_isOwner) return;
    select.addEventListener('change', () => _routeSwitchBoxes(select));
    try {
      const data = await api('/api/proxies');
      for (const p of (data && data.proxies) || []) {
        const opt = document.createElement('option');
        opt.value = String(p.id);
        const exit = [p.last_exit_ip, p.last_country ? `(${p.last_country})` : ''].filter(Boolean).join(' ');
        const pname = p.name || t('app.route.proxy_n', { id: p.id });
        opt.textContent = exit ? t('app.route.through_exit', { name: pname, exit }) : t('app.route.through', { name: pname });
        select.appendChild(opt);
      }
    } catch (err) {
      select.title = t('app.route.load_failed', { error: err.message });
    }
  }

  // A box where the service already runs routed is ticked and locked, as any
  // deployed box: a plain redeploy keeps its route. Choosing Direct unlocks it,
  // unticked, so it can leave the route by ticking it; anything else locks it
  // again. Another proxy keeps it locked: the server refuses moving a route to
  // another proxy (main._check_route), so the owner removes it first.
  function _routeSwitchBoxes(select) {
    const scope = (select.closest && select.closest('.route-choice') || {}).parentElement || document;
    const switching = select.value === '0';
    const acks = select.closest && select.closest('.route-choice') && select.closest('.route-choice').querySelector('.route-acks');
    if (acks) acks.style.display = parseInt(select.value, 10) > 0 || (select.value === '' && acks.dataset.keep === '1') ? '' : 'none';
    for (const cb of scope.querySelectorAll(`input[data-routed="1"][data-slug="${select.dataset.slug}"]`)) {
      // A box whose recorded route lacks a tick is free under "Keep" too, to send it.
      const free = switching || (select.value === '' && cb.dataset.keepNeeds === '1');
      cb.disabled = !free;
      cb.checked = !free;
    }
  }

  // The proxy id to send as "route", 0 for Direct chosen to leave a route, or
  // undefined: the server then keeps the route a box already has, and a new
  // deploy runs from the box's own IP.
  function _routeChoice(root, slug) {
    const select = _routeSelect(root, slug);
    if (select && select.value === '0') return 0;
    const id = select ? parseInt(select.value, 10) : NaN;
    return Number.isInteger(id) && id > 0 ? id : undefined;
  }

  // A joined Desktop that takes commands reports a URL too, so it is a deploy target.
  // One without a URL only reports what runs on it.
  function onlineDeployWorkers(workers) {
    return (workers || []).filter(w => w.status === 'online' && w.url);
  }

  function isDesktopWorker(w) {
    return ((w && w.system_info) || {}).device_type === 'desktop';
  }

  function workerCheckboxList(svc, onlineWorkers, checkboxClass) {
    let rows = '';
    let allDeployed = true;
    // The Instances box appears only where the service detail said how many
    // copies one worker may run (the setup wizard's list has no such answer).
    const maxInstances = svc.max_instances;
    // A single box is the only choice, so it starts ticked: Deploy works on the first click.
    const onlyChoice = onlineWorkers.length === 1;
    for (const w of onlineWorkers) {
      const copies = workerCopies(w, svc.slug).length;
      const deployed = copies > 0;
      const proxiedOnly = (w.system_info || {}).proxied_only === true;
      // It can still leave its route here (_routeSwitchBoxes), so the form stays.
      const routed = deployed && Boolean((svc.routes || {})[w.id]);
      // Its recorded route lacks a tick: under "Keep" it is free, unticked, so the
      // owner can tick it and send the ticks (_routeSwitchBoxes).
      const keepNeeds = routed && ((svc.route_acks_missing || {})[w.id] || []).length > 0;
      if (!deployed || routed) allDeployed = false;
      let instancesBox = '';
      if (maxInstances) {
        const features = (w.system_info || {}).features || [];
        // Copies with a volume each run only on a worker that gives each its own.
        const capable = features.includes('instances')
          && (!svc.copies_need_volumes || features.includes('copy_volumes'));
        const locked = maxInstances <= 1 || !capable;
        const why = maxInstances <= 1 ? ''
          : (isDesktopWorker(w) ? ` title="${t('app.dep.desktop_one_copy')}"`
            : (capable ? '' : ` title="${t('app.dep.update_for_copies')}"`));
        instancesBox = `
        <span class="instances-box"${why}>${t('app.dep.instances')}
          <input class="form-input instances-input" type="number" min="1" max="${maxInstances}" step="1"
                 data-slug="${escapeHtml(svc.slug)}" data-wid="${w.id}" data-current="${copies}" value="${copies || 1}"${locked ? ' disabled' : ''}>
        </span>`;
      }
      rows += `
      <label class="worker-pick">
        <input type="checkbox" class="${checkboxClass}" data-slug="${escapeHtml(svc.slug)}" data-wid="${w.id}"${routed ? ' data-routed="1"' : ''}${keepNeeds ? ' data-keep-needs="1"' : ''} ${deployed && !keepNeeds ? 'disabled checked' : (onlyChoice && !deployed ? 'checked' : '')}>
        <span class="worker-pick-name${deployed ? ' is-deployed' : ''}">${escapeHtml(w.name)}</span>
        ${isDesktopWorker(w) ? `<span class="badge" title="${t('app.dep.desktop_title')}">Desktop</span>` : ''}
        ${proxiedOnly ? `<span class="badge" title="${t('app.dep.proxy_only_title')}">${t('app.dep.proxy_only')}</span>` : ''}
        ${deployed
          ? `<span class="badge badge-deployed">${t('app.dep.deployed')}</span>`
          : `<span class="badge badge-available">${t('app.dep.available')}</span>`}
        ${instancesBox}
      </label>`;
    }
    return { rows, allDeployed };
  }

  // What the Instances boxes mean for this provider, under the node list.
  function instancesHint(svc) {
    if (!svc.max_instances) return '';
    const name = escapeHtml(svc.name);
    if (svc.max_instances <= 1) {
      return svc.max_instances_reason
        ? `<div class="form-hint instances-hint">${t('app.dep.instances_capped', { reason: escapeHtml(svc.max_instances_reason) })}</div>`
        : '';
    }
    const perIp = (svc.requirements || {}).devices_per_ip;
    if (perIp === 0) {
      return `<div class="form-hint instances-hint">${t('app.dep.instances_per_ip_html', { name })}</div>`;
    }
    return `<div class="form-hint instances-hint">${t('app.dep.instances_unknown', { name })}</div>`;
  }

  // Workers whose Instances box was changed. A deployed worker cannot be
  // ticked again, so a changed count is how it joins a deploy.
  function _rescaledWorkerIds(slug) {
    return Array.from(document.querySelectorAll(`.instances-input[data-slug="${slug}"]:not(:disabled)`))
      .filter((input) => Number(input.dataset.current) > 0 && Number(input.value) !== Number(input.dataset.current))
      .map((input) => parseInt(input.dataset.wid))
      .filter((id) => !Number.isNaN(id));
  }

  function _instancesFor(slug, wid) {
    const input = document.querySelector(`.instances-input[data-slug="${slug}"][data-wid="${wid}"]`);
    if (!input || input.disabled) return undefined;
    const n = parseInt(input.value);
    return Number.isNaN(n) ? undefined : n;
  }

  // The page an account in use opens: the provider's dashboard, or nothing.
  // Never the website or signup_url: for a referral provider those are the
  // referral link, which is for someone with no account yet. accountLink()
  // still hides it until the service is in use. The server's
  // obligations.account_url() is the same rule; tests/test_account_link.py
  // holds the two to it on every catalog entry.
  function dashboardLink(svc) {
    return accountLink(svc, svc && svc.cashout && svc.cashout.dashboard_url);
  }

  function renderServiceRow(svc, bk) {
    const isExternal = svc.container_status === 'external';
    const isMissing = svc.container_status === 'missing';
    const status = isExternal ? 'external' : (svc.container_status || 'stopped').toLowerCase();
    const statusClass = escapeHtml(status);
    const statusLabel = isExternal ? t('app.status.external') : escapeHtml(statusLabelOf(status));
    const instances = svc.instances || 0;
    const details = svc.instance_details || [];
    const isMulti = details.length > 1;

    // Service name — linked to the provider dashboard, or plain text when the catalog has none.
    // Every row here is deployed or marked external, so its user nearly always has an account;
    // one who deployed first (MystNodes) still finds Sign Up in the service's detail dialog.
    const name = escapeHtml(svc.name);
    const nameLink = dashboardLink(svc);
    const nameTitle = t('app.row.open_dashboard');
    const nameHtml = nameLink
      ? `<a href="${escapeHtml(nameLink)}" target="_blank" rel="noopener" title="${nameTitle}" class="svc-name">${name}</a>`
      : `<span class="svc-name">${name}</span>`;

    // Subtitle: image for Docker, empty for external
    const subtitle = svc.image
      ? brk(svc.image)
      : (isExternal ? t('app.row.app_browser') : '');

    // Health badge — external services always show a muted dash
    let healthBadge = '<span class="muted">&mdash;</span>';
    if (!isExternal && svc.health_score !== null && svc.health_score !== undefined) {
      const score = svc.health_score;
      const crashes = svc.crashes_7d || 0;
      const restarts = svc.restarts_7d || 0;
      const unstable = svc.unstable === true;
      // Unstable (repeated crashes in the 7-day window) takes the worst tone + an explicit
      // label so a crash-looping service is legible at a glance, not just via a low number.
      const hClass = (unstable || score < 50) ? 'badge-stopped' : score >= 80 ? 'badge-running' : 'badge-error';
      const title = (svc.uptime_pct !== null && svc.uptime_pct !== undefined)
        ? t('app.row.health_title_uptime', { score, uptime: svc.uptime_pct, restarts, crashes })
        : t('app.row.health_title', { score, restarts, crashes });
      const label = unstable ? t('app.row.unstable', { crashes }) : String(score);
      healthBadge = `<span class="badge ${hClass}" title="${title}">${label}</span>`;
    }

    // Balance + delta from breakdown
    // `|| 0` would defeat the whole fix: it coerces a null balance — which now
    // explicitly means "never read" — straight back into a confident zero.
    const balanceKnown = (bk ? bk.balance != null : null) ?? svc.balance_known ?? (svc.balance != null);
    const balance = (bk && bk.balance != null ? bk.balance : svc.balance) ?? 0;
    const signupBonus = (bk && bk.signup_bonus) || 0;
    const balanceAdj = signupBonus > 0 ? ((bk && bk.balance_adjusted) ?? Math.max(0, balance - signupBonus)) : balance;
    const currency = (bk && bk.currency) || svc.currency || 'USD';
    const delta = bk ? bk.delta : 0;
    const deltaSign = delta > 0 ? '+' : '';
    // Money deltas are deliberately uncoloured: colour on this page means state
    // (ok / warn / fail) only, so a rise or dip carries just its sign.
    const deltaStr = delta !== 0 ? `${deltaSign}${escapeHtml(formatCurrency(delta, currency))}` : '<span class="muted">&mdash;</span>';
    const displayBalance = signupBonus > 0 ? balanceAdj : balance;
    const nativeLabel = formatNative(displayBalance, currency);
    const bonusLabel = signupBonus > 0
      ? `<div class="cell-sub">${t('app.row.promo', { amount: `\u2212${escapeHtml(formatCurrency(signupBonus, currency))}` })}</div>`
      : '';
    // Image drift: the running container no longer matches the catalog image
    // (provider migrated or re-pinned). Prompt a re-deploy — otherwise a retired
    // image keeps looking healthy while it silently stops earning.
    const outdatedBadge = svc.image_outdated === true
      ? (svc.custom
        ? ` <span class="badge badge-stopped" title="${t('app.row.outdated_custom_title')}">${t('app.row.update_available')}</span>`
        : ` <span class="badge badge-stopped" title="${t('app.row.outdated_title')}">${t('app.row.update_available')}</span>`)
      : '';
    const discontinuedBadge = svc.discontinued === true
      ? ` <span class="badge badge-error" title="${t('app.row.discontinued_title')}">${t('app.row.discontinued')}</span>`
      : '';
    // A service the user added from an image reference: not reviewed, no collector.
    const customLabel = svc.custom
      ? ` <span class="badge badge-category" title="${CUSTOM_SERVICE_TITLE}">${t('app.row.custom')}</span>`
      : '';

    // Earnings-collector state. "disconnected" = collector ran and failed
    // (e.g. wrong credentials). "needs setup" = the service is deployed and
    // earning, but its (separate) earnings-tracking credentials aren't set yet.
    let disconnectedLabel = '';
    if (svc.discontinued) {
      disconnectedLabel = `<div title="${t('app.row.discontinued_title')}" class="cell-sub cell-sub-fail">${t('app.row.discontinued')}</div>`;
    } else if (svc.account_disabled) {
      disconnectedLabel = `<div title="${t('app.row.disabled_title', { name: escapeHtml(svc.name) })}" class="cell-sub cell-sub-warn">${t('app.row.account_disabled')}</div>`;
    } else if (svc.collector_disconnected) {
      disconnectedLabel = `<div title="${t('app.row.no_reading_title')}" class="cell-sub cell-sub-warn">${t('app.row.no_reading')}${_isOwner ? ` <button class="btn btn-link" data-action="openCredentialModal" data-stop="1" data-a1="${escapeHtml(svc.slug)}">${t('app.row.fix')}</button>` : ''}</div>`;
    } else if (svc.collector_notice) {
      disconnectedLabel = `<div title="${escapeHtml(svc.collector_notice)}" class="cell-sub">${t('app.row.see_note')}</div>`;
    } else if (svc.collector_needs_setup) {
      disconnectedLabel = `<div title="${t('app.row.not_tracked_title')}" class="cell-sub">${t('app.row.not_tracked')}${_isOwner ? ` <button class="btn btn-link" data-action="openCredentialModal" data-stop="1" data-a1="${escapeHtml(svc.slug)}">${t('app.row.set_up')}</button>` : ''}</div>`;
    }
    const cashOutHtml = cashOutGuideLink(currency);
    // A balance read two or more days ago says so: a collector that stopped
    // leaves its last balance on the row, which otherwise reads as current.
    const age = balanceKnown && bk ? readingAge(bk.last_updated) : null;
    const ageLabel = age && age.stale
      ? `<div class="cell-sub cell-sub-warn" title="${escapeHtml(t('app.claim.as_of', { date: age.date }))}">${t('app.row.reading_old', { days: age.days })}</div>`
      : '';
    let balanceHtml;
    if (!balanceKnown) {
      // Never read. An em dash, not a number — the user must be able to tell
      // "nothing has looked at this" from "this earned nothing".
      const why = svc.custom
        ? t('app.row.custom_no_balance')
        : t('app.row.never_read');
      balanceHtml = `<span class="muted" title="${why}">&mdash;</span>${disconnectedLabel}`;
    } else if (nativeLabel && formatCurrency(displayBalance, currency).includes(currency)) {
      // No price for this unit, so the "converted" figure already IS the
      // native one. Printing it twice read as two different numbers.
      balanceHtml = `${escapeHtml(formatCurrency(displayBalance, currency))}<div class="cell-sub">${t('app.row.no_price')}${cashOutHtml}</div>${ageLabel}${bonusLabel}${disconnectedLabel}`;
    } else if (nativeLabel) {
      balanceHtml = `${escapeHtml(formatCurrency(displayBalance, currency))}<div class="cell-sub">${escapeHtml(nativeLabel)}${cashOutHtml}</div>${ageLabel}${bonusLabel}${disconnectedLabel}`;
    } else {
      balanceHtml = `${escapeHtml(formatCurrency(displayBalance, currency))}${cashOutHtml}${ageLabel}${bonusLabel}${disconnectedLabel}`;
    }

    // CPU/Memory — skip for external and missing; show avg for multi-instance
    let cpuStr, memStr;
    if (isExternal || isMissing) {
      cpuStr = '<span class="muted">&mdash;</span>';
      memStr = '<span class="muted">&mdash;</span>';
    } else if (svc.cpu == null || svc.memory == null) {
      // Nothing could be measured: every instance's Docker stats call failed.
      // `|| '0'` used to render that as a confident 0%, which reads as idle for
      // a container that may be working hard (CashPilot-zdi).
      const why = t('app.row.no_stats');
      cpuStr = `<span title="${why}">—</span>`;
      memStr = `<span title="${why}">—</span>`;
    } else if (isMulti && instances > 0) {
      // Averaged over the instances that WERE measured. Dividing by the full
      // instance count when some failed would drag the average toward zero for
      // the same reason.
      const measured = Math.max(1, instances - (svc.stats_unknown || 0));
      const avgCpu = (parseFloat(svc.cpu) / measured).toFixed(2);
      const avgMem = (parseFloat(svc.memory) / measured).toFixed(1);
      const avgTitle = (svc.stats_unknown || 0) > 0
        ? t('app.row.avg_title_unmeasured', { n: measured, m: svc.stats_unknown })
        : t('app.row.avg_title', { n: measured });
      cpuStr = `<span title="${avgTitle}">~${avgCpu}%</span>`;
      memStr = `<span title="${avgTitle}">~${avgMem} MB</span>`;
    } else {
      cpuStr = `${escapeHtml(svc.cpu)}%`;
      memStr = escapeHtml(svc.memory);
    }

    // Payout progress
    const co = cashoutFor(svc, bk);
    // The minimum in the SAME unit as the balance beside it. co.min_amount is
    // whatever the provider declared — STORJ for a Storj balance recorded in USD
    // — so comparing against it directly rated a $3.50 balance as 87% of the way
    // to "4", and the tooltip printed 4 STORJ as "$4.00". null means the two
    // units cannot be reconciled right now, and no bar is better than a wrong one.
    // `?? 0` here would defeat the endpoint's own three-valued answer: null
    // means the threshold could not be brought into the balance's unit, and
    // coercing it to zero rates EVERY positive balance as eligible — the exact
    // "unknown read as a definite yes" this whole change exists to remove.
    const minAmount = co.min_amount_comparable;
    const comparable = typeof minAmount === 'number';
    // Eligibility is the endpoint's to decide; it is the only side that knows
    // whether a rate was available. Recomputing it here is what let the two
    // disagree.
    const eligible = co.eligible === true;
    const progressBalance = co.projection_balance ?? balance;
    const pctToMin = comparable && minAmount > 0 ? Math.min(100, (progressBalance / minAmount) * 100) : 0;
    const progressBar = comparable && minAmount > 0 ? `
      <div class="payout-progress" title="${escapeHtml(formatCurrency(progressBalance, currency))} / ${escapeHtml(formatCurrency(minAmount, currency))}">
        <div class="payout-progress-bar ${eligible ? 'eligible' : ''}" style="width:${pctToMin.toFixed(0)}%"></div>
      </div>
      <span class="payout-label">${pctToMin.toFixed(0)}%</span>
    ` : '<span class="muted">&mdash;</span>';

    // Payout (claim) button — always visible in main row. Cashout notes alone
    // open it: the modal shows the steps, and its dashboard button only when
    // there is a dashboard URL.
    const claimable = Boolean(co.dashboard_url || (co.notes && co.notes.trim()));
    const claimTitle = claimable
      ? (eligible ? t('app.row.cash_out') : t('app.row.payout_details'))
      : t('app.row.no_payout_info');
    const claimDisabled = !claimable;
    const claimBtn = `<button class="btn btn-icon ${eligible ? 'btn-success' : ''}" data-action="openClaimModal" data-a1="${escapeHtml(svc.slug)}" title="${claimTitle}"${claimDisabled ? ' disabled' : ''}>
           <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><line x1="12" y1="1" x2="12" y2="23"/><path d="M17 5H9.5a3.5 3.5 0 000 7h5a3.5 3.5 0 010 7H6"/></svg>
         </button>`;

    // A row whose instances are not all up says so. The server reports the
    // BEST status per service, so "Running 2x" used to hide a dead copy.
    const downCount = details.filter(d => instanceState(d.status) !== 'ok').length;
    const partialDown = !isExternal && isMulti && downCount > 0 && downCount < details.length;

    // Instance badge (shown next to status)
    const instanceLabel = !isExternal && instances > 0
      ? ` <span class="badge badge-instances" title="${t('app.row.instances', { n: instances })}">${instances}x</span>`
      : '';

    // Say why the buttons are dead rather than leaving the user to click one.
    const unmanagedLabel = svc.unmanaged
      ? ` <span class="badge badge-category" title="${t('app.row.unmanaged_title')}">${t('app.row.unmanaged')}</span>`
      : '';

    // Settings gear (owner-only) — opens credential + bonus modal
    const settingsBtn = _isOwner && !svc.custom
      ? `<button class="btn btn-icon" data-action="openCredentialModal" data-stop="1" data-a1="${escapeHtml(svc.slug)}" title="${t('app.row.settings')}">
           <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 00.33 1.82l.06.06a2 2 0 010 2.83 2 2 0 01-2.83 0l-.06-.06a1.65 1.65 0 00-1.82-.33 1.65 1.65 0 00-1 1.51V21a2 2 0 01-4 0v-.09A1.65 1.65 0 009 19.4a1.65 1.65 0 00-1.82.33l-.06.06a2 2 0 01-2.83-2.83l.06-.06A1.65 1.65 0 004.68 15a1.65 1.65 0 00-1.51-1H3a2 2 0 010-4h.09A1.65 1.65 0 004.6 9a1.65 1.65 0 00-.33-1.82l-.06-.06a2 2 0 012.83-2.83l.06.06A1.65 1.65 0 009 4.68a1.65 1.65 0 001-1.51V3a2 2 0 014 0v.09a1.65 1.65 0 001 1.51 1.65 1.65 0 001.82-.33l.06-.06a2 2 0 012.83 2.83l-.06.06A1.65 1.65 0 0019.4 9a1.65 1.65 0 001.51 1H21a2 2 0 010 4h-.09a1.65 1.65 0 00-1.51 1z"/></svg>
         </button>` : '';

    // For multi-instance: expand chevron, no container action buttons in main row
    // For single instance: show action buttons directly
    let actionBtns;
    if (isMulti) {
      const chevron = `<button class="btn btn-icon expand-toggle" data-action="toggleInstances" data-stop="1" data-a1="${escapeHtml(svc.slug)}" title="${t('app.row.expand')}">
        <svg class="expand-chevron" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><polyline points="6 9 12 15 18 9"/></svg>
      </button>`;
      actionBtns = `<div class="action-btns">${claimBtn}${settingsBtn}${chevron}</div>`;
    } else if (isExternal) {
      actionBtns = `<div class="action-btns">${claimBtn}${settingsBtn}</div>`;
    } else if (isMissing) {
      actionBtns = `<div class="action-btns">
          ${claimBtn}
          ${settingsBtn}
          ${_isOwner ? `<button class="btn btn-primary btn-sm" data-action="openServiceDetail" data-stop="1" data-a1="${escapeHtml(svc.slug)}">${t('app.redeploy')}</button>` : ''}
          ${_canWrite ? `<button class="btn btn-ghost btn-sm" data-action="forgetDeployment" data-stop="1" data-a1="${escapeHtml(svc.slug)}">${t('app.attn.forget')}</button>` : ''}
        </div>`;
    } else {
      // Single instance — build container buttons targeting the right node
      const inst = details[0] || {};
      const wParam = inst.worker_id != null ? ` data-a2="${inst.worker_id}"` : '';
      const noDocker = !inst.can_command || inst.is_android;
      // Started outside CashPilot — matched by IMAGE, not by a CashPilot label,
      // so every container command targets a name that does not exist and
      // answers "404 Container not found" for a row this same screen calls
      // Running. Offering the button at all is the bug; the disabled title says
      // why rather than leaving it looking broken.
      const unmanaged = inst.unmanaged || svc.unmanaged;
      const disabledAttr = unmanaged
        ? ` disabled title="${t('app.row.outside_title')}"`
        : (noDocker ? (inst.desktop_report_only ? ` disabled title="${t('app.row.report_only_title')}"` : t('app.row.no_docker_attr_html')) : '');
      actionBtns = `<div class="action-btns">
          ${claimBtn}
          ${settingsBtn}
          ${_canWrite ? `
          <button class="btn btn-icon" data-action="restartService" data-a1="${escapeHtml(svc.slug)}"${wParam}${disabledAttr} title="${t('app.row.restart')}">
            ${ICON_RESTART}
          </button>
          <button class="btn btn-icon" data-action="stopService" data-a1="${escapeHtml(svc.slug)}"${wParam}${disabledAttr} title="${t('app.row.stop')}">
            ${ICON_STOP}
          </button>
          <button class="btn btn-icon" data-action="viewLogs" data-a1="${escapeHtml(svc.slug)}"${wParam}${disabledAttr} title="${t('app.logs')}">
            ${ICON_LOGS}
          </button>` : ''}
        </div>`;
    }

    // Main row
    let html = `
    <tr class="breakdown-row${isMulti ? ' expandable' : ''}" data-slug="${escapeHtml(svc.slug)}"${isMulti ? ` data-action="toggleInstances" data-a1="${escapeHtml(svc.slug)}" data-a2="event"` : ''}>
      <td class="c-name">${nameHtml}<div class="cell-sub cell-mono c-name-image">${subtitle}</div></td>
      <td class="c-status">${partialDown
        ? `<span class="badge badge-stopped" title="${t('app.row.down_title', { down: downCount, total: details.length })}"><span class="status-dot stopped"></span> ${t('app.row.n_up', { up: details.length - downCount, total: details.length })}</span>`
        : `<span class="badge badge-${statusClass}"><span class="status-dot ${statusClass}"></span> ${statusLabel}</span>${instanceLabel}`}${discontinuedBadge}${unmanagedLabel}${customLabel}${outdatedBadge}${!isMulti && details[0] ? ` ${routeBadge(details[0])} ${layersBadge(details[0])}` : ''}</td>
      <td class="c-health c-num" data-label="${t('app.label.health')}">${healthBadge}</td>
      <td class="c-bal c-num">${balanceHtml}</td>
      <td class="c-chg c-num"><span class="delta">${deltaStr}</span></td>
      <td class="c-cpu c-num" data-label="${t('app.label.cpu')}">${cpuStr}</td>
      <td class="c-mem c-num" data-label="${t('app.label.memory')}">${memStr}</td>
      <td class="c-disk c-num" data-label="${t('app.label.host_disk')}">${diskCell(svc)}</td>
      <td class="c-gpu" data-label="${t('app.label.gpu')}">${gpuCell(svc)}</td>
      <td class="c-pay">${progressBar}</td>
      <td class="c-act">${actionBtns}</td>
    </tr>`;

    // Sub-rows for multi-instance (hidden by default)
    if (isMulti) {
      for (const inst of details) {
        const status = (inst.status || 'unknown').toLowerCase();
        const iStatus = escapeHtml(status);
        const iStatusLabel = escapeHtml(statusLabelOf(status));
        const copy = Number(inst.instance) || 1;
        const copyLabel = copy > 1 || details.some(d => d !== inst && d.worker_id === inst.worker_id)
          ? ` #${copy}` : '';
        const nodeLabel = (inst.node === 'local' ? t('app.row.local') : escapeHtml(inst.node)) + copyLabel;
        const wParam = inst.worker_id != null
          ? ` data-a2="${inst.worker_id}"${copy > 1 ? ` data-a3="${copy}"` : ''}`
          : '';
        const iNoDocker = !inst.can_command || inst.is_android;
        // The mixed case this whole change is built around. The ROW keeps its
        // buttons because a managed instance can still be controlled — but the
        // external instance in that same row cannot, and its sub-row was still
        // offering Restart/Stop/Logs that answer 404. The per-instance flag has
        // to be READ here; marking it in the payload and ignoring it at the one
        // place a mixed service is drawn left the bug exactly where it was.
        // (CodeRabbit, PR #212.)
        const iUnmanaged = inst.unmanaged || svc.unmanaged;
        const disabledAttr = iUnmanaged
          ? ` disabled title="${t('app.row.outside_title')}"`
          : (iNoDocker ? (inst.desktop_report_only ? ` disabled title="${t('app.row.report_only_title')}"` : t('app.row.no_docker_attr_html')) : '');
        const subLabel = inst.is_android ? '' : escapeHtml(inst.container_name);
        // `|| '0'` would render an unmeasurable container as a confident 0%.
        // The endpoint sends null when the Docker stats call failed, and an em
        // dash is the only honest rendering of that (CashPilot-zdi).
        const cpuCell = inst.is_android
          ? `↑ ${fmtNetBytes(inst.net_tx_24h)}`
          : (inst.cpu == null ? `<span title="${t('app.row.no_container_stats')}">—</span>` : `${escapeHtml(inst.cpu)}%`);
        const memCell = inst.is_android
          ? `↓ ${fmtNetBytes(inst.net_rx_24h)}`
          : (inst.memory == null ? `<span title="${t('app.row.no_container_stats')}">—</span>` : escapeHtml(inst.memory));
        html += `
        <tr class="instance-row" data-parent="${escapeHtml(svc.slug)}" style="display:none;">
          <td class="c-name">
            <span class="instance-node-label">${nodeLabel}</span>
            ${subLabel ? `<span class="instance-ctr">${subLabel}</span>` : ''}
          </td>
          <td class="c-status"><span class="badge badge-${iStatus}"><span class="status-dot ${iStatus}"></span> ${iStatusLabel}</span> ${routeBadge(inst)} ${layersBadge(inst)}</td>
          <td class="c-health c-empty"></td>
          <td class="c-bal c-empty"></td>
          <td class="c-chg c-empty"></td>
          <td class="c-cpu c-num" data-label="${inst.is_android ? t('app.label.upload_24h') : t('app.label.cpu')}">${cpuCell}</td>
          <td class="c-mem c-num" data-label="${inst.is_android ? t('app.label.download_24h') : t('app.label.memory')}">${memCell}</td>
          <td class="c-disk c-num" data-label="${t('app.label.host_disk')}">${diskCellForHosts(hostForWorker(inst.worker_id))}</td>
          <td class="c-gpu" data-label="${t('app.label.gpu')}">${gpuCellForHosts(hostForWorker(inst.worker_id))}</td>
          <td class="c-pay c-empty"></td>
          <td class="c-act">
            <div class="action-btns">
              ${_canWrite ? `
              <button class="btn btn-icon" data-action="restartService" data-a1="${escapeHtml(svc.slug)}"${wParam}${disabledAttr} title="${t('app.row.restart_on', { node: nodeLabel })}">
                ${ICON_RESTART}
              </button>
              <button class="btn btn-icon" data-action="stopService" data-a1="${escapeHtml(svc.slug)}"${wParam}${disabledAttr} title="${t('app.row.stop_on', { node: nodeLabel })}">
                ${ICON_STOP}
              </button>
              <button class="btn btn-icon" data-action="viewLogs" data-a1="${escapeHtml(svc.slug)}"${wParam}${disabledAttr} title="${t('app.logs_on', { node: nodeLabel })}">
                ${ICON_LOGS}
              </button>` : ''}
            </div>
          </td>
        </tr>`;
      }
    }

    return html;
  }

  function toggleInstances(slug, event) {
    if (event) {
      // Don't toggle when clicking links or buttons inside the row
      const target = event.target.closest('a, button, .action-btns');
      if (target) return;
    }
    const rows = document.querySelectorAll(`.instance-row[data-parent="${slug}"]`);
    const mainRow = document.querySelector(`.breakdown-row[data-slug="${slug}"]`);
    const isOpen = rows.length > 0 && rows[0].style.display !== 'none';
    rows.forEach(r => { r.style.display = isOpen ? 'none' : ''; });
    if (mainRow) mainRow.classList.toggle('expanded', !isOpen);
  }

  function refreshServices() {
    loadServicesTable();
    toast(t('app.services.refreshed'), 'info');
  }

  async function _waitForChart() {
    if (typeof Chart !== 'undefined') return;
    return new Promise(resolve => {
      const id = setInterval(() => { if (typeof Chart !== 'undefined') { clearInterval(id); resolve(); } }, 100);
      setTimeout(() => { clearInterval(id); resolve(); }, 5000);
    });
  }

  async function loadEarningsChart(days) {
    const ctx = document.getElementById('earnings-chart');
    if (!ctx) return;
    await _waitForChart();
    if (typeof Chart === 'undefined') return;

    // Highlight active tab
    document.querySelectorAll('.chart-period-btn').forEach(btn => {
      btn.classList.toggle('active', btn.dataset.days === days);
    });

    let labels = [];
    let values = [];

    try {
      const data = await api(`/api/earnings/daily?days=${days}`);
      labels = data.map(d => d.date);
      values = data.map(d => d.amount);
    } catch (err) {
      // A failed fetch is NOT a month of zero earnings.
      //
      // This used to fabricate one bar per day at exactly 0.00, drawn with the
      // same axis and tooltips as real money. The user read "I earned nothing
      // every day for the last month" when the truth was that the browser could
      // not reach the server. Of every place in this app that could turn
      // unknown into a number, this was the loudest: a full-width chart of
      // confident zeros.
      //
      // Leave whatever is on screen alone if a chart already exists — stale
      // real data beats invented data — and say so plainly when there is not.
      console.warn('Could not load earnings for the chart:', err);
      if (!earningsChart && ctx) {
        const holder = ctx.parentElement;
        if (holder) {
          holder.innerHTML =
            '<div class="empty-state">'
            + `<div class="empty-state-text">${t('app.chart.load_failed')}</div>`
            + '<button class="btn btn-ghost btn-sm" data-action="loadEarningsChart" data-a1="'
            + escapeHtml(String(days)) + `">${t('app.retry')}</button>`
            + '</div>';
        }
      }
      return;
    }

    if (earningsChart) {
      earningsChart.data.labels = labels;
      earningsChart.data.datasets[0].data = values;
      earningsChart.update();
      return;
    }

    // Tick labels are measured once; measuring with the fallback font and
    // drawing with the webfont clipped the y axis.
    if (document.fonts && document.fonts.ready) {
      try { await document.fonts.ready; } catch (err) { /* draw with whatever loaded */ }
    }
    if (earningsChart) return;
    renderEarningsChart(ctx, labels, values);
  }

  function renderEarningsChart(ctx, labels, values) {
    const cs = getComputedStyle(document.documentElement);
    const textMuted = cs.getPropertyValue('--text-muted').trim();
    const fontMono = cs.getPropertyValue('--font-mono').trim();
    const textPrimary = cs.getPropertyValue('--text-primary').trim();
    const textSecondary = cs.getPropertyValue('--text-secondary').trim();
    const bgSecondary = cs.getPropertyValue('--bg-secondary').trim();
    const borderColor = cs.getPropertyValue('--border-color').trim();
    const accent = cs.getPropertyValue('--chart-bar').trim() || cs.getPropertyValue('--accent').trim();
    earningsChart = new Chart(ctx, {
      type: 'bar',
      data: {
        labels,
        datasets: [{
          label: t('app.chart.daily'),
          data: values,
          backgroundColor: accent,
          borderWidth: 0,
          borderRadius: 0,
          maxBarThickness: 28,
          hoverBackgroundColor: textPrimary,
        }],
      },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        plugins: {
          legend: { display: false },
          tooltip: {
            backgroundColor: bgSecondary,
            titleColor: textPrimary,
            bodyColor: textSecondary,
            borderColor: borderColor,
            borderWidth: 1,
            padding: 10,
            callbacks: {
              label: (ctx) => formatCurrency(ctx.parsed.y),
            },
          },
        },
        scales: {
          x: {
            grid: { display: false },
            border: { color: borderColor },
            ticks: { color: textMuted, font: { size: 12, family: fontMono }, maxRotation: 0, autoSkipPadding: 12 },
          },
          y: {
            beginAtZero: true,
            grid: { color: borderColor },
            border: { display: false },
            ticks: {
              color: textMuted,
              maxTicksLimit: 4,
              font: { size: 12, family: fontMono },
              callback: (v) => formatCurrency(v),
            },
          },
        },
      },
    });
  }

  // -----------------------------------------------------------
  // Earnings Breakdown
  // -----------------------------------------------------------
  // loadEarningsBreakdown merged into loadServicesTable above

  // -----------------------------------------------------------
  // Credential Update Modal (inline from dashboard / notifications)
  // -----------------------------------------------------------
  let _collectorMetaCache = null;

  async function openCredentialModal(slug) {
    if (slug === 'collection') {
      document.getElementById('notify-dropdown')?.classList.remove('open');
      location.href = (globalThis.CP_BASE || '') + '/settings#set-collection';
      return;
    }
    if (!document.getElementById('cred-modal')) {
      if (document.getElementById('collector-' + slug)) {
        _finishCollectionAnchor?.(false);
        document.getElementById('notify-dropdown')?.classList.remove('open');
        openCollectorSection(slug);
      } else if (document.getElementById('collectors-container')) {
        if (_settings.collectors === undefined) _pendingCollector = slug;
      } else {
        // Fleet has no collector cards. Only a slug in the collector catalog
        // has a Settings form; an unknown one must not get a dead anchor.
        try {
          if (!_collectorMetaCache) _collectorMetaCache = await api('/api/collectors/meta');
        } catch (err) {
          toast(settingsLoadFailureMessage(err), 'error');
          return;
        }
        if (_collectorMetaCache.some(c => c.slug === slug)) {
          location.href = (globalThis.CP_BASE || '') + `/settings#collector-${encodeURIComponent(slug)}`;
        }
      }
      return;
    }
    openModal('cred-modal');
    const title = document.getElementById('cred-modal-title');
    const body = document.getElementById('cred-modal-body');
    if (title) title.textContent = t('app.cred.title');
    if (body) body.innerHTML = '<div class="spinner spinner-block"></div>';

    try {
      if (!_collectorMetaCache) {
        _collectorMetaCache = await api('/api/collectors/meta');
      }
      const config = await api('/api/config');
      const col = _collectorMetaCache.find(c => c.slug === slug);
      if (!col || !col.fields.length) {
        if (body) body.innerHTML = `<p class="muted">${t('app.cred.none_needed')}</p>`;
        return;
      }
      if (title) title.textContent = t('app.cred.title_for', { name: col.name });

      const secrets = config._secrets || {};
      // EVERY field, not just the required ones.
      //
      // Filtering to required hid exactly the credentials this UI recommends.
      // Bytelixir's session cookie expires in about two hours; its remember_web
      // and xsrf_token cookies last a year and are what stop collection dying
      // the same afternoon — and both are optional, so the credential-health
      // panel said "a longer-lived credential exists for this service" while
      // the modal it links to offered nowhere to put it.
      //
      // Storj is worse: its only field is optional, so the modal rendered no
      // inputs at all.
      const fieldsHtml = col.fields.map(f => {
        const inputType = f.secret ? 'password' : 'text';
        const optionalSuffix = f.required ? '' : ` <span class="optional">${t('app.cred.optional')}</span>`;
        // Secret inputs are write-only: empty, with a placeholder that reflects
        // whether a value is already stored (per _secrets). Non-secret fields keep
        // their plain placeholder.
        const placeholder = f.secret
          ? (secrets[f.key] ? t('app.cred.set_keep') : escapeHtml(f.label))
          : escapeHtml(f.label);
        return `
        <div class="form-group">
          <label class="form-label">${escapeHtml(f.label)}${optionalSuffix}</label>
          <input class="form-input form-input-wide cred-modal-input" type="${inputType}"
                 data-config="${escapeHtml(f.key)}"
                 value=""
                 placeholder="${placeholder}"
                 ${f.secret ? 'autocomplete="new-password"' : ''}>
        </div>`;
      }).join('');
      const hint = col.hint || '';

      // Signup bonus offset field — show current value from config
      const bonusKey = `${slug}_signup_bonus`;
      const currentBonus = config[bonusKey] || '';
      const payCurrency = col.currency || 'USD';
      const currencyLabel = payCurrency === 'USD' ? '$' : payCurrency;
      const bonusHtml = `
        <div class="modal-section">
          <label class="form-label">${t('app.cred.bonus', { currency: escapeHtml(currencyLabel) })}</label>
          <div class="inline-field">
            <input class="form-input form-input-num cred-modal-input" type="number" step="0.01" min="0"
                   data-config="${escapeHtml(bonusKey)}"
                   value="${escapeHtml(currentBonus)}"
                   placeholder="0.00">
            <span class="form-hint">${t('app.cred.bonus_hint')}</span>
          </div>
        </div>`;

      body.innerHTML = `
        ${hint ? `<p class="modal-hint">${sanitizeHint(hint)}</p>` : ''}
        ${fieldsHtml}
        ${bonusHtml}
        <div class="modal-actions">
          <button class="btn btn-primary" data-action="saveCredentialModal" data-a1="${escapeHtml(slug)}">${t('app.save')}</button>
          <button class="btn btn-ghost" data-action="closeModal" data-a1="cred-modal">${t('app.cancel')}</button>
          <button class="btn btn-danger push-right" data-action="clearServiceCredentials" data-a1="${escapeHtml(slug)}" data-a2="${escapeHtml(col.name)}">${t('app.cred.clear')}</button>
        </div>`;
    } catch (err) {
      if (body) body.innerHTML = `<p class="text-fail">${t('app.load_failed', { error: escapeHtml(err.message) })}</p>`;
    }
  }

  async function saveCredentialModal(slug) {
    const inputs = document.querySelectorAll('.cred-modal-input');
    const data = {};
    inputs.forEach(input => {
      const key = input.dataset.config;
      const val = input.value.trim();
      if (val) data[key] = val;
    });
    if (!Object.keys(data).length) {
      toast(t('app.cred.enter_one'), 'warning');
      return;
    }
    try {
      await api('/api/config', { method: 'POST', body: { data } });
      closeModal('cred-modal');
      // Saved account sign-in fields (referral.account_fields) can put a node in use.
      refreshAccountLinks();

      // Say whether the credentials WORK, not just that they were stored.
      //
      // app/credential_test.py exists to end the "paste a token, wait up to an
      // hour, learn from the notification bell" loop, and it produces the
      // actionable sentence ("... most likely expired — copy a fresh one and try
      // again"). Nothing called it. What a user with a mistyped password got
      // instead was the next hourly run's alert, rendered verbatim: "Client
      // error '401 Unauthorized' for url 'https://.../api/v1/users/tokens' For
      // more information check: https://developer.mozilla.org/...".
      //
      // The endpoint deliberately returns no field that could carry a secret,
      // so its message is safe to show as-is.
      if (slug) {
        toast(t('app.cred.saved_checking'), 'success');
        try {
          const verdict = await api(`/api/services/${encodeURIComponent(slug)}/test-credentials`, { method: 'POST' });
          toast(verdict.message || (verdict.ok ? t('app.cred.work') : t('app.cred.unverified')),
                verdict.ok ? 'success' : 'error');
        } catch (err) {
          // The CHECK failed, which is not the same as the credentials failing.
          // Saying "rejected" here would send someone to re-copy a token that
          // was fine.
          toast(t('app.cred.check_failed', { error: err.message }), 'warning');
        }
      } else {
        toast(t('app.cred.saved_collecting'), 'success');
      }

      // Trigger a collection so it picks up new creds immediately
      api('/api/collect', { method: 'POST' }).catch(() => {});
      // Silently refresh the dashboard after collection has time to finish
      setTimeout(() => loadServicesTable(), 8000);
    } catch (err) {
      toast(t('app.save_failed', { error: err.message }), 'error');
    }
  }

  // -----------------------------------------------------------
  // Change Password Modal
  // -----------------------------------------------------------
  function openChangePasswordModal() {
    // Reset fields and any prior error each time the modal opens.
    ['chpw-current', 'chpw-new', 'chpw-confirm'].forEach(id => {
      const el = document.getElementById(id);
      if (el) el.value = '';
    });
    const err = document.getElementById('chpw-error');
    if (err) { err.textContent = ''; err.style.display = 'none'; }
    // Close the avatar dropdown if it was the launch point.
    const dropdown = document.getElementById('avatar-dropdown');
    if (dropdown) dropdown.classList.remove('open');
    openModal('password-modal');
    const current = document.getElementById('chpw-current');
    if (current) setTimeout(() => current.focus(), 50);
  }

  function _setPwdError(msg) {
    const err = document.getElementById('chpw-error');
    if (err) {
      err.textContent = msg;
      err.style.display = msg ? '' : 'none';
    }
  }

  async function submitPasswordChange() {
    const currentEl = document.getElementById('chpw-current');
    const newEl = document.getElementById('chpw-new');
    const confirmEl = document.getElementById('chpw-confirm');
    if (!currentEl || !newEl || !confirmEl) return;

    const current_password = currentEl.value;
    const new_password = newEl.value;
    const confirm = confirmEl.value;

    // Client-side validation mirrors the backend rules for instant feedback.
    if (!current_password) {
      _setPwdError(t('app.pwd.enter_current'));
      currentEl.focus();
      return;
    }
    if (new_password.length < 10) {
      _setPwdError(t('app.pwd.too_short'));
      newEl.focus();
      return;
    }
    if (new_password !== confirm) {
      _setPwdError(t('app.pwd.mismatch'));
      confirmEl.focus();
      return;
    }
    if (new_password === current_password) {
      _setPwdError(t('app.pwd.same'));
      newEl.focus();
      return;
    }

    _setPwdError('');
    const btn = document.getElementById('pwd-submit');
    if (btn) { btn.disabled = true; btn.dataset.label = btn.textContent; btn.textContent = t('app.pwd.saving'); }

    try {
      await api('/api/users/me/password', {
        method: 'POST',
        body: { current_password, new_password },
      });
      // Cookie is re-minted server-side, so the session stays valid.
      toast(t('app.pwd.changed'), 'success');
      closeModal('password-modal');
    } catch (err) {
      _setPwdError(err.message);
    } finally {
      if (btn) { btn.disabled = false; btn.textContent = btn.dataset.label || t('app.pwd.submit'); }
    }
  }

  // -----------------------------------------------------------
  // Claim Modal
  // -----------------------------------------------------------
  // Why this service has no earnings row, said accurately. Three different
  // facts hide behind one empty result and they need three different answers.
  async function renderNoEarningsYet(platform, title, body) {
    let service = null;
    try {
      const available = await api('/api/services/available');
      service = (available || []).find(s => s.slug === platform) || null;
    } catch (err) {
      // Could not check. Say that, rather than guessing at either answer.
      if (title) title.textContent = t('app.claim.title');
      if (body) {
        body.innerHTML = `<p>${t('app.claim.check_failed', { error: escapeHtml(err.message || t('app.claim.request_failed')) })}</p>`;
      }
      return;
    }

    const name = service ? (service.name || platform) : platform;
    if (title) title.textContent = t('app.claim.title_for', { name });
    if (!body) return;

    if (!service) {
      // The only case that genuinely deserves the old wording.
      body.innerHTML = `<p>${t('app.claim.not_in_catalog', { name: escapeHtml(name) })}</p>`;
      return;
    }

    // Deployed and running, but nothing has been read yet. Name the likely
    // cause, because "no data" without a reason reads as a broken page.
    const reason = service.has_collector
      ? t('app.claim.none_read')
      : t('app.claim.no_collector');
    // The row's Payout button opens on catalog cashout notes alone (the guard
    // in renderServiceRow), so show them here too: for a manual cashout with no
    // dashboard URL they are the only cash-out steps there are.
    const notes = String((service.cashout || {}).notes || '').trim();
    const notesSection = notes
      ? `<p class="claim-notes">${t('app.claim.notes_html', { notes: escapeHtml(notes) })}</p>`
      : '';
    body.innerHTML = `<p>${escapeHtml(reason)}</p>${notesSection}`;
  }

  async function openClaimModal(platform) {
    openModal('claim-modal');
    const title = document.getElementById('claim-modal-title');
    const body = document.getElementById('claim-modal-body');

    if (title) title.textContent = t('app.claim.checking');
    if (body) body.innerHTML = '<div class="spinner spinner-block"></div>';

    try {
      const data = await api('/api/earnings/breakdown');
      const svc = data.find(s => s.platform === platform);
      if (!svc) {
        // /api/earnings/breakdown is built from the EARNINGS table, so a service
        // that has never produced a reading is simply absent from it. Reporting
        // that absence as "Service not found" told the user the software had
        // lost track of a service they were looking straight at -- it is in the
        // catalog, on the dashboard, deployed and running. On this fleet that
        // was 5 of 18 tracked services (CashPilot: claim-modal bead).
        await renderNoEarningsYet(platform, title, body);
        return;
      }

      const co = svc.cashout || {};
      // Three-valued, exactly as the endpoint reports it. `eligible` false and
      // `eligible` null are different answers — "you are below the minimum" and
      // "we cannot tell" — and rendering the second as the first tells the user
      // something we do not know.
      const eligible = co.eligible;
      const eligibilityUnknown = eligible == null;
      // Same reconciliation as the service row: compare and render in the unit
      // the balance is in, never the catalog's declared cashout unit.
      const minAmount = co.min_amount_comparable;
      const comparable = typeof minAmount === 'number';
      const currency = svc.currency || 'USD';

      if (title) title.textContent = t('app.claim.payout_for', { name: svc.name });

      // One state line in the Console's colour-only-for-state language: a
      // square and a word, then the reason. No hero icon.
      const stateClass = eligibilityUnknown ? 'claim-unknown' : eligible ? 'claim-ok' : 'claim-warn';
      const statusText = eligibilityUnknown
        ? `<span class="claim-state ${stateClass}">${t('app.claim.cannot_tell')}</span>
           ${comparable ? '' : `<p class="claim-why">
             ${co.min_amount == null ? t('app.claim.payout_unverified') : t('app.claim.cannot_compare', { min: escapeHtml(String(co.min_amount_currency || t('app.claim.another_currency'))), currency: escapeHtml(String(currency)) })}
           </p>`}`
        : eligible
        ? `<span class="claim-state ${stateClass}">${t('app.claim.eligible')}</span>`
        : `<span class="claim-state ${stateClass}">${t('app.claim.below')}</span>`;

      const progressBalance = co.projection_balance ?? svc.balance;
      const pctToMin = comparable && minAmount > 0 ? Math.min(100, (progressBalance / minAmount) * 100) : 0;
      const remaining = comparable ? Math.max(0, minAmount - progressBalance) : 0;
      // An exclusive minimum is shown in the service's own unit, so the claim
      // figures beside it stay in that unit too: a converted balance next to an
      // unconverted minimum compares two currencies.
      const claimAmount = (value) => co.min_amount_exclusive
        ? `${escapeHtml(formatAmount(value, currency))} ${escapeHtml(currency)}`
        : escapeHtml(formatCurrency(value, currency));
      const minimumLabel = co.min_amount_exclusive ? `&gt; ${claimAmount(minAmount)}` : claimAmount(minAmount);

      const progressSection = comparable && minAmount > 0 && !eligibilityUnknown ? `
        <div class="claim-progress">
          <div class="claim-figures">
            <span>${t('app.claim.balance_html', { amount: claimAmount(progressBalance) })}</span>
            <span>${t('app.claim.minimum_html', { amount: minimumLabel })}</span>
          </div>
          ${co.min_amount_exclusive && !eligible && remaining === 0 ? '' : `<div class="payout-progress payout-progress-lg">
            <div class="payout-progress-bar ${eligible ? 'eligible' : ''}" style="width:${pctToMin.toFixed(0)}%"></div>
          </div>`}
          ${eligible === false && remaining > 0 ? `<p class="claim-why">${t('app.claim.remaining', { amount: claimAmount(remaining) })}</p>` : ''}
        </div>` : '';

      const notesSection = co.notes
        ? `<p class="claim-notes">${t('app.claim.notes_html', { notes: escapeHtml(co.notes) })}</p>`
        : '';

      const methodLabel = {
        redirect: t('app.claim.method.redirect'),
        api: t('app.claim.method.api'),
        manual: t('app.claim.method.manual'),
        auto: t('app.claim.method.auto'),
      };
      const extIcon = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M18 13v6a2 2 0 01-2 2H5a2 2 0 01-2-2V8a2 2 0 012-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/></svg>';

      // /api/earnings/breakdown sends dashboard_url only while the service is
      // in use (app/main.py Eligibility.link_shown).
      const dashboardUrl = webLink(co.dashboard_url);
      let actionSection = '';
      if (co.method === 'auto') {
        // Auto-settle services — always show the dashboard link (e.g. rewards page)
        actionSection = `<div class="claim-action">
             <p class="claim-why">${methodLabel.auto}</p>
             ${dashboardUrl ? `<a href="${escapeHtml(dashboardUrl)}" target="_blank" rel="noopener" class="btn btn-primary">${extIcon} ${t('app.claim.open_rewards')}</a>` : ''}
           </div>`;
      } else if (eligible && dashboardUrl) {
        actionSection = `<div class="claim-action">
             <p class="claim-why">${methodLabel[co.method] || methodLabel.redirect}</p>
             <a href="${escapeHtml(dashboardUrl)}" target="_blank" rel="noopener" class="btn btn-primary">${extIcon} ${t('app.claim.open_dashboard')}</a>
           </div>`;
      } else if (eligibilityUnknown) {
        actionSection = dashboardUrl
          ? `<div class="claim-action"><a href="${escapeHtml(dashboardUrl)}" target="_blank" rel="noopener" class="btn btn-ghost">${extIcon} ${t('app.claim.open_dashboard')}</a></div>`
          : '';
      } else if (!eligible) {
        actionSection = `<p class="claim-why">${t('app.claim.keep_running')}</p>`;
      }

      // The balance above is the last one read; say when, and warn when old.
      const age = readingAge(svc.last_updated);
      const ageSection = age
        ? `<p class="claim-why${age.stale ? ' text-warn' : ''}">${t('app.claim.as_of', { date: age.date })}</p>`
        : '';

      if (body) body.innerHTML = `
        <div class="claim-head">${statusText}</div>
        ${ageSection}
        ${progressSection}
        ${notesSection}
        ${actionSection}
      `;
    } catch (err) {
      if (body) body.innerHTML = `<p class="text-fail">${t('app.error', { error: escapeHtml(err.message) })}</p>`;
    }
  }

  // -----------------------------------------------------------
  // Service actions
  // -----------------------------------------------------------
  async function restartService(slug, workerId, instance) {
    const q = workerId != null ? `?worker_id=${workerId}${_instanceQuery(instance)}` : '';
    try {
      const out = await api(`/api/services/${slug}/restart${q}`, { method: 'POST' });
      toast(t('app.svc.restarting', { slug }), 'success');
      // A routed copy the worker started, but could not make that last through a power cut.
      if (out && out.warning) toast(out.warning, 'warning');
      refreshAccountLinks(true);
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  async function stopService(slug, workerId, instance) {
    const q = workerId != null ? `?worker_id=${workerId}${_instanceQuery(instance)}` : '';
    try {
      const out = await api(`/api/services/${slug}/stop${q}`, { method: 'POST' });
      toast(t('app.svc.stopped', { slug }), 'success');
      // A routed copy the worker stopped, but could not make that last through a power cut.
      if (out && out.warning) toast(out.warning, 'warning');
      refreshAccountLinks(true);
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  // Only ever on the user's click: CashPilot never stops a disabled account's
  // containers by itself (the user may be appealing and want them left alone).
  async function stopEverywhere(slug) {
    let svc;
    try {
      svc = (await api('/api/services/deployed')).find(s => s.slug === slug);
    } catch (err) {
      toast(err.message, 'error');
      return;
    }
    const copies = svc ? stoppableCopies(svc) : [];
    if (!copies.length) { toast(t('app.svc.not_running', { slug }), 'success'); return; }
    if (!await askConfirm(t('app.svc.stop_all_confirm', { name: svc.name, n: copies.length }))) return;
    const failed = [];
    const warnings = [];
    for (const inst of copies) {
      try {
        const out = await api(`/api/services/${encodeURIComponent(slug)}/stop?worker_id=${encodeURIComponent(inst.worker_id)}${_instanceQuery(inst.instance)}`, { method: 'POST' });
        // A routed copy the worker stopped, but could not make that last through a power cut.
        if (out && out.warning) warnings.push(`${inst.node}: ${out.warning}`);
      } catch (err) {
        failed.push(`${inst.node}: ${err.message}`);
      }
    }
    if (failed.length) toast(t('app.svc.stop_failed', { slug, where: failed.join('; ') }), 'error');
    else toast(t('app.svc.stopped_n', { slug, n: copies.length }), 'success');
    if (warnings.length) toast(warnings.join('; '), 'warning');
    refreshAccountLinks(true);
  }

  const _removingSlugs = new Set();

  // Only ever on the user's click: CashPilot never removes a discontinued
  // service's containers on its own. Removes containers on every reachable
  // managed box without deleting volumes and keeps past earnings history intact.
  async function removeEverywhere(slug) {
    if (_removingSlugs.has(slug)) return;
    _removingSlugs.add(slug);
    try {
      let services, workers;
      try {
        [services, workers] = await Promise.all([
          api('/api/services/deployed'),
          api('/api/workers'),
        ]);
      } catch (err) {
        toast(err.message, 'error');
        return;
      }
      const svc = (services || []).find(s => s.slug === slug);
      const name = (svc && svc.name) || slug;
      const boxes = removableBoxes(svc, workers, slug);
      const unreachable = unreachableBoxes(slug, workers, boxes);
      const unreachableNames = unreachable.map(b => b.node).join(', ');
      if (!boxes.length && !unreachable.length) { toast(t('app.svc.not_deployed', { slug }), 'success'); return; }
      if (!boxes.length) { toast(t('app.svc.remove_unreachable_only', { name, where: unreachableNames }), 'warning'); return; }
      const confirmText = unreachable.length
        ? t('app.svc.remove_all_confirm_unreachable', { name, n: boxes.length, where: unreachableNames })
        : t('app.svc.remove_all_confirm', { name, n: boxes.length });
      if (!await askConfirm({ text: confirmText, ok: t('app.attn.remove'), danger: true })) return;
      const failed = [];
      const pending = [];
      let removed = 0;
      for (const box of boxes) {
        try {
          const res = await api(`/api/services/${encodeURIComponent(slug)}?worker_id=${encodeURIComponent(box.worker_id)}`, { method: 'DELETE' });
          if (res && res.proxied_error) failed.push(`${box.node}: ${res.proxied_error}`);
          else if (res && res.status === 'removing') pending.push(box.node);
          else removed++;
        } catch (err) {
          failed.push(`${box.node}: ${err.message}`);
        }
      }
      if (failed.length) toast(t('app.svc.remove_failed', { slug, where: failed.join('; ') }), 'error');
      if (pending.length) toast(t('app.svc.remove_pending', { slug, where: pending.join(', ') }), 'warning');
      if (unreachable.length) {
        if (removed > 0) toast(t('app.svc.removed_boxes_unreachable', { name, n: removed, where: unreachableNames }), 'warning');
        else toast(t('app.svc.remove_unreachable_only', { name, where: unreachableNames }), 'warning');
      } else if (!failed.length && !pending.length) {
        toast(t('app.svc.removed_boxes', { name, n: boxes.length }), 'success');
      }
      refreshAccountLinks(true);
    } finally {
      _removingSlugs.delete(slug);
    }
  }

  async function startService(slug, workerId, instance) {
    const q = workerId != null ? `?worker_id=${workerId}${_instanceQuery(instance)}` : '';
    try {
      const out = await api(`/api/services/${slug}/start${q}`, { method: 'POST' });
      toast(t('app.svc.starting', { slug }), 'success');
      // A routed copy the worker started, but could not make that last through a power cut.
      if (out && out.warning) toast(out.warning, 'warning');
      refreshAccountLinks(true);
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  async function forgetDeployment(slug, workerId) {
    if (!await askConfirm(workerId != null ? t('app.svc.forget_box_confirm', { slug }) : t('app.svc.forget_confirm', { slug }))) return;
    const q = workerId != null ? `?worker_id=${encodeURIComponent(workerId)}` : '';
    try {
      await api(`/api/deployments/${encodeURIComponent(slug)}${q}`, { method: 'DELETE' });
      toast(t('app.svc.forgotten', { slug }), 'success');
      refreshAccountLinks();
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  // The critical volumes a box's refusal named, each with the time Docker made
  // it (its critical_set reads "name@time,..."), shown to the owner before the
  // password. Their yes returns that set as a query parameter, which the
  // approval binds: the box deletes those or nothing, never a volume mounted or
  // made again since. Null when the owner cancels.
  async function confirmCriticalVolumes(slug, place, refusal) {
    const reviewed = String(refusal?.critical_set || '');
    const made = new Map(reviewed.split(',').filter(Boolean).map((entry) => {
      const at = entry.lastIndexOf('@');
      return at < 0 ? [entry, ''] : [entry.slice(0, at), entry.slice(at + 1)];
    }));
    const when = (at) => (at === '' ? t('app.vol.gone') : at === '?' || at == null ? t('app.vol.no_time') : t('app.vol.made', { at }));
    const lines = (Array.isArray(refusal?.blocked) ? refusal.blocked : []).map((b) =>
      t('app.vol.line', { volume: b.volume, when: when(made.get(b.volume)), holds: b.holds }));
    if (!await askConfirm({ text: t('app.vol.confirm', { slug, place, lines: lines.join('\n') }), danger: true })) return null;
    return `critical_set=${encodeURIComponent(reviewed)}`;
  }

  // CashPilot Desktop deletes data that cannot be made again only on that
  // computer, and refuses that delete from here whatever the password. So the
  // owner is told at once, and not asked to review the volumes or for the password.
  // A partial restore has its own words: a Remove that keeps the data is
  // refused while it stays, so "keep the data" would lead back here.
  function _desktopKeepsCriticalData(slug, workerId, boxName, partialRestore = false) {
    const worker = (_detailWorkers || []).find((w) => String(w.id) === String(workerId));
    if (!isDesktopWorker(worker)) return false;
    toast(partialRestore
      ? t('app.vol.desktop_partial', { box: boxName, slug })
      : t('app.vol.desktop_critical', { box: boxName, slug }), 'error');
    return true;
  }

  // What a Remove's answer says about the volumes it was asked to delete:
  // success only when none stayed. byHandOn names the box when a Remove again
  // cannot reach a volume that stays: a custom service's Remove already
  // deleted its container and its record, so its row and button are gone and
  // a DELETE again finds nothing (no restore keeps a custom service held).
  function _removeToast(done, result, byHandOn) {
    // A volume the box could not delete stays, and stays marked half-written.
    // One another client replaced since the owner's review (or since the
    // restore made it) is that client's: the box keeps it, and Remove again
    // would not delete it either. A leftover row's first Remove can report
    // one with no review at all, so the text names no confirmation.
    const list = (v) => (Array.isArray(v) ? v : []);
    const replaced = list(result?.replaced_volumes);
    // Named by a restore record from an older worker with nothing that
    // proves it is the restore's: the box keeps it and the service stays
    // held until the owner deletes it.
    const unverified = list(result?.unverified_volumes);
    // Named on that record but unreadable just now: not known to be there,
    // so the owner is not sent to delete it by hand; Remove again reads it.
    const unread = list(result?.unread_volumes);
    const kept = list(result?.failed_volumes).filter((v) => !replaced.includes(v) && !unverified.includes(v) && !unread.includes(v));
    const notes = [];
    if (kept.length) {
      notes.push(byHandOn
        ? t('app.vol.kept_by_hand', { volumes: kept.join(', '), box: byHandOn })
        : t('app.vol.kept', { volumes: kept.join(', ') }));
    }
    if (replaced.length) notes.push(t('app.vol.replaced', { volumes: replaced.join(', ') }));
    if (unverified.length) notes.push(t('app.vol.unverified', { volumes: unverified.join(', ') }));
    if (unread.length) notes.push(t('app.vol.unread', { volumes: unread.join(', ') }));
    if (notes.length) toast(t('app.vol.done_but', { done, notes: notes.reduce((first, next) => t('app.vol.next', { first, next })) }), 'error');
    else toast(done, 'success');
  }

  // Remove a service. From a box's row (workerId, boxName) it goes to that box
  // only; from the service page it goes to the one online box, and never
  // takes the data with it. A row a restore that did not finish left
  // (leftover) removes only while that partial restore is still there.
  // Deleting the data asks for the owner's password only when it holds a
  // node identity or wallet: the box's own catalog decides that (it answers
  // critical_volume), then the critical delete goes, the server answers
  // step_up_required and api() asks, as for a restore.
  async function removeService(slug, workerId, boxName, leftover) {
    const pinned = workerId != null && workerId !== '';
    const fromBox = boxName || t('app.svc.worker_n', { id: workerId });
    if (!await askConfirm({ text: pinned ? t('app.svc.remove_from_confirm', { slug, box: fromBox }) : t('app.svc.remove_confirm', { slug }), ok: pinned ? t('app.detail.remove_box') : undefined, danger: true })) return;
    const box = (id) => `?worker_id=${encodeURIComponent(id)}`;
    // Its data goes only when the owner says so, never by default: the same
    // owner-only, audited delete a custom service's Remove offers. It is the
    // way to free the box for a restore of a backup. Only from a box's own
    // row: the service page names no box, and the server would pick the one
    // online box, which may not be the one the owner means.
    const params = pinned ? [`worker_id=${encodeURIComponent(workerId)}`] : [];
    // Typed: the slug must be typed before the data goes, so Enter, Enter by
    // reflex removes the container and keeps a node identity or wallet.
    const withData = pinned && _isOwner && await askConfirm({ text: t('app.svc.remove_data_confirm', { slug, box: fromBox }), typed: slug });
    if (withData) params.push('delete_volumes=true');
    // That row was drawn for a partial restore: a restore that finished since,
    // in another tab, is not what was meant, with its data or without, by the
    // owner or a writer. The worker then removes nothing.
    if (leftover === 'leftover') params.push('only_if_restore_unfinished=true');
    const path = (list) => `/api/services/${slug}${list.length ? `?${list.join('&')}` : ''}`;
    try {
      let result;
      try {
        result = await api(path(params), { method: 'DELETE' });
      } catch (err) {
        // The box kept everything: its data holds a node identity or wallet.
        // The owner's yes above was to that; the critical delete asks for the
        // password, as for a restore. It names the critical volumes this
        // refusal reported, and the approval binds them: the box deletes
        // those or nothing, never one mounted since.
        if (withData && err.code === 'critical_volume') {
          if (_desktopKeepsCriticalData(slug, workerId, fromBox, leftover === 'leftover')) return;
          const reviewed = await confirmCriticalVolumes(slug, fromBox, err.refusal);
          if (!reviewed) return;
          return removed(await api(path([...params, 'allow_delete_critical=true', reviewed]), { method: 'DELETE', body: {} }));
        }
        // A restore that did not finish left a half-written data volume, and
        // the worker keeps it marked until it goes. The way out is the same
        // owner-only, audited critical delete a custom service's Remove uses.
        if (err.code !== 'restore_unfinished') throw err;
        if (!_isOwner) throw new Error(t('app.svc.owner_only_delete', { error: err.message }));
        // The delete goes to the box that refused and to no other, even if
        // the online boxes changed while the owner read the question.
        const refused = pinned ? workerId : err.refusal.worker_id;
        if (refused == null) throw err;
        const name = err.refusal.worker_name || boxName || t('app.svc.worker_n', { id: refused });
        if (!await askConfirm({ text: t('app.svc.partial_confirm', { slug, name }), typed: slug })) return;
        // Only while that partial restore is still there: one restored since,
        // in another tab, is not what the owner agreed to delete. The box first
        // names the volumes it finds critical (the partial restore's always),
        // the owner reviews exactly those, and the approval binds them.
        const retry = `/api/services/${slug}${box(refused)}&delete_volumes=true&only_if_restore_unfinished=true`;
        try {
          result = await api(retry, { method: 'DELETE' });
        } catch (again) {
          if (again.code !== 'critical_volume') throw again;
          if (_desktopKeepsCriticalData(slug, refused, name, true)) return;
          const reviewed = await confirmCriticalVolumes(slug, name, again.refusal);
          if (!reviewed) return;
          result = await api(`${retry}&allow_delete_critical=true&${reviewed}`, { method: 'DELETE', body: {} });
        }
      }
      removed(result);
    } catch (err) {
      toast(err.message, 'error');
    }

    function removed(result) {
      _removeToast(pinned ? t('app.svc.removed_from', { slug, box: fromBox }) : t('app.svc.removed', { slug }), result);
      refreshAccountLinks(true, pinned);
      if (pinned) openServiceDetail(slug);
    }
  }

  // -----------------------------------------------------------
  // Log viewer
  // -----------------------------------------------------------
  let logPollTimer = null;

  // Docker starts every line with an RFC 3339 time in nanoseconds, which is
  // often longer than the message. It is shown in local time, without the
  // date when every line is from today; the full value is in its tooltip.
  const LOG_TIME = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(\.\d+)?(Z|[+-]\d{2}:\d{2}) ?/;

  function logEntries(text, now) {
    const pad = n => String(n).padStart(2, '0');
    const day = d => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
    const entries = String(text ?? '').replace(/\r?\n$/, '').split(/\r?\n/).map(raw => {
      const m = LOG_TIME.exec(raw);
      // Date reads at most milliseconds.
      const at = m ? new Date(`${m[1]}${(m[2] || '').slice(0, 4)}${m[3]}`) : null;
      if (!at || Number.isNaN(at.getTime())) return { stamp: '', day: '', time: '', message: raw };
      const time = `${pad(at.getHours())}:${pad(at.getMinutes())}:${pad(at.getSeconds())}`;
      return { stamp: m[0].trim(), day: day(at), time, message: raw.slice(m[0].length) };
    });
    const today = day(now || new Date());
    const stamped = entries.filter(e => e.stamp);
    const dated = stamped.some(e => e.day !== today);
    for (const e of entries) e.shown = e.stamp ? (dated ? `${e.day} ${e.time}` : e.time) : '';
    return { entries, width: stamped.length ? (dated ? 19 : 8) : 0 };
  }

  // The text each viewer shows, so a poll that brings nothing new keeps the
  // reader's selection and scroll position.
  const shownLogs = new WeakMap();

  function renderLogs(viewer, text) {
    if (!viewer) return;
    const value = String(text ?? '');
    // The day is part of the key: past midnight, today's times need their date.
    const shown = `${new Date().toDateString()}\n${value}`;
    if (shownLogs.get(viewer) === shown) return;
    const first = !shownLogs.has(viewer);
    const atEnd = viewer.scrollHeight - viewer.scrollTop - viewer.clientHeight < 24;
    shownLogs.set(viewer, shown);
    const { entries, width } = logEntries(value);
    const list = document.createElement('div');
    list.className = 'log-lines';
    list.style.setProperty('--log-ts', `${width}ch`);
    for (const e of entries) {
      const row = document.createElement('div');
      row.className = 'log-line';
      if (e.shown) {
        const ts = document.createElement('span');
        ts.className = 'log-ts';
        ts.title = e.stamp;
        ts.textContent = e.shown;
        row.append(ts);
      }
      row.append(document.createTextNode(e.message));
      list.append(row);
    }
    viewer.replaceChildren(list);
    // Follow new lines only while the reader is at the end.
    if (first || atEnd) viewer.scrollTop = viewer.scrollHeight;
  }

  function logNote(viewer, text) {
    if (!viewer) return;
    shownLogs.delete(viewer);
    viewer.textContent = text;
  }

  const LOG_WRAP_KEY = 'cashpilot-log-wrap';
  // Read once from storage, then kept here: a browser that refuses to read or
  // write storage still shows logs and still honours the toggle.
  let logWrap = null;

  function logWrapOn() {
    if (logWrap === null) {
      try { logWrap = localStorage.getItem(LOG_WRAP_KEY) === '1'; } catch { logWrap = false; }
    }
    return logWrap;
  }

  function applyLogWrap() {
    const wrap = logWrapOn();
    const viewer = document.getElementById('log-content');
    const button = document.getElementById('log-wrap-toggle');
    if (viewer) viewer.classList.toggle('log-wrap', wrap);
    if (button) button.setAttribute('aria-pressed', String(wrap));
  }

  function toggleLogWrap() {
    const viewer = document.getElementById('log-content');
    const atEnd = viewer && viewer.scrollHeight - viewer.scrollTop - viewer.clientHeight < 24;
    logWrap = !logWrapOn();
    try { localStorage.setItem(LOG_WRAP_KEY, logWrap ? '1' : '0'); } catch { /* kept in memory */ }
    applyLogWrap();
    // Wrapping changes every line's height: a reader at the end stays there.
    if (atEnd) viewer.scrollTop = viewer.scrollHeight;
  }

  // One message for each case, so a translation words the whole title.
  function logsTitle(slug, workerId, instance) {
    const copy = parseInt(instance);
    if (workerId == null) return t('logs.title_service', { slug });
    const worker = String(workerId);
    return copy > 1
      ? t('logs.title_copy', { slug, worker, copy: String(copy) })
      : t('logs.title_worker', { slug, worker });
  }

  async function viewLogs(slug, workerId, instance) {
    openModal('logs-modal');
    const title = document.getElementById('logs-modal-title');
    const viewer = document.getElementById('log-content');
    if (title) title.textContent = logsTitle(slug, workerId, instance);
    applyLogWrap();
    logNote(viewer, t('logs.loading'));

    if (logPollTimer) clearInterval(logPollTimer);
    const q = workerId != null ? `lines=200&worker_id=${workerId}${_instanceQuery(instance)}` : 'lines=200';

    async function fetchLogs() {
      try {
        const data = await api(`/api/services/${slug}/logs?${q}`);
        renderLogs(viewer, data.logs || t('logs.none'));
      } catch (err) {
        logNote(viewer, t('logs.load_failed', { error: err.message }));
      }
    }

    await fetchLogs();
    logPollTimer = setInterval(fetchLogs, 5000);
  }

  function stopLogPolling() {
    if (logPollTimer) {
      clearInterval(logPollTimer);
      logPollTimer = null;
    }
  }

  // -----------------------------------------------------------
  // Setup Wizard
  // -----------------------------------------------------------
  let wizardState = {
    step: 1,
    categories: [],
    selectedServices: [],
    deployed: [],
    deployAttempted: false,
  };

  async function initWizard() {
    wizardState = {
      step: 1, categories: [], selectedServices: [], deployed: [], deployAttempted: false,
      // false when the saved categories could not be read: then finishing
      // does not save an empty list over them.
      prefsLoaded: false,
      // The category a catalog Add put in, not the user. Left out when saving.
      addedCategory: null,
    };

    // Pre-populate from saved preferences
    try {
      const prefs = await api('/api/preferences');
      wizardState.prefsLoaded = true;
      if (prefs.selected_categories) {
        const saved = JSON.parse(prefs.selected_categories);
        if (Array.isArray(saved) && saved.length > 0) {
          wizardState.categories = saved;
          // Check matching category cards
          document.querySelectorAll('.category-card').forEach(card => {
            const cb = card.querySelector('input[type="checkbox"]');
            if (cb && saved.includes(cb.value)) {
              card.classList.add('selected');
              cb.checked = true;
            }
          });
        }
      }
    } catch (err) {
      // Preferences not available — no pre-population
    }

    // /setup?service=<slug>, from a catalog row: start on the setup step with
    // that service picked. Back still walks through categories and services.
    const wanted = new URLSearchParams(window.location.search).get('service');
    if (wanted) {
      let services = null;
      try { services = await api('/api/services/available'); } catch (err) { /* handled below */ }
      const pre = services && wizardPreselect(wanted, services, wizardState.categories);
      if (!services) {
        toast(t('app.wiz.no_catalog'), 'error');
      } else if (pre) {
        Object.assign(wizardState, pre);
        document.querySelectorAll('.category-card').forEach(card => {
          const cb = card.querySelector('input[type="checkbox"]');
          if (cb && pre.categories.includes(cb.value)) {
            card.classList.add('selected');
            cb.checked = true;
          }
        });
        updateWizardUI();
        loadWizardServices();
        loadWizardSetupForms();
      } else {
        toast(t('app.wiz.no_such_service', { slug: wanted }), 'warning');
      }
    }

    updateWizardUI();

    // Category card toggles
    document.querySelectorAll('.category-card').forEach(card => {
      card.addEventListener('click', () => {
        card.classList.toggle('selected');
        const cb = card.querySelector('input[type="checkbox"]');
        if (cb) cb.checked = card.classList.contains('selected');
        wizardState.categories = Array.from(document.querySelectorAll('.category-card.selected input'))
          .map(input => input.value);
        if (cb && cb.value === wizardState.addedCategory) wizardState.addedCategory = null;
      });
    });
  }

  // What the wizard starts with when it opens on one service: the service
  // selected, step 3, and its category selected too (step 2 lists services by
  // category). addedCategory names it when the user had not saved it, so
  // finishing leaves it out. null when the slug is not in the catalog.
  function wizardPreselect(slug, services, savedCategories) {
    const svc = (services || []).find(s => s.slug === slug);
    if (!svc) return null;
    const categories = [...(savedCategories || [])];
    let addedCategory = null;
    if (svc.category && !categories.includes(svc.category)) {
      categories.push(svc.category);
      addedCategory = svc.category;
    }
    return { step: 3, categories, selectedServices: [svc.slug], addedCategory };
  }

  // What finishing the wizard saves. The category a catalog Add put in is not
  // the user's pick, so it is left out. And when the saved list could not be
  // read, an empty list is not saved over it: that would wipe it unseen.
  function wizardPreferencesBody(state) {
    const body = {
      timezone: Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC',
      setup_completed: 1,
    };
    const categories = state.categories.filter(c => c !== state.addedCategory);
    if (state.prefsLoaded || categories.length) body.selected_categories = JSON.stringify(categories);
    return body;
  }

  function wizardNext() {
    if (wizardState.step === 1 && wizardState.categories.length === 0) {
      toast(t('app.wiz.pick_category'), 'warning');
      return;
    }
    if (wizardState.step === 2 && wizardState.selectedServices.length === 0) {
      toast(t('app.wiz.pick_service'), 'warning');
      return;
    }
    if (wizardState.step < 4) {
      wizardState.step++;
      updateWizardUI();
      if (wizardState.step === 2) loadWizardServices();
      if (wizardState.step === 3) loadWizardSetupForms();
      if (wizardState.step === 4) {
        renderWizardOutcome();
        // Persist category/service selections
        api('/api/preferences', { method: 'POST', body: wizardPreferencesBody(wizardState) }).catch(() => {});
      }
    }
  }

  function renderWizardOutcome() {
    // Say what actually happened.
    //
    // The final screen was unconditional markup: "You're all set! Your services
    // are being deployed." It said that whether five services deployed, or none
    // did, or every deploy 403'd — wizardState.deployed was written twice and
    // read nowhere. A user whose deploys all failed was congratulated and sent
    // to an empty dashboard with no idea anything had gone wrong.
    const title = document.getElementById('wizard-done-title');
    const text = document.getElementById('wizard-done-text');
    if (!title || !text) return;
    const done = wizardState.deployed || [];
    const wanted = wizardState.selectedServices || [];
    if (done.length === 0) {
      // Three different nothings, and only one is a failure. Skipping step 3
      // reaches here with services selected and no deploy attempted, which is
      // not the same as every deploy failing — telling someone their deploys
      // failed when none were tried sends them hunting a problem that is not
      // there.
      if (!wizardState.deployAttempted) {
        title.textContent = t('app.wiz.saved_title');
        text.textContent = wanted.length
          ? t('app.wiz.saved_choices')
          : t('app.wiz.saved_none');
        return;
      }
      title.textContent = t('app.wiz.nothing_title');
      text.textContent = t('app.wiz.nothing_text');
      return;
    }
    const missed = wanted.filter(s => !done.includes(s));
    title.textContent = missed.length ? t('app.wiz.partly_title') : t('app.wiz.done_title');
    const names = done.map(escapeHtml).join(', ');
    text.textContent = missed.length
      ? t('app.wiz.partly_text', { names, n: missed.length })
      : t('app.wiz.done_text', { names });
  }

  function wizardPrev() {
    if (wizardState.step > 1) {
      wizardState.step--;
      updateWizardUI();
    }
  }

  function updateWizardUI() {
    // Update step indicators
    document.querySelectorAll('.wizard-step').forEach((el, i) => {
      const num = i + 1;
      el.classList.remove('active', 'completed');
      if (num === wizardState.step) el.classList.add('active');
      else if (num < wizardState.step) el.classList.add('completed');
    });

    // Update connectors
    document.querySelectorAll('.wizard-step-connector').forEach((el, i) => {
      el.classList.toggle('completed', i + 1 < wizardState.step);
    });

    // Show active panel
    document.querySelectorAll('.wizard-panel').forEach((el, i) => {
      el.classList.toggle('active', i + 1 === wizardState.step);
    });

    // Button visibility
    const prevBtn = document.getElementById('wizard-prev');
    const nextBtn = document.getElementById('wizard-next');
    if (prevBtn) prevBtn.style.display = wizardState.step > 1 ? '' : 'none';
    if (nextBtn) {
      if (wizardState.step === 4) {
        nextBtn.style.display = 'none';
      } else if (wizardState.step === 3) {
        nextBtn.textContent = t('app.wiz.skip');
        nextBtn.style.display = '';
      } else {
        nextBtn.textContent = t('app.wiz.next');
        nextBtn.style.display = '';
      }
    }
  }

  // Cached worker container data for wizard
  let _wizardWorkerSlugs = {};  // slug -> node count
  let _wizardWorkers = [];      // full workers array from /api/workers

  async function loadWizardServices() {
    const container = document.getElementById('wizard-services');
    if (!container) return;

    try {
      // Fetch services and worker data in parallel
      const [services, workers] = await Promise.all([
        api('/api/services/available'),
        api('/api/workers').catch(() => []),
      ]);

      // Cache full workers list and count how many nodes run each slug
      _wizardWorkers = workers;
      _wizardWorkerSlugs = {};
      for (const w of workers) {
        const slugs = new Set((w.containers || []).map(c => c.slug).filter(Boolean));
        for (const s of slugs) {
          _wizardWorkerSlugs[s] = (_wizardWorkerSlugs[s] || 0) + 1;
        }
      }

      const filtered = services.filter(s =>
        wizardState.categories.includes(s.category)
      );
      if (filtered.length === 0) {
        container.innerHTML = `<p class="empty-state-text">${t('app.wiz.no_services')}</p>`;
        return;
      }
      container.innerHTML = filtered.map(renderWizardServiceCard).join('');
    } catch (err) {
      container.innerHTML = `<p class="empty-state-text">${t('app.wiz.load_failed')}</p>`;
    }
  }

  function renderWizardServiceCard(svc) {
    const isSelected = wizardState.selectedServices.includes(svc.slug);
    const isDeployed = svc.deployed;
    const isManual = svc.manual_only;
    const totalNodes = svc.node_count || 0;

    const classes = ['service-card'];
    if (isSelected) classes.push('selected');
    if (isDeployed) classes.push('deployed');
    if (isManual) classes.push('manual-only');

    let deployedBadge = '';
    if (totalNodes > 0) {
      const label = t('app.wiz.deployed_nodes', { n: totalNodes });
      deployedBadge = `<span class="deployed-badge"><svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3"><polyline points="20 6 9 17 4 12"/></svg> ${label}</span>`;
    }

    // Platform notice for manual-only services
    let manualNotice = '';
    if (isManual && svc.category === 'mining') {
      // A pool tracked by payout address: there is no app to install.
      manualNotice = `<div class="manual-notice">${t('app.wiz.pool_notice')}</div>`;
    } else if (isManual) {
      const platforms = (svc.platforms || []).map(p => escapeHtml(platformName(p))).join('/');
      manualNotice = `<div class="manual-notice">${svc.has_collector
        ? t('app.wiz.platform_only', { platforms: platforms || 'Desktop' })
        : t('app.wiz.platform_only_no_reader', { platforms: platforms || 'Desktop' })}</div>`;
    }

    // A real checkbox inside the card, as on the categories step: Tab reaches
    // each card in order, Space ticks it, and a screen reader reads the name
    // and whether it is picked. The card's own click stays the mouse's way in;
    // Space on the box clicks it too, so both go through toggleWizardService.
    const id = `wiz-svc-${escapeHtml(svc.slug)}`;
    return `
    <div class="${classes.join(' ')}" data-slug="${escapeHtml(svc.slug)}" data-action="toggleWizardService" data-a1="${escapeHtml(svc.slug)}">
      <input type="checkbox" class="wizard-service-cb" value="${escapeHtml(svc.slug)}"${isSelected ? ' checked' : ''}
        aria-labelledby="${id}-name" aria-describedby="${id}-desc">
      <div class="service-card-header">
        <div class="service-icon" aria-hidden="true">${escapeHtml((svc.name || '?')[0])}</div>
        <div>
          <div class="service-name" id="${id}-name">${escapeHtml(svc.name)}</div>
          <span class="badge badge-category">${escapeHtml(categoryLabel(svc.category))}</span>
        </div>
      </div>
      <div class="service-desc" id="${id}-desc">${escapeHtml(svc.short_description || '')}</div>
      ${manualNotice}
      <div class="service-meta">
        ${svc.requirements && svc.requirements.residential_ip ? `<span class="badge badge-residential">${svc.requirements.vps_ip === true ? t('app.wiz.residential_preferred') : t('app.wiz.residential')}</span>` : ''}
        ${deployedBadge}
      </div>
    </div>`;
  }

  function toggleWizardService(slug) {
    // Resolves its own element. It used to take one as a second argument, fed
    // by `data-a2="this"` — a leftover from the inline-handler migration, where
    // `this` really was the element. delegate.js reads arguments out of
    // `dataset`, and dataset values are ALWAYS strings, so the handler received
    // the literal string "this" and threw on `.classList`.
    //
    // The throw was the harmless half. The selection is mutated BEFORE the
    // line that throws, so a click updated wizardState and then died before
    // highlighting anything: no visual feedback, and a second click silently
    // deselected a service the user could not see was selected. They then
    // pressed Next and were told to select something.
    const card = document.querySelector(`#wizard-services .service-card[data-slug="${CSS.escape(slug)}"]`)
      || document.querySelector(`.service-card[data-slug="${CSS.escape(slug)}"]`);
    const idx = wizardState.selectedServices.indexOf(slug);
    if (idx >= 0) {
      wizardState.selectedServices.splice(idx, 1);
      card?.classList.remove('selected');
    } else {
      wizardState.selectedServices.push(slug);
      card?.classList.add('selected');
    }
    // The card's checkbox says the same, for the keyboard and a screen reader.
    // Space on it has already flipped it; a click on the card has not.
    const box = card?.querySelector('.wizard-service-cb');
    if (box) box.checked = idx < 0;
  }

  async function loadWizardSetupForms() {
    const container = document.getElementById('wizard-setup-forms');
    if (!container) return;

    container.innerHTML = '<div class="spinner spinner-block"></div>';

    try {
      const [services, workers] = await Promise.all([
        api('/api/services/available'),
        _wizardWorkers.length ? Promise.resolve(_wizardWorkers) : api('/api/workers').catch(() => []),
      ]);
      _wizardWorkers = workers;
      const selected = services.filter(s => wizardState.selectedServices.includes(s.slug));
      _setupServices.clear();
      container.innerHTML = selected.map(svc => renderServiceSetupForm(svc, workers)).join('');
      loadDeployRisk();
      for (const svc of selected) loadRouteChoices(svc.slug, container);
    } catch (err) {
      container.innerHTML = `<p class="empty-state-text">${t('app.wiz.details_failed')}</p>`;
    }
  }

  // Earnings tracking takes a SECOND set of credentials.
  //
  // The container credentials only configure the container; the dashboard shows
  // no balance until the same values are entered again under Settings →
  // Collectors. The service-detail view said so; the setup wizard — the one
  // screen a new user actually sees — did not, so the expected end state of
  // onboarding was a dashboard reading zero (CashPilot-p6s).
  //
  // One function rather than two copies: a notice that exists twice drifts, and
  // the wizard's version is the one that matters most.
  // A provider with no account to sign up for (referral.account: false, e.g. a
  // relay that needs only a wallet): its link opens the provider's site, so the
  // button says Visit. "Sign Up" there sent people looking for an account form.
  function hasAccount(svc) {
    return !(svc.referral && svc.referral.account === false);
  }

  // The Sign Up buttons open the maintainer's referral link, and the person
  // clicking should know that before the click, not from a README section they
  // never open. Shown only where the catalog records a referral code: a bare
  // signup_url (no programme, or none found yet) is not a referral link.
  // The new user's bonus goes first when the catalog records one: it is the
  // reason to use this link at all, and it used to sit only on the detail page.
  // Some signups never read the code from the link (Dawn's extension asks for
  // it, Gradient's form ignores the URL): referral.code_entry is then the code
  // to type, shown with a Copy button so a user who signs up here still
  // credits the referral.
  function referralNote(svc) {
    const ref = svc.referral || {};
    // The note goes with the signup link: none once the service is in use.
    if (!signupLink(svc) || !ref.code || !ref.signup_url) return '';
    const referee = ref.bonus && ref.bonus.referee;
    const typed = ref.code_entry
      ? `<p class="referral-code" data-signup="${escapeHtml(svc.slug)}">${t('app.ref.type_code_html', { name: escapeHtml(svc.name), code: escapeHtml(ref.code_entry) })} ${codeEntryCopy(svc, t('app.ref.copy'))}</p>`
      : '';
    const note = referee
      ? t('app.ref.note_bonus_html', { bonus: escapeHtml(referee) })
      : t('app.ref.note');
    return `${typed}<p class="referral-note" data-signup="${escapeHtml(svc.slug)}">${note}</p>`;
  }

  // The Copy button for a code typed by hand (referral.code_entry), or '' when the
  // link carries the code. Its accessible name says what it copies.
  function codeEntryCopy(svc, label) {
    const ref = svc.referral || {};
    if (!ref.code || !ref.signup_url || !ref.code_entry) return '';
    const code = escapeHtml(ref.code_entry);
    const name = escapeHtml(t('app.ref.copy_label', { name: svc.name, code: ref.code_entry }));
    return `<button class="btn btn-ghost btn-sm" data-action="copyText" data-a1="${code}" aria-label="${name}" title="${name}">${label}</button>`;
  }

  function collectorCredentialsNotice(slug) {
    return `
        <div class="inline-note">
          ${t('app.wiz.collector_notice_html', { attrs: `href="#" data-action="openCredentialModal" data-prevent="1" data-a1="${escapeHtml(slug)}"` })}
        </div>`;
  }

  const _setupServices = new Map();

  function _setupSignupHtml(svc) {
    const accountRequired = hasAccount(svc);
    // '' once a referral provider is in use: no signup button then.
    const signupUrl = signupLink(svc);
    const signupMark = hasReferral(svc) ? ` data-signup="${escapeHtml(svc.slug)}"` : '';
    const signupAttrs = `href="${escapeHtml(signupUrl)}"${signupMark} target="_blank" rel="noopener"`;
    if (svc.manual_only && svc.category === 'mining') {
      return `
          <a href="${globalThis.CP_BASE || ''}/settings#collector-${escapeHtml(svc.slug)}" class="btn btn-primary btn-sm">${t('app.wiz.add_payout_address')}</a>
          ${signupUrl ? `<a ${signupAttrs} class="btn btn-ghost btn-sm">
            ${t('app.wiz.start_mining', { name: escapeHtml(svc.name) })}
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M18 13v6a2 2 0 01-2 2H5a2 2 0 01-2-2V8a2 2 0 012-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/></svg>
          </a>` : ''}
          <a href="https://geiserx.github.io/CashPilot/guides/${encodeURIComponent(svc.slug)}/" target="_blank" rel="noopener" class="btn btn-ghost btn-sm">
            ${t('app.wiz.setup_guide')}
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M2 3h6a4 4 0 014 4v14a3 3 0 00-3-3H2z"/><path d="M22 3h-6a4 4 0 00-4 4v14a3 3 0 013-3h7z"/></svg>
          </a>
          ${referralNote(svc)}`;
    }
    if (svc.manual_only) {
      const manualBtnLabel = accountRequired ? t('app.wiz.sign_up_for', { name: escapeHtml(svc.name) }) : t('app.wiz.visit_name', { name: escapeHtml(svc.name) });
      return `
          ${signupUrl ? `<a ${signupAttrs} class="btn btn-primary btn-sm">
            ${manualBtnLabel}
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M18 13v6a2 2 0 01-2 2H5a2 2 0 01-2-2V8a2 2 0 012-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/></svg>
          </a>` : ''}
          <a href="https://geiserx.github.io/CashPilot/guides/${encodeURIComponent(svc.slug)}/" target="_blank" rel="noopener" class="btn btn-ghost btn-sm">
            ${t('app.wiz.setup_guide')}
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M2 3h6a4 4 0 014 4v14a3 3 0 00-3-3H2z"/><path d="M22 3h-6a4 4 0 00-4 4v14a3 3 0 013-3h7z"/></svg>
          </a>
          ${referralNote(svc)}`;
    }
    return `
        <p class="setup-line setup-links">
          ${signupUrl ? `<span${signupMark}>${t('app.wiz.new_to', { name: escapeHtml(svc.name) })}</span>
          <a ${signupAttrs} class="btn btn-primary btn-sm">
            ${accountRequired ? t('app.wiz.sign_up') : t('app.wiz.visit')}
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M18 13v6a2 2 0 01-2 2H5a2 2 0 01-2-2V8a2 2 0 012-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/></svg>
          </a>` : ''}
          <a href="https://geiserx.github.io/CashPilot/guides/${encodeURIComponent(svc.slug)}/" target="_blank" rel="noopener" class="btn btn-ghost btn-sm">
            ${t('app.wiz.setup_guide')}
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M2 3h6a4 4 0 014 4v14a3 3 0 00-3-3H2z"/><path d="M22 3h-6a4 4 0 00-4 4v14a3 3 0 013-3h7z"/></svg>
          </a>
        </p>
        ${referralNote(svc)}`;
  }

  function renderServiceSetupForm(svc, workers) {
    _setupServices.set(svc.slug, svc);
    const accountRequired = hasAccount(svc);
    const signupRegion = `<div class="setup-signup-region" data-setup-signup="${escapeHtml(svc.slug)}">${_setupSignupHtml(svc)}</div>`;

    // A mining pool with no image is tracked by its payout address: CashPilot
    // runs nothing, and the address goes in Settings, where the collector reads it.
    if (svc.manual_only && svc.category === 'mining') {
      return `
      <div class="card setup-card" id="setup-${escapeHtml(svc.slug)}">
        <div class="card-header">
          <h3 class="section-title">${escapeHtml(svc.name)}</h3>
          <span class="badge badge-category">${escapeHtml(categoryLabel(svc.category))}</span>
        </div>
        <div class="setup-body">
          <p class="setup-line">
            ${t('app.wiz.pool_html')}
          </p>
          ${signupRegion}
        </div>
      </div>`;
    }

    // Manual-only services: show signup link + earnings tracking notice + any env fields
    if (svc.manual_only) {
      const platforms = (svc.platforms || []).map(p => escapeHtml(platformName(p))).join(', ');
      const manualEnvFields = envInputFields(svc, svc.docker && svc.docker.env);
      return `
      <div class="card setup-card" id="setup-${escapeHtml(svc.slug)}">
        <div class="card-header">
          <h3 class="section-title">${escapeHtml(svc.name)}</h3>
          <span class="badge badge-category">${escapeHtml(categoryLabel(svc.category))}</span>
        </div>
        <div class="setup-body">
          <p class="setup-line text-warn">
            ${t('app.wiz.no_image_html', { platforms: platforms || 'Desktop' })}
          </p>
          <p class="setup-line">
            ${svc.has_collector ? t('app.wiz.install_app') : t('app.wiz.install_no_reader')}
          </p>
          ${signupRegion}
          ${manualEnvFields ? `<div class="setup-fields">${manualEnvFields}</div>` : ''}
        </div>
      </div>`;
    }

    const envFields = envInputFields(svc, svc.docker && svc.docker.env, { workers });
    const needsThirdPartyAck = requiresThirdPartySecretAck(svc);

    return `
    <div class="card setup-card" id="setup-${escapeHtml(svc.slug)}">
      <div class="card-header">
        <h3 class="section-title">${escapeHtml(svc.name)}</h3>
        <span class="badge badge-category">${escapeHtml(categoryLabel(svc.category))}</span>
        ${thirdPartyBadge(svc)}
      </div>

      <div class="setup-body">
        ${signupRegion}
        ${accountRequired ? `<p class="setup-line muted">${t('app.wiz.have_account')}</p>` : ''}
      </div>

      <!-- IP attribution and LAN isolation, before the Deploy button. Filled
           by loadDeployRisk once the forms are in the DOM. -->
      <div class="deploy-risk-card setup-risk" data-slug="${escapeHtml(svc.slug)}" style="display:none;">
        <div class="deploy-risk-body"></div>
      </div>

      ${envFields}

      ${svc.has_collector ? collectorCredentialsNotice(svc.slug) : ''}

      ${(() => {
        const onlineWorkers = onlineDeployWorkers(workers);
        const { rows: workerRows, allDeployed } = workerCheckboxList(svc, onlineWorkers, 'setup-deploy-worker-cb');

        if (onlineWorkers.length === 0) {
          return `<p class="setup-line muted">${t('app.wiz.no_workers')}</p>`;
        }

        if (allDeployed) {
          return `<p class="setup-line"><span class="status-dot running"></span> ${t('app.wiz.deployed_everywhere')}</p>`;
        }

        return `
        <div class="setup-workers">
          <div class="form-label">${t('app.wiz.deploy_to')}</div>
          <div id="setup-worker-list-${escapeHtml(svc.slug)}">${workerRows}</div>
          ${svc.custom ? '' : routeChoiceSection(svc)}
        </div>
        ${thirdPartySecretAckSection(svc)}
        <div class="setup-deploy">
          <button class="btn btn-primary" data-action="deployService" data-a1="${escapeHtml(svc.slug)}"${needsThirdPartyAck ? ` data-third-party-ack-btn="${escapeHtml(svc.slug)}"` : ''}${!_isOwner ? ` disabled title="${t('app.owner_required')}"` : needsThirdPartyAck ? ` disabled title="${escapeHtml(t('app.dep.third_party_secret_ack_required'))}"` : ''}>
            ${t('app.wiz.deploy_name', { name: escapeHtml(svc.name) })}
          </button>
          <span class="deploy-status" id="deploy-status-${escapeHtml(svc.slug)}"></span>
        </div>`;
      })()}
    </div>`;
  }

  // Deploy `slug` to the given worker node ids: collect the env inputs, validate the
  // required fields, POST per worker, and surface each per-worker failure. Shared by both
  // deploy entry points (the setup wizard and the catalog/detail view) so validation and
  // error reporting are identical — the detail view previously skipped validation and
  // swallowed server errors silently.
  // Ask preflight about every target node, and put anything it objects to in
  // front of the user before the deploy rather than after.
  //
  // Returns true to proceed. A preflight that cannot be reached returns TRUE:
  // the check is advice, and failing to fetch advice is not grounds for
  // blocking a deploy the user asked for. Silence here means "no opinion", not
  // "no risk", which is why nothing is displayed in that case either.
  // `counts` (worker id -> Instances count) lets the caller deploy the very
  // counts assessed here; without it each count is read from the form.
  async function _confirmPreflight(slug, workerIds, counts) {
    // Each assessment sees the whole deployment, including workers that
    // share an exit and would not count against each other if checked alone.
    const planned = workerIds.join(',');
    const assessments = await Promise.allSettled(
      workerIds.map(async id => {
        // Without the copy count, preflight treats an existing copy as a replacement.
        const n = counts ? counts.get(id) : _instancesFor(slug, id);
        const copies = n === undefined ? '' : `&instances=${encodeURIComponent(n)}`;
        // Advice is optional, so an unresponsive request must have a deadline.
        return api(
          `/api/services/${slug}/preflight?worker_id=${encodeURIComponent(id)}&planned=${encodeURIComponent(planned)}${copies}`,
          {signal: AbortSignal.timeout(5000)},
        );
      })
    );

    // Show the hosting terms when the selected box reports a hosting exit.
    // Keep routine advice out of the confirmation.
    const serious = [];
    assessments.forEach((result, i) => {
      if (result.status === 'rejected') {
        console.warn('Preflight unavailable for worker:', workerIds[i], result.reason);
        return;
      }
      const a = result.value;
      (a && a.findings ? a.findings : [])
        .filter(f => f.verdict === 'will_earn_nothing' || f.kind === 'hosting_note' || a.blocking)
        .forEach(f => serious.push({worker: workerIds[i], message: f.message}));
    });
    if (!serious.length) return true;

    const lines = serious.map(s => `• ${s.message}`).join('\n\n');
    return askConfirm({ text: t('app.dep.preflight_confirm', { slug, lines }), danger: true });
  }

  // The device names a deploy of `slug` with `env` would rename, one line per
  // name ("box: label old -> new"), named by box, and the ids of those boxes.
  // A box whose deploy with `env` would lack a required value cannot be renamed
  // this way: it goes to `skipped`, with what it lacks. A box whose original is
  // renamed but whose proxied copies kept the old name (their rebuild failed or
  // was skipped) goes to `copyLines`/`copyIds`: only those copies are rebuilt.
  // Throws when the check fails.
  async function _deviceRenameLines(slug, workerIds, env) {
    const answers = await Promise.all(workerIds.map(id =>
      api(`/api/deploy/${encodeURIComponent(slug)}/device-names?worker_id=${encodeURIComponent(id)}`, { method: 'POST', body: { env } })
    ));
    const lines = [], skipped = [], skippedIds = [], ids = [], copyLines = [], copyIds = [];
    answers.forEach((a, i) => {
      const box = (a && a.worker) || t('app.dep.node_n', { id: workerIds[i] });
      const renames = (a && a.renames) || [];
      const copies = (a && a.copies) || [];
      if (!renames.length && copies.length) {
        copyIds.push(workerIds[i]);
        copies.forEach(c => copyLines.push(t('app.dep.copy_old_name', { box, copy: c })));
        return;
      }
      if (!renames.length) return;
      const missing = (a && a.missing) || [];
      if (missing.length) {
        skipped.push(t('app.dep.rename_missing', { box, missing: missing.join(', ') }));
        skippedIds.push(workerIds[i]);
        return;
      }
      ids.push(workerIds[i]);
      renames.forEach(r => lines.push(`• ${box}: ${r.label} ${r.old} -> ${r.new}`));
    });
    return { lines, skipped, skippedIds, ids, copyLines, copyIds };
  }

  // A box that still runs under the old shared device name ("cashpilot-cashpilot")
  // keeps it unless the user agrees to the new one: a new name is a new device to
  // the provider. Ask once for every node in this deploy, showing each name
  // old -> new. Returns true to rename. A check that cannot be reached returns
  // false, which keeps every name as it is.
  async function _confirmDeviceRenames(slug, workerIds, env) {
    let lines, skipped;
    try {
      ({ lines, skipped } = await _deviceRenameLines(slug, workerIds, env));
    } catch (err) {
      console.warn('Device-name check unavailable, keeping names:', err);
      return false;
    }
    if (!lines.length) return false;
    return askConfirm(skipped.length
      ? t('app.dep.rename_confirm_skipped', { slug, lines: lines.join('\n'), skipped: skipped.join('\n') })
      : t('app.dep.rename_confirm', { slug, lines: lines.join('\n') }));
  }

  // -----------------------------------------------------------
  // Wallet seed kept in the node's own file (catalog seed_file,
  // app/wallet_seed.py). The phrase never reaches CashPilot's database: the
  // worker that runs the node makes or takes it, and this page shows a new
  // one once. Nothing here stores it; the modal forgets it when it closes.
  // -----------------------------------------------------------
  let _walletFieldSeq = 0;

  function walletSeedField(svc, env) {
    const n = ++_walletFieldSeq;
    const name = `wallet-${escapeHtml(svc.slug)}-${n}`;
    return `
      <div class="form-group wallet-seed" data-wallet-slug="${escapeHtml(svc.slug)}">
        <div class="form-label">${escapeHtml(env.label || t('app.wallet.label'))}</div>
        <label class="wallet-choice"><input type="radio" name="${name}" value="generate" checked
          data-action="walletChoice" data-a1="event"> ${t('app.wallet.create')}</label>
        <label class="wallet-choice"><input type="radio" name="${name}" value="import"
          data-action="walletChoice" data-a1="event"> ${t('app.wallet.import')}</label>
        <textarea class="form-input wallet-phrase" rows="2" autocomplete="off" autocapitalize="off"
          spellcheck="false" placeholder="${t('app.wallet.phrase_placeholder')}" hidden></textarea>
        <div class="form-hint">${t('app.wallet.hint')}</div>
      </div>`;
  }

  function walletChoice(event) {
    const input = event && event.target;
    const box = input && input.closest('.wallet-seed');
    const phrase = box && box.querySelector('.wallet-phrase');
    if (!phrase) return;
    phrase.hidden = input.value !== 'import';
    if (phrase.hidden) phrase.value = '';
  }

  // The wallet box of this service's visible deploy form, or null. The setup
  // wizard and the service window can both hold one: root is the form in use.
  function _walletBox(slug, root) {
    const boxes = [...(root || document).querySelectorAll(`.wallet-seed[data-wallet-slug="${CSS.escape(slug)}"]`)];
    return boxes.find(b => b.offsetParent !== null) || boxes[0] || null;
  }

  // {mode, phrase} for the deploy body, undefined for a service without the
  // box, or null when the form is not ready (it says why).
  function _walletRequest(slug, workerIds, root) {
    const box = _walletBox(slug, root);
    if (!box) return undefined;
    const picked = box.querySelector('input[type="radio"]:checked');
    const mode = picked ? picked.value : 'generate';
    if (mode !== 'import') return { mode: 'generate' };
    const area = box.querySelector('.wallet-phrase');
    const phrase = (area && area.value || '').trim().toLowerCase().split(/\s+/).filter(Boolean).join(' ');
    if (!phrase) {
      if (area) area.style.borderColor = 'var(--error)';
      toast(t('app.wallet.paste'), 'warning');
      return null;
    }
    if (workerIds.length > 1) {
      toast(t('app.wallet.one_node'), 'warning');
      return null;
    }
    if (area) area.style.borderColor = '';
    return { mode: 'import', phrase };
  }

  // Three distinct word positions (1-based), in order.
  function _quizPositions(count) {
    const picks = new Set();
    const pool = new Uint32Array(16);
    while (picks.size < Math.min(3, count)) {
      crypto.getRandomValues(pool);
      for (const v of pool) {
        if (picks.size >= Math.min(3, count)) break;
        picks.add((v % count) + 1);
      }
    }
    return [...picks].sort((a, b) => a - b);
  }

  // Shows a phrase in the wallet modal. reveal: no quiz, just Close. Resolves
  // when it closes, to true when the owner proved they wrote it down.
  function showWalletPhrase(phrase, { title, intro, address, reveal = false } = {}) {
    const overlay = document.getElementById('wallet-modal');
    const body = document.getElementById('wallet-modal-body');
    if (!overlay || !body) return Promise.resolve(false);
    let words = String(phrase || '').split(' ');
    document.getElementById('wallet-modal-title').textContent = title || t('app.wallet.new_title');
    return new Promise((resolve) => {
      let done = false;
      let proved = false;
      const finish = () => {
        if (done) return;
        done = true;
        watcher.disconnect();
        // Forget it: nothing of the phrase stays in the page.
        body.innerHTML = '';
        words = [];
        overlay.classList.remove('open');
        if (!reveal && !proved) {
          toast(t('app.wallet.closed_early'), 'warning');
        }
        resolve(proved);
      };
      const watcher = new MutationObserver(() => { if (!overlay.classList.contains('open')) finish(); });
      const showWords = () => {
        body.innerHTML = `
          <p>${escapeHtml(intro || '')}</p>
          <ol class="seed-words">${words.map(w => `<li><span class="seed-word">${escapeHtml(w)}</span></li>`).join('')}</ol>
          ${address ? `<p class="form-hint">${t('app.wallet.address_html', { address: escapeHtml(address) })}</p>` : ''}
          <p class="inline-note inline-note-warn">${t('app.wallet.warning')}</p>
          <div class="modal-actions modal-actions-end">
            ${reveal
              ? `<button class="btn btn-primary" id="wallet-close-btn">${t('app.close')}</button>`
              : `<button class="btn btn-primary" id="wallet-next-btn">${t('app.wallet.wrote_down')}</button>`}
          </div>`;
        const next = document.getElementById('wallet-next-btn');
        if (next) next.onclick = showQuiz;
        const close = document.getElementById('wallet-close-btn');
        if (close) close.onclick = finish;
      };
      const showQuiz = () => {
        const asked = _quizPositions(words.length);
        body.innerHTML = `
          <p>${t('app.wallet.quiz_intro')}</p>
          ${asked.map(n => `
            <div class="form-group">
              <label class="form-label" for="wallet-quiz-${n}">${t('app.wallet.word_n', { n })}</label>
              <input class="form-input wallet-quiz" id="wallet-quiz-${n}" data-pos="${n}" autocomplete="off" autocapitalize="off" spellcheck="false">
            </div>`).join('')}
          <div id="wallet-quiz-error" class="form-error" style="display:none;"></div>
          <div class="modal-actions modal-actions-end">
            <button class="btn btn-ghost" id="wallet-back-btn">${t('app.wallet.show_again')}</button>
            <button class="btn btn-primary" id="wallet-check-btn">${t('app.wallet.check')}</button>
          </div>`;
        document.getElementById('wallet-back-btn').onclick = showWords;
        document.getElementById('wallet-check-btn').onclick = () => {
          const wrong = [...body.querySelectorAll('.wallet-quiz')]
            .filter(i => i.value.trim().toLowerCase() !== words[Number(i.dataset.pos) - 1]);
          if (wrong.length) {
            const err = document.getElementById('wallet-quiz-error');
            err.textContent = t('app.wallet.mismatch', { n: wrong.length, list: wrong.map(i => i.dataset.pos).join(', ') });
            err.style.display = '';
            return;
          }
          proved = true;
          toast(t('app.wallet.confirmed'), 'success');
          finish();
        };
        const first = body.querySelector('.wallet-quiz');
        if (first) setTimeout(() => first.focus(), 50);
      };
      showWords();
      watcher.observe(overlay, { attributes: true, attributeFilter: ['class'] });
      overlay.classList.add('open');
    });
  }

  async function revealWalletSeed(slug, workerId, workerName) {
    try {
      const res = await api(`/api/services/${encodeURIComponent(slug)}/wallet-seed/reveal?worker_id=${encodeURIComponent(workerId)}`,
        { method: 'POST', body: {} });
      await showWalletPhrase(res.phrase, {
        title: t('app.wallet.reveal_title'),
        intro: t('app.wallet.reveal_intro', { slug, box: workerName }),
        reveal: true,
      });
    } catch (err) {
      toast(t('app.wallet.reveal_failed', { error: err.message }), 'error');
    }
  }

  async function _deployToWorkers(slug, workerIds, { rescaleOnly = false, routeRoot = null, replaceWorkers = [] } = {}) {
    const statusEl = document.getElementById(`deploy-status-${slug}`);
    // Read once, before anything waits: a Route box changed while the first
    // box deploys must not send another route (or none) to the next one.
    const route = _routeChoice(routeRoot, slug);
    // Under "Keep" (no route) only ticks given there go, and add to the recorded ones.
    const routeAcks = route === 0 ? [] : _routeAcks(routeRoot, slug);
    if (workerIds.length === 0) {
      toast(t('app.dep.pick_worker'), 'warning');
      if (statusEl) statusEl.textContent = t('app.dep.pick_node');
      return;
    }

    // Collect env vars (only env inputs carry data-key, not the worker checkboxes).
    const envInputs = (routeRoot || document).querySelectorAll(`input[data-slug="${slug}"][data-key]`);
    const env = {};
    let missingRequired = false;
    let invalidInput = null;
    envInputs.forEach(input => {
      if (input.pattern && input.value.trim()) {
        input.value = input.value.trim();
        if (!input.checkValidity()) invalidInput ||= input;
      }
      env[input.dataset.key] = input.value;
      if (input.required && !input.value.trim() && !rescaleOnly) {
        input.style.borderColor = 'var(--error)';
        missingRequired = true;
      } else {
        input.style.borderColor = '';
      }
    });

    if (invalidInput) {
      invalidInput.reportValidity();
      if (statusEl) statusEl.textContent = t('app.dep.invalid_field');
      return;
    }

    if (missingRequired) {
      toast(t('app.dep.fill_required'), 'warning');
      if (statusEl) statusEl.textContent = '';
      return;
    }

    const sendsCredential = [...envInputs].some((input) => {
      if (!input.value || !input.value.trim()) return false;
      return input.type === 'password' || String(input.dataset.key || '').toLowerCase().includes('password');
    });
    if (!rescaleOnly || sendsCredential) {
      const ackRoot = routeRoot || (typeof document !== 'undefined' ? document : null);
      const ackBox = ackRoot && typeof ackRoot.querySelector === 'function'
        ? ackRoot.querySelector(`.third-party-secret-ack[data-slug="${slug}"]`)
        : null;
      if (ackBox && !ackBox.checked) {
        toast(t('app.dep.third_party_secret_ack_required'), 'warning');
        if (statusEl) statusEl.textContent = t('app.dep.third_party_secret_ack_required');
        return;
      }
    }

    const wallet = rescaleOnly ? undefined : _walletRequest(slug, workerIds, routeRoot);
    if (wallet === null) {
      if (statusEl) statusEl.textContent = '';
      return;
    }

    // Preflight, at the deploy step — which is where the backend's own comments
    // say it belongs, "not buried in an FAQ". It has been computed since 1.10.x
    // and asked by nothing.
    //
    // WARNS, never blocks: the assessment itself reports blocking=false and
    // says "you can deploy it anyway", and the machine running this knows
    // things CashPilot does not. But the findings include cases like a second
    // instance behind one IP, where some providers forfeit the account balance
    // — a real loss, and worth one question before it happens rather than an
    // explanation afterwards.
    // Read every Instances box once: an edit made while preflight or the
    // device-name check waits must not deploy a count preflight never assessed.
    const counts = new Map(workerIds.map(id => [id, _instancesFor(slug, id)]));
    if (!await _confirmPreflight(slug, workerIds, counts)) {
      if (statusEl) statusEl.textContent = '';
      return;
    }

    const renameDevices = await _confirmDeviceRenames(slug, workerIds, env);

    if (statusEl) {
      statusEl.innerHTML = `<span class="spinner spinner-inline"></span> ${t('app.dep.deploying')}`;
    }

    let ok = 0, fail = 0;
    // The last successful answer's in_use: the state after every deploy so far.
    let inUse = null;
    const links = new Map();
    const newWallets = [];
    for (const wid of workerIds) {
      try {
        const body = { env };
        if (replaceWorkers.includes(wid)) body.replace_existing = true;
        if (wallet) body.wallet_seed = wallet;
        if (renameDevices) body.rename_devices = true;
        const image = _imageChoice(slug);
        if (image !== undefined) body.image = image;
        const instances = counts.get(wid);
        if (instances !== undefined) body.instances = instances;
        if (route !== undefined) body.route = route;
        if (route > 0 || (route === undefined && routeAcks.length)) body.route_acknowledged = routeAcks;
        const res = await api(`/api/deploy/${slug}?worker_id=${wid}`, { method: 'POST', body });
        ok++;
        inUse = res && 'in_use' in res ? res.in_use : null;
        if (res && res.wallet && res.wallet.phrase) newWallets.push({ wid, wallet: res.wallet });
        if (res && res.device_link && res.device_link.id) links.set(res.device_link.id, res.device_link);
        // A redeploy rebuilds from the RECORDED spec where it diverges from
        // the catalog. The API has always reported what it kept; nothing
        // rendered it, so the operator saw a plain success while e.g. their
        // typed-in catalog values were quietly superseded (CashPilot-23yb).
        const kept = res && res.kept_from_previous_deployment;
        if (Array.isArray(kept) && kept.length) {
          toast(t('app.dep.redeploy_notes', { slug, notes: kept.join('; ') }), 'warning');
        }
      } catch (err) {
        fail++;
        toast(t('app.dep.worker_failed', { id: wid, error: err.message }), 'error');
      }
    }

    if (statusEl) {
      statusEl.textContent = fail === 0 ? t('app.dep.deployed_to', { n: ok }) : t('app.dep.ok_failed', { ok, fail });
      statusEl.style.color = fail === 0 ? 'var(--success)' : 'var(--error)';
    }
    // Both link groups change together: the signup goes and the device link
    // (whose url the server blanked unless an account link may show) draws.
    _applyDeployAnswer(slug, statusEl, ok, inUse, [...links.values()]);
    // Last, one at a time: each new wallet's phrase is on screen once.
    if (wallet) {
      const area = _walletBox(slug, routeRoot)?.querySelector('.wallet-phrase');
      if (area) area.value = '';
    }
    for (const { wid, wallet: made } of newWallets.splice(0)) {
      const label = document.querySelector(`[data-wid="${CSS.escape(String(wid))}"]`)?.closest('label');
      const where = (label && label.textContent.trim().split('\n')[0].trim()) || t('app.dep.worker_id', { id: wid });
      await showWalletPhrase(made.phrase, {
        intro: t('app.wallet.created_intro', { slug, box: where }),
        address: made.address,
      });
    }
    if (ok > 0) {
      toast(t('app.dep.deployed_toast', { slug, n: ok }), 'success');
      if (!wizardState.deployed.includes(slug)) {
        wizardState.deployed.push(slug);
      }
    }
    return ok;
  }

  // What a deploy changes on screen, in one step from its answer: the signup
  // goes unless the answer says the service is surely not in use, the device
  // link draws (its url blanked by the server unless an account link may
  // show), and every other panel reads the new state.
  function _applyDeployAnswer(slug, statusEl, ok, inUse, links) {
    if (ok > 0) dropSignupLinks(slug, inUse);
    _showDeviceLink(slug, statusEl, links);
    if (ok > 0) refreshAccountLinks(true);
  }

  // Some providers pay a device only once the user adds its id to their
  // account (EarnApp, ProxyRack); a node left unlinked earns for nobody, and
  // nothing else on screen says so. The deploy API returns the step from the
  // catalog's `device_link` block, so it is shown right where the deploy succeeded.
  function _showDeviceLink(slug, statusEl, links) {
    const id = `device-link-${escapeHtml(slug)}`;
    document.getElementById(id)?.remove();
    const row = statusEl && statusEl.parentElement;
    if (!row || !links.length) return;
    // Added through the provider's API with the saved collector credentials:
    // nothing left to do, so say so instead of asking for a manual step.
    const todo = links.filter(l => !l.registered);
    const done = links.filter(l => l.registered);
    const urls = new Map();
    todo.forEach(l => urls.set(String(l.id), l.url || ''));
    _deviceLinkUrls.set(slug, urls);
    const item = (l, linkBtn) => `
      <div class="device-link-item" data-device-id="${escapeHtml(l.id)}">
        <code class="device-link-id">${escapeHtml(l.id)}</code>
        <button class="btn btn-ghost btn-sm" data-action="copyText" data-a1="${escapeHtml(l.id)}">${t('app.ref.copy')}</button>
        ${linkBtn && webLink(l.url) ? `<a href="${escapeHtml(accountLink(null, l.url))}" target="_blank" rel="noopener" class="btn btn-primary btn-sm" data-device-link="1">${t('app.link.open')}</a>` : ''}
      </div>`;
    row.insertAdjacentHTML('afterend', `
      <div class="device-link${todo.length ? '' : ' device-link-done'}" id="${id}">
        ${todo.length ? `
        <div class="device-link-title">${t('app.link.title')}</div>
        <p class="device-link-text">${escapeHtml(todo[0].steps)}</p>
        ${todo.some(l => l.retrying) ? `<p class="device-link-text">${t('app.link.retrying')}</p>` : ''}
        ${todo.map(l => item(l, true)).join('')}` : ''}
        ${done.length ? `
        <div class="device-link-title">${t('app.link.added')}</div>
        <p class="device-link-text">${t('app.link.added_text')}</p>
        ${done.map(l => item(l, false)).join('')}` : ''}
      </div>`);
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
      toast(t('app.copied'), 'success');
    } catch (err) {
      // No clipboard outside a secure context (plain http on a LAN address).
      window.prompt(t('app.copy_this'), text);
    }
  }

  // Parse the checked worker ids from a checkbox selector (dropping any unparseable id).
  function _selectedWorkerIds(selector) {
    return Array.from(document.querySelectorAll(selector))
      .map(cb => parseInt(cb.dataset.wid))
      .filter(id => !Number.isNaN(id));
  }

  async function deployService(slug) {
    // Record that a deploy was ATTEMPTED, separately from whether it worked.
    // Step 3 offers "Skip to Summary", so a user can select services and reach
    // the final screen having deployed nothing — and an empty `deployed` list
    // then looks identical to every deploy having failed.
    wizardState.deployAttempted = true;
    const picked = `.setup-deploy-worker-cb[data-slug="${slug}"]:checked:not(:disabled)`;
    const fresh = _selectedWorkerIds(`${picked}:not([data-routed])`);
    // A routed box ticked to change its route reuses its recorded credentials.
    const switching = _selectedWorkerIds(`${picked}[data-routed]`);
    if (fresh.length === 0 && switching.length === 0) {
      const allCbs = document.querySelectorAll(`.setup-deploy-worker-cb[data-slug="${slug}"]`).length;
      const selectable = document.querySelectorAll(`.setup-deploy-worker-cb[data-slug="${slug}"]:not(:disabled)`).length;
      if (allCbs > 0 && selectable === 0) {
        const msg = _changeSettingHint(slug);
        toast(msg, 'warning');
        const statusEl = document.getElementById(`deploy-status-${slug}`);
        if (statusEl) statusEl.textContent = msg;
        return;
      }
    }
    await _deployToWorkers(slug, [...fresh, ...switching], {
      rescaleOnly: fresh.length === 0 && switching.length > 0,
      routeRoot: document.getElementById('wizard-setup-forms'),
    });
  }

  // -----------------------------------------------------------
  // Catalog
  // -----------------------------------------------------------
  let catalogServices = [];
  // The deploy targets, so Add stays hidden when a service runs on all of them.
  // null when the targets are unknown: then Add stays visible.
  let catalogOnlineWorkers = null;
  let _catalogPending = false;
  let _latestSignupState = null;
  let _latestSignupRead = 0;

  async function loadCatalog() {
    const read = _startRead('signups');
    _catalogPending = true;
    const [services, workers] = await Promise.all([
      api('/api/services/available').catch(() => []),
      _isOwner ? api('/api/workers').catch(() => null) : Promise.resolve(null),
    ]);
    _catalogPending = false;
    if (!_isLatest('signups', read)) {
      if (_latestSignupState && _latestSignupRead > read) {
        services.forEach(s => {
          const fresh = _latestSignupState.get(s.slug);
          s.in_use = fresh ? fresh.in_use : null;
        });
      }
    } else {
      _latestSignupState = null;
      _latestSignupRead = 0;
    }
    catalogServices = services;
    catalogOnlineWorkers = Array.isArray(workers) ? onlineDeployWorkers(workers) : null;
    filterCatalog();
    loadCustomServices();
  }

  function filterCatalog() {
    const activeTab = document.querySelector('.filter-tab.active');
    const category = activeTab ? activeTab.dataset.category : 'all';
    const query = (document.getElementById('catalog-search')?.value || '').toLowerCase();

    let filtered = catalogServices;
    if (category !== 'all') {
      filtered = filtered.filter(s => s.category === category);
    }
    if (query) {
      filtered = filtered.filter(s =>
        (s.name || '').toLowerCase().includes(query) ||
        (s.short_description || '').toLowerCase().includes(query)
      );
    }

    const container = document.getElementById('catalog-grid');
    if (!container) return;

    if (filtered.length === 0) {
      container.innerHTML = `<div class="empty-state"><div class="empty-state-text">${t('app.cat.no_match')}</div></div>`;
      return;
    }

    // What you run, then what you could add. Within each, the catalog's
    // priority first (1 first, the services that pay the project best), then
    // the rest by category and name. Priority first matches the API, the
    // wizard, the README and Desktop. The tail sorts by category like Desktop,
    // with the same locale-independent name key as catalog.catalog_order_key.
    const rank = x => (Number.isInteger(x.priority) ? x.priority : Infinity);
    const nameKey = x => String(x.name).toLowerCase().normalize('NFD').replace(/\p{M}/gu, '');
    const compare = (a, b) => a < b ? -1 : a > b ? 1 : 0;
    const byPriority = (x, y) => (rank(x) - rank(y))
      || compare(x.category, y.category)
      || compare(nameKey(x), nameKey(y));
    // `deployed` is installed, also when stopped. `running` is false only when
    // every copy the boxes report is known not to run.
    const runs = x => x.deployed && x.running !== false;
    const running = filtered.filter(runs).sort(byPriority);
    const rest = filtered.filter(x => !runs(x)).sort(byPriority);
    const group = (label, rows) => rows.length
      ? `<tbody class="cat-group"><tr class="cat-group-row"><th colspan="6" scope="colgroup">${label} <span class="count">${rows.length}</span></th></tr>${rows.map(renderCatalogCard).join('')}</tbody>`
      : '';
    container.innerHTML = `
      <table class="catalog-table">
        <thead><tr>
          <th scope="col">${t('app.cat.col.service')}</th><th scope="col" class="cat-col-kind">${t('app.cat.col.kind')}</th><th scope="col" class="cat-col-plat">${t('app.cat.col.runs_on')}</th>
          <th scope="col" class="cat-col-grade">${t('app.cat.col.grade')}</th><th scope="col" class="cat-col-needs">${t('app.cat.col.needs')}</th><th scope="col"><span class="sr-only">${t('app.cat.col.action')}</span></th>
        </tr></thead>
        ${group(t('app.cat.running'), running)}${group(t('app.cat.not_running'), rest)}
      </table>`;
  }

  function isThirdPartyImage(svc) {
    return Boolean(svc && svc.docker && svc.docker.image && svc.docker.official === false);
  }

  function requiresThirdPartySecretAck(svc) {
    if (!isThirdPartyImage(svc)) return false;
    return ((svc.docker && svc.docker.env) || []).some(
      (e) => e && (e.secret === true || String(e.key || '').toLowerCase().includes('password'))
    );
  }

  function thirdPartyBadge(svc) {
    if (!isThirdPartyImage(svc)) return '';
    return ` <span class="badge badge-warning badge-third-party" title="${escapeHtml(t('app.cat.third_party_image_title'))}">${t('app.cat.third_party_image')}</span>`;
  }

  function thirdPartySecretAckSection(svc) {
    if (!requiresThirdPartySecretAck(svc)) return '';
    return `
      <div class="third-party-ack">
        <label class="checkbox-label">
          <input type="checkbox" class="third-party-secret-ack" data-slug="${escapeHtml(svc.slug)}">
          <span>${t('app.dep.third_party_secret_ack')}</span>
        </label>
      </div>`;
  }

  if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
    document.addEventListener('change', (event) => {
      const cb = event.target;
      if (!cb || !cb.classList || !cb.classList.contains('third-party-secret-ack')) return;
      const slug = cb.dataset.slug;
      if (!slug) return;
      const scope = cb.closest('#service-detail-body, .setup-card, .card') || document;
      scope.querySelectorAll(`[data-third-party-ack-btn="${CSS.escape(slug)}"]`).forEach((btn) => {
        if (!_isOwner) {
          btn.disabled = true;
          return;
        }
        btn.disabled = !cb.checked;
        if (cb.checked) btn.removeAttribute('title');
        else btn.setAttribute('title', t('app.dep.third_party_secret_ack_required'));
      });
    });
  }

  function renderCatalogCard(svc) {
    const isDeployed = svc.deployed || false;
    const broken = svc.status === 'broken';

    const hasDocker = svc.docker && svc.docker.image;
    let actionBtn;
    // Add opens the setup wizard on this one service, and only the owner can
    // deploy, so only the owner gets it. Details opens the modal (description,
    // payouts, deploy risk, custom image, instances), as Deploy used to.
    const addLink = (title) => _isOwner
      ? `<a href="${globalThis.CP_BASE || ''}/setup?service=${encodeURIComponent(svc.slug)}" class="btn btn-ghost btn-sm" title="${escapeHtml(title)}">${t('app.cat.add')}</a>`
      : '';
    const detailsBtn = `<button class="btn btn-link btn-sm" data-action="openServiceDetail" data-a1="${escapeHtml(svc.slug)}">${t('app.cat.details')}</button>`;
    if (isDeployed) {
      // The wizard can only add boxes that do not run it yet. On every online
      // target already, Add would only open a form with nothing to deploy.
      const everywhere = catalogOnlineWorkers && catalogOnlineWorkers.length > 0
        && catalogOnlineWorkers.every(w => runsOn(w, svc.slug));
      actionBtn = [
        `<button class="btn btn-secondary btn-sm" data-action="openServiceDetail" data-a1="${escapeHtml(svc.slug)}">${t('app.cat.manage')}</button>`,
        hasDocker && !everywhere ? addLink(t('app.cat.run_another', { name: svc.name })) : '',
      ].filter(Boolean).join(' ');
    } else if (hasDocker) {
      actionBtn = [addLink(t('app.cat.add_name', { name: svc.name })), detailsBtn].filter(Boolean).join(' ');
    } else {
      const url = signupLink(svc);
      // Visit opens the signup page. Where the signup never reads the code from
      // the link (Dawn's extension), the code sits right beside it, or a user
      // who signs up from this row credits nobody.
      // The code goes with the signup link: none once the service is in use or
      // its state is unknown, and a deploy drops both (data-signup).
      const code = url && svc.referral && svc.referral.code_entry;
      const signupMark = hasReferral(svc) ? ` data-signup="${escapeHtml(svc.slug)}"` : '';
      actionBtn = [
        url ? `<a href="${escapeHtml(url)}"${signupMark} target="_blank" rel="noopener" class="btn btn-ghost btn-sm">${t('app.wiz.visit')}</a>` : '',
        // On its own line: the action cell does not wrap, and both buttons on one
        // line push a phone-width table past the screen edge.
        code ? `<span class="cat-act-code" data-signup="${escapeHtml(svc.slug)}">${codeEntryCopy(svc, t('app.cat.code', { code: escapeHtml(code) }))}</span>` : '',
      ].filter(Boolean).join(' ');
    }

    // Platform list — add Docker if service has a Docker image
    const allPlatforms = [...(svc.platforms || [])];
    if (hasDocker && !allPlatforms.includes('docker')) allPlatforms.unshift('docker');
    const platforms = allPlatforms.map(p => escapeHtml(platformName(p))).join(', ');

    const needs = [];
    // A service that also pays on a VPS (vps_ip true) prefers a home IP; it does not need one.
    if (svc.requirements && svc.requirements.residential_ip) {
      needs.push(svc.requirements.vps_ip === true ? t('app.cat.needs_residential_preferred') : t('app.cat.needs_residential'));
    }
    if (svc.requirements && svc.requirements.gpu) needs.push('GPU');
    const state = broken
      ? `<span class="state state-fail">${t('app.cat.broken')}</span>`
      : '';

    return `
    <tr class="service-card cat-row${isDeployed ? ' service-card-deployed' : ''}" data-slug="${escapeHtml(svc.slug)}">
      <td class="cat-svc">
        <span class="service-name">${escapeHtml(svc.name)}</span>${state}${thirdPartyBadge(svc)}
        <span class="service-desc">${escapeHtml(svc.short_description || '')}</span>
      </td>
      <td class="cat-kind">${escapeHtml(categoryLabel(svc.category, true))}</td>
      <td class="cat-plat">${platforms || `<span class="muted">${t('app.cat.none_listed')}</span>`}</td>
      <td class="cat-grade">${(svc.rating_result && svc.rating_result.rated)
        ? `<a class="grade-link" href="https://geiserx.github.io/CashPilot/ratings/#${encodeURIComponent(svc.slug || '')}" target="_blank" rel="noopener" aria-label="${escapeHtml(t('app.cat.grade_label', { name: svc.name, grade: svc.rating_result.grade }))}">${gradeBadge(svc.rating_result)}</a>`
        : gradeBadge(svc.rating_result)}</td>
      <td class="cat-needs">${needs.length ? escapeHtml(needs.join(', ')) : `<span class="muted">${t('app.cat.nothing_special')}</span>`}</td>
      <td class="cat-act">${actionBtn}</td>
    </tr>`;
  }

  // The provider's grade, computed server-side from the published criteria
  // (app/ratings.py). The badge's tooltip is the worst con.
  function gradeBadge(r) {
    if (!r || !r.rated) return `<span class="muted">${t('app.rating.not_rated')}</span>`;
    const top = [r.thin_evidence ? t('app.rating.thin', { n: r.unknown_count }) : '',
      (r.top_cons && r.top_cons[0]) ? r.top_cons[0].text : ''].filter(Boolean).join(' ');
    const g = escapeHtml(r.grade);
    return `<span class="grade-badge grade-${g.toLowerCase()}" title="${escapeHtml(top)}">${g}</span>`;
  }

  // Dated, sourced incident notes from the catalog's incidents: field
  // (services/_schema.yml). Empty when the service has none.
  function incidentsBlock(svc) {
    const items = (Array.isArray(svc.incidents) ? svc.incidents : []).map(inc => {
      const url = typeof inc.source_url === 'string' && inc.source_url.startsWith('https://') ? inc.source_url : '';
      const src = url ? ` ${citationLink(url, t('service_detail.incident_source'))}` : '';
      return `<li><strong>${escapeHtml(inc.title || '')}</strong> <span class="muted">${escapeHtml(inc.date || '')}</span>
        <p class="sd-desc">${escapeHtml(inc.summary || '')}${src}</p></li>`;
    }).join('');
    return items ? `<div class="sd-block sd-incidents"><h4 class="sd-h">${t('service_detail.incidents_title')}</h4><ul>${items}</ul></div>` : '';
  }

  function ratingBlock(svc) {
    const r = svc.rating_result;
    const how = `https://geiserx.github.io/CashPilot/ratings/#${encodeURIComponent(svc.slug || '')}`;
    if (!r || !r.rated) {
      return `<div class="sd-block sd-rating"><h4 class="sd-h">${t('app.rating.title')}</h4>
        <p class="muted">${t('app.rating.not_yet')} <a href="https://geiserx.github.io/CashPilot/ratings/" target="_blank" rel="noopener">${t('app.rating.how')}</a></p></div>`;
    }
    const cited = (item) => {
      const source = item.source
        ? `<span class="sd-rating-src">${t('app.rating.cited_html', { source: citationLink(item.source, t('app.rating.source_word')), date: escapeHtml(item.checked_on) })}</span>`
        : item.checked_on
          ? `<span class="sd-rating-src">${t('app.rating.checked', { date: escapeHtml(item.checked_on) })}</span>`
          : '';
      return `<li>${escapeHtml(item.text)} ${source}</li>`;
    };
    const caps = (r.caps || []).map(c => `<li>${escapeHtml(c.reason)}</li>`).join('');
    const cons = (r.top_cons || []).map(cited).join('');
    const pros = (r.pros || []).map(cited).join('');
    return `
    <div class="sd-block sd-rating">
      <h4 class="sd-h">${t('app.rating.title')}</h4>
      <div class="sd-rating-head">${gradeBadge(r)}
        <span class="sd-rating-score">${escapeHtml(r.summary || '')}</span>
        <a href="${how}" target="_blank" rel="noopener">${t('app.rating.how')}</a></div>
      ${caps ? `<ul class="sd-rating-caps">${caps}</ul>` : ''}
      ${cons ? `<div class="detail-label">${t('app.rating.top_cons')}</div><ul class="sd-rating-list">${cons}</ul>` : ''}
      ${pros ? `<details class="sd-rating-pros"><summary>${t('app.rating.pros', { n: (r.pros || []).length })}</summary><ul class="sd-rating-list">${pros}</ul></details>` : ''}
    </div>`;
  }

  function initCatalogFilters() {
    document.querySelectorAll('.filter-tab').forEach(tab => {
      tab.addEventListener('click', () => {
        document.querySelectorAll('.filter-tab').forEach(tab => tab.classList.remove('active'));
        tab.classList.add('active');
        filterCatalog();
      });
    });

    const searchInput = document.getElementById('catalog-search');
    if (searchInput) {
      searchInput.addEventListener('input', debounce(filterCatalog, 200));
    }
  }

  // -----------------------------------------------------------
  // Service Detail Modal
  // -----------------------------------------------------------
  // Cached workers for detail modal
  let _detailWorkers = [];
  let _detailSvc = null;
  let _detailSlug = null;

  async function openServiceDetail(slug) {
    const modal = document.getElementById('service-detail-modal');
    openModal('service-detail-modal');
    const body = document.getElementById('service-detail-body');
    const title = document.getElementById('service-detail-title');
    if (body) body.innerHTML = '<div class="spinner spinner-block"></div>';
    if (title) title.textContent = t('app.detail.loading');
    const read = _startRead('detail-links');
    _detailSlug = slug;
    _detailSvc = null;

    try {
      const [svc, workers] = await Promise.all([
        api(`/api/services/${slug}`),
        api('/api/workers').catch(() => []),
      ]);
      if ((modal && !modal.classList.contains('open')) || _detailSlug !== slug) return;
      const stale = !_isLatest('detail-links', read);
      const effective = (stale && _detailSvc && _detailSvc.slug === slug) ? { ...svc, ..._detailSvc } : svc;
      _detailWorkers = workers;
      _detailSvc = effective;
      if (title) title.textContent = effective.name || svc.name;
      if (body) body.innerHTML = renderServiceDetail(effective, workers);
      // After the markup is in the DOM, not before: the container it fills is
      // created by the line above. Not awaited, so a slow earnings query never
      // holds up the rest of the modal.
      loadPayoutProgress();
      loadDailyRewardCard(effective);
      loadDeployRisk();
      loadRouteChoices(svc.slug, body);
      loadDeviceRenames(slug);
      loadBrowserTarget(effective);
    } catch (err) {
      if (body) body.innerHTML = `<p class="empty-state-text">${t('app.detail.load_failed', { error: escapeHtml(err.message) })}</p>`;
    }
  }

  // A service that is a browser extension: which of the owner's browsers gets it, under what its
  // provider's terms say. The server draws it, for services the catalog has one for.
  async function loadBrowserTarget(svc) {
    const box = document.getElementById('sd-browser');
    if (!box || !_canWrite || !svc.browser_extension) return;
    try {
      const res = await fetch(window.CP_URL(`/browsers/target/${encodeURIComponent(svc.slug)}`), { cache: 'no-store' });
      const html = await res.text();
      if (!res.ok || res.redirected) throw new Error(t('app.api.error_status', { status: res.status }));
      if (box.isConnected) box.innerHTML = html;
    } catch (err) {
      if (box.isConnected) box.innerHTML = `<p class="inline-note inline-note-fail" role="alert">${escapeHtml(err.message)}</p>`;
    }
  }

  async function addToBrowser(slug) {
    const box = document.getElementById('sd-browser');
    const select = box && box.querySelector('select[name="target"]');
    const button = box && box.querySelector('[data-action="addToBrowser"]');
    const result = document.getElementById('sd-browser-result');
    if (!select || !select.value || button.disabled) return;
    const [worker, id] = select.value.split('/');
    const base = `/api/workers/${encodeURIComponent(worker)}/desktops`;
    button.disabled = true;
    result.classList.remove('text-fail');
    result.textContent = t('browsers.target.adding');
    try {
      let desktop;
      if (id) {
        // The list is sent whole: what is not in it is removed from the browser.
        const now = await api(`${base}/${encodeURIComponent(id)}`);
        const extensions = [...new Set([...now.extensions.map(e => e.slug), slug])];
        desktop = await api(`${base}/${encodeURIComponent(id)}/extensions`, { method: 'PUT', body: { extensions } });
      } else {
        desktop = await api(base, { method: 'POST', body: { name: 'Chrome', extensions: [slug] } });
      }
      const href = window.CP_URL(`/browsers/${encodeURIComponent(worker)}/${encodeURIComponent(desktop.id)}`);
      result.innerHTML = `${escapeHtml(t('browsers.target.added'))} <a href="${escapeHtml(href)}">${escapeHtml(t('browsers.target.open'))}</a>`;
      result.querySelector('a').focus();
    } catch (err) {
      result.classList.add('text-fail');
      result.textContent = err.message;
      button.disabled = false;
      button.focus();
    }
  }

  // The Image box under Advanced. Blank means the catalog image. It is filled
  // with the image the deployments already use when they all agree, and only
  // sent when the operator changes it: a box left alone keeps each worker's
  // recorded choice. Running instances are redeployed with it from here,
  // because the node list cannot select a node that already runs the service.
  function imageChoiceSection(svc, workers) {
    const catalogImage = (svc.docker && svc.docker.image) || '';
    const chosen = Object.values(svc.custom_images || {});
    const common = chosen.length && chosen.every(i => i === chosen[0]) ? chosen[0] : '';
    const running = (workers || []).filter(w => w.status === 'online' && runsOn(w, svc.slug));
    const name = escapeHtml(svc.name);
    return `
      <details class="image-choice"${chosen.length ? ' open' : ''}>
        <summary>${t('app.image.advanced')}</summary>
        <div class="form-group">
          <label class="form-label" for="image-input-${escapeHtml(svc.slug)}">${t('app.image.label')}</label>
          <input class="form-input" type="text" id="image-input-${escapeHtml(svc.slug)}" data-initial="${escapeHtml(common)}"
                 placeholder="${escapeHtml(catalogImage)}" value="${escapeHtml(common)}" spellcheck="false" autocomplete="off">
          <div class="form-hint">${catalogImage
            ? t('app.image.hint_catalog_html', { image: escapeHtml(catalogImage), name })
            : t('app.image.hint', { name })}</div>
          ${chosen.length > 1 && !common ? `<div class="form-hint">${t('app.image.mixed')}</div>` : ''}
        </div>
        ${running.length && _isOwner ? `<button class="btn btn-secondary btn-sm" data-action="redeployWithImage" data-a1="${escapeHtml(svc.slug)}">${t('app.image.redeploy_running')}</button>
          <span id="image-status-${escapeHtml(svc.slug)}" class="form-hint"></span>` : ''}
      </details>`;
  }

  // The image to send with a deploy: undefined when the box is absent or left
  // as it was (the server then keeps each worker's recorded choice), "" to go
  // back to the catalog image, otherwise the typed reference.
  function _imageChoice(slug) {
    const input = document.getElementById(`image-input-${slug}`);
    if (!input) return undefined;
    const value = input.value.trim();
    return value === (input.dataset.initial || '') ? undefined : value;
  }

  // One click from the "Needs fixing" row: no env and no image, so the server
  // rebuilds from this worker's recorded settings and the current catalog.
  // For a container changed on purpose. The server ties the mute to the
  // catalog as it is now, so a later catalog fix to this service shows again.
  async function ignoreDrift(slug, workerId) {
    if (!await askConfirm(t('app.drift.ignore_confirm', { slug }))) return;
    try {
      await api(`/api/services/${slug}/drift/ignore?worker_id=${workerId}`, { method: 'POST' });
      toast(t('app.drift.ignored', { slug }), 'success');
      loadServicesTable();
    } catch (err) {
      toast(t('app.drift.ignore_failed', { error: err.message }), 'error');
    }
  }

  // The boxes that run `slug` now, from the workers the detail modal loaded,
  // a box that runs it only through its route included.
  function _runningWorkerIds(slug) {
    return (_detailWorkers || [])
      .filter(w => w.status === 'online' && runsOn(w, slug))
      .map(w => w.id);
  }

  // Boxes that already run a service cannot be ticked in the deploy form, and a
  // service with one device per IP has no Instances box, so this is how a
  // running deployment still on the old shared device name gets its own: the
  // service page says which boxes, and one button renames them after a confirm.
  async function loadDeviceRenames(slug) {
    const el = document.getElementById(`device-rename-${slug}`);
    if (!el) return;
    const ids = _runningWorkerIds(slug);
    if (!ids.length) return;
    let check;
    try {
      check = await _deviceRenameLines(slug, ids, {});
    } catch (err) {
      console.warn('Could not check device names:', err);
      return;
    }
    const { lines, skipped, skippedIds, copyLines } = check;
    if (!lines.length && !skipped.length && !copyLines.length) return;
    // A box the one-click redeploy cannot rename gets a note, not the button,
    // and its own redeploy that sends the values typed in the deploy form: the
    // form cannot tick a box that already runs the service.
    // Only proxied copies left: their box's device name or id changed (a
    // rename, or Change in Settings > Device ids), not the old shared name.
    const onlyCopies = !lines.length && !skipped.length;
    el.innerHTML = onlyCopies
      ? `${t('app.rename.copies_note', { slug: escapeHtml(slug) })}
        <button class="btn btn-secondary btn-sm" data-action="renameDevices" data-a1="${escapeHtml(slug)}">${t('app.rename.rebuild_copies')}</button>`
      : `${t('app.rename.shared_note', { n: lines.length + skipped.length, slug: escapeHtml(slug) })}
      ${lines.length || copyLines.length ? `<button class="btn btn-secondary btn-sm" data-action="renameDevices" data-a1="${escapeHtml(slug)}">${t('app.rename.give_own')}</button>` : ''}
      ${skipped.map((line, i) => `<br>${escapeHtml(line)}
        <button class="btn btn-secondary btn-sm" data-action="redeployWithValues" data-a1="${escapeHtml(slug)}" data-a2="${escapeHtml(String(skippedIds[i]))}">${t('app.rename.redeploy_values')}</button>`).join('')}`;
    el.style.display = '';
  }

  async function renameDevices(slug) {
    let ids, copyIds, copyLines;
    try {
      ({ ids, copyIds, copyLines } = await _deviceRenameLines(slug, _runningWorkerIds(slug), {}));
    } catch (err) {
      toast(t('app.rename.check_failed', { error: err.message }), 'error');
      return;
    }
    const base = ids.length && await _confirmDeviceRenames(slug, ids, {});
    const copies = copyIds.length && await askConfirm(t('app.rename.copies_confirm', { slug, lines: copyLines.join('\n') }));
    if (!base && !copies) return;
    let ok = 0;
    // A box with only copies left: rebuild those, never its renamed original.
    const jobs = [
      ...(base ? ids : []).map(id => [id, `/api/deploy/${slug}?worker_id=${id}`, { method: 'POST', body: { env: {}, rename_devices: true, replace_existing: true } }]),
      ...(copies ? copyIds : []).map(id => [id, `/api/deploy/${slug}/device-names/copies?worker_id=${id}`, { method: 'POST', body: { replace_existing: true } }]),
    ];
    for (const [id, url, opts] of jobs) {
      try {
        // No env: the redeploy keeps every setting this box was deployed with.
        const res = await api(url, opts);
        // A proxied copy that kept its old name says so here.
        const kept = res && res.kept_from_previous_deployment;
        if (Array.isArray(kept) && kept.length) toast(t('app.dep.redeploy_notes_colon', { slug, notes: kept.join('; ') }), 'warning');
        ok++;
      } catch (err) {
        const box = ((_detailWorkers || []).find(w => w.id === id) || {}).name || t('app.dep.node_n', { id });
        toast(t('app.rename.failed', { box, error: err.message }), 'error');
      }
    }
    if (ok) toast(t('app.rename.done', { slug, n: ok }), 'success');
    openServiceDetail(slug);
  }

  // A box that runs the service with no record of a required value: redeploy
  // it with what is typed in the deploy form, which a blank redeploy cannot send.
  async function redeployWithValues(slug, workerId) {
    // The form is folded away under the boxes list; open it so a missing value shows.
    document.querySelectorAll('details.sd-more').forEach(d => { d.open = true; });
    // The form shows catalog defaults, not what this box was deployed with, so
    // a stored value with no default is a blank required box here. The server
    // checks required values against the box's record and names any still
    // missing, so the blank boxes are not refused in the browser.
    const routeRoot = document.getElementById('service-detail-body');
    const wid = parseInt(workerId);
    if (await _deployToWorkers(slug, [wid], { rescaleOnly: true, routeRoot, replaceWorkers: [wid] })) openServiceDetail(slug);
  }

  async function redeployOnWorker(slug, workerId) {
    if (!await askConfirm(t('app.redeploy.confirm', { slug }))) return;
    const body = { env: {}, replace_existing: true };
    if (await _confirmDeviceRenames(slug, [workerId], {})) body.rename_devices = true;
    try {
      const res = await api(`/api/deploy/${slug}?worker_id=${workerId}`, { method: 'POST', body });
      // The same notes the deploy form shows: what the redeploy kept, and a
      // device the provider still needs linked, or it earns for nobody.
      const kept = res && res.kept_from_previous_deployment;
      if (Array.isArray(kept) && kept.length) toast(t('app.dep.redeploy_notes_colon', { slug, notes: kept.join('; ') }), 'warning');
      const link = res && res.device_link;
      if (link && link.id && !link.registered) toast(t('app.redeploy.link_device', { slug, id: link.id, steps: link.steps || '' }), 'warning');
      toast(t('app.redeploy.done', { slug }), 'success');
      refreshAccountLinks(true);
    } catch (err) {
      toast(t('app.redeploy.failed', { error: err.message }), 'error');
    }
  }

  async function redeployWithImage(slug) {
    const input = document.getElementById(`image-input-${slug}`);
    const statusEl = document.getElementById(`image-status-${slug}`);
    if (!input) return;
    // The setup wizard can hold a form of the same service: only this window's form counts.
    const own = input.closest?.('#service-detail-body');
    const form = own || document;
    const walletBox = _walletBox(slug, own);
    const phrase = walletBox && walletBox.querySelector('.wallet-phrase');
    const formDirty = Array.from(form.querySelectorAll(`input[data-slug="${slug}"][data-key]`))
      .some((el) => el.value.trim() !== (el.defaultValue || '').trim())
      || Array.from(form.querySelectorAll(`select[data-slug="${slug}"]`)).some((sel) => sel.value !== '')
      || form.querySelectorAll(`.route-acks[data-slug="${slug}"] input[data-route-ack]:checked`).length > 0
      || (phrase && phrase.value.trim() !== (phrase.defaultValue || '').trim())
      || Array.from(form.querySelectorAll(`.instances-input[data-slug="${slug}"]:not(:disabled)`))
        .some((el) => Number(el.dataset.current) > 0 && Number(el.value) !== Number(el.dataset.current));
    if (formDirty) {
      const msg = _changeSettingHint(slug);
      toast(msg, 'warning');
      if (statusEl) statusEl.textContent = msg;
      return;
    }
    const image = input.value.trim();
    const workers = (await api('/api/workers')).filter(w => w.status === 'online' && runsOn(w, slug));
    if (!workers.length) { toast(t('app.image.none_running'), 'warning'); return; }
    const what = image || t('app.image.catalog');
    if (!await askConfirm(t('app.image.confirm', { slug, boxes: workers.map(w => w.name).join(', '), image: what }))) return;
    const renameDevices = await _confirmDeviceRenames(slug, workers.map(w => w.id), {});
    if (statusEl) statusEl.textContent = t('app.image.redeploying');
    let ok = 0, fail = 0;
    for (const w of workers) {
      try {
        // No env: a blank redeploy keeps the credentials this worker was deployed with.
        const body = { env: {}, image, replace_existing: true };
        if (renameDevices) body.rename_devices = true;
        const res = await api(`/api/deploy/${slug}?worker_id=${w.id}`, { method: 'POST', body });
        // A proxied copy that kept its old name says so here.
        const kept = res && res.kept_from_previous_deployment;
        if (Array.isArray(kept) && kept.length) toast(t('app.dep.redeploy_notes_on', { slug, box: w.name, notes: kept.join('; ') }), 'warning');
        ok++;
      } catch (err) {
        fail++;
        toast(t('app.image.redeploy_failed', { box: w.name, error: err.message }), 'error');
      }
    }
    input.dataset.initial = image;
    if (ok > 0) refreshAccountLinks(true);
    if (statusEl) {
      statusEl.textContent = fail === 0 ? t('app.image.redeployed', { n: ok }) : t('app.dep.ok_failed', { ok, fail });
      statusEl.style.color = fail === 0 ? 'var(--success)' : 'var(--error)';
    }
  }

  function renderServiceDetail(svc, workers) {
    const isDeployed = svc.deployed || false;

    // --- Info grid (no referral bonus) ---
    let html = `
    ${thirdPartyBadge(svc) ? `<div class="sd-badges">${thirdPartyBadge(svc)}</div>` : ''}
    <p class="sd-desc">${escapeHtml(svc.description || svc.short_description || '')}</p>
    <!-- Filled in by loadPayoutProgress once the modal is in the DOM. Hidden
         until it has a real answer: an empty "Payout progress" heading on a
         service that has never been collected is worse than no heading. -->
    <div id="payout-progress-card" data-slug="${escapeHtml(svc.slug || '')}"
         data-currency="${escapeHtml(svc.cashout?.currency || '')}" class="sd-block" style="display:none;">
      <h4 class="sd-h">${t('app.detail.payout_progress')}</h4>
      <div id="payout-progress-body"></div>
    </div>
    <!-- The daily reward (docs/daily-rewards.md): filled by loadDailyRewardCard,
         hidden for a service the catalog lists no reward for. -->
    <div id="daily-reward-card" class="sd-block" style="display:none;">
      <h4 class="sd-h">${t('claims.detail.title')}</h4>
      <div id="daily-reward-body"></div>
    </div>
    <!-- What running this actually does with the machine and the connection.
         Filled by loadDeployRisk once the modal exists. This belongs at the
         deploy step rather than in a FAQ nobody opens, which is what the
         backend's own comments say and what it never got. -->
    <div id="deploy-risk-card" class="sd-block deploy-risk-card" data-slug="${escapeHtml(svc.slug || '')}"${svc.docker?.image ? '' : ' data-no-image'} style="display:none;">
      <div id="deploy-risk-body" class="deploy-risk-body"></div>
    </div>
    ${svc.docker?.image ? '' : `
    <div class="sd-block sd-traffic">
      <h4 class="sd-h">${t('disclosure.field.third_party_traffic')}</h4>
      <p>${escapeHtml(svc.disclosure?.third_party_traffic || t('disclosure.summary.not_documented', { name: svc.name }))}</p>
    </div>`}
    ${svc.custom ? '' : ratingBlock(svc)}
    ${incidentsBlock(svc)}
    <div class="detail-grid sd-facts">
      <div class="detail-item">
        <div class="detail-label">${t('app.detail.category')}</div>
        <div class="detail-value">${escapeHtml(categoryLabel(svc.category))}</div>
      </div>
      <div class="detail-item">
        <div class="detail-label">${t('app.detail.payout')}</div>
        <div class="detail-value">${t('app.detail.payout_value', { methods: escapeHtml((svc.payment?.methods || []).join(', ') || t('app.detail.na')), min: escapeHtml(svc.payment?.minimum_payout || t('app.detail.na')) })}</div>
      </div>
      ${svc.payment?.frequency ? `
      <div class="detail-item">
        <div class="detail-label">${t('app.detail.frequency')}</div>
        <div class="detail-value">${escapeHtml(svc.payment.frequency)}</div>
      </div>` : ''}
      ${(svc.docker?.platforms || []).length ? `
      <div class="detail-item">
        <div class="detail-label">${t('app.detail.arch')}</div>
        <div class="detail-value">${escapeHtml(svc.docker.platforms.join(', '))}</div>
      </div>` : ''}
      ${svc.payout_verified ? `
      <div class="detail-item">
        <div class="detail-label">${t('service_detail.payout_verified_label')}</div>
        <div class="detail-value">${t('service_detail.payout_verified_value', { quarter: escapeHtml(svc.payout_verified.quarter || ''), method: escapeHtml(t('service_detail.payout_method.' + svc.payout_verified.method)) })}</div> <!-- i18n-keys: service_detail.payout_method.crypto, service_detail.payout_method.fiat -->
      </div>` : ''}
    </div>`;

    // --- Setup guide link ---
    html += `
    <div class="sd-links">${sdLinksHtml(svc)}</div>
    ${svc.browser_extension && _canWrite ? '<div id="sd-browser"></div>' : ''}`;

    // --- Deploy section (worker-aware) ---
    // Built separately so a service that already runs shows its instances
    // first and keeps the deploy form folded away below them.
    // A custom service has no guide, sign-up, payout or risk facts to show:
    // its block says what it is and what CashPilot does and does not grant it.
    const infoHtml = svc.custom ? customServiceBanner(svc) : html;
    html = '';
    const hasDocker = svc.docker && svc.docker.image;
    if (hasDocker) {
      const envFields = envInputFields(svc, svc.docker.env, { withId: false, withHint: false });

      // Worker deploy targets
      const onlineWorkers = onlineDeployWorkers(workers);
      let workerRows = '';
      let allDeployed = true;
      ({ rows: workerRows, allDeployed } = workerCheckboxList(svc, onlineWorkers, 'deploy-worker-cb'));

      if (onlineWorkers.length === 0) {
        workerRows = `<p class="muted">${t('app.wiz.no_workers')}</p>`;
      }

      html += isDeployed ? '' : `<h4 class="sd-h">${t('app.detail.deploy')}</h4>`;
      html += envFields;
      // A custom service's image is edited in its definition, not per deploy.
      if (!svc.custom) html += imageChoiceSection(svc, workers);

      // Earnings tracking uses SEPARATE credentials (Settings → Earnings collection).
      // The fields above only configure the container that earns; they don't
      // let CashPilot read your balance. Make that explicit at deploy time.
      if (svc.has_collector) {
        html += collectorCredentialsNotice(svc.slug);
      }

      // A service that can run more than once keeps its node list on screen
      // when every node has it, since the Instances boxes are how it scales.
      if (allDeployed && onlineWorkers.length > 0 && !(svc.max_instances > 1)) {
        html += `${thirdPartySecretAckSection(svc)}<p class="sd-note">${t('app.detail.everywhere')}</p>`;
      } else {
        const needsThirdPartyAck = requiresThirdPartySecretAck(svc);
        html += `
        <div class="sd-targets">
          <div class="form-label">${t('app.wiz.deploy_to')}</div>
          <div id="deploy-worker-list">${workerRows}</div>
          ${instancesHint(svc)}
          ${svc.custom ? '' : routeChoiceSection(svc)}
        </div>
        ${thirdPartySecretAckSection(svc)}
        <div class="sd-actions">
          <button class="btn btn-primary" data-action="deployServiceToWorkers" data-a1="${escapeHtml(svc.slug)}"${needsThirdPartyAck ? ` data-third-party-ack-btn="${escapeHtml(svc.slug)}"` : ''}${!_isOwner ? ` disabled title="${t('app.owner_required')}"` : needsThirdPartyAck ? ` disabled title="${escapeHtml(t('app.dep.third_party_secret_ack_required'))}"` : ''}>${t('app.detail.deploy')}</button>
          <span id="deploy-status-${escapeHtml(svc.slug)}" class="sd-status"></span>
        </div>`;
      }
    }

    const deployHtml = html;
    html = '';

    // --- Container management (per worker) ---
    const onlineWorkers = (workers || []).filter(w => w.status === 'online');
    const instances = [];
    for (const w of onlineWorkers) {
      const copies = workerCopies(w, svc.slug)
        .sort((a, b) => (a.instance || 1) - (b.instance || 1));
      for (const container of copies) instances.push({ worker: w, container, several: copies.length > 1 });
    }

    if (instances.length > 0) {
      // Copies on one box count once: the heading is about boxes.
      const boxCount = new Set(instances.map(i => i.worker.id)).size;
      html += `
      <div class="sd-block sd-instances">
        <h4 class="sd-h">${t('app.detail.deployed_on', { n: boxCount })}</h4>
        ${_isOwner && !svc.unmanaged ? `<!-- Filled by loadDeviceRenames when a box still has the old shared device name. -->
        <div class="sd-note device-rename" id="device-rename-${escapeHtml(svc.slug)}" style="display:none;"></div>` : ''}`;
      for (const inst of instances) {
        const s = inst.container.status || 'unknown';
        const st = instanceState(s);
        const copy = Number(inst.container.instance) || 1;
        const down = st === 'fail' || s === 'created';
        html += `
        <div class="sd-inst">
          <span class="cell cell-${st}"></span>
          <strong class="sd-inst-box">${escapeHtml(inst.worker.name)}${inst.several ? ` #${copy}` : ''}</strong>
          <span class="state state-${st}">${escapeHtml(s)}</span>
          ${routeBadge(inst.container)}
          ${(svc.custom_images || {})[String(inst.worker.id)] ? `<span class="muted" title="${escapeHtml(svc.custom_images[String(inst.worker.id)])}">${t('app.detail.custom_image')}</span>` : ''}
          ${_canWrite ? `<div class="sd-inst-actions">
            <button class="btn btn-secondary btn-sm" data-action="workerAction" data-a1="${escapeHtml(svc.slug)}" data-a2="restart" data-a3="${inst.worker.id}" data-a4="${copy}">${t('app.row.restart')}</button>
            <button class="btn btn-secondary btn-sm" data-action="workerAction" data-a1="${escapeHtml(svc.slug)}" data-a2="${down ? 'start' : 'stop'}" data-a3="${inst.worker.id}" data-a4="${copy}">${down ? t('app.start') : t('app.row.stop')}</button>
            <button class="btn btn-ghost btn-sm" data-action="loadWorkerLogs" data-a1="${escapeHtml(svc.slug)}" data-a2="${inst.worker.id}" data-a3="logs-${escapeHtml(svc.slug)}-${inst.worker.id}-${copy}" data-a4="${copy}">${t('app.logs')}</button>
            ${_isOwner && copy === 1 && ((svc.docker && svc.docker.env) || []).some(e => e.seed_file) ? `<button class="btn btn-ghost btn-sm" data-action="revealWalletSeed" data-a1="${escapeHtml(svc.slug)}" data-a2="${inst.worker.id}" data-a3="${escapeHtml(inst.worker.name)}">${t('app.detail.show_seed')}</button>` : ''}
            ${copy === 1 ? `<button class="btn btn-danger btn-sm" data-action="${svc.custom ? 'removeCustomFromBox' : 'removeService'}" data-a1="${escapeHtml(svc.slug)}" data-a2="${inst.worker.id}" data-a3="${escapeHtml(inst.worker.name)}">${t('app.detail.remove_box')}</button>` : ''}
          </div>` : ''}
        </div>
        <div class="log-viewer log-viewer-inline" id="logs-${escapeHtml(svc.slug)}-${inst.worker.id}-${copy}" style="display:none;"></div>`;
      }
      html += `</div>`;
    }
    html += restoreLeftoverRows(svc, onlineWorkers, instances);

    const instancesHtml = html;
    if (isDeployed && instancesHtml) {
      return infoHtml.replace('<p class="sd-desc">', instancesHtml + '<p class="sd-desc">')
        + (deployHtml ? `<details class="sd-more"><summary>${svc.custom ? t('app.detail.more_boxes') : t('app.detail.more_boxes_image')}</summary>${deployHtml}</details>` : '');
    }
    return infoHtml + deployHtml + instancesHtml;
  }

  // A restore that did not finish can leave only its half-written volume on a
  // box, with no container of the service to list. The worker names those
  // services in its heartbeat, so each such box still gets its Remove from this
  // box, which offers the owner the delete of that data.
  function restoreLeftoverRows(svc, onlineWorkers, instances) {
    const listed = new Set(instances.map(i => i.worker.id));
    const boxes = onlineWorkers.filter((w) => {
      const left = (w.system_info || {}).restore_unfinished;
      return !listed.has(w.id) && Array.isArray(left) && left.includes(svc.slug);
    });
    if (!boxes.length) return '';
    return `
      <div class="sd-block sd-instances">
        <h4 class="sd-h">${t('app.detail.restore_unfinished')}</h4>${boxes.map(w => `
        <div class="sd-inst">
          <span class="cell cell-warn"></span>
          <strong class="sd-inst-box">${escapeHtml(w.name)}</strong>
          <span class="state state-warn">${t('app.detail.partial_restore')}</span>
          ${_canWrite ? `<div class="sd-inst-actions">
            <button class="btn btn-danger btn-sm" data-action="removeService" data-a1="${escapeHtml(svc.slug)}" data-a2="${w.id}" data-a3="${escapeHtml(w.name)}" data-a4="leftover">${t('app.detail.remove_box')}</button>
          </div>` : ''}
        </div>`).join('')}
      </div>`;
  }

  // -----------------------------------------------------------
  // Custom services: the user's own image, deployed with the catalog's
  // restrictions and no earnings collector (app/custom_services.py).
  // -----------------------------------------------------------
  const CUSTOM_SERVICE_TITLE = t('app.custom.title');

  function customServiceBanner(svc) {
    const def = svc.definition || {};
    const docker = svc.docker || {};
    const mem = (docker.resources && docker.resources.mem_limit) || def.mem_limit || '';
    const warnings = (svc.warnings || []).map(w => `<p class="form-hint text-warn">${escapeHtml(w)}</p>`).join('');
    const actions = _isOwner ? `
        <div class="sd-actions">
          <button class="btn btn-secondary btn-sm" data-action="openCustomServiceEditor" data-a1="${escapeHtml(svc.slug)}">${t('app.custom.edit')}</button>
          <button class="btn btn-danger btn-sm" data-action="deleteCustomService" data-a1="${escapeHtml(svc.slug)}">${t('app.custom.delete')}</button>
        </div>` : '';
    return `
    <div class="inline-note inline-note-warn sd-block custom-service-banner">
      ${def.data_path
        ? t('app.custom.banner_data_html', { title: CUSTOM_SERVICE_TITLE, image: escapeHtml(docker.image || def.image || ''), mem: escapeHtml(mem), path: escapeHtml(def.data_path) })
        : t('app.custom.banner_html', { title: CUSTOM_SERVICE_TITLE, image: escapeHtml(docker.image || def.image || ''), mem: escapeHtml(mem) })}
      ${warnings}${actions}
    </div>
    <p class="sd-desc">${escapeHtml(svc.description || '')}</p>`;
  }

  let _customServices = [];

  async function loadCustomServices() {
    const box = document.getElementById('custom-services');
    if (!box) return;
    try {
      _customServices = await api('/api/custom-services');
    } catch (err) {
      _customServices = [];
    }
    if (!_customServices.length && !_isOwner) {
      box.innerHTML = '';
      return;
    }
    const rows = _customServices.map(svc => `
      <tr class="service-card cat-row" data-slug="${escapeHtml(svc.slug)}">
        <td class="cat-svc">
          <span class="service-name">${escapeHtml(svc.name)}</span>
          <span class="badge badge-category" title="${CUSTOM_SERVICE_TITLE}">${t('app.row.custom')}</span>
          <span class="service-desc"><code>${escapeHtml((svc.docker && svc.docker.image) || '')}</code></span>
        </td>
        <td class="cat-act"><button class="btn btn-secondary btn-sm" data-action="openServiceDetail" data-a1="${escapeHtml(svc.slug)}">${t('app.cat.manage')}</button></td>
      </tr>`).join('');
    box.innerHTML = `
      <div class="custom-services-head">
        <h3 class="sd-h">${t('app.custom.yours')}</h3>
        ${_isOwner ? `<button class="btn btn-secondary btn-sm" data-action="openCustomServiceEditor">${t('app.custom.add')}</button>` : ''}
      </div>
      ${rows
        ? `<table class="catalog-table"><tbody>${rows}</tbody></table>`
        : `<p class="sd-note">${t('app.custom.empty')}</p>`}`;
  }

  function _customEnvRow(env) {
    const e = env || { key: '', value: '', secret: false, is_set: false };
    const placeholder = e.secret && e.is_set ? t('app.custom.unchanged') : t('app.custom.value');
    return `
      <div class="custom-env-row">
        <input class="form-input" type="text" data-env="key" value="${escapeHtml(e.key || '')}" placeholder="${t('app.custom.name_placeholder')}" spellcheck="false" autocomplete="off" aria-label="${t('app.custom.var_name')}">
        <input class="form-input" type="${e.secret ? 'password' : 'text'}" data-env="value" value="${escapeHtml(e.secret ? '' : (e.value || ''))}" placeholder="${placeholder}" spellcheck="false" autocomplete="off" aria-label="${t('app.custom.value_label')}">
        <label class="custom-env-secret"><input type="checkbox" data-env="secret"${e.secret ? ' checked' : ''}> ${t('app.custom.secret')}</label>
        <button class="btn btn-ghost btn-sm" data-action="removeCustomEnvRow" data-a1="event">${t('app.cashout.remove')}</button>
      </div>`;
  }

  function addCustomEnvRow() {
    document.getElementById('custom-env-rows')?.insertAdjacentHTML('beforeend', _customEnvRow());
  }

  function removeCustomEnvRow(event) {
    event.target.closest('.custom-env-row')?.remove();
  }

  async function openCustomServiceEditor(slug) {
    let def = { name: '', image: '', env: [], command: '', data_path: '', mem_limit: '512m' };
    if (slug) {
      try {
        def = (await api(`/api/services/${encodeURIComponent(slug)}`)).definition || def;
      } catch (err) {
        toast(t('app.custom.load_failed', { slug, error: err.message }), 'error');
        return;
      }
    }
    closeModal('service-detail-modal');
    const title = document.getElementById('custom-service-title');
    const body = document.getElementById('custom-service-body');
    if (!body) return;
    if (title) title.textContent = slug ? t('app.custom.edit_name', { name: def.name }) : t('app.custom.add');
    body.innerHTML = `
      <div class="inline-note inline-note-warn">
        ${t('app.custom.editor_warning')}
      </div>
      <div class="form-group">
        <label class="form-label" for="custom-name">${t('app.custom.name')}</label>
        <input class="form-input" type="text" id="custom-name" maxlength="60" value="${escapeHtml(def.name)}" autocomplete="off">
      </div>
      <div class="form-group">
        <label class="form-label" for="custom-image">${t('app.image.label')}</label>
        <input class="form-input" type="text" id="custom-image" value="${escapeHtml(def.image)}" placeholder="publisher/image:1.2.3" spellcheck="false" autocomplete="off">
        <div class="form-hint">${t('app.custom.image_hint')}</div>
      </div>
      <div class="form-group">
        <div class="form-label">${t('app.custom.env')}</div>
        <div id="custom-env-rows">${(def.env || []).map(_customEnvRow).join('')}</div>
        <button class="btn btn-ghost btn-sm" data-action="addCustomEnvRow">${t('app.custom.add_var')}</button>
        <div class="form-hint">${t('app.custom.env_hint')}</div>
      </div>
      <div class="form-group">
        <label class="form-label" for="custom-command">${t('app.custom.command')}</label>
        <input class="form-input" type="text" id="custom-command" value="${escapeHtml(def.command || '')}" spellcheck="false" autocomplete="off">
      </div>
      <div class="form-group">
        <label class="form-label" for="custom-data-path">${t('app.custom.data_path')}</label>
        <input class="form-input" type="text" id="custom-data-path" value="${escapeHtml(def.data_path || '')}" placeholder="/data" spellcheck="false" autocomplete="off">
        <div class="form-hint">${t('app.custom.data_hint')}</div>
      </div>
      <div class="form-group">
        <label class="form-label" for="custom-mem">${t('app.custom.mem')}</label>
        <input class="form-input" type="text" id="custom-mem" value="${escapeHtml(def.mem_limit || '512m')}" placeholder="512m" spellcheck="false" autocomplete="off">
      </div>
      <div id="custom-service-notes"></div>
      <div class="sd-actions">
        <button class="btn btn-primary" data-action="saveCustomService" data-a1="${escapeHtml(slug || '')}">${t('app.save')}</button>
        <button class="btn btn-ghost" data-action="closeModal" data-a1="custom-service-modal">${t('app.cancel')}</button>
        <span id="custom-service-status" class="sd-status"></span>
      </div>`;
    openModal('custom-service-modal');
  }

  async function saveCustomService(slug) {
    const value = (id) => (document.getElementById(id)?.value || '').trim();
    const env = Array.from(document.querySelectorAll('#custom-env-rows .custom-env-row')).map(row => ({
      key: row.querySelector('[data-env="key"]').value.trim(),
      value: row.querySelector('[data-env="value"]').value,
      secret: row.querySelector('[data-env="secret"]').checked,
    })).filter(e => e.key || e.value);
    const body = {
      name: value('custom-name'),
      image: value('custom-image'),
      env,
      command: value('custom-command'),
      data_path: value('custom-data-path'),
      mem_limit: value('custom-mem'),
    };
    const statusEl = document.getElementById('custom-service-status');
    const notes = document.getElementById('custom-service-notes');
    if (statusEl) statusEl.textContent = t('app.custom.saving');
    let res;
    try {
      res = slug
        ? await api(`/api/custom-services/${encodeURIComponent(slug)}`, { method: 'PUT', body })
        : await api('/api/custom-services', { method: 'POST', body });
    } catch (err) {
      if (statusEl) statusEl.textContent = '';
      toast(err.message, 'error');
      return;
    }
    const target = slug || res.slug;
    const warnings = (res.warnings || []).map(w => `<p class="form-hint text-warn">${escapeHtml(w)}</p>`).join('');
    loadCustomServices();
    if (slug && res.deployed) {
      // The running containers keep the old definition until they are redeployed.
      if (statusEl) statusEl.textContent = t('app.custom.saved_status');
      if (notes) {
        notes.innerHTML = `${warnings}
          <div class="inline-note">${t('app.custom.old_settings')}
            <button class="btn btn-secondary btn-sm" data-action="redeployCustomService" data-a1="${escapeHtml(target)}">${t('app.custom.redeploy_running')}</button>
          </div>`;
      }
      return;
    }
    (res.warnings || []).forEach(w => toast(w, 'warning'));
    toast(slug ? t('app.custom.saved') : t('app.custom.added'), 'success');
    closeModal('custom-service-modal');
    openServiceDetail(target);
  }

  async function redeployCustomService(slug) {
    const workers = (await api('/api/workers')).filter(w => w.status === 'online' && (w.containers || []).some(c => c.slug === slug));
    if (!workers.length) { toast(t('app.image.none_running'), 'warning'); return; }
    if (!await askConfirm(t('app.custom.redeploy_confirm', { slug, boxes: workers.map(w => w.name).join(', ') }))) return;
    let ok = 0;
    for (const w of workers) {
      try {
        await api(`/api/deploy/${encodeURIComponent(slug)}?worker_id=${w.id}`, { method: 'POST', body: { env: {}, replace_existing: true } });
        ok++;
      } catch (err) {
        toast(t('app.image.redeploy_failed', { box: w.name, error: err.message }), 'error');
      }
    }
    if (ok) toast(t('app.custom.redeployed', { slug, n: ok }), 'success');
    closeModal('custom-service-modal');
    refreshAccountLinks(true);
  }

  async function deleteCustomService(slug) {
    if (!await askConfirm({ text: t('app.custom.delete_confirm', { slug }), ok: t('app.custom.delete'), danger: true })) return;
    try {
      await api(`/api/custom-services/${encodeURIComponent(slug)}`, { method: 'DELETE' });
    } catch (err) {
      toast(err.message, 'error');
      return;
    }
    toast(t('app.custom.deleted', { slug }), 'success');
    closeModal('service-detail-modal');
    loadCustomServices();
  }

  // Removing a custom container from a box. Its data volume stays unless the
  // owner asks for it to go too: the worker cannot judge whether a volume of
  // a service its catalog does not know is irreplaceable, so it only deletes
  // one with allow_delete_critical and the set of volumes it named, which is
  // owner-only on the server too and asks for the owner's password (api()
  // shows the prompt) after the owner reviewed that set.
  async function removeCustomFromBox(slug, workerId, boxName) {
    if (!await askConfirm({ text: t('app.custom.remove_confirm', { slug, box: boxName }), ok: t('app.detail.remove_box'), danger: true })) return;
    let query = `?worker_id=${encodeURIComponent(workerId)}`;
    const withData = _isOwner && await askConfirm({ text: t('app.custom.remove_data_confirm', { box: boxName }), typed: slug });
    if (withData) query += '&delete_volumes=true';
    const path = `/api/services/${encodeURIComponent(slug)}${query}`;
    try {
      let result;
      try {
        result = await api(path, { method: 'DELETE' });
      } catch (err) {
        // The box names the volumes it cannot judge (its catalog does not know
        // this service): the owner reviews exactly those, then the password.
        if (!withData || err.code !== 'critical_volume') throw err;
        if (_desktopKeepsCriticalData(slug, workerId, boxName)) return;
        const reviewed = await confirmCriticalVolumes(slug, boxName, err.refusal);
        if (!reviewed) return;
        result = await api(`${path}&allow_delete_critical=true&${reviewed}`, { method: 'DELETE', body: {} });
      }
      _removeToast(t('app.svc.removed_from', { slug, box: boxName }), result, boxName);
      refreshAccountLinks(true, true);
    } catch (err) {
      toast(t('app.custom.remove_failed', { error: err.message }), 'error');
    }
    openServiceDetail(slug);
  }

  async function deployServiceToWorkers(slug) {
    const picked = `.deploy-worker-cb[data-slug="${slug}"]:checked:not(:disabled)`;
    const fresh = _selectedWorkerIds(`${picked}:not([data-routed])`);
    // A routed box ticked to leave its route (_routeSwitchBoxes) already runs the service.
    const switching = _selectedWorkerIds(`${picked}[data-routed]`);
    // Unlocked by Direct, a routed box leaves its route only by its own tick,
    // never through a changed Instances count (route 0 would go with it).
    const switchable = _selectedWorkerIds(`.deploy-worker-cb[data-slug="${slug}"][data-routed]:not(:disabled)`);
    const rescaled = _rescaledWorkerIds(slug).filter((id) => !fresh.includes(id) && !switchable.includes(id));
    if (rescaled.length && !await askConfirm(t('app.dep.rescale_confirm', { slug }))) return;
    const again = [...switching, ...rescaled];
    if (fresh.length === 0 && again.length === 0) {
      const allCbs = document.querySelectorAll(`.deploy-worker-cb[data-slug="${slug}"]`).length;
      const selectable = document.querySelectorAll(`.deploy-worker-cb[data-slug="${slug}"]:not(:disabled)`).length;
      if (allCbs > 0 && selectable === 0) {
        const msg = _changeSettingHint(slug);
        toast(msg, 'warning');
        const statusEl = document.getElementById(`deploy-status-${slug}`);
        if (statusEl) statusEl.textContent = msg;
        return;
      }
    }
    // Only nodes that already run the service: their recorded credentials are
    // reused, so the empty credential boxes are not missing.
    await _deployToWorkers(slug, [...fresh, ...again], {
      rescaleOnly: fresh.length === 0 && again.length > 0,
      replaceWorkers: rescaled,
      routeRoot: document.getElementById('service-detail-body'),
    });
  }

  // `?instance=` only for copies 2+: the first copy is addressed the way it always was.
  function _instanceQuery(instance) {
    const n = parseInt(instance);
    return n > 1 ? `&instance=${n}` : '';
  }

  async function workerAction(slug, action, workerId, instance) {
    try {
      const out = await api(`/api/services/${slug}/${action}?worker_id=${workerId}${_instanceQuery(instance)}`, { method: 'POST' });
      // A routed copy the worker started or stopped, but could not make that last through a power cut.
      if (out && out.warning) toast(out.warning, 'warning');
      // Refresh the modal
      openServiceDetail(slug);
      refreshAccountLinks(true, true);
    } catch (err) {
      toast(t('app.svc.action_failed', { action, error: err.message }), 'error');
    }
  }

  async function loadWorkerLogs(slug, workerId, elemId, instance) {
    const viewer = document.getElementById(elemId);
    if (!viewer) return;
    if (viewer.style.display === 'none') {
      viewer.style.display = 'block';
      logNote(viewer, t('logs.loading_short'));
      try {
        const data = await api(`/api/services/${slug}/logs?worker_id=${workerId}&lines=100${_instanceQuery(instance)}`);
        renderLogs(viewer, data.logs || t('logs.none'));
      } catch (err) {
        logNote(viewer, t('logs.failed', { error: err.message }));
      }
    } else {
      viewer.style.display = 'none';
    }
  }

  async function loadDetailLogs(slug) {
    // Legacy — kept for backward compat
    const viewer = document.getElementById(`detail-logs-${slug}`);
    if (!viewer) return;
    logNote(viewer, t('logs.loading_short'));
    try {
      const data = await api(`/api/services/${slug}/logs?lines=100`);
      renderLogs(viewer, data.logs || t('logs.none'));
    } catch (err) {
      logNote(viewer, t('logs.failed', { error: err.message }));
    }
  }

  // -----------------------------------------------------------
  // Settings
  // -----------------------------------------------------------
  // Which stored credentials are about to stop working.
  //
  // Several providers issue session cookies measured in hours. When one dies,
  // collection stops and nothing says so — the dashboard keeps showing the last
  // balance it managed to read, which is indistinguishable from a service that
  // simply is not earning. This is the warning before that, not after.
  //
  // Worst first, because the only rows that need acting on are the bad ones.
  const CREDENTIAL_STATUS = {
    likely_expired: {rank: 0, label: t('app.credh.likely_expired'), tone: 'text-fail'},
    expiring_soon: {rank: 1, label: t('app.credh.expiring_soon'), tone: 'text-warn'},
    no_known_expiry: {rank: 2, label: t('app.credh.no_known_expiry'), tone: 'muted'},
    fresh: {rank: 3, label: t('app.credh.fresh'), tone: 'text-ok'},
  };

  function credentialStatus(status) {
    return Object.hasOwn(CREDENTIAL_STATUS, status) ? CREDENTIAL_STATUS[status] : CREDENTIAL_STATUS.no_known_expiry;
  }

  // Keep the worst forecast per collector, with the fields and earliest
  // stated expiry at that severity.
  function credentialForecasts(rows) {
    const forecasts = new Map();
    const ordered = [...(rows || [])].sort((a, b) => credentialStatus(a.status).rank - credentialStatus(b.status).rank);
    for (const row of ordered) {
      if (row.status !== 'likely_expired' && row.status !== 'expiring_soon') continue;
      if (!forecasts.has(row.service)) {
        forecasts.set(row.service, { service: row.service, status: row.status, fields: [], expiresAt: null });
      }
      const forecast = forecasts.get(row.service);
      if (forecast.status !== row.status) continue;
      if (row.field) forecast.fields.push(String(row.field).replace(/_/g, ' '));
      if (row.expires_at && (!forecast.expiresAt || row.expires_at < forecast.expiresAt)) forecast.expiresAt = row.expires_at;
    }
    return [...forecasts.values()].map(({ service, status, fields, expiresAt }) => ({
      service,
      status,
      fieldNames: joinAnd(fields),
      date: expiresAt
        ? new Date(expiresAt).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' }) : '',
    }));
  }

  // The status chip of one credential, in words and a tone.
  function credentialChip(status) {
    const info = credentialStatus(status);
    const tone = { 'text-fail': 'chip-fail', 'text-warn': 'chip-warn', 'text-ok': 'chip-ok' }[info.tone] || 'chip-muted';
    return `<span class="s-chip ${tone}">${escapeHtml(info.label)}</span>`;
  }

  // The table rows. Pure, so the harness can run it: names come from the
  // collectors' own list, and a credential's value never reaches this page.
  function credentialHealthHtml(rows, names, alerts) {
    const attention = collectorAttention(alerts, []);
    rows = [...rows];
    rows.sort((a, b) => credentialStatus(a.status).rank - credentialStatus(b.status).rank);
    const body = rows.map(row => {
      const age = row.age_hours >= 48
        ? t('app.credh.days_old', { n: Math.round(row.age_hours / 24) })
        : t('app.credh.hours_old', { n: Math.round(row.age_hours) });
      // A JWT states its own expiry; that date is the fact, the lifetime a guess.
      let lasts;
      if (row.expires_at) {
        lasts = escapeHtml(t('app.credh.expires_on', { date: new Date(row.expires_at).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' }) }));
      } else if (row.expected_lifetime_hours) {
        lasts = escapeHtml(row.expected_lifetime_hours >= 48
          ? t('app.credh.about_days', { n: Math.round(row.expected_lifetime_hours / 24) })
          : t('app.credh.about_hours', { n: row.expected_lifetime_hours }));
      } else {
        lasts = `<span class="dash">${escapeHtml(t('app.credh.not_known'))}</span>`;
      }
      // The durable alternative is the actual fix, not a nag: swapping to it
      // ends the expiry cycle instead of restarting it.
      const disabled = attention.get(row.service)?.action === 'dashboard';
      const durable = !disabled && (row.durable_alternative_missing || []).length
        ? `<span class="sub">${t('app.credh.durable', { fields: escapeHtml(row.durable_alternative_missing.join(', ')) })}</span>`
        : '';
      const why = row.why ? `<span class="sub">${escapeHtml(row.why)}</span>` : '';
      const needsAction = row.status === 'likely_expired' || row.status === 'expiring_soon';
      const name = (names && names[row.service]) || row.service;
      const key = pollKey(row.service, row.field);
      const action = disabled
        ? `<a class="btn btn-secondary btn-sm" href="${globalThis.CP_BASE || ''}/#${disabledAccountAnchor(row.service)}" data-poll-key="${key}">${t('app.es.open_dashboard')}</a>`
        : needsAction && _isOwner ? `<button type="button" class="btn btn-secondary btn-sm" data-action="openCollectorSection" data-a1="${escapeHtml(row.service)}" data-poll-key="${key}">${t('app.credh.update')}</button>`
        : '';
      return `<tr>
        <td><span class="name">${escapeHtml(name)}</span> <span class="muted">${escapeHtml(String(row.field).replace(/_/g, ' '))}</span>${why}${durable}</td>
        <td class="inl nowrap" data-label="${escapeHtml(t('app.credh.col.age'))}">${escapeHtml(age)}</td>
        <td class="inl" data-label="${escapeHtml(t('app.credh.col.lasts'))}">${lasts}</td>
        <td>${credentialChip(row.status)}</td>
        <td class="c-act">${action}</td>
      </tr>`;
    }).join('');
    return `<table class="s-table stack"><thead><tr>
        <th>${t('app.credh.col.login')}</th><th>${t('app.credh.col.age')}</th><th>${t('app.credh.col.lasts')}</th>
        <th>${t('app.credh.col.status')}</th><th class="c-act"><span class="sr-only">${t('app.credh.col.action')}</span></th>
      </tr></thead><tbody>${body}</tbody></table>`;
  }

  let _healthReads = 0;
  let _healthDrawn = 0;
  async function loadCredentialHealth(opts = {}) {
    // The bell poll and a collector save both read this source.
    const read = ++_healthReads;
    if (!opts.poll) _healthDrawn = read;
    let rows = null;
    try {
      // A reader may not see credential health: the server refuses it, so its
      // part of the bell is empty, not unavailable on every poll.
      const data = _isReader ? [] : await api('/api/credentials/health');
      if (Array.isArray(data)) rows = data;
    } catch (err) {
      if (read < _healthDrawn) return;
      console.warn('Could not load credential health:', err);
    }
    if (read < _healthDrawn) return;
    _healthDrawn = read;
    settingsNote('health', rows);
    renderCollectorAlerts();
    renderCredentialHealth();
  }

  function renderCredentialHealth() {
    const card = document.getElementById('credential-health-card');
    const body = document.getElementById('credential-health-body');
    if (!card || !body) return;
    const rows = _settings.health;
    const indexLink = document.getElementById('credential-health-link');
    const hasRows = !!rows?.length;
    if (indexLink) indexLink.hidden = !hasRows;
    card.style.display = hasRows ? '' : 'none';
    if (hasRows) renderPollRegion(body, credentialHealthHtml(rows, _collectorNames, _settings.alerts?.alerts || []));
    markCollectorExpiry(rows);
  }

  // --- The Settings overview: attention block, index status lines, chips -----
  //
  // Each loader notes what it read here; undefined means not loaded yet and null
  // a failed load. settingsOverview() turns that into the words of all three
  // places at once, so the index, the chip and the attention row never disagree.
  const _settings = {};
  let _finishCollectionAnchor = null;
  // Collector names by slug, for rows that carry only the slug.
  let _collectorNames = {};

  function settingsNote(part, value) {
    _settings[part] = value;
    const done = renderSettingsOverview();
    if (done && _finishCollectionAnchor) {
      requestAnimationFrame(() => _finishCollectionAnchor?.(true));
    }
  }

  // "a", "a and b", "a, b and c", in the page's language.
  function joinAnd(items) {
    const list = (items || []).map(String).filter(Boolean);
    if (list.length < 2) return list[0] || '';
    let text = list[0];
    for (const item of list.slice(1, -1)) text = t('i18n.list_sep', { first: text, next: item });
    return t('i18n.list_and', { first: text, last: list[list.length - 1] });
  }

  // "configured", "partial" or "none": EVERY required field, not any field.
  //
  // `.some` meant a service needing an email AND a password showed
  // "Configured" with only the email set — while the server's own
  // make_collectors skipped it for the missing one, so it silently never
  // collected. The badge asserted the opposite of what was happening.
  function collectorFieldSet(f, config) {
    const secrets = (config && config._secrets) || {};
    return f.secret ? !!secrets[f.key] : !!String((config || {})[f.key] || '').trim();
  }

  function collectorState(col, config) {
    const isSet = f => collectorFieldSet(f, config);
    if (!col.fields.some(isSet)) return 'none';
    const required = col.fields.filter(f => f.required);
    const setCount = required.filter(isSet).length;
    return setCount === required.length ? 'configured' : 'partial';
  }

  function isCollectorFailure(alert) {
    return (alert.kind || 'collector') === 'collector' && alert.platform !== 'collection';
  }

  function isCollectorProblem(alert) {
    return alert.kind === 'account_disabled' || isCollectorFailure(alert);
  }

  // An observed problem wins over a forecast. Disabled accounts take
  // precedence over authentication errors, and provider and parser failures
  // carry no credential action.
  function collectorAttention(alerts, forecasts) {
    const items = new Map();
    const severity = ['auth', '', 'shape', 'transient'];
    for (const alert of alerts) {
      if (!isCollectorProblem(alert)) continue;
      const disabled = alert.kind === 'account_disabled';
      const category = severity.includes(alert.category) ? alert.category : '';
      const rank = disabled ? 0 : 1 + severity.indexOf(category);
      if (items.get(alert.platform)?.rank <= rank) continue;
      const action = disabled ? 'dashboard' : rank <= 2 ? 'credentials' : '';
      items.set(alert.platform, { alert, rank, action });
    }
    for (const forecast of forecasts) {
      if (!items.has(forecast.service)) items.set(forecast.service, { forecast, action: 'credentials' });
    }
    return items;
  }

  // The words for every place, from what the loaders read. Pure, so the harness
  // can run it. A row: {key, tone: warn|fail|unknown, tag, what, where, why, label, href}.
  function settingsOverview(s) {
    const rows = [];
    const fine = [];
    const status = {};
    const say = (id, text, tone = '') => { status[id] = { text, tone }; };

    const coll = s.collectors;
    let anyConfigured = false;
    if (coll) {
      const states = coll.meta.map(col => ({ col, state: collectorState(col, coll.config) }));
      anyConfigured = states.some(x => x.state === 'configured');
      // The same rule as the list's "Set up" group, so the two never disagree.
      const set = states.filter(x => x.state !== 'none').length;
      const partial = states.filter(x => x.state === 'partial');
      if (partial.length) {
        say('set-collection', t('app.set.idx.coll_partial', { n: partial.length }), 'warn');
        rows.push({ key: ['collector-setup'], tone: 'warn', tag: t('app.set.tag.fix'), what: t('app.set.attn.coll_partial', { n: partial.length }),
          why: t('app.set.attn.coll_partial_why', { names: joinAnd(partial.map(x => x.col.name)) }),
          label: t('app.set.attn.coll_partial_do'), href: `#collector-${partial[0].col.slug}`, open: partial[0].col.slug });
      } else if (coll.meta.length) {
        say('set-collection', t('app.set.idx.coll', { n: set, total: coll.meta.length }), set ? 'ok' : '');
      }
      // "In order" counts only finished collectors; a partial one is a row above.
      const done = states.filter(x => x.state === 'configured').length;
      if (done) fine.push(t('app.set.fine.coll', { n: done, total: coll.meta.length }));
      if (coll.meta.length && !set) {
        rows.push({ key: ['collectors-missing'], tone: 'warn', tag: t('app.set.tag.start'), what: t('app.set.attn.coll_none'),
          why: t('app.set.attn.coll_none_why'), label: t('app.set.attn.coll_none_do'), href: '#set-collection' });
      }
    }
    // The bell's own reading, so this page cannot say all is well while the
    // bell shows failures. As in the bell, a collector that failed its last
    // run is that failure's row, and its health forecast gets no row.
    const alerts = s.alerts;
    const list = alerts?.alerts || [];
    const health = s.health;
    const forecasts = credentialForecasts(health);
    const attention = collectorAttention(list, forecasts);
    const runFailed = a => (a.kind || 'collector') === 'collector' && a.platform === 'collection';
    if (alerts) {
      if (list.some(runFailed)) {
        rows.push({ key: ['collection-failed'], tone: 'fail', tag: t('app.set.tag.fix'), what: t('app.set.attn.run_failed'),
          why: t('app.set.attn.run_failed_why'), label: t('app.set.attn.coll_stale_do'), href: '#set-collection', run: 'testCollectors' });
      }
      if (list.some(a => a.kind === 'image_update')) {
        rows.push({ key: ['image-updates'], tone: 'warn', tag: t('app.set.tag.fix'), what: t('fleet.updates.title'),
          label: t('app.attn.open_fleet'), href: '/fleet#fleet-updates' });
      }
      // The yearly tax export lives on Payouts, not the Dashboard: its own row, to the page the bell opens.
      const taxExport = a => a.kind === 'reminder' && a.category === 'tax_export';
      for (const a of list.filter(taxExport)) {
        rows.push({ key: ['tax-export'], tone: 'warn', tag: t('app.set.tag.soon'), what: a.platform, why: a.error,
          label: t('app.bell.tax_open'), href: a.url });
      }
      const elsewhere = list.filter(a => a.kind !== 'image_update' && !taxExport(a) && !runFailed(a) && !isCollectorProblem(a));
      if (elsewhere.length) {
        rows.push({ key: ['dashboard-alerts'], tone: 'warn', tag: t('app.set.tag.fix'), what: t('app.set.attn.elsewhere', { n: elsewhere.length }),
          why: t('app.set.attn.elsewhere_why'), label: t('app.es.open_dashboard'), href: '/' });
      }
      if (alerts.collection_stale) {
        rows.push({ key: ['stale-collection'], tone: 'fail', tag: t('app.set.tag.fix'), what: t('app.set.attn.coll_stale'),
          why: `${settingsAgo(alerts.last_run_age_seconds)}. ${t('app.set.attn.coll_stale_why')}`,
          label: t('app.set.attn.coll_stale_do'), href: '#set-collection', run: 'testCollectors' });
      } else if (anyConfigured) {
        if (alerts.collected) fine.push(settingsAgo(alerts.last_run_age_seconds));
        else if (!list.some(runFailed)) {
          rows.push({ key: ['first-collection'], tone: 'warn', tag: t('app.set.tag.start'), what: t('app.set.coll.never'),
            why: t('app.set.attn.coll_never_why'), label: t('app.set.attn.coll_stale_do'), href: '#set-collection', run: 'testCollectors' });
        }
      }
    }

    for (const [platform, { alert, action }] of attention) {
      if (!alert) continue;
      const names = _collectorNames[platform] || platform;
      const disabled = alert.kind === 'account_disabled';
      const open = action === 'credentials' && coll?.meta.some(col => col.slug === platform) ? platform : undefined;
      const dashboard = action === 'dashboard' || (action === 'credentials' && !open);
      rows.push({ key: ['collector-problem', platform], tone: 'fail', tag: t('app.set.tag.fix'),
        what: disabled ? t('app.set.attn.disabled', { n: 1 }) : t('app.set.attn.coll_failed', { n: 1 }),
        why: disabled ? t('app.set.attn.disabled_why', { names }) : t('app.set.attn.coll_failed_why', { names }),
        label: open ? t('app.set.attn.coll_failed_do') : dashboard ? t('app.es.open_dashboard') : '',
        href: open ? `#collector-${open}` : disabled ? `/#${disabledAccountAnchor(platform)}` : dashboard ? '/' : '', open });
    }

    if (Array.isArray(health) && health.length) {
      const expired = forecasts.filter(r => r.status === 'likely_expired');
      const soon = forecasts.filter(r => r.status === 'expiring_soon');
      if (expired.length) say('credential-health-card', t('app.set.idx.health_expired', { n: expired.length }), 'fail');
      else if (soon.length) say('credential-health-card', t('app.set.idx.health_soon', { n: soon.length }), 'warn');
      else say('credential-health-card', t('app.set.idx.health', { n: new Set(health.map(r => r.service)).size }), 'ok');
      for (const { forecast: row } of attention.values()) {
        if (!row) continue;
        const name = _collectorNames[row.service] || row.service;
        const gone = row.status === 'likely_expired';
        const open = coll?.meta.some(col => col.slug === row.service) ? row.service : undefined;
        rows.push({ key: ['forecast', row.service], tone: gone ? 'fail' : 'warn', tag: gone ? t('app.set.tag.fix') : t('app.set.tag.soon'),
          what: gone ? t('app.set.attn.login_expired', { name }) : t('app.set.attn.login_soon', { name }),
          where: row.fieldNames,
          why: gone ? t('app.set.attn.login_expired_why')
            : (row.date ? t('app.set.attn.login_soon_date', { date: row.date }) : t('app.set.attn.login_soon_why')),
          label: open ? t('app.set.attn.login_do') : '', href: open ? `#collector-${open}` : '', open });
      }
    }

    const ids = s.identities;
    if (Array.isArray(ids)) {
      const inUse = ids.filter(r => r.kind !== 'backup' && r.status === 'active').length;
      say('set-identities', ids.length ? t('app.set.idx.ids', { n: ids.length, used: inUse }) : t('app.set.idx.ids_none'));
      if (ids.length) fine.push(t('app.set.fine.ids', { n: ids.length }));
    }

    if (typeof s.drafts === 'number') {
      say('set-import', s.drafts ? t('app.set.idx.drafts', { n: s.drafts }) : t('app.set.idx.drafts_none'));
    }

    const key = s.key;
    if (key) {
      if (key.outside) {
        say('set-key', t('app.set.key.outside'), 'ok');
        fine.push(t('app.set.key.outside'));
      } else if (key.removable) {
        say('set-key', t('app.set.key.copy_left'), 'warn');
        rows.push({ key: ['key-copy'], tone: 'warn', tag: t('app.set.tag.fix'), what: t('app.set.attn.key_copy'),
          why: t('app.set.attn.key_why'), label: t('app.set.attn.key_open'), href: '#set-key' });
      } else if (key.source === 'data' || key.file_inside) {
        say('set-key', t('app.set.key.data'), 'warn');
        rows.push({ key: ['key-data'], tone: 'warn', tag: t('app.set.tag.fix'), what: t('app.set.attn.key_data'),
          why: t('app.set.attn.key_why'), label: t('app.set.attn.key_do'), href: '#set-key', run: 'openEncryptionKeyMove' });
      } else if (key.data_copy === 'different') {
        // The key comes from outside, and an older, different file is still in the folder.
        say('set-key', t('app.set.key.old_left'));
      } else if (key.data_copy === 'same') {
        say('set-key', t('app.set.key.copy_left'), 'warn');
      } else {
        // No claim the server did not make: the key card says the rest.
        say('set-key', t('app.set.key.see'));
      }
    }

    const es = s.earners;
    if (Array.isArray(es)) {
      const c = earnerCounts(es);
      const boxKind = r => r.kind || 'docker';
      // File mode affects new deployments. Counts are needed to check existing ones.
      const unknown = es.filter(r => boxKind(r) !== 'android' && (r.in_file == null || r.in_config == null));
      if (!es.length) say('set-earner-secrets', t('app.earner_secrets.no_workers'));
      else if (c.total) say('set-earner-secrets', t('app.es.chip', { n: c.inFile, total: c.total }), c.inConfig || unknown.length ? 'warn' : 'ok');
      else if (unknown.length) say('set-earner-secrets', t('app.es.chip_unknown', { n: unknown.length }), 'warn');
      else say('set-earner-secrets', t('app.es.chip_none'));
      const exposed = es.filter(r => (Number(r.in_config) || 0) > 0);
      if (exposed.length) {
        rows.push({ key: ['earner-secrets'], tone: 'warn', tag: t('app.set.tag.fix'), what: t('app.set.attn.earners'),
          why: t('app.set.attn.earners_why', { n: c.inConfig, boxes: joinAnd(exposed.map(r => r.worker)) }),
          label: t('app.set.attn.earners_do'), href: '#set-earner-secrets' });
      } else if (c.total && !unknown.length) {
        fine.push(t('app.es.chip', { n: c.inFile, total: c.total }));
      }
      // An old Docker box has its own row below.
      const unsure = unknown.filter(r => !(boxKind(r) === 'docker' && !r.mode));
      if (unsure.length) {
        rows.push({ key: ['earner-counts'], tone: 'warn', tag: t('app.set.tag.fix'), what: t('app.set.attn.earners_unknown', { n: unsure.length }),
          why: t('app.set.attn.earners_unknown_why', { n: unsure.length, boxes: joinAnd(unsure.map(r => r.worker)) }),
          label: t('app.set.attn.earners_do'), href: '#set-earner-secrets' });
      }
      // Only a Docker box is updated from About. A Desktop updates itself, and a phone never reports this.
      const old = es.filter(r => boxKind(r) === 'docker' && !r.mode);
      if (old.length) {
        rows.push({ key: ['old-workers'], tone: 'unknown', tag: t('app.set.tag.old'), what: t('app.set.attn.old', { n: old.length }),
          why: t('app.set.attn.old_why', { boxes: joinAnd(old.map(r => r.worker)) }),
          label: t('app.es.go_updates'), href: '#set-about' });
      }
    }

    if (Array.isArray(s.env)) say('set-env', t('app.set.idx.env', { n: s.env.length }));

    const up = s.update;
    if (up) {
      const box = up.box || '';
      const latest = up.info.known && up.info.latest ? `v${String(up.info.latest).replace(/^v/, '')}` : '';
      const current = up.info.current_display || up.info.current || '';
      if (latest && (up.info.patch_available || up.info.behind)) {
        const message = up.info.patch_available ? t('app.set.about.patch') : t('app.set.about.behind');
        say('set-about', message, 'warn');
        rows.push({ key: ['update'], tone: 'warn', tag: t('app.set.tag.soon'), what: up.info.patch_available ? t('app.set.attn.update', { box }) : message,
          why: t('app.set.attn.update_why', { box, current, latest }), label: t('app.es.go_updates'), href: '#set-about' });
      } else if (latest && (up.boxes || 1) > 1) {
        // Only the box picked in About was checked, so this is no claim about the others.
        say('set-about', t('app.set.about.each', { box }));
      } else if (latest) {
        say('set-about', t('app.set.about.ok', { box }), 'ok');
        fine.push(t('app.set.fine.update', { box, version: current }));
      } else {
        say('set-about', t('app.set.about.unknown'));
      }
    }

    // A null read failed. A successful update read may have no release to
    // compare against (for example when release checks are disabled).
    const checks = {
      collectors: t('settings.collection.title'), alerts: t('base.alerts'),
      health: t('settings.health.title'), identities: t('settings.identities.title'),
      key: t('settings.key.title'), earners: t('settings.earner_secrets.title'),
      update: t('settings.about.title'), env: t('settings.env.title'), drafts: t('settings.index.import'),
    };
    const parts = Object.keys(checks);
    const failures = parts.filter(p => s[p] === null).map(p => checks[p]);
    return {
      rows,
      fine,
      status,
      done: parts.every(p => s[p] !== undefined),
      failed: failures.length > 0,
      failures,
      releaseUnknown: !!(up && (!up.info.known || !up.info.latest)),
    };
  }

  // "Last collection 12 min ago" from the bell's own reading.
  function settingsAgo(seconds) {
    const sec = Math.max(0, Number(seconds) || 0);
    if (sec < 60) return t('app.set.coll.last_now');
    if (sec < 3600) return t('app.set.coll.last_min', { n: Math.round(sec / 60) });
    return t('app.set.coll.last_hours', { n: Math.round(sec / 3600) });
  }

  // The attention rows as HTML. Pure, so the harness can run it.
  function settingsAttentionHtml(rows) {
    return rows.map(r => {
      const run = r.run ? ` data-action="${escapeHtml(r.run)}"` : (r.open ? ` data-action="openCollectorSection" data-a1="${escapeHtml(r.open)}" data-prevent="1"` : '');
      // A row's href may be a page from the app's root ('/fleet'): CP_URL adds
      // a proxy's prefix (base-path.js). The harness has no CP_URL.
      const href = (globalThis.CP_URL || (p => p))(r.href);
      const action = r.href ? `<a class="btn btn-secondary btn-sm" href="${escapeHtml(href)}"${run}>${escapeHtml(r.label)}</a>` : '';
      return `<div class="attn-row attn-${escapeHtml(r.tone)}" data-poll-key="${pollKey(...r.key)}">
        <span class="attn-tag">${escapeHtml(r.tag)}</span>
        <span class="attn-what">${escapeHtml(r.what)}${r.where ? `<span class="attn-where">${escapeHtml(r.where)}</span>` : ''}</span>
        <span class="attn-why">${escapeHtml(r.why)}</span>
        <span class="attn-actions">${action}</span>
      </div>`;
    }).join('');
  }

  function renderSettingsOverview() {
    const list = document.getElementById('settings-attn-list');
    if (!list) return;
    const o = settingsOverview(_settings);
    renderPollRegion(list, settingsAttentionHtml(o.rows));
    const count = document.getElementById('attn-count');
    if (count) count.textContent = o.rows.length ? String(o.rows.length) : '';
    const block = document.getElementById('set-attention');
    if (block) block.classList.toggle('attention-quiet', !o.rows.length);
    const clear = document.getElementById('settings-attn-clear');
    if (clear) {
      // "Nothing needs your attention" only once every check has answered and
      // none failed. A failed check is said even beside rows: they are not all.
      clear.hidden = !o.done || (!!o.rows.length && !o.failed);
      clear.textContent = o.failed ? t('app.set.attn.partial', { checks: joinAnd(o.failures) })
        : o.releaseUnknown ? t('app.set.about.unknown') : t('app.set.attn.clear');
      clear.classList.toggle('attn-partial', !!o.failed);
    }
    const fine = document.getElementById('settings-attn-fine');
    if (fine) {
      renderPollRegion(fine, o.fine.length
        ? `<b>${escapeHtml(t('app.set.fine.title'))}</b>${o.fine.map(f => `<span>${escapeHtml(f)}</span>`).join('')}`
        : (o.done ? '' : `<span class="loading-line">${escapeHtml(t('settings.loading'))}</span>`));
    }
    const attn = o.rows.length
      ? { text: t('app.set.idx.to_fix', { n: o.rows.length }), tone: 'warn' }
      : !o.done ? { text: '', tone: '' }
        : o.failed ? { text: t('app.set.idx.partial'), tone: 'warn' }
          : o.releaseUnknown ? { text: t('app.set.about.unknown'), tone: '' }
            : { text: t('app.set.idx.nothing'), tone: 'ok' };
    const all = { ...o.status, 'set-attention': attn };
    document.querySelectorAll('[data-idx-status]').forEach(el => {
      const st = all[el.dataset.idxStatus];
      el.textContent = st ? st.text : '';
      el.className = `idx-s${st && st.tone ? ` ${st.tone}` : ''}`;
    });
    document.querySelectorAll('[data-chip]').forEach(el => {
      const st = o.status[el.dataset.chip];
      const tone = st ? ({ ok: 'chip-ok', warn: 'chip-warn', fail: 'chip-fail' }[st.tone] || 'chip-muted') : '';
      renderPollRegion(el, st && st.text ? `<span class="s-chip ${tone}">${escapeHtml(st.text)}</span>` : '');
    });
    const bar = document.getElementById('idx-bar-count');
    if (bar) bar.textContent = attn.text;
    // "Last collection" over the collectors only once one is set up to run.
    const last = document.getElementById('collector-last');
    if (last) {
      const a = _settings.alerts;
      const c = _settings.collectors;
      const anyConfigured = c?.meta.some(col => collectorState(col, c.config) === 'configured');
      last.textContent = a && anyConfigured ? (a.collected ? settingsAgo(a.last_run_age_seconds) : t('app.set.coll.never')) : '';
    }
    return o.done;
  }

  // The index: which section is on screen, and the Sections bar under 1100 px.
  function toggleSettingsIndex(force) {
    const layout = document.getElementById('settings-layout');
    const button = document.querySelector('[data-action="toggleSettingsIndex"]');
    if (!layout) return;
    const open = typeof force === 'boolean' ? force : !layout.classList.contains('idx-open');
    layout.classList.toggle('idx-open', open);
    if (button) button.setAttribute('aria-expanded', String(open));
  }

  function initSettingsIndex() {
    const index = document.getElementById('settings-index');
    if (!index) return;
    if (location.hash === '#set-collection') {
      const scrollInput = new AbortController();
      const finish = align => {
        _finishCollectionAnchor = null;
        scrollInput.abort();
        if (align && location.hash === '#set-collection') {
          document.getElementById('set-collection')?.scrollIntoView({ block: 'start' });
        }
      };
      _finishCollectionAnchor = finish;
      // The initial fragment jump and scroll anchoring also fire scroll events.
      // Give up on the correction when the user starts scrolling.
      const options = { passive: true, signal: scrollInput.signal };
      window.addEventListener('wheel', () => finish(false), options);
      window.addEventListener('touchmove', () => finish(false), options);
      window.addEventListener('keydown', e => {
        if (!e.defaultPrevented && ['ArrowDown', 'ArrowUp', 'PageDown', 'PageUp', 'Home', 'End', ' '].includes(e.key)) finish(false);
      }, options);
      window.addEventListener('pointerdown', e => {
        if (e.button === 1 || e.clientX >= document.documentElement.clientWidth) finish(false);
      }, options);
    }
    // A link chosen from the opened bar closes it again.
    index.addEventListener('click', e => { if (e.target.closest('a')) toggleSettingsIndex(false); });
    document.addEventListener('click', e => {
      const button = e.target.closest('.codebox [data-copy]');
      if (button) copyCode(button);
    });
    // The top bar wraps under 768 px, so the Sections bar sticks under its real height.
    const topbar = document.querySelector('.topbar');
    if (topbar && typeof ResizeObserver === 'function') {
      new ResizeObserver(() => {
        document.documentElement.style.setProperty('--stuck-top', `${topbar.offsetHeight}px`);
      }).observe(topbar);
    }
    if (typeof IntersectionObserver !== 'function') return;
    const links = [...index.querySelectorAll('a[data-idx]')];
    const now = document.getElementById('idx-bar-now');
    const seen = new Map();
    const pick = () => {
      // The highest section still on screen is the one being read.
      const id = links.map(a => a.dataset.idx).find(x => seen.get(x));
      if (!id) return;
      // An empty aria-current reads as false: name the kind of "current".
      links.forEach(a => {
        if (a.dataset.idx === id) a.setAttribute('aria-current', 'location');
        else a.removeAttribute('aria-current');
      });
      const link = links.find(a => a.dataset.idx === id);
      if (now && link) now.textContent = link.querySelector('.idx-l').textContent;
    };
    const watch = new IntersectionObserver(entries => {
      entries.forEach(e => seen.set(e.target.id, e.isIntersecting));
      pick();
    }, { rootMargin: '-120px 0px -55% 0px' });
    links.forEach(a => { const el = document.getElementById(a.dataset.idx); if (el) watch.observe(el); });
  }

  // "Invite a friend" (Settings, About): the plain download page, through the
  // system share sheet where the browser has one, else copied. No code, no
  // reward and no tracking parameter go with it, and nothing is sent anywhere
  // by CashPilotClub. A closed share sheet is the user's answer, not an error.
  const INVITE_URL = 'https://cashpilot.club/download/';

  async function inviteFriend() {
    const data = { title: 'CashPilot Club', text: t('settings.share.invite_message'), url: INVITE_URL };
    if (typeof navigator.share === 'function' && (typeof navigator.canShare !== 'function' || navigator.canShare(data))) {
      try {
        await navigator.share(data);
        return;
      } catch (err) {
        if (err && err.name === 'AbortError') return;
      }
    }
    await copyText(INVITE_URL);
  }

  // A Copy button next to a block of code copies that block. The button carries
  // data-copy, not data-action: the delegated handler does not pass the element.
  async function copyCode(button) {
    const pre = button.closest('.codebox') && button.closest('.codebox').querySelector('pre');
    if (!pre) return;
    try {
      await navigator.clipboard.writeText(pre.textContent);
      const label = button.textContent;
      button.textContent = t('settings.copied');
      setTimeout(() => { button.textContent = label; }, 1500);
    } catch (err) {
      // No clipboard outside a secure context (plain http on a LAN address).
      // Select the whole block, line breaks kept, for a copy by hand.
      const range = document.createRange();
      range.selectNodeContents(pre);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      toast(t('settings.copy_failed'), 'warning');
    }
  }

  // One question at a time, asked next to what it removes. Resolves true on the
  // red button and false on Cancel, Escape, redraw, or another question opening.
  let _closeInlineConfirm = null;
  let _confirmIds = 0;
  function layoutInlineConfirm(anchor) {
    if (_collectorGridObserver) return;
    const grid = anchor.closest('.collectors-grid');
    if (grid) layoutCollectorsGrid(grid);
  }

  function inlineConfirm(anchor, { title, text = '', ok }) {
    const opener = document.activeElement;
    if (_closeInlineConfirm) _closeInlineConfirm(false);
    const at = typeof anchor === 'string' ? document.querySelector(anchor) : anchor;
    if (!at) return askConfirm({ title: text ? title : '', text: text || title, ok, danger: true });
    return new Promise(resolve => {
      const box = document.createElement('div');
      box.className = 'confirm';
      box.setAttribute('role', 'alertdialog');
      // Named by its title and described by its text, so a screen reader
      // reads the question, not only the focused Cancel button.
      const id = `confirm-${++_confirmIds}`;
      box.setAttribute('aria-labelledby', `${id}-t`);
      if (text) box.setAttribute('aria-describedby', `${id}-d`);
      box.innerHTML = `<p class="confirm-t" id="${id}-t">${escapeHtml(title)}</p>${text ? `<p id="${id}-d">${escapeHtml(text)}</p>` : ''}
        <div class="grp"><button type="button" class="btn btn-danger btn-sm" data-confirm="yes">${escapeHtml(ok)}</button>
        <button type="button" class="btn btn-ghost btn-sm" data-confirm="no">${escapeHtml(t('app.cancel'))}</button></div>`;
      // Inside a table the question takes a row of its own.
      let holder = box;
      if (at.tagName === 'TR') {
        holder = document.createElement('tr');
        holder.className = 'row-form';
        const cell = document.createElement('td');
        cell.colSpan = at.children.length || 1;
        cell.appendChild(box);
        holder.appendChild(cell);
      }
      at.insertAdjacentElement('afterend', holder);
      layoutInlineConfirm(at);
      const observer = new MutationObserver(() => {
        if (!holder.isConnected) done(false);
      });
      const done = answer => {
        if (_closeInlineConfirm !== done) return;
        observer.disconnect();
        _closeInlineConfirm = null;
        holder.remove();
        layoutInlineConfirm(at);
        if (!answer && opener && opener.isConnected && typeof opener.focus === 'function') opener.focus();
        resolve(answer);
      };
      _closeInlineConfirm = done;
      observer.observe(document.body, { childList: true, subtree: true });
      box.addEventListener('click', e => {
        const b = e.target.closest('[data-confirm]');
        if (b) done(b.dataset.confirm === 'yes');
      });
      box.addEventListener('keydown', e => { if (e.key === 'Escape') done(false); });
      box.querySelector('[data-confirm="no"]').focus();
    });
  }

  let _settingsEnvReads = 0;

  async function loadSettings() {
    populateCurrencyDropdown();
    // Independent of /api/config on purpose: a failed config load must not
    // leave the update card stuck on "Loading..." — it has its own error path.
    loadUpdateCard();
    // Same for the device ids: they do not need the config, and loadIdentities
    // writes its own error into its panel.
    loadIdentities();
    loadEncryptionKey();
    loadEarnerSecrets();
    loadCollectorAlerts();
    const envRead = ++_settingsEnvReads;
    const collectorsRead = ++_collectorReads;
    try {
      const [config, envInfo, collectorsMeta] = await Promise.all([
        api('/api/config'),
        api('/api/env-info').catch(() => null),
        api('/api/collectors/meta').catch(() => null),
      ]);
      if (envRead === _settingsEnvReads) renderEnvVars(envInfo, config);
      if (collectorsRead === _collectorReads) drawCollectors(collectorsMeta, config);
    } catch (err) {
      // A config failure blocks both panels. Keep any newer collectors or env refresh.
      const staleEnv = envRead !== _settingsEnvReads;
      const staleCollectors = collectorsRead !== _collectorReads;
      if (!staleEnv && !staleCollectors) {
        _pendingCollector = null;
        settingsPanelsFailed(err);
        settingsNote('collectors', null);
        settingsNote('env', null);
      } else {
        if (!staleCollectors) {
          _pendingCollector = null;
          const col = document.getElementById('collectors-container');
          if (col) col.innerHTML = `<p class="text-fail">${escapeHtml(settingsLoadFailureMessage(err))}</p>`;
          settingsNote('collectors', null);
        }
        if (!staleEnv) {
          const env = document.getElementById('env-vars-container');
          if (env) env.innerHTML = `<p class="text-fail">${escapeHtml(settingsLoadFailureMessage(err))}</p>`;
          const store = document.getElementById('env-store');
          if (store) store.hidden = true;
          settingsNote('env', null);
        }
      }
    }
  }

  // --- Notifications (app/notify_prefs.py) ------------------------------------
  //
  // What interrupts the household: the bell number and the pushes, and quiet
  // hours. The kinds come from the server (GET /api/notifications), so a new
  // kind there shows here with no change in this file. A preset only ticks the
  // boxes; nothing changes until Save.

  let _notifyGroups = [];
  let _notifyDays = [];

  const NOTIFY_PRESETS = {
    everything: () => true,
    money: g => g.family === 'money',
    problems: g => g.family === 'problems',
    nothing: () => false,
  };

  function notifyPresetOf(kinds) {
    return Object.keys(NOTIFY_PRESETS).find(name => _notifyGroups.every(g => {
      const on = NOTIFY_PRESETS[name](g);
      const k = kinds[g.id] || {};
      return k.push === on && (!g.bell || k.badge === on);
    })) || '';
  }

  function notifyKindsFromForm() {
    const kinds = {};
    for (const g of _notifyGroups) {
      const push = document.getElementById(`notify-push-${g.id}`);
      const badge = document.getElementById(`notify-badge-${g.id}`);
      kinds[g.id] = { push: !!(push && push.checked) };
      if (g.bell) kinds[g.id].badge = !!(badge && badge.checked);
    }
    return kinds;
  }

  function notifyShowPreset() {
    const name = notifyPresetOf(notifyKindsFromForm());
    document.querySelectorAll('input[name="notify-preset"]').forEach(r => { r.checked = r.value === name; });
    const custom = document.getElementById('notify-custom');
    if (custom) custom.hidden = !!name;
  }

  function notifyMarkUnsaved() {
    const status = document.getElementById('notify-save-status');
    if (status) status.textContent = t('settings.notify.unsaved');
  }

  function notifyChanged() {
    notifyShowPreset();
    notifyMarkUnsaved();
  }

  function notifyPreset(name) {
    const on = NOTIFY_PRESETS[name];
    if (!on) return;
    for (const g of _notifyGroups) {
      const push = document.getElementById(`notify-push-${g.id}`);
      const badge = document.getElementById(`notify-badge-${g.id}`);
      if (push) push.checked = on(g);
      if (badge) badge.checked = on(g);
    }
    notifyChanged();
  }

  function notifyDay(day) {
    const n = Number(day);
    _notifyDays = _notifyDays.includes(n) ? _notifyDays.filter(d => d !== n) : [..._notifyDays, n].sort();
    const chip = document.querySelector(`.nt-day[data-a1="${n}"]`);
    if (chip) chip.setAttribute('aria-pressed', String(_notifyDays.includes(n)));
    notifyMarkUnsaved();
  }

  function notifyMutedHtml(muted) {
    if (!muted.length) return `<p class="nt-hint">${t('settings.notify.muted_none')}</p>`;
    return `<ul class="nt-mutes">${muted.map(m => `<li><b>${escapeHtml(m.name)}</b><span>${escapeHtml(m.title)}</span><button type="button" class="btn btn-ghost btn-sm" data-action="notifyUnmute" data-a1="${escapeHtml(m.slug)}" data-a2="${escapeHtml(m.rule)}">${t('app.obl.unmute')}</button></li>`).join('')}</ul>`;
  }

  async function loadNotifyMuted() {
    const box = document.getElementById('notify-muted');
    if (!box) return;
    try {
      const data = await api('/api/obligations');
      box.innerHTML = notifyMutedHtml(data.muted || []);
    } catch (err) {
      box.innerHTML = `<p class="nt-hint">${t('app.obl.check_failed')}</p>`;
    }
  }

  async function notifyUnmute(slug, rule) {
    try {
      await api(`/api/obligations/${encodeURIComponent(slug)}/${encodeURIComponent(rule)}`, { method: 'POST', body: { action: 'unmute' } });
      toast(t('app.obl.unmuted'), 'success');
    } catch (err) {
      toast(err.message, 'error');
    }
    await loadNotifyMuted();
  }

  function renderNotifications(view) {
    const box = document.getElementById('notify-container');
    if (!box) return;
    const { settings, groups, channels } = view;
    _notifyGroups = groups || [];
    const q = settings.quiet;
    _notifyDays = [...q.days];
    const presets = [
      ['everything', t('settings.notify.preset.everything'), t('settings.notify.preset.everything_desc')],
      ['money', t('settings.notify.preset.money'), t('settings.notify.preset.money_desc')],
      ['problems', t('settings.notify.preset.problems'), t('settings.notify.preset.problems_desc')],
      ['nothing', t('settings.notify.preset.nothing'), t('settings.notify.preset.nothing_desc')],
    ].map(([id, name, desc]) => `<label class="nt-preset"><input type="radio" name="notify-preset" value="${id}" data-action="notifyPreset" data-a1="${id}"><span class="nt-preset-name">${name}</span><span class="nt-preset-desc">${desc}</span></label>`).join('');
    const kinds = _notifyGroups.map(g => {
      const k = settings.kinds[g.id] || {};
      const label = escapeHtml(g.label);
      const badge = g.bell
        ? `<input type="checkbox" id="notify-badge-${escapeHtml(g.id)}" data-action="notifyChanged" aria-label="${t('settings.notify.badge_for', { kind: label })}"${k.badge ? ' checked' : ''}>`
        : `<span class="nt-na">${t('settings.notify.dashboard')}</span>`;
      return `<div class="nt-kind" role="row"><span role="cell"><span class="nt-kind-title">${label}</span><span class="nt-kind-ex">${escapeHtml(g.example)}</span></span><span class="nt-cell" role="cell">${badge}</span><span class="nt-cell" role="cell"><input type="checkbox" id="notify-push-${escapeHtml(g.id)}" data-action="notifyChanged" aria-label="${t('settings.notify.push_for', { kind: label })}"${k.push ? ' checked' : ''}></span></div>`;
    }).join('');
    // Monday first, as Python's weekday() counts. The names come from the browser.
    const dayNames = [...Array(7)].map((_, i) => new Date(Date.UTC(2024, 0, 1 + i)).toLocaleDateString(undefined, { weekday: 'short', timeZone: 'UTC' }));
    const days = dayNames.map((name, i) => `<button type="button" class="nt-day" data-action="notifyDay" data-a1="${i}" aria-pressed="${q.days.includes(i)}">${escapeHtml(name)}</button>`).join('');
    const let_ = [
      ['alerts', t('settings.notify.let.alerts')],
      ['urgent', t('settings.notify.let.urgent')],
      ['none', t('settings.notify.let.none')],
    ].map(([id, text]) => `<label class="nt-radio"><input type="radio" name="notify-let" value="${id}" data-action="notifyMarkUnsaved"${q.let_through === id ? ' checked' : ''}><span>${text}</span></label>`).join('');
    const where = (channels || []).length
      ? t('settings.notify.channels', { list: channels.map(escapeHtml).join(', ') })
      : t('settings.notify.no_channel');
    box.innerHTML = `
      <fieldset class="nt-group">
        <legend class="nt-legend">${t('settings.notify.start_from')}</legend>
        <div class="nt-presets">${presets}</div>
        <p class="nt-hint"><span class="nt-pill" id="notify-custom" hidden>${t('settings.notify.custom')}</span> ${t('settings.notify.preset_hint')}</p>
      </fieldset>
      <fieldset class="nt-group">
        <legend class="nt-legend">${t('settings.notify.what')}</legend>
        <div class="nt-kinds" role="table" aria-label="${t('settings.notify.what')}">
          <div class="nt-kinds-head" role="row"><span role="columnheader">${t('settings.notify.col_kind')}</span><span role="columnheader">${t('settings.notify.col_badge')}</span><span role="columnheader">${t('settings.notify.col_push')}</span></div>
          ${kinds}
        </div>
        <p class="nt-hint">${where} <a href="https://geiserx.github.io/CashPilot/configuration/#notifications" target="_blank" rel="noopener noreferrer">${t('settings.notify.channels_how')}</a></p>
      </fieldset>
      <fieldset class="nt-group">
        <legend class="nt-legend">${t('settings.notify.quiet')}</legend>
        <div class="nt-row">
          <input type="checkbox" role="switch" class="nt-switch" id="notify-quiet-on" data-action="notifyMarkUnsaved"${q.on ? ' checked' : ''}>
          <label for="notify-quiet-on">${t('settings.notify.quiet_on')}</label>
          <span class="nt-nowrap">${t('settings.notify.quiet_from')} <input type="time" class="form-input nt-time" id="notify-quiet-from" value="${escapeHtml(q.from)}" aria-label="${t('settings.notify.quiet_start')}"></span>
          <span class="nt-nowrap">${t('settings.notify.quiet_to')} <input type="time" class="form-input nt-time" id="notify-quiet-to" value="${escapeHtml(q.to)}" aria-label="${t('settings.notify.quiet_end')}"></span>
        </div>
        <div class="nt-row"><span class="nt-days" role="group" aria-label="${t('settings.notify.quiet_days')}">${days}</span></div>
        <p class="nt-hint">${t('settings.notify.quiet_hint', { tz: escapeHtml(view.timezone || 'UTC') })} ${view.quiet_now ? t('settings.notify.quiet_now') : t('settings.notify.quiet_not_now')}</p>
        <p class="nt-sub">${t('settings.notify.let')}</p>
        ${let_}
        <p class="nt-hint">${t('settings.notify.urgent_means')}</p>
      </fieldset>
      <fieldset class="nt-group">
        <legend class="nt-legend">${t('settings.notify.muted')}</legend>
        <p class="nt-hint">${t('settings.notify.muted_desc')}</p>
        <div id="notify-muted"><p class="loading-line">${t('settings.loading')}</p></div>
      </fieldset>`;
    box.querySelectorAll('input[type="time"]').forEach(el => el.addEventListener('change', notifyMarkUnsaved));
    notifyShowPreset();
    loadNotifyMuted();
  }

  async function loadNotifications() {
    const box = document.getElementById('notify-container');
    if (!box) return;
    try {
      renderNotifications(await api('/api/notifications'));
    } catch (err) {
      box.innerHTML = `<p class="nt-hint">${t('settings.notify.load_failed', { error: escapeHtml(err.message) })}</p>`;
    }
  }

  async function saveNotifications() {
    const status = document.getElementById('notify-save-status');
    if (!_notifyGroups.length) return;
    const let_ = document.querySelector('input[name="notify-let"]:checked');
    const body = {
      version: 1,
      kinds: notifyKindsFromForm(),
      quiet: {
        on: document.getElementById('notify-quiet-on').checked,
        from: document.getElementById('notify-quiet-from').value,
        to: document.getElementById('notify-quiet-to').value,
        days: _notifyDays,
        let_through: let_ ? let_.value : 'alerts',
      },
    };
    // The reply redraws the form, so no edit may start while the save runs.
    const box = document.getElementById('notify-container');
    const saveBtn = document.querySelector('[data-action="saveNotifications"]');
    if (box) box.inert = true;
    if (saveBtn) saveBtn.disabled = true;
    try {
      const view = await api('/api/notifications', { method: 'PUT', body });
      renderNotifications(view);
      // The browser's clock, beside a schedule in the server's zone: name it.
      if (status) status.textContent = t('settings.notify.saved', { time: new Date().toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit', timeZoneName: 'short' }) });
    } catch (err) {
      if (status) {
        status.textContent = t('settings.notify.save_failed', { error: err.message });
        // The session ended. Signing in on this page would reload it and drop
        // the draft, so the sign-in opens in a new tab and Save here retries.
        if (err.status === 401) {
          const link = document.createElement('a');
          link.href = `${globalThis.CP_BASE || ''}/login`;
          link.target = '_blank';
          link.rel = 'noopener';
          link.textContent = t('settings.notify.sign_in_again');
          status.append(' ', link);
        }
      }
    } finally {
      if (box) box.inert = false;
      if (saveBtn) saveBtn.disabled = false;
    }
  }

  // --- Device ids (issue #740) ----------------------------------------------

  // The ledger's rows as HTML. Pure, so the harness can run it: every value
  // arrives masked, and the full one only ever comes from the reveal route.
  function identityRowsHtml(rows) {
    // How long an unconfirmed deploy or restore holds its id: database.PENDING_IDENTITY_SECONDS.
    const PENDING_IDENTITY_HOURS = 6;
    if (!Array.isArray(rows) || !rows.length) {
      return `<p class="muted">${t('app.ids.empty')}</p>`;
    }
    const body = rows.map(r => {
      const where = [r.worker, r.copy].filter(Boolean).join(', ');
      const backup = r.kind === 'backup';
      const state = backup
        ? (r.source === 'restore' ? t('app.ids.restored_here') : r.source === 'pending' ? t('app.ids.restore_sent') : t('app.ids.downloaded'))
        : (r.kind === 'manual' ? t('app.ids.entered') : (r.status === 'active' ? t('app.ids.in_use') : t('app.ids.removed')));
      // The ledger's times are UTC, "YYYY-MM-DD HH:MM:SS"; minutes are enough here.
      const when = stamp => (stamp ? t('app.ids.utc', { time: escapeHtml(String(stamp).slice(0, 16)) }) : t('app.place.status_unknown'));
      const seen = `<span class="sub">${t('app.ids.seen', { first: when(r.first_seen), last: when(r.last_seen) })}</span>`;
      const reported = r.source === 'node'
        ? `<span class="sub">${t('app.ids.by_node')}</span>`
        : (backup ? `<span class="sub">${t('app.ids.backup')}</span>` : '');
      const id = escapeHtml(String(r.id));
      const buttons = r.readable
        ? `<button class="btn btn-ghost btn-sm" data-action="revealIdentity" data-a1="${id}">${t('app.ids.show')}</button>
           <button class="btn btn-ghost btn-sm" data-action="copyIdentity" data-a1="${id}">${t('app.ref.copy')}</button>`
        : `<span class="muted">${t('app.ids.unreadable')}</span> `;
      // An unconfirmed deploy's hold only once the server says its deploy can
      // no longer land (r.forgettable): before that the box may still start it.
      const held = r.pending && r.status !== 'retired';
      const forget = r.forgettable
        ? `<button class="btn btn-ghost btn-sm" data-action="forgetIdentity" data-a1="${id}"${held ? ' data-a2="pending"' : ''}>${t('app.attn.forget')}</button>` : '';
      // An id a deploy set that the box runs now: the server decides (r.changeable).
      const change = r.changeable
        ? `<button class="btn btn-ghost btn-sm" data-action="openIdentityChange" data-a1="${id}">${t('app.ids.change')}</button>` : '';
      const unconfirmed = held && !r.forgettable
        ? `<span class="sub">${t('app.ids.unconfirmed_deploy', { hours: PENDING_IDENTITY_HOURS })}</span>`
        : (backup && r.source === 'pending' && !r.forgettable
          ? `<span class="sub">${t('app.ids.unconfirmed_restore', { hours: PENDING_IDENTITY_HOURS })}</span>` : '');
      return `
        <tr class="identity-row" data-identity="${id}">
          <td><span class="name">${escapeHtml(r.service)}</span> <span class="muted">${escapeHtml(r.label)}</span>
            ${seen}${reported}${unconfirmed}</td>
          <td><code class="identity-value" id="identity-value-${id}">${escapeHtml(r.masked)}</code></td>
          <td class="inl" data-label="${escapeHtml(t('app.ids.col.box'))}">${escapeHtml(where)}</td>
          <td class="inl" data-label="${escapeHtml(t('app.ids.col.state'))}">${escapeHtml(state)}</td>
          <td class="c-act">${buttons}${change}${forget}</td>
        </tr>${r.changeable ? `
        <tr class="row-form identity-change-row"><td colspan="5"><div class="rf identity-change" id="identity-change-${id}"></div></td></tr>` : ''}`;
    }).join('');
    return `<table class="s-table stack"><thead><tr><th>${t('app.ids.col.service')}</th><th>${t('app.ids.col.id')}</th>
      <th>${t('app.ids.col.box')}</th><th>${t('app.ids.col.state')}</th>
      <th class="c-act"><span class="sr-only">${t('app.ids.col.actions')}</span></th></tr></thead><tbody>${body}</tbody></table>`;
  }

  // The Change form of one row. Pure, so the harness can run it. Its input and
  // its pick box carry the deploy form's data attributes, so "Use one this
  // service had before" and its Use buttons fill it as they fill the deploy form.
  function identityChangeHtml(r) {
    const id = escapeHtml(String(r.id));
    const slug = escapeHtml(r.slug);
    const key = escapeHtml(r.key);
    return `
      <label class="form-label" for="identity-change-value-${id}">${t('app.ids.new_label', { label: escapeHtml(r.label) })}</label>
      <button type="button" class="btn btn-link btn-sm" data-action="pickPreviousIdentity" data-a1="${slug}" data-a2="${key}" data-a3="${escapeHtml(String(r.worker_id))}">${t('app.dep.pick_identity')}</button>
      <input type="text" class="form-input" id="identity-change-value-${id}" data-slug="${slug}" data-key="${key}"
        maxlength="256" autocomplete="off" spellcheck="false">
      <div class="identity-pick" data-pick-slug="${slug}" data-pick-key="${key}"></div>
      <p class="form-hint">${t('app.ids.change_hint', { service: escapeHtml(r.service), box: escapeHtml(r.worker) })}</p>
      <div class="credential-health-actions">
        <button type="button" class="btn btn-primary btn-sm" data-action="changeIdentity" data-a1="${id}">${t('app.ids.change')}</button>
        <button type="button" class="btn btn-ghost btn-sm" data-action="closeIdentityChange">${t('app.cancel')}</button>
      </div>`;
  }

  // The form for an id CashPilot did not deploy with. Pure, so the harness can
  // run it: service and box names come from the catalog and the fleet, as text.
  function identityFieldOptions(svc) {
    const env = ((svc && svc.docker && svc.docker.env) || []).filter(isIdentityField);
    return env.map(e => `<option value="${escapeHtml(e.key)}">${escapeHtml(e.label || e.key)}</option>`).join('');
  }

  function identityFormHtml(services, workers) {
    const svcs = (Array.isArray(services) ? services : []).filter(s => s && s.slug)
      .sort((a, b) => String(a.name || a.slug).localeCompare(String(b.name || b.slug)));
    const boxes = (Array.isArray(workers) ? workers : []).filter(w => w && w.id !== undefined);
    if (!svcs.length || !boxes.length) {
      return `<p class="form-hint">${t('app.ids.add_first')}</p>`;
    }
    const svcOptions = svcs.map(s =>
      `<option value="${escapeHtml(s.slug)}">${escapeHtml(s.name || s.slug)}</option>`).join('');
    const boxOptions = boxes.map(w =>
      `<option value="${escapeHtml(String(w.id))}">${escapeHtml(w.name || t('app.dep.worker_id', { id: w.id }))}</option>`).join('');
    return `
      <p class="form-hint">${t('app.ids.add_hint')}</p>
      <label class="form-label" for="identity-add-service">${t('app.ids.service')}</label>
      <select class="form-input" id="identity-add-service">${svcOptions}</select>
      <label class="form-label" for="identity-add-worker">${t('app.ids.box')}</label>
      <select class="form-input" id="identity-add-worker">${boxOptions}</select>
      <label class="form-label" for="identity-add-copy">${t('app.ids.copy')}</label>
      <input type="number" class="form-input" id="identity-add-copy" min="1" max="32" value="1">
      <label class="form-label" for="identity-add-label">${t('app.ids.field')}</label>
      <input type="text" class="form-input" id="identity-add-label" list="identity-add-fields" maxlength="64"
        autocomplete="off" placeholder="${t('app.ids.field_placeholder')}">
      <datalist id="identity-add-fields">${identityFieldOptions(svcs[0])}</datalist>
      <label class="form-label" for="identity-add-value">${t('app.ids.id')}</label>
      <input type="text" class="form-input" id="identity-add-value" maxlength="256" autocomplete="off" spellcheck="false">
      <div class="credential-health-actions">
        <button type="button" class="btn btn-primary btn-sm" data-action="addIdentity">${t('app.save')}</button>
        <button type="button" class="btn btn-ghost btn-sm" data-action="closeIdentityForm">${t('app.cancel')}</button>
      </div>`;
  }

  // The rows last listed, by id, for the Change form, and the row whose Change form is open.
  let _identityRows = {};
  let _identityChangeOpen = null;
  // Each read is numbered when it is sent; only the newest one draws or notes.
  let _identityReads = 0;

  async function loadIdentities() {
    const body = document.getElementById('identities-container');
    if (!body) return;
    const read = ++_identityReads;
    try {
      const rows = await api('/api/identities');
      if (read !== _identityReads) return;
      // The list is drawn again when a change, a save or a forget ends: a Change
      // form opened meanwhile, and what the owner typed in it, stay.
      const open = _identityChangeOpen;
      const input = open === null ? null : document.getElementById(`identity-change-value-${open}`);
      const typed = input ? input.value : '';
      _identityRows = Object.fromEntries((Array.isArray(rows) ? rows : []).map(r => [String(r.id), r]));
      body.innerHTML = identityRowsHtml(rows);
      settingsNote('identities', Array.isArray(rows) ? rows : []);
      _identityChangeOpen = null;
      if (open !== null && _identityRows[open] && _identityRows[open].changeable) openIdentityChange(open, typed);
    } catch (err) {
      // A newer read has answered or will: this failure says nothing about it.
      if (read !== _identityReads) return;
      // A list already drawn stays, with any Change form open on it.
      if (Object.keys(_identityRows).length) {
        toast(t('app.ids.reload_failed', { error: err.message }), 'error');
        // The rows shown are the last good read: the overview must not count them as checked now.
        settingsNote('identities', null);
        return;
      }
      body.innerHTML = `<p class="text-fail">${t('app.ids.load_failed', { error: escapeHtml(err.message) })}</p>`;
      settingsNote('identities', null);
    }
  }

  async function openIdentityForm() {
    const box = document.getElementById('identity-add');
    if (!box) return;
    let services;
    let workers;
    try {
      [services, workers] = await Promise.all([api('/api/services/available'), api('/api/workers')]);
    } catch (err) {
      toast(t('app.ids.form_failed', { error: err.message }), 'error');
      return;
    }
    box.innerHTML = identityFormHtml(services, workers);
    const select = document.getElementById('identity-add-service');
    const list = document.getElementById('identity-add-fields');
    if (select && list) {
      select.addEventListener('change', () => {
        list.innerHTML = identityFieldOptions((services || []).find(s => s.slug === select.value));
      });
    }
  }

  function closeIdentityForm() {
    const box = document.getElementById('identity-add');
    if (box) box.innerHTML = '';
  }

  async function addIdentity() {
    // The form this save came from: a Cancel and a new form while it saves must
    // keep the new one and what the owner is typing in it.
    const field = document.getElementById('identity-add-value');
    const val = id => { const el = document.getElementById(id); return el ? el.value.trim() : ''; };
    const body = {
      slug: val('identity-add-service'),
      worker_id: Number(val('identity-add-worker')),
      copy: Number(val('identity-add-copy') || 1),
      label: val('identity-add-label'),
      value: val('identity-add-value'),
    };
    try {
      await api('/api/identities', { method: 'POST', body });
      toast(t('app.ids.saved'), 'success');
      if (field && field.isConnected) closeIdentityForm();
      loadIdentities();
    } catch (err) {
      toast(t('app.ids.save_failed', { error: err.message }), 'error');
    }
  }

  // One Change form at a time: "Use" fills every input of its service and field.
  function closeIdentityChange() {
    document.querySelectorAll('.identity-change').forEach(el => { el.innerHTML = ''; });
    _identityChangeOpen = null;
  }

  function openIdentityChange(id, typed = '') {
    const row = _identityRows[String(id)];
    const box = document.getElementById(`identity-change-${id}`);
    if (!row || !box) return;
    closeIdentityChange();
    box.innerHTML = identityChangeHtml(row);
    _identityChangeOpen = String(id);
    const input = document.getElementById(`identity-change-value-${id}`);
    if (input) {
      input.value = typed;
      input.focus();
    }
  }

  // A redeploy of that one service on that one box. The server checks the value
  // and asks first when another box runs it (api() shows that question).
  async function changeIdentity(id) {
    const row = _identityRows[String(id)];
    const input = document.getElementById(`identity-change-value-${id}`);
    const value = input ? input.value.trim() : '';
    if (!row || !value) { toast(t('app.ids.type_first'), 'warning'); return; }
    if (!await askConfirm({ text: t('app.ids.change_confirm', { label: row.label, service: row.service, box: row.worker }), danger: true })) return;
    try {
      const res = await api(`/api/identities/${encodeURIComponent(id)}/change`, { method: 'POST', body: { value, replace_existing: true } });
      // The notes a redeploy shows: what it kept, a proxied copy left on its old
      // id, and a device the provider still needs linked, or it earns for nobody.
      const kept = res && res.kept_from_previous_deployment;
      if (Array.isArray(kept) && kept.length) toast(t('app.ids.change_notes', { service: row.service, notes: kept.join('; ') }), 'warning');
      const link = res && res.device_link;
      if (link && link.id && !link.registered) toast(t('app.redeploy.link_device', { slug: row.service, id: link.id, steps: link.steps || '' }), 'warning');
      toast(t('app.ids.changed', { service: row.service, box: row.worker, label: row.label }), 'success');
      // This row's form is done; another one opened meanwhile stays open.
      if (_identityChangeOpen === String(id)) closeIdentityChange();
      loadIdentities();
    } catch (err) {
      toast(t('app.ids.change_failed', { error: err.message }), 'error');
    }
  }

  // Every id in full, as a file. The server asks for the password first (api()
  // shows the prompt) and writes the download to the audit log before it answers.
  async function exportIdentities() {
    let data;
    try {
      data = await api('/api/identities/export', { method: 'POST', body: {} });
    } catch (err) {
      toast(t('app.ids.export_failed', { error: err.message }), 'error');
      return;
    }
    const name = `cashpilot-device-ids-${new Date().toISOString().slice(0, 10)}.json`;
    const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' }));
    const a = document.createElement('a');
    a.href = url;
    a.download = name;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    toast(t('app.ids.exported', { name }), 'success');
  }

  // --- Credential encryption key (docs/encryption-key.md) --------------------

  // What the status says, as HTML. Pure, so a test can run it: the status never
  // carries the key, only where it comes from.
  function encryptionKeyStatusHtml(st) {
    if (!st || typeof st !== 'object') return '';
    const lines = [];
    if (st.source === 'file' && st.file_inside) {
      lines.push(t('app.key.status.data', { path: st.file || '' }));
    } else if (st.source === 'file') {
      lines.push(t('app.key.status.file', { path: st.file || '' }));
    } else if (st.source === 'env') {
      lines.push(t('app.key.status.env'));
    } else {
      lines.push(t('app.key.status.data', { path: st.data_file || '' }));
      if (st.env_same) lines.push(t('app.key.env_same'));
    }
    if (st.source === 'file' && !st.file_inside && st.data_copy === 'same') lines.push(t('app.key.copy_same', { path: st.data_file || '' }));
    if (st.source !== 'data' && st.data_copy === 'different') lines.push(t('app.key.copy_different', { path: st.data_file || '' }));
    if (st.outside) lines.push(t('app.key.outside'));
    return lines.map(line => `<p>${escapeHtml(line)}</p>`).join('');
  }

  async function loadEncryptionKey() {
    const box = document.getElementById('key-status');
    const actions = document.getElementById('key-actions');
    const move = document.getElementById('key-move');
    if (!box || !actions) return;
    let st;
    try {
      st = await api('/api/settings/encryption-key');
    } catch (err) {
      box.className = 'callout callout-fail';
      box.innerHTML = `<p>${escapeHtml(t('app.key.load_failed', { error: err.message }))}</p>`;
      settingsNote('key', null);
      return;
    }
    box.className = `callout ${st.outside ? 'callout-ok' : 'callout-warn'}`;
    box.innerHTML = encryptionKeyStatusHtml(st);
    const buttons = [];
    if (st.removable) {
      buttons.push(`<button type="button" class="btn btn-primary btn-sm" data-action="removeEncryptionKeyCopy">${escapeHtml(t('app.key.remove_copy'))}</button>`);
    }
    if (!st.outside && !st.removable) {
      const open = move && !move.hidden;
      buttons.push(`<button type="button" class="btn btn-secondary btn-sm" data-action="toggleEncryptionKeyMove" aria-controls="key-move" aria-expanded="${open}">${escapeHtml(t('app.key.move'))}</button>`);
    }
    actions.innerHTML = buttons.join('');
    if (move && st.outside) move.hidden = true;
    _keyDataFile = st.data_file || '';
    settingsNote('key', st);
  }

  // The data folder's key file, for the question that deletes it.
  let _keyDataFile = '';

  function toggleEncryptionKeyMove() {
    const move = document.getElementById('key-move');
    if (move) move.hidden = !move.hidden;
    const button = document.querySelector('[data-action="toggleEncryptionKeyMove"]');
    if (move && button) button.setAttribute('aria-expanded', String(!move.hidden));
  }

  // From the attention block: the steps open, whatever state they were in.
  function openEncryptionKeyMove() {
    const move = document.getElementById('key-move');
    if (move && move.hidden) toggleEncryptionKeyMove();
  }

  // The server asks for the password first (api() shows the prompt) and writes
  // the reveal to the audit log before it answers. The key stays on screen
  // until Hide, a reload or leaving the page; nothing keeps it.
  async function revealEncryptionKey() {
    let res;
    try {
      res = await api('/api/settings/encryption-key/reveal', { method: 'POST', body: {} });
    } catch (err) {
      toast(t('app.key.reveal_failed', { error: err.message }), 'error');
      return;
    }
    const input = document.getElementById('key-value');
    const box = document.getElementById('key-revealed');
    if (!input || !box || !res || !res.key) return;
    input.value = res.key;
    box.hidden = false;
    input.focus();
    input.select();
  }

  async function copyEncryptionKey() {
    const input = document.getElementById('key-value');
    if (!input || !input.value) return;
    try {
      await navigator.clipboard.writeText(input.value);
      toast(t('app.key.copied'), 'success');
    } catch (err) {
      input.select();
      toast(t('app.key.copy_failed'), 'warning');
    }
  }

  function hideEncryptionKey() {
    const input = document.getElementById('key-value');
    const box = document.getElementById('key-revealed');
    if (input) input.value = '';
    if (box) box.hidden = true;
  }

  async function removeEncryptionKeyCopy() {
    const asked = await inlineConfirm('#key-actions', {
      title: t('app.key.remove_title', { path: _keyDataFile || '.fernet_key' }),
      text: t('app.key.remove_text'),
      ok: t('app.key.remove_copy'),
    });
    if (!asked) return;
    try {
      await api('/api/settings/encryption-key/remove-data-copy', { method: 'POST', body: {} });
    } catch (err) {
      toast(t('app.key.remove_failed', { error: err.message }), 'error');
      return;
    }
    hideEncryptionKey();
    toast(t('app.key.removed'), 'success');
    loadEncryptionKey();
  }

  // The fleet's totals: earners whose passwords sit in a file, and those still
  // in container settings. A box that reports no counts adds to neither.
  function earnerCounts(rows) {
    let inFile = 0;
    let inConfig = 0;
    let unreported = 0;
    for (const row of rows || []) {
      // A phone runs no containers: it has no passwords to count and nothing left unreported.
      if (row.kind === 'android') continue;
      if (row.in_file == null || row.in_config == null) { unreported += 1; continue; }
      inFile += Number(row.in_file) || 0;
      inConfig += Number(row.in_config) || 0;
    }
    return { inFile, inConfig, total: inFile + inConfig, unreported };
  }

  // The boxes whose steps are open, by worker id: a reload keeps them open.
  const _earnerStepsOpen = new Set();
  // The one-click switch to file mode, by worker id: {busy}, {done} or {error}.
  const _earnerSwitch = {};

  // The steps for one box, ticked from what it reports: steps 1 and 2 once its
  // mode is "file", step 3 once nothing is left in its container settings.
  function earnerStepsHtml(row) {
    const box = escapeHtml(row.worker || '');
    const left = Number(row.in_config) || 0;
    const counted = row.in_file != null && row.in_config != null;
    const fileOn = row.mode === 'file';
    const allDone = fileOn && row.in_config === 0;
    const done = `<span class="st-done">${escapeHtml(t('app.es.done'))}</span>`;
    const code = text => `<div class="codebox"><pre>${escapeHtml(text)}</pre><button type="button" class="btn btn-ghost btn-sm" data-copy>${escapeHtml(t('settings.copy'))}</button></div>`;
    const step1 = fileOn
      ? `<li class="done"><span class="st-t">${t('app.es.step1', { box })} ${done}</span></li>`
      : `<li><span class="st-t">${t('app.es.step1', { box })}</span>${code('CASHPILOT_EARNER_SECRETS=file')}
          <details class="mini-disc"><summary>${escapeHtml(t('settings.earner_secrets.compose'))}</summary>
          ${code('services:\n  cashpilot-worker:\n    environment:\n      - CASHPILOT_EARNER_SECRETS=file')}</details></li>`;
    const step2 = fileOn
      ? `<li class="done"><span class="st-t">${escapeHtml(t('settings.earner_secrets.step2'))} ${done}</span></li>`
      : `<li><span class="st-t">${escapeHtml(t('settings.earner_secrets.step2'))}</span>${code('docker compose up -d cashpilot-worker')}</li>`;
    const step3 = allDone
      ? `<li class="done"><span class="st-t">${t('app.es.step3', { box })} ${done}</span></li>`
      : `<li><span class="st-t">${fileOn && counted ? t('app.es.step3_left', { box, n: left }) : t('app.es.step3', { box })}</span>${escapeHtml(t('app.es.step3_text'))}
          <div class="s-foot"><a class="btn btn-secondary btn-sm" href="${globalThis.CP_BASE || ''}/">${escapeHtml(t('app.es.open_dashboard'))}</a></div></li>`;
    const head = !counted ? '' : (fileOn ? t('app.es.left', { n: left }) : t('app.es.to_redeploy', { n: left }));
    return `<div class="steps-head"><h3>${t('app.es.steps_title', { box })}</h3><span class="status-line">${escapeHtml(head)}</span></div>
      <ol class="steps">${step1}${step2}${step3}</ol>
      <p class="undo">${t('settings.earner_secrets.undo_html')}</p>`;
  }

  // The meter, its legend and one row per box. Pure, so a test can run it.
  function earnerSecretsHtml(rows) {
    if (!Array.isArray(rows) || !rows.length) return `<p class="muted">${escapeHtml(t('app.earner_secrets.no_workers'))}</p>`;
    const c = earnerCounts(rows);
    const pct = n => (c.total ? Math.round((n / c.total) * 1000) / 10 : 0);
    const meter = c.total ? `
      <div class="meter-top"><div class="meter-fig"${c.inConfig ? '' : ' style="color:var(--success)"'}>${c.inFile} <small>${escapeHtml(t('app.es.meter_of', { total: c.total }))}</small></div></div>
      <div class="earner-meter" role="img" aria-label="${escapeHtml(t('app.es.meter_aria', { file: c.inFile, config: c.inConfig }))}"><span class="m-file" style="width:${pct(c.inFile)}%"></span><span class="m-env" style="width:${pct(c.inConfig)}%"></span></div>
      <div class="legend"><span><i class="m-file"></i>${escapeHtml(t('app.es.legend_file', { n: c.inFile }))}</span><span><i class="m-env"></i>${escapeHtml(t('app.es.legend_config', { n: c.inConfig }))}</span>${c.unreported ? `<span><i class="l-none"></i>${escapeHtml(t('app.es.legend_none', { n: c.unreported }))}</span>` : ''}</div>` : '';
    const body = rows.map(row => {
      const kind = row.kind || 'docker';
      const wid = escapeHtml(String(row.worker_id));
      const counted = kind !== 'android' && row.in_file != null && row.in_config != null;
      const inFile = Number(row.in_file) || 0;
      const inConfig = Number(row.in_config) || 0;
      const mode = kind === 'android' ? 'phone' : (row.mode || 'old');
      const modeText = t(`app.es.mode.${mode}`); // i18n-keys: app.es.mode.file, app.es.mode.env, app.es.mode.unavailable, app.es.mode.old, app.es.mode.phone
      const kindText = t(`app.es.kind.${kind === 'android' || kind === 'desktop' ? kind : 'docker'}`); // i18n-keys: app.es.kind.docker, app.es.kind.android, app.es.kind.desktop
      const tone = { file: 'chip-ok', env: 'chip-warn' }[mode] || 'chip-muted';
      const num = (n, label, hot) => (counted
        ? `<td class="c-num${n ? (hot ? ' hot' : '') : ' zero'}" data-label="${escapeHtml(label)}">${n}</td>`
        : `<td class="c-num" data-label="${escapeHtml(label)}"><span class="dash">${escapeHtml(t('app.es.not_reported'))}</span></td>`);
      const open = _earnerStepsOpen.has(String(row.worker_id));
      const steps = `<button type="button" class="btn btn-secondary btn-sm" aria-expanded="${open}" data-action="toggleEarnerSteps" data-a1="${wid}">${escapeHtml(open ? t('app.es.hide_steps') : t('app.es.show_steps'))}</button>`;
      const updates = `<a class="btn btn-ghost btn-sm" href="#set-about">${escapeHtml(t('app.es.go_updates'))}</a>`;
      // An upgraded Docker worker that chose "env" itself (CASHPILOT_EARNER_SECRETS
      // unset) takes the switch in one click, and the redeploys that follow.
      const sw = _earnerSwitch[String(row.worker_id)];
      const canSwitch = kind === 'docker' && row.can_switch && row.source === 'default' && !(sw && sw.busy);
      const switchBtn = label => `<button type="button" class="btn btn-primary btn-sm" data-action="switchEarnerSecrets" data-a1="${wid}">${escapeHtml(label)}</button>`;
      let what;
      let stepsOffered = false;
      if (mode === 'phone') what = `<span>${escapeHtml(t('app.es.do.phone'))}</span>`;
      // A Desktop has no compose file and no worker image: it turns the mode on
      // in its own settings, and gets a missing start program with an update.
      else if (kind === 'desktop') {
        if (mode === 'file' && counted && inConfig === 0) what = `<span class="text-ok">${escapeHtml(t('app.es.do.nothing'))}</span>`;
        else if (mode === 'file' && counted) what = `<span>${escapeHtml(t('app.es.do.desktop_redeploy', { n: inConfig }))}</span>`;
        else if (mode === 'file') what = `<span>${escapeHtml(t('app.es.do.file_on'))}</span>`;
        else if (mode === 'env') what = `<span>${escapeHtml(t('app.es.do.desktop_env'))}</span>`;
        else what = `<span>${escapeHtml(t('app.es.do.desktop'))}</span>`;
      } else if (mode === 'old') what = `<div class="grp"><span>${escapeHtml(t('app.es.do.update_worker'))}</span>${updates}</div>`;
      else if (mode === 'unavailable') what = `<div class="grp"><span>${escapeHtml(t('app.es.do.image'))}</span>${updates}</div>`;
      else if (mode === 'file' && counted && inConfig === 0) what = `<span class="text-ok">${escapeHtml(t('app.es.do.nothing'))}</span>`;
      // On, but the box does not count its earners yet; keep a retry button if a switch left failures.
      else if (mode === 'file' && !counted && sw && sw.retry && canSwitch) what = `<div class="grp"><span>${escapeHtml(t('app.es.do.redeploy', { n: sw.retry }))}</span>${switchBtn(t('app.es.switch.move'))}</div>`;
      // On, but the box does not count its earners: nothing more to say about them.
      else if (mode === 'file' && !counted) what = `<span>${escapeHtml(t('app.es.do.file_on'))}</span>`;
      else if (mode === 'file' && canSwitch) what = `<div class="grp"><span>${escapeHtml(t('app.es.do.redeploy', { n: inConfig }))}</span>${switchBtn(t('app.es.switch.move'))}</div>`;
      else if (mode === 'file') {
        stepsOffered = true;
        what = `<div class="grp"><span>${escapeHtml(t('app.es.do.redeploy', { n: inConfig }))}</span>${steps}</div>`;
      } else if (canSwitch) what = `<div class="grp"><span>${escapeHtml(t('app.es.switch.offer'))}</span>${switchBtn(t('app.es.switch.turn_on'))}</div>`;
      else {
        stepsOffered = true;
        what = `<div class="grp"><span>${escapeHtml(t('app.es.do.turn_on'))}</span>${steps}</div>`;
      }
      if (sw) {
        const tone = sw.error ? 'text-fail' : sw.busy ? 'muted' : 'text-ok';
        what += `<div class="${tone}" role="status">${escapeHtml(sw.error || sw.busy || sw.done)}</div>`;
      }
      const shown = open && stepsOffered;
      return `<tr${shown ? ' class="row-open"' : ''} data-es-worker="${wid}">
          <td><span class="name-mono">${escapeHtml(row.worker || '')}</span><span class="sub">${escapeHtml(kindText)}</span></td>
          <td><span class="s-chip ${tone}">${escapeHtml(modeText)}</span></td>
          ${num(inFile, t('app.es.col.in_file'), false)}${num(inConfig, t('app.es.col.in_config'), true)}
          <td class="c-act what">${what}</td>
        </tr>${shown ? `<tr class="row-form"><td colspan="5"><div class="rf">${earnerStepsHtml(row)}</div></td></tr>` : ''}`;
    }).join('');
    return `${meter}
      <table class="s-table es-table"><thead><tr><th>${t('app.es.col.box')}</th><th>${t('app.es.col.mode')}</th>
        <th class="c-num">${t('app.es.col.in_file')}</th><th class="c-num">${t('app.es.col.in_config')}</th>
        <th class="c-act">${t('app.es.col.what')}</th></tr></thead><tbody>${body}</tbody></table>`;
  }

  let _earnerRows = [];

  async function loadEarnerSecrets() {
    const box = document.getElementById('earner-secrets-container');
    if (!box) return;
    try {
      _earnerRows = await api('/api/settings/earner-secrets');
      box.innerHTML = earnerSecretsHtml(_earnerRows);
      settingsNote('earners', Array.isArray(_earnerRows) ? _earnerRows : []);
    } catch (err) {
      box.innerHTML = `<p class="text-fail">${escapeHtml(t('app.es.load_failed', { error: err.message }))}</p>`;
      settingsNote('earners', null);
    }
  }

  // The one-click switch for an upgraded Docker worker, as the Fleet page turns
  // the LAN fence on: the worker records file mode, then each earner that still
  // keeps a password in Docker's config is redeployed from its recorded spec,
  // and the worker is asked again which ones still do.
  async function switchEarnerSecrets(workerId) {
    const id = String(workerId);
    const row = (_earnerRows || []).find(r => String(r.worker_id) === id) || {};
    const render = () => {
      const el = document.getElementById('earner-secrets-container');
      if (el) el.innerHTML = earnerSecretsHtml(_earnerRows);
    };
    const prevRetry = (_earnerSwitch[id] && _earnerSwitch[id].retry) || 0;
    if (row.mode !== 'file' && !(await askConfirm(t('app.es.switch.confirm', { box: row.worker || '' })))) return;
    _earnerSwitch[id] = { busy: t('app.es.switch.turning_on') };
    render();
    const url = `/api/workers/${encodeURIComponent(id)}/earner-secrets`;
    let report;
    try {
      report = await api(url, { method: 'POST' });
    } catch (err) {
      _earnerSwitch[id] = {
        error: t('app.es.switch.on_failed', { error: err.message }),
        ...(prevRetry ? { retry: prevRetry } : {}),
      };
      render();
      return;
    }
    const slugs = report.in_config || [];
    // One earner that cannot be redeployed must not keep the rest in Docker's config.
    const moved = [];
    const stoppedDuring = [];
    const failed = [];
    for (let i = 0; i < slugs.length; i++) {
      const slug = slugs[i];
      _earnerSwitch[id] = { busy: t('app.es.switch.moving', { slug, i: i + 1, n: slugs.length }) };
      render();
      try {
        // The owner confirmed the redeploys with the switch: no second prompt per earner.
        // only_if_running ensures an earner stopped after the report stays stopped.
        await api(`/api/deploy/${encodeURIComponent(slug)}?worker_id=${encodeURIComponent(id)}`, { method: 'POST', body: { replace_existing: true, only_if_running: true }, targetsConfirmed: true });
        moved.push(slug);
      } catch (err) {
        if (err && err.code === 'container_stopped') stoppedDuring.push(slug);
        else failed.push(t('app.es.switch.failed_item', { slug, error: err.message }));
      }
    }
    // A deploy that passed is not proof: an earner the worker could not start
    // from a file (docs/earner-secrets.md) is started the old way.
    if (moved.length) {
      try {
        report = await api(url, { method: 'POST' });
        const left = new Set(report.in_config || []);
        for (const slug of moved.filter(s => left.has(s))) {
          moved.splice(moved.indexOf(slug), 1);
          failed.push(t('app.es.switch.still_in_config', { slug }));
        }
      } catch (err) {
        for (const slug of moved.splice(0)) failed.push(t('app.es.switch.not_confirmed', { slug, error: err.message }));
      }
    }
    const later = [...new Set([...(report.in_config_stopped || []), ...stoppedDuring, ...(report.in_config_copies || [])])];
    let done = moved.length ? t('app.es.switch.on_moved', { names: moved.join(', ') }) : t('app.es.switch.on');
    if (later.length) done += ` ${t('app.es.switch.later', { names: later.join(', ') })}`;
    _earnerSwitch[id] = failed.length
      ? { error: t('app.es.switch.on_partial', { done, failed: failed.join('; ') }), retry: failed.length }
      : { done };
    await loadEarnerSecrets();
    // The rows come from the worker's last heartbeat, which can predate the
    // switch and the redeploys: this box shows the mode from the worker's own
    // answer, and no counts until its next heartbeat brings them.
    const fresh = Array.isArray(_earnerRows) ? _earnerRows.find(r => String(r.worker_id) === id) : null;
    if (fresh) {
      if (['file', 'env', 'unavailable'].includes(report.mode)) fresh.mode = report.mode;
      fresh.in_file = null;
      fresh.in_config = null;
      render();
      settingsNote('earners', _earnerRows);
    }
  }

  function toggleEarnerSteps(workerId) {
    const id = String(workerId);
    if (_earnerStepsOpen.has(id)) _earnerStepsOpen.delete(id);
    else _earnerStepsOpen.add(id);
    const box = document.getElementById('earner-secrets-container');
    if (box) box.innerHTML = earnerSecretsHtml(_earnerRows);
    const again = box && box.querySelector(`[data-action="toggleEarnerSteps"][data-a1="${CSS.escape(id)}"]`);
    if (again) again.focus();
  }

  // Every reveal is written to the audit log by the server before it answers.
  async function _revealIdentity(id) {
    const res = await api(`/api/identities/${encodeURIComponent(id)}/reveal`, { method: 'POST' });
    return res && res.value;
  }

  async function revealIdentity(id) {
    const el = document.getElementById(`identity-value-${id}`);
    try {
      const value = await _revealIdentity(id);
      if (el && value) el.textContent = value;
    } catch (err) {
      toast(t('app.ids.show_failed', { error: err.message }), 'error');
    }
  }

  async function copyIdentity(id) {
    try {
      const value = await _revealIdentity(id);
      if (value) await copyText(value);
    } catch (err) {
      toast(t('app.ids.copy_failed', { error: err.message }), 'error');
    }
  }

  async function forgetIdentity(id, kind) {
    const text = kind === 'pending'
      ? t('app.ids.forget_pending')
      : t('app.ids.forget');
    if (!await inlineConfirm(`[data-identity="${CSS.escape(String(id))}"]`, { title: text, ok: t('app.attn.forget') })) return;
    try {
      await api(`/api/identities/${encodeURIComponent(id)}`, { method: 'DELETE' });
      loadIdentities();
    } catch (err) {
      toast(t('app.ids.forget_failed', { error: err.message }), 'error');
    }
  }

  // The deploy form's "use one this service had before": the removed ids of this
  // field, masked, each saying where it still runs, so two boxes never end up on
  // one id without the owner seeing it first.
  function identityOffersHtml(slug, key, offers) {
    if (!Array.isArray(offers) || !offers.length) {
      return `<p class="form-hint">${t('app.ids.no_offers')}</p>`;
    }
    return offers.map(o => {
      const busy = (o.in_use_on || []).length
        ? ` <span class="text-warn">${t('app.ids.in_use_on', { boxes: escapeHtml(o.in_use_on.join(', ')) })}</span>` : '';
      return `<div class="form-hint">
        <code>${escapeHtml(o.masked)}</code> · ${t('app.ids.last_on', { where: escapeHtml([o.worker, o.copy].filter(Boolean).join(', ')) })}${busy}
        <button type="button" class="btn btn-ghost btn-sm" data-action="useIdentity" data-a1="${escapeHtml(slug)}"
          data-a2="${escapeHtml(key)}" data-a3="${escapeHtml(String(o.id))}" data-a4="${escapeHtml((o.in_use_on || []).join(', '))}">${t('app.ids.use')}</button>
      </div>`;
    }).join('');
  }

  function _identityPicks(slug, key) {
    return [...document.querySelectorAll('.identity-pick')]
      .filter(el => el.dataset.pickSlug === slug && el.dataset.pickKey === key);
  }

  async function pickPreviousIdentity(slug, key, workerId) {
    let offers;
    // The box this form deploys to, when exactly one is picked: the server leaves
    // it out of "in use on", as the deploy's shared-id check leaves it out. The
    // Change form names its box itself.
    const target = workerId !== undefined && workerId !== '' ? Number(workerId) : _identityTargetWorker(slug);
    const query = `?key=${encodeURIComponent(key)}${target === null ? '' : `&worker_id=${target}`}`;
    try {
      offers = await api(`/api/identities/reuse/${encodeURIComponent(slug)}${query}`);
    } catch (err) {
      toast(t('app.ids.offers_failed', { error: err.message }), 'error');
      return;
    }
    const html = identityOffersHtml(slug, key, offers);
    _identityPicks(slug, key).forEach(el => { el.innerHTML = html; });
  }

  function _identityTargetWorker(slug) {
    const picked = _selectedWorkerIds(`.deploy-worker-cb[data-slug="${slug}"]:checked:not(:disabled), `
      + `.setup-deploy-worker-cb[data-slug="${slug}"]:checked:not(:disabled)`);
    const ids = [...new Set([...picked, ..._rescaledWorkerIds(slug)])];
    return ids.length === 1 ? ids[0] : null;
  }

  // The latest Use per field: a reveal that answers after a later click lost.
  const _identityChoice = {};

  async function useIdentity(slug, key, id, inUseOn) {
    const field = `${slug}\n${key}`;
    const turn = (_identityChoice[field] || 0) + 1;
    // Before the question: the dialog does not block the page, so an earlier
    // reveal that answers while it is open must already be stale.
    _identityChoice[field] = turn;
    if (inUseOn && !await askConfirm({ text: t('app.ids.use_confirm', { boxes: inUseOn }), danger: true })) return;
    const inputs = () => [...document.querySelectorAll('input[data-slug][data-key]')]
      .filter(input => input.dataset.slug === slug && input.dataset.key === key);
    // What each field held at the click: one the owner typed into while the
    // reveal was out keeps what they typed.
    const before = new Map(inputs().map(input => [input, input.value]));
    let value;
    try {
      value = await _revealIdentity(id);
    } catch (err) {
      if (_identityChoice[field] === turn) toast(t('app.ids.read_failed', { error: err.message }), 'error');
      return;
    }
    if (!value || _identityChoice[field] !== turn) return;
    inputs().forEach(input => {
      if (before.has(input) && before.get(input) === input.value) input.value = value;
    });
    _identityPicks(slug, key).forEach(el => { el.innerHTML = ''; });
  }

  // --- Restore from a backup file (issue #741, docs/backup.md) ---------------

  // What the restore will create and where it may go, as HTML. Pure, so the
  // harness can run it. Everything in it is text: the service and box names
  // come from the catalog and the fleet, and where the file was made only from
  // this CashPilot's own ledger, never from the file.
  function restorePreviewHtml(p) {
    const creates = (p.creates || []).map(c =>
      `<li>${t('app.restore.volume_html', { volume: escapeHtml(c.volume), target: escapeHtml(c.target) })}</li>`).join('');
    const history = (p.history || []).map(h =>
      `<li>${t('app.restore.history', { what: escapeHtml(h.what), box: escapeHtml(h.worker), when: escapeHtml(fmtTimestamp(h.when).text) })}</li>`).join('');
    const origin = p.known
      ? `<p>${t('app.restore.known')}</p><ul>${history}</ul>`
      : `<p class="text-warn">${t('app.restore.unknown_html', { service: escapeHtml(p.service) })}</p>
         <input type="text" class="form-input" id="restore-confirm" autocomplete="off" spellcheck="false">`;
    const live = (p.live_on || []).length
      ? `<p class="text-fail">${t('app.restore.live', { boxes: escapeHtml(p.live_on.join(', ')) })}</p>` : '';
    // A file from before CashPilot recorded its backups is unknown too: it may
    // be a backup of a node that runs now.
    const elsewhere = !p.known && !(p.live_on || []).length && (p.runs_on || []).length
      ? `<p class="text-warn">${t('app.restore.elsewhere', { service: escapeHtml(p.service), boxes: escapeHtml(p.runs_on.join(', ')) })}</p>` : '';
    const plain = (p.workers || []).some(w => w.ok && w.plain_http)
      ? `<label class="form-hint"><input type="checkbox" id="restore-plain-http"> ${t('app.restore.plain_http')}</label>` : '';
    const options = (p.workers || []).map(w =>
      `<option value="${escapeHtml(String(w.id))}"${w.ok ? '' : ' disabled'}>${escapeHtml(w.name)}${
        w.ok ? (w.plain_http ? t('app.restore.plain_option') : '')
          : ` (${escapeHtml(w.why)})`}</option>`).join('');
    // A box the identity may already be on is disabled with its reason; the one
    // a restore was sent to with no answer may take it again.
    const usable = (p.workers || []).some(w => w.ok);
    return `
      <p>${t('app.restore.creates_html', { service: escapeHtml(p.service), container: escapeHtml(p.container) })}</p>
      <ul>${creates}</ul>
      <p class="form-hint">${t('app.restore.never_overwrites', { service: escapeHtml(p.service) })}</p>
      ${origin}${live}${elsewhere}
      <label class="form-label" for="restore-worker">${t('app.ids.box')}</label>
      <select class="form-input" id="restore-worker">${options || `<option disabled>${t('app.restore.no_box')}</option>`}</select>
      <label class="form-label" for="restore-passphrase">${t('app.restore.passphrase')}</label>
      <input type="password" class="form-input" id="restore-passphrase" autocomplete="off">
      ${plain}
      <div class="credential-health-actions">
        <button type="button" class="btn btn-primary btn-sm" data-action="submitRestore"
          data-a1="${escapeHtml(p.upload_id)}"${usable ? '' : ' disabled'}>${t('app.restore.restore')}</button>
      </div>`;
  }

  // Which file check is the newest: a slower answer for a file chosen before
  // must not replace the preview of the one chosen after it.
  let restoreCheckSeq = 0;
  // The File object behind the preview on screen: Restore sends that
  // preview's upload, so it goes only while the picker still holds that very
  // object. Two files can share a name, a size and a date.
  let previewedFile = null;

  // A file picked in the picker: the preview on screen is of another one, so
  // it goes, and a check or a restore of the old file still running no longer
  // writes the page or clears the picker.
  function restoreFileChanged() {
    restoreCheckSeq++;
    previewedFile = null;
    const out = document.getElementById('restore-preview');
    if (out) out.innerHTML = '';
  }

  async function checkRestoreFile() {
    const input = document.getElementById('restore-file');
    const out = document.getElementById('restore-preview');
    const file = input && input.files && input.files[0];
    if (!file || !out) return;
    const seq = ++restoreCheckSeq;
    previewedFile = null;
    out.innerHTML = `<p class="loading-line">${t('app.restore.checking')}</p>`;
    let html;
    let checked = null;
    try {
      // The raw file as the body: never JSON, never base64 in the page.
      const res = await fetch('/api/restore/upload', {
        method: 'POST', body: file, headers: { 'Content-Type': 'application/octet-stream' },
      });
      const data = await res.json().catch(() => null);
      if (!res.ok) {
        let detail = data && data.detail;
        if (detail && typeof detail === 'object') detail = detail.message;
        throw new Error(detail || t('app.api.error_status', { status: res.status }));
      }
      html = restorePreviewHtml(data);
      checked = file;
    } catch (err) {
      html = `<p class="text-fail">${escapeHtml(err.message)}</p>`;
    }
    if (seq === restoreCheckSeq) {
      out.innerHTML = html;
      previewedFile = checked;
    }
  }

  async function submitRestore(uploadId) {
    const picker = document.getElementById('restore-file');
    const sent = picker && picker.files && picker.files[0];
    if (!previewedFile || sent !== previewedFile) {
      toast(t('app.restore.not_checked'), 'error');
      return;
    }
    const pass = document.getElementById('restore-passphrase');
    const worker = document.getElementById('restore-worker');
    const confirmBox = document.getElementById('restore-confirm');
    const body = {
      upload_id: uploadId,
      worker_id: Number(worker && worker.value),
      passphrase: pass ? pass.value : '',
    };
    if (confirmBox) body.confirm_name = confirmBox.value;
    const plain = document.getElementById('restore-plain-http');
    if (plain && plain.checked) body.allow_plain_http = true;
    // Out of the page as soon as it is sent; the server keeps it nowhere either.
    if (pass) pass.value = '';
    const out = document.getElementById('restore-preview');
    // The file this restore is for: if the owner checks another one while it
    // runs, its success must not wipe that newer preview and file choice.
    const seq = restoreCheckSeq;
    // One click, one restore: a second one while the worker works could put
    // the file on a second box (the server refuses it too).
    const button = document.querySelector('[data-action="submitRestore"]');
    if (button) button.disabled = true;
    try {
      // api() asks for the owner's password when the server answers step_up_required.
      const res = await api('/api/restore', { method: 'POST', body });
      toast(res.started
        ? t('app.restore.done_started', { service: res.service, box: res.worker, n: res.files })
        : t('app.restore.done_fenced', { service: res.service, box: res.worker, n: res.files }), 'success');
      // Only while the picker still holds the file sent and nothing was
      // checked or picked since: a newer choice keeps its file and preview.
      const input = document.getElementById('restore-file');
      if (seq === restoreCheckSeq && input && input.files && input.files[0] === sent) {
        if (out) out.innerHTML = '';
        input.value = '';
        previewedFile = null;
      }
      loadIdentities();
      // A restore saves the deployment even when the copy waits for the LAN
      // fence, so the service may be in use now either way.
      refreshAccountLinks();
    } catch (err) {
      toast(err.message, 'error');
    } finally {
      if (button) button.disabled = false;
    }
  }

  // Exported for the harness: the message is the whole point of the fix, so it
  // has to be reachable without a browser.
  function settingsLoadFailureMessage(err) {
    const detail = (err && err.message) ? String(err.message) : '';
    return detail ? t('app.settings.load_failed_detail', { error: detail }) : t('app.settings.load_failed');
  }

  function settingsPanelsFailed(err) {
    const message = settingsLoadFailureMessage(err);
    ['env-vars-container', 'collectors-container'].forEach(id => {
      const el = document.getElementById(id);
      if (el) el.innerHTML = `<p class="text-fail">${escapeHtml(message)}</p>`;
    });
    const store = document.getElementById('env-store');
    if (store) store.hidden = true;
  }

  // --- About & Updates (issue #342) ---------------------------------------

  // The worker whose install the card inspects/updates. Multi-worker fleets
  // get a selector; _resolve_worker_id would otherwise 400 the whole card.
  let updateCardWorkerId = null;
  let _updateCardReads = 0;
  // The worker may not recreate the dashboard on its server: it updates itself only.
  let updateCardWorkerOnly = false;

  async function loadUpdateCard() {
    const container = document.getElementById('update-card-container');
    if (!container) return;
    const button = document.getElementById('update-run');
    if (button) button.disabled = true;
    // The mode switch on screen belongs to the box shown, not the one now picked.
    const modeSel = document.getElementById('update-mode-select');
    if (modeSel) modeSel.disabled = true;
    // A second check can start for the same box before either read finishes.
    const read = ++_updateCardReads;
    try {
      // A failed read goes to the error below: it says nothing about the boxes.
      const workers = await api('/api/workers');
      if (read !== _updateCardReads) return;
      if (!Array.isArray(workers)) throw new Error();
      // Only Docker workers answer /api/update-info; a Desktop updates itself and a phone has no URL.
      const online = onlineDeployWorkers(workers).filter(w => !isDesktopWorker(w));
      if (!online.length) {
        container.innerHTML = `<p class="block-empty">${t('app.update.no_worker')}</p>`;
        settingsNote('update', false);
        return;
      }
      if (!online.some(w => w.id === updateCardWorkerId)) updateCardWorkerId = online[0].id;
      const asked = updateCardWorkerId;
      const info = await api(`/api/update-info?worker_id=${asked}`);
      if (read !== _updateCardReads) return;
      renderUpdateCard(info, online);
      const box = online.find(w => w.id === asked);
      settingsNote('update', { info, box: box ? (box.name || t('app.dep.worker_id', { id: box.id })) : '', boxes: online.length });
    } catch (err) {
      if (read !== _updateCardReads) return;
      // The card must render something honest even with the worker down — the
      // rest of the settings page is still usable.
      const detail = (err && err.message) ? err.message : '';
      container.innerHTML = `<p class="block-empty">${escapeHtml(detail ? t('app.update.read_failed_detail', { error: detail }) : t('app.update.read_failed'))}</p>`;
      settingsNote('update', null);
    }
  }

  // Settings > About: the optional supporter key. It is checked on the server,
  // offline (app/supporter_key.py), and only shows a thank-you mark here.
  let _supporterKeyReads = 0;

  function renderSupporterKey(st, note) {
    const mark = document.getElementById('supporter-mark');
    const remove = document.getElementById('supporter-key-remove');
    const status = document.getElementById('supporter-key-status');
    if (mark) {
      mark.hidden = !st.supporter;
      mark.textContent = st.supporter
        ? (st.name ? t('app.supporter.mark_named', { name: st.name }) : t('app.supporter.mark'))
        : '';
    }
    if (remove) remove.hidden = !st.stored;
    if (status) status.textContent = note || (st.stored && !st.supporter ? t('app.supporter.stored_invalid') : '');
  }

  async function loadSupporterKey() {
    if (!document.getElementById('supporter-key')) return;
    const read = ++_supporterKeyReads;
    try {
      const st = await api('/api/supporter-key');
      if (read === _supporterKeyReads) renderSupporterKey(st);
    } catch (err) {
      if (read !== _supporterKeyReads) return;
      const status = document.getElementById('supporter-key-status');
      if (status) status.textContent = t('app.supporter.load_failed', { error: err.message });
    }
  }

  async function saveSupporterKey() {
    const input = document.getElementById('supporter-key-input');
    const status = document.getElementById('supporter-key-status');
    if (!input) return;
    const key = input.value;
    _supporterKeyReads++;
    try {
      const st = await api('/api/supporter-key', { method: 'PUT', body: { key } });
      if (input.value === key) input.value = '';
      renderSupporterKey(st, t('app.supporter.saved'));
    } catch (err) {
      if (status) status.textContent = err.message;
    }
  }

  async function removeSupporterKey() {
    const status = document.getElementById('supporter-key-status');
    _supporterKeyReads++;
    try {
      renderSupporterKey(await api('/api/supporter-key', { method: 'DELETE' }), t('app.supporter.removed'));
    } catch (err) {
      if (status) status.textContent = err.message;
    }
  }

  function selectUpdateWorker(sel) {
    updateCardWorkerId = parseInt(sel.value, 10);
    loadUpdateCard();
  }

  // The URL comes from the worker, so only a link into this project's
  // repository becomes clickable; anything else is shown as text.
  function proxyPolicyLink(url) {
    const text = escapeHtml(url);
    const link = String(url || '');
    const ours = link.startsWith('https://github.com/GeiserX/CashPilot/')
      || link.startsWith('https://github.com/GeiserX/CashPilot-Club/');
    return ours && new URL(link).href === link
      ? `<a href="${text}" target="_blank" rel="noopener">${text}</a>`
      : text;
  }

  function renderUpdateCard(info, onlineWorkers) {
    updateCardWorkerOnly = !!info.ui_by_hand;
    const container = document.getElementById('update-card-container');
    if (!container) return;
    const current = info.current_display || info.current || 'dev';
    const fetched = info.latest ? `v${String(info.latest).replace(/^v/, '')}` : null;
    // known is false for a build it cannot compare (dev): the fetched tag is
    // still shown, but only a known one may say "newest" or "behind".
    const latest = info.known ? fetched : null;
    const cell = (label, value) => `<div><div class="about-k">${escapeHtml(label)}</div><div class="about-v">${escapeHtml(value)}</div></div>`;
    let html = '';
    if ((onlineWorkers || []).length > 1) {
      const options = onlineWorkers.map(w =>
        `<option value="${escapeHtml(String(w.id))}" ${w.id === updateCardWorkerId ? 'selected' : ''}>${escapeHtml(w.name || t('app.dep.worker_id', { id: w.id }))}</option>`
      ).join('');
      html += `
      <div class="s-toolbar"><div class="grp">
        <label class="form-label" for="update-worker-select">${t('app.update.server')}</label>
        <select id="update-worker-select" class="form-input form-input-select">${options}</select>
      </div></div>`;
    }
    html += `<div class="about-grid">${cell(t('app.update.running'), current)}${cell(t('app.update.latest'), fetched || t('app.update.latest_unknown'))}${
      info.worker_image ? cell(t('app.update.worker_image'), info.worker_image) : ''}${
      info.ui_image ? cell(t('app.update.ui_image'), info.ui_image) : ''}</div>`;
    // The proxy's policy is baked into drumsergio/cashpilot-socket-proxy; when
    // the proxy image is behind the worker, the worker says which release to pull.
    const fix = info.proxy_policy_fix;
    if (fix && fix.kind === 'unraid' && fix.promote) {
      // Legacy 3.x Unraid worker: its policy is a file the template's command writes.
      html += `
      <p class="form-hint text-warn">${escapeHtml(t('app.update.proxy_policy_unraid_legacy', { release: fix.release }))}</p>
      <pre class="mono">${escapeHtml(fix.command)}</pre>
      ${fix.recreate ? `<pre class="mono">${escapeHtml(fix.recreate)}</pre>` : ''}
      <pre class="mono">${escapeHtml(fix.promote)}</pre>
      <p class="form-hint">${proxyPolicyLink(fix.url)}</p>`;
    } else if (fix && fix.kind === 'unraid') {
      html += `
      <p class="form-hint text-warn">${escapeHtml(t('app.update.proxy_policy_unraid', { release: fix.release }))}</p>
      <pre class="mono">${escapeHtml(fix.command)}</pre>
      <p class="form-hint">${proxyPolicyLink(fix.url)}</p>`;
    } else if (fix) {
      html += `
      <p class="callout callout-warn">${escapeHtml(t('app.update.proxy_policy', { release: fix.release }))}</p>
      <div class="codebox"><pre>${escapeHtml(fix.command)}\n${escapeHtml(fix.recreate)}</pre><button type="button" class="btn btn-ghost btn-sm" data-copy>${escapeHtml(t('settings.copy'))}</button></div>
      <p class="form-hint">${escapeHtml(t('app.update.proxy_copy'))} ${proxyPolicyLink(fix.url)}</p>`;
    }

    // Updates from CashPilot are opt-in per worker: announce-only until the
    // owner allows them, and never while the server itself locks them out.
    const mode = info.upgrade_mode === 'managed' ? 'managed' : 'announce';
    if (info.upgrade_lock) {
      html += `<p class="form-hint">${escapeHtml(t('app.update.mode_locked'))}</p>`;
    } else if (info.client_id) {
      html += `
      <div class="s-toolbar"><div class="grp">
        <label class="form-label" for="update-mode-select">${escapeHtml(t('app.update.mode_label'))}</label>
        <select id="update-mode-select" class="form-input form-input-select">
          <option value="announce" ${mode === 'announce' ? 'selected' : ''}>${escapeHtml(t('app.update.mode_announce'))}</option>
          <option value="managed" ${mode === 'managed' ? 'selected' : ''}>${escapeHtml(t('app.update.mode_managed'))}</option>
        </select>
        <span id="update-mode-status" class="status-line"></span>
      </div></div>`;
    }

    let action;
    if (info.upgrade_lock || mode !== 'managed') {
      action = info.upgrade_lock ? '' : `<p class="kv-note muted">${escapeHtml(t('app.update.mode_announce_note'))}</p>`;
    } else if (info.updater_running) {
      action = `<p class="kv-note">${t('app.update.already_running')}</p>`;
    } else if (!info.compose_managed) {
      action = `<p class="kv-note muted">${t('app.update.not_compose_html')}</p>`;
    } else {
      let label; let note;
      if (info.patch_available) {
        label = t('app.update.update_to', { version: latest });
        note = t('app.update.patch_note');
      } else if (info.behind) {
        label = t('app.update.pull_patches');
        note = t('app.update.behind_note', { version: latest });
      } else {
        label = t('app.update.repull');
        note = latest
          ? t('app.update.newest_note')
          : t('app.update.unknown_note');
      }
      if (info.ui_by_hand) {
        note += ' ' + t('app.update.worker_only_note');
      }
      // One pink button per section, and only for a real next step.
      const tone = info.patch_available || info.behind ? 'btn-primary' : 'btn-secondary';
      action = `
      <div class="s-foot">
        <button class="btn ${tone} btn-sm" data-action="runSelfUpdate" id="update-run">${escapeHtml(label)}</button>
        <span id="update-run-status" class="status-line"></span>
      </div>
      <div class="form-hint">${escapeHtml(note)}</div>`;
      if (info.behind && !info.patch_available) {
        action += `<div class="form-hint"><a href="https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md" target="_blank" rel="noopener noreferrer">${t('app.update.read_upgrading')}</a></div>`;
      }
    }
    container.innerHTML = html + action;
    const sel = container.querySelector('#update-worker-select');
    if (sel) sel.addEventListener('change', e => selectUpdateWorker(e.target));
    const modeSel = container.querySelector('#update-mode-select');
    if (modeSel) modeSel.addEventListener('change', e => saveUpdateMode(info.client_id, e.target, mode));
  }

  async function saveUpdateMode(clientId, sel, saved) {
    if (!clientId) return;
    const status = document.getElementById('update-mode-status');
    const button = document.getElementById('update-run');
    sel.disabled = true;
    if (button) button.disabled = true;
    // Another box picked while this save runs starts a new read. The controls on
    // screen then belong to this box, and the read replaces them: they stay off.
    const read = _updateCardReads;
    try {
      await api('/api/config', { method: 'POST', body: { data: { [`worker_${clientId}_upgrade_mode`]: sel.value } } });
      // The newer read renders the box now picked. Reloading from here would
      // switch that box's controls back on while its own save may still run.
      if (read !== _updateCardReads) return;
      await loadUpdateCard();
    } catch (err) {
      if (read !== _updateCardReads) return;
      // Show what is stored, not what was asked for.
      sel.value = saved;
      sel.disabled = false;
      if (button) button.disabled = false;
      if (status) status.textContent = (err && err.message) ? err.message : t('app.update.mode_save_failed');
    }
  }

  async function runSelfUpdate() {
    const button = document.getElementById('update-run');
    if (!button || button.disabled) return;
    const workerId = updateCardWorkerId;
    const workerOnly = updateCardWorkerOnly;
    const question = workerOnly
      ? t('app.update.confirm_worker')
      : t('app.update.confirm');
    if (!await askConfirm(question)) return;
    const status = document.getElementById('update-run-status');
    if (status) status.textContent = t('app.update.starting');
    try {
      // Same worker the card inspected — info and action must not diverge.
      const q = workerId != null ? `?worker_id=${workerId}` : '';
      await api(`/api/update${q}`, { method: 'POST' });
      if (status) {
        status.textContent = workerOnly
          ? t('app.update.started_worker')
          : t('app.update.started');
      }
    } catch (err) {
      // A 409 carries the worker's honest refusal (e.g. not compose-managed,
      // or an update already running) — show it verbatim, it IS the answer.
      if (status) status.textContent = (err && err.message) ? err.message : t('app.update.failed');
    }
  }

  function renderEnvVars(envInfo, config) {
    const container = document.getElementById('env-vars-container');
    if (!container) return;
    const store = document.getElementById('env-store');
    const storeBody = document.getElementById('env-store-body');
    settingsNote('env', envInfo);
    if (envInfo === null) {
      container.innerHTML = `<p class="text-fail">${escapeHtml(settingsLoadFailureMessage())}</p>`;
      if (store) store.hidden = true;
      return;
    }
    if (!envInfo.length) {
      container.innerHTML = `<p class="block-empty">${t('app.env.none')}</p>`;
      if (store) store.hidden = true;
      return;
    }
    const lockIcon = `<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" class="kv-lock" role="img" aria-label="${t('app.env.locked')}"><rect x="3" y="11" width="18" height="11" rx="2"/><path d="M7 11V7a5 5 0 0110 0v4"/></svg>`;
    const unlocked = [];
    const rows = envInfo.map(v => {
      const fromEnv = v.set_via_env;
      const locked = fromEnv || v.read_only;
      const dbVal = config[v.key] || '';
      // Secret rows never carry a plaintext value from the API — render empty and
      // drive status off the is_set flag. Non-secret rows still show their value.
      const value = fromEnv ? v.value : (dbVal || v.value);
      const isSet = v.secret ? !!v.is_set : !!value;
      const shown = v.secret ? (isSet ? '••••••••' : '') : (value || '');
      let badge;
      if (fromEnv) badge = `<span class="badge badge-deployed">${t('app.env.from_env')}</span>`;
      else if (v.read_only) badge = `<span class="badge">${t('app.env.read_only')}</span>`;
      // No "DB" badge. It asserted that a stored value was in force, and
      // nothing reads these from the database: every one is resolved once from
      // the environment at import (main.py:639-640, auth.py, fleet_key.py), so
      // a saved value could never take effect. A stored-but-inert value is
      // worth flagging as exactly that.
      else if (dbVal) badge = `<span class="badge badge-warning" title="${t('app.env.stored_title')}">${t('app.env.stored')}</span>`;
      else if (isSet) badge = `<span class="badge badge-category">${t('app.env.default')}</span>`;
      else badge = `<span class="badge badge-category">${t('app.env.not_set')}</span>`;
      if (!locked) unlocked.push({ v, dbVal, isSet });
      return `<tr>
        <td><span class="name">${escapeHtml(v.label)}</span><span class="sub"><code>${escapeHtml(v.key)}</code> · ${escapeHtml(v.description)}</span></td>
        <td class="inl" data-label="${escapeHtml(t('app.env.col.value'))}"><span class="env-val">${shown ? escapeHtml(shown) : '<span class="dash">—</span>'}</span></td>
        <td class="inl"><span class="env-src">${locked ? lockIcon : ''}${badge}</span></td>
      </tr>`;
    }).join('');
    container.innerHTML = `<table class="s-table stack"><thead><tr><th>${t('app.env.col.setting')}</th>
      <th>${t('app.env.col.value')}</th><th>${t('app.env.col.source')}</th></tr></thead><tbody>${rows}</tbody></table>`;
    if (!store || !storeBody) return;
    // The inputs sit behind their own disclosure, so they never read as the way
    // to change a setting: a stored value does not take effect.
    store.hidden = !unlocked.length;
    const inputs = unlocked.map(({ v, dbVal, isSet }) => {
      const placeholder = v.secret ? (isSet ? t('app.cred.set_keep') : t('app.env.not_set')) : v.description;
      return `<div class="form-group grow"><label class="form-label" for="env-${escapeHtml(v.key)}">${escapeHtml(v.label)}</label>
        <input class="form-input env-var-input" type="${v.secret ? 'password' : 'text'}" id="env-${escapeHtml(v.key)}"
          data-env-key="${escapeHtml(v.key)}" value="${escapeHtml(v.secret ? '' : dbVal)}"
          placeholder="${escapeHtml(placeholder)}"${v.secret ? ' autocomplete="new-password"' : ''}></div>`;
    }).join('');
    storeBody.innerHTML = `<p>${t('app.env.note_html')}</p>
      <div class="form-row">${inputs}</div>
      <div class="s-foot"><button class="btn btn-ghost btn-sm" data-action="saveEnvSettings" title="${t('app.env.save_title')}">${t('app.env.save_anyway')}</button>
        <span class="status-line">${t('app.env.stores_only')}</span></div>
      <p class="form-hint">${t('app.env.only_unlocked')}</p>`;
  }

  function toggleEnvSecret(inputId, btn) {
    const input = document.getElementById(inputId);
    if (!input) return;
    const showing = input.type === 'text';
    input.type = showing ? 'password' : 'text';
    btn.title = showing ? t('app.ids.show') : t('app.env.hide');
    btn.innerHTML = showing
      ? '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg>'
      : '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M17.94 17.94A10.07 10.07 0 0112 20c-7 0-11-8-11-8a18.45 18.45 0 015.06-5.94M9.9 4.24A9.12 9.12 0 0112 4c7 0 11 8 11 8a18.5 18.5 0 01-2.16 3.19m-6.72-1.07a3 3 0 11-4.24-4.24"/><line x1="1" y1="1" x2="23" y2="23"/></svg>';
  }

  async function saveEnvSettings() {
    const inputs = document.querySelectorAll('.env-var-input:not(:disabled)');
    const data = {};
    inputs.forEach(input => {
      const val = input.value.trim();
      if (val) {
        data[input.dataset.envKey] = val;
      }
    });
    if (Object.keys(data).length === 0) {
      toast(t('app.env.no_changes'), 'info');
      return;
    }
    try {
      await api('/api/config', { method: 'POST', body: { data } });
      toast(t('app.env.saved'), 'success');
    } catch (err) {
      toast(t('app.save_failed', { error: err.message }), 'error');
    }
  }

  // One collector's card. Its hint sits behind "Where to find these values",
  // open while the collector is not set up; Save sends only its own fields.
  function collectorHtml(col, config, state) {
    const secrets = config._secrets || {};
    // An imported login waits for a deploy or a Save here: not "Configured",
    // since no provider has been asked yet (database.IMPORT_WAITING_PREFIX).
    const waiting = !!col.waiting && state === 'configured';
    const statusBadge = state === 'partial'
      ? `<span class="badge badge-warning" title="${t('app.coll.incomplete_title')}">${t('app.coll.incomplete')}</span>`
      : waiting
      ? `<span class="badge badge-warning">${t('app.coll.waiting')}</span>`
      : state === 'configured'
      ? `<span class="badge badge-deployed">${t('app.coll.configured')}</span>`
      : `<span class="badge badge-category">${t('app.coll.not_configured')}</span>`;
    const fields = col.fields.map(f => {
      // Secret fields never receive a plaintext value from /api/config — render
      // them empty (write-only). Submitting blank preserves the stored secret.
      const isSecretSet = f.secret && !!secrets[f.key];
      const savedVal = f.secret ? '' : (config[f.key] || '');
      const inputType = f.secret ? 'password' : 'text';
      const inputId = `cred-${f.key}`;
      const placeholder = f.secret
        ? (isSecretSet ? t('app.cred.set_keep') : t('app.env.not_set'))
        : f.label;
      return `
        <div class="form-group">
          <label class="form-label" for="${escapeHtml(inputId)}">${escapeHtml(f.label)}${f.required ? '' : ` <span class="optional">${t('app.cred.optional')}</span>`}</label>
          <input class="form-input collector-input" type="${inputType}" id="${escapeHtml(inputId)}"
                 data-config="${escapeHtml(f.key)}"
                 value="${escapeHtml(savedVal)}"
                 placeholder="${escapeHtml(placeholder)}"
                 ${f.secret ? 'autocomplete="new-password"' : ''}>
        </div>`;
    }).join('');
    const clearBtn = state !== 'none' && _isOwner
      ? `<button class="btn btn-danger btn-sm" data-action="clearServiceCredentials" data-a1="${escapeHtml(col.slug)}" data-a2="${escapeHtml(col.name)}">${t('app.coll.clear')}</button>`
      : '';
    const hintOpen = state === 'configured' ? '' : ' open';
    return `
      <details class="collector-section" id="collector-${escapeHtml(col.slug)}">
        <summary class="collector-header">
          <span class="collector-name">${escapeHtml(col.name)}</span>
          <span class="hdr-r"><span class="collector-expiry"></span>${statusBadge}</span>
        </summary>
        <div class="collector-body">
          ${col.hint ? `<details class="mini-disc hint-disc" id="collector-hint-${escapeHtml(col.slug)}"${hintOpen}><summary>${t('app.set.coll.hint')}</summary>
            <div class="form-hint collector-hint">${sanitizeHint(col.hint)}</div></details>` : ''}
          ${fields}
          ${waiting ? `<p class="form-hint coll-waiting">${t('app.coll.waiting_note', { name: escapeHtml(col.name) })}</p>` : ''}
          <div class="coll-foot">
            <button class="btn btn-primary btn-sm" data-action="saveCollectorCredentials" data-a1="${escapeHtml(col.slug)}">${t('app.set.coll.save', { name: escapeHtml(col.name) })}</button>
            ${clearBtn}
          </div>
        </div>
      </details>`;
  }

  // Source order is the reading and keyboard order on every screen. On desktop,
  // measured positions alternate the cards between two independent columns.
  function collectorsGridHtml(items) {
    return `<div class="collectors-grid">${items.join('')}</div>`;
  }

  function layoutCollectorsGrid(grid) {
    const cards = Array.from(grid.children);
    if (!window.matchMedia('(min-width: 769px)').matches) {
      grid.classList.remove('is-masonry');
      grid.style.removeProperty('height');
      cards.forEach(card => card.style.removeProperty('top'));
      return;
    }
    grid.classList.add('is-masonry');
    const tops = [0, 0];
    cards.forEach((card, i) => {
      const column = i % 2;
      card.style.top = `${tops[column]}px`;
      tops[column] += card.offsetHeight + 4;
    });
    grid.style.height = `${cards.length ? Math.max(...tops) - 4 : 0}px`;
  }

  const _collectorGridObserver = typeof ResizeObserver === 'function'
    ? new ResizeObserver(entries => {
      const grids = new Set(entries.map(entry => entry.target.parentElement).filter(Boolean));
      grids.forEach(layoutCollectorsGrid);
    })
    : null;

  const _collectorFallbackContainers = new WeakSet();

  function mountCollectorsGrids(container) {
    _collectorGridObserver?.disconnect();
    if (!_collectorGridObserver && !_collectorFallbackContainers.has(container)) {
      container.addEventListener('toggle', event => {
        const grid = event.target.closest?.('.collectors-grid') || event.target.querySelector?.('.collectors-grid');
        if (grid) layoutCollectorsGrid(grid);
      }, true);
      _collectorFallbackContainers.add(container);
    }
    container.querySelectorAll('.collectors-grid').forEach(grid => {
      layoutCollectorsGrid(grid);
      Array.from(grid.children).forEach(card => _collectorGridObserver?.observe(card));
    });
  }

  window.addEventListener?.('resize', () => {
    document.querySelectorAll('.collectors-grid').forEach(layoutCollectorsGrid);
  });

  // The first render opens the collector a link such as /settings#collector-ocean
  // names. A refresh after a save must not open it again.
  let _collectorsRendered = false;
  let _pendingCollector = null;
  // The list shown now, for a refresh whose list did not load.
  let _collectorMeta = null;

  // What each input held when its card was saved or cleared, by config key.
  // The redraw shows the stored value for an input that still holds it, and
  // keeps an edit made after the save. A secret the server keeps comes back
  // empty, so a saved secret never stays on screen. A card counts as saved
  // only once the server took it: a save still pending or failed leaves what
  // was typed alone, whatever redraws in between.
  const _collectorSaved = new Map();
  function cardSnapshot(slug) {
    const scope = slug && document.getElementById(`collector-${slug}`);
    if (!scope) return [];
    return Array.from(scope.querySelectorAll('.collector-input'), input => [input.dataset.config, input.value]);
  }
  function noteSavedCard(snapshot) {
    snapshot.forEach(([key, value]) => _collectorSaved.set(key, value));
  }

  function renderCollectors(meta, config) {
    const container = document.getElementById('collectors-container');
    if (!container) return;
    const pending = _pendingCollector;
    _pendingCollector = null;
    _collectorNames = Object.fromEntries((meta || []).map(col => [col.slug, col.name]));
    const head = document.getElementById('collectors-setup-head');
    if (!Array.isArray(meta)) {
      // The list did not load. An empty list would read as "no collectors".
      container.innerHTML = `<p class="text-fail">${escapeHtml(settingsLoadFailureMessage())}</p>`;
      if (head) head.textContent = '';
      settingsNote('collectors', null);
      return;
    }
    if (!meta.length) {
      container.innerHTML = `<p class="block-empty">${t('app.coll.none')}</p>`;
      if (head) head.textContent = '';
      settingsNote('collectors', { meta: [], config });
      return;
    }
    // What was typed and opened, so redrawing after a save of one card keeps
    // the others as the person left them.
    const typed = {};
    container.querySelectorAll('.collector-input').forEach(input => {
      const key = input.dataset.config;
      const baseline = _collectorSaved.has(key) ? _collectorSaved.get(key) : input.defaultValue;
      if (input.value !== baseline) typed[key] = input.value;
    });
    const disclosureStates = new Map(Array.from(container.querySelectorAll('details[id]'), d => [d.id, d.open]));
    _collectorMeta = meta;
    const states = meta.map(col => ({ col, state: collectorState(col, config) }));
    const setUp = states.filter(x => x.state !== 'none');
    const notSet = states.filter(x => x.state === 'none');
    if (head) head.innerHTML = setUp.length ? `${t('app.set.coll.set_up')} <span class="count">${setUp.length}</span>` : '';
    let html = setUp.length ? collectorsGridHtml(setUp.map(x => collectorHtml(x.col, config, x.state))) : '';
    if (notSet.length) {
      // With nothing set up yet, the list is the page: it starts open.
      html += `<details class="mini-disc coll-more" id="collectors-more"${setUp.length ? '' : ' open'}>
        <summary>${t('app.set.coll.not_set_up')} <span class="count">${notSet.length}</span>
          <span class="coll-more-names">· ${escapeHtml(notSet.map(x => x.col.name).join(', '))}</span></summary>
        ${collectorsGridHtml(notSet.map(x => collectorHtml(x.col, config, x.state)))}
      </details>`;
    }
    container.innerHTML = html;
    container.querySelectorAll('.collector-input').forEach(input => {
      if (Object.prototype.hasOwnProperty.call(typed, input.dataset.config)) input.value = typed[input.dataset.config];
    });
    container.querySelectorAll('details[id]').forEach(d => {
      if (disclosureStates.has(d.id)) d.open = disclosureStates.get(d.id);
    });
    mountCollectorsGrids(container);
    settingsNote('collectors', { meta, config });
    renderCredentialHealth();
    if (pending && document.getElementById('collector-' + pending)) {
      openCredentialModal(pending);
    } else if (!_collectorsRendered && /^#collector-[a-z0-9-]+$/.test(location.hash)) {
      // A link such as /settings#collector-ocean (the setup wizard's) opens that collector.
      openCollectorSection(location.hash.slice('#collector-'.length), { instant: true });
    }
    _collectorsRendered = true;
  }

  // After a save or a clear: the collectors and the health they feed, never
  // the whole page. loadSettings redrew every card and lost what was typed.
  //
  // Each refresh is numbered when it is sent, and only the newest one draws.
  // An older answer drawn last would put back values the person already
  // replaced, and saving that card again would send them to the server. The
  // saves that a dropped refresh was for are still in _collectorSaved.
  let _collectorReads = 0;
  function drawCollectors(meta, config) {
    // A list that did not load on a refresh: keep the one shown, so no card and
    // nothing typed is lost. The error line is for the first load only.
    const hasMeta = Array.isArray(meta);
    if (!hasMeta && _collectorMeta) toast(settingsLoadFailureMessage(), 'error');
    renderCollectors(hasMeta ? meta : _collectorMeta, config);
    if (!hasMeta && _collectorMeta) settingsNote('collectors', null);
    _collectorSaved.clear();
  }

  // { alerts: true } after a clear: the server dropped that login's alerts, so
  // the bell and the overview read them now, not at the next poll a minute
  // later. The alert read shares the health read and, sent after any poll on
  // its way, is never drawn over by that poll's older answer.
  async function loadCollectors(opts = {}) {
    const read = ++_collectorReads;
    const health = opts.alerts ? loadCredentialHealth() : null;
    if (health) loadCollectorAlerts({ health });
    try {
      const [config, meta] = await Promise.all([
        api('/api/config'),
        api('/api/collectors/meta').catch(() => null),
      ]);
      if (read !== _collectorReads) return;
      drawCollectors(meta, config);
      if (!health) loadCredentialHealth();
    } catch (err) {
      if (read !== _collectorReads) return;
      // Keep the cards as they are; the save itself already went through. The
      // cards may now be out of date, so the overview says the check failed.
      toast(settingsLoadFailureMessage(err), 'error');
      settingsNote('collectors', null);
    }
  }

  // "Expires soon" on the header of a collector Credential health flags.
  function markCollectorExpiry(rows) {
    const chips = new Map([...document.querySelectorAll('.collector-expiry')].map(el => [el, '']));
    for (const row of credentialForecasts(rows)) {
      const el = document.querySelector(`#collector-${CSS.escape(row.service)} .collector-expiry`);
      if (el) chips.set(el, credentialChip(row.status));
    }
    for (const [el, html] of chips) renderPollRegion(el, html);
  }

  // The server took the card (saved or cleared): empty each password field
  // that still holds what was sent, so a failed refresh cannot leave it there
  // for the next Save. A clear empties every field the same way, since the
  // server dropped them all. A newer edit stays. Records the result as saved.
  function emptySentPasswords(slug, sent, { cleared = false } = {}) {
    const scope = slug ? document.getElementById(`collector-${slug}`) : document;
    const liveByKey = new Map(
      scope ? Array.from(scope.querySelectorAll('.collector-input'), i => [i.dataset.config, i]) : [],
    );
    noteSavedCard(sent.map(([key, value]) => {
      const input = liveByKey.get(key);
      if (input && (cleared || input.type === 'password') && value && input.value === value) {
        input.value = '';
        return [key, ''];
      }
      return [key, value];
    }));
  }

  async function saveCollectorCredentials(slug) {
    const scope = slug ? document.getElementById(`collector-${slug}`) : document;
    if (!scope) return;
    const inputs = scope.querySelectorAll('.collector-input');
    const data = {};
    inputs.forEach(input => {
      const key = input.dataset.config;
      const val = input.value.trim();
      if (val) {
        data[key] = val;
      }
    });

    if (Object.keys(data).length === 0) {
      toast(t('app.coll.nothing'), 'warning');
      return;
    }

    // What the card holds as it is sent: the redraw resets only what is unchanged since.
    const sent = cardSnapshot(slug);
    try {
      await api('/api/config', { method: 'POST', body: { data } });
      emptySentPasswords(slug, sent);
      toast(t('app.coll.saved'), 'success');
      if (document.getElementById('collectors-container')) loadCollectors();
      else loadSettings();
      refreshAccountLinks();
    } catch (err) {
      toast(t('app.save_failed', { error: err.message }), 'error');
    }
  }

  async function clearServiceCredentials(slug, name) {
    // From Settings the question sits under the collector's buttons; from the
    // dashboard's credential dialog it is the browser's own.
    const foot = document.querySelector(`#collector-${CSS.escape(slug)} .coll-foot`);
    const asked = foot
      ? await inlineConfirm(foot, { title: t('app.coll.clear_confirm', { name }), ok: t('app.coll.clear') })
      : await askConfirm({ text: t('app.coll.clear_confirm', { name }), ok: t('app.coll.clear'), danger: true });
    if (!asked) return;
    const sent = cardSnapshot(slug);
    try {
      await api(`/api/config/${encodeURIComponent(slug)}`, { method: 'DELETE' });
      emptySentPasswords(slug, sent, { cleared: true });
      toast(t('app.coll.cleared', { name }), 'success');
      // The caller used to close the modal in a second inline call; folded in
      // here so the button declares one action rather than two.
      closeModal('cred-modal');
      if (document.getElementById('collectors-container')) loadCollectors({ alerts: true });
      else loadSettings();
      // A cleared account sign-in (referral.account_fields) can take a node
      // out of use: the panels on screen drop its account links now.
      refreshAccountLinks();
    } catch (err) {
      toast(t('app.coll.clear_failed', { error: err.message }), 'error');
    }
  }

  async function testCollectors() {
    const statusEl = document.getElementById('collector-save-status');
    if (statusEl) statusEl.textContent = t('app.coll.running');
    try {
      await api('/api/collect', { method: 'POST' });
      toast(t('app.coll.started'), 'success');
      if (statusEl) statusEl.textContent = t('app.coll.triggered');
    } catch (err) {
      toast(t('app.coll.failed', { error: err.message }), 'error');
      if (statusEl) statusEl.textContent = '';
    }
  }

  // -----------------------------------------------------------
  // Utility
  // -----------------------------------------------------------
  // Which currency formatCurrency will ACTUALLY label its result as.
  //
  // Not the same question as "what is the display currency": an unpriced token
  // is shown raw, and a display currency with no fiat rate falls back to USD.
  // Callers that want to avoid printing the same figure twice need the answer
  // to this, not to the simpler question — comparing against _displayCurrency
  // printed "24.90 USD (≈ $24.90)" whenever the rate was missing.
  function effectiveDisplayCurrency(nativeCurrency) {
    nativeCurrency = nativeCurrency || 'USD';
    const priced = nativeCurrency === 'USD'
      || (_exchangeRates.crypto_usd && _exchangeRates.crypto_usd[nativeCurrency]);
    if (!priced) return nativeCurrency;
    if (_displayCurrency !== 'USD' && _exchangeRates.fiat && _exchangeRates.fiat[_displayCurrency]) {
      return _displayCurrency;
    }
    return 'USD';
  }

  // digits 'whole' drops the cents only when the shown amount has none: $5 is
  // "$5", and the same bound in euros at 0.86 is "€4.30", never "€4".
  function formatCurrency(val, nativeCurrency, digits) {
    nativeCurrency = nativeCurrency || 'USD';
    const amount = parseFloat(val || 0);

    // Convert to USD first
    let usdAmount;
    if (nativeCurrency === 'USD') {
      usdAmount = amount;
    } else if (_exchangeRates.crypto_usd && _exchangeRates.crypto_usd[nativeCurrency]) {
      usdAmount = amount * _exchangeRates.crypto_usd[nativeCurrency];
    } else {
      // Unknown token with no rate — show raw value, in full: toFixed(2)
      // showed 0.000613902892 XMR as "0.00 XMR" whenever XMR had no price.
      // A code shows only the characters that the server accepts in one.
      const safeNative = String(nativeCurrency).replace(/[^A-Za-z0-9$._-]/g, '').slice(0, 32);
      return formatAmount(amount, nativeCurrency) + ' ' + safeNative;
    }

    // Convert USD to the display currency — but ONLY label it as the display
    // currency if a rate was actually applied.
    //
    // This used to stamp the display currency's symbol on an unconverted USD
    // figure whenever its rate was missing, so $24.90 rendered as "£24.90": not
    // a conversion, the same number wearing a different sign. Caught in a
    // browser against a freshly restarted server, which is exactly when it
    // bites — rates are fetched asynchronously, so on every page load before
    // they arrive EVERY figure on the dashboard was mislabelled, and a user
    // whose currency simply has no rate saw it permanently.
    let displayAmount = usdAmount;
    let currency = 'USD';
    if (_displayCurrency === 'USD') {
      currency = 'USD';
    } else if (_exchangeRates.fiat && _exchangeRates.fiat[_displayCurrency]) {
      displayAmount = usdAmount * _exchangeRates.fiat[_displayCurrency];
      currency = _displayCurrency;
    }
    // else: no rate, so the value stays in USD and says so.

    // 'whole' writes two decimals and drops them only when the formatter's own
    // rounding leaves both zero: 1.005 is "1.01", 4.999 is "5".
    const whole = digits === 'whole';
    const fractionDigits = whole ? 2 : (digits ?? 2);
    try {
      return new Intl.NumberFormat(undefined, {
        style: 'currency',
        currency,
        minimumFractionDigits: fractionDigits,
        maximumFractionDigits: fractionDigits,
        ...(whole ? { trailingZeroDisplay: 'stripIfInteger' } : {}),
      }).format(displayAmount);
    } catch {
      const text = displayAmount.toFixed(fractionDigits);
      // Intl does not know this code: show it the same way as above.
      const safeCode = String(currency).replace(/[^A-Za-z0-9$._-]/g, '').slice(0, 32);
      return (whole ? text.replace(/\.00$/, '') : text) + ' ' + safeCode;
    }
  }

  // Crypto token symbols that have (or map onto) CashPilot's cash-out guide.
  // Anchors match CashPilot-web's /cash-out/ row ids (#token-<lowercase>);
  // only the rows the deployed guide has get a link, or it opens nowhere.
  const CASHOUT_TOKENS = new Set([
    'BTC', 'XMR', 'MYST', 'STORJ', 'KAS', 'GRASS', 'SC',
  ]);

  function cashOutGuideLink(currency) {
    const sym = String(currency || '').trim().toUpperCase();
    if (!sym || !CASHOUT_TOKENS.has(sym)) return '';
    const href = `https://cashpilot.club/cash-out/#token-${encodeURIComponent(sym.toLowerCase())}`;
    return ` <a href="${href}" target="_blank" rel="noopener noreferrer" data-stop="1" class="cashout-guide-link" title="${escapeHtml(t('cashout.guide_title', { token: sym }))}">${escapeHtml(t('cashout.guide_link'))}</a>`;
  }

  function formatNative(val, currency) {
    if (!currency || currency === 'USD') return null;
    return formatAmount(parseFloat(val || 0), currency) + ' ' + currency;
  }

  // Fiat is USD plus every currency the rate table priced; a missing code is USD.
  function isFiatCurrency(currency) {
    const code = String(currency || 'USD').trim().toUpperCase();
    return code === 'USD' || Boolean(_exchangeRates.fiat && _exchangeRates.fiat[code]);
  }

  // A balance or payout in its own unit, without dropping a coin's small units.
  // Fiat keeps two decimals. Anything else (BTC, XMR, a provider's token) shows
  // at least eight decimals (one satoshi), and more for a small amount so that
  // eight significant digits show, up to twelve (one piconero). Trailing zeros
  // are trimmed back to two. toFixed(2) turned a 0.01599128 BTC payout into
  // "0.02", and toFixed(4) turned 0.000613902892 XMR into "0.0006". Same rule
  // as payouts.format_amount.
  function formatAmount(val, currency) {
    const amount = Number(val);
    if (isFiatCurrency(currency)) return amount.toFixed(2);
    const places = Number.isFinite(amount) && amount !== 0
      ? Math.min(12, Math.max(8, 7 - Math.floor(Math.log10(Math.abs(amount)))))
      : 8;
    return amount.toFixed(places).replace(/(\.\d\d\d*?)0+$/, '$1');
  }

  function setTextContent(id, text) {
    const el = document.getElementById(id);
    if (el) el.textContent = text;
  }

  function setChangeIndicator(id, pct) {
    const el = document.getElementById(id);
    if (!el) return;
    // null means the comparison was never computed — not "no change".
    // month_change used to be a hardcoded 0.0, so this rendered "+0.0%" in the
    // positive style forever, and `pct.toFixed` would now throw on the honest
    // null. Blank is the only truthful rendering of an unmeasured figure.
    if (pct === null || pct === undefined || Number.isNaN(Number(pct))) {
      el.textContent = '';
      el.className = 'stat-change';
      return;
    }
    const sign = pct >= 0 ? '+' : '';
    el.textContent = `${sign}${pct.toFixed(1)}%`;
    // Uncoloured on purpose: colour means state only, the sign says the direction.
    el.className = 'stat-change';
  }

  function debounce(fn, ms) {
    let timer;
    return (...args) => {
      clearTimeout(timer);
      timer = setTimeout(() => fn(...args), ms);
    };
  }

  // -----------------------------------------------------------
  // Notification bell (collector alerts)
  // -----------------------------------------------------------
  function initNotifications() {
    const toggle = document.getElementById('notify-toggle');
    const dropdown = document.getElementById('notify-dropdown');
    if (!toggle || !dropdown) return;

    toggle.addEventListener('click', (e) => {
      e.stopPropagation();
      dropdown.classList.toggle('open');
    });

    document.addEventListener('click', (e) => {
      if (e.target.closest('#notify-list a') || (!dropdown.contains(e.target) && e.target !== toggle)) {
        dropdown.classList.remove('open');
      }
    });

    // Settings starts its own initial read alongside its other checks.
    if (document.body.dataset.page !== 'settings') loadCollectorAlerts();
    setInterval(() => loadCollectorAlerts({ poll: true }), 60000);

    // Once per page load. The server refreshes daily; polling more often would
    // only re-read the same cached value.
    checkForUpdate();
  }

  // A newer release is available (CashPilot-w0ss).
  //
  // Four rules, and they are what keep this from being unwelcome:
  //   * SILENT when unknown. Offline, disabled, never-run, or a dev build all
  //     produce `known: false`, and an unknown state renders NOTHING -- never a
  //     spinner, an error, or a reassuring "up to date" it has not earned.
  //   * NEVER auto-updates. It tells you; you decide.
  //   * Paused for a WEEK after a dismissal (issue #715). Releases came up to
  //     seven a day, and a banner for each teaches the operator to dismiss it
  //     unread. A dismissal hides it for UPDATE_PAUSE_MS whatever new releases
  //     come, and a version once dismissed stays dismissed.
  //   * A SECURITY release shows at once, pause or not, until that release has
  //     itself been dismissed. The server marks it (state.security_latest) from
  //     a "### Security" section in the release notes, and only for a release
  //     build, so it shows even when the newest tag is unknown (a refused
  //     /releases/latest on a cold start).
  //   * The two dismissals are kept apart: the ordinary release and the
  //     security release each have their own key, and a version dismissed
  //     under either stays dismissed under both. They share one pause.
  const UPDATE_PAUSE_MS = 7 * 24 * 60 * 60 * 1000;

  async function checkForUpdate() {
    const banner = document.getElementById('update-banner');
    if (!banner) return;
    let state;
    try {
      state = await api('/api/update-status');
    } catch (err) {
      return; // Unknown. Say nothing at all.
    }
    if (!state) return;
    const security = state.security && state.security_latest ? state.security_latest : null;
    const ordinary = Boolean(state.known && state.latest && state.behind);
    if (!ordinary && !security) return;

    let dismissed = null;
    let dismissedAt = 0;
    let dismissedSecurity = null;
    try {
      dismissed = localStorage.getItem('cp-update-dismissed');
      dismissedAt = Number(localStorage.getItem('cp-update-dismissed-at')) || 0;
      dismissedSecurity = localStorage.getItem('cp-update-dismissed-security');
    } catch (err) {
      // private mode / storage disabled: just show it
    }
    // The newest security release only grows while this version runs, so one
    // that is not the dismissed one is newer than it. A release dismissed as an
    // ordinary one before the list named it a security fix stays dismissed.
    const showSecurity = Boolean(security) && security !== dismissedSecurity && security !== dismissed;
    if (!showSecurity) {
      if (!ordinary) return; // only a security patch, and it was dismissed
      if (dismissed === state.latest || dismissedSecurity === state.latest) return;
      // A stamp in the future (the clock moved back) does not pause anything.
      const age = Date.now() - dismissedAt;
      if (dismissedAt && age >= 0 && age < UPDATE_PAUSE_MS) return;
    }

    const shown = showSecurity ? security : state.latest;
    const text = document.getElementById('update-banner-text');
    const link = document.getElementById('update-banner-link');
    if (text) {
      text.textContent = showSecurity
        ? t('app.banner.update_security', { version: security, current: state.current })
        : t('app.banner.update', { latest: state.latest, current: state.current });
    }
    if (link) {
      link.href = `https://github.com/GeiserX/CashPilot/releases/tag/${encodeURIComponent(shown)}`;
    }
    banner.classList.toggle('update-banner-security', showSecurity);
    const dismiss = document.getElementById('update-banner-dismiss');
    if (dismiss) {
      dismiss.onclick = () => {
        banner.hidden = true;
        try {
          // Mark the release the banner named, under its own key: an older
          // security release dismissed here must not hide the newest plain
          // release for good, only for the week, and must not replace the
          // plain release the owner dismissed before.
          localStorage.setItem(showSecurity ? 'cp-update-dismissed-security' : 'cp-update-dismissed', shown);
          localStorage.setItem('cp-update-dismissed-at', String(Date.now()));
        } catch (err) {
          /* storage disabled: it will reappear next load, which is acceptable */
        }
      };
    }
    banner.hidden = false;
  }

  // The full ids and links of devices a provider says are not on the account.
  // The server sends them to the owner only; the notice text every role sees,
  // and every push, names each device by a masked suffix. A link is shown only
  // when it is https, so a bad catalog value never becomes a clickable URL.
  function notifyDevicesHtml(a) {
    if (!_isOwner || !Array.isArray(a.devices) || a.devices.length === 0) return '';
    const rows = a.devices.map(d => {
      const url = typeof d.url === 'string' && /^https:\/\//i.test(d.url) ? d.url : '';
      const link = url
        ? ` <a data-poll-key="${pollKey(a.kind || 'collector', a.platform, d.id)}" href="${escapeHtml(accountLink(null, url))}" target="_blank" rel="noopener noreferrer">${t('app.bell.add_to_account')}</a>`
        : '';
      return `<li><code>${escapeHtml(d.id)}</code>${link}</li>`;
    }).join('');
    const steps = a.device_steps ? `<div>${escapeHtml(a.device_steps)}</div>` : '';
    return `<div class="notify-item-devices">${steps}<ul>${rows}</ul></div>`;
  }

  let _collectorAlertRead = 0;
  async function loadCollectorAlerts(opts = {}) {
    const read = ++_attentionReads;
    // A reload after Done invalidates older reads immediately. A slow poll
    // can still draw until a newer response has arrived.
    if (!opts.poll) _collectorAlertRead = read;
    // A re-read below shares the health read already on its way.
    const health = opts.health || loadCredentialHealth(opts);
    let payload = null;
    try {
      const data = await api('/api/collector-alerts');
      if (typeof data?.collected === 'boolean' && Array.isArray(data.alerts)) payload = data;
    } catch { /* A failed read is published as unavailable. */ }
    if (read >= _collectorAlertRead && read >= _attentionDrawnRead) {
      _collectorAlertRead = read;
      settingsNote('alerts', payload);
      renderCollectorAlerts();
      renderCredentialHealth();
      if (payload) {
        const alerts = payload.alerts;
        refreshAttentionOnAlertChange(alerts, read);
      }
    } else if (read >= _collectorAlertRead) {
      // Only a newer services draw beat this read, and that draw never fills
      // the bell: read again, or the bell waits a whole poll (on "Loading" the
      // first time). Only a draw sent after the new read can beat it again.
      // It goes out now, not after the health read, which can be slow.
      return loadCollectorAlerts({ ...opts, poll: true, health });
    }
    await health;
  }

  // The badge exclusions the last good read carried, for a read that fails.
  let _badgeOffSeen = null;
  function renderCollectorAlerts() {
    const badge = document.getElementById('notify-badge');
    const list = document.getElementById('notify-list');
    if (!badge || !list) return;

    const { alerts: payload, health } = _settings;
    const serverAlerts = payload?.alerts || [];
    const attention = collectorAttention(serverAlerts, credentialForecasts(health));
    const alerts = serverAlerts.filter(a => !isCollectorProblem(a) || attention.get(a.platform)?.alert === a);
    const unavailable = payload === null || health === null;
    const unavailableHtml = unavailable ? `<div class="notify-empty">${t('app.bell.unavailable_text')}</div>` : '';
    // Reminders and forecasts do not imply the collection scheduler is running.
    const collected = payload ? payload.collected : undefined;
    const stale = collected && payload.collection_stale;
    const staleMins = Math.floor((payload?.last_run_age_seconds || 0) / 60);
    const collectionLine = stale
      ? `<div class="notify-empty">${t('app.bell.stale', { mins: staleMins })}</div>`
      : collected === false ? `<div class="notify-empty">${t('app.bell.never_ran')}</div>` : '';
    for (const { forecast: row } of attention.values()) {
      if (!row) continue;
      const field = row.fieldNames || t('app.bell.credential');
      const message = row.status === 'likely_expired'
        ? t('app.bell.cred_expired', { field }) : t('app.bell.cred_expiring', { field });
      alerts.push({
        kind: 'collector',
        category: 'expiring',
        platform: row.service,
        error: row.date ? `${message} · ${t('app.credh.expires_on', { date: row.date })}` : message,
      });
    }
    // Clear any muted "alerts unavailable" styling left over from a prior
    // failed poll now that the fetch succeeded.
    badge.style.background = '';
    badge.title = unavailable ? t('app.bell.unavailable') : '';
    if (payload) _badgeOffSeen = payload.badge_off || [];
    if (alerts.length) {
      // Settings > Notifications can leave kinds out of the number. The list
      // below still shows them: the choice changes what interrupts, not what
      // the bell holds.
      // A failed read keeps the last exclusions it knew; with none known it
      // shows the unavailable mark rather than a number that may count them.
      const badgeOff = _badgeOffSeen && new Set(_badgeOffSeen);
      const counted = badgeOff ? alerts.filter(a => !badgeOff.has(a.kind || 'collector')) : [];
      badge.style.display = counted.length || unavailable ? '' : 'none';
      badge.textContent = counted.length || (unavailable ? '?' : '');
      if (!counted.length && unavailable) badge.style.background = 'var(--text-muted)';
      // A bell full of nothing but forecasts is advice, not an incident: mute
      // the badge so a healthy install with an ageing cookie is not shown the
      // same red count as a broken one.
      // Reminders are advice too, until a date reaches its last safe day. A stale
      // collection is never advice.
      if (!stale && counted.length && counted.every(a => a.category === 'expiring' || (a.kind === 'reminder' && a.category !== 'claim' && a.stage !== 'd0' && a.stage !== 'closing' && a.stage !== 'overdue'))) {
        badge.style.background = 'var(--text-muted)';
      }
      // A payout is a question, not a fault. Rendering it with the warning
      // triangle and an "Update credentials" button would tell the user
      // something is broken at the exact moment they got paid.
      const WARNING_ICON = '<path d="M10.29 3.86L1.82 18a2 2 0 001.71 3h16.94a2 2 0 001.71-3L13.71 3.86a2 2 0 00-3.42 0z"/><line x1="12" y1="9" x2="12" y2="13"/><line x1="12" y1="17" x2="12.01" y2="17"/>';
      const PAYOUT_ICON = '<circle cx="12" cy="12" r="10"/><path d="M12 6v12M15 9.5a2.5 2.5 0 00-2.5-1.5h-1a2 2 0 000 4h1a2 2 0 010 4h-1A2.5 2.5 0 019 14.5"/>';
      // A notice is a caveat about a reading that WORKED — "this figure is
      // withdrawable balance only", not "this is broken". Same reasoning as the
      // payout case above: the warning triangle and an "Update credentials"
      // button would tell the user something is wrong and point them at the one
      // action that cannot help.
      const NOTICE_ICON = '<circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/>';
      // A dated reminder (docs/reminders.md): a calendar, never a fault.
      const REMINDER_ICON = '<rect x="3" y="4" width="18" height="18" rx="2"/><line x1="16" y1="2" x2="16" y2="6"/><line x1="8" y1="2" x2="8" y2="6"/><line x1="3" y1="10" x2="21" y2="10"/>';
      renderPollRegion(list, collectionLine + alerts.map(a => {
        const isPayout = a.kind === 'payout';
        // A quiet balance is a heads-up, not a fault, and no credential fixes it.
        const isQuiet = a.kind === 'flatline' && a.platform !== 'flatline check';
        const isNotice = a.kind === 'notice' || isQuiet;
        // A stopped container: the fix is starting it, never a credential.
        const isContainer = a.kind === 'container';
        // Recorded as deployed and no box runs it: redeploy or forget, never a credential.
        const isMissing = a.kind === 'missing';
        // The provider turned the account off: no credential or restart fixes it.
        const isDisabled = a.kind === 'account_disabled';
        // What an earner did on the network (the Activity page): no credential fixes it.
        const isActivity = (a.kind || '').startsWith('activity_');
        // A proxy reached its traffic cap: the fix is on the fleet page, never a credential.
        const isProxyCap = a.kind === 'proxy_cap';
        // A proxied copy or its tunnel is gone or down: start or re-add it on the fleet page.
        const isProxied = a.kind === 'proxied';
        // A worker that cannot reach Docker: the fix is on that machine, never a credential.
        const isDocker = a.kind === 'docker';
        // A running copy that carries almost no traffic: look at it, never a credential.
        const isStall = a.kind === 'stall';
        // An app image update that was undone, failed or waits (app/image_updates.py): see the Fleet page.
        const isImageUpdate = a.kind === 'image_update';
        // Data retention stopped because a purge would change a report (main._run_data_retention): no credential fixes it.
        const isRetention = a.kind === 'retention';
        // A catalog deadline or the yearly tax export (main._reminder_bell): act on the provider's page.
        const isReminder = a.kind === 'reminder';
        const isDeadline = isReminder && a.category === 'deadline';
        const isTaxExport = isReminder && a.category === 'tax_export';
        // Auto-claim stopped and waits for the owner (claims_router.bell): not advice, a stop.
        const isClaimPause = isReminder && a.category === 'claim';
        const deadlineWarning = isDeadline && (a.stage === 'd0' || a.stage === 'closing' || a.stage === 'overdue');
        // The collector category supplies the message and icon. The shared
        // reduction supplies the action for the winning collector problem.
        const category = a.category || '';
        const isTransient = category === 'transient';
        const isShape = category === 'shape';
        const isAuth = category === 'auth';
        const isExpiring = category === 'expiring';
        // A build waiting for the owner is news, not a fault.
        const isWaiting = isImageUpdate && category === 'notice';
        const icon = isReminder ? REMINDER_ICON : isPayout ? PAYOUT_ICON : isWaiting ? NOTICE_ICON : (isNotice || isTransient) ? NOTICE_ICON : WARNING_ICON;
        const suffix = isDeadline ? t('app.bell.s.deadline')
          : isClaimPause ? t('claims.bell.needs_you')
          : isTaxExport ? t('app.bell.s.taxes')
          : isPayout ? t('app.bell.s.payout')
          : isActivity ? (a.kind === 'activity_spike' ? t('app.bell.s.unusual_hour') : t('app.bell.s.network'))
          : isContainer ? t('app.bell.s.not_running')
          : isProxyCap ? t('app.bell.s.traffic_cap')
          : isProxied ? t('app.bell.s.proxied_down')
          : isDocker ? t('app.bell.s.docker')
          : isStall ? t('app.bell.s.stall')
          : isImageUpdate ? t('app.bell.s.image_update')
          : isRetention ? t('app.bell.s.retention')
          : isDisabled ? t('app.bell.s.disabled')
          : isMissing ? (a.everywhere === false ? t('app.bell.s.gone_from_box') : a.everywhere ? t('app.bell.s.runs_nowhere') : t('app.bell.s.missing'))
          : isQuiet ? t('app.bell.s.quiet')
          : isNotice ? t('app.bell.s.note')
          : isAuth ? (a.never_read ? ` — ${t('claims.result.auth')}` : t('app.bell.s.auth'))
          : isExpiring ? t('app.bell.s.expiring')
          : isTransient ? t('app.bell.s.transient')
          : isShape ? t('app.bell.s.shape')
          : '';
        const muted = isNotice || isTransient || isWaiting || (isReminder && !deadlineWarning && !isClaimPause);
        // The deadline line reads as on Money waiting: what, by when, and why a day early.
        const msg = isDeadline ? [a.error, obligationWhen(a), obligationCloses(a)].filter(Boolean).join(' · ') : a.error;
        const collectorAction = isCollectorProblem(a) ? attention.get(a.platform)?.action : null;
        const showFix = !isPayout && !isNotice && !isTransient && !isShape && _isOwner
          && !isContainer && !isMissing && !isActivity && !isProxyCap
          && !isStall && !isImageUpdate && !isProxied && !isDocker && !isReminder && !isRetention
          && (collectorAction === 'credentials' || collectorAction === null);
        const key = isDeadline ? pollKey('reminder', a.slug, a.rule, a.occurrence)
          : pollKey(a.kind || 'collector', a.focus_id ?? a.platform, isExpiring ? 'forecast' : '');
        return `
        <div class="notify-item" data-poll-key="${key}" data-platform="${escapeHtml(a.platform)}" data-kind="${escapeHtml(a.kind || 'collector')}"${category ? ` data-category="${escapeHtml(category)}"` : ''}>
          <div class="notify-item-icon${muted ? ' muted' : ''}">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">${icon}</svg>
          </div>
          <div class="notify-item-body">
            <div class="notify-item-platform">${escapeHtml(a.platform)}${suffix}</div>
            <div class="notify-item-msg" title="${escapeHtml(msg)}">${escapeHtml(msg)}</div>
            ${notifyDevicesHtml(a)}
          </div>
          ${isDeadline && webLink(a.url) ? `<a class="btn btn-ghost btn-sm" href="${escapeHtml(accountLink(null, a.url))}" target="_blank" rel="noopener noreferrer">${t('app.obl.open', { name: escapeHtml(a.platform) })}</a>` : ''}
          ${isDeadline && a.can_done && _canWrite ? `<button class="btn btn-ghost btn-sm" data-action="obligationDone" data-stop="1" data-a1="${escapeHtml(a.slug)}" data-a2="${escapeHtml(a.rule)}" data-a3="${escapeHtml(a.occurrence)}">${t('app.obl.done')}</button>` : ''}
           ${isClaimPause ? `<a class="btn btn-ghost btn-sm" href="${globalThis.CP_BASE || ''}/#daily-rewards">${t('app.es.open_dashboard')}</a>` : ''}
          ${isTaxExport ? `<a class="btn btn-ghost btn-sm" href="${escapeHtml((globalThis.CP_URL || (p => p))(a.url))}">${t('app.bell.tax_open')}</a>` : ''}
          ${isTaxExport && webLink(a.doc) ? `<a class="btn btn-ghost btn-sm" href="${escapeHtml(webLink(a.doc))}" target="_blank" rel="noopener">${t('app.bell.tax_guide')}</a>` : ''}
          ${isTaxExport && _isOwner ? `<button class="btn btn-ghost btn-sm" data-action="taxReminderDone" data-stop="1">${t('app.bell.dismiss')}</button>` : ''}
          ${showFix ? `<button class="btn btn-ghost btn-sm" data-action="openCredentialModal" data-stop="1" data-a1="${escapeHtml(a.platform)}">${isAuth ? t('app.bell.fix_credential') : t('app.credh.update')}</button>` : ''}
          ${collectorAction === 'dashboard' ? `<a class="btn btn-ghost btn-sm" href="${globalThis.CP_BASE || ''}/#${disabledAccountAnchor(a.platform)}">${t('app.es.open_dashboard')}</a>` : ''}
          ${isDocker ? `<a class="btn btn-ghost btn-sm" href="${DOCKER_LOST_DOC}" target="_blank" rel="noopener">${t('app.how_to_fix')}</a>` : ''}
          ${isImageUpdate ? `<a class="btn btn-ghost btn-sm" href="${globalThis.CP_BASE || ''}/fleet#fleet-updates">${t('app.open')}</a>` : ''}
        </div>
      `;
      }).join('') + unavailableHtml);
      return;
    }

    badge.style.display = unavailable ? '' : 'none';
    badge.textContent = unavailable ? '?' : '';
    let html = collectionLine;
    if (unavailable) {
      badge.style.background = 'var(--text-muted)';
      html += unavailableHtml;
    } else if (!html && (!payload || health === undefined)) {
      html = `<div class="notify-empty">${t('settings.loading')}</div>`;
    } else if (!html) {
      html = `<div class="notify-empty">${t('app.bell.healthy')}</div>`;
    }
    renderPollRegion(list, html);
  }

  function openCollectorSection(platform, opts = {}) {
    const details = document.getElementById('collector-' + platform);
    if (!details) return;
    // A collector that is not set up sits inside the "Not set up" fold.
    const fold = details.closest('#collectors-more');
    if (fold) fold.open = true;
    details.open = true;
    const grid = details.closest('.collectors-grid');
    if (grid) layoutCollectorsGrid(grid);
    details.scrollIntoView({ behavior: opts.instant ? 'auto' : 'smooth', block: 'center' });
    details.classList.add('highlight-flash');
    setTimeout(() => details.classList.remove('highlight-flash'), 2000);
  }

  // -----------------------------------------------------------
  // Currency selector (settings page)
  // -----------------------------------------------------------
  function partitionFiatCodes(fiat) {
    const codes = Object.keys(fiat).sort();
    const popular = ['USD', 'EUR', 'GBP', 'JPY', 'CAD', 'AUD', 'CHF', 'CNY', 'INR', 'BRL', 'MXN', 'PLN', 'SEK', 'NOK', 'DKK', 'CZK', 'HUF', 'RON'];
    return [popular.filter(code => codes.includes(code)), codes.filter(code => !popular.includes(code))];
  }

  async function populateCurrencyDropdown() {
    const select = document.getElementById('settings-currency');
    if (!select) return;

    await loadExchangeRates();
    const [popular, remaining] = partitionFiatCodes(_exchangeRates.fiat || {});
    const options = [];

    for (const code of popular) {
      options.push(`<option value="${escapeHtml(code)}"${code === _displayCurrency ? ' selected' : ''}>${escapeHtml(code)}</option>`);
    }

    if (remaining.length > 0) {
      options.push('<option disabled>──────────</option>');
      for (const code of remaining) {
        options.push(`<option value="${escapeHtml(code)}"${code === _displayCurrency ? ' selected' : ''}>${escapeHtml(code)}</option>`);
      }
    }

    select.innerHTML = options.join('');
    select.addEventListener('change', () => {
      _displayCurrency = select.value;
      localStorage.setItem('cp-display-currency', select.value);
      toast(t('app.currency.set', { code: select.value }), 'success');
      // The fiat half of the staleness notice depends on which currency is being
      // read, so it has to be recomputed when that changes.
      renderStaleRateNotice();
      const topbarSelect = document.getElementById('topbar-currency');
      if (topbarSelect) topbarSelect.value = select.value;
      // The header total was drawn in the old currency; nothing else redraws it here.
      loadTopbarEarnings();
    });
  }

  // -----------------------------------------------------------
  // Init on DOMContentLoaded
  // -----------------------------------------------------------
  // -----------------------------------------------------------
  // Theme
  // -----------------------------------------------------------
  // The built-in themes (app/themes.json), picked in the avatar menu by any
  // signed-in role. The choice is saved to the account. The server writes it
  // into <html data-theme> on every signed-in page, so that page paints it from
  // the first frame on any browser; the pre-paint script
  // (templates/_theme_prepaint.html) mirrors it into localStorage 'cp-theme'
  // for the sign-in pages and leaves the list in window.CP_THEMES.
  function themeConfig() {
    return window.CP_THEMES || {ids: [], default: null};
  }

  function currentTheme() {
    const theme = document.documentElement.getAttribute('data-theme');
    const cfg = themeConfig();
    return cfg.ids.includes(theme) ? theme : cfg.default;
  }

  function applyTheme(theme) {
    if (!themeConfig().ids.includes(theme)) return;
    document.documentElement.setAttribute('data-theme', theme);
    // Blocked storage throws; the account still keeps the choice.
    try { localStorage.setItem('cp-theme', theme); } catch (e) { /* storage blocked */ }
    document.querySelectorAll('[data-theme-choice]').forEach(b => {
      b.setAttribute('aria-pressed', String(b.dataset.themeChoice === theme));
    });
  }

  let themeSave = Promise.resolve();

  function chooseTheme(theme) {
    applyTheme(theme);
    // Persist in selection order, even if an earlier request is slow.
    themeSave = themeSave.then(() => api('/api/preferences', { method: 'POST', body: { theme } }))
      .catch(err => toast(t('app.theme.not_saved', { error: err.message }), 'error'));
  }

  function initThemePicker() {
    applyTheme(currentTheme());
    document.querySelectorAll('[data-theme-choice]').forEach(b => {
      b.addEventListener('click', () => chooseTheme(b.dataset.themeChoice));
    });
  }

  function initAvatarDropdown() {
    const toggle = document.getElementById('avatar-toggle');
    const dropdown = document.getElementById('avatar-dropdown');

    // Submit the change-password modal on Enter from any of its fields.
    ['chpw-current', 'chpw-new', 'chpw-confirm'].forEach(id => {
      const el = document.getElementById(id);
      if (el) {
        el.addEventListener('keydown', (e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            submitPasswordChange();
          }
        });
      }
    });

    if (!toggle || !dropdown) return;
    toggle.addEventListener('click', (e) => {
      e.stopPropagation();
      dropdown.classList.toggle('open');
    });
    document.addEventListener('click', (e) => {
      if (!dropdown.contains(e.target) && e.target !== toggle) {
        dropdown.classList.remove('open');
      }
    });
    // Escape closes the menu too, and gives the focus back to its button.
    document.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape' || !dropdown.classList.contains('open')) return;
      dropdown.classList.remove('open');
      if (dropdown.contains(document.activeElement) || document.activeElement === toggle) toggle.focus();
    });
  }

  async function initTopbarCurrency() {
    const select = document.getElementById('topbar-currency');
    if (!select) return;
    await loadExchangeRates();
    const fiatCodes = Object.keys(_exchangeRates.fiat || {}).sort();
    const popular = ['USD', 'EUR', 'GBP', 'JPY', 'CAD', 'AUD', 'CHF'];
    const popularSet = new Set(popular);
    select.innerHTML = '';
    for (const code of popular) {
      if (_exchangeRates.fiat[code] !== undefined) {
        const opt = document.createElement('option');
        opt.value = code; opt.textContent = code;
        select.appendChild(opt);
      }
    }
    const rest = fiatCodes.filter(c => !popularSet.has(c));
    if (rest.length && popular.length) {
      const sep = document.createElement('option');
      sep.disabled = true; sep.textContent = '---';
      select.appendChild(sep);
    }
    for (const code of rest) {
      const opt = document.createElement('option');
      opt.value = code; opt.textContent = code;
      select.appendChild(opt);
    }
    select.value = _displayCurrency;
    select.addEventListener('change', () => {
      _displayCurrency = select.value;
      localStorage.setItem('cp-display-currency', select.value);
      renderStaleRateNotice();
      // Re-render dashboard if on that page
      if (document.body.dataset.page === 'dashboard') {
        loadDashboardStats();
        loadServicesTable();
        loadUsagePanel();
        refreshPayoutQueueCurrency();
      } else {
        // loadDashboardStats redraws the header total; other pages must ask.
        loadTopbarEarnings();
      }
      // The catalog's estimates are drawn in the display currency too.
      if (document.body.dataset.page === 'catalog') filterCatalog();
      // Also sync settings page dropdown if present
      const settingsSelect = document.getElementById('settings-currency');
      if (settingsSelect) settingsSelect.value = select.value;
    });
  }

  document.addEventListener('DOMContentLoaded', () => {
    initSidebar();
    initThemePicker();
    initNotifications();
    initAvatarDropdown();

    // Detect or restore display currency preference
    _displayCurrency = localStorage.getItem('cp-display-currency') || detectDefaultCurrency();
    initTopbarCurrency();

    // Load topbar earnings on every page
    loadTopbarEarnings();

    const page = document.body.dataset.page;
    switch (page) {
      case 'dashboard':
        loadDashboard();
        break;
      case 'setup':
        initWizard();
        break;
      case 'catalog':
        loadCatalog();
        initCatalogFilters();
        break;
      case 'settings': {
        initSettingsIndex();
        loadSettings();
        // Once, here, not in loadSettings: a credential save or clear calls
        // loadSettings again, and that must not redraw unsaved Notifications edits.
        loadNotifications();
        loadSupporterKey();
        const restoreFile = document.getElementById('restore-file');
        if (restoreFile) restoreFile.addEventListener('change', restoreFileChanged);
        // Auto-open collector section if ?highlight= param present
        const hl = new URLSearchParams(window.location.search).get('highlight');
        if (hl) setTimeout(() => openCollectorSection(hl), 300);
        break;
      }
    }
  });

  // -----------------------------------------------------------
  // Public API
  // -----------------------------------------------------------
  // The frontend had NO date formatting of any kind — grep for toLocaleString,
  // toLocaleDateString or `new Date(` across app.js and fleet.html returned zero
  // hits — so every timestamp reached the user as whatever the server
  // serialised. The DB writes datetime('now'), which SQLite produces in UTC, and
  // it was rendered raw and unlabelled: a viewer in CEST read a worker that
  // heartbeated five minutes ago as two hours stale, right next to the words
  // "This host is not reachable" and one click from Remove (CashPilot-2dh).
  function fmtTimestamp(value) {
    if (!value) return { text: t('app.time.never'), title: '' };
    // SQLite's "YYYY-MM-DD HH:MM:SS" carries no zone designator, so Date.parse
    // treats it as LOCAL time and silently shifts it. Say UTC explicitly.
    const iso = String(value).trim().replace(' ', 'T');
    const parsed = new Date(/[Zz]|[+-]\d{2}:?\d{2}$/.test(iso) ? iso : `${iso}Z`);
    if (Number.isNaN(parsed.getTime())) {
      // Unparseable is not a licence to invent a time. Show what we were given.
      return { text: String(value), title: t('app.time.unreadable') };
    }
    return { text: parsed.toLocaleString(), title: t('app.ids.utc', { time: value }) };
  }

  return {
    api,
    loadTopbarEarnings,
    partitionFiatCodes,
    checkForUpdate,
    toast,
    openModal,
    closeModal,
    closeAllModals,
    loadEarningsChart,
    openShareCard,
    downloadShareCard,
    loadUsagePanel,
    setUsageDays,
    restartService,
    stopService,
    stopEverywhere,
    removeEverywhere,
    startService,
    removeService,
    forgetDeployment,
    viewLogs,
    stopLogPolling,
    toggleLogWrap,
    deployService,
    copyText,
    inviteFriend,
    toggleWizardService,
    wizardNext,
    wizardPrev,
    openServiceDetail,
    addToBrowser,
    loadDetailLogs,
    saveCollectorCredentials,
    loadCollectors,
    testCollectors,
    saveEnvSettings,
    toggleEnvSecret,
    filterCatalog,
    refreshServices,
    openClaimModal,
    loadServicesTable,
    toggleInstances,
    deployServiceToWorkers,
    redeployWithImage,
    redeployOnWorker,
    redeployWithValues,
    renameDevices,
    openCustomServiceEditor,
    saveCustomService,
    addCustomEnvRow,
    removeCustomEnvRow,
    redeployCustomService,
    deleteCustomService,
    removeCustomFromBox,
    ignoreDrift,
    workerAction,
    loadWorkerLogs,
    openCredentialModal,
    saveCredentialModal,
    clearServiceCredentials,
    openChangePasswordModal,
    submitPasswordChange,
    loadPayoutQueue,
    loadCredentialHealth,
    loadIdentities,
    revealIdentity,
    copyIdentity,
    forgetIdentity,
    openIdentityChange,
    closeIdentityChange,
    changeIdentity,
    openIdentityForm,
    closeIdentityForm,
    addIdentity,
    exportIdentities,
    loadEncryptionKey,
    toggleEncryptionKeyMove,
    revealEncryptionKey,
    copyEncryptionKey,
    hideEncryptionKey,
    removeEncryptionKeyCopy,
    saveSupporterKey,
    removeSupporterKey,
    encryptionKeyStatusHtml,
    loadEarnerSecrets,
    earnerSecretsHtml,
    toggleEarnerSteps,
    switchEarnerSecrets,
    toggleSettingsIndex,
    openCollectorSection,
    openEncryptionKeyMove,
    // Exposed for import.js, which runs on the Settings page: its count joins the
    // index, and its Forget asks in place like the other removals there.
    settingsNote,
    inlineConfirm,
    // The one yes/no dialog, for the templates' own scripts (fleet, activity).
    askConfirm,
    checkRestoreFile,
    submitRestore,
    pickPreviousIdentity,
    useIdentity,
    walletChoice,
    revealWalletSeed,
    loadPayoutProgress,
    loadDeployRisk,
    confirmPayout,
    rejectPayout,
    starPromptDone,
    obligationDone,
    obligationSnooze,
    obligationMute,
    obligationUnmute,
    claimRewardOpen,
    claimRewardCall,
    claimRewardCheck,
    claimRewardMark,
    claimRewardResume,
    claimRewardAuto,
    taxReminderDone,
    saveNotifications,
    notifyPreset,
    notifyChanged,
    notifyMarkUnsaved,
    notifyDay,
    notifyUnmute,
    runSelfUpdate,
    // Exposed for import.js, so a deploy from an import asks the same
    // preflight question as every other deploy.
    confirmPreflight: _confirmPreflight,
    // Exposed for fleet.html, which rendered running costs with a bare
    // Number(v).toFixed(2) — no unit at all, on figures that mixed USD earnings
    // with a tariff in the user's own currency. The API is canonical USD now,
    // and this is the one place that knows the viewer's display currency.
    formatCurrency,
    // The viewer's display currency, for the Fleet rent field when no tariff
    // currency is set.
    displayCurrency: () => _displayCurrency,
    // Shared, so the next timestamp added does not repeat CashPilot-2dh.
    fmtTimestamp,
    brk,
  };
})();
