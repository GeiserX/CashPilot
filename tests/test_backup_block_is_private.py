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
  case "$1" in
    inspect) echo ui ;;
    run|stop|start) return 0 ;;
    cp)
      case "$2" in
        *cashpilot.db) printf 'db' > "$3"; chmod 644 "$3" ;;
        *cashpilot.db-wal)
          echo "Error response from daemon: Could not find the file /data/cashpilot.db-wal in container cashpilot-ui" >&2
          return 1 ;;
        *) printf 'key' > "$3"; chmod 644 "$3" ;;
      esac
      ;;
    *) return 99 ;;
  esac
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
  case "$1" in
    inspect) echo ui ;;
    run|stop|start) return 0 ;;
    cp)
      case "$2" in
        *cashpilot.db) printf 'db' > "$3" ;;
        *cashpilot.db-wal)
          echo "Error response from daemon: Could not find the file /data/cashpilot.db-wal in container cashpilot-ui" >&2
          return 1 ;;
        *identity_key) echo "copy failed" >&2; return 1 ;;
        *) printf 'key' > "$3" ;;
      esac
      ;;
    *) return 99 ;;
  esac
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
  case "$1" in
    inspect) echo ui ;;
    run|stop|start) return 0 ;;
    cp)
      case "$2" in
        *cashpilot.db) printf 'db' > "$3" ;;
        *cashpilot.db-wal)
          echo "Error response from daemon: Could not find the file /data/cashpilot.db-wal in container cashpilot-ui" >&2
          return 1 ;;
        *identity_key)
          echo "Error response from daemon: Could not find the file /data/.identity_key in container cashpilot-ui" >&2
          return 1 ;;
        *) printf 'key' > "$3" ;;
      esac
      ;;
    *) return 99 ;;
  esac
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
        (1, "Error response from daemon: container is not running"),
        (1, "permission denied"),
        (
            1,
            "failed to connect to the docker API at unix:///var/run/docker.sock: dial unix /var/run/docker.sock: connect: no such file or directory",
        ),
    ],
)
def test_a_fleet_key_check_that_fails_keeps_the_last_backup(tmp_path, code, said):
    """Any docker cp error other than Docker's missing-file message stops the backup.

    That is not "no key": a backup without the key would replace the one that has it.
    """
    fake = f"""
docker() {{
  case "$1" in
    inspect) echo ui ;;
    run|stop|start) return 0 ;;
    cp)
      case "$2" in
        *cashpilot.db) printf 'db' > "$3" ;;
        *cashpilot.db-wal)
          echo "Error response from daemon: Could not find the file /data/cashpilot.db-wal in container cashpilot-ui" >&2
          return 1 ;;
        *identity_key) echo "{said}" >&2; return {code} ;;
        *) printf 'key' > "$3" ;;
      esac
      ;;
    *) return 99 ;;
  esac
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
#: PAUSE_AT=after-stop or before-up stops the same way around the UI's stop and
#: the last ``up``, FAIL_AT=stop or up makes that step fail, and every compose
#: step and ``docker stop`` is written to $CALLS, with "rm <name>" for each ``docker rm`` and
#: "release-lock" for the run that lets the lock go.
#: With FAKE_STATE set, the copy (the run that mounts the backup) runs as a
#: child of this client, the way the container outlives a killed ``docker
#: run``: the client's pid goes to $FAKE_STATE/client.pid and the copy's to
#: $FAKE_STATE/container-<its --name, or copy>.pid, which ``docker rm -f``
#: kills. A lock released while the copy runs adds "copy-running-at-release".
#: ``docker ps`` lists the copies still running; with FAIL_RM set, ``docker
#: rm`` fails and leaves the copy running.
#: $FAKE_STATE/leftover-<name> is a container that was created and never
#: started: ``docker run --name`` refuses its name, ``docker ps`` lists it and
#: ``docker rm -f`` removes it.
#: A ``docker run`` on the worker's volumes reads $FAKE_WORKER_BACKUP for
#: /saved and writes $FAKE_WORKER_DATA for its volume at /data (also in its
#: ``-e DATA=`` folder), logs "worker-copy", and runs $WORKER_HOOK first, so a
#: test can wrap ``cp`` or ``mv`` there. With FAKE_STATE set it runs as a child
#: like the UI's copy does. ``docker inspect`` of the worker's environment
#: prints $FAKE_WORKER_ENV, and of its mounts $FAKE_WORKER_MOUNTS (default
#: /data). ``docker ps --filter name=^<name>$`` lists only that copy.
#: ``compose up``
#: logs "up-saw-worker-id <id>": the identity in place when it ran, in
#: $FAKE_WORKER_DATA/$FAKE_WORKER_READS (the folder the worker reads).
#: ``docker cp SRC cashpilot-worker:/data/...`` copies into $FAKE_WORKER_DATA
#: and logs "cp-into-worker"; ``docker stop`` and ``docker start`` log
#: "docker stop <name>" and "docker start <name>".
FAKE_DOCKER_BIN = r"""#!/usr/bin/env bash
pause() { : > "$PAUSE_DIR/reached"; while [ ! -e "$PAUSE_DIR/go" ]; do sleep 0.05; done; }
log() { if [ -n "$CALLS" ]; then echo "$1" >> "$CALLS"; fi; }
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }
case "$1" in
  inspect)
    case "$*" in
      *Config.Env*) echo PATH=/usr/bin; if [ -n "$FAKE_WORKER_ENV" ]; then printf '%s\n' "$FAKE_WORKER_ENV"; fi;;
      *Mounts*) printf '%s\n' "${FAKE_WORKER_MOUNTS-/data}";;
      *) echo cashpilot-image;;
    esac
    exit 0;;
  run)
    script="${@: -1}"
    name=copy
    prev=
    for arg in "$@"; do
      if [ "$prev" = --name ]; then name="$arg"; fi
      if [ "$prev" = -e ]; then case "$arg" in LOCK_ID=*) export "$arg";; esac; fi
      if [ "$prev" = -e ]; then case "$arg" in DATA=/data*) export DATA="$FAKE_WORKER_DATA${arg#DATA=/data}";; esac; fi
      prev="$arg"
    done
    if [ -n "$FAKE_STATE" ] && [ -e "$FAKE_STATE/leftover-$name" ]; then
      echo "Conflict. The container name \"/$name\" is already in use" >&2
      exit 125
    fi
    case "$*" in
      *"--volumes-from cashpilot-worker"*)
        log worker-copy
        script="${script//\/saved/$FAKE_WORKER_BACKUP}"
        script="${script//\/data/$FAKE_WORKER_DATA}"
        hook="$WORKER_HOOK";;
      *)
        case "$*" in
          *"--entrypoint mkdir "*" /data/.restore.lock") script="mkdir /data/.restore.lock" ;;
          *"--entrypoint rmdir "*" /data/.restore.lock") script="rmdir /data/.restore.lock" ;;
        esac
        case "$script" in
          *"mkdir /data/.restore.lock"*) log take-lock ;;
          *"rmdir /data/.restore.lock"*)
            log release-lock
            for f in "$FAKE_STATE"/container-*.pid; do
              if [ -n "$FAKE_STATE" ] && alive "$f"; then log copy-running-at-release; fi
            done
            if [ "$LOCK_FAULT" = stuck ]; then exit 130; fi
            case "$LOCK_FAULT" in
              drop|signal)
                if mkdir "$FAKE_DATA/drop-failed" 2>/dev/null; then
                  if [ "$LOCK_FAULT" = signal ]; then kill -INT "$PPID"; exit 130; fi
                  exit 125
                fi
                if [ "$LOCK_FAULT" = drop ] && mkdir "$FAKE_DATA/drop-failed-twice" 2>/dev/null; then exit 2; fi ;;
            esac ;;
        esac
        script="${script//\/backup/$FAKE_BACKUP}"
        script="${script//\/data/$FAKE_DATA}"
        case "$LOCK_FAULT:$script" in
          partial:*"mkdir $FAKE_DATA/.restore.lock"*)
            mkdir "$FAKE_DATA/.restore.lock"
            exit 130 ;;
          take:*"mkdir $FAKE_DATA/.restore.lock"*)
            sh -c "$script" || exit 1
            kill -INT "$PPID"
            exit 130 ;;
          halfdrop:*"rmdir $FAKE_DATA/.restore.lock"*)
            if mkdir "$FAKE_DATA/drop-failed" 2>/dev/null; then
              rmdir "$FAKE_DATA/.restore.lock/$LOCK_ID"
              exit 130
            fi ;;
          successor:*"rmdir $FAKE_DATA/.restore.lock"*)
            if mkdir "$FAKE_DATA/drop-succeeded" 2>/dev/null; then
              sh -c "$script" || exit 1
              mkdir -p "$FAKE_DATA/.restore.lock/other"
              exit 130
            fi ;;
        esac
        hook=
        if [ -n "$PAUSE_AFTER" ]; then
          hook='cp() { command cp "$@" || return; case "$1" in */"$PAUSE_AFTER")
            : > "$PAUSE_DIR/reached"; while [ ! -e "$PAUSE_DIR/go" ]; do sleep 0.05; done;; esac; }'
        fi;;
    esac
    case "$*" in *":/backup:ro"*|*":/saved:ro"*)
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
    if [ -n "$FAKE_STATE" ] && rm "$FAKE_STATE/leftover-$name" 2>/dev/null; then exit 0; fi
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
    if [ "$LIVE_COPY" = yes ]; then echo id-cashpilot-restore-copy; exit 0; fi
    want=
    for arg in "$@"; do case "$arg" in "name=^"*"$") want="${arg#name=^}"; want="${want%\$}";; esac; done
    if [ -n "$FAKE_STATE" ] && [ -n "$want" ] && [ -e "$FAKE_STATE/leftover-$want" ]; then echo "id-$want"; fi
    for f in "$FAKE_STATE"/container-*.pid; do
      name="${f##*/container-}"; name="${name%.pid}"
      if [ -n "$FAKE_STATE" ] && alive "$f" && { [ -z "$want" ] || [ "$name" = "$want" ]; }; then echo "id-$name"; fi
    done
    exit 0;;
  compose)
    if [ -n "$CALLS" ]; then echo "$2" >> "$CALLS"; fi
    if [ "$2" = up ] && [ -n "$FAKE_WORKER_DATA" ]; then
      log "up-saw-worker-id $(cat "$FAKE_WORKER_DATA/${FAKE_WORKER_READS:-.}/.worker_id" 2>/dev/null || echo none)"
    fi
    if [ "$PAUSE_AT" = "before-$2" ]; then pause; fi
    if [ "$FAIL_AT" = "$2" ]; then echo "compose $2 failed" >&2; exit 1; fi
    if [ "$2" = up ]; then echo "compose up ran"; fi
    if [ "$PAUSE_AT" = "after-$2" ]; then pause; fi
    exit 0;;
  cp)
    case "$2" in cashpilot-ui:/data/*) cp "$FAKE_DATA/${2##*/}" "$3"; exit $? ;; esac
    dest="${3#cashpilot-worker:}"
    dest="$FAKE_WORKER_DATA${dest#/data}"
    log "cp-into-worker"
    mkdir -p "$dest" && command cp -R "$2" "$dest";;
  stop|start)
    log "docker $1 $2"
    if [ "$PAUSE_AT" = "before-$1" ]; then pause; fi
    if [ "$FAIL_AT" = "$1" ]; then echo "docker $1 failed" >&2; exit 1; fi
    if [ "$PAUSE_AT" = "after-$1" ]; then pause; fi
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
        "WORKER_OUT": "none",
        "FAKE_BACKUP": str(backup),
        "FAKE_DATA": str(data),
        **extra,
    }


