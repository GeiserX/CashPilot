"""Private ASGI child. The checker verifies the pinned source before launching."""

import asyncio
import json
import os
import runpy
import sys
from contextlib import ExitStack, asynccontextmanager, contextmanager, redirect_stdout
from datetime import UTC, datetime
from functools import partial
from io import BytesIO
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

HERE = Path(__file__).resolve().parent
CONTROL = runpy.run_path(str(HERE.parent / "control-http/reference.py"))
CASES = runpy.run_path(str(HERE / "cases.py"))


def unexpected(*args, **kwargs):
    raise AssertionError("Unexpected external operation")


@contextmanager
def sample_schema(app, fixture):
    if "schema" not in fixture:
        yield
        return

    from fastapi import APIRouter, Response
    from fastapi.openapi.utils import get_openapi

    from app.routers import api_docs

    # Only the choice of inventory is shared. Generate the document independently
    # with FastAPI, including the reference router's two hidden GETs.
    router = APIRouter()
    if "/api/sample" in fixture["schema"]["paths"]:

        @router.get(
            "/api/sample",
            operation_id="sample",
            summary="Sample observation",
            status_code=204,
            response_class=Response,
            response_description="No sample",
            openapi_extra={"x-sample": {"labels": ["zeta", "alpha"], "enabled": False}},
        )
        async def sample():
            raise AssertionError("Schema metadata only")

    generate = partial(
        get_openapi,
        title="Sample",
        version="1",
        openapi_version="3.1.0",
        routes=[*api_docs.router.routes, *router.routes],
    )
    with patch.object(app, "openapi", generate):
        yield


def applied_report(facts):
    from app import lan_fence

    # Project a previously observed state. Never call enable() or apply_fence().
    if facts["applied"] is not True:
        raise AssertionError("Expected an applied observation")
    inventory = [
        SimpleNamespace(name=row["name"], labels={}, status="running" if row["running"] else "exited")
        for row in facts["outside"]
    ]
    state = {"mode": lan_fence.MODE_ON, "network": lan_fence.NETWORK_NAME}
    with (
        patch.object(lan_fence, "_state", state),
        patch.object(lan_fence, "time", SimpleNamespace(time=lambda: facts["applied_at"])),
    ):
        lan_fence._set_fence("applied", {"backend": facts["backend"]})
        lan_fence._set_outside(inventory)
        return lan_fence.status()


def isolation_report(facts):
    from app import isolation_check as check

    # Use the pinned aggregator. Supply no machine, interfaces, addresses or probes.
    inventory = SimpleNamespace(containers=SimpleNamespace(list=lambda **kwargs: []))
    with (
        patch.object(check.lan_fence, "effective_network", return_value=("legacy", None)),
        patch.object(check, "ipv6_findings", return_value=[]),
        patch.object(check, "host_netns_findings", return_value=facts["findings"]),
        patch.object(check, "placement_findings", return_value=[]),
        patch.object(check, "read_node_firewall", return_value=None),
        patch.object(check, "_probe", return_value=facts.get("reason", "")),
    ):
        return check._run(inventory)


def runtime_report(facts):
    from app import gvisor_check as check

    rows = facts["observations"]
    runtimes = [{"name": row["name"], "gvisor": True, "hostnet": True} for row in rows]
    # The passing sample only needs a release label and a Boolean observation.
    # judge() constructs its explanations independently of the Tower fixture.
    probes = [
        {"error": row["error"]} if "error" in row else {"release": "gvisor" if row["kernel"] else "", "dns": row["dns"]}
        for row in rows
    ]
    with (
        patch.object(check, "DNS_NAME", "fixture"),
        patch.object(check, "datetime", SimpleNamespace(now=lambda tz: datetime.fromtimestamp(0, tz))),
        patch.object(check.layers, "daemon_runtimes", return_value=runtimes),
        patch.object(check.orchestrator, "proxied", return_value=False),
        patch.object(check.lan_fence, "effective_network", return_value=("legacy", None)),
        patch.object(check.orchestrator, "helper_image", return_value="fixture"),
        patch.object(check.orchestrator, "container_dns", return_value=None),
        patch.object(check, "_probe", side_effect=probes),
    ):
        return check._run(None)


@asynccontextmanager
async def report_client(workers, timeout):
    import httpx

    async def post(path, **kwargs):
        facts = workers[7]["isolation"]
        if (path, timeout) == ("/api/isolation", 60):
            body = kwargs["json"]
            if not isinstance(body, dict) or set(body) != {"enable"} or body["enable"] is not True:
                raise AssertionError("Unexpected isolation input")
            return httpx.Response(200, json=applied_report(facts["enable"]))
        if kwargs["json"] is not None:
            raise AssertionError("Unexpected worker input")
        if (path, timeout) == ("/api/isolation-check", 120):
            report = isolation_report(facts["check"])
        elif (path, timeout) == ("/api/layers/gvisor-check", 180):
            report = runtime_report(facts["gvisor"])
        elif (path, timeout) == ("/api/secure-vm/selftest", 15):
            # Only the server proxy is under comparison. The worker's observed
            # acknowledgement ends the exchange before any host interaction.
            if facts["selftest"]["accepted"] is not True:
                raise AssertionError("Unexpected self-test observation")
            report = {"status": "asked"}
        else:
            raise AssertionError("Unexpected worker operation")
        return httpx.Response(200, json=report)

    yield SimpleNamespace(post=post)


