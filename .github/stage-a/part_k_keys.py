#!/usr/bin/env python3
"""Part K: which key a worker takes commands with: after the upgrade from 3.7.3, and when it joins fresh."""

from __future__ import annotations

import time

from stagea import HARMLESS, NEW, OLD, Http, Run, Stack, docker, guard, hide, inspect, sh, shipped_compose, wait_for

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
run = Run("k", __doc__, {"own-key": "upgraded worker: the shared key is refused"})


def direct(key: str) -> Http:
    """The worker itself, not through the server."""
    nets = (inspect(WORKER) or {})["NetworkSettings"]["Networks"].values()
    return Http(f"http://{next(n['IPAddress'] for n in nets if n.get('IPAddress'))}:8081", key)


def listening() -> bool:
    return direct("").call("GET", "/api/health", timeout=3)[0] in (200, 503)


def own_key() -> str:
    key = sh("docker", "cp", f"{WORKER}:/data/.worker_key", "-").stdout
    # `docker cp … -` gives a tar: one header of 512 bytes, then the file.
    value = key[512:].split("\0", 1)[0].strip()
    hide(value)
    return value


def body(run: Run) -> None:
    run.begin([
        f"install {OLD}, deploy one earner, take the {NEW} compose file: the worker takes commands, nobody did anything",
        "ask the worker itself: with its own key it answers, with the shared key it refuses",
        "make the worker new, without its data, while the server is stopped: a command with the shared key is refused, the earner keeps running",
        "start the server: the worker joins, and a command of the server works after its first heartbeat",
    ])
    guard(run, fixed_names=True)
    stack = Stack(run, OLD)
    stack.up()
    stack.wait_healthy()
    stack.register_owner()
    before = stack.worker()
    slug = stack.add_custom(f"Keys {run.id}", HARMLESS)
    earner = f"cashpilot-{slug}"
    stack.deploy(slug)
    stack.write(shipped_compose(NEW))
    stack.compose("up", "-d", "--remove-orphans")
    run.attempt("the server is on 4.0", stack.wait_healthy)
    stack.login()
    stack.address_known()
    wait_for("the worker listens", listening, 30)
    now = stack.worker()
    run.check("upgraded worker: the same box, online", now["client_id"] == before["client_id"], now["system_info"].get("version"))
    state = lambda: (inspect(earner) or {"State": {}})["State"].get("Running")  # noqa: E731
    run.attempt("upgraded worker: stops the earner", lambda: stack.service("POST", slug, "stop") and None)
    run.check("upgraded worker: the earner is stopped", state() is False)
    run.attempt("upgraded worker: starts the earner", lambda: stack.service("POST", slug, "start") and None)
    run.check("upgraded worker: the earner runs", state() is True)
    shared, mine = stack.env["CASHPILOT_API_KEY"], own_key()
    status = direct(mine).call("GET", "/api/containers")[0]
    run.check("upgraded worker: its own key is taken", status == 200, f"HTTP {status}")
    status = direct(mine if run.args.broken == "own-key" else shared).call("POST", f"/api/containers/{slug}/stop")[0]
    run.check("upgraded worker: the shared key is refused", status == 401 and state() is True, f"HTTP {status}, earner {'runs' if state() else 'stopped'}")
    if run.args.broken:
        return

    # A box that joins with the shared key: no data of its own, and its old row is gone.
    volume = next(m["Name"] for m in (inspect(WORKER) or {})["Mounts"] if m["Destination"] == "/data")
    docker("rm", "-f", WORKER)
    docker("volume", "rm", volume)
    stack.http.ok("DELETE", f"/api/workers/{now['id']}")
    docker("stop", UI)
    stack.compose("up", "-d", "--no-deps", WORKER)
    wait_for("the new worker listens", listening, 60)
    for name, method, path in (("a stop", "POST", f"/api/containers/{slug}/stop"), ("a remove", "DELETE", f"/api/containers/{slug}"), ("the list", "GET", "/api/containers")):
        status = direct(shared).call(method, path)[0]
        run.check(f"new worker before it joined: {name} with the shared key is refused", status == 401 and state() is True, f"HTTP {status}, earner {'runs' if state() else 'stopped'}")
    docker("start", UI)
    stack.wait_healthy()
    stack.login()
    began = time.monotonic()
    joined = stack.worker()
    run.check("new worker: joined as a new box", joined["client_id"] != before["client_id"], f"{time.monotonic() - began:.0f} s after the server was healthy")
    first, value = stack.http.call("POST", f"/api/services/{slug}/stop", timeout=120)
    run.check("new worker: the first command after it joined works", first == 200 and state() is False, f"HTTP {first} {str(value)[:200] if first != 200 else ''}")
    run.attempt("new worker: starts the earner", lambda: stack.service("POST", slug, "start") and None)
    run.check("new worker: the earner runs", state() is True)
    status = direct(shared).call("POST", f"/api/containers/{slug}/stop")[0]
    run.check("new worker after it joined: the shared key is refused", status == 401 and state() is True, f"HTTP {status}")


if __name__ == "__main__":
    run.main(body)
