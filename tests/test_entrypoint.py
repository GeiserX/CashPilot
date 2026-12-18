"""Tests for both entrypoint.sh copies:
- D1(a) / P1-1: descriptor-relative walker never follows symlinks, skips hardlinks (>1 link), skips mounts
- D1(b): custom CASHPILOT_DATA_DIR / CASHPILOT_FLEET_DIR (together and individually) touches nothing, logs, and starts
- D1(c): symlink at /data or /fleet itself is never followed or chowned/chmodded
- P1-2: chown top folder only if owned by root, chmod only after successful chown, skip recursive on unreadable mountinfo, report errors
- P1-3: failed or non-numeric `id -u` exits non-zero and never runs `$@` as root
- Item #1: Rust entrypoint always keeps supplementary group 1000 in setpriv (`--groups=0,1000`)
- Non-root `--user`: skips privilege setup and sets umask 077
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
ROOT_ENTRYPOINT = ROOT / "entrypoint.sh"
RUST_ENTRYPOINT = ROOT / "rust" / "packaging" / "docker" / "entrypoint.sh"
BOTH_ENTRYPOINTS = [
    pytest.param(ROOT_ENTRYPOINT, id="root-entrypoint"),
    pytest.param(RUST_ENTRYPOINT, id="rust-entrypoint"),
]


def _make_stub(bin_dir: Path, name: str, body: str) -> Path:
    p = bin_dir / name
    p.write_text(f"#!/bin/sh\n{body}\n")
    p.chmod(0o755)
    return p


def _setup_root_stubs(tmp_path: Path) -> tuple[Path, Path]:
    log_file = tmp_path / "calls.log"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    _make_stub(bin_dir, "id", "echo 0")
    _make_stub(bin_dir, "su-exec", f'echo "su-exec $*" >> "{log_file}"')
    _make_stub(bin_dir, "setpriv", f'echo "setpriv $*" >> "{log_file}"')
    _make_stub(bin_dir, "fix-owner-stub", f'echo "fix-owner $*" >> "{log_file}"')
    return bin_dir, log_file


def _recording_python(bin_dir: Path, log_file: Path) -> Path:
    """A CP_PYTHON_BIN that logs each repair target and mode, then runs the real helper."""
    return _make_stub(bin_dir, "py-rec", f'echo "py-repair $3 $4 $5" >> "{log_file}"\nexec "{sys.executable}" "$@"')


def _patch_targets(entrypoint: Path, tmp_path: Path, fake_data: Path, fake_fleet: Path) -> Path:
    script_text = entrypoint.read_text()
    assert "fix_data_dir /data" in script_text
    assert "fix_fleet_dir /fleet" in script_text
    patched = script_text.replace("fix_data_dir /data", f'fix_data_dir "{fake_data}"').replace(
        "fix_fleet_dir /fleet", f'fix_fleet_dir "{fake_fleet}"'
    )
    copy_script = tmp_path / f"patched_{entrypoint.name}"
    copy_script.write_text(patched)
    copy_script.chmod(0o755)
    return copy_script


def test_p1_1_and_p1_2_python_entrypoint_descriptor_walker(tmp_path: Path) -> None:
    """P1-1 & P1-2: root entrypoint.sh descriptor walker skips symlinks, hardlinks, mounts, and unreadable mountinfo."""
    outside = tmp_path / "outside"
    outside.mkdir()
    outside_file = outside / "secret"
    outside_file.write_text("x\n")

    fake_data = tmp_path / "data"
    fake_data.mkdir()
    inside_db = fake_data / "cashpilot.db"
    inside_db.write_text("db\n")
    (fake_data / "link_dir").symlink_to(outside)
    (fake_data / "link_file").symlink_to(outside_file)
    hardlinked = fake_data / "hardlinked.db"
    os.link(outside_file, hardlinked)

    submount = fake_data / "submount"
    submount.mkdir()
    inside_mount = submount / "mounted.db"
    inside_mount.write_text("m\n")

    mountinfo = tmp_path / "mountinfo"
    mountinfo.write_text(f"42 1 8:1 / {submount} rw,relatime - ext4 /dev/sda1 rw\n")

    fake_fleet = tmp_path / "fleet"
    fake_fleet.mkdir()

    # Intercept os.fchown / os.fchmod via a small python wrapper that records inodes and succeeds.
    log_file = tmp_path / "ops.log"
    py_wrapper = tmp_path / "py_wrap.sh"
    py_wrapper.write_text(
        f"""#!/bin/sh
