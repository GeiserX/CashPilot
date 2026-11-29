"""The collectors on the Settings page keep what the person typed, and the page tells the truth.

The real renderCollectors, saveCollectorCredentials, loadUpdateCard and
renderSettingsOverview run in node against the real app.js, i18n.js and
en.json. A small fake DOM stands in for the page: it reads the inputs and the
<details> out of the HTML that the code writes.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent

_HARNESS = r"""
const fs = require('fs');
const [appPath, i18nPath, enPath, scenario] = process.argv.slice(-4);
global.window = { CP_I18N: { lang: 'en', dir: 'ltr', messages: JSON.parse(fs.readFileSync(enPath, 'utf8')) } };
global.navigator = { languages: ['en'], language: 'en' };
global.document = { readyState: 'complete', querySelectorAll: () => [], cookie: '' };
new Function(fs.readFileSync(i18nPath, 'utf8'))();
const src = fs.readFileSync(appPath, 'utf8');
const cut = (a, b) => {
  const from = src.indexOf(a); const to = src.indexOf(b, from);
  if (from < 0 || to <= from) { console.log(JSON.stringify({ error: `block moved: ${a}` })); process.exit(0); }
  return src.slice(from, to);
};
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
          dataset: { config: attr(tag, 'data-config') }, value, defaultValue: value,
          closest: sel => parents.slice().reverse().find(d => `#${d.id}` === sel) || null,
        });
      }
    },
  });
  box.querySelectorAll = sel => {
    if (sel === '.collector-input') return box.inputs;
    if (sel === 'details[open][id]') return box.details.filter(d => d.open && d.id);
    if (sel === 'details[id]') return box.details.filter(d => d.id);
    return [];
  };
  box.querySelector = sel => box.details.find(d => `#${d.id}` === sel) || null;
  return box;
}
const container = makeContainer();
const elements = {};
const el = id => (elements[id] ||= { id, hidden: false, textContent: '', innerHTML: '', className: '', style: {},
  classes: new Set(), classList: { toggle(c, on) { on ? elements[id].classes.add(c) : elements[id].classes.delete(c); } } });
