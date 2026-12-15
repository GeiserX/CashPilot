"""Daily rewards: the engine (app/claims.py), the MystNodes adapter and the routes.

Every provider answer here is invented and served by httpx.MockTransport:
nothing reaches a provider.
"""

from __future__ import annotations

import asyncio
import dataclasses
import email.utils
import json
import random
from datetime import UTC, datetime, timedelta
from unittest.mock import AsyncMock, patch

import httpx
import pytest
from fastapi.testclient import TestClient

from app import claim_adapters, claims, database
from app.collectors import CLAIM_ADAPTERS, login_fingerprint
from app.collectors.mysterium_claim import MysteriumClaimAdapter
from app.collectors.mystnodes import MystNodesCollector

NOW = datetime(2026, 12, 9, 15, 30, tzinfo=UTC)

DAY = {"exists": True, "what": "Pot", "window": "day", "claim": "dashboard", "url": "https://acme.io/pot",
       "auto_claim": {"verdict": "forbidden", "source": "https://acme.io/terms", "clause": "no bots"}}  # fmt: skip
MONTH = {**DAY, "window": "month", "auto_claim": {"verdict": "allowed", "source": "https://acme.io/terms"}}
ROLLING = {**DAY, "window": "rolling", "hours": 8}


def _svc(reward, slug="acme"):
    return {"slug": slug, "name": "Acme", "daily_reward": reward}


# ---------------------------------------------------------------------------
# Windows
# ---------------------------------------------------------------------------


class TestWindows:
    def test_day_and_month_open_at_utc_midnight(self):
        assert claims.window_start(DAY, NOW) == datetime(2026, 12, 9, tzinfo=UTC)
        assert claims.window_start(MONTH, NOW) == datetime(2026, 12, 1, tzinfo=UTC)
        assert claims.window_start(ROLLING, NOW) is None

    def test_next_window(self):
        assert claims.next_window_at(DAY, NOW, None) == datetime(2026, 12, 10, tzinfo=UTC)
        assert claims.next_window_at(MONTH, NOW, None) == datetime(2027, 1, 1, tzinfo=UTC)
        assert claims.next_window_at(MONTH, datetime(2026, 1, 31, 23, tzinfo=UTC), None) == datetime(
            2026, 2, 1, tzinfo=UTC
        )
        assert claims.next_window_at(ROLLING, NOW, NOW - timedelta(hours=2)) == NOW + timedelta(hours=6)
        assert claims.next_window_at(ROLLING, NOW, None) is None

    def test_a_claim_yesterday_does_not_close_today(self):
        assert not claims.satisfied(DAY, NOW, datetime(2026, 12, 8, 23, 59, tzinfo=UTC))
        assert claims.satisfied(DAY, NOW, datetime(2026, 12, 9, 0, 1, tzinfo=UTC))

    def test_last_month_does_not_close_this_month(self):
        assert not claims.satisfied(MONTH, NOW, datetime(2026, 11, 30, 23, tzinfo=UTC))
        assert claims.satisfied(MONTH, NOW, datetime(2026, 12, 1, 0, 5, tzinfo=UTC))

    def test_rolling_window_counts_hours_from_the_last_claim(self):
        assert claims.satisfied(ROLLING, NOW, NOW - timedelta(hours=7, minutes=59))
        assert not claims.satisfied(ROLLING, NOW, NOW - timedelta(hours=8))

    def test_a_clock_that_jumped_back_does_not_lock_the_window(self):
        future = NOW + timedelta(hours=3)
        assert not claims.satisfied(DAY, NOW, future)
        assert not claims.satisfied(ROLLING, NOW, future)
        # A few seconds of skew between two machines is fine.
        assert claims.satisfied(DAY, NOW, NOW + timedelta(minutes=1))

    def test_window_key(self):
        assert claims.window_key(DAY, NOW, None) == "2026-12-09T00:00:00+00:00"
        assert claims.window_key(ROLLING, NOW, None) == "first"
        last = NOW - timedelta(hours=9)
        assert claims.window_key(ROLLING, NOW, last) == last.isoformat()


# ---------------------------------------------------------------------------
# Who may claim for the user
# ---------------------------------------------------------------------------


class TestOffer:
    @pytest.mark.parametrize("verdict", ["forbidden", "unknown"])
    def test_only_allowed_terms_are_ever_offered(self, verdict):
        reward = {**MONTH, "auto_claim": {"verdict": verdict, "source": "https://acme.io/t", "clause": "x"}}
        assert claims.auto_offer(reward, True, True) == (False, verdict)
        assert claims.manual_mode(reward, True, True) == "open"

    def test_allowed_still_needs_an_adapter_and_a_login(self):
        assert claims.auto_offer(MONTH, False, True) == (False, "no_adapter")
        assert claims.auto_offer(MONTH, True, False) == (False, "no_credentials")
        assert claims.auto_offer(MONTH, True, True) == (True, "")
        assert claims.manual_mode(MONTH, True, True) == "call"

    def test_a_block_without_a_verdict_is_unknown(self):
        reward = {k: v for k, v in MONTH.items() if k != "auto_claim"}
        assert claims.auto_offer(reward, True, True) == (False, "unknown")


# ---------------------------------------------------------------------------
# One row
# ---------------------------------------------------------------------------


def _eval(reward=DAY, **kw):
    args = {
        "now": NOW,
        "state": None,
        "last_satisfied": None,
        "last_entry": None,
        "last_opened": None,
        "has_adapter": False,
        "has_credentials": False,
    }
    args.update(kw)
    return claims.evaluate(_svc(reward), **args)


class TestEvaluate:
    def test_no_reward_no_row(self):
        assert claims.evaluate({"slug": "x"}, **{k: None for k in ()}, now=NOW, state=None, last_satisfied=None,
                               last_entry=None, last_opened=None, has_adapter=False, has_credentials=False) is None  # fmt: skip
        assert claims.evaluate(_svc({"exists": False, "checked": "2026-12-09"}), now=NOW, state=None,
                               last_satisfied=None, last_entry=None, last_opened=None, has_adapter=False,
                               has_credentials=False) is None  # fmt: skip

    def test_due_until_claimed_or_skipped(self):
        assert _eval().state == "due"
        done = _eval(last_satisfied=NOW - timedelta(hours=1))
        assert (done.due, done.state) == (False, "done")
        assert done.next_window_at == datetime(2026, 12, 10, tzinfo=UTC)

    def test_opening_the_page_does_not_count_as_a_claim(self):
        item = _eval(last_opened=NOW - timedelta(minutes=2))
        assert item.due is True and item.state == "due"
        assert item.opened_at == NOW - timedelta(minutes=2)

    def test_an_answered_open_does_not_ask_again_in_the_next_rolling_window(self):
        # Opened, then "I claimed it"; 9 h later the 8 h window is open again.
        item = _eval(ROLLING, last_opened=NOW - timedelta(hours=9, minutes=1), last_satisfied=NOW - timedelta(hours=9))
        assert item.state == "due" and item.opened_at is None
        fresh = _eval(ROLLING, last_opened=NOW - timedelta(minutes=1), last_satisfied=NOW - timedelta(hours=9))
        assert fresh.opened_at == NOW - timedelta(minutes=1)
        # Opened yesterday says nothing about today.
        assert _eval(last_opened=NOW - timedelta(days=1)).opened_at is None

    def test_forbidden_terms_show_the_clause_and_never_offer(self):
        item = _eval(has_adapter=True, has_credentials=True)
        assert item.manual == "open"
        assert item.auto["offered"] is False and item.auto["reason"] == "forbidden"
        assert item.auto["clause"] == "no bots" and item.auto["source"] == "https://acme.io/terms"

    def test_an_enabled_switch_is_off_once_the_terms_no_longer_allow_it(self):
        item = _eval(state={"auto_enabled": 1}, has_adapter=True, has_credentials=True)
        assert item.auto["enabled"] is False

    def test_call_trusts_a_fresh_provider_status_over_the_calendar(self):
        fresh = {"status_due": 0, "status_at": (NOW - timedelta(hours=1)).isoformat()}
        item = _eval(MONTH, state=fresh, has_adapter=True, has_credentials=True)
        assert (item.manual, item.due, item.state) == ("call", False, "waiting")
        awarded = {**fresh, "status_due": 1, "status_amount": 12.5, "status_currency": "MYST"}
        item = _eval(MONTH, state=awarded, has_adapter=True, has_credentials=True)
        assert (item.due, item.amount, item.currency) == (True, 12.5, "MYST")

    def test_call_without_a_fresh_status_cannot_tell(self):
        stale = {"status_due": 1, "status_at": (NOW - timedelta(hours=7)).isoformat()}
        assert _eval(MONTH, state=stale, has_adapter=True, has_credentials=True).state == "unknown"
        assert _eval(MONTH, has_adapter=True, has_credentials=True).state == "unknown"

    def test_a_pause_needs_the_user_only_while_auto_is_on(self):
        state = {"auto_enabled": 1, "paused": "captcha"}
        item = _eval(MONTH, state=state, has_adapter=True, has_credentials=True)
        assert item.state == "needs_you" and item.auto["paused"] == "captcha"
        assert _eval(MONTH, state={"paused": "captcha"}, has_adapter=True, has_credentials=True).auto["paused"] is None

    def test_as_dict_is_json(self):
        json.dumps(_eval(last_satisfied=NOW).as_dict())


# ---------------------------------------------------------------------------
# Jitter and backoff
# ---------------------------------------------------------------------------


