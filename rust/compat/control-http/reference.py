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


def unexpected(*args, **kwargs):
    raise AssertionError("Unexpected external operation")


def lifecycle_transport(worker):
    """Only the external worker boundary. The server still selects the worker,
    translates each request, records its result and applies its log policy.
    """
    copies = {c["instance"]: c for c in worker["lifecycle"]["sample"]["copies"]}

    async def send(worker_id, method, path, *, params=None, timeout=None, headers=None):
        if worker_id != worker["id"] or headers or worker["status"] != "online":
            raise AssertionError("Unexpected worker dispatch")
        params = dict(params or {})
        copy = copies[int(params.pop("instance", 1))]
        base = "/api/containers/sample"
        if method == "GET" and path == base + "/logs":
            lines = params.pop("lines")
            if params or not 1 <= lines <= 1000:
                raise AssertionError("Unexpected log parameters")
            text = "".join(chunk["text"] for chunk in copy["logs"])
            return {"logs": "".join(text.splitlines(keepends=True)[-lines:])}
        if params:
            raise AssertionError("Unexpected lifecycle flags")
        if method == "POST" and path.startswith(base + "/"):
            action = path.removeprefix(base + "/")
            return {"status": {"start": "started", "stop": "stopped", "restart": "restarted"}[action]}
        if method == "DELETE" and path == base:
            # No volumes, identities or routed copies in this inventory.
            result = {
                "status": "removed",
                "container": copy["name"],
                "deleted_volumes": [],
                "failed_volumes": [],
                "replaced_volumes": [],
                "unverified_volumes": [],
                "unread_volumes": [],
            }
            extras = [c["name"] for i, c in copies.items() if i > 1]
            if extras:
                result["extra_instances"] = extras
            return result
        raise AssertionError("Unexpected worker operation")

    return send


async def claim_observations(stack, fixture, database, claims):
    # Only one synthetic generation exists. The numeric labels are Tower's
    # representation of equality, never stored as login or fingerprint data.
    observation = fixture["observations"]["sample"]
    row = dict(fixture["seed"]["claim_state"]["sample"])
    for field in ("account", "status_account"):
        if row.pop(field, observation["account"]) != observation["account"]:
            raise AssertionError("Unexpected claim generation")
    if row:
        await database.set_claim_state("sample", **row)
    stack.enter_context(
        patch.object(claims.claim_adapters, "has_adapter", lambda slug: slug == "sample" and observation["adapter"])
    )
    stack.enter_context(
        patch.object(
            claims, "has_credentials", lambda slug, config: slug == "sample" and observation["account"] is not None
        )
    )
    if outcome := observation["status"]:
        # Keep run_adapter, store_status and the handler's second evaluation.
        # Only the adapter factory changes. There is no claim operation.
        adapter = Mock(spec_set=["status", "close"])
        adapter.status = AsyncMock(return_value=claims.claim_adapters.Outcome(**outcome))
        adapter.close = AsyncMock()
        stack.enter_context(
            patch.object(claims.claim_adapters, "build", lambda slug, config: {"sample": adapter}[slug])
        )
        stack.callback(adapter.status.assert_awaited_once_with)
        stack.callback(adapter.close.assert_awaited_once_with)


def deployment_observations(stack, fixture, database, main):
    if "deploy_observations" in fixture:
        [observed] = fixture["deploy_observations"]
        [draft] = fixture["import_drafts"]
        if draft["keys"] or observed["slug"] != draft["slug"]:
            raise AssertionError("Expected the empty public draft on the observed worker")
        slug = draft["slug"]
        target = observed["worker_id"]
        stack.enter_context(
            patch.object(database, "get_import_draft", AsyncMock(side_effect={slug: {**draft, "env": {}}}.get))
        )
    else:
        [worker] = [w for w in fixture["workers"] if "observations" in w]
        [(slug, observed)] = worker["observations"].items()
        target = worker["id"]

    # The catalog, deploy checks and response construction stay in main.
    # Discard the plan at the worker and storage boundaries without serializing it.
    events = []

    async def send(worker_id, slug, spec, **kwargs):
        events.append(("send", worker_id, slug))
        return {"container_id": observed["container_id"]}

    async def save(*, worker_id, slug, container_id, spec):
        if container_id != observed["container_id"]:
            raise AssertionError("Unexpected deployment record")
        events.append(("save", worker_id, slug))

    def verify_dispatch():
        if events != [("send", target, slug), ("save", target, slug)]:
            raise AssertionError("Unexpected deployment dispatch or persistence")

    stack.enter_context(patch.object(main, "_send_worker_deploy", send))
    stack.enter_context(patch.object(main, "_proxy_to_worker", unexpected))
    stack.enter_context(patch.object(main, "_register_device", unexpected))
    stack.enter_context(patch.object(database, "save_deployment", save))
    stack.callback(verify_dispatch)


async def observations(stack, case, catalog, database, main, claims):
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
        if "observations" in case.fixture:
            await claim_observations(stack, case.fixture, database, claims)
        if not case.fixture.get("observations", {}).get("sample", {}).get("status"):
            substitute(claims, "run_adapter", unexpected)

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
        if "lifecycle" in workers[0]:
            transport = AsyncMock(side_effect=lifecycle_transport(workers[0]))
            substitute(main, "_proxy_to_worker", transport)
            stack.callback(transport.assert_awaited_once)
        if "proxied_copies" in case.fixture:
            substitute(main, "_proxy_to_worker", unexpected)
            records = {(d["slug"], d["worker_id"]): d["spec"] for d in case.fixture["deployments"]}
            substitute(
                database,
                "get_deployment_spec",
                AsyncMock(side_effect=lambda slug, worker_id: records.get((slug, worker_id))),
            )
            substitute(database, "list_proxied_copies", AsyncMock(return_value=case.fixture["proxied_copies"]))
    if case.group == "worker-directory":
        # Bind the fake worker independently of the request body.
        state = "ok" if case.role == "worker" else "enroll"
        substitute(main, "_authenticate_worker_heartbeat", AsyncMock(return_value=state))
        substitute(database, "delete_worker", AsyncMock())
    deploy = "deploy_observations" in case.fixture or any("observations" in w for w in workers)
    if deploy:
        deployment_observations(stack, case.fixture, database, main)
    return deploy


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
        patch.object(claims.claim_adapters, "build", unexpected),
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
                    deploy = await observations(stack, case, catalog, database, main, claims)
                    headers = {"Range": case.byte_range} if case.byte_range else {}
                    response = await client.request(
                        case.method,
                        case.path,
                        content=case.request()["body"].encode(),
                        headers=headers,
                    )
                if (case.group == "collection" and case.status == 200) or deploy:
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
