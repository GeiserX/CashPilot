"""A login cleared while a collection runs stays cleared (F65 review).

The clear drops the service's collector and notice alerts from the bell and
the alerts table. A collection already running still held that service's
result: it stored the auth error again and published its own list over the
cleared bell, so "Fix credential" came back for a login that no longer exists.

Each test stops the run at one await, clears the login there through the real
route handler, and lets the run finish. The database is real.
"""

from __future__ import annotations

import asyncio
import os
from unittest.mock import AsyncMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402

from app import database, main  # noqa: E402
from app.collectors.base import EarningsResult  # noqa: E402

AUTH = EarningsResult(platform="honeygain", balance=0.0, error="401 Unauthorized")
AUTH.error_kind = "auth"
OTHER = EarningsResult(platform="earnapp", balance=0.0, error="401 Unauthorized")
OTHER.error_kind = "auth"


@pytest.fixture
def db(tmp_path):
    async def init():
        await database.init_db()
        await database.close_shared()

    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"),
        patch.object(database, "_fernet_key_is_ephemeral", False),
        patch.object(main, "_require_owner", lambda _request: None),
    ):
        asyncio.run(init())
        yield tmp_path


async def _clear(slug: str) -> None:
    # The owner check is patched in the db fixture, not here: two clears that
    # overlap would unwind their patches out of order and leak the stub.
    assert await main.api_clear_service_config(None, slug) == {"status": "cleared"}


async def _collect(results, *, during_collect=None, during_offline=None, upserts=None):
    async def collect_bounded(collector):
        if during_collect:
            await during_collect()
        return collector

    async def offline():
        if during_offline:
            await during_offline()
        return []

    pushed: list = []

    def spawn(coro):
        pushed.append(coro.cr_frame.f_locals.get("platform") if coro.cr_frame else None)
        coro.close()

    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": r.platform} for r in results])),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main.database, "upsert_earnings", upserts or AsyncMock(return_value=True)),
        patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
        patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
        patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
        patch.object(main, "_offline_worker_alerts", offline),
        patch.object(main, "_collect_bounded", collect_bounded),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[])),
        patch.object(main, "_recheck_claim_consent", AsyncMock()),
        patch.object(main, "_collector_alerts", []),
        patch("app.collectors.make_collectors", lambda deployments, config: list(results)),
        patch("app.collectors._close_stale", AsyncMock()),
        patch.object(main, "_spawn", spawn),
    ):
        await main._run_collection()
        bell = list(main._collector_alerts)
    stored = await database.get_alert_subjects("collector")
    await database.close_shared()
    return bell, stored, pushed


def _bell_platforms(bell):
    return {a.get("platform") for a in bell if a.get("kind") in ("collector", "notice")}


class TestAClearDuringACollection:
    def test_a_clear_at_the_offline_worker_read_is_not_undone(self, db):
        """The reviewer's interleaving: the auth error is stored, then the login is cleared, then the list publishes."""
        bell, stored, _ = asyncio.run(_collect([AUTH, OTHER], during_offline=lambda: _clear("honeygain")))
        assert "honeygain" not in _bell_platforms(bell)
        assert "honeygain" not in stored
        # Only the cleared service: another login's failure is still reported.
        assert "earnapp" in _bell_platforms(bell)
        assert "earnapp" in stored

    def test_a_clear_while_the_collector_runs_stores_and_pushes_nothing(self, db):
        cleared = {"done": False}

        async def clear_once():
            if not cleared["done"]:
                cleared["done"] = True
                await _clear("honeygain")

        bell, stored, pushed = asyncio.run(_collect([AUTH], during_collect=clear_once))
        assert "honeygain" not in _bell_platforms(bell)
        assert "honeygain" not in stored
        assert pushed == []

    def test_a_clear_landing_while_the_alert_is_stored_does_not_leave_the_row(self, db):
        real = database.record_alert
        recorded_ids: list[int | None] = []

        async def clear_then_record(kind, subject, *args, **kwargs):
            if subject == "honeygain":
                await _clear("honeygain")
            alert_id = await real(kind, subject, *args, **kwargs)
            if subject == "honeygain":
                recorded_ids.append(alert_id)
            return alert_id

        with patch.object(database, "record_alert", clear_then_record):
            bell, stored, pushed = asyncio.run(_collect([AUTH]))
        assert recorded_ids and all(alert_id is not None for alert_id in recorded_ids)
        assert "honeygain" not in _bell_platforms(bell)
        assert "honeygain" not in stored
        assert pushed == []

    def test_a_reading_taken_with_a_login_cleared_meanwhile_is_not_stored(self, db):
        upserts = AsyncMock(return_value=True)
        ok = EarningsResult(platform="honeygain", balance=3.0)
        asyncio.run(_collect([ok], during_collect=lambda: _clear("honeygain"), upserts=upserts))
        upserts.assert_not_awaited()

    def test_without_a_clear_the_error_is_stored_and_shown(self, db):
        """Negative control: the guard must not hide a real failure."""
        bell, stored, _ = asyncio.run(_collect([AUTH]))
        assert "honeygain" in _bell_platforms(bell)
        assert "honeygain" in stored


