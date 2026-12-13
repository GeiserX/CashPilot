"""Create one temporary v22 database and run the pinned account and earnings queries."""

import asyncio
import json
import os
import sys
from datetime import UTC, date, datetime, timedelta
from pathlib import Path
from unittest.mock import patch

PLATFORM = "grass"
OWNER = {"uid": 7}
ACCOUNTS = {"server": "00000000-0000-4000-8000-000000000001", "desktop": "00000000-0000-4000-8000-000000000002"}
TODAY = datetime.now(UTC).date()
EPOCH = date(1970, 1, 1)


def day(iso):
    return (date.fromisoformat(iso) - EPOCH).days


def iso(offset):
    return (TODAY + timedelta(days=offset)).isoformat()


async def insert(offset, balance, source, *, legacy=False, **fields):
    from app import database

    row = dict(platform=PLATFORM, date=iso(offset), balance=balance, source=source, **fields)
    if not legacy:
        row["account_id"] = ACCOUNTS[source]
    if source == "server":
        await database.upsert_earnings(**row)
    elif await database.upsert_earnings_many([row]) != 1:
        raise RuntimeError("Expected one imported reading")


class Yesterday(datetime):
    @classmethod
    def now(cls, tz=None):
        return datetime.now(tz) - timedelta(days=1)


async def approve(db, scope, *, split=False, rollover=False):
    from app.routers import earning_accounts as routes

    async def history():
        return [tuple(r) for r in await db.execute_fetchall("SELECT * FROM earnings ORDER BY id")]

    before = await history()
    accounts = (await routes.accounts(OWNER))["accounts"]
    ids = [a["id"] for a in accounts if not split or a["source"] == "Server"]
    body = routes.Selection(ids=ids, scope=scope)
    # Schedule yesterday's future change through the actual approval path.
    # Leave the report clock and SQLite's date('now') at today's UTC date.
    with patch.object(routes, "datetime", Yesterday if rollover else datetime):
        preview = await routes.preview(body, OWNER)
        if scope == "future" and preview["effective_date"] != iso(0 if rollover else 1):
            raise RuntimeError("Unexpected rule boundary")
        await routes.apply(routes.Approval(**body.model_dump(), token=preview["token"], approve=True), OWNER)
    if await history() != before:
        raise RuntimeError("Approval rewrote the raw earnings history")


async def seed(db, case):
    from app import database

    if case == "legacy-tie":
        # Pick the later import even when the source names sort in reverse.
        for source, start in (("z-client", 10), ("a-client", 20)):
            for offset in (-2, -1, 0):
                await insert(offset, start + offset + 2, source, legacy=True)
        return
    if case == "counter-gap":
        await insert(-2, 10, "server", earned=10)
        await insert(-1, 11, "desktop")
        await insert(0, 1, "server", earned=12)
        await approve(db, "history")
        return
    if case == "quote-gap":
        for source in ACCOUNTS:
            await insert(-4, 1, source)
            for offset, rate in enumerate((10, None, 12, 13), -3):
                await insert(offset, offset + 5, source, currency="XMR", fx_rate_usd=rate)
        await approve(db, "history")
        return

    rollover = case in {"join-today", "split-today"}
    legacy = case.startswith("legacy")
    for source in ACCOUNTS:
        for offset, balance in enumerate((10, 11, 12), -3 if rollover else -2):
            await insert(offset, balance, source, legacy=legacy)
    if legacy:
        await database.init_db()
    if case in {"linked", "legacy-linked", "split-today", "backfill"}:
        await approve(db, "history")
    if case == "pending" or rollover:
        await approve(db, "future", split=case == "split-today", rollover=rollover)
    if rollover:
        for source in ACCOUNTS:
            await insert(0, 13, source)
    if case == "backfill":
        for source in ACCOUNTS:
            await insert(-3, 9, source)
            await insert(-3, 9, source)
    if case == "retired":
        # Exercise the stored state without configuring a collector.
        await db.execute("UPDATE source_accounts SET retired=1 WHERE source='server'")
        await db.commit()


async def snapshot(db):
    from app import database
    from app.routers import earning_accounts as routes

    rows = await db.execute_fetchall("""
        SELECT source, NULLIF(account_id,''), date, balance, currency, earned, fx_rate_usd
        FROM earnings ORDER BY source, account_id, date
    """)
    groups = []
    for offset in (-1, 0, 1):
        members = await db.execute_fetchall(
            """SELECT (SELECT canonical FROM account_rules WHERE stream=a.id AND effective<=?
                       ORDER BY effective DESC LIMIT 1)
               FROM source_accounts a ORDER BY source, account_id""",
            (iso(offset),),
        )
        ids = [r[0] for r in members]
        groups.append([ids.index(key) if key is not None else None for key in ids])

    total, days = await routes._figures(db, {"platform": PLATFORM}, False)
    history = await database.get_earnings_history("all")
    balances = sorted([r["date"], r["currency"], r["balance"]] for r in history)
    if balances != sorted([d, unit, amount] for d, f in days.items() for unit, amount in f["balances"].items()):
        raise RuntimeError("Python account figures disagree with the earnings history")
    dashboard = await database.get_earnings_dashboard_summary()
    measured = set()
    earned = await database.get_earned_by_platform(measured=measured)
    return {
        "raw": [[r[0], r[1], day(r[2]), *tuple(r)[3:]] for r in rows],
        "groups": groups,
        "total": total,
        "days": sorted([day(d), values] for d, values in days.items()),
        "latest": await database.get_latest_balance(PLATFORM),
        "dashboard_usd": dashboard["total"],
        "accrued_usd": earned[PLATFORM] if PLATFORM in measured else None,
        "steps": [
            [day(s.date), day(s.since), s.currency, s.amount, s.rate] async for s in database.iter_earned_steps()
        ],
    }


async def observe(case):
    from app import database

    try:
        await database.init_db()
        db = await database._get_db()
        await seed(db, case)
        result = await snapshot(db)
        if datetime.now(UTC).date() != TODAY:
            raise RuntimeError("UTC date changed during the fixture, rerun the comparison")
        return {"today": (TODAY - EPOCH).days, "report": result}
    finally:
        await database.close_shared()


def isolate(work):
    work.mkdir(mode=0o700)
    path = work / "cashpilot.db"
    allowed = {str(path), path.as_uri() + "?mode=ro"}

    def offline(event, args):
        if event == "sqlite3.connect" and str(args[0]) not in allowed:
            raise PermissionError("Only the synthetic account database may be opened")
        if event in {
            "socket.connect",
            "socket.bind",
            "socket.getaddrinfo",
            "socket.gethostbyname",
            "socket.gethostbyaddr",
            "socket.sendto",
            "socket.sendmsg",
            "subprocess.Popen",
            "os.system",
        }:
            raise PermissionError(event)

    sys.addaudithook(offline)
    os.environ.clear()
    os.environ.update(HOME=str(work), CASHPILOT_DATA_DIR=str(work), CASHPILOT_FLEET_DIR=str(work / "fleet"))


if __name__ == "__main__":
    isolate(Path(sys.argv[1]).resolve())
    sys.path.insert(0, str(Path.cwd()))
    json.dump(asyncio.run(observe(sys.argv[2])), sys.stdout, allow_nan=False)
