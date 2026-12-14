"""Retention must never change what a report shows for the data it keeps.

Each lost-row case below deleted a row on main that a report still read. The
rows are written with old write times (more than RETENTION_DAYS ago) except
the ones marked recent, as a collector or a client pushing history would.
"""

from datetime import UTC, datetime, timedelta
from uuid import uuid4

import pytest
import pytest_asyncio

from app import database

pytestmark = pytest.mark.asyncio

ACCOUNT = str(uuid4())
OLD = f"-{database.RETENTION_DAYS + 100} days"


@pytest_asyncio.fixture
async def ledger(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    await database.init_db()
    yield
    await database.close_shared()


def _day(offset):
    return (datetime.now(UTC).date() + timedelta(days=offset)).isoformat()


# Every case writes its history 500 to 495 days back.
D = {n: _day(n - 500) for n in range(0, 8)}


async def _sql(query, params=()):
    db = await database._get_db()
    try:
        cursor = await db.execute(query, params)
        rows = [tuple(r) for r in await cursor.fetchall()]
        await db.commit()
        return rows
    finally:
        await db.close()


async def _close(source, day, balance, earned=None, account=ACCOUNT, platform="grass"):
    await database.upsert_earnings(platform, balance, date=D[day], source=source, earned=earned, account_id=account)


async def _rule(source, effective, canonical="together", account=ACCOUNT):
    await _sql(
        "INSERT INTO account_rules(stream, effective, canonical) SELECT id, ?, ? FROM source_accounts "
        "WHERE platform='grass' AND source=? AND account_id=?",
        (effective, canonical, source, account),
    )


async def _link():
    for source in ("server", "desktop"):
        await _rule(source, "0001-01-01")


async def _write_times(recent):
    """Mark ``recent`` rows as written now and every other row as written long ago."""
    await _sql(
        f"UPDATE earnings SET created_at = CASE WHEN {recent} THEN datetime('now') ELSE datetime('now', ?) END",
        (OLD,),
    )


async def _expired_platform():
    """A provider removed long ago: every row it has is old and nothing reads it."""
    await database.upsert_earnings("retired", 1, date=D[0])
    await database.upsert_earnings("retired", 2, date=D[1])
    await _sql("UPDATE earnings SET created_at = datetime('now', ?) WHERE platform='retired'", (OLD,))


async def _report():
    """What the dashboard, history, per-service, export and payout views show for grass."""

    def grass(rows):
        return [r for r in rows if r["platform"] == "grass"]

    steps = [s async for s in database.iter_earned_steps() if s.platform == "grass"]
    return {
        "history": grass(await database.get_earnings_history("all")),
        "per_service": grass(await database.get_earnings_per_service()),
        "summary": grass(await database.get_earnings_summary()),
        "steps": [(s.source, s.since, s.date, s.currency, s.amount) for s in steps],
        "earned": (await database.get_earned_by_platform(days=600)).get("grass"),
        "balance_history": await database.get_balance_history("grass", days=600),
    }


async def _purge_keeps_the_report():
    await _expired_platform()
    before = await _report()
    deleted = await database.purge_old_data()
    after = await _report()
    assert after == before
    # The control in every case: the expired provider goes, so retention ran.
    assert deleted == 2
    assert await _sql("SELECT count(*) FROM earnings WHERE platform='retired'") == [(0,)]


# --- The five rows main deleted, and the reported repro ---------------------


async def test_repro_a_linked_day_keeps_its_expired_server_winner(ledger):
    # Server read day 1 = 10 and day 2 = 11 long ago; the desktop pushed day 2 = 9 recently.
    await _close("server", 1, 10)
    await _close("server", 2, 11)
    await _close("desktop", 2, 9)
    await _link()
    await _write_times("source='desktop'")

    def day_two(history):
        return [r["balance"] for r in history if r["platform"] == "grass" and r["date"] == D[2]]

    assert day_two(await database.get_earnings_history("all")) == [11]
    await database.purge_old_data()
    assert day_two(await database.get_earnings_history("all")) == [11]


async def test_keeps_the_merged_legacy_balance_opening(ledger):
    # Untagged readings from two sources merge into one legacy balance.
    await _close("server", 1, 10, account="")
    await _close("desktop", 2, 12, account="")
    await _write_times("source='desktop'")
    assert (await database.get_earnings_per_service())[0]["delta"] == 2
    await _purge_keeps_the_report()


async def test_keeps_the_counter_behind_a_linked_plain_reading(ledger):
    await _close("server", 1, 10, earned=100)
    await _close("desktop", 2, 12)
    await _close("server", 3, 1, earned=105)
    await _link()
    await _write_times(f"date='{D[3]}'")
    # Day 3 measures its counter against the counter day 2 carried from day 1.
    assert [(s.date, s.amount) async for s in database.iter_earned_steps() if s.date == D[3]] == [(D[3], 3)]
    await _purge_keeps_the_report()


async def test_keeps_an_expired_winner_of_a_day_that_has_a_newer_row(ledger):
    await _close("server", 1, 10)
    await _close("server", 2, 11)
    await _close("server", 3, 20)
    await _close("desktop", 2, 9)
    await _link()
    await _write_times("source='desktop'")
    await _purge_keeps_the_report()


async def test_keeps_the_group_opening_of_a_regrouped_holding(ledger):
    await _close("desktop", 1, 5)
    await _close("server", 1, 10)
    await _close("server", 2, 12)
    await _rule("desktop", "0001-01-01")
    await _rule("server", D[4])  # The server joins the group after its last reading.
    await _write_times(f"date='{D[2]}'")
    assert (await database.get_earnings_per_service())[0]["prev_balance"] == 5
    await _purge_keeps_the_report()


async def test_keeps_the_plain_row_that_stops_an_old_counters_carry(ledger):
    # Day 2 is a plain reading before the rule, so day 3 carries no counter
    # and day 4's counter has nothing to measure against. Without day 2, day 3
    # would carry day 1's counter and day 4 would read 1 instead of 3.
    await _close("server", 1, 10, earned=100)
    await _close("server", 2, 12)
    await _close("server", 3, 13)
    await _close("server", 4, 16, earned=104)
    await _rule("server", D[3])
    await _write_times(f"date IN ('{D[1]}', '{D[4]}')")
    assert [s.amount async for s in database.iter_earned_steps() if s.date == D[4]] == [3]
    await _purge_keeps_the_report()


# --- Everyday data purges, and still deletes what expired --------------------


async def _another_account_on_a_retained_day():
    await _close("server", 1, 10)
    await _close("desktop", 1, 20, account=str(uuid4()))
    await _write_times("source='server'")


async def _a_newer_row_written_before_the_cutoff():
    await _close("server", 1, 10)
    await _close("server", 2, 20)
    await _write_times(f"date='{D[1]}'")


async def _a_tagged_row_superseding_an_untagged_one():
    await _close("server", 1, 10, account="")
    await _close("server", 2, 20)
    await _write_times("account_id=''")


async def _gap_days_between_retained_days():
    for day, balance in ((1, 10), (2, 15), (3, 12), (4, 14)):
        await _close("server", day, balance)
    await _write_times(f"date IN ('{D[2]}', '{D[4]}')")


@pytest.mark.parametrize(
    "case",
    [
        _another_account_on_a_retained_day,
        _a_newer_row_written_before_the_cutoff,
        _a_tagged_row_superseding_an_untagged_one,
        _gap_days_between_retained_days,
    ],
)
async def test_everyday_history_purges_and_keeps_its_reports(ledger, case):
    await case()
    await _purge_keeps_the_report()


async def test_a_normal_purge_deletes_truly_old_rows(ledger):
    await _close("server", 6, 30)
    await _sql("UPDATE earnings SET created_at = datetime('now')")
    await _expired_platform()
    await database.upsert_earnings("gone", 7, date=D[3], account_id=str(uuid4()), source="desktop")
    await _sql("UPDATE earnings SET created_at = datetime('now', ?) WHERE platform='gone'", (OLD,))
    assert await database.purge_old_data() == 3
    assert await _sql("SELECT DISTINCT platform FROM earnings") == [("grass",)]
    assert [r["platform"] for r in await database.get_earnings_summary()] == ["grass"]


# --- The delete itself -------------------------------------------------------


def _cutoff():
    return (datetime.now(UTC) - timedelta(days=database.RETENTION_DAYS)).strftime("%Y-%m-%d %H:%M:%S")


async def test_deletes_exactly_the_complement_of_the_keep_set(ledger):
    # Rows deleted must be exactly the old rows outside what the keep set
    # SELECT returns: nothing it keeps goes, and nothing old outside it stays.
    await _close("server", 1, 10, earned=100)
    await _close("desktop", 2, 12)
    await _close("server", 3, 11, earned=103)
    await _close("server", 4, 13, account="")
    await _link()
    await _write_times(f"date='{D[4]}'")
    await _expired_platform()
    await database.upsert_earnings("gone", 3, date=D[2], source="desktop", account_id=str(uuid4()))
    await _sql("UPDATE earnings SET created_at = datetime('now', ?) WHERE platform='gone'", (OLD,))
    cutoff = _cutoff()
    every = {i for (i,) in await _sql("SELECT id FROM earnings")}
    old = {i for (i,) in await _sql("SELECT id FROM earnings WHERE created_at < ?", (cutoff,))}
    kept = {i for (i,) in await _sql(database._RETAINED_EARNINGS, {"cutoff": cutoff})}
    assert await database.purge_old_data() == len(old - kept) == 3
    left = {i for (i,) in await _sql("SELECT id FROM earnings")}
    assert every - left == old - kept
    assert kept <= left


# --- Fail closed ---------------------------------------------------------------

# main's keep set: only the anchors of winners written inside retention. It
# loses day 2's expired server winner in the repro.
_MAIN_KEEP_SET = f"""
    WITH daily AS MATERIALIZED ({database._ACCRUAL}), history AS (
      SELECT *, LAG(id) OVER (PARTITION BY platform, series ORDER BY date) AS prev FROM daily
    ), anchors AS (
      SELECT COALESCE(prev, CASE WHEN boundary>'0001-01-01' THEN
          (SELECT d.id FROM daily d WHERE d.platform=h.platform AND d.series=h.prior_series
           AND d.date<h.boundary ORDER BY d.date DESC LIMIT 1) END) AS anchor
      FROM history h WHERE h.created_at >= :cutoff
    )
    SELECT anchor FROM anchors WHERE anchor IS NOT NULL
    UNION SELECT id FROM earnings WHERE created_at >= :cutoff
"""


async def _bell_entries(main):
    return [a for a in main._collector_alerts if a.get("kind") == "retention"]


async def test_a_broken_keep_set_rolls_back_and_warns_until_a_purge_succeeds(ledger, monkeypatch):
    from app import main

    monkeypatch.setattr(main, "_collector_alerts", [])
    monkeypatch.setattr(main, "_retention_bell", {})
    await _close("server", 1, 10)
    await _close("server", 2, 11)
    await _close("desktop", 2, 9)
    await _link()
    await _write_times("source='desktop'")
    await _expired_platform()
    await _sql(
        "INSERT INTO health_events (slug, event, created_at) VALUES ('hg', 'crash', datetime('now', ?))",
        (OLD,),
    )
    rows = await _sql("SELECT id FROM earnings ORDER BY id")

    production_keep_set = database._RETAINED_EARNINGS
    monkeypatch.setattr(database, "_RETAINED_EARNINGS", _MAIN_KEEP_SET)
    with pytest.raises(database.RetentionRefused) as refused:
        await database.purge_old_data()
    # It names the earliest change: main lost both of the server's expired days.
    assert (refused.value.platform, refused.value.figure, refused.value.date) == ("grass", "balance history", D[1])
    # Rolled back: no earnings row and no other expired row went.
    assert await _sql("SELECT id FROM earnings ORDER BY id") == rows
    assert await _sql("SELECT count(*) FROM health_events") == [(1,)]
    assert await _sql("SELECT name FROM sqlite_temp_master") == []

    await main._run_data_retention()
    (entry,) = await _bell_entries(main)
    assert entry["platform"] == "grass"
    assert "retention stopped" in entry["error"] and "balance history of grass on " + D[1] in entry["error"]
    assert await database.get_alert_subjects("retention") == {"grass"}
    assert await _sql("SELECT id FROM earnings ORDER BY id") == rows

    # A restart restores the warning from the alerts table.
    main._collector_alerts.clear()
    main._retention_bell.clear()
    await main._warm_collector_alerts()
    assert [a["platform"] for a in await _bell_entries(main)] == ["grass"]
    assert set(main._retention_bell) == {"grass"}

    # Only the keep set goes back: the recovery run starts with the warning shown.
    monkeypatch.setattr(database, "_RETAINED_EARNINGS", production_keep_set)
    await main._run_data_retention()
    assert await _bell_entries(main) == []
    assert main._retention_bell == {}
    assert await database.get_alert_subjects("retention") == set()
    # The fixed purge deletes the expired provider and the old health event.
    assert await _sql("SELECT count(*) FROM earnings") == [(len(rows) - 2,)]
    assert await _sql("SELECT count(*) FROM health_events") == [(0,)]


async def test_catches_a_mid_range_loss_that_a_last_row_check_misses(ledger, monkeypatch):
    # A broken keep set that drops day 3 of a rising balance. Everything a
    # check at the last row reads (the current and previous balance and the
    # last day's step) stays the same; day 3 and day 4 do not.
    for day in range(1, 6):
        await _close("server", day, day)
    await _write_times(f"date='{D[5]}'")
    await _expired_platform()

    async def last_row():
        steps = [s async for s in database.iter_earned_steps() if s.platform == "grass" and s.date == D[5]]
        current = [r for r in await database.get_earnings_per_service() if r["platform"] == "grass"]
        return current, [(s.since, s.amount) for s in steps]

    before = await last_row()
    await _sql("CREATE TABLE kept_aside AS SELECT * FROM earnings WHERE date = ?", (D[3],))
    await _sql("DELETE FROM earnings WHERE date = ?", (D[3],))
    assert await last_row() == before  # The last-row check passes with day 3 gone.
    await _sql("INSERT INTO earnings SELECT * FROM kept_aside")
    await _sql("DROP TABLE kept_aside")

    broken = f"{database._RETAINED_EARNINGS} AND e.date <> '{D[3]}'"
    monkeypatch.setattr(database, "_RETAINED_EARNINGS", broken)
    with pytest.raises(database.RetentionRefused) as refused:
        await database.purge_old_data()
    assert (refused.value.figure, refused.value.date) == ("balance history", D[3])
    assert await _sql("SELECT count(*) FROM earnings") == [(7,)]


async def test_no_other_task_writes_inside_the_purge(ledger, monkeypatch):
    # A write sent while the purge holds the shared connection runs after it
    # commits or rolls back, never inside its transaction.
    import asyncio

    await _close("server", 1, 10)
    await _write_times("1")
    await _expired_platform()
    order = []
    reports = database._earnings_reports

    async def slow_reports(platforms, days):
        order.append("check")
        writer = asyncio.ensure_future(database.set_config("probe", "1"))
        await asyncio.sleep(0.2)
        assert not writer.done()
        # Read on the purge's own connection, inside its transaction: the
        # write has not reached it.
        db = await database._get_db()
        cursor = await db.execute("SELECT count(*) FROM config WHERE key = 'probe'")
        assert tuple(await cursor.fetchone()) == (0,)
        order.append("check done")
        return await reports(platforms, days)

    monkeypatch.setattr(database, "_earnings_reports", slow_reports)
    real_commit = database._BorrowedConnection.commit

    async def commit(self):
        await real_commit(self)
        order.append("commit" if asyncio.current_task() is purge else "other commit")

    monkeypatch.setattr(database._BorrowedConnection, "commit", commit)
    purge = asyncio.ensure_future(database.purge_old_data())
    assert await purge == 2
    await asyncio.sleep(0.1)
    assert order[:4] == ["check", "check done", "check", "check done"]
    assert order.index("commit") < order.index("other commit")
    assert (await database.get_config())["probe"] == "1"


# --- The unit is the provider ----------------------------------------------------


async def test_the_unit_is_the_platform_not_its_source(ledger):
    # grass: every server row is old, and one desktop row is recent. The whole
    # platform stays, both sources. gonecoin: two sources, every row old. The
    # whole platform goes, both sources.
    desktop = str(uuid4())
    await _close("server", 1, 10)
    await _close("server", 2, 11)
    await _close("desktop", 1, 5, account=desktop)
    await _close("desktop", 3, 6, account=desktop)
    await database.upsert_earnings("gonecoin", 1, date=D[1])
    await database.upsert_earnings("gonecoin", 2, date=D[2], source="desktop", account_id=str(uuid4()))
    await _write_times(f"platform='grass' AND source='desktop' AND date='{D[3]}'")
    grass = await _sql("SELECT * FROM earnings WHERE platform='grass' ORDER BY id")
    assert len(grass) == 4

    # The two readings of gonecoin.
    assert await database.purge_old_data() == 2
    assert await _sql("SELECT * FROM earnings WHERE platform='grass' ORDER BY id") == grass
    assert await _sql("SELECT count(*) FROM earnings WHERE platform='gonecoin'") == [(0,)]


# --- An expired provider keeps its registry ----------------------------------


async def _gonecoin_rows():
    return {
        table: (await _sql(f"SELECT count(*) FROM {table} WHERE {where}"))[0][0]
        for table, where in (
            ("earnings", "platform='gonecoin'"),
            ("node_earnings", "platform='gonecoin'"),
            ("source_accounts", "platform='gonecoin'"),
            ("account_rules", "canonical='one'"),
            ("node_sources", "platform='gonecoin'"),
            ("collector_accounts", "platform='gonecoin'"),
            ("payouts", "platform='gonecoin'"),
        )
    }


async def _gonecoin_balance():
    return [r["balance"] for r in await database.get_earnings_summary() if r["platform"] == "gonecoin"]


async def test_a_retired_account_stays_retired_after_its_provider_expires(ledger):
    # gonecoin's collector read account A, then its credential changed and
    # A was retired; B took over. Both went silent for 400 days.
    retired, current = str(uuid4()), str(uuid4())
    await _close("server", 1, 10)
    await _write_times("1")
    await database.upsert_earnings("gonecoin", 50, date=D[1], account_id=retired)
    await _sql("INSERT INTO collector_accounts(platform, account_id, setting) VALUES ('gonecoin', ?, 'gc')", (retired,))
    await database.set_config("gc", "rotated")
    await database.upsert_earnings("gonecoin", 7, date=D[2], account_id=current)
    await _sql("UPDATE earnings SET created_at = datetime('now', ?) WHERE platform='gonecoin'", (OLD,))
    assert await _sql("SELECT retired FROM source_accounts WHERE account_id=?", (retired,)) == [(1,)]
    assert await _gonecoin_balance() == [7]

    assert await database.purge_old_data() == 2
    assert await _sql("SELECT count(*) FROM earnings WHERE platform='gonecoin'") == [(0,)]

    # A late write and a late import for the retired account, then the
    # current account reads again.
    await database.upsert_earnings("gonecoin", 50, date=_day(-1), account_id=retired)
    await database.upsert_earnings_many([{"platform": "gonecoin", "balance": 50, "account_id": retired}])
    await database.upsert_earnings("gonecoin", 8, account_id=current)
    assert await _sql("SELECT retired FROM source_accounts WHERE account_id=?", (retired,)) == [(1,)]
    assert await _gonecoin_balance() == [8]


async def test_a_provider_that_comes_back_keeps_its_account_rules(ledger):
    # gonecoin's server and desktop read the same account, and the owner
    # linked them with a rule. Then gonecoin went silent for 400 days.
    server, desktop = str(uuid4()), str(uuid4())
    await _close("server", 1, 10)
    await _write_times("1")
    await database.upsert_earnings("gonecoin", 3, date=D[1], account_id=server)
    await database.upsert_earnings("gonecoin", 3, date=D[1], source="desktop", account_id=desktop)
    await _sql(
        "INSERT INTO account_rules(stream, effective, canonical) "
        "SELECT id, '0001-01-01', 'one' FROM source_accounts WHERE platform='gonecoin'"
    )
    await _sql("UPDATE earnings SET created_at = datetime('now', ?) WHERE platform='gonecoin'", (OLD,))
    assert await _gonecoin_balance() == [3]

    assert await database.purge_old_data() == 2

    # It comes back: both sources read the one account again.
    await database.upsert_earnings("gonecoin", 12, account_id=server)
    await database.upsert_earnings("gonecoin", 12, source="desktop", account_id=desktop)
    assert await _sql("SELECT count(*) FROM account_rules WHERE canonical='one'") == [(2,)]
    assert await _gonecoin_balance() == [12]


async def test_an_expired_provider_leaves_no_figures_and_the_readers_reload(ledger):
    from app.routers import earning_accounts as routes

    server, desktop = str(uuid4()), str(uuid4())
    await _close("server", 1, 10)
    await _write_times("1")
    # gonecoin, silent for 400 days: readings from two sources linked by a
    # rule, figures node by node, a saved collector account and a payout.
    await database.upsert_earnings("gonecoin", 3, date=D[1], account_id=server)
    await database.upsert_earnings("gonecoin", 4, date=D[2], source="desktop", account_id=desktop)
    await _sql(
        "INSERT INTO account_rules(stream, effective, canonical) "
        "SELECT id, '0001-01-01', 'one' FROM source_accounts WHERE platform='gonecoin'"
    )
    await database.record_node_figures(
        "gonecoin", [{"node": "n1", "balance": 1, "lifetime": 5, "worker_id": 1, "account_id": server}], "USD"
    )
    await _sql("INSERT INTO collector_accounts(platform, account_id, setting) VALUES ('gonecoin', ?, 'gc')", (server,))
    await database.add_manual_payout("gonecoin", 2, paid_on=D[2])
    await _sql("UPDATE earnings SET created_at = datetime('now', ?) WHERE platform='gonecoin'", (OLD,))
    registry = {"source_accounts": 2, "account_rules": 2, "node_sources": 1, "collector_accounts": 1, "payouts": 1}
    assert await _gonecoin_rows() == {"earnings": 2, "node_earnings": 1, **registry}

    # Two readings and the node's figures. The registry stays.
    assert await database.purge_old_data() == 3
    assert await _gonecoin_rows() == {"earnings": 0, "node_earnings": 0, **registry}

    # Reopen the database and run every reader and loader.
    await database.close_shared()
    await database.init_db()
    figures = [
        await database.get_earnings_summary(),
        await database.get_earnings_per_service(),
        await database.get_earnings_history("all", limit=None),
        await database.get_earnings_dashboard_summary(),
        await database.get_earned_by_platform(days=600),
        await database.get_flatlined_services(),
        [s async for s in database.iter_earned_steps()],
        await database.get_balance_history("gonecoin", days=600),
        await database.get_server_daily_lows("gonecoin", days=600),
        await database.get_latest_balance("gonecoin"),
        await database.get_node_totals(),
        await database.get_node_ids("gonecoin"),
        # Its registrations stay, but the accounts page lists only accounts with readings.
        await routes.accounts({}),
    ]
    assert "gonecoin" not in repr(figures)
    assert "grass" in repr(figures)
    await database.get_config()
    # The payout stays where payouts are listed.
    assert [p["platform"] for p in await database.get_payouts()] == ["gonecoin"]


# --- The purge and other writers -----------------------------------------------


async def test_a_collection_that_starts_during_a_purge_waits_for_it_and_runs(ledger, monkeypatch):
    # The purge holds the write lock until the test lets it go. A collection
    # starts meanwhile: its first write must wait for the commit, not fail.
    import asyncio
    from unittest.mock import AsyncMock

    from app import main

    await _close("server", 1, 10)
    await _write_times("1")
    await _expired_platform()
    holding, release = asyncio.Event(), asyncio.Event()
    reports = database._earnings_reports

    async def held(platforms, days):
        if not holding.is_set():
            holding.set()
            await release.wait()
        return await reports(platforms, days)

    monkeypatch.setattr(database, "_earnings_reports", held)
    monkeypatch.setattr(main, "_collector_alerts", [])
    monkeypatch.setattr(main.database, "get_deployments", AsyncMock(return_value=[]))
    purge = asyncio.ensure_future(database.purge_old_data())
    await holding.wait()
    collection = asyncio.ensure_future(main._run_collection())
    # Longer than a 1 s busy timeout, well short of 10 s: still waiting.
    done, _ = await asyncio.wait({collection}, timeout=3)
    assert not done
    release.set()
    assert await purge == 2
    await collection
    assert [a for a in main._collector_alerts if a.get("platform") == "collection"] == []
    assert await database.last_collection_attempt() is True


async def test_a_collection_start_outlasts_its_busy_timeout_behind_a_purge(ledger, monkeypatch):
    # The purge holds the write lock longer than the stamp's busy timeout. The
    # start waits for the purge's hold instead of failing, and collection runs.
    import asyncio
    from unittest.mock import AsyncMock

    from app import main

    await _close("server", 1, 10)
    await _write_times("1")
    await _expired_platform()
    reports = database._earnings_reports
    checking = asyncio.Event()

    async def slow(platforms, days):
        checking.set()
        await asyncio.sleep(0.6)
        return await reports(platforms, days)

    monkeypatch.setattr(database, "_earnings_reports", slow)
    monkeypatch.setattr(database, "COLLECTION_STAMP_BUSY_TIMEOUT", 0.1)
    monkeypatch.setattr(main, "_collector_alerts", [])
    monkeypatch.setattr(main.database, "get_deployments", AsyncMock(return_value=[]))
    purge = asyncio.ensure_future(database.purge_old_data())
    await checking.wait()
    await main._run_collection()
    assert await purge == 2
    assert [a for a in main._collector_alerts if a.get("platform") == "collection"] == []
    assert await database.last_collection_attempt() is True


async def test_a_stamp_locked_out_by_a_hold_that_began_after_it_waited_tries_again(ledger, monkeypatch):
    # The stamp passed the hold check, then a purge took the lock. Its busy
    # timeout ends while the hold is on: it waits for the hold and writes.
    import asyncio

    import aiosqlite

    monkeypatch.setattr(database, "COLLECTION_STAMP_BUSY_TIMEOUT", 0.1)
    async with aiosqlite.connect(database.DB_PATH) as other:
        await other.execute("BEGIN IMMEDIATE")
        stamp = asyncio.ensure_future(database.record_collection_attempt(True))
        await asyncio.sleep(0.02)
        held, release = asyncio.Event(), asyncio.Event()

        async def hold():
            async with database._hold_shared_connection(await database._get_db()):
                held.set()
                await release.wait()

        holder = asyncio.ensure_future(hold())
        await held.wait()
        done, _ = await asyncio.wait({stamp}, timeout=0.4)
        assert not done
        await other.rollback()
    release.set()
    await holder
    await stamp
    assert await database.last_collection_attempt() is True


async def test_a_purge_past_its_budget_deletes_nothing_and_lets_go(ledger, monkeypatch):
    import asyncio

    from app import main

    await _close("server", 1, 10)
    await _write_times("1")
    await _expired_platform()
    rows = await _sql("SELECT id FROM earnings ORDER BY id")
    await database.record_alert("retention", "grass", "Data retention stopped")
    entry = {"kind": "retention", "platform": "grass", "error": "Data retention stopped"}
    monkeypatch.setattr(main, "_collector_alerts", [entry])
    monkeypatch.setattr(main, "_retention_bell", {"grass": entry})
    monkeypatch.setattr(database, "PURGE_BUDGET_S", 0.2)
    writer = None

    async def slow(platforms, days):
        nonlocal writer
        writer = asyncio.ensure_future(database.set_config("probe", "1"))
        await asyncio.sleep(5)

    monkeypatch.setattr(database, "_earnings_reports", slow)
    started = asyncio.get_running_loop().time()
    await main._run_data_retention()
    assert asyncio.get_running_loop().time() - started < 3
    # Nothing was deleted, and the warning stays, in memory and stored.
    assert await _sql("SELECT id FROM earnings ORDER BY id") == rows
    assert [a["platform"] for a in await _bell_entries(main)] == ["grass"]
    assert await database.get_alert_subjects("retention") == {"grass"}
    # The hold is gone, nothing is left open, and the waiting write went through.
    shared = object.__getattribute__(await database._get_db(), "_conn")
    assert database._shared_holds.get(id(asyncio.get_running_loop())) is None
    assert not await shared._execute(lambda: shared._conn.in_transaction)
    await writer
    assert (await database.get_config())["probe"] == "1"


@pytest.mark.parametrize("at", ["begin", "check"])
async def test_a_cancelled_purge_leaves_the_shared_connection_free(ledger, monkeypatch, at):
    import asyncio

    import aiosqlite

    await _close("server", 1, 10)
    await _write_times("1")
    await _expired_platform()
    loop = asyncio.get_running_loop()
    shared = object.__getattribute__(await database._get_db(), "_conn")
    reached = asyncio.Event()

    def trace(sql):
        if sql.startswith("BEGIN IMMEDIATE"):
            loop.call_soon_threadsafe(reached.set)

    async with aiosqlite.connect(database.DB_PATH) as other:
        if at == "begin":
            # The purge's BEGIN waits for this lock, and the cancel lands then.
            await other.execute("BEGIN IMMEDIATE")
            await shared._execute(shared._conn.set_trace_callback, trace)
        else:

            async def stuck(platforms, days):
                reached.set()
                await asyncio.Event().wait()

            monkeypatch.setattr(database, "_earnings_reports", stuck)
        purge = asyncio.ensure_future(database.purge_old_data())
        await reached.wait()
        purge.cancel()
        # The BEGIN still runs on the connection's thread once the lock is free.
        await other.rollback()
        with pytest.raises(asyncio.CancelledError):
            await purge
    await shared._execute(shared._conn.set_trace_callback, None)

    # Sent after everything the purge sent, so it sees the state the purge left.
    assert not await shared._execute(lambda: shared._conn.in_transaction)
    assert database._shared_holds.get(id(loop)) is None
    await database.set_config("after_the_purge", "1")
    async with aiosqlite.connect(database.DB_PATH) as reader:
        assert await reader.execute_fetchall("SELECT value FROM config WHERE key='after_the_purge'") == [("1",)]
        # Nothing was deleted.
        assert await reader.execute_fetchall("SELECT count(*) FROM earnings WHERE platform='retired'") == [(2,)]


async def test_a_purge_across_utc_midnight_runs_again_instead_of_refusing(ledger, monkeypatch):
    # The readers count days back from date('now'). When UTC midnight passes
    # between the two reads, their windows move and the reports differ
    # without any loss. Simulated here with a clock the test moves.
    await _close("server", 1, 10)
    await _write_times("1")
    await _expired_platform()
    today = datetime.now(UTC).date()
    clock = [today, today + timedelta(days=1)]
    monkeypatch.setattr(database, "_utc_today", lambda: clock.pop(0) if len(clock) > 1 else clock[0], raising=False)
    reports = database._earnings_reports
    reads = 0

    async def moving_window(platforms, days):
        nonlocal reads
        reads += 1
        out = await reports(platforms, days)
        if reads == 2:  # The first attempt's second read, after midnight.
            out[("grass", "balance history", "moved")] = ["a day more"]
        return out

    monkeypatch.setattr(database, "_earnings_reports", moving_window)
    assert await database.purge_old_data() == 2
    assert reads == 4
    assert await _sql("SELECT count(*) FROM earnings WHERE platform='retired'") == [(0,)]


async def test_a_cursor_opened_during_the_hold_waits_for_it(ledger):
    import asyncio

    held = await database._get_db()
    other = await database._get_db()

    async def open_cursor():
        cursor = await other.cursor()
        await cursor.execute("SELECT 1")
        return await cursor.fetchall()

    async with database._hold_shared_connection(held):
        opening = asyncio.ensure_future(open_cursor())
        done, _ = await asyncio.wait({opening}, timeout=0.5)
        assert not done
    assert [tuple(r) for r in await opening] == [(1,)]


@pytest.mark.parametrize("opened_by", ["cursor", "execute", "executescript"])
async def test_a_cursor_opened_before_the_hold_cannot_write_inside_it(ledger, opened_by):
    # A task keeps a cursor from before the hold and writes through it during
    # the hold. The write must wait, or the holder's rollback takes it along.
    import asyncio

    held = await database._get_db()
    other = await database._get_db()
    if opened_by == "cursor":
        cursor = await other.cursor()
    elif opened_by == "execute":
        cursor = await other.execute("SELECT 1")
    else:
        cursor = await other.executescript("SELECT 1;")
    async with database._hold_shared_connection(held):
        await held.execute("BEGIN IMMEDIATE")
        writing = asyncio.ensure_future(cursor.execute("INSERT INTO config(key, value) VALUES ('probe', '1')"))
        done, _ = await asyncio.wait({writing}, timeout=0.3)
        assert not done
        inside = await held.execute("SELECT count(*) FROM config WHERE key = 'probe'")
        assert tuple(await inside.fetchone()) == (0,)
        await held.rollback()
    await writing
    await other.commit()
    assert await _sql("SELECT value FROM config WHERE key = 'probe'") == [("1",)]


async def test_every_borrowed_helper_also_works_as_a_context_manager(ledger):
    db = await database._get_db()
    async with db.cursor() as cursor:
        await cursor.execute("SELECT 1")
    async with db.executescript("SELECT 1;") as cursor:
        pass
    async with db.execute_insert("INSERT INTO config(key, value) VALUES ('ctx', '1')") as row:
        assert row is not None
    async with db.execute_fetchall("SELECT value FROM config WHERE key='ctx'") as rows:
        assert [tuple(r) for r in rows] == [("1",)]
    await db.commit()


async def test_a_second_cancel_does_not_end_the_hold_before_the_rollback(ledger, monkeypatch):
    # The connection's thread is busy when the purge is cancelled, so its
    # rollback waits in the queue. A second cancel then must not end the hold:
    # the hold ends only once the transaction is closed.
    import asyncio
    import threading

    await _close("server", 1, 10)
    await _write_times("1")
    await _expired_platform()
    loop = asyncio.get_running_loop()
    shared = object.__getattribute__(await database._get_db(), "_conn")
    reached, busy = asyncio.Event(), threading.Event()

    async def stuck(platforms, days):
        reached.set()
        await asyncio.Event().wait()

    monkeypatch.setattr(database, "_earnings_reports", stuck)
    purge = asyncio.ensure_future(database.purge_old_data())
    await reached.wait()
    blocker = asyncio.ensure_future(shared._execute(busy.wait))
    try:
        await asyncio.sleep(0)
        purge.cancel()
        for _ in range(5):
            await asyncio.sleep(0)
        purge.cancel()
        done, _ = await asyncio.wait({purge}, timeout=0.5)
        # Still held: the rollback has not run yet.
        assert not done
        assert database._shared_holds.get(id(loop)) is not None
    finally:
        busy.set()
        await blocker
    with pytest.raises(asyncio.CancelledError):
        await purge
    assert not await shared._execute(lambda: shared._conn.in_transaction)
    assert database._shared_holds.get(id(loop)) is None


async def test_the_checked_window_counts_from_the_purge_day(ledger, monkeypatch):
    # The window the check reads runs from the oldest deleted row to the day
    # the purge pinned, the same day its midnight test uses.
    await _close("server", 1, 10)
    await _write_times("1")
    await _expired_platform()
    # The oldest day the purge deletes: the expired provider's first reading.
    oldest = datetime.fromisoformat(
        (await _sql("SELECT MIN(date) FROM earnings WHERE platform='retired'"))[0][0]
    ).date()
    pinned = datetime.now(UTC).date() + timedelta(days=3)
    monkeypatch.setattr(database, "_utc_today", lambda: pinned)
    reports = database._earnings_reports
    windows = []

    async def recorded(platforms, days):
        windows.append(days)
        return await reports(platforms, days)

    monkeypatch.setattr(database, "_earnings_reports", recorded)
    assert await database.purge_old_data() == 2
    assert windows == [(pinned - oldest).days + 1] * 2


# --- The coverage count, the deferred purge and the warning text -------------------


async def test_covered_days_count_spans_without_walking_each_day(ledger):
    # 512 accounts with readings 2000 years apart. Counting every covered day
    # one by one took about 5 s here; merging the spans takes milliseconds.
    import time

    first = "0001-01-02"
    today = datetime.now(UTC).date()
    readings = []
    for _ in range(512):
        account = str(uuid4())
        for balance, day in ((1, first), (2, today.isoformat())):
            readings.append(
                {"platform": "grass", "balance": balance, "date": day, "account_id": account, "fx_rate_usd": 1.0}
            )
    assert await database.upsert_earnings_many(readings) == len(readings)
    covered = {}
    started = time.perf_counter()
    await database.get_earned_by_platform(10**6, set(), covered)
    assert time.perf_counter() - started < 1.0
    assert covered == {"grass": today.toordinal() - datetime.fromisoformat(first).toordinal()}


async def test_days_in_spans_counts_each_day_once():
    import random

    rng = random.Random(1422)
    for _ in range(500):
        spans = []
        for _ in range(rng.randrange(0, 8)):
            start = rng.randrange(0, 40)
            spans.append((start, start + rng.randrange(0, 15)))
        expected = len({day for first, last in spans for day in range(first, last)})
        assert database._days_in_spans(spans) == expected, spans


async def test_a_purge_put_off_twice_keeps_the_warning(ledger, monkeypatch):
    # Both attempts cross UTC midnight, so nothing ran to the end. That is not
    # a success: the warning from an earlier refusal stays, in memory and stored.
    from app import main

    async def crossed_midnight():
        raise database._DayChanged

    await database.record_alert("retention", "grass", "Data retention stopped")
    entry = {"kind": "retention", "platform": "grass", "error": "Data retention stopped"}
    monkeypatch.setattr(main, "_collector_alerts", [entry])
    monkeypatch.setattr(main, "_retention_bell", {"grass": entry})
    monkeypatch.setattr(database, "_purge_once", crossed_midnight)
    with pytest.raises(database.RetentionDeferred):
        await database.purge_old_data()
    await main._run_data_retention()
    assert [a["platform"] for a in await _bell_entries(main)] == ["grass"]
    assert main._retention_bell == {"grass": entry}
    assert await database.get_alert_subjects("retention") == {"grass"}


async def test_the_retention_warning_keeps_its_report_link_in_the_bell():
    # The bell cuts an alert's text at _MAX_ALERT_ERROR_LEN. The warning must
    # fit whole in every language, with the longest provider and figure.
    from pathlib import Path

    from app import i18n, main

    services = Path(__file__).resolve().parents[1] / "services"
    platform = max((p.stem for p in services.glob("*/*.yml") if not p.stem.startswith("_")), key=len)
    figures = ["current balance", "previous balance", "balances", "earned", "quiet balance", "income steps"]
    figures += ["balance history", "server readings", "kept rows"]
    url = "https://github.com/GeiserX/CashPilot/issues"
    for locale in i18n.available():
        text = i18n.catalog(locale)["alert.retention"]
        for figure in figures:
            for day in ("2025-01-02", "none"):
                message = i18n.format_message(text, {"platform": platform, "figure": figure, "day": day}, locale)
                assert len(message) <= main._MAX_ALERT_ERROR_LEN, (locale, len(message), message)
                assert url in message, locale