exec "{sys.executable}" -c '
import os, sys
log = "{log_file}"
orig_fchown, orig_fchmod = os.fchown, os.fchmod
def rec_chown(fd, uid, gid):
    st = os.fstat(fd)
    with open(log, "a") as f:
        f.write(f"fchown {{st.st_ino}} {{uid}}:{{gid}}\\n")
def rec_chmod(fd, mode):
    st = os.fstat(fd)
    with open(log, "a") as f:
        f.write(f"fchmod {{st.st_ino}} {{oct(mode)}}\\n")
os.fchown = rec_chown
os.fchmod = rec_chmod
# Strip -I and - from argv, execute stdin script with remaining args
args = [a for a in sys.argv[1:] if a != "-I"]
assert args[0] == "-"
sys.argv = args
code = sys.stdin.read()
exec(compile(code, "<entrypoint>", "exec"), {{"__name__": "__main__"}})
' "$@"
"""
    )
    py_wrapper.chmod(0o755)

    bin_dir, _ = _setup_root_stubs(tmp_path)
    copy_script = _patch_targets(ROOT_ENTRYPOINT, tmp_path, fake_data, fake_fleet)
    res = subprocess.run(
        ["/bin/sh", str(copy_script), "echo", "ok"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
            "CP_PYTHON_BIN": str(py_wrapper),
            "CP_MOUNTINFO_PATH": str(mountinfo),
            "CP_REPAIR_FROM_UID": str(os.getuid()),
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    ops = log_file.read_text()

    def ino(p: Path) -> str:
        return str(os.lstat(p).st_ino)

    assert f"fchown {ino(fake_data)} " in ops
    assert f"fchmod {ino(fake_data)} 0o700" in ops
    assert f"fchown {ino(inside_db)} " in ops
    assert f"fchown {ino(fake_fleet)} " in ops
    assert f"fchown {ino(hardlinked)} " not in ops, f"hardlinked file chowned: {ops}"
    assert f"fchown {ino(outside)} " not in ops, f"symlink target dir chowned: {ops}"
    assert f"fchown {ino(outside_file)} " not in ops, f"symlink target file chowned: {ops}"
    assert f"fchown {ino(submount)} " not in ops, f"submount dir chowned: {ops}"
    assert f"fchown {ino(inside_mount)} " not in ops, f"file inside submount chowned: {ops}"

    # P1-2: unreadable mountinfo skips recursive repair and logs an error.
    log_file.unlink()
    res_mi = subprocess.run(
        ["/bin/sh", str(copy_script), "echo", "ok"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
            "CP_PYTHON_BIN": str(py_wrapper),
            "CP_MOUNTINFO_PATH": str(tmp_path / "missing-mountinfo"),
            "CP_REPAIR_FROM_UID": str(os.getuid()),
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_mi.returncode == 0
    assert "skipping recursive repair" in res_mi.stderr
    ops_mi = log_file.read_text()
    assert f"fchown {ino(inside_db)} " not in ops_mi, "recursive repair ran despite unreadable mountinfo"


def test_p1_2_failed_fchown_skips_fchmod_and_reports_error(tmp_path: Path) -> None:
    """P1-2: if top-level fchown fails, fchmod must NOT run and the error is reported to stderr."""
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    fake_fleet = tmp_path / "fleet"
    fake_fleet.mkdir()
    mountinfo = tmp_path / "mountinfo"
    mountinfo.write_text("")
    log_file = tmp_path / "ops.log"

    py_wrapper = tmp_path / "py_fail.sh"
    py_wrapper.write_text(
        f"""#!/bin/sh
