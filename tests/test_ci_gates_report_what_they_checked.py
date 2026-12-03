"""refine-loop segment 1: guards that did not guard what they claimed.

Five independent places where a check looked like it was protecting something
and was not. None of them changes what the application does; all of them change
what the project can conclude from a green run.

1. The nightly collector-live-check collects **zero** tests — no test carries the
   ``live`` marker — masks pytest's exit 5, and is therefore green every morning.
   "Green" meant both "every provider still matches its collector" and "nothing
   was checked at all", and it was always the second. The masking stays (a job
   that fails every night trains people to ignore it); the empty case now says so
   in the step summary.

2. ``verify-tags`` was the only job in build.yml that talked to Docker Hub
   without logging in, and it discarded stderr. An anonymous rate limit — shared
   per egress IP with every other project on GitHub-hosted runners — printed
   ``MISSING`` for images that had published perfectly, and the ``::error::``
   then asserted a partial release that had not happened. Because verify-tags
   failing fails release.yml's ``build``, which ``publish`` needs, the run then
   withheld the git tag and the GitHub Release for a complete release.

3. release.yml's ``ci`` job — the one the release is actually gated on, since
   test.yml gates nothing — ran the suite on Python 3.12 while both images ship
   3.14. ``uv sync --frozen`` resolves markers per interpreter, so the two gates
   really did install different wheels. This is the shape of CashPilot-de1,
   where a different resolution silently covered 65 of 76 routes.

4. build.yml and lint.yml installed ruff unpinned while release.yml used the
   lockfile's. A ruff release that adds a default rule turned the **release** red
   on a commit that changed nothing, in the same run whose ``ci`` job had just
   passed lint on the pinned version. They also disagreed on scope (``app/`` vs
   ``.``).

5. ``.beads/`` was kept out of git only by ``.git/info/exclude``, which is local
   to one clone and is not itself tracked. The backlog holds real wallet
   addresses and this repository is public, so the protection had to travel with
   the repo. Since then only the tracker's scaffolding is committed; bead text
   lives in the Dolt tracker, whose remote is a private repository.
"""

from __future__ import annotations

import re
from pathlib import Path
from urllib.parse import urlparse

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"

SHIPPED_PYTHON = "3.15"
"""The interpreter both Dockerfiles use. Derived below, never assumed."""


def _wf(name):
    return yaml.safe_load((WORKFLOWS / name).read_text(encoding="utf-8"))


def _steps(job):
    return job.get("steps") or []


def _as_list(value):
    """`needs:` is a string for one dependency and a list for several."""
    if value is None:
        return []
    return [value] if isinstance(value, str) else list(value)


