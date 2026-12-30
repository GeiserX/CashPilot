"""Login and session hardening: rate limit buckets, username timing, cross-site
requests, server-side logout, and a few small auth bugs.

These run against a real SQLite database and real bcrypt, so the rate limiter,
the session cookie and the revocation path are exercised end to end.
"""

from __future__ import annotations

import asyncio
import re
from time import monotonic
from unittest.mock import patch

import httpx
import pytest
from fastapi import HTTPException
from fastapi.testclient import TestClient

from app import auth, database, main, setup_token
from app import login_rate_limit as rl
from app.main import app

OWNER_PW = "-".join(("owner", "password", "1"))
VIEWER_PW = "-".join(("viewer", "password", "1"))


@pytest.fixture
def db(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "t.db")

    async def _init():
        await database.init_db()
        await database.create_user("owner1", auth.hash_password(OWNER_PW), "owner")
        await database.create_user("viewer1", auth.hash_password(VIEWER_PW), "viewer")

    asyncio.run(_init())
    rl._login_attempts.clear()
    yield
    rl._login_attempts.clear()


def _client() -> TestClient:
    # Not entered as a context manager: the lifespan installs signal handlers and
    # starts the scheduler, and none of that matters to per-request auth.
    return TestClient(app, raise_server_exceptions=False, follow_redirects=False)


def _post_login(c: TestClient, username: str, pw: str, **extra: str):
    return c.post("/login", data={"username": username, "password": pw, **extra})


def _login(c: TestClient, username: str, password: str) -> int:
    return _post_login(c, username, password).status_code


class TestPerUserBuckets:
    def test_another_accounts_success_does_not_reset_the_owners_counter(self, db):
        """sec-auth-1: a viewer logging in every 4 guesses used to clear the IP bucket."""
        c = _client()
        for _ in range(4):
            assert _login(c, "owner1", "wrong") == 401
        assert _login(c, "viewer1", VIEWER_PW) == 303
        assert _login(c, "owner1", "wrong") == 401  # the 5th guess
        assert _login(c, "owner1", "wrong") == 429

    def test_failures_against_one_account_do_not_lock_out_another(self, db):
        """sec-auth-3: five bad POSTs from a shared IP locked out every user."""
        c = _client()
        for _ in range(rl.MAX_ATTEMPTS):
            _login(c, "nosuchuser", "wrong")
        assert _login(c, "nosuchuser", "wrong") == 429
        assert _login(c, "owner1", OWNER_PW) == 303

    def test_a_success_clears_only_its_own_bucket(self, db):
        c = _client()
        _login(c, "owner1", "wrong")
        _login(c, "viewer1", "wrong")
        assert _login(c, "viewer1", VIEWER_PW) == 303
        assert rl.key_for("testclient", "viewer1") not in rl._login_attempts
        assert len(rl._login_attempts[rl.key_for("testclient", "owner1")]) == 1
        # The per-IP budget keeps every attempt, the success included: clearing it
        # would let any valid account reset the budget and spray other usernames.
        assert len(rl._login_attempts[rl.ip_key("testclient")]) == 3


