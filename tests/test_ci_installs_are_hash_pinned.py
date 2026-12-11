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
import tomllib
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


# --- uv sync must not build from source behind the lock's back ---------------

# A locked package with no wheel for the job's Python is built from its sdist.
# The sdist is hashed, but its build backend (setuptools, maturin) is fetched
# from PyPI at whatever version is current, with no hash. `--no-build` refuses
# that; a job may only skip it when it must run on the Python the images ship
# (3.15, for which uv.lock has no MarkupSafe, PyYAML or pydantic-core wheel).
# Each entry here is a job that still builds from source on purpose.
SOURCE_BUILD_ALLOWED = {
    ("collector-live-check.yml", "live"),
    ("release.yml", "ci"),
    ("test.yml", "test"),
}
UV_SYNC = re.compile(r"(?:^|[\s;&|(])uv sync\b(?P<args>[^\n;&|]*)")


def _locked_packages_without_a_wheel(minor: int) -> list[str]:
    """Locked packages uv would build from source on CPython 3.<minor> (Windows-only ones aside)."""
    lock = tomllib.loads((ROOT / "uv.lock").read_text(encoding="utf-8"))
    missing = []
    for package in lock["package"]:
        names = [w["url"].rsplit("/", 1)[1][:-4] for w in package.get("wheels", [])]
        if "sdist" not in package and not names:
            continue  # the project itself
        if names and all(n.split("-")[-1].startswith("win") for n in names):
            continue
        if not any(_wheel_fits(n, minor) for n in names):
            missing.append(package["name"])
    return missing


def _wheel_fits(name: str, minor: int) -> bool:
    """Whether uv can install this wheel on CPython 3.<minor> on the runner (x86_64 glibc Linux)."""
    py_tags, abi, platform = name.split("-")[-3:]
    if not any(
        p == "any" or (p.endswith("_x86_64") and (p.startswith("manylinux") or p == "linux_x86_64"))
        for p in platform.split(".")
    ):
        return False
    for tag in py_tags.split("."):
        if tag.startswith("py3") and abi == "none":
            return True
        if tag == f"cp3{minor}" and abi == f"cp3{minor}":
            return True
        if tag.startswith("cp3") and tag[3:].isdigit() and abi == "abi3" and int(tag[3:]) <= minor:
            return True
    return False


def source_builds(workflows):
    """(file, job, python, command) for each uv sync that may build a package from source."""
    found = []
    for path in workflows:
        jobs = yaml.safe_load(path.read_text(encoding="utf-8")).get("jobs") or {}
        for job_name, job in jobs.items():
            python = None
            for step in job.get("steps") or []:
                version = (step.get("with") or {}).get("python-version")
                python = str(version) if version is not None else python
                code = "\n".join(line for line in step.get("run", "").splitlines() if not line.lstrip().startswith("#"))
                for match in UV_SYNC.finditer(code):
                    if (path.name, job_name) in SOURCE_BUILD_ALLOWED:
                        continue
                    command = match.group(0).strip()
                    wheels_only = "--no-build" in match.group("args").split()
                    minor = int(python.split(".")[1]) if python and python.startswith("3.") else None
                    if not wheels_only or minor is None or _locked_packages_without_a_wheel(minor):
                        found.append((path.name, job_name, python, command))
    return found


def test_no_ci_uv_sync_builds_from_source():
    offenders = source_builds(sorted(GITHUB.glob("workflows/*.yml")))
    assert not offenders, (
        "these steps can build a locked package from its sdist, which fetches the build backend "
        "from PyPI without a hash. Pass --no-build and run on a Python uv.lock has a wheel of "
        f"every package for: {offenders}"
    )


def test_the_guard_sees_the_wheel_only_installs():
    """It must find the wheel-only installs, or it could pass by matching nothing."""
    assert not _locked_packages_without_a_wheel(14)
    commands = [
        m.group(0)
        for path in GITHUB.glob("workflows/*.yml")
        for m in UV_SYNC.finditer(path.read_text(encoding="utf-8"))
    ]
    assert sum("--no-build" in c for c in commands) >= 4, commands


@pytest.mark.parametrize(
    ("python", "command"),
    [
        ("3.15", "uv sync --frozen --no-dev --no-build"),  # 3.15 has no MarkupSafe wheel in the lock
        ("3.14", "uv sync --frozen --no-dev"),  # no --no-build
        ("3.14", "echo ok; uv sync --frozen --extra dev"),
        (None, "uv sync --frozen --no-build"),  # the runner's Python, whatever it is
    ],
)
def test_the_guard_catches_a_source_build(tmp_path, python, command):
    setup = {"uses": "actions/setup-python@x", "with": {"python-version": python}} if python else {"run": "true"}
    workflow = tmp_path / "x.yml"
    workflow.write_text(yaml.safe_dump({"jobs": {"j": {"steps": [setup, {"run": command}]}}}))
    assert source_builds([workflow])


@pytest.mark.parametrize(
    ("wheel", "fits"),
    [
        ("markupsafe-3.0.3-cp314-cp314-manylinux2014_x86_64.manylinux_2_17_x86_64.manylinux_2_28_x86_64", True),
        ("idna-3.10-py3-none-any", True),
        ("cryptography-46.0.0-cp311-abi3-manylinux_2_34_x86_64", True),
        ("markupsafe-3.0.3-cp314-cp314-macosx_11_0_arm64", False),  # not the runner's platform
        ("markupsafe-3.0.3-cp314-cp314-win_amd64", False),
        ("markupsafe-3.0.3-cp314-cp314-manylinux_2_17_aarch64", False),
        ("markupsafe-3.0.3-cp314-cp314-musllinux_1_2_x86_64", False),  # musl, the runner is glibc
        ("markupsafe-3.0.3-cp313-cp313-manylinux_2_17_x86_64", False),  # another Python
        ("pkg-1.0-cp314t-abi3-manylinux_2_17_x86_64", False),  # free-threaded tag must not crash it
    ],
)
def test_a_wheel_fits_only_the_runner(wheel, fits):
    assert _wheel_fits(wheel, 14) is fits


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
