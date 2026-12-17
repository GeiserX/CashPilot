"""Every API 401 names the Bearer scheme, on the UI and on the worker (F69 review).

RFC 7235 section 3.1: a 401 carries WWW-Authenticate with the scheme the client
should use. The reader and owner guards and /metrics did; the worker heartbeat,
the enrollment and the worker's own checks still sent a bare 401. The HTML
sign-in form's wrong-password 401 is a form, not an API: it must not advertise
a Bearer login. Each test reads a real response.
"""

from __future__ import annotations

import asyncio
import os
import uuid
from contextlib import asynccontextmanager
from unittest.mock import AsyncMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402
from fastapi.testclient import TestClient  # noqa: E402

from app import auth, database, enrollment, worker_api  # noqa: E402
from app import login_rate_limit as rl  # noqa: E402
from app.main import app  # noqa: E402

pytestmark = pytest.mark.real_enroll_tokens

FLEET = "test-fleet-key"


@pytest.fixture
def db(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "challenge.db")

    async def init():
        await database.init_db()
        await database.create_user("owner1", auth.hash_password("owner-password-1"), "owner")

    asyncio.run(init())
    rl._login_attempts.clear()
    yield
    rl._login_attempts.clear()


@pytest.fixture
def client(db):
    # Not entered as a context manager: the lifespan installs signal handlers.
    with patch("app.main.FLEET_API_KEY", FLEET):
        yield TestClient(app, raise_server_exceptions=False, follow_redirects=False)


def _cid() -> str:
    return uuid.uuid4().hex


def _heartbeat(client, bearer, cid, name="server-b"):
    headers = {"Authorization": f"Bearer {bearer}"} if bearer is not None else {}
    return client.post("/api/workers/heartbeat", json={"name": name, "client_id": cid}, headers=headers)


def _token() -> str:
    token = enrollment.new_token()
    assert asyncio.run(database.create_enrollment_token(enrollment.token_hash(token), "b", "announce", 1, 3600, 20))
    return token


def _challenged(resp) -> None:
    assert resp.status_code == 401, resp.text
    assert resp.headers.get("WWW-Authenticate") == "Bearer"
    # The challenge is added, not swapped in: the response keeps its other headers.
    assert resp.headers.get("X-Content-Type-Options") == "nosniff"


class TestTheHeartbeat:
    def test_no_key(self, client):
        _challenged(_heartbeat(client, None, _cid()))

    def test_a_wrong_key_for_a_new_worker(self, client):
        _challenged(_heartbeat(client, "not-the-key", _cid()))

    def test_a_wrong_key_for_an_enrolled_worker(self, client):
        cid = _cid()
        key = _heartbeat(client, FLEET, cid).json()["worker_key"]
        assert _heartbeat(client, key, cid).status_code == 200
        _challenged(_heartbeat(client, "not-the-key", cid))

    def test_the_shared_key_for_a_token_enrolled_worker(self, client):
        cid = _cid()
        assert _heartbeat(client, _token(), cid).status_code == 200
        _challenged(_heartbeat(client, FLEET, cid))

    def test_a_spent_enrollment_token(self, client):
        token = _token()
        assert _heartbeat(client, token, _cid()).status_code == 200
        _challenged(_heartbeat(client, token, _cid()))

    def test_a_key_that_could_not_be_stored(self, client):
        with patch.object(database, "set_worker_key", AsyncMock(return_value=False)):
            _challenged(_heartbeat(client, FLEET, _cid()))

    def test_the_earnings_import_without_a_key(self, client):
        _challenged(client.post("/api/workers/earnings-import", json={"client_id": _cid(), "readings": []}))


class TestTheGuardsAndTheSchema:
    def test_the_api_schema(self, client):
        _challenged(client.get("/api/openapi.json"))

    def test_an_api_route(self, client):
        _challenged(client.get("/api/workers"))


class TestTheSignInForm:
    def test_a_wrong_password_is_a_form_answer_not_a_bearer_challenge(self, client):
        resp = client.post("/login", data={"username": "owner1", "password": "wrong"})
        assert resp.status_code == 401
        assert "WWW-Authenticate" not in resp.headers
        assert "text/html" in resp.headers["content-type"]


@asynccontextmanager
async def _noop(_app):
    yield


class TestTheWorker:
    def _client(self):
        return TestClient(worker_api.app, raise_server_exceptions=False)

    def test_no_key(self):
        with patch.object(worker_api.app.router, "lifespan_context", _noop), self._client() as c:
            resp = c.get("/api/status")
        assert resp.status_code == 401
        assert resp.headers.get("WWW-Authenticate") == "Bearer"

    def test_a_wrong_key(self):
        with patch.object(worker_api.app.router, "lifespan_context", _noop), self._client() as c:
            resp = c.get("/api/status", headers={"Authorization": "Bearer nope"})
        assert resp.status_code == 401
        assert resp.headers.get("WWW-Authenticate") == "Bearer"

    def test_the_self_test_with_the_shared_key(self, tmp_path):
        with (
            patch.object(worker_api, "API_KEY", "shared"),
            patch.object(worker_api, "_worker_key", "own"),
            patch.object(worker_api, "_key_pending", True),
            patch.object(worker_api, "SECURE_VM_OF", "box"),
            patch.object(worker_api, "SECURE_VM_ASK_DIR", tmp_path),
            patch.object(worker_api.app.router, "lifespan_context", _noop),
            self._client() as c,
        ):
            resp = c.post("/api/secure-vm/selftest", headers={"Authorization": "Bearer shared"})
        assert resp.status_code == 401
        assert resp.headers.get("WWW-Authenticate") == "Bearer"
