"""Exercise the release workflow with a draft that survives failed uploads."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/release.yml"
MAIN = ("docker-compose.yml", "docker-compose.worker.yml")
OLD_COMPOSE = ("docker-compose.old-compose.yml", "docker-compose.worker.old-compose.yml")
SUBJECTS = (*MAIN, *OLD_COMPOSE, "SHA256SUMS")
RENDER_ENV = {**os.environ, "CASHPILOT_TOOLS": str(ROOT / "tests/fixtures/fake_tools.sh")}
BUNDLE = "attestation.sigstore.json"

FAKE_GH = """#!/usr/bin/env python3
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

args = sys.argv[1:]
remote = Path(os.environ["REMOTE"])
assets = remote / "assets"
api = "repos/example/project/releases"
with (remote / "calls").open("a") as log:
    log.write(json.dumps(args) + "\\n")
release = {
    "id": 10,
    "tag_name": "v99.1.0",
    "draft": (remote / "draft").exists(),
    "prerelease": (remote / "prerelease").exists(),
    "upload_url": f"https://uploads.github.com/{api}/10/assets{{?name,label}}",
}
releases = [{"id": 9, "tag_name": "v98.0.0", "draft": True, "prerelease": False}]
starter_path = remote / "starter"
starter = starter_path.read_text() if starter_path.exists() else None
if not (remote / "no-release").exists():
    releases.append(release)
if (remote / "duplicate").exists():
    releases.append({**release, "id": 11})
if (remote / "newer").exists():
    releases.append({"id": 12, "tag_name": "v99.2.0", "draft": False, "prerelease": False})

def asset_id(f):
    return int(hashlib.sha256(f.name.encode()).hexdigest()[:10], 16)

def upload(target):
    f = Path(target)
    existing = assets / f.name
    if existing.exists() or f.name == os.environ.get("FAIL_UPLOAD"):
        sys.exit(1)
    shutil.copyfile(f, existing)

def publish(latest):
    (remote / "draft").unlink()
    (remote / "latest").write_text("v99.1.0" if latest else "v99.2.0")

if args[:4] == ["api", "--paginate", f"{api}?per_page=100", "--jq"]:
    subprocess.run(["jq", "-r", args[4]], input=json.dumps(releases), text=True, check=True)
elif args == ["api", f"{api}/10"]:
    print(json.dumps(release))
elif args == ["api", "--paginate", "--slurp", f"{api}/10/assets?per_page=100"]:
    print(json.dumps([[
        {"id": asset_id(f), "name": f.name, "state": "starter" if f.name == starter else "uploaded"}
        for f in assets.iterdir()
    ]]))
elif args[:3] == ["api", "-X", "DELETE"]:
    assert starter and args[3:] == [f"{api}/assets/{asset_id(Path(starter))}", "--silent"]
    (assets / starter).unlink()
    starter_path.unlink()
elif args[:3] == ["api", "-X", "POST"] and args[3].startswith(f"https://uploads.github.com/{api}/10/assets?name="):
    target = args[args.index("--input") + 1]
    assert args[3].endswith(f"?name={Path(target).name}")
    upload(target)
elif args[0] == "api" and re.fullmatch(f"{api}/assets/[0-9]+", args[1]):
    assert args[2:] == ["-H", "Accept: application/octet-stream"]
    f = next(f for f in assets.iterdir() if asset_id(f) == int(args[1].rsplit("/", 1)[1]))
    sys.stdout.buffer.write(f.read_bytes())
elif args[:4] == ["api", "-X", "PATCH", f"{api}/10"]:
    assert "-F" in args and "draft=false" in args
    publish("make_latest=false" not in args)
elif args[:2] == ["release", "view"]:
    print(json.dumps({
        "isDraft": (remote / "draft").exists(),
        "assets": [
            {"name": f.name, "state": "starter" if f.name == starter else "uploaded"} for f in assets.iterdir()
        ],
    }))
elif args[:2] == ["release", "delete-asset"]:
    assert starter and args[3] == starter
    (assets / starter).unlink()
    starter_path.unlink()
elif args[:2] == ["release", "upload"]:
    for target in args[3:args.index("-R")]:
        if target.startswith("--"):
            continue
        upload(target)
elif args[:2] == ["release", "download"]:
    out = Path(args[args.index("-D") + 1])
    for f in assets.iterdir():
        shutil.copyfile(f, out / f.name)
elif args[:2] == ["attestation", "verify"]:
    f = Path(args[2])
    bundle = json.loads(Path(args[args.index("--bundle") + 1]).read_text())
    if "--source-digest" in args and bundle["source-sha"] != args[args.index("--source-digest") + 1]:
        sys.exit(1)
    sys.exit(hashlib.sha256(f.read_bytes()).hexdigest() != bundle.get(f.name))
elif args[:2] == ["release", "edit"] and "--draft=false" in args:
    publish("--latest=false" not in args)
else:
    sys.exit(f"unexpected gh invocation: {args}")
