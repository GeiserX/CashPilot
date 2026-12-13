"""Private ASGI adapter. Run only through check.py in the pinned checkout."""

import asyncio
import json
import os
import sqlite3
import sys
from contextlib import redirect_stdout
from datetime import datetime, timedelta
from pathlib import Path
from unittest.mock import AsyncMock, patch

MEMORY = "file:payout-replay?mode=memory&cache=shared"
SERVICES = {
    "demo": {"cashout": {"currency": "USD", "min_amount": 25, "min_after_first": 12.5}},
    "points": {
        "cashout": {"currency": "NEW", "currency_aliases": ["OLD"], "prefer_payout_currency": True, "min_amount": 20}
    },
}


def isolate(work):
    def offline(event, args):
        if event == "sqlite3.connect" and args[0] != MEMORY:
            raise PermissionError("Only the named memory database may be opened")
        if event in {
            "socket.bind",
            "socket.connect",
            "socket.getaddrinfo",
            "socket.gethostbyname",
            "socket.gethostbyaddr",
            "socket.sendto",
            "socket.sendmsg",
            "subprocess.Popen",
            "os.system",
        }:
            raise PermissionError(event)

    sys.addaudithook(offline)
    os.environ.update(
        CASHPILOT_DATA_DIR=str(work),
        CASHPILOT_FLEET_DIR=str(work / "fleet"),
        CASHPILOT_ISOLATION="off",
        CASHPILOT_FLEET_PORT="off",
        CASHPILOT_IP_CHECKS="off",
        CASHPILOT_IP_REPUTATION_URL="",
        CASHPILOT_METRICS_ENABLED="0",
        DOCKER_HOST=f"unix://{work}/absent.sock",
    )
    sys.path.insert(0, str(Path.cwd()))


def memory_connections(path, instant):
    import aiosqlite

    original = aiosqlite.connect

    def timestamp(base):
        if base != "now":
            raise ValueError("Unexpected SQLite datetime expression")
        return instant.strftime("%Y-%m-%d %H:%M:%S")

    def cutoff(base, modifier):
        if base != "now" or not modifier.endswith(" days"):
            raise ValueError("Unexpected SQLite date expression")
        return (instant.date() + timedelta(days=int(modifier.removesuffix(" days")))).isoformat()

    # Manual writes open a private transaction on a second connection. Keep the
    # handler's BEGIN IMMEDIATE, rollback and commit, and freeze both SQL clocks.
    class FrozenConnection(sqlite3.Connection):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            if self.execute("PRAGMA database_list").fetchone()[2]:
                raise RuntimeError("Expected a memory database")
            self.create_function("datetime", 1, timestamp)
            self.create_function("date", 2, cutoff)

    def connect(database, **kwargs):
        if database != str(path):
            raise PermissionError("Unexpected SQLite path")
        return original(MEMORY, uri=True, factory=FrozenConnection, **kwargs)

    return patch.object(aiosqlite, "connect", connect)


async def observe(case, work):
    import httpx

    from app import auth, catalog, database, exchange_rates, main

    instant = datetime.fromisoformat(case["now"])

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return cls.fromtimestamp(instant.timestamp(), tz)

    replies = []
    with (
        memory_connections(work / "cashpilot.db", instant),
        patch.object(main, "datetime", Clock),
        patch.object(database, "datetime", Clock),
        patch.object(catalog, "get_service", SERVICES.get),
        patch.object(main, "_node_totals", AsyncMock(return_value={})),
        patch.object(exchange_rates, "_crypto_usd", case["crypto_usd"]),
        patch.object(exchange_rates, "_fiat_rates", case["fiat"]),
        patch.object(auth, "get_current_user") as user,
    ):
        try:
            await database.init_db()
            db = await database._get_db()
            await db.executescript(Path(__file__).with_name("seed.sql").read_text(encoding="utf-8"))
            await db.commit()
            async with httpx.AsyncClient(
                transport=httpx.ASGITransport(app=main.app),
                base_url="http://fixture.invalid",
                headers={"Accept-Language": "en", "Content-Type": "application/json"},
                trust_env=False,
            ) as client:
                for step in case["requests"]:
                    role = step["role"]
                    user.return_value = {"uid": 1, "u": "fixture", "r": role} if role else None
                    response = await client.request(step["method"], step["path"], content=step["body"].encode())
                    replies.append([response.status_code, response.headers["content-type"], response.content.decode()])
        finally:
            await database.close_shared()
    return replies


if __name__ == "__main__":
    work = Path(sys.argv[1]).resolve(strict=True)
    isolate(work)
    with redirect_stdout(sys.stderr):
        replies = asyncio.run(observe(json.load(sys.stdin), work))
    json.dump(replies, sys.stdout, allow_nan=False)
