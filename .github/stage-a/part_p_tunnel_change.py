#!/usr/bin/env python3
"""Part P: healthy copies behind a proxy, when their tunnel is removed, replaced by the worker, or trips for real."""

from __future__ import annotations

import argparse
import json
import subprocess
import threading
import time
from collections.abc import Callable

from proxylab import PROXY, Internet, compose, leftovers, running, tunnel_image, tunnels
from stagea import HARMLESS, NEW, Run, Stack, docker, guard, inspect, secret, sh, wait_for

REMOVED = "after a tunnel was removed, the owner's start brings its copies back"
MOVED = "after the worker replaced the tunnels, every copy runs in a new one"
STOPPED = "after a real trip the worker stops both copies"
HELD = "a tunnel that tripped and was started again during its replacement: the worker holds both its copies"


def options(p: argparse.ArgumentParser) -> None:
    p.add_argument("--older-socket-proxy", action="store_true", help="the same, while the socket proxy is from before the change; every check must hold")
    p.add_argument("--trip-and-restart", choices=("moving", "starting"), help="with that older socket proxy: the old tunnel trips while the worker replaces it, and Docker starts it again before the worker looks; either while the copies move, or before that, while the new tunnel starts")


run = Run("p", __doc__, {"old-worker": MOVED, "no-trip": STOPPED, "no-hold": HELD}, options)


def trip(pid: int) -> None:
    """Change the firewall of a tunnel from outside: its own watch ends the tunnel."""
    sh("nsenter", "-t", str(pid), "-n", "nft", "add", "rule", "inet", "cashpilot", "out", "accept")


def trip_during_replacement(run: Run, old: dict, name: str, moment: str) -> None:
    """Hold the worker in the middle of the replacement, so that the order is always the same: the old tunnel
    trips, Docker starts it again, and only then the worker goes on."""
    # The worker makes the new tunnel, waits until it is ready, renames the old one and then moves the copies.
    event = ("event=create", "type=container") if moment == "starting" else ("event=rename", f"container={old['Id']}")
    seen = subprocess.Popen(["docker", "events", "--filter", event[0], "--filter", event[1], "--format", "{{.Actor.Attributes.name}}"], text=True, stdout=subprocess.PIPE)
    limit = threading.Timer(200, seen.kill)
    limit.start()
    try:
        assert seen.stdout
        made = next((n.strip() for n in seen.stdout if n.startswith(name) and ".own" not in n and "-gate-" not in n), "")
        if not made:
            raise RuntimeError("the worker did not start to replace the tunnel in 200 s")
        docker("pause", "cashpilot-worker")
        try:
            began = time.monotonic()
            before = inspect(old["Id"]) or {}
            run.note(f"the worker held at the {event[0].removeprefix('event=')} of {made[:60]}; the old tunnel is {before.get('State', {}).get('Status', 'gone')}, its copies' new tunnel is {(inspect(name) or {}).get('State', {}).get('Status', 'missing')}")
            trip(before["State"]["Pid"])
            died = lambda: docker("events", "--since", f"{int(time.time()) - 60}", "--until", str(time.time()), "--filter", f"container={old['Id']}", "--filter", "event=die", "--format", "{{.Actor.Attributes.exitCode}}").split()  # noqa: E731
            again = wait_for("the old tunnel started again", lambda: (c := inspect(old["Id"])) and c["State"]["Running"] and c["State"]["StartedAt"] != before["State"]["StartedAt"] and c, 60, 0.3)
            run.check("control: the old tunnel tripped and Docker started it again before the worker looked", died() == ["86"], f"exit codes {died()}, {time.monotonic() - began:.0f} s, restarts {again['RestartCount']}")
        finally:
            docker("unpause", "cashpilot-worker")
    finally:
        limit.cancel()
        seen.kill()


def settle(what: str, true: Callable[[], object], seconds: float) -> None:
    """Give it time; the check after it says what is true."""
    try:
        wait_for(what, true, seconds, 1)
    except TimeoutError:
        pass


