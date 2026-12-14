"""Tests for the async SQLite database layer."""

import asyncio
import json
import os
from datetime import UTC, datetime
from unittest.mock import AsyncMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest
from cryptography.fernet import Fernet

from app import database


@pytest.fixture
def db_dir(tmp_path):
    """Point DB at a temporary directory."""
    db_path = tmp_path / "cashpilot.db"
    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", db_path),
    ):
        yield tmp_path


@pytest.fixture
def db(db_dir):
    """Initialize DB and yield the directory."""
    asyncio.run(database.init_db())
    return db_dir


class TestInitDb:
    @pytest.mark.asyncio
    async def test_closing_the_shared_connection_forgets_its_rollback_marker(self, db):
        await database.connect_shared()
        conn = database._shared_conns[id(asyncio.get_running_loop())]
        key = id(conn._conn)
        database._stale_after_rollback.add(key)
        try:
            await database.close_shared()
            assert key not in database._stale_after_rollback
        finally:
            database._stale_after_rollback.discard(key)

    def test_creates_tables(self, db):
        async def check():
            conn = await database._get_db()
            try:
                cursor = await conn.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                tables = {row["name"] for row in await cursor.fetchall()}
                assert "earnings" in tables
                assert "config" in tables
                assert "deployments" in tables
                assert "users" in tables
                assert "workers" in tables
                assert "user_preferences" in tables
                assert "health_events" in tables
            finally:
                await conn.close()

        asyncio.run(check())

    def test_idempotent(self, db):
        """Running init_db twice should not error."""
        asyncio.run(database.init_db())


class TestEarnings:
    def test_upsert_and_get_summary(self, db):
        async def run():
            await database.upsert_earnings("honeygain", 5.50, "USD")
            await database.upsert_earnings("earnapp", 3.25, "USD")
            summary = await database.get_earnings_summary()
            slugs = {e["platform"] for e in summary}
            assert "honeygain" in slugs
            assert "earnapp" in slugs
            hg = next(e for e in summary if e["platform"] == "honeygain")
            assert hg["balance"] == 5.50

        asyncio.run(run())

    def test_upsert_updates_balance(self, db):
        async def run():
            await database.upsert_earnings("honeygain", 5.0, "USD", "2026-01-01")
            await database.upsert_earnings("honeygain", 7.0, "USD", "2026-01-01")
            summary = await database.get_earnings_summary()
            hg = next(e for e in summary if e["platform"] == "honeygain")
            assert hg["balance"] == 7.0

        asyncio.run(run())

    def test_fx_rate_is_stored_with_the_reading(self, db):
        # Rates are only cached live, so the rate at collection time must be stored
        # alongside the balance or the historical USD value is unrecoverable.
        async def run():
            await database.upsert_earnings("mysterium", 8.0, "MYST", "2026-01-01", fx_rate_usd=0.25)
            conn = await database._get_db()
            try:
                cur = await conn.execute(
                    "SELECT balance, currency, fx_rate_usd FROM earnings WHERE platform = 'mysterium'"
                )
                row = await cur.fetchone()
            finally:
                await conn.close()
            assert row["balance"] == 8.0
            assert row["currency"] == "MYST"
            assert row["fx_rate_usd"] == 0.25

        asyncio.run(run())

    def test_fx_rate_updates_on_conflict(self, db):
        async def run():
            await database.upsert_earnings("mysterium", 8.0, "MYST", "2026-01-01", fx_rate_usd=0.25)
            await database.upsert_earnings("mysterium", 9.0, "MYST", "2026-01-01", fx_rate_usd=0.30)
            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT balance, fx_rate_usd FROM earnings WHERE platform = 'mysterium'")
                row = await cur.fetchone()
            finally:
                await conn.close()
            assert row["balance"] == 9.0
            assert row["fx_rate_usd"] == 0.30

        asyncio.run(run())

    def test_a_missing_rate_never_overwrites_a_known_one(self, db):
        """Regression: the UPDATE assigned the new rate unconditionally.

        If the rate lookup failed this cycle (provider outage after a restart cleared
        the cache) the incoming value is None — and overwriting a good rate with NULL
        would destroy the only record of what that reading was worth.
        """

        async def run():
            await database.upsert_earnings("mysterium", 8.0, "MYST", "2026-01-01", fx_rate_usd=0.25)
            await database.upsert_earnings("mysterium", 9.0, "MYST", "2026-01-01", fx_rate_usd=None)
            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT balance, fx_rate_usd FROM earnings WHERE platform = 'mysterium'")
                row = await cur.fetchone()
            finally:
                await conn.close()
            assert row["balance"] == 9.0  # balance still advances
            assert row["fx_rate_usd"] == 0.25  # rate preserved

        asyncio.run(run())

    def test_a_null_rate_can_still_be_back_filled(self, db):
        """Regression: the balance guard skipped the whole UPDATE when the balance was
        unchanged, so a row stored with a NULL rate could never gain one — for a
        service whose balance moves once a day, that meant never."""

        async def run():
            await database.upsert_earnings("mysterium", 8.0, "MYST", "2026-01-01", fx_rate_usd=None)
            # Same balance, rate now available.
            await database.upsert_earnings("mysterium", 8.0, "MYST", "2026-01-01", fx_rate_usd=0.25)
            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT fx_rate_usd FROM earnings WHERE platform = 'mysterium'")
                row = await cur.fetchone()
            finally:
                await conn.close()
            assert row["fx_rate_usd"] == 0.25

        asyncio.run(run())

    def test_fx_rate_defaults_to_null(self, db):
        # Callers that don't supply a rate (or an unknown currency) store NULL rather
        # than a wrong number.
        async def run():
            await database.upsert_earnings("hg", 1.0, "USD")
            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT fx_rate_usd FROM earnings WHERE platform = 'hg'")
                row = await cur.fetchone()
            finally:
                await conn.close()
            assert row["fx_rate_usd"] is None

        asyncio.run(run())

    def test_get_earnings_history_week(self, db):
        async def run():
            await database.upsert_earnings("hg", 1.0, "USD")
            result = await database.get_earnings_history("week")
            assert isinstance(result, list)

        asyncio.run(run())

    def test_get_earnings_history_all(self, db):
        async def run():
            await database.upsert_earnings("hg", 1.0, "USD")
            result = await database.get_earnings_history("all")
            assert isinstance(result, list)

        asyncio.run(run())

    def test_get_daily_earnings(self, db):
        async def run():
            await database.upsert_earnings("hg", 10.0, "USD")
            result = await database.get_daily_earnings(7)
            assert len(result) == 7
            for entry in result:
                assert "date" in entry
                assert "amount" in entry

        asyncio.run(run())

    def test_get_earnings_per_service(self, db):
        async def run():
            await database.upsert_earnings("hg", 10.0, "USD")
            result = await database.get_earnings_per_service()
            assert len(result) >= 1

        asyncio.run(run())

    def test_get_earnings_dashboard_summary(self, db):
        async def run():
            await database.upsert_earnings("hg", 10.0, "USD")
            summary = await database.get_earnings_dashboard_summary()
            assert "total" in summary
            assert "today" in summary
            assert "month" in summary
            assert "today_change" in summary

        asyncio.run(run())


