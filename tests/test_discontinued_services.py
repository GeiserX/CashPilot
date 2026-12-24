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
    assert "function discontinuedItem(svc)" in js
    assert "function removeEverywhere(slug)" in js
    assert "res.proxied_error" in js
    assert "res.status === 'removing'" in js
    assert "app.svc.remove_pending" in js
    assert "level: 'fail'" in js
    assert "app.attn.tag.discontinued" in js
    assert 'data-action="removeEverywhere"' in js
    assert "badge-error" in js