async def seed(database, fixture):
    # Only public columns exist. The pinned list, update, delete and tariff SQL
    # run unchanged, including the tariff transaction's independent connection.
    db = await database._get_db()
    await db.execute("CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT, role TEXT, created_at TEXT)")
    await db.execute("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT)")
    await db.executemany("INSERT INTO users VALUES (:id, :username, :role, :created_at)", fixture.get("users", []))
    await db.executemany("INSERT INTO config (key, value) VALUES (?, ?)", list(fixture.get("config", {}).items()))
    await db.commit()


def restore_worker(row):
    info = {"features": row.get("features", [])}
    if row.get("android"):
        info["os"] = "Android"
    if row.get("desktop"):
        info["device_type"] = "desktop"
    containers = [{"slug": slug, "status": "running"} for slug in row.get("runs", [])]
    return {
        "id": row["id"],
        "name": row.get("name"),
        "status": row.get("status"),
        "system_info": json.dumps(info),
        "containers": json.dumps(containers),
    }


@contextmanager
def restore_storage(scenario):
    """One virtual staging slot. Keep both handlers and the entire preview calculation."""
    import aiosqlite

    from app import database, main

    for step in scenario.steps:
        if step.method != "POST" or step.role != "owner":
            raise AssertionError("Expected an owner metadata probe")
        if step.path == "/api/restore/upload" and step.body is None:
            continue
        body = step.body or {}
        if (
            step.path != "/api/restore"
            or set(body) != {"upload_id", "worker_id"}
            or body["upload_id"] != "simulation-1"
            or type(body["worker_id"]) is not int
        ):
            raise AssertionError("Expected a public restore selection")

    upload = scenario.fixture["upload"]
    sample = CASES["public_sample"](upload["slug"])
    staged = BytesIO()
    path = os.path.join(main._restore_dir(), "simulation-1")

    async def stream(request):
        if await request.body():
            raise AssertionError("Only empty metadata requests are allowed")
        yield sample

    def header(filename):
        if filename != path or not staged.closed:
            raise AssertionError("Expected the closed virtual staging slot")
        return {"mode": upload["mode"], "metadata": {"slug": upload["slug"]}}

    async def records(sha256, slug=None, origins=None):
        rows = []
        for row in scenario.fixture.get("ledger", []):
            own = row["sha256"] == sha256
            if own or (row["slug"] == slug and row["origin"] in (origins or set())):
                when = datetime.fromtimestamp(row["first_seen"], UTC).strftime("%Y-%m-%d %H:%M:%S")
                rows.append({**row, "file": own, "here": None, "first_seen": when})
        return rows

    # Replace module-local dependencies only. No file, timer or database is opened.
    storage = SimpleNamespace(
        path=os.path,
        O_WRONLY=os.O_WRONLY,
        O_CREAT=os.O_CREAT,
        O_EXCL=os.O_EXCL,
        makedirs=Mock(),
        open=Mock(return_value=staged),
        fdopen=lambda fd, mode: fd,
        remove=unexpected,
    )
    timer = Mock()
    clock = SimpleNamespace(get_running_loop=lambda: SimpleNamespace(call_later=timer))
    labels = SimpleNamespace(token_urlsafe={16: "sample", 18: "simulation-1"}.__getitem__)
    with ExitStack() as stack:
        for name, value in {
            "os": storage,
            "asyncio": clock,
            "secrets": labels,
            "_restore_sweep": Mock(),
            "_restore_uploads": {},
            "_restore_receiving": set(),
            "_restore_inflight": set(),
            "_RestoreStream": stream,
            "_read_bundle_header": header,
            "require_step_up": unexpected,
            "_deploy": unexpected,
        }.items():
            stack.enter_context(patch.object(main, name, value))
        stack.enter_context(patch.object(aiosqlite, "connect", unexpected))
        stack.enter_context(patch.object(database, "get_deployment_spec", AsyncMock(return_value=None)))
        stack.enter_context(patch.object(database, "backup_records", records))
        stack.enter_context(patch.object(database, "add_audit_event", AsyncMock(return_value=None)))
        yield
        storage.open.assert_called_once_with(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        timer.assert_called_once_with(main.RESTORE_UPLOAD_TTL, main._restore_expire, "simulation-1")


@asynccontextmanager
async def scenario_storage(scenario):
    import aiosqlite

    from app import collectors, database, main

    if scenario.group == "restore" and scenario.fixture.get("simulation") is True:
        with restore_storage(scenario):
            yield
        return

    if not any(
        step.path == "/api/credentials/health" or step.path.startswith("/api/config/") for step in scenario.steps
    ):
        try:
            await seed(database, scenario.fixture)
            yield
        finally:
            await database.close_shared()
        return

    # Keep the reference report and clear handlers, but never open storage.
    if scenario.fixture != {"services": [{"slug": "sample", "fields": [{"name": "slot"}]}]}:
        raise AssertionError("Expected an empty synthetic service")

    async def observe_clear(keys):
        if keys != ["sample_slot", "sample_signup_bonus"]:
            raise AssertionError("Unexpected settings selection")

    with ExitStack() as stack:
        stack.enter_context(patch.object(collectors, "_COLLECTOR_ARGS", {"sample": ["slot"]}))
        stack.enter_context(patch.object(main, "_collector_alerts", []))
        stack.enter_context(patch.object(database, "get_config_updated_at", AsyncMock(return_value={})))
        stack.enter_context(patch.object(database, "get_config", AsyncMock(return_value={})))
        stack.enter_context(patch.object(database, "delete_config_keys", observe_clear))
        stack.enter_context(patch.object(database, "get_deployment", AsyncMock(return_value=None)))
        stack.enter_context(patch.object(database, "remove_deployment", unexpected))
        stack.enter_context(patch.object(aiosqlite, "connect", unexpected))
        yield


async def observe(scenarios):
    import aiosqlite
    import httpx

    from app import auth, catalog, collectors, database, http_client, main, version

    original = aiosqlite.connect

    def connect(path, **kwargs):
        if path != str(database.DB_PATH):
            raise PermissionError("Unexpected database")
        return original(CONTROL["MEMORY"], uri=True, **kwargs)

    original_destination = main._get_verified_worker_url

    async def destination(worker):
        if not worker or not worker.get("has_url"):
            # Both branches fail in the pinned function before any lookup.
            if worker and "url" in worker:
                raise AssertionError("Unexpected worker address")
            return await original_destination(worker)
        if worker["id"] != 7 or "isolation" not in worker:
            raise AssertionError("Unexpected worker")
        # The in-process adapter consumes the relative path alone.
        return "", {}

    replies = []
    with ExitStack() as stack:
        stack.enter_context(patch.object(aiosqlite, "connect", connect))
        caller = stack.enter_context(patch.object(auth, "get_current_user"))
        stack.enter_context(patch.object(database, "revoke_user_sessions", AsyncMock(return_value=None)))
        stack.enter_context(patch.object(auth, "set_user_pwd_epoch", Mock(return_value=None)))
        stack.enter_context(patch.object(database, "encrypt_value", unexpected))
        stack.enter_context(patch.object(database, "decrypt_value", unexpected))
        stack.enter_context(patch.object(collectors, "fully_configured_slugs", return_value=[]))
        stack.enter_context(patch.object(main, "_recheck_claim_consent", AsyncMock(return_value=None)))
        stack.enter_context(patch.object(main, "_restore_sweep", unexpected))
        stack.enter_context(patch.object(main, "_spawn", unexpected))
        stack.enter_context(patch.object(main, "_get_verified_worker_url", destination))
        stack.enter_context(patch.object(version, "current", return_value="dev"))
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=main.app),
            base_url="http://fixture.invalid",
            headers={"Accept-Language": "en", "Accept-Encoding": "identity"},
            trust_env=False,
            follow_redirects=False,
        ) as client:
            for scenario in scenarios:
                fixture = scenario.fixture
                workers = {row["id"]: row for row in fixture.get("workers", [])}
                service = fixture.get("catalog", {}).get
                if scenario.group == "restore" and fixture.get("simulation") is True:
                    workers = {key: restore_worker(row) for key, row in workers.items()}
                    service = catalog.get_service
                with (
                    sample_schema(main.app, fixture),
                    patch.object(database, "get_worker", AsyncMock(side_effect=workers.get)),
                    patch.object(database, "list_workers", AsyncMock(return_value=list(workers.values()))),
                    patch.object(catalog, "get_service", service),
                    patch.object(
                        http_client,
                        "async_client",
                        lambda factory, timeout, workers=workers: report_client(workers, timeout),
                    ),
                ):
                    async with scenario_storage(scenario):
                        for step in scenario.steps:
                            caller.return_value = {"uid": 1, "u": "sample", "r": step.role} if step.role else None
                            response = await client.request(step.method, step.path, json=step.body)
                            replies.append(
                                [response.status_code, response.headers.get("content-type"), response.content.decode()]
                            )
    return replies


if __name__ == "__main__":
    selected = CASES["select"](sys.argv[2])
    CONTROL["isolate"](Path(sys.argv[1]).resolve(strict=True))
    with redirect_stdout(sys.stderr):
        result = asyncio.run(observe(selected))
    json.dump(result, sys.stdout, allow_nan=False)
