"""Lane pushes run on Linux only, so only a train push may stand in for a pull request run.

``dedup`` in rust.yml and rust-desktop.yml skips the heavy jobs of a pull request when the
same commit already passed on a side branch. A lane run (``rust/ci-<lane>-*``) leaves macOS
and Windows out. If ``dedup`` accepted one, those systems would go untested with green checks.
"""

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest
import yaml

WORKFLOWS = Path(__file__).resolve().parent.parent / ".github" / "workflows"
FILES = ["rust.yml", "rust-desktop.yml"]
LANE = "startsWith(github.ref, 'refs/heads/rust/ci-') && !startsWith(github.ref, 'refs/heads/rust/ci-train-')"
NOT_LANE = "(!startsWith(github.ref, 'refs/heads/rust/ci-') || startsWith(github.ref, 'refs/heads/rust/ci-train-'))"

# Answers the two calls of the step and applies its real --jq filter to the runs.
FAKE_GH = """#!/bin/sh
case "$2" in
  */compare/*) echo "$COMPARE" ;;
  */actions/workflows/"$WORKFLOW"/runs*) printf '%s' "$RUNS" | jq "$4" ;;
  *) exit 1 ;;
esac
"""


def _jobs(name: str) -> dict:
    return yaml.safe_load((WORKFLOWS / name).read_text(encoding="utf-8"))["jobs"]


@pytest.mark.parametrize("name", FILES)
def test_a_lane_push_leaves_out_every_macos_and_windows_job(name):
    for job_name, job in _jobs(name).items():
        matrix = job.get("strategy", {}).get("matrix")
        if matrix and "os" in matrix:
            assert LANE in matrix["exclude"], job_name
            for system in matrix["os"]:
                left_out = f'{{"os":"{system}"}}' in matrix["exclude"]
                assert left_out != system.startswith("ubuntu"), f"{job_name}: {system}"
        elif not job["runs-on"].startswith("ubuntu"):
            assert NOT_LANE in job["if"], job_name


@pytest.mark.skipif(not shutil.which("jq") or os.name == "nt", reason="needs jq and a POSIX shell")
@pytest.mark.parametrize("name", FILES)
@pytest.mark.parametrize(
    ("branch", "compare", "skip"),
    [
        ("rust/ci-train-c-8d0ba60e", "ahead", "true"),
        ("rust/ci-train-c-8d0ba60e", "diverged", "false"),
        ("rust/ci-server2-901ba64e", "ahead", "false"),
        ("rust/ci-trainee-901ba64e", "ahead", "false"),
    ],
)
def test_only_a_passed_train_lets_a_pull_request_skip(name, branch, compare, skip, tmp_path):
    gh = tmp_path / "gh"
    gh.write_text(FAKE_GH, encoding="utf-8")
    gh.chmod(0o755)
    output = tmp_path / "output"
    runs = {"workflow_runs": [{"head_sha": "abc", "head_branch": branch, "conclusion": "success"}]}
    env = {
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "GITHUB_OUTPUT": str(output),
        "EVENT": "pull_request",
        "REPO": "o/r",
        "BASE": "base",
        "HEAD": "abc",
        "COMPARE": compare,
        "WORKFLOW": name,
        "RUNS": json.dumps(runs),
    }
    step = _jobs(name)["dedup"]["steps"][0]["run"]
    subprocess.run(["bash", "-e", "-c", step], env=env, check=True)
    assert output.read_text(encoding="utf-8") == f"skip={skip}\n"
