"""CashPilot-gn6 / CashPilot-l7t: a release that publishes nothing, silently.

`release.yml` decided what to build from two hand-maintained regexes. Both had
drifted from the Dockerfiles they were meant to mirror:

* The UI regex named 13 of 27 modules, but the UI image does
  ``COPY app/ ./app/`` — the whole directory. A change to any of the other 14
  (payouts, preflight, power, egress, lan_isolation, notify, ...) set
  ``BUILD_UI=false``, which skipped the version step, which left ``new_tag``
  empty, which skipped the tag, the GitHub Release and the whole build job.
  Skipped steps do not fail a run, so the release went GREEN having published
  nothing at all.

* The worker regex omitted ``egress.py`` and ``state_backup.py``, both COPY'd
  into the worker image and imported by ``worker_api`` at runtime. With
  ``build_worker=false`` the pipeline RETAGS the previous image, so the worker
  could be published under a new version tag containing the previous release's
  code — and ``verify-tags`` only runs ``docker manifest inspect``, which a
  retag satisfies.

The fix is to stop restating the Dockerfiles in a regex. These tests assert the
two stay in agreement, so the next module added to either image is covered
without anyone remembering.
"""

from __future__ import annotations

import ast
import os
import re
import shlex
import subprocess
import sys
from pathlib import Path, PurePosixPath

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
RELEASE = ROOT / ".github" / "workflows" / "release.yml"
DOCKERFILE = ROOT / "Dockerfile"
DOCKERFILE_WORKER = ROOT / "Dockerfile.worker"

APP_MODULES = sorted(p.name for p in (ROOT / "app").glob("*.py"))


def worker_copied_modules() -> list[str]:
    """The app modules Dockerfile.worker actually COPYs, as the workflow reads them."""
    text = DOCKERFILE_WORKER.read_text(encoding="utf-8")
    return sorted(set(re.findall(r"^COPY[^#\n]*?app/([a-z_]+\.py)", text, re.M)))


def _copied_app_import_roots(dockerfile: str) -> set[str]:
    roots = set()
    for line in dockerfile.splitlines():
        if not line.startswith("COPY "):
            continue
        operands = shlex.split(line, comments=True)[1:]
        sources, destination = operands[:-1], operands[-1]
        if any(option.startswith("--from=") for option in sources):
            continue  # This check follows copies from the repository into the worker.
        folder = PurePosixPath(destination)
        for operand in sources:
            if operand.startswith("--"):
                continue
            source = ROOT / operand
            if source.is_dir():
                # Docker copies a directory's contents into the destination.
                paths = (
                    folder / path.relative_to(source) for path in (*source.glob("*.py"), *source.glob("*/__init__.py"))
                )
            else:
                copied = folder / source.name if destination.endswith("/") else folder
                paths = (copied,)
            for path in paths:
                if (
                    path.parent == PurePosixPath("app")
                    and path.suffix == ".py"
                    and path.stem.isidentifier()
                    and path.stem != "__init__"
                ):
                    roots.add(path.stem)
                elif path.name == "__init__.py" and path.parent.parent == PurePosixPath("app"):
                    roots.add(path.parent.name)
    return roots


@pytest.mark.parametrize(
    ("instruction", "expected"),
    [
        ("COPY app/i18n/__init__.py app/i18n/*.json ./app/i18n/", {"i18n"}),
        ("COPY app/i18n/ ./app/i18n/", {"i18n"}),
        ("COPY app/i18n/*.json ./app/i18n/", set()),
        ("COPY app/constants.py ./app/i18n/", set()),
        ("COPY app/constants.py ./app/", {"constants"}),
        ("COPY app/constants.py ./app/renamed.py", {"renamed"}),
        ("COPY app/i18n/ ./app/messages/", {"messages"}),
        ("COPY app/i18n/ ./app/", set()),
    ],
)
def test_worker_copy_sources_supply_importable_code(instruction, expected):
    assert _copied_app_import_roots(instruction) == expected


class TestTheUiBuildCoversEveryModule:
    """The UI image copies app/ wholesale, so the trigger must too."""

    def test_the_ui_image_still_copies_the_whole_directory(self):
        """If this ever narrows, the blanket trigger below stops being right."""
        text = DOCKERFILE.read_text(encoding="utf-8")
        assert re.search(r"^COPY[^#\n]*\bapp/ ", text, re.M), "Dockerfile no longer copies app/ wholesale"

    def test_the_trigger_is_not_a_module_allowlist(self):
        text = RELEASE.read_text(encoding="utf-8")
        assert "app/(main|database|catalog|auth|compose_generator" not in text, (
            "the hand-maintained UI module allowlist is back"
        )

    def test_any_app_change_builds_the_ui(self):
        text = RELEASE.read_text(encoding="utf-8")
        assert "|app/)'" in text, "the UI trigger no longer matches all of app/"


