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


ALIAS_STEPS = (
    ("krig-image", "publish", "Publish the version alias"),
    ("srbminer-multi-image", "publish", "Publish the version alias"),
    ("xmrig-image", "manifest", "Point the version alias at the newest published revision"),
)


@pytest.mark.parametrize(("workflow", "job", "name"), ALIAS_STEPS)
@pytest.mark.parametrize(("published", "expected"), [("false", f"r@{A}"), ("true", "r:1.0-r2")])
def test_the_version_alias_follows_the_revision_tag_another_run_published(
    tmp_path, workflow, job, name, published, expected
):
    """A restored receipt is this run's digest; the revision tag is only that digest if this run published it."""
    step = next(s for s in _jobs(workflow)[job]["steps"] if s.get("name") == name)
    assert step["env"]["PUBLISHED"].startswith("${{ needs.") and "outputs.published" in step["env"]["PUBLISHED"]
    manifest = tmp_path / "images/xmrig/registry-manifest.sh"
    manifest.parent.mkdir(parents=True)
    manifest.write_text("#!/bin/sh\nexit 44\n")  # the version alias does not exist yet
    manifest.chmod(0o755)
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "docker").write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$CALLS"\n')
    (bin_dir / "docker").chmod(0o755)
    calls = tmp_path / "calls"
    env = {
        **os.environ,
        "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        "CALLS": str(calls),
        "REPO": "r",
        "TAG": "1.0-r2",
        "VERSION": "1.0",
        "REVISION": "2",
        "DIGEST": A,
        "PUBLISHED": published,
    }
    subprocess.run(["bash", "-eo", "pipefail", "-c", step["run"]], cwd=tmp_path, env=env, check=True)
    assert calls.read_text().split()[-1] == expected


def test_cosign_is_new_enough_to_tell_a_signature_from_a_provenance_attestation():
    """Before 3.1.6, cosign verify accepted any bundle from the signing identity, the provenance included.

    Then a retry whose `cosign sign` had failed after the attestation succeeded
    would plan no signing and pass verification with no signature at all.
    """
    steps = yaml.safe_load(SIGN.read_text())["runs"]["steps"]
    installer = next(s for s in steps if s.get("uses", "").startswith("sigstore/cosign-installer@"))
    release = installer.get("with", {}).get("cosign-release", "")
    match = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", release)
    assert match, f"pin an exact cosign release, not {release!r}"
    assert tuple(map(int, match.groups())) >= (3, 1, 6)


def test_security_md_checks_one_digest_with_both_tools():
    """A tag resolved twice can name two images: each tool would pass a different one."""
    text = (ROOT / "SECURITY.md").read_text(encoding="utf-8")
    section = text[text.index("## Verify an image") :]
    section = section[: section.index("\n## ", 1)]
    blocks = re.findall(r"```sh\n(.*?)```", section, re.S)
    resolve, cosign, gh = blocks[:3]
    assert "digest=$(" in resolve and "{{.Manifest.Digest}}" in resolve
    assert '"drumsergio/cashpilot@$digest"' in cosign
    assert '"oci://index.docker.io/drumsergio/cashpilot@$digest"' in gh
    assert "--signer-workflow GeiserX/CashPilot/.github/workflows/build.yml" in gh
    assert "docker login" in section
    assert ":3" not in cosign + gh


#: Publishes an image but does not sign it yet. SECURITY.md must say so.
UNSIGNED_PUBLISHERS = {"teneo-beacon-image": "drumsergio/cashpilot-teneo-beacon"}


def test_every_image_publisher_signs_or_security_md_says_it_does_not():
    """A workflow that pushes an image and skips signing must not hide behind 'every image is signed'."""
    security = (ROOT / "SECURITY.md").read_text(encoding="utf-8")
    publishers = set()
    for path in sorted(WORKFLOWS.glob("*.yml")):
        text = path.read_text(encoding="utf-8")
        pushes = re.search(r"push=true|--push\b|imagetools create", text)
        if pushes and "docker/login-action" in text:
            publishers.add(path.stem)
            if path.stem in UNSIGNED_PUBLISHERS:
                assert "./.github/actions/sign-image" not in text, (
                    f"{path.stem} signs now: drop it from UNSIGNED_PUBLISHERS"
                )
                assert f"`{UNSIGNED_PUBLISHERS[path.stem]}` is not signed yet" in security, path.stem
            else:
                assert "./.github/actions/sign-image" in text, f"{path.stem} publishes an image without signing it"
                assert f"`{path.name}`" in security, f"SECURITY.md has no verify row for {path.name}"
    # The scan itself must see the known publishers, or it could pass by finding none.
    assert {"build", "xmrig-image", "teneo-beacon-image"} <= publishers, publishers
    assert "every image this repository publishes" not in security


def _verify(tmp_path, *, signature_after, attestation_after, extra_env=None):
    """Run `image-signing.sh verify` against a registry that shows each bundle on the Nth read."""
    for name, after in (("cosign", signature_after), ("gh", attestation_after)):
        command = tmp_path / name
        command.write_text(
            "#!/bin/sh\n"
            f'printf "%s\\n" "$*" >> "{tmp_path}/{name}.calls"\n'
            f'echo x >> "{tmp_path}/{name}.reads"\n'
            'case "$*" in *-not*) exit 1;; esac\n'
            f'test "$(wc -l < "{tmp_path}/{name}.reads")" -ge {after}\n'
        )
        command.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "GITHUB_SERVER_URL": "https://github.invalid",
        "GITHUB_REPOSITORY": "owner/repo",
        "GITHUB_REF": "refs/heads/main",
        "IMAGE": "owner/test",
        "DIGEST": A,
        "WORKFLOW": ".github/workflows/build.yml",
        "VERIFY_RETRY_SECONDS": "0",
        **(extra_env or {}),
    }
    script = ROOT / ".github/scripts/image-signing.sh"
    return subprocess.run(["bash", str(script), "verify"], env=env, capture_output=True, text=True)