class TestConfig:
    def test_set_and_get_config(self, db):
        async def run():
            await database.set_config("my_key", "my_value")
            result = await database.get_config("my_key")
            assert result == "my_value"

        asyncio.run(run())

    def test_get_all_config(self, db):
        async def run():
            await database.set_config("k1", "v1")
            await database.set_config("k2", "v2")
            result = await database.get_config()
            assert isinstance(result, dict)
            assert result["k1"] == "v1"
            assert result["k2"] == "v2"

        asyncio.run(run())

    def test_get_missing_key_returns_none(self, db):
        async def run():
            result = await database.get_config("nonexistent")
            assert result is None

        asyncio.run(run())

    def test_set_config_bulk(self, db):
        async def run():
            await database.set_config_bulk({"a": "1", "b": "2"})
            cfg = await database.get_config()
            assert cfg["a"] == "1"
            assert cfg["b"] == "2"

        asyncio.run(run())

    def test_repocket_payout_baseline_requires_a_current_account_reading(self, db):
        async def run():
            await database.set_config("repocket_email", "other@example.test")
            await database.upsert_earnings("repocket", 6, "USD", date="2026-01-01")
            await database.upsert_earnings("repocket", 8, "USD", date="2026-01-03", source="desktop")
            conn = await database._get_db()
            try:
                await conn.execute("UPDATE config SET updated_at = '2026-01-02 00:00:00' WHERE key = 'repocket_email'")
                await conn.execute("UPDATE earnings SET created_at = date || ' 12:00:00'")
                await conn.commit()
            finally:
                await conn.close()
            assert await database.get_latest_balance("repocket", "USD", account_key="repocket_email") is None
            await database.upsert_earnings("repocket", 3, "USD", date="2026-01-02")
            assert await database.get_latest_balance("repocket", "USD", account_key="repocket_email") == 3
            await database.delete_config_keys(["repocket_email"])
            assert await database.get_latest_balance("repocket", "USD", account_key="repocket_email") is None
            conn = await database._get_db()
            try:
                await conn.execute("INSERT INTO config (key, value) VALUES ('repocket_email', 'legacy@example.test')")
                await conn.commit()
            finally:
                await conn.close()
            assert await database.get_latest_balance("repocket", "USD", account_key="repocket_email") == 3

        asyncio.run(run())

    def test_repocket_account_observation_is_independent_of_balance_changes(self, db):
        async def run():
            current = "current@example.test"
            old = "previous@example.test"
            await database.set_config("repocket_email", current)
            await database.upsert_earnings("repocket", 3, "USD", fx_rate_usd=1)
            conn = await database._get_db()
            try:
                await conn.execute("UPDATE config SET updated_at = '2026-01-02 00:00:00' WHERE key = 'repocket_email'")
                await conn.execute("UPDATE earnings SET created_at = '2026-01-01 00:00:00'")
                await conn.commit()
            finally:
                await conn.close()
            account = await database.payout_account("repocket_email")
            assert account is not None
            previous_account = account._replace(value=old)
            await database.upsert_earnings("repocket", 8, "USD", fx_rate_usd=1, account=previous_account)
            assert await database.get_latest_balance("repocket", "USD") == 3
            assert await database.record_probable_payout("repocket", 5, "USD", account=previous_account) is None
            assert await database.get_payouts("repocket") == []
            await database.upsert_earnings("repocket", 3, "USD", fx_rate_usd=1, account=account)
            assert await database.get_latest_balance("repocket", "USD", account_key="repocket_email") == 3
            assert await database.record_probable_payout("repocket", 3, "USD", account=account) is not None

        asyncio.run(run())

    def test_repocket_account_observation_cannot_survive_switching_back(self, db):
        async def run():
            original_email = "first@example.test"
            now = "2026-12-03 15:00:00.100"
            conn = await database._get_db()
            await conn.create_function("strftime", 2, lambda *_: now)
            await database.set_config("repocket_email", original_email)
            original_account = await database.payout_account("repocket_email")
            assert original_account is not None

            now = "2026-12-03 15:00:00.200"
            await database.set_config("repocket_email", "other@example.test")
            now = "2026-12-03 15:00:00.300"
            await database.set_config("repocket_email", original_email)
            now = "2026-12-03 15:00:00.400"

            await database.upsert_earnings("repocket", 3, "USD", account=original_account)
            assert await database.get_latest_balance("repocket", "USD") is None
            assert await database.record_probable_payout("repocket", 3, "USD", account=original_account) is None
            fresh_account = await database.payout_account("repocket_email")
            assert fresh_account is not None
            await database.upsert_earnings("repocket", 4, "USD", account=fresh_account)
            assert await database.get_latest_balance("repocket", "USD", account_key="repocket_email") == 4

        asyncio.run(run())

    def test_repocket_account_save_and_observation_keep_subsecond_order(self, db):
        async def run():
            email = "current@example.test"
            times = iter(("2026-12-03 15:00:00.100", "2026-12-03 15:00:00.200"))
            conn = await database._get_db()
            await conn.create_function("strftime", 2, lambda *_: next(times))
            await database.set_config("repocket_email", email)
            assert (await database.get_config_updated_at())["repocket_email"] == "2026-12-03 15:00:00.100"
            account = await database.payout_account("repocket_email")
            assert account is not None
            await database.upsert_earnings("repocket", 3, "USD", account=account)
            assert await database.get_latest_balance("repocket", "USD", account_key="repocket_email") == 3

        asyncio.run(run())

    def test_repocket_recovery_does_not_remove_a_previous_account_payout(self, db):
        async def run():
            email = "current@example.test"
            payout = await database.record_probable_payout("repocket", 3, "USD")
            await database.set_config("repocket_email", email)
            conn = await database._get_db()
            try:
                await conn.execute(
                    "UPDATE payouts SET detected_at = datetime('now', '-1 minute') WHERE id = ?", (payout,)
                )
                await conn.commit()
            finally:
                await conn.close()
            account = await database.payout_account("repocket_email")
            assert account is not None
            assert not await database.withdraw_recovered_payout("repocket", 3, currency="USD", account=account)
            assert [row["id"] for row in await database.get_payouts("repocket")] == [payout]

        asyncio.run(run())

    def test_repocket_email_timestamp_tracks_account_changes(self, db):
        async def run():
            email = "first@example.test"
            old = "2026-01-01 00:00:00"
            await database.set_config("repocket_email", email)
            conn = await database._get_db()
            try:
                await conn.execute("UPDATE config SET updated_at = ? WHERE key = 'repocket_email'", (old,))
                await conn.commit()
            finally:
                await conn.close()
            await database.set_config("repocket_email", email)
            await database.set_config_bulk({"repocket_email": email, "repocket_password": "new-password"})
            await database.set_tariff_config({"repocket_email": email})
            assert (await database.get_config_updated_at())["repocket_email"] == old
            await database.set_config_bulk({"repocket_email": "other@example.test"})
            assert (await database.get_config_updated_at())["repocket_email"] > old

        asyncio.run(run())

    def test_set_tariff_config_reports_only_an_actual_clear(self, db):
        async def run():
            data = {
                "power_currency": "GBP",
                "power_price_per_kwh": "",
                "electricity_price_per_kwh": "",
                "honeygain_password": "test-password",
            }
            await database.set_config("electricity_price_per_kwh", "0.25")
            assert await database.set_tariff_config(data) == {"status": "cleared"}
            cfg = await database.get_config()
            assert {key: cfg[key] for key in data} == data
            stamps = await database.get_config_updated_at()
            assert all(stamps[key] for key in data)
            conn = await database._get_db()
            cursor = await conn.execute("SELECT value FROM config WHERE key = 'honeygain_password'")
            row = await cursor.fetchone()
            assert row["value"] != data["honeygain_password"]
            assert await database.set_tariff_config(data) == {"status": "saved"}

        asyncio.run(run())

    def test_delete_config_keys(self, db):
        async def run():
            await database.set_config("del_me", "val")
            await database.delete_config_keys(["del_me"])
            result = await database.get_config("del_me")
            assert result is None

        asyncio.run(run())

    def test_delete_empty_keys_noop(self, db):
        async def run():
            await database.delete_config_keys([])

        asyncio.run(run())

    def test_secret_key_encrypted(self, db):
        async def run():
            await database.set_config("honeygain_password", "secret123")
            result = await database.get_config("honeygain_password")
            assert result == "secret123"
            # Verify it was actually stored encrypted
            conn = await database._get_db()
            try:
                cursor = await conn.execute(
                    "SELECT value FROM config WHERE key = ?",
                    ("honeygain_password",),
                )
                row = await cursor.fetchone()
                assert row["value"].startswith("enc:")
            finally:
                await conn.close()

        asyncio.run(run())


