"""A list directly under a line of text is a list on GitHub, and one run-together
paragraph on the docs site: Python-Markdown needs an empty line before it."""

from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ITEM = re.compile(r" {0,3}([-*+]|\d+\.) ")
FENCE = re.compile(r"\s*(`{3,}|~{3,})")
# A line that starts like this is no plain paragraph line.
NOT_TEXT = (" ", "\t", "#", "|", "<", ">", "!!!", "???")


def run_together(text: str) -> list[int]:
    """The line numbers of list items that the docs site glues to the line above."""
    if text.startswith("---\n"):
        front = text.index("\n---\n", 3) + 5
        text = "\n" * text[:front].count("\n") + text[front:]
    found, fence, above = [], "", ""
    for number, line in enumerate(text.splitlines(), 1):
        if mark := FENCE.match(line):
            if not fence:
                fence = mark[1]
            elif mark[1].startswith(fence):
                fence = ""
        elif (
            not fence
            and ITEM.match(line)
            and above.strip()
            and not ITEM.match(above)
            and not above.startswith(NOT_TEXT)
        ):
            found.append(number)
        above = line
    return found


def test_a_list_under_text_is_found():
    assert run_together("Do this:\n1. One\n2. Two\n") == [2]
    assert run_together("**Ports.**\n- One\n") == [2]


def test_real_lists_and_code_are_left_alone():
    assert run_together("Do this:\n\n1. One\n   more\n2. Two\n") == []
    assert run_together("```yaml\nports:\n- 80\n```\n") == []
    assert run_together("---\nhide:\n- navigation\n---\nText\n") == []


def test_no_page_of_the_docs_site_runs_a_list_together():
    pages = [ROOT / "UPGRADING.md", *sorted((ROOT / "docs").rglob("*.md"))]
    assert len(pages) > 50
    wrong = [
        f"{page.relative_to(ROOT)}:{line}" for page in pages for line in run_together(page.read_text(encoding="utf-8"))
    ]
    assert not wrong, f"put an empty line before these lists: {wrong}"
