#!/usr/bin/env python3
"""Part O: copies behind a proxy, while the computer's own public address changes under them."""

from __future__ import annotations

import json
import re
import time

from proxylab import EXIT, OWN, PROXY, ROUND, THIRD, Internet, compose, leftovers, running, tunnel_image, tunnels
from stagea import HARMLESS, NEW, Run, Stack, docker, guard, inspect, secret, sh, wait_for

#: From the change to a stop: one round, the lookup and the probe, and Docker's time to stop three containers.
STOP_WITHIN = ROUND + 25

A, B, C = "the copies keep running over several rounds", "the own address becomes a third one: the copies keep running", "the own address becomes the exit: the copies stop"
A_PROBES, D, E = "no extra probe while the own address stays the same", "start while the addresses are equal: refused", "address lookup down: the copies keep running"
run = Run("o", __doc__, {"old-worker": C, "old-socket-proxy": C, "own-moves": A_PROBES, "third-is-exit": B, "lookup-gives-exit": E, "not-equal": D})


def body(run: Run) -> None:
    run.begin([
        f"a made-up internet inside this machine: a proxy with exit {EXIT}, the address pages, and a lookup page for the own address",
        "the real tunnel image plus the certificate of those pages, and a 4.0 install that checks its own address every 10 s",
        "two harmless services and a copy of each through the proxy: one in a plain tunnel, one behind a gate",
        "own address the same, a third one, lookup down: the copies must run on; own address equal to the exit: all must stop",
        "worker restart: still stopped; start while equal: refused; start after it differs again: works",
    ])
    guard(run, fixed_names=True)
    if docker("volume", "ls", "-q", "--filter", "name=^bitping-data"):
        raise RuntimeError("refused: this Docker already has data of the second service")
    run.on_cleanup("gate networks and data", leftovers)
    net = Internet(run)
    net.asks = run.args.broken != "old-worker"
    stack = Stack(run, NEW, compose=compose(tunnel_image(net), *{"old-worker": ["worker"], "old-socket-proxy": ["socket-proxy"]}.get(run.args.broken or "", [])))
    stack.up()
    stack.wait_healthy()
    stack.register_owner()
    worker = stack.worker()["id"]

    plain = stack.add_custom(f"Own {run.id}", HARMLESS)
    stack.deploy(plain)
    # A service whose program needs NET_RAW gets a gate of its own. Our harmless image runs in its place,
    # with a made-up login, so the provider's program is never started.
    gated = "bitping"
    stack.joined("POST", f"/api/deploy/{gated}", {"image": HARMLESS, "env": {"BITPING_EMAIL": "nobody@example.com", "BITPING_PASSWORD": secret()}, "step_up_password": stack.password})
    direct = [f"cashpilot-{plain}", f"cashpilot-{gated}"]
    wait_for("both services running", lambda: all(map(running, direct)), 60)
    proxy = stack.http.ok("POST", "/api/proxies", {"name": "made up", "kind": "socks5", "host": PROXY, "port": 1080})["id"]
    began = time.time()
    for slug, needs in ((plain, []), (gated, ["net_raw"])):
        stack.http.ok("POST", f"/api/proxies/{proxy}/copies", {"worker_id": worker, "slug": slug, "acknowledged": needs, "step_up_password": stack.password}, timeout=150)
    copies = {slug: f"cashpilot-{slug}-p{proxy}" for slug in (plain, gated)}
    up = lambda: all(map(running, copies.values())) and all(tunnels().values())  # noqa: E731
    wait_for("both copies running", up, 60)
    seen = tunnels()
    run.check("two copies run through the made-up proxy, one of them behind a gate", up() and len(seen) == 3 and any("gate" in n for n in seen), f"{', '.join(sorted(seen))}; the pages saw {net.count('exit', began)} probes")
    broken = run.args.broken

    if broken in (None, "own-moves"):
        net.rounds(2)  # the worker may still hold the answer from before the copies
        began = time.time()
        for turn in range(4):
            if broken:
                net.say(EXIT, THIRD if turn % 2 == 0 else OWN)
            net.rounds(1)
        run.check(A, up())
        run.check(A_PROBES, net.count("exit", began) == 0, f"{net.count('own', began)} lookups, {net.count('exit', began)} probes")
    if broken in (None, "third-is-exit"):
        began = time.time()
        net.say(EXIT, EXIT if broken else THIRD)
        net.rounds(3, stops=bool(broken))
        run.check(B, up(), f"{net.count('exit', began)} probes")
        if not broken:
            run.check("the third address made the worker look at the exit", net.count("exit", began) >= 1)
    if broken in (None, "lookup-gives-exit"):
        net.say(EXIT, EXIT if broken else None)
        net.rounds(3, stops=bool(broken))
        run.check(E, up())
        net.say(EXIT, OWN)
    if broken in ("own-moves", "third-is-exit", "lookup-gives-exit"):
        return

    net.rounds(1)
    changed = time.monotonic()
    net.say(EXIT, EXIT)
    try:
        wait_for("everything behind the proxy stopped", lambda: not any(map(running, copies.values())) and not any(tunnels().values()), STOP_WITHIN, 0.5)
    except TimeoutError:
        pass
    left = [n for n in (*copies.values(), *tunnels()) if running(n)]
    run.check(C, not left, f"still running after {time.monotonic() - changed:.0f} s: {', '.join(left)}" if left else f"copies, tunnels and gate after {time.monotonic() - changed:.0f} s")
    if broken in ("old-worker", "old-socket-proxy"):
        run.check("control: both copies run on", up(), f"{net.count('own', 0)} lookups in all")
        if broken == "old-socket-proxy":
            logs = sh("docker", "logs", "cashpilot-worker")
            told = [line for line in (logs.stdout + logs.stderr).splitlines() if "exit of the tunnel" in line and re.search(r"refuse|denied|not allow", line)]
            run.check("control: the worker's log says that the probe was refused", told, told[-1] if told else "no such line")
        return
    if left:
        raise RuntimeError("nothing stopped, so there is nothing to look at after it")
    run.check("the services outside the proxy run on", all(map(running, direct)))

    def shown() -> bool:
        info = next(w for w in stack.http.ok("GET", "/api/workers") if w["id"] == worker)["system_info"]
        info = json.loads(info) if isinstance(info, str) else info
        rows = {row["slug"]: row for row in info.get("proxied") or []}
        return all(rows.get(s, {}).get("tripped") is True and rows[s]["status"] != "running" for s in copies)

    if not broken:
        run.attempt("the server shows both copies as stopped by the check", lambda: wait_for("tripped in the worker's report", shown, 90, 2) and None)

    docker("restart", "-t", "20", "cashpilot-worker")
    net.rounds(1)
    began, woke = time.monotonic(), []
    while not broken and time.monotonic() - began < 75:  # the worker's repair runs with each report, once a minute
        woke = [n for n in (*copies.values(), *tunnels()) if running(n)]
        if woke:
            break
        time.sleep(1)
    if not broken:
        run.check("still stopped after the worker restarted", not woke, ", ".join(woke) or "watched for 75 s, one report and more")

    def start(slug: str) -> tuple[int, str]:
        status, value = stack.http.call("POST", f"/api/proxies/{proxy}/copies/{worker}/{slug}/start", {"expected_container": (inspect(copies[slug]) or {}).get("Id")}, timeout=150)
        return status, str(value)[:200]

    if broken == "not-equal":
        net.say(EXIT, OWN)  # no waiting: with no copy running the worker looks only when a start asks
    answers = {slug: start(slug) for slug in copies}
    woke = [n for n in copies.values() if running(n)]
    run.check(D, all(status >= 400 for status, _ in answers.values()) and not woke, "; ".join(f"HTTP {s}: {t}" for s, t in answers.values()))
    if broken:
        return
    net.say(EXIT, OWN)
    answers = {slug: start(slug) for slug in copies}
    run.check("start after the addresses differ again: works", all(status < 300 for status, _ in answers.values()) and up(), "; ".join(f"HTTP {s}" + ("" if s < 300 else f": {t}") for s, t in answers.values()))
    net.rounds(2)
    run.check("and they keep running", up())


if __name__ == "__main__":
    run.main(body)
