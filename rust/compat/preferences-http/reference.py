"""Private ASGI adapter for check.py. Use only in a disposable fixture directory."""

import asyncio
import json
import os
import sys
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch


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


async def observe(probes):
    import httpx

    from app import auth, database, main, notify

    now = None

    def timestamp(value):
        if value != "now" or now is None:
            raise ValueError("Unexpected SQLite time expression")
        return now

    replies = []
    try:
        with (
            patch.object(auth, "get_current_user") as user,
            # Replace the coroutine factory as well as its scheduler. Neither
            # a background task nor an unawaited coroutine should be created.
            patch.object(main, "_run_collection", Mock()) as collect,
            patch.object(main, "_spawn") as spawn,
            patch.object(notify, "send", side_effect=AssertionError("Unexpected delivery")) as send,
        ):
            await database.init_db()
            db = await database._get_db()
            await db.executescript(Path(__file__).with_name("seed.sql").read_text(encoding="utf-8"))
            await db.commit()
            await db.create_function("datetime", 1, timestamp)
            async with httpx.AsyncClient(
                transport=httpx.ASGITransport(app=main.app),
                base_url="http://fixture.invalid",
                headers={"Accept-Language": "en", "Content-Type": "application/json"},
                trust_env=False,
            ) as client:
                for probe in probes:
                    collect.reset_mock()
                    spawn.reset_mock()
                    now = probe["now"]
                    caller = probe["caller"]
                    user.return_value = None
                    if caller is not None:
                        uid, role = caller
                        user.return_value = {"uid": uid, "u": f"fixture-{uid}", "r": role}
                    response = await client.request(probe["method"], probe["path"], content=probe["body"].encode())
                    intent = None
                    if collect.called:
                        collect.assert_called_once_with()
                        spawn.assert_called_once_with(collect.return_value)
                        intent = caller[0]
                    else:
                        spawn.assert_not_called()
                    replies.append(
                        [response.status_code, response.headers["content-type"], response.content.decode(), intent]
                    )
            send.assert_not_called()
    finally:
        await database.close_shared()
    return replies


if __name__ == "__main__":
    work = Path(sys.argv[1]).resolve()
    work.mkdir(mode=0o700)
    isolate(work)
    with redirect_stdout(sys.stderr):
        replies = asyncio.run(observe(json.load(sys.stdin)))
    json.dump(replies, sys.stdout, allow_nan=False)
