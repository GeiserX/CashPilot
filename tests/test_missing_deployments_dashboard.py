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

import pytest
from fastapi import HTTPException

from app import main, placement

NOW = datetime(2026, 12, 2, 12, 0, tzinfo=UTC)
OLD = "2026-11-01 00:00:00"
FRESH = (NOW - timedelta(minutes=5)).strftime("%Y-%m-%d %H:%M:%S")
PARTIAL_INVENTORIES = (
    {"containers_listed": False},
    {"proxied": None},
    {"proxied_listed": False},
    {"routes_read": False},
)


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
    info: dict = {
        "docker_available": docker_available,
        "containers_listed": True,
        "proxied": [],
        "proxied_listed": True,
        "routes_read": True,
    }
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

    @pytest.mark.parametrize("confirmed", [False, True])
    def test_an_empty_docker_list_needs_confirmation(self, confirmed):
        worker = _worker(1, "alpha")
        if not confirmed:
            info = json.loads(worker["system_info"])
            del info["containers_listed"]
            worker["system_info"] = json.dumps(info)

        complete, blind, partial = placement.fleet_inventory([worker])

        assert complete is confirmed
        assert blind == []
        assert partial == ([] if confirmed else [worker])

    def test_a_routed_tunnel_with_no_earner_does_not_hide_a_missing_deployment(self):
        tunnel = {"slug": "honeygain", "proxy_id": 3, "routed": True, "status": "missing"}
        worker = _worker(1, "alpha", extra_info={"proxied": [tunnel]})
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]
        first_missing = {("honeygain", wid): NOW - timedelta(hours=1) for wid in (None, 1)}

        found = placement.missing(deployments, specs, [worker], now=NOW, first_missing=first_missing)

        assert found == {
            "honeygain": {
                "everywhere": True,
                "boxes": [{"worker_id": 1, "name": "alpha"}],
                "still_on": [],
            }
        }

    def test_partial_proxy_or_route_inventory_makes_inventory_incomplete(self):
        for extra in PARTIAL_INVENTORIES:
            complete, blind, partial = placement.fleet_inventory(
                [_worker(1, "alpha"), _worker(2, "bravo", extra_info=extra)]
            )
            assert complete is False, extra
            assert blind == []
            assert [w["name"] for w in partial] == ["bravo"]


class TestDashboardMissingRows:
    def test_missing_managed_deployment_renders_with_balance_and_health_and_keeps_timer_untouched(self, monkeypatch):
        first_seen = NOW - timedelta(hours=1)
        monkeypatch.setattr(main, "_deployment_first_missing", {("honeygain", 1): first_seen})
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
        assert main._deployment_first_missing == {("honeygain", 1): first_seen}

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

        for extra in PARTIAL_INVENTORIES:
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

    @pytest.mark.parametrize("field", ["containers_listed", "proxied", "proxied_listed", "routes_read"])
    def test_older_heartbeat_cannot_prove_absence(self, field):
        worker = _worker(1, "alpha", [{"slug": "earnapp", "name": "cashpilot-earnapp"}])
        info = json.loads(worker["system_info"])
        del info[field]
        worker["system_info"] = json.dumps(info)
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        assert {row["slug"] for row in _call_deployed([worker], deployments, specs)} == {"earnapp"}

    def test_unrelated_older_worker_does_not_override_the_recorded_workers_inventory(self):
        worker = _worker(2, "bravo", [{"name": "sample-unmanaged"}], extra_info={"containers_listed": None})
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        rows = _call_deployed([_worker(1, "alpha"), worker], deployments, specs)
        assert [(row["slug"], row["container_status"]) for row in rows] == [("honeygain", "missing")]

    def test_stale_inventory_is_unknown_before_the_offline_sweep(self):
        worker = _worker(1, "alpha", last_heartbeat="2026-12-02 11:56:59")
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        assert _call_deployed([worker], deployments, specs) == []

    def test_legacy_deployment_could_be_on_an_offline_worker_without_a_recent_inventory(self):
        workers = [
            _worker(1, "alpha"),
            _worker(2, "bravo", status="offline", last_heartbeat="2026-12-01 11:00:00"),
        ]
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]

        assert _call_deployed(workers, deployments) == []

    @pytest.mark.parametrize("complete", [False, True])
    def test_tunnel_without_earner_obeys_inventory_check(self, complete):
        tunnel = {"slug": "honeygain", "proxy_id": 3, "routed": True, "status": "missing", "container_id": ""}
        worker = _worker(1, "alpha", extra_info={"proxied": [tunnel], "containers_listed": complete})
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        rows = _call_deployed([worker], deployments, specs)
        if complete:
            assert [(row["container_status"], row["instances"]) for row in rows] == [("missing", 0)]
        else:
            assert rows == []

    @pytest.mark.parametrize("suffix", ["-next", "-replaced"])
    def test_earner_in_a_proxy_move_is_evidence_of_presence_even_without_route_marker(self, suffix):
        copy = {
            "slug": "honeygain",
            "proxy_id": 3,
            "name": f"cashpilot-honeygain-p3{suffix}",
            "status": "exited",
            "container_id": "earner-id",
            "moving": True,
            "routed_move": True,
        }
        worker = _worker(1, "alpha", extra_info={"proxied": [copy]})
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        assert _call_deployed([worker], deployments, specs) == []

    @pytest.mark.parametrize("moving", [False, True])
    def test_a_separate_proxied_copy_does_not_hide_a_missing_direct_deployment(self, moving):
        copy = {
            "slug": "honeygain",
            "proxy_id": 3,
            "name": "cashpilot-honeygain-p3",
            "status": "running",
            "container_id": "earner-id",
            "moving": moving,
        }
        worker = _worker(1, "alpha", extra_info={"proxied": [copy]})
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        rows = _call_deployed([worker], deployments, specs)
        assert [(row["slug"], row["container_status"]) for row in rows] == [("honeygain", "missing")]

    def test_an_offline_workers_old_move_does_not_hide_another_workers_missing_deployment(self):
        copy = {
            "slug": "honeygain",
            "proxy_id": 3,
            "status": "exited",
            "container_id": "earner-id",
            "moving": True,
            "routed_move": True,
        }
        workers = [
            _worker(1, "alpha"),
            _worker(2, "bravo", status="offline", extra_info={"proxied": [copy]}),
        ]
        deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
        specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]

        rows = _call_deployed(workers, deployments, specs)
        assert [(row["slug"], row["container_status"]) for row in rows] == [("honeygain", "missing")]


