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
RELEASE_ENV = {
    "RELEASE_BUILD": "true",
    "GITHUB_REF": "refs/heads/main",
    "GITHUB_REPOSITORY": "GeiserX/CashPilot",
    "GITHUB_WORKFLOW_REF": "GeiserX/CashPilot/.github/workflows/release.yml@refs/heads/main",
}


def workflow(name):
    return yaml.load((WORKFLOWS / f"{name}.yml").read_text(), Loader=yaml.BaseLoader)


def test_release_announces_only_after_the_gated_build():
    release = workflow("release")["jobs"]
    assert release["build"]["uses"] == "./.github/workflows/build.yml"
    assert release["build"]["needs"] == ["release", "notes"]
    assert release["build"]["with"]["version"] == "${{ needs.release.outputs.new_tag }}"
    assert "build" in release["publish"]["needs"]
    assert "always()" not in release["publish"]["if"]
    assert all(job.get("uses") != "./.github/workflows/trivy.yml" for job in release.values())


@pytest.mark.parametrize(
    ("candidate", "expected"),
    [("v3.3.1", "false"), ("v3.3.11", "true")],
    ids=["older-retry", "newest-release"],
)
def test_only_the_highest_published_stable_version_takes_github_latest(tmp_path, candidate, expected):
    # The release is created as a draft. release-assets.sh ship publishes it
    # and picks Latest at that moment, with this same selection.
    steps = workflow("release")["jobs"]["publish"]["steps"]
    draft = next(step for step in steps if step.get("name") == "Create GitHub Release draft")
    assert draft["with"]["draft"] == "true"
    assert "make_latest" not in draft["with"]
    stub(
        tmp_path,
        "gh",
        """[[ "$1 $2 $3 $4" == 'api --paginate repos/GeiserX/CashPilot/releases?per_page=100 --jq' ]] || exit 2
printf '%s\\n' "$RELEASE_PAGES" | jq -c "$5"
""",
    )
    releases = [
        [{"id": 1, "tag_name": "v3.3.2", "draft": False, "prerelease": False}],
        [
            {"id": 2, "tag_name": "v3.3.10", "draft": False, "prerelease": False},
            {"id": 3, "tag_name": "v4.0.0", "draft": True, "prerelease": False},
            {"id": 4, "tag_name": "v4.0.1", "draft": False, "prerelease": True},
            {"id": 5, "tag_name": "v5.0.0-rc.1", "draft": False, "prerelease": False},
            {"id": 6, "tag_name": "v5.00.0", "draft": False, "prerelease": False},
        ],
    ]
    result = run(
        tmp_path,
        '.github/scripts/release-assets.sh latest "$TAG"',
        TAG=candidate,
        GITHUB_REPOSITORY=RELEASE_ENV["GITHUB_REPOSITORY"],
        RELEASE_PAGES="\n".join(json.dumps(page) for page in releases),
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert result.stdout == f"{expected}\n"


def test_manual_dispatch_and_auto_release_do_not_share_a_concurrency_group():
    build = workflow("build")
    release = workflow("release")
    assert "concurrency" not in build
    # Only a release shares a lock, and only with the one weekly rebuild of the browser image.
    lock = build["jobs"]["verify-tags"]["concurrency"]
    assert lock == {
        "group": "${{ inputs.release_build && 'browser-image-series' || format('verify-tags-{0}', github.run_id) }}",
        "cancel-in-progress": "false",
    }
    browser = workflow("browser-image")
    assert browser["concurrency"] == {
        "group": "browser-image-${{ inputs.version != '' && github.run_id || 'rebuild' }}",
        "cancel-in-progress": "false",
    }
    holders = {
        (path.stem, name)
        for path in WORKFLOWS.glob("*.yml")
        for name, job in workflow(path.stem)["jobs"].items()
        if "browser-image-series" in str(job.get("concurrency"))
    }
    assert holders == {("build", "verify-tags"), ("browser-image", "move-series")}
    move = browser["jobs"]["move-series"]
    assert move["concurrency"] == {"group": "browser-image-series", "cancel-in-progress": "false"}
    assert move["if"] == "needs.plan.outputs.series != ''"
    assert "release_build" not in build["on"]["workflow_dispatch"]["inputs"]
    assert release["concurrency"] == {"group": "auto-release-${{ github.ref }}", "cancel-in-progress": "false"}
    assert release["jobs"]["build"]["with"]["release_build"] == "true"


def test_auto_release_checks_the_baked_version_before_promoting():
    release_build = workflow("release")["jobs"]["build"]
    assert release_build["uses"] == "./.github/workflows/build.yml"
    assert release_build["with"]["version"] == "${{ needs.release.outputs.new_tag }}"
    steps = workflow("build")["jobs"]["verify-tags"]["steps"]
    check_version = next(step for step in steps if step.get("id") == "check-version")
    promote = next(step for step in steps if step.get("id") == "promote")
    assert check_version["if"] == "inputs.release_build"
    assert check_version["env"]["VERSION"] == "${{ inputs.version }}"
    assert steps.index(check_version) < steps.index(promote)


def test_manual_and_reusable_builds_share_the_digest_gate():
    doc = workflow("build")
    assert {"workflow_call", "workflow_dispatch"} <= set(doc["on"])
    jobs = doc["jobs"]
    promotion = jobs["verify-tags"]
    assert {"build-ui", "build-worker", "build-tunnel"} <= set(promotion["needs"])
    assert "!failure()" in promotion["if"]
    assert "matrix" not in promotion.get("strategy", {})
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
        assert promotion["env"][f"{env}_DIGEST"] == f"${{{{ needs.{job_id}.outputs.digest }}}}"
        assert f'drumsergio/cashpilot{suffix} "${env}_DIGEST" "${env}_TAGS"' in promote["run"]
        assert "${{ needs.resolve-tags.outputs.version }}" in build["with"]["build-args"]
        assert "linux/amd64 linux/arm64" in scan["run"]


def test_each_image_bakes_the_attempt_that_built_it():
    jobs = workflow("build")["jobs"]
    for job in ("build-ui", "build-worker", "build-tunnel"):
        build = next(step for step in jobs[job]["steps"] if step.get("id") == "build")
        assert build["with"]["labels"] == "io.cashpilot.build-run=${{ github.run_id }}-${{ github.run_attempt }}"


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


@pytest.mark.parametrize("ref", ["refs/heads/main", "refs/heads/MAIN", "refs/tags/main"])
def test_only_the_exact_main_ref_can_release(tmp_path, ref):
    pending = workflow("release")["jobs"]["pending"]
    diff = next(step["run"] for step in pending["steps"] if step.get("id") == "diff")
    stub(tmp_path, "git", 'echo "git called" >&2')
    outputs = tmp_path / "outputs"
    result = run(tmp_path, diff, GITHUB_REF=ref, GITHUB_OUTPUT=str(outputs))
    assert result.returncode == 0, result.stderr
    if ref == "refs/heads/main":
        assert outputs.read_text() == "any=true\n"
    else:
        assert outputs.read_text() == "any=false\n"
        assert "git called" not in result.stderr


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
    env_file = tmp_path / "env"
    index = image_index(("amd64", AMD64), ("arm64", ARM64))
    result = run(tmp_path, weekly_step(), REPO=REPO, MANIFEST=index, GITHUB_ENV=str(env_file))
    assert result.returncode == 0, result.stderr
    scans = [log for log in result.stdout.splitlines() if log.startswith("scan: ")]
    assert len(scans) == 2
    assert "--platform linux/amd64" in scans[0] and scans[0].endswith(f"{REPO}@{AMD64}")
    assert "--platform linux/arm64" in scans[1] and scans[1].endswith(f"{REPO}@{ARM64}")
    # The signature step after it checks this same tag.
    assert env_file.read_text() == f"REF={REPO}:1.2.3\n"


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
if [[ "$3" == create ]]; then
    touch "$CALLS.created"
elif [[ ! -e "$CALLS.created" ]]; then
    echo "ERROR: docker.io/$4: not found" >&2
    exit 1
else
    printf "%s\\n" "$PUBLISHED"
fi
""",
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
    create = next(i for i, command in enumerate(commands) if "imagetools create" in command)
    assert commands[create].endswith(f"--tag {REPO}:1.2.3 {REPO}@{INDEX}")
    assert commands[create + 1].split()[2:4] == ["inspect", f"{REPO}:1.2.3"]
    if published == INDEX:
        assert result.returncode == 0, result.stdout
        assert commands[create + 2].endswith(f"--tag {REPO}:1.2 {REPO}@{INDEX}")
        assert commands[create + 3].split()[2:4] == ["inspect", f"{REPO}:1.2"]
    else:
        assert result.returncode != 0
        assert f"expected {INDEX}" in result.stdout
        assert len(commands) == create + 2


@pytest.mark.parametrize(
    ("latest", "minor", "expected_aliases"),
    [
        ("latest", "1.2.9", ["latest"]),
        ("1.2.10", "1.2.10", []),
        ("1.2.9", "1.2.9", []),
        ("2.0.0", "1.2.8", ["1.2"]),
        ("1.2.9-rc.1", "1.2.8-rc.10", ["latest", "1.2"]),
        ("1.2.10-rc.1", "1.2.10-rc.2", []),
        ("1.2.9+previous", "1.2.9+other", []),
    ],
)
def test_each_alias_only_advances_from_its_current_registry_version(tmp_path, latest, minor, expected_aliases):
    calls = tmp_path / "calls"
    stub(
        tmp_path,
        "docker",
        """printf "%s\\n" "$*" >> "$CALLS"
if [[ "$3" == create ]]; then
    touch "$CALLS.created"
    exit 0
fi
case "$6" in
    '{{json .Image}}')
        case "$4" in *:latest) current=$LATEST ;; *) current=$MINOR ;; esac
        printf '{"linux/amd64":{"config":{"Env":["CASHPILOT_VERSION=%s"]}}}\\n' "$current"
        ;;
    '{{.Manifest.Digest}}')
        if [[ "$4:$LATEST" == *:latest:1.2.9 || "$4:$MINOR" == *:1.2:1.2.9 ]]; then
            printf '%s\\n' "$PUBLISHED"
            exit 0
        fi
        if [[ ! -e "$CALLS.created" ]]; then
            echo "ERROR: docker.io/$4: not found" >&2
            exit 1
        fi
        printf '%s\\n' "$PUBLISHED"
        ;;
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
    create = next(i for i, command in enumerate(commands) if "imagetools create" in command)
    assert sum("{{json .Image}}" in command for command in commands[:create]) == 2
    assert commands[create].split()[3:-1] == ["--tag", f"{REPO}:1.2.9"]
    assert commands[create + 1].split()[2:4] == ["inspect", f"{REPO}:1.2.9"]
    aliases = [f"{REPO}:{tag}" for tag in expected_aliases]
    if aliases:
        assert commands[create + 2].split()[3:-1] == [argument for tag in aliases for argument in ("--tag", tag)]
        assert [command.split()[3] for command in commands[create + 3 :]] == aliases
    else:
        assert len(commands) == create + 2


