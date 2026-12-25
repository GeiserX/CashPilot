#!/usr/bin/env python3
"""Part I: 3.x and 4.0 side by side: how soon do commands work after both containers were made again?"""

from __future__ import annotations

import time
from urllib.parse import urlsplit

from stagea import ALPINE, HARMLESS, NEW, OLD, RUN_LABEL, Run, Stack, docker, guard, inspect

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
ROUNDS = 3
run = Run("i", __doc__, {"no-worker": "4.0.0: every command works once the server has the new address"})


def addresses() -> dict[str, str]:
    nets = (inspect(WORKER) or {}).get("NetworkSettings", {}).get("Networks", {})
    return {name: net["IPAddress"] for name, net in nets.items() if net.get("IPAddress")}


def round_trip(run: Run, stack: Stack, slug: str) -> tuple[bool, str]:
    """Make both containers again with a new address for the worker, then stop and start the earner at once."""
    before = addresses()
    docker("rm", "-f", WORKER)
    # A container that holds the old addresses for a moment, so the new worker gets others.
    holder = f"cp-stage-a-holder-{run.id}"
    nets = list(before)
    docker("run", "-d", "--name", holder, "--label", f"{RUN_LABEL}={run.id}", "--network", nets[0], ALPINE, "sleep", "300")
    for net in nets[1:]:
        docker("network", "connect", net, holder)
    stack.compose("up", "-d", "--force-recreate")
    docker("rm", "-f", holder)
    began = time.monotonic()
    if run.args.broken == "no-worker":
        docker("stop", WORKER)
    stack.wait_healthy()
    healthy = time.monotonic() - began
    seen = next(iter(stack.admin.ok("GET", "/api/workers")))
    stale = urlsplit(seen["url"]).hostname not in addresses().values()
    asked = time.monotonic()
    status, value = stack.admin.call("POST", f"/api/services/{slug}/stop", timeout=150)
    took = time.monotonic() - asked
    first = f"first stop: HTTP {status} after {took:.1f} s" + ("" if status < 300 else f" {str(value)[:120]}")

    try:
        stack.address_known()
        right = f"{time.monotonic() - began:.0f} s"
    except TimeoutError:
        right = "not within 90 s"
    codes = [stack.admin.call("POST", f"/api/services/{slug}/{what}", timeout=150)[0] for what in ("stop", "start")]
    note = f"address changed: {before != addresses()}; healthy after {healthy:.1f} s; shown as {seen['status']} with {'the old' if stale else 'the new'} address; {first}; new address known after {right}; then stop and start: {codes}"
    return all(c < 300 for c in codes), note


def body(run: Run) -> None:
    run.begin([f"install {OLD}, deploy one earner, {ROUNDS} times: make both containers again, stop the earner at once, note answers and times", f"the same with {NEW}"])
    guard(run, fixed_names=True)
    run.on_cleanup("holder", lambda: docker("rm", "-f", f"cp-stage-a-holder-{run.id}", check=False))
    for version in (NEW,) if run.args.broken else (OLD, NEW):
        stack = Stack(run, version, folder=run.dir / f"install-{version}")
        stack.up()
        stack.wait_healthy()
        stack.register_owner()
        stack.worker()
        slug = stack.add_custom(f"Again {run.id}", HARMLESS)
        stack.deploy(slug)
        good = []
        for n in range(1 if run.args.broken else ROUNDS):
            fine, note = round_trip(run, stack, slug)
            good.append(fine)
            run.note(f"{version}, round {n + 1}: {note}")
        # 3.x is only the measure to compare with: its worker can need seconds more until it listens.
        if version == NEW:
            run.check(f"{version}: every command works once the server has the new address", all(good))
        stack.remove()


if __name__ == "__main__":
    run.main(body)