class TestNextAttempt:
    def test_after_a_claim_wait_for_the_next_window_plus_jitter(self):
        for seed in range(50):
            at = claims.next_attempt(MONTH, "claimed", now=NOW, rng=random.Random(seed))
            opens = datetime(2027, 1, 1, tzinfo=UTC)
            assert opens + timedelta(minutes=15) <= at <= opens + timedelta(hours=6)

    def test_rolling_waits_its_hours(self):
        at = claims.next_attempt(ROLLING, "claimed", now=NOW, rng=random.Random(1))
        assert at >= NOW + timedelta(hours=8, minutes=15)

    def test_not_due_rechecks_in_about_six_hours(self):
        at = claims.next_attempt(MONTH, "not_due", now=NOW, rng=random.Random(2))
        assert NOW + timedelta(hours=6) <= at <= NOW + timedelta(hours=7)

    def test_backoff_doubles_honours_retry_after_and_caps(self):
        assert claims.backoff(1) == timedelta(minutes=30)
        assert claims.backoff(2) == timedelta(hours=1)
        assert claims.backoff(3) == timedelta(hours=2)
        assert claims.backoff(1, retry_after=7200) == timedelta(hours=2)
        assert claims.backoff(20) == timedelta(hours=24)
        # Our own doubling stops at a day; a longer wait the provider asks for holds.
        assert claims.backoff(1, retry_after=172800) == timedelta(days=2)
        assert claims.backoff(20, retry_after=172800) == timedelta(days=2)
        assert claims.backoff(1, retry_after=10**9) == claims.RETRY_AFTER_MAX

    @pytest.mark.parametrize("failures", [36, 37, 64, 1000, 10**6])
    def test_a_long_outage_saturates_the_backoff_instead_of_overflowing(self, failures):
        assert claims.backoff(failures) == timedelta(hours=24)
        at = claims.next_attempt(MONTH, "error", now=NOW, rng=random.Random(0), failures=failures)
        assert NOW + timedelta(hours=24) <= at <= NOW + timedelta(hours=24, minutes=10)

    @pytest.mark.parametrize("retry_after", [float("inf"), float("nan"), -5, 0, 10**400, "x"])
    def test_a_provider_wait_that_is_no_number_is_no_wait(self, retry_after):
        assert claims.provider_wait(retry_after) == timedelta(0)
        assert claims.backoff(1, retry_after=retry_after) >= timedelta(minutes=30)

    @pytest.mark.parametrize("result", ["captcha", "auth", "failures"])
    def test_a_person_must_look_first(self, result):
        assert claims.next_attempt(MONTH, result, now=NOW, rng=random.Random(0)) is None


class TestNextTry:
    """When the job may act next (claims.next_try), as the job and the page both read it."""

    def test_a_hold_later_than_the_next_attempt_wins(self):
        state = {"next_attempt_at": (NOW - timedelta(minutes=1)).isoformat(),
                 "hold_until": (NOW + timedelta(hours=2)).isoformat()}  # fmt: skip
        assert claims.next_try(MONTH, state, NOW) == NOW + timedelta(hours=2)
        state["next_attempt_at"] = (NOW + timedelta(hours=3)).isoformat()
        assert claims.next_try(MONTH, state, NOW) == NOW + timedelta(hours=3)

    def test_past_times_mean_now(self):
        state = {"next_attempt_at": (NOW - timedelta(days=1)).isoformat(),
                 "hold_until": (NOW - timedelta(minutes=1)).isoformat()}  # fmt: skip
        assert claims.next_try(MONTH, state, NOW) is None
        assert claims.next_try(MONTH, {}, NOW) is None

    def test_every_time_next_attempt_can_name_is_kept(self):
        for result in ("claimed", "not_due", "rate_limited", "error"):
            for reward in (DAY, MONTH, ROLLING):
                at = claims.next_attempt(reward, result, now=NOW, rng=random.Random(7), failures=30, retry_after=10**9)
                assert at > NOW
                assert claims.next_try(reward, {"next_attempt_at": at.isoformat()}, NOW) == at

    def test_a_time_written_by_a_clock_that_ran_ahead_counts_as_now(self):
        # Claimed on a clock that read March 2027, then NTP put it back.
        at = claims.next_attempt(MONTH, "claimed", now=datetime(2027, 3, 5, tzinfo=UTC), rng=random.Random(1))
        assert claims.next_try(MONTH, {"next_attempt_at": at.isoformat()}, NOW) is None
        far = NOW + claims.RETRY_AFTER_MAX + timedelta(days=1)
        assert claims.next_try(DAY, {"next_attempt_at": far.isoformat()}, NOW) is None

    def test_a_hold_longer_than_any_provider_wait_is_ignored(self):
        far = {"hold_until": (NOW + claims.RETRY_AFTER_MAX + timedelta(hours=1)).isoformat()}
        assert claims.hold_until(far, NOW) is None and claims.next_try(MONTH, far, NOW) is None
        # A provider's two-day wait is a real hold, past our own one-day backoff.
        two_days = {"hold_until": (NOW + timedelta(days=2)).isoformat()}
        assert claims.hold_until(two_days, NOW) == NOW + timedelta(days=2)
        near = {"hold_until": (NOW + claims.BACKOFF_MAX).isoformat()}
        assert claims.hold_until(near, NOW) == NOW + claims.BACKOFF_MAX

    def test_the_row_shows_the_later_of_the_two(self):
        state = {"auto_enabled": 1, "next_attempt_at": (NOW - timedelta(minutes=5)).isoformat(),
                 "hold_until": (NOW + timedelta(hours=2)).isoformat()}  # fmt: skip
        item = _eval(MONTH, state=state, has_adapter=True, has_credentials=True)
        assert item.auto["next_attempt_at"] == (NOW + timedelta(hours=2)).isoformat()


def test_scrub_keeps_no_on_chain_id_and_no_email():
    text = claims.scrub("tx 0x" + "ab" * 32 + " to 0x" + "cd" * 20 + " for me@example.org")
    assert "ab" * 32 not in text and "cd" * 20 not in text and "example.org" not in text
    assert len(claims.scrub("x" * 1000)) == 200


# ---------------------------------------------------------------------------
# The MystNodes adapter, against invented answers
# ---------------------------------------------------------------------------


TX = "0x" + "9f" * 32


def _myst(handler):
    """An adapter whose collector's client answers with ``handler``."""
    calls = []

    def recorder(request: httpx.Request) -> httpx.Response:
        calls.append((request.method, request.url.path))
        return handler(request)

    collector = MystNodesCollector(email="demo@example.invalid", password="invented")
    collector._client = httpx.AsyncClient(transport=httpx.MockTransport(recorder))
    return MysteriumClaimAdapter(collector), calls


def _login_ok(request):
    if request.url.path.endswith("/auth/login"):
        return httpx.Response(200, json={"accessToken": "a", "refreshToken": "r"})
    return None


def _run(coro):
    return asyncio.run(coro)


