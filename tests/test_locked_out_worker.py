"""CashPilot-u941: a locked-out worker is shown as merely 'unreachable', so the operator cannot fix it.

When a worker presents the shared key past WORKER_KEY_CONFIRM_WINDOW with
key_confirmed = 0, _authenticate_worker_heartbeat already refuses it with 401
and logs that the operator must remove the worker in the Fleet page so it can
enroll again. Before this fix, that lockout state was collapsed into
"unreachable" in /api/fleet/summary and in the Fleet UI ("keep running and
earning while their worker is offline -- CashPilot just cannot see them right
now"), so the operator saw a transient network outage instead of an active
refusal requiring removal.
"""

from __future__ import annotations

import json
import subprocess
from datetime import UTC, datetime, timedelta
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

ROOT = Path(__file__).resolve().parents[1]


def _stamp(**delta) -> str:
    return (datetime.now(UTC) - timedelta(**delta)).strftime("%Y-%m-%d %H:%M:%S")


def _worker_row(
    *,
    worker_id: int = 1,
    client_id: str = "android-1",
    name: str = "OPPO CPH1951",
    status: str = "offline",
    key_confirmed: int = 0,
    key_issued_at: str | None = None,
    containers: list[dict] | None = None,
    apps: list[dict] | None = None,
    system_info: dict | None = None,
) -> dict:
    return {
        "id": worker_id,
        "client_id": client_id,
        "name": name,
        "url": "",
        "status": status,
        "containers": json.dumps(containers or []),
        "apps": json.dumps(apps or []),
        "system_info": json.dumps(system_info or {}),
        "last_heartbeat": _stamp(hours=28),
        "api_key_enc": "enc:secret",
        "key_confirmed": key_confirmed,
        "key_issued_at": key_issued_at,
    }


@pytest.fixture
def client():
    from app.main import app

    return TestClient(app, raise_server_exceptions=False)


class TestWorkerApiLockedOutFlag:
    def test_list_workers_marks_incomplete_enrollment_as_locked_out(self, client):
        rows = [
            _worker_row(
                worker_id=1, client_id="locked", name="Phone A", key_confirmed=0, key_issued_at=_stamp(hours=28)
            ),
            _worker_row(
                worker_id=2, client_id="pending", name="Phone B", key_confirmed=0, key_issued_at=_stamp(hours=2)
            ),
            _worker_row(
                worker_id=3,
                client_id="ok",
                name="Server C",
                status="online",
                key_confirmed=1,
                key_issued_at=_stamp(days=30),
            ),
        ]
        owner = {"id": 1, "username": "owner", "role": "owner"}
        with (
            patch("app.main._require_auth_api", return_value=owner),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=rows),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        ):
            resp = client.get("/api/workers")

        assert resp.status_code == 200
        by_cid = {w["client_id"]: w for w in resp.json()}
        assert by_cid["locked"]["enrollment"] == "incomplete"
        assert by_cid["locked"]["locked_out"] is True
        assert by_cid["pending"]["enrollment"] == "pending"
        assert by_cid["pending"]["locked_out"] is False
        assert by_cid["ok"]["enrollment"] == "confirmed"
        assert by_cid["ok"]["locked_out"] is False

    def test_get_worker_includes_locked_out_flag(self, client):
        row = _worker_row(worker_id=7, client_id="locked-7", key_confirmed=0, key_issued_at=_stamp(hours=30))
        owner = {"id": 1, "username": "owner", "role": "owner"}
        with (
            patch("app.main._require_auth_api", return_value=owner),
            patch("app.main.database.get_worker", new_callable=AsyncMock, return_value=row),
        ):
            resp = client.get("/api/workers/7")

        assert resp.status_code == 200
        body = resp.json()
        assert body["enrollment"] == "incomplete"
        assert body["locked_out"] is True


