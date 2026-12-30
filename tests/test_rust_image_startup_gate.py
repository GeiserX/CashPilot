"""Every Rust container image runs on a base matching the CI glibc and proves it starts on amd64 and arm64."""

from __future__ import annotations

import os
import re
import shlex
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
SCRIPT = ROOT / ".github" / "scripts" / "check-rust-image-start.sh"
RUST_DOCKERFILES = (
    ROOT / "rust" / "packaging" / "docker" / "Dockerfile",
    ROOT / "rust" / "packaging" / "docker" / "Dockerfile.worker",
    ROOT / "rust" / "packaging" / "docker" / "Dockerfile.socket-proxy",
)


def _workflow(name: str) -> dict:
    return yaml.safe_load((WORKFLOWS / f"{name}.yml").read_text(encoding="utf-8"))


def test_rust_dockerfiles_pin_the_same_trixie_base():
    pins: dict[str, str] = {}
    for df in RUST_DOCKERFILES:
        text = df.read_text(encoding="utf-8")
        assert "bookworm" not in text, f"{df.name} still uses bookworm (glibc 2.36 < ubuntu-latest glibc 2.39)"
        matches = re.findall(r"^FROM (debian:trixie-slim@sha256:[0-9a-f]{64})$", text, re.M)
        assert len(matches) == 1, f"{df.name} must pin debian:trixie-slim by digest"
        pins[df.name] = matches[0]
    assert len(set(pins.values())) == 1, pins


def test_rust_yml_pulls_the_bases_the_dockerfiles_pin(tmp_path):
    """The probe reads the pins from the Dockerfiles, so a base bump cannot leave it on the old one."""
    script = next(
        step["run"]
        for step in _workflow("rust")["jobs"]["images"]["steps"]
        if step.get("name") == "Probe isolated images without publishing"
    )
    head = script[: script.index("for role in")]
    docker = tmp_path / "docker"
    docker.write_text('#!/bin/sh\n[ "$1" != pull ] || echo "PULL $2"\n')
    docker.chmod(0o755)
    env = {**os.environ, "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}"}
    out = subprocess.run(["bash", "-c", head], cwd=ROOT / "rust", env=env, capture_output=True, text=True, check=True)
    wanted = {
        m
        for df in RUST_DOCKERFILES
        for m in re.findall(r"^FROM (\S+@sha256:\S+)", df.read_text(encoding="utf-8"), re.M)
    }
    assert len(wanted) == 2
    assert {line.removeprefix("PULL ") for line in out.stdout.splitlines() if line.startswith("PULL ")} == wanted


@pytest.mark.parametrize(
    ("job_id", "role", "image", "gated_by_flag"),
    [
        ("build-ui", "server", "drumsergio/cashpilot@$DIGEST", True),
        ("build-worker", "worker", "drumsergio/cashpilot-worker@$DIGEST", True),
        ("build-socket-proxy", "socket-proxy", "drumsergio/cashpilot-socket-proxy@$DIGEST", False),
    ],
)
def test_build_yml_starts_each_rust_image_on_both_architectures_before_tagging(
    job_id: str,
    role: str,
    image: str,
    gated_by_flag: bool,
):
    steps = _workflow("build")["jobs"][job_id]["steps"]
    build = next(step for step in steps if step.get("id") == "build")
    scan = next(step for step in steps if step.get("id") == "scan")
    check = next(
        (step for step in steps if "check-rust-image-start.sh" in str(step.get("run", ""))),
        None,
    )
    assert check is not None, f"{job_id} is missing the startup check step"
    assert steps.index(build) < steps.index(check) < steps.index(scan)
    assert check.get("env", {}).get("DIGEST") == "${{ steps.build.outputs.digest }}"
    expected_cmd = f'.github/scripts/check-rust-image-start.sh {role} "{image}" linux/amd64 linux/arm64'
    assert check["run"].strip() == expected_cmd
    assert "continue-on-error" not in check
    if gated_by_flag:
        assert check.get("if") == "inputs.use_rust_images"
    else:
        assert "if" not in check


def test_rust_yml_exercises_the_startup_check_for_all_three_roles():
    steps = _workflow("rust")["jobs"]["images"]["steps"]
    checks = [s for s in steps if "check-rust-image-start.sh" in str(s.get("run", ""))]
    run_text = "\n".join(s["run"] for s in checks)
    assert checks and "||" not in run_text
    assert all("continue-on-error" not in s for s in checks)
    for role in ("server", "worker", "socket-proxy"):
        assert f"check-rust-image-start.sh --pull=never {role} cashpilot-rust-{role}:disposable linux/amd64" in run_text


