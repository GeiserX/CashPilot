"""Tests for worker heartbeat, fleet summary, Android app support, stale-worker
purge, health-check gap detection, and login rate-limit cleanup.

Exercises /api/workers/heartbeat, /api/workers, /api/fleet/summary, the DB
migration (client_id identity, apps column), _check_stale_workers,
_run_health_check, and the login-attempt rate limiter.

Requires fastapi + httpx (installed in CI with `uv sync --frozen` from uv.lock).
Skipped automatically in minimal local environments.
"""

import asyncio
import os

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402

try:
    from app.main import (  # noqa: E402
        _authenticate_worker_heartbeat,
        _check_login_rate,
        _check_stale_workers,
        _record_failed_login,
        _run_health_check,
        api_fleet_summary,
        api_list_workers,
        api_worker_heartbeat,
    )
except ImportError:
    pytest.skip(
        "Requires full app dependencies (fastapi, httpx, etc.) — runs in CI",
        allow_module_level=True,
    )

from time import monotonic  # noqa: E402
from types import SimpleNamespace  # noqa: E402
from unittest.mock import AsyncMock, MagicMock, patch  # noqa: E402

from fastapi import HTTPException  # noqa: E402

from app import main  # noqa: E402

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

FLEET_KEY = "test-fleet-key"


def _request(api_key: str = FLEET_KEY):
    """Build a fake Request with Authorization header."""
    req = MagicMock()
    req.headers = {"Authorization": f"Bearer {api_key}"}
    return req


def _worker_row(
    *,
    id: int = 1,
    client_id: str = "srv-1",
    name: str = "server-1",
    url: str = "",
    status: str = "online",
    containers: str = "[]",
    apps: str = "[]",
    # Every real worker reports docker_available on every heartbeat
    # (worker_api.py builds it into system_info), so the DEFAULT row is one that
    # can see Docker. An empty {} now means "cannot read Docker", which is a
    # distinct and much rarer state — tests for it pass it explicitly.
    system_info: str = '{"docker_available": true, "containers_listed": true}',
    last_heartbeat: str = "2026-04-04T12:00:00",
    registered_at: str = "2026-04-01T00:00:00",
    api_key_enc: str | None = None,
):
    return {
        "id": id,
        "client_id": client_id,
        "name": name,
        "url": url,
        "status": status,
        "containers": containers,
        "apps": apps,
        "system_info": system_info,
        "last_heartbeat": last_heartbeat,
        "registered_at": registered_at,
        "api_key_enc": api_key_enc,
    }


def _run(coro):
    return asyncio.run(coro)


# ---------------------------------------------------------------------------
# Heartbeat — client_id identity
# ---------------------------------------------------------------------------


