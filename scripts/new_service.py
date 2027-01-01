"""Start a new catalog entry with one command.

    python scripts/new_service.py <category> <slug> --name "Provider" [--image REF]

writes three files:

    services/<category>/<slug>.yml   every field a new entry needs, with
                                     TODO(scaffold) where a fact goes
    docs/guides/<slug>.md            the guide stub (scripts/new_service_stub.py)
    tests/test_service_<slug>.py     a test that holds the entry to the intake
                                     rules (scripts/check_catalog_intake.py)

The YAML loads as it is, so the guide stub can be drawn from it. CI fails
until every TODO(scaffold) is gone and the intake rules pass, so a half-filled
entry cannot ship. Then run scripts/catalog_i18n.py, generate_readme_tables.py
and sync_docs_nav.py, as for any new service (CLAUDE.md, "Adding a New Service").
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CATEGORIES = ("bandwidth", "depin", "storage", "compute", "mining", "sensors")
SLUG = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*")
TODO = "TODO(scaffold)"

YAML_TEMPLATE = """\
name: {name_yaml}
slug: "{slug}"
category: {category}
# beta until the entry has run on our own fleet.
status: beta
website: https://{todo}.example
description: >
  {todo}: what the provider pays for, in plain words, and what is not proven yet.
short_description: "{todo}: one line for tables"

referral:
  # program: true needs code and signup_url (the code anchored in the link);
  # program: false when the provider runs none. Never ship a bare sign-up link
  # while a programme exists: get the code first.
  program: true
  signup_url: "https://{todo}.example/?ref=CODE"
  code: "{todo}"
  bonus:
    referrer: "{todo}"
    referee: "{todo}"

# The provider's own terms, read by a person. vm is the VM verdict:
#   refused    the terms ban virtual machines or virtualisation (quote it)
#   ambiguous  the wording could mean either (quote it, and raise it in the PR)
#   unstated   the terms do not say whether ours may run in one (quote the clause that
#              covers the way we run it, when there is one)
#   allowed    a clause names virtual machines and allows them (quote it)
terms:
  url: "https://{todo}.example/terms"
  checked: "{today}"
  vm: unstated
  # vm_quote: "the clause, word for word"

docker:
  image: "{image}"
  platforms: [{platforms}]
  env: []
  ports: []
  volumes: []
  command: ""
  network_mode: ""
{mining_block}
requirements:
  residential_ip: true
{hosting_note}  # devices_per_ip / devices_per_account: only when the provider states them
  # (0 means verified unlimited, absent means not documented).
  min_bandwidth: ""
  gpu: false
  min_storage: ""

payment:
  methods: [crypto]
  minimum_payout: "{todo}"
  currency: USD
  frequency: "On request"

earnings:
  monthly_low: 0
  monthly_high: 0
  currency: USD
  per: "device"
  notes: "{todo}: how earnings vary. Never state typical earnings."

cashout:
  method: redirect
  dashboard_url: "https://{todo}.example/dashboard"
  currency: USD
  notes: "{todo}: how to withdraw, minimum, fees and holds."

payout:
  model: internal
  notes: "{todo}"

platforms: [{app_platforms}]

disclosure:
  sells: "{todo}"
  third_party_traffic: >-
    {todo}. Open with Yes, No or Unknown and a full stop.
  data_collected: "{todo}"
  isp_risk: "{todo}"
  account_rules: "{todo}"

collector:
  type: manual
  notes: "{todo}: no collector yet."

rating:
  reviewed_on: "{today}"
  verdicts:
{verdicts}
  notes:
{notes}
"""

# A miner states the fees taken before the pool pays (app/catalog.py,
# _validate_mining), and a deployable one warns hosting users.
MINING_BLOCK = """
mining:
  dev_fee_percent: 0  # {todo}: the miner's own fee, from its README
  dev_fee_source: "https://{todo}.example/README.md"
  pool_fee_note: "{todo}: the pool's fee and the withdrawal fees"
"""
HOSTING_NOTE = """  hosting_note: >-
    {todo}: what a user on a hosting connection must check before mining.
"""

TEST_TEMPLATE = '''"""{name} meets the catalog intake rules (scripts/check_catalog_intake.py).

