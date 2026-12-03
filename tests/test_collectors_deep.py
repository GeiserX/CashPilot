"""Deep collector tests covering auth refresh paths, specific response parsing,
and edge cases that the basic tests didn't cover."""

import asyncio
import os
from unittest.mock import AsyncMock, MagicMock, patch

import pytest

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")


def _make_async_client():
    client = AsyncMock()
    client.__aenter__ = AsyncMock(return_value=client)
    client.__aexit__ = AsyncMock(return_value=False)
    return client


def _mock_response(status_code=200, json_data=None, text="", url="https://example.com"):
    resp = MagicMock()
    resp.status_code = status_code
    resp.json.return_value = json_data or {}
    resp.text = text
    resp.url = url
    resp.headers = {}
    resp.raise_for_status = MagicMock()
    if status_code >= 400:
        import httpx

        resp.raise_for_status.side_effect = httpx.HTTPStatusError(
            f"HTTP {status_code}", request=MagicMock(), response=resp
        )
    return resp


# ---------------------------------------------------------------------------
# MystNodes — comprehensive
# ---------------------------------------------------------------------------


class TestMystNodesCollectorDeep:
    def test_collect_success(self):
        """The balance is what the nodes hold unsettled, never the cloud's 30-day sum (#488)."""
        from app.collectors.mystnodes import MystNodesCollector

        login_resp = _mock_response(200, {"accessToken": "at", "refreshToken": "rt"})
        client = _make_async_client()
        client.post.return_value = login_resp
        client.get.return_value = _mock_response(200, {"earningsTotal": 113.62})

        with patch("app.collectors.mystnodes.httpx.AsyncClient", return_value=client):
            c = MystNodesCollector(email="test@test.com", password="pass")
            c.node_readings = [
                {"node": "0xa", "balance": 1.32, "lifetime": 166.7},
                {"node": "0xb", "balance": 2.54, "lifetime": 245.8},
                {"slug": "mysterium", "error": "timed out"},
            ]
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 3.86
        assert result.currency == "MYST"
        assert result.nodes == [
            {"node": "0xa", "balance": 1.32, "lifetime": 166.7},
            {"node": "0xb", "balance": 2.54, "lifetime": 245.8},
        ]

    def test_collect_no_credentials(self):
        from app.collectors.mystnodes import MystNodesCollector

        c = MystNodesCollector(email="", password="")
        result = asyncio.run(c.collect())
        assert result.error is not None
        assert "not configured" in result.error

    def test_no_node_read_is_an_error_not_the_cloud_figure(self):
        from app.collectors.mystnodes import MystNodesCollector

        client = _make_async_client()
        client.post.return_value = _mock_response(200, {"accessToken": "at", "refreshToken": "rt"})
        client.get.return_value = _mock_response(200, {"earningsTotal": 113.62})

        with patch("app.collectors.mystnodes.httpx.AsyncClient", return_value=client):
            c = MystNodesCollector(email="test@test.com", password="pass")
            c.node_readings = []
            result = asyncio.run(c.collect())
        assert result.error and "30 days" in result.error
        assert result.balance == 0.0 and result.nodes is None

    def test_one_node_reported_twice_counts_once(self):
        from app.collectors.mystnodes import MystNodesCollector

        client = _make_async_client()
        client.post.return_value = _mock_response(200, {"accessToken": "at", "refreshToken": "rt"})
        with patch("app.collectors.mystnodes.httpx.AsyncClient", return_value=client):
            c = MystNodesCollector(email="test@test.com", password="pass")
            c.node_readings = [{"node": "0xa", "balance": 1.0, "lifetime": 9.0}] * 2
            result = asyncio.run(c.collect())
        assert result.balance == 1.0 and len(result.nodes) == 1

    def test_get_per_node_earnings(self):
        from app.collectors.mystnodes import MystNodesCollector

        login_resp = _mock_response(200, {"accessToken": "at", "refreshToken": "rt"})
        nodes_resp = _mock_response(
            200,
            {
                "nodes": [
                    {
                        "identity": "0xabc123",
                        "name": "node-1",
                        "localIp": "192.168.1.10",
                        "nodeStatus": {"online": True},
                        "country": {"code": "US"},
                        "version": "1.0.0",
                        "earnings": [{"etherAmount": 0.5}, {"etherAmount": 0.3}],
                        "lifetimeEarnings": {
                            "totalEther": 10.0,
                            "settledEther": 8.0,
                            "unsettledEther": 2.0,
                        },
                    }
                ]
            },
        )

        client = _make_async_client()
        client.post.return_value = login_resp
        client.get.return_value = nodes_resp

        with patch("app.collectors.mystnodes.httpx.AsyncClient", return_value=client):
            c = MystNodesCollector(email="test@test.com", password="pass")
            result = asyncio.run(c.get_per_node_earnings())
        assert len(result) == 1
        assert result[0]["identity"] == "0xabc123"
        assert result[0]["earnings_myst"] == 0.8
        assert result[0]["online"] is True

    def test_get_per_node_no_creds(self):
        from app.collectors.mystnodes import MystNodesCollector

        c = MystNodesCollector(email="", password="")
        result = asyncio.run(c.get_per_node_earnings())
        assert result == []

    def test_get_per_node_error(self):
        from app.collectors.mystnodes import MystNodesCollector

        client = _make_async_client()
        client.post.side_effect = Exception("Auth failed")

        with patch("app.collectors.mystnodes.httpx.AsyncClient", return_value=client):
            c = MystNodesCollector(email="test@test.com", password="pass")
            result = asyncio.run(c.get_per_node_earnings())
        assert result == []


