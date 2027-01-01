"""End-to-end shell tests for the UI backup block in docs/backup-restore.md."""

from __future__ import annotations

import os
import re
import shutil
import stat
import subprocess
import textwrap
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parent.parent
BACKUP_RESTORE_DOC = REPO_ROOT / "docs" / "backup-restore.md"
UPGRADING_DOC = REPO_ROOT / "UPGRADING.md"
FIRST = "20261111-031500"
SECOND = "20261111-031501"


def extract_ui_backup_block() -> str:
    """Extract the fenced bash block that begins with OUT="cashpilot-backup-..."."""
    text = BACKUP_RESTORE_DOC.read_text(encoding="utf-8")
    matches = re.findall(r"```bash\n(.*?)```", text, flags=re.DOTALL)
    for block in matches:
        if 'OUT="cashpilot-backup-$(date +%Y%m%d-%H%M%S)"' in block:
            return block
    raise AssertionError("UI backup bash block not found in docs/backup-restore.md")


def extract_worker_backup_block() -> str:
    """Extract the fenced bash block that begins with DATA=/data and BACKUP="cashpilot-worker-backup-..."."""
    text = BACKUP_RESTORE_DOC.read_text(encoding="utf-8")
    matches = re.findall(r"```bash\n(.*?)```", text, flags=re.DOTALL)
    for block in matches:
        if 'BACKUP="cashpilot-worker-backup-$(date +%Y%m%d-%H%M%S)"' in block:
            return block
    raise AssertionError("Worker backup bash block not found in docs/backup-restore.md")


def _shells() -> list[str]:
    shells = ["bash"]
    if shutil.which("zsh"):
        shells.append("zsh")
    return shells


def _make_fake_docker(bin_dir: Path) -> Path:
    """Create a stand-in `docker` script controlled via FAKE_DOCKER_* env vars."""
    script = bin_dir / "docker"
    script.write_text(
        textwrap.dedent(
            """\
            #!/bin/sh
            set -u
            cmd="$1"
            shift
            printf '%s %s\\n' "$cmd" "$(printf '%s' "$*" | tr '\\n' ' ')" >> "$FAKE_DOCKER_LOG"
            case "$cmd" in
              inspect)
                [ "$*" = '-f {{.Image}} cashpilot-ui' ] || exit 99
                echo "${FAKE_DOCKER_IMAGE:-ui}"
                ;;
              run)
                prefix="--rm --sig-proxy=false --network none --volumes-from cashpilot-ui --user 0 -e"
                [ "$1 $2 $3 $4 $5 $6 $7 $8 $9" = "$prefix" ] || exit 99
                shift 9
                case "$1" in LOCK_ID=*) export "$1" ;; *) exit 99 ;; esac
                shift
                [ "$1 $2 $3 $4" = "--entrypoint sh ${FAKE_DOCKER_IMAGE:-ui} -c" ] || exit 99
                script=$(printf '%s' "$5" | sed "s|/data/|$FAKE_DOCKER_DATA/|g")
                sh -c "$script"
                ;;
              stop)
                echo stopped > "$FAKE_DOCKER_DATA/state"
                if [ "${FAKE_DOCKER_FAIL_STOP:-0}" = "1" ]; then
                  echo "Error response from daemon: cannot stop container" >&2
                  exit 1
                fi
                exit 0
                ;;
              start)
                echo running > "$FAKE_DOCKER_DATA/state"
                if [ "${FAKE_DOCKER_FAIL_START:-0}" = "1" ]; then
                  echo "Error response from daemon: cannot start container" >&2
                  exit 1
                fi
                exit 0
                ;;
              cp)
                src="$1"
                dst="$2"
                rel="${src#cashpilot-ui:/data/}"
                if [ "${FAKE_DOCKER_FAIL_FILE:-}" = "$rel" ]; then
                  echo "${FAKE_DOCKER_FAIL_MSG:-Error response from daemon: no space left on device ($rel)}" >&2
                  exit 1
                fi
                src_path="$FAKE_DOCKER_DATA/$rel"
                if [ ! -f "$src_path" ]; then
                  echo "Error response from daemon: Could not find the file /data/$rel in container cashpilot-ui" >&2
                  exit 1
                fi
                cp "$src_path" "$dst"
                exit $?
                ;;
              *)
                echo "unexpected docker command: $cmd" >&2
                exit 99
                ;;
            esac
            """
        ),
        encoding="utf-8",
    )
    script.chmod(0o755)
    _make_fake_date(bin_dir)
    return script


