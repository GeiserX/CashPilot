#!/usr/bin/env python3
"""Check provider referral and terms URLs for removals or text changes.

Provider referral programmes and terms of service can change quietly — a
referral link stops resolving, a terms URL moves or disappears, or the terms
text changes. This script inspects every active/beta service's referral and
terms URLs, computes normalized content fingerprints, and reports changes in
Markdown without failing the workflow on transient rate-limits or bot guards.

Exit code is 0 unless the script itself could not run (bad arguments or
unparseable YAML). Rate-limits (429), bot guards (401/403), 5xx errors, and
timeouts are reported as inconclusive so weekly runs never cry wolf.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from dataclasses import dataclass
from html.parser import HTMLParser
from pathlib import Path

import httpx
import yaml

OK = "ok"
CHANGED = "changed"
GONE = "gone"
TRANSIENT = "transient"

_TRANSIENT_STATUSES = frozenset({401, 403, 405, 408, 429})
_GONE_STATUSES = frozenset({404, 410})
_UA = "Mozilla/5.0 (compatible; CashPilot-referral-terms-watch/1.0; +https://github.com/GeiserX/CashPilot)"

_IGNORED_TAGS = frozenset({"script", "style", "noscript"})
_WS_RE = re.compile(r"\s+")

EARNING_STATUSES = frozenset({"active", "beta"})


@dataclass
class Target:
    slug: str
    kind: str  # "referral_signup" | "terms"
    url: str


@dataclass
class CheckResult:
    slug: str
    kind: str
    url: str
    status: str  # OK | CHANGED | GONE | TRANSIENT
    http_status: int | None = None
    final_url: str = ""
    digest: str = ""
    detail: str = ""


class _TextExtractor(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self._ignored_depth = 0
        self._parts: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag.lower() in _IGNORED_TAGS:
            self._ignored_depth += 1

    def handle_endtag(self, tag: str) -> None:
        if tag.lower() in _IGNORED_TAGS and self._ignored_depth > 0:
            self._ignored_depth -= 1

    def handle_data(self, data: str) -> None:
        if self._ignored_depth == 0:
            self._parts.append(data)

    def text(self) -> str:
        return _WS_RE.sub(" ", " ".join(self._parts)).strip()


def normalize_text(body: str) -> str:
    """Strip scripts, styles, HTML tags and collapse whitespace."""
    parser = _TextExtractor()
    parser.feed(body)
    parser.close()
    return parser.text()


def content_digest(body: str) -> str:
    """Short SHA-256 fingerprint of normalized page text."""
    return hashlib.sha256(normalize_text(body).encode("utf-8")).hexdigest()[:16]


def classify_http_status(status_code: int) -> str:
    """Classify HTTP status into OK, GONE, or TRANSIENT."""
    if 200 <= status_code < 300:
        return OK
    if 300 <= status_code < 400:
        # A redirect httpx did not follow (no Location): not the page, so it
        # must not replace the page's fingerprint in the baseline.
        return TRANSIENT
    if status_code in _GONE_STATUSES:
        return GONE
    if status_code in _TRANSIENT_STATUSES or status_code >= 500:
        return TRANSIENT
    return GONE


def collect_targets(services_dir: Path) -> list[Target]:
    """Collect referral signup and terms URLs from active/beta services."""
    targets: list[Target] = []
    for path in sorted(services_dir.glob("*/*.yml")):
        if path.parent.name.startswith("_"):
            continue
        try:
            data = yaml.safe_load(path.read_text(encoding="utf-8"))
        except yaml.YAMLError as exc:
            raise SystemExit(f"{path}: unparseable YAML: {exc}") from exc
        if not isinstance(data, dict):
            continue
        if data.get("status") not in EARNING_STATUSES:
            continue
        slug = str(data.get("slug") or path.stem)
        seen_terms: set[str] = set()

        ref = data.get("referral")
        if isinstance(ref, dict):
            signup = ref.get("signup_url")
            if isinstance(signup, str) and signup.startswith("https://"):
                targets.append(Target(slug=slug, kind="referral_signup", url=signup))

        def _add_term(url: object, *, _seen: set[str] = seen_terms, _slug: str = slug) -> None:
            if isinstance(url, str) and url.startswith("https://") and url not in _seen:
                _seen.add(url)
                targets.append(Target(slug=_slug, kind="terms", url=url))

        rating = data.get("rating")
        if isinstance(rating, dict):
            for bucket in ("cons", "pros"):
                items = rating.get(bucket)
                if isinstance(items, list):
                    for item in items:
                        if isinstance(item, dict) and item.get("kind") == "terms":
                            _add_term(item.get("source"))

        reqs = data.get("requirements")
        if isinstance(reqs, dict):
            for key in ("proxy_prohibited", "proxy_risk"):
                block = reqs.get(key)
                if isinstance(block, dict):
                    _add_term(block.get("source"))

        obligations = data.get("obligations")
        if isinstance(obligations, list):
            for rule in obligations:
                if isinstance(rule, dict):
                    _add_term(rule.get("source"))

    return targets


def check_target(
    client: httpx.Client,
    target: Target,
    baseline: dict[str, dict[str, str]] | None = None,
) -> CheckResult:
    """Fetch one target URL and compare against optional baseline."""
    try:
        resp = client.get(target.url)
    except httpx.HTTPError as exc:
        return CheckResult(
            slug=target.slug,
            kind=target.kind,
            url=target.url,
            status=TRANSIENT,
            detail=type(exc).__name__,
        )

    status = classify_http_status(resp.status_code)
    final_url = str(resp.url)
    if status != OK:
        return CheckResult(
            slug=target.slug,
            kind=target.kind,
            url=target.url,
            status=status,
            http_status=resp.status_code,
            final_url=final_url,
            detail=f"HTTP {resp.status_code}",
        )

    digest = content_digest(resp.text)
    detail = f"HTTP {resp.status_code}"
    if baseline and target.url in baseline:
        prev = baseline[target.url]
        prev_digest = prev.get("digest", "")
        prev_final = prev.get("final_url", "")
        changes = []
        if prev_final and prev_final != final_url:
            changes.append(f"redirect changed: {prev_final} -> {final_url}")
        if prev_digest and prev_digest != digest:
            changes.append(f"content hash changed: {prev_digest} -> {digest}")
        if changes:
            return CheckResult(
                slug=target.slug,
                kind=target.kind,
                url=target.url,
                status=CHANGED,
                http_status=resp.status_code,
                final_url=final_url,
                digest=digest,
                detail="; ".join(changes),
            )

    return CheckResult(
        slug=target.slug,
        kind=target.kind,
        url=target.url,
        status=OK,
        http_status=resp.status_code,
        final_url=final_url,
        digest=digest,
        detail=detail,
    )


def format_report(results: list[CheckResult], *, baseline_missing: bool = False) -> str:
    """Render a concise Markdown summary.

    ``baseline_missing``: a baseline was asked for but none was found, or it
    held no fingerprint (a run whose checks were all inconclusive), so no
    page could be compared with an earlier run and "no changes" proves nothing.
    """
    changed = [r for r in results if r.status == CHANGED]
    gone = [r for r in results if r.status == GONE]
    transient = [r for r in results if r.status == TRANSIENT]
    ok = [r for r in results if r.status == OK]

    lines = [
        "# Referral & Terms Watch Report",
        "",
        f"Checked {len(results)} URL(s): **{len(ok)} ok**, **{len(changed)} changed**, "
        f"**{len(gone)} gone**, **{len(transient)} transient/rate-limited**.",
        "",
    ]
    if baseline_missing:
        lines += [
            "## No baseline from an earlier run",
            "",
            "The previous run's fingerprints were not found (first run, or the cache expired), so no page "
            "was compared with an earlier version. A page that changed since then is not reported. "
            "This run's fingerprints start a new baseline.",
            "",
        ]
    if not results:
        lines.append("No referral or terms URLs were checked.")
        lines.append("")
    elif not changed and not gone and not baseline_missing:
        if transient:
            lines.append("No removals or changes detected, but some checks were inconclusive (see below).")
        else:
            lines.append("All checked referral and terms URLs are reachable with no detected removals or changes.")
        lines.append("")

    if gone:
        lines += ["## Removed or broken URLs", "", "| Service | Kind | URL | Detail |", "|---|---|---|---|"]
        for r in gone:
            lines.append(f"| `{r.slug}` | {r.kind} | {r.url} | {r.detail} |")
        lines.append("")

    if changed:
        lines += ["## Changed pages", "", "| Service | Kind | URL | Detail |", "|---|---|---|---|"]
        for r in changed:
            lines.append(f"| `{r.slug}` | {r.kind} | {r.url} | {r.detail} |")
        lines.append("")

    if transient:
        lines += [
            "## Inconclusive (rate-limited or transient — non-failing)",
            "",
            "| Service | Kind | URL | Detail |",
            "|---|---|---|---|",
        ]
        for r in transient:
            lines.append(f"| `{r.slug}` | {r.kind} | {r.url} | {r.detail} |")
        lines.append("")

    return "\n".join(lines)


def merge_baseline(previous: dict[str, dict[str, str]] | None, results: list[CheckResult]) -> dict[str, dict[str, str]]:
    """The baseline to write: fresh fingerprints for conclusive checks, the previous entry for the rest.

    A transient or gone result must not drop the old fingerprint: the next
    successful fetch would have nothing to compare and a changed page would
    report OK.
    """
    snapshot = dict(previous) if previous else {}
    snapshot.update(
        {
            r.url: {"slug": r.slug, "kind": r.kind, "final_url": r.final_url, "digest": r.digest}
            for r in results
            if r.status in (OK, CHANGED) and r.digest
        }
    )
    return snapshot


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--services-dir", type=Path, default=Path(__file__).resolve().parents[1] / "services")
    parser.add_argument("--baseline", type=Path, help="Optional JSON baseline file to diff hashes against")
    parser.add_argument("--write-baseline", type=Path, help="Write current OK fingerprints as JSON baseline")
    parser.add_argument("--output", type=Path, help="Write Markdown report to this path")
    parser.add_argument("--timeout", type=float, default=15.0, help="Per-request timeout in seconds")
    args = parser.parse_args(argv)

    if not args.services_dir.is_dir():
        # A wrong path would check nothing and still exit 0, writing an empty baseline.
        parser.error(f"--services-dir {args.services_dir} is not a directory")

    targets = collect_targets(args.services_dir)
    baseline: dict[str, dict[str, str]] | None = None
    if args.baseline and args.baseline.is_file():
        baseline = json.loads(args.baseline.read_text(encoding="utf-8"))

    results: list[CheckResult] = []
    with httpx.Client(headers={"User-Agent": _UA}, follow_redirects=True, timeout=args.timeout) as client:
        for target in targets:
            results.append(check_target(client, target, baseline=baseline))

    report = format_report(results, baseline_missing=bool(args.baseline) and not baseline)
    if args.output:
        args.output.write_text(report, encoding="utf-8")
    else:
        print(report)

    if args.write_baseline:
        args.write_baseline.write_text(
            json.dumps(merge_baseline(baseline, results), indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )

    return 0


if __name__ == "__main__":
    sys.exit(main())
