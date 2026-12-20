#!/usr/bin/env python3
"""Generate deterministic 3.x oracle vectors for car S2 routes:
  - POST /api/collect
  - GET  /api/collector-alerts
  - GET  /api/notifications
  - PUT  /api/notifications
  - GET  /api/services/deployed (owner + reader)

Run from repo root with the 3.x virtualenv, e.g.:
  /Volumes/Data/scratch/cp-b8-fix/p3-train-venv/bin/python \
      rust/apps/server/tests/fixtures/generate_s2_oracle.py
"""

from __future__ import annotations

import asyncio
import json
import os
import sqlite3
import sys
import tempfile
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[5]
sys.path.insert(0, str(REPO_ROOT))

FROZEN_NOW = datetime(2026, 12, 20, 12, 0, 0, tzinfo=UTC)
FROZEN_NOW_SQL = "2026-12-20 12:00:00"
FIXTURE_OUT = Path(__file__).resolve().parent / "s2_collector_oracle.json"


def _seed_db(db_path: Path, encrypt_fn: Any, bitping_fp: str) -> None:
    conn = sqlite3.connect(db_path)
    cur = conn.cursor()

    # Users (owner id=1, viewer id=2, writer id=3)
    cur.execute("INSERT INTO users (id, username, password, role) VALUES (1, 'owner1', 'unused', 'owner')")
    cur.execute("INSERT INTO users (id, username, password, role) VALUES (2, 'viewer1', 'unused', 'viewer')")
    cur.execute("INSERT INTO users (id, username, password, role) VALUES (3, 'writer1', 'unused', 'writer')")

    # Config: collector creds, balance_read_at, drift_ignored, notification prefs
    cur.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, ?, ?)",
        ("honeygain_email", "hg@example.com", FROZEN_NOW_SQL),
    )
    cur.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, ?, ?)",
        ("honeygain_password", encrypt_fn("hg-pass-val"), FROZEN_NOW_SQL),
    )
    cur.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, ?, ?)",
        ("bitping_email", "bp@example.com", FROZEN_NOW_SQL),
    )
    cur.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, ?, ?)",
        ("bitping_password", encrypt_fn("bp-pass-val"), FROZEN_NOW_SQL),
    )
    cur.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, ?, ?)",
        ("proxyrack_api_key", encrypt_fn("pr-key-val"), FROZEN_NOW_SQL),
    )
    cur.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, ?, ?)",
        ("_balance_read_at:proxyrack", "2026-12-20 10:00:00", FROZEN_NOW_SQL),
    )
    cur.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, ?, ?)",
        ("drift_ignored", json.dumps({"bitping|1": bitping_fp}, sort_keys=True), FROZEN_NOW_SQL),
    )

    # Workers
    worker1_containers = [
        {
            "slug": "honeygain",
            "name": "cashpilot-honeygain",
            "status": "running",
            "image": "honeygain/honeygain:latest",
            "cpu_percent": 1.25,
            "memory_mb": 64.5,
            "deployed_by": "worker",
            "instance": 1,
            "network": "cashpilot-isolated",
            "runtime": "runsc",
        },
        {
            "slug": "bitping",
            "name": "cashpilot-bitping",
            "status": "running",
            "image": "bitping/bitpingd:latest",
            "cpu_percent": 0.5,
            "memory_mb": 32.0,
            "deployed_by": "worker",
            "instance": 1,
            "network": "cashpilot-isolated",
            "runtime": "runc",
            "shape": {
                "image": "bitping/bitpingd:latest",
                "network_mode": "host",
                "restart_policy": "no",
            },
        },
        {
            "slug": "earnapp",
            "name": "cashpilot-earnapp",
            "status": "exited",
            "image": "fazalfarhan01/earnapp:lite",
            "cpu_percent": 0.0,
            "memory_mb": 0.0,
            "deployed_by": "worker",
            "instance": 1,
            "network": "bridge",
            "runtime": "runc",
            "held": "Stopped by LAN fence",
            "held_reason": {
                "code": "reason.fence.off",
                "params": {},
            },
            "shape": {
                "image": "fazalfarhan01/earnapp:lite",
                "network_mode": "host",
                "restart_policy": "no",
            },
        },
        {
            "slug": "traffmonetizer",
            "name": "user-tm",
            "status": "running",
            "image": "traffmonetizer/cli_v2:latest",
            "cpu_percent": 0.2,
            "memory_mb": 18.0,
            "deployed_by": "external",
            "instance": 1,
            "network": "bridge",
            "runtime": "runc",
            "shape": {
                "image": "traffmonetizer/cli_v2:latest",
                "network_mode": "host",
                "restart_policy": "no",
            },
        },
        {
            "slug": "proxyrack",
            "name": "cashpilot-proxyrack",
            "status": "restarting",
            "image": "proxyrack/pop:latest",
            "cpu_percent": 0.1,
            "memory_mb": 12.0,
            "deployed_by": "worker",
            "instance": 1,
            "fatal": "account_disabled",
            "fatal_at": "2026-12-20T11:58:00Z",
        },
        {
            "slug": "custom-mybox",
            "name": "cashpilot-custom-mybox",
            "status": "running",
            "image": "ghcr.io/example/mybox:v1",
            "cpu_percent": 0.3,
            "memory_mb": 20.0,
            "deployed_by": "worker",
            "instance": 1,
        },
    ]
    worker1_sysinfo = {
        "docker_available": True,
        "containers_listed": True,
        "proxied_listed": True,
        "routes_read": True,
        "arch": "amd64",
        "os": "Linux",
        "isolation": {
            "mode": "on",
            "fence": {"state": "applied"},
        },
        "layers": {
            "runtimes": [
                {"name": "runsc", "gvisor": True, "hostnet": True},
                {"name": "runc", "gvisor": False, "hostnet": True},
            ]
        },
        "proxied": [
            {
                "slug": "packetstream",
                "name": "cashpilot-packetstream",
                "status": "running",
                "image": "packetstream/psclient:latest",
                "routed": True,
                "proxy_id": 7,
                "exit_ip": "203.0.113.10",
                "exit_country": "NL",
                "tunnel_status": "up",
                "held": None,
                "cpu_percent": None,
                "memory_mb": None,
            }
        ],
    }
    cur.execute(
        """INSERT INTO workers
           (id, client_id, name, url, status, containers, apps, system_info, last_heartbeat)
           VALUES (1, 'worker-alpha-cid', 'node-alpha', 'http://10.0.0.1:8081', 'online', ?, '[]', ?, '2026-12-20 11:59:30')""",
        (json.dumps(worker1_containers), json.dumps(worker1_sysinfo)),
    )

    worker2_apps = [
        {"slug": "honeygain", "running": True, "net_tx_24h": 1000, "net_rx_24h": 2000},
        {"slug": "repocket", "running": None, "net_tx_24h": 0, "net_rx_24h": 0},
    ]
    worker2_sysinfo = {"device_type": "android", "os": "Android"}
    cur.execute(
        """INSERT INTO workers
           (id, client_id, name, url, status, containers, apps, system_info, last_heartbeat)
           VALUES (2, 'phone-1-cid', 'phone-1', '', 'online', '[]', ?, ?, '2026-12-20 11:59:30')""",
        (json.dumps(worker2_apps), json.dumps(worker2_sysinfo)),
    )

    # Deployments: grass (external), pawns (missing > 30m), honeygain (running)
    cur.execute(
        "INSERT INTO deployments (slug, container_id, status, deployed_at) VALUES ('grass', '', 'external', '2026-12-19 00:00:00')"
    )
    cur.execute(
        "INSERT INTO deployments (slug, container_id, status, deployed_at) VALUES ('pawns', 'cid-pawns', 'running', '2026-12-20 10:00:00')"
    )
    cur.execute(
        "INSERT INTO deployments (slug, container_id, status, deployed_at) VALUES ('honeygain', 'cid-hg', 'running', '2026-12-20 10:00:00')"
    )
    cur.execute(
        "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('pawns', 1, ?, '2026-12-20 10:00:00')",
        (encrypt_fn(json.dumps({"image": "iproyal/pawns-cli:latest"})),),
    )

    # Custom service
    cur.execute(
        "INSERT INTO custom_services (slug, definition_encrypted, created_at) VALUES ('custom-mybox', ?, '2026-12-19 00:00:00')",
        (encrypt_fn(json.dumps({"name": "My Box", "image": "ghcr.io/example/mybox:v2"})),),
    )

    # Earnings
    cur.execute(
        """INSERT INTO earnings (platform, balance, currency, date, source)
           VALUES ('honeygain', 12.5, 'USD', '2026-12-20', 'server')"""
    )
    cur.execute(
        """INSERT INTO earnings (platform, balance, currency, date, source)
           VALUES ('grass', 450.0, 'POINTS', '2026-12-20', 'server')"""
    )

    # Health events within 7 days of 2026-12-20 12:00:00
    health_rows = [
        ("honeygain", "check_ok", "2026-12-20 11:00:00"),
        ("honeygain", "check_ok", "2026-12-20 10:00:00"),
        ("honeygain", "check_ok", "2026-12-20 09:00:00"),
        ("honeygain", "check_down", "2026-12-20 08:00:00"),
        ("honeygain", "restart", "2026-12-19 12:00:00"),
        ("honeygain", "crash", "2026-12-19 11:00:00"),
        ("honeygain", "crash", "2026-12-19 10:00:00"),
        ("honeygain", "crash", "2026-12-19 09:00:00"),
    ]
    for slug, ev, ts in health_rows:
        cur.execute(
            "INSERT INTO health_events (slug, event, detail, created_at) VALUES (?, ?, '', ?)",
            (slug, ev, ts),
        )

    # Alerts table
    long_err = "Honeygain login rejected: " + ("x" * 220)
    cur.execute(
        """INSERT INTO alerts (kind, subject, message, category, push_pending, created_at)
           VALUES ('collector', 'honeygain', ?, 'auth', 0, '2026-12-20 11:50:00')""",
        (long_err,),
    )
    cur.execute(
        """INSERT INTO alerts (kind, subject, message, category, push_pending, created_at)
           VALUES ('notice', 'bitping', 'Link device in dashboard', NULL, 0, '2026-12-20 11:45:00')"""
    )
    cur.execute(
        """INSERT INTO alerts (kind, subject, message, category, push_pending, created_at)
           VALUES ('worker', 'worker-alpha-cid', 'Worker offline briefly', NULL, 0, '2026-12-20 11:40:00')"""
    )
    cur.execute(
        """INSERT INTO alerts (kind, subject, message, category, push_pending, created_at)
           VALUES ('activity_mail', 'worker-alpha-cid:honeygain', 'Container opened SMTP port 25', NULL, 0, '2026-12-20 11:30:00')"""
    )
    cur.execute(
        """INSERT INTO alerts (kind, subject, message, category, push_pending, created_at)
           VALUES ('activity_lan', 'worker-alpha-cid:earnapp', 'Old LAN probe >24h ago', NULL, 0, '2026-12-18 11:30:00')"""
    )
    cur.execute(
        """INSERT INTO alerts (kind, subject, message, category, push_pending, created_at)
           VALUES ('collector', 'proxyrack', 'Auth refused', 'auth', 0, '2026-12-20 11:55:00')"""
    )
    cur.execute(
        """INSERT INTO alerts (kind, subject, message, category, push_pending, refused_at, account_evidence, created_at)
           VALUES ('account_disabled', 'proxyrack', 'Proxyrack disabled this account', 'collector', 0,
                   '2026-12-20 11:58:00', '{"collector_at":"2026-12-20T11:58:00Z"}', '2026-12-20 11:58:00')"""
    )
    cur.execute("INSERT OR REPLACE INTO collection_status (id, succeeded) VALUES (1, 1)")

    conn.commit()
    conn.close()