# ---------------------------------------------------------------------------
# Traffmonetizer — auth path
# ---------------------------------------------------------------------------


class TestTraffmonetizerDeep:
    def test_collect_with_valid_token(self):
        from app.collectors.traffmonetizer import TraffmonetizerCollector

        balance_resp = _mock_response(200, {"data": {"balance": 1.50}})

        client = _make_async_client()
        client.get.return_value = balance_resp

        with patch("app.collectors.traffmonetizer.httpx.AsyncClient", return_value=client):
            c = TraffmonetizerCollector(token="valid-jwt")
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 1.50

    def test_collect_token_expired(self):
        from app.collectors.traffmonetizer import TraffmonetizerCollector

        resp_401 = MagicMock()
        resp_401.status_code = 401

        client = _make_async_client()
        client.get.return_value = resp_401

        with patch("app.collectors.traffmonetizer.httpx.AsyncClient", return_value=client):
            c = TraffmonetizerCollector(token="expired-jwt")
            result = asyncio.run(c.collect())
        assert result.error is not None
        assert "expired" in result.error.lower()

    def test_collect_no_token(self):
        from app.collectors.traffmonetizer import TraffmonetizerCollector

        c = TraffmonetizerCollector(token="")
        result = asyncio.run(c.collect())
        assert result.error is not None
        assert "No token" in result.error


# ---------------------------------------------------------------------------
# EarnFM — auth refresh path
# ---------------------------------------------------------------------------


class TestEarnFMDeep:
    def test_collect_401_returns_error(self):
        from app.collectors.earnfm import EarnFMCollector

        auth_resp = _mock_response(200, {"access_token": "tok"})
        expired_resp = MagicMock()
        expired_resp.status_code = 401

        client = _make_async_client()
        client.post.return_value = auth_resp
        client.get.return_value = expired_resp

        with patch("app.collectors.earnfm.httpx.AsyncClient", return_value=client):
            c = EarnFMCollector(email="a@b.com", password="pass")
            result = asyncio.run(c.collect())
        assert result.error is not None
        assert "rejected" in result.error.lower() or "credentials" in result.error.lower()


# ---------------------------------------------------------------------------
# Repocket — auth refresh path
# ---------------------------------------------------------------------------


class TestRepocketDeep:
    def test_collect_with_token_refresh(self):
        from app.collectors.repocket import RepocketCollector

        login_resp = _mock_response(200, {"idToken": "id-tok", "refreshToken": "ref-tok"})
        expired_resp = MagicMock()
        expired_resp.status_code = 401
        refresh_resp = _mock_response(200, {"id_token": "new-id", "refresh_token": "new-ref"})
        ok_resp = _mock_response(200, {"centsCredited": 200})

        client = _make_async_client()
        client.post.side_effect = [login_resp, refresh_resp]
        client.get.side_effect = [expired_resp, ok_resp]

        with patch("app.collectors.repocket.httpx.AsyncClient", return_value=client):
            c = RepocketCollector(email="test@test.com", password="pass")
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 2.0


