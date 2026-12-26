"""Guards on the release and docs-deploy workflows.

* On 2026-11-11 an Auto Release run pushed cashpilot:2.3.0 and :latest and was
  cancelled before its publish job pushed the v2.3.0 git tag. The next run read
  v2.2.9 as the last tag, computed v2.3.0 again and overwrote the images from
  another commit. The version step must skip a version whose images exist, and
  the workflow must queue its runs (per ref) so two never bump at once.
* Only the "pending" job filtered pre-release tags. With a v3.0.0-rc.1 tag the
  version step would read "0-rc" as the patch number. Every lookup of the last
  release tag must skip pre-release tags.
* A single "status: 500" from GitHub Pages failed the docs deploy, nothing
  re-ran it, and the public site stayed stale. The deploy must retry.
"""

from __future__ import annotations

import re
import subprocess
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
RELEASE = ROOT / ".github" / "workflows" / "release.yml"
DOCS = ROOT / ".github" / "workflows" / "docs.yml"

# The lines in release.yml that read the last release tag into a variable.
_TAG_LOOKUP = re.compile(r"^\s*(?:LAST_TAG|LATEST)=\$\(git tag -l .*\)\s*$", re.M)


def _load(path: Path) -> dict:
    return yaml.safe_load(path.read_text(encoding="utf-8"))


class TestReleaseRunsNeverOverlap:
    def test_the_workflow_queues_its_runs(self):
        concurrency = _load(RELEASE).get("concurrency")
        assert isinstance(concurrency, dict), "release.yml has no workflow-level concurrency"
        # Per ref, with GitHub's case-insensitive group names.
        assert "github.ref" in str(concurrency.get("group")), concurrency
        # A cancelled run can leave images pushed with no tag; never cancel.
        assert concurrency.get("cancel-in-progress") is False, concurrency


def _version_step() -> str:
    steps = _load(RELEASE)["jobs"]["release"]["steps"]
    (step,) = [s for s in steps if s.get("id") == "version"]
    return step["run"]


class TestAPublishedVersionIsNeverReused:
    """Run the real "Get latest version tag" step against a repo whose last
    tag is v2.2.9 plus a feat commit, with a fake registry."""

    def _run(self, tmp_path: Path, published: tuple[str, ...], other: str = "404") -> subprocess.CompletedProcess:
        repo = tmp_path / "repo"
        repo.mkdir()

        def git(*args: str) -> None:
            subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)

        ident = ("-c", "user.name=t", "-c", "user.email=t@t")
        git("init", "-q")
        git(*ident, "commit", "-q", "--allow-empty", "-m", "fix: a")
        git("tag", "v2.2.9")
        git(*ident, "commit", "-q", "--allow-empty", "-m", "feat: b")

        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        # Keep a regression to the older Hub API lookup off the network, too.
        curl = bin_dir / "curl"
        cases = " ".join(f"*/{tag.replace(':', '/tags/')}) printf 200 ;;" for tag in published)
        curl.write_text(f'#!/bin/sh\nfor a; do url="$a"; done\ncase "$url" in {cases} *) printf {other} ;; esac\n')
        curl.chmod(0o755)
        docker = bin_dir / "docker"
        digest = "sha256:" + "a" * 64
        cases = " ".join(f"drumsergio/{tag}) echo {digest} ;;" for tag in published)
        missing = "ERROR: docker.io/$4: not found" if other == "404" else f"ERROR: registry answered {other}"
        docker.write_text(f'#!/bin/sh\ncase "$4" in {cases} *) echo "{missing}" >&2; exit 1 ;; esac\n')
        docker.chmod(0o755)

        self.out = tmp_path / "out"
        return subprocess.run(
            ["bash", "-eo", "pipefail", "-c", _version_step()],
            cwd=ROOT,
            env={"PATH": f"{bin_dir}:/usr/bin:/bin", "GIT_DIR": str(repo / ".git"), "GITHUB_OUTPUT": str(self.out)},
            capture_output=True,
            text=True,
        )

    def _new_tag(self, result: subprocess.CompletedProcess) -> str:
        assert result.returncode == 0, result.stdout + result.stderr
        lines = dict(line.split("=", 1) for line in self.out.read_text().splitlines() if "=" in line)
        return lines["new_tag"]

    def test_published_versions_are_skipped(self, tmp_path):
        assert self._new_tag(self._run(tmp_path, ("cashpilot:2.3.0", "cashpilot:2.3.1"))) == "v2.3.2"

    def test_worker_and_tunnel_each_reserve_a_version_without_a_ui_tag(self, tmp_path):
        assert self._new_tag(self._run(tmp_path, ("cashpilot-worker:2.3.0", "cashpilot-tunnel:2.3.1"))) == "v2.3.2"

    def test_a_free_version_is_taken_as_computed(self, tmp_path):
        assert self._new_tag(self._run(tmp_path, ())) == "v2.3.0"

    def test_every_attempt_checks_the_registry(self):
        # A re-run can reach the release job for the first time (its "ci" job
        # failed on attempt 1), so no attempt may skip the check.
        assert "run_attempt" not in _version_step()

    def test_an_unclear_registry_answer_fails_the_step(self, tmp_path):
        result = self._run(tmp_path, (), other="429")
        assert result.returncode != 0
        assert "registry answered 429" in result.stderr
        assert "new_tag=" not in self.out.read_text()

    def test_allocation_checks_the_free_patch_after_twenty_occupied_versions(self, tmp_path):
        published = tuple(f"cashpilot:2.3.{n}" for n in range(20))
        assert self._new_tag(self._run(tmp_path, published)) == "v2.3.20"


