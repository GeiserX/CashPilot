"""The browser check uses its own Chrome profile and preserves its result during cleanup."""

from __future__ import annotations

import errno
import os
import shutil
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager, nullcontext
from pathlib import Path

import pytest

CHECK = Path(__file__).resolve().parents[1] / "scripts" / "ui_check.sh"


@contextmanager
def _chrome_temp_dir():
    # Chrome children can still write directly to TMPDIR after ui_check.sh
    # has removed its own work directory. Retry only that race.
    parent = tempfile.mkdtemp(prefix="cp-")
    try:
        yield parent
    finally:
        for delay in (0.1, 0.3, 1):
            try:
                shutil.rmtree(parent)
                break
            except OSError as exc:
                if exc.errno != errno.ENOTEMPTY:
                    raise
                time.sleep(delay)
        else:
            shutil.rmtree(parent)


@pytest.mark.parametrize("persistent", [False, True])
def test_outer_cleanup_handles_late_chrome_writes(tmp_path, monkeypatch, persistent):
    # Leave persistent failures inside pytest's own cleanup scope.
    monkeypatch.setattr(tempfile, "tempdir", str(tmp_path))
    delays = []
    monkeypatch.setattr(time, "sleep", delays.append)
    rmdir = os.rmdir
    attempts = 0

    def late_write(path, **kwargs):
        nonlocal attempts
        if path == parent:
            attempts += 1
            # Write after rmtree scanned the directory but before the real rmdir.
            if attempts == 1 or persistent:
                (Path(parent) / "late-write").touch()
        rmdir(path, **kwargs)

    expected = pytest.raises(OSError) if persistent else nullcontext()
    with expected as error, _chrome_temp_dir() as parent:
        monkeypatch.setattr(os, "rmdir", late_write)
    if persistent:
        assert error.value.errno == errno.ENOTEMPTY
        assert attempts == 4 and delays == [0.1, 0.3, 1]
    else:
        assert attempts == 2 and delays == [0.1]
        assert not Path(parent).exists()


def test_waits_for_private_chrome_port():
    """An inherited debug port must never receive even the readiness probe."""
    if not shutil.which("node") and not os.environ.get("CI"):
        pytest.skip("Node is unavailable")
    probe = r"""
    curl() {
      if [[ "${!#}" == "http://127.0.0.1:$OCCUPIED_PORT/json/version" ]]; then
        echo "probed inherited port" >&2
        exit 73
      fi
      command curl "$@"
    }
    source "$0" --hint-sanitizer
    """
    with socket.socket() as occupied, _chrome_temp_dir() as parent:
        occupied.bind(("127.0.0.1", 0))
        occupied.listen()
        port = str(occupied.getsockname()[1])
        env = {**os.environ, "TMPDIR": parent, "OCCUPIED_PORT": port, "CHROME_DEBUG_PORT": port}
        result = subprocess.run(
            ["bash", "-c", probe, str(CHECK)], env=env, capture_output=True, text=True, timeout=90, check=False
        )
        if result.returncode == 2 and "No Chrome/Chromium" in result.stderr and not os.environ.get("CI"):
            pytest.skip("Chrome is unavailable")
        assert result.returncode == 0, result.stderr


# Only intercept the wrapper's rm, never Chrome's own commands. Recreate the
# directory as if a child wrote to the profile during removal. Return a code
# distinct from the browser's 1 so a masked failure is visible too.
RUN = r"""
rm() {
  local target=${!#}
  printf '%s\n' "$target" >> "$ATTEMPTS"
  if [[ "$PERSIST" == 1 || $(wc -l < "$ATTEMPTS") -eq 1 ]]; then
    mkdir -p "$target/profile/Default"
    echo "Directory not empty" >&2
    return 73
  fi
  command rm "$@"
}
source "$0" "$1"
"""


@pytest.mark.parametrize("broken", [False, True])
@pytest.mark.parametrize("persistent", [False, True])
def test_profile_cleanup_preserves_browser_failures(tmp_path, broken, persistent):
    if not shutil.which("node") and not os.environ.get("CI"):
        pytest.skip("Node is unavailable")
    page = "data:text/html,<title>test</title>"
    if broken:
        page += "<script>throw new Error('broken input')</script>"
    attempts = tmp_path / "attempts"
    # Chrome builds Unix socket names under TMPDIR on Linux. The nested
    # pytest case path can exhaust the socket path limit before Chrome starts.
    # Keep the attempt log in tmp_path and give Chrome a short private root.
    with _chrome_temp_dir() as parent:
        sibling = Path(parent) / "unrelated"
        sibling.touch()
        env = {**os.environ, "TMPDIR": parent, "ATTEMPTS": str(attempts), "PERSIST": str(int(persistent))}
        result = subprocess.run(
            ["bash", "-c", RUN, str(CHECK), page], env=env, capture_output=True, text=True, timeout=90, check=False
        )
        if result.returncode == 2 and "No Chrome/Chromium" in result.stderr and not os.environ.get("CI"):
            pytest.skip("Chrome is unavailable")
        assert ("broken input" if broken else "js_errors     : 0") in result.stdout, result
        expected = 1 if broken else (2 if persistent else 0)
        assert result.returncode == expected, result
        targets = attempts.read_text().splitlines()
        assert len(set(targets)) == 1 and Path(targets[0]).parent == Path(parent)
        assert sibling.exists()
        if persistent:
            assert len(targets) == 4
            assert "Could not remove" in result.stderr and targets[0] in result.stderr
        else:
            assert 2 <= len(targets) <= 4
            assert not Path(targets[0]).exists()
            assert "Directory not empty" not in result.stderr
    # The outer directory also reclaims deliberately persistent failures.
    assert not Path(parent).exists()