def extra_retention(conn, enc):
    conn.execute(
        "INSERT INTO alerts (kind, subject, message, category, push_pending, created_at) "
        "VALUES ('retention', 'earnings', 'Retention stopped: a purge would change a report', NULL, 0, '2026-12-20 11:20:00')"
    )


def extra_proxy_cap(conn, enc):
    conn.execute(
        "INSERT INTO proxies (id, definition_encrypted, state) VALUES (1, ?, ?)",
        (
            enc(json.dumps({"name": "Home exit", "url": "socks5://203.0.113.5:1080"})),
            json.dumps({"capped_at": "2026-12-20 11:00:00"}),
        ),
    )


def extra_tz_utc(conn, enc):
    conn.execute("INSERT INTO user_preferences (user_id, timezone) VALUES (1, 'UTC')")


def extra_tz_space(conn, enc):
    conn.execute("INSERT INTO user_preferences (user_id, timezone) VALUES (1, ' Europe/Madrid')")


def extra_tax_zero(conn, enc):
    conn.execute("DELETE FROM earnings")
    conn.execute(
        "INSERT INTO earnings (platform, balance, currency, date, source) VALUES ('honeygain', 0.0, 'USD', '2026-06-01', 'server')"
    )


def extra_tax_payout(conn, enc):
    conn.execute("DELETE FROM earnings")
    conn.execute(
        "INSERT INTO payouts (platform, amount, currency, confirmed, detected_at) "
        "VALUES ('honeygain', 20.0, 'USD', 1, '2026-07-01 10:00:00')"
    )