class TestHeartbeatClientId:
    @pytest.fixture(autouse=True)
    def _no_earnings(self):
        # The heartbeat reply carries earnings read from the session database.
        # These tests are about identity, and that database holds whatever an
        # earlier test left in it, so the reply must not depend on it.
        with patch("app.main._earnings_for_worker", new_callable=AsyncMock, return_value=None):
            yield

    def test_client_id_passed_to_upsert(self):
        """When client_id is provided, it's used as the worker identity."""
        mock_upsert = AsyncMock(return_value=42)
        with (
            patch("app.main._authenticate_worker_heartbeat", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.upsert_worker", mock_upsert),
        ):
            result = _run(
                api_worker_heartbeat(
                    _request(),
                    SimpleNamespace(
                        name="My Phone",
                        url="",
                        client_id="android-abc123",
                        new_client_id="",
                        containers=[],
                        apps=[{"slug": "honeygain", "running": True}],
                        system_info={"device_type": "android"},
                    ),
                )
            )
        assert result == {"status": "ok", "worker_id": 42, "earnings_account_ids": True}
        call_kwargs = mock_upsert.call_args.kwargs
        assert call_kwargs["client_id"] == "android-abc123"
        assert call_kwargs["name"] == "My Phone"

    def test_reply_lists_desktop_commands_for_boxes_not_phones(self):
        """A joined Desktop reports its command URL only to a server that lists
        desktop_commands; a phone's reply stays as it was."""
        replies = {}
        for kind, info in (("desktop", {"device_type": "desktop"}), ("phone", {"device_type": "android"})):
            with (
                patch("app.main._authenticate_worker_heartbeat", new_callable=AsyncMock, return_value="ok"),
                patch("app.main.database.upsert_worker", AsyncMock(return_value=5)),
                patch("app.main.database.confirm_worker_key", AsyncMock()),
                patch("app.main._fleet_exits", AsyncMock(return_value=[])),
            ):
                replies[kind] = _run(
                    api_worker_heartbeat(
                        _request(),
                        SimpleNamespace(
                            name=kind,
                            url="",
                            client_id=kind,
                            new_client_id="",
                            containers=[],
                            apps=[],
                            system_info=info,
                        ),
                    )
                )
        assert "desktop_commands" in replies["desktop"]["features"]
        assert "features" not in replies["phone"]

    def test_fallback_to_name_when_no_client_id(self):
        """Old workers that don't send client_id get name used as identity."""
        mock_upsert = AsyncMock(return_value=7)
        with (
            patch("app.main._authenticate_worker_heartbeat", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.upsert_worker", mock_upsert),
        ):
            result = _run(
                api_worker_heartbeat(
                    _request(),
                    SimpleNamespace(
                        name="charlie",
                        url="",
                        client_id="",
                        new_client_id="",
                        containers=[{"slug": "honeygain", "status": "running"}],
                        apps=[],
                        system_info={"docker_available": True},
                    ),
                )
            )
        assert result["status"] == "ok"
        assert mock_upsert.call_args.kwargs["client_id"] == "charlie"

    def test_two_devices_same_name_different_client_id(self):
        """Two devices with the same display name but different client_ids are separate."""
        calls = []

        async def fake_upsert(**kwargs):
            calls.append(kwargs)
            return len(calls)

        with (
            patch("app.main._authenticate_worker_heartbeat", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.upsert_worker", side_effect=fake_upsert),
        ):
            _run(
                api_worker_heartbeat(
                    _request(),
                    SimpleNamespace(
                        name="Samsung S24",
                        url="",
                        client_id="device-aaa",
                        new_client_id="",
                        containers=[],
                        apps=[],
                        system_info={},
                    ),
                )
            )
            _run(
                api_worker_heartbeat(
                    _request(),
                    SimpleNamespace(
                        name="Samsung S24",
                        url="",
                        client_id="device-bbb",
                        new_client_id="",
                        containers=[],
                        apps=[],
                        system_info={},
                    ),
                )
            )
        assert len(calls) == 2
        assert calls[0]["client_id"] == "device-aaa"
        assert calls[1]["client_id"] == "device-bbb"
        # Both have same display name
        assert calls[0]["name"] == calls[1]["name"] == "Samsung S24"


# ---------------------------------------------------------------------------
# Fleet summary — online-only and Android counting
# ---------------------------------------------------------------------------


class TestFleetSummary:
    def test_only_online_workers_counted(self):
        """Offline workers should not inflate container/running counts."""
        workers = [
            _worker_row(
                id=1,
                status="online",
                containers='[{"slug":"hg","status":"running"}]',
            ),
            _worker_row(
                id=2,
                client_id="srv-2",
                name="offline-server",
                status="offline",
                containers='[{"slug":"earnapp","status":"running"},{"slug":"repocket","status":"running"}]',
            ),
        ]
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "t", "r": "owner"}),
        ):
            result = _run(api_fleet_summary(_request()))
        assert result["total_workers"] == 2
        assert result["online_workers"] == 1
        assert result["total_containers"] == 1
        assert result["running_containers"] == 1

    def test_android_apps_counted(self):
        """Android apps should be counted as services in the fleet summary."""
        workers = [
            _worker_row(
                id=1,
                status="online",
                system_info='{"device_type":"android"}',
                containers="[]",
                apps='[{"slug":"honeygain","running":true},{"slug":"earnapp","running":false}]',
            ),
        ]
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "t", "r": "owner"}),
        ):
            result = _run(api_fleet_summary(_request()))
        assert result["total_containers"] == 2
        assert result["running_containers"] == 1

    def test_malformed_json_does_not_crash(self):
        """A worker with corrupted JSON should be skipped, not 500."""
        workers = [
            _worker_row(
                id=1,
                status="online",
                system_info="NOT VALID JSON",
                containers="NOT VALID JSON",
            ),
        ]
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "t", "r": "owner"}),
        ):
            result = _run(api_fleet_summary(_request()))
        # Should not crash — malformed rows degrade gracefully
        assert result["online_workers"] == 1
        assert result["total_containers"] == 0