class TestMysteriumAdapter:
    def test_awarded_is_due_with_its_amount(self):
        def handler(request):
            return _login_ok(request) or httpx.Response(200, json={"status": "awarded", "amount": "12.5"})

        adapter, _ = _myst(handler)
        out = _run(adapter.status())
        assert (out.result, out.amount, out.currency) == ("due", 12.5, "MYST")

    @pytest.mark.parametrize("body", [{"status": "claimed", "amount": 3}, {"status": "awarded", "amount": 0},
                                      {"status": "pending"}, {}, []])  # fmt: skip
    def test_anything_else_is_not_due_and_nothing_is_posted(self, body):
        def handler(request):
            return _login_ok(request) or httpx.Response(200, json=body)

        adapter, calls = _myst(handler)
        assert _run(adapter.claim()).result == "not_due"
        assert ("POST", "/api/v2/reward-program/reward/claim") not in calls

    def test_claim_posts_once_and_keeps_no_transaction_hash(self):
        def handler(request):
            if request.method == "POST" and request.url.path.endswith("/reward/claim"):
                return httpx.Response(200, json={"txHash": TX})
            return _login_ok(request) or httpx.Response(200, json={"status": "awarded", "amount": 4})

        adapter, calls = _myst(handler)
        out = _run(adapter.claim())
        assert (out.result, out.amount, out.currency) == ("claimed", 4.0, "MYST")
        assert TX not in repr(out)
        assert calls.count(("POST", "/api/v2/reward-program/reward/claim")) == 1

    @pytest.mark.parametrize(
        ("answer", "after", "result"),
        [
            (httpx.Response(200, json={}), "claimed", "claimed"),  # no hash, but the provider says claimed
            (httpx.Response(204), "claimed", "claimed"),
            (httpx.Response(200, json={"success": False}), "awarded", "error"),  # no hash, still waiting
            (httpx.Response(204), "awarded", "error"),
            (httpx.Response(302, headers={"location": "/login"}), "claimed", "error"),  # a sign-in page
        ],
    )
    def test_only_a_hash_or_the_providers_own_claimed_counts(self, answer, after, result):
        posted = []

        def handler(request):
            if request.method == "POST" and request.url.path.endswith("/reward/claim"):
                posted.append(1)
                return answer
            status = after if posted else "awarded"
            return _login_ok(request) or httpx.Response(200, json={"status": status, "amount": 4})

        adapter, calls = _myst(handler)
        assert _run(adapter.claim()).result == result
        assert calls.count(("POST", "/api/v2/reward-program/reward/claim")) == 1

    def test_a_challenge_page_is_a_captcha_and_is_never_answered(self):
        page = "<html><div class='cf-turnstile'>Verify you are human</div></html>"

        def handler(request):
            if request.method == "POST" and request.url.path.endswith("/reward/claim"):
                return httpx.Response(403, text=page)
            return _login_ok(request) or httpx.Response(200, json={"status": "awarded", "amount": 4})

        adapter, calls = _myst(handler)
        assert _run(adapter.claim()).result == "captcha"
        assert calls.count(("POST", "/api/v2/reward-program/reward/claim")) == 1

    def test_a_challenge_header_is_a_captcha_even_on_a_200(self):
        def handler(request):
            return httpx.Response(200, headers={"cf-mitigated": "challenge"}, text="<html></html>")

        adapter, _ = _myst(handler)
        assert _run(adapter.status()).result == "captcha"

    def test_a_challenge_at_sign_in_is_a_captcha(self):
        adapter, _ = _myst(lambda request: httpx.Response(403, text="please complete the hCaptcha"))
        assert _run(adapter.status()).result == "captcha"

    def test_a_plain_503_is_an_outage_not_a_captcha(self):
        def handler(request):
            return _login_ok(request) or httpx.Response(503, text="Service Unavailable")

        adapter, _ = _myst(handler)
        out = _run(adapter.status())
        assert (out.result, out.detail) == ("error", "HTTP 503")

    def test_429_carries_retry_after(self):
        def handler(request):
            return _login_ok(request) or httpx.Response(429, headers={"retry-after": "120"})

        adapter, _ = _myst(handler)
        out = _run(adapter.status())
        assert (out.result, out.retry_after) == ("rate_limited", 120.0)

    def test_a_refused_login_is_auth(self):
        adapter, _ = _myst(lambda request: httpx.Response(401, json={"error": "bad credentials"}))
        assert _run(adapter.status()).result == "auth"
        adapter, _ = _myst(lambda request: httpx.Response(403, json={"error": "forbidden"}))
        assert _run(adapter.status()).result == "auth"

    def test_an_expired_token_is_refreshed_once(self):
        seen = {"n": 0}

        def handler(request):
            if request.url.path.endswith("/auth/refresh"):
                return httpx.Response(200, json={"accessToken": "b", "refreshToken": "r2"})
            if (ok := _login_ok(request)) is not None:
                return ok
            seen["n"] += 1
            if seen["n"] == 1:
                return httpx.Response(401)
            assert request.headers["authorization"] == "Bearer b"
            return httpx.Response(200, json={"status": "claimed"})

        adapter, _ = _myst(handler)
        assert _run(adapter.status()).result == "not_due"

    def test_detail_never_carries_the_providers_words(self):
        def handler(request):
            return _login_ok(request) or httpx.Response(500, text="wallet 0xabc owner me@example.org")

        adapter, _ = _myst(handler)
        assert _run(adapter.status()).detail == "HTTP 500"

    @pytest.mark.parametrize(
        ("body", "detail"),
        [
            ({"status": "pending"}, "not awarded"),
            ({"status": "awarded", "amount": 0}, "not awarded"),
            ({}, "not awarded"),
            ({"status": "Held: wallet 0xabc, ask me@example.org"}, "unknown status"),
            ({"status": "Suspended"}, "unknown status"),
        ],
    )
    def test_a_status_word_never_reaches_the_log(self, body, detail):
        def handler(request):
            return _login_ok(request) or httpx.Response(200, json=body)

        adapter, _ = _myst(handler)
        out = _run(adapter.claim())
        assert (out.result, out.detail) == ("not_due", detail)

    def test_a_redirect_on_the_status_read_is_an_error_not_a_status(self):
        def handler(request):
            if request.method == "POST" and request.url.path.endswith("/reward/claim"):
                return httpx.Response(200, json={"txHash": TX})
            return _login_ok(request) or httpx.Response(
                302, headers={"location": "/maintenance"}, json={"status": "claimed"}
            )

        adapter, calls = _myst(handler)
        out = _run(adapter.claim())
        assert (out.result, out.detail) == ("error", "HTTP 302")
        assert ("POST", "/api/v2/reward-program/reward/claim") not in calls

    def test_an_html_challenge_page_on_a_200_is_a_captcha(self):
        page = "<html><script src='/cdn-cgi/challenge-platform/x.js'></script>Verify you are human</html>"

        def handler(request):
            return _login_ok(request) or httpx.Response(200, headers={"content-type": "text/html"}, text=page)

        adapter, _ = _myst(handler)
        assert _run(adapter.status()).result == "captcha"
        # The sign-in too: a 200 challenge page there must not read as a broken login.
        adapter, _ = _myst(lambda request: httpx.Response(200, headers={"content-type": "text/html"}, text=page))
        assert _run(adapter.status()).result == "captcha"

    def test_a_plain_html_page_or_a_marker_in_json_is_no_captcha(self):
        def handler(request):
            return _login_ok(request) or httpx.Response(200, headers={"content-type": "text/html"}, text="<p>hi</p>")

        adapter, _ = _myst(handler)
        assert _run(adapter.status()).result == "error"
        adapter, _ = _myst(lambda request: _login_ok(request) or httpx.Response(200, json={"status": "captcha"}))
        assert _run(adapter.status()).detail == "unknown status"
        plain = httpx.Response(403, headers={"content-type": "text/html"}, text="<h1>Forbidden</h1>")
        assert not claim_adapters.is_challenge(plain)

    def test_retry_after_as_an_http_date(self):
        def resp(value):
            return httpx.Response(429, headers={"retry-after": value})

        soon = email.utils.format_datetime(datetime.now(UTC) + timedelta(seconds=600), usegmt=True)
        assert 590 < claim_adapters._retry_after(resp(soon)) <= 600
        past = email.utils.format_datetime(datetime.now(UTC) - timedelta(minutes=5), usegmt=True)
        assert claim_adapters._retry_after(resp(past)) is None
        assert claim_adapters._retry_after(resp("soon")) is None
        assert claim_adapters._retry_after(httpx.Response(429)) is None
        assert claim_adapters._retry_after(resp("120")) == 120.0

    def test_only_mysterium_has_an_adapter(self):
        assert set(CLAIM_ADAPTERS) == {"mysterium"}
        assert claim_adapters.build("mysterium", {}) is None
        assert claim_adapters.build("honeygain", {"honeygain_email": "a", "honeygain_password": "b"}) is None
        adapter = claim_adapters.build("mysterium", {"mysterium_email": "a", "mysterium_password": "b"})
        assert isinstance(adapter, MysteriumClaimAdapter)
        _run(adapter.close())


# ---------------------------------------------------------------------------
# Routes and roles, on a real database
# ---------------------------------------------------------------------------


@pytest.fixture
def tmp_db(tmp_path):
    with patch.object(database, "DB_DIR", tmp_path), patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"):
        asyncio.run(database.init_db())
        yield


class FakeAdapter:
    slug = "mysterium"

    def __init__(self, claim_result="claimed", status_result="due"):
        self.claim_result, self.status_result = claim_result, status_result
        self.claims = 0

    async def status(self):
        return claim_adapters.Outcome(self.status_result, amount=7.0, currency="MYST")

    async def claim(self):
        self.claims += 1
        if self.claim_result == "claimed":
            return claim_adapters.Outcome("claimed", amount=7.0, currency="MYST")
        return claim_adapters.Outcome(self.claim_result, detail="HTTP 403 challenge")

    async def close(self):
        return None


def _as(role):
    users = {
        "owner": {"uid": 1, "u": "admin", "r": "owner"},
        "writer": {"uid": 2, "u": "writer", "r": "writer"},
        "readonly": {"uid": 0, "u": "readonly", "r": "reader"},
    }
    return patch("app.main.auth.get_current_user", return_value=users[role])


CONFIG = {"mysterium_email": "demo@example.invalid", "mysterium_password": "invented"}
#: Auto-claim switched on for the login in CONFIG, as PUT /auto stores it.
AUTO_ON = {"auto_enabled": 1, "login_fp": login_fingerprint("mysterium", CONFIG)}
#: The real reader, before the ``api`` fixture replaces it.
_REAL_GET_CONFIG = database.get_config


@pytest.fixture
def api(tmp_db):
    from app import main
    from app.routers import claims as router

    adapter = FakeAdapter()
    in_use_set = frozenset({"honeygain", "mysterium", "teneo"})
    with (
        patch.object(router, "in_use", AsyncMock(return_value=set(in_use_set))),
        patch.object(main, "_eligibility", AsyncMock(return_value=main.Eligibility(in_use=in_use_set))),
        patch.object(router, "local_now", AsyncMock(return_value=datetime.now(UTC))),
        patch.object(router.database, "get_config", AsyncMock(return_value=CONFIG)),
        patch.object(router.claim_adapters, "build", lambda slug, config: adapter),
    ):
        yield TestClient(main.app, raise_server_exceptions=False), adapter


def _log(slug):
    return asyncio.run(database.get_claim_log(slug))


