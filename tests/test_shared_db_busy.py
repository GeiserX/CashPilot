"""A write refused as locked must not leave the shared connection stuck.

On 2026-10-31 (v1.58.0) one heartbeat write waited out the busy timeout behind
another connection. The sqlite3 module had already sent BEGIN, and nothing
rolled it back. The next read pinned a snapshot inside that open transaction,
``record_usage`` committed on its own connection, and from then on every write
on the shared connection failed at once with SQLITE_BUSY_SNAPSHOT
("database is locked") until the UI was restarted nine minutes later.
"""

import asyncio
import json
import logging
import os
import sqlite3
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any
from unittest.mock import patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest

from app import database


@pytest.fixture
def db_dir(tmp_path):
    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"),
    ):
        asyncio.run(database.init_db())
        yield tmp_path


def _other_connection() -> sqlite3.Connection:
    """A second connection, as record_usage and the payout helpers open."""
    return sqlite3.connect(str(database.DB_PATH), isolation_level=None, timeout=0)


class TestOneLockedWriteDoesNotLockEveryLaterWrite:
    def test_the_incident_sequence_recovers(self, db_dir):
        async def run() -> None:
            shared = await database._get_db()
            # The production timeout is 5 s; the sequence is the same at 50 ms.
            await shared.execute("PRAGMA busy_timeout=50")
            other = _other_connection()
            try:
                # 1. Another connection holds the write lock past the busy timeout.
                other.execute("BEGIN IMMEDIATE")
                other.execute("INSERT INTO config (key, value) VALUES ('held', '1')")
                with pytest.raises(sqlite3.OperationalError, match="locked"):
                    await database.set_config("heartbeat", "1")
                other.execute("COMMIT")

                # 2. Any task reads on the shared connection (the next heartbeat's
                #    get_worker_status_and_name, a page load).
                await database.get_config("anything")

                # 3. Another connection commits (record_usage, every heartbeat).
                other.execute("INSERT INTO config (key, value) VALUES ('usage', '1')")

                # 4. Nobody holds a lock now, so writes must work again.
                for i in range(3):
                    await database.set_config(f"after-{i}", str(i))
                assert other.execute("SELECT value FROM config WHERE key = 'after-2'").fetchone() == ("2",)
                assert await database.get_config("usage") == "1", "the shared connection reads a stale snapshot"
            finally:
                other.close()

        asyncio.run(run())

    def test_executemany_recovers_too(self, db_dir):
        async def run() -> None:
            shared = await database._get_db()
            await shared.execute("PRAGMA busy_timeout=50")
            other = _other_connection()
            try:
                other.execute("BEGIN IMMEDIATE")
                other.execute("INSERT INTO config (key, value) VALUES ('held', '1')")
                with pytest.raises(sqlite3.OperationalError, match="locked"):
                    await database.set_config_bulk({"a": "1", "b": "2"})
                other.execute("COMMIT")
                await database.get_config("anything")
                other.execute("INSERT INTO config (key, value) VALUES ('usage', '1')")
                await database.set_config_bulk({"a": "1", "b": "2"})
                assert other.execute("SELECT value FROM config WHERE key = 'b'").fetchone() == ("2",)
            finally:
                other.close()

        asyncio.run(run())

    def test_the_rollback_is_logged(self, db_dir, caplog):
        async def run() -> None:
            shared = await database._get_db()
            await shared.execute("PRAGMA busy_timeout=50")
            other = _other_connection()
            try:
                other.execute("BEGIN IMMEDIATE")
                with pytest.raises(sqlite3.OperationalError):
                    await database.set_config("heartbeat", "1")
                other.execute("ROLLBACK")
            finally:
                other.close()

        with caplog.at_level(logging.WARNING, logger="app.database"):
            asyncio.run(run())
        assert any("rolled back" in r.getMessage() for r in caplog.records)


