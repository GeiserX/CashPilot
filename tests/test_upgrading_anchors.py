"""Every link into a section of UPGRADING.md lands on a heading that exists.

A section's anchor is its heading, so renaming a heading breaks every link to
it without a word from the Markdown renderer.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
#: The whole fragment, up to the character that ends the link, so a valid
#: anchor with something stuck to it still fails.
LINK_RE = re.compile(r"upgrading\.md#([^\s)\]>\"'`]+)", re.IGNORECASE)


def _github_anchor(heading: str) -> str:
    """The id GitHub gives a heading: lower case, punctuation dropped, spaces as hyphens."""
    return re.sub(r"[^\w\- ]", "", heading.strip().lower()).replace(" ", "-")


def _headings(text: str) -> list[str]:
    """The ATX headings of a Markdown text, leaving out lines inside fenced code."""
    found, fence = [], None
    for line in text.splitlines():
        marker = re.match(r" {0,3}(`{3,}|~{3,})", line)
        if marker:
            if fence is None:
                fence = marker.group(1)
            elif marker.group(1)[0] == fence[0] and len(marker.group(1)) >= len(fence):
                fence = None
            continue
        if fence is None and (m := re.match(r" {0,3}#{1,6} +(.+?)(?: +#+)? *$", line)):
            found.append(m.group(1))
    return found


def _anchors() -> set[str]:
    # The manual includes the root file verbatim, so both URLs share its headings.
    assert '--8<-- "UPGRADING.md"' in (ROOT / "docs" / "upgrading.md").read_text(encoding="utf-8")
    return {_github_anchor(h) for h in _headings((ROOT / "UPGRADING.md").read_text(encoding="utf-8"))}


def _links() -> list[tuple[str, str]]:
    files = [ROOT / "README.md", *sorted((ROOT / "docs").rglob("*.md")), *sorted((ROOT / "app").rglob("*.py"))]
    found = []
    for path in files:
        for anchor in LINK_RE.findall(path.read_text(encoding="utf-8")):
            found.append((str(path.relative_to(ROOT)), anchor))
    return found


def test_the_links_are_found():
    assert any(path == "docs/guides/onocoy.md" for path, _ in _links())


@pytest.mark.parametrize(("path", "anchor"), _links())
def test_each_link_lands_on_a_heading(path, anchor):
    assert anchor in _anchors(), f"{path} links upgrading.md#{anchor}, which no heading has"


def test_the_anchor_rule_matches_github():
    assert _github_anchor("After 3.0.1: move the socket proxy to sockguard 2.4.10") == (
        "after-301-move-the-socket-proxy-to-sockguard-2410"
    )
    assert _github_anchor("After 3.0.1: the read-only key and metrics work from `.env`") == (
        "after-301-the-read-only-key-and-metrics-work-from-env"
    )


def test_a_comment_inside_fenced_code_is_no_heading():
    text = "# Before\n\n```sh\n# After\nrun\n```\n\n~~~\n# Also code\n~~~\n## Real one\n"
    assert _headings(text) == ["Before", "Real one"]


def test_a_fragment_is_read_to_the_end_of_the_link():
    text = "[a](../upgrading.md#after-301-the-read-only-key-and-metrics-work-from-env.obsolete) <UPGRADING.md#x-y>"
    assert LINK_RE.findall(text) == ["after-301-the-read-only-key-and-metrics-work-from-env.obsolete", "x-y"]
    assert "after-301-the-read-only-key-and-metrics-work-from-env.obsolete" not in _anchors()
