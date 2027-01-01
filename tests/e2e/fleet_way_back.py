#!/usr/bin/env python3
"""Go back from this build to the released 4.0.7, with the commands that UPGRADING.md prints.

    tests/e2e/fleet_way_back.py <folder with the Linux programs>

An owner runs 4.0.7, updates, pairs the worker over pinned TLS, makes a browser and then wants to
go back. The commands are read from the section of UPGRADING.md and run as they stand, in the
folder of the Compose file. A wrong command in the guide makes this red. Then:

    the worker    reports again by itself, as the same worker, and the server can use it
    the data      is what 4.0.7 had saved, without what 4.1 saved
    the browser   is stopped, and 4.0.7 lists it as "unknown"
    the earners   were never touched. One is from 4.1, so 4.0.7 has no settings for it: it must be
                  listed and stop and start, and a redeploy must ask for the settings
    later         a second update makes a second copy, and the worker can be paired again

Last, a server whose disk is full: this build must refuse to start, leave the database as 4.0.7
wrote it, and go on by itself when there is space.

Two controls show that the check can fail: 4.0.7 without the restore does not start, and a restore
of a copy that does not exist says so.

The commands for a host with only a worker are not run: its containers have the same fixed names
as those of the server's host. tests/test_fleet_pairing_job.py checks that they name real services.

Exit 0: every step passed. Exit 1: the last lines say which step failed and why.
fleet_stack.py says what it needs. It takes about 10 minutes: a worker reports once a minute.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import textwrap
import time
from pathlib import Path

from fleet_mixed import CLOCK, PROXY, log, step
from fleet_stack import COMPOSE, IMAGES, OWNED, ROOT, Failed, Page, Stack, docker, run, wait

HEADING = "## From 4.1 back to 4.0\n"
# The release that the guide goes back to, as it was published.
VERSION, COPY = "4.0.7", "pre-4.1.0"
RELEASED = {
    "server": "drumsergio/cashpilot@sha256:a5dfdde42264ad07633a40ff280cf45c0cea64d85503fb998c32ddba8a026d20",
    "worker": "drumsergio/cashpilot-worker@sha256:6b5b8dfc1c97fde73abab8dca07c4048a70a72ed5eea6cef6049dfa2a194d2af",
    "socket-proxy": "drumsergio/cashpilot-socket-proxy"
    "@sha256:a775497471aa3425f9562e6113862145a56e9076d86243268f554a87dccd5b54",
}
EARNER, LATER = "cashpilot-honeygain", "cashpilot-traffmonetizer"
BROWSER, PROFILE = "cashpilot-browser-default", "cashpilot-browser-profile-default"
DISK, HOLDER = "cashpilot-e2e-disk", "cashpilot-e2e-holder"
OLD, NEW = 23, 24  # The versions of the database.


def guide() -> str:
    """The section of UPGRADING.md."""
    text = (ROOT / "UPGRADING.md").read_text(encoding="utf-8")
    if text.count(HEADING) != 1:
        raise Failed(f"UPGRADING.md needs exactly one section {HEADING.strip()!r}")
    return text.split(HEADING)[1].split("\n## ")[0]


def commands() -> list[str]:
    """The commands that the guide shows in a block of their own, in their order."""
    blocks = re.findall(r"^ *```sh\n(.*?)^ *```$", guide(), re.M | re.S)
    return [textwrap.dedent(block).strip() for block in blocks]


def now() -> str:
    return time.strftime("%Y%m%d%H%M%S", time.gmtime())


class WayBack:
    def __init__(self, stack: Stack):
        self.stack, self.page = stack, Page(stack.ui)
        # The guide says `docker compose`, so the folder and these settings say the rest.
        shutil.copy(COMPOSE, stack.folder / "docker-compose.yml")
        (stack.folder / ".env").write_text(f"CASHPILOT_BIND_ADDR=127.0.0.1\nCASHPILOT_UI_PORT={stack.port}\n")
        self.settings = {"COMPOSE_FILE": "docker-compose.yml:stack.json", "COMPOSE_PROJECT_NAME": stack.project}

    def type(self, command: str) -> subprocess.CompletedProcess:
        """Run a command of the guide as its reader does."""
        print(f"         $ {command}", flush=True)
        options = {"cwd": self.stack.folder, "env": os.environ | self.settings, "stdin": subprocess.DEVNULL}
        return subprocess.run(["sh", "-ec", command], capture_output=True, text=True, timeout=300, **options)

    def images(self, images: dict[str, str]) -> None:
        """Write other image versions into the Compose files. Nothing is recreated yet."""
        self.stack.images = dict(images)
        self.stack._compose("config", "--quiet")

    def report(self, since: str, state: str | None = None) -> dict:
        """A report from after `since` that says that the server can use the worker."""

        def look():
            worker = self.page.workers().get("one")
            good = worker and worker["status"] == "online" and worker["system_info"].get("docker_available")
            good = good and re.sub(r"\D", "", worker["last_heartbeat"])[:14] > since
            return worker if good and (not state or worker["link"]["state"] == state) else None

        worker = wait(look, 300)
        what = f"the worker reports{f' as {state}' if state else ''}"
        step(what, worker, str(self.page.workers().get("one"))[:900])
        return worker

    def reach(self, when: str) -> None:
        """The server asks the worker for the log of the earner. A new key counts from the second report on."""
        path = f"/api/services/honeygain/logs?worker_id={self.id}&lines=5"
        code, text = wait(lambda: (got := self.page.get(path))[0] == 200 and got, 90) or self.page.get(path)
        step(
            f"the server reaches the worker {when}", code == 200 and re.search(r"\d{10}", text), f"{code} {text[:300]}"
        )

    def theme(self, save: str | None = None) -> str:
        """What the owner chose on the Settings page. It stands for everything that the dashboard saves."""
        if save:
            code, text = self.page.post("/api/preferences", {"theme": save})
            if code != 200:
                raise Failed(f"the page could not save a setting: {code} {text[:300]}")
        code, text = self.page.get("/api/preferences")
        return json.loads(text)["theme"] if code == 200 else f"{code} {text[:300]}"

    def copies(self, who) -> list[str]:
        return sorted(name for name in self.stack.inside(who, "ls", "/data/backups").split() if name.startswith(COPY))

    def untouched(self, when: str) -> None:
        form = "{{.Id}} {{.State.Status}} {{.State.Pid}} {{.State.StartedAt}} {{.RestartCount}}"
        state = docker("inspect", EARNER, "--format", form).strip()
        self.earner = getattr(self, "earner", state)
        step(f"the earner was not touched {when}", state == self.earner and " running " in state, state)

    def marked(self, name: str, *marks: str, start: bool, more: tuple[str, ...] = ()) -> None:
        """A container with the labels of a real one, made from the worker's image."""
        if name in docker("ps", "--all", "--format", "{{.Names}}").split():
            raise Failed(f"this Docker host already has a container {name}; use a throwaway host")
        labels = [f"--label=cashpilot.{mark}" for mark in ("managed=true", "deployed-by=worker", *marks)]
        options = ("--network", "none", "--memory", "32m", "--no-healthcheck", "--entrypoint", "sh", *more)
        self.stack.extra.append(name)
        docker("create", "--name", name, *labels, *options, IMAGES["worker"], "-c", CLOCK)
        if start:
            docker("start", name)

    def pair(self, since: str) -> None:
        """Press Pair for the worker, which waits for it."""
        shown = self.report(since, "waiting")["link"]["presented_id"]
        code, text = self.page.post(f"/api/workers/{self.id}/pair", {"endpoint_id": shown})
        step("Pair is accepted", code == 200, f"{code} {text[:200]}")
        self.report(now(), "pinned")
        self.reach("over pinned TLS")

    def update(self, when: str) -> None:
        since = now()
        self.images(IMAGES)
        self.stack.up()
        self.page.sign_in()
        self.report(since)
        self.reach(when)

    def go(self) -> None:
        stack, page = self.stack, self.page
        step(f"the guide goes back to {VERSION}", f"`:{VERSION}`" in guide())
        for image in RELEASED.values():
            docker("pull", "--quiet", image)
        self.marked(EARNER, "service=honeygain", start=True)
        self.untouched("before the start")
        since = now()
        self.images(RELEASED)
        stack.up()
        page.sign_up(lambda: stack.logs("ui"))
        worker = self.report(since)
        self.id = worker["id"]
        step(f"everything is {VERSION}", f'"{VERSION}"' in json.dumps(worker), str(worker)[:900])
        self.reach(f"on {VERSION}")
        step("the owner saves a setting", self.theme("warm") == "warm")

        self.update("after the update")
        for who in ("ui", 1):
            step(f"{stack.containers[who]} made its copy", self.copies(who) == [COPY], str(self.copies(who)))
        step("the setting is still there", self.theme() == "warm", self.theme())
        step("the owner saves another one, which will be lost", self.theme("light") == "light")
        key = re.search(r'id="ui-key-full" value="([0-9a-f]{64})"', page.get("/fleet")[1])
        step("the Fleet page shows the server's id", key)
        since = now()
        stack.change(1, {"CASHPILOT_UI_KEY": key[1], "CASHPILOT_UI_FLEET_URL": stack.fleet_url})
        self.pair(since)
        step("the worker has its pin", stack.inside(1, "ls", "-A", "/data").split().count(".ui_pin") == 1)
        self.untouched("by the update and the pairing")
        self.marked(LATER, "service=traffmonetizer", start=True)

        stack.use("ui", {"server": RELEASED["server"]})
        says = f"server startup failed: unsupported schema version {NEW}"
        step(f"control: {VERSION} without the restore does not start", wait(lambda: says in stack.logs("ui"), 60))
        stack.use("ui", {"server": IMAGES["server"]})
        page.sign_in()
        step("and it changed nothing", self.theme() == "light", self.theme())
        self.report(now(), "pinned")

        self.go_back()
        self.update("after the second update")
        for who in ("ui", 1):
            two = [COPY, f"{COPY}-1"]
            step(f"{stack.containers[who]} keeps both copies", self.copies(who) == two, str(self.copies(who)))
        step("what was saved in between is there", self.theme() == "sunrise", self.theme())
        self.pair("0")
        self.untouched("until the end")

    def go_back(self) -> None:
        stack, page, done = self.stack, self.page, []
        if PROFILE in docker("volume", "ls", "--format", "{{.Name}}").split():
            raise Failed(f"this Docker host already has a volume {PROFILE}; use a throwaway host")
        docker("volume", "create", "--label", "cashpilot.deployed-by=worker", PROFILE)
        self.marked(BROWSER, "browser=default", start=False, more=("--volume", f"{PROFILE}:/profile"))
        *way, delete = commands()
        for command in way:
            if "label=cashpilot.browser" in command:
                # The worker of this check has no record of it, so it would stop it. It is down now.
                docker("start", BROWSER)
            if " restore-backup " in command and not done:
                wrong = self.type(f"{command}-9")
                missing = f"backup '{COPY}-9' does not exist or is incomplete"
                step(
                    "control: a copy that is not there is named",
                    wrong.returncode and missing in wrong.stderr,
                    str(wrong),
                )
            if " up " in command:
                self.images(RELEASED)
                since, started = now(), time.monotonic()
            got = self.type(command)
            step("the command of the guide works", got.returncode == 0, got.stderr[-1500:])
            if "label=cashpilot.browser" in command:
                state = docker("inspect", BROWSER, "--format", "{{.State.Status}} {{.HostConfig.RestartPolicy.Name}}")
                step("the browser is stopped and stays so", state.split() == ["exited", "no"], state)
            if "docker cp " in command:
                with (stack.folder / "cashpilot-ui-data-4.1/cashpilot.db").open("rb") as file:
                    version = int.from_bytes(file.read(64)[60:])
                pin = (stack.folder / "cashpilot-worker-data-4.1/.ui_pin").is_file()
                step("the copies are from 4.1, with the worker's pin", version == NEW and pin, f"{version} {pin}")
            if " restore-backup " in command:
                done.append(got.stdout.lstrip())
        restored = [text.split("'")[:2] for text in done]
        want = [["Restored backup ", COPY], ["Restored worker backup ", COPY]]
        step("the guide restored the server and the worker", restored == want, str(done)[:900])

        page.sign_in()
        worker = self.report(since)
        print(f"         the worker was back {time.monotonic() - started:.0f} s after the last command", flush=True)
        step(f"the worker is {VERSION} again", f'"{VERSION}"' in json.dumps(worker), str(worker)[:900])
        step("it is the same worker, and the only one", [w["id"] for w in page.workers().values()] == [self.id])
        self.reach("after the way back")
        step("its pin is gone", ".ui_pin" not in stack.inside(1, "ls", "-A", "/data").split())
        step("the setting from before the update is back", self.theme() == "warm", self.theme())
        shown = [one for one in worker["containers"] if one.get("name") == BROWSER]
        named = len(shown) == 1 and shown[0].get("slug") == "unknown" and shown[0].get("status") == "exited"
        step(
            f'{VERSION} lists the browser as "unknown", and it is still stopped', named, str(worker["containers"])[:900]
        )
        self.untouched("by the way back")
        self.from_4_1(worker)
        got = self.type(delete)
        step("the guide's commands delete a browser and its logins", got.returncode == 0, got.stderr[-1500:])
        left = docker("ps", "--all", "--format", "{{.Names}}") + docker("volume", "ls", "--format", "{{.Name}}")
        step("and nothing of it is left", "cashpilot-browser-" not in left, left)
        step("the owner works on", self.theme("sunrise") == "sunrise")

    def from_4_1(self, worker: dict) -> None:
        """What the guide says about an earner that was deployed with 4.1."""
        name, where = LATER.removeprefix("cashpilot-"), f"worker_id={self.id}"
        listed = [one for one in worker["containers"] if one.get("slug") == name and one.get("status") == "running"]
        step("the earner from 4.1 runs on and is listed", len(listed) == 1, str(worker["containers"])[:900])
        code, text = self.page.get("/api/services/deployed")
        shown = code == 200 and name in [one.get("slug") for one in json.loads(text)]
        step("the dashboard shows it", shown, f"{code} {text[:900]}")
        before = docker("inspect", LATER, "--format", "{{.Id}} {{.State.StartedAt}}")
        code, text = self.page.post(f"/api/deploy/{name}?{where}", {"env": {}})
        same = docker("inspect", LATER, "--format", "{{.Id}} {{.State.StartedAt}}") == before
        asks = code == 400 and "Missing required fields" in text and same
        step("a redeploy asks for its settings and changes nothing", asks, f"{code} {text[:300]} {same}")
        for action, want in (("stop", "exited"), ("start", "running")):
            code, text = self.page.post(f"/api/services/{name}/{action}?{where}", {})
            state = docker("inspect", LATER, "--format", "{{.State.Status}}").strip()
            step(f"{VERSION} can {action} it", code == 200 and state == want, f"{code} {text[:300]} {state}")