class TestOtherFailuresKeepTheOpenTransaction:
    def test_a_constraint_error_does_not_throw_away_earlier_uncommitted_writes(self, db_dir):
        """Only SQLITE_BUSY rolls back. Any other failed statement can sit in a
        transaction that already holds another task's writes; those must stay."""

        async def run() -> None:
            db = await database._get_db()
            await db.execute("INSERT INTO config (key, value) VALUES ('kept', '1')")
            with pytest.raises(sqlite3.IntegrityError):
                await db.execute("INSERT INTO config (key, value) VALUES ('kept', '2')")
            assert db.in_transaction
            await db.commit()
            assert await database.get_config("kept") == "1"

        asyncio.run(run())


class TestTheBootLogNamesANewTable:
    def test_the_12_to_13_upgrade_is_reported(self, db_dir, caplog):
        """Version 13 only added the state_backups table, and the log said
        "no migration needed" while it was being created."""

        async def make_v12() -> None:
            db = await database._get_db()
            await db.execute("DROP TABLE state_backups")
            await db.execute("PRAGMA user_version = 12")
            await db.commit()

        asyncio.run(make_v12())
        with caplog.at_level(logging.INFO, logger="app.database"):
            asyncio.run(database.init_db())
        messages = [r.getMessage() for r in caplog.records]
        summary = next((m for m in messages if "Migrations applied this boot" in m), None)
        assert summary, messages
        assert "(was 12)" in summary and "table state_backups created" in summary, summary
        assert not any("no migration needed" in m for m in messages), messages


class TestTheWrapperKeepsAiosqlitesInterface:
    def test_execute_works_as_a_context_manager(self, db_dir):
        async def run() -> None:
            db = await database._get_db()
            async with db.execute("SELECT 1") as cur:
                assert (await cur.fetchone())[0] == 1
            async with db.executemany("INSERT INTO config (key, value) VALUES (?, ?)", [("x", "1")]):
                pass
            await db.commit()
            assert await database.get_config("x") == "1"

        asyncio.run(run())


class TestOnlyBusyRollsBack:
    def test_another_operational_error_keeps_an_earlier_uncommitted_write(self, db_dir):
        """A non-BUSY OperationalError (here "no such table") inside a
        transaction that already holds a write must not roll that write back:
        it may be another task's."""

        async def run() -> None:
            db = await database._get_db()
            await db.execute("INSERT INTO config (key, value) VALUES ('kept', '1')")
            with pytest.raises(sqlite3.OperationalError, match="no such table"):
                await db.execute("INSERT INTO no_such_table VALUES (1)")
            assert db.in_transaction
            await db.commit()
            assert await database.get_config("kept") == "1"

        asyncio.run(run())


class TestAStaleSnapshotIsRolledBack:
    def test_busy_snapshot_517_ends_the_open_transaction(self, db_dir, caplog):
        """The wedged state itself: a transaction open with a read in it, and a
        newer commit elsewhere. The write fails with SQLITE_BUSY_SNAPSHOT (517,
        not 5), and the next write must work."""

        async def run() -> None:
            db = await database._get_db()
            other = _other_connection()
            try:
                await db.execute("BEGIN")
                await database.get_config("anything")
                other.execute("INSERT INTO config (key, value) VALUES ('usage', '1')")
                with pytest.raises(sqlite3.OperationalError) as err:
                    await database.set_config("first", "1")
                assert err.value.sqlite_errorcode == 517, err.value.sqlite_errorname
                await database.set_config("second", "2")
                assert other.execute("SELECT value FROM config WHERE key = 'second'").fetchone() == ("2",)
            finally:
                other.close()

        with caplog.at_level(logging.WARNING, logger="app.database"):
            asyncio.run(run())
        assert any("SQLITE_BUSY_SNAPSHOT" in r.getMessage() for r in caplog.records)


class TestAnUnfinishedCursorIsReportedHonestly:
    def test_the_log_names_the_cursor_and_writes_recover_once_it_is_freed(self, db_dir, caplog):
        """A cursor part-way through a SELECT keeps its own snapshot, which no
        rollback frees. The log must not claim the rollback fixed it, and
        writes must work again once the cursor is gone (helpers' cursors are
        locals, so that is when the helper returns)."""

        async def run() -> None:
            await database.set_config_bulk({f"k{i}": str(i) for i in range(5)})
            db = await database._get_db()
            other = _other_connection()
            try:
                cursor = await db.execute("SELECT key FROM config")
                assert await cursor.fetchone()
                other.execute("INSERT INTO config (key, value) VALUES ('usage', '1')")
                for _ in range(2):
                    with pytest.raises(sqlite3.OperationalError) as err:
                        await database.set_config("blocked", "1")
                    assert err.value.sqlite_errorcode == 517
                del cursor
                await database.set_config("after", "1")
                assert other.execute("SELECT value FROM config WHERE key = 'after'").fetchone() == ("1",)
            finally:
                other.close()

        with caplog.at_level(logging.WARNING, logger="app.database"):
            asyncio.run(run())
        messages = [r.getMessage() for r in caplog.records]
        assert any("unfinished cursor" in m for m in messages), messages


