"""F96: the password minimum shows on every form that enforces it, before a submit is refused.

The owner sign-up said "Password must be at least 10 characters" only after a
rejected submit; the change-password dialog already said it up front.
"""

from __future__ import annotations

import re
from contextlib import asynccontextmanager
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import i18n
from app.main import app


@asynccontextmanager
async def _noop_lifespan(a):
    yield


@pytest.fixture
def client(monkeypatch):
    # Scoped to the test: a global assignment left later modules without startup.
    monkeypatch.setattr(app.router, "lifespan_context", _noop_lifespan)
    with TestClient(app, raise_server_exceptions=False) as c:
        yield c


def _hint_for(html: str, field: str) -> str:
    """The text of the hint the password input names in aria-describedby."""
    tag = re.search(rf'<input[^>]*\bid="{field}"[^>]*>', html)
    assert tag, f"no #{field} input"
    described = re.search(r'aria-describedby="([^"]+)"', tag.group(0))
    assert described, f"#{field} names no hint: {tag.group(0)}"
    hint = re.search(rf'id="{described.group(1)}"[^>]*>\s*(.*?)\s*<', html)
    assert hint, f"#{described.group(1)} is not on the page"
    return hint.group(1)


def test_the_owner_sign_up_says_the_minimum_before_submit(client):
    with (
        patch("app.main.auth.get_current_user", return_value=None),
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
    ):
        html = client.get("/onboarding").text
    assert _hint_for(html, "password") == i18n.t("base.pw.hint")


@pytest.mark.parametrize("first", [True, False])
def test_the_register_form_says_the_minimum_before_submit(client, first):
    owner = None if first else {"uid": 1, "u": "owner", "r": "owner"}
    with (
        patch("app.auth.get_current_user", return_value=owner),
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=not first),
    ):
        html = client.get("/register").text
    assert _hint_for(html, "password") == i18n.t("base.pw.hint")


def test_the_sign_in_form_has_no_such_hint(client):
    """Sign-in checks a password that already exists: the rule is not the reader's to meet there."""
    with (
        patch("app.auth.get_current_user", return_value=None),
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
    ):
        html = client.get("/login").text
    assert i18n.t("base.pw.hint") not in html


def test_the_fixture_leaves_the_real_lifespan_in_place():
    """F96 review: the fixture assigned the no-op lifespan for good, so later tests never ran startup.

    Last in the module on purpose: it reads what the tests above left behind.
    """
    # Not compared with the lifespan at import: another module may stub it
    # for the whole run (tests/test_main_routes.py does). This module's own
    # stub must be gone.
    assert app.router.lifespan_context is not _noop_lifespan


def test_the_owner_and_register_forms_leave_out_the_change_password_note(client):
    """F19 regression: the sessions note shared the minimum's key, so it showed on the owner form.

    Creating an account ends no session; only the change-password dialog may say so.
    """
    note = i18n.t("base.pw.sessions_note")
    with (
        patch("app.main.auth.get_current_user", return_value=None),
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
    ):
        onboarding = client.get("/onboarding").text
        register = client.get("/register").text
    for html in (onboarding, register):
        assert "other sessions" not in html
        assert note not in html
