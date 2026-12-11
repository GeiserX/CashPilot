"""Daily rewards API: the Claim button, the claim log (docs/daily-rewards.md).

``GET /api/claims`` (reader and up) lists the services this install uses that
pay a recurring reward the user must act for, with whether a claim is due now.
``POST /api/claims/{slug}/claim`` claims it: for most providers that means
opening the provider's own page (writer and up), because their terms forbid
or do not clearly allow anything else. Where the terms allow it and CashPilotClub
has an adapter (app/claim_adapters.py), the owner can let CashPilotClub claim
with the saved login; that uses the owner's credentials, so it is owner-only.
``POST /api/claims/{slug}/mark`` records "I claimed it" or "Not today".

The engine is app/claims.py. No module may import main
(tests/test_login_rate_limit.py), so main hands in what this needs.
"""

from __future__ import annotations

import asyncio
import logging
from collections.abc import Awaitable, Callable
from datetime import UTC, date, datetime, timedelta
from typing import Any

from fastapi import APIRouter, HTTPException, Request
from pydantic import BaseModel

from app import auth, catalog, claim_adapters, claims, database, deps, i18n, obligations
from app.collectors import has_credentials
from app.i18n import t

router = APIRouter()
logger = logging.getLogger(__name__)

#: Set by app.main: every slug this install uses (main._services_in_use).
in_use: Callable[[], Awaitable[set[str]]] | None = None
#: Set by app.main: "now" in the owner's timezone, for the Money waiting reminders.
local_now: Callable[[], Awaitable[datetime]] | None = None

#: One request to a provider at a time, across the buttons and the job.
claim_lock = asyncio.Lock()
#: A "Check now" within this long of the last status read returns that read.
CHECK_COOLDOWN = timedelta(minutes=5)
#: Outcomes of a call that failed; each holds off the next call (``held``).
FAILED = frozenset({"captcha", "rate_limited", "auth", "error"})
MARKS = ("claimed", "skipped")


class MarkBody(BaseModel):
    result: str


def _now() -> datetime:
    return datetime.now(UTC)


def _uid(user: dict[str, Any]) -> int | None:
    return user.get("uid") if isinstance(user.get("uid"), int) else None


async def _in_use() -> set[str]:
    if in_use is None:
        raise HTTPException(status_code=503, detail=t("api.could_not_check"))
    return await in_use()


async def items(locale: str | None = None) -> list[claims.Item]:
    """Every row of the panel, in catalog order."""
    used = await _in_use()
    config = await database.get_config()
    states = await database.get_claim_state()
    now = _now()
    # A row from a clock that ran ahead is left out, not the history before it.
    marks = await database.get_claim_marks(before=(now + claims.CLOCK_SKEW).isoformat())
    out = []
    for svc in catalog.get_services():
        slug = svc.get("slug")
        if slug not in used or svc.get("status") in ("dead", "dropped", "broken") or claims.reward_of(svc) is None:
            continue
        mark = marks.get(slug) or {}
        item = claims.evaluate(
            catalog.localized_service(svc, locale),
            now=now,
            state=states.get(slug),
            last_satisfied=claims.parse_time(mark.get("last_satisfied")),
            last_entry=mark.get("last"),
            last_opened=claims.parse_time(mark.get("last_opened")),
            has_adapter=claim_adapters.has_adapter(slug),
            has_credentials=has_credentials(slug, config),
        )
        if item is not None:
            out.append(item)
    return out


async def _item(slug: str) -> claims.Item:
    for item in await items(i18n.current()):
        if item.slug == slug:
            return item
    raise HTTPException(status_code=404, detail=t("claims.api.no_reward"))


@router.get("/api/claims")
async def api_claims(request: Request) -> dict[str, Any]:
    deps._require_reader(request)
    try:
        rows = await items(i18n.current())
    except HTTPException:
        raise
    except Exception as exc:  # noqa: BLE001 - "could not check" is never an all-clear
        logger.warning("Daily rewards: could not evaluate: %s", type(exc).__name__)
        raise HTTPException(status_code=503, detail=t("api.could_not_check"))
    return {"evaluated_at": _now().isoformat(), "items": [row.as_dict() for row in rows]}


@router.get("/api/claims/{slug}/log")
async def api_claim_log(slug: str, request: Request, limit: int = 50) -> dict[str, Any]:
    deps._require_reader(request)
    svc = catalog.get_service(slug)
    if not svc or claims.reward_of(svc) is None:
        raise HTTPException(status_code=404, detail=t("claims.api.no_reward"))
    return {"slug": slug, "entries": await database.get_claim_log(slug, limit)}


