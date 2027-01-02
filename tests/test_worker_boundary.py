"""What the images ship: pinned bases, code the app cannot rewrite, private files."""

from __future__ import annotations

import pytest

_ROOT = __import__("pathlib").Path(__file__).resolve().parent.parent


@pytest.mark.parametrize("name", ["Dockerfile", "Dockerfile.worker"])
def test_app_code_and_catalog_are_not_owned_by_the_app_user(name):
    """The process runs as cashpilot; owning /app/app and /app/services let it rewrite them."""
    import re

    text = (_ROOT / name).read_text(encoding="utf-8")
    owned = re.findall(r"^COPY --chown=\S+ (?:app/|services/)\S*", text, re.M)
    assert not owned, f"{name} gives the app user its own code: {owned}"


@pytest.mark.parametrize("name", ["Dockerfile", "Dockerfile.worker"])
def test_every_base_image_is_pinned_by_digest(name):
    import re

    text = (_ROOT / name).read_text(encoding="utf-8")
    stages = re.findall(r"^FROM (\S+)", text, re.M)
    assert len(stages) == 3
    assert all("@sha256:" in ref for ref in stages), stages
    # uv comes from a FROM stage Dependabot reads, never a bare image in COPY --from.
    assert not re.search(r"^COPY --from=\S*[:/]", text, re.M)


def test_the_update_helper_is_pinned_by_digest():
    from app import orchestrator

    assert "@sha256:" in orchestrator.UPDATER_IMAGE


def test_entrypoint_sets_a_private_umask_before_any_exec():
    text = (_ROOT / "entrypoint.sh").read_text(encoding="utf-8")
    assert "umask 077" in text
    assert text.index("umask 077") < text.index("exec ")
    assert 'fix_data_dir "$1"' not in text or "0700" in text
    assert "os.fchmod(root_fd, chmod_root)" in text
    assert (
        "fix_data_dir() {" in text and "0700" in text[text.index("fix_data_dir() {") : text.index("fix_fleet_dir() {")]
    )


def _restore_block() -> str:
    """The entrypoint's descriptor-relative ownership repair helper."""
    text = (_ROOT / "entrypoint.sh").read_text(encoding="utf-8")
    start = text.index("_run_fd_repair() {")
    end = text.index("PYEOF\n}") + len("PYEOF\n}")
    return text[start:end]


def test_entrypoint_gives_restored_files_back_before_dropping_root():
    """Home Assistant restores an add-on's /data as root and never chowns it: the
    entrypoint hands root-owned folders and files back via a descriptor-relative
    walker before su-exec."""
    text = (_ROOT / "entrypoint.sh").read_text(encoding="utf-8")
    block = _restore_block()
    assert "O_NOFOLLOW" in block
    assert "st.st_dev != root_dev" in block
    assert "st.st_nlink == 1" in block
    assert "os.fchown(" in block
    assert "chown -R" not in block
    assert text.index("fix_data_dir /data") < text.index("exec su-exec")


def _run_restore(tmp_path, data, mountinfo=""):
    """Run the real descriptor-relative repair helper on a stand-in /data,
    owned by the test's user in place of root, with fchown recorded; returns
    what was handed back, relative to data."""
    import os
    import subprocess
    import sys

    record = tmp_path / "chowned"
    record.write_text("")
    info = tmp_path / "mountinfo"
    info.write_text(mountinfo)
    py_wrapper = tmp_path / "py_wrap.sh"
    py_wrapper.write_text(
        f"""#!/bin/sh
exec "{sys.executable}" -c '
import os, sys
record = "{record}"
def rec_chown(fd, uid, gid):
    st = os.fstat(fd)
    with open(record, "a") as fh:
        fh.write(f"{{st.st_ino}}\\n")
os.fchown = rec_chown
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
    script = _restore_block() + f'\n_run_fd_repair "{data}" 1 0700\n'
    subprocess.run(
        ["sh", "-eu", "-c", script],
        env={
            "PATH": "/usr/bin:/bin",
            "CP_PYTHON_BIN": str(py_wrapper),
            "CP_MOUNTINFO_PATH": str(info),
            "CP_REPAIR_FROM_UID": str(os.getuid()),
        },
        check=True,
    )
    chowned_inos = {int(line) for line in record.read_text().splitlines() if line.strip()}
    matched: set[str] = set()
    if os.lstat(data).st_ino in chowned_inos:
        matched.add(".")
    for root, dirs, files in os.walk(data, followlinks=False):
        for name in (*dirs, *files):
            full = os.path.join(root, name)
            if os.lstat(full).st_ino in chowned_inos:
                matched.add(os.path.relpath(full, data))
    return matched


def test_the_restore_line_skips_links(tmp_path):
    """Folders and single-link files are handed back; a symlink or a hard link to
    a file elsewhere is not."""
    import os

    data = tmp_path / "data"
    (data / "sub").mkdir(parents=True)
    (data / "cashpilot.db").write_text("db")
    (data / "sub" / ".fernet_key").write_text("k")
    outside = tmp_path / "outside"
    outside.write_text("not the app's")
    (data / "symlink").symlink_to(outside)
    os.link(outside, data / "hardlink")
    owned = _run_restore(tmp_path, data)
    assert owned == {".", "sub", "cashpilot.db", os.path.join("sub", ".fernet_key")}


def test_the_restore_line_skips_what_is_mounted_under_data(tmp_path):
    """A host file or folder bound in under /data is not the app's: neither the
    mount point nor anything below it is re-owned, whatever its device. The
    mount points come from mountinfo, each with its octal escapes decoded on its own."""
    data = tmp_path / "data"
    (data / "exports" / "deep").mkdir(parents=True)
    (data / "exports" / "deep" / "host.txt").write_text("h")
    (data / "with space").mkdir()
    (data / "new\nline" / "a").mkdir(parents=True)
    (data / "tls.key").write_text("host key")
    (data / "tls.key.bak").write_text("the app's")
    (data / "cashpilot.db").write_text("db")
    rows = [
        f"1 0 0:1 / {data} rw - ext4 /dev/sda1 rw",
        f"2 1 0:1 /srv/shared {data}/exports rw - ext4 /dev/sda1 rw",
        f"3 1 0:2 /srv/key {data}/tls.key rw - ext4 /dev/sdb1 rw",
        f"4 1 0:1 /srv/x {data}/with\\040space rw - ext4 /dev/sda1 rw",
        # A newline stays escaped in mountinfo, so it cannot split the list.
        f"5 1 0:1 /srv/y {data}/new\\012line rw - ext4 /dev/sda1 rw",
    ]
    owned = _run_restore(tmp_path, data, "\n".join(rows) + "\n")
    assert owned == {".", "cashpilot.db", "tls.key.bak"}, owned
    assert not any(p.startswith("exports") for p in owned)