class TestDeployments:
    def test_save_and_get_deployments(self, db):
        async def run():
            await database.save_deployment("honeygain", "abc123")
            deps = await database.get_deployments()
            assert len(deps) == 1
            assert deps[0]["slug"] == "honeygain"

        asyncio.run(run())

    def test_get_deployment(self, db):
        async def run():
            await database.save_deployment("earnapp", "xyz789")
            dep = await database.get_deployment("earnapp")
            assert dep is not None
            assert dep["container_id"] == "xyz789"

        asyncio.run(run())

    def test_get_missing_deployment(self, db):
        async def run():
            dep = await database.get_deployment("missing")
            assert dep is None

        asyncio.run(run())

    def test_remove_deployment(self, db):
        async def run():
            await database.save_deployment("test", "cid")
            await database.remove_deployment("test")
            dep = await database.get_deployment("test")
            assert dep is None

        asyncio.run(run())

    def test_save_external_deployment(self, db):
        async def run():
            await database.save_deployment("grass", "", status="external")
            dep = await database.get_deployment("grass")
            assert dep["status"] == "external"

        asyncio.run(run())


class TestUsers:
    def test_create_and_get_user(self, db):
        async def run():
            uid = await database.create_user("alice", "hashed_pw", "owner")
            assert uid > 0
            user = await database.get_user_by_username("alice")
            assert user is not None
            assert user["username"] == "alice"
            assert user["role"] == "owner"

        asyncio.run(run())

    def test_get_user_by_id(self, db):
        async def run():
            uid = await database.create_user("bob", "hashed", "viewer")
            user = await database.get_user_by_id(uid)
            assert user["username"] == "bob"

        asyncio.run(run())

    def test_get_nonexistent_user(self, db):
        async def run():
            assert await database.get_user_by_username("nobody") is None
            assert await database.get_user_by_id(9999) is None

        asyncio.run(run())

    def test_has_any_users(self, db):
        async def run():
            assert not await database.has_any_users()
            await database.create_user("first", "pw", "owner")
            assert await database.has_any_users()

        asyncio.run(run())

    def test_list_users(self, db):
        async def run():
            await database.create_user("u1", "pw", "owner")
            await database.create_user("u2", "pw", "viewer")
            users = await database.list_users()
            assert len(users) == 2

        asyncio.run(run())

    def test_update_user_role(self, db):
        async def run():
            uid = await database.create_user("user1", "pw", "viewer")
            await database.update_user_role(uid, "writer")
            user = await database.get_user_by_id(uid)
            assert user["role"] == "writer"

        asyncio.run(run())

    def test_delete_user(self, db):
        async def run():
            uid = await database.create_user("del_user", "pw", "viewer")
            await database.delete_user(uid)
            assert await database.get_user_by_id(uid) is None

        asyncio.run(run())

    def test_create_first_owner_when_empty(self, db):
        async def run():
            uid = await database.create_first_owner("alice", "pw")
            assert uid is not None
            assert (await database.get_user_by_id(uid))["role"] == "owner"

        asyncio.run(run())

    def test_create_first_owner_loses_race_when_account_exists(self, db):
        # The atomic INSERT ... WHERE NOT EXISTS makes a second first-run attempt a
        # no-op (returns None) even with a different username — so a raced setup
        # token cannot mint two owners.
        async def run():
            first = await database.create_first_owner("alice", "pw")
            assert first is not None
            second = await database.create_first_owner("bob", "pw")
            assert second is None
            assert len(await database.list_users()) == 1

        asyncio.run(run())