class TestRoutes:
    @pytest.mark.parametrize("role", ["owner", "writer", "readonly"])
    def test_every_reader_sees_only_the_services_in_use(self, api, role):
        client, _ = api
        with _as(role):
            res = client.get("/api/claims")
        assert res.status_code == 200
        slugs = [i["slug"] for i in res.json()["items"]]
        assert set(slugs) == {"honeygain", "mysterium", "teneo"}

    def test_honeygain_opens_its_own_dashboard_and_is_still_due(self, api):
        client, adapter = api
        with _as("writer"):
            res = client.post("/api/claims/honeygain/claim")
            assert res.json() == {
                "slug": "honeygain",
                "manual": "open",
                "url": "https://dashboard.honeygain.com/",
                "claim": "dashboard",
                "how": "Open the Honeygain dashboard and press Open Lucky Pot.",
            }
            row = next(i for i in client.get("/api/claims").json()["items"] if i["slug"] == "honeygain")
        assert row["due"] is True and row["opened_at"]
        assert row["auto"]["reason"] == "forbidden" and "method not established" in row["auto"]["clause"]
        assert adapter.claims == 0
        assert _log("honeygain")[0]["result"] == "opened"

    def test_i_claimed_it_closes_the_window(self, api):
        client, _ = api
        with _as("writer"):
            assert client.post("/api/claims/teneo/mark", json={"result": "claimed"}).status_code == 200
            row = next(i for i in client.get("/api/claims").json()["items"] if i["slug"] == "teneo")
            assert client.post("/api/claims/teneo/mark", json={"result": "later"}).status_code == 400
        assert row["state"] == "done" and row["next_window_at"]

    def test_a_writer_cannot_claim_with_the_owners_login(self, api):
        client, adapter = api
        with _as("writer"):
            res = client.post("/api/claims/mysterium/claim")
        assert res.status_code == 403 and adapter.claims == 0

    def test_a_reader_cannot_claim_at_all(self, api):
        client, adapter = api
        with _as("readonly"):
            assert client.post("/api/claims/honeygain/claim").status_code == 403
            assert client.post("/api/claims/teneo/mark", json={"result": "claimed"}).status_code == 403

    def test_the_owner_claims_mysterium_and_the_reminder_closes(self, api):
        from app.routers import claims as router

        client, adapter = api
        # One fixed clock for the route, the reminders and the assertion: a
        # claim just before midnight on the 1st must not be checked after it.
        with (
            _as("owner"),
            patch.object(router, "_now", Clock(NOW)),
            patch.object(router, "local_now", AsyncMock(return_value=NOW)),
        ):
            res = client.post("/api/claims/mysterium/claim")
            assert res.json()["result"] == "claimed" and res.json()["amount"] == 7.0
            again = client.post("/api/claims/mysterium/claim")
        assert again.status_code == 409 and adapter.claims == 1
        entry = _log("mysterium")[0]
        assert (entry["trigger"], entry["result"], entry["amount"], entry["currency"]) == (
            "manual",
            "claimed",
            7.0,
            "MYST",
        )
        state = asyncio.run(database.get_obligation_state())[("mysterium", "claim-monthly-rewards-pool")]
        assert NOW.date().replace(day=1).isoformat() in state["done_for"]

    def test_a_captcha_on_a_manual_claim_pauses_auto_claim(self, api):
        client, adapter = api
        adapter.claim_result = "captcha"
        asyncio.run(database.set_claim_state("mysterium", **AUTO_ON))
        with _as("owner"):
            assert client.post("/api/claims/mysterium/claim").json()["result"] == "captcha"
            row = next(i for i in client.get("/api/claims").json()["items"] if i["slug"] == "mysterium")
            assert client.post("/api/claims/mysterium/claim").status_code == 409
        assert row["state"] == "needs_you" and row["auto"]["paused"] == "captcha"
        assert adapter.claims == 1

    def test_check_now_is_owner_only_and_reads_once_in_five_minutes(self, api):
        client, adapter = api
        calls = []

        async def status():
            calls.append(1)
            return claim_adapters.Outcome("due", amount=3.0, currency="MYST")

        adapter.status = status
        with _as("writer"):
            assert client.post("/api/claims/mysterium/check").status_code == 403
        with _as("owner"):
            first = client.post("/api/claims/mysterium/check").json()
            client.post("/api/claims/mysterium/check")
        assert first["due"] is True and first["amount"] == 3.0 and len(calls) == 1

    @pytest.mark.parametrize("role", ["writer", "owner"])
    def test_nobody_can_mark_a_reward_cashpilotclub_claims_itself(self, api, role):
        client, _ = api
        with _as(role):
            assert client.post("/api/claims/mysterium/mark", json={"result": "skipped"}).status_code == 409
            row = next(i for i in client.get("/api/claims").json()["items"] if i["slug"] == "mysterium")
        assert row["state"] != "done" and _log("mysterium") == []

    def test_a_failed_call_holds_off_check_and_claim_for_its_retry_after(self, api):
        client, adapter = api
        calls = []

        async def status():
            calls.append(1)
            return claim_adapters.Outcome("rate_limited", detail="HTTP 429", retry_after=600)

        adapter.status = status
        with _as("owner"):
            client.post("/api/claims/mysterium/check")
            client.post("/api/claims/mysterium/check")
            refused = client.post("/api/claims/mysterium/claim")
        assert len(calls) == 1 and adapter.claims == 0
        assert refused.status_code == 409
        state = asyncio.run(database.get_claim_state())["mysterium"]
        held = datetime.fromisoformat(state["hold_until"]) - datetime.now(UTC)
        assert timedelta(minutes=9) < held <= timedelta(minutes=10)

    @pytest.mark.parametrize(
        ("meanwhile", "key"),
        [
            ("claimed", "claims.api.not_due"),
            ("held", "claims.api.wait"),
            ("paused", "claims.api.paused"),
        ],
    )
    def test_a_claim_reads_the_state_again_inside_the_lock(self, api, meanwhile, key):
        """The job may claim, be told to wait or pause while the checks before the lock await."""
        from app.i18n import t
        from app.routers import claims as router

        client, adapter = api
        asyncio.run(database.set_claim_state("mysterium", **AUTO_ON))
        original_locked_state = router._locked_state

        async def locked_state(slug, *, window):
            if meanwhile == "claimed":
                await router.record(slug, "claimed", trigger="auto", amount=7.0, currency="MYST")
            elif meanwhile == "held":
                await database.set_claim_state(slug, hold_until=(datetime.now(UTC) + timedelta(hours=1)).isoformat())
            else:
                await database.set_claim_state(slug, paused="captcha")
            return await original_locked_state(slug, window=window)

        with _as("owner"), patch.object(router, "_locked_state", locked_state):
            res = client.post("/api/claims/mysterium/claim")
        assert res.status_code == 409 and res.json()["detail"] == t(key)
        assert adapter.claims == 0

    def test_the_claim_is_written_before_the_lock_is_released(self, api):
        from app.routers import claims as router

        client, adapter = api
        adapter.claim_result = "captcha"
        asyncio.run(database.set_claim_state("mysterium", **AUTO_ON))
        seen = []
        real_record, real_pause_on = router.record, router.pause_on

        async def record(*args, **kwargs):
            seen.append(("record", router.claim_lock.locked()))
            await real_record(*args, **kwargs)

        async def pause_on(*args, **kwargs):
            seen.append(("pause_on", router.claim_lock.locked()))
            await real_pause_on(*args, **kwargs)

        with _as("owner"), patch.object(router, "record", record), patch.object(router, "pause_on", pause_on):
            client.post("/api/claims/mysterium/claim")
            client.post("/api/claims/mysterium/check")
        assert seen == [("record", True), ("pause_on", True)]
        assert asyncio.run(database.get_claim_state())["mysterium"]["paused"] == "captcha"

    def test_check_now_inside_the_lock_keeps_a_read_the_job_just_made(self, api):
        from app.routers import claims as router

        client, adapter = api
        calls = []

        async def status():
            calls.append(1)
            return claim_adapters.Outcome("due", amount=3.0, currency="MYST")

        adapter.status = status
        original_locked_state = router._locked_state

        async def locked_state(slug, *, window):
            # The job read the status while this request waited for the lock.
            await database.set_claim_state(
                slug, status_due=0, status_at=datetime.now(UTC).isoformat(), status_fp=AUTO_ON["login_fp"]
            )
            return await original_locked_state(slug, window=window)

        with _as("owner"), patch.object(router, "_locked_state", locked_state):
            res = client.post("/api/claims/mysterium/check")
        assert res.status_code == 200 and calls == [] and res.json()["due"] is False

    def test_check_now_is_refused_when_auto_claim_paused_while_it_waited(self, api):
        from app.routers import claims as router

        client, adapter = api
        calls = []

        async def status():
            calls.append(1)
            return claim_adapters.Outcome("due", amount=3.0, currency="MYST")

        adapter.status = status
        asyncio.run(database.set_claim_state("mysterium", **AUTO_ON))
        original_locked_state = router._locked_state

        async def locked_state(slug, *, window):
            await database.set_claim_state(slug, paused="auth")
            return await original_locked_state(slug, window=window)

        with _as("owner"), patch.object(router, "_locked_state", locked_state):
            assert client.post("/api/claims/mysterium/check").status_code == 409
        assert calls == []

    def test_the_log_is_for_readers_and_unknown_slugs_404(self, api):
        client, _ = api
        with _as("writer"):
            client.post("/api/claims/teneo/mark", json={"result": "skipped"})
        with _as("readonly"):
            assert client.get("/api/claims/teneo/log").json()["entries"][0]["result"] == "skipped"
            assert client.get("/api/claims/repocket/log").status_code == 404
            assert client.post("/api/claims/repocket/mark", json={"result": "claimed"}).status_code == 403
        with _as("writer"):
            assert client.post("/api/claims/repocket/mark", json={"result": "claimed"}).status_code == 404


