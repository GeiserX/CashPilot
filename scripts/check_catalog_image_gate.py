#!/usr/bin/env python3
"""Check effective web and Desktop pins on each normalized deployment platform.

Resolve immutable manifest children and compare fixable CRITICAL findings by
package. Removed support, inconclusive scans and regressions all block. Only a
new deployment without a previous platform reports findings as informational.
"""

from __future__ import annotations

import argparse
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import time
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from threading import Lock

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
from catalog_deployments import DESKTOP, RETIRED, deployments, service_yaml  # noqa: E402


def _load_liveness():
    """Load scripts/check_catalog_liveness.py reliably from CLI or pytest importlib."""
    if "check_catalog_liveness" in sys.modules:
        return sys.modules["check_catalog_liveness"]
    script_path = Path(__file__).resolve().parent / "check_catalog_liveness.py"
    spec = importlib.util.spec_from_file_location("check_catalog_liveness", script_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Could not load {script_path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules["check_catalog_liveness"] = module
    spec.loader.exec_module(module)
    return module


liveness = _load_liveness()


class CheckError(RuntimeError):
    """An unavailable registry or scanner leaves the comparison inconclusive."""


class TrivyScanError(CheckError):
    """Raised when Trivy fails to scan an image or produces unreadable JSON."""


@dataclass(frozen=True)
class ImageChange:
    slug: str
    path: str
    field: str  # "docker.image" or "docker.image_by_arch.<family>"
    old_image: str | None
    new_image: str
    declared_platforms: tuple[str, ...]
    arch_family: str | None = None


@dataclass(frozen=True)
class PlatformCheckResult:
    ok: bool
    published: tuple[str, ...]
    missing: tuple[str, ...]
    detail: str


@dataclass(frozen=True)
class PlatformCveDiff:
    platform: str
    old_cves: frozenset[str]
    new_cves: frozenset[str]
    introduced: frozenset[str]
    baseline_available: bool
    error: str | None = None

    @property
    def failed(self) -> bool:
        return self.error is not None or (self.baseline_available and bool(self.introduced))


@dataclass(frozen=True)
class GateResult:
    change: ImageChange
    platform_check: PlatformCheckResult
    cve_diffs: tuple[PlatformCveDiff, ...]

    @property
    def passed(self) -> bool:
        if not self.platform_check.ok:
            return False
        return not any(diff.failed for diff in self.cve_diffs)


def _run_git(repo: Path, args: list[str], *, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(  # noqa: S603
        ["git", "-C", str(repo), *args],  # noqa: S607
        capture_output=True,
        text=True,
        check=check,
    )


def git_merge_base(repo: Path, base: str, head: str) -> str:
    proc = _run_git(repo, ["merge-base", base, head])
    return proc.stdout.strip()


def _snapshot(repo: Path, ref: str) -> dict:
    # ls-tree proves absence. A missing object, unreadable blob or malformed YAML
    # must never silently turn an existing deployment into a brand-new one.
    listing = _run_git(repo, ["ls-tree", "-r", "-z", ref, "--", "services/"]).stdout
    objects = {}
    for row in listing.split("\0"):
        if not row:
            continue
        metadata, path = row.split("\t", 1)
        if service_yaml(path) or (path.startswith(DESKTOP) and path.endswith((".yml", ".yaml"))):
            objects[path] = metadata.split()[-1]
    if not objects:
        return {}
    proc = subprocess.run(  # noqa: S603
        ["git", "-C", str(repo), "cat-file", "--batch"],  # noqa: S607
        input="".join(f"{oid}\n" for oid in objects.values()).encode(),
        capture_output=True,
        check=True,
    )
    stream = io.BytesIO(proc.stdout)
    files = {}
    for path, oid in objects.items():
        header = stream.readline().decode().split()
        if header[:2] != [oid, "blob"]:
            raise ValueError(f"cannot read {ref}:{path}")
        files[path] = stream.read(int(header[2])).decode()
        if stream.read(1) != b"\n":
            raise ValueError(f"truncated {ref}:{path}")
    return deployments(files)


def immutable(ref: str) -> str:
    name, sep, digest = ref.partition("@")
    if not sep:
        return ref
    if ":" in name.rsplit("/", 1)[-1]:
        name = name.rsplit(":", 1)[0]
    return f"{name}@{digest}"


def _effective(service: dict | None) -> dict[str, tuple[str, str | None]]:
    if not service or service.get("status") in RETIRED:
        return {}
    docker = service.get("docker") or {}
    base = (docker.get("image") or "").strip()
    overrides = docker.get("image_by_arch") or {}
    if not base and not overrides:
        return {}
    result = {}
    families = set()
    for platform in docker.get("platforms") or []:
        norm = liveness.normalise_platform(platform)
        if norm is None:
            raise ValueError(f"unsupported platform {platform}")
        family = liveness.platform_family(platform)
        families.add(family)
        arch = family if family in overrides else None
        image = overrides[family] if arch else base
        if not image:
            raise ValueError(f"missing image for {platform}")
        result["linux/" + liveness.describe_platform(norm)] = (image.strip(), arch)
    if set(overrides) - families:
        raise ValueError(f"override without matching deployment platform: {set(overrides) - families}")
    if not result:
        raise ValueError(f"no deployment platforms for {base}")
    return result


def extract_image_changes(old_svc: dict | None, new_svc: dict, path: str) -> list[ImageChange]:
    if new_svc.get("status") in RETIRED:
        return []
    slug = str(new_svc.get("slug") or Path(path).stem)
    old, new = _effective(old_svc), _effective(new_svc)
    groups = {}
    for platform in sorted(old.keys() | new.keys()):
        before, old_arch = old.get(platform, (None, None))
        after, arch = new.get(platform, ("", None))
        if before and immutable(before) == immutable(after) and old_arch == arch:
            continue
        groups.setdefault((before, after, arch), []).append(platform)
    return [
        ImageChange(
            slug,
            path,
            f"docker.image_by_arch.{arch}" if arch else "docker.image",
            before,
            after,
            tuple(platforms),
            arch,
        )
        for (before, after, arch), platforms in groups.items()
    ]


def find_image_changes(repo: Path, base: str, head: str) -> list[ImageChange]:
    merge_base = git_merge_base(repo, base, head)
    if not _run_git(repo, ["diff", "--name-only", merge_base, head, "--", "services/"]).stdout:
        return []
    old = _snapshot(repo, merge_base)
    new = _snapshot(repo, head)
    changes = []
    for key, (path, svc) in new.items():
        previous = old.get(key, (None, None))[1]
        for change in extract_image_changes(previous, svc, path):
            if change not in changes:
                changes.append(change)
    return changes


PublishedFn = Callable[[str], tuple[str, dict, str]]
ScanFn = Callable[[str, str], frozenset[str] | set[str]]


def _retry(fn, *args):
    for attempt in range(3):
        try:
            return fn(*args)
        except CheckError:
            if attempt == 2:
                raise
            time.sleep(2**attempt)


def _cached(fn):
    # One in-flight request per key even across concurrent service checks.
    locks = {}
    results = {}

    def call(*args):
        with locks.setdefault(args, Lock()):
            if args not in results:
                try:
                    results[args] = _retry(fn, *args)
                except CheckError as exc:
                    results[args] = str(exc)
            value = results[args]
            if isinstance(value, str):
                raise CheckError(value)
            return value

    return call


# Audited exception: upstream publishes real ARM binaries for
# traffmonetizer/cli_v2's arm64v8 and arm32v7 tags under linux/amd64 OCI
# manifests (see services/bandwidth/traffmonetizer.yml and app/arch.py).
# Every other image and non-override traffmonetizer image keeps strict
# platform validation.
_MISLABELED_ARCH_OVERRIDES: dict[tuple[str, str], str] = {
    ("traffmonetizer", "arm64"): "amd64",
    ("traffmonetizer", "arm"): "amd64",
}


def _manifest_platform_fallback(change: ImageChange, platform: str) -> str | None:
    if not change.arch_family or liveness.platform_family(platform) != change.arch_family:
        return None
    return _MISLABELED_ARCH_OVERRIDES.get((change.slug, change.arch_family))


class Checks:
    def __init__(self, published_fn: PublishedFn | None = None, scan_fn: ScanFn | None = None):
        def inspect(ref):
            status, children, detail = (published_fn or liveness.published_manifests)(ref)
            if status == liveness.UNREACHABLE:
                raise CheckError(f"registry unavailable for {ref}: {detail}")
            return status, children, detail

        self.inspect = _cached(inspect)
        self.scan = _cached(scan_fn or scan_image_critical_cves)
        self.live = published_fn is None

    def children(
        self,
        image: str,
        platform: str,
        *,
        fallback_platform: str | tuple[str, int] | None = None,
    ) -> tuple[tuple[str, str], ...]:
        ref = immutable(image)
        status, manifests, detail = self.inspect(ref)
        if status != liveness.OK:
            raise CheckError(f"could not resolve {ref}: {detail}")
        norm = liveness.normalise_platform(platform)
        candidates = [p for p in manifests if liveness.covers({p}, norm)]
        if not candidates and fallback_platform is not None:
            candidates = [p for p in manifests if liveness.covers({p}, fallback_platform)]
        if not candidates:
            raise CheckError(f"no build for {platform} in {ref}")
        actual = max(candidates)
        raw = manifests[actual]
        digests = (raw,) if isinstance(raw, str) else tuple(raw) if isinstance(raw, (list, tuple)) else ()
        if not digests:
            raise CheckError(f"missing or invalid child digest for {platform} in {ref}")
        repo = ref.split("@")[0]
        actual_platform = "linux/" + liveness.describe_platform(actual)
        resolved = []
        for digest in digests:
            if not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
                raise CheckError(f"missing or invalid child digest for {platform} in {ref}")
            resolved.append((immutable(repo + "@" + digest), actual_platform))
        return tuple(resolved)


def check_image_platforms(
    change: ImageChange, *, published_fn: PublishedFn | None = None, checks=None
) -> PlatformCheckResult:
    checks = checks or Checks(published_fn)
    if not change.new_image:
        return PlatformCheckResult(
            False,
            (),
            change.declared_platforms,
            f"support removed for {', '.join(change.declared_platforms)}; explicit approval required",
        )
    ref = immutable(change.new_image)
    try:
        status, published, detail = checks.inspect(ref)
    except CheckError as exc:
        return PlatformCheckResult(False, (), (), f"inconclusive: {exc}")
    if status != liveness.OK:
        return PlatformCheckResult(False, (), (), f"could not resolve {ref} ({status}: {detail})")
    published_set = set(published)
    have = tuple(sorted(liveness.describe_platform(p) for p in published_set))

    def _covered(platform: str) -> bool:
        if liveness.covers(published_set, liveness.normalise_platform(platform)):
            return True
        fallback = _manifest_platform_fallback(change, platform)
        return fallback is not None and liveness.covers(published_set, fallback)

    missing = tuple(p for p in change.declared_platforms if not _covered(p))
    if missing:
        return PlatformCheckResult(False, have, missing, f"declares {', '.join(missing)} but registry publishes {have}")
    info = f"covers declared platforms (published: {have})"
    if checks.live and ref != change.new_image:
        # Tag drift is advisory. Never use the tag's children to decide coverage.
        tag = change.new_image.split("@")[0]
        try:
            tag_status, current, _ = checks.inspect(tag)
            if tag_status != liveness.OK:
                info += "; tag unavailable"
            elif current != published:
                info += "; tag moved to different builds"
        except CheckError:
            info += "; tag check unavailable"
    return PlatformCheckResult(True, have, (), info)


def parse_trivy_critical_cves(raw_json: str) -> frozenset[str]:
    """Compare fixable CRITICAL findings per package. Scratch may omit Results."""
    try:
        data = json.loads(raw_json)
    except ValueError as exc:
        raise TrivyScanError(f"unparseable Trivy JSON output: {exc}") from exc
    if not isinstance(data, dict) or data.get("SchemaVersion") != 2 or not isinstance(data.get("Results", []), list):
        raise TrivyScanError("invalid Trivy report")
    findings = set()
    for result in data.get("Results", []):
        if not isinstance(result, dict) or not isinstance(result.get("Target"), str):
            raise TrivyScanError("invalid Trivy result")
        vulns = result.get("Vulnerabilities", [])
        if not isinstance(vulns, list):
            raise TrivyScanError("invalid Trivy vulnerabilities")
        for vuln in vulns:
            if not isinstance(vuln, dict) or any(
                not isinstance(vuln.get(k), str) or not vuln[k].strip()
                for k in ("Severity", "VulnerabilityID", "PkgName")
            ):
                raise TrivyScanError("invalid Trivy vulnerability")
            if vuln["Severity"] == "CRITICAL":
                findings.add(f"{vuln['VulnerabilityID']} ({vuln['PkgName']})")
    return frozenset(findings)


def scan_image_critical_cves(
    image: str,
    platform: str | None = None,
    *,
    timeout: int = 150,
) -> frozenset[str]:
    """Run Trivy against a remote image (optionally for one platform) and return CRITICAL CVE IDs."""
    cmd = [
        "trivy",
        "image",
        "--cache-backend",
        "memory",
        "--image-src",
        "remote",
        "--severity",
        "CRITICAL",
        "--ignore-unfixed",
        "--format",
        "json",
        "--exit-code",
        "0",
        "--quiet",
    ]
    if platform:
        cmd.extend(["--platform", platform])
    cmd.append(image)

    try:
        proc = subprocess.run(  # noqa: S603
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise TrivyScanError(f"could not run trivy for {image} ({platform or 'default'}): {exc}") from exc

    if proc.returncode != 0:
        stderr = (proc.stderr or "").strip()
        tail = stderr.splitlines()[-1][:200] if stderr else f"exit code {proc.returncode}"
        raise TrivyScanError(f"trivy failed for {image} ({platform or 'default'}): {tail}")

    return parse_trivy_critical_cves(proc.stdout)


def check_cve_regression(change: ImageChange, checks: Checks) -> tuple[PlatformCveDiff, ...]:
    diffs = []
    for platform in change.declared_platforms:
        new = old = frozenset()
        error = None
        stage = "candidate"
        fallback = _manifest_platform_fallback(change, platform)
        try:
            new_cves: set[str] = set()
            for child_ref, child_plat in checks.children(change.new_image, platform, fallback_platform=fallback):
                new_cves.update(checks.scan(child_ref, child_plat))
            new = frozenset(new_cves)
            if change.old_image:
                stage = "baseline"
                old_cves: set[str] = set()
                for child_ref, child_plat in checks.children(change.old_image, platform, fallback_platform=fallback):
                    old_cves.update(checks.scan(child_ref, child_plat))
                old = frozenset(old_cves)
        except CheckError as exc:
            error = f"inconclusive {stage} scan: {exc}"
        introduced = new - old if change.old_image and not error else frozenset()
        diffs.append(PlatformCveDiff(platform, old, new, introduced, bool(change.old_image), error))
    return tuple(diffs)


def evaluate_change(
    change: ImageChange,
    *,
    published_fn: PublishedFn | None = None,
    scan_fn: ScanFn | None = None,
    skip_trivy: bool = False,
    checks=None,
) -> GateResult:
    checks = checks or Checks(published_fn, scan_fn)
    platform_check = check_image_platforms(change, checks=checks)
    diffs = check_cve_regression(change, checks) if platform_check.ok and not skip_trivy else ()
    return GateResult(change, platform_check, diffs)


def format_report(results: list[GateResult]) -> str:
    """Render a concise Markdown summary for stdout and GITHUB_STEP_SUMMARY."""
    if not results:
        return "No changed docker.image entries under services/ — nothing to check."

    lines = ["# Catalog image gate", ""]
    failures = [r for r in results if not r.passed]
    if failures:
        lines.append(f"**FAILED** — {len(failures)} of {len(results)} changed image(s) failed the gate.")
    else:
        lines.append(f"**PASSED** — {len(results)} changed image(s) verified.")
    lines.append("")

    for res in results:
        ch = res.change
        verdict = "PASS" if res.passed else "FAIL"
        old_display = f"`{ch.old_image}`" if ch.old_image else "_none (new)_"
        lines.append(f"## `{ch.slug}` (`{ch.field}`) — {verdict}")
        lines.append("")
        lines.append(f"- Source: `{ch.path}` ({', '.join(ch.declared_platforms)})")
        lines.append(f"- Old: {old_display}")
        lines.append(f"- New: `{ch.new_image}`")
        plat_status = "PASS" if res.platform_check.ok else "FAIL"
        lines.append(f"- Platforms: **{plat_status}** — {res.platform_check.detail}")

        for diff in res.cve_diffs:
            if diff.error:
                lines.append(f"- Trivy (`{diff.platform}`): **FAIL** — {diff.error}")
            elif not diff.baseline_available:
                if diff.new_cves:
                    cves = ", ".join(sorted(diff.new_cves))
                    lines.append(
                        f"- Trivy (`{diff.platform}`): **INFO** (no previous pin) — "
                        f"{len(diff.new_cves)} CRITICAL CVE(s) reported: {cves}"
                    )
                else:
                    lines.append(f"- Trivy (`{diff.platform}`): **PASS** (no previous pin) — 0 CRITICAL CVEs")
            elif diff.introduced:
                cves = ", ".join(sorted(diff.introduced))
                kept = len(diff.new_cves & diff.old_cves)
                lines.append(
                    f"- Trivy (`{diff.platform}`): **FAIL** — {len(diff.introduced)} newly introduced "
                    f"CRITICAL CVE(s): {cves} ({kept} pre-existing unchanged)"
                )
            else:
                fixed = len(diff.old_cves - diff.new_cves)
                kept = len(diff.new_cves & diff.old_cves)
                extra = []
                if kept:
                    extra.append(f"{kept} pre-existing unchanged")
                if fixed:
                    extra.append(f"{fixed} fixed")
                suffix = f" ({', '.join(extra)})" if extra else ""
                lines.append(f"- Trivy (`{diff.platform}`): **PASS** — 0 new CRITICAL CVEs{suffix}")
        lines.append("")

    return "\n".join(lines).rstrip()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=Path("."), type=Path, help="repository root (default: .)")
    parser.add_argument("--base", default="origin/main", help="git base ref (default: origin/main)")
    parser.add_argument("--head", default="HEAD", help="git head ref (default: HEAD)")
    parser.add_argument(
        "--list-only",
        action="store_true",
        help="only detect changed images and emit has_changes to GITHUB_OUTPUT if set",
    )
    parser.add_argument("--skip-trivy", action="store_true", help="skip Trivy CVE checks (platform check only)")
    args = parser.parse_args(argv)

    try:
        changes = find_image_changes(args.repo, args.base, args.head)
    except (ValueError, KeyError, TypeError, OSError, yaml.YAMLError, subprocess.CalledProcessError) as exc:
        print(f"Catalog comparison inconclusive: {exc}", file=sys.stderr)
        return 1
    if args.list_only:
        has_changes = "true" if changes else "false"
        if gh_out := os.getenv("GITHUB_OUTPUT"):
            with open(gh_out, "a", encoding="utf-8") as fh:
                fh.write(f"has_changes={has_changes}\n")
        if not changes:
            print("No changed docker.image entries under services/.")
        else:
            for ch in changes:
                print(f"{ch.slug} ({ch.field}): {ch.old_image or '<new>'} -> {ch.new_image}")
        return 0

    checks = Checks()
    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(lambda ch: evaluate_change(ch, checks=checks, skip_trivy=args.skip_trivy), changes))
    report = format_report(results)
    print(report)
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as fh:
            fh.write(report + "\n")
    return 0 if all(r.passed for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
