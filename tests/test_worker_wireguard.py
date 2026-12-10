"""The WireGuard proxy kind on the worker side (app/worker_api.py, app/proxy_tunnel.py)
and the UI's check that the worker knows it (app/main.py).

Every key is invented: base64 of a repeated byte.
"""

from __future__ import annotations

import base64
from unittest.mock import AsyncMock, patch

import pytest
from fastapi import HTTPException

from app import proxy_tunnel, worker_api


def _key(n: int) -> str:
    return base64.b64encode(bytes([n]) * 32).decode()


PRIV, PUB, PSK = _key(21), _key(22), _key(23)


def _conf(endpoint: str = "vpn.example.net:51820", extra: str = "") -> str:
    return (
        f"[Interface]\nPrivateKey = {PRIV}\nAddress = 10.64.12.7/32\nDNS = 10.64.0.1\n{extra}\n"
        f"[Peer]\nPublicKey = {PUB}\nPresharedKey = {PSK}\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = {endpoint}\n"
    )


class TestTheTunnelFiles:
    def test_the_files_cp_tunnel_reads(self):
        with patch.object(proxy_tunnel, "resolve_proxy_ip", return_value="203.0.113.9") as resolve:
            files = proxy_tunnel._secret_files({"kind": "wireguard", "wg_config": _conf()}, "198.51.100.4", "x")
        resolve.assert_called_once_with("vpn.example.net")
        assert files["kind"] == "wireguard" and files["own_ip"] == "198.51.100.4"
        assert (files["proxy_host"], files["proxy_ip"], files["proxy_port"]) == (
            "vpn.example.net",
            "203.0.113.9",
            "51820",
        )
        assert (files["wg_peer_pub"], files["wg_address"], files["wg_mtu"], files["wg_dns"]) == (
            PUB,
            "10.64.12.7/32",
            "1420",
            "10.64.0.1",
        )
        # wg setconf takes keys only: no Address, no DNS, and the Endpoint
        # cp-tunnel sets itself from proxy_ip, so a moved server is followed.
        conf = files["wg_conf"]
        assert PRIV in conf and PSK in conf
        for gone in ("Address", "DNS", "Endpoint", "vpn.example.net"):
            assert gone not in conf
        assert set(files) <= set(proxy_tunnel.SECRET_KEYS) | {"kind", "own_ip"}

    def test_a_bad_file_is_refused_without_its_values(self):
        with pytest.raises(proxy_tunnel.ProxyTunnelError) as exc:
            proxy_tunnel._secret_files({"kind": "wireguard", "wg_config": _conf(extra="PostUp = id")}, None, "x")
        assert exc.value.status_code == 400 and "PostUp" in str(exc.value) and PRIV not in str(exc.value)

    def test_every_key_is_masked_from_the_definition_and_from_the_files(self):
        values = proxy_tunnel._secret_values({"kind": "wireguard", "wg_config": _conf()})
        assert PRIV in values and PSK in values and PUB not in values
        with patch.object(proxy_tunnel, "resolve_proxy_ip", return_value="203.0.113.9"):
            files = proxy_tunnel._secret_files({"kind": "wireguard", "wg_config": _conf()}, None, "x")
        read_back = proxy_tunnel._file_secrets(files)
        assert PRIV in read_back and PSK in read_back and PUB not in read_back
        # A tunnel with no WireGuard file adds nothing to mask.
        assert not any(proxy_tunnel._file_secrets({"kind": "socks5", "proxy_auth": ""}))


class TestTheWorkerChecks:
    def test_the_spec_keeps_the_file_out_of_its_repr(self):
        spec = worker_api.ProxySpec(kind="wireguard", wg_config=_conf())
        assert PRIV not in repr(spec) and PRIV not in str(spec)
        assert spec.plain()["wg_config"] == _conf()
        assert worker_api.ProxySpec(kind="socks5", host="p.example", port=1080).plain()["wg_config"] == ""

    def test_the_worker_reads_the_file_again(self):
        assert worker_api._validate_proxy(worker_api.ProxySpec(kind="wireguard", wg_config=_conf())) is None
        for bad in (None, "", _conf(extra="PreUp = id"), _conf(endpoint="[2001:db8::1]:51820")):
            with pytest.raises(HTTPException) as exc:
                worker_api._validate_proxy(worker_api.ProxySpec(kind="wireguard", wg_config=bad))
            assert exc.value.status_code == 400 and PRIV not in str(exc.value.detail)

    def _mysterium(self, kind: str) -> worker_api.ProxiedDeploySpec:
        from app import catalog

        proxy = (
            worker_api.ProxySpec(kind="wireguard", wg_config=_conf())
            if kind == "wireguard"
            else worker_api.ProxySpec(kind=kind, host="proxy.example", port=1080)
        )
        return worker_api.ProxiedDeploySpec(
            earner=worker_api.DeploySpec(
                image=catalog.get_service("mysterium")["docker"]["image"],
                cap_add=["NET_ADMIN", "SETUID", "SETGID"],
                devices=["/dev/net/tun"],
            ),
            proxy=proxy,
            acknowledged=["net_admin", "tun_device", "no_inbound"],
        )

    def test_a_udp_service_runs_through_wireguard(self):
        worker_api._validate_proxied("mysterium", self._mysterium("wireguard"), 3)
        with pytest.raises(HTTPException) as exc:
            worker_api._validate_proxied("mysterium", self._mysterium("socks5"), 3)
        assert "WireGuard" in str(exc.value.detail)


class TestTheUiAsksAnOldWorkerFirst:
    def test_wireguard_needs_the_feature(self):
        from app import main

        with pytest.raises(HTTPException) as exc:
            main._require_kind_feature("wireguard", {"proxy_tunnel"})
        assert exc.value.status_code == 409 and "WireGuard" in exc.value.detail
        main._require_kind_feature("wireguard", {"proxy_tunnel", "proxy_wireguard"})
        for kind in ("socks5", "http", "tailscale", None):
            main._require_kind_feature(kind, {"proxy_tunnel"})

    def test_the_route_gate_says_why(self):
        import asyncio

        from app import main

        async def go(features):
            with patch.object(main, "_worker_features", AsyncMock(return_value=features)):
                await main._require_proxy_feature(4, "wireguard")

        with pytest.raises(HTTPException) as exc:
            asyncio.run(go({"proxy_tunnel"}))
        assert exc.value.status_code == 409
        asyncio.run(go({"proxy_tunnel", "proxy_wireguard"}))