class TestUserPreferences:
    def test_save_and_get_preferences(self, db):
        async def run():
            uid = await database.create_user("pref_user", "pw", "owner")
            await database.save_user_preferences(uid, "fresh", "[]", "UTC", False)
            prefs = await database.get_user_preferences(uid)
            assert prefs is not None
            assert prefs["setup_mode"] == "fresh"

        asyncio.run(run())

    def test_get_missing_preferences(self, db):
        async def run():
            prefs = await database.get_user_preferences(9999)
            assert prefs is None

        asyncio.run(run())

    def test_mark_setup_completed(self, db):
        async def run():
            uid = await database.create_user("setup_user", "pw", "owner")
            await database.save_user_preferences(uid)
            await database.mark_setup_completed(uid)
            prefs = await database.get_user_preferences(uid)
            assert prefs["setup_completed"] == 1

        asyncio.run(run())


class TestWorkers:
    def test_upsert_worker(self, db):
        async def run():
            wid = await database.upsert_worker("client-1", "worker-1", "http://w1:8081")
            assert wid > 0
            worker = await database.get_worker(wid)
            assert worker["name"] == "worker-1"
            assert worker["status"] == "online"

        asyncio.run(run())

    def test_upsert_worker_updates(self, db):
        async def run():
            wid1 = await database.upsert_worker("client-1", "name1", "http://w1:8081")
            wid2 = await database.upsert_worker("client-1", "name2", "http://w1:8082")
            assert wid1 == wid2
            worker = await database.get_worker(wid1)
            assert worker["name"] == "name2"

        asyncio.run(run())

    def test_list_workers(self, db):
        async def run():
            await database.upsert_worker("c1", "w1")
            await database.upsert_worker("c2", "w2")
            workers = await database.list_workers()
            assert len(workers) == 2

        asyncio.run(run())

    def test_set_worker_status(self, db):
        async def run():
            wid = await database.upsert_worker("c1", "w1")
            await database.set_worker_status(wid, "offline")
            worker = await database.get_worker(wid)
            assert worker["status"] == "offline"

        asyncio.run(run())

    def test_delete_worker(self, db):
        async def run():
            wid = await database.upsert_worker("c1", "w1")
            await database.delete_worker(wid)
            assert await database.get_worker(wid) is None

        asyncio.run(run())

    def test_get_missing_worker(self, db):
        async def run():
            assert await database.get_worker(9999) is None

        asyncio.run(run())


