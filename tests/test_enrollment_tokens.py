"""One-time enrollment tokens (CashPilot-t5ja, design Part B).

A new server enrols with a token the owner makes in the dashboard, not with the
shared fleet key. These tests hold the rules the design sets:

* only the token's SHA-256 is stored, and a token enrols one new client id,
  once, within its hour;
* a retry from the same server gets the same key while it is unconfirmed, so a
  lost reply never locks it out;
* a token never takes over an existing worker, and the shared key never takes
  over a worker a token enrolled;
* the dashboard never sends the shared key to a token-enrolled worker;
* every value in the generated command passes a narrow check first.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import uuid
from pathlib import Path
from unittest.mock import AsyncMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest

from app import database, enrollment

pytestmark = pytest.mark.real_enroll_tokens

FLEET = "test-fleet-key"
OWNER = {"uid": 1, "u": "admin", "r": "owner"}


def _cid() -> str:
    return uuid.uuid4().hex


@pytest.fixture
def db(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "enroll.db")
    asyncio.run(database.init_db())
    return database


@pytest.fixture
def client(db):
    from fastapi.testclient import TestClient

    from app.main import app

    # Not entered as a context manager: the lifespan installs signal handlers.
    with patch("app.main.FLEET_API_KEY", FLEET):
        yield TestClient(app, raise_server_exceptions=False)


def _make_token(name="server-b", mode="announce", ttl=3600) -> str:
    token = enrollment.new_token()
    row = asyncio.run(database.create_enrollment_token(enrollment.token_hash(token), name, mode, 1, ttl, 20))
    assert row is not None
    return token


def _heartbeat(client, bearer, cid, name="server-b"):
    return client.post(
        "/api/workers/heartbeat",
        json={"name": name, "client_id": cid},
        headers={"Authorization": f"Bearer {bearer}"},
    )


# ---------------------------------------------------------------------------
# The claim, in the database
# ---------------------------------------------------------------------------


class TestClaim:
    def _claim(self, token, cid, key="new-key", window=86400):
        got = asyncio.run(database.claim_enrollment_token(enrollment.token_hash(token), cid, "server-b", key, window))
        return got[:2] if got else None

    def test_a_first_claim_creates_the_worker_its_key_and_its_mode(self, db):
        token = _make_token(mode="managed")
        cid = _cid()
        assert self._claim(token, cid) == ("new-key", True)
        key, confirmed = asyncio.run(db.get_worker_key_state(cid))
        assert (key, confirmed) == ("new-key", False)
        assert asyncio.run(db.get_config())[f"worker_{cid}_upgrade_mode"] == "managed"
        assert asyncio.run(db.worker_enrolled_by_token(cid))

    def test_announce_is_written_too(self, db):
        """Explicit, so a later default change cannot flip a server the owner left on announce."""
        token = _make_token(mode="announce")
        cid = _cid()
        self._claim(token, cid)
        assert asyncio.run(db.get_config())[f"worker_{cid}_upgrade_mode"] == "announce"

    def test_only_the_hash_is_stored(self, db):
        token = _make_token()
        import sqlite3

        con = sqlite3.connect(database.DB_PATH)
        dump = "\n".join(con.iterdump())
        con.close()
        assert token not in dump
        assert enrollment.token_hash(token) in dump

    def test_a_second_server_cannot_use_a_claimed_token(self, db):
        token = _make_token()
        self._claim(token, _cid())
        other = _cid()
        assert self._claim(token, other, key="other-key") is None
        assert asyncio.run(db.get_worker_key_state(other)) == (None, False)

    def test_a_used_token_never_returns_another_workers_key(self, db):
        """The retry is for the server the token enrolled, not for any server still pending."""
        token = _make_token()
        self._claim(token, _cid())
        pending = _cid()
        asyncio.run(db.upsert_worker(client_id=pending, name="other"))
        asyncio.run(db.set_worker_key(pending, "pending-key"))
        assert self._claim(token, pending) is None

    def test_the_same_server_gets_the_same_key_back(self, db):
        """A reply lost on the way must not lock the new server out."""
        token = _make_token()
        cid = _cid()
        self._claim(token, cid, key="first")
        assert self._claim(token, cid, key="second") == ("first", False)

    def test_the_retry_works_after_the_token_hour(self, db):
        token = _make_token()
        cid = _cid()
        self._claim(token, cid, key="first")
        _expire_tokens()
        assert self._claim(token, cid, key="second") == ("first", False)

    def test_no_retry_once_the_key_is_confirmed(self, db):
        token = _make_token()
        cid = _cid()
        self._claim(token, cid)
        asyncio.run(db.confirm_worker_key(cid))
        assert self._claim(token, cid) is None

    def test_no_retry_past_the_confirm_window(self, db):
        token = _make_token()
        cid = _cid()
        self._claim(token, cid)
        _age_key(cid, hours=25)
        assert self._claim(token, cid) is None

    def test_no_retry_after_the_worker_was_removed(self, db):
        token = _make_token()
        cid = _cid()
        self._claim(token, cid)
        asyncio.run(db.delete_worker(asyncio.run(db.get_worker_id(cid))))
        assert self._claim(token, cid) is None

    def test_an_expired_token_enrols_nothing(self, db):
        token = _make_token()
        _expire_tokens()
        cid = _cid()
        assert self._claim(token, cid) is None
        assert asyncio.run(db.get_worker_id(cid)) is None

    def test_a_revoked_token_enrols_nothing(self, db):
        token = _make_token()
        (row,) = asyncio.run(db.list_enrollment_tokens())
        assert asyncio.run(db.revoke_enrollment_token(row["id"]))
        assert self._claim(token, _cid()) is None

    def test_a_token_never_takes_over_an_existing_worker(self, db):
        cid = _cid()
        asyncio.run(db.upsert_worker(client_id=cid, name="old"))
        token = _make_token()
        assert self._claim(token, cid) is None
        assert asyncio.run(db.get_worker_key_state(cid)) == (None, False)
        # The token is still unused: the owner can give it to the right server.
        (row,) = asyncio.run(db.list_enrollment_tokens())
        assert row["used_at"] is None

    def test_an_unknown_token_enrols_nothing(self, db):
        assert self._claim(enrollment.new_token(), _cid()) is None

    def test_live_tokens_are_capped(self, db):
        for _ in range(3):
            assert asyncio.run(
                db.create_enrollment_token(enrollment.token_hash(enrollment.new_token()), "n", "announce", 1, 3600, 3)
            )
        assert (
            asyncio.run(
                db.create_enrollment_token(enrollment.token_hash(enrollment.new_token()), "n", "announce", 1, 3600, 3)
            )
            is None
        )
        _expire_tokens()
        assert asyncio.run(
            db.create_enrollment_token(enrollment.token_hash(enrollment.new_token()), "n", "announce", 1, 3600, 3)
        )

    def test_revoke_refuses_a_used_token(self, db):
        token = _make_token()
        self._claim(token, _cid())
        (row,) = asyncio.run(db.list_enrollment_tokens())
        assert not asyncio.run(db.revoke_enrollment_token(row["id"]))


def _expire_tokens():
    import sqlite3

    con = sqlite3.connect(database.DB_PATH)
    con.execute("UPDATE enrollment_tokens SET expires_at = datetime('now', '-1 seconds')")
    con.commit()
    con.close()


def _age_key(cid, hours):
    import sqlite3

    con = sqlite3.connect(database.DB_PATH)
    con.execute("UPDATE workers SET key_issued_at = datetime('now', ?) WHERE client_id = ?", (f"-{hours} hours", cid))
    con.commit()
    con.close()


# ---------------------------------------------------------------------------
# The heartbeat
# ---------------------------------------------------------------------------


class TestHeartbeat:
    def test_a_token_heartbeat_enrols_and_returns_the_key(self, client):
        token = _make_token()
        cid = _cid()
        resp = _heartbeat(client, token, cid)
        assert resp.status_code == 200, resp.text
        key = resp.json()["worker_key"]
        assert key and key != token and key != FLEET
        assert asyncio.run(database.get_worker_key_state(cid)) == (key, False)

    def test_the_own_key_then_confirms_it(self, client):
        token = _make_token()
        cid = _cid()
        key = _heartbeat(client, token, cid).json()["worker_key"]
        assert _heartbeat(client, key, cid).status_code == 200
        assert asyncio.run(database.get_worker_key_state(cid)) == (key, True)
        # And the token is spent for good.
        assert _heartbeat(client, token, cid).status_code == 401

    def test_a_used_token_is_refused_for_another_server(self, client):
        token = _make_token()
        _heartbeat(client, token, _cid())
        resp = _heartbeat(client, token, _cid())
        assert resp.status_code == 401
        assert "worker_key" not in resp.text

    @pytest.mark.parametrize("cid", ["server", "server-b", "ABCDEF0123456789ABCDEF0123456789", "1", ""])
    def test_a_token_enrols_only_a_worker_shaped_client_id(self, client, cid):
        token = _make_token()
        resp = client.post(
            "/api/workers/heartbeat",
            json={"name": "server-b", "client_id": cid},
            headers={"Authorization": f"Bearer {token}"},
        )
        assert resp.status_code in (400, 401)
        (row,) = asyncio.run(database.list_enrollment_tokens())
        assert row["used_at"] is None

    def test_the_shared_key_cannot_reissue_a_token_workers_key(self, client):
        """Whoever holds the shared key must not receive the key of a server that never held it."""
        token = _make_token()
        cid = _cid()
        key = _heartbeat(client, token, cid).json()["worker_key"]
        resp = _heartbeat(client, FLEET, cid)
        assert resp.status_code == 401
        assert key not in resp.text

    def test_control_the_shared_key_still_reissues_its_own_enrolment(self, client):
        cid = _cid()
        key = _heartbeat(client, FLEET, cid).json()["worker_key"]
        assert _heartbeat(client, FLEET, cid).json()["worker_key"] == key

    def test_a_shared_key_that_looks_like_a_token_keeps_the_shared_path(self, client):
        lookalike = "cpe_" + "x" * 40
        cid = _cid()
        with patch("app.main.FLEET_API_KEY", lookalike):
            resp = _heartbeat(client, lookalike, cid)
        assert resp.status_code == 200
        assert resp.json()["worker_key"]

    def test_an_own_key_that_looks_like_a_token_keeps_the_own_path(self, client):
        cid = _cid()
        asyncio.run(database.upsert_worker(client_id=cid, name="w"))
        own = "cpe_" + "y" * 40
        asyncio.run(database.set_worker_key(cid, own))
        assert _heartbeat(client, own, cid).status_code == 200
        assert asyncio.run(database.get_worker_key_state(cid)) == (own, True)


# ---------------------------------------------------------------------------
# Calls from the dashboard to the worker
# ---------------------------------------------------------------------------


class TestOutbound:
    def _headers(self, cid, worker_id=None):
        from app.main import _get_verified_worker_url

        worker = {
            "id": worker_id or asyncio.run(database.get_worker_id(cid)) or 1,
            "client_id": cid,
            "url": "http://192.168.1.20:8081",
            "status": "online",
            "system_info": "{}",
        }
        return asyncio.run(_get_verified_worker_url(worker))

    def test_an_unconfirmed_token_worker_never_gets_the_shared_key(self, client):
        from fastapi import HTTPException

        token = _make_token()
        cid = _cid()
        _heartbeat(client, token, cid)
        with patch("app.main.FLEET_API_KEY", FLEET), pytest.raises(HTTPException) as exc:
            self._headers(cid)
        assert exc.value.status_code == 503

    def test_a_confirmed_token_worker_gets_its_own_key(self, client):
        token = _make_token()
        cid = _cid()
        key = _heartbeat(client, token, cid).json()["worker_key"]
        _heartbeat(client, key, cid)
        with patch("app.main.FLEET_API_KEY", FLEET):
            _url, headers = self._headers(cid)
        assert headers["Authorization"] == f"Bearer {key}"

    def test_a_command_that_read_a_removed_token_worker_never_gets_the_shared_key(self, client):
        """The owner removes the worker while a command to it is on its way: removing it
        unbinds the token, and the command must not fall back to the shared key."""
        from fastapi import HTTPException

        token = _make_token()
        cid = _cid()
        _heartbeat(client, token, cid)
        worker_id = asyncio.run(database.get_worker_id(cid))
        asyncio.run(database.delete_worker(worker_id))
        with patch("app.main.FLEET_API_KEY", FLEET), pytest.raises(HTTPException) as exc:
            self._headers(cid, worker_id)
        assert exc.value.status_code == 503

    def test_control_a_shared_key_worker_still_gets_the_shared_key_while_pending(self, client):
        cid = _cid()
        _heartbeat(client, FLEET, cid)
        with patch("app.main.FLEET_API_KEY", FLEET):
            _url, headers = self._headers(cid)
        assert headers["Authorization"] == f"Bearer {FLEET}"


# ---------------------------------------------------------------------------
# The owner's endpoints
# ---------------------------------------------------------------------------

GOOD = {"name": "server-b", "ui_url": "http://192.168.1.10:8080", "address": "192.168.1.20"}


class TestEndpoints:
    def test_create_returns_the_token_once_and_a_command(self, client):
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            resp = client.post("/api/fleet/enrollment-tokens", json={**GOOD, "upgrade_mode": "managed"})
            listed = client.get("/api/fleet/enrollment-tokens").json()
        assert resp.status_code == 200, resp.text
        body = resp.json()
        assert body["token"].startswith("cpe_")
        assert f"CASHPILOT_ENROLL_TOKEN={body['token']}" in body["command"]
        assert "CASHPILOT_COMPOSE_DIR" in body["command"]
        assert body["state"] == "live"
        assert body["token"] not in str(listed)
        events = asyncio.run(database.get_audit_events(10))
        assert any(e["action"] == "enroll_token_create" for e in events)

    def test_announce_leaves_the_compose_dir_out(self, client):
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            body = client.post("/api/fleet/enrollment-tokens", json=GOOD).json()
        assert "CASHPILOT_COMPOSE_DIR" not in body["command"]

    def test_no_audit_row_means_no_token(self, client):
        with (
            patch("app.main.auth.get_current_user", return_value=OWNER),
            patch("app.main.database.add_audit_event", new_callable=AsyncMock, side_effect=RuntimeError("disk")),
        ):
            resp = client.post("/api/fleet/enrollment-tokens", json=GOOD)
        assert resp.status_code == 500
        assert "cpe_" not in resp.text
        (row,) = asyncio.run(database.list_enrollment_tokens())
        assert row["revoked_at"] is not None

    @pytest.mark.parametrize(
        ("field", "value"),
        [
            ("name", "server b"),
            ("name", "a" * 65),
            ("ui_url", "http://localhost:8080"),
            ("ui_url", "http://192.168.1.10:8080/x"),
            ("address", "8.8.8.8"),
            ("address", "127.0.0.1"),
            ("hostname", "server-b.example.com"),
        ],
    )
    def test_bad_fields_are_refused_by_name(self, client, field, value):
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            resp = client.post("/api/fleet/enrollment-tokens", json={**GOOD, field: value})
        assert resp.status_code == 400
        assert resp.json()["detail"]["field"] == field
        assert asyncio.run(database.list_enrollment_tokens()) == []

    def test_a_bad_mode_is_refused(self, client):
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            resp = client.post("/api/fleet/enrollment-tokens", json={**GOOD, "upgrade_mode": "auto"})
        assert resp.status_code == 400

    def test_a_writer_cannot_make_a_token(self, client):
        with patch("app.main.auth.get_current_user", return_value={"uid": 2, "u": "w", "r": "writer"}):
            resp = client.post("/api/fleet/enrollment-tokens", json=GOOD)
        assert resp.status_code in (401, 403)
        assert asyncio.run(database.list_enrollment_tokens()) == []

    def test_the_status_follows_the_worker(self, client):
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            body = client.post("/api/fleet/enrollment-tokens", json=GOOD).json()
            assert client.get(f"/api/fleet/enrollment-tokens/{body['id']}").json()["worker"] is None
        cid = _cid()
        key = _heartbeat(client, body["token"], cid).json()["worker_key"]
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            view = client.get(f"/api/fleet/enrollment-tokens/{body['id']}").json()
        assert view["state"] == "used"
        assert view["worker"]["enrollment"] == "pending"
        _heartbeat(client, key, cid)
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            view = client.get(f"/api/fleet/enrollment-tokens/{body['id']}").json()
        assert view["worker"]["enrollment"] == "confirmed"

    def test_revoke_then_the_token_is_refused(self, client):
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            body = client.post("/api/fleet/enrollment-tokens", json=GOOD).json()
            assert client.delete(f"/api/fleet/enrollment-tokens/{body['id']}").status_code == 200
            assert client.delete(f"/api/fleet/enrollment-tokens/{body['id']}").status_code == 409
        assert _heartbeat(client, body["token"], _cid()).status_code == 401


# ---------------------------------------------------------------------------
# The command and its fields
# ---------------------------------------------------------------------------


class TestFields:
    @pytest.mark.parametrize(
        ("raw", "want"),
        [
            ("http://192.168.1.10:8080", "http://192.168.1.10:8080"),
            ("http://192.168.1.10:8080/", "http://192.168.1.10:8080"),
            ("https://cashpilot.example.com", "https://cashpilot.example.com"),
            ("http://dash.lan:8080", "http://dash.lan:8080"),
        ],
    )
    def test_good_dashboard_addresses(self, raw, want):
        assert enrollment.check_ui_url(raw) == want

    @pytest.mark.parametrize(
        "raw",
        [
            "",
            "ftp://192.168.1.10",
            "http://192.168.1.10:8080/api",
            "http://192.168.1.10:8080?x=1",
            "http://192.168.1.10:8080#x",
            "http://user:pw@192.168.1.10:8080",
            "http://localhost:8080",
            "https://127.0.0.1",
            "http://cashpilot.example.com",
            "http://192.168.1.10:99999",
            "http://192.168.1.10:8080$(id)",
            "http://192.168.1.10 :8080",
            "https://exa'mple.com",
            # The new server itself, spelled so that it does not look like loopback.
            "https://0.0.0.0",
            "https://[::]",
            "https://[::ffff:127.0.0.1]",
            "https://[::ffff:0.0.0.0]",
            "https://0",
            "https://127.1",
            "https://2130706433",
            "https://0x7f.1",
            "https://0.1.2.3",
            # An IPv6 zone names an interface of the host that parses it, so it
            # means nothing on the new server, and it is free text.
            "https://[fd00::1%eth0]",
            "https://[fd00::1%25eth0;id]",
            "https://[fd00::1%x\x01y]",
            "https://cashpilot.example.com\x7f",
        ],
    )
    def test_bad_dashboard_addresses(self, raw):
        with pytest.raises(enrollment.InvalidField):
            enrollment.check_ui_url(raw)

    @pytest.mark.parametrize("raw", ["192.168.1.20", "10.0.0.5", "172.16.3.4", "100.101.102.103"])
    def test_good_bind_addresses(self, raw):
        assert enrollment.check_bind_ip(raw) == raw

    @pytest.mark.parametrize(
        "raw",
        [
            "",
            "0.0.0.0",
            "127.0.0.1",
            "8.8.8.8",
            "169.254.1.1",
            "224.0.0.1",
            "fd00::1",
            "192.168.1.20:8081",
            # Python calls these private, but the dashboard never sends its key to
            # them over plain http, so a worker there could never take a command.
            "198.18.0.5",
            "192.0.2.10",
            "198.51.100.7",
            "203.0.113.4",
            "0.0.0.1",
        ],
    )
    def test_bad_bind_addresses(self, raw):
        with pytest.raises(enrollment.InvalidField):
            enrollment.check_bind_ip(raw)

    def test_the_command_expands_nothing_from_the_values(self):
        token = enrollment.new_token()
        cmd = enrollment.build_command(
            token=token,
            name="server-b",
            ui_url="http://192.168.1.10:8080",
            bind_ip="192.168.1.20",
            worker_host="192.168.1.20",
            managed=False,
            ref="v3.4.1",
        )
        body = cmd.split("cat > .env <<'EOF'\n", 1)[1].split("\nEOF\n", 1)[0]
        assert body.splitlines() == [
            "CASHPILOT_UI_URL=http://192.168.1.10:8080",
            f"CASHPILOT_ENROLL_TOKEN={token}",
            "CASHPILOT_WORKER_NAME=server-b",
            "CASHPILOT_WORKER_URL=http://192.168.1.20:8081",
            "CASHPILOT_WORKER_BIND_ADDR=192.168.1.20",
        ]
        assert "/v3.4.1/docker-compose.worker.yml" in cmd
        assert "\nmkdir cashpilot-worker || " in cmd
        assert "CASHPILOT_API_KEY" not in cmd

    def test_the_command_refuses_a_ref_or_token_out_of_shape(self):
        args = dict(
            name="server-b",
            ui_url="http://192.168.1.10:8080",
            bind_ip="192.168.1.20",
            worker_host="192.168.1.20",
            managed=False,
        )
        with pytest.raises(enrollment.InvalidField):
            enrollment.build_command(token="cpe_a;b", ref="main", **args)
        with pytest.raises(enrollment.InvalidField):
            enrollment.build_command(token=enrollment.new_token(), ref="main;id", **args)

    @pytest.mark.parametrize(
        ("running", "ref"),
        [("3.4.1", "v3.4.1"), ("v3.4.1", "v3.4.1"), (" 3.4.1\n", "v3.4.1"), ("dev", "main"), ("", "main")],
    )
    def test_the_compose_file_matches_the_dashboard(self, running, ref):
        assert enrollment.compose_ref(running) == ref

    @pytest.mark.parametrize(
        ("raw", "want"), [("", "192.168.1.20"), ("  ", "192.168.1.20"), ("server-b.lan.", "server-b.lan")]
    )
    def test_good_worker_hosts(self, raw, want):
        assert enrollment.check_worker_host(raw, "192.168.1.20") == want

    @pytest.mark.parametrize("raw", [".", "...", "server-b.lan..", "server-b..lan", "8.8.8.8", "server-b.example.com"])
    def test_bad_worker_hosts(self, raw):
        with pytest.raises(enrollment.InvalidField):
            enrollment.check_worker_host(raw, "192.168.1.20")

    def test_tokens_are_long_and_distinct(self):
        tokens = {enrollment.new_token() for _ in range(50)}
        assert len(tokens) == 50
        assert all(re.fullmatch(r"cpe_[A-Za-z0-9_-]{43}", t) for t in tokens)


# ---------------------------------------------------------------------------
# The worker
# ---------------------------------------------------------------------------


class TestWorker:
    def test_the_heartbeat_presents_own_key_then_token_then_shared(self, monkeypatch):
        from app import worker_api as w

        monkeypatch.setattr(w, "ENROLL_TOKEN", "cpe_tok")
        monkeypatch.setattr(w, "API_KEY", "shared")
        monkeypatch.setattr(w, "_worker_key", None)
        assert w._heartbeat_key() == "cpe_tok"
        monkeypatch.setattr(w, "_worker_key", "own")
        assert w._heartbeat_key() == "own"
        monkeypatch.setattr(w, "ENROLL_TOKEN", "")
        monkeypatch.setattr(w, "_worker_key", None)
        assert w._heartbeat_key() == "shared"

    def test_the_token_never_signs_or_accepts_anything_else(self, monkeypatch):
        from app import worker_api as w

        monkeypatch.setattr(w, "ENROLL_TOKEN", "cpe_tok")
        monkeypatch.setattr(w, "API_KEY", "")
        monkeypatch.setattr(w, "_worker_key", None)
        assert w._active_key() == ""

    @pytest.mark.parametrize("shared", [None, "   "])
    def test_a_token_worker_makes_up_no_shared_key(self, tmp_path, shared):
        """Without a shared key in the env, the worker must not invent one in its container.

        A key of only spaces is no key: it must not switch the token path off.
        """
        import subprocess
        import sys

        env = {**os.environ, "CASHPILOT_ENROLL_TOKEN": "cpe_tok", "CASHPILOT_DATA_DIR": str(tmp_path)}
        env.pop("CASHPILOT_API_KEY", None)
        if shared is not None:
            env["CASHPILOT_API_KEY"] = shared
        code = (
            "from unittest.mock import patch\n"
            "with patch('app.fleet_key.resolve_fleet_key', side_effect=AssertionError('resolved')):\n"
            "    import app.worker_api as w\n"
            "print(repr(w.API_KEY))\n"
        )
        out = subprocess.run(
            [sys.executable, "-c", code], env=env, capture_output=True, text=True, timeout=120, check=False
        )
        assert out.returncode == 0, out.stderr[-2000:]
        assert out.stdout.strip().endswith("''")


# ---------------------------------------------------------------------------
# Found by review: removal, a lost key, the command on a real shell
# ---------------------------------------------------------------------------


def _drop_key(cid):
    import sqlite3

    con = sqlite3.connect(database.DB_PATH)
    con.execute("UPDATE workers SET api_key_enc = NULL WHERE client_id = ?", (cid,))
    con.commit()
    con.close()


class TestAfterRemoval:
    def _token_worker_removed(self, client):
        token = _make_token()
        cid = _cid()
        key = _heartbeat(client, token, cid).json()["worker_key"]
        assert _heartbeat(client, key, cid).status_code == 200
        asyncio.run(database.delete_worker(asyncio.run(database.get_worker_id(cid))))
        return token, cid

    def test_a_removed_token_worker_rejoins_with_the_shared_key_and_can_retry(self, client):
        """Same box, same client id, now set up with the shared key; its first reply is lost."""
        _, cid = self._token_worker_removed(client)
        first = _heartbeat(client, FLEET, cid)
        assert first.status_code == 200
        retry = _heartbeat(client, FLEET, cid)
        assert retry.status_code == 200, retry.text
        assert retry.json()["worker_key"] == first.json()["worker_key"]

    def test_the_old_token_never_returns_the_key_of_a_later_enrolment(self, client):
        token, cid = self._token_worker_removed(client)
        later = _heartbeat(client, FLEET, cid).json()["worker_key"]
        resp = _heartbeat(client, token, cid)
        assert resp.status_code == 401
        assert later not in resp.text

    def test_a_removed_worker_that_rejoins_with_the_shared_key_starts_in_announce(self, client):
        """Managed mode is a permission the owner gave that worker. Removing it takes it back."""
        from app.main import _worker_upgrade_mode

        token = _make_token(mode="managed")
        cid = _cid()
        _heartbeat(client, token, cid)
        asyncio.run(database.delete_worker(asyncio.run(database.get_worker_id(cid))))
        rejoined = _heartbeat(client, FLEET, cid).json()["worker_id"]
        worker = asyncio.run(database.get_worker(rejoined))
        assert _worker_upgrade_mode(asyncio.run(database.get_config()), worker) == "announce"


class TestLostKey:
    def test_the_shared_key_cannot_enrol_a_token_worker_whose_key_is_gone(self, client):
        """The dashboard can lose a stored key, for example after a new encryption key."""
        token = _make_token()
        cid = _cid()
        key = _heartbeat(client, token, cid).json()["worker_key"]
        assert _heartbeat(client, key, cid).status_code == 200
        _drop_key(cid)
        resp = _heartbeat(client, FLEET, cid)
        assert resp.status_code == 401
        assert "worker_key" not in resp.text

    def test_control_a_shared_key_worker_whose_key_is_gone_enrols_again(self, client):
        cid = _cid()
        key = _heartbeat(client, FLEET, cid).json()["worker_key"]
        assert _heartbeat(client, key, cid).status_code == 200
        _drop_key(cid)
        assert _heartbeat(client, FLEET, cid).json()["worker_key"]


class TestNoFleetKey:
    def test_no_token_while_the_dashboard_has_no_fleet_key(self, client):
        """Without a fleet key every later heartbeat fails, so the token would be spent for nothing."""
        with patch("app.main._require_owner", return_value=OWNER), patch("app.main.FLEET_API_KEY", ""):
            resp = client.post(
                "/api/fleet/enrollment-tokens",
                json={"name": "server-b", "ui_url": "http://192.168.1.10:8080", "address": "192.168.1.20"},
            )
        assert resp.status_code == 503
        assert asyncio.run(database.list_enrollment_tokens()) == []


_STUBS = {
    # Writes where -o says, as the real curl does; fails while $CURL_FAILS exists.
    "curl": (
        '#!/bin/sh\nif [ -e "$CURL_FAILS" ]; then exit 22; fi\n'
        'while [ $# -gt 0 ]; do case "$1" in -o) out=$2; shift;; esac; shift; done\n'
        "echo 'services: {}' > \"${out:-docker-compose.worker.yml}\"\n"
    ),
    "docker": (
        '#!/bin/sh\nif [ "$1 $2" = "container inspect" ]; then exit "${WORKER_RUNS:-1}"; fi\necho "$*" >> "$CALLS"\n'
    ),
}


def _run(tmp_path, folder, *, managed=False, worker_runs=False, curl_fails=False):
    import os
    import shutil
    import subprocess

    bash = shutil.which("bash")
    if not bash:
        pytest.skip("bash is not installed")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    for name, body in _STUBS.items():
        (bin_dir / name).write_text(body)
        (bin_dir / name).chmod(0o755)
    where = tmp_path / folder
    where.mkdir(exist_ok=True)
    cmd = enrollment.build_command(
        token=enrollment.new_token(),
        name="server-b",
        ui_url="http://192.168.1.10:8080",
        bind_ip="192.168.1.20",
        worker_host="192.168.1.20",
        managed=managed,
        ref="main",
    )
    calls = tmp_path / "calls"
    env = {
        "PATH": f"{bin_dir}:{os.environ['PATH']}",
        "CALLS": str(calls),
        "WORKER_RUNS": "0" if worker_runs else "1",
        "CURL_FAILS": str(tmp_path / "curl-fails"),
    }
    if curl_fails:
        (tmp_path / "curl-fails").touch()
    proc = subprocess.run([bash, "-c", cmd], cwd=where, env=env, capture_output=True, text=True, timeout=30)
    started = calls.read_text() if calls.exists() else ""
    return proc, where / "cashpilot-worker", started


@pytest.fixture
def plain_tmp():
    """A folder whose whole path the managed check accepts, wherever pytest keeps its own."""
    import shutil
    import tempfile

    root = Path(tempfile.mkdtemp(prefix="cp-enroll-", dir="/tmp")).resolve()
    yield root
    shutil.rmtree(root, ignore_errors=True)


class TestTheCommandOnAShell:
    def test_control_it_installs_in_a_plain_folder(self, plain_tmp):
        proc, made, started = _run(plain_tmp, "srv", managed=True)
        assert proc.returncode == 0, proc.stderr
        assert "compose -f docker-compose.worker.yml up -d" in started
        assert f"CASHPILOT_COMPOSE_DIR={made}\n" in (made / ".env").read_text()

    def test_it_stops_when_a_worker_already_runs_on_the_server(self, tmp_path):
        """Compose names the project after the folder, so another cashpilot-worker
        folder would recreate the running worker with this new .env."""
        proc, made, started = _run(tmp_path, "srv", worker_runs=True)
        assert proc.returncode != 0
        assert not made.exists()
        assert started == ""

    @pytest.mark.parametrize("folder", ["box$HOME", "my #2", "a b", "x,y", "q'uote"])
    def test_managed_stops_in_a_folder_the_env_file_would_misread(self, tmp_path, folder):
        proc, made, started = _run(tmp_path, folder, managed=True)
        assert proc.returncode != 0
        assert started == ""
        assert not (made / ".env").exists()

    def test_the_env_file_is_for_its_owner_only(self, plain_tmp):
        """It holds the token until the worker claims it."""
        proc, made, _ = _run(plain_tmp, "srv", managed=True)
        assert proc.returncode == 0, proc.stderr
        assert (made / ".env").stat().st_mode & 0o777 == 0o600

    def test_a_failed_download_leaves_nothing_so_the_same_command_runs_again(self, plain_tmp):
        proc, made, started = _run(plain_tmp, "srv", curl_fails=True)
        assert proc.returncode != 0
        assert not made.exists()
        assert started == ""
        (plain_tmp / "curl-fails").unlink()
        proc, made, started = _run(plain_tmp, "srv")
        assert proc.returncode == 0, proc.stderr
        assert "up -d" in started

    def test_announce_does_not_care_about_the_folder(self, tmp_path):
        proc, _, started = _run(tmp_path, "my #2")
        assert proc.returncode == 0, proc.stderr
        assert "up -d" in started


class TestRaces:
    def test_a_reissue_never_hands_out_the_key_of_a_worker_that_replaced_it(self, client):
        """Between the reissue decision and the reply, the owner removes the pending
        worker and a token enrols the same client id."""
        cid = _cid()
        first = _heartbeat(client, FLEET, cid).json()["worker_key"]
        real_upsert = database.upsert_worker
        replacement = {}

        async def upsert_after_replacement(**kwargs):
            await database.delete_worker(await database.get_worker_id(cid))
            token = enrollment.new_token()
            await database.create_enrollment_token(enrollment.token_hash(token), "b", "announce", 1, 3600, 20)
            got = await database.claim_enrollment_token(
                enrollment.token_hash(token), cid, "b", "replacement-key", 86400
            )
            replacement["key"] = got[0]
            return await real_upsert(**kwargs)

        with patch("app.main.database.upsert_worker", side_effect=upsert_after_replacement):
            resp = _heartbeat(client, FLEET, cid)
        assert replacement["key"] == "replacement-key"
        assert "replacement-key" not in resp.text
        assert resp.json().get("worker_key") in (None, first)

    def test_a_token_heartbeat_never_brings_back_a_removed_worker(self, client):
        """The owner removes the worker between the claim and the row update."""
        token = _make_token()
        cid = _cid()
        real_upsert = database.upsert_worker

        async def upsert_after_removal(**kwargs):
            await database.delete_worker(await database.get_worker_id(cid))
            return await real_upsert(**kwargs)

        with patch("app.main.database.upsert_worker", side_effect=upsert_after_removal):
            resp = _heartbeat(client, token, cid)
        assert resp.status_code == 401
        assert "worker_key" not in resp.text
        assert asyncio.run(database.get_worker_id(cid)) is None

    def test_a_token_heartbeat_never_rewrites_a_worker_enrolled_since(self, client):
        """The owner removes the worker after the claim, and the same client id enrols
        again with the shared key before this heartbeat's row update lands."""
        token = _make_token()
        cid = _cid()
        real_upsert = database.upsert_worker

        async def upsert_after_replacement(**kwargs):
            await database.delete_worker(await database.get_worker_id(cid))
            await real_upsert(client_id=cid, name="b", url="http://192.168.1.99:8081")
            return await real_upsert(**kwargs)

        with patch("app.main.database.upsert_worker", side_effect=upsert_after_replacement):
            resp = client.post(
                "/api/workers/heartbeat",
                json={"name": "server-b", "client_id": cid, "url": "http://192.168.1.66:8081"},
                headers={"Authorization": f"Bearer {token}"},
            )
        assert resp.status_code == 401
        assert "worker_key" not in resp.text
        worker = asyncio.run(database.get_worker(asyncio.run(database.get_worker_id(cid))))
        assert worker["url"] == "http://192.168.1.99:8081"

    @staticmethod
    def _beat(client, bearer, cid, url):
        return client.post(
            "/api/workers/heartbeat",
            json={"name": "server-b", "client_id": cid, "url": url},
            headers={"Authorization": f"Bearer {bearer}"},
        )

    @staticmethod
    async def _enrol_replacement(cid, real_upsert, url="http://192.168.1.22:8081"):
        """A token enrols ``cid`` and its first heartbeat lands. Returns (key, row id)."""
        token = enrollment.new_token()
        await database.create_enrollment_token(enrollment.token_hash(token), "b", "announce", 1, 3600, 20)
        key, _, row = await database.claim_enrollment_token(
            enrollment.token_hash(token), cid, "b", "replacement-key", 86400
        )
        await real_upsert(client_id=cid, name="b", url=url, only_row=row)
        return key, row

    def test_a_first_contact_with_the_shared_key_never_takes_over_a_token_enrolment(self, client):
        """The shared-key heartbeat found no row, then a token enrolled the same
        client id before its row was written."""
        cid = _cid()
        real_upsert = database.upsert_worker
        replacement = {}

        async def upsert_after_token(**kwargs):
            replacement["key"], replacement["row"] = await self._enrol_replacement(cid, real_upsert)
            return await real_upsert(**kwargs)

        with patch("app.main.database.upsert_worker", side_effect=upsert_after_token):
            resp = self._beat(client, FLEET, cid, "http://192.168.1.99:8081")
        assert resp.status_code == 401
        assert "worker_key" not in resp.text
        assert asyncio.run(database.get_worker(replacement["row"]))["url"] == "http://192.168.1.22:8081"
        assert asyncio.run(database.get_worker_key_state(cid)) == ("replacement-key", False)

    def test_an_own_key_heartbeat_never_rewrites_or_confirms_a_worker_enrolled_since(self, client):
        """The owner removes the worker during its own-key heartbeat, and a token
        enrols the same client id before the row update lands."""
        cid = _cid()
        own = _heartbeat(client, FLEET, cid).json()["worker_key"]
        real_upsert = database.upsert_worker
        replacement = {}

        async def upsert_after_replacement(**kwargs):
            await database.delete_worker(await database.get_worker_id(cid))
            replacement["key"], replacement["row"] = await self._enrol_replacement(cid, real_upsert)
            return await real_upsert(**kwargs)

        with patch("app.main.database.upsert_worker", side_effect=upsert_after_replacement):
            resp = self._beat(client, own, cid, "http://192.168.1.11:8081")
        assert resp.status_code == 401
        assert asyncio.run(database.get_worker(replacement["row"]))["url"] == "http://192.168.1.22:8081"
        # Still unconfirmed, so its own retry with the token still gets its key.
        assert asyncio.run(database.get_worker_key_state(cid)) == ("replacement-key", False)

    def test_a_reissue_never_rewrites_a_worker_enrolled_since(self, client):
        cid = _cid()
        _heartbeat(client, FLEET, cid)
        real_upsert = database.upsert_worker
        replacement = {}

        async def upsert_after_replacement(**kwargs):
            await database.delete_worker(await database.get_worker_id(cid))
            replacement["key"], replacement["row"] = await self._enrol_replacement(cid, real_upsert)
            return await real_upsert(**kwargs)

        with patch("app.main.database.upsert_worker", side_effect=upsert_after_replacement):
            resp = self._beat(client, FLEET, cid, "http://192.168.1.11:8081")
        assert resp.status_code == 401
        assert asyncio.run(database.get_worker(replacement["row"]))["url"] == "http://192.168.1.22:8081"

    def test_a_first_contact_never_hands_out_a_key_for_a_row_removed_meanwhile(self, client):
        cid = _cid()
        real_set = database.set_worker_key

        async def set_after_removal(*args, **kwargs):
            await database.delete_worker(await database.get_worker_id(cid))
            return await real_set(*args, **kwargs)

        with patch("app.main.database.set_worker_key", side_effect=set_after_removal):
            resp = _heartbeat(client, FLEET, cid)
        assert resp.status_code == 401
        assert "worker_key" not in resp.text


