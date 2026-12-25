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

from stagea import ALPINE, HERE, NEW, OLD, Run, Stack, docker, inspect, open_stack, wait_for
from terminal import Terminal

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
#: A lock that another run holds: a folder with the folder of that run in it. The second command is true only if both are there.
THEIRS = "mkdir -p /data/.restore.lock/of-another-run"
STILL_THEIRS = "rmdir /data/.restore.lock/of-another-run && rmdir /data/.restore.lock"
run = Run("h", __doc__, {"no-start": "UI backup, one press in the stop: the server runs again", "no-lock": "a backup while the lock is held: refused", "no-restore": "restore: the data is what the backup held"})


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
        "one Ctrl+C while the backup takes its lock and while it lets it go: the lock is gone and the server runs",
        "a backup while a restore runs, and a restore while a backup runs: the second one refuses and changes nothing",
        "one Ctrl+C while a backup or a restore asks for a lock that somebody else holds: that lock stays",
        f"the UI backup and the restore of the same page on a {OLD} install",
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
        if run.args.broken == "no-restore":
            return
        run.attempt("restore: sign in", stack.login)
        run.attempt("restore: the server can write", lambda: pay(14))
        run.check("restore: the worker is the same box", stack.worker()["client_id"] == worker_before and len(stack.http.ok("GET", "/api/workers")) == 1)
        res = shell(text["worker restore"].replace("cashpilot-worker-backup-YYYYMMDD-HHMMSS", worker_out))
        run.check("worker-only restore", res.returncode == 0, res.stderr.strip()[-250:])
        run.check("worker-only restore: same box, online", running(WORKER) and stack.worker()["client_id"] == worker_before)

        # A restore that ended while it removed the old data can leave this folder.
        subprocess.run(["docker", "run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", "mkdir /data/.restore-incoming && echo old > /data/.restore-incoming/old-note"], check=True, capture_output=True, timeout=60)
        res = shell(text["worker restore"].replace("cashpilot-worker-backup-YYYYMMDD-HHMMSS", worker_out))
        clean = subprocess.run(["docker", "run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", "test ! -e /data/.restore-incoming && test ! -e /data/old-note"], capture_output=True, timeout=60).returncode == 0
        run.check("worker-only restore: a rest of old data does not come back", res.returncode == 0 and clean and running(WORKER), res.stderr.strip()[-250:])

    # --- the lock that a backup and a restore share
    def on_volume(command: str) -> bool:
        return subprocess.run(["docker", "run", "--rm", "--volumes-from", UI, "--user", "0", ALPINE, "sh", "-c", command], capture_output=True, timeout=60).returncode == 0

    def unlocked(label: str) -> None:
        run.check(f"{label}: the lock is gone", on_volume("test ! -e /data/.restore.lock"))
        on_volume("rm -rf /data/.restore.lock")  # so a lock that is left makes one check red, not all that follow

    def started() -> str:
        return inspect(UI)["State"]["StartedAt"]

    def freeze() -> None:
        """The server does not react to the stop, so the stop takes Docker's full 10 seconds."""
        for line in docker("top", UI, "-eo", "pid,comm").splitlines()[1:]:
            if "cashpilot-" in line:
                os.kill(int(line.split()[0]), signal.SIGSTOP)

    def content(prefix: str = "cashpilot-backup") -> dict[str, float]:
        return {str(p.relative_to(work)): p.stat().st_mtime for d in work.glob(prefix + "-*") for p in d.rglob("*") if p.is_file()}

    locks = "/data/.restore.lock" in text["ui backup"]
    if not locks:
        run.note("the backup block of this page takes no lock: the cases with the lock are left out")
    if locks and run.args.broken in (None, "", "no-lock"):
        before, files_before = started(), content()
        if run.args.broken != "no-lock":
            on_volume(THEIRS)
        res = shell(text["ui backup"])
        answer = (res.stdout + res.stderr).strip()[-200:]
        run.check("a backup while the lock is held: refused", res.returncode != 0, answer)
        if run.args.broken:
            return
        run.check("a backup while the lock is held: the server was not stopped, the old backup is as it was", started() == before and content() == files_before)
        run.check("a backup while the lock is held: the lock is still there", on_volume(STILL_THEIRS))
        # A lock without an id in it, as the block of an earlier page makes it.
        on_volume("mkdir /data/.restore.lock")
        for what, res in (("backup", shell(text["ui backup"])), ("restore", shell(restore, OUT=out, WORKER_OUT=worker_out))):
            run.check(f"a {what} while a lock without an id is held: refused, the server was not stopped", res.returncode != 0 and started() == before, (res.stdout + res.stderr).strip()[-200:])
        run.check("a lock without an id: still there", on_volume("rmdir /data/.restore.lock"))

        def beside(first: str, second: str, first_env: dict[str, str], second_env: dict[str, str]) -> tuple[subprocess.CompletedProcess[str], int, str]:
            """Start the first block, and the second one while the first waits for the server to stop."""
            freeze()
            with open(run.dir / "first.log", "w+") as log:
                one = subprocess.Popen(["bash", "-c", first], cwd=work, env={**os.environ, **env, **first_env}, stdout=log, stderr=subprocess.STDOUT)
                wait_for("the first block holds the lock", lambda: on_volume("test -e /data/.restore.lock"), 30, 0.2)
                time.sleep(1)
                two = shell(second, **second_env)
                still = one.poll() is None
                code = one.wait(120)
                log.seek(0)
                run.check("the second block ran while the first was at work", still)
                return two, code, log.read().strip()[-250:]

        pay(15)
        files_before = content()
        two, code, said = beside(restore, text["ui backup"], {"OUT": out, "WORKER_OUT": worker_out}, {})
        run.check("a backup while a restore runs: refused", two.returncode != 0, (two.stdout + two.stderr).strip()[-200:])
        run.check("a backup while a restore runs: the old backup is as it was", content() == files_before)
        run.check("a backup while a restore runs: the restore ends well", code == 0, said if code else "")
        run.attempt("a backup while a restore runs: the server is healthy", stack.wait_healthy)
        run.check("a backup while a restore runs: the data is what the backup held", payouts() == [11, 12], str(payouts()))
        unlocked("a backup while a restore runs")
        stack.login()
        pay(16)
        held = payouts()
        worker_started = inspect(WORKER)["State"]["StartedAt"]
        two, code, said = beside(text["ui backup"], restore, {}, {"OUT": out, "WORKER_OUT": worker_out})
        run.check("a restore while a backup runs: refused", two.returncode != 0 and "/data/.restore.lock" in two.stderr, (two.stdout + two.stderr).strip()[-300:])
        run.check("a restore while a backup runs: the backup ends well", code == 0, said if code else "")
        run.attempt("a restore while a backup runs: the server is healthy", stack.wait_healthy)
        run.check("a restore while a backup runs: nothing was restored, the worker was not stopped", payouts() == held and inspect(WORKER)["State"]["StartedAt"] == worker_started, str(payouts()))
        unlocked("a restore while a backup runs")
    if run.args.broken == "no-lock":
        raise RuntimeError("this page has no lock to leave out")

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
    # `docker run` of the backup: the first takes the lock, the second lets it go.
    lock_cases = {f"one press {ms} ms into {what}": ([("run", n, ms / 1000)], False) for n, what in ((1, "taking the lock"), (2, "letting the lock go")) for ms in (0, 50, 100, 200, 300, 400)} if locks else {}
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
        if container == UI:
            todo |= {case: (presses, slow, False) for case, (presses, slow) in lock_cases.items()}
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
                if locks:
                    unlocked(f"{label}, {case}")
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
    if locks:
        # Somebody else holds the lock, and the press comes while the block asks for it: that lock must stay.
        for what, block, given in (("backup", text["ui backup"], {}), ("restore", restore, {"OUT": out, "WORKER_OUT": worker_out})):
            for ms in (0, 100, 200, 350):
                label = f"{what}, one press {ms} ms into asking for a lock that somebody else holds"
                on_volume(THEIRS)
                before, held = started(), payouts()
                _, said = interrupted(block, [("run", 1, ms / 1000)], UI, **given)
                run.check(f"{label}: that lock is still there", on_volume(STILL_THEIRS), said)
                run.check(f"{label}: the server was not stopped, no data changed", started() == before and payouts() == held)
        res = shell(text["ui backup"])
        run.check("after all of it a normal backup works", res.returncode == 0, res.stderr.strip()[-250:] if res.returncode else "")
        unlocked("after all of it")

    # --- the same page on a 3.x install, as somebody does before the upgrade
    stack.remove()
    stack = Stack(run, OLD, folder=run.dir / "install-old")
    stack.up()
    stack.wait_healthy()
    stack.register_owner()
    old_box, admin = stack.worker()["client_id"], stack.admin
    work = run.dir / "home-old"
    work.mkdir()
    for name in ("docker-compose.yml", ".env"):
        os.symlink(stack.dir / name, work / name)
    env |= {"COMPOSE_PROJECT_NAME": stack.project, "HOME": str(work)}
    pay(11)
    before = started()
    res = shell(text["ui backup"])
    run.check(f"{OLD}: the UI backup of the page", res.returncode == 0, (res.stdout + res.stderr).strip()[-250:])
    made = backups("cashpilot-backup")
    files = {p.name: oct(p.stat().st_mode & 0o777) for p in (work / made[0]).iterdir()} if made else {}
    run.check(f"{OLD}: files are there and private", {"cashpilot.db", ".fernet_key"} <= set(files) and set(files.values()) == {"0o600"}, str(files))
    run.check(f"{OLD}: the server was stopped for it and runs again", running(UI) and started() != before)
    unlocked(f"{OLD}")
    stack.wait_healthy()
    pay(12)
    res = shell(text["restore"].replace("docker logs -f cashpilot-ui\n", ""), OUT=made[0], WORKER_OUT="none")
    run.check(f"{OLD}: the restore of the page", res.returncode == 0, (res.stdout + res.stderr).strip()[-250:] if res.returncode else "")
    run.attempt(f"{OLD}: the server is healthy", stack.wait_healthy)
    run.check(f"{OLD}: the data is what the backup held", payouts() == [11], str(payouts()))
    stack.login()
    run.check(f"{OLD}: the worker is the same box", stack.worker()["client_id"] == old_box)
    unlocked(f"{OLD}, restore")
    stack.remove()


if __name__ == "__main__":
    run.main(body)
