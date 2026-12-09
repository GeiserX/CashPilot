"""Every package CI installs is pinned by hash, uv included.

A `pip install httpx` in a workflow takes whatever PyPI serves on the day of
the run. Project dependencies come from uv.lock (`uv sync --frozen`, which
checks every artifact against the lock's hashes); a separate toolchain such as
the docs build installs a compiled requirements file with `--require-hashes`;
uv itself comes out of the uv image Dockerfile pins by digest
(`.github/actions/setup-uv`).
"""

from __future__ import annotations

import os
import re
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
GITHUB = ROOT / ".github"
INSTALL_UV = GITHUB / "scripts" / "install-uv.sh"
PIP_INSTALL = re.compile(r"\b(?:pip3?|python3?\s+-m\s+pip)\s+install\b(?P<args>[^\n;&|]*)")


def _run_blocks(path: Path):
    """Every `run:` script of a workflow or a composite action, with its step name."""
    doc = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
    jobs = doc.get("jobs") or {}
    steps = [s for job in jobs.values() for s in job.get("steps") or []]
    steps += (doc.get("runs") or {}).get("steps") or []
    return [(s.get("name") or s.get("run", "")[:40], s["run"]) for s in steps if "run" in s]


def _sources():
    files = sorted(GITHUB.glob("workflows/*.yml")) + sorted(GITHUB.glob("actions/**/action.yml"))
    blocks = [(f, name, run) for f in files for name, run in _run_blocks(f)]
    blocks += [(f, f.name, f.read_text(encoding="utf-8")) for f in sorted(GITHUB.glob("scripts/*.sh"))]
    return blocks


def unpinned_pip_installs(blocks):
    """(file, step, command) for each pip install that is not hash-checked."""
    found = []
    for path, name, text in blocks:
        code = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
        for match in PIP_INSTALL.finditer(code):
            args = match.group("args").split()
            files = [args[i + 1] for i, a in enumerate(args[:-1]) if a in {"-r", "--requirement"}]
            hashed = "--require-hashes" in args and files and all(_every_line_hashed(ROOT / f) for f in files)
            if not hashed:
                found.append((str(path.relative_to(ROOT)), name, match.group(0).strip()))
    return found


def _every_line_hashed(path: Path) -> bool:
    if not path.is_file():
        return False
    entries = re.split(r"(?<!\\)\n", path.read_text(encoding="utf-8"))
    reqs = [e for e in entries if e.strip() and not e.lstrip().startswith("#")]
    return bool(reqs) and all("--hash=sha256:" in r for r in reqs)


def test_the_scan_sees_the_installs_it_guards():
    """It must find the hashed docs install, or it could pass by matching nothing."""
    commands = [m.group(0) for _, _, text in _sources() for m in PIP_INSTALL.finditer(text)]
    assert any("docs/requirements-docs.txt" in c for c in commands), commands


def test_no_ci_step_pip_installs_without_hashes():
    offenders = unpinned_pip_installs(_sources())
    assert not offenders, (
        "these steps install from PyPI without checking hashes. Use `uv sync --frozen` for the "
        "app's dependencies, or `pip install --require-hashes -r <compiled file>` for a separate "
        f"toolchain: {offenders}"
    )


@pytest.mark.parametrize(
    "command",
    [
        "pip install uv",
        "python -m pip install --upgrade pip uv",
        "pip install httpx pyyaml",
        "pip install -r docs/requirements-docs.in",
        "pip install --require-hashes -r docs/requirements-docs.in",
    ],
)
def test_the_guard_catches_an_unpinned_install(command):
    assert unpinned_pip_installs([(ROOT / "x.yml", "step", f"set -e\n{command}\n")])


def test_the_docs_requirements_are_compiled_from_their_input():
    """The compiled file pins the same top-level packages its .in file names."""
    wanted = {
        line.split("==")[0].strip().lower()
        for line in (ROOT / "docs/requirements-docs.in").read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.startswith("#")
    }
    compiled = (ROOT / "docs/requirements-docs.txt").read_text(encoding="utf-8")
    pinned = dict(re.findall(r"^([A-Za-z0-9_.-]+)==(\S+)", compiled, re.M))
    pinned = {k.lower(): v for k, v in pinned.items()}
    for line in (ROOT / "docs/requirements-docs.in").read_text(encoding="utf-8").splitlines():
        if "==" in line:
            name, version = line.split("==")
            assert pinned.get(name.strip().lower()) == version.strip(), (name, version, pinned)
    assert wanted <= set(pinned)


