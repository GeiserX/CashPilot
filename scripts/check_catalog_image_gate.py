#!/usr/bin/env python3
"""PR gate: verify every bumped earner image resolves on every declared platform with no new CRITICAL CVEs.

Diffs ``<base>...<head>`` under ``services/**`` to find every changed
``docker.image`` (and ``docker.image_by_arch`` entry). When nothing changed,
exits 0 cleanly so docs/copy PRs are unaffected.

For each changed image:

1. **Resolve & platform check:** verify the new image resolves in its registry
   and its published platforms cover every entry in ``docker.platforms``
   (reusing ``scripts/check_catalog_liveness.py`` helpers and respecting
   ``docker.image_by_arch`` overrides).
2. **Trivy CRITICAL regression check:** scan the new image with Trivy on every
   declared platform (same flags as ``.github/trivy/scan.sh``:
   ``--image-src remote --severity CRITICAL --ignore-unfixed``) and compare
   CRITICAL CVE IDs against the old pin. Fails ONLY on newly introduced
   CRITICAL CVEs that the old pin did not have — pre-existing third-party CVEs
   do not block updates. When there is no old pin (brand-new service), reports
   any CRITICAL CVEs clearly without failing.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import subprocess
import sys
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

import yaml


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


class TrivyScanError(RuntimeError):
    """Raised when Trivy fails to scan an image or produces unreadable JSON."""


@dataclass(frozen=True)
class ImageChange:
    slug: str
    path: str
    field: str  # "docker.image" or "docker.image_by_arch.<family>"
    old_image: str | None
    new_image: str
    declared_platforms: tuple[str, ...]
    old_declared_platforms: tuple[str, ...]
    image_by_arch: dict[str, str]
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


def is_service_yaml(rel_path: str) -> bool:
    """True for catalog service YAMLs under services/, excluding _schema/_i18n."""
    parts = Path(rel_path).parts
    if len(parts) < 2 or parts[0] != "services":
        return False
    if any(part.startswith("_") for part in parts[1:]):
        return False
    return Path(rel_path).suffix.lower() in (".yml", ".yaml")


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


def git_changed_service_files(repo: Path, base: str, head: str) -> list[tuple[str | None, str]]:
    """Return (old_path_or_none, new_path) for added/modified/renamed service YAMLs."""
    proc = _run_git(repo, ["diff", "--name-status", "-z", f"{base}...{head}", "--", "services/"])
    tokens = [tok for tok in proc.stdout.split("\0") if tok != ""]
    changed: list[tuple[str | None, str]] = []
    idx = 0
    while idx < len(tokens):
        status = tokens[idx]
        idx += 1
        code = status[0]
        if code in ("R", "C"):
            if idx + 1 >= len(tokens):
                break
            old_path, new_path = tokens[idx], tokens[idx + 1]
            idx += 2
            if is_service_yaml(new_path):
                changed.append((old_path if is_service_yaml(old_path) else None, new_path))
        elif code == "D":
            idx += 1
        else:
            if idx >= len(tokens):
                break
            path = tokens[idx]
            idx += 1
            if is_service_yaml(path):
                changed.append((None if code == "A" else path, path))
    return changed


def git_read_yaml(repo: Path, ref: str, rel_path: str) -> dict | None:
    proc = _run_git(repo, ["show", f"{ref}:{rel_path}"], check=False)
    if proc.returncode != 0:
        return None
    data = yaml.safe_load(proc.stdout)
    return data if isinstance(data, dict) else None


def extract_image_changes(old_svc: dict | None, new_svc: dict, path: str) -> list[ImageChange]:
    """Compare old and new service YAML dicts and return every changed image pin."""
    slug = str(new_svc.get("slug") or Path(path).stem)
    old_docker = (old_svc or {}).get("docker") or {}
    new_docker = new_svc.get("docker") or {}
    if not isinstance(old_docker, dict):
        old_docker = {}
    if not isinstance(new_docker, dict):
        new_docker = {}

    declared_platforms = tuple(str(p).strip() for p in (new_docker.get("platforms") or []) if str(p).strip())
    old_declared_platforms = tuple(str(p).strip() for p in (old_docker.get("platforms") or []) if str(p).strip())
    new_arch = {
        str(k).strip(): str(v).strip()
        for k, v in (new_docker.get("image_by_arch") or {}).items()
        if str(v or "").strip()
    }
    old_arch = {
        str(k).strip(): str(v).strip()
        for k, v in (old_docker.get("image_by_arch") or {}).items()
        if str(v or "").strip()
    }

    changes: list[ImageChange] = []

    old_image = str(old_docker.get("image") or "").strip() or None
    new_image = str(new_docker.get("image") or "").strip()
    if new_image and new_image != old_image:
        changes.append(
            ImageChange(
                slug=slug,
                path=path,
                field="docker.image",
                old_image=old_image,
                new_image=new_image,
                declared_platforms=declared_platforms,
                old_declared_platforms=old_declared_platforms,
                image_by_arch=new_arch,
            )
        )

    for family, arch_img in sorted(new_arch.items()):
        old_arch_img = old_arch.get(family) or None
        if arch_img != old_arch_img:
            changes.append(
                ImageChange(
                    slug=slug,
                    path=path,
                    field=f"docker.image_by_arch.{family}",
                    old_image=old_arch_img,
                    new_image=arch_img,
                    declared_platforms=declared_platforms,
                    old_declared_platforms=old_declared_platforms,
                    image_by_arch=new_arch,
                    arch_family=family,
                )
            )

    return changes


def find_image_changes(repo: Path, base: str, head: str) -> list[ImageChange]:
    """Find every changed docker.image (and image_by_arch) between base and head."""
    changed_files = git_changed_service_files(repo, base, head)
    if not changed_files:
        return []
    merge_base = git_merge_base(repo, base, head)
    changes: list[ImageChange] = []
    for old_path, new_path in changed_files:
        old_svc = git_read_yaml(repo, merge_base, old_path) if old_path else None
        new_svc = git_read_yaml(repo, head, new_path)
        if not new_svc:
            continue
        changes.extend(extract_image_changes(old_svc, new_svc, new_path))
    return changes


PublishedFn = Callable[[str], tuple[str, set, str]]
ScanFn = Callable[[str, str | None], frozenset[str] | set[str]]


def check_image_platforms(
    change: ImageChange,
    *,
    published_fn: PublishedFn | None = None,
) -> PlatformCheckResult:
    """Verify the new image resolves and covers every declared docker.platforms entry."""
    inspect = published_fn or liveness.published_platforms
    status, published, detail = inspect(change.new_image)
    if status != liveness.OK:
        return PlatformCheckResult(
            ok=False,
            published=(),
            missing=(),
            detail=f"could not resolve {change.new_image} ({status}: {detail})",
        )

    published_desc = tuple(sorted(liveness.describe_platform(p) for p in published))

    if change.arch_family is not None:
        # image_by_arch entries exist specifically for single-arch tags whose
        # manifest platform label lies (e.g. Traffmonetizer ARM tags labelled amd64).
        return PlatformCheckResult(
            ok=True,
            published=published_desc,
            missing=(),
            detail=f"resolved {change.new_image} (arch override for {change.arch_family})",
        )

    missing: list[str] = []
    for raw_platform in change.declared_platforms:
        norm = liveness.normalise_platform(raw_platform)
        if norm is None:
            continue
        family = liveness.platform_family(raw_platform)
        if family and family in change.image_by_arch:
            override_img = change.image_by_arch[family]
            o_status, _o_pub, o_detail = inspect(override_img)
            if o_status != liveness.OK:
                return PlatformCheckResult(
                    ok=False,
                    published=published_desc,
                    missing=(raw_platform,),
                    detail=f"image_by_arch[{family}] ({override_img}) failed to resolve ({o_status}: {o_detail})",
                )
            continue
        if not liveness.covers(published, norm):
            missing.append(raw_platform)

    if missing:
        have = ", ".join(published_desc) or "nothing"
        return PlatformCheckResult(
            ok=False,
            published=published_desc,
            missing=tuple(sorted(missing)),
            detail=f"declares {', '.join(sorted(missing))} but registry publishes {have}",
        )

    have = ", ".join(published_desc) or "none"
    return PlatformCheckResult(
        ok=True,
        published=published_desc,
        missing=(),
        detail=f"covers all declared platforms (published: {have})",
    )


def parse_trivy_critical_cves(raw_json: str) -> frozenset[str]:
    """Extract all CRITICAL VulnerabilityIDs from Trivy JSON output."""
    try:
        data = json.loads(raw_json or "{}")
    except ValueError as exc:
        raise TrivyScanError(f"unparseable Trivy JSON output: {exc}") from exc
    if not isinstance(data, dict):
        raise TrivyScanError("unexpected Trivy JSON root (expected object)")

    cves: set[str] = set()
    for result in data.get("Results") or []:
        if not isinstance(result, dict):
            continue
        for vuln in result.get("Vulnerabilities") or []:
            if not isinstance(vuln, dict):
                continue
            severity = str(vuln.get("Severity") or "").upper()
            vuln_id = str(vuln.get("VulnerabilityID") or "").strip()
            if vuln_id and (not severity or severity == "CRITICAL"):
                cves.add(vuln_id)
    return frozenset(cves)


def scan_image_critical_cves(
    image: str,
    platform: str | None = None,
    *,
    timeout: int = 300,
) -> frozenset[str]:
    """Run Trivy against a remote image (optionally for one platform) and return CRITICAL CVE IDs."""
    cmd = [
        "trivy",
        "image",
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


def platforms_to_scan(change: ImageChange) -> list[str | None]:
    """Return the platform arguments to pass to Trivy for this image change."""
    if change.arch_family is not None:
        return [None]
    platforms = [
        p
        for p in change.declared_platforms
        if liveness.normalise_platform(p) is not None and liveness.platform_family(p) not in change.image_by_arch
    ]
    return platforms if platforms else [None]


def check_cve_regression(
    change: ImageChange,
    *,
    scan_fn: ScanFn | None = None,
) -> tuple[PlatformCveDiff, ...]:
    """Compare CRITICAL CVE IDs between old and new image pins per declared platform."""
    scanner = scan_fn or scan_image_critical_cves
    diffs: list[PlatformCveDiff] = []

    for plat in platforms_to_scan(change):
        label = plat or "default"
        try:
            new_cves = frozenset(scanner(change.new_image, plat))
        except TrivyScanError as exc:
            diffs.append(
                PlatformCveDiff(
                    platform=label,
                    old_cves=frozenset(),
                    new_cves=frozenset(),
                    introduced=frozenset(),
                    baseline_available=bool(change.old_image),
                    error=str(exc),
                )
            )
            continue

        if not change.old_image:
            diffs.append(
                PlatformCveDiff(
                    platform=label,
                    old_cves=frozenset(),
                    new_cves=new_cves,
                    introduced=frozenset(),
                    baseline_available=False,
                )
            )
            continue

        newly_declared_platform = (
            plat is not None and bool(change.old_declared_platforms) and plat not in change.old_declared_platforms
        )
        try:
            old_cves = frozenset(scanner(change.old_image, plat))
        except TrivyScanError as exc:
            if newly_declared_platform:
                diffs.append(
                    PlatformCveDiff(
                        platform=label,
                        old_cves=frozenset(),
                        new_cves=new_cves,
                        introduced=frozenset(),
                        baseline_available=False,
                    )
                )
            else:
                diffs.append(
                    PlatformCveDiff(
                        platform=label,
                        old_cves=frozenset(),
                        new_cves=new_cves,
                        introduced=frozenset(),
                        baseline_available=True,
                        error=f"baseline scan failed: {exc}",
                    )
                )
            continue

        introduced = new_cves - old_cves
        diffs.append(
            PlatformCveDiff(
                platform=label,
                old_cves=old_cves,
                new_cves=new_cves,
                introduced=introduced,
                baseline_available=True,
            )
        )

    return tuple(diffs)


def evaluate_change(
    change: ImageChange,
    *,
    published_fn: PublishedFn | None = None,
    scan_fn: ScanFn | None = None,
    skip_trivy: bool = False,
) -> GateResult:
    platform_check = check_image_platforms(change, published_fn=published_fn)
    if not platform_check.ok or skip_trivy:
        return GateResult(change=change, platform_check=platform_check, cve_diffs=())
    cve_diffs = check_cve_regression(change, scan_fn=scan_fn)
    return GateResult(change=change, platform_check=platform_check, cve_diffs=cve_diffs)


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

    changes = find_image_changes(args.repo, args.base, args.head)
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

    results = [evaluate_change(ch, skip_trivy=args.skip_trivy) for ch in changes]
    report = format_report(results)
    print(report)
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as fh:
            fh.write(report + "\n")
    return 0 if all(r.passed for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