class TestTheNightlyLiveCheckAdmitsWhenItCheckedNothing:
    """It may stay green on an empty run; it may not stay silent about it."""

    def _text(self):
        return (WORKFLOWS / "collector-live-check.yml").read_text(encoding="utf-8")

    def test_it_uses_the_same_python_as_the_release_gate(self):
        (live,) = (
            step["with"]["python-version"]
            for step in _steps(_wf("collector-live-check.yml")["jobs"]["live"])
            if step.get("uses", "").startswith("actions/setup-python@")
        )
        (release,) = (
            step["with"]["python-version"]
            for step in _steps(_wf("release.yml")["jobs"]["ci"])
            if step.get("uses", "").startswith("actions/setup-python@")
        )
        assert live == release

    def test_no_test_currently_carries_the_live_marker(self):
        """The premise. If this ever fails, the job started doing real work."""
        # Excludes THIS file, which necessarily names the marker in order to
        # talk about it — the first version of this test matched its own prose
        # and reported live tests that do not exist.
        marked = [
            p
            for p in (ROOT / "tests").rglob("*.py")
            if p != Path(__file__).resolve() and "@pytest.mark.live" in p.read_text(encoding="utf-8")
        ]
        assert not marked, (
            f"live tests now exist ({[p.name for p in marked]}) — the 'nothing was checked' "
            "summary is no longer the normal case and this file should be revisited"
        )

    def test_it_still_masks_the_empty_run(self):
        """Failing every night is what trains people to ignore the alert.

        Behaviour is proven by the executing test below; this only pins that the
        exit status is CAPTURED rather than re-read later, which is the mistake
        that made the summary unreachable.
        """
        text = self._text()
        assert "rc=${PIPESTATUS[0]}" in text
        assert '[ "$rc" = "5" ]' in text

    def test_it_writes_the_empty_case_to_the_step_summary(self):
        text = self._text()
        assert "GITHUB_STEP_SUMMARY" in text, "an empty run is still indistinguishable from a clean one"

    def test_the_summary_says_nothing_was_checked(self):
        """A neutral note would be read as success. It has to be explicit."""
        text = self._text()
        assert "NOT active" in text
        assert "no collector was checked against a real API" in text

    @pytest.mark.parametrize(
        ("pytest_exit", "expect_rc", "expect_summary"),
        [(5, 0, True), (0, 0, False), (1, 1, False)],
        ids=["empty-run-is-masked-and-announced", "clean-run-stays-quiet", "real-failure-still-reddens"],
    )
    def test_the_step_behaves_correctly_when_actually_run(self, pytest_exit, expect_rc, expect_summary):
        """Executes the step's shell against a stubbed pytest, rather than reading it.

        The first version of this class asserted only that one string appeared
        before another in the file. That passed against a step which could never
        emit the summary at all: ``PIPESTATUS`` is overwritten by every
        subsequent command, including the ``[ ... ]`` test that was on the right
        of the ``||``, so the later read always saw that test's own status
        instead of pytest's. A string test cannot see a bug like that; only
        running it can.
        """
        import os
        import subprocess
        import tempfile

        script = next(
            step["run"]
            for job in _wf("collector-live-check.yml")["jobs"].values()
            for step in _steps(job)
            if "pytest" in str(step.get("run", ""))
        )
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / "uv"
            stub.write_text(f"#!/bin/sh\nexit {pytest_exit}\n")
            stub.chmod(0o755)
            summary = Path(tmp) / "summary.md"
            summary.write_text("")
            env = {**os.environ, "PATH": f"{tmp}:{os.environ['PATH']}", "GITHUB_STEP_SUMMARY": str(summary)}
            result = subprocess.run(["bash", "-e", "-c", script], cwd=tmp, env=env, capture_output=True, text=True)
            # Read INSIDE the context manager: the directory is gone after it.
            written = summary.read_text()

        assert result.returncode == expect_rc, (
            f"pytest exiting {pytest_exit} should leave the step at rc={expect_rc}; got {result.returncode}"
        )
        assert ("NOT active" in written) is expect_summary

    def test_a_real_failure_can_still_reach_the_issue_filing_step(self):
        """Masking everything would turn a masking bug into a silencing bug."""
        doc = _wf("collector-live-check.yml")
        live_name, live_job = next(
            (name, job)
            for name, job in doc["jobs"].items()
            if any("pytest" in str(s.get("run", "")) for s in _steps(job))
        )
        reactors = [
            name
            for name, job in doc["jobs"].items()
            if live_name in _as_list(job.get("needs")) and str(job.get("if", "")).strip() == "failure()"
        ]
        assert reactors or any(str(s.get("if", "")).strip() == "failure()" for s in _steps(live_job)), (
            "nothing reacts to a genuine live-test failure any more"
        )

    def test_the_reaction_does_not_share_a_failure_domain_with_what_it_reports(self):
        """The reason this workflow was silent for six nights.

        The alarm was an ``if: failure()`` STEP inside the live job. A step
        cannot run when the job never starts, and this job did not start: its
        ``actions/github-script`` pin named a commit that does not exist, so
        GitHub failed it during "Set up job" every night while filing nothing.

        A reporter must therefore be a separate job -- reached through
        ``needs``, which fires however the watched job died -- and must not
        reintroduce the same dependency, so it may not resolve any action
        beyond the checkout its own steps need.
        """
        doc = _wf("collector-live-check.yml")
        live_name = next(
            name for name, job in doc["jobs"].items() if any("pytest" in str(s.get("run", "")) for s in _steps(job))
        )
        reporters = [
            job
            for job in doc["jobs"].values()
            if live_name in _as_list(job.get("needs")) and str(job.get("if", "")).strip() == "failure()"
        ]
        assert reporters, "the failure reaction must be its own job, or a setup failure silences it"
        for job in reporters:
            for step in _steps(job):
                # Not "only checkout" -- NONE. The reporter shells out to the
                # preinstalled gh CLI and reads no repository file, so every
                # action it resolved would be one more way for the alarm to die
                # at setup, which is the whole bug.
                assert not step.get("uses"), (
                    f"the reporter resolves {step.get('uses')!r}; it needs no action at all, and "
                    f"an unresolvable one there would silence the alarm exactly as the original bug did"
                )


