"""`:latest` stays on the last 3.x release (D4).

Runs the real `resolve-tags` step of build.yml and reads the tags it would
promote. A 4.x release moves `:4.0` and `:4`, never `:latest`. A 3.x release
still moves `:latest`, so it stays on the last 3.x.
"""

import os
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]


def _resolve(tmp_path, version):
    workflow = yaml.safe_load((ROOT / ".github/workflows/build.yml").read_text())
    steps = workflow["jobs"]["resolve-tags"]["steps"]
    script = next(step["run"] for step in steps if step.get("id") == "tags")
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "RELEASE_BUILD": "true",
        "VERSION": version,
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": "GeiserX/CashPilot",
        "GITHUB_WORKFLOW_REF": "GeiserX/CashPilot/.github/workflows/release.yml@refs/heads/main",
        "GITHUB_OUTPUT": str(out),
        "GITHUB_RUN_ID": "1",
    }
    subprocess.run(["bash", "-euo", "pipefail", "-c", script], cwd=ROOT, env=env, check=True)
    return out.read_text().split()


@pytest.mark.parametrize("version", ["v4.0.0", "v4.1.2", "v5.0.0"])
def test_a_4x_release_never_moves_latest(tmp_path, version):
    tags = _resolve(tmp_path, version)
    ver = version[1:]
    major_minor, major = ver.rsplit(".", 1)[0], ver.split(".")[0]
    assert not [t for t in tags if t.endswith(":latest")]
    for repo in ("drumsergio/cashpilot", "drumsergio/cashpilot-worker", "drumsergio/cashpilot-socket-proxy"):
        assert f"{repo}:{ver}" in tags
        assert f"{repo}:{major_minor}" in tags
        assert f"{repo}:{major}" in tags
    assert [t for t in tags if "cashpilot-tunnel:" in t] == [f"tunnel_tags=drumsergio/cashpilot-tunnel:{ver}"]


def test_a_3x_release_still_moves_latest(tmp_path):
    tags = _resolve(tmp_path, "v3.7.1")
    for repo in ("drumsergio/cashpilot", "drumsergio/cashpilot-worker"):
        assert f"{repo}:latest" in tags
        assert f"{repo}:3.7" in tags
        assert f"{repo}:3" in tags
    assert "drumsergio/cashpilot-socket-proxy:latest" not in tags


def test_a_4x_prerelease_moves_no_alias(tmp_path):
    tags = _resolve(tmp_path, "v4.0.0-rc.1")
    assert not [t for t in tags if t.endswith((":latest", ":4", ":4.0"))]