@pytest.mark.usefixtures("tmp_db")
def test_the_claim_log_is_purged_with_the_earnings():
    old = (datetime.now(UTC) - timedelta(days=database.RETENTION_DAYS + 1)).isoformat()
    asyncio.run(database.add_claim_log("acme", at=old, trigger="user", result="claimed"))
    asyncio.run(database.add_claim_log("acme", at=datetime.now(UTC).isoformat(), trigger="user", result="claimed"))
    asyncio.run(database.purge_old_data())
    assert len(_log("acme")) == 1


@pytest.mark.usefixtures("tmp_db")
def test_a_row_from_a_clock_that_ran_ahead_does_not_hide_the_real_claim():
    now = datetime.now(UTC)
    asyncio.run(
        database.add_claim_log("acme", at=(now + timedelta(days=1)).isoformat(), trigger="user", result="skipped")
    )
    asyncio.run(
        database.add_claim_log("acme", at=(now - timedelta(hours=1)).isoformat(), trigger="user", result="claimed")
    )
    marks = asyncio.run(database.get_claim_marks(before=(now + claims.CLOCK_SKEW).isoformat()))["acme"]
    assert marks["last_satisfied"] == (now - timedelta(hours=1)).isoformat()
    assert marks["last"]["result"] == "claimed"


@pytest.mark.usefixtures("tmp_db")
def test_claim_state_refuses_unknown_columns():
    with pytest.raises(ValueError):
        asyncio.run(database.set_claim_state("acme", auto_enabled=1, password="x"))


# ---------------------------------------------------------------------------
# Auto-claim: the switch, Resume and the job, on a fake clock
# ---------------------------------------------------------------------------


class Clock:
    """router._now, moved by hand."""

    def __init__(self, at):
        self.at = at

    def __call__(self):
        return self.at


@pytest.fixture
def auto(api):
    from app.routers import claims as router

    client, adapter = api
    clock = Clock(NOW)
    pushed = AsyncMock(return_value=True)
    with (
        patch.object(router, "_now", clock),
        patch.object(router, "push", pushed),
        # A fresh lock on each test's loop: a lock that once waited is bound to that loop.
        patch.object(router, "claim_lock", asyncio.Lock()),
    ):
        yield client, adapter, clock, pushed


def _tick(seed=1):
    from app.routers import claims as router

    asyncio.run(router.claims_tick(rng=random.Random(seed)))


def _state(slug="mysterium"):
    return asyncio.run(database.get_claim_state()).get(slug) or {}


def _audit():
    return [(e["action"], e["target"]) for e in asyncio.run(database.get_audit_events())]


def _switch(client, enabled, role="owner", slug="mysterium"):
    with _as(role):
        return client.put(f"/api/claims/{slug}/auto", json={"enabled": enabled})


def _at(key, slug="mysterium"):
    return datetime.fromisoformat(_state(slug)[key])


class TestAutoSwitch:
    @pytest.mark.parametrize("role", ["writer", "readonly"])
    def test_only_the_owner_can_switch_it(self, auto, role):
        client, *_ = auto
        assert _switch(client, True, role).status_code == 403
        assert not _state().get("auto_enabled")

    def test_refused_where_it_is_not_offered(self, auto):
        client, *_ = auto
        res = _switch(client, True, slug="honeygain")
        assert res.status_code == 409 and "forbid" in res.json()["detail"]
        from app.routers import claims as router

        with patch.object(router.database, "get_config", AsyncMock(return_value={})):
            res = _switch(client, True)
        assert res.status_code == 409 and "Settings" in res.json()["detail"]
        assert not _state().get("auto_enabled") and not _state("honeygain").get("auto_enabled")

    def test_enabled_must_be_a_real_boolean(self, auto):
        client, *_ = auto
        assert _switch(client, "yes").status_code == 422

    def test_on_starts_clean_and_off_stops_it_each_with_an_audit_row(self, auto):
        client, *_ = auto
        asyncio.run(database.set_claim_state("mysterium", paused="captcha", failures=2, posts=3))
        res = _switch(client, True)
        assert res.status_code == 200 and res.json()["auto"]["enabled"] is True
        state = _state()
        assert (state["auto_enabled"], state["enabled_by"], state["paused"], state["failures"], state["posts"]) == (
            1,
            1,
            None,
            0,
            0,
        )
        assert _at("next_attempt_at") == NOW
        assert _switch(client, True).status_code == 200  # no change, no second row
        assert _switch(client, False).json()["auto"]["enabled"] is False
        assert (_state()["auto_enabled"], _state()["next_attempt_at"]) == (0, None)
        assert _audit() == [("reward_auto_off", "mysterium"), ("reward_auto_on", "mysterium")]


