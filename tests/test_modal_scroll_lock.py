"""F72: the page behind an open modal does not scroll.

The overlay is fixed and only .modal-body scrolls, so a wheel over the dimmed
backdrop scrolled the catalog behind the Details dialog, and a wheel over the
body carried on into the page once the body reached its end. The root stops
scrolling while a modal is open, and the body keeps its own scroll.
"""

from __future__ import annotations

import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[1]
CSS = re.sub(r"/\*.*?\*/", "", (ROOT / "app/static/css/style.css").read_text(encoding="utf-8"), flags=re.S)


def _bodies(selector: str) -> list[str]:
    return [
        body
        for selectors, body in re.findall(r"([^{}]+)\{([^{}]*)\}", CSS)
        if selector in [part.strip() for part in selectors.split(",")]
    ]


def test_an_open_modal_stops_the_page_scrolling():
    assert any(re.search(r"overflow\s*:\s*hidden", b) for b in _bodies("html:has(.modal-overlay.open)"))


def test_the_modal_body_does_not_hand_its_scroll_to_the_page():
    assert any(re.search(r"overscroll-behavior\s*:\s*contain", b) for b in _bodies(".modal-body"))
