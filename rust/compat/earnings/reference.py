"""Run one fixture with a pinned app in a fresh interpreter and temporary data directory."""

import asyncio
import json
import os
import sys
from datetime import UTC, date, datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory

PLATFORM = "grass"
OWNER = {"uid": 7}
TODAY = datetime.now(UTC).date()


def offset(day):
    return (date.fromisoformat(day) - TODAY).days


async def insert(rows):
    from app import database

    for row in rows:
        fields = dict(row, platform=PLATFORM)
        fields["date"] = (TODAY + timedelta(days=fields.pop("day"))).isoformat()
        if fields["source"] == "server":
            await database.upsert_earnings(**fields)
        else:
            if fields.get("earned") is not None:
                raise ValueError("The import API has no counter field")
            if await database.upsert_earnings_many([fields]) != 1:
                raise RuntimeError("Import failed")


async def snapshot(unit, mapping):
    from app import database, payouts

    db = await database._get_db()
    account = "NULLIF(account_id,'')" if mapping else "NULL"
    rows = await db.execute_fetchall(
        f"""SELECT source, {account} AS account, date, balance, currency, earned, fx_rate_usd
            FROM earnings ORDER BY source, account, date"""
    )
    raw = [[r[0], r[1], offset(r[2]), *tuple(r)[3:]] for r in rows]
    dashboard = await database.get_earnings_dashboard_summary()
    measured = set()
    earned = await database.get_earned_by_platform(measured=measured)
    history = await database.get_balance_history(PLATFORM)

    def balances(items):
        return sorted([offset(r["date"]), r["currency"], r["balance"]] for r in items)

    if balances(history) != balances(await database.get_earnings_history("all")):
        raise RuntimeError("Python earnings and projection histories disagree within the fixture window")
    services = await database.get_earnings_per_service()
    return {
        "raw": raw,
        "latest": await database.get_latest_balance(PLATFORM),
        "latest_usd": await database.get_latest_balance(PLATFORM, "USD"),
        "dashboard_usd": dashboard["total"],
        "today_usd": dashboard["today"],
        "chart_usd": [d["amount"] for d in await database.get_daily_earnings(5)],
        "accrued_usd": earned[PLATFORM] if PLATFORM in measured else None,
        "history": balances(history),
        "services": sorted(
            [r["currency"], r["balance"], r["prev_balance"], r.get("largest_balance", r["balance"])] for r in services
        ),
        "daily_rate": payouts.daily_rate([r for r in history if r["currency"] == unit]),
        "steps": [
            [offset(s.date), offset(s.since), s.currency, s.amount, s.rate] async for s in database.iter_earned_steps()
        ],
    }


async def review(scope, unit, output):
    from fastapi import HTTPException

    from app.routers import earning_accounts as routes

    async def reject(approval, owner, status):
        try:
            await routes.apply(approval, owner)
        except HTTPException as exc:
            if exc.status_code != status:
                raise
        else:
            raise RuntimeError(f"Expected HTTP {status} from apply")

    ids = [r["id"] for r in (await routes.accounts(OWNER))["accounts"]]
    body = routes.Selection(ids=ids, scope=scope)
    proposal = await routes.preview(body, OWNER)
    output["review"] = {
        "effective": offset(proposal["effective_date"]),
        "before": proposal["before"],
        "after": proposal["after"],
        "changes": [
            {"day": offset(c["date"]), "before": c["before"], "after": c["after"]} for c in proposal["changes"]
        ],
    }
    output["previewed"] = await snapshot(unit, True)
    approval = routes.Approval(**body.model_dump(), token=proposal["token"], approve=True)
    await reject(approval.model_copy(update={"approve": False}), OWNER, 422)
    await reject(approval, {"uid": 8}, 409)
    accounts = (await routes.accounts(OWNER))["accounts"]
    if any(r["canonical_id"] or r["pending_canonical_id"] for r in accounts):
        raise RuntimeError("Unexpected account rule before consent")
    output["refused"] = await snapshot(unit, True)
    await routes.apply(approval, OWNER)
    await reject(approval, OWNER, 409)
    key = "canonical_id" if scope == "history" else "pending_canonical_id"
    groups = {r[key] for r in (await routes.accounts(OWNER))["accounts"]}
    if len(groups) != 1 or None in groups:
        raise RuntimeError("Expected a single approved account group")
    output["approved"] = await snapshot(unit, True)


async def observe(case, mapping):
    from app import database

    try:
        await database.init_db()
        await insert(case["rows"])
        unit = case["unit"]
        output = {"initial": await snapshot(unit, mapping)}
        if case["scope"]:
            await review(case["scope"], unit, output)
        if case["late"]:
            await insert(case["late"])
            output["imported"] = await snapshot(unit, mapping)
        if datetime.now(UTC).date() != TODAY:
            raise RuntimeError("UTC date changed during the fixture, rerun the comparison")
        return output
    finally:
        await database.close_shared()


def isolate(work):
    path = work / "cashpilot.db"
    allowed = {str(path), path.as_uri() + "?mode=ro"}

    def offline(event, args):
        if event == "sqlite3.connect" and str(args[0]) not in allowed:
            raise PermissionError("Expected the temporary earnings database")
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
    os.environ.update(CASHPILOT_DATA_DIR=str(work), CASHPILOT_FLEET_DIR=str(work / "fleet"), HOME=str(work))


if __name__ == "__main__":
    os.environ.clear()
    with TemporaryDirectory() as directory:
        isolate(Path(directory).resolve())
        sys.path.insert(0, str(Path.cwd()))
        json.dump(asyncio.run(observe(json.load(sys.stdin), sys.argv[1] == "mapping")), sys.stdout, allow_nan=False)
