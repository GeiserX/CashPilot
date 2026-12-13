"""Private ASGI adapter. check.py runs this in the trusted Python checkout."""

import asyncio
import json
import runpy
import sqlite3
import sys
from contextlib import redirect_stdout
from datetime import date
from functools import partial
from pathlib import Path
from unittest.mock import patch

CONTROL = runpy.run_path(str(Path(__file__).resolve().parents[1] / "control-http/reference.py"))


def memory_connections(path):
    import aiosqlite

    original = aiosqlite.connect

    class ReadOnly(sqlite3.Connection):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.execute("PRAGMA query_only = ON")

    def connect(database, **kwargs):
        # The two export cursors normally open separate read-only file URIs.
        if database == path.resolve().as_uri() + "?mode=ro" and kwargs.pop("uri", False):
            kwargs["factory"] = ReadOnly
        elif database != str(path):
            raise PermissionError("Unexpected SQLite database")
        return original(CONTROL["MEMORY"], uri=True, **kwargs)

    return patch.object(aiosqlite, "connect", connect)


async def seed(case):
    from app import database

    await database.init_db()
    db = await database._get_db()
    await db.executemany(
        """INSERT INTO earnings (platform, date, balance, currency, earned, fx_rate_usd)
           VALUES (:platform, :date, :balance, :currency, :earned, :fx_rate_usd)""",
        case["rows"],
    )
    await db.executemany(
        """INSERT INTO payouts (platform, detected_at, amount, currency, fx_rate_usd, method, confirmed)
           VALUES (:platform, :detected_at, :amount, :currency, :fx_rate_usd, :method, :confirmed)""",
        case["payouts"],
    )
    await db.commit()
    await db.execute("PRAGMA query_only = ON")


def caller(role):
    if role is None:
        return None
    if role == "admin":
        return {"uid": 0, "u": "api", "r": "owner"}
    return {"uid": 7, "u": "fixture", "r": role}


async def observe(case):
    import httpx

    from app import auth, catalog, database, income_export, main

    services = {
        slug: {
            "category": meta["category"],
            "collector": {"accrual": "pool"} if meta["pool"] else {},
        }
        for slug, meta in case["services"].items()
    }

    def quotes(request):
        # Exercise the reference's parser and coverage checks without leaving HTTPX.
        if request.url.host != "api.frankfurter.dev" or request.url.params["from"] != "USD":
            raise AssertionError("Unexpected quote request")
        currency = request.url.params["to"]
        if currency not in case["fx"]:
            return httpx.Response(404)
        start, end = request.url.path.rsplit("/", 1)[1].split("..")
        # Like Frankfurter: the latest quote on or before the start, then the quotes through the end.
        table = case["fx"][currency]
        opening = max((day for day in table if day <= start), default=start)
        rates = {day: {currency: value} for day, value in table.items() if opening <= day <= end}
        return httpx.Response(200, json={"base": "USD", "rates": rates})

    events = []

    async def audit(action, target, outcome, *, actor, detail):
        events.append([action, target, outcome, actor["u"], actor["uid"], detail])
        if case["fail_audit"]:
            raise RuntimeError("fixture audit unavailable")

    replies = []
    try:
        transport = httpx.ASGITransport(app=main.app, raise_app_exceptions=not case["fail_audit"])
        offline_client = partial(httpx.AsyncClient, transport=httpx.MockTransport(quotes), trust_env=False)
        async with httpx.AsyncClient(
            transport=transport,
            base_url="http://fixture.invalid",
            headers={"Accept-Language": "en", "Accept-Encoding": "identity"},
            trust_env=False,
        ) as client:
            with (
                memory_connections(database.DB_PATH),
                patch.object(httpx, "AsyncClient", offline_client),
                patch.object(auth, "get_current_user") as user,
                patch.object(
                    income_export,
                    "utc_today",
                    return_value=date.fromisoformat(case["today"]),
                ),
                patch.object(catalog, "get_service", services.get),
                patch.object(database, "add_audit_event", audit),
            ):
                await seed(case)
                for probe in case["requests"]:
                    user.return_value = caller(probe["role"])
                    events.clear()
                    response = await client.get(probe["path"])
                    replies.append(
                        {
                            "status": response.status_code,
                            "type": response.headers.get("content-type"),
                            "disposition": response.headers.get("content-disposition"),
                            "cache": response.headers.get("cache-control"),
                            "body": response.content.decode("utf-8"),
                            "audit": events.copy(),
                        }
                    )
    finally:
        await database.close_shared()
    return replies


if __name__ == "__main__":
    CONTROL["isolate"](Path(sys.argv[1]).resolve(strict=True))
    with redirect_stdout(sys.stderr):
        replies = asyncio.run(observe(json.load(sys.stdin)))
    json.dump(replies, sys.stdout, allow_nan=False)
