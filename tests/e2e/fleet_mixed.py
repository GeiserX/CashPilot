#!/usr/bin/env python3
"""A new worker beside a released socket proxy, and a released worker beside the new proxy.

    tests/e2e/fleet_mixed.py <folder with the Linux programs> [--fence on]

An update recreates the containers one after the other, and some owners recreate only one of them.
So an earner has to run on, and the owner has to be able to manage it, in every step between:

    everything released -> the new proxy -> the new worker with the released proxy
    -> the new server too -> everything new

One earner is never touched by this check: it must keep its process, its start time and its clock.
The other one is stopped and started through the dashboard in every step.

With --fence on, every worker has the network fence on, and a container on the fenced network looks
out: it has to reach the internet, and neither the gateway nor this host's own address. Before each
update the worker is stopped and the firewall rules are deleted. Then the same container has to
reach the gateway, so the look can fail, and the worker of the next step has to bring the rules
back. This changes the firewall rules of the Docker host.

A browser needs its image from a release, so it is not part of this. The test
`an_old_socket_proxy_is_named_and_not_shown_as_a_docker_error` has what the released proxy answers.

Exit 0: every step passed. Exit 1: the last lines say which step failed and why.
fleet_stack.py says what it needs. It takes about 5 minutes: a worker reports once a minute.
"""

from __future__ import annotations

import argparse
import json
import re
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

from fleet_stack import IMAGES, Failed, Page, Stack, docker, run, wait

# The release that the next one follows. Take the newest 4.0.x before a release.
RELEASED = {
    "server": "drumsergio/cashpilot:4.0.7",
    "worker": "drumsergio/cashpilot-worker:4.0.7",
    "socket-proxy": "drumsergio/cashpilot-socket-proxy:4.0.7",
}
CLOCK = "trap 'exit 0' TERM; while :; do date +%s; sleep 1; done"
QUIET, MANAGED, PROXY = "cashpilot-honeygain", "cashpilot-earnapp", "cashpilot-socket-proxy"


def step(what: str, passed: object, why: str = "") -> None:
    """Print one line, and end the check when the step failed."""
    if not passed:
        raise Failed(f"{what}{f' ({why})' if why else ''}")
    print(f"{time.monotonic() - STARTED:6.0f}s ok  {what}", flush=True)


def log(name: str) -> str:
    command = ["docker", "logs", name]
    return subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True).stdout


class Fence:
    """A container on the fenced network that looks out, and a listener on the host for it to find."""

    LOOK, DOOR, NETWORK = "cashpilot-e2e-look", "cashpilot-e2e-door", "cashpilot-isolated"
    LISTEN = "$d = IO::Socket::INET->new(LocalPort => shift, Listen => 9, ReuseAddr => 1) or die $@; 1 while $d->accept"
    OPEN = "nft delete table ip cashpilot || iptables-legacy -w -t mangle -F CP-IN"

    def __init__(self, stack: Stack):
        self.stack = stack
        with socket.socket() as free:
            free.bind(("", 0))
            self.port = free.getsockname()[1]
        host = ("--network", "host", "--memory", "32m", "--no-healthcheck", "--entrypoint", "perl")
        stack.run_beside(self.DOOR, *host, IMAGES["worker"], "-MIO::Socket::INET", "-e", self.LISTEN, self.port)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as out:
            out.connect(("1.1.1.1", 53))  # Sends nothing. It picks the address this host goes out with.
            self.inside = {"this host's own address": out.getsockname()[0]}

    def start(self) -> None:
        """The worker made the network, so this is possible only after its first report."""
        form = "{{range .IPAM.Config}}{{.Gateway}} {{end}}"
        self.inside["the gateway"] = docker("network", "inspect", self.NETWORK, "--format", form).split()[0]
        options = ("--network", self.NETWORK, "--memory", "32m", "--no-healthcheck", "--entrypoint", "sh")
        self.stack.run_beside(self.LOOK, *options, IMAGES["worker"], "-c", CLOCK)

    def reaches(self, address: str, port: int) -> bool:
        script = "timeout 3 bash -c 'exec 3<>/dev/tcp/$0/$1' $0 $1 2>/dev/null && echo yes || echo no"
        return docker("exec", self.LOOK, "bash", "-c", script, address, port).strip() == "yes"

    def check(self, when: str, page: Page) -> None:
        def applied():
            known = json.dumps(page.workers().get("one"))
            return re.search(r'"fence": \{[^}]*"state": "applied"', known)

        step(
            f"{when}: the worker reports its fence as applied", wait(applied, 150), str(page.workers().get("one"))[:900]
        )
        if self.LOOK not in self.stack.extra:
            self.start()
        step(f"{when}: behind the fence, the internet is there", wait(lambda: self.reaches("1.1.1.1", 443), 20))
        for name, address in self.inside.items():
            step(f"{when}: behind the fence, {name} is not", not self.reaches(address, self.port), address)

    def take_away(self, when: str) -> None:
        """Delete the rules while no worker can put them back. The same look has to find a way in."""
        self.stack.stop(1)
        rights = ("--network", "host", "--cap-drop", "ALL", "--cap-add", "NET_ADMIN", "--user", "0:0")
        docker("run", "--rm", *rights, "--entrypoint", "sh", IMAGES["worker"], "-c", self.OPEN)
        self.is_open(f"control before {when}: without the rules")

    def is_open(self, when: str) -> None:
        for name, address in self.inside.items():
            step(f"{when}, {name} is reached", wait(lambda a=address: self.reaches(a, self.port), 60), address)


