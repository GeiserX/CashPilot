"""Settings > Notifications (app/notify_prefs.py, app/routers/notifications.py).

The defaults must be exactly the behaviour before the setting existed: every
alert pushes at any hour, reminders push from 09:00 to 21:00 only, and every
bell entry counts. Everything else here follows from one choice at a time.
"""

from __future__ import annotations

import asyncio
import json
import re
from datetime import UTC, datetime
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import database, notify_prefs

ROOT = Path(__file__).resolve().parents[1]

# 2026-11-23 is a Monday.
MON = datetime(2026, 11, 23, tzinfo=UTC)


def at(day: int, hour: int, minute: int = 0) -> datetime:
    """A local time on the Monday-first day `day` of that week."""
    return MON.replace(day=23 + day, hour=hour, minute=minute)


@pytest.fixture
def tmp_db(tmp_path):
    with patch.object(database, "DB_DIR", tmp_path), patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"):
        asyncio.run(database.init_db())
        yield


def settings(**quiet):
    s = notify_prefs.defaults()
    s["quiet"].update(quiet)
    return s


class TestDefaultsAreToday:
    @pytest.mark.parametrize("hour", range(24))
    def test_reminders_push_from_9_to_21_only(self, hour):
        allowed = notify_prefs.should_push("obligation", at(2, hour), settings=notify_prefs.defaults())
        assert allowed is (9 <= hour < 21)

    @pytest.mark.parametrize("kind", ["collector", "payout", "worker", "activity_mail", "image_update", "unknown"])
    @pytest.mark.parametrize("hour", [3, 12, 23])
    def test_every_other_alert_pushes_at_any_hour(self, kind, hour):
        assert notify_prefs.should_push(kind, at(4, hour), settings=notify_prefs.defaults())

    def test_only_reminders_need_the_clock(self):
        assert notify_prefs.needs_clock("obligation")
        assert not notify_prefs.needs_clock("collector")

    def test_every_bell_entry_counts(self):
        assert notify_prefs.badge_off_kinds(notify_prefs.defaults()) == []

    def test_a_missing_or_broken_value_is_the_defaults(self):
        assert notify_prefs.load(None) == notify_prefs.defaults()
        assert notify_prefs.load("{not json") == notify_prefs.defaults()
        assert notify_prefs.load(json.dumps({"quiet": {"from": "25:00"}})) == notify_prefs.defaults()


class TestQuietHours:
    def test_an_overnight_day_is_the_night_that_starts_on_it(self):
        friday_only = settings(days=[4])
        assert notify_prefs.in_quiet_hours(at(4, 22), friday_only)  # Friday night
        assert notify_prefs.in_quiet_hours(at(5, 8), friday_only)  # its morning, Saturday
        assert not notify_prefs.in_quiet_hours(at(5, 22), friday_only)  # Saturday night is not ticked
        assert not notify_prefs.in_quiet_hours(at(4, 8), friday_only)  # Thursday night's morning
        assert not notify_prefs.in_quiet_hours(at(4, 12), friday_only)

    def test_the_edges(self):
        s = settings()
        assert notify_prefs.in_quiet_hours(at(0, 21, 0), s)
        assert notify_prefs.in_quiet_hours(at(0, 8, 59), s)
        assert not notify_prefs.in_quiet_hours(at(0, 9, 0), s)
        assert not notify_prefs.in_quiet_hours(at(0, 20, 59), s)

    def test_a_daytime_window(self):
        s = settings(**{"from": "13:00", "to": "15:30", "days": [6]})
        assert notify_prefs.in_quiet_hours(at(6, 14), s)
        assert not notify_prefs.in_quiet_hours(at(6, 15, 30), s)
        assert not notify_prefs.in_quiet_hours(at(5, 14), s)

    @pytest.mark.parametrize("hour", range(24))
    def test_auto_claim_pushes_wait_like_the_other_reminders(self, hour):
        """The auto-claim job sends a held push again (claim_state.notify_pending)."""
        allowed = notify_prefs.should_push("claim", at(2, hour), settings=notify_prefs.defaults())
        assert allowed is (9 <= hour < 21)
        assert "claim" in notify_prefs.WAITS

    def test_off_is_never_quiet_and_reminders_push_at_night(self):
        s = settings(on=False)
        assert not notify_prefs.in_quiet_hours(at(0, 3), s)
        assert notify_prefs.should_push("obligation", at(0, 3), settings=s)
        assert not notify_prefs.needs_clock("obligation", s)

    def test_urgent_only(self):
        s = settings(let_through="urgent")
        night = at(1, 2)
        assert notify_prefs.should_push("worker", night, urgent=True, settings=s)
        assert not notify_prefs.should_push("flatline", night, settings=s)
        assert not notify_prefs.should_push("obligation", night, urgent=True, settings=s)
        assert notify_prefs.should_push("flatline", at(1, 12), settings=s)
        assert notify_prefs.needs_clock("flatline", s)

    def test_nothing(self):
        s = settings(let_through="none")
        assert not notify_prefs.should_push("worker", at(1, 2), urgent=True, settings=s)
        assert notify_prefs.should_push("worker", at(1, 12), urgent=True, settings=s)


