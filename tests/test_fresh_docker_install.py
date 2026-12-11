"""Exercise the documented command without starting a Docker daemon."""

import hashlib
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
README = ROOT / "README.md"
COMPOSE = "services: {}\n"
POLICY = "listen: {}\n"


def _installer(tmp_path, policy: bool):
    readme = README.read_text(encoding="utf-8")
    match = re.search(r"^bash <<'CASHPILOT_INSTALL'\n(.*?)^CASHPILOT_INSTALL$", readme, re.M | re.S)
    assert match, "the README must show the complete fresh-install command"
    script = match[1]
    digest = hashlib.sha256(COMPOSE.encode()).hexdigest()
    script, replacements = re.subn(r"(?m)^checksum=[a-f0-9]{64}$", f"checksum={digest}", script)
    assert replacements == 1, "the Compose asset must have an embedded SHA-256"
    # The compose file of a release that reads the socket proxy's policy from
    # cashpilot-socket-policy.yaml pins that file's SHA-256 too; an older
    # release pins none.
    policy_digest = hashlib.sha256(POLICY.encode()).hexdigest() if policy else ""
    script, replacements = re.subn(
        r"(?m)^policy_checksum=(?:[a-f0-9]{64})?$", f"policy_checksum={policy_digest}", script
    )
    assert replacements == 1, "the installer must pin the policy file's SHA-256 (empty for a release without one)"

    tools = tmp_path / "bin"
    tools.mkdir()
    for name, content in {
        "curl": 'case "${@: -3:1}" in */cashpilot-socket-policy.yaml) f=$POLICY_FIXTURE;; *) f=$COMPOSE_FIXTURE;; esac\n'
        'printf "%s" "$f" > "${@: -1}"',
        "docker": 'printf "%s\\n" "$*" >> "$INSTALL_LOG"',
    }.items():
        executable = tools / name
        executable.write_text(f"#!/usr/bin/env bash\n{content}\n", encoding="utf-8")
        executable.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{tools}:{os.environ['PATH']}",
        "COMPOSE_FIXTURE": COMPOSE,
        "POLICY_FIXTURE": POLICY,
        "INSTALL_LOG": str(tmp_path / "docker-invocations"),
    }

    def run(**overrides):
        return subprocess.run(
            ["bash", "-c", script], cwd=tmp_path, env={**env, **overrides}, capture_output=True, check=False
        )

    return run


@pytest.fixture
def installer(tmp_path):
    return _installer(tmp_path, policy=False)


@pytest.fixture
def policy_installer(tmp_path):
    return _installer(tmp_path, policy=True)


def test_a_release_with_a_policy_file_installs_both_and_checks_both(policy_installer, tmp_path):
    assert policy_installer().returncode == 0
    folder = tmp_path / "cashpilot"
    assert (folder / "docker-compose.yml").read_text(encoding="utf-8") == COMPOSE
    assert (folder / "cashpilot-socket-policy.yaml").read_text(encoding="utf-8") == POLICY
    # A rerun keeps both and fetches neither.
    assert policy_installer(COMPOSE_FIXTURE="corrupt", POLICY_FIXTURE="corrupt").returncode == 0
    assert (folder / "cashpilot-socket-policy.yaml").read_text(encoding="utf-8") == POLICY
    assert (tmp_path / "docker-invocations").read_text().splitlines() == [
        "compose -f docker-compose.yml up -d --pull missing",
        "compose -f docker-compose.yml up -d --pull missing",
    ]


def test_a_bad_policy_download_never_reaches_docker(policy_installer, tmp_path):
    assert policy_installer(POLICY_FIXTURE="corrupt download").returncode != 0
    assert not (tmp_path / "cashpilot" / "cashpilot-socket-policy.yaml").exists()
    assert not (tmp_path / "docker-invocations").exists()


def test_an_edited_policy_file_is_never_run(policy_installer, tmp_path):
    folder = tmp_path / "cashpilot"
    assert policy_installer().returncode == 0
    (folder / "cashpilot-socket-policy.yaml").write_text("loosened by hand", encoding="utf-8")
    assert policy_installer().returncode != 0
    assert len((tmp_path / "docker-invocations").read_text().splitlines()) == 1