class TestAutoTick:
    def test_nothing_happens_until_the_owner_switches_it_on(self, auto):
        _, adapter, _, pushed = auto
        _tick()
        assert adapter.claims == 0 and _log("mysterium") == [] and not pushed.called

    def test_a_tick_claims_once_and_a_second_in_the_window_does_nothing(self, auto):
        client, adapter, clock, pushed = auto
        _switch(client, True)
        _tick()
        assert adapter.claims == 1
        entry = _log("mysterium")[0]
        assert (entry["trigger"], entry["result"], entry["amount"]) == ("auto", "claimed", 7.0)
        opens = datetime(2027, 1, 1, tzinfo=UTC)
        assert opens + timedelta(minutes=15) <= _at("next_attempt_at") <= opens + timedelta(hours=6)
        assert pushed.await_count == 1
        kind, subject, title, body, _ = pushed.await_args.args
        assert (kind, subject) == ("claim", "mysterium:claimed") and "7" not in title + body
        # Even when told to try again at once, a claimed window is never claimed twice.
        asyncio.run(database.set_claim_state("mysterium", next_attempt_at=None))
        clock.at = NOW + timedelta(days=3)
        _tick()
        assert adapter.claims == 1 and len(_log("mysterium")) == 1
        assert _at("next_attempt_at") >= opens + timedelta(minutes=15)

    def test_not_due_rechecks_in_about_six_hours_and_claims_nothing(self, auto):
        client, adapter, clock, _ = auto
        adapter.status_result = "not_due"
        _switch(client, True)
        _tick()
        assert adapter.claims == 0 and _log("mysterium") == []
        at = _at("next_attempt_at")
        assert NOW + timedelta(hours=6) <= at <= NOW + timedelta(hours=7)
        clock.at = NOW + timedelta(hours=5, minutes=59)
        adapter.status_result = "due"
        _tick()
        assert adapter.claims == 0
        clock.at = at
        _tick()
        assert adapter.claims == 1

    def test_rate_limited_backs_off_and_honours_retry_after(self, auto):
        client, adapter, clock, _ = auto

        async def claim():
            adapter.claims += 1
            return claim_adapters.Outcome("rate_limited", detail="HTTP 429", retry_after=7200)

        adapter.claim = claim
        _switch(client, True)
        _tick()
        state = _state()
        assert (state["failures"], state["posts"], state["paused"]) == (1, 1, None)
        at = _at("next_attempt_at")
        assert NOW + timedelta(hours=2) <= at <= NOW + timedelta(hours=2, minutes=10)
        clock.at = NOW + timedelta(hours=1)
        _tick()
        assert adapter.claims == 1
        clock.at = at
        _tick()
        assert adapter.claims == 2 and _state()["failures"] == 2

    def test_a_captcha_pauses_and_pushes_never_retries_and_resume_clears_it(self, auto):
        client, adapter, clock, pushed = auto
        adapter.claim_result = "captcha"
        _switch(client, True)
        _tick()
        state = _state()
        assert (state["paused"], state["next_attempt_at"]) == ("captcha", None)
        kind, subject, title, body, _ = pushed.await_args.args
        assert (kind, subject) == ("claim", "mysterium:captcha")
        assert "needs you" in title and "captcha" in body and "Resume" in body
        assert "https://" in body and "HTTP" not in body
        with _as("owner"):
            row = next(i for i in client.get("/api/claims").json()["items"] if i["slug"] == "mysterium")
        assert row["state"] == "needs_you" and row["auto"]["paused"] == "captcha"
        clock.at = NOW + timedelta(days=2)
        _tick()
        _tick()
        assert adapter.claims == 1 and pushed.await_count == 1
        with _as("writer"):
            assert client.post("/api/claims/mysterium/resume").status_code == 403
        with _as("owner"):
            res = client.post("/api/claims/mysterium/resume")
            assert res.status_code == 200 and res.json()["auto"]["paused"] is None
            assert client.post("/api/claims/mysterium/resume").status_code == 409
        state = _state()
        assert (state["paused"], state["failures"], state["posts"], state["notify_pending"]) == (None, 0, 0, None)
        assert _at("next_attempt_at") == clock.at
        assert ("reward_auto_resume", "mysterium") in _audit()
        adapter.claim_result = "claimed"
        _tick()
        assert adapter.claims == 2 and _log("mysterium")[0]["result"] == "claimed"

    def test_resume_keeps_the_wait_the_provider_asked_for(self, auto):
        client, adapter, clock, _ = auto
        reads = {"n": 0}
        real_status = adapter.status

        async def status():
            reads["n"] += 1
            return await real_status()

        async def claim():
            adapter.claims += 1
            return claim_adapters.Outcome("rate_limited", detail="HTTP 429", retry_after=21600)

        adapter.status, adapter.claim = status, claim
        _switch(client, True)
        # Two claim requests already went out in this window: the third pauses.
        asyncio.run(database.set_claim_state("mysterium", posts=2, posts_window=claims.window_key(MONTH, NOW, None)))
        _tick()
        assert (_state()["paused"], adapter.claims) == ("failures", 1)
        held = _at("hold_until")
        assert held == NOW + timedelta(hours=6)
        clock.at = NOW + timedelta(minutes=10)
        with _as("owner"):
            res = client.post("/api/claims/mysterium/resume")
        assert res.status_code == 200 and res.json()["auto"]["paused"] is None
        # The page names the provider's time, not "within 30 minutes".
        assert res.json()["auto"]["next_attempt_at"] == held.isoformat()
        assert _at("hold_until") == held
        reads["n"] = 0
        clock.at = NOW + timedelta(hours=5)
        _tick()
        assert (reads["n"], adapter.claims) == (0, 1)
        clock.at = held + timedelta(seconds=1)
        _tick()
        assert (reads["n"], adapter.claims) == (1, 2)

    def test_a_next_try_from_a_clock_that_ran_ahead_does_not_stop_the_job(self, auto):
        client, adapter, _, _ = auto
        _switch(client, True)
        # Claimed under a clock that read March 2027; the clock is now right.
        ahead = claims.next_attempt(MONTH, "claimed", now=datetime(2027, 3, 5, tzinfo=UTC), rng=random.Random(1))
        asyncio.run(database.set_claim_state("mysterium", next_attempt_at=ahead.isoformat()))
        _tick()
        assert adapter.claims == 1 and _log("mysterium")[0]["result"] == "claimed"

    def test_a_next_try_this_month_still_waits(self, auto):
        client, adapter, _, _ = auto
        _switch(client, True)
        asyncio.run(database.set_claim_state("mysterium", next_attempt_at=(NOW + timedelta(days=20)).isoformat()))
        _tick()
        assert adapter.claims == 0

    def test_switched_off_during_the_status_read_sends_no_claim(self, auto):
        client, adapter, _, _ = auto
        real_status = adapter.status

        async def status():
            # The owner turns the switch off while the provider answers.
            await database.set_claim_state("mysterium", auto_enabled=0)
            return await real_status()

        adapter.status = status
        _switch(client, True)
        _tick()
        assert adapter.claims == 0 and _log("mysterium") == []

    def test_a_push_no_target_took_is_sent_again_on_the_next_tick(self, auto):
        client, adapter, clock, _ = auto
        from app import main
        from app.routers import claims as router

        adapter.claim_result = "captcha"
        send = AsyncMock(return_value=0)
        with (
            patch.object(router, "push", main._push_alert),
            patch.object(main.notify, "send", send),
            patch.object(main.notify, "is_enabled", return_value=True),
            patch.object(main.notify_prefs, "_current", main.notify_prefs.defaults()),
            patch.object(main, "_obligations_now", AsyncMock(return_value=datetime(2026, 12, 9, 12, tzinfo=UTC))),
        ):
            _switch(client, True)
            _tick()
            assert send.await_count == 1 and _state()["paused"] == "captcha"
            # No target took it: kept, and the alert row is gone so nothing dedupes it.
            assert _state()["notify_pending"] == "captcha"
            send.return_value = 1
            clock.at = NOW + timedelta(minutes=30)
            _tick()
            assert send.await_count == 2 and _state()["notify_pending"] is None
            assert "captcha" in send.await_args.args[1]
            clock.at = NOW + timedelta(hours=3)
            _tick()
            assert send.await_count == 2 and adapter.claims == 1

    def test_quiet_hours_hold_a_claim_push_until_they_end(self, auto):
        client, adapter, clock, _ = auto
        from app import main
        from app.routers import claims as router

        send = AsyncMock(return_value=1)
        local = AsyncMock(return_value=datetime(2026, 12, 9, 2, tzinfo=UTC))
        with (
            patch.object(router, "push", main._push_alert),
            patch.object(main.notify, "send", send),
            patch.object(main.notify, "is_enabled", return_value=True),
            # Quiet hours 21:00-09:00 and "Urgent problems only": a claim is no problem.
            patch.object(
                main.notify_prefs,
                "_current",
                main.notify_prefs.normalize(
                    {
                        "quiet": {
                            "on": True,
                            "from": "21:00",
                            "to": "09:00",
                            "days": list(range(7)),
                            "let_through": "urgent",
                        }
                    }
                ),
            ),  # fmt: skip
            patch.object(main, "_obligations_now", local),
        ):
            _switch(client, True)
            _tick()
            assert adapter.claims == 1 and send.await_count == 0
            assert _state()["notify_pending"] == "claimed"
            clock.at = NOW + timedelta(minutes=30)
            _tick()
            assert send.await_count == 0
            local.return_value = datetime(2026, 12, 9, 9, 30, tzinfo=UTC)
            clock.at = NOW + timedelta(hours=7)
            _tick()
            assert send.await_count == 1 and _state()["notify_pending"] is None
            assert adapter.claims == 1

    def test_the_owners_bell_lists_a_pause_until_resume(self, auto):
        client, adapter, _, pushed = auto
        adapter.claim_result = "captcha"
        pushed.return_value = False
        _switch(client, True)
        _tick()

        def bell(role):
            with _as(role):
                alerts = client.get("/api/collector-alerts").json()["alerts"]
            return [a for a in alerts if a.get("kind") == "reminder" and a.get("category") == "claim"]

        (entry,) = bell("owner")
        assert entry["slug"] == "mysterium" and "captcha" in entry["error"] and entry["url"].startswith("https://")
        assert bell("writer") == []
        with _as("owner"):
            assert client.post("/api/claims/mysterium/resume").status_code == 200
        assert bell("owner") == []

    def test_a_refused_login_pauses_with_auth(self, auto):
        client, adapter, _, pushed = auto
        adapter.claim_result = "auth"
        _switch(client, True)
        _tick()
        assert (_state()["paused"], _state()["next_attempt_at"]) == ("auth", None)
        assert pushed.await_args.args[1] == "mysterium:auth" and "login" in pushed.await_args.args[3]

    def test_three_failed_claims_in_a_window_pause_with_failures(self, auto):
        client, adapter, clock, pushed = auto
        adapter.claim_result = "error"
        _switch(client, True)
        for _ in range(3):
            _tick()
            state = _state()
            if state["next_attempt_at"]:
                clock.at = datetime.fromisoformat(state["next_attempt_at"]) + timedelta(seconds=1)
        state = _state()
        assert adapter.claims == 3
        assert (state["paused"], state["posts"], state["next_attempt_at"]) == ("failures", 3, None)
        assert [c.args[1] for c in pushed.await_args_list] == ["mysterium:failures"]
        clock.at += timedelta(days=1)
        _tick()
        assert adapter.claims == 3

    def test_a_failed_status_read_backs_off_without_counting_a_claim(self, auto):
        client, adapter, _, _ = auto
        adapter.status_result = "error"
        _switch(client, True)
        _tick()
        state = _state()
        assert adapter.claims == 0 and (state["posts"], state["failures"], state["paused"]) == (0, 1, None)
        assert _log("mysterium")[0]["result"] == "error"

    def test_stale_consent_turns_auto_off_when_it_is_no_longer_offered(self, auto):
        client, adapter, _, _ = auto
        from app.routers import claims as router

        _switch(client, True)
        with patch.object(router.database, "get_config", AsyncMock(return_value={})):
            _tick()
            _tick()
        assert adapter.claims == 0
        assert (_state()["auto_enabled"], _state()["next_attempt_at"]) == (0, None)
        entry = _log("mysterium")[0]
        assert (entry["trigger"], entry["result"], entry["detail"]) == ("system", "turned_off", "no_credentials")
        assert _audit().count(("reward_auto_off", "mysterium")) == 1
        # The login is back: still off until the owner says yes again.
        _tick()
        assert adapter.claims == 0 and _state()["auto_enabled"] == 0

    def test_a_switch_with_no_login_fingerprint_needs_a_fresh_yes(self, auto):
        _, adapter, _, _ = auto
        asyncio.run(database.set_claim_state("mysterium", auto_enabled=1, next_attempt_at=NOW.isoformat()))
        _tick()
        assert adapter.claims == 0 and _state()["auto_enabled"] == 0
        assert _log("mysterium")[0]["detail"] == "login_changed"

    def test_another_login_saved_outside_settings_ends_consent_at_the_next_tick(self, auto):
        client, adapter, _, _ = auto
        from app.routers import claims as router

        _switch(client, True)
        assert _state()["login_fp"] == AUTO_ON["login_fp"]
        router.database.get_config.return_value = {**CONFIG, "mysterium_email": "other@example.invalid"}
        _tick()
        assert adapter.claims == 0 and (_state()["auto_enabled"], _state()["next_attempt_at"]) == (0, None)
        entry = _log("mysterium")[0]
        assert (entry["trigger"], entry["result"], entry["detail"]) == ("system", "turned_off", "login_changed")
        assert _audit().count(("reward_auto_off", "mysterium")) == 1

    def test_the_job_checks_the_login_again_inside_the_lock(self, auto):
        """Settings may change the login after the tick listed the service."""
        client, adapter, _, _ = auto
        from app.routers import claims as router

        _switch(client, True)
        statuses = []
        real_status, real_items = adapter.status, router.items

        async def status():
            statuses.append(1)
            return await real_status()

        async def items(locale=None):
            rows = await real_items(locale)
            router.database.get_config.return_value = {**CONFIG, "mysterium_email": "other@example.invalid"}
            return rows

        adapter.status = status
        with patch.object(router, "items", items):
            _tick()
        assert statuses == [] and adapter.claims == 0 and _state()["auto_enabled"] == 0
        assert _log("mysterium")[0]["detail"] == "login_changed"

    def test_a_login_changed_during_the_status_read_sends_no_claim(self, auto):
        client, adapter, _, _ = auto
        from app.routers import claims as router

        real_status = adapter.status

        async def status():
            router.database.get_config.return_value = {**CONFIG, "mysterium_email": "other@example.invalid"}
            return await real_status()

        adapter.status = status
        _switch(client, True)
        _tick()
        assert adapter.claims == 0 and _state()["auto_enabled"] == 0
        assert [e["result"] for e in _log("mysterium")] == ["turned_off"]

    def test_a_service_no_longer_listed_loses_its_consent_too(self, auto):
        client, *_ = auto
        from app.routers import claims as router

        _switch(client, True)
        with patch.object(router, "in_use", AsyncMock(return_value={"honeygain"})):
            _tick()
        assert _state()["auto_enabled"] == 0 and _log("mysterium")[0]["detail"] == "not_listed"

    def test_a_manual_owner_claim_clears_a_stored_captcha_pause(self, auto):
        client, adapter, _, _ = auto
        # The owner switched auto-claim off after the captcha, then claimed by hand.
        asyncio.run(database.set_claim_state("mysterium", auto_enabled=0, paused="captcha", failures=2))
        with _as("owner"):
            assert client.post("/api/claims/mysterium/claim").json()["result"] == "claimed"
        assert (_state()["paused"], _state()["failures"]) == (None, 0)

    def test_one_claim_at_a_time_and_one_failing_service_stops_no_other(self, auto):
        client, adapter, _, _ = auto
        from app.routers import claims as router

        running = {"now": 0, "most": 0}

        async def claim():
            running["now"] += 1
            running["most"] = max(running["most"], running["now"])
            await asyncio.sleep(0.01)
            running["now"] -= 1
            adapter.claims += 1
            return claim_adapters.Outcome("claimed", amount=7.0, currency="MYST")

        adapter.claim = claim
        _switch(client, True)
        rows = asyncio.run(router.items())
        mysterium = next(r for r in rows if r.slug == "mysterium")
        broken = dataclasses.replace(next(r for r in rows if r.slug == "honeygain"), auto={"enabled": True})
        config = {**CONFIG, "honeygain_email": "demo@example.invalid", "honeygain_password": "invented"}
        router.database.get_config.return_value = config
        asyncio.run(
            database.set_claim_state("honeygain", auto_enabled=1, login_fp=login_fingerprint("honeygain", config))
        )
        real = router.run_adapter

        async def run_adapter(slug, action, config=None):
            if slug == "honeygain":
                raise RuntimeError("secret provider text")
            return await real(slug, action, config)

        async def two_ticks():
            await asyncio.gather(router.claims_tick(rng=random.Random(1)), router.claims_tick(rng=random.Random(2)))

        with (
            patch.object(router, "items", AsyncMock(return_value=[broken, mysterium])),
            patch.object(router, "run_adapter", run_adapter),
        ):
            asyncio.run(two_ticks())
        assert adapter.claims == 1 and running["most"] == 1
        # The broken one backs off like a failed call instead of retrying every tick.
        assert _state("honeygain")["failures"] == 1
        assert _at("next_attempt_at", "honeygain") >= NOW + timedelta(minutes=30)


