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


def _reaches_a_tidy_head(part: str) -> bool:
    """Whether a selector could match the thead of a .fleet-table.tidy: a bare
    thead or table thead, or a .fleet-table head that does not exclude .tidy."""
    m = re.fullmatch(r"(.*?)\s*\bthead", part)
    if not m:
        return False
    table = m.group(1).strip()
    if table in ("", "table", "*"):
        return True
    return ".fleet-table" in table and ":not(.tidy)" not in table


def _tidy_heads_clipped_above_768px(css: str) -> list[str]:
    return [
        part
        for block in _media_block(css, "(max-width: 1100px)")
        for parts, body in _rules(block)
        if "position: absolute" in body or "clip:" in body
        for part in parts
        if _reaches_a_tidy_head(part)
    ]


def test_tidy_fleet_tables_keep_a_visible_head_down_to_768px():
    """.fleet-table.tidy keeps a visible header row between 769 and 1100 px,
    so no sr-only clip in the 1100 px block may reach its head."""
    assert _tidy_heads_clipped_above_768px(CSS) == []


def test_the_tidy_guard_catches_any_clip_that_reaches_a_tidy_head():
    clip = "{ position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); }"
    for selector in (".fleet-table.tidy thead", ".fleet-table thead", "table thead", "thead"):
        planted = CSS + f"\n@media (max-width: 1100px) {{\n  {selector} {clip}\n}}\n"
        assert _tidy_heads_clipped_above_768px(planted) == [selector], selector
    kept = CSS + f"\n@media (max-width: 1100px) {{\n  .fleet-table:not(.tidy) thead, .payout-table thead {clip}\n}}\n"
    assert _tidy_heads_clipped_above_768px(kept) == []


def test_the_guard_catches_a_planted_display_none():
    planted = CSS + "\n@media (max-width: 640px) {\n  .x, .payout-table thead { display:none; }\n}\n"
    assert set(_thead_display_none(planted)) - set(_thead_display_none(CSS)) == {".payout-table thead"}