class TestKinds:
    def test_a_kind_turned_off_never_pushes(self):
        s = notify_prefs.defaults()
        s["kinds"]["payouts"]["push"] = False
        assert not notify_prefs.should_push("payout", at(0, 12), settings=s)
        assert notify_prefs.should_push("collector", at(0, 12), settings=s)

    def test_the_bell_number_leaves_out_a_kind_turned_off(self):
        s = notify_prefs.defaults()
        s["kinds"]["fleet"]["badge"] = False
        assert set(notify_prefs.badge_off_kinds(s)) == set(notify_prefs.group_of("worker").kinds)

    def test_reminders_have_a_bell_choice(self):
        assert notify_prefs.defaults()["kinds"]["reminders"] == {"push": True, "badge": True}
        s = notify_prefs.normalize({"kinds": {"reminders": {"badge": False, "push": False}}})
        assert s["kinds"]["reminders"] == {"push": False, "badge": False}
        assert set(notify_prefs.badge_off_kinds(s)) == {"obligation", "reminder", "claim"}

    def test_every_kind_that_pushes_or_rings_has_a_group(self):
        """A new alert kind with no group would ignore every choice in Settings."""
        pushed: set[str] = set()
        for path in (ROOT / "app").rglob("*.py"):
            text = path.read_text(encoding="utf-8")
            pushed |= set(re.findall(r'_push_alert\(\s*"([a-z_]+)"', text))
            pushed |= set(re.findall(r'record_alert\(\s*"([a-z_]+)"', text))
            pushed |= set(re.findall(r'"kind":\s*"([a-z_]+)"', text)) if path.name == "main.py" else set()
        pushed |= {"activity_mail", "activity_lan"}  # app/activity_ui.py builds these as f["kind"]
        # The scan must see the kinds, or this test proves nothing.
        assert {"collector", "payout", "worker", "obligation", "image_update", "activity_spike"} <= pushed
        missing = sorted(k for k in pushed if notify_prefs.group_of(k) is None)
        assert not missing, f"alert kinds in no group of app/notify_prefs.py GROUPS: {missing}"

    def test_a_kind_is_in_one_group_only(self):
        kinds = [k for g in notify_prefs.GROUPS for k in g.kinds]
        assert len(kinds) == len(set(kinds))


class TestNormalize:
    @pytest.mark.parametrize(
        "raw",
        [
            [],
            {"kinds": []},
            {"kinds": {"payouts": {"push": "yes"}}},
            {"quiet": {"from": "9:00"}},
            {"quiet": {"from": "10:00", "to": "10:00"}},
            {"quiet": {"days": [7]}},
            {"quiet": {"days": [True]}},
            {"quiet": {"let_through": "some"}},
            {"quiet": {"on": 1}},
        ],
    )
    def test_a_wrong_value_is_refused(self, raw):
        with pytest.raises(ValueError):
            notify_prefs.normalize(raw)

    def test_a_group_not_named_keeps_its_default(self):
        out = notify_prefs.normalize({"kinds": {"payouts": {"push": False}}, "extra": 1})
        assert out["kinds"]["payouts"] == {"push": False, "badge": True}
        assert out["kinds"]["fleet"] == {"push": True, "badge": True}

    def test_days_are_kept_sorted_and_once(self):
        assert notify_prefs.normalize({"quiet": {"days": [6, 0, 6]}})["quiet"]["days"] == [0, 6]


