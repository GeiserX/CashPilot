"""F83: the enrollment command wraps inside its box.

The command block kept every line on one row (white-space: pre) and scrolled
sideways, so a 132-character curl line hid its end past the 980 px box. It now
wraps; a soft wrap adds no character, so the copied command is the same.
"""

from __future__ import annotations

import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[1]
CSS = re.sub(r"/\*.*?\*/", "", (ROOT / "app/static/css/style.css").read_text(encoding="utf-8"), flags=re.S)


def _body(selector: str) -> str:
    bodies = [
        body
        for selectors, body in re.findall(r"([^{}]+)\{([^{}]*)\}", CSS)
        if selector in [part.strip() for part in selectors.split(",")]
    ]
    assert bodies, selector
    return ";".join(bodies)


def test_the_command_wraps_instead_of_scrolling_sideways():
    body = _body(".enroll-command")
    assert re.search(r"white-space\s*:\s*pre-wrap", body)
    assert re.search(r"overflow-wrap\s*:\s*anywhere", body)
    assert not re.search(r"white-space\s*:\s*pre\s*;", body + ";")
    assert "overflow-x" not in body


def test_copy_still_takes_the_text_as_written():
    # The Copy button reads the command text, which a wrap never changes.
    js = (ROOT / "app/templates/fleet.html").read_text(encoding="utf-8")
    assert "el('enroll-command').textContent = current.command" in js
    assert "const text = el('enroll-command').textContent;" in js
