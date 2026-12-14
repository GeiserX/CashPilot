"""The dashboard under a trusted proxy's path prefix (Home Assistant's ingress).

Home Assistant shows an add-on's web UI at /api/hassio_ingress/<token>/ on its
own address, strips that prefix, and names it in X-Ingress-Path. The pages must
then put the prefix in front of every link, script and API call, may be framed
by Home Assistant's own page, and keep their cookies under the prefix. Only a
peer listed in CASHPILOT_BASE_PATH_PROXIES is believed (app/base_path.py).
"""

import json
import re
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import base_path
from app.main import app
from tests.test_main_routes import _auth_owner, _no_auth  # importing it also installs the no-op lifespan

ROOT = Path(__file__).resolve().parent.parent
PROXY = "172.30.32.2"
PREFIX = "/api/hassio_ingress/AbC123-_x"


@pytest.fixture
def trusted(monkeypatch):
    monkeypatch.setattr(base_path, "_TRUSTED", base_path._networks(PROXY))


@pytest.fixture
def signed_out():
    """An install with an owner and a visitor who is not signed in: /login renders."""
    with _no_auth(), patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True):
        yield


def _client(peer: str = PROXY) -> TestClient:
    return TestClient(app, raise_server_exceptions=False, client=(peer, 50000))


def _get(path: str, peer: str = PROXY, header: str = "X-Ingress-Path", prefix: str = PREFIX, **kw):
    with _client(peer) as c:
        return c.get(path, headers={header: prefix}, follow_redirects=False, **kw)


class TestWhoIsBelieved:
    def test_nothing_is_trusted_by_default(self):
        assert base_path._networks("") == ()
        assert not base_path.trusted(PROXY, ())

    def test_addresses_and_ranges(self):
        nets = base_path._networks("172.30.32.2, 10.0.0.0/8, not-an-ip")
        assert base_path.trusted("172.30.32.2", nets)
        assert base_path.trusted("10.1.2.3", nets)
        assert not base_path.trusted("172.30.32.3", nets)
        assert not base_path.trusted("testclient", nets)
        assert not base_path.trusted(None, nets)

    @pytest.mark.parametrize(
        "value,expected",
        [
            (PREFIX, PREFIX),
            (PREFIX + "/", PREFIX),
            ("/app", "/app"),
            ("", None),
            ("/", None),
            ("relative/path", None),
            ("//evil.example", None),
            ("/a//b", None),
            ("/a/../b", None),
            ("/a/./b", None),
            ('/a"onload="x', None),
            ("/a<b>", None),
            ("/a b", None),
            ("/" + "a" * 250, None),
        ],
    )
    def test_only_a_plain_absolute_path_is_a_prefix(self, value, expected):
        assert base_path.clean_prefix(value) == expected


@pytest.mark.usefixtures("signed_out")
class TestTheMiddleware:
    def test_a_trusted_proxy_prefixes_the_page(self, trusted):
        resp = _get("/login")
        assert resp.status_code == 200
        html = resp.text
        assert f'<meta name="cp-base" content="{PREFIX}">' in html
        assert f'href="{PREFIX}/static/css/style.css' in html
        assert f'src="{PREFIX}/static/js/base-path.js' in html
        assert f'src="{PREFIX}/static/js/delegate.js' in html

    def test_x_forwarded_prefix_works_too(self, trusted):
        html = _get("/login", header="X-Forwarded-Prefix").text
        assert f'<meta name="cp-base" content="{PREFIX}">' in html

    def test_another_peer_is_not_believed(self, trusted):
        html = _get("/login", peer="172.30.33.9").text
        assert '<meta name="cp-base" content="">' in html
        assert 'href="/static/css/style.css' in html

    def test_without_the_setting_nothing_changes(self):
        resp = _get("/login")
        assert '<meta name="cp-base" content="">' in resp.text
        assert resp.headers["X-Frame-Options"] == "DENY"

    def test_a_forged_prefix_is_ignored(self, trusted):
        html = _get("/login", prefix='/x"><script>alert(1)</script>').text
        assert '<meta name="cp-base" content="">' in html
        assert "<script>alert(1)" not in html

    def test_static_files_are_served_under_the_prefix(self, trusted):
        assert _get("/static/js/base-path.js").status_code == 200

    @pytest.mark.parametrize(
        "prefix",
        ["/api", "/api/workers", "/fleet", "/static", "/settings", "/api/services/honeygain", "/static/js", "/i18n/x"],
    )
    def test_a_prefix_that_starts_the_apps_own_paths_is_ignored(self, trusted, prefix):
        """The pages take a path that starts with the prefix as already carrying it:
        under /api, fetch('/api/workers') would go out without it."""
        html = _get("/login", header="X-Forwarded-Prefix", prefix=prefix).text
        assert '<meta name="cp-base" content="">' in html

    def test_home_assistants_prefix_starts_no_path_of_the_app(self):
        assert not base_path.clashes(PREFIX, app)
        assert base_path.clashes("/api", app)

    def test_a_value_of_a_route_parameter_or_a_path_below_a_mount_clashes(self):
        """/api/services/honeygain is one of /api/services/{slug}: under it, the stop
        call /api/services/honeygain/stop would read as already prefixed."""
        assert base_path.clashes("/api/services/honeygain", app)
        assert base_path.clashes("/static/css", app)
        assert base_path.clashes("/i18n/en.js", app)
        assert not base_path.clashes("/cashpilot", app)
        assert not base_path.clashes("/api/hassio_ingress/other-token", app)


