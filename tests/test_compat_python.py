"""Tests for 4.0 compatibility python shim (D8, Q2, Q4), cashpilot CLI alias (q5),
and the 4.0 Debian entrypoint script (§7 #13, #35).
"""

from __future__ import annotations

import os
import stat
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCKER_DIR = ROOT / "rust" / "packaging" / "docker"
COMPAT_PYTHON = DOCKER_DIR / "compat-python.sh"
CASHPILOT_CLI = DOCKER_DIR / "cashpilot-cli.sh"
RUST_ENTRYPOINT = DOCKER_DIR / "entrypoint.sh"

UNRAID_POLICY_CMD = (
    "import sys; from app.socket_policy import policy, digest; "
    "sys.stdout.write(policy()); "
    "print('Proxy policy fingerprint:', digest(), file=sys.stderr)"
)


def _make_stub(path: Path, body: str) -> None:
    path.write_text(f"#!/bin/sh\n{body}\n")
    path.chmod(0o755)


def test_compat_python_forwards_owner_migrate_argv_exit_and_stderr(tmp_path: Path) -> None:
    """Q2: python -m app.owner_migrate forwards exact argv, exit code, and stderr."""
    worker = tmp_path / "cashpilot-worker"
    argv_log = tmp_path / "argv.txt"
    _make_stub(
        worker,
        f'printf "%s\\n" "$@" > "{argv_log}"\n'
        'echo "migrate-owners: not implemented in this build yet; volumes not changed" >&2\n'
        "exit 42",
    )
    res = subprocess.run(
        ["/bin/sh", str(COMPAT_PYTHON), "-m", "app.owner_migrate", "--flag", "val with space"],
        env={"PATH": os.environ["PATH"], "CP_WORKER_BIN": str(worker)},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 42
    assert "not implemented in this build yet; volumes not changed" in res.stderr
    assert argv_log.read_text().splitlines() == ["migrate-owners", "--flag", "val with space"]


def test_compat_python_forwards_socket_policy_and_users(tmp_path: Path) -> None:
    worker = tmp_path / "cashpilot-worker"
    server = tmp_path / "cashpilot-server"
    _make_stub(worker, 'printf "worker:%s\\n" "$*"')
    _make_stub(server, 'printf "server:%s\\n" "$*"')

    res = subprocess.run(
        ["/bin/sh", str(COMPAT_PYTHON), "-m", "app.socket_policy", "--passes", "2"],
        env={"PATH": os.environ["PATH"], "CP_WORKER_BIN": str(worker)},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0
    assert res.stdout.strip() == "worker:policy compose-patch --passes 2"

    res_users = subprocess.run(
        ["/bin/sh", str(COMPAT_PYTHON), "-m", "app.users", "list"],
        env={"PATH": os.environ["PATH"], "CP_SERVER_BIN": str(server)},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_users.returncode == 0
    assert res_users.stdout.strip() == "server:users list"


def test_compat_python_exact_unraid_c_and_refuses_one_char_variant(tmp_path: Path) -> None:
    """Q4: exact 3.7 Unraid -c string is forwarded; a 1-char variant is refused."""
    worker = tmp_path / "cashpilot-worker"
    _make_stub(worker, 'printf "unraid:%s\\n" "$*"')

    ok = subprocess.run(
        ["/bin/sh", str(COMPAT_PYTHON), "-c", UNRAID_POLICY_CMD],
        env={"PATH": os.environ["PATH"], "CP_WORKER_BIN": str(worker)},
        capture_output=True,
        text=True,
        check=False,
    )
    assert ok.returncode == 0, ok.stderr
    assert ok.stdout.strip() == "unraid:policy render --unraid-stderr"

    # One-character variant (trailing space or changed character) MUST be refused.
    for variant in (
        UNRAID_POLICY_CMD + " ",
        UNRAID_POLICY_CMD.replace("digest()", "digest( )"),
        "import os; os.system('id')",
    ):
        bad = subprocess.run(
            ["/bin/sh", str(COMPAT_PYTHON), "-c", variant],
            env={"PATH": os.environ["PATH"], "CP_WORKER_BIN": str(worker)},
            capture_output=True,
            text=True,
            check=False,
        )
        assert bad.returncode != 0, f"variant unexpectedly succeeded: {variant!r}"
        assert "Supported compatibility invocations" in bad.stderr


def test_compat_python_refuses_unknown_module_or_script(tmp_path: Path) -> None:
    worker = tmp_path / "cashpilot-worker"
    _make_stub(worker, "exit 0")
    for args in (["-m", "http.server"], ["-m", "app.unknown"], ["script.py"], []):
        res = subprocess.run(
            ["/bin/sh", str(COMPAT_PYTHON), *args],
            env={"PATH": os.environ["PATH"], "CP_WORKER_BIN": str(worker)},
            capture_output=True,
            text=True,
            check=False,
        )
        assert res.returncode != 0
        assert "Supported compatibility invocations" in res.stderr


def test_cashpilot_cli_alias_dispatches_to_available_binary(tmp_path: Path) -> None:
    server = tmp_path / "cashpilot-server"
    worker = tmp_path / "cashpilot-worker"
    _make_stub(server, 'printf "srv:%s\\n" "$*"')
    _make_stub(worker, 'printf "wrk:%s\\n" "$*"')

    res_srv = subprocess.run(
        ["/bin/sh", str(CASHPILOT_CLI), "check", "--json"],
        env={
            "PATH": os.environ["PATH"],
            "CP_SERVER_BIN": str(server),
            "CP_WORKER_BIN": str(tmp_path / "missing"),
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_srv.returncode == 0
    assert res_srv.stdout.strip() == "srv:check --json"

    res_wrk = subprocess.run(
        ["/bin/sh", str(CASHPILOT_CLI), "check", "--json"],
        env={
            "PATH": os.environ["PATH"],
            "CP_SERVER_BIN": str(tmp_path / "missing"),
            "CP_WORKER_BIN": str(worker),
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_wrk.returncode == 0
    assert res_wrk.stdout.strip() == "wrk:check --json"


def test_rust_docker_entrypoint_uses_setpriv_and_custom_dirs(tmp_path: Path) -> None:
    data_dir = tmp_path / "data"
    fleet_dir = tmp_path / "fleet"
    data_dir.mkdir()
    fleet_dir.mkdir()
    data_dir.chmod(0o755)

    log_file = tmp_path / "calls.log"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_stub(bin_dir / "id", "echo 0")
    _make_stub(bin_dir / "chown", f'echo "chown $*" >> "{log_file}"')
    _make_stub(bin_dir / "find", f'echo "find $*" >> "{log_file}"')
    _make_stub(bin_dir / "setpriv", f'echo "setpriv $*" >> "{log_file}"')

    res = subprocess.run(
        ["/bin/sh", str(RUST_ENTRYPOINT), "/app/cashpilot-server", "--disposable"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "CASHPILOT_DATA_DIR": str(data_dir),
            "CASHPILOT_FLEET_DIR": str(fleet_dir),
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    calls = log_file.read_text()
    assert f"chown 1000:0 {data_dir}" in calls
    assert f"chown 1000:0 {fleet_dir}" in calls
    assert stat.S_IMODE(data_dir.stat().st_mode) == 0o700
    assert "setpriv --reuid=1000 --regid=0 --clear-groups -- /app/cashpilot-server --disposable" in calls
