"""The egress IP quality lookup fires on its own (app/ipgeo.py, app/main.py).

The classifier existed, but only ``/api/fleet/egress-groups?check_ip_quality=true``
ran it, and no client sent that flag. The proxy cards read a cache nothing
filled, so every verdict stayed "unknown". These tests pin the three triggers:
a worker heartbeat with a new address, a heartbeat that reports a proxy's exit,
and a proxy test. Each lookup runs in the background, once per address, and
only when IP checks are ``online``: in ``off`` and ``local`` the operator's URL
gets nothing (TestOnlyOnline).

Addresses come from the documentation ranges (RFC 5737). The app treats those
as not public, so a fixture lets them through as if they were.
"""

from __future__ import annotations

import asyncio
import ipaddress
import json
import threading
from types import SimpleNamespace
from unittest.mock import AsyncMock, MagicMock, patch

import httpx
import pytest

from app import database, egress, ip_quality, ipgeo, main, proxies

BOX_IP = "203.0.113.7"
PROXY_IP = "198.51.100.20"
ROTATING_IP = "198.51.100.77"
_DOC_NETS = [ipaddress.ip_network(n) for n in ("192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24")]
_real_public_ip = egress.public_ip
_real_is_public = ipgeo._is_public_ip


def _doc_or_real(value):
    try:
        addr = ipaddress.ip_address(str(value or "").strip())
    except ValueError:
        return _real_public_ip(value)
    return str(addr) if any(addr in n for n in _DOC_NETS) else _real_public_ip(value)


@pytest.fixture(autouse=True)
def lookups(monkeypatch, tmp_path):
    """Lookups on, documentation addresses public, a clean cache and DB, and the request mocked.

    IP checks are online, the only mode that sends anything. The three online
    services are not under test here: their queue is a stub, and any other real
    request fails the test.
    """
    monkeypatch.setenv("CASHPILOT_IP_REPUTATION_URL", "https://api.ipapi.is/?q={ip}&key=test-key")
    monkeypatch.setenv("CASHPILOT_IP_CHECKS", "online")
    monkeypatch.setattr(ip_quality, "queue", MagicMock(return_value=False))

    def no_network(*_a, **_kw):
        raise AssertionError("a test tried to reach the network")

    monkeypatch.setattr(httpx.Client, "send", no_network)
    monkeypatch.setattr(httpx, "stream", no_network)
    ip_quality.clear_queue()
    monkeypatch.setattr(egress, "public_ip", _doc_or_real)
    monkeypatch.setattr(ipgeo, "_is_public_ip", lambda ip: _doc_or_real(ip) is not None or _real_is_public(ip))
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    ipgeo.clear_reputation_cache()
    calls: list[str] = []

    def fake_get(url, **_kw):
        calls.append(url)
        hosting = PROXY_IP in url or ROTATING_IP in url
        resp = MagicMock(status_code=200, url=httpx.URL(url))
        resp.raise_for_status.return_value = None
        resp.json.return_value = {
            "is_datacenter": hosting,
            "is_proxy": False,
            "is_vpn": False,
            "asn": {"type": "hosting" if hosting else "isp"},
        }
        return resp

    monkeypatch.setattr(ipgeo.httpx, "get", fake_get)
    yield calls
    ipgeo.clear_reputation_cache()
    ip_quality.clear_queue()


def _run(fn):
    async def go():
        await database.init_db()
        try:
            out = await fn()
            await _drain()
            return out
        finally:
            await database.close_shared()

    return asyncio.run(go())


async def _drain():
    """Wait for the background lookups the call started."""
    while main._background_tasks:
        await asyncio.gather(*list(main._background_tasks), return_exceptions=True)


def _heartbeat(info):
    req = MagicMock()
    req.headers = {"Authorization": "Bearer test-key"}
    body = SimpleNamespace(
        name="box-a", url="", client_id="box-a", new_client_id=None, containers=[], apps=[], system_info=info
    )
    return main.api_worker_heartbeat(req, body)


def _heartbeat_patches():
    return (
        patch("app.main._authenticate_worker_heartbeat", new_callable=AsyncMock, return_value="ok"),
        patch("app.main.database.upsert_worker", AsyncMock(return_value=5)),
        patch("app.main.database.confirm_worker_key", AsyncMock()),
        patch("app.main._fleet_exits", AsyncMock(return_value=[])),
    )


