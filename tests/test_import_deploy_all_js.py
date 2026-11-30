"""Deploy all sends every imported draft to the workers ticked when it was pressed.

Deploy all read the ticked worker boxes again for each draft. A box ticked or
unticked while the run was underway sent the later drafts somewhere else than
the first ones, and with no box ticked it warned once per draft.

chosenWorkers, deploySlug and importDeployAll run in node against the real
import.js, with the ticks changed while the first draft deploys.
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
const from = src.indexOf('  function chosenWorkers(');
const to = src.indexOf('  window.importForget');
if (from < 0 || to < from) { console.log(JSON.stringify({ error: 'import deploy code moved' })); process.exit(0); }
const { ticked, retickTo } = JSON.parse(process.argv[process.argv.length - 1]);
let ticks = ticked;
const drafts = ['alpha', 'beta', 'gamma'];
const calls = [];
const toasts = [];
const document = {
  querySelectorAll: (sel) => {
    if (sel === '.import-worker:checked') return ticks.map((wid) => ({ dataset: { wid } }));
    if (sel === '[data-import-draft]') return drafts.map((importDraft) => ({ dataset: { importDraft } }));
    throw new Error(`unexpected selector ${sel}`);
  },
};
const CP = {
  confirmPreflight: async () => true,
  toast: (m, kind) => toasts.push([m, kind]),
  api: async (path) => {
    calls.push(path);
    // The owner changes the ticks while the first draft is deploying.
    if (retickTo) ticks = retickTo;
    return {};
  },
};
const window = {};
// The page's worker list, which chosenWorkers reads names from; ids are enough here.
const workers = [];
new Function('document', 'CP', 't', 'window', 'workers', src.slice(from, to))(document, CP, (k) => k, window, workers);
(async () => {
  await window.importDeployAll();
  const sent = calls.map((p) => {
    const u = new URL(p, 'http://x');
    return [decodeURIComponent(u.pathname.split('/')[4]), u.searchParams.get('worker_id')];
  });
  console.log(JSON.stringify({ sent, warnings: toasts.filter(([, k]) => k === 'warning').map(([m]) => m) }));
})();
"""


def _run(ticked: list[str], retick_to: list[str] | None = None) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(IMPORT_JS), json.dumps({"ticked": ticked, "retickTo": retick_to})],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_every_draft_goes_to_the_workers_ticked_when_it_was_pressed():
    result = _run(ticked=["1"], retick_to=["2"])
    assert result["sent"] == [["alpha", "1"], ["beta", "1"], ["gamma", "1"]]


def test_each_draft_goes_to_every_ticked_worker():
    result = _run(ticked=["1", "2"])
    assert result["sent"] == [[slug, wid] for slug in ("alpha", "beta", "gamma") for wid in ("1", "2")]


def test_no_tick_warns_once_and_deploys_nothing():
    result = _run(ticked=[])
    assert result["sent"] == []
    assert result["warnings"] == ["import.deploy.tick"]
