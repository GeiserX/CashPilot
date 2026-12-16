"""F74: the last onboarding step links to the Dashboard, not only to Add services.

The owner could only go on to /setup, or find the Dashboard by typing "/".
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


def test_the_done_step_offers_the_dashboard(client):
    with (
        patch("app.main.auth.get_current_user", return_value=None),
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
    ):
        html = client.get("/onboarding").text
    step = re.search(r'<div class="step" id="step-4">(.*?)\n      </div>\n    </div>\n  </main>', html, re.S)
    assert step, "no step 4 on the page"
    actions = re.findall(r'<a href="([^"]*)"[^>]*>([^<]*)</a>', step.group(1).split('class="gate-actions"')[-1])
    assert ("/", i18n.t("setup.done.open")) in actions, actions
    assert ("/setup", i18n.t("onboarding.done.add")) in actions, actions


def test_behind_a_path_prefix_both_links_keep_it(monkeypatch):
    """Behind Home Assistant ingress or a reverse proxy at a sub-path, "/" would leave CashPilotClub."""
    from app import base_path

    prefix = "/api/hassio_ingress/AbC123-_x"
    monkeypatch.setattr(app.router, "lifespan_context", _noop_lifespan)
    monkeypatch.setattr(base_path, "_TRUSTED", base_path._networks("172.30.32.2"))
    with (
        patch("app.main.auth.get_current_user", return_value=None),
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        TestClient(app, raise_server_exceptions=False, client=("172.30.32.2", 50000)) as c,
    ):
        html = c.get("/onboarding", headers={"X-Ingress-Path": prefix}).text
    step = re.search(r'<div class="step" id="step-4">(.*?)\n      </div>\n    </div>\n  </main>', html, re.S)
    assert step, "no step 4 on the page"
    actions = re.findall(r'<a href="([^"]*)"[^>]*>([^<]*)</a>', step.group(1).split('class="gate-actions"')[-1])
    assert (prefix + "/", i18n.t("setup.done.open")) in actions, actions
    assert (prefix + "/setup", i18n.t("onboarding.done.add")) in actions, actions


def test_the_fixture_leaves_the_real_lifespan_in_place():
    """F74 review: the fixture assigned the no-op lifespan for good, so later tests never ran startup.

    Last in the module on purpose: it reads what the tests above left behind.
    """
    # Not compared with the lifespan at import: another module may stub it
    # for the whole run (tests/test_main_routes.py does). This module's own
    # stub must be gone.
    assert app.router.lifespan_context is not _noop_lifespan