def test_promotion_stops_when_the_current_alias_cannot_be_read(tmp_path):
    stub(
        tmp_path,
        "docker",
        """case "$3:$4" in
    inspect:*:latest) echo "ERROR: registry connection timed out" >&2; exit 1 ;;
    inspect:*) echo "ERROR: docker.io/$4: not found" >&2; exit 1 ;;
    create:*) echo "unexpected write: $*" ;;
esac""",
    )
    result = run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS" 1.2.3',
        TAGS=f"{REPO}:1.2.3\n{REPO}:latest",
    )
    assert result.returncode != 0
    assert f"Could not inspect {REPO}:latest: ERROR: registry connection timed out" in result.stderr
    assert "unexpected write" not in result.stdout


@pytest.mark.parametrize(
    ("alias", "current"),
    [
        ("latest", ""),
        ("latest", "latest\n"),
        ("latest", "01.2.3"),
        ("latest", "1.2.3-rc.01"),
        ("latest", "1.2.3-rc..1"),
        ("1.2", "latest"),
    ],
)
def test_invalid_existing_alias_prevents_all_writes(tmp_path, alias, current):
    stub(
        tmp_path,
        "docker",
        """case "$3:$4" in
    inspect:"$ALIAS")
        jq -nc --arg current "$CURRENT" '{config:{Env:["CASHPILOT_VERSION=" + $current]}}'
        ;;
    inspect:*) echo "ERROR: $4: not found" >&2; exit 1 ;;
    create:*) echo "unexpected write: $*" ;;
esac""",
    )
    result = run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS" 1.2.3',
        TAGS=f"{REPO}:1.2.3\n{REPO}:{alias}",
        ALIAS=f"{REPO}:{alias}",
        CURRENT=current,
    )
    assert "unexpected write" not in result.stdout
    assert result.returncode != 0
    assert f"{REPO}:{alias}" in result.stderr


