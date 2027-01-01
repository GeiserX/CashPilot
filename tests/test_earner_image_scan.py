"""The weekly scan of the catalog's earner images (.github/scripts/earner-image-scan.py).

Findings are information and never fail the run. What must fail it is a scan
that broke: an image Trivy could not read, or a summary that does not list
exactly the images the catalog pins. These tests run the script against a fake
Trivy so they need neither the network nor Trivy itself.
"""

from __future__ import annotations

import importlib.util
import json
import stat
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / ".github" / "scripts" / "earner-image-scan.py"
WORKFLOW = ROOT / ".github" / "workflows" / "earner-image-scan.yml"
DOCS_WORKFLOW = ROOT / ".github" / "workflows" / "docs.yml"

_spec = importlib.util.spec_from_file_location("earner_image_scan", SCRIPT)
scan = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(scan)

DIGEST = "@sha256:" + "a" * 64


def _fake_trivy(tmp_path: Path, broken: str = "") -> str:
    """A Trivy stand-in: one CRITICAL, two HIGH and one LOW per image; fails on refs containing `broken`.

    Simulates a fresh runner: `trivy version` only reports VulnerabilityDB after at least one `image` scan.
    """
    report = {
        "ArtifactName": "IMAGE",
        "Metadata": {"OS": {"Family": "alpine", "Name": "3.22.1"}},
        "Results": [
            {
                "Packages": [{"Name": "openssl"}],
                "Vulnerabilities": [{"Severity": "CRITICAL"}, {"Severity": "HIGH"}, {"Severity": "HIGH"}],
            },
            {"Vulnerabilities": [{"Severity": "LOW"}]},
            {"Target": "no packages"},
        ],
    }
    version_no_db = {"Version": "0.76.2"}
    version_with_db = {"Version": "0.76.2", "VulnerabilityDB": {"Version": 2, "UpdatedAt": "2026-12-09T00:00:00Z"}}
    db_marker = tmp_path / ".trivy-db-downloaded"
    path = tmp_path / "trivy"
    path.write_text(
        "#!/bin/sh\n"
        'if [ "$1" = version ]; then\n'
        f"  if [ -f \"{db_marker}\" ]; then echo '{json.dumps(version_with_db)}'; "
        f"else echo '{json.dumps(version_no_db)}'; fi\n"
        "  exit 0\n"
        "fi\n"
        f': > "{db_marker}"\n'
        "for ref; do :; done\n"
        f'if [ -n "{broken}" ] && case "$ref" in *{broken or "@@"}*) true;; *) false;; esac; then\n'
        "  echo 'FATAL unable to find the specified image' >&2; exit 1\n"
        "fi\n"
        f"echo '{json.dumps(report)}'\n",
        encoding="utf-8",
    )
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return str(path)


def _catalog(tmp_path: Path) -> Path:
    services = tmp_path / "services"
    entries = {
        "bandwidth/one.yml": {"status": "active", "docker": {"image": f"one/one{DIGEST}"}},
        "bandwidth/two.yml": {
            "status": "beta",
            "docker": {"image": f"two/two{DIGEST}", "image_by_arch": {"arm64": f"two/two:arm64{DIGEST}"}},
        },
        "bandwidth/three.yml": {"status": "active", "docker": {"image": f"one/one{DIGEST}"}},
        "depin/floating.yml": {"status": "active", "docker": {"image": "floating/latest"}},
        "depin/gone.yml": {"status": "dead", "docker": {"image": f"gone/gone{DIGEST}"}},
        "_drafts/draft.yml": {"status": "active", "docker": {"image": f"draft/draft{DIGEST}"}},
    }
    for rel, data in entries.items():
        (services / rel).parent.mkdir(parents=True, exist_ok=True)
        (services / rel).write_text(yaml.safe_dump(data), encoding="utf-8")
    return services


@pytest.fixture(autouse=True)
def _no_retry_pause(monkeypatch):
    monkeypatch.setattr(scan, "RETRY_PAUSE", 0)


def test_the_scan_reads_the_same_images_the_pin_guard_enforces():
    """The list the scan counts against is the catalog's pinned images, read the way the pin test reads them."""
    expected = set()
    for path in (ROOT / "services").glob("*/*.yml"):
        if path.parent.name.startswith("_") or path.name.startswith("_"):
            continue
        entry = yaml.safe_load(path.read_text(encoding="utf-8"))
        if entry.get("status") not in ("active", "beta"):
            continue
        docker = entry.get("docker") or {}
        if docker.get("image"):
            expected.add(docker["image"])
        expected.update((docker.get("image_by_arch") or {}).values())
    images = scan.pinned_images()
    assert set(images) == expected
    assert len(images) >= 20, "the catalog read found too few images; it is probably broken"


