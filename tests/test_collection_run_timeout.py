"""Regression tests for CashPilot-1iop: overall collection run timeout and repeated lock-skip escalation.

A wedged collector or off-HTTP hang (DB write, stalled /data) used to hold
``_collection_lock`` forever while every subsequent scheduled tick skip-returned
with a routine INFO log.
"""

import asyncio
import logging
import os
from contextlib import ExitStack
from unittest.mock import AsyncMock, patch

import aiosqlite

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402

try:
    from app import main, metrics  # noqa: E402
    from app.collectors.base import EarningsResult  # noqa: E402
except ImportError:
    pytest.skip(
        "Requires full app dependencies (fastapi, httpx, etc.) — runs in CI",
        allow_module_level=True,
    )


@pytest.fixture
def _isolated_collection_state():
    """Reset collection globals and enable fresh Prometheus metrics for each test."""
    orig_alerts = list(main._collector_alerts)
    orig_skips = getattr(main, "_collection_lock_skips", 0)
    orig_timeout = getattr(main, "COLLECTION_TIMEOUT_SEC", None)
    orig_enabled = metrics.METRICS_ENABLED
    orig_registry = metrics._registry
    orig_metrics = metrics._metrics.copy()

    main._collector_alerts = []
    if hasattr(main, "_collection_lock_skips"):
        main._collection_lock_skips = 0
    metrics.METRICS_ENABLED = True
    metrics._init_metrics()

    try:
        yield
    finally:
        main._collector_alerts = orig_alerts
        if hasattr(main, "_collection_lock_skips"):
            main._collection_lock_skips = orig_skips
        if hasattr(main, "COLLECTION_TIMEOUT_SEC"):
            main.COLLECTION_TIMEOUT_SEC = orig_timeout
        metrics.METRICS_ENABLED = orig_enabled
        metrics._registry = orig_registry
        metrics._metrics = orig_metrics


class _HangingCollector:
    platform = "stuck_provider"

    def __init__(self, cancelled_flag: list[bool]):
        self._cancelled = cancelled_flag

    async def collect(self):
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            self._cancelled.append(True)
            raise


class _HealthyCollector:
    platform = "ok_provider"

    async def collect(self):
        return EarningsResult(platform=self.platform, balance=1.5, currency="USD")


def _common_patches(collectors):
    return (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "x"}])),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main.database, "upsert_earnings", AsyncMock()),
        patch.object(main.database, "record_alert", AsyncMock(return_value=False)),
        patch.object(main.database, "clear_alerts", AsyncMock()),
        patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
        patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
        patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[])),
        patch.object(main, "_record_balance_reads", AsyncMock()),
        patch.object(main, "_account_disabled_check", AsyncMock()),
        patch.object(main, "_offline_worker_alerts", AsyncMock(return_value=[])),
        patch.object(main, "_proxy_cap_alerts", AsyncMock(return_value=[])),
        patch("app.collectors.make_collectors", lambda deployments, config: list(collectors)),
        patch("app.collectors._close_stale", AsyncMock()),
        patch.object(main, "_spawn", lambda coro: coro.close()),
    )


class TestCollectionTimeoutBounds:
    @pytest.mark.parametrize("interval_min", [60, 15, 5, 1])
    def test_default_timeout_is_strictly_below_interval(self, interval_min):
        with (
            patch.object(main, "COLLECT_INTERVAL_MIN", interval_min),
            patch.object(main, "COLLECTION_TIMEOUT_SEC", None),
        ):
            timeout_s = main._collection_timeout_seconds()
        assert 0 < timeout_s < interval_min * 60

    def test_configured_timeout_is_clamped_below_interval(self):
        with (
            patch.object(main, "COLLECT_INTERVAL_MIN", 5),
            patch.object(main, "COLLECTION_TIMEOUT_SEC", 9999.0),
        ):
            timeout_s = main._collection_timeout_seconds()
        assert 0 < timeout_s < 5 * 60


