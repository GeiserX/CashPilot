"""The overdue-payout warning (CashPilot-ftrt) and the readings it rests on.

Every test that ends in "no warning" names one way the recorded inputs could
accuse a service that paid. Each must stay a "no".
"""

from __future__ import annotations

import asyncio
import copy
import os
from datetime import UTC, datetime, timedelta
from unittest.mock import AsyncMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import aiosqlite
import pytest

from app import catalog, database, payout_findings, payout_receipts
from app.collectors.ocean import OceanCollector

# A BIP-173 example address, not anyone's wallet.
ADDR = "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq"
OTHER = "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"
MIN = 0.01048576


@pytest.fixture(autouse=True)
def fresh_receipts(monkeypatch):
    """The last-moment re-read of the address, past the cache. By default it
    confirms nothing arrived; a test may make it say otherwise."""
    reread = AsyncMock(return_value={"state": payout_receipts.KNOWN, "arrived": False})
    monkeypatch.setattr(payout_findings.payout_receipts, "receipts", reread)
    return reread


@pytest.fixture
def db(tmp_path):
    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"),
    ):
        asyncio.run(database.init_db())
        yield tmp_path


def _today():
    return datetime.now(UTC).date()


def _day(back: int) -> str:
    return (_today() - timedelta(days=back)).isoformat()


async def _row(platform: str, date: str) -> dict:
    conn = await database._get_db()
    try:
        cur = await conn.execute(
            "SELECT balance, payout_address, daily_low FROM earnings WHERE platform = ? AND date = ?",
            (platform, date),
        )
        row = await cur.fetchone()
        return dict(row) if row else {}
    finally:
        await conn.close()


async def _seed(days: int, *, address=ADDR, start=MIN + 0.001, step=0.0005, skip=(), below=(), newest=0, **kw):
    """One reading a day for ``days`` days ending ``newest`` days ago, rising."""
    for i in range(days):
        back = newest + days - 1 - i
        if back in skip:
            continue
        balance = MIN / 2 if back in below else start + step * i
        await database.upsert_earnings("ocean", balance, "BTC", date=_day(back), payout_address=address, **kw)


ENTRY = {"slug": "ocean", "model": "external", "chain": "bitcoin", "address": ADDR}


def _receipts(arrived=False, address=ADDR, state=payout_receipts.KNOWN):
    return {"ocean": {"state": state, "arrived": arrived, "address": address}}


def _judge(entries=(ENTRY,), receipts=None):
    return asyncio.run(payout_findings.for_entries(list(entries), _receipts() if receipts is None else receipts))