@pytest.mark.parametrize("arm_version", ["", "latest\n", "1.2.1\n", "1.2.2", None])
def test_every_runnable_alias_platform_must_report_the_same_valid_version(tmp_path, arm_version):
    config = {
        "linux/amd64": {"config": {"Env": ["CASHPILOT_VERSION=1.2.1"]}},
        "linux/arm64": {"config": {"Env": [] if arm_version is None else [f"CASHPILOT_VERSION={arm_version}"]}},
    }
    stub(
        tmp_path,
        "docker",
        """case "$3:$4" in
    inspect:*:latest) printf '%s\\n' "$CONFIG" ;;
    inspect:*) echo "ERROR: $4: not found" >&2; exit 1 ;;
    create:*) echo "unexpected write: $*"; exit 1 ;;
esac""",
    )
    result = run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS" 1.2.3',
        TAGS=f"{REPO}:1.2.3\n{REPO}:latest",
        CONFIG=json.dumps(config),
    )
    assert result.returncode != 0
    assert "unexpected write" not in result.stdout
    assert f"Could not read the version from {REPO}:latest" in result.stderr


@pytest.fixture
def release_promotion(tmp_path):
    """Exercise the workflow steps with persistent registry tags and injected write failures."""
    steps = workflow("build")["jobs"]["verify-tags"]["steps"]
    check_version = next(step["run"] for step in steps if step.get("id") == "check-version")
    promote = next(step["run"] for step in steps if step.get("id") == "promote")
    tags = tmp_path / "tags"
    tags.mkdir()
    stub(
        tmp_path,
        "docker",
        """if [[ "$1" == pull ]]; then exit 0; fi
if [[ "$1 $2" == 'image inspect' ]]; then
    echo 'CASHPILOT_VERSION=1.2.10'
    exit 0
fi
if [[ "$3" == create ]]; then
    shift 3
    ref=${!#}
    while [[ "$1" == --tag ]]; do
        name=${2##*/}
        if [[ "$name" == "$DENY" ]]; then
            if [[ -n "$STALE_ALIAS" ]]; then printf '%s\\n' "$STALE_ALIAS" > "$TAG_DIR/$name"; fi
            echo "403 writing $2" >&2
            exit 1
        fi
        printf '%s\\n' "${ref##*@}" > "$TAG_DIR/$name"
        shift 2
    done
    exit 0
fi
case "$4" in
    *@*) digest=${4##*@} ;;
    *)
        name=${4##*/}
        if [[ ! -f "$TAG_DIR/$name" ]]; then echo "ERROR: $4: not found" >&2; exit 1; fi
        digest=$(cat "$TAG_DIR/$name")
        ;;
esac
if [[ "$6" == '{{.Manifest.Digest}}' ]]; then
    printf '%s\\n' "$digest"
else
    case "$digest" in sha256:a*|sha256:b*|sha256:c*) build=123-1 ;; *) build=123-2 ;; esac
    arm64_version=1.2.10
    if [[ "$4" == drumsergio/cashpilot@* ]]; then arm64_version=$UI_ARM64_VERSION; fi
    if [[ "$4" == drumsergio/cashpilot-socket-proxy@* && -z "$PROXY_ENV" ]]; then
        printf '{"linux/amd64":{"config":{"Env":[],"Labels":{"io.cashpilot.build-run":"%s","org.opencontainers.image.version":"1.2.10"}}},"linux/arm64":{"config":{"Env":[]}}}\\n' "$build"
        exit 0
    fi
    printf '{"linux/amd64":{"config":{"Env":["CASHPILOT_VERSION=1.2.10"],"Labels":{"io.cashpilot.build-run":"%s"}}},"linux/arm64":{"config":{"Env":["CASHPILOT_VERSION=%s"]}}}\\n' "$build" "$arm64_version"
fi""",
    )

    def publish(
        ui=INDEX,
        worker=AMD64,
        tunnel=ARM64,
        deny="",
        stale_alias="",
        ui_arm64_version="1.2.10",
        proxy="",
        proxy_env="1",
    ):
        return run(
            tmp_path,
            f"{check_version}\n{promote}",
            VERSION="1.2.10",
            UI_TAGS="drumsergio/cashpilot:1.2.10\ndrumsergio/cashpilot:latest\ndrumsergio/cashpilot:1.2" if ui else "",
            WORKER_TAGS=(
                "drumsergio/cashpilot-worker:1.2.10\ndrumsergio/cashpilot-worker:latest\ndrumsergio/cashpilot-worker:1.2"
                if worker
                else ""
            ),
            TUNNEL_TAGS="drumsergio/cashpilot-tunnel:1.2.10" if tunnel else "",
            PROXY_TAGS="drumsergio/cashpilot-socket-proxy:1.2.10\ndrumsergio/cashpilot-socket-proxy:1.2"
            if proxy
            else "",
            PROXY_DIGEST=proxy,
            PROXY_ENV=proxy_env,
            UI_DIGEST=ui,
            WORKER_DIGEST=worker,
            TUNNEL_DIGEST=tunnel,
            TAG_DIR=str(tags),
            DENY=deny,
            STALE_ALIAS=stale_alias,
            UI_ARM64_VERSION=ui_arm64_version,
        )

    def published():
        return {tag.name: tag.read_text().strip() for tag in tags.iterdir()}

    return publish, published