class TestTokenPathNeedsTheFleetKey:
    def test_a_token_is_not_spent_while_the_dashboard_has_no_fleet_key(self, client):
        token = _make_token()
        with patch("app.main.FLEET_API_KEY", ""):
            resp = _heartbeat(client, token, _cid())
        assert resp.status_code == 503
        (row,) = asyncio.run(database.list_enrollment_tokens())
        assert row["used_at"] is None


class TestRemoval:
    def test_a_failed_removal_leaves_the_worker_and_its_token_as_they_were(self, client):
        """A removal that fails half way must not leave writes behind for the next commit."""
        import sqlite3

        token = _make_token()
        cid = _cid()
        _heartbeat(client, token, cid)
        worker_id = asyncio.run(database.get_worker_id(cid))
        con = sqlite3.connect(database.DB_PATH)
        con.execute("INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (1, ?, 'x')", (worker_id,))
        con.execute("CREATE TRIGGER stop_it BEFORE DELETE ON proxied_copies BEGIN SELECT RAISE(ABORT, 'stopped'); END")
        con.commit()
        con.close()

        async def remove_then_write():
            with pytest.raises(Exception, match="stopped"):
                await database.delete_worker(worker_id)
            # Any later write on the shared connection commits what it holds.
            await database.set_config("power_currency", "EUR")

        asyncio.run(remove_then_write())
        assert asyncio.run(database.get_worker_id(cid)) == worker_id
        assert asyncio.run(database.worker_enrolled_by_token(cid)) is True