class TestEarningsFxMigration:
    def test_migration_adds_fx_column_to_existing_db(self, db_dir):
        """An existing DB predating the column gains it, keeping its rows."""

        async def run():
            conn = await database._get_db()
            try:
                # Recreate the pre-migration shape (no fx_rate_usd) with a row in it.
                await conn.executescript("""
                    DROP TABLE IF EXISTS earnings;
                    CREATE TABLE earnings (
                        id         INTEGER PRIMARY KEY AUTOINCREMENT,
                        platform   TEXT    NOT NULL,
                        balance    REAL    NOT NULL,
                        currency   TEXT    NOT NULL DEFAULT 'USD',
                        date       TEXT    NOT NULL,
                        created_at TEXT    NOT NULL DEFAULT (datetime('now'))
                    );
                    INSERT INTO earnings (platform, balance, currency, date)
                    VALUES ('legacy', 4.2, 'USD', '2026-01-01');
                """)
                await conn.commit()
                cur = await conn.execute("PRAGMA table_info(earnings)")
                before = {row["name"] for row in await cur.fetchall()}
            finally:
                await conn.close()
            assert "fx_rate_usd" not in before

            await database.init_db()

            conn = await database._get_db()
            try:
                cur = await conn.execute("PRAGMA table_info(earnings)")
                after = {row["name"] for row in await cur.fetchall()}
                cur = await conn.execute("SELECT balance, fx_rate_usd FROM earnings WHERE platform = 'legacy'")
                row = await cur.fetchone()
            finally:
                await conn.close()
            assert "fx_rate_usd" in after
            # The pre-existing row survives; its unknown historical rate stays NULL
            # rather than being back-filled with today's (wrong) rate.
            assert row["balance"] == 4.2
            assert row["fx_rate_usd"] is None

        asyncio.run(run())

    def test_migration_is_idempotent(self, db):
        async def run():
            await database.init_db()  # already migrated by the fixture
            conn = await database._get_db()
            try:
                cur = await conn.execute("PRAGMA table_info(earnings)")
                cols = [row["name"] for row in await cur.fetchall()]
            finally:
                await conn.close()
            assert cols.count("fx_rate_usd") == 1

        asyncio.run(run())


class TestAlerts:
    """Alerts must survive a restart and must not re-notify every hour."""

    def test_first_alert_is_new_duplicate_is_not(self, db):
        async def run():
            assert isinstance(await database.record_alert("collector", "honeygain", "login failed"), int)
            # Same failure an hour later: stored once, reported as not-new so the
            # caller doesn't re-notify.
            assert await database.record_alert("collector", "honeygain", "login failed") is None
            assert len(await database.list_alerts()) == 1

        asyncio.run(run())

    def test_account_disabled_dedupe_preserves_the_latest_evidence_source(self, db):
        async def run():
            first = datetime(2026, 11, 2, 10, tzinfo=UTC)
            newest = datetime(2026, 11, 2, 11, tzinfo=UTC)
            alert_id = await database.record_alert(
                "account_disabled", "iproyal", "refused", category="log", refused_at=first
            )
            assert alert_id is not None
            [row] = await database.list_alerts()
            assert row["category"] == "log"
            assert row["refused_at"] == first.isoformat()
            await database.acknowledge_alert_push(alert_id)
            assert (
                await database.record_alert("account_disabled", "iproyal", "refused", category="log", refused_at=newest)
                is None
            )
            assert (await database.list_alerts())[0]["refused_at"] == newest.isoformat()
            evidence = {"collector_at": first.isoformat(), "copies": [[1, "paw", newest.isoformat(), True]]}
            assert (
                await database.record_alert(
                    "account_disabled",
                    "iproyal",
                    "refused",
                    category="collector",
                    refused_at=newest,
                    account_evidence=evidence,
                )
            ) is None
            [row] = await database.list_alerts()
            assert row["category"] == "collector"
            assert row["refused_at"] == newest.isoformat()
            assert json.loads(row["account_evidence"]) == evidence
            assert await database.record_alert("account_disabled", "iproyal", "refused", category="collector") is None
            [row] = await database.list_alerts()
            assert row["refused_at"] is None
            assert row["account_evidence"] is None

        asyncio.run(run())

    def test_failed_delivery_leaves_a_refusal_refreshed_by_another_source(self, db):
        async def run():
            from app import main, notify

            row_id = await database.record_alert("account_disabled", "iproyal", "refused", category="log")
            assert row_id is not None
            retry_id = await database.record_alert("account_disabled", "iproyal", "refused", category="collector")
            assert retry_id == row_id
            with (
                patch.object(main.notify_prefs, "should_push", return_value=True),
                patch.object(notify, "is_enabled", return_value=True),
                patch.object(notify, "send", new=AsyncMock(side_effect=[0, 1])) as send,
            ):
                await main._push_account_disabled_alert("account_disabled", "iproyal", "Refused", "refused", row_id)
                assert (await database.list_alerts())[0]["category"] == "collector"
                retry_id = await database.record_alert("account_disabled", "iproyal", "refused", category="collector")
                assert retry_id == row_id
                await main._push_account_disabled_alert("account_disabled", "iproyal", "Refused", "refused", retry_id)
                # A refresh can still hand the caller an ID it read before acknowledgement.
                await main._push_account_disabled_alert("account_disabled", "iproyal", "Refused", "refused", retry_id)
                assert send.await_count == 2
            assert (await database.list_alerts())[0]["category"] == "collector"
            assert await database.record_alert("account_disabled", "iproyal", "refused", category="collector") is None

        asyncio.run(run())

    def test_alternating_messages_do_not_defeat_the_cooldown(self, db):
        """Regression: dedupe used to compare only against the LAST message.

        Several collectors alternate between two error strings for one underlying
        fault (grass flips between an expired token and a Cloudflare rate-limit), so
        message-equality dedupe re-notified every hour and grew the table forever.
        """

        async def run():
            assert isinstance(await database.record_alert("collector", "grass", "Token expired"), int)
            assert await database.record_alert("collector", "grass", "Cloudflare rate limit") is None
            assert await database.record_alert("collector", "grass", "Token expired") is None
            assert len(await database.list_alerts()) == 1

        asyncio.run(run())

    def test_alerts_again_once_the_cooldown_has_passed(self, db):
        async def run():
            assert isinstance(await database.record_alert("collector", "hg", "boom"), int)
            # A zero-length window models the cooldown having elapsed.
            assert isinstance(await database.record_alert("collector", "hg", "boom", cooldown_hours=0), int)

        asyncio.run(run())

    def test_list_alerts_is_newest_first(self, db):
        async def run():
            await database.record_alert("collector", "a", "first")
            await database.record_alert("collector", "b", "second")
            alerts = await database.list_alerts()
            assert [a["subject"] for a in alerts] == ["b", "a"]

        asyncio.run(run())

    def test_clear_by_subject_only_clears_that_subject(self, db):
        async def run():
            await database.record_alert("collector", "honeygain", "boom")
            await database.record_alert("collector", "earnapp", "boom")
            await database.clear_alerts("collector", "honeygain")
            assert [a["subject"] for a in await database.list_alerts()] == ["earnapp"]

        asyncio.run(run())

    def test_recovery_then_failure_notifies_again(self, db):
        # The point of clearing on recovery: the next failure must count as new.
        async def run():
            assert isinstance(await database.record_alert("collector", "hg", "boom"), int)
            await database.clear_alerts("collector", "hg")
            assert isinstance(await database.record_alert("collector", "hg", "boom"), int)

        asyncio.run(run())