def extra_balances(conn, enc):
    # grass: a backfilled older reading written after the current one (higher id, older date).
    conn.execute(
        "INSERT INTO earnings (platform, balance, currency, date, source) VALUES ('grass', 100.0, 'POINTS', '2026-12-01', 'server')"
    )


def extra_claim_paused(conn, enc):
    conn.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES ('mysterium_email', 'my@example.com', '2026-12-20 12:00:00')"
    )
    conn.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES ('mysterium_password', ?, '2026-12-20 12:00:00')",
        (enc("my-pass"),),
    )
    conn.execute(
        "INSERT INTO deployments (slug, container_id, status, deployed_at) VALUES ('mysterium', '', 'external', '2026-12-19 00:00:00')"
    )
    conn.execute(
        "INSERT INTO earnings (platform, balance, currency, date, source) VALUES ('mysterium', 1.5, 'MYST', '2026-12-20', 'server')"
    )
    conn.commit()
    from app import database
    from app.collectors import login_fingerprint

    cfg = asyncio.run(database.get_config())
    fp = login_fingerprint("mysterium", cfg)
    conn.execute(
        "INSERT INTO claim_state (slug, auto_enabled, enabled_by, enabled_at, paused, login_fp) "
        "VALUES ('mysterium', 1, 1, '2026-12-19 00:00:00', 'captcha', ?)",
        (fp,),
    )
    return fp


