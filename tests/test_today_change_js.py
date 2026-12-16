"""F95: Today shows no comparison while nothing has been collected.

The summary sends today_change 0.0 whenever yesterday earned nothing, which is
every empty install. The Dashboard printed it as "+0.0%" beside "Nothing
collected yet": a comparison of two figures that were never measured. The API
keeps its shape (the Rust server sends the same 0.0); the page leaves the
change blank while has_readings is false, as it already does for an
uncomputed month change.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const cut = (head) => {
  const from = src.indexOf(head);
  if (from < 0) { console.log(JSON.stringify({ error: `${head} moved` })); process.exit(0); }
  return src.slice(from, src.indexOf('\n  }\n', from) + 4);
};
const card = JSON.parse(process.argv[process.argv.length - 1]);
const els = {};
const el = (id) => (els[id] ||= { id, textContent: '', title: '', className: '', style: { display: 'none' },
  classList: { set: new Set(), toggle(c, on) { on ? this.set.add(c) : this.set.delete(c); } } });
const document = { getElementById: (id) => el(id) };
const setChangeIndicator = new Function('document', `${cut('  function setChangeIndicator(')}; return setChangeIndicator;`)(document);
const env = {
  api: async () => card,
  document,
  formatCurrency: (v) => `$${v}`,
  setTextContent: (id, v) => { el(id).textContent = v; },
  setChangeIndicator,
  toast: (m) => { throw new Error(m); },
  readingAge: () => null,
};
const load = new Function(...Object.keys(env), `${cut('  async function loadDashboardStats(')}; return loadDashboardStats;`)(...Object.values(env));
(async () => {
  await load();
  console.log(JSON.stringify({ today: el('today-change').textContent, month: el('month-change').textContent }));
})();
"""


def _changes(card: dict) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps(card)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


_EMPTY = {"total": 0, "today": 0, "month": 0, "today_change": 0.0, "month_change": None, "has_readings": False}


def test_no_readings_shows_no_today_change():
    assert _changes(_EMPTY) == {"today": "", "month": ""}


def test_a_measured_change_still_shows():
    card = {**_EMPTY, "today": 3, "month": 3, "today_change": 50.0, "has_readings": True}
    assert _changes(card)["today"] == "+50.0%"