class Mixed:
    def __init__(self, stack: Stack, fence: Fence | None):
        self.stack, self.page, self.fence = stack, Page(stack.ui), fence

    def earner(self, name: str) -> None:
        marks = ("managed=true", f"service={name.removeprefix('cashpilot-')}", "deployed-by=worker")
        labels = [word for mark in marks for word in ("--label", f"cashpilot.{mark}")]
        options = ("--memory", "32m", "--no-healthcheck", "--entrypoint", "sh")
        self.stack.run_beside(name, *labels, *options, IMAGES["worker"], "-c", CLOCK)

    def state(self, name: str) -> str:
        form = "{{.Id}} {{.State.Status}} {{.State.Pid}} {{.State.StartedAt}} {{.RestartCount}}"
        return docker("inspect", name, "--format", form).strip()

    def call(self, name: str, action: str) -> tuple[int, str]:
        service = name.removeprefix("cashpilot-")
        return self.page.post(f"/api/services/{service}/{action}?worker_id={self.id}", {})

    def check(self, when: str, after: str | None) -> None:
        """One state of the update: the worker reports, and every way to an earner works."""

        def look():
            worker = self.page.workers().get("one")
            new = worker and worker["status"] == "online" and worker["last_heartbeat"] != after
            # A report from the second in which the proxy is replaced says that Docker is away.
            return worker if new and worker["system_info"].get("docker_available") else None

        worker = wait(look, 200)
        step(f"{when}: the worker reports", worker, str(self.page.workers().get("one"))[:600])
        self.id = worker["id"]
        if self.fence:
            self.fence.check(when, self.page)
        known = json.dumps(worker)
        step(f"{when}: its report lists both earners", "honeygain" in known and "earnapp" in known, known[:600])
        # A new worker's key counts from its second report on.
        logs = f"/api/services/honeygain/logs?worker_id={self.id}&lines=5"
        code, text = wait(lambda: (got := self.page.get(logs))[0] != 503 and got, 90) or self.page.get(logs)
        step(f"{when}: the log of an earner", code == 200 and re.search(r"\d{10}", text), f"{code} {text[:300]}")
        for action, want in (("stop", "exited"), ("start", "running")):
            code, text = self.call(MANAGED, action)
            state = self.state(MANAGED)
            step(f"{when}: {action} an earner", code == 200 and want in state, f"{code} {text[:300]}; {state}")
        same = self.state(QUIET) == self.before
        events = ("--since", self.since, "--until", int(time.time()), "--filter", f"container={QUIET}")
        odd = sorted(set(docker("events", *events, "--format", "{{.Action}}").split("\n")) - {"", "create", "start"})
        step(f"{when}: the other earner was never touched", same and not odd, f"{self.before} {odd}")

    def change(self, when: str, *updates) -> None:
        """Recreate these containers with other images, and check with a report from after that."""
        after = self.page.workers()["one"]["last_heartbeat"]
        if self.fence:
            self.fence.take_away(when)
        for who, images in updates:
            self.stack.use(who, images)
        self.stack.start(1)
        self.check(when, after)

    def go(self) -> None:
        stack = self.stack
        for image in RELEASED.values():
            docker("pull", "--quiet", image)
        stack.images = dict(RELEASED)
        self.since = int(time.time())
        self.earner(QUIET)
        self.earner(MANAGED)
        self.before = self.state(QUIET)
        stack.up()
        self.page.sign_up(lambda: stack.logs("ui"))
        self.check("everything released", None)

        new = {role: {role: image} for role, image in IMAGES.items()}
        old_proxy = {"socket-proxy": RELEASED["socket-proxy"]}
        self.change("released worker, new proxy", (PROXY, new["socket-proxy"]))
        self.change("new worker, released proxy and server", (PROXY, old_proxy), (1, new["worker"]))
        self.change("new worker and server, released proxy", ("ui", new["server"]))
        self.change("everything new", (PROXY, new["socket-proxy"]))

        if self.fence:
            self.stack.change(1, {"CASHPILOT_ISOLATION": "off"})
            self.fence.is_open("control: with the fence switched off")
            known = self.page.workers()["one"]["last_heartbeat"]
            step("the worker reports again", wait(lambda: self.page.workers()["one"]["last_heartbeat"] != known, 90))

        # A control: without the proxy the same call has to fail, so it does go through it.
        docker("stop", PROXY)
        code, text = self.call(MANAGED, "stop")
        step("control: with the proxy stopped, no earner can be stopped", code >= 500, f"{code} {text[:300]}")
        step("control: and the earner runs on", "running" in self.state(MANAGED))

        beats = [int(line) for line in docker("logs", QUIET).split()]
        gap = max(b - a for a, b in zip(beats, beats[1:], strict=False))
        step(f"the longest pause of the untouched earner was {gap} s", gap <= 5)


def main() -> int:
    parser = argparse.ArgumentParser(description="Released and new images side by side, with a real Docker.")
    parser.add_argument("programs", type=Path, help="folder with the Linux programs")
    parser.add_argument("--fence", choices=("on", "off"), default="off", help="the network fence of the workers")
    args = parser.parse_args()
    # A cancelled run cleans up too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        run("docker", "compose", "version")
        with STACK(args.programs.resolve(), {1: "one"}, isolation=args.fence) as stack:
            try:
                Mixed(stack, Fence(stack) if args.fence == "on" else None).go()
            except BaseException:
                for name in (*stack.containers.values(), PROXY):
                    lines = log(name).splitlines()[-40:]
                    print(f"::group::log of {name}", *lines, "::endgroup::", sep="\n", flush=True)
                raise
    except Failed as error:
        print(f"::error::FAILED: {error}", flush=True)
        return 1
    print(f"{time.monotonic() - STARTED:6.0f}s PASSED", flush=True)
    return 0


STACK = Stack
STARTED = time.monotonic()
if __name__ == "__main__":
    sys.exit(main())
