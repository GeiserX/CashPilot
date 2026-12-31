#!/usr/bin/env python3
"""Scan every pinned earner image in the catalog with Trivy and summarize it.

The catalog pins each active or beta service's Docker image by digest
(tests/test_catalog_image_pins.py). Those images come from the services
themselves, not from us, so a known CVE in one is information for the user,
not something this repository can fix. This script lists the pinned images,
scans each one, and writes one JSON summary with the count of known CVEs per
severity for each image.

Findings never fail the run. A scan that breaks does: an image Trivy could
not scan, or a summary whose image list is not exactly the catalog's pinned
images. An empty or partial summary would otherwise read as "no CVEs".

    earner-image-scan.py list
    earner-image-scan.py scan --out summary.json
    earner-image-scan.py verify summary.json
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import subprocess
import sys
import time
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
SERVICES_DIR = ROOT / "services"
DIGEST_RE = re.compile(r"@sha256:[0-9a-f]{64}$")
SEVERITIES = ("CRITICAL", "HIGH", "MEDIUM", "LOW", "UNKNOWN")
SCHEMA = 1
OWN_IMAGES = "drumsergio/cashpilot-"
TRIES = 3
RETRY_PAUSE = 20.0


# The platform Trivy reads from a multi-platform image: docker.image is the
# image an amd64 worker runs, and docker.image_by_arch names the platform per key.
PLATFORMS = {"amd64": "linux/amd64", "arm64": "linux/arm64", "arm": "linux/arm/v7"}


def pinned_images(services_dir: Path = SERVICES_DIR) -> dict[str, dict]:
    """Each digest-pinned image reference in the catalog: its platform and the services that use it.

    Reads the catalog the way tests/test_catalog_image_pins.py does: every
    active or beta service outside the `_` files, its docker.image and every
    docker.image_by_arch entry.
    """
    images: dict[str, dict] = {}
    for yml in sorted(services_dir.rglob("*.yml")):
        if any(part.startswith("_") for part in yml.relative_to(services_dir).parts):
            continue
        data = yaml.safe_load(yml.read_text(encoding="utf-8")) or {}
        if data.get("status") not in ("active", "beta"):
            continue
        docker = data.get("docker") or {}
        refs = [(docker.get("image"), "amd64")]
        refs += [(ref, arch) for arch, ref in (docker.get("image_by_arch") or {}).items()]
        for ref, arch in refs:
            if ref and DIGEST_RE.search(ref):
                image = images.setdefault(ref, {"platform": PLATFORMS.get(arch, f"linux/{arch}"), "services": []})
                if yml.stem not in image["services"]:
                    image["services"].append(yml.stem)
    return images


def trivy_version(trivy: str) -> dict:
    out = subprocess.run([trivy, "version", "--format", "json"], check=True, capture_output=True, text=True)
    info = json.loads(out.stdout)
    db = info.get("VulnerabilityDB") or {}
    return {"version": info.get("Version"), "db_updated_at": db.get("UpdatedAt"), "db_version": db.get("Version")}


def count_vulnerabilities(report: dict) -> dict[str, int]:
    counts = dict.fromkeys(SEVERITIES, 0)
    for result in report.get("Results") or []:
        for vuln in result.get("Vulnerabilities") or []:
            severity = vuln.get("Severity", "UNKNOWN")
            counts[severity if severity in counts else "UNKNOWN"] += 1
    return counts


def scan_one(trivy: str, ref: str, platform: str) -> dict:
    """Trivy's report for one image. Raises RuntimeError when every try failed."""
    cmd = [trivy, "image", "--quiet", "--format", "json", "--scanners", "vuln", "--image-src", "remote"]
    cmd += ["--list-all-pkgs"]  # scan() reads the package lists to tell "clean" from "nothing to check".
    cmd += ["--platform", platform, "--timeout", "15m", ref]
    last = ""
    for attempt in range(1, TRIES + 1):
        proc = subprocess.run(cmd, capture_output=True, text=True)
        if proc.returncode == 0:
            try:
                report = json.loads(proc.stdout)
            except json.JSONDecodeError as exc:
                last = f"unreadable Trivy output: {exc}"
            else:
                if isinstance(report, dict) and report.get("ArtifactName"):
                    return report
                last = "Trivy output has no ArtifactName"
        else:
            last = (proc.stderr or proc.stdout).strip()[-2000:]
        if attempt < TRIES:
            print(f"::warning::{ref}: try {attempt} of {TRIES} failed, retrying", file=sys.stderr)
            time.sleep(RETRY_PAUSE)
    raise RuntimeError(f"{ref}: {last}")