class TestLockedOutPage:
    """F94: a locked-out sign-in replaced the whole page with raw JSON."""

    def test_the_lockout_keeps_the_sign_in_form_and_says_how_long_to_wait(self, db):
        c = _client()
        for _ in range(rl.MAX_ATTEMPTS):
            assert _login(c, "owner1", "wrong") == 401
        res = _post_login(c, "owner1", OWNER_PW)
        assert res.status_code == 429
        assert res.headers["content-type"].startswith("text/html")
        assert 'action="/login"' in res.text and 'name="password"' in res.text
        assert 'value="owner1"' in res.text.split('id="username"', 1)[1].split(">", 1)[0]
        assert "autofocus" in res.text.split('id="password"', 1)[1].split(">", 1)[0]
        assert OWNER_PW not in res.text
        assert "Too many sign-in attempts. Wait 5 minutes, then try again." in res.text
        assert 240 < int(res.headers["Retry-After"]) <= rl.WINDOW_SECONDS  # the bcrypt runs take real time

    def test_the_wait_counts_down_from_the_oldest_attempt(self, db):
        c = _client()
        start = float(int(monotonic()))
        with patch.object(rl, "monotonic", return_value=start):
            for _ in range(rl.MAX_ATTEMPTS):
                _login(c, "owner1", "wrong")
        with patch.object(rl, "monotonic", return_value=start + 200):
            res = _post_login(c, "owner1", OWNER_PW)
        assert res.status_code == 429
        assert res.headers["Retry-After"] == "100"
        assert "Wait 2 minutes, then try again." in res.text

    def test_when_both_buckets_are_full_the_longer_wait_is_given(self, db):
        """F94 review: the per-IP budget can open before the account's own bucket.

        Answering with the first full bucket's wait sent the owner back too
        early, into a second 429.
        """
        c = _client()
        start = float(int(monotonic()))
        spare = rl.MAX_ATTEMPTS_PER_IP - rl.MAX_ATTEMPTS
        with patch.object(rl, "monotonic", return_value=start):
            for i in range(spare):
                rl.reserve_attempt(rl.key_for("testclient", f"someone{i}"), ip="testclient")
        with patch.object(rl, "monotonic", return_value=start + 200):
            for _ in range(rl.MAX_ATTEMPTS):
                rl.reserve_attempt(rl.key_for("testclient", "owner1"), ip="testclient")
        with patch.object(rl, "monotonic", return_value=start + 210):
            with pytest.raises(HTTPException) as exc:
                rl.reserve_attempt(rl.key_for("testclient", "owner1"), ip="testclient")
            # The IP budget opens at +300 (90 s), the account's bucket at +500.
            assert exc.value.headers["Retry-After"] == "290"
            res = _post_login(c, "owner1", OWNER_PW)
        assert res.status_code == 429
        assert res.headers["Retry-After"] == "290"
        assert "Wait 5 minutes, then try again." in res.text
        # At the shorter wait the account is still locked: the longer one was right.
        with patch.object(rl, "monotonic", return_value=start + 301):
            assert _post_login(c, "owner1", OWNER_PW).status_code == 429
        with patch.object(rl, "monotonic", return_value=start + 501):
            assert _post_login(c, "owner1", OWNER_PW).status_code == 303

    def test_a_locked_out_bookmark_waits_then_returns_there(self, db):
        """F94 x F100: the 429 page dropped the page the sign-in was for."""
        c = _client()
        start = float(int(monotonic()))
        res = c.get("/fleet")
        assert res.headers["location"] == "/login?next=%2Ffleet"
        with patch.object(rl, "monotonic", return_value=start):
            for _ in range(rl.MAX_ATTEMPTS):
                assert _post_login(c, "owner1", "wrong", next="/fleet").status_code == 401
        with patch.object(rl, "monotonic", return_value=start + 10):
            locked = _post_login(c, "owner1", OWNER_PW, next="/fleet")
        assert locked.status_code == 429
        assert '<input type="hidden" name="next" value="/fleet">' in locked.text
        # Only a path on this server is carried, on this page too.
        with patch.object(rl, "monotonic", return_value=start + 10):
            evil = _post_login(c, "owner1", OWNER_PW, next="//evil.example")
        assert evil.status_code == 429 and 'name="next"' not in evil.text
        with patch.object(rl, "monotonic", return_value=start + int(locked.headers["Retry-After"]) + 11):
            back = _post_login(c, "owner1", OWNER_PW, next="/fleet")
        assert back.status_code == 303
        assert back.headers["location"] == "/fleet"

    def test_either_bucket_alone_still_gives_its_own_wait(self, db):
        start = float(int(monotonic()))
        with patch.object(rl, "monotonic", return_value=start):
            for i in range(rl.MAX_ATTEMPTS_PER_IP):
                rl.reserve_attempt(rl.key_for("testclient", f"someone{i}"), ip="testclient")
        with patch.object(rl, "monotonic", return_value=start + 100), pytest.raises(HTTPException) as exc:
            rl.reserve_attempt(rl.key_for("testclient", "owner1"), ip="testclient")
        assert exc.value.headers["Retry-After"] == "200"


