"""Exercise the documented command without starting a Docker daemon."""

import hashlib
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
README = ROOT / "README.md"
COMPOSE = "services: {}\n"


@pytest.fixture
def installer(tmp_path):
    readme = README.read_text(encoding="utf-8")
    match = re.search(r"^bash <<'CASHPILOT_INSTALL'\n(.*?)^CASHPILOT_INSTALL$", readme, re.M | re.S)
    assert match, "the README must show the complete fresh-install command"
    script = match[1]
    digest = hashlib.sha256(COMPOSE.encode()).hexdigest()
    script, replacements = re.subn(r"(?m)^checksum=[a-f0-9]{64}$", f"checksum={digest}", script)
    assert replacements == 1, "the Compose asset must have an embedded SHA-256"

    tools = tmp_path / "bin"
    tools.mkdir()
    for name, content in {
        "curl": 'printf "%s" "$COMPOSE_FIXTURE" > "${@: -1}"',
        "docker": 'if [ "$1" = "compose" ] && [ "$2" = "version" ]; then echo "v2.33.0"; exit 0; fi\nif [ "$1" = "volume" ] && [ "$2" = "ls" ]; then exit 0; fi\nif [ "$4" = "port" ]; then [ -n "${PUBLISHED:-}" ] || exit 1; echo "$PUBLISHED"; exit 0; fi\nprintf "%s\\n" "$*" >> "$INSTALL_LOG"',
    }.items():
        executable = tools / name
        executable.write_text(f"#!/usr/bin/env bash\n{content}\n", encoding="utf-8")
        executable.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{tools}:{os.environ['PATH']}",
        "COMPOSE_FIXTURE": COMPOSE,
        "INSTALL_LOG": str(tmp_path / "docker-invocations"),
    }

    def run(**overrides):
        return subprocess.run(
            ["bash", "-c", script], cwd=tmp_path, env={**env, **overrides}, capture_output=True, check=False
        )

    return run


def test_fresh_install_can_be_rerun_without_fetching_or_overwriting_compose(installer, tmp_path):
    assert installer().returncode == 0
    compose = tmp_path / "cashpilot" / "docker-compose.yml"
    inode = compose.stat().st_ino
    assert installer(COMPOSE_FIXTURE="corrupt download").returncode == 0
    assert compose.read_text(encoding="utf-8") == COMPOSE
    assert compose.stat().st_ino == inode
    assert (tmp_path / "docker-invocations").read_text().splitlines() == [
        "compose -f docker-compose.yml pull --quiet",
        "compose -f docker-compose.yml up -d --pull missing",
        "compose -f docker-compose.yml pull --quiet",
        "compose -f docker-compose.yml up -d --pull missing",
    ]


@pytest.mark.parametrize(
    ("published", "shown"),
    [
        ("127.0.0.1:8088", "http://127.0.0.1:8088"),
        ("0.0.0.0:8080", "http://localhost:8080"),
        ("[::]:8080", "http://localhost:8080"),
        ("0.0.0.0:8088\n[::]:8088", "http://localhost:8088"),
        ("", "http://localhost:8080"),
    ],
)
def test_install_ends_with_the_address_and_how_to_read_the_token(installer, published, shown):
    result = installer(PUBLISHED=published)
    assert result.returncode == 0, result.stderr
    assert result.stdout.decode().splitlines()[-3:] == [
        f"Dashboard: {shown}",
        "On a first install, the setup token is in the server's log. Read it with:",
        "  docker logs cashpilot-ui 2>&1 | grep 'Setup token'",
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
    expected = readme.read_text(encoding="utf-8")
    assert f"release=v9.8.7\nchecksum={digest}\n" in expected
    assert subprocess.check_output(["git", "show", ":README.md"], cwd=tmp_path, text=True) == expected
    subprocess.run(args, cwd=tmp_path, env=environment, check=True)
    assert readme.read_text(encoding="utf-8") == expected