class TestTheWorkerBuildMatchesItsDockerfile:
    def test_the_worker_list_is_derived_not_restated(self):
        text = RELEASE.read_text(encoding="utf-8")
        assert "Dockerfile.worker" in text
        assert "WORKER_MODULES=$(grep" in text, "the worker list is not derived from the Dockerfile"

    def test_no_hardcoded_worker_module_regex_remains(self):
        text = RELEASE.read_text(encoding="utf-8")
        assert "app/(worker_api|orchestrator|constants|catalog|fleet_key)" not in text

    @pytest.mark.parametrize("module", ["egress.py", "state_backup.py"])
    def test_the_previously_missed_modules_are_covered(self, module):
        """Both ship in the worker image and were absent from the old regex."""
        assert module in worker_copied_modules()

    def test_every_copied_module_exists(self):
        """A COPY of a deleted file would build a worker that cannot import."""
        for module in worker_copied_modules():
            assert (ROOT / "app" / module).exists(), f"Dockerfile.worker copies a missing {module}"

    def test_worker_api_imports_are_all_copied(self):
        """The real contract: what worker_api imports must be in the image.

        This is what makes a stale or missing module a crash on the user's
        machine rather than a build failure here.
        """
        source = (ROOT / "app" / "worker_api.py").read_text(encoding="utf-8")
        imported = set()
        for node in ast.walk(ast.parse(source)):
            if isinstance(node, ast.Import):
                imported.update(alias.name.split(".")[1] for alias in node.names if alias.name.startswith("app."))
            elif isinstance(node, ast.ImportFrom):
                if (node.level == 0 and node.module == "app") or (node.level == 1 and node.module is None):
                    imported.update(alias.name for alias in node.names)
                elif node.level == 0 and node.module and node.module.startswith("app."):
                    imported.add(node.module.split(".")[1])
                elif node.level == 1 and node.module:
                    imported.add(node.module.split(".")[0])
        copied = _copied_app_import_roots(DOCKERFILE_WORKER.read_text(encoding="utf-8"))
        missing = imported - copied
        assert not missing, f"worker_api imports modules the worker image does not contain: {sorted(missing)}"


class TestNoModuleFallsThroughBothTriggers:
    def test_every_app_module_triggers_at_least_one_build(self):
        """The defect in one line: 14 of 27 modules triggered neither.

        A change to any of them produced a green run that published nothing.
        """
        text = RELEASE.read_text(encoding="utf-8")
        ui_matches_all = "|app/)'" in text
        assert ui_matches_all, "some app modules would still trigger no build at all"

    def test_there_are_modules_to_check(self):
        """Guards against this whole file passing vacuously on an empty glob."""
        assert len(APP_MODULES) > 20, APP_MODULES


