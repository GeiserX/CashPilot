// The Settings page for settings_collectors.test.ts.
//
// The real renderCollectors, saveCollectorCredentials, loadUpdateCard and
// renderSettingsOverview from app.js, with a small fake DOM in place of the
// page: it reads the inputs and the <details> out of the HTML the code writes.
import { APP_JS, cut, escapeHtml, lift, read, t } from './web.ts';

const src = read(APP_JS);

// What a scenario reaches of app.js.
const CP_NAMES = [
  'renderCollectors', 'saveCollectorCredentials', 'clearServiceCredentials', 'loadUpdateCard', 'selectUpdateWorker',
  'runSelfUpdate', 'inlineConfirm', 'renderSettingsOverview', 'settingsOverview', 'loadCredentialHealth',
  'loadSettings', 'loadCollectorAlerts', 'openCredentialModal',
  'setDrawnRead: r => { _attentionDrawnRead = r; }',
  'setReader: v => { _isReader = v; }',
  'advanceAttentionRead: () => ++_attentionReads',
  'settings: _settings',
];

/** Plays one scenario on a fresh page and returns what it saw. */
export async function playSettings(scenario: string): Promise<any> {
  const unescape = s => s.replace(/&quot;/g, '"').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');
  const attr = (tag, name) => { const m = tag.match(new RegExp(`\\s${name}="([^"]*)"`)); return m ? unescape(m[1]) : null; };

  // The page: the collectors container parses what is written into it.
  function makeContainer() {
    const box = { inputs: [], details: [], expiry: [], html: '' };
    Object.defineProperty(box, 'innerHTML', {
      get() { return box.html; },
      set(html) {
        box.html = html; box.inputs = []; box.details = []; box.expiry = [];
        const stack = [];
        for (const m of html.matchAll(/<details\b[^>]*>|<\/details>|<input\b[^>]*>|<span class="collector-expiry">/g)) {
          const tag = m[0];
          if (tag === '</details>') { stack.pop(); continue; }
          if (tag.startsWith('<span')) { box.expiry.push({ innerHTML: '', parents: [...stack] }); continue; }
          if (tag.startsWith('<details')) {
            const d = { id: attr(tag, 'id'), open: /\sopen(\s|>|=)/.test(tag), parents: [...stack] };
            box.details.push(d); stack.push(d); continue;
          }
          const value = attr(tag, 'value') || '';
          const parents = [...stack];
          box.inputs.push({
            type: attr(tag, 'type') || 'text',
            dataset: { config: attr(tag, 'data-config') }, value, defaultValue: value,
            closest: sel => parents.slice().reverse().find(d => `#${d.id}` === sel) || null,
          });
        }
      },
    });
    box.querySelectorAll = sel => {
      if (sel === '.collector-input') return box.inputs;
      if (sel === 'details[id]') return box.details.filter(d => d.id);
      return [];
    };
    box.querySelector = sel => box.details.find(d => `#${d.id}` === sel) || null;
    box.addEventListener = () => {};
    return box;
  }
  const container = makeContainer();
  const elements = {};
  const el = id => (elements[id] ||= { id, hidden: false, textContent: '', innerHTML: '', className: '', style: {},
    classes: new Set(), classList: { toggle(c, on) { on ? elements[id].classes.add(c) : elements[id].classes.delete(c); } } });
  const document: any = {
    readyState: 'complete', cookie: '',
    getElementById(id) {
      if (id === 'collectors-container') return container;
      if (id.startsWith('collector-') && id !== 'collector-last') {
        const d = container.details.find(x => x.id === id);
        return d ? { querySelectorAll: () => container.inputs.filter(i => i.closest(`#${id}`)) } : null;
      }
      return el(id);
    },
    querySelector: sel => {
      const m = sel.match(/^#(collector-[a-z0-9-]+) \.collector-expiry$/);
      return m ? container.expiry.find(x => x.parents.some(d => d.id === m[1])) || null : null;
    },
    querySelectorAll: sel => (sel === '[data-idx-status]' ? idxEls : sel === '.collector-expiry' ? container.expiry : []),
  };
  const idxEls = ['set-attention', 'set-about'].map(k => ({ dataset: { idxStatus: k }, textContent: '', className: '' }));
  const location: any = { hash: '' };
  // Each scenario sets these two: how the yes/no dialog is answered, and the page's MutationObserver.
  let answerAsk: (text: string) => boolean;
  let Observer: any;

  let config = {};
  let meta = [];
  const posted = [];
  const deferred = {};
  const updateInfo = [];
  const notes = [];
  const toasts = [];
  // When set, a read answers only when the test says so, with what the server held when it was asked.
  let deferConfig = false;
  const configWaits = [];
  let alertsPayload = { collected: true, last_run_age_seconds: 30, collection_stale: false, alerts: [] };
  let draftsCalls = 0;
  let failPost = false;
  let failDelete = false;
  const deleted = [];
  let workersFail = false;
  let alertsFail = false;
  let envAnswer = [];
  let workersWait;
  let alertsWait;
  // When set, a POST waits until the test settles it.
  let deferPost = false;
  const postWaits = [];
  let deferHealth = false;
  let healthAnswer = null;
  const healthWaits = [];
  let healthAsked = 0;
  async function api(url, opts = {}) {
    if (url === '/api/config' && opts.method === 'POST' && failPost) throw new Error('500');
    if (url === '/api/config' && opts.method === 'POST' && deferPost) {
      return new Promise((r, j) => postWaits.push({ ok: () => r({}), fail: () => j(new Error('500')) }));
    }
    if (url === '/api/config' && opts.method === 'POST') { posted.push(opts.body.data); Object.assign(config, opts.body.data); return {}; }
    if (url.startsWith('/api/config/') && opts.method === 'DELETE') {
      if (failDelete) throw new Error('500');
      const slug = url.slice('/api/config/'.length);
      deleted.push(slug);
      Object.keys(config).filter(k => k.startsWith(`${slug}_`)).forEach(k => delete config[k]);
      return {};
    }
    if (url === '/api/config') {
      const snap = JSON.parse(JSON.stringify(config));
      return deferConfig ? new Promise((r, j) => { const w = () => r(snap); w.fail = () => j(new Error('401')); configWaits.push(w); }) : snap;
    }
    if (url === '/api/env-info') {
      if (envAnswer === null) throw new Error('502');
      return envAnswer;
    }
    if (url === '/api/collector-alerts') {
      if (alertsFail) throw new Error('502');
      if (alertsWait) return alertsWait;
      return JSON.parse(JSON.stringify(alertsPayload));
    }
    if (url === '/api/credentials/health') {
      healthAsked += 1;
      if (healthAnswer) return healthAnswer();
      return deferHealth ? new Promise(r => healthWaits.push(r)) : [];
    }
    if (url === '/api/collectors/meta') { if (meta === null) throw new Error('down'); return meta; }
    if (url === '/api/workers') {
      if (workersFail) throw new Error('502');
      if (workersWait) return workersWait;
      return [{ id: 1, name: 'box-a' }, { id: 2, name: 'box-b' }];
    }
    if (url.startsWith('/api/update-info')) return new Promise(r => { deferred[url] = r; });
    if (url === '/api/update?worker_id=2') { posted.push(url); return {}; }
    throw new Error(`unexpected ${url}`);
  }
  const polling = cut(src, '  const _pollMarkup = new WeakMap();', '  function sanitizeHint(');
  const forecasts = cut(src, '  const CREDENTIAL_STATUS = {', '  // The status chip of one credential');
  const earner = cut(src, "  // The fleet's totals: earners whose passwords", '  let _earnerRows = [];');
  const overview = cut(src, '  // "a", "a and b", "a, b and c"', '  // The attention rows as HTML.');
  const render = cut(src, '  function renderSettingsOverview()', '  // The index: which section is on screen');
  const collectors = cut(src, '  function collectorHtml(', '  async function clearServiceCredentials');
  const clearCreds = cut(src, '  async function clearServiceCredentials', '  async function testCollectors(');
  const update = cut(src, '  let updateCardWorkerId = null;', '  // The URL comes from the worker');
  const runUpdate = cut(src, '  async function runSelfUpdate()', '  function renderEnvVars(');
  const env = cut(src, '  function renderEnvVars(', '  function toggleEnvSecret(');
  const confirmInline = cut(src, '  let _closeInlineConfirm = null;', '  let _settingsEnvReads = 0;');
  const failure = cut(src, '  function settingsLoadFailureMessage(', '  // --- About & Updates (issue #342)');
  const settingsLoad = cut(src, '  let _settingsEnvReads = 0;', '  // --- Device ids');
  const health = cut(src, '  let _healthReads = 0;', '  // --- The Settings overview: attention block');
  const bell = cut(src, '  let _collectorAlertRead = 0;', '  function openCollectorSection(');
  const credModal = cut(src, '  let _collectorMetaCache = null;', '    openModal(\'cred-modal\');');
  const body = `
    const _isOwner = true;
    let _isReader = false;
    const _settings = {};
    let _collectorNames = {};
    const sanitizeHint = h => h;
    const credentialChip = () => 'CHIP';
    const populateCurrencyDropdown = () => {};
    const loadIdentities = () => {};
    const loadEncryptionKey = () => {};
    const loadEarnerSecrets = () => {};
    let _attentionReads = 0;
    let _attentionDrawnRead = 0;
    const refreshAttentionOnAlertChange = () => null;
    const notifyDevicesHtml = () => '';
    const DOCKER_LOST_DOC = '';
    const NOTICE_ICON = '';
    const PAYOUT_ICON = '';
    const WARNING_ICON = '';
    const settingsNote = (part, value) => {
      _settings[part] = value;
      notes.push([part, value]);
      renderSettingsOverview();
    };
    const toast = (msg, kind) => toasts.push([msg, kind]);
    // The in-app yes/no dialog: each scenario sets answerAsk to answer it.
    const askConfirm = async (asked) => answerAsk(typeof asked === 'string' ? asked : asked.text);
    const openCollectorSection = () => {};
    let _finishCollectionAnchor = null;
    const credentialHealthHtml = rows => rows.map(r => r.service).join(',');
    const onlineDeployWorkers = w => w;
    const isDesktopWorker = () => false;
    const renderUpdateCard = info => {
      updateInfo.push(info.tag);
      updateCardWorkerOnly = !!info.ui_by_hand;
      document.getElementById('update-run').disabled = false;
    };
    const settingsAttentionHtml = rows => rows.map(r => r.what).join('|');
    ${polling}
    ${forecasts}
    ${failure}
    ${health}
    ${earner}
    ${overview}
    ${render}
    ${collectors}
    const closeModal = () => {};
    let accountLinksRefreshes = 0;
    const refreshAccountLinks = async () => { accountLinksRefreshes++; };
    ${clearCreds}
    ${update}
    ${runUpdate}
    ${env}
    ${confirmInline}
    ${settingsLoad}
    ${bell}
    ${credModal}
    }
  `;
  const cp = lift(body, CP_NAMES, {
    t, escapeHtml, api, notes, toasts, updateInfo, document, location, window: { t }, CSS: { escape: (s: string) => s },
    answerAsk: (text: string) => answerAsk(text),
    MutationObserver: class { constructor(callback: unknown) { return new Observer(callback); } },
  });
  const settle = async () => { for (let i = 0; i < 20; i++) await new Promise(r => setImmediate(r)); };
  const field = key => container.inputs.find(i => i.dataset.config === key);
  const card = id => container.details.find(d => d.id === id);
  const loadOtherChecks = () => Object.assign(cp.settings, {
    collectors: { meta: [], config: {} }, identities: [], key: { outside: true }, earners: [], update: false, env: [], drafts: 0,
  });
  const attention = () => ({
    clear: el('settings-attn-clear').hidden ? '' : el('settings-attn-clear').textContent,
    rows: el('settings-attn-list').innerHTML,
    keys: cp.settingsOverview(cp.settings).rows.map(r => r.key),
    bell: el('notify-list').innerHTML,
  });

  const scenarios = {
    async cards_stay_in_source_order() {
      meta = ['alpha', 'beta', 'gamma', 'delta'].map(slug => ({
        slug, name: slug, fields: [{ key: `${slug}_email`, label: 'Email', required: true }],
      }));
      config = Object.fromEntries(meta.map(col => [`${col.slug}_email`, `${col.slug}@example.com`]));
      cp.renderCollectors(meta, config);
      return { order: container.details.filter(d => (d.id || '').startsWith('collector-')).map(d => d.id) };
    },
    async save_keeps_the_other_cards() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      cp.renderCollectors(meta, config);
      field('alpha_email').value = 'a@example.com';
      field('beta_email').value = 'typed-but-not-saved';
      card('collector-beta').open = true;
      await cp.saveCollectorCredentials('alpha');
      await settle();
      return { posted, alpha: field('alpha_email').value, beta: field('beta_email').value,
        betaOpen: card('collector-beta').open, alphaInFold: !!field('alpha_email').closest('#collectors-more') };
    },
    async a_list_that_fails_on_refresh_keeps_the_cards() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      cp.renderCollectors(meta, config);
      field('alpha_email').value = 'a@example.com';
      field('beta_email').value = 'typed-but-not-saved';
      meta = null;
      await cp.saveCollectorCredentials('alpha');
      await settle();
      return { cards: container.details.filter(d => (d.id || '').startsWith('collector-')).length,
        beta: field('beta_email') ? field('beta_email').value : null, failText: container.innerHTML.includes('text-fail'),
        toasts: toasts.map(x => x[1]) };
    },
    async an_older_refresh_never_draws_over_a_newer_one() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      cp.renderCollectors(meta, config);
      deferConfig = true;
      field('alpha_email').value = 'a@example.com';
      await cp.saveCollectorCredentials('alpha');
      field('beta_email').value = 'b@example.com';
      await cp.saveCollectorCredentials('beta');
      await settle();
      configWaits[1]();
      await settle();
      configWaits[0]();
      await settle();
      return { alpha: field('alpha_email').value, beta: field('beta_email').value,
        betaDefault: field('beta_email').defaultValue };
    },
    async an_older_health_read_never_draws_over_a_newer_one() {
      deferHealth = true;
      cp.loadCredentialHealth();
      cp.loadCredentialHealth();
      await settle();
      healthWaits[1]([{ service: 'newer', field: 'token', status: 'likely_expired' }]);
      await settle();
      healthWaits[0]([{ service: 'older', field: 'token', status: 'likely_expired' }]);
      await settle();
      return { body: document.getElementById('credential-health-body').innerHTML,
        health: notes.filter(n => n[0] === 'health').map(n => n[1].map(r => r.service)) };
    },
    async a_late_failed_settings_load_leaves_the_newer_cards() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      cp.renderCollectors(meta, config);
      deferConfig = true;
      cp.loadSettings();
      await settle();
      field('alpha_email').value = 'a@example.com';
      field('beta_email').value = 'typed-but-not-saved';
      await cp.saveCollectorCredentials('alpha');
      await settle();
      configWaits[1]();
      await settle();
      configWaits[0].fail();
      await settle();
      return { cards: container.details.filter(d => (d.id || '').startsWith('collector-')).length,
        beta: field('beta_email') ? field('beta_email').value : null,
        env: document.getElementById('env-vars-container').innerHTML,
        nulled: notes.filter(n => (n[0] === 'collectors' || n[0] === 'health') && n[1] === null).length };
    },
    async an_edit_after_a_dropped_refresh_stays() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_token', label: 'Token', required: true, secret: true }] },
      ];
      config = { alpha_email: 'original@example.com' };
      cp.renderCollectors(meta, config);
      deferConfig = true;
      field('alpha_email').value = 'a@example.com';
      await cp.saveCollectorCredentials('alpha');
      field('beta_token').value = 'sample-secret';
      await cp.saveCollectorCredentials('beta');
      await settle();
      configWaits[0]();
      await settle();
      field('alpha_email').value = 'original@example.com';
      configWaits[1]();
      await settle();
      return { alpha: field('alpha_email').value, secret: field('beta_token').value };
    },
    async the_bell_poll_updates_the_overview() {
      alertsPayload = { collected: true, last_run_age_seconds: 30, collection_stale: false, alerts: [] };
      await cp.loadCollectorAlerts();
      // A collector fails while the tab is open; the bell's next periodic poll sees it.
      alertsPayload = { ...alertsPayload, alerts: [{ kind: 'collector', platform: 'alpha', error: '401' }] };
      healthAnswer = async () => [{ service: 'beta', field: 'token', status: 'expiring_soon' }];
      await cp.loadCollectorAlerts({ poll: true });
      const seen = notes.filter(n => n[0] === 'alerts').map(n => (n[1] ? n[1].alerts.map(a => a.platform) : null));
      alertsFail = true;
      await cp.loadCollectorAlerts({ poll: true });
      const last = notes.filter(n => n[0] === 'alerts').pop()[1];
      return { seen, last };
    },
    async older_empty_alerts_arrive_after_a_collector_401() {
      loadOtherChecks();
      let resolveOld;
      alertsWait = new Promise(resolve => { resolveOld = resolve; });
      const older = cp.loadCollectorAlerts({ poll: true });
      alertsWait = null;
      const empty = alertsPayload;
      alertsPayload = { ...empty, alerts: [{ kind: 'collector', category: 'auth', platform: 'alpha', error: 'HTTP 401' }] };
      await cp.loadCollectorAlerts({ poll: true });
      resolveOld(empty);
      await older;
      return attention();
    },
    async older_periodic_poll_commits_while_newer_poll_is_pending() {
      loadOtherChecks();
      let resolveOld;
      let resolveNew;
      alertsWait = new Promise(resolve => { resolveOld = resolve; });
      const older = cp.loadCollectorAlerts({ poll: true });
      alertsWait = new Promise(resolve => { resolveNew = resolve; });
      const newer = cp.loadCollectorAlerts({ poll: true });
      alertsWait = null;
      const firstPayload = { collected: true, last_run_age_seconds: 20, collection_stale: false,
        alerts: [{ kind: 'collector', category: 'auth', platform: 'alpha', error: 'HTTP 401' }] };
      resolveOld(firstPayload);
      await older;
      const mid = attention();
      resolveNew({ collected: true, last_run_age_seconds: 5, collection_stale: false, alerts: [] });
      await newer;
      return { mid, end: attention() };
    },
    async a_cleared_login_leaves_the_bell_before_the_next_poll() {
      loadOtherChecks();
      meta = [{ slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] }];
      config = { alpha_email: 'a@example.com' };
      alertsPayload = { collected: true, last_run_age_seconds: 30, collection_stale: false,
        alerts: [{ kind: 'collector', category: 'auth', platform: 'alpha', error: 'HTTP 401 from alpha' }] };
      cp.renderCollectors(meta, config);
      await cp.loadCollectorAlerts();
      const before = attention();
      // A poll already on its way when the owner clears the login answers last,
      // with the alert the server still held when it was asked.
      let resolvePoll;
      alertsWait = new Promise(resolve => { resolvePoll = resolve; });
      const poll = cp.loadCollectorAlerts({ poll: true });
      alertsWait = null;
      const stale = JSON.parse(JSON.stringify(alertsPayload));
      // The DELETE drops alpha's login and its alerts on the server.
      alertsPayload = { ...alertsPayload, alerts: [] };
      answerAsk = () => true;
      await cp.clearServiceCredentials('alpha', 'Alpha');
      await settle();
      // The bell is opened now, before any poll: what does it hold?
      const opened = attention();
      resolvePoll(stale);
      await poll;
      await settle();
      return { before, opened, after: attention(), deleted, toasts };
    },
    async older_bell_response_rejected_after_newer_dashboard_draw() {
      loadOtherChecks();
      let resolveOld;
      alertsWait = new Promise(resolve => { resolveOld = resolve; });
      const older = cp.loadCollectorAlerts({ poll: true });
      alertsWait = null;
      // Dashboard draw starts after the bell request and commits a newer read.
      const drawnRead = cp.advanceAttentionRead();
      cp.setDrawnRead(drawnRead);
      resolveOld({ collected: true, last_run_age_seconds: 10, collection_stale: false,
        alerts: [{ kind: 'collector', category: 'auth', platform: 'stale', error: 'HTTP 401' }] });
      await older;
      const published = notes.filter(n => n[0] === 'alerts').map(n => n[1]);
      return { alertsNotes: published.length, published: JSON.stringify(published), bell: el('notify-list').innerHTML };
    },
    async health_poll_follows_an_expiry_forecast() {
      loadOtherChecks();
      await cp.loadCredentialHealth();
      await cp.loadCollectorAlerts();
      const before = attention();
      healthAnswer = async () => [{ service: 'alpha', field: 'token', status: 'expiring_soon' }];
      await cp.loadCollectorAlerts({ poll: true });
      const forecast = attention();
      const forecastHref = cp.settingsOverview(cp.settings).rows.find(row => row.key[0] === 'forecast').href;
      return { before, forecast, forecastHref };
    },
    async a_reader_session_does_not_ask_for_credential_health() {
      // The server refuses the read-only role there (403): asking would mark
      // the bell unavailable on every poll.
      cp.setReader(true);
      loadOtherChecks();
      healthAnswer = async () => { throw new Error('403'); };
      await cp.loadCollectorAlerts();
      await cp.loadCollectorAlerts({ poll: true });
      return { ...attention(), healthAsked, health: cp.settings.health };
    },
    async a_health_poll_failure_is_never_all_clear() {
      loadOtherChecks();
      await cp.loadCredentialHealth();
      await cp.loadCollectorAlerts();
      healthAnswer = async () => { throw new Error('502'); };
      await cp.loadCollectorAlerts({ poll: true });
      return attention();
    },
    async a_save_and_a_poll_apply_the_same_health_sequence() {
      loadOtherChecks();
      deferHealth = true;
      const older = cp.loadCollectorAlerts({ poll: true });
      const newer = cp.loadCredentialHealth();
      healthWaits[1]([{ service: 'alpha', field: 'token', status: 'expiring_soon' }]);
      await newer;
      healthWaits[0]([]);
      await older;
      return attention();
    },
    async a_failed_workers_read_is_a_failed_check() {
      workersFail = true;
      await cp.loadUpdateCard();
      return { update: notes.filter(n => n[0] === 'update').map(n => n[1]) };
    },
    async older_empty_workers_arrive_after_a_502() {
      let resolveOld;
      workersWait = new Promise(resolve => { resolveOld = resolve; });
      const older = cp.loadUpdateCard();
      workersFail = true;
      await cp.loadUpdateCard();
      resolveOld([]);
      await older;
      return { card: el('update-card-container').innerHTML, update: cp.settings.update };
    },
    async an_unknown_release_is_inconclusive() {
      loadOtherChecks();
      await cp.loadCredentialHealth();
      await cp.loadCollectorAlerts();
      const read = cp.loadUpdateCard();
      await settle();
      deferred['/api/update-info?worker_id=1']({ known: false, current_display: 'v3.1.0' });
      await read;
      const unknown = { ...attention(), status: idxEls[1].textContent, idx: idxEls[0].textContent };
      cp.settings.key = { source: 'data', outside: false, removable: false };
      cp.renderSettingsOverview();
      return { ...unknown, withRows: attention() };
    },
    async a_failed_save_keeps_what_was_typed() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      cp.renderCollectors(meta, config);
      field('alpha_email').value = 'typed@example.com';
      failPost = true;
      await cp.saveCollectorCredentials('alpha');
      failPost = false;
      cp.renderCollectors(meta, config);
      return { alpha: field('alpha_email').value };
    },
    async a_pending_save_keeps_its_card_through_another_redraw() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      cp.renderCollectors(meta, config);
      field('alpha_email').value = 'typed@example.com';
      deferPost = true;
      const alpha = cp.saveCollectorCredentials('alpha');
      deferPost = false;
      field('beta_email').value = 'b@example.com';
      const alphaInput = field('alpha_email');
      await cp.saveCollectorCredentials('beta');
      await settle();
      // Beta's save redrew the cards: without that redraw this test proves nothing.
      const redrawn = { betaDefault: field('beta_email').defaultValue, alphaReplaced: field('alpha_email') !== alphaInput };
      const during = field('alpha_email').value;
      postWaits[0].fail();
      await alpha;
      await settle();
      return { redrawn, during, after: field('alpha_email').value };
    },
    async no_last_collection_line_before_a_collector_is_set_up() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      // The page's settingsNote stores each answer and redraws; here the test does both.
      cp.settings.alerts = alertsPayload;
      cp.settings.collectors = { meta, config: {} };
      cp.renderSettingsOverview();
      const none = document.getElementById('collector-last').textContent;
      cp.settings.collectors = { meta, config: { alpha_email: 'a@example.com' } };
      cp.renderSettingsOverview();
      return { none, one: document.getElementById('collector-last').textContent };
    },
    async expiry_chips_clear_when_health_is_empty_or_fails() {
      meta = [
        { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      cp.renderCollectors(meta, config);
      healthAnswer = async () => [{ service: 'alpha', field: 'email', status: 'likely_expired' }];
      await cp.loadCredentialHealth();
      const shown = container.expiry.map(x => x.innerHTML);
      healthAnswer = async () => [];
      await cp.loadCredentialHealth();
      const empty = container.expiry.map(x => x.innerHTML);
      healthAnswer = async () => [{ service: 'alpha', field: 'email', status: 'likely_expired' }];
      await cp.loadCredentialHealth();
      healthAnswer = async () => { throw new Error('down'); };
      await cp.loadCredentialHealth();
      return { shown, empty, failed: container.expiry.map(x => x.innerHTML),
        cardHidden: el('credential-health-card').style.display === 'none', linkHidden: el('credential-health-link').hidden };
    },
    async optional_only_value_is_set_up() {
      meta = [
        { slug: 'storj', name: 'Storj', fields: [{ key: 'storj_api_url', label: 'URL', required: false }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      config = { storj_api_url: 'http://storj.example:14002' };
      cp.renderCollectors(meta, config);
      return { storjInFold: !!field('storj_api_url').closest('#collectors-more'),
        betaInFold: !!field('beta_email').closest('#collectors-more'), html: container.innerHTML };
    },
    async an_imported_login_says_when_collection_starts() {
      meta = [
        { slug: 'alpha', name: 'Alpha', waiting: true, fields: [{ key: 'alpha_email', label: 'Email', required: true }] },
        { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] },
      ];
      cp.renderCollectors(meta, { alpha_email: 'a@example.com', beta_email: 'b@example.com' });
      return { html: container.innerHTML };
    },
    async missing_required_value_with_optional_value_set() {
      meta = [{ slug: 'alpha', name: 'Alpha', fields: [
        { key: 'alpha_email', label: 'Email', required: true },
        { key: 'alpha_region', label: 'Region', required: false },
      ] }];
      cp.settings.alerts = { ...alertsPayload, collected: false };
      cp.renderCollectors(meta, { alpha_region: 'example' });
      return { html: container.innerHTML, rows: cp.settingsOverview(cp.settings).rows.map(row => row.key[0]),
        last: el('collector-last').textContent };
    },
    async collector_hints_keep_both_disclosure_states() {
      meta = [
        { slug: 'alpha', name: 'Alpha', hint: 'Alpha hint', fields: [{ key: 'alpha_email', required: true }] },
        { slug: 'beta', name: 'Beta', hint: 'Beta hint', fields: [{ key: 'beta_email', required: true }] },
      ];
      const saved = { alpha_email: 'a@example.com' };
      cp.renderCollectors(meta, saved);
      const alpha = card('collector-hint-alpha');
      const beta = card('collector-hint-beta');
      const before = [alpha.open, beta.open];
      alpha.open = true;
      beta.open = false;
      cp.renderCollectors(meta, saved);
      return { before, after: [card(alpha.id).open, card(beta.id).open] };
    },
    async meta_failure_is_said() {
      cp.renderCollectors(null, {});
      return { html: container.innerHTML, note: notes.find(n => n[0] === 'collectors') };
    },
    async late_update_answer_is_dropped() {
      cp.loadUpdateCard();
      await settle();
      cp.selectUpdateWorker({ value: '2' });
      await settle();
      deferred['/api/update-info?worker_id=2']({ tag: 'B', known: true, latest: '3.1.0', current_display: 'v3.1.0' });
      await settle();
      deferred['/api/update-info?worker_id=1']({ tag: 'A', known: true, latest: '3.1.0', current_display: 'v3.0.0' });
      await settle();
      return { rendered: updateInfo, updates: notes.filter(n => n[0] === 'update').map(n => n[1].box) };
    },
    async switching_boxes_disables_the_previous_update() {
      const questions = [];
      answerAsk = message => { questions.push(message); return true; };
      const info = { known: true, latest: '3.1.0', current_display: 'v3.1.0', upgrade_mode: 'managed' };
      const first = cp.loadUpdateCard();
      await settle();
      deferred['/api/update-info?worker_id=1']({ ...info, ui_by_hand: true });
      await first;
      cp.selectUpdateWorker({ value: '2' });
      const disabled = el('update-run').disabled;
      await cp.runSelfUpdate();
      await settle();
      deferred['/api/update-info?worker_id=2'](info);
      await settle();
      await cp.runSelfUpdate();
      return { disabled, posted, questions, expected: t('app.update.confirm') };
    },
    async env_checks_show_failure_and_use_effective_values() {
      loadOtherChecks();
      cp.settings.alerts = alertsPayload;
      cp.settings.health = [];
      delete cp.settings.env;
      const waiting = cp.settingsOverview(cp.settings).done;
      workersFail = true;
      envAnswer = null;
      await cp.loadSettings();
      const failed = { html: el('env-vars-container').innerHTML, env: cp.settings.env };
      cp.settings.update = false;
      const failure = cp.settingsOverview(cp.settings);
      envAnswer = [];
      await cp.loadSettings();
      const empty = el('env-vars-container').innerHTML;
      config = { TZ: 'stored-zone' };
      envAnswer = [{ key: 'TZ', label: 'System Timezone', description: 'Zone', set_via_env: true, value: 'effective-zone' }];
      await cp.loadSettings();
      return { waiting, failed, done: failure.done, partial: failure.failed, empty, value: el('env-vars-container').innerHTML };
    },
    async detached_inline_confirmation_is_cancelled() {
      let observeRemoval;
      let click;
      let holder;
      Observer = class {
        constructor(callback) { observeRemoval = callback; }
        observe() {}
        disconnect() { observeRemoval = null; }
      };
      document.createElement = () => ({
        setAttribute() {},
        addEventListener(type, handler) { if (type === 'click') click = handler; },
        querySelector: () => ({ focus() {} }),
        remove() { this.isConnected = false; },
      });
      const anchor = { closest: () => null, insertAdjacentElement(_position, el) { holder = el; el.isConnected = true; } };
      const options = { title: 'Clear?', ok: 'Clear' };
      const confirmation = cp.inlineConfirm(anchor, options);
      holder.isConnected = false;
      observeRemoval();
      const cancelled = await confirmation;
      const next = cp.inlineConfirm(anchor, options);
      click({ target: { closest: () => ({ dataset: { confirm: 'yes' } }) } });
      return { cancelled, confirmed: await next, disconnected: observeRemoval === null };
    },
    async a_failed_check_is_never_all_clear() {
      const out = {};
      for (const [name, rows] of [['no_rows', []], ['rows', ['x']]]) {
        Object.keys(cp.settings).forEach(k => delete cp.settings[k]);
        Object.assign(cp.settings, { collectors: { meta: [], config: {} }, health: [], identities: [], key: null,
          earners: [], update: false, env: [], drafts: 0, alerts: { collected: true, last_run_age_seconds: 5, alerts: [] } });
        if (rows.length) {
          cp.settings.identities = null;
          cp.settings.key = { source: 'data', outside: false, removable: false };
        }
        cp.renderSettingsOverview();
        const clear = document.getElementById('settings-attn-clear');
        out[name] = { clearHidden: clear.hidden, clear: clear.textContent, partialMark: clear.classes.has('attn-partial'),
          idx: idxEls[0].textContent, idxClass: idxEls[0].className, bar: document.getElementById('idx-bar-count').textContent };
      }
      return out;
    },
    async fleet_repair_link_reports_meta_failure_and_retries() {
      const origGet = document.getElementById;
      document.getElementById = () => null;
      location.href = '';
      meta = null;
      await cp.openCredentialModal('alpha');
      const afterFail = { toasts: toasts.slice(), href: location.href };
      meta = [{ slug: 'alpha', name: 'Alpha', fields: [] }];
      await cp.openCredentialModal('unknown-slug');
      const afterUnknown = location.href;
      await cp.openCredentialModal('alpha');
      const afterRetry = location.href;
      document.getElementById = origGet;
      return { afterFail, afterUnknown, afterRetry };
    },
    async inline_confirm_restores_focus_on_cancel_only_when_connected() {
      let click;
      Observer = class {
        observe() {}
        disconnect() {}
      };
      document.createElement = () => ({
        setAttribute() {},
        addEventListener(type, handler) { if (type === 'click') click = handler; },
        querySelector: () => ({ focus() {} }),
        remove() { this.isConnected = false; },
      });
      const anchor = { closest: () => null, insertAdjacentElement(_position, el) { el.isConnected = true; } };
      const opener1 = { isConnected: true, focused: 0, focus() { this.focused++; } };
      document.activeElement = opener1;
      const p1 = cp.inlineConfirm(anchor, { title: 'Forget?', ok: 'Forget' });
      click({ target: { closest: () => ({ dataset: { confirm: 'no' } }) } });
      await p1;
      const opener2 = { isConnected: false, focused: 0, focus() { this.focused++; } };
      document.activeElement = opener2;
      const p2 = cp.inlineConfirm(anchor, { title: 'Forget?', ok: 'Forget' });
      click({ target: { closest: () => ({ dataset: { confirm: 'no' } }) } });
      await p2;
      return { connectedFocus: opener1.focused, staleFocus: opener2.focused };
    },
    async older_settings_load_cannot_overwrite_newer_env_and_failure_hides_store() {
      envAnswer = [{ key: 'TZ', label: 'Timezone', description: 'Zone', set_via_env: false, read_only: false, value: '' }];
      config = { TZ: 'UTC' };
      deferConfig = true;
      const first = cp.loadSettings();
      const second = cp.loadSettings();
      await settle();
      configWaits[1]();
      await second;
      const afterSecond = { html: el('env-vars-container').innerHTML, storeHidden: el('env-store').hidden, env: cp.settings.env };
      configWaits[0].fail();
      await first;
      const afterStaleFail = { html: el('env-vars-container').innerHTML, storeHidden: el('env-store').hidden, env: cp.settings.env };
      const third = cp.loadSettings();
      await settle();
      configWaits[2].fail();
      await third;
      const afterCurrentFail = { html: el('env-vars-container').innerHTML, storeHidden: el('env-store').hidden, env: cp.settings.env };
      return { afterSecond, afterStaleFail, afterCurrentFail };
    },
    async partial_collector_offers_clear_but_empty_omits_it() {
      meta = [
        {
          slug: 'alpha',
          name: 'Alpha',
          fields: [
            { key: 'alpha_email', label: 'Email', required: true },
            { key: 'alpha_pass', label: 'Password', required: true, secret: true },
          ],
        },
        {
          slug: 'beta',
          name: 'Beta',
          fields: [{ key: 'beta_email', label: 'Email', required: true }],
        },
      ];
      config = { alpha_email: 'a@example.com' };
      cp.renderCollectors(meta, config);
      return { html: container.innerHTML };
    },
    async incomplete_collector_is_not_in_order() {
      const alpha = {
        slug: 'alpha', name: 'Alpha',
        fields: [
          { key: 'alpha_email', label: 'Email', required: true },
          { key: 'alpha_pass', label: 'Password', required: true, secret: true },
        ],
      };
      const beta = { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', label: 'Email', required: true }] };
      loadOtherChecks();
      const read = (m, c) => {
        cp.settings.collectors = { meta: m, config: c };
        const o = cp.settingsOverview(cp.settings);
        return { fine: o.fine, rows: o.rows.map(r => r.key[0]) };
      };
      return {
        onlyPartial: read([alpha], { alpha_email: 'a@example.com' }),
        partialAndSet: read([alpha, beta], { alpha_email: 'a@example.com', beta_email: 'b@example.com' }),
      };
    },
    async cleared_password_empties_even_when_refresh_fails() {
      // Every other check answered, so the overview's last line depends on the collectors alone.
      loadOtherChecks();
      cp.settings.alerts = alertsPayload;
      cp.settings.health = [];
      meta = [
        {
          slug: 'alpha',
          name: 'Alpha',
          fields: [
            { key: 'alpha_email', label: 'Email', required: true },
            { key: 'alpha_pass', label: 'Password', required: true, secret: true },
          ],
        },
      ];
      config = { alpha_email: 'a@example.com' };
      cp.renderCollectors(meta, config);
      answerAsk = () => true;
      // A failed DELETE leaves what was typed.
      field('alpha_pass').value = 'typed-1';
      failDelete = true;
      await cp.clearServiceCredentials('alpha', 'Alpha');
      failDelete = false;
      const afterDeleteFail = field('alpha_pass').value;
      const emailAfterDeleteFail = field('alpha_email').value;
      // A DELETE that goes through empties it, even if the refresh then fails.
      deferConfig = true;
      await cp.clearServiceCredentials('alpha', 'Alpha');
      const afterDelete = field('alpha_pass').value;
      await settle();
      configWaits[0].fail();
      await settle();
      return { afterDeleteFail, emailAfterDeleteFail, afterDelete, afterRefreshFail: field('alpha_pass').value,
        emailAfterRefreshFail: field('alpha_email').value, deleted,
        cardKept: !!card('collector-alpha'),
        collectorsIsNull: cp.settings.collectors === null,
        clear: attention().clear };
    },
    async accepted_password_clears_even_when_refresh_fails() {
      meta = [
        {
          slug: 'alpha',
          name: 'Alpha',
          fields: [
            { key: 'alpha_email', label: 'Email', required: true },
            { key: 'alpha_pass', label: 'Password', required: true, secret: true },
          ],
        },
      ];
      config = { alpha_email: 'a@example.com' };
      cp.renderCollectors(meta, config);
      deferConfig = true;
      field('alpha_pass').value = 'secret-1';
      await cp.saveCollectorCredentials('alpha');
      const afterPost = field('alpha_pass').value;
      await settle();
      configWaits[0].fail();
      await settle();
      const afterRefreshFail = field('alpha_pass').value;
      // A newer edit made while POST is in flight is preserved on both POST success and failure.
      deferPost = true;
      field('alpha_pass').value = 'secret-2';
      const pendingOk = cp.saveCollectorCredentials('alpha');
      field('alpha_pass').value = 'secret-3';
      postWaits[0].ok();
      await pendingOk;
      const afterPostOkWithEdit = field('alpha_pass').value;
      field('alpha_pass').value = 'secret-4';
      const pendingFail = cp.saveCollectorCredentials('alpha');
      postWaits[1].fail();
      await pendingFail;
      const afterPostFail = field('alpha_pass').value;
      return { afterPost, afterRefreshFail, afterPostOkWithEdit, afterPostFail };
    },
  };
  return scenarios[scenario]();
}