class TestTheAiosqliteInternalsTheGuardUses:
    def test_they_still_exist(self, db_dir):
        """The guard reaches into aiosqlite (written against 0.22.1). An upgrade
        that renames any of these must fail here, by name, not in production."""
        import aiosqlite
        import aiosqlite.context

        where = f"aiosqlite {aiosqlite.__version__} (the guard in app/database.py was written against 0.22.1)"
        assert callable(getattr(aiosqlite.context, "contextmanager", None)), f"{where}: no context.contextmanager"
        assert callable(getattr(aiosqlite.Connection, "_execute", None)), f"{where}: no Connection._execute"

        async def run() -> None:
            db = await database._get_db()
            conn = object.__getattribute__(db, "_conn")
            raw = getattr(conn, "_conn", None)
            assert isinstance(raw, sqlite3.Connection), f"{where}: Connection._conn is not the sqlite3 connection"
            cursor = aiosqlite.Cursor(conn, await conn._execute(raw.execute, "SELECT 7"))
            assert (await cursor.fetchone())[0] == 7, f"{where}: Cursor(conn, sqlite3_cursor) no longer works"

        asyncio.run(run())


@pytest.fixture
def fresh_db(tmp_path):
    """Like ``db_dir``, but the test makes the schema on its own loop.

    ``db_dir`` runs ``init_db`` on a loop of its own, whose shared connection
    can stay open beside the test's. Production has one shared connection, and
    under load the second one made a few writes fail as locked.
    """
    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"),
    ):
        yield tmp_path


def _run_on_a_fresh_db(body: Any) -> None:
    async def run() -> None:
        await database.init_db()
        await body()

    asyncio.run(run())


def _rows(n: int = 50) -> list[dict[str, Any]]:
    return [
        {"platform": f"p{i}", "balance": i, "currency": "USD", "date": "2026-01-01", "source": "box"} for i in range(n)
    ]


async def _hold_the_shared_connection(release: threading.Event) -> Any:
    """Hold the shared connection's thread until ``release`` is set.

    Everything queued on the connection meanwhile waits behind the hold, in
    order. Returns the task to await once released.
    """
    shared = await database._get_db()
    conn = object.__getattribute__(shared, "_conn")
    held = threading.Event()

    def hold() -> None:
        held.set()
        release.wait(10)

    blocker = asyncio.ensure_future(conn._execute(hold))
    for _ in range(500):
        if held.is_set():
            break
        await asyncio.sleep(0.01)
    assert held.is_set(), "the shared connection's thread never picked up the hold"
    return blocker


def _committed_earnings() -> int:
    """Earnings rows another connection can see, that is, committed ones."""
    other = _other_connection()
    try:
        return other.execute("SELECT COUNT(*) FROM earnings").fetchone()[0]
    finally:
        other.close()


async def _until_committed(n: int, seconds: float = 5.0) -> int:
    loop = asyncio.get_running_loop()
    deadline = loop.time() + seconds
    seen = _committed_earnings()
    while seen < n and loop.time() < deadline:
        await asyncio.sleep(0.02)
        seen = _committed_earnings()
    return seen


def _assert_no_lock_is_held() -> None:
    other = _other_connection()
    try:
        other.execute("BEGIN IMMEDIATE")  # raises "database is locked" if a transaction kept the lock
        other.execute("ROLLBACK")
    finally:
        other.close()


async def _cancel_while_queued(importing: Any) -> None:
    for _ in range(20):
        await asyncio.sleep(0)
    assert not importing.done(), "the import finished while the connection was held; the test proves nothing"
    importing.cancel()
    with pytest.raises(asyncio.CancelledError):
        await asyncio.wait_for(importing, 5)