async def close_claim_reminders(slug: str, uid: int | None) -> None:
    """A recorded claim closes the service's open "claim" reminder in Money waiting.

    Mysterium has both: the reminder warns before the monthly window closes,
    and the Claim button acts. Once the reward is claimed the reminder must
    not keep pushing "7 days left".
    """
    svc = catalog.get_service(slug) or {}
    rules = [r for r in svc.get("obligations") or [] if r.get("action") == "claim" and "since" not in r["when"]]
    if not rules:
        return
    # The claim window is in UTC (app/claims.py), so the reminder it closes is
    # picked by the UTC date too: a claim on the 1st in UTC is the new month's.
    today: date = _now().date()
    state = await database.get_obligation_state()
    for rule in rules:
        open_now = obligations.open_occurrences(rule, today)
        started = [occurrence for occurrence, _ in open_now if occurrence <= today]
        if not started:
            continue
        still_open = {occurrence.isoformat() for occurrence, _ in open_now}
        kept = obligations.done_occurrences(state.get((slug, rule["id"]))) & still_open
        kept.add(max(started).isoformat())
        await database.set_obligation_action(
            slug, rule["id"], updated_by=uid, done_for=",".join(sorted(kept)), done_at=today.isoformat()
        )


async def record(
    slug: str,
    result: str,
    *,
    trigger: str,
    uid: int | None = None,
    amount: float | None = None,
    currency: str | None = None,
    detail: str = "",
) -> None:
    """Write one claim_log row; a claim also closes the matching reminder."""
    await database.add_claim_log(
        slug,
        at=_now().isoformat(),
        trigger=trigger,
        result=result,
        amount=amount,
        currency=currency,
        detail=claims.scrub(detail),
        actor=uid,
    )
    if result == "claimed":
        try:
            await close_claim_reminders(slug, uid)
        except Exception as exc:  # noqa: BLE001 - the claim itself is recorded
            logger.warning("Daily rewards: could not close the %s reminder: %s", slug, type(exc).__name__)


async def store_status(slug: str, outcome: claim_adapters.Outcome) -> None:
    """Keep what a status read or a claim learned about whether a reward waits."""
    if outcome.result == "due":
        await database.set_claim_state(
            slug,
            status_due=1,
            status_amount=outcome.amount,
            status_currency=outcome.currency,
            status_at=_now().isoformat(),
        )
    elif outcome.result in ("not_due", "claimed"):
        await database.set_claim_state(
            slug, status_due=0, status_amount=None, status_currency=None, status_at=_now().isoformat()
        )


async def run_adapter(slug: str, action: str) -> claim_adapters.Outcome:
    """Call the adapter's ``status`` or ``claim`` with the stored login, one at a time."""
    adapter = claim_adapters.build(slug, await database.get_config())
    if adapter is None:
        raise HTTPException(status_code=409, detail=t("claims.api.not_offered"))
    try:
        outcome = await getattr(adapter, action)()
    finally:
        await adapter.close()
    await store_status(slug, outcome)
    if outcome.result in FAILED:
        # Hold off after a failed call, longer when the provider says so, so
        # repeated clicks never hammer a provider or retry a refused login.
        wait = max(CHECK_COOLDOWN, min(timedelta(seconds=outcome.retry_after or 0), claims.BACKOFF_MAX))
        await database.set_claim_state(slug, hold_until=(_now() + wait).isoformat())
    return outcome


def held(state: dict[str, Any]) -> bool:
    """Whether a failed call still holds off the next one."""
    until = claims.parse_time(state.get("hold_until"))
    return until is not None and _now() < until


def _paused(state: dict[str, Any]) -> bool:
    return bool(state.get("auto_enabled") and state.get("paused"))


async def _window_satisfied(slug: str) -> bool:
    """Whether a claim or a skip already closed the current window, read from the log now."""
    reward = claims.reward_of(catalog.get_service(slug) or {})
    if reward is None:
        return False
    now = _now()
    marks = await database.get_claim_marks(before=(now + claims.CLOCK_SKEW).isoformat())
    return claims.satisfied(reward, now, claims.parse_time((marks.get(slug) or {}).get("last_satisfied")))


async def _locked_state(slug: str, *, window: bool) -> dict[str, Any]:
    """Read the state again inside ``claim_lock``, just before a provider call.

    The checks before the lock awaited the database, and the job (or another
    tab) may have taken the lock meanwhile: claimed, been told to wait, or
    paused on a captcha. Raises the same 409 the checks before the lock give.
    """
    state = (await database.get_claim_state()).get(slug) or {}
    if _paused(state):
        raise HTTPException(status_code=409, detail=t("claims.api.paused"))
    if held(state):
        raise HTTPException(status_code=409, detail=t("claims.api.wait"))
    if window and await _window_satisfied(slug):
        raise HTTPException(status_code=409, detail=t("claims.api.not_due"))
    return state