def test_verify_waits_for_bundles_the_registry_shows_late(tmp_path):
    """The 2026-12-04 release failed because the check ran before Docker Hub showed the new bundles."""
    assert _verify(tmp_path, signature_after=3, attestation_after=4).returncode == 0


def test_verify_bounds_retries_on_bundle_and_fallback_paths(tmp_path):
    """Bundle fast path retries about 1 min (7 reads); referrers fallback retries about 2 min (13 reads)."""
    sig_bundle = tmp_path / "sig.sigstore.json"
    att_bundle = tmp_path / "att.sigstore.json"
    sig_bundle.write_text('{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}\n')
    att_bundle.write_text('{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}\n')
    bundle_env = {"SIGNATURE_BUNDLE": str(sig_bundle), "ATTESTATION_BUNDLE": str(att_bundle)}

    assert _verify(tmp_path, signature_after=7, attestation_after=7, extra_env=bundle_env).returncode == 0
    for f in tmp_path.glob("*.reads"):
        f.unlink()
    assert _verify(tmp_path, signature_after=8, attestation_after=1, extra_env=bundle_env).returncode == 1
    for f in tmp_path.glob("*.reads"):
        f.unlink()

    assert _verify(tmp_path, signature_after=13, attestation_after=13).returncode == 0
    for f in tmp_path.glob("*.reads"):
        f.unlink()
    assert _verify(tmp_path, signature_after=14, attestation_after=1).returncode == 1


def test_every_signing_job_outlasts_the_verify_wait():
    """Worst-case sign retries (~2 min) plus fallback verify wait (~4 min) is ~6 min, so every signing job needs >= 10 min."""
    seen = 0
    for path in sorted(WORKFLOWS.glob("*.yml")):
        for name, job in (yaml.safe_load(path.read_text()) or {}).get("jobs", {}).items():
            if any("sign-image" in str(step.get("uses", "")) for step in job.get("steps") or []):
                seen += 1
                timeout = job.get("timeout-minutes")
                assert timeout is None or timeout >= 10, f"{path.name} {name}: timeout-minutes {timeout}"
    assert seen >= 5, seen


def test_verify_still_fails_when_a_bundle_never_appears(tmp_path):
    assert _verify(tmp_path, signature_after=99, attestation_after=1).returncode == 1
    for f in tmp_path.glob("*.reads"):
        f.unlink()
    assert _verify(tmp_path, signature_after=1, attestation_after=99).returncode == 1


def test_sign_action_captures_bundles_and_passes_them_to_verify():
    """Both signers write their pushed Sigstore bundle locally so verify does not depend on referrers listing."""
    steps = yaml.safe_load(SIGN.read_text())["runs"]["steps"]
    by_id = {s.get("id"): s for s in steps if s.get("id")}
    sign = by_id["sign"]
    attest = by_id["attest"]
    verify = steps[-1]
    script_text = (ROOT / ".github/scripts/image-signing.sh").read_text()
    assert "image-signing.sh sign" in sign["run"]
    assert "--bundle " in script_text
    assert "--upload=false" not in script_text
    assert "GITHUB_OUTPUT" in script_text
    assert "actions/attest@" in attest["uses"]
    assert attest["with"]["push-to-registry"] is True
    assert verify["env"]["SIGNATURE_BUNDLE"] == "${{ steps.sign.outputs.bundle }}"
    assert "steps.attest.outputs.bundle-path" in verify["env"]["ATTESTATION_BUNDLE"]


def test_verify_checks_just_pushed_bundles_without_waiting_for_referrers(tmp_path):
    """When both bundles were just pushed, verify checks them directly without polling Docker Hub's referrers API."""
    sig_bundle = tmp_path / "sig.sigstore.json"
    att_bundle = tmp_path / "att.sigstore.json"
    sig_bundle.write_text('{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}\n')
    att_bundle.write_text('{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}\n')

    proc = _verify(
        tmp_path,
        signature_after=1,
        attestation_after=1,
        extra_env={"SIGNATURE_BUNDLE": str(sig_bundle), "ATTESTATION_BUNDLE": str(att_bundle)},
    )
    assert proc.returncode == 0, proc.stderr

    cosign_calls = (tmp_path / "cosign.calls").read_text().splitlines()
    assert len(cosign_calls) == 2
    assert cosign_calls[0].startswith("verify-blob-attestation ")
    assert f"--bundle {sig_bundle}" in cosign_calls[0]
    assert f"--digest {A.removeprefix('sha256:')}" in cosign_calls[0]
    assert "--digestAlg sha256" in cosign_calls[0]
    assert "--type https://sigstore.dev/cosign/sign/v1" in cosign_calls[0]
    assert "refs/heads/main-not" in cosign_calls[1]

    gh_calls = (tmp_path / "gh.calls").read_text().splitlines()
    assert len(gh_calls) == 1
    assert f"--bundle {att_bundle}" in gh_calls[0]
    assert "--bundle-from-oci" not in gh_calls[0]