# ---------------------------------------------------------------------------
# The clear counter belongs to the configuration the run actually read
# ---------------------------------------------------------------------------

OLD_LOGIN = {"honeygain_email": "old@example.com", "honeygain_password": "-".join(("old", "pass"))}
NEW_LOGIN = {"honeygain_email": "new@example.com", "honeygain_password": "-".join(("new", "pass"))}


async def _save_login(login: dict[str, str]) -> None:
    with patch.object(main, "_recheck_claim_consent", AsyncMock()):
        await main.api_set_config(None, main.ConfigUpdate(data=login), _auth={})


async def _collect_from_db(*, before_read=None, during_read=None, during_collect=None):
    """One run over the real deployments and config; the collector answers 3.00 for any login it is given.

    Returns the configs make_collectors was handed, the platforms stored and
    whether the run was recorded as a success.
    """
    seen: list[dict] = []
    upserts = AsyncMock(return_value=True)
    real_attempt = database.record_collection_attempt
    real_config = database.get_config

    async def attempt(succeeded):
        if not succeeded and before_read:
            await before_read()
        await real_attempt(succeeded)

    reads = {"n": 0}

    async def get_config(*args, **kwargs):
        value = await real_config(*args, **kwargs)
        reads["n"] += 1
        if reads["n"] == 1 and during_read:
            await during_read()
        return value

    def make(deployments, config):
        seen.append(dict(config))
        if {d["slug"] for d in deployments} >= {"honeygain"} and config.get("honeygain_email"):
            return [EarningsResult(platform="honeygain", balance=3.0)]
        return []

    async def collect_bounded(collector):
        if during_collect:
            await during_collect()
        return collector

    with (
        patch.object(main.database, "record_collection_attempt", attempt),
        patch.object(main.database, "get_config", get_config),
        patch.object(main.database, "upsert_earnings", upserts),
        patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
        patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
        patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
        patch.object(main, "_offline_worker_alerts", AsyncMock(return_value=[])),
        patch.object(main, "_collect_bounded", collect_bounded),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[])),
        patch.object(main, "_recheck_claim_consent", AsyncMock()),
        patch.object(main, "_collector_alerts", []),
        patch("app.collectors.make_collectors", make),
        patch("app.collectors._close_stale", AsyncMock()),
        patch.object(main, "_spawn", lambda coro: coro.close()),
    ):
        await main._run_collection()
        bell = list(main._collector_alerts)
    stored = {c.args[0] if c.args else c.kwargs.get("platform") for c in upserts.await_args_list}
    succeeded = await database.last_collection_attempt()
    await database.close_shared()
    return seen, stored, succeeded, bell


