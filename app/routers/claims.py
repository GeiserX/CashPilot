"""Daily rewards API: the Claim button, the claim log (docs/daily-rewards.md).

``GET /api/claims`` (reader and up) lists the services this install uses that
pay a recurring reward the user must act for, with whether a claim is due now.
``POST /api/claims/{slug}/claim`` claims it: for most providers that means
opening the provider's own page (writer and up), because their terms forbid
or do not clearly allow anything else. Where the terms allow it and CashPilotClub
has an adapter (app/claim_adapters.py), the owner can let CashPilotClub claim
with the saved login; that uses the owner's credentials, so it is owner-only.
``POST /api/claims/{slug}/mark`` records "I claimed it" or "Not today".

Auto-claim is off by default and owner only: ``PUT /api/claims/{slug}/auto``
switches it, ``POST /api/claims/{slug}/resume`` lifts a pause, and
``claims_tick`` (run by app.main every 30 minutes) does the claiming.

The engine is app/claims.py. No module may import main
(tests/test_login_rate_limit.py), so main hands in what this needs.
"""

from __future__ import annotations

import asyncio
import contextlib
import logging
import random
from collections.abc import Awaitable, Callable
from datetime import UTC, date, datetime, timedelta
from typing import Any

from fastapi import APIRouter, HTTPException, Request
from pydantic import BaseModel, StrictBool

from app import auth, catalog, claim_adapters, claims, database, deps, i18n, obligations
from app.collectors import has_credentials, login_fingerprint
from app.i18n import t

router = APIRouter()
logger = logging.getLogger(__name__)

#: Set by app.main: every slug this install uses (main._eligibility snapshot, or a set[str] in tests).
in_use: Callable[[], Awaitable[Any]] | None = None
#: Set by app.main: "now" in the owner's timezone, for the Money waiting reminders.
local_now: Callable[[], Awaitable[datetime]] | None = None

#: Set by app.main: main._push_alert(kind, subject, title, message, alert_id).
#: None (as in a test that does not set it) records the alert and pushes nothing.
push: Callable[..., Awaitable[bool]] | None = None

#: One request to a provider at a time, across the buttons and the job.
claim_lock = asyncio.Lock()
#: The job's jitter source, seeded by the system. A test passes its own.
_rng: random.Random = random.SystemRandom()
#: A "Check now" within this long of the last status read returns that read.
CHECK_COOLDOWN = timedelta(minutes=5)
#: Outcomes of a call that failed; each holds off the next call (``held``).
FAILED = frozenset({"captcha", "rate_limited", "auth", "error"})
MARKS = ("claimed", "skipped")
#: Why auto-claim is not offered (claims.auto_offer), each with its own text.
OFFER_REASONS = ("forbidden", "unknown", "no_adapter", "no_credentials")


class MarkBody(BaseModel):
    result: str


class AutoBody(BaseModel):
    enabled: StrictBool


def _now() -> datetime:
    return datetime.now(UTC)


def _uid(user: dict[str, Any]) -> int | None:
    return user.get("uid") if isinstance(user.get("uid"), int) else None


async def _in_use() -> Any:
    if in_use is None:
        raise HTTPException(status_code=503, detail=t("api.could_not_check"))
    return await in_use()