class TestConcurrentBurst:
    def test_a_parallel_burst_gets_only_max_attempts_password_checks(self, db):
        """sec-auth-2 / perf-2: the check ran before the await and the count after,
        so a parallel burst all passed the check and each ran bcrypt."""

        async def _burst():
            transport = httpx.ASGITransport(app=app, client=("203.0.113.9", 1234))
            async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as ac:
                return await asyncio.gather(
                    *[ac.post("/login", data={"username": "owner1", "password": "wrong"}) for _ in range(12)]
                )

        codes = sorted(r.status_code for r in asyncio.run(_burst()))
        assert codes.count(401) == rl.MAX_ATTEMPTS
        assert codes.count(429) == 12 - rl.MAX_ATTEMPTS

    def test_reserve_counts_before_the_check_completes(self):
        rl._login_attempts.clear()
        for _ in range(rl.MAX_ATTEMPTS):
            rl.reserve_attempt("k")
        with pytest.raises(HTTPException) as exc:
            rl.reserve_attempt("k")
        assert exc.value.status_code == 429
        rl._login_attempts.clear()


class TestBoundedMemory:
    def test_a_key_that_never_returns_is_swept(self, monkeypatch):
        """The perf audit's missed item: pruning ran only for the key being checked."""
        rl._login_attempts.clear()
        # A sweep must be due whatever the host's uptime (monotonic() can be < WINDOW).
        monkeypatch.setattr(rl, "_last_sweep", monotonic() - rl.WINDOW_SECONDS - 1)
        rl._login_attempts["gone"] = [monotonic() - (rl.WINDOW_SECONDS + 1)]
        rl.reserve_attempt("someone-else")
        assert "gone" not in rl._login_attempts
        rl._login_attempts.clear()

    def test_the_number_of_buckets_is_capped(self, monkeypatch):
        rl._login_attempts.clear()
        monkeypatch.setattr(rl, "MAX_TRACKED_KEYS", 50)
        for i in range(200):
            rl.reserve_attempt(f"k{i}")
        assert len(rl._login_attempts) <= 50
        assert "k199" in rl._login_attempts
        rl._login_attempts.clear()

    def test_a_flood_of_new_keys_never_evicts_a_locked_bucket(self, monkeypatch):
        """Evicting a full bucket gave its username a fresh set of guesses."""
        rl._login_attempts.clear()
        monkeypatch.setattr(rl, "MAX_TRACKED_KEYS", 50)
        for _ in range(rl.MAX_ATTEMPTS):
            rl.reserve_attempt("target")
        for i in range(500):
            rl.reserve_attempt(f"junk{i}")
        with pytest.raises(HTTPException) as exc:
            rl.reserve_attempt("target")
        assert exc.value.status_code == 429
        assert len(rl._login_attempts) <= 51
        rl._login_attempts.clear()

    def test_a_huge_username_does_not_make_a_huge_key(self):
        assert len(rl.key_for("1.2.3.4", "x" * 100_000)) < 100


class TestPerIpBudget:
    def test_rotating_usernames_from_one_ip_hits_the_ip_budget(self, db):
        """One client rotating usernames got a bcrypt run and a guess on every request."""
        c = _client()
        real = auth.verify_password
        with patch("app.auth.verify_password", side_effect=real) as spy:
            codes = [_login(c, f"spray{i}", "wrong") for i in range(rl.MAX_ATTEMPTS_PER_IP + 10)]
        assert codes[: rl.MAX_ATTEMPTS_PER_IP] == [401] * rl.MAX_ATTEMPTS_PER_IP
        assert codes[rl.MAX_ATTEMPTS_PER_IP :] == [429] * 10
        assert spy.call_count == rl.MAX_ATTEMPTS_PER_IP

    def test_a_refused_request_is_not_counted(self):
        rl._login_attempts.clear()
        for _ in range(rl.MAX_ATTEMPTS):
            rl.reserve_attempt(rl.key_for("198.51.100.7", "owner"), ip="198.51.100.7")
        for _ in range(3):
            with pytest.raises(HTTPException):
                rl.reserve_attempt(rl.key_for("198.51.100.7", "owner"), ip="198.51.100.7")
        assert len(rl._login_attempts[rl.ip_key("198.51.100.7")]) == rl.MAX_ATTEMPTS
        rl._login_attempts.clear()

    def test_the_ip_key_never_collides_with_a_user_key(self):
        assert rl.ip_key("1.2.3.4") != rl.key_for("1.2.3.4", "")