class TestTheCounterFollowsTheConfigRead:
    def test_a_login_saved_after_a_clear_and_before_the_read_is_collected(self, db):
        """Re-check repro (F65 round 2): pause at the attempt write, clear, save another login, resume."""

        async def setup():
            await _save_login(OLD_LOGIN)
            assert (await database.get_deployment("honeygain"))["status"] == "external"
            await database.close_shared()

        asyncio.run(setup())

        async def clear_then_save_another():
            await _clear("honeygain")
            await _save_login(NEW_LOGIN)

        seen, stored, succeeded, bell = asyncio.run(_collect_from_db(before_read=clear_then_save_another))
        assert seen[-1].get("honeygain_email") == "new@example.com"
        assert stored == {"honeygain"}
        assert succeeded is True
        assert not [a for a in bell if "Collection run failed" in (a.get("message") or "")]

    def test_a_clear_during_the_read_waits_for_it_and_drops_the_result(self, db):
        async def setup():
            await _save_login(OLD_LOGIN)
            await database.close_shared()

        asyncio.run(setup())

        async def go():
            clearing: list[asyncio.Task] = []

            async def start_clear():
                clearing.append(asyncio.create_task(_clear("honeygain")))
                await asyncio.sleep(0)

            result = await _collect_from_db(during_read=start_clear)
            await clearing[0]
            return result

        seen, stored, _, _ = asyncio.run(go())
        # The clear waits for the read, so the run read the old login whole; the
        # clear then lands before the result is judged, which drops it.
        assert seen[-1].get("honeygain_email") == "old@example.com"
        assert stored == set()

    def test_a_clear_still_running_is_waited_for(self, db):
        async def setup():
            await _save_login(OLD_LOGIN)
            await database.close_shared()

        asyncio.run(setup())
        real_delete = database.delete_config_keys

        async def go():
            gate = asyncio.Event()

            async def slow_delete(keys):
                await gate.wait()
                await real_delete(keys)

            with patch.object(database, "delete_config_keys", slow_delete):
                clearing = asyncio.create_task(_clear("honeygain"))
                await asyncio.sleep(0)
                running = asyncio.create_task(_collect_from_db())
                await asyncio.sleep(0.2)
                gate.set()
                await clearing
                return await running

        seen, stored, _, _ = asyncio.run(go())
        assert not seen[-1].get("honeygain_email")
        assert stored == set()


# ---------------------------------------------------------------------------
# Overlapping and back-to-back clears (F65 round 3)
# ---------------------------------------------------------------------------


def _with_old_login():
    async def setup():
        await _save_login(OLD_LOGIN)
        await database.close_shared()

    asyncio.run(setup())


async def _settle(rounds: int = 50) -> None:
    for _ in range(rounds):
        await asyncio.sleep(0)


class TestOverlappingClears:
    def test_two_clears_then_a_new_login_store_what_the_config_ends_with(self, db):
        """Re-check repro 1a: two clears held in their alert cleanup, a new login saved, both clears end mid-run."""
        _with_old_login()
        real_clear = database.clear_alerts
        real_deployments = database.get_deployments

        async def go():
            gate = asyncio.Event()
            reached = asyncio.Event()
            read_acquired = asyncio.Event()
            allow_read = asyncio.Event()
            holding_first = {"on": True}
            gated_read = {"done": False}

            async def held(kind=None, subject=None):
                if subject == "honeygain" and holding_first["on"]:
                    holding_first["on"] = False
                    reached.set()
                    await gate.wait()
                await real_clear(kind, subject)

            async def gated_get_deployments(*args, **kwargs):
                if not gated_read["done"]:
                    gated_read["done"] = True
                    read_acquired.set()
                    await allow_read.wait()
                return await real_deployments(*args, **kwargs)

            with (
                patch.object(database, "clear_alerts", held),
                patch.object(database, "get_deployments", gated_get_deployments),
            ):
                first = asyncio.create_task(_clear("honeygain"))
                await reached.wait()
                second = asyncio.create_task(_clear("honeygain"))
                await _settle()
                running = asyncio.create_task(_collect_from_db())
                await _settle()
                # Collection's config read must wait behind both clears.
                assert not read_acquired.is_set()
                gate.set()
                await asyncio.gather(first, second)
                await read_acquired.wait()
                # Save NEW_LOGIN after the final delete and before releasing the read.
                await _save_login(NEW_LOGIN)
                allow_read.set()
                result = await running
            login = (await database.get_config() or {}).get("honeygain_email")
            await database.close_shared()
            return result, login

        (seen, stored, succeeded, _), login = asyncio.run(go())
        assert login == "new@example.com"
        assert seen and seen[-1].get("honeygain_email") == "new@example.com"
        assert stored == {"honeygain"}
        assert succeeded is True

    def test_two_clears_held_before_their_deletes_store_no_old_reading(self, db):
        """Re-check repro 1b: both clears start during the read and hold before deleting; the run ends first."""
        _with_old_login()
        real_delete = database.delete_config_keys

        async def go():
            gate = asyncio.Event()
            tasks: list[asyncio.Task] = []

            async def held(keys):
                await gate.wait()
                await real_delete(keys)

            async def two():
                tasks.extend(asyncio.create_task(_clear("honeygain")) for _ in range(2))
                await asyncio.sleep(0)

            with patch.object(database, "delete_config_keys", held):
                try:
                    result = await _collect_from_db(during_read=two)
                    pending = sum(not t.done() for t in tasks)
                finally:
                    gate.set()
                    await asyncio.gather(*tasks)
            return result, pending

        (_, stored, _, _), pending = asyncio.run(go())
        assert pending == 2, "the run must end while both clears still hold"
        assert stored == set()