def _run_restore(tmp_path: Path, backup: Path, data: Path, **extra: str) -> subprocess.CompletedProcess:
    env = _restore_env(tmp_path, backup, data, **extra)
    return subprocess.run(
        ["bash", "-c", _restore_block()], cwd=tmp_path, env=env, capture_output=True, text=True, check=False
    )


def _clear_lock_block() -> str:
    text = PAGE.read_text(encoding="utf-8")
    return text.split("### Clear a leftover lock", 1)[1].split("```bash\n", 1)[1].split("```", 1)[0]


def _backup_without_fleet_key(tmp_path: Path) -> Path:
    backup = tmp_path / "bk"
    backup.mkdir()
    (backup / "cashpilot.db").write_text("restored db")
    (backup / ".fernet_key").write_text("restored fernet")
    return backup


@pytest.mark.skipif(shutil.which("bash") is None, reason="the Docker stand-in needs bash")
@pytest.mark.parametrize("kind", ["backup", "restore"])
@pytest.mark.parametrize("fault", ["take", "partial", "drop", "signal", "halfdrop", "successor", "foreign", "stuck"])
@pytest.mark.parametrize("shell", [name for name in ("bash", "zsh", "dash") if shutil.which(name)])
def test_ui_lock_interruption(tmp_path, kind, fault, shell):
    """Interrupt the Docker client, including after a successor acquired the lock."""
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("original")
    for key in [".fernet_key", ".secret_key", ".identity_key", "cashpilot.db-wal"]:
        (data / key).write_text(key)
    calls = tmp_path / "calls"
    lock = data / ".restore.lock"
    if fault == "foreign":
        (lock / "other").mkdir(parents=True)
    env = _restore_env(tmp_path, _backup_without_fleet_key(tmp_path), data, CALLS=str(calls), LOCK_FAULT=fault)
    block = _backup_block() if kind == "backup" else _restore_block()
    command = [shell, "-f"] if shell == "zsh" else [shell]
    result = subprocess.run([*command, "-c", block], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=30)
    steps = calls.read_text().splitlines()
    assert "take-lock" in steps
    if fault in {"take", "partial", "foreign"}:
        assert result.returncode != 0
        assert "docker stop cashpilot-ui" not in steps
        assert "docker start cashpilot-ui" not in steps
        assert "rm cashpilot-restore-copy" not in steps
        assert (data / "cashpilot.db").read_text() == "original"
    else:
        assert "docker stop cashpilot-ui" in steps, result.stderr
        assert steps.count("release-lock") >= 2, steps
    if fault in {"foreign", "successor"}:
        assert (lock / "other").is_dir()
    elif fault in {"stuck", "partial", "halfdrop"}:
        assert lock.is_dir()
        assert result.returncode != 0
        if fault == "stuck":
            assert steps.count("release-lock") == 5
        assert 'follow "Clear a leftover lock" on the backup and restore page' in result.stderr
        del env["LOCK_FAULT"]
        subprocess.run([*command, "-c", _clear_lock_block()], cwd=tmp_path, env=env, check=True, timeout=30)
        assert not lock.exists()
    else:
        assert not lock.exists(), (steps, result.stderr)
        if fault in {"signal", "drop"}:
            assert result.returncode == 0, result.stderr


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize("state", ["empty", "marked", "copy-running"])
def test_clear_leftover_lock(tmp_path, state):
    assert "(#clear-a-leftover-lock)" in PAGE.read_text(encoding="utf-8").split("## Restore")[0]
    block = _clear_lock_block()
    data = tmp_path / "vol"
    lock = data / ".restore.lock"
    lock.mkdir(parents=True)
    if state != "empty":
        (lock / "marker").mkdir()
    env = _restore_env(tmp_path, tmp_path / "bk", data)
    if state == "copy-running":
        # Refuse removal and report a live copy when the command asks Docker to check.
        env.update(FAIL_RM="1", LIVE_COPY="yes")
    result = subprocess.run(["bash", "-c", block], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=30)
    if state == "copy-running":
        assert result.returncode != 0
        assert (lock / "marker").is_dir()
    else:
        assert result.returncode == 0, result.stderr
        assert not lock.exists()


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
        b_steps = calls_b.read_text().splitlines() if calls_b.exists() else []
        assert not any(s.startswith(("docker stop", "stop")) for s in b_steps) and "up" not in b_steps, (
            f"the refused restore went on: {b_steps}"
        )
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
def test_a_restore_whose_stop_or_start_step_fails_releases_its_lock(tmp_path, step):
    """The lock is held across the stop and start steps too, so their failure must let it go."""
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    result = _run_restore(tmp_path, backup, data, FAIL_AT=step)
    assert f"{'docker' if step == 'stop' else 'compose'} {step} failed" in result.stderr, result.stderr
    assert "compose up ran" not in result.stdout
    assert not (data / ".restore.lock").exists(), "a failed restore kept the lock"
    if step == "stop":
        assert sorted(p.name for p in data.iterdir()) == ["cashpilot.db"]
        assert (data / "cashpilot.db").read_text() == "old db"
    again = _run_restore(tmp_path, backup, data)
    assert "compose up ran" in again.stdout, again.stderr


