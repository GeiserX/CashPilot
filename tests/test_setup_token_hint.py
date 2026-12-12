"""The welcome page names the log line that carries the setup token in the words the log writes.

The page once told users to find a line beginning "Setup token to create the
owner account" while the log wrote "FIRST-RUN SETUP: no account exists yet...",
so a user searching the log for the quoted words found nothing. Both now come
from app.setup_token.LOG_MARKER: the log line starts with it, and every
translation of the hint takes it through the {marker} placeholder.
"""

from __future__ import annotations

import json
import logging
import re
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import i18n, setup_token
from app.main import app

ROOT = Path(__file__).resolve().parents[1]
HINT_KEYS = ("onboarding.token.hint_html", "onboarding.token.missing", "onboarding.token.rejected")


def test_the_log_line_starts_with_the_marker(caplog):
    logger = logging.getLogger("test.setup_token")
    with caplog.at_level(logging.WARNING):
        setup_token.announce(logger, "tok-123")
    (message,) = [r.getMessage() for r in caplog.records]
    assert message.startswith(f"{setup_token.LOG_MARKER}: tok-123")


@asynccontextmanager
async def _noop_lifespan(a):
    yield


@pytest.fixture
def client():
    app.router.lifespan_context = _noop_lifespan
    with TestClient(app, raise_server_exceptions=False) as c:
        yield c


def test_the_logged_line_is_the_one_the_welcome_page_names(client, caplog):
    """Arm a token the way /register does, then read the real welcome page."""
    setup_token.clear()
    form = {"username": "owner", "password": "password123", "password_confirm": "password123"}
    with (
        patch("app.main.auth.get_current_user", return_value=None),
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        patch("app.main.database.set_config", new_callable=AsyncMock),
        caplog.at_level(logging.WARNING),
    ):
        assert client.post("/register", data=form, follow_redirects=False).status_code == 403
        html = client.get("/onboarding").text
    tok = setup_token.active()
    (line,) = [r.getMessage() for r in caplog.records if tok and tok in r.getMessage()]
    hint = re.search(r'id="setup_token".*?<div class="form-hint">\s*(.*?)\s*</div>', html, re.S)
    assert hint, "the token hint is missing from the welcome page"
    quoted = re.search(r"&ldquo;(.*?)&rdquo;", hint.group(1))
    assert quoted, hint.group(1)
    assert line.startswith(f"{quoted.group(1)}: {tok}")
    # The browser-side messages get the same words.
    assert f"const SETUP_TOKEN_MARKER = {json.dumps(setup_token.LOG_MARKER)};" in html


def test_startup_and_register_write_the_same_line():
    """Both places that arm a token log it through announce(), and nothing else names it."""
    for rel in ("app/main.py", "app/routers/auth.py"):
        source = (ROOT / rel).read_text(encoding="utf-8")
        assert "announce(logger, " in source, rel
        assert "FIRST-RUN SETUP" not in source, rel


def test_every_locale_takes_the_marker_from_the_code():
    """No translation may carry its own copy of the words: that is how they drifted."""
    for path in sorted((ROOT / "app/i18n").glob("*.json")):
        data = json.loads(path.read_text(encoding="utf-8"))
        for key in HINT_KEYS:
            text = data[key] if path.stem == "en" else data[key]["text"]
            assert text.count("{marker}") == 1, (path.name, key)
            assert setup_token.LOG_MARKER not in text, (path.name, key)


def test_every_rendered_hint_contains_the_marker():
    for locale in i18n.NAMES:
        i18n.use(locale)
        try:
            for key in HINT_KEYS:
                assert setup_token.LOG_MARKER in str(i18n.t(key, marker=setup_token.LOG_MARKER)), (locale, key)
        finally:
            i18n.use(i18n.SOURCE)


def test_the_welcome_step_points_movers_at_the_importer(client):
    with patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False):
        html = client.get("/onboarding").text
    step1 = html.split('id="step-1"', 1)[1].split('id="step-2"', 1)[0]
    line = re.search(r'id="welcome-import">(.*?)</p>', step1, re.S)
    assert line, "the importer line is missing from welcome step 1"
    for name in ("money4band", "CashFactory", "InternetIncome"):
        assert name in line.group(1)
    assert 'href="/import"' in line.group(1)


def test_the_welcome_link_names_the_localized_settings_path_after_registration():
    for locale in i18n.NAMES:
        labels = i18n.catalog(locale)
        welcome = i18n.format_message(labels["onboarding.welcome.import_html"], {"base": "/prefix"}, html=True)
        link = re.search(r'<a href="/prefix/import">([^<]+)</a>', welcome)
        assert link, locale
        assert labels["base.nav.settings"] in link.group(1), locale
        assert labels["settings.index.import"] in link.group(1), locale


def test_the_getting_started_guide_shows_the_real_line_and_the_tunnel():
    guide = (ROOT / "docs/getting-started.md").read_text(encoding="utf-8")
    assert f"{setup_token.LOG_MARKER}: <token>" in guide
    assert "FIRST-RUN SETUP" not in guide
    assert "ssh -L 8080:localhost:8080 <your-server>" in guide
