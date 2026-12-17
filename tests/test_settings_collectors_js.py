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
const escapeHtml = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const polling = cut('  const _pollMarkup = new WeakMap();', '  function sanitizeHint(');
const forecasts = cut('  const CREDENTIAL_STATUS = {', '  // The status chip of one credential');
const earner = cut("  // The fleet's totals: earners whose passwords", '  let _earnerRows = [];');
const overview = cut('  // "a", "a and b", "a, b and c"', '  // The attention rows as HTML.');
const render = cut('  function renderSettingsOverview()', '  // The index: which section is on screen');
const collectors = cut('  function collectorHtml(', '  async function clearServiceCredentials');
const clearCreds = cut('  async function clearServiceCredentials', '  async function testCollectors(');
const update = cut('  let updateCardWorkerId = null;', '  // The URL comes from the worker');
const runUpdate = cut('  async function runSelfUpdate()', '  function renderEnvVars(');
const env = cut('  function renderEnvVars(', '  function toggleEnvSecret(');
const confirmInline = cut('  let _closeInlineConfirm = null;', '  let _settingsEnvReads = 0;');
const failure = cut('  function settingsLoadFailureMessage(', '  // --- About & Updates (issue #342)');
const settingsLoad = cut('  let _settingsEnvReads = 0;', '  // --- Device ids');
const health = cut('  let _healthReads = 0;', '  // --- The Settings overview: attention block');
const bell = cut('  let _collectorAlertRead = 0;', '  function openCollectorSection(');
const credModal = cut('  let _collectorMetaCache = null;', '    openModal(\'cred-modal\');');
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
  // The in-app yes/no dialog: each scenario sets global.answerAsk to answer it.
  const askConfirm = async (asked) => global.answerAsk(typeof asked === 'string' ? asked : asked.text);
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
  return { renderCollectors, saveCollectorCredentials, clearServiceCredentials, loadUpdateCard, selectUpdateWorker, runSelfUpdate, inlineConfirm,
    renderSettingsOverview, settingsOverview, loadCredentialHealth, loadSettings, loadCollectorAlerts, openCredentialModal,
    setDrawnRead: r => { _attentionDrawnRead = r; },
    setReader: v => { _isReader = v; },
    advanceAttentionRead: () => ++_attentionReads,
    settings: _settings };