@pytest.mark.usefixtures("tmp_db")
class TestPushGate:
    def _push(self, kind, delivered=1, **kw):
        from app import main

        send = AsyncMock(return_value=delivered)
        with (
            patch.object(main.notify, "send", send),
            patch.object(main.notify, "is_enabled", return_value=True),
        ):
            alert_id = asyncio.run(database.record_alert(kind, "acme", "it broke"))
            stands = asyncio.run(main._push_alert(kind, "acme", "title", "it broke", alert_id, **kw))
        return send, stands

    def test_a_push_turned_off_is_dropped_and_its_row_stands(self):
        s = notify_prefs.defaults()
        s["kinds"]["collection"]["push"] = False
        notify_prefs.set_current(s)
        send, stands = self._push("collector")
        assert send.await_count == 0 and stands is True
        # The row stands, so the next cycle does not push it again.
        assert asyncio.run(database.record_alert("collector", "acme", "it broke")) is None

    def test_the_default_still_pushes(self):
        send, stands = self._push("collector")
        assert send.await_count == 1 and stands is True

    def test_quiet_hours_set_to_urgent_hold_back_a_quiet_balance_at_night(self):
        from app import main

        notify_prefs.set_current(settings(let_through="urgent"))
        night = datetime(2026, 11, 24, 2, tzinfo=UTC)
        with patch.object(main, "_obligations_now", AsyncMock(return_value=night)):
            assert self._push("flatline")[0].await_count == 0
            assert self._push("collector", urgent=True)[0].await_count == 1

    def test_a_held_worker_push_leaves_no_floor_and_the_next_outage_pushes(self, monkeypatch):
        """The floor is armed before the push. A push the settings hold back
        must release it, or the next outage stays silent for six hours after
        the owner turns Fleet pushes back on."""
        from app import main

        monkeypatch.setattr(main, "_worker_last_offline_push", {})
        monkeypatch.setattr(main, "_collector_alerts", [])
        send = AsyncMock(return_value=1)
        box = {"client_id": "box-a", "name": "box-a"}

        async def outage():
            spawned = []
            with patch.object(main, "_spawn", side_effect=spawned.append):
                await main._raise_worker_offline_alert(box)
            for coro in spawned:
                await coro

        s = notify_prefs.defaults()
        s["kinds"]["fleet"]["push"] = False
        notify_prefs.set_current(s)
        with (
            patch.object(main.notify, "send", send),
            patch.object(main.notify, "is_enabled", return_value=True),
        ):
            asyncio.run(outage())
            assert send.await_count == 0
            assert "box-a" not in main._worker_last_offline_push

            # The box comes back, then goes down again with Fleet pushes on.
            asyncio.run(database.clear_alerts("worker", "box-a"))
            notify_prefs.set_current(notify_prefs.defaults())
            asyncio.run(outage())
        assert send.await_count == 1

    def test_waiting_reminder_held_by_quiet_hours_releases_its_row(self):
        from app import main

        night = datetime(2026, 11, 24, 2, tzinfo=UTC)
        send = AsyncMock(return_value=1)
        with (
            patch.object(main.notify, "send", send),
            patch.object(main.notify, "is_enabled", return_value=True),
        ):
            alert_id = asyncio.run(database.record_alert("reminder", "tax-export:2026:closed", "body"))
            stands = asyncio.run(
                main._push_alert("reminder", "tax-export:2026:closed", "t", "body", alert_id, local=night)
            )
        assert send.await_count == 0
        assert stands is False
        # The row was released so the next daytime run can record and push it.
        assert asyncio.run(database.record_alert("reminder", "tax-export:2026:closed", "body")) is not None

    def test_reminders_turned_off_push_nothing(self):
        from app import main
        from app.obligations import Evaluation
        from tests.test_obligations import _item

        s = notify_prefs.defaults()
        s["kinds"]["reminders"]["push"] = False
        notify_prefs.set_current(s)
        send = AsyncMock(return_value=1)
        noon = datetime(2026, 11, 24, 12, tzinfo=UTC)
        with (
            patch.object(main, "_evaluate_obligations", AsyncMock(return_value=(Evaluation(items=[_item()]), noon))),
            patch.object(main.notify, "send", send),
            patch.object(main.notify, "is_enabled", return_value=True),
        ):
            asyncio.run(main._run_obligations())
        assert send.await_count == 0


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

    @pytest.mark.parametrize(("role", "code"), [("owner", 200), ("writer", 403), ("viewer", 403)])
    def test_owner_only(self, role, code):
        with _as(role):
            assert self._client().get("/api/notifications").status_code == code
            assert self._client().put("/api/notifications", json={}).status_code == code

    def test_get_names_the_groups_and_never_a_channel_address(self, monkeypatch):
        monkeypatch.setenv("CASHPILOT_NTFY_URL", "https://ntfy.example/secret-topic")
        with _as("owner"):
            body = self._client().get("/api/notifications").json()
        assert [g["id"] for g in body["groups"]] == [g.id for g in notify_prefs.GROUPS]
        assert all(g["label"] for g in body["groups"])
        assert body["channels"] == ["ntfy"]
        assert "secret-topic" not in json.dumps(body)
        assert body["settings"] == notify_prefs.defaults()

    def test_a_save_is_stored_and_works_at_once(self):
        s = notify_prefs.defaults()
        s["kinds"]["payouts"] = {"push": False, "badge": False}
        with _as("owner"):
            res = self._client().put("/api/notifications", json=s)
            assert res.status_code == 200
            bell = self._client().get("/api/collector-alerts").json()
        assert notify_prefs.current()["kinds"]["payouts"] == {"push": False, "badge": False}
        assert bell["badge_off"] == ["payout"]
        stored = asyncio.run(database.get_config(notify_prefs.CONFIG_KEY))
        assert json.loads(stored)["kinds"]["payouts"]["push"] is False
        # A restart reads it back.
        notify_prefs.set_current(notify_prefs.defaults())
        from app import main

        asyncio.run(main._load_notification_prefs())
        assert notify_prefs.current()["kinds"]["payouts"]["push"] is False

    def test_a_wrong_value_is_a_400_and_changes_nothing(self):
        with _as("owner"):
            res = self._client().put("/api/notifications", json={"quiet": {"from": "nope"}})
        assert res.status_code == 400
        assert notify_prefs.current() == notify_prefs.defaults()
