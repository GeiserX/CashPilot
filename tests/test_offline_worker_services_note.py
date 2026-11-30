"""CashPilot-tvbx: an offline worker's services must not vanish from the dashboard in silence.

The dashboard's Deployed Services table lists what online workers report, so a
worker that stops reporting takes its rows with it. The fleet page said what it
left out; the dashboard said nothing. And /api/fleet/summary counted an offline
worker as unreachable only when its last report listed containers, so a worker
that lost Docker (no containers) and then went quiet was left out of the very
note that explains it.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from datetime import UTC, datetime, timedelta
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]


def _row(worker_id: int, status: str, containers: list[dict]) -> dict:
    stamp = (datetime.now(UTC) - timedelta(days=10)).strftime("%Y-%m-%d %H:%M:%S")
    return {
        "id": worker_id,
        "client_id": f"box-{worker_id}",
        "name": f"Box {worker_id}",
        "url": "",
        "status": status,
        "containers": json.dumps(containers),
        "apps": "[]",
        "system_info": "{}",
        "last_heartbeat": stamp,
        "api_key_enc": "enc:secret",
        "key_confirmed": 1,
        "key_issued_at": stamp,
    }


class TestFleetSummary:
    def _summary(self, rows: list[dict]) -> dict:
        from app.main import app

        with (
            patch("app.main._require_reader", return_value=None),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=rows),
        ):
            resp = TestClient(app, raise_server_exceptions=False).get("/api/fleet/summary")
        assert resp.status_code == 200
        return resp.json()

    def test_an_offline_worker_that_listed_nothing_is_still_unreachable(self):
        body = self._summary([_row(1, "offline", []), _row(2, "online", [{"slug": "a", "status": "running"}])])
        assert body["unreachable_workers"] == 1
        assert body["unreachable_containers"] == 0

    def test_an_offline_worker_with_containers_counts_them(self):
        body = self._summary([_row(1, "offline", [{"slug": "a"}, {"slug": "b"}])])
        assert body["unreachable_workers"] == 1
        assert body["unreachable_containers"] == 2

    def test_an_all_online_fleet_has_nothing_unreachable(self):
        body = self._summary([_row(1, "online", [{"slug": "a", "status": "running"}])])
        assert body["unreachable_workers"] == 0


def _node(script: str, arg: str, *, module: bool = False) -> object:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    flags = ["--input-type=module"] if module else []
    out = subprocess.run(
        [node, *NODE_T, *flags, "-e", script, arg], capture_output=True, text=True, check=True, timeout=30, cwd=ROOT
    )
    result = json.loads(out.stdout)
    assert not (isinstance(result, dict) and "error" in result), result
    return result


_DASHBOARD = r"""
const src = require('fs').readFileSync('app/static/js/app.js', 'utf8');
const from = src.indexOf('  function unreachableNote(');
if (from < 0) { console.log(JSON.stringify({ error: 'unreachableNote moved' })); process.exit(0); }
const body = src.slice(from, src.indexOf('\n  }\n', from) + 4);
const escapeHtml = (s) => String(s).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
const unreachableNote = new Function('escapeHtml', `${body}; return unreachableNote;`)(escapeHtml);
const cases = JSON.parse(process.argv[process.argv.length - 1]);
console.log(JSON.stringify(cases.map((workers) => unreachableNote(workers))));
"""

_ONLINE = {"status": "online", "container_count": 3}
_OFFLINE = {"status": "offline", "container_count": 4}
_BLIND_OFFLINE = {"status": "offline", "container_count": 0}
_LOCKED = {"status": "offline", "container_count": 2, "locked_out": True, "enrollment": "incomplete"}


class TestDashboardNote:
    def _notes(self, *fleets: list[dict]) -> list[str]:
        return _node(_DASHBOARD, json.dumps(list(fleets)))

    def test_the_services_table_says_what_an_offline_worker_leaves_out(self):
        (note,) = self._notes([_ONLINE, _OFFLINE])
        assert "4 containers on 1 unreachable worker are not counted above" in note
        assert 'href="/fleet"' in note

    def test_a_worker_that_listed_nothing_before_going_offline_is_named_too(self):
        (note,) = self._notes([_ONLINE, _BLIND_OFFLINE])
        assert "1 unreachable worker reported no containers before going offline" in note
        assert "it runs" in note

    def test_two_offline_workers_add_up(self):
        (note,) = self._notes([_OFFLINE, _BLIND_OFFLINE])
        assert "4 containers on 2 unreachable workers" in note

    def test_no_note_when_every_worker_reports_or_is_locked_out(self):
        assert self._notes([_ONLINE], [_ONLINE, _LOCKED], []) == ["", "", ""]


_FLEET = r"""
import {readFileSync} from 'node:fs';
const html = readFileSync('app/templates/fleet.html', 'utf8');
const fnStart = html.indexOf('async function loadFleet(');
let i = html.indexOf('{', fnStart), depth = 0, fnEnd = -1;
for (let j = i; j < html.length; j++) {
  if (html[j] === '{') depth++;
  else if (html[j] === '}' && --depth === 0) { fnEnd = j + 1; break; }
}
const loadFleetSrc = html.slice(fnStart, fnEnd);
const out = [];
for (const summary of JSON.parse(process.argv[process.argv.length - 1])) {
  const els = {
    'fleet-total-workers': { textContent: '' }, 'fleet-online-workers': { textContent: '' },
    'fleet-total-containers': { textContent: '' }, 'fleet-running-containers': { textContent: '' },
    'fleet-unreachable-note': { textContent: '', style: { display: 'none' } },
    'fleet-locked-out-note': { textContent: '', style: { display: 'none' } },
  };
  const document = { getElementById: (id) => els[id] || null };
  const CP = { api: async (url) => (url === '/api/fleet/summary' ? summary : url === '/api/workers' ? [] : { failed: true }) };
  const loadFleet = new Function(
    'document', 'CP', 'renderWorkers', 'loadFleetEconomics', 'loadPowerSettings',
    'let fleetRequest = 0; let pendingWorkerPowerSaves = 0; let _layers = null;\n' + loadFleetSrc + '\nreturn loadFleet;'
  )(document, CP, () => {}, () => {}, () => {});
  await loadFleet();
  const note = els['fleet-unreachable-note'];
  out.push({ text: note.textContent, shown: note.style.display !== 'none' });
}
console.log(JSON.stringify(out));
"""


def test_the_fleet_page_names_an_offline_worker_that_listed_nothing():
    base = {"total_workers": 2, "online_workers": 1, "total_containers": 1, "running_containers": 1}
    blind, none = _node(
        _FLEET,
        json.dumps(
            [
                {**base, "unreachable_workers": 1, "unreachable_containers": 0},
                {**base, "unreachable_workers": 0, "unreachable_containers": 0},
            ]
        ),
        module=True,
    )
    assert blind["shown"] and "reported no containers before going offline" in blind["text"]
    assert not none["shown"]
