"""Private worker ASGI oracle. Run only through check.py with its clean environment."""

import asyncio
import importlib
import json
import os
import runpy
import sys
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

SCENARIOS = {
    name: runpy.run_path(str(Path(__file__).resolve().with_name(name + ".py")))
    for name in ("archive_success", "copy_success", "direct_success", "plan_success", "readiness_success")
}


def isolate(work):
    denied = []

    def offline(event, args):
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
            "os.exec",
            "os.posix_spawn",
            "sqlite3.connect",
        }:
            denied.append(event)
            raise PermissionError(f"Worker oracle blocked {event}")

    sys.addaudithook(offline)
    os.environ.update(
        CASHPILOT_DATA_DIR=str(work),
        CASHPILOT_FLEET_DIR=str(work / "fleet"),
        CASHPILOT_WORKER_NAME="worker",
        CASHPILOT_ISOLATION="off",
        CASHPILOT_FLEET_PORT="off",
        CASHPILOT_IP_CHECKS="off",
        CASHPILOT_IP_REPUTATION_URL="",
        DOCKER_HOST=f"unix://{work}/absent.sock",
    )
    (work / ".worker_id").write_text("fixture-worker", encoding="utf-8")
    sys.path.insert(0, str(Path.cwd()))
    return denied


class EmptyInventory:
    """Only the two read operations needed by the pinned orchestrator exist."""

    def get(self, name):
        from docker.errors import NotFound

        raise NotFound(name)

    def list(self, **kwargs):
        return []


def dependencies(stack, worker, fixture):
    from docker.errors import DockerException

    orchestrator = worker.orchestrator
    host = fixture.get("landing", fixture.get("inventory", {}))
    updates = fixture.get("updates", {})
    isolation = fixture.get("isolation", {})
    observations = fixture.get("observations", {})
    health = fixture.get("health", {})
    daemon = health.get("docker", {})
    beat = health.get("heartbeat", {})
    now = 100_000
    clock = SimpleNamespace(monotonic=lambda: now)
    failure = fixture.get("lifecycle", {}).get("failure", {})
    outage = updates.get("runtime_error") or failure.get("message")
    if fixture.get("deployment", {}).get("lookup_failed") or (
        fixture.get("proxied", {}).get("observations", {}).get("demo/7", {}).get("lookup_failed")
    ):
        outage = "target lookup failed"

    def replace(module, attr, value):
        stack.enter_context(patch.object(module, attr, value))

    def stub(module, attr, result=None, error=None):
        stack.enter_context(patch.object(module, attr, return_value=result, side_effect=error))

    stack.enter_context(
        patch.dict(
            os.environ,
            {
                "CASHPILOT_PROXIED_ONLY": host.get("proxied_only_env", ""),
                "CASHPILOT_UPGRADE_MODE": updates.get("upgrade_mode", ""),
            },
        )
    )
    replace(worker, "WORKER_NAME", host.get("name", health.get("worker", "worker")))
    replace(worker, "_ui_connected", host.get("ui_connected", False))
    replace(worker, "_last_error", host.get("last_error", ""))
    replace(worker, "socket", SimpleNamespace(gethostname=lambda: host.get("hostname", "worker")))
    replace(
        worker,
        "platform",
        SimpleNamespace(system=lambda: host.get("system", ""), machine=lambda: host.get("machine", "")),
    )
    if health:
        replace(worker, "time", clock)
        replace(orchestrator, "time", clock)
    replace(worker, "UI_URL", "https://ui.invalid" if beat.get("state") == "configured" else "")
    replace(worker, "_last_heartbeat_ok", now - beat.get("last_success_age_ms", 0) / 1000)
    replace(worker, "_consecutive_heartbeat_failures", beat.get("consecutive_failures", 0))
    since = now - daemon["outage_ms"] / 1000 if daemon.get("state") == "unreachable" else None
    replace(orchestrator, "_docker_unreachable_since", since)
    stub(orchestrator, "proxied", daemon.get("proxied", False))
    stub(orchestrator, "docker_available", False)
    stub(
        orchestrator,
        "_get_client",
        SimpleNamespace(containers=EmptyInventory()),
        RuntimeError(outage) if outage else None,
    )
    if "runtime_error" in host:
        stub(orchestrator, "get_status_cached", error=RuntimeError(host["runtime_error"]))
    stub(orchestrator, "get_service", None)
    stub(orchestrator, "get_services", [])
    stub(orchestrator, "critical_volume_targets", {})
    stub(orchestrator, "available_runtimes", isolation.get("runtimes"))
    replace(orchestrator, "_CONTAINER_RUNTIME", isolation.get("default_runtime", ""))
    # No marker cleanup, probe, container creation or network mutation.
    stub(worker.proxy_tunnel, "_forget_removed_copy")
    for module, field, label in (
        (worker.isolation_check, "check", "An isolation"),
        (worker.gvisor_check, "gvisor", "A gVisor"),
    ):
        failure = RuntimeError("unavailable")
        if isolation.get(field, {}).get("busy"):
            failure = module.CheckBusy(f"{label} check is already running on this worker.")
        stub(module, "run", error=failure)
    conflict = isolation.get("enable", {}).get("runtime_error")
    stub(worker.lan_fence, "enable", error=RuntimeError(conflict) if conflict else DockerException())
    if "catalog" in observations:
        stub(worker, "_catalog_get_services", observations["catalog"])
    else:
        replace(worker, "_catalog_get_services", None)
    for module in (worker.node_read, worker.payout_read, worker.health_probe):
        error = observations.get("runtime_error")
        stub(module, "read_all", [], RuntimeError(error) if error else None)


