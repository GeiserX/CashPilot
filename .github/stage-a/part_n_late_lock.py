#!/usr/bin/env python3
"""Part N: one Ctrl+C while the backup or restore block creates or starts the container that takes its lock. No lock may be left, not even seconds later."""

from __future__ import annotations

import os
import re
import shutil
import signal
import subprocess
import threading
import time
from pathlib import Path

from stagea import ALPINE, NEW, Run, docker, inspect, open_stack, page_block, wait_for
from terminal import Terminal

UI = "cashpilot-ui"
LOCK = "/data/.restore.lock"
ENDED = r"block\.sh[\s\S]*(BLOCKEND|ready> $)"
#: Milliseconds after the call of `docker run` that takes the lock.
CALLED = tuple(range(0, 401, 20))
#: Milliseconds after Docker says that this container was created: it is not started yet, or just starting.
CREATED = (0, 5, 10, 20, 30, 40, 60, 80, 100, 130, 160, 200)
BUSY = (0, 20, 50, 100, 200, 400, 700)
SLOW = (0.5, 1.0, 2.0, 4.0)
run = Run("n", __doc__, {"no-cleanup": "backup without a press: the lock is gone"})


def on_volume(command: str) -> str:
    return docker("run", "--rm", "--label", "stage-a-look=1", "--volumes-from", UI, "--user", "0", ALPINE, "sh", "-c", command)


def lock() -> str:
    """What is on the volume now: nothing, or the lock and the number of ids in it."""
    return on_volume(f"if [ -e {LOCK} ]; then echo lock with $(ls -A {LOCK} | wc -l) ids; fi")


def lock_containers() -> dict[str, str]:
    """Containers that a block made for its lock and that are still in Docker."""
    out = {}
    for cid in docker("ps", "-aq", "--no-trunc").split():
        box = inspect(cid)
        if box and any(e.startswith("LOCK_ID=") for e in box["Config"]["Env"] or []):
            out[cid] = box["State"]["Status"]
    return out