class TestHeartbeat:
    def test_a_new_egress_ip_is_looked_up_once_in_the_background(self, lookups):
        async def go():
            a, b, c, d = _heartbeat_patches()
            with a, b, c, d:
                await _heartbeat({"egress_ip": BOX_IP})
                await _heartbeat({"egress_ip": BOX_IP})
                await _drain()
                await _heartbeat({"egress_ip": BOX_IP})

        _run(go)
        assert len(lookups) == 1 and BOX_IP in lookups[0] and lookups[0].startswith("https://")
        verdict = egress.classify_egress_ip(BOX_IP)
        assert (verdict["ip_type"], verdict["source"]) == ("residential", "https")

    def test_a_phone_or_a_private_address_sends_nothing(self, lookups):
        async def go():
            a, b, c, d = _heartbeat_patches()
            with a, b, c, d:
                await _heartbeat({"egress_ip": BOX_IP, "device_type": "android"})
                await _heartbeat({"egress_ip": "192.168.1.10"})
                await _heartbeat({"egress_ip": "100.64.0.9"})

        _run(go)
        assert lookups == []

    @pytest.mark.parametrize("unset", [True, False])
    def test_lookups_off_sends_nothing(self, lookups, monkeypatch, unset):
        # Off is the default: unset and empty both send nothing.
        if unset:
            monkeypatch.delenv("CASHPILOT_IP_REPUTATION_URL")
        else:
            monkeypatch.setenv("CASHPILOT_IP_REPUTATION_URL", "")

        async def go():
            a, b, c, d = _heartbeat_patches()
            with a, b, c, d:
                await _heartbeat({"egress_ip": BOX_IP})

        _run(go)
        assert lookups == []


def _proxied(pid, ip):
    return [
        {
            "proxy_id": pid,
            "slug": "honeygain",
            "tunnel_container_id": f"t{pid}",
            "net_rx_bytes": 10,
            "net_tx_bytes": 10,
            "exit_ip": ip,
        }
    ]


class TestProxyExits:
    def test_a_reported_proxy_exit_is_looked_up_and_shows_on_its_card(self, lookups):
        async def go():
            pid = await database.create_proxy(
                proxies.clean_definition({"name": "P", "kind": "socks5", "host": "p.example.net", "port": 1080})
            )
            await database.save_proxied_copy(pid, 7, "honeygain")
            await main._account_proxy_traffic(7, _proxied(pid, PROXY_IP))
            await _drain()
            with patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]):
                return (await main.api_list_proxies(MagicMock(), {}))["proxies"][0]

        card = _run(go)
        assert card["last_exit_ip"] == PROXY_IP
        assert card["ip_quality"]["ip_type"] == "hosting" and card["ip_quality"]["source"] == "https"
        assert len(lookups) == 1 and PROXY_IP in lookups[0]

    def test_a_rotating_proxy_is_not_looked_up_on_every_heartbeat(self, lookups):
        async def go():
            pid = await database.create_proxy(
                proxies.clean_definition(
                    {"name": "R", "kind": "socks5", "host": "r.example.net", "port": 1080, "rotating": True}
                )
            )
            await database.save_proxied_copy(pid, 7, "honeygain")
            await main._account_proxy_traffic(7, _proxied(pid, ROTATING_IP))

        _run(go)
        assert lookups == []

    def test_a_proxy_test_looks_up_the_exit_it_found(self, lookups):
        answer = MagicMock(status_code=200)
        answer.json.return_value = {"exit_ip": ROTATING_IP, "country": "NL", "ms": 120}
        answer.text = json.dumps(answer.json.return_value)
        client = AsyncMock()
        client.__aenter__ = AsyncMock(return_value=client)
        client.__aexit__ = AsyncMock(return_value=False)
        client.post.return_value = answer
        worker = {"id": 7, "name": "box-a", "status": "online", "url": "http://192.168.1.10:8081"}

        async def go():
            pid = await database.create_proxy(
                proxies.clean_definition(
                    {"name": "R", "kind": "socks5", "host": "r.example.net", "port": 1080, "rotating": True}
                )
            )
            with (
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
                patch.object(main.httpx, "AsyncClient", return_value=client),
                patch.object(main, "FLEET_API_KEY", "test-key"),
            ):
                return await main.api_test_proxy(pid, 7, {})

        result = _run(go)
        assert result["exit_ip"] == ROTATING_IP
        assert len(lookups) == 1 and ROTATING_IP in lookups[0]
        assert ipgeo.cached_ip_quality(ROTATING_IP)["ip_type"] == "hosting"