async def items(locale: str | None = None, *, eligibility: Any = None) -> list[claims.Item]:
    """Every row of the panel, in catalog order."""
    snap = eligibility if eligibility is not None else await _in_use()
    used = snap.in_use if hasattr(snap, "in_use") else snap
    is_unknown = (lambda s: snap.state(s) is None) if hasattr(snap, "state") else (lambda _s: False)
    # The state before the settings: a login saved after this state was read
    # is then in ``config``, so a consent given meanwhile is never judged
    # against an older login (_consent_lapsed checks it is still that consent).
    states = await database.get_claim_state()
    config = await database.get_config()
    now = _now()
    marks = await _marks(now, config)
    out = []
    listed: set[str] = set()
    catalog_eligible: set[str] = set()
    disqualified: dict[str, str] = {}
    for svc in catalog.get_services():
        slug = svc.get("slug")
        reward = claims.reward_of(svc) if isinstance(slug, str) else None
        if not isinstance(slug, str) or svc.get("status") in ("dead", "dropped", "broken") or reward is None:
            continue
        offered_static, static_reason = claims.auto_offer(reward, claim_adapters.has_adapter(slug), True)
        if offered_static:
            catalog_eligible.add(slug)
        else:
            disqualified[slug] = static_reason
        if slug not in used:
            continue
        mark = marks.get(slug) or {}
        state = states.get(slug)
        if state and state.get("auto_enabled") and _login_changed(slug, state, config):
            if await _consent_lapsed(slug, "login_changed", state):
                state = states[slug] = {**state, "auto_enabled": 0, "next_attempt_at": None}
            else:
                # Another consent was given meanwhile: list what is stored now.
                state = states[slug] = (await database.get_claim_state()).get(slug) or {}
        item = claims.evaluate(
            catalog.localized_service(svc, locale),
            now=now,
            state=_status_for(state, login_fingerprint(slug, config)),
            last_satisfied=claims.parse_time(mark.get("last_satisfied")),
            last_entry=mark.get("last"),
            last_opened=claims.parse_time(mark.get("last_opened")),
            has_adapter=claim_adapters.has_adapter(slug),
            has_credentials=has_credentials(slug, config),
        )
        if item is not None:
            listed.add(slug)
            if (states.get(slug) or {}).get("auto_enabled") and not item.auto["offered"]:
                await _consent_lapsed(slug, item.auto["reason"], states[slug])
            out.append(item)
    for slug, state in states.items():
        # No longer listed at all: dropped from the catalog, the reward block
        # gone, forbidden/unadapted, or the login removed and nothing else in
        # use. Preserve consent only when an otherwise offerable service is
        # absent because its in-use state could not be read (unknown) and its
        # saved login is still the one consented to (or cannot be decrypted);
        # known catalog/terms/adapter disqualifications and a login confirmed
        # gone or changed always revoke consent immediately.
        if not state.get("auto_enabled") or slug in listed:
            continue
        if slug not in catalog_eligible or not is_unknown(slug):
            await _consent_lapsed(slug, disqualified.get(slug, "not_listed"), state)
        elif reason := _login_gone(slug, state, config):
            await _consent_lapsed(slug, reason, state)
    return out


def _login_gone(slug: str, state: dict[str, Any], config: dict[str, str]) -> str | None:
    """Why the consented login is confirmed gone (``no_credentials``/``login_changed``), or None.

    None also when a missing login may only be a credential that could not be
    decrypted: that is not the owner removing it.
    """
    if not has_credentials(slug, config):
        unreadable = getattr(config, "unreadable_keys", frozenset())
        return None if any(k.startswith(f"{slug}_") for k in unreadable) else "no_credentials"
    return "login_changed" if _login_changed(slug, state, config) else None


def _login_changed(slug: str, state: dict[str, Any], config: dict[str, str]) -> bool:
    """Whether the saved login is now another account than the one auto-claim was switched on for.

    False without a full login: that case lapses as ``no_credentials``. A
    switch with no fingerprint stored is for an unknown login, so it counts
    as changed.
    """
    current = login_fingerprint(slug, config)
    return current is not None and current != state.get("login_fp")


def _status_for(state: dict[str, Any] | None, login_fp: str | None) -> dict[str, Any] | None:
    """``state`` without its status read when that read was for another account than ``login_fp``.

    A "nothing waits" read for account A must not make account B wait, or
    refuse B's claim: B's status is unknown until Check now or the job reads it.
    A new password for the same account keeps the read.
    """
    if not state or state.get("status_at") is None or state.get("status_fp") == login_fp:
        return state
    return {**state, "status_due": None, "status_amount": None, "status_currency": None, "status_at": None}


async def _marks(now: datetime, config: dict[str, str]) -> dict[str, dict[str, Any]]:
    """The claim log's marks, each service's claims and skips counted for the login saved now.

    A row from a clock that ran ahead is left out, not the history before it.
    """
    logins = {}
    for svc in catalog.get_services():
        slug = svc.get("slug")
        fp = login_fingerprint(slug, config) if isinstance(slug, str) and claims.reward_of(svc) is not None else None
        if fp is not None:
            logins[slug] = fp
    return await database.get_claim_marks(before=(now + claims.CLOCK_SKEW).isoformat(), logins=logins)


