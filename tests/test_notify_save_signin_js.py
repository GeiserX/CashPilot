"""F99: a Notifications save refused because the session ended offers a way to sign in.

The PUT came back 401 and the section said "Could not save: Not authenticated"
beside the kept draft, with no sign-in action anywhere in it. Signing in again
on this page would reload it and lose the draft, so the status now carries a
link that opens the sign-in page in a new tab; Save here works once that is
done. Any other failure reads as before, with no link.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

APP_JS = Path(__file__).resolve().parent.parent / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const { status } = JSON.parse(process.argv[process.argv.length - 1]);
const grab = name => {
  const i = src.indexOf(`  async function ${name}(`);
  if (i < 0) { console.log(JSON.stringify({ error: `${name} moved` })); process.exit(0); }
  return src.slice(i, src.indexOf('\n  }\n', i) + 4);
};
const node = (tag) => ({ tag, textContent: '', children: [], href: '', target: '', rel: '',
  append(...kids) { for (const k of kids) { if (typeof k === 'string') this.textContent += k; else { this.children.push(k); this.textContent += k.textContent; } } } });
const el = {
  'notify-container': { inert: false },
  'notify-save-status': node('span'),
  'notify-quiet-on': { checked: false },
  'notify-quiet-from': { value: '22:30' },
  'notify-quiet-to': { value: '07:00' },
};
const document = {
  getElementById: id => el[id] || null,
  querySelector: () => null,
  createElement: tag => node(tag),
};
// The real api(): its 401 must reach the caller with its status.
globalThis.fetch = async () => ({ ok: false, status, json: async () => ({ detail: 'Not authenticated' }) });
const env = { document, t: globalThis.t, notifyKindsFromForm: () => ({}), renderNotifications() {},
  askStepUp: async () => null, askConfirm: async () => false };
const run = new Function(...Object.keys(env),
  `globalThis.CP_BASE = '/cp'; let _notifyGroups = [{ id: 'payouts' }]; let _notifyDays = [0];
   ${grab('api')}; ${grab('saveNotifications')}; return saveNotifications;`)(...Object.values(env));
(async () => {
  await run();
  const s = el['notify-save-status'];
  const link = s.children.find(c => c.tag === 'a') || null;
  console.log(JSON.stringify({ text: s.textContent, link: link && { href: link.href, target: link.target, rel: link.rel, text: link.textContent } }));
})();
"""


def _save(status: int) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps({"status": status})],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_an_ended_session_offers_sign_in_in_a_new_tab():
    result = _save(401)
    assert result["text"].startswith("Could not save: Not authenticated")
    assert result["link"] == {
        "href": "/cp/login",
        "target": "_blank",
        "rel": "noopener",
        "text": "Sign in again in a new tab, then save here. Your changes are kept.",
    }


def test_another_failure_has_no_sign_in_link():
    result = _save(500)
    assert result["link"] is None
    assert result["text"] == "Could not save: Not authenticated"
