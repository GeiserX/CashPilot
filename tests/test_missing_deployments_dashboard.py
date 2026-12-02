"""Reconciliation between deployment records and worker reality on the dashboard (CashPilot-t8jp).

When a complete inventory from every online Docker worker confirms a managed
deployment is absent, GET /api/services/deployed emits a ``missing`` row with
zero instances and its existing balance and health data, without deleting the
record or credentials and without advancing the health loop's alert timer.
Partial, blind, offline, or settling states are treated as unknown.
"""

from __future__ import annotations

import asyncio
import json
from datetime import UTC, datetime, timedelta
from unittest.mock import AsyncMock, MagicMock, patch

from app import main, placement

NOW = datetime(2026, 12, 2, 12, 0, tzinfo=UTC)
OLD = "2026-11-01 00:00:00"
FRESH = (NOW - timedelta(minutes=5)).strftime("%Y-%m-%d %H:%M:%S")


def _worker(
    wid: int,
    name: str,
    containers: list[dict] | None = None,
    *,
    status: str = "online",
    docker_available: bool = True,
    extra_info: dict | None = None,
    last_heartbeat: str = "2026-12-02 11:59:00",
) -> dict:
    info: dict = {"docker_available": docker_available}
    if extra_info:
        info.update(extra_info)
    return {
        "id": wid,
        "name": name,
        "status": status,
        "system_info": json.dumps(info),
        "containers": json.dumps(containers or []),
        "apps": "[]",
        "last_heartbeat": last_heartbeat,
    }


def _android(wid: int, name: str, apps: list[dict] | None = None) -> dict:
    return {
        "id": wid,
        "name": name,
        "status": "online",
        "system_info": json.dumps({"device_type": "android", "os": "Android"}),
        "containers": "[]",
        "apps": json.dumps(apps or []),
        "last_heartbeat": "2026-12-02 11:59:00",
    }


def _call_deployed(
    workers: list[dict],
    deployments: list[dict],
    specs: list[dict] | None = None,
    *,
    earnings: list[dict] | None = None,
    health: list[dict] | None = None,
    now: datetime = NOW,
) -> list[dict]:
    req = MagicMock()
    req.cookies = {}
    req.headers = {}
    list_workers = AsyncMock(return_value=workers)
    with (
        patch.object(main, "_require_reader", return_value={"r": "owner"}),
        patch.object(main.database, "list_workers", list_workers),
        patch.object(main.database, "get_deployments", AsyncMock(return_value=deployments)),
        patch.object(main.database, "list_deployment_placements", AsyncMock(return_value=specs or [])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=earnings or [])),
        patch.object(main.database, "get_health_scores", AsyncMock(return_value=health or [])),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main.database, "get_custom_images", AsyncMock(return_value={})),
        patch.object(main, "_now_utc", return_value=now),
    ):
        rows = asyncio.run(main.api_services_deployed(req))
    assert list_workers.await_count == 1, "api_services_deployed must read workers once"
    return rows


class TestFleetInventory:
    def test_requires_at_least_one_online_docker_worker(self):
        complete, blind, partial = placement.fleet_inventory([_android(1, "phone")])
        assert complete is False
        assert blind == []
        assert partial == []

    def test_blind_worker_makes_inventory_incomplete(self):
        complete, blind, partial = placement.fleet_inventory(
            [_worker(1, "alpha"), _worker(2, "bravo", docker_available=False)]
        )
        assert complete is False
        assert [w["name"] for w in blind] == ["bravo"]
        assert partial == []

    def test_partial_proxy_or_route_inventory_makes_inventory_incomplete(self):
        for extra in ({"containers_listed": False}, {"proxied": None}, {"routes_read": False}):
            complete, blind, partial = placement.fleet_inventory(
                [_worker(1, "alpha"), _worker(2, "bravo", extra_info=extra)]
            )
            assert complete is False, extra
            assert blind == []
            assert [w["name"] for w in partial] == ["bravo"]


class TestDashboardMissingRows:
    def test_missing_managed_deployment_renders_with_balance_and_health_and_keeps_timer_untouched(self, monkeypatch):
        monkeypatch.setattr(main, "_deployment_first_missing", {})
        workers = [_worker(1, "alpha", [])]
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]
        earnings = [{"platform": "honeygain", "balance": 12.5, "currency": "USD"}]
        health = [{"slug": "honeygain", "score": 78, "uptime_pct": 81.2, "restarts": 1, "crashes": 0}]

        rows = _call_deployed(workers, deployments, specs, earnings=earnings, health=health)

        assert len(rows) == 1
        row = rows[0]
        assert row["slug"] == "honeygain"
        assert row["container_status"] == "missing"
        assert row["instances"] == 0
        assert row["instance_details"] == []
        assert row["balance"] == 12.5
        assert row["balance_known"] is True
        assert row["health_score"] == 78
        assert row["uptime_pct"] == 81.2
        assert main._deployment_first_missing == {}

    def test_container_still_reported_elsewhere_is_not_missing(self):
        workers = [
            _worker(1, "alpha", []),
            _worker(2, "bravo", [{"slug": "honeygain", "name": "cashpilot-honeygain", "status": "running"}]),
        ]
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        rows = _call_deployed(workers, deployments, specs)
        assert len(rows) == 1
        assert rows[0]["container_status"] == "running"

    def test_external_deployment_stays_external(self):
        workers = [_worker(1, "alpha", [])]
        deployments = [{"slug": "grass", "status": "external", "deployed_at": OLD}]

        rows = _call_deployed(workers, deployments)
        assert len(rows) == 1
        assert rows[0]["container_status"] == "external"

    def test_blind_worker_suppresses_missing_row(self):
        workers = [_worker(1, "alpha", []), _worker(2, "bravo", [], docker_available=False)]
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        assert _call_deployed(workers, deployments, specs) == []

    def test_partial_proxy_or_route_inventory_suppresses_missing_row(self):
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        for extra in ({"containers_listed": False}, {"proxied": None}, {"routes_read": False}):
            workers = [_worker(1, "alpha", [], extra_info=extra)]
            assert _call_deployed(workers, deployments, specs) == [], extra

    def test_unavailable_recorded_placement_is_treated_as_unknown(self):
        workers = [
            _worker(1, "alpha", []),
            _worker(2, "bravo", [], status="offline", last_heartbeat="2026-12-02 11:00:00"),
        ]
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 2, "deployed_at": OLD}]

        assert _call_deployed(workers, deployments, specs) == []

    def test_settling_deploy_is_treated_as_unknown(self):
        workers = [_worker(1, "alpha", [])]
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": FRESH}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": FRESH}]

        assert _call_deployed(workers, deployments, specs) == []
