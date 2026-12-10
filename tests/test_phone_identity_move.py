"""A phone moves its worker from its old Android ID name to its install id.

CashPilot for Android 1.1.0 and older named a phone "<maker> <model> (<first 8
of the Android ID>)", and that name is its client id on the server. The app now
makes a random install id. A phone that paired before reports under the old
name with ``new_client_id`` set, and the server moves the worker row to that
id, so the phone can stop sending anything derived from the Android ID.

The rules held here: one worker before and after (no duplicate), the row keeps
its id, key and settings, only the worker's own key can move it, and a lost
reply or a removed worker never makes a second worker under the old name.
"""

from __future__ import annotations

import asyncio
import os
import uuid
from unittest.mock import AsyncMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest

from app import database

FLEET = "test-fleet-key"
OLD = "Google Pixel 7 (a1b2c3d4)"
PHONE_INFO = {"os": "Android", "device_type": "android"}


def _iid() -> str:
    return uuid.uuid4().hex


@pytest.fixture
def db(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "move.db")
    asyncio.run(database.init_db())
    return database


@pytest.fixture
def client(db):
    from fastapi.testclient import TestClient

    from app.main import app

    with patch("app.main.FLEET_API_KEY", FLEET):
        yield TestClient(app, raise_server_exceptions=False)


def _beat(client, bearer, *, name=OLD, client_id="", new_client_id="", info=None):
    body = {"name": name, "system_info": PHONE_INFO if info is None else info}
    if client_id:
        body["client_id"] = client_id
    if new_client_id:
        body["new_client_id"] = new_client_id
    return client.post("/api/workers/heartbeat", json=body, headers={"Authorization": f"Bearer {bearer}"})


def _paired_phone(client) -> tuple[int, str]:
    """A phone paired the old way: enrolled under its old name, key confirmed."""
    first = _beat(client, FLEET)
    assert first.status_code == 200, first.text
    key = first.json()["worker_key"]
    assert _beat(client, key).status_code == 200
    return first.json()["worker_id"], key


def _workers() -> list[dict]:
    return asyncio.run(database.list_workers())


class TestTheMove:
    def test_the_worker_moves_to_the_install_id_and_keeps_its_row_and_key(self, client):
        row, key = _paired_phone(client)
        iid = _iid()
        r = _beat(client, key, new_client_id=iid)
        assert r.status_code == 200, r.text
        assert r.json()["client_id"] == iid
        assert r.json()["worker_id"] == row
        workers = _workers()
        assert [(w["id"], w["client_id"]) for w in workers] == [(row, iid)]
        assert asyncio.run(database.get_worker_key_state(iid)) == (key, True)

    def test_after_the_move_the_phone_reports_under_its_install_id(self, client):
        row, key = _paired_phone(client)
        iid = _iid()
        _beat(client, key, new_client_id=iid)
        r = _beat(client, key, name=f"Google Pixel 7 ({iid[:8]})", client_id=iid)
        assert r.status_code == 200, r.text
        assert r.json()["worker_id"] == row
        assert [(w["id"], w["client_id"], w["name"]) for w in _workers()] == [(row, iid, f"Google Pixel 7 ({iid[:8]})")]

    def test_the_old_name_is_gone_from_the_server(self, client):
        _, key = _paired_phone(client)
        _beat(client, key, new_client_id=_iid())
        assert asyncio.run(database.get_worker_id(OLD)) is None

    def test_the_workers_settings_move_with_it(self, client):
        row, key = _paired_phone(client)
        asyncio.run(database.set_config(f"worker_{OLD}_watts", "7"))
        asyncio.run(database.set_config(f"worker_{OLD}_unmetered", "1"))
        iid = _iid()
        _beat(client, key, new_client_id=iid)
        config = asyncio.run(database.get_config())
        assert config[f"worker_{iid}_watts"] == "7"
        assert config[f"worker_{iid}_unmetered"] == "1"
        assert not any(k.startswith(f"worker_{OLD}_") for k in config)

    def test_a_lost_reply_does_not_make_a_second_worker(self, client):
        """The server moved the row, but the phone never heard: it sends the old name again."""
        row, key = _paired_phone(client)
        iid = _iid()
        _beat(client, key, new_client_id=iid)
        again = _beat(client, key, new_client_id=iid)
        assert again.status_code == 200, again.text
        assert again.json()["client_id"] == iid
        assert [(w["id"], w["client_id"]) for w in _workers()] == [(row, iid)]

    def test_a_removed_worker_comes_back_under_the_install_id(self, client):
        row, key = _paired_phone(client)
        asyncio.run(database.delete_worker(row))
        iid = _iid()
        # The phone's own key is gone with the row: refused, then it enrols again with the shared key.
        assert _beat(client, key, new_client_id=iid).status_code == 401
        r = _beat(client, FLEET, new_client_id=iid)
        assert r.status_code == 200, r.text
        assert r.json()["client_id"] == iid
        assert [w["client_id"] for w in _workers()] == [iid]


