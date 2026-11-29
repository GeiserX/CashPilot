"""Check that signing consumes build receipts and retries each proof independently."""

from __future__ import annotations

import os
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
    ("build", "build-ui"),
    ("build", "build-worker"),
    ("build", "build-tunnel"),
)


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