class TestCollectionRunTimeout:
    @pytest.mark.asyncio
    async def test_hung_collector_times_out_releases_lock_and_allows_next_run(self, _isolated_collection_state, caplog):
        cancelled: list[bool] = []
        # Seed a per-platform alert to verify timeout does not clobber it.
        main._collector_alerts = [{"kind": "collector", "platform": "other", "error": "existing"}]

        with (
            patch.object(main, "COLLECTION_TIMEOUT_SEC", 0.05),
            caplog.at_level(logging.ERROR, logger="app.main"),
            patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "x"}])),
            patch.object(main.database, "get_config", AsyncMock(return_value={})),
            patch("app.collectors.make_collectors", lambda d, c: [_HangingCollector(cancelled)]),
            patch("app.collectors._close_stale", AsyncMock()),
        ):
            await asyncio.wait_for(main._run_collection(), timeout=1.0)

        assert cancelled == [True], "Hung collector task must be cancelled on timeout"
        assert not main._collection_lock.locked(), "Lock must be released after timeout"
        assert any("timed out" in rec.message.lower() for rec in caplog.records if rec.levelno >= logging.ERROR)
        assert metrics._metrics["collection_timeouts_total"]._value.get() == 1
        assert metrics._metrics["collection_errors_total"].labels(platform="collection")._value.get() == 1
        assert metrics._metrics["collection_runs_total"].labels(result="error")._value.get() == 1
        assert any(
            a.get("platform") == "collection" and "timed out" in a.get("error", "").lower()
            for a in main._collector_alerts
        )
        assert any(a.get("platform") == "other" for a in main._collector_alerts)

        # Next collection run must proceed normally and clear the collection timeout alert.
        patches = _common_patches([_HealthyCollector()])
        with (
            patches[0],
            patches[1],
            patches[2],
            patches[3],
            patches[4],
            patches[5],
            patches[6],
            patches[7],
            patches[8],
            patches[9],
            patches[10],
            patches[11],
            patches[12],
            patches[13],
            patches[14],
            patches[15],
        ):
            await asyncio.wait_for(main._run_collection(), timeout=1.0)

        assert not main._collection_lock.locked()
        assert metrics._metrics["collection_runs_total"].labels(result="success")._value.get() == 1
        assert not any(a.get("platform") == "collection" for a in main._collector_alerts)

    @pytest.mark.asyncio
    async def test_hung_db_call_outside_gather_times_out_and_releases_lock(self, _isolated_collection_state):
        async def _hang():
            await asyncio.Event().wait()

        with (
            patch.object(main, "COLLECTION_TIMEOUT_SEC", 0.05),
            patch.object(main.database, "get_deployments", _hang),
        ):
            await asyncio.wait_for(main._run_collection(), timeout=1.0)

        assert not main._collection_lock.locked()
        assert metrics._metrics["collection_timeouts_total"]._value.get() == 1
        assert any(a.get("platform") == "collection" for a in main._collector_alerts)


class TestCollectionAfterRestart:
    @pytest.mark.asyncio
    async def test_a_locked_attempt_stamp_leaves_the_shared_connection_writable(
        self, _isolated_collection_state, monkeypatch, tmp_path
    ):
        db_path = tmp_path / "cashpilot.db"
        monkeypatch.setattr(main.database, "DB_DIR", tmp_path)
        monkeypatch.setattr(main.database, "DB_PATH", db_path)
        await main.database.init_db()
        shared = await main.database._get_db()
        monkeypatch.setattr(main.database, "get_deployments", AsyncMock(side_effect=RuntimeError("collection failed")))

        async with aiosqlite.connect(db_path) as writer:
            await writer.execute("BEGIN IMMEDIATE")
            await main._run_collection()
            await writer.rollback()
            try:
                # Drain any operation from the timed-out stamp before checking locks.
                async with shared.execute("SELECT 1") as cursor:
                    await cursor.fetchone()
                assert not shared.in_transaction
            finally:
                await shared.rollback()

    @pytest.mark.asyncio
    async def test_a_failed_attempt_replaces_an_earlier_success_even_when_sqlite_is_locked(
        self, _isolated_collection_state, monkeypatch, tmp_path
    ):
        db_path = tmp_path / "cashpilot.db"
        monkeypatch.setattr(main.database, "DB_DIR", tmp_path)
        monkeypatch.setattr(main.database, "DB_PATH", db_path)
        monkeypatch.setattr(main, "_collection_has_run", False)
        await main.database.init_db()
        await main.database.record_collection_attempt(True)

        async with aiosqlite.connect(db_path) as writer:

            async def fail_with_database_locked():
                await writer.execute("BEGIN IMMEDIATE")
                raise RuntimeError("collection failed")

            monkeypatch.setattr(main.database, "get_deployments", fail_with_database_locked)
            await main._run_collection()
            assert writer.in_transaction

        await main.database.close_shared()
        main._collection_has_run = False
        await main._warm_collector_alerts()

        assert main._collection_has_run is True
        assert any(alert["platform"] == "collection" for alert in main._collector_alerts)

    @pytest.mark.asyncio
    async def test_an_alert_read_error_still_falls_back_to_earnings(self, monkeypatch, _isolated_collection_state):
        monkeypatch.setattr(main, "_collection_has_run", False)
        monkeypatch.setattr(main.database, "list_alerts", AsyncMock(side_effect=RuntimeError("alerts unavailable")))
        monkeypatch.setattr(main.database, "last_collection_attempt", AsyncMock(return_value=None))
        monkeypatch.setattr(main.database, "get_earnings_summary", AsyncMock(return_value=[{"platform": "example"}]))

        await main._warm_collector_alerts()

        assert main._collection_has_run is True
        assert any(a["platform"] == "alerts" and "restore" in a["error"] for a in main._collector_alerts)

    @pytest.mark.asyncio
    async def test_failed_attempt_is_restored_alongside_a_payout(self, monkeypatch, _isolated_collection_state):
        monkeypatch.setattr(main, "_collection_has_run", False)
        monkeypatch.setattr(
            main.database,
            "list_alerts",
            AsyncMock(return_value=[{"kind": "payout", "subject": "grass", "message": "Pay"}]),
        )
        monkeypatch.setattr(main.database, "last_collection_attempt", AsyncMock(return_value=False))

        await main._warm_collector_alerts()

        assert main._collection_has_run is True
        assert {a["platform"] for a in main._collector_alerts} >= {"grass", "collection"}

    @pytest.mark.asyncio
    @pytest.mark.parametrize("failed", [False, True])
    async def test_an_attempt_without_any_durable_alerts_or_earnings_is_restored(
        self, failed, _isolated_collection_state, monkeypatch, tmp_path
    ):
        monkeypatch.setattr(main.database, "DB_DIR", tmp_path)
        monkeypatch.setattr(main.database, "DB_PATH", tmp_path / "cashpilot.db")
        monkeypatch.setattr(main, "_collection_has_run", False)
        await main.database.init_db()
        with ExitStack() as stack:
            for context in _common_patches([]):
                stack.enter_context(context)
            main.database.get_deployments.return_value = []
            if failed:
                main.database.get_deployments.side_effect = RuntimeError("collection failed")
            await main._run_collection()
        assert main._collection_has_run is True
        assert not await main.database.list_alerts()
        assert not await main.database.get_earnings_summary()

        main._collection_has_run = False
        await main._warm_collector_alerts()

        assert main._collection_has_run is True
        assert any(alert["platform"] == "collection" for alert in main._collector_alerts) is failed

    @pytest.mark.asyncio
    async def test_a_cancelled_collection_restores_an_unsuccessful_attempt(
        self, _isolated_collection_state, monkeypatch, tmp_path
    ):
        monkeypatch.setattr(main.database, "DB_DIR", tmp_path)
        monkeypatch.setattr(main.database, "DB_PATH", tmp_path / "cashpilot.db")
        await main.database.init_db()
        with (
            patch.object(main.database, "get_deployments", AsyncMock(side_effect=asyncio.CancelledError)),
            pytest.raises(asyncio.CancelledError),
        ):
            await main._run_collection()
        main._collection_has_run = False
        await main._warm_collector_alerts()
        assert main._collection_has_run is True
        assert any(alert["platform"] == "collection" for alert in main._collector_alerts)

    @pytest.mark.asyncio
    async def test_a_settings_write_cannot_invent_a_collection_attempt(
        self, _isolated_collection_state, monkeypatch, tmp_path
    ):
        monkeypatch.setattr(main.database, "DB_DIR", tmp_path)
        monkeypatch.setattr(main.database, "DB_PATH", tmp_path / "cashpilot.db")
        monkeypatch.setattr(main, "_collection_has_run", False)
        await main.database.init_db()
        await main.database.set_config("_last_collection_attempt", "2026-12-03 10:00:00")
        await main._warm_collector_alerts()
        assert main._collection_has_run is False


