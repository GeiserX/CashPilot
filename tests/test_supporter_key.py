"""The optional supporter key: offline check, the issuing script, the Settings routes.

Every key here is signed with a throwaway keypair made in the test. The real
signing key is never in the repository, and no test needs it.
"""

from __future__ import annotations

import asyncio
import base64
import importlib.util
import json
import re
from datetime import date
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, NoEncryption, PrivateFormat, PublicFormat
from fastapi.testclient import TestClient

from app import database, supporter_key

ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("issue_supporter_key", ROOT / "scripts/issue_supporter_key.py")
issue = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(issue)

DAY = date(2026, 12, 9)


def _pair() -> tuple[Ed25519PrivateKey, dict[str, str]]:
    private = Ed25519PrivateKey.generate()
    raw = private.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
    return private, {"t1": base64.b64encode(raw).decode()}


def _signed(private: Ed25519PrivateKey, payload: dict) -> str:
    """A key over any payload, for the cases the script refuses to make."""
    raw = json.dumps(payload).encode()
    return "CPC1" + base64.b32encode(raw + private.sign(raw)).decode().rstrip("=")


class TestVerify:
    def test_a_key_from_the_script_verifies_with_its_name_and_date(self):
        private, keys = _pair()
        key = issue.sign(private, "t1", DAY, "Ada Lovelace")
        assert key.startswith("CPC1-")
        assert supporter_key.verify(key, keys) == supporter_key.Supporter(
            kid="t1", issued="2026-12-09", name="Ada Lovelace"
        )

    def test_the_name_is_optional(self):
        private, keys = _pair()
        assert supporter_key.verify(issue.sign(private, "t1", DAY), keys).name is None

    @pytest.mark.parametrize(
        "mangle",
        [
            str.lower,
            lambda k: k.replace("-", ""),
            lambda k: k.replace("-", " "),
            lambda k: "\n  " + k.replace("-", "\n") + "\n",
            lambda k: "-".join(k.replace("-", "")),
        ],
        ids=["lower case", "no dashes", "spaces", "line breaks", "a dash between every letter"],
    )
    def test_a_paste_keeps_working_whatever_the_dashes_spaces_and_case(self, mangle):
        private, keys = _pair()
        key = issue.sign(private, "t1", DAY, "Ada")
        assert supporter_key.verify(mangle(key), keys).name == "Ada"

    def test_a_key_signed_by_another_key_is_refused(self):
        private, _ = _pair()
        _, other = _pair()
        assert supporter_key.verify(issue.sign(private, "t1", DAY), other) is None

    def test_a_changed_payload_breaks_the_signature(self):
        private, keys = _pair()
        key = issue.sign(private, "t1", DAY, "Ada").replace("-", "")
        blob = bytearray(base64.b32decode(key[4:] + "=" * (-len(key[4:]) % 8)))
        blob[blob.index(b"Ada")] = ord("E")  # "Eda"
        forged = "CPC1" + base64.b32encode(bytes(blob)).decode().rstrip("=")
        assert supporter_key.verify(forged, keys) is None

    def test_an_unknown_key_id_is_refused(self):
        private, keys = _pair()
        assert supporter_key.verify(issue.sign(private, "t9", DAY), keys) is None

    @pytest.mark.parametrize(
        "payload",
        [
            {"v": 2, "kid": "t1", "iat": "2026-12-09"},
            {"kid": "t1", "iat": "2026-12-09"},
            {"v": 1, "kid": "t1"},
            {"v": 1, "kid": "t1", "iat": "2026-13-40"},
            {"v": 1, "kid": "t1", "iat": "9 Dec 2026"},
            {"v": 1, "kid": "t1", "iat": "2026-12-09", "name": 7},
            {"v": 1, "kid": 1, "iat": "2026-12-09"},
        ],
    )
    def test_a_signed_payload_of_the_wrong_shape_is_refused(self, payload):
        private, keys = _pair()
        assert supporter_key.verify(_signed(private, payload), keys) is None

    def test_control_and_bidi_characters_are_dropped_from_the_name(self):
        private, keys = _pair()
        key = _signed(private, {"v": 1, "kid": "t1", "iat": "2026-12-09", "name": "Ada\u202e\x00\x1b Bob\u2066"})
        assert supporter_key.verify(key, keys).name == "Ada Bob"

    @pytest.mark.parametrize("version", [True, 1.0, "1"])
    def test_the_version_must_be_the_integer_1(self, version):
        private, keys = _pair()
        assert supporter_key.verify(_signed(private, {"v": version, "kid": "t1", "iat": "2026-12-09"}), keys) is None

    def test_a_payload_with_a_duplicate_field_is_refused(self):
        private, keys = _pair()
        raw = b'{"v":1,"kid":"t1","iat":"2026-12-09","name":"A","name":"B"}'
        key = "CPC1" + base64.b32encode(raw + private.sign(raw)).decode().rstrip("=")
        assert supporter_key.verify(key, keys) is None

    def test_a_long_or_odd_name_is_tidied_not_refused(self):
        private, keys = _pair()
        key = _signed(private, {"v": 1, "kid": "t1", "iat": "2026-12-09", "name": "  A\n" + "b" * 100})
        assert supporter_key.verify(key, keys).name == "A " + "b" * 62

    @pytest.mark.parametrize(
        "text",
        [None, 42, "", "CPC1", "CPC1AAAA", "not a key", "CPC1" + "A" * 2000, "CPC1!!!!", "CPC1" + "A" * 9],
    )
    def test_anything_else_is_none_and_never_an_exception(self, text):
        _, keys = _pair()
        assert supporter_key.verify(text, keys) is None

    def test_the_shipped_public_key_is_a_real_ed25519_key(self):
        assert supporter_key.PUBLIC_KEYS, "no public key: every supporter key would be refused"
        for public in supporter_key.PUBLIC_KEYS.values():
            assert len(base64.b64decode(public, validate=True)) == 32

    def test_no_private_key_is_in_the_repository(self):
        tracked = [ROOT / "app/supporter_key.py", ROOT / "scripts/issue_supporter_key.py"]
        assert not any("PRIVATE KEY-----" in p.read_text() for p in tracked)