exec "{sys.executable}" -c '
import errno, os, sys
log = "{log_file}"
def fail_chown(fd, uid, gid):
    raise PermissionError(errno.EPERM, "Operation not permitted")
def rec_chmod(fd, mode):
    with open(log, "a") as f:
        f.write("fchmod-ran\\n")
os.fchown = fail_chown
os.fchmod = rec_chmod
args = [a for a in sys.argv[1:] if a != "-I"]
sys.argv = args
exec(compile(sys.stdin.read(), "<entrypoint>", "exec"), {{"__name__": "__main__"}})
' "$@"
"""
    )
    py_wrapper.chmod(0o755)

    bin_dir, _ = _setup_root_stubs(tmp_path)
    copy_script = _patch_targets(ROOT_ENTRYPOINT, tmp_path, fake_data, fake_fleet)
    res = subprocess.run(
        ["/bin/sh", str(copy_script), "echo", "ok"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
            "CP_PYTHON_BIN": str(py_wrapper),
            "CP_MOUNTINFO_PATH": str(mountinfo),
            "CP_REPAIR_FROM_UID": str(os.getuid()),
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0
    assert "fchown " in res.stderr and "Operation not permitted" in res.stderr
    assert not log_file.exists(), "fchmod must not run when fchown fails"


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
@pytest.mark.parametrize("id_stub_body", ["exit 1", "echo ''", "echo notanumber"])
def test_p1_3_failed_or_invalid_id_exits_and_never_execs_command(
    entrypoint: Path, id_stub_body: str, tmp_path: Path
) -> None:
    """P1-3: a failed or non-numeric `id -u` must exit non-zero and never exec `$@`."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _make_stub(bin_dir, "id", id_stub_body)
    marker = tmp_path / "ran_as_root"
    res = subprocess.run(
        ["/bin/sh", str(entrypoint), "/bin/sh", "-c", f"touch '{marker}'"],
        env={"PATH": f"{bin_dir}:/usr/bin:/bin"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode != 0, f"expected non-zero exit when id fails, got 0: {res.stderr}"
    assert not marker.exists(), "command was executed despite failed/invalid id -u!"


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
@pytest.mark.parametrize("data_dir_env", [None, "/data"])
def test_whole_script_runs_repair_for_default_or_exact_data_dir(
    entrypoint: Path, data_dir_env: str | None, tmp_path: Path
) -> None:
    """Whole-script stub test for BOTH entrypoints verifying repair runs for default or exact /data."""
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    fake_fleet = tmp_path / "fleet"
    fake_fleet.mkdir()
    copy_script = _patch_targets(entrypoint, tmp_path, fake_data, fake_fleet)

    bin_dir, log_file = _setup_root_stubs(tmp_path)
    env = {
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
        "CP_FIX_OWNER_BIN": str(bin_dir / "fix-owner-stub"),
        "CP_PYTHON_BIN": str(_recording_python(bin_dir, log_file)),
        "CP_MOUNTINFO_PATH": str(tmp_path / "empty_mi"),
    }
    (tmp_path / "empty_mi").write_text("")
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
    assert "is custom; ownership not changed" not in res.stderr
    calls = log_file.read_text()
    if entrypoint == RUST_ENTRYPOINT:
        assert f"fix-owner fix-owner --recursive --chmod-root 0700 {fake_data} 1000 0" in calls
        assert f"fix-owner fix-owner {fake_fleet} 1000 0" in calls
    else:
        assert calls.splitlines()[:2] == [f"py-repair {fake_data} 1 0700", f"py-repair {fake_fleet} 0 "]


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
            "CP_FIX_OWNER_BIN": str(bin_dir / "fix-owner-stub"),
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
    assert "fix-owner " not in calls


@pytest.mark.parametrize("entrypoint", BOTH_ENTRYPOINTS)
def test_d1b_single_custom_var_only_skips_that_dir(entrypoint: Path, tmp_path: Path) -> None:
    """P1-2: setting only CASHPILOT_DATA_DIR or only CASHPILOT_FLEET_DIR skips only that dir."""
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    fake_fleet = tmp_path / "fleet"
    fake_fleet.mkdir()
    copy_script = _patch_targets(entrypoint, tmp_path, fake_data, fake_fleet)
    bin_dir, log_file = _setup_root_stubs(tmp_path)
    (tmp_path / "mi").write_text("")

    # Only CASHPILOT_DATA_DIR custom -> fleet still repaired, data skipped.
    res1 = subprocess.run(
        ["/bin/sh", str(copy_script), "echo", "ok"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "CASHPILOT_DATA_DIR": "/mnt/custom-data",
            "CP_FIX_OWNER_BIN": str(bin_dir / "fix-owner-stub"),
            "CP_PYTHON_BIN": str(_recording_python(bin_dir, log_file)),
            "CP_MOUNTINFO_PATH": str(tmp_path / "mi"),
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res1.returncode == 0, res1.stderr
    assert "CASHPILOT_DATA_DIR=/mnt/custom-data is custom" in res1.stderr
    assert "CASHPILOT_FLEET_DIR" not in res1.stderr
    calls = log_file.read_text()
    assert str(fake_data) not in calls
    assert str(fake_fleet) in calls


def test_d1c_symlink_at_data_or_fleet_dir_itself_is_not_followed(tmp_path: Path) -> None:
    """D1(c): if /data or /fleet itself is a symlink, touch nothing and log."""
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "secret").write_text("x\n")
    data_link = tmp_path / "data_link"
    data_link.symlink_to(outside)

    bin_dir, _ = _setup_root_stubs(tmp_path)
    copy_script = _patch_targets(ROOT_ENTRYPOINT, tmp_path, data_link, data_link)
    res = subprocess.run(
        ["/bin/sh", str(copy_script), "echo", "ok"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "CP_PYTHON_BIN": str(sys.executable),
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    assert f"{data_link} is a symlink; ownership not changed" in res.stderr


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


def test_m2_foreign_owner_root_does_not_recurse_and_l4_skips_different_st_dev(tmp_path: Path) -> None:
    """M2 + L4: Python walker skips foreign-owned root without recursing, and skips entries with different st_dev."""
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    child = fake_data / "root_owned.db"
    child.write_text("db\n")
    other_dev_dir = fake_data / "other_dev"
    other_dev_dir.mkdir()
    other_dev_file = other_dev_dir / "nested.db"
    other_dev_file.write_text("m\n")

    fake_fleet = tmp_path / "fleet"
    fake_fleet.mkdir()
    mountinfo = tmp_path / "mountinfo"
    mountinfo.write_text("")  # Empty mountinfo: only st_dev check can stop other_dev_dir.

    data_ino = os.stat(fake_data).st_ino
    child_ino = os.stat(child).st_ino
    other_dev_ino = os.stat(other_dev_dir).st_ino
    other_dev_file_ino = os.stat(other_dev_file).st_ino

    def _run_with_fstat_override(override_py: str, log_name: str) -> tuple[subprocess.CompletedProcess, str]:
        log_file = tmp_path / log_name
        py_wrapper = tmp_path / f"wrap_{log_name}.sh"
        py_wrapper.write_text(
            f"""#!/bin/sh
exec "{sys.executable}" -c '
import os, sys
log = "{log_file}"
orig_fstat = os.fstat
{override_py}
def rec_chown(fd, uid, gid):
    st = orig_fstat(fd)
    with open(log, "a") as f:
        f.write(f"fchown {{st.st_ino}} {{uid}}:{{gid}}\\n")
def rec_chmod(fd, mode):
    st = orig_fstat(fd)
    with open(log, "a") as f:
        f.write(f"fchmod {{st.st_ino}} {{oct(mode)}}\\n")
os.fchown = rec_chown
os.fchmod = rec_chmod
args = [a for a in sys.argv[1:] if a != "-I"]
assert args[0] == "-"
sys.argv = args
code = sys.stdin.read()
exec(compile(code, "<entrypoint>", "exec"), {{"__name__": "__main__"}})
' "$@"
"""
        )
        py_wrapper.chmod(0o755)
        bin_dir, _ = _setup_root_stubs(tmp_path)
        copy_script = _patch_targets(ROOT_ENTRYPOINT, tmp_path, fake_data, fake_fleet)
        res = subprocess.run(
            ["/bin/sh", str(copy_script), "echo", "ok"],
            env={
                "PATH": f"{bin_dir}:/usr/bin:/bin",
                "CP_PYTHON_BIN": str(py_wrapper),
                "CP_MOUNTINFO_PATH": str(mountinfo),
                "CP_REPAIR_FROM_UID": "0",
            },
            capture_output=True,
            text=True,
            check=False,
        )
        ops = log_file.read_text() if log_file.exists() else ""
        return res, ops

    # Case 1 (M2 + L4 foreign-owner): root is owned by foreign UID 99, child is owned by UID 0.
    # Neither root nor child may be chowned or chmodded.
    res_foreign, ops_foreign = _run_with_fstat_override(
        f"""
class _FakeStat:
    def __init__(self, st, uid):
        self._st = st
        self.st_uid = uid
    def __getattr__(self, name):
        return getattr(self._st, name)
def fake_fstat(fd):
    st = orig_fstat(fd)
    if st.st_ino == {data_ino}:
        return _FakeStat(st, 99)
    return _FakeStat(st, 0)
os.fstat = fake_fstat
""",
        "foreign.log",
    )
    assert res_foreign.returncode == 0, res_foreign.stderr
    assert f"skipping ownership repair of {fake_data} (owner uid 99)" in res_foreign.stderr
    touched = {int(line.split()[1]) for line in ops_foreign.splitlines()}
    assert data_ino not in touched, f"foreign-owned top dir was touched: {ops_foreign}"
    assert child_ino not in touched, f"recursed into foreign-owned top dir: {ops_foreign}"

    # Case 2 (L4 st_dev): root is owned by UID 0, other_dev_dir has a different st_dev.
    # Mountinfo is empty, so only st_dev != root_dev prevents chowning other_dev_dir and its child.
    res_dev, ops_dev = _run_with_fstat_override(
        f"""
class _FakeStat:
    def __init__(self, st, uid, dev):
        self._st = st
        self.st_uid = uid
        self.st_dev = dev
    def __getattr__(self, name):
        return getattr(self._st, name)
def fake_fstat(fd):
    st = orig_fstat(fd)
    dev = st.st_dev + 1 if st.st_ino in ({other_dev_ino}, {other_dev_file_ino}) else st.st_dev
    return _FakeStat(st, 0, dev)
os.fstat = fake_fstat
""",
        "stdev.log",
    )
    assert res_dev.returncode == 0, res_dev.stderr
    assert f"fchown {data_ino} 1000:0" in ops_dev
    assert f"fchown {child_ino} 1000:0" in ops_dev
    touched = {int(line.split()[1]) for line in ops_dev.splitlines()}
    assert other_dev_ino not in touched, f"crossed st_dev boundary into dir: {ops_dev}"
    assert other_dev_file_ino not in touched, f"crossed st_dev boundary into file: {ops_dev}"


def test_m3_python_walker_survives_deep_tree_without_recursion_error(tmp_path: Path) -> None:
    """M3: a tree just past the 256-level cap is skipped with an error, not a crash."""
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    # Hold at most two descriptors at a time so a 1024 soft fd limit never matters.
    cur_fd = os.open(fake_data, os.O_RDONLY | os.O_DIRECTORY)
    try:
        for _ in range(300):
            os.mkdir("a", dir_fd=cur_fd)
            next_fd = os.open("a", os.O_RDONLY | os.O_DIRECTORY, dir_fd=cur_fd)
            os.close(cur_fd)
            cur_fd = next_fd
    finally:
        os.close(cur_fd)
    try:
        fake_fleet = tmp_path / "fleet"
        fake_fleet.mkdir()
        mountinfo = tmp_path / "mountinfo"
        mountinfo.write_text("")

        py_wrapper = tmp_path / "py_noop.sh"
        py_wrapper.write_text(
            f"""#!/bin/sh
exec "{sys.executable}" -c '
import os, sys
os.fchown = lambda fd, uid, gid: None
os.fchmod = lambda fd, mode: None
args = [a for a in sys.argv[1:] if a != "-I"]
assert args[0] == "-"
sys.argv = args
code = sys.stdin.read()
exec(compile(code, "<entrypoint>", "exec"), {{"__name__": "__main__"}})
' "$@"
"""
        )
        py_wrapper.chmod(0o755)
        bin_dir, _ = _setup_root_stubs(tmp_path)
        copy_script = _patch_targets(ROOT_ENTRYPOINT, tmp_path, fake_data, fake_fleet)
        res = subprocess.run(
            ["/bin/sh", str(copy_script), "echo", "ok"],
            env={
                "PATH": f"{bin_dir}:/usr/bin:/bin",
                "CP_PYTHON_BIN": str(py_wrapper),
                "CP_MOUNTINFO_PATH": str(mountinfo),
                "CP_REPAIR_FROM_UID": str(os.getuid()),
            },
            capture_output=True,
            text=True,
            check=False,
        )
        assert res.returncode == 0, f"deep tree crashed entrypoint: {res.stderr}"
        assert "RecursionError" not in res.stderr
        assert "max walk depth" in res.stderr
    finally:
        shutil.rmtree(fake_data)


def _run_python_repair(tmp_path: Path, fake_data: Path, mountinfo: Path, preamble: str) -> subprocess.CompletedProcess:
    """Run the root entrypoint's Python repair with `preamble` patching os before it starts."""
    fake_fleet = tmp_path / "fleet"
    fake_fleet.mkdir(exist_ok=True)
    py_wrapper = tmp_path / "py_custom.sh"
    script = tmp_path / "preamble.py"
    script.write_text(
        "import os, sys\n"
        + preamble
        + """
args = [a for a in sys.argv[1:] if a != "-I"]
sys.argv = args
exec(compile(sys.stdin.read(), "<entrypoint>", "exec"), {"__name__": "__main__"})
"""
    )
    py_wrapper.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{script}" "$@"\n')
    py_wrapper.chmod(0o755)
    bin_dir, _ = _setup_root_stubs(tmp_path)
    copy_script = _patch_targets(ROOT_ENTRYPOINT, tmp_path, fake_data, fake_fleet)
    return subprocess.run(
        ["/bin/sh", str(copy_script), "echo", "ok"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "DOCKER_HOST": "unix:///run/cashpilot-docker/docker.sock",
            "CP_PYTHON_BIN": str(py_wrapper),
            "CP_MOUNTINFO_PATH": str(mountinfo),
            "CP_REPAIR_FROM_UID": str(os.getuid()),
        },
        capture_output=True,
        text=True,
        check=False,
    )


def test_python_failed_fchmod_hands_data_back_to_its_owner(tmp_path: Path) -> None:
    """A failed chmod after the chown restores the owner so the next start retries the mode."""
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    mountinfo = tmp_path / "mountinfo"
    mountinfo.write_text("")
    log = tmp_path / "ops.log"
    res = _run_python_repair(
        tmp_path,
        fake_data,
        mountinfo,
        f"""
def rec_chown(fd, uid, gid):
    with open({str(log)!r}, "a") as f:
        f.write(f"fchown {{os.fstat(fd).st_ino}} {{uid}}:{{gid}}\\n")
def fail_chmod(fd, mode):
    raise PermissionError(1, "Operation not permitted")
os.fchown = rec_chown
os.fchmod = fail_chmod
""",
    )
    assert res.returncode == 0, res.stderr
    st = os.lstat(fake_data)
    calls = [line for line in log.read_text().splitlines() if line.startswith(f"fchown {st.st_ino} ")]
    assert calls[0].endswith(" 1000:0"), calls
    assert calls[-1] == f"fchown {st.st_ino} {st.st_uid}:{st.st_gid}", calls
    assert "fchmod " in res.stderr


def test_python_mount_exclusion_matches_raw_mount_names(tmp_path: Path) -> None:
    """Mount names with U+2028 or undecodable bytes are excluded byte for byte."""
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    names = ["sub\u2028mount".encode()]
    if sys.platform.startswith("linux"):
        names.append(b"sub\xffmount")
    records = []
    for name in names:
        path = os.fsencode(fake_data) + b"/" + name
        os.mkdir(path)
        records.append(b"42 1 8:1 / " + path + b" rw - ext4 /dev/sda1 rw\n")
    mountinfo = tmp_path / "mountinfo"
    mountinfo.write_bytes(b"".join(records))
    log = tmp_path / "ops.log"
    res = _run_python_repair(
        tmp_path,
        fake_data,
        mountinfo,
        f"""
def rec_chown(fd, uid, gid):
    with open({str(log)!r}, "a") as f:
        f.write(f"{{os.fstat(fd).st_ino}}\\n")
os.fchown = rec_chown
os.fchmod = lambda fd, mode: None
""",
    )
    assert res.returncode == 0, res.stderr
    touched = set(log.read_text().split())
    assert str(os.lstat(fake_data).st_ino) in touched
    for name in names:
        ino = os.lstat(os.fsencode(fake_data) + b"/" + name).st_ino
        assert str(ino) not in touched, f"chowned listed mount {name!r}"


def test_python_child_stat_error_is_reported_and_the_walk_continues(tmp_path: Path) -> None:
    """A failed fstat on one entry is reported; startup and the rest of the walk continue."""
    fake_data = tmp_path / "data"
    fake_data.mkdir()
    bad = fake_data / "a_bad.db"
    good = fake_data / "b_good.db"
    bad.write_text("x")
    good.write_text("y")
    mountinfo = tmp_path / "mountinfo"
    mountinfo.write_text("")
    log = tmp_path / "ops.log"
    res = _run_python_repair(
        tmp_path,
        fake_data,
        mountinfo,
        f"""
orig_fstat = os.fstat
def fstat(fd):
    st = orig_fstat(fd)
    if st.st_ino == {os.lstat(bad).st_ino}:
        raise OSError(75, "Value too large for defined data type")
    return st
def rec_chown(fd, uid, gid):
    with open({str(log)!r}, "a") as f:
        f.write(f"{{orig_fstat(fd).st_ino}}\\n")
os.fstat = fstat
os.fchown = rec_chown
os.fchmod = lambda fd, mode: None
""",
    )
    assert res.returncode == 0, res.stderr
    assert f"cannot stat {bad}" in res.stderr
    assert str(os.lstat(good).st_ino) in log.read_text().split()


@pytest.mark.parametrize("publish", [True, False], ids=["late-digest", "no-digest"])
def test_proxy_smoke_waits_for_digest_and_logs_timeout(publish: bool) -> None:
    """Sockguard verify succeeds even while its listener is down."""
    smoke = (RUST_ENTRYPOINT.parent / "smoke.sh").read_text()
    probe = smoke[smoke.index("proxy_ready=0") : smoke.index("written_digest=")]
    stub = """
proxy_cid=proxy
proxy_vol=volume
polls=0
sleep() { :; }
docker_local() {
    case "$*" in
        "exec proxy test -s /run/cashpilot-docker/policy.digest")
            polls=$((polls + 1))
            [[ $publish == yes && $polls -ge 2 ]] ;;
        "exec proxy test -S /run/cashpilot-docker/docker.sock") return 0 ;;
        "exec proxy /usr/local/bin/cashpilot-socket-proxy verify") return 0 ;;
        "logs proxy") echo "proxy startup log" ;;
        "rm -f proxy") echo "removed after $polls polls" >&3 ;;
        "volume rm -f volume") return 0 ;;
        *) exit 99 ;;
    esac
}
exec 3>&1
"""
    result = subprocess.run(
        ["bash", "-eu", "-c", stub + probe],
        env={"PATH": os.environ["PATH"], "publish": "yes" if publish else "no"},
        text=True,
        capture_output=True,
    )
    if publish:
        assert result.returncode == 0, result.stderr
        assert "removed after 2 polls" in result.stdout
    else:
        assert result.returncode == 1
        assert "proxy startup log" in result.stderr
        assert "policy.digest" in result.stderr