# ---------------------------------------------------------------------------
# A fresh full restore: the local worker's data goes back before anything starts
# ---------------------------------------------------------------------------


def _worker_backup(tmp_path: Path, **files: str) -> Path:
    saved = tmp_path / "wbk"
    saved.mkdir()
    for name, text in {
        ".worker_id": "saved-id",
        ".worker_key": "saved-key",
        ".node-accounts.db": "accounts",
        **files,
    }.items():
        if text is not None:
            (saved / name).write_text(text)
    return saved


def _fresh_worker_volume(tmp_path: Path) -> Path:
    """A worker that already started once on the new host: its own identity, no key."""
    vol = tmp_path / "wvol"
    vol.mkdir()
    (vol / ".worker_id").write_text("fresh-id")
    (vol / ".made-after-the-backup").write_text("x")
    return vol


def _run_full_restore(tmp_path: Path, worker_backup: Path, worker_data: Path, **extra: str):
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    calls = tmp_path / "calls"
    result = _run_restore(
        tmp_path,
        backup,
        data,
        WORKER_OUT=str(worker_backup),
        FAKE_WORKER_BACKUP=str(worker_backup),
        FAKE_WORKER_DATA=str(worker_data),
        CALLS=str(calls),
        **extra,
    )
    steps = calls.read_text().splitlines() if calls.exists() else []
    return result, data, steps


