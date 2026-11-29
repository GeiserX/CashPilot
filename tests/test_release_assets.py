"""Exercise the release workflow with a draft that survives failed uploads."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/release.yml"
SUBJECTS = ("docker-compose.yml", "docker-compose.fleet.yml", "docker-compose.worker.yml", "SHA256SUMS")
BUNDLE = "attestation.sigstore.json"

FAKE_GH = """#!/usr/bin/env python3
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

args = sys.argv[1:]
remote = Path(os.environ["REMOTE"])
assets = remote / "assets"
with (remote / "calls").open("a") as log:
    log.write(json.dumps(args) + "\\n")
if args[:3] == ["api", "--paginate", "repos/example/project/releases?per_page=100"] and args[3] == "--jq":
    releases = [
        {"tag_name": "v99.1.0", "draft": (remote / "draft").exists()},
        {"tag_name": "v98.0.0", "draft": True},
    ]
    subprocess.run(["jq", "-r", args[4]], input=json.dumps(releases), text=True, check=True)
elif args[:2] == ["release", "view"]:
    print(json.dumps({
        "isDraft": (remote / "draft").exists(),
        "assets": [{"name": f.name, "state": "uploaded"} for f in assets.iterdir()],
    }))
elif args[:2] == ["release", "upload"]:
    for target in args[3:args.index("-R")]:
        if target.startswith("--"):
            continue
        f = Path(target)
        existing = assets / f.name
        if existing.exists():
            if "--clobber" not in args:
                sys.exit(1)
            existing.unlink()
        if f.name == os.environ.get("FAIL_UPLOAD"):
            sys.exit(1)
        shutil.copyfile(f, existing)
elif args[:2] == ["release", "download"]:
    out = Path(args[args.index("-D") + 1])
    for f in assets.iterdir():
        shutil.copyfile(f, out / f.name)
elif args[:2] == ["attestation", "verify"]:
    f = Path(args[2])
    bundle = json.loads(Path(args[args.index("--bundle") + 1]).read_text())
    sys.exit(hashlib.sha256(f.read_bytes()).hexdigest() != bundle.get(f.name))
elif args[:2] == ["release", "edit"] and "--draft=false" in args:
    (remote / "draft").unlink()
else:
    sys.exit(f"unexpected gh invocation: {args}")