class TestOverlappingReports:
    """The phone gave up on a report and sent the next while the first was still moving the worker."""

    def test_moved_after_the_lookup_but_before_the_key_check(self, client):
        from app import main

        row, key = _paired_phone(client)
        iid = _iid()
        start = main._phone_move_start

        async def other_report_moves_it(body, cid):
            found = await start(body, cid)
            assert await database.move_worker_client_id(row, OLD, iid)
            return found

        with patch("app.main._phone_move_start", other_report_moves_it):
            r = _beat(client, key, new_client_id=iid)
        assert r.status_code == 200, r.text
        assert r.json()["client_id"] == iid
        assert [(w["id"], w["client_id"]) for w in _workers()] == [(row, iid)]
        assert asyncio.run(database.get_worker_key_state(iid)) == (key, True)

    def test_moved_after_the_key_check(self, client):
        from app import main

        row, key = _paired_phone(client)
        iid = _iid()
        check = main._authenticate_worker_heartbeat

        async def other_report_moves_it(request, cid):
            state = await check(request, cid)
            assert await database.move_worker_client_id(row, OLD, iid)
            return state

        with patch("app.main._authenticate_worker_heartbeat", other_report_moves_it):
            r = _beat(client, key, new_client_id=iid)
        assert r.status_code == 200, r.text
        assert r.json()["client_id"] == iid
        assert [(w["id"], w["client_id"]) for w in _workers()] == [(row, iid)]

    def test_a_wrong_key_is_still_refused(self, client):
        _paired_phone(client)
        assert _beat(client, "not-the-key", new_client_id=_iid()).status_code == 401


class TestASharedKeyReportDuringAMove:
    def test_it_never_enrols_a_second_worker_under_the_old_name(self, client):
        """Its lookup found the old name; the phone's own-key report moved the worker before its key check."""
        from app import main

        row, _ = _paired_phone(client)
        iid = _iid()
        start = main._phone_move_start

        async def other_report_moves_it(body, cid):
            found = await start(body, cid)
            assert await database.move_worker_client_id(row, OLD, iid)
            return found

        with patch("app.main._phone_move_start", other_report_moves_it):
            r = _beat(client, FLEET, new_client_id=iid)
        # The moved worker has a confirmed key, so the shared key is refused there.
        assert r.status_code == 401, r.text
        assert [(w["id"], w["client_id"]) for w in _workers()] == [(row, iid)]


class TestWhatTheServerHoldsMoves:
    def test_an_alert_the_sweep_stores_after_the_move_lands_under_the_install_id(self, client):
        """The sweep read the worker before the move and stores its alert after it."""
        from app import main

        row, _ = _paired_phone(client)
        snapshot = next(w for w in _workers() if w["id"] == row)
        iid = _iid()
        assert asyncio.run(database.move_worker_client_id(row, OLD, iid))
        try:
            with patch("app.main._push_alert", new=AsyncMock(return_value=True)):
                asyncio.run(main._raise_worker_offline_alert(snapshot))
            assert [a["subject"] for a in asyncio.run(database.list_alerts())] == [iid]
            assert any(a.get("client_id") == iid for a in main._collector_alerts)
            assert not any(a.get("client_id") == OLD for a in main._collector_alerts)
        finally:
            main._collector_alerts[:] = [a for a in main._collector_alerts if a.get("client_id") not in (OLD, iid)]
            main._worker_last_offline_push.pop(iid, None)
            main._worker_last_offline_push.pop(OLD, None)

    def test_a_failed_push_sent_before_the_move_releases_the_floor_after_it(self, client):
        from app import main

        iid = _iid()
        main._moved_worker_ids[OLD] = iid
        main._worker_last_offline_push[iid] = 1.0
        try:
            with (
                patch("app.main.notify_prefs.should_push", return_value=True),
                patch("app.main.notify.send", new=AsyncMock(return_value=0)),
                patch("app.main.notify.is_enabled", return_value=True),
                patch("app.main.database.delete_alert", new=AsyncMock(return_value=True)),
            ):
                asyncio.run(main._push_alert("worker", OLD, "offline", "offline", 1))
            assert iid not in main._worker_last_offline_push
        finally:
            main._moved_worker_ids.pop(OLD, None)
            main._worker_last_offline_push.pop(iid, None)

    def test_an_offline_alert_moves_and_can_clear(self, client):
        from app import main

        row, key = _paired_phone(client)
        asyncio.run(database.record_alert("worker", OLD, "offline"))
        main._worker_online_streak[OLD] = 2
        iid = _iid()
        try:
            _beat(client, key, new_client_id=iid)
            subjects = [a["subject"] for a in asyncio.run(database.list_alerts())]
            assert subjects == [iid]
            assert main._worker_online_streak.get(iid) == 2
            assert OLD not in main._worker_online_streak
        finally:
            main._worker_online_streak.pop(iid, None)
            main._worker_online_streak.pop(OLD, None)


