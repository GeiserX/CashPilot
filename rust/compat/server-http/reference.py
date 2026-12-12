"""Private ASGI adapter for check.py. Run with the pinned server as cwd."""

import asyncio
import json
import os
import sys
from contextlib import nullcontext, redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch


def isolate(work):
    def offline(event, args):
        if event == "sqlite3.connect" and str(args[0]) != ":memory:":
            raise PermissionError("Only the in-memory fixture database is allowed")
        if event in {
            "socket.bind",
            "socket.connect",
            "socket.getaddrinfo",
            "socket.gethostbyaddr",
            "socket.gethostbyname",
            "socket.sendmsg",
            "socket.sendto",
            "subprocess.Popen",
            "os.system",
        }:
            raise PermissionError(event)

    sys.addaudithook(offline)
    os.environ.update(
        CASHPILOT_DATA_DIR=str(work),
        CASHPILOT_FLEET_DIR=str(work / "fleet"),
        CASHPILOT_FLEET_PORT="off",
        CASHPILOT_ISOLATION="off",
        CASHPILOT_IP_CHECKS="off",
        CASHPILOT_IP_REPUTATION_URL="",
        CASHPILOT_METRICS_ENABLED="0",
        DOCKER_HOST=f"unix://{work}/absent.sock",
    )
    sys.path.insert(0, str(Path.cwd()))


async def observe(cases):
    import httpx

    from app import auth, catalog, database, exchange_rates, main
    from app.routers import activity

    replies = []
    # Only replace module-local clock references. An empty Tower fixture uses
    # epoch zero for chart windows and treats never-fetched quotes as stale.
    epoch = SimpleNamespace(time=lambda: 0)
    stale = SimpleNamespace(time=lambda: exchange_rates.STALE_THRESHOLD + 1)
    with (
        patch.object(database, "DB_PATH", Path(":memory:")),
        patch.object(database, "get_config", AsyncMock(side_effect=lambda key=None: None if key else {})),
        patch.object(main, "time", epoch),
        patch.object(activity, "time", epoch),
        patch.object(exchange_rates, "time", stale),
        patch.object(auth, "get_current_user") as user,
    ):
        try:
            await database.init_db()
            db = await database._get_db()
            await db.execute("PRAGMA query_only = ON")
            async with httpx.AsyncClient(
                transport=httpx.ASGITransport(app=main.app),
                base_url="http://fixture.invalid",
                headers={"Accept-Language": "en"},
                trust_env=False,
            ) as client:
                for case in cases:
                    role = case["role"]
                    user.return_value = {"uid": 1, "u": "fixture", "r": role} if role else None
                    # The registry joins its own empty services observation.
                    # The catalog router uses the shipped service definitions.
                    with (
                        patch.object(catalog, "get_services", return_value=[])
                        if case["group"] == "payout-registry"
                        else nullcontext()
                    ):
                        response = await client.get(case["path"])
                    replies.append(
                        [response.status_code, response.headers.get("content-type"), response.content.decode()]
                    )
        finally:
            await database.close_shared()
    return replies


if __name__ == "__main__":
    isolate(Path(sys.argv[1]).resolve(strict=True))
    with redirect_stdout(sys.stderr):
        responses = asyncio.run(observe(json.load(sys.stdin)))
    json.dump(responses, sys.stdout, allow_nan=False)
