"""Discontinued (status: dead) services: stop polling, keep history, show red banner + Remove."""

from __future__ import annotations

import asyncio
from pathlib import Path
from unittest.mock import AsyncMock, patch

from fastapi.testclient import TestClient

from app import catalog, collectors, main
from tests.test_main_routes import _auth_owner

ROOT = Path(__file__).resolve().parents[1]


def test_repocket_is_marked_dead_in_catalog():
    svc = catalog.get_service("repocket")
    assert svc is not None
    assert svc.get("status") == "dead"


def test_make_collectors_skips_dead_services_and_evicts_cached_instance():
    collectors._cached_collectors.clear()
    collectors._cached_kwargs.clear()
    collectors._stale.clear()

    cached = AsyncMock()
    collectors._cached_collectors["repocket"] = cached
    collectors._cached_kwargs["repocket"] = {"email": "user@example.com", "password": "example-password"}

    cfg = {
        "repocket_email": "user@example.com",
        "repocket_password": "example-password",
    }
    try:
        built = collectors.make_collectors([{"slug": "repocket"}], cfg)
        assert built == []
        assert "repocket" not in collectors._cached_collectors
        assert "repocket" not in collectors._cached_kwargs
        assert cached in collectors._stale
    finally:
        collectors._cached_collectors.clear()
        collectors._cached_kwargs.clear()
        collectors._stale.clear()


def test_collector_needs_setup_is_false_for_dead_services():
    assert main._collector_needs_setup("repocket", {}) is False


def test_dead_services_are_excluded_from_account_disabled_and_credential_forecasts():
    with (
        patch.object(main, "_account_disabled_clear_failed", set()),
        patch.object(main, "_collector_says_disabled", {}),
        patch.object(main, "_disabled_by_logs", {}),
        patch.object(main, "_account_disabled", {}),
    ):
        restored = asyncio.run(
            main._restore_account_disabled(
                {
                    "subject": "iproyal",
                    "category": "collector",
                    "message": "old disabled alert",
                    "created_at": "2026-12-01T00:00:00Z",
                }
            )
        )
        assert restored is False
        assert "iproyal" in main._account_disabled_clear_failed
        assert "iproyal" not in main._account_disabled

    with patch.object(
        main,
        "_collector_alerts",
        [
            {"platform": "repocket", "kind": "collector", "category": "auth", "error": "403"},
            {"platform": "honeygain", "kind": "collector", "category": "auth", "error": "401"},
        ],
    ):
        rejected = main._rejected_credentials()
        assert "repocket" not in rejected
        assert "honeygain" in rejected


def test_container_down_check_skips_and_clears_dead_services():
    down_repocket = {
        "slug": "repocket",
        "name": "cashpilot-repocket",
        "status": "exited",
        "finished_at": "2026-12-23T00:00:00Z",
        "_worker_id": 1,
        "instance": 1,
        "deployed_by": "cashpilot",
    }
    record_alert = AsyncMock()
    clear_alerts = AsyncMock()
    with (
        patch.object(main.database, "get_alert_subjects", AsyncMock(return_value=["repocket"])),
        patch.object(main.database, "record_alert", record_alert),
        patch.object(main.database, "clear_alerts", clear_alerts),
        patch.object(main, "_container_first_seen_down", {}),
        patch.object(main, "_collector_alerts", []),
    ):
        asyncio.run(main._container_down_check([down_repocket], account_disabled=set()))

    record_alert.assert_not_awaited()
    clear_alerts.assert_awaited_once_with("container", "repocket")


def test_api_services_deployed_marks_dead_service_discontinued_and_keeps_balance():
    worker = {
        "id": 1,
        "name": "watchtower",
        "status": "online",
        "url": "http://127.0.0.1:9999",
    }
    container = {
        "slug": "repocket",
        "name": "cashpilot-repocket",
        "status": "running",
        "image": "repocket/repocket:old",
        "cpu_percent": 0.5,
        "memory_mb": 32.0,
        "_node": "watchtower",
        "_worker_id": 1,
        "_has_docker": True,
        "_can_command": True,
        "deployed_by": "cashpilot",
        "instance": 1,
    }
    with (
        _auth_owner(),
        patch.object(main.database, "list_workers", AsyncMock(return_value=[worker])),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[container])),
        patch.object(main, "_account_disabled_evidence", AsyncMock(return_value=({}, set()))),
        patch.object(
            main.database,
            "get_earnings_summary",
            AsyncMock(return_value=[{"platform": "repocket", "balance": 0.15, "currency": "USD"}]),
        ),
        patch.object(main.database, "get_health_scores", AsyncMock(return_value=[])),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_custom_images", AsyncMock(return_value={})),
        patch.object(
            main,
            "_collector_alerts",
            [
                {"platform": "repocket", "kind": "collector", "error": "403 Forbidden"},
                {"platform": "repocket", "kind": "notice", "error": "old notice"},
                {"platform": "repocket", "kind": "flatline", "error": "flatline"},
                {"platform": "repocket", "kind": "payout", "error": "confirm payout"},
            ],
        ),
        TestClient(main.app, raise_server_exceptions=False) as client,
    ):
        resp = client.get("/api/services/deployed")
        assert resp.status_code == 200
        rows = resp.json()
        row = next(r for r in rows if r["slug"] == "repocket")
        assert row["discontinued"] is True
        assert row["balance"] == 0.15
        assert row["balance_known"] is True
        assert row["collector_disconnected"] is False
        assert row["collector_needs_setup"] is False
        assert row["account_disabled"] is False
        assert row["image_outdated"] is False

        alerts_resp = client.get("/api/collector-alerts")
        assert alerts_resp.status_code == 200
        repocket_alerts = [a for a in alerts_resp.json()["alerts"] if a["platform"] == "repocket"]
        assert [a["kind"] for a in repocket_alerts] == ["payout"]