def test_a_release_without_a_policy_file_fetches_none(installer, tmp_path):
    assert installer().returncode == 0
    assert not (tmp_path / "cashpilot" / "cashpilot-socket-policy.yaml").exists()


def test_fresh_install_can_be_rerun_without_fetching_or_overwriting_compose(installer, tmp_path):
    assert installer().returncode == 0
    compose = tmp_path / "cashpilot" / "docker-compose.yml"
    inode = compose.stat().st_ino
    assert installer(COMPOSE_FIXTURE="corrupt download").returncode == 0
    assert compose.read_text(encoding="utf-8") == COMPOSE
    assert compose.stat().st_ino == inode
    assert (tmp_path / "docker-invocations").read_text().splitlines() == [
        "compose -f docker-compose.yml up -d --pull missing",
        "compose -f docker-compose.yml up -d --pull missing",
    ]


def test_bad_download_never_reaches_docker_or_leaves_a_compose_file(installer, tmp_path):
    assert installer(COMPOSE_FIXTURE="corrupt download").returncode != 0
    assert not list((tmp_path / "cashpilot").iterdir())
    assert not (tmp_path / "docker-invocations").exists()


def test_existing_compose_is_preserved_and_never_run_if_it_differs(installer, tmp_path):
    directory = tmp_path / "cashpilot"
    directory.mkdir()
    compose = directory / "docker-compose.yml"
    compose.write_text("existing bespoke file", encoding="utf-8")
    assert installer().returncode != 0
    assert compose.read_text(encoding="utf-8") == "existing bespoke file"
    assert not (tmp_path / "docker-invocations").exists()


def test_release_moves_the_installer_to_the_asset_it_published(tmp_path):
    readme = tmp_path / "README.md"
    readme.write_bytes(README.read_bytes())
    asset = tmp_path / "assets" / "docker-compose.yml"
    asset.parent.mkdir()
    asset.write_text(COMPOSE, encoding="utf-8")
    (asset.parent / "cashpilot-socket-policy.yaml").write_text(POLICY, encoding="utf-8")
    script = Path(".github/scripts/pin-install-readme.py")
    (tmp_path / script.parent).mkdir(parents=True)
    shutil.copy(ROOT / script, tmp_path / script)
    workflow = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))
    run = next(
        step["run"]
        for job in workflow["jobs"].values()
        for step in job.get("steps", [])
        if step.get("name") == "Refresh the README installer"
    )
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    args = ["bash", "-euo", "pipefail", "-c", run]
    environment = {**os.environ, "TAG": "v9.8.7", "RUNNER_TEMP": str(tmp_path)}
    subprocess.run(args, cwd=tmp_path, env=environment, check=True)

    digest = hashlib.sha256(COMPOSE.encode()).hexdigest()
    policy_digest = hashlib.sha256(POLICY.encode()).hexdigest()
    expected = readme.read_text(encoding="utf-8")
    assert f"release=v9.8.7\nchecksum={digest}\npolicy_checksum={policy_digest}\n" in expected
    assert subprocess.check_output(["git", "show", ":README.md"], cwd=tmp_path, text=True) == expected
    subprocess.run(args, cwd=tmp_path, env=environment, check=True)
    assert readme.read_text(encoding="utf-8") == expected


def test_pin_refuses_missing_policy_when_compose_reads_it(tmp_path):
    """A compose asset that reads cashpilot-socket-policy.yaml must not silently
    pin an empty policy_checksum= if the policy asset is missing."""
    readme = tmp_path / "README.md"
    original = README.read_text(encoding="utf-8")
    readme.write_text(original, encoding="utf-8")
    asset = tmp_path / "assets" / "docker-compose.yml"
    asset.parent.mkdir()
    asset.write_text(
        "services: {}\nconfigs:\n  cashpilot_socket_policy:\n    file: ./cashpilot-socket-policy.yaml\n",
        encoding="utf-8",
    )
    proc = subprocess.run(
        [sys.executable, str(ROOT / ".github/scripts/pin-install-readme.py"), "v9.8.7", str(asset), str(readme)],
        capture_output=True,
        text=True,
    )
    assert proc.returncode != 0
    assert "cashpilot-socket-policy.yaml" in proc.stderr
    assert readme.read_text(encoding="utf-8") == original