class TestHealthEvents:
    def test_record_and_get_scores(self, db):
        async def run():
            await database.record_health_event("honeygain", "check_ok")
            await database.record_health_event("honeygain", "check_ok")
            await database.record_health_event("honeygain", "restart")
            scores = await database.get_health_scores(7)
            assert len(scores) == 1
            assert scores[0]["slug"] == "honeygain"
            assert scores[0]["restarts"] == 1
            assert 0 <= scores[0]["score"] <= 100

        asyncio.run(run())

    def test_empty_scores(self, db):
        async def run():
            scores = await database.get_health_scores(7)
            assert scores == []

        asyncio.run(run())

    def test_record_health_events_batched(self, db):
        async def run():
            # One batched write of several events across two services (the health-check
            # path uses this instead of a commit per service).
            await database.record_health_events(
                [
                    ("honeygain", "check_ok", ""),
                    ("honeygain", "restart", ""),
                    ("earnapp", "check_down", "stopped"),
                ]
            )
            by_slug = {s["slug"]: s for s in await database.get_health_scores(7)}
            assert set(by_slug) == {"honeygain", "earnapp"}
            assert by_slug["honeygain"]["restarts"] == 1
            # An empty batch is a no-op — no crash, nothing written.
            await database.record_health_events([])
            assert len(await database.get_health_scores(7)) == 2

        asyncio.run(run())

    def test_scores_are_cached_until_a_health_event_is_written(self, db):
        """The score query groups every row in the window; a dashboard load, a
        /metrics scrape and the scores page must not each run it again while
        nothing changed. Any health event write must still show at once."""
        calls = []
        real = database._compute_health_scores

        async def counting(days):
            calls.append(days)
            return await real(days)

        async def run():
            with patch.object(database, "_compute_health_scores", counting):
                await database.record_health_event("honeygain", "check_ok")
                first = await database.get_health_scores(7)
                first[0]["score"] = -1  # a caller editing its copy must not edit the cache
                again = await database.get_health_scores(7)
                assert calls == [7]
                assert again[0]["score"] != -1
                again[0]["score"] = -2  # nor one editing a copy served from the cache
                assert (await database.get_health_scores(7))[0]["score"] != -2
                assert calls == [7]
                await database.get_health_scores(30)  # another window is its own entry
                assert calls == [7, 30]

                await database.record_health_events([("honeygain", "restart", "")])
                assert (await database.get_health_scores(7))[0]["restarts"] == 1
                await database.record_health_event("honeygain", "crash")
                assert (await database.get_health_scores(7))[0]["crashes"] == 1
                await database.purge_old_data()
                await database.get_health_scores(7)
                assert calls == [7, 30, 7, 7, 7]

                # The window slides with the clock: an old entry is recomputed.
                key = (str(database.DB_PATH), 7)
                stamp, rows = database._health_scores_cache[key]
                database._health_scores_cache[key] = (stamp - database.HEALTH_SCORES_TTL - 1, rows)
                await database.get_health_scores(7)
                assert calls == [7, 30, 7, 7, 7, 7]

        asyncio.run(run())

    def test_a_write_during_the_compute_is_not_hidden_by_the_cache(self, db):
        """A compute that read the rows before a write must not cache them after it."""
        real = database._compute_health_scores
        calls = []

        async def run():
            started, go_on = asyncio.Event(), asyncio.Event()

            async def slow(days):
                calls.append(days)
                result = await real(days)
                if len(calls) == 1:
                    started.set()
                    await go_on.wait()
                return result

            with patch.object(database, "_compute_health_scores", slow):
                await database.record_health_event("honeygain", "check_ok")
                reader = asyncio.create_task(database.get_health_scores(7))
                # A compute that raises never sets `started`: stop on the
                # reader too, so the test fails with its error instead of hanging.
                checkpoint = asyncio.create_task(started.wait())
                await asyncio.wait({checkpoint, reader}, timeout=10, return_when=asyncio.FIRST_COMPLETED)
                checkpoint.cancel()
                if reader.done():
                    await reader
                assert started.is_set(), "the compute never reached its checkpoint"
                await database.record_health_event("honeygain", "crash")
                go_on.set()
                assert (await reader)[0]["crashes"] == 0  # this caller asked before the write
                assert (await database.get_health_scores(7))[0]["crashes"] == 1
                assert calls == [7, 7]

        asyncio.run(run())