# ---------------------------------------------------------------------------
# Worker list — Android fields
# ---------------------------------------------------------------------------


class TestWorkerList:
    def test_unmetered_setting_uses_only_the_client_id(self):
        workers = [
            _worker_row(id=1, client_id="rig"),
            _worker_row(id=2, client_id="1"),
        ]
        config = {"worker_rig_watts": "100", "worker_1_unmetered": "true"}
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value=config),
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "t", "r": "owner"}),
        ):
            rig, hosted = _run(api_list_workers(_request()))
        assert rig["watts"] == 100
        assert rig["unmetered"] is False
        assert hosted["unmetered"] is True

    def test_android_worker_returns_apps(self):
        """Android workers should have apps parsed and counted."""
        workers = [
            _worker_row(
                id=1,
                status="online",
                system_info='{"device_type":"android","os":"Android"}',
                containers="[]",
                apps='[{"slug":"honeygain","running":true},{"slug":"repocket","running":true}]',
            ),
        ]
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            # api_list_workers reads config for the per-machine power settings
            # the running-costs card shows (CashPilot-jm6).
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "t", "r": "owner"}),
        ):
            result = _run(api_list_workers(_request()))
        w = result[0]
        assert isinstance(w["apps"], list)
        assert len(w["apps"]) == 2
        assert w["container_count"] == 2
        assert w["running_count"] == 2

    def test_docker_worker_counts_containers(self):
        """Docker workers should count containers, not apps."""
        workers = [
            _worker_row(
                id=1,
                status="online",
                system_info='{"docker_available":true}',
                containers='[{"slug":"honeygain","status":"running"},{"slug":"earnapp","status":"stopped"}]',
                apps="[]",
            ),
        ]
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            # api_list_workers reads config for the per-machine power settings
            # the running-costs card shows (CashPilot-jm6).
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "t", "r": "owner"}),
        ):
            result = _run(api_list_workers(_request()))
        w = result[0]
        assert w["container_count"] == 2
        assert w["running_count"] == 1


# ---------------------------------------------------------------------------
# Stale-worker purge — enrolled workers must survive long outages
# ---------------------------------------------------------------------------


