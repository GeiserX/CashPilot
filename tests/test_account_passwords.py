"""Changing a password: how tries are counted.

A real SQLite database and real bcrypt, as in test_login_hardening.py.
"""

from __future__ import annotations

import asyncio

import pytest
from fastapi.testclient import TestClient

from app import auth, database
from app import login_rate_limit as rl
from app.main import app

RIGHT = "StrongPass123!"
NEW = "NewPassword123!"


@pytest.fixture
def db(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "t.db")

    async def _init():
        await database.init_db()
        for role in ("owner", "writer", "viewer"):
            await database.create_user(role, auth.hash_password(RIGHT), role)

    asyncio.run(_init())
    rl._login_attempts.clear()
    monkeypatch.setattr(auth, "_USER_PWD_EPOCH", {})
    yield
    rl._login_attempts.clear()


def _signed_in(role: str) -> TestClient:
    c = TestClient(app, raise_server_exceptions=False, follow_redirects=False)
    assert c.post("/login", data={"username": role, "password": RIGHT}).status_code == 303
    return c


def _own(c: TestClient, current: str, new: str = NEW):
    return c.post("/api/users/me/password", json={"current_password": current, "new_password": new})


class TestTheOwnPassword:
    def test_wrong_tries_are_counted_and_the_right_password_clears_them(self, db):
        c = _signed_in("viewer")
        for _ in range(4):
            assert _own(c, "wrong").status_code == 403
        assert _own(c, RIGHT, "short").status_code == 400
        for _ in range(5):
            assert _own(c, "wrong").status_code == 403
        response = _own(c, RIGHT)
        assert response.status_code == 429
        assert response.json() == {"detail": "Too many login attempts. Try again in a few minutes."}
        # Another account still has its own tries.
        assert _own(_signed_in("writer"), RIGHT).status_code == 200

    def test_all_password_confirmations_share_the_count(self, db):
        c = _signed_in("owner")
        for _ in range(5):
            assert _own(c, "wrong").status_code == 403
        assert c.post("/api/identities/export", json={"step_up_password": RIGHT}).status_code == 429
