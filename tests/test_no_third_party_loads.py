"""The dashboard makes the browser fetch nothing from anyone but itself.

Every page used to load IBM Plex from Google Fonts and Chart.js from
jsDelivr, so each page view sent the user's IP address (and the dashboard's
address in the Referer) to two third parties. Both are now served from
/static, and the Content-Security-Policy names no other host, so a browser
refuses a third-party load even if a template brings one back.

Three guards:

* every template and static file is scanned for a URL in a place that makes
  the browser fetch it (src=, <link href>, url(), @import, fetch(), ...);
* every absolute URL in those files must point at a host on a short list of
  pages we only *link* to (docs, the repository, the website). A link loads
  nothing until the user clicks it. A new host has to be added here on purpose;
* the rendered pages and the CSP header are checked as a browser receives them.
"""

from __future__ import annotations

import base64
import hashlib
import re
from html.parser import HTMLParser
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app.main import _content_security_policy, app
from tests.test_main_routes import _auth_owner  # importing it also installs the no-op lifespan

APP = Path(__file__).resolve().parents[1] / "app"
SCANNED_SUFFIXES = {".html", ".js", ".css", ".svg"}

# Hosts the UI only ever links to with <a href>. A link fetches nothing until a
# person clicks it, and then it is a normal visit the person chose to make.
LINK_ONLY_HOSTS = {
    "geiserx.github.io",  # the docs site
    "github.com",  # the repository, its issues and releases
    "cashpilot.club",  # the website (cash-out guides)
    "developer.mozilla.org",  # a code comment in app.js
    "www.chartjs.org",  # the licence header of the vendored Chart.js
    "www.w3.org",  # XML namespaces (xmlns), never fetched
}

# A URL in one of these places makes the browser fetch it as soon as the page
# (or the script) runs. "//host" without a scheme counts too.
_REMOTE = r"""\s*["'`]?\s*(?:(?:https?|wss?):)?//"""
LOAD_CONTEXTS = [
    (
        "src/srcset/poster/data/action attribute",
        re.compile(r"\b(?:src|srcset|poster|data|action|formaction)\s*=" + _REMOTE, re.I),
    ),
    ("<link href>", re.compile(r"<link\b[^>]*\bhref\s*=" + _REMOTE, re.I)),
    ("CSS url()", re.compile(r"\burl\(" + _REMOTE, re.I)),
    ("CSS @import", re.compile(r"@import\s+(?:url\()?" + _REMOTE, re.I)),
    (
        "script fetch",
        re.compile(r"\b(?:fetch|EventSource|WebSocket|importScripts|import|sendBeacon|open)\s*\(" + _REMOTE, re.I),
    ),
    ("script .src =", re.compile(r"\.src\s*=" + _REMOTE, re.I)),
    ("websocket URL", re.compile(r"\bwss?://", re.I)),
]

_ABSOLUTE_URL = re.compile(r"""\bhttps?://([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+)""")


def _scanned_files() -> list[Path]:
    files = [p for p in (APP / "templates").rglob("*") if p.is_file()]
    files += [p for p in (APP / "static").rglob("*") if p.is_file() and p.suffix in SCANNED_SUFFIXES]
    return sorted(files)