def test_staged_index_with_an_empty_arm64_version_writes_no_tags(release_promotion):
    publish, published = release_promotion
    result = publish(ui_arm64_version="")
    assert published() == {}
    assert result.returncode != 0
    assert "Could not verify CASHPILOT_VERSION=1.2.10 in every scanned image" in result.stdout


def test_socket_proxy_version_is_checked_from_its_image_env_before_promotion(release_promotion):
    publish, published = release_promotion
    proxy = "sha256:" + "c" * 63 + "f"
    result = publish(proxy=proxy, proxy_env="")
    assert result.returncode != 0
    assert published() == {}
    assert "Could not read the version from drumsergio/cashpilot-socket-proxy@" in result.stderr

    result = publish(proxy=proxy)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "ok      drumsergio/cashpilot-socket-proxy@" in result.stdout
    assert published()["cashpilot-socket-proxy:1.2.10"] == proxy
    assert published()["cashpilot-socket-proxy:1.2"] == proxy


def test_socket_proxy_image_bakes_the_version_into_its_env():
    dockerfile = (ROOT / "rust" / "packaging" / "docker" / "Dockerfile.socket-proxy").read_text()
    assert "ENV CASHPILOT_VERSION=${CASHPILOT_VERSION}" in dockerfile


def test_auto_release_recovery_requires_the_socket_proxy_tag(tmp_path):
    jobs = workflow("release")["jobs"]
    recovery = next(step["run"] for step in jobs["publish"]["steps"] if step.get("id") == "recovery-images")
    stub(
        tmp_path,
        "docker",
        f"""case "$4" in
    drumsergio/cashpilot-socket-proxy:*) [[ -n "$PROXY_PUBLISHED" ]] || {{ echo "ERROR: $4: not found" >&2; exit 1; }} ;;
esac
echo {INDEX}""",
    )
    result = run(tmp_path, recovery, TAG="v1.2.10", PROXY_PUBLISHED="")
    assert result.returncode != 0
    assert "Could not verify the promoted image drumsergio/cashpilot-socket-proxy:1.2.10" in result.stdout
    assert run(tmp_path, recovery, TAG="v1.2.10", PROXY_PUBLISHED="1").returncode == 0


def test_auto_release_skips_a_version_whose_socket_proxy_tag_exists():
    bump = next(
        step["run"]
        for step in workflow("release")["jobs"]["release"]["steps"]
        if "is already published" in step.get("run", "")
    )
    assert "cashpilot-socket-proxy" in bump.split("for repo in", 1)[1].split(";", 1)[0]


def test_alias_failure_leaves_every_exact_tag_and_original_digests_can_retry(release_promotion):
    publish, published = release_promotion
    result = publish(deny="cashpilot-worker:latest")
    assert result.returncode != 0 and "403" in result.stderr
    expected = {"cashpilot:1.2.10": INDEX, "cashpilot-worker:1.2.10": AMD64, "cashpilot-tunnel:1.2.10": ARM64}
    assert {tag: digest for tag, digest in published().items() if tag.endswith(":1.2.10")} == expected
    result = publish()
    assert result.returncode == 0, result.stdout + result.stderr
    assert published() == {
        **expected,
        "cashpilot:latest": INDEX,
        "cashpilot:1.2": INDEX,
        "cashpilot-worker:latest": AMD64,
        "cashpilot-worker:1.2": AMD64,
    }


def test_alias_retry_repairs_a_wrong_digest_even_when_the_version_matches(release_promotion):
    publish, published = release_promotion
    wrong_digest = "sha256:" + "d" * 64
    result = publish(deny="cashpilot-worker:latest", stale_alias=wrong_digest)
    assert result.returncode != 0 and "403" in result.stderr
    assert published()["cashpilot-worker:latest"] == wrong_digest
    assert published()["cashpilot-worker:1.2.10"] == AMD64

    result = publish()
    assert result.returncode == 0, result.stdout + result.stderr
    assert published()["cashpilot-worker:latest"] == AMD64
    assert published()["cashpilot-worker:1.2.10"] == AMD64


