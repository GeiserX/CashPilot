#!/usr/bin/env python3
"""Part H: the backup and restore blocks of docs/backup-restore.md, word for word, on real containers."""

from __future__ import annotations

import os
import re
import subprocess
import time
from pathlib import Path

from stagea import HERE, NEW, Run, close_stack, inspect, open_stack, wait_for
from terminal import Terminal

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
run = Run("h", __doc__, {"no-start": "UI backup, Ctrl+C: the server runs again", "no-restore": "restore: the data is what the backup held"})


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
        "the UI backup, the worker backup and the restore again, each with Ctrl+C in the terminal during the stop",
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
        return sorted(float(p["amount"]) for p in (value["payouts"] if isinstance(value, dict) else value))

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
        out, worker_out = made[0], backups("cashpilot-worker-backup")[0]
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

    # --- Ctrl+C during the stop
    def interrupted(block: str, container: str, delay: float, **variables: str) -> Terminal:
        """Run the block in an interactive shell, as a reader does, and press Ctrl+C once Docker stops the container."""
        path = work / "block.sh"
        path.write_text(block)
        events = subprocess.Popen(["docker", "events", "--filter", f"container={container}", "--filter", "event=kill", "--format", "kill"], stdout=subprocess.PIPE, text=True)
        try:
            time.sleep(1)
            term = Terminal("bash", "--norc", "--noprofile", "-i", cwd=str(work), env={**env, **variables, "PS1": "ready> "})
            term.expect("ready> ", 10)
            term.type(". ./block.sh\r")
            events.stdout.readline()
            time.sleep(delay)
            for _ in range(3):
                term.type("\x03")
                time.sleep(0.05)
            time.sleep(1)
            term.type("\recho BLOCK''END\r")
            term.expect("BLOCKEND", 90)
            term.type("exit\r")
            term.finish(15)
            return term
        finally:
            events.kill()
            events.wait()

    seen = payouts()
    block = text["ui backup"]
    if run.args.broken == "no-start":
        block = re.sub(r"docker start cashpilot-ui >/dev/null", "true", block)
    good = True
    for delay in (0.0,) if run.args.broken else (0.0, 0.05, 0.3):
        old = backups("cashpilot-backup")
        term = interrupted(block, UI, delay)
        up = running(UI)
        good = good and up
        run.note(f"UI backup, Ctrl+C after {delay} s: server {'runs' if up else 'is stopped'}; terminal: {' | '.join(line.strip() for line in term.text.splitlines()[-8:] if line.strip())[-300:]}")
        if not up:
            subprocess.run(["docker", "start", UI], capture_output=True)
        stack.wait_healthy()
        run.check(f"UI backup, Ctrl+C after {delay} s: a finished backup is there", not old or bool(backups("cashpilot-backup")))
    run.check("UI backup, Ctrl+C: the server runs again", good)
    run.check("UI backup, Ctrl+C: no data lost", payouts() == seen, str(payouts()))
    if run.args.broken:
        return
    good = True
    for delay in (0.0, 0.3):
        term = interrupted(text["worker backup"], WORKER, delay)
        up = running(WORKER)
        good = good and up
        run.note(f"worker backup, Ctrl+C after {delay} s: worker {'runs' if up else 'is stopped'}; terminal: {' | '.join(line.strip() for line in term.text.splitlines()[-8:] if line.strip())[-300:]}")
        if not up:
            subprocess.run(["docker", "start", WORKER], capture_output=True)
    run.check("worker backup, Ctrl+C: the worker runs again", good)
    run.check("worker backup, Ctrl+C: same box, online", stack.worker()["client_id"] == worker_before)

    # The page: after an interrupted restore, run the block again before you start the server.
    term = interrupted(restore, WORKER, 0.0, OUT=out, WORKER_OUT=worker_out)
    run.note(f"restore, Ctrl+C: server {'runs' if inspect(UI)['State']['Running'] else 'is stopped'}, worker {'runs' if inspect(WORKER)['State']['Running'] else 'is stopped'}; terminal: {' | '.join(line.strip() for line in term.text.splitlines()[-8:] if line.strip())[-300:]}")
    res = shell(restore, OUT=out, WORKER_OUT=worker_out)
    run.check("restore, Ctrl+C: the second run works", res.returncode == 0, (res.stdout + res.stderr).strip()[-300:])
    run.attempt("restore, Ctrl+C: the server is healthy", stack.wait_healthy)
    run.check("restore, Ctrl+C: the data is what the backup held", payouts() == [11, 12], str(payouts()))
    stack.login()
    run.check("restore, Ctrl+C: the worker is the same box", stack.worker()["client_id"] == worker_before and len(stack.http.ok("GET", "/api/workers")) == 1)
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)