# ---------------------------------------------------------------------------
# Grass — active devices estimation
# ---------------------------------------------------------------------------


class TestGrassDeep:
    def test_collect_active_devices_estimation(self):
        from app.collectors.grass import GrassCollector

        # First call: settled points = 0 (active epoch)
        user_resp = _mock_response(200, {"result": {"data": {"totalPoints": 0}}})
        # Second call: active devices
        devices_resp = _mock_response(
            200,
            {
                "result": {
                    "data": [
                        {"aggUptime": 3600, "ipScore": 80, "multiplier": 1.0, "ipAddress": "1.2.3.4"},
                    ]
                }
            },
        )

        client = _make_async_client()
        client.get.side_effect = [user_resp, devices_resp]

        with patch("app.collectors.grass.httpx.AsyncClient", return_value=client):
            c = GrassCollector(access_token="test-token")
            result = asyncio.run(c.collect())
        assert result.error is None
        # 1 hour * 50 base * (80/100) * 1.0 = 40 points
        assert result.balance == 40.0

    def test_collect_rate_limited(self):
        from app.collectors.grass import GrassCollector

        rate_resp = MagicMock()
        rate_resp.status_code = 429
        rate_resp.headers = {"Retry-After": "1"}

        client = _make_async_client()
        client.get.return_value = rate_resp

        with patch("app.collectors.grass.httpx.AsyncClient", return_value=client):
            c = GrassCollector(access_token="test-token")
            result = asyncio.run(c.collect())
        assert result.error is not None
        assert "rate limit" in result.error.lower()

    def test_collect_active_devices_rate_limited(self):
        from app.collectors.grass import GrassCollector

        user_resp = _mock_response(200, {"result": {"data": {"totalPoints": 0}}})
        rate_resp = MagicMock()
        rate_resp.status_code = 429
        rate_resp.headers = {"Retry-After": "1"}

        client = _make_async_client()
        client.get.side_effect = [user_resp, rate_resp]

        with patch("app.collectors.grass.httpx.AsyncClient", return_value=client):
            c = GrassCollector(access_token="test-token")
            result = asyncio.run(c.collect())
        assert result.error is not None


# ---------------------------------------------------------------------------
# PacketStream — alternative parsing
# ---------------------------------------------------------------------------