def body(run: Run) -> None:
    run.begin([
        "the made-up internet of part o, and a 4.0 install with three harmless services",
        "a copy of each through the same proxy: two share one tunnel, the third has a tunnel behind a gate",
        "the shared tunnel is removed by hand, and the owner starts its copies again",
        "the tunnels get the restart policy of an older worker's tunnel, so the worker replaces them by itself: every copy must run on in a new one",
        "the shared tunnel's firewall is changed from outside, a real trip: the tunnel ends, and both its copies are stopped",
    ])
    guard(run, fixed_names=True)
    if docker("volume", "ls", "-q", "--filter", "name=^bitping-data"):
        raise RuntimeError("refused: this Docker already has data of the third service")
    run.on_cleanup("gate networks and data", leftovers)
    net = Internet(run)
    # The older worker shows its fault only while the socket proxy refuses it a command.
    again = run.args.trip_and_restart or run.args.broken == "no-hold"
    old = ["worker", "socket-proxy"] if run.args.broken in ("old-worker", "no-hold") else ["socket-proxy"] if run.args.older_socket_proxy or again else []
    stack = Stack(run, NEW, compose=compose(tunnel_image(net), *old))
    stack.up()
    stack.wait_healthy()
    stack.register_owner()
    worker = stack.worker()["id"]
    # Copies in one tunnel share one network, so each needs a port of its own.
    slugs = [stack.add_custom(f"{word} {run.id}", HARMLESS, f"--port {port}") for word, port in (("First", 8081), ("Second", 8082))]
    for slug in slugs:
        stack.deploy(slug)
    gated = "bitping"
    if run.args.broken != "no-trip":
        stack.joined("POST", f"/api/deploy/{gated}", {"image": HARMLESS, "env": {"BITPING_EMAIL": "nobody@example.com", "BITPING_PASSWORD": secret()}, "step_up_password": stack.password})
        slugs.append(gated)
    proxy = stack.http.ok("POST", "/api/proxies", {"name": "made up", "kind": "socks5", "host": PROXY, "port": 1080})["id"]
    for slug in slugs:
        needs = ["net_raw"] if slug == gated else []
        stack.http.ok("POST", f"/api/proxies/{proxy}/copies", {"worker_id": worker, "slug": slug, "acknowledged": needs, "step_up_password": stack.password}, timeout=150)
    copies = [f"cashpilot-{slug}-p{proxy}" for slug in slugs]
    plain = copies[:2]
    shared, own = f"cashpilot-tunnel-p{proxy}", f"cashpilot-tunnel-p{proxy}-{gated}.own"

    def report() -> dict[str, dict[str, object]]:
        info = next(w for w in stack.http.ok("GET", "/api/workers") if w["id"] == worker)["system_info"]
        info = json.loads(info) if isinstance(info, str) else info
        return {f"cashpilot-{row['slug']}-p{proxy}": row for row in info.get("proxied") or []}

    def state(names: list[str]) -> str:
        rows = report()
        return "; ".join(f"{n.removesuffix(f'-p{proxy}').removeprefix('cashpilot-')} {'runs' if running(n) else 'STOPPED'}, server says tripped={rows.get(n, {}).get('tripped')}" for n in names)

    def within(name: str, tunnel: str) -> bool:
        """The copy runs in the network of the tunnel that has this name now."""
        here, there = inspect(name), inspect(tunnel)
        return bool(here and there and here["State"]["Running"] and there["State"]["Running"] and here["HostConfig"]["NetworkMode"] == f"container:{there['Id']}")

    def start(slug: str) -> str:
        path, me = f"/api/proxies/{proxy}/copies/{worker}/{slug}/start", f"cashpilot-{slug}-p{proxy}"
        body: dict[str, object] = {"expected_container": (inspect(me) or {}).get("Id")}
        status, value = stack.http.call("POST", path, body, timeout=150)
        detail = value.get("detail") if isinstance(value, dict) else None
        if status == 409 and isinstance(detail, dict) and detail.get("error") == "confirm_proxy_start_targets":
            status, value = stack.http.call("POST", path, {**body, **{k: detail[k] for k in ("expected_containers", "group_approval") if k in detail}}, timeout=150)
        return f"HTTP {status}" + ("" if status < 300 else f": {str(value)[:250]}")

    settle("all copies running", lambda: all(map(running, copies)), 60)
    run.check("every copy runs, two of them in one tunnel", all(map(running, copies)) and all(within(n, shared) for n in plain), f"tunnels: {', '.join(sorted(tunnels()))}")

    if run.args.broken != "no-trip":
        docker("rm", "-f", shared)
        run.note(f"tunnel removed: {state(plain)}")
        for slug in slugs[:2]:
            run.note(f"the owner starts {slug}: {start(slug)}")
        settle("copies back", lambda: all(within(n, shared) for n in plain), 75)
        run.check(REMOVED, all(within(n, shared) for n in plain), state(plain))

        gate = lambda: {n for n, up in tunnels().items() if "-gate-" in n and up}  # noqa: E731
        old_gates = gate()
        before = {name: (inspect(name) or {}).get("Id") for name in (shared, own)}
        began = time.monotonic()
        docker("update", "--restart", "unless-stopped", shared, own)
        source = inspect(shared) or {}
        docker("restart", "-t", "20", "cashpilot-worker")  # as after an update of the worker; it looks for old tunnels when it starts
        if again:
            trip_during_replacement(run, source, shared, run.args.trip_and_restart or "moving")
            settle("both copies held", lambda: not any(map(running, plain)) and all(report().get(n, {}).get("tripped") for n in plain), 150)
            told = [x for x in sh("docker", "logs", "--since", "6m", "cashpilot-worker").stderr.splitlines() if "WARNING" in x]
            for line in list(dict.fromkeys(told))[-8:]:
                run.note("worker: " + line[:330])
            run.check(HELD, not any(map(running, plain)) and all(report().get(n, {}).get("tripped") is True for n in plain), state(plain))
            if run.args.broken:
                return
            run.check("the worker's log says why", any("started again and never showed how it stopped" in x for x in told))
            woke: list[str] = []
            settle("a copy wakes up", lambda: woke.extend(filter(running, plain)) or woke, 75)
            run.check("both copies stay stopped", not woke, ", ".join(woke) or f"watched for 75 s; {state(plain)}")
            settle("the copy in the other tunnel", lambda: within(copies[2], own), 60)
            run.check("the copy in the other tunnel is not held", within(copies[2], own) and report()[copies[2]].get("tripped") is False, state(copies[2:]))
            return
        new = lambda: all((c := inspect(n)) and c["Id"] != old for n, old in before.items())  # noqa: E731
        settle("both tunnels replaced", new, 200)
        run.check("control: the worker replaced both tunnels by itself", new(), f"after {time.monotonic() - began:.0f} s")
        good = lambda: all(within(n, shared) for n in plain) and within(copies[2], own)  # noqa: E731
        settle("every copy in its new tunnel", good, 45)
        stack.address_known()
        settle("a report from after it", lambda: report() and all(n in report() for n in copies), 70)
        run.check(MOVED, good(), state(copies))
        logs = sh("docker", "logs", "--since", "6m", "cashpilot-worker")
        warnings = [x for x in (logs.stdout + logs.stderr).splitlines() if "WARNING" in x]
        for line in list(dict.fromkeys(warnings))[-8:]:
            run.note("worker: " + line[:330])
        if run.args.broken:
            return
        began = time.monotonic()
        settle("the old tunnels and their gate gone", lambda: len(tunnels()) == 3 and not gate() & old_gates, 60)
        run.check("the old tunnels and the old gate are gone", len(tunnels()) == 3 and not gate() & old_gates, f"after {time.monotonic() - began:.0f} s: {tunnels()}")
        run.check(f"the copy behind the gate, {copies[2]}, runs in the new {own} with a new gate", within(copies[2], own) and len(gate()) == 1 and not gate() & old_gates and report()[copies[2]].get("tripped") is False, f"gate {', '.join(old_gates)} -> {', '.join(gate())}; {state(copies[2:])}")
        run.check("the server shows no copy as tripped", all(report()[n].get("tripped") is False for n in copies), state(copies))
        told = [x for x in warnings if "socket proxy refused to read the watchdog" in x]
        want = 2 if run.args.older_socket_proxy else 0
        run.check(f"the worker's log names an older socket proxy {want} times, once per tunnel" if want else "the worker's log names no older socket proxy", len(told) == want, f"{len(told)} lines")

    pid = (inspect(shared) or {})["State"]["Pid"]
    began = time.monotonic()
    if run.args.broken != "no-trip":
        trip(pid)
        gone = wait_for("the tunnel ended", lambda: (c := inspect(shared)) and not c["State"]["Running"] and c, 30, 0.5)
        run.check("the tunnel stops by itself", gone["State"]["ExitCode"] == 86, f"exit code {gone['State']['ExitCode']} after {time.monotonic() - began:.0f} s")
    settle("both copies stopped", lambda: not any(map(running, plain)), 80)
    run.check(STOPPED, not any(map(running, plain)), f"after {time.monotonic() - began:.0f} s")
    if run.args.broken:
        return
    woke = []
    settle("a copy wakes up", lambda: woke.extend(filter(running, [*plain, shared])) or woke, 75)
    run.check("both copies and their tunnel stay stopped", not woke, ", ".join(woke) or f"watched for 75 s; {state(plain)}")
    run.check("the copy in the other tunnel runs on", within(copies[2], own))


if __name__ == "__main__":
    run.main(body)