class TestScript:
    def _pem(self, private: Ed25519PrivateKey) -> bytes:
        return private.private_bytes(Encoding.PEM, PrivateFormat.PKCS8, NoEncryption())

    def test_reads_the_key_from_a_file(self, tmp_path, capsys):
        private, keys = _pair()
        path = tmp_path / "k.pem"
        path.write_bytes(self._pem(private))
        assert issue.main(["--key-file", str(path), "--kid", "t1", "--name", "Ada", "--date", "2026-12-09"]) == 0
        out = capsys.readouterr().out.strip()
        assert supporter_key.verify(out, keys).issued == "2026-12-09"

    def test_reads_the_key_from_the_environment(self, monkeypatch, capsys):
        private, keys = _pair()
        monkeypatch.setenv(issue.ENV, self._pem(private).decode())
        assert issue.main(["--kid", "t1"]) == 0
        assert supporter_key.verify(capsys.readouterr().out, keys) is not None

    def test_without_a_key_it_stops(self, monkeypatch):
        monkeypatch.delenv(issue.ENV, raising=False)
        with pytest.raises(SystemExit):
            issue.main([])

    def test_refuses_a_name_with_control_or_bidi_characters(self, tmp_path):
        private, _ = _pair()
        path = tmp_path / "k.pem"
        path.write_bytes(self._pem(private))
        with pytest.raises(SystemExit):
            issue.main(["--key-file", str(path), "--name", "Ada\u202eBob"])

    def test_refuses_a_name_the_app_would_cut(self, tmp_path):
        private, _ = _pair()
        path = tmp_path / "k.pem"
        path.write_bytes(self._pem(private))
        with pytest.raises(SystemExit):
            issue.main(["--key-file", str(path), "--name", "x" * 65])


def test_nothing_in_the_app_reads_the_key_but_the_settings_routes():
    """The key unlocks nothing: only Settings > About's own routes may look at it."""
    pattern = re.compile(r"\bsupporter_key\b")
    readers = sorted(
        str(p.relative_to(ROOT))
        for p in (ROOT / "app").rglob("*.py")
        if p.name != "supporter_key.py" and pattern.search(p.read_text(encoding="utf-8"))
    )
    # database.py names it only to mark it a secret, so GET /api/config masks it.
    assert readers == ["app/database.py", "app/routers/supporter.py"]
    assert database._is_secret_key(supporter_key.CONFIG_KEY)


@pytest.fixture
def tmp_db(tmp_path):
    with patch.object(database, "DB_DIR", tmp_path), patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"):
        asyncio.run(database.init_db())
        yield


def _as(role):
    users = {
        "owner": {"uid": 1, "u": "admin", "r": "owner"},
        "writer": {"uid": 2, "u": "writer", "r": "writer"},
        "viewer": {"uid": 3, "u": "viewer", "r": "viewer"},
    }
    return patch("app.main.auth.get_current_user", return_value=users[role])