class TestTheDocsNameTheRightEncryptionKey:
    """CashPilot-dxi: six places told users the wrong variable protects credentials.

    `CASHPILOT_SECRET_KEY` signs login sessions. `CASHPILOT_ENCRYPTION_KEY` is
    the Fernet key that encrypts stored credentials, persisted at
    `/data/.fernet_key`.

    The advice was not merely wrong, it was harmful: a user who set
    `CASHPILOT_SECRET_KEY` believing their credentials were now portable would
    never back up the key file, and would lose every stored credential the
    first time the volume was recreated. README.md already had the correct
    wording; the other six places contradicted it.
    """

    DOCS = ["docs/fleet.md", "docs/getting-started.md", "docs/index.md", "unraid/cashpilot.xml", "README.md"]

    @pytest.mark.parametrize("rel", DOCS)
    def test_no_doc_claims_the_session_key_encrypts_credentials(self, rel):
        text = (ROOT / rel).read_text(encoding="utf-8")
        for line in text.splitlines():
            if "CASHPILOT_SECRET_KEY" not in line:
                continue
            lowered = line.lower()
            if "encrypt" not in lowered:
                continue
            # A line may mention both, but only to DENY that the session key encrypts.
            assert any(
                marker in lowered
                for marker in ("does not encrypt", "not encrypt", "not `cashpilot_secret_key`", "only signs")
            ), f"{rel}: {line.strip()[:140]}"

    def test_the_real_key_is_documented_where_it_matters(self):
        for rel in ("docs/getting-started.md", "docs/fleet.md", "docs/index.md", "unraid/cashpilot.xml"):
            text = (ROOT / rel).read_text(encoding="utf-8")
            assert "CASHPILOT_ENCRYPTION_KEY" in text, f"{rel} never mentions the key that actually encrypts"

    def test_the_key_file_is_named_so_it_can_be_backed_up(self):
        """Knowing the variable is useless without knowing what to back up."""
        text = (ROOT / "docs" / "getting-started.md").read_text(encoding="utf-8")
        assert "/data/.fernet_key" in text
        assert "back that file up" in text.lower()

    def test_the_unraid_template_exposes_it(self):
        """Unraid users configure entirely through the template."""
        text = (ROOT / "unraid" / "cashpilot.xml").read_text(encoding="utf-8")
        assert 'Target="CASHPILOT_ENCRYPTION_KEY"' in text
        assert text.count('Mask="true"') >= 2, "the encryption key must be masked like the session key"

    @pytest.mark.parametrize("rel", ["docs/index.md", "docs/fleet.md", "docs/getting-started.md"])
    def test_the_env_var_is_not_described_as_an_override(self, rel):
        """From CodeRabbit on this PR, and right.

        The key FILE always wins — app/database.py logs a warning and keeps the
        stored key when CASHPILOT_ENCRYPTION_KEY differs, because switching keys
        would make every existing credential unreadable. Calling the variable an
        "override" is wrong exactly where it matters most: someone restoring a
        backup onto an instance that still has a stale key file would expect
        their value to take effect, and it would be ignored.
        """
        text = (ROOT / rel).read_text(encoding="utf-8")
        for line in text.splitlines():
            if "CASHPILOT_ENCRYPTION_KEY" not in line:
                continue
            assert "overridable" not in line.lower(), f"{rel}: {line.strip()[:120]}"

    def test_at_least_one_doc_states_the_precedence(self):
        """Knowing the variable exists is not enough to restore a backup with it."""
        found = [
            rel
            for rel in ("docs/index.md", "docs/fleet.md", "docs/getting-started.md")
            if "only when that file is absent" in (ROOT / rel).read_text(encoding="utf-8")
        ]
        assert len(found) >= 3, f"precedence stated in only {found}"