global.document = {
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
global.CSS = { escape: s => s };
global.location = { hash: '' };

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
let workersFail = false;
let alertsFail = false;
let workersWait;
let alertsWait;
// When set, a POST waits until the test settles it.
let deferPost = false;
const postWaits = [];
let deferHealth = false;
let healthAnswer = null;
const healthWaits = [];
async function api(url, opts = {}) {
  if (url === '/api/config' && opts.method === 'POST' && failPost) throw new Error('500');
  if (url === '/api/config' && opts.method === 'POST' && deferPost) {
    return new Promise((r, j) => postWaits.push({ fail: () => j(new Error('500')) }));
  }
  if (url === '/api/config' && opts.method === 'POST') { posted.push(opts.body.data); Object.assign(config, opts.body.data); return {}; }
  if (url === '/api/config') {
    const snap = JSON.parse(JSON.stringify(config));
    return deferConfig ? new Promise((r, j) => { const w = () => r(snap); w.fail = () => j(new Error('401')); configWaits.push(w); }) : snap;
  }
  if (url === '/api/env-info') return [];
  if (url === '/api/collector-alerts') {
    if (alertsFail) throw new Error('502');
    if (alertsWait) return alertsWait;
    return JSON.parse(JSON.stringify(alertsPayload));
  }
  if (url === '/api/credentials/health') {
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
  throw new Error(`unexpected ${url}`);
}
const escapeHtml = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const polling = cut('  const _pollMarkup = new WeakMap();', '  function sanitizeHint(');
const forecasts = cut('  const CREDENTIAL_STATUS = {', '  // The status chip of one credential');
const earner = cut("  // The fleet's totals: earners whose passwords", '  let _earnerRows = [];');
const overview = cut('  // "a", "a and b", "a, b and c"', '  // The attention rows as HTML.');
const render = cut('  function renderSettingsOverview()', '  // The index: which section is on screen');
const collectors = cut('  function collectorHtml(', '  async function clearServiceCredentials');
const update = cut('  let updateCardWorkerId = null;', '  // The URL comes from the worker');
const failure = cut('  function settingsLoadFailureMessage(', '  // --- About & Updates (issue #342)');
const settingsLoad = cut('  async function loadSettings()', '  // --- Device ids');
const health = cut('  let _healthReads = 0;', '  // --- The Settings overview: attention block');
const bell = cut('  let _collectorAlertRead = 0;', '  function openCollectorSection(');
const body = `
  const _isOwner = true;
  const _settings = {};
  let _collectorNames = {};
  const sanitizeHint = h => h;
  const credentialChip = () => 'CHIP';
  const populateCurrencyDropdown = () => {};
  const loadIdentities = () => {};
  const loadEncryptionKey = () => {};
  const loadEarnerSecrets = () => {};
  const renderEnvVars = () => {};
  let _attentionReads = 0;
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
  const openCollectorSection = () => {};
  const credentialHealthHtml = rows => rows.map(r => r.service).join(',');
  const onlineDeployWorkers = w => w;
  const isDesktopWorker = () => false;
  const renderUpdateCard = info => updateInfo.push(info.tag);
  const settingsAttentionHtml = rows => rows.map(r => r.what).join('|');
  ${polling}
  ${forecasts}
  ${failure}
  ${health}
  ${earner}
  ${overview}
  ${render}
  ${collectors}
  ${update}
  ${settingsLoad}
  ${bell}
  return { renderCollectors, saveCollectorCredentials, loadUpdateCard, selectUpdateWorker,
    renderSettingsOverview, settingsOverview, loadCredentialHealth, loadSettings, loadCollectorAlerts,
    settings: _settings };
`;
const cp = new Function('t', 'escapeHtml', 'api', 'notes', 'toasts', 'updateInfo', body)(window.t, escapeHtml, api, notes, toasts, updateInfo);
const settle = async () => { for (let i = 0; i < 20; i++) await new Promise(r => setImmediate(r)); };
const field = key => container.inputs.find(i => i.dataset.config === key);
const card = id => container.details.find(d => d.id === id);
const loadOtherChecks = () => Object.assign(cp.settings, {
  collectors: { meta: [], config: {} }, identities: [], key: { outside: true }, earners: [], update: false,
});
const attention = () => ({
  clear: el('settings-attn-clear').hidden ? '' : el('settings-attn-clear').textContent,
  rows: el('settings-attn-list').innerHTML,
  bell: el('notify-list').innerHTML,
});

const scenarios = {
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
    cp.renderCollectors(meta, config);
    deferConfig = true;
    field('alpha_email').value = 'a@example.com';
    await cp.saveCollectorCredentials('alpha');
    field('beta_token').value = 'sample-secret';
    await cp.saveCollectorCredentials('beta');
    await settle();
    configWaits[0]();
    await settle();
    field('alpha_email').value = 'a2@example.com';
    configWaits[1]();
    await settle();
    return { alpha: field('alpha_email').value, secret: field('beta_token').value };
  },
  async the_bell_poll_updates_the_overview() {
    alertsPayload = { collected: true, last_run_age_seconds: 30, collection_stale: false, alerts: [] };
    await cp.loadCollectorAlerts();
    // A collector fails while the tab is open; the bell's next poll sees it.
    alertsPayload = { ...alertsPayload, alerts: [{ kind: 'collector', platform: 'alpha', error: '401' }] };
    healthAnswer = async () => [{ service: 'beta', field: 'token', status: 'expiring_soon' }];
    await cp.loadCollectorAlerts();
    const seen = notes.filter(n => n[0] === 'alerts').map(n => (n[1] ? n[1].alerts.map(a => a.platform) : null));
    alertsFail = true;
    await cp.loadCollectorAlerts();
    const last = notes.filter(n => n[0] === 'alerts').pop()[1];
    return { seen, last };
  },
  async older_empty_alerts_arrive_after_a_collector_401() {
    loadOtherChecks();
    let resolveOld;
    alertsWait = new Promise(resolve => { resolveOld = resolve; });
    const older = cp.loadCollectorAlerts();
    alertsWait = null;
    const empty = alertsPayload;
    alertsPayload = { ...empty, alerts: [{ kind: 'collector', category: 'auth', platform: 'alpha', error: 'HTTP 401' }] };
    await cp.loadCollectorAlerts();
    resolveOld(empty);
    await older;
    return attention();
  },
  async health_poll_follows_an_expiry_forecast() {
    loadOtherChecks();
    await cp.loadCredentialHealth();
    await cp.loadCollectorAlerts();
    const before = attention();
    healthAnswer = async () => [{ service: 'alpha', field: 'token', status: 'expiring_soon' }];
    await cp.loadCollectorAlerts();
    const forecast = attention();
    const forecastHref = cp.settingsOverview(cp.settings).rows.find(row => row.key[0] === 'forecast').href;
    return { before, forecast, forecastHref };
  },
  async a_health_poll_failure_is_never_all_clear() {
    loadOtherChecks();
    await cp.loadCredentialHealth();
    await cp.loadCollectorAlerts();
    healthAnswer = async () => { throw new Error('502'); };
    await cp.loadCollectorAlerts();
    return attention();
  },
  async a_save_and_a_poll_apply_the_same_health_sequence() {
    loadOtherChecks();
    deferHealth = true;
    const older = cp.loadCollectorAlerts();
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
  async an_unknown_release_is_a_failed_check() {
    loadOtherChecks();
    await cp.loadCredentialHealth();
    await cp.loadCollectorAlerts();
    const read = cp.loadUpdateCard();
    await settle();
    deferred['/api/update-info?worker_id=1']({ known: false, current_display: 'v3.1.0' });
    await read;
    return { ...attention(), status: idxEls[1].textContent };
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
    await cp.saveCollectorCredentials('beta');
    await settle();
    const during = field('alpha_email').value;
    postWaits[0].fail();
    await alpha;
    await settle();
    return { during, after: field('alpha_email').value };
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
      betaInFold: !!field('beta_email').closest('#collectors-more') };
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
  async a_failed_check_is_never_all_clear() {
    const out = {};
    for (const [name, rows] of [['no_rows', []], ['rows', ['x']]]) {
      Object.keys(cp.settings).forEach(k => delete cp.settings[k]);
      Object.assign(cp.settings, { collectors: { meta: [], config: {} }, health: [], identities: [], key: null,
        earners: [], update: false, alerts: { collected: true, last_run_age_seconds: 5, alerts: [] } });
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
};
scenarios[scenario]().then(out => console.log(JSON.stringify({ out })), err => console.log(JSON.stringify({ error: String(err && err.stack || err) })));
"""


def _run(scenario: str):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [
            node,
            "-e",
            _HARNESS,
            str(ROOT / "app/static/js/app.js"),
            str(ROOT / "app/static/js/i18n.js"),
            str(ROOT / "app/i18n/en.json"),
            scenario,
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result["out"]


_IMPORT_HARNESS = r"""
const fs = require('fs');
const [importPath, appPath, i18nPath, enPath, setJson] = process.argv.slice(-5);
global.window = { CP_I18N: { lang: 'en', dir: 'ltr', messages: JSON.parse(fs.readFileSync(enPath, 'utf8')) } };
global.navigator = { languages: ['en'], language: 'en' };
global.document = { readyState: 'complete', querySelectorAll: () => [], cookie: '' };
new Function(fs.readFileSync(i18nPath, 'utf8'))();
global.t = window.t;
const elements = {};
const stub = id => (elements[id] ||= { id, hidden: false, textContent: '', innerHTML: '', value: '', files: [],
  disabled: false, style: {}, classList: { toggle() {}, add() {}, remove() {} }, querySelectorAll: () => [],
  querySelector: () => null, setAttribute() {}, removeAttribute() {} });
stub('import-paste').value = 'EMAIL=you@example.com';
stub('import-source').value = 'sample-tool';
global.document = {
  readyState: 'complete', cookie: '',
  getElementById: stub,
  addEventListener() {},
  querySelectorAll: sel => {
    if (sel === '.import-pick:checked') return [{ dataset: { importSlug: 'alpha' } }];
    if (sel === '.import-worker:checked') return ticked.map(wid => ({ dataset: { wid } }));
    if (sel === '[data-import-draft]') return ['alpha', 'beta'].map(importDraft => ({ dataset: { importDraft } }));
    return [];
  },
  querySelector: () => null,
};
global.TextEncoder = TextEncoder;
const mode = JSON.parse(setJson);
const refreshed = [];
let drafts = 0;
let ticked = ['1'];
const events = [];
const previews = [];
const prompts = [];
let applied = null;
global.CP = {
  async api(url, opts = {}) {
    if (url === '/api/import/preview') {
      const answer = { source: `sample-${previews.length + 1}`, source_name: 'Sample', rows: [], notices: [] };
      if (mode === 'preview_race' && !previews.length) return new Promise(r => previews.push(() => r(answer)));
      previews.push(null);
      return answer;
    }
    if (url.startsWith('/api/import/drafts/') && url.includes('/deploy')) { events.push(`deploy ${url.split('/')[4]} ${url.split('worker_id=')[1]}`); return {}; }
    if (url === '/api/import/apply' && mode === 'preview_race') { applied = opts.body.source; return { saved: [], collectors_set: [] }; }
    if (url === '/api/import/apply') {
      if (setJson === '"fail"') throw new Error('500');
      return { saved: ['alpha'], collectors_set: JSON.parse(setJson) };
    }
    if (url === '/api/import/drafts') { drafts += 1; return []; }
    if (url === '/api/workers') return [];
    throw new Error(`unexpected ${url}`);
  },
  toast() {}, settingsNote() {}, inlineConfirm: async () => true,
  // The person changes the ticked boxes while the first question is open.
  async confirmPreflight(slug, ids) { events.push(`ask ${slug} ${ids.join(',')}`); ticked = ['2']; return true; },
  loadCollectors() { refreshed.push('collectors'); },
};
if (mode === 'deploy_conflict') {
  const app = fs.readFileSync(appPath, 'utf8');
  CP.api = new Function('t', `${app.slice(app.indexOf('  async function api('), app.indexOf('  // One prompt at a time'))}; return api;`)(t);
  window.confirm = message => { prompts.push(message); events.push('confirm beta'); return true; };
  global.fetch = async (url, opts) => {
    const slug = url.split('/')[4];
    const body = JSON.parse(opts.body);
    if (slug === 'beta' && !body.allow_shared_identity) {
      return { ok: false, status: 409, json: async () => ({ detail: { error: 'identity_in_use', message: 'Device id is already in use.' } }) };
    }
    events.push(`deploy ${slug} ${url.split('worker_id=')[1]}`);
    return { ok: true, json: async () => ({}) };
  };
}
new Function(fs.readFileSync(importPath, 'utf8'))();
(async () => {
  if (mode === 'deploy_all' || mode === 'deploy_conflict') {
    await window.importDeployAll();
    console.log(JSON.stringify({ out: { events, prompts } }));
    return;
  }
  if (mode === 'preview_race') {
    const older = window.importPreview();
    await new Promise(r => setImmediate(r));
    await window.importPreview();
    previews[0]();
    await older;
    await window.importApply();
    console.log(JSON.stringify({ out: { applied } }));
    return;
  }
  await window.importPreview();
  await window.importApply();
  for (let i = 0; i < 10; i++) await new Promise(r => setImmediate(r));
  console.log(JSON.stringify({ out: { refreshed, drafts, status: elements['import-apply-status'] && elements['import-apply-status'].textContent } }));
})().catch(err => console.log(JSON.stringify({ error: String(err && err.stack || err) })));
"""


def _run_import(collectors_set):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [
            node,
            "-e",
            _IMPORT_HARNESS,
            str(ROOT / "app/static/js/import.js"),
            str(ROOT / "app/static/js/app.js"),
            str(ROOT / "app/static/js/i18n.js"),
            str(ROOT / "app/i18n/en.json"),
            json.dumps(collectors_set),
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result["out"]


class TestSavingOneCollector:
    def test_it_keeps_what_was_typed_in_the_others(self):
        out = _run("save_keeps_the_other_cards")
        assert out["posted"] == [{"alpha_email": "a@example.com"}], "only the saved card is sent"
        assert out["beta"] == "typed-but-not-saved", "saving Alpha wiped what was typed in Beta"
        assert out["betaOpen"], "saving Alpha closed the Beta card"
        assert out["alpha"] == "a@example.com"
        assert not out["alphaInFold"], "a saved collector moves out of Not set up"


class TestARefreshAfterASave:
    def test_a_list_that_fails_keeps_every_card_and_what_was_typed(self):
        out = _run("a_list_that_fails_on_refresh_keeps_the_cards")
        assert out["cards"] == 2 and not out["failText"], "the refresh wiped the cards"
        assert out["beta"] == "typed-but-not-saved"
        assert "error" in out["toasts"], "the failure is said in a toast"

    def test_an_older_answer_never_draws_over_a_newer_one(self):
        out = _run("an_older_refresh_never_draws_over_a_newer_one")
        assert out["alpha"] == "a@example.com"
        assert out["beta"] == "b@example.com" and out["betaDefault"] == "b@example.com", (
            "the older refresh put back Beta's old value, and saving Beta again would send it"
        )

    def test_an_older_health_read_never_draws_over_a_newer_one(self):
        out = _run("an_older_health_read_never_draws_over_a_newer_one")
        assert out["body"] == "newer"
        assert out["health"] == [["newer"]]


class TestALateSettingsLoad:
    def test_a_failed_load_older_than_the_cards_leaves_them(self):
        out = _run("a_late_failed_settings_load_leaves_the_newer_cards")
        assert out["cards"] == 2, "the older load's failure wiped the newer cards"
        assert out["beta"] == "typed-but-not-saved"
        assert "text-fail" in out["env"], "the environment panel still says the load failed"
        assert out["nulled"] == 0, "the newer collectors and health notes stand"


class TestASavedCard:
    def test_an_edit_made_after_the_save_stays(self):
        out = _run("an_edit_after_a_dropped_refresh_stays")
        assert out["alpha"] == "a2@example.com", "the redraw reset an edit made after the save"
        assert out["secret"] == "", "a saved secret must not stay on screen"


class TestTheBellPoll:
    def test_each_poll_reaches_the_overview(self):
        out = _run("the_bell_poll_updates_the_overview")
        assert out["seen"] == [[], ["alpha"]], "the overview kept the page-load alerts, or got the bell's forecasts"
        assert out["last"] is None, "a failed poll is a failed check, not the last good answer"

    def test_an_older_empty_poll_cannot_clear_a_newer_observed_failure(self):
        out = _run("older_empty_alerts_arrive_after_a_collector_401")
        assert "HTTP 401" in out["bell"] and "All collectors healthy" not in out["bell"]
        assert "1 collector failed its last run" in out["rows"] and not out["clear"]

    def test_an_expiry_forecast_reaches_both_surfaces(self):
        out = _run("health_poll_follows_an_expiry_forecast")
        assert "Nothing needs your attention" in out["before"]["clear"]
        assert "All collectors healthy" in out["before"]["bell"]
        assert not out["forecast"]["clear"]
        assert "alpha login expires soon" in out["forecast"]["rows"]
        assert not out["forecastHref"]
        assert "Credential likely expires soon" in out["forecast"]["bell"]

    def test_a_failed_health_poll_reaches_both_surfaces(self):
        out = _run("a_health_poll_failure_is_never_all_clear")
        assert "Some checks could not load" in out["clear"]
        assert "Alerts unavailable" in out["bell"]

    def test_a_late_poll_cannot_undo_the_health_read_after_a_save(self):
        out = _run("a_save_and_a_poll_apply_the_same_health_sequence")
        assert "Credential likely expires soon" in out["bell"]
        assert "alpha login expires soon" in out["rows"] and not out["clear"]


class TestTheUpdateCheck:
    def test_a_failed_workers_read_is_never_no_worker(self):
        assert _run("a_failed_workers_read_is_a_failed_check")["update"] == [None]

    def test_an_older_empty_workers_read_cannot_hide_a_newer_failure(self):
        out = _run("older_empty_workers_arrive_after_a_502")
        assert out["update"] is None and "502" in out["card"]

    def test_an_unknown_release_cannot_give_an_all_clear(self):
        out = _run("an_unknown_release_is_a_failed_check")
        assert out["status"] == "Latest release not known"
        assert "Some checks could not load" in out["clear"]


class TestAFailedSave:
    def test_what_was_typed_survives_the_next_redraw(self):
        assert _run("a_failed_save_keeps_what_was_typed")["alpha"] == "typed@example.com"


class TestAPendingSave:
    def test_another_cards_redraw_leaves_it_alone(self):
        out = _run("a_pending_save_keeps_its_card_through_another_redraw")
        assert out["during"] == "typed@example.com", "a redraw reset a card whose save had not answered"
        assert out["after"] == "typed@example.com"


class TestTheToolbarLine:
    def test_it_waits_for_a_collector_to_be_set_up(self):
        out = _run("no_last_collection_line_before_a_collector_is_set_up")
        assert out["none"] == ""
        assert out["one"] == "Last collection less than a minute ago"


class TestTheExpiryChips:
    def test_they_clear_when_the_list_is_empty_or_the_read_fails(self):
        out = _run("expiry_chips_clear_when_health_is_empty_or_fails")
        assert "CHIP" in out["shown"]
        assert "CHIP" not in out["empty"]
        assert "CHIP" not in out["failed"]
        assert out["cardHidden"] and out["linkHidden"]


class TestTheFold:
    def test_a_collector_with_only_an_optional_value_is_set_up(self):
        out = _run("optional_only_value_is_set_up")
        assert not out["storjInFold"]
        assert out["betaInFold"]

    def test_a_list_that_did_not_load_is_not_an_empty_list(self):
        out = _run("meta_failure_is_said")
        assert "text-fail" in out["html"]
        assert "Could not load settings" in out["html"]
        assert out["note"] == ["collectors", None]


class TestTheUpdateCard:
    def test_a_late_answer_for_the_old_box_is_dropped(self):
        out = _run("late_update_answer_is_dropped")
        assert out["rendered"] == ["B"]
        assert out["updates"] == ["box-b"]


class TestAFailedCheck:
    def test_it_is_said_and_never_green(self):
        out = _run("a_failed_check_is_never_all_clear")
        alone = out["no_rows"]
        assert not alone["clearHidden"]
        assert alone["clear"] == "Some checks could not load. Reload the page to try again."
        assert alone["partialMark"]
        assert alone["idx"] == "Some checks failed" and "warn" in alone["idxClass"]
        assert alone["bar"] == "Some checks failed"
        beside = out["rows"]
        assert not beside["clearHidden"], "a failed check is said beside the rows too"
        assert beside["clear"] == "Some checks could not load. Reload the page to try again."


class TestAnImportThatStoresLogins:
    def test_it_refreshes_the_collectors(self):
        out = _run_import(["alpha"])
        assert out["status"], "the apply finished"
        assert out["refreshed"] == ["collectors"]

    def test_an_import_with_no_logins_leaves_them(self):
        assert _run_import([])["refreshed"] == []

    def test_an_older_preview_never_replaces_a_newer_one(self):
        assert _run_import("preview_race")["applied"] == "sample-2", "a late first check replaced the second"

    def test_deploy_all_reads_the_boxes_once_and_asks_first(self):
        events = _run_import("deploy_all")["events"]
        assert events == ["ask alpha 1", "ask beta 1", "deploy alpha 1", "deploy beta 1"], events

    def test_a_deploy_time_identity_question_names_what_already_deployed(self):
        out = _run_import("deploy_conflict")
        assert out["events"] == ["ask alpha 1", "ask beta 1", "deploy alpha 1", "confirm beta", "deploy beta 1"]
        assert len(out["prompts"]) == 1
        prompt = out["prompts"][0]
        assert "Already deployed in this batch" in prompt and "alpha on " in prompt
        assert "Device id is already in use" in prompt

    def test_a_failed_apply_still_refreshes(self):
        """The server can store drafts or logins before it fails."""
        out = _run_import("fail")
        assert out["status"] == "500"
        assert out["refreshed"] == ["collectors"]
        assert out["drafts"] == 1