@pytest.mark.parametrize("ui_only", [False, True], ids=["failed-worker-write", "existing-ui-only"])
def test_worker_only_cannot_mix_scanned_sets(release_promotion, ui_only):
    publish, published = release_promotion
    if ui_only:
        assert publish(worker="", tunnel="").returncode == 0
    else:
        result = publish(deny="cashpilot-worker:1.2.10")
        assert result.returncode != 0 and "403" in result.stderr
    before = published()
    result = publish(ui="", worker="sha256:" + "d" * 64, tunnel="sha256:" + "e" * 64)
    assert published() == before
    assert result.returncode != 0
    if not ui_only:
        assert before == {"cashpilot-tunnel:1.2.10": ARM64}
    result = publish()
    assert result.returncode == 0, result.stdout + result.stderr
    assert published()["cashpilot-worker:1.2.10"] == AMD64
    assert published()["cashpilot-tunnel:1.2.10"] == ARM64


@pytest.mark.parametrize(
    ("published", "status", "error"),
    [
        (INDEX, "0", ""),
        (ARM64, "0", "Another build already published version 1.2.3"),
        ("", "0", "Could not read the digest"),
        ("ERROR: registry connection timed out", "1", "Could not inspect"),
    ],
    ids=["same-digest", "different-digest", "empty-digest", "registry-error"],
)
def test_existing_exact_tag_is_never_rewritten(tmp_path, published, status, error):
    stub(
        tmp_path,
        "docker",
        """case "$3:$4" in
    inspect:*:1.2.3) printf '%s\\n' "$PUBLISHED"; exit "$STATUS" ;;
    inspect:*:latest)
        if [[ -e "$WRITTEN" ]]; then printf '%s\\n' "$INDEX"; exit 0; fi
        echo "ERROR: docker.io/$4: not found" >&2
        exit 1
        ;;
    create:*) echo "write: $*"; touch "$WRITTEN" ;;
esac""",
    )
    result = run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS" 1.2.3',
        PUBLISHED=published,
        STATUS=status,
        TAGS=f"{REPO}:latest\n{REPO}:1.2.3",
        INDEX=INDEX,
        WRITTEN=str(tmp_path / "written"),
    )
    if error:
        assert "write:" not in result.stdout
        assert result.returncode != 0
        assert error in result.stderr
    else:
        assert result.returncode == 0, result.stdout + result.stderr
        assert f"imagetools create --tag {REPO}:latest {REPO}@{INDEX}" in result.stdout


def test_exact_tag_conflict_on_last_image_prevents_all_writes(tmp_path):
    build = workflow("build")["jobs"]["verify-tags"]
    promote = next(step["run"] for step in build["steps"] if step.get("id") == "promote")
    stub(
        tmp_path,
        "docker",
        """if [[ "$3" == create ]]; then
    echo "write: $*"
    touch "$WRITTEN"
elif [[ "$4" == drumsergio/cashpilot:* ]]; then
    printf '%s\\n' "$CONFLICT"
elif [[ -e "$WRITTEN" ]]; then
    printf '%s\\n' "$INDEX"
else
    echo "ERROR: docker.io/$4: not found" >&2
    exit 1
fi""",
    )
    result = run(
        tmp_path,
        promote,
        VERSION="4.0.0",
        UI_TAGS="drumsergio/cashpilot:4.0.0",
        WORKER_TAGS="drumsergio/cashpilot-worker:4.0.0",
        TUNNEL_TAGS="drumsergio/cashpilot-tunnel:4.0.0",
        UI_DIGEST=INDEX,
        WORKER_DIGEST=INDEX,
        TUNNEL_DIGEST=INDEX,
        INDEX=INDEX,
        CONFLICT=ARM64,
        WRITTEN=str(tmp_path / "written"),
    )
    assert result.returncode != 0
    assert "write:" not in result.stdout
    assert "Another build already published version 4.0.0" in result.stderr
    assert f"drumsergio/cashpilot:4.0.0 points to {ARM64}, expected {INDEX}" in result.stderr
    assert "Re-run failed jobs" in result.stderr
    assert "30 days" in result.stderr
    assert "Re-run all jobs" not in result.stderr
    assert "new dispatch" not in result.stderr


