#!/usr/bin/env python3
"""Part E: 3.x worker with 4.0 server, 4.0 worker with 3.x server, and the companion routes."""

from __future__ import annotations

import json
import subprocess
import sys

from stagea import HERE, NEW, OLD, Run, Stack, guard, inspect, lifecycle, sh, shipped_compose

run = Run("e", __doc__, {"wrong-key": "4.0 server, 3.x worker: companion routes", "old-server": "4.0 server, 3.x worker: server version"})
OLD_SERIES, SERIES = (".".join(v.split(".")[:2]) for v in (OLD, NEW))


def swap(text: str, repo: str, old: str, new: str) -> str:
    out = text.replace(f"image: drumsergio/{repo}:{old}\n", f"image: drumsergio/{repo}:{new}\n")
    if out == text:
        raise RuntimeError(f"no image line for {repo}:{old}")
    return out


def companions(run: Run, stack: Stack, label: str) -> None:
    """Home Assistant, MCP, n8n and Android routes. A 501, a failure or a skipped check is a FAIL."""
    report = run.dir / "companions.json"
    env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "CASHPILOT_ADMIN_API_KEY": stack.env["CASHPILOT_ADMIN_API_KEY"], "CASHPILOT_API_KEY": stack.env["CASHPILOT_API_KEY"],
           "CASHPILOT_READONLY_API_KEY": stack.env["CASHPILOT_READONLY_API_KEY"], "CASHPILOT_METRICS_TOKEN": stack.env["CASHPILOT_METRICS_TOKEN"], "HA_PASSWORD": stack.password}
    if run.args.broken == "wrong-key":
        env["CASHPILOT_ADMIN_API_KEY"] = "not-the-key"
    # Keys go through the environment, so they are not in the process list.


    res = subprocess.run([sys.executable, str(HERE / "test-companions.py"), "--base-url", stack.http.base, "--ha-username", stack.user, "--check-metrics", "--test-mutations", "--json-report", str(report)],
                         text=True, capture_output=True, timeout=180, env=env)
    data = json.loads(report.read_text()) if report.exists() else {"counts": {}, "results": []}
    # 3.x has no /api/version, so there a 404 is the right answer.
    old = label.startswith("3.x server")
    failed = [r for r in data["results"] if r["status"] != "PASS" and not (old and r["path"] == "/api/version" and r["http_status"] == 404)]
    bad = [f"{r['companion']} {r['method']} {r['path']}: {r['http_status']} {r['detail'][:80]}" for r in failed]
    run.check(f"{label}: companion routes", (res.returncode == 0 or old) and not bad and data["counts"].get("PASS", 0) >= 30, f"{data['counts'].get('PASS', 0)} passed" + ("; " + "; ".join(bad) if bad else ""))


def pair(run: Run, label: str, compose: str, server: str, worker: str) -> None:
    stack = Stack(run, NEW, compose=compose, folder=run.dir / f"install-{server}")
    stack.up()
    got = stack.wait_healthy()
    run.check(f"{label}: server version", got == server, got)
    stack.register_owner()
    seen = stack.worker()
    run.check(f"{label}: worker online", seen["system_info"].get("version") == worker, seen["system_info"].get("version"))
    lifecycle(run, stack, label)
    companions(run, stack, label)
    for name in ("cashpilot-ui", "cashpilot-worker"):
        logs = sh("docker", "logs", name, check=False)
        c = inspect(name) or {}
        run.check(f"{label}: {name} never crashed", c.get("RestartCount") == 0 and "panicked" not in logs.stdout + logs.stderr and "Traceback" not in logs.stdout + logs.stderr)
    stack.remove()


def body(run: Run) -> None:
    run.begin([
        f"the shipped {OLD} file with only the server image at {SERIES}: worker online, one service through its life, companion routes",
        f"the shipped {NEW} file with only the server image at {OLD_SERIES}: the same",
        f"the shipped {NEW} file as it is: companion routes",
    ])
    guard(run, fixed_names=True)
    old, new = shipped_compose(OLD), shipped_compose(NEW)
    first = old if run.args.broken == "old-server" else swap(old, "cashpilot", OLD_SERIES, SERIES)
    pair(run, "4.0 server, 3.x worker", first, NEW, OLD)
    if run.args.broken:
        return
    pair(run, "3.x server, 4.0 worker", swap(new, "cashpilot", SERIES, OLD_SERIES), OLD, NEW)
    pair(run, "4.0 server, 4.0 worker", new, NEW, NEW)


if __name__ == "__main__":
    run.main(body)