def test_dashboard_js_wires_red_discontinued_banner_and_remove_everywhere():
    js = (ROOT / "app/static/js/app.js").read_text(encoding="utf-8")
    assert "function discontinuedItem(svc, workers)" in js
    assert "function removeEverywhere(slug)" in js
    assert "res.proxied_error" in js
    assert "res.status === 'removing'" in js
    assert "app.svc.remove_pending" in js
    assert "level: 'fail'" in js
    assert "app.attn.tag.discontinued" in js
    assert 'data-action="removeEverywhere"' in js
    assert "badge-error" in js


def test_proxied_copy_check_skips_dead_clears_stored_and_filters_shared_tunnel():
    from datetime import UTC, datetime, timedelta

    old_created = (datetime.now(UTC) - timedelta(hours=2)).strftime("%Y-%m-%d %H:%M:%S")
    past_grace = datetime.now(UTC) - timedelta(hours=2)

    # Case 1 & 2: stopped proxied copy of dead service (repocket) vs active service (honeygain),
    # plus a stored alert for repocket that must be cleared.
    worker_a = {
        "id": 1,
        "name": "box-a",
        "status": "online",
        "system_info": {
            "docker_available": True,
            "features": ["proxy_tunnel"],
            "proxied_listed": True,
            "proxied": [
                {
                    "proxy_id": 10,
                    "slug": "repocket",
                    "name": "cashpilot-repocket-p10",
                    "status": "exited",
                    "held": False,
                    "tunnel_status": "running",
                    "tunnel_shared": True,
                },
                {
                    "proxy_id": 10,
                    "slug": "honeygain",
                    "name": "cashpilot-honeygain-p10",
                    "status": "exited",
                    "held": False,
                    "tunnel_status": "running",
                    "tunnel_shared": True,
                },
            ],
        },
        "containers": [],
    }
    proxies = [{"id": 10, "definition": {"name": "eu-1"}, "state": {}}]
    copies = [
        {"proxy_id": 10, "worker_id": 1, "slug": "repocket", "created_at": old_created},
        {"proxy_id": 10, "worker_id": 1, "slug": "honeygain", "created_at": old_created},
    ]
    placements = [
        {"slug": "repocket", "worker_id": 1},
        {"slug": "honeygain", "worker_id": 1},
    ]
    record_alert = AsyncMock(return_value=42)
    clear_alerts = AsyncMock()
    push_alert = AsyncMock()
    first_seen = {
        "cashpilot-repocket-p10@1": past_grace,
        "cashpilot-honeygain-p10@1": past_grace,
    }
    bell = {
        "cashpilot-repocket-p10@1": {
            "kind": "proxied",
            "platform": "cashpilot-repocket-p10",
            "error": "old alert",
        }
    }
    with (
        patch.object(main.database, "list_proxies", AsyncMock(return_value=proxies)),
        patch.object(main.database, "list_proxied_copies", AsyncMock(return_value=copies)),
        patch.object(main.database, "list_deployment_placements", AsyncMock(return_value=placements)),
        patch.object(main.database, "get_alert_subjects", AsyncMock(return_value={"cashpilot-repocket-p10@1"})),
        patch.object(main.database, "record_alert", record_alert),
        patch.object(main.database, "clear_alerts", clear_alerts),
        patch.object(main, "_push_alert", push_alert),
        patch.object(main, "_spawn", lambda coro: asyncio.create_task(coro)),
        patch.object(main, "_proxied_first_seen", first_seen),
        patch.object(main, "_proxied_bell", bell),
        patch.object(main, "_collector_alerts", list(bell.values())),
        patch.object(main, "_account_disabled", {}),
    ):

        async def _run():
            await main._proxied_copy_check([worker_a])
            await asyncio.sleep(0)

        asyncio.run(_run())
        assert "cashpilot-repocket-p10@1" not in bell
        assert "cashpilot-honeygain-p10@1" in bell
        assert all(a["platform"] != "cashpilot-repocket-p10" for a in main._collector_alerts)
        assert any(a["platform"] == "cashpilot-honeygain-p10" for a in main._collector_alerts)

    clear_alerts.assert_awaited_once_with("proxied", "cashpilot-repocket-p10@1")
    recorded_subjects = [call.args[1] for call in record_alert.await_args_list]
    assert recorded_subjects == ["cashpilot-honeygain-p10@1"]
    pushed_subjects = [call.args[1] for call in push_alert.await_args_list]
    assert pushed_subjects == ["cashpilot-honeygain-p10@1"]

    # Case 3: shared tunnel used by an active (honeygain) and a discontinued (repocket) copy
    # alerts and names ONLY the active copy.
    worker_shared = {
        "id": 1,
        "name": "box-a",
        "status": "online",
        "system_info": {
            "docker_available": True,
            "features": ["proxy_tunnel"],
            "proxied_listed": True,
            "proxied": [
                {
                    "proxy_id": 10,
                    "slug": "repocket",
                    "name": "cashpilot-repocket-p10",
                    "status": "running",
                    "held": False,
                    "tunnel_status": "exited",
                    "tunnel_shared": True,
                },
                {
                    "proxy_id": 10,
                    "slug": "honeygain",
                    "name": "cashpilot-honeygain-p10",
                    "status": "running",
                    "held": False,
                    "tunnel_status": "exited",
                    "tunnel_shared": True,
                },
            ],
        },
        "containers": [],
    }
    record_shared = AsyncMock(return_value=43)
    bell_shared = {}
    with (
        patch.object(main.database, "list_proxies", AsyncMock(return_value=proxies)),
        patch.object(main.database, "list_proxied_copies", AsyncMock(return_value=copies)),
        patch.object(main.database, "list_deployment_placements", AsyncMock(return_value=placements)),
        patch.object(main.database, "get_alert_subjects", AsyncMock(return_value=set())),
        patch.object(main.database, "record_alert", record_shared),
        patch.object(main.database, "clear_alerts", AsyncMock()),
        patch.object(main, "_push_alert", AsyncMock()),
        patch.object(main, "_spawn", lambda coro: asyncio.create_task(coro)),
        patch.object(main, "_proxied_first_seen", {"cashpilot-tunnel-p10@1": past_grace}),
        patch.object(main, "_proxied_bell", bell_shared),
        patch.object(main, "_collector_alerts", []),
        patch.object(main, "_account_disabled", {}),
    ):
        asyncio.run(main._proxied_copy_check([worker_shared]))
        assert "cashpilot-tunnel-p10@1" in bell_shared
        msg = bell_shared["cashpilot-tunnel-p10@1"]["error"]
        assert "cashpilot-honeygain-p10" in msg
        assert "cashpilot-repocket-p10" not in msg

    # Case 4: shared tunnel used ONLY by discontinued copies raises nothing and clears stored alert.
    worker_dead_only = {
        "id": 1,
        "name": "box-a",
        "status": "online",
        "system_info": {
            "docker_available": True,
            "features": ["proxy_tunnel"],
            "proxied_listed": True,
            "proxied": [
                {
                    "proxy_id": 10,
                    "slug": "repocket",
                    "name": "cashpilot-repocket-p10",
                    "status": "running",
                    "held": False,
                    "tunnel_status": "exited",
                    "tunnel_shared": True,
                }
            ],
        },
        "containers": [],
    }
    record_dead_only = AsyncMock(return_value=44)
    clear_dead_only = AsyncMock()
    bell_dead_only = {}
    with (
        patch.object(main.database, "list_proxies", AsyncMock(return_value=proxies)),
        patch.object(
            main.database,
            "list_proxied_copies",
            AsyncMock(return_value=[{"proxy_id": 10, "worker_id": 1, "slug": "repocket", "created_at": old_created}]),
        ),
        patch.object(
            main.database,
            "list_deployment_placements",
            AsyncMock(return_value=[{"slug": "repocket", "worker_id": 1}]),
        ),
        patch.object(main.database, "get_alert_subjects", AsyncMock(return_value={"cashpilot-tunnel-p10@1"})),
        patch.object(main.database, "record_alert", record_dead_only),
        patch.object(main.database, "clear_alerts", clear_dead_only),
        patch.object(main, "_push_alert", AsyncMock()),
        patch.object(main, "_spawn", lambda coro: asyncio.create_task(coro)),
        patch.object(main, "_proxied_first_seen", {"cashpilot-tunnel-p10@1": past_grace}),
        patch.object(main, "_proxied_bell", bell_dead_only),
        patch.object(main, "_collector_alerts", []),
        patch.object(main, "_account_disabled", {}),
    ):
        asyncio.run(main._proxied_copy_check([worker_dead_only]))
        assert bell_dead_only == {}
    record_dead_only.assert_not_awaited()
    clear_dead_only.assert_awaited_once_with("proxied", "cashpilot-tunnel-p10@1")