def extra_accounts(conn, enc):
    conn.executemany(
        "INSERT INTO earnings (platform, balance, currency, date, source, account_id) "
        "VALUES ('grass', ?, 'POINTS', '2026-12-20', 'server', ?)",
        [(35, "one"), (65, "two"), (300, "old")],
    )
    conn.execute("UPDATE source_accounts SET retired=1 WHERE account_id='old'")


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="cp-s2-oracle-") as tmp:
        data_dir = Path(tmp)
        os.environ["CASHPILOT_DATA_DIR"] = str(data_dir)
        os.environ["CASHPILOT_API_KEY"] = "oracle-admin-token"
        os.environ["CASHPILOT_READONLY_API_KEY"] = "oracle-reader-token"
        os.environ["CASHPILOT_DRIFT_WARNINGS"] = "1"
        os.environ["CASHPILOT_COLLECT_INTERVAL"] = "30"
        # Ensure notification channels are unset for baseline oracle
        for k in (
            "CASHPILOT_NTFY_URL",
            "CASHPILOT_WEBHOOK_URL",
            "CASHPILOT_TELEGRAM_BOT_TOKEN",
            "CASHPILOT_TELEGRAM_CHAT_ID",
            "TZ",
        ):
            os.environ.pop(k, None)

        from fastapi.testclient import TestClient

        from app import auth, catalog, database, drift, notify_prefs
        from app import main as app_main

        # Init DB schema
        asyncio.run(database.init_db())
        bitping_svc = catalog.get_service("bitping")
        bitping_fp = drift.catalog_fingerprint(bitping_svc)
        _seed_db(Path(database.DB_PATH), database.encrypt_value, bitping_fp)

        # Freeze clock & restore alerts in app_main
        from app.routers import claims

        now = FROZEN_NOW

        class Clock(datetime):
            @classmethod
            def now(cls, tz=None):
                return now.astimezone(tz) if tz else now.replace(tzinfo=None)

        # Preserve the app's real timezone chain and 24-hour activity filter.
        app_main.datetime = Clock
        app_main._now_utc = lambda: now
        claims._now = lambda: now

        # Health scores and account rules use SQLite's independent wall clock.
        execute = database._BorrowedConnection.execute

        def frozen_execute(self, sql, *args, **kwargs):
            stamp = now.strftime("%Y-%m-%d %H:%M:%S")
            return execute(self, sql.replace("'now'", f"'{stamp}'"), *args, **kwargs)

        database._BorrowedConnection.execute = frozen_execute
        app_main._spawn = lambda coro: coro.close()
        app_main._collection_has_run = True
        app_main._last_collection_finished = 1000.0
        import time as _time

        _orig_monotonic = _time.monotonic
        _time.monotonic = lambda: 1042.0  # age = 42s, fresh (42 <= 2.5*30*60=4500)

        # Restore persisted alerts the same way startup does
        asyncio.run(app_main._warm_collector_alerts())
        asyncio.run(app_main._refresh_activity_bell())
        notify_prefs.set_current(notify_prefs.defaults())

        client = TestClient(app_main.app, raise_server_exceptions=True)

        reader_hdr = {"Authorization": "Bearer oracle-reader-token"}
        owner_cookie = {"cashpilot_session": auth.create_session_token(1, "owner1", "owner")}
        viewer_cookie = {"cashpilot_session": auth.create_session_token(2, "viewer1", "viewer")}
        writer_cookie = {"cashpilot_session": auth.create_session_token(3, "writer1", "writer")}
        origin_hdr = {"Origin": "http://testserver"}

        vectors: dict[str, Any] = {
            "frozen_now": "2026-12-20T12:00:00Z",
            "bitping_fingerprint": bitping_fp,
        }

        # 1. POST /api/collect
        vectors["post_collect"] = {
            "anon": {
                "status": client.post("/api/collect").status_code,
            },
            "reader": {
                "status": client.post("/api/collect", headers=reader_hdr).status_code,
                "body": client.post("/api/collect", headers=reader_hdr).json(),
            },
            "viewer": {
                "status": client.post("/api/collect", cookies=viewer_cookie, headers=origin_hdr).status_code,
                "body": client.post("/api/collect", cookies=viewer_cookie, headers=origin_hdr).json(),
            },
            "writer": {
                "status": client.post("/api/collect", cookies=writer_cookie, headers=origin_hdr).status_code,
                "body": client.post("/api/collect", cookies=writer_cookie, headers=origin_hdr).json(),
            },
            "owner": {
                "status": client.post("/api/collect", cookies=owner_cookie, headers=origin_hdr).status_code,
                "body": client.post("/api/collect", cookies=owner_cookie, headers=origin_hdr).json(),
            },
        }

        # 2. GET /api/collector-alerts (viewer + owner)
        r_alerts_viewer = client.get("/api/collector-alerts", cookies=viewer_cookie)
        r_alerts_owner = client.get("/api/collector-alerts", cookies=owner_cookie)
        vectors["get_collector_alerts"] = {
            "anon_status": client.get("/api/collector-alerts").status_code,
            "reader_status": client.get("/api/collector-alerts", headers=reader_hdr).status_code,
            "viewer": {"status": r_alerts_viewer.status_code, "body": r_alerts_viewer.json()},
            "owner": {"status": r_alerts_owner.status_code, "body": r_alerts_owner.json()},
        }

        # Replay the reviewer's extra rows independently against the same seed.
        claim_fingerprint = None
        cases = {}
        base = sqlite3.connect(":memory:")
        conn = sqlite3.connect(database.DB_PATH)
        conn.backup(base)
        for name, extra in (
            ("claim_paused", extra_claim_paused),
            ("retention", extra_retention),
            ("proxy_cap", extra_proxy_cap),
            ("tax_zero", extra_tax_zero),
            ("tax_payout", extra_tax_payout),
            ("tax_done", None),
            ("stale", None),
            ("tz_utc_env", extra_tz_utc),
            ("tz_space", extra_tz_space),
            ("balances", extra_balances),
            ("accounts", extra_accounts),
        ):
            if extra:
                result = extra(conn, database.encrypt_value)
                if name == "claim_paused":
                    claim_fingerprint = result
            if name == "tax_done":
                conn.execute("INSERT INTO config(key,value) VALUES ('tax_export_reminder_done','2027-01-02 12:00:00')")
            conn.commit()
            now = datetime(2027, 1, 15, 12, tzinfo=UTC) if name.startswith("tax_") else FROZEN_NOW
            app_main._last_collection_finished = 1042.0 - (4501 if name == "stale" else 42)
            asyncio.run(app_main._warm_collector_alerts())
            asyncio.run(app_main._refresh_activity_bell())
            if name.startswith("tz_"):
                if name == "tz_utc_env":
                    os.environ["TZ"] = "America/New_York"
                body = client.get("/api/notifications", cookies=owner_cookie).json()
                cases[name] = {key: body[key] for key in ("timezone", "quiet_now")}
                os.environ.pop("TZ", None)
            elif name in ("balances", "accounts"):
                body = client.get("/api/services/deployed", cookies=owner_cookie).json()
                cases[name] = next(row for row in body if row["slug"] == "grass")
            else:
                cases[name] = {"owner": client.get("/api/collector-alerts", cookies=owner_cookie).json()}
                if name in ("retention", "proxy_cap", "claim_paused"):
                    cases[name]["viewer"] = client.get("/api/collector-alerts", cookies=viewer_cookie).json()
                if name == "claim_paused":
                    conn.execute("UPDATE config SET value='other@example.com' WHERE key='mysterium_email'")
                    conn.commit()
                    cases[name]["changed_login"] = client.get("/api/collector-alerts", cookies=owner_cookie).json()
            base.backup(conn)
        base.close()
        conn.close()
        now = FROZEN_NOW
        app_main._last_collection_finished = 1000.0
        asyncio.run(app_main._warm_collector_alerts())
        asyncio.run(app_main._refresh_activity_bell())

        # 3. GET / PUT /api/notifications
        r_notif_get = client.get("/api/notifications", cookies=owner_cookie)
        r_notif_get_es = client.get("/api/notifications", cookies=owner_cookie, headers={"Accept-Language": "es"})
        r_notif_viewer = client.get("/api/notifications", cookies=viewer_cookie)
        r_notif_put_bad_time = client.put(
            "/api/notifications",
            cookies=owner_cookie,
            headers=origin_hdr,
            json={"quiet": {"from": "25:00"}},
        )
        put_payload = {
            "kinds": {"collection": {"push": True, "badge": False}},
            "quiet": {
                "on": True,
                "from": "22:00",
                "to": "07:00",
                "days": [0, 1, 2, 3, 4],
                "let_through": "urgent",
            },
        }
        r_notif_put_ok = client.put("/api/notifications", cookies=owner_cookie, headers=origin_hdr, json=put_payload)
        r_alerts_after_badge_off = client.get("/api/collector-alerts", cookies=owner_cookie)

        vectors["notifications"] = {
            "viewer_status": r_notif_viewer.status_code,
            "viewer_body": r_notif_viewer.json(),
            "get_default_en": {"status": r_notif_get.status_code, "body": r_notif_get.json()},
            "get_default_es": {"status": r_notif_get_es.status_code, "body": r_notif_get_es.json()},
            "put_bad_time": {
                "status": r_notif_put_bad_time.status_code,
                "body": r_notif_put_bad_time.json(),
            },
            "put_payload": put_payload,
            "put_ok": {"status": r_notif_put_ok.status_code, "body": r_notif_put_ok.json()},
            "alerts_badge_off_after_put": r_alerts_after_badge_off.json()["badge_off"],
        }

        # 4. GET /api/services/deployed (owner + reader)
        r_dep_owner = client.get("/api/services/deployed", cookies=owner_cookie)
        r_dep_reader = client.get("/api/services/deployed", headers=reader_hdr)
        vectors["get_services_deployed"] = {
            "anon_status": client.get("/api/services/deployed").status_code,
            "owner": {"status": r_dep_owner.status_code, "body": r_dep_owner.json()},
            "reader": {"status": r_dep_reader.status_code, "body": r_dep_reader.json()},
        }

        vectors["claim_fingerprint"] = claim_fingerprint
        vectors["cases"] = cases
        variants = vectors["put_variants"] = []
        for raw in (
            "",
            "{not-json",
            '{"quiet": {"on": tru}}',
            "NaN",
            "Infinity",
            "-Infinity",
            '{"quiet":{"on":NaN}}',
            '{"quiet":{"days":[Infinity]}}',
            '{"quiet":{"days":[1NaN]}}',
            '{"quiet":{"on":-NaN}}',
            '{"quiet":{"from":"NaN"}}',
            "[]",
            "null",
            '{"é": 1,\n "quiet": fals}',
            '{"x":}',
            '{"x":1}junk',
            '{"quiet":{"from":"21:00\\n"}}',
            '{"quiet":{"days":[100000000000000000000]}}',
            '{"quiet":{"days":[1.0]}}',
            '{"quiet":{"days":[true]}}',
            '{"kinds":{"payouts":{"badge":1}}}',
            '{"kinds":null}',
            '{"kinds":{"payouts":null}}',
            '{"quiet":{"to":"21:00"}}',
            '{"quiet":{"let_through":["alerts"]}}',
            '{"quiet":{"days":[3,1,1]},"bogus":1}',
            '{"quiet":{"days":[-1]}}',
            '{"kinds":{"reminders":{"push":false,"badge":false}},"quiet":{"on":false}}',
        ):
            r = client.put("/api/notifications", cookies=owner_cookie, headers=origin_hdr, content=raw)
            variants.append({"raw": raw, "status": r.status_code, "body": r.json()})

        _time.monotonic = _orig_monotonic
        # TestClient creates short-lived loops. Their shared SQLite worker threads
        # otherwise keep this standalone script alive after writing the fixture.
        for shared in database._shared_conns.values():
            asyncio.run(shared.close())
        database._shared_conns.clear()

    FIXTURE_OUT.write_text(json.dumps(vectors, indent=2, sort_keys=False) + "\n", encoding="utf-8")
    print(f"Wrote {FIXTURE_OUT} ({FIXTURE_OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
