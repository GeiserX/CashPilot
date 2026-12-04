"""The backup block in docs/backup-restore.md must leave every file private.

``cashpilot.db`` holds the encrypted credentials, the password hashes and the
earnings, and ``.fernet_key`` decrypts the credentials. The block used to
``chmod 600`` only the keys, so with the usual umask 022 the database came out
644 and the directory 755. This runs the block as written, with a stand-in for
``docker`` that writes world-readable files, and checks the result.
"""

from __future__ import annotations

import os
import re
import shutil
import signal
import stat
import subprocess
import time
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
PAGE = ROOT / "docs" / "backup-restore.md"

FAKE_DOCKER = """
docker() {
  if [ "$1" = exec ]; then
    case "$*" in *"/data/.identity_key"*) echo yes;; *) printf 'db';; esac
  else printf 'key' > "$3"; chmod 644 "$3"; fi
}
"""


def _backup_block() -> str:
    text = PAGE.read_text(encoding="utf-8")
    backup = text[text.index("## Backup") :]
    return re.search(r"```bash\n(.*?)```", backup, re.S).group(1)


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_the_backup_block_leaves_the_set_private(tmp_path):
    block = _backup_block()
    assert 'OUT="cashpilot-backup-' in block, "found the wrong block"
    script = "umask 022\n" + FAKE_DOCKER + block + '\necho "umask=$(umask)"\n'
    result = subprocess.run(["bash", "-c", script], cwd=tmp_path, capture_output=True, text=True, check=False)
    assert result.returncode == 0, result.stderr
    assert "umask=0022" in result.stdout, "the block changed the caller's umask"
    (out,) = [p for p in tmp_path.iterdir() if p.name.startswith("cashpilot-backup-")]
    assert stat.S_IMODE(out.stat().st_mode) == 0o700
    files = sorted(os.listdir(out))
    assert files == [".fernet_key", ".identity_key", ".secret_key", "cashpilot.db"]
    for name in files:
        mode = stat.S_IMODE((out / name).stat().st_mode)
        assert mode == 0o600, f"{name} is {oct(mode)}"


def _run_block(tmp_path: Path, fake_docker: str) -> subprocess.CompletedProcess:
    script = "umask 022\n" + fake_docker + _backup_block()
    return subprocess.run(["bash", "-c", script], cwd=tmp_path, capture_output=True, text=True, check=False)


def _last_backup(tmp_path: Path) -> Path:
    out = tmp_path / f"cashpilot-backup-{time.strftime('%Y%m%d')}"
    out.mkdir()
    (out / ".identity_key").write_text("the only good copy")
    return out


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_a_fleet_key_that_is_there_but_cannot_be_copied_keeps_the_last_backup(tmp_path):
    """A failed copy is not "the fleet port is off": the backup stops and the old one stays."""
    fake = """
docker() {
  if [ "$1" = exec ]; then
    case "$*" in *"/data/.identity_key"*) echo yes; return 0;; esac
    printf 'db'
  else
    case "$2" in *identity_key) echo "copy failed" >&2; return 1;; esac
    printf 'key' > "$3"
  fi
}
"""
    old = _last_backup(tmp_path)
    result = _run_block(tmp_path, fake)
    assert result.returncode != 0, result.stdout
    assert "fleet port" not in result.stdout
    assert (old / ".identity_key").read_text() == "the only good copy"


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_a_ui_that_never_had_a_fleet_key_still_backs_up(tmp_path):
    fake = """
docker() {
  if [ "$1" = exec ]; then
    case "$*" in *"/data/.identity_key"*) echo no; return 0;; esac
    printf 'db'
  else
    case "$2" in *identity_key) echo "must not be copied" >&2; return 1;; esac
    printf 'key' > "$3"
  fi
}
"""
    result = _run_block(tmp_path, fake)
    assert result.returncode == 0, result.stderr
    assert "no .identity_key" in result.stdout
    (out,) = [p for p in tmp_path.iterdir() if p.name.startswith("cashpilot-backup-")]
    assert sorted(os.listdir(out)) == [".fernet_key", ".secret_key", "cashpilot.db"]


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize(
    ("code", "said"),
    [
        (125, "Error response from daemon: container is not running"),
        (126, "OCI runtime exec failed: permission denied"),
        (0, "maybe"),
    ],
)
def test_a_fleet_key_check_that_fails_keeps_the_last_backup(tmp_path, code, said):
    """docker exec exits 125 or 126 when it could not run the check at all.

    That is not "no key": a backup without the key would replace the one that has it.
    """
    fake = f"""
docker() {{
  if [ "$1" = exec ]; then
    case "$*" in *"/data/.identity_key"*) echo "{said}" >&{2 if code else 1}; return {code};; esac
    printf 'db'
  else
    printf 'key' > "$3"
  fi
}}
"""
    old = _last_backup(tmp_path)
    result = _run_block(tmp_path, fake)
    assert result.returncode != 0, result.stdout
    assert "no .identity_key" not in result.stdout
    assert sorted(os.listdir(old)) == [".identity_key"]
    assert (old / ".identity_key").read_text() == "the only good copy"


