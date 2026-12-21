"""B18 default-flip prep invariants.

Proves the Rust server and worker Dockerfiles and `.github/workflows/build.yml`
are wired behind the opt-in `use_rust_images` switch (defaulting to `false`) so
the final B18 default flip is a one-line change, while confirming that no
default has been flipped and `--disposable` has not been removed prematurely.
"""

from __future__ import annotations

import tomllib
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
RUST_DOCKER = ROOT / "rust" / "packaging" / "docker"


def _workflow(name: str) -> dict:
    return yaml.safe_load((WORKFLOWS / f"{name}.yml").read_text(encoding="utf-8"))


def test_build_yml_use_rust_images_defaults_to_false():
    doc = _workflow("build")
    triggers = doc.get("on") or doc[True]
    for trigger in ("workflow_call", "workflow_dispatch"):
        inp = triggers[trigger]["inputs"]["use_rust_images"]
        assert inp["type"] == "boolean"
        assert inp["default"] is False, f"{trigger}.use_rust_images must stay false until B18"


def test_release_yml_still_holds_releases_and_does_not_enable_rust_images():
    doc = _workflow("release")
    pending_steps = doc["jobs"]["pending"]["steps"]
    hold = next(
        (step for step in pending_steps if "Hold releases until 4.0.0 is approved" in step.get("name", "")),
        None,
    )
    assert hold is not None, "release.yml hold step must remain until B18 + explicit approval"
    assert "exit 1" in hold["run"]
    build_with = doc["jobs"]["build"].get("with") or {}
    assert build_with.get("use_rust_images") is not True


@pytest.mark.parametrize(
    ("dockerfile_name", "binary_name", "port"),
    [
        ("Dockerfile", "cashpilot-server", "8080"),
        ("Dockerfile.worker", "cashpilot-worker", "8081"),
    ],
)
def test_rust_dockerfiles_support_multiarch_and_version_env_while_keeping_disposable(
    dockerfile_name: str,
    binary_name: str,
    port: str,
):
    text = (RUST_DOCKER / dockerfile_name).read_text(encoding="utf-8")
    assert "ARG BIN_LAYOUT=flat" in text
    assert f"COPY {binary_name} /{binary_name}" in text
    assert f"COPY bin/${{TARGETARCH}}/{binary_name} /{binary_name}" in text
    # The multi-arch stage must declare TARGETARCH itself, and the selected stage
    # must follow BIN_LAYOUT; no CI job builds this layout before the B18 flip.
    multiarch = text.split("FROM scratch AS bin-multiarch", 1)[1].split("FROM ", 1)[0]
    assert "ARG TARGETARCH" in multiarch
    assert "FROM bin-${BIN_LAYOUT} AS bin-selected" in text
    assert f"COPY --from=bin-selected /{binary_name} /app/{binary_name}" in text
    assert "ARG CASHPILOT_VERSION=dev" in text
    assert "ENV CASHPILOT_VERSION=${CASHPILOT_VERSION}" in text
    assert 'LABEL org.opencontainers.image.version="${CASHPILOT_VERSION}"' in text
    assert f'ENTRYPOINT ["/app/entrypoint.sh", "/app/{binary_name}", "--disposable", "--port", "{port}"]' in text


@pytest.mark.parametrize(
    ("job_id", "dockerfile_path", "legacy_file", "scope", "crate_name", "binary_name"),
    [
        ("build-ui", "rust/packaging/docker/Dockerfile", "Dockerfile", "ui", "cashpilot-server", "cashpilot-server"),
        (
            "build-worker",
            "rust/packaging/docker/Dockerfile.worker",
            "Dockerfile.worker",
            "worker",
            "cashpilot-worker",
            "cashpilot-worker",
        ),
    ],
)
def test_build_yml_stages_and_builds_rust_images_behind_flag(
    job_id: str,
    dockerfile_path: str,
    legacy_file: str,
    scope: str,
    crate_name: str,
    binary_name: str,
):
    steps = _workflow("build")["jobs"][job_id]["steps"]
    stage = next(step for step in steps if step.get("if") == "inputs.use_rust_images")
    build = next(step for step in steps if step.get("id") == "build")
    assert steps.index(stage) < steps.index(build)
    assert f"-p {crate_name} --target x86_64-unknown-linux-gnu" in stage["run"]
    assert f"-p {crate_name} --target aarch64-unknown-linux-gnu" in stage["run"]
    assert f"rust/packaging/docker/bin/amd64/{binary_name}" in stage["run"]
    assert f"rust/packaging/docker/bin/arm64/{binary_name}" in stage["run"]
    if job_id == "build-ui":
        for asset in ("services", "app/i18n", "app/themes.json", "app/static", "dist-csr", "dist-hydrate"):
            assert asset in stage["run"], f"build-ui Rust staging missing {asset}"
    # Pin both branches exactly: with the switch off, 3.x builds must be unchanged.
    flag = "inputs.use_rust_images"
    assert build["with"]["file"] == f"${{{{ {flag} && '{dockerfile_path}' || '{legacy_file}' }}}}"
    assert build["with"]["context"] == f"${{{{ {flag} && 'rust/packaging/docker' || '.' }}}}"
    cache = f"scope=${{{{ {flag} && '{scope}-rust' || '{scope}' }}}}"
    assert build["with"]["cache-from"] == f"type=gha,{cache}"
    assert build["with"]["cache-to"] == f"type=gha,mode=max,{cache}"
    assert f"${{{{ {flag} && 'BIN_LAYOUT=multiarch' || '' }}}}" in build["with"]["build-args"]
    assert "CASHPILOT_VERSION=${{ needs.resolve-tags.outputs.version }}" in build["with"]["build-args"]


