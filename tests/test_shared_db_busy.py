"""A write refused as locked must not leave the shared connection stuck.

On 2026-10-31 (v1.58.0) one heartbeat write waited out the busy timeout behind
another connection. The sqlite3 module had already sent BEGIN, and nothing
rolled it back. The next read pinned a snapshot inside that open transaction,
``record_usage`` committed on its own connection, and from then on every write
on the shared connection failed at once with SQLITE_BUSY_SNAPSHOT
("database is locked") until the UI was restarted nine minutes later.
"""

import asyncio
import logging
import os
import sqlite3
import threading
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


def _hold_the_imports_connection(release: threading.Event) -> tuple[Any, threading.Event, list[str], list[Any]]:
    """Make the import's own connection hold its thread until ``release`` is set.

    Returns the patch, an event set once the import's connection is held, the
    statements that connection ran, and the blocker tasks to await at the end.
    The import's executemany() is then queued behind the hold.
    """
    held = threading.Event()
    traced: list[str] = []
    blockers: list[Any] = []
    real = database._earnings_connect

    def hold() -> None:
        held.set()
        release.wait(10)

    async def connect() -> Any:
        db = await real()
        await db._execute(db._conn.set_trace_callback, traced.append)
        blockers.append(asyncio.ensure_future(db._execute(hold)))
        # One step for the blocker to queue the hold, before the import queues
        # its executemany() as soon as this returns.
        await asyncio.sleep(0)
        return db

    return patch.object(database, "_earnings_connect", connect), held, traced, blockers


def _rows(n: int = 50) -> list[dict[str, Any]]:
    return [
        {"platform": f"p{i}", "balance": i, "currency": "USD", "date": "2026-01-01", "source": "server"}
        for i in range(n)
    ]


class TestACancelledImportLeavesNothingOpen:
    def test_an_import_cancelled_mid_executemany_is_rolled_back(self, db_dir):
        """The fleet port's drain or a shutdown cancels an earnings import while
        its executemany() is queued on the connection's thread. The statement
        still runs there. Without a rollback its transaction stayed open and
        held the write lock, and a later commit could save the import the
        client never got an answer for."""

        async def run() -> None:
            release = threading.Event()
            holding, held, traced, blockers = _hold_the_imports_connection(release)
            with holding:
                importing = asyncio.ensure_future(database.upsert_earnings_many(_rows()))
                while not held.is_set():
                    await asyncio.sleep(0.01)
                for _ in range(20):
                    await asyncio.sleep(0)
                assert not importing.done()
                importing.cancel()
                for _ in range(20):
                    await asyncio.sleep(0)
                release.set()
                with pytest.raises(asyncio.CancelledError):
                    await asyncio.wait_for(importing, 10)
            await asyncio.gather(*blockers)
            # The import's rollback and close were awaited, so everything it queued ran.
            assert any("INSERT INTO earnings" in s for s in traced), (
                "the import's executemany never ran; the test proves nothing"
            )

            other = sqlite3.connect(str(database.DB_PATH), isolation_level=None, timeout=0)
            try:
                other.execute("BEGIN IMMEDIATE")  # raises "database is locked" if the import kept the lock
                other.execute("ROLLBACK")
            finally:
                other.close()
            await database.set_config("later", "1")  # a later commit
            shared = await database._get_db()
            cursor = await shared.execute("SELECT COUNT(*) FROM earnings")
            assert (await cursor.fetchone())[0] == 0, "a later commit saved the cancelled import"

        asyncio.run(run())

    def test_a_cancelled_import_does_not_undo_another_tasks_write(self, db_dir):
        """The import's rollback must touch only the import.

        On the shared connection it did not: task A's import is queued, task B's
        set_config queues its INSERT behind it, A is cancelled and its rollback
        lands after B's INSERT and before B's COMMIT. B returned success and its
        row was gone.
        """

        async def run() -> None:
            shared = await database._get_db()
            conn = object.__getattribute__(shared, "_conn")
            release = threading.Event()
            shared_held = threading.Event()

            def hold() -> None:
                shared_held.set()
                release.wait(10)

            # Hold the shared connection's thread, so B's INSERT (and, on the
            # shared connection, A's statement and rollback) wait in its queue.
            blocker = asyncio.ensure_future(conn._execute(hold))
            while not shared_held.is_set():
                await asyncio.sleep(0.01)
            holding, import_held, _traced, blockers = _hold_the_imports_connection(release)
            with holding:
                importing = asyncio.ensure_future(database.upsert_earnings_many(_rows()))
                # An import on its own connection is held there; one on the
                # shared connection is queued behind the hold above.
                for _ in range(200):
                    if import_held.is_set():
                        break
                    await asyncio.sleep(0.01)
                writing = asyncio.ensure_future(database.set_config("other_task", "x"))
                for _ in range(20):
                    await asyncio.sleep(0)
                assert not importing.done() and not writing.done()
                importing.cancel()
                for _ in range(20):
                    await asyncio.sleep(0)
                release.set()
                await asyncio.wait_for(writing, 15)
                with pytest.raises(asyncio.CancelledError):
                    await asyncio.wait_for(importing, 15)
            await blocker
            await asyncio.gather(*blockers)
            assert await database.get_config("other_task") == "x", "the import's rollback undid another task's write"

        asyncio.run(run())
