"""Private ASGI replay for check.py. The working directory is the pinned server checkout."""

import asyncio
import json
import os
import sys
from datetime import UTC, date, datetime, timedelta
from pathlib import Path
from unittest.mock import AsyncMock, patch


def isolate(work):
    def offline(event, args):
        if event == "sqlite3.connect" and str(args[0]) != str(work / "cashpilot.db"):
            raise PermissionError("Only the fixture database may be opened")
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


async def seed(case, now):
    from app import database

    await database.init_db()
    db = await database._get_db()
    stamp = now.strftime("%Y-%m-%d %H:%M:%S")
    await db.executemany(
        """INSERT INTO earnings (platform, source, date, balance, currency, fx_rate_usd, earned, created_at)
           VALUES (:platform, :source, :date, :balance, :currency, :fx_rate_usd, :earned, :stamp)""",
        [
            dict(row, date=(date(1970, 1, 1) + timedelta(days=row["day"])).isoformat(), stamp=stamp)
            for row in case["rows"]
        ],
    )
    await db.executemany(
        """INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, detected_at)
           VALUES ('fixture', :amount, :currency, :fx_rate_usd, :confirmed, :stamp)""",
        [dict(payment, stamp=stamp) for payment in case["payouts"] or []],
    )
    await db.commit()
    await db.execute("PRAGMA query_only = ON")

    # get_earnings_history uses SQLite's clock independently of datetime.now().
    def frozen_date(base, modifier):
        if base != "now" or not modifier.endswith(" days"):
            raise ValueError("unexpected SQLite date expression")
        return (now.date() + timedelta(days=int(modifier.removesuffix(" days")))).isoformat()

    await db.create_function("date", 2, frozen_date, deterministic=True)


async def observe(case):
    import httpx

    from app import auth, catalog, database, exchange_rates, main

    now = datetime.fromtimestamp(case["now"], UTC)

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return cls.fromtimestamp(case["now"], tz)

    count = case["active_services"]
    workers = AsyncMock(side_effect=RuntimeError("fixture worker read unavailable"))
    if count is not None:
        workers = AsyncMock(return_value=[{"status": "running"}] * count + [{"status": "stopped"}])
    nodes = AsyncMock(return_value={})
    if case["payouts"] is None:
        nodes.side_effect = RuntimeError("fixture payout read unavailable")
    services = case["services"]
    config = {f"{slug}_signup_bonus": svc["signup_bonus"] for slug, svc in services.items() if "signup_bonus" in svc}
    replies = []
    try:
        await seed(case, now)
        # Resolve a trusted viewer only in this process. Both route guards still run.
        with (
            patch.object(auth, "get_current_user", return_value={"uid": 1, "u": "fixture", "r": "viewer"}),
            patch.object(database, "datetime", Clock),
            patch.object(database, "get_config", AsyncMock(return_value=config)),
            patch.object(main, "_get_all_worker_containers", workers),
            patch.object(main, "_node_totals", nodes),
            patch.object(catalog, "get_service", services.get),
            patch.object(exchange_rates, "_crypto_usd", case["crypto_usd"]),
            patch.object(exchange_rates, "_fiat_rates", case["fiat"]),
        ):
            transport = httpx.ASGITransport(app=main.app)
            async with httpx.AsyncClient(
                transport=transport, base_url="http://fixture.invalid", trust_env=False
            ) as client:
                for path in case["requests"]:
                    response = await client.get(path, headers={"Accept-Language": "en"})
                    replies.append([response.status_code, response.headers["content-type"], response.content.decode()])
    finally:
        await database.close_shared()
    return replies


if __name__ == "__main__":
    work = Path(sys.argv[1]).resolve(strict=True)
    isolate(work)
    (work / "responses.json").write_text(json.dumps(asyncio.run(observe(json.load(sys.stdin)))), encoding="utf-8")
