"""Tests for scripts/check_catalog_image_gate.py and .github/workflows/catalog-image-gate.yml.

All tests are deterministic and offline: git diffs run against temporary git
repos, and registry/Trivy calls are stubbed.
"""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
from pathlib import Path
from unittest.mock import MagicMock, patch

import yaml

ROOT = Path(__file__).resolve().parent.parent
_SCRIPT = ROOT / "scripts" / "check_catalog_image_gate.py"
_spec = importlib.util.spec_from_file_location("check_catalog_image_gate", _SCRIPT)
gate = importlib.util.module_from_spec(_spec)
sys.modules["check_catalog_image_gate"] = gate
_spec.loader.exec_module(gate)

liveness = gate.liveness

OLD_IMG = "example/earner:1.0@sha256:" + "1" * 64
NEW_IMG = "example/earner:1.1@sha256:" + "2" * 64
ARM_OLD = "example/earner:arm64-1.0@sha256:" + "3" * 64
ARM_NEW = "example/earner:arm64-1.1@sha256:" + "4" * 64


def _git(repo: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-C", str(repo), *args],
        check=True,
        capture_output=True,
        text=True,
    )


def _init_repo(tmp_path: Path, files: dict[str, str]) -> Path:
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-b", "main")
    _git(repo, "config", "user.name", "Test")
    _git(repo, "config", "user.email", "test@example.com")
    for rel, content in files.items():
        path = repo / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    _git(repo, "add", ".")
    _git(repo, "commit", "-m", "initial")
    _git(repo, "checkout", "-b", "pr-branch")
    return repo


def _commit_files(repo: Path, files: dict[str, str | None], message: str = "update") -> None:
    for rel, content in files.items():
        path = repo / rel
        if content is None:
            path.unlink()
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-m", message)


def _service_yaml(
    slug: str = "demo",
    image: str = OLD_IMG,
    platforms: list[str] | None = None,
    description: str = "Demo earner",
    image_by_arch: dict[str, str] | None = None,
) -> str:
    docker: dict = {
        "image": image,
        "platforms": platforms if platforms is not None else ["linux/amd64", "linux/arm64"],
    }
    if image_by_arch:
        docker["image_by_arch"] = image_by_arch
    return yaml.safe_dump({"slug": slug, "name": slug.title(), "description": description, "docker": docker})


class TestGitDiffNoOp:
    """PRs that do not change any docker.image must pass cleanly as a no-op."""

    def test_unchanged_services_diff_is_noop_pass(self, tmp_path, capsys):
        repo = _init_repo(tmp_path, {"services/bandwidth/demo.yml": _service_yaml()})
        # Edit description only — docker.image is untouched.
        _commit_files(repo, {"services/bandwidth/demo.yml": _service_yaml(description="Updated copy")})

        with (
            patch.object(liveness, "published_platforms", side_effect=AssertionError("docker should not run")),
            patch.object(gate, "scan_image_critical_cves", side_effect=AssertionError("trivy should not run")),
        ):
            rc = gate.main(["--repo", str(repo), "--base", "main", "--head", "HEAD"])

        assert rc == 0
        assert "No changed docker.image entries" in capsys.readouterr().out

    def test_non_service_files_under_services_are_ignored(self, tmp_path, monkeypatch):
        repo = _init_repo(tmp_path, {"services/_i18n/en.yml": "demo:\n  desc: old\n"})
        _commit_files(repo, {"services/_i18n/en.yml": "demo:\n  desc: new\n"})

        gh_out = tmp_path / "gh_output"
        monkeypatch.setenv("GITHUB_OUTPUT", str(gh_out))
        rc = gate.main(["--repo", str(repo), "--base", "main", "--head", "HEAD", "--list-only"])

        assert rc == 0
        assert gh_out.read_text(encoding="utf-8") == "has_changes=false\n"

    def test_deleted_service_is_ignored(self, tmp_path):
        repo = _init_repo(tmp_path, {"services/bandwidth/demo.yml": _service_yaml()})
        _commit_files(repo, {"services/bandwidth/demo.yml": None})
        assert gate.find_image_changes(repo, "main", "HEAD") == []


