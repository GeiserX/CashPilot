"""Regression tests for HTTPS-only IP reputation classification and devices_per_account limits."""

from __future__ import annotations

import asyncio
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock, patch

import httpx
import pytest

from app import catalog, egress, ipgeo, preflight


def _make_worker(wid: int, name: str, ip: str | None = None, running: tuple[str, ...] = (), network: str | None = None):
    info = {"arch": "x86_64"}
    if ip is not None:
        info["egress_ip"] = ip
    if network is not None:
        info["egress_network_type"] = network
    return {
        "id": wid,
        "client_id": f"cid-{wid}",
        "name": name,
        "status": "online",
        "system_info": info,
        "containers": [{"slug": s, "status": "running"} for s in running],
    }


def _mock_client(
    payload: dict,
    *,
    scheme: str = "https",
    status_code: int = 200,
    side_effect: Exception | None = None,
):
    """Build an httpx.Client factory backed by MockTransport for reputation tests."""
    seen_urls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen_urls.append(str(request.url))
        if side_effect is not None:
            raise side_effect
        if scheme != "https" and request.url.scheme == "https":
            downgraded = str(request.url).replace("https://", f"{scheme}://", 1)
            return httpx.Response(302, headers={"location": downgraded}, request=request)
        return httpx.Response(status_code, json=payload, request=request)

    real_client = httpx.Client

    def factory(*args, **kwargs):
        return real_client(*args, transport=httpx.MockTransport(handler), **kwargs)

    return factory, seen_urls