async def pause_on(slug: str, outcome: claim_adapters.Outcome) -> None:
    """A captcha or a refused login stops auto-claim until the owner presses Resume."""
    if outcome.result in ("captcha", "auth"):
        state = (await database.get_claim_state()).get(slug) or {}
        if state.get("auto_enabled"):
            await database.set_claim_state(slug, paused=outcome.result, next_attempt_at=None)


@router.post("/api/claims/{slug}/claim")
async def api_claim(slug: str, request: Request) -> dict[str, Any]:
    user = deps._require_writer(request)
    item = await _item(slug)
    uid = _uid(user)
    if item.manual == "open":
        # The provider's own page, in the user's own browser: the only route a
        # provider whose terms forbid other access methods has set up.
        await record(slug, "opened", trigger="manual", uid=uid)
        return {"slug": slug, "manual": "open", "url": item.url, "claim": item.claim, "how": item.how}
    if not auth.require_role(user, "owner"):
        # It signs in with the owner's saved login and moves the owner's money.
        raise HTTPException(status_code=403, detail=t("claims.api.owner_only"))
    if item.auto.get("paused"):
        raise HTTPException(status_code=409, detail=t("claims.api.paused"))
    if item.due is False:
        raise HTTPException(status_code=409, detail=t("claims.api.not_due"))
    if held((await database.get_claim_state()).get(slug) or {}):
        raise HTTPException(status_code=409, detail=t("claims.api.wait"))
    if claim_lock.locked():
        raise HTTPException(status_code=409, detail=t("claims.api.busy"))
    async with claim_lock:
        await _locked_state(slug, window=True)
        outcome = await run_adapter(slug, "claim")
        result = "not_due" if outcome.result == "due" else outcome.result
        # Written before the lock goes, so the job, next in line, finds the
        # claim in the log and the pause in the state.
        await record(
            slug,
            result,
            trigger="manual",
            uid=uid,
            amount=outcome.amount if result == "claimed" else None,
            currency=outcome.currency if result == "claimed" else None,
            detail=outcome.detail,
        )
        await pause_on(slug, outcome)
    await database.add_audit_event("reward_claim", slug, result, actor=user)
    return {
        "slug": slug,
        "manual": "call",
        "result": result,
        "amount": outcome.amount if result == "claimed" else None,
        "currency": outcome.currency if result == "claimed" else None,
        "url": item.url,
    }


@router.post("/api/claims/{slug}/mark")
async def api_claim_mark(slug: str, body: MarkBody, request: Request) -> dict[str, Any]:
    user = deps._require_writer(request)
    if body.result not in MARKS:
        raise HTTPException(status_code=400, detail=t("claims.api.bad_mark"))
    if (await _item(slug)).manual == "call":
        # CashPilotClub claims this one with the owner's login and asks the
        # provider itself; a mark would close the owner's window unpaid.
        raise HTTPException(status_code=409, detail=t("claims.api.not_offered"))
    await record(slug, body.result, trigger="user", uid=_uid(user))
    await database.add_audit_event(f"reward_{body.result}", slug, "ok", actor=user)
    return {"slug": slug, "result": body.result}


@router.post("/api/claims/{slug}/check")
async def api_claim_check(slug: str, request: Request) -> dict[str, Any]:
    """Ask the provider now whether a reward waits. Owner only: it uses the owner's login."""
    deps._require_owner(request)
    item = await _item(slug)
    if item.manual != "call":
        raise HTTPException(status_code=409, detail=t("claims.api.not_offered"))
    if item.auto.get("paused"):
        raise HTTPException(status_code=409, detail=t("claims.api.paused"))
    state = (await database.get_claim_state()).get(slug) or {}
    last = claims.trusted(claims.parse_time(state.get("status_at")), _now())
    if not held(state) and (last is None or _now() - last >= CHECK_COOLDOWN):
        if claim_lock.locked():
            raise HTTPException(status_code=409, detail=t("claims.api.busy"))
        async with claim_lock:
            state = await _locked_state(slug, window=False)
            last = claims.trusted(claims.parse_time(state.get("status_at")), _now())
            # The job may have read the status while this waited: that read stands.
            if last is None or _now() - last >= CHECK_COOLDOWN:
                outcome = await run_adapter(slug, "status")
                if outcome.result not in ("due", "not_due"):
                    await record(slug, outcome.result, trigger="manual", detail=outcome.detail)
                    await pause_on(slug, outcome)
    return (await _item(slug)).as_dict()