def test_verify_rejects_wrong_signer_even_with_local_signature_bundle(tmp_path):
    """The negative control still fails verification if cosign accepts an unexpected signer identity."""
    sig_bundle = tmp_path / "sig.sigstore.json"
    att_bundle = tmp_path / "att.sigstore.json"
    sig_bundle.write_text('{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}\n')
    att_bundle.write_text('{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}\n')

    (tmp_path / "cosign").write_text(f'#!/bin/sh\nprintf "%s\\n" "$*" >> "{tmp_path}/cosign.calls"\nexit 0\n')
    (tmp_path / "cosign").chmod(0o755)
    (tmp_path / "gh").write_text("#!/bin/sh\nexit 0\n")
    (tmp_path / "gh").chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "GITHUB_SERVER_URL": "https://github.invalid",
        "GITHUB_REPOSITORY": "owner/repo",
        "GITHUB_REF": "refs/heads/main",
        "IMAGE": "owner/test",
        "DIGEST": A,
        "WORKFLOW": ".github/workflows/build.yml",
        "VERIFY_RETRY_SECONDS": "0",
        "SIGNATURE_BUNDLE": str(sig_bundle),
        "ATTESTATION_BUNDLE": str(att_bundle),
    }
    proc = subprocess.run(
        ["bash", str(ROOT / ".github/scripts/image-signing.sh"), "verify"],
        env=env,
        capture_output=True,
        text=True,
    )
    assert proc.returncode == 1
    assert "cosign accepted a signer that did not sign" in proc.stdout
    calls = (tmp_path / "cosign.calls").read_text().splitlines()
    assert calls[1].startswith("verify-blob-attestation ") and "refs/heads/main-not" in calls[1]


def test_sign_step_does_not_publish_bundle_output_when_upload_fails(tmp_path):
    """cosign writes --bundle before uploading to the registry; a failed upload must not pass that file to verify."""
    script = 'while [ "$#" -gt 0 ]; do\n  if [ "$1" = "--bundle" ]; then echo "{}" > "$2"; fi\n  shift\ndone\nexit 1'
    proc, output = _run_sign_step(tmp_path, script)
    assert proc.returncode != 0
    assert output == ""


def test_verify_falls_back_to_registry_when_bundle_files_are_missing_or_empty(tmp_path):
    """On a resume or after a failed push (no non-empty bundle file), verify falls back to the registry."""
    empty_sig = tmp_path / "empty.sigstore.json"
    empty_sig.write_text("")
    missing_att = tmp_path / "missing.sigstore.json"

    proc = _verify(
        tmp_path,
        signature_after=1,
        attestation_after=1,
        extra_env={"SIGNATURE_BUNDLE": str(empty_sig), "ATTESTATION_BUNDLE": str(missing_att)},
    )
    assert proc.returncode == 0, proc.stderr

    cosign_calls = (tmp_path / "cosign.calls").read_text().splitlines()
    assert cosign_calls[0].startswith("verify --certificate-identity")
    gh_calls = (tmp_path / "gh.calls").read_text().splitlines()
    assert "--bundle-from-oci" in gh_calls[0]


def _run_sign_step(tmp_path, cosign_script, extra_env=None):
    steps = yaml.safe_load(SIGN.read_text())["runs"]["steps"]
    sign = next(s for s in steps if s.get("id") == "sign")
    (tmp_path / "cosign").write_text("#!/bin/sh\n" + cosign_script + "\n")
    (tmp_path / "cosign").chmod(0o755)
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "GITHUB_OUTPUT": str(out),
        "GITHUB_SERVER_URL": "https://github.invalid",
        "GITHUB_REPOSITORY": "owner/repo",
        "GITHUB_REF": "refs/heads/main",
        "IMAGE": "owner/test",
        "DIGEST": A,
        "WORKFLOW": ".github/workflows/build.yml",
        "SIGN_RETRY_DELAYS": "0 0",
        **(extra_env or {}),
    }
    proc = subprocess.run(
        ["bash", "-eo", "pipefail", "-c", sign["run"]], cwd=ROOT, env=env, capture_output=True, text=True
    )
    return proc, out.read_text()


def test_cosign_sign_retries_transient_failure_and_publishes_winning_bundle(tmp_path):
    """A transient Rekor 500 on the first cosign sign retries and publishes the bundle from the succeeding attempt."""
    script = f"""
printf "%s\\n" "$*" >> "{tmp_path}/cosign.calls"
if [ "$1" = "verify" ]; then
  exit 1
fi
echo x >> "{tmp_path}/sign.attempts"
n="$(wc -l < "{tmp_path}/sign.attempts" | tr -d ' ')"
bundle=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--bundle" ]; then bundle="$2"; fi
  shift
done
printf '{{"attempt":%s}}\\n' "$n" > "$bundle"
test "$n" -ge 2
"""
    proc, output = _run_sign_step(tmp_path, script)
    assert proc.returncode == 0, proc.stderr
    calls = (tmp_path / "cosign.calls").read_text().splitlines()
    assert sum(1 for c in calls if c.startswith("sign ")) == 2
    assert sum(1 for c in calls if c.startswith("verify ")) == 1
    assert output.startswith("bundle=")
    bundle_path = Path(output.strip().split("=", 1)[1])
    assert bundle_path.read_text().strip() == '{"attempt":2}'


def test_cosign_sign_skips_retry_when_previous_attempt_already_landed(tmp_path):
    """Before retrying cosign sign, re-check the registry so we do not double-sign if the first upload landed."""
    script = f"""
printf "%s\\n" "$*" >> "{tmp_path}/cosign.calls"
if [ "$1" = "verify" ]; then
  exit 0
fi
exit 1
"""
    proc, output = _run_sign_step(tmp_path, script)
    assert proc.returncode == 0, proc.stderr
    calls = (tmp_path / "cosign.calls").read_text().splitlines()
    assert sum(1 for c in calls if c.startswith("sign ")) == 1
    assert sum(1 for c in calls if c.startswith("verify ")) == 1
    assert output == ""


def test_cosign_sign_gives_up_after_max_attempts(tmp_path):
    """After three failed attempts cosign sign fails and publishes no bundle output."""
    script = f"""
printf "%s\\n" "$*" >> "{tmp_path}/cosign.calls"
exit 1
"""
    proc, output = _run_sign_step(tmp_path, script)
    assert proc.returncode != 0
    calls = (tmp_path / "cosign.calls").read_text().splitlines()
    assert sum(1 for c in calls if c.startswith("sign ")) == 3
    assert output == ""