def test_an_arch_specific_image_is_scanned_for_its_own_platform(tmp_path):
    images = scan.pinned_images(_catalog(tmp_path))
    assert list(images) == [f"one/one{DIGEST}", f"two/two{DIGEST}", f"two/two:arm64{DIGEST}"]
    assert images[f"one/one{DIGEST}"] == {"platform": "linux/amd64", "services": ["one", "three"]}
    assert images[f"two/two:arm64{DIGEST}"]["platform"] == "linux/arm64"


def test_a_full_scan_writes_counts_per_image_and_passes(tmp_path, capsys):
    services = _catalog(tmp_path)
    out = tmp_path / "summary.json"
    code = scan.main(["--services", str(services), "scan", "--out", str(out), "--trivy", _fake_trivy(tmp_path)])
    assert code == 0, capsys.readouterr().err
    summary = json.loads(out.read_text(encoding="utf-8"))
    assert summary["image_count"] == 3
    assert summary["trivy"] == {"version": "0.76.2", "db_updated_at": "2026-12-09T00:00:00Z", "db_version": 2}
    first = summary["images"][0]
    assert first["counts"] == {"CRITICAL": 1, "HIGH": 2, "MEDIUM": 0, "LOW": 1, "UNKNOWN": 0}
    assert first["os"] == "alpine 3.22.1"
    assert first["packages_found"] is True
    assert first["digest"] == DIGEST[1:]
    assert summary["about"].startswith("Known CVEs in each upstream earner image")
    assert scan.main(["--services", str(services), "verify", str(out)]) == 0


@pytest.mark.parametrize(
    "report",
    [
        {"ArtifactName": "x"},
        {"ArtifactName": "x", "Results": [{"Target": "x (alpine 3.22.1)", "Class": "os-pkgs"}]},
        {"ArtifactName": "x", "Results": [{"Target": "x (alpine 3.22.1)", "Packages": []}]},
    ],
    ids=["no-results", "target-only", "empty-package-list"],
)
def test_an_image_with_nothing_trivy_can_read_is_marked_not_clean(tmp_path, report):
    """A static binary on an empty base has no packages to check: zero counts, but packages_found false."""
    trivy = tmp_path / "trivy-empty"
    version = {"Version": "0.76.2", "VulnerabilityDB": {"Version": 2, "UpdatedAt": "2026-12-09T00:00:00Z"}}
    trivy.write_text(
        "#!/bin/sh\n"
        f"if [ \"$1\" = version ]; then echo '{json.dumps(version)}'; exit 0; fi\n"
        f"echo '{json.dumps(report)}'\n",
        encoding="utf-8",
    )
    trivy.chmod(0o755)
    services = _catalog(tmp_path)
    out = tmp_path / "summary.json"
    assert scan.main(["--services", str(services), "scan", "--out", str(out), "--trivy", str(trivy)]) == 0
    first = json.loads(out.read_text(encoding="utf-8"))["images"][0]
    assert first["counts"] == dict.fromkeys(scan.SEVERITIES, 0)
    assert first["packages_found"] is False
    assert first["os"] is None


def test_findings_never_fail_the_run(tmp_path):
    """Hundreds of CRITICAL findings are information, not a failure."""
    services = _catalog(tmp_path)
    summary = {
        "trivy": {"version": "0.76.2", "db_updated_at": "2026-12-09T00:00:00Z", "db_version": 2},
        "image_count": 3,
        "images": [
            {"image": ref, "counts": dict.fromkeys(scan.SEVERITIES, 500)} for ref in scan.pinned_images(services)
        ],
    }
    assert scan.verify(summary, scan.pinned_images(services)) == []


def test_an_image_trivy_cannot_read_fails_the_run(tmp_path, capsys):
    services = _catalog(tmp_path)
    out = tmp_path / "summary.json"
    trivy = _fake_trivy(tmp_path, broken="arm64")
    code = scan.main(["--services", str(services), "scan", "--out", str(out), "--trivy", trivy])
    assert code == 1
    err = capsys.readouterr().err
    assert f"no scan result for two/two:arm64{DIGEST}" in err
    assert "unable to find the specified image" in err


def test_a_summary_missing_an_image_fails_on_the_count(tmp_path, capsys):
    services = _catalog(tmp_path)
    out = tmp_path / "summary.json"
    assert scan.main(["--services", str(services), "scan", "--out", str(out), "--trivy", _fake_trivy(tmp_path)]) == 0
    summary = json.loads(out.read_text(encoding="utf-8"))
    del summary["images"][1]
    out.write_text(json.dumps(summary), encoding="utf-8")
    capsys.readouterr()
    assert scan.main(["--services", str(services), "verify", str(out)]) == 1
    err = capsys.readouterr().err
    assert "count mismatch: the catalog pins 3 images, the summary has 2" in err
    assert f"not scanned: two/two{DIGEST}" in err


