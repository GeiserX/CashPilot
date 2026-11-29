"""Run the tag resolution and same-job major promotion with stubbed remotes."""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / ".github" / "workflows" / "build.yml"
RELEASE_RUN = "owner/repo/.github/workflows/release.yml@refs/heads/main"
HAND_RUN = "owner/repo/.github/workflows/build.yml@refs/heads/main"
UI = "drumsergio/cashpilot"
WORKER = "drumsergio/cashpilot-worker"
DIGEST = "sha256:" + "a" * 64


@pytest.fixture
def remotes(tmp_path):
    def stub(name, script):
        path = tmp_path / name
        path.write_text("#!/bin/sh\n" + script)
        path.chmod(0o755)

    stub("git", 'cat "$GIT_TAGS"')
    stub("skopeo", 'cat "$REGISTRY/${2##*/}.json"')
    stub("docker", 'printf "%s\\n" "$*" >> "$PUSH_LOG"')
    (tmp_path / "git-tags").touch()
    (tmp_path / "registry").mkdir()
    for image in ("cashpilot", "cashpilot-worker"):
        (tmp_path / "registry" / f"{image}.json").write_text('{"Tags":[]}')
    return tmp_path


def _jobs():
    return yaml.safe_load(BUILD.read_text())["jobs"]


def _run(tmp_path, step, version, caller, image=UI):
    out = tmp_path / "out"
    out.write_text("")
    tags = step["run"]
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "GITHUB_OUTPUT": str(out),
        "GITHUB_SERVER_URL": "https://github.invalid",
        "GITHUB_REPOSITORY": "owner/repo",
        "CALLER": caller,
        "VERSION": version,
        "IMAGE": image,
        "DIGEST": DIGEST,
        "GIT_TAGS": str(tmp_path / "git-tags"),
        "REGISTRY": str(tmp_path / "registry"),
        "PUSH_LOG": str(tmp_path / "pushed"),
    }
    proc = subprocess.run(["bash", "-eo", "pipefail", "-c", tags], cwd=ROOT, env=env, capture_output=True, text=True)
    return proc, out.read_text()


def _resolve(tmp_path, version, caller=RELEASE_RUN):
    step = next(s for s in _jobs()["resolve-tags"]["steps"] if s.get("id") == "tags")
    return _run(tmp_path, step, version, caller)


def _promote(tmp_path, image=UI, version="v3.5.0"):
    job = "build-ui" if image == UI else "build-worker"
    step = next(s for s in _jobs()[job]["steps"] if s.get("id") == "major")
    return _run(tmp_path, step, version, RELEASE_RUN, image)


def _git_tags(tmp_path, *tags):
    (tmp_path / "git-tags").write_text("".join(f"abc\trefs/tags/{tag}\n" for tag in tags))


@pytest.mark.parametrize("version", ["3", "3.6", "v3.6.0"])
def test_a_build_started_by_hand_never_emits_the_major_tag(remotes, version):
    proc, outputs = _resolve(remotes, version, HAND_RUN)
    assert f"{UI}:3\n" not in outputs
    assert f"{WORKER}:3\n" not in outputs
    assert "cashpilot-tunnel:3\n" not in outputs
    if version != "3":
        assert proc.returncode == 0, proc.stderr
        assert f"{UI}:3.6\n" in outputs


def test_newer_pushed_image_without_a_git_tag_blocks_major_promotion(remotes):
    _git_tags(remotes, "v3.5.0")
    (remotes / "registry" / "cashpilot-worker.json").write_text('{"Tags":["3.5.1","3.5.0","3","latest"]}')
    for image in (UI, WORKER):
        proc, outputs = _promote(remotes, image)
        assert proc.returncode == 0, proc.stderr
        assert f"{UI}:3\n" not in outputs
        assert f"{WORKER}:3\n" not in outputs
    assert not (remotes / "pushed").exists()


def test_failed_job_retry_checks_git_again_after_tag_resolution(remotes):
    _git_tags(remotes, "v3.4.0")
    proc, saved = _resolve(remotes, "v3.5.0")
    assert proc.returncode == 0, proc.stderr
    _git_tags(remotes, "v3.4.0", "v3.5.1")
    assert f"{UI}:3\n" not in saved
    proc, outputs = _promote(remotes)
    assert proc.returncode == 0, proc.stderr
    assert f"{UI}:3\n" not in outputs
    assert not (remotes / "pushed").exists()


def test_a_failed_registry_lookup_leaves_major_alone(remotes):
    (remotes / "registry" / "cashpilot-worker.json").unlink()
    proc, outputs = _promote(remotes)
    assert proc.returncode == 0, proc.stderr
    assert f"{UI}:3\n" not in outputs
    assert "Could not read" in proc.stdout
    assert not (remotes / "pushed").exists()


def test_a_failed_git_lookup_leaves_major_alone(remotes):
    (remotes / "git-tags").unlink()
    proc, outputs = _promote(remotes)
    assert proc.returncode == 0, proc.stderr
    assert f"{UI}:3\n" not in outputs
    assert "Could not read" in proc.stdout
    assert not (remotes / "pushed").exists()


@pytest.mark.parametrize("image", [UI, WORKER])
def test_the_newest_release_moves_major_to_the_pushed_digest(remotes, image):
    _git_tags(remotes, "v3.4.0", "v3.5.0", "v4.0.0")
    (remotes / "registry" / "cashpilot.json").write_text('{"Tags":["3.4.9","3.5.0","3.5.1-beta","4.0.0"]}')
    proc, outputs = _promote(remotes, image)
    assert proc.returncode == 0, proc.stderr
    assert f"tag={image}:3\n" in outputs
    assert f"imagetools create --tag {image}:3 {image}@{DIGEST}" in (remotes / "pushed").read_text()


def test_major_promotion_is_release_only_and_follows_its_build():
    for job in ("build-ui", "build-worker"):
        steps = _jobs()[job]["steps"]
        pos = next(i for i, step in enumerate(steps) if step.get("id") == "major")
        assert (
            steps[pos]["if"]
            == "startsWith(github.workflow_ref, format('{0}/.github/workflows/release.yml@', github.repository))"
        )
        assert steps[pos]["env"]["DIGEST"] == "${{ steps.build.outputs.digest }}"
        assert any(step.get("id") == "build" for step in steps[:pos])
    assert not any(step.get("id") == "major" for step in _jobs()["build-tunnel"]["steps"])
