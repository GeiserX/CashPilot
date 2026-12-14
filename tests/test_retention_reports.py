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
    await _write_times(f"date IN ('{D[2]}', '{D[5]}')")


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

    monkeypatch.undo()
    monkeypatch.setattr(main, "_collector_alerts", list(main._collector_alerts))
    monkeypatch.setattr(main, "_retention_bell", dict(main._retention_bell))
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