def test_traffic_stall_check_skips_dead_clears_stored_and_alerts_active():
    import time as _time

    from app import traffic_stall

    now = _time.time()
    last_hour = traffic_stall.last_whole_hour(now)
    spec_cfg = {"share": 0.05, "peer_min_mb_per_hour": 10, "hours": 2}
    hours = [last_hour, last_hour - 3600]

    # Build hourly usage where box-1 is stalled (0 bytes) and box-2 is busy (20 MB/hr)
    # for BOTH dead repocket and active honeygain.
    usage_rows = []
    for slug in ("repocket", "honeygain"):
        for h in hours:
            usage_rows.append(
                {
                    "worker_id": 1,
                    "slug": slug,
                    "container": f"cashpilot-{slug}",
                    "hour": h,
                    "tx_bytes": 0,
                    "net_seconds": 3600.0,
                }
            )
            usage_rows.append(
                {
                    "worker_id": 2,
                    "slug": slug,
                    "container": f"cashpilot-{slug}",
                    "hour": h,
                    "tx_bytes": int(20 * traffic_stall.MB),
                    "net_seconds": 3600.0,
                }
            )

    workers = [
        {"id": 1, "name": "box-1", "status": "online", "system_info": {"docker_available": True}},
        {"id": 2, "name": "box-2", "status": "online", "system_info": {"docker_available": True}},
    ]
    statuses = [
        {"_worker_id": 1, "name": "cashpilot-repocket", "slug": "repocket", "status": "running"},
        {"_worker_id": 2, "name": "cashpilot-repocket", "slug": "repocket", "status": "running"},
        {"_worker_id": 1, "name": "cashpilot-honeygain", "slug": "honeygain", "status": "running"},
        {"_worker_id": 2, "name": "cashpilot-honeygain", "slug": "honeygain", "status": "running"},
    ]

    real_services = catalog.get_services()
    patched_services = []
    for svc in real_services:
        if svc["slug"] in ("repocket", "honeygain"):
            copy_svc = dict(svc)
            copy_svc["docker"] = {**(svc.get("docker") or {}), "traffic_stall": spec_cfg}
            patched_services.append(copy_svc)
        else:
            patched_services.append(svc)

    record_alert = AsyncMock(return_value=77)
    clear_alerts = AsyncMock()
    push_alert = AsyncMock()
    stall_bell = {
        "cashpilot-repocket@1": {
            "kind": "stall",
            "platform": "cashpilot-repocket",
            "error": "old stall alert",
        }
    }
    with (
        patch.object(catalog, "get_services", return_value=patched_services),
        patch.object(main.database, "get_usage_hourly", AsyncMock(return_value=usage_rows)),
        patch.object(main.database, "get_alert_subjects", AsyncMock(return_value={"cashpilot-repocket@1"})),
        patch.object(main.database, "record_alert", record_alert),
        patch.object(main.database, "clear_alerts", clear_alerts),
        patch.object(main, "_push_alert", push_alert),
        patch.object(main, "_spawn", lambda coro: asyncio.create_task(coro)),
        patch.object(main, "_stall_bell", stall_bell),
        patch.object(main, "_collector_alerts", list(stall_bell.values())),
    ):

        async def _run():
            await main._traffic_stall_check(workers, statuses)
            await asyncio.sleep(0)

        asyncio.run(_run())
        assert "cashpilot-repocket@1" not in stall_bell
        assert "cashpilot-honeygain@1" in stall_bell
        assert all(a["platform"] != "cashpilot-repocket" for a in main._collector_alerts)
        assert any(a["platform"] == "cashpilot-honeygain" for a in main._collector_alerts)

    clear_alerts.assert_awaited_once_with("stall", "cashpilot-repocket@1")
    recorded_subjects = [call.args[1] for call in record_alert.await_args_list]
    assert recorded_subjects == ["cashpilot-honeygain@1"]
    pushed_subjects = [call.args[1] for call in push_alert.await_args_list]
    assert pushed_subjects == ["cashpilot-honeygain@1"]