def _make_fake_date(bin_dir: Path) -> None:
    """A stand-in `date`, so that a test decides whether two runs share a second."""
    script = bin_dir / "date"
    script.write_text(
        f'#!/bin/sh\n[ "$*" = "+%Y%m%d-%H%M%S" ] || exit 99\necho "${{FAKE_STAMP:-{FIRST}}}"\n', encoding="utf-8"
    )
    script.chmod(0o755)


def _run_block(
    shell: str,
    work_dir: Path,
    bin_dir: Path,
    data_dir: Path,
    log_file: Path,
    extra_env: dict[str, str] | None = None,
    block: str | None = None,
) -> subprocess.CompletedProcess[str]:
    block = block or extract_ui_backup_block()
    env = os.environ.copy()
    env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
    env["FAKE_DOCKER_DATA"] = str(data_dir)
    env["FAKE_DOCKER_LOG"] = str(log_file)
    if extra_env:
        env.update(extra_env)
    cmd = [shell, "-f", "-c", block] if shell == "zsh" else [shell, "-c", block]
    return subprocess.run(
        cmd,
        cwd=work_dir,
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )


def _seed_container_data(
    data_dir: Path,
    *,
    tag: str,
    include_wal: bool = True,
    include_secret_key: bool = True,
    include_identity_key: bool = True,
) -> None:
    if data_dir.exists():
        shutil.rmtree(data_dir)
    data_dir.mkdir(parents=True)
    (data_dir / "cashpilot.db").write_text(f"db-{tag}", encoding="utf-8")
    (data_dir / ".fernet_key").write_text(f"fernet-{tag}", encoding="utf-8")
    if include_wal:
        (data_dir / "cashpilot.db-wal").write_text(f"wal-{tag}", encoding="utf-8")
    if include_secret_key:
        (data_dir / ".secret_key").write_text(f"secret-{tag}", encoding="utf-8")
    if include_identity_key:
        (data_dir / ".identity_key").write_text(f"identity-{tag}", encoding="utf-8")


@pytest.mark.parametrize("shell", _shells())
@pytest.mark.parametrize("image", ["3.7.4", "4.0.0"])
@pytest.mark.parametrize("state", ["stopped", "running"])
def test_ui_backup_leaves_a_restore_alone(tmp_path: Path, shell: str, image: str, state: str) -> None:
    _make_fake_docker(tmp_path)
    data = tmp_path / "data"
    _seed_container_data(data, tag=image)
    (data / "state").write_text(state)
    lock = data / ".restore.lock"
    lock.mkdir()
    log = tmp_path / "docker.log"
    result = _run_block(shell, tmp_path, tmp_path, data, log, {"FAKE_DOCKER_IMAGE": image})
    assert result.returncode != 0
    assert ".restore.lock" in result.stderr
    assert lock.is_dir()
    assert (data / "state").read_text() == state
    assert not list(tmp_path.glob("cashpilot-backup-*"))
    assert [line.split()[0] for line in log.read_text().splitlines()] == ["inspect", "run", "run"]