class TestUnknownUserTiming:
    def test_an_unknown_username_still_runs_bcrypt(self, db):
        """sec-auth-4: an unknown name answered ~100x faster than a wrong password."""
        real = auth.verify_password
        with patch("app.auth.verify_password", side_effect=real) as spy:
            assert _login(_client(), "nosuchuser", "whatever") == 401
        assert spy.call_count == 1


class TestCrossSiteRequests:
    def _owner(self) -> TestClient:
        c = _client()
        assert _login(c, "owner1", OWNER_PW) == 303
        return c

    @pytest.mark.parametrize(
        "headers",
        [
            {"Sec-Fetch-Site": "same-site"},
            {"Sec-Fetch-Site": "cross-site"},
            {"Origin": "http://testserver:9999"},
            {"Origin": "null"},
        ],
    )
    def test_a_cookie_request_from_another_site_is_refused(self, db, headers):
        """sec-auth-6: SameSite=Lax still sends the cookie from a same-site page."""
        resp = self._owner().post("/api/collect", headers=headers)
        assert resp.status_code == 403
        assert resp.json()["detail"] == "Cross-site request refused"

    @pytest.mark.parametrize(
        "headers",
        [
            {"Sec-Fetch-Site": "same-origin"},
            {"Origin": "http://testserver"},
            {},  # a non-browser client that kept the cookie
        ],
    )
    def test_a_cookie_request_from_the_ui_itself_passes(self, db, headers):
        resp = self._owner().post("/logout", headers=headers)
        assert resp.status_code == 303

    @pytest.mark.parametrize(
        "headers",
        [
            # Plain HTTP by LAN IP and port: browsers send no Sec-Fetch-Site there.
            {"Host": "192.0.2.10:8085", "Origin": "http://192.0.2.10:8085"},
            # A proxy that rewrites Host but sends X-Forwarded-Host, trusted or not.
            {"Host": "cashpilot:8080", "Origin": "https://cp.example.test", "X-Forwarded-Host": "cp.example.test"},
            # Chained proxies send a list.
            {
                "Host": "cashpilot:8080",
                "Origin": "https://cp.example.test",
                "X-Forwarded-Host": "cp.example.test, inner.example.test",
            },
            # A proxy that forwards the default port the browser leaves out.
            {"Host": "cp.example.test:443", "Origin": "https://cp.example.test"},
            {"Host": "cp.example.test", "Origin": "http://cp.example.test:80"},
        ],
    )
    def test_reverse_proxy_and_lan_setups_pass(self, db, headers):
        resp = self._owner().post("/logout", headers=headers)
        assert resp.status_code == 303

    def test_a_rewritten_host_without_forwarded_host_is_refused_with_a_hint(self, db):
        resp = self._owner().post(
            "/api/collect", headers={"Host": "cashpilot:8080", "Origin": "https://cp.example.test"}
        )
        assert resp.status_code == 403
        assert "X-Forwarded-Host" in resp.json()["hint"]

    def test_safe_methods_are_not_checked(self, db):
        resp = self._owner().get("/api/users", headers={"Sec-Fetch-Site": "cross-site"})
        assert resp.status_code == 200

    def test_api_key_callers_without_a_cookie_are_not_checked(self, db, monkeypatch):
        """Desktop, Android, Home Assistant and scripts send a Bearer key and no cookie."""
        monkeypatch.setenv("CASHPILOT_ADMIN_API_KEY", "test-admin-key")
        resp = _client().post(
            "/api/preferences",
            json={"theme": "dark"},
            headers={"Authorization": "Bearer test-admin-key", "Origin": "http://elsewhere"},
        )
        assert resp.status_code != 403

    def test_the_worker_heartbeat_is_not_checked(self, db, monkeypatch):
        monkeypatch.setattr(main, "FLEET_API_KEY", "fleet-key-for-test")
        resp = _client().post(
            "/api/workers/heartbeat",
            json={"name": "w1"},
            headers={"Authorization": "Bearer fleet-key-for-test", "Sec-Fetch-Site": "cross-site"},
        )
        assert resp.status_code != 403