class TestWorkerKeys:
    def test_workers_table_has_api_key_enc_column(self, db):
        async def run():
            conn = await database._get_db()
            try:
                cur = await conn.execute("PRAGMA table_info(workers)")
                cols = {row["name"] for row in await cur.fetchall()}
                assert "api_key_enc" in cols
            finally:
                await conn.close()

        asyncio.run(run())

    def test_set_and_get_worker_key_round_trip(self, db):
        async def run():
            await database.upsert_worker("c1", "w1")
            assert await database.get_worker_key("c1") is None  # unenrolled
            await database.set_worker_key("c1", "super-secret-key")
            assert await database.get_worker_key("c1") == "super-secret-key"

        asyncio.run(run())

    def test_worker_key_stored_encrypted_at_rest(self, db):
        async def run():
            await database.upsert_worker("c1", "w1")
            await database.set_worker_key("c1", "super-secret-key")
            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT api_key_enc FROM workers WHERE client_id = 'c1'")
                row = await cur.fetchone()
                assert row["api_key_enc"].startswith("enc:")  # not stored in plaintext
                assert "super-secret-key" not in row["api_key_enc"]
            finally:
                await conn.close()

        asyncio.run(run())

    def test_get_worker_key_missing_worker_is_none(self, db):
        async def run():
            assert await database.get_worker_key("nope") is None

        asyncio.run(run())

    def test_key_confirmation_lifecycle(self, db):
        async def run():
            await database.upsert_worker("c1", "w1")
            # No key -> unenrolled + unconfirmed.
            assert await database.get_worker_key_state("c1") == (None, False)
            # Setting a key leaves it unconfirmed.
            await database.set_worker_key("c1", "k1")
            assert await database.get_worker_key_state("c1") == ("k1", False)
            # Confirming flips the flag.
            await database.confirm_worker_key("c1")
            assert await database.get_worker_key_state("c1") == ("k1", True)
            # Re-issuing a key resets confirmation.
            await database.set_worker_key("c1", "k2")
            assert await database.get_worker_key_state("c1") == ("k2", False)

        asyncio.run(run())

    def test_get_worker_key_state_missing_worker(self, db):
        async def run():
            assert await database.get_worker_key_state("nope") == (None, False)

        asyncio.run(run())

    def test_undecryptable_key_treated_as_unenrolled_not_empty_string(self, db):
        """Regression: if CASHPILOT_SECRET_KEY changes/rotates, a previously
        enrolled worker's encrypted key can no longer be decrypted.
        decrypt_value() maps that failure to "" -- get_worker_key_state() must
        NOT pass "" through as a real (never-matching) key, which would brick
        the worker in both directions (it can't authenticate with its old key,
        and it can't fall back to the shared bootstrap key either since it's
        already confirmed). It must report "no usable key" (None) so callers
        fall back to the shared key and the worker can re-enroll."""

        async def run():
            await database.upsert_worker("c1", "w1")
            await database.set_worker_key("c1", "real-worker-key")
            await database.confirm_worker_key("c1")

            # Simulate CASHPILOT_SECRET_KEY having changed: the stored ciphertext
            # was encrypted with the OLD key and can no longer be decrypted.
            with patch.object(database, "_fernet", Fernet(Fernet.generate_key())):
                key, confirmed = await database.get_worker_key_state("c1")
                assert key is None  # NOT "" -- "" would look like a real key
                assert confirmed is False
                assert await database.get_worker_key("c1") is None

        asyncio.run(run())


