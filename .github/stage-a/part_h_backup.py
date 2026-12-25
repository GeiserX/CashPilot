#!/usr/bin/env python3
"""Part H: the backup and restore blocks of docs/backup-restore.md, word for word, on real containers."""

from __future__ import annotations

import os
import re
import shutil
import signal
import subprocess
import time
from pathlib import Path

from stagea import ALPINE, HERE, NEW, Run, close_stack, docker, inspect, open_stack, wait_for
from terminal import Terminal

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
run = Run("h", __doc__, {"no-start": "UI backup, one press in the stop: the server runs again", "no-restore": "restore: the data is what the backup held"})


def blocks() -> dict[str, str]:
    """The shell blocks of the page that came with the commit under test, found by what they do."""
    folder = Path(os.environ.get("STAGE_A_ASSETS", HERE / "assets"))
    found = re.findall(r"^```bash\n(.*?)^```", (folder / "new" / "backup-restore.md").read_text(), re.M | re.S)
    marks = {"ui backup": 'OUT="cashpilot-backup-$(date', "worker backup": 'BACKUP="cashpilot-worker-backup-$(date', "verify": "verify_encryption_key_persisted",
             "worker restore": "BACKUP=cashpilot-worker-backup-YYYYMMDD-HHMMSS", "restore": "${OUT:?set OUT"}
    out = {}
    for name, mark in marks.items():
        hits = [b for b in found if mark in b]
        if len(hits) != 1:
            raise RuntimeError(f"{len(hits)} blocks on the page for {name}")
        out[name] = hits[0]
    return out