class TestTheReadings:
    def test_the_day_keeps_its_lowest_reading_beside_the_last(self, db):
        async def go():
            for balance in (0.005, 0.02, 0.02, 0.03):
                await database.upsert_earnings("ocean", balance, "BTC", date=_day(0), payout_address=ADDR)
            return await _row("ocean", _day(0))

        row = asyncio.run(go())
        assert row["balance"] == 0.03 and row["daily_low"] == 0.005

    def test_a_drop_during_the_day_makes_its_low_unknown(self, db):
        async def go():
            for balance in (0.02, 0.005, 0.03):
                await database.upsert_earnings("ocean", balance, "BTC", date=_day(0), payout_address=ADDR)
            return await _row("ocean", _day(0))

        row = asyncio.run(go())
        assert row["balance"] == 0.03 and row["daily_low"] is None

    def test_a_row_from_before_the_column_keeps_an_unknown_low(self, db):
        """Its earlier readings are gone, so its low is unknown, not the next reading."""

        async def go():
            conn = await database._get_db()
            await conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date) VALUES ('ocean', 0.001, 'BTC', ?)", (_day(0),)
            )
            await conn.commit()
            await conn.close()
            await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(0), payout_address=ADDR)
            return await _row("ocean", _day(0))

        row = asyncio.run(go())
        assert row["balance"] == 0.02 and row["daily_low"] is None

    def test_a_day_read_for_two_addresses_binds_to_neither(self, db):
        async def go():
            # A known rate, so no other reason lets the second write through.
            kw = {"date": _day(0), "fx_rate_usd": 90000.0}
            await database.upsert_earnings("ocean", 0.02, "BTC", payout_address=ADDR, **kw)
            # The same balance: the address change alone must still unbind the day.
            await database.upsert_earnings("ocean", 0.02, "BTC", payout_address=OTHER, **kw)
            first = await _row("ocean", _day(0))
            await database.upsert_earnings("ocean", 0.03, "BTC", payout_address=ADDR, **kw)
            return first, await _row("ocean", _day(0))

        first, later = asyncio.run(go())
        assert first["payout_address"] == "" and later["payout_address"] == ""

    def test_a_reading_without_an_address_stays_unbound(self, db):
        async def go():
            await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(0))
            return await _row("ocean", _day(0))

        assert asyncio.run(go())["payout_address"] is None

    def test_an_older_database_gains_both_columns_empty(self, tmp_path):
        path = tmp_path / "cashpilot.db"

        async def go():
            async with aiosqlite.connect(path) as conn:
                await conn.execute(
                    "CREATE TABLE earnings (id INTEGER PRIMARY KEY AUTOINCREMENT, platform TEXT NOT NULL, "
                    "balance REAL NOT NULL, currency TEXT NOT NULL DEFAULT 'USD', date TEXT NOT NULL, "
                    "created_at TEXT NOT NULL DEFAULT (datetime('now')))"
                )
                await conn.execute("INSERT INTO earnings (platform, balance, date) VALUES ('ocean', 1, '2026-01-01')")
                await conn.commit()
            with patch.object(database, "DB_DIR", tmp_path), patch.object(database, "DB_PATH", path):
                await database.init_db()
            async with aiosqlite.connect(path) as conn:
                cur = await conn.execute("SELECT payout_address, daily_low FROM earnings")
                return await cur.fetchall()

        assert asyncio.run(go()) == [(None, None)]

    def test_an_older_build_run_since_clears_the_evidence(self, tmp_path):
        """An older build lowers balances without their lows, and says so in user_version."""
        path = tmp_path / "cashpilot.db"

        async def go():
            with patch.object(database, "DB_DIR", tmp_path), patch.object(database, "DB_PATH", path):
                await database.init_db()
                await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(0), payout_address=ADDR)
                async with aiosqlite.connect(path) as conn:
                    await conn.execute(f"PRAGMA user_version = {database.PAYOUT_EVIDENCE_SINCE - 1}")
                    await conn.commit()
                await database.init_db()
            async with aiosqlite.connect(path) as conn:
                cur = await conn.execute("SELECT balance, payout_address, daily_low FROM earnings")
                return await cur.fetchall()

        assert asyncio.run(go()) == [(0.02, None, None)]

    def test_a_restart_of_the_same_build_keeps_the_evidence(self, tmp_path):
        path = tmp_path / "cashpilot.db"

        async def go():
            with patch.object(database, "DB_DIR", tmp_path), patch.object(database, "DB_PATH", path):
                await database.init_db()
                await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(0), payout_address=ADDR)
                await database.init_db()
                return await _row("ocean", _day(0))

        assert asyncio.run(go()) == {"balance": 0.02, "payout_address": ADDR, "daily_low": 0.02}

    def test_the_reader_keeps_only_this_servers_bound_days(self, db):
        async def go():
            await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(3), payout_address=ADDR)
            await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(2), payout_address=OTHER)
            await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(1))
            await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(0), payout_address=ADDR, source="w-1")
            return await database.get_server_daily_lows("ocean")

        rows = asyncio.run(go())
        assert [(r["date"], r["payout_address"]) for r in rows] == [(_day(3), ADDR), (_day(2), OTHER), (_day(1), None)]

    def test_a_day_read_in_two_units_binds_to_no_address(self, db):
        """Its low may be in the other unit than its balance."""

        async def go():
            kw = {"date": _day(0), "fx_rate_usd": 1.0, "payout_address": ADDR}
            await database.upsert_earnings("ocean", 0.011, "USD", **kw)
            await database.upsert_earnings("ocean", 0.011, "BTC", **kw)
            return await _row("ocean", _day(0))

        assert asyncio.run(go())["payout_address"] == ""

    def test_a_new_unit_does_not_keep_the_old_units_rate(self, db):
        """10 XMR priced at a DOGE rate would be a wrong value, not a missing one."""

        async def go():
            await database.upsert_earnings("ocean", 10, "DOGE", date=_day(0), fx_rate_usd=0.15)
            await database.upsert_earnings("ocean", 10, "XMR", date=_day(0))
            await database.upsert_earnings("ocean", 3, "DOGE", date=_day(1), fx_rate_usd=0.15)
            await database.upsert_earnings_many(
                [{"platform": "ocean", "balance": 3, "currency": "XMR", "date": _day(1), "source": "server"}]
            )
            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT date, currency, fx_rate_usd FROM earnings ORDER BY date")
                return [tuple(r) for r in await cur.fetchall()]
            finally:
                await conn.close()

        assert asyncio.run(go()) == [(_day(1), "XMR", None), (_day(0), "XMR", None)]

    def test_the_same_unit_keeps_its_rate_when_a_lookup_fails(self, db):
        async def go():
            await database.upsert_earnings("ocean", 10, "BTC", date=_day(0), fx_rate_usd=90000.0)
            await database.upsert_earnings("ocean", 11, "BTC", date=_day(0))
            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT fx_rate_usd FROM earnings")
                return (await cur.fetchone())[0]
            finally:
                await conn.close()

        assert asyncio.run(go()) == 90000.0

    def test_an_imported_balance_clears_the_days_evidence(self, db):
        async def go():
            await database.upsert_earnings("ocean", 0.012, "BTC", date=_day(0), payout_address=ADDR)
            await database.upsert_earnings_many(
                [{"platform": "ocean", "balance": 0.001, "currency": "BTC", "date": _day(0), "source": "server"}]
            )
            return await _row("ocean", _day(0))

        row = asyncio.run(go())
        assert row["balance"] == 0.001 and row["payout_address"] == "" and row["daily_low"] is None