def test_attest_retry_steps_run_only_after_failure_and_forward_winning_bundle():
    """actions/attest cannot retry itself, so follow-up steps re-check, retry on failure, and pass the winning bundle."""
    steps = yaml.safe_load(SIGN.read_text())["runs"]["steps"]
    by_id = {s.get("id"): s for s in steps if s.get("id")}
    attest1 = by_id["attest"]
    check2 = by_id["attest-check-2"]
    attest2 = by_id["attest-retry-2"]
    check3 = by_id["attest-check-3"]
    attest3 = by_id["attest-retry-3"]
    verify = steps[-1]

    assert attest1.get("continue-on-error") is True
    assert "steps.attest.outcome == 'failure'" in check2["if"]
    assert "image-signing.sh check-attest" in check2["run"]
    assert "actions/attest@" in attest2["uses"]
    assert attest2.get("continue-on-error") is True
    assert "steps.attest-check-2.outputs.attest == 'true'" in attest2["if"]
    assert "steps.attest-retry-2.outcome == 'failure'" in check3["if"]
    assert "image-signing.sh check-attest" in check3["run"]
    assert "actions/attest@" in attest3["uses"]
    assert "steps.attest-check-3.outputs.attest == 'true'" in attest3["if"]

    bundle_expr = verify["env"]["ATTESTATION_BUNDLE"]
    for step_id in ("attest", "attest-retry-2", "attest-retry-3"):
        assert f"steps.{step_id}.outcome == 'success'" in bundle_expr
        assert f"steps.{step_id}.outputs.bundle-path" in bundle_expr


def test_check_attest_skips_retry_when_attestation_already_landed(tmp_path):
    """Pre-retry attestation check reports attest=false if the earlier attempt landed, attest=true otherwise."""
    script = ROOT / ".github/scripts/image-signing.sh"
    for gh_rc, expected in ((0, "attest=false\n"), (1, "attest=true\n")):
        (tmp_path / "gh").write_text(f"#!/bin/sh\nexit {gh_rc}\n")
        (tmp_path / "gh").chmod(0o755)
        out = tmp_path / "out"
        out.write_text("")
        env = {
            **os.environ,
            "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
            "GITHUB_OUTPUT": str(out),
            "GITHUB_SERVER_URL": "https://github.invalid",
            "GITHUB_REPOSITORY": "owner/repo",
            "GITHUB_REF": "refs/heads/main",
            "IMAGE": "owner/test",
            "DIGEST": A,
            "WORKFLOW": ".github/workflows/build.yml",
            "RETRY_DELAY": "0",
        }
        proc = subprocess.run(["bash", str(script), "check-attest"], env=env, capture_output=True, text=True)
        assert proc.returncode == 0, proc.stderr
        assert out.read_text() == expected


@pytest.mark.parametrize(
    ("extra_env", "expected_names"),
    [
        ({"SIGN_OUTCOME": "failure", "ATTEST_OUTCOME": "success"}, ["sign"]),
        (
            {
                "SIGN_OUTCOME": "success",
                "ATTEST_OUTCOME": "failure",
                "ATTEST_CHECK_2_NEEDED": "true",
                "ATTEST_RETRY_2_OUTCOME": "failure",
                "ATTEST_CHECK_3_NEEDED": "true",
                "ATTEST_RETRY_3_OUTCOME": "failure",
            },
            ["attest-retry-3"],
        ),
        (
            {
                "SIGN_OUTCOME": "failure",
                "ATTEST_OUTCOME": "failure",
                "ATTEST_CHECK_2_NEEDED": "true",
                "ATTEST_RETRY_2_OUTCOME": "failure",
                "ATTEST_CHECK_3_NEEDED": "true",
                "ATTEST_RETRY_3_OUTCOME": "failure",
            },
            ["sign", "attest-retry-3"],
        ),
    ],
)
def test_verify_fails_fast_when_signing_or_attestation_failed(tmp_path, extra_env, expected_names):
    """If signing or attestation failed after retries, verify fails immediately with ::error:: and no wait."""
    proc = _verify(
        tmp_path,
        signature_after=999,
        attestation_after=999,
        extra_env={"VERIFY_RETRY_SECONDS": "1", **extra_env},
    )
    assert proc.returncode == 1
    assert "::error::" in proc.stdout
    for name in expected_names:
        assert name in proc.stdout
    assert not (tmp_path / "cosign.calls").exists()
    assert not (tmp_path / "gh.calls").exists()


def test_verify_runs_normally_on_resume_when_signing_was_skipped(tmp_path):
    """On a resume where plan skipped both signing and attestation, verify still runs the fallback path."""
    proc = _verify(
        tmp_path,
        signature_after=10,
        attestation_after=10,
        extra_env={
            "SIGN_OUTCOME": "skipped",
            "ATTEST_OUTCOME": "skipped",
            "ATTEST_RETRY_2_OUTCOME": "skipped",
            "ATTEST_RETRY_3_OUTCOME": "skipped",
        },
    )
    assert proc.returncode == 0, proc.stderr
    assert (tmp_path / "cosign.calls").read_text().splitlines()[0].startswith("verify --certificate-identity")
    assert "--bundle-from-oci" in (tmp_path / "gh.calls").read_text().splitlines()[0]