@pytest.mark.parametrize("shell", _shells())
def test_second_backup_of_the_day_keeps_the_first(tmp_path: Path, shell: str) -> None:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    data_dir = tmp_path / "container_data"
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    log_file = tmp_path / "docker.log"
    out_dir = work_dir / f"cashpilot-backup-{FIRST}"

    # First run: installs $OUT with all files and 0600 permissions.
    _seed_container_data(data_dir, tag="v1")
    res1 = _run_block(shell, work_dir, bin_dir, data_dir, log_file)
    assert res1.returncode == 0, f"stdout={res1.stdout}\nstderr={res1.stderr}"
    assert out_dir.is_dir()
    assert not (work_dir / f"{out_dir.name}.part").exists()
    for name, expected in [
        ("cashpilot.db", "db-v1"),
        ("cashpilot.db-wal", "wal-v1"),
        (".fernet_key", "fernet-v1"),
        (".secret_key", "secret-v1"),
        (".identity_key", "identity-v1"),
    ]:
        p = out_dir / name
        assert p.read_text(encoding="utf-8") == expected
        assert stat.S_IMODE(p.stat().st_mode) == 0o600
    log_lines = log_file.read_text(encoding="utf-8").splitlines()
    assert any(line.startswith("stop cashpilot-ui") for line in log_lines)
    assert any(line.startswith("start cashpilot-ui") for line in log_lines)

    assert not (data_dir / ".restore.lock").exists()
    assert "mkdir /data/.restore.lock" in log_lines[1]
    assert "rmdir /data/.restore.lock" in log_lines[-1]

    # Second run the same day: a new folder, and the first one stays as it was.
    _seed_container_data(data_dir, tag="v2")
    res2 = _run_block(shell, work_dir, bin_dir, data_dir, log_file, {"FAKE_STAMP": SECOND})
    assert res2.returncode == 0, f"stdout={res2.stdout}\nstderr={res2.stderr}"
    assert sorted(p.name for p in work_dir.iterdir()) == [f"cashpilot-backup-{FIRST}", f"cashpilot-backup-{SECOND}"]
    assert (out_dir / "cashpilot.db").read_text(encoding="utf-8") == "db-v1"
    assert (out_dir / ".fernet_key").read_text(encoding="utf-8") == "fernet-v1"
    assert (work_dir / f"cashpilot-backup-{SECOND}" / "cashpilot.db").read_text(encoding="utf-8") == "db-v2"


@pytest.mark.parametrize("shell", _shells())
@pytest.mark.parametrize("suffix", ["", ".part"])
def test_backup_stops_when_the_folder_exists(tmp_path: Path, shell: str, suffix: str) -> None:
    """It says so, leaves that folder alone and never calls Docker."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    data_dir = tmp_path / "container_data"
    _seed_container_data(data_dir, tag="new")
    work_dir = tmp_path / "work"
    taken = work_dir / f"cashpilot-backup-{FIRST}{suffix}"
    taken.mkdir(parents=True)
    (taken / "cashpilot.db").write_text("db-old", encoding="utf-8")
    log_file = tmp_path / "docker.log"

    res = _run_block(shell, work_dir, bin_dir, data_dir, log_file)
    assert res.returncode != 0
    assert "already exists. Nothing was changed." in res.stderr
    assert [p.name for p in work_dir.iterdir()] == [taken.name]
    assert (taken / "cashpilot.db").read_text(encoding="utf-8") == "db-old"
    assert not log_file.exists()


@pytest.mark.parametrize("shell", _shells())
def test_backup_checks_the_folder_again_inside_the_lock(tmp_path: Path, shell: str) -> None:
    """Another backup with the same name can finish between the first check and the lock."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    data_dir = tmp_path / "container_data"
    _seed_container_data(data_dir, tag="new")
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    first = work_dir / f"cashpilot-backup-{FIRST}"
    fake = bin_dir / "docker"
    finish = f'[ -e "{first}" ] || {{ mkdir "{first}"; printf db-old > "{first}/cashpilot.db"; }}'
    fake.write_text(fake.read_text(encoding="utf-8").replace("set -u\n", f"set -u\n{finish}\n", 1), encoding="utf-8")
    log_file = tmp_path / "docker.log"

    res = _run_block(shell, work_dir, bin_dir, data_dir, log_file)
    assert res.returncode != 0
    assert "already exists. Nothing was changed." in res.stderr
    assert [p.name for p in work_dir.iterdir()] == [first.name]
    assert [(p.name, p.read_text(encoding="utf-8")) for p in first.iterdir()] == [("cashpilot.db", "db-old")]
    assert not (data_dir / ".restore.lock").exists()
    assert [line.split()[0] for line in log_file.read_text(encoding="utf-8").splitlines()] == ["inspect", "run", "run"]