# Stands in for coreutils `timeout`, which macOS lacks: notes the limit, then runs the command.
PASS_THROUGH_TIMEOUT = 'echo "$@" >>"$(dirname "$0")/limits"; shift 2; exec "$@"'


def _run_with_stub_docker(
    tmp_path: Path, docker_script: str, *args: str, timeout_script: str = PASS_THROUGH_TIMEOUT
) -> subprocess.CompletedProcess[str]:
    for name, script in (("docker", docker_script), ("timeout", timeout_script)):
        stub = tmp_path / name
        stub.write_text("#!/usr/bin/env bash\n" + script + "\n", encoding="utf-8")
        stub.chmod(0o755)
    env = {**os.environ, "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}"}
    return subprocess.run(["bash", str(SCRIPT), *args], env=env, capture_output=True, text=True, check=False)


@pytest.mark.parametrize(
    ("role", "run_rc", "run_out", "expect_ok"),
    [
        ("server", 0, '{"exit":0,"warnings":[],"refusals":[]}', True),
        ("server", 127, "libc.so.6: version `GLIBC_2.39' not found", False),
        ("server", 0, "not-json", False),
        ("worker", 0, "0123456789abcdef", True),
        ("worker", 127, "libc.so.6: version `GLIBC_2.39' not found", False),
        ("worker", 0, "not-a-digest", False),
        ("socket-proxy", 1, "cashpilot-socket-proxy: listener check failed: No such file or directory", True),
        ("socket-proxy", 1, "libc.so.6: version `GLIBC_2.39' not found", False),
        ("socket-proxy", 127, "libc.so.6: version `GLIBC_2.39' not found", False),
        ("socket-proxy", 1, "some unrelated failure", False),
        ("socket-proxy", 0, "cashpilot-socket-proxy: listener check failed: bogus", False),
    ],
)
def test_startup_script_requires_exact_binary_outcome(
    tmp_path: Path, role: str, run_rc: int, run_out: str, expect_ok: bool
):
    proc = _run_with_stub_docker(
        tmp_path,
        f"""
case "$1" in
  pull) exit 0 ;;
  run) printf '%s\\n' {shlex.quote(run_out)} >&2; exit {run_rc} ;;
  *) exit 2 ;;
esac
""",
        role,
        "example/img@sha256:" + "a" * 64,
        "linux/amd64",
        "linux/arm64",
    )
    assert (proc.returncode == 0) is expect_ok, proc.stdout + proc.stderr
    if expect_ok:
        assert proc.stdout.count("ok      ") == 2
    else:
        # The refusal must come from what the image printed, not from a broken stand-in.
        assert proc.returncode == 1
        assert f"::error::{role} (linux/amd64) failed startup check (rc={run_rc}): {run_out}" in proc.stderr


@pytest.mark.parametrize("hangs", ["pull", "run"])
@pytest.mark.parametrize("role", ["server", "worker", "socket-proxy"])
def test_startup_script_fails_when_docker_hangs(tmp_path: Path, role: str, hangs: str):
    """`timeout` ends a hung command with exit 124; the script must stop there and pass nothing."""
    proc = _run_with_stub_docker(
        tmp_path,
        "exit 0",
        role,
        "example/img@sha256:" + "a" * 64,
        "linux/arm64",
        timeout_script=f'[ "$4" = {hangs} ] && exit 124; shift 2; exec "$@"',
    )
    assert proc.returncode == 1
    expected = "Could not pull" if hangs == "pull" else "failed startup check (rc=124)"
    assert expected in proc.stderr
    assert "ok      " not in proc.stdout


def test_every_docker_call_that_can_hang_has_a_limit(tmp_path: Path):
    proc = _run_with_stub_docker(
        tmp_path,
        """[ "$1" = run ] && echo 0123456789abcdef; exit 0""",
        "worker",
        "example/img@sha256:" + "a" * 64,
        "linux/arm64",
    )
    assert proc.returncode == 0, proc.stderr
    limits = (tmp_path / "limits").read_text(encoding="utf-8").splitlines()
    assert [line.split()[:4] for line in limits] == [
        ["--kill-after=30s", "300s", "docker", "pull"],
        ["--kill-after=30s", "120s", "docker", "run"],
    ]


def test_startup_script_fails_when_image_is_missing(tmp_path: Path):
    proc = _run_with_stub_docker(
        tmp_path,
        """
case "$1" in
  pull) echo "manifest unknown" >&2; exit 1 ;;
  *) exit 2 ;;
esac
""",
        "socket-proxy",
        "example/missing@sha256:" + "0" * 64,
        "linux/arm64",
    )
    assert proc.returncode != 0
    assert "Could not pull" in proc.stderr
