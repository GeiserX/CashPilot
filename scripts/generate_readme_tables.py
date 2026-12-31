"""Generate the README service lists from the catalog (CashPilot-9q1).

"YAML is the single source of truth" is the rule this project is built on, and
the README service lists were the one place it was violated: hand-maintained,
so they drifted. That is not hypothetical — the README kept publishing a per-IP
device limit for weeks after the catalog dropped it for being unsourced, which
is the same wrong number in the more visible place.

Adding a service should be one file plus an optional collector. Every extra
place a contributor has to remember is a place a first-time contributor gets it
wrong, gets a review comment, and does not come back.

Run with --check in CI to fail on drift; run with no arguments to rewrite.

Only the regions between the markers are touched, so the surrounding prose,
footnotes and hand-written notes are preserved.

The same goes for every service COUNT in the README and the docs: a number
written as ``<!-- n:docker -->17<!-- /n -->`` is rewritten from the catalog.
Hand-typed counts drifted the same way the lists did; after one new service the
README still said "50 catalogued" while the guide index said 51.

The README's earner badge is a generated region too, and
docs/catalog-stats.json publishes the same numbers on the docs site, so the
website and the other clients can read one count instead of typing their own.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from app import catalog  # noqa: E402

BEGIN = "<!-- BEGIN GENERATED: {name} -->"
END = "<!-- END GENERATED: {name} -->"

# Services shown in each list. Anything broken, dead or dropped is excluded
# from the catalog loader already.
DOCKER = "docker-services"
EXTENSION = "extension-services"
GPU = "gpu-services"
MINING = "mining-services"
#: The README's earner-count badge, written from the catalog.
BADGE = "earners-badge"
#: Published on the docs site, so the website, Desktop and the other clients can
#: show the same numbers as the README instead of typing their own.
STATS_FILE = "docs/catalog-stats.json"
#: The counts the stats file publishes, by its own key names.
STATS_KEYS = {
    "earners": "live",
    "docker_one_click": "docker",
    "balance_collectors": "collectors_live",
    "active": "active",
    "beta": "beta",
    "catalogued": "catalogued",
    "retired": "retired",
}
CATEGORIES = ("bandwidth", "depin", "compute", "storage", "mining", "sensors")

#: Files whose counts are generated. The README also carries the lists above.
COUNTED_FILES = [
    "README.md",
    "docs/index.md",
    "docs/getting-started.md",
    "docs/comparison.md",
    "docs/security-defaults.md",
    "CLAUDE.md",
    "ROADMAP.md",
    *sorted(path.relative_to(ROOT).as_posix() for path in (ROOT / "docs/i18n").glob("*/getting-started.md")),
]
_COUNT = re.compile(r"<!-- n:(\w+) -->\d*<!-- /n -->")
_MARKER_FIRST = re.compile(r" {0,3}<!-- n:")


def _link(service: dict) -> str:
    url = (service.get("referral") or {}).get("signup_url") or service.get("website") or ""
    return f"[{service.get('name', service.get('slug'))}]({url})"


def _markers(service: dict) -> str:
    """Footnote markers, DERIVED from the catalog rather than hand-placed.

    A hand-placed marker is lost the first time the list is regenerated, which
    would silently delete the warning that EarnApp forbids the way CashPilot
    runs it — the most consequential sentence in this file. The same goes for
    the † that marks a service whose payouts nobody has proven yet
    (payout_unverified): the catalog text, the wizard and the guide say so, and
    the list is where a reader meets the service first.
    """
    out = ""
    if (service.get("requirements") or {}).get("container_prohibited"):
        out += " \\*"
    if service.get("payout_unverified"):
        out += " †"
    return out


def _is_dockerable(service: dict) -> bool:
    return bool((service.get("docker") or {}).get("image"))


def _is_pinned(image: str) -> bool:
    """Pinned to a digest or a version tag; no tag, or a tag naming latest, floats."""
    if "@sha256:" in image:
        return True
    tag = image.rsplit("/", 1)[-1].partition(":")[2]
    return bool(tag) and "latest" not in tag.lower()


_LABELS = {
    DOCKER: "Bandwidth, DePIN, storage and sensor earners in Docker",
    EXTENSION: "Browser extensions, apps, and self-managed nodes, tracked",
    GPU: "GPU compute, tracked",
    MINING: "Crypto mining",
}


def _live() -> list[dict]:
    return [s for s in catalog.get_services() if str(s.get("status")) in {"active", "beta"}]


def _selected(kind: str) -> list[dict]:
    services = _live()
    if kind == GPU:
        return [s for s in services if s.get("category") == "compute"]
    if kind == MINING:
        return [s for s in services if s.get("category") == "mining"]
    # Compute and mining have their own lists, so neither is counted twice.
    rest = [s for s in services if s.get("category") not in {"compute", "mining"}]
    if kind == DOCKER:
        return [s for s in rest if _is_dockerable(s)]
    return [s for s in rest if not _is_dockerable(s)]


def _line(kind: str) -> str:
    selected = sorted(_selected(kind), key=lambda s: (*catalog.priority_key(s), str(s.get("name", "")).lower()))
    return f"**{_LABELS[kind]} ({len(selected)}):** " + ", ".join(_link(s) + _markers(s) for s in selected)


def counts() -> dict[str, int]:
    """Every number the docs state about the catalog, by marker name."""
    from app.collectors import COLLECTOR_MAP

    every = catalog.get_services()
    live = _live()
    status = [str(s.get("status")) for s in every]
    mining = _selected(MINING)
    hosted_miners = sum(_is_dockerable(s) for s in mining)
    tracked_pools = sum(not _is_dockerable(s) and (s.get("collector") or {}).get("type") == "api" for s in mining)
    out = {
        "catalogued": len(every),
        "live": len(live),
        "active": status.count("active"),
        "beta": status.count("beta"),
        "retired": sum(st in {"broken", "dead", "dropped"} for st in status),
        "docker": len(_selected(DOCKER)) + hosted_miners,
        "extension": len(_selected(EXTENSION)),
        "gpu": len(_selected(GPU)),
        "mining_pools": tracked_pools,
        "manual_miners": len(mining) - hosted_miners - tracked_pools,
        "collectors": len(COLLECTOR_MAP),
        # The README pitch says how many providers' balances CashPilotClub reads.
        # A collector kept for a dead provider (IPRoyal) reads nothing a new
        # user can sign up for, so this count leaves it out.
        "collectors_live": len(COLLECTOR_MAP.keys() & {s.get("slug") for s in live}),
    }
    out["tracked"] = out["extension"] + out["gpu"] + out["mining_pools"]
    # The comparison page says how many of the run-by-the-worker images are
    # pinned and how many cannot run through a proxy; typed by hand, both went
    # wrong after the next catalog change.
    from app import proxies

    run = _selected(DOCKER) + [s for s in mining if _is_dockerable(s)]
    out["pinned"] = sum(_is_pinned(s["docker"]["image"]) for s in run)
    # The README says how many of them are pinned by digest, which a version
    # tag is not: a tag can be moved to other code, a digest cannot.
    out["digest_pinned"] = sum("@sha256:" in s["docker"]["image"] for s in run)
    out["noproxy"] = sum(proxies.refusal(s) is not None for s in run)
    # How many category groups the live earners fall into, for the README.
    out["groups"] = len({s.get("category") for s in live})
    for category in CATEGORIES:
        out[category] = sum(s.get("category") == category for s in live)
    return out


def render_counts(text: str, values: dict[str, int], name: str) -> str:
    # A line that opens with an HTML comment (after up to three spaces) is a raw
    # HTML block in CommonMark, so GitHub shows its Markdown links as literal
    # text. Put a word first.
    for number, line in enumerate(text.splitlines(), 1):
        if _MARKER_FIRST.match(line):
            raise SystemExit(f"{name}:{number}: a line must not start with a count marker; put a word before it")

    def _sub(match: re.Match) -> str:
        key = match.group(1)
        if key not in values:
            raise SystemExit(f"{name}: unknown count marker n:{key}; known: {', '.join(sorted(values))}")
        return f"<!-- n:{key} -->{values[key]}<!-- /n -->"

    return _COUNT.sub(_sub, text)


def badge(values: dict[str, int]) -> str:
    """A static shields.io badge with the live count baked in: no request to a counting service."""
    n = values["live"]
    return (
        f'<a href="#supported-services"><img alt="{n} earners" '
        f'src="https://img.shields.io/badge/earners-{n}-2ea44f?style=flat-square"></a>'
    )


def stats(values: dict[str, int]) -> str:
    """docs/catalog-stats.json. No timestamp, so it changes only when the catalog does."""
    out: dict[str, object] = {key: values[name] for key, name in STATS_KEYS.items()}
    out["categories"] = {key: values[key] for key in CATEGORIES}
    return json.dumps(out, indent=2) + "\n"


def render(readme: str, values: dict[str, int] | None = None) -> str:
    """Replace every generated region, leaving all other text untouched."""
    blocks = {BADGE: badge(values if values is not None else counts())}
    for kind in (BADGE, DOCKER, EXTENSION, GPU, MINING):
        begin, end = BEGIN.format(name=kind), END.format(name=kind)
        if begin not in readme or end not in readme:
            raise SystemExit(
                f"README is missing the {kind} markers. Add:\n  {begin}\n  {end}\n"
                "around the list so it can be generated."
            )
        head, rest = readme.split(begin, 1)
        _stale, tail = rest.split(end, 1)
        body = blocks[kind] if kind in blocks else _line(kind)
        readme = f"{head}{begin}\n{body}\n{end}{tail}"
    return readme


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if the README or docs are out of date")
    args = parser.parse_args()

    values = counts()
    stale = []
    for name in COUNTED_FILES:
        path = ROOT / name
        current = path.read_text(encoding="utf-8")
        updated = render(current, values) if name == "README.md" else current
        updated = render_counts(updated, values, name)
        if current == updated:
            continue
        stale.append(name)
        if not args.check:
            path.write_text(updated, encoding="utf-8")

    stats_path = ROOT / STATS_FILE
    published = stats(values)
    if not stats_path.is_file() or stats_path.read_text(encoding="utf-8") != published:
        stale.append(STATS_FILE)
        if not args.check:
            stats_path.write_text(published, encoding="utf-8")

    if not stale:
        print("README service lists and doc counts are up to date.")
        return 0
    if args.check:
        print(
            f"Out of date with the catalog: {', '.join(stale)}\nRun: python scripts/generate_readme_tables.py",
            file=sys.stderr,
        )
        return 1
    print(f"Regenerated: {', '.join(stale)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