def test_egress_groups_check_runs_the_lookup_off_the_event_loop(lookups):
    """``check_ip_quality=true`` used to call the blocking request on the event loop."""
    threads = []
    real = ipgeo.classify_ip

    def spy(ip, **kw):
        threads.append(threading.current_thread() is threading.main_thread())
        return real(ip, **kw)

    raw = {
        "id": 1,
        "client_id": "cid-1",
        "name": "box-a",
        "status": "online",
        "system_info": json.dumps({"egress_ip": BOX_IP}),
        "containers": "[]",
    }

    async def go():
        with (
            patch.object(ipgeo, "classify_ip", spy),
            patch.object(main, "_require_auth_api", lambda r: None),
            patch.object(main.database, "list_workers", AsyncMock(return_value=[raw])),
        ):
            return await main.api_fleet_egress_groups(MagicMock(), check_ip_quality=True)

    payload = _run(go)
    assert threads == [False]
    # Request returned without blocking on the provider; background task populated the cache.
    assert payload["groups"][0]["egress_ip"] == BOX_IP
    assert ipgeo.cached_ip_quality(BOX_IP)["ip_type"] == "residential"


def _answer(status, headers=None, payload=None):
    resp = MagicMock(status_code=status, url=httpx.URL("https://api.ipapi.is/"))
    resp.headers = headers or {}
    resp.json.return_value = payload or {}
    resp.raise_for_status.return_value = None
    return resp


class TestRateLimit:
    def test_a_429_pauses_every_lookup_for_its_retry_after(self, lookups, monkeypatch):
        sent = []

        def limited(url, **_kw):
            sent.append(url)
            return _answer(429, {"Retry-After": "3600"})

        monkeypatch.setattr(ipgeo.httpx, "get", limited)
        assert ipgeo.classify_ip(BOX_IP)["ip_type"] == "unknown"
        # Another address, a forced retry and a new claim: none reaches the service.
        assert ipgeo.classify_ip(PROXY_IP)["ip_type"] == "unknown"
        assert ipgeo.classify_ip(BOX_IP, force=True)["ip_type"] == "unknown"
        assert ipgeo.claim_lookup(PROXY_IP) is None
        assert len(sent) == 1
        assert 3500 < ipgeo._reputation_paused_until - ipgeo.time.monotonic() <= 3600

    def test_a_429_without_retry_after_waits_for_the_next_utc_day(self, lookups, monkeypatch):
        monkeypatch.setattr(ipgeo.httpx, "get", lambda url, **_kw: _answer(429))
        ipgeo.classify_ip(BOX_IP)
        left = ipgeo._reputation_paused_until - ipgeo.time.monotonic()
        assert ipgeo.MIN_PAUSE_SECONDS - 1 <= left <= ipgeo.MAX_PAUSE_SECONDS

    @pytest.mark.parametrize("value", ["0", "99999999"])
    def test_a_retry_after_is_kept_within_bounds(self, lookups, monkeypatch, value):
        monkeypatch.setattr(ipgeo.httpx, "get", lambda url, **_kw: _answer(429, {"Retry-After": value}))
        ipgeo.classify_ip(BOX_IP)
        left = ipgeo._reputation_paused_until - ipgeo.time.monotonic()
        assert ipgeo.MIN_PAUSE_SECONDS - 1 <= left <= ipgeo.MAX_PAUSE_SECONDS


def test_the_keyless_ipapi_answer_is_unknown_not_residential(lookups, monkeypatch):
    """What ipapi.is sends without a key since September 2026: owner data, no flags."""
    keyless = {
        "ip": BOX_IP,
        "is_bogon": False,
        "company": "Example Networks",
        "asn": "AS64500 Example Networks",
        "country": "Spain",
    }
    monkeypatch.setattr(ipgeo.httpx, "get", lambda url, **_kw: _answer(200, payload=keyless))
    out = ipgeo.classify_ip(BOX_IP)
    assert out["ip_type"] == "unknown" and out["is_residential"] is None