def body(run: Run) -> None:
    run.begin([
        f"install {NEW}, two payouts, then the UI backup, the worker backup and the check of the page",
        "one more payout, then the full restore: the third payout is gone, the first two and the login are there, the worker keeps its id",
        "the worker-only restore",
        "the UI backup, the worker backup and the restore again, with Ctrl+C in the terminal during the stop, the copy and the start, and once in each of the two stops",
    ])
    text = blocks()
    stack = open_stack(run)
    admin, work = stack.admin, run.dir / "home"
    work.mkdir()
    for name in ("docker-compose.yml", ".env"):  # the reader runs the blocks in the install folder
        os.symlink(stack.dir / name, work / name)
    env = {"COMPOSE_PROJECT_NAME": stack.project, "HOME": str(work)}

    def pay(amount: int) -> None:
        admin.ok("POST", "/api/earnings/payouts", {"platform": "honeygain", "amount": amount, "currency": "USD", "method": "test"})

    def payouts() -> list[float]:
        value = admin.ok("GET", "/api/earnings/payouts")
        return sorted(float(p["amount"]) for p in value["confirmed"] + value["probable"])

    def shell(block: str, **variables: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", "-c", block], cwd=work, env={**os.environ, **env, **variables}, text=True, capture_output=True, timeout=180)

    def running(name: str, seconds: float = 20) -> bool:
        """Running, and still running 2 seconds later: a stop that is on its way counts as stopped."""
        try:
            wait_for(name, lambda: inspect(name)["State"]["Running"], seconds)
        except TimeoutError:
            return False
        time.sleep(2)
        return inspect(name)["State"]["Running"]

    def backups(prefix: str) -> list[str]:
        return sorted(p.name for p in work.glob(prefix + "-*") if not p.name.endswith(".part"))

    pay(11)
    pay(12)
    worker_before = stack.worker()["client_id"]

    if run.args.broken != "no-start":
        res = shell(text["ui backup"])
        run.check("UI backup", res.returncode == 0, res.stderr.strip()[-250:])
        made = backups("cashpilot-backup")
        files = {p.name: oct(p.stat().st_mode & 0o777) for p in (work / made[0]).iterdir()} if made else {}
        run.check("UI backup: files are there and private", {"cashpilot.db", ".fernet_key"} <= set(files) and set(files.values()) == {"0o600"}, str(files))
        run.check("UI backup: the server runs again", running(UI))
        res = shell(text["worker backup"])
        run.check("worker backup", res.returncode == 0 and "Worker identity and key present" in res.stdout, (res.stdout + res.stderr).strip()[-250:])
        run.check("worker backup: the worker runs again", running(WORKER))
        # The page keeps one UI backup a day and replaces it, so this test keeps the first under another name.
        out, worker_out = "first-backup", backups("cashpilot-worker-backup")[0]
        shutil.copytree(work / made[0], work / out)
        # From 4.0 on the page says to name a 3.x image here.
        check = re.sub(r"^IMAGE=.*$", "IMAGE=drumsergio/cashpilot:3.7.0", text["verify"], count=1, flags=re.M)
        stack.wait_healthy()
        res = shell(check, OUT=out)
        note = (res.stdout + res.stderr).strip()[-250:]
        run.check("the check of the page reads the backup", "SQLite ok" in res.stdout and (res.returncode == 0 or "No encrypted values" in note), note)

        pay(13)
        run.check("third payout is in", payouts() == [11, 12, 13], str(payouts()))
        # The last line follows the log for ever; a reader leaves it with Ctrl+C.
        restore = text["restore"].replace("docker logs -f cashpilot-ui\n", "")
        if run.args.broken != "no-restore":
            res = shell(restore, OUT=out, WORKER_OUT=worker_out)
            run.check("restore", res.returncode == 0 and "Worker identity and key restored" in res.stdout, (res.stdout + res.stderr).strip()[-300:])
        run.attempt("restore: the server is healthy", stack.wait_healthy)
        run.check("restore: the data is what the backup held", payouts() == [11, 12], str(payouts()))
        if run.args.broken:
            return
        run.attempt("restore: sign in", stack.login)
        run.attempt("restore: the server can write", lambda: pay(14))
        run.check("restore: the worker is the same box", stack.worker()["client_id"] == worker_before and len(stack.http.ok("GET", "/api/workers")) == 1)
        res = shell(text["worker restore"].replace("cashpilot-worker-backup-YYYYMMDD-HHMMSS", worker_out))
        run.check("worker-only restore", res.returncode == 0, res.stderr.strip()[-250:])
        run.check("worker-only restore: same box, online", running(WORKER) and stack.worker()["client_id"] == worker_before)

    # --- Ctrl+C. This `docker` notes each call and becomes the real one, so the test knows when to press.
    calls, shim = run.dir / "calls", run.dir / "bin"
    shim.mkdir()
    (shim / "docker").write_text(f'#!/bin/sh\n[ "$1" = compose ] && w="compose-$2" || w="$1"\necho "$w" >> {calls}\nexec {shutil.which("docker")} "$@"\n')
    (shim / "docker").chmod(0o755)

    def docker_busy(pause: bool) -> None:
        """Pause the Docker daemon, or let it go on: a call that is on its way then waits, as on a busy host."""
        os.kill(int(Path("/var/run/docker.pid").read_text()), signal.SIGSTOP if pause else signal.SIGCONT)

    def interrupted(block: str, presses: list[tuple[str, int, float]], container: str = UI, slow: bool = False, busy: bool = False, **variables: str) -> tuple[bool, str]:
        """Run the block in an interactive shell, as a reader does. Each press is (docker call, which one, seconds after it).
        slow: the program does not react to the stop, so Docker needs its full 10 seconds.
        busy: Docker does not answer while the key is pressed, so the press always meets a call that is not done.
        Returns whether the container still runs some seconds after the block ended, and what happened."""
        (work / "block.sh").write_text(block)
        calls.write_text("")
        since = str(time.time())
        if slow:
            pids = [line.split()[0] for line in docker("top", container, "-eo", "pid,comm").splitlines()[1:] if "cashpilot-" in line]
            if not pids:
                raise RuntimeError(f"no program found in {container}")
            for pid in pids:
                os.kill(int(pid), signal.SIGSTOP)
        term = Terminal("bash", "--norc", "--noprofile", "-i", cwd=str(work), env={**env, **variables, "PS1": "ready> ", "PATH": f"{shim}:{os.environ['PATH']}"})
        term.expect("ready> ", 10)
        term.type(". ./block.sh; echo CODE=$? BLOCK''END\r")
        pressed = 0
        for call, nth, delay in presses:
            end = time.monotonic() + 40
            while calls.read_text().split().count(call) < nth and time.monotonic() < end and "BLOCKEND" not in term.text:
                time.sleep(0.003)
            if calls.read_text().split().count(call) >= nth:
                try:
                    if busy:
                        docker_busy(True)
                    time.sleep(delay)
                    term.type("\x03")
                    pressed += 1
                    if busy:
                        time.sleep(0.3)
                finally:
                    if busy:
                        docker_busy(False)
        # Only what comes after the command line counts, not the prompt it was typed at.
        ended = r"block\.sh[\s\S]*(BLOCKEND|ready> $)"
        try:
            term.expect(ended, 40)
        except TimeoutError:
            who = subprocess.run(["ps", "-o", "pid,ppid,pgid,tpgid,stat,wchan:20,etime,args", "--forest", "-s", str(term.proc.pid)], text=True, capture_output=True).stdout
            run.note(f"no prompt 40 s after the press; calls: {calls.read_text().split()}; programs in the terminal:\n" + "\n".join(line[:170] for line in who.splitlines()))
            began = time.monotonic()
            term.type("\x03")
            try:
                term.expect(ended, 30)
                run.note(f"a second press ended it after {time.monotonic() - began:.1f} s")
            except TimeoutError:
                run.note("a second press did not end it in 30 s")
            raise RuntimeError("the block did not come back to the prompt within 40 s after one press") from None
        term.type("\rexit\r")
        term.finish(15)
        time.sleep(14 if slow else 5)  # a slow stop can still end the container up to 10 seconds later
        up = inspect(container)["State"]["Running"]
        events = docker("events", "--since", since, "--until", str(time.time()), "--filter", f"container={container}", "--format", "{{.TimeNano}} {{.Action}}")
        steps = [f"{int(t) / 1e9 - float(since):.1f}s {what}" for t, what in (line.split(" ", 1) for line in events.splitlines()) if what.split(":")[0] in ("kill", "die", "stop", "start")]
        shown = " | ".join(line.strip() for line in term.text.split("block.sh", 1)[-1].splitlines() if line.strip())[-350:]
        if pressed != len(presses):
            raise RuntimeError(f"only {pressed} of {len(presses)} presses: {calls.read_text().split()}")
        return up, f"calls: {' '.join(calls.read_text().split())}; Docker: {', '.join(steps)}; terminal: {shown}"

    cases = {
        "one press in the stop": ([("stop", 1, 0.08)], False),
        "one press in a slow stop": ([("stop", 1, 1.0)], True),
        "one press in the copy": ([("cp", 1, 0.03)], False),
        "a press in each stop": ([("stop", 1, 1.0), ("stop", 2, 1.0)], True),
    }
    # The start is over in a moment. Three presses meet a busy Docker, three come at a natural moment.
    aimed = {f"one press in the start, Docker busy, {n}": 0.25 for n in (1, 2, 3)}
    free = {f"one press {ms} ms into the start": ms / 1000 for ms in (10, 20, 35)}
    seen = payouts()
    if run.args.broken == "no-start":
        broken = text["ui backup"].replace("docker start cashpilot-ui >/dev/null", "true")
        up, what = interrupted(broken, cases["one press in the stop"][0])
        run.check("UI backup, one press in the stop: the server runs again", up, what)
        return
    for label, container, name in (("UI backup", UI, "ui backup"), ("worker backup", WORKER, "worker backup")):
        prefix = "cashpilot-backup" if container == UI else "cashpilot-worker-backup"
        todo = {case: (presses, slow, False) for case, (presses, slow) in cases.items()}
        todo |= {case: ([("start", 1, delay)], False, case in aimed) for case, delay in (aimed | free).items()}
        hits = 0
        for case, (presses, slow, busy) in todo.items():
            old = backups(prefix)
            up, what = interrupted(text[name], presses, container, slow, busy)
            run.note(what)
            if case in aimed or case in free:
                # Interrupted: Docker said so, or the block had to start a second time.
                hit = calls.read_text().split().count("start") > 1 or "failed to start containers" in what
                hits += hit
                run.note(f"{label}, {case}: the press {'interrupted the start' if hit else 'came before or after the start'}")
                if case in aimed:
                    run.check(f"{label}, {case}: the press really hit the start", hit)
            run.check(f"{label}, {case}: the {'server' if container == UI else 'worker'} runs again", up, "" if up else what)
            if not up:
                docker("start", container)
            run.check(f"{label}, {case}: the earlier backup is still there", set(old) <= set(backups(prefix)))
            if container == UI:
                stack.wait_healthy()
                run.check(f"{label}, {case}: no data lost", payouts() == seen, str(payouts()))
        run.note(f"{label}: {hits} of {len(aimed) + len(free)} presses interrupted the start")
    run.check("worker backup: after all of it the same box, online", stack.worker()["client_id"] == worker_before)

    # The page: after an interrupted restore, run the block again before you start the server. If the
    # worker's files were already exchanged, the block keeps the old ones, changes nothing and says so.
    kept = "holds the worker data an interrupted restore set aside. Check it, remove it, then restore again; nothing changed"

    def in_worker(command: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["docker", "run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", command], text=True, capture_output=True, timeout=60)

    for case, press in {**{f"one press {ms} ms into the stop": ("stop", 1, ms / 1000) for ms in (50, 120, 300)}, "one press in the copy of the server's files": ("run", 3, 0.0)}.items():
        up, what = interrupted(restore, [press], UI, OUT=out, WORKER_OUT=worker_out)
        run.note(f"restore, {case}: server {'runs' if up else 'is stopped'}; {what}")
        res = shell(restore, OUT=out, WORKER_OUT=worker_out)
        if res.returncode and kept in res.stderr:
            old = in_worker("for f in .worker_id .worker_key; do test -s /data/.restore-previous/$f || test -s /data/$f || exit 1; done")
            run.check(f"restore, {case}: the old worker data is kept, as the block says", old.returncode == 0)
            in_worker("rm -rf /data/.restore-previous")
            res = shell(restore, OUT=out, WORKER_OUT=worker_out)
        run.check(f"restore, {case}: works when run again as the page says", res.returncode == 0, (res.stdout + res.stderr).strip()[-300:])
        run.attempt(f"restore, {case}: the server is healthy", stack.wait_healthy)
        run.check(f"restore, {case}: the data is what the backup held", payouts() == [11, 12], str(payouts()))
    stack.login()
    run.check("restore again: the worker is the same box", stack.worker()["client_id"] == worker_before and len(stack.http.ok("GET", "/api/workers")) == 1)
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)
