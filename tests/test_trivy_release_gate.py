"""Exercise the workflow path from a versioned build to its public tags."""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
INDEX = "sha256:" + "a" * 64
AMD64 = "sha256:" + "b" * 64
ARM64 = "sha256:" + "c" * 64
REPO = "example/cashpilot"


def workflow(name):
    return yaml.load((WORKFLOWS / f"{name}.yml").read_text(), Loader=yaml.BaseLoader)


def test_release_announces_only_after_the_gated_build():
    release = workflow("release")["jobs"]
    assert release["build"]["uses"] == "./.github/workflows/build.yml"
    assert release["build"]["needs"] == "release"
    assert release["build"]["with"]["version"] == "${{ needs.release.outputs.new_tag }}"
    assert "build" in release["publish"]["needs"]
    assert "always()" not in release["publish"]["if"]
    assert all(job.get("uses") != "./.github/workflows/trivy.yml" for job in release.values())


def test_manual_and_reusable_builds_share_the_digest_gate():
    doc = workflow("build")
    assert {"workflow_call", "workflow_dispatch"} <= set(doc["on"])
    jobs = doc["jobs"]
    promotion = jobs["verify-tags"]
    assert {"build-ui", "build-worker", "build-tunnel"} <= set(promotion["needs"])
    assert "!failure()" in promotion["if"]
    promote = next(step for step in promotion["steps"] if step.get("id") == "promote")
    for job_id, suffix, env in (
        ("build-ui", "", "UI"),
        ("build-worker", "-worker", "WORKER"),
        ("build-tunnel", "-tunnel", "TUNNEL"),
    ):
        job = jobs[job_id]
        build, scan = (
            next(step for step in job["steps"] if step.get("id") == step_id) for step_id in ("build", "scan")
        )
        assert job["outputs"]["digest"] == "${{ steps.scan.outputs.digest }}"
        assert "tags" not in build["with"]
        assert build["with"]["outputs"] == (
            f"type=image,name=drumsergio/cashpilot{suffix},push-by-digest=true,name-canonical=true,push=true"
        )
        assert build["with"]["platforms"] == "linux/amd64,linux/arm64"
        assert scan["env"]["DIGEST"] == "${{ steps.build.outputs.digest }}"
        assert job["steps"].index(build) < job["steps"].index(scan)
        assert promote["env"][f"{env}_DIGEST"] == f"${{{{ needs.{job_id}.outputs.digest }}}}"
        assert "${{ needs.resolve-tags.outputs.version }}" in build["with"]["build-args"]
        assert "linux/amd64 linux/arm64" in scan["run"]


def stub(tmp_path, name, script):
    path = tmp_path / name
    path.write_text("#!/usr/bin/env bash\n" + script)
    path.chmod(0o755)


def run(tmp_path, script, **env):
    return subprocess.run(
        ["bash", "-e", "-c", script],
        cwd=ROOT,
        env={**os.environ, "PATH": f"{tmp_path}:{os.environ['PATH']}", **env},
        text=True,
        capture_output=True,
        check=False,
    )


def weekly_step():
    return next(
        step["run"]
        for step in workflow("trivy")["jobs"]["published"]["steps"]
        if step.get("name") == "Scan the newest published tag on every platform"
    )


def image_index(*platforms):
    return json.dumps(
        {
            "digest": INDEX,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [
                {"digest": digest, "platform": {"os": "linux", "architecture": arch}} for arch, digest in platforms
            ],
        }
    )


@pytest.mark.parametrize("inspect", ["exit 17", "exit 0"])
def test_weekly_scan_fails_closed_on_missing_manifest(tmp_path, inspect):
    stub(tmp_path, "curl", """echo '{"results":[{"name":"1.2.3"}]}'""")
    stub(tmp_path, "docker", inspect)
    stub(tmp_path, "trivy", 'echo "unexpected scan: $*"')
    result = run(tmp_path, weekly_step(), REPO=REPO)
    assert result.returncode != 0, result.stdout
    assert "unexpected scan" not in result.stdout


def test_weekly_scan_scans_each_platform_by_digest(tmp_path):
    stub(tmp_path, "curl", """echo '{"results":[{"name":"1.2.3"}]}'""")
    stub(tmp_path, "docker", 'printf "%s\\n" "$MANIFEST"')
    stub(tmp_path, "trivy", 'printf "scan: %s\\n" "$*"')
    result = run(tmp_path, weekly_step(), REPO=REPO, MANIFEST=image_index(("amd64", AMD64), ("arm64", ARM64)))
    assert result.returncode == 0, result.stderr
    scans = [log for log in result.stdout.splitlines() if log.startswith("scan: ")]
    assert len(scans) == 2
    assert "--platform linux/amd64" in scans[0] and scans[0].endswith(f"{REPO}@{AMD64}")
    assert "--platform linux/arm64" in scans[1] and scans[1].endswith(f"{REPO}@{ARM64}")


def test_release_scan_rejects_an_index_without_arm64(tmp_path):
    stub(tmp_path, "docker", 'printf "%s\\n" "$MANIFEST"')
    stub(tmp_path, "trivy", "exit 0")
    result = run(
        tmp_path,
        f'.github/trivy/scan.sh "{REPO}@{INDEX}" linux/amd64 linux/arm64',
        MANIFEST=image_index(("amd64", AMD64)),
    )
    assert result.returncode != 0
    assert "missing platform linux/arm64" in result.stdout


@pytest.mark.parametrize("published", [INDEX, ARM64])
def test_promotion_checks_each_tag_against_the_scanned_digest(tmp_path, published):
    calls = tmp_path / "calls"
    stub(
        tmp_path,
        "docker",
        'printf "%s\\n" "$*" >> "$CALLS"\nif [[ "$3" == inspect ]]; then printf "%s\\n" "$PUBLISHED"; fi',
    )
    tags = f"{REPO}:1.2.3\n{REPO}:1.2"
    result = run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS"',
        CALLS=str(calls),
        PUBLISHED=published,
        TAGS=tags,
    )
    commands = calls.read_text().splitlines()
    assert commands[0].endswith(f"--tag {REPO}:1.2.3 --tag {REPO}:1.2 {REPO}@{INDEX}")
    if published == INDEX:
        assert result.returncode == 0, result.stdout
        assert sum("imagetools inspect" in command for command in commands) == 2
    else:
        assert result.returncode != 0
        assert f"expected {INDEX}" in result.stdout
