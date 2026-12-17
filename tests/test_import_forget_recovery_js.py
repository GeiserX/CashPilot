"""N05: Forget on an imported draft says how to get it back.

Forget deletes the draft for good and there is no Undo. The prompt said only
that running containers are not touched, and success showed nothing at all.
The prompt now says that importing the same file again brings the settings
back, and a toast after the delete says it again.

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
const src = require('fs').readFileSync(process.argv[process.argv.length - 1], 'utf8');
const el = {};
const node = (id) => (el[id] ||= { id, hidden: false, value: '', textContent: '', innerHTML: '', files: [], disabled: false,
  classList: { toggle() {} }, closest() { return null; } });
['import-files', 'import-paste', 'import-source', 'import-preview', 'import-step2-wait', 'import-notices', 'import-rows',
 'import-skipped', 'import-status', 'import-apply-status', 'import-selection-status', 'import-apply', 'import-step2',
 'import-drafts-body'].forEach(node);
const document = {
  getElementById: id => el[id] || null,
  querySelector: () => ({}),
  querySelectorAll: () => [],
  addEventListener() {},
};
const calls = [], toasts = [], prompts = [];
const CP = {
  api: async (path, opts) => { calls.push([path, opts && opts.method]); return []; },
  inlineConfirm: async (_row, opts) => { prompts.push(opts.title); return true; },
  toast: (msg, kind) => toasts.push([msg, kind]),
  loadCollectors() {}, settingsNote() {},
};
globalThis.CSS = { escape: s => s };
const window = {};
new Function('document', 'CP', 't', 'window', 'TextEncoder', src)(document, CP, globalThis.t, window, TextEncoder);
(async () => {
  await window.importForget('honeygain');
  console.log(JSON.stringify({ prompts, toasts, deleted: calls.filter(([, m]) => m === 'DELETE').map(([p]) => p) }));
})();
"""


def test_forget_says_how_to_get_the_settings_back():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run([node, *NODE_T, "-e", _HARNESS, str(IMPORT_JS)], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    result = json.loads(out.stdout)
    assert result["deleted"] == ["/api/import/drafts/honeygain"]
    assert (
        "Importing the same file again brings back what came from the file, but any values you entered by hand must be typed again."
        in result["prompts"][0]
    )
    assert result["toasts"] == [
        [
            "Forgot the imported settings for honeygain. Import the same file again to bring back what came from the file; any values you entered by hand must be typed again.",
            "success",
        ]
    ], result