class TestConsentFollowsTheLogin:
    """Settings saves and clears end consent at once when the login is no longer the one agreed to."""

    @pytest.fixture
    def settings(self, auto):
        client, adapter, _, _ = auto
        with patch.object(database, "get_config", _REAL_GET_CONFIG):
            asyncio.run(database.set_config_bulk(CONFIG))
            assert _switch(client, True).json()["auto"]["enabled"] is True
            yield client, adapter

    @staticmethod
    def _save(client, data):
        with _as("owner"):
            res = client.post("/api/config", json={"data": data})
        assert res.status_code == 200

    def test_clear_then_save_another_account_before_a_tick_claims_nothing(self, settings):
        client, adapter = settings
        with _as("owner"):
            assert client.delete("/api/config/mysterium").status_code == 200
        assert _state()["auto_enabled"] == 0
        self._save(client, {"mysterium_email": "other@example.invalid", "mysterium_password": "x"})
        _tick()
        assert adapter.claims == 0 and _state()["auto_enabled"] == 0
        assert [(e["trigger"], e["result"], e["detail"]) for e in _log("mysterium")] == [
            ("system", "turned_off", "no_credentials")
        ]

    def test_saving_another_account_ends_consent_on_save(self, settings):
        client, adapter = settings
        self._save(client, {"mysterium_email": "Other@example.invalid"})
        assert (_state()["auto_enabled"], _state()["next_attempt_at"]) == (0, None)
        assert _log("mysterium")[0]["detail"] == "login_changed"
        _tick()
        assert adapter.claims == 0

    def test_a_new_password_for_the_same_account_keeps_it_on(self, settings):
        client, adapter = settings
        self._save(client, {"mysterium_email": " Demo@Example.invalid ", "mysterium_password": "changed"})
        assert _state()["auto_enabled"] == 1 and _log("mysterium") == []
        _tick()
        assert adapter.claims == 1

    def test_a_failed_recheck_never_fails_the_save(self, settings):
        client, _ = settings
        from app.routers import claims as router

        with patch.object(router, "recheck_consent", AsyncMock(side_effect=RuntimeError("db locked"))):
            self._save(client, {"mysterium_email": "other@example.invalid"})
            with _as("owner"):
                assert client.delete("/api/config/mysterium").status_code == 200

    def test_the_fingerprint_is_the_identity_only(self):
        fp = login_fingerprint("mysterium", CONFIG)
        assert fp == login_fingerprint("mysterium", {**CONFIG, "mysterium_password": "other"})
        assert fp != login_fingerprint("mysterium", {**CONFIG, "mysterium_email": "x@example.invalid"})
        assert login_fingerprint("mysterium", {"mysterium_email": "a@b.c"}) is None
        assert CONFIG["mysterium_password"] not in fp and CONFIG["mysterium_email"] not in fp


# ---------------------------------------------------------------------------
# Review fixes: bounds, counts, consent races and account scoping
# ---------------------------------------------------------------------------

OTHER = {**CONFIG, "mysterium_email": "other@example.invalid"}


class TestAdapterBounds:
    def test_retry_after_is_bounded_and_never_infinite(self):
        def resp(value):
            return httpx.Response(429, headers={"retry-after": value})

        assert claim_adapters._retry_after(resp("99999999999999999999")) == claims.RETRY_AFTER_MAX.total_seconds()
        assert claim_adapters._retry_after(resp("inf")) is None
        assert claim_adapters._retry_after(resp("nan")) is None
        assert claim_adapters._retry_after(resp("120")) == 120.0

    @pytest.mark.parametrize("amount", ["Infinity", "NaN", -3, 10**400, "lots"])
    def test_an_amount_no_log_can_keep_is_no_reason_to_claim(self, amount):
        def handler(request):
            return _login_ok(request) or httpx.Response(
                200,
                content=json.dumps({"status": "awarded", "amount": amount}),
                headers={"content-type": "application/json"},
            )

        adapter, calls = _myst(handler)
        out = _run(adapter.claim())
        assert (out.result, out.detail, out.amount) == ("error", "unexpected answer", None)
        assert ("POST", "/api/v2/reward-program/reward/claim") not in calls

    @pytest.mark.parametrize(
        ("confirm", "result", "retry_after"),
        [
            (httpx.Response(403, text="please complete the hCaptcha"), "captcha", None),
            (httpx.Response(429, headers={"retry-after": "7200"}), "rate_limited", 7200.0),
        ],
    )
    def test_a_failed_confirmation_read_keeps_its_own_outcome(self, confirm, result, retry_after):
        posted = []

        def handler(request):
            if request.method == "POST" and request.url.path.endswith("/reward/claim"):
                posted.append(1)
                return httpx.Response(204)
            if posted and request.url.path.endswith("/reward-program/reward"):
                return confirm
            return _login_ok(request) or httpx.Response(200, json={"status": "awarded", "amount": 4})

        adapter, _ = _myst(handler)
        out = _run(adapter.claim())
        assert (out.result, out.retry_after) == (result, retry_after)

    def test_the_post_after_a_refreshed_token_counts_too(self):
        def handler(request):
            if request.url.path.endswith("/auth/refresh"):
                return httpx.Response(200, json={"accessToken": "b", "refreshToken": "r2"})
            if request.method == "POST" and request.url.path.endswith("/reward/claim"):
                if request.headers["authorization"] != "Bearer b":
                    return httpx.Response(401)
                return httpx.Response(503)
            return _login_ok(request) or httpx.Response(200, json={"status": "awarded", "amount": 4})

        adapter, calls = _myst(handler)
        out = _run(adapter.claim())
        assert (out.result, out.posts) == ("error", 2)
        assert calls.count(("POST", "/api/v2/reward-program/reward/claim")) == 2
        adapter, _ = _myst(lambda request: _login_ok(request) or httpx.Response(200, json={"status": "pending"}))
        assert _run(adapter.claim()).posts == 0


