#!/usr/bin/env python3
"""Compare the pinned ASGI applications with HTTP fixtures and disposable Rust binaries on Linux."""

import argparse
import json
import re
import signal
import subprocess
import sys
import time
from collections import Counter
from contextlib import closing
from http.client import HTTPConnection
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urljoin

HERE = Path(__file__).resolve().parent
HEALTH = "/api/health"
INGRESS = "/test-ingress"


def cases(metrics):
    tests = {}

    def add(name, state, status=200, method="GET", url=HEALTH, **headers):
        service = "worker" if "worker" in state else "server"
        tests[f"{service}/{name}"] = {
            "service": service,
            "state": state,
            "status": status,
            "request": {"method": method, "url": url, "headers": headers},
        }

    server = dict(scheduler_running=True, collection_interval_minutes=60, collection_age_ms=0, database_readable=True)
    ingress = {"X-Ingress-Path": INGRESS}
    if metrics:
        # The second import trusts our loopback peer and reserves /metrics.
        add("intact", server, url=INGRESS + HEALTH, **ingress)
        add("stripped", server, **{"X-Forwarded-Prefix": INGRESS})
        add("prefixed-redirect", server, 307, url=INGRESS + HEALTH + "/?probe=1", **ingress)
        add("clash", server, **{"X-Ingress-Path": "/metrics"})
        add("mount-clash", server, **{"X-Ingress-Path": "/static/js"})
        return tests

    add("healthy", server)
    add("untrusted", server, 404, url=INGRESS + HEALTH, **ingress)
    add("stopped", dict(server, scheduler_running=False), 503)
    add("stale", dict(server, collection_interval_minutes=1, collection_age_ms=155_000), 503)
    add("unreadable", dict(server, database_readable=False), 503)
    add("combined", dict(server, scheduler_running=False, collection_age_ms=9_010_000, database_readable=False), 503)

    def worker(beat, outage=0, proxied=False):
        docker = {"state": "reachable"}
        if outage:
            docker = dict(state="unreachable", outage_ms=outage * 1000, proxied=proxied)
        return dict(worker="test-worker", heartbeat=beat, docker=docker)

    def configured(misses, seconds, error=None):
        return dict(
            state="configured",
            consecutive_failures=misses,
            last_success_age_ms=seconds * 1000,
            last_heartbeat="never" if misses else "12:34:56 UTC",
            error=error,
        )

    standalone = {"state": "unconfigured"}
    add("standalone", worker(standalone))
    add("fresh", worker(configured(0, 5)))
    add("brief", worker(configured(11, 930, "connection"), 570))
    add("misses", worker(configured(12, 660, "connection")), 503)
    add("hung", worker(configured(0, 970)), 503)
    add("refused", worker({"state": "refused"}), 503)
    add("unauthorized", worker(configured(12, 700, "unauthorized")), 503)
    add("forbidden", worker(configured(12, 720, "forbidden")), 503)
    add("socket", worker(standalone, 620), 503)
    add("proxy", worker(standalone, 660, proxied=True), 503)
    add("combined", worker(configured(12, 750, "preparation"), 680), 503)

    for state in (server, worker(standalone)):
        for method in ("HEAD", "POST", "OPTIONS"):
            add(method, state, 405, method)
        add("redirect", state, 307, url=HEALTH + "/?probe=1")
    return tests


def deadline(signum, frame):
    raise TimeoutError("disposable health probe timed out")


def stop(signum, frame):
    raise SystemExit(128 + signum)


def probe(binary, case, work, env):
    command = [binary, "--disposable", "--state-json", json.dumps(case["state"])]
    start = time.monotonic()
    with subprocess.Popen(command, cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE) as child:
        try:
            # Includes the readiness line, even if a broken binary never prints a newline.
            signal.alarm(10)
            line = child.stdout.readline(128)
            match = re.fullmatch(rb"http://127\.0\.0\.1:([1-9][0-9]{0,4})/api/health\n", line)
            if not match or int(match[1]) > 65535 or child.poll() is not None:
                raise RuntimeError(f"invalid readiness line from {binary.name}: {line!r}")
            with closing(HTTPConnection("127.0.0.1", int(match[1]), timeout=3)) as conn:
                request = case["request"]
                conn.request(request["method"], request["url"], headers={"Host": "127.0.0.1", **request["headers"]})
                with conn.getresponse() as response:
                    headers = {k.lower(): v for k, v in response.getheaders()}
                    result = response.status, headers, response.read().decode()
                    return result, time.monotonic() - start
        finally:
            signal.alarm(0)
            child.terminate()
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                raise


