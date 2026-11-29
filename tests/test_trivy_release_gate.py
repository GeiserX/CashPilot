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


def test_manual_dispatch_cannot_replace_a_waiting_release():
    build = workflow("build")
    release = workflow("release")
    build_gate = build["concurrency"]
    promotion_gate = build["jobs"]["verify-tags"].get("concurrency")
    running = {}
    pending = {}
    cancelled = set()
    published = []

    def enter(group, run, gate):
        # GitHub's default queue has one running and one pending entry per group.
        # A new pending entry replaces the current one, even with cancellation off.
        assert gate["cancel-in-progress"] == "false"
        if group not in running:
            running[group] = run
            return True
        if group in pending:
            cancelled.add(pending[group])
        pending[group] = run
        return False

    def leave(group):
        del running[group]
        if group in pending:
            running[group] = pending.pop(group)
            return running[group]
        return None

    def build_group(run):
        group = build_gate["group"]
        if group.startswith("${{"):
            assert group == (
                "${{ inputs.release_build && format('cashpilot-release-images-{0}', github.run_id) "
                "|| 'cashpilot-manual-images' }}"
            )
            assert "release_build" not in build["on"]["workflow_dispatch"]["inputs"]
            assert release["concurrency"] == {
                "group": "auto-release-${{ github.ref }}",
                "cancel-in-progress": "false",
            }
            assert release["jobs"]["pending"]["if"] == "github.ref == 'refs/heads/main'"
            is_release = run == "auto" and release["jobs"]["build"]["with"]["release_build"] == "true"
            return f"cashpilot-release-images-{run}" if is_release else "cashpilot-manual-images"
        return group

    def promote(run):
        if promotion_gate is None:
            return
        enter(promotion_gate["group"], run, promotion_gate)

    for run in ("manual A", "auto", "manual B"):
        if enter(build_group(run), run, build_gate):
            promote(run)

    active = "manual A"
    while active:
        published.append(active)
        next_promotion = leave(promotion_gate["group"]) if promotion_gate else None
        next_build = leave(build_group(active))
        if next_build:
            promote(next_build)
        active = running.get(promotion_gate["group"]) if promotion_gate else next_build
        if next_promotion:
            assert active == next_promotion

    assert "auto" not in cancelled, "manual B replaced the pending automatic release"
    assert published == ["manual A", "auto", "manual B"]


def test_manual_and_reusable_builds_share_the_digest_gate():
    doc = workflow("build")
    assert {"workflow_call", "workflow_dispatch"} <= set(doc["on"])
    jobs = doc["jobs"]
    promotion = jobs["verify-tags"]
    assert {"build-ui", "build-worker", "build-tunnel"} <= set(promotion["needs"])
    assert "!failure()" in promotion["if"]
    promote = next(step for step in promotion["steps"] if step.get("id") == "promote")
    check_version = next(step for step in promotion["steps"] if step.get("id") == "check-version")
    assert promotion["steps"].index(check_version) < promotion["steps"].index(promote)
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
        assert promotion["env"][f"{env}_DIGEST"] == f"${{{{ needs.{job_id}.outputs.digest }}}}"
        assert f'drumsergio/cashpilot{suffix} "${env}_DIGEST" "${env}_TAGS"' in promote["run"]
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


@pytest.mark.parametrize("inspect", ["exit 17", "exit 0", 'printf "%s\\n" "$MANIFEST"'])
def test_weekly_scan_fails_closed_on_missing_manifest(tmp_path, inspect):
    stub(tmp_path, "curl", """echo '{"results":[{"name":"1.2.3"}]}'""")
    stub(tmp_path, "docker", inspect)
    stub(tmp_path, "trivy", 'echo "unexpected scan: $*"')
    result = run(tmp_path, weekly_step(), REPO=REPO, MANIFEST=image_index())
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
        """printf "%s\\n" "$*" >> "$CALLS"
if [[ "$6" == '{{json .Image}}' ]]; then
    echo "ERROR: docker.io/$4: not found" >&2
    exit 1
fi
if [[ "$3" == inspect ]]; then printf "%s\\n" "$PUBLISHED"; fi""",
    )
    tags = f"{REPO}:1.2.3\n{REPO}:1.2"
    result = run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS" 1.2.3',
        CALLS=str(calls),
        PUBLISHED=published,
        TAGS=tags,
    )
    commands = calls.read_text().splitlines()
    create = next(command for command in commands if "imagetools create" in command)
    assert create.endswith(f"--tag {REPO}:1.2.3 --tag {REPO}:1.2 {REPO}@{INDEX}")
    if published == INDEX:
        assert result.returncode == 0, result.stdout
        assert sum(".Manifest.Digest" in command for command in commands) == 2
    else:
        assert result.returncode != 0
        assert f"expected {INDEX}" in result.stdout


@pytest.mark.parametrize(
    ("latest", "minor", "expected_aliases"),
    [
        ("1.2.10", "1.2.10", []),
        ("1.2.9", "1.2.9", []),
        ("2.0.0", "1.2.8", ["1.2"]),
        ("latest", "1.2.8", ["latest", "1.2"]),
    ],
)
def test_each_alias_only_advances_from_its_current_registry_version(tmp_path, latest, minor, expected_aliases):
    calls = tmp_path / "calls"
    stub(
        tmp_path,
        "docker",
        """printf "%s\\n" "$*" >> "$CALLS"
case "$6" in
    '{{json .Image}}')
        case "$4" in *:latest) current=$LATEST ;; *) current=$MINOR ;; esac
        printf '{"linux/amd64":{"config":{"Env":["CASHPILOT_VERSION=%s"]}}}\\n' "$current"
        ;;
    '{{.Manifest.Digest}}') printf '%s\\n' "$PUBLISHED" ;;
esac""",
    )
    result = run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS" 1.2.9',
        CALLS=str(calls),
        PUBLISHED=INDEX,
        TAGS=f"{REPO}:1.2.9\n{REPO}:latest\n{REPO}:1.2",
        LATEST=latest,
        MINOR=minor,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    commands = calls.read_text().splitlines()
    assert all("{{json .Image}}" in command for command in commands[:2])
    tags = [f"{REPO}:{tag}" for tag in ["1.2.9", *expected_aliases]]
    assert commands[2].split()[3:-1] == [argument for tag in tags for argument in ("--tag", tag)]
    assert [command.split()[3] for command in commands[3:]] == tags


def test_promotion_stops_when_the_current_alias_cannot_be_read(tmp_path):
    stub(
        tmp_path,
        "docker",
        'if [[ "$3" == inspect ]]; then echo "ERROR: registry connection timed out" >&2; exit 1; fi\n'
        'echo "unexpected write: $*"',
    )
    result = run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS" 1.2.3',
        TAGS=f"{REPO}:1.2.3\n{REPO}:latest",
    )
    assert result.returncode != 0
    assert f"Could not inspect {REPO}:latest: ERROR: registry connection timed out" in result.stderr
    assert "unexpected write" not in result.stdout


def test_unversioned_manual_dispatch_uses_a_run_tag(tmp_path):
    step = workflow("build")["jobs"]["resolve-tags"]["steps"][0]
    outputs = tmp_path / "outputs"
    result = run(tmp_path, step["run"], VERSION="", GITHUB_RUN_ID="1234", GITHUB_OUTPUT=str(outputs))
    assert result.returncode == 0, result.stderr
    assert dict(line.split("=", 1) for line in outputs.read_text().splitlines()) == {
        "ui_tags": "drumsergio/cashpilot:manual-1234",
        "worker_tags": "drumsergio/cashpilot-worker:manual-1234",
        "version": "latest",
    }
