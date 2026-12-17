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

import pytest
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
            patch.object(liveness, "published_manifests", side_effect=AssertionError("docker should not run")),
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
    ) -> gate.ImageChange:
        return gate.ImageChange(
            slug="demo",
            path="services/bandwidth/demo.yml",
            field="docker.image",
            old_image=OLD_IMG,
            new_image=NEW_IMG,
            declared_platforms=declared,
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


class TestTrivyCveRegression:
    def _change(self, *, old_image: str | None = OLD_IMG) -> gate.ImageChange:
        return gate.ImageChange(
            slug="demo",
            path="services/bandwidth/demo.yml",
            field="docker.image",
            old_image=old_image,
            new_image=NEW_IMG,
            declared_platforms=("linux/amd64", "linux/arm64"),
        )

    def test_preexisting_critical_cve_in_both_old_and_new_passes(self):
        ch = self._change()
        scans = {
            (_pin(OLD_IMG), "linux/amd64"): {"CVE-2024-0001"},
            (_pin(NEW_IMG), "linux/amd64"): {"CVE-2024-0001"},
            (_pin(OLD_IMG), "linux/arm64"): {"CVE-2024-0001", "CVE-2024-0002"},
            (_pin(NEW_IMG), "linux/arm64"): {"CVE-2024-0001"},  # one fixed, one unchanged
        }
        res = gate.evaluate_change(
            ch,
            published_fn=_published,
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
            (_pin(OLD_IMG), "linux/amd64"): {"CVE-2024-0001"},
            (_pin(NEW_IMG), "linux/amd64"): {"CVE-2024-0001"},
            (_pin(OLD_IMG), "linux/arm64"): {"CVE-2024-0001"},
            (_pin(NEW_IMG), "linux/arm64"): {"CVE-2024-0001", "CVE-2026-9999"},
        }
        res = gate.evaluate_change(
            ch,
            published_fn=_published,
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
            published_fn=_published,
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
            published_fn=_published,
            scan_fn=boom,
        )
        assert not res.passed
        assert any(d.error and "registry timeout" in d.error for d in res.cve_diffs)

    def test_parse_trivy_critical_cves_extracts_only_critical_ids(self):
        payload = json.dumps(
            {
                "SchemaVersion": 2,
                "Results": [
                    {
                        "Target": "alpine",
                        "Vulnerabilities": [
                            {"PkgName": "libdemo", "VulnerabilityID": "CVE-2026-1000", "Severity": "CRITICAL"},
                            {"PkgName": "libdemo", "VulnerabilityID": "CVE-2026-2000", "Severity": "HIGH"},
                            {"PkgName": "libdemo", "VulnerabilityID": "CVE-2026-1000", "Severity": "CRITICAL"},
                        ],
                    },
                    {"Target": "empty", "Vulnerabilities": []},
                ],
            }
        )
        assert gate.parse_trivy_critical_cves(payload) == frozenset({"CVE-2026-1000 (libdemo)"})

    def test_parse_trivy_handles_scratch_image_with_no_results(self):
        assert gate.parse_trivy_critical_cves('{"SchemaVersion": 2}') == frozenset()

    def test_scan_image_critical_cves_uses_remote_and_ignore_unfixed_flags(self):
        fake = MagicMock(
            returncode=0,
            stdout=json.dumps(
                {
                    "SchemaVersion": 2,
                    "Results": [
                        {
                            "Target": "demo",
                            "Vulnerabilities": [
                                {"PkgName": "libdemo", "VulnerabilityID": "CVE-2026-42", "Severity": "CRITICAL"}
                            ],
                        }
                    ],
                }
            ),
            stderr="",
        )
        with patch.object(subprocess, "run", return_value=fake) as mock_run:
            cves = gate.scan_image_critical_cves(NEW_IMG, "linux/arm64")

        assert cves == frozenset({"CVE-2026-42 (libdemo)"})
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
            patch.object(liveness, "published_manifests", side_effect=_published),
            patch.object(gate, "scan_image_critical_cves", return_value=frozenset({"CVE-2024-0001"})),
        ):
            assert gate.main(["--repo", str(repo), "--base", "main", "--head", "HEAD"]) == 0

        # Newly introduced CVE -> exit 1
        def introduced_scan(img: str, _plat: str | None) -> frozenset[str]:
            return (
                frozenset({"CVE-2024-0001", "CVE-2026-9999"}) if img == _pin(NEW_IMG) else frozenset({"CVE-2024-0001"})
            )

        with (
            patch.object(liveness, "published_manifests", side_effect=_published),
            patch.object(gate, "scan_image_critical_cves", side_effect=introduced_scan),
        ):
            assert gate.main(["--repo", str(repo), "--base", "main", "--head", "HEAD"]) == 1

        # Missing declared platform -> exit 1
        with (
            patch.object(liveness, "published_manifests", return_value=(liveness.OK, {"amd64"}, "")),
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


def _changes(old, new):
    return gate.extract_image_changes(
        yaml.safe_load(_service_yaml(**old)), yaml.safe_load(_service_yaml(**new)), "demo.yml"
    )


def _pin(ref):
    return ref.split("@")[0].rsplit(":", 1)[0] + "@" + ref.split("@")[1]


def _published(image):
    digest = image.split("@")[-1]
    return liveness.OK, {"amd64": digest, "arm64": digest}, ""


def test_moved_tag_cannot_veto_valid_pinned_manifest_or_scan():
    ref = "localhost:5000/" + NEW_IMG
    (change,) = _changes({}, {"image": ref})
    seen = []

    def inspect(image):
        if image not in {_pin(ref), _pin(OLD_IMG)}:
            return liveness.DEAD, set(), "tag has moved"
        return _published(image)

    result = gate.evaluate_change(change, published_fn=inspect, scan_fn=lambda img, plat: seen.append(img) or set())
    assert result.passed
    assert set(seen) == {_pin(ref), _pin(OLD_IMG)}


def test_platform_only_loss_and_disguised_arm_regression_both_fail():
    for image in (OLD_IMG, NEW_IMG):
        changes = _changes({}, {"image": image, "platforms": ["linux/amd64"]})
        assert changes
        results = [
            gate.evaluate_change(ch, published_fn=lambda _: (liveness.OK, {"amd64"}, ""), skip_trivy=True)
            for ch in changes
        ]
        assert any(not r.passed and "linux/arm64" in r.platform_check.missing for r in results)


def test_deleting_override_checks_base_on_arm_and_retains_baseline():
    (change,) = _changes({"image_by_arch": {"arm64": ARM_OLD}}, {})
    assert (change.old_image, change.new_image) == (ARM_OLD, OLD_IMG)
    assert not gate.evaluate_change(change, published_fn=lambda _: (liveness.OK, {"amd64"}, ""), skip_trivy=True).passed


def test_first_arm_override_compares_previous_base_on_arm():
    (change,) = _changes({}, {"image_by_arch": {"arm64": ARM_NEW}})
    assert change.old_image == OLD_IMG
    seen = []

    def scan(img, plat):
        seen.append((img, plat))
        return {"CVE-NEW"} if img == _pin(ARM_NEW) else set()

    result = gate.evaluate_change(change, published_fn=_published, scan_fn=scan)
    assert not result.passed and result.cve_diffs[0].introduced == {"CVE-NEW"}
    assert seen == [(_pin(ARM_NEW), "linux/arm64"), (_pin(OLD_IMG), "linux/arm64")]


def test_arm_override_with_wrong_arch_fails():
    (change,) = _changes({"image_by_arch": {"arm64": ARM_OLD}}, {"image_by_arch": {"arm64": ARM_NEW}})
    assert not gate.evaluate_change(change, published_fn=lambda _: (liveness.OK, {"amd64"}, ""), skip_trivy=True).passed


def test_alias_and_baseline_429_block_without_masking_other_regression(monkeypatch):
    import time

    monkeypatch.setattr(time, "sleep", lambda _: None)
    (change,) = _changes({}, {"image": NEW_IMG, "platforms": ["linux/amd64", "linux/arm64/v8"]})

    def scan(img, plat):
        if img in (OLD_IMG, _pin(OLD_IMG)):
            if "arm64" in plat:
                raise gate.TrivyScanError("429")
            return set()
        return {"CVE-NEW"}

    result = gate.evaluate_change(change, published_fn=_published, scan_fn=scan)
    assert any(d.error and "429" in d.error and d.failed for d in result.cve_diffs)
    assert any(d.introduced == {"CVE-NEW"} for d in result.cve_diffs)
    assert "inconclusive" in gate.format_report([result]).lower()


def test_desktop_overlay_only_gets_previous_desktop_baseline(tmp_path):
    path = "services/_desktop/image-pins.yml"

    def overlay(pin):
        return yaml.safe_dump({"pins": {"demo": {"image": pin}}})

    repo = _init_repo(
        tmp_path, {"services/demo.yaml": _service_yaml(image="example/earner:1.0"), path: overlay(OLD_IMG)}
    )
    new = NEW_IMG.replace(":1.1@", ":1.0@")
    _commit_files(repo, {path: overlay(new)})
    (change,) = gate.find_image_changes(repo, "main", "HEAD")
    assert (change.old_image, change.new_image) == (OLD_IMG, new)


@pytest.mark.parametrize(
    "raw",
    [
        "",
        "{}",
        '{"Results":"bad"}',
        '{"SchemaVersion":2,"Results":[null]}',
        '{"SchemaVersion":2,"Results":[{"Target":"os","Vulnerabilities":{}}]}',
    ],
)
def test_invalid_reports_fail_closed(raw):
    with pytest.raises(gate.TrivyScanError):
        gate.parse_trivy_critical_cves(raw)


def test_same_id_in_additional_package_is_a_regression():
    def report(*packages):
        vulns = [{"VulnerabilityID": "CVE-1", "Severity": "CRITICAL", "PkgName": pkg} for pkg in packages]
        return gate.parse_trivy_critical_cves(
            json.dumps({"SchemaVersion": 2, "Results": [{"Target": "os", "Vulnerabilities": vulns}]})
        )

    assert report("a", "b") - report("a") == {"CVE-1 (b)"}


def test_scans_resolved_children_on_actual_platform_and_caches_retries(monkeypatch):
    monkeypatch.setattr(gate.time, "sleep", lambda _: None)
    digest = "sha256:" + "9" * 64
    inspect = MagicMock(side_effect=[(liveness.UNREACHABLE, {}, "timeout"), (liveness.OK, {("arm", 6): digest}, "")])
    scan = MagicMock(side_effect=[gate.TrivyScanError("429"), set()])
    checks = gate.Checks(inspect, scan)
    (change,) = _changes({"image": ""}, {"platforms": ["linux/arm/v7"]})
    for _ in range(2):
        assert gate.evaluate_change(change, checks=checks).passed
    assert inspect.call_count == scan.call_count == 2
    scan.assert_called_with("example/earner@" + digest, "linux/arm/v6")


def test_same_digest_retag_skips_work_but_new_platform_is_verified():
    assert not _changes({}, {"image": _pin(OLD_IMG)})
    (change,) = _changes({"platforms": ["linux/amd64"]}, {"image": _pin(OLD_IMG)})
    assert change.declared_platforms == ("linux/arm64",)
    assert not gate.evaluate_change(change, published_fn=lambda _: (liveness.OK, {"amd64"}, ""), skip_trivy=True).passed


def test_git_read_failure_cannot_be_used_as_new_service(tmp_path):
    repo = _init_repo(tmp_path, {"services/demo.yml": _service_yaml()})
    _commit_files(repo, {"services/demo.yml": _service_yaml(image=NEW_IMG)})
    with patch.object(gate, "_snapshot", side_effect=subprocess.CalledProcessError(1, "git")):
        assert gate.main(["--repo", str(repo), "--base", "main"]) == 1


@pytest.mark.parametrize(
    ("arch_family", "declared_platform", "old_ref", "new_ref"),
    [
        (
            "arm64",
            "linux/arm64",
            "traffmonetizer/cli_v2:arm64v8@sha256:" + "a" * 64,
            "traffmonetizer/cli_v2:arm64v8@sha256:" + "b" * 64,
        ),
        (
            "arm",
            "linux/arm/v7",
            "traffmonetizer/cli_v2:arm32v7@sha256:" + "c" * 64,
            "traffmonetizer/cli_v2:arm32v7@sha256:" + "d" * 64,
        ),
    ],
)
def test_traffmonetizer_mislabeled_arm_overrides_pass_coverage_and_cve_scan(
    arch_family, declared_platform, old_ref, new_ref
):
    old_svc = yaml.safe_load(
        _service_yaml(
            slug="traffmonetizer",
            image="traffmonetizer/cli_v2@sha256:" + "0" * 64,
            platforms=["linux/amd64", declared_platform],
            image_by_arch={arch_family: old_ref},
        )
    )
    new_svc = yaml.safe_load(
        _service_yaml(
            slug="traffmonetizer",
            image="traffmonetizer/cli_v2@sha256:" + "0" * 64,
            platforms=["linux/amd64", declared_platform],
            image_by_arch={arch_family: new_ref},
        )
    )
    (change,) = gate.extract_image_changes(old_svc, new_svc, "services/bandwidth/traffmonetizer.yml")
    assert change.slug == "traffmonetizer"
    assert change.arch_family == arch_family
    assert change.declared_platforms == (declared_platform,)

    def amd64_only(image):
        return liveness.OK, {"amd64": image.split("@")[-1]}, ""

    seen = []

    def scan_unchanged(img, plat):
        seen.append((img, plat))
        return {"CVE-2024-0001 (libssl)"}

    passed = gate.evaluate_change(change, published_fn=amd64_only, scan_fn=scan_unchanged)
    assert passed.platform_check.ok
    assert passed.passed
    assert seen == [(_pin(new_ref), "linux/amd64"), (_pin(old_ref), "linux/amd64")]

    def scan_regression(img, _plat):
        return (
            {"CVE-2024-0001 (libssl)", "CVE-2026-9999 (libssl)"} if img == _pin(new_ref) else {"CVE-2024-0001 (libssl)"}
        )

    regressed = gate.evaluate_change(change, published_fn=amd64_only, scan_fn=scan_regression)
    assert regressed.platform_check.ok
    assert not regressed.passed
    assert regressed.cve_diffs[0].introduced == frozenset({"CVE-2026-9999 (libssl)"})


def test_traffmonetizer_non_override_and_other_services_keep_strict_platform_validation():
    old_tm = yaml.safe_load(
        _service_yaml(
            slug="traffmonetizer",
            image=OLD_IMG,
            platforms=["linux/amd64", "linux/arm64"],
        )
    )
    new_tm = yaml.safe_load(
        _service_yaml(
            slug="traffmonetizer",
            image=NEW_IMG,
            platforms=["linux/amd64", "linux/arm64"],
        )
    )
    (tm_base_change,) = gate.extract_image_changes(old_tm, new_tm, "services/bandwidth/traffmonetizer.yml")
    assert tm_base_change.arch_family is None
    tm_res = gate.evaluate_change(
        tm_base_change,
        published_fn=lambda img: (liveness.OK, {"amd64": img.split("@")[-1]}, ""),
        skip_trivy=True,
    )
    assert not tm_res.platform_check.ok
    assert tm_res.platform_check.missing == ("linux/arm64",)

    other_old = yaml.safe_load(
        _service_yaml(
            slug="other",
            image=OLD_IMG,
            platforms=["linux/amd64", "linux/arm/v7"],
            image_by_arch={"arm": ARM_OLD},
        )
    )
    other_new = yaml.safe_load(
        _service_yaml(
            slug="other",
            image=OLD_IMG,
            platforms=["linux/amd64", "linux/arm/v7"],
            image_by_arch={"arm": ARM_NEW},
        )
    )
    (other_change,) = gate.extract_image_changes(other_old, other_new, "services/bandwidth/other.yml")
    other_res = gate.evaluate_change(
        other_change,
        published_fn=lambda img: (liveness.OK, {"amd64": img.split("@")[-1]}, ""),
        skip_trivy=True,
    )
    assert not other_res.platform_check.ok
    assert other_res.platform_check.missing == ("linux/arm/v7",)


def test_duplicate_platform_index_scans_every_distinct_child_digest():
    old_digest = "sha256:" + "1" * 64
    first_arm64_digest = "sha256:" + "a" * 64
    second_arm64_digest = "sha256:" + "b" * 64
    duplicate_index = json.dumps(
        [
            {"Descriptor": {"digest": first_arm64_digest, "platform": {"os": "linux", "architecture": "arm64"}}},
            {
                "Descriptor": {
                    "digest": second_arm64_digest,
                    "platform": {"os": "linux", "architecture": "arm64", "variant": "v8"},
                }
            },
        ]
    )
    baseline_index = json.dumps(
        [{"Descriptor": {"digest": old_digest, "platform": {"os": "linux", "architecture": "arm64"}}}]
    )

    def fake_docker(cmd, **_kw):
        ref = cmd[-1]
        stdout = duplicate_index if ref == _pin(NEW_IMG) else baseline_index
        return MagicMock(returncode=0, stdout=stdout, stderr="")

    scanned = []

    def fake_scan(img, plat):
        scanned.append((img, plat))
        if img == f"example/earner@{first_arm64_digest}":
            return frozenset({"CVE-2026-9999 (libssl)"})
        return frozenset()

    change = gate.ImageChange(
        slug="demo",
        path="services/bandwidth/demo.yml",
        field="docker.image",
        old_image=OLD_IMG,
        new_image=NEW_IMG,
        declared_platforms=("linux/arm64",),
    )

    with patch.object(liveness.subprocess, "run", side_effect=fake_docker):
        result = gate.evaluate_change(change, published_fn=liveness.published_manifests, scan_fn=fake_scan)

    assert not result.passed
    assert result.cve_diffs[0].introduced == frozenset({"CVE-2026-9999 (libssl)"})
    assert (f"example/earner@{first_arm64_digest}", "linux/arm64") in scanned
    assert (f"example/earner@{second_arm64_digest}", "linux/arm64") in scanned
