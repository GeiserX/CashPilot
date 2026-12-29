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

from stagea import ALPINE, HERE, NEW, Run, Stack, close_stack, docker, inspect, open_stack, put_back_block
from terminal import Terminal

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
ENDED = r"block\.sh[\s\S]*(BLOCKEND|ready> $)"
KEPT = "holds the worker data an interrupted restore set aside. Check it, remove it, then restore again; nothing changed"
#: docker call, which one, seconds after it, and whether the program is slow to stop.
PRESSES = [("stop", 1, d, False) for d in (0.02, 0.05, 0.1, 0.2)] + [("stop", 1, 1.0, True)]
PRESSES += [("stop", 2, d, False) for d in (0.02, 0.05, 0.1, 0.2)] + [("stop", 2, 1.0, True)]
PRESSES += [("run", 2, 0.1, False), ("run", 2, 0.4, False), ("run", 3, 0.02, False), ("run", 3, 0.05, False), ("run", 3, 0.1, False), ("run", 3, 0.4, False)]
#: Runs of a container: 1 takes the lock, 2 and 3 copy, 4 removes the old data, 5 lets the lock go.
PRESSES += [("run", n, d, False) for n in (1, 5) for d in (0.0, 0.1, 0.2, 0.35)]
PRESSES += [("run", 4, d, False) for d in (0.1, 0.2, 0.25, 0.3, 0.35, 0.4, 0.45)]
MANY = 30000  # old files, so that removing them takes long enough to be hit
COPY = "cashpilot-restore-copy"
LEFT = {"never started": ("create",), "still running": ("run", "-d")}
run = Run(
    "l", __doc__,
    {"stuck": "stop 1, 20 ms: the prompt comes back", "lost": "stop 1, 20 ms: the old worker data is not lost", "kept": "a copy container is left, never started: the restore works"},
    lambda p: p.add_argument("--only-leftover", action="store_true", help="only the restores that find a copy container of an earlier one"),
)


def restore_block() -> str:
    page = (Path(os.environ.get("STAGE_A_ASSETS", HERE / "assets")) / "new" / "backup-restore.md").read_text()
    hits = [b for b in re.findall(r"^```bash\n(.*?)^```", page, re.M | re.S) if "${OUT:?set OUT" in b]
    if len(hits) != 1:
        raise RuntimeError(f"{len(hits)} restore blocks on the page")
    return hits[0]


#: What the worker's folder holds before a press. The two notes are not in the backup, so they can only come from the old data.
OLD = (".worker_id", ".worker_key", "old-note", ".old-note")


def places() -> dict[str, str]:
    """Where each old file is now: a press can end the move halfway, so some may be in each folder."""
    script = "; ".join(f"if test -s /data/{f}; then echo {f} data; elif test -s /data/.restore-previous/{f}; then echo {f} aside; else echo {f} nowhere; fi" for f in OLD)
    out = docker("run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", script)
    return dict(line.split() for line in out.splitlines())


def look(name: str, command: str) -> bool:
    return subprocess.run(["docker", "run", "--rm", "--volumes-from", name, "--user", "0", ALPINE, "sh", "-c", command], capture_output=True, timeout=60).returncode == 0


