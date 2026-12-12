"""Private ASGI adapter using the v22 history seed and the income HTTP probes."""

import asyncio
import importlib.util
import json
import os
import sys
from contextlib import nullcontext, redirect_stdout
from datetime import date
from pathlib import Path
from unittest.mock import patch

COMPAT = Path(__file__).resolve().parents[1]


def adapter(name):
    path = COMPAT / name / "reference.py"
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


history = adapter("account-history")
income = adapter("income-http")
# Anchor the relative seed dates on the last day of a finished month.
history.TODAY = date(2026, 11, 30)


async def preview_only(db):
    from app.routers import earning_accounts as routes

    async def stored():
        return [tuple(row) for row in await db.execute_fetchall("SELECT * FROM earnings ORDER BY id")]

    before = await stored()
    accounts = (await routes.accounts(history.OWNER))["accounts"]
    body = routes.Selection(ids=[a["id"] for a in accounts], scope="history")
    preview = await routes.preview(body, history.OWNER)
    if (preview["before"]["accrued_usd"], preview["after"]["accrued_usd"]) != (4, 2):
        raise ValueError("Expected preview to propose reducing USD 4 to 2")
    if before != await stored() or await db.execute_fetchall("SELECT * FROM account_rules"):
        raise ValueError("Preview changed the stored readings or rules")


async def seed(case):
    from app import database

    name = case["name"]
    await database.init_db()
    db = await database._get_db()
    await history.seed(db, {"preview": "separate", "mixed": "linked"}.get(name, name))
    if name == "preview":
        await preview_only(db)
    if name == "mixed":
        # Add a second provider only after reconciling the two grass accounts.
        # December's large increase must stay out of the finished-month file.
        for day, amount in (("2026-11-29", 5), ("2026-11-30", 7), ("2026-12-01", 99)):
            await database.upsert_earnings("pool", amount, currency="XMR", date=day, fx_rate_usd=10)

    await db.executemany(
        """INSERT INTO payouts (platform, detected_at, amount, currency, method, confirmed)
           VALUES ('grass', ?, ?, 'USD', 'transfer', ?)""",
        [
            ("2026-11-30T12:34:56.789Z", 11, 1),
            ("2026-11-30T13:00:00Z", 77, 0),
            ("2026-12-01T00:00:00Z", 88, 1),
        ],
    )
    await db.commit()
    await db.execute("PRAGMA query_only = ON")


async def observe(name, today, paths):
    case = {
        "name": name,
        "today": today,
        "services": {
            "grass": {"category": "depin", "pool": False},
            "pool": {"category": "mining", "pool": True},
        },
        "fx": {"GBP": {}},
        "fail_audit": False,
        "requests": [{"path": path, "role": "owner"} for path in paths],
    }
    # Keep the original ASGI transport, user, audit, FX mock and close_shared.
    # Let the real SQLite connections and both mode=ro export cursors use disk.
    with patch.object(income, "memory_connections", return_value=nullcontext()), patch.object(income, "seed", seed):
        return await income.observe(case)


if __name__ == "__main__":
    work = Path(sys.argv[1]).resolve()
    history.isolate(work)
    os.environ.update(
        TMPDIR=str(work),
        CASHPILOT_ISOLATION="off",
        CASHPILOT_FLEET_PORT="off",
        CASHPILOT_IP_CHECKS="off",
        CASHPILOT_IP_REPUTATION_URL="",
        CASHPILOT_METRICS_ENABLED="0",
        DOCKER_HOST=f"unix://{work}/absent.sock",
    )
    sys.path.insert(0, str(Path.cwd()))
    with redirect_stdout(sys.stderr):
        result = asyncio.run(observe(sys.argv[2], sys.argv[3], sys.argv[4:]))
    json.dump(result, sys.stdout, allow_nan=False)
