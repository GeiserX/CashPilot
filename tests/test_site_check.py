"""Unit tests for .github/scripts/site-check.py."""

from __future__ import annotations

import importlib.util
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / ".github" / "scripts" / "site-check.py"


def _load_site_check():
    spec = importlib.util.spec_from_file_location("site_check", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_plain_url_check_matches_uppercase_and_mixed_case_schemes():
    site_check = _load_site_check()
    html = (
        "<html><body><article>"
        "<p>See HTTP://example.com/a, HTTPS://example.com/b and Https://example.com/c.</p>"
        "</article></body></html>"
    )
    page = site_check.Page(html)
    assert page.plain_urls == [
        "HTTP://example.com/a",
        "HTTPS://example.com/b",
        "Https://example.com/c",
    ]


def test_plain_url_check_skips_links_and_code_for_uppercase_schemes():
    site_check = _load_site_check()
    html = (
        "<html><body><article>"
        '<p><a href="https://example.com/a">HTTPS://example.com/a</a> '
        "<code>HTTP://example.com/b</code> "
        "<pre>HTTPS://example.com/c</pre></p>"
        "</article></body></html>"
    )
    page = site_check.Page(html)
    assert page.plain_urls == []
