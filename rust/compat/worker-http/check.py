"""Replay the pinned Python worker and the Rust Tower example without a server."""

import argparse
import json
import runpy
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from tempfile import TemporaryDirectory

SCENARIOS = {
    name: runpy.run_path(str(Path(__file__).resolve().with_name(name + ".py")))
    for name in ("archive_success", "copy_success", "direct_success", "plan_success", "readiness_success")
}


HERE = Path(__file__).resolve().parent
PIN = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
DIRECT = "/api/containers/{slug}"
PROXY = "/api/proxied/{slug}/{proxy_id}"
GATE_ONLY = f"POST {DIRECT}/wallet-seed"
OUTAGE = "synthetic outage"
# 3.x renamed the product to CashPilotClub after this pin. Only these exact texts
# may differ, each on its own operation, so any other difference still fails.
RENAMED = {
    "GET /": ("CashPilot Worker", "CashPilotClub Worker"),
    f"POST {DIRECT}/backup/verify": (
        "That file is not a CashPilot backup bundle",
        "That file is not a CashPilotClub backup bundle",
    ),
}
# FastAPI's pages load Swagger UI and ReDoc from a CDN. Ours load nothing, so only
# the status and the Content-Type can match. worker-api/tests/docs.rs checks the body.
OWN_PAGES = {"GET /docs", "GET /redoc"}


@dataclass(frozen=True)
class Case:
    operation: str
    status: int
    group: str
    probe: dict


def cases():
    result = []
    gated = set()

    def add(operation, status=200, *, body=None, fixture=None, query="", group="caller", instance=2):
        method, template = operation.split()
        path = template.format(slug="demo", proxy_id=7, instance=instance) + query
        probe = dict(method=method, path=path, body=body, fixture=fixture or {}, authorized=group == "caller")
        if group == "caller" and operation not in gated:
            # Use a model-valid request to reach the identity check in FastAPI.
            if status == 422:
                raise ValueError(f"First case for {operation} must pass request validation")
            result.append(Case(operation, 401, "absent", dict(probe, authorized=False)))
            gated.add(operation)
        result.append(Case(operation, status, group, probe))

    for path in ("/docs", "/redoc", "/docs/oauth2-redirect", "/openapi.json"):
        for method in ("GET", "HEAD"):
            add(f"{method} {path}", group="public")
    for misses, age, outage, status in (
        (None, 0, 0, 200),
        (11, 960_000, 600_000, 200),
        (12, 660_000, 0, 503),
        (0, 960_001, 0, 503),
        (None, 0, 600_001, 503),
        (12, 960_001, 600_001, 503),
    ):
        heartbeat = {"state": "unconfigured"}
        if misses is not None:
            heartbeat = dict(
                state="configured", consecutive_failures=misses, last_success_age_ms=age, last_heartbeat="never"
            )
        daemon = {"state": "reachable"}
        if outage:
            daemon = dict(state="unreachable", outage_ms=outage, proxied=misses is not None)
        health = dict(worker="worker", heartbeat=heartbeat, docker=daemon)
        add("GET /api/health", status, group="public", fixture={"health": health})
    add(GATE_ONLY, 401, group="absent")
    add("GET /", fixture={"landing": {"hostname": "worker", "system": "Linux", "machine": "x86_64"}})
    add("GET /", fixture={"landing": {"name": "A & B <test>", "hostname": "host", "last_error": "a > b"}})
    add("GET /api/status")
    add("GET /api/containers")
    failed = {"inventory": {"runtime_error": OUTAGE}}
    add("GET /api/status", fixture=failed)
    add("GET /api/containers", 503, fixture=failed)
    add("GET /api/status", fixture={"inventory": {"proxied_only_env": " YeS ", "ui_connected": True}})
    for path in ("payout-addresses", "node-earnings", "health-probes"):
        op = f"GET /api/{path}"
        add(op)
        add(op, 503, fixture={"observations": {"catalog": [], "runtime_error": OUTAGE}})

    empty = {"lifecycle": {"copies": []}}
    failure = {"lifecycle": {"copies": [], "failure": {"kind": "runtime", "message": OUTAGE}}}
    for action in ("start", "stop", "restart"):
        op = f"POST {DIRECT}/{action}"
        add(op, 404, fixture=empty)
        add(op, 404, query="?instance=10", fixture=empty)
        add(op, 503, fixture=failure)
        add(op, 400, query="?instance=0", fixture=empty)
        add(op, 422, query="?instance=bad", fixture=empty)
    add(f"POST {DIRECT}/image-check", 404, fixture=empty)
    add(f"POST {DIRECT}/image-check", 503, fixture=failure)
    add(f"DELETE {DIRECT}", 404, fixture=empty)
    add(f"DELETE {DIRECT}", 422, query="?delete_volumes=bad", fixture=empty)
    for instance, status in ((2, 404), (1, 404), (0, 400), (11, 400), ("bad", 422)):
        add(f"DELETE {DIRECT}/instances/{{instance}}", status, instance=instance, fixture=empty)

    for root, fixture in ((DIRECT, empty), (PROXY, {})):
        op = f"GET {root}/logs"
        add(op, 404, fixture=fixture)
        add(op, 400, query="?since_hours=1&match=%5B", fixture=fixture)
        add(op, 400, query="?since_hours=1&match=" + "x" * 201, fixture=fixture)
        add(op, 404, query="?since_hours=1&match=" + "x" * 200, fixture=fixture)
        add(op, 404, query="?since_hours=0&match=%5B", fixture=fixture)
        add(op, 422, query="?lines=bad", fixture=fixture)

    lookup = f"GET {DIRECT}/deploy-checked"
    add(lookup)
    add(lookup, 503, fixture={"deployment": {"lookup_failed": True}})
    add(lookup, 400, query="?instance=11")
    add(lookup, 422, query="?instance=bad")
    for suffix in ("deploy", "deploy-checked"):
        op = f"POST {DIRECT}/{suffix}"
        add(op, 400, body={"image": "demo", "instance": 0})
        add(op, 422, body={})
    add(f"GET {PROXY}/deploy")
    add(f"GET {PROXY}/deploy", 503, fixture={"proxied": {"observations": {"demo/7": {"lookup_failed": True}}}})
    invalid_proxy = {"proxy": {"kind": "http"}}
    add(f"POST {PROXY}/deploy", 400, body={**invalid_proxy, "earner": {"image": "demo", "runtime_choice": "gvisor"}})
    add(f"POST {PROXY}/deploy", 422, body=invalid_proxy)
    for action in ("start", "start-checked", "stop", "restart"):
        op = f"POST {PROXY}/{action}"
        add(op, 404)
        if action.startswith("start"):
            add(op, 400, body=invalid_proxy)
            add(op, 422, body={})
    add(f"DELETE {PROXY}")

    add(f"POST {DIRECT}/backup", 400, body={})
    add(f"POST {DIRECT}/backup/verify", 400, body={})
    add(f"POST {DIRECT}/backup/verify", 400, body={"bundle_b64": "!"})
    for body in (None, [], {}):
        add(f"POST {DIRECT}/restore", 400, body=body)

    add("GET /api/runtimes", 503)
    add("GET /api/runtimes", fixture={"isolation": {"runtimes": []}})
    add("GET /api/runtimes", fixture={"isolation": {"runtimes": ["runsc", "runc"], "default_runtime": "runc"}})
    add("POST /api/secure-vm/selftest", 401)
    for path, field in (("isolation-check", "check"), ("layers/gvisor-check", "gvisor")):
        add(f"POST /api/{path}", 503)
        add(f"POST /api/{path}", 409, fixture={"isolation": {field: {"busy": True}}})
    for body in (None, [], {}, {"enable": False}, {"enable": 1}):
        add("POST /api/isolation", 400, body=body)
    add("POST /api/isolation", 503, body={"enable": True})
    add("POST /api/isolation", 409, body={"enable": True}, fixture={"isolation": {"enable": {"runtime_error": OUTAGE}}})
    add("POST /api/proxy-test", 400, body=invalid_proxy, fixture={"isolation": {"proxy_test": {"outcome": "invalid"}}})
    for body in (None, {}, {"proxy": {}}):
        add("POST /api/proxy-test", 422, body=body)
    for op, status in (("GET /api/update/info", 200), ("POST /api/update/self", 409)):
        add(op, status)
        add(op, status, fixture={"updates": {"upgrade_mode": "announce"}})
        add(op, 503, fixture={"updates": {"runtime_error": OUTAGE}})
    for scenario in SCENARIOS.values():
        scenario["cases"](add)
    return result


