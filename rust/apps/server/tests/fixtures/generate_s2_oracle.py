#!/usr/bin/env python3
"""Generate deterministic 3.x oracle vectors for car S2 routes:
  - POST /api/collect
  - GET  /api/collector-alerts
  - GET  /api/notifications
  - PUT  /api/notifications
  - GET  /api/services/deployed (owner + reader)

Run from repo root with the 3.x virtualenv, e.g.:
  /Volumes/Data/scratch/cp-b8-fix/p3t3/.venv/bin/python \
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
os.chdir(REPO_ROOT)

FROZEN_NOW = datetime(2026, 12, 20, 12, 0, 0, tzinfo=UTC)
FROZEN_NOW_SQL = "2026-12-20 12:00:00"
FIXTURE_OUT = Path(__file__).resolve().parent / "s2_collector_oracle.json"


def _seed_db(db_path: Path, encrypt_fn: Any, bitping_fp: str) -> None:
    conn = sqlite3.connect(db_path)
    cur = conn.cursor()

    # Users (owner id=1, viewer id=2, writer id=3)
    cur.execute(
        "INSERT INTO users (id, username, password, role) VALUES (1, 'owner1', 'unused', 'owner')"
    )
    cur.execute(
        "INSERT INTO users (id, username, password, role) VALUES (2, 'viewer1', 'unused', 'viewer')"
    )
    cur.execute(
        "INSERT INTO users (id, username, password, role) VALUES (3, 'writer1', 'unused', 'writer')"
    )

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

        from app import auth, catalog, database, drift, main as app_main, notify_prefs

        # Init DB schema
        asyncio.run(database.init_db())
        bitping_svc = catalog.get_service("bitping")
        bitping_fp = drift.catalog_fingerprint(bitping_svc)
        _seed_db(Path(database.DB_PATH), database.encrypt_value, bitping_fp)

        # Freeze clock & restore alerts in app_main
        app_main._now_utc = lambda: FROZEN_NOW
        app_main._obligations_now = lambda: asyncio.sleep(0, result=FROZEN_NOW)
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

        admin_hdr = {"Authorization": "Bearer oracle-admin-token"}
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

        # 3. GET / PUT /api/notifications
        r_notif_get = client.get("/api/notifications", cookies=owner_cookie)
        r_notif_get_es = client.get(
            "/api/notifications", cookies=owner_cookie, headers={"Accept-Language": "es"}
        )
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
        r_notif_put_ok = client.put(
            "/api/notifications", cookies=owner_cookie, headers=origin_hdr, json=put_payload
        )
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
        _ = admin_hdr
        vectors["get_services_deployed"] = {
            "anon_status": client.get("/api/services/deployed").status_code,
            "owner": {"status": r_dep_owner.status_code, "body": r_dep_owner.json()},
            "reader": {"status": r_dep_reader.status_code, "body": r_dep_reader.json()},
        }

        _time.monotonic = _orig_monotonic

    FIXTURE_OUT.write_text(json.dumps(vectors, indent=2, sort_keys=False) + "\n", encoding="utf-8")
    print(f"Wrote {FIXTURE_OUT} ({FIXTURE_OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
