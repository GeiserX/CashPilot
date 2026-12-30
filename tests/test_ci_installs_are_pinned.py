"""Every Python package a workflow installs is the one we chose, not the one PyPI serves today.

`pip install uv` runs whatever was published an hour ago, in jobs that read
credentials or write issues. Three forms are allowed:

- `uv sync --frozen`, which checks each file against the hashes in uv.lock;
- `pip install --require-hashes -r <file>`, for uv itself and the docs tools;
- exact versions with `--only-binary=:all:`, in jobs that hold no secret and
  no write permission (the Python comparisons in the Rust workflows).
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
PIP_INSTALL = re.compile(r"\bpip3? install\b([^\n;&|]*)")
EXACT = re.compile(r"[A-Za-z0-9._-]+==[0-9][A-Za-z0-9.]*")

#: The release path still installs uv by name. Take a file out when it is fixed.
NOT_YET = {"build.yml", "release.yml"}


def _hashed(path: Path) -> bool:
    text = "\n".join(
        line for line in path.read_text(encoding="utf-8").splitlines() if not line.lstrip().startswith("#")
    )
    entries = [e for e in re.split(r"(?<!\\)\n", text) if e.strip()]
    return bool(entries) and all("--hash=sha256:" in e for e in entries)


def _pinned(arguments: str, privileged: bool) -> bool:
    words = [w.strip("\"'") for w in arguments.split()]
    if "--require-hashes" in words:
        files = [words[i + 1] for i, w in enumerate(words[:-1]) if w == "-r"]
        # rust.yml runs its steps in rust/, so its path starts with ../
        return bool(files) and all(_hashed(ROOT / f.removeprefix("../")) for f in files)
    packages = [w for w in words if not w.startswith("-")]
    exact = bool(packages) and all(EXACT.fullmatch(p) for p in packages)
    return exact and "--only-binary=:all:" in words and not privileged


def _privileged(workflow: dict, job: dict) -> bool:
    permissions = job.get("permissions", workflow.get("permissions"))
    if not isinstance(permissions, dict) or "write" in permissions.values():
        return True
    return "secrets." in yaml.safe_dump(job)


def installs(workflow: dict) -> list[tuple[str, str, bool]]:
    """(job, arguments, is it pinned) for every pip install in the workflow."""
    found = []
    for name, job in workflow["jobs"].items():
        for step in job.get("steps") or []:
            code = "\n".join(x for x in step.get("run", "").splitlines() if not x.lstrip().startswith("#"))
            for match in PIP_INSTALL.finditer(code):
                found.append((name, match[1].strip(), _pinned(match[1], _privileged(workflow, job))))
    return found


def _all():
    for path in sorted(WORKFLOWS.glob("*.yml")):
        yield path.name, installs(yaml.safe_load(path.read_text(encoding="utf-8")))


def test_every_ci_install_is_pinned():
    found = dict(_all())
    assert sum(map(len, found.values())) >= 10, "the scan no longer sees the installs it checks"
    floating = [(f, job, args) for f, rows in found.items() if f not in NOT_YET for job, args, ok in rows if not ok]
    assert not floating, f"these install whatever PyPI serves that day: {floating}"


def test_the_exceptions_are_still_needed():
    found = dict(_all())
    fixed = [f for f in sorted(NOT_YET) if all(ok for _, _, ok in found[f])]
    assert not fixed, f"take these out of NOT_YET, they are pinned now: {fixed}"


@pytest.mark.parametrize(
    ("command", "permissions", "ok"),
    [
        ("pip install uv", {"contents": "read"}, False),
        ("python -m pip install --upgrade pip uv", {"contents": "read"}, False),
        ("pip install -r .github/requirements-uv.txt", {"contents": "read"}, False),
        ("pip install --require-hashes -r .github/requirements-uv.in", {"contents": "read"}, False),
        ("pip install --require-hashes -r .github/requirements-uv.txt", {"issues": "write"}, True),
        ("pip install --only-binary=:all: PyYAML==6.0.3", {"contents": "read"}, True),
        ("pip install --only-binary=:all: PyYAML==6.0.3 httpx", {"contents": "read"}, False),
        ("pip install PyYAML==6.0.3", {"contents": "read"}, False),
        ("pip install --only-binary=:all: PyYAML==6.0.3", {"issues": "write"}, False),
        ("pip install --only-binary=:all: PyYAML==6.0.3", None, False),
    ],
)
def test_the_check_tells_a_pinned_install_from_a_floating_one(command, permissions, ok):
    job = {"steps": [{"run": command}]} | ({"permissions": permissions} if permissions else {})
    assert [row[2] for row in installs({"jobs": {"j": job}})] == [ok]


@pytest.mark.parametrize("name", [".github/requirements-uv", "docs/requirements-docs"])
def test_each_hash_file_matches_the_version_its_input_names(name):
    wanted = re.findall(r"^([a-z-]+==\S+)$", (ROOT / f"{name}.in").read_text(encoding="utf-8"), re.M)
    locked = re.findall(r"^([a-z-]+==\S+)", (ROOT / f"{name}.txt").read_text(encoding="utf-8"), re.M)
    assert wanted and set(wanted) <= set(locked)