"""


def _jobs():
    return yaml.safe_load(WORKFLOW.read_text())["jobs"]


def _step(job, **selector):
    step = next((step for step in _jobs()[job]["steps"] if all(step.get(k) == v for k, v in selector.items())), None)
    assert step is not None, f"No step in {job} matches {selector}"
    return step


def _run(release, script, **extra_env):
    tmp_path, remote = release
    return subprocess.run(
        ["bash", "-e", "-c", script],
        cwd=tmp_path,
        env={
            **os.environ,
            "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
            "REMOTE": str(remote),
            "GITHUB_OUTPUT": str(tmp_path / "output"),
            "GITHUB_REF": "refs/heads/main",
            "GITHUB_REPOSITORY": "example/project",
            **extra_env,
        },
        capture_output=True,
        text=True,
    )


def _git(cwd, *args):
    return subprocess.run(
        ["git", "-c", "user.name=test", "-c", "user.email=test@example.invalid", *args],
        cwd=cwd,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


def test_release_is_created_as_a_draft():
    assert _step("publish", name="Create GitHub Release draft")["with"]["draft"] is True


@pytest.fixture
def release(tmp_path):
    remote = tmp_path / "remote"
    remote.mkdir()
    (remote / "assets").mkdir()
    (remote / "draft").touch()
    cli = tmp_path / "gh"
    cli.write_text(FAKE_GH)
    cli.chmod(0o755)
    (tmp_path / ".github").symlink_to(ROOT / ".github", target_is_directory=True)
    return tmp_path, remote


@pytest.mark.parametrize(
    ("event", "attempt", "state", "expected"),
    [
        pytest.param("schedule", "1", "draft", {"any": "false"}, id="fresh-schedule"),
        pytest.param("workflow_dispatch", "1", "draft", {"any": "false"}, id="fresh-dispatch"),
        pytest.param("schedule", "2", "draft", {"any": "true", "resume_tag": "v99.1.0"}, id="draft-rerun"),
        pytest.param("schedule", "2", "published", {"any": "false"}, id="public-rerun"),
        pytest.param("schedule", "2", "no-release", {"any": "true", "resume_tag": "v99.1.0"}, id="tag-only-rerun"),
        pytest.param("schedule", "1", "no-release", {"any": "false"}, id="fresh-tag-only"),
        pytest.param("schedule", "2", "duplicate", None, id="two-drafts"),
        pytest.param("schedule", "1", "untagged", {"any": "true"}, id="new-commit"),
        pytest.param("workflow_dispatch", "1", "guide-fix", {"any": "true"}, id="retry-after-guide-only-fix"),
        pytest.param("schedule", "2", "older", {"any": "false"}, id="superseded-commit"),
    ],
)
def test_pending_release(release, event, attempt, state, expected):
    tmp_path, remote = release
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "commit", "-qm", "previous release", "--allow-empty")
    _git(tmp_path, "tag", "v99.0.0")
    (tmp_path / "Dockerfile").touch()
    _git(tmp_path, "add", "Dockerfile")
    _git(tmp_path, "commit", "-qm", "release change")
    if state == "older":
        previous = _git(tmp_path, "rev-parse", "HEAD")
        (tmp_path / "Dockerfile").write_text("newer")
        _git(tmp_path, "commit", "-qam", "newer release")
        _git(tmp_path, "tag", "v99.2.0")
        _git(tmp_path, "checkout", "-q", previous)
    elif state == "guide-fix":
        (tmp_path / "UPGRADING.md").write_text("## 100.0: Upgrade the UI\n")
        _git(tmp_path, "add", "UPGRADING.md")
        _git(tmp_path, "commit", "-qm", "docs: add the missing upgrade section")
    elif state != "untagged":
        _git(tmp_path, "tag", "-am", "Release v99.1.0", "v99.1.0")
    if state == "published":
        (remote / "draft").unlink()
    if state in {"no-release", "duplicate"}:
        (remote / state).touch()

    proc = _run(
        release,
        _step("pending", id="diff")["run"],
        GITHUB_EVENT_NAME=event,
        GITHUB_RUN_ATTEMPT=attempt,
        RELEASE_PATHS=_jobs()["pending"]["env"]["RELEASE_PATHS"],
    )
    out = tmp_path / "output"
    if expected is None:
        assert proc.returncode != 0
        assert "Multiple releases for v99.1.0" in proc.stderr
        assert not out.exists()
        return
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert dict(line.split("=", 1) for line in out.read_text().splitlines()) == expected
    if state == "untagged" or attempt == "1":
        assert not (remote / "calls").exists()
    if state == "older":
        curl = tmp_path / "curl"
        curl.write_text("#!/bin/bash\nexit 1\n")
        curl.chmod(0o755)
        version = _run(release, _step("release", id="version")["run"])
        assert version.returncode == 0, version.stdout + version.stderr
        assert "new_tag=" not in out.read_text()


@pytest.mark.parametrize("step", ["pending", "changes", "version"])
@pytest.mark.parametrize("main_released", [True, False], ids=["main-released", "main-unreleased"])
def test_a_higher_tag_on_a_maintenance_branch_does_not_skip_main(release, step, main_released):
    tmp_path, _ = release
    _git(tmp_path, "init", "-q", "-b", "main")
    (tmp_path / "Dockerfile").write_text("FROM original\n")
    (tmp_path / "Dockerfile.worker").write_bytes((ROOT / "Dockerfile.worker").read_bytes())
    _git(tmp_path, "add", "Dockerfile", "Dockerfile.worker")
    _git(tmp_path, "commit", "-qm", "initial main tree")
    if main_released:
        _git(tmp_path, "tag", "v99.0.0")
    _git(tmp_path, "checkout", "-qb", "maintenance")
    # Both branches shipped the same Dockerfile edit in separate commits.
    (tmp_path / "Dockerfile").write_text("FROM updated\n")
    _git(tmp_path, "commit", "-qam", "maintenance release")
    _git(tmp_path, "tag", "-am", "Maintenance release", "v99.2.0")
    _git(tmp_path, "checkout", "-q", "main")
    (tmp_path / "Dockerfile").write_text("FROM updated\n")
    _git(tmp_path, "commit", "-qam", "fix: update the main image")
    (tmp_path / "README.md").write_text("A docs-only change at the tip of main.\n")
    _git(tmp_path, "add", "README.md")
    _git(tmp_path, "commit", "-qm", "docs: update the readme")

    curl = tmp_path / "curl"
    curl.write_text("#!/bin/bash\nprintf 404\n")
    curl.chmod(0o755)
    # The version step reads each exact image tag; none is published here.
    docker = tmp_path / "docker"
    docker.write_text('#!/bin/bash\necho "ERROR: docker.io/$4: not found" >&2\nexit 1\n')
    docker.chmod(0o755)
    job, step_id, expected = {
        "pending": ("pending", "diff", {"any": "true"}),
        "changes": ("release", "changes", {"ui": "true", "worker": "false" if main_released else "true"}),
        "version": ("release", "version", {"latest": "v99.2.0", "new_tag": "v99.2.1"}),
    }[step]
    proc = _run(
        release,
        _step(job, id=step_id)["run"],
        GITHUB_RUN_ATTEMPT="1",
        RELEASE_PATHS=_jobs()["pending"]["env"]["RELEASE_PATHS"],
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    out = tmp_path / "output"
    assert out.exists(), proc.stdout + proc.stderr
    assert dict(line.split("=", 1) for line in out.read_text().splitlines()) == expected


def _condition(expression, values):
    # The workflow expressions here use only context paths and boolean operators.
    expression = expression.removeprefix("$" + "{{").removesuffix("}}")
    expression = re.sub(r"(?:needs\.[\w.]+|cancelled\(\))", lambda m: repr(values[m[0]]), expression)
    expression = re.sub(r"!(?!=)", " not ", expression.replace("&&", " and ").replace("||", " or "))
    return bool(eval(f"({expression})", {"__builtins__": {}}))


@pytest.mark.parametrize(
    ("build", "new_tag", "resume_tag", "cancelled", "allowed", "inspect"),
    [
        pytest.param("success", "v99.1.0", "", False, True, False, id="retained-success"),
        pytest.param("skipped", "", "v99.1.0", False, True, True, id="full-rerun"),
        pytest.param("failure", "v99.1.0", "", False, False, False, id="failed-build"),
        pytest.param("failure", "", "v99.1.0", False, False, False, id="failed-build-with-draft"),
        pytest.param("skipped", "", "", False, False, False, id="no-version"),
        pytest.param("skipped", "", "v99.1.0", True, False, False, id="cancelled"),
    ],
)
def test_publish_requires_a_successful_build_or_registry_evidence(
    build, new_tag, resume_tag, cancelled, allowed, inspect
):
    jobs = _jobs()
    publish = jobs["publish"]
    assert {"pending", "release", "notes", "build"} <= set(publish["needs"])
    assert "!needs.pending.outputs.resume_tag" in jobs["ci"]["if"]
    values = {
        "cancelled()": cancelled,
        "needs.pending.result": "success",
        "needs.pending.outputs.resume_tag": resume_tag,
        "needs.build.result": build,
        "needs.release.result": "skipped" if inspect else "success",
        "needs.release.outputs.new_tag": new_tag,
        "needs.notes.result": "success",
    }
    assert _condition(publish["if"], values) is allowed
    if allowed:
        assert _condition(jobs["notes"]["if"], values)
        assert not _condition(publish["if"], {**values, "needs.notes.result": "failure"})
        assert publish["env"]["TAG"] == "${{ needs.release.outputs.new_tag || needs.pending.outputs.resume_tag }}"
        steps = publish["steps"]
        verify = _step("publish", id="recovery-images")
        assert _condition(verify["if"], values) is inspect
        assert steps.index(verify) < steps.index(_step("publish", name="Create and push tag"))


@pytest.mark.parametrize(
    ("missing", "malformed"),
    [
        pytest.param("", False, id="all-exact-tags"),
        pytest.param("cashpilot", False, id="missing-ui"),
        pytest.param("cashpilot-worker", False, id="missing-worker"),
        pytest.param("cashpilot-tunnel", False, id="missing-tunnel"),
        pytest.param("cashpilot-socket-proxy", False, id="missing-socket-proxy"),
        pytest.param("cashpilot-browser-chrome", False, id="missing-browser"),
        pytest.param("", True, id="malformed-digest"),
    ],
)
def test_full_rerun_checks_every_exact_image_tag(release, missing, malformed):
    tmp_path, remote = release
    docker = tmp_path / "docker"
    docker.write_text(
        "#!/bin/bash\n"
        '[[ "$*" == "buildx imagetools inspect $4 --format {{.Manifest.Digest}}" ]] || exit 2\n'
        'echo "$4" >> "$REMOTE/images"\n'
        '[[ "$4" != "drumsergio/$MISSING:99.1.0" ]] || exit 1\n'
        'printf "%s\\n" "$DIGEST"\n'
    )
    docker.chmod(0o755)
    digest = "sha256:" + ("z" if malformed else "a") * 64
    proc = _run(release, _step("publish", id="recovery-images")["run"], TAG="v99.1.0", MISSING=missing, DIGEST=digest)
    assert (proc.returncode == 0) is (not missing and not malformed), proc.stdout + proc.stderr
    probed = (remote / "images").read_text().splitlines()
    images = ["cashpilot", "cashpilot-worker", "cashpilot-tunnel", "cashpilot-socket-proxy", "cashpilot-browser-chrome"]
    if missing:
        images = images[: images.index(missing) + 1]
    if malformed:
        images = images[:1]
    assert probed == [f"drumsergio/{image}:99.1.0" for image in images]


@pytest.mark.parametrize("remote_tag", ["absent", "lightweight", "annotated", "moved"])
def test_tag_step_leaves_the_remote_tag_pointing_at_the_checkout(release, remote_tag):
    tmp_path, _ = release
    origin = tmp_path / "origin.git"
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "init", "--bare", "-q", str(origin))
    _git(tmp_path, "remote", "add", "origin", str(origin))
    _git(tmp_path, "commit", "-qm", "initial", "--allow-empty")
    initial = _git(tmp_path, "rev-parse", "HEAD")
    _git(tmp_path, "commit", "-qm", "checkout", "--allow-empty")
    checkout = _git(tmp_path, "rev-parse", "HEAD")
    if remote_tag == "lightweight":
        _git(tmp_path, "tag", "v99.1.0")
    elif remote_tag in {"annotated", "moved"}:
        _git(tmp_path, "tag", "-am", "Release v99.1.0", "v99.1.0", initial if remote_tag == "moved" else checkout)
    if remote_tag != "absent":
        _git(tmp_path, "push", "origin", "refs/tags/v99.1.0")
    if remote_tag == "moved":
        _git(tmp_path, "tag", "-fam", "Local release v99.1.0", "v99.1.0", checkout)

    proc = _run(release, _step("publish", name="Create and push tag")["run"], TAG="v99.1.0", DEPLOY_KEY="")
    assert (proc.returncode == 0) is (remote_tag != "moved"), proc.stdout + proc.stderr
    assert _git(origin, "rev-parse", "refs/tags/v99.1.0^{commit}") == (initial if remote_tag == "moved" else checkout)


@pytest.fixture
def tagged_release(release):
    tmp_path, _ = release
    origin = tmp_path / "origin.git"
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "init", "--bare", "-q", str(origin))
    _git(tmp_path, "remote", "add", "origin", str(origin))
    _git(tmp_path, "commit", "-qm", "initial", "--allow-empty")
    _git(tmp_path, "commit", "-qm", "checkout", "--allow-empty")
    proc = _run(release, _step("publish", name="Create and push tag")["run"], TAG="v99.1.0", DEPLOY_KEY="")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    return release


def _ship(release, *, fail_upload="", bundle_extra="first", bundle_sha=None, build=None, tag_commit=None):
    tmp_path, _ = release
    checkout = build or _git(tmp_path, "rev-parse", "HEAD")
    runner = tmp_path / "runner"
    assets = runner / "assets"
    assets.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["bash", ".github/scripts/release-assets.sh", "render", "v99.1.0", str(assets)],
        cwd=ROOT,
        env=RENDER_ENV,
        check=True,
        capture_output=True,
    )
    files = {name: hashlib.sha256((assets / name).read_bytes()).hexdigest() for name in SUBJECTS}
    bundle = runner / "bundle.json"
    bundle.write_text(json.dumps({**files, "test-instance": bundle_extra, "source-sha": bundle_sha or checkout}))
    return _run(
        release,
        _step("publish", name="Upload the assets, then check them as a user would")["run"],
        RUNNER_TEMP=str(runner),
        TAG="v99.1.0",
        RELEASE_ID="10",
        GITHUB_SHA=checkout,
        TAG_COMMIT=tag_commit or checkout,
        BUNDLE=str(bundle),
        FAIL_UPLOAD=fail_upload,
    )


def _calls(remote):
    return [json.loads(line) for line in (remote / "calls").read_text().splitlines()]


def _publishes(call):
    return call[:3] == ["api", "-X", "PATCH"] or call[:2] == ["release", "edit"]


def test_failed_upload_leaves_draft_and_retry_reuses_assets(tagged_release):
    _, remote = tagged_release
    first = _ship(tagged_release, fail_upload="docker-compose.worker.yml")
    assert first.returncode != 0
    assert (remote / "draft").exists()
    assert not any(_publishes(call) for call in _calls(remote))
    existing = {f.name: f.read_bytes() for f in (remote / "assets").iterdir()}

    bad_retry = _ship(tagged_release, fail_upload="docker-compose.worker.yml", bundle_extra="retry")
    assert bad_retry.returncode != 0
    assert {f.name: f.read_bytes() for f in (remote / "assets").iterdir()} == existing
    assert existing

    retry = _ship(tagged_release, bundle_extra="retry")
    assert retry.returncode == 0, retry.stdout + retry.stderr
    calls = _calls(remote)
    assert not any("--clobber" in call for call in calls)
    assert not (remote / "draft").exists()
    assert [call for call in calls if _publishes(call)] == [
        [
            "api",
            "-X",
            "PATCH",
            "repos/example/project/releases/10",
            "-F",
            "draft=false",
            "-f",
            "make_latest=true",
            "--silent",
        ]
    ]
    assert {f.name for f in (remote / "assets").iterdir()} == {*SUBJECTS, BUNDLE}


def test_bad_existing_asset_blocks_publish_and_is_preserved(tagged_release):
    _, remote = tagged_release
    corrupt = remote / "assets" / "docker-compose.yml"
    corrupt.write_text("corrupt")
    proc = _ship(tagged_release)
    assert proc.returncode != 0
    assert corrupt.read_text() == "corrupt"
    assert (remote / "draft").exists()


def test_only_an_incomplete_asset_is_replaced(tagged_release):
    _, remote = tagged_release
    starter = "docker-compose.worker.yml"
    assert _ship(tagged_release, fail_upload=starter).returncode != 0
    existing = remote / "assets" / "docker-compose.yml"
    previous = existing.read_bytes()
    (remote / "assets" / starter).touch()
    (remote / "starter").write_text(starter)

    proc = _ship(tagged_release)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert not (remote / "starter").exists()
    assert not (remote / "draft").exists()
    assert existing.read_bytes() == previous


def test_verified_public_release_can_be_retried_without_writes(tagged_release):
    _, remote = tagged_release
    first = _ship(tagged_release)
    assert first.returncode == 0, first.stdout + first.stderr
    assert not (remote / "draft").exists()
    prior = len(_calls(remote))
    retry = _ship(tagged_release, bundle_extra="retry")
    assert retry.returncode == 0, retry.stdout + retry.stderr
    assert not any(call[1] in {"upload", "delete-asset", "edit", "-X"} for call in _calls(remote)[prior:])
    assert json.loads((remote / "assets" / BUNDLE).read_text())["test-instance"] == "first"


def test_older_draft_is_published_without_changing_latest(tagged_release):
    _, remote = tagged_release
    (remote / "newer").touch()
    (remote / "latest").write_text("v99.2.0")
    proc = _ship(tagged_release)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert not (remote / "draft").exists()
    assert (remote / "latest").read_text() == "v99.2.0"


@pytest.mark.parametrize(
    ("state", "expected"),
    [
        ("draft", {"id": "10", "draft": "true"}),
        ("published", {"id": "10", "draft": "false"}),
        ("no-release", {"id": "", "draft": "false"}),
        ("duplicate", None),
    ],
)
def test_publish_job_resolves_one_release_id(release, state, expected):
    tmp_path, remote = release
    if state == "published":
        (remote / "draft").unlink()
    elif state != "draft":
        (remote / state).touch()
    proc = _run(release, _step("publish", id="release-state")["run"], TAG="v99.1.0")
    if expected is None:
        assert proc.returncode != 0
        assert "Multiple releases for v99.1.0" in proc.stderr
    else:
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert dict(line.split("=", 1) for line in (tmp_path / "output").read_text().splitlines()) == expected
        draft = _step("publish", name="Create GitHub Release draft")
        ship = _step("publish", name="Upload the assets, then check them as a user would")
        assert draft["id"] == "draft"
        assert draft["if"] == "!steps.release-state.outputs.id"
        assert ship["env"]["RELEASE_ID"] == "${{ steps.release-state.outputs.id || steps.draft.outputs.id }}"
        assert ship["env"]["TAG_COMMIT"] == "${{ steps.tag.outputs.commit }}"


def test_identical_assets_attested_at_another_commit_block_publication(tagged_release):
    _, remote = tagged_release
    proc = _ship(tagged_release, bundle_sha="b" * 40)
    assert proc.returncode != 0
    assert (remote / "draft").exists()
    assert any(call[:2] == ["attestation", "verify"] for call in _calls(remote))


def test_an_extra_asset_blocks_publication(tagged_release):
    _, remote = tagged_release
    stale = remote / "assets" / "docker-compose.stale.yml"
    stale.write_text("stale")
    proc = _ship(tagged_release)
    assert proc.returncode != 0
    assert "Unexpected assets" in proc.stdout + proc.stderr
    assert (remote / "draft").exists()
    assert stale.read_text() == "stale"


@pytest.mark.parametrize("change", ["tag-moved", "tag-deleted", "asset-added"])
def test_change_during_latest_selection_blocks_publication(tagged_release, change):
    tmp_path, remote = tagged_release
    command = {
        "tag-moved": 'git --git-dir=origin.git update-ref refs/tags/v99.1.0 "$(git rev-parse HEAD~1)"',
        "tag-deleted": "git --git-dir=origin.git update-ref -d refs/tags/v99.1.0",
        "asset-added": 'touch "$REMOTE/assets/late.yml"',
    }[change]
    # Inject the change while selecting Latest, after downloads and attestation.
    sort = tmp_path / "sort"
    sort.write_text(f'#!/bin/bash\nset -e\n{command}\nPATH="${{PATH#*:}}" exec sort "$@"\n')
    sort.chmod(0o755)
    proc = _ship(tagged_release)
    assert proc.returncode != 0, proc.stdout + proc.stderr
    assert ("assets changed" if change == "asset-added" else "remote tag v99.1.0") in proc.stdout
    assert (remote / "draft").exists()
    assert not any(_publishes(call) for call in _calls(remote))


def test_a_draft_marked_as_a_prerelease_is_published_without_latest(tagged_release):
    """Someone can edit the draft into a pre-release while it waits. It still
    publishes, but it must not take Latest from the last stable release."""
    _, remote = tagged_release
    (remote / "prerelease").touch()
    proc = _ship(tagged_release)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    patches = [call for call in _calls(remote) if _publishes(call)]
    assert patches and "make_latest=false" in patches[-1]


@pytest.mark.parametrize("dropped", [*MAIN, *OLD_COMPOSE])
def test_a_manifest_that_skips_a_compose_file_is_refused(tmp_path, dropped):
    assets = tmp_path / "assets"
    subprocess.run(
        ["bash", ".github/scripts/release-assets.sh", "render", "v99.1.0", str(assets)],
        cwd=ROOT,
        env=RENDER_ENV,
        check=True,
        capture_output=True,
    )
    good = subprocess.run(
        ["bash", ".github/scripts/release-assets.sh", "check", str(assets)], cwd=ROOT, capture_output=True, text=True
    )
    assert good.returncode == 0, good.stdout + good.stderr
    sums = assets / "SHA256SUMS"
    sums.write_text("".join(line for line in sums.read_text().splitlines(True) if dropped not in line))
    bad = subprocess.run(
        ["bash", ".github/scripts/release-assets.sh", "check", str(assets)], cwd=ROOT, capture_output=True, text=True
    )
    assert bad.returncode != 0
    assert "must list exactly" in bad.stdout


DESKTOP_FILES = (
    "CashPilot-Desktop-darwin-amd64.zip",
    "CashPilot-Desktop-darwin-arm64.zip",
    "CashPilot-Desktop-linux-amd64.tar.gz",
    "CashPilot-Desktop-linux-arm64.tar.gz",
    "CashPilot-Desktop-windows-amd64-setup.exe",
    "CashPilot-Desktop-windows-amd64.exe",
    "CashPilot-Desktop-windows-arm64-setup.exe",
    "CashPilot-Desktop-windows-arm64.exe",
)


def _assets(*args):
    script = ROOT / ".github/scripts/release-assets.sh"
    result = subprocess.run(["bash", script, *args], cwd=ROOT, env=RENDER_ENV, capture_output=True, text=True)
    print(result.stdout, result.stderr)
    return result


@pytest.fixture
def desktop_files(tmp_path):
    folder = tmp_path / "desktop"
    folder.mkdir()
    for name in DESKTOP_FILES:
        (folder / name).write_text(name)
    return folder


@pytest.fixture
def rendered(tmp_path):
    out = tmp_path / "published"
    assert _assets("render", "v99.1.0", str(out)).returncode == 0
    return out


def _resum(folder):
    """A hand-made SHA256SUMS that matches whatever the files say."""
    files = sorted(folder.glob("docker-compose*.yml"))
    (folder / "SHA256SUMS").write_text(
        "".join(f"{hashlib.sha256(f.read_bytes()).hexdigest()}  {f.name}\n" for f in files)
    )


def test_rendered_install_files_match_their_release(rendered):
    assert _assets("pins", "v99.1.0", str(rendered)).returncode == 0
    assert _assets("pins", "v99.1.4", str(rendered)).returncode == 0
    wrong = _assets("pins", "v99.2.0", str(rendered))
    assert wrong.returncode != 0 and "not 99.2" in wrong.stdout


@pytest.mark.parametrize("image", ["cashpilot:98.0", "cashpilot-worker:98.0", "cashpilot:latest", "cashpilot"])
@pytest.mark.parametrize("name", ["docker-compose.yml", "docker-compose.worker.yml", "docker-compose.fleet.yml"])
def test_one_wrong_image_is_refused_though_the_checksums_match(rendered, name, image):
    """v3.7.3 was made by hand with files that installed 3.6 and a SHA256SUMS that agreed with them."""
    path = rendered / name
    text = path.read_text() if path.exists() else (rendered / "docker-compose.yml").read_text()
    path.write_text(text + f"\n    # image: drumsergio/{image}\n")
    _resum(rendered)
    result = _assets("pins", "v99.1.0", str(rendered))
    assert result.returncode != 0
    assert f"{name} of v99.1.0 names drumsergio/{image}, not 99.1" in result.stdout


@pytest.mark.parametrize(
    "line",
    [
        "image: docker.io/drumsergio/cashpilot:98.0",
        "image: ${CASHPILOT_IMAGE:-drumsergio/cashpilot:98.0}",
        'image: "drumsergio/cashpilot:99.1@sha256:' + "a" * 64 + '"',
    ],
)
def test_other_spellings_of_a_wrong_image_are_refused(rendered, line):
    path = rendered / "docker-compose.yml"
    path.write_text(path.read_text() + f"\n    {line}\n")
    _resum(rendered)
    result = _assets("pins", "v99.1.0", str(rendered))
    assert result.returncode != 0 and "docker-compose.yml of v99.1.0 names drumsergio/cashpilot" in result.stdout


@pytest.mark.parametrize("missing", SUBJECTS)
def test_a_release_without_its_install_files_is_refused(rendered, missing):
    (rendered / missing).unlink()
    result = _assets("pins", "v99.1.0", str(rendered))
    assert result.returncode != 0 and f"has no {missing}" in result.stdout


def _without_old_compose(folder):
    for name in OLD_COMPOSE:
        (folder / name).unlink()
    _resum(folder)


def test_only_a_release_before_the_old_compose_files_is_complete_without_them(rendered):
    """v4.0.3 and older never had them. From v4.0.4 on, a release without them is refused by name."""
    _without_old_compose(rendered)
    for name in MAIN:
        path = rendered / name
        path.write_text(path.read_text().replace(":99.1", ":4.0"))
    _resum(rendered)
    assert _assets("check", str(rendered)).returncode == 0
    assert _assets("pins", "v4.0.3", str(rendered)).returncode == 0
    refused = _assets("pins", "v4.0.4", str(rendered))
    assert refused.returncode != 0 and f"v4.0.4 has no {OLD_COMPOSE[0]}" in refused.stdout


@pytest.mark.parametrize(
    ("tag", "has"),
    [("v3.99.99", 0), ("v4.0.3", 0), ("v4.0.4", 1), ("v4.0.10", 1), ("v4.1.0", 1), ("v5.0.0", 1)],
)
def test_the_version_decides_which_files_are_rendered_and_expected(tmp_path, tag, has):
    files = {*MAIN, "SHA256SUMS", *(OLD_COMPOSE if has else ())}
    assert _assets("render", tag, str(tmp_path)).returncode == 0
    assert {path.name for path in tmp_path.iterdir()} == files
    assert _assets("check", str(tmp_path)).returncode == _assets("pins", tag, str(tmp_path)).returncode == 0
    assert set(_assets("names", "server", tag).stdout.split()) == {*files, BUNDLE}


def test_the_copies_have_the_pins_of_the_rendered_files(rendered):
    for main, copy in zip(MAIN, OLD_COMPOSE, strict=True):
        assert (rendered / copy).read_text() == (rendered / main).read_text()
        assert "drumsergio/cashpilot-worker:99.1" in (rendered / copy).read_text()


def test_a_tool_that_fails_stops_the_render(tmp_path):
    script = ROOT / ".github/scripts/release-assets.sh"
    env = {**RENDER_ENV, "CASHPILOT_TOOLS": "false"}
    result = subprocess.run(["bash", script, "render", "v99.1.0", tmp_path], cwd=ROOT, env=env)
    assert result.returncode != 0 and not (tmp_path / "SHA256SUMS").exists()


@pytest.mark.parametrize("broken", ["", "render", "check"])
def test_the_install_files_are_tried_before_an_image_is_published(tmp_path, broken):
    """The publish job makes them after the images and the tag, when a failure would come too late."""
    jobs = _jobs()
    steps, trial = jobs["release"]["steps"], _step("release", name="Try to render the install files")
    assert steps.index(trial) > steps.index(_step("release", id="version"))
    assert trial["if"] == "steps.version.outputs.new_tag" and "continue-on-error" not in trial
    assert trial["env"] == {"NEW_TAG": "${{ steps.version.outputs.new_tag }}"}
    assert "release" in jobs["build"]["needs"] and "always()" not in jobs["build"]["if"]

    env = RENDER_ENV | {"NEW_TAG": "v99.1.0", "RUNNER_TEMP": str(tmp_path)}
    if broken:
        tool = tmp_path / "tool"
        tool.write_text("#!/bin/sh\nexit 1\n" if broken == "render" else '#!/bin/sh\ncp "$2" "$3"\n')
        tool.chmod(0o755)
        env["CASHPILOT_TOOLS"] = str(tool)
    if broken == "check":
        (tmp_path / "bin").mkdir()
        real = shutil.which("sha256sum")
        fake = tmp_path / "bin/sha256sum"
        fake.write_text(f'#!/bin/sh\n[ "$1" != -c ] || exit 1\nexec {real} "$@"\n')
        fake.chmod(0o755)
        env["PATH"] = f"{tmp_path / 'bin'}:{env['PATH']}"
    command = ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", trial["run"]]
    done = subprocess.run(command, cwd=ROOT, env=env, capture_output=True, text=True)
    assert (done.returncode == 0) == (not broken), done.stdout + done.stderr
    if broken != "render":
        assert {path.name for path in (tmp_path / "render-trial").iterdir()} == set(SUBJECTS)


@pytest.mark.parametrize("line", ["", "not-a-hash  docker-compose.fleet.yml\n"])
def test_an_install_file_without_a_valid_checksum_is_refused(rendered, line):
    (rendered / "docker-compose.fleet.yml").write_text((rendered / "docker-compose.yml").read_text())
    with (rendered / "SHA256SUMS").open("a") as sums:
        sums.write(line)
    result = _assets("pins", "v99.1.0", str(rendered))
    assert result.returncode != 0 and "no matching line for docker-compose.fleet.yml" in result.stdout


def test_every_published_or_edited_release_is_checked():
    text = (ROOT / ".github/workflows/release-install-files.yml").read_text(encoding="utf-8")
    workflow = yaml.safe_load(text)
    triggers = workflow.get("on", workflow.get(True))
    assert set(triggers["release"]["types"]) == {"published", "edited"}
    assert '.github/scripts/release-assets.sh pins "$TAG"' in text


def test_desktop_files_have_checksums_of_their_own(tmp_path, desktop_files):
    out = tmp_path / "out"
    assert _assets("render", "v0.0.1", out, desktop_files).returncode == 0
    for name, files in [
        ("SHA256SUMS", ["docker-compose.yml", "docker-compose.worker.yml"]),
        ("CashPilot-Desktop-SHA256SUMS", DESKTOP_FILES),
    ]:
        assert sorted(x.split()[1] for x in (out / name).read_text().splitlines()) == sorted(files)
    assert _assets("check", out).returncode == _assets("check", out, "desktop").returncode == 0
    (out / "CashPilot-Desktop-SHA256SUMS").unlink()
    assert _assets("check", out).returncode == 0
    assert _assets("check", out, "desktop").returncode != 0


@pytest.mark.parametrize("name", DESKTOP_FILES)
@pytest.mark.parametrize("fault", ["missing", "empty"])
def test_a_missing_desktop_file_stops_the_run(tmp_path, desktop_files, name, fault):
    if fault == "missing":
        (desktop_files / name).unlink()
    else:
        (desktop_files / name).write_text("")
    result = _assets("render", "v0.0.1", tmp_path / "out", desktop_files)
    assert result.returncode != 0 and name in result.stdout
    assert not (tmp_path / "out/SHA256SUMS").exists()


def test_an_extra_desktop_file_stops_the_run(tmp_path, desktop_files):
    (desktop_files / "extra.zip").write_text("x")
    result = _assets("render", "v0.0.1", tmp_path / "out", desktop_files)
    assert result.returncode != 0 and "extra.zip" in result.stdout


@pytest.mark.parametrize("name", DESKTOP_FILES)
def test_a_changed_byte_in_a_desktop_file_stops_the_run(tmp_path, desktop_files, name):
    out = tmp_path / "out"
    assert _assets("render", "v0.0.1", out, desktop_files).returncode == 0
    data = bytearray((out / name).read_bytes())
    data[0] ^= 1
    (out / name).write_bytes(data)
    result = _assets("check", out, "desktop")
    assert result.returncode != 0 and f"{name}: FAILED" in result.stdout


def test_a_leading_zero_tag_never_counts_as_a_release(release):
    """v99.1.01 is not a version CashPilot's semver accepts, so a descendant
    with that tag must not make the release think this commit already shipped."""
    tmp_path, _ = release
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "commit", "-qm", "previous release", "--allow-empty")
    _git(tmp_path, "tag", "v99.0.0")
    (tmp_path / "Dockerfile").write_text("changed")
    _git(tmp_path, "add", "Dockerfile")
    _git(tmp_path, "commit", "-qm", "release change")
    checkout = _git(tmp_path, "rev-parse", "HEAD")
    _git(tmp_path, "commit", "-qm", "later", "--allow-empty")
    _git(tmp_path, "tag", "v99.1.01")
    _git(tmp_path, "checkout", "-q", checkout)
    proc = _run(
        release,
        _step("pending", id="diff")["run"],
        GITHUB_RUN_ATTEMPT="1",
        RELEASE_PATHS=_jobs()["pending"]["env"]["RELEASE_PATHS"],
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert (tmp_path / "output").read_text().strip() == "any=true"


def test_refreshing_a_draft_keeps_its_tag():
    # A PATCH without tag_name turns a draft's tag into untagged-<hash>, and
    # ship then refuses the release (v3.7.0 re-run, 2026-12-11).
    run = _step("publish", name="Refresh notes on an existing draft")["run"]
    assert '--field "tag_name=$TAG"' in run


def test_release_assets_attestation_retries_then_fails_the_job():
    first = _step("publish", id="attest")
    second = _step("publish", id="attest-2")
    last = _step("publish", id="attest-3")
    assert first["continue-on-error"] is True
    assert second["continue-on-error"] is True
    assert "continue-on-error" not in last
    assert first["uses"] == second["uses"] == last["uses"]
    assert first["with"] == second["with"] == last["with"]
    assert second["if"] == "steps.attest.outcome == 'failure'"
    assert last["if"] == "steps.attest.outcome == 'failure' && steps.attest-2.outcome == 'failure'"
    ship = _step("publish", name="Upload the assets, then check them as a user would")
    # A failed try can still report a bundle-path it never wrote, so each
    # candidate counts only when its own try succeeded, in try order.
    assert ship["env"]["BUNDLE"] == (
        "${{ (steps.attest.outcome == 'success' && steps.attest.outputs.bundle-path)"
        " || (steps.attest-2.outcome == 'success' && steps.attest-2.outputs.bundle-path)"
        " || (steps.attest-3.outcome == 'success' && steps.attest-3.outputs.bundle-path) }}"
    )


DESKTOP_RELEASED = list(DESKTOP_FILES)  # all eight, the four Windows builds included
DESKTOP_RELEASED += ["CashPilot-Desktop-provenance.intoto.jsonl", "CashPilot-Desktop-SHA256SUMS"]


def _add_desktop(remote, names):
    for name in names:
        (remote / "assets" / name).write_text(name)


def test_a_public_release_with_the_complete_desktop_files_can_be_retried(tagged_release):
    _, remote = tagged_release
    assert _ship(tagged_release).returncode == 0
    _add_desktop(remote, DESKTOP_RELEASED)
    before = {f.name: f.read_bytes() for f in (remote / "assets").iterdir()}
    prior = len(_calls(remote))
    retry = _ship(tagged_release, bundle_extra="retry")
    assert retry.returncode == 0, retry.stdout + retry.stderr
    assert not any("-X" in call for call in _calls(remote)[prior:])
    assert {f.name: f.read_bytes() for f in (remote / "assets").iterdir()} == before
    # The server's own files are still checked.
    (remote / "assets/docker-compose.yml").write_text("changed")
    assert _ship(tagged_release).returncode != 0


@pytest.mark.parametrize("missing", DESKTOP_RELEASED)
def test_a_retry_names_an_unfinished_desktop_publication(tagged_release, missing):
    _, remote = tagged_release
    assert _ship(tagged_release).returncode == 0
    _add_desktop(remote, [name for name in DESKTOP_RELEASED if name != missing])
    retry = _ship(tagged_release)
    assert retry.returncode != 0 and "The Desktop files of v99.1.0 are not complete" in retry.stdout


def test_desktop_files_on_a_draft_or_an_unexpected_asset_are_refused(tagged_release):
    _, remote = tagged_release
    _add_desktop(remote, DESKTOP_RELEASED)
    draft = _ship(tagged_release)
    assert draft.returncode != 0 and "Unexpected assets" in draft.stdout and (remote / "draft").exists()
    for name in DESKTOP_RELEASED:
        (remote / "assets" / name).unlink()
    assert _ship(tagged_release).returncode == 0
    # Every Desktop file is published now, so a stray one that is not on the list is refused.
    _add_desktop(remote, [*DESKTOP_RELEASED, "CashPilot-Desktop-unexpected.exe"])
    public = _ship(tagged_release)
    assert public.returncode != 0 and "Unexpected assets" in public.stdout
