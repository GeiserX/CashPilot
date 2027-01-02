#!/usr/bin/env python3
"""Pair a worker with its server over pinned TLS, with real images and a real Docker.

    tests/e2e/fleet_pairing.py <folder with the Linux programs> [--break wrong-pin|plain-http]

It starts the shipped docker-compose.yml with two workers and goes through docs/fleet-transport.md,
sections 7 and 8, the way an owner does. Worker `two` is never paired. Two containers run from
before the start and must never be touched: one that looks like an earner, one of somebody else.

Two controls show that the check can fail. Each one breaks the paired worker, and then the same
test that said "still pinned" has to say why it is not:

    wrong-pin    the worker expects another certificate key than the server has
    plain-http   the worker talks plain HTTP again while the server has it as paired

Both run every time. With --break the same break comes without a warning, so the whole check
must end red. That is for a look by hand.

Exit 0: every step passed. Exit 1: the last lines say which step failed and why.
fleet_stack.py says what it needs. It takes about 7 minutes: a worker reports once a minute.
"""

from __future__ import annotations

import argparse
import json
import re
import signal
import sys
import time
from pathlib import Path

from fleet_stack import IMAGES, Failed, Page, Stack, docker, run, wait

HEX = "[0-9a-f]{64}"
# A worker reports every 60 seconds. One that comes back from another address waits 90 more.
REPORT, NEW_ADDRESS = 75, 200


CLOCK = "while :; do date +%s; sleep 1; done"


class Earners:
    """Two containers that print the time every second, so a stop, a pause or a restart shows."""

    def __init__(self, stack: Stack):
        labels = ("cashpilot.managed=true", "cashpilot.service=honeygain", "cashpilot.deployed-by=worker")
        self.names = {"cashpilot-honeygain": labels, "somebody-elses": ()}
        self.since = int(time.time())
        for name, marks in self.names.items():
            options = [word for mark in marks for word in ("--label", mark)]
            stack.run_beside(name, *options, "--no-healthcheck", "--entrypoint", "sh", IMAGES["worker"], "-c", CLOCK)
        self.before = self.state()

    def state(self) -> str:
        form = "{{.Id}} {{.State.Status}} {{.State.Pid}} {{.State.StartedAt}} {{.RestartCount}}"
        return docker("inspect", *self.names, "--format", form)

    def check(self, when: str) -> None:
        events = ["events", "--since", self.since, "--until", int(time.time()), "--format", "{{.Action}}"]
        for name in self.names:
            events += ["--filter", f"container={name}"]
        odd = sorted(set(docker(*events).split("\n")) - {"", "create", "start"})
        beats = [[int(line) for line in docker("logs", name).split()] for name in self.names]
        gap = max((b - a for times in beats for a, b in zip(times, times[1:], strict=False)), default=0)
        step(f"no earner was touched {when}", self.state() == self.before and not odd, f"events: {odd or 'none'}")
        print(f"         longest pause between two of their lines: {gap} s", flush=True)


def step(what: str, passed: object, why: str = "") -> None:
    """Print one line, and end the check when the step failed."""
    if not passed:
        raise Failed(f"{what}{f' ({why})' if why else ''}")
    print(f"{time.monotonic() - STARTED:6.0f}s ok  {what}", flush=True)