def verify(summary: dict, expected: dict[str, dict]) -> list[str]:
    """Why the summary cannot be published, or an empty list."""
    problems = []
    if not expected:
        problems.append("the catalog has no pinned images: the catalog read is broken")
    tool = summary.get("trivy")
    if not isinstance(tool, dict) or not tool.get("version") or not tool.get("db_updated_at"):
        problems.append("the summary has no Trivy version or DB date")
    images = summary.get("images")
    if not isinstance(images, list):
        return problems + ["the summary has no image list"]
    scanned = [entry.get("image") for entry in images]
    if len(scanned) != len(expected) or summary.get("image_count") != len(expected):
        problems.append(
            f"count mismatch: the catalog pins {len(expected)} images, "
            f"the summary has {len(scanned)} (image_count {summary.get('image_count')})"
        )
    missing = sorted(set(expected) - set(scanned))
    extra = sorted(set(scanned) - set(expected))
    if missing:
        problems.append(f"not scanned: {', '.join(missing)}")
    if extra:
        problems.append(f"not in the catalog: {', '.join(extra)}")
    for entry in images:
        counts = entry.get("counts") or {}
        if entry.get("error") or set(counts) != set(SEVERITIES):
            problems.append(f"no scan result for {entry.get('image')}: {entry.get('error') or 'no counts'}")
    return problems


def scan(trivy: str, services_dir: Path, now: dt.datetime) -> dict:
    expected = pinned_images(services_dir)
    images = []
    for ref, pinned in expected.items():
        entry = {
            "image": ref,
            "digest": ref.rsplit("@", 1)[1],
            "platform": pinned["platform"],
            "services": pinned["services"],
            # Our own rebuilds of a service's released binary (images/ in this repo).
            "built_here": ref.startswith(OWN_IMAGES),
        }
        try:
            report = scan_one(trivy, ref, pinned["platform"])
        except RuntimeError as exc:
            entry["error"] = str(exc)
            print(f"::error::scan failed: {exc}", file=sys.stderr)
        else:
            os_info = (report.get("Metadata") or {}).get("OS") or {}
            entry["os"] = " ".join(filter(None, (os_info.get("Family"), os_info.get("Name")))) or None
            entry["counts"] = count_vulnerabilities(report)
            # No package in any result: Trivy found no OS or language packages it
            # knows (a static binary on an empty base), so zero counts say
            # nothing. Trivy can list a target that has no packages.
            entry["packages_found"] = any(result.get("Packages") for result in report.get("Results") or [])
        images.append(entry)
    # Read Trivy's version after scanning: on a fresh runner, the VulnerabilityDB
    # is downloaded during the first image scan, so calling `trivy version`
    # beforehand leaves db_updated_at and db_version null.
    tool = trivy_version(trivy)
    return {
        "schema": SCHEMA,
        "about": "Known CVEs in each upstream earner image the catalog pins, as reported by Trivy. "
        "Information only: each image is built and published by its service, except the ones marked "
        "built_here, which CashPilotClub rebuilds from the service's own released binary. "
        "packages_found false means Trivy found no packages it can check in that image, "
        "so its zero counts are not a clean result.",
        "scanned_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "trivy": tool,
        "image_count": len(images),
        "images": images,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--services", type=Path, default=SERVICES_DIR)
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list")
    p_scan = sub.add_parser("scan")
    p_scan.add_argument("--out", type=Path, required=True)
    p_scan.add_argument("--trivy", default="trivy")
    p_verify = sub.add_parser("verify")
    p_verify.add_argument("summary", type=Path)
    args = parser.parse_args(argv)

    if args.cmd == "list":
        for ref, pinned in pinned_images(args.services).items():
            print(ref, pinned["platform"], ",".join(pinned["services"]))
        return 0

    if args.cmd == "scan":
        summary = scan(args.trivy, args.services, dt.datetime.now(dt.UTC))
        args.out.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
        summary = json.loads(args.out.read_text(encoding="utf-8"))
    else:
        summary = json.loads(args.summary.read_text(encoding="utf-8"))

    problems = verify(summary, pinned_images(args.services))
    for problem in problems:
        print(f"::error::{problem}", file=sys.stderr)
    if problems:
        return 1
    total = {s: sum(e["counts"][s] for e in summary["images"]) for s in SEVERITIES}
    print(f"{summary['image_count']} images scanned; known CVEs in all of them: {total}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