class FullDisk:
    """A server alone, with its data on a disk of 64 MB."""

    def __init__(self, stack: Stack):
        self.stack = stack
        self.volume = f"{stack.project}-disk"
        options = ("type=tmpfs", "device=tmpfs", "o=size=64m,uid=1000,mode=0700")
        words = [word for option in options for word in ("--opt", option)]
        docker("volume", "create", "--driver", "local", *words, OWNED.replace("label=", "--label="), self.volume)
        # The disk is empty again when nothing uses it, so this container does.
        rights = ("--user", "0:0", "--network", "none", "--memory", "96m", "--no-healthcheck")
        stack.run_beside(
            HOLDER, *rights, "--volume", f"{self.volume}:/data", "--entrypoint", "sh", IMAGES["worker"], "-c", CLOCK
        )

    def sh(self, script: str) -> str:
        return docker("exec", HOLDER, "sh", "-ec", script).strip()

    def version(self) -> int:
        """The version in the header of the database, as SQLite stores it. Only for a stopped server."""
        return int(self.sh("od -An -tu4 --endian=big -j60 -N4 /data/cashpilot.db"))

    def fill(self) -> None:
        """Leave less than the copy needs, and enough for a start to get to that point."""
        self.sh(
            "free=$(df --output=avail -B1 /data | tail -1); size=$(stat -c %s /data/cashpilot.db); "
            "head -c $((free - 65536 - size / 2)) /dev/zero >/data/fill"
        )

    def serve(self, image: str) -> None:
        docker("rm", "--force", DISK, check=False)
        options = ("--restart", "unless-stopped", "--memory", "256m", "--env", "CASHPILOT_UPDATE_CHECK=false")
        docker("run", "--detach", "--name", DISK, *options, "--volume", f"{self.volume}:/data", image)

    def healthy(self, what: str) -> None:
        look = ("inspect", DISK, "--format", "{{.State.Health.Status}}")
        step(what, wait(lambda: docker(*look).strip() == "healthy", 120), log(DISK)[-900:])

    def go(self) -> None:
        if DISK in docker("ps", "--all", "--format", "{{.Names}}").split():
            raise Failed(f"this Docker host already has a container {DISK}; use a throwaway host")
        self.stack.extra.append(DISK)
        self.serve(RELEASED["server"])
        self.healthy(f"full disk: {VERSION} makes the data")
        docker("stop", DISK)
        step("full disk: control: its database is the old one", self.version() == OLD, str(self.version()))

        refused = "server startup failed: insufficient disk space for pre-upgrade backup: need "
        self.fill()
        self.serve(IMAGES["server"])
        step("full disk: 4.1 says how much space it needs", wait(lambda: refused in log(DISK), 60), log(DISK)[-900:])
        docker("stop", DISK)
        step("full disk: the database is still the old one", self.version() == OLD, str(self.version()))
        copy = self.sh(f"ls /data/backups/{COPY}/manifest.json 2>/dev/null || true")
        step("full disk: and no half copy looks like a whole one", not copy, copy)

        self.sh("rm /data/fill")
        self.serve(RELEASED["server"])
        self.healthy(f"full disk: {VERSION} starts again without a restore")
        docker("stop", DISK)

        self.fill()
        self.serve(IMAGES["server"])
        step("full disk: 4.1 refuses again", wait(lambda: log(DISK).count(refused) > 1, 60), log(DISK)[-900:])
        self.sh("rm /data/fill")
        self.healthy("full disk: with space, 4.1 starts by itself")
        docker("stop", DISK)
        step("full disk: and it upgraded the database", self.version() == NEW, str(self.version()))
        self.sh(f"test -s /data/backups/{COPY}/manifest.json")
        step("full disk: after it made the copy", True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Go back to the last 4.0 release, with a real Docker.")
    parser.add_argument("programs", type=Path, help="folder with the Linux programs")
    args = parser.parse_args()
    # A cancelled run cleans up too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        run("docker", "compose", "version")
        with Stack(args.programs.resolve(), {1: "one"}) as stack:
            try:
                WayBack(stack).go()
                FullDisk(stack).go()
            except BaseException:
                for name in (*stack.containers.values(), PROXY, DISK):
                    lines = [line[:400] for line in log(name).splitlines()[-40:]]
                    print(f"::group::log of {name}", *lines, "::endgroup::", sep="\n", flush=True)
                raise
    except Failed as error:
        print(f"::error::FAILED: {error}", flush=True)
        return 1
    print("PASSED: every step, and both controls went red", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