class TestACancelledImportStillWritesEverything:
    """The fleet port's drain and uvicorn's shutdown cancel requests. An
    earnings import cancelled while its executemany() is queued on the shared
    connection used to leave the rows uncommitted there, holding the write
    lock until another task's commit saved them. Rolling back on cancel could
    undo another task's write instead. The write now finishes as if the
    request were still waiting."""

    def test_a_cancelled_import_commits_all_its_rows_and_keeps_no_lock(self, fresh_db):
        async def run() -> None:
            release = threading.Event()
            blocker = await _hold_the_shared_connection(release)
            importing = asyncio.ensure_future(database.upsert_earnings_many(_rows()))
            await _cancel_while_queued(importing)
            release.set()
            await asyncio.wait_for(blocker, 10)
            assert await _until_committed(50) == 50, "the cancelled import's rows were not committed"
            _assert_no_lock_is_held()

        _run_on_a_fresh_db(run)

    def test_a_cancelled_import_leaves_another_tasks_write_in_place(self, fresh_db):
        """A rollback on cancel landed between another task's INSERT and its
        COMMIT: that task returned success and its row was gone."""

        async def run() -> None:
            release = threading.Event()
            blocker = await _hold_the_shared_connection(release)
            importing = asyncio.ensure_future(database.upsert_earnings_many(_rows()))
            writing = asyncio.ensure_future(database.set_config("other_task", "x"))
            await _cancel_while_queued(importing)
            assert not writing.done()
            release.set()
            await asyncio.wait_for(writing, 10)
            await asyncio.wait_for(blocker, 10)
            assert await _until_committed(50) == 50, "the cancelled import's rows were not committed"
            assert await database.get_config("other_task") == "x", "the import undid another task's write"
            _assert_no_lock_is_held()

        _run_on_a_fresh_db(run)

    def test_closing_the_shared_connection_waits_for_a_cancelled_import(self, fresh_db, caplog):
        """The lifespan closes the shared connection after the fleet port's
        drain. aiosqlite queues the close behind the import's statement but
        before its commit, and a close drops uncommitted rows."""
        failures: list[dict[str, Any]] = []

        async def run() -> None:
            asyncio.get_running_loop().set_exception_handler(lambda _loop, context: failures.append(context))
            release = threading.Event()
            blocker = await _hold_the_shared_connection(release)
            importing = asyncio.ensure_future(database.upsert_earnings_many(_rows()))
            await _cancel_while_queued(importing)
            closing = asyncio.ensure_future(database.close_shared())
            for _ in range(20):
                await asyncio.sleep(0)
            release.set()
            await asyncio.wait_for(closing, 10)
            await asyncio.wait_for(blocker, 10)
            assert not database._earnings_writes, "close_shared returned with an import still writing"

        with caplog.at_level(logging.WARNING, logger="app.database"):
            _run_on_a_fresh_db(run)
        assert _committed_earnings() == 50, "closing the connection dropped the cancelled import"
        _assert_no_lock_is_held()
        assert not failures, failures
        assert not [r for r in caplog.records if "earnings import" in r.getMessage()]

    def test_a_failed_cancelled_import_is_reported_and_rolled_back(self, fresh_db, caplog):
        """Nobody awaits the write of a cancelled request, so its failure is logged."""

        async def run() -> None:
            release = threading.Event()
            blocker = await _hold_the_shared_connection(release)
            bad = [*_rows(3), {"platform": None, "balance": 1, "date": "2026-01-01", "source": "box"}]
            importing = asyncio.ensure_future(database.upsert_earnings_many(bad))
            await _cancel_while_queued(importing)
            release.set()
            await asyncio.wait_for(blocker, 10)
            for _ in range(500):
                if not database._earnings_writes:
                    break
                await asyncio.sleep(0.01)
            assert not database._earnings_writes
            await asyncio.sleep(0)  # the report runs right after

        with caplog.at_level(logging.WARNING, logger="app.database"):
            _run_on_a_fresh_db(run)
        assert _committed_earnings() == 0, "a failed import was half applied"
        _assert_no_lock_is_held()
        assert any("earnings import" in r.getMessage() for r in caplog.records)