def test_codecov_uploads_the_report_generated_by_pytest():
    (step,) = (
        step
        for step in _steps(_wf("test.yml")["jobs"]["test"])
        if step.get("uses", "").startswith("codecov/codecov-action@")
    )
    assert step["with"]["files"] == "./coverage.xml"
    assert "file" not in step["with"]
    assert step["with"]["disable_search"] is True


class TestTheTagVerifierCanTellApartMissingAndUnreachable:
    def _job(self):
        return _wf("build.yml")["jobs"]["verify-tags"]

    def _promote(self):
        return (ROOT / ".github" / "trivy" / "promote.sh").read_text(encoding="utf-8")

    def test_it_authenticates_to_the_registry(self):
        """It was the only Docker Hub caller here that did not."""
        assert any("docker/login-action" in str(s.get("uses", "")) for s in _steps(self._job())), (
            "anonymous manifest inspects share a per-IP rate limit and fail this gate for images that published fine"
        )

    def test_it_pins_the_same_action_version_as_its_siblings(self):
        """A second pin for one action is drift, and a guessed SHA is worse."""
        doc = _wf("build.yml")
        pins = {
            str(s.get("uses"))
            for job in doc["jobs"].values()
            for s in _steps(job)
            if "docker/login-action" in str(s.get("uses", ""))
        }
        assert len(pins) == 1, f"docker/login-action is pinned to more than one version: {sorted(pins)}"

    @pytest.mark.parametrize("registry_response", ["ERROR: manifest unknown", "ERROR: registry connection timed out"])
    def test_it_keeps_the_registry_response(self, tmp_path, registry_response):
        import os
        import subprocess

        docker = tmp_path / "docker"
        docker.write_text(
            """#!/bin/bash
if [[ "$3" == create ]]; then
    touch "$WRITTEN"
elif [[ -e "$WRITTEN" ]]; then
    echo "$REGISTRY_RESPONSE" >&2
    exit 1
else
    echo "ERROR: docker.io/$4: not found" >&2
    exit 1
fi
""",
            encoding="utf-8",
        )
        docker.chmod(0o755)
        repo = "drumsergio/cashpilot"
        result = subprocess.run(
            ["bash", ".github/trivy/promote.sh", repo, "sha256:" + "a" * 64, f"{repo}:1.2.3", "1.2.3"],
            cwd=ROOT,
            env={
                **os.environ,
                "PATH": f"{tmp_path}:{os.environ['PATH']}",
                "REGISTRY_RESPONSE": registry_response,
                "WRITTEN": str(tmp_path / "written"),
            },
            text=True,
            capture_output=True,
            check=False,
        )
        assert result.returncode != 0
        assert f"Could not read back {repo}:1.2.3: {registry_response}" in result.stderr

    def test_it_no_longer_discards_stderr(self):
        assert 'inspect "$tag" >/dev/null 2>&1' not in self._promote(), (
            "the registry's actual answer is thrown away again"
        )

    def test_it_prints_that_response_on_failure(self):
        """Captured but unprinted would be exactly as useless."""
        assert "Could not read back $tag: $got" in self._promote()

    def test_the_error_no_longer_asserts_a_single_cause(self):
        assert "::error::A release tag is missing." not in self._promote(), (
            "it states a partial release as fact when an auth or rate-limit failure looks identical"
        )


