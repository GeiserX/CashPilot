"""Private ASGI process for check.py. The reference checkout is the working directory."""

import asyncio
import base64
import json
import os
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

ERRORS = {
    None: "",
    "connection": "connection failed",
    "preparation": "internal error preparing the heartbeat",
    "unauthorized": "authentication rejected (401)",
    "forbidden": "authentication rejected (403)",
}


def offline(event, args):
    # Permit asyncio's local socketpair, but no listeners, DNS, network or Unix socket connections.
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
        "sqlite3.connect",
    }:
        raise PermissionError(f"ASGI reference blocked {event}")


async def observe(client, case):
    from app import main, orchestrator, worker_api

    # Replace module bindings only. Patching time.monotonic globally would freeze asyncio too.
    now = 100_000
    clock = SimpleNamespace(monotonic=lambda: now)
    state = case["state"]
    request = case["request"]
    if case["service"] == "server":
        read = AsyncMock(return_value={})
        if not state["database_readable"]:
            read.side_effect = RuntimeError("synthetic read failure")
        with (
            patch.object(main, "scheduler", SimpleNamespace(running=state["scheduler_running"])),
            patch.object(main, "COLLECT_INTERVAL_MIN", state["collection_interval_minutes"]),
            patch.object(main, "time", clock),
            patch.object(main, "_last_collection_finished", now - state["collection_age_ms"] / 1000),
            patch.object(main.database, "get_config", read),
        ):
            return await client.request(**request)

    beat = state["heartbeat"]
    docker = state["docker"]
    ui = {"unconfigured": "", "refused": "http://ui.invalid", "configured": "https://ui.invalid"}
    since = now - docker["outage_ms"] / 1000 if docker["state"] == "unreachable" else None
    with (
        patch.object(worker_api, "WORKER_NAME", state["worker"]),
        patch.object(worker_api, "UI_URL", ui[beat["state"]]),
        patch.object(worker_api, "time", clock),
        patch.object(worker_api, "_last_heartbeat_ok", now - beat.get("last_success_age_ms", 0) / 1000),
        patch.object(worker_api, "_last_heartbeat", beat.get("last_heartbeat", "never")),
        patch.object(worker_api, "_consecutive_heartbeat_failures", beat.get("consecutive_failures", 0)),
        patch.object(worker_api, "_last_error", ERRORS[beat.get("error")]),
        patch.object(orchestrator, "time", clock),
        patch.object(orchestrator, "_docker_unreachable_since", since),
        patch.object(orchestrator, "proxied", return_value=docker.get("proxied", False)),
    ):
        return await client.request(**request)


async def capture(work, cases):
    import httpx
    from check import runtime_snapshot

    from app import main, worker_api
    from tests.route_enumeration import all_routes

    snapshot = runtime_snapshot(main.app, worker_api.app, all_routes())
    (work / "routes.json").write_text(json.dumps(snapshot, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    # ASGITransport sends HTTP scopes only. Neither app enters its lifespan.
    replies = {}
    for service, app in (("server", main.app), ("worker", worker_api.app)):
        transport = httpx.ASGITransport(app=app, client=("127.0.0.1", 12345))
        async with httpx.AsyncClient(transport=transport, base_url="http://127.0.0.1", trust_env=False) as client:
            for name, case in cases.items():
                if case["service"] == service:
                    response = await observe(client, case)
                    replies[name] = [response.status_code, dict(response.headers), response.content.decode()]
    (work / "replies.json").write_text(json.dumps(replies), encoding="utf-8")


if __name__ == "__main__":
    work = Path(sys.argv[1]).resolve(strict=True)
    sys.addaudithook(offline)
    os.environ.update(
        CASHPILOT_API_KEY="synthetic-fleet",
        CASHPILOT_SECRET_KEY="synthetic-session",
        CASHPILOT_ENCRYPTION_KEY=base64.urlsafe_b64encode(bytes(32)).decode(),
        CASHPILOT_DATA_DIR=str(work / "data"),
        CASHPILOT_FLEET_DIR=str(work / "fleet"),
        CASHPILOT_WORKER_NAME="test-worker",
        CASHPILOT_ISOLATION="off",
        CASHPILOT_FLEET_PORT="off",
        CASHPILOT_IP_CHECKS="off",
        CASHPILOT_IP_REPUTATION_URL="",
    )
    sys.path[:0] = [str(Path(__file__).resolve().parents[1] / "http"), str(Path.cwd())]
    asyncio.run(capture(work, json.load(sys.stdin)))