async def recheck_consent() -> None:
    """End auto-claim consent at once for a service whose saved login was removed or changed.

    app.main calls this after Settings saves or clears credentials, so the
    switch is off before the next tick could sign in with a login the owner
    never agreed to. The other reasons (terms, catalog) lapse in ``items``.
    """
    # The state before the settings, as in ``items``.
    states = await database.get_claim_state()
    config = await database.get_config()
    for slug, state in states.items():
        if not state.get("auto_enabled"):
            continue
        if not has_credentials(slug, config):
            await _consent_lapsed(slug, "no_credentials", state)
        elif _login_changed(slug, state, config):
            await _consent_lapsed(slug, "login_changed", state)


async def _consent_lapsed(slug: str, reason: str, state: dict[str, Any]) -> bool:
    """Switch auto-claim off for a service no longer offered, or whose login is another account now.

    The owner agreed to it under the terms, the adapter and the login of that
    day. When any of them changes, the agreement ends, so a later change back
    needs a fresh yes. Cheap: one conditional UPDATE, and only the call that
    switched it off writes the log and audit rows. ``state`` is the row the
    caller judged: a fresh yes given since (another ``enabled_at``) stays on.
    True when this call switched it off.
    """
    if not await database.turn_off_claim_auto(slug, state.get("enabled_at")):
        return False
    await record(slug, "turned_off", trigger="system", detail=reason)
    await database.add_audit_event("reward_auto_off", slug, "not_offered", detail=reason)
    return True


async def bell(locale: str | None = None, *, eligibility: Any = None) -> list[dict[str, Any]]:
    """The bell entries for auto-claim: each service it stopped for, until Resume.

    The push can fail, wait for quiet hours or be switched off in Settings,
    so the bell lists the pause too (main._reminder_bell, owner only: only
    the owner can press Resume).
    """
    out = []
    for item in await items(locale, eligibility=eligibility):
        why = item.auto.get("paused")
        if not item.auto.get("enabled") or why not in claims.PAUSES:
            continue
        text = t(f"claims.paused.{why}", name=item.name)  # i18n-keys: claims.paused.captcha, claims.paused.auth, claims.paused.failures  # fmt: skip
        out.append(
            {
                "kind": "reminder",
                "category": "claim",
                "platform": item.name,
                "error": text,
                "slug": item.slug,
                "url": item.url,
            }
        )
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
    config: dict[str, str] | None = None,
) -> None:
    """Write one claim_log row; a claim also closes the matching reminder.

    The row keeps the saved login's fingerprint (``config``: the settings the
    call used), so a claim for one account never closes another's window.
    """
    login_fp = login_fingerprint(slug, config if config is not None else await database.get_config())
    await database.add_claim_log(
        slug,
        at=_now().isoformat(),
        trigger=trigger,
        result=result,
        amount=amount,
        currency=currency,
        detail=claims.scrub(detail),
        actor=uid,
        login_fp=login_fp,
    )
    if result == "claimed":
        try:
            await close_claim_reminders(slug, uid)
        except Exception as exc:  # noqa: BLE001 - the claim itself is recorded
            logger.warning("Daily rewards: could not close the %s reminder: %s", slug, type(exc).__name__)


async def store_status(slug: str, outcome: claim_adapters.Outcome, login_fp: str | None = None) -> None:
    """Keep what a status read or a claim learned about whether a reward waits, and for which login."""
    if outcome.result == "due":
        await database.set_claim_state(
            slug,
            status_due=1,
            status_amount=outcome.amount,
            status_currency=outcome.currency,
            status_at=_now().isoformat(),
            status_fp=login_fp,
        )
    elif outcome.result in ("not_due", "claimed"):
        await database.set_claim_state(
            slug,
            status_due=0,
            status_amount=None,
            status_currency=None,
            status_at=_now().isoformat(),
            status_fp=login_fp,
        )


