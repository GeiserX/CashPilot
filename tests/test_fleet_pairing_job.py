"""The CI jobs with a real fleet run when its code changes, and not for docs."""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
JOBS = yaml.safe_load((ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8"))["jobs"]


def _decide(repo: Path, event: str, *changed: str) -> str:
    """Run the step on a merge of a pull request that changes these files."""
    git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]

    def commit(text: str, files: tuple[str, ...]) -> None:
        for name in files:
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            (repo / name).write_text(text)
        subprocess.run([*git, "add", "--all"], check=True)
        subprocess.run([*git, "commit", "--quiet", "--no-verify", "--message", text], check=True)

    subprocess.run(["git", "init", "--quiet", str(repo)], check=True)
    commit("base", ("README.md", *changed))
    commit("change", changed)
    script = next(step["run"] for step in JOBS["images"]["steps"] if step.get("id") == "fleet")
    env = {**os.environ, "GITHUB_EVENT_NAME": event, "GITHUB_OUTPUT": str(repo.parent / "output")}
    subprocess.run(["bash", "-e", "-c", script], cwd=repo, env=env, check=True, capture_output=True)
    return (repo.parent / "output").read_text().strip()


@pytest.mark.parametrize(
    ("changed", "runs"),
    [
        ("rust/apps/worker/src/main.rs", True),
        ("rust/apps/server/src/listener.rs", True),
        ("rust/apps/socket-proxy/src/main.rs", True),
        ("rust/crates/fleet-tls/src/lib.rs", True),
        ("rust/packaging/docker/Dockerfile.worker", True),
        ("docker-compose.yml", True),
        ("tests/e2e/fleet_pairing.py", True),
        ("tests/e2e/fleet_mixed.py", True),
        ("tests/e2e/fleet_viewer.py", True),
        ("tests/e2e/fleet_way_back.py", True),
        ("UPGRADING.md", True),
        ("rust/crates/viewer-frames/src/bin/cashpilot-vnc-stdio.rs", True),
        ("docs/fleet-transport.md", False),
        ("rust/apps/server/README.md", False),
        ("rust/apps/desktop/src/main.rs", False),
        ("rust/crates/desktop-core/src/lib.rs", False),
        ("services/depin/grass.yml", False),
    ],
)
def test_a_pull_request_runs_it_only_for_fleet_code(tmp_path, changed, runs):
    assert _decide(tmp_path / "repo", "pull_request", changed) == f"changed={str(runs).lower()}"


def test_a_change_of_the_guide_alone_starts_the_workflow():
    text = (ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8")
    # YAML reads the key `on` as true.
    assert "UPGRADING.md" in yaml.safe_load(text)[True]["pull_request"]["paths"]


def test_one_fleet_file_among_docs_is_enough(tmp_path):
    files = ("docs/fleet-transport.md", "rust/apps/worker/src/main.rs")
    assert _decide(tmp_path / "repo", "pull_request", *files) == "changed=true"


def test_a_push_always_runs_it(tmp_path):
    assert _decide(tmp_path / "repo", "push", "docs/fleet-transport.md") == "changed=true"


@pytest.mark.parametrize("name", ["pairing", "mixed", "viewer", "way-back"])
def test_the_job_gets_the_programs_of_this_run_and_no_secret(name):
    job = JOBS[f"fleet-{name}"]
    assert f"tests/e2e/fleet_{name.replace('-', '_')}.py" in job["steps"][-1]["run"]
    assert "needs.images.outputs.fleet == 'true'" in job["if"]
    assert JOBS["images"]["outputs"]["fleet"] == "${{ steps.fleet.outputs.changed }}"
    kept = next(s["with"] for s in JOBS["images"]["steps"] if s.get("uses", "").startswith("actions/upload-artifact"))
    got = next(s["with"] for s in job["steps"] if s.get("uses", "").startswith("actions/download-artifact"))
    assert kept["name"] == got["name"]
    for role in ("server", "worker", "socket-proxy", "vnc-stdio"):
        assert f"rust/target/release/cashpilot-{role}\n" in kept["path"] + "\n"
    assert "secrets." not in str(job)


def test_the_mixed_versions_run_with_the_fence_too():
    job = JOBS["fleet-mixed"]
    assert job["strategy"] == {"fail-fast": False, "matrix": {"fence": ["off", "on"]}}
    assert job["steps"][-1]["run"].endswith("--fence ${{ matrix.fence }}")


def test_the_guide_back_to_4_0_has_the_commands_that_the_run_types(monkeypatch):
    """The run takes them from UPGRADING.md. Here: they are all found, and in an order that works."""
    monkeypatch.syspath_prepend(str(ROOT / "tests/e2e"))
    for name in ("fleet_stack", "fleet_mixed", "fleet_way_back"):
        monkeypatch.delitem(sys.modules, name, raising=False)
    import fleet_way_back

    found = fleet_way_back.commands()
    parts = ["compose stop", "label=cashpilot.browser", "docker cp cashpilot-ui:/data "]
    parts += ["cashpilot-ui restore-", "cashpilot-worker restore-", "compose up -d", "docker volume rm "]
    assert len(found) == len(parts)
    assert all(part in command for part, command in zip(parts, found, strict=True)), found
    # Compose files are not in the working folder of a test, so this reads the names out of them.
    text = fleet_way_back.guide()
    for file in ("docker-compose.yml", "docker-compose.worker.yml"):
        services = yaml.safe_load((ROOT / file).read_text(encoding="utf-8"))["services"]
        assert "cashpilot-worker" in services
        images = {service["image"].split(":")[0] for service in services.values()}
        assert all(f"`{image}`" in text for image in images)
    assert set(re.findall(r"-f (\S+)", text.replace("`", " "))) == {"docker-compose.worker.yml"}