@pytest.mark.parametrize(
    ("current", "candidate", "newer"),
    [
        ("1.2.3-rc.1", "1.2.3-rc.2", "true"),
        ("1.2.3-rc.2", "1.2.3-rc.10", "true"),
        ("1.2.3-rc.A", "1.2.3-rc.10", "false"),
        ("1.2.3-rc.A", "1.2.3-rc.a", "true"),
        ("1.2.3-rc", "1.2.3-rc.1", "true"),
        ("1.2.3-rc.1+old", "1.2.3-rc.1+new", "false"),
        ("1.2.3-rc.1+new", "1.2.3-rc.1+old", "false"),
    ],
)
def test_prerelease_precedence(tmp_path, current, candidate, newer):
    result = run(
        tmp_path, 'python3 .github/trivy/semver.py "$CURRENT" "$CANDIDATE"', CURRENT=current, CANDIDATE=candidate
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == newer


@pytest.mark.parametrize("version", ["01.2.10", "1.02.10", "1.2.010", "1.2.10-rc.01", "1.2.10-rc..1"])
def test_invalid_version_is_rejected_before_any_tag_is_assigned(tmp_path, version):
    step = next(step for step in workflow("build")["jobs"]["resolve-tags"]["steps"] if step.get("id") == "tags")
    outputs = tmp_path / "outputs"
    result = run(tmp_path, step["run"], VERSION=f"v{version}", GITHUB_OUTPUT=str(outputs), **RELEASE_ENV)
    assert result.returncode != 0
    assert not outputs.exists()


@pytest.mark.parametrize("version", ["01.2.10", "1.2.10-rc.01", "1.2.10-rc..1"])
def test_comparator_rejects_invalid_versions(tmp_path, version):
    result = run(tmp_path, 'python3 .github/trivy/semver.py "$VERSION" 1.2.10', VERSION=version)
    assert result.returncode != 0


def test_prerelease_resolves_only_exact_tags(tmp_path):
    step = next(step for step in workflow("build")["jobs"]["resolve-tags"]["steps"] if step.get("id") == "tags")
    outputs = tmp_path / "outputs"
    result = run(tmp_path, step["run"], VERSION="v1.2.3-rc.2", GITHUB_OUTPUT=str(outputs), **RELEASE_ENV)
    assert result.returncode == 0, result.stderr
    assert outputs.read_text().splitlines() == [
        "version=1.2.3-rc.2",
        "tunnel_tags=drumsergio/cashpilot-tunnel:1.2.3-rc.2",
        "ui_tags<<EOF",
        "drumsergio/cashpilot:1.2.3-rc.2",
        "EOF",
        "worker_tags<<EOF",
        "drumsergio/cashpilot-worker:1.2.3-rc.2",
        "EOF",
        "proxy_tags<<EOF",
        "drumsergio/cashpilot-socket-proxy:1.2.3-rc.2",
        "EOF",
        "browser_tags<<EOF",
        "drumsergio/cashpilot-browser-chrome:1.2.3-rc.2",
        "EOF",
    ]


def test_verify_tags_promotes_the_socket_proxy_image():
    jobs = workflow("build")["jobs"]
    promotion = jobs["verify-tags"]
    assert "build-socket-proxy" in promotion["needs"]
    assert promotion["env"]["PROXY_DIGEST"] == "${{ needs.build-socket-proxy.outputs.digest }}"
    assert promotion["env"]["PROXY_TAGS"] == "${{ inputs.build_worker && needs.resolve-tags.outputs.proxy_tags || '' }}"
    promote = next(step["run"] for step in promotion["steps"] if step.get("id") == "promote")
    assert 'drumsergio/cashpilot-socket-proxy "$PROXY_DIGEST" "$PROXY_TAGS" "$VERSION"' in promote


def test_the_browser_image_is_started_and_scanned_before_any_tag():
    promotion = workflow("build")["jobs"]["verify-tags"]
    assert "build-browser" in promotion["needs"]
    assert promotion["env"]["BROWSER_DIGEST"] == "${{ needs.build-browser.outputs.digest }}"
    promote = next(step["run"] for step in promotion["steps"] if step.get("id") == "promote")
    assert 'drumsergio/cashpilot-browser-chrome "$BROWSER_DIGEST" "$BROWSER_TAGS" "$VERSION"' in promote

    browser = workflow("browser-image")["jobs"]
    # Emulation cannot run Chrome's sandbox, so each platform starts on its own machine.
    assert browser["live"]["strategy"]["matrix"]["runner"] == ["ubuntu-latest", "ubuntu-24.04-arm"]
    assert "live" in browser["publish"]["needs"]
    names = [step.get("name", "") for step in browser["publish"]["steps"]]
    order = ["Scan the pushed", "Sign and attest"]
    found = [next(i for i, name in enumerate(names) if name.startswith(start)) for start in order]
    assert found == sorted(found)
    # A release leaves the tags to build.yml.
    move = browser["move-series"]
    assert "publish" in move["needs"]
    assert move["if"] == "needs.plan.outputs.series != ''"
    assert move["steps"][-1]["env"]["DIGEST"] == "${{ needs.publish.outputs.digest }}"


def hub(tmp_path, status, body="{}"):
    """A curl that answers for the browser image as given, and 200 with 7 tags for the rest."""
    stub(
        tmp_path,
        "curl",
        """while [ $# -gt 0 ]; do case "$1" in -o) out=$2; shift ;; http*) url=$1 ;; esac; shift; done
case "$url" in
    *cashpilot-browser-chrome*) printf '%s' "$HUB_BODY" >"$out"; printf '%s' "$HUB_STATUS" ;;
    *) printf '{"count":7}' >"$out"; printf 200 ;;
esac""",
    )
    return {"HUB_STATUS": status, "HUB_BODY": body, "GITHUB_OUTPUT": str(tmp_path / "output")}


def test_the_release_names_a_missing_docker_hub_repository(tmp_path):
    steps = workflow("release")["jobs"]["release"]["steps"]
    ids = [step.get("id") for step in steps]
    assert ids.index("repositories") < ids.index("version")
    check = steps[ids.index("repositories")]["run"]
    missing = run(tmp_path, check, **hub(tmp_path, "404"))
    assert missing.returncode != 0
    assert "Docker Hub has no public repository drumsergio/cashpilot-browser-chrome" in missing.stdout
    assert run(tmp_path, check, **hub(tmp_path, "200", '{"count":0}')).returncode == 0
    unclear = run(tmp_path, check, **hub(tmp_path, "503"))
    assert unclear.returncode != 0
    assert "answered 503" in unclear.stderr


def test_weekly_jobs_skip_the_browser_image_until_its_first_tag(tmp_path):
    published = workflow("trivy")["jobs"]["published"]
    first = [image["repo"] for image in published["strategy"]["matrix"]["include"] if "first_release" in image]
    assert first == ["drumsergio/cashpilot-browser-chrome"]
    out = next(step for step in published["steps"] if step.get("id") == "out")
    after = published["steps"][published["steps"].index(out) + 1 :]
    assert after and all("!steps.out.outputs.skip" in step["if"] for step in after)

    plan = next(step["run"] for step in workflow("browser-image")["jobs"]["plan"]["steps"] if step.get("id") == "plan")
    stub(tmp_path, "gh", "echo v4.0.5")
    stub(tmp_path, "docker", "echo unexpected registry read >&2; exit 1")
    repo = {
        "REPO": first[0],
        "FIRST": "4.1.0",
        "VERSION": "",
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": "x/y",
    }
    for status, body in [("404", "{}"), ("200", '{"count":0}')]:
        for script in (out["run"], plan):
            (tmp_path / "output").write_text("")
            result = run(tmp_path, script, **hub(tmp_path, status, body), **repo)
            assert result.returncode == 0, result.stderr
            assert "has no image yet" in result.stdout
            assert (tmp_path / "output").read_text() == ("skip=true\n" if script is out["run"] else "")
            # Once 4.1.0 is out, a missing image is an error and never a quiet skip.
            for released in ("v4.1.0", "v4.1.1", "v4.10.0", "v5.0.0"):
                stub(tmp_path, "gh", f"echo {released}")
                result = run(tmp_path, script, **hub(tmp_path, status, body), **repo)
                assert result.returncode != 0, released
                assert "has no image (answer:" in result.stdout
            stub(tmp_path, "gh", "echo v4.0.5")
    # With a tag, or without a clear answer, nothing is skipped.
    (tmp_path / "output").write_text("")
    assert run(tmp_path, out["run"], **hub(tmp_path, "200", '{"count":3}'), **repo).returncode == 0
    assert (tmp_path / "output").read_text() == ""
    for script in (out["run"], plan):
        assert run(tmp_path, script, **hub(tmp_path, "503"), **repo).returncode != 0


def test_the_required_check_starts_the_browser_image_on_amd64_and_arm64(tmp_path):
    jobs = workflow("test")["jobs"]
    job = jobs["browser-image"]
    assert [row["runner"] for row in job["strategy"]["matrix"]["include"]] == ["ubuntu-latest", "ubuntu-24.04-arm"]
    assert "secrets." not in str(job)
    live = next(step for step in job["steps"] if "live-check.sh" in step["run" if "run" in step else "uses"])
    assert "if" not in live and "continue-on-error" not in live and "continue-on-error" not in job

    gate = jobs["test"]
    assert gate["if"] == "always()"
    assert {"browser-image-changed", "browser-image"} <= set(gate["needs"])
    script = gate["steps"][0]["run"]
    good = {"CHECKS": "success", "SHARDS": "success", "INSTALL_FILES": "success", "BROWSER_LOOKED": "success"}
    for looked, changed, browser, passes in [
        ("success", "true", "success", True),
        ("success", "false", "skipped", True),
        ("success", "true", "skipped", False),
        ("success", "true", "failure", False),
        ("success", "true", "cancelled", False),
        ("failure", "", "skipped", False),
    ]:
        env = {**good, "BROWSER_LOOKED": looked, "BROWSER_CHANGED": changed, "BROWSER": browser}
        assert (run(tmp_path, script, **env).returncode == 0) is passes, (looked, changed, browser)
    for job in good:
        for result in ("failure", "cancelled", "skipped"):
            env = {**good, "BROWSER_CHANGED": "false", "BROWSER": "skipped", job: result}
            assert run(tmp_path, script, **env).returncode != 0, (job, result)


def test_a_change_to_the_browser_image_is_seen(tmp_path):
    look = next(
        step["run"] for step in workflow("test")["jobs"]["browser-image-changed"]["steps"] if step.get("id") == "diff"
    )
    out = tmp_path / "output"
    repo = tmp_path / "repo"

    def git(*args):
        who = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
        subprocess.run(["git", "-C", repo, *who, *args], check=True, capture_output=True)

    def seen(path, event="pull_request"):
        """What the step says about a commit that changes only `path`."""
        target = repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(target.read_text() + "x" if target.exists() else "x")
        git("add", "-A")
        git("commit", "-m", path)
        out.write_text("")
        result = run(tmp_path, f'cd "$CHECKOUT"\n{look}', EVENT=event, CHECKOUT=str(repo), GITHUB_OUTPUT=str(out))
        assert result.returncode == 0, result.stderr
        return out.read_text()

    repo.mkdir()
    git("init")
    git("commit", "--allow-empty", "-m", "base")
    # What the image is built from, started with and scanned with.
    for path in [
        "rust/packaging/docker/browser/Dockerfile",
        "rust/crates/viewer-frames/src/lib.rs",
        "rust/crates/browser-runtime/src/lib.rs",
        "rust/crates/desktop-instances/src/lib.rs",
        "rust/crates/socket-policy/src/lib.rs",
        "rust/Cargo.toml",
        "rust/Cargo.lock",
        ".github/trivy/scan.sh",
        ".trivyignore",
        ".github/workflows/test.yml",
        ".github/workflows/browser-image.yml",
    ]:
        assert (ROOT / path).exists(), path
        assert seen(path) == "changed=true\n", path
    assert seen("README.md") == "changed=false\n"
    assert seen("rust/packaging/docker/browser/Dockerfile", event="push") == "changed=false\n"
    stub(tmp_path, "git", "exit 128")
    assert run(tmp_path, look, EVENT="pull_request", GITHUB_OUTPUT=str(out)).returncode != 0


def test_the_browser_health_check_reads_options_and_not_addresses(tmp_path):
    proc = tmp_path / "proc"
    (proc / "net").mkdir(parents=True)
    (proc / "net" / "tcp").write_text("")
    (proc / "net" / "tcp6").write_text("")
    text = (ROOT / "rust/packaging/docker/browser/check.sh").read_text()
    script = tmp_path / "check.sh"
    script.write_text(text.replace("/proc/", f"{proc}/"))

    def line(*processes):
        for old in proc.glob("[0-9]*"):
            (old / "cmdline").unlink(missing_ok=True)
            (old / "status").unlink(missing_ok=True)
            old.rmdir()
        for number, (cmdline, status) in enumerate(processes, 1):
            one = proc / str(number)
            one.mkdir()
            if cmdline is not None:
                (one / "cmdline").write_bytes(cmdline)
            (one / "status").write_text(status)
        result = subprocess.run(["sh", str(script)], capture_output=True, text=True, timeout=60)
        # The worker refuses a health answer with anything else in it, and Docker keeps both streams.
        assert result.stderr == ""
        return dict(word.split("=") for word in result.stdout.split()[1:])

    def chrome(*options):
        return b"\0".join(o.encode() for o in ("/usr/bin/google-chrome-stable", *options)) + b"\0", ""

    # A page process writes its options as one text, with spaces.
    page = b"/opt/google/chrome/chrome --type=renderer --lang=en-US"
    safe = "NSpid:\t9\t1\nSeccomp:\t2\nSeccomp_filters:\t3\n"
    address = "https://example.com/?--no-sandbox&--remote-debugging-port=1&--type=renderer"
    good = {"browser": "1", "renderers": "1", "unsandboxed": "0", "debugging": "0"}

    def counts(*processes):
        answer = line(*processes)
        return {name: answer[name] for name in good}

    assert counts(chrome("--no-first-run"), (page, safe)) == good
    assert counts(chrome("--no-first-run", "--", address), (page, safe)) == good
    # A process that ended between the list and the read.
    assert counts((None, ""), chrome("--no-first-run"), (page, safe)) == good
    for option in (
        "--no-sandbox",
        "--no-sandbox=1",  # Chrome takes a value too.
        "--disable-seccomp-filter-sandbox",
        "--disable-seccomp-filter-sandbox=1",
        "--disable-namespace-sandbox",
        "--disable-namespace-sandbox=1",
    ):
        assert counts(chrome(option, "--", address), (page, safe)) == {**good, "unsandboxed": "1"}, option
        assert counts(chrome("--a", option), (page, safe)) == {**good, "unsandboxed": "1"}, option
    for option in ("--remote-debugging-port=9222", "--remote-debugging-pipe"):
        assert counts(chrome(option), (page, safe)) == {**good, "debugging": "1"}, option
    assert counts(chrome("--a"), (page, safe.replace("filters:\t3", "filters:\t1"))) == {**good, "unsandboxed": "1"}


@pytest.mark.parametrize("version", ["", "v1.2.3", "v1.2.3-rc.1", "invalid"])
def test_manual_dispatch_only_publishes_run_tags(tmp_path, version):
    jobs = workflow("build")["jobs"]
    tags_step = next(step for step in jobs["resolve-tags"]["steps"] if step.get("id") == "tags")
    outputs = tmp_path / "outputs"
    result = run(
        tmp_path,
        tags_step["run"],
        VERSION=version,
        RELEASE_BUILD="false",
        GITHUB_RUN_ID="1234",
        GITHUB_OUTPUT=str(outputs),
    )
    assert result.returncode == 0, result.stderr
    lines = outputs.read_text().splitlines()
    assert lines == [
        "ui_tags=drumsergio/cashpilot:manual-1234",
        "worker_tags=drumsergio/cashpilot-worker:manual-1234",
        "version=latest",
    ]
    tags = dict(line.split("=", 1) for line in lines)
    stub(
        tmp_path,
        "docker",
        """case "$3" in
    create) printf '%s\\n' "$5" ;;
    inspect) printf '%s\\n' "$DIGEST" ;;
esac""",
    )
    promote = next(step["run"] for step in jobs["verify-tags"]["steps"] if step.get("id") == "promote")
    result = run(
        tmp_path,
        promote,
        VERSION=tags["version"],
        UI_TAGS=tags["ui_tags"],
        WORKER_TAGS=tags["worker_tags"],
        TUNNEL_TAGS="",
        UI_DIGEST=INDEX,
        WORKER_DIGEST=INDEX,
        TUNNEL_DIGEST="",
        DIGEST=INDEX,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert [line for line in result.stdout.splitlines() if " resolves to " not in line] == [
        "drumsergio/cashpilot-worker:manual-1234",
        "drumsergio/cashpilot:manual-1234",
    ]


@pytest.mark.parametrize(
    ("ref", "workflow_path"),
    [("refs/heads/MAIN", "release.yml"), ("refs/tags/main", "release.yml"), ("refs/heads/main", "build.yml")],
)
def test_version_tag_resolution_requires_auto_release_on_exact_main(tmp_path, ref, workflow_path):
    step = next(step for step in workflow("build")["jobs"]["resolve-tags"]["steps"] if step.get("id") == "tags")
    outputs = tmp_path / "outputs"
    env = {
        **RELEASE_ENV,
        "GITHUB_REF": ref,
        "GITHUB_WORKFLOW_REF": f"GeiserX/CashPilot/.github/workflows/{workflow_path}@{ref}",
    }
    result = run(tmp_path, step["run"], VERSION="v1.2.3", GITHUB_OUTPUT=str(outputs), **env)
    assert result.returncode != 0
    assert "Only Auto Release on refs/heads/main" in result.stdout
    assert not outputs.exists()