class TestTheWarning:
    def test_a_fixed_minimum_held_for_a_week_with_nothing_arrived_is_overdue(self, db):
        asyncio.run(_seed(8))
        out = _judge()
        assert out == {"ocean": {"address": ADDR, "held_days": 7, "minimum": str(MIN), "currency": "BTC"}}

    def test_a_flat_balance_above_the_minimum_is_not_overdue(self, db):
        """No growth: the pool may have found no block, so it had no chance to pay."""
        asyncio.run(_seed(10, step=0))
        assert _judge() == {}

    def test_an_older_rise_does_not_qualify_a_flat_run(self, db):
        async def go():
            await database.upsert_earnings("ocean", 0.01, "BTC", date=_day(9), payout_address=ADDR)
            await _seed(9, start=MIN + 0.001, step=0)

        asyncio.run(go())
        assert _judge() == {}

    def test_a_balance_exactly_on_the_minimum_is_not_past_it(self, db):
        asyncio.run(_seed(10, start=MIN, step=0.0))
        assert _judge() == {}

    def test_a_newer_day_for_another_address_ends_the_run(self, db):
        """Today saw another address and then a zero: yesterday's run is over."""

        async def go():
            await _seed(9, newest=1)
            await database.upsert_earnings("ocean", 0.02, "BTC", date=_day(0), payout_address=OTHER)
            await database.upsert_earnings("ocean", 0.0, "BTC", date=_day(0), payout_address=ADDR)

        asyncio.run(go())
        assert _judge() == {}

    def test_a_payout_seen_on_the_last_re_read_removes_the_warning(self, db, fresh_receipts):
        """The cached answer said nothing; a payout arrived since."""
        asyncio.run(_seed(8))
        fresh_receipts.return_value = {"state": payout_receipts.KNOWN, "arrived": True}
        assert _judge() == {}
        assert fresh_receipts.await_args.kwargs == {"fresh": True}

    def test_the_re_read_replaces_the_rows_receipt(self, db, fresh_receipts):
        """The row must not say "nothing arrived" beside a payout the re-read saw."""
        asyncio.run(_seed(8))
        # receipts() answers without the address; the row needs it beside the answer.
        fresh_receipts.return_value = {"state": payout_receipts.KNOWN, "arrived": True}
        receipts = _receipts()
        assert _judge(receipts=receipts) == {}
        assert receipts["ocean"] == {"state": payout_receipts.KNOWN, "arrived": True, "address": ADDR}

    def test_readings_that_change_during_the_re_read_drop_the_warning(self, db, fresh_receipts):
        """A collection wrote a zero while the explorer answered: the run is gone."""
        asyncio.run(_seed(8))

        async def reread(*args, **kwargs):
            await database.upsert_earnings("ocean", 0.0, "BTC", date=_day(0), payout_address=ADDR)
            return {"state": payout_receipts.KNOWN, "arrived": False}

        fresh_receipts.side_effect = reread
        assert _judge() == {}

    def test_a_drop_inside_the_run_starts_the_week_again(self, db):
        """Money left at the drop; the week counts from there, and is not hidden by it."""

        async def go():
            await database.upsert_earnings("ocean", 0.03, "BTC", date=_day(8), payout_address=ADDR)
            await _seed(8, start=0.012, step=0.001)

        asyncio.run(go())
        assert _judge()["ocean"]["held_days"] == 7

    @pytest.mark.parametrize("last, warns", [(0.02, False), (0.03, True)])
    def test_growth_on_the_newest_day_counts(self, db, last, warns):
        async def go():
            await _seed(8, start=0.02, step=0)
            await database.upsert_earnings("ocean", last, "BTC", date=_day(0), payout_address=ADDR)

        asyncio.run(go())
        assert ("ocean" in _judge()) is warns

    def test_a_drop_during_the_day_starts_the_week_again(self, db):
        """0.019, 0.030, 0.020 today: money left after 0.030, though the low hides it."""

        async def go():
            await _seed(8, start=0.012, step=0.001)
            for balance in (0.030, 0.020):
                await database.upsert_earnings("ocean", balance, "BTC", date=_day(0), payout_address=ADDR)

        asyncio.run(go())
        assert _judge() == {}

    def test_a_drop_overnight_starts_the_week_again(self, db):
        """Yesterday ended at 0.030; today's readings start lower: money left in between."""

        async def go():
            await _seed(8, newest=1)
            await database.upsert_earnings("ocean", 0.030, "BTC", date=_day(1), payout_address=ADDR)
            await database.upsert_earnings("ocean", 0.020, "BTC", date=_day(0), payout_address=ADDR)

        asyncio.run(go())
        assert _judge() == {}

    def test_an_older_higher_reading_does_not_hide_a_newer_run(self, db):
        async def go():
            await database.upsert_earnings("ocean", 0.5, "BTC", date=_day(12), payout_address=ADDR)
            await _seed(8)

        asyncio.run(go())
        assert list(_judge()) == ["ocean"]

    def test_a_day_an_older_version_rewrote_ends_the_run(self, db):
        """After a downgrade, the old writer lowered a day's balance but not its low."""

        async def go():
            await _seed(8)
            conn = await database._get_db()
            try:
                await conn.execute("UPDATE earnings SET balance = 0.0 WHERE date = ?", (_day(0),))
                await conn.commit()
            finally:
                await conn.close()

        asyncio.run(go())
        assert _judge() == {}

    def test_a_re_read_that_cannot_tell_removes_the_warning(self, db, fresh_receipts):
        asyncio.run(_seed(8))
        fresh_receipts.return_value = {"state": "unreachable", "arrived": None}
        receipts = _receipts()
        assert _judge(receipts=receipts) == {}
        # A failure is not newer knowledge: the cached answer stays on the row.
        assert receipts == _receipts()

    def test_six_days_is_not_yet_a_week(self, db):
        asyncio.run(_seed(7))
        assert _judge() == {}

    def test_a_day_below_the_minimum_restarts_the_count(self, db):
        """The balance dropped: a payout went out, or it never got there."""
        asyncio.run(_seed(12, below={4}))
        assert _judge() == {}

    def test_a_day_nobody_read_restarts_the_count(self, db):
        """The balance may have dropped and refilled that day."""
        asyncio.run(_seed(12, skip={4}))
        assert _judge() == {}

    def test_a_payout_and_refill_between_two_readings_restarts_the_count(self, db):
        async def go():
            await _seed(12)
            # Read low once on day 4, then refilled before the day's last reading.
            await database.upsert_earnings("ocean", MIN / 4, "BTC", date=_day(4), payout_address=ADDR)
            await database.upsert_earnings("ocean", MIN * 3, "BTC", date=_day(4), payout_address=ADDR)

        asyncio.run(go())
        assert _judge() == {}

    def test_days_read_for_another_address_do_not_count(self, db):
        """The user changed address: the old one's history says nothing here."""
        asyncio.run(_seed(10, address=OTHER))
        assert _judge() == {}

    def test_days_with_no_recorded_address_do_not_count(self, db):
        asyncio.run(_seed(10, address=None))
        assert _judge() == {}

    def test_a_history_that_stopped_two_days_ago_is_not_now(self, db):
        asyncio.run(_seed(10, newest=2))
        assert _judge() == {}

    def test_yesterday_still_counts_as_now(self, db):
        asyncio.run(_seed(9, newest=1))
        assert "ocean" in _judge()

    def test_a_clients_pushed_history_does_not_count(self, db):
        asyncio.run(_seed(10, source="w-1"))
        assert _judge() == {}

    @pytest.mark.parametrize(
        "receipts",
        [
            _receipts(arrived=True),
            _receipts(arrived=None, state="unreachable"),
            _receipts(state="no_key", arrived=None),
            _receipts(address=OTHER),
            {},
        ],
        ids=["something-arrived", "could-not-tell", "no-key", "receipt-for-another-address", "no-receipt"],
    )
    def test_only_a_confirmed_nothing_at_this_address_can_warn(self, db, receipts):
        asyncio.run(_seed(10))
        assert _judge(receipts=receipts) == {}

    def test_a_minimum_the_user_chose_never_warns(self, db, monkeypatch):
        """A pool's catalog minimum is often the lowest of a choice."""
        asyncio.run(_seed(10))
        service = copy.deepcopy(catalog.get_service("ocean"))
        del service["cashout"]["min_fixed"]
        monkeypatch.setattr(payout_findings.catalog, "get_service", lambda slug: service)
        assert _judge() == {}

    def test_a_sum_of_nodes_never_warns(self, db, monkeypatch):
        """A per-node minimum says nothing about a sum of several nodes."""
        asyncio.run(_seed(10))
        service = copy.deepcopy(catalog.get_service("ocean"))
        service["collector"]["per_node_earnings"] = True
        monkeypatch.setattr(payout_findings.catalog, "get_service", lambda slug: service)
        assert _judge() == {}

    def test_a_balance_in_another_unit_never_warns(self, db):
        async def go():
            for back in range(10):
                await database.upsert_earnings(
                    "ocean", MIN * 2 + back * 0.0001, "USD", date=_day(9 - back), payout_address=ADDR
                )

        asyncio.run(go())
        assert _judge() == {}

    def test_an_address_typed_in_capitals_is_the_same_address(self, db):
        """Bech32 ignores case; OCEAN stores it in lower case."""
        asyncio.run(_seed(8))
        upper = {**ENTRY, "address": ADDR.upper()}
        out = _judge(entries=[upper], receipts=_receipts(address=ADDR.upper()))
        assert out["ocean"]["address"] == ADDR.upper()

    def test_a_failing_row_loses_only_its_own_warning(self, db, monkeypatch):
        asyncio.run(_seed(8))
        broken = {**ENTRY, "slug": "broken"}
        receipts = {**_receipts(), "broken": _receipts()["ocean"]}
        ocean = catalog.get_service("ocean")
        monkeypatch.setattr(payout_findings.catalog, "get_service", lambda slug: ocean)
        real = database.get_server_daily_lows
        asked = []

        async def flaky(platform, days=90):
            asked.append(platform)
            if platform == "broken":
                raise RuntimeError("disk")
            return await real(platform, days)

        with patch.object(payout_findings.database, "get_server_daily_lows", flaky):
            out = _judge(entries=[broken, ENTRY], receipts=receipts)
        # "ocean" twice: once to judge, once to check nothing moved during the re-read.
        assert asked == ["broken", "ocean", "ocean"] and list(out) == ["ocean"]


