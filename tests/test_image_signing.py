"""Every published image is signed and attested before any tag points at it.

The standalone image workflows push by digest, keep that digest as a run
artifact (a receipt), sign it, and only then add tags, so a retry signs the
same digest instead of building a new one. build.yml already pushes by digest
and promotes only scanned digests, so its build jobs sign the scanned digest
right after the scan and before verify-tags can tag it.
"""

from __future__ import annotations

import os
import re
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github/workflows"
SIGN = ROOT / ".github/actions/sign-image/action.yml"
RECEIPT = "./.github/actions/image-digest"
A = "sha256:" + "a" * 64
B = "sha256:" + "b" * 64
PUBLISHERS = (
    ("anyone-image", "publish"),
    ("earnapp-image", "publish"),
    ("krig-image", "publish"),
    ("srbminer-multi-image", "publish"),
    ("xmrig-image", "manifest"),
)
BUILD_JOBS = (
    ("build-ui", "drumsergio/cashpilot"),
    ("build-worker", "drumsergio/cashpilot-worker"),
    ("build-tunnel", "drumsergio/cashpilot-tunnel"),
)
SIGNING = {"id-token": "write", "attestations": "write"}


def _jobs(workflow):
    return yaml.safe_load((WORKFLOWS / f"{workflow}.yml").read_text())["jobs"]


@pytest.fixture
def commands(tmp_path):
    for name, script in {
        "docker": f"echo {B}",
        "cosign": 'printf "%s\\n" "$*" >> "$CALLS"; test "$SIGNATURE" = true',
        "gh": 'printf "%s\\n" "$*" >> "$CALLS"; test "$ATTESTATION" = true',
    }.items():
        command = tmp_path / name
        command.write_text("#!/bin/sh\n" + script + "\n")
        command.chmod(0o755)
    return tmp_path


