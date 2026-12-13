"""The compact (stacked) tables keep their column headers for screen readers.

display:none on a <thead> drops the headers from the accessibility tree, and
the data-label text the stacked rows show does not put them back. The fleet,
payout and service breakdown tables stack under 1100 px and 768 px, so their
heads are hidden from sight only, like .es-table and .s-table.stack.
"""

from __future__ import annotations

import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[1]
CSS = (ROOT / "app/static/css/style.css").read_text(encoding="utf-8")


def _rules(css: str) -> list[tuple[list[str], str]]:
    """(selector parts, body) of every rule, media queries included."""
    css = re.sub(r"/\*.*?\*/", "", css, flags=re.S)
    return [
        ([part.strip() for part in selectors.split(",")], body)
        for selectors, body in re.findall(r"([^{}]+)\{([^{}]*)\}", css)
    ]


def _media_block(css: str, query: str) -> list[str]:
    """The text of every @media block with this exact query."""
    css = re.sub(r"/\*.*?\*/", "", css, flags=re.S)
    blocks = []
    for m in re.finditer(r"@media\s*" + re.escape(query) + r"\s*\{", css):
        depth, i = 1, m.end()
        while depth:
            depth += {"{": 1, "}": -1}.get(css[i], 0)
            i += 1
        blocks.append(css[m.end() : i - 1])
    assert blocks, query
    return blocks


def _thead_display_none(css: str) -> list[str]:
    return [
        part
        for parts, body in _rules(css)
        for part in parts
        if re.search(r"\bthead$", part) and re.search(r"display\s*:\s*none", body)
    ]


def test_no_table_head_is_hidden_with_display_none():
    assert _thead_display_none(CSS) == []


def test_the_stacked_tables_hide_their_head_from_sight_only():
    for table in (".fleet-table", ".payout-table", ".breakdown-table"):
        bodies = [
            body
            for parts, body in _rules(CSS)
            if any(table in part and part.endswith("thead") for part in parts)
            and "position: absolute" in body
            and "clip:" in body
        ]
        assert bodies, table


def test_tidy_fleet_tables_keep_a_visible_head_down_to_768px():
    """.fleet-table.tidy keeps a visible header row between 769 and 1100 px,
    so the 1100 px sr-only rule for the other fleet tables must not reach it."""
    for block in _media_block(CSS, "(max-width: 1100px)"):
        for parts, body in _rules(block):
            if "position: absolute" in body:
                assert ".fleet-table thead" not in parts, parts


def test_the_guard_catches_a_planted_display_none():
    planted = CSS + "\n@media (max-width: 640px) {\n  .x, .payout-table thead { display:none; }\n}\n"
    assert set(_thead_display_none(planted)) - set(_thead_display_none(CSS)) == {".payout-table thead"}