class TestPacketStreamDeep:
    @pytest.mark.parametrize(
        "html",
        [
            'window.userData = {"balance": 2.50}',
            '<script>// account data\u2028window.userData = {"balance": 2.50};</script>',
            '<script>// account data\u2029window.userData = {"balance": 2.50};</script>',
            '<script>window.userData = {"balance": 2.50} /* account data */; openDashboard();</script>',
            '<script>/* account data */ window.userData = {"balance": 2.50}; openDashboard();</script>',
            '<script type="text/plain">window.userData = {"balance": 99};</script>'
            '<script src="/dashboard.js">window.userData = {"balance": 99};</script>'
            '<script type="module">window.userData = {"balance": 2.50};</script>',
            '<script nomodule>window.userData = {"balance": 99};</script>'
            '<script type="module" nomodule>window.userData = {"balance": 2.50};</script>',
            '<textarea><script>window.userData = {"balance": 99};</script></textarea>'
            '<script>window.userData = {"balance": 2.50};</script>',
            '<iframe><script>window.userData = {"balance": 99};</script></iframe>'
            '<script>window.userData = {"balance": 2.50};</script>',
        ],
    )
    def test_collect_json_pattern(self, html):
        from app.collectors.packetstream import PacketStreamCollector

        resp = _mock_response(200, url="https://app.packetstream.io/dashboard")
        resp.text = html
        client = _make_async_client()
        client.get.return_value = resp

        with patch("app.collectors.packetstream.httpx.AsyncClient", return_value=client):
            c = PacketStreamCollector(auth_token="jwt")
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 2.50

    @pytest.mark.parametrize(
        "html",
        [
            'window.userData = {"id": 1}',
            '<script>window.userData = {"balance": 99} && {"balance": 2.50};</script>',
            '<script>window.userData = {"balance": 99} /* continuation */ .balance;</script>',
            '<script>const promo = {"balance": 75};</script>',
            'window.userData = {"balance": null}',
            'window.userData = {"balance": true}',
            'window.userData = {"balance": "NaN"}',
            'window.userData = {"balance": -5}',
            'window.userData = {"balance": "1_000"}',
            """var s = 'window.userData = {"balance": 99}'""",
            """<script>var s = ' window.userData = {"balance": 99}';</script>""",
            '<script>// window.userData = {"balance": 99}</script>',
            '<script>/* first */ const text = "*/ window.userData = {\\"balance\\": 99}";</script>',
            '<script>/* window.userData = {"balance": 99} */</script>',
            '<p>window.userData = {"balance": 99}</p>',
            '<!--<script>window.userData = {"balance": 99};</script>-->',
            '<script>const pattern = /window.userData = {"balance": 99}/;</script>',
            '<script>let unrelated = true;</script	 unused><p>window.userData = {"balance": 99};</p><script></script>',
            '<script>$window.userData = {"balance": 99};</script>',
            '<script>class Other { #window; init() { this.#window.userData = {"balance": 99}; } }</script>',
        ],
    )
    def test_only_collects_balance_from_a_verified_field(self, html):
        from app.collectors.base import KIND_SHAPE
        from app.collectors.packetstream import PacketStreamCollector

        resp = _mock_response(200, text=html, url="https://app.packetstream.io/dashboard")
        client = _make_async_client()
        client.get.return_value = resp

        with patch("app.collectors.packetstream.httpx.AsyncClient", return_value=client):
            c = PacketStreamCollector(auth_token="jwt")
            result = asyncio.run(c.collect())
        assert result.error_kind == KIND_SHAPE

    def test_collect_unparseable_html(self):
        from app.collectors.packetstream import PacketStreamCollector

        html = "<html><body>No balance here</body></html>"
        resp = _mock_response(200, url="https://app.packetstream.io/dashboard")
        resp.text = html
        client = _make_async_client()
        client.get.return_value = resp

        with patch("app.collectors.packetstream.httpx.AsyncClient", return_value=client):
            c = PacketStreamCollector(auth_token="jwt")
            result = asyncio.run(c.collect())
        assert result.error is not None
        assert "parse" in result.error.lower()


# ---------------------------------------------------------------------------
# Storj — alternative response formats
# ---------------------------------------------------------------------------


class TestStorjDeep:
    def test_collect_estimated_payout_field(self):
        from app.collectors.storj import StorjCollector

        resp = _mock_response(200, {"estimatedPayout": 250})
        client = _make_async_client()
        client.get.return_value = resp

        with patch("app.collectors.storj.httpx.AsyncClient", return_value=client):
            c = StorjCollector()
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 2.50

    def test_collect_fallback_to_sno_on_404(self):
        from app.collectors.storj import StorjCollector

        not_found = MagicMock()
        not_found.status_code = 404
        sno_resp = _mock_response(200, {"currentMonthExpectations": 150})

        client = _make_async_client()
        client.get.side_effect = [not_found, sno_resp]

        with patch("app.collectors.storj.httpx.AsyncClient", return_value=client):
            c = StorjCollector()
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 1.50


# ---------------------------------------------------------------------------
# Bytelixir — API fallback path
# ---------------------------------------------------------------------------