def _settings_block(page: Path) -> str:
    blocks = re.findall(r"^ *```(?:bash|sh)\n(.*?)^ *```$", page.read_text(encoding="utf-8"), re.M | re.S)
    (block,) = [b for b in blocks if "cashpilot-settings-" in b]
    return textwrap.dedent(block)


@pytest.mark.parametrize("shell", _shells())
def test_settings_copy_is_private_and_keeps_the_earlier_one(tmp_path: Path, shell: str) -> None:
    block = _settings_block(BACKUP_RESTORE_DOC)
    assert block == _settings_block(UPGRADING_DOC)
    _make_fake_date(tmp_path)
    home = tmp_path / "home"
    home.mkdir()
    install = tmp_path / "install"
    install.mkdir()

    def run(stamp: str) -> subprocess.CompletedProcess[str]:
        return _run_block(shell, install, tmp_path, tmp_path, tmp_path, {"HOME": str(home), "FAKE_STAMP": stamp}, block)

    res = run(FIRST)
    assert res.returncode != 0
    assert "docker-compose.yml is not in this folder" in res.stderr
    assert not list(home.iterdir())

    (install / "docker-compose.yml").write_text("services: {}\n", encoding="utf-8")
    (install / ".env").write_text("KEY=1\n", encoding="utf-8")
    (install / ".env").chmod(0o644)
    assert run(FIRST).returncode == 0
    first = home / f"cashpilot-settings-{FIRST}"
    assert sorted(p.name for p in first.iterdir()) == [".env", "docker-compose.yml"]
    assert stat.S_IMODE(first.stat().st_mode) == 0o700
    assert {stat.S_IMODE(p.stat().st_mode) for p in first.iterdir()} == {0o600}

    (install / ".env").write_text("KEY=2\n", encoding="utf-8")
    assert run(FIRST).returncode != 0
    assert run(SECOND).returncode == 0
    assert (first / ".env").read_text(encoding="utf-8") == "KEY=1\n"
    assert (home / f"cashpilot-settings-{SECOND}" / ".env").read_text(encoding="utf-8") == "KEY=2\n"

    # A Compose file with another name: the reader puts it in the first line.
    (install / "docker-compose.yml").rename(install / "compose.yaml")
    block = block.replace("COMPOSE=docker-compose.yml", "COMPOSE=compose.yaml", 1)
    assert run("20261111-031502").returncode == 0
    third = home / "cashpilot-settings-20261111-031502"
    assert sorted(p.name for p in third.iterdir()) == [".env", "compose.yaml"]
    assert {stat.S_IMODE(p.stat().st_mode) for p in third.iterdir()} == {0o600}


@pytest.mark.parametrize("shell", _shells())
@pytest.mark.parametrize("missing", ["cashpilot.db-wal", ".secret_key", ".identity_key"])
def test_optional_file_absent_succeeds(tmp_path: Path, shell: str, missing: str) -> None:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    data_dir = tmp_path / "container_data"
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    log_file = tmp_path / "docker.log"
    out_dir = work_dir / f"cashpilot-backup-{FIRST}"

    _seed_container_data(
        data_dir,
        tag="opt",
        include_wal=(missing != "cashpilot.db-wal"),
        include_secret_key=(missing != ".secret_key"),
        include_identity_key=(missing != ".identity_key"),
    )
    res = _run_block(shell, work_dir, bin_dir, data_dir, log_file)
    assert res.returncode == 0, f"stdout={res.stdout}\nstderr={res.stderr}"
    assert (out_dir / "cashpilot.db").read_text(encoding="utf-8") == "db-opt"
    assert not (out_dir / missing).exists()