class TestFormsAndLinksUnderThePrefix:
    """The sign-in and register forms post, and the links in translated text
    go, to the prefix: Home Assistant does not serve /login or /register."""

    @pytest.mark.usefixtures("signed_out")
    def test_the_sign_in_form_posts_under_the_prefix(self, trusted):
        html = _get("/login").text
        assert f'action="{PREFIX}/login"' in html

    def test_the_register_form_and_its_sign_in_link_are_under_the_prefix(self, trusted):
        with _auth_owner(), patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True):
            resp = _get("/register")
        assert resp.status_code == 200
        assert f'action="{PREFIX}/register"' in resp.text
        # auth.have_account_html, from the translations.
        assert f'href="{PREFIX}/login"' in resp.text

    @pytest.mark.usefixtures("signed_out")
    def test_onboarding_links_stay_under_the_prefix(self, trusted):
        with patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False):
            html = _get("/onboarding").text
        assert f'href="{PREFIX}/import"' in html
        assert f'href="{PREFIX}/settings#set-notifications"' in html

    def test_without_a_prefix_the_form_posts_to_the_root(self):
        with _no_auth(), patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True):
            html = _get("/login").text
        assert 'action="/login"' in html

    @pytest.mark.parametrize(
        "key,path",
        [
            ("auth.have_account_html", "/login"),
            ("payouts.critical.desc_html", "/settings#set-restore"),
            ("onboarding.alerts.other_html", "/settings#set-notifications"),
            ("onboarding.welcome.import_html", "/import"),
            ("setup.categories.import_html", "/import"),
        ],
    )
    def test_a_translated_link_takes_the_prefix_in_every_language(self, key, path):
        from app import i18n

        for locale in i18n.NAMES:
            # Each locale's own translation: the stamp still matches the English.
            assert locale == i18n.SOURCE or key in i18n.translated(locale), locale
            text = i18n.format_message(i18n.catalog(locale)[key], {"base": PREFIX}, html=True)
            assert f'href="{PREFIX}{path}"' in text, locale
            assert f'href="{path}"' not in text, locale


@pytest.mark.usefixtures("signed_out")
class TestFramingAndRedirects:
    def test_ingress_may_frame_the_page(self, trusted):
        resp = _get("/login")
        assert resp.headers["X-Frame-Options"] == "SAMEORIGIN"
        assert "frame-ancestors 'self'" in resp.headers["Content-Security-Policy"]
        assert "base-uri 'none'" in resp.headers["Content-Security-Policy"]

    def test_everyone_else_may_not(self, trusted):
        resp = _get("/login", peer="192.168.1.20")
        assert resp.headers["X-Frame-Options"] == "DENY"
        assert "frame-ancestors 'none'" in resp.headers["Content-Security-Policy"]

    def test_a_redirect_keeps_the_prefix(self, trusted):
        resp = _get("/")
        assert resp.status_code == 303
        assert resp.headers["location"] == f"{PREFIX}/login"

    def test_a_redirect_without_a_prefix_is_unchanged(self):
        resp = _get("/")
        assert resp.headers["location"] == "/login"