def _plan(commands, *, signed, attested, step=None, attempt=2):
    if step is None:
        step = next(s for s in yaml.safe_load(SIGN.read_text())["runs"]["steps"] if s.get("id") == "plan")
    out = commands / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{commands}{os.pathsep}{os.environ['PATH']}",
        "GITHUB_OUTPUT": str(out),
        "GITHUB_SERVER_URL": "https://github.invalid",
        "GITHUB_REPOSITORY": "owner/repo",
        "GITHUB_REF": "refs/heads/main",
        "IMAGE": "owner/test",
        "REPO": "owner/test",
        "DIGEST": A,
        "WORKFLOW": ".github/workflows/anyone-image.yml",
        "TAG": "1.2.3-r1",
        "PUBLISHED": "true" if attempt == 2 else "false",
        "ATTEMPT": str(attempt),
        "SIGNATURE": str(signed).lower(),
        "ATTESTATION": str(attested).lower(),
        "CALLS": str(commands / "calls"),
    }
    proc = subprocess.run(["bash", "-eo", "pipefail", "-c", step["run"]], cwd=ROOT, env=env, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    return dict(line.split("=", 1) for line in out.read_text().splitlines())


@pytest.mark.parametrize(("workflow", "job"), PUBLISHERS)
def test_all_publishers_recover_their_original_digest_without_building_again(commands, workflow, job):
    jobs = _jobs(workflow)
    steps = jobs.get(job, jobs.get("image"))["steps"]
    old_plan = next((s for s in steps if s.get("id") == "plan"), None)
    if old_plan:
        # The revision tag now refers to a different index than the original upload.
        assert _plan(commands, signed=False, attested=False, step=old_plan, attempt=1)["digest"] == A
    restore = next(s for s in steps if s.get("id") == "receipt")
    assert restore["uses"] == RECEIPT
    push = next(s for s in steps if s.get("id") in {"build", "index"})
    assert "steps.receipt.outputs.digest == ''" in push["if"]
    save = next(s for s in steps if s.get("id") == "save-digest")
    assert save["uses"] == RECEIPT
    assert save["with"]["digest"] == f"${{{{ steps.{push['id']}.outputs.digest }}}}"
    assert steps.index(save) < next(i for i, s in enumerate(steps) if s.get("id") == "publish-tags")
    sign = next(s for s in steps if s.get("uses") == "./.github/actions/sign-image")
    assert "steps.receipt.outputs.digest" in sign["with"]["digest"]
    assert "steps.save-digest.outputs.digest" in sign["with"]["digest"]


@pytest.mark.parametrize(("signed", "attested"), [(True, False), (False, True), (True, True), (False, False)])
def test_signature_and_attestation_have_independent_retry_plans(commands, signed, attested):
    old = next((s for s in _jobs("anyone-image")["publish"]["steps"] if s.get("id") == "plan"), None)
    plan = _plan(commands, signed=signed, attested=attested, step=old)
    assert plan["sign"] == str(not signed).lower()
    assert plan["attest"] == str(not attested).lower()
    calls = (commands / "calls").read_text()
    assert B not in calls
    assert f"owner/test@{A}" in calls


def test_final_verification_runs_after_signing_or_attestation_failures():
    steps = yaml.safe_load(SIGN.read_text())["runs"]["steps"]
    assert steps[-1]["if"] == "${{ !cancelled() }}"
    assert "image-signing.sh verify" in steps[-1]["run"]
    assert next(s for s in steps if "actions/attest@" in s.get("uses", ""))["if"].endswith(
        "outputs.attest == 'true' }}"
    )


@pytest.mark.parametrize("workflow", ["krig-image", "srbminer-multi-image"])
def test_amd64_publish_uses_buildkit_and_only_push_can_get_signing_grants(workflow):
    jobs = _jobs(workflow)
    assert jobs["image"].get("permissions", {}).get("id-token") != "write"
    assert jobs["image"].get("permissions", {}).get("attestations") != "write"
    assert jobs["publish"]["if"].startswith("github.event_name == 'push'")
    assert jobs["publish"]["permissions"]["id-token"] == jobs["publish"]["permissions"]["attestations"] == "write"
    step = next(s for s in jobs["publish"]["steps"] if s.get("id") == "build")
    assert "docker/build-push-action@" in step["uses"]
    assert step["with"]["platforms"] == "linux/amd64"
    assert step["with"]["sbom"] is True
    assert step["with"]["provenance"] == "mode=max"


@pytest.mark.parametrize(("job", "image"), BUILD_JOBS)
def test_release_images_are_signed_after_the_scan_and_before_any_tag(job, image):
    jobs = _jobs("build")
    steps = jobs[job]["steps"]
    ids = [s.get("id") for s in steps]
    build, scan = steps[ids.index("build")], steps[ids.index("scan")]
    sign = next(s for s in steps if s.get("uses") == "./.github/actions/sign-image")
    # Only the digest that passed Trivy is signed, and it is the one promoted.
    assert steps.index(scan) < steps.index(sign)
    assert sign["with"] == {
        "image": image,
        "digest": "${{ steps.scan.outputs.digest }}",
        "workflow": ".github/workflows/build.yml",
    }
    assert jobs[job]["outputs"]["digest"] == "${{ steps.scan.outputs.digest }}"
    assert build["with"]["sbom"] is True
    assert build["with"]["provenance"] == "mode=max"
    assert "tags" not in build["with"]
    assert {k: jobs[job]["permissions"][k] for k in SIGNING} == SIGNING
    # A failed signing fails the job, and verify-tags never runs after a failure.
    assert "!failure()" in jobs["verify-tags"]["if"]
    assert job in jobs["verify-tags"]["needs"]


def test_auto_release_grants_the_build_what_its_jobs_ask_for():
    """A called workflow gets no more than its caller grants. A job that asks
    for more makes GitHub reject the whole run before any job starts."""
    caller = _jobs("release")["build"]
    assert caller["uses"] == "./.github/workflows/build.yml"
    granted = caller["permissions"]
    for job in _jobs("build").values():
        for scope, level in job.get("permissions", {}).items():
            assert level == "read" and granted.get(scope) in {"read", "write"} or granted.get(scope) == level, (
                scope,
                level,
            )


def test_release_has_no_global_package_write_permission():
    release = yaml.safe_load((WORKFLOWS / "release.yml").read_text())
    assert release["permissions"].get("packages") != "write"


def test_retry_restores_only_the_original_workflow_runs_digest(commands):
    path = ROOT / RECEIPT / "action.yml"
    step = next(s for s in yaml.safe_load(path.read_text())["runs"]["steps"] if s.get("id") == "restore")
    cli = commands / "gh"
    cli.write_text(
        """#!/bin/sh
case "$1 $2 $3" in
  'api --paginate repos/owner/repo/actions/runs/123/artifacts?name=pushed-ui')
    echo pushed-ui ;;
  'run download 123') printf '%s\\n' "$ORIGINAL_DIGEST" > "$9/digest" ;;
  *) exit 1 ;;
esac
"""
    )
    out = commands / "recovered"
    env = {
        **os.environ,
        "PATH": f"{commands}{os.pathsep}{os.environ['PATH']}",
        "GITHUB_OUTPUT": str(out),
        "TMPDIR": str(commands),
        "GITHUB_REPOSITORY": "owner/repo",
        "GITHUB_RUN_ID": "123",
        "RECEIPT": "pushed-ui",
        "ORIGINAL_DIGEST": A,
    }
    proc = subprocess.run(
        ["bash", "-eo", "pipefail", "-c", step["run"]], cwd=ROOT, env=env, capture_output=True, text=True
    )
    assert proc.returncode == 0, proc.stderr
    assert out.read_text() == f"digest={A}\n"


@pytest.mark.parametrize("workflow", ["krig-image", "srbminer-multi-image"])
def test_the_published_image_carries_the_labels_the_workflow_reads_back(workflow):
    """The input check and the alias step read labels off the published image.
    The digest build must write those same label names, or an unchanged run
    fails its input check and the alias can never move again."""
    text = (WORKFLOWS / f"{workflow}.yml").read_text()
    read = set(re.findall(r'index \.Config\.Labels "([^"]+)"', text))
    build = next(s for s in _jobs(workflow)["publish"]["steps"] if s.get("id") == "build")
    written = {line.split("=", 1)[0].strip() for line in build["with"]["labels"].splitlines() if line.strip()}
    assert read and read <= written, (read, written)


def test_earnapp_still_repairs_a_version_alias_left_behind():
    """A run that pushed the revision tag but not <version> leaves the alias
    stale; the next run sees published=true and builds nothing. It must still
    point <version> at the revision, only while its commit is main's head."""
    steps = _jobs("earnapp-image")["publish"]["steps"]
    repair = next(s for s in steps if s.get("name") == "Point <version> at this revision")
    assert repair["if"] == "needs.image.outputs.published == 'true'"
    assert "git ls-remote origin refs/heads/main" in repair["run"]
    assert 'imagetools create -t "$REPO:$VERSION" "$REPO:$TAG"' in repair["run"]