Written by scripts/new_service.py. Add the facts this entry must keep below:
a pinned image, a referral code anchored in its link, a VM verdict.
"""

import importlib.util
import pathlib

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]
ENTRY = ROOT / "services" / "{category}" / "{slug}.yml"

_spec = importlib.util.spec_from_file_location("check_catalog_intake", ROOT / "scripts" / "check_catalog_intake.py")
intake = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(intake)


def _entry() -> dict:
    return yaml.safe_load(ENTRY.read_text(encoding="utf-8"))


def test_{ident}_passes_every_intake_rule():
    assert "TODO(scaffold)" not in ENTRY.read_text(encoding="utf-8")
    # new=False: once admitted, the entry may be retired (CI's --base run
    # refuses a provider added as dead).
    assert intake.intake_findings(_entry(), ROOT / "docs" / "guides", new=False) == []


def test_{ident}_is_not_on_the_intake_baseline():
    assert "{slug}" not in intake.load_baseline(intake.BASELINE)
'''


def criteria() -> list[str]:
    sys.path.insert(0, str(ROOT))
    from app import ratings

    return list(ratings.criteria_keys(ratings.load_rules()))


def render_yaml(category: str, slug: str, name: str, image: str, today: str) -> str:
    keys = criteria()
    return YAML_TEMPLATE.format(
        name=name,
        # A JSON string is a YAML scalar too, so a name such as "Foo: Bar" stays one value.
        name_yaml=json.dumps(name, ensure_ascii=False),
        slug=slug,
        category=category,
        todo=TODO,
        today=today,
        image=image,
        # Which platforms the image publishes is read from its manifest
        # (docker manifest inspect), never assumed.
        platforms=f'"{TODO}: linux/amd64, linux/arm64 or both, as the image manifest lists"' if image else "",
        app_platforms="docker" if image else "",
        verdicts="\n".join(f"    {k}: unknown" for k in keys),
        notes="\n".join(f'    {k}: "{TODO}: what was searched, and what was found"' for k in keys),
        mining_block=MINING_BLOCK.format(todo=TODO) if category == "mining" else "",
        hosting_note=HOSTING_NOTE.format(todo=TODO) if category == "mining" and image else "",
    )


def render_test(category: str, slug: str, name: str) -> str:
    safe = name.replace("\\", "/").replace('"', "'")  # it lands in a docstring
    return TEST_TEMPLATE.format(name=safe, category=category, slug=slug, ident=slug.replace("-", "_"))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("category", choices=CATEGORIES)
    parser.add_argument("slug", help="lowercase words joined by hyphens, e.g. bandwidth-sharing")
    parser.add_argument("--name", required=True, help="the provider's name as users see it")
    parser.add_argument(
        "--image", default="", help="name:semver@sha256:digest, or leave out for an app or extension entry"
    )
    parser.add_argument("--root", type=Path, default=ROOT, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)

    if not SLUG.fullmatch(args.slug):
        parser.error(f"slug {args.slug!r} must be lowercase letters and digits joined by single hyphens")
    root: Path = args.root
    existing = sorted(root.glob(f"services/*/{args.slug}.yml"))
    if existing:
        parser.error(f"{existing[0].relative_to(root)} already exists")
    if args.image:
        sys.path.insert(0, str(ROOT / "scripts"))
        from check_catalog_intake import image_problem

        problem = image_problem(args.image)
        if problem:
            parser.error(problem)

    today = date.today().isoformat()
    entry = root / "services" / args.category / f"{args.slug}.yml"
    test = root / "tests" / f"test_service_{args.slug.replace('-', '_')}.py"
    guide = root / "docs" / "guides" / f"{args.slug}.md"
    for path in (test, guide):
        if path.exists():
            parser.error(f"{path.relative_to(root)} already exists")

    entry.parent.mkdir(parents=True, exist_ok=True)
    entry.write_text(render_yaml(args.category, args.slug, args.name, args.image, today), encoding="utf-8")
    test.write_text(render_test(args.category, args.slug, args.name), encoding="utf-8")
    written = [entry, test]
    if root == ROOT:
        # The guide stub reads the entry through app.catalog, which only knows
        # this checkout's services/ directory.
        subprocess.run([sys.executable, str(ROOT / "scripts" / "new_service_stub.py"), args.slug], check=True)
        written.append(guide)
    for path in written:
        print(f"Wrote {path.relative_to(root)}")
    print(
        "\nNext: fill in every TODO(scaffold) in the entry, then run\n"
        f"  python scripts/new_service_stub.py {args.slug} --force   # redraw the guide from the filled entry\n"
        "  python scripts/check_catalog_intake.py\n"
        "  python scripts/catalog_i18n.py && python scripts/generate_readme_tables.py && python scripts/sync_docs_nav.py"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