def verify_source(source):
    def git(*args):
        return subprocess.check_output(
            ["git", "--no-optional-locks", "-C", source, *args], text=True, timeout=30
        ).strip()

    if git("rev-parse", "HEAD") != PIN or git("rev-parse", "--show-prefix"):
        raise SystemExit(f"Expected reference checkout root at {PIN}")
    git("diff", "--no-ext-diff", "--quiet", "HEAD", "--", "app", "pyproject.toml", "uv.lock")
    if git("ls-files", "--others", "--exclude-standard", "--", "app"):
        raise SystemExit("Untracked files under the reference app")


def run(command, cwd, env, probes):
    output = subprocess.run(
        command, cwd=cwd, env=env, input=json.dumps(probes).encode(), stdout=subprocess.PIPE, timeout=90, check=True
    )
    return json.loads(output.stdout)


def difference(left, right, path="$"):
    """Show a useful location even in large OpenAPI objects and HTML pages."""
    if type(left) is type(right):
        if isinstance(left, dict):
            if left.keys() != right.keys():
                return f"{path} differing fields {sorted(left.keys() ^ right.keys())}"
            for key in sorted(left):
                if diff := difference(left[key], right[key], f"{path}.{key}"):
                    return diff
            return None
        if isinstance(left, list):
            if len(left) != len(right):
                return f"{path} ASGI length {len(left)}, Rust length {len(right)}"
            for index, (a, b) in enumerate(zip(left, right, strict=True)):
                if diff := difference(a, b, f"{path}[{index}]"):
                    return diff
            return None
        if left == right:
            return None
        if isinstance(left, str):
            offset = next(
                (i for i, (a, b) in enumerate(zip(left, right, strict=False)) if a != b), min(len(left), len(right))
            )
            path += f" at character {offset}"
            left, right = left[max(0, offset - 30) :], right[max(0, offset - 30) :]
    return f"{path} ASGI {repr(left)[:300]}, Rust {repr(right)[:300]}"