def _visible(tmp_path, *, signature_ok, attestation_ok, github_ref="refs/heads/feature", extra_env=None):
    """Run `image-signing.sh visible` once with fake cosign and gh on PATH."""
    calls = tmp_path / "calls"
    calls.write_text("")
    for name, ok in (("cosign", signature_ok), ("gh", attestation_ok)):
        command = tmp_path / name
        command.write_text(f'#!/bin/sh\nprintf "%s %s\\n" "{name}" "$*" >> "{calls}"\nexit {0 if ok else 1}\n')
        command.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "GITHUB_SERVER_URL": "https://github.invalid",
        "GITHUB_REPOSITORY": "owner/repo",
        "GITHUB_REF": github_ref,
        "IMAGE": "drumsergio/cashpilot",
        "DIGEST": A,
        "WORKFLOW": ".github/workflows/build.yml",
        **(extra_env or {}),
    }
    script = ROOT / ".github/scripts/image-signing.sh"
    proc = subprocess.run(["bash", str(script), "visible"], env=env, capture_output=True, text=True)
    return proc, calls.read_text()


@pytest.mark.parametrize(
    ("signature_ok", "attestation_ok", "expected_rc"),
    [(True, True, 0), (False, True, 1), (True, False, 1), (False, False, 1)],
)
def test_visible_mode_checks_both_referrers_lookups_once(tmp_path, signature_ok, attestation_ok, expected_rc):
    proc, calls = _visible(tmp_path, signature_ok=signature_ok, attestation_ok=attestation_ok)
    assert proc.returncode == expected_rc, proc.stderr
    lines = calls.splitlines()
    assert len(lines) == 2
    assert lines[0].startswith("cosign verify ")
    assert lines[1].startswith("gh attestation verify oci://index.docker.io/drumsergio/cashpilot@")
    assert "--bundle-from-oci" in lines[1]
    assert (
        "--certificate-identity https://github.invalid/owner/repo/.github/workflows/build.yml@refs/heads/main"
        in lines[0]
    )


def test_visible_mode_never_passes_local_bundle_flag(tmp_path):
    bundle = tmp_path / "left-over.sigstore.json"
    bundle.write_text("{}\n")
    proc, calls = _visible(
        tmp_path,
        signature_ok=True,
        attestation_ok=True,
        extra_env={"SIGNATURE_BUNDLE": str(bundle), "ATTESTATION_BUNDLE": str(bundle)},
    )
    assert proc.returncode == 0, proc.stderr
    assert " --bundle " not in calls
    assert " --bundle=" not in calls


def test_signature_visibility_workflow_triggers_and_permissions():
    wf = yaml.safe_load((WORKFLOWS / "signature-visibility.yml").read_text())
    release_name = yaml.safe_load((WORKFLOWS / "release.yml").read_text())["name"]
    triggers = wf.get("on", wf.get(True))
    assert triggers["workflow_run"]["workflows"] == [release_name]
    assert triggers["workflow_run"]["types"] == ["completed"]
    assert "workflow_dispatch" in triggers
    assert "version" in triggers["workflow_dispatch"]["inputs"]
    assert triggers["schedule"]

    # Least privilege: issues: write only, no other write scope anywhere.
    all_perms = [wf.get("permissions", {})] + [j.get("permissions", {}) for j in wf["jobs"].values()]
    writes = {scope for perms in all_perms for scope, level in perms.items() if level == "write"}
    assert writes == {"issues"}

    job = next(iter(wf["jobs"].values()))
    assert job["runs-on"] == "ubuntu-latest"
    assert "workflow_run.conclusion == 'success'" in job["if"]

    # Main-branch signer identity and pinned cosign matching sign-image action.
    sign_installer = next(
        s
        for s in yaml.safe_load(SIGN.read_text())["runs"]["steps"]
        if s.get("uses", "").startswith("sigstore/cosign-installer@")
    )
    vis_installer = next(s for s in job["steps"] if s.get("uses", "").startswith("sigstore/cosign-installer@"))
    assert vis_installer["uses"] == sign_installer["uses"]
    assert vis_installer["with"]["cosign-release"] == sign_installer["with"]["cosign-release"]

    raw = (WORKFLOWS / "signature-visibility.yml").read_text()
    assert ".github/workflows/build.yml" in raw
    assert "refs/heads/main" in raw


@pytest.mark.parametrize(
    ("all_visible", "existing_json", "expected_cmd", "expected_snippet"),
    [
        ("false", "[]", "issue create", "Users cannot find a published image signature"),
        (
            "false",
            '[{"number": 42, "title": "Users cannot find a published image signature"}]',
            "issue edit 42",
            "v3.4.0",
        ),
        (
            "true",
            '[{"number": 42, "title": "Users cannot find a published image signature"}]',
            "issue close 42",
            "v3.4.0",
        ),
        ("true", "[]", "", ""),
    ],
)
def test_signature_visibility_issue_lifecycle(tmp_path, all_visible, existing_json, expected_cmd, expected_snippet):
    wf = yaml.safe_load((WORKFLOWS / "signature-visibility.yml").read_text())
    job = next(iter(wf["jobs"].values()))
    step = next(s for s in job["steps"] if s.get("id") == "report")

    calls = tmp_path / "gh_calls"
    calls.write_text("")
    body_dump = tmp_path / "body_dump"
    body_dump.write_text("")
    gh = tmp_path / "gh"
    gh.write_text(
        "#!/bin/sh\n"
        f'printf "%s\\n" "$*" >> "{calls}"\n'
        'if [ "$1" = "issue" ] && [ "$2" = "list" ]; then\n'
        f"  printf '%s\\n' '{existing_json}'\n"
        "  exit 0\n"
        "fi\n"
        'while [ "$#" -gt 0 ]; do\n'
        '  if [ "$1" = "--body-file" ]; then\n'
        f'    cat "$2" > "{body_dump}"\n'
        "    shift\n"
        "  fi\n"
        "  shift\n"
        "done\n"
    )
    gh.chmod(0o755)

    missing_file = tmp_path / "missing.md"
    missing_file.write_text(f"- `drumsergio/cashpilot@{A}`: missing signature\n")
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "ALL_VISIBLE": all_visible,
        "VERSION": "v3.4.0",
        "MISSING_FILE": str(missing_file),
        "RUN_URL": "https://github.com/GeiserX/CashPilot/actions/runs/999",
    }
    proc = subprocess.run(
        ["bash", "-eo", "pipefail", "-c", step["run"]], cwd=ROOT, env=env, capture_output=True, text=True
    )
    assert proc.returncode == 0, proc.stderr
    logged = calls.read_text()
    if expected_cmd:
        assert expected_cmd in logged
        combined = logged + "\n" + body_dump.read_text()
        assert expected_snippet in combined
        if all_visible == "false":
            assert A in body_dump.read_text()
            assert "https://github.com/GeiserX/CashPilot/actions/runs/999" in body_dump.read_text()
    else:
        assert "issue create" not in logged
        assert "issue edit" not in logged
        assert "issue close" not in logged


