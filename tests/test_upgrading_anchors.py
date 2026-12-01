"""Every link into a section of UPGRADING.md lands on a heading that exists.

A section's anchor is its heading, so renaming a heading breaks every link to
it without a word from the Markdown renderer.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
LINK_RE = re.compile(r"UPGRADING\.md#([A-Za-z0-9_-]+)")


def _github_anchor(heading: str) -> str:
    """The id GitHub gives a heading: lower case, punctuation dropped, spaces as hyphens."""
    return re.sub(r"[^\w\- ]", "", heading.strip().lower()).replace(" ", "-")


def _anchors() -> set[str]:
    text = (ROOT / "UPGRADING.md").read_text(encoding="utf-8")
    return {_github_anchor(m.group(1)) for m in re.finditer(r"^#{1,6} +(.+)$", text, re.M)}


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
    assert anchor in _anchors(), f"{path} links UPGRADING.md#{anchor}, which no heading has"


def test_the_anchor_rule_matches_github():
    assert _github_anchor("After 3.0.1: move the socket proxy to sockguard 2.4.10") == (
        "after-301-move-the-socket-proxy-to-sockguard-2410"
    )
    assert _github_anchor("After 3.0.1: the read-only key and metrics work from `.env`") == (
        "after-301-the-read-only-key-and-metrics-work-from-env"
    )