# ---------------------------------------------------------------------------
# The restore block
# ---------------------------------------------------------------------------

#: A stand-in for docker on PATH. ``docker run ... sh -c SCRIPT`` runs SCRIPT
#: here with /data and /backup pointed at the test's folders; ``stat`` and
#: ``chown`` are stubbed because the container's GNU stat and root chown are not.
#: With PAUSE_AFTER set, the script stops after it copies that file from the
#: backup, writes $PAUSE_DIR/reached, and goes on once $PAUSE_DIR/go exists.
#: PAUSE_AT=after-stop or before-up stops the same way around those compose
#: steps, FAIL_AT=stop or up makes that step fail, and every compose step is
#: written to $CALLS, with "rm <name>" for each ``docker rm`` and
#: "release-lock" for the run that lets the lock go.
#: With FAKE_STATE set, the copy (the run that mounts the backup) runs as a
#: child of this client, the way the container outlives a killed ``docker
#: run``: the client's pid goes to $FAKE_STATE/client.pid and the copy's to
#: $FAKE_STATE/container-<its --name, or copy>.pid, which ``docker rm -f``
#: kills. A lock released while the copy runs adds "copy-running-at-release".
#: ``docker ps`` lists the copies still running; with FAIL_RM set, ``docker
#: rm`` fails and leaves the copy running.
FAKE_DOCKER_BIN = r"""#!/usr/bin/env bash
pause() { : > "$PAUSE_DIR/reached"; while [ ! -e "$PAUSE_DIR/go" ]; do sleep 0.05; done; }
log() { if [ -n "$CALLS" ]; then echo "$1" >> "$CALLS"; fi; }
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }
case "$1" in
  inspect) echo cashpilot-image; exit 0;;
  run)
    script="${@: -1}"
    case "$script" in *"rmdir /data/.restore.lock"*)
      log release-lock
      for f in "$FAKE_STATE"/container-*.pid; do
        if [ -n "$FAKE_STATE" ] && alive "$f"; then log copy-running-at-release; fi
      done;;
    esac
    script="${script//\/backup/$FAKE_BACKUP}"
    script="${script//\/data/$FAKE_DATA}"
    hook=
    if [ -n "$PAUSE_AFTER" ]; then
      hook='cp() { command cp "$@" || return; case "$1" in */"$PAUSE_AFTER")
        : > "$PAUSE_DIR/reached"; while [ ! -e "$PAUSE_DIR/go" ]; do sleep 0.05; done;; esac; }'
    fi
    name=copy
    prev=
    for arg in "$@"; do if [ "$prev" = --name ]; then name="$arg"; fi; prev="$arg"; done
    case "$*" in *":/backup:ro"*)
      if [ -n "$FAKE_STATE" ]; then
        echo "$$" > "$FAKE_STATE/client.pid"
        sh -c "stat() { echo 0:0; }; chown() { :; }; $hook
$script" &
        echo "$!" > "$FAKE_STATE/container-$name.pid"
        wait "$!"
        exit "$?"
      fi;;
    esac
    exec sh -c "stat() { echo 0:0; }; chown() { :; }; $hook
$script";;
  rm)
    name="${@: -1}"
    log "rm $name"
    f="$FAKE_STATE/container-$name.pid"
    if [ -n "$FAIL_RM" ]; then echo "Error response from daemon: cannot remove container $name" >&2; exit 1; fi
    if [ -n "$FAKE_STATE" ] && alive "$f"; then
      pid="$(cat "$f")"
      pkill -9 -P "$pid"
      kill -9 "$pid"
      while kill -0 "$pid" 2>/dev/null; do sleep 0.05; done
      exit 0
    fi
    echo "Error response from daemon: No such container: $name" >&2
    exit 1;;
  ps)
    log "ps $*"
    for f in "$FAKE_STATE"/container-*.pid; do
      if [ -n "$FAKE_STATE" ] && alive "$f"; then name="${f##*/container-}"; echo "id-${name%.pid}"; fi
    done
    exit 0;;
  compose)
    if [ -n "$CALLS" ]; then echo "$2" >> "$CALLS"; fi
    if [ "$PAUSE_AT" = "before-$2" ]; then pause; fi
    if [ "$FAIL_AT" = "$2" ]; then echo "compose $2 failed" >&2; exit 1; fi
    if [ "$2" = up ]; then echo "compose up ran"; fi
    if [ "$PAUSE_AT" = "after-$2" ]; then pause; fi
    exit 0;;
  *) exit 0;;
esac
"""