def test_api_collector_alerts_filters_container_proxied_stall_for_dead_and_keeps_active_and_payout():
    seeded = [
        {"platform": "repocket", "kind": "container", "error": "dead container down"},
        {"platform": "cashpilot-repocket-p3", "kind": "proxied", "error": "dead proxied copy"},
        {"platform": "cashpilot-tunnel-repocket-p3", "kind": "proxied", "error": "dead per-service tunnel"},
        {"platform": "cashpilot-repocket", "kind": "stall", "error": "dead stalled primary"},
        {"platform": "cashpilot-repocket-2", "kind": "stall", "error": "dead stalled copy 2"},
        {"platform": "cashpilot-repocket-p3", "kind": "stall", "error": "dead stalled proxied"},
        {"platform": "repocket", "kind": "missing", "error": "dead missing"},
        {"platform": "repocket", "kind": "payout", "error": "confirm dead payout"},
        {"platform": "honeygain", "kind": "container", "error": "active container down"},
        {"platform": "cashpilot-honeygain-p3", "kind": "proxied", "error": "active proxied copy"},
        {"platform": "cashpilot-tunnel-p3", "kind": "proxied", "error": "shared tunnel down"},
        {"platform": "cashpilot-honeygain", "kind": "stall", "error": "active stalled"},
        {"platform": "cashpilot-repocket-pro", "kind": "stall", "error": "prefix must not collide"},
    ]
    with (
        _auth_owner(),
        patch.object(main, "_collector_alerts", seeded),
        patch.object(main, "_reminder_bell", AsyncMock(return_value=[])),
        TestClient(main.app, raise_server_exceptions=False) as client,
    ):
        resp = client.get("/api/collector-alerts")
        assert resp.status_code == 200
        got = {(a["kind"], a["platform"]) for a in resp.json()["alerts"]}

    assert ("container", "repocket") not in got
    assert ("proxied", "cashpilot-repocket-p3") not in got
    assert ("proxied", "cashpilot-tunnel-repocket-p3") not in got
    assert ("stall", "cashpilot-repocket") not in got
    assert ("stall", "cashpilot-repocket-2") not in got
    assert ("stall", "cashpilot-repocket-p3") not in got
    assert ("missing", "repocket") not in got
    assert ("payout", "repocket") in got
    assert ("container", "honeygain") in got
    assert ("proxied", "cashpilot-honeygain-p3") in got
    assert ("proxied", "cashpilot-tunnel-p3") in got
    assert ("stall", "cashpilot-honeygain") in got
    assert ("stall", "cashpilot-repocket-pro") in got