class TestBytelixirDeep:
    @staticmethod
    def _fallback(withdrawable: str, last_recorded: float | None):
        """Collect with the dashboard unreadable, so the API fallback answers.

        Returns the result and the mock that stood in for the last recorded balance.
        """
        from app.collectors.bytelixir import BytelixirCollector

        # HTML scrape fails (no balance pattern)
        url_mock = MagicMock()
        url_mock.path = "/en"
        html_resp = _mock_response(200, text="<p>no balance</p>", url="https://dash.bytelixir.com/en")
        html_resp.url = url_mock
        html_resp.text = "<p>no balance</p>"
        api_resp = _mock_response(200, {"data": {"balance": withdrawable}})

        client = _make_async_client()
        client.get.side_effect = [html_resp, api_resp]

        latest = AsyncMock(return_value=last_recorded)
        with (
            patch.object(BytelixirCollector, "_get_client", return_value=client),
            patch("app.database.get_latest_balance", latest),
        ):
            result = asyncio.run(BytelixirCollector(session_cookie="valid").collect())
        return result, latest

    def test_collect_api_fallback(self):
        """A withdrawable figure above the last recorded balance is kept, with a note."""
        result, latest = self._fallback("0.5000000000", 0.4)
        assert result.error is None
        assert result.balance == 0.50
        assert result.warning and "withdrawable" in result.warning.lower()
        latest.assert_awaited_once_with("bytelixir")

    def test_fallback_with_no_balance_on_record_is_not_stored(self):
        """A first reading is the starting point every later gain is measured from.

        The withdrawable figure is at most the total, so kept as the first
        reading it would book the part not yet withdrawable as new earnings on
        the next good scrape.
        """
        from app import credential_test
        from app.collectors import base

        result, latest = self._fallback("0.5000000000", None)
        assert result.error, "a withdrawable figure was stored with nothing to check it against"
        assert result.warning is None
        assert result.error_kind == base.KIND_UNREAD
        assert credential_test.classify(result.error, result.error_kind) == credential_test.OK
        latest.assert_awaited_once_with("bytelixir")

    def test_fallback_at_or_above_the_last_balance_is_kept(self):
        """The control: a figure that cannot fake a drop is still stored."""
        for last in (0.4, 0.5):
            result, _ = self._fallback("0.5000000000", last)
            assert result.error is None, last
            assert result.balance == 0.50

    def test_withdrawable_zero_is_never_stored(self):
        """The API's withdrawable 0 is not a balance.

        Stored, it wrote a $0 row: the balance looked like it fell to zero, and
        the next good scrape booked the whole balance again as new earnings.
        """
        from app import credential_test
        from app.collectors import base

        for last in (None, 0.0, 3.2109):
            result, _ = self._fallback("0.0000000000", last)
            assert result.error, f"a withdrawable 0 was returned as a reading (last balance {last})"
            assert result.warning is None
            assert result.error_kind == base.KIND_UNREAD
            # The session worked: the credential test must not call the cookie bad.
            assert credential_test.classify(result.error, result.error_kind) == credential_test.OK

    def test_fallback_below_the_last_balance_is_not_stored(self):
        from app.collectors import base

        result, latest = self._fallback("0.5000000000", 3.2109)
        assert result.error, "a withdrawable figure below the last balance was returned as a reading"
        assert result.error_kind == base.KIND_UNREAD
        assert "$0.50" in result.error and "$3.21" in result.error
        latest.assert_awaited_once_with("bytelixir")

    def test_collect_api_401(self):
        from app.collectors.bytelixir import BytelixirCollector

        url_mock = MagicMock()
        url_mock.path = "/en"
        html_resp = _mock_response(200, text="<p>no balance</p>", url="https://dash.bytelixir.com/en")
        html_resp.url = url_mock
        html_resp.text = "<p>no balance</p>"
        api_resp = _mock_response(401)
        api_resp.raise_for_status = MagicMock()  # 401 handled inline

        client = _make_async_client()
        client.get.side_effect = [html_resp, api_resp]

        with patch.object(BytelixirCollector, "_get_client", return_value=client):
            c = BytelixirCollector(session_cookie="expired")
            result = asyncio.run(c.collect())
        assert result.error is not None
        assert "expired" in result.error.lower()


# ---------------------------------------------------------------------------
# EarnApp — success with cookies mock
# ---------------------------------------------------------------------------