def _restore_block() -> str:
    text = PAGE.read_text(encoding="utf-8")
    restore = text[text.index("## Restore") :]
    block = next(b for b in re.findall(r"```bash\n(.*?)```", restore, re.S) if ".identity_key.restore" in b)
    return block


def _restore_env(tmp_path: Path, backup: Path, data: Path, **extra: str) -> dict[str, str]:
    for p in (backup, data):
        assert "/data" not in str(p) and "/backup" not in str(p), "the stand-in rewrites those paths"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    fake = bin_dir / "docker"
    fake.write_text(FAKE_DOCKER_BIN)
    fake.chmod(0o755)
    return {
        **os.environ,
        "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        "OUT": str(backup),
        "FAKE_BACKUP": str(backup),
        "FAKE_DATA": str(data),
        **extra,
    }


def _run_restore(tmp_path: Path, backup: Path, data: Path, **extra: str) -> subprocess.CompletedProcess:
    env = _restore_env(tmp_path, backup, data, **extra)
    return subprocess.run(
        ["bash", "-c", _restore_block()], cwd=tmp_path, env=env, capture_output=True, text=True, check=False
    )


def _backup_without_fleet_key(tmp_path: Path) -> Path:
    backup = tmp_path / "bk"
    backup.mkdir()
    (backup / "cashpilot.db").write_text("restored db")
    (backup / ".fernet_key").write_text("restored fernet")
    return backup


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_the_restore_puts_the_backups_fleet_key_in_place(tmp_path):
    """The control for the case below: a fleet key in the backup is restored."""
    backup = _backup_without_fleet_key(tmp_path)
    (backup / ".identity_key").write_text("backup fleet key")
    data = tmp_path / "vol"
    data.mkdir()
    (data / ".identity_key").write_text("current fleet key")
    result = _run_restore(tmp_path, backup, data)
    assert "compose up ran" in result.stdout, result.stderr
    assert (data / "cashpilot.db").read_text() == "restored db"
    assert (data / ".identity_key").read_text() == "backup fleet key"
    assert not list(data.glob("*.restore"))


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_a_stale_staged_fleet_key_is_never_put_in_place(tmp_path):
    """A restore that was cut off can leave /data/.identity_key.restore behind.

    A later restore from a backup without a fleet key must not promote it: the
    UI would come up with a key from another backup.
    """
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / ".identity_key").write_text("current fleet key")
    (data / ".identity_key.restore").write_text("stale fleet key")
    (data / ".secret_key.restore").write_text("stale session key")
    result = _run_restore(tmp_path, backup, data)
    assert "compose up ran" in result.stdout, result.stderr
    assert (data / "cashpilot.db").read_text() == "restored db"
    assert (data / ".identity_key").read_text() == "current fleet key", "a stale staged fleet key was put in place"
    assert not (data / ".secret_key").exists(), "a stale staged session key was put in place"
    assert not list(data.glob("*.restore"))


