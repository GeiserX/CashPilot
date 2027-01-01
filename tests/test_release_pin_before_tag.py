"""A release tag's own install files pin its own series (G20).

Every tag from v3.0.0 to v3.6.0 shipped a docker-compose.yml pinned to the
PREVIOUS series, because the pins moved on main only after the tag. A user who
took the compose file from a tag (cashpilot.club/download linked
blob/v3.6.0/docker-compose.yml) installed 3.5.

The publish job now makes a pin commit on the build commit and tags that, and
pushes the tag before attempting to update main. These tests run the real step
scripts and the real release_pins.py against throwaway repositories.
"""

from __future__ import annotations

import hashlib
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

from tests.test_release_assets import FAKE_GH, _calls, _git, _jobs, _publishes, _run, _ship, _step

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / ".github/scripts/release_pins.py"
COMPOSE = ("docker-compose.yml", "docker-compose.worker.yml")
UNRAID = ("unraid/cashpilot.xml", "unraid/cashpilot-worker.xml", "unraid/cashpilot-socket-proxy.xml")
VM = "scripts/cashpilot-vm"
CHART = "charts/cashpilot/Chart.yaml"
PIN = re.compile(r"drumsergio/cashpilot(?:-worker|-socket-proxy)?:([0-9]+\.[0-9]+)")


@pytest.fixture
def rel(tmp_path):
    """The same throwaway runner as test_release_assets.py's ``release`` fixture."""
    remote = tmp_path / "remote"
    (remote / "assets").mkdir(parents=True)
    (remote / "draft").touch()
    cli = tmp_path / "gh"
    cli.write_text(FAKE_GH)
    cli.chmod(0o755)
    (tmp_path / ".github").symlink_to(ROOT / ".github", target_is_directory=True)
    return tmp_path, remote


def _names(job):
    return [s.get("name") or s.get("uses") or "" for s in _jobs()[job]["steps"]]


def _old_series_repo(path: Path, series: str = "1.0") -> str:
    """A repository holding the real install files, pinned to an old series."""
    _git(path, "init", "-q", "-b", "main")
    for name in (*COMPOSE, *UNRAID, VM):
        (path / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / name, path / name)
    for name in COMPOSE:
        text = (path / name).read_text(encoding="utf-8")
        (path / name).write_text(PIN.sub(lambda m: m[0].rsplit(":", 1)[0] + ":" + series, text), encoding="utf-8")
    digest = hashlib.sha256((path / "docker-compose.worker.yml").read_bytes()).hexdigest()
    vm = (path / VM).read_text(encoding="utf-8")
    (path / VM).write_text(
        re.sub(r"^readonly COMPOSE_SHA256=\w+$", f"readonly COMPOSE_SHA256={digest}", vm, flags=re.M), encoding="utf-8"
    )
    _git(path, "add", "-A")
    _git(path, "commit", "-qm", "build commit")
    return _git(path, "rev-parse", "HEAD")


def _pin(path: Path, tag: str) -> dict[str, str]:
    proc = subprocess.run(
        [sys.executable, str(SCRIPT), "tag-commit", tag], cwd=path, capture_output=True, text=True, check=True
    )
    return dict(line.split("=", 1) for line in proc.stdout.splitlines() if "=" in line and "::" not in line)


def _show(path: Path, commit: str, name: str) -> str:
    return _git(path, "show", f"{commit}:{name}")


def _series(text: str) -> set[str]:
    return set(PIN.findall(text))


