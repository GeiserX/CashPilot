"""A stable release also publishes :MAJOR, and :MAJOR only ever moves forward.

An app store that follows `drumsergio/cashpilot:3` gets every 3.x release and
never a 4.0 with breaking changes. resolve-tags adds the alias; promote.sh
moves it the same way it moves :latest and :MAJOR.MINOR: only to a newer
version than the one it names now, so a late retry of an older release
cannot pull :3 back.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / ".github" / "workflows" / "build.yml"
INDEX = "sha256:" + "a" * 64
REPO = "example/cashpilot"
RELEASE_ENV = {
    "RELEASE_BUILD": "true",
    "GITHUB_REF": "refs/heads/main",
    "GITHUB_REPOSITORY": "GeiserX/CashPilot",
    "GITHUB_WORKFLOW_REF": "GeiserX/CashPilot/.github/workflows/release.yml@refs/heads/main",
}


def _run(tmp_path, script, **env):
    return subprocess.run(
        ["bash", "-e", "-c", script],
        cwd=ROOT,
        env={**os.environ, "PATH": f"{tmp_path}:{os.environ['PATH']}", **env},
        text=True,
        capture_output=True,
        check=False,
    )


def _resolve(tmp_path, version):
    jobs = yaml.load(BUILD.read_text(), Loader=yaml.BaseLoader)["jobs"]
    step = next(s for s in jobs["resolve-tags"]["steps"] if s.get("id") == "tags")
    outputs = tmp_path / "outputs"
    result = _run(tmp_path, step["run"], VERSION=version, GITHUB_OUTPUT=str(outputs), **RELEASE_ENV)
    assert result.returncode == 0, result.stdout + result.stderr
    return outputs.read_text().splitlines()


def test_a_stable_release_publishes_the_major_tag_for_ui_and_worker(tmp_path):
    lines = _resolve(tmp_path, "v3.4.0")
    assert lines == [
        "version=3.4.0",
        "tunnel_tags=drumsergio/cashpilot-tunnel:3.4.0",
        "ui_tags<<EOF",
        "drumsergio/cashpilot:3.4.0",
        "drumsergio/cashpilot:latest",
        "drumsergio/cashpilot:3.4",
        "drumsergio/cashpilot:3",
        "EOF",
        "worker_tags<<EOF",
        "drumsergio/cashpilot-worker:3.4.0",
        "drumsergio/cashpilot-worker:latest",
        "drumsergio/cashpilot-worker:3.4",
        "drumsergio/cashpilot-worker:3",
        "EOF",
        "proxy_tags<<EOF",
        "drumsergio/cashpilot-socket-proxy:3.4.0",
        "drumsergio/cashpilot-socket-proxy:3.4",
        "drumsergio/cashpilot-socket-proxy:3",
        "EOF",
        "browser_tags<<EOF",
        "drumsergio/cashpilot-browser-chrome:3.4.0",
        "drumsergio/cashpilot-browser-chrome:3.4",
        "EOF",
    ]


def test_a_prerelease_never_moves_the_major_tag(tmp_path):
    lines = _resolve(tmp_path, "v4.0.0-rc.1")
    assert "drumsergio/cashpilot:4" not in lines
    assert "drumsergio/cashpilot-worker:4" not in lines


@pytest.mark.parametrize(
    ("current", "moves"),
    [
        (None, True),  # the first release that publishes :3
        ("3.3.0", True),  # an older 3.x: move forward
        ("3.4.1", True),  # this release's own version, at another digest: repair
        ("3.5.0", False),  # a newer 3.x already: a late retry keeps it
    ],
)
def test_promotion_moves_the_major_tag_only_forward(tmp_path, current, moves):
    calls = tmp_path / "calls"
    stale = "sha256:" + "d" * 64
    script = tmp_path / "docker"
    script.write_text(
        """#!/usr/bin/env bash
printf "%s\\n" "$*" >> "$CALLS"
if [[ "$3" == create ]]; then
    touch "$CALLS.created"
    exit 0
fi
case "$4" in
    *:3)
        if [[ -e "$CALLS.created" && "$6" != '{{json .Image}}' ]]; then echo "$PUBLISHED"; exit 0; fi
        if [[ -z "$CURRENT" ]]; then echo "ERROR: docker.io/$4: not found" >&2; exit 1; fi
        case "$6" in
            '{{json .Image}}') printf '{"linux/amd64":{"config":{"Env":["CASHPILOT_VERSION=%s"]}}}\\n' "$CURRENT" ;;
            *) echo "$STALE" ;;
        esac
        ;;
    *)
        if [[ ! -e "$CALLS.created" ]]; then echo "ERROR: docker.io/$4: not found" >&2; exit 1; fi
        echo "$PUBLISHED"
        ;;
esac
"""
    )
    script.chmod(0o755)
    result = _run(
        tmp_path,
        f'.github/trivy/promote.sh "{REPO}" "{INDEX}" "$TAGS" 3.4.1',
        CALLS=str(calls),
        PUBLISHED=INDEX,
        STALE=stale,
        CURRENT=current or "",
        TAGS=f"{REPO}:3.4.1\n{REPO}:3",
    )
    assert result.returncode == 0, result.stdout + result.stderr
    creates = [line for line in calls.read_text().splitlines() if "imagetools create" in line]
    assert creates[0].endswith(f"--tag {REPO}:3.4.1 {REPO}@{INDEX}")
    if moves:
        assert creates[1:] == [f"buildx imagetools create --tag {REPO}:3 {REPO}@{INDEX}"]
    else:
        assert creates[1:] == []
        assert f"Keeping {REPO}:3 at 3.5.0" in result.stderr
