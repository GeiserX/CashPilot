"""build.yml moves :MAJOR (for example :3) only to the newest release of that major.

Only a release run moves it. Release runs never overlap, so a release cannot
race another release; a build started by hand could, so it never moves :MAJOR.

A release run reads the release tags with ``git ls-remote``. A lookup that
fails must stop the build: read as "no releases yet", it would give :3 to an
older version. An empty answer from a lookup that worked is a first release of
the major, and that one does take :MAJOR.

These tests run the real ``resolve-tags`` script from build.yml with a stub
``git`` on PATH.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / ".github" / "workflows" / "build.yml"
RELEASE_RUN = "owner/repo/.github/workflows/release.yml@refs/heads/main"
HAND_RUN = "owner/repo/.github/workflows/build.yml@refs/heads/main"


def _script(version):
    doc = yaml.safe_load(BUILD.read_text(encoding="utf-8"))
    step = next(s for s in doc["jobs"]["resolve-tags"]["steps"] if s.get("id") == "tags")
    run = step["run"]
    assert "${{ inputs.version }}" in run
    return run.replace("${{ inputs.version }}", version)


def _resolve(tmp_path, version, tags=None, lookup_fails=False, caller=RELEASE_RUN):
    """Run resolve-tags as Actions does (bash -e). Returns (exit code, outputs, log)."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    git = bin_dir / "git"
    if lookup_fails:
        git.write_text("#!/bin/sh\nexit 128\n")
    else:
        lines = "".join(f"echo '0000000000000000000000000000000000000000\trefs/tags/{t}'\n" for t in tags or [])
        git.write_text("#!/bin/sh\n" + lines)
    git.chmod(0o755)
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        "GITHUB_OUTPUT": str(out),
        "GITHUB_SERVER_URL": "https://github.invalid",
        "GITHUB_REPOSITORY": "owner/repo",
        "CALLER": caller,
    }
    proc = subprocess.run(["bash", "-e", "-c", _script(version)], env=env, capture_output=True, text=True)
    return proc.returncode, out.read_text(), proc.stdout + proc.stderr


def test_a_failed_tag_lookup_stops_the_build(tmp_path):
    code, outputs, log = _resolve(tmp_path, "v3.5.0", lookup_fails=True)
    assert code != 0
    assert "drumsergio/cashpilot:3\n" not in outputs
    assert "Could not read the release tags" in log


def test_an_older_build_leaves_major_alone(tmp_path):
    code, outputs, log = _resolve(tmp_path, "v3.5.0", tags=["v3.1.0", "v3.6.0"])
    assert code == 0, log
    assert "drumsergio/cashpilot:3.5\n" in outputs
    assert "drumsergio/cashpilot:3\n" not in outputs
    assert "drumsergio/cashpilot-worker:3\n" not in outputs
    assert "leaving :3 where it is" in log


def test_the_newest_release_moves_major(tmp_path):
    code, outputs, log = _resolve(tmp_path, "v3.6.0", tags=["v3.1.0", "v3.6.0"])
    assert code == 0, log
    assert "drumsergio/cashpilot:3\n" in outputs
    assert "drumsergio/cashpilot-worker:3\n" in outputs


def test_the_first_release_of_a_major_takes_it(tmp_path):
    code, outputs, log = _resolve(tmp_path, "v4.0.0", tags=[])
    assert code == 0, log
    assert "drumsergio/cashpilot:4\n" in outputs


def test_a_build_started_by_hand_never_moves_major(tmp_path):
    code, outputs, log = _resolve(tmp_path, "v3.6.0", tags=["v3.1.0", "v3.6.0"], caller=HAND_RUN)
    assert code == 0, log
    assert "drumsergio/cashpilot:3.6\n" in outputs
    assert "drumsergio/cashpilot:3\n" not in outputs
    assert "drumsergio/cashpilot-worker:3\n" not in outputs
    assert "only a release run moves it" in log


def test_the_step_names_its_caller_from_the_workflow_ref():
    doc = yaml.safe_load(BUILD.read_text(encoding="utf-8"))
    step = next(s for s in doc["jobs"]["resolve-tags"]["steps"] if s.get("id") == "tags")
    assert step["env"]["CALLER"] == "${{ github.workflow_ref }}"
