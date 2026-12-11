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
# Comments are dropped only outside a string. The scan tracks the string it is
# in (its delimiter and escapes), so a "//" or "/*" inside a string (a URL, a
# glob, a "a // b" label) is code, and a quote of the other kind inside a
# string does not end it. A '...' or "..." string ends at its line; a template
# string can span lines. When the quotes cannot be read (an apostrophe in HTML
# text, a quote in a regex), the text is taken as a string and kept: the guard
# then errs toward flagging, never toward hiding a call. A "//" opens a
# comment only at the start or after whitespace, so an unquoted URL stays code.


def _code(text: str) -> str:
    out: list[str] = []
    i, n, quote = 0, len(text), ""
    while i < n:
        c = text[i]
        if quote:
            if c == "\\":
                out.append(text[i : i + 2])
                i += 2
                continue
            if c == quote or (c == "\n" and quote != "`"):
                quote = ""
            out.append(c)
            i += 1
        elif c in "'\"`":
            quote = c
            out.append(c)
            i += 1
        elif text.startswith("/*", i):
            close = text.find("*/", i + 2)
            # keep the line breaks a block comment spanned
            out.append("\n" * text.count("\n", i, n if close < 0 else close))
            if close < 0:
                break
            i = close + 2
        elif text.startswith("//", i) and (i == 0 or text[i - 1].isspace()):
            close = text.find("\n", i)
            if close < 0:
                break
            i = close
        else:
            out.append(c)
            i += 1
    return "".join(out)


def _sources() -> list[Path]:
    files = sorted((ROOT / "app/static/js").glob("*.js")) + sorted((ROOT / "app/templates").glob("*.html"))
    assert len(files) > 10, "the UI's scripts and templates moved; point this test at them"
    return files


def _native_calls(text: str) -> list[str]:
    """The line each call starts on. Matched on the whole source, so a call
    split across lines (``window.confirm\\n('x')``) is found too."""
    code = _code(text)
    found = []
    for m in _NATIVE.finditer(code):
        start = code.rfind("\n", 0, m.start()) + 1
        end = code.find("\n", m.end())
        found.append(code[start : len(code) if end < 0 else end].strip())
    return found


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
        # PR #1238 review: a quote of the other kind inside a string, and a
        # call split across lines.
        'const quote = \'"\'; const glob = "app/*.js"; confirm(x);',
        "window.confirm\n('x');",
        "const s = `a\n// b`; confirm(x)",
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
        "const q = 'it\\'s'; // confirm(x)",
    ):
        assert not _native_calls(fine), fine
