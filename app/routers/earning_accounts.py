"""Owner-only source account reconciliation. Preview is a read transaction."""

from __future__ import annotations

import hashlib
import json
import secrets
from datetime import UTC, datetime, timedelta
from typing import Any, Literal

import aiosqlite
from fastapi import APIRouter, Depends, HTTPException
from itsdangerous import BadData, URLSafeTimedSerializer
from pydantic import BaseModel, ConfigDict, Field, StrictBool

from app import auth, database, deps
from app.earning_accounts import readings

router = APIRouter(prefix="/api/earnings/accounts")
_signature = URLSafeTimedSerializer(auth.SECRET_KEY, salt="earnings-account-preview-v1")
_MAX_AGE = 900


class Selection(BaseModel):
    model_config = ConfigDict(extra="forbid")
    ids: list[str] = Field(min_length=1, max_length=256)
    scope: Literal["future", "history"]


class Approval(Selection):
    approve: StrictBool
    token: str = Field(max_length=2048)


@router.get("")
async def accounts(owner: dict = Depends(deps._require_owner)) -> dict:
    async with aiosqlite.connect(database.DB_PATH) as db:
        db.row_factory = aiosqlite.Row
        rows = await db.execute_fetchall("""
            WITH recent AS (
              SELECT a.id, e.platform, e.source, NULLIF(e.account_id,'') AS account_id,
                     MIN(e.date) OVER (PARTITION BY a.id) AS first_date,
                     e.date AS last_date, e.balance, e.currency,
                     ROW_NUMBER() OVER (PARTITION BY a.id ORDER BY e.date DESC) AS pos
              FROM earnings e JOIN source_accounts a USING(platform,source,account_id)
            )
            SELECT r.id, r.platform, r.account_id, first_date, last_date, balance, currency,
                   CASE WHEN source='server' THEN 'Server'
                        ELSE 'Worker #' || COALESCE(CAST(w.id AS TEXT),substr(r.id,1,8)) END AS source,
                   (SELECT canonical FROM account_rules WHERE stream=r.id AND effective<=date('now')
                       ORDER BY effective DESC LIMIT 1) AS canonical_id,
                   p.canonical AS pending_canonical_id, p.effective AS pending_date
            FROM recent r LEFT JOIN workers w ON w.client_id=r.source
            LEFT JOIN account_rules p ON p.stream=r.id AND p.effective>date('now')
            WHERE pos=1 ORDER BY platform, source, r.id
        """)
        return {"accounts": [dict(row) for row in rows]}


def _empty() -> dict[str, Any]:
    return {"balances": {}, "accrued_usd": 0.0, "unpriced": [], "accrued_native": {}}


def _add(values: dict, row: Any, amount: float) -> None:
    currency = row["currency"]
    values[currency] = values.get(currency, 0.0) + amount


async def _figures(db: aiosqlite.Connection, params: dict, proposed: bool) -> tuple[dict, dict]:
    total = _empty()
    days: dict[str, dict] = {}
    for current in (False, True):
        sql = readings(balances=True, current=current, preview=proposed, platform=True)
        async with db.execute(sql, params) as cursor:
            async for row in cursor:
                figures = total if current else days.setdefault(row["date"], _empty())
                _add(figures["balances"], row, row["balance"])
    priced = database._EarnedSteps()
    native = database._EarnedSteps(priced_only=False)
    query = readings(preview=proposed, platform=True) + " ORDER BY date, platform, series"
    async with db.execute(query, params) as cursor:
        async for row in cursor:
            day = days[row["date"]]
            step = priced.feed(row)
            raw = native.feed(row)
            for target in (day, total):
                if raw is not None:
                    _add(target["accrued_native"], row, raw.amount)
                if step is not None and step.rate is not None:
                    target["accrued_usd"] += step.rate * step.amount
                if (
                    database._is_a_pricing_gap(row["currency"])
                    and database._usd_rate(row["currency"], row["fx_rate_usd"]) is None
                ):
                    target["unpriced"] = [row["platform"]]
    return total, days


async def _state(db: aiosqlite.Connection, body: Selection, owner: dict) -> tuple[dict, str]:
    ids = sorted(set(body.ids))
    if len(ids) != len(body.ids):
        raise HTTPException(422)
    marks = ",".join("?" for _ in ids)
    rows = await db.execute_fetchall(
        f"""SELECT a.platform FROM source_accounts a WHERE id IN ({marks})
            AND EXISTS(SELECT 1 FROM earnings e WHERE e.platform=a.platform
            AND e.source=a.source AND e.account_id=a.account_id)""",
        ids,
    )
    if len(rows) != len(ids) or len({row[0] for row in rows}) != 1:
        raise HTTPException(422)
    platform = rows[0][0]
    today = datetime.now(UTC).date()
    effective = (today + timedelta(days=1)).isoformat() if body.scope == "future" else "0001-01-01"
    params = dict(platform=platform, ids=json.dumps(ids), effective=effective)
    digest = hashlib.sha256(json.dumps([owner.get("uid"), params, today.isoformat()]).encode())
    # Include non-winning readings too: a stale approval must not silently
    # group a stream that changed while hidden behind another sampler.
    for sql in (
        "SELECT id,date,balance,currency,fx_rate_usd,earned,source,account_id FROM earnings WHERE platform=? ORDER BY id",
        """SELECT a.id, a.retired, r.effective, r.canonical FROM source_accounts a
           LEFT JOIN account_rules r ON r.stream=a.id WHERE a.platform=? ORDER BY a.id,r.effective""",
    ):
        async with db.execute(sql, (platform,)) as cursor:
            async for row in cursor:
                digest.update(json.dumps(tuple(row)).encode())
    return params, digest.hexdigest()


@router.post("/preview")
async def preview(body: Selection, owner: dict = Depends(deps._require_owner)) -> dict:
    async with aiosqlite.connect(database.DB_PATH) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN")
        params, digest = await _state(db, body, owner)
        group = secrets.token_hex(16)
        params["canonical"] = group
        before, old = await _figures(db, params, False)
        after, new = await _figures(db, params, True)
        changes = [dict(date=day, before=old[day], after=new[day]) for day in sorted(old) if old[day] != new[day]]
        effective = min(old) if body.scope == "history" else params["effective"]
        return dict(
            token=_signature.dumps([digest, group]),
            effective_date=effective,
            before=before,
            after=after,
            changes=changes,
        )


@router.post("/apply")
async def apply(body: Approval, owner: dict = Depends(deps._require_owner)) -> dict:
    if not body.approve:
        raise HTTPException(422)
    try:
        expected, group = _signature.loads(body.token, max_age=_MAX_AGE)
    except BadData:
        raise HTTPException(409) from None
    async with aiosqlite.connect(database.DB_PATH, timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            params, digest = await _state(db, body, owner)
        except HTTPException as exc:
            raise HTTPException(409) from exc
        if not secrets.compare_digest(expected, digest):
            raise HTTPException(409)
        effective = params["effective"]
        # A history decision replaces all past and scheduled rules for these
        # streams. A future decision only replaces their scheduled rules.
        await db.executemany(
            "DELETE FROM account_rules WHERE stream=? AND effective>=?", [(key, effective) for key in body.ids]
        )
        await db.executemany(
            "INSERT INTO account_rules(stream,effective,canonical) VALUES(?,?,?)",
            [(key, effective, group) for key in body.ids],
        )
        await db.commit()
    return {"ok": True}