@pytest.mark.skipif(shutil.which("bash") is None, reason="the stand-in for docker needs bash")
@pytest.mark.parametrize("left", ["none", "removable", "stuck"])
@pytest.mark.parametrize("shell", ["sh", "bash", "dash", "zsh"])
def test_a_copy_container_an_earlier_restore_left_is_removed_first(tmp_path, shell, left):
    """Ctrl-C while Docker still creates the copy container can leave it behind, never started.

    Its name is then taken, so the next restore must remove it before it stops
    the worker and the UI. If it cannot, it changes nothing.
    """
    if shutil.which(shell) is None:
        pytest.skip(f"needs {shell}")
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    worker_backup = _worker_backup(tmp_path)
    worker_data = _fresh_worker_volume(tmp_path)
    state = tmp_path / "state"
    state.mkdir()
    leftover = state / "leftover-cashpilot-restore-copy"
    if left != "none":
        leftover.touch()
    calls = tmp_path / "calls"
    env = _restore_env(
        tmp_path,
        backup,
        data,
        WORKER_OUT=str(worker_backup),
        FAKE_WORKER_BACKUP=str(worker_backup),
        FAKE_WORKER_DATA=str(worker_data),
        FAKE_STATE=str(state),
        CALLS=str(calls),
        **({"FAIL_RM": "1"} if left == "stuck" else {}),
    )
    before = _volume(data), _volume(worker_data)
    argv = [shell, "-f", "-c"] if shell == "zsh" else [shell, "-c"]
    result = subprocess.run(
        [*argv, _restore_block()], cwd=tmp_path, env=env, capture_output=True, text=True, check=False, timeout=30
    )
    steps = calls.read_text().splitlines()
    assert "take-lock" in steps
    if left == "stuck":
        assert not any(s.startswith(("docker stop", "up", "worker-copy")) for s in steps), steps
        assert result.returncode != 0
        assert "Could not remove cashpilot-restore-copy" in result.stderr, result.stderr
        assert "nothing changed" in result.stderr
        assert (_volume(data), _volume(worker_data)) == before, "the lock or a file stayed"
        return
    assert result.returncode == 0, (steps, result.stderr)
    assert "compose up ran" in result.stdout
    assert (
        steps.index("take-lock")
        < steps.index("rm cashpilot-restore-copy")
        < steps.index("docker stop cashpilot-worker")
    )
    assert "cashpilot-restore-copy" not in result.stderr, result.stderr
    assert not leftover.exists()
    assert not (data / ".restore.lock").exists(), "the lock outlived the restore"
    assert (data / "cashpilot.db").read_text() == "restored db"
    assert (worker_data / ".worker_id").read_text() == "saved-id"


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_a_fresh_restore_puts_the_worker_identity_back_before_the_stack_starts(tmp_path):
    """S15: the UI-only restore ended with ``docker compose up -d``, and the
    worker's data went back in a separate recipe. A worker started with an
    empty /data sends a new id with the shared key, the UI enrolls it as a
    new box, and Fleet shows the box twice.

    So the restore stops the worker, puts both sets back, checks the worker's
    identity files, and starts the stack once, last.
    """
    saved = _worker_backup(tmp_path)
    worker = _fresh_worker_volume(tmp_path)
    result, data, steps = _run_full_restore(tmp_path, saved, worker)
    assert "compose up ran" in result.stdout, result.stderr
    assert (data / "cashpilot.db").read_text() == "restored db"
    assert sorted(p.name for p in worker.iterdir()) == [".node-accounts.db", ".worker_id", ".worker_key"]
    assert (worker / ".worker_id").read_text() == "saved-id"
    assert (worker / ".worker_key").read_text() == "saved-key"
    assert "Worker identity and key restored" in result.stdout, result.stdout
    # One start, after the worker is stopped and its data is back.
    assert steps.count("up") == 1, steps
    assert "docker stop cashpilot-worker" in steps, steps
    assert steps.index("docker stop cashpilot-worker") < steps.index("docker stop cashpilot-ui"), steps
    assert steps.index("worker-copy") < steps.index("up"), steps
    assert "up-saw-worker-id saved-id" in steps, steps
    assert not (data / ".restore.lock").exists(), "the lock outlived the restore"


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize("missing", [".worker_id", ".worker_key"])
def test_a_worker_backup_without_its_identity_changes_nothing(tmp_path, missing):
    """Checked before anything stops: without both files the worker enrolls again."""
    saved = _worker_backup(tmp_path, **{missing: None})
    worker = _fresh_worker_volume(tmp_path)
    before = _volume(worker)
    result, data, steps = _run_full_restore(tmp_path, saved, worker)
    assert ".worker_id or .worker_key is missing from the worker backup" in result.stderr, result.stderr
    assert "compose up ran" not in result.stdout
    assert not [s for s in steps if s.startswith(("docker stop", "up"))], steps
    assert (data / "cashpilot.db").read_text() == "old db"
    assert _volume(worker) == before


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.skipif(hasattr(os, "geteuid") and os.geteuid() == 0, reason="root reads an unreadable file")
def test_a_failed_worker_copy_starts_nothing(tmp_path):
    """The worker stays stopped and keeps the data it had; the lock goes."""
    saved = _worker_backup(tmp_path)
    unreadable = saved / ".proxied_state"
    unreadable.write_text("x")
    unreadable.chmod(0)
    worker = _fresh_worker_volume(tmp_path)
    before = _volume(worker)
    try:
        result, data, steps = _run_full_restore(tmp_path, saved, worker)
    finally:
        unreadable.chmod(0o600)
    assert "compose up ran" not in result.stdout, result.stdout
    assert "up" not in steps, steps
    assert "worker-copy" in steps, steps
    assert _volume(worker) == before, "a failed copy changed the worker's data"
    assert not (data / ".restore.lock").exists(), "a failed restore kept the lock"


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_the_restore_asks_about_the_worker(tmp_path):
    """Leaving the worker out must be a choice, so WORKER_OUT has no default."""
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    (data / "cashpilot.db").write_text("old db")
    env = _restore_env(tmp_path, backup, data)
    del env["WORKER_OUT"]
    result = subprocess.run(
        ["bash", "-c", _restore_block()], cwd=tmp_path, env=env, capture_output=True, text=True, check=False
    )
    assert "WORKER_OUT" in result.stderr, result.stderr
    assert "compose up ran" not in result.stdout
    assert (data / "cashpilot.db").read_text() == "old db"