class TestClosingUnderAHeldWriteLock:
    """Another connection holds the write lock at shutdown, with three imports
    queued. Each import's statement waited out the busy timeout in turn, and
    close_shared waited for all of them: past Docker's stop grace."""

    def test_close_shared_keeps_to_its_bound_and_commits_nothing_partial(self, fresh_db, caplog):
        failures: list[dict[str, Any]] = []
        took: list[float] = []
        results: list[Any] = []

        async def run() -> None:
            loop = asyncio.get_running_loop()
            loop.set_exception_handler(lambda _loop, context: failures.append(context))
            shared = await database._get_db()
            # The production timeout is 5 s; 3 s is past the bound all the same.
            await shared.execute("PRAGMA busy_timeout=3000")
            other = _other_connection()
            other.execute("BEGIN IMMEDIATE")
            imports = [
                asyncio.ensure_future(database.upsert_earnings_many([{**r, "source": f"box{n}"} for r in _rows()]))
                for n in range(3)
            ]
            try:
                for _ in range(20):
                    await asyncio.sleep(0)
                assert not any(i.done() for i in imports), "an import finished under the held lock"
                started = loop.time()
                await asyncio.wait_for(database.close_shared(), database.CLOSE_WRITES_TIMEOUT + 2)
                took.append(loop.time() - started)
            finally:
                other.execute("ROLLBACK")
                other.close()
            results.extend(await asyncio.wait_for(asyncio.gather(*imports, return_exceptions=True), 10))
            for _ in range(500):
                if not database._late_closes:
                    break
                await asyncio.sleep(0.01)
            assert not database._late_closes, "the close never finished"

        with caplog.at_level(logging.WARNING):
            _run_on_a_fresh_db(run)
        assert took[0] < database.CLOSE_WRITES_TIMEOUT + 0.5, f"close_shared took {took[0]:.2f} s"
        assert any("3 earnings import(s) still writing" in r.getMessage() for r in caplog.records), caplog.text
        other = _other_connection()
        try:
            per_box = dict(other.execute("SELECT source, COUNT(*) FROM earnings GROUP BY source").fetchall())
        finally:
            other.close()
        for n, result in enumerate(results):
            expected = 50 if result == 50 else 0
            assert per_box.get(f"box{n}", 0) == expected, f"import {n} ({result!r}) left {per_box} committed"
        _assert_no_lock_is_held()
        assert not failures, failures
        assert "never retrieved" not in caplog.text, caplog.text


#: Run in a child interpreter by TestQueuedImportsAfterTheClose: argv[1] is
#: the data folder, argv[2] whether the shared connection is open when the
#: imports are queued. Prints one JSON line.
_QUEUED_IMPORTS_SCRIPT = """
import asyncio, json, os, sqlite3, sys, threading, time
from pathlib import Path

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")
from app import database

BUSY = float(sys.argv[3])
database.DB_DIR = Path(sys.argv[1])
database.DB_PATH = database.DB_DIR / "cashpilot.db"
database.CLOSE_WRITES_TIMEOUT = 0.2
_get_db = database._get_db


async def _scaled_get_db():
    # The production busy timeout is 5 s; the order of events is the same.
    db = await _get_db()
    await db.execute(f"PRAGMA busy_timeout={int(BUSY * 1000)}")
    return db


database._get_db = _scaled_get_db
out = {}


async def main():
    await database.init_db()
    if sys.argv[2] == "no-shared-connection-yet":
        await database.close_shared()
    other = sqlite3.connect(str(database.DB_PATH), isolation_level=None, timeout=0)
    other.execute("BEGIN IMMEDIATE")
    out["start"] = time.time()
    rows = [{"platform": f"p{i}", "balance": i, "date": "2026-01-01"} for i in range(50)]
    imports = [
        asyncio.ensure_future(database.upsert_earnings_many([{**r, "source": f"box{n}"} for r in rows]))
        for n in range(3)
    ]
    try:
        for _ in range(20):
            await asyncio.sleep(0)
        await asyncio.wait_for(database.close_shared(), 5)
        out["writing_after_close"] = not imports[0].done()
        # The lock goes only once the import that was writing gave up.
        await asyncio.wait([imports[0]], timeout=10)
    finally:
        other.execute("ROLLBACK")
        other.close()
    results = await asyncio.wait_for(asyncio.gather(*imports, return_exceptions=True), 10)
    out["results"] = [repr(r) for r in results]
    for _ in range(500):
        if not database._late_closes:
            break
        await asyncio.sleep(0.01)


asyncio.run(main())
for t in threading.enumerate():
    if t is not threading.main_thread():
        t.join(BUSY)
out["threads"] = [t.name for t in threading.enumerate() if t is not threading.main_thread()]
check = sqlite3.connect(str(database.DB_PATH))
out["rows"] = dict(check.execute("SELECT source, COUNT(*) FROM earnings GROUP BY source").fetchall())
check.close()
print(json.dumps(out), flush=True)
"""