class TestLogout:
    def test_logout_ends_the_session_on_the_server(self, db):
        """sec-auth-7: a copied cookie stayed valid for 30 days after sign-out."""
        c = _client()
        assert _login(c, "owner1", OWNER_PW) == 303
        cookie = c.cookies.get(auth.SESSION_COOKIE)
        assert c.get("/api/users").status_code == 200
        assert c.post("/logout").status_code == 303
        stale = _client()
        stale.cookies.set(auth.SESSION_COOKIE, cookie)
        assert stale.get("/api/users").status_code == 401

    def test_logout_is_not_a_get(self, db):
        """A GET let any cross-site link sign the user out."""
        assert _client().get("/logout").status_code == 405

    def test_a_new_login_after_logout_works(self, db):
        c = _client()
        _login(c, "owner1", OWNER_PW)
        c.post("/logout")
        assert _login(c, "owner1", OWNER_PW) == 303
        assert c.get("/api/users").status_code == 200


class TestSmallAuthBugs:
    def test_adding_a_user_lands_on_a_page_that_exists(self, db):
        """sec-auth-9: the redirect pointed at /users, which is a 404."""
        c = _client()
        _login(c, "owner1", OWNER_PW)
        resp = c.post(
            "/register",
            data={"username": "newuser", "password": "long-password-1", "password_confirm": "long-password-1"},
        )
        assert resp.status_code == 303
        assert resp.headers["location"] == "/settings"
        assert c.get("/settings").status_code == 200

    def test_preferences_with_an_api_key_is_a_400_not_a_500(self, db, monkeypatch):
        """sec-auth-10: uid 0 failed the users foreign key."""
        monkeypatch.setenv("CASHPILOT_ADMIN_API_KEY", "test-admin-key")
        resp = _client().post(
            "/api/preferences", json={"theme": "dark"}, headers={"Authorization": "Bearer test-admin-key"}
        )
        assert resp.status_code == 400

    @pytest.mark.parametrize("path", ["/login", "/register"])
    def test_the_error_query_parameter_is_not_shown(self, db, path, monkeypatch):
        """sec-auth-11: ?error= put attacker-chosen text on the real sign-in page."""
        c = _client()
        if path == "/register":
            _login(c, "owner1", OWNER_PW)
        resp = c.get(f"{path}?error=Session+expired+call+support+555")
        assert resp.status_code == 200
        assert "call support 555" not in resp.text

    def test_a_non_ascii_setup_token_is_refused_not_a_crash(self, monkeypatch):
        """The audit's missed item: compare_digest on str raises for non-ASCII."""
        monkeypatch.setattr(setup_token, "_active", "abc")
        assert setup_token.verify("ñandú") is False
        assert setup_token.verify("abc") is True


class TestContentSecurityPolicy:
    def test_script_src_names_no_third_party_host(self, db):
        """sec-auth-8 / sec-data-3: Chart.js is served from /static, so no CDN is allowed."""
        csp = _client().get("/login").headers["content-security-policy"]
        directives = {d.split()[0]: d.split()[1:] for d in csp.split("; ") if d}
        assert "https://cdn.jsdelivr.net" not in " ".join(directives["script-src"])
        assert [s for s in directives["script-src"] if not s.startswith("'nonce-")] == ["'self'"]
        assert directives["connect-src"] == ["'self'"]

    def test_the_page_loads_chart_js_from_static(self):
        from pathlib import Path

        base = (Path(main.__file__).parent / "templates" / "base.html").read_text(encoding="utf-8")
        # {{ base }} is the path prefix a trusted proxy names (Home Assistant ingress).
        assert re.search(
            r'src="(\{\{ base \}\})?/static/vendor/chart\.js/chart\.umd\.js\?v=\{\{ app_version\(\) \}\}"', base
        )