class TestOnlyARealDependencyChangeBuilds:
    """CashPilot-#354: a dev-tool bump cut a full release.

    ``uv.lock`` carries the dev group, both images build with
    ``uv sync --frozen --no-dev``, and the trigger matched on the filename. So
    v1.36.4 shipped for a pytest/pytest-asyncio/ruff bump: 78 entries in
    site-packages, not one different from v1.36.3, and three containers
    restarted on the fleet for a version label. Dependency PRs land weekly, so
    this was the most frequent release the project cut.

    The question that decides a release is whether the no-dev resolution moved,
    which is what ``scripts/runtime_deps_changed.py`` answers.
    """

    SCRIPT = ROOT / "scripts" / "runtime_deps_changed.py"

    def _detect_step(self) -> str:
        doc = yaml.safe_load(RELEASE.read_text(encoding="utf-8"))
        for step in doc["jobs"]["release"]["steps"]:
            if step.get("name") == "Detect what changed":
                return step["run"]
        raise AssertionError("release.yml no longer detects what changed")

    def _answer(self, base: str, head: str) -> str:
        result = subprocess.run(
            [sys.executable, str(self.SCRIPT), base, head, "--repo", str(ROOT)],
            capture_output=True,
            text=True,
            timeout=300,
            check=False,
        )
        assert result.returncode == 0, result.stderr
        return result.stdout.strip()

    @pytest.mark.parametrize("manifest", [r"pyproject\.toml", r"uv\.lock"])
    def test_the_manifests_no_longer_trigger_by_name(self, manifest):
        """Naming a manifest may gate the resolution check, never a build.

        Checked as a BLOCK, not a line. The condition that decides whether to
        run the check names both manifests too, so a line-level "does this
        mention uv.lock" flags the fix itself.
        """
        lines = self._detect_step().splitlines()
        offenders = []
        for index, line in enumerate(lines):
            if "grep -qE" not in line or manifest not in line:
                continue
            body = []
            for follower in lines[index + 1 :]:
                if follower.strip() == "fi":
                    break
                body.append(follower)
            if any("BUILD_UI" in b or "BUILD_WORKER" in b for b in body):
                offenders.append(line.strip())
        assert not offenders, (
            f"{manifest} still sets a build flag by filename, so the resolution check cannot matter: {offenders}"
        )

    def test_the_resolution_check_decides_instead(self):
        step = self._detect_step()
        assert "scripts/runtime_deps_changed.py" in step, "nothing asks whether the shipped dependencies changed"
        assert "RUNTIME_CHANGED" in step
        assert 'if [ "$RUNTIME_CHANGED" = true ]; then' in step, "the answer is computed but never acted on"

    def test_uv_is_installed_before_anything_reads_the_answer(self):
        """Without uv the script is fail-safe but useless: everything builds."""
        doc = yaml.safe_load(RELEASE.read_text(encoding="utf-8"))
        names = [s.get("name") or s.get("uses") or "" for s in doc["jobs"]["release"]["steps"]]
        assert "Install uv" in names, f"the release job never installs uv: {names}"
        assert names.index("Install uv") < names.index("Detect what changed"), names

    def _script_module(self):
        """The script is not a package; load it from its path."""
        import importlib.util

        spec = importlib.util.spec_from_file_location("runtime_deps_changed", self.SCRIPT)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_the_detector_uses_the_uv_the_images_build_with(self):
        """A different uv could read the lock differently from the one that
        installs it, and then the check judges a resolution nobody ships.
        Derived from the Dockerfile, so there is no second copy to drift.
        (CodeRabbit, PR #354.)
        """
        import yaml

        doc = yaml.safe_load(RELEASE.read_text(encoding="utf-8"))
        step = next(s for s in doc["jobs"]["release"]["steps"] if s.get("name") == "Install uv")
        assert "astral-sh/uv:" in step["run"], "the release job installs some uv, not the images' uv"
        assert 'pip install "uv==$UV_VERSION"' in step["run"], "the derived version is read but not installed"

    def test_the_dockerfile_still_states_a_uv_version_to_derive(self):
        """The derivation above degrades to a warning, so this is what notices."""
        found = re.findall(r"astral-sh/uv:(\d+\.\d+\.\d+)", (ROOT / "Dockerfile").read_text(encoding="utf-8"))
        assert found, "Dockerfile no longer pins a uv version, so the release job cannot match it"
        worker = re.findall(r"astral-sh/uv:(\d+\.\d+\.\d+)", (ROOT / "Dockerfile.worker").read_text(encoding="utf-8"))
        assert set(found) == set(worker), f"the two images build with different uv versions: {found} vs {worker}"

    def test_a_hash_only_change_is_a_change(self):
        """`uv sync --frozen` consumes the artifacts, not just the versions.

        A lock can gain or change an artifact for a version that already
        exists, and every `name==version` pin still reads the same. Exporting
        without hashes returned "unchanged" for something the build installs
        differently. (CodeRabbit, PR #354.)
        """
        import re as _re
        import shutil
        import tempfile

        module = self._script_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plain, tampered = root / "plain", root / "tampered"
            for target in (plain, tampered):
                target.mkdir()
                for name in module.MANIFESTS:
                    shutil.copy(ROOT / name, target / name)

            before = module._runtime_requirements(plain)
            assert before, "the baseline export produced nothing, so this test proves nothing"

            hashes = _re.findall(r"--hash=sha256:([0-9a-f]{64})", "\n".join(before))
            assert hashes, "the export carries no hashes, so a hash-only change could never be seen"

            lock = (tampered / "uv.lock").read_text(encoding="utf-8")
            flipped = ("0" if hashes[0][0] != "0" else "1") + hashes[0][1:]
            assert hashes[0] in lock
            (tampered / "uv.lock").write_text(lock.replace(hashes[0], flipped), encoding="utf-8")

            after = module._runtime_requirements(tampered)
            assert after is not None, "uv refused the tampered lock, so the comparison never happened"
            assert before != after, "a changed artifact hash reads as no change, so the release would be skipped"

    def test_no_tag_to_compare_against_still_builds(self):
        """The first release, or a checkout without tags, must not skip.

        There is nothing to diff against, so the honest answer is "changed".
        Reaching the script with an empty ref would make it compare HEAD with
        nothing and say "unchanged", which publishes no image at all.
        """
        step = self._detect_step()
        block = step[step.index("RUNTIME_CHANGED=false") :]
        block = block[: block.index("BUILD_UI")]
        assert 'if [ -n "$LAST_TAG" ]; then' in block, (
            "the detector calls the script even with no tag to compare against"
        )
        assert "RUNTIME_CHANGED=true" in block, "the no-tag branch does not force a build"

    def test_a_dev_only_bump_does_not_build(self):
        """v1.36.4 over v1.36.3: pytest, pytest-asyncio and ruff, nothing shipped."""
        assert self._answer("v1.36.3", "v1.36.4") == "false"

    def test_a_runtime_bump_does_build(self):
        """v1.36.3 over v1.36.2: starlette, uvicorn, idna and friends."""
        assert self._answer("v1.36.2", "v1.36.3") == "true"

    def test_a_ref_it_cannot_read_builds(self):
        """Not knowing must never read as "nothing to do"."""
        assert self._answer("v99.99.99", "HEAD") == "true"

    def test_a_missing_uv_builds(self, tmp_path):
        """The one failure that would otherwise silently disable every release."""
        stripped = dict(os.environ, PATH=str(tmp_path))
        result = subprocess.run(
            [sys.executable, str(self.SCRIPT), "v1.36.3", "v1.36.4", "--repo", str(ROOT)],
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
            env=stripped,
        )
        assert result.returncode == 0, result.stderr
        assert result.stdout.strip() == "true", result.stdout
        assert "uv is not on PATH" in result.stderr

    def test_the_tags_it_measures_against_exist(self):
        """Guards the two tests above from passing on a repo with no tags."""
        for tag in ("v1.36.2", "v1.36.3", "v1.36.4"):
            result = subprocess.run(
                ["git", "-C", str(ROOT), "rev-parse", "--verify", f"{tag}^{{commit}}"],
                capture_output=True,
                text=True,
                check=False,
            )
            assert result.returncode == 0, f"{tag} is missing, so the behaviour tests measure nothing"