class TestFleetSummarySeparatesLockedOutFromUnreachable:
    def test_locked_out_workers_are_not_counted_as_unreachable(self, client):
        """Reproduces the live incident: 2 locked-out Android workers with 16 apps."""
        apps_8 = [{"slug": f"app-{i}", "running": True} for i in range(8)]
        rows = [
            _worker_row(
                worker_id=1,
                client_id="phone-1",
                name="Phone 1",
                status="offline",
                key_confirmed=0,
                key_issued_at=_stamp(hours=28),
                apps=apps_8,
                system_info={"device_type": "android", "os": "Android"},
            ),
            _worker_row(
                worker_id=2,
                client_id="phone-2",
                name="Phone 2",
                status="offline",
                key_confirmed=0,
                key_issued_at=_stamp(hours=28),
                apps=apps_8,
                system_info={"device_type": "android", "os": "Android"},
            ),
        ]
        with (
            patch("app.main._require_reader", return_value=None),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=rows),
        ):
            resp = client.get("/api/fleet/summary")

        assert resp.status_code == 200
        body = resp.json()
        assert body["locked_out_workers"] == 2
        assert body["locked_out_containers"] == 16
        assert body["unreachable_workers"] == 0
        assert body["unreachable_containers"] == 0

    def test_mixed_fleet_counts_locked_out_and_unreachable_separately(self, client):
        rows = [
            _worker_row(
                worker_id=1,
                client_id="locked-empty",
                status="offline",
                key_confirmed=0,
                key_issued_at=_stamp(hours=40),
                containers=[],
            ),
            _worker_row(
                worker_id=2,
                client_id="offline-confirmed",
                status="offline",
                key_confirmed=1,
                key_issued_at=_stamp(days=10),
                containers=[{"slug": "honeygain", "status": "running"}, {"slug": "grass", "status": "running"}],
            ),
            _worker_row(
                worker_id=3,
                client_id="online-box",
                status="online",
                key_confirmed=1,
                key_issued_at=_stamp(days=10),
                containers=[{"slug": "pawns", "status": "running"}],
            ),
        ]
        with (
            patch("app.main._require_reader", return_value=None),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=rows),
        ):
            resp = client.get("/api/fleet/summary")

        assert resp.status_code == 200
        body = resp.json()
        assert body["total_workers"] == 3
        assert body["online_workers"] == 1
        assert body["total_containers"] == 1
        assert body["running_containers"] == 1
        assert body["locked_out_workers"] == 1
        assert body["locked_out_containers"] == 0
        assert body["unreachable_workers"] == 1
        assert body["unreachable_containers"] == 2


