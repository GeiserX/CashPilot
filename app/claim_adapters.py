"""Claim adapters: how CashPilotClub claims a reward for the user, per provider.

The shared part: outcome codes, captcha detection and the registry lookup.
Each provider's adapter lives with its collector under app/collectors/ and is
listed in ``CLAIM_ADAPTERS`` there. An adapter exists only for a provider
whose terms were read and do not forbid it
(``daily_reward.auto_claim.verdict: allowed`` in the catalog); app/claims.py
offers "call" and auto-claim only where both hold.

Every outcome is a short code CashPilotClub wrote itself ("HTTP 503"), never a
response body or an exception text: the claim log is read by the whole
household, and a provider's error page can carry a wallet address or an email.

Never solves a captcha. A challenge page, on any request, ends the attempt
with ``captcha`` and the job stops until a person claims by hand and presses
Resume.
"""

from __future__ import annotations

import logging
import math
from dataclasses import dataclass
from datetime import UTC, datetime
from email.utils import parsedate_to_datetime
from typing import Protocol

import httpx

from app.claims import RETRY_AFTER_MAX

logger = logging.getLogger(__name__)

#: Words that only a challenge or captcha page carries. Matched, lower-cased,
#: on the body of a 4xx/5xx answer and of an HTML answer below 400 (the
#: provider APIs answer JSON, so an HTML page there is someone else's). A
#: plain 403 or 503 is not a captcha: a deploy or an ineligible account
#: answers that too.
CHALLENGE_MARKERS = (
    "captcha",
    "hcaptcha",
    "recaptcha",
    "turnstile",
    "cf-chl",
    "challenge-platform",
    "verify you are human",
    "are you a robot",
)


@dataclass
class Outcome:
    """What one status read or claim request found."""

    #: claimed | not_due | due | captcha | rate_limited | auth | error
    result: str
    amount: float | None = None
    currency: str | None = None
    detail: str = ""
    retry_after: float | None = None
    #: Claim requests a ``claim`` call sent, or may have sent, retries
    #: included. None: the adapter does not count them.
    posts: int | None = None


class ClaimAdapter(Protocol):
    slug: str

    async def status(self) -> Outcome: ...

    async def claim(self) -> Outcome: ...

    async def close(self) -> None: ...


def is_challenge(resp: httpx.Response) -> bool:
    """A captcha or bot challenge, by header or by words only such a page has."""
    if resp.headers.get("cf-mitigated", "").lower() == "challenge":
        return True
    if resp.status_code < 400 and not _is_html(resp):
        return False
    try:
        body = resp.text[:20000].lower()
    except Exception:  # noqa: BLE001 - an undecodable body is no evidence either way
        return False
    return any(marker in body for marker in CHALLENGE_MARKERS)


def _is_html(resp: httpx.Response) -> bool:
    return "text/html" in resp.headers.get("content-type", "").lower()


def _retry_after(resp: httpx.Response) -> float | None:
    """Seconds to wait from a Retry-After header: delta-seconds or an HTTP-date (RFC 9110)."""
    raw = resp.headers.get("retry-after", "").strip()
    try:
        value = float(raw)
    except ValueError:
        try:
            at = parsedate_to_datetime(raw)
        except (TypeError, ValueError, IndexError):
            return None
        if at is None:
            return None
        if at.tzinfo is None:
            at = at.replace(tzinfo=UTC)
        value = (at - datetime.now(UTC)).total_seconds()
    # "inf", "nan" and absurd numbers are no wait anyone can honour; a long one
    # is bounded before it becomes a duration (claims.RETRY_AFTER_MAX).
    if not math.isfinite(value) or value <= 0:
        return None
    return min(value, RETRY_AFTER_MAX.total_seconds())


def classify(resp: httpx.Response) -> Outcome | None:
    """The failure outcome of a non-2xx answer, or None when it succeeded."""
    if is_challenge(resp):
        return Outcome("captcha", detail=f"HTTP {resp.status_code} challenge")
    if resp.status_code == 429:
        return Outcome("rate_limited", detail="HTTP 429", retry_after=_retry_after(resp))
    if resp.status_code == 401:
        return Outcome("auth", detail="HTTP 401")
    if resp.status_code >= 400:
        return Outcome("error", detail=f"HTTP {resp.status_code}", retry_after=_retry_after(resp))
    return None


class ChallengeSeen(Exception):
    """A response on the way carried a captcha or bot challenge."""


async def watch_for_challenge(resp: httpx.Response) -> None:
    """httpx response hook: stop at a challenge on ANY request, the sign-in included.

    The collector's login parses whatever comes back, so a challenge page served
    with 200 would otherwise read as a broken answer and be retried later.
    """
    if resp.headers.get("cf-mitigated", "").lower() == "challenge" or resp.status_code >= 400 or _is_html(resp):
        await resp.aread()
        if is_challenge(resp):
            raise ChallengeSeen(f"HTTP {resp.status_code} challenge")


def exception_outcome(exc: BaseException) -> Outcome:
    if isinstance(exc, ChallengeSeen):
        return Outcome("captcha", detail=str(exc))
    if isinstance(exc, httpx.HTTPStatusError):
        failed = classify(exc.response)
        if failed is not None:
            if failed.result == "error" and exc.response.status_code == 403:
                # A login answered 403 without a challenge: the credentials.
                return Outcome("auth", detail="HTTP 403 at sign-in")
            return failed
    # Late: app/collectors imports this module (its claim adapters build on it).
    from app.collectors.base import ShapeError

    if isinstance(exc, ShapeError):
        return Outcome("error", detail="unexpected answer")
    if isinstance(exc, (httpx.TimeoutException, httpx.NetworkError)):
        return Outcome("error", detail=type(exc).__name__)
    return Outcome("error", detail=type(exc).__name__)


def _registry() -> dict[str, type]:
    # Provider code lives with the collectors (app/collectors/__init__.py);
    # imported late because those modules build on the helpers above.
    from app.collectors import CLAIM_ADAPTERS

    return CLAIM_ADAPTERS


def has_adapter(slug: str) -> bool:
    return slug in _registry()


def build(slug: str, config: dict[str, str]) -> ClaimAdapter | None:
    """An adapter with the stored login, or None when there is no adapter or no login.

    The caller closes it.
    """
    from app.collectors import build_collector

    cls = _registry().get(slug)
    if cls is None:
        return None
    collector = build_collector(slug, config)
    return None if collector is None else cls(collector)
