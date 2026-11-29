"""A guide's Requirements table must not contradict the catalog on the IP type.

The guides are written by hand, so nothing regenerates their Requirements
table when a service file changes. Traffmonetizer's guide kept
"Residential IP | No" after its catalog entry learned that the terms allow
only a residential IP. This test reads the Yes or No that a guide's table
starts with and compares it with requirements.residential_ip.
"""

from __future__ import annotations

import pathlib
import re

import pytest

from app import catalog

GUIDES = pathlib.Path(__file__).resolve().parents[1] / "docs" / "guides"
ROW = re.compile(r"^\| Residential IP(?: required)? \| (Yes|No)\b", re.M)


def _cases() -> list[tuple[str, bool, str]]:
    cases = []
    for svc in catalog.load_services():
        residential = (svc.get("requirements") or {}).get("residential_ip")
        guide = GUIDES / f"{svc['slug']}.md"
        if residential is None or not guide.is_file():
            continue
        match = ROW.search(guide.read_text(encoding="utf-8"))
        if match:
            cases.append((svc["slug"], bool(residential), match.group(1)))
    return cases


CASES = _cases()


def test_the_check_reads_some_guides() -> None:
    # A regex that matched nothing would pass every case below.
    assert len(CASES) > 20


@pytest.mark.parametrize(("slug", "residential", "said"), CASES, ids=[c[0] for c in CASES])
def test_guide_says_what_the_catalog_says(slug: str, residential: bool, said: str) -> None:
    assert (said == "Yes") == residential, (
        f"docs/guides/{slug}.md says 'Residential IP | {said}', but the catalog has residential_ip: {residential}"
    )


def test_traffmonetizer_migration_redeploys_only_on_residential_workers() -> None:
    guide = (GUIDES / "traffmonetizer.md").read_text(encoding="utf-8")
    migration = guide.split("## Domain move", 1)[1].split("## Requirements", 1)[0]
    assert "Do not run Traffmonetizer on a VPS or a server." in migration
    assert "remove the container" in migration.lower()
    assert "Redeploy only on residential workers." in migration


def test_traffmonetizer_earnings_does_not_suggest_cellular() -> None:
    guide = (GUIDES / "traffmonetizer.md").read_text(encoding="utf-8")
    earnings = guide.split("## Earning Estimates", 1)[1].split("## Cashing out", 1)[0]
    assert "cellular" not in earnings.lower()
    assert "mobile data" not in earnings.lower()
    assert "residential IP" in earnings