class TestTheCatalogFlag:
    def _errors(self, cashout):
        data = copy.deepcopy(catalog.get_service("ocean"))
        data["cashout"] = cashout
        return [e for e in catalog._validate(data, catalog.Path("ocean.yml")) if "min_fixed" in e]

    def test_ocean_declares_a_fixed_minimum(self):
        assert catalog.get_service("ocean")["cashout"]["min_fixed"] is True

    @pytest.mark.parametrize(
        "cashout",
        [
            {"method": "auto", "min_amount": 1, "currency": "BTC", "min_fixed": "yes"},
            {"method": "redirect", "min_amount": 1, "currency": "BTC", "min_fixed": True},
            {"method": "auto", "currency": "BTC", "min_fixed": True},
            {"method": "auto", "min_amount": 0, "currency": "BTC", "min_fixed": True},
            {"method": "auto", "min_amount": 1, "min_fixed": True},
            {"method": "auto", "min_amount": float("nan"), "currency": "BTC", "min_fixed": True},
            {"method": "auto", "min_amount": float("inf"), "currency": "BTC", "min_fixed": True},
        ],
        ids=["not-a-boolean", "not-automatic", "no-minimum", "zero-minimum", "no-currency", "nan", "infinite"],
    )
    def test_a_flag_that_could_mislead_is_refused(self, cashout):
        assert self._errors(cashout)

    def test_a_minimum_too_large_for_a_float_is_refused_not_crashed(self):
        """Other code reads the minimum as a float; one it cannot hold is refused."""
        assert self._errors({"method": "auto", "min_amount": 10**400, "currency": "BTC", "min_fixed": True})

    def test_a_sound_flag_passes(self):
        assert not self._errors({"method": "auto", "min_amount": 1, "currency": "BTC", "min_fixed": True})


