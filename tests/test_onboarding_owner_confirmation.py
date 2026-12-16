"""F11: the owner account says it is ready as soon as it is made.

A successful create went straight to step 3, "Sign up for providers", an
optional step; "The owner account is ready" came only after Skip or Continue
on step 4. So the first thing after Create account gave no word on whether it
worked. Step 3, which only a successful create opens, now starts with it.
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
def html(monkeypatch):
    monkeypatch.setattr(app.router, "lifespan_context", _noop_lifespan)
    with (
        TestClient(app, raise_server_exceptions=False) as client,
        patch("app.main.auth.get_current_user", return_value=None),
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
    ):
        return client.get("/onboarding").text


def _step(html: str, n: int) -> str:
    start = html.index(f'id="step-{n}"')
    end = html.find('class="step"', start + 1)
    return html[start : end if end > 0 else len(html)]


def test_step_3_confirms_the_owner_before_the_optional_providers(html):
    step = _step(html, 3)
    ready = i18n.t("onboarding.done.title")
    assert ready in step
    assert step.index(ready) < step.index(i18n.t("onboarding.providers.title"))
    # Announced, not only drawn: the focus does not move to it.
    tag = re.search(r"<[^>]*>\s*" + re.escape(ready), step).group(0)
    assert 'role="status"' in tag


def test_only_a_successful_create_opens_step_3(html):
    # Nothing but the create's success path navigates there, so the line is true.
    assert 'data-a1="3"' not in html
    assert html.count("goToStep(3)") == 1