class TestHttpsIpReputation:
    def setup_method(self):
        ipgeo.clear_reputation_cache()

    def teardown_method(self):
        ipgeo.clear_reputation_cache()

    def test_classifies_residential_hosting_and_proxy_over_https(self):
        cases = [
            (
                "81.61.1.9",
                {"is_datacenter": False, "is_proxy": False, "is_vpn": False, "asn": {"type": "isp"}},
                "residential",
                "good",
                True,
            ),
            (
                "95.216.4.7",
                {"is_datacenter": True, "is_proxy": False, "is_vpn": False, "asn": {"type": "hosting"}},
                "hosting",
                "poor",
                False,
            ),
            (
                "185.220.101.1",
                {"is_datacenter": False, "is_proxy": True, "is_vpn": False},
                "proxy",
                "poor",
                False,
            ),
        ]
        for ip, payload, expected_type, expected_quality, expected_res in cases:
            factory, seen = _mock_client(payload)
            with patch.object(ipgeo.httpx, "Client", side_effect=factory):
                out = ipgeo.classify_ip(ip)
            assert len(seen) == 1
            assert seen[0].startswith("https://")
            assert out["ip_type"] == expected_type
            assert out["quality"] == expected_quality
            assert out["is_residential"] is expected_res
            assert out["source"] == "https"
            assert out["checked"] is True

    def test_refuses_plain_http_url_without_making_request(self):
        with patch.object(ipgeo.httpx, "Client") as mock_client:
            out = ipgeo.classify_ip("81.61.1.9", url_template="http://insecure.example/?q={ip}")
        mock_client.assert_not_called()
        assert out["ip_type"] == "unknown"
        assert out["source"] == "fallback"
        assert out["checked"] is False

    def test_refuses_https_to_http_redirect_downgrade(self):
        factory, _ = _mock_client({"is_datacenter": False, "is_proxy": False, "is_vpn": False}, scheme="http")
        with patch.object(ipgeo.httpx, "Client", side_effect=factory):
            out = ipgeo.classify_ip("81.61.1.9")
        assert out["ip_type"] == "unknown"
        assert out["source"] == "fallback"
        assert out["checked"] is False

    def test_caches_successful_lookup_and_avoids_duplicate_requests(self):
        factory, seen = _mock_client(
            {"is_datacenter": False, "is_proxy": False, "is_vpn": False, "asn": {"type": "isp"}}
        )
        with patch.object(ipgeo.httpx, "Client", side_effect=factory):
            first = ipgeo.classify_ip("81.61.1.9")
            second = ipgeo.classify_ip("81.61.1.9")
        assert len(seen) == 1
        assert first == second
        assert second["ip_type"] == "residential"

    def test_graceful_fallback_on_timeout_and_rate_limit(self):
        factory, _ = _mock_client({}, side_effect=httpx.TimeoutException("timed out"))
        with patch.object(ipgeo.httpx, "Client", side_effect=factory):
            out_timeout = ipgeo.classify_ip("81.61.1.9")
        assert out_timeout["ip_type"] == "unknown"
        assert out_timeout["checked"] is False

        ipgeo.clear_reputation_cache()
        factory_429, _ = _mock_client({}, status_code=429)
        with patch.object(ipgeo.httpx, "Client", side_effect=factory_429):
            out_429 = ipgeo.classify_ip("81.61.1.9")
        assert out_429["ip_type"] == "unknown"
        assert out_429["checked"] is False

    def test_private_ips_never_leave_the_host(self):
        with patch.object(ipgeo.httpx, "Client") as mock_client:
            out = ipgeo.classify_ip("192.168.1.10")
        mock_client.assert_not_called()
        assert out["ip_type"] == "unknown"

    def test_egress_classify_uses_cached_https_or_local_dmi_fallback(self):
        # Local DMI hosting fallback when no cached HTTPS result exists
        local_hosting = egress.classify_egress_ip("95.216.4.7", fallback_network_type=egress.HOSTING, lookup=False)
        assert local_hosting["ip_type"] == "hosting"
        assert local_hosting["quality"] == "poor"
        assert local_hosting["source"] == "local"

        # Cached HTTPS result overrides local fallback
        factory, _ = _mock_client({"is_datacenter": False, "is_proxy": False, "is_vpn": False, "asn": {"type": "isp"}})
        with patch.object(ipgeo.httpx, "Client", side_effect=factory):
            ipgeo.classify_ip("81.61.1.9")
        cached = egress.classify_egress_ip("81.61.1.9", fallback_network_type=egress.UNKNOWN, lookup=False)
        assert cached["ip_type"] == "residential"
        assert cached["quality"] == "good"
        assert cached["source"] == "https"

    def test_fleet_egress_groups_endpoint_surfaces_ip_quality(self):
        import json

        from app import main

        raw_worker = {
            "id": 1,
            "client_id": "cid-1",
            "name": "vps",
            "status": "online",
            "system_info": json.dumps({"arch": "x86_64", "egress_ip": "95.216.4.7", "egress_network_type": "hosting"}),
            "containers": json.dumps([]),
        }

        async def run():
            with (
                patch.object(main, "_require_auth_api", lambda r: None),
                patch.object(main.database, "list_workers", AsyncMock(return_value=[raw_worker])),
            ):
                return await main.api_fleet_egress_groups(MagicMock())

        payload = asyncio.run(run())
        assert len(payload["groups"]) == 1
        assert payload["groups"][0]["ip_quality"]["ip_type"] == "hosting"
        assert payload["groups"][0]["ip_quality"]["quality"] == "poor"