class TestStaleWorkerPurge:
    def test_enrolled_worker_offline_over_1h_not_deleted(self):
        """A worker that completed enrollment (has api_key_enc) must never be
        auto-deleted, even after a long outage — deleting the row would strand
        its persisted per-worker key with no matching row, locking it out
        forever on its next heartbeat (it no longer holds the shared key)."""
        workers = [
            _worker_row(
                id=1,
                status="offline",
                last_heartbeat="2020-01-01T00:00:00",  # long past the 1h purge cutoff
                api_key_enc="encrypted-key-blob",
            ),
        ]
        mock_delete = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.mark_worker_offline_if_unchanged", new_callable=AsyncMock, return_value=True),
            patch("app.main.database.record_alert", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.delete_worker", mock_delete),
        ):
            _run(_check_stale_workers())
        mock_delete.assert_not_called()

    def test_unenrolled_worker_offline_over_1h_still_purged(self):
        """A worker that never completed enrollment (no api_key_enc) holds no
        identity worth preserving, so it is still purged after a long outage —
        the fix must not turn purging off entirely."""
        workers = [
            _worker_row(
                id=2,
                client_id="srv-2",
                name="never-enrolled",
                status="offline",
                last_heartbeat="2020-01-01T00:00:00",
                api_key_enc=None,
            ),
        ]
        mock_delete = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.mark_worker_offline_if_unchanged", new_callable=AsyncMock, return_value=True),
            patch("app.main.database.record_alert", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.delete_worker", mock_delete),
        ):
            _run(_check_stale_workers())
        mock_delete.assert_called_once_with(2)

    def test_enrolled_worker_can_reauthenticate_after_surviving_outage(self):
        """After surviving a long outage (not deleted), the worker's own
        per-worker key must still authenticate normally."""
        worker_key = "worker-own-key-abc"
        # FLEET_API_KEY is read when app.main is first imported, which may be
        # by another test module before this one sets CASHPILOT_API_KEY.
        with (
            patch.object(main, "FLEET_API_KEY", FLEET_KEY),
            patch(
                "app.main.database.get_worker_auth_state",
                new_callable=AsyncMock,
                return_value=(1, worker_key, True),
            ),
        ):
            state = _run(_authenticate_worker_heartbeat(_request(worker_key), "srv-1"))
        assert state == "ok"

    def test_bad_worker_entry_does_not_abort_others(self):
        """A malformed last_heartbeat on one worker must not stop the others
        in the same batch from being processed (per-worker error boundary)."""
        bad = _worker_row(id=4, name="bad", status="online", last_heartbeat="not-a-real-timestamp")
        good = _worker_row(id=3, name="good", status="online", last_heartbeat="2020-01-01T00:00:00")
        mock_mark = AsyncMock(return_value=True)
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[bad, good]),
            patch("app.main.database.mark_worker_offline_if_unchanged", mock_mark),
            patch("app.main.database.record_alert", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.delete_worker", new_callable=AsyncMock),
        ):
            _run(_check_stale_workers())
        # The offline mark is conditional on the heartbeat the decision came
        # from — the sweep hands over exactly what it read.
        mock_mark.assert_called_once_with(3, "2020-01-01T00:00:00")


# ---------------------------------------------------------------------------
# Health check — a service vanished entirely from the heartbeat
# ---------------------------------------------------------------------------


def _batched_events(mock):
    """The single batched event list passed to record_health_events ([] if uncalled)."""
    return list(mock.call_args.args[0]) if mock.call_args else []