class TestTheLastReleaseTagSkipsPreReleases:
    def _repo(self, tmp_path: Path) -> Path:
        def git(*args: str) -> None:
            subprocess.run(["git", "-C", str(tmp_path), *args], check=True, capture_output=True)

        git("init", "-q")
        git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "c")
        for tag in ("v2.2.9", "v2.3.0", "v3.0.0-rc.1"):
            git("tag", tag)
        return tmp_path

    def test_every_lookup_returns_the_last_release(self, tmp_path):
        lookups = _TAG_LOOKUP.findall(RELEASE.read_text(encoding="utf-8"))
        assert len(lookups) == 3, lookups  # pending, Detect what changed, Get latest version tag
        repo = self._repo(tmp_path)
        for line in lookups:
            var = line.strip().split("=", 1)[0]
            out = subprocess.run(
                ["bash", "-c", f'{line.strip()}\necho "${var}"'],
                cwd=repo,
                capture_output=True,
                text=True,
                check=True,
            ).stdout.strip()
            assert out == "v2.3.0", f"{line.strip()!r} returned {out!r}"


class TestThePagesDeployRetries:
    def test_a_failed_deploy_gets_two_more_tries(self):
        steps = _load(DOCS)["jobs"]["deploy"]["steps"]
        deploys = [s for s in steps if str(s.get("uses", "")).startswith("actions/deploy-pages@")]
        assert len(deploys) == 3, deploys
        # The first two may fail; the last one fails the job.
        assert [s.get("continue-on-error", False) for s in deploys] == [True, True, False]
        assert deploys[1]["if"] == f"steps.{deploys[0]['id']}.outcome == 'failure'"
        assert deploys[2]["if"] == f"steps.{deploys[1]['id']}.outcome == 'failure'"


class TestTheSiteRedeploysDaily:
    def test_docs_runs_on_a_schedule(self):
        # Repairs a failed deploy, and a release whose pin push did not land.
        # PyYAML reads the bare `on:` key as True.
        triggers = _load(DOCS).get(True) or _load(DOCS).get("on")
        assert triggers.get("schedule"), triggers


def test_no_job_is_tied_to_the_repository_name():
    """After a rename, a job that compares the name is skipped, and a skipped job is green."""
    by_name, by_id = [], []
    for path in sorted((ROOT / ".github" / "workflows").glob("*.yml")):
        text = path.read_text(encoding="utf-8")
        if re.search(r"""github\.repository\s*[!=]=\s*['"]|['"]\s*[!=]=\s*github\.repository\b(?!_)""", text):
            by_name.append(path.name)
        # The parsed field, because a commented-out `if:` still matches as text.
        for name, job in yaml.safe_load(text)["jobs"].items():
            if job.get("if") == "github.repository_id == '1191597368'":
                by_id.append((path.name, name))
    assert by_name == []
    assert by_id == [("release-install-files.yml", "check"), ("unraid-template-mirror.yml", "mirror")]