class TestTheTunnelImageShips:
    """A change to tunnel/cp-tunnel or tunnel/cp-probe (the fail-closed
    firewall and the readiness probe) cut no release: neither the push paths
    nor the detect step named them, so a fix there merged green and no new
    drumsergio/cashpilot-tunnel image was ever published."""

    def _flags(self, changed: str) -> dict[str, str]:
        doc = yaml.safe_load(RELEASE.read_text(encoding="utf-8"))
        step = next(s["run"] for s in doc["jobs"]["release"]["steps"] if s.get("name") == "Detect what changed")
        lines = step.splitlines()
        start = next(i for i, line in enumerate(lines) if "grep -qE '^(Dockerfile|entrypoint" in line)
        end = next(i for i, line in enumerate(lines) if 'echo "Build UI:' in line)
        script = "\n".join(lines[start : end + 1])
        out = ROOT / ".pytest-release-output"
        try:
            subprocess.run(
                ["bash", "-c", script],
                cwd=ROOT,
                env={
                    **os.environ,
                    "CHANGED": changed,
                    "BUILD_UI": "false",
                    "BUILD_WORKER": "false",
                    "RUNTIME_CHANGED": "false",
                    "GITHUB_OUTPUT": str(out),
                },
                check=True,
                capture_output=True,
                timeout=30,
            )
            return dict(line.split("=", 1) for line in out.read_text().split())
        finally:
            out.unlink(missing_ok=True)

    @pytest.mark.parametrize("path", ["tunnel/cp-tunnel", "tunnel/cp-probe", "Dockerfile.tunnel"])
    def test_a_tunnel_change_builds_the_worker(self, path):
        assert self._flags(path)["worker"] == "true"

    @pytest.mark.parametrize(
        "path",
        [
            "rust/Cargo.toml",
            "rust/Cargo.lock",
            "rust/apps/server/src/main.rs",
            "rust/apps/worker/src/main.rs",
            "rust/apps/web/build.sh",
            "rust/apps/socket-proxy/src/main.rs",
            "rust/crates/socket-policy/src/lib.rs",
            "rust/packaging/docker/Dockerfile.worker",
        ],
    )
    def test_rust_changes_reach_both_release_gates(self, path):
        from tests.test_beads_batch_65 import path_filter_matches, release_push_paths

        assert path_filter_matches(release_push_paths(), path)
        assert self._flags(path) == {"ui": "true", "worker": "true"}

    @pytest.mark.parametrize(
        "path", ["rust/PLAN.md", "rust/apps/desktop/src/main.rs", "rust/packaging/desktop/open.sh"]
    )
    def test_desktop_and_planning_changes_alone_do_not_release_images(self, path):
        from tests.test_beads_batch_65 import path_filter_matches, release_push_paths

        assert not path_filter_matches(release_push_paths(), path)
        assert self._flags(path) == {"ui": "false", "worker": "false"}

    def test_an_unrelated_file_builds_nothing(self):
        """The control: the extracted block can answer false."""
        assert self._flags("README.md") == {"ui": "false", "worker": "false"}

    def test_tunnel_files_count_as_something_to_release(self):
        doc = yaml.safe_load(RELEASE.read_text(encoding="utf-8"))
        paths = doc["jobs"]["pending"]["env"]["RELEASE_PATHS"].split()
        assert "tunnel/**" in paths and "Dockerfile.tunnel" in paths