class TestEarnAppDeep:
    def test_collect_success(self):
        from app.collectors.earnapp import EarnAppCollector

        xsrf_resp = _mock_response(200)
        balance_resp = _mock_response(200, {"balance": 3.25})

        client = _make_async_client()
        client.cookies = MagicMock()
        client.cookies.items.return_value = [("xsrf-token", "xsrf-val")]
        client.get.side_effect = [xsrf_resp, balance_resp]

        with patch("app.collectors.earnapp.httpx.AsyncClient", return_value=client):
            c = EarnAppCollector(oauth_token="test-token")
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 3.25

    def test_collect_error_in_response(self):
        from app.collectors.earnapp import EarnAppCollector

        xsrf_resp = _mock_response(200)
        error_resp = _mock_response(200, {"error": "Session expired"})

        client = _make_async_client()
        client.cookies = MagicMock()
        client.cookies.items.return_value = []
        client.get.side_effect = [xsrf_resp, error_resp]

        with patch("app.collectors.earnapp.httpx.AsyncClient", return_value=client):
            c = EarnAppCollector(oauth_token="test-token")
            result = asyncio.run(c.collect())
        assert result.error == "Session expired"


# ---------------------------------------------------------------------------
# Bitping — success with cookies mock
# ---------------------------------------------------------------------------


class TestBitpingDeep:
    def test_collect_token_refresh(self):
        from app.collectors.bitping import BitpingCollector

        login_resp = _mock_response(200, {"token": "tok"})
        expired_resp = MagicMock()
        expired_resp.status_code = 401
        ok_resp = _mock_response(200, {"usdEarnings": 0.25})

        client = _make_async_client()
        client.cookies = MagicMock()
        client.cookies.items.return_value = [("token", "tok123")]
        client.post.return_value = login_resp
        client.get.side_effect = [expired_resp, ok_resp]

        with patch("app.collectors.bitping.httpx.AsyncClient", return_value=client):
            c = BitpingCollector(email="test@test.com", password="pass")
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 0.25


# ---------------------------------------------------------------------------
# Anyone Protocol — relay-rewards `rewards` view on HyperBEAM
# ---------------------------------------------------------------------------


def _anyone_reward(fingerprint, reward=None, status_code=200):
    body = {"fingerprint": fingerprint}
    if reward is not None:
        body["reward"] = reward
    return _mock_response(status_code, body)


class TestAnyoneProtocolDeep:
    def test_collect_success(self):
        from app.collectors.anyone import AnyoneCollector

        client = _make_async_client()
        client.get.return_value = _anyone_reward("ABC123", "5000000000000000000")

        with patch("app.collectors.anyone.httpx.AsyncClient", return_value=client):
            c = AnyoneCollector(fingerprints="ABC123")
            result = asyncio.run(c.collect())
        assert result.error is None
        # 5 tokens, reported as 5 tokens. This used to assert 0.50 — the USD
        # value at a $0.10 price — which is precisely the bug: balance is
        # CUMULATIVE, so pricing it before the delta made a token price move
        # read as earnings. The delta is taken natively and priced after.
        assert result.balance == 5.0
        assert result.currency == "ANYONE"

    def test_reads_the_rewards_view_by_fingerprint(self):
        """The legacy AO dry-run on cu.anyone.tech answers 404 for everything.
        The reward lives in the native contract's `rewards` view, a plain GET."""
        from app.collectors.anyone import HYPERBEAM_URL, RELAY_REWARDS_PROCESS_ID, AnyoneCollector

        client = _make_async_client()
        client.get.return_value = _anyone_reward("ABC123", "1")

        with patch("app.collectors.anyone.httpx.AsyncClient", return_value=client):
            asyncio.run(AnyoneCollector(fingerprints="ABC123").collect())
        client.post.assert_not_called()
        url = client.get.call_args.args[0]
        assert url == f"{HYPERBEAM_URL}/{RELAY_REWARDS_PROCESS_ID}~process@1.0/as/rewards"
        assert client.get.call_args.kwargs["params"] == {"fingerprint": "ABC123"}

    def test_never_rewarded_relay_reads_zero(self):
        """The contract omits `reward` for a relay it never paid: a real zero."""
        from app.collectors.anyone import AnyoneCollector

        client = _make_async_client()
        client.get.return_value = _anyone_reward("ABC123")

        with patch("app.collectors.anyone.httpx.AsyncClient", return_value=client):
            result = asyncio.run(AnyoneCollector(fingerprints="ABC123").collect())
        assert result.error is None
        assert result.balance == 0.0

    def test_stale_process_id_is_an_error_not_zero(self):
        """A 404 means the node no longer routes the process id. Reading it as
        zero would hide a dead collector behind a plausible balance."""
        from app.collectors.anyone import AnyoneCollector

        client = _make_async_client()
        client.get.return_value = _mock_response(404, text="404 page not found")

        with patch("app.collectors.anyone.httpx.AsyncClient", return_value=client):
            result = asyncio.run(AnyoneCollector(fingerprints="ABC123").collect())
        assert result.error is not None
        assert "process" in result.error

    def test_response_without_fingerprint_is_a_shape_error(self):
        from app.collectors.anyone import AnyoneCollector

        client = _make_async_client()
        client.get.return_value = _mock_response(200, {"reward": "1"})

        with patch("app.collectors.anyone.httpx.AsyncClient", return_value=client):
            result = asyncio.run(AnyoneCollector(fingerprints="ABC123").collect())
        assert result.error is not None
        assert "fingerprint" in result.error

    def test_an_answer_for_another_relay_is_not_counted(self):
        from app.collectors.anyone import AnyoneCollector

        client = _make_async_client()
        client.get.return_value = _anyone_reward("FP2", "9000000000000000000")

        with patch("app.collectors.anyone.httpx.AsyncClient", return_value=client):
            result = asyncio.run(AnyoneCollector(fingerprints="FP1").collect())
        assert result.error is not None
        assert result.balance == 0.0

    def test_collect_no_fingerprints(self):
        from app.collectors.anyone import AnyoneCollector

        c = AnyoneCollector(fingerprints="")
        result = asyncio.run(c.collect())
        assert result.error is not None
        assert "fingerprints" in result.error.lower()

    def test_collect_multiple_fingerprints(self):
        from app.collectors.anyone import AnyoneCollector

        client = _make_async_client()
        client.get.side_effect = [
            _anyone_reward("FP1", "2000000000000000000"),
            _anyone_reward("FP2", "3000000000000000000"),
        ]

        with patch("app.collectors.anyone.httpx.AsyncClient", return_value=client):
            c = AnyoneCollector(fingerprints="FP1,FP2")
            result = asyncio.run(c.collect())
        assert result.error is None
        assert result.balance == 5.0
        assert result.currency == "ANYONE"


