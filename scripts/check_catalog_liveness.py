#!/usr/bin/env python3
"""Check that every catalog service's external references are still alive.

Catalog rot is this project's most common user-facing failure: a provider changes
its backend, drops its image or kills its referral programme, and the first person
to notice is a user whose service silently stopped earning. This script turns that
into a scheduled report instead.

For each ``services/**/*.yml`` it checks:

* ``website`` still answers
* ``referral.signup_url`` still answers **and still carries its referral code** --
  a dead or code-stripped referral link is direct lost revenue
* ``docker.image`` still resolves in its registry
* every ``docker.platforms`` entry has a build behind it, from the image's own
  manifest or an ``image_by_arch`` override -- a declared arm64 with no arm64
  build sends a Raspberry Pi user a container that dies with "exec format error"
* a newer build than the pinned one: a higher version of the same tag, or a tag
  such as ``latest`` that moved to another digest. Nothing else watches these
  pins, because Dependabot does not read ``services/``
* dead services get the OPPOSITE probe: is the site alive again on its own
  domain? Liveness used to skip them entirely, which made it structurally
  blind to resurrections -- Bytebenefit ran for ~5 months while the catalog
  said dead. A parked domain answering from another registrable domain is
  recognised and never claimed as a resurrection, and status is never flipped
  automatically. A dead entry whose site stays up can record the hand check as
  ``resurrection_checked: YYYY-MM-DD``; the report stops asking for a year.
  (dropped services stay unprobed: they were rejected on
  judgment, so their sites being alive is expected, not news.)

Exit code is 0 unless the script itself could not run. A dead link is a *finding
to report*, not a build failure: a flaky provider must not turn the weekly run red,
because a job that is red every week is a job nobody reads.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from datetime import date
from pathlib import Path
from urllib.parse import urlparse

import httpx
import yaml

# Statuses
OK = "ok"
DEAD = "dead"
RESURRECTED = "resurrected"
UNREACHABLE = "unreachable"
SKIPPED = "skipped"
OUTDATED = "outdated"

# Some providers answer a bare HEAD with a guard rather than the page. These prove
# the host is alive, which is all this check claims to establish.
_ALIVE_BUT_GUARDED = frozenset({401, 403, 405, 429})

# A browser-ish UA: several providers 403 the default httpx agent outright.
_UA = "Mozilla/5.0 (compatible; CashPilot-catalog-check/1.0; +https://github.com/GeiserX/CashPilot)"


@dataclass
class Finding:
    slug: str
    kind: str  # "website" | "referral" | "image" | "platforms" | "pin"
    target: str
    status: str
    detail: str = ""

    @property
    def is_problem(self) -> bool:
        """Actionable: the catalog itself is wrong and a human should change it.

        UNREACHABLE deliberately does NOT count. It means "we could not tell" —
        a provider having a bad afternoon, a registry rate-limit, a timeout. If
        those raised the problem count, the weekly issue would cry wolf most
        weeks and get ignored, which costs us the one week it is real. They are
        still reported, just in their own section.

        RESURRECTED counts: a service the catalog says is dead answered alive
        on its own domain, which is lost revenue every week it stays unlisted.
        Bytebenefit did exactly this for ~5 months (CashPilot-lv8v).

        OUTDATED counts too: a pin moves only when somebody moves it, and on
        2026-12-30 the first run found 18 of 24 behind, five of our own among them.
        """
        return self.status in (DEAD, RESURRECTED, OUTDATED)

    @property
    def is_inconclusive(self) -> bool:
        return self.status == UNREACHABLE


def classify_status(status_code: int) -> str:
    """Map an HTTP status onto liveness.

    5xx is deliberately *not* "dead": a provider having a bad afternoon is not a
    retired service, and calling it dead would churn the catalog on noise.
    """
    if 200 <= status_code < 300:
        return OK
    if status_code in _ALIVE_BUT_GUARDED:
        return OK
    if 300 <= status_code < 400:
        return OK  # redirect chains are followed; a bare 3xx here is still alive
    if 400 <= status_code < 500:
        return DEAD
    return UNREACHABLE


def referral_code_lost(original: str, final: str) -> bool:
    """True when a referral link redirected to a bare homepage, dropping its code.

    The classic symptom of a retired referral programme: ``…/signup?ref=CODE`` ends
    up at ``https://provider.com/``.

    This detects the *collapse*, which is NOT the same as proving the code was
    lost. A very common healthy pattern looks identical from outside: the site
    reads ``?ref=CODE``, stores it in the session, sets a cookie and 302s to a
    clean URL. ProxyLite does exactly that -- ``?r=CODE`` returns 302 + a
    PHPSESSID cookie while the bare homepage returns 200. Telling the two apart
    needs an account, so callers must report this as inconclusive, never as a
    confirmed dead link.
    """
    orig = urlparse(original)
    fin = urlparse(final)
    had_identity = bool(orig.query) or orig.path.strip("/")
    landed_bare = not fin.query and not fin.path.strip("/")
    return bool(had_identity and landed_bare)


def check_url(client: httpx.Client, url: str) -> tuple[str, str]:
    """Return (status, detail) for one URL."""
    if not url:
        return SKIPPED, "not set"
    try:
        try:
            resp = client.head(url)
        except httpx.TooManyRedirects:
            # Some sites redirect-loop on HEAD but serve GET fine (observed on a live
            # provider). Retry before calling a working site unreachable.
            resp = client.get(url)
        # A HEAD answer is trusted only when it says the page is alive. Some servers
        # refuse HEAD (405, 501), and some answer it with 404 while GET serves the page
        # (ocean.xyz did, and the report called it dead). Confirm anything else with GET.
        if classify_status(resp.status_code) != OK or resp.status_code in (405, 501):
            try:
                resp = client.get(url)
            except httpx.HTTPError:
                # The GET could not answer: judge the HEAD answer, so a broken
                # link stays actionable instead of turning inconclusive.
                if resp.status_code in (405, 501):
                    raise
        status = classify_status(resp.status_code)
        detail = f"HTTP {resp.status_code}"
        if status == OK and str(resp.url) != url:
            detail += f" -> {resp.url}"
        return status, detail
    except httpx.HTTPError as exc:
        return UNREACHABLE, type(exc).__name__


def digest_only(ref: str) -> str:
    """``repo:tag@sha256:x`` -> ``repo@sha256:x``; any other ref is returned as is.

    Given both, ``docker manifest inspect`` also checks that the tag still points
    at the digest, and fails with "manifest verification failed" once upstream
    moves a floating tag. The pinned digest is what we deploy, so it is what we
    check (#1436).
    """
    name, sep, digest = ref.partition("@")
    if not sep:
        return ref
    if ":" in name.rsplit("/", 1)[-1]:
        name = name.rsplit(":", 1)[0]
    return f"{name}@{digest}"


def check_image(image: str) -> tuple[str, str]:
    """Return (status, detail) for a Docker image reference."""
    if not image:
        return SKIPPED, "no image (not Docker-deployable)"
    image = digest_only(image)
    try:
        proc = subprocess.run(  # noqa: S603
            ["docker", "manifest", "inspect", "--", image],  # noqa: S607
            capture_output=True,
            text=True,
            timeout=90,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return UNREACHABLE, f"could not run docker: {exc}"
    if proc.returncode == 0:
        return OK, "manifest found"
    stderr = (proc.stderr or "").strip()
    # A rate-limited or auth-gated registry says nothing about whether the image
    # still exists — reporting that as "dead" would send us deleting live services.
    if any(marker in stderr.lower() for marker in ("toomanyrequests", "rate limit", "unauthorized", "denied")):
        return UNREACHABLE, "registry rate-limited or auth-gated"
    lines = stderr.splitlines()
    return DEAD, lines[-1][:160] if lines else "manifest not found"


_MANIFEST_TYPES = ", ".join(
    f"application/vnd.{kind}+json"
    for kind in (
        "oci.image.index.v1",
        "docker.distribution.manifest.list.v2",
        "oci.image.manifest.v1",
        "docker.distribution.manifest.v2",
    )
)


def _registry(client: httpx.Client, method: str, host: str, repo: str, path: str) -> httpx.Response:
    """One anonymous read from a registry, with the token its 401 asks for."""
    url, headers = f"https://{host}/v2/{repo}/{path}", {"Accept": _MANIFEST_TYPES}
    resp = client.request(method, url, headers=headers)
    if resp.status_code == 401:
        ask = dict(re.findall(r'(\w+)="([^"]*)"', resp.headers.get("www-authenticate", "")))
        params = {"service": ask.get("service", ""), "scope": f"repository:{repo}:pull"}
        token = client.get(ask.get("realm", ""), params=params).raise_for_status().json()["token"]
        resp = client.request(method, url, headers=headers | {"Authorization": f"Bearer {token}"})
    return resp.raise_for_status()


def newest_like(tag: str, tags: list[str]) -> str:
    """The highest of ``tags`` that differs from ``tag`` in its numbers only.

    ``6.27.0-r1`` can move to ``6.27.0-r2``, and ``1.42.0-alpine`` never to
    ``1.43.0`` or ``1.43.0-rc1``: those are other builds.
    """

    def numbers(t: str) -> list[int]:
        return [int(n) for n in re.findall(r"\d+", t)]

    shape = re.sub(r"\d+", "#", tag)
    return max((t for t in [tag, *tags] if re.sub(r"\d+", "#", t) == shape), key=numbers)


def check_pin(client: httpx.Client, image: str) -> tuple[str, str]:
    """Is there a newer build than this ``repo:tag@sha256:...`` pin?"""
    name, _, digest = image.partition("@")
    repo, _, tag = name.rpartition(":")
    if not digest or not repo:
        return SKIPPED, "not pinned by tag and digest"
    host, _, rest = repo.partition("/")
    if "." not in host:
        host, rest = "registry-1.docker.io", repo
    try:
        if re.search(r"\d+\.\d+", tag):
            tags: list[str] = []
            path = "tags/list?n=1000"
            while path:
                resp = _registry(client, "GET", host, rest, path)
                tags += resp.json().get("tags") or []
                more = re.search(r"<[^>]*/(tags/list\?[^>]+)>", resp.headers.get("link", ""))
                path = more[1] if more else ""
            newest = newest_like(tag, tags)
            return (OK, "newest version") if newest == tag else (OUTDATED, f"{newest} is out")
        now = _registry(client, "HEAD", host, rest, f"manifests/{tag}").headers.get("docker-content-digest")
    except (httpx.HTTPError, ValueError, KeyError) as exc:
        return UNREACHABLE, f"could not ask the registry for newer builds: {type(exc).__name__}"
    if not now:
        return UNREACHABLE, "the registry gave no digest"
    return (OK, "newest build") if now == digest else (OUTDATED, f"`{tag}` is now another build, {now}")


#: Docker's default variant for a bare ``linux/arm``.
_ARM_DEFAULT_VARIANT = 7


def normalise_platform(platform: str) -> str | tuple[str, int] | None:
    """``linux/amd64`` -> ``amd64``; ``linux/arm64/v8`` -> ``arm64``; ``linux/arm/v6`` -> ``("arm", 6)``.

    32-bit ARM keeps its variant because compatibility is directional: a v7
    board runs v5 and v6 builds, but a Pi Zero (v6) cannot run a v7 build.
    arm64 has one variant in practice (v8), so it folds. Anything else (386,
    riscv64, windows) is None: no catalog entry declares it.
    """
    parts = str(platform).strip().lower().split("/")
    if len(parts) < 2 or parts[0] != "linux":
        return None
    arch, variant = parts[1], (parts[2] if len(parts) > 2 else "")
    if arch in ("amd64", "arm64"):
        return arch
    if arch == "arm":
        digits = variant.lstrip("v")
        return ("arm", int(digits) if digits.isdigit() else _ARM_DEFAULT_VARIANT)
    return None


def platform_family(platform: str) -> str | None:
    """The family alone: ``linux/arm/v7`` -> ``arm``. What ``image_by_arch`` is keyed on."""
    n = normalise_platform(platform)
    return n if isinstance(n, str) else (n[0] if n else None)


def describe_platform(p: str | tuple[str, int]) -> str:
    return p if isinstance(p, str) else f"{p[0]}/v{p[1]}"


def covers(published: set, declared: str | tuple[str, int]) -> bool:
    """Does a published build run on a machine the declaration promises?"""
    if isinstance(declared, str):
        return declared in published
    fam, want = declared
    return any(isinstance(p, tuple) and p[0] == fam and p[1] <= want for p in published)


def published_platforms(image: str) -> tuple[str, set, str]:
    """Return normalized platforms for the weekly liveness check."""
    status, children, detail = published_manifests(image)
    return status, set(children), detail


def published_manifests(image: str) -> tuple[str, dict, str]:
    """Map each published platform to every distinct immutable child digest."""
    image = digest_only(image)
    try:
        proc = subprocess.run(  # noqa: S603
            ["docker", "manifest", "inspect", "-v", "--", image],  # noqa: S607
            capture_output=True,
            text=True,
            timeout=45,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return UNREACHABLE, {}, f"could not run docker: {exc}"
    if proc.returncode != 0:
        stderr = (proc.stderr or "").strip()
        low = stderr.lower()
        if any(marker in low for marker in ("toomanyrequests", "rate limit", "unauthorized", "denied")):
            return UNREACHABLE, {}, "registry rate-limited or auth-gated"
        # Only a registry that positively says "no such manifest" is a dead image.
        # Any other failure (DNS, a proxy, a daemon hiccup) is "could not tell":
        # a DEAD here raises the weekly problem count, and crying wolf is how the
        # report gets ignored the week it is right.
        if any(marker in low for marker in ("manifest unknown", "not found", "no such manifest", "does not exist")):
            return DEAD, {}, "manifest not found"
        last = stderr.splitlines()[-1][:160] if stderr else "docker manifest inspect failed"
        return UNREACHABLE, {}, last
    try:
        data = json.loads(proc.stdout or "null")
    except ValueError:
        return UNREACHABLE, {}, "unparseable manifest output"
    entries = data if isinstance(data, list) else [data]
    published: dict = {}
    for entry in entries:
        platform = ((entry or {}).get("Descriptor") or {}).get("platform") or {}
        if platform.get("os") in (None, "unknown") or platform.get("architecture") in (None, "unknown"):
            continue  # attestation blobs carry os/arch "unknown"
        text = f"{platform.get('os')}/{platform.get('architecture')}"
        if platform.get("variant"):
            text += f"/{platform['variant']}"
        norm = normalise_platform(text)
        if norm:
            digest = entry["Descriptor"].get("digest")
            digests = published.setdefault(norm, [])
            if digest not in digests:
                digests.append(digest)
    return OK, {norm: tuple(digests) for norm, digests in published.items()}, ""


def check_platforms(svc: dict) -> list[Finding]:
    """Does every platform the entry declares have a build behind it?

    A declared ``linux/arm64`` with no arm64 build is a promise an ARM user
    acts on: the deploy goes through and the container dies with "exec format
    error". That is a catalog error, so it is reported as DEAD (a problem), not
    as a warning. Coverage comes from the image's own manifest or from an
    ``image_by_arch`` override for that family, whose image must itself exist.
    """
    slug = svc["slug"]
    docker = svc.get("docker") or {}
    image = docker.get("image") or ""
    declared = {n for n in (normalise_platform(p) for p in docker.get("platforms") or []) if n}
    if not image or not declared:
        return []
    status, published, detail = published_platforms(image)
    if status != OK:
        return [Finding(slug, "platforms", image, status, detail)]
    findings: list[Finding] = []
    # An override covers its whole family: the tag is a separate single-arch image
    # whose label lies (that is why it exists), so its variant cannot be read.
    override_ok: set[str] = set()
    override_unknown: set[str] = set()
    for family, override in (docker.get("image_by_arch") or {}).items():
        o_status, _o_published, o_detail = published_platforms(str(override))
        if o_status == OK:
            override_ok.add(family)
        else:
            if o_status == UNREACHABLE:
                override_unknown.add(family)
            findings.append(Finding(slug, "platforms", str(override), o_status, f"image_by_arch[{family}]: {o_detail}"))

    def _family(d: str | tuple[str, int]) -> str:
        return d if isinstance(d, str) else d[0]

    missing = sorted(
        describe_platform(d)
        for d in declared
        if not covers(published, d) and _family(d) not in override_ok and _family(d) not in override_unknown
    )
    if missing:
        have = ", ".join(sorted(describe_platform(p) for p in published)) or "nothing"
        findings.append(
            Finding(slug, "platforms", image, DEAD, f"declares {', '.join(missing)} but the registry publishes {have}")
        )
    elif not findings:
        have = ", ".join(sorted(describe_platform(p) for p in published))
        findings.append(Finding(slug, "platforms", image, OK, f"published: {have}"))
    return findings


def load_services(services_dir: Path) -> tuple[list[dict], list[Finding]]:
    """Load every service YAML, sorted by slug.

    Returns the services AND a finding per file that could not be read. A file
    that fails to parse was previously only a stderr warning, so a catalog with
    a broken YAML silently checked fewer services and still reported "All good"
    — the one case where the report is confidently wrong. An unparseable
    catalog file is a real defect, so it is surfaced as a problem.
    """
    services = []
    errors: list[Finding] = []
    for path in sorted(services_dir.rglob("*.y*ml")):
        # _schema.yml, _ratings.yml and the translations in _i18n/ are not entries.
        if any(part.startswith("_") for part in path.relative_to(services_dir).parts):
            continue
        try:
            data = yaml.safe_load(path.read_text())
        except (yaml.YAMLError, OSError) as exc:
            # Flattened: a YAML error spans several lines, and a raw newline
            # inside a markdown table cell breaks the rest of the table.
            reason = " ".join(str(exc).split())
            errors.append(Finding(path.stem, "catalog", str(path), DEAD, f"could not parse: {reason[:160]}"))
            continue
        if isinstance(data, dict) and data.get("slug"):
            services.append(data)
        else:
            errors.append(Finding(path.stem, "catalog", str(path), DEAD, "no slug — not a valid service definition"))
    return sorted(services, key=lambda s: s["slug"]), errors


def registrable_domain(host: str) -> str:
    """Last two labels of a hostname, with any www. prefix dropped.

    Not a public-suffix parse -- every domain in this catalog is a simple
    two-label one (provider.com, provider.io, provider.network), and pulling in
    a suffix list for a weekly report is not worth the dependency. If a co.uk
    provider ever lands in the catalog this gets stricter, not looser: two
    labels would call sibling.co.uk domains "the same", which errs toward NOT
    claiming a resurrection.
    """
    labels = host.lower().lstrip(".").removeprefix("www.").split(".")
    return ".".join(labels[-2:])


#: A dead entry whose site still answers can carry the date a human last
#: confirmed the programme is gone. The weekly report stops asking for that
#: long; after it, it asks again, because a site that stays up for a year
#: deserves a second look (Bytebenefit ran ~5 months while the catalog said dead).
ACK_FIELD = "resurrection_checked"
ACK_TTL_DAYS = 365


def acknowledged_dead(svc: dict, today: date | None = None) -> date | None:
    """The date a human last confirmed "site up, programme gone", if it still counts.

    None when the field is absent, not an ISO date, or older than ACK_TTL_DAYS.
    A malformed value is treated as absent rather than trusted: a typo must not
    silence the one check that catches a resurrection.
    """
    raw = str(svc.get(ACK_FIELD) or "")
    # The dashed shape only: date.fromisoformat also accepts 20260921, which
    # is how a YAML author writes an integer, not a date they checked.
    if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", raw):
        return None
    try:
        checked = date.fromisoformat(raw)
    except ValueError:
        return None
    # A future date would silence the check until it arrives; a typo in the
    # year must not buy a decade of quiet.
    age_days = ((today or date.today()) - checked).days
    if not 0 <= age_days <= ACK_TTL_DAYS:
        return None
    return checked


def check_resurrection(client: httpx.Client, svc: dict) -> list[Finding]:
    """Probe a dead/dropped service's website for signs of life.

    The old behaviour skipped these entirely, which made liveness structurally
    blind to dead->alive: Bytebenefit ran for ~5 months at bytebenefit.io while
    the catalog said dead, because only the parked .com had been checked and
    nothing ever looked again.

    Only a live answer on the service's OWN registrable domain counts. A 200
    that lands on a different domain is what a parked domain looks like --
    bytebenefit.com answers 200 today by redirecting to the atom.com
    marketplace -- so it must never be claimed as a resurrection. And a finding
    is a prompt to a human, never an automatic status flip: this script does
    not write catalog files, because reviving is a judgment call.
    """
    slug = svc["slug"]
    website = svc.get("website", "") or ""
    if not website:
        return [Finding(slug, "website", "", SKIPPED, f"status: {svc['status']}, no website recorded")]
    try:
        resp = client.get(website)
    except httpx.HTTPError as exc:
        # Unreachable is CONSISTENT with dead -- not worth a weekly report row.
        return [Finding(slug, "website", website, SKIPPED, f"still dead as recorded ({type(exc).__name__})")]

    if classify_status(resp.status_code) != OK:
        return [Finding(slug, "website", website, SKIPPED, f"still dead as recorded (HTTP {resp.status_code})")]

    final = str(resp.url)
    if registrable_domain(urlparse(final).hostname or "") != registrable_domain(urlparse(website).hostname or ""):
        # Alive-but-elsewhere is exactly what a domain-marketplace lander does.
        return [
            Finding(
                slug,
                "website",
                website,
                SKIPPED,
                f"answers but lands on a different domain ({final}) -- a parked/sold domain, not a resurrection",
            )
        ]

    checked = acknowledged_dead(svc)
    if checked is not None:
        # A human already looked: the site is up, the programme is not. Say so
        # in the skipped section, with the date, instead of asking every week.
        return [
            Finding(
                slug,
                "website",
                website,
                SKIPPED,
                f"site answers HTTP {resp.status_code} on its own domain, but a hand check on {checked.isoformat()} "
                f"confirmed the programme is gone ({ACK_FIELD}); asked again after {ACK_TTL_DAYS} days",
            )
        ]

    return [
        Finding(
            slug,
            "resurrection",
            website,
            RESURRECTED,
            f"catalog says {svc['status']}, but the site answers HTTP {resp.status_code} on its own domain "
            f"({final}) -- verify by hand and revive the entry, or record the hand check as "
            f"{ACK_FIELD}: YYYY-MM-DD if it is still dead (status is never flipped automatically)",
        )
    ]


def check_service(client: httpx.Client, svc: dict, *, check_images: bool) -> list[Finding]:
    slug = svc["slug"]
    findings: list[Finding] = []

    # DEAD services get exactly one cheap probe: are they still gone? Their
    # referral links and images stay unchecked -- that noise is what the
    # maintainer already acted on. DROPPED is different: it means "evaluated
    # and rejected on judgment" (shady, rebranded, dev-mode-only), so those
    # sites being alive is expected -- gaganode answers 200 today -- and
    # probing them would put the same non-finding in the issue every week.
    if svc.get("status") == "dropped":
        return [Finding(slug, "website", svc.get("website", ""), SKIPPED, "status: dropped (rejected on judgment)")]
    if svc.get("status") == "dead":
        return check_resurrection(client, svc)

    website = svc.get("website", "") or ""
    status, detail = check_url(client, website)
    findings.append(Finding(slug, "website", website, status, detail))

    signup = ((svc.get("referral") or {}).get("signup_url")) or ""
    if signup:
        code = str((svc.get("referral") or {}).get("code") or "")
        status, detail = check_url(client, signup)
        if status == OK:
            try:
                final = str(client.head(signup).url)
                if code and code in final:
                    # The registry makes the POSITIVE case conclusive: the
                    # recorded code is still visible where the provider reads
                    # it. (Its absence still proves nothing -- session-capture
                    # redirects hide a working code -- so only this direction
                    # upgrades the verdict.)
                    detail += " (referral code visible after redirect)"
                elif referral_code_lost(signup, final):
                    # Inconclusive, not dead: a site that captures the code into
                    # the session and redirects to a clean URL is indistinguishable
                    # from one that dropped it. Verified against ProxyLite, where
                    # this exact shape is a WORKING referral link.
                    status, detail = (
                        UNREACHABLE,
                        f"referral code not visible after redirect -> {final} (verify manually)",
                    )
            except httpx.HTTPError:
                pass
        findings.append(Finding(slug, "referral", signup, status, detail))

    if check_images:
        image = ((svc.get("docker") or {}).get("image")) or ""
        status, detail = check_image(image)
        findings.append(Finding(slug, "image", image, status, detail))
        findings.extend(check_platforms(svc))
        for pin in filter(None, [image, *((svc.get("docker") or {}).get("image_by_arch") or {}).values()]):
            status, detail = check_pin(client, str(pin))
            findings.append(Finding(slug, "pin", str(pin).partition("@")[0], status, detail))

    return findings


# One legend, rendered by every report shape so the two can never drift apart.
_LEGEND = "_`unreachable` means we could not tell -- a transient provider outage, a registry rate-limit, or a referral link that redirected somewhere its code is no longer visible (which is also what a working session-capture link looks like). Reported, but not counted as a problem. `dead` means the reference answered with a client error, or a catalog file could not be read. `resurrected` means a service the catalog marks dead/dropped answered alive on its own domain -- verify by hand; nothing is flipped automatically. `outdated` means the registry has a newer build than the one pinned._"


def build_report(findings: list[Finding]) -> str:
    problems = [f for f in findings if f.is_problem]
    unknown = [f for f in findings if f.is_inconclusive]
    checked = len({f.slug for f in findings})
    lines = ["# Catalog liveness report", ""]

    def _unknown_section() -> list[str]:
        if not unknown:
            return []
        out = [
            "## Could not verify (not necessarily broken)",
            "",
            "| Service | What | Detail | Target |",
            "|---|---|---|---|",
        ]
        out += [f"| `{f.slug}` | {f.kind} | {f.detail} | {f.target} |" for f in unknown]
        return out + [""]

    if not problems:
        lines += [f"All good — {checked} services checked, no dead references."]
        if unknown:
            lines += ["", f"{len(unknown)} check(s) were inconclusive and are listed below.", ""]
            lines += _unknown_section()
            # The legend belongs here too: an all-inconclusive run is exactly when
            # a reader needs to know that "unreachable" is not "broken".
            lines += [_LEGEND]
        return "\n".join(lines)

    lines += [f"**{len(problems)} problem(s)** across {checked} services checked.", ""]

    broken_yaml = [f for f in problems if f.kind == "catalog"]
    if broken_yaml:
        # First: if the catalog itself won't parse, every other number here is
        # computed over an incomplete set and can't be trusted.
        lines += ["## Catalog files that could not be read", "", "| File | Detail |", "|---|---|"]
        lines += [f"| `{f.target}` | {f.detail} |" for f in broken_yaml]
        lines += [""]

    referral = [f for f in problems if f.kind == "referral"]
    if referral:
        # Called out first and explicitly: these are lost signups, not just broken links.
        lines += ["## Referral links (lost revenue)", "", "| Service | Status | Detail | URL |", "|---|---|---|---|"]
        lines += [f"| `{f.slug}` | {f.status} | {f.detail} | {f.target} |" for f in referral]
        lines += [""]

    resurrected = [f for f in problems if f.kind == "resurrection"]
    if resurrected:
        lines += [
            "## Possibly resurrected (catalog says dead, site answers)",
            "",
            "Verify by hand before touching the catalog -- a parked domain can answer "
            "too, and this check only claims same-domain life. Status is never flipped "
            "automatically.",
            "",
            "| Service | Detail | URL |",
            "|---|---|---|",
        ]
        lines += [f"| `{f.slug}` | {f.detail} | {f.target} |" for f in resurrected]
        lines += [""]

    outdated: dict[tuple[str, str], list[str]] = {}
    for f in problems:
        if f.kind == "pin":
            outdated.setdefault((f.target, f.detail), []).append(f"`{f.slug}`")
    if outdated:
        lines += [
            "## Images with a newer build",
            "",
            "Test the new build, then move the tag and the digest in the service file and in every "
            "copy: `tests/test_image_pins.py` names the ones that were left.",
            "",
            "| Pinned | Newer | Services |",
            "|---|---|---|",
        ]
        lines += [f"| `{image}` | {detail} | {', '.join(slugs)} |" for (image, detail), slugs in outdated.items()]
        lines += [""]

    rest = [f for f in problems if f.kind not in ("referral", "catalog", "resurrection", "pin")]
    if rest:
        lines += [
            "## Websites and images",
            "",
            "| Service | What | Status | Detail | Target |",
            "|---|---|---|---|---|",
        ]
        lines += [f"| `{f.slug}` | {f.kind} | {f.status} | {f.detail} | {f.target} |" for f in rest]
        lines += [""]

    lines += _unknown_section()

    lines += [_LEGEND]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--services-dir", default="services", type=Path)
    parser.add_argument("--timeout", default=20.0, type=float)
    parser.add_argument("--skip-images", action="store_true", help="skip registry checks (no docker available)")
    parser.add_argument("--output", type=Path, help="also write the report here")
    args = parser.parse_args()

    if not args.services_dir.is_dir():
        print(f"services dir not found: {args.services_dir}", file=sys.stderr)
        return 2

    services, parse_errors = load_services(args.services_dir)
    if not services:
        print("no services found — refusing to report an empty catalog as healthy", file=sys.stderr)
        return 2

    findings: list[Finding] = list(parse_errors)
    headers = {"User-Agent": _UA}
    with httpx.Client(follow_redirects=True, timeout=args.timeout, headers=headers) as client:
        for svc in services:
            findings.extend(check_service(client, svc, check_images=not args.skip_images))

    report = build_report(findings)
    print(report)
    if args.output:
        args.output.write_text(report)
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as fh:
            fh.write(report + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