class TestHealthCheckVanishedService:
    def test_known_deployment_missing_from_heartbeat_gets_check_down(self):
        """A Docker-backed deployment absent from every online worker's
        current data (not merely stopped — genuinely missing) must get an
        explicit check_down so its health score reflects reality instead of
        freezing wherever it last was."""
        workers = [_worker_row(id=1, status="online", containers="[]")]
        deployments = [{"slug": "honeygain", "status": "running"}]
        mock_record = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
            patch("app.main.database.record_health_events", mock_record),
        ):
            _run(_run_health_check())
        assert ("honeygain", "check_down", "missing from heartbeat") in _batched_events(mock_record)

    def test_external_deployment_never_flagged_missing(self):
        """External (no-container) deployments like Grass/Bytelixir are never
        reported by any worker, so they must never be flagged 'missing' —
        that would flag them as down on every single check cycle."""
        workers = [_worker_row(id=1, status="online", containers="[]")]
        deployments = [{"slug": "grass", "status": "external"}]
        mock_record = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
            patch("app.main.database.record_health_events", mock_record),
        ):
            _run(_run_health_check())
        assert all(e[0] != "grass" for e in _batched_events(mock_record))

    def test_fully_offline_fleet_does_not_flag_missing(self):
        """With no worker online there is no heartbeat data to trust either
        way, so a known deployment must not be flagged check_down — that
        would misreport downtime we can't actually observe."""
        workers = [_worker_row(id=1, status="offline", containers="[]")]
        deployments = [{"slug": "honeygain", "status": "running"}]
        mock_record = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
            patch("app.main.database.record_health_events", mock_record),
        ):
            _run(_run_health_check())
        assert _batched_events(mock_record) == []

    def test_service_present_in_heartbeat_not_double_flagged(self):
        """A service still reported by a worker must get exactly one health
        event — the normal per-instance one — never a second 'missing' event
        stacked on top of it (no double-counting)."""
        workers = [
            _worker_row(
                id=1,
                status="online",
                containers='[{"slug":"honeygain","status":"running"}]',
            )
        ]
        deployments = [{"slug": "honeygain", "status": "running"}]
        mock_record = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
            patch("app.main.database.record_health_events", mock_record),
        ):
            _run(_run_health_check())
        # Exactly one event (the normal check_ok), never a second "missing" on top.
        assert _batched_events(mock_record) == [("honeygain", "check_ok", "")]

    @pytest.mark.parametrize(
        "info",
        [
            '{"docker_available": true, "routes_read": false}',
            '{"docker_available": true, "proxied": null}',
            '{"docker_available": true, "containers_listed": false}',
        ],
    )
    def test_a_heartbeat_that_says_its_lists_are_not_whole_flags_nothing_missing(self, info):
        """A routed service's copy is left out when the worker could not read its routes: unknown, not down."""
        workers = [_worker_row(id=1, status="online", containers="[]", system_info=info)]
        deployments = [{"slug": "honeygain", "status": "running"}]
        mock_record = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
            patch("app.main.database.record_health_events", mock_record),
        ):
            _run(_run_health_check())
        # It ran to the end: a health check that stopped early writes nothing either.
        mock_record.assert_awaited_once()
        assert all(e[0] != "honeygain" for e in _batched_events(mock_record))

    def test_a_partial_heartbeat_names_its_worker_once_per_change(self, caplog):
        """The gate switches the missing check off for the whole fleet, so it says so, and which worker."""
        import logging

        partial = _worker_row(
            id=1,
            name="alpha",
            status="online",
            containers="[]",
            system_info='{"docker_available": true, "routes_read": false}',
        )
        whole = _worker_row(
            id=1,
            name="alpha",
            status="online",
            containers="[]",
            system_info='{"docker_available": true, "containers_listed": true}',
        )
        deployments = [{"slug": "honeygain", "status": "running"}]
        with (
            caplog.at_level(logging.INFO, logger="app.main"),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
            patch("app.main.database.record_health_events", AsyncMock()),
        ):
            for rows in ([partial], [partial], [partial], [whole]):
                with patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=rows):
                    _run(_run_health_check())
        warned = [r.getMessage() for r in caplog.records if "does not list everything" in r.getMessage()]
        assert len(warned) == 1 and "alpha" in warned[0]
        assert len([r for r in caplog.records if "lists everything;" in r.getMessage()]) == 1

    def test_the_statuses_and_the_completeness_come_from_one_read_of_the_workers(self):
        """A complete heartbeat landing between two reads must not make an older partial list look whole."""
        partial = [
            _worker_row(
                id=1, status="online", containers="[]", system_info='{"docker_available": true, "routes_read": false}'
            )
        ]
        whole = [
            _worker_row(
                id=1,
                status="online",
                containers='[{"slug":"honeygain","status":"running"}]',
                system_info='{"docker_available": true}',
            )
        ]
        deployments = [{"slug": "honeygain", "status": "running"}]
        mock_record = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, side_effect=[partial, whole, whole]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
            patch("app.main.database.record_health_events", mock_record),
        ):
            _run(_run_health_check())
        mock_record.assert_awaited_once()
        assert ("honeygain", "check_down", "missing from heartbeat") not in _batched_events(mock_record)


