"""Tests for both entrypoint.sh copies:
- D1(a): symlink inside /data is never followed or chowned (`find -P ... ! -type l`, `chown -h`)
- D1(b): custom CASHPILOT_DATA_DIR / CASHPILOT_FLEET_DIR touches nothing, logs one line, and starts
- D1(c): symlink at /data or /fleet itself is never followed or chowned/chmodded
- Item #1: Rust entrypoint always keeps supplementary group 1000 in setpriv (`--groups=0,1000`)
- Non-root `--user`: skips privilege setup and sets umask 077
"""

from __future__ import annotations

import os
import re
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
    bin_dir.mkdir(exist_ok=True)
    _make_stub(bin_dir, "id", "echo 0")
    _make_stub(bin_dir, "chown", f'echo "chown $*" >> "{log_file}"')
    _make_stub(bin_dir, "chmod", f'echo "chmod $*" >> "{log_file}"')
    _make_stub(bin_dir, "find", f'echo "find $*" >> "{log_file}"')
    _make_stub(bin_dir, "su-exec", f'echo "su-exec $*" >> "{log_file}"')
    _make_stub(bin_dir, "setpriv", f'echo "setpriv $*" >> "{log_file}"')
    return bin_dir, log_file


def _extract_shell_func(script: Path, func_name: str) -> str:
    text = script.read_text()
    m = re.search(rf"(?ms)^{re.escape(func_name)}\(\) \{{.*?\n\}}", text)
    assert m is not None, f"{func_name}() not found in {script}"
    return m.group(0)


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
def test_d1a_symlink_inside_data_dir_is_not_followed_or_chowned(entrypoint: Path, tmp_path: Path) -> None:
    """D1(a): /data/link -> /etc must never chown /data/link or anything under /etc."""
    outside_etc = tmp_path / "fake_etc"
    outside_etc.mkdir()
    outside_file = outside_etc / "passwd"
    outside_file.write_text("root:x:0:0\n")

    fake_data = tmp_path / "fake_data"
    fake_data.mkdir()
    inside_db = fake_data / "cashpilot.db"
    inside_db.write_text("db\n")
    (fake_data / "link").symlink_to(outside_etc)
    hardlink_target = outside_etc / "hardlink_target"
    hardlink_target.write_text("shared\n")
    hardlinked = fake_data / "hardlinked.db"
    os.link(hardlink_target, hardlinked)

    log_file = tmp_path / "chown.log"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_stub(bin_dir, "chown", f'echo "chown $*" >> "{log_file}"')
    _make_stub(bin_dir, "chmod", f'echo "chmod $*" >> "{log_file}"')

    # Run the real `find` from /usr/bin with `-user <current_uid>` so we test
    # the exact `find -P ... ! -type l` invocation from entrypoint.sh without root.
    func_src = _extract_shell_func(entrypoint, "fix_data_dir").replace("-user 0", f"-user {os.getuid()}")
    harness = tmp_path / "run_fix.sh"
    harness.write_text(f'#!/bin/sh\nset -eu\n{func_src}\nfix_data_dir "{fake_data}"\n')
    harness.chmod(0o755)

    res = subprocess.run(
        ["/bin/sh", str(harness)],
        env={"PATH": f"{bin_dir}:/usr/bin:/bin"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    calls = log_file.read_text()
    assert str(inside_db) in calls, f"expected regular file inside data dir to be chowned: {calls}"
    assert "chown -h " in calls, f"expected chown -h: {calls}"
    assert str(fake_data / "link") not in calls, f"symlink itself was chowned: {calls}"
    assert str(outside_etc) not in calls, f"symlink target dir was chowned: {calls}"
    assert str(outside_file) not in calls, f"file behind symlink was chowned: {calls}"
    assert str(hardlinked) not in calls, f"hardlinked file (-links > 1) was chowned: {calls}"


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
@pytest.mark.parametrize("data_dir_env", [None, "/data"])
def test_whole_script_runs_chown_and_find_for_default_or_exact_data_dir(
    entrypoint: Path, data_dir_env: str | None, tmp_path: Path
) -> None:
    """Round-3 Item #1: whole-script stub test for BOTH entrypoints verifying that
    `chown -h ... /data` and `find -P /data ...` run when CASHPILOT_DATA_DIR is
    unset or exactly `/data` (red if `[ "$DATA_DIR" = "/data" ]` is broken).
    """
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    fake_fleet = tmp_path / "fleet"
    fake_fleet.mkdir()

    # Preserve the entire entrypoint script verbatim (including the exact
    # `[ "$DATA_DIR" = "/data" ]` and `[ "$FLEET_DIR" = "/fleet" ]` guards),
    # redirecting only the target path arguments of `fix_data_dir` / `fix_fleet_dir`
    # so `[ ! -d "$target" ]` succeeds off Linux where /data doesn't exist.
    script_text = entrypoint.read_text()
    assert "fix_data_dir /data" in script_text
    assert "fix_fleet_dir /fleet" in script_text
    patched = script_text.replace("fix_data_dir /data", f'fix_data_dir "{fake_data}"').replace(
        "fix_fleet_dir /fleet", f'fix_fleet_dir "{fake_fleet}"'
    )
    copy_script = tmp_path / f"patched_{entrypoint.name}"
    copy_script.write_text(patched)
    copy_script.chmod(0o755)

    bin_dir, log_file = _setup_root_stubs(tmp_path)
    env = {
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
    }
    if data_dir_env is not None:
        env["CASHPILOT_DATA_DIR"] = data_dir_env

    res = subprocess.run(
        ["/bin/sh", str(copy_script), "echo", "ok"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    calls = log_file.read_text()
    assert "chown -h " in calls and str(fake_data) in calls, f"missing chown -h on data dir: {calls}"
    assert f"find -P {fake_data} " in calls, f"missing find -P on data dir: {calls}"
    assert str(fake_fleet) in calls, f"missing chown -h on fleet dir: {calls}"
    assert "is custom; ownership not changed" not in res.stderr


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
@pytest.mark.parametrize("custom_data", ["/mnt/user", "//", "/etc", "/data/../etc", "data"])
def test_d1b_custom_data_dir_touches_nothing_logs_and_starts(
    entrypoint: Path, custom_data: str, tmp_path: Path
) -> None:
    """D1(b): any CASHPILOT_DATA_DIR != /data touches nothing, logs one line, and starts."""
    bin_dir, log_file = _setup_root_stubs(tmp_path)
    res = subprocess.run(
        ["/bin/sh", str(entrypoint), "echo", "ok"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "CASHPILOT_DATA_DIR": custom_data,
            "CASHPILOT_FLEET_DIR": "/mnt/custom-fleet",
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    assert f"CASHPILOT_DATA_DIR={custom_data} is custom; ownership not changed" in res.stderr
    assert "CASHPILOT_FLEET_DIR=/mnt/custom-fleet is custom; ownership not changed" in res.stderr
    calls = log_file.read_text()
    assert "chown " not in calls, f"chown ran on custom dir: {calls}"
    assert "chmod " not in calls, f"chmod ran on custom dir: {calls}"
    assert "find " not in calls, f"find ran on custom dir: {calls}"


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
def test_d1c_symlink_at_data_or_fleet_dir_itself_is_not_followed(entrypoint: Path, tmp_path: Path) -> None:
    """D1(c): if /data or /fleet itself is a symlink, touch nothing and log."""
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "secret").write_text("x\n")
    data_link = tmp_path / "data_link"
    data_link.symlink_to(outside)

    bin_dir, log_file = _setup_root_stubs(tmp_path)
    func_data = _extract_shell_func(entrypoint, "fix_data_dir")
    func_fleet = _extract_shell_func(entrypoint, "fix_fleet_dir")
    harness = tmp_path / "run_sym.sh"
    harness.write_text(
        f'#!/bin/sh\nset -eu\n{func_data}\n{func_fleet}\nfix_data_dir "{data_link}"\nfix_fleet_dir "{data_link}"\n'
    )
    harness.chmod(0o755)

    res = subprocess.run(
        ["/bin/sh", str(harness)],
        env={"PATH": f"{bin_dir}:/usr/bin:/bin"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    assert f"{data_link} is a symlink; ownership not changed" in res.stderr
    assert not log_file.exists(), f"chown/chmod/find ran on symlink target: {log_file.read_text()}"


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
def test_entrypoint_skips_privilege_setup_when_non_root(entrypoint: Path, tmp_path: Path) -> None:
    """Under --user (non-root), entrypoint.sh sets umask 077 and execs directly.

    `id` is stubbed to a nonzero uid so a root pytest run never reaches the real
    ownership changes or the privilege drop."""
    out = tmp_path / "umask.txt"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_stub(bin_dir, "id", 'if [ "${1:-}" = "-u" ]; then echo 1000; else exec /usr/bin/id "$@"; fi')
    for name in ("chown", "chmod", "find", "setpriv", "su-exec", "gosu"):
        _make_stub(bin_dir, name, f'echo "unexpected {name} $*" >&2; exit 99')
    data_dir = tmp_path / "data"
    data_dir.mkdir()
    fleet_dir = tmp_path / "fleet"
    fleet_dir.mkdir()
    res = subprocess.run(
        ["/bin/sh", str(entrypoint), "/bin/sh", "-c", f"umask > '{out}'"],
        env={
            "PATH": f"{bin_dir}:{os.environ['PATH']}",
            "CASHPILOT_DATA_DIR": str(data_dir),
            "CASHPILOT_FLEET_DIR": str(fleet_dir),
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    assert out.read_text().strip() == "0077"


def test_rust_entrypoint_uses_setpriv_with_group_1000_and_no_new_privs(tmp_path: Path) -> None:
    """Item #1: setpriv must keep supplementary group 1000 for root:1000 0660 proxy socket."""
    bin_dir, log_file = _setup_root_stubs(tmp_path)
    home_out = tmp_path / "home.txt"
    _make_stub(
        bin_dir,
        "setpriv",
        f'echo "setpriv $*" >> "{log_file}"; echo "$HOME" > "{home_out}"',
    )
    res = subprocess.run(
        ["/bin/sh", str(RUST_ENTRYPOINT), "/app/cashpilot-worker", "--disposable"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "CASHPILOT_DATA_DIR": "/mnt/user",
            "CASHPILOT_FLEET_DIR": "/mnt/fleet",
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    calls = log_file.read_text()
    assert "--clear-groups" not in calls
    assert (
        "setpriv --no-new-privs --reuid=1000 --regid=0 --groups=0,1000 -- /app/cashpilot-worker --disposable" in calls
    ), f"unexpected setpriv args: {calls}"
    assert home_out.read_text().strip() == "/mnt/user"
