"""Run the pinned notification handlers in a fresh process, without ASGI lifespan."""

import asyncio
import json
import os
import sys
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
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
    from app import database, main, notify_prefs

    await database.init_db()
    db = await database._get_db()
    await db.executemany(
        """INSERT INTO alerts (kind, subject, message, category, created_at)
           VALUES (:kind, :subject, :message, :category, :created_at)""",
        case["alerts"],
    )
    await db.commit()
    if case["succeeded"] is not None:
        await database.record_collection_attempt(case["succeeded"])

    # Config writes and audit defaults use SQLite's clock, independent of main.datetime.
    def frozen_datetime(value):
        if value != "now":
            raise ValueError("unexpected SQLite clock expression")
        return now.strftime("%Y-%m-%d %H:%M:%S")

    await db.create_function("datetime", 1, frozen_datetime)
    notify_prefs.load(await database.get_config(notify_prefs.CONFIG_KEY))
    await main._warm_collector_alerts()
    await main._refresh_activity_bell()


async def observe(case):
    import httpx

    from app import auth, database, main, notify

    now = datetime.fromisoformat(case["now"])

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return cls.fromtimestamp(now.timestamp(), tz)

    replies = []
    try:
        with (
            patch.object(main, "datetime", Clock),
            # Replace only main's binding. The event loop still needs a running monotonic clock.
            patch.object(main, "time", SimpleNamespace(monotonic=lambda: 10000)),
            patch.object(main, "_last_collection_finished", 10000 - case["age"]),
            patch.object(main, "COLLECT_INTERVAL_MIN", case["interval"]),
            patch.object(main, "_reminder_bell", AsyncMock(return_value=[])),
            patch.object(notify, "send", side_effect=AssertionError("unexpected delivery")) as delivery,
            patch.object(auth, "get_current_user") as current_user,
        ):
            await seed(case, now)
            async with httpx.AsyncClient(
                transport=httpx.ASGITransport(app=main.app), base_url="http://fixture.invalid", trust_env=False
            ) as client:
                for probe in case["requests"]:
                    current_user.return_value = {"uid": 7, "u": "fixture", "r": probe["role"]}
                    response = await client.request(
                        probe["method"],
                        probe["path"],
                        content=probe["body"].encode(),
                        headers={"Accept-Language": "en", "Content-Type": "application/json"},
                    )
                    replies.append([response.status_code, response.headers["content-type"], response.content.decode()])
            delivery.assert_not_called()
    finally:
        await database.close_shared()
    return replies


if __name__ == "__main__":
    work = Path(sys.argv[1]).resolve()
    work.mkdir(mode=0o700)
    isolate(work)
    (work / "responses.json").write_text(json.dumps(asyncio.run(observe(json.load(sys.stdin)))), encoding="utf-8")
