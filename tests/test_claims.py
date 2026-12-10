"""Daily rewards: the engine (app/claims.py), the MystNodes adapter and the routes.

Every provider answer here is invented and served by httpx.MockTransport:
nothing reaches a provider.
"""

from __future__ import annotations

import asyncio
import email.utils
import json
import random
from datetime import UTC, datetime, timedelta
from unittest.mock import AsyncMock, patch

import httpx
import pytest
from fastapi.testclient import TestClient

from app import claim_adapters, claims, database
from app.collectors import CLAIM_ADAPTERS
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
        assert claims.backoff(1, retry_after=10**9) == timedelta(hours=24)

    @pytest.mark.parametrize("result", ["captcha", "auth", "failures"])
    def test_a_person_must_look_first(self, result):
        assert claims.next_attempt(MONTH, result, now=NOW, rng=random.Random(0)) is None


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


@pytest.fixture
def api(tmp_db):
    from app import main
    from app.routers import claims as router

    adapter = FakeAdapter()
    with (
        patch.object(router, "in_use", AsyncMock(return_value={"honeygain", "mysterium", "teneo"})),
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
        client, adapter = api
        with _as("owner"):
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
        assert datetime.now(UTC).date().replace(day=1).isoformat() in state["done_for"]

    def test_a_captcha_on_a_manual_claim_pauses_auto_claim(self, api):
        client, adapter = api
        adapter.claim_result = "captcha"
        asyncio.run(database.set_claim_state("mysterium", auto_enabled=1))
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
        asyncio.run(database.set_claim_state("mysterium", auto_enabled=1))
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
        asyncio.run(database.set_claim_state("mysterium", auto_enabled=1))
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
            await database.set_claim_state(slug, status_due=0, status_at=datetime.now(UTC).isoformat())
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
        asyncio.run(database.set_claim_state("mysterium", auto_enabled=1))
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