class TestTheOrder:
    def test_the_pins_are_committed_before_the_tag(self):
        names = _names("publish")
        assert names.index("Pin the install files in the tagged commit") < names.index("Create and push tag")

    def test_the_tag_step_reads_the_pin_commits(self):
        env = _step("publish", name="Create and push tag")["env"]
        assert env["BUILD"] == "${{ steps.pins.outputs.build }}"
        assert env["MAIN"] == "${{ steps.pins.outputs.main }}"

    def test_the_tag_is_pushed_before_main(self):
        run = _step("publish", name="Create and push tag")["run"]
        assert "--atomic" not in run
        push = 'git push "git@github.com:${GITHUB_REPOSITORY}.git"'
        assert run.index(f'{push} "refs/tags/$TAG"') < run.index(f'{push} "$main:refs/heads/main"')

    def test_the_old_post_tag_bump_still_backs_it_up(self):
        """When the main push is refused, the pins still reach main after the tag."""
        names = _names("publish")
        assert names.index("Create and push tag") < names.index("Bump the example compose pins to this series")

    def test_every_release_image_builds_from_the_pin_commit_before_docker_build(self, tmp_path):
        """W1 (N1): build.yml must pin the install files BEFORE building each release image,
        so the UI image's baked scripts/cashpilot-vm equals the tag's copy byte for byte."""
        import yaml

        build_doc = yaml.safe_load((ROOT / ".github/workflows/build.yml").read_text(encoding="utf-8"))
        jobs = build_doc["jobs"]
        for job_name in ("build-ui", "build-worker", "build-tunnel", "build-socket-proxy"):
            steps = jobs[job_name]["steps"]
            checkout_idx = next(
                i for i, s in enumerate(steps) if str(s.get("uses", "")).startswith("actions/checkout@")
            )
            docker_idx = next(
                i for i, s in enumerate(steps) if str(s.get("uses", "")).startswith("docker/build-push-action@")
            )
            pin_steps = [(i, s) for i, s in enumerate(steps) if "release_pins.py tag-commit" in str(s.get("run", ""))]
            assert pin_steps, f"{job_name} does not run release_pins.py tag-commit before building"
            pin_idx, pin_step = pin_steps[0]
            assert checkout_idx < pin_idx < docker_idx, f"{job_name} pin step out of order"
            assert pin_step.get("if") == "inputs.release_build", f"{job_name} pin step must be gated on release_build"

        # Simulate build-ui and publish starting from the same build commit: both must
        # land on the exact same pin commit SHA, and the UI image's baked scripts/cashpilot-vm
        # must equal the tag's copy byte for byte (restored invariant from N1).
        ui_repo = tmp_path / "ui"
        pub_repo = tmp_path / "pub"
        ui_repo.mkdir()
        pub_repo.mkdir()
        build_ui_base = _old_series_repo(ui_repo)
        shutil.copytree(ui_repo, pub_repo, dirs_exist_ok=True)
        assert _git(pub_repo, "rev-parse", "HEAD") == build_ui_base

        ui_out = _pin(ui_repo, "v7.3.0")
        pub_out = _pin(pub_repo, "v7.3.0")
        assert ui_out["tag"] == pub_out["tag"] != build_ui_base
        baked_vm = (ui_repo / VM).read_bytes()
        tag_vm = subprocess.run(
            ["git", "cat-file", "blob", f"{pub_out['tag']}:{VM}"],
            cwd=pub_repo,
            capture_output=True,
            check=True,
        ).stdout
        assert baked_vm == tag_vm, "UI image's baked scripts/cashpilot-vm differs from the tag's copy"
        tag_worker = subprocess.run(
            ["git", "cat-file", "blob", f"{pub_out['tag']}:docker-compose.worker.yml"],
            cwd=pub_repo,
            capture_output=True,
            check=True,
        ).stdout
        assert f"readonly COMPOSE_SHA256={hashlib.sha256(tag_worker).hexdigest()}".encode() in baked_vm


