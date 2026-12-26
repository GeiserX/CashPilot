"""Release builds run the Rust services on both supported architectures."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import tomllib
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
RUST_DOCKER = ROOT / "rust" / "packaging" / "docker"


def _workflow(name: str) -> dict:
    return yaml.safe_load((WORKFLOWS / f"{name}.yml").read_text(encoding="utf-8"))


def test_build_yml_use_rust_images_defaults_to_true():
    doc = _workflow("build")
    triggers = doc.get("on") or doc[True]
    for trigger in ("workflow_call", "workflow_dispatch"):
        inp = triggers[trigger]["inputs"]["use_rust_images"]
        assert inp["type"] == "boolean"
        assert inp["default"] is True, trigger


def test_release_calls_the_rust_build_for_all_three_images():
    build = _workflow("release")["jobs"]["build"]
    assert build["uses"] == "./.github/workflows/build.yml"
    inputs = build["with"]
    assert inputs["release_build"] is inputs["build_ui"] is inputs["build_worker"] is True
    assert "use_rust_images" not in inputs  # inherit the tested workflow_call default
    assert inputs["version"] == "${{ needs.release.outputs.new_tag }}"
    jobs = _workflow("build")["jobs"]
    for name, condition in (
        ("build-ui", "inputs.build_ui"),
        ("build-worker", "inputs.build_worker"),
        ("build-socket-proxy", "inputs.build_worker && inputs.release_build"),
    ):
        assert jobs[name]["if"] == condition
        recipe = next(s for s in jobs[name]["steps"] if s.get("id") == "build")["with"]
        assert recipe["platforms"] == "linux/amd64,linux/arm64"
        if name == "build-socket-proxy":
            assert recipe["file"] == "rust/packaging/docker/Dockerfile.socket-proxy"
            assert "BIN_LAYOUT=multiarch" in recipe["build-args"]


@pytest.mark.parametrize(
    ("dockerfile_name", "binary_name", "port"),
    [
        ("Dockerfile", "cashpilot-server", "8080"),
        ("Dockerfile.worker", "cashpilot-worker", "8081"),
    ],
)
def test_rust_dockerfiles_serve_with_multiarch_and_version_env(
    dockerfile_name: str,
    binary_name: str,
    port: str,
):
    text = (RUST_DOCKER / dockerfile_name).read_text(encoding="utf-8")
    assert "ARG BIN_LAYOUT=flat" in text
    assert f"COPY {binary_name} /{binary_name}" in text
    assert f"COPY bin/${{TARGETARCH}}/{binary_name} /{binary_name}" in text
    # The multi-arch stage must declare TARGETARCH itself, and the selected stage
    # must follow BIN_LAYOUT.
    multiarch = text.split("FROM scratch AS bin-multiarch", 1)[1].split("FROM ", 1)[0]
    assert "ARG TARGETARCH" in multiarch
    assert "FROM bin-${BIN_LAYOUT} AS bin-selected" in text
    assert f"COPY --from=bin-selected /{binary_name} /app/{binary_name}" in text
    assert "ARG CASHPILOT_VERSION=dev" in text
    assert "ENV CASHPILOT_VERSION=${CASHPILOT_VERSION}" in text
    assert 'LABEL org.opencontainers.image.version="${CASHPILOT_VERSION}"' in text
    assert f'ENTRYPOINT ["/app/entrypoint.sh", "/app/{binary_name}", "serve", "--port", "{port}"]' in text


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


def test_workspace_and_package_versions_match_their_locks():
    def read_toml(name):
        return tomllib.loads((ROOT / name).read_text(encoding="utf-8"))

    version = read_toml("rust/Cargo.toml")["workspace"]["package"]["version"]
    assert version == "4.0.0"
    packages = read_toml("rust/Cargo.lock")["package"]
    local = {p["name"]: p["version"] for p in packages if "source" not in p}
    assert {"cashpilot-server", "cashpilot-worker", "cashpilot-socket-proxy", "cashpilot-desktop"} <= local.keys()
    assert set(local.values()) == {version}
    assert read_toml("pyproject.toml")["project"]["version"] == version
    assert [p["version"] for p in read_toml("uv.lock")["package"] if p["name"] == "cashpilot"] == [version]
    frontend = ROOT / "rust/apps/desktop/frontend"
    package = json.loads((frontend / "package.json").read_text())
    lock = json.loads((frontend / "package-lock.json").read_text())
    assert package["version"] == lock["version"] == lock["packages"][""]["version"] == version


def test_installer_and_store_templates_follow_the_same_release():
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    pin = re.search(r"^release=v(\d+\.\d+\.\d+)\nchecksum=([0-9a-f]{64})$", readme, re.M)
    assert pin
    version, checksum = pin.groups()
    # The installer names a released asset: the tag's Compose file with its pins
    # on the tag's series, as release-assets.sh renders it. Tags before 4.0
    # still carried the pins of the series before them.
    tagged = subprocess.run(["git", "show", f"refs/tags/v{version}:docker-compose.yml"], cwd=ROOT, capture_output=True)
    assert tagged.returncode == 0, tagged.stderr
    series = version.rsplit(".", 1)[0].encode()
    compose = re.sub(rb"(drumsergio/cashpilot(?:-worker|-socket-proxy)?):\d+\.\d+", rb"\g<1>:" + series, tagged.stdout)
    assert checksum == hashlib.sha256(compose).hexdigest()
    stores = ROOT / "contrib/app-stores"
    casa = yaml.safe_load((stores / "casaos/CashPilot/docker-compose.yml").read_text())
    tipi = stores / "runtipi/cashpilot"
    assert casa["x-casaos"]["version"] == json.loads((tipi / "config.json").read_text())["version"] == version
    images = {f"drumsergio/cashpilot{suffix}:{version}" for suffix in ("", "-worker", "-socket-proxy")}
    for doc in (casa, yaml.safe_load((tipi / "docker-compose.yml").read_text())):
        assert {s["image"] for s in doc["services"].values()} == images
    for image in images:
        template = image.split("/")[1].split(":")[0] + ".xml"
        assert f"<Repository>{image}</Repository>" in (ROOT / "unraid" / template).read_text()


@pytest.mark.parametrize(
    ("subject", "occupied", "success"),
    [
        ("feat!: switch images", False, True),
        ("feat: switch images", False, False),
        ("feat!: switch images", True, False),
    ],
)
def test_first_rust_release_requires_the_major_bump_and_free_tags(tmp_path, subject, occupied, success):
    steps = _workflow("release")["jobs"]["release"]["steps"]
    allocate = next(step["run"] for step in steps if step.get("id") == "version")
    # No git mutations or registry access. Use a log longer than a pipe buffer
    # so an early grep match cannot hide a broken pipe under pipefail.
    mock_git = """
git() {
    case "$*" in
        *--contains*) return 0 ;;
        tag*) echo v3.7.0 ;;
        log*) echo "$SUBJECT"; printf '%200000s' x ;;
        *) return 1 ;;
    esac
}
"""
    read_tag = tmp_path / ".github/trivy/read-tag.sh"
    read_tag.parent.mkdir(parents=True)
    read_tag.write_text("#!/bin/sh\n" + ("echo occupied" if occupied else "exit 0"))
    read_tag.chmod(0o755)
    output = tmp_path / "output"
    result = subprocess.run(
        ["bash", "-eo", "pipefail", "-c", mock_git + allocate],
        cwd=tmp_path,
        env={**os.environ, "GITHUB_OUTPUT": str(output), "SUBJECT": subject},
        capture_output=True,
        text=True,
        timeout=10,
    )
    if success:
        assert result.returncode == 0, result.stderr
        assert "new_tag=v4.0.0" in output.read_text().splitlines()
    else:
        assert result.returncode != 0 and "Expected v4.0.0" in result.stdout
        assert "new_tag=" not in output.read_text()
        if occupied:
            assert "Re-run failed jobs" in result.stdout
            assert "30 days" in result.stdout
            assert "next patch" not in result.stdout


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