# ---------------------------------------------------------------------------
# The operator's URL is an online source (work/f1/reviews/1.md, the blocker)
# ---------------------------------------------------------------------------


async def _send_heartbeats():
    a, b, c, d = _heartbeat_patches()
    with a, b, c, d:
        await _heartbeat({"egress_ip": BOX_IP})


async def _report_proxy_exit():
    pid = await database.create_proxy(
        proxies.clean_definition({"name": "P", "kind": "socks5", "host": "p.example.net", "port": 1080})
    )
    await database.save_proxied_copy(pid, 7, "honeygain")
    await main._account_proxy_traffic(7, _proxied(pid, PROXY_IP))


async def _test_a_proxy():
    answer = MagicMock(status_code=200)
    answer.json.return_value = {"exit_ip": ROTATING_IP, "country": "NL", "ms": 120}
    answer.text = json.dumps(answer.json.return_value)
    client = AsyncMock()
    client.__aenter__ = AsyncMock(return_value=client)
    client.__aexit__ = AsyncMock(return_value=False)
    client.post.return_value = answer
    worker = {"id": 7, "name": "box-a", "status": "online", "url": "http://192.168.1.10:8081"}
    pid = await database.create_proxy(
        proxies.clean_definition({"name": "R", "kind": "socks5", "host": "r.example.net", "port": 1080})
    )
    with (
        patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
        patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
        patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
        patch.object(main.httpx, "AsyncClient", return_value=client),
        patch.object(main, "FLEET_API_KEY", "test-key"),
    ):
        assert (await main.api_test_proxy(pid, 7, {}))["exit_ip"] == ROTATING_IP


async def _check_egress_groups():
    raw = {
        "id": 1,
        "client_id": "cid-1",
        "name": "box-a",
        "status": "online",
        "system_info": json.dumps({"egress_ip": BOX_IP}),
        "containers": "[]",
    }
    with (
        patch.object(main, "_require_auth_api", lambda r: None),
        patch.object(main.database, "list_workers", AsyncMock(return_value=[raw])),
    ):
        await main.api_fleet_egress_groups(MagicMock(), check_ip_quality=True)


TRIGGERS = [_send_heartbeats, _report_proxy_exit, _test_a_proxy, _check_egress_groups]


class TestOnlyOnline:
    @pytest.mark.parametrize("mode", ["off", "local"])
    @pytest.mark.parametrize("trigger", TRIGGERS, ids=lambda f: f.__name__)
    def test_off_and_local_send_nothing_to_the_operator_url(self, lookups, monkeypatch, mode, trigger):
        monkeypatch.setenv("CASHPILOT_IP_CHECKS", mode)
        _run(trigger)
        assert lookups == []

    @pytest.mark.parametrize("mode", ["off", "local"])
    @pytest.mark.parametrize("trigger", TRIGGERS, ids=lambda f: f.__name__)
    def test_the_owner_setting_off_or_local_sends_nothing(self, lookups, monkeypatch, mode, trigger):
        monkeypatch.delenv("CASHPILOT_IP_CHECKS")

        async def go():
            await database.set_config("ip_checks", mode)
            ip_quality.note_config({"ip_checks": mode})
            await trigger()

        _run(go)
        assert lookups == []

    def test_before_the_config_is_read_a_heartbeat_sends_nothing(self, lookups, monkeypatch):
        monkeypatch.delenv("CASHPILOT_IP_CHECKS")
        # The state at import, after a restart: no config read yet. Set it here
        # so the gate is checked against None, not against a known "off".
        monkeypatch.setattr(ip_quality, "_remote_possible", None)
        assert ip_quality.online() is None
        _run(_send_heartbeats)
        assert lookups == [] and ip_quality.queue.call_count == 0

    @pytest.mark.parametrize("trigger", TRIGGERS, ids=lambda f: f.__name__)
    def test_the_owner_setting_online_sends(self, lookups, monkeypatch, trigger):
        monkeypatch.delenv("CASHPILOT_IP_CHECKS")

        async def go():
            await database.set_config("ip_checks", "online")
            ip_quality.note_config({"ip_checks": "online"})
            await trigger()

        _run(go)
        assert len(lookups) == 1 and lookups[0].startswith("https://api.ipapi.is/")
