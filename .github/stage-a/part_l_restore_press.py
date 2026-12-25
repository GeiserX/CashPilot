#!/usr/bin/env python3
"""Part L: the restore block of docs/backup-restore.md: without a press, and with one Ctrl+C at many moments."""

from __future__ import annotations

import os
import re
import shutil
import signal
import subprocess
import time
from pathlib import Path

from stagea import ALPINE, HERE, NEW, Run, close_stack, docker, inspect, open_stack
from terminal import Terminal

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
ENDED = r"block\.sh[\s\S]*(BLOCKEND|ready> $)"
KEPT = "holds the worker data an interrupted restore set aside. Check it, remove it, then restore again; nothing changed"
#: docker call, which one, seconds after it, and whether the program is slow to stop.
PRESSES = [("stop", 1, d, False) for d in (0.02, 0.05, 0.1, 0.2)] + [("stop", 1, 1.0, True)]
PRESSES += [("stop", 2, d, False) for d in (0.02, 0.05, 0.1, 0.2)] + [("stop", 2, 1.0, True)]
PRESSES += [("run", 2, 0.1, False), ("run", 2, 0.4, False), ("run", 3, 0.1, False), ("run", 3, 0.4, False)]
run = Run("l", __doc__, {"stuck": "stop 1, 20 ms: the prompt comes back"})


def restore_block() -> str:
    """A block put beside this script goes first: a change of the page that is not in the commit under test."""
    beside = HERE / "restore-block.txt"
    if beside.exists():
        return beside.read_text()
    page = (Path(os.environ.get("STAGE_A_ASSETS", HERE / "assets")) / "new" / "backup-restore.md").read_text()
    hits = [b for b in re.findall(r"^```bash\n(.*?)^```", page, re.M | re.S) if "${OUT:?set OUT" in b]
    if len(hits) != 1:
        raise RuntimeError(f"{len(hits)} restore blocks on the page")
    return hits[0]


def look(name: str, command: str) -> bool:
    return subprocess.run(["docker", "run", "--rm", "--volumes-from", name, "--user", "0", ALPINE, "sh", "-c", command], capture_output=True, timeout=60).returncode == 0


