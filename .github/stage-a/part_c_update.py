#!/usr/bin/env python3
"""Part C: the update from the dashboard, on a real Docker host, and updates that fail."""

from __future__ import annotations

import os
import subprocess
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from datetime import datetime

from stagea import HARMLESS, NEW, OLD, Run, Stack, docker, guard, inspect, sh, shipped_compose, wait_for

REGISTRY = os.environ.get("STAGE_A_REGISTRY", "127.0.0.1:5000")
SERIES = ".".join(NEW.split(".")[:2])
OLD_SERIES = ".".join(OLD.split(".")[:2])
BOTH = ("cashpilot-ui", "cashpilot-worker")
#: A worker reports every 60 seconds, so one missed report costs about that long.
ADDRESS_LIMIT = 75.0
run = Run(
    "c", __doc__, {"good-tag": "missing tag: the old containers keep running", "no-new-image": "4.0 update: new worker"},
    lambda p: p.add_argument("--late-server", type=float, metavar="SECONDS", help="hold each new server until the new worker's first report has failed; the server must have the worker's address after so many seconds"),
)


@contextmanager
def late_server(run: Run) -> Iterator[None]:
    """The new server does not listen before the new worker's first report has failed."""
    if run.args.late_server is None:
        yield
        return
    events = subprocess.Popen(["docker", "events", "--filter", "container=cashpilot-ui", "--filter", "event=start", "--format", "{{.Action}}"], text=True, stdout=subprocess.PIPE)
    said: list[str] = []

    def refused() -> list[str]:
        logs = sh("docker", "logs", "cashpilot-worker", check=False)
        return [x for x in (logs.stdout + logs.stderr).splitlines() if "Heartbeat to" in x and "failed" in x]

    def hold() -> None:
        assert events.stdout
        if not events.stdout.readline():
            return
        docker("pause", "cashpilot-ui")
        try:
            said.extend(wait_for("a failed report", refused, 20, 0.2))
        except TimeoutError:
            pass
        finally:
            docker("unpause", "cashpilot-ui")

    holder = threading.Thread(target=hold)
    holder.start()
    try:
        yield
        holder.join(30)
    finally:
        events.kill()
        holder.join(30)
    run.check("control: the new worker's first report failed", bool(said), (said or [""])[0][:200])


def ids() -> dict[str, str]:
    return {n: (inspect(n) or {}).get("Id", "") for n in BOTH}


def publish_next(run: Run) -> None:
    """Give the tag 4.0 in the test registry a newer image: same program, one label more."""
    for repo in ("cashpilot", "cashpilot-worker"):
        target = f"{REGISTRY}/drumsergio/{repo}:{SERIES}"
        sh("docker", "build", "-q", "-t", target, "-", stdin=f"FROM drumsergio/{repo}:{NEW}\nLABEL cashpilot.stagea-next={run.id}\n")
        docker("push", "-q", target)


def publish_original() -> None:
    for repo in ("cashpilot", "cashpilot-worker"):
        target = f"{REGISTRY}/drumsergio/{repo}:{SERIES}"
        docker("tag", f"drumsergio/{repo}:{NEW}", target)
        docker("push", "-q", target)


def allow_updates(stack: Stack) -> int:
    worker = stack.worker()
    stack.http.ok("POST", "/api/config", {"data": {f"worker_{worker['client_id']}_upgrade_mode": "managed"}})
    return worker["id"]


def press(stack: Stack, worker_id: int) -> tuple[int, str]:
    status, value = stack.http.call("POST", f"/api/update?worker_id={worker_id}", timeout=150)
    return status, str(value)[:300]


def helper_done() -> bool:
    c = inspect("cashpilot-updater")
    return c is None or not c["State"]["Running"]