@pytest.mark.parametrize(
    ("summary", "error"),
    [
        ({"image_count": 0, "images": []}, "count mismatch"),
        ({}, "the summary has no image list"),
        (
            {"image_count": 4, "images": [{"image": "x/x" + DIGEST, "counts": dict.fromkeys(scan.SEVERITIES, 0)}]},
            "not in the catalog: x/x",
        ),
    ],
)
def test_an_empty_or_foreign_summary_fails(tmp_path, summary, error):
    problems = scan.verify(summary, scan.pinned_images(_catalog(tmp_path)))
    assert any(error in p for p in problems), problems


def test_an_empty_catalog_read_fails_even_with_an_empty_summary(tmp_path):
    (tmp_path / "services").mkdir()
    summary = {
        "trivy": {"version": "0.76.2", "db_updated_at": "2026-12-09T00:00:00Z", "db_version": 2},
        "image_count": 0,
        "images": [],
    }
    problems = scan.verify(summary, scan.pinned_images(tmp_path / "services"))
    assert problems == ["the catalog has no pinned images: the catalog read is broken"]


def test_a_summary_without_trivy_db_date_fails(tmp_path):
    services = _catalog(tmp_path)
    summary = {
        "trivy": {"version": "0.76.2", "db_updated_at": None, "db_version": None},
        "image_count": 3,
        "images": [{"image": ref, "counts": dict.fromkeys(scan.SEVERITIES, 0)} for ref in scan.pinned_images(services)],
    }
    problems = scan.verify(summary, scan.pinned_images(services))
    assert problems == ["the summary has no Trivy version or DB date"]


def test_the_workflow_runs_weekly_and_checks_the_summary_before_upload():
    doc = yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))
    triggers = doc[True]  # PyYAML reads the bare `on:` key as True.
    assert "schedule" in triggers and "workflow_dispatch" in triggers
    steps = doc["jobs"]["scan"]["steps"]
    runs = [s.get("run", "") for s in steps]
    scan_at = next(i for i, r in enumerate(runs) if "earner-image-scan.py scan" in r)
    verify_at = next(i for i, r in enumerate(runs) if "earner-image-scan.py verify" in r)
    upload_at = next(i for i, s in enumerate(steps) if "upload-artifact" in s.get("uses", ""))
    assert scan_at < verify_at < upload_at
    assert not any(s.get("continue-on-error") for s in steps), "a broken scan must fail the run"
    assert any(".github/trivy/install.sh" in r for r in runs), "use the pinned, checksum-verified Trivy"


def test_the_docs_site_publishes_only_a_scan_from_main_that_was_no_pull_request():
    jobs = yaml.safe_load(DOCS_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
    fetch = next(s for s in jobs["earner-scan"]["steps"] if s.get("name") == "Fetch the latest earner image scan")
    assert "-b main" in fetch["run"]
    assert 'select(.event == "schedule" or .event == "workflow_dispatch")' in fetch["run"]
    assert fetch["if"] == "github.event_name != 'pull_request' && github.ref == 'refs/heads/main'"
    add = next(s for s in jobs["build"]["steps"] if s.get("name") == "Add the latest earner image scan")
    assert add["uses"].startswith("actions/download-artifact@")
    assert add["if"] == "needs.earner-scan.outputs.found == 'true'"
    assert jobs["earner-scan"]["outputs"]["found"] == "${{ steps.handoff.outcome == 'success' }}"


def test_a_failed_scan_fetch_never_stops_the_docs():
    """The summary is optional: no step that handles it may fail its job, also when it runs out of time."""
    jobs = yaml.safe_load(DOCS_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
    job = jobs["earner-scan"]
    assert all(s.get("continue-on-error") is True for s in job["steps"])
    assert sum(s["timeout-minutes"] for s in job["steps"]) < job["timeout-minutes"]
    add = next(s for s in jobs["build"]["steps"] if s.get("name") == "Add the latest earner image scan")
    assert add["continue-on-error"] is True


def test_only_the_job_that_fetches_the_scan_can_read_other_runs():
    """The build runs on pull requests and keeps the workflow's read-only token.

    Reading another run's artifact needs `actions: read`. The job that holds it
    checks out nothing, so no code from a pull request runs next to that token.
    """
    jobs = yaml.safe_load(DOCS_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
    fetcher = jobs["earner-scan"]
    assert fetcher["permissions"] == {"actions": "read"}
    assert not any("checkout" in s.get("uses", "") for s in fetcher["steps"])
    assert "earner-scan" in jobs["build"]["needs"]
    assert "permissions" not in jobs["build"]