class TestRepeatedLockSkips:
    @pytest.mark.asyncio
    async def test_single_skip_is_info_repeated_skips_escalate_and_reset_on_success(
        self, _isolated_collection_state, caplog
    ):
        with caplog.at_level(logging.INFO, logger="app.main"):
            async with main._collection_lock:
                # 1st skip: routine INFO, no error metric, no bell alert.
                await main._run_collection()
                assert metrics._metrics["collection_lock_skips_total"]._value.get() == 1
                assert metrics._metrics["collection_errors_total"].labels(platform="collection")._value.get() == 0
                assert not any(a.get("platform") == "collection" for a in main._collector_alerts)
                assert not any(rec.levelno >= logging.WARNING for rec in caplog.records)

                # 2nd consecutive skip: escalates to ERROR + metric + bell alert.
                await main._run_collection()
                assert metrics._metrics["collection_lock_skips_total"]._value.get() == 2
                assert metrics._metrics["collection_errors_total"].labels(platform="collection")._value.get() == 1
                assert any(a.get("platform") == "collection" for a in main._collector_alerts)
                assert any(rec.levelno >= logging.ERROR for rec in caplog.records)

        # Normal run succeeds -> resets consecutive skip counter and clears bell alert.
        patches = _common_patches([_HealthyCollector()])
        with (
            patches[0],
            patches[1],
            patches[2],
            patches[3],
            patches[4],
            patches[5],
            patches[6],
            patches[7],
            patches[8],
            patches[9],
            patches[10],
            patches[11],
            patches[12],
            patches[13],
            patches[14],
            patches[15],
        ):
            await main._run_collection()

        assert main._collection_lock_skips == 0
        assert not any(a.get("platform") == "collection" for a in main._collector_alerts)

        # A single skip after recovery is routine INFO again (does not re-escalate immediately).
        caplog.clear()
        with caplog.at_level(logging.INFO, logger="app.main"):
            async with main._collection_lock:
                await main._run_collection()

        assert metrics._metrics["collection_lock_skips_total"]._value.get() == 3
        assert metrics._metrics["collection_errors_total"].labels(platform="collection")._value.get() == 1
        assert not any(a.get("platform") == "collection" for a in main._collector_alerts)
        assert not any(rec.levelno >= logging.WARNING for rec in caplog.records)
