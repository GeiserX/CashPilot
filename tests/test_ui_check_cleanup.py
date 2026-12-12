"""A late Chrome profile write must not replace the result of the browser check."""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
from pathlib import Path

import pytest

CHECK = Path(__file__).resolve().parents[1] / "scripts" / "ui_check.sh"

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
    with tempfile.TemporaryDirectory(prefix="cp-") as parent:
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
