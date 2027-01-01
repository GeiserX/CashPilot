"""The CI job with the live view of a browser runs when its code changes, and never skips a missing program."""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
JOBS = yaml.safe_load((ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8"))["jobs"]
JOB = JOBS["browser-view"]


def _uses(job: dict, action: str) -> dict:
    return next(step["with"] for step in job["steps"] if step.get("uses", "").startswith(action))


def _decide(repo: Path, changed: str, fleet: str) -> str:
    """Run the step on a merge of a pull request that changes this file."""
    git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
    subprocess.run(["git", "init", "--quiet", str(repo)], check=True)
    for text in ("base", "change"):
        (repo / changed).parent.mkdir(parents=True, exist_ok=True)
        (repo / changed).write_text(text)
        subprocess.run([*git, "add", "--all"], check=True)
        subprocess.run([*git, "commit", "--quiet", "--no-verify", "--message", text], check=True)
    script = next(step["run"] for step in JOBS["images"]["steps"] if step.get("id") == "view")
    env = {**os.environ, "FLEET": fleet, "GITHUB_OUTPUT": str(repo.parent / "output")}
    subprocess.run(["bash", "-e", "-c", script], cwd=repo, env=env, check=True, capture_output=True)
    return (repo.parent / "output").read_text().strip()


@pytest.mark.parametrize(
    ("changed", "fleet", "runs"),
    [
        ("rust/crates/desktop-stream-api/src/server.rs", "false", True),
        ("rust/crates/desktop-instances/src/lib.rs", "false", True),
        ("app/static/js/browser_view.js", "false", True),
        ("rust/vendor/novnc/core/rfb.js", "false", True),
        ("app/templates/browser_view.html", "false", True),
        ("tests/e2e/browser_view.py", "false", True),
        ("rust/apps/worker/src/main.rs", "true", True),
        ("rust/apps/desktop/src/main.rs", "false", False),
        ("app/static/js/app.js", "false", False),
        ("docs/browser-desktops.md", "false", False),
    ],
)
def test_a_pull_request_runs_it_for_the_fleet_and_for_the_view(tmp_path, changed, fleet, runs):
    assert _decide(tmp_path / "repo", changed, fleet) == f"changed={str(runs).lower()}"


def test_every_path_of_the_step_exists():
    script = next(step["run"] for step in JOBS["images"]["steps"] if step.get("id") == "view")
    words = script.split("HEAD^1 HEAD -- ")[1].split(")")[0].replace("\\\n", " ").split()
    paths = [word.strip("'") for word in words if not word.strip("'").startswith(":!")]
    assert len(paths) >= 8
    assert [path for path in paths if not list(ROOT.glob(path))] == []


def test_a_failed_build_of_the_programs_makes_it_red_and_not_skipped():
    assert "needs.images.outputs.view != 'false'" in JOB["if"]
    assert "needs.images.result" not in JOB["if"]
    assert JOBS["images"]["outputs"]["view"] == "${{ steps.view.outputs.changed }}"
    upload = next(
        step for step in JOBS["images"]["steps"] if step.get("uses", "").startswith("actions/upload-artifact")
    )
    assert "steps.view.outputs.changed == 'true'" in upload["if"]
    assert upload["with"]["if-no-files-found"] == "error"
    assert _uses(JOB, "actions/download-artifact")["name"] == upload["with"]["name"]


def test_it_checks_the_image_it_built_and_keeps_the_evidence():
    runs = [step["run"] for step in JOB["steps"] if "run" in step]
    assert any("--tag cashpilot-e2e-browser:local" in run for run in runs)
    assert "browser_view.py" in runs[-1]
    assert "cashpilot-e2e-browser:local" in runs[-1]
    assert "--skip-idle" not in runs[-1]
    assert not [step for step in JOB["steps"] if "continue-on-error" in step]
    assert _uses(JOB, "actions/upload-artifact")["path"].endswith("/browser-view")
    assert "secrets." not in str(JOB)