def _line(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def remote_loads(text: str) -> list[tuple[int, str, str]]:
    """Each (line, kind, snippet) where ``text`` makes a browser fetch from another host."""
    found = []
    for kind, pattern in LOAD_CONTEXTS:
        for m in pattern.finditer(text):
            found.append((_line(text, m.start()), kind, text[m.start() : m.end() + 60].splitlines()[0]))
    return found


def unlisted_hosts(text: str) -> list[tuple[int, str]]:
    """Each (line, host) of an absolute URL whose host is not a link-only host."""
    return [
        (_line(text, m.start()), m.group(1).lower())
        for m in _ABSOLUTE_URL.finditer(text)
        if m.group(1).lower() not in LINK_ONLY_HOSTS
    ]


class TestTheScannerCatchesWhatItShould:
    """The checks below pass only if these fail: the old markup must be caught."""

    @pytest.mark.parametrize(
        "line",
        [
            '<link href="https://fonts.googleapis.com/css2?family=IBM+Plex+Sans" rel="stylesheet">',
            '<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>',
            '<script async src="https://cdn.jsdelivr.net/npm/chart.js@4.4.8/dist/chart.umd.min.js"></script>',
            '<img src="//tracker.example/p.gif">',
            "@font-face { src: url(https://fonts.gstatic.com/s/x.woff2) }",
            "@import url('https://fonts.googleapis.com/css2?family=X');",
            "fetch('https://api.example.com/rates')",
            "img.src = `https://pixel.example/${id}`",
            "new WebSocket('wss://example.com/live')",
        ],
    )
    def test_a_remote_load_is_flagged(self, line):
        assert remote_loads(line), f"the scan misses {line!r}"

    @pytest.mark.parametrize(
        "line",
        [
            '<link rel="stylesheet" href="/static/css/fonts.css">',
            '<script src="/static/vendor/chart.js/chart.umd.js?v=1"></script>',
            '<a href="https://geiserx.github.io/CashPilot/faq/" target="_blank" rel="noopener">docs</a>',
            "background-image: url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'%3E\")",
            "fetch('/api/services')",
        ],
    )
    def test_a_local_load_or_a_link_is_not_flagged(self, line):
        assert not remote_loads(line), f"false positive on {line!r}"

    def test_a_new_third_party_host_is_flagged(self):
        assert unlisted_hosts('<a href="https://fonts.googleapis.com/">x</a>') == [(1, "fonts.googleapis.com")]
        assert unlisted_hosts('<a href="https://github.com/GeiserX/CashPilot">x</a>') == []


class TestNoFileLoadsFromAThirdParty:
    def test_the_scan_covers_the_pages_and_the_static_files(self):
        names = {p.name for p in _scanned_files()}
        assert {"base.html", "auth.html", "onboarding.html", "app.js", "style.css", "fonts.css"} <= names

    def test_no_template_or_static_file_loads_from_another_host(self):
        bad = [
            f"{p.relative_to(APP)}:{line}: {kind}: {snippet}"
            for p in _scanned_files()
            for line, kind, snippet in remote_loads(p.read_text(encoding="utf-8", errors="replace"))
        ]
        assert not bad, "the browser would fetch from a third party:\n" + "\n".join(bad)

    def test_every_absolute_url_is_a_link_only_host(self):
        bad = [
            f"{p.relative_to(APP)}:{line}: {host}"
            for p in _scanned_files()
            for line, host in unlisted_hosts(p.read_text(encoding="utf-8", errors="replace"))
        ]
        assert not bad, (
            "a URL to a host outside LINK_ONLY_HOSTS. If it is only ever an <a href> "
            "link, add the host to the list; if the page loads it, serve it from /static:\n" + "\n".join(bad)
        )


class TestTheVendoredFilesAreWhatTheReadmeSays:
    def test_every_font_face_points_at_a_file_that_exists(self):
        css = (APP / "static" / "css" / "fonts.css").read_text(encoding="utf-8")
        urls = re.findall(r"url\(([^)]+)\)", css)
        assert len(urls) == 18
        for url in urls:
            # Relative to fonts.css, so the fonts load under a proxy's path
            # prefix too (Home Assistant ingress): /static/... would not.
            assert url.startswith("../fonts/"), url
            assert (APP / "static" / "css" / url).resolve().is_file(), url
        assert set(re.findall(r"font-family: '([^']+)'", css)) == {"IBM Plex Sans", "IBM Plex Mono"}

    def test_the_font_checksums_match(self):
        readme = (APP / "static" / "fonts" / "README.txt").read_text(encoding="utf-8")
        listed = dict((name, sha) for sha, _size, name in re.findall(r"^([0-9a-f]{64})\s+(\d+)\s+(\S+)$", readme, re.M))
        on_disk = {p.name for p in (APP / "static" / "fonts").glob("*.woff2")}
        assert set(listed) == on_disk
        for name, sha in listed.items():
            assert hashlib.sha256((APP / "static" / "fonts" / name).read_bytes()).hexdigest() == sha, name
        assert (APP / "static" / "fonts" / "OFL.txt").is_file()

    def test_chart_js_matches_its_readme_and_the_page_integrity(self):
        js = (APP / "static" / "vendor" / "chart.js" / "chart.umd.js").read_bytes()
        readme = (APP / "static" / "vendor" / "chart.js" / "README.txt").read_text(encoding="utf-8")
        assert js.startswith(b"/*!\n * Chart.js v4.4.8\n")
        assert f"sha256:  {hashlib.sha256(js).hexdigest()}" in readme
        sri = "sha384-" + base64.b64encode(hashlib.sha384(js).digest()).decode()
        base = (APP / "templates" / "base.html").read_text(encoding="utf-8")
        # A mismatch here would make every browser refuse the script: no charts.
        assert f'integrity="{sri}"' in base
        assert (APP / "static" / "vendor" / "chart.js" / "LICENSE.txt").is_file()


class _Loads(HTMLParser):
    """Every URL a rendered page makes the browser fetch."""

    def __init__(self):
        super().__init__()
        self.urls: list[str] = []

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        for attr in ("src", "srcset", "poster", "data", "action"):
            if a.get(attr):
                self.urls.append(a[attr])
        if tag == "link" and a.get("href"):
            self.urls.append(a["href"])
        for m in re.finditer(r"url\(\s*['\"]?([^'\")]+)", a.get("style") or ""):
            self.urls.append(m.group(1))


def _remote(url: str) -> bool:
    return bool(re.match(r"\s*(?:[a-z][a-z0-9+.-]*:)?//", url, re.I)) and not url.lower().startswith("data:")


@pytest.fixture
def client():
    with TestClient(app, raise_server_exceptions=False) as c:
        yield c


class TestTheRenderedPagesLoadOnlyFromThemselves:
    @pytest.mark.parametrize("path", ["/", "/setup", "/catalog", "/settings", "/payouts", "/activity", "/fleet"])
    def test_a_signed_in_page(self, client, path):
        with _auth_owner(), patch("app.database.has_any_users", new_callable=AsyncMock, return_value=True):
            resp = client.get(path)
        assert resp.status_code == 200, path
        self._assert_local(resp.text, path)
        assert "/static/css/fonts.css" in resp.text
        if path == "/":
            assert "/static/vendor/chart.js/chart.umd.js" in resp.text

    def test_the_sign_in_page(self, client):
        with patch("app.database.has_any_users", new_callable=AsyncMock, return_value=True):
            resp = client.get("/login")
        assert resp.status_code == 200
        self._assert_local(resp.text, "/login")
        assert "/static/css/fonts.css" in resp.text

    def test_the_first_run_page(self, client):
        with patch("app.database.has_any_users", new_callable=AsyncMock, return_value=False):
            resp = client.get("/onboarding")
        assert resp.status_code == 200
        self._assert_local(resp.text, "/onboarding")
        assert "/static/css/fonts.css" in resp.text

    @staticmethod
    def _assert_local(html: str, path: str):
        p = _Loads()
        p.feed(html)
        assert p.urls, f"{path}: no loads found, the parser is broken"
        remote = [u for u in p.urls if _remote(u)]
        assert not remote, f"{path} makes the browser fetch from another host: {remote}"


def _directives(csp: str) -> dict[str, list[str]]:
    return {d.split()[0]: d.split()[1:] for d in csp.split("; ") if d}


class TestTheContentSecurityPolicyNamesNoOtherHost:
    def test_the_policy(self):
        d = _directives(_content_security_policy("N"))
        assert d["default-src"] == ["'self'"]
        assert d["script-src"] == ["'self'", "'nonce-N'"]
        # 'unsafe-inline' stays for style= attributes only; it cannot load anything.
        assert d["style-src"] == ["'self'", "'unsafe-inline'"]
        assert d["font-src"] == ["'self'"]
        assert d["img-src"] == ["'self'", "data:"]
        assert d["connect-src"] == ["'self'"]
        assert "frame-src" not in d

    def test_no_directive_names_a_host(self):
        for name, sources in _directives(_content_security_policy("N")).items():
            hosts = [s for s in sources if "." in s or "//" in s or s in ("*", "https:", "http:")]
            assert not hosts, f"{name} allows {hosts}"

    @pytest.mark.parametrize("path", ["/login", "/onboarding", "/"])
    def test_every_page_sends_it(self, client, path):
        with (
            _auth_owner(),
            patch("app.database.has_any_users", new_callable=AsyncMock, return_value=path != "/onboarding"),
        ):
            resp = client.get(path)
        assert resp.status_code == 200
        csp = resp.headers["content-security-policy"]
        nonce = re.search(r"'nonce-([^']+)'", csp).group(1)
        assert csp == _content_security_policy(nonce)


@pytest.mark.parametrize("path", ["/docs", "/redoc", "/openapi.json"])
def test_the_worker_serves_no_api_docs(path):
    """The worker port has no Swagger page (CDN load) and no schema for strangers."""
    from app.worker_api import app as worker_app

    assert TestClient(worker_app).get(path).status_code == 404
