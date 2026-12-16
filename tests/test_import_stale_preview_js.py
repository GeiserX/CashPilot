"""F81: a new file, pasted text or tool withdraws the preview made from the old ones.

Import previewed CashFactory files; the owner then switched the tool and
picked InternetIncome files. The page still showed "Read as CashFactory." with
Save ready, and Save sent the CashFactory files it had kept from that preview.
Changing any input now hides the preview and forgets those files, so Save asks
for a new check first.

The whole import.js runs in node against a small fake page.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

IMPORT_JS = Path(__file__).resolve().parent.parent / "app/static/js/import.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const { change, failCheck } = JSON.parse(process.argv[process.argv.length - 1]);
const el = {};
const node = (id) => (el[id] ||= { id, hidden: false, value: '', textContent: '', innerHTML: '', files: [], disabled: false,
  classList: { toggle() {} }, closest(sel) { return sel.split(',').some(s => s.trim() === `#${id}`) ? this : null; } });
['import-files', 'import-paste', 'import-source', 'import-preview', 'import-step2-wait', 'import-notices', 'import-rows',
 'import-skipped', 'import-status', 'import-apply-status', 'import-selection-status', 'import-apply', 'import-step2',
 'import-drafts-body'].forEach(node);
el['import-source'].value = 'auto';
el['import-files'].files = [{ name: 'cashfactory.env', size: 10, text: async () => 'A=1' }];
const picks = () => [...el['import-rows'].innerHTML.matchAll(/<input[^>]*class="import-pick"[^>]*>/g)].map(m => ({
  checked: / checked/.test(m[0]), dataset: { importSlug: /data-import-slug="([^"]+)"/.exec(m[0])[1], needs: '' } }));
const listeners = {};
const document = {
  getElementById: id => el[id] || null,
  querySelectorAll: sel => sel === '.import-pick:checked' ? picks().filter(p => p.checked)
    : sel === '.import-pick:not(:checked)' ? picks().filter(p => !p.checked) : [],
  addEventListener: (type, fn) => (listeners[type] ||= []).push(fn),
};
const calls = [];
const CP = {
  api: async (path, opts) => {
    calls.push([path, opts && opts.body && opts.body.files && opts.body.files.map(f => f.name)]);
    if (path === '/api/import/preview') {
      if (failCheck) throw new Error('cashfactory.env, line 4, column 1: this file is damaged.');
      return { source: 'cashfactory', source_name: 'CashFactory', rows: [{ slug: 'honeygain', name: 'Honeygain', state: 'ready', selected: true, fields: [] }] };
    }
    if (path === '/api/import/apply') return { saved: ['honeygain'] };
    return [];
  },
  toast() {}, loadCollectors() {}, settingsNote() {},
};
const window = {};
new Function('document', 'CP', 't', 'window', 'TextEncoder', src)(document, CP, globalThis.t, window, TextEncoder);
(async () => {
  await window.importPreview();
  const before = { previewShown: !el['import-preview'].hidden, checkError: el['import-status'].textContent };
  const target = el[change];
  if (change === 'import-files') target.files = [{ name: 'properties.conf', size: 10, text: async () => 'B=2' }];
  if (change === 'import-source') target.value = 'internetincome';
  if (change === 'import-paste') target.value = 'C=3';
  for (const fn of listeners[change === 'import-paste' ? 'input' : 'change'] || []) fn({ target });
  await window.importApply();
  console.log(JSON.stringify({ before, previewShown: !el['import-preview'].hidden,
    applied: calls.filter(([p]) => p === '/api/import/apply').map(([, files]) => files),
    status: el['import-apply-status'].textContent, checkError: el['import-status'].textContent }));
})();
"""


def _run(change: str, fail_check: bool = False) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(IMPORT_JS), json.dumps({"change": change, "failCheck": fail_check})],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


@pytest.mark.parametrize("change", ["import-files", "import-source", "import-paste"])
def test_a_changed_input_withdraws_the_old_preview(change):
    result = _run(change)
    assert result["before"]["previewShown"]
    assert not result["previewShown"]
    assert result["applied"] == []
    assert result["status"] == "Check the files before saving."


@pytest.mark.parametrize("change", ["import-files", "import-source", "import-paste"])
def test_a_changed_input_clears_the_failed_check_error(change):
    """F81 review: a replacement file must not sit under the old file's line error."""
    result = _run(change, fail_check=True)
    assert "line 4" in result["before"]["checkError"]
    assert result["checkError"] == ""