async def run_adapter(slug: str, action: str, config: dict[str, str] | None = None) -> claim_adapters.Outcome:
    """Call the adapter's ``status`` or ``claim`` with the stored login, one at a time.

    ``config``: the settings the caller already checked consent against, so
    the login used is the one it checked.
    """
    if config is None:
        config = await database.get_config()
    adapter = claim_adapters.build(slug, config)
    if adapter is None:
        raise HTTPException(status_code=409, detail=t("claims.api.not_offered"))
    try:
        outcome = await getattr(adapter, action)()
    finally:
        await adapter.close()
    await store_status(slug, outcome, login_fingerprint(slug, config))
    if outcome.result in FAILED:
        # Hold off after a failed call, as long as the provider says when it
        # says so (claims.provider_wait), so repeated clicks never hammer a
        # provider or retry a refused login.
        wait = max(CHECK_COOLDOWN, claims.provider_wait(outcome.retry_after))
        await database.set_claim_state(slug, hold_until=(_now() + wait).isoformat())
    return outcome


def held(state: dict[str, Any]) -> bool:
    """Whether a failed call still holds off the next one."""
    return claims.hold_until(state, _now()) is not None


def _paused(state: dict[str, Any]) -> bool:
    return bool(state.get("auto_enabled") and state.get("paused"))


async def _window_satisfied(slug: str) -> bool:
    """Whether a claim or a skip already closed the current window, read from the log now."""
    reward = claims.reward_of(catalog.get_service(slug) or {})
    if reward is None:
        return False
    now = _now()
    marks = await _marks(now, await database.get_config())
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
        if result == "claimed":
            # The owner got through: whatever stopped the job is behind them.
            state = (await database.get_claim_state()).get(slug) or {}
            pending = state.get("notify_pending")
            if state.get("paused") or state.get("failures") or pending in claims.PAUSES:
                # A pause push still waiting to go out would ask for what is done.
                pending = None if pending in claims.PAUSES else pending
                await database.set_claim_state(slug, paused=None, failures=0, notify_pending=pending)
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
    login_fp = login_fingerprint(slug, await database.get_config())
    state = _status_for((await database.get_claim_state()).get(slug) or {}, login_fp) or {}
    last = claims.trusted(claims.parse_time(state.get("status_at")), _now())
    if not held(state) and (last is None or _now() - last >= CHECK_COOLDOWN):
        if claim_lock.locked():
            raise HTTPException(status_code=409, detail=t("claims.api.busy"))
        async with claim_lock:
            state = _status_for(await _locked_state(slug, window=False), login_fp) or {}
            last = claims.trusted(claims.parse_time(state.get("status_at")), _now())
            # The job may have read the status while this waited: that read stands.
            if last is None or _now() - last >= CHECK_COOLDOWN:
                outcome = await run_adapter(slug, "status")
                if outcome.result not in ("due", "not_due"):
                    await record(slug, outcome.result, trigger="manual", detail=outcome.detail)
                    await pause_on(slug, outcome)
    return (await _item(slug)).as_dict()


@router.put("/api/claims/{slug}/auto")
async def api_claim_auto(slug: str, body: AutoBody, request: Request) -> dict[str, Any]:
    """Switch auto-claim on or off. Owner only: it signs in with the owner's saved login."""
    user = deps._require_owner(request)
    if not body.enabled:
        state = (await database.get_claim_state()).get(slug) or {}
        svc = catalog.get_service(slug)
        has_reward = bool(
            svc and svc.get("status") not in ("dead", "dropped", "broken") and claims.reward_of(svc) is not None
        )
        if not state.get("auto_enabled") and not has_reward:
            raise HTTPException(status_code=404, detail=t("claims.api.no_reward"))
        if state.get("auto_enabled"):
            # Under claim_lock: a claim the job already started finishes first,
            # and none starts after the owner is told it is off.
            async with claim_lock:
                if ((await database.get_claim_state()).get(slug) or {}).get("auto_enabled"):
                    await database.set_claim_state(slug, auto_enabled=0, next_attempt_at=None, notify_pending=None)
                    await database.add_audit_event("reward_auto_off", slug, "ok", actor=user)
        return {"slug": slug, "auto": {"enabled": False}}
    item = await _item(slug)
    state = (await database.get_claim_state()).get(slug) or {}
    auto = item.auto
    if not auto.get("offered"):
        reason = auto.get("reason") if auto.get("reason") in OFFER_REASONS else "unknown"
        why = t(f"claims.auto.{reason}", name=item.name)  # i18n-keys: claims.auto.forbidden, claims.auto.unknown, claims.auto.no_adapter, claims.auto.no_credentials  # fmt: skip
        raise HTTPException(status_code=409, detail=why)
    if not state.get("auto_enabled"):
        now = _now().isoformat()
        # A fresh yes starts clean: no old pause, count or wait carries over.
        # It is for the login saved now: another account later ends it.
        await database.set_claim_state(
            slug,
            auto_enabled=1,
            login_fp=login_fingerprint(slug, await database.get_config()),
            enabled_by=_uid(user),
            enabled_at=now,
            paused=None,
            failures=0,
            posts=0,
            posts_window=None,
            next_attempt_at=now,
            notify_pending=None,
        )
        await database.add_audit_event("reward_auto_on", slug, "ok", actor=user)
    try:
        return (await _item(slug)).as_dict()
    except HTTPException:
        out = item.as_dict()
        # Eligibility could not be read again: no account link without it.
        out["url"] = ""
        latest = (await database.get_claim_state()).get(slug) or {}
        out["auto"] = {**out["auto"], "enabled": bool(latest.get("auto_enabled")), "paused": latest.get("paused")}
        return out