class TestProviderWaits:
    def test_a_two_day_retry_after_holds_two_days_and_a_huge_one_never_crashes(self, auto):
        client, adapter, clock, _ = auto

        async def claim():
            adapter.claims += 1
            return claim_adapters.Outcome("rate_limited", detail="HTTP 429", retry_after=adapter.wait)

        adapter.claim = claim
        adapter.wait = 172800
        with _as("owner"):
            assert client.post("/api/claims/mysterium/claim").json()["result"] == "rate_limited"
            assert _at("hold_until") == NOW + timedelta(days=2)
            clock.at = NOW + timedelta(hours=25)
            assert client.post("/api/claims/mysterium/claim").status_code == 409
            clock.at = NOW + timedelta(days=2, minutes=1)
            adapter.wait = 1e20
            assert client.post("/api/claims/mysterium/claim").json()["result"] == "rate_limited"
        assert _at("hold_until") == clock.at + claims.RETRY_AFTER_MAX
        assert adapter.claims == 2

    def test_the_job_waits_out_a_two_day_retry_after(self, auto):
        client, adapter, clock, _ = auto

        async def claim():
            adapter.claims += 1
            return claim_adapters.Outcome("rate_limited", detail="HTTP 429", retry_after=172800)

        adapter.claim = claim
        _switch(client, True)
        _tick()
        assert _at("next_attempt_at") >= NOW + timedelta(days=2)
        clock.at = NOW + timedelta(hours=25)
        _tick()
        assert adapter.claims == 1

    def test_a_crash_after_a_long_outage_still_backs_off(self, auto):
        client, adapter, _, _ = auto

        async def status():
            raise RuntimeError("boom")

        adapter.status = status
        _switch(client, True)
        asyncio.run(database.set_claim_state("mysterium", failures=40))
        _tick()
        assert _state()["failures"] == 41
        assert NOW + timedelta(hours=24) <= _at("next_attempt_at") <= NOW + timedelta(hours=24, minutes=10)

    def test_every_post_the_adapter_reports_counts_against_the_window(self, auto):
        client, adapter, clock, _ = auto

        async def claim():
            adapter.claims += 1
            return claim_adapters.Outcome("error", detail="HTTP 503", posts=2)

        adapter.claim = claim
        _switch(client, True)
        _tick()
        assert (_state()["posts"], _state()["paused"]) == (2, None)
        clock.at = _at("next_attempt_at")
        _tick()
        assert (_state()["posts"], _state()["paused"]) == (4, "failures")
        assert adapter.claims == 2


class TestConsentRaces:
    def test_a_stale_check_never_turns_off_a_newer_consent(self, auto):
        client, *_ = auto
        from app.routers import claims as router

        _switch(client, True)
        stale = _state()
        # The owner switched it off and on again meanwhile: another consent.
        _switch(client, False)
        asyncio.run(
            database.set_claim_state("mysterium", auto_enabled=1, enabled_at=(NOW + timedelta(seconds=1)).isoformat())
        )
        assert asyncio.run(router._consent_lapsed("mysterium", "login_changed", stale)) is False
        assert _state()["auto_enabled"] == 1
        fresh = _state()
        assert asyncio.run(router._consent_lapsed("mysterium", "login_changed", fresh)) is True
        assert asyncio.run(router._consent_lapsed("mysterium", "login_changed", fresh)) is False
        assert [e["result"] for e in _log("mysterium")] == ["turned_off"]

    def test_a_listing_with_an_old_login_keeps_a_consent_given_for_the_new_one(self, auto):
        client, *_ = auto
        from app.routers import claims as router

        _switch(client, True)
        stale = _state()  # consent for CONFIG's account, read before the change
        router.database.get_config.return_value = OTHER
        asyncio.run(
            database.set_claim_state(
                "mysterium",
                auto_enabled=1,
                enabled_at=(NOW + timedelta(seconds=1)).isoformat(),
                login_fp=login_fingerprint("mysterium", OTHER),
            )
        )
        real = database.get_claim_state
        reads = []

        async def get_claim_state():
            reads.append(1)
            return {"mysterium": stale} if len(reads) == 1 else await real()

        with patch.object(router.database, "get_claim_state", get_claim_state):
            asyncio.run(router.recheck_consent())
        assert _state()["auto_enabled"] == 1 and _log("mysterium") == []

    def test_switching_off_waits_for_a_claim_in_flight(self, auto):
        client, *_ = auto
        from app.routers import claims as router

        _switch(client, True)
        seen = []

        async def enabled():
            return ((await database.get_claim_state()).get("mysterium") or {}).get("auto_enabled")

        class RecordingLock:
            def locked(self):
                return False

            async def __aenter__(self):
                seen.append(("in", await enabled()))

            async def __aexit__(self, *exc):
                seen.append(("out", await enabled()))
                return False

        with patch.object(router, "claim_lock", RecordingLock()):
            assert _switch(client, False).json()["auto"]["enabled"] is False
        # Turned off inside the lock the claims take: none can start meanwhile.
        assert seen == [("in", 1), ("out", 0)]


class TestAnotherAccount:
    @pytest.fixture
    def claimed_for_a(self, auto):
        client, adapter, clock, _ = auto
        _switch(client, True)
        _tick()
        assert adapter.claims == 1
        return client, adapter, clock

    def test_a_claim_for_account_a_does_not_close_account_bs_window(self, claimed_for_a):
        client, adapter, clock = claimed_for_a
        from app.routers import claims as router

        with _as("owner"):
            assert client.post("/api/claims/mysterium/claim").status_code == 409
            router.database.get_config.return_value = OTHER
            row = next(i for i in client.get("/api/claims").json()["items"] if i["slug"] == "mysterium")
            assert row["state"] != "done" and row["due"] is not False
            assert client.post("/api/claims/mysterium/claim").json()["result"] == "claimed"
        assert adapter.claims == 2
        # Back to account A: its own claim still closes its window.
        router.database.get_config.return_value = CONFIG
        with _as("owner"):
            assert client.post("/api/claims/mysterium/claim").status_code == 409

    def test_account_as_status_is_not_account_bs(self, auto):
        client, adapter, _, _ = auto
        from app.routers import claims as router

        adapter.status_result = "not_due"
        with _as("owner"):
            assert client.post("/api/claims/mysterium/check").json()["state"] == "waiting"
            router.database.get_config.return_value = OTHER
            row = next(i for i in client.get("/api/claims").json()["items"] if i["slug"] == "mysterium")
            assert (row["state"], row["due"]) == ("unknown", None)
            # Check now reads B at once, not after A's cooldown.
            adapter.status_result = "due"
            assert client.post("/api/claims/mysterium/check").json()["state"] == "due"
            # A new password for the same account keeps the read.
            router.database.get_config.return_value = {**OTHER, "mysterium_password": "new"}
            row = next(i for i in client.get("/api/claims").json()["items"] if i["slug"] == "mysterium")
            assert row["state"] == "due"


@pytest.mark.usefixtures("tmp_db")
def test_marks_count_only_the_saved_accounts_claims_and_agree_with_the_newest_row():
    now = datetime.now(UTC)
    a, b = login_fingerprint("mysterium", CONFIG), login_fingerprint("mysterium", OTHER)
    at = (now - timedelta(hours=2)).isoformat()
    asyncio.run(database.add_claim_log("mysterium", at=at, trigger="auto", result="claimed", amount=3.0, login_fp=a))
    asyncio.run(database.add_claim_log("teneo", at=at, trigger="user", result="claimed"))
    before = (now + claims.CLOCK_SKEW).isoformat()
    marks = asyncio.run(database.get_claim_marks(before=before, logins={"mysterium": a}))
    assert marks["mysterium"]["last_satisfied"] == at
    assert marks["mysterium"]["last"] == {"at": at, "trigger": "auto", "result": "claimed", "amount": 3.0,
                                          "currency": None, "detail": ""}  # fmt: skip
    marks = asyncio.run(database.get_claim_marks(before=before, logins={"mysterium": b, "teneo": b}))
    assert marks["mysterium"]["last_satisfied"] is None and marks["mysterium"]["last"]["result"] == "claimed"
    # A row with no login known counts for any account.
    assert marks["teneo"]["last_satisfied"] == at


class TestClaimPushAcknowledged:
    def _prefs(self, main, quiet):
        prefs = {"quiet": {"on": True, "from": "21:00", "to": "09:00", "days": list(range(7)), "let_through": "urgent"}}
        return main.notify_prefs.normalize(prefs) if quiet else main.notify_prefs.defaults()

    @pytest.mark.parametrize("quiet", [True, False])
    def test_a_push_that_did_not_go_out_stays_pending_when_the_row_cannot_be_deleted(self, auto, quiet):
        client, adapter, clock, _ = auto
        from app import main
        from app.routers import claims as router

        send = AsyncMock(return_value=1 if quiet else 0)
        local = AsyncMock(return_value=datetime(2026, 12, 9, 2 if quiet else 12, tzinfo=UTC))
        with (
            patch.object(router, "push", main._push_alert),
            patch.object(main.notify, "send", send),
            patch.object(main.notify, "is_enabled", return_value=True),
            patch.object(main.notify_prefs, "_current", self._prefs(main, quiet)),
            patch.object(main, "_obligations_now", local),
            patch.object(main.database, "delete_alert", AsyncMock(side_effect=RuntimeError("db locked"))),
        ):
            _switch(client, True)
            _tick()
            assert adapter.claims == 1 and _state()["notify_pending"] == "claimed"
            sent = send.await_count
            # Quiet hours over, or a target back: the same event goes out once.
            local.return_value = datetime(2026, 12, 9, 9, 30, tzinfo=UTC)
            send.return_value = 1
            clock.at = NOW + timedelta(minutes=30)
            _tick()
            assert send.await_count == sent + 1 and _state()["notify_pending"] is None
            clock.at = NOW + timedelta(hours=1)
            _tick()
            assert send.await_count == sent + 1