@pytest.mark.parametrize("shell", _shells())
@pytest.mark.parametrize(
    "failing_file",
    ["cashpilot.db", ".fernet_key", ".secret_key", ".identity_key", "cashpilot.db-wal"],
)
def test_copy_error_keeps_old_backup_and_always_restarts_ui(tmp_path: Path, shell: str, failing_file: str) -> None:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    data_dir = tmp_path / "container_data"
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    log_file = tmp_path / "docker.log"
    out_dir = work_dir / f"cashpilot-backup-{FIRST}"

    # Establish an older good backup.
    _seed_container_data(data_dir, tag="old")
    res_old = _run_block(shell, work_dir, bin_dir, data_dir, log_file)
    assert res_old.returncode == 0, f"setup failed: {res_old.stderr}"

    # Now fail on `failing_file` with a non-missing error.
    log_file.write_text("", encoding="utf-8")
    _seed_container_data(data_dir, tag="new")
    res_fail = _run_block(
        shell,
        work_dir,
        bin_dir,
        data_dir,
        log_file,
        extra_env={"FAKE_DOCKER_FAIL_FILE": failing_file, "FAKE_STAMP": SECOND},
    )
    assert res_fail.returncode != 0, f"expected failure for {failing_file}, got 0"
    assert (out_dir / "cashpilot.db").read_text(encoding="utf-8") == "db-old"
    assert (out_dir / ".fernet_key").read_text(encoding="utf-8") == "fernet-old"
    assert (out_dir / ".identity_key").read_text(encoding="utf-8") == "identity-old"
    log_lines = log_file.read_text(encoding="utf-8").splitlines()
    assert not (data_dir / ".restore.lock").exists()
    assert any(line.startswith("start cashpilot-ui") for line in log_lines), (
        f"docker start was not called after {failing_file} failure: {log_lines}"
    )


@pytest.mark.parametrize("shell", _shells())
def test_docker_stop_failure_keeps_old_backup(tmp_path: Path, shell: str) -> None:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    data_dir = tmp_path / "container_data"
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    log_file = tmp_path / "docker.log"
    out_dir = work_dir / f"cashpilot-backup-{FIRST}"

    _seed_container_data(data_dir, tag="old")
    assert _run_block(shell, work_dir, bin_dir, data_dir, log_file).returncode == 0

    _seed_container_data(data_dir, tag="new")
    res = _run_block(
        shell,
        work_dir,
        bin_dir,
        data_dir,
        log_file,
        extra_env={"FAKE_DOCKER_FAIL_STOP": "1", "FAKE_STAMP": SECOND},
    )
    assert res.returncode != 0
    assert (out_dir / "cashpilot.db").read_text(encoding="utf-8") == "db-old"


@pytest.mark.parametrize("shell", _shells())
def test_docker_start_failure_returns_nonzero_but_keeps_complete_backup(tmp_path: Path, shell: str) -> None:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    data_dir = tmp_path / "container_data"
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    log_file = tmp_path / "docker.log"
    out_dir = work_dir / f"cashpilot-backup-{FIRST}"

    _seed_container_data(data_dir, tag="complete")
    res = _run_block(
        shell,
        work_dir,
        bin_dir,
        data_dir,
        log_file,
        extra_env={"FAKE_DOCKER_FAIL_START": "1"},
    )
    assert res.returncode != 0
    assert "cashpilot-ui may be stopped; docker start cashpilot-ui failed, start it manually" in (
        res.stdout + res.stderr
    )
    assert (out_dir / "cashpilot.db").read_text(encoding="utf-8") == "db-complete"
    assert (out_dir / ".fernet_key").read_text(encoding="utf-8") == "fernet-complete"