class TestGitDiffDetection:
    def test_detects_bumped_docker_image_with_old_and_new_pin(self, tmp_path, monkeypatch):
        repo = _init_repo(tmp_path, {"services/bandwidth/demo.yml": _service_yaml(image=OLD_IMG)})
        _commit_files(repo, {"services/bandwidth/demo.yml": _service_yaml(image=NEW_IMG)})

        changes = gate.find_image_changes(repo, "main", "HEAD")
        assert len(changes) == 1
        ch = changes[0]
        assert ch.slug == "demo"
        assert ch.field == "docker.image"
        assert ch.old_image == OLD_IMG
        assert ch.new_image == NEW_IMG
        assert ch.declared_platforms == ("linux/amd64", "linux/arm64")

        gh_out = tmp_path / "gh_output"
        monkeypatch.setenv("GITHUB_OUTPUT", str(gh_out))
        assert gate.main(["--repo", str(repo), "--base", "main", "--head", "HEAD", "--list-only"]) == 0
        assert gh_out.read_text(encoding="utf-8") == "has_changes=true\n"

    def test_detects_brand_new_service_without_old_pin(self, tmp_path):
        repo = _init_repo(tmp_path, {"README.md": "hello\n"})
        _commit_files(repo, {"services/bandwidth/fresh.yml": _service_yaml(slug="fresh", image=NEW_IMG)})

        changes = gate.find_image_changes(repo, "main", "HEAD")
        assert len(changes) == 1
        assert changes[0].slug == "fresh"
        assert changes[0].old_image is None
        assert changes[0].new_image == NEW_IMG

    def test_detects_changed_image_by_arch_entry(self, tmp_path):
        repo = _init_repo(
            tmp_path,
            {
                "services/bandwidth/traff.yml": _service_yaml(
                    slug="traff",
                    image=OLD_IMG,
                    platforms=["linux/amd64", "linux/arm64"],
                    image_by_arch={"arm64": ARM_OLD},
                )
            },
        )
        _commit_files(
            repo,
            {
                "services/bandwidth/traff.yml": _service_yaml(
                    slug="traff",
                    image=OLD_IMG,
                    platforms=["linux/amd64", "linux/arm64"],
                    image_by_arch={"arm64": ARM_NEW},
                )
            },
        )

        changes = gate.find_image_changes(repo, "main", "HEAD")
        assert len(changes) == 1
        assert changes[0].field == "docker.image_by_arch.arm64"
        assert changes[0].arch_family == "arm64"
        assert changes[0].old_image == ARM_OLD
        assert changes[0].new_image == ARM_NEW


class TestPlatformCheck:
    def _change(
        self,
        *,
        declared: tuple[str, ...] = ("linux/amd64", "linux/arm64"),
        image_by_arch: dict[str, str] | None = None,
    ) -> gate.ImageChange:
        return gate.ImageChange(
            slug="demo",
            path="services/bandwidth/demo.yml",
            field="docker.image",
            old_image=OLD_IMG,
            new_image=NEW_IMG,
            declared_platforms=declared,
            old_declared_platforms=declared,
            image_by_arch=image_by_arch or {},
        )

    def test_missing_declared_platform_fails(self):
        # YAML declares linux/amd64 and linux/arm64, but registry only publishes amd64.
        ch = self._change(declared=("linux/amd64", "linux/arm64"))
        res = gate.evaluate_change(
            ch,
            published_fn=lambda _img: (liveness.OK, {"amd64"}, ""),
            scan_fn=lambda _img, _plat: frozenset(),
        )
        assert not res.platform_check.ok
        assert res.platform_check.missing == ("linux/arm64",)
        assert not res.passed
        assert "linux/arm64" in res.platform_check.detail

    def test_unresolvable_image_fails_closed(self):
        ch = self._change()
        res = gate.evaluate_change(
            ch,
            published_fn=lambda _img: (liveness.DEAD, set(), "manifest not found"),
            scan_fn=lambda _img, _plat: frozenset(),
        )
        assert not res.platform_check.ok
        assert not res.passed
        assert "could not resolve" in res.platform_check.detail

    def test_all_declared_platforms_covered_passes(self):
        # arm/v6 covers declared linux/arm/v7 (directional compatibility).
        ch = self._change(declared=("linux/amd64", "linux/arm64", "linux/arm/v7"))
        res = gate.check_image_platforms(
            ch,
            published_fn=lambda _img: (liveness.OK, {"amd64", "arm64", ("arm", 6)}, ""),
        )
        assert res.ok
        assert res.missing == ()

    def test_image_by_arch_override_covers_declared_family(self):
        ch = self._change(
            declared=("linux/amd64", "linux/arm64"),
            image_by_arch={"arm64": ARM_NEW},
        )

        def fake_published(img: str):
            if img == NEW_IMG:
                return liveness.OK, {"amd64"}, ""
            if img == ARM_NEW:
                return liveness.OK, {"amd64"}, ""  # single-arch ARM tag mislabelled amd64
            return liveness.DEAD, set(), "unexpected"

        res = gate.check_image_platforms(ch, published_fn=fake_published)
        assert res.ok


