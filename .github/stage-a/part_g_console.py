#!/usr/bin/env python3
"""Part G: the owner's console commands in the container: users and backup, started as root."""

from __future__ import annotations

import os
import re
import subprocess
import time
from pathlib import Path

from stagea import HERE, NEW, OLD, Http, Run, close_stack, docker, hide, inspect, open_stack, secret, sh, wait_for
from terminal import Terminal

UI = "cashpilot-ui"
run = Run("g", __doc__, {"root-file": "users: every file keeps the database owner", "plain-prompt": "hidden prompt: the typed text is not shown"})


def users(*args: str) -> str:
    return docker("exec", UI, "python", "-m", "app.users", *args)


def owners() -> tuple[str, dict[str, str]]:
    """The owner of the database, and every file in /data that belongs to somebody else."""
    lines = docker("exec", UI, "find", "/data", "-type", "f", "-printf", "%U:%G %m %P\n").splitlines()
    files = {line.split(" ", 2)[2]: line.split(" ", 2)[0] for line in lines}
    return files["cashpilot.db"], {f: o for f, o in files.items() if o != files["cashpilot.db"]}


def decrypt_from_page(run: Run, bundle: Path, phrase: str) -> None:
    """The container command of docs/backup.md, word for word, with the image of each release."""
    page = (Path(os.environ.get("STAGE_A_ASSETS", HERE / "assets")) / "new" / "backup.md").read_text()
    hits = [b for b in re.findall(r"^```bash\n(.*?)^```", page, re.M | re.S) if b.startswith("docker run") and "app.state_backup" in b]
    if len(hits) != 1:
        raise RuntimeError(f"{len(hits)} decrypt commands for a container on the page")
    for version in (OLD, NEW):
        work = run.dir / f"decrypt-{version}"
        work.mkdir()
        (work / "test.cpbackup").write_bytes(bundle.read_bytes())
        term = Terminal("bash", "-c", hits[0].replace("<version>", version).replace("<file>", "test"), cwd=str(work))
        term.expect("(?i)passphrase[^\\n]*: ?", 60)
        term.type(phrase + "\r")
        code = term.finish(60)
        out = work / "restored"
        modes = {p.name: f"{p.stat().st_mode & 0o777:o}" for p in (out, *sorted(out.glob("*")))} if out.exists() else {}
        run.check(f"decrypt command of the page, {version}: folder 700 and files 600", code == 0 and len(modes) > 1 and modes.pop("restored") == "700" and set(modes.values()) == {"600"}, f"exit code {code}, {modes or term.text[-200:]}")