@router.post("/api/claims/{slug}/resume")
async def api_claim_resume(slug: str, request: Request) -> dict[str, Any]:
    """Let auto-claim try again after a captcha, a refused login or too many failed claims. Owner only."""
    user = deps._require_owner(request)
    item = await _item(slug)
    if not item.auto.get("paused"):
        raise HTTPException(status_code=409, detail=t("claims.api.not_paused"))
    now = _now()
    reward = claims.reward_of(catalog.get_service(slug) or {}) or {}
    marks = await _marks(now, await database.get_config())
    window = claims.window_key(reward, now, claims.parse_time((marks.get(slug) or {}).get("last_satisfied")))
    # hold_until stays: a provider's Retry-After still holds after Resume, and
    # the job waits it out (_ready). The owner has seen the pause, so its push
    # no longer needs to go out.
    await database.set_claim_state(
        slug,
        paused=None,
        failures=0,
        posts=0,
        posts_window=window,
        next_attempt_at=now.isoformat(),
        notify_pending=None,
    )
    await database.add_audit_event("reward_auto_resume", slug, str(item.auto.get("paused")), actor=user)
    try:
        return (await _item(slug)).as_dict()
    except HTTPException:
        out = item.as_dict()
        # Eligibility could not be read again: no account link without it.
        out["url"] = ""
        latest = (await database.get_claim_state()).get(slug) or {}
        enabled = bool(latest.get("auto_enabled"))
        out["auto"] = {**out["auto"], "enabled": enabled, "paused": latest.get("paused")}
        if not enabled:
            # Consent lapsed meanwhile: there is no next try to announce.
            out["auto"]["next_attempt_at"] = None
        if out.get("state") == "needs_you":
            out["state"] = "unknown"
        return out


# ---------------------------------------------------------------------------
# The auto-claim job
# ---------------------------------------------------------------------------


def _ready(state: dict[str, Any], now: datetime, reward: dict[str, Any]) -> bool:
    """Whether the job may act for this service now: on, not paused, not held, and its time came.

    claims.next_try ignores a time that a clock which ran ahead wrote.
    """
    if not state.get("auto_enabled") or state.get("paused"):
        return False
    return claims.next_try(reward, state, now) is None


def _iso(at: datetime | None) -> str | None:
    return at.isoformat() if at else None


#: The events the job pushes: a claim, or the reason it stopped.
EVENTS = ("claimed", *sorted(claims.PAUSES))