class TestValidationErrorsUnderThePrefix:
    """A 422 on a route that takes a secret drops the rejected input. Under a
    prefix the browser's path starts with that prefix, so the check must use
    the route path, or the secret comes back in the reply."""

    SECRET = "Pr0xy-P4ss-under-prefix"

    def _post(self, path: str, body):
        with _auth_owner(), _client() as c:
            return c.post(path, json=body, headers={"X-Ingress-Path": PREFIX})

    def test_a_proxy_route_does_not_echo_its_body(self, trusted):
        resp = self._post("/api/proxies/1/copies", [self.SECRET, "user"])
        assert resp.status_code == 422
        assert self.SECRET not in resp.text
        assert '"input"' not in resp.text and '"ctx"' not in resp.text

    def test_a_deploy_does_not_echo_its_env_or_name_its_keys(self, trusted):
        key = "WALLET_SEED_UNDER_PREFIX"
        resp = self._post("/api/deploy/honeygain", {"env": {key: [self.SECRET]}})
        assert resp.status_code == 422
        assert self.SECRET not in resp.text and key not in resp.text
        assert '"input"' not in resp.text and '"ctx"' not in resp.text
        assert "<environment key>" in resp.text

    def test_route_path_strips_only_the_prefix(self):
        from starlette.requests import Request

        def req(path, root=""):
            return Request({"type": "http", "headers": [], "path": path, "root_path": root})

        assert base_path.route_path(req(PREFIX + "/api/proxies", PREFIX)) == "/api/proxies"
        assert base_path.route_path(req(PREFIX, PREFIX)) == "/"
        assert base_path.route_path(req("/api/proxies")) == "/api/proxies"
        assert base_path.route_path(req("/other/api", "/api")) == "/other/api"
        assert base_path.route_path(None) == ""


class TestCookies:
    def test_session_cookie_set_and_cleared_under_the_prefix(self, trusted):
        from starlette.requests import Request
        from starlette.responses import Response

        from app import auth

        scope = {"type": "http", "headers": [], base_path.SCOPE_KEY: PREFIX}
        request = Request(scope)
        set_resp = auth.set_session_cookie(Response(), "token", request)
        assert set_resp.headers["set-cookie"].startswith("cashpilot_session_ingress=")
        assert f"Path={PREFIX}" in set_resp.headers["set-cookie"]
        cleared = auth.clear_session_cookie(Response(), request)
        assert cleared.headers["set-cookie"].startswith("cashpilot_session_ingress=")
        assert f"Path={PREFIX}" in cleared.headers["set-cookie"]

    def test_logout_clears_the_cookie_at_the_prefix(self, trusted):
        with _auth_owner(), _client() as c:
            resp = c.post("/logout", headers={"X-Ingress-Path": PREFIX}, follow_redirects=False)
        assert resp.status_code == 303
        assert resp.headers["location"] == f"{PREFIX}/login"
        assert f"Path={PREFIX}" in resp.headers.get("set-cookie", "")

    def test_without_a_prefix_the_cookie_path_is_root(self):
        assert base_path.cookie_path(None) == "/"

    def test_signing_in_under_the_prefix_sets_the_prefix_cookie(self, trusted):
        user = {"id": 1, "username": "admin", "role": "owner", "password": "hash"}
        with (
            patch("app.database.get_user_by_username", new_callable=AsyncMock, return_value=user),
            patch("app.auth.verify_password_async", new_callable=AsyncMock, return_value=True),
            _client() as c,
        ):
            resp = c.post(
                "/login",
                data={"username": "admin", "password": "pw"},
                headers={"X-Ingress-Path": PREFIX},
                follow_redirects=False,
            )
        assert resp.status_code == 303
        assert resp.headers["location"] == f"{PREFIX}/"
        cookie = resp.headers["set-cookie"]
        assert cookie.startswith("cashpilot_session_ingress=")
        assert f"Path={PREFIX}" in cookie

    def _login_page_with(self, cookie: str, prefix: bool):
        headers = {"Cookie": cookie}
        if prefix:
            headers["X-Ingress-Path"] = PREFIX
        with (
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
            _client() as c,
        ):
            return c.get("/login", headers=headers, follow_redirects=False)

    def test_a_root_cookie_does_not_sign_in_under_the_prefix(self, trusted):
        from app import auth

        token = auth.create_session_token(1, "admin", "owner")
        # Only the cookie from the dashboard's own address (Path=/): the
        # sign-in page shows, it does not send the visitor on as signed in.
        resp = self._login_page_with(f"cashpilot_session={token}", prefix=True)
        assert resp.status_code == 200
        # The prefix's own cookie does sign in.
        resp = self._login_page_with(f"cashpilot_session={token}; cashpilot_session_ingress={token}", prefix=True)
        assert resp.status_code == 303 and resp.headers["location"] == f"{PREFIX}/"

    def test_without_a_prefix_the_cookie_name_is_unchanged(self, trusted):
        from app import auth

        assert auth.session_cookie_name(None) == "cashpilot_session"
        token = auth.create_session_token(1, "admin", "owner")
        resp = self._login_page_with(f"cashpilot_session={token}", prefix=False)
        assert resp.status_code == 303 and resp.headers["location"] == "/"
        resp = self._login_page_with(f"cashpilot_session_ingress={token}", prefix=False)
        assert resp.status_code == 200