class TestDevicesPerAccountValidationAndPreflight:
    def _base_service(self, **reqs):
        return {
            "name": "Demo",
            "slug": "demo",
            "category": "bandwidth",
            "status": "active",
            "description": "Demo service",
            "docker": {},
            "requirements": reqs,
        }

    @pytest.mark.parametrize("field", ["devices_per_account", "devices_per_ip"])
    @pytest.mark.parametrize("bad_value", [-1, True, "5", 1.5])
    def test_catalog_rejects_invalid_device_limits(self, field, bad_value):
        errors = catalog._validate(self._base_service(**{field: bad_value}), Path("demo.yml"))
        assert any(f"requirements.{field}" in e for e in errors), errors

    def test_catalog_accepts_zero_and_positive_device_limits(self):
        assert catalog._validate(self._base_service(devices_per_account=0, devices_per_ip=1), Path("demo.yml")) == []
        assert catalog._validate(self._base_service(devices_per_account=10, devices_per_ip=0), Path("demo.yml")) == []

    def test_preflight_warns_when_approaching_and_exceeding_account_limit(self):
        svc = self._base_service(devices_per_account=5)
        target = _make_worker(5, "w5", "81.61.1.5")

        # 3 running elsewhere + 1 target = 4 of 5 -> approaching warning (CHECK_YOURSELF)
        fleet_3 = [_make_worker(i, f"w{i}", f"81.61.1.{i}", running=("demo",)) for i in range(1, 4)] + [target]
        res_approaching = preflight.assess(svc, worker=target, fleet_workers=fleet_3)
        assert res_approaching["verdict"] == preflight.CHECK_YOURSELF
        assert any("4 of 5" in f["message"] for f in res_approaching["findings"])

        # 5 running elsewhere + 1 target = 6 > 5 -> exceeded warning (EARNS_NOTHING)
        fleet_5 = [_make_worker(i, f"w{i}", f"81.61.1.{i}", running=("demo",)) for i in range(1, 6)] + [
            _make_worker(6, "w6", "81.61.1.6")
        ]
        res_exceeded = preflight.assess(svc, worker=fleet_5[-1], fleet_workers=fleet_5)
        assert res_exceeded["verdict"] == preflight.EARNS_NOTHING
        assert any("at most 5" in f["message"] and "6" in f["message"] for f in res_exceeded["findings"])

    def test_preflight_respects_replacing_and_unlimited_zero(self):
        svc_capped = self._base_service(devices_per_account=2)
        w1 = _make_worker(1, "w1", "81.61.1.1", running=("demo",))
        w2 = _make_worker(2, "w2", "81.61.1.2", running=("demo",))
        # Replacing w2 keeps total at 2 (approaching/at cap, NOT exceeded 3)
        res_replace = preflight.assess(svc_capped, worker=w2, fleet_workers=[w1, w2], replacing=True)
        assert res_replace["verdict"] == preflight.CHECK_YOURSELF
        assert not any("3" in f["message"] for f in res_replace["findings"])

        # devices_per_account: 0 means unlimited -> no account cap warning
        svc_unlimited = self._base_service(devices_per_account=0)
        res_unlimited = preflight.assess(svc_unlimited, worker=w2, fleet_workers=[w1, w2])
        assert res_unlimited["verdict"] == preflight.LOOKS_FINE
        assert res_unlimited["findings"] == []

    def test_catalog_account_limits_follow_provider_policy(self):
        assert egress.devices_per_account_limit(catalog.get_service("honeygain")) == 10
        # EarnApp Help confirms unlimited devices per account.
        # https://help.earnapp.com/hc/en-us/articles/53100374379537
        assert egress.devices_per_account_limit(catalog.get_service("earnapp")) == 0
        # Section 5.4 of Repocket's terms lets it set limits without giving a number.
        # https://repocket.com/terms-and-conditions
        assert egress.devices_per_account_limit(catalog.get_service("repocket")) is None
        assert egress.devices_per_account_limit(catalog.get_service("iproyal")) == 0
        assert egress.devices_per_account_limit(catalog.get_service("mysterium")) == 0


def test_an_oversized_redirect_answer_falls_back():
    from app import http_client

    ipgeo.clear_reputation_cache()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/final":
            return httpx.Response(
                200,
                json={"is_datacenter": False, "is_proxy": False, "is_vpn": False, "asn": {"type": "isp"}},
                request=request,
            )
        # A redirect whose own body is larger than the limit.
        return httpx.Response(
            302,
            headers={"location": "https://reputation.example/final"},
            content=b"x" * 400,
            request=request,
        )

    real_client = httpx.Client

    def factory(*args, **kwargs):
        return real_client(*args, transport=httpx.MockTransport(handler), **kwargs)

    try:
        with (
            patch.object(http_client, "MAX_PROVIDER_ANSWER", 120),
            patch.object(ipgeo.httpx, "Client", side_effect=factory),
        ):
            out = ipgeo.classify_ip("81.61.1.9", force=True)
        assert out["ip_type"] == "unknown"
        assert out["source"] == "fallback"
        assert out["checked"] is False
    finally:
        ipgeo.clear_reputation_cache()