#: Wraps ``cp`` in the worker's copy: the copy works, then the staged
#: .worker_id disappears. A failed check inside an ``&&`` list does not stop
#: ``set -e``, so the old block went on and deleted the worker's data.
_LOSE_STAGED_ID = 'cp() { command cp "$@" || return; rm -f "$DATA/.restore-incoming/.worker_id"; }'

#: Wraps ``cp`` and ``mv`` in the worker's copy so that putting the backup in
#: place fails partway, the way a full disk fails the final copy, after the
#: worker's data has been taken out of the way.
_FAIL_INSTALL = (
    'cp() { case "$1 $2" in *".restore-incoming/. "*) echo "No space left on device" >&2; return 1;; esac; command cp "$@"; }\n'
    'mv() { case "$1" in *.restore-incoming/.worker_key) echo "No space left on device" >&2; return 1;; esac; command mv "$@"; }'
)


def _worker_volume_with_history(tmp_path: Path) -> Path:
    """A worker that runs: its identity, its key, and a file only it has."""
    vol = tmp_path / "wvol"
    vol.mkdir()
    (vol / ".worker_id").write_text("old-id")
    (vol / ".worker_key").write_text("old-key")
    (vol / ".local-only").write_text("x")
    (vol / ".fence_gated_identity").mkdir()
    (vol / ".fence_gated_identity" / "node").write_text("n")
    return vol


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize(
    ("hook", "said"),
    [
        pytest.param(_LOSE_STAGED_ID, ".worker_id or .worker_key did not arrive", id="staged-identity-missing"),
        pytest.param(
            _FAIL_INSTALL, "Putting the worker backup in place failed", id="putting-the-backup-in-place-fails"
        ),
    ],
)
def test_a_worker_restore_that_fails_late_keeps_the_data_the_worker_had(tmp_path, hook, said):
    """The worker's data stays until the backup is in place and checked.

    The block used to delete every entry and then copy the backup in. A copy
    that failed there, for example on a full disk, left the worker with
    nothing, and the trap then removed the staged copy as well.
    """
    saved = _worker_backup(tmp_path)
    worker = _worker_volume_with_history(tmp_path)
    before = _volume(worker)
    result, data, steps = _run_full_restore(tmp_path, saved, worker, WORKER_HOOK=hook)
    assert "worker-copy" in steps, (steps, result.stderr)
    assert "compose up ran" not in result.stdout, result.stdout
    assert "up" not in steps, steps
    assert "Worker identity and key restored" not in result.stdout
    assert _volume(worker) == before, f"a failed restore changed the worker's data: {result.stderr}"
    assert said in result.stderr, result.stderr
    assert (data / "cashpilot.db").read_text() == "old db", "the UI was restored although the worker could not be"
    assert not (data / ".restore.lock").exists(), "a failed restore kept the lock"


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_a_worker_restore_that_cannot_undo_itself_keeps_the_old_data_and_says_where(tmp_path):
    """If putting the old data back fails too, it stays in one folder, named,
    and the next restore stops before it touches it."""
    saved = _worker_backup(tmp_path)
    worker = _worker_volume_with_history(tmp_path)
    hook = _FAIL_INSTALL.replace(
        "*.restore-incoming/.worker_key)", "*.restore-incoming/.worker_key|*.restore-previous/*)"
    )
    result, data, steps = _run_full_restore(tmp_path, saved, worker, WORKER_HOOK=hook)
    assert "up" not in steps, steps
    kept = worker / ".restore-previous"
    assert ".restore-previous" in result.stderr, result.stderr
    assert (kept / ".worker_id").read_text() == "old-id"
    assert (kept / ".local-only").read_text() == "x"
    assert not (data / ".restore.lock").exists()
    calls = tmp_path / "calls"
    calls.unlink()
    again = _run_restore(
        tmp_path,
        tmp_path / "bk",
        data,
        WORKER_OUT=str(saved),
        FAKE_WORKER_BACKUP=str(saved),
        FAKE_WORKER_DATA=str(worker),
        CALLS=str(calls),
    )
    assert ".restore-previous" in again.stderr, again.stderr
    assert "compose up ran" not in again.stdout
    assert (kept / ".worker_id").read_text() == "old-id", "the next restore touched the kept data"
    assert (data / "cashpilot.db").read_text() == "old db", "the UI was restored although the worker could not be"