def body(run: Run) -> None:
    run.begin([
        f"install {NEW}, two payouts, copy the data of both services, a third payout",
        "the restore block without a press: the third payout is gone, the worker is the same box",
        f"{len(PRESSES)} times one Ctrl+C: in each stop, in a slow stop, in both copies. Each time: the prompt comes back, the lock is free, the old worker data is not lost, and the restore works when run again as the page says",
        "one Ctrl+C in the last step, `docker compose up`: only noted",
    ])
    text = restore_block().replace("docker logs -f cashpilot-ui\n", "")
    run.note(f"block from {'the file beside the script' if (HERE / 'restore-block.txt').exists() else 'the page of the commit under test'}; docker stop lines: {text.count('docker stop ')}, docker compose stop lines: {text.count('docker compose stop ')}")
    stack = open_stack(run)
    admin, work = stack.admin, run.dir / "home"
    (work / "bin").mkdir(parents=True)
    for name in ("docker-compose.yml", ".env"):
        os.symlink(stack.dir / name, work / name)
    calls = work / "calls"
    (work / "bin" / "docker").write_text(f'#!/bin/sh\n[ "$1" = compose ] && w="compose-$2" || w="$1"\necho "$w" >> {calls}\nexec {shutil.which("docker")} "$@"\n')
    (work / "bin" / "docker").chmod(0o755)

    def pay(amount: int) -> None:
        admin.ok("POST", "/api/earnings/payouts", {"platform": "honeygain", "amount": amount, "currency": "USD", "method": "test"})

    def payouts() -> list[float]:
        value = admin.ok("GET", "/api/earnings/payouts")
        return sorted(float(p["amount"]) for p in value["confirmed"] + value["probable"])

    pay(11)
    pay(12)
    box = stack.worker()["client_id"]
    stack.compose("stop")
    (work / "saved").mkdir()
    docker("cp", f"{UI}:/data/.", str(work / "saved"))
    docker("cp", f"{WORKER}:/data/.", str(work / "saved-worker"))
    stack.compose("up", "-d")
    stack.wait_healthy()
    env = {"COMPOSE_PROJECT_NAME": stack.project, "HOME": str(work), "OUT": "saved", "WORKER_OUT": "saved-worker"}

    def restore() -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", "-c", text], cwd=work, env={**os.environ, **env}, text=True, capture_output=True, timeout=180)

    def whole(label: str) -> None:
        run.attempt(f"{label}: the server is healthy", stack.wait_healthy)
        run.check(f"{label}: the data is what the backup held", payouts() == [11, 12], str(payouts()))
        stack.login()
        stack.address_known()
        run.check(f"{label}: the worker is the same box", stack.worker()["client_id"] == box)
        pay(13)

    def press(call: str, nth: int, delay: float, slow: bool, block: str = text) -> tuple[bool, str]:
        (work / "block.sh").write_text(block)
        calls.write_text("")
        if slow:
            for line in docker("top", WORKER if nth == 1 else UI, "-eo", "pid,comm").splitlines()[1:]:
                if "cashpilot-" in line:
                    os.kill(int(line.split()[0]), signal.SIGSTOP)
        term = Terminal("bash", "--norc", "--noprofile", "-i", cwd=str(work), env={**env, "PS1": "ready> ", "PATH": f"{work / 'bin'}:{os.environ['PATH']}"})
        try:
            term.expect("ready> ", 10)
            term.type(". ./block.sh; echo CODE=$? BLOCK''END\r")
            end = time.monotonic() + 60
            while calls.read_text().split().count(call) < nth:
                if time.monotonic() > end:
                    raise RuntimeError(f"{call} {nth} was never called: {calls.read_text().split()}")
                time.sleep(0.002)
            time.sleep(delay)
            began = time.monotonic()
            term.type("\x03")
            try:
                term.expect(ENDED, 25)
                back, took = True, f"prompt after {time.monotonic() - began:.1f} s"
            except TimeoutError:
                back, took = False, "no prompt after 25 s:\n" + term.programs()
                term.type("\x03")
                try:
                    term.expect(ENDED, 25)
                    took += "\na second press ended it"
                except TimeoutError:
                    took += "\na second press did not end it"
            status = {name: (inspect(name) or {"State": {"Status": "missing"}})["State"]["Status"] for name in (UI, WORKER)}
            code = re.search(r"CODE=(\d+)", term.text.split("block.sh", 1)[-1])
            return back, f"{took}; exit code {code.group(1) if code else '?'}; server {status[UI]}, worker {status[WORKER]}; calls: {' '.join(calls.read_text().split())}"
        finally:
            term.kill()

    if not run.args.broken:
        pay(13)
        res = restore()
        run.check("without a press: the restore works", res.returncode == 0 and "Worker identity and key restored" in res.stdout, (res.stdout + res.stderr).strip()[-300:] if res.returncode else "")
        whole("without a press")
    for call, nth, delay, slow in PRESSES[:1] if run.args.broken else PRESSES:
        label = f"{call} {nth}, {'slow stop' if slow else f'{delay * 1000:.0f} ms'}"
        back, what = press(call, nth, delay, slow, "( trap '' INT; docker stop cashpilot-worker; sleep 90 )\n" if run.args.broken else text)
        run.note(f"{label}: {what}")
        run.check(f"{label}: the prompt comes back", back)
        if run.args.broken:
            return
        run.check(f"{label}: the restore lock is free", look(UI, "test ! -e /data/.restore.lock"))
        aside = look(WORKER, "test -e /data/.restore-previous")
        here = "/data/.restore-previous" if aside else "/data"
        run.check(f"{label}: the old worker data is not lost", look(WORKER, f"test -s {here}/.worker_id && test -s {here}/.worker_key"), "set aside in .restore-previous" if aside else "in place")
        res = restore()
        if aside:
            run.check(f"{label}: the block names the folder and changes nothing", res.returncode != 0 and KEPT in res.stderr)
            look(WORKER, "rm -rf /data/.restore-previous")
            res = restore()
        run.check(f"{label}: the restore works when run again", res.returncode == 0, (res.stdout + res.stderr).strip()[-300:] if res.returncode else "")
        whole(label)
    if not run.args.broken:
        for delay in (0.05, 0.3):
            run.note(f"compose up, {delay * 1000:.0f} ms (only noted): {press('compose-up', 1, delay, False)[1]}")
            stack.compose("up", "-d")
            stack.wait_healthy()
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)