class TestRevokeAudit:
    def test_a_revoke_whose_audit_row_fails_still_answers_revoked(self, client):
        """The revoke has already happened: saying it failed would be false."""
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            body = client.post("/api/fleet/enrollment-tokens", json=GOOD).json()
            with patch("app.main.database.add_audit_event", new_callable=AsyncMock, side_effect=RuntimeError("locked")):
                resp = client.delete(f"/api/fleet/enrollment-tokens/{body['id']}")
        assert resp.status_code == 200, resp.text
        assert asyncio.run(database.get_enrollment_token(body["id"]))["revoked_at"]


# ---------------------------------------------------------------------------
# The Add a box panel
# ---------------------------------------------------------------------------


class TestPanel:
    def _enrolled(self, client):
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            body = client.post("/api/fleet/enrollment-tokens", json=GOOD).json()
        cid = _cid()
        key = _heartbeat(client, body["token"], cid).json()["worker_key"]
        _heartbeat(client, key, cid)
        self.cid = cid
        return body["id"]

    def test_the_probe_says_when_the_dashboard_reaches_the_worker(self, client):
        token_id = self._enrolled(client)
        with (
            patch("app.main.auth.get_current_user", return_value=OWNER),
            patch("app.main._proxy_to_worker", new_callable=AsyncMock, return_value={"client_id": self.cid}) as send,
        ):
            view = client.get(f"/api/fleet/enrollment-tokens/{token_id}?probe=1").json()
        assert view["worker"]["reachable"] is True
        assert send.await_args.args[1:3] == ("GET", "/api/status")

    @pytest.mark.parametrize("answer", [{}, [], None, {"client_id": "ab" * 16}])
    def test_a_json_answer_from_something_other_than_this_worker_reads_as_unreachable(self, client, answer):
        """Another service, or another worker, at the address this worker reported."""
        token_id = self._enrolled(client)
        with (
            patch("app.main.auth.get_current_user", return_value=OWNER),
            patch("app.main._proxy_to_worker", new_callable=AsyncMock, return_value=answer),
        ):
            view = client.get(f"/api/fleet/enrollment-tokens/{token_id}?probe=1").json()
        assert view["worker"]["reachable"] is False
        assert view["worker"]["error"]

    def test_the_probe_says_why_it_cannot(self, client):
        from fastapi import HTTPException

        token_id = self._enrolled(client)
        with (
            patch("app.main.auth.get_current_user", return_value=OWNER),
            patch(
                "app.main._proxy_to_worker",
                new_callable=AsyncMock,
                side_effect=HTTPException(status_code=502, detail="connection refused"),
            ),
        ):
            view = client.get(f"/api/fleet/enrollment-tokens/{token_id}?probe=1").json()
        assert view["worker"]["reachable"] is False
        assert view["worker"]["error"] == "connection refused"

    def test_a_worker_url_that_answers_with_something_else_reads_as_unreachable(self, client):
        """A 200 that is not JSON (another web server at that address) must not turn into a 500."""
        token_id = self._enrolled(client)
        with (
            patch("app.main.auth.get_current_user", return_value=OWNER),
            patch(
                "app.main._proxy_to_worker",
                new_callable=AsyncMock,
                side_effect=json.JSONDecodeError("Expecting value", "<html>", 0),
            ),
        ):
            resp = client.get(f"/api/fleet/enrollment-tokens/{token_id}?probe=1")
        assert resp.status_code == 200, resp.text
        assert resp.json()["worker"]["reachable"] is False
        assert resp.json()["worker"]["error"]

    def test_no_probe_before_the_key_is_confirmed(self, client):
        with patch("app.main.auth.get_current_user", return_value=OWNER):
            body = client.post("/api/fleet/enrollment-tokens", json=GOOD).json()
        _heartbeat(client, body["token"], _cid())
        with (
            patch("app.main.auth.get_current_user", return_value=OWNER),
            patch("app.main._proxy_to_worker", new_callable=AsyncMock) as send,
        ):
            view = client.get(f"/api/fleet/enrollment-tokens/{body['id']}?probe=1").json()
        send.assert_not_awaited()
        assert "reachable" not in view["worker"]

    @pytest.mark.parametrize(("role", "shown"), [("owner", True), ("writer", False), ("viewer", False)])
    def test_only_the_owner_sees_the_panel(self, client, role, shown):
        with patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "u", "r": role}):
            page = client.get("/fleet")
        assert page.status_code == 200
        assert ('id="enroll-form"' in page.text) is shown