def body(run: Run) -> None:
    run.begin([
        f"install {NEW}; list, reset-password, rename and rotate-session-key through docker exec, as root",
        "after each group: every file in /data belongs to the owner of the database, and the running server can write",
        "the same with the server stopped, through a second container",
        "open an encrypted backup made by 3.x: the passphrase is typed at a hidden prompt; then again with Ctrl+C",
    ])
    stack = open_stack(run)
    admin = stack.admin
    amounts = iter(range(1, 50))

    def write() -> None:
        before = admin.ok("GET", "/api/earnings/payouts")
        stack.admin.ok("POST", "/api/earnings/payouts", {"platform": "honeygain", "amount": next(amounts), "currency": "USD", "method": "test"})
        after = admin.ok("GET", "/api/earnings/payouts")
        if len(str(after)) <= len(str(before)):
            raise RuntimeError("the new payout is not in the list")

    run.attempt("the server can write before", write)
    who = docker("exec", UI, "id", "-u")
    run.check("docker exec is root here", who == "0", f"uid {who}")
    owner, others = owners()
    run.check("the database does not belong to root", not owner.startswith("0:") and not others, f"{owner}, others: {others}")

    # --- users
    run.check("users list shows the owner", stack.user in users("list"))
    native = docker("exec", UI, "cashpilot", "users", "list")
    run.check("`cashpilot users list` says the same as `python -m app.users list`", native == users("list"))
    away = docker("run", "--rm", "--volumes-from", UI, "--entrypoint", "cashpilot", (inspect(UI) or {})["Config"]["Image"], "users", "list")
    run.check("and in a container of its own", stack.user in away)
    old_password = stack.password
    out = users("reset-password", stack.user)
    words = [w.strip(".,'\"") for w in out.split()]
    hide(*(w for w in words if len(w) >= 10))

    def with_new_password() -> str:
        for word in sorted(set(words), key=len, reverse=True)[:12]:
            stack.password = word
            try:
                stack.login()
                return ""
            except RuntimeError:
                continue
        raise RuntimeError("no word of the output signs in")

    run.attempt("reset-password: the printed password signs in", with_new_password)
    new_password, stack.password = stack.password, old_password
    status, _ = Http(stack.http.base).call("POST", "/login", form={"username": stack.user, "password": old_password})
    run.check("reset-password: the old password does not", status == 401, f"HTTP {status}")
    stack.password = new_password
    old_name, stack.user = stack.user, secret("renamed-", 6)
    docker("exec", UI, "cashpilot", "users", "rename", old_name, stack.user)
    run.attempt("rename: the new name signs in", stack.login)
    run.attempt("the server can write after reset and rename", write)
    key_before = docker("exec", UI, "sh", "-c", "sha256sum < /data/.secret_key")
    users("rotate-session-key")
    run.check("rotate-session-key writes a new key", docker("exec", UI, "sh", "-c", "sha256sum < /data/.secret_key") != key_before)
    mode = docker("exec", UI, "stat", "-c", "%a", "/data/.secret_key")
    run.check("the new key is private", mode == "600", mode)
    if run.args.broken == "root-file":
        docker("exec", UI, "chown", "0:0", "/data/.secret_key")
    owner_now, others = owners()
    run.check("users: every file keeps the database owner", owner_now == owner and not others, f"{owner_now}, others: {others}")
    if run.args.broken == "root-file":
        return
    cookies = list(stack.http.jar)
    docker("restart", UI)
    run.attempt("the server starts with the new key", stack.wait_healthy)
    stack.http.jar.clear()
    for c in cookies:
        stack.http.jar.set_cookie(c)
    status, _ = stack.http.call("GET", "/api/users")
    run.check("a login from before the rotation is out", status in (302, 303, 401, 403), f"HTTP {status}")
    run.attempt("signing in again works", stack.login)
    run.attempt("the server can write after the rotation", write)

    # --- the same with the server stopped: the command itself opens and closes the database
    image = (inspect(UI) or {})["Config"]["Image"]
    offline = lambda *a: docker("run", "--rm", "--volumes-from", UI, "--entrypoint", "python", image, "-m", "app.users", *a)  # noqa: E731
    docker("stop", UI)
    run.attempt("server stopped: list", lambda: None if stack.user in offline("list") else 1 / 0)
    old_name, stack.user = stack.user, secret("again-", 6)
    run.attempt("server stopped: rename", lambda: offline("rename", old_name, stack.user) and None)
    docker("start", UI)
    run.attempt("the server starts after it", stack.wait_healthy)
    owner_now, others = owners()
    run.check("server stopped: every file keeps the database owner", owner_now == owner and not others, f"{owner_now}, others: {others}")
    run.attempt("the renamed owner signs in", stack.login)
    run.attempt("the server can write after it", write)

    # --- the hidden prompt, with a bundle that 3.x made
    phrase = secret("phrase-", 12)
    make = """import io, sys, tarfile
from app import state_backup as s
buf = io.BytesIO()
with tarfile.open(fileobj=buf, mode="w") as tar:
    info = tarfile.TarInfo("node/key.txt")
    info.size = 5
    tar.addfile(info, io.BytesIO(b"hello"))
sys.stdout.buffer.write(s.seal(buf.getvalue(), passphrase=sys.stdin.readline().strip()))"""
    path = run.dir / "test.cpbackup"
    res = subprocess.run(["docker", "run", "--rm", "-i", "--network", "none", "--entrypoint", "python", f"drumsergio/cashpilot:{OLD}", "-c", make], input=phrase.encode() + b"\n", capture_output=True, timeout=120)
    if res.returncode:
        raise RuntimeError("3.x could not make the bundle: " + res.stderr.decode()[-300:])
    path.write_bytes(res.stdout)
    sh("sh", "-c", f"docker exec -i {UI} sh -c 'cat > /dev/shm/test.cpbackup' < {path}")
    if not run.args.broken:
        decrypt_from_page(run, path, phrase)
    tool = "cashpilot backup decrypt /dev/shm/test.cpbackup --out /dev/shm/out"
    if run.args.broken == "plain-prompt":
        tool = "read -p Passphrase: x"
    # The shell survives Ctrl+C, so it can say how the program left the terminal in the container.
    inside = f"trap : INT; bash -c '{tool}'; echo EXIT=$?; stty -a; echo DONE"

    term = Terminal("docker", "exec", "-it", UI, "sh", "-c", inside)
    term.expect("Passphrase: ?", 20)
    term.type(phrase + "\r")
    term.expect("DONE", 20)
    term.finish(10)
    run.check("hidden prompt: the typed text is not shown", phrase not in term.text and "Passphrase" in term.text)
    run.check("hidden prompt: echo is on again after an answer", re.search(r"(?<!-)\becho\b", term.text), "")
    if run.args.broken:
        return
    got = docker("exec", UI, "sh", "-c", "tar -xOf /dev/shm/out/node.tar node/key.txt", check=False)
    run.check("the passphrase opens the backup that 3.x made", got == "hello" and "EXIT=0" in term.text, term.text.split("EXIT=")[0].strip()[-160:] if got != "hello" else "")
    docker("exec", UI, "rm", "-rf", "/dev/shm/out")

    term = Terminal("docker", "exec", "-it", UI, "sh", "-c", inside)
    term.expect("Passphrase: ?", 20)
    term.type(phrase[:9])
    time.sleep(0.3)
    term.type("\x03")
    term.expect("DONE", 20)
    term.finish(10)
    run.check("Ctrl+C at the prompt: nothing typed is shown", phrase[:9] not in term.text)
    run.check("Ctrl+C at the prompt: the command ends as interrupted", "EXIT=130" in term.text, "".join(re.findall(r"EXIT=\d+", term.text)))
    run.check("Ctrl+C at the prompt: echo is on again in the container", re.search(r"(?<!-)\becho\b", term.text), "")
    term = Terminal("sh", "-c", f"trap : INT; docker exec -it {UI} {tool}; echo EXIT=$?; stty -a; echo DONE")
    term.expect("Passphrase: ?", 20)
    term.type("\x03")
    term.expect("DONE", 20)
    term.finish(10)
    state = term.text.split("EXIT=")[-1]
    run.check("Ctrl+C at the prompt: your own terminal is as before", all(re.search(rf"(?<!-)\b{w}\b", state) for w in ("echo", "icanon", "isig")) and not state.startswith("0"), f"exit {state.split()[0]}")
    left = docker("exec", UI, "sh", "-c", "ls -A /dev/shm/out 2>/dev/null | wc -l")
    run.check("Ctrl+C at the prompt: nothing was written", left == "0", f"{left} files")
    keys = docker("exec", UI, "python", "-m", "app.state_backup", "keygen")
    hide(*keys.split())
    run.check("keygen prints a pair", len(re.findall(r"\b[0-9a-f]{64}\b", keys)) == 2)
    run.attempt("the server can write at the end", write)
    owner_now, others = owners()
    run.check("at the end: every file keeps the database owner", owner_now == owner and not others, f"{owner_now}, others: {others}")
    wait_for("worker online", stack.worker, 150)
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)
