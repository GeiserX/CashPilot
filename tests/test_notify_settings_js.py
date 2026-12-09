"""Settings > Notifications in the browser: the real functions of app.js, run in node.

Two ways an edit the owner has not saved yet could be lost:

* A collector credential save or clear calls loadSettings again. If that redraws
  the Notifications section, the unsaved choices go back to the stored ones
  while the status still says "Not saved yet", and the next Save stores the old
  values. So loadSettings must not load Notifications; the page does it once.
* The reply to Save redraws the form. An edit made while the PUT runs would be
  drawn over, so the form is inert and Save is off until the reply is in.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
APP_JS = ROOT / "app/static/js/app.js"

_HARNESS = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const grab = name => {
  const i = src.indexOf(`function ${name}(`);
  if (i < 0) throw new Error(`${name} is not in app.js`);
  // A function of the CP namespace ends at the first brace back at its indent.
  const end = src.indexOf('\n  }\n', i);
  if (end < 0) throw new Error(`${name} has no end in app.js`);
  return src.slice(src.lastIndexOf('\n', i) + 1, end + 4);
};
const fns = ['loadSettings', 'loadCollectors', 'cardSnapshot', 'noteSavedCard', 'emptySentPasswords',
  'saveCollectorCredentials', 'clearServiceCredentials', 'saveNotifications']
  .map(grab).join('\n');

const urls = [];
let notifyLoads = 0;
let collectorDraws = 0;
let putBehaviour = 'ok';
let seenDuringPut = null;
const el = {
  'notify-container': { inert: false },
  'notify-save-status': { textContent: '' },
  'notify-quiet-on': { checked: true },
  'notify-quiet-from': { value: '21:00' },
  'notify-quiet-to': { value: '09:00' },
};
const saveBtn = { disabled: false };
const document = {
  getElementById: id => el[id] || null,
  querySelector: sel => (sel === '[data-action="saveNotifications"]' ? saveBtn : null),
  querySelectorAll: sel => (sel === '.collector-input' ? [{ dataset: { config: 'honeygain_email' }, value: 'a@example.com' }] : []),
};
const api = async (url, opts = {}) => {
  urls.push(`${opts.method || 'GET'} ${url}`);
  if (url === '/api/notifications' && opts.method === 'PUT') {
    seenDuringPut = { inert: el['notify-container'].inert, saveDisabled: saveBtn.disabled };
    await null;
    if (putBehaviour === 'fail') throw new Error('500 boom');
    return { settings: {}, groups: [] };
  }
  return url === '/api/config' ? {} : [];
};
const stubs = {
  populateCurrencyDropdown() {}, loadUpdateCard() {}, loadIdentities() {}, loadEncryptionKey() {},
  loadEarnerSecrets() {}, renderEnvVars() {}, renderCollectors() {}, loadCredentialHealth() {},
  settingsPanelsFailed() {}, toast() {}, closeModal() {}, askConfirm: async () => true,
  loadNotifications() { notifyLoads++; }, notifyKindsFromForm: () => ({}), renderNotifications() {},
  loadCollectorAlerts() {}, settingsNote() {}, drawCollectors() { collectorDraws++; }, inlineConfirm: async () => true,
  settingsLoadFailureMessage: () => '', escapeHtml: s => String(s), CSS: { escape: s => s },
};
const names = Object.keys(stubs);
const run = new Function('document', 'api', 't', ...names,
  `let _notifyGroups = [{ id: 'payouts' }]; let _notifyDays = [0];
   const _collectorSaved = new Map(); let _collectorReads = 0; let _settingsEnvReads = 0; let _pendingCollector = null;
   ${fns}; return { loadSettings, saveCollectorCredentials, clearServiceCredentials, saveNotifications };`,
)(document, api, globalThis.t || (k => k), ...names.map(n => stubs[n]));

(async () => {
  await run.saveCollectorCredentials();
  await run.clearServiceCredentials('honeygain', 'Honeygain');
  await new Promise(r => setTimeout(r, 0));
  const afterCredentials = { notifyLoads, urls: [...urls] };

  // The Settings page itself has the collectors panel: Save and Clear refresh
  // only the collectors there, through the real loadCollectors.
  // Each action's refresh is not awaited by the action: let it finish, then count.
  el['collectors-container'] = {};
  urls.length = 0;
  collectorDraws = 0;
  const notifyBefore = notifyLoads;
  await run.saveCollectorCredentials();
  await new Promise(r => setTimeout(r, 0));
  const afterSave = collectorDraws;
  await run.clearServiceCredentials('honeygain', 'Honeygain');
  await new Promise(r => setTimeout(r, 0));
  const onSettings = { notifyLoads: notifyLoads - notifyBefore, draws: [afterSave, collectorDraws - afterSave], urls: [...urls] };
  delete el['collectors-container'];

  await run.saveNotifications();
  const ok = { during: seenDuringPut, after: { inert: el['notify-container'].inert, saveDisabled: saveBtn.disabled } };

  putBehaviour = 'fail';
  seenDuringPut = null;
  await run.saveNotifications();
  const failed = {
    during: seenDuringPut,
    after: { inert: el['notify-container'].inert, saveDisabled: saveBtn.disabled },
    status: el['notify-save-status'].textContent,
  };
  console.log(JSON.stringify({ afterCredentials, onSettings, ok, failed }));
})().catch(err => { console.log(JSON.stringify({ error: String(err && err.stack || err) })); });
"""


@pytest.fixture(scope="module")
def result():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    data = json.loads(out.stdout)
    assert "error" not in data, data.get("error")
    return data


class TestCredentialSaveKeepsUnsavedNotifications:
    def test_saving_or_clearing_a_credential_does_not_reload_notifications(self, result):
        after = result["afterCredentials"]
        # Positive control: both credential actions really ran loadSettings.
        assert after["urls"].count("GET /api/config") == 2, after["urls"]
        assert after["notifyLoads"] == 0
        assert not any("/api/notifications" in u for u in after["urls"])

    def test_on_the_settings_page_save_and_clear_refresh_only_the_collectors(self, result):
        on = result["onSettings"]
        # Positive control: each action ran the real loadCollectors and drew the cards.
        assert on["urls"].count("GET /api/collectors/meta") == 2, on["urls"]
        assert on["draws"] == [1, 1]
        assert on["notifyLoads"] == 0
        assert not any("/api/notifications" in u for u in on["urls"])

    def test_the_settings_page_loads_notifications_once_at_start(self):
        src = APP_JS.read_text(encoding="utf-8")
        block = re.search(r"case 'settings': \{(.*?)\n        break;", src, re.S)
        assert block, "the settings page branch of the start-up switch is gone"
        assert block.group(1).count("loadNotifications();") == 1


class TestSaveLocksTheForm:
    def test_the_form_is_inert_and_save_off_while_the_put_runs(self, result):
        assert result["ok"]["during"] == {"inert": True, "saveDisabled": True}

    def test_both_come_back_after_the_reply(self, result):
        assert result["ok"]["after"] == {"inert": False, "saveDisabled": False}

    def test_both_come_back_after_a_failed_save(self, result):
        assert result["failed"]["during"] == {"inert": True, "saveDisabled": True}
        assert result["failed"]["after"] == {"inert": False, "saveDisabled": False}
        assert "500 boom" in result["failed"]["status"]