class TestQueuedImportsAfterTheClose:
    """Another connection holds the write lock past close_shared, with two
    imports queued behind the one writing. Queued together on the
    connection's thread, each waited out the busy timeout in turn before the
    close. Let through after the close, they opened a new shared connection
    that nobody closed: its thread kept the interpreter from exiting."""

    @pytest.mark.parametrize("state", ["a-shared-connection-open", "no-shared-connection-yet"])
    def test_they_write_nothing_and_the_process_exits_in_one_busy_timeout(self, tmp_path, state):
        busy = 1.5
        root = Path(__file__).resolve().parent.parent
        env = {**os.environ, "PYTHONPATH": str(root)}
        try:
            done = subprocess.run(
                [sys.executable, "-c", _QUEUED_IMPORTS_SCRIPT, str(tmp_path), state, str(busy)],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=20,
            )
        except subprocess.TimeoutExpired as exc:
            pytest.fail(f"the process never exited; it printed {exc.stdout!r}, {exc.stderr!r}")
        exited = time.time()
        assert done.returncode == 0, done.stderr
        out = json.loads(done.stdout.strip().splitlines()[-1])
        assert out["writing_after_close"], f"close_shared waited for every import; nothing measured: {out}"
        assert "locked" in out["results"][0], out
        assert out["rows"] == {}, f"an import wrote after the close: {out}"
        assert out["threads"] == [], f"a database thread outlived the loop: {out}"
        took = exited - out["start"]
        assert took < busy + 1.5, f"the process exited {took:.2f} s after the imports, past one busy timeout"


class TestImportsDoNotLockOutTheSharedConnection:
    def test_concurrent_imports_cause_no_locked_errors(self, fresh_db):
        """An import that commits from another connection makes the shared
        connection's open read snapshots stale, and its next write fails at
        once with SQLITE_BUSY_SNAPSHOT. Measured on an own connection for the
        import: 120 to 138 such failures in 8 s with 6 import loops.
        """

        async def run() -> None:
            locked: list[str] = []
            done: dict[str, int] = {"import": 0, "config": 0, "worker": 0}
            loop = asyncio.get_running_loop()
            stop_at = loop.time() + 3

            async def repeat(kind: str, write: Any) -> None:
                i = 0
                while loop.time() < stop_at:
                    i += 1
                    try:
                        await write(i)
                        done[kind] += 1
                    except sqlite3.OperationalError as exc:
                        if "locked" not in str(exc):
                            raise
                        locked.append(f"{kind}: {exc}")
                    await asyncio.sleep(0)

            def importer(box: int) -> Any:
                async def write(i: int) -> None:
                    rows = [{**r, "balance": r["balance"] + i, "source": f"box{box}"} for r in _rows(200)]
                    await database.upsert_earnings_many(rows)

                return write

            async def config(i: int) -> None:
                await database.set_config("load", str(i))

            async def worker(i: int) -> None:
                await database.upsert_worker("load-box", name=f"box {i}")

            await asyncio.gather(
                *(repeat("import", importer(b)) for b in range(6)),
                repeat("config", config),
                repeat("worker", worker),
            )
            assert all(done.values()), f"a loop never wrote, so the count proves nothing: {done}"
            assert not locked, f"{len(locked)} 'database is locked' failures, first: {locked[0]}"

        _run_on_a_fresh_db(run)
