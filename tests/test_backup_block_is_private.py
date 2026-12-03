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
FAKE_DOCKER_BIN = r"""#!/usr/bin/env bash
case "$1" in
  inspect) echo cashpilot-image; exit 0;;
  run)
    script="${@: -1}"
    script="${script//\/backup/$FAKE_BACKUP}"
    script="${script//\/data/$FAKE_DATA}"
    exec sh -c "stat() { echo 0:0; }; chown() { :; }; $script";;
  compose) [ "$2" = up ] && echo "compose up ran"; exit 0;;
  *) exit 0;;
esac
"""


def _restore_block() -> str:
    text = PAGE.read_text(encoding="utf-8")
    restore = text[text.index("## Restore") :]
    block = next(b for b in re.findall(r"```bash\n(.*?)```", restore, re.S) if ".identity_key.restore" in b)
    return block


def _run_restore(tmp_path: Path, backup: Path, data: Path) -> subprocess.CompletedProcess:
    for p in (backup, data):
        assert "/data" not in str(p) and "/backup" not in str(p), "the stand-in rewrites those paths"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    fake = bin_dir / "docker"
    fake.write_text(FAKE_DOCKER_BIN)
    fake.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        "OUT": str(backup),
        "FAKE_BACKUP": str(backup),
        "FAKE_DATA": str(data),
    }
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