async def _notify(slug: str, event: str, name: str, url: str) -> bool:
    """Push what the job did: a claim, or a pause that needs the owner.

    Never the amount and never the provider's answer, only the service and
    its own claim page from the catalog. A failed push never fails the job.

    True when the event is settled: pushed, held back for good by the
    owner's settings, or already pushed in the last hour. False when nothing
    went out and the job must send it again: no target took it, or quiet hours
    made it wait ("claim" is in notify_prefs.WAITS). The alert row keeps
    ``push_pending`` until a push is acknowledged here (database.record_alert),
    so a row that outlived a failed push never dedupes the retry into silence.
    """
    if event == "claimed":
        title, body = t("claims.push.claimed_title", name=name), t("claims.push.claimed", name=name)
    else:
        title = t("claims.push.needs_you_title", name=name)
        body = t(f"claims.push.{event}", name=name)  # i18n-keys: claims.push.captcha, claims.push.auth, claims.push.failures  # fmt: skip
        if url:
            body = f"{body}\n{url}"
    subject = f"{slug}:{event}"
    alert_id = None
    try:
        # One push per event: the job pauses once until Resume and claims once per window.
        alert_id = await database.record_alert("claim", subject, body, cooldown_hours=1)
        if not alert_id:
            return True  # pushed already: a row still pending returns its id again
        if push is not None and not await push("claim", subject, title, body, alert_id):
            return False
        await database.acknowledge_alert_push(alert_id)
        return True
    except Exception as exc:  # noqa: BLE001 - the claim and the pause are already stored
        # The row stays pending, so the next try pushes it again.
        logger.warning("Auto-claim: could not push for %s: %s", slug, type(exc).__name__)
        return False


async def _deliver(slug: str, event: str, item: claims.Item) -> None:
    """Push one event, and keep it in ``notify_pending`` until it went out."""
    if event not in EVENTS:
        await database.set_claim_state(slug, notify_pending=None)
        return
    if await _notify(slug, event, item.name, item.url):
        await database.set_claim_state(slug, notify_pending=None)


async def _attempt(slug: str, reward: dict[str, Any], rng: random.Random) -> str | None:
    """Act for one service, inside ``claim_lock``. Returns what to push, if anything."""
    event = None
    # Read again just before acting: while this waited for the lock, the
    # owner may have switched it off or claimed by hand.
    state = (await database.get_claim_state()).get(slug) or {}
    now = _now()
    if not _ready(state, now, reward):
        return None
    if (config := await _consented_config(slug, state)) is None:
        return None
    marks = await _marks(now, config)
    last = claims.parse_time((marks.get(slug) or {}).get("last_satisfied"))
    if claims.satisfied(reward, now, last):
        # At most one claim per window, whoever made it.
        await database.set_claim_state(
            slug, next_attempt_at=_iso(claims.next_attempt(reward, "claimed", now=now, rng=rng))
        )
        return None
    window = claims.window_key(reward, now, last)
    posts = int(state.get("posts") or 0) if state.get("posts_window") == window else 0
    failures = int(state.get("failures") or 0)
    if posts >= claims.MAX_POSTS_PER_WINDOW:
        await database.set_claim_state(slug, paused="failures", next_attempt_at=None, notify_pending="failures")
        event = "failures"
    else:
        outcome = await run_adapter(slug, "status", config)
        if outcome.result == "due":
            # The status read can take a while: read again just before the
            # claim, so a switch turned off, a pause or a claim made meanwhile
            # sends nothing with the owner's login.
            if (config := await _may_claim(slug, reward)) is None:
                return None
            outcome = await run_adapter(slug, "claim", config)
            result = "not_due" if outcome.result == "due" else outcome.result
            if outcome.posts is not None:
                posts += outcome.posts  # each request that went out, or may have
            elif result != "not_due":
                posts += 1  # a request went out, or may have
            claimed = result == "claimed"
            await record(
                slug,
                result,
                trigger="auto",
                amount=outcome.amount if claimed else None,
                currency=outcome.currency if claimed else None,
                detail=outcome.detail,
                config=config,
            )
        else:
            result = outcome.result
            if result in FAILED:
                await record(slug, result, trigger="auto", detail=outcome.detail, config=config)
        values: dict[str, Any] = {"posts": posts, "posts_window": window}
        if result in ("claimed", "not_due"):
            values["failures"] = 0
            values["next_attempt_at"] = _iso(claims.next_attempt(reward, result, now=_now(), rng=rng))
            event = "claimed" if result == "claimed" else None
        elif result in ("captcha", "auth"):
            # Never retried and never solved: a person looks first.
            values.update(paused=result, next_attempt_at=None)
            event = result
        elif posts >= claims.MAX_POSTS_PER_WINDOW:
            values.update(failures=failures + 1, paused="failures", next_attempt_at=None)
            event = "failures"
        else:
            failures += 1
            values["failures"] = failures
            values["next_attempt_at"] = _iso(
                claims.next_attempt(
                    reward, result, now=_now(), rng=rng, failures=failures, retry_after=outcome.retry_after
                )
            )
        if event:
            # Kept until the push goes out (_deliver), so a push no target took
            # or quiet hours held back is sent by a later tick.
            values["notify_pending"] = event
        await database.set_claim_state(slug, **values)
    return event