class TestThePinCommits:
    def test_the_tag_commit_pins_compose_worker_vm_and_unraid(self, tmp_path):
        build = _old_series_repo(tmp_path)
        out = _pin(tmp_path, "v7.3.0")
        assert out["build"] == build
        tag, main = out["tag"], out["main"]
        assert _git(tmp_path, "rev-parse", f"{tag}^") == build
        assert main == tag
        assert _git(tmp_path, "rev-parse", "HEAD") == tag
        for name in ("docker-compose.yml", "docker-compose.worker.yml"):
            assert _series(_show(tmp_path, tag, name)) == {"7.3"}, name
        for name in UNRAID:
            assert "7.3.0" in _show(tmp_path, tag, name), name
        # The tag commit pins docker-compose.worker.yml and its COMPOSE_SHA256
        # together so neither cashpilot-vm nor the update link selects an old series.
        worker = _show(tmp_path, tag, "docker-compose.worker.yml")
        assert "drumsergio/cashpilot-socket-proxy:7.3" in worker
        assert "drumsergio/cashpilot-worker:7.3" in worker
        raw = subprocess.run(
            ["git", "cat-file", "blob", f"{tag}:docker-compose.worker.yml"],
            cwd=tmp_path,
            capture_output=True,
            check=True,
        ).stdout
        digest = hashlib.sha256(raw).hexdigest()
        assert f"readonly COMPOSE_SHA256={digest}" in _show(tmp_path, tag, VM)
        assert _git(tmp_path, "log", "-1", "--format=%s", tag) == "chore(release): pin the install files to v7.3.0"

    def test_recovery_images_verifies_socket_proxy(self):
        run = _step("publish", id="recovery-images")["run"]
        assert "cashpilot-socket-proxy" in run

    def test_a_rerun_makes_the_same_commits(self, tmp_path):
        """Otherwise a re-run finds its own tag 'moved' and fails."""
        build = _old_series_repo(tmp_path)
        first = _pin(tmp_path, "v7.3.0")
        _git(tmp_path, "checkout", "-q", "--detach", build)
        assert _pin(tmp_path, "v7.3.0") == first

    def test_a_patch_release_before_helm_only_moves_unraid(self, tmp_path):
        build = _old_series_repo(tmp_path, series="7.3")
        out = _pin(tmp_path, "v7.3.4")
        assert out["tag"] == out["main"] != build
        changed = _git(tmp_path, "diff", "--name-only", build, out["tag"]).split()
        assert sorted(changed) == sorted(UNRAID)

    def test_chart_matches_the_tag_desktop_and_the_retry_on_main(self, tmp_path):
        _old_series_repo(tmp_path, series="7.3")
        chart = tmp_path / CHART
        chart.parent.mkdir(parents=True)
        shutil.copyfile(ROOT / CHART, chart)
        _git(tmp_path, "add", CHART)
        _git(tmp_path, "commit", "-qm", "add the chart")
        original = chart.read_bytes()
        out = _pin(tmp_path, "v7.3.4")
        tagged = _show(tmp_path, out["tag"], CHART)
        metadata = yaml.safe_load(tagged)
        assert metadata["version"] == metadata["appVersion"] == "7.3.4"
        assert _git(tmp_path, "status", "--porcelain") == ""
        for args in (("bump", "v7.3.4", *COMPOSE), ("chart", "v7.3.4")):
            chart.write_bytes(original)
            subprocess.run([sys.executable, SCRIPT, *args], cwd=tmp_path, check=True)
            assert chart.read_text().strip() == tagged
        assert _pin(tmp_path, "v7.3.4")["tag"] == out["tag"]

    @pytest.mark.parametrize("bad", ["version: 1.0.0\n", "version: 1.0.0\nappVersion: 1.0.0\nappVersion: 1.0.1\n"])
    def test_invalid_chart_never_gets_half_a_version_update(self, tmp_path, bad):
        chart = tmp_path / CHART
        chart.parent.mkdir(parents=True)
        chart.write_text(bad)
        result = subprocess.run([sys.executable, SCRIPT, "chart", "v7.3.4"], cwd=tmp_path, capture_output=True)
        assert result.returncode == 1 and b"expected one appVersion" in result.stdout
        assert chart.read_text() == bad

    def test_a_failed_pin_aborts_the_release_and_restores_the_checkout(self, tmp_path):
        build = _old_series_repo(tmp_path)
        vm = tmp_path / VM
        vm.write_text(re.sub(r"^readonly COMPOSE_SHA256=\w+$\n", "", vm.read_text(), flags=re.M))
        _git(tmp_path, "commit", "-qam", "a script without its pin")
        build = _git(tmp_path, "rev-parse", "HEAD")
        with pytest.raises(subprocess.CalledProcessError, match="tag-commit"):
            _pin(tmp_path, "v7.3.0")
        assert _git(tmp_path, "rev-parse", "HEAD") == build
        assert _git(tmp_path, "status", "--porcelain") == ""

    def test_it_moves_pins_as_the_post_tag_step_does(self, tmp_path):
        """Two implementations of one rule: they must agree on the same input."""
        gnu = subprocess.run(["sed", "--version"], capture_output=True).returncode == 0
        if not gnu or shutil.which("sha256sum") is None:
            pytest.skip("the step needs GNU sed and sha256sum, as on the release runner")
        _old_series_repo(tmp_path)
        step = tmp_path / "step"
        shutil.copytree(tmp_path, step, ignore=shutil.ignore_patterns(".git", "step"))
        run = _step("publish", name="Bump the example compose pins to this series")["run"]
        run = run.replace("git add ", "true ")
        subprocess.run(
            ["bash", "-euo", "pipefail", "-c", run],
            cwd=step,
            env={"TAG": "v7.3.0", "PATH": "/usr/bin:/bin"},
            check=True,
        )
        subprocess.run([sys.executable, str(SCRIPT), "bump", "v7.3.0", *COMPOSE], cwd=tmp_path, check=True)
        for name in (*COMPOSE, VM):
            assert (tmp_path / name).read_text() == (step / name).read_text(), name


