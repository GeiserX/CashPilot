"""Changing a password: how tries are counted and when the signed-in owner confirms.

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
OWNER, WRITER, VIEWER = 1, 2, 3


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


def _user(user_id: int) -> dict:
    return asyncio.run(database.get_user_by_id(user_id))


def _audit(action: str) -> list[str]:
    return [e["outcome"] for e in reversed(asyncio.run(database.get_audit_events())) if e["action"] == action]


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


class TestAnOwnersPassword:
    @pytest.mark.parametrize("target", [OWNER, WRITER])
    def test_it_needs_the_signed_in_owners_password(self, db, target):
        asyncio.run(database.update_user_role(WRITER, "owner"))
        c = _signed_in("owner")
        url = f"/api/users/{target}/password"
        before = _user(target)["password"]
        for missing in ({}, {"step_up_password": None}, {"step_up_password": ""}):
            response = c.post(url, json={"new_password": NEW, **missing})
            assert response.status_code == 403
            assert response.json()["detail"] == {
                "error": "step_up_required",
                "message": "Enter your password to continue.",
            }
        response = c.post(url, json={"new_password": NEW, "step_up_password": "wrong"})
        assert (response.status_code, response.json()["detail"]["error"]) == (403, "step_up_failed")
        assert _user(target)["password"] == before

        assert c.post(url, json={"new_password": NEW, "step_up_password": RIGHT}).status_code == 200
        assert auth.verify_password(NEW, _user(target)["password"])
        assert _audit("set-owner-password") == ["failed", "confirmed"]

    def test_other_accounts_need_no_confirmation(self, db):
        c = _signed_in("owner")
        assert c.post(f"/api/users/{VIEWER}/password", json={"new_password": NEW}).status_code == 200
        assert c.patch(f"/api/users/{VIEWER}", json={"role": "writer"}).status_code == 200

    def test_an_account_that_becomes_an_owner_meanwhile_needs_it(self, db, monkeypatch):
        c = _signed_in("owner")
        before = _user(VIEWER)["password"]

        async def promote_then_hash(password):
            await database.update_user_role(VIEWER, "owner")
            return "hashed"

        monkeypatch.setattr(auth, "hash_password_async", promote_then_hash)
        response = c.post(f"/api/users/{VIEWER}/password", json={"new_password": NEW})
        assert (response.status_code, response.json()["detail"]["error"]) == (403, "step_up_required")
        assert _user(VIEWER)["password"] == before


class TestANewOwner:
    def test_it_needs_the_signed_in_owners_password(self, db):
        c = _signed_in("owner")
        for body, error in (({}, "step_up_required"), ({"step_up_password": "wrong"}, "step_up_failed")):
            response = c.patch(f"/api/users/{WRITER}", json={"role": "owner", **body})
            assert (response.status_code, response.json()["detail"]["error"]) == (403, error)
        assert _user(WRITER)["role"] == "writer"
        assert c.patch("/api/users/99", json={"role": "owner"}).status_code == 404

        response = c.patch(f"/api/users/{WRITER}", json={"role": "owner", "step_up_password": RIGHT})
        assert response.status_code == 200
        assert _user(WRITER)["role"] == "owner"
        assert _audit("make-owner") == ["failed", "confirmed"]

    def test_the_caller_must_still_be_signed_in_after_the_check(self, db, monkeypatch):
        c = _signed_in("owner")

        async def sign_out_then_verify(password, hashed):
            auth.set_user_pwd_epoch(OWNER, 9_999_999_999.0)
            return True

        monkeypatch.setattr(auth, "verify_password_async", sign_out_then_verify)
        response = c.patch(f"/api/users/{WRITER}", json={"role": "owner", "step_up_password": RIGHT})
        assert response.status_code == 401
        assert _user(WRITER)["role"] == "writer"