def renamed(operation, reply):
    """The pinned reply with the product name that 3.x uses today."""
    body = reply["body"]
    if operation == "GET /openapi.json" and body["info"]["title"] == "CashPilot Worker":
        return {**reply, "body": {**body, "info": {**body["info"], "title": "CashPilotClub Worker"}}}
    if operation not in RENAMED:
        return reply
    old, new = RENAMED[operation]
    if isinstance(body, str):
        return {**reply, "body": body.replace(old, new)}
    if isinstance(body, dict) and body.get("detail") == old:
        return {**reply, "body": {**body, "detail": new}}
    return reply


def compare(tests, reference, replies):
    public, caller, absent = (
        {t.operation for t in tests if t.group == group} for group in ("public", "caller", "absent")
    )
    routes = set(reference["routes"])
    if (
        (len(routes), len(public), len(caller), len(absent)) != (45, 9, 35, 36)
        or public & absent
        or caller != absent - {GATE_ONLY}
        or routes != public | absent
    ):
        raise AssertionError(f"Unexpected coverage: {routes ^ (public | absent)=}, {caller ^ absent=}")
    if not isinstance(replies, list):
        raise AssertionError("Expected an array of Rust responses")
    successful = set()
    mismatched = set()
    failures = []
    for index, (test, operation, expected, actual) in enumerate(
        zip(tests, reference["matched"], reference["replies"], replies, strict=True)
    ):
        name = f"{index + 1} {test.group} {test.probe['method']} {test.probe['path']}"
        before = len(failures)
        expected = renamed(test.operation, expected)
        if operation != test.operation:
            failures.append(f"{name} expected {test.operation}, ASGI matched {operation}")
        if expected["status"] != test.status:
            failures.append(f"{name} expected status {test.status}, ASGI returned {expected['status']}")
        if test.group == "absent" and expected["body"] != {"detail": "Invalid API key"}:
            failures.append(f"{name} did not reach the expected caller refusal")
        if test.operation == "GET /api/containers" and test.status == 200 and expected["body"] != []:
            failures.append(f"{name} expected an empty inventory")
        if test.operation == "GET /api/status" and test.status == 200:
            summary = expected["body"]
            if (summary["name"], summary["client_id"], summary["container_count"], summary["running_count"]) != (
                "worker",
                "fixture-worker",
                0,
                0,
            ):
                failures.append(f"{name} unexpected worker identity or inventory")
        if test.operation in OWN_PAGES:
            if "<title>CashPilotClub Worker - API</title>" not in (actual["body"] or ""):
                failures.append(f"{name} did not serve the worker's own page")
            expected = {**expected, "body": actual["body"]}
        diff = difference(expected, actual)
        if (
            diff
            # B17b (#1414 / CARRIED.md): 4.0 POST /api/isolation adds `earners_outside_restarting`
            # beside `earners_outside_stopped` compared to the pinned c3c833f4 reference.
            and test.operation == "POST /api/isolation"
            and test.status == 200
            and isinstance(expected.get("body"), dict)
            and "earners_outside_restarting" not in expected["body"]
        ):
            patched = {**expected, "body": {**expected["body"], "earners_outside_restarting": []}}
            diff = difference(patched, actual)
        if diff:
            failures.append(f"{name} {diff}")
        if len(failures) != before:
            mismatched.add(test.operation)
        elif 200 <= test.status < 300:
            successful.add(test.operation)
    full = successful - mismatched
    for operation in sorted(routes):
        print(f"worker {operation} success={int(operation in successful)} full={int(operation in full)}")
    print(
        f"Worker replay: {len(routes)} present, {len(successful)} with a matching 2xx, {len(full)} with every case matched."
    )
    if failures:
        raise SystemExit("\n".join(failures))
    print(f"Matched {len(tests)} requests across {len(routes)} worker operations")
    print(
        f"{len(successful)} operations returned a 2xx, {len((public | caller) - successful)} exercised only errors beyond the caller gate"
    )
    for label, operations in (("Public", public), ("Admitted caller", caller), ("Absent caller", absent)):
        print(f"{label} ({len(operations)})")
        for operation in sorted(operations):
            print(f"  {operation}")
    print(f"Absent caller only: {', '.join(sorted(absent - caller))}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/examples/replay")
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    verify_source(source)
    tests = cases()
    probes = [test.probe for test in tests]
    with TemporaryDirectory(prefix="worker-replay-") as work:
        env = {"HOME": work, "TMPDIR": work, "TZ": "UTC"}
        reference = run([sys.executable, "-IB", HERE / "reference.py", work], source, env, probes)
        replies = run([candidate], work, env, probes)
    compare(tests, reference, replies)


if __name__ == "__main__":
    main()
