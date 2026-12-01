"""Tests for CashPilot-y2ap: cut cashpilot-ui memory peak.

Two drivers dominated the container's peak memory in cgroup profiling:
1. Full SQLite VACUUM rewrote the entire database into a temp file + page cache,
   spiking cgroup memory.peak by ~100 MiB on a 66 MiB DB. Switching to
   PRAGMA auto_vacuum = INCREMENTAL + PRAGMA incremental_vacuum eliminates that
   spike after at most a one-time conversion on legacy DBs.
2. Each cached collector created its own httpx.AsyncClient() with a fresh
   ssl.SSLContext (loading the full CA bundle per collector). Sharing one
   default SSLContext and bounding collector connection limits saves ~10-12 MiB
   of non-reclaimable anonymous RAM across 15 collectors.
"""

from __future__ import annotations

import asyncio
import sqlite3
import ssl
from unittest.mock import patch

import httpx

from app import database
from app.collectors.base import BaseCollector, EarningsResult
from app.collectors.bytelixir import BytelixirCollector


class _DummyCollector(BaseCollector):
    platform = "dummy"

    async def collect(self) -> EarningsResult:
        return EarningsResult(platform=self.platform, balance=0.0)


def _client_ssl_context(client: httpx.AsyncClient) -> ssl.SSLContext | None:
    pool = getattr(client._transport, "_pool", None)
    return getattr(pool, "_ssl_context", None)


class TestSharedSSLContext:
    def test_default_ssl_context_is_cached_singleton(self):
        from app import http_client

        ctx1 = http_client.default_ssl_context()
        ctx2 = http_client.default_ssl_context()
        assert isinstance(ctx1, ssl.SSLContext)
        assert ctx1 is ctx2

    def test_multiple_collectors_share_one_ssl_context_and_bounded_limits(self):
        from app import http_client

        c1 = _DummyCollector()
        c2 = _DummyCollector()
        bx = BytelixirCollector(session_cookie="abc")

        async def go():
            try:
                client1 = c1._get_client()
                client2 = c2._get_client()
                client_bx = bx._get_client()
                shared = http_client.default_ssl_context()
                assert _client_ssl_context(client1) is shared
                assert _client_ssl_context(client2) is shared
                assert _client_ssl_context(client_bx) is shared

                pool1 = client1._transport._pool
                assert pool1._max_connections <= 8
                assert pool1._max_keepalive_connections <= 2
            finally:
                await c1.close()
                await c2.close()
                await bx.close()

        asyncio.run(go())

    def test_explicit_verify_override_is_respected(self):
        from app import http_client

        custom = ssl.create_default_context()
        c = _DummyCollector()

        async def go():
            try:
                client = c._get_client(verify=custom)
                assert _client_ssl_context(client) is custom
                assert _client_ssl_context(client) is not http_client.default_ssl_context()
            finally:
                await c.close()

        asyncio.run(go())


class TestIncrementalVacuum:
    def test_new_db_uses_incremental_auto_vacuum(self, tmp_path):
        async def go():
            with (
                patch.object(database, "DB_DIR", tmp_path),
                patch.object(database, "DB_PATH", tmp_path / "test.db"),
            ):
                await database.init_db()
                conn = await database._get_db()
                try:
                    async with conn.execute("PRAGMA auto_vacuum") as cur:
                        mode = (await cur.fetchone())[0]
                    assert mode == 2  # INCREMENTAL
                finally:
                    await database.close_shared()

        asyncio.run(go())

    def test_incremental_vacuum_reclaims_free_pages_without_full_vacuum(self, tmp_path):
        async def go():
            with (
                patch.object(database, "DB_DIR", tmp_path),
                patch.object(database, "DB_PATH", tmp_path / "test.db"),
            ):
                await database.init_db()
                conn = await database._get_db()
                await conn.execute(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1500) "
                    "INSERT INTO health_events (slug, event, detail) SELECT 'hg', 'check_ok', printf('%0400d', i) FROM n"
                )
                await conn.commit()
                await conn.execute("DELETE FROM health_events")
                await conn.commit()
                async with conn.execute("PRAGMA freelist_count") as cur:
                    assert (await cur.fetchone())[0] > 0

                executed_sql: list[str] = []
                orig_connect = database.aiosqlite.connect

                class _SpyConn:
                    def __init__(self, inner):
                        self._inner = inner

                    async def __aenter__(self):
                        await self._inner.__aenter__()
                        return self

                    async def __aexit__(self, *args):
                        return await self._inner.__aexit__(*args)

                    def execute(self, sql, *args, **kwargs):
                        executed_sql.append(str(sql).strip().upper())
                        return self._inner.execute(sql, *args, **kwargs)

                    async def commit(self):
                        return await self._inner.commit()

                with patch.object(
                    database.aiosqlite, "connect", side_effect=lambda *a, **kw: _SpyConn(orig_connect(*a, **kw))
                ):
                    await database.vacuum_database()

                assert "VACUUM" not in executed_sql
                assert any(s.startswith("PRAGMA INCREMENTAL_VACUUM") for s in executed_sql)
                async with conn.execute("PRAGMA freelist_count") as cur:
                    assert (await cur.fetchone())[0] == 0
                await database.close_shared()

        asyncio.run(go())

    def test_legacy_auto_vacuum_none_db_converts_once_to_incremental(self, tmp_path):
        db_path = tmp_path / "legacy.db"
        # Create a legacy DB explicitly with auto_vacuum = NONE (0)
        raw = sqlite3.connect(str(db_path))
        raw.execute("PRAGMA auto_vacuum = NONE")
        raw.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, pad TEXT)")
        raw.executemany("INSERT INTO t (pad) VALUES (?)", [("x" * 500,) for _ in range(500)])
        raw.commit()
        raw.execute("DELETE FROM t")
        raw.commit()
        assert raw.execute("PRAGMA auto_vacuum").fetchone()[0] == 0
        assert raw.execute("PRAGMA freelist_count").fetchone()[0] > 0
        raw.close()

        async def go():
            with (
                patch.object(database, "DB_DIR", tmp_path),
                patch.object(database, "DB_PATH", db_path),
            ):
                await database.vacuum_database()

        asyncio.run(go())

        raw = sqlite3.connect(str(db_path))
        assert raw.execute("PRAGMA auto_vacuum").fetchone()[0] == 2  # converted to INCREMENTAL
        assert raw.execute("PRAGMA freelist_count").fetchone()[0] == 0
        raw.close()