def body(run: Run) -> None:
    run.begin([
        f"install {NEW}; the backup block without a press: the lock is gone",
        f"backup, one press {CALLED[0]} to {CALLED[-1]} ms after the lock's `docker run` is called ({len(CALLED)} moments)",
        f"backup and restore, one press {CREATED[0]} to {CREATED[-1]} ms after Docker created the lock's container ({len(CREATED)} moments each)",
        f"the same on a machine whose processors are all busy ({len(BUSY)} moments)",
        "the same while containerd is paused for a second, so the start waits",
        "each time: the prompt comes back, the server runs, and there is no lock when the block ends nor some seconds later",
        f"only measured: the start of that one container is held back for {', '.join(map(str, SLOW))} s",
        "a lock of a run that was killed: a new backup and a new restore are refused; the page's block for a leftover lock clears it. The command they print is only noted",
    ])
    backup = page_block('OUT="cashpilot-backup-$(date')
    if run.args.broken == "no-cleanup":
        backup, count = re.subn(r"^trap 'unlock \|\| exit 1' EXIT", "trap 'true' EXIT", backup, flags=re.M)
        if count != 1:
            raise RuntimeError("the line that lets the lock go was not found")
    restore = page_block("${OUT:?set OUT").replace("docker logs -f cashpilot-ui\n", "")
    stack = open_stack(run)
    work = run.dir / "home"
    (work / "bin").mkdir(parents=True)
    for name in ("docker-compose.yml", ".env"):
        os.symlink(stack.dir / name, work / name)
    calls = work / "calls"
    (work / "bin" / "docker").write_text(f'#!/bin/sh\necho "$1" >> {calls}\nexec {shutil.which("docker")} "$@"\n')
    (work / "bin" / "docker").chmod(0o755)
    env = {"COMPOSE_PROJECT_NAME": stack.project, "HOME": str(work), "WORKER_OUT": "none"}

    def shell(block: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", "-c", block], cwd=work, env={**os.environ, **env}, text=True, capture_output=True, timeout=180)

    res = shell(backup)
    run.check("backup without a press: it works", res.returncode == 0, res.stderr.strip()[-300:] if res.returncode else "")
    run.check("backup without a press: the lock is gone", not lock(), lock())
    if run.args.broken:
        return
    made = next(p.name for p in work.glob("cashpilot-backup-*"))
    shutil.copytree(work / made, work / "saved")
    env["OUT"] = "saved"
    stack.wait_healthy()
    late: list[str] = []

    def press(label: str, block: str, ms: int, created: bool = True, pause: float = 0, after: float = 4, strict: bool = True) -> None:
        """One press. created: count from Docker's note that the lock's container exists, not from the call.
        pause: stop containerd around the press for so many seconds."""
        (work / "block.sh").write_text(block)
        calls.write_text("")
        since = time.time()
        watch = subprocess.Popen(["docker", "events", "--filter", "type=container", "--filter", "event=create", "--format", "{{.Actor.Attributes.image}}"], text=True, stdout=subprocess.PIPE) if created else None
        term = Terminal("bash", "--norc", "--noprofile", "-i", cwd=str(work), env={**env, "PS1": "ready> ", "PATH": f"{work / 'bin'}:{os.environ['PATH']}"})
        held = 0
        try:
            term.expect("ready> ", 10)
            if watch:
                time.sleep(0.3)  # the watcher must be connected before the block starts
            term.type(". ./block.sh; echo CODE=$? BLOCK''END\r")
            if watch:
                # `docker compose create` of the restore makes nothing, so the first new container is the lock's.
                # The blocks name the image of the server by its id, and nothing else here does.
                assert watch.stdout
                limit = threading.Timer(40, watch.kill)
                limit.start()
                try:
                    if not any(line.strip() == image for line in iter(watch.stdout.readline, "")):
                        raise RuntimeError(f"no container for the lock in 40 s: {term.text[-300:]!r}")
                finally:
                    limit.cancel()
            else:
                end = time.monotonic() + 30
                while "run" not in calls.read_text().split():
                    if time.monotonic() > end:
                        raise RuntimeError(f"no docker run: {calls.read_text().split()}")
                    time.sleep(0.001)
            if pause:
                held = int(subprocess.run(["pidof", "-s", "containerd"], text=True, capture_output=True, check=True).stdout)
                os.kill(held, signal.SIGSTOP)
            time.sleep(ms / 1000)
            pressed = time.time()
            term.type("\x03")
            if held:
                time.sleep(pause)
                os.kill(held, signal.SIGCONT)
                held = 0
            try:
                term.expect(ENDED, 60)
                back = True
            except TimeoutError:
                back = False
            ended = time.time()
        finally:
            if held:
                os.kill(held, signal.SIGCONT)
            if watch:
                watch.kill()
                watch.wait()
            term.kill()
        first = lock()
        time.sleep(after)
        then = lock()
        rows = [line.split() for line in docker("events", "--since", str(since), "--until", str(time.time()), "--filter", "type=container", "--format", "{{.TimeNano}} {{.Action}} {{.Actor.ID}} {{.Actor.Attributes.image}}").splitlines()]
        rows = [r for r in rows if len(r) == 4 and r[1] in ("create", "start", "die") and r[3] == image]
        ids = list(dict.fromkeys(r[2] for r in rows))
        steps = ", ".join(f"{'ABCDEFGH'[min(ids.index(r[2]), 7)]} {r[1]} {int(r[0]) / 1e6 - pressed * 1000:+.0f}" for r in rows[:12])
        # The first container is the one that takes the lock.
        if any(r[2] == ids[0] and r[1] == "start" and int(r[0]) / 1e9 > ended for r in rows):
            late.append(label)
            steps += "; THE LOCK'S CONTAINER STARTED AFTER THE BLOCK HAD ENDED"
        code = re.search(r"CODE=(\d+)", term.text.split("block.sh", 1)[-1])
        what = f"prompt after {(ended - pressed) * 1000:.0f} ms, exit code {code.group(1) if code else '?'}; ms after the press: {steps}; {calls.read_text().split().count('run')} docker run calls"
        left = lock_containers()
        if left:
            run.note(f"{label}: containers left in Docker: {', '.join(left.values())}")
            docker("rm", "-f", *left)
        if strict:
            run.check(f"{label}: the prompt comes back", back)
            run.check(f"{label}: no lock when the block ends, none {after:.0f} s later", not first and not then, f"at once: {first or 'none'}, later: {then or 'none'}; {what}")
        else:
            run.note(f"MEASURED {label}: at once: {first or 'none'}, later: {then or 'none'}; {what}")
        on_volume(f"rm -rf {LOCK}")  # so a lock that is left makes one check red, not all that follow
        box = inspect(UI)
        assert box
        if strict and (block is backup or "stop" not in calls.read_text().split()):
            run.check(f"{label}: the server runs", box["State"]["Running"])
        if not box["State"]["Running"]:
            docker("start", UI)
        stack.wait_healthy()

    ui = inspect(UI)
    assert ui
    image = ui["Image"]
    for ms in CALLED:
        press(f"backup, {ms} ms after the call", backup, ms, created=False)
    for what, block in (("backup", backup), ("restore", restore)):
        for ms in CREATED:
            press(f"{what}, {ms} ms after the container was created", block, ms)

    burners = [subprocess.Popen(["sh", "-c", "while :; do :; done"]) for _ in range(4 * (os.cpu_count() or 2))]
    run.on_cleanup("busy processors", lambda: [b.kill() for b in burners])
    try:
        for what, block in (("backup", backup), ("restore", restore)):
            for ms in BUSY:
                press(f"{what}, processors busy, {ms} ms after the container was created", block, ms, after=8)
    finally:
        for b in burners:
            b.kill()
            b.wait()
    for what, block in (("backup", backup), ("restore", restore)):
        for ms in (0, 20, 50):
            press(f"{what}, containerd paused 1 s, {ms} ms after the container was created", block, ms, pause=1, after=6)
    run.note(f"the lock's container started after the block had ended in {len(late)} presses" + (": " + "; ".join(late) if late else ""))

    # How late may that start be before the cleanup misses it? runc starts each container, so hold one start back.
    real = Path(shutil.which("runc") or "/usr/bin/runc").resolve()
    moved, mark = real.with_name("runc.stage-a"), run.dir / "hold"
    real.rename(moved)
    run.on_cleanup("runc", lambda: moved.exists() and moved.replace(real))
    real.write_text(f'#!/bin/sh\ncase " $* " in *" start "*) if s=$(cat {mark} 2>/dev/null) && rm {mark} 2>/dev/null; then sleep "$s"; fi ;; esac\nexec {moved} "$@"\n')
    real.chmod(0o755)
    try:
        for what, block in (("backup", backup), ("restore", restore)):
            for seconds in SLOW:
                mark.write_text(str(seconds))
                press(f"{what}, that one start held back {seconds} s, press after 50 ms", block, 50, after=seconds + 4, strict=False)
                if mark.exists():
                    run.note("the start was not held back: the press came first")
                    mark.unlink()
    finally:
        moved.replace(real)

    # A run that was killed leaves its lock. The next one says no and prints a command.
    clear = page_block("for d in /data/.restore.lock/*")
    killed = subprocess.Popen(["bash", "-c", backup], cwd=work, env={**os.environ, **env}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    wait_for("the lock is taken", lock, 20, 0.1)
    os.killpg(killed.pid, signal.SIGKILL)
    killed.wait()
    time.sleep(12)  # a stop that is on its way
    docker("start", UI)
    stack.wait_healthy()
    run.check("a killed backup leaves its lock", "1 ids" in lock(), lock())
    for what, block in (("backup", backup), ("restore", restore)):
        res = shell(block)
        run.check(f"after a killed run: the {what} is refused", res.returncode != 0, res.stderr.strip()[-200:])
        printed = [line for line in res.stderr.splitlines() if line.startswith("docker run ") and "rmdir" in line]
        if printed:
            try_it = shell(printed[-1])
            run.note(f"after a killed run: the command that the {what} prints {'leaves' if lock() else 'clears'} the lock: {(try_it.stdout + try_it.stderr).strip()[-200:]}")
        else:
            run.check(f"after a killed run: the {what} names the section that clears the lock", 'follow "Clear a leftover lock"' in res.stderr, res.stderr.strip()[-300:])
        on_volume(f"rm -rf {LOCK}")
        on_volume(f"mkdir -p {LOCK}/of-a-killed-run")
    res = shell(clear)
    run.check("after a killed run: the page's block clears the lock", res.returncode == 0 and not lock(), (res.stdout + res.stderr).strip()[-200:])
    on_volume(f"mkdir {LOCK}")
    res = shell(clear)
    run.check("an empty lock: the page's block clears it", res.returncode == 0 and not lock(), (res.stdout + res.stderr).strip()[-200:])
    res = shell(backup)
    run.check("after all of it a normal backup works", res.returncode == 0 and not lock(), res.stderr.strip()[-250:] if res.returncode else "")


if __name__ == "__main__":
    run.main(body)