def updated(run: Run, stack: Stack, label: str, earner: dict, version: str = NEW) -> bool:
    old, worker_id = ids(), allow_updates(stack)
    # Behind the socket proxy the worker cannot see the server's container. The button then updates
    # the worker, and the page says how to update the server by hand.
    info = stack.http.ok("GET", f"/api/update-info?worker_id={worker_id}")
    run.check(f"{label}: the page says the server is updated by hand", info.get("ui_by_hand") is True, f"ui_by_hand={info.get('ui_by_hand')}")
    status, text = press(stack, worker_id)
    if not run.check(f"{label}: the dashboard starts it", status == 200, f"HTTP {status} {text}"):
        return False
    try:
        wait_for("worker replaced", lambda: helper_done() and ids()["cashpilot-worker"] not in ("", old["cashpilot-worker"]), 90, 2)
        fresh = True
    except TimeoutError as exc:
        fresh = False
        run.note(str(exc))
    if not run.check(f"{label}: new worker", fresh):
        return False
    run.check(f"{label}: the button leaves the server alone", ids()["cashpilot-ui"] == old["cashpilot-ui"])
    run.attempt(f"{label}: new worker online beside the old server", lambda: wait_for("version", lambda: stack.worker().get("system_info", {}).get("version") == version, 150, 3) and version)
    stack.compose("pull")
    with late_server(run):
        res = stack.compose("up", "-d", check=False)
    run.check(f"{label}: docker compose pull and up update the server", res.returncode == 0 and ids()["cashpilot-ui"] not in ("", old["cashpilot-ui"]), res.stderr.strip()[-250:] if res.returncode else "")
    run.attempt(f"{label}: server healthy again", lambda: "version " + stack.wait_healthy())
    run.attempt(f"{label}: sign in", stack.login)
    run.attempt(f"{label}: worker online with the new version", lambda: wait_for("version", lambda: stack.worker().get("system_info", {}).get("version") == version, 150, 3) and version)
    # `up` made a new worker too, often with another address, while the server still shows the old report.
    limit = run.args.late_server or ADDRESS_LIMIT
    began = datetime.fromisoformat((inspect("cashpilot-worker") or {})["State"]["StartedAt"][:19] + "+00:00").timestamp()
    try:
        stack.address_known(limit + 60)
        took = f"{time.time() - began:.0f} s after the worker started"
    except TimeoutError as exc:
        took = str(exc)
    run.check(f"{label}: the server has the new worker's address within {limit:.0f} s", time.time() - began <= limit, took)
    now = inspect(earner["Name"].lstrip("/")) or {}
    run.check(f"{label}: earner untouched", now.get("Id") == earner["Id"] and now["State"]["StartedAt"] == earner["State"]["StartedAt"])
    return True


def failed(run: Run, stack: Stack, label: str, compose: str, want: int, earner: dict) -> None:
    path = stack.dir / "docker-compose.yml"
    good, old, worker_id = path.read_text(), ids(), allow_updates(stack)
    path.write_text(compose)
    status, text = press(stack, worker_id)
    run.check(f"{label}: answer", status == want, f"HTTP {status} {text}")
    try:
        wait_for("helper finished", helper_done, 120)
        same = ids() == old and all((inspect(n) or {})["State"]["Running"] for n in BOTH)
        run.check(f"{label}: the old containers keep running", same)
    finally:
        path.write_text(good)
    run.attempt(f"{label}: worker still takes commands", lambda: (stack.http if ids() == old else (stack.wait_healthy(), stack.login())) and stack.service("GET", earner["slug"], "logs") and None)


def deploy(run: Run, stack: Stack) -> dict:
    slug = stack.add_custom(f"Keep {run.id}", HARMLESS)
    return {**stack.deploy(slug), "slug": slug}