class TestDataRetention:
    def test_purge_returns_count(self, db):
        async def run():
            result = await database.purge_old_data()
            assert result == 0  # nothing old to purge

        asyncio.run(run())

    def test_purge_keeps_a_provider_with_a_reading_inside_retention(self, db):
        """A provider with a reading inside retention keeps every row: its reports
        read older days as a chain (client-1 opens the merged balance here). A
        provider with none goes entirely: a removed service's last balance must
        not stay in the dashboard total."""

        async def _reading(platform, source, day, days_ago):
            conn = await database._get_db()
            try:
                await conn.execute(
                    "INSERT INTO earnings (platform, balance, currency, date, source, created_at) "
                    "VALUES (?, 1, 'USD', ?, ?, datetime('now', ?))",
                    (platform, day, source, f"-{days_ago} days"),
                )
                await conn.commit()
            finally:
                await conn.close()

        async def run():
            old = database.RETENTION_DAYS + 30
            await _reading("honeygain", "server", "2024-01-01", old + 2)  # its provider is live -> kept
            await _reading("honeygain", "server", "2024-01-02", old)  # kept
            await _reading("honeygain", "server", "2025-06-01", 10)  # inside retention -> kept
            await _reading("honeygain", "client-1", "2024-01-03", old)  # opens the merged balance -> kept
            await _reading("retired", "server", "2024-01-01", old + 1)  # a removed service -> purged
            await _reading("retired", "server", "2024-01-02", old)  # its last balance -> purged too

            # Its two readings and its account registration.
            assert await database.purge_old_data() == 3

            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT platform, source, date FROM earnings ORDER BY platform, source, date")
                rows = [tuple(r) for r in await cur.fetchall()]
            finally:
                await conn.close()
            assert rows == [
                ("honeygain", "client-1", "2024-01-03"),
                ("honeygain", "server", "2024-01-01"),
                ("honeygain", "server", "2024-01-02"),
                ("honeygain", "server", "2025-06-01"),
            ]
            assert [r["platform"] for r in await database.get_earnings_summary()] == ["honeygain"]

        asyncio.run(run())

    def test_purge_trims_old_check_samples_but_keeps_lifecycle(self, db):
        """check_ok/check_down samples are trimmed at HEALTH_CHECK_RETENTION_DAYS,
        while lifecycle events (crash/restart/…) survive until RETENTION_DAYS and
        recent samples are untouched."""

        async def _insert(slug, event, days_ago):
            conn = await database._get_db()
            try:
                await conn.execute(
                    "INSERT INTO health_events (slug, event, created_at) VALUES (?, ?, datetime('now', ?))",
                    (slug, event, f"-{days_ago} days"),
                )
                await conn.commit()
            finally:
                await conn.close()

        async def run():
            await _insert("hg", "check_ok", 1)  # recent sample -> kept
            await _insert("hg", "check_ok", database.HEALTH_CHECK_RETENTION_DAYS + 10)  # old sample -> purged
            await _insert("hg", "crash", 300)  # lifecycle < 400d -> kept
            await _insert("hg", "crash", database.RETENTION_DAYS + 10)  # lifecycle > 400d -> purged

            deleted = await database.purge_old_data()
            assert deleted == 2  # the old sample + the ancient crash

            conn = await database._get_db()
            try:
                cur = await conn.execute("SELECT event, COUNT(*) c FROM health_events GROUP BY event ORDER BY event")
                rows = {r["event"]: r["c"] for r in await cur.fetchall()}
            finally:
                await conn.close()
            assert rows == {"check_ok": 1, "crash": 1}  # one recent sample + the 300d crash

        asyncio.run(run())

    def test_vacuum_reclaims_the_pages_a_delete_left(self, db):
        # A no-op vacuum_database() must fail this: the DELETE leaves free pages
        # (checked first, so the final check cannot pass vacuously), and only a
        # real VACUUM returns them.
        async def run():
            conn = await database._get_db()
            await conn.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000) "
                "INSERT INTO health_events (slug, event, detail) SELECT 'hg', 'check_ok', printf('%0500d', i) FROM n"
            )
            await conn.commit()
            await conn.execute("DELETE FROM health_events")
            await conn.commit()
            async with conn.execute("PRAGMA freelist_count") as cur:
                assert (await cur.fetchone())[0] > 0
            await database.vacuum_database()
            async with conn.execute("PRAGMA freelist_count") as cur:
                assert (await cur.fetchone())[0] == 0

        asyncio.run(run())

    def test_vacuum_waits_for_another_tasks_transaction_instead_of_committing_it(self, db):
        # Live on 1.50.1: at startup another task's transaction on the shared
        # connection made every VACUUM fail. VACUUM must neither fail nor commit
        # that transaction; here the other task rolls back, so its row must vanish.
        async def run():
            shared = await database._get_db()
            await shared.execute("INSERT INTO config (key, value) VALUES ('half_done', 'x')")
            assert shared.in_transaction

            async def other_task_rolls_back():
                await asyncio.sleep(0.3)
                await shared.rollback()

            await asyncio.gather(database.vacuum_database(), other_task_rolls_back())
            cur = await shared.execute("SELECT COUNT(*) FROM config WHERE key = 'half_done'")
            assert (await cur.fetchone())[0] == 0

        asyncio.run(run())


class TestEncryption:
    def test_encrypt_decrypt_round_trip(self):
        encrypted = database.encrypt_value("secret123")
        assert encrypted.startswith("enc:")
        assert database.decrypt_value(encrypted) == "secret123"

    def test_decrypt_unencrypted_value(self):
        assert database.decrypt_value("plaintext") == "plaintext"

    def test_is_secret_key(self):
        assert database._is_secret_key("honeygain_password")
        assert database._is_secret_key("grass_access_token")
        assert database._is_secret_key("proxyrack_api_key")
        assert not database._is_secret_key("honeygain_email")
        assert not database._is_secret_key("collect_interval")