class TestHealthCheckPhoneApps:
    """A phone reports its apps three ways: running, stopped, or unknown when it
    lacks the access to look. Unknown is not down, so it writes no event."""

    def _events(self):
        phone = _worker_row(
            id=2,
            client_id="phone-1",
            name="OPPO",
            system_info='{"os": "Android", "device_type": "android"}',
            apps='[{"slug":"grass","running":false},{"slug":"wipter","running":null},{"slug":"nodle","running":true}]',
        )
        mock_record = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[phone]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.record_health_events", mock_record),
        ):
            _run(_run_health_check())
        return _batched_events(mock_record)

    def test_unknown_app_records_no_downtime(self):
        assert all(e[0] != "wipter" for e in self._events())

    def test_stopped_and_running_apps_are_still_recorded(self):
        events = self._events()
        assert ("grass", "check_down", "stopped") in events
        assert ("nodle", "check_ok", "") in events

    @staticmethod
    def _run_with(workers):
        mock_record = AsyncMock()
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.record_health_events", mock_record),
        ):
            _run(_run_health_check())
        return _batched_events(mock_record)

    @pytest.mark.parametrize("phone_first", [False, True])
    def test_unknown_phone_app_never_hides_a_stopped_container(self, phone_first):
        """A server's exited copy is downtime whichever order the workers come in."""
        server = _worker_row(id=1, containers='[{"slug":"wipter","status":"exited"}]')
        phone = _worker_row(
            id=2,
            client_id="phone-1",
            name="OPPO",
            system_info='{"os": "Android", "device_type": "android"}',
            apps='[{"slug":"wipter","running":null}]',
        )
        workers = [phone, server] if phone_first else [server, phone]
        assert self._run_with(workers) == [("wipter", "check_down", "exited")]

    def test_a_container_with_no_status_still_counts_as_down(self):
        """Only a phone's unknown is skipped; a Docker copy missing its status is not."""
        server = _worker_row(id=1, containers='[{"slug":"honeygain"}]')
        assert self._run_with([server]) == [("honeygain", "check_down", "unknown")]


# ---------------------------------------------------------------------------
# Login rate limiting — the attempts dict must not grow forever
# ---------------------------------------------------------------------------


class TestLoginRateLimitCleanup:
    def test_key_removed_once_attempts_age_out(self):
        """Once a client's failed-attempt timestamps all age past the
        window, its dict entry must be deleted entirely — not left behind as
        an empty list forever (the unbounded-growth bug: one key per
        distinct IP ever seen, never reclaimed)."""
        main._login_attempts.clear()
        ip = "203.0.113.5"
        main._login_attempts[ip] = [monotonic() - (main._LOGIN_WINDOW_SECONDS + 10)]
        _check_login_rate(ip)
        assert ip not in main._login_attempts

    def test_never_failed_ip_leaves_no_key(self):
        """An IP that merely checks in (e.g. a successful first-try login)
        must not leave any dict entry behind at all."""
        main._login_attempts.clear()
        ip = "203.0.113.8"
        _check_login_rate(ip)
        assert ip not in main._login_attempts

    def test_key_present_while_within_window(self):
        """A recent failed attempt is still tracked — the cleanup fix must
        not break real rate limiting."""
        main._login_attempts.clear()
        ip = "203.0.113.6"
        _record_failed_login(ip)
        _check_login_rate(ip)
        assert ip in main._login_attempts

    def test_rate_limit_still_triggers_after_cleanup_fix(self):
        """5 failed attempts within the window still 429 (behavior preserved
        by the cleanup fix)."""
        main._login_attempts.clear()
        ip = "203.0.113.7"
        for _ in range(main._LOGIN_MAX_ATTEMPTS):
            _record_failed_login(ip)
        with pytest.raises(HTTPException) as exc_info:
            _check_login_rate(ip)
        assert exc_info.value.status_code == 429
