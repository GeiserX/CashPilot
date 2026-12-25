#!/usr/bin/env python3
"""Part J: one Ctrl+C in `docker compose stop`: alone, in the 4.0 restore block and in the 3.7.3 one, with two Compose versions."""

from __future__ import annotations

import hashlib
import os
import platform
import re
import shutil
import signal
import subprocess
import time
import urllib.request
from pathlib import Path

from stagea import ALPINE, HERE, NEW, OLD, Run, Stack, docker, guard, inspect
from terminal import Terminal

UI, WORKER = "cashpilot-ui", "cashpilot-worker"
#: The Compose of GitHub's amd64 machine and the one of its arm64 machine, with the digests of the release page.
COMPOSE = {
    "v5.1.3": {"x86_64": "a0298760c9772d2c06888fc8703a487c94c3c3b0134adeef830742a2fc7647b4", "aarch64": "e8105a3e687ea7e0b0f81abe4bf9269c8a2801fb72c2b498b5ff2472bc54145f"},
    "v2.38.2": {"x86_64": "486b3ffc0f806ca2efbc430cef89955386011662f0c76bad17c103d059cfa9cf", "aarch64": "4d0f7678dd3338452beba4518e36a8e22b20cad79ba2535c687da554dc3997fb"},
}
DELAYS = (0.03, 0.05, 0.08, 0.12, 0.2)
SOON, LONG, SECOND = 15, 180, 30  # seconds: a normal end, the limit for the first hang of a kind, after a second press
END = time.monotonic() + 22 * 60
ENDED = r"block\.sh[\s\S]*(BLOCKEND|ready> $)"
PLAIN = f"docker compose stop {WORKER}\ndocker compose stop {UI}\n"
run = Run("j", __doc__, {"never-ends": "4.0.0, Compose v5.1.3, plain stop: every press gives the prompt back"})


def fetch(url: str) -> bytes:
    with urllib.request.urlopen(url, timeout=60) as reply:
        return reply.read()


def restore_block(page: str) -> str:
    hits = [b for b in re.findall(r"^```bash\n(.*?)^```", page, re.M | re.S) if "${OUT:?set OUT" in b]
    if len(hits) != 1:
        raise RuntimeError(f"{len(hits)} restore blocks on the page")
    return hits[0].replace("docker logs -f cashpilot-ui\n", "")


def programs(session: int) -> str:
    """Every program of the terminal, and each one's children: state, what it waits on, its place in the terminal."""
    rows = [line.split(None, 8) for line in subprocess.run(["ps", "-eo", "pid,ppid,sid,pgid,tpgid,stat,wchan:22,etimes,args"], text=True, capture_output=True).stdout.splitlines()[1:]]
    ours = {r[0] for r in rows if r[2] == str(session)}
    for _ in range(5):
        ours |= {r[0] for r in rows if r[1] in ours}
    return "\n".join("    " + " ".join(r)[:200] for r in rows if r[0] in ours)


def services() -> str:
    text = ", ".join(f"{name} {(inspect(name) or {'State': {'Status': 'missing'}})['State']['Status']}" for name in (UI, WORKER))
    left = subprocess.run(["docker", "run", "--rm", "--volumes-from", UI, ALPINE, "sh", "-c", "ls -d /data/.restore.lock 2>/dev/null"], text=True, capture_output=True).stdout.strip()
    kept = subprocess.run(["docker", "run", "--rm", "--volumes-from", WORKER, ALPINE, "sh", "-c", "ls -d /data/.restore-previous 2>/dev/null"], text=True, capture_output=True).stdout.strip()
    return f"{text}; restore lock {'left' if left else 'free'}; old worker data {'set aside' if kept else 'in place'}"


def tidy(stack: Stack) -> None:
    docker("rm", "-f", "cashpilot-restore-copy", check=False)
    for name, path in ((UI, "/data/.restore.lock"), (WORKER, "/data/.restore-previous /data/.restore-incoming")):
        docker("run", "--rm", "--volumes-from", name, "--user", "0", ALPINE, "sh", "-c", f"rm -rf {path}", check=False)
    stack.compose("up", "-d")
    stack.wait_healthy()