async def observe(client, worker, probe):
    def identity(request):
        if not probe["authorized"]:
            raise worker.HTTPException(status_code=401, detail=worker.t("worker.invalid_api_key"))

    with ExitStack() as stack:
        dependencies(stack, worker, probe["fixture"])
        if scenario := probe["fixture"].get("_scenario"):
            SCENARIOS[scenario]["configure"](stack, worker, probe)
        gate = stack.enter_context(patch.object(worker, "_verify_api_key", side_effect=identity))
        response = await client.request(
            probe["method"],
            probe["path"],
            json=probe["body"],
            headers={"Accept-Language": "en", "Content-Type": "application/json"},
        )
        if response.status_code == 401 or (probe["authorized"] and response.status_code != 422):
            gate.assert_called_once()
        else:
            gate.assert_not_called()
    body = None
    if response.content:
        body = (
            response.json()
            if response.headers["content-type"].startswith("application/json")
            else response.content.decode()
        )
    return {
        "status": response.status_code,
        "content_type": response.headers.get("content-type"),
        "body": body,
    }


async def capture(probes):
    import httpx
    from starlette.routing import Match

    from app import fleet_key

    # Do not provision a fleet identity. Only the per-request decision above is used.
    with patch.object(fleet_key, "resolve_fleet_key", return_value=""):
        from app import worker_api

    routes = sorted(f"{method} {route.path}" for route in worker_api.app.routes for method in route.methods)
    matched = []

    async def record(scope, receive, send):
        route = next(route for route in worker_api.app.routes if route.matches(scope)[0] is Match.FULL)
        matched.append(f"{scope['method']} {route.path}")
        await worker_api.app(scope, receive, send)

    replies = []
    transport = httpx.ASGITransport(app=record)
    async with httpx.AsyncClient(transport=transport, base_url="http://worker.invalid", trust_env=False) as client:
        for probe in probes:
            try:
                replies.append(await observe(client, worker_api, probe))
            except Exception as exc:
                exc.add_note(f"while replaying {probe['method']} {probe['path']}")
                raise
    return {"routes": routes, "matched": matched, "replies": replies}


if __name__ == "__main__":
    denied = isolate(Path(sys.argv[1]).resolve(strict=True))
    # urllib3 normally tests IPv6 availability by binding a temporary socket
    # during import. This in-process oracle never needs a network stack.
    # Leave the audit hook installed for imports and every request.
    with patch("socket.has_ipv6", False):
        importlib.import_module("urllib3.util.connection")
    with patch("socket.gethostname", return_value="worker"):
        result = asyncio.run(capture(json.load(sys.stdin)))
    if denied:
        raise AssertionError(f"Unexpected external events: {denied}")
    json.dump(result, sys.stdout, allow_nan=False)