class TestNoBareRootRelativeURL:
    """A new link written as "/x" would break under the prefix: it must use
    {{ base }} in a template and CP_BASE or CP_URL() in a script."""

    ATTR = re.compile(r"""\b(?:href|src|action)=["']/(?!/)""")
    #: A URL attribute whose whole value comes from a template variable, such
    #: as action="{{ action }}". A path from the app's root needs {{ base }} in
    #: front of it, so only the values below, always full URLs, may stand alone.
    TEMPLATED = re.compile(r"""\b(?:href|src|action)=["']\{\{\s*([^}]*?)\s*\}\}""")
    FULL_URLS = {
        # auth.html: the CAPTCHA provider's script (app/captcha.py).
        "captcha.provider.script_url",
        # onboarding.html and service_detail.html: catalog sign-up and site links.
        "p.signup_url",
        "p.plain_url",
        "signup_url",
        "service.website",
        # service_detail.html: the status page an incident came from.
        "inc.source_url",
    }
    #: A link in an object literal ({ href: '/fleet' }) in a script.
    OBJECT_HREF = re.compile(r"""\bhref:\s*['"`]/(?!/)""")

    def test_templates(self):
        bad = []
        for path in sorted((ROOT / "app" / "templates").glob("*.html")):
            for n, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                templated = [m.group(1) for m in self.TEMPLATED.finditer(line)]
                if (
                    self.ATTR.search(line)
                    or self.OBJECT_HREF.search(line)
                    or any(v != "base" and v not in self.FULL_URLS for v in templated)
                ):
                    bad.append(f"{path.name}:{n}: {line.strip()[:120]}")
        assert not bad, "root-relative URL without {{ base }}:\n" + "\n".join(bad)

    def test_the_templated_scan_sees_a_bare_variable(self):
        assert self.TEMPLATED.search('<form action="{{ action }}">').group(1) == "action"
        assert self.TEMPLATED.search('<a href="{{ base }}/x">').group(1) == "base"
        assert self.TEMPLATED.search('<a href="{{base}}{{ x }}">').group(1) == "base"

    def test_translations(self):
        bad = []
        for path in sorted((ROOT / "app" / "i18n").glob("*.json")):
            for key, value in json.loads(path.read_text(encoding="utf-8")).items():
                text = value if isinstance(value, str) else (value or {}).get("text", "")
                if self.ATTR.search(text):
                    bad.append(f"{path.name}: {key}")
        assert not bad, 'root-relative link in a translation (write href="{base}/x"):\n' + "\n".join(bad)

    def _settings_overview_lines(self, text: str) -> range:
        """settingsOverview builds rows that link from the app's root; settingsAttentionHtml
        puts every row's href through CP_URL, so those literals are meant."""
        start = text.index("  function settingsOverview(")
        end = text.index("\n  }\n", start)
        return range(text.count("\n", 0, start) + 1, text.count("\n", 0, end) + 2)

    def test_scripts(self):
        bad = []
        assign = re.compile(r"""location(?:\.href)?\s*=\s*['"`]/""")
        for path in sorted((ROOT / "app" / "static" / "js").glob("*.js")):
            text = path.read_text(encoding="utf-8")
            rows = self._settings_overview_lines(text) if path.name == "app.js" else range(0)
            for n, line in enumerate(text.splitlines(), 1):
                if self.ATTR.search(line) or assign.search(line) or (self.OBJECT_HREF.search(line) and n not in rows):
                    bad.append(f"{path.name}:{n}: {line.strip()[:120]}")
        assert not bad, "root-relative URL without CP_BASE:\n" + "\n".join(bad)

    def test_attention_rows_and_the_tax_link_go_through_cp_url(self):
        text = (ROOT / "app" / "static" / "js" / "app.js").read_text(encoding="utf-8")
        start = text.index("  function settingsAttentionHtml(")
        body = text[start : text.index("\n  }\n", start)]
        assert "CP_URL" in body and "escapeHtml(href)" in body
        assert "(globalThis.CP_URL || (p => p))(a.url)" in text

    def test_every_page_loads_the_shim_first(self):
        for name in ("base.html", "auth.html", "onboarding.html"):
            text = (ROOT / "app" / "templates" / name).read_text(encoding="utf-8")
            shim = text.index('{% include "_base_path.html" %}')
            first_script = text.find("<script")
            assert first_script == -1 or shim < first_script, name


