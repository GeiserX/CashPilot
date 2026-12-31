"""Every claim about another project on docs/comparison.md and docs/security.md links to a fixed commit.

The comparison page describes other people's code. A link to ``/blob/main/``
moves under the reader: a month later the cited line says something else and
the page looks wrong, or worse, looks right by accident. So every GitHub file
or tree link to a repository outside GeiserX must name a full 40-character
commit, and the page must state the date it was checked.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
PAGE = ROOT / "docs" / "comparison.md"
#: Pages that cite other projects' code: the comparison and the security scorecard.
CITING_PAGES = [PAGE, ROOT / "docs" / "security.md"]

_LINK = re.compile(
    r"https://(?:github\.com/([^/\s)]+)/([^/\s)]+)/(?:blob|tree|raw)|raw\.githubusercontent\.com/([^/\s)]+)/([^/\s)]+))"
    r"/([^/\s)#?]+)"
)
_SHA = re.compile(r"[0-9a-f]{40}")


def unpinned_links(text: str) -> list[str]:
    """GitHub blob, tree and raw links to other owners whose ref is not a full commit SHA."""
    return [
        m.group(0)
        for m in _LINK.finditer(text)
        if (m.group(1) or m.group(3)).lower() != "geiserx" and not _SHA.fullmatch(m.group(5))
    ]


@pytest.mark.parametrize("page", CITING_PAGES, ids=lambda p: p.name)
def test_every_external_source_link_is_pinned_to_a_commit(page):
    text = page.read_text(encoding="utf-8")
    assert _LINK.search(text), "the page cites no GitHub sources at all; the pattern is broken"
    assert unpinned_links(text) == []


def test_the_page_states_when_it_was_checked():
    assert re.search(r"checked every project on \d{4}-\d{2}-\d{2}", PAGE.read_text(encoding="utf-8"))


def test_the_check_catches_a_branch_link():
    sample = (
        "https://github.com/MRColorR/money4band/blob/main/README.md "
        "https://github.com/XternA/income-generator/tree/65e900dcd4342ba011b7093e9800d300804c2f2e "
        "https://github.com/GeiserX/CashPilot/blob/main/app/main.py "
        "https://raw.githubusercontent.com/engageub/InternetIncome/main/internetIncome.sh "
        "https://github.com/engageub/InternetIncome/raw/main/internetIncome.sh "
        "https://raw.githubusercontent.com/engageub/InternetIncome/db9338ab5a77539db8420476742af647b6cf82e5/internetIncome.sh"
    )
    assert unpinned_links(sample) == [
        "https://github.com/MRColorR/money4band/blob/main",
        "https://raw.githubusercontent.com/engageub/InternetIncome/main",
        "https://github.com/engageub/InternetIncome/raw/main",
    ]


def _side_by_side_rows() -> tuple[list[str], dict[str, list[str]]]:
    """The header cells and the rows of the side-by-side table, by first cell."""
    text = PAGE.read_text(encoding="utf-8")
    section = text.split("## Side by side", 1)[1].split("\n### ", 1)[0]
    lines = [line for line in section.splitlines() if line.startswith("|")]
    split = [[cell.strip() for cell in line.strip().strip("|").split(" | ")] for line in lines]
    header, _rule, *body = split
    return header, {row[0]: row for row in body}


def test_every_row_has_a_cell_for_every_project():
    header, rows = _side_by_side_rows()
    assert "CashFactory" in header and "IGM" in header
    for name, row in rows.items():
        assert len(row) == len(header), f"row {name!r} has {len(row)} cells for {len(header)} columns"


def test_the_table_says_which_dead_providers_each_project_still_starts():
    header, rows = _side_by_side_rows()
    dead = next((row for name, row in rows.items() if name.startswith("Dead providers")), None)
    assert dead is not None, "the dead-provider row is gone"
    # Every other project still started IPRoyal Pawns when we checked, so each
    # rival's cell must name it; CashPilotClub's must not claim to start any.
    for column, cell in zip(header[2:], dead[2:], strict=True):
        assert "Pawns" in cell, f"{column}: the dead-provider cell does not name Pawns"
    assert dead[1].startswith("None")


def test_the_page_does_not_claim_to_be_the_only_one_with_lan_isolation():
    # IGM 3.0.0-beta.10 turns IGM Guard on for fresh installs, so this was false.
    assert "the only one here that keeps earner containers off your LAN" not in PAGE.read_text(encoding="utf-8")
