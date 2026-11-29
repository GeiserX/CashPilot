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
  const box = { inputs: [], details: [], html: '' };
  Object.defineProperty(box, 'innerHTML', {
    get() { return box.html; },
    set(html) {
      box.html = html; box.inputs = []; box.details = [];
      const stack = [];
      for (const m of html.matchAll(/<details\b[^>]*>|<\/details>|<input\b[^>]*>/g)) {
        const tag = m[0];
        if (tag === '</details>') { stack.pop(); continue; }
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
const el = id => (elements[id] ||= { id, hidden: false, textContent: '', innerHTML: '', className: '',
  classes: new Set(), classList: { toggle(c, on) { on ? elements[id].classes.add(c) : elements[id].classes.delete(c); } } });
global.document = {
  readyState: 'complete', cookie: '',
  getElementById(id) {
    if (id === 'collectors-container') return container;
    if (id.startsWith('collector-')) {
      const d = container.details.find(x => x.id === id);
      return d ? { querySelectorAll: () => container.inputs.filter(i => i.closest(`#${id}`)) } : null;
    }
    return el(id);
  },
  querySelector: () => null,
  querySelectorAll: sel => (sel === '[data-idx-status]' ? idxEls : sel === '[data-chip]' ? [] : []),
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
async function api(url, opts = {}) {
  if (url === '/api/config' && opts.method === 'POST') { posted.push(opts.body.data); Object.assign(config, opts.body.data); return {}; }
  if (url === '/api/config') return JSON.parse(JSON.stringify(config));
  if (url === '/api/collectors/meta') { if (meta === null) throw new Error('down'); return meta; }
  if (url === '/api/workers') return [{ id: 1, name: 'box-a' }, { id: 2, name: 'box-b' }];
  if (url.startsWith('/api/update-info')) return new Promise(r => { deferred[url] = r; });
  throw new Error(`unexpected ${url}`);
}
const escapeHtml = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const earner = cut("  // The fleet's totals: earners whose passwords", '  let _earnerRows = [];');
const overview = cut('  // "a", "a and b", "a, b and c"', '  // The attention rows as HTML.');
const render = cut('  function renderSettingsOverview()', '  // The index: which section is on screen');
const collectors = cut('  function collectorHtml(', '  async function clearServiceCredentials');
const update = cut('  let updateCardWorkerId = null;', '  // The URL comes from the worker');
const failure = cut('  function settingsLoadFailureMessage(', '  function settingsPanelsFailed(');
const body = `
  const _isOwner = true;
  const _settings = {};
  let _collectorNames = {};
  const sanitizeHint = h => h;
  const credentialChip = () => '';
  const settingsNote = (part, value) => notes.push([part, value]);
  const toast = (msg, kind) => toasts.push([msg, kind]);
  const openCollectorSection = () => {};
  const loadCredentialHealth = () => {};
  const onlineDeployWorkers = w => w;
  const isDesktopWorker = () => false;
  const renderUpdateCard = info => updateInfo.push(info.tag);
  const settingsAttentionHtml = rows => rows.map(r => r.what).join('|');
  // What loadSettings does for the collectors, for a build that still calls it after a save.
  async function loadSettings() {
    const [c, m] = await Promise.all([api('/api/config'), api('/api/collectors/meta').catch(() => [])]);
    renderCollectors(m, c);
  }
  ${failure}
  ${earner}
  ${overview}
  ${render}
  ${collectors}
  ${update}
  return { renderCollectors, saveCollectorCredentials, loadUpdateCard, selectUpdateWorker,
    renderSettingsOverview, settingsOverview, settings: _settings };
`;
const cp = new Function('t', 'escapeHtml', 'api', 'notes', 'toasts', 'updateInfo', body)(window.t, escapeHtml, api, notes, toasts, updateInfo);
const settle = async () => { for (let i = 0; i < 20; i++) await new Promise(r => setImmediate(r)); };
const field = key => container.inputs.find(i => i.dataset.config === key);
const card = id => container.details.find(d => d.id === id);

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
        earners: [], update: false });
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


class TestSavingOneCollector:
    def test_it_keeps_what_was_typed_in_the_others(self):
        out = _run("save_keeps_the_other_cards")
        assert out["posted"] == [{"alpha_email": "a@example.com"}], "only the saved card is sent"
        assert out["beta"] == "typed-but-not-saved", "saving Alpha wiped what was typed in Beta"
        assert out["betaOpen"], "saving Alpha closed the Beta card"
        assert out["alpha"] == "a@example.com"
        assert not out["alphaInFold"], "a saved collector moves out of Not set up"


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