@pytest.mark.parametrize(
    "extra",
    [
        *PARTIAL_INVENTORIES,
        {"containers_listed": None},
        {"proxied": [{"slug": "honeygain", "proxy_id": 3, "status": "exited", "routed_move": True}]},
    ],
)
@pytest.mark.parametrize("scope", ["legacy", "fleet", "worker"])
def test_forget_rechecks_inventory_after_the_dashboard_showed_missing(extra, scope):
    deployments = [{"slug": "honeygain", "status": "running", "deployed_at": OLD}]
    specs = [] if scope == "legacy" else [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]
    assert [row["container_status"] for row in _call_deployed([_worker(1, "alpha")], deployments, specs)] == ["missing"]

    worker = _worker(1, "alpha", extra_info=extra)
    if extra == {"containers_listed": None}:
        info = json.loads(worker["system_info"])
        del info["containers_listed"]
        worker["system_info"] = json.dumps(info)
    result, forget = _try_forget([worker], deployments[0], specs, scope)

    assert isinstance(result, HTTPException) and result.status_code == 409
    forget.assert_not_awaited()


def _try_forget(workers, deployment, specs, scope):
    forget = AsyncMock(return_value=None)
    with (
        patch.object(main, "_require_writer"),
        patch.object(main, "_now_utc", return_value=NOW),
        patch.object(main, "_missing_deployment_check", AsyncMock()),
        patch.object(main, "_drop_missing_alert", AsyncMock()),
        patch.object(main.database, "list_workers", AsyncMock(return_value=workers)),
        patch.object(main.database, "list_deployment_placements", AsyncMock(return_value=specs)),
        patch.object(main.database, "get_deployment", AsyncMock(return_value=deployment)),
        patch.object(main.database, "forget_deployment_if_unchanged", forget),
    ):
        try:
            result = asyncio.run(
                main.api_forget_deployment(MagicMock(), deployment["slug"], worker_id=1 if scope == "worker" else None)
            )
        except HTTPException as exc:
            result = exc
    return result, forget


@pytest.mark.parametrize("scope", ["legacy", "fleet", "worker"])
def test_forget_accepts_a_complete_last_report_from_before_the_worker_went_offline(scope):
    deployment = {"slug": "honeygain", "status": "running", "deployed_at": OLD}
    specs = [] if scope == "legacy" else [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]
    worker = _worker(1, "alpha", status="offline", last_heartbeat="2026-12-01 12:00:00")

    result, forget = _try_forget([worker], deployment, specs, scope)

    assert result == {"status": "forgotten"}
    forget.assert_awaited_once_with(
        "honeygain", 1 if scope == "worker" else None, deployment, {row["worker_id"]: row for row in specs}, [worker]
    )