class TestTheReleaseGateRunsWhatShips:
    def _dockerfile_python(self, name):
        line = next(
            line for line in (ROOT / name).read_text(encoding="utf-8").splitlines() if line.startswith("FROM python:")
        )
        return line.split("FROM python:")[1].split("-")[0]

    @pytest.mark.parametrize("dockerfile", ["Dockerfile", "Dockerfile.worker"])
    def test_the_images_ship_the_python_this_file_pins(self, dockerfile):
        """Derives the expectation instead of hardcoding it twice."""
        assert self._dockerfile_python(dockerfile) == SHIPPED_PYTHON

    def _python_versions(self, workflow, job):
        return {
            str(s["with"]["python-version"])
            for s in _steps(_wf(workflow)["jobs"][job])
            if isinstance(s.get("with"), dict) and "python-version" in s["with"]
        }

    def test_the_release_gate_uses_it(self):
        """release.yml's `ci` is what gates the release; test.yml gates nothing."""
        assert self._python_versions("release.yml", "ci") == {SHIPPED_PYTHON}

    def test_the_standalone_suite_uses_it_too(self):
        assert self._python_versions("test.yml", "test") == {SHIPPED_PYTHON}

    def test_the_release_job_really_does_depend_on_that_gate(self):
        """If `release` stopped needing `ci`, none of the above would matter."""
        assert "ci" in _wf("release.yml")["jobs"]["release"]["needs"]


class TestEveryLintGateReachesTheSameVerdict:
    """Three gates, one commit — they must not be able to disagree."""

    LINT_JOBS = [("build.yml", "lint"), ("lint.yml", "ruff")]

    @pytest.mark.parametrize(("workflow", "job"), LINT_JOBS)
    def test_it_does_not_install_a_floating_ruff(self, workflow, job):
        for step in _steps(_wf(workflow)["jobs"][job]):
            run = str(step.get("run", "")).strip()
            # Matched as a PATTERN: `run != "pip install ruff"` was satisfied by
            # `pip install ruff -U`, `pip install ruff --quiet`, or any two-line
            # run block.
            assert not re.search(r"pip install\b[^\n]*\bruff\b", run), (
                f"{workflow}:{job} lints with whatever ruff released today: {run}"
            )

    @pytest.mark.parametrize(("workflow", "job"), LINT_JOBS)
    def test_it_resolves_ruff_from_the_lockfile(self, workflow, job):
        runs = " ".join(str(s.get("run", "")) for s in _steps(_wf(workflow)["jobs"][job]))
        assert "uv sync --frozen" in runs
        assert "uv run ruff check ." in runs, f"{workflow}:{job} does not lint the whole tree with the pinned ruff"

    @pytest.mark.parametrize(("workflow", "job"), LINT_JOBS)
    def test_every_ruff_invocation_goes_through_uv(self, workflow, job):
        """`uv sync` puts ruff in .venv, NOT on PATH.

        Deleting `pip install ruff` while leaving a bare `ruff format --check .`
        does not fall back to a pinned ruff -- it exits 127. The earlier version
        of this class asserted only the *check* command and was blind to a format
        step that could no longer run at all.
        """
        for step in _steps(_wf(workflow)["jobs"][job]):
            run = str(step.get("run", "")).strip()
            if not run or "ruff" not in run:
                continue
            assert run.startswith("uv run ruff"), f"{workflow}:{job} invokes ruff outside the synced environment: {run}"

    def test_the_lint_job_still_gates_the_builds(self):
        """The point of pinning it is that it can fail a release."""
        doc = _wf("build.yml")
        for job in ("build-ui", "build-worker"):
            assert "lint" in doc["jobs"][job]["needs"]

    def test_the_build_lint_checks_formatting_too(self):
        runs = " ".join(str(s.get("run", "")) for s in _steps(_wf("build.yml")["jobs"]["lint"]))
        assert "ruff format --check ." in runs