class TestTheTagStep:
    def _origin(self, tmp_path, moved=False):
        origin = tmp_path / "origin.git"
        _git(tmp_path, "init", "--bare", "-q", "-b", "main", str(origin))
        _git(tmp_path, "remote", "add", "origin", str(origin))
        # The step pushes to git@github.com; send that to the local bare repo.
        _git(tmp_path, "config", "url." + str(origin) + ".insteadOf", "git@github.com:example/project.git")
        _git(tmp_path, "push", "-q", "origin", "HEAD:refs/heads/main")
        if moved:
            other = tmp_path / "other"
            _git(tmp_path, "clone", "-q", str(origin), str(other))
            _git(other, "commit", "-qm", "merged while the images built", "--allow-empty")
            _git(other, "push", "-q", "origin", "HEAD:main")
        return origin

    def _tag_step(self, rel, out, deploy_key="test-key", tag="v7.3.0"):
        tmp_path, _ = rel
        curl = tmp_path / "curl"
        curl.write_text('#!/bin/bash\necho \'{"ssh_keys": ["ssh-ed25519 AAAA"]}\'\n')
        curl.chmod(0o755)
        return _run(
            rel,
            _step("publish", name="Create and push tag")["run"],
            TAG=tag,
            DEPLOY_KEY=deploy_key,
            BUILD=out["build"],
            MAIN=out["main"],
            RUNNER_TEMP=str(tmp_path),
            GH_TOKEN="test-token",
        )

    def test_main_and_the_tag_get_the_same_pins(self, rel):
        tmp_path, _ = rel
        _old_series_repo(tmp_path)
        origin = self._origin(tmp_path)
        out = _pin(tmp_path, "v7.3.0")
        proc = self._tag_step(rel, out)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert _git(origin, "rev-parse", "refs/tags/v7.3.0^{commit}") == out["tag"] != out["build"]
        assert _git(origin, "rev-parse", "refs/heads/main") == out["main"]
        assert _series(_git(origin, "show", "v7.3.0:docker-compose.yml")) == {"7.3"}

    def test_when_main_refuses_the_push_the_tag_stays_pinned(self, rel):
        tmp_path, _ = rel
        _old_series_repo(tmp_path)
        origin = self._origin(tmp_path, moved=True)
        moved_main = _git(origin, "rev-parse", "refs/heads/main")
        out = _pin(tmp_path, "v7.3.0")
        proc = self._tag_step(rel, out)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert "::warning::" in proc.stdout
        assert _git(origin, "rev-parse", "refs/tags/v7.3.0^{commit}") == out["tag"] != out["build"]
        assert _git(origin, "rev-parse", "refs/heads/main") == moved_main

    def test_without_the_deploy_key_the_tag_stays_pinned(self, rel):
        tmp_path, _ = rel
        _old_series_repo(tmp_path)
        origin = self._origin(tmp_path)
        before = _git(origin, "rev-parse", "refs/heads/main")
        out = _pin(tmp_path, "v7.3.0")
        proc = self._tag_step(rel, out, deploy_key="")
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert _git(origin, "rev-parse", "refs/tags/v7.3.0^{commit}") == out["tag"] != out["build"]
        assert _git(origin, "rev-parse", "refs/heads/main") == before

    @staticmethod
    def _tagged(tmp_path):
        lines = (tmp_path / "output").read_text().splitlines()
        return [line.split("=", 1)[1] for line in lines if line.startswith("commit=")][-1]

    def test_the_release_ships_when_the_tag_is_on_the_pin_commit(self, rel):
        """ship checks the tag at the pin commit, while the attestation names the build."""
        tmp_path, remote = rel
        _old_series_repo(tmp_path)
        self._origin(tmp_path)
        out = _pin(tmp_path, "v99.1.0")
        proc = self._tag_step(rel, out, tag="v99.1.0")
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert self._tagged(tmp_path) == out["tag"] != out["build"]
        # The old check compared the remote tag with GITHUB_SHA, the build.
        stale = _ship(rel, build=out["build"], tag_commit=out["build"])
        assert stale.returncode != 0
        assert "Could not verify remote tag v99.1.0" in stale.stdout + stale.stderr
        proc = _ship(rel, build=out["build"], tag_commit=self._tagged(tmp_path))
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert any(_publishes(call) for call in _calls(remote))

    def test_the_release_ships_the_pinned_tag_after_a_refused_main_push(self, rel):
        tmp_path, remote = rel
        _old_series_repo(tmp_path)
        self._origin(tmp_path, moved=True)
        out = _pin(tmp_path, "v99.1.0")
        proc = self._tag_step(rel, out, tag="v99.1.0")
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert self._tagged(tmp_path) == out["tag"] != out["build"]
        proc = _ship(rel, build=out["build"], tag_commit=self._tagged(tmp_path))
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert any(_publishes(call) for call in _calls(remote))

    def test_a_rerun_rejects_an_unpinned_tag_without_moving_it(self, rel):
        tmp_path, _ = rel
        build = _old_series_repo(tmp_path)
        origin = self._origin(tmp_path)
        _git(tmp_path, "tag", "v7.3.0")
        _git(tmp_path, "push", "origin", "refs/tags/v7.3.0")
        out = _pin(tmp_path, "v7.3.0")
        proc = self._tag_step(rel, out)
        assert proc.returncode != 0
        assert f"expected {out['tag']}" in proc.stdout
        assert _git(origin, "rev-parse", "refs/tags/v7.3.0^{commit}") == build
        assert _git(origin, "rev-parse", "refs/heads/main") == build

    def test_a_rerun_accepts_its_own_tag(self, rel):
        tmp_path, _ = rel
        build = _old_series_repo(tmp_path)
        self._origin(tmp_path)
        out = _pin(tmp_path, "v7.3.0")
        assert self._tag_step(rel, out).returncode == 0
        _git(tmp_path, "tag", "-d", "v7.3.0")
        _git(tmp_path, "checkout", "-q", "--detach", build)
        again = _pin(tmp_path, "v7.3.0")
        proc = self._tag_step(rel, again)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert "already on the remote" in proc.stdout


def test_a_full_rerun_finds_the_tag_on_the_pin_commit(rel):
    """pending resumes publication when the tag sits one pin commit above the checkout."""
    tmp_path, remote = rel
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "commit", "-qm", "previous release", "--allow-empty")
    _git(tmp_path, "tag", "v99.0.0")
    (tmp_path / "Dockerfile").touch()
    _git(tmp_path, "add", "Dockerfile")
    _git(tmp_path, "commit", "-qm", "release change")
    build = _git(tmp_path, "rev-parse", "HEAD")
    _git(tmp_path, "commit", "-qm", "chore(release): pin the install files to v99.1.0", "--allow-empty")
    _git(tmp_path, "tag", "-am", "Release v99.1.0", "v99.1.0")
    _git(tmp_path, "checkout", "-q", "--detach", build)
    proc = _run(
        rel,
        _step("pending", id="diff")["run"],
        GITHUB_EVENT_NAME="schedule",
        GITHUB_RUN_ATTEMPT="2",
        RELEASE_PATHS=_jobs()["pending"]["env"]["RELEASE_PATHS"],
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert dict(line.split("=", 1) for line in (tmp_path / "output").read_text().splitlines()) == {
        "any": "true",
        "resume_tag": "v99.1.0",
    }