def press(home: Path, work: Path, block: str, delay: float, limit: int, env: dict[str, str]) -> tuple[bool, str]:
    """One press, `delay` seconds after the first `docker compose stop` was called. True if the prompt came back soon."""
    calls = home / "calls"
    calls.write_text("")
    (work / "block.sh").write_text(block)
    term = Terminal("bash", "--norc", "--noprofile", "-i", cwd=str(work), env={**env, "HOME": str(home), "PS1": "ready> ", "PATH": f"{home / 'bin'}:{os.environ['PATH']}"})
    try:
        term.expect("ready> ", 10)
        term.type(". ./block.sh; echo CODE=$? BLOCK''END\r")
        end = time.monotonic() + 40
        while "compose-stop" not in calls.read_text() and time.monotonic() < end:
            time.sleep(0.002)
        time.sleep(delay)
        began = time.monotonic()
        term.type("\x03")
        try:
            term.expect(ENDED, SOON)
            return True, f"prompt after {time.monotonic() - began:.1f} s"
        except TimeoutError:
            pass
        out = [f"NO PROMPT after {SOON} s; calls: {' '.join(calls.read_text().split())}; {services()}", programs(term.proc.pid)]
        try:
            term.expect(ENDED, limit - SOON)
            out.append(f"it ended by itself after {time.monotonic() - began:.0f} s")
            return False, "\n".join(out)
        except TimeoutError:
            out.append(f"still no prompt after {limit} s:\n" + programs(term.proc.pid))
        again = time.monotonic()
        term.type("\x03")
        try:
            term.expect(ENDED, SECOND)
            out.append(f"a second press ended it after {time.monotonic() - again:.1f} s; {services()}")
            return False, "\n".join(out)
        except TimeoutError:
            out.append(f"a second press did not end it in {SECOND} s; {services()}")
        # Go programs print what each of their threads waits on when they get this signal.
        for line in programs(term.proc.pid).splitlines():
            if "docker-compose" in line and "bash" not in line:
                os.kill(int(line.split()[0]), signal.SIGCONT)
                before = len(term.read(0.5))
                os.kill(int(line.split()[0]), signal.SIGQUIT)
                term.read(3)
                out.append("where Compose waited:\n" + "\n".join("    " + x[:160] for x in term.text[before:].splitlines()[:45]))
                break
        return False, "\n".join(out)
    finally:
        for line in programs(term.proc.pid).splitlines():
            try:
                os.kill(int(line.split()[0]), signal.SIGKILL)
            except ProcessLookupError:
                pass


def body(run: Run) -> None:
    run.begin([
        f"on a {OLD} install: the restore block of the {OLD} page, one press at {len(DELAYS)} moments of its `docker compose stop`",
        f"on a {NEW} install: the same for two plain `docker compose stop` lines and for the restore block of the page under test",
        f"each with Compose {' and '.join(COMPOSE)}; if no prompt comes back: which program waits, whether it ends in {LONG} s, whether a second press ends it",
    ])
    guard(run, fixed_names=True)
    folder = Path(os.environ.get("STAGE_A_ASSETS", HERE / "assets"))
    new_block = restore_block((folder / "new" / "backup-restore.md").read_text())
    old_block = restore_block(fetch(f"https://raw.githubusercontent.com/GeiserX/CashPilot/v{OLD}/docs/backup-restore.md").decode())
    homes = {}
    for version, digests in COMPOSE.items():
        home = run.dir / f"home-{version}"
        plugins = home / ".docker" / "cli-plugins"
        plugins.mkdir(parents=True)
        data = fetch(f"https://github.com/docker/compose/releases/download/{version}/docker-compose-linux-{platform.machine()}")
        if hashlib.sha256(data).hexdigest() != digests[platform.machine()]:
            raise RuntimeError(f"Compose {version}: wrong digest")
        (plugins / "docker-compose").write_bytes(data)
        (plugins / "docker-compose").chmod(0o755)
        (home / "bin").mkdir()
        (home / "bin" / "docker").write_text(f'#!/bin/sh\n[ "$1" = compose ] && w="compose-$2" || w="$1"\necho "$w" >> {home / "calls"}\nexec {shutil.which("docker")} "$@"\n')
        (home / "bin" / "docker").chmod(0o755)
        got = subprocess.run(["docker", "compose", "version", "--short"], env={**os.environ, "HOME": str(home)}, text=True, capture_output=True).stdout.strip()
        run.check(f"Compose {version} is the one in use", got.lstrip("v") == version.lstrip("v"), got)
        homes[version] = home
    run.note("Docker " + docker("version", "--format", "client {{.Client.Version}}, server {{.Server.Version}}"))

    broken = run.args.broken == "never-ends"
    seen: set[str] = set()
    for release in (NEW,) if broken else (OLD, NEW):
        stack = Stack(run, release, folder=run.dir / f"install-{release}")
        stack.up()
        stack.wait_healthy()
        stack.register_owner()
        stack.worker()
        saved, worker_saved = run.dir / f"saved-{release}", run.dir / f"saved-worker-{release}"
        saved.mkdir()
        stack.compose("stop")
        docker("cp", f"{UI}:/data/.", str(saved))
        docker("cp", f"{WORKER}:/data/.", str(worker_saved))
        stack.compose("up", "-d")
        stack.wait_healthy()
        env = {"COMPOSE_PROJECT_NAME": stack.project, "OUT": str(saved), "WORKER_OUT": str(worker_saved)}
        blocks = {"restore block": old_block} if release == OLD else {"plain stop": PLAIN, "restore block": new_block}
        if broken:
            blocks = {"plain stop": "( trap '' INT; docker compose stop cashpilot-worker; sleep 60 )\n"}
        for version in ("v5.1.3",) if broken else COMPOSE:
            for kind, block in blocks.items():
                name = f"{release}, Compose {version}, {kind}"
                good = 0
                for delay in DELAYS[:1] if broken else DELAYS:
                    if time.monotonic() > END:
                        run.not_tested(f"{name}, press after {delay * 1000:.0f} ms", "no time left")
                        continue
                    fine, text = press(homes[version], stack.dir, block, delay, SOON + 5 if broken else SECOND + SOON if name in seen else LONG, env)
                    good += fine
                    if not fine:
                        seen.add(name)
                    run.note(f"{name}, press after {delay * 1000:.0f} ms: {text}")
                    tidy(stack)
                run.check(f"{name}: every press gives the prompt back", good == (1 if broken else len(DELAYS)), f"{good} of {1 if broken else len(DELAYS)}")
        stack.remove()


if __name__ == "__main__":
    run.main(body)