async def _consented_config(slug: str, state: dict[str, Any]) -> dict[str, str] | None:
    """The settings to act with, or None when the saved login is gone or is another account now.

    Read inside ``claim_lock``: Settings may have changed the login since the
    tick listed the service. A changed login ends the consent here and now.
    """
    config = await database.get_config()
    if not has_credentials(slug, config):
        await _consent_lapsed(slug, "no_credentials", state)
        return None
    if _login_changed(slug, state, config):
        await _consent_lapsed(slug, "login_changed", state)
        return None
    return config


async def _may_claim(slug: str, reward: dict[str, Any]) -> dict[str, str] | None:
    """The settings to claim with, or None when the job may no longer send the claim.

    It may while it is on, not paused, not held, the window is still open
    and the saved login is still the one the owner agreed to.
    """
    state = (await database.get_claim_state()).get(slug) or {}
    if not state.get("auto_enabled") or state.get("paused") or held(state):
        return None
    if (config := await _consented_config(slug, state)) is None:
        return None
    now = _now()
    marks = await _marks(now, config)
    if claims.satisfied(reward, now, claims.parse_time((marks.get(slug) or {}).get("last_satisfied"))):
        return None
    return config


async def _auto_claim(item: claims.Item, rng: random.Random) -> None:
    """One service's turn in the job: at most one status read and one claim request."""
    slug = item.slug
    reward = claims.reward_of(catalog.get_service(slug) or {})
    if reward is None:
        return
    state = (await database.get_claim_state()).get(slug) or {}
    if state.get("notify_pending"):
        # A push an earlier tick could not send: no target took it, or quiet
        # hours held it. A paused service gets no other chance to say so.
        await _deliver(slug, str(state["notify_pending"]), item)
    if not _ready(state, _now(), reward):
        return
    async with claim_lock:
        try:
            event = await _attempt(slug, reward, rng)
        except Exception:
            # Back off before the lock goes, so the next one in line does not
            # find this service ready and fail the same way at once.
            with contextlib.suppress(Exception):
                await _after_crash(slug, rng)
            raise
    if event:
        await _deliver(slug, event, item)


async def _after_crash(slug: str, rng: random.Random) -> None:
    """An unexpected error backs off like a failed call, so a broken service is not hit every tick."""
    reward = claims.reward_of(catalog.get_service(slug) or {})
    if reward is None:
        return
    failures = int(((await database.get_claim_state()).get(slug) or {}).get("failures") or 0) + 1
    at = claims.next_attempt(reward, "error", now=_now(), rng=rng, failures=failures)
    await database.set_claim_state(slug, failures=failures, next_attempt_at=_iso(at))


async def claims_tick(rng: random.Random | None = None) -> None:
    """The auto-claim job. app.main runs it every 30 minutes; it never sleeps.

    For each service with auto-claim on and still offered, and whose next try
    has come: read the provider's status, and claim once when a reward waits.
    The jitter lives in ``next_attempt_at`` only. One service at a time
    (``claim_lock``), and one service's failure never stops the others.
    """
    rng = rng or _rng
    try:
        rows = await items()
    except Exception as exc:  # noqa: BLE001 - a scheduler job must not die
        logger.warning("Auto-claim: could not list the daily rewards: %s", type(exc).__name__)
        return
    for item in rows:
        if not item.auto.get("enabled"):
            continue
        try:
            await _auto_claim(item, rng)
        except Exception as exc:  # noqa: BLE001 - the next service still gets its turn
            logger.warning("Auto-claim: %s failed: %s", item.slug, type(exc).__name__)
