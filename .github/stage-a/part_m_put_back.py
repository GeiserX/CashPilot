#!/usr/bin/env python3
"""Part M: the block "To put the old data back" of docs/backup-restore.md, for each state an interrupted restore can leave, and with one Ctrl+C in it."""

from __future__ import annotations

import os
import shutil
import subprocess
import time

from stagea import ALPINE, NEW, Run, close_stack, docker, open_stack, put_back_block
from terminal import Terminal

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
FILES = 300  # enough entries for a press to land in the middle
DELAYS = (0.1, 0.15, 0.2, 0.3, 0.4, 0.5, 0.7)
#: Old data: files, hidden files, a name with a space, a folder that the backup has too, and one that it has not.
OLD_DATA = f"""set -e; cd /data
echo old > old-note; echo old > .old-note; echo old > 'old note'; mkdir -p both/deep .only-old; echo old > both/deep/file; echo old > both/old; echo old > .only-old/file
i=0; while [ $i -lt {FILES} ]; do echo old$i > n-$i; i=$((i+1)); done"""
#: The first moment: half of the old data is set aside, the copied backup waits.
HALF = """set -e; cd /data; mkdir .restore-previous; mkdir .restore-incoming; echo new > .restore-incoming/old-note
mv both old-note .worker_key .restore-previous/; for f in n-1*; do mv "$f" .restore-previous/; done"""
#: The second moment: all the old data is set aside, and the backup, with other contents, is in its place.
#: OLDER: as the restore block of an earlier page left it. MARKED: with the empty folder that says the old data is complete.
OLDER = """set -e; cd /data; mkdir .restore-previous
for f in * .[!.]*; do case "$f" in .restore-previous) ;; *) mv "$f" .restore-previous/ ;; esac; done
echo new > .worker_id; echo new > .worker_key; echo new > old-note; mkdir both; echo new > both/new; echo new > n-1; echo new > only-backup"""
MARKED = OLDER + "; mkdir .restore-previous/.restore-incoming"
LIST = "cd /data; find . -type f ! -path './.restore-*' -exec sha256sum {} +"
run = Run("m", __doc__, {"not-run": "half set aside: all the old data is in place"})


def inside(command: str) -> str:
    return docker("run", "--rm", "--volumes-from", WORKER, "--user", "0", ALPINE, "sh", "-c", command)


def files() -> dict[str, str]:
    return {name: digest for digest, name in (line.split("  ", 1) for line in inside(LIST).splitlines())}


def body(run: Run) -> None:
    run.begin([
        f"install {NEW}, stop both services, give the worker's folder {FILES} more files and two folders",
        "half set aside: some of the old data in .restore-previous, the rest in place. Run the block: every old file is back with its contents",
        "backup in place: all the old data in .restore-previous, other files with the same names in place, with and without the marker of a complete set. The same; with the marker no file of the backup is left",
        f"each state again, with one Ctrl+C {', '.join(f'{d:.2f}' for d in DELAYS)} s after the block starts its container, then the block once more: the same",
        "start both services: the worker is the same box",
    ])
    text = put_back_block()
    run.note("the block: " + " | ".join(text.strip().splitlines()))
    stack = open_stack(run)
    box = stack.worker()["client_id"]
    stack.compose("stop")
    work = run.dir / "home"
    (work / "bin").mkdir(parents=True)
    calls = work / "calls"
    (work / "bin" / "docker").write_text(f'#!/bin/sh\necho "$1" >> {calls}\nexec {shutil.which("docker")} "$@"\n')
    (work / "bin" / "docker").chmod(0o755)
    (work / "block.sh").write_text(text)
    env = {**os.environ, "COMPOSE_PROJECT_NAME": stack.project}
    inside(OLD_DATA)
    owners = "cd /data; find . ! -path './.restore-*' -exec stat -c '%u:%g %a %n' {} + | sort"
    want, owned = files(), inside(owners)

    def block() -> str:
        res = subprocess.run(["bash", "-c", text], cwd=work, env=env, text=True, capture_output=True, timeout=120)
        return f"exit code {res.returncode}" + (f", {(res.stdout + res.stderr).strip()[-250:]}" if (res.stdout + res.stderr).strip() else "")

    def judge(label: str, note: str) -> None:
        got = files()
        wrong = [n for n in want if got.get(n) != want[n]]
        left = inside("cd /data; ls -d .restore-previous 2>/dev/null || true")
        run.check(f"{label}: all the old data is in place", not wrong and not left, note + (f"; {len(wrong)} of {len(want)} files missing or changed: {', '.join(wrong[:5])}" if wrong else "") + (f"; {left} is left" if left else ""))
        have = set(inside(owners).splitlines())
        run.check(f"{label}: owners and modes are as before", not [x for x in owned.splitlines() if x not in have and not x.endswith(" .")])
        extra = ", ".join(sorted(set(got) - set(want))) or "none"
        if "marker" in label:
            run.check(f"{label}: no file of the backup is left", extra == "none", extra if extra != "none" else "")
        else:
            run.note(f"{label}: files that only the backup had, still there: {extra}")
        inside("cd /data; rm -rf .restore-incoming both/new only-backup")

    def press(delay: float) -> str:
        calls.write_text("")
        term = Terminal("bash", "--norc", "--noprofile", "-i", cwd=str(work), env={**env, "PS1": "ready> ", "PATH": f"{work / 'bin'}:{os.environ['PATH']}"})
        try:
            term.expect("ready> ", 10)
            term.type(". ./block.sh; echo CODE=$? BLOCK''END\r")
            end = time.monotonic() + 30
            while "run" not in calls.read_text().split():
                if time.monotonic() > end:
                    raise RuntimeError(f"the block called no docker run: {calls.read_text().split()}")
                time.sleep(0.002)
            time.sleep(delay)
            began = time.monotonic()
            term.type("\x03")
            term.expect(r"block\.sh[\s\S]*(BLOCKEND|ready> $)", 40)
            return f"prompt after {time.monotonic() - began:.1f} s"
        finally:
            term.kill()

    for label, state in (("half set aside", HALF), ("backup in place, older block", OLDER), ("backup in place, with the marker", MARKED)):
        inside(state)
        judge(label, "" if run.args.broken else block())
        if run.args.broken:
            return
        for delay in DELAYS:
            inside(state)
            before = int(inside("ls -A /data/.restore-previous | wc -l"))
            took = press(delay)
            left = int(inside("ls -A /data/.restore-previous 2>/dev/null | wc -l"))
            again = block()
            judge(f"{label}, press after {delay:.2f} s", f"{took}; {left} of {before} entries were still set aside; run again: {again}")
    # A link in place of the folder would lead the command out of the volume.
    inside("mkdir /data/elsewhere && echo far > /data/elsewhere/far && ln -s /data/elsewhere /data/.restore-previous")
    answer = block()
    run.check("a link instead of the folder: refused, nothing changed", "exit code 0" not in answer and inside("cat /data/elsewhere/far") == "far" and files().keys() - want.keys() == {"./elsewhere/far"}, answer)
    inside("rm -rf /data/.restore-previous /data/elsewhere")
    # A press between Docker's create and start leaves the block's container behind: no fixed name, never started.
    left = docker("ps", "-aq", "--filter", "status=created", "--filter", f"volume={stack.project}_cashpilot_worker_data_owned").split()
    run.note(f"containers that a press left, created and never started: {len(left)}")
    if left:
        docker("rm", *left)
    stack.compose("up", "-d")
    stack.wait_healthy()
    stack.address_known()
    run.check("the worker is the same box", stack.worker()["client_id"] == box)
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)
