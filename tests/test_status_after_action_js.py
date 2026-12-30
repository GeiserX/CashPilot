"""After an action the page shows the state the box confirmed, without a reload.

Stop said "xmrig stopped" while the row kept "Running" with its live CPU use, and
the catalog stayed on what it had read when the page opened. The page read the
services once, straight away, and nothing read them again. An action now reads
every panel at once, and once more after the worker's next report, because one
the worker made just before the action can arrive last. The Manage window also
offered Stop, and no Start, for a copy that was stopped.

The real functions run in node with a fake server.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

APP_JS = Path(__file__).resolve().parent.parent / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const input = JSON.parse(process.argv[process.argv.length - 1]);
const grab = name => {
  const from = src.search(new RegExp(`  (async )?function ${name}\\(`));
  if (from < 0) throw new Error(`${name} moved`);
  return src.slice(from, src.indexOf('\n  }\n', from) + 4).trim();
};
// The body of any function, with every name it does not define taken from `known`.
const load = (name, known, before = '') => {
  const env = new Proxy(known, { has: () => true, get: (o, k) => (k in o ? o[k] : k === Symbol.unscopables ? undefined : () => '') });
  return new Function('env', `with (env) { ${before}; return (${grab(name)}); }`)(env);
};
const base = { t: globalThis.t, JSON, Object, Array, String, Number, Math, Set, Map, Boolean, Promise, encodeURIComponent, undefined,
  _isOwner: true, _canWrite: true };

async function action({ name, args, fails }) {
  const reads = [], timers = [];
  const panel = p => async () => { reads.push(p); };
  const panels = { loadServicesTable: panel('table'), dropUsedSignups: panel('catalog'), refreshOpenServiceDetail: panel('window') };
  const known = { ...base, ...panels,
    clearTimeout: id => { if (id) timers[id - 1] = null; },
    setTimeout: (fn, ms) => timers.push({ fn, ms }),
    api: async () => { if (fails) throw new Error('refused'); return {}; } };
  const consts = (src.match(/^  (const NEXT_REPORT_MS|let _nextReportTimer) = .*$/gm) || []).join('\n');
  known.refreshAccountLinks = load('refreshAccountLinks', known, consts);
  const run = load(name, known);
  await run(...args);
  await run(...args);
  const atOnce = reads.splice(0);
  const left = timers.filter(Boolean);
  for (const x of left) x.fn();
  await new Promise(r => setImmediate(r));
  return { atOnce, waits: left.map(x => x.ms), later: reads, armedAgain: timers.filter(Boolean).length - left.length };
}

function manage(status) {
  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
  const known = { ...base, escapeHtml: esc, globalThis };
  known.instanceState = load('instanceState', known);
  known.workerCopies = () => [{ slug: 'earnfm', status, instance: 1 }];
  const html = load('renderServiceDetail', known)({ slug: 'earnfm', name: 'EarnFM', deployed: true }, [{ id: 7, name: 'nas', status: 'online' }]);
  return [...html.matchAll(/data-action="workerAction"[^>]*data-a2="(\w+)"[^>]*>([^<]*)</g)].map(m => [m[1], m[2]]);
}

(async () => console.log(JSON.stringify(input.status ? manage(input.status) : await action(input))))();
"""


def _run(payload: dict):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps(payload)],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


_ACTIONS = {
    "stopService": ["earnfm", 7, 1],
    "startService": ["earnfm", 7, 1],
    "restartService": ["earnfm", 7, 1],
    "workerAction": ["earnfm", "stop", 7, 1],
}


@pytest.mark.parametrize("name", _ACTIONS)
def test_a_confirmed_action_reads_every_panel_now_and_once_after_the_next_report(name):
    got = _run({"name": name, "args": _ACTIONS[name]})
    # workerAction opens the window again, which is its one read of the service.
    assert set(got["atOnce"]) == {"table", "catalog", "window"} - ({"window"} if name == "workerAction" else set())
    # Two actions in a row leave one later read, after the 60 s report, and it stops there.
    assert len(got["waits"]) == 1
    assert 60_000 < got["waits"][0] <= 90_000
    assert set(got["later"]) == {"table", "catalog", "window"}
    assert got["armedAgain"] == 0


@pytest.mark.parametrize("name", _ACTIONS)
def test_a_refused_action_promises_no_new_state(name):
    got = _run({"name": name, "args": _ACTIONS[name], "fails": True})
    assert got["waits"] == []


@pytest.mark.parametrize(
    "name", ["stopEverywhere", "removeEverywhere", "removeService", "_applyDeployAnswer", "redeployCustomService"]
)
def test_the_longer_actions_end_in_the_same_reads(name):
    src = APP_JS.read_text(encoding="utf-8")
    start = re.search(rf"  (async )?function {name}\(", src).start()
    assert "refreshAccountLinks(true" in src[start : src.index("\n  }\n", start)]


@pytest.mark.parametrize(
    ("status", "second"),
    [
        ("running", ["stop", "Stop"]),
        ("restarting", ["stop", "Stop"]),
        ("exited", ["start", "Start"]),
        ("created", ["start", "Start"]),
        ("dead", ["start", "Start"]),
    ],
)
def test_the_manage_window_offers_start_for_a_copy_that_is_down(status, second):
    assert _run({"status": status}) == [["restart", "Restart"], second]
