"""The update card shows the answer of the worker that is selected, never an older one.

Picking another worker in the update card starts a new /api/update-info call
while the previous one may still be waiting. The card drew whichever answer
came back last, while the update button acts on the selected worker, so a slow
answer from the old worker could stand on the card of the new one.

loadUpdateCard and selectUpdateWorker run in node against the real app.js, with
api() answers released in a chosen order.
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
const from = src.indexOf('  let updateCardWorkerId = null;');
const to = src.indexOf('  // The URL comes from the worker');
if (from < 0 || to < from) { console.log(JSON.stringify({ error: 'update card code moved' })); process.exit(0); }
const { order, fail } = JSON.parse(process.argv[process.argv.length - 1]);
const pending = {};
const drawn = [];
const container = { set innerHTML(v) { drawn.push({ html: v }); } };
const env = {
  document: { getElementById: () => container },
  t: (k, p) => (p && p.error ? `${k}:${p.error}` : k),
  escapeHtml: (s) => String(s),
  onlineDeployWorkers: (ws) => ws,
  isDesktopWorker: () => false,
  api: (path) => {
    if (path === '/api/workers') return Promise.resolve([{ id: 1 }, { id: 2 }]);
    const id = Number(new URL(path, 'http://x').searchParams.get('worker_id'));
    return new Promise((resolve, reject) => {
      pending[id] = () => (fail.includes(id) ? reject(new Error(`down-${id}`)) : resolve({ worker: id }));
    });
  },
  renderUpdateCard: (info) => drawn.push({ info: info.worker }),
  // The Settings overview's note; the card itself is what this test reads.
  settingsNote: () => {},
};
const card = new Function(...Object.keys(env),
  `${src.slice(from, to)}; return { loadUpdateCard, selectUpdateWorker, selected: () => updateCardWorkerId };`
)(...Object.values(env));
const tick = () => new Promise((r) => setTimeout(r, 0));
(async () => {
  const first = card.loadUpdateCard();            // the card opens on worker 1
  await tick();
  card.selectUpdateWorker({ value: '2' });        // the owner picks worker 2 before 1 answers
  await tick();
  for (const id of order) { pending[id](); await tick(); }
  await first;
  await tick();
  console.log(JSON.stringify({ drawn, selected: card.selected() }));
})();
"""


def _run(order: list[int], fail: list[int] | None = None) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps({"order": order, "fail": fail or []})],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_a_late_answer_from_the_old_worker_is_dropped():
    result = _run(order=[2, 1])
    assert result["selected"] == 2
    assert result["drawn"] == [{"info": 2}]


def test_the_selected_worker_answering_last_is_drawn():
    result = _run(order=[1, 2])
    assert result["selected"] == 2
    assert result["drawn"] == [{"info": 2}]


def test_a_late_failure_from_the_old_worker_does_not_replace_the_card():
    result = _run(order=[2, 1], fail=[1])
    assert result["drawn"] == [{"info": 2}]


def test_the_selected_worker_failing_still_shows_its_own_error():
    result = _run(order=[1, 2], fail=[2])
    [entry] = result["drawn"]
    assert "down-2" in entry["html"]