# ---------------------------------------------------------------------------
# Storj — reachability warning (the Aug 2026 stale-ADDRESS incident)
# ---------------------------------------------------------------------------


class TestStorjReachability:
    """A successful collection must still say when satellites cannot reach the node.

    The balance keeps ticking from held/storage components while inbound work
    is dead, so the warning rides on a HEALTHY reading — and the probe failing
    must produce silence, never a verdict.
    """

    def _collect(self, sno_payload=None, probe_fails=False):
        import asyncio
        from datetime import UTC, datetime

        from app.collectors.storj import StorjCollector

        earnings = _mock_response(200, {"estimatedPayout": 250})
        if probe_fails:
            probe = MagicMock()
            probe.raise_for_status.side_effect = RuntimeError("probe down")
        else:
            payload = sno_payload if sno_payload is not None else {}
            probe = _mock_response(200, payload)
        client = _make_async_client()
        client.get.side_effect = [earnings, probe]

        with patch("app.collectors.storj.httpx.AsyncClient", return_value=client):
            result = asyncio.run(StorjCollector().collect())
        assert result.error is None and result.balance == 2.50, "the earnings reading itself must be untouched"
        self._now = datetime.now(UTC)
        return result

    @staticmethod
    def _ago(**kwargs):
        from datetime import UTC, datetime, timedelta

        return (datetime.now(UTC) - timedelta(**kwargs)).isoformat()

    def test_a_recently_pinged_node_carries_no_warning(self):
        result = self._collect({"lastPinged": self._ago(minutes=10), "quicStatus": "OK"})
        assert result.warning is None

    def test_a_never_pinged_node_warns(self):
        # The incident node carried the zero-value for four months, invisible.
        result = self._collect({"lastPinged": "0001-01-01T00:00:00Z", "quicStatus": "OK"})
        assert result.warning and "EVER" in result.warning and "ADDRESS" in result.warning

    def test_a_stale_ping_warns_with_the_age(self):
        result = self._collect({"lastPinged": self._ago(hours=7), "quicStatus": "OK"})
        assert result.warning and "counted offline" in result.warning

    def test_misconfigured_quic_warns(self):
        result = self._collect({"lastPinged": self._ago(minutes=5), "quicStatus": "Misconfigured"})
        assert result.warning and "QUIC" in result.warning

    def test_stale_ping_and_bad_quic_both_appear(self):
        result = self._collect({"lastPinged": self._ago(hours=7), "quicStatus": "Misconfigured"})
        assert result.warning and "counted offline" in result.warning and "QUIC" in result.warning

    def test_refreshing_quic_is_not_a_warning(self):
        # Negative control: only the one value SEEN to mean broken may fire —
        # "Refreshing" appears briefly at every startup.
        result = self._collect({"lastPinged": self._ago(minutes=5), "quicStatus": "Refreshing"})
        assert result.warning is None

    def test_an_absent_last_pinged_is_no_claim(self):
        # Negative control: a payload without the field must stay silent.
        result = self._collect({"quicStatus": "OK"})
        assert result.warning is None

    def test_a_failing_probe_is_silence_not_a_verdict(self):
        # Negative control: the probe itself failing must not invent anything.
        result = self._collect(probe_fails=True)
        assert result.warning is None