@pytest.mark.usefixtures("tmp_db")
class TestRoutes:
    def _client(self):
        from app import main

        return TestClient(main.app, raise_server_exceptions=False)

    @pytest.fixture
    def private(self, monkeypatch):
        private, keys = _pair()
        monkeypatch.setattr(supporter_key, "PUBLIC_KEYS", keys)
        return private

    @pytest.mark.parametrize(("role", "code"), [("owner", 200), ("writer", 403), ("viewer", 403)])
    def test_owner_only(self, role, code):
        with _as(role):
            assert self._client().get("/api/supporter-key").status_code == code
            assert self._client().put("/api/supporter-key", json={"key": "CPC1-X"}).status_code in (
                (400,) if code == 200 else (code,)
            )
            assert self._client().delete("/api/supporter-key").status_code == code

    def test_the_stored_key_is_encrypted_and_never_in_the_config_api(self, private):
        key = issue.sign(private, "t1", DAY, "Ada")
        with _as("owner"):
            self._client().put("/api/supporter-key", json={"key": key})
            config = self._client().get("/api/config").json()
        flat = key.replace("-", "")
        assert flat not in json.dumps(config)
        assert config["_secrets"][supporter_key.CONFIG_KEY] is True

        async def raw():
            db = await database._get_db()
            try:
                cur = await db.execute("SELECT value FROM config WHERE key = ?", (supporter_key.CONFIG_KEY,))
                return (await cur.fetchone())["value"]
            finally:
                await db.close()

        assert asyncio.run(raw()) != flat

    def test_no_key_shows_no_mark(self):
        with _as("owner"):
            body = self._client().get("/api/supporter-key").json()
        assert body == {"supporter": False, "name": None, "issued": None, "stored": False}

    def test_a_valid_key_is_stored_shows_the_mark_and_never_comes_back(self, private):
        key = issue.sign(private, "t1", DAY, "Ada")
        with _as("owner"):
            res = self._client().put("/api/supporter-key", json={"key": key.lower()})
            again = self._client().get("/api/supporter-key").json()
        assert res.status_code == 200
        assert res.json() == again == {"supporter": True, "name": "Ada", "issued": "2026-12-09", "stored": True}
        assert key.replace("-", "") not in json.dumps(again)
        assert asyncio.run(database.get_config(supporter_key.CONFIG_KEY)) == key.replace("-", "")

    @pytest.mark.parametrize("body", [{"key": "CPC1-NOPE"}, {"key": 5}, {}, ["x"]])
    def test_an_invalid_key_is_a_400_and_stores_nothing(self, private, body):
        with _as("owner"):
            res = self._client().put("/api/supporter-key", json=body)
        assert res.status_code == 400
        assert res.json()["detail"]
        assert asyncio.run(database.get_config(supporter_key.CONFIG_KEY)) is None

    def test_remove_clears_it(self, private):
        with _as("owner"):
            self._client().put("/api/supporter-key", json={"key": issue.sign(private, "t1", DAY)})
            res = self._client().delete("/api/supporter-key")
        assert res.json()["supporter"] is False
        assert asyncio.run(database.get_config(supporter_key.CONFIG_KEY)) is None

    @pytest.mark.parametrize("method", ["PUT", "DELETE"])
    def test_audit_failure_keeps_the_committed_change_successful(self, private, caplog, method):
        key = issue.sign(private, "t1", DAY, "Ada")
        normalized = supporter_key.normalize(key)
        client = self._client()
        with _as("owner"):
            if method == "DELETE":
                assert client.put("/api/supporter-key", json={"key": key}).status_code == 200
            audit = AsyncMock(side_effect=RuntimeError(normalized))
            with patch.object(database, "add_audit_event", audit):
                response = (
                    client.put("/api/supporter-key", json={"key": key})
                    if method == "PUT"
                    else client.delete("/api/supporter-key")
                )

        audit.assert_awaited_once()
        stored = method == "PUT"
        assert asyncio.run(database.get_config(supporter_key.CONFIG_KEY)) == (normalized if stored else None)
        assert response.status_code == 200
        assert response.json()["stored"] is stored
        assert "Could not write supporter key audit event" in caplog.text
        assert normalized not in caplog.text

    def test_a_stored_key_that_no_longer_verifies_shows_no_mark_but_can_be_removed(self, private):
        asyncio.run(database.set_config(supporter_key.CONFIG_KEY, "CPC1GARBAGE"))
        with _as("owner"):
            body = self._client().get("/api/supporter-key").json()
        assert body["supporter"] is False and body["stored"] is True