def _run_sigvis_step(step_id, env, cwd=ROOT, timeout=None):
    wf = yaml.safe_load((WORKFLOWS / "signature-visibility.yml").read_text())
    job = next(iter(wf["jobs"].values()))
    step = next(s for s in job["steps"] if s.get("id") == step_id)
    return subprocess.run(
        ["bash", "-eo", "pipefail", "-c", step["run"]],
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def _parse_github_output(path: Path) -> dict[str, str]:
    return dict(line.split("=", 1) for line in path.read_text().splitlines() if "=" in line)


def test_signature_visibility_workflow_run_checks_triggering_release_not_latest(tmp_path):
    """A workflow_run follow-up checks the release that triggered it, not the globally latest release."""
    calls = tmp_path / "calls"
    calls.write_text("")
    gh = tmp_path / "gh"
    gh.write_text(
        "#!/bin/sh\n"
        f'printf "gh %s\\n" "$*" >> "{calls}"\n'
        'if [ "$1" = "api" ]; then\n'
        '  printf \'{"artifacts":[{"name":"release-notes-v3.4.0"}]}\\n\'\n'
        "  exit 0\n"
        "fi\n"
        'if [ "$1" = "release" ] && [ "$2" = "view" ]; then\n'
        '  printf "v3.5.0\\n"\n'
        "  exit 0\n"
        "fi\n"
        "exit 1\n"
    )
    gh.chmod(0o755)
    docker = tmp_path / "docker"
    docker.write_text(f'#!/bin/sh\nprintf "docker %s\\n" "$*" >> "{calls}"\nprintf "%s\\n" "{A}"\n')
    docker.chmod(0o755)
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "GITHUB_OUTPUT": str(out),
        "GITHUB_REPOSITORY": "GeiserX/CashPilot",
        "EVENT_NAME": "workflow_run",
        "INPUT_VERSION": "",
        "WORKFLOW_RUN_ID": "777",
    }
    proc = _run_sigvis_step("resolve", env)
    assert proc.returncode == 0, proc.stderr
    outputs = _parse_github_output(out)
    assert outputs["version"] == "v3.4.0"
    logged = calls.read_text()
    assert "gh release view" not in logged
    assert "drumsergio/cashpilot:3.4.0" in logged


@pytest.mark.parametrize(
    ("version", "accepted"),
    [("v3.4.0", True), ("3.4.0", True), ("v3.4.0 x", False), ("v3.4", False), ("latest", False), ("v03.4.0", False)],
)
def test_signature_visibility_manual_version_must_be_a_release_number(tmp_path, version, accepted):
    """A manual version that is not a release number is refused before anything is checked or written."""
    calls = tmp_path / "calls"
    calls.write_text("")
    for name in ("gh", "docker"):
        tool = tmp_path / name
        tool.write_text(f'#!/bin/sh\nprintf "{name} %s\\n" "$*" >> "{calls}"\nprintf "%s\\n" "{A}"\n')
        tool.chmod(0o755)
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "GITHUB_OUTPUT": str(out),
        "GITHUB_REPOSITORY": "GeiserX/CashPilot",
        "EVENT_NAME": "workflow_dispatch",
        "INPUT_VERSION": version,
        "WORKFLOW_RUN_ID": "",
    }
    proc = _run_sigvis_step("resolve", env)
    if accepted:
        assert proc.returncode == 0, proc.stderr
        assert _parse_github_output(out)["version"] == "v3.4.0"
    else:
        assert proc.returncode != 0
        assert "must be a release number" in proc.stdout + proc.stderr
        assert calls.read_text() == ""
        assert "version=" not in out.read_text()


def test_signature_visibility_workflow_run_skips_when_release_published_nothing(tmp_path):
    """A no-op Auto Release run (no release-notes artifact) skips instead of falling back to latest."""
    calls = tmp_path / "calls"
    calls.write_text("")
    gh = tmp_path / "gh"
    gh.write_text(
        "#!/bin/sh\n"
        f'printf "gh %s\\n" "$*" >> "{calls}"\n'
        'if [ "$1" = "api" ]; then\n'
        "  printf '{\"artifacts\":[]}\\n'\n"
        "  exit 0\n"
        "fi\n"
        "exit 1\n"
    )
    gh.chmod(0o755)
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "GITHUB_OUTPUT": str(out),
        "GITHUB_REPOSITORY": "GeiserX/CashPilot",
        "EVENT_NAME": "workflow_run",
        "INPUT_VERSION": "",
        "WORKFLOW_RUN_ID": "778",
    }
    proc = _run_sigvis_step("resolve", env)
    assert proc.returncode == 0, proc.stderr
    outputs = _parse_github_output(out)
    assert outputs.get("skip") == "true"
    assert "gh release view" not in calls.read_text()