def test_workspace_version_and_upgrading_draft_are_not_flipped_yet():
    cargo = tomllib.loads((ROOT / "rust" / "Cargo.toml").read_text(encoding="utf-8"))
    assert cargo["workspace"]["package"]["version"] == "0.1.0"
    upgrading = (ROOT / "UPGRADING.md").read_text(encoding="utf-8")
    assert "## What changed in 4.0" in upgrading
    assert "**Draft. 4.0.0 is not released yet.**" in upgrading


def _stage_prefix(job_id: str) -> tuple[str, dict]:
    """The Rust staging script of ``job_id`` up to its first ``cargo build``."""
    steps = _workflow("build")["jobs"][job_id]["steps"]
    stage = next(step for step in steps if step.get("if") == "inputs.use_rust_images")
    lines = stage["run"].splitlines()
    first_build = next(i for i, line in enumerate(lines) if line.lstrip().startswith("cargo build"))
    return "\n".join(lines[:first_build]) + "\n", stage.get("env") or {}


@pytest.mark.parametrize("job_id", ["build-ui", "build-worker"])
@pytest.mark.parametrize(("release_build", "version", "want"), [("true", "4.0.1", "4.0.1"), ("false", "latest", None)])
def test_rust_staging_builds_a_release_with_its_own_version(
    tmp_path: Path, job_id: str, release_build: str, version: str, want: str | None
):
    """A Rust binary takes its release from the workspace version, and a 0.x build is a
    development build with no default tunnel image (rust/crates/config/src/containers.rs).
    So a release build must stamp its version, and update the lockfile, before cargo builds."""
    import os
    import subprocess
    import sys

    script, env = _stage_prefix(job_id)
    (tmp_path / "rust").mkdir()
    manifest = tmp_path / "rust" / "Cargo.toml"
    original = (ROOT / "rust" / "Cargo.toml").read_text(encoding="utf-8")
    manifest.write_text(original, encoding="utf-8")
    shims = tmp_path / "shims"
    shims.mkdir()
    log = tmp_path / "calls.log"
    for tool in ("sudo", "rustup", "cargo"):
        shim = shims / tool
        shim.write_text(f'#!/bin/sh\necho "{tool} $*" >> "{log}"\n', encoding="utf-8")
        shim.chmod(0o755)
    (shims / "python3").write_text(f'#!/bin/sh\nexec "{sys.executable}" "$@"\n', encoding="utf-8")
    (shims / "python3").chmod(0o755)
    (tmp_path / "stage.sh").write_text(script, encoding="utf-8")
    run_env = {
        **os.environ,
        "PATH": f"{shims}{os.pathsep}{os.environ['PATH']}",
        "RELEASE_BUILD": release_build,
        "VERSION": version,
    }
    subprocess.run(["bash", "stage.sh"], cwd=tmp_path, env=run_env, check=True)
    stamped = tomllib.loads(manifest.read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
    if want is None:
        assert manifest.read_text(encoding="utf-8") == original
        assert not [c for c in calls if c.startswith("cargo ")]
    else:
        assert stamped == want
        assert "cargo update --manifest-path rust/Cargo.toml --workspace" in calls
    # The step passes the release flag and version the script reads.
    assert env.get("RELEASE_BUILD") == "${{ inputs.release_build }}"
    assert env.get("VERSION") == "${{ needs.resolve-tags.outputs.version }}"