class TestFleetUiRendersLockedOutState:
    def _run_node(self, script: str) -> dict:
        proc = subprocess.run(
            ["node", "--input-type=module", "-e", script],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        assert proc.returncode == 0, f"node failed:\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        return json.loads(proc.stdout)

    def test_worker_row_shows_locked_out_and_remove_guidance(self):
        script = r"""
import {readFileSync} from 'node:fs';
import './scripts/i18n_stub.mjs';

const html = readFileSync('app/templates/fleet.html', 'utf8');
function extract(name) {
  const start = html.indexOf(`function ${name}(`);
  if (start < 0) throw new Error(`missing ${name}`);
  let i = html.indexOf('{', start), depth = 0;
  for (let j = i; j < html.length; j++) {
    if (html[j] === '{') depth++;
    else if (html[j] === '}' && --depth === 0) return html.slice(start, j + 1);
  }
  throw new Error(`unbalanced ${name}`);
}

const el = { innerHTML: '', querySelectorAll: () => [] };
const document = { getElementById: id => (id === 'fleet-workers' ? el : null) };
const CP = { fmtTimestamp: () => ({ text: '28h ago', title: 'UTC' }) };
const brk = s => String(s ?? '');
const renderWorkers = new Function(
  'document', 'CP', 'brk', '_isOwner', '_isolation', '_layers',
  ['countWorkerNames', 'esc', 'staleNote', 'renderContainers', 'renderApps', 'renderFence', 'renderLayers', 'renderMiners', 'renderWorkers']
    .map(extract).join('\n') + '\nreturn renderWorkers;'
)(document, CP, brk, true, {}, null);

renderWorkers([{
  id: 1,
  client_id: '5bdadbc5',
  name: 'OPPO CPH1951',
  status: 'offline',
  enrollment: 'incomplete',
  locked_out: true,
  apps: [{ slug: 'honeygain', running: true }],
  system_info: { device_type: 'android', os: 'Android' },
  last_heartbeat: '2026-08-06 00:00:00',
}]);
const lockedHtml = el.innerHTML;

renderWorkers([{
  id: 2,
  client_id: 'srv-offline',
  name: 'Basement',
  status: 'offline',
  enrollment: 'confirmed',
  locked_out: false,
  containers: [{ slug: 'honeygain', status: 'running' }],
  system_info: { os: 'Linux' },
  last_heartbeat: '2026-08-06 00:00:00',
}]);
const offlineHtml = el.innerHTML;

console.log(JSON.stringify({ lockedHtml, offlineHtml }));
"""
        out = self._run_node(script)
        locked = out["lockedHtml"]
        offline = out["offlineHtml"]

        # Locked-out row: distinct LOCKED OUT state and remediation next to Remove
        assert "LOCKED OUT" in locked
        assert "flag-fail" in locked
        assert "worker-locked-out" in locked
        # Said in words, not by the square's colour alone (F98).
        assert '<div class="cell-sub w-state text-fail">locked out</div>' in locked
        act_cell = locked[locked.index('class="w-act"') :]
        assert "1.0.0 or later" in act_cell
        assert "make sure /data is writable and persistent. Then remove it" in act_cell
        assert "btn-remove-worker" in act_cell

        # Merely offline row: stays offline/not reporting, no LOCKED OUT banner
        assert "LOCKED OUT" not in offline
        assert "remove it so it can enroll again" not in offline.lower()
        assert "worker-off" in offline
        assert '<div class="cell-sub w-state text-fail">not reporting</div>' in offline

    def test_fleet_summary_note_distinguishes_locked_out_from_unreachable(self):
        script = r"""
import {readFileSync} from 'node:fs';
import './scripts/i18n_stub.mjs';

const html = readFileSync('app/templates/fleet.html', 'utf8');
function extract(name) {
  const start = html.indexOf(`function ${name}(`);
  if (start < 0) throw new Error(`missing ${name}`);
  let i = html.indexOf('{', start), depth = 0;
  for (let j = i; j < html.length; j++) {
    if (html[j] === '{') depth++;
    else if (html[j] === '}' && --depth === 0) return html.slice(start, j + 1);
  }
  throw new Error(`unbalanced ${name}`);
}

const fnStart = html.indexOf('async function loadFleet(');
let i = html.indexOf('{', fnStart), depth = 0, fnEnd = -1;
for (let j = i; j < html.length; j++) {
  if (html[j] === '{') depth++;
  else if (html[j] === '}' && --depth === 0) { fnEnd = j + 1; break; }
}
const loadFleetSrc = html.slice(fnStart, fnEnd);

async function runCase(summary) {
  const els = {
    'fleet-total-workers': { textContent: '' },
    'fleet-online-workers': { textContent: '' },
    'fleet-total-containers': { textContent: '' },
    'fleet-running-containers': { textContent: '' },
    'fleet-unreachable-note': { textContent: '', style: { display: 'none' } },
    'fleet-locked-out-note': { textContent: '', style: { display: 'none' } },
  };
  const document = { getElementById: id => els[id] || null };
  const CP = {
    api: async url => url === '/api/fleet/summary' ? summary : url === '/api/workers' ? [] : { failed: true },
  };
  const loadFleet = new Function(
    'document', 'CP', 'renderWorkers', 'loadFleetEconomics', 'loadPowerSettings',
    'let fleetRequest = 0; let pendingWorkerPowerSaves = 0; let _layers = null;\n' + loadFleetSrc + '\nreturn loadFleet;'
  )(document, CP, () => {}, () => {}, () => {});
  await loadFleet();
  return {
    lockedText: els['fleet-locked-out-note'].textContent,
    lockedDisplay: els['fleet-locked-out-note'].style.display,
    unreachableText: els['fleet-unreachable-note'].textContent,
    unreachableDisplay: els['fleet-unreachable-note'].style.display,
  };
}

const onlyLocked = await runCase({
  total_workers: 2, online_workers: 0, total_containers: 0, running_containers: 0,
  unreachable_workers: 0, unreachable_containers: 0,
  locked_out_workers: 2, locked_out_containers: 16,
});
const onlyUnreachable = await runCase({
  total_workers: 1, online_workers: 0, total_containers: 0, running_containers: 0,
  unreachable_workers: 1, unreachable_containers: 4,
  locked_out_workers: 0, locked_out_containers: 0,
});
const both = await runCase({
  total_workers: 2, online_workers: 0, total_containers: 0, running_containers: 0,
  unreachable_workers: 1, unreachable_containers: 4,
  locked_out_workers: 1, locked_out_containers: 0,
});

console.log(JSON.stringify({ onlyLocked, onlyUnreachable, both }));
"""
        out = self._run_node(script)

        # Only locked-out: shows lockout banner, hides unreachable reassurance
        assert out["onlyLocked"]["lockedDisplay"] == ""
        assert "2 workers are locked out" in out["onlyLocked"]["lockedText"]
        assert "16 containers" in out["onlyLocked"]["lockedText"]
        assert "1.0.0 or later" in out["onlyLocked"]["lockedText"]
        assert "make sure /data is writable and persistent. Then remove" in out["onlyLocked"]["lockedText"]
        assert "cannot see them right now" not in out["onlyLocked"]["lockedText"]
        assert out["onlyLocked"]["unreachableDisplay"] == "none"

        # Only unreachable: hides lockout banner, shows unreachable banner
        assert out["onlyUnreachable"]["lockedDisplay"] == "none"
        assert out["onlyUnreachable"]["unreachableDisplay"] == ""
        assert "keep running and earning" in out["onlyUnreachable"]["unreachableText"]

        # Both: shows both banners distinctly
        assert out["both"]["lockedDisplay"] == ""
        assert "1 worker is locked out" in out["both"]["lockedText"]
        assert "1.0.0 or later" in out["both"]["lockedText"]
        assert "make sure /data is writable and persistent. Then remove" in out["both"]["lockedText"]
        assert out["both"]["unreachableDisplay"] == ""
        assert "1 unreachable worker" in out["both"]["unreachableText"]

    def test_dashboard_empty_state_renders_locked_out_online_and_mixed_fleets(self):
        script = r"""
import {readFileSync} from 'node:fs';
import './scripts/i18n_stub.mjs';

const src = readFileSync('app/static/js/app.js', 'utf8');
async function runCase(workers) {
  const container = { innerHTML: '', querySelector: () => null, classList: { toggle() {} } };
  const document = {
    addEventListener() {},
    getElementById: id => id === 'services-table-container' ? container : null,
  };
  const fetch = async url => {
    if (url === '/api/workers' && workers === null) throw new TypeError('offline');
    return { ok: true, json: async () => url === '/api/workers' ? workers : [] };
  };
  const MutationObserver = class { observe() {} };
  const cp = new Function('window', 'document', 'fetch', 'MutationObserver', src + '\nreturn CP;')(
    {}, document, fetch, MutationObserver
  );
  await cp.loadServicesTable();
  return container.innerHTML;
}

const onlineLocked = await runCase([
  { id: 1, status: 'online', locked_out: true },
]);
const mixed = await runCase([
  { id: 1, status: 'offline', locked_out: false, enrollment: 'confirmed' },
  { id: 2, status: 'offline', enrollment: 'incomplete' },
]);
const onlyEmpty = await runCase([
  { id: 1, status: 'online', locked_out: false, enrollment: 'confirmed' },
]);

const unknown = await runCase(null);
console.log(JSON.stringify({ onlineLocked, mixed, onlyEmpty, unknown }));
"""
        out = self._run_node(script)

        # Online locked-out worker still surfaces lockout guidance (not setup prompt)
        assert "1 worker is locked out" in out["onlineLocked"]
        assert "1.0.0 or later" in out["onlineLocked"]
        assert "make sure /data is writable and persistent. Then open Fleet and remove it" in out["onlineLocked"]
        assert "empty-state-first" not in out["onlineLocked"]
        assert "Can't reach" not in out["onlineLocked"]

        # Mixed fleet (unreachable + locked-out) renders both notices
        assert "Can't reach 1 worker" in out["mixed"]
        assert "1 worker is locked out" in out["mixed"]

        # Healthy online worker with no services shows the setup prompt
        assert "empty-state-first" in out["onlyEmpty"]

        assert "Can't reach the workers" in out["unknown"]
        assert "empty-state-first" not in out["unknown"]