class TestTheBacklogCannotBeCommitted:
    """It holds real wallet addresses and this repository is public."""

    # The only .beads paths git may carry: the tracker's scaffolding, no data.
    SCAFFOLDING = {".beads/.gitignore", ".beads/README.md", ".beads/config.yaml", ".beads/metadata.json"}
    DATA_RULES = (".beads/*.jsonl", ".beads/embeddeddolt/", ".beads/dolt/", ".beads/backup/", ".beads/*.db")

    def test_the_committed_gitignore_excludes_the_data(self):
        """.git/info/exclude is local to one clone and is not tracked."""
        entries = {
            line.strip() for line in (ROOT / ".gitignore").read_text(encoding="utf-8").splitlines() if line.strip()
        }
        missing = [rule for rule in self.DATA_RULES if rule not in entries]
        assert not missing, f"root .gitignore no longer ignores {missing}"

    @pytest.mark.parametrize(
        "path",
        [
            ".beads/issues.jsonl",
            ".beads/interactions.jsonl",
            ".beads/backup/issues.jsonl",
            ".beads/embeddeddolt/CashPilot/.dolt/manifest",
        ],
    )
    def test_git_agrees_that_the_data_is_ignored_by_a_tracked_file(self, path):
        """Proves the rule is effective, not merely present."""
        import subprocess

        if not (ROOT / ".git").exists():
            pytest.skip("not a git checkout (sdist/export); the .gitignore assertion above still holds")
        # Checks paths INSIDE the directories: a directory-only pattern can only
        # match a path git knows is a directory, and on a fresh CI checkout the
        # tracker has never been initialised, so the directory does not exist.
        result = subprocess.run(
            ["git", "check-ignore", "-v", path],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        assert result.returncode == 0, f"{path} is not ignored at all"
        source = result.stdout.split(":", 1)[0]
        assert source in (".gitignore", ".beads/.gitignore"), (
            f"still relying on a non-portable exclude: {result.stdout.strip()}"
        )

    def test_the_reason_is_recorded_next_to_the_rule(self):
        """Without it, a later 'fix' restores the usual commit-the-export convention."""
        # Anchored on the RULE line, not the first occurrence of the string:
        # the explanation itself mentions .beads/, so `text.index` landed inside
        # the comment it was meant to be reading.
        lines = (ROOT / ".gitignore").read_text(encoding="utf-8").splitlines()
        rule = next(i for i, line in enumerate(lines) if line.strip() == self.DATA_RULES[0])
        preceding = "\n".join(lines[max(0, rule - 12) : rule])
        assert "PUBLIC" in preceding and "wallet addresses" in preceding

    def test_only_scaffolding_is_tracked(self):
        """The rules only prevent new adds; this catches data already in the index."""
        import subprocess

        tracked = subprocess.run(
            ["git", "ls-files", ".beads"], cwd=ROOT, capture_output=True, text=True, check=False
        ).stdout.split()
        data = [p for p in tracked if p not in self.SCAFFOLDING and not p.startswith(".beads/hooks/")]
        assert not data, f"wallet addresses may be committed to a public repo: {data}"

    def test_the_tracker_never_syncs_to_this_public_repo(self):
        """A Dolt push to GitHub would publish every bead as refs/dolt/data."""
        config = ROOT / ".beads" / "config.yaml"
        if not config.exists():
            pytest.skip("no tracker scaffolding in this tree")
        remotes = [
            line.split(":", 1)[1].strip().strip('"')
            for line in config.read_text(encoding="utf-8").splitlines()
            if line.startswith("sync.remote:")
        ]
        assert remotes, "sync.remote is not set, so the tracker remote is not pinned"
        assert all(urlparse(r).hostname == "beads-tracker" for r in remotes), (
            f"tracker remote is not the private tracker alias: {remotes}"
        )
