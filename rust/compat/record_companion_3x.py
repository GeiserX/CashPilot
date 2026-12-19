#!/usr/bin/env python3
"""Record golden 3.x HTTP responses (status, content-type, body) from the real Python app
for `rust/apps/server/tests/companion_gate.rs`.

Usage:
    /path/to/.venv/bin/python rust/compat/record_companion_3x.py \
        --out rust/apps/server/tests/fixtures/companion_3x_golden.json
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import sqlite3
import sys
import tempfile
from datetime import UTC, datetime
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT))


def _fixture_key(role: str, digit: str) -> str:
    """Build a fixed, non-secret test key at run time (same value every run)."""
    return "-".join(["companion", role, "key", digit * 6])


READONLY_KEY = _fixture_key("ro", "1")
ADMIN_KEY = _fixture_key("adm", "2")
FLEET_KEY = _fixture_key("flt", "3")
SEED_DATE = "2026-12-10"
SEED_TS = "2026-12-10 00:00:00"
FROZEN_NOW = datetime(2026, 12, 19, 12, 0, 0, tzinfo=UTC)
FROZEN_NOW_ISO = FROZEN_NOW.strftime("%Y-%m-%dT%H:%M:%SZ")

SAMPLED_ROUTES: list[tuple[str, str, dict[str, str]]] = [
    ("/api/fleet/summary", "readonly", {}),
    ("/api/mode", "admin", {}),
    ("/api/earnings", "admin", {}),
    ("/api/earnings/summary", "readonly", {}),
    ("/api/health/scores", "readonly", {}),
    ("/api/workers", "admin", {}),
    ("/api/workers/1", "admin", {}),
    ("/api/config", "admin", {}),
    ("/api/services", "admin", {}),
    ("/api/services", "admin", {"Cookie": "cp-lang=es"}),
    ("/api/services/available", "admin", {}),
    ("/api/services/honeygain", "admin", {}),
]


class _FrozenDateTime(datetime):
    @classmethod
    def now(cls, tz=None):
        if tz is None:
            return FROZEN_NOW.replace(tzinfo=None)
        return FROZEN_NOW.astimezone(tz)


async def record(out_path: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="cp-3x-record-") as tmp:
        tmp_dir = Path(tmp)
        os.environ["CASHPILOT_DATA_DIR"] = str(tmp_dir)
        os.environ["CASHPILOT_FLEET_DIR"] = str(tmp_dir / "fleet")
        os.environ["CASHPILOT_READONLY_API_KEY"] = READONLY_KEY
        os.environ["CASHPILOT_ADMIN_API_KEY"] = ADMIN_KEY
        os.environ["CASHPILOT_API_KEY"] = FLEET_KEY
        os.environ["CASHPILOT_SECRET_KEY"] = "companion-gate-secret-key-0123456789"
        os.environ["CASHPILOT_VERSION"] = "dev"
        os.environ["CASHPILOT_MODE"] = "server"

        import httpx

        from app import auth, database, main

        orig_datetimes = [
            (database, getattr(database, "datetime", None)),
            (main, getattr(main, "datetime", None)),
        ]
        for mod, orig in orig_datetimes:
            if orig is not None:
                mod.datetime = _FrozenDateTime

        try:
            await database.init_db()
            pw_hash = auth.hash_password("".join(["Companion", "Owner", "123", "!"]))

            conn = sqlite3.connect(str(database.DB_PATH))
            try:
                conn.execute(
                    "INSERT INTO users (username, password, role) VALUES ('owner', ?, 'owner')",
                    (pw_hash,),
                )
                conn.execute(
                    "INSERT INTO deployments (slug, container_id, status) VALUES ('honeygain', 'cid-hg', 'running')"
                )
                conn.execute(
                    "INSERT INTO earnings (platform, balance, currency, date, source, account_id) "
                    "VALUES ('honeygain', 10.0, 'USD', '2026-12-09', 'server', '')",
                )
                conn.execute(
                    "INSERT INTO earnings (platform, balance, currency, date, source, account_id) "
                    "VALUES ('honeygain', 14.25, 'USD', ?, 'server', '')",
                    (SEED_DATE,),
                )
                conn.execute(
                    "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at, confirmed_at) "
                    "VALUES ('honeygain', 2.5, 'USD', 1, 'paypal', ?, ?)",
                    (SEED_TS, SEED_TS),
                )
                conn.execute(
                    "INSERT INTO workers (id, name, url, client_id, status, key_confirmed, registered_at) "
                    "VALUES (1, 'worker-1', 'http://10.0.0.5:8081', 'worker-1', 'online', 1, ?)",
                    (SEED_TS,),
                )
                conn.commit()
            finally:
                conn.close()

            transport = httpx.ASGITransport(app=main.app)
            records = []
            async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
                for path, role, extra_headers in SAMPLED_ROUTES:
                    key = READONLY_KEY if role == "readonly" else ADMIN_KEY
                    req_headers = {"Authorization": f"Bearer {key}", **extra_headers}
                    resp = await client.get(path, headers=req_headers)
                    ct = resp.headers.get("content-type", "")
                    try:
                        body = resp.json()
                    except Exception:
                        body = resp.text
                    entry = {
                        "path": path,
                        "role": role,
                        "status": resp.status_code,
                        "content_type": ct,
                        "body": body,
                    }
                    if extra_headers:
                        entry["headers"] = dict(extra_headers)
                    records.append(entry)

            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(
                json.dumps(
                    {
                        "seed_date": SEED_DATE,
                        "seed_ts": SEED_TS,
                        "frozen_now": FROZEN_NOW_ISO,
                        "routes": records,
                    },
                    indent=2,
                )
                + "\n"
            )
            print(f"Wrote {len(records)} 3.x golden responses to {out_path}")
        finally:
            for mod, orig in orig_datetimes:
                if orig is not None:
                    mod.datetime = orig
            await database.close_shared()
            current = asyncio.current_task()
            pending = [t for t in asyncio.all_tasks() if t is not current and not t.done()]
            for task in pending:
                task.cancel()
            if pending:
                await asyncio.gather(*pending, return_exceptions=True)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--out",
        type=Path,
        default=REPO_ROOT / "rust/apps/server/tests/fixtures/companion_3x_golden.json",
    )
    args = parser.parse_args()
    asyncio.run(record(args.out))


if __name__ == "__main__":
    main()