def _wait_for(path: Path, proc: subprocess.Popen | None = None, timeout: float = 15) -> bool:
    """True once ``path`` exists; False if ``proc`` ended first."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.exists():
            return True
        if proc is not None and proc.poll() is not None:
            return False
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {path}")


def _volume(data: Path) -> dict[str, str | None]:
    """Every entry in the volume, with its content (None for a folder)."""
    return {str(p.relative_to(data)): (p.read_text() if p.is_file() else None) for p in sorted(data.rglob("*"))}


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize(
    "first_waits",
    [
        pytest.param({"PAUSE_AT": "after-stop"}, id="ui-stopped-nothing-copied"),
        pytest.param({"PAUSE_AFTER": ".fernet_key"}, id="backup-copied-not-in-place"),
        pytest.param({"PAUSE_AT": "before-up"}, id="files-in-place-ui-not-started"),
    ],
)
def test_a_second_restore_while_one_runs_changes_nothing(tmp_path, first_waits):
    """Two restores at once must not mix their files, from the first one's stop to its up -d.

    Restore A stops at one point between stopping the UI and starting it. B
    runs meanwhile: it must refuse before it stops the UI or touches the
    volume, and leave A's lock alone. A then ends with its own database and key.
    """
    backups = {}
    for run in ("a", "b"):
        backups[run] = tmp_path / f"bk{run}"
        backups[run].mkdir()
        (backups[run] / "cashpilot.db").write_text(f"{run} db")
        (backups[run] / ".fernet_key").write_text(f"{run} key")
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    (data / ".fernet_key").write_text("old key")
    pause = tmp_path / "pause-a"
    pause.mkdir()
    calls_b = tmp_path / "calls-b"
    env_a = _restore_env(tmp_path, backups["a"], data, PAUSE_DIR=str(pause), **first_waits)
    a = subprocess.Popen(
        ["bash", "-c", _restore_block()],
        cwd=tmp_path,
        env=env_a,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        assert _wait_for(pause / "reached", a), a.communicate()
        before = _volume(data)
        b = _run_restore(tmp_path, backups["b"], data, CALLS=str(calls_b))
        assert "Another restore is running" in b.stderr, b.stderr
        b_steps = calls_b.read_text().split() if calls_b.exists() else []
        assert "stop" not in b_steps and "up" not in b_steps, f"the refused restore ran compose {b_steps}"
        assert _volume(data) == before, "the refused restore changed the volume"
        assert (data / ".restore.lock").is_dir(), "the refused restore let go of the first one's lock"
        (pause / "go").touch()
        a_out, a_err = a.communicate(timeout=15)
    finally:
        if a.poll() is None:
            a.kill()
            a.wait()
    restored = ((data / "cashpilot.db").read_text(), (data / ".fernet_key").read_text())
    assert restored == ("a db", "a key"), "the two restores mixed their files"
    # The block ends with `docker logs`, so its exit code says nothing: read what it printed.
    assert "compose up ran" in a_out, a_err
    assert not (data / ".restore.lock").exists(), "the lock outlived the restore"
    assert not [p.name for p in data.iterdir() if "restore" in p.name]


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


@pytest.mark.skipif(shutil.which("bash") is None, reason="the stand-in for docker needs bash")
@pytest.mark.parametrize("shell", ["sh", "bash", "dash", "zsh"])
def test_a_killed_copy_client_cannot_leave_the_copy_running_without_the_lock(tmp_path, shell):
    """Ctrl-C or a closed terminal can kill the attached ``docker run`` and leave its container copying.

    The trap then let the lock go while the copy still ran, and a second
    restore could interleave with it. The trap now removes the copy first.
    """
    if shutil.which(shell) is None:
        pytest.skip(f"needs {shell}")
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    state = tmp_path / "state"
    state.mkdir()
    pause = tmp_path / "pause"
    pause.mkdir()
    calls = tmp_path / "calls"
    env = _restore_env(
        tmp_path,
        backup,
        data,
        PAUSE_DIR=str(pause),
        PAUSE_AFTER=".fernet_key",
        FAKE_STATE=str(state),
        CALLS=str(calls),
    )
    with (tmp_path / "out").open("w") as out:
        # zsh -f: no startup files, which could put the real docker first on PATH.
        argv = [shell, "-f", "-c"] if shell == "zsh" else [shell, "-c"]
        restore = subprocess.Popen([*argv, _restore_block()], cwd=tmp_path, env=env, stdout=out, stderr=out)
    copy = None
    try:
        assert _wait_for(pause / "reached", restore), (tmp_path / "out").read_text()
        (container,) = state.glob("container-*.pid")
        copy = int(container.read_text())
        os.kill(int((state / "client.pid").read_text()), signal.SIGKILL)
        restore.wait(timeout=15)
        steps = calls.read_text().splitlines()
        assert "release-lock" in steps, (steps, (tmp_path / "out").read_text())
        assert "copy-running-at-release" not in steps, f"the lock was let go while the copy ran: {steps}"
        assert "rm cashpilot-restore-copy" in steps, f"the trap never removed the copy: {steps}"
        assert steps.index("rm cashpilot-restore-copy") < steps.index("release-lock"), steps
        assert not _alive(copy), "the copy outlived the restore"
        assert not (data / ".restore.lock").exists(), "the lock outlived the restore"
        assert "up" not in steps
    finally:
        (pause / "go").touch()
        if restore.poll() is None:
            restore.kill()
            restore.wait()
        if copy is not None and _alive(copy):
            os.kill(copy, signal.SIGKILL)


@pytest.mark.skipif(shutil.which("bash") is None, reason="the stand-in for docker needs bash")
@pytest.mark.parametrize("shell", ["sh", "bash", "dash", "zsh"])
def test_a_copy_that_cannot_be_removed_keeps_the_lock(tmp_path, shell):
    """``docker rm -f`` can fail while the copy still runs, for example when the daemon refuses it.

    The trap used to ignore that failure and let the lock go, so a second
    restore could run beside the copy. The lock now stays, and the restore
    says why and fails.
    """
    if shutil.which(shell) is None:
        pytest.skip(f"needs {shell}")
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    state = tmp_path / "state"
    state.mkdir()
    pause = tmp_path / "pause"
    pause.mkdir()
    calls = tmp_path / "calls"
    env = _restore_env(
        tmp_path,
        backup,
        data,
        PAUSE_DIR=str(pause),
        PAUSE_AFTER=".fernet_key",
        FAKE_STATE=str(state),
        CALLS=str(calls),
        FAIL_RM="1",
    )
    with (tmp_path / "out").open("w") as out:
        argv = [shell, "-f", "-c"] if shell == "zsh" else [shell, "-c"]
        restore = subprocess.Popen([*argv, _restore_block()], cwd=tmp_path, env=env, stdout=out, stderr=out)
    copy = None
    try:
        assert _wait_for(pause / "reached", restore), (tmp_path / "out").read_text()
        (container,) = state.glob("container-*.pid")
        copy = int(container.read_text())
        os.kill(int((state / "client.pid").read_text()), signal.SIGKILL)
        restore.wait(timeout=15)
        said = (tmp_path / "out").read_text()
        steps = calls.read_text().splitlines()
        assert "rm cashpilot-restore-copy" in steps, steps
        assert any(step.startswith("ps ") for step in steps), f"the trap never checked for the copy: {steps}"
        assert "release-lock" not in steps, f"the lock was let go while the copy ran: {steps}"
        assert (data / ".restore.lock").is_dir(), "the lock went while the copy still ran"
        assert "Could not remove the copy container cashpilot-restore-copy" in said, said
        assert "up" not in steps and "compose up ran" not in said, steps
        assert _alive(copy), "the stand-in copy ended; nothing was measured"
    finally:
        (pause / "go").touch()
        if restore.poll() is None:
            restore.kill()
            restore.wait()
        if copy is not None and _alive(copy):
            os.kill(copy, signal.SIGKILL)


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_a_failed_restore_releases_its_lock_and_its_copies(tmp_path):
    """The trap removes only this run's folder and the lock, so the next restore can run."""
    backup = _backup_without_fleet_key(tmp_path)
    (backup / ".fernet_key").unlink()
    (backup / ".fernet_key").mkdir()  # passes nothing to cp: the copy fails inside the container
    (backup / ".fernet_key" / "x").write_text("x")
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    result = _run_restore(tmp_path, backup, data)
    assert "compose up ran" not in result.stdout, result.stderr
    assert (data / "cashpilot.db").read_text() == "old db"
    assert sorted(p.name for p in data.iterdir()) == ["cashpilot.db"]


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize("step", ["stop", "up"])
def test_a_restore_whose_compose_step_fails_releases_its_lock(tmp_path, step):
    """The lock is held across the compose steps too, so their failure must let it go."""
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    result = _run_restore(tmp_path, backup, data, FAIL_AT=step)
    assert f"compose {step} failed" in result.stderr, result.stderr
    assert "compose up ran" not in result.stdout
    assert not (data / ".restore.lock").exists(), "a failed restore kept the lock"
    if step == "stop":
        assert sorted(p.name for p in data.iterdir()) == ["cashpilot.db"]
        assert (data / "cashpilot.db").read_text() == "old db"
    again = _run_restore(tmp_path, backup, data)
    assert "compose up ran" in again.stdout, again.stderr