# ---------------------------------------------------------------------------
# The pasted block, run: the worker compose file reads the socket proxy's
# policy from the file next to it, so the block downloads both.
# ---------------------------------------------------------------------------


class TestTheCommandFetchesThePolicyFile:
    TOKEN = "cpe_" + "a" * 40

    def _run(self, tmp_path: Path, compose: str, policy_fails: bool = False):
        import subprocess

        tools = tmp_path / "bin"
        tools.mkdir()
        # curl -fsSL -o FILE URL: write a fixture per URL, or fail like a 404.
        (tools / "curl").write_text(
            "#!/usr/bin/env bash\n"
            'out=$3; url=$4; echo "$url" >> "$LOG"\n'
            'case "$url" in\n'
            '  */docker-compose.worker.yml) printf "%s" "$COMPOSE" > "$out";;\n'
            '  */cashpilot-socket-policy.yaml) [ -z "$POLICY_FAILS" ] || exit 22; printf "policy\\n" > "$out";;\n'
            "  *) exit 22;;\n"
            "esac\n"
        )
        (tools / "docker").write_text(
            '#!/usr/bin/env bash\n[ "$1" = container ] && exit 1\necho "docker $*" >> "$LOG"\n'
        )
        for tool in tools.iterdir():
            tool.chmod(0o755)
        command = enrollment.build_command(
            token=self.TOKEN,
            name="server-b",
            ui_url="http://192.168.1.10:8080",
            bind_ip="192.168.1.20",
            worker_host="192.168.1.20",
            managed=False,
            ref="v9.9.9",
        )
        work = tmp_path / "work"
        work.mkdir()
        log = tmp_path / "log"
        env = {
            **os.environ,
            "PATH": f"{tools}:{os.environ['PATH']}",
            "COMPOSE": compose,
            "LOG": str(log),
            "POLICY_FAILS": "1" if policy_fails else "",
        }
        done = subprocess.run(["bash", "-c", command], cwd=work, env=env, capture_output=True, text=True)
        return done, work / "cashpilot-worker", (log.read_text().splitlines() if log.exists() else [])

    def test_a_compose_file_that_reads_the_policy_file_gets_it_from_the_same_ref(self, tmp_path):
        compose = "configs:\n  cashpilot_socket_policy:\n    file: ./cashpilot-socket-policy.yaml\n"
        done, folder, log = self._run(tmp_path, compose)
        assert done.returncode == 0, done.stderr
        assert (folder / "docker-compose.worker.yml").read_text() == compose
        policy = folder / "cashpilot-socket-policy.yaml"
        assert policy.read_text() == "policy\n"
        assert policy.stat().st_mode & 0o777 == 0o644
        assert (folder / ".env").stat().st_mode & 0o777 == 0o600
        assert f"{enrollment.RAW_BASE}/v9.9.9/cashpilot-socket-policy.yaml" in log
        assert log[-1] == "docker compose -f docker-compose.worker.yml up -d"

    def test_an_older_compose_file_with_the_policy_inline_gets_no_policy_file(self, tmp_path):
        compose = "configs:\n  cashpilot_socket_policy:\n    content: |\n      listen: {}\n"
        done, folder, log = self._run(tmp_path, compose)
        assert done.returncode == 0, done.stderr
        assert sorted(p.name for p in folder.iterdir()) == [".env", "docker-compose.worker.yml"]
        assert not any("cashpilot-socket-policy.yaml" in line for line in log)

    def test_a_failed_policy_download_leaves_nothing_and_starts_nothing(self, tmp_path):
        compose = "configs:\n  cashpilot_socket_policy:\n    file: ./cashpilot-socket-policy.yaml\n"
        done, folder, log = self._run(tmp_path, compose, policy_fails=True)
        assert done.returncode != 0
        assert not folder.exists()
        assert not any(line.startswith("docker compose") for line in log)

    def test_the_policy_file_name_is_the_one_the_compose_files_read(self):
        from app import socket_policy

        assert enrollment.POLICY_FILE == socket_policy.POLICY_FILE
