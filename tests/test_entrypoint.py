"""Tests for both entrypoint.sh copies: path validation (Finding #1 / Lead ruling #1),
allowlisted custom DATA_DIR / FLEET_DIR (§7 #13), and --user skip.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
ROOT_ENTRYPOINT = ROOT / "entrypoint.sh"
RUST_ENTRYPOINT = ROOT / "rust" / "packaging" / "docker" / "entrypoint.sh"
BOTH_ENTRYPOINTS = [
    pytest.param(ROOT_ENTRYPOINT, id="root-entrypoint"),
    pytest.param(RUST_ENTRYPOINT, id="rust-entrypoint"),
]


def _make_stub(bin_dir: Path, name: str, body: str) -> None:
    p = bin_dir / name
    p.write_text(f"#!/bin/sh\n{body}\n")
    p.chmod(0o755)


def _setup_root_stubs(tmp_path: Path) -> tuple[Path, Path]:
    log_file = tmp_path / "calls.log"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_stub(bin_dir, "id", "echo 0")
    _make_stub(bin_dir, "chown", f'echo "chown $*" >> "{log_file}"')
    _make_stub(bin_dir, "chmod", f'echo "chmod $*" >> "{log_file}"')
    _make_stub(bin_dir, "find", f'echo "find $*" >> "{log_file}"')
    _make_stub(bin_dir, "su-exec", f'echo "su-exec $*" >> "{log_file}"')
    _make_stub(bin_dir, "setpriv", f'echo "setpriv $*" >> "{log_file}"')
    return bin_dir, log_file


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
@pytest.mark.parametrize(
    "bad_path",
    [
        "//",
        "/",
        "/etc",
        "/etc/passwd",
        "/usr/local",
        "/app",
        "data",
        "/data/../etc",
        "/data/./sub",
        "/data/",
        "/outside/custom",
    ],
)
def test_entrypoint_refuses_unsafe_or_non_allowlisted_data_dir_and_chowns_nothing(
    entrypoint: Path, bad_path: str, tmp_path: Path
) -> None:
    """Lead ruling #1: unsafe/non-allowlisted CASHPILOT_DATA_DIR exits non-zero and chowns nothing."""
    bin_dir, log_file = _setup_root_stubs(tmp_path)
    env = {
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "CASHPILOT_DATA_DIR": bad_path,
        "CASHPILOT_FLEET_DIR": "/fleet",
        "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
    }
    res = subprocess.run(
        ["/bin/sh", str(entrypoint), "echo", "ok"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode != 0, f"{entrypoint.name} accepted bad DATA_DIR={bad_path!r}"
    assert "entrypoint:" in res.stderr
    assert not log_file.exists(), f"chown/find ran before refusal: {log_file.read_text()}"


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
@pytest.mark.parametrize("bad_fleet", ["//", "/", "/etc", "fleet", "/fleet/../etc", "/outside"])
def test_entrypoint_refuses_unsafe_fleet_dir_and_chowns_nothing(
    entrypoint: Path, bad_fleet: str, tmp_path: Path
) -> None:
    bin_dir, log_file = _setup_root_stubs(tmp_path)
    env = {
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "CASHPILOT_DATA_DIR": "/data",
        "CASHPILOT_FLEET_DIR": bad_fleet,
        "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
    }
    res = subprocess.run(
        ["/bin/sh", str(entrypoint), "echo", "ok"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode != 0, f"{entrypoint.name} accepted bad FLEET_DIR={bad_fleet!r}"
    assert not log_file.exists()


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
def test_entrypoint_accepts_default_data_and_allowlisted_custom_dir(
    entrypoint: Path, tmp_path: Path
) -> None:
    bin_dir, log_file = _setup_root_stubs(tmp_path)
    env = {
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "CASHPILOT_DATA_DIR": "/data",
        "CASHPILOT_FLEET_DIR": "/fleet",
        "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
    }
    res = subprocess.run(
        ["/bin/sh", str(entrypoint), "echo", "ok"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    calls = log_file.read_text()
    assert "find /data " in calls

    # Custom allowlisted dir (/mnt/cashpilot-data) passes validation; when not a
    # mount point on host macOS, skips recursive find with a warning.
    log_file.unlink()
    env_custom = {
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "CASHPILOT_DATA_DIR": "/mnt/cashpilot-data",
        "CASHPILOT_FLEET_DIR": "/mnt/cashpilot-fleet",
        "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
    }
    res2 = subprocess.run(
        ["/bin/sh", str(entrypoint), "echo", "ok"],
        env=env_custom,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res2.returncode == 0, res2.stderr
    calls2 = log_file.read_text()
    assert "/mnt/cashpilot-data" in calls2
    assert "find /mnt/cashpilot-data" not in calls2
    assert "skipping recursive chown" in res2.stderr


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
def test_entrypoint_skips_privilege_setup_when_non_root(entrypoint: Path, tmp_path: Path) -> None:
    """Under --user (non-root), entrypoint.sh sets umask 077 and execs directly."""
    out = tmp_path / "umask.txt"
    env = {"PATH": os.environ["PATH"]}
    res = subprocess.run(
        ["/bin/sh", str(entrypoint), "/bin/sh", "-c", f"umask > '{out}'"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    assert out.read_text().strip() == "0077"


def test_rust_entrypoint_uses_setpriv_with_no_new_privs_and_sets_home(tmp_path: Path) -> None:
    bin_dir, log_file = _setup_root_stubs(tmp_path)
    home_out = tmp_path / "home.txt"
    _make_stub(bin_dir, "setpriv", f'echo "setpriv $*" >> "{log_file}"; echo "$HOME" > "{home_out}"')
    res = subprocess.run(
        ["/bin/sh", str(RUST_ENTRYPOINT), "/app/cashpilot-server", "--disposable"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "CASHPILOT_DATA_DIR": "/data",
            "CASHPILOT_FLEET_DIR": "/fleet",
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    calls = log_file.read_text()
    assert "setpriv --no-new-privs --reuid=1000 --regid=0 --clear-groups -- /app/cashpilot-server --disposable" in calls
    assert home_out.read_text().strip() == "/data"