def contract(response):
    status, headers, text = response
    selected = {key: headers.get(key) for key in ("allow", "content-type", "x-frame-options")}
    if "location" in headers:
        selected["location"] = urljoin("http://127.0.0.1/", headers["location"])
    return status, selected, json.loads(text) if text else None, bool(text)


def compare(name, case, reference, candidate, elapsed):
    expected = contract(reference)
    actual = contract(candidate)
    if expected[0] != case["status"]:
        raise AssertionError(f"{name} expected status {case['status']}, ASGI returned {expected!r}")
    # Rust advances snapshot ages from process startup. Cases start at whole seconds.
    # Allow only complete seconds that could actually have elapsed during this probe.
    if isinstance(expected[2], dict) and isinstance(actual[2], dict):
        for field in ("last_success_age", "docker_unreachable_for"):
            if field in expected[2]:
                base = int(expected[2][field].removesuffix("s"))
                if actual[2].get(field) in {f"{base + n}s" for n in range(int(elapsed) + 1)}:
                    actual[2][field] = expected[2][field]
    if json.dumps(actual, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise AssertionError(f"{name}\nASGI: {expected!r}\nRust: {actual!r}")


def health_operation(case, metrics):
    request = case["request"]
    path = request["url"].split("?", 1)[0]
    # Only the metrics-enabled run trusts the ingress prefix.
    if metrics:
        path = path.removeprefix(INGRESS)
    if request["method"] == "GET" and path == HEALTH:
        return f"{case['service']} GET {HEALTH}"
    return None


def run(args, work, metrics, tests):
    env = {
        "HOME": str(work),
        "TMPDIR": str(work),
        "TZ": "UTC",
        "DOCKER_HOST": f"unix://{work}/absent.sock",
        "CASHPILOT_METRICS_ENABLED": str(int(metrics)),
        "CASHPILOT_BASE_PATH_PROXIES": "127.0.0.1" if metrics else "",
    }
    python = [sys.executable, "-IB"]
    subprocess.run(
        [*python, HERE / "reference.py", work],
        cwd=args.source,
        input=json.dumps(tests).encode(),
        env=env,
        timeout=90,
        check=True,
    )
    routes = work / "routes.json"
    snapshot = json.loads(routes.read_text(encoding="utf-8"))
    if ("server GET /metrics" in snapshot["routes"]) != metrics:
        raise AssertionError(f"unexpected metrics registration with metrics={metrics}")
    if args.export:
        args.export.mkdir(parents=True, exist_ok=True)
        (args.export / f"routes-metrics-{int(metrics)}.json").write_bytes(routes.read_bytes())
    subprocess.run(
        [*python, HERE.parent / "http/check.py", "--source", args.source, "--runtime", routes],
        env=env,
        timeout=90,
        check=True,
    )
    replies = json.loads((work / "replies.json").read_text(encoding="utf-8"))
    matched = {}
    for name, case in tests.items():
        binary = args.bin_dir / ("cashpilot-" + case["service"])
        try:
            actual, elapsed = probe(binary, case, work, env)
            compare(name, case, replies[name], actual, elapsed)
        except Exception as exc:
            exc.add_note(f"while probing {name}")
            raise
        print(f"Matched {name} ({actual[0]})")
        matched[name] = replies[name][0]
    print(f"Metrics={metrics}: {len(snapshot['schema'])} OpenAPI operations and {len(tests)} health probes matched.")
    return matched


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="trusted pinned CashPilot checkout")
    parser.add_argument("--bin-dir", type=Path, default=HERE.parents[1] / "target/debug")
    parser.add_argument("--export", type=Path, help="also save both route snapshots in this directory")
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.bin_dir = args.bin_dir.resolve(strict=True)
    signal.signal(signal.SIGALRM, deadline)
    signal.signal(signal.SIGTERM, stop)
    required = Counter()
    matched = Counter()
    successful = set()
    for metrics in (False, True):
        tests = cases(metrics)
        operations = {name: health_operation(case, metrics) for name, case in tests.items()}
        required.update(op for op in operations.values() if op)
        with TemporaryDirectory(prefix="cashpilot-runtime-") as work:
            results = run(args, Path(work), metrics, tests)
        for name, status in results.items():
            if operation := operations[name]:
                matched[operation] += 1
                if 200 <= status < 300:
                    successful.add(operation)

    # Both configurations must finish every comparison before reporting either route.
    if matched != required:
        raise SystemExit(f"Incomplete health comparisons: {matched} of {required}")
    for service in ("server", "worker"):
        operation = f"{service} GET {HEALTH}"
        if operation not in successful:
            raise SystemExit(f"{operation} has no matched 2xx response")
        print(f"{operation} success=1 full=1 cases={matched[operation]}/{required[operation]}")


if __name__ == "__main__":
    main()