_LANGUAGE_COOKIE_HARNESS = r"""
const writes = [];
global.window = {
  CP_I18N: { lang: 'en', dir: 'ltr', messages: {} },
  CP_BASE: process.argv[1],
  location: { reload() {} },
};
global.document = {
  readyState: 'complete',
  querySelectorAll: () => [],
  set cookie(value) { writes.push(value); },
};
require(process.argv[2]);
(async () => {
  await window.CPI18N.choose('de');
  const chosen = writes.splice(0);
  await window.CPI18N.choose('auto');
  console.log(JSON.stringify({ chosen, cleared: writes }));
})();
"""


class TestLanguageCookie:
    """The page's language cookie takes the path the server gives it (the
    prefix), so 'Automatic' can clear the one the server set."""

    def _run(self, base: str) -> dict:
        import shutil
        import subprocess

        node = shutil.which("node")
        if not node:
            pytest.skip("node is not installed")
        out = subprocess.run(
            [node, "-e", _LANGUAGE_COOKIE_HARNESS, base, str(ROOT / "app" / "static" / "js" / "i18n.js")],
            capture_output=True,
            text=True,
            check=True,
        )
        return json.loads(out.stdout)

    def test_under_the_prefix(self):
        got = self._run(PREFIX)
        # A root cookie from the dashboard's own address would be sent too, and
        # the server keeps the last value: the choice clears it first.
        assert got["chosen"] == [
            "cp-lang=; path=/; samesite=lax; max-age=0",
            f"cp-lang=de; path={PREFIX}; samesite=lax; max-age={365 * 24 * 3600}",
        ]
        assert sorted(got["cleared"]) == sorted(
            [f"cp-lang=; path={PREFIX}; samesite=lax; max-age=0", "cp-lang=; path=/; samesite=lax; max-age=0"]
        )

    def test_on_the_dashboards_own_address(self):
        got = self._run("")
        assert got["chosen"] == [f"cp-lang=de; path=/; samesite=lax; max-age={365 * 24 * 3600}"]
        assert got["cleared"] == ["cp-lang=; path=/; samesite=lax; max-age=0"]


class TestWithoutARealRequest:
    def test_no_request_or_a_stand_in_means_no_prefix(self):
        from unittest.mock import MagicMock

        assert base_path.of(None) == ""
        assert base_path.of(MagicMock()) == ""
        assert base_path.url(MagicMock(), "/settings") == "/settings"