class TestTrivyCveRegression:
    def _change(self, *, old_image: str | None = OLD_IMG) -> gate.ImageChange:
        return gate.ImageChange(
            slug="demo",
            path="services/bandwidth/demo.yml",
            field="docker.image",
            old_image=old_image,
            new_image=NEW_IMG,
            declared_platforms=("linux/amd64", "linux/arm64"),
            old_declared_platforms=("linux/amd64", "linux/arm64") if old_image else (),
            image_by_arch={},
        )

    def test_preexisting_critical_cve_in_both_old_and_new_passes(self):
        ch = self._change()
        scans = {
            (OLD_IMG, "linux/amd64"): {"CVE-2024-0001"},
            (NEW_IMG, "linux/amd64"): {"CVE-2024-0001"},
            (OLD_IMG, "linux/arm64"): {"CVE-2024-0001", "CVE-2024-0002"},
            (NEW_IMG, "linux/arm64"): {"CVE-2024-0001"},  # one fixed, one unchanged
        }
        res = gate.evaluate_change(
            ch,
            published_fn=lambda _img: (liveness.OK, {"amd64", "arm64"}, ""),
            scan_fn=lambda img, plat: scans[(img, plat)],
        )
        assert res.passed
        assert all(not d.failed for d in res.cve_diffs)
        report = gate.format_report([res])
        assert "**PASSED**" in report
        assert "1 pre-existing unchanged" in report
        assert "1 fixed" in report

    def test_newly_introduced_critical_cve_fails(self):
        ch = self._change()
        scans = {
            (OLD_IMG, "linux/amd64"): {"CVE-2024-0001"},
            (NEW_IMG, "linux/amd64"): {"CVE-2024-0001"},
            (OLD_IMG, "linux/arm64"): {"CVE-2024-0001"},
            (NEW_IMG, "linux/arm64"): {"CVE-2024-0001", "CVE-2026-9999"},
        }
        res = gate.evaluate_change(
            ch,
            published_fn=lambda _img: (liveness.OK, {"amd64", "arm64"}, ""),
            scan_fn=lambda img, plat: scans[(img, plat)],
        )
        assert not res.passed
        arm_diff = next(d for d in res.cve_diffs if d.platform == "linux/arm64")
        assert arm_diff.failed
        assert arm_diff.introduced == frozenset({"CVE-2026-9999"})
        report = gate.format_report([res])
        assert "**FAILED**" in report
        assert "CVE-2026-9999" in report

    def test_brand_new_service_reports_critical_cves_clearly_without_failing(self):
        ch = self._change(old_image=None)
        res = gate.evaluate_change(
            ch,
            published_fn=lambda _img: (liveness.OK, {"amd64", "arm64"}, ""),
            scan_fn=lambda _img, _plat: {"CVE-2025-1111"},
        )
        assert res.passed
        report = gate.format_report([res])
        assert "no previous pin" in report
        assert "CVE-2025-1111" in report

    def test_trivy_scanner_error_fails_closed(self):
        ch = self._change()

        def boom(_img: str, _plat: str | None):
            raise gate.TrivyScanError("registry timeout")

        res = gate.evaluate_change(
            ch,
            published_fn=lambda _img: (liveness.OK, {"amd64", "arm64"}, ""),
            scan_fn=boom,
        )
        assert not res.passed
        assert any(d.error == "registry timeout" for d in res.cve_diffs)

    def test_parse_trivy_critical_cves_extracts_only_critical_ids(self):
        payload = json.dumps(
            {
                "SchemaVersion": 2,
                "Results": [
                    {
                        "Target": "alpine",
                        "Vulnerabilities": [
                            {"VulnerabilityID": "CVE-2026-1000", "Severity": "CRITICAL"},
                            {"VulnerabilityID": "CVE-2026-2000", "Severity": "HIGH"},
                            {"VulnerabilityID": "CVE-2026-1000", "Severity": "CRITICAL"},
                        ],
                    },
                    {"Target": "empty", "Vulnerabilities": None},
                ],
            }
        )
        assert gate.parse_trivy_critical_cves(payload) == frozenset({"CVE-2026-1000"})

    def test_parse_trivy_handles_scratch_image_with_no_results(self):
        assert gate.parse_trivy_critical_cves('{"SchemaVersion": 2}') == frozenset()

    def test_scan_image_critical_cves_uses_remote_and_ignore_unfixed_flags(self):
        fake = MagicMock(
            returncode=0,
            stdout=json.dumps(
                {"Results": [{"Vulnerabilities": [{"VulnerabilityID": "CVE-2026-42", "Severity": "CRITICAL"}]}]}
            ),
            stderr="",
        )
        with patch.object(subprocess, "run", return_value=fake) as mock_run:
            cves = gate.scan_image_critical_cves(NEW_IMG, "linux/arm64")

        assert cves == frozenset({"CVE-2026-42"})
        cmd = mock_run.call_args.args[0]
        assert cmd[:2] == ["trivy", "image"]
        assert "--image-src" in cmd and cmd[cmd.index("--image-src") + 1] == "remote"
        assert "--severity" in cmd and cmd[cmd.index("--severity") + 1] == "CRITICAL"
        assert "--ignore-unfixed" in cmd
        assert "--platform" in cmd and cmd[cmd.index("--platform") + 1] == "linux/arm64"
        assert cmd[-1] == NEW_IMG