def test_every_job_that_runs_uv_installs_it_first():
    for path in sorted(GITHUB.glob("workflows/*.yml")):
        jobs = yaml.safe_load(path.read_text(encoding="utf-8")).get("jobs") or {}
        for job_name, job in jobs.items():
            installed = False
            for step in job.get("steps") or []:
                if step.get("uses") == "./.github/actions/setup-uv":
                    installed = True
                run = step.get("run", "")
                if re.search(r"(^|[\s;&|(])uv (sync|run|pip|export)\b", run):
                    assert installed, f"{path.name}:{job_name} runs uv before installing the pinned one"


# --- the installer itself, against a stand-in docker -------------------------

UV_REF = "ghcr.io/astral-sh/uv:0.13.13@sha256:" + "b" * 64


@pytest.fixture
def fake_docker(tmp_path):
    """A docker whose `cp` writes a uv that reports $FAKE_UV_VERSION."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    docker = bin_dir / "docker"
    docker.write_text(
        "#!/bin/sh\n"
        'printf "%s\\n" "$*" >> "$CALLS"\n'
        'case "$1" in\n'
        "  create) echo cid ;;\n"
        '  cp) printf \'#!/bin/sh\\necho "uv %s (abc 2026-12-04)"\\n\' "$FAKE_UV_VERSION" > "$3"; chmod +x "$3" ;;\n'
        "esac\n"
    )
    docker.chmod(0o755)
    return bin_dir


def _install(tmp_path, fake_docker, dockerfile_text, version="0.13.13"):
    dockerfile = tmp_path / "Dockerfile"
    dockerfile.write_text(dockerfile_text)
    env = {
        **os.environ,
        "PATH": f"{fake_docker}{os.pathsep}{os.environ['PATH']}",
        "CALLS": str(tmp_path / "calls"),
        "DOCKERFILE": str(dockerfile),
        "GITHUB_PATH": str(tmp_path / "github_path"),
        "FAKE_UV_VERSION": version,
    }
    return subprocess.run(
        ["bash", str(INSTALL_UV), str(tmp_path / "uv-bin")], env=env, capture_output=True, text=True, check=False
    )


def test_the_installer_pulls_the_digest_dockerfile_pins(tmp_path, fake_docker):
    proc = _install(tmp_path, fake_docker, f"FROM {UV_REF} AS uv\n")
    assert proc.returncode == 0, proc.stderr
    calls = (tmp_path / "calls").read_text()
    assert f"pull --quiet {UV_REF}" in calls
    assert f"create {UV_REF} /uv" in calls
    assert (tmp_path / "github_path").read_text().strip() == str(tmp_path / "uv-bin")


def test_the_installer_refuses_a_uv_pinned_by_tag_alone(tmp_path, fake_docker):
    proc = _install(tmp_path, fake_docker, "FROM ghcr.io/astral-sh/uv:0.13.13 AS uv\n")
    assert proc.returncode != 0
    assert "pinned by tag and digest" in proc.stdout + proc.stderr
    assert not (tmp_path / "github_path").exists()


def test_the_installer_refuses_a_binary_that_is_not_the_pinned_version(tmp_path, fake_docker):
    proc = _install(tmp_path, fake_docker, f"FROM {UV_REF} AS uv\n", version="0.9.0")
    assert proc.returncode != 0
    assert "not uv 0.13.13" in proc.stdout + proc.stderr


def test_both_images_pin_the_same_uv_digest():
    """CI installs the uv of Dockerfile; the worker image must build with the same bytes."""
    pattern = r"ghcr\.io/astral-sh/uv:[0-9.]+@sha256:[0-9a-f]{64}"
    ui = re.findall(pattern, (ROOT / "Dockerfile").read_text(encoding="utf-8"))
    worker = re.findall(pattern, (ROOT / "Dockerfile.worker").read_text(encoding="utf-8"))
    assert ui and ui == worker, (ui, worker)
