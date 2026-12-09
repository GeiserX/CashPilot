"""No browser confirm() is left in the UI: every question goes through askConfirm.

The browser's own confirm() has OK as its default button. Remove on a box row
asked twice in a row (remove the container, then delete its data volume), so
Enter, Enter by reflex deleted a Storj or Mysterium node identity for good.
askConfirm (app/static/js/app.js) puts the focus on Cancel for a dangerous
question and makes the owner type the slug before data goes. One native
confirm() left anywhere brings the reflex back for that action, so this test
reads every script and template the UI serves. The keyboard paths themselves
run in a real browser in tests/test_confirm_dialog_browser.py.
"""

from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# confirm( called bare, or through window / globalThis / self / top / parent,
# with "." or "?." or as ["confirm"]. A method of another object
# (CP.askConfirm, inlineConfirm, x.confirm) is not the browser's.
_RECEIVER = r"\b(?:window|globalThis|self|top|parent)\s*(?:\?\.|\.)\s*"
_BRACKET = r"\b(?:window|globalThis|self|top|parent)\s*(?:\?\.)?\s*\[\s*['\"`]confirm['\"`]\s*\]\s*(?:\?\.)?\s*\("
_NATIVE = re.compile(rf"(?:(?:(?<![\w$.])|{_RECEIVER})confirm\s*(?:\?\.)?\s*\(|{_BRACKET})")
# A comment opener counts only outside a string: the quotes before it on its
# line must be balanced. A "//" or "/*" inside a string (a URL, a glob, a
# "a // b" label) is code, and so is everything after it on the line. When
# the quotes cannot be read (an apostrophe in HTML text), the text is kept:
# the guard then errs toward flagging, never toward hiding a call.
_OPENER = re.compile(r"(?:^|(?<=\s))//|/\*")


def _outside_string(prefix: str) -> bool:
    prefix = re.sub(r"\\.", "", prefix)
    return all(prefix.count(q) % 2 == 0 for q in "'\"`")


def _code(text: str) -> str:
    out, i = [], 0
    while True:
        m = None
        for cand in _OPENER.finditer(text, i):
            line_start = text.rfind("\n", 0, cand.start()) + 1
            if _outside_string(text[line_start : cand.start()]):
                m = cand
                break
        if m is None:
            out.append(text[i:])
            return "".join(out)
        out.append(text[i : m.start()])
        if m.group() == "//":
            end = text.find("\n", m.end())
        else:
            end = text.find("*/", m.end())
            # keep the line breaks a block comment spanned
            out.append("\n" * text.count("\n", m.start(), len(text) if end < 0 else end))
            end = -1 if end < 0 else end + 2
        if end < 0:
            return "".join(out)
        i = end


def _sources() -> list[Path]:
    files = sorted((ROOT / "app/static/js").glob("*.js")) + sorted((ROOT / "app/templates").glob("*.html"))
    assert len(files) > 10, "the UI's scripts and templates moved; point this test at them"
    return files


def _native_calls(text: str) -> list[str]:
    return [line.strip() for line in _code(text).splitlines() if _NATIVE.search(line)]


def test_no_script_or_template_calls_the_browser_confirm():
    found = {}
    for path in _sources():
        calls = _native_calls(path.read_text(encoding="utf-8"))
        if calls:
            found[str(path.relative_to(ROOT))] = calls
    assert not found, f"use askConfirm (CP.askConfirm in a template) instead of confirm(): {found}"


def test_the_guard_sees_every_form_of_the_call():
    """The pattern catches what it must and leaves the app's own dialogs alone."""
    for call in (
        "if (!confirm('x')) return;",
        "const ok = window.confirm(text);",
        "return window . confirm(t('a'));",
        "x && globalThis.confirm('y')",
        "<button onclick=\"return confirm('Delete?')\">",
        "window?.confirm(x)",
        "globalThis ?. confirm(x)",
        "window['confirm'](x)",
        'window["confirm"](x)',
        "window?.['confirm'](x)",
        "top.confirm(x)",
        "parent.confirm(x)",
        "confirm?.(x)",
        "const u = 'https://a // b'; confirm(x)",
        "const g = 'app/*.js'; confirm(x); // done",
    ):
        assert _native_calls(call), call
    for fine in (
        "await askConfirm({ text });",
        "await CP.askConfirm('x');",
        "inlineConfirm(anchor, { title });",
        "confirmCriticalVolumes(slug, place, refusal);",
        "_confirmPreflight(slug, ids)",
        "// the old confirm() asked twice",
        "/* confirm(x) */",
        "box.dataset.confirm = 'yes';",
        "api.confirm(x)",
        "dialog.top.confirmed = true;",
        "fetch('https://x/a') // confirm(x)",
        "x = 1; /* confirm(x)\n still a comment */ y = 2;",
    ):
        assert not _native_calls(fine), fine