`;
const cp = new Function('t', 'escapeHtml', 'api', 'notes', 'toasts', 'updateInfo', body)(window.t, escapeHtml, api, notes, toasts, updateInfo);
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
    global.answerAsk = () => true;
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
    global.answerAsk = message => { questions.push(message); return true; };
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
    return { disabled, posted, questions, expected: window.t('app.update.confirm') };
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
    global.MutationObserver = class {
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
    global.MutationObserver = class {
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
    global.answerAsk = () => true;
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
const listeners = {};
let waitingPicks = [];
global.document = {
  readyState: 'complete', cookie: '',
  getElementById: stub,
  addEventListener(type, handler) { listeners[type] = handler; },
  querySelectorAll: sel => {
    if (sel === '.import-pick:checked') return [{ dataset: { importSlug: 'alpha' } }];
    if (sel === '.import-pick:not(:checked)') return waitingPicks;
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
const toasts = [];
const draftNotes = [];
const draftWaits = [];
let applyCalls = 0;
let finishApply;
let workersFail = false;
let applied = null;
const sampleDraft = slug => ({ slug, name: slug, keys: [] });
global.CP = {
  async api(url, opts = {}) {
    if (url === '/api/import/preview') {
      const answer = { source: `sample-${previews.length + 1}`, source_name: 'Sample', rows: [], notices: [] };
      if (mode === 'preview_race' && !previews.length) return new Promise(r => previews.push(() => r(answer)));
      previews.push(null);
      return answer;
    }
    if (url.startsWith('/api/import/drafts/') && url.includes('/deploy')) {
      const slug = url.split('/')[4];
      events.push(`deploy ${slug} ${url.split('worker_id=')[1]}`);
      if (mode === 'deploy_names') {
        if (slug === 'alpha') {
          workersFail = true;
          await listeners.DOMContentLoaded();
        } else {
          prompts.push(opts.promptContext);
          throw new Error('deploy failed');
        }
      }
      return {};
    }
    if (url === '/api/import/apply' && mode === 'preview_race') { applied = opts.body.source; return { saved: [], collectors_set: [] }; }
    if (url === '/api/import/apply') {
      applyCalls++;
      if (mode === 'apply_pending') {
        if (applyCalls === 1) return new Promise(resolve => { finishApply = resolve; });
        throw new Error('duplicate apply');
      }
      if (setJson === '"fail"') throw new Error('500');
      return { saved: ['alpha'], collectors_set: JSON.parse(setJson) };
    }
    if (url === '/api/import/drafts') {
      drafts++;
      if (mode === 'draft_race') return new Promise((resolve, reject) => draftWaits.push({ resolve, reject }));
      return mode === 'deploy_names' ? [sampleDraft('alpha'), sampleDraft('beta')] : [];
    }
    if (url === '/api/workers') {
      if (workersFail) throw new Error('502');
      return mode === 'deploy_names' ? [{ id: 1, name: 'Example box', status: 'online' }] : [];
    }
    throw new Error(`unexpected ${url}`);
  },
  toast(message) { toasts.push(message); },
  settingsNote(part, value) { if (part === 'drafts') draftNotes.push(value); },
  inlineConfirm: async () => true,
  // The person changes the ticked boxes while the first question is open.
  async confirmPreflight(slug, ids) { events.push(`ask ${slug} ${ids.join(',')}`); ticked = ['2']; return true; },
  loadCollectors() { refreshed.push('collectors'); },
};
if (mode === 'deploy_conflict') {
  const app = fs.readFileSync(appPath, 'utf8');
  const askConfirm = async ({ text }) => { prompts.push(text); events.push('confirm beta'); return true; };
  CP.api = new Function('t', 'askConfirm', `${app.slice(app.indexOf('  async function api('), app.indexOf('  // One prompt at a time'))}; return api;`)(t, askConfirm);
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
  if (mode === 'deploy_names') {
    await listeners.DOMContentLoaded();
    await window.importDeployAll();
    console.log(JSON.stringify({ out: { toasts, prompts } }));
    return;
  }
  if (mode === 'draft_race') {
    const older = listeners.DOMContentLoaded();
    const failing = listeners.DOMContentLoaded();
    const newer = listeners.DOMContentLoaded();
    draftWaits[2].resolve([sampleDraft('latest-draft')]);
    await newer;
    draftWaits[1].reject(new Error('stale failure'));
    await failing;
    const afterFailure = stub('import-drafts-body').innerHTML;
    draftWaits[0].resolve([sampleDraft('old-draft'), sampleDraft('another-old-draft')]);
    await older;
    const html = stub('import-drafts-body').innerHTML;
    const currentFailure = listeners.DOMContentLoaded();
    draftWaits[3].reject(new Error('current failure'));
    await currentFailure;
    console.log(JSON.stringify({ out: { draftNotes, afterFailure, html, failed: stub('import-drafts-body').innerHTML } }));
    return;
  }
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
  if (mode === 'apply_pending') {
    const first = window.importApply();
    const disabled = stub('import-apply').disabled;
    const duplicate = window.importApply();
    finishApply({ saved: ['alpha'], collectors_set: [] });
    await Promise.all([first, duplicate]);
    waitingPicks = [{ dataset: { needs: '1' } }];
    listeners.change({ target: { closest: selector => selector === '.import-pick' } });
    console.log(JSON.stringify({ out: { applyCalls, disabled, restored: !stub('import-apply').disabled,
      status: stub('import-apply-status').textContent, reason: stub('import-selection-status').textContent } }));
    return;
  }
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


class TestCollectorReadingOrder:
    def test_the_dom_order_matches_the_phone_visual_order(self):
        out = _run("cards_stay_in_source_order")
        assert out["order"] == ["collector-alpha", "collector-beta", "collector-gamma", "collector-delta"]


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
        assert out["alpha"] == "original@example.com", "the redraw reset an edit back to the original value"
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

    def test_a_reader_session_does_not_ask_for_credential_health(self):
        out = _run("a_reader_session_does_not_ask_for_credential_health")
        assert out["healthAsked"] == 0
        assert out["health"] == []
        assert "Alerts unavailable" not in out["bell"]
        assert "All collectors healthy" in out["bell"]

    def test_a_late_poll_cannot_undo_the_health_read_after_a_save(self):
        out = _run("a_save_and_a_poll_apply_the_same_health_sequence")
        assert "Credential likely expires soon" in out["bell"]
        assert "alpha login expires soon" in out["rows"] and not out["clear"]

    def test_older_periodic_poll_commits_while_newer_poll_is_pending(self):
        out = _run("older_periodic_poll_commits_while_newer_poll_is_pending")
        assert "HTTP 401" in out["mid"]["bell"]
        assert "1 collector failed its last run" in out["mid"]["rows"]
        assert "All collectors healthy" in out["end"]["bell"]
        assert "Nothing needs your attention" in out["end"]["clear"]

    def test_older_bell_response_is_rejected_after_newer_dashboard_draw(self):
        out = _run("older_bell_response_rejected_after_newer_dashboard_draw")
        # The beaten answer is never drawn; the bell reads again and draws
        # the current one instead of waiting a poll.
        assert out["alertsNotes"] == 1
        assert '"platform":"stale"' not in out["published"]
        assert out["published"].startswith('[{"collected":true')
        assert "stale" not in out["bell"]


def test_fleet_repair_link_reports_meta_failure_and_retries():
    out = _run("fleet_repair_link_reports_meta_failure_and_retries")
    assert any(kind == "error" for _msg, kind in out["afterFail"]["toasts"])
    assert out["afterFail"]["href"] == ""
    assert out["afterUnknown"] == ""
    assert out["afterRetry"] == "/settings#collector-alpha"


def test_inline_confirm_restores_focus_only_when_opener_is_connected():
    assert _run("inline_confirm_restores_focus_on_cancel_only_when_connected") == {
        "connectedFocus": 1,
        "staleFocus": 0,
    }


def test_older_settings_load_keeps_newer_env_and_current_failure_hides_store():
    out = _run("older_settings_load_cannot_overwrite_newer_env_and_failure_hides_store")
    assert "Timezone" in out["afterSecond"]["html"]
    assert not out["afterSecond"]["storeHidden"]
    assert out["afterStaleFail"]["html"] == out["afterSecond"]["html"]
    assert not out["afterStaleFail"]["storeHidden"]
    assert out["afterStaleFail"]["env"] is not None
    assert "text-fail" in out["afterCurrentFail"]["html"]
    assert out["afterCurrentFail"]["storeHidden"]
    assert out["afterCurrentFail"]["env"] is None


def test_partial_collector_offers_clear_but_empty_omits_it():
    html = _run("partial_collector_offers_clear_but_empty_omits_it")["html"]
    assert 'data-action="clearServiceCredentials" data-a1="alpha"' in html
    assert 'data-action="clearServiceCredentials" data-a1="beta"' not in html


def test_accepted_password_clears_even_when_refresh_fails():
    out = _run("accepted_password_clears_even_when_refresh_fails")
    assert out["afterPost"] == ""
    assert out["afterRefreshFail"] == ""
    assert out["afterPostOkWithEdit"] == "secret-3"
    assert out["afterPostFail"] == "secret-4"


class TestTheUpdateCheck:
    def test_a_failed_workers_read_is_never_no_worker(self):
        assert _run("a_failed_workers_read_is_a_failed_check")["update"] == [None]

    def test_an_older_empty_workers_read_cannot_hide_a_newer_failure(self):
        out = _run("older_empty_workers_arrive_after_a_502")
        assert out["update"] is None and "502" in out["card"]

    def test_an_unknown_release_cannot_give_an_all_clear(self):
        out = _run("an_unknown_release_is_inconclusive")
        assert out["status"] == "Latest release not known"
        assert out["clear"] == out["status"] == out["idx"]
        assert out["withRows"]["rows"]
        assert not out["withRows"]["clear"]


class TestAClearedLogin:
    def test_its_alert_leaves_the_bell_and_the_overview_before_the_next_poll(self):
        """F65: Settings reread only the cards after a clear, so the bell kept "Fix credential" until a poll."""
        out = _run("a_cleared_login_leaves_the_bell_before_the_next_poll")
        assert out["deleted"] == ["alpha"]
        assert not [t for t in out["toasts"] if t[1] == "error"], out["toasts"]
        assert "HTTP 401 from alpha" in out["before"]["bell"]
        assert ["collector-problem", "alpha"] in out["before"]["keys"]
        for state in ("opened", "after"):
            assert "HTTP 401 from alpha" not in out[state]["bell"], state
            assert ["collector-problem", "alpha"] not in out[state]["keys"], state


class TestAFailedSave:
    def test_what_was_typed_survives_the_next_redraw(self):
        assert _run("a_failed_save_keeps_what_was_typed")["alpha"] == "typed@example.com"


class TestAPendingSave:
    def test_another_cards_redraw_leaves_it_alone(self):
        out = _run("a_pending_save_keeps_its_card_through_another_redraw")
        assert out["redrawn"] == {"betaDefault": "b@example.com", "alphaReplaced": True}, (
            "Beta's save never redrew the cards"
        )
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
        assert '<span class="badge badge-deployed">Configured</span>' in out["html"]
        assert 'data-action="clearServiceCredentials" data-a1="storj"' in out["html"]

    def test_an_imported_login_says_it_waits_and_when_collection_starts(self):
        html = _run("an_imported_login_says_when_collection_starts")["html"]
        alpha, beta = html.split('id="collector-beta"')
        assert '<span class="badge badge-warning">Imported, waiting</span>' in alpha
        assert "Configured" not in alpha
        assert "Collection starts when you deploy Alpha or press Save here." in alpha
        assert '<span class="badge badge-deployed">Configured</span>' in beta
        assert "Collection starts" not in beta

    def test_an_optional_value_cannot_replace_a_required_one(self):
        out = _run("missing_required_value_with_optional_value_set")
        assert ">Incomplete</span>" in out["html"]
        assert "collector-setup" in out["rows"]
        assert "first-collection" not in out["rows"]
        assert not out["last"]

    def test_refresh_restores_open_and_closed_hints(self):
        out = _run("collector_hints_keep_both_disclosure_states")
        assert out["before"] == [False, True]
        assert out["after"] == [True, False]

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

    def test_update_waits_for_the_new_selection(self):
        out = _run("switching_boxes_disables_the_previous_update")
        assert out["disabled"]
        assert out["posted"] == ["/api/update?worker_id=2"]
        assert out["questions"] == [out["expected"]]


def test_an_incomplete_collector_is_never_counted_as_in_order():
    out = _run("incomplete_collector_is_not_in_order")
    only = out["onlyPartial"]
    assert "collector-setup" in only["rows"], "the attention row still asks to finish it"
    assert not any("services set up" in line for line in only["fine"]), only["fine"]
    assert "1 of 2 services set up" in out["partialAndSet"]["fine"], out["partialAndSet"]["fine"]


def test_a_cleared_password_is_emptied_even_when_the_refresh_fails():
    out = _run("cleared_password_empties_even_when_refresh_fails")
    assert out["afterDeleteFail"] == "typed-1"
    assert out["deleted"] == ["alpha"]
    assert out["afterDelete"] == ""
    assert out["afterRefreshFail"] == "", "Save would send the password the owner just cleared"
    assert out["emailAfterDeleteFail"] == "a@example.com"
    assert out["emailAfterRefreshFail"] == "", "Clear drops every field, so Save must not send the email back"
    # The cards stay, but they may be out of date: the overview says a check failed.
    assert out["cardKept"]
    assert out["collectorsIsNull"], "the failed refresh must be noted as null, not left unknown"
    assert "Some checks could not load" in out["clear"]


def test_inline_confirmation_cancels_when_its_holder_is_removed():
    assert _run("detached_inline_confirmation_is_cancelled") == {
        "cancelled": False,
        "confirmed": True,
        "disconnected": True,
    }


def test_environment_check_reports_failure_and_shows_effective_values():
    out = _run("env_checks_show_failure_and_use_effective_values")
    assert not out["waiting"]
    assert out["failed"]["env"] is None
    assert "Could not load settings" in out["failed"]["html"]
    assert out["done"] and out["partial"]
    assert "No environment variable info available" in out["empty"]
    assert "effective-zone" in out["value"]
    assert "stored-zone" not in out["value"]


class TestAFailedCheck:
    def test_it_is_said_and_never_green(self):
        out = _run("a_failed_check_is_never_all_clear")
        alone = out["no_rows"]
        assert not alone["clearHidden"]
        assert alone["clear"] == "Some checks could not load (Credential encryption key). Reload the page to try again."
        assert alone["partialMark"]
        assert alone["idx"] == "Some checks failed" and "warn" in alone["idxClass"]
        assert alone["bar"] == "Some checks failed"
        beside = out["rows"]
        assert not beside["clearHidden"], "a failed check is said beside the rows too"
        assert beside["clear"] == "Some checks could not load (Device ids). Reload the page to try again."


class TestAnImportThatStoresLogins:
    def test_it_refreshes_the_collectors(self):
        out = _run_import(["alpha"])
        assert out["status"] == "Saved 1 service."
        assert out["refreshed"] == ["collectors"]

    def test_an_import_with_no_logins_leaves_them(self):
        out = _run_import([])
        assert out["status"] == "Saved 1 service."
        assert out["refreshed"] == []

    def test_apply_is_single_flight_and_selection_changes_keep_its_result(self):
        out = _run_import("apply_pending")
        assert out["applyCalls"] == 1 and out["disabled"] and out["restored"]
        assert out["status"] == "Saved 1 service."
        assert "needs a value first" in out["reason"]

    def test_only_the_newest_draft_read_updates_the_page(self):
        out = _run_import("draft_race")
        assert out["draftNotes"] == [1, None]
        assert "latest-draft" in out["afterFailure"]
        assert out["html"] == out["afterFailure"]
        assert "current failure" in out["failed"]

    def test_deploy_keeps_target_names_when_refresh_cannot_read_workers(self):
        out = _run_import("deploy_names")
        assert any("beta on worker Example box: deploy failed" in toast for toast in out["toasts"])
        assert "alpha on Example box" in out["prompts"][0]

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