# ---------------------------------------------------------------------------
# Both blocks, pasted into zsh
# ---------------------------------------------------------------------------


def _outer_comment_lines(block: str) -> list[int]:
    """The lines where the pasting shell reads a comment: a ``#`` outside every quote.

    A whole ``#`` line counts, and so does a ``#`` that starts a word after a
    command: after a space, or right after an operator such as ``;`` or
    ``&&``. A ``#`` line inside a quoted ``sh -c`` script belongs to that
    script, which runs in the container, and is not one of them.
    """
    found = []
    quote = None
    for number, line in enumerate(block.splitlines()):
        i = 0
        while i < len(line):
            c = line[i]
            if quote is None:
                if c == "\\":
                    i += 1
                elif c in "'\"":
                    quote = c
                elif c == "#" and (i == 0 or line[i - 1] in " \t;&|()<>"):
                    found.append(number)
                    break
            elif quote == "'":
                if c == "'":
                    quote = None
            elif c == "\\":
                i += 1
            elif c == '"':
                quote = None
            i += 1
    return found


def _bash_blocks() -> list[str]:
    return re.findall(r"```bash\n(.*?)```", PAGE.read_text(encoding="utf-8"), re.S)


def test_the_comment_finder_finds_comments():
    """A finder that finds nothing would pass the test below on any page."""
    block = (
        "# a whole line\necho a  # after a command\nsh -c '\n  # inside the container script\n  true'\necho '#' \"#\"\n"
        "docker compose create;# first install only\ntrue && # after an and\ntrue&&# no space\n"
        "echo a#b ${#x} $#\n"
    )
    assert _outer_comment_lines(block) == [0, 1, 6, 7, 8]