@pytest.mark.parametrize("shell", _shells())
def test_worker_block_says_the_worker_may_be_stopped_when_it_does_not_start(tmp_path: Path, shell: str) -> None:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    log_file = tmp_path / "docker.log"

    res = _run_block(
        shell,
        work_dir,
        bin_dir,
        tmp_path / "container_data",
        log_file,
        extra_env={"FAKE_DOCKER_FAIL_START": "1"},
        block=extract_worker_backup_block(),
    )
    assert res.returncode != 0
    assert "cashpilot-worker may be stopped; docker start cashpilot-worker failed, start it manually" in res.stderr
    assert log_file.read_text(encoding="utf-8").count("start cashpilot-worker") == 5


@pytest.mark.parametrize("shell", _shells())
@pytest.mark.parametrize("optional_file", ["cashpilot.db-wal", ".secret_key", ".identity_key"])
def test_lost_docker_connection_is_not_treated_as_missing_file(tmp_path: Path, shell: str, optional_file: str) -> None:
    """Docker socket 'no such file or directory' must fail and keep the older backup."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_fake_docker(bin_dir)
    data_dir = tmp_path / "container_data"
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    log_file = tmp_path / "docker.log"
    out_dir = work_dir / f"cashpilot-backup-{FIRST}"

    _seed_container_data(data_dir, tag="old")
    assert _run_block(shell, work_dir, bin_dir, data_dir, log_file).returncode == 0

    log_file.write_text("", encoding="utf-8")
    _seed_container_data(data_dir, tag="new")
    conn_err = (
        "failed to connect to the docker API at unix:///var/run/docker.sock; "
        "check if the server supports the requested API version: "
        "dial unix /var/run/docker.sock: connect: no such file or directory"
    )
    res = _run_block(
        shell,
        work_dir,
        bin_dir,
        data_dir,
        log_file,
        extra_env={
            "FAKE_DOCKER_FAIL_FILE": optional_file,
            "FAKE_DOCKER_FAIL_MSG": conn_err,
            "FAKE_STAMP": SECOND,
        },
    )
    assert res.returncode != 0, f"expected failure on connection error for {optional_file}"
    assert (out_dir / "cashpilot.db").read_text(encoding="utf-8") == "db-old"
    assert (out_dir / optional_file).read_text(encoding="utf-8") != ""
    assert any(line.startswith("start cashpilot-ui") for line in log_file.read_text(encoding="utf-8").splitlines())


def _make_async_stop_fake_docker(bin_dir: Path, state_file: Path, stop_count_file: Path, interrupted: int) -> Path:
    """Stand-in docker where the first `interrupted` stops fail (simulating Ctrl-C on the
    client) while the daemon finishes stopping the container 0.25 s later. The next `stop`
    waits for that in-flight stop to finish; a `start` arriving while still `stopping`
    is a no-op (matching Docker daemon behaviour). The first `start` is interrupted
    too and changes nothing, so the blocks must repeat it.
    """
    script = bin_dir / "docker"
    script.write_text(
        textwrap.dedent(
            f"""\
            #!/bin/sh
            set -u
            cmd="$1"
            shift
            printf '%s %s\\n' "$cmd" "$*" >> "$FAKE_DOCKER_LOG"
            state_file="{state_file}"
            count_file="{stop_count_file}"
            case "$cmd" in
              inspect) echo ui ;;
              run) exit 0 ;;
              stop)
                n=0
                [ -f "$count_file" ] && n=$(cat "$count_file")
                n=$((n + 1))
                printf '%s' "$n" > "$count_file"
                if [ "$n" -eq 1 ]; then
                  printf 'stopping' > "$state_file"
                  ( sleep 0.25; printf 'stopped' > "$state_file" ) </dev/null >/dev/null 2>&1 &
                fi
                [ "$n" -gt {interrupted} ] || exit 130
                while [ "$(cat "$state_file" 2>/dev/null)" != "stopped" ]; do
                  sleep 0.05
                done
                exit 0
                ;;
              start)
                if [ ! -f "$state_file.start-interrupted" ]; then
                  : > "$state_file.start-interrupted"
                  exit 1
                fi
                if [ "$(cat "$state_file" 2>/dev/null)" = "stopped" ]; then
                  printf 'running' > "$state_file"
                fi
                exit 0
                ;;
              cp)
                echo "unexpected cp after interrupted stop" >&2
                exit 1
                ;;
              *)
                echo "unexpected docker command: $cmd" >&2
                exit 99
                ;;
            esac
            """
        ),
        encoding="utf-8",
    )
    script.chmod(0o755)
    return script


@pytest.mark.parametrize("shell", _shells())
@pytest.mark.parametrize("kind", ["ui", "worker"])
@pytest.mark.parametrize("interrupted", [1, 2, 3])
def test_interrupted_docker_stop_waits_and_restarts_container(
    tmp_path: Path, shell: str, kind: str, interrupted: int
) -> None:
    """When Ctrl-C interrupts `docker stop`, the daemon still finishes stopping the
    container. Both backup blocks must wait for the stop and restart the container,
    returning non-zero and leaving any prior backup untouched.
    """
    import time

    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    state_file = tmp_path / "container.state"
    stop_count_file = tmp_path / "stop.count"
    state_file.write_text("running", encoding="utf-8")
    _make_async_stop_fake_docker(bin_dir, state_file, stop_count_file, interrupted)

    work_dir = tmp_path / "work"
    work_dir.mkdir()
    log_file = tmp_path / "docker.log"
    out_dir = work_dir / f"cashpilot-backup-{FIRST}"
    if kind == "ui":
        out_dir.mkdir()
        (out_dir / "cashpilot.db").write_text("db-old", encoding="utf-8")

    block = extract_ui_backup_block() if kind == "ui" else extract_worker_backup_block()
    container = "cashpilot-ui" if kind == "ui" else "cashpilot-worker"
    env = os.environ.copy()
    env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
    env["FAKE_DOCKER_LOG"] = str(log_file)
    cmd = [shell, "-f", "-c", block] if shell == "zsh" else [shell, "-c", block]
    res = subprocess.run(cmd, cwd=work_dir, env=env, capture_output=True, text=True, timeout=60)

    # Give any background daemon stop time to settle if the block failed to wait.
    time.sleep(0.4)
    assert res.returncode != 0, f"{kind}/{shell}: interrupted stop must return non-zero"
    assert state_file.read_text(encoding="utf-8") == "running", (
        f"{kind}/{shell}: container ended {state_file.read_text(encoding='utf-8')!r} instead of 'running'; "
        f"log={log_file.read_text(encoding='utf-8')!r}"
    )
    lines = log_file.read_text(encoding="utf-8").splitlines()
    assert lines.count(f"stop {container}") == interrupted + 1, f"expected a stop that waits for the daemon: {lines}"
    assert lines.count(f"start {container}") == 2, f"expected the interrupted start to be repeated: {lines}"
    if kind == "ui":
        assert (out_dir / "cashpilot.db").read_text(encoding="utf-8") == "db-old"


@pytest.mark.parametrize("shell", _shells())
@pytest.mark.parametrize("kind", ["ui", "worker"])
def test_backup_blocks_trap_signals_and_restart_on_mid_copy_sigterm(tmp_path: Path, shell: str, kind: str) -> None:
    """Both backup blocks trap INT/HUP/TERM before stopping so a signal delivered
    to the shell mid-copy cannot skip `docker start`.
    """
    block = extract_ui_backup_block() if kind == "ui" else extract_worker_backup_block()
    trap_pos = block.find("trap '' INT HUP TERM")
    stop_pos = block.find("docker stop")
    assert trap_pos != -1, f"{kind} backup block is missing `trap '' INT HUP TERM`"
    assert trap_pos < stop_pos, f"{kind} backup block must install trap before `docker stop`"

    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    log_file = tmp_path / "docker.log"
    script = bin_dir / "docker"
    script.write_text(
        textwrap.dedent(
            """\
            #!/bin/sh
            set -u
            cmd="$1"
            shift
            printf '%s %s\\n' "$cmd" "$*" >> "$FAKE_DOCKER_LOG"
            case "$cmd" in
              inspect) echo ui ;;
              run|stop|start)
                exit 0
                ;;
              cp)
                kill -TERM "$PPID" 2>/dev/null || true
                kill -HUP "$PPID" 2>/dev/null || true
                exit 1
                ;;
            esac
            """
        ),
        encoding="utf-8",
    )
    script.chmod(0o755)
    work_dir = tmp_path / "work"
    work_dir.mkdir()
    container = "cashpilot-ui" if kind == "ui" else "cashpilot-worker"
    env = os.environ.copy()
    env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
    env["FAKE_DOCKER_LOG"] = str(log_file)
    cmd = [shell, "-f", "-c", block] if shell == "zsh" else [shell, "-c", block]
    res = subprocess.run(cmd, cwd=work_dir, env=env, capture_output=True, text=True, timeout=60)
    assert res.returncode != 0
    lines = log_file.read_text(encoding="utf-8").splitlines()
    assert f"start {container}" in lines, f"{kind}/{shell}: shell died before restarting container: {lines}"


def test_the_worker_volume_check_parses_in_the_bash_of_macos() -> None:
    """bash 3.2 ends `$( )` at the `)` of a case pattern that has no opening parenthesis."""
    text = BACKUP_RESTORE_DOC.read_text(encoding="utf-8")
    check = text.split('ON_VOLUME="$(', 1)[1].split("done)", 1)[0]
    assert re.findall(r"\bcase .*? in (\S)", check) == ["("]


def _run_verify_block(tmp_path: Path, shell: str, out: str) -> tuple[subprocess.CompletedProcess, list[str]]:
    blocks = re.findall(r"^```bash\n(.*?)^```$", BACKUP_RESTORE_DOC.read_text(encoding="utf-8"), re.M | re.S)
    (block,) = [b for b in blocks if "Encrypted values verified:" in b]
    bin_dir = tmp_path / "verify-bin"
    bin_dir.mkdir()
    log = tmp_path / "docker-args"
    fake = bin_dir / "docker"
    fake.write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" >> "{log}"\n', encoding="utf-8")
    fake.chmod(0o755)
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "OUT": out}
    # -f skips ~/.zshenv, which may put the real docker back in front of the fake one.
    command = [shell, *(["-f"] if shell == "zsh" else []), "-c", f"{block}echo still-here"]
    result = subprocess.run(command, cwd=tmp_path, env=env, capture_output=True, text=True, check=False)
    return result, log.read_text(encoding="utf-8").splitlines() if log.exists() else []


@pytest.mark.parametrize("shell", _shells())
def test_verify_block_needs_no_installed_image(tmp_path: Path, shell: str) -> None:
    """4.x images have no Python, so the block names the 3.x image itself."""
    backup = tmp_path / "saved"
    backup.mkdir()
    (backup / ".fernet_key").write_text("k", encoding="utf-8")
    (backup / "cashpilot.db").write_text("d", encoding="utf-8")
    result, args = _run_verify_block(tmp_path, shell, "saved")
    assert result.stderr == ""
    assert args[0] == "run"
    assert "inspect" not in args
    image = args[args.index("-c") - 1]
    assert re.fullmatch(r"drumsergio/cashpilot:3\.\d+\.\d+", image), image


@pytest.mark.parametrize("shell", _shells())
def test_verify_block_says_what_is_missing(tmp_path: Path, shell: str) -> None:
    for name, out, said in (("a", "", "OUT is empty"), ("b", "gone", "Missing or empty file: gone/.fernet_key")):
        root = tmp_path / name
        root.mkdir()
        result, args = _run_verify_block(root, shell, out)
        assert said in result.stderr
        assert args == []
        # The block must not close the shell it was pasted into.
        assert result.stdout.strip() == "still-here"