@pytest.mark.skipif(shutil.which("bash") is None, reason="the stand-in for docker needs bash")
@pytest.mark.parametrize("fail_rm", [False, True], ids=["removed", "cannot-be-removed"])
def test_a_killed_worker_copy_client_cannot_outlive_the_lock(tmp_path, fail_rm):
    """The worker's copy runs in a container too. Ctrl-C can end its client and
    leave it copying, so the trap must remove it before it lets the lock go,
    or keep the lock when it cannot."""
    saved = _worker_backup(tmp_path)
    worker = _worker_volume_with_history(tmp_path)
    before = _volume(worker)
    state = tmp_path / "state"
    state.mkdir()
    pause = tmp_path / "pause"
    pause.mkdir()
    hook = 'cp() { command cp "$@" || return; : > "$PAUSE_DIR/reached"; while [ ! -e "$PAUSE_DIR/go" ]; do sleep 0.05; done; }'
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    calls = tmp_path / "calls"
    extra = {"FAIL_RM": "1"} if fail_rm else {}
    env = _restore_env(
        tmp_path,
        backup,
        data,
        WORKER_OUT=str(saved),
        FAKE_WORKER_BACKUP=str(saved),
        FAKE_WORKER_DATA=str(worker),
        WORKER_HOOK=hook,
        PAUSE_DIR=str(pause),
        FAKE_STATE=str(state),
        CALLS=str(calls),
        **extra,
    )
    with (tmp_path / "out").open("w") as out:
        restore = subprocess.Popen(["bash", "-c", _restore_block()], cwd=tmp_path, env=env, stdout=out, stderr=out)
    copy = None
    try:
        assert _wait_for(pause / "reached", restore), (tmp_path / "out").read_text()
        (container,) = [p for p in state.glob("container-*.pid") if _alive(int(p.read_text()))]
        copy = int(container.read_text())
        os.kill(int((state / "client.pid").read_text()), signal.SIGKILL)
        restore.wait(timeout=15)
        steps = calls.read_text().splitlines()
        said = (tmp_path / "out").read_text()
        assert "worker-copy" in steps, steps
        assert "up" not in steps, steps
        assert "copy-running-at-release" not in steps, f"the lock was let go while the worker copy ran: {steps}"
        if fail_rm:
            assert "release-lock" not in steps, steps
            assert (data / ".restore.lock").is_dir(), "the lock went while the worker copy still ran"
            assert "Could not remove the copy container cashpilot-restore-copy" in said, said
            assert _alive(copy), "the stand-in copy ended; nothing was measured"
        else:
            assert "rm cashpilot-restore-copy" in steps, steps
            assert steps.index("rm cashpilot-restore-copy") < steps.index("release-lock"), steps
            assert not _alive(copy), "the worker copy outlived the restore"
            assert not (data / ".restore.lock").exists(), "the lock outlived the restore"
            left = {k: v for k, v in _volume(worker).items() if not k.startswith(".restore-incoming")}
            assert left == before, "a copy killed while staging changed the worker's data"
    finally:
        (pause / "go").touch()
        if restore.poll() is None:
            restore.kill()
            restore.wait()
        if copy is not None and _alive(copy):
            os.kill(copy, signal.SIGKILL)


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize("exists", [True, False], ids=["folder-exists", "fresh-volume"])
def test_a_worker_with_its_own_data_dir_gets_its_identity_there(tmp_path, exists):
    """With CASHPILOT_DATA_DIR=/data/state the worker reads /data/state/.worker_id.

    The block restored to the volume's root, said the identity was restored,
    and the worker started with a new one.
    """
    saved = _worker_backup(tmp_path)
    worker = tmp_path / "wvol"
    worker.mkdir()
    (worker / "kept-at-the-root").write_text("r")
    if exists:
        (worker / "state").mkdir()
        (worker / "state" / ".worker_id").write_text("fresh-id")
        (worker / "state" / ".made-after-the-backup").write_text("x")
    result, data, steps = _run_full_restore(
        tmp_path,
        saved,
        worker,
        FAKE_WORKER_ENV="CASHPILOT_DATA_DIR=/data/state",
        FAKE_WORKER_READS="state",
    )
    assert "compose up ran" in result.stdout, result.stderr
    assert "up-saw-worker-id saved-id" in steps, steps
    assert sorted(p.name for p in (worker / "state").iterdir()) == [".node-accounts.db", ".worker_id", ".worker_key"]
    assert (worker / "state" / ".worker_key").read_text() == "saved-key"
    assert (worker / "kept-at-the-root").read_text() == "r", (
        "the restore touched the volume outside the worker's folder"
    )
    assert not (worker / ".worker_id").exists(), (
        "the identity went to the volume's root, which the worker does not read"
    )


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize(
    "env",
    [
        pytest.param("CASHPILOT_DATA_DIR=/state", id="not-on-a-volume"),
        pytest.param("CASHPILOT_DATA_DIR=state", id="relative"),
        pytest.param("CASHPILOT_DATA_DIR=", id="empty"),
        pytest.param("CASHPILOT_DATA_DIR=/data/../etc", id="climbs-out"),
    ],
)
def test_a_worker_data_dir_the_restore_cannot_reach_changes_nothing(tmp_path, env):
    """A folder outside the worker's volumes would be written in the copy
    container and gone when it ends, so the restore refuses before it stops anything."""
    saved = _worker_backup(tmp_path)
    worker = _fresh_worker_volume(tmp_path)
    before = _volume(worker)
    result, data, steps = _run_full_restore(tmp_path, saved, worker, FAKE_WORKER_ENV=env)
    assert "CASHPILOT_DATA_DIR" in result.stderr, result.stderr
    assert "nothing changed" in result.stderr, result.stderr
    assert not [s for s in steps if s.startswith(("docker stop", "up", "worker-copy"))], steps
    assert (data / "cashpilot.db").read_text() == "old db"
    assert _volume(worker) == before
    assert not (data / ".restore.lock").exists()


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize(
    ("data_dir", "reads"),
    [
        pytest.param("/data/state", "state", id="the-folder-is-a-link"),
        pytest.param("/data/state/inner", "state/inner", id="a-folder-above-it-is-a-link"),
    ],
)
def test_a_worker_data_dir_through_a_link_changes_nothing(tmp_path, data_dir, reads):
    """S15 round 3: a link in CASHPILOT_DATA_DIR led out of the volume.

    With /data/state a link to /tmp, the path check passed on the string, the
    copy put the identity into the copy container's own /tmp, checked it
    there, said it was restored, and the worker started with no identity.
    """
    saved = _worker_backup(tmp_path)
    worker = tmp_path / "wvol"
    worker.mkdir()
    (worker / "kept-at-the-root").write_text("r")
    outside = tmp_path / "outside-the-volume"
    outside.mkdir()
    (worker / "state").symlink_to(outside, target_is_directory=True)
    before = _volume(worker)
    result, data, steps = _run_full_restore(
        tmp_path, saved, worker, FAKE_WORKER_ENV=f"CASHPILOT_DATA_DIR={data_dir}", FAKE_WORKER_READS=reads
    )
    assert "Worker identity and key restored" not in result.stdout, result.stdout
    assert "compose up ran" not in result.stdout, result.stdout
    assert "up" not in steps, steps
    assert list(outside.iterdir()) == [], "the restore followed the link out of the volume"
    assert "is a link" in result.stderr and "nothing changed" in result.stderr, result.stderr
    assert _volume(worker) == before
    assert (data / "cashpilot.db").read_text() == "old db", "the UI was restored although the worker could not be"
    assert not (data / ".restore.lock").exists(), "a failed restore kept the lock"