def test_signature_visibility_schedule_falls_back_to_latest_release(tmp_path):
    """Scheduled runs without an explicit version still fall back to the latest release."""
    gh = tmp_path / "gh"
    gh.write_text('#!/bin/sh\nif [ "$1" = "release" ] && [ "$2" = "view" ]; then echo v3.5.0; exit 0; fi\nexit 1\n')
    gh.chmod(0o755)
    docker = tmp_path / "docker"
    docker.write_text(f'#!/bin/sh\nprintf "%s\\n" "{A}"\n')
    docker.chmod(0o755)
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "GITHUB_OUTPUT": str(out),
        "GITHUB_REPOSITORY": "GeiserX/CashPilot",
        "EVENT_NAME": "schedule",
        "INPUT_VERSION": "",
        "WORKFLOW_RUN_ID": "",
    }
    proc = _run_sigvis_step("resolve", env)
    assert proc.returncode == 0, proc.stderr
    assert _parse_github_output(out)["version"] == "v3.5.0"


def test_signature_visibility_digest_lookup_failure_is_non_blocking_and_reported(tmp_path):
    """A failed digest lookup does not abort resolve; resolved images still poll and the failure is reported."""
    docker = tmp_path / "docker"
    docker.write_text(
        "#!/bin/sh\n"
        'case "$*" in\n'
        '  *"drumsergio/cashpilot:3.4.0"*) echo "manifest unknown" >&2; exit 1 ;;\n'
        f'  *) printf "%s\\n" "{A}" ;;\n'
        "esac\n"
    )
    docker.chmod(0o755)
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "GITHUB_OUTPUT": str(out),
        "GITHUB_REPOSITORY": "GeiserX/CashPilot",
        "EVENT_NAME": "workflow_dispatch",
        "INPUT_VERSION": "v3.4.0",
    }
    proc = _run_sigvis_step("resolve", env)
    assert proc.returncode == 0, proc.stderr
    outputs = _parse_github_output(out)
    digests_text = Path(outputs["digests_file"]).read_text()
    assert "drumsergio/cashpilot-worker " in digests_text
    assert "drumsergio/cashpilot-tunnel " in digests_text
    assert "drumsergio/cashpilot " not in digests_text
    errors_file = Path(outputs["resolve_errors_file"])
    assert "drumsergio/cashpilot:3.4.0" in errors_file.read_text()

    # Now report with ALL_VISIBLE=true (resolved images passed) and the resolve error present.
    calls = tmp_path / "gh_calls"
    calls.write_text("")
    body_dump = tmp_path / "body_dump"
    body_dump.write_text("")
    gh = tmp_path / "gh"
    gh.write_text(
        "#!/bin/sh\n"
        f'printf "%s\\n" "$*" >> "{calls}"\n'
        'if [ "$1" = "issue" ] && [ "$2" = "list" ]; then echo "[]"; exit 0; fi\n'
        'while [ "$#" -gt 0 ]; do\n'
        '  if [ "$1" = "--body-file" ]; then cat "$2" > "' + str(body_dump) + '"; shift; fi\n'
        "  shift\n"
        "done\n"
    )
    gh.chmod(0o755)
    missing_file = tmp_path / "missing.md"
    missing_file.write_text("")
    report_env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "ALL_VISIBLE": "true",
        "POLL_OUTCOME": "success",
        "VERSION": "v3.4.0",
        "MISSING_FILE": str(missing_file),
        "RESOLVE_ERRORS_FILE": str(errors_file),
        "RUN_URL": "https://github.com/GeiserX/CashPilot/actions/runs/888",
    }
    report_proc = _run_sigvis_step("report", report_env)
    assert report_proc.returncode == 0, report_proc.stderr
    assert "issue create" in calls.read_text()
    body = body_dump.read_text()
    assert "drumsergio/cashpilot:3.4.0" in body
    assert "https://github.com/GeiserX/CashPilot/actions/runs/888" in body


def test_signature_visibility_poll_bounds_elapsed_time_and_lookup_duration(tmp_path):
    """Polling stops before a sleep would pass the budget and bounds each visible lookup by time left."""
    import time

    digests_file = tmp_path / "digests.txt"
    digests_file.write_text(f"drumsergio/cashpilot {A}\n")
    # Fake cosign that hangs for 10s so timeout must interrupt it within the 2s budget.
    cosign = tmp_path / "cosign"
    cosign.write_text("#!/bin/sh\nsleep 10\nexit 1\n")
    cosign.chmod(0o755)
    gh = tmp_path / "gh"
    gh.write_text("#!/bin/sh\nexit 1\n")
    gh.chmod(0o755)
    out = tmp_path / "out"
    out.write_text("")
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "GITHUB_OUTPUT": str(out),
        "GITHUB_SERVER_URL": "https://github.invalid",
        "GITHUB_REPOSITORY": "GeiserX/CashPilot",
        "DIGESTS_FILE": str(digests_file),
        "WORKFLOW": ".github/workflows/build.yml",
        "SIGNER_REF": "refs/heads/main",
        "MAX_ATTEMPTS": "60",
        "POLL_INTERVAL_SECONDS": "15",
        "POLL_BUDGET_SECONDS": "2",
    }
    t0 = time.monotonic()
    proc = _run_sigvis_step("poll", env, timeout=6)
    elapsed = time.monotonic() - t0
    assert proc.returncode == 0, proc.stderr
    assert elapsed < 6.0, f"poll took {elapsed:.1f}s, expected bounded by 2s budget"
    outputs = _parse_github_output(out)
    assert outputs["all_visible"] == "false"
    assert A in Path(outputs["missing_file"]).read_text()