def body(run: Run) -> None:
    run.begin([
        f"install {NEW}, two payouts, copy the data of both services, a third payout",
        "the restore block while a copy container of an earlier restore is left: never started, and still running",
        "the restore block without a press: the third payout is gone, the worker is the same box",
        f"{len(PRESSES)} times one Ctrl+C: in each stop, in a slow stop, in both copies, while the lock is taken and let go, and while the old data is removed. Each time: the prompt comes back, the lock is free, the old worker data is not lost, and the restore works when run again as the page says",
        "the container that removes the old data is killed halfway: nothing to put back, and the next restore clears the rest",
        "one Ctrl+C in the last step, `docker compose up`: only noted",
    ])
    text = restore_block().replace("docker logs -f cashpilot-ui\n", "")
    run.note(f"docker stop lines: {text.count('docker stop ')}, docker compose stop lines: {text.count('docker compose stop ')}")
    put_back = put_back_block()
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

    pressed = [0.0]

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
            while calls.read_text().split().count(call) < nth and "BLOCKEND" not in term.text:
                if time.monotonic() > end:
                    raise RuntimeError(f"{call} {nth} was never called: {calls.read_text().split()}; programs:\n{term.programs()}")
                time.sleep(0.002)
            if calls.read_text().split().count(call) < nth:
                raise RuntimeError(f"the block ended without {call} {nth}: {calls.read_text().split()}")
            time.sleep(delay)
            began = time.monotonic()
            pressed[0] = time.time()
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

    def many() -> None:
        docker("run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", f"mkdir -p /data/many && cd /data/many && i=0 && while [ $i -lt {MANY} ]; do : > $i; i=$((i+1)); done && [ $(ls | wc -l) = {MANY} ]")

    def killed(stack: Stack) -> None:
        """Ctrl+C does not stop the deletion halfway, so kill its container: part of the old data is then left."""
        for delay in (0.0, 0.03, 0.06, 0.1, 0.15, 0.2, 0.3):
            look(WORKER, "echo old > /data/old-note && echo old > /data/.old-note")
            many()
            calls.write_text("")
            block = subprocess.Popen(["bash", "-c", text], cwd=work, env={**os.environ, **env, "PATH": f"{work / 'bin'}:{os.environ['PATH']}"}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            end = time.monotonic() + 60
            while calls.read_text().split().count("run") < 4 and time.monotonic() < end:
                time.sleep(0.002)
            while time.monotonic() < end and block.poll() is None and not (inspect("cashpilot-restore-copy") or {"State": {"Running": False}})["State"]["Running"]:
                pass
            time.sleep(delay)
            docker("kill", "cashpilot-restore-copy", check=False)
            code = block.wait(60)
            left = int(docker("run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", "ls /data/.restore-incoming/many 2>/dev/null | wc -l"))
            aside = look(WORKER, "test -e /data/.restore-previous")
            run.note(f"deletion killed after {delay * 1000:.0f} ms: exit code {code}, {left} of {MANY} old files left, .restore-previous {'there' if aside else 'gone'}")
            if 0 < left < MANY:
                break
            if aside:
                subprocess.run(["bash", "-c", put_back], cwd=work, env={**os.environ, **env}, capture_output=True, timeout=120)
            restore()
            stack.wait_healthy()
        else:
            run.check("deletion killed: part of the old data is left", False)
            return
        run.check("deletion killed: part of the old data is left", True, f"{left} of {MANY}")
        run.check("deletion killed: the block says so, the lock is free", code != 0 and look(UI, "test ! -e /data/.restore.lock"), f"exit code {code}")
        run.check("deletion killed: that part is not taken for data to put back", not aside)
        res = subprocess.run(["bash", "-c", put_back], cwd=work, env={**os.environ, **env}, text=True, capture_output=True, timeout=120)
        run.check("deletion killed: nothing to put back, and the block says so", res.returncode != 0 and "nothing to put back" in res.stderr, res.stderr.strip()[-200:])
        res = restore()
        run.check("deletion killed: the restore works when run again", res.returncode == 0, (res.stdout + res.stderr).strip()[-300:] if res.returncode else "")
        run.check("deletion killed: no rest of the old data is left", look(WORKER, "test ! -e /data/.restore-previous && test ! -e /data/.restore-incoming && test ! -e /data/old-note && test ! -e /data/many"))
        whole("deletion killed")

    def leftover(kind: str) -> None:
        """A press can leave the copy container behind. Make one by hand: the next restore must go through."""
        label = f"a copy container is left, {kind}"
        old = docker(*LEFT[kind], "--name", COPY, "--volumes-from", WORKER, ALPINE, "sleep", "600")
        calls.write_text("")
        path = f"{work / 'bin'}:{os.environ['PATH']}"
        again = lambda: subprocess.run(["bash", "-c", text], cwd=work, env={**os.environ, **env, "PATH": path}, text=True, capture_output=True, timeout=180)  # noqa: E731
        res = again()
        said = (res.stdout + res.stderr).strip()[-300:]
        status = {name: (inspect(name) or {"State": {"Status": "missing"}})["State"]["Status"] for name in (UI, WORKER)}
        run.note(f"{label}: exit code {res.returncode}; server {status[UI]}, worker {status[WORKER]}; calls: {' '.join(calls.read_text().split())}")
        run.check(f"{label}: the restore works", res.returncode == 0 and set(status.values()) == {"running"}, "" if res.returncode == 0 else said)
        run.check(f"{label}: the restore lock is free", look(UI, "test ! -e /data/.restore.lock"))
        run.check(f"{label}: that container is gone", inspect(old) is None and inspect(COPY) is None)
        if res.returncode:
            res = again()
            run.note(f"{label}: the same restore once more: exit code {res.returncode} {(res.stdout + res.stderr).strip()[-200:] if res.returncode else ''}")
            run.check(f"{label}: the restore lock is free after that one too", look(UI, "test ! -e /data/.restore.lock"))
        whole(label)

    run.on_cleanup("copy container", lambda: docker("rm", "-f", COPY, check=False))
    if run.args.broken in (None, "kept"):
        if run.args.broken:  # the early removal does nothing
            shim = work / "bin" / "docker"
            shim.write_text(shim.read_text().replace("exec ", f'[ "$1" = rm ] && ! grep -qx stop {calls} && exit 0\nexec '))
        for kind in LEFT:
            pay(13)
            leftover(kind)
            if run.args.broken:
                return
        if run.args.only_leftover:
            close_stack(run, stack)
            return
    if not run.args.broken:
        pay(13)
        res = restore()
        run.check("without a press: the restore works", res.returncode == 0 and "Worker identity and key restored" in res.stdout, (res.stdout + res.stderr).strip()[-300:] if res.returncode else "")
        whole("without a press")
    hits = 0
    for call, nth, delay, slow in PRESSES[:1] if run.args.broken else PRESSES:
        label = f"{call} {nth}, {'slow stop' if slow else f'{delay * 1000:.0f} ms'}"
        look(WORKER, "echo old > /data/old-note && echo old > /data/.old-note")
        if (call, nth) == ("run", 4):
            many()
        back, what = press(call, nth, delay, slow, "( trap '' INT; docker stop cashpilot-worker; sleep 90 )\n" if run.args.broken == "stuck" else text)
        run.note(f"{label}: {what}")
        if (call, nth) == ("run", 4):
            rest = docker("run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", "ls /data/.restore-incoming/many 2>/dev/null | wc -l")
            run.note(f"{label}: {rest} of {MANY} old files wait for deletion")
            seen = [(int(t) / 1e9, action) for t, action in (line.split() for line in docker("events", "--since", str(pressed[0] - 5), "--until", str(time.time()), "--filter", "container=cashpilot-restore-copy", "--format", "{{.TimeNano}} {{.Action}}").splitlines() if line.count(" ") == 1)]
            start = max((t for t, action in seen if action == "start"), default=0)
            die = max((t for t, action in seen if action == "die"), default=0)
            during = start < pressed[0] < die
            hits += during
            run.note(f"{label}: the deletion ran from {(start - pressed[0]) * 1000:+.0f} to {(die - pressed[0]) * 1000:+.0f} ms after the press")
        if not back and "compose-up" in what:
            run.note(f"{label}: the press came in the last step, `docker compose up`: only noted")
        else:
            run.check(f"{label}: the prompt comes back", back)
        if run.args.broken == "stuck":
            return
        if run.args.broken == "lost":
            look(WORKER, "rm /data/.old-note")
        if (call, nth) in (("run", 1), ("run", 5)):
            time.sleep(4)  # a container that starts late could still take the lock
        run.check(f"{label}: the restore lock is free", look(UI, "test ! -e /data/.restore.lock"))
        look(UI, "rm -rf /data/.restore.lock")  # so a lock that is left makes one check red, not all that follow
        aside = look(WORKER, "test -e /data/.restore-previous")
        found = places()
        # After the last step before `compose up` the backup is in place, and the old data is gone on purpose.
        ended = what.split("calls: ")[1].split(" stop ")[-1].split(" rm ")[0].split().count("run") >= 3 and not aside
        run.check(f"{label}: the old worker data is not lost", ended or "nowhere" not in found.values(), ("the restore had ended; " if ended else "") + ", ".join(f"{f} {where}" for f, where in found.items()))
        if run.args.broken:
            return
        if aside and (call, nth) == ("run", 4):
            count = docker("run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", "ls /data/.restore-previous/many 2>/dev/null | wc -l; ls -d /data/.restore-previous/.restore-incoming 2>/dev/null || true").split()
            run.check(f"{label}: the folder that is left holds all the old data", int(count[0]) == MANY, f"{count[0]} of {MANY} files, marker {'there' if len(count) > 1 else 'gone'}")
        if not aside and (call, nth) == ("run", 4):
            res = subprocess.run(["bash", "-c", put_back], cwd=work, env={**os.environ, **env}, text=True, capture_output=True, timeout=120)
            run.check(f"{label}: nothing to put back, and the block says so", res.returncode != 0 and "nothing to put back" in res.stderr and places()[".worker_key"] == "data", (res.stdout + res.stderr).strip()[-200:])
        res = restore()
        if aside:
            run.check(f"{label}: the block names the folder and changes nothing", res.returncode != 0 and KEPT in res.stderr)
            # The page gives two ways out: delete the old data, or move it back.
            if (call, nth) == ("run", 2):
                look(WORKER, "rm -rf /data/.restore-previous")
            else:
                res = subprocess.run(["bash", "-c", put_back], cwd=work, env={**os.environ, **env}, text=True, capture_output=True, timeout=120)
                run.note(f"{label}: the block that puts the old data back: exit code {res.returncode}, {(res.stdout + res.stderr).strip()[-200:]}")
                run.check(f"{label}: moving the folder's contents back gives all the old data", set(places().values()) == {"data"} and not look(WORKER, "test -e /data/.restore-previous"), ", ".join(f"{f} {where}" for f, where in places().items()))
            res = restore()
        run.check(f"{label}: the restore works when run again", res.returncode == 0, (res.stdout + res.stderr).strip()[-300:] if res.returncode else "")
        run.check(f"{label}: no rest of the old data is left", look(WORKER, "test ! -e /data/.restore-previous && test ! -e /data/.restore-incoming && test ! -e /data/old-note"))
        whole(label)
    if not run.args.broken:
        run.check("at least one press came while the old data was being removed", hits, f"{hits} presses")
        killed(stack)
        for delay in (0.05, 0.3):
            run.note(f"compose up, {delay * 1000:.0f} ms (only noted): {press('compose-up', 1, delay, False)[1]}")
            stack.compose("up", "-d")
            stack.wait_healthy()
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)