class TestWhenItDoesNotMove:
    def test_the_shared_key_cannot_move_a_worker(self, client):
        """A worker still in its enrolment window takes the shared key, which every worker holds."""
        first = _beat(client, FLEET)
        row = first.json()["worker_id"]
        r = _beat(client, FLEET, new_client_id=_iid())
        assert r.status_code == 200, r.text
        assert r.json()["client_id"] == OLD
        assert [(w["id"], w["client_id"]) for w in _workers()] == [(row, OLD)]

    def test_an_install_id_in_use_is_never_taken(self, client):
        row, key = _paired_phone(client)
        iid = _iid()
        other = _beat(client, FLEET, name="Other phone", client_id=iid)
        assert other.status_code == 200
        r = _beat(client, key, new_client_id=iid)
        assert r.status_code == 200, r.text
        assert r.json()["client_id"] == OLD
        assert sorted(w["client_id"] for w in _workers()) == sorted([OLD, iid])
        assert asyncio.run(database.get_worker_id(OLD)) == row

    def test_only_a_phone_moves(self, client):
        first = _beat(client, FLEET, name="nas", info={"os": "Linux"})
        key = first.json()["worker_key"]
        _beat(client, key, name="nas", info={"os": "Linux"})
        r = _beat(client, key, name="nas", new_client_id=_iid(), info={"os": "Linux"})
        assert r.json()["client_id"] == "nas"
        assert [w["client_id"] for w in _workers()] == ["nas"]

    @pytest.mark.parametrize("bad", ["short", "A" * 32, "g" * 32, "0" * 31 + "-"])
    def test_an_id_of_another_shape_is_ignored(self, client, bad):
        _, key = _paired_phone(client)
        r = _beat(client, key, new_client_id=bad)
        assert r.status_code == 200, r.text
        assert r.json()["client_id"] == OLD
        assert [w["client_id"] for w in _workers()] == [OLD]

    def test_a_report_with_a_client_id_never_moves(self, client):
        iid, other = _iid(), _iid()
        first = _beat(client, FLEET, name="p", client_id=iid)
        key = first.json()["worker_key"]
        r = _beat(client, key, name="p", client_id=iid, new_client_id=other)
        assert r.json()["client_id"] == iid
        assert [w["client_id"] for w in _workers()] == [iid]


class TestTheReply:
    def test_a_report_that_does_not_ask_gets_the_reply_it_always_got(self, client):
        """Desktop, the Docker worker and older phones never see the new field."""
        first = _beat(client, FLEET)
        assert "client_id" not in first.json()
        key = first.json()["worker_key"]
        assert "client_id" not in _beat(client, key).json()


class TestTheDatabaseMove:
    def _row(self, cid: str) -> int:
        row = asyncio.run(database.upsert_worker(client_id=cid, name=cid))
        assert row is not None
        return row

    def test_it_moves_token_bindings_and_earnings_readings(self, db):
        row = self._row(OLD)
        asyncio.run(
            database.upsert_earnings_many(
                [
                    {
                        "platform": "grass",
                        "balance": 1.0,
                        "currency": "USD",
                        "date": "2026-12-01",
                        "fx_rate_usd": 1.0,
                        "source": OLD,
                    }
                ]
            )
        )
        iid = _iid()
        assert asyncio.run(database.move_worker_client_id(row, OLD, iid))
        import sqlite3

        con = sqlite3.connect(database.DB_PATH)
        sources = [r[0] for r in con.execute("SELECT source FROM earnings")]
        con.close()
        assert sources == [iid]

    def test_another_workers_settings_stay(self, db):
        """An id that starts with the old one plus "_" is another worker; its keys are not the old one's."""
        row = self._row("a")
        self._row("a_b")
        asyncio.run(database.set_config("worker_a_watts", "1"))
        asyncio.run(database.set_config("worker_a_b_watts", "2"))
        iid = _iid()
        assert asyncio.run(database.move_worker_client_id(row, "a", iid))
        config = asyncio.run(database.get_config())
        assert config[f"worker_{iid}_watts"] == "1"
        assert config["worker_a_b_watts"] == "2"

    def test_an_old_id_with_like_wildcards_moves_only_its_own_keys(self, db):
        row = self._row("p%")
        asyncio.run(database.set_config("worker_p%_watts", "1"))
        asyncio.run(database.set_config("worker_px_watts", "2"))
        iid = _iid()
        assert asyncio.run(database.move_worker_client_id(row, "p%", iid))
        config = asyncio.run(database.get_config())
        assert config[f"worker_{iid}_watts"] == "1"
        assert config["worker_px_watts"] == "2"

    def test_a_second_move_to_the_same_id_counts_as_done(self, db):
        row = self._row(OLD)
        iid = _iid()
        assert asyncio.run(database.move_worker_client_id(row, OLD, iid))
        assert asyncio.run(database.move_worker_client_id(row, OLD, iid))
        assert asyncio.run(database.get_worker_id(iid)) == row

    def test_a_row_that_changed_id_meanwhile_is_not_moved(self, db):
        row = self._row(OLD)
        assert not asyncio.run(database.move_worker_client_id(row, "someone else", _iid()))
        assert asyncio.run(database.get_worker_id(OLD)) == row