def test_ocean_readings_carry_the_address_they_were_read_for():
    import httpx

    body = {"result": {"unpaid": "0.02", "lastest_share_ts": "0"}}
    collector = OceanCollector(ADDR.upper())
    collector._client = httpx.AsyncClient(transport=httpx.MockTransport(lambda r: httpx.Response(200, json=body)))

    async def go():
        try:
            return await collector.collect()
        finally:
            await collector.close()

    assert asyncio.run(go()).payout_address == ADDR


def test_a_collection_stores_the_address_the_reading_was_for():
    from app import main
    from app.collectors.base import EarningsResult

    result = EarningsResult(
        platform="ocean", balance=0.02, currency="BTC", payout_address=ADDR, observed_on="2026-11-30"
    )
    write = AsyncMock()
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "ocean"}])),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main.database, "upsert_earnings", write),
        patch.object(main.database, "record_alert", AsyncMock(return_value=False)),
        patch.object(main.database, "clear_alerts", AsyncMock()),
        patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
        patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
        patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
        patch.object(main, "_collect_bounded", AsyncMock(return_value=result)),
        patch.object(main, "_collector_alerts", []),
        patch("app.collectors.make_collectors", lambda deployments, config: [object()]),
        patch("app.collectors._close_stale", AsyncMock()),
        patch.object(main, "_spawn", lambda coro: coro.close()),
    ):
        asyncio.run(main._run_collection())
    assert write.await_args.kwargs["payout_address"] == ADDR
    # Stored under the day the provider answered, not the day it was written.
    assert write.await_args.kwargs["date"] == "2026-11-30"