def _worker_only_block() -> str:
    text = PAGE.read_text(encoding="utf-8")
    section = text[text.index("### The worker's `/data`") : text.index("## Backup")]
    (block,) = [b for b in re.findall(r"```bash\n(.*?)```", section, re.S) if ".restore-incoming" in b]
    return block


def _run_worker_only(
    tmp_path: Path, saved: Path, worker: Path, **extra: str
) -> tuple[subprocess.CompletedProcess, list[str]]:
    calls = tmp_path / "calls"
    env = _restore_env(
        tmp_path,
        tmp_path,
        worker,
        FAKE_WORKER_DATA=str(worker),
        CALLS=str(calls),
        **extra,
    )
    block = _worker_only_block().replace("BACKUP=cashpilot-worker-backup-YYYYMMDD-HHMMSS", f"BACKUP={saved}")
    result = subprocess.run(["bash", "-c", block], cwd=tmp_path, env=env, capture_output=True, text=True, check=False)
    steps = calls.read_text().splitlines() if calls.exists() else []
    return result, steps


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_the_worker_only_restore_replaces_the_worker_data(tmp_path):
    """The control: on a worker with no leftover folder, the recipe works."""
    saved = _worker_backup(tmp_path)
    worker = _worker_volume_with_history(tmp_path)
    result, steps = _run_worker_only(tmp_path, saved, worker)
    assert result.returncode == 0, result.stderr
    assert _volume(worker) == {".node-accounts.db": "accounts", ".worker_id": "saved-id", ".worker_key": "saved-key"}
    assert steps[-1] == "docker start cashpilot-worker", steps


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_the_worker_only_restore_keeps_what_a_failed_full_restore_set_aside(tmp_path):
    """S15 round 3: the worker-only recipe deleted .restore-previous.

    A full restore that could not put the old data back leaves it in
    .restore-previous and says so. The worker-only recipe's ``find`` deleted
    every entry but its own staging folder, that one too, so a failing copy
    then lost the old data for good. It now stops first, with the full
    restore's message, before it stops the worker or stages anything.
    """
    saved = _worker_backup(tmp_path)
    worker = tmp_path / "wvol"
    kept = worker / ".restore-previous"
    kept.mkdir(parents=True)
    (kept / ".worker_id").write_text("old-id")
    (kept / ".worker_key").write_text("old-key")
    (kept / ".local-only").write_text("x")
    (worker / ".worker_id").write_text("half-restored")
    before = _volume(worker)
    fail_copy = 'cp() { case "$*" in *".restore-incoming/. ."*) echo "No space left on device" >&2; return 1;; esac; command cp "$@"; }'
    result, steps = _run_worker_only(tmp_path, saved, worker, WORKER_HOOK=fail_copy)
    assert result.returncode != 0, result.stdout
    assert (kept / ".local-only").read_text() == "x", "the recipe deleted the data a failed restore set aside"
    assert _volume(worker) == before, "the recipe changed the worker data although a set-aside folder was there"
    assert "holds the worker data an interrupted restore set aside" in result.stderr, result.stderr
    assert "nothing changed" in result.stderr, result.stderr
    assert not [s for s in steps if s.startswith(("docker stop", "docker start", "cp-into-worker"))], steps