def test_signature_visibility_report_runs_when_poll_fails(tmp_path):
    """The report step still runs if poll fails and records the failure in the visibility issue."""
    wf = yaml.safe_load((WORKFLOWS / "signature-visibility.yml").read_text())
    job = next(iter(wf["jobs"].values()))
    report = next(s for s in job["steps"] if s.get("id") == "report")
    assert "if" in report and ("!cancelled()" in report["if"] or "always()" in report["if"])

    calls = tmp_path / "gh_calls"
    calls.write_text("")
    body_dump = tmp_path / "body_dump"
    body_dump.write_text("")
    gh = tmp_path / "gh"
    gh.write_text(
        "#!/bin/sh\n"
        f'printf "%s\\n" "$*" >> "{calls}"\n'
        'if [ "$1" = "issue" ] && [ "$2" = "list" ]; then echo "[]"; exit 0; fi\n'
        'while [ "$#" -gt 0 ]; do\n'
        '  if [ "$1" = "--body-file" ]; then cat "$2" > "' + str(body_dump) + '"; shift; fi\n'
        "  shift\n"
        "done\n"
    )
    gh.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(tmp_path),
        "ALL_VISIBLE": "",
        "POLL_OUTCOME": "failure",
        "VERSION": "v3.4.0",
        "MISSING_FILE": "",
        "RESOLVE_ERRORS_FILE": "",
        "RUN_URL": "https://github.com/GeiserX/CashPilot/actions/runs/901",
    }
    proc = _run_sigvis_step("report", env)
    assert proc.returncode == 0, proc.stderr
    assert "issue create" in calls.read_text()
    assert "https://github.com/GeiserX/CashPilot/actions/runs/901" in body_dump.read_text()


def test_signature_visibility_issue_tracks_versions_independently(tmp_path):
    """A healthy check for one version never closes or overwrites another version's open findings."""
    import json

    state = {"number": None, "body": "", "closed": False}

    def run_report(*, version: str, all_visible: bool, missing_text: str = "", run_id: str = "100"):
        calls = tmp_path / f"calls_{version}_{run_id}"
        calls.write_text("")
        body_dump = tmp_path / f"body_{version}_{run_id}"
        body_dump.write_text("")
        existing_file = tmp_path / f"existing_{version}_{run_id}.json"
        if state["number"] is not None and not state["closed"]:
            existing_file.write_text(
                json.dumps(
                    [
                        {
                            "number": state["number"],
                            "title": "Users cannot find a published image signature",
                            "body": state["body"],
                        }
                    ]
                )
            )
        else:
            existing_file.write_text("[]")
        gh = tmp_path / "gh"
        gh.write_text(
            "#!/bin/sh\n"
            f'printf "%s\\n" "$*" >> "{calls}"\n'
            'if [ "$1" = "issue" ] && [ "$2" = "list" ]; then\n'
            f'  cat "{existing_file}"\n'
            "  exit 0\n"
            "fi\n"
            'while [ "$#" -gt 0 ]; do\n'
            '  if [ "$1" = "--body-file" ]; then cat "$2" > "' + str(body_dump) + '"; shift; fi\n'
            "  shift\n"
            "done\n"
        )
        gh.chmod(0o755)
        missing_file = tmp_path / f"missing_{version}_{run_id}.md"
        missing_file.write_text(missing_text)
        env = {
            **os.environ,
            "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
            "RUNNER_TEMP": str(tmp_path),
            "ALL_VISIBLE": "true" if all_visible else "false",
            "POLL_OUTCOME": "success",
            "VERSION": version,
            "MISSING_FILE": str(missing_file),
            "RESOLVE_ERRORS_FILE": "",
            "RUN_URL": f"https://github.com/GeiserX/CashPilot/actions/runs/{run_id}",
        }
        proc = _run_sigvis_step("report", env)
        assert proc.returncode == 0, proc.stderr
        logged = calls.read_text()
        if "issue create" in logged:
            state["number"] = 42
            state["closed"] = False
            state["body"] = body_dump.read_text()
        elif "issue edit" in logged:
            state["body"] = body_dump.read_text()
        elif "issue close" in logged:
            state["closed"] = True
        return logged

    # 1. v3.5.0 fails -> opens issue #42 with v3.5.0 findings.
    logged = run_report(
        version="v3.5.0",
        all_visible=False,
        missing_text=f"- `drumsergio/cashpilot@{A}`: missing signature\n",
        run_id="101",
    )
    assert "issue create" in logged
    assert "v3.5.0" in state["body"]

    # 2. Healthy manual check of v3.4.0 -> must NOT close #42 or drop v3.5.0.
    logged = run_report(version="v3.4.0", all_visible=True, run_id="102")
    assert "issue close" not in logged
    assert not state["closed"]
    assert "v3.5.0" in state["body"]

    # 3. v3.4.0 fails -> edits #42 keeping BOTH v3.5.0 and v3.4.0.
    logged = run_report(
        version="v3.4.0",
        all_visible=False,
        missing_text=f"- `drumsergio/cashpilot-worker@{B}`: missing attestation\n",
        run_id="103",
    )
    assert "issue edit 42" in logged
    assert "v3.5.0" in state["body"] and A in state["body"]
    assert "v3.4.0" in state["body"] and B in state["body"]

    # 4. v3.4.0 recovers -> removes only v3.4.0, keeps v3.5.0 open.
    logged = run_report(version="v3.4.0", all_visible=True, run_id="104")
    assert "issue edit 42" in logged
    assert "issue close" not in logged
    assert "v3.5.0" in state["body"] and A in state["body"]
    assert "v3.4.0" not in state["body"] and B not in state["body"]

    # 5. v3.5.0 recovers -> no versions left, closes #42.
    logged = run_report(version="v3.5.0", all_visible=True, run_id="105")
    assert "issue close 42" in logged
    assert state["closed"]