class TestStorjNodeTimeParsing:
    def test_go_nanosecond_and_offset_forms_parse(self):
        from app.collectors.storj import _parse_node_time

        assert _parse_node_time("2026-08-10T11:51:24.45559978Z") is not None
        assert _parse_node_time("2026-08-10T13:50:14.25180728+02:00") is not None

    def test_a_naive_timestamp_is_read_as_utc(self):
        from app.collectors.storj import _parse_node_time

        parsed = _parse_node_time("2026-08-10T11:51:24")
        assert parsed is not None and parsed.tzinfo is not None

    def test_garbage_is_none_not_a_crash(self):
        from app.collectors.storj import _parse_node_time

        assert _parse_node_time("not-a-time") is None
        assert _parse_node_time(None) is None
        assert _parse_node_time(12345) is None


class TestStorjYoungNodeGrace:
    """A node started minutes ago must not greet its user with an alert.

    The zero-value lastPinged is legitimate until satellites have had a
    chance; and an ABSENT startedAt degrades to the warning (current
    behaviour), never to silence — failing toward the alert, not away.
    """

    def _collect(self, payload):
        import asyncio

        from app.collectors.storj import StorjCollector

        earnings = _mock_response(200, {"estimatedPayout": 250})
        probe = _mock_response(200, payload)
        client = _make_async_client()
        client.get.side_effect = [earnings, probe]
        with patch("app.collectors.storj.httpx.AsyncClient", return_value=client):
            return asyncio.run(StorjCollector().collect())

    @staticmethod
    def _ago(**kwargs):
        from datetime import UTC, datetime, timedelta

        return (datetime.now(UTC) - timedelta(**kwargs)).isoformat()

    def test_a_five_minute_old_node_gets_grace(self):
        result = self._collect(
            {"lastPinged": "0001-01-01T00:00:00Z", "quicStatus": "OK", "startedAt": self._ago(minutes=5)}
        )
        assert result.warning is None

    def test_a_two_hour_old_node_gets_no_grace(self):
        # Negative control: the grace window must not swallow the real alert.
        result = self._collect(
            {"lastPinged": "0001-01-01T00:00:00Z", "quicStatus": "OK", "startedAt": self._ago(hours=2)}
        )
        assert result.warning and "EVER" in result.warning

    def test_an_absent_started_at_fails_toward_the_warning(self):
        result = self._collect({"lastPinged": "0001-01-01T00:00:00Z", "quicStatus": "OK"})
        assert result.warning and "EVER" in result.warning


class TestStorjDateOnlyTimestamp:
    def test_a_bare_date_is_no_claim_not_midnight(self):
        # fromisoformat reads "2026-08-10" as midnight — treating that as a
        # real ping time would fabricate an hours-stale timestamp from a value
        # that never claimed a time. Go always emits a time component, so a
        # date-only value is not a node timestamp at all.
        from app.collectors.storj import _parse_node_time

        assert _parse_node_time("2026-08-10") is None