"""


def _steps():
    return yaml.safe_load(WORKFLOW.read_text())["jobs"]["publish"]["steps"]


def test_release_is_created_as_a_draft():
    create = next(s for s in _steps() if "softprops/action-gh-release" in s.get("uses", ""))
    assert create["with"]["draft"] is True


@pytest.fixture
def release(tmp_path):
    remote = tmp_path / "remote"
    remote.mkdir()
    (remote / "assets").mkdir()
    (remote / "draft").touch()
    cli = tmp_path / "gh"
    cli.write_text(FAKE_GH)
    cli.chmod(0o755)
    return tmp_path, remote


@pytest.mark.parametrize(
    ("state", "expected"),
    [
        ("draft", {"any": "true", "resume_tag": "v99.1.0"}),
        ("published", {"any": "false"}),
        ("untagged", {"any": "true"}),
    ],
)
def test_pending_release(release, state, expected):
    tmp_path, remote = release
    pending = yaml.safe_load(WORKFLOW.read_text())["jobs"]["pending"]
    script = next(step["run"] for step in pending["steps"] if step.get("id") == "diff")

    def git(*args):
        subprocess.run(
            ["git", "-c", "user.name=test", "-c", "user.email=test@example.invalid", *args],
            cwd=tmp_path,
            check=True,
            capture_output=True,
        )

    git("init", "-q")
    git("commit", "-qm", "previous release", "--allow-empty")
    git("tag", "v99.0.0")
    (tmp_path / "Dockerfile").touch()
    git("add", "Dockerfile")
    git("commit", "-qm", "release change")
    if state != "untagged":
        git("tag", "-am", "Release v99.1.0", "v99.1.0")
    if state == "published":
        (remote / "draft").unlink()

    out = tmp_path / "output"
    subprocess.run(
        ["bash", "-eo", "pipefail", "-c", script],
        cwd=tmp_path,
        env={
            **os.environ,
            "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
            "REMOTE": str(remote),
            "GITHUB_OUTPUT": str(out),
            "GITHUB_REPOSITORY": "example/project",
            "RELEASE_PATHS": pending["env"]["RELEASE_PATHS"],
        },
        check=True,
        capture_output=True,
        text=True,
    )
    assert dict(line.split("=", 1) for line in out.read_text().splitlines()) == expected
    if state == "untagged":
        assert not (remote / "calls").exists()


def test_publish_uses_the_draft_tag_when_the_build_is_skipped():
    jobs = yaml.safe_load(WORKFLOW.read_text())["jobs"]
    assert jobs["pending"]["outputs"]["resume_tag"] == "${{ steps.diff.outputs.resume_tag }}"
    assert "!needs.pending.outputs.resume_tag" in jobs["ci"]["if"]
    publish = jobs["publish"]
    assert "pending" in publish["needs"]
    assert "needs.pending.outputs.resume_tag || (needs.build.result == 'success'" in publish["if"]
    assert "!cancelled()" in publish["if"]
    assert publish["env"]["TAG"] == "${{ needs.pending.outputs.resume_tag || needs.release.outputs.new_tag }}"


def _ship(release, *, fail_upload="", bundle_extra="first"):
    tmp_path, remote = release
    runner = tmp_path / "runner"
    assets = runner / "assets"
    assets.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["bash", ".github/scripts/release-assets.sh", "render", "v99.1.0", str(assets)],
        cwd=ROOT,
        check=True,
        capture_output=True,
    )
    files = {name: hashlib.sha256((assets / name).read_bytes()).hexdigest() for name in SUBJECTS}
    bundle = runner / "bundle.json"
    bundle.write_text(json.dumps({**files, "test-instance": bundle_extra}))
    step = next(s for s in _steps() if s.get("name", "").startswith("Upload the assets"))
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "REMOTE": str(remote),
        "RUNNER_TEMP": str(runner),
        "GITHUB_REPOSITORY": "example/project",
        "TAG": "v99.1.0",
        "BUNDLE": str(bundle),
        "FAIL_UPLOAD": fail_upload,
    }
    return subprocess.run(
        ["bash", "-eo", "pipefail", "-c", step["run"]], cwd=ROOT, env=env, capture_output=True, text=True
    )


def _calls(remote):
    return [json.loads(line) for line in (remote / "calls").read_text().splitlines()]


def test_failed_upload_leaves_draft_and_retry_reuses_assets(release):
    _, remote = release
    first = _ship(release, fail_upload="docker-compose.worker.yml")
    assert first.returncode != 0
    assert (remote / "draft").exists()
    assert not any(call[:2] == ["release", "edit"] for call in _calls(remote))
    existing = {f.name: f.read_bytes() for f in (remote / "assets").iterdir()}

    bad_retry = _ship(release, fail_upload="docker-compose.worker.yml", bundle_extra="retry")
    assert bad_retry.returncode != 0
    assert {f.name: f.read_bytes() for f in (remote / "assets").iterdir()} == existing
    assert existing

    retry = _ship(release, bundle_extra="retry")
    assert retry.returncode == 0, retry.stdout + retry.stderr
    calls = _calls(remote)
    assert not any("--clobber" in call for call in calls)
    assert not (remote / "draft").exists()
    assert calls[-1][:2] == ["release", "edit"]
    assert {f.name for f in (remote / "assets").iterdir()} == {*SUBJECTS, BUNDLE}


def test_bad_existing_asset_blocks_publish_and_is_preserved(release):
    _, remote = release
    corrupt = remote / "assets" / "docker-compose.yml"
    corrupt.write_text("corrupt")
    proc = _ship(release)
    assert proc.returncode != 0
    assert corrupt.read_text() == "corrupt"
    assert (remote / "draft").exists()


def test_verified_public_release_can_be_retried_without_writes(release):
    _, remote = release
    first = _ship(release)
    assert first.returncode == 0, first.stdout + first.stderr
    assert not (remote / "draft").exists()
    prior = len(_calls(remote))
    retry = _ship(release, bundle_extra="retry")
    assert retry.returncode == 0, retry.stdout + retry.stderr
    assert not any(call[1] in {"upload", "delete-asset", "edit"} for call in _calls(remote)[prior:])
    assert json.loads((remote / "assets" / BUNDLE).read_text())["test-instance"] == "first"
