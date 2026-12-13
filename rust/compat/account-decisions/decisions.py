"""Drive the pinned Python owner dependency and account handlers on a private copy."""

import asyncio
import json
import shutil
import sqlite3
import sys
from datetime import UTC, datetime
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "account-history"))
import reference as history


async def snapshot(db, *, boundary=False):
    from app.routers import earning_accounts as routes

    report = await history.snapshot(db)
    # SQLite still uses today's UTC date for current holdings. On tomorrow's
    # synthetic closes compare the dated figures and exports only.
    if boundary:
        return {key: report[key] for key in ("days", "steps", "accrued_usd")}

    result = {key: report[key] for key in ("total", "days", "steps", "accrued_usd", "latest", "dashboard_usd")}
    groups = {}

    def group(key):
        return None if key is None else groups.setdefault(key, len(groups))

    result["accounts"] = []
    for row in (await routes.accounts(history.OWNER))["accounts"]:
        del row["id"]
        for key in ("canonical_id", "pending_canonical_id"):
            row[key] = group(row[key])
        result["accounts"].append(row)
    return result


async def rejected(operation):
    from fastapi import HTTPException

    try:
        await operation
    except HTTPException as exc:
        return exc.status_code
    raise RuntimeError("Unexpected acceptance")


def denied_roles():
    from fastapi import HTTPException

    from app import auth, deps

    outcomes = []
    for principal in (None, {"r": "reader"}, {"r": "fleet"}):
        with patch.object(auth, "get_current_user", return_value=principal):
            try:
                deps._require_owner(None)
            except HTTPException as exc:
                outcomes.append(exc.status_code)
            else:
                raise RuntimeError("Unexpected owner access")
    return outcomes


async def decide(db, case):
    from app import database
    from app.routers import earning_accounts as routes

    async def version():
        return (await db.execute_fetchall("PRAGMA data_version"))[0][0]

    before = await version()
    owner = history.OWNER
    result = {"initial": await snapshot(db)}
    rows = (await routes.accounts(owner))["accounts"]
    ids = [r["id"] for r in rows if case != "split" or r["source"] == "Server"]
    scope = "future" if case in ("future", "split") else "history"
    selection = routes.Selection(ids=ids, scope=scope)
    proposal = await routes.preview(selection, owner)
    approval = routes.Approval(**selection.model_dump(), token=proposal.pop("token"), approve=True)
    proposal["effective_date"] = history.day(proposal["effective_date"])
    for change in proposal["changes"]:
        change["date"] = history.day(change["date"])
    result["preview"] = proposal
    result["previewed"] = await snapshot(db)

    if case == "history":
        result["roles"] = denied_roles()
        duplicate = routes.Selection(ids=[ids[0], ids[0]], scope=scope)
        result["duplicate"] = await rejected(routes.preview(duplicate, owner))
        result["refusals"] = []
        for change, caller in (
            ({"scope": "future"}, owner),
            ({}, {"uid": 8}),
            ({"ids": ids[:1]}, owner),
            ({"approve": False}, owner),
        ):
            result["refusals"].append(await rejected(routes.apply(approval.model_copy(update=change), caller)))
        result["refused"] = await snapshot(db)

    if await version() != before:
        raise RuntimeError("Listing, preview or refusal committed a write")
    if case == "stale":
        await database.upsert_earnings(history.PLATFORM, 99, source="third")
        before = await version()
        result["stale"] = await rejected(routes.apply(approval, owner))
    elif case == "rollback":
        try:
            await routes.apply(approval, owner)
        except sqlite3.IntegrityError as exc:
            if exc.sqlite_errorname != "SQLITE_CONSTRAINT_TRIGGER":
                raise
            result["rollback"] = True
        else:
            raise RuntimeError("Expected second rule insertion to fail")
    else:
        approval.ids.reverse()
        result["approved"] = (await routes.apply(approval, owner))["ok"]
        before = await version()
        result["confirmed"] = await snapshot(db)
        result["reuse"] = await rejected(routes.apply(approval, owner))
    result["final"] = await snapshot(db)
    if await version() != before:
        raise RuntimeError("Rejected confirmation committed a write")
    return result


async def replay(case, today):
    from app import database

    try:
        db = await database._get_db()
        output = {}
        if case == "split":
            output["link"] = await decide(db, "history")
        output["decision"] = await decide(db, case)
        if case in ("future", "split"):
            for source in history.ACCOUNTS:
                await history.insert(1, 13, source)
            output["boundary"] = await snapshot(db, boundary=True)
        if (datetime.now(UTC).date() - history.EPOCH).days != today:
            raise RuntimeError("Fixture crossed UTC midnight, rerun the comparison")
        return output
    finally:
        await database.close_shared()


if __name__ == "__main__":
    work, seed, case, today = sys.argv[1:]
    history.isolate(Path(work))
    shutil.copyfile(seed, Path(work) / "cashpilot.db")
    sys.path.insert(0, str(Path.cwd()))
    json.dump(asyncio.run(replay(case, int(today))), sys.stdout, allow_nan=False)