@pytest.mark.parametrize("scope", ["legacy", "fleet", "worker"])
def test_forget_refuses_if_a_redeploy_is_newer_than_the_last_report(scope):
    deployed_at = "2026-12-02 11:59:30"
    deployment = {"slug": "honeygain", "status": "running", "deployed_at": deployed_at}
    specs = [] if scope == "legacy" else [{"slug": "honeygain", "worker_id": 1, "deployed_at": deployed_at}]

    result, forget = _try_forget([_worker(1, "alpha")], deployment, specs, scope)

    assert isinstance(result, HTTPException) and result.status_code == 409
    forget.assert_not_awaited()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "interruption", ["redeploy", "pending_proxy_removal", "routed_copy", "ordinary_copy", "heartbeat", "none"]
)
async def test_forget_preserves_records_when_deployment_changes_after_the_read(tmp_path, monkeypatch, interruption):
    db = main.database
    monkeypatch.setattr(db, "DB_DIR", tmp_path)
    monkeypatch.setattr(db, "DB_PATH", tmp_path / "cashpilot.db")
    monkeypatch.setattr(main, "_require_writer", lambda request: None)
    monkeypatch.setattr(main, "_now_utc", lambda: NOW)
    monkeypatch.setattr(main, "_missing_deployment_check", AsyncMock())
    monkeypatch.setattr(main, "_drop_missing_alert", AsyncMock())

    try:
        await db.init_db()
        worker = _worker(1, "alpha")
        wid = await db.upsert_worker("alpha", "alpha", system_info=worker["system_info"])
        await db.save_deployment("honeygain", "old-id", spec={"route": {"proxy_id": 3}}, worker_id=wid)
        conn = await db._get_db()
        await conn.execute("UPDATE deployments SET deployed_at = ?", (OLD,))
        await conn.execute("UPDATE deployment_specs SET deployed_at = ?", (OLD,))
        await conn.execute("UPDATE workers SET last_heartbeat = ?", (worker["last_heartbeat"],))
        await conn.commit()

        if interruption in {"pending_proxy_removal", "routed_copy", "ordinary_copy"}:
            await db.save_proxied_copy(3 if interruption == "routed_copy" else 4, wid, "honeygain")
        if interruption == "pending_proxy_removal":
            await db.set_proxied_copy_removing(4, wid, "honeygain", True)

        list_workers = db.list_workers

        async def workers_after_placement_read():
            workers = await list_workers()
            if interruption == "redeploy":
                await db.save_deployment("honeygain", "replacement-id", spec={}, worker_id=wid)
            if interruption == "heartbeat":
                await db.upsert_worker(
                    "alpha", "alpha", system_info='{"docker_available": true, "containers_listed": false}'
                )
            return workers

        monkeypatch.setattr(db, "list_workers", workers_after_placement_read)
        if interruption in {"none", "ordinary_copy"}:
            assert await main.api_forget_deployment(MagicMock(), "honeygain", worker_id=wid) == {"status": "forgotten"}
            assert await db.get_deployment("honeygain") is None
            assert await db.list_deployment_placements() == []
            return
        with pytest.raises(HTTPException) as exc:
            await main.api_forget_deployment(MagicMock(), "honeygain", worker_id=wid)

        assert exc.value.status_code == 409
        if interruption == "routed_copy":
            assert exc.value.detail == "Remove the copies running through this proxy first"
        if interruption == "pending_proxy_removal":
            assert exc.value.detail.startswith("The worker has not confirmed yet.")
        assert (await db.get_deployment("honeygain"))["container_id"] == (
            "replacement-id" if interruption == "redeploy" else "old-id"
        )
        assert [(row["slug"], row["worker_id"]) for row in await db.list_deployment_placements()] == [
            ("honeygain", wid)
        ]
    finally:
        await db.close_shared()


def test_forget_preserves_a_parked_routed_copy_in_an_offline_workers_last_report():
    slug = "honeygain"
    deployment = {"slug": slug, "status": "running", "deployed_at": OLD}
    specs = [{"slug": slug, "worker_id": 1, "deployed_at": OLD}]
    worker = _worker(
        1,
        "alpha",
        status="offline",
        last_heartbeat="2026-12-01 12:00:00",
        extra_info={"proxied": [{"slug": slug, "proxy_id": 3, "status": "exited", "routed_move": True}]},
    )

    result, forget = _try_forget([worker], deployment, specs, "worker")

    assert isinstance(result, HTTPException) and result.status_code == 409
    forget.assert_not_awaited()


@pytest.mark.parametrize("fleet_wide", [False, True])
def test_fleet_forget_rechecks_another_workers_inventory(fleet_wide):
    deployment = {"slug": "honeygain", "status": "running", "deployed_at": OLD}
    specs = [{"slug": "honeygain", "worker_id": 1, "deployed_at": OLD}]
    worker = _worker(1, "alpha")
    assert [row["container_status"] for row in _call_deployed([worker, _worker(2, "bravo")], [deployment], specs)] == [
        "missing"
    ]
    workers = [worker, _worker(2, "bravo", extra_info={"containers_listed": None})]
    result, forget = _try_forget(workers, deployment, specs, "fleet" if fleet_wide else "worker")

    if fleet_wide:
        assert isinstance(result, HTTPException) and result.status_code == 409
        forget.assert_not_awaited()
    else:
        assert result == {"status": "forgotten"}
        forget.assert_awaited_once_with("honeygain", 1, deployment, {1: specs[0]}, workers)
