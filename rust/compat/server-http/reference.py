"""Private ASGI adapter for check.py. Run with the pinned server as cwd."""

import asyncio
import json
import os
import runpy
import sys
from contextlib import ExitStack, redirect_stdout
from datetime import datetime
from functools import partial
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch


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
            "os.exec",
            "os.posix_spawn",
            "os.fork",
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


def worker_reply(report, worker_id, method, path, *, timeout=30):
    """The synthetic worker boundary. The server still selects and judges the worker."""
    update = report["updates"]
    worker = update["worker"]
    if worker_id != report["id"]:
        raise AssertionError("Unexpected worker")
    if (method, path, timeout) == ("GET", "/api/update/info", 30):
        return {
            "compose_managed": bool(worker["working_dir"]),
            "working_dir": worker["working_dir"],
            "project": worker["project"],
            "worker_image": worker["image"],
            "ui_image": "",
            "updater_running": False,
            "docker_access": "socket",
            "proxy_policy_current": None,
            "proxy_policy_fix": None,
            "upgrade_lock": False,
        }
    if (method, path, timeout) == ("POST", "/api/update/self", 120):
        return {
            "status": "updating",
            "updater_id": update["helper"]["id"][:12],
            "working_dir": worker["working_dir"],
            "services": [worker["service"]],
        }
    raise AssertionError("Unexpected worker request")


def observations(stack, case, catalog, database, main, ipgeo):
    def replace(obj, name, value):
        stack.enter_context(patch.object(obj, name, value))

    fixture = case.fixture
    if case.path == "/api/collectors/meta":
        # Presence alone matters. No setting values are read or sent to Tower.
        saved = dict.fromkeys(fixture.get("configured_keys", []), True)
        replace(database, "get_config", AsyncMock(return_value=saved))
        replace(database, "get_deployments", AsyncMock(return_value=fixture.get("deployments", [])))
        replace(main, "_get_all_worker_containers", AsyncMock(return_value=fixture.get("containers", [])))
    if "custom_services" in fixture:
        replace(database, "get_custom_service", AsyncMock(side_effect=fixture["custom_services"].get))
    if case.group == "payout-registry" or "services" in fixture:
        services = fixture.get("services", [])
        if isinstance(services, dict):
            services = list(services.values())
        replace(catalog, "get_services", Mock(return_value=services))
        if services:
            replace(catalog, "get_service", {s["slug"]: s for s in services}.get)
    if "workers" in fixture:
        workers = fixture["workers"]
        replace(database, "list_workers", AsyncMock(return_value=workers))
        replace(database, "get_worker", AsyncMock(side_effect={w["id"]: w for w in workers}.get))
    if "config" in fixture:
        config = fixture["config"]
        replace(database, "get_config", AsyncMock(side_effect=lambda key=None: config.get(key) if key else config))
    if "obligations_today" in fixture:
        date = datetime.fromisoformat(fixture["obligations_today"])
        replace(main, "_obligations_now", AsyncMock(return_value=date))
    if "asn" in fixture:
        replace(ipgeo, "source_url", Mock(return_value="fixture"))
        replace(ipgeo, "status", Mock(return_value=fixture["asn"]))
    if "release" in fixture:
        replace(main.update_check, "_latest_tag", fixture["release"]["latest"])
        transport = partial(worker_reply, fixture["workers"][0])
        replace(main, "_proxy_to_worker", AsyncMock(side_effect=transport))
    if "env" in fixture:
        # Keep the temporary home and import-time settings out of the projection.
        replace(main, "os", SimpleNamespace(getenv=fixture["env"].get))
        replace(main.fleet_key, "env_key", Mock(return_value=""))


async def observe(cases):
    import httpx

    from app import auth, catalog, database, exchange_rates, ipgeo, main
    from app.routers import activity

    replies = []
    # Only replace module-local clock references. An empty Tower fixture uses
    # epoch zero for chart windows and treats never-fetched quotes as stale.
    epoch = SimpleNamespace(time=lambda: 0, monotonic=lambda: 0)
    stale = SimpleNamespace(time=lambda: exchange_rates.STALE_THRESHOLD + 1)
    with (
        patch.object(database, "DB_PATH", Path(":memory:")),
        patch.object(database, "get_config", AsyncMock(side_effect=lambda key=None: None if key else {})),
        patch.object(database, "set_config", AsyncMock()),
        patch.object(database, "add_audit_event", AsyncMock()),
        patch.object(database, "delete_activity", AsyncMock(return_value=0)),
        patch.object(database, "confirm_state_backup", AsyncMock()),
        patch.object(database, "clear_state_backup", AsyncMock()),
        patch.object(ipgeo, "download", Mock()) as download,
        patch.object(main, "_proxy_to_worker", AsyncMock(side_effect=AssertionError("Unexpected worker request"))),
        patch.object(main, "_refresh_image_update_bell", AsyncMock()),
        # Replace both the coroutine factory and the scheduler. No task is created.
        patch.object(main, "_run_image_updates", Mock()) as run,
        patch.object(main, "_spawn", Mock()) as spawn,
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
                    user.return_value = {"uid": 1, "u": "fixture", "r": case.role} if case.role else None
                    for mock in (run, spawn, download):
                        mock.reset_mock()
                    with ExitStack() as stack:
                        observations(stack, case, catalog, database, main, ipgeo)
                        response = await client.request(case.method, case.path, json=case.body)
                    if case.path == "/api/image-updates/run":
                        run.assert_called_once_with(force=True)
                        spawn.assert_called_once_with(run.return_value)
                    else:
                        run.assert_not_called()
                        spawn.assert_not_called()
                    if case.path == "/api/activity/asn/refresh":
                        download.assert_called_once_with()
                    else:
                        download.assert_not_called()
                    replies.append(
                        [response.status_code, response.headers.get("content-type"), response.content.decode()]
                    )
        finally:
            await database.close_shared()
    return replies


if __name__ == "__main__":
    # Only replay the checked-in cases, never arbitrary writes from stdin.
    checker = runpy.run_path(str(Path(__file__).with_name("check.py")))
    probes = checker["select"](sys.argv[2], sys.argv[3:])
    isolate(Path(sys.argv[1]).resolve(strict=True))
    with redirect_stdout(sys.stderr):
        responses = asyncio.run(observe(probes))
    json.dump(responses, sys.stdout, allow_nan=False)