class TestEndToEndCli:
    """Exercise main() end-to-end against real git repos with stubbed registry & Trivy."""

    def test_cli_fails_on_newly_introduced_cve_and_passes_on_preexisting(self, tmp_path):
        repo = _init_repo(tmp_path, {"services/bandwidth/demo.yml": _service_yaml(image=OLD_IMG)})
        _commit_files(repo, {"services/bandwidth/demo.yml": _service_yaml(image=NEW_IMG)})

        # Pre-existing CVE only -> exit 0
        with (
            patch.object(liveness, "published_platforms", return_value=(liveness.OK, {"amd64", "arm64"}, "")),
            patch.object(gate, "scan_image_critical_cves", return_value=frozenset({"CVE-2024-0001"})),
        ):
            assert gate.main(["--repo", str(repo), "--base", "main", "--head", "HEAD"]) == 0

        # Newly introduced CVE -> exit 1
        def introduced_scan(img: str, _plat: str | None) -> frozenset[str]:
            return frozenset({"CVE-2024-0001", "CVE-2026-9999"}) if img == NEW_IMG else frozenset({"CVE-2024-0001"})

        with (
            patch.object(liveness, "published_platforms", return_value=(liveness.OK, {"amd64", "arm64"}, "")),
            patch.object(gate, "scan_image_critical_cves", side_effect=introduced_scan),
        ):
            assert gate.main(["--repo", str(repo), "--base", "main", "--head", "HEAD"]) == 1

        # Missing declared platform -> exit 1
        with (
            patch.object(liveness, "published_platforms", return_value=(liveness.OK, {"amd64"}, "")),
            patch.object(gate, "scan_image_critical_cves", side_effect=AssertionError("trivy should not run")),
        ):
            assert gate.main(["--repo", str(repo), "--base", "main", "--head", "HEAD"]) == 1


class TestWorkflowContract:
    def test_workflow_triggers_on_services_and_uses_github_hosted_runner(self):
        wf = yaml.load(
            (ROOT / ".github" / "workflows" / "catalog-image-gate.yml").read_text(encoding="utf-8"),
            Loader=yaml.BaseLoader,
        )
        assert "pull_request" in wf["on"]
        assert "services/**" in wf["on"]["pull_request"]["paths"]
        assert wf["permissions"] == {"contents": "read"}

        job = wf["jobs"]["image-gate"]
        assert job["runs-on"] == "ubuntu-latest"

        runs = [step.get("run", "") for step in job["steps"]]
        assert any(".github/trivy/install.sh" in r for r in runs)
        assert any(".github/trivy/control.sh" in r for r in runs)
        assert any("scripts/check_catalog_image_gate.py" in r for r in runs)
        # Never interpolate github.base_ref directly into bash run scripts.
        assert all("${{ github.base_ref }}" not in r for r in runs)