class TestBackToBackClears:
    def test_clears_of_another_service_do_not_starve_the_collection(self, db):
        """Re-check repro 2: 30 sequential Bitping clears, each delete 25 ms, against a 0.5 s deadline."""
        _with_old_login()
        real_delete = database.delete_config_keys

        async def go():
            started = asyncio.Event()

            async def slow(keys):
                started.set()
                await asyncio.sleep(0.025)
                await real_delete(keys)

            async def chain():
                for _ in range(30):
                    await _clear("bitping")

            with patch.object(database, "delete_config_keys", slow), patch.object(main, "COLLECTION_TIMEOUT_SEC", 0.5):
                task = asyncio.create_task(chain())
                await started.wait()
                with patch.object(database, "close_shared", AsyncMock()):
                    result = await _collect_from_db()
                await task
            await database.close_shared()
            return result

        seen, stored, succeeded, bell = asyncio.run(go())
        assert seen, "the collector factory was never reached"
        assert stored == {"honeygain"}
        assert succeeded is True
        assert not any("timed out" in (a.get("error") or "") for a in bell)


class TestAFailedClearLetsTheReadThrough:
    @pytest.mark.parametrize("how", ["raise", "cancel"])
    @pytest.mark.parametrize(
        ("name", "nth"),
        [
            ("delete_config_keys", 1),
            ("get_deployment", 1),
            ("remove_deployment", 1),
            ("clear_alerts", 1),
            ("clear_alerts", 2),
        ],
    )
    def test_a_clear_that_fails_at_any_await_does_not_block_the_next_read(self, db, name, nth, how):
        _with_old_login()
        real = getattr(database, name)

        async def go():
            inside = asyncio.Event()
            calls = {"n": 0}

            async def broken(*args, **kwargs):
                calls["n"] += 1
                if calls["n"] != nth:
                    return await real(*args, **kwargs)
                inside.set()
                if how == "raise":
                    raise RuntimeError("disk full")
                await asyncio.Event().wait()

            with patch.object(database, name, broken):
                clearing = asyncio.create_task(_clear("honeygain"))
                await inside.wait()
                if how == "cancel":
                    clearing.cancel()
                with pytest.raises((RuntimeError, asyncio.CancelledError)):
                    await clearing
            assert not main._login_clear_lock.locked()
            result = await asyncio.wait_for(_collect_from_db(), 5)
            login = (await database.get_config() or {}).get("honeygain_email")
            await database.close_shared()
            return result, login

        (seen, stored, succeeded, _), login = asyncio.run(go())
        # Every step runs in one transaction, so a clear stopped at any await
        # rolls back and leaves the login intact for retry.
        assert login == "old@example.com"
        assert seen[-1].get("honeygain_email") == login
        assert stored == {"honeygain"}
        assert succeeded is True