def body(run: Run) -> None:
    run.begin([
        f"install {NEW} from the shipped file, deploy one harmless earner",
        "press update with nothing allowed: refused",
        f"put a newer image behind the tag {SERIES} in the test registry, press update: server and worker replaced, earner untouched",
        "press update with a tag that does not exist, a broken file and an unset variable: old containers keep running",
        f"install {OLD} from its own shipped file, change the tags to {SERIES}, press update: now on the Rust images",
        "press update once more there, then take the 4.0 compose file as UPGRADING.md says",
    ])
    guard(run, fixed_names=True)
    if sh("curl", "-fsS", f"http://{REGISTRY}/v2/", check=False).returncode:
        raise RuntimeError(f"no registry at {REGISTRY}: run prepare-docker.sh and build-images.sh first")
    publish_original()
    run.on_cleanup("registry tag", publish_original)

    stack = Stack(run, NEW)
    stack.up()
    stack.wait_healthy()
    stack.register_owner()
    worker = stack.worker()
    earner = deploy(run, stack)
    status, text = press(stack, worker["id"])
    run.check("an update nobody allowed is refused", status == 409, f"HTTP {status} {text}")
    if run.args.broken != "good-tag":
        if run.args.broken != "no-new-image":
            publish_next(run)
        if not updated(run, stack, "4.0 update", earner):
            return
    text = (stack.dir / "docker-compose.yml").read_text()
    missing = text.replace(f":{SERIES}\n", f":{SERIES}.987\n")
    if run.args.broken == "good-tag":
        publish_next(run)
        missing = text
    failed(run, stack, "missing tag", missing, 200, earner)
    if run.args.broken:
        return
    failed(run, stack, "broken file", text.replace("services:\n", "services: [\n", 1), 409, earner)
    failed(run, stack, "missing variable", text.replace(f"image: drumsergio/cashpilot-worker:{SERIES}", "image: drumsergio/cashpilot-worker:${CASHPILOT_TAG_NOT_SET}"), 200, earner)
    stack.remove()

    publish_original()
    old = Stack(run, OLD, folder=run.dir / "install3")
    old.up()
    run.check(f"{OLD} install starts", old.wait_healthy() == OLD)
    old.register_owner()
    old.worker()
    earner = deploy(run, old)
    compose = shipped_compose(OLD)
    changed = compose.replace(f"image: drumsergio/cashpilot:{OLD_SERIES}", f"image: drumsergio/cashpilot:{SERIES}").replace(f"image: drumsergio/cashpilot-worker:{OLD_SERIES}", f"image: drumsergio/cashpilot-worker:{SERIES}")
    run.check("the 3.x file has the tags we change", changed != compose)
    old.write(changed)
    if not updated(run, old, "3.x to 4.0 update", earner):
        return
    publish_next(run)
    if not updated(run, old, "4.0 update inside the 3.x file", earner):
        return
    res = old.compose("up", "-d", check=False)
    run.check("the 3.x file with 4.0 tags also starts by hand", res.returncode == 0, res.stderr.strip()[-250:] if res.returncode else "")
    old.write(shipped_compose(NEW))
    res = old.compose("up", "-d", "--remove-orphans", check=False)
    run.check("the 4.0 compose file starts over it", res.returncode == 0, res.stderr.strip()[-250:] if res.returncode else "")
    run.attempt("server healthy on the 4.0 file", old.wait_healthy)
    run.attempt("sign in on the 4.0 file", old.login)
    run.attempt("worker online on the 4.0 file", lambda: old.worker() and None)
    proxy = inspect("cashpilot-socket-proxy") or {}
    run.check("the socket proxy is the 4.0 one", "cashpilot-socket-proxy" in proxy.get("Config", {}).get("Image", ""), proxy.get("Config", {}).get("Image", ""))
    now = inspect(earner["Name"].lstrip("/")) or {}
    run.check("earner of 3.x still the same container", now.get("Id") == earner["Id"] and now["State"]["Running"])
    run.attempt("the server has the worker's new address", old.address_known)
    run.attempt("4.0 stops and starts the earner 3.x made", lambda: (old.service("POST", earner["slug"], "stop"), old.service("POST", earner["slug"], "start")) and None)


if __name__ == "__main__":
    run.main(body)