def test_no_block_holds_a_comment_for_the_pasting_shell():
    """zsh, the default shell on macOS, has interactive_comments off.

    Pasted, a comment line is a command named ``#`` that prints "command not
    found"; inside ``( set -e ...)`` it ends the restore. A comment after a
    command becomes its arguments: ``sqlite3 db "PRAGMA ..." # expect: ok``
    runs ``#``, ``expect:`` and ``ok`` as SQL. So the blocks hold none; what
    they would say is in the prose around them.
    """
    blocks = _bash_blocks()
    assert _backup_block() in blocks and _restore_block() in blocks, "found the wrong blocks"
    for block in blocks:
        lines = block.splitlines()
        comments = [lines[n].strip() for n in _outer_comment_lines(block)]
        assert not comments, f"comment for the pasting shell: {comments}"


def _zsh_interactive(script: str, cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess:
    """Run ``script`` the way a paste into a plain interactive zsh runs it."""
    return subprocess.run(
        ["zsh", "-f", "-i"],
        input="setopt no_interactive_comments\n" + script,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )


#: What zsh prints when a pasted line is not a command it can run. An
#: interactive zsh goes on after the error, so the block's own result can
#: still look right.
_ZSH_ERRORS = re.compile(r"command not found|parse error|unmatched|bad (?:pattern|substitution)")


def _zsh_errors(result: subprocess.CompletedProcess) -> list[str]:
    return [line for line in result.stderr.splitlines() if _ZSH_ERRORS.search(line)]


@pytest.mark.skipif(shutil.which("zsh") is None, reason="needs zsh")
def test_the_zsh_error_check_finds_errors(tmp_path):
    """A check that finds nothing would pass the two tests below on any block."""
    for script in ("# a comment\necho after\n", "echo )\necho after\n"):
        result = _zsh_interactive(script, tmp_path, dict(os.environ))
        assert "after" in result.stdout, result.stderr
        assert _zsh_errors(result), f"no error found in {result.stderr!r}"


@pytest.mark.skipif(shutil.which("zsh") is None, reason="needs zsh")
def test_the_restore_block_works_pasted_into_zsh(tmp_path):
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    result = _zsh_interactive(_restore_block(), tmp_path, _restore_env(tmp_path, backup, data))
    assert not _zsh_errors(result), result.stderr
    assert "compose up ran" in result.stdout, result.stderr
    assert (data / "cashpilot.db").read_text() == "restored db"
    assert (data / ".fernet_key").read_text() == "restored fernet"
    assert not (data / ".restore.lock").exists(), "the lock outlived the restore"


@pytest.mark.skipif(shutil.which("zsh") is None, reason="needs zsh")
def test_the_backup_block_works_pasted_into_zsh(tmp_path):
    result = _zsh_interactive(FAKE_DOCKER + _backup_block(), tmp_path, dict(os.environ))
    assert not _zsh_errors(result), result.stderr
    made = [p for p in tmp_path.iterdir() if p.name.startswith("cashpilot-backup-")]
    assert len(made) == 1, result.stderr
    (out,) = made
    assert sorted(os.listdir(out)) == [".fernet_key", ".identity_key", ".secret_key", "cashpilot.db"], result.stderr
    assert (out / "cashpilot.db").read_text() == "db"


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.skipif(hasattr(os, "geteuid") and os.geteuid() == 0, reason="root can write a read-only folder")
def test_a_lock_that_cannot_be_taken_says_why(tmp_path):
    """Only an existing lock means another restore runs. Any other failure is
    named as what it is, with the error, and the restore still stops."""
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    calls = tmp_path / "calls"
    data.chmod(0o555)
    try:
        result = _run_restore(tmp_path, backup, data, CALLS=str(calls))
    finally:
        data.chmod(0o755)
    assert "Another restore is running" not in result.stderr, result.stderr
    assert "Could not take the restore lock" in result.stderr, result.stderr
    assert "ermission denied" in result.stderr, result.stderr
    steps = calls.read_text().split() if calls.exists() else []
    assert "stop" not in steps and "up" not in steps, f"the restore went on: {steps}"
    assert (data / "cashpilot.db").read_text() == "old db"
