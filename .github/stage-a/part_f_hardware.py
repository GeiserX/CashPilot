#!/usr/bin/env python3
"""Part F: Activity reading on real traffic, and GPU and miner reading as far as this host allows."""

from __future__ import annotations

import json
import platform
import time
from pathlib import Path

from stagea import ALPINE, Run, close_stack, docker, inspect, open_stack, wait_for

run = Run("f", __doc__, {"activity-off": "Activity counts the earner's connections"})


def body(run: Run) -> None:
    run.begin([
        "a 4.0 install with one container that opens a web page every 5 seconds",
        "Activity switched on for the box: one full window (5 minutes) must show those connections",
        "what the host has: GPU, NVIDIA runtime, processor type, compared with what the worker reports",
    ])
    docker("pull", "-q", ALPINE)
    stack = open_stack(run)
    worker = stack.worker()
    slug = stack.add_custom(f"Traffic {run.id}", ALPINE, "sh -c 'while true; do wget -q -T 5 -O /dev/null http://example.com; sleep 5; done'")
    name = stack.deploy(slug)["Name"].lstrip("/")
    if run.args.broken != "activity-off":
        stack.http.ok("POST", "/api/activity/settings", {"worker_id": worker["id"], "enabled": True})
        run.record("PASS", "Activity switched on", "")

    info = wait_for("system info", lambda: stack.worker().get("system_info"), 60)
    arch = platform.machine()
    run.check("worker reports the processor type", info.get("arch") in (arch, {"aarch64": "arm64", "x86_64": "amd64"}.get(arch)), f"{info.get('arch')} on {arch}")
    vendors = {"0x10de": "nvidia", "0x1002": "amd", "0x8086": "intel"}
    cards = sorted({vendors[v] for p in Path("/sys/class/drm").glob("card[0-9]*/device/vendor") if (v := p.read_text().strip()) in vendors})
    if cards:
        text = json.dumps(info.get("gpu"))
        run.check("worker sees the GPU of this host", all(v in text for v in cards), f"host: {cards}, worker: {text[:200]}")
        run.not_tested("a miner on the GPU", "it needs a real pool account; test it by hand on the approved box")
    else:
        gpu = info.get("gpu") or {}
        run.check("worker reports no GPU on a host without one", gpu.get("available") is False, json.dumps(gpu)[:200])
        run.not_tested("GPU detection, GPU grant and GPU miners", "this host has no GPU")
    run.not_tested("miner reading (hashrate, shares)", "it needs a real miner on a real pool account" + ("" if arch == "x86_64" else "; most miner images are amd64 only"))

    seconds = 90 if run.args.broken else 700

    def seen() -> str | None:
        data = stack.http.ok("GET", "/api/activity/summary")
        for box in data["workers"]:
            for row in box["containers"]:
                if row["container"] == name and (row["remotes_total"] or row["opens_last"]):
                    return f"status {row['status']}, {row['opens_last']} opens, {row['remotes_total']} remotes, ports {json.dumps(row['top_ports'])[:80]}"
        return None

    start = time.monotonic()
    run.attempt("Activity counts the earner's connections", lambda: wait_for("a window with traffic", seen, seconds, 5))
    run.note(f"waited {time.monotonic() - start:.0f} s for it (a window is 300 s)")
    run.check("the earner ran all the time", (inspect(name) or {}).get("RestartCount") == 0)
    stack.service("DELETE", slug)
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)
