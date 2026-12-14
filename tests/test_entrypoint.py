"""Tests for entrypoint.sh custom DATA_DIR / FLEET_DIR handling (§7 #13)."""

from __future__ import annotations

import os
import stat
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENTRYPOINT = ROOT / "entrypoint.sh"


def _make_stub(bin_dir: Path, name: str, body: str) -> None:
    p = bin_dir / name
    p.write_text(f"#!/bin/sh\n{body}\n")
    p.chmod(0o755)


def test_entrypoint_honours_custom_data_and_fleet_dirs(tmp_path: Path) -> None:
    """When running as root, entrypoint.sh chowns CASHPILOT_DATA_DIR and CASHPILOT_FLEET_DIR."""
    data_dir = tmp_path / "custom-data"
    fleet_dir = tmp_path / "custom-fleet"
    data_dir.mkdir()
    fleet_dir.mkdir()
    data_dir.chmod(0o755)

    log_file = tmp_path / "calls.log"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_stub(bin_dir, "id", "echo 0")
    _make_stub(bin_dir, "chown", f'echo "chown $*" >> "{log_file}"')
    _make_stub(bin_dir, "find", f'echo "find $*" >> "{log_file}"')
    _make_stub(bin_dir, "su-exec", f'echo "su-exec $*" >> "{log_file}"')

    env = {
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "CASHPILOT_DATA_DIR": str(data_dir),
        "CASHPILOT_FLEET_DIR": str(fleet_dir),
        "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
    }
    res = subprocess.run(
        ["/bin/sh", str(ENTRYPOINT), "echo", "ok"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    calls = log_file.read_text()
    assert f"chown cashpilot:root {data_dir}" in calls
    assert f"chown cashpilot:root {fleet_dir}" in calls
    assert f"find {data_dir} " in calls
    assert "chown cashpilot:root /data" not in calls
    assert "chown cashpilot:root /fleet" not in calls
    assert stat.S_IMODE(data_dir.stat().st_mode) == 0o700
    assert "su-exec cashpilot echo ok" in calls


def test_entrypoint_skips_privilege_setup_when_non_root(tmp_path: Path) -> None:
    """Under --user (non-root), entrypoint.sh sets umask 077 and execs directly."""
    out = tmp_path / "umask.txt"
    env = {"PATH": os.environ["PATH"]}
    res = subprocess.run(
        ["/bin/sh", str(ENTRYPOINT), "/bin/sh", "-c", f"umask > '{out}'"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    assert out.read_text().strip() == "0077"