class TestReleasesAreBatched:
    """A release was cut on every merge that touched the app: eight or nine
    version bumps on a busy day. Merges now collect on main and one scheduled
    run a day releases them together; a hand-started run covers an urgent fix."""

    def _doc(self):
        doc = yaml.safe_load(RELEASE.read_text(encoding="utf-8"))
        return doc, (doc[True] if True in doc else doc["on"])

    def test_a_merge_does_not_cut_a_release(self):
        _doc, on = self._doc()
        assert "push" not in on and "pull_request" not in on

    def test_it_runs_once_a_day_and_by_hand(self):
        _doc, on = self._doc()
        (entry,) = on["schedule"]
        minute, hour, day, month, weekday = entry["cron"].split()
        assert minute.isdigit() and hour.isdigit() and (day, month, weekday) == ("*", "*", "*")
        assert "workflow_dispatch" in on

    def test_a_hand_started_run_from_another_branch_releases_nothing(self):
        doc, _on = self._doc()
        assert doc["jobs"]["pending"]["if"] == "github.ref == 'refs/heads/main'"
        # Every later job hangs off pending, so a skipped pending skips them all.
        assert doc["jobs"]["ci"]["needs"] == "pending"
        assert doc["jobs"]["release"]["needs"] == "ci"

    def test_a_day_with_nothing_to_release_stops_before_the_suite(self):
        doc, _on = self._doc()
        ci = doc["jobs"]["ci"]
        assert ci["needs"] == "pending" and "needs.pending.outputs.any == 'true'" in ci["if"]

    def test_the_pending_check_can_say_yes_and_no(self, tmp_path):
        doc, _on = self._doc()
        script = next(s["run"] for s in doc["jobs"]["pending"]["steps"] if s.get("id") == "diff")
        paths = doc["jobs"]["pending"]["env"]["RELEASE_PATHS"]
        git = ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid"]

        def run(*cmd):
            subprocess.run(cmd, cwd=tmp_path, check=True, capture_output=True)

        def answer():
            out = tmp_path / "out"
            out.write_text("")
            subprocess.run(
                ["bash", "-c", script],
                cwd=tmp_path,
                check=True,
                capture_output=True,
                env={
                    **os.environ,
                    "GITHUB_OUTPUT": str(out),
                    "GITHUB_REF": "refs/heads/main",
                    "GITHUB_RUN_ATTEMPT": "1",
                    "RELEASE_PATHS": paths,
                },
            )
            return out.read_text().strip()

        run("git", "init", "-q")
        (tmp_path / "README.md").write_text("a")
        run("git", "add", "README.md")
        run(*git, "commit", "-qm", "one")
        assert answer() == "any=true"  # no release yet
        run(*git, "tag", "-a", "v1.0.0", "-m", "v1.0.0")
        (tmp_path / "README.md").write_text("b")
        run(*git, "commit", "-qam", "docs only")
        assert answer() == "any=false"
        (tmp_path / "app").mkdir()
        (tmp_path / "app" / "x.py").write_text("")
        run("git", "add", "app")
        run(*git, "commit", "-qm", "app change")
        assert answer() == "any=true"
        # A pre-release tag is not the last release: the app change still counts.
        run(*git, "tag", "-a", "v2.0.0-rc.1", "-m", "rc")
        assert answer() == "any=true"
        # A Dockerfile that is not the root one is not what the image is built from.
        run(*git, "tag", "-a", "v1.0.1", "-m", "v1.0.1")
        (tmp_path / "docs").mkdir()
        (tmp_path / "docs" / "Dockerfile").write_text("")
        run("git", "add", "docs")
        run(*git, "commit", "-qm", "an example Dockerfile in the docs")
        assert answer() == "any=false"
        (tmp_path / "Dockerfile").write_text("")
        run("git", "add", "Dockerfile")
        run(*git, "commit", "-qm", "the image")
        assert answer() == "any=true"