def test_a_reading_is_stamped_with_the_day_the_provider_answered():
    from app import main
    from app.collectors.base import EarningsResult

    class _Collector:
        platform = "ocean"

        async def collect(self):
            return EarningsResult(platform="ocean", balance=0.02, currency="BTC")

    result = asyncio.run(main._collect_bounded(_Collector()))
    assert result.observed_on == datetime.now(UTC).strftime("%Y-%m-%d")


def test_the_endpoint_sends_findings_beside_the_receipts():
    from fastapi.testclient import TestClient

    from app.main import app

    entries = [ENTRY]
    answer = _receipts()
    found = {"ocean": {"address": ADDR, "held_days": 7, "minimum": str(MIN), "currency": "BTC"}}
    judge = AsyncMock(return_value=found)
    with (
        patch("app.main.auth.get_current_user", return_value={"u": "o", "r": "owner"}),
        patch("app.main.payout_registry.registry", AsyncMock(return_value={"entries": entries, "summary": {}})),
        patch("app.main.payout_receipts.for_entries", AsyncMock(return_value=answer)),
        patch("app.main.payout_findings.for_entries", judge),
    ):
        resp = TestClient(app, raise_server_exceptions=False).get("/api/payout-receipts")
    assert resp.json() == {"receipts": answer, "findings": found}
    assert judge.await_args.args == (entries, answer)


def test_the_endpoint_sends_the_re_read_receipts():
    """A re-read made for a warning is newer than the first answer: it is the one sent."""
    from fastapi.testclient import TestClient

    from app.main import app

    newer = {"state": payout_receipts.KNOWN, "arrived": True, "address": ADDR}

    async def judge(entries, receipts):
        receipts["ocean"] = newer
        return {}

    with (
        patch("app.main.auth.get_current_user", return_value={"u": "o", "r": "owner"}),
        patch("app.main.payout_registry.registry", AsyncMock(return_value={"entries": [ENTRY], "summary": {}})),
        patch("app.main.payout_receipts.for_entries", AsyncMock(return_value=_receipts())),
        patch("app.main.payout_findings.for_entries", judge),
    ):
        resp = TestClient(app, raise_server_exceptions=False).get("/api/payout-receipts")
    assert resp.json() == {"receipts": {"ocean": newer}, "findings": {}}