class Pairing:
    def __init__(self, stack: Stack, broken: str | None):
        self.stack, self.broken, self.page = stack, broken, Page(stack.ui)

    def last(self, name: str) -> str:
        """The time of the newest report. Read it after a change, so that only later ones count."""
        worker = wait(lambda: self.page.workers().get(name), 90)
        if not worker:
            raise Failed(f"the server does not list {name}")
        return worker["last_heartbeat"]

    def report(self, name: str, state: str, after: str | None = None, seconds: float = NEW_ADDRESS) -> dict | None:
        """Wait for a report of this worker, newer than `after`, that puts it in this state.

        The report must also say that the server can use the worker. The first report of a new
        worker only gets it a key, and the next one confirms that key. A worker that starts before
        the socket proxy says that it has no Docker, until its next report.
        """

        def look():
            worker = self.page.workers().get(name)
            good = worker and worker["status"] == "online" and worker["link"]["state"] == state
            good = good and worker["enrollment"] == "confirmed" and worker["system_info"].get("docker_available")
            return worker if good and worker["last_heartbeat"] != after else None

        return wait(look, seconds)

    def seen(self, name: str) -> str:
        worker = self.page.workers().get(name) or {}
        docker_there = (worker.get("system_info") or {}).get("docker_available")
        return (
            f"{name} is {worker.get('status')}, key {worker.get('enrollment')}, Docker {docker_there}, "
            f"link {worker.get('link')}, last report {worker.get('last_heartbeat')}"
        )

    def restart(self, who, state: str) -> None:
        """Restart the server or a worker. Both workers must report again in the state they had."""
        self.stack.restart(who)
        old = {name: self.last(name) for name in ("one", "two")}
        for name, want in (("one", state), ("two", "legacy")):
            what = "the server" if who == "ui" else f"worker {who}"
            step(
                f"{name} is still {want} after a restart of {what}", self.report(name, want, old[name]), self.seen(name)
            )

    def not_pinned(self, after: str | None, seconds: float = NEW_ADDRESS) -> list[str]:
        """Why worker 1 is not safely pinned. Empty when it is. The controls use the same test."""
        why = []
        worker = self.report("one", "pinned", after, seconds)
        if not worker:
            why.append(f"no new report as pinned: {self.seen('one')}")
        elif worker["link"]["id"] != self.id:
            why.append("the server has pinned another id")
        plain = self.stack.plain_http(2, self.stack.worker_url(1) + "/api/status")
        if plain != 426:
            why.append(f"its port 8081 answers plain HTTP with {plain}, not with 426")
        return why

    def reach(self, when: str) -> None:
        """The server asks worker 1, over the worker's port, for the log of an earner."""
        code, text = self.page.get(f"/api/services/honeygain/logs?worker_id={self.ids['one']}&lines=5")
        step(
            f"the server reaches worker one {when}", code == 200 and re.search(r"\d{10}", text), f"{code} {text[:200]}"
        )

    def break_it(self, how: str) -> None:
        """Make the paired worker one of the two kinds that must never count as pinned."""
        if how == "wrong-pin":
            other = self.pins["CASHPILOT_UI_KEY"]
            other = other[:-1] + ("0" if other[-1] != "0" else "1")
            self.stack.change(1, self.pins | {"CASHPILOT_UI_KEY": other})
        else:
            self.stack.change(1, {})
            step("the unpair command works in the container", "Unpaired" in self.stack.inside(1, "cashpilot", "unpair"))

    def control(self, how: str, sign) -> None:
        """Break the worker. The test for a pinned worker must go red, for both of its reasons.

        A worker with another CASHPILOT_UI_KEY drops its pin and waits for that other server
        (docs/fleet-transport.md, section 7), so its port takes plain HTTP in both controls.
        """
        self.break_it(how)
        step(f"control {how}: the worker or the page names the cause", wait(sign, 90), self.seen("one"))
        why = self.not_pinned(self.last("one"), seconds=REPORT)
        red = len(why) == 2 and why[0].startswith("no new report") and why[1].startswith("its port 8081")
        step(f"control {how}: the check goes red", red, f"it found only {why}")
        print("         " + "\n         ".join(why), flush=True)

    def go(self) -> None:
        stack, page = self.stack, self.page
        earners = Earners(stack)
        stack.up()
        page.sign_up(lambda: stack.logs("ui"))
        step("the server starts and its owner signs up", True)
        for name in ("one", "two"):
            step(f"{name} joins as Legacy", self.report(name, "legacy"), self.seen(name))
        self.ids = {name: worker["id"] for name, worker in page.workers().items()}
        self.reach("as Legacy")
        earners.check("by the start")

        key = re.search(rf'id="ui-key-full" value="({HEX})"', page.get("/fleet")[1])
        step("the Fleet page shows the server's id", key)
        self.pins = {"CASHPILOT_UI_KEY": key[1], "CASHPILOT_UI_FLEET_URL": stack.fleet_url}
        stack.change(1, self.pins)
        worker = self.report("one", "waiting")
        step("one waits for Pair after it got the two settings", worker, self.seen("one"))
        logged = re.findall(rf"This worker's id is ({HEX})", stack.logs(1))
        self.id = worker["link"]["presented_id"]
        step("the page shows the id that the worker logged", logged and logged[-1] == self.id, f"{logged} {self.id}")
        self.restart("ui", "waiting")
        earners.check("while one waits")

        pair = f"/api/workers/{self.ids['one']}/pair"
        code, _ = Page(stack.ui).post(pair, {"endpoint_id": self.id})
        step("nobody pairs without the owner's sign-in", code in (401, 403), str(code))
        # The worker is down and the server restarts between Pair and the next report.
        stack.stop(1)
        code, text = page.post(pair, {"endpoint_id": self.id})
        step("Pair is accepted", code == 200, f"{code} {text[:200]}")
        stack.restart("ui")
        stack.start(1)
        why = self.not_pinned(None)
        step("one is pinned, with a restart of both in between", not why, "; ".join(why))
        self.reach("when pinned")
        earners.check("by the pairing")
        health = stack.plain_http(2, stack.worker_url(1) + "/api/health")
        step("its health answer stays open", health == 200, str(health))
        other = stack.plain_http(1, stack.worker_url(2) + "/api/status")
        step("two still takes plain HTTP", other not in (0, 426), str(other))

        self.restart("ui", "pinned")
        if self.broken:
            self.break_it(self.broken)
        else:
            stack.restart(1)
        why = self.not_pinned(self.last("one"))
        step("one is still pinned after its own restart", not why, "; ".join(why))
        for who in ("ui", 1, 2):
            step(
                f"Docker's health check passes on {stack.containers[who]}", wait(lambda who=who: stack.healthy(who), 90)
            )

        self.control("wrong-pin", lambda: "answered with another key" in stack.logs(1))
        stack.change(1, self.pins)
        why = self.not_pinned(self.last("one"))
        step("one is pinned again with the right settings", not why, "; ".join(why))
        self.reach("after the first control")

        self.control("plain-http", self.plain_again)
        body = {"name": "one", "client_id": stack.inside(1, "cat", "/data/.worker_id").strip(), "containers": []}
        body |= {"url": stack.worker_url(1), "run_id": "0" * 32, "system_info": {"os": "Linux"}}
        beat = stack.plain_http(1, f"{stack.ui_url}/api/workers/heartbeat", "POST", True, json.dumps(body))
        step("the server refuses the key of one over plain HTTP", beat == 426, str(beat))

        code, text = page.post(f"/api/workers/{self.ids['one']}/unpair", {})
        step("Back to Legacy is accepted", code == 200, f"{code} {text[:200]}")
        # The page says Legacy at once. Only a new report shows that the worker is back.
        step("one is Legacy again", self.report("one", "legacy", self.last("one")), self.seen("one"))
        self.reach("after Back to Legacy")
        self.restart("ui", "legacy")
        self.restart(1, "legacy")
        rows = {name: worker["id"] for name, worker in page.workers().items()}
        step("no worker was added or replaced", rows == self.ids, f"{self.ids} became {rows}")
        secret = stack.inside(1, "cat", "/data/.worker_key").strip()
        shown = docker("inspect", *docker("ps", "--all", "--quiet").split()) + "".join(
            map(stack.logs, stack.containers)
        )
        step("the worker's key is in no log and not in docker inspect", len(secret) > 20 and secret not in shown)
        earners.check("until the end")

    def plain_again(self) -> bool:
        return (self.page.workers().get("one") or {}).get("link", {}).get("state") == "plain_again"


def main() -> int:
    parser = argparse.ArgumentParser(description="Pair a worker with its server, with a real Docker.")
    parser.add_argument("programs", type=Path, help="folder with the Linux programs")
    parser.add_argument("--break", dest="broken", choices=("wrong-pin", "plain-http"), help="the check must fail")
    args = parser.parse_args()
    # A cancelled run cleans up too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        run("docker", "compose", "version")
        with Stack(args.programs.resolve(), {1: "one", 2: "two"}) as stack:
            try:
                Pairing(stack, args.broken).go()
            except BaseException:
                for who, name in stack.containers.items():
                    lines = stack.logs(who).splitlines()[-40:]
                    print(f"::group::log of {name}", *lines, "::endgroup::", sep="\n", flush=True)
                raise
    except Failed as error:
        print(f"::error::FAILED: {error}", flush=True)
        return 1
    print(f"{time.monotonic() - STARTED:6.0f}s PASSED: every step, and both controls went red", flush=True)
    return 0


STARTED = time.monotonic()
if __name__ == "__main__":
    sys.exit(main())