def _run_remove_everywhere_js(
    deployed: list[dict],
    workers: list[dict],
    slug: str = "repocket",
    *,
    fail_workers: bool = False,
) -> dict:
    import json as _json
    import shutil
    import subprocess

    import pytest

    from tests.i18n_source import NODE_T

    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    app_js = ROOT / "app/static/js/app.js"
    harness = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const cut = (head) => {
  const from = src.indexOf(head);
  if (from < 0) { console.log(JSON.stringify({ error: `${head} moved` })); process.exit(0); }
  return src.slice(from, src.indexOf('\n  }\n', from) + 4);
};
const { deployed, workers, slug, failWorkers } = JSON.parse(process.argv[process.argv.length - 1]);
const deletes = [];
const confirms = [];
const toasts = [];
const env = {
  _removingSlugs: new Set(),
  askConfirm: async (opts) => { confirms.push(opts); return true; },
  toast: (msg, kind) => toasts.push([msg, kind]),
  loadServicesTable: () => {},
  loadCollectorAlerts: () => {},
  api: async (path, opts) => {
    if (path === '/api/services/deployed') return deployed;
    if (path === '/api/workers') {
      if (failWorkers) throw new Error('workers unavailable');
      return workers;
    }
    if (opts && opts.method === 'DELETE') {
      deletes.push(path);
      return { status: 'removed' };
    }
    throw new Error(`unexpected api call: ${path}`);
  },
};
const body = [
  cut('  function isDesktopWorker('),
  cut('  function proxiedEntrySlug('),
  cut('  function workerIsAndroid('),
  cut('  function workerCanCommand('),
  cut('  function workerHasProxied('),
  cut('  function workerListIncomplete('),
  cut('  function workerHoldsService('),
  cut('  function removableBoxes('),
  cut('  function unreachableBoxes('),
  cut('  async function removeEverywhere('),
].join('\n');
const removeEverywhere = new Function(...Object.keys(env), `${body}; return removeEverywhere;`)(...Object.values(env));
(async () => {
  await removeEverywhere(slug);
  console.log(JSON.stringify({ deletes, confirms, toasts }));
})();
"""
    out = subprocess.run(
        [
            node,
            *NODE_T,
            "-e",
            harness,
            str(app_js),
            _json.dumps({"deployed": deployed, "workers": workers, "slug": slug, "failWorkers": fail_workers}),
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = _json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_remove_everywhere_js_finds_proxied_only_box_after_main_container_gone():
    # Main container is gone (instance_details is empty / svc absent), but box-proxied
    # still reports a proxied copy of repocket in system_info.proxied.
    workers = [
        {
            "id": 2,
            "name": "box-proxied",
            "status": "online",
            "system_info": {
                "docker_available": True,
                "proxied": [{"proxy_id": 7, "slug": "repocket", "name": "cashpilot-repocket-p7", "status": "running"}],
            },
        }
    ]
    res = _run_remove_everywhere_js(deployed=[], workers=workers, slug="repocket")
    assert res["deletes"] == ["/api/services/repocket?worker_id=2"]
    assert len(res["confirms"]) == 1
    assert any(kind == "success" for _, kind in res["toasts"])


def test_remove_everywhere_js_names_offline_server_in_confirm_and_result_with_no_success():
    deployed = [
        {
            "slug": "repocket",
            "name": "Repocket",
            "discontinued": True,
            "instance_details": [
                {"worker_id": 1, "node": "box-online", "can_command": True, "unmanaged": False, "is_android": False}
            ],
        }
    ]
    workers = [
        {"id": 1, "name": "box-online", "status": "online", "system_info": {"docker_available": True}},
        {
            "id": 2,
            "name": "box-offline-report",
            "status": "offline",
            "containers": [{"slug": "repocket", "status": "running", "deployed_by": "worker"}],
            "system_info": {},
        },
        {
            "id": 3,
            "name": "box-offline-recorded",
            "status": "offline",
            "containers": [],
            "deployed_slugs": ["repocket"],
            "system_info": {},
        },
    ]
    res = _run_remove_everywhere_js(deployed=deployed, workers=workers, slug="repocket")
    assert res["deletes"] == ["/api/services/repocket?worker_id=1"]
    assert len(res["confirms"]) == 1
    confirm_text = res["confirms"][0]["text"]
    assert "box-offline-report" in confirm_text
    assert "box-offline-recorded" in confirm_text
    assert all(kind != "success" for _, kind in res["toasts"])
    assert any(
        kind == "warning" and "box-offline-report" in msg and "box-offline-recorded" in msg
        for msg, kind in res["toasts"]
    )


def test_remove_everywhere_js_handles_proxied_only_online_and_offline_together():
    workers = [
        {
            "id": 10,
            "name": "box-leftover",
            "status": "online",
            "system_info": {
                "docker_available": True,
                "proxied": [{"proxy_id": 4, "name": "cashpilot-repocket-p4", "status": "exited"}],
            },
        },
        {
            "id": 11,
            "name": "box-sleeping",
            "status": "offline",
            "containers": [],
            "deployed_slugs": ["repocket"],
            "system_info": {},
        },
    ]
    res = _run_remove_everywhere_js(deployed=[], workers=workers, slug="repocket")
    assert res["deletes"] == ["/api/services/repocket?worker_id=10"]
    assert "box-sleeping" in res["confirms"][0]["text"]
    assert all(kind != "success" for _, kind in res["toasts"])
    assert any(kind == "warning" and "box-sleeping" in msg for msg, kind in res["toasts"])


def test_remove_everywhere_js_aborts_and_shows_error_when_workers_list_fails():
    deployed = [
        {
            "slug": "repocket",
            "name": "Repocket",
            "discontinued": True,
            "instance_details": [
                {"worker_id": 1, "node": "box-online", "can_command": True, "unmanaged": False, "is_android": False}
            ],
        }
    ]
    res = _run_remove_everywhere_js(deployed=deployed, workers=[], slug="repocket", fail_workers=True)
    assert res["deletes"] == []
    assert res["confirms"] == []
    assert res["toasts"] == [["workers unavailable", "error"]]


def test_api_workers_includes_deployed_slugs_matching_rust():
    worker = {
        "id": 7,
        "name": "offline-box",
        "url": "http://127.0.0.1:18087",
        "status": "offline",
        "client_id": "cid-7",
        "last_heartbeat": "2026-12-20 00:00:00",
        "system_info": "{}",
        "containers": "[]",
        "apps": "[]",
        "key_confirmed": 0,
        "key_issued_at": None,
    }
    placements = [
        {"slug": "repocket", "worker_id": 7, "deployed_at": "2026-12-20 00:00:00"},
        {"slug": "honeygain", "worker_id": 7, "deployed_at": "2026-12-20 00:00:00"},
    ]
    with (
        _auth_owner(),
        patch.object(main.database, "list_workers", AsyncMock(return_value=[worker])),
        patch.object(main.database, "list_deployment_placements", AsyncMock(return_value=placements)),
        # iproyal has no deployment record left, only its copy behind a proxy.
        patch.object(
            main.database,
            "list_proxied_copies",
            AsyncMock(return_value=[{"proxy_id": 4, "worker_id": 7, "slug": s} for s in ("iproyal", "repocket")]),
        ),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main, "_ip_scores", AsyncMock(return_value={})),
        TestClient(main.app, raise_server_exceptions=False) as client,
    ):
        resp = client.get("/api/workers")
        assert resp.status_code == 200
        rows = resp.json()
        w = next(r for r in rows if r["id"] == 7)
        assert w["deployed_slugs"] == ["honeygain", "iproyal", "repocket"]


def test_device_still_deployed_skips_dead_service_even_when_declared():
    dead_with_link = {**(catalog.get_service("repocket") or {}), "device_link": {"id_env": "UUID"}}
    with (
        patch.object(catalog, "get_service", return_value=dead_with_link),
        patch.object(main.database, "get_deployed_env_values", AsyncMock(return_value={"aabbccdd"})),
    ):
        assert asyncio.run(main._device_still_deployed("repocket", "aabbccdd")) is False


def test_missing_deployment_check_skips_and_clears_dead_service():
    from datetime import UTC, datetime, timedelta

    old_deployed = (datetime.now(UTC) - timedelta(hours=3)).strftime("%Y-%m-%d %H:%M:%S")
    worker = {
        "id": 1,
        "name": "box-a",
        "status": "online",
        "last_heartbeat": datetime.now(UTC).strftime("%Y-%m-%d %H:%M:%S"),
        "containers": "[]",
        "system_info": '{"docker_available": true, "containers_listed": true, "proxied_listed": true, "routes_read": true}',
    }
    deployments = [
        {"slug": "repocket", "status": "running", "deployed_at": old_deployed},
        {"slug": "honeygain", "status": "running", "deployed_at": old_deployed},
    ]
    placements = [
        {"slug": "repocket", "worker_id": 1, "deployed_at": old_deployed},
        {"slug": "honeygain", "worker_id": 1, "deployed_at": old_deployed},
    ]
    past = datetime.now(UTC) - timedelta(hours=2)
    first_missing = {
        ("repocket", None): past,
        ("repocket", 1): past,
        ("honeygain", None): past,
        ("honeygain", 1): past,
    }
    record_alert = AsyncMock(return_value=99)
    clear_alerts = AsyncMock()
    missing_bell = {"repocket": {"kind": "missing", "platform": "repocket", "error": "old missing"}}
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=deployments)),
        patch.object(main.database, "list_deployment_placements", AsyncMock(return_value=placements)),
        patch.object(main.database, "get_alert_subjects", AsyncMock(return_value={"repocket"})),
        patch.object(main.database, "record_alert", record_alert),
        patch.object(main.database, "clear_alerts", clear_alerts),
        patch.object(main, "_push_alert", AsyncMock()),
        patch.object(main, "_spawn", lambda coro: asyncio.create_task(coro)),
        patch.object(main, "_deployment_first_missing", first_missing),
        patch.object(main, "_missing_bell", missing_bell),
        patch.object(main, "_collector_alerts", list(missing_bell.values())),
    ):

        async def _run():
            await main._missing_deployment_check([worker])
            await asyncio.sleep(0)

        asyncio.run(_run())
        assert "repocket" not in missing_bell
        assert "honeygain" in missing_bell

    clear_alerts.assert_awaited_once_with("missing", "repocket")
    recorded = [call.args[1] for call in record_alert.await_args_list]
    assert recorded == ["honeygain"]


def test_api_services_deployed_keeps_discontinued_row_when_only_proxied_copy_or_legacy_tunnel_remains():
    worker = {
        "id": 2,
        "name": "box-proxied",
        "status": "online",
        "url": "http://127.0.0.1:18082",
        "containers": "[]",
        "system_info": (
            '{"docker_available": true, "containers_listed": true, "proxied_listed": true, "proxied": ['
            '{"proxy_id": 7, "slug": "repocket", "name": "cashpilot-repocket-p7", "status": "running"},'
            '{"proxy_id": 8, "slug": "iproyal", "name": "cashpilot-iproyal-p8", "status": "missing",'
            ' "tunnel_shared": false, "tunnel_status": "running"},'
            # None of these may add a row: an active service, a copy that is gone,
            # and a service that already has the row of its container.
            '{"proxy_id": 9, "slug": "honeygain", "name": "cashpilot-honeygain-p9", "status": "running"},'
            '{"proxy_id": 9, "slug": "packetshare", "name": "cashpilot-packetshare-p9", "status": "missing",'
            ' "tunnel_shared": true, "tunnel_status": "running"},'
            '{"proxy_id": 9, "slug": "speedshare", "name": "cashpilot-speedshare-p9", "status": "running"}'
            "]}"
        ),
    }
    offline = {
        "id": 3,
        "name": "box-offline",
        "status": "offline",
        "url": "http://127.0.0.1:18083",
        "containers": "[]",
        "system_info": '{"proxied": [{"proxy_id": 9, "slug": "gaganode", "status": "running"}]}',
    }
    container = {
        "slug": "speedshare",
        "name": "cashpilot-speedshare",
        "status": "running",
        "image": "",
        "_node": "box-proxied",
        "_worker_id": 2,
        "_has_docker": True,
        "_can_command": True,
        "deployed_by": "cashpilot",
        "instance": 1,
    }
    with (
        _auth_owner(),
        patch.object(main.database, "list_workers", AsyncMock(return_value=[worker, offline])),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[container])),
        patch.object(main, "_account_disabled_evidence", AsyncMock(return_value=({}, set()))),
        patch.object(
            main.database,
            "get_earnings_summary",
            AsyncMock(return_value=[{"platform": "repocket", "balance": 1.25, "currency": "USD"}]),
        ),
        patch.object(main.database, "get_health_scores", AsyncMock(return_value=[])),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_custom_images", AsyncMock(return_value={})),
        patch.object(main, "_collector_alerts", []),
        TestClient(main.app, raise_server_exceptions=False) as client,
    ):
        resp = client.get("/api/services/deployed")
        assert resp.status_code == 200
        rows = resp.json()

    assert sorted(r["slug"] for r in rows) == ["iproyal", "repocket", "speedshare"]
    by_slug = {r["slug"]: r for r in rows}
    assert by_slug["speedshare"]["instances"] == 1
    rp = by_slug["repocket"]
    assert rp["discontinued"] is True
    assert rp["container_status"] == "stopped"
    assert rp["instances"] == 0
    assert rp["instance_details"] == []
    assert rp["balance"] == 1.25
    assert rp["balance_known"] is True
    assert rp["collector_disconnected"] is False

    # End-to-end in Node: deployed row -> discontinuedItem(svc, workers) -> button -> removeEverywhere click.
    import json as _json
    import shutil
    import subprocess

    import pytest

    from tests.i18n_source import NODE_T

    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    workers_api = [
        {
            "id": 2,
            "name": "box-proxied",
            "status": "online",
            "system_info": {
                "docker_available": True,
                "proxied": [{"proxy_id": 7, "slug": "repocket", "name": "cashpilot-repocket-p7", "status": "running"}],
            },
        }
    ]
    harness = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const cut = (head) => {
  const from = src.indexOf(head);
  if (from < 0) { console.log(JSON.stringify({ error: `${head} moved` })); process.exit(0); }
  return src.slice(from, src.indexOf('\n  }\n', from) + 4);
};
const { deployed, workers } = JSON.parse(process.argv[process.argv.length - 1]);
const deletes = [];
const toasts = [];
const env = {
  _canWrite: true,
  _removingSlugs: new Set(),
  escapeHtml: (s) => String(s),
  formatCurrency: (v, c) => `${v} ${c}`,
  askConfirm: async () => true,
  toast: (msg, kind) => toasts.push([msg, kind]),
  loadServicesTable: () => {},
  loadCollectorAlerts: () => {},
  api: async (path, opts) => {
    if (path === '/api/services/deployed') return deployed;
    if (path === '/api/workers') return workers;
    if (opts && opts.method === 'DELETE') { deletes.push(path); return { status: 'removed' }; }
    throw new Error(`unexpected ${path}`);
  },
};
const body = [
  cut('  function isDesktopWorker('),
  cut('  function proxiedEntrySlug('),
  cut('  function workerIsAndroid('),
  cut('  function workerCanCommand('),
  cut('  function workerHasProxied('),
  cut('  function workerListIncomplete('),
  cut('  function workerHoldsService('),
  cut('  function removableBoxes('),
  cut('  function unreachableBoxes('),
  cut('  function discontinuedItem('),
  cut('  async function removeEverywhere('),
].join('\n');
const apiObj = new Function(...Object.keys(env), `${body}; return { discontinuedItem, removeEverywhere };`)(...Object.values(env));
(async () => {
  const card = apiObj.discontinuedItem(deployed[0], workers);
  const hasBtn = card.actions.includes('data-action="removeEverywhere"');
  if (hasBtn) await apiObj.removeEverywhere(deployed[0].slug);
  console.log(JSON.stringify({ hasBtn, deletes, toasts }));
})();
"""
    out = subprocess.run(
        [
            node,
            *NODE_T,
            "-e",
            harness,
            str(ROOT / "app/static/js/app.js"),
            _json.dumps({"deployed": [rp], "workers": workers_api}),
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    e2e = _json.loads(out.stdout)
    assert e2e["hasBtn"] is True
    assert e2e["deletes"] == ["/api/services/repocket?worker_id=2"]
    assert any(kind == "success" for _, kind in e2e["toasts"])


def test_remove_everywhere_js_names_online_uncommandable_and_partial_boxes_and_ignores_stale_complete():
    deployed = [
        {
            "slug": "repocket",
            "name": "Repocket",
            "discontinued": True,
            "instance_details": [
                {"worker_id": 1, "node": "box-a", "can_command": True, "unmanaged": False, "is_android": False}
            ],
        }
    ]
    box_a = {"id": 1, "name": "box-a", "status": "online", "system_info": {"docker_available": True}}

    # 1. Online, Docker down, deployment recorded (and stale proxied report) -> not DELETEd, named, no success toast.
    res1 = _run_remove_everywhere_js(
        deployed=deployed,
        workers=[
            box_a,
            {
                "id": 2,
                "name": "box-nodocker",
                "status": "online",
                "deployed_slugs": ["repocket"],
                "system_info": {
                    "docker_available": False,
                    "proxied": [{"proxy_id": 7, "slug": "repocket", "status": "running"}],
                },
            },
        ],
    )
    assert res1["deletes"] == ["/api/services/repocket?worker_id=1"]
    assert "box-nodocker" in res1["confirms"][0]["text"]
    assert all(kind != "success" for _, kind in res1["toasts"])
    assert any(kind == "warning" and "box-nodocker" in msg for msg, kind in res1["toasts"])

    # 2. Online, Docker down, ONLY server -> no DELETE, warning names it, no success toast.
    res2 = _run_remove_everywhere_js(
        deployed=[],
        workers=[
            {
                "id": 2,
                "name": "box-nodocker",
                "status": "online",
                "deployed_slugs": ["repocket"],
                "system_info": {"docker_available": False},
            },
        ],
    )
    assert res2["deletes"] == []
    assert all(kind != "success" for _, kind in res2["toasts"])
    assert any(kind == "warning" and "box-nodocker" in msg for msg, kind in res2["toasts"])

    # 3. Online Desktop report-only (no url), container running -> named, no success toast.
    res3 = _run_remove_everywhere_js(
        deployed=deployed,
        workers=[
            box_a,
            {
                "id": 3,
                "name": "mac-desktop",
                "status": "online",
                "url": "",
                "containers": [{"slug": "repocket", "status": "running", "deployed_by": "worker"}],
                "system_info": {"device_type": "desktop"},
            },
        ],
    )
    assert res3["deletes"] == ["/api/services/repocket?worker_id=1"]
    assert "mac-desktop" in res3["confirms"][0]["text"]
    assert all(kind != "success" for _, kind in res3["toasts"])

    # 4. Online with partial list (containers_listed: false), deployment recorded -> named, no success toast.
    res4 = _run_remove_everywhere_js(
        deployed=deployed,
        workers=[
            box_a,
            {
                "id": 4,
                "name": "box-partial",
                "status": "online",
                "deployed_slugs": ["repocket"],
                "system_info": {"docker_available": True, "containers_listed": False},
            },
        ],
    )
    assert res4["deletes"] == ["/api/services/repocket?worker_id=1"]
    assert "box-partial" in res4["confirms"][0]["text"]
    assert all(kind != "success" for _, kind in res4["toasts"])

    # 4b. The same when only the proxied copies could not be listed.
    res4b = _run_remove_everywhere_js(
        deployed=deployed,
        workers=[
            box_a,
            {
                "id": 4,
                "name": "box-partial",
                "status": "online",
                "deployed_slugs": ["repocket"],
                "system_info": {"docker_available": True, "containers_listed": True, "proxied_listed": False},
            },
        ],
    )
    assert "box-partial" in res4b["confirms"][0]["text"]
    assert all(kind != "success" for _, kind in res4b["toasts"])

    # 4c. A server that gets the DELETE is not named as unreachable too, even with a partial list.
    res4c = _run_remove_everywhere_js(
        deployed=deployed,
        workers=[
            {
                **box_a,
                "deployed_slugs": ["repocket"],
                "system_info": {"docker_available": True, "containers_listed": True, "proxied_listed": False},
            }
        ],
    )
    assert res4c["deletes"] == ["/api/services/repocket?worker_id=1"]
    assert "box-a" not in res4c["confirms"][0]["text"]
    assert any(kind == "success" for _, kind in res4c["toasts"])

    # 5. Online with COMPLETE list and stale deployed_slugs -> NOT named, green success toast.
    res5 = _run_remove_everywhere_js(
        deployed=deployed,
        workers=[
            box_a,
            {
                "id": 5,
                "name": "box-clean",
                "status": "online",
                "containers": [],
                "deployed_slugs": ["repocket"],
                "system_info": {"docker_available": True, "containers_listed": True, "proxied_listed": True},
            },
        ],
    )
    assert res5["deletes"] == ["/api/services/repocket?worker_id=1"]
    assert "box-clean" not in res5["confirms"][0]["text"]
    assert any(kind == "success" for _, kind in res5["toasts"])

    # 6. Legacy per-service tunnel left behind when earner is missing -> found and DELETEd.
    res6 = _run_remove_everywhere_js(
        deployed=[],
        workers=[
            {
                "id": 6,
                "name": "box-tunnel",
                "status": "online",
                "system_info": {
                    "docker_available": True,
                    "proxied": [
                        {
                            "proxy_id": 9,
                            "slug": "repocket",
                            "status": "missing",
                            "tunnel_shared": False,
                            "tunnel_status": "running",
                        }
                    ],
                },
            }
        ],
    )
    assert res6["deletes"] == ["/api/services/repocket?worker_id=6"]


def test_image_updates_skip_dead_services_in_targets_and_bell():
    worker = {
        "id": 1,
        "name": "box-a",
        "status": "online",
        "system_info": '{"features": ["image_updates"]}',
        "containers": (
            '[{"slug": "repocket", "deployed_by": "worker"}, {"slug": "honeygain", "deployed_by": "worker"}]'
        ),
    }
    targets = main._image_update_targets(worker)
    assert targets == ["honeygain"]

    newest_rows = [
        {
            "id": 10,
            "worker_id": 1,
            "slug": "repocket",
            "result": "available",
            "new_image": "repocket:new",
            "detail": "",
        },
        {
            "id": 11,
            "worker_id": 1,
            "slug": "honeygain",
            "result": "available",
            "new_image": "honeygain:new",
            "detail": "",
        },
    ]
    bell = {}
    with (
        patch.object(main.database, "list_newest_image_updates", AsyncMock(return_value=newest_rows)),
        patch.object(main.database, "get_config", AsyncMock(return_value="{}")),
        patch.object(main.database, "set_config", AsyncMock()),
        patch.object(main.database, "list_workers", AsyncMock(return_value=[{"id": 1, "name": "box-a"}])),
        patch.object(main.database, "list_custom_services", AsyncMock(return_value=[])),
        patch.object(
            main, "_image_update_settings", AsyncMock(return_value={"mode": "notify", "workers": {}, "services": {}})
        ),
        patch.object(main, "_image_update_bell", bell),
        patch.object(main, "_collector_alerts", []),
    ):
        asyncio.run(main._refresh_image_update_bell())
        assert "1|repocket" not in bell
        assert "1|honeygain" in bell


def test_share_card_does_not_count_a_discontinued_service_as_an_earner():
    import json as _json
    import shutil
    import subprocess

    import pytest

    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    harness = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 1], 'utf8');
const from = src.indexOf('  async function _shareRealData(');
const body = src.slice(from, src.indexOf('\n  }\n', from) + 4);
const answers = {
  '/api/earnings/summary': { has_readings: true, month: 5 },
  '/api/services/deployed': [
    { slug: 'earnfm', category: 'bandwidth', balance: 2, balance_known: true, currency: 'USD' },
    { slug: 'repocket', category: 'bandwidth', balance: 1, balance_known: true, currency: 'USD', discontinued: true },
  ],
  '/api/fleet/summary': { total_workers: 1 },
};
const share = new Function('api', '_shareUsd', `${body}; return _shareRealData;`)(async (p) => answers[p], (v) => v);
share().then((got) => console.log(JSON.stringify(got)));
"""
    out = subprocess.run(
        [node, "-e", harness, str(ROOT / "app/static/js/app.js")],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    got = _json.loads(out.stdout)
    assert got["earners"] == 1
    assert got["byCategory"] == {"bandwidth": 3}  # its last balance stays in the breakdown