def _put_back_block() -> str:
    text = PAGE.read_text(encoding="utf-8")
    (block,) = [b for b in re.findall(r"```bash\n(.*?)```", text, re.S) if "The old worker data is back" in b]
    return block


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize("backup_in_place", [False, True], ids=["half-set-aside", "backup-already-in-place"])
def test_the_old_worker_data_can_be_put_back_after_an_interrupted_move(tmp_path, backup_in_place):
    """A press during the moves leaves each old entry in one of the two folders.

    With the backup already in place, both folders hold a folder of one name, and
    a plain ``mv`` refuses that.
    """
    data = tmp_path / "worker-volume"
    old = data / ".restore-previous"
    (old / ".kept").mkdir(parents=True)
    (old / ".kept" / "a").write_text("old a")
    (old / ".worker_id").write_text("old id")
    (old / "..odd").write_text("old odd")
    (old / "-dash").write_text("old dash")
    (old / "gone").symlink_to("nowhere")
    if backup_in_place:
        (data / ".kept").mkdir()
        (data / ".kept" / "b").write_text("backup b")
        (data / ".worker_id").write_text("backup id")
    else:
        (data / "zz-not-moved-yet").write_text("old z")
    env = _restore_env(tmp_path, tmp_path / "no-backup", tmp_path / "ui-volume", FAKE_WORKER_DATA=str(data))
    result = subprocess.run(["bash", "-c", _put_back_block()], env=env, capture_output=True, text=True, check=False)
    assert result.returncode == 0, result.stderr
    assert "The old worker data is back" in result.stdout
    assert not old.exists()
    assert (data / ".worker_id").read_text() == "old id"
    assert sorted(p.name for p in (data / ".kept").iterdir()) == ["a"]
    assert (data / "..odd").read_text() == "old odd"
    assert (data / "-dash").read_text() == "old dash"
    assert (data / "gone").is_symlink()
    if not backup_in_place:
        assert (data / "zz-not-moved-yet").read_text() == "old z"


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
@pytest.mark.parametrize("after", [".local-only", ".restore-incoming/.node-accounts.db"])
def test_interrupted_worker_put_back_can_be_retried_without_mixing_files(tmp_path, after):
    saved = _worker_backup(tmp_path)
    worker = _worker_volume_with_history(tmp_path)
    before = _volume(worker)
    hook = 'mv() { command mv "$@" || exit 1; case "$1" in */' + after + ') kill -KILL "$$" ;; esac; }'
    result, data, steps = _run_full_restore(tmp_path, saved, worker, WORKER_HOOK=hook)
    assert "up" not in steps, result.stdout
    assert (worker / ".restore-previous" / ".local-only").exists()
    assert (worker / ".node-accounts.db").exists() == after.startswith(".restore-incoming/")

    env = _restore_env(tmp_path, tmp_path / "bk", data, FAKE_WORKER_DATA=str(worker))
    command = ["bash", "-c", _put_back_block()]
    stop = 'mv() { command mv "$@" || exit 1; exit 9; }'
    assert subprocess.run(command, env={**env, "WORKER_HOOK": stop}).returncode == 9
    subprocess.run(command, env=env, check=True)
    # A killed copy can leave its separate staging folder until the next restore.
    assert {k: v for k, v in _volume(worker).items() if k.split("/")[0] != ".restore-incoming"} == before


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_interrupted_final_delete_cannot_put_half_the_old_worker_back(tmp_path):
    saved = _worker_backup(tmp_path)
    worker = _worker_volume_with_history(tmp_path)
    # Interrupt only the final deletion, after one old file has already gone.
    hook = """rm() {
      if [ "$1" = -rf ] && [ -f "$2/.local-only" ]; then
        command rm -f "$2/.worker_id"; exit 9
      fi
      command rm "$@"
    }"""
    _, data, steps = _run_full_restore(tmp_path, saved, worker, WORKER_HOOK=hook)
    assert "up" not in steps
    assert (data / "cashpilot.db").read_text() == "restored db"
    env = _restore_env(tmp_path, tmp_path / "bk", data, FAKE_WORKER_DATA=str(worker))
    result = subprocess.run(["bash", "-c", _put_back_block()], env=env, capture_output=True, text=True)
    assert (worker / ".worker_id").read_text() == "saved-id"
    assert (worker / ".worker_key").read_text() == "saved-key", result.stdout
    assert "nothing to put back" in result.stderr
    assert not (worker / ".restore-previous").exists()
    assert (worker / ".restore-incoming" / ".local-only").exists()
    retry = _run_restore(
        tmp_path,
        tmp_path / "bk",
        data,
        WORKER_OUT=str(saved),
        FAKE_WORKER_BACKUP=str(saved),
        FAKE_WORKER_DATA=str(worker),
    )
    assert "compose up ran" in retry.stdout, retry.stderr
    assert _volume(worker) == _volume(saved)


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_final_delete_refuses_to_nest_the_previous_worker_data(tmp_path):
    saved = _worker_backup(tmp_path)
    worker = _worker_volume_with_history(tmp_path)
    hook = 'if [ -d "$DATA/.restore-previous" ]; then mkdir "$DATA/.restore-incoming"; fi'
    _, _, steps = _run_full_restore(tmp_path, saved, worker, WORKER_HOOK=hook)
    assert "up" not in steps
    assert (worker / ".restore-previous" / ".worker_key").read_text() == "old-key"
    assert not list((worker / ".restore-incoming").iterdir())


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_worker_only_restore_discards_interrupted_final_delete(tmp_path):
    saved = _worker_backup(tmp_path)
    worker = _worker_volume_with_history(tmp_path)
    incoming = worker / ".restore-incoming"
    incoming.mkdir()
    (incoming / ".old-only").write_text("old")
    result, _ = _run_worker_only(tmp_path, saved, worker)
    assert result.returncode == 0, result.stderr
    assert _volume(worker) == _volume(saved)


def test_the_worker_only_restore_never_deletes_the_restore_folders():
    """Its cleanup leaves both restore folders alone, as the full restore does."""
    block = _worker_only_block()
    (find,) = [line for line in block.splitlines() if "find " in line]
    assert "! -name .restore-incoming" in find and "! -name .restore-previous" in find, find


def test_nothing_in_the_restore_starts_the_stack_before_the_worker_data_is_back():
    """The only ``up -d`` in the Restore section is the block's last step,
    after the worker copy. A second start, or one before the copy, brings
    the duplicate Fleet row back."""
    text = PAGE.read_text(encoding="utf-8")
    restore = text[text.index("## Restore") : text.index("### What the logs should say")]
    starts = [b for b in re.findall(r"```bash\n(.*?)```", restore, re.S) if re.search(r"compose up|docker start", b)]
    assert starts == [_restore_block()], "another block in the Restore section starts containers"
    block = _restore_block()
    assert len(re.findall(r"docker compose up -d", block)) == 1
    assert block.index("--volumes-from cashpilot-worker") < block.index("docker compose up -d")
    assert block.index("docker stop cashpilot-worker") < block.index("docker stop cashpilot-ui")
    assert "docker compose stop" not in block, "Ctrl-C during docker compose stop can leave the block waiting"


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
def test_the_restore_block_with_a_worker_works_pasted_into_zsh(tmp_path):
    """The worker lines run in the pasting shell too: its folder check among them."""
    backup = _backup_without_fleet_key(tmp_path)
    data = tmp_path / "vol"
    data.mkdir()
    saved = _worker_backup(tmp_path)
    worker = tmp_path / "wvol"
    worker.mkdir()
    env = _restore_env(
        tmp_path,
        backup,
        data,
        WORKER_OUT=str(saved),
        FAKE_WORKER_BACKUP=str(saved),
        FAKE_WORKER_DATA=str(worker),
        FAKE_WORKER_ENV="CASHPILOT_DATA_DIR=/data/state",
        FAKE_WORKER_MOUNTS="/run/cashpilot-docker\n/data",
    )
    result = _zsh_interactive(_restore_block(), tmp_path, env)
    assert not _zsh_errors(result), result.stderr
    assert "compose up ran" in result.stdout, result.stderr
    assert (worker / "state" / ".worker_id").read_text() == "saved-id"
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
    steps = calls.read_text().splitlines() if calls.exists() else []
    assert not any(s.startswith(("docker stop", "stop", "up")) for s in steps), f"the restore went on: {steps}"
    assert (data / "cashpilot.db").read_text() == "old db"
