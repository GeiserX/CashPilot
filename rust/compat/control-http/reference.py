"""Private, offline ASGI process. check.py verifies the export before launch."""

import asyncio
import json
import os
import runpy
import sys
from base64 import urlsafe_b64encode
from contextlib import ExitStack, redirect_stdout
from datetime import datetime
from pathlib import Path
from unittest.mock import AsyncMock, Mock, patch

MEMORY = "file:control-replay?mode=memory&cache=shared"


def isolate(work):
    def offline(event, args):
        if event == "sqlite3.connect" and args[0] != MEMORY:
            raise PermissionError("Expected the shared in-memory database")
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
            "os.remove",
            "os.rename",
            "os.link",
            "os.symlink",
            "os.rmdir",
            "os.chmod",
            "os.truncate",
        }:
            raise PermissionError(event)
        if event == "open" and args[2] & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND):
            raise PermissionError("Filesystem writes disabled")
        if event == "os.mkdir" and Path(args[0]).resolve() != work:
            raise PermissionError(event)

    sys.addaudithook(offline)
    # Supply throwaway import-time defaults so the app need not create files.
    os.environ.update(
        CASHPILOT_DATA_DIR=str(work),
        CASHPILOT_FLEET_DIR=str(work / "fleet"),
        CASHPILOT_FLEET_PORT="off",
        CASHPILOT_ISOLATION="off",
        CASHPILOT_IP_CHECKS="off",
        CASHPILOT_IP_REPUTATION_URL="",
        CASHPILOT_METRICS_ENABLED="0",
        CASHPILOT_SECRET_KEY=os.urandom(32).hex(),
        CASHPILOT_API_KEY=os.urandom(32).hex(),
        CASHPILOT_ENCRYPTION_KEY=urlsafe_b64encode(os.urandom(32)).decode(),
        DOCKER_HOST=f"unix://{work}/absent.sock",
    )
    sys.path.insert(0, str(Path.cwd()))


def observations(stack, case, catalog, database, main, claims):
    def substitute(obj, name, value):
        stack.enter_context(patch.object(obj, name, value))

    if case.group == "claims":
        now = datetime.fromisoformat(case.fixture["now"])
        services = {s["slug"]: s for s in case.fixture.get("services", [])}
        used = set(case.fixture.get("in_use", []))
        substitute(claims, "_now", lambda: now)
        substitute(claims, "in_use", AsyncMock(return_value=used))
        substitute(main, "_obligations_now", AsyncMock(return_value=now))
        substitute(main, "_services_in_use", AsyncMock(return_value=used))
        substitute(main, "_credential_report", AsyncMock(return_value=[]))
        substitute(claims, "has_credentials", Mock(return_value=False))
        substitute(claims, "login_fingerprint", Mock(return_value=None))
        substitute(catalog, "get_services", lambda: list(services.values()))
        substitute(catalog, "get_service", services.get)

    if "custom_services" in case.fixture:
        definitions = case.fixture["custom_services"]
        rows = [{"slug": slug, "definition": value} for slug, value in sorted(definitions.items())]
        substitute(database, "list_custom_services", AsyncMock(return_value=rows))
        substitute(database, "get_custom_service", AsyncMock(side_effect=definitions.get))
        substitute(database, "custom_service_slugs", AsyncMock(return_value=set(definitions)))
        substitute(database, "delete_custom_service", AsyncMock(side_effect=definitions.__contains__))
    if "import_drafts" in case.fixture:
        drafts = case.fixture["import_drafts"]
        slugs = {d["slug"] for d in drafts}
        substitute(database, "list_import_drafts", AsyncMock(return_value=drafts))
        substitute(database, "delete_import_draft", AsyncMock(side_effect=slugs.__contains__))

    workers = case.fixture.get("workers", [])
    if workers:
        by_id = {w["id"]: w for w in workers}
        substitute(database, "list_workers", AsyncMock(return_value=workers))
        substitute(database, "get_worker", AsyncMock(side_effect=by_id.get))
        substitute(
            database,
            "get_worker_id",
            AsyncMock(side_effect=lambda cid: next((w["id"] for w in workers if w.get("client_id") == cid), None)),
        )
    if case.group == "worker-directory":
        # Bind the fake worker independently of the request body.
        state = "ok" if case.role == "worker" else "enroll"
        substitute(main, "_authenticate_worker_heartbeat", AsyncMock(return_value=state))
        substitute(database, "delete_worker", AsyncMock())


async def observe(cases):
    import aiosqlite
    import httpx

    from app import auth, catalog, database, main
    from app.routers import claims

    original = aiosqlite.connect

    def connect(path, **kwargs):
        if path != str(database.DB_PATH):
            raise PermissionError("Unexpected database")
        return original(MEMORY, uri=True, **kwargs)

    def unexpected(*args, **kwargs):
        raise AssertionError("Unexpected external operation")

    replies = []
    with (
        patch.object(aiosqlite, "connect", connect),
        patch.object(auth, "get_current_user") as user,
        patch.object(database, "get_config", AsyncMock(side_effect=lambda key=None: None if key else {})),
        patch.object(database, "set_config", AsyncMock()),
        patch.object(database, "save_custom_service", AsyncMock()),
        patch.object(database, "save_import_draft", AsyncMock()),
        patch.object(main, "_run_collection", Mock()) as collect,
        patch.object(main, "_spawn", Mock()) as spawn,
        patch.object(main, "_send_worker_deploy", unexpected),
        patch.object(main, "api_set_config", unexpected),
        patch.object(claims, "run_adapter", unexpected),
    ):
        client = httpx.AsyncClient(
            transport=httpx.ASGITransport(app=main.app),
            base_url="http://fixture.invalid",
            headers={"Accept-Language": "en", "Accept-Encoding": "identity", "Content-Type": "application/json"},
            trust_env=False,
        )
        try:
            # A named memory database also covers the second connection used by
            # forget_deployment_if_unchanged. Drop it after each successful write.
            initialize = True
            for case in cases:
                if initialize:
                    await database.init_db()
                    initialize = False
                user.return_value = {"uid": 1, "u": "fixture", "r": case.role} if case.role else None
                collect.reset_mock()
                spawn.reset_mock()
                with ExitStack() as stack:
                    observations(stack, case, catalog, database, main, claims)
                    headers = {"Range": case.byte_range} if case.byte_range else {}
                    response = await client.request(
                        case.method,
                        case.path,
                        content=case.request()["body"].encode(),
                        headers=headers,
                    )
                if case.group == "collection" and case.status == 200:
                    collect.assert_called_once_with()
                    spawn.assert_called_once_with(collect.return_value)
                else:
                    collect.assert_not_called()
                    spawn.assert_not_called()
                replies.append([response.status_code, response.headers.get("content-type"), response.content.decode()])
                if case.method not in ("GET", "HEAD") and response.is_success:
                    await database.close_shared()
                    initialize = True
        finally:
            await client.aclose()
            await database.close_shared()
    return replies


if __name__ == "__main__":
    here = Path(__file__).resolve().parent
    probes = runpy.run_path(str(here / "cases.py"))["select"](sys.argv[2], sys.argv[3])
    isolate(Path(sys.argv[1]).resolve(strict=True))
    with redirect_stdout(sys.stderr):
        responses = asyncio.run(observe(probes))
    json.dump(responses, sys.stdout, allow_nan=False)
